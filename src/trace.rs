//! A path tracer on the CPU: the ground truth the renderer is scored against, and
//! (from phase 3 PR 3.1) the ray tracer that bakes the probe volume.
//!
//! It traces the same triangles, materials, sky and sun as the GPU renderer: the
//! scene fitted with `Scene::fit_transform`, textures read bilinearly at full size,
//! and the BRDF from `brdf.rs`, which copies the shader's. So it differs from the
//! renderer only in how light travels, not in how surfaces reflect it.
//!
//! - A binned-SAH BVH over all triangles, with closest-hit and any-hit traversal.
//!   Masked materials are alpha tested on every candidate hit.
//! - The sky photo with the sun cut out, importance-sampled by pixel brightness
//!   (PBRT 4th ed., "Image infinite lights").
//! - The sun as a disc of 0.53 degrees.
//! - Paths of up to `MAX_DEPTH` bounces with next-event estimation, multiple
//!   importance sampling (Veach 1997, power heuristic) and Russian roulette. GGX is
//!   sampled through its visible normals (Heitz 2018).
//!
//! The renderer couples light to surfaces two ways, and the tracer keeps both so
//! the two stay comparable: the sun uses glTF's `1 - F(v·h)` diffuse weight and
//! energy compensation on the specular lobe ("model A"); all other light uses the
//! sky term's `1 - specular albedo` diffuse weight ("model B").

use std::f32::consts::{PI, TAU};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use crate::brdf::{self, d_ggx, schlick_weight, v_smith};
use crate::camera::Camera;
use crate::environment::{self, Environment};
use crate::math::Vec3;
use crate::parallel;
use crate::renderer::FOV_Y_DEGREES;
use crate::scene::{AlphaMode, Encoding, Image, Scene};

const ZERO: Vec3 = Vec3::new(0.0, 0.0, 0.0);
const ONE: Vec3 = Vec3::new(1.0, 1.0, 1.0);

/// The most surfaces a path visits, the camera's own hit included. The reference
/// renders of the phase 3 plan used 10.
const MAX_DEPTH: u32 = 10;

/// How far a ray starts off its surface, along the geometric normal, in scene
/// units (the fitted scene is 3 units long).
const RAY_OFFSET: f32 = 2e-5;

/// The camera's near plane, as in the renderer's projection.
const NEAR: f32 = 0.01;

/// The seed of every render. The same flags give the same image.
const SEED: u64 = 1;

/// The size of the DFG table, as `dfg_table` in environment.wgsl builds it.
const DFG_SIZE: usize = 128;
const DFG_SAMPLES: u32 = 1024;

// --- Small helpers on `Vec3`.

fn axis(v: Vec3, a: usize) -> f32 {
    match a {
        0 => v.x,
        1 => v.y,
        _ => v.z,
    }
}

fn max_part(v: Vec3) -> f32 {
    v.x.max(v.y).max(v.z)
}

fn luminance(v: Vec3) -> f32 {
    0.2126 * v.x + 0.7152 * v.y + 0.0722 * v.z
}

fn lerp(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    a + (b - a) * t
}

fn is_finite(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

fn splat(s: f32) -> Vec3 {
    Vec3::new(s, s, s)
}

/// Two directions at right angles to `n` (length 1) and to each other (Duff et al.
/// 2017, "Building an orthonormal basis, revisited").
fn basis(n: Vec3) -> (Vec3, Vec3) {
    let sign = 1f32.copysign(n.z);
    let a = -1.0 / (sign + n.z);
    let b = n.x * n.y * a;
    (
        Vec3::new(1.0 + sign * n.x * n.x * a, sign * b, -sign * n.x),
        Vec3::new(b, sign + n.y * n.y * a, -n.y),
    )
}

/// PCG32 (O'Neill 2014): a small, fast random number generator.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        let mut r = Rng(seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407));
        r.next_u32();
        r.0 = r.0.wrapping_add(seed);
        r.next_u32();
        r
    }

    fn next_u32(&mut self) -> u32 {
        let old = self.0;
        self.0 = old
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let xorshifted = (((old >> 18) ^ old) >> 27) as u32;
        xorshifted.rotate_right((old >> 59) as u32)
    }

    /// A float in [0, 1).
    pub fn next_f32(&mut self) -> f32 {
        (self.next_u32() >> 8) as f32 * (1.0 / 16_777_216.0)
    }
}

// --- The BVH.

#[derive(Clone, Copy, Debug)]
struct Tri {
    v0: Vec3,
    e1: Vec3,
    e2: Vec3,
}

#[derive(Clone, Copy)]
struct Node {
    min: Vec3,
    max: Vec3,
    /// A leaf: the first index into `order`. An inner node: the left child; the
    /// right child follows it.
    first: u32,
    /// The triangle count of a leaf, 0 for an inner node.
    count: u32,
}

/// A bounding volume hierarchy over triangles.
struct Bvh {
    nodes: Vec<Node>,
    /// Triangle indices in leaf order.
    order: Vec<u32>,
    tris: Vec<Tri>,
}

#[derive(Clone, Copy, Debug)]
struct Hit {
    t: f32,
    /// Barycentric coordinates of vertices 1 and 2.
    u: f32,
    v: f32,
    tri: u32,
    /// The ray hit the triangle's front (counter-clockwise) side.
    front: bool,
}

/// The candidate split planes per axis and node.
const BINS: usize = 16;

fn tri_bounds(t: &Tri) -> (Vec3, Vec3) {
    let (a, b, c) = (t.v0, t.v0 + t.e1, t.v0 + t.e2);
    (a.min(b).min(c), a.max(b).max(c))
}

fn surface_area(min: Vec3, max: Vec3) -> f32 {
    let d = (max - min).max(ZERO);
    2.0 * (d.x * d.y + d.y * d.z + d.z * d.x)
}

const EMPTY_MIN: Vec3 = Vec3::new(f32::MAX, f32::MAX, f32::MAX);
const EMPTY_MAX: Vec3 = Vec3::new(f32::MIN, f32::MIN, f32::MIN);

impl Bvh {
    /// Splits each node where the surface area heuristic over `BINS` bins per axis
    /// is lowest, until a split no longer pays or a leaf has at most 2 triangles.
    fn build(tris: Vec<Tri>) -> Bvh {
        let n = tris.len();
        let bounds: Vec<(Vec3, Vec3)> = tris.iter().map(tri_bounds).collect();
        let centroids: Vec<Vec3> = bounds.iter().map(|(a, b)| (*a + *b) * 0.5).collect();
        let mut order: Vec<u32> = (0..n as u32).collect();
        let mut nodes = vec![Node {
            min: ZERO,
            max: ZERO,
            first: 0,
            count: n as u32,
        }];
        let mut stack = vec![0usize];
        while let Some(ni) = stack.pop() {
            let (first, count) = (nodes[ni].first as usize, nodes[ni].count as usize);
            let (mut bmin, mut bmax, mut cmin, mut cmax) =
                (EMPTY_MIN, EMPTY_MAX, EMPTY_MIN, EMPTY_MAX);
            for &i in &order[first..first + count] {
                let i = i as usize;
                bmin = bmin.min(bounds[i].0);
                bmax = bmax.max(bounds[i].1);
                cmin = cmin.min(centroids[i]);
                cmax = cmax.max(centroids[i]);
            }
            nodes[ni].min = bmin;
            nodes[ni].max = bmax;
            if count <= 2 {
                continue;
            }
            // The cheapest split over all three axes: (cost, axis, first right bin).
            let mut best = (f32::MAX, 0usize, 0usize);
            for a in 0..3 {
                let lo = axis(cmin, a);
                let extent = axis(cmax, a) - lo;
                if extent <= 1e-12 {
                    continue;
                }
                let mut bin_min = [EMPTY_MIN; BINS];
                let mut bin_max = [EMPTY_MAX; BINS];
                let mut bin_n = [0u32; BINS];
                let scale = BINS as f32 / extent;
                for &i in &order[first..first + count] {
                    let i = i as usize;
                    let b = (((axis(centroids[i], a) - lo) * scale) as usize).min(BINS - 1);
                    bin_n[b] += 1;
                    bin_min[b] = bin_min[b].min(bounds[i].0);
                    bin_max[b] = bin_max[b].max(bounds[i].1);
                }
                let mut left_area = [0f32; BINS];
                let mut left_n = [0u32; BINS];
                let (mut mn, mut mx, mut c) = (EMPTY_MIN, EMPTY_MAX, 0);
                for b in 0..BINS - 1 {
                    mn = mn.min(bin_min[b]);
                    mx = mx.max(bin_max[b]);
                    c += bin_n[b];
                    left_area[b] = if c > 0 { surface_area(mn, mx) } else { 0.0 };
                    left_n[b] = c;
                }
                let (mut mn, mut mx, mut c) = (EMPTY_MIN, EMPTY_MAX, 0);
                for b in (1..BINS).rev() {
                    mn = mn.min(bin_min[b]);
                    mx = mx.max(bin_max[b]);
                    c += bin_n[b];
                    let right_area = if c > 0 { surface_area(mn, mx) } else { 0.0 };
                    let cost = left_area[b - 1] * left_n[b - 1] as f32 + right_area * c as f32;
                    if left_n[b - 1] > 0 && c > 0 && cost < best.0 {
                        best = (cost, a, b);
                    }
                }
            }
            let leaf_cost = surface_area(bmin, bmax) * count as f32;
            if best.0 >= leaf_cost && count <= 8 {
                continue;
            }
            let mid = if best.0 == f32::MAX {
                if count <= 8 {
                    continue;
                }
                // Every centroid is in the same place: split the list in half.
                first + count / 2
            } else {
                let (a, split_bin) = (best.1, best.2);
                let lo = axis(cmin, a);
                let scale = BINS as f32 / (axis(cmax, a) - lo);
                let (mut i, mut j) = (first, first + count);
                while i < j {
                    let c = axis(centroids[order[i] as usize], a);
                    if (((c - lo) * scale) as usize).min(BINS - 1) < split_bin {
                        i += 1;
                    } else {
                        j -= 1;
                        order.swap(i, j);
                    }
                }
                i
            };
            if mid == first || mid == first + count {
                continue;
            }
            let left = nodes.len();
            for (first, count) in [(first, mid - first), (mid, first + count - mid)] {
                nodes.push(Node {
                    min: ZERO,
                    max: ZERO,
                    first: first as u32,
                    count: count as u32,
                });
            }
            nodes[ni].first = left as u32;
            nodes[ni].count = 0;
            stack.push(left);
            stack.push(left + 1);
        }
        Bvh { nodes, order, tris }
    }

