// A shader is a small program that runs on the GPU.
// This file has two of them:
// - the vertex shader runs once per corner (vertex) and says where it goes on screen.
// - the fragment shader runs once per pixel inside a triangle and says its colour.

// What one draw (one instance of a mesh) needs. Must match `DrawData` in renderer.rs.
// WGSL lines fields up in memory by rules of its own: a mat4x4 and a vec4 must each
// start at a multiple of 16 bytes. Two mat4x4 are 128 bytes, so `base_color` starts
// at byte 128 with no gap, and the whole struct is 144 bytes, the same as in Rust.
struct DrawData {
    // projection * view * model: from the mesh's own space to the screen.
    mvp: mat4x4<f32>,
    // model only: from the mesh's own space to the world. Used to turn the normals.
    model: mat4x4<f32>,
    // The material's colour (red, green, blue, alpha), in linear colour.
    base_color: vec4<f32>,
};

// A storage buffer holding one `DrawData` per instance. Unlike a uniform buffer, its
// size is not fixed in the shader (`array<DrawData>` has no length), so one buffer can
// hold as many instances as the scene has. `read` means the shader can't write to it.
// `@group(0) @binding(0)` matches the bind group set in renderer.rs.
@group(0) @binding(0)
var<storage, read> draws: array<DrawData>;

// One vertex, read from the vertex buffer.
// The `@location` numbers match `Vertex::ATTRIBUTES` in vertex.rs.
struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
};

// Data passed from the vertex shader to the fragment shader.
// The GPU blends `normal` smoothly between the corners.
// `flat` turns that blending off for `color`: every corner of an instance has the same
// colour anyway, so the GPU can take it from one corner.
struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) @interpolate(flat) color: vec3<f32>,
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
    out.color = draw.base_color.rgb;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    // Blending between corners makes the normal a bit shorter, so make it length 1 again.
    let n = normalize(in.normal);
    // Diffuse (Lambert) lighting: a surface facing the light gets full light (dot = 1),
    // one side-on gets none (dot = 0). `max` stops faces turned away going negative.
    let diffuse = max(dot(n, normalize(LIGHT_DIR)), 0.0);
    let light = AMBIENT + (1.0 - AMBIENT) * diffuse;
    return vec4<f32>(in.color * light, 1.0);
}
