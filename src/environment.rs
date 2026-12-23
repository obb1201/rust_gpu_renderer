//! The sky: an HDR photo that lights the scene and is drawn behind it.
//!
//! Loading (`load`, CPU only) decodes an equirectangular `.hdr` image, finds the sun
//! in it, cuts the sun out and turns it into the analytic `Sun`, calibrates the
//! whole photo to real units, and projects what is left onto 9 spherical harmonics
//! (`Sh9`) for diffuse sky light. The GPU part (`SkyPass`) turns the photo into a
//! cubemap with all mips and draws it, plus a sun disc, behind the scene, and builds
//! what the scene's shader needs for specular sky light (`SkyLight`): the cube
//! prefiltered for each roughness and the DFG lookup table (Karis 2013, "Split Sum
//! Approximation"; Filament, "Image based lights").
//!
//! Directions follow the camera's yaw and pitch convention (see `brdf::Sun::new`):
//! azimuth 0 looks along -z, 90 along +x, and the elevation is the height above the
//! horizon. The photo's centre column is its azimuth 0, and azimuth grows to the
//! right, so a photo is not mirrored. `rotation` degrees are added to every photo
//! azimuth to give the world azimuth.

use std::path::{Path, PathBuf};
use std::time::Instant;

use wgpu::util::DeviceExt;

use crate::brdf::{Sun, azimuth_elevation, direction};
use crate::camera::Camera;
use crate::math::Vec3;
use crate::parallel;

/// The default sky: Poly Haven's `kloofendal_48d_partly_cloudy_puresky` (CC0), 4K,
/// downloaded by `scripts/fetch-assets.ps1`.
pub const DEFAULT_SKY_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/external/sky/kloofendal_48d_partly_cloudy_puresky_4k.hdr"
);

/// Pixels brighter than this (luminance, in the photo's units) belong to the sun.
/// In the Kloofendal photo they cover 1.6e-4 sr and give 65.5% of the light on an
/// upward-facing surface; the rest of the sky stays below it.
const SUN_THRESHOLD: f32 = 1000.0;

/// The sun's angular diameter seen from the earth, in degrees.
const SUN_DIAMETER_DEGREES: f32 = 0.53;

/// The cube stores nits times this. A calibrated sky is brighter than an
/// `Rgba16Float` texel can hold (at most 65,504), so it is stored scaled down, and
/// shaders multiply it back up. The brightest Kloofendal texel left after the sun
/// is cut out, calibrated to a 100,000 lux sun, is 2.81e7 nits (the sun's halo),
/// stored as 13,735: a margin of 4.8 below the half float's limit.
pub const STORAGE_SCALE: f32 = 1.0 / 2048.0;

/// The size of each cube face at mip level 0.
const CUBE_SIZE: u32 = 1024;

/// The prefiltered cube for specular sky light: the face size of its sharpest level,
/// and its level count. Level `i` holds the sky as a surface of roughness
/// `i / (PREFILTERED_LEVELS - 1)` reflects it.
const PREFILTERED_SIZE: u32 = 256;
pub const PREFILTERED_LEVELS: u32 = 6;

/// GGX samples per texel of the prefiltered cube.
const PREFILTER_SAMPLES: u32 = 256;

/// The DFG lookup table's size: N·V along x, roughness along y.
const DFG_SIZE: u32 = 128;

/// Spherical harmonics coefficients of bands 0 to 2 (9 of them), red, green and blue
/// each, in the order of `sh_basis`.
pub type Sh9 = [[f32; 3]; 9];

/// Where the sky comes from: `--env <file.hdr>` or `--env uniform:<nits>`.
#[derive(Clone, Debug, PartialEq)]
pub enum EnvSource {
    Hdr(PathBuf),
    /// The same radiance in nits from every direction, with no sun.
    Uniform(f32),
}

/// The sky, ready to upload: an equirectangular image with its sun cut out.
pub struct Environment {
    pub width: u32,
    pub height: u32,
    /// Red, green, blue per pixel as f32, row by row, top row (the zenith) first, in
    /// the photo's own units. `nits_per_unit` turns them into nits.
    pub rgb: Vec<f32>,
    /// The calibration factor: photo units to nits.
    pub nits_per_unit: f32,
    /// Degrees added to the photo's azimuth to give the world azimuth.
    pub rotation: f32,
    /// The sun cut out of the photo, in world space and lux. `None` when no pixel is
    /// above `SUN_THRESHOLD`.
    pub sun: Option<Sun>,
    /// The sky without its sun, in nits and world directions, projected onto 9
    /// spherical harmonics: the diffuse sky light.
    pub sh: Sh9,
}

impl Environment {
    /// A sky of `nits` in every direction: one pixel, no sun.
    pub fn uniform(nits: f32) -> Environment {
        // A constant projects onto band 0 only: nits times the integral of Y00 over
        // the sphere, 0.282095 * 4π = 2√π. (Projecting the single pixel would treat
        // it as one direction.)
        let mut sh = [[0.0; 3]; 9];
        sh[0] = [nits * 2.0 * std::f32::consts::PI.sqrt(); 3];
        Environment {
            width: 1,
            height: 1,
            rgb: vec![nits; 3],
            nits_per_unit: 1.0,
            rotation: 0.0,
            sun: None,
            sh,
        }
    }
}

