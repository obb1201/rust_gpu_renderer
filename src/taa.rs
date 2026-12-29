//! Temporal anti-aliasing (TAA, phase 4 PR 4.2): edges and detail smaller than a
//! pixel stop crawling when the camera moves, because each pixel averages many
//! frames, each drawn a fraction of a pixel to the side.
//!
//! Every frame's projection is moved by a Halton(2, 3) point within one pixel
//! (`jitter`), over `JITTER_PHASES` frames. After the main pass a compute pass
//! (`taa.wgsl`) finds where each pixel was last frame from its depth and last frame's
//! unjittered view-projection (the scene stands still, so the camera and depth give
//! all the motion), reads that frame's result there with a Catmull-Rom filter, clips
//! it to the YCoCg mean plus or minus one standard deviation of this frame's 3x3
//! neighbourhood, and blends `BLEND` of this frame in, weighted by luminance. The
//! result goes into one of two history textures, which swap every frame; the bloom pass
//! reads it (with `--bloom 0`, the exposure meter and the tone mapping pass). The
//! textures sample with a mip bias of `MIP_BIAS`, which the jitter makes safe.

use crate::camera::Camera;
use crate::math::{Mat4, Vec3};

/// The jitter repeats after this many frames.
pub const JITTER_PHASES: u32 = 8;
/// The share of the new frame in each pixel's result, before the luminance weights.
pub const BLEND: f32 = 0.1;
/// The new frame's share grows by this per pixel the surface moved since the last
/// frame, up to `MAX_BLEND`: each resampling of a moving history blurs it a little.
/// Picked on the sideways walk of `verify.ps1 taa` (mean error 0.0340 without, 0.0320,
/// 0.0314, 0.0316 and 0.0316 at 0.005, 0.01, 0.02 and 0.03 per pixel).
pub const MOTION_BLEND: f32 = 0.01;
/// The most the new frame's share grows to with motion. On the faster sideways run
/// (3 times the walk's speed) 0.2, 0.3 and 0.5 gave a mean error of 0.0320, 0.0305 and
/// 0.0316.
pub const MAX_BLEND: f32 = 0.3;
/// A pixel whose surface lies this much farther than everything the last frame showed
/// in the 3x3 pixels around its reprojected position was hidden behind that: its history
/// belongs to the surface in front, so it is dropped. Not just the 2x2 a bilinear read
/// touches: with the jitter an edge pixel sees the far side in one frame and the near
/// side in the next, and with 2x2 it lost its history there (golden still gain 0.0018
/// against 0.0031). `--pan-ages` uses the 2x2 test, on frames without jitter.
pub const UNCOVERED_RATIO: f32 = 0.05;
/// Added to the material textures' mip level with TAA (operator decision 4): a sharper
/// level shimmers in a single frame, but the history averages it.
pub const MIP_BIAS: f32 = -1.0;
/// How many frames `--capture` draws at one pose with TAA before it saves.
pub const CONVERGE_FRAMES: u32 = 32;
/// The `@workgroup_size` of `taa_resolve`, along x and y.
const WORKGROUP: u32 = 8;
const HISTORY_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const DISTANCE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;

/// Element `index` of the Halton sequence in `base`: `index` with its digits in
/// `base` mirrored behind the point. 1 gives 1 / base.
pub fn halton(mut index: u32, base: u32) -> f32 {
    let mut fraction = 1.0;
    let mut result = 0.0;
    while index > 0 {
        fraction /= base as f32;
        result += fraction * (index % base) as f32;
        index /= base;
    }
    result
}

/// The sub-pixel offset of frame `frame`, in pixels, each from -0.5 to 0.5. Index 0 of
/// the sequence (0, 0) is left out, as in Karis 2014.
pub fn jitter(frame: u32) -> [f32; 2] {
    let index = frame % JITTER_PHASES + 1;
    [halton(index, 2) - 0.5, halton(index, 3) - 0.5]
}

/// The matrix that moves a projection's image by `offset` pixels on a `size` image:
/// clip x and y move by the offset in NDC times w.
pub fn jitter_matrix(offset: [f32; 2], (width, height): (u32, u32)) -> Mat4 {
    Mat4::translation(Vec3::new(
        2.0 * offset[0] / width as f32,
        2.0 * offset[1] / height as f32,
        0.0,
    ))
}

/// The resolve's settings. Must match `Taa` in taa.wgsl: 160 bytes.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct TaaParams {
    prev_view_proj: Mat4,
    camera_position: [f32; 3],
    blend: f32,
    /// The camera's right vector times tan(half the horizontal field of view).
    right: [f32; 3],
    history_scale: f32,
    /// The camera's up vector times tan(half the vertical field of view).
    up: [f32; 3],
    has_history: u32,
    forward: [f32; 3],
    near: f32,
    size: [f32; 2],
    inv_size: [f32; 2],
    far: f32,
    /// How much the new frame's share grows per pixel of motion, and its most.
    motion_blend: f32,
    max_blend: f32,
    /// A pixel whose surface is this much farther than everything the last frame
    /// showed around its position there was hidden: its history is dropped.
    uncovered_ratio: f32,
}

