// Ground-truth ambient occlusion (GTAO) from the depth buffer, at half resolution
// (gtao.rs). Jimenez, Wu, Pesce and Jarabo 2016, "Practical Real-Time Strategies for
// Accurate Indirect Occlusion": per pixel, one slice through the view direction, a
// search for the highest point of the depth buffer on each side of it, and the
// cosine-weighted visibility between the two horizons. Intel's XeGTAO for the
// distance falloff. Then a 5x5 depth-aware blur averages 25 differently turned
// slices. gtao.rs has a CPU copy of `gtao_main` and `gtao_blur` for its tests: keep
// them in step.

const PI: f32 = 3.14159265358979;
const HALF_PI: f32 = 1.57079632679490;
// One slice of 8 steps scored the same as two slices against the reference (the blur
// already averages 25 slices), for 0.1 ms less (docs/phase-4-plan.md).
const SLICES: i32 = 1;
const STEPS: i32 = 8;

// Must match `GtaoParams` in gtao.rs: 48 bytes.
struct Gtao {
    // The depth buffer's size in pixels, and its inverse.
    full_size: vec2<f32>,
    inv_full_size: vec2<f32>,
    // tan of half the field of view, along x and y.
    tan_half: vec2<f32>,
    near: f32,
    far: f32,
    // How far occluders count, in world units.
    radius: f32,
    // The outer share of the radius over which an occluder fades out.
    falloff_range: f32,
    // Depth pixels per AO pixel along each axis (2: half resolution).
    scale: f32,
    pad: f32,
};

// Bindings 0 and 1 are shared by both entry points; each has its own output.
@group(0) @binding(0) var depth_texture: texture_2d<f32>;
@group(0) @binding(1) var<uniform> gtao: Gtao;
@group(0) @binding(2) var raw_out: texture_storage_2d<r32float, write>;
@group(0) @binding(3) var raw_in: texture_2d<f32>;
@group(0) @binding(4) var ao_out: texture_storage_2d<rg32float, write>;

// The view-space z (negative in front of the camera) of a depth buffer value.
fn view_z(depth: f32) -> f32 {
    return gtao.near * gtao.far / (depth * (gtao.far - gtao.near) - gtao.far);
}

// The depth pixel an AO pixel position `p` (in AO pixels) falls in.
fn depth_pixel(p: vec2<f32>) -> vec2<i32> {
    let last = vec2<i32>(gtao.full_size) - 1;
    return clamp(vec2<i32>(floor(p * gtao.scale)), vec2<i32>(0), last);
}

fn depth_at(q: vec2<i32>) -> f32 {
    return textureLoad(depth_texture, q, 0).r;
}

// The view-space position of depth pixel `q`'s centre.
fn view_position(q: vec2<i32>) -> vec3<f32> {
    let uv = (vec2<f32>(q) + 0.5) * gtao.inv_full_size;
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let z = view_z(depth_at(q));
    return vec3<f32>(ndc * gtao.tan_half * -z, z);
}

// Interleaved gradient noise (Jimenez 2014): a fixed value from 0 to 1 per pixel, so
// neighbours turn their slices differently and the blur averages them out. It does
// not change between frames: without TAA that would flicker.
fn interleaved_gradient_noise(p: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}

