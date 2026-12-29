// A shader is a small program that runs on the GPU.
// This file has seven of them:
// - two vertex shaders, which run once per corner (vertex) and say where it goes on
//   screen: `vs_main` for the depth prepass and the main pass, and `vs_shadow` for
//   the shadow pass, which draws the scene as the sun sees it (shadow.rs).
// - three fragment shaders, which run once per pixel inside a triangle:
//   `fs_opaque` for solid materials and `fs_masked` for materials with holes, which
//   say its colour, and
//   `fs_shadow_masked`, which cuts the holes in the shadow pass. Two more,
//   `fs_probes_debug` and `fs_probes_debug_masked`, stand in for the opaque and
//   masked ones with `--probes-debug`.
//
// Shading follows glTF 2.0 Appendix B (metallic-roughness), lit by one sun, which
// the shadow map blocks, and the sky (image-based lighting with the split sum:
// environment.rs builds the prefiltered cube, the DFG table and the SH9
// coefficients). The probe volume (probes.rs) replaces the SH9 sky's diffuse
// light with the sky each point can see plus bounced light, and scales the sky
// reflection by the share of the sky the probes see along it. Ambient occlusion from
// the depth buffer (gtao.rs) darkens the sky light below the probe spacing. Light values arrive
// pre-exposed (see brdf.rs), so the result is close to 1 for a sunlit white
// surface. brdf.rs has a CPU copy of the BRDF functions for tests, and probes.rs
// one of `probe_irradiance`: keep them in step.

// What one draw (one instance of a mesh) needs. Must match `DrawData` in renderer.rs:
// two mat4x4, 128 bytes.
struct DrawData {
    // projection * view * model: from the mesh's own space to the screen.
    mvp: mat4x4<f32>,
    // model only: from the mesh's own space to the world. Used to turn the normals.
    model: mat4x4<f32>,
};

// What every pixel of a frame shares. Must match `FrameParams` in renderer.rs: 256
// bytes. Each vec3 is followed by one f32, which fills its 16-byte slot.
struct Frame {
    // Where the camera is, in world space.
    camera_position: vec3<f32>,
    // Multiplies light in nits into HDR values. Lights are already multiplied by
    // it on the CPU; emissive textures are not, so the shader does that.
    exposure: f32,
    // From the surface toward the sun, length 1.
    sun_direction: vec3<f32>,
    // Turns values of the prefiltered sky cube into pre-exposed HDR values.
    stored_to_hdr: f32,
    // The sun's colour times its illuminance in lux, pre-exposed.
    sun_illuminance: vec3<f32>,
    // How far `sun_shadow` moves a point along its normal, in world units.
    shadow_normal_offset: f32,
    // The sky's diffuse light as 9 spherical harmonics coefficients (rgb, w
    // unused), pre-exposed, for `sky_irradiance`.
    sky_sh: array<vec4<f32>, 9>,
    // World space to the shadow map's clip space (shadow.rs).
    sun_view_proj: mat4x4<f32>,
    // Added to the material textures' mip level: -1 with TAA (taa.rs), else 0.
    mip_bias: f32,
};

// One material's constants. Must match `MaterialParams` in renderer.rs: 48 bytes.
struct Material {
    // Linear colour and alpha. Multiplies the base colour texture.
    base_color: vec4<f32>,
    // Light given off, linear, in nits. Multiplies the emissive texture.
    emissive: vec3<f32>,
    // Pixels with alpha below this are not drawn (masked materials only).
    alpha_cutoff: f32,
    // Multiplies the blue channel of the metallic-roughness texture.
    metallic: f32,
    // Multiplies its green channel.
    roughness: f32,
    // Scales X and Y of the normal map. 0 for materials without one.
    normal_scale: f32,
    // Blends from no occlusion (0) to the occlusion texture's full value (1).
    occlusion_strength: f32,
};

