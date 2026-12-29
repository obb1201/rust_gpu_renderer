//! All the wgpu (GPU) code lives here.
//!
//! The main wgpu objects, in the order we create them:
//! - `Instance`: the entry point to wgpu. It finds the GPU APIs (Vulkan, DX12, Metal...).
//! - `Surface`: the part of the window we draw into (window mode only).
//! - `Adapter`: one physical GPU, reached through one API (for example "RTX 4070 via Vulkan").
//! - `Device`: our open connection to the adapter. We use it to create GPU resources.
//! - `Queue`: where we send finished work for the GPU to run.
//! - `RenderPipeline`: the shaders plus all the fixed settings for drawing.
//! - `Buffer`: a block of GPU memory. We use one for the vertices of all meshes, one
//!   for the indices of all meshes, one for each instance's matrices (a storage
//!   buffer), one for the camera and lights of the frame, and one for the constants
//!   of every material.
//! - `BindGroup`: tells the shader which buffers and textures to use. Group 0 holds
//!   the draw data and frame buffers and the sky light (the prefiltered sky cube and
//!   the DFG table, from `environment.rs`), and never changes. Group 1 holds one material's
//!   constants, its five textures and the sampler, so there is one group 1 per
//!   material.
//! - `Texture`: an image on the GPU. We use one as the depth buffer, one as the HDR
//!   colour target, and one for each scene image, with all its mip levels.
//! - `Sampler`: how the shader reads a texture: blending between pixels and mip
//!   levels, and what happens past the edge. One sampler serves every texture.
//!
//! A frame runs these passes (after the sun's shadow pass, `shadow.rs`):
//! 1. The prepass draws the solid items into the depth buffer only, and the GTAO pass
//!    (`gtao.rs`) works out ambient occlusion from that depth. With `--ao off` the
//!    GTAO pass is empty.
//! 2. The main pass draws the scene into the HDR texture (`Rgba16Float`, 16-bit floats
//!    per channel). "HDR" (high dynamic range) means a colour may be brighter than 1:
//!    a sunlit wall can be 5, a dark corner 0.01. An 8-bit texture would cut every
//!    value above 1 off, so the next pass could no longer tell 1 from 5. It shades
//!    the solid items only where they are the nearest surface, then draws masked
//!    items, and last the sky (`environment.rs`) wherever no surface was drawn.
//!    With TAA the projection is moved by a different sub-pixel offset each frame.
//! 3. The TAA pass (`taa.rs`), a compute pass, blends the HDR texture into the history
//!    of earlier frames, found again from depth and last frame's camera, and writes
//!    the result into one of two history textures. With `--aa off` it is empty, and
//!    the next passes read the HDR texture itself.
//! 4. The bloom pass (`bloom.rs`), a compute pass, mixes a blurred copy of that image
//!    into it, written into a texture of its own. With `--bloom 0` it is empty, and
//!    the next passes read the image before it.
//! 5. The exposure pass (`exposure.rs`), a compute pass, meters that image for auto
//!    exposure; the CPU reads its histogram back a frame or two later.
//! 6. The tone mapping pass (`tonemap.wgsl`) reads that image, applies the
//!    exposure and a tone curve that squeezes any brightness into 0 to 1, and writes
//!    the result into the output texture (the window's surface or the capture image).
//!
//! The code is split by who owns what:
//! - `Renderer` only draws. It is given a texture view to draw into, a time and a
//!   camera, and knows nothing about windows or input. Window, capture and bench modes all use it.
//! - `WindowRenderer` owns the window, the surface, presenting and the FPS title.
//! - `capture.rs` owns the offscreen texture, reading the image back and bench mode.
//! - `timing.rs` measures how long the GPU takes for each pass (timestamp queries).

use std::sync::Arc;
use std::time::Instant;

// `DeviceExt` is a trait that adds `create_buffer_init` to `Device`.
// In Rust, a trait's methods can only be called when the trait is imported.
use wgpu::util::DeviceExt;
use winit::window::{CursorGrabMode, Window};

use crate::bloom::{self, Bloom};
use crate::brdf::{self, Sun};
use crate::camera::Camera;
use crate::environment::{self, Environment, Sh9, SkyPass};
use crate::exposure::{self, ExposureMeter};
use crate::gtao::Gtao;
use crate::math::Mat4;
use crate::mips::mip_chain;
use crate::parallel;
use crate::probes::{ProbeSetup, ProbeTextures};
use crate::scene::{AlphaMode, Encoding, Image, ImageId, Material, Scene};
use crate::shadow::{self, ShadowMap};
use crate::taa::{self, Taa};
use crate::timing::{GpuFrameTimes, GpuTimer};
use crate::tonemap::{Ev100, Tone};
use crate::vertex::Vertex;

const TITLE: &str = "Rust GPU Renderer";

// 32-bit float depth: one number per pixel, from 0 (near) to 1 (far).
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

// The format of the HDR texture the main pass draws into: red, green, blue and alpha,
// each a 16-bit float ("half"). A half holds values up to 65504 with about 3 decimal
// digits of precision at any brightness, which is plenty for colours, at half the
// memory and bandwidth of 32-bit floats. It is linear light, not sRGB: the sRGB
// encoding happens only once, when the tone mapping pass writes the output.
const HDR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

// The camera's vertical field of view, in degrees.
pub const FOV_Y_DEGREES: f32 = 45.0;

// Anything closer than the near plane is cut away. The scene is scaled to a 3-unit
// box, so in Sponza 0.01 is about 10 cm. With 0.1 (about 1 m), a wall the camera
// walked up to vanished and showed what was behind it.
pub(crate) const NEAR: f32 = 0.01;
pub(crate) const FAR: f32 = 100.0;

// The names of the passes we time, in the order a frame runs them.
// A pass's index in this list is what `pass_writes` takes. With `--ao off` the
// GTAO pass is empty, with `--aa off` the TAA pass and with `--bloom 0` the bloom
// pass, so every frame times the same passes.
const PASS_NAMES: &[&str] = &[
    "shadow", "prepass", "gtao", "main", "taa", "bloom", "exposure", "tonemap",
];
const SHADOW_PASS: usize = 0;
const PREPASS_PASS: usize = 1;
const GTAO_PASS: usize = 2;
const MAIN_PASS: usize = 3;
const TAA_PASS: usize = 4;
const BLOOM_PASS: usize = 5;
const EXPOSURE_PASS: usize = 6;
const TONEMAP_PASS: usize = 7;

/// The frame's effects that can be turned off, each with its flag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Effects {
    /// `--ao on|off`: ambient occlusion from the depth buffer (gtao.rs).
    pub ao: bool,
    /// `--aa taa|off`: temporal anti-aliasing (taa.rs).
    pub taa: bool,
    /// `--bloom K`: how much of the blurred frame is mixed in (bloom.rs); 0 is off.
    pub bloom: f32,
}

impl Default for Effects {
    fn default() -> Effects {
        Effects {
            ao: true,
            taa: true,
            bloom: bloom::DEFAULT_INTENSITY,
        }
    }
}

/// The tone mapping settings as the shader reads them from its uniform buffer.
/// Must match `ToneParams` in tonemap.wgsl: 4 + 4 + 8 = 16 bytes.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ToneParams {
    exposure_ev: f32,
    /// The curve's number, from `ToneCurve::as_u32`.
    curve: u32,
    /// Unused. Uniform buffers are read in blocks of 16 bytes, so we fill the block.
    pad: [u32; 2],
}

const _: () = assert!(size_of::<ToneParams>() == 16);

impl ToneParams {
    fn new(tone: Tone) -> ToneParams {
        ToneParams {
            exposure_ev: tone.exposure_ev,
            curve: tone.curve.as_u32(),
            pad: [0; 2],
        }
    }
}

/// What one draw (one instance) needs, as the shader reads it from the storage buffer.
/// Must match `DrawData` in shader.wgsl: 64 + 64 = 128 bytes, with no gaps.
/// `#[repr(C)]` keeps the fields in this order, like `Vertex`.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct DrawData {
    mvp: Mat4,
    model: Mat4,
}

// Checked when the program compiles: a wrong size would make the shader read every
// instance after the first from the wrong place.
const _: () = assert!(size_of::<DrawData>() == 128);