/// The sun as found in the photo, before rotation and calibration.
#[derive(Clone, Copy, Debug)]
struct PhotoSun {
    /// Toward the sun, in the photo's directions (no rotation), length 1.
    direction: Vec3,
    /// Illuminance of each colour channel on a surface facing the sun, in photo
    /// units times steradians.
    illuminance_rgb: [f32; 3],
    /// How many pixels were cut out.
    pixels: usize,
}

/// Loads the sky from `source`. For an image: decodes it, cuts the sun out, scales the
/// photo so the sun has `sun_lux` lux, and turns it by `rotation` degrees, or, with
/// `None`, so its sun stands at `Sun::DEFAULT_AZIMUTH`. Prints what it found.
pub fn load(
    source: &EnvSource,
    sun_lux: f32,
    rotation: Option<f32>,
) -> Result<Environment, String> {
    let path = match source {
        EnvSource::Uniform(nits) => {
            println!("Sky: uniform, {nits} nits, no sun");
            return Ok(Environment::uniform(*nits));
        }
        EnvSource::Hdr(path) => path,
    };
    let start = Instant::now();
    let (width, height, mut rgb) = decode_hdr(path)?;
    let decoded_ms = start.elapsed().as_secs_f64() * 1000.0;

    let photo_sun = cut_out_sun(width, height, &mut rgb, SUN_THRESHOLD);
    let (rotation, nits_per_unit, sun) = match photo_sun {
        Some(found) => {
            let rotation = rotation.unwrap_or_else(|| {
                let (azimuth, _) = azimuth_elevation(found.direction);
                Sun::DEFAULT_AZIMUTH - azimuth
            });
            let (sun, nits_per_unit) = calibrate(&found, rotation, sun_lux);
            (rotation, nits_per_unit, Some(sun))
        }
        None => (rotation.unwrap_or(0.0), 1.0, None),
    };
    let brightest = rgb.iter().fold(0f32, |m, &c| m.max(c)) * nits_per_unit;
    println!(
        "Sky: {}, {width}x{height}, decoded in {decoded_ms:.0} ms, rotated {rotation:.1} deg, \
         {nits_per_unit:.4e} nits per photo unit, brightest texel {brightest:.4e} nits (stored as {:.0})",
        path.display(),
        brightest * STORAGE_SCALE
    );
    match (&sun, photo_sun) {
        (Some(sun), Some(found)) => {
            let (azimuth, elevation) = azimuth_elevation(sun.direction);
            println!(
                "Sun: elevation {elevation:.1} deg, azimuth {azimuth:.1} deg, illuminance {:.0} lux, colour {:.3} {:.3} {:.3}, cut out of {} pixels",
                sun.illuminance, sun.color[0], sun.color[1], sun.color[2], found.pixels
            );
        }
        _ => println!("Sun: none in the sky (no pixel above {SUN_THRESHOLD})"),
    }
    let start = Instant::now();
    let sh = project_sh(width, height, &rgb, rotation, nits_per_unit);
    println!(
        "Sky SH9: projected in {:.1} ms, mean radiance {:.0} nits",
        start.elapsed().as_secs_f64() * 1000.0,
        luminance(sh[0]) / (2.0 * std::f32::consts::PI.sqrt())
    );
    Ok(Environment {
        width,
        height,
        rgb,
        nits_per_unit,
        rotation,
        sun,
        sh,
    })
}

/// Decodes a Radiance `.hdr` file into width, height and RGB f32 pixels.
fn decode_hdr(path: &Path) -> Result<(u32, u32, Vec<f32>), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Hdr)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .into_rgb32f();
    Ok((image.width(), image.height(), image.into_raw()))
}

/// Luminance of linear Rec. 709 RGB.
fn luminance([r, g, b]: [f32; 3]) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Turns `d` about the vertical axis so its azimuth grows by `degrees`.
fn turn(d: Vec3, degrees: f32) -> Vec3 {
    let (s, c) = degrees.to_radians().sin_cos();
    Vec3::new(d.x * c - d.z * s, d.y, d.x * s + d.z * c)
}

/// The direction through the centre of pixel (`x`, `y`) of a `width` x `height`
/// equirectangular image, and the solid angle that pixel covers.
fn pixel_direction(x: u32, y: u32, width: u32, height: u32) -> (Vec3, f32) {
    let azimuth = ((x as f32 + 0.5) / width as f32 - 0.5) * 360.0;
    let elevation = (0.5 - (y as f32 + 0.5) / height as f32) * 180.0;
    let solid_angle = (std::f32::consts::TAU / width as f32)
        * (std::f32::consts::PI / height as f32)
        * elevation.to_radians().cos();
    (direction(azimuth, elevation), solid_angle)
}

