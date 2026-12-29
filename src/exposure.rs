//! Automatic exposure (phase 3 PR 3.3), as UE5's default histogram auto exposure has it.
//!
//! Each frame a compute pass (`exposure.wgsl`) builds a 64-bin histogram of the HDR
//! frame's luminance, in EV100: each pixel goes to the EV100 that would show it as
//! middle grey (0.18). The CPU reads the histogram back a frame or two later, without
//! waiting for the GPU, takes the mean EV100 of the pixels between the 10th and the
//! 90th percentile, clamps it, and moves the camera's EV100 toward it at a set speed
//! (`adapt`). The renderer pre-exposes the next frame's lights with that EV100, so the
//! HDR values stay inside `Rgba16Float` whatever the scene's brightness.
//!
//! The settings are UE5's defaults (engine source `Scene.cpp` and `SceneView.cpp`, with
//! the "extended default luminance range" that UE5 projects use; the auto exposure page,
//! <https://dev.epicgames.com/documentation/en-us/unreal-engine/auto-exposure-in-unreal-engine>,
//! for the adaptation curve), except the exposure bias: UE5's default is +1 EV, ours is
//! `--exposure`, default 0, so the mean lands on 0.18 as in the reference's auto exposure.

use std::sync::mpsc;

/// Histogram bins, as the phase 3 plan asks. UE5 uses 64 as well.
pub const BINS: usize = 64;
/// The EV100 at the centre of the first and the last bin. Darker and brighter pixels
/// land in those bins. UE5 (extended range): `HistogramLogMin` -10, `HistogramLogMax` 20.
pub const HISTOGRAM_MIN_EV100: f32 = -10.0;
pub const HISTOGRAM_MAX_EV100: f32 = 20.0;
/// The range the metered EV100 is clamped to. UE5 (extended range): Min EV100 -10,
/// Max EV100 20. The operator tunes these in the review (phase 3 plan, 3.3).
pub const MIN_EV100: f32 = -10.0;
pub const MAX_EV100: f32 = 20.0;
/// The share of pixels left out at the dark and at the bright end before the mean is
/// taken, in percent. UE5: `LowPercent` 10, `HighPercent` 90.
pub const LOW_PERCENT: f64 = 10.0;
pub const HIGH_PERCENT: f64 = 90.0;
/// How fast the EV100 moves, in EV per second: up when the scene gets brighter
/// (UE5's "speed up", from a dark to a bright place, 3) and down when it gets darker
/// ("speed down", 1).
pub const SPEED_UP: f32 = 3.0;
pub const SPEED_DOWN: f32 = 1.0;
/// Closer to the target than this, in EV, the EV100 moves exponentially instead of
/// linearly, so it slows down and never overshoots. UE5:
/// `r.EyeAdaptation.ExponentialTransitionDistance`, 1.5.
pub const EXPONENTIAL_DISTANCE: f32 = 1.5;
/// The scene's mean luminance (after the percentile cut) is shown at this value
/// before the tone curve: photographic middle grey, which UE5 and the reference's
/// auto exposure (`imgcheck autoev`) use too.
pub const MIDDLE_GREY: f32 = 0.18;
/// How many frames `Renderer::settle_exposure` meters before the first frame that is
/// kept, each one jumping straight to its target (as UE5 does on a camera cut). The
/// first frame is drawn at EV100 15 and may meter a very dark or bright scene from
/// rounded half floats; the second meters it at nearly the right exposure, and the
/// third confirms it (Sponza: the third frame changes the EV100 by under 0.01).
pub const SETTLE_FRAMES: u32 = 3;
/// Every `STRIDE`-th pixel in x and y is metered: a quarter of the pixels, plenty for
/// a 64-bin histogram, at a quarter of the memory reads.
const STRIDE: u32 = 2;
const WORKGROUP_SIZE: u32 = 16;

