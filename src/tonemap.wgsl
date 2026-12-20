// The tone mapping pass. It runs after the scene is drawn, once per output pixel.
//
// The scene was drawn into a 16-bit float ("HDR") texture, where a colour can be
// brighter than 1. This pass reads that texture, applies the exposure, squeezes the
// colour into 0 to 1 with a tone curve, and writes it to the output (the window's
// surface or the capture texture). Both outputs are sRGB textures, so this shader
// returns linear colour and the GPU encodes it to sRGB when it stores the pixel.

// Must match `ToneParams` in renderer.rs: 4 + 4 + 8 = 16 bytes. Uniform buffers are
// read in blocks of 16 bytes, so `pad` fills the struct up to one block.
struct ToneParams {
    // Brightness change in stops: the colour is multiplied by 2 to this power.
    exposure_ev: f32,
    // Which curve: the number from `ToneCurve::as_u32` in tonemap.rs.
    curve: u32,
    pad: vec2<u32>,
};

// The HDR image the main pass drew. There is no sampler: we read whole pixels with
// `textureLoad`, one HDR pixel for each output pixel, so no blending is needed.
@group(0) @binding(0)
var hdr_texture: texture_2d<f32>;
@group(0) @binding(1)
var<uniform> params: ToneParams;

// One triangle that covers the whole screen. The screen runs from -1 to 1 in x and y
// ("clip space"). This triangle's corners are at (-1, -1), (3, -1) and (-1, 3), so it
// is bigger than the screen, and the GPU cuts off the parts outside. Why not two
// triangles (a quad)? GPUs run pixels in 2x2 blocks, so the blocks along the shared
// diagonal would run twice, once for each triangle. One triangle has no such edge.
//
// There is no vertex buffer: the draw call asks for 3 vertices, and the shader makes
// each corner from its number, `vertex_index` (0, 1 or 2).
@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    // `var`, not `let`: picking an array item with a number known only while the
    // shader runs needs the array in a variable.
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    return vec4<f32>(corners[index], 0.0, 1.0);
}

// --- The tone curves. Each takes a linear colour of any brightness (0 or more) and
// returns a linear colour from 0 to 1.

// No curve: everything above 1 is cut off. Bright areas become flat white.
fn tone_none(c: vec3<f32>) -> vec3<f32> {
    return clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
}

// Reinhard: c / (1 + c), per channel. 0 stays 0, 1 becomes 0.5, and very bright
// values get close to 1 but never reach it. So nothing clips, but the whole image is
// darker and flatter than with no curve.
fn tone_reinhard(c: vec3<f32>) -> vec3<f32> {
    return c / (1.0 + c);
}

// ACES fitted, by Stephen Hill (@self_shadow), from the BakingLab project
// (github.com/TheRealMJP/BakingLab, file ACES.hlsl, `ACESFitted`). It approximates
// the ACES film pipeline (the "RRT" and "ODT" steps) for an sRGB screen: move the
// colour into the ACES colour space, apply an S-shaped curve, and move it back.
//
// The HLSL code writes each matrix row by row and multiplies `mul(M, c)`. A WGSL
// `mat3x3` constructor takes columns, not rows. So the numbers below are the HLSL
// matrices transposed: each line here is one column, which is one HLSL column read
// top to bottom. With that, `M * c` gives the same result as the HLSL `mul(M, c)`.
const ACES_INPUT = mat3x3<f32>(
    vec3<f32>(0.59719, 0.07600, 0.02840),
    vec3<f32>(0.35458, 0.90834, 0.13383),
    vec3<f32>(0.04823, 0.01566, 0.83777),
);
const ACES_OUTPUT = mat3x3<f32>(
    vec3<f32>(1.60475, -0.10208, -0.00327),
    vec3<f32>(-0.53108, 1.10813, -0.07276),
    vec3<f32>(-0.07367, -0.00605, 1.07602),
);

// The S-shaped curve: a ratio of two polynomials fitted to the RRT and ODT.
fn rrt_and_odt_fit(v: vec3<f32>) -> vec3<f32> {
    let a = v * (v + 0.0245786) - 0.000090537;
    let b = v * (0.983729 * v + 0.4329510) + 0.238081;
    return a / b;
}