// A storage buffer holding one `DrawData` per instance. Unlike a uniform buffer, its
// size is not fixed in the shader (`array<DrawData>` has no length), so one buffer can
// hold as many instances as the scene has. `read` means the shader can't write to it.
@group(0) @binding(0)
var<storage, read> draws: array<DrawData>;
@group(0) @binding(1)
var<uniform> frame: Frame;
// The sky prefiltered for each roughness: level = roughness * SKY_LEVELS_MAX.
@group(0) @binding(2)
var sky_specular: texture_cube<f32>;
// The DFG table: N·V along x, roughness along y; red DFG1, green DFG2.
@group(0) @binding(3)
var dfg_table: texture_2d<f32>;
@group(0) @binding(4)
var sky_sampler: sampler;

// The irradiance probe volume (probes.rs). Must match `ProbeParams` in probes.rs: 48
// bytes.
struct Probes {
    // Probe (0, 0, 0), and the distance between neighbours, in world units.
    origin: vec3<f32>,
    spacing: f32,
    // Probes along x, y and z.
    counts: vec3<u32>,
    // 0: no probes (the SH9 sky), 1: plain trilinear weights, 2: DDGI weights.
    mode: u32,
    // 1 / the size in texels of one layer of each atlas.
    irradiance_texel: vec2<f32>,
    depth_texel: vec2<f32>,
};
@group(0) @binding(5)
var<uniform> probes: Probes;
// Per probe an octahedral tile with a one-texel border, layer z holding the probes
// with grid index z: irradiance / π in nits (rgb) and 1 for an active probe, 0 for
// one inside a wall (a)...
@group(0) @binding(6)
var probe_irradiance_atlas: texture_2d_array<f32>;
// ...and the mean and mean squared distance to the nearest surfaces (rg).
@group(0) @binding(7)
var probe_depth_atlas: texture_2d_array<f32>;

// Group 1 is the material. renderer.rs sets a different group 1 for each material.
// A texture the material lacks is a 1x1 white one, which leaves the factors as
// they are.
@group(1) @binding(0)
var<uniform> material: Material;
@group(1) @binding(1)
var base_color_texture: texture_2d<f32>;
// Green is roughness, blue is metalness.
@group(1) @binding(2)
var metallic_roughness_texture: texture_2d<f32>;
@group(1) @binding(3)
var normal_texture: texture_2d<f32>;
// Red is how much ambient light reaches the point.
@group(1) @binding(4)
var occlusion_texture: texture_2d<f32>;
@group(1) @binding(5)
var emissive_texture: texture_2d<f32>;
@group(1) @binding(6)
var material_sampler: sampler;

// Group 2 is the sun's shadow map, read by the main pass only (shadow.rs).
@group(2) @binding(0)
var shadow_map: texture_depth_2d;
@group(2) @binding(1)
var shadow_sampler: sampler_comparison;

// Group 3 is ambient occlusion from the depth buffer (gtao.rs), main pass only. Must
// match `AoParams` in gtao.rs: 16 bytes.
struct Ao {
    // 1: scale the sky light by `ao_texture`; 0 (`--ao off`): draw without it.
    enabled: u32,
    // The camera's near and far planes, to turn a pixel's depth into a distance.
    near: f32,
    far: f32,
    pad: f32,
};
// Half resolution: the AO in red, each texel's distance from the camera plane in green.
@group(3) @binding(0)
var ao_texture: texture_2d<f32>;
@group(3) @binding(1)
var<uniform> ao: Ao;

// One vertex, read from the vertex buffer.
// The `@location` numbers match `Vertex::ATTRIBUTES` in vertex.rs.
struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) tangent: vec4<f32>,
};

// Data passed from the vertex shader to the fragment shader. The GPU blends every
// field smoothly between the corners.
struct VertexOutput {
    // `@invariant`: the prepass and the shading draw run this shader in different
    // pipelines, and the shading draw keeps only pixels whose depth equals the
    // prepass depth. Without it, the compiler may compute the position a little
    // differently in each pipeline, and some pixels would fail that test.
    @builtin(position) @invariant position: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) uv: vec2<f32>,
    // xyz: the tangent in world space. w: the bitangent's sign, 1 or -1.
    @location(2) tangent: vec4<f32>,
    @location(3) world_position: vec3<f32>,
};

