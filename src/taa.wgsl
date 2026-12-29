// Temporal anti-aliasing (taa.rs): blends each pixel of this frame's jittered HDR image
// into the history of earlier frames, found again by reprojection from depth and the
// camera. Karis 2014, "High Quality Temporal Supersampling", with Salvi's variance
// clipping and Jimenez's 5-tap Catmull-Rom history read.

// Must match `TaaParams` in taa.rs: 160 bytes.
struct Taa {
    // Last frame's unjittered view-projection matrix.
    prev_view_proj: mat4x4<f32>,
    camera_position: vec3<f32>,
    // The share of this frame in the result, before the luminance weights.
    blend: f32,
    // The camera's right vector times tan(half the horizontal field of view).
    right: vec3<f32>,
    // This frame's exposure over last frame's: the history was pre-exposed with that.
    history_scale: f32,
    // The camera's up vector times tan(half the vertical field of view).
    up: vec3<f32>,
    // 0 on the first frame after a reset: the result is this frame alone.
    has_history: u32,
    forward: vec3<f32>,
    near: f32,
    size: vec2<f32>,
    inv_size: vec2<f32>,
    far: f32,
    // How much the new frame's share grows per pixel of motion, and its most.
    motion_blend: f32,
    max_blend: f32,
    // A pixel whose surface is this much farther than everything the last frame
    // showed around its position there was hidden: its history is dropped.
    uncovered_ratio: f32,
};

@group(0) @binding(0) var current: texture_2d<f32>;
@group(0) @binding(1) var depth: texture_2d<f32>;
@group(0) @binding(2) var history: texture_2d<f32>;
@group(0) @binding(3) var history_sampler: sampler;
@group(0) @binding(4) var resolved: texture_storage_2d<rgba16float, write>;
@group(0) @binding(5) var<uniform> taa: Taa;
// Last frame's and this frame's distance in front of the camera, per pixel.
@group(0) @binding(6) var last_distance: texture_2d<f32>;
@group(0) @binding(7) var distance_out: texture_storage_2d<r32float, write>;
// Nearest, clamped to the edge, for the gathers of `last_distance`.
@group(0) @binding(8) var distance_sampler: sampler;

// The distance stored for the sky.
const SKY_DISTANCE: f32 = 1e30;

fn rgb_to_ycocg(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(c, vec3<f32>(0.25, 0.5, 0.25)),
        dot(c, vec3<f32>(0.5, 0.0, -0.5)),
        dot(c, vec3<f32>(-0.25, 0.5, -0.25)),
    );
}

fn ycocg_to_rgb(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(c.x + c.y - c.z, c.x + c.z, c.x - c.y - c.z);
}

fn luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// Moves `h` toward the box's centre until it is inside the box from `lo` to `hi`.
fn clip_to_box(h: vec3<f32>, lo: vec3<f32>, hi: vec3<f32>) -> vec3<f32> {
    let center = (lo + hi) * 0.5;
    let extent = max((hi - lo) * 0.5, vec3<f32>(1e-6));
    let offset = h - center;
    let t = abs(offset / extent);
    let largest = max(t.x, max(t.y, t.z));
    return select(h, center + offset / largest, largest > 1.0);
}

// The history at `uv` through a Catmull-Rom filter, from 5 bilinear reads (the four
// corner taps, whose weights are small, are left out).
fn history_catmull_rom(uv: vec2<f32>) -> vec3<f32> {
    let position = uv * taa.size;
    let center = floor(position - 0.5) + 0.5;
    let f = position - center;
    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let w12 = w1 + w2;
    let uv0 = (center - 1.0) * taa.inv_size;
    let uv3 = (center + 2.0) * taa.inv_size;
    let uv12 = (center + w2 / w12) * taa.inv_size;
    var sum = textureSampleLevel(history, history_sampler, vec2<f32>(uv12.x, uv0.y), 0.0).rgb * (w12.x * w0.y);
    sum += textureSampleLevel(history, history_sampler, vec2<f32>(uv0.x, uv12.y), 0.0).rgb * (w0.x * w12.y);
    sum += textureSampleLevel(history, history_sampler, uv12, 0.0).rgb * (w12.x * w12.y);
    sum += textureSampleLevel(history, history_sampler, vec2<f32>(uv3.x, uv12.y), 0.0).rgb * (w3.x * w12.y);
    sum += textureSampleLevel(history, history_sampler, vec2<f32>(uv12.x, uv3.y), 0.0).rgb * (w12.x * w3.y);
    let weight = w12.x * w0.y + w0.x * w12.y + w12.x * w12.y + w3.x * w12.y + w12.x * w3.y;
    // The negative lobes can undershoot next to a bright edge.
    return max(sum / weight, vec3<f32>(0.0));
}

