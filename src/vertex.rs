//! The `Vertex` type: one corner of a mesh, as the GPU reads it.

/// One corner of a shape, as the GPU will read it from the vertex buffer.
///
/// `#[repr(C)]` makes Rust lay the fields out in memory in the order we wrote them,
/// with no reordering. Normally Rust may reorder fields, but the GPU needs to know
/// exactly where each field is.
///
/// `Pod` ("plain old data") and `Zeroable` come from the `bytemuck` crate. They promise
/// the struct is just plain numbers, so it's safe to view it as raw bytes for uploading.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    /// The direction the surface faces at this corner, with length 1.
    /// The shader uses it to work out how much light the surface gets.
    pub normal: [f32; 3],
    /// Texture coordinates ("UV"): which point of the texture is pinned to this
    /// corner. (0, 0) is the texture's top-left corner and (1, 1) its bottom-right,
    /// whatever its size in pixels. The GPU blends the UVs across each triangle, so
    /// every pixel knows where to read the texture. Values past 1 repeat the texture,
    /// which is how one small brick picture covers a whole wall.
    pub uv: [f32; 2],
    /// The glTF tangent: xyz is the surface direction in which u grows, and w (1 or
    /// -1) gives the bitangent as `cross(normal, xyz) * w`. A normal map needs both to
    /// turn its directions into the mesh's space. `NO_TANGENT` when the mesh has none.
    pub tangent: [f32; 4],
}

impl Vertex {
    /// The tangent of meshes that have no normal map, which never read it. A unit
    /// vector rather than zeros, so a shader that normalises it gets no NaN.
    pub const NO_TANGENT: [f32; 4] = [1.0, 0.0, 0.0, 1.0];

    // Tells the shader which field goes to which `@location`, and its type.
    // Location 0 is `position` (3 floats), 1 is `normal` (3 floats), 2 is `uv` (2 floats),
    // 3 is `tangent` (4 floats). The macro works out each field's byte offset for us.
    const ATTRIBUTES: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![
        0 => Float32x3, 1 => Float32x3, 2 => Float32x2, 3 => Float32x4
    ];

    /// Describes how the bytes in the vertex buffer split into vertices.
    pub fn layout() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            // How many bytes to step forward to reach the next vertex: 12 floats = 48 bytes.
            array_stride: std::mem::size_of::<Vertex>() as wgpu::BufferAddress,
            // Move to the next vertex for each vertex (not for each instance).
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &Self::ATTRIBUTES,
        }
    }
}

const _: () = assert!(size_of::<Vertex>() == 48);
