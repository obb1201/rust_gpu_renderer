//! The scene: everything that is drawn, kept on the CPU.
//!
//! A scene has four lists:
//! - `meshes`: shapes (corners and triangles). Each one is stored once.
//! - `materials`: how a surface looks, in glTF's metallic-roughness model: base
//!   colour, metalness, roughness, normal map, occlusion, emission, each a factor
//!   and an optional texture, and whether it has see-through holes (alpha masking).
//! - `instances`: "draw this mesh here". Many instances can share one mesh, so a
//!   hundred copies of a teapot cost one copy of its vertices.
//! - `images`: decoded pictures that materials use as textures. Several materials
//!   can share one image, so each is stored (and later uploaded) once per encoding.
//!
//! Meshes, materials and images are referred to by their position in their list,
//! wrapped in `MeshId`, `MaterialId` and `ImageId`. A plain `u32` would work too,
//! but a separate type for each makes it a compile error to pass a material number
//! where a mesh number is expected.
//!
//! There are no wgpu types in this file on purpose. The raw Vulkan and DX12
//! backends planned later can then read the same scene.

use crate::math::{Mat4, Vec3};
use crate::vertex::Vertex;

/// The position of a mesh in `Scene::meshes`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeshId(pub u32);

/// The position of a material in `Scene::materials`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaterialId(pub u32);

/// The position of an image in `Scene::images`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageId(pub u32);

#[derive(Debug)]
pub struct Scene {
    pub meshes: Vec<Mesh>,
    pub materials: Vec<Material>,
    pub instances: Vec<Instance>,
    pub images: Vec<Image>,
}

/// A decoded picture: `width` x `height` pixels, row by row from the top-left corner,
/// 4 bytes per pixel (red, green, blue, alpha), as they were in the PNG or JPEG file.
/// `encoding` says what the bytes mean.
///
/// Only the full-size picture is stored. Its smaller copies (mipmaps) are made from
/// it when it is uploaded, see `mips.rs`.
#[derive(Clone, PartialEq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
    pub encoding: Encoding,
}

/// What the red, green and blue bytes of an image mean. Alpha is always linear.
///
/// glTF fixes it by the texture's use, not by the file: base colour and emissive
/// textures are sRGB, all others linear. A file used both ways becomes two `Image`s.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Encoding {
    /// Colours: the numbers follow how bright things look to us, not how much light
    /// there is. The renderer uploads them in an sRGB texture format, so the GPU turns
    /// them back into linear light when the shader reads them.
    Srgb,
    /// Data, such as roughness or a normal direction: byte / 255 is the value.
    Linear,
}

// A hand-written `Debug`, because the derived one would print every byte of the
// pixels: millions of numbers for one Sponza texture.
impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Image({}x{} {:?})",
            self.width, self.height, self.encoding
        )
    }
}

/// A shape ready to upload to the GPU: corners, and the triangles that join them.
#[derive(Debug)]
pub struct Mesh {
    pub vertices: Vec<Vertex>,
    /// Three numbers per triangle, each one an index into this mesh's own `vertices`
    /// (so they start at 0 for every mesh).
    /// `u32` instead of `u16`, because models can have more than 65,535 vertices.
    pub indices: Vec<u32>,
    pub material: MaterialId,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Material {
    /// Red, green, blue and alpha, each from 0 to 1, in linear colour (not sRGB).
    /// With a texture, each texture pixel is multiplied by this colour.
    pub base_color: [f32; 4],
    /// The picture painted on the surface, if any. Without one, the surface has the
    /// plain `base_color`. An sRGB image.
    pub base_color_texture: Option<ImageId>,
    /// From 0 (not metal) to 1 (metal). Multiplies the texture's blue channel.
    pub metallic_factor: f32,
    /// From 0 (mirror-smooth) to 1 (fully rough). Multiplies the texture's green channel.
    pub roughness_factor: f32,
    /// Green is roughness and blue is metalness; red is unused. A linear image.
    pub metallic_roughness_texture: Option<ImageId>,
    pub normal_texture: Option<NormalTexture>,
    pub occlusion_texture: Option<OcclusionTexture>,
    /// Light the surface gives off, in linear colour. An sRGB image, multiplied by
    /// `emissive_factor`.
    pub emissive_texture: Option<ImageId>,
    pub emissive_factor: [f32; 3],
    pub alpha: AlphaMode,
}

/// A tangent-space normal map: red, green and blue hold X, Y (up in the image) and Z
/// of the surface direction, each mapped from -1..1 to 0..1. A linear image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NormalTexture {
    pub image: ImageId,
    /// Scales X and Y of the sampled normal, which deepens or flattens the relief.
    pub scale: f32,
}

