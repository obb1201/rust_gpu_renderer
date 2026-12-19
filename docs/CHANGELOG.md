# Change Log

All notable changes to this project are recorded here. Newest entries go first.

## 2026-12-18

- Added glTF geometry loading (engine plan P5): new `src/gltf.rs`, a hand-written glTF 2.0 reader (`serde` and `serde_json` only parse the JSON) that reads buffers, buffer views and accessors (POSITION, NORMAL, u8/u16/u32 indices, byteOffset and byteStride, every read bounds-checked), turns each primitive into a mesh with its `baseColorFactor` material, and walks the node tree (`matrix` or translation, rotation, scale; new `Mat4::from_quaternion` and `Mat4::scale_xyz`). Unsupported features (GLB, `data:` URIs, sparse accessors, non-triangle modes, missing NORMAL) are clear errors. New `--scene <file.gltf|file.obj>` (default still the teapot); the load line is now `Loaded <path>: M meshes, V vertices, T triangles`. New `scripts/fetch-assets.ps1` downloads Khronos Sponza at a pinned commit into `assets/external/sponza/` (git-ignored) and checks its hashes. Sponza loads as 103 meshes, 192496 vertices, 262267 triangles. The near plane moved from 0.1 to 0.01, because walls close to the camera were cut away; the teapot golden image still matches. New golden image `tests/golden/sponza-geometry.png` (pose `1,-0.35,0,-90,5`, 1280x720, time 0). First Sponza bench at 2560x1440: GPU 0.1055 ms on Vulkan, 0.1009 ms on DX12.

- Added a fly camera (engine plan P4): new `src/camera.rs` (`Camera` with position, yaw and pitch, pitch kept within plus or minus 89 degrees, `MoveInput`, tunable constants, unit tests), with no wgpu or winit types. In the window, W/A/S/D/Q/E move at 3 units per second (Shift x4), holding the right mouse button and moving the mouse looks around (raw mouse motion, 0.003 radians per pixel, cursor hidden and confined meanwhile), the wheel changes the speed (x1.25 per notch, 0.1 to 100), losing focus releases held keys, and releasing a move key or the button prints the pose as `Camera: --camera ...`. The app owns the camera and input; `Renderer::draw`, `capture` and `bench` take a `&Camera`. New `--camera x,y,z,yaw,pitch` (degrees) sets the start pose in every mode; the default reproduces the old fixed view, so captures still match `tests/golden/teapot.png` (changedFraction 0; 6 pixels differ by a byte or two on Vulkan and 7 on DX12, from float rounding in the view matrix). `verify.ps1` gained `key` and `drag` (real input with `SendInput`, after waiting for an idle desktop and making the window the foreground window) and a `-Camera` parameter for `launch`, `capture` and `bench` (`.claude/skills/verify-renderer/features/camera.md`). GPU time at 2560x1440 on Vulkan is unchanged at 0.0102 ms.

- Added a scene data model (engine plan P3): new `src/scene.rs` with `Scene` (meshes, materials, instances), `MeshId`, `MaterialId`, `Scene::bounds` and `Scene::set_grid`, and no wgpu types. `obj::load` now returns a `Scene` with one mesh, one material and one instance, and the teapot's colour moved from the shader into that material. `main.rs` loads the scene and passes it to `Renderer::new`. The renderer puts all meshes into one vertex buffer and one index buffer, writes each instance's matrices and colour into a storage buffer every frame, and issues one `draw_indexed` per instance; the shader reads `draws[instance_index]`. New debug flag `--grid N` (1 to 32) draws N x N teapots in every mode. `math.rs` gained `Mat4::transform_point`. `verify.ps1 capture` and `bench` take `-ExtraArgs` (for example `-ExtraArgs --grid,10`). Nothing changes on screen: captures on Vulkan and DX12 match `tests/golden/teapot.png` byte for byte. GPU time at 2560x1440 is unchanged (Vulkan 0.0102 ms, DX12 0.0082 ms); 100 teapots (`--grid 10`) take 0.0553 ms on Vulkan.

- Added GPU timing (engine plan P2): the renderer asks for timestamp queries when the GPU has them and times each render pass (new `src/timing.rs`). The window title now ends with the average GPU frame time, for example `| GPU 0.01 ms`. New `--bench <frames> [--size WxH]` mode draws 60 warm-up frames and then `<frames>` timed frames offscreen, and prints the median, p95 and max GPU ms (frame and per pass) and CPU ms. `verify.ps1 bench` runs it 5 times in a release build and reports the median of the medians and the spread (`.claude/skills/verify-renderer/features/bench.md`). Teapot baseline at 2560x1440 on the RTX 3090: GPU 0.0102 ms on Vulkan, 0.0082 ms on DX12.