    /// Where the ray enters the node's box, or infinity if it misses it before `tmax`.
    #[inline(always)]
    fn slab(n: &Node, o: Vec3, inv: Vec3, tmax: f32) -> f32 {
        let t0 = (n.min - o) * inv;
        let t1 = (n.max - o) * inv;
        let tmin = max_part(t0.min(t1)).max(0.0);
        let tfar = t0.max(t1);
        let tfar = tfar.x.min(tfar.y).min(tfar.z).min(tmax);
        if tmin <= tfar { tmin } else { f32::INFINITY }
    }

    /// Möller-Trumbore: distance, barycentrics and front facing.
    #[inline(always)]
    fn intersect(t: &Tri, o: Vec3, d: Vec3) -> Option<(f32, f32, f32, bool)> {
        let p = d.cross(t.e2);
        let det = t.e1.dot(p);
        if det.abs() < 1e-14 {
            return None;
        }
        let inv = 1.0 / det;
        let s = o - t.v0;
        let u = s.dot(p) * inv;
        if !(0.0..=1.0).contains(&u) {
            return None;
        }
        let q = s.cross(t.e1);
        let v = d.dot(q) * inv;
        if v < 0.0 || u + v > 1.0 {
            return None;
        }
        Some((t.e2.dot(q) * inv, u, v, det > 0.0))
    }

    /// The nearest hit in (tmin, tmax) that `accept` takes.
    fn closest(
        &self,
        o: Vec3,
        d: Vec3,
        tmin: f32,
        tmax: f32,
        accept: &mut impl FnMut(&Hit) -> bool,
    ) -> Option<Hit> {
        // A scene without triangles has one empty leaf, which the loop below would
        // take for an inner node.
        if self.tris.is_empty() {
            return None;
        }
        let inv = Vec3::new(1.0 / d.x, 1.0 / d.y, 1.0 / d.z);
        let mut best: Option<Hit> = None;
        let mut tbest = tmax;
        let mut stack = [0u32; 64];
        let mut sp = 0usize;
        let mut ni = 0u32;
        if Self::slab(&self.nodes[0], o, inv, tbest) == f32::INFINITY {
            return None;
        }
        loop {
            let n = &self.nodes[ni as usize];
            if n.count > 0 {
                for k in n.first..n.first + n.count {
                    let ti = self.order[k as usize];
                    if let Some((t, u, v, front)) = Self::intersect(&self.tris[ti as usize], o, d)
                        && t > tmin
                        && t < tbest
                    {
                        let h = Hit {
                            t,
                            u,
                            v,
                            tri: ti,
                            front,
                        };
                        if accept(&h) {
                            tbest = t;
                            best = Some(h);
                        }
                    }
                }
            } else {
                let (a, b) = (n.first, n.first + 1);
                let ta = Self::slab(&self.nodes[a as usize], o, inv, tbest);
                let tb = Self::slab(&self.nodes[b as usize], o, inv, tbest);
                let (near, far, tn, tf) = if ta <= tb {
                    (a, b, ta, tb)
                } else {
                    (b, a, tb, ta)
                };
                if tn != f32::INFINITY {
                    if tf != f32::INFINITY {
                        stack[sp] = far;
                        sp += 1;
                    }
                    ni = near;
                    continue;
                }
            }
            // Pop until a node that is still nearer than the best hit.
            loop {
                if sp == 0 {
                    return best;
                }
                sp -= 1;
                ni = stack[sp];
                if Self::slab(&self.nodes[ni as usize], o, inv, tbest) != f32::INFINITY {
                    break;
                }
            }
        }
    }

    /// True when `accept` takes any hit in (tmin, tmax).
    fn any(
        &self,
        o: Vec3,
        d: Vec3,
        tmin: f32,
        tmax: f32,
        accept: &mut impl FnMut(&Hit) -> bool,
    ) -> bool {
        if self.tris.is_empty() {
            return false;
        }
        let inv = Vec3::new(1.0 / d.x, 1.0 / d.y, 1.0 / d.z);
        let mut stack = [0u32; 64];
        let mut sp = 1usize;
        while sp > 0 {
            sp -= 1;
            let n = &self.nodes[stack[sp] as usize];
            if Self::slab(n, o, inv, tmax) == f32::INFINITY {
                continue;
            }
            if n.count > 0 {
                for k in n.first..n.first + n.count {
                    let ti = self.order[k as usize];
                    if let Some((t, u, v, front)) = Self::intersect(&self.tris[ti as usize], o, d)
                        && t > tmin
                        && t < tmax
                        && accept(&Hit {
                            t,
                            u,
                            v,
                            tri: ti,
                            front,
                        })
                    {
                        return true;
                    }
                }
            } else {
                stack[sp] = n.first;
                stack[sp + 1] = n.first + 1;
                sp += 2;
            }
        }
        false
    }
}

// --- Surfaces and the BRDF.

/// What a triangle's corners carry besides their positions.
struct TriAttr {
    normal: [Vec3; 3],
    uv: [[f32; 2]; 3],
    /// xyz and the bitangent sign w, as `Vertex::tangent`.
    tangent: [[f32; 4]; 3],
    material: u32,
}

/// The fitted scene's triangles and their attributes, in scene order.
fn triangles(scene: &Scene) -> (Vec<Tri>, Vec<TriAttr>) {
    let fit = scene.fit_transform();
    let mut tris = Vec::new();
    let mut attrs = Vec::new();
    for instance in &scene.instances {
        let model = fit * instance.transform;
        let mesh = &scene.meshes[instance.mesh.0 as usize];
        let corners: Vec<(Vec3, Vec3, [f32; 2], [f32; 4])> = mesh
            .vertices
            .iter()
            .map(|v| {
                let [x, y, z, w] = v.tangent;
                let t = model.transform_vector(Vec3::new(x, y, z));
                (
                    model.transform_point(Vec3::new(v.position[0], v.position[1], v.position[2])),
                    model.transform_vector(Vec3::new(v.normal[0], v.normal[1], v.normal[2])),
                    v.uv,
                    [t.x, t.y, t.z, w],
                )
            })
            .collect();
        for &[a, b, c] in mesh.indices.as_chunks::<3>().0 {
            let [a, b, c] = [a, b, c].map(|i| corners[i as usize]);
            tris.push(Tri {
                v0: a.0,
                e1: b.0 - a.0,
                e2: c.0 - a.0,
            });
            attrs.push(TriAttr {
                normal: [a.1, b.1, c.1],
                uv: [a.2, b.2, c.2],
                tangent: [a.3, b.3, c.3],
                material: mesh.material.0,
            });
        }
    }
    (tris, attrs)
}