/// Finds the pixels brighter than `threshold`, sets them to the mean of the pixels
/// that border them, and returns what was taken away as a sun: the light above that
/// fill, its direction weighted by that light. `None` when no pixel is that bright.
fn cut_out_sun(width: u32, height: u32, rgb: &mut [f32], threshold: f32) -> Option<PhotoSun> {
    let pixel = |rgb: &[f32], i: usize| [rgb[3 * i], rgb[3 * i + 1], rgb[3 * i + 2]];
    let hot: Vec<usize> = (0..(width * height) as usize)
        .filter(|&i| luminance(pixel(rgb, i)) > threshold)
        .collect();
    if hot.is_empty() {
        return None;
    }
    let is_hot = |i: usize| hot.binary_search(&i).is_ok();

    // The border: pixels next to a hot pixel (8 neighbours, wrapping around in x),
    // each counted once.
    let mut border: Vec<usize> = Vec::new();
    for &i in &hot {
        let (x, y) = ((i as u32 % width) as i64, (i as u32 / width) as i64);
        for (dx, dy) in [
            (-1, -1),
            (0, -1),
            (1, -1),
            (-1, 0),
            (1, 0),
            (-1, 1),
            (0, 1),
            (1, 1),
        ] {
            let ny = y + dy;
            if ny < 0 || ny >= height as i64 {
                continue;
            }
            let nx = (x + dx).rem_euclid(width as i64);
            let n = (ny * width as i64 + nx) as usize;
            if !is_hot(n) {
                border.push(n);
            }
        }
    }
    border.sort_unstable();
    border.dedup();
    let mut fill = [0f32; 3];
    for &n in &border {
        let p = pixel(rgb, n);
        for c in 0..3 {
            fill[c] += p[c] / border.len() as f32;
        }
    }

    let mut illuminance_rgb = [0f32; 3];
    let mut weighted = Vec3::new(0.0, 0.0, 0.0);
    for &i in &hot {
        let (x, y) = (i as u32 % width, i as u32 / width);
        let (d, solid_angle) = pixel_direction(x, y, width, height);
        let p = pixel(rgb, i);
        let mut excess = [0f32; 3];
        for c in 0..3 {
            excess[c] = (p[c] - fill[c]).max(0.0) * solid_angle;
            illuminance_rgb[c] += excess[c];
        }
        weighted += d * luminance(excess);
        rgb[3 * i..3 * i + 3].copy_from_slice(&fill);
    }
    Some(PhotoSun {
        direction: weighted.normalize(),
        illuminance_rgb,
        pixels: hot.len(),
    })
}

/// Turns the photo's sun into the world's: rotated by `rotation` degrees, with
/// `sun_lux` lux. Also returns the factor that scales the photo to the same units,
/// so the sky keeps the brightness ratio to the sun that the photo has.
fn calibrate(found: &PhotoSun, rotation: f32, sun_lux: f32) -> (Sun, f32) {
    let photo_illuminance = luminance(found.illuminance_rgb);
    let nits_per_unit = sun_lux / photo_illuminance;
    let sun = Sun {
        direction: turn(found.direction, rotation),
        // Luminance 1, so `color * illuminance` keeps the illuminance in lux.
        color: found.illuminance_rgb.map(|c| c / photo_illuminance),
        illuminance: sun_lux,
    };
    (sun, nits_per_unit)
}

/// The real spherical harmonics of bands 0 to 2 at direction `d` (length 1). The
/// shader's `sky_irradiance` uses the same order, with the constants folded into the
/// coefficients by `irradiance_coefficients`.
pub fn sh_basis(d: Vec3) -> [f32; 9] {
    [
        0.282_095,
        0.488_603 * d.y,
        0.488_603 * d.z,
        0.488_603 * d.x,
        1.092_548 * d.x * d.y,
        1.092_548 * d.y * d.z,
        0.315_392 * (3.0 * d.z * d.z - 1.0),
        1.092_548 * d.x * d.z,
        0.546_274 * (d.x * d.x - d.y * d.y),
    ]
}

/// Projects a `width` x `height` equirectangular image (top row first, photo
/// directions) onto `Sh9`, turned by `rotation` degrees and scaled by `scale`. Each
/// pixel counts with the exact solid angle of its row's band, so a constant image
/// gives exactly `2√π` times the constant in band 0. Rows run on all cores.
fn project_sh(width: u32, height: u32, rgb: &[f32], rotation: f32, scale: f32) -> Sh9 {
    // The world azimuth of each column, as sine and cosine.
    let columns: Vec<(f32, f32)> = (0..width)
        .map(|x| {
            let azimuth = ((x as f32 + 0.5) / width as f32 - 0.5) * 360.0 + rotation;
            azimuth.to_radians().sin_cos()
        })
        .collect();
    let rows: Vec<u32> = (0..height).collect();
    let row_sums = parallel::map(&rows, |&y| {
        let elevation = |row: f32| (90.0 - row * 180.0 / height as f32).to_radians();
        let solid_angle = std::f32::consts::TAU / width as f32
            * (elevation(y as f32).sin() - elevation(y as f32 + 1.0).sin());
        let (sin_el, cos_el) = elevation(y as f32 + 0.5).sin_cos();
        // One row is a few thousand pixels, so f32 sums are precise enough here.
        let mut sum = [[0f32; 3]; 9];
        for (x, &(sin_az, cos_az)) in columns.iter().enumerate() {
            let d = Vec3::new(cos_el * sin_az, sin_el, -cos_el * cos_az);
            let i = 3 * (y as usize * width as usize + x);
            for (k, b) in sh_basis(d).iter().enumerate() {
                for c in 0..3 {
                    sum[k][c] += rgb[i + c] * b;
                }
            }
        }
        sum.map(|k| k.map(|c| f64::from(c * solid_angle)))
    });
    let mut sh = [[0f32; 3]; 9];
    for row in row_sums {
        for k in 0..9 {
            for c in 0..3 {
                sh[k][c] += (row[k][c] * f64::from(scale)) as f32;
            }
        }
    }
    sh
}