/// The EV100 at the centre of bin `i`.
fn bin_ev100(i: usize) -> f64 {
    let step = f64::from(HISTOGRAM_MAX_EV100 - HISTOGRAM_MIN_EV100) / (BINS - 1) as f64;
    f64::from(HISTOGRAM_MIN_EV100) + i as f64 * step
}

/// The mean EV100 of the histogram's samples between `LOW_PERCENT` and
/// `HIGH_PERCENT` of its weight, not clamped. `None` for an empty histogram.
pub fn band_mean(histogram: &[u32; BINS]) -> Option<f32> {
    let total: f64 = histogram.iter().map(|&n| f64::from(n)).sum();
    if total == 0.0 {
        return None;
    }
    let (low, high) = (total * LOW_PERCENT / 100.0, total * HIGH_PERCENT / 100.0);
    let (mut below, mut weight, mut sum) = (0.0, 0.0, 0.0);
    for (i, &n) in histogram.iter().enumerate() {
        // The part of this bin's samples that lies inside the band.
        let inside = (below + f64::from(n)).min(high) - below.max(low);
        if inside > 0.0 {
            weight += inside;
            sum += inside * bin_ev100(i);
        }
        below += f64::from(n);
    }
    Some((sum / weight) as f32)
}

/// The EV100 the camera moves toward: the band mean, clamped to `MIN_EV100` to
/// `MAX_EV100`. `None` for an empty histogram.
pub fn target_ev100(histogram: &[u32; BINS]) -> Option<f32> {
    band_mean(histogram).map(|ev| ev.clamp(MIN_EV100, MAX_EV100))
}

/// The EV100 after `dt` seconds of moving from `current` toward `target`: at
/// `SPEED_UP` or `SPEED_DOWN` EV per second while farther than `EXPONENTIAL_DISTANCE`,
/// then exponentially, with a rate that starts at the same speed, so it never
/// overshoots.
pub fn adapt(current: f32, target: f32, dt: f32) -> f32 {
    let gap = target - current;
    let speed = if gap > 0.0 { SPEED_UP } else { SPEED_DOWN };
    if gap.abs() > EXPONENTIAL_DISTANCE {
        current + gap.signum() * (speed * dt).min(gap.abs())
    } else {
        current + gap * (1.0 - (-speed * dt / EXPONENTIAL_DISTANCE).exp())
    }
}

/// What the meter's shader reads. Must match `Meter` in exposure.wgsl: 16 bytes.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MeterParams {
    ev_offset: f32,
    histogram_min: f32,
    bins_per_ev: f32,
    stride: u32,
}

const _: () = assert!(size_of::<MeterParams>() == 16);

impl MeterParams {
    /// For a frame pre-exposed with `brdf::exposure(ev100)`: then a pre-exposed
    /// luminance `l` is `l * 1.2 * 2^ev100` nits, and `ev100_of_luminance` of that is
    /// `log2(l) + ev100 - log2(MIDDLE_GREY)`.
    fn new(ev100: f32) -> MeterParams {
        MeterParams {
            ev_offset: ev100 - MIDDLE_GREY.log2(),
            histogram_min: HISTOGRAM_MIN_EV100,
            bins_per_ev: (BINS - 1) as f32 / (HISTOGRAM_MAX_EV100 - HISTOGRAM_MIN_EV100),
            stride: STRIDE,
        }
    }
}

/// Where the histogram readback buffer is, as in `timing::GpuTimer`.
enum Readback {
    Free,
    /// This frame's histogram is copied into it; `after_submit` asks for the map.
    Copied,
    Waiting(mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>),
}

/// The metering pass on the GPU and the histogram's trip back to the CPU, which
/// never waits for the GPU.
pub struct ExposureMeter {
    pipeline: wgpu::ComputePipeline,
    /// One per image it may meter (`new`'s `sources`).
    bind_groups: Vec<wgpu::BindGroup>,
    params: wgpu::Buffer,
    histogram: wgpu::Buffer,
    readback_buffer: wgpu::Buffer,
    readback: Readback,
    /// The latest histogram's `target_ev100`. `None` until the first one arrives, and
    /// for a frame with no pixels.
    pub target: Option<f32>,
}