const PI: f32 = 3.14159265358979;
// glTF's Appendix B says never to use alpha 0, where D becomes an infinite spike.
const MIN_ALPHA: f32 = 0.002;
// The prefiltered sky cube's last level, `PREFILTERED_LEVELS - 1` in environment.rs.
const SKY_LEVELS_MAX: f32 = 5.0;

// `instance_index` is the instance being drawn. renderer.rs draws instance `i` with
// the range `i..i + 1`, so it is also the position of this instance's data in `draws`.
@vertex
fn vs_main(in: VertexInput, @builtin(instance_index) instance: u32) -> VertexOutput {
    let draw = draws[instance];
    var out: VertexOutput;
    out.position = draw.mvp * vec4<f32>(in.position, 1.0);
    // Directions use w = 0, so the model's translation does not move them. This is
    // only right when the model is scaled the same amount on every axis; uneven
    // scaling would need the inverse transpose for the normal.
    out.normal = (draw.model * vec4<f32>(in.normal, 0.0)).xyz;
    out.tangent = vec4<f32>((draw.model * vec4<f32>(in.tangent.xyz, 0.0)).xyz, in.tangent.w);
    out.uv = in.uv;
    out.world_position = (draw.model * vec4<f32>(in.position, 1.0)).xyz;
    return out;
}

// The shadow pass: the item seen from the sun. The UV is for masked items.
struct ShadowVertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_shadow(in: VertexInput, @builtin(instance_index) instance: u32) -> ShadowVertexOutput {
    let draw = draws[instance];
    var out: ShadowVertexOutput;
    out.position = frame.sun_view_proj * (draw.model * vec4<f32>(in.position, 1.0));
    out.uv = in.uv;
    return out;
}

// The shadow pass for masked items: where the leaf card has no leaf, write no depth,
// so the sun passes through.
@fragment
fn fs_shadow_masked(in: ShadowVertexOutput) {
    let alpha = textureSample(base_color_texture, material_sampler, in.uv).a * material.base_color.a;
    if alpha < material.alpha_cutoff {
        discard;
    }
}

// How much of the sun reaches a surface point, from 0 (shadow) to 1 (lit).
// `normal` is the surface's normal without the normal map. The point first moves
// along it by `shadow_normal_offset`, which keeps a surface from shadowing itself
// where the sun grazes it (see shadow.rs).
fn sun_shadow(world_position: vec3<f32>, normal: vec3<f32>) -> f32 {
    let p = frame.sun_view_proj * vec4<f32>(world_position + normal * frame.shadow_normal_offset, 1.0);
    // Clip space x and y run from -1 to 1 with y up; texture coordinates from 0 to 1
    // with y down.
    let uv = p.xy * vec2<f32>(0.5, -0.5) + 0.5;
    let texel = 1.0 / f32(textureDimensions(shadow_map).x);
    // 3x3 percentage-closer filtering: each comparison sample already blends the
    // results of its 4 nearest texels, so 9 samples one texel apart soften the
    // stairs of a shadow edge over about 4 texels. A single sample showed stairs on
    // the floor's shadow edges at 2560x1440; 4 samples half a texel apart cost
    // 0.02 ms less but still showed some.
    var lit = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let offset = vec2<f32>(f32(x), f32(y)) * texel;
            lit += textureSampleCompareLevel(shadow_map, shadow_sampler, uv + offset, p.z);
        }
    }
    return lit / 9.0;
}

// The shading normal: the interpolated normal, bent by the normal map.
fn shading_normal(in: VertexOutput) -> vec3<f32> {
    // The texture maps -1..1 to 0..1. Sponza's normal maps have texels with Z at or
    // below 0, which the glTF spec forbids, so keep Z above 0 before normalising.
    // Sampled before any branch: `textureSample` must run in uniform control flow.
    var m = textureSampleBias(normal_texture, material_sampler, in.uv, frame.mip_bias).xyz * 2.0 - 1.0;
    m = normalize(vec3<f32>(m.xy * material.normal_scale, max(m.z, 0.01)));

    let n = normalize(in.normal);
    // Make the tangent perpendicular to the normal again (Gram-Schmidt). One Sponza
    // corner has a zero-length tangent, and a tangent can also end up parallel to
    // the normal: then there is no frame, so keep the plain normal (no NaN).
    let t_raw = in.tangent.xyz - n * dot(n, in.tangent.xyz);
    let t_length = length(t_raw);
    let t = t_raw / max(t_length, 1e-6);
    let b = cross(n, t) * in.tangent.w;
    let bent = normalize(t * m.x + b * m.y + n * m.z);
    return select(bent, n, t_length < 1e-6);
}

