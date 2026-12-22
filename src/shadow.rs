//! The sun's shadow map.
//!
//! Before the main pass, the shadow pass draws every solid and masked item into a
//! depth texture as seen from the sun, through an orthographic projection fitted
//! around the whole scene. The main pass then looks up each pixel's point in that
//! texture: where something nearer to the sun was drawn, the sun is blocked. Only
//! the sun term is shadowed; the sky light is not (phase 4 adds ambient occlusion).
//!
//! The sun and the scene stand still, so the fit is computed once. The map is still
//! drawn every frame, as phase 3's cascades, which follow the camera, will need.

use crate::math::{Mat4, Vec3};
use crate::vertex::Vertex;

/// The shadow map is `MAP_SIZE` x `MAP_SIZE` texels. Over Sponza (29 units long) one
/// texel is 0.0079 units. 2048 halved the shadow pass (0.056 against 0.130 ms) but
/// visibly blurred thin shadows such as the lamp wires.
pub const MAP_SIZE: u32 = 4096;

pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// The slope-scaled depth bias of the shadow pass. A surface's depth in the map is
/// stored once per texel, so between texel centres a sloped surface lies partly
/// behind its own stored depth and shadows itself in stripes ("shadow acne"). The
/// bias pushes the stored depth back by this many times the surface's depth slope.
/// Measured on Sponza's sunlit atrium floor (the sun 48 degrees up): with no bias
/// half its pixels were in shadow, with 1 a sixth of the light was lost, from 2 on
/// none. Larger values only move shadows away from their casters.
const DEPTH_BIAS_SLOPE: f32 = 2.0;

/// How far the main pass moves each point along its normal before it looks it up
/// in the map, in texels. It removes the acne that slope bias leaves on surfaces the
/// sun grazes (the column capitals at the golden pose).
pub const NORMAL_OFFSET_TEXELS: f32 = 1.0;

/// The sun's view and orthographic projection: world space to the shadow map's clip
/// space, x and y from -1 to 1 across the map and depth from 0 (nearest the sun) to 1.
/// The projection is fitted to the box `min..max`, so every point inside the box
/// lands inside the map.
pub struct SunFit {
    pub view_proj: Mat4,
    /// The world-space width of one shadow map texel (the larger of its two sides).
    pub texel_size: f32,
}

/// Fits the sun's orthographic projection around the box `min..max`.
/// `toward_sun` is the direction from the scene to the sun, length 1.
pub fn fit_sun(toward_sun: Vec3, min: Vec3, max: Vec3) -> SunFit {
    let center = (min + max) * 0.5;
    let radius = (max - min).length() * 0.5;
    // Any up direction works that is not parallel to the sun's direction.
    let up = if toward_sun.y.abs() > 0.99 {
        Vec3::new(0.0, 0.0, 1.0)
    } else {
        Vec3::new(0.0, 1.0, 0.0)
    };
    let view = Mat4::look_at(center + toward_sun * radius, center, up);

    // The box's corners in the sun's view space give the tightest orthographic
    // volume that holds the whole box.
    let mut lo = Vec3::new(f32::MAX, f32::MAX, f32::MAX);
    let mut hi = Vec3::new(f32::MIN, f32::MIN, f32::MIN);
    for corner in box_corners(min, max) {
        let p = view.transform_point(corner);
        lo = lo.min(p);
        hi = hi.max(p);
    }
    // The view looks along -z, so the nearest corner has the largest z.
    let proj = orthographic(lo.x, hi.x, lo.y, hi.y, -hi.z, -lo.z);
    SunFit {
        view_proj: proj * view,
        texel_size: (hi.x - lo.x).max(hi.y - lo.y) / MAP_SIZE as f32,
    }
}

/// The 8 corners of the box `min..max`.
fn box_corners(min: Vec3, max: Vec3) -> [Vec3; 8] {
    std::array::from_fn(|i| {
        Vec3::new(
            if i & 1 == 0 { min.x } else { max.x },
            if i & 2 == 0 { min.y } else { max.y },
            if i & 4 == 0 { min.z } else { max.z },
        )
    })
}

/// An orthographic projection: view-space x from `left` to `right` and y from
/// `bottom` to `top` map to -1..1, and the distances `near` to `far` in front of the
/// camera (view-space z from `-near` to `-far`) map to depth 0..1.
fn orthographic(left: f32, right: f32, bottom: f32, top: f32, near: f32, far: f32) -> Mat4 {
    Mat4 {
        cols: [
            [2.0 / (right - left), 0.0, 0.0, 0.0],
            [0.0, 2.0 / (top - bottom), 0.0, 0.0],
            [0.0, 0.0, 1.0 / (near - far), 0.0],
            [
                -(right + left) / (right - left),
                -(top + bottom) / (top - bottom),
                near / (near - far),
                1.0,
            ],
        ],
    }
}

