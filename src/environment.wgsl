// The sky: compute shaders that turn the equirectangular photo into a cubemap with
// all its mips, and the sky pass that draws the cube and the sun disc behind the
// scene. environment.rs drives them.
//
// Each entry point uses its own binding numbers in group 0, so no two entry points
// declare different resources at the same binding.

const PI: f32 = 3.14159265358979;

// The direction through texel (x, y) of cube face `face`, in wgpu's (Vulkan's and
// D3D's) cube face order and orientation: +X, -X, +Y, -Y, +Z, -Z. Texture sampling
// with a direction reads the same texel back. environment.rs has a CPU copy for
// tests.
fn cube_direction(face: u32, x: u32, y: u32, size: u32) -> vec3<f32> {
    let u = (f32(x) + 0.5) / f32(size) * 2.0 - 1.0;
    let v = (f32(y) + 0.5) / f32(size) * 2.0 - 1.0;
    var d: vec3<f32>;
    switch face {
        case 0u: { d = vec3<f32>(1.0, -v, -u); }
        case 1u: { d = vec3<f32>(-1.0, -v, u); }
        case 2u: { d = vec3<f32>(u, 1.0, v); }
        case 3u: { d = vec3<f32>(u, -1.0, -v); }
        case 4u: { d = vec3<f32>(u, -v, 1.0); }
        default: { d = vec3<f32>(-u, -v, -1.0); }
    }
    return normalize(d);
}

// --- Equirectangular photo to cube face texels (mip level 0).

struct ConvertParams {
    // Photo units to the stored value: the calibration times STORAGE_SCALE.
    scale: f32,
    // The photo's turn, in radians: world azimuth = photo azimuth + rotation.
    rotation: f32,
    width: u32,
    height: u32,
};

// The photo, red, green and blue per pixel, row by row, top row first.
@group(0) @binding(0) var<storage, read> photo: array<f32>;
@group(0) @binding(1) var cube_out: texture_storage_2d_array<rgba16float, write>;
@group(0) @binding(2) var<uniform> convert: ConvertParams;

fn photo_texel(x: i32, y: i32) -> vec3<f32> {
    let w = i32(convert.width);
    let h = i32(convert.height);
    // Wrap around in azimuth, stop at the poles.
    let i = u32(clamp(y, 0, h - 1) * w + ((x % w) + w) % w) * 3u;
    return vec3<f32>(photo[i], photo[i + 1u], photo[i + 2u]);
}

@compute @workgroup_size(8, 8, 1)
fn equirect_to_cube(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(cube_out).x;
    if id.x >= size || id.y >= size {
        return;
    }
    // Turn the world direction back into the photo's: azimuth minus the rotation.
    let d = cube_direction(id.z, id.x, id.y, size);
    let s = sin(convert.rotation);
    let c = cos(convert.rotation);
    let p = vec3<f32>(d.x * c + d.z * s, d.y, -d.x * s + d.z * c);
    let azimuth = atan2(p.x, -p.z);
    let elevation = asin(clamp(p.y, -1.0, 1.0));
    // Pixel coordinates, with pixel centres at whole numbers, then bilinear filtering.
    let fx = (azimuth / (2.0 * PI) + 0.5) * f32(convert.width) - 0.5;
    let fy = (0.5 - elevation / PI) * f32(convert.height) - 0.5;
    let x0 = i32(floor(fx));
    let y0 = i32(floor(fy));
    let t = vec2<f32>(fx - floor(fx), fy - floor(fy));
    let top = mix(photo_texel(x0, y0), photo_texel(x0 + 1, y0), t.x);
    let bottom = mix(photo_texel(x0, y0 + 1), photo_texel(x0 + 1, y0 + 1), t.x);
    let value = mix(top, bottom, t.y) * convert.scale;
    // Never store more than a half float holds.
    textureStore(cube_out, id.xy, id.z, vec4<f32>(min(value, vec3<f32>(65504.0)), 1.0));
}

// --- One mip level from the level above: the mean of each 2x2 block.

@group(0) @binding(3) var mip_in: texture_2d_array<f32>;
@group(0) @binding(4) var mip_out: texture_storage_2d_array<rgba16float, write>;

@compute @workgroup_size(8, 8, 1)
fn downsample(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(mip_out).x;
    if id.x >= size || id.y >= size {
        return;
    }
    let p = vec2<i32>(id.xy * 2u);
    let face = i32(id.z);
    let sum = textureLoad(mip_in, p, face, 0) + textureLoad(mip_in, p + vec2<i32>(1, 0), face, 0)
        + textureLoad(mip_in, p + vec2<i32>(0, 1), face, 0) + textureLoad(mip_in, p + vec2<i32>(1, 1), face, 0);
    textureStore(mip_out, id.xy, id.z, sum * 0.25);
}