/// The camera and lights of one frame, as the shader reads them from a uniform
/// buffer. Must match `Frame` in shader.wgsl: three 16-byte slots, each a vec3 and
/// one f32, then 9 vec4, a mat4 and one more slot. Light values are pre-exposed: multiplied by
/// `brdf::exposure`.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct FrameParams {
    camera_position: [f32; 3],
    /// For emissive textures, which are in nits and not pre-exposed.
    exposure: f32,
    /// Toward the sun, length 1.
    sun_direction: [f32; 3],
    /// The prefiltered sky cube's stored values to pre-exposed HDR values.
    stored_to_hdr: f32,
    sun_illuminance: [f32; 3],
    /// How far a point moves along its normal before the shadow map lookup, in
    /// world units (`shadow::NORMAL_OFFSET_TEXELS` texels).
    shadow_normal_offset: f32,
    /// `environment::irradiance_coefficients` of the sky, pre-exposed; w unused.
    sky_sh: [[f32; 4]; 9],
    /// World space to the shadow map's clip space (`shadow::fit_sun`).
    sun_view_proj: Mat4,
    /// Added to the material textures' mip level: `taa::MIP_BIAS` with TAA, else 0.
    mip_bias: f32,
    /// Unused: fills the last 16-byte slot.
    pad: [f32; 3],
}

const _: () = assert!(size_of::<FrameParams>() == 272);

/// One material's constants, as the shader reads them from a uniform buffer. Must
/// match `Material` in shader.wgsl: 48 bytes.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MaterialParams {
    base_color: [f32; 4],
    emissive: [f32; 3],
    /// 0 for opaque materials, which never discard.
    alpha_cutoff: f32,
    metallic: f32,
    roughness: f32,
    /// 0 when the material has no normal map: the white texture bound in its place
    /// then gives the plain normal.
    normal_scale: f32,
    occlusion_strength: f32,
}

const _: () = assert!(size_of::<MaterialParams>() == 48);

impl MaterialParams {
    fn new(material: &Material) -> MaterialParams {
        MaterialParams {
            base_color: material.base_color,
            emissive: material.emissive_factor,
            alpha_cutoff: match material.alpha {
                AlphaMode::Opaque => 0.0,
                AlphaMode::Mask { cutoff } => cutoff,
            },
            metallic: material.metallic_factor,
            roughness: material.roughness_factor,
            normal_scale: material.normal_texture.map_or(0.0, |t| t.scale),
            occlusion_strength: material.occlusion_texture.map_or(0.0, |t| t.strength),
        }
    }
}

/// Where one mesh sits inside the shared vertex and index buffers.
struct MeshRange {
    /// The position of the mesh's first index in the index buffer.
    first_index: u32,
    /// How many indices the mesh has (3 per triangle).
    index_count: u32,
    /// The position of the mesh's first vertex in the vertex buffer. The mesh's
    /// indices start at 0, and the GPU adds this number to each one.
    base_vertex: i32,
}

/// What the renderer keeps of each instance in the scene.
struct DrawItem {
    /// The position of the instance's mesh in `Renderer::meshes`.
    mesh: usize,
    transform: Mat4,
    /// The position of the mesh's material in the scene, which is also the position
    /// of its bind group in `Renderer::material_bind_groups`.
    material: usize,
}

/// What `open_gpu` returns: the chosen GPU and our open connection to it.
pub struct Gpu {
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// For example "NVIDIA GeForce RTX 3090 | Dx12 | driver 581.57".
    pub label: String,
}

/// Creates the wgpu instance.
///
/// `with_env` lets you choose the backend with the WGPU_BACKEND
/// environment variable, for example `vulkan` or `dx12`.
/// With no variable set, wgpu picks the best one for this platform.
///
/// DX12 compiles shaders with the DXC built into the exe (`static-dxc`), not
/// FXC or a `dxcompiler.dll` next to the exe: FXC took 16 to 25 s on a
/// loop-heavy shader that DXC compiled in 0.8 s, and the exe must need nothing
/// installed. `WGPU_DX12_COMPILER` can still override it, for comparisons.
pub fn create_instance() -> wgpu::Instance {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::StaticDxc;
    wgpu::Instance::new(desc.with_env())
}

/// Picks a GPU and opens a device on it. Both window mode and capture mode use this.
///
/// `surface` is the window's surface, so that wgpu picks a GPU that can draw to it.
/// That is why window mode must create the surface before calling this.
/// Capture mode has no window, so it passes `None`.
///
/// This is `async` because finding a GPU and opening a device can take time.
/// Callers wait for it with `pollster::block_on`.
pub async fn open_gpu(
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'_>>,
) -> Result<Gpu, String> {
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: surface,
            ..Default::default()
        })
        .await
        .map_err(|e| format!("no GPU adapter found: {e}"))?;

    let info = adapter.get_info();
    let mut label = format!("{} | {:?}", info.name, info.backend);
    // Some backends (DX12, for example) don't report a driver version.
    if !info.driver_info.is_empty() {
        label.push_str(&format!(" | driver {}", info.driver_info));
    }
    println!("Using GPU: {label}");

    // Features are optional extras that a device has only if we ask for them when we
    // open it. Asking for one the adapter lacks makes `request_device` fail, so we ask
    // for timestamp queries (used to time the GPU) only when the adapter has them.
    // `&` on two feature sets keeps only the features that are in both.
    let required_features = adapter.features() & wgpu::Features::TIMESTAMP_QUERY;
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor {
            required_features,
            ..Default::default()
        })
        .await
        .map_err(|e| format!("failed to create device: {e}"))?;

    Ok(Gpu {
        adapter,
        device,
        queue,
        label,
    })
}

/// Draws the scene. It owns only what drawing needs, and draws into any texture
/// view it is given, so it works the same for a window and for an offscreen image.
pub struct Renderer {
    // `pub` because the owner (window or capture) also needs the device and queue,
    // for example to configure the surface or to copy the image back.
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    // The pipelines of the shadow and main passes, see `create_pipelines`.
    pipelines: ScenePipelines,
    // The sun's shadow map, drawn by the shadow pass and read by the main pass.
    shadow: ShadowMap,
    // World space to the shadow map, fitted once around the scene.
    sun_fit: shadow::SunFit,
    // The vertices and indices of every mesh, one mesh after the other.
    vertex_buffer: wgpu::Buffer,
    index_buffer: wgpu::Buffer,
    // Where each mesh sits in those two buffers, in the scene's mesh order.
    meshes: Vec<MeshRange>,
    // One per scene instance, in the scene's order. Item `i` is drawn as instance `i`.
    items: Vec<DrawItem>,
    // The order to draw the items in, as positions in `items`: first the opaque
    // ones, then the masked ones, each list sorted by material. Built once.
    opaque_order: Vec<usize>,
    masked_order: Vec<usize>,
    // Bind group 1 for each scene material: its constants, textures and the sampler.
    material_bind_groups: Vec<wgpu::BindGroup>,
    // Moves and scales the whole scene so it sits at the origin and fits the view.
    fit_model: Mat4,
    // One `DrawData` per item, rewritten every frame.
    draw_buffer: wgpu::Buffer,
    // The camera and lights (`FrameParams`), rewritten every frame.
    frame_buffer: wgpu::Buffer,
    draw_bind_group: wgpu::BindGroup,
    // The sun, from `env`: the one cut out of the sky photo, or `--sun`.
    sun: Sun,
    // The sky's diffuse light in nits, as the shader's `sky_irradiance` reads it
    // before pre-exposure.
    sky_sh: Sh9,
    // Draws the sky behind the scene, last in the main pass.
    sky: SkyPass,
    // We only keep the view. The view keeps its texture alive.
    depth_view: wgpu::TextureView,
    // The HDR texture the main pass draws into and the tone mapping pass reads.
    hdr_view: wgpu::TextureView,
    // The tone mapping pass: its pipeline, the layout of its bind groups (kept to make
    // new ones when the textures are made again on resize), one bind group for each
    // image it may read (`Source`), and the settings buffer.
    tonemap_pipeline: wgpu::RenderPipeline,
    tonemap_layout: wgpu::BindGroupLayout,
    tonemap_bind_groups: [wgpu::BindGroup; 4],
    tone_buffer: wgpu::Buffer,
    // The settings last written to `tone_buffer`, and the exposure mode.
    tone: Tone,
    // The EV100 the next frame pre-exposes its lights with: the manual one, or the
    // metered one, moving toward the meter's target.
    ev100: f32,
    // Meters each frame's HDR texture for auto exposure.
    meter: ExposureMeter,
    // The output format, for the frames `settle_exposure` draws and throws away.
    format: wgpu::TextureFormat,
    // The size of the image we draw. The aspect ratio comes from it.
    width: u32,
    height: u32,
    // Times each pass on the GPU. `None` when the device has no timestamp queries.
    timer: Option<GpuTimer>,
    // `--probes-debug`: the scene shows only its diffuse probe light, on black.
    probes_debug: bool,
    // Ambient occlusion from the depth buffer, read by the main pass.
    gtao: Gtao,
    // Temporal anti-aliasing after the main pass, and its history.
    taa: Taa,
    // Bloom after TAA, into its own texture.
    bloom: Bloom,
    // The effects drawn, set with `set_effects`.
    effects: Effects,
}

