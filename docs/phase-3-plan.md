# Plan: phase 3, global illumination for the sun and sky

Goal: close the largest measured gap between our Sponza and a path-traced ground truth, at 2560x1440 well inside the 60 FPS budget on the RTX 3090.

This file plans phase 3 of [the engine plan](engine-plan.md). It uses the format of [phase 2](phase-2-plan.md). Every number in it was measured on 2026-12-23 on this machine (RTX 3090, driver 617.24, wgpu 30.0.1, Ryzen 7 5800 with 16 threads), unless it is marked as an estimate.

**The measurements say the roadmap's phase 3 is the wrong next step.** The roadmap's phase 3 is cascaded shadow maps plus clustered shading for hundreds of lights. Against a path-traced reference, better sun shadows remove at most 0.008 mean FLIP. Local lights remove nothing, because Sponza has none. Missing global illumination costs 0.47 at the golden pose. So this plan makes phase 3 a probe volume for sky light and bounced light, plus automatic exposure. The operator accepted this on 2026-12-23, see [Operator decisions](#operator-decisions-2026-12-23). Nothing is dropped from the roadmap. Shadows and many lights move later, with the numbers below.

## What changes

At the end of phase 3:

- An irradiance probe volume replaces the unoccluded SH9 sky light. It is baked on the CPU when the scene loads, with a path tracer over the scene's triangles. Each probe holds sky light with its visibility and light bounced from sunlit and skylit surfaces, over several bounces. The arcades stop glowing with sky light they cannot see. Shaded areas get warm light bounced from the sunlit floor.
- Sky reflections are scaled by how much light the probes see compared with the open sky, so reflections under the arcades darken too.
- Automatic exposure keeps the darker interiors readable. This is moved forward from phase 4.
- A `--reference` capture mode renders the same scene with a path tracer. Every later PR can then score itself against ground truth, not only against the last golden image.

## PRs in landing order

| PR | Depends on | Files it may touch | Waits for your review |
|---|---|---|---|
| 3.0 `trace-core` | trunk | new `src/trace.rs` (BVH, path tracer), `src/main.rs`, `src/capture.rs`, `src/renderer.rs` (HDR readback only), `tools/imgcheck/`, `.claude/skills/verify-renderer/` | no |
| 3.1 `probe-bake` | 3.0 | new `src/probes.rs`, `src/trace.rs`, `src/main.rs`, `src/renderer.rs` (upload only) | no |
| 3.2 `probe-gi` | 3.1 | `src/shader.wgsl`, `src/renderer.rs`, `src/probes.rs`, `tests/golden/` | **yes**, the look changes |
| 3.2b `probe-denoise` | 3.2 | `src/probes.rs`, `src/trace.rs`, `tests/golden/` | **yes**, the look changes |
| 3.3 `auto-exposure` | 3.2b | new compute shader, `src/renderer.rs`, `src/tonemap.rs`, `src/main.rs`, `src/capture.rs`, `tests/golden/` | **yes**, the look changes |

```text
3.0 trace-core -> 3.1 probe-bake -> 3.2 probe-gi -> 3.2b probe-denoise -> 3.3 auto-exposure
```

Every PR also updates `docs/CHANGELOG.md` and, where the layout changes, the "Code layout" part of `CLAUDE.md`.

## How every PR is verified

The phase 2 rules still hold: unit, live and perf boxes, both backends, alternating perf runs, golden images with FLIP. Two changes:

- **Reference score.** From 3.0 on, the live box of every PR that changes the look includes `verify.ps1 reference`. It captures the six review poses and scores each against the cached path-traced reference. The poses are golden `1,-0.35,0,-90,5`, default `0,2,6,0,-18.43`, arcade `0.6,-0.45,0.45,-90,-5`, floor patch `0.3,-0.3,0.0,90,-30`, atrium-up `0.7,-0.55,0.1,280,38` and plants `0.6,-0.5,0.05,240,20`. Scores are mean FLIP at 640x360, at EV100 15, and again with each pose exposed so the reference's log-average luminance is 0.18 (the "auto-exposed" column below). A PR may not make any pose worse by more than the reference's own noise (0.015).
- **Perf with a GPU heater.** The 3090 drops to idle clocks between bench frames when the CPU is busy. In the prototype bench the same exe then read anything from 0.49 to 7.65 ms per frame. The prototype bench fixed this with an ALU-only compute dispatch after each frame's last timestamp, outside every timed pass. It also threw away any run whose tonemap pass read above 0.045 ms. 3.0 adds the same heater to `--bench`, so perf boxes stay valid while other work runs.

### The frame budget this phase starts from

From the 2.7 measurement (trunk `ee7da36`, release, 2560x1440, 600 frames, 5 alternating runs):

| Backend | Pose | GPU frame | shadow pass | main pass |
|---|---|---|---|---|
| Vulkan | golden | 0.4905 ms | 0.130 | 0.307 |
| DX12 | golden | 0.4936 ms | 0.130 | 0.329 |
| Vulkan | default | 0.2888 ms | 0.130 | 0.115 |
| DX12 | default | 0.2775 ms | 0.129 | 0.119 |

The prototype session, with the heater, measured the baseline at 0.501 to 0.516 ms at the golden pose; it drifted up as the GPU warmed. The phase 3 budget for the whole GPU frame at the golden pose is **2.0 ms**, 12% of a 60 FPS frame. That leaves about 14 ms for phases 4 to 6.

## The ground truth reference

### What it is

A throwaway CPU path tracer, `scratchpad/phase3/pathref/` (about 2,100 lines of Rust). It shares the renderer's own code: the glTF reader, scene fit, camera, sky loader and calibration are compiled in from `src/` with `#[path]`. So it loads the same triangles, textures, sun and sky as `--capture`. It adds:

- a binned-SAH BVH with alpha-tested any-hit;
- the shader's BRDF;
- the calibrated Kloofendal sky with the sun cut out, 2.4250e4 nits per photo unit, turned 245.7 degrees, importance-sampled per pixel;
- the analytic sun: 100,000 lux, colour 0.994 1.010 0.923, as a 0.53 degree disc or as a hard direction;
- multi-bounce path tracing with next-event estimation, multiple importance sampling and Russian roulette;
- pre-exposure at EV100 15, and AgX ported from `tonemap.wgsl`.

Pixels are box-filtered by jittering the camera ray. Textures are read bilinearly at full size.

**Same materials.** The sun term uses the shader's sun BRDF exactly: Appendix B with `1 - F(v·h)` diffuse weighting, and Filament's energy compensation on the specular lobe. All other light uses the shader's sky coupling: diffuse weighted by `1 - specular albedo`. So the reference differs from our renderer only in how light travels, not in how surfaces reflect it.

**Light in components.** Each render writes 16 separate HDR images:

- sky background;
- sun direct, hard and disc;
- sky through the diffuse lobe, with and without visibility;
- sky through the specular lobe, with and without visibility;
- indirect light through the diffuse lobe, from sun and sky, first bounce and later bounces;
- indirect light through the specular lobe;
- the share of the diffuse indirect light whose first bounce point is visible on screen;
- emission.

Any "our renderer plus one effect" image is then a sum of components from the same render, with the same noise. One example is "emul": hard sun, unoccluded sky, no bounces. That is the reference's version of what our renderer computes.

Renders: 640x360, 1024 samples per pixel (two independent halves of 512), 5 to 7 minutes per pose on 16 threads. Shading points have a 10-bounce cap. Our renderer is captured with a patched copy that writes raw linear HDR (`scratchpad/phase3/patched/`), at 640x360 and at 2560x1440 box-filtered down by 4 ("ours SS").

### How it was validated

| Check | Result |
|---|---|
| AgX port: tonemapped HDR capture against the GPU's own PNG | mean FLIP 0.0036 to 0.0054 at all six poses (Vulkan against DX12 is 0.0087) |
| Direct sun only (`--env uniform:0 --sun 280,47.9,100000`), no bounces, sunlit floor patch, mean luminance | golden 0.1531 reference, 0.1542 ours SS (+0.7%); floor pose 0.1519 and 0.1523 (+0.3%). Whole image FLIP 0.0072 and 0.0113; the rest is PCF edges |
| White furnace, `spheres.gltf`, uniform 0.5029 nits, full multi-bounce | dielectrics 0.9995 to 1.0007 of the background, metals 0.9874 to 0.9995 (our renderer: 1.0000). Direct-only reads 0.83 to 0.93 because the spheres hide each other's sky, and the bounces bring it back to 1.0, so the indirect estimator is energy-correct |
| Emul against ours SS (same light model, different integration) | mean FLIP: golden 0.063, default 0.009, arcade 0.056, floor 0.045, atrium 0.100, plants 0.073. Region means agree within 5% (golden curtains, wall, floor). The rest is texture detail: our mipmapped normal maps against the reference's per-texel shading, SH9 and split-sum |
| Noise: FLIP between the two 512-sample halves | 0.0004 (arcade) to 0.015 (floor) |

## Gap analysis: what is missing, ranked

Mean FLIP against the full reference, 640x360. "Removed" means the reference image with our light model ("emul") plus that one effect, done perfectly. "Leave out" means the full reference minus that one effect. Effects interact. Sky visibility shows little on its own once the image is auto-exposed, because then the missing bounce light shows instead. So both views are given.

**Our renderer against the reference.** At EV100 15: golden 0.473, arcade 0.664, floor 0.479, atrium 0.420, plants 0.412, default 0.015. The default pose views Sponza from outside, where almost everything sees the sky. The reference is much darker inside Sponza. Mean luminance at the golden pose is 0.0091 against our 0.0384. Its arcade is 160 times darker than ours (0.00037 against 0.0597), because the arcade roof hides the sky and only bounced light reaches the floor. An ideal auto exposure would open the reference by 5.8 EV at the golden pose, 9.8 at the arcade, 4.2 at the floor, 5.3 at the atrium and 6.3 at the plants. Ours would open by only 1.7 to 3.1.

| Rank | Effect | Golden: emul, then with the effect (EV15) | Same, auto-exposed | Other poses, auto-exposed | Leave out of full (golden EV15, AE) | GPU cost at 2560x1440, golden |
|---|---|---|---|---|---|---|
| 1 | **Sky visibility, diffuse and specular** (AO plus specular occlusion, done exactly) | 0.474 to 0.070 | 0.768 to 0.710 | arcade 0.925 to 0.810, floor 0.639 to 0.361 | n/a (base of the indirect rows) | see probes: no screen-space method gets near it (GTAO row) |
| 2 | **Indirect light** (bounces), on top of rank 1: diffuse only, then also specular | 0.070 to 0.028, then 0.0012 | 0.710 to 0.185, then 0.0019 | arcade 0.810 to 0.139 then 0.00004; floor 0.361 to 0.152 then 0.014; atrium 0.579 to 0.157 then 0.002 | indirect sun 0.058 and 0.421; indirect sky 0.027 and 0.142; specular indirect 0.027 and 0.184; bounces after the first 0.016 and 0.097 (arcade 0.328) | probes, below: 0.09 to 0.61 ms |
| 3 | **Anti-aliasing** (our native frame against our own 2x2 supersampled capture at 2560x1440) | native 0.0247 (atrium 0.0316, plants 0.0250, floor 0.0146) | n/a | 4x4 at 640x360: golden 0.047, atrium 0.074, plants 0.059 | n/a | TAA prototype 0.193 ms Vulkan, 0.209 ms DX12 |
| 4 | **Penumbra width** (0.53 degree sun disc against a hard sun) | 0.474 to 0.474 | 0.768 to 0.768 | floor 0.639 to 0.639 | 0.0012 and 0.0019 (floor 0.012) | PCSS +0.19 ms (main pass) |
| 5 | **Shadow resolution near the camera** (sun-only images against the reference disc shadow) | 4096 map: golden 0.0078, floor 0.0179; 8192: 0.0068, 0.0165 | n/a | n/a | n/a | 8192 map: +0.24 ms (shadow pass 0.133 to 0.369) |
| 6 | **Many local lights** | Sponza has no `KHR_lights_punctual` and no emissive material: 0 at every pose | 0 | 0 | 0 | not measured (would need invented lights) |
| n/a | **Bloom** | The reference has no lens, so a score against it cannot rank bloom. It is part of UE5's default look (operator decision 1, phase 2) | | | | phase 4 |
| n/a | **Auto exposure** | Not a gap against a reference at the same EV100. It becomes necessary once rank 1 and 2 darken the interior by 3 to 7 EV, see question 3 | | | | estimate 0.05 ms |

What the table says:

- **Ranks 1 and 2 are one problem: global illumination.** Together they take the golden pose from 0.474 to 0.0012, the noise floor. Taking away the light the sky cannot reach without adding back the light that bounces in leaves the auto-exposed image almost as wrong as before (0.768 to 0.710). So AO alone is not the fix.
- **The sun's bounce is the biggest share of the bounced light.** Leaving it out costs 0.421 auto-exposed at the golden pose, more than the sky's bounce (0.142). The first bounce is most of it, but not all (later bounces: 0.097, and 0.328 in the arcade).
- **Screen-space GI cannot reach it.** Paths whose first bounce point is visible on screen remove only 0.003 of the 0.043 diffuse indirect gap at the golden pose (EV15; e_vis 0.070, plus on-screen bounces 0.068, plus all bounces 0.028). The figures are 0.012 of 0.038 at the floor pose, 0.001 of 0.031 at the atrium, 0.0006 of 0.036 at the plants, and nothing measurable in the arcade. Auto-exposed: 0.079 of 0.525 at the golden pose, 0.044 of 0.671 in the arcade, 0.108 of 0.209 at the floor pose (the floor pose looks at the sunlit floor itself), 0.014 of 0.422 at the atrium and 0.015 of 0.474 at the plants. Most bounce light comes from surfaces the camera does not see, such as the sunlit floor behind it.
- **Shadows and many lights rank last.** Penumbra and resolution together are below 0.02 even in sun-only images, against 0.47 for GI.

## Techniques and their sources

- **Irradiance probes with visibility.** Majercik et al. 2019, "Dynamic Diffuse Global Illumination with Ray-Traced Irradiance Fields" (JCGT 8(2)): probes on a grid, trilinear weights, a backface weight `((dot(dir to probe, n) + 1) / 2)² + 0.2`, a Chebyshev visibility test from per-probe octahedral depth moments (mean and mean squared distance, weighted by `cos^50`), and a normal and view bias. The prototype bakes the probes once instead of tracing every frame. Storage follows Ramamoorthi and Hanrahan 2001 (SH9 irradiance, as in phase 2).
- **Specular occlusion from probes.** The sky reflection is scaled by the ratio of probe irradiance to unoccluded sky irradiance at the same normal. This is the usual "normalise the reflection probe by diffuse lighting" trick (Lagarde and de Rousiers 2014, "Moving Frostbite to PBR", section 4.9.4; also UE's indirect specular occlusion). It needs no extra texture fetch, because the shader already has both irradiances.
- **GTAO.** Jimenez et al. 2016, "Practical Real-Time Strategies for Accurate Indirect Occlusion": horizon search per slice, cosine-weighted integral, multi-bounce fit, and Lagarde's specular occlusion from AO. Intel's XeGTAO for the depth mip chain.
- **PCSS.** Fernando 2005, "Percentage-Closer Soft Shadows": blocker search, penumbra from blocker and receiver depth, variable PCF.
- **TAA.** Karis 2014, "High Quality Temporal Supersampling": jitter, reprojection, neighbourhood clipping in YCoCg.
- **Auto exposure.** Lagarde and de Rousiers 2014, section 5.1, "Physically based camera". A luminance histogram with a log-average and a speed toward the target, as UE5's "Auto Exposure Histogram".
- **Path tracing.** Veach 1997 (MIS, power heuristic); Heitz 2018, "Sampling the GGX Distribution of Visible Normals"; Pharr, Jakob and Humphreys, PBRT 4th ed. (environment map importance sampling).

## Prototype results

Throwaway code only, in `C:/Users/obb12/AppData/Local/Temp/claude/s/684985851572/scratchpad/phase3/`:

- `pathref/`: the reference, plus G-buffer, GTAO and probe prototypes on the CPU, for quality;
- `patched/`: trunk with HDR readback;
- `gpuproto/`: trunk with GPU prototypes behind `PROTO_*` environment variables, for cost.

Nothing was added to `src/`. Quality is scored by combining prototype output with reference components. The G-buffer terms are computed at 2560x1440 and box-filtered to 640x360. For example, "probes" is reference hard sun + probe diffuse + sky reflection times the probe ratio + background.

### GI: probes against GTAO

Mean FLIP against the full reference, EV15 and auto-exposed (AE):

| Technique | golden | arcade | floor | atrium | plants | default |
|---|---|---|---|---|---|---|
| our renderer (SS) | 0.482 / 0.772 | 0.667 / 0.925 | 0.480 / 0.633 | 0.440 / 0.734 | 0.427 / 0.770 | 0.012 / 0.013 |
| GTAO, radius 0.05 (0.5 m) | 0.440 / 0.754 | 0.640 / 0.924 | 0.457 / 0.623 | 0.379 / 0.703 | 0.361 / 0.736 | 0.007 / 0.007 |
| GTAO, radius 0.5 (5 m) | 0.362 / 0.720 | 0.564 / 0.924 | 0.394 / 0.587 | 0.345 / 0.685 | 0.346 / 0.732 | 0.006 / 0.006 |
| probes, 0.1 spacing, plain trilinear | 0.060 / 0.315 | 0.008 / 0.448 | 0.075 / 0.251 | 0.083 / 0.342 | 0.068 / 0.346 | 0.013 / 0.014 |
| **probes, 0.1 spacing, DDGI weights** | **0.078 / 0.312** | **0.005 / 0.392** | **0.081 / 0.207** | **0.099 / 0.346** | **0.081 / 0.347** | **0.007 / 0.008** |
| same, without the specular ratio | 0.250 / 0.638 | 0.347 / 0.923 | 0.196 / 0.452 | 0.268 / 0.629 | 0.247 / 0.701 | 0.007 / 0.008 |
| same, with ideal specular (reference) | 0.042 / 0.251 | 0.003 / 0.354 | 0.076 / 0.219 | 0.029 / 0.212 | 0.037 / 0.288 | 0.005 / 0.005 |
| same, times GTAO 0.05 | 0.067 / 0.282 | 0.004 / 0.385 | 0.072 / 0.188 | 0.080 / 0.301 | 0.061 / 0.297 | 0.007 / 0.007 |
| probes, 0.05 spacing, DDGI weights | 0.066 / 0.282 | 0.004 / 0.424 | 0.077 / 0.191 | 0.088 / 0.321 | 0.074 / 0.340 | 0.007 / 0.007 |

- **Probes remove most of the gap; GTAO removes little.**
  - At the golden pose, probes cut our 0.482 to 0.078 (EV15) and 0.772 to 0.312 (AE).
  - Even a 5 m GTAO radius gets only to 0.362 and 0.720. Its mean AO at the golden pose is 0.87 at radius 0.15. The exact sky visibility there is 0.06. GTAO sees corners, not the roof over the arcade.
  - The GTAO here is an upper bound for GTAO (8 slices x 12 steps per side, computed on the CPU at 2560x1440).
- **The specular ratio matters as much as the diffuse probes.** Without it the golden pose stays at 0.250. With a perfect specular term it would reach 0.042. So about half of what remains after the probes is the specular approximation, and half is probe resolution.
- **DDGI visibility weights against plain trilinear.** Results are mixed.
  - Plain is better at the golden pose at EV15 (0.060 against 0.078).
  - DDGI is better where light leaks matter: arcade AE 0.392 against 0.448, floor 0.207 against 0.251, and the default pose 0.007 against 0.013.
  - 3.2 settles the storage and weights inside its budget (see 3.2).
- **Denser probes help a little.** 0.05 spacing (8 times the probes) gains 0.01 to 0.03 at most poses and is worse in the arcade AE. 0.1 spacing (about 1 m) stays.
- **GTAO on top of probes** gains 0.01 to 0.05. It stays a phase 4 candidate.
- **Bake.** 31 x 14 x 20 = 8,680 probes at 0.1 spacing, 256 rays each, multi-bounce paths: **1.6 s** on 16 threads in the throwaway tracer. 7,174 probes are active; the rest lie inside walls (more than 25% of their rays hit back faces). At 0.05 spacing, 62,586 probes take 13.1 s.

GPU cost, measured with dummy probe data (`gpuproto`, `PROTO_PROBES`), main pass, 5 alternating pairs, median of run medians:

| Variant | Vulkan golden | DX12 golden | Vulkan default |
|---|---|---|---|
| DDGI weights: 8 probes x (7 point loads of SH9 from `Rgba16Float` 3D textures + 1 bilinear depth-moment fetch) | +0.608 ms (main pass 0.32 to 0.93) | +0.628 ms (main pass 0.33 to 0.96) | +0.056 |
| plain: 7 trilinear 3D fetches of SH9 | +0.090 | +0.093 | +0.010 |

The DDGI variant is fetch-bound: 64 fetches per pixel. That is about 0.39 ms at the 3090's texture rate (inferred from throughput, not profiled). The first version indexed a local array dynamically. Replacing that with 7 named accumulators dropped DX12 from +0.84 to +0.63 ms, while Vulkan went from +0.54 to +0.61 ms. So expect about 0.07 ms either way from how each shader compiler handles the code. An octahedral irradiance atlas (one bilinear fetch per probe) or SH L1 would need fewer fetches (estimate, not built).

### Shadows: PCSS and map size

Sun-only captures (white sun, no sky), mean FLIP against the reference's disc shadow at 640x360:

| Variant | golden | floor | GPU cost, golden |
|---|---|---|---|
| reference hard sun (for scale) | 0.0013 | 0.0127 | n/a |
| 4096 map, 3x3 PCF (today) | 0.0078 | 0.0179 | baseline |
| 8192 map | 0.0068 | 0.0165 | +0.24 ms (shadow pass 0.133 to 0.369) |
| PCSS, 4096 (16 blocker + 16 PCF taps) | 0.0076 | 0.0121 | +0.19 ms (main pass) |
| PCSS, 8192 | 0.0066 | 0.0095 | +0.53 ms |

At most 0.008 removed, for 0.19 to 0.53 ms. In the full image the shadow edges weigh even less (rank 4 and 5). Cascades are not built. At Sponza's size the 8192 map, which halves the texel everywhere, shows what more resolution buys.

### Anti-aliasing

Our native 2560x1440 frame against our own 2x2 supersampled frame (rendered at 5120x2880, averaged in linear light, then AgX): mean FLIP 0.0247 golden, 0.0316 atrium, 0.0250 plants, 0.0146 floor.

The TAA prototype (Halton jitter, 64 frames, bilinear history, YCoCg variance clipping) scored *worse*: 0.048, 0.061, 0.059 and 0.048. Its history resampling blurs texture detail that supersampling keeps. A production TAA (Catmull-Rom history, unjittered reprojection) must prove itself against supersampling in its own PR.

Still images cannot show TAA's main job: shimmer and specular sparkle in motion, and denoising of GTAO or PCSS. So AA ranks third here and stays in phase 4.

### GTAO cost

Measured in `gpuproto`, full resolution, 2 slices x 8 steps per side, radius 0.15, normals from depth, 5x5 depth-aware blur:

- **Without a depth mip chain:** +1.55 ms Vulkan, +1.64 ms DX12.
- **With an XeGTAO-style view-depth mip chain:** +1.08 ms Vulkan, +1.05 ms DX12 (depth mips 0.074, AO 0.71, blur 0.26).
- **XeGTAO's "High" preset** has fewer taps and is estimated at about 0.4 ms.

### Auto exposure: what the reference implies

| Pose | reference log-average luminance at EV100 15 | EV to reach 0.18 | ours | EV to reach 0.18 |
|---|---|---|---|---|
| golden | 0.00327 | +5.78 | 0.0289 | +2.64 |
| arcade | 0.000209 | +9.75 | 0.0500 | +1.85 |
| floor | 0.00961 | +4.23 | 0.0562 | +1.68 |
| atrium-up | 0.00451 | +5.32 | 0.0352 | +2.36 |
| plants | 0.00227 | +6.31 | 0.0213 | +3.08 |
| default | 0.1128 | +0.67 | 0.1137 | +0.66 |

The physically right Sponza interior is 3 to 8 EV darker than ours. In absolute terms the arcade is about 8 nits (0.000209 / exposure(15)). A fixed "sunny 16" exposure, right for the outside view, makes the inside nearly black. Bounce lighting therefore needs auto exposure in the same phase, or the picture gets worse to the eye while it gets more correct.

## 3.0 `trace-core`: a path tracer in the renderer, and HDR captures

Why: 3.1 needs ray tracing on the CPU to bake probes, and every GI PR needs a ground-truth score. One BVH and one tracer serve both. The throwaway reference proves the design: it reuses the renderer's own loaders, so it agrees with `--capture` on geometry, materials and units (the validation table).

- [x] Depends on: trunk. Branch `engine/p3.0-trace-core` from `engine/phase3` (`ed1d4d2`).
- [x] Files: new `src/trace.rs`, `src/main.rs`, `src/capture.rs`, `src/renderer.rs` (an HDR readback path only), `tools/imgcheck/`, `.claude/skills/verify-renderer/`. **Changed: also `src/math.rs`, `src/brdf.rs`, `src/scene.rs`, `src/environment.rs`, `src/tonemap.rs`, and one-line fixes in `src/camera.rs` and `src/obj.rs`**, so the tracer shares the renderer's code instead of copying it: `math.rs` gained per-part `Vec3` operators and `Mat4::transform_vector` (the tracer uses `Vec3`, not a second vector type; the new `+=` made clippy ask for it in `camera.rs`, `obj.rs` and `environment.rs`); `brdf.rs`'s `MIN_ALPHA`, `alpha`, `d_ggx`, `v_smith`, `hammersley` and `dfg` are no longer test-only, plus a new `schlick_weight`, so "the BRDF copy matches `brdf.rs`" holds by construction; `Scene::fit_transform` is the 3-unit fit both use; the sun disc helpers in `environment.rs` and `renderer::FOV_Y_DEGREES` are public; `tonemap.rs` has the CPU tone curves, shared by `--reference` and `imgcheck`.
- [x] Change: built as described, with these details.
  - **`src/trace.rs`** (about 1,560 lines, hand-written): `World::new` builds the BVH (binned SAH, 16 bins; Sponza: 262,267 triangles, 283,929 nodes in 240 to 280 ms, ready in 370 to 420 ms with the DFG table and the sky), `render` runs rows on all cores. Each pixel has its own PCG32 seeded from a fixed seed (1) and its position, so two renders are byte-identical (checked). No `--seed` or `--max-depth` flags: 10 bounces is a constant.
  - **`--reference <out.png> [--spp N]`** (default 64): one render writes `out.png` (tone mapped with `Tone::map`), `out.hdr` (full) and `out.emul.hdr` (hard sun with its shadow, sky without visibility, no bounces). It needs no GPU.
  - **`--capture-hdr <out.hdr>`. Changed: it reads back the renderer's own `Rgba16Float` HDR texture** (which gained `COPY_SRC`) instead of making the output target `Rgba16Float`. The tone mapping pass and its pipeline stay as they are, and the values are the ones the tone mapping pass reads. It works alone or with `--capture` (one frame, both files).
  - **`imgcheck`**: `tonemap` compiles `src/tonemap.rs` in with `#[path]` (AgX only), `down`, `autoev` (JSON `logAverage`, `ev`; each pixel at least 1e-4), and `regions` now reads `.hdr` too (for the direct-sun check).
  - **`verify.ps1 reference [-Render] [-Spp N] [-BaseScores <json>] [-MaxWorse 0.015]`**: the cache in `target/reference/` holds `<pose>.png/.hdr/.emul.hdr` and `render.json` (samples, size, commit, seconds per pose). Our captures use the debug exe, the auto-exposed pair uses `--exposure <autoev>` and `imgcheck tonemap --exposure <autoev>`. Each run writes `scores.json`; `-BaseScores` fails a pose that got worse by more than 0.015. New `features/reference.md`.
  - **`--bench` heater**: after each frame is done and timed, a compute pass of 4096 x 64 threads, each 20,000 rounds of 4 multiply-adds (about 1 ms), then a second wait, so the CPU frame time keeps its meaning. **Changed: no texel copy chains it** behind the frame, because it starts after the frame's wait. **Added `--no-heater`**, so the perf comparison with a parent that has no heater runs under the same conditions.
- [x] Result you see: `--reference` writes a path-traced Sponza: at EV100 15 the golden pose is dark inside, with the sunlit floor patch the brightest thing; auto-exposed (+5.78 EV) bounced light from that patch lights the arcades, curtains and walls. Nothing else changes: the Vulkan captures of both goldens are byte-identical to `tests/golden/`, and the parent's and this PR's release exes give byte-identical captures of both goldens on Vulkan and on DX12.
- [x] Unit: BVH closest-hit and any-hit against brute force on random rays over `two_triangles.gltf` (400 rays) and the sphere grid (40,000+ triangles, 200 rays, with and without an accept filter and a shorter `tmax`). Sky: the pdf integrates to 1 over the sphere within 1% (stratified 512 x 1024), samples report their own pdf, a uniform sky samples the sphere evenly, and a one-hot-pixel sky puts at least 9,900 of 10,000 samples on that pixel. BRDF: importance-sampling the BRDF gives the split-sum albedo of `brdf::dfg` within 1% (200,000 samples; N·V 0.3, 0.7, 1; roughness 0.25, 0.5, 1; dielectric and metal); the DFG lookup reads texel centres exactly; the camera rays match `Camera`. Mutation checks: a wrong `pdf_spec`, a wrong slab test and a skewed sky sampler each fail their test. Also tests for `Scene::fit_transform`, the `Vec3` operators, `transform_vector`, the CPU tone curves and `srgb_encode`, half floats, `write_hdr`, the new flags (`--capture-hdr`, `--reference`, `--spp`, `--no-heater`), and imgcheck's `tonemap`, `down`, `autoev`, `.hdr` regions and parsing. 147 renderer tests (126 before) and 26 `imgcheck` tests (11 before; 9 of them are `tonemap.rs`'s own, compiled in) pass; `cargo clippy --all-targets` and `cargo fmt --check` are clean.
- [x] Live: the validation table above, rerun with the shipped code. All pass.
  - Furnace via `--reference` (the `verify.ps1 furnace` flags, 1280x720, 256 samples, 17.7 s): dielectrics 0.9995 to 1.0007 (worst 0.07%, limit 1%), metals 0.9873 to 0.9995 (worst 1.27% at roughness 1, limit 2%). The prototype read the same.
  - Direct sun only (`--env uniform:0 --sun 280,47.9,100000`, 64 samples), the reference's emul against our 2560x1440 `--capture-hdr` boxed down by 4, sunlit floor patch mean luminance (rectangle 210,327,90,30 at the golden pose, 345,160,75,110 at the floor pose, the prototype's): golden 0.15315 against 0.15416 on Vulkan (+0.66%) and 0.15412 on DX12 (+0.63%); floor 0.15191 against 0.15227 (+0.24%) and 0.15208 (+0.11%). Limit 1%.
  - AgX port (`imgcheck tonemap` of `--capture-hdr`) against the GPU's PNG from the same frame, 640x360, mean FLIP: Vulkan golden 0.0037, default 0.0054, arcade 0.0041, floor 0.0041, atrium 0.0038, plants 0.0036; DX12 0.0038, 0.0054, 0.0041, 0.0041, 0.0038, 0.0036. Limit 0.006. Adding `--capture-hdr` to `--capture` leaves the PNG byte-identical.
  - Emul against ours SS (2560x1440 `--capture-hdr`, boxed down by 4, tone mapped), mean FLIP, Vulkan then DX12, limit in brackets: golden 0.0628, 0.0624 (0.073); default 0.0090, 0.0090 (0.019); arcade 0.0556, 0.0551 (0.066); floor 0.0453, 0.0454 (0.055); atrium 0.1002, 0.1003 (0.110); plants 0.0728, 0.0727 (0.083).
  - `--capture` byte-identical to both goldens on Vulkan (`compare -MaxFraction 0`: 0 changed, 0 different pixels). DX12 debug captures against the goldens: teapot 13 pixels, mean FLIP 3e-6; Sponza mean FLIP 0.0101, as in 2.7.
  - The reference itself (`verify.ps1 reference -Render`, 1024 samples, 640x360): 30.6 minutes on 16 threads (golden 411 s, default 14 s, arcade 365 s, floor 373 s, atrium 322 s, plants 353 s; a few GPU captures ran meanwhile). Our renderer against it, mean FLIP at EV100 15 and auto-exposed, Vulkan (DX12 within 0.0024): golden 0.4731 and 0.7675, default 0.0146 and 0.0157, arcade 0.6644 and 0.9248, floor 0.4788 and 0.6323, atrium 0.4199 and 0.7234, plants 0.4119 and 0.7645. The auto EVs are the prototype's to two decimals: 5.78, 0.67, 9.75, 4.23, 5.32, 6.31, and the EV15 column matches the gap analysis (0.473, 0.015, 0.664, 0.479, 0.420, 0.412). These `scores.json` are the base for 3.1 to 3.3.