/// sRGB byte to linear light, for every byte value.
fn srgb_table() -> [f32; 256] {
    std::array::from_fn(|i| {
        let c = i as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    })
}

/// Reads `image` at `uv` with bilinear filtering and repeat, at full size, as linear
/// RGBA.
fn sample_image(image: &Image, uv: [f32; 2], srgb: &[f32; 256]) -> [f32; 4] {
    let (w, h) = (image.width as i32, image.height as i32);
    let fetch = |x: i32, y: i32| -> [f32; 4] {
        let i = 4 * (y.rem_euclid(h) * w + x.rem_euclid(w)) as usize;
        let p = &image.rgba8[i..i + 4];
        let alpha = p[3] as f32 / 255.0;
        match image.encoding {
            Encoding::Srgb => [
                srgb[p[0] as usize],
                srgb[p[1] as usize],
                srgb[p[2] as usize],
                alpha,
            ],
            Encoding::Linear => [
                p[0] as f32 / 255.0,
                p[1] as f32 / 255.0,
                p[2] as f32 / 255.0,
                alpha,
            ],
        }
    };
    let fx = uv[0] * w as f32 - 0.5;
    let fy = uv[1] * h as f32 - 0.5;
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = (fx - x0, fy - y0);
    let (x0, y0) = (x0 as i32, y0 as i32);
    let (a, b, c, d) = (
        fetch(x0, y0),
        fetch(x0 + 1, y0),
        fetch(x0, y0 + 1),
        fetch(x0 + 1, y0 + 1),
    );
    std::array::from_fn(|k| {
        let top = a[k] + (b[k] - a[k]) * tx;
        let bottom = c[k] + (d[k] - c[k]) * tx;
        top + (bottom - top) * ty
    })
}

/// The Smith masking term G1 for GGX, the visible-normal pdf's normaliser.
fn g1(n_dot_v: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    2.0 * n_dot_v / (n_dot_v + (a2 + (1.0 - a2) * n_dot_v * n_dot_v).sqrt())
}

/// A shading point, with everything the BRDF needs.
struct Surf {
    p: Vec3,
    /// The geometric normal on the side the ray came from.
    ng: Vec3,
    /// The shading normal (normal mapped), on the same side.
    n: Vec3,
    /// Toward where the ray came from.
    wo: Vec3,
    base: Vec3,
    metallic: f32,
    alpha: f32,
    /// Filament's energy compensation of the specular lobe.
    energy: Vec3,
    /// The share of uniform light each lobe reflects: the specular lobe with its
    /// energy compensation, and model B's diffuse layer.
    spec_albedo: Vec3,
    diff_albedo: Vec3,
    emissive: Vec3,
}

impl Surf {
    /// `dfg` is the DFG table's value at this point's N·V and roughness.
    #[allow(clippy::too_many_arguments)]
    fn new(
        p: Vec3,
        ng: Vec3,
        n: Vec3,
        wo: Vec3,
        base: Vec3,
        metallic: f32,
        roughness: f32,
        emissive: Vec3,
        (dfg1, dfg2): (f32, f32),
    ) -> Surf {
        // As `shade` in shader.wgsl.
        let f0 = lerp(splat(0.04), base, metallic);
        let energy = ONE + f0 * (1.0 / dfg2 - 1.0);
        let spec = splat(dfg1) + f0 * (dfg2 - dfg1);
        let spec_dielectric = dfg1 + (dfg2 - dfg1) * 0.04;
        Surf {
            p,
            ng,
            n,
            wo,
            base,
            metallic,
            alpha: brdf::alpha(roughness),
            energy,
            spec_albedo: spec * energy,
            diff_albedo: base * ((1.0 - metallic) * (1.0 - spec_dielectric)),
            emissive,
        }
    }

    fn n_dot_v(&self) -> f32 {
        self.n.dot(self.wo).max(1e-4)
    }

    /// The specular lobe toward `l`, with energy compensation: the shader's
    /// `sun_specular` per unit of light.
    fn spec(&self, l: Vec3) -> Vec3 {
        let n_dot_l = self.n.dot(l);
        if n_dot_l <= 0.0 {
            return ZERO;
        }
        let h = (self.wo + l).normalize();
        let fw = schlick_weight(self.wo.dot(h).max(0.0));
        let f_dielectric = 0.04 + 0.96 * fw;
        let f_metal = self.base + (ONE - self.base) * fw;
        let f = lerp(splat(f_dielectric), f_metal, self.metallic);
        let lobe = v_smith(self.n_dot_v(), n_dot_l, self.alpha)
            * d_ggx(self.n.dot(h).max(0.0), self.alpha);
        f * self.energy * lobe
    }

    /// Model A's diffuse layer (the shader's sun term): weighted by `1 - F(v·h)`.
    fn diff_a(&self, l: Vec3) -> Vec3 {
        if self.n.dot(l) <= 0.0 {
            return ZERO;
        }
        let h = (self.wo + l).normalize();
        let f_dielectric = 0.04 + 0.96 * schlick_weight(self.wo.dot(h).max(0.0));
        self.base * ((1.0 - self.metallic) * (1.0 - f_dielectric) / PI)
    }

    /// Model B's diffuse layer (the shader's sky term): weighted by `1 - specular albedo`.
    fn diff_b(&self, l: Vec3) -> Vec3 {
        if self.n.dot(l) <= 0.0 {
            return ZERO;
        }
        self.diff_albedo / PI
    }

    /// The pdf of `sample_spec`, per solid angle of `l`.
    fn pdf_spec(&self, l: Vec3) -> f32 {
        if self.n.dot(l) <= 0.0 {
            return 0.0;
        }
        let h = (self.wo + l).normalize();
        let n_dot_v = self.n_dot_v();
        g1(n_dot_v, self.alpha) * d_ggx(self.n.dot(h).max(0.0), self.alpha) / (4.0 * n_dot_v)
    }

    fn pdf_diff(&self, l: Vec3) -> f32 {
        self.n.dot(l).max(0.0) / PI
    }

    /// A direction from GGX's visible normals (Heitz 2018).
    fn sample_spec(&self, rng: &mut Rng) -> Vec3 {
        let (t, b) = basis(self.n);
        let wo = Vec3::new(
            self.wo.dot(t),
            self.wo.dot(b),
            self.wo.dot(self.n).max(1e-4),
        );
        let a = self.alpha;
        let vh = Vec3::new(a * wo.x, a * wo.y, wo.z).normalize();
        let lensq = vh.x * vh.x + vh.y * vh.y;
        let t1 = if lensq > 0.0 {
            Vec3::new(-vh.y, vh.x, 0.0) / lensq.sqrt()
        } else {
            Vec3::new(1.0, 0.0, 0.0)
        };
        let t2 = vh.cross(t1);
        let r = rng.next_f32().sqrt();
        let phi = TAU * rng.next_f32();
        let p1 = r * phi.cos();
        let s = 0.5 * (1.0 + vh.z);
        let p2 = (1.0 - s) * (1.0 - p1 * p1).max(0.0).sqrt() + s * r * phi.sin();
        let nh = t1 * p1 + t2 * p2 + vh * (1.0 - p1 * p1 - p2 * p2).max(0.0).sqrt();
        let ne = Vec3::new(a * nh.x, a * nh.y, nh.z.max(0.0)).normalize();
        let l = ne * (2.0 * wo.dot(ne)) - wo;
        t * l.x + b * l.y + self.n * l.z
    }

    /// A cosine-weighted direction.
    fn sample_diff(&self, rng: &mut Rng) -> Vec3 {
        let r = rng.next_f32().sqrt();
        let phi = TAU * rng.next_f32();
        let (t, b) = basis(self.n);
        t * (r * phi.cos()) + b * (r * phi.sin()) + self.n * (1.0 - r * r).max(0.0).sqrt()
    }

    /// The chance of sampling the specular lobe: its share of the reflected light.
    fn p_spec(&self) -> f32 {
        let s = luminance(self.spec_albedo);
        let d = luminance(self.diff_albedo);
        if s + d <= 0.0 { 0.5 } else { s / (s + d) }
    }