impl ExposureMeter {
    /// Builds the meter for the HDR textures `sources` (`Rgba16Float`,
    /// `TEXTURE_BINDING`); each frame meters one of them.
    pub fn new(device: &wgpu::Device, sources: &[&wgpu::TextureView]) -> ExposureMeter {
        let module = device.create_shader_module(wgpu::include_wgsl!("exposure.wgsl"));
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("exposure meter"),
            layout: None,
            module: &module,
            entry_point: Some("build_histogram"),
            compilation_options: Default::default(),
            cache: None,
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("exposure meter params"),
            size: size_of::<MeterParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let size = (BINS * size_of::<u32>()) as u64;
        let histogram = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("exposure histogram"),
            size,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let readback_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("exposure histogram readback"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_groups = sources
            .iter()
            .map(|hdr| Self::bind_group(device, &pipeline, hdr, &params, &histogram))
            .collect();
        ExposureMeter {
            pipeline,
            bind_groups,
            params,
            histogram,
            readback_buffer,
            readback: Readback::Free,
            target: None,
        }
    }

    fn bind_group(
        device: &wgpu::Device,
        pipeline: &wgpu::ComputePipeline,
        hdr: &wgpu::TextureView,
        params: &wgpu::Buffer,
        histogram: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("exposure meter"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(hdr),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: histogram.as_entire_binding(),
                },
            ],
        })
    }

    /// Points the meter at new HDR textures (after a resize).
    pub fn set_sources(&mut self, device: &wgpu::Device, sources: &[&wgpu::TextureView]) {
        self.bind_groups = sources
            .iter()
            .map(|hdr| Self::bind_group(device, &self.pipeline, hdr, &self.params, &self.histogram))
            .collect();
    }

    /// Records the metering of `sources[source]`, a frame of `width` x `height` pixels
    /// pre-exposed with `ev100`, into `pass`, and, when the readback buffer is free, the copy of the
    /// histogram into it. The params are written with `queue.write_buffer`, which
    /// lands before the frame's commands run.
    pub fn encode(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        (width, height): (u32, u32),
        ev100: f32,
        source: usize,
        timestamp_writes: Option<wgpu::ComputePassTimestampWrites>,
    ) {
        queue.write_buffer(
            &self.params,
            0,
            bytemuck::bytes_of(&MeterParams::new(ev100)),
        );
        encoder.clear_buffer(&self.histogram, 0, None);
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("exposure pass"),
                timestamp_writes,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_groups[source], &[]);
            let groups = |size: u32| size.div_ceil(STRIDE).div_ceil(WORKGROUP_SIZE);
            pass.dispatch_workgroups(groups(width), groups(height), 1);
        }
        if let Readback::Free = self.readback {
            encoder.copy_buffer_to_buffer(
                &self.histogram,
                0,
                &self.readback_buffer,
                0,
                self.histogram.size(),
            );
            self.readback = Readback::Copied;
        }
    }

    /// Call right after submitting the frame: asks wgpu to map the readback buffer
    /// if this frame copied its histogram into it.
    pub fn after_submit(&mut self) {
        let Readback::Copied = self.readback else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.readback_buffer
            .map_async(wgpu::MapMode::Read, .., move |result| {
                let _ = sender.send(result);
            });
        self.readback = Readback::Waiting(receiver);
    }

    /// Checks, without blocking, whether a histogram has arrived. If one has, sets
    /// `target` from it, frees the buffer and returns true.
    pub fn read(&mut self, device: &wgpu::Device) -> bool {
        let Readback::Waiting(receiver) = &self.readback else {
            return false;
        };
        if let Err(e) = device.poll(wgpu::PollType::Poll) {
            log::warn!("polling the GPU failed: {e}");
            return false;
        }
        match receiver.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return false,
            Ok(Ok(())) => {
                let mut histogram = [0u32; BINS];
                if let Ok(mapped) = self.readback_buffer.get_mapped_range(..) {
                    histogram.copy_from_slice(bytemuck::cast_slice(&mapped));
                }
                self.readback_buffer.unmap();
                self.target = target_ev100(&histogram);
            }
            Ok(Err(e)) => log::warn!("failed to map the exposure histogram: {e}"),
            Err(mpsc::TryRecvError::Disconnected) => log::warn!("the histogram map never finished"),
        }
        self.readback = Readback::Free;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One sample's weight in the histogram. Must match `WEIGHT_ONE` in exposure.wgsl.
    const WEIGHT_ONE: u32 = 256;

    /// A flat image splats into two neighbouring bins, and the percentile cut takes up
    /// to a tenth of a bin more from the lighter one: at most 0.1 * 30 / 63 EV off.
    const MAX_SPLAT_ERROR: f32 = 0.048;

    /// The EV100 that shows a luminance of `nits` as middle grey: the camera exposure
    /// `brdf::exposure(ev100) = 1 / (1.2 * 2^ev100)` times `nits` is `MIDDLE_GREY`.
    fn ev100_of_luminance(nits: f32) -> f32 {
        (nits / (1.2 * MIDDLE_GREY)).log2()
    }

    /// A CPU copy of the shader's splat: the histogram of `count` samples at `ev`.
    fn flat_histogram(ev: f32, count: u32) -> [u32; BINS] {
        let mut histogram = [0u32; BINS];
        let p = MeterParams::new(0.0);
        let x = ((ev - p.histogram_min) * p.bins_per_ev).clamp(0.0, (BINS - 1) as f32);
        let bin = (x as usize).min(BINS - 2);
        let upper = ((x - bin as f32) * WEIGHT_ONE as f32).round() as u32;
        histogram[bin] += (WEIGHT_ONE - upper) * count;
        histogram[bin + 1] += upper * count;
        histogram
    }

    #[test]
    fn a_flat_histogram_picks_its_ev100() {
        for ev in [-9.3, -2.0, 0.0, 3.21, 9.22, 15.0, 19.9] {
            let metered = target_ev100(&flat_histogram(ev, 1000)).unwrap();
            assert!((metered - ev).abs() < MAX_SPLAT_ERROR, "{ev}: {metered}");
        }
    }

    #[test]
    fn the_band_leaves_out_the_darkest_and_brightest_tenth() {
        // 5% black, 45% at EV100 2, 45% at 8, 5% far too bright: the band holds only
        // the two middle groups, so their mean.
        let mut histogram = [0u32; BINS];
        for (ev, count) in [(-30.0, 50), (2.0, 450), (8.0, 450), (40.0, 50)] {
            for (h, n) in histogram.iter_mut().zip(flat_histogram(ev, count)) {
                *h += n;
            }
        }
        let metered = band_mean(&histogram).unwrap();
        assert!((metered - 5.0).abs() < 0.01, "{metered}");
    }

    #[test]
    fn the_target_is_clamped_and_an_empty_histogram_has_none() {
        assert_eq!(target_ev100(&flat_histogram(-40.0, 10)), Some(MIN_EV100));
        assert_eq!(target_ev100(&flat_histogram(40.0, 10)), Some(MAX_EV100));
        assert_eq!(target_ev100(&[0; BINS]), None);
    }

    #[test]
    fn luminance_to_ev100_shows_middle_grey() {
        for nits in [0.01, 1.0, 1000.0] {
            let ev = ev100_of_luminance(nits);
            let shown = nits * crate::brdf::exposure(ev);
            assert!((shown - MIDDLE_GREY).abs() < 1e-6, "{nits}: {shown}");
        }
    }

    #[test]
    fn adaptation_moves_at_the_set_speeds_then_slows_down() {
        let step = |mut ev: f32, target: f32, seconds: f32| {
            for _ in 0..(seconds * 60.0).round() as u32 {
                ev = adapt(ev, target, 1.0 / 60.0);
            }
            ev
        };
        // Far from the target: linear, 3 EV/s up and 1 EV/s down.
        assert!((step(0.0, 10.0, 1.0) - 3.0).abs() < 1e-4);
        assert!((step(10.0, 0.0, 1.0) - 9.0).abs() < 1e-4);
        // Inside 1.5 EV: exponential, starting at the same speed, never past the target.
        let near = adapt(0.0, 1.5, 0.001);
        assert!((near - 0.003).abs() < 1e-4, "{near}");
        let mut ev = 0.0;
        for _ in 0..600 {
            ev = adapt(ev, 1.0, 1.0 / 60.0);
            assert!(ev <= 1.0);
        }
        assert!((ev - 1.0).abs() < 1e-4, "{ev}");
        // A long frame does not jump past the target either.
        assert_eq!(adapt(0.0, 2.0, 10.0), 2.0);
        assert_eq!(adapt(5.0, 5.0, 0.1), 5.0);
        assert_eq!(adapt(5.0, 9.0, 0.0), 5.0);
    }

    /// Runs the shader on a `width` x `height` HDR image filled with `rgb` (pre-exposed
    /// with `ev100`) and returns the target. `None` without a GPU.
    fn gpu_target(rgb: [f32; 3], ev100: f32, (width, height): (u32, u32)) -> Option<Option<f32>> {
        let instance = crate::renderer::create_instance();
        let gpu = pollster::block_on(crate::renderer::open_gpu(&instance, None)).ok()?;
        let (device, queue) = (gpu.device, gpu.queue);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let texel: Vec<u16> = [rgb[0], rgb[1], rgb[2], 1.0]
            .iter()
            .map(|&c| crate::probes::f32_to_f16(c))
            .collect();
        let pixels: Vec<u16> = texel.repeat((width * height) as usize);
        queue.write_texture(
            texture.as_image_copy(),
            bytemuck::cast_slice(&pixels),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 8),
                rows_per_image: Some(height),
            },
            texture.size(),
        );
        let view = texture.create_view(&Default::default());
        let mut meter = ExposureMeter::new(&device, &[&view]);
        let mut encoder = device.create_command_encoder(&Default::default());
        meter.encode(&queue, &mut encoder, (width, height), ev100, 0, None);
        queue.submit([encoder.finish()]);
        meter.after_submit();
        device.poll(wgpu::PollType::wait_indefinitely()).ok()?;
        assert!(meter.read(&device));
        Some(meter.target)
    }

    #[test]
    fn the_shader_meters_a_flat_image_at_its_ev100() {
        // Odd sizes, so the last workgroups are partly outside the image.
        for (nits, ev100) in [(5000.0, 15.0), (0.5, 5.25), (3.0e-3, -2.0), (40.0, 9.0)] {
            let pre_exposed = nits * crate::brdf::exposure(ev100);
            let Some(target) = gpu_target([pre_exposed; 3], ev100, (77, 45)) else {
                eprintln!("no GPU: skipped");
                return;
            };
            let expected = ev100_of_luminance(nits);
            let target = target.unwrap();
            // Half floats round the pixel by up to 2^-11, under 0.001 EV.
            assert!(
                (target - expected).abs() < MAX_SPLAT_ERROR + 0.001,
                "{nits} nits: {target} vs {expected}"
            );
        }
        // Black and blinding images meet the clamp.
        assert_eq!(
            gpu_target([0.0; 3], 15.0, (32, 32)).unwrap(),
            Some(MIN_EV100)
        );
        assert_eq!(
            gpu_target([60000.0; 3], 25.0, (32, 32)).unwrap(),
            Some(MAX_EV100)
        );
    }
}
