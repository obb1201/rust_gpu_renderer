//! Bloom (phase 4 PR 4.3): the brightest areas glow softly into their surroundings,
//! as light scattered in a real lens does.
//!
//! After TAA, a compute pass (`bloom.wgsl`) downsamples the frame `LEVELS` times with
//! Jimenez's 13-tap filter (the first step halves it), comes back up with a 3x3 tent,
//! keeping the average of all the levels, and writes `frame + K (average - min(frame,
//! CAP))` (below the cap `mix(frame, average, K)`) into its own texture, which the
//! exposure meter and the tone mapping pass then read. The first downsample caps each
//! pixel at `CAP` too, so each level has the mean of the capped frame and the mix moves
//! light from bright areas into the dark ones around them and adds none: the auto
//! exposure meters the same frame. Light above the cap stays where it is. UE5's
//! default bloom adds light instead; `K` is the operator's pick (phase 4, question 2).

use wgpu::util::DeviceExt;

/// How many levels the chain has: the first is half the frame, the last 1/64.
pub const LEVELS: u32 = 6;
/// `K` when `--bloom` is not given (operator, phase 4 question 2).
pub const DEFAULT_INTENSITY: f32 = 0.04;
/// The largest `K`, which shows only the blurred frame.
pub const MAX_INTENSITY: f32 = 1.0;
/// The values the B key steps through in the window.
pub const STEPS: [f32; 4] = [0.0, 0.02, 0.04, 0.08];
/// The most one pixel gives to the glow, in the pre-exposed units of the frame the pass
/// reads; the rest of its light stays in place. Without it the sun disc (up to 60,000)
/// held 45% of the atrium pose's light and veiled the walls beside it, which the
/// path-traced reference does not show (operator, 2026-12-29). The sky and sunlit
/// surfaces stay far below it.
pub const CAP: f32 = 256.0;
/// The `@workgroup_size` of every entry point, along x and y.
const WORKGROUP: u32 = 8;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// The step after `k` in `STEPS`, back to 0 after the last.
pub fn next_step(k: f32) -> f32 {
    STEPS.into_iter().find(|&s| s > k).unwrap_or(STEPS[0])
}

/// One dispatch's settings. Must match `Bloom` in bloom.wgsl: 8 + 8 + 4 + 4 + 8 = 32 bytes.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BloomParams {
    texel: [f32; 2],
    size: [u32; 2],
    weight: f32,
    cap: f32,
    pad: [f32; 2],
}

const _: () = assert!(size_of::<BloomParams>() == 32);

impl BloomParams {
    fn new(source: (u32, u32), output: (u32, u32), weight: f32) -> BloomParams {
        BloomParams {
            texel: [1.0 / source.0 as f32, 1.0 / source.1 as f32],
            size: [output.0, output.1],
            weight,
            cap: CAP,
            pad: [0.0; 2],
        }
    }
}

/// The size of each level for a frame of `size`: a mip chain whose first level is half
/// the frame, rounded up. A frame too small for `LEVELS` levels gets fewer.
pub fn level_sizes((width, height): (u32, u32)) -> Vec<(u32, u32)> {
    let first = (width.div_ceil(2), height.div_ceil(2));
    let possible = 32 - first.0.max(first.1).leading_zeros();
    (0..LEVELS.min(possible))
        .map(|m| ((first.0 >> m).max(1), (first.1 >> m).max(1)))
        .collect()
}

/// This level's share of the average of it and the levels below it (`bloom_up`).
fn up_weight(level: usize, levels: usize) -> f32 {
    1.0 / (levels - level) as f32
}

#[derive(Clone, Copy)]
enum Entry {
    /// The first level, from the frame, each texel capped.
    First,
    Down,
    Up,
    Mix,
}

/// One dispatch of the chain.
struct Step {
    entry: Entry,
    /// One group, or for the steps that read the frame one per image `new` was given.
    groups: Vec<wgpu::BindGroup>,
    size: (u32, u32),
}