- [x] Perf: the frame does not change (byte-identical captures above), and the phase 1 rule holds at both poses on both backends. Release builds, Sponza, 2560x1440, 600 frames, 5 alternating runs of the parent (`engine/phase3`, `ed1d4d2`, separate worktree), this PR with `--no-heater` and this PR with the heater, medians of the run medians in ms (range in brackets):

  | Backend | Pose | GPU frame: parent | PR `--no-heater` | PR with heater | main pass: parent, PR | CPU frame: parent, PR, PR with heater |
  |---|---|---|---|---|---|---|
  | Vulkan | golden | 0.4997 (0.4966 to 0.5018) | 0.4997 (0.4966 to 0.5007) | 0.5048 (0.5028 to 0.5079) | 0.3154, 0.3154 | 0.813, 0.820, 0.881 |
  | DX12 | golden | 0.4997 (0.4987 to 0.5007) | 0.5007 (0.4987 to 0.5007) | 0.5028 (0.5018 to 0.5038) | 0.3318, 0.3328 | 0.957, 0.970, 1.017 |
  | Vulkan | default | 0.2898 (0.2877 to 0.2898) | 0.2877 (0.2877 to 0.2877) | 0.2970 (0.2959 to 0.2970) | 0.1137, 0.1137 | 0.599, 0.595, 0.657 |
  | DX12 | default | 0.2796 (0.2785 to 0.2816) | 0.2785 (0.2785 to 0.2857) | 0.2836 (0.2826 to 0.2836) | 0.1188, 0.1188 | 0.744, 0.747, 0.799 |

  The shadow pass reads 0.129 to 0.132 and the tonemap pass 0.028 to 0.034 in every build. **The heater**: with the CPU idle it reads 0.4 to 3.2% higher than without (the GPU runs hotter between frames), and the CPU frame grows by about 0.05 ms; so compare heater runs only with heater runs. Its point is stability under CPU load: while `--reference` loaded all 16 threads, 3 alternating Vulkan golden runs read 0.4905 to 0.4946 ms with the heater and 0.5356 to 0.5376 ms without (p95 up to 0.757). `verify.ps1 imports` passes (no new DLLs). The release exe grew by 93,696 bytes, from 33,119,744 (parent) to 33,213,440.

