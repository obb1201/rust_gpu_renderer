// Bloom (bloom.rs): a chain of blurred copies of the frame, mixed back in by `K`.
// `bloom_first` and `bloom_down` make each smaller level with Jimenez's 13-tap filter,
// `bloom_up` goes back up with a 3x3 tent, keeping the running average of the levels,
// and `bloom_mix` mixes that average into the frame. Each pixel gives the glow at most
// `cap` (bloom.rs `CAP`). bloom.rs has a CPU copy in its tests; keep the two in step.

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

// Jimenez's 13-tap filter at `uv`. Each output texel lies on the corner of 2x2 source
// texels. Five overlapping 4x4 boxes around it (the centre one at half the weight) are
// smoother than one 2x2 box, under which a small bright spot pulses as it moves from
// texel to texel.
fn down13(uv: vec2<f32>) -> vec4<f32> {
    let a = tap(uv, -2.0, -2.0);
    let b = tap(uv, 0.0, -2.0);
    let c = tap(uv, 2.0, -2.0);
    let d = tap(uv, -1.0, -1.0);
    let e = tap(uv, 1.0, -1.0);
    let f = tap(uv, -2.0, 0.0);
    let g = tap(uv, 0.0, 0.0);
    let h = tap(uv, 2.0, 0.0);
    let i = tap(uv, -1.0, 1.0);
    let j = tap(uv, 1.0, 1.0);
    let k = tap(uv, -2.0, 2.0);
    let l = tap(uv, 0.0, 2.0);
    let m = tap(uv, 2.0, 2.0);
    return filter13(a, b, c, d, e, f, g, h, i, j, k, l, m);
}

// The 13 taps' weights, `a` to `m` row by row.
fn filter13(
    a: vec3<f32>, b: vec3<f32>, c: vec3<f32>, d: vec3<f32>, e: vec3<f32>, f: vec3<f32>, g: vec3<f32>,
    h: vec3<f32>, i: vec3<f32>, j: vec3<f32>, k: vec3<f32>, l: vec3<f32>, m: vec3<f32>,
) -> vec4<f32> {
    let centre = (d + e + i + j) * 0.125;
    let corners = (a + c + k + m) * 0.03125 + (b + f + h + l) * 0.0625 + g * 0.125;
    return vec4<f32>(centre + corners, 1.0);
}

// The levels after the first. Their source is already capped (each texel an average of
// capped texels).
@compute @workgroup_size(8, 8)
fn bloom_down(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy >= params.size) {
        return;
    }
    textureStore(output, id.xy, down13((vec2<f32>(id.xy) + 0.5) / vec2<f32>(params.size)));
}

// The first level caps each texel of the frame at `cap` before any blend: capping the
// hardware's bilinear blend would let a bright texel among dark ones give up to four
// times the cap. A workgroup loads the texels its 8x8 output texels read into `tile`
// once, capped (loading them per tap, 52 loads per output texel, cost 0.33 ms more at
// 2560x1440), and blends them itself, but only where one is above the cap (`hot`):
// elsewhere the hardware's blend of the frame gives the same and costs less. The taps
// of 8 output texels span at most 7 x 2 + 5 texels; `TILE` leaves room for rounding.
const TILE: i32 = 22;
var<workgroup> tile: array<vec4<f32>, 484>;
var<workgroup> hot: atomic<u32>;

// Where tap (x, y) of the output texel at `uv` lies in the source, in texels from the
// first texel's centre.
fn tap_position(uv: vec2<f32>, x: f32, y: f32) -> vec2<f32> {
    return (uv + vec2<f32>(x, y) * params.texel) * vec2<f32>(textureDimensions(source)) - 0.5;
}

// Loads texel `origin + (x, y)` of the source into `tile`, capped. Texels past the edge
// hold the edge texel, as the clamp sampler reads them.
fn load_tile(origin: vec2<i32>, x: i32, y: i32) {
    if x < TILE && y < TILE {
        let texel = clamp(origin + vec2<i32>(x, y), vec2<i32>(0), vec2<i32>(textureDimensions(source)) - 1);
        let value = textureLoad(source, texel, 0);
        if any(value.rgb > vec3<f32>(params.cap)) {
            atomicStore(&hot, 1u);
        }
        tile[y * TILE + x] = min(value, vec4<f32>(params.cap));
    }
}

// `tap` from the capped texels in `tile`, whose first texel is `origin`.
fn capped_tap(uv: vec2<f32>, origin: vec2<i32>, x: f32, y: f32) -> vec3<f32> {
    let p = tap_position(uv, x, y);
    let f = fract(p);
    let i = vec2<i32>(floor(p)) - origin;
    let at = i.y * TILE + i.x;
    return mix(mix(tile[at], tile[at + 1], f.x), mix(tile[at + TILE], tile[at + TILE + 1], f.x), f.y).rgb;
}

@compute @workgroup_size(8, 8)
fn bloom_first(
    @builtin(global_invocation_id) id: vec3<u32>,
    @builtin(workgroup_id) group: vec3<u32>,
    @builtin(local_invocation_id) local: vec3<u32>,
) {
    let x = i32(local.x);
    let y = i32(local.y);
    if x == 0 && y == 0 {
        atomicStore(&hot, 0u);
    }
    workgroupBarrier();
    // The lower texel of the first tap of the workgroup's first output texel.
    let first = (vec2<f32>(group.xy * 8u) + 0.5) / vec2<f32>(params.size);
    let origin = vec2<i32>(floor(tap_position(first, -2.0, -2.0)));
    load_tile(origin, x, y);
    load_tile(origin, x + 8, y);
    load_tile(origin, x + 16, y);
    load_tile(origin, x, y + 8);
    load_tile(origin, x + 8, y + 8);
    load_tile(origin, x + 16, y + 8);
    load_tile(origin, x, y + 16);
    load_tile(origin, x + 8, y + 16);
    load_tile(origin, x + 16, y + 16);
    workgroupBarrier();
    if any(id.xy >= params.size) {
        return;
    }
    let uv = (vec2<f32>(id.xy) + 0.5) / vec2<f32>(params.size);
    if atomicLoad(&hot) == 0u {
        textureStore(output, id.xy, down13(uv));
        return;
    }
    textureStore(output, id.xy, filter13(
        capped_tap(uv, origin, -2.0, -2.0),
        capped_tap(uv, origin, 0.0, -2.0),
        capped_tap(uv, origin, 2.0, -2.0),
        capped_tap(uv, origin, -1.0, -1.0),
        capped_tap(uv, origin, 1.0, -1.0),
        capped_tap(uv, origin, -2.0, 0.0),
        capped_tap(uv, origin, 0.0, 0.0),
        capped_tap(uv, origin, 2.0, 0.0),
        capped_tap(uv, origin, -1.0, 1.0),
        capped_tap(uv, origin, 1.0, 1.0),
        capped_tap(uv, origin, -2.0, 2.0),
        capped_tap(uv, origin, 0.0, 2.0),
        capped_tap(uv, origin, 2.0, 2.0),
    ));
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
