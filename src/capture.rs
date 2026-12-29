//! The offscreen modes, which open no window:
//! - capture: draws one frame into an offscreen texture and saves it as a PNG, and
//!   with `--capture-hdr` the frame before tone mapping as raw HDR.
//! - bench: draws many frames into an offscreen texture and prints how long they took.
//! - reference: renders one frame with the CPU path tracer (`trace.rs`), no GPU.
//!
//! The same flags give the same picture on every run. Later changes compare against
//! such pictures (golden images in `tests/golden/`).

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Instant;

use crate::brdf;
use crate::camera::Camera;
use crate::environment::Environment;
use crate::math::{Mat4, Vec3};
use crate::parallel;
use crate::probes::ProbeSetup;
use crate::renderer::{self, Effects, Renderer};
use crate::scene::Scene;
use crate::taa;
use crate::timing::{self, GpuFrameTimes};
use crate::tonemap::{self, Tone};
use crate::trace;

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

// The frame time bench tells auto exposure, so every run adapts the same way: 60 FPS.
const BENCH_FRAME_SECONDS: f32 = 1.0 / 60.0;

/// What both offscreen modes need: a renderer and a texture for it to draw into.
struct Offscreen {
    renderer: Renderer,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    /// For example "NVIDIA GeForce RTX 3090 | Vulkan | driver 617.24".
    gpu_label: String,
}

/// Opens a GPU and sets up a renderer that draws into an offscreen texture of
/// `width` x `height` pixels, with `scene` and the sky `env` uploaded, and the
/// exposure and tone mapping set to `tone`, the effects to `effects`, and the probes
/// of `probes`.
fn open_offscreen(
    scene: &Scene,
    width: u32,
    height: u32,
    (tone, effects): (Tone, Effects),
    env: &Environment,
    probes: ProbeSetup,
) -> Result<Offscreen, String> {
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
    let mut renderer = Renderer::new(
        gpu.device,
        gpu.queue,
        FORMAT,
        (width, height),
        scene,
        env,
        probes,
    )?;
    renderer.set_tone(tone);
    renderer.set_effects(effects);
    Ok(Offscreen {
        renderer,
        texture,
        view,
        gpu_label: gpu.label,
    })
}

/// Draws one frame of `scene`, `width` x `height` pixels, seen from `camera`, tone
/// mapped with `tone`, drawn with `effects` and lit by the sky `env`, its sun and
/// `probes`. Saves it to
/// `png` as a PNG, and the frame before tone mapping to `hdr` (see `write_hdr`), for
/// each one that is given. With auto exposure, `Renderer::settle_exposure` meters a
/// few frames first, and with TAA `taa::CONVERGE_FRAMES` frames are drawn at the
/// pose and the last is kept, so two captures with the same flags are byte-identical.
pub fn capture(
    scene: &Scene,
    env: &Environment,
    probes: ProbeSetup,
    (png, hdr): (Option<&Path>, Option<&Path>),
    (width, height): (u32, u32),
    camera: &Camera,
    look: (Tone, Effects),
) -> Result<(), String> {
    let Offscreen {
        mut renderer,
        texture,
        view,
        ..
    } = open_offscreen(scene, width, height, look, env, probes)?;
    renderer.settle_exposure(camera)?;
    converge(&mut renderer, &view, camera);
    renderer.draw(&view, camera, 0.0);

    if let Some(path) = png {
        let pixels = read_texture(&renderer, &texture, BYTES_PER_PIXEL)?;
        image::save_buffer_with_format(
            path,
            &pixels,
            width,
            height,
            image::ExtendedColorType::Rgba8,
            image::ImageFormat::Png,
        )
        .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    }
    if let Some(path) = hdr {
        write_hdr(path, width, height, &read_hdr(&renderer)?)?;
    }
    Ok(())
}

/// With TAA, draws `taa::CONVERGE_FRAMES - 1` frames from `camera`, so the next one
/// is the last of `CONVERGE_FRAMES` at that pose: a sharp, still frame. Without TAA
/// every frame is the same, so it draws none.
fn converge(renderer: &mut Renderer, view: &wgpu::TextureView, camera: &Camera) {
    if renderer.effects().taa {
        for _ in 1..taa::CONVERGE_FRAMES {
            renderer.draw(view, camera, 0.0);
        }
    }
}