const _: () = assert!(size_of::<TaaParams>() == 160);

fn xyz(v: Vec3) -> [f32; 3] {
    [v.x, v.y, v.z]
}

/// What the resolve needs to know about the camera and the projection.
#[derive(Clone, Copy)]
pub struct View {
    pub camera: Camera,
    /// The vertical field of view in radians, and the near and far planes.
    pub fov_y: f32,
    pub near_far: (f32, f32),
    pub size: (u32, u32),
}

impl View {
    /// The unjittered view-projection matrix.
    pub fn view_proj(&self) -> Mat4 {
        let (near, far) = self.near_far;
        let aspect = self.size.0 as f32 / self.size.1 as f32;
        Mat4::perspective(self.fov_y, aspect, near, far) * self.camera.view()
    }

    fn params(&self, prev_view_proj: Mat4, history_scale: f32, has_history: bool) -> TaaParams {
        let (width, height) = self.size;
        let tan_y = (self.fov_y / 2.0).tan();
        let tan_x = tan_y * width as f32 / height as f32;
        let forward = self.camera.forward();
        let right = self.camera.right();
        let up = right.cross(forward);
        TaaParams {
            prev_view_proj,
            camera_position: xyz(self.camera.position),
            blend: BLEND,
            right: xyz(right * tan_x),
            history_scale,
            up: xyz(up * tan_y),
            has_history: has_history.into(),
            forward: xyz(forward),
            near: self.near_far.0,
            size: [width as f32, height as f32],
            inv_size: [1.0 / width as f32, 1.0 / height as f32],
            far: self.near_far.1,
            motion_blend: MOTION_BLEND,
            max_blend: MAX_BLEND,
            uncovered_ratio: UNCOVERED_RATIO,
        }
    }
}

/// The two history textures and the bind groups that read one and write the other.
struct Targets {
    size: (u32, u32),
    histories: [wgpu::Texture; 2],
    views: [wgpu::TextureView; 2],
    /// Group `i` writes history `i` and reads the other one.
    groups: [wgpu::BindGroup; 2],
}

/// The resolve pass and its history.
pub struct Taa {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    params: wgpu::Buffer,
    samplers: [wgpu::Sampler; 2],
    targets: Targets,
    /// The history the last resolve wrote: the frame's result, and next frame's input.
    current: usize,
    /// Last frame's unjittered view-projection and exposure. `None` after a reset.
    previous: Option<(Mat4, f32)>,
    /// Frames since the last reset; picks the jitter.
    frame: u32,
}

impl Taa {
    /// Compiles the pass and makes the history for `hdr`, the main pass's image, and
    /// `depth`, its depth buffer (read as an unfilterable float texture), of `size`.
    pub fn new(
        device: &wgpu::Device,
        hdr: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        size: (u32, u32),
    ) -> Taa {
        let module = device.create_shader_module(wgpu::include_wgsl!("taa.wgsl"));
        let texture = |binding, filterable| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("taa layout"),
            entries: &[
                texture(0, false),
                texture(1, false),
                texture(2, true),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: HISTORY_FORMAT,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                texture(6, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 7,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: DISTANCE_FORMAT,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 8,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::NonFiltering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("taa"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("taa_resolve"),
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some("taa_resolve"),
            compilation_options: Default::default(),
            cache: None,
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("taa params"),
            size: size_of::<TaaParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let samplers = [
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("taa history sampler"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("taa distance sampler"),
                ..Default::default()
            }),
        ];
        let targets = targets(device, &layout, &params, &samplers, hdr, depth, size);
        Taa {
            pipeline,
            layout,
            params,
            samplers,
            targets,
            current: 0,
            previous: None,
            frame: 0,
        }
    }

    /// Makes the history again for a new image and depth buffer of `size`, and resets.
    pub fn resize(
        &mut self,
        device: &wgpu::Device,
        hdr: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        size: (u32, u32),
    ) {
        self.targets = targets(
            device,
            &self.layout,
            &self.params,
            &self.samplers,
            hdr,
            depth,
            size,
        );
        self.reset();
    }

    /// Forgets the history: the next frame is its own result (a camera cut).
    pub fn reset(&mut self) {
        self.previous = None;
        self.frame = 0;
    }

    /// The jitter of the next frame, in pixels.
    pub fn jitter(&self) -> [f32; 2] {
        jitter(self.frame)
    }

    /// The two history textures; `current` says which holds the last result.
    pub fn history_views(&self) -> [&wgpu::TextureView; 2] {
        [&self.targets.views[0], &self.targets.views[1]]
    }

    /// The history the last `encode` wrote: the frame's result.
    pub fn current(&self) -> usize {
        self.current
    }

    pub fn current_texture(&self) -> &wgpu::Texture {
        &self.targets.histories[self.current]
    }

    /// Records the resolve of the frame just drawn, seen from `view` and pre-exposed
    /// with `exposure`, into the other history, which becomes `current`.
    pub fn encode(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &View,
        exposure: f32,
        timestamp_writes: Option<wgpu::ComputePassTimestampWrites>,
    ) {
        let view_proj = view.view_proj();
        let params = match self.previous {
            Some((prev_view_proj, prev_exposure)) => {
                view.params(prev_view_proj, exposure / prev_exposure, true)
            }
            None => view.params(view_proj, 1.0, false),
        };
        queue.write_buffer(&self.params, 0, bytemuck::bytes_of(&params));
        self.previous = Some((view_proj, exposure));
        self.frame = self.frame.wrapping_add(1);
        self.current = 1 - self.current;
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("taa pass"),
            timestamp_writes,
        });
        let (width, height) = self.targets.size;
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.targets.groups[self.current], &[]);
        pass.dispatch_workgroups(width.div_ceil(WORKGROUP), height.div_ceil(WORKGROUP), 1);
    }
}