    /// Model B, both lobes, toward `l`: the BRDF and the pdf of `sample_b`.
    fn eval_b(&self, l: Vec3) -> (Vec3, f32) {
        let ps = self.p_spec();
        (
            self.spec(l) + self.diff_b(l),
            ps * self.pdf_spec(l) + (1.0 - ps) * self.pdf_diff(l),
        )
    }

    fn sample_b(&self, rng: &mut Rng) -> Vec3 {
        if rng.next_f32() < self.p_spec() {
            self.sample_spec(rng)
        } else {
            self.sample_diff(rng)
        }
    }
}

/// The DFG table of environment.wgsl, built on the CPU: (DFG1, DFG2) at
/// x = N·V and y = roughness, both at texel centres.
fn build_dfg() -> Vec<(f32, f32)> {
    let rows: Vec<usize> = (0..DFG_SIZE).collect();
    parallel::map(&rows, |&y| {
        let roughness = (y as f32 + 0.5) / DFG_SIZE as f32;
        (0..DFG_SIZE)
            .map(|x| brdf::dfg((x as f32 + 0.5) / DFG_SIZE as f32, roughness, DFG_SAMPLES))
            .collect::<Vec<_>>()
    })
    .concat()
}

/// A bilinear read of the DFG table with clamp to edge, as the GPU's sampler does.
fn dfg_lookup(table: &[(f32, f32)], n_dot_v: f32, roughness: f32) -> (f32, f32) {
    let last = (DFG_SIZE - 1) as f32;
    let fx = (n_dot_v * DFG_SIZE as f32 - 0.5).clamp(0.0, last);
    let fy = (roughness * DFG_SIZE as f32 - 0.5).clamp(0.0, last);
    let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(DFG_SIZE - 1), (y0 + 1).min(DFG_SIZE - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let at = |x: usize, y: usize| table[y * DFG_SIZE + x];
    let mix = |a: (f32, f32), b: (f32, f32), t: f32| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
    mix(
        mix(at(x0, y0), at(x1, y0), tx),
        mix(at(x0, y1), at(x1, y1), tx),
        ty,
    )
}

// --- The sky and the sun.

/// The sky photo as pre-exposed radiance, importance-sampled by pixel: each pixel
/// is picked with a chance proportional to its luminance times its solid angle.
struct Sky {
    width: usize,
    height: usize,
    radiance: Vec<Vec3>,
    /// The sky's turn about the vertical axis (`Environment::rotation`).
    rotation_sin: f32,
    rotation_cos: f32,
    /// The cumulative chance of each row, and of each pixel within its row.
    marginal: Vec<f32>,
    conditional: Vec<f32>,
    /// The chance of each pixel.
    pixel_chance: Vec<f32>,
    /// The solid angle of one pixel in each row.
    row_solid_angle: Vec<f32>,
    /// The photo averaged over blocks of about 5.6 degrees (`BLURRED_WIDTH` x
    /// `BLURRED_HEIGHT` pixels), for probe rays.
    blurred: Vec<Vec3>,
    blurred_width: usize,
    blurred_height: usize,
}

impl Sky {
    fn new(env: &Environment, exposure: f32) -> Sky {
        let (w, h) = (env.width as usize, env.height as usize);
        let scale = env.nits_per_unit * exposure;
        let radiance: Vec<Vec3> = env
            .rgb
            .as_chunks::<3>()
            .0
            .iter()
            .map(|&[r, g, b]| Vec3::new(r, g, b) * scale)
            .collect();
        // Row `y` spans elevations from `elevation(y)` down to `elevation(y + 1)`.
        let elevation = |row: f32| (0.5 - row / h as f32) * PI;
        let row_solid_angle: Vec<f32> = (0..h)
            .map(|y| TAU / w as f32 * (elevation(y as f32).sin() - elevation(y as f32 + 1.0).sin()))
            .collect();
        let weights: Vec<f64> = (0..w * h)
            .map(|i| (luminance(radiance[i]).max(0.0) * row_solid_angle[i / w]) as f64)
            .collect();
        let total: f64 = weights.iter().sum();
        let total = if total > 0.0 { total } else { 1.0 };
        let mut conditional = vec![0f32; w * h];
        let mut marginal = vec![0f32; h];
        let mut rows_so_far = 0f64;
        for y in 0..h {
            let row = &weights[y * w..(y + 1) * w];
            let row_total: f64 = row.iter().sum();
            let mut so_far = 0f64;
            for x in 0..w {
                so_far += row[x];
                conditional[y * w + x] = if row_total > 0.0 {
                    (so_far / row_total) as f32
                } else {
                    (x + 1) as f32 / w as f32
                };
            }
            rows_so_far += row_total;
            marginal[y] = (rows_so_far / total) as f32;
        }
        let (blurred_width, blurred_height) = (w.min(BLURRED_WIDTH), h.min(BLURRED_HEIGHT));
        let blurred = blur(
            &radiance,
            (w, h),
            &row_solid_angle,
            (blurred_width, blurred_height),
        );
        let (rotation_sin, rotation_cos) = env.rotation.to_radians().sin_cos();
        Sky {
            width: w,
            height: h,
            radiance,
            rotation_sin,
            rotation_cos,
            marginal,
            conditional,
            pixel_chance: weights.iter().map(|&wt| (wt / total) as f32).collect(),
            row_solid_angle,
            blurred,
            blurred_width,
            blurred_height,
        }
    }

    /// The photo position of direction `d`, in pixels: the photo's centre column is
    /// azimuth 0, azimuth grows to the right, and the world is turned by `rotation`
    /// (as `equirect_to_cube` in environment.wgsl).
    fn photo_coords(&self, d: Vec3) -> (f32, f32) {
        let (s, c) = (self.rotation_sin, self.rotation_cos);
        let p = Vec3::new(d.x * c + d.z * s, d.y, -d.x * s + d.z * c);
        let azimuth = p.x.atan2(-p.z);
        let elevation = p.y.clamp(-1.0, 1.0).asin();
        (
            (azimuth / TAU + 0.5) * self.width as f32,
            (0.5 - elevation / PI) * self.height as f32,
        )
    }

    fn pixel(&self, d: Vec3) -> usize {
        let (fx, fy) = self.photo_coords(d);
        let x = (fx.floor() as i64).rem_euclid(self.width as i64) as usize;
        let y = (fy.floor() as i64).clamp(0, self.height as i64 - 1) as usize;
        y * self.width + x
    }

    /// The radiance along `d`, from the pixel it falls in: what the pdf describes.
    fn radiance(&self, d: Vec3) -> Vec3 {
        self.radiance[self.pixel(d)]
    }

    /// The radiance along `d` from the blurred photo, read bilinearly: what one of
    /// a probe's `probes::RAYS` rays stands for, a cone of about 0.05 sr. A ray that
    /// read single pixels would now and then hit the bright ring around the cut-out
    /// sun (up to 2.8e7 nits) and make its probe ten times too bright.
    fn radiance_blurred(&self, d: Vec3) -> Vec3 {
        let (fx, fy) = self.photo_coords(d);
        let fx = fx * self.blurred_width as f32 / self.width as f32 - 0.5;
        let fy = fy * self.blurred_height as f32 / self.height as f32 - 0.5;
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = (fx - x0, fy - y0);
        let at = |x: i64, y: i64| {
            let x = x.rem_euclid(self.blurred_width as i64) as usize;
            let y = y.clamp(0, self.blurred_height as i64 - 1) as usize;
            self.blurred[y * self.blurred_width + x]
        };
        let (x0, y0) = (x0 as i64, y0 as i64);
        lerp(
            lerp(at(x0, y0), at(x0 + 1, y0), tx),
            lerp(at(x0, y0 + 1), at(x0 + 1, y0 + 1), tx),
            ty,
        )
    }

    /// The radiance along `d`, read bilinearly, for what the camera sees directly.
    fn radiance_smooth(&self, d: Vec3) -> Vec3 {
        let (fx, fy) = self.photo_coords(d);
        let (fx, fy) = (fx - 0.5, fy - 0.5);
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = (fx - x0, fy - y0);
        let at = |x: i64, y: i64| {
            let x = x.rem_euclid(self.width as i64) as usize;
            let y = y.clamp(0, self.height as i64 - 1) as usize;
            self.radiance[y * self.width + x]
        };
        let (x0, y0) = (x0 as i64, y0 as i64);
        lerp(
            lerp(at(x0, y0), at(x0 + 1, y0), tx),
            lerp(at(x0, y0 + 1), at(x0 + 1, y0 + 1), tx),
            ty,
        )
    }

    /// The pdf of `sample` per solid angle of `d`.
    fn pdf(&self, d: Vec3) -> f32 {
        let i = self.pixel(d);
        self.pixel_chance[i] / self.row_solid_angle[i / self.width]
    }

    /// A direction picked by brightness, and its pdf per solid angle.
    fn sample(&self, rng: &mut Rng) -> (Vec3, f32) {
        let u = rng.next_f32();
        let y = self
            .marginal
            .partition_point(|&c| c <= u)
            .min(self.height - 1);
        let row = &self.conditional[y * self.width..(y + 1) * self.width];
        let u = rng.next_f32();
        let x = row.partition_point(|&c| c <= u).min(self.width - 1);
        // Uniform in solid angle within the pixel: even in azimuth and in sin(elevation).
        let azimuth = ((x as f32 + rng.next_f32()) / self.width as f32 - 0.5) * TAU;
        let top = ((0.5 - y as f32 / self.height as f32) * PI).sin();
        let bottom = ((0.5 - (y + 1) as f32 / self.height as f32) * PI).sin();
        let sin_el = bottom + (top - bottom) * rng.next_f32();
        let cos_el = (1.0 - sin_el * sin_el).max(0.0).sqrt();
        let p = Vec3::new(cos_el * azimuth.sin(), sin_el, -cos_el * azimuth.cos());
        let (s, c) = (self.rotation_sin, self.rotation_cos);
        let d = Vec3::new(p.x * c - p.z * s, p.y, p.x * s + p.z * c);
        let i = y * self.width + x;
        (d, self.pixel_chance[i] / self.row_solid_angle[y])
    }
}

/// The size of the blurred sky probe rays read: 5.6 degree pixels, about the width
/// of one ray's share of the sphere.
const BLURRED_WIDTH: usize = 64;
const BLURRED_HEIGHT: usize = 32;

/// `radiance` (`width` x `height`, rows of `row_solid_angle` each) averaged over
/// blocks into `blurred_width` x `blurred_height` pixels, each pixel weighted by its
/// solid angle.
fn blur(
    radiance: &[Vec3],
    (width, height): (usize, usize),
    row_solid_angle: &[f32],
    (blurred_width, blurred_height): (usize, usize),
) -> Vec<Vec3> {
    let block = |i: usize, n: usize, of: usize| i * n / of..(i + 1) * n / of;
    let mut out = Vec::with_capacity(blurred_width * blurred_height);
    for by in 0..blurred_height {
        for bx in 0..blurred_width {
            let (mut sum, mut total) = (ZERO, 0f32);
            for y in block(by, height, blurred_height) {
                for x in block(bx, width, blurred_width) {
                    sum += radiance[y * width + x] * row_solid_angle[y];
                    total += row_solid_angle[y];
                }
            }
            out.push(sum / total);
        }
    }
    out
}

/// The sun, pre-exposed.
struct SunLight {
    direction: Vec3,
    /// Colour times illuminance.
    irradiance: Vec3,
    /// The cosine of the disc's angular radius.
    cos_radius: f32,
    /// What the camera sees when it looks into the disc, as the sky pass draws it.
    disc: Vec3,
}

impl SunLight {
    /// A direction inside the disc, uniform in solid angle.
    fn sample_disc(&self, rng: &mut Rng) -> Vec3 {
        let cos_t = 1.0 - rng.next_f32() * (1.0 - self.cos_radius);
        let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
        let phi = TAU * rng.next_f32();
        let (t, b) = basis(self.direction);
        t * (sin_t * phi.cos()) + b * (sin_t * phi.sin()) + self.direction * cos_t
    }
}

// --- The world and the renderer.

/// A rendered image, pre-exposed linear RGB, row by row from the top.
pub struct Render {
    /// All light, as well as the tracer knows it.
    pub full: Vec<Vec3>,
    /// The light model of the renderer ("emul"): the sun without its disc's
    /// penumbra, the sky without visibility and no bounced light. For diagnosis:
    /// it differs from a `--capture` only by integration (texture filtering, SH9,
    /// split sum, the shadow map).
    pub emul: Vec<Vec3>,
}

/// What a probe ray finds (`World::probe_hit`).
pub struct ProbeHit {
    /// How far the ray went: infinity where it escapes.
    pub distance: f32,
    /// It hit the back of a solid (not masked) triangle, as a ray from inside a wall
    /// does.
    pub back_face: bool,
    /// The light arriving along the ray that does not come from the probes: the sky
    /// where it escapes, else the hit surface's emission and the sun it reflects.
    pub direct: Vec3,
    /// The front face it hit, which also reflects the probes' light.
    pub bounce: Option<Bounce>,
}

/// A surface a probe ray hit.
pub struct Bounce {
    pub point: Vec3,
    /// The shading normal, on the side the ray came from.
    pub normal: Vec3,
    /// The share of light from all around that it reflects, both lobes (model B):
    /// what it reflects of the probes' irradiance.
    pub albedo: Vec3,
}

/// The scene ready for tracing: its triangles in a BVH, its materials, the sky and
/// the sun, all in pre-exposed units.
pub struct World<'a> {
    scene: &'a Scene,
    bvh: Bvh,
    attrs: Vec<TriAttr>,
    srgb: [f32; 256],
    sky: Sky,
    sun: Option<SunLight>,
    dfg: Vec<(f32, f32)>,
}