/// `--pan N,yaw,side`, `--downsample D` and `--pan-ages`: a camera path for the
/// motion checks of TAA.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pan {
    /// How many frames are drawn and saved.
    pub frames: u32,
    /// How far the camera turns each frame, in degrees (yaw).
    pub yaw_degrees: f32,
    /// How far the camera moves each frame along its right, in scene units.
    pub side: f32,
    /// Each D x D block of the frame becomes one pixel of the saved image.
    pub downsample: u32,
    /// Also save each pixel's age: frames since its surface came into view.
    pub ages: bool,
}

/// Pixel ages saturate here: the surface was in view before the pan started.
const OLDEST: u8 = u8::MAX;

/// Draws `pan.frames` frames of `scene`, seen from `camera` turned by `yaw_degrees`
/// and moved by `side` per frame, and saves frame `i` as `<prefix>_<iii>.png`. Each
/// frame is the HDR image before tone mapping (with TAA, the resolved one), averaged
/// over `downsample` x `downsample` blocks and tone mapped on the CPU with `look`'s
/// tone, as `reference` does, so a frame drawn at twice the size and averaged (2x2
/// supersampling) goes through the same steps as one drawn at the saved size. Use a
/// manual EV100: auto exposure would adapt along the path. With TAA the camera first
/// stays at the start pose for `taa::CONVERGE_FRAMES` frames, as a still capture does.
///
/// With `pan.ages`, also saves `<prefix>_<iii>.age.png`: for each pixel, how many
/// frames its surface has been in view (0 on the frame it came out from behind
/// something nearer, `OLDEST` for surfaces in view since the first frame), from the
/// depth buffer and the CPU copy of the TAA reprojection. With TAA on the depth is
/// jittered; use `--aa off` for exact ages.
#[allow(clippy::too_many_arguments)]
pub fn pan(
    scene: &Scene,
    env: &Environment,
    probes: ProbeSetup,
    prefix: &Path,
    pan: &Pan,
    (width, height): (u32, u32),
    camera: &Camera,
    look: (Tone, Effects),
) -> Result<(), String> {
    let Offscreen {
        mut renderer, view, ..
    } = open_offscreen(scene, width, height, look, env, probes)?;
    renderer.settle_exposure(camera)?;
    converge(&mut renderer, &view, camera);
    let stem = prefix
        .file_stem()
        .ok_or("--capture needs a file name")?
        .to_string_lossy()
        .into_owned();
    let path = |i: u32, suffix: &str| prefix.with_file_name(format!("{stem}_{i:03}{suffix}.png"));
    let (out_width, out_height) = (width / pan.downsample, height / pan.downsample);
    // The last frame's depth, unjittered view-projection and pixel ages.
    let mut last: Option<(Vec<f32>, Mat4, Vec<u8>)> = None;
    for i in 0..pan.frames {
        let step = i as f32;
        let pose = Camera::new(
            camera.position + camera.right() * (pan.side * step),
            camera.yaw + (pan.yaw_degrees * step).to_radians(),
            camera.pitch,
        );
        renderer.draw(&view, &pose, 0.0);

        let hdr = read_hdr(&renderer)?;
        let tone = look.0;
        let rows: Vec<Vec<u8>> = parallel::map(&(0..out_height).collect::<Vec<u32>>(), |&y| {
            let mut row = Vec::with_capacity(out_width as usize * 3);
            for x in 0..out_width {
                let mut sum = [0.0f32; 3];
                for sy in 0..pan.downsample {
                    for sx in 0..pan.downsample {
                        let p = hdr[((y * pan.downsample + sy) * width + x * pan.downsample + sx)
                            as usize];
                        for (s, v) in sum.iter_mut().zip(p) {
                            *s += v;
                        }
                    }
                }
                let n = (pan.downsample * pan.downsample) as f32;
                let mapped = tone.map(sum.map(|s| s / n));
                row.extend(mapped.map(tonemap::srgb_encode));
            }
            row
        });
        save_png(
            &path(i, ""),
            &rows.concat(),
            (out_width, out_height),
            image::ExtendedColorType::Rgb8,
        )?;

        if pan.ages {
            let bytes = read_texture(&renderer, renderer.depth_texture(), 4)?;
            let depth: Vec<f32> = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&b| f32::from_le_bytes(b))
                .collect();
            let frame = taa::View {
                camera: pose,
                fov_y: renderer::FOV_Y_DEGREES.to_radians(),
                near_far: (renderer::NEAR, renderer::FAR),
                size: (width, height),
            };
            let ages = match &last {
                None => vec![OLDEST; depth.len()],
                Some((last_depth, last_view_proj, last_ages)) => {
                    pixel_ages(&frame, &depth, last_depth, last_view_proj, last_ages)
                }
            };
            save_png(
                &path(i, ".age"),
                &ages,
                (width, height),
                image::ExtendedColorType::L8,
            )?;
            last = Some((depth, frame.view_proj(), ages));
        }
    }
    println!(
        "Saved {} to {} ({out_width}x{out_height})",
        path(0, "").display(),
        path(pan.frames - 1, "").display()
    );
    Ok(())
}