/// What depends on the frame's size.
struct Targets {
    steps: Vec<Step>,
    /// The size of the first level, which the mix reads.
    first: (u32, u32),
    output: wgpu::Texture,
    output_view: wgpu::TextureView,
}

/// The bloom pass and its textures.
pub struct Bloom {
    pipelines: [wgpu::ComputePipeline; 4],
    sampler: wgpu::Sampler,
    /// The last step's params, which hold `K` and are written every frame.
    mix_params: wgpu::Buffer,
    targets: Targets,
}

impl Bloom {
    /// Compiles the pass and makes its textures for a frame of `size`, which each
    /// frame reads from one of `sources` (`Rgba16Float`, `TEXTURE_BINDING`).
    pub fn new(device: &wgpu::Device, sources: &[&wgpu::TextureView], size: (u32, u32)) -> Bloom {
        let module = device.create_shader_module(wgpu::include_wgsl!("bloom.wgsl"));
        let pipeline = |entry| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: None,
                module: &module,
                entry_point: Some(entry),
                // `bloom_first` sets all of its workgroup memory before it reads it, so
                // zeroing it first is wasted work (on DX12 naga zeroes it from one thread).
                compilation_options: wgpu::PipelineCompilationOptions {
                    zero_initialize_workgroup_memory: false,
                    ..Default::default()
                },
                cache: None,
            })
        };
        let pipelines = [
            pipeline("bloom_first"),
            pipeline("bloom_down"),
            pipeline("bloom_up"),
            pipeline("bloom_mix"),
        ];
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("bloom sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let mix_params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bloom mix params"),
            size: size_of::<BloomParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let targets = targets(device, &pipelines, &sampler, &mix_params, sources, size);
        Bloom {
            pipelines,
            sampler,
            mix_params,
            targets,
        }
    }

    /// Makes the textures again for new `sources` of `size`.
    pub fn resize(
        &mut self,
        device: &wgpu::Device,
        sources: &[&wgpu::TextureView],
        size: (u32, u32),
    ) {
        self.targets = targets(
            device,
            &self.pipelines,
            &self.sampler,
            &self.mix_params,
            sources,
            size,
        );
    }

    /// The frame with bloom, which the last `encode` wrote.
    pub fn output_view(&self) -> &wgpu::TextureView {
        &self.targets.output_view
    }

    pub fn output_texture(&self) -> &wgpu::Texture {
        &self.targets.output
    }

    /// Records the chain on `sources[source]` with `K` = `intensity`, as one pass.
    pub fn encode(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        source: usize,
        intensity: f32,
        timestamp_writes: Option<wgpu::ComputePassTimestampWrites>,
    ) {
        let size = self.targets.output.size();
        let params = BloomParams::new(self.targets.first, (size.width, size.height), intensity);
        queue.write_buffer(&self.mix_params, 0, bytemuck::bytes_of(&params));
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("bloom pass"),
            timestamp_writes,
        });
        for step in &self.targets.steps {
            let group = match step.groups.as_slice() {
                [only] => only,
                all => &all[source],
            };
            pass.set_pipeline(&self.pipelines[step.entry as usize]);
            pass.set_bind_group(0, group, &[]);
            pass.dispatch_workgroups(
                step.size.0.div_ceil(WORKGROUP),
                step.size.1.div_ceil(WORKGROUP),
                1,
            );
        }
    }
}