/// How much ambient light reaches each point, in the red channel (0 none, 1 all).
/// A linear image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OcclusionTexture {
    pub image: ImageId,
    /// Blends from no occlusion (0) to the full texture value (1).
    pub strength: f32,
}

/// Whether a material can have see-through holes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AlphaMode {
    /// Solid: alpha is ignored.
    Opaque,
    /// Pixels whose alpha (texture alpha times `base_color` alpha) is below `cutoff`
    /// are not drawn at all, which cuts leaves out of a square of texture. There is
    /// no half-transparency: a pixel is either drawn or not.
    ///
    /// Masked surfaces are drawn from both sides (no back-face culling). glTF keeps
    /// that as a separate `doubleSided` flag, but every masked material we load (the
    /// Sponza plants) is double-sided, so for now `Mask` implies it.
    Mask { cutoff: f32 },
}

impl Material {
    /// A solid material of one colour, with no texture, and glTF's defaults for the
    /// rest: fully metal and fully rough (both factors 1), no emission.
    pub fn plain(base_color: [f32; 4]) -> Material {
        Material {
            base_color,
            base_color_texture: None,
            metallic_factor: 1.0,
            roughness_factor: 1.0,
            metallic_roughness_texture: None,
            normal_texture: None,
            occlusion_texture: None,
            emissive_texture: None,
            emissive_factor: [0.0; 3],
            alpha: AlphaMode::Opaque,
        }
    }

    /// Whether the surface gives off light: glTF's emission is the factor times the
    /// texture, so a zero factor means none, with or without a texture.
    pub fn is_emissive(&self) -> bool {
        self.emissive_factor != [0.0; 3]
    }
}

/// One copy of a mesh in the world.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Instance {
    pub mesh: MeshId,
    /// Moves the mesh from its own space into the world.
    pub transform: Mat4,
}

impl Mesh {
    /// The smallest box that holds every vertex, as (min corner, max corner).
    pub fn bounds(&self) -> (Vec3, Vec3) {
        let mut min = Vec3::new(f32::MAX, f32::MAX, f32::MAX);
        let mut max = Vec3::new(f32::MIN, f32::MIN, f32::MIN);
        for v in &self.vertices {
            let p = Vec3::new(v.position[0], v.position[1], v.position[2]);
            min = min.min(p);
            max = max.max(p);
        }
        (min, max)
    }
}

impl Scene {
    /// A box that holds every instance, in world space, as (min corner, max corner).
    ///
    /// Moving every vertex of every instance would be exact but slow. Instead we move
    /// the 8 corners of each mesh's box. The result can be a bit bigger than needed
    /// (a turned box needs a bigger upright box around it), but it always holds
    /// everything, which is all the renderer needs to fit the scene in view.
    pub fn bounds(&self) -> (Vec3, Vec3) {
        let mut min = Vec3::new(f32::MAX, f32::MAX, f32::MAX);
        let mut max = Vec3::new(f32::MIN, f32::MIN, f32::MIN);
        for instance in &self.instances {
            let (lo, hi) = self.meshes[instance.mesh.0 as usize].bounds();
            // Each corner takes x, y and z from either the low or the high corner.
            for x in [lo.x, hi.x] {
                for y in [lo.y, hi.y] {
                    for z in [lo.z, hi.z] {
                        let p = instance.transform.transform_point(Vec3::new(x, y, z));
                        min = min.min(p);
                        max = max.max(p);
                    }
                }
            }
        }
        (min, max)
    }

    /// Moves the centre of the scene's box to the origin and scales it so its
    /// longest side is 3 units. Scenes come in any size and position; the renderer
    /// and the path tracer both draw them fitted this way.
    pub fn fit_transform(&self) -> Mat4 {
        let (min, max) = self.bounds();
        let center = (min + max) * 0.5;
        let size = max - min;
        let longest = size.x.max(size.y).max(size.z);
        Mat4::scale(3.0 / longest) * Mat4::translation(center * -1.0)
    }

