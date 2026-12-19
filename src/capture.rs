//! Capture mode: draws one frame into an offscreen texture and saves it as a PNG.
//! No window is opened.
//!
//! The model's angle comes from the time we pass in, not from a clock, so the same
//! flags give the same picture on every run. Later changes compare against such
//! pictures (golden images in `tests/golden/`).

use std::path::Path;
use std::sync::mpsc;

use crate::renderer::{self, Renderer};

// 8 bits per channel, red-green-blue-alpha in that order, which is the byte order a
// PNG wants. "Srgb" means the GPU turns the shader's linear colours into sRGB when it
// stores them, the same as the window's surface does, so the saved image matches the
// screen. PNG files hold sRGB values too, so the bytes can be saved as they are.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const BYTES_PER_PIXEL: u32 = 4;

/// Draws one frame of `width` x `height` pixels at `time_seconds` and saves it to `path` as a PNG.
pub fn capture(path: &Path, width: u32, height: u32, time_seconds: f32) -> Result<(), String> {
    // No window, so no surface: any GPU will do.
    let instance = renderer::create_instance();
    let gpu = pollster::block_on(renderer::open_gpu(&instance, None))?;

    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    // The image we draw into. RENDER_ATTACHMENT lets a render pass draw into it, and
    // COPY_SRC lets us copy it into a buffer afterwards.
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("capture texture"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

    // When the GPU copies a texture into a buffer, each row in the buffer must start
    // at a multiple of 256 bytes (COPY_BYTES_PER_ROW_ALIGNMENT). So we pad each row
    // up to that size, and remove the padding again after reading the buffer.
    let unpadded_bytes_per_row = width * BYTES_PER_PIXEL;
    let padded_bytes_per_row = unpadded_bytes_per_row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;

    // A buffer the CPU can read. GPU memory that the GPU draws into fast is usually
    // not readable by the CPU, so we copy the image into this buffer first.
    // MAP_READ means the CPU may map (read) it, COPY_DST means we may copy into it.
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("capture readback buffer"),
        size: padded_bytes_per_row as u64 * height as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    // The renderer takes ownership of the device and queue. We reach them
    // through `renderer.device` and `renderer.queue` from now on.
    let mut renderer = Renderer::new(gpu.device, gpu.queue, FORMAT, width, height)?;
    renderer.draw(&view, time_seconds);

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
        size,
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