impl Renderer {
    /// Sets up everything needed to draw, and uploads the scene to the GPU.
    ///
    /// It takes the device and queue by value: the `Renderer` becomes their owner.
    /// The scene is only borrowed (`&Scene`): its data is copied into GPU buffers,
    /// so the renderer does not need to keep it.
    /// `format` is the color format of the output textures `draw` writes into (the
    /// window's surface or the capture image). The tone mapping pipeline is built for
    /// it, so `draw` must always get a view with this format. The scene itself is
    /// drawn into the renderer's own HDR texture, whatever `format` is.
    /// The tone mapping starts at `Tone::default()`. Change it with `set_tone`.
    /// `env` is the sky drawn behind the scene, and its sun lights the scene. A sky
    /// without a sun (`--env uniform:<nits>`) gives no sunlight. `probes` are
    /// uploaded for the shader, which lights the scene from them unless their mode is
    /// `Off`.
    pub fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        format: wgpu::TextureFormat,
        (width, height): (u32, u32),
        scene: &Scene,
        env: &Environment,
        probes: ProbeSetup,
    ) -> Result<Renderer, String> {
        if scene.instances.is_empty() {
            return Err("the scene has nothing to draw (no instances)".to_string());
        }

        // The sky first: building its cube waits for the GPU, and before the scene's
        // textures are queued that wait (and the time it prints) covers only the sky.
        let sky = SkyPass::new(&device, &queue, env, HDR_FORMAT, DEPTH_FORMAT)?;
        let probe_textures = ProbeTextures::new(&device, &queue, probes.volume, probes.mode);

        let fit_model = scene.fit_transform();
        let (min, max) = scene.bounds();
        let size = max - min;
        let longest = size.x.max(size.y).max(size.z);

        // The sun's shadow map covers the scene's box after the fit above. The fit
        // only moves and scales evenly, so the box stays a box.
        let sun = env.sun.unwrap_or(Sun {
            illuminance: 0.0,
            ..Sun::default()
        });
        let sun_fit = shadow::fit_sun(
            sun.direction,
            fit_model.transform_point(min),
            fit_model.transform_point(max),
        );
        let shadow = ShadowMap::new(&device);
        println!(
            "Shadow map: {0}x{0}, one texel {1:.4} scene units ({2:.3}% of the scene's longest side)",
            shadow::MAP_SIZE,
            sun_fit.texel_size * longest / 3.0,
            sun_fit.texel_size / 3.0 * 100.0
        );

        // Put all meshes into one vertex list and one index list, one after the other.
        // One big buffer of each means the draw loop never switches buffers: each draw
        // only says which part of them to use. Switching buffers costs CPU time, and
        // Sponza has 103 meshes. Each mesh keeps its own 0-based indices, and the draw
        // call's `base_vertex` says where its vertices start.
        let mut vertices: Vec<Vertex> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        let mut meshes = Vec::with_capacity(scene.meshes.len());
        for mesh in &scene.meshes {
            meshes.push(MeshRange {
                first_index: indices.len() as u32,
                index_count: mesh.indices.len() as u32,
                base_vertex: vertices.len() as i32,
            });
            vertices.extend_from_slice(&mesh.vertices);
            indices.extend_from_slice(&mesh.indices);
        }

        // For each instance, keep what drawing it needs. The material lookup happens
        // here, once, rather than every frame.
        let items: Vec<DrawItem> = scene
            .instances
            .iter()
            .map(|instance| DrawItem {
                mesh: instance.mesh.0 as usize,
                transform: instance.transform,
                material: scene.meshes[instance.mesh.0 as usize].material.0 as usize,
            })
            .collect();

        // The draw order. Opaque items go first, so masked ones, drawn later, are
        // hidden by the depth test wherever something solid is in front of them.
        // Within each list, items with the same material sit next to each other,
        // so the draw loop changes bind group 1 only when the material changes.
        // `sort_by_key` is stable: items with the same material keep the scene's order.
        let (mut masked_order, mut opaque_order): (Vec<usize>, Vec<usize>) = (0..items.len())
            .partition(|&i| {
                let material = &scene.materials[items[i].material];
                matches!(material.alpha, AlphaMode::Mask { .. })
            });
        opaque_order.sort_by_key(|&i| items[i].material);
        masked_order.sort_by_key(|&i| items[i].material);

        // Copy the mesh data into GPU memory. `bytemuck::cast_slice` views our
        // `&[Vertex]` as `&[u8]` (raw bytes) without copying anything on the CPU.
        // `usage` says what the buffer is for. Using it any other way is an error.
        let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("vertex buffer"),
            contents: bytemuck::cast_slice(&vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let index_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("index buffer"),
            contents: bytemuck::cast_slice(&indices),
            usage: wgpu::BufferUsages::INDEX,
        });

        // The draw buffer holds one `DrawData` per instance. It is a storage buffer, not
        // a uniform buffer: uniform buffers are small (64 KiB is the usual limit) and
        // the shader must know their size, while a storage buffer can be large and the
        // shader reads it as an array of any length. COPY_DST means we're allowed to
        // write new data into it later, which we do every frame. Its size is fixed here,
        // because the number of instances doesn't change after loading.
        let draw_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("draw data buffer"),
            size: (items.len() * size_of::<DrawData>()) as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // The camera and lights, written every frame by `draw`.
        let frame_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame buffer"),
            size: size_of::<FrameParams>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // A bind group layout describes the shape: "binding 0 is a read-only storage
        // buffer, used by the vertex shader". The bind group fills that shape with our
        // buffers. The fragment shader reads the rest: binding 1, the frame's camera
        // and lights, and the sky light: the prefiltered cube (2), the DFG table (3)
        // and their sampler (4).
        let sky_texture_entry = |binding, view_dimension| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension,
                multisampled: false,
            },
            count: None,
        };
        let draw_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("draw data layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // The shadow pass's vertex shader reads the sun's matrix from it.
                wgpu::BindGroupLayoutEntry {
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ..uniform_entry(1)
                },
                sky_texture_entry(2, wgpu::TextureViewDimension::Cube),
                sky_texture_entry(3, wgpu::TextureViewDimension::D2),
                // The probe volume: its grid (5) and two atlases (6, 7), read
                // with the sky's sampler.
                uniform_entry(5),
                sky_texture_entry(6, wgpu::TextureViewDimension::D2Array),
                sky_texture_entry(7, wgpu::TextureViewDimension::D2Array),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let draw_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("draw data bind group"),
            layout: &draw_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: draw_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: frame_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&sky.light.specular),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&sky.light.dfg),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Sampler(&sky.light.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: probe_textures.params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(&probe_textures.irradiance),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: wgpu::BindingResource::TextureView(&probe_textures.depth),
                },
            ],
        });

        // Upload every scene image as a texture with all its mip levels, and keep a
        // view of each. Making Sponza's mipmaps takes about 1 s on one core, so every
        // core makes and uploads its share (wgpu's device and queue can be used from
        // several threads). A texture a material lacks is a 1x1 white one: the shader
        // multiplies each texture by a material factor, and white (1.0) leaves the
        // factor as it is. That way one shader serves every material.
        let image_views: Vec<wgpu::TextureView> =
            parallel::map(&scene.images, |image| upload_image(&device, &queue, image));
        let white = Image {
            width: 1,
            height: 1,
            rgba8: vec![255; 4],
            encoding: Encoding::Srgb,
        };
        let white_view = upload_image(&device, &queue, &white);

        // One sampler for every texture.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("texture sampler"),
            // Past the edge (UV below 0 or above 1), start the texture again.
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            // Blend the 4 nearest pixels when the texture is enlarged or shrunk...
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            // ...and also blend the two nearest mip levels ("trilinear" filtering),
            // so there is no visible line where one level hands over to the next.
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            // A floor seen at a low angle is squashed on screen in one direction
            // only. Plain mipmapping picks a level for the squashed direction and
            // blurs the other. Anisotropic filtering takes up to 16 reads along the
            // squashed direction instead, which keeps the far floor sharp.
            anisotropy_clamp: 16,
            ..Default::default()
        });

        // Every material's constants in one uniform buffer, one material per slot. A
        // bind group may only start at a multiple of the device's uniform offset
        // alignment (256 bytes on most GPUs), so each slot is that big.
        let alignment = device.limits().min_uniform_buffer_offset_alignment as usize;
        let slot = size_of::<MaterialParams>().next_multiple_of(alignment);
        let mut material_bytes = vec![0u8; slot * scene.materials.len()];
        for (bytes, material) in material_bytes.chunks_exact_mut(slot).zip(&scene.materials) {
            let params = MaterialParams::new(material);
            bytes[..size_of::<MaterialParams>()].copy_from_slice(bytemuck::bytes_of(&params));
        }
        let material_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("material buffer"),
            contents: &material_bytes,
            usage: wgpu::BufferUsages::UNIFORM,
        });

        // Group 1: one material's constants (binding 0), its base colour,
        // metallic-roughness, normal, occlusion and emissive textures (bindings 1 to
        // 5) and the sampler (binding 6). Only the fragment shader reads them.
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                // `filterable` lets a sampler blend between pixels.
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let material_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("material layout"),
            entries: &[
                uniform_entry(0),
                texture_entry(1),
                texture_entry(2),
                texture_entry(3),
                texture_entry(4),
                texture_entry(5),
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let material_bind_groups: Vec<wgpu::BindGroup> = scene
            .materials
            .iter()
            .enumerate()
            .map(|(i, material)| {
                let view = |id: Option<ImageId>| match id {
                    Some(id) => &image_views[id.0 as usize],
                    None => &white_view,
                };
                let textures = [
                    material.base_color_texture,
                    material.metallic_roughness_texture,
                    material.normal_texture.map(|t| t.image),
                    material.occlusion_texture.map(|t| t.image),
                    material.emissive_texture,
                ];
                let mut entries = vec![wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &material_buffer,
                        offset: (i * slot) as wgpu::BufferAddress,
                        size: wgpu::BufferSize::new(size_of::<MaterialParams>() as u64),
                    }),
                }];
                entries.extend(textures.iter().zip(1..).map(|(&id, binding)| {
                    wgpu::BindGroupEntry {
                        binding,
                        resource: wgpu::BindingResource::TextureView(view(id)),
                    }
                }));
                entries.push(wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                });
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("material bind group"),
                    layout: &material_layout,
                    entries: &entries,
                })
            })
            .collect();

        let depth_view = create_depth_view(&device, width, height);
        let hdr_view = create_hdr_view(&device, width, height);
        let gtao = Gtao::new(
            &device,
            &queue,
            &depth_view,
            (width, height),
            FOV_Y_DEGREES.to_radians(),
            (NEAR, FAR),
        );
        // The scene pipelines draw into the HDR texture, so they are built for its format.
        let pipelines = create_pipelines(
            &device,
            HDR_FORMAT,
            &draw_layout,
            &material_layout,
            &shadow.layout,
            gtao.scene_layout(),
            probes.debug,
        );

        // The tone mapping settings live in a small uniform buffer. A uniform buffer
        // suits a few values that every pixel reads. We only write it when the
        // settings change (`set_tone`), not every frame.
        let tone = Tone::default();
        let tone_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("tone settings buffer"),
            contents: bytemuck::bytes_of(&ToneParams::new(tone)),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        // Binding 0: the HDR texture. Binding 1: the settings. Only the fragment
        // shader reads them.
        let tonemap_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tonemap layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        // The shader reads pixels with `textureLoad`, never through a
                        // sampler, so it doesn't need a texture that can be filtered.
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let taa = Taa::new(&device, &hdr_view, &depth_view, (width, height));
        let bloom = Bloom::new(&device, &frames(&hdr_view, &taa), (width, height));
        let images = scene_images(&hdr_view, &taa, &bloom);
        let tonemap_bind_groups = images
            .map(|image| create_tonemap_bind_group(&device, &tonemap_layout, image, &tone_buffer));
        let meter = ExposureMeter::new(&device, &images);
        let start = Instant::now();
        let tonemap_pipeline = create_tonemap_pipeline(&device, format, &tonemap_layout);
        println!(
            "Tonemap pipeline compiled in {:.1} ms",
            start.elapsed().as_secs_f64() * 1000.0
        );

        // `then` turns `true` into `Some(timer)` and `false` into `None`.
        let timer = device
            .features()
            .contains(wgpu::Features::TIMESTAMP_QUERY)
            .then(|| GpuTimer::new(&device, &queue, PASS_NAMES));

        Ok(Renderer {
            device,
            queue,
            pipelines,
            shadow,
            sun_fit,
            vertex_buffer,
            index_buffer,
            meshes,
            items,
            opaque_order,
            masked_order,
            material_bind_groups,
            fit_model,
            draw_buffer,
            frame_buffer,
            draw_bind_group,
            sun,
            sky_sh: environment::irradiance_coefficients(&env.sh),
            sky,
            depth_view,
            hdr_view,
            tonemap_pipeline,
            tonemap_layout,
            tonemap_bind_groups,
            tone_buffer,
            tone,
            ev100: tone.ev100.fixed_or_default(),
            meter,
            format,
            width,
            height,
            timer,
            probes_debug: probes.debug,
            gtao,
            taa,
            bloom,
            effects: Effects::default(),
        })
    }

    /// The last frame before tone mapping (`Rgba16Float`, pre-exposed linear light),
    /// which `--capture-hdr` reads back: the main pass's HDR texture, or with TAA the
    /// history the resolve wrote, or with bloom the bloom pass's output.
    pub fn hdr_texture(&self) -> &wgpu::Texture {
        if self.effects.bloom > 0.0 {
            self.bloom.output_texture()
        } else if self.effects.taa {
            self.taa.current_texture()
        } else {
            self.hdr_view.texture()
        }
    }

    /// The depth buffer of the last frame (`Depth32Float`), for `--pan-ages`.
    pub fn depth_texture(&self) -> &wgpu::Texture {
        self.depth_view.texture()
    }

    /// Which of `scene_images` the exposure meter and the tone mapping pass read.
    fn source(&self) -> usize {
        if self.effects.bloom > 0.0 {
            3
        } else {
            self.frame_source()
        }
    }

    /// Which of `frames` the bloom pass reads.
    fn frame_source(&self) -> usize {
        if self.effects.taa {
            1 + self.taa.current()
        } else {
            0
        }
    }

    /// The current tone mapping settings.
    pub fn tone(&self) -> Tone {
        self.tone
    }

    /// Changes the exposure and tone curve used from the next `draw` on. A manual
    /// EV100 applies at once; auto exposure goes on from the current EV100.
    pub fn set_tone(&mut self, tone: Tone) {
        // Most calls change nothing, so skip the upload then.
        if tone == self.tone {
            return;
        }
        if let Ev100::Manual(ev100) = tone.ev100 {
            self.ev100 = ev100;
        }
        self.tone = tone;
        // Queued like every `write_buffer`: it lands before the next frame's draws.
        self.queue.write_buffer(
            &self.tone_buffer,
            0,
            bytemuck::bytes_of(&ToneParams::new(tone)),
        );
    }

    /// The EV100 the next frame is pre-exposed with: the manual one, or the metered one.
    pub fn ev100(&self) -> f32 {
        self.ev100
    }

    /// The effects drawn from the next `draw` on. Turning TAA on starts a new history.
    pub fn set_effects(&mut self, effects: Effects) {
        if effects.taa != self.effects.taa {
            self.taa.reset();
        }
        self.effects = effects;
    }

    pub fn effects(&self) -> Effects {
        self.effects
    }

    /// With auto exposure, meters `SETTLE_FRAMES` frames seen from `camera`, waiting
    /// for each one's histogram and jumping straight to its target, so the first frame
    /// that is kept is already exposed for the scene, with no fade from EV100 15 (UE5
    /// does the same on a camera cut). The frames are drawn into a texture that is
    /// thrown away. Prints the EV100 after each frame. Does nothing with a manual EV100.
    pub fn settle_exposure(&mut self, camera: &Camera) -> Result<(), String> {
        if self.tone.ev100 != Ev100::Auto {
            return Ok(());
        }
        let start = Instant::now();
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("exposure settle target"),
            size: wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut steps = vec![format!("{:.2}", self.ev100)];
        for _ in 0..exposure::SETTLE_FRAMES {
            self.draw(&view, camera, 0.0);
            self.device
                .poll(wgpu::PollType::wait_indefinitely())
                .map_err(|e| format!("waiting for the GPU failed: {e}"))?;
            if !self.meter.read(&self.device) {
                return Err("the exposure histogram did not come back".to_string());
            }
            if let Some(target) = self.meter.target {
                self.ev100 = target;
            }
            steps.push(format!("{:.2}", self.ev100));
        }
        // The history holds frames at the old exposures: start again, as on a cut.
        self.taa.reset();
        println!(
            "Auto exposure: EV100 {:.2}, settled over {} frames ({}) in {:.0} ms",
            self.ev100,
            exposure::SETTLE_FRAMES,
            steps.join(" -> "),
            start.elapsed().as_secs_f64() * 1000.0
        );
        Ok(())
    }

    /// True when this renderer can time the GPU (the device has timestamp queries).
    pub fn has_gpu_timer(&self) -> bool {
        self.timer.is_some()
    }

    /// The GPU times of the latest timed frame, if they arrived since the last call.
    ///
    /// Never blocks. The GPU finishes a frame some time after we submit it, so a
    /// frame's times show up one or more frames later, and most calls return `None`.
    /// Always `None` when the device has no timestamp queries.
    pub fn gpu_times(&mut self) -> Option<GpuFrameTimes> {
        self.timer.as_mut()?.read(&self.device)
    }

    /// Changes the size of the image we draw.
    pub fn resize(&mut self, width: u32, height: u32) {
        // A minimised window has size 0, and wgpu does not allow 0-sized textures.
        if width == 0 || height == 0 {
            return;
        }
        self.width = width;
        self.height = height;
        // The depth buffer, the HDR texture and the TAA history must be the same size
        // as the image, so make new ones; the history starts again. The tone mapping
        // bind groups and the meter point at the old textures, so they need new ones too.
        self.depth_view = create_depth_view(&self.device, width, height);
        self.hdr_view = create_hdr_view(&self.device, width, height);
        self.gtao
            .resize(&self.device, &self.queue, &self.depth_view, (width, height));
        self.taa.resize(
            &self.device,
            &self.hdr_view,
            &self.depth_view,
            (width, height),
        );
        self.bloom.resize(
            &self.device,
            &frames(&self.hdr_view, &self.taa),
            (width, height),
        );
        let images = scene_images(&self.hdr_view, &self.taa, &self.bloom);
        self.tonemap_bind_groups = images.map(|image| {
            create_tonemap_bind_group(&self.device, &self.tonemap_layout, image, &self.tone_buffer)
        });
        self.meter.set_sources(&self.device, &images);
    }

    /// Draws one frame into `view`, seen from `camera`, `dt` seconds after the last
    /// one (how far auto exposure moves toward its target; 0 holds it).
    ///
    /// `view` must have the format and size this renderer was set up for.
    /// The caller decides what happens to the image afterwards (show it or save it).
    /// The scene is drawn into the HDR texture first, metered for auto exposure, then
    /// tone mapped into `view`.
    pub fn draw(&mut self, view: &wgpu::TextureView, camera: &Camera, dt: f32) {
        let auto = self.tone.ev100 == Ev100::Auto;
        if auto {
            // The latest histogram is from a frame or two ago: pre-exposing with last
            // frame's EV100 keeps the HDR values in range, as the phase 3 plan asks.
            self.meter.read(&self.device);
            if let Some(target) = self.meter.target {
                self.ev100 = exposure::adapt(self.ev100, target, dt);
            }
        }
        // Work out this frame's matrices for every instance and copy them all into the
        // draw buffer with one write. `write_buffer` is queued, so it happens before
        // the draws we submit below.
        // With TAA every frame is drawn a fraction of a pixel to the side.
        let jitter = self
            .effects
            .taa
            .then(|| taa::jitter_matrix(self.taa.jitter(), (self.width, self.height)));
        let draws = self.draw_data(camera, jitter);
        self.queue
            .write_buffer(&self.draw_buffer, 0, bytemuck::cast_slice(&draws));
        self.queue.write_buffer(
            &self.frame_buffer,
            0,
            bytemuck::bytes_of(&self.frame_params(camera)),
        );
        self.sky.write(
            &self.queue,
            camera,
            FOV_Y_DEGREES.to_radians(),
            self.width as f32 / self.height as f32,
            &self.sun,
            brdf::exposure(self.ev100),
        );

        // We record GPU commands into an encoder. Nothing runs until we submit.
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame encoder"),
            });

        // The shadow pass: every solid and masked item, seen from the sun, into the
        // shadow map's depth. It has no colour target.
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow pass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        // The main pass reads it.
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: self.timer.as_ref().and_then(|t| t.pass_writes(SHADOW_PASS)),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.draw_bind_group, &[]);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
            if !self.opaque_order.is_empty() {
                pass.set_pipeline(&self.pipelines.shadow);
                for &i in &self.opaque_order {
                    self.draw_item(&mut pass, i);
                }
            }
            self.draw_with_materials(&mut pass, &self.pipelines.shadow_masked, &self.masked_order);
        }

        // The depth prepass: the solid items write only depth, which leaves the nearest
        // depth of every pixel in the buffer before anything is shaded. Sponza hides
        // many surfaces behind others, and without it the costly shader ran for each
        // of them. Its pipeline has no material group. It is a pass of its own, so the
        // GTAO pass can read the depth before the main pass shades.
        let ao = self.effects.ao;
        let taa_on = self.effects.taa;
        let timer = self.timer.as_ref();
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("prepass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        // Start every pixel at 1.0, the furthest possible depth.
                        load: wgpu::LoadOp::Clear(1.0),
                        // The GTAO pass and the main pass read it.
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: timer.and_then(|t| t.pass_writes(PREPASS_PASS)),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if !self.opaque_order.is_empty() {
                pass.set_bind_group(0, &self.draw_bind_group, &[]);
                pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
                pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                pass.set_pipeline(&self.pipelines.prepass);
                for &i in &self.opaque_order {
                    self.draw_item(&mut pass, i);
                }
            }
        }

        // Ambient occlusion from that depth. With `--ao off` the pass is empty, so
        // every frame still times the same passes.
        let gtao_writes = timer.and_then(|t| t.compute_pass_writes(GTAO_PASS));
        if ao {
            self.gtao.encode(&mut encoder, gtao_writes);
        } else {
            encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("gtao pass"),
                timestamp_writes: gtao_writes,
            });
        }

        // The extra `{ }` block ends the render pass before `encoder.finish()`.
        // The pass borrows the encoder, and Rust won't let us use the encoder
        // again until that borrow is over.
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.hdr_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        // The sky covers every pixel no surface covers, so this grey
                        // never shows. Clearing still tells the GPU it need not load
                        // the old contents. The probe debug view draws no sky: its
                        // background stays black, as in the reference's light
                        // components it is scored against.
                        load: wgpu::LoadOp::Clear(if self.probes_debug {
                            wgpu::Color::BLACK
                        } else {
                            wgpu::Color {
                                r: 0.05,
                                g: 0.05,
                                b: 0.08,
                                a: 1.0,
                            }
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        // Keep what the prepass drew.
                        load: wgpu::LoadOp::Load,
                        // The TAA pass reprojects from it, masked items included, and
                        // `--pan-ages` reads it back.
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                // Asks the GPU to write its clock when the pass begins and when it ends.
                timestamp_writes: timer.and_then(|t| t.pass_writes(MAIN_PASS)),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            // Group 0 matches `@group(0)` in the shader. Both pipelines share one
            // layout, so it stays set when the pipeline changes.
            pass.set_bind_group(0, &self.draw_bind_group, &[]);
            // Group 2, the shadow map, and group 3, the AO texture, for the opaque and
            // masked pipelines.
            pass.set_bind_group(2, &self.shadow.bind_group, &[]);
            pass.set_bind_group(3, self.gtao.scene_group(ao), &[]);
            // Slot 0 matches the first entry in the pipeline's `buffers` list.
            // `slice(..)` means "the whole buffer".
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            // Uint32 must match the `u32` type of `Mesh::indices`.
            pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
            self.draw_with_materials(&mut pass, &self.pipelines.opaque, &self.opaque_order);
            self.draw_with_materials(&mut pass, &self.pipelines.masked, &self.masked_order);
            // The sky fills every pixel that no surface covers.
            if !self.probes_debug {
                self.sky.draw(&mut pass);
            }
        }

        // TAA blends this frame into the history. With `--aa off` the pass is empty.
        let taa_writes = timer.and_then(|t| t.compute_pass_writes(TAA_PASS));
        if taa_on {
            let view = taa::View {
                camera: *camera,
                fov_y: FOV_Y_DEGREES.to_radians(),
                near_far: (NEAR, FAR),
                size: (self.width, self.height),
            };
            let exposure = brdf::exposure(self.ev100);
            self.taa
                .encode(&self.queue, &mut encoder, &view, exposure, taa_writes);
        } else {
            encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("taa pass"),
                timestamp_writes: taa_writes,
            });
        }

        // Bloom mixes a blurred copy into the frame. With `--bloom 0` the pass is empty.
        let bloom_writes = timer.and_then(|t| t.compute_pass_writes(BLOOM_PASS));
        if self.effects.bloom > 0.0 {
            self.bloom.encode(
                &self.queue,
                &mut encoder,
                self.frame_source(),
                self.effects.bloom,
                bloom_writes,
            );
        } else {
            encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("bloom pass"),
                timestamp_writes: bloom_writes,
            });
        }
        let source = self.source();

        // The exposure pass meters the frame (the TAA result with TAA, the bloom output
        // with bloom). With a manual EV100 it stays empty, so every frame still times
        // the same passes.
        let exposure_writes = self
            .timer
            .as_ref()
            .and_then(|t| t.compute_pass_writes(EXPOSURE_PASS));
        if auto {
            self.meter.encode(
                &self.queue,
                &mut encoder,
                (self.width, self.height),
                self.ev100,
                source,
                exposure_writes,
            );
        } else {
            encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("exposure pass"),
                timestamp_writes: exposure_writes,
            });
        }

        // The tone mapping pass: one full-screen triangle that reads the HDR texture
        // and writes every pixel of `view`. wgpu sees that the main pass wrote the HDR
        // texture and this pass reads it, and makes the GPU finish the first before
        // the second starts reading.
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("tonemap pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        // Every pixel gets written, so the old contents don't matter.
                        // Clearing tells the GPU it need not load them first.
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: self
                    .timer
                    .as_ref()
                    .and_then(|t| t.pass_writes(TONEMAP_PASS)),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.tonemap_pipeline);
            pass.set_bind_group(0, &self.tonemap_bind_groups[source], &[]);
            // 3 vertices, 1 instance, and no vertex buffer: the shader makes the
            // corners from `vertex_index`.
            pass.draw(0..3, 0..1);
        }

        if let Some(timer) = &self.timer {
            timer.resolve(&mut encoder);
        }
        self.queue.submit([encoder.finish()]);
        if let Some(timer) = &mut self.timer {
            timer.after_submit();
        }
        self.meter.after_submit();
    }

    /// Draws the items of `order` with `pipeline`, setting each item's material as
    /// bind group 1. `order` is sorted by material, so the group changes only when
    /// the material does.
    fn draw_with_materials(
        &self,
        pass: &mut wgpu::RenderPass,
        pipeline: &wgpu::RenderPipeline,
        order: &[usize],
    ) {
        if order.is_empty() {
            return;
        }
        pass.set_pipeline(pipeline);
        // The material whose bind group is set. `None` before the first draw.
        let mut bound_material = None;
        for &i in order {
            let material = self.items[i].material;
            if bound_material != Some(material) {
                pass.set_bind_group(1, &self.material_bind_groups[material], &[]);
                bound_material = Some(material);
            }
            self.draw_item(pass, i);
        }
    }

    /// Draws item `i`: the mesh's part of the index buffer, its first vertex, and the
    /// instance range `i..i + 1`. The shader's `instance_index` is then `i`, which is
    /// where this item's `DrawData` sits, whatever order the items are drawn in.
    fn draw_item(&self, pass: &mut wgpu::RenderPass, i: usize) {
        let mesh = &self.meshes[self.items[i].mesh];
        let i = i as u32;
        pass.draw_indexed(
            mesh.first_index..mesh.first_index + mesh.index_count,
            mesh.base_vertex,
            i..i + 1,
        );
    }

    /// Builds each instance's data, seen from `camera`: its model matrix and
    /// projection * view * model, with the projection moved by `jitter` (TAA).
    fn draw_data(&self, camera: &Camera, jitter: Option<Mat4>) -> Vec<DrawData> {
        let view = camera.view();

        let aspect = self.width as f32 / self.height as f32;
        let mut proj = Mat4::perspective(FOV_Y_DEGREES.to_radians(), aspect, NEAR, FAR);
        if let Some(jitter) = jitter {
            proj = jitter * proj;
        }

        // The same for every instance, so work it out once. `proj * view * model`
        // is read as `(proj * view) * model`, so this gives exactly the same numbers.
        let proj_view = proj * view;

        self.items
            .iter()
            .map(|item| {
                // `a * b` does `b` first: place the instance in the scene, then fit
                // the scene to the view.
                let model = self.fit_model * item.transform;
                DrawData {
                    mvp: proj_view * model,
                    model,
                }
            })
            .collect()
    }

    /// The camera position and the lights for this frame, pre-exposed for the
    /// frame's EV100 (see brdf.rs).
    fn frame_params(&self, camera: &Camera) -> FrameParams {
        let exposure = brdf::exposure(self.ev100);
        let p = camera.position;
        let d = self.sun.direction;
        FrameParams {
            camera_position: [p.x, p.y, p.z],
            exposure,
            sun_direction: [d.x, d.y, d.z],
            stored_to_hdr: exposure / environment::STORAGE_SCALE,
            sun_illuminance: self.sun.pre_exposed(exposure),
            shadow_normal_offset: shadow::NORMAL_OFFSET_TEXELS * self.sun_fit.texel_size,
            sky_sh: self
                .sky_sh
                .map(|[r, g, b]| [r * exposure, g * exposure, b * exposure, 0.0]),
            sun_view_proj: self.sun_fit.view_proj,
            mip_bias: if self.effects.taa { taa::MIP_BIAS } else { 0.0 },
            pad: [0.0; 3],
        }
    }
}

