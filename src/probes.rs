//! The irradiance probe volume: light baked at load at points on a grid, for the
//! shader's diffuse sky and bounce light (phase 3).
//!
//! A probe is a point that records the light arriving from every direction. The
//! bake (`bake`) traces `RAYS` rays from each probe with the path tracer
//! (`trace::World::probe_hit`). Where a ray escapes it sees the sky. Where it hits a
//! surface it sees the light leaving that surface: its emission and the sun it
//! reflects, plus the light it reflects from the probes around it (DDGI's
//! multi-bounce, Majercik et al. 2019). That last part is found by iteration: the
//! first estimate has no bounced light, and each of `PASSES` passes looks up the
//! light at every ray's hit in the previous estimate, which adds one more bounce. A
//! smooth lookup of thousands of rays' worth of light replaces 3.2's one random path
//! per ray, so the probes are much less noisy for the same time (phase 3 plan,
//! 3.2b). Each probe keeps:
//! - that light projected onto 9 spherical harmonics (`Sh9`, as the sky's), which
//!   gives its irradiance in any direction, and
//! - DDGI's depth moments: for `DEPTH_TEXELS` x `DEPTH_TEXELS` directions on an
//!   octahedral map, the mean and mean squared distance to the nearest surface,
//!   which tell the shader whether a probe can see the point it lights, so light
//!   does not leak through walls.
//!
//! A probe with more than `BACK_FACE_LIMIT` of its rays on back faces sits inside a
//! wall, and is marked inactive and left dark.
//!
//! The GPU part (`ProbeTextures`) uploads two texture atlases in DDGI's layout,
//! so the probes can later be updated on the GPU (operator decision 2): per probe
//! one octahedral tile of irradiance (`IRRADIANCE_TEXELS` square plus a one-texel
//! border) and one of depth moments (`DEPTH_TEXELS` plus a border). The border
//! repeats the texels across each edge of the octahedral map, so one bilinear
//! fetch per probe and atlas reads a smooth value in any direction. Layer `z` of
//! each 2D array holds the probes with grid index `z`. The shader reads the
//! irradiance tile instead of evaluating the 9 coefficients: 2 fetches per probe
//! instead of the prototype's 8, see `IRRADIANCE_TEXELS`.

use std::f32::consts::{PI, TAU};
use std::sync::Mutex;
use std::time::Instant;

use wgpu::util::DeviceExt;

use crate::environment::{self, Environment, Sh9};
use crate::math::Vec3;
use crate::parallel;
use crate::scene::Scene;
use crate::trace::{Bounce, Rng, World};

/// Rays per probe. A ray now costs about a third of 3.2's random path, so the bake
/// affords more of them in the same time; the noise that is left comes mostly from
/// which surfaces the rays happen to see (phase 3 plan, 3.2b).
pub const RAYS: u32 = 640;

/// Bounce passes. Each adds one bounce of light; in Sponza's arcade a capture after
/// 6 passes differs from one after 16 by mean FLIP 0.0016 (auto-exposed).
const PASSES: u32 = 6;

/// The default distance between neighbouring probes, in scene units (the fitted
/// scene is 3 units long, so 0.1 is about 1 m in Sponza). 0.05 cost 8 times the bake
/// for 0.01 to 0.03 FLIP (phase 3 plan).
pub const DEFAULT_SPACING: f32 = 0.1;

/// The range `--probe-spacing` takes. At 0.05, Sponza has 61x27x38 probes and bakes
/// in 11.5 s; each halving costs about 8 times the time and memory.
pub const SPACING_RANGE: std::ops::RangeInclusive<f32> = 0.05..=3.0;

/// The interior size of a probe's irradiance tile. The octahedral map bends along
/// its axes and diagonals, so bilinear reads err most there. For a sky lit mostly
/// from one side (the test `atlas_reads_back_the_sh_irradiance`), the mean error
/// against the 9 coefficients is 2.6% of the peak with DDGI's 6 x 6 tile and 1.6%
/// with 8 x 8 (worst 13.5% and 7.6%). The shader fetches once per probe either way.
pub const IRRADIANCE_TEXELS: u32 = 8;

/// The interior size of a probe's depth moment tile, as the prototype's.
pub const DEPTH_TEXELS: u32 = 16;

/// The share of back-face hits above which a probe is inside a wall.
const BACK_FACE_LIMIT: f32 = 0.25;

/// Distances in the depth moments are clamped to this many probe spacings: past
/// the neighbouring probes only "far away" matters (as in the prototype).
const MAX_DISTANCE_SPACINGS: f32 = 1.5;

/// The seed of every bake. The same scene, sky and grid give the same probes.
const SEED: u64 = 1;

/// Which light the shader takes its diffuse sky light from (`--probes`), and what
/// scales its sky reflection: nothing with `Off`, the probes' share of the open
/// sky's light otherwise.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ProbeMode {
    /// No probes and no bake: the sky's SH9 light, unoccluded.
    Off,
    /// The 8 probes around a point, by trilinear weights only.
    Plain,
    /// The 8 probes, weighted by DDGI's backface and visibility terms.
    Ddgi,
}

impl ProbeMode {
    pub fn parse(text: &str) -> Option<ProbeMode> {
        match text {
            "off" => Some(ProbeMode::Off),
            "plain" => Some(ProbeMode::Plain),
            "ddgi" => Some(ProbeMode::Ddgi),
            _ => None,
        }
    }

    /// The number the shader's `probes.mode` holds.
    fn as_u32(self) -> u32 {
        match self {
            ProbeMode::Off => 0,
            ProbeMode::Plain => 1,
            ProbeMode::Ddgi => 2,
        }
    }
}

/// What the renderer is told about the probes.
#[derive(Clone, Copy)]
pub struct ProbeSetup<'a> {
    /// The baked probes, `None` with `--probes off`.
    pub volume: Option<&'a ProbeVolume>,
    pub mode: ProbeMode,
    /// `--probes-debug`: draw each surface's diffuse sky and bounce light, from the
    /// probes (or the SH9 sky with `--probes off`), instead of the frame.
    pub debug: bool,
}

/// Where the probes sit: `counts` probes along x, y and z, `spacing` apart, the
/// first at `origin`. Probe `(x, y, z)` has index `x + nx * (y + ny * z)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProbeGrid {
    pub origin: Vec3,
    pub spacing: f32,
    pub counts: [u32; 3],
}

impl ProbeGrid {
    /// A grid from `min` that reaches at least `max` on every axis.
    pub fn over(min: Vec3, max: Vec3, spacing: f32) -> ProbeGrid {
        let count = |lo: f32, hi: f32| ((hi - lo) / spacing).ceil() as u32 + 1;
        ProbeGrid {
            origin: min,
            spacing,
            counts: [
                count(min.x, max.x),
                count(min.y, max.y),
                count(min.z, max.z),
            ],
        }
    }

    pub fn len(&self) -> usize {
        self.counts.iter().map(|&n| n as usize).product()
    }

    /// The grid index of probe `i`.
    fn index(&self, i: usize) -> [u32; 3] {
        let [nx, ny, _] = self.counts.map(|n| n as usize);
        [i % nx, (i / nx) % ny, i / (nx * ny)].map(|c| c as u32)
    }

    pub fn position(&self, i: usize) -> Vec3 {
        let [x, y, z] = self.index(i).map(|c| c as f32);
        self.origin + Vec3::new(x, y, z) * self.spacing
    }
}

/// The baked probes, in grid order.
pub struct ProbeVolume {
    pub grid: ProbeGrid,
    /// The light each probe sees, in nits, projected like `Environment::sh`.
    pub sh: Vec<Sh9>,
    /// `DEPTH_TEXELS` x `DEPTH_TEXELS` texels per probe, row by row: the mean and
    /// the mean squared distance to the surfaces seen around that texel's direction.
    pub depth: Vec<[f32; 2]>,
    /// False for probes inside walls.
    pub active: Vec<bool>,
}