/// Each pixel's age in the frame `frame` with depth buffer `depth`: 0 where its
/// surface was hidden in the last frame (depth `last_depth`, drawn with
/// `last_view_proj`), behind something nearer at all four pixels around its
/// reprojected position, or off screen; otherwise the age of the last frame's pixel
/// nearest to that position, plus 1.
fn pixel_ages(
    frame: &taa::View,
    depth: &[f32],
    last_depth: &[f32],
    last_view_proj: &Mat4,
    last_ages: &[u8],
) -> Vec<u8> {
    let (width, height) = frame.size;
    let near_far = frame.near_far;
    let mut ages = Vec::with_capacity(depth.len());
    for y in 0..height {
        for x in 0..width {
            let d = depth[(y * width + x) as usize];
            let pixel = [x as f32 + 0.5, y as f32 + 0.5];
            let ([px, py], w) = taa::reproject(frame, last_view_proj, pixel, d);
            if w <= 0.0 || px < 0.0 || py < 0.0 || px > width as f32 || py > height as f32 {
                ages.push(0);
                continue;
            }
            // The last-frame pixels a bilinear read at the position touches (one to four),
            // and the nearest one.
            let (fx, fy) = (px - 0.5, py - 0.5);
            let clamp_x = |v: f32| (v.max(0.0) as u32).min(width - 1);
            let clamp_y = |v: f32| (v.max(0.0) as u32).min(height - 1);
            let footprint = [
                (clamp_x(fx.floor()), clamp_y(fy.floor())),
                (clamp_x(fx.ceil()), clamp_y(fy.floor())),
                (clamp_x(fx.floor()), clamp_y(fy.ceil())),
                (clamp_x(fx.ceil()), clamp_y(fy.ceil())),
            ];
            let last_at = |(lx, ly): (u32, u32)| last_depth[(ly * width + lx) as usize];
            let hidden = if d >= 1.0 {
                // Sky now: hidden if no pixel around showed sky.
                footprint.iter().all(|&p| last_at(p) < 1.0)
            } else {
                let limit = w * (1.0 - taa::UNCOVERED_RATIO);
                footprint
                    .iter()
                    .all(|&p| last_at(p) < 1.0 && taa::view_distance(last_at(p), near_far) < limit)
            };
            let nearest = (clamp_x(fx.round()), clamp_y(fy.round()));
            let age = if hidden {
                0
            } else {
                last_ages[(nearest.1 * width + nearest.0) as usize].saturating_add(1)
            };
            ages.push(age);
        }
    }
    ages
}

/// Saves `pixels` as a PNG of `size` pixels in `color` layout.
fn save_png(
    path: &Path,
    pixels: &[u8],
    (width, height): (u32, u32),
    color: image::ExtendedColorType,
) -> Result<(), String> {
    image::save_buffer_with_format(path, pixels, width, height, color, image::ImageFormat::Png)
        .map_err(|e| format!("failed to write {}: {e}", path.display()))
}