/// The camera's position and axes, and how far its view spreads.
struct View {
    position: Vec3,
    forward: Vec3,
    right: Vec3,
    up: Vec3,
    tan_half_fov: f32,
}

impl View {
    /// Built like `Mat4::look_at` and the renderer's projection.
    fn new(camera: &Camera) -> View {
        let forward = camera.forward();
        let right = forward.cross(Vec3::new(0.0, 1.0, 0.0)).normalize();
        View {
            position: camera.position,
            forward,
            right,
            up: right.cross(forward),
            tan_half_fov: (FOV_Y_DEGREES.to_radians() / 2.0).tan(),
        }
    }
}

impl<'a> World<'a> {
    /// Loads `scene` (fitted as the renderer fits it) and the sky `env` with its sun,
    /// all light multiplied by `exposure`.
    pub fn new(scene: &'a Scene, env: &Environment, exposure: f32) -> World<'a> {
        let start = Instant::now();
        let (tris, attrs) = triangles(scene);
        let count = tris.len();
        let bvh = Bvh::build(tris);
        let bvh_ms = start.elapsed().as_secs_f64() * 1000.0;
        let sun = env.sun.map(|s| {
            let color = Vec3::new(s.color[0], s.color[1], s.color[2]);
            let disc = (environment::sun_disc_radiance(s.illuminance) * exposure)
                .min(environment::SUN_DISC_MAX);
            SunLight {
                direction: s.direction,
                irradiance: color * (s.illuminance * exposure),
                cos_radius: environment::sun_disc_cos_radius(),
                disc: color * disc,
            }
        });
        let world = World {
            scene,
            bvh,
            attrs,
            srgb: srgb_table(),
            sky: Sky::new(env, exposure),
            sun,
            dfg: build_dfg(),
        };
        println!(
            "Path tracer: {count} triangles, BVH of {} nodes in {bvh_ms:.0} ms, ready in {:.0} ms",
            world.bvh.nodes.len(),
            start.elapsed().as_secs_f64() * 1000.0
        );
        world
    }

    fn uv_at(&self, h: &Hit) -> [f32; 2] {
        let a = &self.attrs[h.tri as usize];
        let w = 1.0 - h.u - h.v;
        std::array::from_fn(|k| w * a.uv[0][k] + h.u * a.uv[1][k] + h.v * a.uv[2][k])
    }

    /// Whether a ray stops at hit `h`: masked materials are alpha tested; solid
    /// ones are always hit, except from behind by camera rays (`cull_back`), as the
    /// renderer culls their back faces.
    fn accept(&self, h: &Hit, cull_back: bool) -> bool {
        let m = &self.scene.materials[self.attrs[h.tri as usize].material as usize];
        match m.alpha {
            AlphaMode::Opaque => h.front || !cull_back,
            AlphaMode::Mask { cutoff } => {
                let texture_alpha = m.base_color_texture.map_or(1.0, |t| {
                    sample_image(&self.scene.images[t.0 as usize], self.uv_at(h), &self.srgb)[3]
                });
                texture_alpha * m.base_color[3] >= cutoff
            }
        }
    }

    fn trace(&self, o: Vec3, d: Vec3, tmin: f32, camera_ray: bool) -> Option<Hit> {
        self.bvh.closest(o, d, tmin, f32::INFINITY, &mut |h| {
            self.accept(h, camera_ray)
        })
    }

    /// True when nothing blocks the way from `s` toward `l`.
    fn visible(&self, s: &Surf, l: Vec3) -> bool {
        if s.ng.dot(l) <= 0.0 {
            return false;
        }
        let o = s.p + s.ng * RAY_OFFSET;
        !self
            .bvh
            .any(o, l, 0.0, f32::INFINITY, &mut |h| self.accept(h, false))
    }

    /// The shading point where the ray from `o` along `d` hits `h`: `shading_normal`
    /// and the material reads of shader.wgsl.
    fn surface(&self, o: Vec3, d: Vec3, h: &Hit) -> Surf {
        let a = &self.attrs[h.tri as usize];
        let m = &self.scene.materials[a.material as usize];
        let tri = &self.bvh.tris[h.tri as usize];
        let w = 1.0 - h.u - h.v;
        let uv = self.uv_at(h);
        let read = |image: Option<crate::scene::ImageId>| {
            image.map_or([1.0; 4], |i| {
                sample_image(&self.scene.images[i.0 as usize], uv, &self.srgb)
            })
        };
        let bc = read(m.base_color_texture);
        let base = Vec3::new(
            bc[0] * m.base_color[0],
            bc[1] * m.base_color[1],
            bc[2] * m.base_color[2],
        );
        let mr = read(m.metallic_roughness_texture);
        let metallic = (m.metallic_factor * mr[2]).clamp(0.0, 1.0);
        let roughness = (m.roughness_factor * mr[1]).clamp(0.0, 1.0);

        let normal_scale = m.normal_texture.map_or(0.0, |t| t.scale);
        let nm = read(m.normal_texture.map(|t| t.image));
        let bend = Vec3::new(
            (nm[0] * 2.0 - 1.0) * normal_scale,
            (nm[1] * 2.0 - 1.0) * normal_scale,
            (nm[2] * 2.0 - 1.0).max(0.01),
        )
        .normalize();
        let n_interp = (a.normal[0] * w + a.normal[1] * h.u + a.normal[2] * h.v).normalize();
        let tw = |k: usize| w * a.tangent[0][k] + h.u * a.tangent[1][k] + h.v * a.tangent[2][k];
        let t_in = Vec3::new(tw(0), tw(1), tw(2));
        let t_raw = t_in - n_interp * n_interp.dot(t_in);
        let t_len = t_raw.length();
        let mut n = if t_len < 1e-6 {
            n_interp
        } else {
            let t = t_raw / t_len;
            let b = n_interp.cross(t) * tw(3);
            (t * bend.x + b * bend.y + n_interp * bend.z).normalize()
        };
        let mut ng = tri.e1.cross(tri.e2).normalize();
        if !h.front {
            n = -n;
            ng = -ng;
        }
        let wo = -d;
        // A bent normal can face away from the viewer; tilt it back a little.
        let nv = n.dot(wo);
        if nv < 0.01 {
            n = (n + wo * (0.01 - nv)).normalize();
        }
        let em = read(m.emissive_texture);
        let [er, eg, eb] = m.emissive_factor;
        let emissive = Vec3::new(em[0] * er, em[1] * eg, em[2] * eb);
        let dfg = dfg_lookup(&self.dfg, n.dot(wo).max(1e-4), roughness);
        Surf::new(
            o + d * h.t,
            ng,
            n,
            wo,
            base,
            metallic,
            roughness,
            emissive,
            dfg,
        )
    }

    /// Sky light through one lobe at `s`, with MIS between sky and lobe sampling:
    /// (with visibility, without).
    fn sky_lobe(&self, s: &Surf, specular: bool, rng: &mut Rng) -> (Vec3, Vec3) {
        let f = |l: Vec3| if specular { s.spec(l) } else { s.diff_b(l) };
        let pdf_lobe = |l: Vec3| {
            if specular {
                s.pdf_spec(l)
            } else {
                s.pdf_diff(l)
            }
        };
        let (mut visible, mut unoccluded) = (ZERO, ZERO);
        let (l, pdf_sky) = self.sky.sample(rng);
        let cos = s.n.dot(l);
        if cos > 0.0 && pdf_sky > 0.0 {
            let pl = pdf_lobe(l);
            let weight = pdf_sky * pdf_sky / (pdf_sky * pdf_sky + pl * pl);
            let c = self.sky.radiance(l) * f(l) * (cos * weight / pdf_sky);
            unoccluded += c;
            if self.visible(s, l) {
                visible += c;
            }
        }
        let l = if specular {
            s.sample_spec(rng)
        } else {
            s.sample_diff(rng)
        };
        let cos = s.n.dot(l);
        let pl = pdf_lobe(l);
        if cos > 0.0 && pl > 0.0 {
            let ps = self.sky.pdf(l);
            let weight = pl * pl / (pl * pl + ps * ps);
            let c = self.sky.radiance(l) * f(l) * (cos * weight / pl);
            unoccluded += c;
            if self.visible(s, l) {
                visible += c;
            }
        }
        (visible, unoccluded)
    }

    /// The radiance that leaves `s` toward `s.wo`: its emission, the sun and the sky
    /// at every vertex of one path of up to `MAX_DEPTH` surfaces.
    fn path(&self, mut s: Surf, rng: &mut Rng) -> Vec3 {
        let mut out = ZERO;
        let mut throughput = ONE;
        let mut depth = 1;
        loop {
            out += throughput * s.emissive;
            if let Some(sun) = &self.sun {
                let l = sun.sample_disc(rng);
                let cos = s.n.dot(l);
                if cos > 0.0 && self.visible(&s, l) {
                    out += throughput * (s.diff_a(l) + s.spec(l)) * sun.irradiance * cos;
                }
            }
            let (l, pdf_sky) = self.sky.sample(rng);
            let cos = s.n.dot(l);
            if cos > 0.0 && pdf_sky > 0.0 {
                let (f, pb) = s.eval_b(l);
                if max_part(f) > 0.0 && self.visible(&s, l) {
                    let weight = pdf_sky * pdf_sky / (pdf_sky * pdf_sky + pb * pb);
                    out += throughput * self.sky.radiance(l) * f * (cos * weight / pdf_sky);
                }
            }
            if depth >= MAX_DEPTH {
                return out;
            }
            let l = s.sample_b(rng);
            let cos = s.n.dot(l);
            if cos <= 0.0 || s.ng.dot(l) <= 0.0 {
                return out;
            }
            let (f, pb) = s.eval_b(l);
            if pb <= 0.0 {
                return out;
            }
            throughput = throughput * f * (cos / pb);
            if !is_finite(throughput) || max_part(throughput) <= 0.0 {
                return out;
            }
            let o = s.p + s.ng * RAY_OFFSET;
            match self.trace(o, l, 0.0, false) {
                None => {
                    let ps = self.sky.pdf(l);
                    let weight = pb * pb / (pb * pb + ps * ps);
                    return out + throughput * self.sky.radiance(l) * weight;
                }
                Some(h) => s = self.surface(o, l, &h),
            }
            depth += 1;
            if depth > 3 {
                let q = max_part(throughput).clamp(0.05, 0.95);
                if rng.next_f32() > q {
                    return out;
                }
                throughput = throughput / q;
            }
        }
    }

    /// What a probe ray from `origin` along `d` (length 1) finds, for the probe bake
    /// (probes.rs): where it escapes, the blurred sky without the sun (the shader adds
    /// the sun itself); on a front face, the light that leaves it toward the probe
    /// from its emission and the sun (one sample of the disc), plus what the bake
    /// needs to add the light it reflects from the probes; on the back of a solid
    /// triangle (inside a wall), nothing.
    pub fn probe_hit(&self, origin: Vec3, d: Vec3, rng: &mut Rng) -> ProbeHit {
        let Some(hit) = self.trace(origin, d, 0.0, false) else {
            return ProbeHit {
                distance: f32::INFINITY,
                back_face: false,
                direct: self.sky.radiance_blurred(d),
                bounce: None,
            };
        };
        let material = &self.scene.materials[self.attrs[hit.tri as usize].material as usize];
        if !hit.front && material.alpha == AlphaMode::Opaque {
            return ProbeHit {
                distance: hit.t,
                back_face: true,
                direct: ZERO,
                bounce: None,
            };
        }
        let s = self.surface(origin, d, &hit);
        let mut direct = s.emissive;
        if let Some(sun) = &self.sun {
            let l = sun.sample_disc(rng);
            let cos = s.n.dot(l);
            if cos > 0.0 && self.visible(&s, l) {
                direct += (s.diff_a(l) + s.spec(l)) * sun.irradiance * cos;
            }
        }
        let albedo = s.diff_albedo + s.spec_albedo;
        // A rare NaN (a degenerate triangle) would spoil the probe.
        let finite = is_finite(direct) && is_finite(albedo) && is_finite(s.n);
        ProbeHit {
            distance: hit.t,
            back_face: false,
            direct: if finite { direct } else { ZERO },
            bounce: finite.then_some(Bounce {
                point: s.p,
                normal: s.n,
                albedo,
            }),
        }
    }

    /// One camera sample through pixel (`px`, `py`): (full, emul).
    fn sample(
        &self,
        view: &View,
        size: (u32, u32),
        px: u32,
        py: u32,
        rng: &mut Rng,
    ) -> (Vec3, Vec3) {
        let (w, h) = size;
        let aspect = w as f32 / h as f32;
        let sx = ((px as f32 + rng.next_f32()) / w as f32) * 2.0 - 1.0;
        let sy = 1.0 - ((py as f32 + rng.next_f32()) / h as f32) * 2.0;
        let d = (view.forward
            + view.right * (sx * view.tan_half_fov * aspect)
            + view.up * (sy * view.tan_half_fov))
            .normalize();
        let tmin = NEAR / d.dot(view.forward);
        let Some(hit) = self.trace(view.position, d, tmin, true) else {
            let mut c = self.sky.radiance_smooth(d);
            if let Some(sun) = &self.sun
                && d.dot(sun.direction) >= sun.cos_radius
            {
                c += sun.disc;
            }
            return (c, c);
        };
        let s = self.surface(view.position, d, &hit);
        let (mut full, mut emul) = (s.emissive, s.emissive);
        if let Some(sun) = &self.sun {
            let l = sun.direction;
            let cos = s.n.dot(l);
            if cos > 0.0 && self.visible(&s, l) {
                emul += (s.diff_a(l) + s.spec(l)) * sun.irradiance * cos;
            }
            let l = sun.sample_disc(rng);
            let cos = s.n.dot(l);
            if cos > 0.0 && self.visible(&s, l) {
                full += (s.diff_a(l) + s.spec(l)) * sun.irradiance * cos;
            }
        }
        if max_part(s.diff_albedo) > 0.0 {
            let (visible, unoccluded) = self.sky_lobe(&s, false, rng);
            full += visible;
            emul += unoccluded;
        }
        let (visible, unoccluded) = self.sky_lobe(&s, true, rng);
        full += visible;
        emul += unoccluded;
        // Bounced light: only paths that hit something, since a path that escapes
        // is the direct sky above.
        let l = s.sample_b(rng);
        let cos = s.n.dot(l);
        if cos <= 0.0 || s.ng.dot(l) <= 0.0 {
            return (full, emul);
        }
        let (f, pb) = s.eval_b(l);
        if pb <= 0.0 {
            return (full, emul);
        }
        let o = s.p + s.ng * RAY_OFFSET;
        if let Some(h2) = self.trace(o, l, 0.0, false) {
            let bounced = self.path(self.surface(o, l, &h2), rng);
            full += f * (cos / pb) * bounced;
        }
        (full, emul)
    }

    /// Renders `width` x `height` pixels seen from `camera`, `spp` samples per pixel
    /// (each a jittered ray, so pixels are box filtered), on all cores. Prints its
    /// progress.
    pub fn render(&self, camera: &Camera, width: u32, height: u32, spp: u32) -> Render {
        let view = View::new(camera);
        let start = Instant::now();
        let done = AtomicUsize::new(0);
        let rows: Vec<u32> = (0..height).collect();
        let rendered = parallel::map(&rows, |&y| {
            let row: Vec<(Vec3, Vec3)> = (0..width)
                .map(|x| {
                    let pixel =
                        (u64::from(y) << 32 | u64::from(x)).wrapping_mul(0x9E3779B97F4A7C15);
                    let mut rng = Rng::new(SEED ^ pixel);
                    let (mut full, mut emul) = (ZERO, ZERO);
                    for _ in 0..spp {
                        let (f, e) = self.sample(&view, (width, height), x, y, &mut rng);
                        // A rare NaN (a degenerate triangle) would spoil the pixel.
                        if is_finite(f) {
                            full += f;
                        }
                        if is_finite(e) {
                            emul += e;
                        }
                    }
                    (full / spp as f32, emul / spp as f32)
                })
                .collect();
            let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
            if finished.is_multiple_of((height as usize).div_ceil(10)) {
                println!(
                    "Reference: {finished}/{height} rows after {:.1} s",
                    start.elapsed().as_secs_f64()
                );
            }
            row
        });
        println!(
            "Reference: {width}x{height}, {spp} samples per pixel, rendered in {:.1} s",
            start.elapsed().as_secs_f64()
        );
        let (full, emul) = rendered.into_iter().flatten().unzip();
        Render { full, emul }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn load(name: &str) -> Scene {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(name);
        crate::gltf::load(&path).unwrap()
    }

    /// The nearest hit and whether any hit exists, by testing every triangle.
    fn brute_force(
        tris: &[Tri],
        o: Vec3,
        d: Vec3,
        tmax: f32,
        accept: &impl Fn(u32) -> bool,
    ) -> (Option<(f32, u32)>, bool) {
        let mut best: Option<(f32, u32)> = None;
        for (i, t) in tris.iter().enumerate() {
            if let Some((t, ..)) = Bvh::intersect(t, o, d)
                && t > 0.0
                && t < tmax
                && accept(i as u32)
                && best.is_none_or(|(bt, _)| t < bt)
            {
                best = Some((t, i as u32));
            }
        }
        (best, best.is_some())
    }

    fn random_unit(rng: &mut Rng) -> Vec3 {
        let z = 1.0 - 2.0 * rng.next_f32();
        let r = (1.0 - z * z).max(0.0).sqrt();
        let phi = TAU * rng.next_f32();
        Vec3::new(r * phi.cos(), r * phi.sin(), z)
    }

    /// Random rays, half aimed at a random triangle so most of them hit something,
    /// with and without a filter that rejects every third triangle.
    fn check_against_brute_force(scene: &Scene, rays: usize) {
        let (tris, _) = triangles(scene);
        let bvh = Bvh::build(tris.clone());
        let mut rng = Rng::new(7);
        let mut hits = 0;
        for k in 0..rays {
            let o = Vec3::new(
                3.0 * rng.next_f32() - 1.5,
                3.0 * rng.next_f32() - 1.5,
                3.0 * rng.next_f32() - 1.5,
            );
            let d = if k % 2 == 0 {
                let t = &tris[(rng.next_u32() as usize) % tris.len()];
                (t.v0 + t.e1 * 0.3 + t.e2 * 0.3 - o).normalize()
            } else {
                random_unit(&mut rng)
            };
            let tmax = if k % 3 == 0 { 1.0 } else { f32::INFINITY };
            for filtered in [false, true] {
                let keep = |tri: u32| !filtered || !tri.is_multiple_of(3);
                let (want, want_any) = brute_force(&tris, o, d, tmax, &keep);
                let got = bvh.closest(o, d, 0.0, tmax, &mut |h| keep(h.tri));
                let got_any = bvh.any(o, d, 0.0, tmax, &mut |h| keep(h.tri));
                assert_eq!(got_any, want_any, "ray {k}");
                match (got, want) {
                    (None, None) => {}
                    (Some(g), Some((t, _))) => {
                        hits += 1;
                        // Ties on a shared edge may pick either triangle.
                        assert!(
                            (g.t - t).abs() <= 1e-6 * t.max(1.0),
                            "ray {k}: {} vs {t}",
                            g.t
                        );
                    }
                    _ => panic!("ray {k}: bvh {got:?}, brute force {want:?}"),
                }
            }
        }
        assert!(hits > rays / 2, "only {hits} hits");
    }

    #[test]
    fn bvh_hits_match_brute_force_on_two_triangles() {
        check_against_brute_force(&load("two_triangles.gltf"), 400);
    }

    #[test]
    fn bvh_hits_match_brute_force_on_the_sphere_grid() {
        let scene = load("spheres.gltf");
        let (tris, _) = triangles(&scene);
        assert!(tris.len() > 40_000, "{} triangles", tris.len());
        assert!(Bvh::build(tris).nodes.len() > 1000);
        check_against_brute_force(&scene, 200);
    }

    /// A 64x32 sky: a gradient from the zenith down, plus brighter patches.
    fn test_sky(rotation: f32, hot: Option<(usize, f32)>) -> Sky {
        let (w, h) = (64, 32);
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let v = 1.0 + (h - y) as f32 / h as f32 + if x % 9 == 0 { 3.0 } else { 0.0 };
                rgb.extend([v, v * 0.8, v * 1.2]);
            }
        }
        if let Some((i, value)) = hot {
            rgb[3 * i..3 * i + 3].copy_from_slice(&[value; 3]);
        }
        let env = Environment {
            width: w as u32,
            height: h as u32,
            rgb,
            nits_per_unit: 1.0,
            rotation,
            sun: None,
            sh: [[0.0; 3]; 9],
        };
        Sky::new(&env, 1.0)
    }

