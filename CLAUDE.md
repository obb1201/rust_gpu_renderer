# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project goal

The owner is learning Rust and building a GPU renderer in it. Treat this as a learning project: when introducing Rust concepts (ownership, lifetimes, traits, etc.) or GPU concepts, briefly explain the why, and prefer simple, idiomatic code over clever abstractions.

## Working rules

- Write in clear, simple English, in code comments, docs and replies.
- If a requirement is unclear, ask the user key questions before proceeding.
- Record changes in the change log in the `docs/` folder (`docs/CHANGELOG.md`). Add an entry whenever you make a notable change.

## Current state

A Cargo binary project named `rust_gpu_renderer` (edition 2024). It opens a window, loads a model from an OBJ file (`assets/teapot.obj`) with a hand-written reader, and draws it spinning with wgpu, lit by one directional light (vertex and index buffers, a uniform buffer for the matrices, a depth buffer, back-face culling). With `--capture` it draws one frame to a PNG instead, without a window. Tested on Windows 11 (MSVC toolchain, RTX 3090) with both the Vulkan and DX12 backends.

Dependencies: `wgpu` 30, `winit` 0.30, `pollster` (runs async setup code), `bytemuck` (turns vertex data into bytes), `image` (PNG only, for writing captures), `env_logger` and `log`. wgpu 30 changed several APIs compared with older tutorials. For example, frames are shown with `queue.present(frame)`, `get_current_texture()` returns a `CurrentSurfaceTexture` enum, `VertexState::buffers` takes `Option<VertexBufferLayout>` items, `PipelineLayoutDescriptor::bind_group_layouts` takes `Option<&BindGroupLayout>` items, and `DepthStencilState`'s `depth_write_enabled` and `depth_compare` are `Option`s.

No math library: the owner chose a small hand-written `Mat4` in `src/math.rs` to learn how the matrices work. Extend it when new math is needed rather than adding `glam` or `cgmath`. In the same spirit, the OBJ reader in `src/obj.rs` is hand-written (no `tobj`). Check the crate source in `~/.cargo/registry/src` when unsure.

## Commands

- `cargo build`: compile
- `cargo run`: compile and run
- `$env:WGPU_BACKEND="vulkan"; cargo run` (PowerShell): force a backend (`vulkan`, `dx12`, `metal`, `gl`). The chosen GPU and backend are printed at startup.
- `cargo run -- --capture out.png [--size WxH] [--time SECONDS]`: draw one frame to a PNG without a window (defaults 800x600, time 0) and exit. Bad arguments exit with code 2, a failed capture with code 1.
- `cargo run --release -- --bench <frames> [--size WxH]`: draw 60 warm-up frames, then `<frames>` timed frames, without a window, and print the median, p95 and max milliseconds per frame on the GPU (whole frame and each pass) and on the CPU. Use a release build for numbers you compare. `--time` is not allowed with `--bench`, and `--bench` can't be combined with `--capture`. Prints `gpu frame ms: unsupported` when the GPU has no timestamp queries.
- `cargo test`: run all tests. `cargo test <name>` runs tests whose name contains `<name>`.
- `cargo clippy`: lint
- `cargo fmt`: format code

## Architecture

Decided:

- Must be cross-platform.
- The owner wants to learn three GPU APIs: wgpu, Vulkan and DX12.
- Start with **wgpu**. wgpu runs on top of Vulkan, DX12 and Metal, so one codebase works everywhere, and the backend can be picked at startup (for example Vulkan or DX12 on Windows).
- Plan (option B): wgpu first, then a raw Vulkan backend (`ash`), then a raw DX12 backend (`windows` crate). Later these will sit behind one shared Rust trait. Don't add that trait until the second backend exists.
- Windowing: `winit` 0.30, using the `ApplicationHandler` trait. Shaders: WGSL.

Code layout:

- `src/main.rs`: reads the command-line flags by hand into a `Mode` (window, capture or bench). In window mode it creates the window and handles winit events (resize, redraw, close).
- `src/renderer.rs`: all the drawing code. `create_instance` and `open_gpu` pick the GPU and open the device (shared by all modes). `Renderer` only draws: `Renderer::new` takes the device, queue, color format and size, builds the pipeline and buffers and loads the model, and `draw(view, time_seconds)` draws one frame into any texture view. It knows nothing about windows. `open_gpu` asks for `TIMESTAMP_QUERY` only when the adapter has it, and `Renderer` then owns a `GpuTimer` that times each pass; `gpu_times()` returns the latest results without blocking. `WindowRenderer` owns the window, surface, presenting and the title (FPS, plus the average GPU frame time when timestamps work), and calls `draw` each frame. `Uniforms` (`mvp` and `model` matrices) must match the struct in the shader.
- `src/capture.rs`: the offscreen modes, which share `open_offscreen`. Capture draws one frame with `Renderer::draw` into an offscreen `Rgba8UnormSrgb` texture, copies it to a buffer the CPU can read (rows padded to 256 bytes), and saves a PNG with the `image` crate. Bench draws many frames, waits for the GPU after each, and prints the timing stats.
- `src/timing.rs`: `summarize` (median, nearest-rank p95, max; has unit tests) and `GpuTimer`, which writes a timestamp at the start and end of each render pass and reads them back later. Its readback buffer is either `Free` or `Waiting` for a map (an enum); a frame that starts while it is `Waiting` is not timed, so the CPU never waits for the GPU. On the RTX 3090 the timestamps move in steps of 1.024 µs, so very small GPU times are coarse.
- `tests/golden/`: golden images, known-good captures to compare against. `teapot.png` is the Vulkan capture at `--size 800x600 --time 1`.
- `src/vertex.rs`: the `Vertex` struct (`position`, `normal`; `#[repr(C)]`, bytemuck `Pod`) and its buffer layout.
- `src/obj.rs`: `Mesh` (vertices and `u32` indices) and the OBJ reader (`load`, `parse`). Reads only `v` and `f`, fan-splits polygons, and computes smooth normals (file normals are ignored). Triangles must be counter-clockwise from outside, because back faces are culled. Has unit tests.
- `assets/`: model files. `teapot.obj` is the Utah teapot.
- `src/math.rs`: `Vec3` and `Mat4`. Right-handed, depth 0 to 1 (wgpu/Vulkan/DX12, not OpenGL's -1 to 1), column-major (`cols[column][row]`, same as WGSL). `a * b` applies `b` first. Has unit tests.
- `src/shader.wgsl`: vertex and fragment shaders. `@location` numbers must match `Vertex::ATTRIBUTES`. `@group(0) @binding(0)` is the uniform buffer holding the `mvp` and `model` matrices. Lighting is diffuse plus ambient, with a fixed light direction.

Roadmap: triangle (done) → vertex buffer (done) → spinning 3D cube (done) → load models (done: OBJ) → raw Vulkan backend → raw DX12 backend.