/// The renderer's last frame before tone mapping (`Renderer::hdr_texture`, half
/// floats) as RGBA f32 per pixel.
fn read_hdr(renderer: &Renderer) -> Result<Vec<[f32; 4]>, String> {
    let bytes = read_texture(renderer, renderer.hdr_texture(), 8)?;
    Ok(bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|p| [0, 1, 2, 3].map(|k| f16_to_f32(u16::from_le_bytes([p[2 * k], p[2 * k + 1]]))))
        .collect())
}

/// Copies `texture` (one mip, the renderer's size) into memory the CPU can read and
/// returns its rows, tightly packed, `bytes_per_pixel` bytes per pixel. Waits for the
/// GPU, so it runs after every draw submitted before it.
fn read_texture(
    renderer: &Renderer,
    texture: &wgpu::Texture,
    bytes_per_pixel: u32,
) -> Result<Vec<u8>, String> {
    let size = texture.size();
    // When the GPU copies a texture into a buffer, each row in the buffer must start
    // at a multiple of 256 bytes (COPY_BYTES_PER_ROW_ALIGNMENT). So we pad each row
    // up to that size, and remove the padding again after reading the buffer.
    let unpadded_bytes_per_row = size.width * bytes_per_pixel;
    let padded_bytes_per_row = unpadded_bytes_per_row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;

    // A buffer the CPU can read. GPU memory that the GPU draws into fast is usually
    // not readable by the CPU, so we copy the image into this buffer first.
    // MAP_READ means the CPU may map (read) it, COPY_DST means we may copy into it.
    let readback = renderer.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("capture readback buffer"),
        size: padded_bytes_per_row as u64 * size.height as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    // The queue runs work in the order it was submitted, so this copy runs after
    // the draw.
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
                rows_per_image: Some(size.height),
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
    let mut pixels = Vec::with_capacity((unpadded_bytes_per_row * size.height) as usize);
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
    Ok(pixels)
}

/// A 16-bit IEEE half float as an f32 (exact: every half is an f32).
pub(crate) fn f16_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((h >> 10) & 0x1f);
    let mantissa = f32::from(h & 0x3ff);
    match exponent {
        // Subnormal: no hidden 1 bit.
        0 => sign * mantissa * 2f32.powi(-24),
        31 if mantissa == 0.0 => sign * f32::INFINITY,
        31 => f32::NAN,
        _ => sign * (1.0 + mantissa / 1024.0) * 2f32.powi(exponent - 15),
    }
}

