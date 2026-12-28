# Plan: a high-quality graphics engine

Goal: grow `rust_gpu_renderer` into an engine that draws a real game scene with the lighting quality of a current console game.

The measurable target is the Khronos **Sponza** scene, drawn at 2560x1440 and 60 FPS or better on the RTX 3090. It has physically based materials, shadows, image-based lighting, ambient occlusion, temporal anti-aliasing and bloom. Scope is the renderer only. An editor, physics, audio and animation are not part of this plan.

This file plans phase 1, "Foundations", in detail, as seven pull requests (PRs). Phases 2 to 6 are listed at the end. Each of them gets its own detailed plan when the phase before it lands.

## Decisions this plan makes

Each decision can be reversed. Say which one you want changed before work starts.

1. **wgpu only.** On 2026-12-19 the operator dropped learning Rust and the GPU APIs as a goal. Image quality and frame time are the only goal. The raw Vulkan and DX12 backends were there to learn those APIs, so they are out of the plan. A raw backend comes back only if wgpu can't do something a phase needs. See phase 6.
2. **Hand-written glTF reader, kept while it works.** P5 wrote the glTF reader by hand, which was a learning choice. It reads Sponza correctly and is tested, so it stays. Swap it for the `gltf` crate when a scene needs GLB files, `data:` URIs or glTF extensions, and prove the swap with the golden images.
3. **No command-line crate.** Flags are read from `std::env::args` by hand.

## Facts this plan rests on

These facts were measured on 2026-12-18 on this machine, with wgpu 30.0.1 and NVIDIA driver 617.24.

- The adapter reports `TIMESTAMP_QUERY`, `TIMESTAMP_QUERY_INSIDE_PASSES`, bindless texture arrays (`TEXTURE_BINDING_ARRAY`, non-uniform indexing, partially bound arrays) and `MULTI_DRAW_INDIRECT_COUNT` on both Vulkan and DX12.
- `EXPERIMENTAL_RAY_QUERY`, `EXPERIMENTAL_RAY_TRACING_PIPELINES` and `EXPERIMENTAL_MESH_SHADER` are reported on Vulkan only. DX12 reports none of them.
- Sponza at commit `6927e3f720516e33929f0361d564a2c075f4b3d2` of `KhronosGroup/glTF-Sample-Assets` has 71 files and 52.7 MB in total: `Sponza.gltf`, `Sponza.bin`, 65 JPEG and 4 PNG textures. It has 1 node with a scale, 1 mesh with 103 triangle-list primitives, 262,267 triangles, `u16` indices, 25 materials and no extensions. 3 materials use `alphaMode: MASK` with `doubleSided`. 102 of 103 primitives carry `TANGENT`.
- The window's FPS counter cannot measure performance, because the present mode is Fifo (vsync) and caps it at about 60.

## Landing order and dependencies

The seven PRs form one chain. Each PR branches from the one before it, because almost all of them edit `src/renderer.rs`.

```text
P1 capture -> P2 gpu-timing -> P3 scene-model -> P4 camera -> P5 gltf-geometry -> P6 textures -> P7 hdr-tonemap
```

| PR | Depends on | Files it may touch | Waits for your review |
|---|---|---|---|
| P1 `capture` | trunk | `src/main.rs`, `src/renderer.rs`, new `src/capture.rs`, `Cargo.toml`, `tests/golden/`, `.claude/skills/verify-renderer/` | no |
| P2 `gpu-timing` | P1 | `src/main.rs`, `src/renderer.rs`, new `src/timing.rs`, `.claude/skills/verify-renderer/` | no |
| P3 `scene-model` | P2 | new `src/scene.rs`, `src/obj.rs`, `src/renderer.rs`, `src/shader.wgsl`, `src/main.rs` | no |
| P4 `camera` | P3 | new `src/camera.rs`, `src/main.rs`, `src/renderer.rs`, `src/math.rs`, `.claude/skills/verify-renderer/` | **yes**, it changes how the app feels to use |
| P5 `gltf-geometry` | P4 | new `src/gltf.rs`, `src/scene.rs`, `src/main.rs`, `src/math.rs`, `Cargo.toml`, `.gitignore`, new `scripts/fetch-assets.ps1`, `tests/golden/` | no |
| P6 `textures` | P5 | `src/vertex.rs`, `src/gltf.rs`, `src/scene.rs`, `src/renderer.rs`, `src/shader.wgsl`, `Cargo.toml`, `tests/golden/` | no |
| P7 `hdr-tonemap` | P6 | `src/renderer.rs`, new `src/tonemap.wgsl`, `src/main.rs`, `tests/golden/` | **yes**, you pick the look |