// GGX normal distribution D (glTF 2.0 Appendix B.3.2).
fn d_ggx(n_dot_h: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let f = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    return a2 / (PI * f * f);
}

// Height-correlated Smith visibility V (B.3.2). It holds the 1 / (4 N.L N.V) of the
// microfacet BRDF, so the specular BRDF is just V * D.
fn v_smith(n_dot_v: f32, n_dot_l: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let gv = n_dot_l * sqrt(n_dot_v * n_dot_v * (1.0 - a2) + a2);
    let gl = n_dot_v * sqrt(n_dot_l * n_dot_l * (1.0 - a2) + a2);
    return 0.5 / (gv + gl);
}

// (1 - x)^5, the Schlick Fresnel weight (B.3.4).
fn schlick_weight(x: f32) -> f32 {
    let m = 1.0 - x;
    let m2 = m * m;
    return m2 * m2 * m;
}

// The sky's irradiance at normal `n`, divided by π: what a white Lambert surface
// reflects. An unrolled polynomial of the 9 spherical harmonics, with the basis
// constants folded into the coefficients (`irradiance_coefficients` in
// environment.rs, which has a CPU copy of this for tests). SH9 can ring slightly
// below 0 opposite a bright sky, so it is clamped.
fn sky_irradiance(n: vec3<f32>) -> vec3<f32> {
    let c = frame.sky_sh;
    let e = c[0].rgb + c[1].rgb * n.y + c[2].rgb * n.z + c[3].rgb * n.x
        + c[4].rgb * (n.x * n.y) + c[5].rgb * (n.y * n.z) + c[6].rgb * (3.0 * n.z * n.z - 1.0)
        + c[7].rgb * (n.x * n.z) + c[8].rgb * (n.x * n.x - n.y * n.y);
    return max(e, vec3<f32>(0.0));
}

// The interior sizes of the probe atlas tiles: `IRRADIANCE_TEXELS` and
// `DEPTH_TEXELS` in probes.rs.
const PROBE_IRRADIANCE_TEXELS: f32 = 8.0;
const PROBE_DEPTH_TEXELS: f32 = 16.0;

// Direction `d` (length 1) on the octahedral map, 0 to 1: a copy of `oct_encode` in
// probes.rs, which built the atlases.
fn probe_oct(d: vec3<f32>) -> vec2<f32> {
    let r = d.xy / (abs(d.x) + abs(d.y) + abs(d.z));
    // 1 for 0 and above (WGSL's `sign(0)` is 0).
    let s = select(vec2<f32>(-1.0), vec2<f32>(1.0), r >= vec2<f32>(0.0));
    let folded = (1.0 - abs(r.yx)) * s;
    return select(r, folded, d.z < 0.0) * 0.5 + 0.5;
}

// Where direction `d` of the probe in atlas column and row `tile` sits, in texture
// coordinates of one atlas layer, for tiles of `interior` texels plus a border.
fn probe_atlas_uv(tile: vec2<i32>, d: vec3<f32>, interior: f32, texel: vec2<f32>) -> vec2<f32> {
    return (vec2<f32>(tile) * (interior + 2.0) + 1.0 + probe_oct(d) * interior) * texel;
}

// The probes' irradiance / π in nits at one surface point, in two directions.
struct ProbeLight {
    // Along the surface normal: the diffuse light.
    normal: vec3<f32>,
    // Along the second direction `d`: the reflection, in `shade`.
    along: vec3<f32>,
}