    /// Replaces all instances with `n` x `n` copies of mesh 0, in rows on the X/Z
    /// (ground) plane, with the middle of the grid at the origin.
    ///
    /// Copies are 1.5 times the mesh's width (its size along x) apart, so they don't
    /// touch. This is a debug tool to draw many instances (`--grid N`).
    /// Panics if the scene has no meshes.
    pub fn set_grid(&mut self, n: u32) {
        let (min, max) = self.meshes[0].bounds();
        let spacing = 1.5 * (max.x - min.x);
        // With n = 3 the rows sit at -1, 0 and 1 times the spacing.
        let middle = (n - 1) as f32 / 2.0;
        self.instances.clear();
        for row in 0..n {
            for col in 0..n {
                let x = (col as f32 - middle) * spacing;
                let z = (row as f32 - middle) * spacing;
                self.instances.push(Instance {
                    mesh: MeshId(0),
                    transform: Mat4::translation(Vec3::new(x, 0.0, z)),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scene with one triangle mesh whose box goes from (-1, 0, 0) to (1, 2, 3).
    fn one_triangle_scene() -> Scene {
        let vertex = |x, y, z| Vertex {
            position: [x, y, z],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
            tangent: Vertex::NO_TANGENT,
        };
        Scene {
            meshes: vec![Mesh {
                vertices: vec![
                    vertex(-1.0, 0.0, 0.0),
                    vertex(1.0, 2.0, 0.0),
                    vertex(0.0, 0.0, 3.0),
                ],
                indices: vec![0, 1, 2],
                material: MaterialId(0),
            }],
            materials: vec![Material::plain([1.0, 1.0, 1.0, 1.0])],
            instances: vec![Instance {
                mesh: MeshId(0),
                transform: Mat4::IDENTITY,
            }],
            images: Vec::new(),
        }
    }

    #[test]
    fn scene_bounds_with_identity_is_the_mesh_box() {
        let scene = one_triangle_scene();
        assert_eq!(scene.bounds(), scene.meshes[0].bounds());
        assert_eq!(
            scene.bounds(),
            (Vec3::new(-1.0, 0.0, 0.0), Vec3::new(1.0, 2.0, 3.0))
        );
    }

    #[test]
    fn scene_bounds_cover_every_moved_instance() {
        let mut scene = one_triangle_scene();
        scene.instances.push(Instance {
            mesh: MeshId(0),
            transform: Mat4::translation(Vec3::new(10.0, 0.0, 0.0)) * Mat4::scale(2.0),
        });
        // The second copy is twice as big, then moved 10 along x:
        // its box goes from (8, 0, 0) to (12, 4, 6).
        assert_eq!(
            scene.bounds(),
            (Vec3::new(-1.0, 0.0, 0.0), Vec3::new(12.0, 4.0, 6.0))
        );
    }

    #[test]
    fn fit_transform_centres_the_box_and_makes_its_longest_side_3() {
        // The box goes from (-1, 0, 0) to (1, 2, 3): centre (0, 1, 1.5), longest side 3.
        let fit = one_triangle_scene().fit_transform();
        assert_eq!(
            fit.transform_point(Vec3::new(0.0, 1.0, 1.5)),
            Vec3::new(0.0, 0.0, 0.0)
        );
        assert_eq!(
            fit.transform_point(Vec3::new(1.0, 2.0, 3.0)),
            Vec3::new(1.0, 1.0, 1.5)
        );
    }

    #[test]
    fn grid_places_n_by_n_copies_centred_on_the_origin() {
        let mut scene = one_triangle_scene();
        scene.set_grid(3);
        assert_eq!(scene.instances.len(), 9);
        assert!(scene.instances.iter().all(|i| i.mesh == MeshId(0)));
        // The mesh is 2 wide, so copies are 3 apart, from -3 to 3 on x and z.
        assert_eq!(
            scene.instances[0].transform,
            Mat4::translation(Vec3::new(-3.0, 0.0, -3.0))
        );
        assert_eq!(
            scene.instances[8].transform,
            Mat4::translation(Vec3::new(3.0, 0.0, 3.0))
        );
    }

    #[test]
    fn grid_of_one_is_the_mesh_where_it_is() {
        let mut scene = one_triangle_scene();
        scene.set_grid(1);
        assert_eq!(scene.instances.len(), 1);
        assert_eq!(scene.instances[0].transform, Mat4::IDENTITY);
    }
}