/// Turns the sky's radiance `Sh9` into the coefficients the shader's
/// `sky_irradiance` evaluates: irradiance divided by π, the light a white Lambert
/// surface reflects (Ramamoorthi and Hanrahan 2001, "An Efficient Representation for
/// Irradiance Environment Maps"). Band `l` is scaled by the cosine lobe's `A_l / π`
/// (1, 2/3, 1/4), and each basis constant is folded in, so the shader evaluates a
/// plain polynomial in x, y and z.
pub fn irradiance_coefficients(sh: &Sh9) -> Sh9 {
    const FACTORS: [f32; 9] = [
        0.282_095,
        0.488_603 * 2.0 / 3.0,
        0.488_603 * 2.0 / 3.0,
        0.488_603 * 2.0 / 3.0,
        1.092_548 / 4.0,
        1.092_548 / 4.0,
        0.315_392 / 4.0,
        1.092_548 / 4.0,
        0.546_274 / 4.0,
    ];
    std::array::from_fn(|k| sh[k].map(|c| c * FACTORS[k]))
}

/// A copy of `sky_irradiance` in shader.wgsl: irradiance / π at normal `n`, from
/// `irradiance_coefficients`. The probe bake (probes.rs) evaluates its probes with it.
pub fn eval_irradiance(c: &Sh9, n: Vec3) -> [f32; 3] {
    let terms = [
        1.0,
        n.y,
        n.z,
        n.x,
        n.x * n.y,
        n.y * n.z,
        3.0 * n.z * n.z - 1.0,
        n.x * n.z,
        n.x * n.x - n.y * n.y,
    ];
    std::array::from_fn(|ch| (0..9).map(|k| c[k][ch] * terms[k]).sum())
}

/// Cosine of the sun disc's angular radius.
pub fn sun_disc_cos_radius() -> f32 {
    (SUN_DIAMETER_DEGREES / 2.0).to_radians().cos()
}

/// True when a view along `view` (length 1) sees the sun disc around `sun` (length 1).
/// The sky shader makes the same test.
#[cfg(test)]
fn in_sun_disc(view: Vec3, sun: Vec3) -> bool {
    view.dot(sun) >= sun_disc_cos_radius()
}

/// The radiance in nits that spreads `lux` evenly over the sun disc.
pub fn sun_disc_radiance(lux: f32) -> f32 {
    let solid_angle = std::f32::consts::TAU * (1.0 - sun_disc_cos_radius());
    lux / solid_angle
}

// --- The GPU part: the cube and the sky pass.

/// The most the sun disc may add to a pixel, after pre-exposure. At EV100 15 a
/// 100,000 lux sun gives about 37,800. A lower EV100 would push it past the half
/// float's 65,504, which turns into infinity and breaks bloom and tone mapping.
pub const SUN_DISC_MAX: f32 = 60_000.0;

/// What the sky pass reads, per frame. Must match `Sky` in environment.wgsl.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SkyParams {
    forward: [f32; 3],
    stored_to_hdr: f32,
    right: [f32; 3],
    sun_cos_radius: f32,
    up: [f32; 3],
    pad0: f32,
    sun_direction: [f32; 3],
    pad1: f32,
    sun_radiance: [f32; 3],
    pad2: f32,
}

const _: () = assert!(size_of::<SkyParams>() == 80);

/// What the photo-to-cube shader reads. Must match `ConvertParams` in environment.wgsl.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ConvertParams {
    scale: f32,
    rotation: f32,
    width: u32,
    height: u32,
}

/// What one level of the prefilter reads. Must match `PrefilterParams` in
/// environment.wgsl.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct PrefilterParams {
    roughness: f32,
    samples: u32,
    source_size: f32,
    pad: f32,
}

/// The compute pipelines that build the sky's textures, one per entry point of
/// environment.wgsl.
struct ComputePipelines {
    convert: wgpu::ComputePipeline,
    downsample: wgpu::ComputePipeline,
    prefilter: wgpu::ComputePipeline,
    dfg: wgpu::ComputePipeline,
}

/// What the scene's shader reads for specular sky light, in the split sum.
pub struct SkyLight {
    /// The sky prefiltered for each roughness: a `PREFILTERED_SIZE` cube with
    /// `PREFILTERED_LEVELS` levels, roughness `level / (PREFILTERED_LEVELS - 1)`,
    /// storing nits times `STORAGE_SCALE`.
    pub specular: wgpu::TextureView,
    /// The `DFG_SIZE` lookup table: N·V along x, roughness along y; red DFG1, green
    /// DFG2.
    pub dfg: wgpu::TextureView,
    /// Linear filtering between texels and levels, clamped at the edges.
    pub sampler: wgpu::Sampler,
}