fn targets(
    device: &wgpu::Device,
    pipelines: &[wgpu::ComputePipeline; 4],
    sampler: &wgpu::Sampler,
    mix_params: &wgpu::Buffer,
    sources: &[&wgpu::TextureView],
    size: (u32, u32),
) -> Targets {
    let sizes = level_sizes(size);
    let levels = sizes.len();
    let texture = |label, (width, height), mips| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            // The meter and the tone mapping pass read the output, `--capture-hdr` copies it.
            usage: wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    };
    let down = texture("bloom down", sizes[0], levels as u32);
    // The coarsest level is its own average, so it needs no up level.
    let up = texture("bloom up", sizes[0], (levels as u32 - 1).max(1));
    let output = texture("bloom output", size, 1);
    let mip = |texture: &wgpu::Texture, level: usize| {
        texture.create_view(&wgpu::TextureViewDescriptor {
            base_mip_level: level as u32,
            mip_level_count: Some(1),
            ..Default::default()
        })
    };
    let output_view = output.create_view(&Default::default());

    let group = |entry: Entry, params: &wgpu::Buffer, views: &[&wgpu::TextureView]| {
        use wgpu::BindingResource::TextureView as View;
        // `views`: the source, the output and, for up and mix, the level.
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: View(views[0]),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: View(views[1]),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: params.as_entire_binding(),
            },
        ];
        if let Some(level) = views.get(2) {
            entries.push(wgpu::BindGroupEntry {
                binding: 4,
                resource: View(level),
            });
        }
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bloom bind group"),
            layout: &pipelines[entry as usize].get_bind_group_layout(0),
            entries: &entries,
        })
    };
    let params = |source, output, weight| {
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("bloom params"),
            contents: bytemuck::bytes_of(&BloomParams::new(source, output, weight)),
            usage: wgpu::BufferUsages::UNIFORM,
        })
    };

    let mut steps = Vec::new();
    let first = params(size, sizes[0], 0.0);
    let first_out = mip(&down, 0);
    steps.push(Step {
        entry: Entry::First,
        groups: sources
            .iter()
            .map(|frame| group(Entry::First, &first, &[frame, &first_out]))
            .collect(),
        size: sizes[0],
    });
    for m in 1..levels {
        let p = params(sizes[m - 1], sizes[m], 0.0);
        steps.push(Step {
            entry: Entry::Down,
            groups: vec![group(
                Entry::Down,
                &p,
                &[&mip(&down, m - 1), &mip(&down, m)],
            )],
            size: sizes[m],
        });
    }
    for m in (0..levels.saturating_sub(1)).rev() {
        let p = params(sizes[m + 1], sizes[m], up_weight(m, levels));
        let coarser = if m + 1 == levels - 1 {
            mip(&down, m + 1)
        } else {
            mip(&up, m + 1)
        };
        steps.push(Step {
            entry: Entry::Up,
            groups: vec![group(
                Entry::Up,
                &p,
                &[&coarser, &mip(&up, m), &mip(&down, m)],
            )],
            size: sizes[m],
        });
    }
    // With one level, the average is that level itself.
    let average = if levels == 1 {
        mip(&down, 0)
    } else {
        mip(&up, 0)
    };
    steps.push(Step {
        entry: Entry::Mix,
        groups: sources
            .iter()
            .map(|frame| group(Entry::Mix, mix_params, &[&average, &output_view, frame]))
            .collect(),
        size,
    });
    Targets {
        steps,
        first: sizes[0],
        output,
        output_view,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::f16_to_f32;
    use crate::probes::f32_to_f16;
    use crate::trace::Rng;

    type Rgb = [f32; 3];

    /// An image for the CPU copy of the chain.
    #[derive(Clone, Debug, PartialEq)]
    struct Img {
        size: (u32, u32),
        pixels: Vec<Rgb>,
    }

    impl Img {
        fn new(size: (u32, u32), f: impl FnMut((u32, u32)) -> Rgb) -> Img {
            let pixels = (0..size.1)
                .flat_map(|y| (0..size.0).map(move |x| (x, y)))
                .map(f)
                .collect();
            Img { size, pixels }
        }

        fn at(&self, x: i32, y: i32) -> Rgb {
            let (w, h) = (self.size.0 as i32, self.size.1 as i32);
            self.pixels[(y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize]
        }

        /// Read at `uv` as the linear sampler does, clamped to the edge.
        fn bilinear(&self, uv: [f32; 2]) -> Rgb {
            let (x, y) = (
                uv[0] * self.size.0 as f32 - 0.5,
                uv[1] * self.size.1 as f32 - 0.5,
            );
            let (x0, y0) = (x.floor(), y.floor());
            let (fx, fy) = (x - x0, y - y0);
            let (x0, y0) = (x0 as i32, y0 as i32);
            let row = |yy| {
                let (a, b) = (self.at(x0, yy), self.at(x0 + 1, yy));
                [0, 1, 2].map(|k| a[k] + (b[k] - a[k]) * fx)
            };
            let (top, bottom) = (row(y0), row(y0 + 1));
            [0, 1, 2].map(|k| top[k] + (bottom[k] - top[k]) * fy)
        }

        fn total(&self) -> f64 {
            self.pixels
                .iter()
                .map(|p| p.iter().map(|&c| f64::from(c)).sum::<f64>())
                .sum()
        }

        fn mean(&self) -> f64 {
            self.total() / self.pixels.len() as f64
        }
    }

    /// The sum of `taps`, each a weight and a texel offset, read around `(x, y)` of an
    /// output of `size`.
    fn filter(source: &Img, size: (u32, u32), (x, y): (u32, u32), taps: &[(f32, f32, f32)]) -> Rgb {
        let uv = [
            (x as f32 + 0.5) / size.0 as f32,
            (y as f32 + 0.5) / size.1 as f32,
        ];
        let mut sum = [0.0; 3];
        for &(weight, dx, dy) in taps {
            let c = source.bilinear([
                uv[0] + dx / source.size.0 as f32,
                uv[1] + dy / source.size.1 as f32,
            ]);
            for k in 0..3 {
                sum[k] += weight * c[k];
            }
        }
        sum
    }

    /// A CPU copy of `bloom_down`, which caps each texel before the bilinear blend.
    fn down(source: &Img, size: (u32, u32)) -> Img {
        let source = &Img {
            size: source.size,
            pixels: source
                .pixels
                .iter()
                .map(|p| p.map(|c| c.min(CAP)))
                .collect(),
        };
        let mut taps = vec![];
        for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
            taps.push((0.125, dx, dy));
        }
        for dy in [-2.0, 0.0, 2.0] {
            for dx in [-2.0, 0.0, 2.0] {
                let weight = match (dx == 0.0, dy == 0.0) {
                    (true, true) => 0.125,
                    (false, false) => 0.03125,
                    _ => 0.0625,
                };
                taps.push((weight, dx, dy));
            }
        }
        Img::new(size, |p| filter(source, size, p, &taps))
    }

    /// A CPU copy of `bloom_up`: `coarser` through the tent, mixed with `here`.
    fn up(coarser: &Img, here: &Img, weight: f32) -> Img {
        let mut taps = vec![];
        for dy in [-1.0, 0.0, 1.0] {
            for dx in [-1.0, 0.0, 1.0] {
                let w = match (dx == 0.0, dy == 0.0) {
                    (true, true) => 4.0,
                    (false, false) => 1.0,
                    _ => 2.0,
                };
                taps.push((w / 16.0, dx, dy));
            }
        }
        Img::new(here.size, |p| {
            let tent = filter(coarser, here.size, p, &taps);
            let h = here.pixels[(p.1 * here.size.0 + p.0) as usize];
            [0, 1, 2].map(|k| tent[k] + (h[k] - tent[k]) * weight)
        })
    }

    /// The average of the levels, before the mix.
    fn glow(frame: &Img) -> Img {
        let sizes = level_sizes(frame.size);
        let mut levels = vec![down(frame, sizes[0])];
        for &size in &sizes[1..] {
            levels.push(down(levels.last().unwrap(), size));
        }
        let mut average = levels.pop().unwrap();
        let n = sizes.len();
        while let Some(here) = levels.pop() {
            average = up(&average, &here, up_weight(levels.len(), n));
        }
        average
    }

    /// A CPU copy of the whole chain with `K` = `k`.
    fn bloom(frame: &Img, k: f32) -> Img {
        let glow = glow(frame);
        let size = frame.size;
        let texel = (1.0 / size.0 as f32, 1.0 / size.1 as f32);
        Img::new(size, |(x, y)| {
            let g = glow.bilinear([(x as f32 + 0.5) * texel.0, (y as f32 + 0.5) * texel.1]);
            let f = frame.pixels[(y * size.0 + x) as usize];
            [0, 1, 2].map(|c| f[c] + (g[c] - f[c].min(CAP)) * k)
        })
    }

    /// HDR values from 0 to 1000, most of them small, as in a frame with the sun in it.
    fn random_frame(size: (u32, u32), rng: &mut Rng) -> Img {
        Img::new(size, |_| [0; 3].map(|_| 1000.0 * rng.next_f32().powi(6)))
    }

    #[test]
    fn levels_halve_down_to_a_64th() {
        assert_eq!(
            level_sizes((2560, 1440)),
            vec![
                (1280, 720),
                (640, 360),
                (320, 180),
                (160, 90),
                (80, 45),
                (40, 22)
            ]
        );
        assert_eq!(level_sizes((801, 601))[0], (401, 301));
        // A tiny window gets the levels its first one has room for.
        assert_eq!(level_sizes((8, 3)), vec![(4, 2), (2, 1), (1, 1)]);
        assert_eq!(level_sizes((1, 1)), vec![(1, 1)]);
        assert_eq!(next_step(0.0), 0.02);
        assert_eq!(next_step(0.04), 0.08);
        assert_eq!(next_step(0.08), 0.0);
        assert_eq!(next_step(0.3), 0.0);
    }

    #[test]
    fn the_chain_keeps_the_frames_light() {
        // K = 1 is the blurred frame alone, the strongest test. A fifth of these values
        // are above `CAP`. These four move by 0.006% to 0.034%. The clamp at the edge
        // counts edge pixels more than once, so a very bright pixel there moves a small
        // frame's total more: 40 frames of these values at 97 x 61 moved by up to 0.55%.
        let mut rng = Rng::new(3);
        for size in [(320, 180), (641, 361)] {
            for _ in 0..2 {
                let frame = random_frame(size, &mut rng);
                let change = bloom(&frame, 1.0).total() / frame.total() - 1.0;
                assert!(change.abs() < 1e-3, "{size:?}: total changed by {change}");
            }
        }
    }

    #[test]
    fn the_cap_keeps_the_light_and_limits_the_glow() {
        // A dim frame with a sun: a 12 x 12 disc of 60,000 (the sun disc's clamp) and a
        // few single pixels of 10,000, all far above `CAP` and away from the edges (see
        // above). The change is 0.0015% (K = 0.04) and 0.037% (K = 1) of the capped light.
        let mut rng = Rng::new(11);
        let mut frame = Img::new((640, 360), |_| [0; 3].map(|_| 4.0 * rng.next_f32()));
        let hot = |frame: &mut Img, (x, y): (u32, u32), value: f32| {
            frame.pixels[(y * 640 + x) as usize] = [value; 3];
        };
        for y in 174..186 {
            for x in 314..326 {
                hot(&mut frame, (x, y), 60_000.0);
            }
        }
        for p in [(200, 100), (201, 100), (450, 260), (320, 90)] {
            hot(&mut frame, p, 10_000.0);
        }
        // The glow carries only the capped light, so compare the change with that.
        let capped: f64 = frame
            .pixels
            .iter()
            .map(|p| p.iter().map(|&c| f64::from(c.min(CAP))).sum::<f64>())
            .sum();
        for k in [DEFAULT_INTENSITY, 1.0] {
            let change = bloom(&frame, k).total() - frame.total();
            assert!(
                (change / capped).abs() < 1e-3,
                "K {k}: total changed by {change}, {} of the capped light",
                change / capped
            );
        }
        // A pixel far above the cap spreads the same glow as one at the cap: the rest of
        // its light stays in that pixel.
        let single = |value: f32| {
            let mut frame = Img::new((256, 256), |_| [0.0; 3]);
            frame.pixels[128 * 256 + 128] = [value; 3];
            frame
        };
        let (blinding, at_cap) = (single(60_000.0), single(CAP));
        assert_eq!(glow(&blinding), glow(&at_cap));
        let (a, b) = (bloom(&blinding, 1.0), bloom(&at_cap, 1.0));
        for (i, (p, q)) in a.pixels.iter().zip(&b.pixels).enumerate() {
            let excess = if i == 128 * 256 + 128 {
                60_000.0 - CAP
            } else {
                0.0
            };
            assert!(
                (p[0] - q[0] - excess).abs() < 0.01,
                "pixel {i}: {p:?}, {q:?}"
            );
        }
    }

    /// The glow's red value at distance 0 to 99 from the spot, along +x, -x, +y and -y,
    /// then along the four diagonals. `centre` is the first pixel on each positive ray;
    /// the negative rays start at `centre - offset`.
    fn rays(glow: &Img, centre: i32, offset: i32) -> Vec<[f32; 8]> {
        let v = |x: i32, y: i32| glow.at(x, y)[0];
        let (p, n) = (centre, centre - offset);
        (0..100)
            .map(|d| {
                [
                    v(p + d, p),
                    v(n - d, p),
                    v(p, p + d),
                    v(p, n - d),
                    v(p + d, p + d),
                    v(n - d, p + d),
                    v(p + d, n - d),
                    v(n - d, n - d),
                ]
            })
            .collect()
    }

    fn falls_along_every_ray(rays: &[[f32; 8]]) -> bool {
        rays.windows(2)
            .all(|pair| (0..8).all(|k| pair[1][k] > 0.0 && pair[1][k] <= pair[0][k]))
    }

    /// The worst ratio minus 1 between the axis rays, or the diagonal rays, at one distance.
    fn asymmetry(rays: &[[f32; 8]]) -> f32 {
        let spread = |set: &[f32]| {
            let lo = set.iter().copied().fold(f32::MAX, f32::min);
            set.iter().copied().fold(0.0, f32::max) / lo - 1.0
        };
        rays.iter()
            .map(|r| spread(&r[..4]).max(spread(&r[4..])))
            .fold(0.0, f32::max)
    }

    #[test]
    fn a_bright_pixel_spreads_into_a_symmetric_falling_glow() {
        let spot = |pixels: &[(u32, u32)]| {
            let frame = Img::new((256, 256), |p| {
                if pixels.contains(&p) {
                    [1000.0; 3]
                } else {
                    [0.0; 3]
                }
            });
            bloom(&frame, 1.0)
        };
        // One pixel. The first level's texels are 2 x 2 pixels, so near the pixel the
        // glow leans to one side (by 44% at 2 pixels); from 16 pixels on it is round.
        let single = rays(&spot(&[(128, 128)]), 128, 0);
        assert!(falls_along_every_ray(&single));
        let far = asymmetry(&single[16..]);
        assert!(far < 0.05, "asymmetry {far} from 16 pixels on");
        // A 2 x 2 spot at the centre of a 256 x 256 frame is one texel of the first level,
        // which every level mirrors onto itself: its glow is round all the way in.
        let block = rays(
            &spot(&[(127, 127), (128, 127), (127, 128), (128, 128)]),
            128,
            1,
        );
        assert!(falls_along_every_ray(&block));
        let exact = asymmetry(&block);
        assert!(exact < 1e-5, "asymmetry {exact}");
    }
    #[test]
    fn k_0_returns_the_frame() {
        let mut rng = Rng::new(5);
        let frame = random_frame((64, 36), &mut rng);
        assert_eq!(bloom(&frame, 0.0), frame);
    }

    /// Runs the pass on the GPU over `frame` (alpha `alpha`) with `K` = `k` and returns
    /// the output, or `None` without a GPU.
    fn gpu_bloom(frame: &Img, alpha: f32, k: f32) -> Option<Vec<[f32; 4]>> {
        let instance = crate::renderer::create_instance();
        let gpu = pollster::block_on(crate::renderer::open_gpu(&instance, None)).ok()?;
        let (device, queue) = (gpu.device, gpu.queue);
        let (width, height) = frame.size;
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let input = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let pixels: Vec<u16> = frame
            .pixels
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], alpha])
            .map(f32_to_f16)
            .collect();
        queue.write_texture(
            input.as_image_copy(),
            bytemuck::cast_slice(&pixels),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 8),
                rows_per_image: Some(height),
            },
            extent,
        );
        let view = input.create_view(&Default::default());
        let bloom = Bloom::new(&device, &[&view], frame.size);
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(width * 8 * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        bloom.encode(&queue, &mut encoder, 0, k, None);
        // Rows of 8-byte pixels need not be a multiple of 256 bytes: copy row by row.
        for y in 0..height {
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: bloom.output_texture(),
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 0, y, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: u64::from(y * width * 8),
                        bytes_per_row: None,
                        rows_per_image: None,
                    },
                },
                wgpu::Extent3d {
                    width,
                    height: 1,
                    depth_or_array_layers: 1,
                },
            );
        }
        queue.submit([encoder.finish()]);
        readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, |r| r.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).ok()?;
        let halves: Vec<u16> =
            bytemuck::cast_slice(&readback.slice(..).get_mapped_range().ok()?).to_vec();
        Some(
            halves
                .chunks(4)
                .map(|p| [0, 1, 2, 3].map(|k| f16_to_f32(p[k])))
                .collect(),
        )
    }

    #[test]
    fn the_shader_matches_its_cpu_copy() {
        // An odd size, so the levels do not line up with the frame (97 x 61 down to 1 x 1
        // gives 49 x 31, 24 x 15, 12 x 7, 6 x 3, 3 x 1, 1 x 1). Half-float input, as the GPU
        // reads it; K = 0.5 shows the frame and the glow equally. In the left half a fifth
        // of the values are above `CAP`, so the cap is checked; the right half has none,
        // so `bloom_first`'s workgroups there take the hardware's blend.
        let mut rng = Rng::new(7);
        let mut frame = random_frame((97, 61), &mut rng);
        for (i, p) in frame.pixels.iter_mut().enumerate() {
            let limit = if i % 97 < 48 { f32::MAX } else { CAP };
            *p = p.map(|c| f16_to_f32(f32_to_f16(c.min(limit))));
        }
        let k = 0.5;
        let Some(gpu) = gpu_bloom(&frame, 7.0, k) else {
            eprintln!("no GPU: skipped");
            return;
        };
        let cpu = bloom(&frame, k);
        // The frame's alpha (TAA's frame count) passes through.
        assert!(gpu.iter().all(|p| p[3] == 7.0));
        // Relative to the value, or to the frame's mean where the value is smaller.
        let floor = frame.mean() as f32 / 3.0;
        let mut errors: Vec<f32> = cpu
            .pixels
            .iter()
            .zip(&gpu)
            .map(|(c, g)| {
                (0..3)
                    .map(|k| (c[k] - g[k]).abs() / c[k].max(floor))
                    .fold(0.0, f32::max)
            })
            .collect();
        errors.sort_by(f32::total_cmp);
        let n = errors.len();
        let (median, p99, worst) = (errors[n / 2], errors[n * 99 / 100], errors[n - 1]);
        // Each level is stored as half floats, which the CPU copy keeps in f32: measured
        // median 0.0010, p99 0.0014, worst 0.0016 on Vulkan and DX12.
        assert!(
            median < 3e-3 && p99 < 5e-3,
            "median {median}, p99 {p99}, worst {worst}"
        );
    }
}
