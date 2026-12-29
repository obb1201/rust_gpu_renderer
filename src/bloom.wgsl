// Bloom (bloom.rs): a chain of blurred copies of the frame, mixed back in by `K`.
// `bloom_down` makes each smaller level with Jimenez's 13-tap filter, `bloom_up` goes
// back up with a 3x3 tent, keeping the running average of the levels, and `bloom_mix`
// mixes that average into the frame. Each pixel gives the glow at most `cap` (bloom.rs
// `CAP`). bloom.rs has a CPU copy in its tests; keep the two in step.

struct Bloom {
    // One texel of `source`, in uv.
    texel: vec2<f32>,
    // The size of `output`, in pixels.
    size: vec2<u32>,
    // `bloom_up`: this level's share of the average. `bloom_mix`: `K`.
    weight: f32,
    // The most one pixel of the frame gives to the glow, in pre-exposed units.
    cap: f32,
    pad1: f32,
    pad2: f32,
};

// The image read with the linear sampler: the finer level going down, the coarser going up.
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var linear_clamp: sampler;
@group(0) @binding(2) var output: texture_storage_2d<rgba16float, write>;
@group(0) @binding(3) var<uniform> params: Bloom;
// `bloom_up`: this level's downsampled image. `bloom_mix`: the frame.
@group(0) @binding(4) var level: texture_2d<f32>;

fn tap(uv: vec2<f32>, x: f32, y: f32) -> vec3<f32> {
    return textureSampleLevel(source, linear_clamp, uv + vec2<f32>(x, y) * params.texel, 0.0).rgb;
}

// `tap` with each of the four texels capped before the bilinear blend. Capping the
// blend instead would let a bright texel among dark ones give up to four times the cap.
fn capped_tap(uv: vec2<f32>, x: f32, y: f32) -> vec3<f32> {
    let size = textureDimensions(source);
    let p = (uv + vec2<f32>(x, y) * params.texel) * vec2<f32>(size) - 0.5;
    let f = fract(p);
    let lo = vec2<i32>(floor(p));
    let hi = vec2<i32>(size) - 1;
    let cap = vec3<f32>(params.cap);
    let t00 = min(textureLoad(source, clamp(lo, vec2<i32>(0), hi), 0).rgb, cap);
    let t10 = min(textureLoad(source, clamp(lo + vec2<i32>(1, 0), vec2<i32>(0), hi), 0).rgb, cap);
    let t01 = min(textureLoad(source, clamp(lo + vec2<i32>(0, 1), vec2<i32>(0), hi), 0).rgb, cap);
    let t11 = min(textureLoad(source, clamp(lo + vec2<i32>(1, 1), vec2<i32>(0), hi), 0).rgb, cap);
    return mix(mix(t00, t10, f.x), mix(t01, t11, f.x), f.y);
}

// Each output texel lies on the corner of 2x2 source texels. Five overlapping 4x4
// boxes around it (the centre one at half the weight) are smoother than one 2x2 box,
// under which a small bright spot pulses as it moves from texel to texel.
@compute @workgroup_size(8, 8)
fn bloom_down(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy >= params.size) {
        return;
    }
    let uv = (vec2<f32>(id.xy) + 0.5) / vec2<f32>(params.size);
    let a = capped_tap(uv, -2.0, -2.0);
    let b = capped_tap(uv, 0.0, -2.0);
    let c = capped_tap(uv, 2.0, -2.0);
    let d = capped_tap(uv, -1.0, -1.0);
    let e = capped_tap(uv, 1.0, -1.0);
    let f = capped_tap(uv, -2.0, 0.0);
    let g = capped_tap(uv, 0.0, 0.0);
    let h = capped_tap(uv, 2.0, 0.0);
    let i = capped_tap(uv, -1.0, 1.0);
    let j = capped_tap(uv, 1.0, 1.0);
    let k = capped_tap(uv, -2.0, 2.0);
    let l = capped_tap(uv, 0.0, 2.0);
    let m = capped_tap(uv, 2.0, 2.0);
    let centre = (d + e + i + j) * 0.125;
    let corners = (a + c + k + m) * 0.03125 + (b + f + h + l) * 0.0625 + g * 0.125;
    textureStore(output, id.xy, vec4<f32>(centre + corners, 1.0));
}

// The coarser level's average through a 3x3 tent, mixed with this level's image by
// its share, so the result stays an average and the sun disc (60,000) cannot overflow
// a half float the way a sum of six levels would.
@compute @workgroup_size(8, 8)
fn bloom_up(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy >= params.size) {
        return;
    }
    let uv = (vec2<f32>(id.xy) + 0.5) / vec2<f32>(params.size);
    var tent = tap(uv, 0.0, 0.0) * 4.0;
    tent += (tap(uv, -1.0, 0.0) + tap(uv, 1.0, 0.0) + tap(uv, 0.0, -1.0) + tap(uv, 0.0, 1.0)) * 2.0;
    tent += tap(uv, -1.0, -1.0) + tap(uv, 1.0, -1.0) + tap(uv, -1.0, 1.0) + tap(uv, 1.0, 1.0);
    let here = textureLoad(level, id.xy, 0).rgb;
    textureStore(output, id.xy, vec4<f32>(mix(tent / 16.0, here, params.weight), 1.0));
}

// `frame + K (glow - min(frame, cap))`, below the cap `mix(frame, glow, K)`: the glow
// takes from where it starts what it adds around it, so the frame's total light stays,
// and what a pixel holds above the cap stays in place. The frame's alpha (TAA's frame
// count) is kept.
@compute @workgroup_size(8, 8)
fn bloom_mix(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy >= params.size) {
        return;
    }
    let uv = (vec2<f32>(id.xy) + 0.5) / vec2<f32>(params.size);
    let frame = textureLoad(level, id.xy, 0);
    let glow = textureSampleLevel(source, linear_clamp, uv, 0.0).rgb;
    let given = min(frame.rgb, vec3<f32>(params.cap));
    textureStore(output, id.xy, vec4<f32>(frame.rgb + (glow - given) * params.weight, frame.a));
}