// Irradiance / π in nits at surface point `p` with normal `n`, seen along `v`
// (toward the camera), from the 8 probes around it, along `n` and along `d`. The
// plain mode blends them by trilinear weights. The DDGI mode (Majercik et al. 2019)
// first moves the point off the surface, then also weights each probe by how much
// it faces the point and by a Chebyshev test of its depth moments, so probes behind
// a wall count (almost) nothing, and skips probes inside walls. As the CPU
// prototype the phase 3 plan scored, the weight is crushed after the trilinear
// factor. Both directions share the weights, which depend on the point and `n`
// only: a second full lookup along `d` scored the same against the reference for
// four times the cost (phase 4 plan, 4.0).
fn probe_irradiance(p: vec3<f32>, n: vec3<f32>, v: vec3<f32>, d: vec3<f32>) -> ProbeLight {
    let ddgi = probes.mode == 2u;
    let bias = select(vec3<f32>(0.0), (n * 0.2 + v * 0.8) * (0.3 * probes.spacing), ddgi);
    let q = p + bias;
    let g = (q - probes.origin) / probes.spacing;
    let base = vec3<i32>(floor(g));
    let t = g - floor(g);
    var sum = vec3<f32>(0.0);
    var sum_along = vec3<f32>(0.0);
    var weight_sum = 0.0;
    for (var i = 0u; i < 8u; i++) {
        let corner = vec3<u32>(i, i >> 1u, i >> 2u) & vec3<u32>(1u);
        let c = base + vec3<i32>(corner);
        if any(c < vec3<i32>(0)) || any(c >= vec3<i32>(probes.counts)) {
            continue;
        }
        let tri = select(1.0 - t, t, corner == vec3<u32>(1u));
        var w = tri.x * tri.y * tri.z;
        let irradiance = textureSampleLevel(probe_irradiance_atlas, sky_sampler,
            probe_atlas_uv(c.xy, n, PROBE_IRRADIANCE_TEXELS, probes.irradiance_texel), c.z, 0.0);
        let irradiance_along = textureSampleLevel(probe_irradiance_atlas, sky_sampler,
            probe_atlas_uv(c.xy, d, PROBE_IRRADIANCE_TEXELS, probes.irradiance_texel), c.z, 0.0).rgb;
        if ddgi {
            let probe_position = probes.origin + vec3<f32>(c) * probes.spacing;
            let facing = (dot(normalize(probe_position - p), n) + 1.0) * 0.5;
            var visibility = facing * facing + 0.2;
            let to_point = q - probe_position;
            let r = length(to_point);
            let moments = textureSampleLevel(probe_depth_atlas, sky_sampler,
                probe_atlas_uv(c.xy, to_point / max(r, 1e-6), PROBE_DEPTH_TEXELS, probes.depth_texel),
                c.z, 0.0).rg;
            if r > moments.x {
                let variance = abs(moments.y - moments.x * moments.x);
                let excess = r - moments.x;
                let chebyshev = variance / (variance + excess * excess);
                visibility *= max(chebyshev * chebyshev * chebyshev, 0.05);
            }
            w *= max(visibility, 1e-6);
            if w < 0.2 {
                w *= w * w / 0.04;
            }
            w *= irradiance.a;
        }
        sum += irradiance.rgb * w;
        sum_along += irradiance_along * w;
        weight_sum += w;
    }
    return ProbeLight(
        select(vec3<f32>(0.0), sum / weight_sum, weight_sum > 0.0),
        select(vec3<f32>(0.0), sum_along / weight_sum, weight_sum > 0.0),
    );
}

// How much of a reflection along `r` stays above the real surface: 1 down to the
// surface's plane, then fading to 0 where a normal map has bent `r` to 1 / 1.3
// below it (Russell 2014, "Horizon Occlusion for Normal Mapped Reflections").
fn horizon_fade(r: vec3<f32>, geometric_normal: vec3<f32>) -> f32 {
    let h = clamp(1.0 + 1.3 * dot(r, geometric_normal), 0.0, 1.0);
    return h * h;
}