- Added capture mode (engine plan P1): `cargo run -- --capture out.png [--size WxH] [--time SECONDS]` draws one frame into an offscreen texture and saves it as a PNG, without a window, then exits. The same flags give the same image on every run. Flags are read by hand in `main.rs`; bad arguments exit with code 2. `renderer.rs` is now split by owner: `Renderer` only draws (`draw(view, time_seconds)`), `WindowRenderer` owns the window, surface, presenting and FPS title, and the new `src/capture.rs` owns the offscreen texture and reading it back. Added the `image` crate (PNG only). Saved the first golden image, `tests/golden/teapot.png` (Vulkan, 800x600, time 1). `verify.ps1` has two new commands, `capture` and `compare`, described in `.claude/skills/verify-renderer/features/capture.md`. On the RTX 3090, two Vulkan captures and a DX12 capture were byte-identical.

- Added `docs/engine-plan.md`: the plan to grow the renderer into a high-quality graphics engine. Phase 1, "Foundations", is planned in detail as seven PRs: frame capture, GPU timing, a scene data model, a fly camera, glTF geometry, textures, and HDR with tone mapping. Phases 2 to 6 are listed in outline.

- Added a Claude Code verification skill, `.claude/skills/verify-renderer/`. Its helper script (`scripts/verify.ps1`) launches the real renderer with a chosen backend, reads the window title, takes screenshots and measures them, resizes, minimizes and closes the window, and keeps the evidence in `target/verify/<run>/`. `features/` describes how to check startup and backend choice, the teapot render, resize and minimize, and close. Tested on Vulkan and DX12.

## 2026-10-25

- Added `README.md`: why this repo exists (learning Rust by comparing it with C++, using graphics rendering from my game-industry background), the plan, progress, and how to build and run. Added a teapot screenshot (`docs/teapot.png`) for it.
- The renderer now loads and draws a model from a file: the Utah teapot (`assets/teapot.obj`), spinning around y. The model is moved and scaled to fit the view, using its bounding box. Tested with Vulkan and DX12.
- Added `src/obj.rs`: a hand-written OBJ reader. It reads `v` and `f` lines (including `1/2/3` and negative indices), splits faces with more than 3 corners into triangles, and works out smooth normals. Has unit tests (`cargo test obj`).
- Added simple lighting: `Vertex.color` became `Vertex.normal`, and the fragment shader does diffuse (Lambert) lighting plus a little ambient light. The uniform buffer now holds the model matrix as well as `mvp`, so normals can be turned into world space.
- Indices are now `u32` instead of `u16`, so models can have more than 65,535 vertices. Removed the cube data.
- `math.rs`: added `Mat4::translation`, `Mat4::scale`, and `Vec3` add, scale, length, min and max.
- The renderer now draws a spinning 3D cube. Added a uniform buffer and bind group for the matrix, a depth buffer (recreated on resize) and back-face culling. The projection uses the window's aspect ratio, so shapes no longer stretch.
- Added `src/math.rs`: a small hand-written `Vec3` and `Mat4` (rotation, look-at camera, perspective), with unit tests (`cargo test math`). We chose this over a math library so the matrix math is visible.
- `Vertex.position` is now 3D (`[f32; 3]`). The vertex data is now a cube: 8 corners and 36 indices.
- Vertex data now lives in Rust instead of the shader. Added a `Vertex` type (`src/vertex.rs`), a vertex buffer and an index buffer. The renderer now draws a 4-coloured square from two triangles with `draw_indexed`.
- Added the `bytemuck` dependency, to turn vertex data into raw bytes for the GPU.
- The window title now shows the GPU, backend, driver version (when known) and the frame rate (FPS and ms per frame), updated once per second.

- Recorded the GPU API decision in `CLAUDE.md`: cross-platform, start with wgpu, and learn Vulkan and DX12 too.
- Updated the "Current state" and "Commands" sections in `CLAUDE.md`.
- Added dependencies: `wgpu` 30, `winit` 0.30, `pollster`, `env_logger`, `log`.
- First renderer: opens a window and draws a red/green/blue triangle (`src/main.rs`, `src/renderer.rs`, `src/shader.wgsl`).
- The backend can be chosen with the `WGPU_BACKEND` environment variable. Tested with Vulkan and DX12.
- Recorded the learning plan in `CLAUDE.md`: wgpu, then raw Vulkan (`ash`), then raw DX12.

## 2026-10-24

- Created the Cargo project and set the package name to `rust_gpu_renderer` in `Cargo.toml`.

- Created `CLAUDE.md` with the project goal and working rules.
- Created this change log.