    #[test]
    fn sky_pdf_integrates_to_one_over_the_sphere() {
        let sky = test_sky(30.0, None);
        // Stratified Monte Carlo: one jittered direction per cell of equal solid
        // angle (even in z and azimuth).
        let (nz, nphi) = (512, 1024);
        let mut rng = Rng::new(3);
        let mut sum = 0f64;
        for i in 0..nz {
            for j in 0..nphi {
                let z = 1.0 - 2.0 * (i as f32 + rng.next_f32()) / nz as f32;
                let phi = TAU * (j as f32 + rng.next_f32()) / nphi as f32;
                let r = (1.0 - z * z).max(0.0).sqrt();
                sum += sky.pdf(Vec3::new(r * phi.cos(), z, r * phi.sin())) as f64;
            }
        }
        let integral = sum * 4.0 * std::f64::consts::PI / (nz * nphi) as f64;
        assert!((integral - 1.0).abs() < 0.01, "{integral}");
    }

    #[test]
    fn sky_samples_report_the_pdf_of_their_direction() {
        let sky = test_sky(-75.0, None);
        let mut rng = Rng::new(5);
        let mut different = 0;
        for _ in 0..10_000 {
            let (d, pdf) = sky.sample(&mut rng);
            assert!((d.length() - 1.0).abs() < 1e-5);
            if (pdf - sky.pdf(d)).abs() > 1e-4 * pdf {
                different += 1;
            }
        }
        // A direction right on a pixel edge may round into the neighbour.
        assert!(different <= 10, "{different} of 10000 samples");
    }