Every PR also updates `docs/CHANGELOG.md` and, where the layout changes, the "Code layout" part of `CLAUDE.md`.

## How every PR is verified

A PR is verified only when its unit, live and perf boxes are all checked. Passing tests alone does not verify a PR.

- **Unit** means `cargo test`, `cargo clippy` and `cargo fmt --check` pass.
- **Live** means the real app runs through the `verify-renderer` skill (`.claude/skills/verify-renderer/`), with the scenario and the pass rule that the PR lists. Run it on both `vulkan` and `dx12`.
- **Perf** means the bench mode from P2, in a release build. First measure the parent branch 5 times and record the median and the spread, which is the highest minus the lowest median. Then measure the PR 5 times. From P7 on, alternate the runs, parent then PR, five times each, because the GPU clock drifts over minutes and a block of parent runs followed by a block of PR runs can measure that drift instead of the change. A PR fails when its median GPU time is higher than the parent median plus the largest of three margins: the spread, 5% of the parent median, and 2 timestamp steps (0.0021 ms). The step margin exists because the RTX 3090's timestamps move in steps of 1.024 µs, measured in P2. The teapot frame is only about 10 steps long, so without that margin one extra step would fail a PR. As a result, the teapot can only catch regressions of at least 2 steps. Perf numbers start to mean something with Sponza in P5. P1 and P2 have no perf box, because the probe does not exist before P2 lands. Use `verify.ps1 bench` for every perf box.
- A **golden image** is a saved PNG of a known-good frame in `tests/golden/`. P1 adds `verify.ps1 compare`, which reports the fraction of pixels that differ by more than 24 in any channel. Each PR says which golden images must still match, and which ones it replaces on purpose.

## P1 `capture`: render one frame to a PNG without a window

Why: every later PR needs a frame that is the same on every run. The spinning teapot in a window never gives the same frame twice.

- [x] Depends on: trunk.
- [x] Files: `src/main.rs`, `src/renderer.rs`, new `src/capture.rs`, `Cargo.toml` (add `image` with only the `png` feature), `tests/golden/teapot.png`, `.claude/skills/verify-renderer/scripts/verify.ps1`, new `.claude/skills/verify-renderer/features/capture.md`.
- [x] Change: add `cargo run -- --capture <out.png> [--size WxH] [--time SECONDS]`. It opens no window. It renders one frame into an offscreen `Rgba8UnormSrgb` texture, with the animation clock set to `--time`, copies the texture to a buffer, writes the PNG and exits with code 0. The code splits by owner. `Renderer` only draws, with `draw(view, time_seconds)`, and knows nothing about windows. `WindowRenderer` owns the window, the surface, presenting and the FPS title. `capture::capture` owns the offscreen texture and the readback. Both modes call the same `draw`, which has no branches about where the image goes. Add `verify.ps1 capture` and `verify.ps1 compare -A <png> -B <png>`.
- [x] Result you see: `--capture out.png --size 800x600 --time 1` writes a PNG of the teapot, and the window mode still works.
- [x] Unit: `cargo test` passes.
- [x] Live, determinism: capture twice on `vulkan` with the same flags. `compare` reports 0 changed pixels.
- [x] Live, backends: capture on `vulkan` and on `dx12`. `compare` reports at most 0.001 changed. Save the Vulkan capture as `tests/golden/teapot.png`.
- [x] Live, window: run the `teapot-render` and `close` recipes of `verify-renderer`. Both pass.

## P2 `gpu-timing`: measure GPU time per frame

Why: performance has to be measured before any change to it can be judged. The GPU writes a timestamp before and after each pass, and the difference is the GPU time.