/// Draws into a window: owns the window, its surface, presenting and the FPS title.
pub struct WindowRenderer {
    // `Arc` (atomic reference counted pointer) lets the window have two owners:
    // the surface and us. The window is freed only when both are done with it.
    window: Arc<Window>,
    // `'static` means the surface does not borrow anything. It holds its own
    // `Arc` to the window, so it can never outlive it.
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    renderer: Renderer,
    // Shown in the window title, for example "NVIDIA GeForce RTX 3090 | Dx12 | driver 581.57".
    gpu_label: String,
    // Frame rate counter: we count frames and update the title once per second.
    frame_count: u32,
    fps_timer: Instant,
    // GPU frame times that arrived during the same second, to show their average.
    gpu_ms_sum: f64,
    gpu_ms_count: u32,
}

impl WindowRenderer {
    /// Sets up the GPU for this window and uploads `scene`, `env` and `probes`.
    /// Panics if that fails: without a GPU there is nothing a window app can do.
    pub async fn new(
        window: Arc<Window>,
        scene: &Scene,
        env: &Environment,
        probes: ProbeSetup<'_>,
    ) -> WindowRenderer {
        let instance = create_instance();

        // `window.clone()` copies the `Arc` pointer, not the window itself.
        let surface = instance
            .create_surface(window.clone())
            .expect("failed to create surface");

        let gpu = open_gpu(&instance, Some(&surface))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        window.set_title(&format!("{TITLE} | {}", gpu.label));

        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&gpu.adapter, size.width.max(1), size.height.max(1))
            .expect("surface is not supported by this adapter");
        // Prefer an sRGB format so colours look correct on screen.
        let caps = surface.get_capabilities(&gpu.adapter);
        if let Some(format) = caps.formats.iter().find(|f| f.is_srgb()) {
            config.format = *format;
        }
        // Fifo means "wait for vsync". Every platform supports it.
        config.present_mode = wgpu::PresentMode::Fifo;
        surface.configure(&gpu.device, &config);

