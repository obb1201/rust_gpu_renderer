# Plan: phase 2, physically based shading for Sponza

Goal: draw Sponza with the glTF metallic-roughness material model, normal maps, a sun and image-based lighting from an HDR sky, at 2560x1440 well inside the 60 FPS budget on the RTX 3090.

This file plans phase 2 of [the engine plan](engine-plan.md) as eight pull requests (PRs). The operator's choices are under [Operator decisions](#operator-decisions-2026-12-20). It uses the same format as phase 1. Every number in it was measured on 2026-12-19 and 2026-12-20 on this machine (RTX 3090, driver 617.24, wgpu 30.0.1), unless it is marked as an estimate.

Still open from phase 1: the P4 review box. The operator has not yet tried the camera controls (speeds and mouse feel). It does not block phase 2.

## What changes

At the end of phase 2:

- Materials use base colour, metallic, roughness, normal, occlusion and emissive textures, shaded with the BRDF of glTF 2.0 Appendix B.
- The light comes from an HDR sky image. Its sun is cut out of the image and drawn as an analytic directional light with one shadow map. The rest of the sky lights the scene through a prefiltered specular cubemap, a DFG lookup table and 9 spherical harmonics (SH) coefficients for diffuse light.
- The sky is visible behind the scene.
- A depth prepass keeps the shading cost to one fragment per pixel.
- `verify.ps1 compare` scores images with FLIP, and a white furnace test checks the BRDF in capture mode.

## PRs in landing order

| PR | Depends on | Files it may touch | Waits for your review |
|---|---|---|---|
| 2.0 `single-exe` | trunk | `Cargo.toml`, new `.cargo/config.toml`, `src/renderer.rs` (`create_instance` only), `.claude/skills/verify-renderer/` | no |
| 2.1 `flip-compare` | trunk | new `tools/imgcheck/` (its own crate), `Cargo.toml` (workspace), `.claude/skills/verify-renderer/` | no |
| 2.2 `gltf-materials` | trunk | `src/gltf.rs`, `src/scene.rs`, `src/vertex.rs`, `src/mips.rs`, `src/renderer.rs` (vertex layout and texture upload only), `Cargo.toml`, `tests/data/` | no |
| 2.3 `pbr-direct` | 2.0, 2.1, 2.2 | `src/renderer.rs`, `src/shader.wgsl`, `src/tonemap.rs`, `src/tonemap.wgsl`, new `src/brdf.rs`, `src/main.rs`, `src/capture.rs`, `tests/golden/` | **yes**, the look changes |
| 2.4 `depth-prepass` | 2.3 | `src/renderer.rs`, `src/shader.wgsl` | no |
| 2.5 `environment` | 2.4 | new `src/environment.rs`, new `src/environment.wgsl`, `src/renderer.rs`, `src/main.rs`, `src/capture.rs`, `Cargo.toml`, `scripts/fetch-assets.ps1`, `tests/golden/` | **yes**, the sky appears |
| 2.6 `ibl` | 2.5 | `src/environment.rs`, `src/environment.wgsl`, `src/renderer.rs`, `src/shader.wgsl`, `src/brdf.rs`, `tools/imgcheck/src/main.rs`, new `examples/make_spheres.rs`, new `tests/data/spheres.gltf` and `.bin`, `tests/golden/`, `.claude/skills/verify-renderer/` | **yes**, the look changes |
| 2.7 `sun-shadow` | 2.6 | `src/renderer.rs`, `src/shader.wgsl`, new `src/shadow.rs`, `tests/golden/` | **yes**, the look changes |

```text
2.0 single-exe -----\
2.1 flip-compare ----+--> 2.3 pbr-direct -> 2.4 depth-prepass -> 2.5 environment -> 2.6 ibl -> 2.7 sun-shadow
2.2 gltf-materials --/
```

2.0, 2.1 and 2.2 are independent and all branch from trunk. 2.0 and 2.2 both touch `src/renderer.rs`, in different functions, and all three touch `Cargo.toml`, so each one that lands later rebases. 2.3 to 2.7 form one chain, because each of them edits `src/renderer.rs` and `src/shader.wgsl`.

Every PR also updates `docs/CHANGELOG.md` and, where the layout changes, the "Code layout" part of `CLAUDE.md`.

## How every PR is verified

The phase 1 rules still hold. A PR is verified only when its unit, live and perf boxes are all checked.