/// The shadow map and what the main pass needs to read it.
pub struct ShadowMap {
    /// The depth texture the shadow pass draws into.
    pub depth_view: wgpu::TextureView,
    /// Group 2 of the main pass: the map (binding 0) and its comparison sampler
    /// (binding 1).
    pub layout: wgpu::BindGroupLayout,
    pub bind_group: wgpu::BindGroup,
}

impl ShadowMap {
    pub fn new(device: &wgpu::Device) -> ShadowMap {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadow map"),
            size: wgpu::Extent3d {
                width: MAP_SIZE,
                height: MAP_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let depth_view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        // A comparison sampler compares the depth it reads with the depth the shader
        // passes and returns 1 (lit) or 0 (shadow). With linear filtering it compares
        // the 4 nearest texels and blends the 4 results, which softens the stairs
        // along a shadow edge. Past the edge of the map it repeats the edge texel.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            // Lit when the point is no further from the sun than what the map holds.
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });

        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("shadow layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
            ],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shadow bind group"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&depth_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        ShadowMap {
            depth_view,
            layout,
            bind_group,
        }
    }
}

/// Creates a shadow pass pipeline from shader.wgsl's `vs_shadow`. Solid items
/// (`masked` false) need no fragment shader: the pass only writes depth. Masked
/// items run `fs_shadow_masked`, which discards where the base colour's alpha is
/// below the cutoff, so leaves cast leaf-shaped shadows; they are drawn from both
/// sides, as in the main pass. Solid items cull their back faces, as in the main
/// pass: at the golden pose that drew the same picture as no culling (mean FLIP
/// 0.0002). Culling front faces instead, a common acne fix, let light through
/// Sponza's single-sided walls.
pub fn create_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    masked: bool,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(if masked { "shadow masked" } else { "shadow" }),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_shadow"),
            compilation_options: Default::default(),
            buffers: &[Some(Vertex::layout())],
        },
        fragment: masked.then_some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_shadow_masked"),
            compilation_options: Default::default(),
            targets: &[],
        }),
        primitive: wgpu::PrimitiveState {
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: if masked { None } else { Some(wgpu::Face::Back) },
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState {
                constant: 0,
                slope_scale: DEPTH_BIAS_SLOPE,
                clamp: 0.0,
            },
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `m * (p, 1)`, with w kept.
    fn clip(m: &Mat4, p: Vec3) -> [f32; 4] {
        let c = &m.cols;
        std::array::from_fn(|row| c[0][row] * p.x + c[1][row] * p.y + c[2][row] * p.z + c[3][row])
    }

    #[test]
    fn the_fit_puts_every_corner_of_the_box_inside_the_clip_volume() {
        let (min, max) = (Vec3::new(-1.5, -0.4, -0.9), Vec3::new(1.5, 0.8, 0.9));
        // Sponza's default sun, a sun straight overhead (the other up direction), a
        // low sun and one below the horizon.
        let suns = [
            crate::brdf::direction(280.0, 47.9),
            Vec3::new(0.0, 1.0, 0.0),
            crate::brdf::direction(10.0, 3.0),
            crate::brdf::direction(135.0, -30.0),
        ];
        for sun in suns {
            let fit = fit_sun(sun, min, max);
            let corners = box_corners(min, max);
            for corner in corners {
                let [x, y, z, w] = clip(&fit.view_proj, corner);
                let eps = 1e-5;
                assert!((w - 1.0).abs() < eps, "orthographic, so w is 1: {w}");
                assert!(
                    x.abs() <= 1.0 + eps && y.abs() <= 1.0 + eps,
                    "{sun:?}: {x} {y}"
                );
                assert!((-eps..=1.0 + eps).contains(&z), "{sun:?}: depth {z}");
            }
            // Tight: some corner touches each side of the volume.
            let xs = corners.map(|c| clip(&fit.view_proj, c)[0]);
            let zs = corners.map(|c| clip(&fit.view_proj, c)[2]);
            let max_x = xs.iter().fold(f32::MIN, |a, &b| a.max(b));
            let min_z = zs.iter().fold(f32::MAX, |a, &b| a.min(b));
            assert!((max_x - 1.0).abs() < 1e-5 && min_z.abs() < 1e-5);
        }
    }

    #[test]
    fn nearer_to_the_sun_is_smaller_depth() {
        let sun = crate::brdf::direction(280.0, 47.9);
        let fit = fit_sun(sun, Vec3::new(-1.0, -1.0, -1.0), Vec3::new(1.0, 1.0, 1.0));
        let near = clip(&fit.view_proj, sun * 0.5)[2];
        let far = clip(&fit.view_proj, sun * -0.5)[2];
        assert!(near < far, "{near} {far}");
    }
}