        let renderer = Renderer::new(
            gpu.device,
            gpu.queue,
            config.format,
            (config.width, config.height),
            scene,
            env,
            probes,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        WindowRenderer {
            window,
            surface,
            config,
            renderer,
            gpu_label: gpu.label,
            frame_count: 0,
            fps_timer: Instant::now(),
            gpu_ms_sum: 0.0,
            gpu_ms_count: 0,
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        // A minimised window has size 0, and wgpu does not allow a 0-sized surface.
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.renderer.device, &self.config);
        self.renderer.resize(width, height);
    }

    /// Hides the mouse cursor and keeps it inside the window while the user looks
    /// around (`on`), and gives it back afterwards. The camera turns by the mouse's raw
    /// movement, so the cursor itself is not needed while looking. Keeping it inside
    /// the window stops a release of the button from landing on another app.
    pub fn set_mouse_look(&self, on: bool) {
        let grab = if on {
            CursorGrabMode::Confined
        } else {
            CursorGrabMode::None
        };
        // Not every platform can confine the cursor. Looking still works without it.
        if let Err(e) = self.window.set_cursor_grab(grab) {
            log::warn!("could not change the cursor grab: {e}");
        }
        self.window.set_cursor_visible(!on);
    }

    /// Changes the exposure and tone curve. The title shows the new curve at its next
    /// update, within a second.
    pub fn set_tone(&mut self, tone: Tone) {
        self.renderer.set_tone(tone);
    }