- [x] Depends on: P1.
- [x] Files: `src/main.rs`, `src/renderer.rs`, new `src/timing.rs`, `.claude/skills/verify-renderer/scripts/verify.ps1`, `.claude/skills/verify-renderer/SKILL.md`.
- [x] Change: request `TIMESTAMP_QUERY` when the adapter has it, and write timestamps around each render pass. Add `--bench <frames>` to the offscreen mode. It renders the given number of frames after 60 warm-up frames, then prints the median, p95 and maximum GPU milliseconds per pass and for the whole frame, plus CPU milliseconds per frame. In window mode, show the GPU frame time in the title next to the FPS. Add `verify.ps1 bench`, which runs the release binary 5 times and prints the median of the medians and the spread.
- [x] Result you see: the title reads, for example, `... | 60 FPS (16.67 ms) | GPU 0.12 ms`.
- [x] Unit: `cargo test` passes. A test for the median and p95 math in `timing.rs` passes.
- [x] Live: `--bench 600 --size 2560x1440` on `vulkan` and on `dx12` prints every number, and none is 0 or NaN. The number must react to the work, so check it: clearing and depth testing grow with the pixel count, so `--bench 600 --size 2560x1440` must report a higher median GPU time than `--bench 600 --size 640x360`.
- [x] Live, golden: `--capture` still matches `tests/golden/teapot.png` with 0 changed pixels.
- [x] Record: the teapot baseline at 2560x1440 for both backends, in the PR description.

  Measured 2026-12-18, 600 frames, 5 runs each:

  | Backend | Size | GPU median | GPU spread | CPU median | CPU spread |
  |---|---|---|---|---|---|
  | Vulkan | 2560x1440 | 0.0102 ms | 0 | 0.209 ms | 0.010 ms |
  | Vulkan | 640x360 | 0.0041 ms | 0 | not recorded | not recorded |
  | DX12 | 2560x1440 | 0.0082 ms | 0 | 0.291 ms | 0.027 ms |

  CPU medians moved by 25% between batches taken minutes apart, so CPU time is not part of the perf rule. The window title shows a higher GPU time than bench, 0.02 to 0.07 ms. The likely cause is lower GPU clocks at 60 FPS, but this is not measured. Use bench numbers for comparisons.

## P3 `scene-model`: one data model for everything that is drawn

Why: the renderer knows only "one mesh with one matrix". Sponza has 103 meshes and 25 materials. The CPU-side data model is decided here, once, and stays free of wgpu types, so that the raw Vulkan and DX12 backends can reuse it later.

- [x] Depends on: P2.
- [x] Files: new `src/scene.rs`, `src/obj.rs`, `src/renderer.rs`, `src/shader.wgsl`, `src/main.rs`.
- [x] Change: add these types. `obj::load` returns a `Scene`. The renderer uploads all meshes into one vertex buffer and one index buffer, keeps each mesh's range, keeps each instance's model matrix in a storage buffer, and issues one `draw_indexed` per instance.

  ```rust
  pub struct MeshId(pub u32);
  pub struct MaterialId(pub u32);

  pub struct Scene {
      pub meshes: Vec<Mesh>,
      pub materials: Vec<Material>,
      pub instances: Vec<Instance>,
  }
  pub struct Mesh { pub vertices: Vec<Vertex>, pub indices: Vec<u32>, pub material: MaterialId }
  pub struct Material { pub base_color: [f32; 4] }
  pub struct Instance { pub mesh: MeshId, pub transform: Mat4 }
  ```

- [x] Result you see: nothing changes on screen. This is a refactor.
- [x] Unit: `cargo test` passes. The existing `obj` tests are moved to the new return type.
- [x] Live, golden: `--capture` matches `tests/golden/teapot.png` with 0 changed pixels on `vulkan`.
- [x] Live, scale: a debug flag `--grid N` places N x N teapot instances. `--capture` with `--grid 3` shows 9 teapots. Look at the PNG to confirm.
- [x] Perf: the teapot bench passes the rule against P2.

## P4 `camera`: fly through the scene

Why: a scene like Sponza can't be inspected from one fixed view. A fly camera keeps a position and two angles, yaw and pitch, and builds the view matrix from them every frame.