    // A one-pixel sky is one bin over the whole sphere, so its samples must spread
    // evenly over the sphere: mean direction 0, and each axis squared 1/3.
    #[test]
    fn a_uniform_sky_samples_the_sphere_evenly() {
        let sky = Sky::new(&Environment::uniform(5.0), 1.0);
        let mut rng = Rng::new(17);
        let n = 100_000;
        let (mut mean, mut squares) = (ZERO, ZERO);
        for _ in 0..n {
            let (d, pdf) = sky.sample(&mut rng);
            assert!((pdf - 1.0 / (4.0 * PI)).abs() < 1e-6, "{pdf}");
            mean += d / n as f32;
            squares += d * d / n as f32;
        }
        assert!(mean.length() < 0.01, "{mean:?}");
        assert!((squares - splat(1.0 / 3.0)).length() < 0.01, "{squares:?}");
    }

    #[test]
    fn a_hot_pixel_sky_puts_the_samples_on_that_pixel() {
        let hot = 20 * 64 + 41;
        let sky = test_sky(30.0, Some((hot, 1e7)));
        let mut rng = Rng::new(11);
        let on_hot = (0..10_000)
            .filter(|_| sky.pixel(sky.sample(&mut rng).0) == hot)
            .count();
        assert!(on_hot >= 9_900, "{on_hot} of 10000");
    }

