//! The offscreen modes, which open no window:
//! - capture: draws one frame into an offscreen texture and saves it as a PNG.
//! - bench: draws many frames into an offscreen texture and prints how long they took.
//!
//! The model's angle comes from the time we pass in, not from a clock, so the same
//! flags give the same picture on every run. Later changes compare against such
//! pictures (golden images in `tests/golden/`).

use std::path::Path;
use std::sync::mpsc;
use std::time::Instant;

use crate::camera::Camera;
use crate::renderer::{self, Renderer};
use crate::scene::Scene;
use crate::timing::{self, GpuFrameTimes};
use crate::tonemap::Tone;

// 8 bits per channel, red-green-blue-alpha in that order, which is the byte order a
// PNG wants. "Srgb" means the GPU turns the shader's linear colours into sRGB when it
// stores them, the same as the window's surface does, so the saved image matches the
// screen. PNG files hold sRGB values too, so the bytes can be saved as they are.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const BYTES_PER_PIXEL: u32 = 4;

// Bench mode draws this many frames before it starts measuring. The first frames are
// slower (the driver finishes setting things up, caches fill, clocks rise), and we
// want the steady speed.
const WARM_UP_FRAMES: u32 = 60;

/// What both offscreen modes need: a renderer and a texture for it to draw into.
struct Offscreen {
    renderer: Renderer,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    /// For example "NVIDIA GeForce RTX 3090 | Vulkan | driver 617.24".
    gpu_label: String,
}

/// Opens a GPU and sets up a renderer that draws into an offscreen texture of
/// `width` x `height` pixels, with `scene` uploaded and the tone mapping set to `tone`.
fn open_offscreen(scene: &Scene, width: u32, height: u32, tone: Tone) -> Result<Offscreen, String> {
    // No window, so no surface: any GPU will do.
    let instance = renderer::create_instance();
    let gpu = pollster::block_on(renderer::open_gpu(&instance, None))?;

    // The image we draw into. RENDER_ATTACHMENT lets a render pass draw into it, and
    // COPY_SRC lets us copy it into a buffer afterwards.
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen texture"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

    // The renderer takes ownership of the device and queue. We reach them
    // through `renderer.device` and `renderer.queue` from now on.
    let mut renderer = Renderer::new(gpu.device, gpu.queue, FORMAT, width, height, scene)?;
    renderer.set_tone(tone);
    Ok(Offscreen {
        renderer,
        texture,
        view,
        gpu_label: gpu.label,
    })
}

/// Draws one frame of `scene`, `width` x `height` pixels, seen from `camera` at
/// `time_seconds`, tone mapped with `tone`, and saves it
/// to `path` as a PNG.
pub fn capture(
    scene: &Scene,
    path: &Path,
    width: u32,
    height: u32,
    time_seconds: f32,
    camera: &Camera,
    tone: Tone,
) -> Result<(), String> {
    let Offscreen {
        mut renderer,
        texture,
        view,
        ..
    } = open_offscreen(scene, width, height, tone)?;

    // When the GPU copies a texture into a buffer, each row in the buffer must start
    // at a multiple of 256 bytes (COPY_BYTES_PER_ROW_ALIGNMENT). So we pad each row
    // up to that size, and remove the padding again after reading the buffer.
    let unpadded_bytes_per_row = width * BYTES_PER_PIXEL;
    let padded_bytes_per_row = unpadded_bytes_per_row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;

    // A buffer the CPU can read. GPU memory that the GPU draws into fast is usually
    // not readable by the CPU, so we copy the image into this buffer first.
    // MAP_READ means the CPU may map (read) it, COPY_DST means we may copy into it.
    let readback = renderer.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("capture readback buffer"),
        size: padded_bytes_per_row as u64 * height as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    renderer.draw(&view, time_seconds, camera);

    // Copy the image into the buffer. The queue runs work in the order it was
    // submitted, so this copy runs after the draw above.
    let mut encoder = renderer
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("capture copy encoder"),
        });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_bytes_per_row),
                rows_per_image: Some(height),
            },
        },
        texture.size(),
    );
    renderer.queue.submit([encoder.finish()]);

    // Ask wgpu to map the buffer for reading. This only starts the request: wgpu
    // calls our closure later, once the GPU is done. The closure sends the result
    // through a channel, so we can pick it up here.
    let (sender, receiver) = mpsc::channel();
    readback.map_async(wgpu::MapMode::Read, .., move |result| {
        // If the receiver is gone there is no one to tell, so ignore the error.
        let _ = sender.send(result);
    });
    // Block until the GPU has finished all the work we submitted. This is also
    // when wgpu runs the closure above.
    renderer
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| format!("waiting for the GPU failed: {e}"))?;
    receiver
        .recv()
        .map_err(|e| format!("the buffer map callback never ran: {e}"))?
        .map_err(|e| format!("failed to map the readback buffer: {e}"))?;

    // Copy the rows out of the mapped buffer, leaving out each row's padding.
    let mut pixels = Vec::with_capacity((unpadded_bytes_per_row * height) as usize);
    {
        // `mapped` borrows the buffer's memory. The block ends that borrow,
        // because the buffer can't be unmapped while we still look at it.
        let mapped = readback
            .get_mapped_range(..)
            .map_err(|e| format!("failed to read the readback buffer: {e}"))?;
        for row in mapped.chunks_exact(padded_bytes_per_row as usize) {
            pixels.extend_from_slice(&row[..unpadded_bytes_per_row as usize]);
        }
    }
    readback.unmap();

    image::save_buffer_with_format(
        path,
        &pixels,
        width,
        height,
        image::ExtendedColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .map_err(|e| format!("failed to write {}: {e}", path.display()))
}