- [x] Depends on: P3.
- [x] Files: new `src/camera.rs`, `src/main.rs`, `src/renderer.rs`, `src/math.rs`, `.claude/skills/verify-renderer/scripts/verify.ps1`, new `.claude/skills/verify-renderer/features/camera.md`.
- [x] Change: hold W, A, S or D to move, Q or E to move down or up, and hold Shift to move faster. Hold the right mouse button and drag to look around. The mouse wheel changes the move speed. Add `--camera x,y,z,yaw,pitch` to set the start pose, which `--capture` also uses. The start pose frames the scene's bounding box. Add `verify.ps1 key -Key W -Ms 1000` and `verify.ps1 drag -Dx 200 -Dy 0`, which send real input with `SendInput`.
- [x] Result you see: you can walk around the teapot.
- [x] Unit: `cargo test` passes. New `camera.rs` tests check that yaw 0 and pitch 0 look along -Z, and that pitch is limited to plus or minus 89 degrees.
- [x] Live, move: hold W for 1 second. The teapot's `bbox` from `screenshot` is larger than before.
- [x] Live, look: drag 200 pixels to the right. The teapot's `bbox` center moves left.
- [x] Live, golden: `--capture` with the default camera matches `tests/golden/teapot.png`.
- [x] Perf: the teapot bench passes the rule against P3.
- [ ] Review: you try the controls before merge. Speeds and mouse sensitivity are your call.

## P5 `gltf-geometry`: load Sponza's geometry

Why: glTF is the standard format for real-time 3D scenes. Its data sits in binary buffers, and "accessors" describe how to read each array of vertex data from them. That indirection is the main thing to learn here.

- [x] Depends on: P4.
- [x] Files: new `src/gltf.rs`, `src/scene.rs`, `src/main.rs`, `src/math.rs`, `Cargo.toml` (add `serde` and `serde_json`), `.gitignore` (add `assets/external/`), new `scripts/fetch-assets.ps1`, new `tests/golden/sponza-geometry.png`.
- [x] Change: `scripts/fetch-assets.ps1` downloads Sponza at commit `6927e3f720516e33929f0361d564a2c075f4b3d2` into `assets/external/sponza/` and checks the SHA-256 of `Sponza.gltf` and `Sponza.bin`. `gltf::load(path) -> Result<Scene, String>` reads `.gltf` files with external `.bin` buffers. It supports the `POSITION` and `NORMAL` attributes, `u16` and `u32` indices, triangle-list mode, node `matrix`, `translation`, `rotation` and `scale` along the node tree, and `baseColorFactor`. Anything else gives a clear error, not a panic. Add `--scene <path>`. `.obj` paths still use `obj::load`.
- [x] Result you see: Sponza's arches and columns, untextured, lit by the existing light.
- [x] Unit: tests with a hand-written two-triangle `.gltf` and `.bin` in `tests/data/` check vertex counts, index values, a node transform and the error for a missing attribute.
- [x] Live: `--scene assets/external/sponza/Sponza.gltf` prints `103 meshes, 262267 triangles`. Capture it with a fixed `--camera` and look at the PNG. Then save it as `tests/golden/sponza-geometry.png`.
- [x] Live, teapot: the teapot golden still matches.
- [x] Perf: record the first Sponza bench at 2560x1440. It has no parent number. Write down which pass dominates.

## P6 `textures`: textured materials and alpha masking

Why: textures carry most of a scene's detail. Mipmaps are smaller copies of a texture. The GPU picks the copy that matches the on-screen size, which removes flicker on distant surfaces.