// --- Specular sky light: GGX importance sampling (Karis 2013, "Image-Based
// Lighting"; Filament, "Processing light probes" and "Pre-filtered importance
// sampling").

// The same clamp as shader.wgsl: never use alpha 0.
const MIN_ALPHA: f32 = 0.002;

// Point `i` of `n` of the Hammersley set: evenly spread points in the unit square.
fn hammersley(i: u32, n: u32) -> vec2<f32> {
    return vec2<f32>(f32(i) / f32(n), f32(reverseBits(i)) * 2.3283064365386963e-10);
}

// A GGX half vector around +z for the random point `xi`.
fn ggx_half_vector(xi: vec2<f32>, alpha: f32) -> vec3<f32> {
    let phi = 2.0 * PI * xi.x;
    let cos_t = sqrt((1.0 - xi.y) / (1.0 + (alpha * alpha - 1.0) * xi.y));
    let sin_t = sqrt(max(0.0, 1.0 - cos_t * cos_t));
    return vec3<f32>(sin_t * cos(phi), sin_t * sin(phi), cos_t);
}

// Copies of `d_ggx` and `v_smith` in shader.wgsl.
fn d_ggx(n_dot_h: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let f = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    return a2 / (PI * f * f);
}

fn v_smith(n_dot_v: f32, n_dot_l: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let gv = n_dot_l * sqrt(n_dot_v * n_dot_v * (1.0 - a2) + a2);
    let gl = n_dot_v * sqrt(n_dot_l * n_dot_l * (1.0 - a2) + a2);
    return 0.5 / (gv + gl);
}

struct PrefilterParams {
    // This level's perceptual roughness.
    roughness: f32,
    samples: u32,
    // The face size of the sky cube's level 0.
    source_size: f32,
    pad: f32,
};

@group(0) @binding(8) var prefilter_in: texture_cube<f32>;
@group(0) @binding(9) var prefilter_sampler: sampler;
@group(0) @binding(10) var prefilter_out: texture_storage_2d_array<rgba16float, write>;
@group(0) @binding(11) var<uniform> prefilter: PrefilterParams;

// One level of the prefiltered cube: for each texel's direction n, the sky as a
// surface of this roughness reflects it, assuming n = v = r (the split sum).
@compute @workgroup_size(8, 8, 1)
fn prefilter_cube(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(prefilter_out).x;
    if id.x >= size || id.y >= size {
        return;
    }
    let n = cube_direction(id.z, id.x, id.y, size);
    if prefilter.roughness == 0.0 {
        // A mirror: the sky itself, read from the level with this level's texel size.
        let c = textureSampleLevel(prefilter_in, prefilter_sampler, n, log2(prefilter.source_size / f32(size)));
        textureStore(prefilter_out, id.xy, id.z, vec4<f32>(c.rgb, 1.0));
        return;
    }
    let alpha = max(prefilter.roughness * prefilter.roughness, MIN_ALPHA);
    // A frame around n: tangent, bitangent, n.
    let up = select(vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(1.0, 0.0, 0.0), abs(n.z) > 0.999);
    let t = normalize(cross(up, n));
    let b = cross(n, t);
    // The solid angle of one sky texel at level 0.
    let texel_solid_angle = 4.0 * PI / (6.0 * prefilter.source_size * prefilter.source_size);
    var sum = vec3<f32>(0.0);
    var weight = 0.0;
    for (var i = 0u; i < prefilter.samples; i++) {
        let h_local = ggx_half_vector(hammersley(i, prefilter.samples), alpha);
        let h = t * h_local.x + b * h_local.y + n * h_local.z;
        let l = 2.0 * dot(n, h) * h - n;
        let n_dot_l = dot(n, l);
        if n_dot_l > 0.0 {
            // Filtered importance sampling: read a blurrier level where a sample
            // stands for a larger solid angle, which removes the noise of 256 samples.
            // With n = v, the pdf of l is D / 4.
            let pdf = d_ggx(max(h_local.z, 1e-4), alpha) / 4.0;
            let sample_solid_angle = 1.0 / (f32(prefilter.samples) * pdf);
            let level = max(0.5 * log2(sample_solid_angle / texel_solid_angle) + 1.0, 0.0);
            sum += textureSampleLevel(prefilter_in, prefilter_sampler, l, level).rgb * n_dot_l;
            weight += n_dot_l;
        }
    }
    textureStore(prefilter_out, id.xy, id.z, vec4<f32>(sum / weight, 1.0));
}