    /// Changes the effects drawn from the next frame on; the title shows them.
    pub fn set_effects(&mut self, effects: Effects) {
        self.renderer.set_effects(effects);
    }

    /// See `Renderer::settle_exposure`: the first frame shown is exposed for `camera`'s view.
    pub fn settle_exposure(&mut self, camera: &Camera) {
        self.renderer
            .settle_exposure(camera)
            .unwrap_or_else(|e| panic!("{e}"));
    }

    /// Draws and shows one frame, seen from `camera`, `dt` seconds after the last one.
    pub fn render(&mut self, camera: &Camera, dt: f32) {
        // Pick up the GPU time of an earlier frame, if it has arrived.
        if let Some(times) = self.renderer.gpu_times() {
            self.gpu_ms_sum += times.frame;
            self.gpu_ms_count += 1;
        }

        // Ask the surface for the next image to draw into.
        let (frame, suboptimal) = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) => (frame, false),
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => (frame, true),
            // The window is hidden or busy. Skip this frame.
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                self.window.request_redraw();
                return;
            }
            // The surface changed (for example, after a resize). Set it up again.
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.renderer.device, &self.config);
                self.window.request_redraw();
                return;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                log::error!("validation error while getting the surface texture");
                return;
            }
        };

        // A "view" describes how to read or write a texture. The default is fine.
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        self.renderer.draw(&view, camera, dt);

        self.window.pre_present_notify();
        self.renderer.queue.present(frame);

        // The surface can't be reconfigured while we hold a frame, so we do it now.
        if suboptimal {
            self.surface.configure(&self.renderer.device, &self.config);
        }

        self.update_fps();

        // Ask for the next frame straight away, so we keep drawing.
        self.window.request_redraw();
    }

    /// Counts frames, and once a second shows the frame rate and the average GPU
    /// frame time in the window title.
    /// Note: with `PresentMode::Fifo` (vsync) the frame rate is capped at the monitor's
    /// refresh rate. The GPU time is not: it is how long the GPU really worked on a frame.
    fn update_fps(&mut self) {
        self.frame_count += 1;
        let elapsed = self.fps_timer.elapsed().as_secs_f64();
        if elapsed >= 1.0 {
            let fps = self.frame_count as f64 / elapsed;
            let frame_ms = 1000.0 / fps;
            let mut title = format!(
                "{TITLE} | {} | {fps:.0} FPS ({frame_ms:.2} ms)",
                self.gpu_label
            );
            // No GPU times arrive when the device has no timestamp queries.
            if self.gpu_ms_count > 0 {
                let gpu_ms = self.gpu_ms_sum / self.gpu_ms_count as f64;
                title.push_str(&format!(" | GPU {gpu_ms:.2} ms"));
            }
            let mode = match self.renderer.tone().ev100 {
                Ev100::Auto => "auto",
                Ev100::Manual(_) => "manual",
            };
            title.push_str(&format!(
                " | EV100 {:.1} {mode} | {} | AO {} | AA {} | Bloom {}",
                self.renderer.ev100(),
                self.renderer.tone().curve.name(),
                if self.renderer.effects().ao {
                    "on"
                } else {
                    "off"
                },
                if self.renderer.effects().taa {
                    "taa"
                } else {
                    "off"
                },
                bloom_name(self.renderer.effects().bloom),
            ));
            self.window.set_title(&title);
            self.frame_count = 0;
            self.fps_timer = Instant::now();
            self.gpu_ms_sum = 0.0;
            self.gpu_ms_count = 0;
        }
    }
}