/// Draws `frames` frames of `scene`, `width` x `height` pixels, seen from `camera` and
/// tone mapped with `tone`, after
/// some warm-up frames, and
/// prints the median, p95 and max time per frame: on the GPU (whole frame and each
/// pass) and on the CPU.
///
/// Each frame waits for the GPU to finish before the next one starts. That is slower
/// than a real app, but it means every frame's timestamps can be read at once, and the
/// CPU time covers the whole frame, from `draw` until the GPU is done.
pub fn bench(
    scene: &Scene,
    frames: u32,
    width: u32,
    height: u32,
    camera: &Camera,
    tone: Tone,
) -> Result<(), String> {
    let Offscreen {
        mut renderer,
        view,
        gpu_label,
        ..
    } = open_offscreen(scene, width, height, tone)?;

    let mut cpu_ms = Vec::with_capacity(frames as usize);
    let mut gpu_times: Vec<GpuFrameTimes> = Vec::with_capacity(frames as usize);
    for i in 0..WARM_UP_FRAMES + frames {
        let start = Instant::now();
        // The same clock as the window at 60 FPS, so the teapot turns as it does there.
        renderer.draw(&view, i as f32 / 60.0, camera);
        // Block until the GPU has finished this frame, and the timestamp buffer is mapped.
        renderer
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| format!("waiting for the GPU failed: {e}"))?;
        let cpu = start.elapsed().as_secs_f64() * 1000.0;
        let gpu = renderer.gpu_times();

        if i < WARM_UP_FRAMES {
            continue;
        }
        cpu_ms.push(cpu);
        if renderer.has_gpu_timer() {
            // We waited for the GPU above, so a missing result is a bug, not a slow GPU.
            gpu_times.push(gpu.ok_or(format!("frame {i}: no GPU timestamps came back"))?);
        }
    }

    println!("bench: {frames} frames at {width}x{height} on {gpu_label}");
    if renderer.has_gpu_timer() {
        let frame_ms: Vec<f64> = gpu_times.iter().map(|t| t.frame).collect();
        println!("gpu frame ms: {}", stats_text(&frame_ms)?);
        // Every frame times the same passes in the same order, so pass `k` of each
        // frame is the same pass.
        for (k, (name, _)) in gpu_times[0].passes.iter().enumerate() {
            let pass_ms: Vec<f64> = gpu_times.iter().map(|t| t.passes[k].1).collect();
            println!("gpu pass {name} ms: {}", stats_text(&pass_ms)?);
        }
    } else {
        println!("gpu frame ms: unsupported");
    }
    println!("cpu frame ms: {}", stats_text(&cpu_ms)?);
    Ok(())
}

/// Formats samples as "median X p95 Y max Z", with 4 decimals.
fn stats_text(samples: &[f64]) -> Result<String, String> {
    let s = timing::summarize(samples).ok_or("no frames were measured")?;
    Ok(format!(
        "median {:.4} p95 {:.4} max {:.4}",
        s.median, s.p95, s.max
    ))
}