impl ProbeVolume {
    pub fn active_count(&self) -> usize {
        self.active.iter().filter(|&&a| a).count()
    }

    /// Irradiance / π of probe `i` toward normal `n`, in nits, at least 0: what a
    /// white Lambert surface there reflects.
    pub fn irradiance(&self, i: usize, n: Vec3) -> [f32; 3] {
        let c = environment::irradiance_coefficients(&self.sh[i]);
        environment::eval_irradiance(&c, n).map(|e| e.max(0.0))
    }

    /// The depth moments of probe `i` toward `d`, read bilinearly across the edges
    /// of the octahedral tile, as the shader reads the bordered atlas.
    fn depth_toward(&self, i: usize, d: Vec3) -> [f32; 2] {
        let n = DEPTH_TEXELS as i32;
        let per_probe = (n * n) as usize;
        let tile = &self.depth[i * per_probe..(i + 1) * per_probe];
        let [u, v] = oct_encode(d);
        let fx = u * n as f32 - 0.5;
        let fy = v * n as f32 - 0.5;
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = (fx - x0, fy - y0);
        let at = |x: i32, y: i32| {
            let (x, y) = wrap_texel(x, y, n);
            tile[y * n as usize + x]
        };
        let (x0, y0) = (x0 as i32, y0 as i32);
        std::array::from_fn(|c| {
            let top = at(x0, y0)[c] + (at(x0 + 1, y0)[c] - at(x0, y0)[c]) * tx;
            let bottom = at(x0, y0 + 1)[c] + (at(x0 + 1, y0 + 1)[c] - at(x0, y0 + 1)[c]) * tx;
            top + (bottom - top) * ty
        })
    }

    /// The probes that light point `p` with normal `n`, seen along `v`, weighted as
    /// `probe_irradiance` in shader.wgsl weighs them in DDGI mode.
    fn lookup(&self, p: Vec3, n: Vec3, v: Vec3) -> Lookup {
        let grid = &self.grid;
        let q = p + (n * 0.2 + v * 0.8) * (0.3 * grid.spacing);
        let g = (q - grid.origin) / grid.spacing;
        let g = [g.x, g.y, g.z];
        let cell: [i32; 3] = std::array::from_fn(|k| g[k].floor() as i32);
        let [nx, ny, _] = grid.counts.map(|n| n as usize);
        let mut weights = [0f32; 8];
        for (corner, weight) in weights.iter_mut().enumerate() {
            let c: [i32; 3] = std::array::from_fn(|k| cell[k] + (corner as i32 >> k & 1));
            if (0..3).any(|k| c[k] < 0 || c[k] >= grid.counts[k] as i32) {
                continue;
            }
            let i = c[0] as usize + nx * (c[1] as usize + ny * c[2] as usize);
            if !self.active[i] {
                continue;
            }
            let mut w: f32 = (0..3)
                .map(|k| {
                    let t = g[k] - cell[k] as f32;
                    if corner >> k & 1 == 1 { t } else { 1.0 - t }
                })
                .product();
            let probe =
                grid.origin + Vec3::new(c[0] as f32, c[1] as f32, c[2] as f32) * grid.spacing;
            let facing = ((probe - p).normalize().dot(n) + 1.0) * 0.5;
            let mut visibility = facing * facing + 0.2;
            let to_point = q - probe;
            let r = to_point.length();
            let [mean, square] = self.depth_toward(i, to_point / r.max(1e-6));
            if r > mean {
                let variance = (square - mean * mean).abs();
                let chebyshev = variance / (variance + (r - mean) * (r - mean));
                visibility *= (chebyshev * chebyshev * chebyshev).max(0.05);
            }
            w *= visibility.max(1e-6);
            if w < 0.2 {
                w *= w * w / 0.04;
            }
            *weight = w;
        }
        let total: f32 = weights.iter().sum();
        Lookup {
            cell: cell.map(|c| c as i16),
            weights: weights.map(|w| {
                if total > 0.0 {
                    to_unorm16(w / total)
                } else {
                    0
                }
            }),
        }
    }

    /// Irradiance / π toward `n` where `lookup` was made, from `coefs`, each probe's
    /// `irradiance_coefficients`.
    fn light(&self, lookup: &Lookup, coefs: &[Sh9], n: Vec3) -> Vec3 {
        let [nx, ny, _] = self.grid.counts.map(|n| n as usize);
        let [x, y, z] = lookup.cell.map(isize::from);
        let mut c = [[0f32; 3]; 9];
        for (corner, &w) in lookup.weights.iter().enumerate() {
            if w == 0 {
                continue;
            }
            // Only corners inside the grid have weight.
            let at = [
                x + (corner & 1) as isize,
                y + (corner >> 1 & 1) as isize,
                z + (corner >> 2 & 1) as isize,
            ];
            let i = at[0] as usize + nx * (at[1] as usize + ny * at[2] as usize);
            let w = from_unorm16(w);
            for (a, b) in c.iter_mut().zip(&coefs[i]) {
                a[0] += b[0] * w;
                a[1] += b[1] * w;
                a[2] += b[2] * w;
            }
        }
        let [r, g, b] = environment::eval_irradiance(&c, n).map(|e| e.max(0.0));
        Vec3::new(r, g, b)
    }
}

/// Which probes light a point: the low corner of its grid cell and the weights of
/// the cell's 8 corners (corner `k` is `k & 1`, `k >> 1 & 1`, `k >> 2 & 1` along x,
/// y, z), normalised to sum to 1, as 16-bit fractions. Corners outside the grid or
/// inside walls weigh 0.
#[derive(Clone, Copy)]
struct Lookup {
    cell: [i16; 3],
    weights: [u16; 8],
}

/// A probe ray's hit as the bounce passes read it: direction and normal on the
/// octahedral map and the albedo (0 to `ALBEDO_RANGE`), all as 16-bit fractions,
/// and its `Lookup`. 36 bytes; Sponza has about 3.8 million.
struct PackedBounce {
    direction: [u16; 2],
    normal: [u16; 2],
    albedo: [u16; 3],
    lookup: Lookup,
}

/// The largest albedo `PackedBounce` holds. A white surface's two lobes reflect a
/// little more than 1 with the energy compensation.
const ALBEDO_RANGE: f32 = 2.0;

impl PackedBounce {
    fn new(d: Vec3, b: &Bounce, lookup: Lookup) -> PackedBounce {
        let albedo = [b.albedo.x, b.albedo.y, b.albedo.z];
        PackedBounce {
            direction: oct_encode(d).map(to_unorm16),
            normal: oct_encode(b.normal).map(to_unorm16),
            albedo: albedo.map(|a| to_unorm16(a / ALBEDO_RANGE)),
            lookup,
        }
    }

    /// (direction, normal, albedo, lookup).
    fn unpack(&self) -> (Vec3, Vec3, Vec3, Lookup) {
        let [r, g, b] = self.albedo.map(|a| from_unorm16(a) * ALBEDO_RANGE);
        (
            oct_decode(self.direction.map(from_unorm16)),
            oct_decode(self.normal.map(from_unorm16)),
            Vec3::new(r, g, b),
            self.lookup,
        )
    }
}

/// `x` from 0 to 1 as a 16-bit fraction, rounded to nearest.
fn to_unorm16(x: f32) -> u16 {
    (x.clamp(0.0, 1.0) * 65535.0).round() as u16
}

fn from_unorm16(x: u16) -> f32 {
    f32::from(x) / 65535.0
}

/// Bakes the probes of `grid` in `world` on all cores, `RAYS` rays each.
pub fn bake(world: &World, grid: ProbeGrid) -> ProbeVolume {
    bake_with(world, grid, SEED, PASSES)
}