- **Unit** means `cargo test`, `cargo clippy` and `cargo fmt --check` pass.
- **Live** means the real exe, driven through `verify.ps1` with no window: `capture`, `compare` and `bench`. Run it on both `vulkan` and `dx12`. This phase needs no window checks, because no PR changes input or window code.
- **Perf** means `verify.ps1 bench` in a release build at 2560x1440, 600 frames, at the golden pose `--camera 1,-0.35,0,-90,5` and at the default pose `--camera 0,2,6,0,-18.43`. Alternate parent and PR runs, five of each. Each PR names its own budget below. A PR fails when it is over its budget, or, where it has no budget of its own, when it breaks the phase 1 rule (parent median plus the largest of the spread, 5% and 0.0021 ms).
- **Golden images** keep `changedFraction` and add a FLIP score from 2.1 on. The limits are in [How to compare against a reference](#how-to-compare-against-a-reference). A PR that changes the look on purpose recaptures the goldens and waits for your review.

### The frame budget this phase starts from

Trunk `91e695c`, release, 2560x1440, 600 frames, 5 runs, medians of the run medians:

| Backend | Pose | GPU frame | main pass | tonemap pass | CPU frame |
|---|---|---|---|---|---|
| Vulkan | golden | 0.2181 ms (spread 0.0123) | 0.1761 ms | 0.0338 ms | 0.455 ms |
| Vulkan | default | 0.0788 ms (spread 0) | 0.0389 ms | 0.0317 ms | 0.316 ms |
| DX12 | golden | 0.2150 ms (spread 0.0123) | 0.1802 ms | 0.0328 ms | 0.513 ms |
| DX12 | default | 0.0676 ms (spread 0) | 0.0348 ms | 0.0317 ms | 0.403 ms |

A 60 FPS frame has 16.67 ms. Trunk uses 1.3% of it. The phase 2 budget for the whole GPU frame at the golden pose is **1.5 ms**, 9% of a frame, which leaves room for phases 3 and 4. The run folders are `target/verify/20261219-2354*-bench-*`.

## Gap analysis: what is missing, ranked

I captured Sponza and three Khronos test models with `--capture` and compared them with the screenshots that ship with each model (`screenshot/` at commit `6927e3f`) and with Sponza's `screenshot/large.jpg`. The models were MetalRoughSpheres, NormalTangentMirrorTest and DamagedHelmet. All three load with our reader, because each has a `glTF/` folder with separate files. None needs GLB, `data:` URIs or an extension, so nothing here forces the swap to the `gltf` crate. Blender is not installed, and the glTF Sample Viewer was not run. The Khronos screenshots use other cameras, other skies and another renderer, so I compared them by eye only.

| Rank | What the captures show | Evidence | Phase 2 PR | GPU cost at 2560x1440, golden pose |
|---|---|---|---|---|
| 1 | No specular reflection at all. Metal and non-metal spheres look the same matte colour. The helmet visor is flat grey-blue. | MetalRoughSpheres front capture against its screenshot. The metal rows in the screenshot mirror the sky. | 2.3 (sun highlight), 2.6 (sky reflection) | Shading moves the main pass from 0.178 ms to 0.661 ms (Vulkan) and 0.677 ms (DX12), measured with a stand-in shader. See [Prototype results](#prototype-results). |
| 2 | Light has no range. One unit-strength light plus a 0.12 constant ambient lights every surface the same way. The sky is a flat clear colour. | Sponza golden pose against `large.jpg`. The reference has bright lit areas and dark corners. | 2.5, 2.6 | Sky pass: about 0.03 ms (estimate from the tonemap pass, which is also one full-screen triangle: 0.033 ms). Precompute at load: 0.6 ms GPU. |
| 3 | No normal maps. The 15 test tiles in NormalTangentMirrorTest are flat, except the 5 "Geometry" tiles. Sponza's fabric and stone have no relief. | NormalTangentMirrorTest capture against `screenshot-larger.png`. | 2.2, 2.3 | Part of rank 1's cost: one more texture sample and a TBN transform. |
| 4 | Roughness and metalness are ignored. Sponza has real metals: materials 13 and 21 are 100% metal, material 20 is 86%, and the gold embroidery on the curtains (material 17) is 13.7% of its texture. | Channel statistics of Sponza's textures. | 2.2, 2.3 | One more texture sample. |
| 5 | Nothing casts a shadow. A sun that is 65% of the sky's light reaches the floor under every arcade. | The HDR sky measurement below, and the reference's dark arcades. | 2.7 (moved forward from phase 3) | Estimate: 0.1 to 0.3 ms for a 4096x4096 depth-only pass over 262,267 triangles. Not measured. |
| 6 | Rough metals lose up to 60% of their light. | White furnace: single-scatter GGX metal at roughness 1 returns 0.397 of the light. | 2.6 (energy compensation) | Arithmetic only, no extra texture sample. |
| 7 | No emissive or occlusion texture. Sponza uses neither. The helmet uses both, and the mirror test uses occlusion. | DamagedHelmet capture: the visor display is missing. | 2.2, 2.3 | Zero for Sponza. |
| 8 | Sampler wrap modes are ignored. MetalRoughSpheres asks for clamp-to-edge and prints a warning. | Load warning. | Not planned. It has no visible effect on these models. | none |
| 9 | Sky light leaks under the arcades. | Expected after 2.6. | Phase 4 (GTAO) | none in phase 2 |

## Shading model and its sources

The shading model follows glTF 2.0, which the scene format defines. Filament and Karis 2013 supply the real-time parts.

- **BRDF.** glTF 2.0 Appendix B, sections B.3.2 "Specular BRDF" (GGX `D` and the height-correlated Smith visibility `V`), B.3.3 "Diffuse BRDF" (Lambert, `baseColor / π`), B.3.4 "Fresnel" (Schlick), and B.3.5 "Metal BRDF and Dielectric BRDF" (`metal_brdf`, `dielectric_brdf` with `f0 = 0.04`, and `mix(dielectric_brdf, metal_brdf, metallic)`). `α = roughness²`. The note in B.3.2 says never to use `α = 0`, so clamp it, as Filament's "Roughness remapping and clamping" does.
- **Known flaw of the model.** B.3.6.3 "Coupling Diffuse and Specular Reflection" says that `fresnel_mix` "breaks ... energy conservation". The furnace prototype measured it: a white dielectric reflects 1.022 of the light at roughness 0 and 0.975 at roughness 1. The split-sum form below uses `diffuse * (1 - specular albedo)`, which reflects exactly 1.000.
- **Multiple scattering.** B.3.6.1 "Masking-Shadowing Term and Multiple Scattering", and Filament's "Energy loss in specular reflectance" and "Pre-integration for multiscattering". Filament's `DFG1` and `DFG2` terms replace Karis's `A` and `B` and fix the 60% loss of rough metals.
- **Image-based light.** Karis 2013, "Image-Based Lighting": "Split Sum Approximation", "Pre-Filtered Environment Map" (GGX importance sampling, `n = v = r`, weighted by `cos θ`) and "Environment BRDF" (the 2D lookup table). Filament "Processing light probes" and "Specular BRDF integration", plus the annex sections "Pre-filtered importance sampling" (sample a lower mip level when the sample's solid angle is large, which removes noise) and "Hammersley sequence".
- **Diffuse sky light.** Filament "Diffuse BRDF integration" and the annex "Spherical Harmonics": "only 4 or 9 coefficients (i.e.: 2 or 3 bands) are enough". The prototype below picks 9.
- **Sun.** Filament "Directional lights" (illuminance in lux, sun about 100,000 lx) and "Pre-exposed lights", which explains why sun values overflow 16-bit floats unless the exposure is applied to the lights.
- **Normal maps.** glTF 2.0 "Materials", "Additional Textures", "Normal Texture": the normal texture maps red to X, green to Y (+Y up) and blue to Z, and "SHOULD NOT contain blue values less than or equal to 0.5". "Meshes", "Using Primitive Data": missing tangents are calculated "using the default MikkTSpace algorithms". Filament "Normal mapping".
- **Occlusion.** Filament "Diffuse occlusion" and "Specular occlusion" (Lagarde's formula). The occlusion texture scales indirect light only, never the sun.

## Prototype results

All prototypes are throwaway code in `C:/Users/obb12/AppData/Local/Temp/claude/s/684985851572/scratchpad/phase2/` (`proto/` is a Cargo crate pinned to wgpu 30.0.1 and naga 30.0.1, the same versions as trunk; `mainpass/` is a patched copy of trunk). Nothing was added to `src/`.

### Sponza's textures and tangents

- **Metallic-roughness textures** are 1024x1024 RGB JPEGs, 20 unique files for 24 materials. Red is unused (mean 0.002). Green is roughness: over all texels the median is 0.596, the 1st percentile 0.000 and the 99th 1.000. Blue is metalness and is nearly binary: 0 for stone and cloth, about 1.0 for materials 13 and 21, 0.71 mean for material 20. `metallicFactor` and `roughnessFactor` are absent, so both are 1. Material 4 is a constant roughness 1.0. Material 2 has no textures and `metallicFactor: 0`.
- **Normal textures** are 24 RGB JPEGs, 1024x1024, `scale` absent (1). They break the spec in places: 2 textures have texels with Z = -1 and 8 have Z below 0, and decoded lengths reach 1.73 (black or white texels). The shader must normalise the sampled normal and clamp Z, for example `z = max(z, 0.01)` before `normalize`.
- **Tangents.** 102 of 103 primitives carry `TANGENT` (float VEC4). The one without has no normal texture. I ran the `mikktspace` crate (0.3.0) on Sponza's positions, normals and UVs. The directions match the file to 0.03 degrees at the 99th percentile. The sign `w` disagrees on 99.98% of corners when MikkTSpace gets glTF's UVs as they are, and on 0.095% (degenerate UVs) when it gets `v' = 1 - v`. **So generated tangents must use `1 - v`**, because glTF's UV origin is top-left and MikkTSpace expects bottom-left. MikkTSpace takes 282 ms for all of Sponza in a release build. Only DamagedHelmet (1 primitive, 15,452 triangles) needs it among our test models.
- **The `gltf` crate** (1.4.1) loads Sponza with all 69 images in 404 ms. Our reader decodes the 25 base colour images in about 220 ms. Phase 2 needs 44 more images, so decode them on several threads.

### Compute shaders for the sky precompute on Vulkan and DX12

naga 30.0.1 compiles all eight compute shaders on both backends: equirect to cube, mip downsample, GGX prefilter, DFG lookup table, brute-force irradiance cube, SH projection with workgroup memory, irradiance comparison, and sphere shading. Results are identical on both backends to the printed digit.

GPU time per pass, 4096x2048 sky into a 1024x1024 cube, medians of runs at full GPU clocks:

| Pass | Vulkan | DX12 |
|---|---|---|
| equirect to 1024² cube | 0.125 ms | 0.110 ms |
| all 10 mip levels | 0.081 ms | 0.089 ms |
| GGX prefilter, 256² base, 6 levels, 256 samples per texel | 0.262 ms | 0.234 ms |
| DFG lookup table, 128², 1024 samples | 0.180 ms | 0.179 ms |
| irradiance cube 32², brute force over the 64² level | 8.37 ms | 4.70 ms |
| SH9 projection over the 64² level | 0.008 ms | 0.013 ms |

- The whole precompute without the brute-force irradiance cube is about 0.65 ms of GPU work. The first DX12 runs took 6 to 30 times longer, because the GPU was still at idle clocks, so the load budget uses wall time.
- **DX12 shader compile time is a real risk.** wgpu 30 falls back to FXC when no DXC is present. FXC took 16.5 s and 24.6 s (two runs) to compile the SH projection shader, which loops over a workgroup array. With wgpu's `static-dxc` feature the same shader compiled in 0.82 s, but the exe grew from 7.9 MB to 30.5 MB. Every other shader compiled in 12 to 144 ms. Decision: project SH on the CPU, so no such shader exists, and print each pipeline's compile time at startup in 2.6. (On 2026-12-20 the operator chose DXC, see 2.0. The CPU projection stays, because it needs no shader at all.)
- Pipeline compile times on Vulkan: 14 to 65 ms each.

### Diffuse sky light: SH9 or an irradiance cubemap

Both were compared with a brute-force irradiance integral over 256x128 directions, and on shaded spheres with FLIP.

| Sky | SH9 error (median, p95, max) | 32² cube error (median, max) | FLIP, cube against SH9 on spheres |
|---|---|---|---|
| with the sun in the image | 5.6%, 35%, 57% | 0.04%, 4.7% | 0.029 |
| sun cut out (clamped at 200) | 1.3%, 4.4%, 6.1% | 0.03%, 0.5% | 0.0078 |

With the sun in the image, SH9 rings badly. With the sun cut out, SH9 differs from the cube by FLIP 0.0078, which is less than the 0.0086 that separates our own Vulkan and DX12 captures. Shading cost is the same: 0.071 ms for every pixel of 2560x1440 with either (Vulkan). Decision: cut the sun out and use SH9. The 9 coefficients fit in a uniform buffer, need no texture and no compute pass. Evaluate them as an unrolled polynomial: a loop over an array cost 0.136 ms instead of 0.082 ms under DXC.

### The HDR sky image

- The `image` crate with its `hdr` feature decodes Poly Haven's `kloofendal_48d_partly_cloudy_puresky_4k.hdr` (20.7 MB, 4096x2048) in 51 to 62 ms, plus 32 ms to convert to RGBA f32. The 1K version decodes in 3 ms.
- The sun peaks at a luminance of 74,609 at pixel (2437, 479), 47.9 degrees above the horizon. That matches the "48d" in the file name. The peak is above the largest 16-bit float, 65,504, so 16 pixels overflow an `Rgba16Float` texture unless they are clamped.
- Pixels brighter than 1000 cover 1.6e-4 sr and give 65.5% of the light that falls on a flat, upward-facing surface. The rest of the sky gives 34.5%. Cutting the sun out (clamping at 200 changes 243 pixels) and replacing it with a directional light keeps that 65.5%, makes SH9 accurate, and lets 2.7 cast its shadow.

### White furnace test

The furnace lights everything with radiance 1. A correct, energy-conserving surface with base colour 1 then looks the same as the background. Sphere means, roughness 0, 0.2, 0.4, 0.6, 0.8, 1:

| BRDF | Metal | Dielectric |
|---|---|---|
| split-sum, glTF mix (planned) | 1.000 0.997 0.944 0.800 0.594 0.397 | 1.000 1.000 1.000 1.000 1.000 1.000 |
| brute force of glTF Appendix B, 4096 samples | 1.000 0.996 0.944 0.800 0.594 0.394 | 1.022 1.021 1.013 0.998 0.985 0.975 |
| naive: diffuse plus specular, no Fresnel weighting | as planned | 1.065 1.064 1.055 1.041 1.028 1.018 |
| naive: Lambert without `1/π` | as planned | 3.003 to 3.104 |

So the test works. A dielectric limit of 1% catches both naive BRDFs, and the metal row shows the 60% single-scatter loss that energy compensation must remove. Capture mode can run the test once it has a uniform-sky option and a sphere scene: the readback path is the one capture already uses. Measure on a `--tonemap none` capture with the sky at 0.5, so 8-bit output does not clip.

### Split-sum against a brute-force reference

On a 6x2 sphere grid, with the sun cut out of the sky, the split-sum result scores mean FLIP 0.043 against an 8192-sample Monte Carlo reference of the same BRDF and sky. The error sits in rough metals, which split-sum draws up to 17% darker (0.104 against 0.126 at roughness 1). Karis 2013 names the cause in "Pre-Filtered Environment Map": the `n = v = r` assumption "is actually the larger source of error". With the sun left in the sky the score is 0.127, and rough metals are 27% darker, which is one more reason to cut the sun out.

### Main pass cost with physically based shading

I patched a copy of trunk's `shader.wgsl` with a stand-in for the full shader: 4 more texture samples (standing in for metallic-roughness, normal, prefiltered cube and lookup table), a TBN transform, GGX sun lighting and SH9. Golden pose, 2560x1440, 5 alternating runs each:

| Build | Vulkan main pass | DX12 main pass |
|---|---|---|
| trunk | 0.178 ms | 0.180 ms |
| stand-in shading | 0.661 ms (0.658 to 0.667) | 0.677 ms (0.671 to 0.685) |
| stand-in shading plus depth prepass | 0.334 ms (0.333 to 0.335) | 0.328 ms (0.327 to 0.331) |

At the default pose (Vulkan): trunk 0.038 ms, stand-in 0.078 ms, stand-in with prepass 0.066 ms. The prepass image equals the plain one (FLIP 0.0013). The limiter is overdraw: the forward pass shades hidden fragments, and the prepass halves the cost. The stand-in samples one texture several times, which hits the cache more often than 4 different textures will, so the real shader may cost more.

### How to compare against a reference

FLIP (NVIDIA, through the `nv-flip` 0.1.2 crate, which builds the C++ code with the MSVC toolchain) scores a 1280x720 pair in about 0.4 s. I calibrated it on Sponza golden-pose captures:

| Pair | mean FLIP | `changedFraction` (over 24 in a channel) |
|---|---|---|
| the same build captured twice | 0.0000 | 0 |
| Vulkan against DX12 | 0.0086 | 0.00089 |
| exposure +0.1 EV | 0.069 | 0 |
| exposure +0.25 EV | 0.133 | 0 |
| exposure +0.5 EV | 0.222 | 0 |
| exposure +1 EV | 0.371 | 0.819 |
| AgX against ACES | 0.396 | 0.836 |
| camera moved 0.01 units | 0.160 | 0.174 |

The current metric misses a half-stop brightness change completely. FLIP sees it. Limits for this phase:

- Same backend, same build: mean FLIP at most 0.001.
- Vulkan against DX12: mean FLIP at most 0.02.
- Phase 2 renderer against the prototype's brute-force spheres: 0.05 counts as a match (split-sum scored 0.043).
- The Khronos screenshots have other cameras and skies. They are a check by eye, not a score.

## 2.0 `single-exe`: DXC built in, C runtime linked statically

Why: the operator chose DXC (decision 7) and a program that needs nothing installed (decision 8). Today the release exe imports `vcruntime140.dll`, which a clean Windows PC may not have. wgpu's default DX12 compiler, FXC, took 16.5 s and 24.6 s on a loop-heavy prototype shader, against 0.82 s with DXC, and DXC supports newer shader models that later phases (ray tracing) need.

- [x] Depends on: trunk.
- [x] Files: `Cargo.toml` (wgpu feature `static-dxc`), new `.cargo/config.toml` (`[target.x86_64-pc-windows-msvc] rustflags = ["-C", "target-feature=+crt-static"]`), `src/renderer.rs` (`create_instance` only), `.claude/skills/verify-renderer/`.
- [x] Change: turn on `static-dxc` and set the DX12 shader compiler to static DXC in the instance's backend options. Check the exact field names in the wgpu 30 source under `~/.cargo/registry/src`. Vulkan is unchanged. Link the MSVC C runtime statically through `.cargo/config.toml`. Add a `verify.ps1 imports` command that lists the DLLs the release exe imports and fails on any DLL outside an allowed list (Windows system DLLs, the `api-ms-win-*` sets, `vulkan-1.dll`, `opengl32.dll`). Built: `InstanceDescriptor::backend_options.dx12.shader_compiler = Dx12Compiler::StaticDxc`, then `with_env()`, so `WGPU_DX12_COMPILER` still overrides it.
- [x] Result you see: the same pictures. The release exe grows by about 22.6 MB (7.9 MB to 30.5 MB measured in the prototype). Measured: 9,771,520 to 32,726,016 bytes, +22.95 MB. The parent exe imported `vcruntime140.dll` and six `api-ms-win-crt-*` sets; the new one imports neither, because the UCRT is linked in too.
- [x] Unit: `cargo test` passes. `verify.ps1 imports` passes and shows no `vcruntime140.dll`, `msvcp140.dll` or `dxcompiler.dll`. Copy the release exe alone into an empty folder and run `--capture` there with the Sponza path given in full: it saves the PNG. Measured: 88 tests pass, clippy and fmt clean; `imports` passes with 16 system DLLs and fails on the parent exe (`vcruntime140.dll`); alone in an empty folder with `PATH` set to `C:\Windows\System32;C:\Windows`, DX12 and Vulkan captures save the PNG and match the golden (Vulkan byte for byte).
- [x] Live: on DX12, both goldens match with mean FLIP at most 0.02 (record whether they are byte-identical). A `RUST_LOG=info` run on DX12 shows DXC in use, or another check proves it, for example a shader that FXC rejects. On Vulkan both goldens are byte-identical. Measured (FLIP from the prototype's `flipcmp`, the same `nv-flip` 0.1.2 that 2.1 adds): DX12 teapot byte-identical; DX12 Sponza mean FLIP 0.0087 (trunk FXC 0.0086), not byte-identical (368,902 pixels differ, changedFraction 0.000895), and DXC against FXC on DX12 is mean FLIP 0.0001 (1,823 pixels differ). wgpu logs the compiler at debug level, so the proof is `RUST_LOG=wgpu_hal::dx12::instance=debug`: `Using static DXC for shader compilation` (trunk: `Using FXC`). Vulkan: both goldens byte-identical.
- [x] Perf: DX12 bench at both poses passes the phase 1 rule against trunk. Record the release exe size and the DX12 time from start to the first saved frame, before and after. Measured, 5 alternating pairs: golden pose GPU 0.2263 ms parent and PR (rerun: also 0.2263 and 0.2263), default pose 0.0676 ms parent against 0.0686 ms PR (limit 0.0710). Start to saved Sponza frame (release, DX12, 7 alternating pairs): 1579 ms before, 1551 ms after. Exe size: see Result.

## 2.1 `flip-compare`: score images with FLIP

Why: every later PR changes how things look. The current metric (`changedFraction`) reports 0 for a +0.5 EV brightness change, so it cannot judge shading changes.

- [x] Depends on: trunk (branched from `engine/phase2-plan`).
- [x] Files: new `tools/imgcheck/Cargo.toml` and `tools/imgcheck/src/main.rs`, `Cargo.toml` (workspace, `default-run`, `opt-level = 3` for `imgcheck` in debug builds), `Cargo.lock`, `.claude/skills/verify-renderer/` (`scripts/verify.ps1`, `SKILL.md`, `features/capture.md`). Changed from the plan: `imgcheck` is its own crate in the workspace, not `src/bin/imgcheck.rs`. As a second binary of the renderer's package, `nv-flip` joined the renderer's dependency list, which changes the renderer's build hash: its release exe kept its size (9,771,520 bytes) but 1,089,337 bytes of it moved. As its own crate, the renderer's inputs do not change and cargo reports it `Fresh`.
- [x] Change: `imgcheck flip <a.png> <b.png> [--heatmap out.png]` prints `{"mean": .., "p95": .., "p99": .., "max": ..}` (`a` is FLIP's reference; exit 2 for bad arguments, 1 for unreadable files or different sizes). `verify.ps1 compare` calls `target/debug/imgcheck.exe`, adds `meanFlip` and `p99Flip` to its JSON, takes `-MaxFlip F` (default: no limit) and `-Heatmap <png>`. It uses `nv-flip` 0.1.2, the version the calibration used (0.2.0 exists).
- [x] Result you see: `compare` prints `meanFlip` and `p99Flip` after `exactDifferentPixels`. A 1280x720 pair takes about 0.5 s in `imgcheck` (built with `opt-level = 3` in debug too) and 1.5 s for the whole `compare`.
- [x] Unit: `cargo test` runs 5 tests in `imgcheck` (an image against itself scores 0; one channel shifted by 64 scores above 0.1; different sizes are an error; nearest-rank percentiles; argument parsing) and the 88 renderer tests. `cargo clippy --all-targets` and `cargo fmt --check` pass and cover both crates.
- [x] Live: the calibration table, rerun on 2026-12-20 with fresh debug captures and `compare` (Vulkan unless named, golden pose, 1280x720). Same build twice: mean FLIP 0 (also golden against a new capture: 0). Vulkan against DX12: 0.008662 (p99 0.0528). +0.1 EV: 0.0686. +0.25 EV: 0.1334. +0.5 EV: 0.2221. +1 EV: 0.3706. AgX against ACES: 0.3957. Camera moved 0.01 units along x: 0.1596. All match the table above to its printed digits. `-MaxFlip 0.005` fails the Vulkan against DX12 pair with exit 1, and `-MaxFlip 0.02` passes it.
- [x] Perf: the renderer exe did not change. `git diff --stat` touches no file under `src/`, `assets/` or `tests/`, and `cargo build --release -v` prints `Fresh rust_gpu_renderer`. After `cargo clean --release -p rust_gpu_renderer`, the PR's release exe has trunk's size (9,771,520 bytes) and differs from trunk's in 24 bytes, all in the link time stamps and the PDB id. Two builds of trunk differ in the same places (20 bytes). Bench of that exe, golden pose, 2560x1440, 600 frames, trunk and PR runs alternated 5 times: Vulkan 0.2181 ms against 0.2181 ms, DX12 0.2150 ms against 0.2140 ms. Both pass the phase 1 rule.

## 2.2 `gltf-materials`: read every texture and tangent

Why: the shader needs metallic-roughness, normal, occlusion and emissive textures, and tangents. This PR only loads and uploads them, so the next PR changes the shader alone.

- [x] Depends on: trunk. Branch `engine/p2.2-gltf-materials` from `engine/phase2-plan` (trunk `91e695c` plus these docs).
- [x] Files: `src/gltf.rs`, `src/scene.rs`, `src/vertex.rs`, `src/mips.rs`, `src/renderer.rs` (vertex layout and texture upload only), `Cargo.toml` (add `mikktspace`), `tests/data/`. Also, outside the list: new `src/parallel.rs` and its `mod` line in `src/main.rs` (one thread pool helper for image decoding and mip building), one line in `src/obj.rs` (the new `tangent` field), `CLAUDE.md` and `docs/CHANGELOG.md`.
- [x] Change: `Material` gains `metallic_factor`, `roughness_factor`, `metallic_roughness_texture`, `normal_texture` with `scale`, `occlusion_texture` with `strength`, `emissive_texture` and `emissive_factor`. `Image` gains its encoding (`Srgb` for base colour and emissive, `Linear` for the others). An image used in both encodings is uploaded twice. `mips.rs` averages linear images without the sRGB table. `Vertex` gains `tangent: [f32; 4]` (32 to 48 bytes). The reader takes `TANGENT` from the file. When a primitive has a normal texture and no tangents, it generates them with `mikktspace` using `1 - v`. Images decode on several threads. The renderer uploads every texture but does not sample the new ones yet. Built as planned, with two additions. First, mipmaps are also built on several threads: with all 69 images, building them on one core took about 1.0 s of a 1.8 to 1.9 s load and broke the 1.5 s load limit below. Each thread builds and uploads its own textures (`parallel::map`, `std::thread::scope`, no new crate). Second, MikkTSpace gives each triangle corner its own tangent, so a mesh that needs generated tangents is split into one vertex per corner and identical corners are merged again (DamagedHelmet keeps its 14,556 vertices). Meshes without tangents get `Vertex::NO_TANGENT` (1, 0, 0, 1), not zeros, so a shader that normalises it gets no NaN. `mikktspace` is built with its `glam` feature instead of the default `nalgebra`, which adds only `glam` 0.15.
- [x] Result you see: the same pictures. A new load line: `Materials: 25 (24 with normal maps, 24 with metallic-roughness, 0 with occlusion, 0 emissive), tangents: 102 from file, 0 generated` for Sponza. Measured: exactly this line. The `Images:` line is now `Images: 69 decoded in 79 to 111 ms, 380.3 MB with mips` (25 images, about 220 ms and 134.2 MB before). With every texture loaded, the GPU memory in use during a Vulkan bench of Sponza grew by 192 MiB (`nvidia-smi`, 3 alternating runs each, parent 523 MiB above idle, PR 715 MiB), against the computed 246.1 MB (234.7 MiB) of new textures. The gap is not explained; a guess is that Windows does not keep textures that no draw reads resident in video memory.
- [x] Unit: green is roughness and blue is metalness, read from a 2x2 test image. Tangents generated for `two_triangles.gltf` with a normal texture point along +U and have `w = 1`. A test fixture with its V axis flipped gets `w = -1`. Measured: `cargo test` passes 98 tests (`green_is_roughness_and_blue_is_metalness` with the new `tests/data/metal_rough.png`, `generated_tangents_point_along_u_with_w_1`, `generated_tangents_of_a_flipped_v_axis_have_w_minus_1`, plus tests for file tangents, both encodings of one file, glTF default factors, linear mip averaging and `parallel::map`). With `v` instead of `1 - v`, both generated-tangent tests fail. `cargo clippy --all-targets` and `cargo fmt --check` are clean. A throwaway test that made MikkTSpace tangents for all of Sponza and compared them with the file: `w` differs on 750 of 786,699 corners (0.095%), and the directions differ by 0.0198 degrees at the 99th percentile, the same as the prototype.
- [x] Live: both goldens match with mean FLIP 0 on Vulkan and at most 0.02 on DX12. DamagedHelmet loads with `1 generated`. NormalTangentMirrorTest loads with `1 from file`. Measured with `verify.ps1 capture` and `compare` (FLIP from 2.1 was not available yet, so `changedFraction` and `exactDifferentPixels` stand in): on Vulkan both goldens are byte-identical (`exactDifferentPixels` 0). On DX12 the teapot is byte-identical and Sponza has `changedFraction` 0.000895 and 368,934 differing pixels, the same numbers trunk has. Release captures of the parent and this PR are byte-identical on both backends for Sponza, DamagedHelmet, NormalTangentMirrorTest and MetalRoughSpheres. Load lines: DamagedHelmet `Materials: 1 (1 with normal maps, 1 with metallic-roughness, 1 with occlusion, 1 emissive), tangents: 0 from file, 1 generated`; NormalTangentMirrorTest `Materials: 1 (1 with normal maps, 1 with metallic-roughness, 1 with occlusion, 0 emissive), tangents: 1 from file, 0 generated`; MetalRoughSpheres `Materials: 1 (0 with normal maps, 1 with metallic-roughness, 0 with occlusion, 0 emissive), tangents: 0 from file, 0 generated`.
- [x] Perf: the main pass passes the phase 1 rule at both poses (the vertex grows by 16 bytes). Release load time to the first saved frame is at most 1.5 s. It was about 1.0 s after P6. Measured with `verify.ps1 bench`, Sponza, 2560x1440, 600 frames, 5 alternating parent and PR runs, medians of the run medians (parent and spread, then PR, then the limit):

  | Backend | Pose | main pass | GPU frame |
  |---|---|---|---|
  | Vulkan | golden | 0.1838 (0.0020), 0.1864, limit 0.1930: pass | 0.2273 (0.0031), 0.2289, limit 0.2387: pass |
  | Vulkan | default | 0.0379 (0.0010), 0.0379, limit 0.0400: pass | 0.0788 (0.0010), 0.0788, limit 0.0827: pass |
  | DX12 | golden | 0.1905 (0.0031), 0.1848, limit 0.2000: pass | 0.2263 (0.0041), 0.2202, limit 0.2376: pass |
  | DX12 | default | 0.0348 (0), 0.0358, limit 0.0369: pass | 0.0676 (0.0010), 0.0696, limit 0.0710: pass |

  The largest change is 0.0026 ms (Vulkan, golden pose), inside the noise: 50% more vertex bytes (9.2 MB instead of 6.2 MB for Sponza's 192,496 vertices) is about 0.003 ms at the 3090's 936 GB/s (an estimate, not measured). Release wall time from start to the saved 1280x720 golden-pose capture, 5 alternating runs each: parent 1415 ms on Vulkan and 1472 ms on DX12, PR 938 ms and 1023 ms (medians). Image decoding fell from about 250 ms to 85 ms. Of the PR's time, about 210 to 380 ms is opening the GPU and 185 to 350 ms is `Renderer::new` (measured once with temporary timers). Before mipmaps were built in parallel, the PR took 1769 ms (Vulkan) and 1929 ms (DX12), and the mipmaps alone took 1.0 s. The parent's 1.4 s is more than the 1.0 s measured after P6. P7 added work since, and other programs shared the CPU during these runs, but neither cause was measured.

## 2.3 `pbr-direct`: glTF BRDF, normal maps and the sun

Why: this is the biggest visible gap. Surfaces get roughness, metalness and relief, lit by one sun.

- [x] Depends on: 2.0, 2.1, 2.2. Branch `engine/p2.3-pbr-direct` from `engine/phase2` (`f787967`, which has all three merged).
- [x] Files: `src/renderer.rs`, `src/shader.wgsl`, `src/tonemap.rs`, `src/tonemap.wgsl`, new `src/brdf.rs`, `src/main.rs`, `src/capture.rs`, `src/obj.rs`, `tests/golden/`. Built: all of them except `src/tonemap.wgsl`, which needed no change (it already applies `exp2(exposure_ev)`, now the compensation, and the absolute exposure is folded into the lights on the CPU). Also `CLAUDE.md`, `docs/CHANGELOG.md` and `.claude/skills/verify-renderer/` (`SKILL.md`, `features/capture.md`, `features/teapot-render.md`). Outside the plan, in `src/obj.rs`: normals are now averaged over every vertex at the same position (with -0 equal to 0). The teapot file repeats the vertices along its patch seams, and the new specular highlight showed each seam as a hard crease. The teapot keeps 3644 vertices; 3241 positions are distinct.
- [x] Change: the fragment shader implements glTF Appendix B.3.5 with `α = max(roughness², 0.002)`. Found in 2.2: `Material::plain` now uses glTF's defaults (metallic 1, roughness 1), which would turn the OBJ teapot into rough metal, so `obj.rs` gives its material metallic 0 and roughness 0.5. One Sponza corner has a zero-length tangent, so the shader falls back to the geometric normal when the tangent's length is near 0 (no NaN). Normal maps use the TBN frame with the tangent's `w`, clamp the sampled Z to at least 0.01 and normalise. Occlusion scales only the ambient term. Emissive is added (glTF emissive is in nits once multiplied by `KHR_materials_emissive_strength`, which Sponza does not use). The fixed light becomes a `Sun` (direction, colour, illuminance in lux) in a uniform buffer, with a `--sun yaw,elevation,lux` flag (default until 2.5: elevation 48 degrees, 100,000 lux). Real light units (decision 2): the camera gets an absolute exposure, `--ev100 <value>` (default 15, the "sunny 16" value for a sunlit scene), with `exposure = 1 / (1.2 × 2^EV100)` (Filament, "Physically based camera"). `--exposure` stays as exposure compensation in stops on top of it, as in UE5. The CPU multiplies every light's intensity by `exposure` before it writes the uniform buffer (pre-exposure, Filament "Pre-exposed lights"), so the HDR target holds values near 1 and never overflows `Rgba16Float`. The tone mapping pass then applies only the compensation. Until 2.6, a constant ambient of 5,000 nits (a rough clear-sky value, an estimate) stands in for the sky. `src/brdf.rs` holds a CPU copy of the BRDF and the exposure math for tests.
  Built as described. The sun default is azimuth 280 (the camera yaw convention: 0 looks along -z, 90 along +x), elevation 48, 100,000 lux, white. Azimuth 280 puts the sun above the far end of the atrium, 10 degrees to the right of its long axis. A throwaway CPU ray cast through Sponza's triangles, at the golden pose, counted the floor pixels the sun reaches: in a 15-degree sweep only azimuths 75 to 105 and 255 to 285 reach any, because the roof opening is a long, narrow slot. At 128x72: 250 gives 15 pixels, 260 196, 270 339, 280 206, 290 14. At 270 the sun runs exactly along the axis and both arcade walls get grazing light (N·L near 0); 280 keeps most of the floor patch, in the lower-left foreground with a diagonal shadow edge, and lights the faces of the left arcade's columns. This only shows once 2.7 adds the shadow map: without shadows every upward face is sunlit. The ambient specular uses Karis's analytic fit of the environment BRDF (mobile `EnvBRDFApprox`) until 2.6 brings the lookup table, and the diffuse ambient is weighted by `1 - spec`. `--ev100` takes -10 to 30; `--sun` takes any finite azimuth, an elevation from -90 to 90 (a sun below the horizon is allowed, it lights only downward faces) and lux of 0 or more. Per frame, a 64-byte `FrameParams` uniform (group 0, binding 1); per material, a 48-byte `MaterialParams` in one buffer at 256-byte slots (group 1 binding 0, textures 1 to 5, sampler 6); `DrawData` shrank to 128 bytes.
- [ ] Result you see: metal looks like metal and cloth has a weave. MetalRoughSpheres shows sun highlights that widen and dim along the roughness axis. Seen, not ticked: cloth shows its weave and stone its relief, and the highlights widen and dim from the second sphere on, but the first sphere (roughness 0) shows almost none, see the roughness box. Metal reads as metal only where it catches the sun; elsewhere it shows the flat 5,000-nit ambient, so the metal spheres look grey until 2.6 reflects the sky. Left for the operator's review.
- [x] Unit: `brdf.rs` matches hand-computed values of `D`, `V` and Fresnel at three points to 1e-5. A CPU furnace integral (1024 samples) gives the prototype's values: dielectric 1.022 plus or minus 0.005 at roughness 0, metal 0.394 plus or minus 0.01 at roughness 1. Exposure: EV100 15 gives `exposure` 2.543e-5, and a white Lambert surface facing a 100,000 lux sun then has a pre-exposed value of 0.8095 (`100000 / π × exposure`) to 1e-4. `--ev100` and `--sun` parse and reject bad values with exit code 2. Measured: `cargo test` passes 110 renderer tests and 5 `imgcheck` tests; `cargo clippy --all-targets` and `cargo fmt --check` are clean. `D`, `V` and Fresnel each at three points (for example `D(n·h 0.8, roughness 0.3)` = 0.16427507, `V(0.5, 0.7, roughness 0.4)` = 0.622034, `F(f0 0.04, v·h 0.1)` = 0.6068704, computed by hand in PowerShell) to 1e-5. Furnace, 1024 Hammersley samples per view angle, 64 rings with `n·v²` uniform on 0 to 0.95: dielectric at roughness 0 1.0218, metal at roughness 1 0.3938 (also dielectric at roughness 1 0.9747, metal at roughness 0 1.0000). EV100 15 gives 2.543e-5 and the Lambert value is 0.8095. The release exe exits 2 with one `error: bad --ev100 ...` or `error: bad --sun ...` line for `--ev100 abc`, `31` and `inf`, and `--sun 1,2`, `0,91,100000`, `0,45,-1` and `a,b,c`.
- [x] Live, normal maps: capture NormalTangentMirrorTest at `--camera 0,0,4.2,0,0`. In each row, crop the "Geometry" tile and the "Normal", "V Mirror" and "U Mirror" tiles. Each tile scores mean FLIP at most 0.1 against the row's "Geometry" tile. Build once with the green channel flipped and show that the same check fails. Calibrate the 0.1 limit from both runs before relying on it. Measured (Vulkan, 1280x720, 65x65-pixel tiles cropped at the tile centres, `imgcheck flip` with the Geometry tile as reference): the correct build scores at most 0.0743 (mean 0.056) on the left, dielectric group and at most 0.0321 on the right, metal group. A build with the normal map's green channel flipped scores up to 0.2042 (mean 0.136) on the left group, with 10 of its 15 tiles above 0.1, so the check fails; the shader was restored and the correct build recaptured. On the metal group the flipped build scores at most 0.0365: under one sun and a constant ambient its tiles show only a small highlight, so the metal group cannot see the flip. So 0.1 works as a limit for the dielectric group only: it sits between the correct build's worst tile (0.074) and the flipped build's mean (0.136); 2.6's sky reflections should make the metal group usable.
- [ ] Live, roughness: on MetalRoughSpheres, the brightest pixel of each sphere in the top row gets dimmer from left to right. Not met for the first sphere. Measured at `--camera 0,0,4.2,0,0`, 1280x720, brightest pixel (green channel) of the 7 top-row spheres: with AgX 247, 255, 255, 236, 202, 167, 146; with `--tonemap none --exposure -8` 49, 185, 74, 30, 13, 5, 3. From the second sphere on it falls strictly. The first sphere has roughness 0, so `alpha` is 0.002 and its sun highlight is about 0.06 pixels wide: no pixel centre lands on its peak. This is sampling, not the BRDF (the CPU tests check `D` at small roughness). Options for the operator: accept it, measure only spheres 2 to 7, or wait for 2.5's sun disc, which gives the highlight a real size.
- [x] Live, exposure: at the golden pose, `--ev100 14` doubles the brightness of a mid-grey sunlit area compared with `--ev100 15` (within 5%, measured before the tone curve with `--tonemap none` on an area below 0.5), and `--ev100 15 --exposure 1` gives the same capture as `--ev100 14` (mean FLIP at most 0.001). Measured on the floor area 560..760 x 600..715 at 1280x720, linear values decoded from the sRGB capture: mean 0.19 at EV100 15 and 0.38 at EV100 14, ratio 1.9996, maximum 0.26 and 0.53, no pixel clipped. `--ev100 15 --exposure 1` against `--ev100 14`: `exactDifferentPixels` 0, mean FLIP 0.
- [x] Live, goldens: recapture `sponza-textured.png` and `teapot.png` on Vulkan. DX12 matches them with mean FLIP at most 0.02. Look at both. Measured: recaptured with the debug exe on Vulkan; a second Vulkan capture of each is byte-identical. DX12 Sponza: mean FLIP 0.0095, p99 0.078, `changedFraction` 0.000869, 354,937 pixels differ. DX12 teapot: 1 pixel differs, mean FLIP 0. Looked at both: the teapot is tan with a soft highlight and smooth (after the `obj.rs` seam fix); Sponza is backlit by the sun from the far end, with cloth weave and stone relief. Found in 2.4: the committed `sponza-textured.png` came from the build with the normal map's green channel flipped, not from the final 2.3 code (mean FLIP 0.029 between them); 2.4 recaptured it.
- [x] Perf: main pass at most 0.8 ms at the golden pose on both backends. The stand-in measured 0.661 ms on Vulkan and 0.677 ms on DX12. Measured with release builds, Sponza, 2560x1440, 600 frames, 5 alternating parent (`engine/phase2`, built in a separate worktree) and PR runs per backend and pose, medians of the run medians (parent and spread, then PR):

  | Backend | Pose | main pass | GPU frame | tonemap |
  |---|---|---|---|---|
  | Vulkan | golden | 0.1792 (0.0061), **0.3891** | 0.2202, 0.4352 | 0.0338, 0.0338 |
  | Vulkan | default | 0.0358 (0.0041), 0.0502 | 0.0737, 0.0891 | 0.0297, 0.0307 |
  | DX12 | golden | 0.1823 (0.0010), **0.4024** | 0.2171, 0.4372 | 0.0338, 0.0328 |
  | DX12 | default | 0.0369 (0.0031), 0.0502 | 0.0696, 0.0840 | 0.0328, 0.0317 |

  The PR's five main-pass runs spread by at most 0.0082 ms (DX12, golden pose). The main pass is about half the 0.8 ms budget, and cheaper than the stand-in (0.661 ms), which did more per pixel (SH9 and two more samples). The CPU frame time rose by the same amount as the GPU time (Vulkan golden 0.41 to 0.64 ms), because bench's CPU time includes waiting for the GPU.
- [x] Review: you look at the new goldens and at the three test models before merge. Approved by the operator on 2026-12-20 from the before and after captures.

## 2.4 `depth-prepass`: shade each pixel once

Why: the stand-in shader halves its cost with a depth prepass, because Sponza's overdraw makes the forward pass shade hidden fragments.

- [x] Depends on: 2.3. Branch `engine/p2.4-depth-prepass` from `engine/phase2` (`5fda13a`).
- [x] Files: `src/renderer.rs`, `src/shader.wgsl`. Also `tests/golden/` (both goldens recaptured, see Live), `CLAUDE.md`, `docs/CHANGELOG.md` and `.claude/skills/verify-renderer/features/capture.md`.
- [x] Change: inside the main pass, draw all opaque items first with a pipeline whose colour write mask is empty. Then draw them with depth compare `LessEqual` and depth writes off. Mark the vertex output position `@invariant`. Masked items keep today's pipeline and stay out of the prepass. Built as described. The prepass pipeline runs `vs_main` and a new `fs_depth` with no outputs (wgpu needs a fragment stage with the pass's colour target even when nothing is written), and has a layout with group 0 only, so it needs no material bind group. An `ItemPipeline` enum (`Prepass`, `Opaque`, `Masked`) maps to each pipeline's fragment shader, colour writes, culling and depth state.
- [x] Result you see: the same picture.
- [x] Unit: `cargo test` passes. Measured: 110 renderer tests and 5 `imgcheck` tests pass; `cargo clippy --all-targets` and `cargo fmt --check` are clean.
- [x] Live: both goldens match the 2.3 goldens with mean FLIP at most 0.002 on Vulkan. The prototype scored 0.0013. Measured against captures of the parent exe (`engine/phase2`, release), because **the committed 2.3 golden `sponza-textured.png` was captured by the deliberately broken build with the normal map's green channel flipped** (see the 2.3 normal map box): the 2.3 code draws it with mean FLIP 0.029 and 267,143 pixels different, and the same code with the green channel flipped back draws it byte for byte (`exactDifferentPixels` 0). The teapot golden was right (it has no normal map). PR against parent, 1280x720 golden pose and 800x600 teapot: Vulkan Sponza mean FLIP 0.000126 (p99 0.0028, 1,770 pixels differ, 2 by more than 24), Vulkan teapot 1 pixel (mean FLIP 1e-6); DX12 Sponza 0.00001 (81 pixels), DX12 teapot 13 pixels (mean FLIP 5e-6). All 1,770 Vulkan pixels come from `@invariant`, not from the prepass: the same build without `@invariant` differs from the parent in 1 pixel, and with the prepass switched off but `@invariant` kept it differs from the prepass build in 1 pixel. No pixel shows the clear colour or a z-fighting hole. Without `@invariant` the prepass also gave the parent's picture on this driver, but only `@invariant` guarantees it, so it stays. Both goldens were recaptured from this PR on Vulkan (debug exe; a second capture is byte-identical), and the Sponza golden now shows the correct normal maps. DX12 against the new goldens: Sponza mean FLIP 0.0099, p99 0.087, 354,588 pixels differ (`changedFraction` 0.0011); teapot 1 pixel, mean FLIP 0.
- [x] Perf (golden pose passed; default pose accepted with a miss): main pass at most 0.6 times the 2.3 main pass at the golden pose, on both backends. The stand-in went from 0.661 ms to 0.334 ms. At the default pose it must pass the phase 1 rule. Golden pose met, default pose **not met** by about 0.0025 ms. Measured with release builds, Sponza, 2560x1440, 600 frames, 5 alternating parent (`engine/phase2` in a separate worktree) and PR runs per backend and pose, medians of the run medians (parent and spread, then PR, then the limit): Decision 2026-12-20: the default-pose miss (+0.005 ms, 0.03% of a 60 FPS frame, from setting up all 262,267 triangles a second time) is accepted, because the golden pose saves 0.16 ms. Culling (phase 5) removes the fixed cost.

  | Backend | Pose | main pass | GPU frame |
  |---|---|---|---|
  | Vulkan | golden | 0.3891 (0.0133), **0.2248** (0.58x), limit 0.2335: pass | 0.4383, 0.2673 |
  | Vulkan | default | 0.0522 (0.0010), 0.0573, limit 0.0548: **fail** | 0.0932 (0.0010), 0.0973, limit 0.0979: pass |
  | DX12 | golden | 0.4004 (0.0072), **0.2304** (0.58x), limit 0.2402: pass | 0.4352, 0.2632 |
  | DX12 | default | 0.0512 (0.0020), 0.0563, limit 0.0538: **fail** | 0.0840 (0.0031), 0.0901, limit 0.0882: **fail** |

  What the number is made of, measured with a throwaway build that can skip parts of the main pass (3 runs each, Vulkan; DX12 within 0.003 ms): at the golden pose the prepass alone costs 0.069 ms, shading the opaque items after it 0.135 ms and the masked items 0.020 ms. At the default pose the prepass costs 0.029 ms and saves only about 0.024 ms of shading. The prepass has a fixed geometry cost: at 640x360, 16 times fewer pixels, it still costs 0.021 ms (0.0205 to 0.0225), the time to set up all 262,267 triangles a second time (about 12 billion triangles per second, inferred). A prepass vertex shader that reads only the position cost the same (golden 0.2304 against 0.2314, default 0.0573 against 0.0573), so it is not vertex work. At the default pose Sponza covers part of the screen with little overdraw, so the second geometry pass costs more than the hidden fragments it saves. After the prepass, shading is the largest part, and texture filtering is much of it: 16x anisotropic filtering on all five textures costs 0.043 ms of the 0.227 ms (anisotropy 1 gives 0.184 ms; without the prepass it costs 0.142 ms of 0.390 ms). The other choices of the plan held: `Equal` instead of `LessEqual` measured the same (golden 0.2202, default 0.0563), and so did dropping `@invariant` (0.2324, 0.0573). Putting the masked items into the prepass with an alpha-tested depth-only shader did not pay: golden 0.2232 on Vulkan and 0.2304 on DX12 against 0.2314 and 0.2243 (inside the spread), default 0.0594 against 0.0573 on both backends (worse). So the plan's design stays. Fixing the default pose would need less geometry in the prepass, for example frustum or occlusion culling, which is later work; the default pose costs 0.005 ms more, 0.03% of a 60 FPS frame, while the golden pose saves 0.16 ms. The shading that 2.5 to 2.7 add per pixel makes each hidden fragment the prepass skips cost more, so the default pose should move toward a win (inferred, not measured). Left for the operator: accept the default-pose miss, or ask for culling first.

## 2.5 `environment`: load the HDR sky and cut out its sun

Why: the sky supplies all light in 2.6 and the sun's direction and strength now. The sky image holds the sun, which is too bright for 16-bit floats and would make SH9 ring.

- [x] Depends on: 2.4. Branch `engine/p2.5-environment` from `engine/phase2` (`a9e46ed`).
- [x] Files: new `src/environment.rs`, new `src/environment.wgsl`, `src/renderer.rs`, `src/main.rs`, `src/capture.rs`, `Cargo.toml` (add the `hdr` feature of `image`), `scripts/fetch-assets.ps1`, `tests/golden/`. Also `src/brdf.rs` (the `direction` and `azimuth_elevation` helpers the sky shares with `Sun::new`, and doc comments), `CLAUDE.md`, `README.md`, `docs/CHANGELOG.md` and `.claude/skills/verify-renderer/` (the sky fills the background, so the window screenshot checks now launch with `--env uniform:2000`).
- [x] Change: add `--env <file.hdr>` and `--env uniform:<value>`. The default sky is Kloofendal (decision 3). `fetch-assets.ps1` downloads it and checks its SHA-256. `environment.rs` decodes the image, finds pixels with luminance over 1000, and turns them into the `Sun`: direction from their luminance-weighted mean, illuminance from their sum. It clamps those pixels to the sky around them. Real units (decision 2): Poly Haven images are not in absolute units, so the whole image is scaled by one factor that makes the extracted sun's illuminance equal `--sun-lux` (default 100,000 lux, a clear-day sun). The sky keeps the brightness ratio to the sun that the photo has, and is then in nits. Startup prints the factor. The sky is stored scaled down by a fixed factor (for example 1/1024) so its brightest texel stays well inside `Rgba16Float`; shaders multiply by that factor and by `exposure`. Measure the brightest texel after scaling and pick the factor from it. A compute pass converts it to a 1024x1024 cube with all mips. A sky pass draws the cube behind the scene, in the main pass after opaque items, as one full-screen triangle at depth 1.0 with depth compare `LessEqual`. The sky pass also draws the sun as a disc 0.53 degrees across (the real sun's size) in the `Sun` direction, so the sun cut out of the image can still be seen. Its brightness is the sun's illuminance spread over the disc: about 1.5e9 nits for 100,000 lux over 6.7e-5 sr, which pre-exposure at EV100 15 brings to about 38,000, inside `Rgba16Float`'s 65,504. Clamp it anyway, for lower EV100 values. Bloom in phase 4 adds its glow. `--sun` overrides the extracted sun, and the disc moves with it. Built as described, with these choices and differences: (1) **Sky rotation:** by default the photo is turned about the vertical axis so its sun stands at `Sun::DEFAULT_AZIMUTH`, 280 degrees, the 2.3 sun the operator approved, which is inside the 255 to 285 range where 2.3's ray cast found sunlight reaching the atrium floor. As shot, with the photo's centre column at azimuth 0 (toward -z, the camera's yaw convention), its sun stands at azimuth 34.3, outside both working ranges, so the turn is 245.7 degrees. New flag `--env-rotate <degrees>` sets the turn by hand (`--env-rotate 0` gives the photo as shot). (2) New flag `--sun-lux <lux>` (default 100,000). (3) The storage factor is 1/2048: after calibration the brightest texel left in the sky is 2.81e7 nits, stored as 13,735, a margin of 4.8 below 65,504 (1/1024 would leave 2.4). (4) The photo goes to the GPU as an `f32` storage buffer (100.7 MB), and one compute pass with two entry points (`equirect_to_cube`, bilinear, then `downsample`, a 2x2 mean per mip) writes the 1024x1024 cube with all 11 mips through `Rgba16Float` storage views. `SkyPass::new` checks the photo against the device's storage buffer limit. (5) The sky is drawn last in the main pass, after the masked items too, not right after the opaque items: masked items write depth, so drawing the sky after them skips every pixel they cover. (6) The sun's colour comes from the photo (the cut-out light's colour, scaled to luminance 1: 0.994, 1.010, 0.923); `--sun` gives white. (7) `Environment` carries the sun, and `Renderer::new` takes `&Environment`; `set_sun` is gone. (8) If the default sky file is missing, startup prints a warning and falls back to a flat 5000-nit sky (`brdf::AMBIENT_NITS`) with the 2.3 default sun, so a fresh checkout still runs before `fetch-assets.ps1`; a missing file named with `--env` is an error (exit 1). (9) The disc is drawn where the angle to the sun is within 0.265 degrees, at `illuminance / (2 pi (1 - cos 0.265 deg))` nits times exposure, clamped at 60,000. 2.3's constant ambient stays until 2.6.
- [x] Result you see: the sky behind Sponza, and the sun as a white disc when you look toward it. Startup prints `Sun: elevation 47.9 deg, azimuth A deg, illuminance E` and the precompute time. Startup prints (release, Vulkan): `Sky: .../kloofendal_48d_partly_cloudy_puresky_4k.hdr, 4096x2048, decoded in 57 ms, rotated 245.7 deg, 2.4250e4 nits per photo unit, brightest texel 2.8129e7 nits (stored as 13735)`, `Sun: elevation 47.9 deg, azimuth 280.0 deg, illuminance 100000 lux, colour 0.994 1.010 0.923, cut out of 101 pixels` and `Sky cube: 1024x1024, 11 mips, built in 58 to 72 ms (upload and GPU)`. From outside, Sponza stands in front of the cloudy sky; from the atrium floor looking up (`--camera 0.7,-0.55,0.1,280,38`) the sky fills the roof opening with the sun in it. At the golden pose no sky shows, so that picture changes only through the sun's new colour and its 0.1 degree lower elevation. The `puresky` photo has no ground: below the horizon it holds a blurred mirror of the sky, which shows behind the teapot and around Sponza from outside.
- [x] Unit: a synthetic 64x32 sky with one hot pixel gives a sun direction within 1 degree and an illuminance within 1% of the known values, and after calibration with `--sun-lux 100000` the extracted sun has 100,000 lux within 0.1%. A view direction 0.2 degrees from the sun is inside the disc, and 0.4 degrees away is outside. The cube face direction function maps each face centre to its axis. Eight tests in `environment.rs` cover these, plus a sky with no bright pixel (no sun), the turn by `--env-rotate`, the azimuth and elevation helpers against the camera convention, the disc's brightness (1.488e9 nits, pre-exposed between 37,000 and 60,000) and the cube texel directions against the Vulkan spec's cube lookup table. Two new `main.rs` tests cover the new flags and their errors. 120 renderer tests and 5 `imgcheck` tests pass; `cargo clippy --all-targets` and `cargo fmt --check` are clean.
- [x] Live: with Poly Haven's `kloofendal_48d_partly_cloudy_puresky`, the printed elevation is 48 plus or minus 2 degrees. A capture with the camera aimed at the printed sun direction shows a white disc at the centre of the image, about 0.53 / 45 of the image height across. A capture at the default pose shows the sky. Recapture the goldens on Vulkan. DX12 matches with mean FLIP at most 0.02. Measured: elevation 47.9 degrees. The capture `--size 1280x720 --camera 0,10,0,280,47.9 --tonemap none --exposure -11` (exposure lowered so only the disc stays white) has 50 pixels with all channels at 250 or more, centred at 639.5, 359.6 (the image centre), 7.98 pixels across by equal area. The exact projection of a 0.53-degree disc at a 45-degree field of view is 8.04 pixels; the plan's 0.53 / 45 x 720 = 8.48 is the small-angle estimate. The default pose shows the sky behind the teapot and around Sponza. Both goldens were recaptured from the committed source (`ff88453`, debug exe, Vulkan); a second fresh capture of each was byte-identical. DX12 against the new goldens: Sponza mean FLIP 0.0099, p99 0.088, `changedFraction` 0.0011 (354,169 pixels differ, from texture filtering as before); teapot 10 pixels, mean FLIP 0.000002. Also checked: `--env uniform:5000` prints `Sky: uniform, 5000 nits, no sun`; `--env-rotate 0` puts the sun at azimuth 34.3; `--env sky.exr`, `--env uniform:-1`, `--env-rotate east` and `--sun-lux 0` exit 2 and a missing `--env` file exits 1; without the default sky file the capture warns and still succeeds; `fetch-assets.ps1` replaced a corrupted sky copy and a second run downloaded nothing. Only offscreen captures were run; the window was not driven.
- [x] Perf: the sky pass costs at most 0.05 ms. Load time grows by at most 300 ms (decode measured at 51 to 62 ms, the GPU work at 0.2 ms). Measured with release builds against the parent (`engine/phase2`, `a9e46ed`, in a separate worktree), alternating runs. The sky is drawn inside the main pass, so its cost is the main pass difference. With the whole screen sky (teapot, `--camera 0,10,0,280,47.9`, 2560x1440, 600 frames, 3 runs each, very steady): Vulkan 0.0092 to 0.0502 ms, DX12 0.0072 to 0.0502 ms, so the sky costs 0.041 and 0.043 ms: pass. Sponza at 2560x1440, 5 runs each, main pass median of medians (parent with spread, then PR): golden pose Vulkan 0.2191 (0.0062) to 0.2181, DX12 0.2232 (0.0011) to 0.2263, both inside the phase 1 rule; default pose Vulkan 0.0522 to 0.0840, DX12 0.0543 to 0.0932, the sky's own cost where it covers most of the screen (a new pass with its own budget above, so the phase 1 rule does not apply). GPU frame at the golden pose: Vulkan 0.2601 to 0.2591, DX12 0.2570 to 0.2591. Load time, start of the process to the saved capture, Sponza at the golden pose, 1280x720, 5 pairs: Vulkan 650 to 755 ms (+105), DX12 812 to 909 ms (+97): pass. Of that, decoding takes 57 to 70 ms and building the cube 58 to 72 ms; most of the cube time is uploading the 100.7 MB photo (22 to 52 ms) and creating the two compute pipelines (about 3 ms on Vulkan, 34 ms on DX12 with DXC). The compute pass itself took 0.24 ms on Vulkan and 0.56 ms on DX12 (timestamps in a throwaway build). `verify.ps1 imports` still passes (no new DLLs; the release exe grew by 194,560 bytes to 33,051,648).
- [x] Review: you look at Sponza under the Kloofendal sky (decision 3) before merge. Approved by the operator on 2026-12-20 after flying through the release build in a window.

## 2.6 `ibl`: light from the sky

Why: reflections and soft sky light are what make metal and stone read as real (gap ranks 1, 2 and 6).

- [ ] Depends on: 2.5.
- [ ] Files: `src/environment.rs`, `src/environment.wgsl`, `src/renderer.rs`, `src/shader.wgsl`, `src/brdf.rs`, `tools/imgcheck/src/main.rs`, new `examples/make_spheres.rs`, new `tests/data/spheres.gltf` and `.bin`, `tests/golden/`, `.claude/skills/verify-renderer/`.
- [ ] Change: compute passes build the prefiltered cube (256x256, 6 levels, roughness = level / 5, 256 GGX samples with filtered importance sampling) and a 128x128 `Rgba16Float` lookup table with Filament's multiscatter `DFG1` and `DFG2`. The CPU projects the sun-free sky onto 9 SH coefficients. The shader replaces the constant ambient with split-sum specular, SH9 diffuse weighted by `1 - specular albedo`, and Filament's energy compensation. Startup prints each pipeline's compile time. `examples/make_spheres.rs` writes the 6x2 sphere grid used by the furnace test. `imgcheck furnace <png>` prints each sphere's mean. `verify.ps1` gets a `furnace` command.
- [ ] Result you see: the metal spheres mirror the sky, and Sponza's lamps and chains reflect it.
- [ ] Unit: `cargo test` passes. The CPU SH projection of a constant sky of 1 gives `L00 = 2√π` (about 3.545) and every other coefficient 0.
- [ ] Live, furnace: capture `spheres.gltf` with `--env uniform:0.5 --tonemap none --ev100 -0.263` (EV100 -0.263 makes `exposure` 1, so the uniform sky is 0.5 in the HDR target). Every dielectric sphere mean is within 1% of the background. Every metal sphere is within 3%. Build once without the `1 - specular albedo` weighting and show the dielectric row fails.
- [ ] Live, look: MetalRoughSpheres and DamagedHelmet look like their Khronos screenshots by eye: metal rows mirror the sky, and reflections blur with roughness. Recapture the goldens on Vulkan. DX12 matches with mean FLIP at most 0.02.
- [ ] Perf: main pass at most 0.1 ms above 2.5 at the golden pose (the prototype measured 0.071 ms for the whole screen). Precompute at most 10 ms wall time at load on both backends. No pipeline takes more than 1 s to compile on DX12 with DXC.
- [ ] Review: you look at the goldens and the test models before merge.

## 2.7 `sun-shadow`: one shadow map for the sun

Why: after 2.5 the sun gives 65% of the light, and without a shadow it reaches the floor under every arcade. This PR moves a single shadow map forward from phase 3. Cascades, filtering and many lights stay in phase 3.

- [ ] Depends on: 2.6.
- [ ] Files: `src/renderer.rs`, `src/shader.wgsl`, new `src/shadow.rs`, `tests/golden/`.
- [ ] Change: before the main pass, draw all opaque and masked items into a 4096x4096 `Depth32Float` map from the sun, with an orthographic projection fitted to the scene's bounds and a slope-scaled depth bias. The main pass samples it with a comparison sampler and a 3x3 PCF kernel, and scales only the sun term.
- [ ] Result you see: sunlight through the roof opening falls in a patch on the floor, and the arcades are in shade.
- [ ] Unit: `shadow.rs` tests that the fitted projection puts all 8 corners of the scene's box inside the clip volume.
- [ ] Live: in a golden-pose capture, the mean luminance under the left arcade drops below half its 2.6 value, and the sunlit floor patch keeps at least 90% of its 2.6 value. Recapture the goldens. DX12 matches with mean FLIP at most 0.02.
- [ ] Perf: the shadow pass costs at most 0.3 ms at the golden pose. This 0.3 ms is a guess, so record the measured value. The whole frame stays under the phase budget of 1.5 ms.
- [ ] Review: you look at the goldens before merge.

## Operator decisions (2026-12-20)

1. **Look: Unreal Engine 5's default look.** Physically based shading with real light units, energy compensation and a filmic tone curve. UE5's default tone mapper is ACES-based; our default stays AgX (picked on 2026-12-19), and ACES is one T press away. The two are compared again in phase 4, together with bloom, auto exposure and colour grading, which are also part of UE5's default look.
2. **Light units: real units, as in UE5.** The sun is in lux, the sky in nits (cd/m²), and the camera has an absolute exposure in EV100. Lights are pre-exposed on the CPU, so the `Rgba16Float` target never overflows (Filament, "Physically based camera" and "Pre-exposed lights"). 2.3 adds the units and the camera; 2.5 calibrates the sky photo to them. Exposure is fixed until phase 4 adds auto exposure.
3. **Sky: Poly Haven's `kloofendal_48d_partly_cloudy_puresky`** at 4K: CC0, a clear sun at 48 degrees, measured above. The fetch script downloads it; it is not stored in git.
4. **Sun: fixed**, taken from the sky photo, with a `--sun` flag to override it.
5. **Shadow: yes**, one sun shadow map in phase 2 (PR 2.7).
6. **Energy compensation: yes**, as UE5 and Filament do. Rough metals come out brighter than the glTF Sample Viewer draws them.
7. **DX12 shader compiler: DXC** (wgpu's `static-dxc` feature) from PR 2.0 on, for fast compiles and a modern shader model, at +22.6 MB of exe size.
8. **Nothing to install.** The program ships as one `.exe` that runs on a clean Windows PC. Crates compiled into it are fine; DLLs next to it, runtime installers and other tools are not. PR 2.0 links the C runtime statically and checks the exe's DLL imports.

## What this plan does not prove yet

- The main pass budgets come from a stand-in shader that samples one texture several times. The real shader samples four different textures and may cost more.
- The shadow pass cost in 2.7 is a guess.
- The glTF Sample Viewer and Blender Cycles were not run, so there is no same-camera reference image of the test models. The only score against a ground truth is the prototype's sphere grid (FLIP 0.043).
- The 0.1 FLIP limit for the normal map tiles in 2.3 is not calibrated yet. 2.3 calibrates it with a deliberately broken build.
- Specular aliasing (sparkle on rough, normal-mapped surfaces in motion) is not measured. A still capture cannot show it, and phase 4's TAA is the planned fix.
- Light still leaks under the arcades from the sky after 2.6. Ambient occlusion is phase 4.
- Texture memory grows from 134.2 MB to an estimated 380 MB with 44 more uncompressed 1024x1024 textures. That fits in 24 GB. Block compression is not planned.
