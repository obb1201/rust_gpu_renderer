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
