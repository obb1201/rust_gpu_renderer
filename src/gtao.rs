//! Ground-truth ambient occlusion (GTAO, phase 4 PR 4.1): how much of the sky each
//! pixel's surface can see past the geometry right around it, from the depth buffer.
//! The probes (probes.rs) are 0.1 scene units apart, so they cannot see creases,
//! corners and contact areas smaller than that; GTAO can.
//!
//! After the depth prepass, a compute pass (`gtao.wgsl`) works at half resolution:
//! `gtao_main` writes each pixel's visibility (1 slice of 8 steps, radius `RADIUS`)
//! into a raw texture, and `gtao_blur` blurs it 5x5 with depth weights into the AO
//! texture, with each pixel's distance from the camera plane beside it. The main pass
//! reads it in `shade` (shader.wgsl): the diffuse sky light is scaled by the
//! multi-bounce fit, the sky reflection by specular occlusion; the sun and emission
//! are not touched. `--ao off` skips the pass and gives the frame without it.

use wgpu::util::DeviceExt;

/// How far occluders count, in world units (the scene is fitted to 3 units, so 0.10
/// is about 1 m in Sponza). 0.15 and 0.20 gained less per millisecond than 0.10
/// itself (docs/phase-4-plan.md).
pub const RADIUS: f32 = 0.10;
/// The outer share of the radius over which an occluder fades out (XeGTAO's default).
const FALLOFF_RANGE: f32 = 0.615;
/// Depth pixels per AO pixel along each axis. Full resolution scored the same as half
/// for 3.5 times the cost.
const SCALE: u32 = 2;
/// The `@workgroup_size` of both entry points, along x and y.
const WORKGROUP: u32 = 8;
const RAW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
/// AO in red, the distance from the camera plane in green.
const AO_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg32Float;

/// The pass's settings. Must match `Gtao` in gtao.wgsl: 48 bytes.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GtaoParams {
    full_size: [f32; 2],
    inv_full_size: [f32; 2],
    tan_half: [f32; 2],
    near: f32,
    far: f32,
    radius: f32,
    falloff_range: f32,
    scale: f32,
    pad: f32,
}

const _: () = assert!(size_of::<GtaoParams>() == 48);

impl GtaoParams {
    fn new((width, height): (u32, u32), fov_y: f32, near: f32, far: f32) -> GtaoParams {
        let tan_y = (fov_y / 2.0).tan();
        GtaoParams {
            full_size: [width as f32, height as f32],
            inv_full_size: [1.0 / width as f32, 1.0 / height as f32],
            tan_half: [tan_y * width as f32 / height as f32, tan_y],
            near,
            far,
            radius: RADIUS,
            falloff_range: FALLOFF_RANGE,
            scale: SCALE as f32,
            pad: 0.0,
        }
    }
}

/// What the main pass reads with the AO texture. Must match `Ao` in shader.wgsl: 16
/// bytes.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct AoParams {
    /// 1: scale the sky light by the AO texture. 0: draw the frame without AO.
    enabled: u32,
    near: f32,
    far: f32,
    pad: f32,
}

const _: () = assert!(size_of::<AoParams>() == 16);

/// The AO size for a depth buffer of `width` x `height`.
fn ao_size((width, height): (u32, u32)) -> (u32, u32) {
    (width.div_ceil(SCALE), height.div_ceil(SCALE))
}

/// Everything that depends on the frame's size: made again on resize.
struct Targets {
    ao_size: (u32, u32),
    // Read back by the tests; the bind groups below keep them alive otherwise.
    #[cfg_attr(not(test), allow(dead_code))]
    raw: wgpu::Texture,
    #[cfg_attr(not(test), allow(dead_code))]
    ao: wgpu::Texture,
    main_group: wgpu::BindGroup,
    blur_group: wgpu::BindGroup,
    /// Group 3 of the scene pipelines, with AO on and off.
    scene_on: wgpu::BindGroup,
    scene_off: wgpu::BindGroup,
}

/// The bind group layouts and uniform buffers, which do not depend on the size.
struct Bindings {
    main_layout: wgpu::BindGroupLayout,
    blur_layout: wgpu::BindGroupLayout,
    /// Group 3 of the scene pipelines: the AO texture and `AoParams`.
    scene_layout: wgpu::BindGroupLayout,
    params: wgpu::Buffer,
    on_params: wgpu::Buffer,
    off_params: wgpu::Buffer,
}

