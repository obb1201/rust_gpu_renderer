# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project goal

The owner is learning Rust and building a GPU renderer in it. Treat this as a learning project: when introducing Rust concepts (ownership, lifetimes, traits, etc.) or GPU concepts, briefly explain the why, and prefer simple, idiomatic code over clever abstractions.

## Working rules

- Write in clear, simple English, in code comments, docs and replies.
- If a requirement is unclear, ask the user key questions before proceeding.
- Record changes in the change log in the `docs/` folder (`docs/CHANGELOG.md`). Add an entry whenever you make a notable change.

## Current state

A Cargo binary project named `rust_gpu_renderer` (edition 2024). It opens a window, loads a model from an OBJ file (`assets/teapot.obj`, the default) or a glTF scene (`--scene`, for example Khronos Sponza) with hand-written readers, into a `Scene` (meshes, materials, instances), and draws it spinning with wgpu, lit by one directional light (one shared vertex and index buffer, a storage buffer with each instance's matrices and colour, one draw call per instance, a depth buffer, back-face culling). A fly camera (WASD, QE, right-mouse look) moves through the scene. With `--capture` it draws one frame to a PNG instead, without a window. Tested on Windows 11 (MSVC toolchain, RTX 3090) with both the Vulkan and DX12 backends.

Dependencies: `wgpu` 30, `winit` 0.30, `pollster` (runs async setup code), `bytemuck` (turns vertex data into bytes), `image` (PNG only, for writing captures), `serde` with `derive` and `serde_json` (read the glTF JSON into plain structs), `env_logger` and `log`. wgpu 30 changed several APIs compared with older tutorials. For example, frames are shown with `queue.present(frame)`, `get_current_texture()` returns a `CurrentSurfaceTexture` enum, `VertexState::buffers` takes `Option<VertexBufferLayout>` items, `PipelineLayoutDescriptor::bind_group_layouts` takes `Option<&BindGroupLayout>` items, and `DepthStencilState`'s `depth_write_enabled` and `depth_compare` are `Option`s.

No math library: the owner chose a small hand-written `Mat4` in `src/math.rs` to learn how the matrices work. Extend it when new math is needed rather than adding `glam` or `cgmath`. In the same spirit, the OBJ reader in `src/obj.rs` (no `tobj`) and the glTF reader in `src/gltf.rs` (no `gltf` crate) are hand-written; `serde_json` only parses the JSON. Check the crate source in `~/.cargo/registry/src` when unsure.

## Commands

- `cargo build`: compile
- `cargo run`: compile and run
- `$env:WGPU_BACKEND="vulkan"; cargo run` (PowerShell): force a backend (`vulkan`, `dx12`, `metal`, `gl`). The chosen GPU and backend are printed at startup.
- `cargo run -- --capture out.png [--size WxH] [--time SECONDS]`: draw one frame to a PNG without a window (defaults 800x600, time 0) and exit. Bad arguments exit with code 2, a failed capture with code 1.
- `cargo run --release -- --bench <frames> [--size WxH]`: draw 60 warm-up frames, then `<frames>` timed frames, without a window, and print the median, p95 and max milliseconds per frame on the GPU (whole frame and each pass) and on the CPU. Use a release build for numbers you compare. `--time` is not allowed with `--bench`, and `--bench` can't be combined with `--capture`. Prints `gpu frame ms: unsupported` when the GPU has no timestamp queries.
- `--scene <path>` (works with window, `--capture` and `--bench`): the scene to draw. `.gltf` files go to `gltf::load`, `.obj` files to `obj::load`, any other extension exits with code 2. The default is `assets/teapot.obj`. The scene is always moved and scaled to fit a 3-unit box.
- `pwsh -File scripts/fetch-assets.ps1`: download Sponza (pinned commit of KhronosGroup/glTF-Sample-Assets, 71 files, 52.7 MB) into `assets/external/sponza/` (git-ignored) and verify it. A second run with good files downloads nothing. Then `cargo run -- --scene assets/external/sponza/Sponza.gltf`.
- `--grid N` (debug, N from 1 to 32, works with window, `--capture` and `--bench`): draw N x N copies of the model on the ground plane instead of one. `--grid 1` draws the same picture as no flag.
- `--camera x,y,z,yaw,pitch` (works with window, `--capture` and `--bench`): the camera's start position and angles, in degrees. Yaw 0 and pitch 0 look along -z, positive yaw turns right (toward +x), positive pitch looks up, and pitch must be from -89 to 89. The default, `0,2,6,0,-18.43`, looks at the scene's centre from above and in front. Bad values exit with code 2.
- Window controls (fly camera): hold W/S to move forward and back along the view direction, A/D to move sideways, Q/E to move down and up. Hold Shift to move 4 times faster. Hold the right mouse button and move the mouse to look around (the cursor is hidden and kept in the window meanwhile). The mouse wheel changes the move speed (x1.25 per notch, 0.1 to 100 units per second, start 3) and prints it. Releasing a move key or the right button prints the pose as `Camera: --camera x,y,z,yaw,pitch`, ready to paste into a `--capture` command.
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

- `src/main.rs`: reads the command-line flags by hand into `Args` (a `Mode`, window, capture or bench, plus `--grid`, the `--camera` start pose and the `--scene` file, a `SceneFile` that is `Obj` or `Gltf` by extension). Loads the scene file into a `Scene` (`load_scene`, which prints the `Loaded <path>: M meshes, N vertices, T triangles` line and applies `--grid`) and passes it to the chosen mode. In window mode it creates the window and handles winit events (resize, redraw, close, keys, mouse buttons, wheel, focus, and raw `DeviceEvent::MouseMotion` for looking). The app, not the renderer, owns the `Camera` and the input state (`Controls`: held keys, right button, mouse movement since the last frame, move speed). Each redraw measures the frame time (capped at 0.1 s), calls `camera.update` and draws. Losing focus releases every held key.
- `src/camera.rs`: the fly camera, with no wgpu or winit types. `Camera { position, yaw, pitch }` (radians; pitch kept within plus or minus 89 degrees), `forward()`, `right()`, `view()` (built with `Mat4::look_at`), `default_view()` and `update(input, look_delta_pixels, dt_seconds, speed)`. `MoveInput` is plain data (forward, right, up, fast). The feel is set by constants at the top: base speed, Shift multiplier, radians per mouse pixel, wheel step, speed limits. Has unit tests.
- `src/scene.rs`: the CPU-side data model, with no wgpu types, so later raw Vulkan and DX12 backends can reuse it. `Scene` holds `meshes` (`Mesh`: vertices, `u32` indices local to the mesh, a `MaterialId`), `materials` (`Material`: `base_color`, linear RGBA) and `instances` (`Instance`: a `MeshId` and a `transform` matrix). `Mesh::bounds`, `Scene::bounds` (every instance's box corners moved by its transform) and `Scene::set_grid` (the `--grid` layout). Has unit tests.
- `src/renderer.rs`: all the drawing code. `create_instance` and `open_gpu` pick the GPU and open the device (shared by all modes). `Renderer` only draws: `Renderer::new` takes the device, queue, color format, size and a `&Scene`, builds the pipeline, uploads all meshes into one vertex buffer and one index buffer (keeping each mesh's `first_index`, `index_count` and `base_vertex`), and fits the scene's box to the view. `draw(view, time_seconds, camera)` draws one frame into any texture view, with the view matrix from `camera.view()`: it writes one `DrawData` per instance into a storage buffer and issues one `draw_indexed` per instance, with instance range `i..i + 1`. It knows nothing about windows. `open_gpu` asks for `TIMESTAMP_QUERY` only when the adapter has it, and `Renderer` then owns a `GpuTimer` that times each pass; `gpu_times()` returns the latest results without blocking. `WindowRenderer` owns the window, surface, presenting and the title (FPS, plus the average GPU frame time when timestamps work), and calls `draw` each frame. `DrawData` (`mvp`, `model`, `base_color`; 144 bytes) must match the struct in the shader.
- `src/capture.rs`: the offscreen modes, which share `open_offscreen`. Capture draws one frame with `Renderer::draw` into an offscreen `Rgba8UnormSrgb` texture, copies it to a buffer the CPU can read (rows padded to 256 bytes), and saves a PNG with the `image` crate. Bench draws many frames, waits for the GPU after each, and prints the timing stats.
- `src/timing.rs`: `summarize` (median, nearest-rank p95, max; has unit tests) and `GpuTimer`, which writes a timestamp at the start and end of each render pass and reads them back later. Its readback buffer is either `Free` or `Waiting` for a map (an enum); a frame that starts while it is `Waiting` is not timed, so the CPU never waits for the GPU. On the RTX 3090 the timestamps move in steps of 1.024 µs, so very small GPU times are coarse.
- `tests/golden/`: golden images, known-good captures to compare against. `teapot.png` is the Vulkan capture at `--size 800x600 --time 1`. `sponza-geometry.png` is the Vulkan capture of Sponza at `--size 1280x720 --time 0 --camera 1,-0.35,0,-90,5`. `tests/data/` holds small hand-written files for unit tests.
- `src/vertex.rs`: the `Vertex` struct (`position`, `normal`; `#[repr(C)]`, bytemuck `Pod`) and its buffer layout.
- `src/gltf.rs`: the glTF 2.0 reader (`load`). serde structs mirror only the JSON parts it uses (buffers, bufferViews, accessors, meshes, nodes, scenes, materials). Reads `.gltf` files with external `.bin` buffers (GLB and `data:` URIs are errors). Each primitive becomes one `scene::Mesh`: POSITION and NORMAL (float VEC3, required), indices (u8, u16 or u32, widened to u32; none means 0..count), triangle lists only. Honours accessor and bufferView `byteOffset` and `byteStride`, and checks every read is inside its buffer, so broken files give errors, not panics. Sparse accessors are errors. Materials keep only `baseColorFactor`; primitives without a material share one white default. Walks the node tree from the default scene (parent * local, local = `matrix` or T * R * S) and adds one `Instance` per primitive of each node with a mesh. Has unit tests with the fixture `tests/data/two_triangles.gltf` and `.bin`.
- `src/obj.rs`: the OBJ reader (`load`, `parse`). Returns a `Scene` with one mesh, one material (base colour `[0.9, 0.55, 0.25, 1.0]`, since `.mtl` files are not read) and one instance with the identity transform. Reads only `v` and `f`, fan-splits polygons, and computes smooth normals (file normals are ignored). Triangles must be counter-clockwise from outside, because back faces are culled. Has unit tests.
- `assets/`: model files. `teapot.obj` is the Utah teapot. `assets/external/` holds downloaded scenes and is not in git.
- `scripts/fetch-assets.ps1`: downloads Sponza at a pinned commit (file list from the GitHub contents API, files from raw.githubusercontent.com), checks every file's git blob hash and the SHA-256 of `Sponza.gltf` and `Sponza.bin`, and skips files that are already good.
- `src/math.rs`: `Vec3` and `Mat4`. Right-handed, depth 0 to 1 (wgpu/Vulkan/DX12, not OpenGL's -1 to 1), column-major (`cols[column][row]`, same as WGSL). `a * b` applies `b` first. Has `from_quaternion` and `scale_xyz` for glTF node transforms. Has unit tests.
- `src/shader.wgsl`: vertex and fragment shaders. `@location` numbers must match `Vertex::ATTRIBUTES`. `@group(0) @binding(0)` is the read-only storage buffer `draws: array<DrawData>`; the vertex shader reads `draws[instance_index]` and passes the colour to the fragment shader with flat interpolation. Lighting is diffuse plus ambient, with a fixed light direction.

Roadmap: triangle (done) → vertex buffer (done) → spinning 3D cube (done) → load models (done: OBJ, glTF geometry) → raw Vulkan backend → raw DX12 backend.