fn tone_aces_fitted(c: vec3<f32>) -> vec3<f32> {
    var v = ACES_INPUT * c;
    v = rrt_and_odt_fit(v);
    v = ACES_OUTPUT * v;
    return clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
}

// AgX, from "Minimal AgX Implementation" by Benjamin Wrensch (iolite engine blog,
// 2023), with the default look (not the "punchy" or "golden" ones).
// AgX first mixes a little of each channel into the others (the "inset" matrix), so
// a very bright pure colour fades towards white instead of clipping in one channel.
// Then it takes log2 of the colour, so each stop of brightness gets the same space,
// and applies an S-shaped contrast curve. Last, it undoes the mixing ("outset").
//
// These matrices come from GLSL, whose `mat3` constructor is also column by column,
// the same as WGSL. So the numbers are copied in the same order, with no transpose.
const AGX_INSET = mat3x3<f32>(
    vec3<f32>(0.842479062253094, 0.0423282422610123, 0.0423756549057051),
    vec3<f32>(0.0784335999999992, 0.878468636469772, 0.0784336),
    vec3<f32>(0.0792237451477643, 0.0791661274605434, 0.879142973793104),
);
const AGX_OUTSET = mat3x3<f32>(
    vec3<f32>(1.19687900512017, -0.0528968517574562, -0.0529716355144438),
    vec3<f32>(-0.0980208811401368, 1.15190312990417, -0.0980434501171241),
    vec3<f32>(-0.0990297440797205, -0.0989611768448433, 1.15107367264116),
);
// The brightness range AgX keeps, in stops: about 12.5 stops below 1 and 4 above it.
const AGX_MIN_EV: f32 = -12.47393;
const AGX_MAX_EV: f32 = 4.026069;

// A 6th-order polynomial that approximates AgX's default contrast curve on 0 to 1.
fn agx_contrast(x: vec3<f32>) -> vec3<f32> {
    let x2 = x * x;
    let x4 = x2 * x2;
    return 15.5 * x4 * x2
        - 40.14 * x4 * x
        + 31.96 * x4
        - 6.868 * x2 * x
        + 0.4298 * x2
        + 0.1191 * x
        - 0.00232;
}

fn tone_agx(c: vec3<f32>) -> vec3<f32> {
    var v = AGX_INSET * c;
    // log2(0) is minus infinity, and not every GPU handles that the same way, so
    // keep the value a little above 0. Anything this dark ends at AGX_MIN_EV anyway.
    v = clamp(log2(max(v, vec3<f32>(1e-10))), vec3<f32>(AGX_MIN_EV), vec3<f32>(AGX_MAX_EV));
    // Map the stop range to 0..1 for the polynomial.
    v = (v - AGX_MIN_EV) / (AGX_MAX_EV - AGX_MIN_EV);
    v = agx_contrast(v);
    v = AGX_OUTSET * v;
    // The curve's result is meant for a display that applies a 2.2 gamma. Our output
    // texture is sRGB and encodes whatever we return, so turn the result back into
    // linear light with the same 2.2 power, as the blog post does. The polynomial
    // dips just below 0 near black (-0.00232), and the power of a negative number is
    // not defined, so clamp at 0 first.
    return pow(max(v, vec3<f32>(0.0)), vec3<f32>(2.2));
}

// `position` is the pixel's centre in pixels, for example (10.5, 20.5) for the
// pixel in column 10 and row 20. Turning it into whole numbers gives that pixel.
@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let hdr = textureLoad(hdr_texture, vec2<i32>(position.xy), 0).rgb;
    // exp2(0) is exactly 1, so exposure 0 leaves the colour as it is.
    let c = hdr * exp2(params.exposure_ev);
    var out: vec3<f32>;
    switch params.curve {
        case 1u: {
            out = tone_reinhard(c);
        }
        case 2u: {
            out = tone_aces_fitted(c);
        }
        case 3u: {
            out = tone_agx(c);
        }
        default: {
            out = tone_none(c);
        }
    }
    return vec4<f32>(out, 1.0);
}