/// Writes a raw HDR image: width and height as little-endian u32, then RGBA as
/// little-endian f32, row by row from the top. Not the Radiance format of `--env`:
/// the phase 3 tools (`imgcheck tonemap`, `down`, `autoev`) read this one.
fn write_hdr(path: &Path, width: u32, height: u32, pixels: &[[f32; 4]]) -> Result<(), String> {
    let mut bytes = Vec::with_capacity(8 + pixels.len() * 16);
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    for value in pixels.iter().flatten() {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    std::fs::write(path, bytes).map_err(|e| format!("failed to write {}: {e}", path.display()))
}

/// Renders `scene` with the CPU path tracer at `width` x `height` pixels and `spp`
/// samples per pixel, seen from `camera` and lit by `env` and its sun, pre-exposed
/// with `tone.ev100`. Writes three files and returns their paths: `out` (a PNG tone
/// mapped with `tone`), `out` with the extension `.hdr` (all light, raw HDR) and
/// with `.emul.hdr` (the renderer's light model, `trace::Render::emul`).
pub fn reference(
    scene: &Scene,
    out: &Path,
    (width, height): (u32, u32),
    spp: u32,
    camera: &Camera,
    tone: Tone,
    env: &Environment,
) -> Result<Vec<PathBuf>, String> {
    let world = trace::World::new(scene, env, brdf::exposure(tone.ev100.fixed_or_default()));
    let render = world.render(camera, width, height, spp);
    let rgba =
        |light: &[Vec3]| -> Vec<[f32; 4]> { light.iter().map(|c| [c.x, c.y, c.z, 1.0]).collect() };
    let (hdr, emul) = (out.with_extension("hdr"), out.with_extension("emul.hdr"));
    write_hdr(&hdr, width, height, &rgba(&render.full))?;
    write_hdr(&emul, width, height, &rgba(&render.emul))?;
    let png: Vec<u8> = render
        .full
        .iter()
        .flat_map(|c| {
            let [r, g, b] = tone.map([c.x, c.y, c.z]).map(tonemap::srgb_encode);
            [r, g, b, 255]
        })
        .collect();
    image::save_buffer_with_format(
        out,
        &png,
        width,
        height,
        image::ExtendedColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .map_err(|e| format!("failed to write {}: {e}", out.display()))?;
    Ok(vec![out.to_path_buf(), hdr, emul])
}

/// Draws `frames` frames of `scene`, `width` x `height` pixels, seen from `camera` and
/// tone mapped with `tone`, drawn with `effects` and lit by the sky `env` and
/// `probes`, after some warm-up
/// frames, and prints the median, p95 and max time per frame: on the GPU (whole
/// frame and each pass) and on the CPU.
///
/// Each frame waits for the GPU to finish before the next one starts. That is slower
/// than a real app, but it means every frame's timestamps can be read at once, and the
/// CPU time covers the whole frame, from `draw` until the GPU is done.
///
/// With `heater`, a `Heater` dispatch runs after each frame is done and timed, so the
/// GPU holds its clock between frames even while other programs load the CPU.
pub fn bench(
    scene: &Scene,
    env: &Environment,
    probes: ProbeSetup,
    (frames, heater): (u32, bool),
    (width, height): (u32, u32),
    camera: &Camera,
    look: (Tone, Effects),
) -> Result<(), String> {
    let Offscreen {
        mut renderer,
        view,
        gpu_label,
        ..
    } = open_offscreen(scene, width, height, look, env, probes)?;
    renderer.settle_exposure(camera)?;
    let heater = heater.then(|| Heater::new(&renderer.device));
    let wait = |renderer: &Renderer| {
        renderer
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .map(|_| ())
            .map_err(|e| format!("waiting for the GPU failed: {e}"))
    };

    let mut cpu_ms = Vec::with_capacity(frames as usize);
    let mut gpu_times: Vec<GpuFrameTimes> = Vec::with_capacity(frames as usize);
    for i in 0..WARM_UP_FRAMES + frames {
        let start = Instant::now();
        renderer.draw(&view, camera, BENCH_FRAME_SECONDS);
        // Block until the GPU has finished this frame, and the timestamp buffer is mapped.
        wait(&renderer)?;
        let cpu = start.elapsed().as_secs_f64() * 1000.0;
        let gpu = renderer.gpu_times();
        if let Some(heater) = &heater {
            heater.run(&renderer.device, &renderer.queue);
            wait(&renderer)?;
        }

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

/// How many times each heater thread runs its 4 multiply-adds. 20,000 keeps the RTX
/// 3090 busy for about 1 ms per frame, which held its clock in the phase 3 prototype.
const HEATER_ITERATIONS: u32 = 20_000;
const HEATER_WORKGROUPS: u32 = 4096;

/// A compute pass that only does arithmetic, run between bench frames and outside
/// every timed pass. Without it the GPU drops to idle clocks between frames when
/// the CPU is busy with other work, and the same exe read anything from 0.49 to
/// 7.65 ms per frame in the phase 3 prototype.
struct Heater {
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
}

impl Heater {
    fn new(device: &wgpu::Device) -> Heater {
        // The write that can't happen keeps the compiler from removing the loop.
        let source = format!(
            "@group(0) @binding(0) var<storage, read_write> buf: array<u32>;
             @compute @workgroup_size(64)
             fn heat(@builtin(global_invocation_id) id: vec3<u32>) {{
                 var a = f32(buf[0] & 1u) + f32(id.x) * 1e-7;
                 var b = a + 0.5; var c = a + 0.25; var d = a + 0.125;
                 for (var i = 0u; i < {HEATER_ITERATIONS}u; i++) {{
                     a = fma(a, 0.9999, 0.0001); b = fma(b, 0.9999, 0.0001);
                     c = fma(c, 0.9999, 0.0001); d = fma(d, 0.9999, 0.0001);
                 }}
                 if a + b + c + d == 12345.0 {{ buf[1] = id.x; }}
             }}"
        );
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("heater"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("heater"),
            layout: None,
            module: &module,
            entry_point: Some("heat"),
            compilation_options: Default::default(),
            cache: None,
        });
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("heater"),
            size: 256,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("heater"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            }],
        });
        println!("Bench heater: {HEATER_ITERATIONS} iterations after each frame");
        Heater { pipeline, group }
    }

    fn run(&self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.group, &[]);
            pass.dispatch_workgroups(HEATER_WORKGROUPS, 1, 1);
        }
        queue.submit([encoder.finish()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats_convert_exactly() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0xc000), -2.0);
        assert_eq!(f16_to_f32(0x3555), 0.333_251_95);
        assert_eq!(f16_to_f32(0x7bff), 65504.0);
        assert_eq!(f16_to_f32(0x0001), 2f32.powi(-24));
        assert_eq!(f16_to_f32(0x7c00), f32::INFINITY);
        assert!(f16_to_f32(0x7e00).is_nan());
    }

    #[test]
    fn write_hdr_writes_the_size_then_little_endian_floats() {
        let path = std::env::temp_dir().join(format!("write_hdr_test_{}.hdr", std::process::id()));
        write_hdr(&path, 2, 1, &[[1.0, 2.0, 3.0, 4.0], [0.5, 0.0, -1.0, 1.0]]).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(bytes.len(), 8 + 2 * 16);
        assert_eq!(&bytes[0..8], &[2, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(&bytes[8..12], &1.0f32.to_le_bytes());
        assert_eq!(&bytes[32..36], &(-1.0f32).to_le_bytes());
    }
    #[test]
    fn pixel_ages_restart_where_a_surface_was_hidden() {
        use crate::renderer::{FAR, NEAR};
        let (width, height) = (32, 16);
        let frame = taa::View {
            camera: Camera::new(Vec3::new(0.0, 0.0, 0.0), 0.0, 0.0),
            fov_y: 45f32.to_radians(),
            near_far: (NEAR, FAR),
            size: (width, height),
        };
        // The depth buffer value of a surface `distance` in front of the camera.
        let depth_at = |distance: f32| (FAR - NEAR * FAR / distance) / (FAR - NEAR);
        assert!((taa::view_distance(depth_at(5.0), (NEAR, FAR)) - 5.0).abs() < 1e-3);
        // Last frame: a wall 5 units away, a column 1 unit away over x 10 to 13, and
        // sky over x 20 to 23. This frame, the same camera sees the wall everywhere.
        let last_depth: Vec<f32> = (0..width * height)
            .map(|i| match i % width {
                10..=13 => depth_at(1.0),
                20..=23 => 1.0,
                _ => depth_at(5.0),
            })
            .collect();
        let depth = vec![depth_at(5.0); (width * height) as usize];
        let last_ages = vec![7u8; (width * height) as usize];
        let ages = pixel_ages(&frame, &depth, &last_depth, &frame.view_proj(), &last_ages);
        for (i, &age) in ages.iter().enumerate() {
            // Behind the column the wall was hidden; where the sky was, it was not (the
            // sky is behind it).
            let expected = if (10..=13).contains(&(i as u32 % width)) {
                0
            } else {
                8
            };
            assert_eq!(age, expected, "pixel {i}");
        }
        // Sky now where the wall was: hidden, so age 0; the oldest age stays.
        let sky = vec![1.0; (width * height) as usize];
        let oldest = vec![OLDEST; (width * height) as usize];
        let ages = pixel_ages(&frame, &sky, &last_depth, &frame.view_proj(), &oldest);
        for (i, &age) in ages.iter().enumerate() {
            let expected = if (20..=23).contains(&(i as u32 % width)) {
                OLDEST
            } else {
                0
            };
            assert_eq!(age, expected, "pixel {i}");
        }
    }
}