@group(0) @binding(12) var dfg_out: texture_storage_2d<rgba16float, write>;

// The DFG lookup table with Filament's multiple-scattering terms ("Specular BRDF
// integration", "Energy loss in specular reflectance"): for N·V along x and
// perceptual roughness along y, with V the GGX lobe's visibility term, red holds
// DFG1 = sum of V * Fc and green DFG2 = sum of V, with Fc = (1 - V·H)^5. The share of
// uniform light the lobe reflects for a given f0 is then mix(DFG1, DFG2, f0).
@compute @workgroup_size(8, 8, 1)
fn dfg_table(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(dfg_out);
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let n_dot_v = (f32(id.x) + 0.5) / f32(size.x);
    let roughness = (f32(id.y) + 0.5) / f32(size.y);
    let alpha = max(roughness * roughness, MIN_ALPHA);
    // The normal is +z, the viewer in the x-z plane.
    let v = vec3<f32>(sqrt(1.0 - n_dot_v * n_dot_v), 0.0, n_dot_v);
    let samples = 1024u;
    var sum = vec2<f32>(0.0);
    for (var i = 0u; i < samples; i++) {
        let h = ggx_half_vector(hammersley(i, samples), alpha);
        let v_dot_h = dot(v, h);
        let l = 2.0 * v_dot_h * h - v;
        if l.z > 0.0 && v_dot_h > 0.0 {
            // BRDF * N·L / pdf without Fresnel, with pdf = D * N·H / (4 V·H).
            let g = v_smith(n_dot_v, l.z, alpha) * 4.0 * l.z * v_dot_h / h.z;
            let fc = pow(1.0 - v_dot_h, 5.0);
            sum += vec2<f32>(g * fc, g);
        }
    }
    textureStore(dfg_out, id.xy, vec4<f32>(sum / f32(samples), 0.0, 1.0));
}

// --- The sky pass: one full-screen triangle at the far plane, behind everything.

// Must match `SkyParams` in environment.rs: five 16-byte slots.
struct Sky {
    // The view direction through the screen centre, length 1.
    forward: vec3<f32>,
    // Stored cube values to pre-exposed HDR values: exposure / STORAGE_SCALE.
    stored_to_hdr: f32,
    // Added to `forward` per unit of x in normalised device coordinates (-1 to 1):
    // the camera's right, scaled by tan(fov_y / 2) * aspect.
    right: vec3<f32>,
    // Cosine of the sun disc's angular radius.
    sun_cos_radius: f32,
    // The same for y: the camera's up, scaled by tan(fov_y / 2).
    up: vec3<f32>,
    pad0: f32,
    // Toward the sun, length 1.
    sun_direction: vec3<f32>,
    pad1: f32,
    // The disc's colour times its radiance, pre-exposed and clamped.
    sun_radiance: vec3<f32>,
    pad2: f32,
};

@group(0) @binding(5) var sky_cube: texture_cube<f32>;
@group(0) @binding(6) var sky_sampler: sampler;
@group(0) @binding(7) var<uniform> sky: Sky;

struct SkyOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

@vertex
fn vs_sky(@builtin(vertex_index) index: u32) -> SkyOutput {
    // Corners (-1, -1), (3, -1) and (-1, 3) cover the screen. z = w = 1 puts every
    // pixel at depth 1.0, the cleared depth, so `LessEqual` draws only where no
    // surface was drawn.
    let ndc = vec2<f32>(f32(index == 1u) * 4.0 - 1.0, f32(index == 2u) * 4.0 - 1.0);
    var out: SkyOutput;
    out.position = vec4<f32>(ndc, 1.0, 1.0);
    out.ndc = ndc;
    return out;
}

@fragment
fn fs_sky(in: SkyOutput) -> @location(0) vec4<f32> {
    let d = normalize(sky.forward + in.ndc.x * sky.right + in.ndc.y * sky.up);
    var color = textureSample(sky_cube, sky_sampler, d).rgb * sky.stored_to_hdr;
    // The sun was cut out of the photo; draw it back as a disc of its real size.
    if dot(d, sky.sun_direction) >= sky.sun_cos_radius {
        color += sky.sun_radiance;
    }
    return vec4<f32>(color, 1.0);
}