impl Bindings {
    /// The textures and bind groups for a depth buffer `depth` of `size` pixels.
    fn targets(
        &self,
        device: &wgpu::Device,
        depth: &wgpu::TextureView,
        size: (u32, u32),
    ) -> Targets {
        let ao_size = ao_size(size);
        let texture = |label, format| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: ao_size.0,
                    height: ao_size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::STORAGE_BINDING
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        };
        let raw = texture("gtao raw", RAW_FORMAT);
        let ao = texture("gtao", AO_FORMAT);
        let raw_view = raw.create_view(&Default::default());
        let ao_view = ao.create_view(&Default::default());
        let group = |layout, entries: &[(u32, wgpu::BindingResource)]| {
            let entries: Vec<wgpu::BindGroupEntry> = entries
                .iter()
                .map(|(binding, resource)| wgpu::BindGroupEntry {
                    binding: *binding,
                    resource: resource.clone(),
                })
                .collect();
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gtao bind group"),
                layout,
                entries: &entries,
            })
        };
        use wgpu::BindingResource::TextureView as View;
        let params = self.params.as_entire_binding();
        Targets {
            ao_size,
            main_group: group(
                &self.main_layout,
                &[(0, View(depth)), (1, params.clone()), (2, View(&raw_view))],
            ),
            blur_group: group(
                &self.blur_layout,
                &[
                    (0, View(depth)),
                    (1, params),
                    (3, View(&raw_view)),
                    (4, View(&ao_view)),
                ],
            ),
            scene_on: group(
                &self.scene_layout,
                &[(0, View(&ao_view)), (1, self.on_params.as_entire_binding())],
            ),
            scene_off: group(
                &self.scene_layout,
                &[
                    (0, View(&ao_view)),
                    (1, self.off_params.as_entire_binding()),
                ],
            ),
            raw,
            ao,
        }
    }
}

/// The GTAO pass and the bind group it gives the main pass.
pub struct Gtao {
    main_pipeline: wgpu::ComputePipeline,
    blur_pipeline: wgpu::ComputePipeline,
    bindings: Bindings,
    targets: Targets,
    /// The vertical field of view in radians, and the near and far planes.
    fov_y: f32,
    near_far: (f32, f32),
}