/// Draws the sky cube and the sun disc behind the scene, inside the main pass, and
/// holds the textures the scene's shader reads for specular sky light.
pub struct SkyPass {
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    params: wgpu::Buffer,
    pub light: SkyLight,
}

impl SkyPass {
    /// Builds the cube and the sky light from `env` (and prints how long that and
    /// each pipeline took) and the pipeline that draws the sky into `color_format`
    /// with a `depth_format` depth buffer.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        env: &Environment,
        color_format: wgpu::TextureFormat,
        depth_format: wgpu::TextureFormat,
    ) -> Result<SkyPass, String> {
        let module = device.create_shader_module(wgpu::include_wgsl!("environment.wgsl"));
        let mut compile_times = Vec::new();
        let mut compute = |entry_point: &str| {
            let start = Instant::now();
            let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry_point),
                layout: None,
                module: &module,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                cache: None,
            });
            compile_times.push(format!("{entry_point} {:.1}", elapsed_ms(start)));
            pipeline
        };
        let pipelines = ComputePipelines {
            convert: compute("equirect_to_cube"),
            downsample: compute("downsample"),
            prefilter: compute("prefilter_cube"),
            dfg: compute("dfg_table"),
        };
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("sky sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sky params"),
            size: size_of::<SkyParams>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // `layout: None` derives the layout from the shader's bindings.
        let start = Instant::now();
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sky"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_sky"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_sky"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: color_format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            // At depth 1.0, drawn only where no surface wrote a nearer depth.
            depth_stencil: Some(wgpu::DepthStencilState {
                format: depth_format,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        compile_times.push(format!("sky {:.1}", elapsed_ms(start)));
        println!("Sky pipelines compiled (ms): {}", compile_times.join(", "));

        let cube = build_cube(device, queue, &pipelines, env)?;
        let light = build_light(device, queue, &pipelines, &cube, &sampler)?;
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sky bind group"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(&cube),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: params.as_entire_binding(),
                },
            ],
        });
        Ok(SkyPass {
            pipeline,
            bind_group,
            params,
            light,
        })
    }

    /// Writes this frame's view and sun. `fov_y` is the vertical field of view in
    /// radians, `aspect` width / height, and `exposure` the pre-exposure factor.
    pub fn write(
        &self,
        queue: &wgpu::Queue,
        camera: &Camera,
        fov_y: f32,
        aspect: f32,
        sun: &Sun,
        exposure: f32,
    ) {
        let tan = (fov_y / 2.0).tan();
        let forward = camera.forward();
        let right = camera.right();
        let up = right.cross(forward);
        let disc = (sun_disc_radiance(sun.illuminance) * exposure).min(SUN_DISC_MAX);
        let xyz = |v: Vec3| [v.x, v.y, v.z];
        let params = SkyParams {
            forward: xyz(forward),
            stored_to_hdr: exposure / STORAGE_SCALE,
            right: xyz(right * (tan * aspect)),
            sun_cos_radius: sun_disc_cos_radius(),
            up: xyz(up * tan),
            pad0: 0.0,
            sun_direction: xyz(sun.direction),
            pad1: 0.0,
            sun_radiance: sun.color.map(|c| c * disc),
            pad2: 0.0,
        };
        queue.write_buffer(&self.params, 0, bytemuck::bytes_of(&params));
    }

    /// Draws the sky. Call it last in the main pass: it replaces bind group 0.
    pub fn draw(&self, pass: &mut wgpu::RenderPass) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// Milliseconds since `start`.
fn elapsed_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

/// A cube texture of `size` with `levels` mip levels that compute passes write.
fn cube_texture(device: &wgpu::Device, label: &str, size: u32, levels: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 6,
        },
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
        view_formats: &[],
    })
}

/// One mip level of a cube texture, seen as an array of 6 faces, for writing.
fn level_view(texture: &wgpu::Texture, level: u32) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        base_mip_level: level,
        mip_level_count: Some(1),
        ..Default::default()
    })
}

/// All levels of a cube texture, seen as a cube, for sampling.
fn cube_view(texture: &wgpu::Texture) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::Cube),
        ..Default::default()
    })
}

/// Submits `encoder` and waits until the GPU has run it.
fn submit_and_wait(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: wgpu::CommandEncoder,
    what: &str,
) -> Result<(), String> {
    queue.submit([encoder.finish()]);
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map(|_| ())
        .map_err(|e| format!("waiting for the {what} failed: {e}"))
}