// The ambient occlusion at a pixel (`@builtin(position)`): the half-resolution AO
// texture read at the 2x2 texels around it, each weighted by its bilinear weight and
// by how close its distance is to the pixel's own (as the blur in gtao.wgsl), so a
// pixel on a column's edge does not take the AO of the wall behind it. Where no texel
// is within 5% of the pixel's distance (a masked leaf, which the prepass does not
// draw), it takes the nearest one in distance.
fn ambient_occlusion(position: vec4<f32>) -> f32 {
    let size = vec2<i32>(textureDimensions(ao_texture));
    let distance = ao.near * ao.far / (ao.far - position.z * (ao.far - ao.near));
    let t = position.xy * 0.5 - 0.5;
    let corner = vec2<i32>(floor(t));
    let f = t - floor(t);
    let last = size - 1;
    let t00 = textureLoad(ao_texture, clamp(corner, vec2<i32>(0), last), 0).rg;
    let t10 = textureLoad(ao_texture, clamp(corner + vec2<i32>(1, 0), vec2<i32>(0), last), 0).rg;
    let t01 = textureLoad(ao_texture, clamp(corner + vec2<i32>(0, 1), vec2<i32>(0), last), 0).rg;
    let t11 = textureLoad(ao_texture, clamp(corner + vec2<i32>(1, 1), vec2<i32>(0), last), 0).rg;
    let values = vec4<f32>(t00.r, t10.r, t01.r, t11.r);
    let gaps = abs(vec4<f32>(t00.g, t10.g, t01.g, t11.g) - distance);
    let bilinear = vec4<f32>((1.0 - f.x) * (1.0 - f.y), f.x * (1.0 - f.y), (1.0 - f.x) * f.y, f.x * f.y);
    let w = bilinear * max(vec4<f32>(0.0), 1.0 - gaps / (0.05 * distance));
    let weight_sum = w.x + w.y + w.z + w.w;
    let a = select(vec2<f32>(t10.r, gaps.y), vec2<f32>(t00.r, gaps.x), gaps.x <= gaps.y);
    let b = select(vec2<f32>(t11.r, gaps.w), vec2<f32>(t01.r, gaps.z), gaps.z <= gaps.w);
    let nearest = select(b.x, a.x, a.y <= b.y);
    return select(nearest, dot(values, w) / weight_sum, weight_sum > 1e-4);
}

// Light that the occluding surfaces bounce back makes occlusion weaker on bright
// surfaces: Jimenez et al. 2016's fit of multi-bounce AO over `albedo`.
fn multi_bounce(visibility: f32, albedo: vec3<f32>) -> vec3<f32> {
    let a = 2.0404 * albedo - 0.3324;
    let b = -4.7951 * albedo + 0.6417;
    let c = 2.7552 * albedo + 0.6903;
    return max(vec3<f32>(visibility), ((visibility * a + b) * visibility + c) * visibility);
}

// How much of a reflection the occlusion takes away (Lagarde and de Rousiers 2014,
// "Moving Frostbite to PBR"): little for rough surfaces and when seen head-on,
// as much as the AO itself for a mirror seen at a grazing angle.
fn specular_occlusion(n_dot_v: f32, visibility: f32, roughness: f32) -> f32 {
    return clamp(pow(n_dot_v + visibility, exp2(-16.0 * roughness - 1.0)) - 1.0 + visibility, 0.0, 1.0);
}