    // Probe rays read the blurred sky: it must keep the photo's power (each block's
    // mean times the block's solid angle) and leave a constant sky as it is.
    #[test]
    fn the_blurred_sky_keeps_the_power_of_each_block() {
        let (w, h) = (8, 4);
        let rows = [0.1, 0.3, 0.3, 0.1];
        let mut radiance = vec![splat(1.0); w * h];
        let out = blur(&radiance, (w, h), &rows, (2, 2));
        assert!(out.iter().all(|&c| (c - splat(1.0)).length() < 1e-6));

        radiance[w + 5] = splat(1000.0);
        let out = blur(&radiance, (w, h), &rows, (2, 2));
        let power =
            |pixels: &[Vec3], x: std::ops::Range<usize>, y: std::ops::Range<usize>| -> f32 {
                y.flat_map(|y| x.clone().map(move |x| (x, y)))
                    .map(|(x, y)| pixels[y * w + x].x * rows[y])
                    .sum()
            };
        // The hot pixel's block (x 4 to 7, y 0 and 1) has 4 pixels in each row.
        let block_solid_angle = 4.0 * (rows[0] + rows[1]);
        let want = power(&radiance, 4..8, 0..2);
        assert!((out[1].x * block_solid_angle - want).abs() < 1e-3 * want);
        assert!((out[0] - splat(1.0)).length() < 1e-6);
        assert!((out[2] - splat(1.0)).length() < 1e-6);
    }

    /// The reflected share of uniform white light, by sampling the surface's lobes:
    /// the mean of `f cos / pdf`.
    fn sampled_albedo(s: &Surf, samples: u32) -> Vec3 {
        let mut rng = Rng::new(13);
        let mut sum = ZERO;
        for _ in 0..samples {
            let l = s.sample_b(&mut rng);
            let cos = s.n.dot(l);
            let (f, pdf) = s.eval_b(l);
            if cos > 0.0 && pdf > 0.0 {
                sum += f * (cos / pdf);
            }
        }
        sum / samples as f32
    }

    // The tracer reflects light with brdf.rs's functions, the copy of the shader's.
    // Sampling them must give back what the shader's sky term reflects under a
    // uniform sky (the split sum, which brdf.rs checks against a furnace):
    // `spec_albedo + diff_albedo`. This catches a pdf that does not match its
    // sampler.
    #[test]
    fn sampling_the_brdf_gives_the_split_sum_albedo() {
        let n = Vec3::new(0.0, 0.0, 1.0);
        for n_dot_v in [0.3f32, 0.7, 1.0] {
            for roughness in [0.25, 0.5, 1.0] {
                for (base, metallic) in [
                    (Vec3::new(0.8, 0.6, 0.4), 0.0),
                    (Vec3::new(0.9, 0.7, 0.3), 1.0),
                ] {
                    let wo = Vec3::new((1.0 - n_dot_v * n_dot_v).sqrt(), 0.0, n_dot_v);
                    let dfg = brdf::dfg(n_dot_v, roughness, 4096);
                    let s = Surf::new(ZERO, n, n, wo, base, metallic, roughness, ZERO, dfg);
                    let got = sampled_albedo(&s, 200_000);
                    let want = s.spec_albedo + s.diff_albedo;
                    for (g, w) in [(got.x, want.x), (got.y, want.y), (got.z, want.z)] {
                        assert!(
                            (g - w).abs() <= 0.01 * w,
                            "N·V {n_dot_v}, roughness {roughness}, metallic {metallic}: {g} vs {w}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_dfg_lookup_reads_texel_centres_exactly() {
        let table: Vec<(f32, f32)> = (0..DFG_SIZE * DFG_SIZE).map(|i| (i as f32, 0.0)).collect();
        let at = |x: usize, y: usize| {
            dfg_lookup(
                &table,
                (x as f32 + 0.5) / DFG_SIZE as f32,
                (y as f32 + 0.5) / DFG_SIZE as f32,
            )
            .0
        };
        assert_eq!(at(3, 5), (5 * DFG_SIZE + 3) as f32);
        assert_eq!(at(127, 0), 127.0);
    }

    #[test]
    fn the_view_matches_the_camera() {
        let camera = Camera::new(Vec3::new(1.0, 2.0, 3.0), 0.4, -0.2);
        let view = View::new(&camera);
        assert!((view.forward - camera.forward()).length() < 1e-6);
        assert!((view.right - camera.right()).length() < 1e-6);
        assert!(view.up.y > 0.0 && view.up.dot(view.forward).abs() < 1e-6);
    }
}