fn targets(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    params: &wgpu::Buffer,
    samplers: &[wgpu::Sampler; 2],
    hdr: &wgpu::TextureView,
    depth: &wgpu::TextureView,
    size: (u32, u32),
) -> Targets {
    let history = || {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("taa history"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: HISTORY_FORMAT,
            // The tone mapping pass and the meter read it, `--capture-hdr` copies it.
            usage: wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    };
    let histories = [history(), history()];
    let distance = || {
        device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("taa distance"),
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DISTANCE_FORMAT,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default())
    };
    let distances = [distance(), distance()];
    let views = [
        histories[0].create_view(&Default::default()),
        histories[1].create_view(&Default::default()),
    ];
    let group = |write: usize| {
        use wgpu::BindingResource::TextureView as View;
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("taa bind group"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: View(hdr),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: View(depth),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: View(&views[1 - write]),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&samplers[0]),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: View(&views[write]),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: View(&distances[1 - write]),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: View(&distances[write]),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: wgpu::BindingResource::Sampler(&samplers[1]),
                },
            ],
        })
    };
    let groups = [group(0), group(1)];
    Targets {
        size,
        histories,
        views,
        groups,
    }
}

/// `m` times the column vector `v`.
fn transform(m: &Mat4, v: [f32; 4]) -> [f32; 4] {
    let c = &m.cols;
    [0, 1, 2, 3]
        .map(|row| c[0][row] * v[0] + c[1][row] * v[1] + c[2][row] * v[2] + c[3][row] * v[3])
}

/// The distance in front of the camera (minus view-space z) of a depth buffer value.
pub fn view_distance(depth: f32, (near, far): (f32, f32)) -> f32 {
    -near * far / (depth * (far - near) - far)
}