// The colour of a surface point, lit by the sun and the sky. `front_facing` is false
// on the back of a double-sided material, whose normal is then reversed.
fn shade(in: VertexOutput, base: vec3<f32>, front_facing: bool) -> vec4<f32> {
    var n = shading_normal(in);
    if !front_facing {
        n = -n;
    }
    let mr = textureSampleBias(metallic_roughness_texture, material_sampler, in.uv, frame.mip_bias);
    let metallic = clamp(material.metallic * mr.b, 0.0, 1.0);
    let roughness = clamp(material.roughness * mr.g, 0.0, 1.0);
    let alpha = max(roughness * roughness, MIN_ALPHA);

    let v = normalize(frame.camera_position - in.world_position);
    let l = frame.sun_direction;
    let h = normalize(v + l);
    // A bent normal can face away from the camera. Keep N.V above 0, so V stays finite.
    let n_dot_v = max(dot(n, v), 1e-4);
    let n_dot_l = max(dot(n, l), 0.0);
    let n_dot_h = max(dot(n, h), 0.0);
    let v_dot_h = max(dot(v, h), 0.0);

    // The share of uniform light the specular lobe reflects, from the DFG table:
    // mix(DFG1, DFG2, f0). glTF's f0 is 0.04 for a dielectric and the base colour
    // for a metal. A single-scattering GGX lobe loses the light that bounces between
    // microfacets, up to 60% for rough metals; scaling the lobe by `energy` puts it
    // back (Filament, "Energy loss in specular reflectance"; operator decision 6).
    let dfg = textureSampleLevel(dfg_table, sky_sampler, vec2<f32>(n_dot_v, roughness), 0.0).rg;
    let f0 = mix(vec3<f32>(0.04), base, metallic);
    let energy = 1.0 + f0 * (1.0 / dfg.y - 1.0);
    let spec_dielectric = mix(dfg.x, dfg.y, 0.04);
    let spec = mix(vec3<f32>(dfg.x), vec3<f32>(dfg.y), f0);

    // The sun. glTF B.3.5: a dielectric mixes Lambert and the specular lobe by
    // Fresnel with f0 = 0.04, a metal tints the lobe with its base colour, and
    // `metallic` mixes the two.
    let fw = schlick_weight(v_dot_h);
    let f_dielectric = 0.04 + 0.96 * fw;
    let f_metal = base + (1.0 - base) * fw;
    let lobe = v_smith(n_dot_v, n_dot_l, alpha) * d_ggx(n_dot_h, alpha);
    let sun_diffuse = (1.0 - metallic) * (1.0 - f_dielectric) * base / PI;
    let sun_specular = mix(vec3<f32>(f_dielectric), f_metal, metallic) * lobe * energy;
    var geometric_normal = normalize(in.normal);
    if !front_facing {
        geometric_normal = -geometric_normal;
    }
    // The sun, blocked where the shadow map holds something nearer to it. Where the
    // sun is behind the surface N.L is 0 anyway, so the 9 shadow map reads are
    // skipped there (0.05 ms at the golden pose).
    var shadow = 0.0;
    if n_dot_l > 0.0 {
        shadow = sun_shadow(in.world_position, geometric_normal);
    }
    let sun = (sun_diffuse + sun_specular) * frame.sun_illuminance * (n_dot_l * shadow);

    // The sky, with the split sum (Karis 2013): the specular lobe reflects `spec` of
    // the prefiltered sky in the mirror direction, and the diffuse layer gets what
    // the lobe leaves, `1 - spec`, of the sky light. Occlusion darkens only the sky
    // term. With probes, the diffuse layer gets the probes' light instead of the
    // unoccluded SH9 sky: the sky each point can see plus the light bounced to it.
    // The reflection is scaled by how much of the open sky's light the probes see
    // along the reflection (Lagarde and de Rousiers 2014, 4.9.4, taken along `r`
    // instead of `n`), so it darkens where it would show a wall or a roof. The clamp
    // keeps a few bright bounce probes from making reflections glow. The horizon
    // fade takes away reflections a normal map bends below the real surface.
    let r = reflect(-v, n);
    let level = roughness * SKY_LEVELS_MAX;
    let prefiltered = textureSampleLevel(sky_specular, sky_sampler, r, level).rgb * frame.stored_to_hdr;
    let open_sky = sky_irradiance(n);
    var diffuse_light = open_sky;
    var reflection_scale = vec3<f32>(1.0);
    if probes.mode != 0u {
        let light = probe_irradiance(in.world_position, n, v, r);
        diffuse_light = light.normal * frame.exposure;
        let open_sky_r = sky_irradiance(r);
        let ratio = clamp(light.along * frame.exposure / max(open_sky_r, vec3<f32>(1e-8)), vec3<f32>(0.0), vec3<f32>(4.0));
        reflection_scale = select(vec3<f32>(0.0), ratio, open_sky_r > vec3<f32>(1e-8))
            * horizon_fade(r, geometric_normal);
    }
    // Ambient occlusion darkens the sky light in creases and corners smaller than the
    // probe spacing. The branch is on a uniform and only scales the two values the
    // probe branch already chose, so `--ao off` compiles to the same code as before
    // and draws exactly the frame without it (scaling the two sky terms below
    // instead changed a few pixels).
    if ao.enabled != 0u {
        let visibility = ambient_occlusion(in.position);
        diffuse_light *= multi_bounce(visibility, base);
        reflection_scale *= specular_occlusion(n_dot_v, visibility, roughness);
    }
    let sky_diffuse = (1.0 - metallic) * (1.0 - spec_dielectric) * base * diffuse_light;
    let sky_specular_light = spec * energy * prefiltered * reflection_scale;
    let occlusion_texel = textureSampleBias(occlusion_texture, material_sampler, in.uv, frame.mip_bias).r;
    let occlusion = 1.0 + material.occlusion_strength * (occlusion_texel - 1.0);
    let ambient = (sky_diffuse + sky_specular_light) * occlusion;

    // Emission is in nits, so it needs the exposure the lights got on the CPU.
    let emissive_texel = textureSampleBias(emissive_texture, material_sampler, in.uv, frame.mip_bias).rgb;
    let emissive = material.emissive * emissive_texel * frame.exposure;

    return vec4<f32>(sun + ambient + emissive, 1.0);
}

