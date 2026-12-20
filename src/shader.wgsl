// A shader is a small program that runs on the GPU.
// This file has three of them:
// - the vertex shader runs once per corner (vertex) and says where it goes on screen.
// - two fragment shaders, which run once per pixel inside a triangle and say its
//   colour: `fs_opaque` for solid materials and `fs_masked` for materials with holes.

// What one draw (one instance of a mesh) needs. Must match `DrawData` in renderer.rs.
// WGSL lines fields up in memory by rules of its own: a mat4x4 and a vec4 must each
// start at a multiple of 16 bytes. Two mat4x4 are 128 bytes, so `base_color` starts
// at byte 128 and `params` at byte 144 with no gaps, and the whole struct is 160
// bytes, the same as in Rust.
struct DrawData {
    // projection * view * model: from the mesh's own space to the screen.
    mvp: mat4x4<f32>,
    // model only: from the mesh's own space to the world. Used to turn the normals.
    model: mat4x4<f32>,
    // The material's colour (red, green, blue, alpha), in linear colour.
    base_color: vec4<f32>,
    // x: the alpha cutoff of a masked material. y, z and w are unused.
    params: vec4<f32>,
};

// A storage buffer holding one `DrawData` per instance. Unlike a uniform buffer, its
// size is not fixed in the shader (`array<DrawData>` has no length), so one buffer can
// hold as many instances as the scene has. `read` means the shader can't write to it.
// `@group(0) @binding(0)` matches the bind group set in renderer.rs.
@group(0) @binding(0)
var<storage, read> draws: array<DrawData>;

// Group 1 is the material: its base colour texture and the sampler that reads it.
// renderer.rs sets a different group 1 for each material.
@group(1) @binding(0)
var base_color_texture: texture_2d<f32>;
@group(1) @binding(1)
var base_color_sampler: sampler;

// One vertex, read from the vertex buffer.
// The `@location` numbers match `Vertex::ATTRIBUTES` in vertex.rs.
struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

// Data passed from the vertex shader to the fragment shader.
// The GPU blends `normal` and `uv` smoothly between the corners.
// `flat` turns that blending off for `color` and `cutoff`: every corner of an
// instance has the same values anyway, so the GPU can take them from one corner.
struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) @interpolate(flat) color: vec4<f32>,
    @location(3) @interpolate(flat) cutoff: f32,
};

// The direction the light comes from, in world space: above, right and in front.
const LIGHT_DIR: vec3<f32> = vec3<f32>(0.4, 1.0, 0.7);
// A little light everywhere, so the side facing away isn't pure black.
const AMBIENT: f32 = 0.12;

// `instance_index` is the instance being drawn. renderer.rs draws instance `i` with
// the range `i..i + 1`, so it is also the position of this instance's data in `draws`.
@vertex
fn vs_main(in: VertexInput, @builtin(instance_index) instance: u32) -> VertexOutput {
    let draw = draws[instance];
    var out: VertexOutput;
    // w = 1 means "a point". The matrix moves it from the mesh's own space to the screen.
    out.position = draw.mvp * vec4<f32>(in.position, 1.0);
    // w = 0 means "a direction", so the model's translation does not move it.
    // Note: this is only right when the model is scaled the same amount on every axis.
    // Uneven scaling would need the "inverse transpose" of the model matrix instead.
    out.normal = (draw.model * vec4<f32>(in.normal, 0.0)).xyz;
    out.uv = in.uv;
    out.color = draw.base_color;
    out.cutoff = draw.params.x;
    return out;
}

// The surface colour before lighting: the texture times the material colour.
// The texture is sRGB, so the GPU hands us linear values, and so is the material
// colour. A material with no texture gets a 1x1 white one, so this is then exactly
// the material colour. `textureSample` picks the mip level from how fast `uv`
// changes from one pixel to the next, and blends with the sampler's filters.
fn surface_color(in: VertexOutput) -> vec4<f32> {
    return textureSample(base_color_texture, base_color_sampler, in.uv) * in.color;
}

// Diffuse (Lambert) lighting plus a little ambient light, for a surface with
// colour `color` and normal `n` (length 1).
fn shade(color: vec3<f32>, n: vec3<f32>) -> vec4<f32> {
    // A surface facing the light gets full light (dot = 1), one side-on gets none
    // (dot = 0). `max` stops faces turned away going negative.
    let diffuse = max(dot(n, normalize(LIGHT_DIR)), 0.0);
    let light = AMBIENT + (1.0 - AMBIENT) * diffuse;
    return vec4<f32>(color * light, 1.0);
}

// For solid materials. It has no `discard`, so the GPU can test depth before running
// it and skip pixels that are hidden (see `create_pipelines` in renderer.rs).
@fragment
fn fs_opaque(in: VertexOutput) -> @location(0) vec4<f32> {
    // Blending between corners makes the normal a bit shorter, so make it length 1 again.
    return shade(surface_color(in).rgb, normalize(in.normal));
}

// For masked materials (leaves): pixels with too little alpha are thrown away, so
// the square card the leaves are painted on gets holes. These are drawn from both
// sides, so `front_facing` says which side we see.
@fragment
fn fs_masked(in: VertexOutput, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    let color = surface_color(in);
    if color.a < in.cutoff {
        // Draw nothing here: no colour and no depth.
        discard;
    }
    // The normal points out of the front side. On the back side, flip it, so the
    // back of a leaf is lit as if it faced us (glTF asks for this on double-sided
    // materials).
    var n = normalize(in.normal);
    if !front_facing {
        n = -n;
    }
    return shade(color.rgb, n);
}