- [x] Depends on: P5.
- [x] Files: `src/vertex.rs` (add `uv`), `src/gltf.rs`, `src/scene.rs` (add `images`, a `base_color_texture`, and `alpha: AlphaMode`), `src/renderer.rs`, `src/shader.wgsl`, `Cargo.toml` (add the `jpeg` feature of `image`), `tests/golden/`.
- [x] Change: decode PNG and JPEG images, build the mip chain on the CPU, and upload base color textures as `Rgba8UnormSrgb`. Read the glTF sampler, using repeat wrapping, trilinear filtering and 16x anisotropic filtering. Give each material one bind group. Add `enum AlphaMode { Opaque, Mask { cutoff: f32 } }`. Masked materials discard pixels below the cutoff and use a second pipeline without back-face culling. Print the scene load time.
- [x] Result you see: Sponza with its stone, fabric and plant textures. The leaves are cut out, not drawn as squares.
- [x] Unit: tests check the mip count and size for a 1024x512 image, and `AlphaMode` parsing.
- [x] Live: a Sponza capture from the P5 camera pose. Look at it. Textures are not stretched or upside down, and the plants have holes between the leaves. Save it as `tests/golden/sponza-textured.png`, which replaces `sponza-geometry.png`.
- [ ] Live, motion: in window mode, fly to the far end of the atrium. The floor does not shimmer at a distance.
- [x] Perf: Sponza GPU time passes the rule against P5, with a 20% allowance, because texture sampling is new work. The load time in a release build is under 5 seconds. This 5-second figure is a guess, so replace it with the first measured value plus 20%.

  Measured 2026-12-19 at 2560x1440, golden pose, 600 frames, 5 runs per batch, parent `a3e9536` benched in a worktree in the same session:

  | Batch | P5 median (spread) | Limit | P6 median (spread) | Result |
  |---|---|---|---|---|
  | Vulkan, batch 1 | 0.0963 (0.0133) | 0.1156 | 0.1157 (0.0102) | over by 0.0001 ms |
  | Vulkan, interleaved pair 1 | 0.1014 (0.0041) | 0.1217 | 0.1147 (0.0061) | pass |
  | Vulkan, interleaved pair 2 | 0.1055 (0.0016) | 0.1266 | 0.1075 (0.0102) | pass |
  | DX12 | 0.1004 (0.0010) | 0.1205 | 0.1178 (0.0052) | pass |

  Verdict: pass. In batch 1 the parent's own runs drifted from 0.1055 to 0.0922 ms, a 13% slide, close to the 10 to 17% effect being measured. The interleaved pairs cancel that drift and both pass. Load time in a release build is about 0.2 s to the `Images:` line and about 1.0 s to the first saved frame, so the new load budget is 1.2 s to the first frame. The 25 base color textures take 134.2 MB with mips. DX12 and Vulkan Sponza captures differ in 0.07% of pixels by more than 24, which is texture filtering in the drivers.

## P7 `hdr-tonemap`: HDR rendering and tone mapping

Why: real light ranges from a dim corner to the bright sun, far beyond the 0 to 1 a screen can show. The scene is drawn into a 16-bit float target, and a tone-mapping pass compresses that range for the screen. Every later lighting feature needs this.

- [x] Depends on: P6.
- [x] Files: `src/renderer.rs`, new `src/tonemap.wgsl`, `src/main.rs`, `tests/golden/`.
- [x] Change: draw the scene into an `Rgba16Float` target, then run a full-screen pass that applies exposure and a tone curve and writes to the sRGB swapchain or the capture target. Add `--exposure <EV>`. The T key cycles the tone curve through `none`, Reinhard, ACES (fitted) and AgX, and the current curve shows in the title.
- [x] Result you see: the same scene, with bright areas that roll off smoothly instead of clipping to flat white.
- [x] Unit: `cargo test` passes.
- [x] Live: with tone curve `none` and exposure 0, the Sponza capture matches `sponza-textured.png` with at most 0.001 changed pixels. Capture once per curve and look at all four.
- [x] Perf: the tone-mapping pass, timed on its own by P2's timestamps, costs at most 0.2 ms at 2560x1440. This 0.2 ms figure is a guess, so record the measured value.

  Measured 2026-12-19 at 2560x1440, Sponza golden pose, 600 frames, five alternating parent and P7 runs per backend, parent `75be47a`:

  | Backend | Pass | P6 | P7 |
  |---|---|---|---|
  | Vulkan | main | 0.1055 ms | 0.1505 ms |
  | Vulkan | tonemap | none | 0.0266 ms |
  | Vulkan | whole frame | 0.1055 ms | 0.1853 ms |
  | DX12 | main | 0.1075 ms | 0.1464 ms |
  | DX12 | tonemap | none | 0.0256 ms |
  | DX12 | whole frame | 0.1075 ms | 0.1741 ms |

  The tonemap pass passes its budget. The main pass got about 0.04 ms slower because `Rgba16Float` writes 8 bytes per pixel instead of 4. A test with an `Rgba8Unorm` target brought the main pass back to the P6 time, which confirms the cause. `Rg11b10Ufloat` writes 4 bytes but was still at the limit, changed 98% of teapot pixels by 1 or 2 levels, and has no alpha channel. Decision: keep `Rgba16Float` and accept the cost, which is 0.25% of a 60 FPS frame. The new main-pass baseline is the P7 number.

  Curve check: the scene has no light brighter than 1 yet. The brightest Sponza pixel at EV 0 is about 0.45 in linear terms. So at EV +1.5, `none` clips almost nothing. At EV +3, `none` clips 99.2% of the sunlit floor patch, while Reinhard, ACES and AgX clip 0% and keep the tile pattern. The clipping difference becomes visible at normal exposure when phase 2 adds a sun brighter than 1. Window mode, the T key and the title, waits for a free desktop.