/// `K` as the title and the B key show it: the number, or "off" for 0.
pub fn bloom_name(k: f32) -> String {
    if k > 0.0 {
        k.to_string()
    } else {
        "off".to_string()
    }
}

/// A layout entry for a uniform buffer that the fragment shader reads.
fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

/// Makes a depth texture of the given size, and returns a view of it.
///
/// The depth buffer stores how far away the nearest thing drawn so far is, for each pixel.
/// A new pixel is only drawn if it is closer, so the front of the model hides the back.
/// TEXTURE_BINDING: the GTAO pass reads it after the depth prepass, and the TAA pass
/// after the main pass. COPY_SRC: `--pan-ages` reads it back.
fn create_depth_view(device: &wgpu::Device, width: u32, height: u32) -> wgpu::TextureView {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("depth texture"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

/// Makes the HDR colour texture of the given size, and returns a view of it.
/// RENDER_ATTACHMENT: the main pass draws into it. TEXTURE_BINDING: the tone mapping
/// pass reads it. COPY_SRC: `--capture-hdr` reads it back.
fn create_hdr_view(device: &wgpu::Device, width: u32, height: u32) -> wgpu::TextureView {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hdr texture"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: HDR_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

/// The images the bloom pass may read, by `frame_source`: the main pass's HDR texture
/// (without TAA), then the two TAA histories.
fn frames<'a>(hdr: &'a wgpu::TextureView, taa: &'a Taa) -> [&'a wgpu::TextureView; 3] {
    let [first, second] = taa.history_views();
    [hdr, first, second]
}

/// The images the exposure meter and the tone mapping pass may read, by `source`:
/// `frames`, then the bloom pass's output.
fn scene_images<'a>(
    hdr: &'a wgpu::TextureView,
    taa: &'a Taa,
    bloom: &'a Bloom,
) -> [&'a wgpu::TextureView; 4] {
    let [hdr, first, second] = frames(hdr, taa);
    [hdr, first, second, bloom.output_view()]
}

/// Fills the tone mapping layout: the HDR texture (binding 0) and the settings
/// buffer (binding 1).
fn create_tonemap_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    hdr_view: &wgpu::TextureView,
    tone_buffer: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("tonemap bind group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(hdr_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: tone_buffer.as_entire_binding(),
            },
        ],
    })
}

