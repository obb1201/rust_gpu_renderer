//! The scene: everything that is drawn, kept on the CPU.
//!
//! A scene has three lists:
//! - `meshes`: shapes (corners and triangles). Each one is stored once.
//! - `materials`: how a surface looks. Today that is only a colour.
//! - `instances`: "draw this mesh here". Many instances can share one mesh, so a
//!   hundred copies of a teapot cost one copy of its vertices.
//!
//! Meshes and materials are referred to by their position in their list, wrapped
//! in `MeshId` and `MaterialId`. A plain `u32` would work too, but a separate type
//! for each makes it a compile error to pass a material number where a mesh number
//! is expected.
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

#[derive(Debug)]
pub struct Scene {
    pub meshes: Vec<Mesh>,
    pub materials: Vec<Material>,
    pub instances: Vec<Instance>,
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
    pub base_color: [f32; 4],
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
            materials: vec![Material {
                base_color: [1.0, 1.0, 1.0, 1.0],
            }],
            instances: vec![Instance {
                mesh: MeshId(0),
                transform: Mat4::IDENTITY,
            }],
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