@compute @workgroup_size(8, 8)
fn gtao_main(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(raw_out);
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let pixel = vec2<i32>(id.xy);
    let pc = vec2<f32>(id.xy) + 0.5;
    let q = depth_pixel(pc);
    if depth_at(q) >= 1.0 {
        // The sky: nothing to occlude.
        textureStore(raw_out, pixel, vec4<f32>(1.0));
        return;
    }
    // The normal from the neighbours' positions, on each axis the side whose depth
    // is closer, so an edge does not bend it. At the screen's edge one neighbour is
    // clamped onto the pixel itself, so the other is taken.
    let p = view_position(q);
    let ql = depth_pixel(pc - vec2<f32>(1.0, 0.0));
    let qr = depth_pixel(pc + vec2<f32>(1.0, 0.0));
    let qu = depth_pixel(pc - vec2<f32>(0.0, 1.0));
    let qd = depth_pixel(pc + vec2<f32>(0.0, 1.0));
    let left = view_position(ql);
    let right = view_position(qr);
    let up = view_position(qu);
    let down = view_position(qd);
    let use_right = (abs(right.z - p.z) < abs(p.z - left.z) && qr.x != q.x) || ql.x == q.x;
    let use_down = (abs(down.z - p.z) < abs(p.z - up.z) && qd.y != q.y) || qu.y == q.y;
    let dx = select(p - left, right - p, use_right);
    let dy = select(p - up, down - p, use_down);
    let v = normalize(-p);
    var n = normalize(cross(dy, dx));
    n = select(n, -n, dot(n, v) < 0.0);

    // The radius on screen, in AO pixels, and XeGTAO's linear falloff: full weight
    // up to (1 - falloff_range) of the radius, none at the radius.
    let screen_radius = gtao.radius * gtao.full_size.y / (gtao.scale * 2.0 * gtao.tan_half.y * -p.z);
    let falloff = gtao.radius * gtao.falloff_range;
    let falloff_mul = -1.0 / falloff;
    let falloff_add = gtao.radius * (1.0 - gtao.falloff_range) / falloff + 1.0;
    let noise_slice = interleaved_gradient_noise(pc);
    let noise_step = fract(noise_slice * 7.31 + interleaved_gradient_noise(pc.yx * 1.37));

    var visibility = 0.0;
    for (var s = 0; s < SLICES; s++) {
        let phi = (f32(s) + noise_slice) * PI / f32(SLICES);
        // The slice direction on screen (y down) and in view space (y up).
        let omega = vec2<f32>(cos(phi), -sin(phi));
        let dir = vec3<f32>(cos(phi), sin(phi), 0.0);
        let ortho = dir - dot(dir, v) * v;
        let axis = normalize(cross(ortho, v));
        // The normal projected into the slice plane, and its angle from v.
        let proj_n = n - axis * dot(n, axis);
        let proj_len = max(length(proj_n), 1e-4);
        // A sample lands on a whole pixel, a little off the slice plane, and on a
        // surface seen at a grazing angle that alone raised the horizon: flat floors
        // lost up to 4%. Sliding each sample along the tangent plane back into the
        // slice plane (along this vector, which is in the tangent plane and has 1
        // along `axis`) keeps its height over the tangent plane and puts samples of a
        // flat surface exactly on the slice's tangent line.
        let slide = axis - proj_n * (dot(n, axis) / (proj_len * proj_len));
        let cos_n = clamp(dot(proj_n, v) / proj_len, 0.0, 1.0);
        let angle_n = sign(dot(ortho, n)) * acos(cos_n);
        // The horizons start at the surface's own tangent plane.
        let low0 = cos(angle_n + HALF_PI);
        let low1 = cos(angle_n - HALF_PI);
        var horizon0 = low0;
        var horizon1 = low1;
        for (var j = 0; j < STEPS; j++) {
            var t = (f32(j) + noise_step) / f32(STEPS);
            t = t * t;
            // At least 1.3 AO pixels out, so the first step leaves the pixel itself.
            let offset = round(omega * (t * screen_radius + 1.3));
            let d0 = view_position(depth_pixel(pc + offset)) - p;
            let d1 = view_position(depth_pixel(pc - offset)) - p;
            let s0 = d0 - slide * dot(d0, axis);
            let s1 = d1 - slide * dot(d1, axis);
            let l0 = max(length(d0), 1e-6);
            let l1 = max(length(d1), 1e-6);
            let w0 = clamp(l0 * falloff_mul + falloff_add, 0.0, 1.0);
            let w1 = clamp(l1 * falloff_mul + falloff_add, 0.0, 1.0);
            horizon0 = max(horizon0, mix(low0, dot(s0, v) / max(length(s0), 1e-6), w0));
            horizon1 = max(horizon1, mix(low1, dot(s1, v) / max(length(s1), 1e-6), w1));
        }
        // The horizon angles, kept within the hemisphere around the normal, and the
        // cosine-weighted arc between them (the paper's equation 10). The exact acos:
        // XeGTAO's fit is up to 0.009 rad off.
        let h0 = angle_n + clamp(-acos(clamp(horizon1, -1.0, 1.0)) - angle_n, -HALF_PI, HALF_PI);
        let h1 = angle_n + clamp(acos(clamp(horizon0, -1.0, 1.0)) - angle_n, -HALF_PI, HALF_PI);
        let arc0 = (cos_n + 2.0 * h0 * sin(angle_n) - cos(2.0 * h0 - angle_n)) / 4.0;
        let arc1 = (cos_n + 2.0 * h1 * sin(angle_n) - cos(2.0 * h1 - angle_n)) / 4.0;
        // The slice angle is even on screen, not around v, so off the screen's centre
        // some directions around v got more slices than others: flat surfaces near
        // the edges lost up to 2.4%. This is how much angle around v one radian of
        // `phi` covers (it averages to 1 over all `phi`).
        let density = abs(v.z) / (1.0 - dot(dir, v) * dot(dir, v));
        visibility += density * proj_len * (arc0 + arc1);
    }
    textureStore(raw_out, pixel, vec4<f32>(visibility / f32(SLICES), 0.0, 0.0, 0.0));
}

// The 5x5 blur: a Gaussian (sigma 1.5 AO pixels) times a depth weight that drops to 0
// at 5% of the pixel's distance, so occlusion does not leak across edges. Writes the
// AO and the pixel's distance from the camera plane, which the main pass's upsample
// compares with its own.
@compute @workgroup_size(8, 8)
fn gtao_blur(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(ao_out);
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let pixel = vec2<i32>(id.xy);
    let d = depth_at(depth_pixel(vec2<f32>(id.xy) + 0.5));
    let z = view_z(d);
    if d >= 1.0 {
        textureStore(ao_out, pixel, vec4<f32>(1.0, -z, 0.0, 0.0));
        return;
    }
    let last = vec2<i32>(size) - 1;
    var sum = 0.0;
    var weight_sum = 0.0;
    for (var y = -2; y <= 2; y++) {
        for (var x = -2; x <= 2; x++) {
            let tap = clamp(pixel + vec2<i32>(x, y), vec2<i32>(0), last);
            let tap_z = view_z(depth_at(depth_pixel(vec2<f32>(tap) + 0.5)));
            let spatial = exp(-f32(x * x + y * y) / 4.5);
            let w = spatial * max(0.0, 1.0 - abs(tap_z - z) / (0.05 * abs(z)));
            sum += textureLoad(raw_in, tap, 0).r * w;
            weight_sum += w;
        }
    }
    textureStore(ao_out, pixel, vec4<f32>(sum / max(weight_sum, 1e-6), -z, 0.0, 0.0));
}