- [x] Review: you pick the default curve from the four captures before merge. The operator picked AgX on 2026-12-19. `--tonemap` and the T key still offer all four curves for comparison.

## Later phases

Each phase gets a plan like this one after the phase before it lands.

2. **Physically based shading.** Normal maps, using Sponza's tangents. Metallic-roughness materials with the GGX specular model. Image-based lighting from an HDR environment map: a prefiltered specular map, diffuse sky light and a BRDF lookup table. One sun light. Planned in detail in [phase-2-plan.md](phase-2-plan.md), as eight PRs, with real light units (UE5-style lux, nits and EV100) and DXC on DX12. That plan uses 9 spherical harmonics coefficients instead of an irradiance map, and moves one sun shadow map forward from phase 3.
3. **Global illumination and automatic exposure.** Irradiance probes baked at load for sky light and bounced light, a path-traced reference mode to score against, and automatic exposure (moved from phase 4). Planned in detail in [phase-3-plan.md](phase-3-plan.md), as four PRs. On 2026-12-23 the operator chose this in place of the old phase 3 ("shadows and many lights"), because a path-traced reference of Sponza showed missing global illumination costs 0.47 mean FLIP at the golden pose, while better sun shadows remove at most 0.008 and Sponza has no local lights.
4. **Post-processing.** Planned in detail in [phase-4-plan.md](phase-4-plan.md), as four PRs: sky reflections occluded by the probes along the reflection direction, ground-truth ambient occlusion (GTAO) at half resolution, temporal anti-aliasing (TAA) with reprojection from the camera and the depth buffer, and energy-conserving bloom. The plan proposes two scope changes, which wait for the operator. It adds the specular occlusion, because against the path-traced reference after phase 3 it is the largest gap per millisecond (0.009 mean FLIP at EV100 15 and 0.034 auto-exposed, for 0.08 ms). It moves screen-space reflections to phase 6, because on Sponza they remove only 0.003 and 0.007 and ray-traced reflections replace them. Motion vectors come from the camera and the depth buffer while the scene stays still; a velocity buffer comes with moving objects.
   - After phase 4, as polish: cascaded shadow maps and soft sun shadows (PCSS).
   - Clustered forward shading for hundreds of point and spot lights waits for a scene with authored lights, for example phase 5's heavier scene.
5. **GPU-driven rendering.** Bindless material textures. GPU frustum culling and occlusion culling with a depth pyramid. `multi_draw_indexed_indirect_count`, so that one draw call draws the whole scene.
6. **Ray tracing.** Ray-traced shadows and reflections (the reflections also replace screen-space reflections, if the operator accepts phase 4's proposal), first with wgpu's experimental ray query on Vulkan. On 2026-12-18 wgpu 30 reported ray query, ray tracing pipelines and mesh shaders on Vulkan, but none of them on DX12. A raw Vulkan (`ash`) or DX12 (`windows`) backend is built only if wgpu's support turns out too limited or too slow for this phase. Measure that before deciding.

## What this plan does not prove yet

- The perf budgets in P6 and P7 are guesses. Each one is replaced by the first measured number.
- Whether DX12 and Vulkan produce identical pixels after P6 is untested. Texture filtering can differ by driver, so the backend comparison may need a looser limit from P6 on.
- Bistro, a larger test scene, is not in glTF format. Phase 5 needs a heavier scene than Sponza, and choosing one is left to that phase's plan.
