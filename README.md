# Rust GPU Renderer

A real-time renderer in Rust and wgpu. The goal is to draw a real game scene with the image quality of a current console game.

## Demo

![Sponza, textured, seen through the front arch](docs/sponza.png)

Khronos Sponza: 262,267 triangles, 25 materials and textures with mipmaps, with the alpha-masked plants cut out. It renders into an HDR target, and a tone-mapping pass writes the screen image. At 2560x1440 on an RTX 3090, a frame from inside the atrium takes about 0.23 ms of GPU time on Vulkan.

## Goal

The target is Sponza at 2560x1440 and 60 FPS or better on an RTX 3090, with physically based materials, shadows, image-based lighting, ambient occlusion, temporal anti-aliasing and bloom. The renderer is the whole scope. An editor, physics, audio and animation are not.

wgpu is the only graphics backend. It runs on Vulkan, DX12 and Metal. A raw Vulkan or DX12 backend is added only if wgpu can't do something the engine needs.

The full plan, with every step's checks and measured numbers, is in [docs/engine-plan.md](docs/engine-plan.md).

## Progress

- [x] Phase 1, foundations: one-frame capture to PNG, GPU timing, a scene model, a fly camera, a glTF reader, textures with mipmaps and alpha masking, HDR and tone mapping
- [ ] Phase 2, physically based shading: normal maps, metallic-roughness materials, a sun, image-based lighting
- [ ] Phase 3, shadows and many lights
- [ ] Phase 4, post-processing: temporal anti-aliasing, ambient occlusion, bloom, auto exposure, screen-space reflections
- [ ] Phase 5, GPU-driven rendering
- [ ] Phase 6, ray tracing

## Build and run

You need [Rust](https://rustup.rs) (stable, edition 2024) and PowerShell 7 for the scripts.

```powershell
pwsh -File scripts/fetch-assets.ps1                                   # download Sponza and the sky (73.4 MB, once)
cargo run --release -- --scene assets/external/sponza/Sponza.gltf     # open Sponza
cargo run --release                                                    # open the teapot
cargo test                                                             # unit tests
```

In the window, hold W, A, S or D to move, Q or E to move down or up, and Shift to move faster. Hold the right mouse button and drag to look around. The mouse wheel changes the speed. T cycles the tone curve (AgX by default, then none, Reinhard and ACES).

Pick a backend:

```powershell
$env:WGPU_BACKEND="vulkan"; cargo run --release
$env:WGPU_BACKEND="dx12"; cargo run --release
```

Draw one frame to a PNG without a window, or measure GPU time:

```powershell
cargo run --release -- --capture out.png --size 1280x720
cargo run --release -- --bench 600 --size 2560x1440
```

All flags are listed in `CLAUDE.md` under "Commands".

## Code layout

| File | What it does |
|---|---|
| `src/main.rs` | Reads the flags, loads the scene, runs the window, capture or bench mode, and owns the camera and input. |
| `src/renderer.rs` | All wgpu drawing: buffers, textures, pipelines, the scene pass and the tone-mapping pass. |
| `src/capture.rs` | Offscreen capture to PNG and the bench mode. |
| `src/scene.rs` | The scene data: meshes, materials, instances and images. |
| `src/gltf.rs`, `src/obj.rs` | Scene readers. |
| `src/environment.rs`, `src/environment.wgsl` | The HDR sky: loading, cutting out and calibrating its sun, the cubemap, and the sky pass. |
| `src/camera.rs` | The fly camera. |
| `src/mips.rs` | Mipmap generation. |
| `src/timing.rs` | GPU timestamps and timing statistics. |
| `src/tonemap.rs`, `src/tonemap.wgsl` | Tone curves and the tone-mapping pass. |
| `src/shader.wgsl` | The scene shaders. |
| `src/math.rs`, `src/vertex.rs` | Vectors, matrices and the vertex layout. |
| `tests/golden/` | Known-good images that captures are compared with. |
| `scripts/fetch-assets.ps1` | Downloads Sponza at a pinned version and the default HDR sky, and checks both. |
| `docs/engine-plan.md` | The plan. |
| `docs/CHANGELOG.md` | What changed, and when. |