// The surface colour and alpha before lighting: the texture times the material
// colour. The texture is sRGB, so the GPU hands us linear values.
fn base_color(in: VertexOutput) -> vec4<f32> {
    return textureSampleBias(base_color_texture, material_sampler, in.uv, frame.mip_bias) * material.base_color;
}

// For solid materials. It has no `discard`, so the GPU can test depth before running
// it and skip pixels that are hidden (see `create_pipelines` in renderer.rs).
@fragment
fn fs_opaque(in: VertexOutput) -> @location(0) vec4<f32> {
    return shade(in, base_color(in).rgb, true);
}

// For masked materials (leaves): pixels with too little alpha are thrown away, so
// the square card the leaves are painted on gets holes. These are drawn from both
// sides, so `front_facing` says which side we see.
@fragment
fn fs_masked(in: VertexOutput, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    let color = base_color(in);
    if color.a < material.alpha_cutoff {
        // Draw nothing here: no colour and no depth.
        discard;
    }
    return shade(in, color.rgb, front_facing);
}

// `--probes-debug`: a surface's diffuse sky and bounce light only, the term the
// probes will light: (1 - metallic) (1 - specular albedo) base times irradiance / π,
// from the probes, or from the SH9 sky with `--probes off`. Without occlusion
// textures, as the path-traced reference components it is scored against.
fn probes_debug(in: VertexOutput, base: vec3<f32>, front_facing: bool) -> vec4<f32> {
    var n = shading_normal(in);
    if !front_facing {
        n = -n;
    }
    let mr = textureSampleBias(metallic_roughness_texture, material_sampler, in.uv, frame.mip_bias);
    let metallic = clamp(material.metallic * mr.b, 0.0, 1.0);
    let roughness = clamp(material.roughness * mr.g, 0.0, 1.0);
    let v = normalize(frame.camera_position - in.world_position);
    let n_dot_v = max(dot(n, v), 1e-4);
    let dfg = textureSampleLevel(dfg_table, sky_sampler, vec2<f32>(n_dot_v, roughness), 0.0).rg;
    let spec_dielectric = mix(dfg.x, dfg.y, 0.04);
    var irradiance = sky_irradiance(n);
    if probes.mode != 0u {
        irradiance = probe_irradiance(in.world_position, n, v, n).normal * frame.exposure;
    }
    return vec4<f32>((1.0 - metallic) * (1.0 - spec_dielectric) * base * irradiance, 1.0);
}

@fragment
fn fs_probes_debug(in: VertexOutput) -> @location(0) vec4<f32> {
    return probes_debug(in, base_color(in).rgb, true);
}

@fragment
fn fs_probes_debug_masked(in: VertexOutput, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    let color = base_color(in);
    if color.a < material.alpha_cutoff {
        discard;
    }
    return probes_debug(in, color.rgb, front_facing);
}