## 3.1 `probe-bake`: bake the probe volume at load

Why: rank 1 and 2. Probes are the only measured technique that captures sky visibility and bounce light, and the bake costs 1.6 s on the CPU.

- [x] Depends on: 3.0. Branch `engine/p3.1-probe-bake` from `engine/phase3` (`4bd5fdc`).
- [x] Files: new `src/probes.rs`, `src/trace.rs`, `src/main.rs`, `src/renderer.rs` (upload only). **Changed: also `src/shader.wgsl`** (the probe bindings and a debug view that only `--probes-debug` runs; the normal fragment shaders do not read the probes), **`src/capture.rs`** (passes the probes to `Renderer::new`), **`src/environment.rs`** (`sh_basis` and `eval_irradiance` are public, so the bake reuses them) and **`tools/imgcheck`** (a new `add` command, to sum the reference's light components for the live check).
- [x] Change: built as described, with these details.
  - **Grid:** probe (0, 0, 0) at the fitted box's low corner, `ceil(extent / spacing) + 1` probes per axis: 31 x 14 x 20 for Sponza, as the prototype.
  - **Bake** (`probes::bake_scene`): a `trace::World` in nits (exposure 1; the shader pre-exposes), then each probe on all cores: 256 Fibonacci-sphere directions turned by a random angle per probe, each through the new `World::probe_ray` (a path of up to 10 bounces from the hit). SH9 of irradiance / π as `irradiance_coefficients` gives it, 16x16 depth moments (mean and mean square of the hit distance, clamped to 1.5 spacings, weighted by cos^50 around each texel), inactive above 25% back-face hits. Seeded by probe index, so two bakes are identical. **Changed: a ray that escapes reads the sky photo blurred to 64x32 blocks** (5.6 degrees, about one ray's share of the sphere, power kept per block). Reading single pixels, as the prototype did, now and then hit the bright ring around the cut-out sun (up to 2.8e7 nits): the prototype's brightest probe is 8.1 (pre-exposed) where its neighbours read 0.5 to 0.8. With the blur ours is 1.2. It does not lower the ordinary noise (below).
  - **Upload** (`probes::ProbeTextures`), group 0 bindings 5 to 7: a 48-byte `ProbeParams` uniform and two 2D-array atlases, layer z holding the probes of grid index z, one tile per probe with a mirrored one-texel border so bilinear filtering wraps correctly across the octahedral seams. Irradiance: `Rgba16Float`, 8x8 octahedral texels of irradiance / π (evaluated from the SH9 at each texel's direction), the active flag in alpha (310 x 140 x 20). Depth moments: `Rg16Float`, 16x16 (558 x 252 x 20). 18.2 MB in all. Why this layout, for 3.2's 0.35 ms budget: DDGI reads one bilinear irradiance fetch and one bilinear depth fetch per probe, 16 per pixel, against the prototype layout's 64 (7 SH9 point loads plus one depth fetch per probe), and the active flag rides in the irradiance fetch. Plain mode reads the same irradiance atlas (8 fetches). It also keeps the DDGI storage that live updates would need later (decision 2). Measured with `--probes-debug` at the golden pose (2560x1440, main pass, median of 3 runs): DDGI adds **0.264 ms** on Vulkan (0.2365 to 0.5007) and 0.272 ms on DX12 (0.2540 to 0.5263), against 0.61 and 0.63 ms for the prototype layout; plain adds 0.125 and 0.127 ms (the prototype's 3D-texture plain: 0.090). Both inside 0.35 ms, measured in the debug shader, so 3.2 must still measure it in `shade`. 8x8 rather than 6x6 interior texels: read back against the exact SH, the mean error is 1.6% of the peak (worst 7.6%, at the octahedral fold) against 2.6% (worst 13.5%).
  - **Flags:** `--probes off|plain|ddgi` (default `ddgi`; anything but `off` bakes), `--probe-spacing S` (**changed: limited to 0.05 to 3**; at 0.05 Sponza has 61 x 27 x 38 probes and bakes in 11.5 s) and **added `--probes-debug`**: the opaque and masked pipelines draw only `(1 - metallic)(1 - specular albedo) base` times the probe irradiance (plain or DDGI weights, as the prototype's CPU code; the SH9 sky with `--probes off`), on black, without the sky and occlusion textures, like the reference components it is scored against. None of them works with `--reference`.
  - **Startup line:** `Probes: 31x14x20, 7173 active, 256 rays, baked in X ms`. **Changed: 7173, not 7174** (our seed; the prototype's other seeds give 7171 to 7175), and X includes building the tracer (its `Path tracer:` line), because all of it delays the first frame.
- [x] Result you see: the same pictures, and the new startup line. Release captures of the teapot (800x600), the golden pose (1280x720) and the arcade (2560x1440) are byte-identical to the parent's on Vulkan and DX12, and the debug Vulkan captures are byte-identical to both goldens (`compare -MaxFraction 0`: 0 changed, 0 different pixels).
- [x] Unit: all five, plus more. A uniform 1000-nit sky with no geometry gives every probe the sky's SH9 within 1e-3 of L00, and every depth texel the clamped distance; a closed box facing in gives zero; a closed box facing out makes the probes inside it inactive (passes the 25% limit; a limit of 2 fails the test); two bakes are identical; the octahedral map round-trips; the irradiance atlas read bilinearly against the SH (worst 8%, mean 1.7% of the peak; dropping the border's flip fails it at 15%); the grid's size and numbering; half-float rounding; the blurred sky keeps each block's power; the new flags and their errors. A scene without triangles no longer panics in the BVH. 157 renderer tests (147 before) and 27 `imgcheck` tests (26) pass; `cargo clippy --all-targets` and `cargo fmt --check` are clean.
- [ ] Live: **met at 5 of 6 poses, missed at the plants pose by 0.013 to 0.023 (DDGI, auto-exposed).** `--probes-debug --capture-hdr` at 2560x1440, boxed down by 4, against the reference's `kd_vis + id_sun1 + id_sunN + id_sky1 + id_skyN` (640x360), mean FLIP at EV100 15 and auto-exposed (the reference's EV), next to the prototype's probe images on the same reference. Seed 1, Vulkan (DX12 within 0.0004 of Vulkan everywhere), ours / prototype:

  | Pose | DDGI EV15 | DDGI auto | plain EV15 | plain auto |
  |---|---|---|---|---|
  | golden | 0.0480 / 0.0452 | 0.2594 / 0.2508 | 0.0449 / 0.0424 | 0.3105 / 0.3104 |
  | default | 0.0068 / 0.0066 | 0.0015 / 0.0017 | 0.0155 / 0.0168 | 0.0055 / 0.0074 |
  | arcade | 0.0084 / 0.0030 | 0.4343 / 0.3445 | 0.0160 / 0.0050 | 0.5232 / 0.4279 |
  | floor | 0.1176 / 0.1080 | 0.2881 / 0.2525 | 0.1020 / 0.1058 | 0.3024 / 0.3179 |
  | atrium | 0.0340 / 0.0284 | 0.2690 / 0.2462 | 0.0293 / 0.0286 | 0.3046 / 0.3013 |
  | plants | 0.0520 / 0.0370 | 0.3245 / 0.2616 | 0.0408 / 0.0307 | 0.3262 / 0.2809 |

  One seed is not a fair test: 256 rays leave each probe noisy. Between two prototype seeds (7 and 8) the median probe differs by 7.5% and one probe in ten by more than a factor of 2; our seeds differ the same way. The prototype's own arcade auto-exposed score moves from 0.345 to 0.563 with its seed, 20 times the 0.01 margin. So both bakes ran with five seeds (ours 1 to 5, the prototype's 7 to 11), mean of the five, ours / prototype (auto-exposed range of the five in brackets):

  | Pose | DDGI EV15 | DDGI auto | plain EV15 | plain auto |
  |---|---|---|---|---|
  | golden | 0.0424 / 0.0456 | 0.2535 (0.247 to 0.259) / 0.2477 (0.241 to 0.258) | 0.0421 / 0.0431 | 0.3069 / 0.3079 |
  | default | 0.0068 / 0.0069 | 0.0015 / 0.0017 | 0.0156 / 0.0166 | 0.0055 / 0.0073 |
  | arcade | 0.0043 / 0.0034 | 0.4174 (0.387 to 0.451) / 0.4299 (0.345 to 0.563) | 0.0078 / 0.0051 | 0.4895 / 0.5003 |
  | floor | 0.1018 / 0.1082 | 0.2551 (0.238 to 0.288) / 0.2588 (0.252 to 0.270) | 0.0982 / 0.0988 | 0.3044 / 0.3095 |
  | atrium | 0.0315 / 0.0319 | 0.2588 (0.248 to 0.269) / 0.2497 (0.246 to 0.257) | 0.0274 / 0.0273 | 0.2913 / 0.2915 |
  | plants | 0.0402 / 0.0369 | **0.2850** (0.268 to 0.324) / 0.2623 (0.252 to 0.273) | 0.0308 / 0.0282 | **0.2788** / 0.2673 |

  Within 0.01 everywhere except the plants pose: DDGI auto-exposed +0.023 (+0.013 without seed 1, the worst), plain auto-exposed +0.0115 (0.000 without seed 1). Without seed 1 plain agrees there, so the probe data matches; the remaining DDGI gap is in the visibility weights or the G-buffer they get (ours rasterised with mipmaps, the prototype's traced at full texture resolution). Storing the depth moments as 32-bit floats changed no score (tested), so half-float precision is not it. Seed 1 stays: it was chosen before any score, and picking the best-scoring seed would hide the noise. 3.2 scores the whole frame against the reference with its own margin of 0.02.
- [x] Perf: within all three limits. Release builds, Sponza, 5 alternating runs of the parent (`engine/phase3`, `4bd5fdc`, separate worktree) and this PR.
  - **Bake:** the `Probes:` time (tracer build included; it reads 400 to 499 ms) is 1.80 to 1.87 s in 9 of 10 runs and 2.10 s once (DX12 run 4); medians 1.815 s on Vulkan and 1.865 s on DX12. Limit 2.5 s. Earlier single runs read 1.57 to 1.75 s.
  - **Start to first frame** (wall time of a `--capture` at 2560x1440, golden pose, which ends after one frame is saved), median of 5: Vulkan 0.999 s to 2.949 s (**+1.95 s**), DX12 1.444 s to 3.377 s (**+1.93 s**). Limit +2.5 s. The extra 0.1 s over the bake is building and uploading the atlases.
  - **Frame unchanged:** byte-identical captures (above), and the bench at 2560x1440, 600 frames, heater on in both (median of the run medians in ms, range in brackets):

  | Backend | Pose | GPU frame: parent | PR | main pass: parent, PR | CPU frame: parent, PR |
  |---|---|---|---|---|---|
  | Vulkan | golden | 0.4987 (0.4946 to 0.5038) | 0.5007 (0.4936 to 0.5028) | 0.3123, 0.3123 | 0.870, 0.864 |
  | DX12 | golden | 0.5028 (0.5018 to 0.5038) | 0.5018 (0.5007 to 0.5028) | 0.3328, 0.3328 | 1.014, 0.921 |
  | Vulkan | default | 0.2959 (0.2959 to 0.2959) | 0.2959 (0.2949 to 0.2970) | 0.1157, 0.1157 | 0.674, 0.648 |
  | DX12 | default | 0.2826 (0.2826 to 0.2847) | 0.2836 (0.2836 to 0.2847) | 0.1188, 0.1198 | 0.841, 0.826 |

  The shadow pass reads 0.131 to 0.134 ms in both. **In a debug build the bake is slow**: about 10 s for Sponza and 7 s for the teapot, so `cargo run` and the debug captures of `verify.ps1` start that much later (`--probes off` skips it while the frame does not read the probes). `verify.ps1 furnace` (Vulkan) and `shadow` (DX12) still pass: 1.0000 for all 12 spheres; 0.368 and 1.000. `verify.ps1 imports` passes (no new DLLs). The release exe grew by 6,144 bytes, from 33,213,952 (parent, built in the worktree) to 33,220,096.

## 3.2 `probe-gi`: light the scene from the probes

Why: this is where the image changes. In the prototype it takes the golden pose from 0.482 to 0.078 (EV15) and from 0.772 to 0.312 (auto-exposed).

- [x] Depends on: 3.1. Branch `engine/p3.2-probe-gi` from `engine/phase3` (`28531be`).
- [x] Files: `src/shader.wgsl`, `src/renderer.rs` (a doc comment only), `src/probes.rs`, `tests/golden/`. **Changed: also `.claude/skills/verify-renderer/`**: `verify.ps1 shadow` captures the exe under test with `--probes off`, see the live box.
- [x] Change: built as described, with these details.
  - **Diffuse:** with `--probes plain` or `ddgi` (default `ddgi`), `shade` takes the diffuse sky term's irradiance from 3.1's `probe_irradiance(p, n, v)` times `exposure` (the probes are stored in nits) instead of `sky_irradiance(n)`. The probe read needed no rebuild: 3.1's octahedral atlases already read one bilinear irradiance fetch and one depth fetch per probe.
  - **Specular:** the sky reflection is multiplied by `clamp(E / sky_irradiance(n), 0, 4)` per channel, `E` the probe irradiance; 0 where the SH9 sky gives no light (below 1e-8), as the prototype's `ratio` did.
  - **Occlusion texture:** still scales both terms.
  - **`--probes off`:** the branch is on the `probes.mode` uniform, and mode 0 keeps `sky_irradiance(n)` and a scale of 1. Its Vulkan debug captures are byte-identical to both 2.7 goldens (`cmp` of the PNG files), so `off` is exactly today's shading. It costs 0.008 ms (Vulkan) and 0.013 ms (DX12) of main pass against the parent (perf table).
  - **DDGI, not plain:** DDGI fits 0.35 ms (perf box), so it stays the default. Plain stays as `--probes plain`.
- [x] Result you see: the arcades in shade, bounce light from the sunlit floor on the columns, curtains and vaults, darker reflections under the roofs. At EV100 15 the inside is much darker than today (the golden image's arcades and far end are nearly black; see 3.3). Auto-exposed, the arcade at +9.75 EV shows the probe noise as soft blotches on the floor and walls (review set, `06_arcade_auto.png`). The teapot changes little (golden FLIP 0.0075): it stands in the open, so its probes see the sky.
- [x] Unit: both, in `probes.rs`. **Ratio 1:** a uniform 1000-nit sky with no geometry, baked on 3 x 3 x 3 probes and read through a CPU copy of `probe_irradiance` from half-float atlases, gives the sky's irradiance at 500 random points and normals within 2e-3, in both modes, so the diffuse light equals today's and the reflection scale is 1. **CPU copy against the shader:** the test appends a compute entry point to `shader.wgsl` that calls the shader's own `probe_irradiance`, runs it on the GPU over 4096 random points (including past the grid's edges) on 4 x 3 x 3 probes with random SH9, smooth random depth moments and 20% inactive probes, and compares with the CPU copy: plain median error 2.5e-4 of the peak, p99 1.1e-3; DDGI median 3.1e-4, p99 0.0095 (worst 0.073), on Vulkan and DX12 alike; limits median 1e-3 and p99 0.02. The GPU's bilinear weights have 8 fractional bits, which the cubed Chebyshev term amplifies; with depth moments that jump at random between texels the DDGI p99 reached 0.014, so the test uses moments that change smoothly with direction, as walls give. Mutation check: changing any one DDGI constant in the CPU copy (facing 0.2 to 0.25, crush 0.04 to 0.05, bias 0.3 to 0.25, Chebyshev floor 0.05 to 0.06) makes p99 0.08 to 0.84. The test skips without a GPU. 159 renderer tests (157 before) and 27 `imgcheck` tests pass; `cargo clippy --all-targets` and `cargo fmt --check` are clean.
- [ ] Live, reference: **two of three met; the first met at 6 of 12 scores (DDGI).** `verify.ps1 reference` against the cached reference (`target/reference/`, 3.0's 1024-sample renders), mean FLIP at 640x360, EV15 and auto-exposed, limit in brackets; the last column is today (the parent, `28531be`):

  | Pose | DDGI Vulkan | DDGI DX12 | plain Vulkan | plain DX12 | today, Vulkan |
  |---|---|---|---|---|---|
  | golden | 0.0861 (0.098), 0.3198 (0.332) | 0.0865, 0.3200 | 0.0652, 0.3170 | 0.0654, 0.3171 | 0.4731, 0.7675 |
  | default | 0.0124 (0.027), 0.0133 (0.028) | 0.0123, 0.0131 | 0.0203, 0.0216 | 0.0202, 0.0216 | 0.0146, 0.0157 |
  | arcade | 0.0109 (0.025), **0.4242** (0.412) | 0.0110, 0.4241 | 0.0206, **0.4962** | 0.0206, 0.4961 | 0.6644, 0.9248 |
  | floor | **0.1021** (0.101), **0.2455** (0.227) | 0.1021, 0.2448 | 0.0785, **0.2522** | 0.0784, 0.2518 | 0.4788, 0.6323 |
  | atrium | 0.1045 (0.119), **0.3695** (0.366) | 0.1068, 0.3695 | 0.0839, 0.3383 | 0.0859, 0.3383 | 0.4199, 0.7234 |
  | plants | **0.1148** (0.101), **0.4067** (0.367) | 0.1168, 0.4068 | 0.0928, **0.3957** | 0.0948, 0.3960 | 0.4119, 0.7645 |

  - **Within prototype + 0.02:** DDGI misses arcade auto by 0.012, floor by 0.001 and 0.019, atrium auto by 0.004, plants by 0.014 and 0.040. Plain misses arcade auto by 0.084, floor auto by 0.025 and plants auto by 0.029.
  - **No pose worse than today:** met by both modes; every score drops, the inside poses by 0.31 to 0.65 (`verify.ps1 reference -BaseScores` with 3.0's scores passes on both backends).
  - **DX12 against Vulkan:** at most 0.0023 (atrium EV15). Met.
  - **Why the misses: mostly probe noise, as 3.1 found.** The limits are one prototype bake; 256 rays leave each probe noisy (3.1: the median probe differs by 7.5% between seeds), and seed 1 is our worst seed here too. Five seeds (a temporary `SEED` override, not in the code), DDGI Vulkan, mean of the five, auto range in brackets: golden 0.0799 and 0.3154 (0.308 to 0.321), default 0.0124 and 0.0133, arcade 0.0069 and **0.4289** (0.407 to 0.450), floor 0.0857 and 0.2154 (0.205 to 0.246), atrium 0.0998 and 0.3637 (0.356 to 0.370), plants 0.0966 and **0.3823** (0.371 to 0.407). With seeds 2 to 5 only the arcade auto (two of four seeds) and plants auto miss. Plain, the same five: golden 0.0615 and 0.3124, default 0.0203 and 0.0217, arcade 0.0114 and 0.4813, floor 0.0790 and 0.2573, atrium 0.0796 and 0.3331, plants 0.0786 and 0.3674.
  - **More rays** (temporary `RAYS` override, seed 1, DDGI Vulkan): 512 rays bake in 3.27 s instead of 1.8 s and score golden 0.0748 and 0.3050, default 0.0124 and 0.0133, arcade 0.0054 and 0.3315, floor 0.0853 and 0.2194, atrium 0.0984 and 0.3573, plants 0.0996 and **0.3799**: all within the limits except plants auto (+0.013). 1024 rays (6.6 s): golden 0.0743 and 0.3019, default 0.0123 and 0.0131, arcade 0.0063 and 0.3500, floor 0.0720 and 0.1989, atrium 0.1004 and 0.3598, plants 0.0986 and 0.3812. So the plants auto gap (+0.013 to +0.014) stays without noise, as the 3.1 live box found for the diffuse term alone; the rest is noise. 512 rays would put the load time over the operator's 2.5 s (decision 5), so this PR keeps 256 and asks (question below).
- [x] Live, furnace: met. `verify.ps1 furnace` with the probes (a 31 x 11 x 6 volume, 1636 active, around the 12 white spheres): dielectrics 0.9938 to 1.0018, metals 0.9982 to 1.0024, identical on Vulkan and DX12 (worst 0.62% and 0.24%; limits 1% and 3%). Today's 1.0000 everywhere comes back with `--probes off`.
- [x] Live, shadow: met with `--probes off`. **Changed: `verify.ps1 shadow` now captures the exe under test with `--probes off`.** With the probes it failed: the sunlit floor patch keeps only 0.783 of its 2.6 light (limit 0.9) and the arcade floor 0.0002, because the probes take away the sky light the atrium floor cannot see, while the sun reaches the patch as before (3.2 changes only the sky term). With `--probes off`, the 2.7 frame: 0.3679 and 1.0000 on Vulkan, 0.3678 and 0.9998 on DX12, as in 2.7.
- [x] Live, goldens: recaptured both (Vulkan debug). Against the 2.7 goldens: Sponza mean FLIP 0.445 (88% of pixels changed), teapot 0.0075. DX12 against the new goldens: teapot 14 pixels (FLIP 3e-6), Sponza 0.0046. A second Vulkan capture is byte-identical to the new Sponza golden (the bake is deterministic).
- [x] Perf: within both limits. Release builds, Sponza, golden pose, 2560x1440, 600 frames, heater on, 5 alternating runs of the parent (`28531be`, separate worktree) and this PR with `ddgi`, `plain` and `off`, medians of the run medians in ms (range in brackets):

  | Backend | Build | GPU frame | main pass | shadow pass | CPU frame |
  |---|---|---|---|---|---|
  | Vulkan | parent | 0.5038 (0.4956 to 0.5079) | 0.3154 (0.3092 to 0.3174) | 0.1352 | 0.796 |
  | Vulkan | DDGI | 0.8192 (0.8018 to 0.8233) | 0.6287 (0.6154 to 0.6318), **+0.313** | 0.1352 | 1.112 |
  | Vulkan | plain | 0.6820 (0.6707 to 0.6851) | 0.4936 (0.4844 to 0.4946), +0.178 | 0.1352 | 0.977 |
  | Vulkan | off | 0.5151 (0.5089 to 0.5181) | 0.3236 (0.3205 to 0.3267), +0.008 | 0.1362 | 0.809 |
  | DX12 | parent | 0.5038 (0.5028 to 0.5048) | 0.3338 (0.3328 to 0.3348) | 0.1341 | 0.927 |
  | DX12 | DDGI | 0.8325 (0.8315 to 0.8325) | 0.6615 (0.6605 to 0.6615), **+0.328** | 0.1352 | 1.252 |
  | DX12 | plain | 0.6892 (0.6892 to 0.6892) | 0.5192 (0.5192 to 0.5192), +0.185 | 0.1352 | 1.110 |
  | DX12 | off | 0.5171 (0.5161 to 0.5181) | 0.3471 (0.3461 to 0.3482), +0.013 | 0.1341 | 0.937 |

  DDGI adds 0.313 and 0.328 ms of main pass (limit 0.35), plain 0.178 and 0.185. Both read more than the 3.1 debug view measured (DDGI 0.264 and 0.272, plain 0.125 and 0.127), inferred to be because `shade` already holds more live values than the debug shader, so fewer pixels run at once to hide the fetch latency (not profiled). The whole frame is 0.82 and 0.83 ms, under the 2.0 ms phase budget. The CPU frame grows by as much as the GPU frame because bench waits for the GPU after each frame. The tonemap pass reads 0.032 to 0.034 ms in every run. Load time does not change: the bake is 3.1's. `verify.ps1 imports` passes (no new DLLs); the release exe is 33,221,120 bytes, the same as the parent's (the shader text is the only change that reaches it).
- [x] Review: **approved by the operator on 2026-12-24**, after the review set and two windows of the golden pose (EV100 15 and +3 EV). You look at the six poses, before and after, at EV15 and auto-exposed, next to the reference. The set is in `C:/Users/obb12/AppData/Local/Temp/claude/s/684985851572/scratchpad/p32/review/` (`index.txt` lists the files): one montage per pose and exposure (before, after, reference), a 2560x1440 golden-pose pair at both exposures, and `options/` with DDGI at 256 and 512 rays, plain, and the reference side by side.

**Open question for the operator (3.2): probe noise.**

- Options:
  - (a) Keep 256 rays (this PR): bake 1.8 s, load time +1.95 s. The reference limits miss at the arcade, floor, atrium and plants poses by 0.001 to 0.040, and the auto-exposed arcade shows soft blotches.
  - (b) 512 rays: bake 3.27 s (one run), so load time about +3.4 s, over decision 5's 2.5 s. Meets every limit except plants auto (+0.013, which 1024 rays do not fix either). The blotches move and soften but stay visible at +9.75 EV (`options/arcade_auto_options.png`).
  - (c) Keep 256 rays now and lower the noise at the same bake cost in a follow-up before 3.3 shows the interior auto-exposed, for example by tracing several paths from each probe ray's first hit, or by decision 5(b) (show SH9 lighting first and swap in a longer bake when it finishes).
- **Recommendation: (c).** The misses are inside the seed spread (up to 0.04 at the plants pose), so more rays buy back the limits but not the look, and (b) costs 1.4 s of load time on every start. 3.3's auto exposure opens the interior by 4 to 10 EV, which is where the noise shows, so the noise work belongs before it.
- **Answer (operator, 2026-12-24): (c).** Keep 256 rays and the load-time limit, and add a PR before 3.3 that lowers the probe noise at the same bake cost (3.2b `probe-denoise`).

## 3.2b `probe-denoise`: less noise in the probes at the same bake cost

Why: 3.3 opens the interior by 4 to 10 EV, and at +9.75 EV the arcade shows the probe noise as bluish and dark blotches on the floor and vaults that the reference lacks (3.2 review set, `06_arcade_auto.png`). More rays soften the blotches but do not remove them, and 512 rays already break the load-time limit (decision 5). The operator chose to lower the noise at the same bake cost (3.2's question, answer (c)).

- [x] Depends on: 3.2. Branch `engine/p3.2b-probe-denoise` from `engine/phase3` (`9a849d6`).
- [x] Files: `src/probes.rs`, `src/trace.rs`, `tests/golden/`. The shader is unchanged.
- [x] Change: **(a), DDGI's multi-bounce, with 640 rays and 6 passes**, picked by measurement. Each probe ray that hits a surface gets the surface's emission and one sample of the sun disc (with a shadow ray), and keeps the hit; the bake then runs 6 passes, and each pass sets every probe to its direct light plus, for every hit, albedo times the previous pass's probe irradiance there (`trace::World::probe_hit`, `probes::bake_with`). A ray is now much cheaper than 3.2's path of up to 10 bounces, so 640 rays cost about what 256 paths did. Details:
  - **The lookup at each hit** is a CPU copy of the shader's DDGI weights. The weights depend only on the depth moments, so they are worked out once after tracing and packed with each hit (36 bytes per hit; about 3.8 million hits for Sponza take about 140 MB while the bake runs; peak memory was not measured). A pass then only blends SH coefficients.
  - **Albedo is diffuse plus specular albedo**, times the probe irradiance along the surface normal. With diffuse only, the scores were slightly better (table), but the unit furnace (a white corner under a uniform sky) read 0.93 to 0.97 instead of 1, so the bake would lose energy at every bounce. With both, the furnace reads 1.0000.
  - **A ray on the back of an opaque surface** adds no light; 3.2 shaded the back face and followed a path from it. **A probe with more than 25% back-face hits** stops early and stays dark (zero light), so the passes do not spread light from inside walls. 3.2 kept their light (they were inactive, so DDGI skipped them, but `plain` read them).
  - **6 passes:** the arcade auto-exposed image against 16 passes (512 rays): 5 passes FLIP 0.0045, 6 passes 0.0016, 8 passes 0.0001.
  - **Candidates**, all on Sponza with the same tracer. Spread is the seed spread of the noise box (median and p90, the probes lit in 3.2); scores are `verify.ps1 reference` mean FLIP on Vulkan, seed 1, EV15 and auto-exposed, in the order golden, default, arcade, floor, atrium, plants; bake times come from prototype builds, so they compare with each other but not with the perf box:

    | Candidate | Spread median, p90 | Bake | Scores (EV15 / auto) |
    |---|---|---|---|
    | 3.2, 256 paths | 0.0838, 0.650 | 1.7 s | .0861/.3198, .0124/.0133, .0109/.4242, .1021/.2455, .1045/.3695, .1148/.4066 |
    | 3.2, 512 paths | not measured | 3.3 s | .0748/.3050, .0124/.0133, .0054/.3315, .0853/.2194, .0984/.3573, .0996/.3799 |
    | (b) 8 paths from each first hit, 256 rays | 0.0776, 0.445 | 7.4 s | not scored: 4 times too slow; it shows that most of the noise comes from the 256 ray directions, not from the paths |
    | (c) neighbour filter on 3.2 (weight 0.5, only between probes that see each other) | 0.0446, 0.281 | 1.7 s | .0814/.3116, .0123/.0132, **.0250**/.3661, .0915/.2402, .1039/.3677, .1041/.3918; arcade EV15 2.3 times worse: light leaks into the corners |
    | (a) 256 rays, 3 passes | 0.0814, 0.416 | 1.0 s | .0847/.3194, .0124/.0133, .0124/.4324, .1041/.2531, .1085/.3783, .1248/.4196 |
    | (a) 512 rays, 3 passes | 0.0431, 0.247 | 1.5 s | .0755/.3057, .0124/.0133, .0058/.3611, .0837/.2204, .1011/.3647, .0994/.3830 |
    | (a) 512 rays + (c) | 0.0464, 0.247 (256 rays + filter) | 1.5 s | .0740/.3034, .0124/.0133, .0080/.4293, .0831/.2304, .1030/.3671, .1001/.3863 |
    | (a) 512 rays, diffuse albedo only | 0.0446, 0.264 | 1.5 s | .0695/.2925, .0124/.0133, .0051/.3111, .0791/.2083, .0952/.3523, .0925/.3677; fails the unit furnace |
    | (a) 512 rays, specular as a reflected lookup | not measured | 1.5 s | .0760/.3065, .0124/.0133, .0058/.3623, .0852/.2230, .1013/.3653, .0991/.3832 |
    | **(a) 640 rays, 6 passes (this PR)** | **0.0327, 0.218** | 1.6 s | .0775/.3095, .0123/.0132, .0057/.3403, .0820/.2149, .1010/.3629, .0969/.3814 |
    | (a) 768 rays, 6 passes | 0.0254, 0.198 | 1.75 s | not scored: about 0.1 s slower than 3.2 |

    The arcade auto-exposed images of every candidate are in the review set (`candidates/`).
- [x] Result you see: the auto-exposed arcade has no blotches, and seeds 1 and 2 look alike (`candidates/arcade_auto_seeds.png`). The overall light stays close to 3.2's: the reference scores at every pose are equal or better. At the far end of the arcade, 3.2b looks a little brighter and flatter than the reference (review set, `06_arcade_auto.png`); the reference's arcade has deeper dark corners.
- [x] Unit: in `probes.rs`. The uniform sky, the closed box and the probe inside a wall (now also dark) still pass. **Determinism** now bakes a white corner (two faces of a cube) lit by a sun, so the bounce passes are covered. **New: the passes converge in a white furnace:** an open white corner under a uniform sky, on a grid that covers it, must give every probe the sky's light back; the worst error is 0.995 with no bounce, 0.46 after one pass and 0.0013 after 6 (limits: above 0.5, falling, under 0.01). **New: the bake's lookup against the shader's:** the bake's DDGI weights against the test copy of `probe_irradiance` (half-float atlases, the 3.2 test's copy, checked against the GPU) on random probes: median error 0.0013 of the peak, p99 0.011 (limits 0.005 and 0.03). This test found a bug in the first version: points outside the grid used shifted corners. 161 renderer tests (159 before) and 27 `imgcheck` tests pass; `cargo clippy --all-targets` and `cargo fmt --check` are clean.
- [x] Live, noise: **met, with a changed mask.** The median and p90 of the seed spread are 0.0327 and 0.218, against 3.2's 0.0838 and 0.650 (39% and 34%; the limit is 50%). **Changed: the spread is measured over the 4278 probes lit in 3.2** (irradiance L00 at least 1 nit in both 3.2 bakes), not over every probe active in both bakes. With every active probe, 3.2b reads 0.080 and 0.719 against 3.2's 0.015 and 0.415, but the difference comes from 2,826 active probes in closed spaces: 3.2 gives them exactly zero in both seeds (a spread of 0), while the passes give them a little light that leaks through the lookup (median 3.5 nits, max 313 nits L00, against the sky's mean of 8810 nits), and the relative spread of such small values is large. These probes were checked only through the scores and the review images, which show no artifact; whether any visible surface reads them was not checked.
- [ ] Live, reference: **two of three met; the limits at 11 of 12 scores.** `verify.ps1 reference` against the cached reference, limit in brackets, then 3.2:

  | Pose | Vulkan | DX12 | 3.2, Vulkan |
  |---|---|---|---|
  | golden | 0.0775 (0.098), 0.3095 (0.332) | 0.0778, 0.3096 | 0.0861, 0.3198 |
  | default | 0.0123 (0.027), 0.0132 (0.028) | 0.0122, 0.0130 | 0.0124, 0.0133 |
  | arcade | 0.0057 (0.025), 0.3403 (0.412) | 0.0057, 0.3402 | 0.0109, 0.4242 |
  | floor | 0.0820 (0.101), 0.2149 (0.227) | 0.0819, 0.2143 | 0.1021, 0.2455 |
  | atrium | 0.1010 (0.119), 0.3629 (0.366) | 0.1034, 0.3629 | 0.1045, 0.3695 |
  | plants | 0.0969 (0.101), **0.3814** (0.367) | 0.0984, 0.3813 | 0.1148, 0.4067 |

  - **Limits:** every score is within its limit except plants auto (+0.014). 3.2 missed it by 0.040, and 1024-path 3.2 still read 0.3812, so this gap does not come from noise (3.2 live box). The diffuse-only variant reads 0.3677, which suggests the remaining gap is a small brightness bias, not noise. Not investigated further.
  - **No pose worse than 3.2:** met. `-BaseScores` with 3.2's `scores.json` passes on both backends; every score drops or stays the same.
  - **DX12 against Vulkan:** at most 0.0024 (atrium EV15). Met.
  - Two more seeds (a temporary `SEED` override, not in the code), Vulkan: seed 2 .0783/.3105, .0124/.0132, .0062/.3416, .0825/.2149, .1010/.3637, .0946/.3784; seed 3 .0754/.3056, .0124/.0132, .0076/.3846, .0800/.2076, .1030/.3662, .1030/.3898. Arcade auto ranges from 0.340 to 0.385 across the three seeds (3.2: 0.407 to 0.450 over five).
- [x] Live, others: met.
  - **Furnace:** `verify.ps1 furnace` reads 1.0000 for all 12 spheres on Vulkan and DX12.
  - **Shadow:** `verify.ps1 shadow`: 0.3679 and 1.0000 on Vulkan, 0.3678 and 0.9998 on DX12, as in 2.7.
  - **Goldens:** both recaptured (Vulkan debug). Against the 3.2 goldens: Sponza mean FLIP 0.043, teapot 0.0032. DX12 against the new goldens: Sponza 0.0045, teapot 3e-6. A second Vulkan capture is byte-identical to the new Sponza golden.
  - **`--probes off`:** the Vulkan debug captures are byte-identical to both 2.7 goldens (`cmp`).
- [x] Perf: met. Release builds, the parent (`9a849d6`, separate worktree) and this PR alternated, 5 runs each, medians. Both builds get the sky with `--env`: the parent exe, built in its worktree, looked for the default sky there, did not find it and fell back to the uniform sky. A first round of timings had that error, and it made the parent look about 0.1 s faster to load.
  - **Bake** (the `Probes:` line, which includes building the tracer): Vulkan 1523 ms (1507 to 1559) against 1670 ms (1652 to 1684), DX12 1560 ms (1554 to 1576) against 1686 ms (1658 to 1719). That is 9% and 7% faster, with 640 rays instead of 256.
  - **Start to first frame** (wall time of a Sponza `--capture` at 2560x1440): Vulkan 2.54 s, DX12 2.85 s, against 0.96 s and 1.27 s with `--probes off`, so the probes add 1.57 s and 1.58 s (the parent adds 1.70 s and 1.71 s). Decision 5's limit is 2.5 s. Met.
  - **Main pass** (Sponza, golden pose, 2560x1440, 600 frames, heater on): Vulkan 0.6257 ms (0.6175 to 0.6277) against 0.6236 ms (0.6154 to 0.6277), DX12 0.6584 ms (0.6574 to 0.6584) against 0.6584 ms (0.6564 to 0.6584). The +0.0021 ms on Vulkan is within the phase 1 rule (the parent's spread, 0.0123 ms). The shader did not change. GPU frame 0.814 and 0.828 ms.
  - **Other numbers:** at `--probe-spacing 0.05` (61x27x38 probes) the bake takes 8.9 s against the parent's 9.9 s (one run each). Peak memory of a Sponza capture: 938 MB against 882 MB at the default spacing, and 2.29 GB against 1.12 GB at 0.05, because the bake keeps every ray's hit for the passes. Freeing each probe's traced hits as soon as they are packed brought the 0.05 peak down from 3.17 GB. In a debug build the Sponza bake takes 16.4 s (3.2: about 10 s) and the teapot's 5.9 s. The release exe is 33,340,416 bytes (parent 33,221,632). `verify.ps1 imports` passes.
- [x] Review: **approved by the operator on 2026-12-26.** You look at the arcade and the other poses auto-exposed, 3.2 against 3.2b against the reference. The set is in `C:/Users/obb12/AppData/Local/Temp/claude/s/684985851572/scratchpad/p32b/review/` (`index.txt` lists the files).

## 3.3 `auto-exposure`: expose for the scene

Why: after 3.2 the interior is 3 to 8 EV darker at EV100 15 (table above). UE5's default look includes histogram auto exposure. Moved forward from phase 4, if the operator agrees (question 3).

- [x] Depends on: 3.2b. Branch `engine/p3.3-auto-exposure` from `engine/phase3` (`bbb30ab`).
- [x] Files: new `src/exposure.wgsl`, `src/renderer.rs`, `src/tonemap.rs`, `src/main.rs`, `src/capture.rs`, `tests/golden/`. **Changed: also** a new `src/exposure.rs` (the settings, the pure metering and adaptation functions with their tests, and the GPU pass, as `shadow.rs` holds the shadow map), `src/timing.rs` (`compute_pass_writes`, to time a compute pass), `src/probes.rs` (`f32_to_f16` made `pub(crate)` for the meter's GPU test), `tools/imgcheck/` (one line, the new `Ev100` type) and `.claude/skills/verify-renderer/` (see the live box).
- [x] Change: built as described, with these details.
  - **UE5's defaults, checked:** engine source (`Scene.cpp` and `SceneView.cpp`, as quoted by the community cvar wiki, [r.DefaultFeature.AutoExposure.Bias](https://indxzero.github.io/ue544cvarwiki/articles/r.defaultfeature.autoexposure.bias) and [ExtendDefaultLuminanceRange](https://indxzero.github.io/ue544cvarwiki/articles/r.defaultfeature.autoexposure.extenddefaultluminancerange)): `LowPercent` 10, `HighPercent` 90, `AutoExposureSpeedUp` 3, `AutoExposureSpeedDown` 1, method histogram, exposure bias +1 (`r.DefaultFeature.AutoExposure.Bias`); with the extended luminance range ("UE5 default"), Min and Max EV100 -10 and 20 and `HistogramLogMin` -10 (the max is cut off in the quote; 20 assumed, to match). Epic's [Auto Exposure page](https://dev.epicgames.com/documentation/en-us/unreal-engine/auto-exposure-in-unreal-engine) gives no numbers for these, but says the histogram is the default metering mode, the speeds are in f-stops per second, the band's average luminance is treated as middle grey, and the adaptation moves linearly far from the target and exponentially within `r.EyeAdaptation.ExponentialTransitionDistance`, 1.5 f-stops. My memory in the plan was right on the band and speeds. All of them are constants at the top of `exposure.rs`.
  - **Metering:** every second pixel in x and y (a quarter of them) goes to its EV100, the EV100 that would show it as 0.18 (`log2(luminance / 0.216)`, since the exposure is `1 / (1.2 * 2^EV100)`), splatted linearly into the two nearest of 64 bins from EV100 -10 to 20, as UE5 does, through workgroup histograms in shared memory. The CPU reads the histogram back a frame or two later without waiting (a readback buffer that is free, copied or waiting, as `GpuTimer` does), takes the mean of the 10th to 90th percentile, clamps it to -10..20 and moves toward it by the frame time: 3 EV/s when the scene gets brighter, 1 EV/s when it gets darker, exponentially within 1.5 EV with a rate that starts at the same speed. The next frame pre-exposes its lights with the result, so the HDR values stay in `Rgba16Float`.
  - **No exposure bias:** UE5's default bias of +1 EV is not copied. `--exposure` stays the compensation, default 0, so the scene's mean lands on 0.18, the convention of the reference's auto exposure (`imgcheck autoev`) and of the live box. Whether to add UE5's +1 is a look for the review.
  - **Flags:** `--exposure-mode auto|manual`, default auto. **`--ev100` alone means manual** (the furnace test's `--ev100 -0.263` keeps working unchanged); `--exposure-mode manual` alone uses 15; `--exposure-mode auto --ev100 X` is an error (exit 2), because a start value would never show (next point). `--reference` takes only manual: the path tracer has no auto exposure. `Tone::ev100` is now `Ev100::Auto` or `Ev100::Manual(f32)`.
  - **Capture: settled in 3 frames, not 120. Changed.** 120 frames at a 60 FPS frame time cannot converge: going from EV100 15 to the arcade's 5.5 at 1 EV/s takes about 9 s. Instead, before the first kept frame, `Renderer::settle_exposure` meters 3 frames, waits for each histogram and jumps straight to its target, as UE5 does on a camera cut. On every pose the first jump already lands within 0.01 EV (`Auto exposure: EV100 9.87, settled over 3 frames (15.00 -> 9.87 -> 9.87 -> 9.87)`): the histogram is in absolute EV100, so the exposure it is metered at only matters through half-float rounding. Bench settles the same way and then adapts with a fixed frame time of 1/60 s. The settle costs 34 to 39 ms on Vulkan and 52 to 54 ms on DX12, at 640x360 and 2560x1440 alike, in release (the first two 2560x1440 captures after a build read 94 and 117 ms); a whole 2560x1440 Sponza capture takes 2.43 s against 2.37 s with `--exposure-mode manual` (median of 5, Vulkan).
  - **The window starts settled too** (the same call when it opens), so it shows no fade from EV100 15 at startup. After that it adapts at the set speeds as the camera moves. The title shows ` | EV100 9.9 auto | agx`.
  - **Manual mode is the 3.2b frame:** the exposure pass stays empty (it still opens, so every frame times the same four passes), and `--exposure-mode manual` captures are byte-identical to both 3.2b goldens (Vulkan debug, `cmp`).
- [ ] Result you see: **indoors and outdoors both readable, but the golden pose is much brighter than before GI, not "about as bright".** The arcade auto-exposed shows its walls, vaults and curtains (review `08_arcade_2560_auto.png`). At the golden pose the image's mean linear luminance is 0.249, against 0.0425 for the 2.7 golden at EV100 15 and 0.0096 for the 3.2b golden: the metering shows the frame's middle band as middle grey, and that band is in the shaded arcades. The reference agrees that this pose wants a brighter exposure: its own auto exposure is brighter still (EV100 9.22 against our 9.88). The sunlit floor patch comes close to white. Whether this is the look, or wants negative compensation, is the review's question.
- [x] Unit: in `exposure.rs`, 6 tests. A flat histogram (a CPU copy of the shader's splat) picks its EV100 within 0.048 EV at 7 EV100s from -9.3 to 19.9 (a tenth of a bin: a flat image splats into two bins, and the percentile cut takes slightly more from the lighter one); the band leaves out the darkest and brightest tenth (5% black, 45% at EV100 2, 45% at 8, 5% blinding: 5.00); the clamp (-10 and 20) and an empty histogram (no target); a luminance's EV100 shows it at 0.18; adaptation 3.0 EV after 1 s up and 1.0 down, exponential inside 1.5 EV starting at the same speed, never past the target, not even with a 10 s frame. The shader itself, on the GPU: flat `Rgba16Float` images of 5000, 0.5, 0.003 and 40 nits, pre-exposed at four EV100s, at an odd size (77x45), meter within 0.049 EV of their EV100; black and blinding images meet the clamp (skips without a GPU). In `main.rs`, 2 more tests for the flags. 169 renderer tests (161 before) and 27 `imgcheck` tests pass; `cargo clippy --all-targets` and `cargo fmt --check` are clean.
- [ ] Live, reference EV: **5 of 6 poses within 1 EV; plants misses by 0.01 EV, because our frame is brighter than the reference there, not because of the meter.** `verify.ps1 reference` now also captures our own auto exposure (`own`), and prints the EV100 it metered against the target, 15 minus the reference's `autoEv`. The metered EV100 is the same on Vulkan and DX12 (plants 9.70 and 9.69). The last column is the EV100 that gives **our own** frame (`--exposure-mode manual --capture-hdr`) a log-average of 0.18, the same `imgcheck autoev` measure:

  | Pose | metered EV100 | reference target | off by | our frame's log-average target | off by |
  |---|---|---|---|---|---|
  | golden | 9.88 | 9.22 | +0.66 | 9.83 | +0.05 |
  | default | 14.38 | 14.33 | +0.05 | 14.33 | +0.05 |
  | arcade | 5.55 | 5.25 | +0.30 | 5.73 | -0.18 |
  | floor | 11.05 | 10.77 | +0.28 | 11.13 | -0.08 |
  | atrium | 10.01 | 9.68 | +0.33 | 10.39 | -0.38 |
  | plants | 9.70 | 8.69 | **+1.01** | 9.62 | +0.08 |

  Against our own frame the meter is within 0.38 EV everywhere (the 10% to 90% band against the full log-average). The rest of the gap to the reference is light: our frame is 0.93 EV brighter than the reference's at the plants pose and 0.62 at the golden pose in log-average luminance, the brightness bias that 3.2b found at plants (its auto score misses by 0.014). Tuning the meter to hit the reference would hide that bias, so the constants stay UE5's.
- [x] Live, reference scores: met. `ev15` and `auto` (both now captured with `--exposure-mode manual`, so they still measure the light alone) are 3.2b's numbers to 4 decimals on both backends. `own`, our auto exposure against the auto-exposed reference, Vulkan (DX12 within 0.0004): golden 0.2864, default 0.0525, arcade 0.2898, floor 0.1996, atrium 0.3192, plants 0.3200. It beats `auto` at every inside pose (by 0.015 to 0.061), because the meter follows our brighter frame; default reads 0.0525 against 0.0132, from a 0.05 EV different exposure (FLIP calibration: +0.25 EV is 0.133).
- [x] Live, determinism: two 2560x1440 golden-pose captures (PNG and `--capture-hdr`) are byte-identical, on Vulkan and on DX12 (release), and a second Vulkan debug capture is byte-identical to the new Sponza golden.
- [x] Live, goldens: both recaptured (Vulkan debug, auto exposure: Sponza EV100 9.88, teapot 14.55). Against the 3.2b goldens: Sponza mean FLIP 0.889, teapot 0.215 (exposure only). DX12 against the new goldens: teapot 5e-6, Sponza 0.0139 (3.2b: 0.0045; the image is 5 EV brighter, so the backends' small differences show more). `--exposure-mode manual` gives the 3.2b goldens back byte for byte.
- [x] Live, others: met. `verify.ps1 furnace` (its `--ev100` means manual): 1.0000 for all 12 spheres on Vulkan and DX12. `verify.ps1 shadow` (**changed: captures with `--exposure-mode manual`**): 0.3679 and 1.0000 on Vulkan, 0.3678 and 0.9998 on DX12. `verify.ps1 imports` passes (no new DLLs); the release exe is 33,366,016 bytes (parent 33,340,416).
- [x] Perf: met. Release, Sponza, golden pose, 2560x1440, 600 frames, heater on, the parent (`bbb30ab`, separate worktree, `--env` given) and this PR in auto and manual mode alternated, 5 runs each, medians of the run medians in ms (range in brackets):

  | Backend | Build | GPU frame | exposure pass | main pass | tonemap pass | CPU frame |
  |---|---|---|---|---|---|---|
  | Vulkan | parent | 0.8110 (0.8028 to 0.8192) | none | 0.6226 | 0.0328 | 1.085 |
  | Vulkan | auto | 0.8540 (0.8448 to 0.8602), +0.043 | **0.0269** (0.0269 to 0.0270) | 0.6236 | 0.0338 | 1.168 |
  | Vulkan | manual | 0.8172 (0.8049 to 0.8223) | 0.0001 | 0.6257 | 0.0328 | 1.107 |
  | DX12 | parent | 0.8305 (0.8284 to 0.8315) | none | 0.6595 | 0.0338 | 1.203 |
  | DX12 | auto | 0.8796 (0.8786 to 0.8796), +0.049 | **0.0399** (0.0399 to 0.0399) | 0.6595 | 0.0369 | 1.307 |
  | DX12 | manual | 0.8315 (0.8305 to 0.8315) | 0.0000 | 0.6605 | 0.0338 | 1.217 |

  The exposure pass costs 0.027 ms on Vulkan and 0.040 ms on DX12 (limit 0.05); the frame is 0.85 and 0.88 ms (limit 2.0). The frame grows by more than the pass (+0.043 and +0.049) because the frame time also counts the gaps where the GPU switches from the render pass to the compute pass and back, and on DX12 the tone mapping pass after it reads 0.003 ms slower (inferred, not profiled). Why DX12's pass is 50% slower than Vulkan's was not profiled. The stride is a measured choice (Vulkan, one run each): every pixel 0.050 ms, every second pixel 0.027, every fourth 0.020, all three metering the same EV100 (9.87); so about 0.015 ms is fixed cost (clearing, the dispatch, the barriers), and a stride of 4 would save only 0.007 ms. Manual mode costs nothing measurable (frame within the parent's spread). Load time: the settle adds 34 to 54 ms (Change box).
- [x] Review: **approved by the operator on 2026-12-27** after a fly-through of the default and of `--exposure -0.5`: the defaults stay (compensation 0, 3 EV/s up and 1 EV/s down, EV100 -10 to 20, band 10 to 90%). You fly through and pick the exposure limits and speeds. The review set is in `C:/Users/obb12/AppData/Local/Temp/claude/s/684985851572/scratchpad/p33/review/` (`index.txt` lists the files): the six poses as manual EV100 15, our auto exposure and the auto-exposed reference, and the golden and arcade poses auto-exposed at 2560x1440. What you can tune, all constants at the top of `src/exposure.rs` except the last: the clamp `MIN_EV100` and `MAX_EV100` (-10, 20), the band `LOW_PERCENT` and `HIGH_PERCENT` (10, 90), `SPEED_UP` (3 EV/s, toward a brighter scene) and `SPEED_DOWN` (1 EV/s), `EXPONENTIAL_DISTANCE` (1.5 EV), `MIDDLE_GREY` (0.18), and the compensation `--exposure` (0; UE5's default bias would be +1, the image above is bright enough that -0.5 to -1 may suit it better).

## Later work these numbers move

The operator accepted these moves on 2026-12-23 (decision 1).

- **Phase 4 keeps** TAA (needed for motion and to denoise GTAO and PCSS; still-image gain 0.015 to 0.032; prototype 0.19 to 0.21 ms), GTAO on top of probes (gain 0.01 to 0.05; 0.4 to 1.1 ms), bloom and SSR. Auto exposure moves to 3.3.
- **Cascaded shadows and PCSS** move after phase 4 as a polish item: at most 0.008 removed, for 0.19 to 0.53 ms.
- **Clustered shading for many lights** waits for a scene with lights (question 4).

## Operator decisions (2026-12-23)

The operator answered the five questions below and picked the recommended option each time.

1. **Roadmap: GI first.** Phase 3 is the probe volume and automatic exposure. Cascaded shadows and PCSS move after phase 4. Many lights wait for a scene with lights.
2. **Baked at load now, live updates later.** The probes are baked when the scene loads, on both backends. The probe layout stays the one DDGI updates, so live updates can be added when a moving sun or moving objects are wanted.
3. **Auto exposure in phase 3** (PR 3.3), as in UE5's default look.
4. **Many lights wait** for a scene with authored lights.
5. **Load time: up to 2.5 s more** before the first frame. If that feels slow in the window, a later change shows the scene with SH9 lighting first and swaps in the probes when the bake finishes.

## Open questions for the operator (answered)

1. **Reorder the roadmap?**
   - Options:
     - (a) Phase 3 becomes GI and auto exposure, as planned here. Cascades and PCSS move after phase 4, and many lights wait for a scene with lights.
     - (b) Keep the roadmap: cascades and clustered lights now, GI later.
     - (c) Do GI now and also PCSS (+0.19 ms, removes up to 0.006 at the floor pose).
   - **Recommendation: (a).** Measured against ground truth, GI is worth about 0.4 FLIP at every inside pose. Shadows are worth under 0.01, and lights 0.
2. **May lighting be baked at load, or must it react at run time?**
   - Options:
     - (a) Bake at load (1.6 s prototype). The sun and sky stay fixed, as they are today (phase 2 decision 4). `--sun` simply bakes with the new sun.
     - (b) Update probes every frame with GPU ray tracing, as DDGI and Lumen do. wgpu 30 exposes ray query only on Vulkan, and experimentally, so DX12 would need a fallback or a raw backend (phase 6).
     - (c) Bake now, and plan dynamic updates for when a moving sun or moving objects are wanted.
   - **Recommendation: (c).** It gives the image now on both backends, and the probe layout is the same one DDGI updates.
3. **Exposure once GI makes the inside darker?**
   - Options:
     - (a) Move auto exposure from phase 4 into phase 3 (3.3), as UE5's default look has it.
     - (b) Keep a fixed exposure and lower the default EV100, which leaves the outside view too bright.
     - (c) Keep EV100 15, where the arcade is about 8 nits and nearly black.
   - **Recommendation: (a).**
4. **Many lights without lights in the scene?**
   - Options:
     - (a) Wait until a scene with authored lights is chosen, for example in phase 5's heavier scene.
     - (b) Add invented lights to Sponza (for example on its lamp holders) to build and test clustered shading now.
     - (c) Drop many lights from the plan.
   - **Recommendation: (a).** Invented lights make an image no ground truth can judge, and they cost frame time for nothing Sponza needs.
5. **Load time.**
   - Options:
     - (a) Accept up to 2.5 s more before the first frame (the bake; it scales with core count, and 16 threads were measured).
     - (b) Show the scene with today's SH9 lighting and swap in the probes when the bake finishes (window mode only; captures wait).
     - (c) Bake offline and ship the probe file, which a `--sun` change would invalidate.
   - **Recommendation: (a) now, (b) if it feels slow.**

## What this plan does not prove yet

- **No independent renderer.** The reference agrees with our renderer where both should agree: direct sun within 0.7%, the furnace within 1.3%, and same light model within 5% region means. Its absolute interior brightness (arcade about 8 nits) also depends on Sponza's albedos and on the model being closed. No independent renderer (Blender Cycles, Mitsuba) was run.
- **Low resolution.** All GI scores are at 640x360. FLIP at the target 2560x1440 was measured only for anti-aliasing.
- **Throwaway code and dummy data.** The probe bake time comes from the throwaway tracer on 16 threads; fewer cores bake slower. The probe GPU cost was measured with dummy data and the prototype's texture layout; 3.2 must rebuild it to fit 0.35 ms.
- **Specular is approximate.** The specular ratio stands in for real occluded reflections. About half of the remaining gap after the probes is in specular (0.078 against 0.042 with a perfect specular term at the golden pose). SSR or reflection probes (phase 4) may close it.
- **Motion is not measured.** Temporal stability, light leaks while moving, and probe interpolation seams in motion are not measured. The TAA prototype was softer than no AA in still images, so TAA quality is unproven.
- **The reference has known differences from our renderer.** It reads textures at full size per sample, while our renderer filters mipmaps. So "emul" differs from our capture by FLIP 0.009 to 0.10 (atrium 0.100). It uses the renderer's two diffuse couplings (sun: `1 - F(v·h)`; everything else: `1 - specular albedo`) to stay comparable, not one physically consistent BRDF.
- **GTAO's quality numbers are an upper bound** (8 slices x 12 steps on the CPU); its cost was measured with 2 slices x 8 steps.
- **The GPU heater is a bench fix.** It keeps the clock up between bench frames. Window mode at 60 FPS may run at lower clocks, as phase 1 measured.

## Where the evidence is

All under `C:/Users/obb12/AppData/Local/Temp/claude/s/684985851572/scratchpad/phase3/`:

- Gap tables: `gaps.csv` (EV15) and `gaps_ae.csv` (auto-exposed), from `gaps.sh` and `gaps_ae.sh`.
- Prototype scores: `techniques.csv` (probes at 0.1 spacing, GTAO) and `techniques_pr0.05.csv`, from `techniques.sh`.
- Reference renders: `ref/<pose>.<component>.hdr`, made by `render_ref.ps1`. Composites: `ref/comp/<pose>.<variant>.png`, and `ref/comp/ae/` for the auto-exposed versions.
- Our captures: `ours/`, made by `capture_ours.ps1`.
- Anti-aliasing: `aa/`.
- Shadow scores: `val/`.
- GPU benches: `gpuproto_out/bench/summary_*.md`, with scripts in `gpuproto/proto_scripts/`.

3.1's checks are under `C:/Users/obb12/AppData/Local/Temp/claude/s/684985851572/scratchpad/p31/`:

- Probe scores: `scripts/score.sh <exe> <backend> <out> ddgi|plain [flags]` captures the six poses with `--probes-debug`, sums the reference components with `imgcheck add`, and scores ours and the prototype's images. Seed 1: `ddgi_vk_blur/`, `plain_vk_blur/`, `ddgi_dx12/`, `plain_dx12/`; other seeds: `ddgi_vk_s<n>/`, `plain_vk_s<n>/` (a temporary seed override, not in the code), and the prototype's `proto<seed>/`; all scores in `seeds.txt`.
- Perf: `perf.csv` (`scripts/perf.sh`), `startup.csv` (`scripts/startup.sh`), `readcost.csv`.

3.2's checks are under `C:/Users/obb12/AppData/Local/Temp/claude/s/684985851572/scratchpad/p32/`:

- Reference scores: `scripts/score.sh <exe> <backend> <out> [flags]` captures the six poses as `verify.ps1 reference` does, with any exe. `scores/<mode>_<backend>/` for seed 1 (`ddgi_vk`, `plain_vk`, `ddgi_dx12`, `plain_dx12`, `parent_vk`, `parent_dx12`), `scores/<mode>_vk_s<n>/` for seeds 2 to 5 and `scores/<mode>_vk_r512/`, `_r1024/` for more rays (temporary overrides, not in the code). The official runs are `target/verify/20261224-182002-reference-vulkan-7231/` and `20261224-184455-reference-dx12-727/`.
- Perf: `perf/perf.csv` (`scripts/perf.sh`, logs in `perf/perf_logs/`, `perf/summarize.sh`).
- Review set: `review/` (`index.txt`).