/// `bake` with any seed and number of bounce passes, for tests.
fn bake_with(world: &World, grid: ProbeGrid, seed: u64, passes: u32) -> ProbeVolume {
    let probes: Vec<usize> = (0..grid.len()).collect();
    let traced = parallel::map(&probes, |&i| trace_probe(world, grid, seed, i));
    let mut volume = ProbeVolume {
        grid,
        sh: traced.iter().map(|t| t.direct).collect(),
        depth: traced
            .iter()
            .flat_map(|t| t.depth.iter().copied())
            .collect(),
        active: traced.iter().map(|t| t.active).collect(),
    };
    // The probes that light each hit depend only on the depth moments, so they are
    // found once; each pass then only reads the light of the last. Each probe's
    // traced hits are freed as soon as they are packed, so the two copies (over a
    // gigabyte each at spacing 0.05) are not held at once.
    let traced: Vec<Mutex<Vec<(Vec3, Bounce)>>> =
        traced.into_iter().map(|t| Mutex::new(t.bounces)).collect();
    let bounces: Vec<Vec<PackedBounce>> = parallel::map(&probes, |&i| {
        let hits = std::mem::take(&mut *traced[i].lock().unwrap());
        hits.iter()
            .map(|(d, b)| PackedBounce::new(*d, b, volume.lookup(b.point, b.normal, -*d)))
            .collect()
    });
    drop(traced);
    let weight = 4.0 * PI / RAYS as f32;
    let direct = volume.sh.clone();
    for _ in 0..passes {
        let coefs: Vec<Sh9> = volume
            .sh
            .iter()
            .map(environment::irradiance_coefficients)
            .collect();
        volume.sh = parallel::map(&probes, |&i| {
            let mut sh = direct[i];
            for bounce in &bounces[i] {
                let (d, normal, albedo, lookup) = bounce.unpack();
                let e = volume.light(&lookup, &coefs, normal);
                add_light(
                    &mut sh,
                    d,
                    Vec3::new(albedo.x * e.x, albedo.y * e.y, albedo.z * e.z) * weight,
                );
            }
            sh
        });
    }
    volume
}

/// Bakes the probes of `scene` lit by `env` for the renderer, `spacing` apart over
/// the fitted scene box, and prints the `Probes:` line. Its time includes building
/// the path tracer (the `Path tracer:` line), all of which delays the first frame.
pub fn bake_scene(scene: &Scene, env: &Environment, spacing: f32) -> ProbeVolume {
    let start = Instant::now();
    // In nits: the shader pre-exposes the probes' light each frame, like the sky's.
    let world = World::new(scene, env, 1.0);
    let fit = scene.fit_transform();
    let (min, max) = scene.bounds();
    let grid = ProbeGrid::over(fit.transform_point(min), fit.transform_point(max), spacing);
    let volume = bake(&world, grid);
    let [nx, ny, nz] = volume.grid.counts;
    println!(
        "Probes: {nx}x{ny}x{nz}, {} active, {RAYS} rays, baked in {:.0} ms",
        volume.active_count(),
        start.elapsed().as_secs_f64() * 1000.0
    );
    volume
}

/// One probe's rays, before the bounce passes.
struct TracedProbe {
    /// The light the rays found that does not come from the probes, as SH9.
    direct: Sh9,
    /// Each front face hit, with the ray's direction.
    bounces: Vec<(Vec3, Bounce)>,
    depth: Vec<[f32; 2]>,
    active: bool,
}

/// Adds `light` arriving from direction `d` to `sh`.
fn add_light(sh: &mut Sh9, d: Vec3, light: Vec3) {
    for (c, b) in sh.iter_mut().zip(environment::sh_basis(d)) {
        c[0] += light.x * b;
        c[1] += light.y * b;
        c[2] += light.z * b;
    }
}