/// Uploads the photo and turns it into a `CUBE_SIZE` cube with every mip level, in
/// compute passes. Waits for the GPU and prints the time it took. Returns a cube
/// view of all levels.
fn build_cube(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipelines: &ComputePipelines,
    env: &Environment,
) -> Result<wgpu::TextureView, String> {
    let start = Instant::now();
    let photo_bytes: &[u8] = bytemuck::cast_slice(&env.rgb);
    let limit = device.limits().max_storage_buffer_binding_size;
    if photo_bytes.len() as u64 > limit {
        return Err(format!(
            "the sky image is too large: {}x{} needs {} bytes, the GPU binds at most {limit}",
            env.width,
            env.height,
            photo_bytes.len()
        ));
    }
    let photo = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("sky photo"),
        contents: photo_bytes,
        usage: wgpu::BufferUsages::STORAGE,
    });
    let convert = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("sky convert params"),
        contents: bytemuck::bytes_of(&ConvertParams {
            scale: env.nits_per_unit * STORAGE_SCALE,
            rotation: env.rotation.to_radians(),
            width: env.width,
            height: env.height,
        }),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    let mip_count = CUBE_SIZE.ilog2() + 1;
    let texture = cube_texture(device, "sky cube", CUBE_SIZE, mip_count);
    let views: Vec<wgpu::TextureView> = (0..mip_count).map(|l| level_view(&texture, l)).collect();
    let convert_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("sky convert bind group"),
        layout: &pipelines.convert.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: photo.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&views[0]),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: convert.as_entire_binding(),
            },
        ],
    });
    let downsample_groups: Vec<wgpu::BindGroup> = (1..mip_count as usize)
        .map(|level| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sky downsample bind group"),
                layout: &pipelines.downsample.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&views[level - 1]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(&views[level]),
                    },
                ],
            })
        })
        .collect();

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("sky cube encoder"),
    });
    {
        // wgpu orders the dispatches: each reads the level the one before it wrote.
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("sky cube"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&pipelines.convert);
        pass.set_bind_group(0, &convert_group, &[]);
        pass.dispatch_workgroups(CUBE_SIZE.div_ceil(8), CUBE_SIZE.div_ceil(8), 6);
        pass.set_pipeline(&pipelines.downsample);
        for (level, group) in (1..).zip(&downsample_groups) {
            let size = (CUBE_SIZE >> level).max(1);
            pass.set_bind_group(0, group, &[]);
            pass.dispatch_workgroups(size.div_ceil(8), size.div_ceil(8), 6);
        }
    }
    submit_and_wait(device, queue, encoder, "sky cube")?;
    println!(
        "Sky cube: {CUBE_SIZE}x{CUBE_SIZE}, {mip_count} mips, built in {:.1} ms (upload and GPU)",
        elapsed_ms(start)
    );
    Ok(cube_view(&texture))
}