// Where the surface seen at pixel centre `pixel` (with depth `d`) was in last frame's
// image, in UV, and that frame's clip w (not above 0 behind the camera). The sky
// (depth 1) is a direction.
fn reproject(pixel: vec2<f32>, d: f32) -> vec3<f32> {
    let uv = pixel * taa.inv_size;
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let ray = taa.forward + ndc.x * taa.right + ndc.y * taa.up;
    var clip: vec4<f32>;
    if d >= 1.0 {
        clip = taa.prev_view_proj * vec4<f32>(ray, 0.0);
    } else {
        // The view-space z (negative in front of the camera) of depth `d`.
        let z = taa.near * taa.far / (d * (taa.far - taa.near) - taa.far);
        clip = taa.prev_view_proj * vec4<f32>(taa.camera_position + ray * -z, 1.0);
    }
    let prev_ndc = clip.xy / clip.w;
    return vec3<f32>(prev_ndc.x * 0.5 + 0.5, 0.5 - prev_ndc.y * 0.5, clip.w);
}

@compute @workgroup_size(8, 8)
fn taa_resolve(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= u32(taa.size.x) || id.y >= u32(taa.size.y) {
        return;
    }
    let c = vec2<i32>(id.xy);
    let last = vec2<i32>(taa.size) - 1;
    let fresh = textureLoad(current, c, 0).rgb;
    let d = textureLoad(depth, c, 0).r;
    let distance = select(taa.near * taa.far / (taa.far - d * (taa.far - taa.near)), SKY_DISTANCE, d >= 1.0);
    textureStore(distance_out, c, vec4<f32>(distance, 0.0, 0.0, 0.0));
    var result = fresh;
    // How many frames the result holds, kept in the history's alpha.
    var frames = 1.0;
    if taa.has_history != 0u {
        // The mean and standard deviation of the 3x3 neighbourhood in YCoCg.
        var m1 = vec3<f32>(0.0);
        var m2 = vec3<f32>(0.0);
        for (var y = -1; y <= 1; y++) {
            for (var x = -1; x <= 1; x++) {
                let s = rgb_to_ycocg(textureLoad(current, clamp(c + vec2<i32>(x, y), vec2<i32>(0), last), 0).rgb);
                m1 += s;
                m2 += s * s;
            }
        }
        m1 /= 9.0;
        let sigma = sqrt(max(m2 / 9.0 - m1 * m1, vec3<f32>(0.0)));

        let previous = reproject(vec2<f32>(id.xy) + 0.5, d);
        let uv = previous.xy;
        var inside = all(uv >= vec2<f32>(0.0)) && all(uv <= vec2<f32>(1.0)) && previous.z > 0.0;
        if inside && taa.uncovered_ratio > 0.0 {
            // The farthest of the last frame's 3x3 pixels around there. A wider area than the
            // bilinear footprint: with the jitter, an edge pixel sees the far side in one frame
            // and the near side in the next, and must keep its history.
            // Each gather at a corner of the centre pixel reads the 2x2 pixels around that
            // corner, so the four read the 3x3 pixels.
            let centre = floor(uv * taa.size);
            let g = max(
                max(
                    textureGather(0, last_distance, distance_sampler, centre * taa.inv_size),
                    textureGather(0, last_distance, distance_sampler, (centre + vec2<f32>(1.0, 0.0)) * taa.inv_size),
                ),
                max(
                    textureGather(0, last_distance, distance_sampler, (centre + vec2<f32>(0.0, 1.0)) * taa.inv_size),
                    textureGather(0, last_distance, distance_sampler, (centre + 1.0) * taa.inv_size),
                ),
            );
            let farthest = max(max(g.x, g.y), max(g.z, g.w));
            // The sky was hidden where none of them showed sky.
            let limit = select(previous.z * (1.0 - taa.uncovered_ratio), SKY_DISTANCE, d >= 1.0);
            inside = farthest >= limit;
        }
        if inside {
            let h = rgb_to_ycocg(history_catmull_rom(uv) * taa.history_scale);
            // A YCoCg box reaches outside the RGB cube, so a clipped colour can turn
            // slightly negative.
            let old = max(ycocg_to_rgb(clip_to_box(h, m1 - sigma, m1 + sigma)), vec3<f32>(0.0));
            // Weighting each by 1 / (1 + luminance) keeps a bright sample from
            // flickering through the average.
            let speed = length(uv * taa.size - (vec2<f32>(id.xy) + 0.5));
            // A young history (just uncovered, or new) takes each frame at an equal share.
            let held = textureSampleLevel(history, history_sampler, uv, 0.0).a;
            let blend = max(min(taa.blend + taa.motion_blend * speed, max(taa.max_blend, taa.blend)), 1.0 / (held + 1.0));
            frames = min(held + 1.0, 255.0);
            let w_new = blend / (1.0 + luminance(fresh));
            let w_old = (1.0 - blend) / (1.0 + luminance(old));
            result = (fresh * w_new + old * w_old) / (w_new + w_old);
        }
    }
    textureStore(resolved, c, vec4<f32>(result, frames));
}