impl Gtao {
    /// Compiles the pass and makes its textures for `depth`, a depth buffer of `size`
    /// pixels seen with a vertical field of view of `fov_y` radians and the near and
    /// far planes `near` and `far`. `depth` must have `TEXTURE_BINDING` usage; it is
    /// read as an unfilterable float texture, which a `Depth32Float` view allows.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        depth: &wgpu::TextureView,
        size: (u32, u32),
        fov_y: f32,
        (near, far): (f32, f32),
    ) -> Gtao {
        let module = device.create_shader_module(wgpu::include_wgsl!("gtao.wgsl"));
        let texture = |binding, visibility| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let uniform = |binding, visibility| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let storage = |binding, format| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::StorageTexture {
                access: wgpu::StorageTextureAccess::WriteOnly,
                format,
                view_dimension: wgpu::TextureViewDimension::D2,
            },
            count: None,
        };
        let compute = wgpu::ShaderStages::COMPUTE;
        let fragment = wgpu::ShaderStages::FRAGMENT;
        let layout = |label, entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries,
            })
        };
        let ao_params = |enabled| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("ao params"),
                contents: bytemuck::bytes_of(&AoParams {
                    enabled,
                    near,
                    far,
                    pad: 0.0,
                }),
                usage: wgpu::BufferUsages::UNIFORM,
            })
        };
        let bindings = Bindings {
            main_layout: layout(
                "gtao layout",
                &[
                    texture(0, compute),
                    uniform(1, compute),
                    storage(2, RAW_FORMAT),
                ],
            ),
            blur_layout: layout(
                "gtao blur layout",
                &[
                    texture(0, compute),
                    uniform(1, compute),
                    texture(3, compute),
                    storage(4, AO_FORMAT),
                ],
            ),
            scene_layout: layout("ao layout", &[texture(0, fragment), uniform(1, fragment)]),
            params: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gtao params"),
                size: size_of::<GtaoParams>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            on_params: ao_params(1),
            off_params: ao_params(0),
        };
        let pipeline = |layout: &wgpu::BindGroupLayout, entry: &str| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(entry),
                bind_group_layouts: &[Some(layout)],
                immediate_size: 0,
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let gtao = Gtao {
            main_pipeline: pipeline(&bindings.main_layout, "gtao_main"),
            blur_pipeline: pipeline(&bindings.blur_layout, "gtao_blur"),
            targets: bindings.targets(device, depth, size),
            bindings,
            fov_y,
            near_far: (near, far),
        };
        gtao.write_params(queue, size);
        gtao
    }

    fn write_params(&self, queue: &wgpu::Queue, size: (u32, u32)) {
        let (near, far) = self.near_far;
        let params = GtaoParams::new(size, self.fov_y, near, far);
        queue.write_buffer(&self.bindings.params, 0, bytemuck::bytes_of(&params));
    }

    /// Makes the textures again for a new depth buffer `depth` of `size` pixels.
    pub fn resize(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        depth: &wgpu::TextureView,
        size: (u32, u32),
    ) {
        self.targets = self.bindings.targets(device, depth, size);
        self.write_params(queue, size);
    }

    /// The layout of `scene_group`, group 3 of the scene pipelines.
    pub fn scene_layout(&self) -> &wgpu::BindGroupLayout {
        &self.bindings.scene_layout
    }

    /// Group 3 of the scene pipelines: with `on`, the main pass scales the sky light
    /// by the AO texture; without, it draws the frame without AO.
    pub fn scene_group(&self, on: bool) -> &wgpu::BindGroup {
        if on {
            &self.targets.scene_on
        } else {
            &self.targets.scene_off
        }
    }

    /// Records the pass: GTAO, then the blur, into the AO texture.
    pub fn encode(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        timestamp_writes: Option<wgpu::ComputePassTimestampWrites>,
    ) {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("gtao pass"),
            timestamp_writes,
        });
        let (width, height) = self.targets.ao_size;
        let groups = (width.div_ceil(WORKGROUP), height.div_ceil(WORKGROUP));
        pass.set_pipeline(&self.main_pipeline);
        pass.set_bind_group(0, &self.targets.main_group, &[]);
        pass.dispatch_workgroups(groups.0, groups.1, 1);
        // wgpu makes the GPU finish the first dispatch's writes before the second
        // reads them: each dispatch of a compute pass is its own usage scope.
        pass.set_pipeline(&self.blur_pipeline);
        pass.set_bind_group(0, &self.targets.blur_group, &[]);
        pass.dispatch_workgroups(groups.0, groups.1, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Vec3;
    use crate::renderer::{FAR, NEAR};
    use std::f32::consts::{FRAC_PI_2, PI};

    fn fract(x: f32) -> f32 {
        x - x.floor()
    }

    /// WGSL's `sign`: 0 for 0.
    fn sign(x: f32) -> f32 {
        if x > 0.0 {
            1.0
        } else if x < 0.0 {
            -1.0
        } else {
            0.0
        }
    }

    fn ign(x: f32, y: f32) -> f32 {
        fract(52.982_92 * fract(x * 0.06711056 + y * 0.00583715))
    }

    /// A CPU copy of `gtao_main` and `gtao_blur` in gtao.wgsl, with the slices, steps
    /// and falloff as settings, so the tests can also run it close to the exact
    /// integral.
    struct CpuGtao<'a> {
        depth: &'a [f32],
        params: GtaoParams,
        slices: u32,
        steps: u32,
    }

    impl CpuGtao<'_> {
        fn shader(depth: &[f32], size: (u32, u32), fov_y: f32) -> CpuGtao<'_> {
            CpuGtao {
                depth,
                params: GtaoParams::new(size, fov_y, NEAR, FAR),
                slices: 1,
                steps: 8,
            }
        }

        fn full_size(&self) -> (i32, i32) {
            (
                self.params.full_size[0] as i32,
                self.params.full_size[1] as i32,
            )
        }

        fn view_z(&self, depth: f32) -> f32 {
            let (near, far) = (self.params.near, self.params.far);
            near * far / (depth * (far - near) - far)
        }

        fn depth_pixel(&self, p: [f32; 2]) -> (i32, i32) {
            let (w, h) = self.full_size();
            let s = self.params.scale;
            (
                ((p[0] * s).floor() as i32).clamp(0, w - 1),
                ((p[1] * s).floor() as i32).clamp(0, h - 1),
            )
        }

        fn depth_at(&self, (x, y): (i32, i32)) -> f32 {
            self.depth[(y * self.full_size().0 + x) as usize]
        }

        fn view_position(&self, q: (i32, i32)) -> Vec3 {
            let p = &self.params;
            let u = (q.0 as f32 + 0.5) * p.inv_full_size[0];
            let v = (q.1 as f32 + 0.5) * p.inv_full_size[1];
            let z = self.view_z(self.depth_at(q));
            Vec3::new(
                (u * 2.0 - 1.0) * p.tan_half[0] * -z,
                (1.0 - v * 2.0) * p.tan_half[1] * -z,
                z,
            )
        }

        /// `gtao_main` at AO pixel `(x, y)`.
        fn raw(&self, x: u32, y: u32) -> f32 {
            let pc = [x as f32 + 0.5, y as f32 + 0.5];
            let noise_slice = ign(pc[0], pc[1]);
            let noise_step = fract(noise_slice * 7.31 + ign(pc[1] * 1.37, pc[0] * 1.37));
            self.visibility(pc, noise_slice, noise_step)
        }

        fn visibility(&self, pc: [f32; 2], noise_slice: f32, noise_step: f32) -> f32 {
            let q = self.depth_pixel(pc);
            if self.depth_at(q) >= 1.0 {
                return 1.0;
            }
            let at = |dx: f32, dy: f32| self.depth_pixel([pc[0] + dx, pc[1] + dy]);
            let p = self.view_position(q);
            let (ql, qr, qu, qd) = (at(-1.0, 0.0), at(1.0, 0.0), at(0.0, -1.0), at(0.0, 1.0));
            let (left, right) = (self.view_position(ql), self.view_position(qr));
            let (up, down) = (self.view_position(qu), self.view_position(qd));
            let use_right =
                ((right.z - p.z).abs() < (p.z - left.z).abs() && qr.0 != q.0) || ql.0 == q.0;
            let use_down =
                ((down.z - p.z).abs() < (p.z - up.z).abs() && qd.1 != q.1) || qu.1 == q.1;
            let dx = if use_right { right - p } else { p - left };
            let dy = if use_down { down - p } else { p - up };
            let v = (-p).normalize();
            let mut n = dy.cross(dx).normalize();
            if n.dot(v) < 0.0 {
                n = -n;
            }
            let g = &self.params;
            let screen_radius = g.radius * g.full_size[1] / (g.scale * 2.0 * g.tan_half[1] * -p.z);
            let falloff = g.radius * g.falloff_range;
            let falloff_mul = -1.0 / falloff;
            let falloff_add = g.radius * (1.0 - g.falloff_range) / falloff + 1.0;
            let mut visibility = 0.0;
            for s in 0..self.slices {
                let phi = (s as f32 + noise_slice) * PI / self.slices as f32;
                let omega = [phi.cos(), -phi.sin()];
                let dir = Vec3::new(phi.cos(), phi.sin(), 0.0);
                let ortho = dir - v * dir.dot(v);
                let axis = ortho.cross(v).normalize();
                let proj_n = n - axis * n.dot(axis);
                let proj_len = proj_n.length().max(1e-4);
                let slide = axis - proj_n * (n.dot(axis) / (proj_len * proj_len));
                let cos_n = (proj_n.dot(v) / proj_len).clamp(0.0, 1.0);
                let angle_n = sign(ortho.dot(n)) * cos_n.acos();
                let low0 = (angle_n + FRAC_PI_2).cos();
                let low1 = (angle_n - FRAC_PI_2).cos();
                let (mut horizon0, mut horizon1) = (low0, low1);
                for j in 0..self.steps {
                    let t = (j as f32 + noise_step) / self.steps as f32;
                    let t = t * t;
                    let offset = [
                        (omega[0] * (t * screen_radius + 1.3)).round_ties_even(),
                        (omega[1] * (t * screen_radius + 1.3)).round_ties_even(),
                    ];
                    let d0 = self
                        .view_position(self.depth_pixel([pc[0] + offset[0], pc[1] + offset[1]]))
                        - p;
                    let d1 = self
                        .view_position(self.depth_pixel([pc[0] - offset[0], pc[1] - offset[1]]))
                        - p;
                    let s0 = d0 - slide * d0.dot(axis);
                    let s1 = d1 - slide * d1.dot(axis);
                    let l0 = d0.length().max(1e-6);
                    let l1 = d1.length().max(1e-6);
                    let w0 = (l0 * falloff_mul + falloff_add).clamp(0.0, 1.0);
                    let w1 = (l1 * falloff_mul + falloff_add).clamp(0.0, 1.0);
                    let mix = |a: f32, b: f32, w: f32| a + (b - a) * w;
                    horizon0 = horizon0.max(mix(low0, s0.dot(v) / s0.length().max(1e-6), w0));
                    horizon1 = horizon1.max(mix(low1, s1.dot(v) / s1.length().max(1e-6), w1));
                }
                let h0 = angle_n
                    + (-horizon1.clamp(-1.0, 1.0).acos() - angle_n).clamp(-FRAC_PI_2, FRAC_PI_2);
                let h1 = angle_n
                    + (horizon0.clamp(-1.0, 1.0).acos() - angle_n).clamp(-FRAC_PI_2, FRAC_PI_2);
                let arc =
                    |h: f32| (cos_n + 2.0 * h * angle_n.sin() - (2.0 * h - angle_n).cos()) / 4.0;
                let density = v.z.abs() / (1.0 - dir.dot(v) * dir.dot(v));
                visibility += density * proj_len * (arc(h0) + arc(h1));
            }
            visibility / self.slices as f32
        }

        /// `gtao_blur` at AO pixel `(x, y)` of `raw` (AO size): the AO and the distance.
        fn blur(&self, raw: &[f32], (w, h): (u32, u32), x: u32, y: u32) -> (f32, f32) {
            let center =
                |x: i32, y: i32| self.depth_at(self.depth_pixel([x as f32 + 0.5, y as f32 + 0.5]));
            let d = center(x as i32, y as i32);
            let z = self.view_z(d);
            if d >= 1.0 {
                return (1.0, -z);
            }
            let (mut sum, mut weight_sum) = (0.0, 0.0);
            for oy in -2..=2 {
                for ox in -2..=2 {
                    let tx = (x as i32 + ox).clamp(0, w as i32 - 1);
                    let ty = (y as i32 + oy).clamp(0, h as i32 - 1);
                    let tap_z = self.view_z(center(tx, ty));
                    let spatial = (-((ox * ox + oy * oy) as f32) / 4.5).exp();
                    let weight = spatial * (1.0 - (tap_z - z).abs() / (0.05 * z.abs())).max(0.0);
                    sum += raw[(ty * w as i32 + tx) as usize] * weight;
                    weight_sum += weight;
                }
            }
            (sum / weight_sum.max(1e-6), -z)
        }
    }

    /// A test camera: at the origin, looking along -z, square pixels.
    struct View {
        size: (u32, u32),
        fov_y: f32,
    }

    impl View {
        fn tan_half(&self) -> (f32, f32) {
            let tan_y = (self.fov_y / 2.0).tan();
            (tan_y * self.size.0 as f32 / self.size.1 as f32, tan_y)
        }

        /// The ray through the centre of pixel `(x, y)`, with z = -1.
        fn ray(&self, x: u32, y: u32) -> Vec3 {
            let (tx, ty) = self.tan_half();
            let u = (x as f32 + 0.5) / self.size.0 as f32;
            let v = (y as f32 + 0.5) / self.size.1 as f32;
            Vec3::new((u * 2.0 - 1.0) * tx, (1.0 - v * 2.0) * ty, -1.0)
        }

        /// The depth buffer of a scene: `hit` gives how far along a ray with z = -1
        /// it meets the nearest surface (the point's distance from the camera plane),
        /// or `None` for the sky.
        fn depth_buffer(&self, hit: impl Fn(Vec3) -> Option<f32>) -> Vec<f32> {
            let mut depth = Vec::new();
            for y in 0..self.size.1 {
                for x in 0..self.size.0 {
                    depth.push(match hit(self.ray(x, y)) {
                        // The inverse of `view_z`.
                        Some(t) => (FAR - NEAR * FAR / t) / (FAR - NEAR),
                        None => 1.0,
                    });
                }
            }
            depth
        }

        /// The pixel whose ray is closest to view-space point `p`.
        fn pixel(&self, p: Vec3) -> (u32, u32) {
            let (tx, ty) = self.tan_half();
            let u = (p.x / (-p.z * tx) + 1.0) / 2.0;
            let v = (1.0 - p.y / (-p.z * ty)) / 2.0;
            (
                (u * self.size.0 as f32) as u32,
                (v * self.size.1 as f32) as u32,
            )
        }
    }

    /// Where a ray `d` meets the plane through `point` with normal `n`, from the
    /// front, or `None`.
    fn plane(d: Vec3, point: Vec3, n: Vec3) -> Option<f32> {
        let along = n.dot(d);
        let t = n.dot(point) / along;
        (along < 0.0 && t > 0.0).then_some(t)
    }

    fn nearest(hits: impl IntoIterator<Item = Option<f32>>) -> Option<f32> {
        hits.into_iter().flatten().min_by(f32::total_cmp)
    }

    /// A floor at y = -1 in front of a wall at z = -2.2: a right-angle corner. With
    /// `step`, the floor goes on 0.1 higher behind the wall, which is then a riser.
    fn corner(d: Vec3, step: bool) -> Option<f32> {
        let wall = 2.2;
        let top = if step { -0.9 } else { f32::INFINITY };
        let floor =
            plane(d, Vec3::new(0.0, -1.0, 0.0), Vec3::new(0.0, 1.0, 0.0)).filter(|&t| t <= wall);
        let riser = plane(d, Vec3::new(0.0, 0.0, -wall), Vec3::new(0.0, 0.0, 1.0))
            .filter(|&t| (-1.0..=top).contains(&(d.y * t)));
        let upper =
            plane(d, Vec3::new(0.0, top, 0.0), Vec3::new(0.0, 1.0, 0.0)).filter(|&t| t >= wall);
        nearest([floor, riser, if step { upper } else { None }])
    }

    /// The cosine-weighted share of the hemisphere around `n` that point `p` sees
    /// within `radius`, by marching rays through the depth buffer as through a
    /// height field: a ray is blocked where it passes behind the depth buffer.
    fn brute_force(gtao: &CpuGtao, p: Vec3, n: Vec3, radius: f32) -> f32 {
        let t = if n.x.abs() < 0.9 {
            Vec3::new(1.0, 0.0, 0.0)
        } else {
            Vec3::new(0.0, 1.0, 0.0)
        };
        let b = n.cross(t).normalize();
        let t = b.cross(n);
        let (w, h) = gtao.full_size();
        let g = &gtao.params;
        let blocked = |x: Vec3| {
            let u = (x.x / (-x.z * g.tan_half[0]) + 1.0) / 2.0;
            let v = (1.0 - x.y / (-x.z * g.tan_half[1])) / 2.0;
            // Depth read bilinearly: it is affine in screen space over a plane, so the
            // height field has no steps between pixel centres.
            let (fx, fy) = (u * w as f32 - 0.5, v * h as f32 - 0.5);
            let (x0, y0) = (fx.floor(), fy.floor());
            let (tx, ty) = (fx - x0, fy - y0);
            let at = |dx: i32, dy: i32| {
                gtao.depth_at((
                    (x0 as i32 + dx).clamp(0, w - 1),
                    (y0 as i32 + dy).clamp(0, h - 1),
                ))
            };
            let top = at(0, 0) + (at(1, 0) - at(0, 0)) * tx;
            let bottom = at(0, 1) + (at(1, 1) - at(0, 1)) * tx;
            x.z < gtao.view_z(top + (bottom - top) * ty) * (1.0 - 1e-5)
        };
        const N: u32 = 96;
        const MARCH: u32 = 300;
        let mut seen = 0;
        for i in 0..N {
            for j in 0..N {
                // Cosine-weighted directions on an N x N grid of strata.
                let u1 = (i as f32 + 0.5) / N as f32;
                let u2 = (j as f32 + 0.5) / N as f32;
                let r = u1.sqrt();
                let a = 2.0 * PI * u2;
                let d = t * (r * a.cos()) + b * (r * a.sin()) + n * (1.0 - u1).sqrt();
                // From 1.3 pixels out, as GTAO's first step.
                let start = 1.3 * 2.0 * g.tan_half[1] * -p.z / g.full_size[1];
                let hit = (0..MARCH).any(|k| {
                    let s = start + (radius - start) * (k as f32 + 0.5) / MARCH as f32;
                    blocked(p + d * s)
                });
                if !hit {
                    seen += 1;
                }
            }
        }
        seen as f32 / (N * N) as f32
    }

    /// GTAO close to its exact integral: 64 slices of 64 steps, full resolution and a
    /// sharp edge at the radius, as the brute force has.
    fn exact<'a>(depth: &'a [f32], view: &View, radius: f32) -> CpuGtao<'a> {
        let mut params = GtaoParams::new(view.size, view.fov_y, NEAR, FAR);
        params.radius = radius;
        params.falloff_range = 1e-3;
        params.scale = 1.0;
        CpuGtao {
            depth,
            params,
            slices: 64,
            steps: 64,
        }
    }

    const TEST_VIEW: View = View {
        size: (512, 512),
        fov_y: FRAC_PI_2,
    };

    #[test]
    fn a_flat_plane_is_not_occluded() {
        let n = Vec3::new(0.3, 0.8, 0.5).normalize();
        let depth = TEST_VIEW.depth_buffer(|d| plane(d, Vec3::new(0.0, 0.0, -2.0), n));
        let gtao = exact(&depth, &TEST_VIEW, 0.3);
        for (x, y) in [(256, 256), (200, 300), (330, 180)] {
            let pc = [x as f32 + 0.5, y as f32 + 0.5];
            let visibility = gtao.visibility(pc, 0.5, 0.5);
            assert!((visibility - 1.0).abs() < 1e-3, "({x}, {y}): {visibility}");
        }
    }

    #[test]
    fn a_corner_and_a_step_match_the_brute_force() {
        for step in [false, true] {
            let depth = TEST_VIEW.depth_buffer(|d| corner(d, step));
            let gtao = exact(&depth, &TEST_VIEW, 0.3);
            // Points on the floor 0.05 to 0.25 in front of the wall, and one past the
            // radius that sees the whole sky.
            for gap in [0.05, 0.1, 0.25, 0.4] {
                let p = Vec3::new(0.1, -1.0, -2.2 + gap);
                let (x, y) = TEST_VIEW.pixel(p);
                let at = gtao.view_position((x as i32, y as i32));
                let pc = [x as f32 + 0.5, y as f32 + 0.5];
                let ours = gtao.visibility(pc, 0.5, 0.5);
                let truth = brute_force(&gtao, at, Vec3::new(0.0, 1.0, 0.0), 0.3);
                assert!(
                    (ours - truth).abs() < 0.02,
                    "step {step}, gap {gap}: GTAO {ours}, brute force {truth}"
                );
            }
        }
    }

    /// Reads back a texture of 4-byte floats, `channels` per pixel.
    fn read_floats(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        texture: &wgpu::Texture,
        channels: u32,
    ) -> Vec<f32> {
        let size = texture.size();
        let row = size.width * channels * 4;
        let padded =
            row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (padded * size.height) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(size.height),
                },
            },
            size,
        );
        queue.submit([encoder.finish()]);
        readback.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let mapped = readback.get_mapped_range(..).unwrap();
        mapped
            .chunks_exact(padded as usize)
            .flat_map(|r| bytemuck::cast_slice::<u8, f32>(&r[..row as usize]).to_vec())
            .collect()
    }

    /// The median and the largest of `errors`.
    fn median_and_max(mut errors: Vec<f32>) -> (f32, f32) {
        errors.sort_by(f32::total_cmp);
        (errors[errors.len() / 2], errors[errors.len() - 1])
    }

    #[test]
    fn the_shader_matches_the_cpu_copy() {
        let instance = crate::renderer::create_instance();
        let Ok(gpu) = pollster::block_on(crate::renderer::open_gpu(&instance, None)) else {
            eprintln!("no GPU, skipped");
            return;
        };
        let (device, queue) = (&gpu.device, &gpu.queue);
        // An odd size, so the half-resolution edge and the clamps are covered; the
        // step's wall ends at y = 0.2, with sky above it.
        let view = View {
            size: (161, 97),
            fov_y: FRAC_PI_2,
        };
        let depth = view.depth_buffer(|d| corner(d, true).filter(|&t| d.y * t <= 0.2));
        let texture = device.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: view.size.0,
                    height: view.size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                // The pass reads depth as an unfilterable float texture, which R32Float
                // is too; a depth texture can't be written from the CPU.
                format: wgpu::TextureFormat::R32Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            bytemuck::cast_slice(&depth),
        );
        let view_of_depth = texture.create_view(&Default::default());
        let gtao = Gtao::new(
            device,
            queue,
            &view_of_depth,
            view.size,
            view.fov_y,
            (NEAR, FAR),
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        gtao.encode(&mut encoder, None);
        queue.submit([encoder.finish()]);
        let raw = read_floats(device, queue, &gtao.targets.raw, 1);
        let ao = read_floats(device, queue, &gtao.targets.ao, 2);

        let cpu = CpuGtao::shader(&depth, view.size, view.fov_y);
        let (w, h) = ao_size(view.size);
        let mut raw_errors = Vec::new();
        let mut blur_errors = Vec::new();
        let mut occluded = 0;
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) as usize;
                let ours = cpu.raw(x, y);
                raw_errors.push((raw[i] - ours).abs());
                if ours < 0.9 {
                    occluded += 1;
                }
                // The blur of the GPU's own raw AO, so this checks the blur alone.
                let (blurred, distance) = cpu.blur(&raw, (w, h), x, y);
                blur_errors.push((ao[2 * i] - blurred).abs());
                assert!(
                    (ao[2 * i + 1] - distance).abs() <= 1e-4 * distance,
                    "distance at ({x}, {y}): {} against {distance}",
                    ao[2 * i + 1]
                );
            }
        }
        // The scene must have some occlusion to compare.
        assert!(occluded > 100, "only {occluded} occluded pixels");
        let (raw_median, raw_max) = median_and_max(raw_errors.clone());
        raw_errors.sort_by(f32::total_cmp);
        let raw_p99 = raw_errors[raw_errors.len() * 99 / 100];
        let (blur_median, blur_max) = median_and_max(blur_errors);
        eprintln!(
            "raw: median {raw_median}, p99 {raw_p99}, max {raw_max}; blur: median {blur_median}, max {blur_max}"
        );
        assert!(raw_median < 1e-4 && raw_p99 < 1e-2, "raw AO differs");
        assert!(blur_median < 1e-5 && blur_max < 1e-4, "blurred AO differs");
    }

    #[test]
    fn multi_bounce_and_specular_occlusion_match_hand_computed_values() {
        let instance = crate::renderer::create_instance();
        let Ok(gpu) = pollster::block_on(crate::renderer::open_gpu(&instance, None)) else {
            eprintln!("no GPU, skipped");
            return;
        };
        let (device, queue) = (&gpu.device, &gpu.queue);
        // (visibility, albedo or N·V, roughness) and the expected multi-bounce and
        // specular occlusion, worked out by hand from the formulas in shader.wgsl.
        let cases: [([f32; 3], f32, f32); 6] = [
            ([0.5, 0.0, 0.0], 0.5, 0.20710678),
            ([0.5, 1.0, 0.5], 0.8979, 0.500792),
            ([0.5, 0.5, 0.0], 0.6809625, 0.5),
            ([1.0, 0.8, 0.7], 1.0, 1.0),
            ([0.0, 0.6, 0.3], 0.0, 0.0),
            ([0.3, 0.2, 0.0], 0.34588656, 0.0071068),
        ];
        let source = format!(
            "{}\n{}",
            include_str!("shader.wgsl"),
            r#"
@group(0) @binding(8) var<storage, read> cases: array<vec4<f32>>;
@group(0) @binding(9) var<storage, read_write> results: array<vec2<f32>>;
@compute @workgroup_size(1)
fn occlusion_test(@builtin(global_invocation_id) id: vec3<u32>) {
    let c = cases[id.x];
    // The second number is the albedo for the multi-bounce fit and N·V for the
    // specular occlusion.
    results[id.x] = vec2<f32>(multi_bounce(c.x, vec3<f32>(c.y)).g, specular_occlusion(c.y, c.x, c.z));
}
"#
        );
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: None,
            layout: None,
            module: &module,
            entry_point: Some("occlusion_test"),
            compilation_options: Default::default(),
            cache: None,
        });
        let input: Vec<f32> = cases
            .iter()
            .flat_map(|([v, a, r], _, _)| [*v, *a, *r, 0.0])
            .collect();
        let input = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&input),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let size = (cases.len() * 8) as u64;
        let output = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: input.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 9,
                    resource: output.as_entire_binding(),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(cases.len() as u32, 1, 1);
        }
        encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, size);
        queue.submit([encoder.finish()]);
        readback.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let mapped = readback.get_mapped_range(..).unwrap();
        let results: &[[f32; 2]] = bytemuck::cast_slice(&mapped);
        for ((inputs, bounce, specular), [gpu_bounce, gpu_specular]) in cases.iter().zip(results) {
            assert!(
                (gpu_bounce - bounce).abs() < 1e-5,
                "multi_bounce{inputs:?}: {gpu_bounce}, expected {bounce}"
            );
            assert!(
                (gpu_specular - specular).abs() < 1e-5,
                "specular_occlusion{inputs:?}: {gpu_specular}, expected {specular}"
            );
        }
    }
}