/// A CPU copy of `reproject` in taa.wgsl: where the surface seen at `pixel` (in
/// pixels, centres at .5) with depth `depth` was in the frame drawn with
/// `prev_view_proj`, in that frame's pixels, and its clip w there (the distance in
/// front of that camera; not above 0 behind it).
pub fn reproject(
    view: &View,
    prev_view_proj: &Mat4,
    pixel: [f32; 2],
    depth: f32,
) -> ([f32; 2], f32) {
    let p = view.params(*prev_view_proj, 1.0, true);
    let ndc = [
        pixel[0] * p.inv_size[0] * 2.0 - 1.0,
        1.0 - pixel[1] * p.inv_size[1] * 2.0,
    ];
    let ray = [0, 1, 2].map(|k| p.forward[k] + ndc[0] * p.right[k] + ndc[1] * p.up[k]);
    let clip = if depth >= 1.0 {
        transform(prev_view_proj, [ray[0], ray[1], ray[2], 0.0])
    } else {
        let distance = view_distance(depth, view.near_far);
        let at = [0, 1, 2].map(|k| p.camera_position[k] + ray[k] * distance);
        transform(prev_view_proj, [at[0], at[1], at[2], 1.0])
    };
    let prev_ndc = [clip[0] / clip[3], clip[1] / clip[3]];
    (
        [
            (prev_ndc[0] * 0.5 + 0.5) * p.size[0],
            (0.5 - prev_ndc[1] * 0.5) * p.size[1],
        ],
        clip[3],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::f16_to_f32;
    use crate::probes::f32_to_f16;
    use crate::renderer::{FAR, NEAR};
    use crate::trace::Rng;

    type Rgb = [f32; 3];

    fn dot(a: Rgb, b: Rgb) -> f32 {
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }

    // CPU copies of the functions in taa.wgsl.
    fn rgb_to_ycocg(c: Rgb) -> Rgb {
        [
            dot(c, [0.25, 0.5, 0.25]),
            dot(c, [0.5, 0.0, -0.5]),
            dot(c, [-0.25, 0.5, -0.25]),
        ]
    }

    fn ycocg_to_rgb(c: Rgb) -> Rgb {
        [c[0] + c[1] - c[2], c[0] + c[2], c[0] - c[1] - c[2]]
    }

    fn luminance(c: Rgb) -> f32 {
        dot(c, [0.2126, 0.7152, 0.0722])
    }

    fn clip_to_box(h: Rgb, lo: Rgb, hi: Rgb) -> Rgb {
        let center = [0, 1, 2].map(|k| (lo[k] + hi[k]) * 0.5);
        let extent = [0, 1, 2].map(|k| ((hi[k] - lo[k]) * 0.5).max(1e-6));
        let offset = [0, 1, 2].map(|k| h[k] - center[k]);
        let largest = (0..3)
            .map(|k| (offset[k] / extent[k]).abs())
            .fold(0.0, f32::max);
        if largest > 1.0 {
            [0, 1, 2].map(|k| center[k] + offset[k] / largest)
        } else {
            h
        }
    }

    /// The end of `taa_resolve`: the history clipped to the box from `lo` to `hi`
    /// (YCoCg), then blended with `fresh` by `blend` and the luminance weights.
    fn blend(fresh: Rgb, history: Rgb, (lo, hi): (Rgb, Rgb), blend: f32) -> Rgb {
        let old = ycocg_to_rgb(clip_to_box(rgb_to_ycocg(history), lo, hi)).map(|v| v.max(0.0));
        let w_new = blend / (1.0 + luminance(fresh));
        let w_old = (1.0 - blend) / (1.0 + luminance(old));
        [0, 1, 2].map(|k| (fresh[k] * w_new + old[k] * w_old) / (w_new + w_old))
    }

    #[test]
    fn halton_points_are_the_known_fractions() {
        let base2 = [0.5, 0.25, 0.75, 0.125, 0.625, 0.375, 0.875, 0.0625];
        let base3 = [
            1.0,
            2.0,
            1.0 / 3.0,
            4.0 / 3.0,
            7.0 / 3.0,
            2.0 / 3.0,
            5.0 / 3.0,
            8.0 / 3.0,
        ];
        for i in 0..8 {
            assert!((halton(i + 1, 2) - base2[i as usize]).abs() < 1e-7);
            assert!((halton(i + 1, 3) - base3[i as usize] / 3.0).abs() < 1e-7);
        }
        // The jitter stays within half a pixel, has 8 different points, and repeats.
        let points: Vec<[f32; 2]> = (0..JITTER_PHASES).map(jitter).collect();
        for (i, p) in points.iter().enumerate() {
            assert!(p.iter().all(|v| v.abs() < 0.5), "{p:?}");
            assert!(points[..i].iter().all(|q| q != p));
            assert_eq!(jitter(i as u32 + JITTER_PHASES), *p);
        }
    }

    #[test]
    fn the_jitter_matrix_moves_the_image_by_the_offset() {
        let size = (1280, 720);
        let proj = Mat4::perspective(1.0, 1280.0 / 720.0, NEAR, FAR);
        let pixel = |m: &Mat4, p: [f32; 4]| {
            let c = transform(m, p);
            [
                (c[0] / c[3] * 0.5 + 0.5) * 1280.0,
                (c[1] / c[3] * 0.5 + 0.5) * 720.0,
            ]
        };
        let point = [0.3, -0.2, -2.0, 1.0];
        let moved = pixel(&(jitter_matrix([0.25, -0.4], size) * proj), point);
        let plain = pixel(&proj, point);
        assert!((moved[0] - plain[0] - 0.25).abs() < 1e-3);
        assert!((moved[1] - plain[1] + 0.4).abs() < 1e-3);
    }

    /// A camera at (x, y, z) turned by yaw and pitch in degrees, 1280x720.
    fn view_at(x: f32, y: f32, z: f32, yaw: f32, pitch: f32) -> View {
        View {
            camera: Camera::new(Vec3::new(x, y, z), yaw.to_radians(), pitch.to_radians()),
            fov_y: 45f32.to_radians(),
            near_far: (NEAR, FAR),
            size: (1280, 720),
        }
    }

    /// Where world point `p` lands in `view`: pixel position and depth (direction for
    /// w = 0).
    fn project(view: &View, p: [f32; 4]) -> ([f32; 2], f32) {
        let c = transform(&view.view_proj(), p);
        let (w, h) = view.size;
        (
            [
                (c[0] / c[3] * 0.5 + 0.5) * w as f32,
                (0.5 - c[1] / c[3] * 0.5) * h as f32,
            ],
            if p[3] == 0.0 { 1.0 } else { c[2] / c[3] },
        )
    }

    #[test]
    fn reprojection_finds_a_world_point_in_the_last_frame() {
        let previous = view_at(1.0, -0.35, 0.0, -90.0, 5.0);
        let current = view_at(0.97, -0.33, 0.04, -86.0, 3.0);
        let (f, r) = (current.camera.forward(), current.camera.right());
        let u = r.cross(f);
        let inside = |q: [f32; 2]| q[0] > 0.0 && q[1] > 0.0 && q[0] < 1280.0 && q[1] < 720.0;
        let mut rng = Rng::new(7);
        let mut worst = 0.0f32;
        let mut checked = 0;
        for i in 0..1000 {
            // Points 0.2 to 3 units ahead of the current camera, and every tenth a
            // direction (the sky).
            let distance = 0.2 + 2.8 * rng.next_f32();
            let (a, b) = (rng.next_f32() - 0.5, rng.next_f32() - 0.5);
            let dir = f + r * (a * 0.7) + u * (b * 0.4);
            let p = current.camera.position + dir * distance;
            let world = if i % 10 == 0 {
                [dir.x, dir.y, dir.z, 0.0]
            } else {
                [p.x, p.y, p.z, 1.0]
            };
            let (target, _) = project(&previous, world);
            let (pixel, depth) = project(&current, world);
            if !inside(pixel) || !inside(target) {
                continue;
            }
            let (found, w) = reproject(&current, &previous.view_proj(), pixel, depth);
            assert!(w > 0.0);
            worst = worst.max(
                (found[0] - target[0])
                    .abs()
                    .max((found[1] - target[1]).abs()),
            );
            checked += 1;
        }
        assert!(checked > 500, "only {checked} points");
        // f32 rounding of the depth and the matrices leaves a few thousandths of a pixel.
        assert!(worst < 0.01, "worst {worst} pixels");
    }

    #[test]
    fn ycocg_round_trips_and_clipping_moves_toward_the_centre() {
        let mut rng = Rng::new(3);
        for _ in 0..1000 {
            let c = [
                rng.next_f32() * 4.0,
                rng.next_f32() * 4.0,
                rng.next_f32() * 4.0,
            ];
            let back = ycocg_to_rgb(rgb_to_ycocg(c));
            assert!(
                (0..3).all(|k| (back[k] - c[k]).abs() < 1e-5),
                "{c:?} {back:?}"
            );
        }
        // The luma of YCoCg is the mean of red, green, green and blue.
        assert_eq!(rgb_to_ycocg([1.0, 1.0, 1.0]), [1.0, 0.0, 0.0]);
        let (lo, hi) = ([0.0, -0.1, -0.1], [1.0, 0.1, 0.1]);
        // Inside: unchanged.
        assert_eq!(clip_to_box([0.5, 0.05, 0.0], lo, hi), [0.5, 0.05, 0.0]);
        // Outside: onto the box's surface, on the line to the centre (0.5, 0, 0).
        let clipped = clip_to_box([2.5, 0.1, 0.0], lo, hi);
        assert!((clipped[0] - 1.0).abs() < 1e-6 && (clipped[1] - 0.025).abs() < 1e-6);
        assert_eq!(clipped[2], 0.0);
    }

    #[test]
    fn the_history_converges_to_the_mean_of_8_jittered_values() {
        // A pixel on an edge: the 8 jitter points see 8 colours of the same Rec. 709
        // luminance (so the luminance weights are equal), and its neighbourhood box
        // holds them all. `a` and `b` change the colour but not the luminance.
        let (a, b) = ([0.0722, 0.0, -0.2126], [0.7152, -0.2126, 0.0]);
        let values: Vec<Rgb> = (0..8)
            .map(|i| {
                let t = i as f32 / 8.0 * std::f32::consts::TAU;
                let (s, c) = (0.6 * t.sin(), 0.3 * t.cos());
                [0, 1, 2].map(|k| 0.5 + s * a[k] + c * b[k])
            })
            .collect();
        let ycocg: Vec<Rgb> = values.iter().map(|&v| rgb_to_ycocg(v)).collect();
        let lo = [0, 1, 2].map(|k| ycocg.iter().map(|c| c[k]).fold(f32::MAX, f32::min));
        let hi = [0, 1, 2].map(|k| ycocg.iter().map(|c| c[k]).fold(f32::MIN, f32::max));
        let mean = [0, 1, 2].map(|k| values.iter().map(|v| v[k]).sum::<f32>() / 8.0);
        let spread = values
            .iter()
            .map(|v| (v[0] - mean[0]).abs())
            .fold(0.0, f32::max);
        let mut history = values[0];
        let mut last_cycle = Vec::new();
        for frame in 1..200 {
            history = blend(values[frame % 8], history, (lo, hi), BLEND);
            if frame >= 192 {
                last_cycle.push(history);
            }
        }
        // Every frame of a converged cycle is close to the mean, and a cycle averages to it.
        for h in &last_cycle {
            let off = (0..3).map(|k| (h[k] - mean[k]).abs()).fold(0.0, f32::max);
            assert!(
                off < 0.25 * spread,
                "{h:?} against {mean:?} (spread {spread})"
            );
        }
        let cycle_mean = [0, 1, 2].map(|k| last_cycle.iter().map(|h| h[k]).sum::<f32>() / 8.0);
        assert!(
            (0..3).all(|k| (cycle_mean[k] - mean[k]).abs() < 1e-3),
            "{cycle_mean:?}"
        );
        // A history outside the box is clipped first: one frame of a far-off history
        // lands within the box, not near the old value.
        let ghost = blend(values[0], [20.0, 0.0, 0.0], (lo, hi), BLEND);
        assert!(luminance(ghost) < 1.0, "{ghost:?}");
    }
    const GPU_SIZE: (u32, u32) = (40, 24);

    /// Random half-float colours from 0 to 4, one per pixel of `GPU_SIZE`.
    fn random_image(rng: &mut Rng) -> Vec<Rgb> {
        let n = (GPU_SIZE.0 * GPU_SIZE.1) as usize;
        (0..n)
            .map(|_| [0; 3].map(|_| f16_to_f32(f32_to_f16(rng.next_f32() * 4.0))))
            .collect()
    }

    /// `image` read at texel (x, y), clamped to the edge, as the sampler does.
    fn texel(image: &[Rgb], x: i32, y: i32) -> Rgb {
        let (w, h) = (GPU_SIZE.0 as i32, GPU_SIZE.1 as i32);
        image[(y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize]
    }

    fn bilinear(image: &[Rgb], uv: [f32; 2]) -> Rgb {
        let (x, y) = (
            uv[0] * GPU_SIZE.0 as f32 - 0.5,
            uv[1] * GPU_SIZE.1 as f32 - 0.5,
        );
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as i32, y0 as i32);
        let row = |yy| {
            let (a, b) = (texel(image, x0, yy), texel(image, x0 + 1, yy));
            [0, 1, 2].map(|k| a[k] + (b[k] - a[k]) * fx)
        };
        let (top, bottom) = (row(y0), row(y0 + 1));
        [0, 1, 2].map(|k| top[k] + (bottom[k] - top[k]) * fy)
    }

    /// A CPU copy of `history_catmull_rom`.
    fn catmull_rom(image: &[Rgb], uv: [f32; 2]) -> Rgb {
        let size = [GPU_SIZE.0 as f32, GPU_SIZE.1 as f32];
        let axis = |k: usize| {
            let position = uv[k] * size[k];
            let center = (position - 0.5).floor() + 0.5;
            let f = position - center;
            let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
            let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
            let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
            let w3 = f * f * (-0.5 + 0.5 * f);
            let w12 = w1 + w2;
            let at = |t: f32| t / size[k];
            // (uv0, uv12, uv3) and their weights (w0, w12, w3).
            (
                [at(center - 1.0), at(center + w2 / w12), at(center + 2.0)],
                [w0, w12, w3],
            )
        };
        let ((ux, wx), (uy, wy)) = (axis(0), axis(1));
        // The five taps of the plus shape, as (x index, y index).
        let taps = [(1, 0), (0, 1), (1, 1), (2, 1), (1, 2)];
        let mut sum = [0.0; 3];
        let mut weight = 0.0;
        for (i, j) in taps {
            let c = bilinear(image, [ux[i], uy[j]]);
            let w = wx[i] * wy[j];
            for k in 0..3 {
                sum[k] += c[k] * w;
            }
            weight += w;
        }
        sum.map(|v| (v / weight).max(0.0))
    }

    /// One frame of the GPU test: the HDR image, the depth buffer and the camera.
    struct TestFrame {
        image: Vec<Rgb>,
        depth: Vec<f32>,
        view: View,
        exposure: f32,
    }

    /// `values` read at pixel (x, y), clamped to the edge.
    fn at<T: Copy>(values: &[T], x: i32, y: i32) -> T {
        let (w, h) = (GPU_SIZE.0 as i32, GPU_SIZE.1 as i32);
        values[(y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize]
    }

    /// The distance `taa_resolve` stores for a depth buffer value.
    fn stored_distance(depth: f32) -> f32 {
        if depth >= 1.0 {
            1e30
        } else {
            view_distance(depth, (NEAR, FAR))
        }
    }

    /// A CPU copy of `taa_resolve` at pixel (x, y) of `frame`, with `last` (RGB and the
    /// frame count in alpha) and its depth buffer from the frame before, drawn with
    /// `prev`. Returns the result and its frame count.
    fn resolve(
        frame: &TestFrame,
        prev: &TestFrame,
        last: &[[f32; 4]],
        (x, y): (i32, i32),
    ) -> [f32; 4] {
        let fresh = texel(&frame.image, x, y);
        let d = at(&frame.depth, x, y);
        let mut m1 = [0.0; 3];
        let mut m2 = [0.0; 3];
        for dy in -1..=1 {
            for dx in -1..=1 {
                let s = rgb_to_ycocg(texel(&frame.image, x + dx, y + dy));
                for k in 0..3 {
                    m1[k] += s[k];
                    m2[k] += s[k] * s[k];
                }
            }
        }
        let m1 = m1.map(|v| v / 9.0);
        let sigma = [0, 1, 2].map(|k| (m2[k] / 9.0 - m1[k] * m1[k]).max(0.0).sqrt());
        let pixel = [x as f32 + 0.5, y as f32 + 0.5];
        let (p, w) = reproject(&frame.view, &prev.view.view_proj(), pixel, d);
        let size = [GPU_SIZE.0 as f32, GPU_SIZE.1 as f32];
        let uv = [p[0] / size[0], p[1] / size[1]];
        let alone = [fresh[0], fresh[1], fresh[2], 1.0];
        if uv.iter().any(|&v| !(0.0..=1.0).contains(&v)) || w <= 0.0 {
            return alone;
        }
        // Uncovered: everything the last frame showed in the 3x3 pixels around there is
        // nearer.
        let (cx, cy) = (p[0].floor() as i32, p[1].floor() as i32);
        let farthest = (-1..=1)
            .flat_map(|dy| (-1..=1).map(move |dx| (cx + dx, cy + dy)))
            .map(|(ax, ay)| stored_distance(at(&prev.depth, ax, ay)))
            .fold(0.0, f32::max);
        let limit = if d >= 1.0 {
            1e30
        } else {
            w * (1.0 - UNCOVERED_RATIO)
        };
        if farthest < limit {
            return alone;
        }
        let rgb: Vec<Rgb> = last.iter().map(|c| [c[0], c[1], c[2]]).collect();
        let alpha: Vec<Rgb> = last.iter().map(|c| [c[3]; 3]).collect();
        let held = bilinear(&alpha, uv)[0];
        let h = catmull_rom(&rgb, uv).map(|v| v * frame.exposure / prev.exposure);
        let lo = [0, 1, 2].map(|k| m1[k] - sigma[k]);
        let hi = [0, 1, 2].map(|k| m1[k] + sigma[k]);
        let speed = (p[0] - pixel[0]).hypot(p[1] - pixel[1]);
        let share = (BLEND + MOTION_BLEND * speed)
            .min(MAX_BLEND)
            .max(1.0 / (held + 1.0));
        let c = blend(fresh, h, (lo, hi), share);
        [c[0], c[1], c[2], (held + 1.0).min(255.0)]
    }

    /// Runs the TAA pass on the GPU over `frames` and returns each frame's result (RGB
    /// and the frame count), or `None` without a GPU. The depth buffer is an `R32Float`
    /// texture, which the pass reads as it reads `Depth32Float`, so the test can write it.
    fn gpu_resolve(frames: &[TestFrame]) -> Option<Vec<Vec<[f32; 4]>>> {
        let instance = crate::renderer::create_instance();
        let gpu = pollster::block_on(crate::renderer::open_gpu(&instance, None)).ok()?;
        let (device, queue) = (gpu.device, gpu.queue);
        let (width, height) = GPU_SIZE;
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = |format| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let hdr = texture(wgpu::TextureFormat::Rgba16Float);
        let depth = texture(wgpu::TextureFormat::R32Float);
        let hdr_view = hdr.create_view(&Default::default());
        let depth_view = depth.create_view(&Default::default());
        let mut taa = Taa::new(&device, &hdr_view, &depth_view, GPU_SIZE);
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(width * 8 * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let write = |target: &wgpu::Texture, bytes: &[u8]| {
            queue.write_texture(
                target.as_image_copy(),
                bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(width * (bytes.len() as u32 / (width * height))),
                    rows_per_image: Some(height),
                },
                extent,
            );
        };
        let mut results = Vec::new();
        for frame in frames {
            let pixels: Vec<u16> = frame
                .image
                .iter()
                .flat_map(|c| [c[0], c[1], c[2], 1.0])
                .map(f32_to_f16)
                .collect();
            write(&hdr, bytemuck::cast_slice(&pixels));
            write(&depth, bytemuck::cast_slice(&frame.depth));
            let mut encoder = device.create_command_encoder(&Default::default());
            taa.encode(&queue, &mut encoder, &frame.view, frame.exposure, None);
            // 40 pixels of 8 bytes is 320 bytes, not a multiple of 256: copy row by row.
            for y in 0..height {
                encoder.copy_texture_to_buffer(
                    wgpu::TexelCopyTextureInfo {
                        texture: taa.current_texture(),
                        mip_level: 0,
                        origin: wgpu::Origin3d { x: 0, y, z: 0 },
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyBufferInfo {
                        buffer: &readback,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: u64::from(y * width * 8),
                            bytes_per_row: None,
                            rows_per_image: None,
                        },
                    },
                    wgpu::Extent3d {
                        width,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                );
            }
            queue.submit([encoder.finish()]);
            readback
                .slice(..)
                .map_async(wgpu::MapMode::Read, |r| r.unwrap());
            device.poll(wgpu::PollType::wait_indefinitely()).ok()?;
            let halves: Vec<u16> =
                bytemuck::cast_slice(&readback.slice(..).get_mapped_range().ok()?).to_vec();
            readback.unmap();
            results.push(
                halves
                    .chunks(4)
                    .map(|p| [0, 1, 2, 3].map(|k| f16_to_f32(p[k])))
                    .collect(),
            );
        }
        Some(results)
    }

    #[test]
    fn the_shader_matches_its_cpu_copy() {
        // 12 frames of random images. The camera moves sideways and turns 4 degrees a
        // frame (about 2 pixels), so the history is read between texels, part of each
        // image comes from outside the last one, and the motion raises the blend. A wall
        // 5 units away, with a column 1 unit away over x 10 to 19 in every second frame:
        // the frames after those find the wall behind the column uncovered. The exposure
        // changes too.
        let mut rng = Rng::new(11);
        let (width, height) = GPU_SIZE;
        let depth_at = |distance: f32| (FAR - NEAR * FAR / distance) / (FAR - NEAR);
        let frames: Vec<TestFrame> = (0..12)
            .map(|i| TestFrame {
                image: random_image(&mut rng),
                depth: (0..width * height)
                    .map(|p| match (i % 2, p % width) {
                        (0, 10..20) => depth_at(1.0),
                        _ => depth_at(5.0),
                    })
                    .collect(),
                view: View {
                    camera: Camera::new(
                        Vec3::new(0.002 * i as f32, 0.0, 0.0),
                        (4.0 * i as f32).to_radians(),
                        0.0,
                    ),
                    fov_y: 45f32.to_radians(),
                    near_far: (NEAR, FAR),
                    size: GPU_SIZE,
                },
                exposure: 1.0 + 0.05 * i as f32,
            })
            .collect();
        let Some(gpu) = gpu_resolve(&frames) else {
            eprintln!("no GPU: skipped");
            return;
        };
        // The first frame has no history: it is its own result, with a count of 1.
        let alone: Vec<[f32; 4]> = frames[0]
            .image
            .iter()
            .map(|c| [c[0], c[1], c[2], 1.0])
            .collect();
        assert_eq!(gpu[0], alone);
        // Each later frame against the CPU copy, given the GPU's own last result.
        let mut errors = Vec::new();
        let (mut uncovered, mut kept, mut counts_differ) = (0, 0, 0);
        for i in 1..frames.len() {
            for y in 0..height as i32 {
                for x in 0..width as i32 {
                    let cpu = resolve(&frames[i], &frames[i - 1], &gpu[i - 1], (x, y));
                    let gpu = gpu[i][(y * width as i32 + x) as usize];
                    if cpu[3] == 1.0 {
                        uncovered += 1;
                    } else {
                        kept += 1;
                    }
                    // The count is a bilinear read: allow the GPU's 8-bit weights.
                    if (cpu[3] - gpu[3]).abs() > 0.05 {
                        counts_differ += 1;
                    }
                    errors.push(
                        (0..3)
                            .map(|k| (cpu[k] - gpu[k]).abs() / cpu[k].max(1.0))
                            .fold(0.0, f32::max),
                    );
                }
            }
        }
        let n = errors.len();
        assert!(
            uncovered > n / 10 && kept > n / 2,
            "{uncovered} dropped, {kept} kept"
        );
        // Pixels on the edge of the column may land on either side of the 5% limit.
        assert!(counts_differ < n / 100, "{counts_differ} counts differ");
        errors.sort_by(f32::total_cmp);
        let (median, p99) = (errors[n / 2], errors[n * 99 / 100]);
        // Relative to the value (at least 1). The GPU's bilinear weights have 8 fraction
        // bits, and the result is a half float: measured median 0.0007, p99 0.0032, worst
        // 0.0086; 1966 of 10560 pixels dropped their history, none counted differently.
        assert!(median < 2e-3 && p99 < 1e-2, "median {median}, p99 {p99}");
    }
}