/// Builds the sky light from the sky `cube`: the prefiltered cube, one level per
/// roughness, and the DFG lookup table. Waits for the GPU and prints the time it
/// took.
fn build_light(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipelines: &ComputePipelines,
    cube: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> Result<SkyLight, String> {
    let start = Instant::now();
    let prefiltered = cube_texture(
        device,
        "prefiltered sky",
        PREFILTERED_SIZE,
        PREFILTERED_LEVELS,
    );
    let prefilter_groups: Vec<wgpu::BindGroup> = (0..PREFILTERED_LEVELS)
        .map(|level| {
            let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("prefilter params"),
                contents: bytemuck::bytes_of(&PrefilterParams {
                    roughness: level as f32 / (PREFILTERED_LEVELS - 1) as f32,
                    samples: PREFILTER_SAMPLES,
                    source_size: CUBE_SIZE as f32,
                    pad: 0.0,
                }),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("prefilter bind group"),
                layout: &pipelines.prefilter.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 8,
                        resource: wgpu::BindingResource::TextureView(cube),
                    },
                    wgpu::BindGroupEntry {
                        binding: 9,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 10,
                        resource: wgpu::BindingResource::TextureView(&level_view(
                            &prefiltered,
                            level,
                        )),
                    },
                    wgpu::BindGroupEntry {
                        binding: 11,
                        resource: params.as_entire_binding(),
                    },
                ],
            })
        })
        .collect();
    let dfg = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("DFG table"),
        size: wgpu::Extent3d {
            width: DFG_SIZE,
            height: DFG_SIZE,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
        view_formats: &[],
    });
    let dfg_view = dfg.create_view(&Default::default());
    let dfg_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("DFG bind group"),
        layout: &pipelines.dfg.get_bind_group_layout(0),
        entries: &[wgpu::BindGroupEntry {
            binding: 12,
            resource: wgpu::BindingResource::TextureView(&dfg_view),
        }],
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("sky light encoder"),
    });
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("sky light"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&pipelines.prefilter);
        for (level, group) in (0..).zip(&prefilter_groups) {
            let size = PREFILTERED_SIZE >> level;
            pass.set_bind_group(0, group, &[]);
            pass.dispatch_workgroups(size.div_ceil(8), size.div_ceil(8), 6);
        }
        pass.set_pipeline(&pipelines.dfg);
        pass.set_bind_group(0, &dfg_group, &[]);
        pass.dispatch_workgroups(DFG_SIZE.div_ceil(8), DFG_SIZE.div_ceil(8), 1);
    }
    submit_and_wait(device, queue, encoder, "sky light")?;
    println!(
        "Sky light: prefiltered {PREFILTERED_SIZE}x{PREFILTERED_SIZE}, {PREFILTERED_LEVELS} levels, \
         {PREFILTER_SAMPLES} samples; DFG {DFG_SIZE}x{DFG_SIZE}; built in {:.1} ms (GPU)",
        elapsed_ms(start)
    );
    Ok(SkyLight {
        specular: cube_view(&prefiltered),
        dfg: dfg_view,
        sampler: sampler.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The angle between two directions of length 1, in degrees.
    fn angle(a: Vec3, b: Vec3) -> f32 {
        a.dot(b).clamp(-1.0, 1.0).acos().to_degrees()
    }

    /// A `width` x `height` sky of 1 everywhere, with one pixel of `hot`.
    fn sky_with_hot_pixel(width: u32, height: u32, x: u32, y: u32, hot: f32) -> Vec<f32> {
        let mut rgb = vec![1.0; (3 * width * height) as usize];
        let i = (3 * (y * width + x)) as usize;
        rgb[i..i + 3].fill(hot);
        rgb
    }

    #[test]
    fn one_hot_pixel_gives_its_direction_and_illuminance() {
        let (width, height, x, y, hot) = (64, 32, 40, 10, 1.0e6);
        let mut rgb = sky_with_hot_pixel(width, height, x, y, hot);
        let sun = cut_out_sun(width, height, &mut rgb, SUN_THRESHOLD).unwrap();

        // The pixel's centre, worked out here from the image layout: the centre
        // column is azimuth 0, the top row the zenith.
        let azimuth = ((x as f32 + 0.5) / width as f32 - 0.5) * 360.0;
        let elevation = 90.0 - (y as f32 + 0.5) / height as f32 * 180.0;
        let expected = Sun::new(azimuth, elevation, 1.0).direction;
        assert!(angle(sun.direction, expected) < 1.0, "{:?}", sun.direction);

        let pixel_solid_angle = (2.0 * std::f32::consts::PI / width as f32)
            * (std::f32::consts::PI / height as f32)
            * elevation.to_radians().cos();
        let expected_lux = hot * pixel_solid_angle;
        let got = luminance(sun.illuminance_rgb);
        assert!(
            (got / expected_lux - 1.0).abs() < 0.01,
            "{got} vs {expected_lux}"
        );
        assert_eq!(sun.pixels, 1);
        // The pixel now holds the sky around it.
        assert!(rgb.iter().all(|&c| c == 1.0));
    }

    #[test]
    fn calibration_gives_the_sun_the_asked_illuminance_and_scales_the_sky_with_it() {
        let (width, height) = (64, 32);
        let mut rgb = sky_with_hot_pixel(width, height, 5, 3, 5.0e4);
        let found = cut_out_sun(width, height, &mut rgb, SUN_THRESHOLD).unwrap();
        let (sun, nits_per_unit) = calibrate(&found, 0.0, 100_000.0);
        assert!((sun.illuminance / 100_000.0 - 1.0).abs() < 0.001);
        // The photo's sun, scaled like the rest of the photo, is that bright too.
        let scaled = luminance(found.illuminance_rgb) * nits_per_unit;
        assert!((scaled / 100_000.0 - 1.0).abs() < 0.001, "{scaled}");
        // A grey sun keeps a grey colour of luminance 1.
        for c in sun.color {
            assert!((c - 1.0).abs() < 1e-5);
        }
    }

    #[test]
    fn calibration_turns_the_sun_with_the_sky() {
        let found = PhotoSun {
            direction: direction(30.0, 48.0),
            illuminance_rgb: [1.0; 3],
            pixels: 1,
        };
        let (sun, _) = calibrate(&found, 250.0, 1.0);
        let (azimuth, elevation) = azimuth_elevation(sun.direction);
        assert!((azimuth - 280.0).abs() < 1e-3, "{azimuth}");
        assert!((elevation - 48.0).abs() < 1e-3, "{elevation}");
    }

    #[test]
    fn a_sky_without_bright_pixels_has_no_sun() {
        let mut rgb = vec![500.0; 3 * 64 * 32];
        assert!(cut_out_sun(64, 32, &mut rgb, SUN_THRESHOLD).is_none());
        assert!(Environment::uniform(5000.0).sun.is_none());
    }

    #[test]
    fn direction_and_azimuth_elevation_follow_the_camera_convention() {
        let close = |a: Vec3, b: Vec3| (a - b).length() < 1e-6;
        assert!(close(direction(0.0, 0.0), Vec3::new(0.0, 0.0, -1.0)));
        assert!(close(direction(90.0, 0.0), Vec3::new(1.0, 0.0, 0.0)));
        assert!(close(direction(0.0, 90.0), Vec3::new(0.0, 1.0, 0.0)));
        let (azimuth, elevation) = azimuth_elevation(direction(280.0, 47.9));
        assert!((azimuth - 280.0).abs() < 1e-3 && (elevation - 47.9).abs() < 1e-3);
    }

    #[test]
    fn the_sun_disc_is_0_53_degrees_across() {
        let sun = direction(280.0, 47.9);
        assert!(in_sun_disc(direction(280.0, 47.9 + 0.2), sun));
        assert!(!in_sun_disc(direction(280.0, 47.9 + 0.4), sun));
        // 100,000 lux over the disc's 6.7e-5 sr is about 1.5e9 nits, which EV100 15
        // brings to about 37,800: inside a half float without the clamp.
        let nits = sun_disc_radiance(100_000.0);
        assert!((nits / 1.488e9 - 1.0).abs() < 0.01, "{nits}");
        let pre_exposed = nits * crate::brdf::exposure(15.0);
        assert!(
            pre_exposed > 37_000.0 && pre_exposed < SUN_DISC_MAX,
            "{pre_exposed}"
        );
    }

    /// A copy of `cube_direction` in environment.wgsl, with `u` and `v` from -1 to 1.
    fn cube_direction(face: u32, u: f32, v: f32) -> Vec3 {
        match face {
            0 => Vec3::new(1.0, -v, -u),
            1 => Vec3::new(-1.0, -v, u),
            2 => Vec3::new(u, 1.0, v),
            3 => Vec3::new(u, -1.0, -v),
            4 => Vec3::new(u, -v, 1.0),
            _ => Vec3::new(-u, -v, -1.0),
        }
        .normalize()
    }

    /// The face and coordinates the GPU reads for direction `d`: the cube map table
    /// of the Vulkan specification ("Cube Map Face Selection"), which D3D shares.
    fn gpu_cube_lookup(d: Vec3) -> (u32, f32, f32) {
        let (ax, ay, az) = (d.x.abs(), d.y.abs(), d.z.abs());
        let (face, sc, tc, ma) = if ax >= ay && ax >= az {
            if d.x > 0.0 {
                (0, -d.z, -d.y, ax)
            } else {
                (1, d.z, -d.y, ax)
            }
        } else if ay >= az {
            if d.y > 0.0 {
                (2, d.x, d.z, ay)
            } else {
                (3, d.x, -d.z, ay)
            }
        } else if d.z > 0.0 {
            (4, d.x, -d.y, az)
        } else {
            (5, -d.x, -d.y, az)
        };
        (face, sc / ma, tc / ma)
    }

    #[test]
    fn cube_face_centres_map_to_their_axes() {
        let axes = [
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, -1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(0.0, 0.0, -1.0),
        ];
        for (face, axis) in (0..).zip(axes) {
            assert_eq!(cube_direction(face, 0.0, 0.0), axis);
        }
    }

    #[test]
    fn a_constant_sky_of_1_projects_to_2_sqrt_pi_in_band_0_only() {
        let (width, height) = (256, 128);
        let sh = project_sh(width, height, &vec![1.0; 3 * 256 * 128], 30.0, 1.0);
        let expected = 2.0 * std::f32::consts::PI.sqrt();
        for c in sh[0] {
            assert!((c - expected).abs() < 1e-4, "L00 {c}");
        }
        // Band 2 reads each row at its centre, which is off by about 1 / rows².
        for (k, band) in sh.iter().enumerate().skip(1) {
            for c in band {
                assert!(c.abs() < 5e-4, "coefficient {k}: {c}");
            }
        }
        assert_eq!(Environment::uniform(1.0).sh[0], [expected; 3]);
    }

    #[test]
    fn sh_irradiance_of_a_constant_sky_is_the_sky_in_every_direction() {
        // A white Lambert surface under a sky of 1 everywhere reflects 1.
        let c = irradiance_coefficients(&Environment::uniform(1.0).sh);
        for d in [
            direction(0.0, 90.0),
            direction(123.0, -30.0),
            direction(280.0, 5.0),
        ] {
            for value in eval_irradiance(&c, d) {
                assert!((value - 1.0).abs() < 1e-4, "{value}");
            }
        }
    }

    #[test]
    fn sh_irradiance_of_a_sky_lit_from_above_only() {
        // 1 above the horizon, 0 below. Irradiance / π is then 1 facing up, 0 facing
        // down and 1/2 facing sideways, and SH9 gives these exactly. This also checks
        // that the photo's top row is up and that turning the sky changes nothing.
        let (width, height) = (256, 128);
        let mut rgb = vec![0.0; (3 * width * height) as usize];
        rgb[..(3 * width * height / 2) as usize].fill(1.0);
        let c = irradiance_coefficients(&project_sh(width, height, &rgb, 77.0, 1.0));
        for (d, expected) in [
            (direction(0.0, 90.0), 1.0),
            (direction(0.0, -90.0), 0.0),
            (direction(40.0, 0.0), 0.5),
        ] {
            let value = eval_irradiance(&c, d)[1];
            assert!((value - expected).abs() < 2e-3, "{value} vs {expected}");
        }
    }

    #[test]
    fn cube_texels_are_read_back_where_they_were_written() {
        for face in 0..6 {
            for (u, v) in [(-0.9, -0.9), (0.5, -0.25), (0.75, 0.6), (-0.3, 0.8)] {
                let (got_face, got_u, got_v) = gpu_cube_lookup(cube_direction(face, u, v));
                assert_eq!(got_face, face);
                assert!((got_u - u).abs() < 1e-5 && (got_v - v).abs() < 1e-5);
            }
        }
    }
}
