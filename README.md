# Rust GPU Renderer

A real-time renderer in Rust and wgpu. The goal is to draw a real game scene with the image quality of a current console game.

## Demo

![Sponza seen through the front arch, 2560x1440](docs/images/sponza-demo.jpg)

Khronos Sponza (262,267 triangles, 25 materials) under an HDR sky photo, drawn with every effect on:
- physically based materials
- a sun in real light units, with shadows
- global illumination from a baked probe volume
- ambient occlusion
- temporal anti-aliasing
- bloom
- automatic exposure

At 2560x1440 on an RTX 3090, a whole frame takes about 1.8 ms of GPU time on Vulkan and on DX12. Each image quality step is scored against a path tracer built into the program, which serves as the ground truth.

## Progress

![From bare geometry to the end of phase 4](docs/images/progress-milestones.jpg)

- [x] **Phase 1, foundations:** capture of one frame to a PNG, GPU timing, a scene model, a fly camera, a glTF reader, textures with mipmaps and alpha masking, HDR rendering and tone mapping (AgX by default).
- [x] **Phase 2, physically based shading:** glTF's metallic-roughness BRDF with normal maps, a sun in lux and a sky in nits with a camera exposure in EV100. The sky is an HDR photo, and its sun is cut out as an analytic light. Image-based sky light: prefiltered reflections and SH9 diffuse with energy compensation. One shadow map for the sun.
- [x] **Phase 3, global illumination and automatic exposure:** a CPU path tracer that renders the ground truth, an irradiance probe volume baked at load with several bounces (DDGI-style lookups), and UE5-style histogram auto exposure.
- [x] **Phase 4, post-processing:** sky reflections occluded by the probes, GTAO ambient occlusion at half resolution, temporal anti-aliasing with depth reprojection, and energy-conserving bloom. Bloom caps what one pixel gives to the glow, so the sun does not veil the walls (below).
- [ ] **Phase 5, GPU-driven rendering:** bindless textures, GPU frustum and occlusion culling, one indirect draw for the whole scene.
- [ ] **Phase 6, ray tracing:** ray-traced shadows and reflections.

![Bloom with the sun in view: reference, bloom off, without the cap, with the cap](docs/images/bloom-sun-cap.jpg)

The full plan is in [docs/engine-plan.md](docs/engine-plan.md). Each phase has its own plan with its checks and measured numbers: [phase 2](docs/phase-2-plan.md), [phase 3](docs/phase-3-plan.md), [phase 4](docs/phase-4-plan.md). What changed and when is in [docs/CHANGELOG.md](docs/CHANGELOG.md).

## Goal

The target is Sponza at 2560x1440 and 60 FPS or better on an RTX 3090. Image quality and frame time decide between options. The renderer is the whole scope; an editor, physics, audio and animation are not.

wgpu is the only graphics backend. It runs on Vulkan, DX12 and Metal. A raw Vulkan or DX12 backend is added only if wgpu can't do something the engine needs.

The program ships as one `.exe` that runs on a clean Windows PC with nothing to install. The DX12 shader compiler and the C runtime are built in.

## Build and run

You need [Rust](https://rustup.rs) (stable, edition 2024) and PowerShell 7 for the scripts.

```powershell
pwsh -File scripts/fetch-assets.ps1                                   # download Sponza and the sky (73.4 MB, once)
cargo run --release -- --scene assets/external/sponza/Sponza.gltf     # open Sponza
cargo run --release                                                    # open the teapot
cargo test                                                             # unit tests
```

Use a release build: the probe bake at startup takes about 1.5 s for Sponza in release and about 16 s in debug.

### Window controls

| Key | What it does |
|---|---|
| W, A, S, D | Move |
| Q, E | Move down, up |
| Shift | Move 4 times faster |
| Right mouse button + drag | Look around |
| Mouse wheel | Change the move speed |
| T | Next tone curve (AgX, none, Reinhard, ACES) |
| O | Ambient occlusion on or off |
| P | Temporal anti-aliasing on or off |
| B | Bloom off, 0.02, 0.04 (default), 0.08 |

The title bar shows the frame time, the exposure and the current settings. Releasing a key prints the camera pose as a `--camera` flag, ready to paste into a capture command.

### Backends, captures and timing

```powershell
$env:WGPU_BACKEND="vulkan"; cargo run --release      # or "dx12"
cargo run --release -- --capture out.png --size 1280x720
cargo run --release -- --bench 600 --size 2560x1440
cargo run --release -- --scene assets/external/sponza/Sponza.gltf --reference ref.png --spp 256 --size 640x360
```

- `--capture` draws one frame to a PNG without a window.
- `--bench` prints the median GPU time of each pass.
- `--reference` renders the same view with the CPU path tracer.
- `--ao off`, `--aa off`, `--bloom 0` and `--probes off` turn the effects off one at a time.

All flags are listed in `CLAUDE.md` under "Commands".

## Code layout

| File | What it does |
|---|---|
| `src/main.rs` | Reads the flags, loads the scene and the sky, bakes the probes, runs the window, capture, bench or reference mode, and owns the camera and input. |
| `src/renderer.rs` | All wgpu drawing: buffers, textures, pipelines and the frame's passes (shadow, depth prepass, GTAO, main, TAA, bloom, exposure, tone mapping). |
| `src/shader.wgsl` | The scene shaders: the BRDF, sun shadows, sky light, probe lighting, AO. |
| `src/brdf.rs` | Light units and a CPU copy of the BRDF. |
| `src/environment.rs`, `src/environment.wgsl` | The HDR sky: its sun cut out and calibrated, SH9, the cubemap, prefiltered reflections, the sky pass. |
| `src/shadow.rs` | The sun's shadow map. |
| `src/probes.rs` | The irradiance probe volume: the bake on the CPU and the textures for the shader. |
| `src/trace.rs` | The CPU path tracer: the ground truth, and the ray tracer behind the probe bake. |
| `src/gtao.rs`, `src/gtao.wgsl` | Ground-truth ambient occlusion. |
| `src/taa.rs`, `src/taa.wgsl` | Temporal anti-aliasing. |
| `src/bloom.rs`, `src/bloom.wgsl` | Bloom. |
| `src/exposure.rs`, `src/exposure.wgsl` | Automatic exposure. |
| `src/tonemap.rs`, `src/tonemap.wgsl` | Tone curves and the tone mapping pass. |
| `src/capture.rs` | Offscreen capture, camera paths, the bench and the reference modes. |
| `src/scene.rs`, `src/gltf.rs`, `src/obj.rs` | The scene data and its readers. |
| `src/camera.rs`, `src/mips.rs`, `src/timing.rs`, `src/parallel.rs`, `src/math.rs`, `src/vertex.rs` | Camera, mipmaps, GPU timing, a parallel map, math, the vertex layout. |
| `tools/imgcheck/` | A dev tool that scores images with NVIDIA's FLIP and measures captures. |
| `tests/golden/` | Known-good images that captures are compared with. |
| `scripts/fetch-assets.ps1` | Downloads Sponza at a pinned version and the default HDR sky, and checks both. |
| `docs/` | The plans, the change log and the images on this page. |