/// Creates the tone mapping pipeline, which writes into textures of `format`.
fn create_tonemap_pipeline(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    tonemap_layout: &wgpu::BindGroupLayout,
) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::include_wgsl!("tonemap.wgsl"));
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("tonemap layout"),
        bind_group_layouts: &[Some(tonemap_layout)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("tonemap"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            // No vertex buffers: the shader makes its 3 corners from `vertex_index`.
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        // The defaults: a triangle list with no culling. Our one triangle faces the
        // camera anyway.
        primitive: wgpu::PrimitiveState::default(),
        // No depth buffer: this pass only copies pixels, it draws nothing 3D.
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

/// Uploads `image` as a texture with its full mip chain, and returns a view of it.
fn upload_image(device: &wgpu::Device, queue: &wgpu::Queue, image: &Image) -> wgpu::TextureView {
    let levels = mip_chain(image);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene texture"),
        size: wgpu::Extent3d {
            width: image.width,
            height: image.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        // "Srgb" tells the GPU that the bytes are sRGB-encoded colours: when the shader
        // reads a pixel, the GPU turns it into linear light first, and blends pixels
        // after that. Lighting maths only works on linear values. Data such as
        // roughness or normals is stored as plain values, which `Rgba8Unorm` reads as
        // byte / 255.
        format: match image.encoding {
            Encoding::Srgb => wgpu::TextureFormat::Rgba8UnormSrgb,
            Encoding::Linear => wgpu::TextureFormat::Rgba8Unorm,
        },
        // TEXTURE_BINDING: shaders may read it. COPY_DST: we may copy pixels into it.
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    // Copy each level into its own mip level of the texture. Like `write_buffer`,
    // this is queued and happens before the first frame we submit.
    for (mip_level, level) in levels.iter().enumerate() {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: mip_level as u32,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &level.rgba8,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                // 4 bytes per pixel, and the rows follow each other with no gap.
                bytes_per_row: Some(4 * level.width),
                rows_per_image: Some(level.height),
            },
            wgpu::Extent3d {
                width: level.width,
                height: level.height,
                depth_or_array_layers: 1,
            },
        );
    }
    // The default view covers every mip level, so the sampler can pick among them.
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

/// The three ways the prepass and the main pass draw scene items. Each gets its own
/// pipeline.
#[derive(Clone, Copy, PartialEq)]
enum ItemPipeline {
    /// Solid items, depth only: the prepass.
    Prepass,
    /// Solid items, shaded, after the prepass.
    Opaque,
    /// Masked items, shaded. They are not in the prepass.
    Masked,
}

/// Creates the three pipelines: (prepass, opaque, masked).
///
/// They share the shader module and differ in these settings:
/// - The fragment shader. The prepass has none and no colour target: it draws in a
///   pass of its own and only fills the depth buffer, which the GTAO pass then reads.
///   `fs_masked` throws away pixels below the alpha cutoff (`discard`). `fs_opaque`
///   never does. That matters for speed: when a shader can discard, the GPU can't
///   do the depth test and write depth before running it (the "early depth test"),
///   because it doesn't know yet whether the pixel survives. So the GPU would run
///   the shader for pixels that end up hidden. Keeping `discard` out of the opaque
///   shader keeps the early test for nearly everything.
/// - The depth test. After the prepass the depth buffer already holds the nearest
///   solid surface of each pixel, so the opaque pipeline draws where its depth is
///   equal to it (`LessEqual`) and writes no depth. Every hidden fragment then
///   fails the early test, and each pixel is shaded once. This needs the vertex
///   shader to compute exactly the same depth in both draws, which `@invariant` on
///   its position output guarantees. Masked items stay out of the prepass: their
///   depth depends on the alpha texture, so a depth-only draw of them would need
///   the texture and `discard` too. They test and write depth as before.
/// - Culling. Leaves are flat cards seen from both sides, so the masked pipeline
///   draws back faces too.
/// - The layout. The prepass reads no material, so its layout has only group 0.
///
/// With `probes_debug`, the opaque and masked pipelines run `fs_probes_debug` and
/// `fs_probes_debug_masked` instead, which draw only the diffuse probe light.
fn create_pipelines(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    draw_layout: &wgpu::BindGroupLayout,
    material_layout: &wgpu::BindGroupLayout,
    shadow_layout: &wgpu::BindGroupLayout,
    ao_layout: &wgpu::BindGroupLayout,
    probes_debug: bool,
) -> ScenePipelines {
    // `include_wgsl!` copies shader.wgsl into the program when it compiles.
    let shader = device.create_shader_module(wgpu::include_wgsl!("shader.wgsl"));

    // The layout lists the bind groups the shaders use. Entry 0 is `@group(0)`, entry
    // 1 is `@group(1)`. Each entry is an `Option` because wgpu 30 allows empty groups.
    // Every layout starts with the same group 0, so group 0 stays set when a pass
    // moves from one pipeline to the next. Only the main pass's shading reads the
    // shadow map (group 2) and the AO texture (group 3): a texture may not be read
    // in the pass that draws it.
    let layout = |label, groups: &[Option<&wgpu::BindGroupLayout>]| {
        device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(label),
            bind_group_layouts: groups,
            immediate_size: 0,
        })
    };
    let main_layout = layout(
        "main layout",
        &[
            Some(draw_layout),
            Some(material_layout),
            Some(shadow_layout),
            Some(ao_layout),
        ],
    );
    let prepass_layout = layout("prepass layout", &[Some(draw_layout)]);
    let shadow_masked_layout = layout(
        "shadow masked layout",
        &[Some(draw_layout), Some(material_layout)],
    );

    // Each pipeline compiles its shaders when it is created. Print how long each
    // took: a slow DX12 compile once cost 16 to 25 s (see `create_instance`).
    let mut times = Vec::new();
    let mut timed = |name, create: &dyn Fn() -> wgpu::RenderPipeline| {
        let start = Instant::now();
        let pipeline = create();
        times.push(format!(
            "{name} {:.1}",
            start.elapsed().as_secs_f64() * 1000.0
        ));
        pipeline
    };
    let item = |kind, layout| create_pipeline(device, format, layout, &shader, kind, probes_debug);
    let pipelines = ScenePipelines {
        shadow: timed("shadow", &|| {
            shadow::create_pipeline(device, &prepass_layout, &shader, false)
        }),
        shadow_masked: timed("shadow masked", &|| {
            shadow::create_pipeline(device, &shadow_masked_layout, &shader, true)
        }),
        prepass: timed("prepass", &|| item(ItemPipeline::Prepass, &prepass_layout)),
        opaque: timed("opaque", &|| item(ItemPipeline::Opaque, &main_layout)),
        masked: timed("masked", &|| item(ItemPipeline::Masked, &main_layout)),
    };
    println!("Scene pipelines compiled (ms): {}", times.join(", "));
    pipelines
}

/// The pipelines that draw scene items, all from shader.wgsl.
struct ScenePipelines {
    /// The shadow pass: solid items, depth only.
    shadow: wgpu::RenderPipeline,
    /// The shadow pass: masked items, cut out by their alpha.
    shadow_masked: wgpu::RenderPipeline,
    /// The main pass, see `ItemPipeline`.
    prepass: wgpu::RenderPipeline,
    opaque: wgpu::RenderPipeline,
    masked: wgpu::RenderPipeline,
}

fn create_pipeline(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    kind: ItemPipeline,
    probes_debug: bool,
) -> wgpu::RenderPipeline {
    // Settings of each kind: fragment shader, colour writes, culling, depth writes
    // and depth test. Solid items skip triangles that face away from the camera:
    // we can't see them anyway, so this saves the GPU work.
    use wgpu::CompareFunction::{Less, LessEqual};
    let back = Some(wgpu::Face::Back);
    let (fragment_entry, cull_mode, depth_write, depth_compare) = match kind {
        ItemPipeline::Prepass => ("prepass", back, true, Less),
        ItemPipeline::Opaque => {
            let entry = if probes_debug {
                "fs_probes_debug"
            } else {
                "fs_opaque"
            };
            (entry, back, false, LessEqual)
        }
        ItemPipeline::Masked => {
            let entry = if probes_debug {
                "fs_probes_debug_masked"
            } else {
                "fs_masked"
            };
            (entry, None, true, Less)
        }
    };
    let targets = [Some(wgpu::ColorTargetState {
        format,
        blend: Some(wgpu::BlendState::REPLACE),
        write_mask: wgpu::ColorWrites::ALL,
    })];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(fragment_entry),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            // One vertex buffer (slot 0), laid out as described by `Vertex::layout()`.
            // Each slot is an `Option` because wgpu 30 allows empty slots.
            buffers: &[Some(Vertex::layout())],
        },
        // The prepass draws in a pass of its own with no colour target, so it needs
        // no fragment stage.
        fragment: (kind != ItemPipeline::Prepass).then(|| wgpu::FragmentState {
            module: shader,
            entry_point: Some(fragment_entry),
            compilation_options: Default::default(),
            targets: &targets,
        }),
        primitive: wgpu::PrimitiveState {
            // Counter-clockwise triangles are the front.
            front_face: wgpu::FrontFace::Ccw,
            cull_mode,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(depth_write),
            depth_compare: Some(depth_compare),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}