/// Traces probe `i`'s rays. A probe found inside a wall stops early, dark.
fn trace_probe(world: &World, grid: ProbeGrid, seed: u64, i: usize) -> TracedProbe {
    let p = grid.position(i);
    let mut rng = Rng::new(seed ^ (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    // A Fibonacci sphere: even directions, turned by a random angle per probe so
    // neighbouring probes do not miss the same thin objects.
    let turn = rng.next_f32() * TAU;
    let golden_angle = PI * (3.0 - 5f32.sqrt());
    let max_distance = MAX_DISTANCE_SPACINGS * grid.spacing;
    let weight = 4.0 * PI / RAYS as f32;
    let max_back_faces = (BACK_FACE_LIMIT * RAYS as f32) as u32;
    let mut direct = [[0f32; 3]; 9];
    let mut back_faces = 0;
    let mut rays = Vec::with_capacity(RAYS as usize);
    let mut bounces = Vec::new();
    for k in 0..RAYS {
        let y = 1.0 - (k as f32 + 0.5) / RAYS as f32 * 2.0;
        let r = (1.0 - y * y).max(0.0).sqrt();
        let phi = k as f32 * golden_angle + turn;
        let d = Vec3::new(r * phi.cos(), y, r * phi.sin());
        let hit = world.probe_hit(p, d, &mut rng);
        if hit.back_face {
            back_faces += 1;
            if back_faces > max_back_faces {
                return TracedProbe {
                    direct: [[0.0; 3]; 9],
                    bounces: Vec::new(),
                    depth: vec![[0.0; 2]; (DEPTH_TEXELS * DEPTH_TEXELS) as usize],
                    active: false,
                };
            }
        }
        add_light(&mut direct, d, hit.direct * weight);
        rays.push((d, hit.distance.min(max_distance)));
        if let Some(bounce) = hit.bounce {
            bounces.push((d, bounce));
        }
    }
    let depth = (0..DEPTH_TEXELS * DEPTH_TEXELS)
        .map(|t| {
            let dir = texel_direction(t % DEPTH_TEXELS, t / DEPTH_TEXELS, DEPTH_TEXELS);
            // DDGI's cos^50 lobe around the texel's direction (x^50 = x^32 x^16 x^2).
            let (mut mean, mut square, mut total) = (0f32, 0f32, 0f32);
            for &(d, distance) in &rays {
                let x = dir.dot(d).max(0.0);
                let x2 = x * x;
                let x16 = (x2 * x2) * (x2 * x2);
                let w = x16 * x16 * x16 * x2;
                mean += w * distance;
                square += w * distance * distance;
                total += w;
            }
            if total > 0.0 {
                [mean / total, square / total]
            } else {
                [0.0, 0.0]
            }
        })
        .collect();
    TracedProbe {
        direct,
        bounces,
        depth,
        active: true,
    }
}

// --- The octahedral map: the sphere folded onto a square (as in DDGI).

/// Direction `d` (length 1) to the square, both coordinates 0 to 1. The upper half
/// (z >= 0) fills the inner diamond, the lower half folds out to the corners.
/// `probe_oct` in shader.wgsl is a copy; the bake packs directions with it.
fn oct_encode(d: Vec3) -> [f32; 2] {
    let l1 = d.x.abs() + d.y.abs() + d.z.abs();
    let (x, y) = (d.x / l1, d.y / l1);
    let (x, y) = if d.z < 0.0 {
        ((1.0 - y.abs()) * sign(x), (1.0 - x.abs()) * sign(y))
    } else {
        (x, y)
    };
    [x * 0.5 + 0.5, y * 0.5 + 0.5]
}

/// The inverse of `oct_encode`.
fn oct_decode([u, v]: [f32; 2]) -> Vec3 {
    let (x, y) = (u * 2.0 - 1.0, v * 2.0 - 1.0);
    let z = 1.0 - x.abs() - y.abs();
    let (x, y) = if z < 0.0 {
        ((1.0 - y.abs()) * sign(x), (1.0 - x.abs()) * sign(y))
    } else {
        (x, y)
    };
    Vec3::new(x, y, z).normalize()
}

/// 1 for 0 and above, as the shader's `select` (WGSL's `sign(0)` is 0).
fn sign(x: f32) -> f32 {
    if x >= 0.0 { 1.0 } else { -1.0 }
}

/// The direction at the centre of texel (`x`, `y`) of an `n` x `n` octahedral tile.
fn texel_direction(x: u32, y: u32, n: u32) -> Vec3 {
    oct_decode([(x as f32 + 0.5) / n as f32, (y as f32 + 0.5) / n as f32])
}

/// The interior texel that border texel (`x`, `y`) repeats, for `x` and `y` from -1
/// to `n`. Across an edge of the octahedral map the sphere continues mirrored: past
/// the left or right edge the rows run backwards, past the top or bottom edge the
/// columns do, and a corner meets the opposite corner.
fn wrap_texel(x: i32, y: i32, n: i32) -> (usize, usize) {
    let (mut x, mut y) = (x, y);
    if x < 0 || x >= n {
        x = x.clamp(0, n - 1);
        y = n - 1 - y;
    }
    if y < 0 || y >= n {
        y = y.clamp(0, n - 1);
        x = n - 1 - x;
    }
    (x as usize, y as usize)
}

/// One probe's tile with its border: `(n + 2)` x `(n + 2)` values, row by row, from
/// `n` x `n` interior values.
fn bordered<T: Copy>(interior: &[T], n: u32) -> Vec<T> {
    let n = n as i32;
    (-1..=n)
        .flat_map(|y| (-1..=n).map(move |x| (x, y)))
        .map(|(x, y)| {
            let (ix, iy) = wrap_texel(x, y, n);
            interior[iy * n as usize + ix]
        })
        .collect()
}

/// The texels of a 2D array atlas: layer `z` holds the `nx` x `ny` tiles of the
/// probes with grid index `z`, each `tile` texels square, made by `texels(probe)`.
fn atlas<T: Copy + Default>(
    grid: &ProbeGrid,
    tile: u32,
    texels: impl Fn(usize) -> Vec<T>,
) -> Vec<T> {
    let [nx, ny, nz] = grid.counts.map(|n| n as usize);
    let tile = tile as usize;
    let (width, height) = (nx * tile, ny * tile);
    let mut out = vec![T::default(); width * height * nz];
    for i in 0..grid.len() {
        let [x, y, z] = grid.index(i).map(|c| c as usize);
        for (k, value) in texels(i).into_iter().enumerate() {
            let (tx, ty) = (k % tile, k / tile);
            out[z * width * height + (y * tile + ty) * width + x * tile + tx] = value;
        }
    }
    out
}

/// The irradiance atlas: per texel irradiance / π in nits and, in alpha, 1 for an
/// active probe and 0 for one inside a wall.
fn irradiance_atlas(volume: &ProbeVolume) -> Vec<[f32; 4]> {
    let n = IRRADIANCE_TEXELS;
    atlas(&volume.grid, n + 2, |i| {
        let alpha = if volume.active[i] { 1.0 } else { 0.0 };
        let interior: Vec<[f32; 4]> = (0..n * n)
            .map(|t| {
                let [r, g, b] = volume.irradiance(i, texel_direction(t % n, t / n, n));
                [r, g, b, alpha]
            })
            .collect();
        bordered(&interior, n)
    })
}

/// The depth moment atlas.
fn depth_atlas(volume: &ProbeVolume) -> Vec<[f32; 2]> {
    let n = DEPTH_TEXELS;
    let per_probe = (n * n) as usize;
    atlas(&volume.grid, n + 2, |i| {
        bordered(&volume.depth[i * per_probe..(i + 1) * per_probe], n)
    })
}

/// The nearest half float to `x`, rounding ties to even, saturated at the largest
/// finite half (65,504) instead of becoming infinite.
pub(crate) fn f32_to_f16(x: f32) -> u16 {
    let sign = ((x.to_bits() >> 16) & 0x8000) as u16;
    let a = x.abs();
    if a.is_nan() {
        return sign | 0x7e00;
    }
    if a >= 65_520.0 {
        return sign | 0x7bff;
    }
    // Below the smallest normal half, 2^-14: subnormals count steps of 2^-24.
    if a < 6.103_515_6e-5 {
        return sign | (a * 16_777_216.0).round() as u16;
    }
    let bits = a.to_bits();
    let exponent = (bits >> 23) as i32 - 127 + 15;
    let mantissa = bits & 0x7f_ffff;
    let mut h = ((exponent as u32) << 10) | (mantissa >> 13);
    let rest = mantissa & 0x1fff;
    // A carry out of the mantissa moves into the exponent, which is right.
    if rest > 0x1000 || (rest == 0x1000 && h & 1 == 1) {
        h += 1;
    }
    sign | h as u16
}

// --- The GPU part.

/// What the shader's `probes` uniform holds. Must match `Probes` in shader.wgsl:
/// 48 bytes.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ProbeParams {
    origin: [f32; 3],
    spacing: f32,
    counts: [u32; 3],
    /// `ProbeMode::as_u32`: 0 off, 1 plain, 2 DDGI.
    mode: u32,
    /// 1 / the size in texels of one layer of each atlas.
    irradiance_texel: [f32; 2],
    depth_texel: [f32; 2],
}

const _: () = assert!(size_of::<ProbeParams>() == 48);

/// The probes on the GPU: the uniform and the two atlases, which bind group 0
/// holds at bindings 5 to 7. With `--probes off` the atlases are 1 x 1 and the
/// mode is 0.
pub struct ProbeTextures {
    pub params: wgpu::Buffer,
    pub irradiance: wgpu::TextureView,
    pub depth: wgpu::TextureView,
}

impl ProbeTextures {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        volume: Option<&ProbeVolume>,
        mode: ProbeMode,
    ) -> ProbeTextures {
        let (grid, irradiance, depth) = match volume {
            Some(v) => (v.grid, irradiance_atlas(v), depth_atlas(v)),
            None => (
                ProbeGrid {
                    origin: Vec3::new(0.0, 0.0, 0.0),
                    spacing: 1.0,
                    counts: [1, 1, 1],
                },
                vec![[0.0; 4]],
                vec![[0.0; 2]],
            ),
        };
        let mode = if volume.is_some() {
            mode
        } else {
            ProbeMode::Off
        };
        let [nx, ny, nz] = grid.counts;
        let layer = |tile: u32| (nx * tile, ny * tile);
        let (irradiance_size, depth_size) = if volume.is_some() {
            (layer(IRRADIANCE_TEXELS + 2), layer(DEPTH_TEXELS + 2))
        } else {
            ((1, 1), (1, 1))
        };
        let upload = |label, (width, height): (u32, u32), format, halves: Vec<u16>| {
            device
                .create_texture_with_data(
                    queue,
                    &wgpu::TextureDescriptor {
                        label: Some(label),
                        size: wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: nz,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    },
                    wgpu::util::TextureDataOrder::LayerMajor,
                    bytemuck::cast_slice(&halves),
                )
                .create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2Array),
                    ..Default::default()
                })
        };
        let to_halves = |values: &[f32]| values.iter().map(|&v| f32_to_f16(v)).collect();
        let irradiance = upload(
            "probe irradiance atlas",
            irradiance_size,
            wgpu::TextureFormat::Rgba16Float,
            to_halves(irradiance.as_flattened()),
        );
        let depth = upload(
            "probe depth atlas",
            depth_size,
            wgpu::TextureFormat::Rg16Float,
            to_halves(depth.as_flattened()),
        );
        let texel = |(w, h): (u32, u32)| [1.0 / w as f32, 1.0 / h as f32];
        let params = ProbeParams {
            origin: [grid.origin.x, grid.origin.y, grid.origin.z],
            spacing: grid.spacing,
            counts: grid.counts,
            mode: mode.as_u32(),
            irradiance_texel: texel(irradiance_size),
            depth_texel: texel(depth_size),
        };
        let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("probe params"),
            contents: bytemuck::bytes_of(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        ProbeTextures {
            params,
            irradiance,
            depth,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Instance, MaterialId, Mesh, MeshId};
    use crate::vertex::Vertex;

    fn empty_scene() -> Scene {
        Scene {
            meshes: vec![],
            materials: vec![],
            instances: vec![],
            images: vec![],
        }
    }

    /// A closed cube from -1 to 1 (3 units after the fit), its triangles facing
    /// out, or in with `inward`.
    fn cube(inward: bool) -> Scene {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        for axis in 0..3 {
            for side in [-1.0f32, 1.0] {
                // The face's normal, and two directions along it whose cross product
                // is that normal.
                let mut n = [0.0; 3];
                n[axis] = side;
                let mut a = [0.0; 3];
                let mut b = [0.0; 3];
                a[(axis + 1) % 3] = 1.0;
                b[(axis + 2) % 3] = side;
                let first = vertices.len() as u32;
                for (s, t) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                    let position: [f32; 3] = std::array::from_fn(|k| n[k] + a[k] * s + b[k] * t);
                    let normal = if inward { n.map(|c| -c) } else { n };
                    vertices.push(Vertex {
                        position,
                        normal,
                        uv: [0.0; 2],
                        tangent: Vertex::NO_TANGENT,
                    });
                }
                let quad = [0, 1, 2, 0, 2, 3].map(|k| first + k);
                let quad = if inward {
                    [quad[0], quad[2], quad[1], quad[3], quad[5], quad[4]]
                } else {
                    quad
                };
                indices.extend(quad);
            }
        }
        let mut white = crate::scene::Material::plain([1.0; 4]);
        white.metallic_factor = 0.0;
        Scene {
            meshes: vec![Mesh {
                vertices,
                indices,
                material: MaterialId(0),
            }],
            materials: vec![white],
            instances: vec![Instance {
                mesh: MeshId(0),
                transform: crate::math::Mat4::IDENTITY,
            }],
            images: vec![],
        }
    }

    /// 3 x 3 x 3 probes 0.5 apart around the origin.
    fn small_grid() -> ProbeGrid {
        ProbeGrid {
            origin: Vec3::new(-0.5, -0.5, -0.5),
            spacing: 0.5,
            counts: [3, 3, 3],
        }
    }

    #[test]
    fn grid_covers_the_box_and_numbers_probes_x_first() {
        let g = ProbeGrid::over(Vec3::new(-1.5, -0.6, -1.0), Vec3::new(1.5, 0.7, 0.95), 0.1);
        assert_eq!(g.counts, [31, 14, 21]);
        assert_eq!(g.len(), 31 * 14 * 21);
        let last = g.position(g.len() - 1);
        assert!(last.x >= 1.5 - 1e-4 && last.y >= 0.7 - 1e-4 && last.z >= 0.95 - 1e-4);
        assert_eq!(g.index(1), [1, 0, 0]);
        assert_eq!(g.index(31), [0, 1, 0]);
        assert_eq!(g.index(31 * 14), [0, 0, 1]);
    }

    #[test]
    fn a_uniform_sky_without_geometry_gives_every_probe_the_skys_sh9() {
        let scene = empty_scene();
        let env = Environment::uniform(1000.0);
        let world = World::new(&scene, &env, 1.0);
        let volume = bake(&world, small_grid());
        assert_eq!(volume.active_count(), 27);
        for sh in &volume.sh {
            for (k, (got, want)) in sh.iter().zip(&env.sh).enumerate() {
                for ch in 0..3 {
                    // Band 0 of a constant is exact for any even set of rays; the
                    // other bands of a Fibonacci sphere are near 0.
                    assert!(
                        (got[ch] - want[ch]).abs() <= 1e-3 * env.sh[0][0],
                        "coefficient {k}: {} vs {}",
                        got[ch],
                        want[ch]
                    );
                }
            }
        }
        // Every texel of the depth moments sees the sky: the clamped distance.
        let far = MAX_DISTANCE_SPACINGS * 0.5;
        for m in &volume.depth {
            assert!((m[0] - far).abs() < 1e-4 && (m[1] - far * far).abs() < 1e-4);
        }
    }

    #[test]
    fn a_closed_box_gives_zero_sky() {
        // Triangles facing in: the probes inside see their fronts, lit by nothing.
        let scene = cube(true);
        let env = Environment::uniform(1000.0);
        let world = World::new(&scene, &env, 1.0);
        let volume = bake(&world, small_grid());
        assert_eq!(volume.active_count(), 27);
        for sh in &volume.sh {
            assert!(sh.iter().flatten().all(|&c| c == 0.0), "{sh:?}");
        }
    }

    #[test]
    fn a_probe_inside_a_wall_is_inactive() {
        // Triangles facing out: from inside every ray hits a back face, as from inside
        // a solid wall. The same probes with the box turned inside out are active.
        let env = Environment::uniform(1000.0);
        let solid = cube(false);
        let world = World::new(&solid, &env, 1.0);
        let volume = bake(&world, small_grid());
        assert_eq!(volume.active_count(), 0);
        // And they stay dark: no sky leaks in through the bounce passes.
        assert!(volume.sh.iter().flatten().flatten().all(|&c| c == 0.0));
    }

    /// A white floor (y = -1) facing up and a white wall (x = -1) facing +x, both
    /// 2 x 2: 3 units after the fit, from -1.5 to 1.5.
    fn white_corner() -> Scene {
        let mut scene = cube(true);
        // The inward cube's faces come in the order -x, +x, -y, +y, -z, +z, 6 indices
        // each; keep the -x wall and the -y floor.
        let indices = &scene.meshes[0].indices;
        scene.meshes[0].indices = [&indices[0..6], &indices[12..18]].concat();
        scene
    }

    /// The worst share by which a probe's irradiance toward any of the 6 axes misses
    /// the sky's, over the active probes.
    fn worst_sky_error(volume: &ProbeVolume, env: &Environment) -> f32 {
        let sky = environment::irradiance_coefficients(&env.sh);
        let axes = [
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, -1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(0.0, 0.0, -1.0),
        ];
        let mut worst = 0f32;
        for i in (0..volume.grid.len()).filter(|&i| volume.active[i]) {
            for n in axes {
                let want = environment::eval_irradiance(&sky, n)[1];
                worst = worst.max((volume.irradiance(i, n)[1] / want - 1.0).abs());
            }
        }
        worst
    }

    #[test]
    fn bounce_light_converges_to_the_sky_in_a_white_furnace() {
        // Under a uniform sky, white surfaces send back the sky's own radiance once
        // every bounce is counted, so the probes must see the sky in every
        // direction: the floor and the wall below and beside them included.
        let scene = white_corner();
        let env = Environment::uniform(1000.0);
        let world = World::new(&scene, &env, 1.0);
        // Over the whole scene, as `bake_scene` puts them: a hit outside the grid
        // would find no probes to light it.
        let grid = ProbeGrid {
            origin: Vec3::new(-1.4, -1.4, -1.4),
            spacing: 0.4,
            counts: [8, 8, 8],
        };
        let errors: Vec<f32> = [0, 1, PASSES]
            .iter()
            .map(|&passes| worst_sky_error(&bake_with(&world, grid, SEED, passes), &env))
            .collect();
        // Without bounces the floor and wall are black, so looking at them misses
        // most of the sky; each pass brings more of it back.
        assert!(
            errors[0] > 0.5 && errors[1] < errors[0] && errors[2] < errors[1] && errors[2] < 0.01,
            "worst error after 0, 1 and {PASSES} passes: {errors:?}"
        );
    }

    #[test]
    fn the_bake_weighs_probes_as_the_shader_does() {
        // The bake looks up the light at each ray's hit as the shader lights a
        // pixel: its own copy of the DDGI weights must agree with the test's copy of
        // `probe_irradiance`, which `the_shader_weights_probes_as_the_cpu_copy` holds
        // to the shader. Light that is positive everywhere, since the atlas clamps
        // each probe and the bake clamps the blend.
        let mut rng = Rng::new(21);
        let mut volume = random_volume(&mut rng);
        for sh in &mut volume.sh {
            *sh = std::array::from_fn(|k| {
                let scale = if k == 0 { 4.0 } else { 0.4 };
                std::array::from_fn(|_| scale * (rng.next_f32() + if k == 0 { 0.5 } else { -0.5 }))
            });
        }
        let (irradiance, depth) = (CpuAtlas::irradiance(&volume), CpuAtlas::depth(&volume));
        let coefs: Vec<Sh9> = volume
            .sh
            .iter()
            .map(environment::irradiance_coefficients)
            .collect();
        let mut errors = Vec::new();
        for _ in 0..4000 {
            let p = Vec3::new(
                rng.next_f32() * 2.0 - 1.2,
                rng.next_f32() * 1.2 - 0.6,
                rng.next_f32() * 1.2 - 0.6,
            );
            let (n, v) = (random_direction(&mut rng), random_direction(&mut rng));
            let want = probe_irradiance(
                &volume.grid,
                &irradiance,
                &depth,
                ProbeMode::Ddgi,
                p,
                n,
                v,
                n,
            )
            .normal;
            let got = volume.light(&volume.lookup(p, n, v), &coefs, n);
            let peak = want[1].max(got.y).max(1e-3);
            errors.push((got.y - want[1]).abs() / peak);
        }
        errors.sort_by(f32::total_cmp);
        let (median, p99) = (errors[errors.len() / 2], errors[errors.len() * 99 / 100]);
        // The atlas holds 8 x 8 texels of each probe's light in half floats (mean
        // error 1.7% of the peak, see `atlas_reads_back_the_sh_irradiance`).
        assert!(median < 0.005 && p99 < 0.03, "median {median}, p99 {p99}");
    }

    #[test]
    fn the_bake_is_deterministic() {
        // Rays that escape, hit sunlit surfaces (the sun disc is sampled at random)
        // and bounce.
        let scene = white_corner();
        let mut env = Environment::uniform(1000.0);
        env.sun = Some(crate::brdf::Sun::new(30.0, 40.0, 100_000.0));
        let world = World::new(&scene, &env, 1.0);
        let grid = ProbeGrid {
            origin: Vec3::new(-1.4, -1.4, -1.4),
            spacing: 0.7,
            counts: [5, 5, 5],
        };
        let a = bake(&world, grid);
        let b = bake(&world, grid);
        assert_eq!(a.sh, b.sh);
        assert_eq!(a.depth, b.depth);
        assert_eq!(a.active, b.active);
        assert!(a.sh.iter().any(|sh| sh[0][0] > 0.0));
    }

    #[test]
    fn octahedral_encode_and_decode_round_trip() {
        let mut rng = Rng::new(3);
        for k in 0..2000 {
            let z = 1.0 - 2.0 * rng.next_f32();
            let r = (1.0 - z * z).max(0.0).sqrt();
            let phi = TAU * rng.next_f32();
            let d = Vec3::new(r * phi.cos(), r * phi.sin(), z);
            let [u, v] = oct_encode(d);
            assert!((0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v));
            let back = oct_decode([u, v]);
            assert!(
                (back - d).length() < 1e-5,
                "direction {k}: {d:?} -> {back:?}"
            );
        }
        // The axes and the poles.
        for d in [
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, -1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(0.0, 0.0, -1.0),
        ] {
            assert!((oct_decode(oct_encode(d)) - d).length() < 1e-6, "{d:?}");
        }
    }

    /// A bilinear read of one bordered tile (`n` interior texels) toward `d`, as
    /// the shader's sampler reads the atlas.
    fn read_tile(tile: &[[f32; 3]], n: u32, d: Vec3) -> [f32; 3] {
        let [u, v] = oct_encode(d);
        let size = (n + 2) as usize;
        // Texel coordinates in the bordered tile, minus the half texel to centres.
        let fx = 1.0 + u * n as f32 - 0.5;
        let fy = 1.0 + v * n as f32 - 0.5;
        let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let at = |x: usize, y: usize| tile[y * size + x];
        std::array::from_fn(|c| {
            let top = at(x0, y0)[c] + (at(x0 + 1, y0)[c] - at(x0, y0)[c]) * tx;
            let bottom = at(x0, y0 + 1)[c] + (at(x0 + 1, y0 + 1)[c] - at(x0, y0 + 1)[c]) * tx;
            top + (bottom - top) * ty
        })
    }

    #[test]
    fn atlas_reads_back_the_sh_irradiance() {
        // A sky lit mostly from one side, with colour: irradiance that changes over
        // the whole sphere, the hardest case for a small tile.
        let mut sh = [[0f32; 3]; 9];
        let light = Vec3::new(0.6, 0.48, -0.64);
        for (k, b) in environment::sh_basis(light).iter().enumerate() {
            sh[k] = [b * 4.0, b * 3.0, b * 2.0];
        }
        sh[0] = [sh[0][0] + 1.0, sh[0][1] + 1.0, sh[0][2] + 1.0];
        let volume = ProbeVolume {
            grid: ProbeGrid {
                origin: Vec3::new(0.0, 0.0, 0.0),
                spacing: 1.0,
                counts: [1, 1, 1],
            },
            sh: vec![sh],
            depth: vec![[0.0; 2]; (DEPTH_TEXELS * DEPTH_TEXELS) as usize],
            active: vec![true],
        };
        let tile: Vec<[f32; 3]> = irradiance_atlas(&volume)
            .iter()
            .map(|&[r, g, b, _]| [r, g, b])
            .collect();
        let peak = volume.irradiance(0, light)[0];
        let mut rng = Rng::new(5);
        let (mut worst, mut total) = (0f32, 0f32);
        let samples = 20_000;
        for _ in 0..samples {
            let z = 1.0 - 2.0 * rng.next_f32();
            let r = (1.0 - z * z).max(0.0).sqrt();
            let phi = TAU * rng.next_f32();
            let d = Vec3::new(r * phi.cos(), r * phi.sin(), z);
            let want = volume.irradiance(0, d);
            let got = read_tile(&tile, IRRADIANCE_TEXELS, d);
            let error = (got[0] - want[0]).abs() / peak;
            worst = worst.max(error);
            total += error;
        }
        // A wrong border shows near the tile's edges as errors of 20% and more.
        let mean = total / samples as f32;
        assert!(
            worst < 0.08 && mean < 0.017,
            "error of the peak: worst {worst}, mean {mean}"
        );
    }

    /// One atlas as the GPU holds and reads it: half floats, one layer per grid z,
    /// read bilinearly with clamp to edge, as `sky_sampler` does.
    struct CpuAtlas {
        width: usize,
        height: usize,
        texels: Vec<[f32; 4]>,
    }

    impl CpuAtlas {
        fn new(grid: &ProbeGrid, tile: u32, texels: Vec<[f32; 4]>) -> CpuAtlas {
            let half = |x: f32| crate::capture::f16_to_f32(f32_to_f16(x));
            CpuAtlas {
                width: (grid.counts[0] * tile) as usize,
                height: (grid.counts[1] * tile) as usize,
                texels: texels.into_iter().map(|t| t.map(half)).collect(),
            }
        }

        fn irradiance(volume: &ProbeVolume) -> CpuAtlas {
            CpuAtlas::new(
                &volume.grid,
                IRRADIANCE_TEXELS + 2,
                irradiance_atlas(volume),
            )
        }

        fn depth(volume: &ProbeVolume) -> CpuAtlas {
            let texels = depth_atlas(volume)
                .iter()
                .map(|&[m, s]| [m, s, 0.0, 0.0])
                .collect();
            CpuAtlas::new(&volume.grid, DEPTH_TEXELS + 2, texels)
        }

        fn sample(&self, [u, v]: [f32; 2], layer: usize) -> [f32; 4] {
            let (w, h) = (self.width as i64, self.height as i64);
            let fx = u * w as f32 - 0.5;
            let fy = v * h as f32 - 0.5;
            let (x0, y0) = (fx.floor(), fy.floor());
            let (tx, ty) = (fx - x0, fy - y0);
            let at = |x: i64, y: i64| {
                let (x, y) = (x.clamp(0, w - 1), y.clamp(0, h - 1));
                self.texels[layer * self.width * self.height + (y * w + x) as usize]
            };
            let (x0, y0) = (x0 as i64, y0 as i64);
            std::array::from_fn(|c| {
                let top = at(x0, y0)[c] + (at(x0 + 1, y0)[c] - at(x0, y0)[c]) * tx;
                let bottom = at(x0, y0 + 1)[c] + (at(x0 + 1, y0 + 1)[c] - at(x0, y0 + 1)[c]) * tx;
                top + (bottom - top) * ty
            })
        }

        /// `probe_atlas_uv` in shader.wgsl.
        fn uv(&self, tile: [i32; 3], d: Vec3, interior: u32) -> [f32; 2] {
            let [u, v] = oct_encode(d);
            let n = interior as f32;
            [
                (tile[0] as f32 * (n + 2.0) + 1.0 + u * n) / self.width as f32,
                (tile[1] as f32 * (n + 2.0) + 1.0 + v * n) / self.height as f32,
            ]
        }
    }

    /// `ProbeLight` in shader.wgsl: irradiance / π in nits along the normal and
    /// along the second direction.
    #[derive(Clone, Copy)]
    struct ProbeLight {
        normal: [f32; 3],
        along: [f32; 3],
    }

    /// A CPU copy of `probe_irradiance` in shader.wgsl: irradiance / π in nits at
    /// `p` with normal `n`, seen along `v`, from the 8 probes around it, along `n`
    /// and along `d` with the same weights.
    #[allow(clippy::too_many_arguments)]
    fn probe_irradiance(
        grid: &ProbeGrid,
        irradiance: &CpuAtlas,
        depth: &CpuAtlas,
        mode: ProbeMode,
        p: Vec3,
        n: Vec3,
        v: Vec3,
        d: Vec3,
    ) -> ProbeLight {
        let ddgi = mode == ProbeMode::Ddgi;
        let bias = if ddgi {
            (n * 0.2 + v * 0.8) * (0.3 * grid.spacing)
        } else {
            Vec3::new(0.0, 0.0, 0.0)
        };
        let q = p + bias;
        let g = (q - grid.origin) / grid.spacing;
        let g = [g.x, g.y, g.z];
        let (mut sum, mut sum_along, mut weight_sum) = ([0f32; 3], [0f32; 3], 0f32);
        for i in 0..8 {
            let corner = [i & 1, (i >> 1) & 1, (i >> 2) & 1];
            let c: [i32; 3] = std::array::from_fn(|k| g[k].floor() as i32 + corner[k]);
            if (0..3).any(|k| c[k] < 0 || c[k] >= grid.counts[k] as i32) {
                continue;
            }
            let mut w: f32 = (0..3)
                .map(|k| {
                    let t = g[k] - g[k].floor();
                    if corner[k] == 1 { t } else { 1.0 - t }
                })
                .product();
            let e = irradiance.sample(irradiance.uv(c, n, IRRADIANCE_TEXELS), c[2] as usize);
            let e_along = irradiance.sample(irradiance.uv(c, d, IRRADIANCE_TEXELS), c[2] as usize);
            if ddgi {
                let probe =
                    grid.origin + Vec3::new(c[0] as f32, c[1] as f32, c[2] as f32) * grid.spacing;
                let facing = ((probe - p).normalize().dot(n) + 1.0) * 0.5;
                let mut visibility = facing * facing + 0.2;
                let to_point = q - probe;
                let r = to_point.length();
                let [mean, square, ..] = depth.sample(
                    depth.uv(c, to_point / r.max(1e-6), DEPTH_TEXELS),
                    c[2] as usize,
                );
                if r > mean {
                    let variance = (square - mean * mean).abs();
                    let chebyshev = variance / (variance + (r - mean) * (r - mean));
                    visibility *= (chebyshev * chebyshev * chebyshev).max(0.05);
                }
                w *= visibility.max(1e-6);
                if w < 0.2 {
                    w *= w * w / 0.04;
                }
                w *= e[3];
            }
            for ch in 0..3 {
                sum[ch] += e[ch] * w;
                sum_along[ch] += e_along[ch] * w;
            }
            weight_sum += w;
        }
        let blend = |s: [f32; 3]| {
            if weight_sum > 0.0 {
                s.map(|s| s / weight_sum)
            } else {
                [0.0; 3]
            }
        };
        ProbeLight {
            normal: blend(sum),
            along: blend(sum_along),
        }
    }

    /// A CPU copy of `horizon_fade` in shader.wgsl.
    fn horizon_fade(r: Vec3, geometric_normal: Vec3) -> f32 {
        let h = (1.0 + 1.3 * r.dot(geometric_normal)).clamp(0.0, 1.0);
        h * h
    }

    fn random_direction(rng: &mut Rng) -> Vec3 {
        let z = 1.0 - 2.0 * rng.next_f32();
        let r = (1.0 - z * z).max(0.0).sqrt();
        let phi = TAU * rng.next_f32();
        Vec3::new(r * phi.cos(), r * phi.sin(), z)
    }

    #[test]
    fn probes_in_a_uniform_sky_light_like_the_sky() {
        // The shader's diffuse light is the probes' irradiance along the normal and
        // its reflection scale is their irradiance along the reflection over the
        // sky's there: both must leave the shading without probes as it is when
        // every probe sees the open sky, so the white furnace does not change.
        let scene = empty_scene();
        let env = Environment::uniform(1000.0);
        let world = World::new(&scene, &env, 1.0);
        let volume = bake(&world, small_grid());
        let (irradiance, depth) = (CpuAtlas::irradiance(&volume), CpuAtlas::depth(&volume));
        let sky = environment::irradiance_coefficients(&env.sh);
        let mut rng = Rng::new(9);
        for mode in [ProbeMode::Plain, ProbeMode::Ddgi] {
            for k in 0..500 {
                let p = Vec3::new(rng.next_f32(), rng.next_f32(), rng.next_f32())
                    - Vec3::new(0.5, 0.5, 0.5);
                let (n, v, r) = (
                    random_direction(&mut rng),
                    random_direction(&mut rng),
                    random_direction(&mut rng),
                );
                let got = probe_irradiance(&volume.grid, &irradiance, &depth, mode, p, n, v, r);
                let diffuse = environment::eval_irradiance(&sky, n);
                let reflection = environment::eval_irradiance(&sky, r);
                for ch in 0..3 {
                    let diffuse_ratio = got.normal[ch] / diffuse[ch];
                    let reflection_scale = got.along[ch] / reflection[ch];
                    // Half floats keep 11 bits, and the bake's SH9 is within 1e-3.
                    assert!(
                        (diffuse_ratio - 1.0).abs() < 2e-3 && (reflection_scale - 1.0).abs() < 2e-3,
                        "{mode:?} point {k}: diffuse ratio {diffuse_ratio}, \
                         reflection scale {reflection_scale}"
                    );
                }
            }
        }
    }

    /// Probes with random light, depth moments and inactive ones, so every branch of
    /// the weights runs: 4 x 3 x 3 probes 0.5 apart.
    fn random_volume(rng: &mut Rng) -> ProbeVolume {
        let grid = ProbeGrid {
            origin: Vec3::new(-1.0, -0.5, -0.5),
            spacing: 0.5,
            counts: [4, 3, 3],
        };
        let sh = (0..grid.len())
            .map(|_| {
                std::array::from_fn(|k| {
                    let scale = if k == 0 { 4.0 } else { 1.0 };
                    std::array::from_fn(|_| scale * (rng.next_f32() - 0.3))
                })
            })
            .collect();
        // Distances that change smoothly with direction, as real walls give: the
        // GPU's bilinear weights have only 8 fractional bits, and texels that jump
        // at random make the cubed Chebyshev term amplify that to several percent.
        let mut depth = Vec::new();
        for _ in 0..grid.len() {
            let axis = random_direction(rng);
            let near = 0.3 + 0.2 * rng.next_f32();
            let variance = 0.01 * rng.next_f32();
            for t in 0..DEPTH_TEXELS * DEPTH_TEXELS {
                let d = texel_direction(t % DEPTH_TEXELS, t / DEPTH_TEXELS, DEPTH_TEXELS);
                let mean = near + 0.25 * d.dot(axis);
                depth.push([mean, mean * mean + variance]);
            }
        }
        let active = (0..grid.len()).map(|_| rng.next_f32() > 0.2).collect();
        ProbeVolume {
            grid,
            sh,
            depth,
            active,
        }
    }

    /// Runs the shader's `probe_irradiance` on the GPU for each `(p, n, v, d)`, and
    /// its `horizon_fade` of `d` over `n`, or `None` without a GPU.
    fn gpu_probe_irradiance(
        volume: &ProbeVolume,
        mode: ProbeMode,
        queries: &[[Vec3; 4]],
    ) -> Option<Vec<(ProbeLight, f32)>> {
        let instance = crate::renderer::create_instance();
        let gpu = pollster::block_on(crate::renderer::open_gpu(&instance, None)).ok()?;
        let (device, queue) = (&gpu.device, &gpu.queue);
        let source = format!(
            "{}\n{}",
            include_str!("shader.wgsl"),
            r#"
@group(0) @binding(8) var<storage, read> queries: array<mat4x4<f32>>;
@group(0) @binding(9) var<storage, read_write> answers: array<mat2x4<f32>>;
@compute @workgroup_size(64)
fn probe_test(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x < arrayLength(&queries) {
        let q = queries[id.x];
        let light = probe_irradiance(q[0].xyz, q[1].xyz, q[2].xyz, q[3].xyz);
        answers[id.x] = mat2x4<f32>(
            vec4<f32>(light.normal, horizon_fade(q[3].xyz, q[1].xyz)),
            vec4<f32>(light.along, 0.0),
        );
    }
}
"#
        );
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("probe test"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("probe test"),
            layout: None,
            module: &module,
            entry_point: Some("probe_test"),
            compilation_options: Default::default(),
            cache: None,
        });
        let textures = ProbeTextures::new(device, queue, Some(volume), mode);
        // The sky's sampler (environment.rs): linear, clamp to edge.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let input: Vec<f32> = queries
            .iter()
            .flat_map(|q| q.iter().flat_map(|d| [d.x, d.y, d.z, 0.0]))
            .collect();
        let input = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&input),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let size = (queries.len() * 32) as u64;
        let output = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: textures.params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(&textures.irradiance),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: wgpu::BindingResource::TextureView(&textures.depth),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: input.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 9,
                    resource: output.as_entire_binding(),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups((queries.len() as u32).div_ceil(64), 1, 1);
        }
        encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, size);
        queue.submit([encoder.finish()]);
        readback.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let mapped = readback.get_mapped_range(..).unwrap();
        let values: &[[f32; 8]] = bytemuck::cast_slice(&mapped);
        Some(
            values
                .iter()
                .map(|&[r, g, b, fade, ar, ag, ab, _]| {
                    let light = ProbeLight {
                        normal: [r, g, b],
                        along: [ar, ag, ab],
                    };
                    (light, fade)
                })
                .collect(),
        )
    }

    #[test]
    fn the_shader_weights_probes_as_the_cpu_copy() {
        let mut rng = Rng::new(11);
        let volume = random_volume(&mut rng);
        let (irradiance, depth) = (CpuAtlas::irradiance(&volume), CpuAtlas::depth(&volume));
        // Points over the grid and a little past its edges, where probes drop out,
        // with random normals, view directions and second directions.
        let queries: Vec<[Vec3; 4]> = (0..4096)
            .map(|_| {
                let p = Vec3::new(
                    -1.1 + 1.7 * rng.next_f32(),
                    -0.6 + 1.2 * rng.next_f32(),
                    -0.6 + 1.2 * rng.next_f32(),
                );
                [
                    p,
                    random_direction(&mut rng),
                    random_direction(&mut rng),
                    random_direction(&mut rng),
                ]
            })
            .collect();
        // The error of one direction, relative to its brightest channel.
        let error = |got: [f32; 3], want: [f32; 3]| {
            let peak = want.iter().fold(0.05f32, |m, &x| m.max(x));
            (0..3)
                .map(|ch| (got[ch] - want[ch]).abs() / peak)
                .fold(0.0, f32::max)
        };
        for mode in [ProbeMode::Plain, ProbeMode::Ddgi] {
            let Some(gpu) = gpu_probe_irradiance(&volume, mode, &queries) else {
                eprintln!("no GPU: skipped");
                return;
            };
            let mut errors = Vec::new();
            for (&[p, n, v, d], &(got, fade)) in queries.iter().zip(&gpu) {
                let want = probe_irradiance(&volume.grid, &irradiance, &depth, mode, p, n, v, d);
                errors.push(error(got.normal, want.normal).max(error(got.along, want.along)));
                let want_fade = horizon_fade(d, n);
                assert!(
                    (fade - want_fade).abs() < 1e-5,
                    "fade {fade}, want {want_fade}"
                );
            }
            errors.sort_by(f32::total_cmp);
            let median = errors[errors.len() / 2];
            let p99 = errors[errors.len() * 99 / 100];
            println!(
                "{mode:?}: median {median}, p99 {p99}, worst {}",
                errors[errors.len() - 1]
            );
            // A mutation of any one constant of the DDGI weights (0.2, 0.05, 0.04, 0.3)
            // makes p99 0.08 to 0.8.
            assert!(
                median < 1e-3 && p99 < 0.02,
                "{mode:?}: median {median}, p99 {p99}"
            );
        }
    }

    #[test]
    fn the_horizon_fade_closes_below_the_surface() {
        // The shader's own `horizon_fade`, on the GPU: 1 for a reflection along the
        // geometric normal or in the surface's plane, 0 from 1 / 1.3 below it.
        let mut rng = Rng::new(13);
        let volume = random_volume(&mut rng);
        let n = Vec3::new(0.0, 1.0, 0.0);
        let below = |cos: f32| Vec3::new((1.0 - cos * cos).sqrt(), cos, 0.0);
        let cases = [
            (n, 1.0),
            (Vec3::new(1.0, 0.0, 0.0), 1.0),
            (below(-0.5), (1.0f32 - 0.65) * (1.0 - 0.65)),
            (below(-1.0 / 1.3 - 1e-3), 0.0),
            (below(-0.9), 0.0),
            (-n, 0.0),
        ];
        let queries: Vec<[Vec3; 4]> = cases
            .iter()
            .map(|&(r, _)| [Vec3::new(0.0, 0.0, 0.0), n, n, r])
            .collect();
        let Some(gpu) = gpu_probe_irradiance(&volume, ProbeMode::Plain, &queries) else {
            eprintln!("no GPU: skipped");
            return;
        };
        for (&(r, want), &(_, fade)) in cases.iter().zip(&gpu) {
            assert!(
                (fade - want).abs() < 1e-5,
                "r {r:?}: fade {fade}, want {want}"
            );
        }
    }

    #[test]
    fn half_floats_round_to_nearest_and_saturate() {
        for x in [
            0.0f32,
            1.0,
            0.5,
            2.0,
            1000.0,
            65_504.0,
            6.103_515_6e-5,
            1e-6,
            0.1234,
        ] {
            let back = crate::capture::f16_to_f32(f32_to_f16(x));
            assert!((back - x).abs() <= x * 1.0 / 2048.0 + 6e-8, "{x} -> {back}");
        }
        assert_eq!(f32_to_f16(1.0), 0x3c00);
        assert_eq!(f32_to_f16(-2.0), 0xc000);
        // 1 + 1/2048 lies halfway between two halves: ties go to the even one, 1.
        assert_eq!(f32_to_f16(1.0 + 1.0 / 2048.0), 0x3c00);
        assert_eq!(f32_to_f16(1.0 + 3.0 / 2048.0), 0x3c02);
        assert_eq!(f32_to_f16(1e9), 0x7bff);
    }
}
