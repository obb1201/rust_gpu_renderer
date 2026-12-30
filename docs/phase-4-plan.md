# Plan: phase 4, post-processing

Goal: close the largest gaps that remain after phase 3 between our Sponza and the path-traced ground truth, and add the screen effects of UE5's default look that a still reference cannot judge (temporal anti-aliasing, bloom), at 2560x1440 well inside the 60 FPS budget on the RTX 3090.

This file plans phase 4 of [the engine plan](engine-plan.md). It uses the format of [phase 3](phase-3-plan.md). Every number in it was measured on 2026-12-27 on this machine (RTX 3090, wgpu 30.0.1, Ryzen 7 5800 with 16 threads) against trunk `a0370d1` (phase 3 done), unless it is marked as an estimate.

**The measurements reorder the roadmap's phase 4 and move one item out.** The roadmap lists TAA, GTAO, bloom and screen-space reflections (SSR). Measured against the path-traced reference after phase 3:

- The largest gap left is not on the list: **sky reflections that the probes do not occlude**. Our sky reflection is 1.8 to 4.5 times brighter than the reference's inside Sponza. One extra set of 8 probe fetches along the reflection direction removes 0.0089 mean FLIP at EV100 15 and 0.0343 auto-exposed (mean of six poses) for 0.07 to 0.09 ms. That is four to six times the gain per millisecond of anything else measured, so it becomes the first PR.
- **GTAO** on top of it removes another 0.0092 and 0.0218 for 0.34 ms at half resolution.
- **SSR** removes only 0.0030 and 0.0069 (a CPU estimate), because Sponza's glossy surfaces are few and its rough stone reflects mostly the sky. This plan moves SSR to phase 6, where ray-traced reflections replace it (question 1).
- **TAA** cannot be ranked against a still reference: at 640x360 it changes the score by 0.002. Its value is in motion, where it was measured on its own (below). **Bloom** is a lens effect the reference does not have. Both stay, with their own measurements.

The operator answered all six questions on 2026-12-27, each with the recommended option; see [Open questions for the operator](#open-questions-for-the-operator).

## What changes

At the end of phase 4:

- Sky reflections are occluded by the probes along the reflection direction, not along the normal, and fade below the surface's horizon. Shiny stone and metal under the arcades stops glowing with sky it cannot see.
- Ground-truth ambient occlusion (GTAO), computed from the depth buffer at half resolution, darkens creases, corners and contact areas smaller than the probe spacing (0.1 scene units), on the sky light only.
- Temporal anti-aliasing (TAA) with sub-pixel jitter, reprojection of last frame's image from depth and the camera, and neighbourhood clipping. Edges and thin geometry stop crawling when the camera moves, and texture detail gets a little sharper.
- Bloom: an energy-conserving blur chain mixed into the HDR image before tone mapping, so the brightest areas glow softly as through a real lens.
- New flags to turn each effect off (`--ao off`, `--aa off`, `--bloom 0`), so every earlier frame can still be drawn and compared.

## PRs in landing order

| PR | Depends on | Files it may touch | Waits for your review |
|---|---|---|---|
| 4.0 `spec-occlusion` | trunk | `src/shader.wgsl`, `src/probes.rs` (tests), `tests/golden/` | **yes**, the look changes |
| 4.1 `gtao` | 4.0 | new `src/gtao.rs` and `src/gtao.wgsl`, `src/renderer.rs`, `src/shader.wgsl`, `src/main.rs`, `src/capture.rs`, `tests/golden/`, `.claude/skills/verify-renderer/` | **yes**, the look changes |
| 4.2 `taa` | 4.1 | new `src/taa.rs` and `src/taa.wgsl`, `src/renderer.rs`, `src/shader.wgsl`, `src/main.rs`, `src/capture.rs`, `src/timing.rs`, `tools/imgcheck/`, `tests/golden/`, `.claude/skills/verify-renderer/` | **yes**, the look and the motion change |
| 4.3 `bloom` | 4.2 | new `src/bloom.rs` and `src/bloom.wgsl`, `src/renderer.rs`, `src/main.rs`, `tests/golden/` | **yes**, you pick the intensity |

```text
4.0 spec-occlusion -> 4.1 gtao -> 4.2 taa -> 4.3 bloom
```

4.2 and 4.3 do not need 4.1's code, but all three add passes to the same frame, so they land one after another to keep each perf box clean. Every PR also updates `docs/CHANGELOG.md` and, where the layout changes, the "Code layout" part of `CLAUDE.md`.

## How every PR is verified

The phase 3 rules still hold: unit, live and perf boxes; both backends; 5 alternating perf runs with the heater, release builds, golden pose, 2560x1440; golden images with FLIP; `verify.ps1 reference` for every PR that changes the look (no pose worse than its parent by more than 0.015, the reference's noise). Two additions:

- **Reference limits are relative.** The prototype numbers below were scored against the phase 3 component reference (`scratchpad/phase3/ref/`, the throwaway tracer that can split light into terms). `verify.ps1 reference` uses the shipped `--reference` renders in `target/reference/`, which score our golden pose 0.0775 against the components' 0.0802. So each PR's limit is a gain over its parent on `verify.ps1 reference`, not an absolute score.
- **Effects the reference cannot judge get their own checks.** TAA: a still-image score against our own 2x2 supersampled frame at 2560x1440, and pan sequences scored for error and flicker (4.2). Bloom: energy and shape checks, and the operator's eye for the amount (4.3).

### The frame budget this phase starts from

Trunk `a0370d1`, release, golden pose, 2560x1440, 600 frames, heater on, 5 alternating runs, medians of the run medians in ms:

| Backend | GPU frame | shadow | main | exposure | tonemap |
|---|---|---|---|---|---|
| Vulkan | 0.866 | 0.136 | 0.633 | 0.027 | 0.034 |
| DX12 | 0.885 | 0.134 | 0.659 | 0.040 | 0.037 |

The proposed **phase 4 budget for the whole GPU frame at the golden pose is 2.5 ms** (15% of a 60 FPS frame), question 6. The four PRs come to about 1.73 to 1.77 ms in the prototype, see [Phase budget](#phase-budget). That leaves about 14 ms for phases 5 and 6.

## Re-measuring phase 3's estimates

Phase 3's plan carried two estimates into phase 4. Both were made before the probes existed; here they are again on top of phase 3.

- **TAA: "still-image gain 0.015 to 0.032, prototype 0.19 to 0.21 ms".** The 0.015 to 0.032 was the gap between our native frame and our own 2x2 supersampled frame, not what TAA removes. With the probes and auto exposure the gap is now 0.032 to 0.039 at 2560x1440 (golden 0.0319, atrium 0.0392, plants 0.0332). The new TAA prototype removes 0.001 to 0.004 of it, and only with a texture mip bias of -1 (golden 0.0288, atrium 0.0356, plants 0.0320); without the bias it is 0.0013 to 0.0018 worse than no AA, because it blurs. Its cost is 0.187 ms for the resolve plus 0.05 to 0.06 ms of main pass for the mip bias: 0.24 to 0.25 ms. So TAA's still-image gain is small, and its case rests on motion, measured below.
- **GTAO: "gain 0.01 to 0.05, 0.4 to 1.1 ms".** On top of the probes and 4.0's reflection occlusion, GPU GTAO at half resolution removes 0.0092 at EV100 15 and 0.0218 auto-exposed (mean of six poses; per pose 0.0002 to 0.0168 and 0.0002 to 0.0386) for 0.34 ms (1 slice x 8 steps; 2 slices score the same for 0.44 ms). Full resolution scores the same as half and costs 1.53 ms at 2 slices. So the estimate holds at its low end, for less than its low cost.

## The ground truth reference

The same as phase 3's: the throwaway path tracer in `scratchpad/phase3/pathref/` with its per-term renders in `scratchpad/phase3/ref/<pose>.<term>.hdr` (640x360, pre-exposed at EV100 15). Each term can be swapped with ours, which is what the gap table needs: the reference's direct sun (`sun_hard` plus the sun disc), its diffuse sky and bounce light (`kd_vis` plus every `id_*`), its specular sky and bounce light (`ks_vis` plus every `is_*`), emission and background. Our terms were captured with a throwaway patch that weights each term in `shade` (`P4_TERMS`), at 2560x1440 with `--capture-hdr` and boxed down to 640x360 with `imgcheck down`. "Auto-exposed" means both images opened by the reference's own `imgcheck autoev` value, as in phase 3.

### What the reference cannot judge

- **Motion.** The reference is one still frame. TAA, motion blur and any temporal noise are about how frames follow each other. 4.2 adds pan sequences and scores each frame against our own 2x2 supersampled frame and against the frame before it.
- **Anti-aliasing at all, at 640x360.** The reference is scored at a quarter of the target resolution, where each pixel averages 4 x 4 of ours. TAA moves the score by 0.002. Anti-aliasing is judged at 2560x1440 against our own supersampled frame.
- **Lens effects.** The reference is a pinhole camera with a perfect sensor. Bloom, flare, vignette and grain would all make the score worse. Bloom is checked for energy and shape; its amount is the operator's call.
- **Taste.** Bloom amount, sharpness and any UE5 extras (motion blur, local exposure) are left to the operator, with images.

## Gap analysis: what is missing, ranked

Mean FLIP against the full reference at 640x360, mean of the six review poses (golden, default, arcade, floor, atrium-up, plants; the poses of phase 3), EV100 15 then auto-exposed. "Ceiling" swaps one of our terms for the reference's, which is what a perfect technique for that term would reach.

**Today (trunk, `a0370d1`):** golden 0.0802 and 0.3187, default 0.0095 and 0.0100, arcade 0.0055 and 0.3424, floor 0.0815 and 0.2146, atrium 0.1112 and 0.3728, plants 0.1019 and 0.3920; mean **0.0650 and 0.2751**.

**Where the rest of the error is (ceilings, today):** a perfect specular term gives 0.0396 and 0.1866, a perfect diffuse term 0.0429 and 0.2078, a perfect sun 0.0585 and 0.2699; perfect diffuse and specular together 0.0116 and 0.0187; all three 0.0009. Swapping the background or emission changes nothing. Our sky reflection is too bright: mean luminance over the reference's at golden 2.35x, arcade 4.5x, atrium 1.83x, plants 2.25x (floor 0.99x and default 1.07x, which see open sky). Our diffuse is too bright too, but less: golden 1.15x, arcade 1.52x, atrium 1.34x, plants 1.43x.

| Rank | Gap | Mean of six, before then after (EV15; auto) | Ceiling for the term | GPU cost at 2560x1440, golden (Vulkan; DX12) | Gain per ms (EV15; auto) |
|---|---|---|---|---|---|
| 1 | **Sky reflection occlusion**: the probe ratio is taken along the normal, but the reflection goes elsewhere | 0.0650 to 0.0561; 0.2751 to 0.2408 (4.0's prototype) | perfect specular 0.0396; 0.1866 | +0.092; +0.074 (main pass) | 0.107; 0.41 |
| 2 | **Small-scale occlusion** below the probe spacing: creases, contact, plant pots, curtain folds | 0.0561 to 0.0469; 0.2408 to 0.2190 (GTAO half resolution, on top of rank 1) | perfect diffuse after rank 1 and 2: 0.0304; 0.1382 | +0.337; +0.338 (1 slice x 8 steps, with the prepass split) | 0.027; 0.065 |
| 3 | **Diffuse still too bright where plants and arcades are**, after ranks 1 and 2 (golden 1.06x, arcade 1.22x, atrium 1.16x, plants 1.24x) | cause not found. Probes 0.05 apart instead of 0.1: 0.0469 to 0.0445; 0.2190 to 0.2083, but the plants pose does not improve (0.0697 to 0.0727; 0.3007 to 0.3005) and the bake takes 11.3 s | perfect diffuse 0.0304; 0.1382 (0.0165; 0.081 left) | unknown | unknown |
| 4 | **Glossy reflections of the scene** (SSR, on roughness under 0.6, on top of ranks 1 and 2) | 0.0469 to 0.0439; 0.2190 to 0.2121 (CPU estimate) | perfect specular on those pixels: 0.0399; 0.1970 | not measured (estimate 0.2 to 0.4) | about 0.01; 0.02 (estimated cost) |
| 5 | **Sun shadows** (penumbra, resolution, contact), on top of ranks 1 and 2 | not prototyped this phase | perfect sun: 0.0400; 0.2128 (0.0069; 0.0062 left) | PCSS +0.19 (phase 3) | at most 0.036; 0.033 |
| 6 | **Anti-aliasing** | 640x360: 0.0650 to 0.0631; 0.2751 to 0.2733 (TAA alone). 2560x1440 against our own 2x2 supersampling: golden 0.0319 to 0.0288, atrium 0.0392 to 0.0356, plants 0.0332 to 0.0320 | supersampled: 0 | +0.24; +0.25 (resolve and mip bias) | 0.008; 0.008 (reference); motion below |
| n/a | **Bloom** | not scorable: the reference has no lens | n/a | +0.189; +0.219 | n/a |

What the table says:

- **Rank 1 is cheap and large.** It needs no new pass: the shader already computes the DDGI weights of the 8 probes around each point; it fetches each probe's irradiance a second time, at the reflection direction, and divides by the open sky's irradiance there. The diffuse lookup is unchanged. A second full DDGI lookup along the reflection (mode 4 in the prototype, with its own weights) scores 0.0548 and 0.2400, almost the same, for +0.37 ms, four times the cost.
- **GTAO is worth it on top of the probes, at half resolution.** With rank 1 in place it is the next biggest gain. Full resolution scores identically (0.0491 and 0.2236 at radius 0.05) for 3.5 times the cost. Its specular occlusion part matters: without it GTAO alone scores 0.0602 and 0.2659 instead of 0.0572 and 0.2573.
- **SSR is small on Sponza.** Only 4% (default) to 20% (atrium) of the pixels have roughness under 0.6, and a perfect specular term on those pixels removes only 0.0070 and 0.0220. The CPU estimate gets 43% and 31% of that.
- **Shadows still rank low**, as in phase 3. The perfect-sun ceiling is 0.0069 and 0.0062 after ranks 1 and 2.
- **Rank 3 is a real gap without a technique.** After ranks 1 and 2, a perfect diffuse term would still remove 0.0165 and 0.081, the largest ceiling left. Phase 3 saw the same bias at the plants pose and found it does not go away with more probe rays. It does not go away with denser probes either: at 0.05 spacing the golden, floor and atrium poses improve by 0.003 to 0.007 (EV15) and 0.02 to 0.03 (auto-exposed), but the arcade gets worse auto-exposed (0.280 to 0.291), the plants pose gets slightly worse at EV15 and stays the same auto-exposed, and the bake takes 11.3 s against the operator's 2.5 s of load time (phase 3 decision 5). It is listed in [What this plan does not prove yet](#what-this-plan-does-not-prove-yet) as an investigation, not a PR.

## Techniques and their sources

- **Specular occlusion from probes along the reflection.** Lagarde and de Rousiers 2014, "Moving Frostbite to PBR", section 4.9.4 (normalise reflections by diffuse light), evaluated in the reflection direction rather than along the normal, with the probes' visibility weights shared between the two lookups. The horizon fade `clamp(1 + 1.3 dot(r, n_geometric), 0, 1)²` is Russell 2014, "Horizon Occlusion for Normal Mapped Reflections" (Marmoset), with its fade factor of 1.3; Filament uses the same term with a factor of 1.
- **GTAO.** Jimenez, Wu, Pesce and Jarabo 2016, "Practical Real-Time Strategies for Accurate Indirect Occlusion": horizon search per slice, cosine-weighted visibility, the multi-bounce fit `max(ao, ((ao a + b) ao + c) ao)` with albedo-dependent `a`, `b`, `c`, and specular occlusion from AO by Lagarde's `clamp((n·v + ao)^exp2(-16 roughness - 1) - 1 + ao, 0, 1)`. Intel's XeGTAO for the half-resolution layout and the depth-aware blur.
- **TAA.** Karis 2014, "High Quality Temporal Supersampling" (SIGGRAPH Advances): Halton(2, 3) jitter, reprojection, YCoCg neighbourhood clipping. Salvi 2016 for variance clipping; Jimenez 2016 ("Filmic SMAA", SIGGRAPH Advances) for the 5-tap Catmull-Rom history sample; Pedersen 2016 (INSIDE) for luminance weighting.
- **Bloom.** Jimenez 2014, "Next Generation Post Processing in Call of Duty: Advanced Warfare" (SIGGRAPH Advances): 13-tap downsample, 3x3 tent upsample, energy-conserving mix.
- **SSR (estimate only).** McGuire and Mara 2014, "Efficient GPU Screen-Space Ray Tracing" (JCGT 3(4)).
- **UE5's default look.** The values quoted below come from UE 5.4's console variable defaults (`r.AntiAliasingMethod`, `r.Bloom.*`, `r.AmbientOcclusion.*`, `r.SSR.*`, `r.MotionBlur.*`, `r.LocalExposure.*`) as listed by the community cvar reference built from engine source; those marked "unsourced" were not found there.

## Prototype results

Throwaway code only, in a git worktree of trunk at `C:/Users/obb12/AppData/Local/Temp/claude/s/684985851572/scratchpad/p4plan/wt/` (detached at `a0370d1`): `src/p4.rs` and `src/p4_post.wgsl` add GTAO, TAA and bloom behind `P4_*` environment variables, `src/shader.wgsl` adds the specular variants and per-term weights, `src/renderer.rs` splits the depth prepass into its own pass when GTAO is on, and `src/capture.rs` draws several frames and pan sequences. Nothing was added to `src/` of the repository.

### Specular occlusion

Mean of six, EV15 and auto-exposed:

| Variant | Score | Main pass (Vulkan; DX12) |
|---|---|---|
| today: probe ratio along the normal | 0.0650; 0.2751 | 0.633; 0.659 |
| ratio clamped at 1 | 0.0649; 0.2750 | |
| horizon fade only | 0.0628; 0.2721 | |
| second full DDGI lookup along the reflection | 0.0564; 0.2427 | |
| the same plus horizon fade | 0.0548; 0.2400 | +0.37; +0.37 |
| full lookup along Lagarde's dominant direction, without and with horizon | 0.0605 and 0.0587; 0.2576 and 0.2546 | |
| **shared DDGI weights, irradiance along the reflection, plus horizon fade (the pick)** | **0.0561; 0.2408** | **+0.092; +0.074** |
| shared weights along the dominant direction, plus horizon | 0.0596; 0.2561 | |

Per pose, the pick: golden 0.0602 and 0.2751, default 0.0092 and 0.0097, arcade 0.0050 and 0.2822, floor 0.0810 and 0.2153, atrium 0.0947 and 0.3234, plants 0.0865 and 0.3393. Every pose improves at both exposures except the floor pose auto-exposed (0.2146 to 0.2153, well within the reference's noise). The dominant direction (Lagarde's bent-toward-normal reflection for rough surfaces) scores worse than the plain reflection here; the prefiltered cube is already sampled along the plain reflection, so the occlusion matches it.

### GTAO

GPU prototype: normals reconstructed from depth, `S` slices of 8 steps each per pixel with a per-pixel rotation and offset, radius in scene units, a 5x5 depth-aware blur, read by the main pass at the nearest half-resolution texel. AO scales the diffuse sky term through the multi-bounce fit and the sky reflection through the specular occlusion formula; the sun and emission are untouched. Mean of six, EV15 and auto-exposed:

| Variant | Score |
|---|---|
| GTAO alone, full resolution, radius 0.05 | 0.0572; 0.2573 |
| the same, half resolution | 0.0572; 0.2573 |
| the same, without specular occlusion | 0.0602; 0.2659 |
| GTAO alone, full resolution, radius 0.15 | 0.0534; 0.2489 |
| with 4.0, half resolution, radius 0.05 | 0.0491; 0.2236 |
| with 4.0, half resolution, radius 0.10, 2 slices x 8 steps | 0.0469; 0.2190 |
| the same, 2 slices x 6 steps | 0.0474; 0.2205 |
| **the same, 1 slice x 8 steps (the pick)** | **0.0469; 0.2190** |
| the same, 2 slices x 4 steps, or 1 slice x 4 steps | 0.0484; 0.2232 |
| the same, 3 slices x 3 steps | 0.0493; 0.2255 |

The CPU upper bound from phase 3's GTAO maps (8 slices x 12 steps, radius 0.05) with 4.0 scores 0.0469 and 0.2155, so the GPU version at half resolution loses almost nothing to it. Per pose, 4.0 plus GTAO at radius 0.10: golden 0.0502 and 0.2483, default 0.0090 and 0.0095, arcade 0.0037 and 0.2797, floor 0.0702 and 0.1911, atrium 0.0787 and 0.2850, plants 0.0697 and 0.3007.

Cost at the golden pose, 2560x1440, release, 5 alternating runs with the heater, medians of the run medians in ms. "Net" is the change in the sum of the pass medians against the same exe with GTAO off (Vulkan 0.828, DX12 0.868); it includes the depth prepass in its own pass (0.063 to 0.065) and the main pass getting 0.022 to 0.024 ms faster, because the prepass is no longer part of it. Radius 0.10 unless the row says otherwise; the two radius rows come from a second session of 5 alternating runs, in which radius 0.10 read +0.339 and +0.338:

| Setting | GTAO pass, Vulkan; DX12 | Net, Vulkan; DX12 | Score (mean of six, with 4.0) |
|---|---|---|---|
| 1 slice x 4 steps | 0.206; 0.212 | +0.248; +0.252 | 0.0484; 0.2232 |
| 2 slices x 4 steps | 0.261; 0.265 | +0.304; +0.306 | 0.0484; 0.2232 |
| 3 slices x 3 steps | 0.280; 0.285 | +0.324; +0.327 | 0.0493; 0.2255 |
| **1 slice x 8 steps, radius 0.10 (the pick)** | **0.294; 0.297** | **+0.337; +0.338** | **0.0469; 0.2190** |
| 2 slices x 6 steps | 0.328; 0.330 | +0.372; +0.371 | 0.0474; 0.2205 |
| 2 slices x 8 steps | 0.393; 0.395 | +0.437; +0.435 | 0.0469; 0.2190 |
| 2 slices x 8 steps, no blur | 0.303; 0.303 | +0.346; +0.344 | not scored |
| 1 slice x 8 steps, radius 0.15 | 0.363; 0.363 | +0.405; +0.403 | 0.0459; 0.2174 |
| 1 slice x 8 steps, radius 0.20 | 0.416; 0.413 | +0.458; +0.453 | 0.0453; 0.2167 |
| 2 slices x 8 steps, full resolution | 1.48; 1.45 | about +1.53 | 0.0491; 0.2236 at radius 0.05, as half |

One slice of 8 steps scores the same as two (probably because the 5x5 blur already averages 25 differently rotated slices), so it is the pick: 0.0092 and 0.0218 for 0.34 ms. One slice of 4 steps keeps 84% and 81% of that gain for 0.25 ms, a fallback if the phase runs short. A larger radius reads depth farther away, which costs more: 0.15 and 0.20 gain another 0.0010 and 0.0016, then 0.0006 and 0.0007, for 0.066 and 0.053 ms each, less per millisecond than radius 0.10 itself, so 0.10 stays (4.1 may retune it). The blur costs 0.09 ms of the pass; once 4.2's TAA exists, a slice rotation that changes every frame may let TAA do that averaging instead (not measured).

### SSR (CPU estimate)

A CPU ray march over our own G-buffer (world position, normal and roughness captured from the prototype at 2560x1440): 48 steps growing by 1.12x up to 1.5 units, thickness `0.03 + 0.05 t`, fading at screen edges and with roughness, the mirror ray only. Where it hits, the reference-free estimate replaces our sky reflection with our own lit frame at the hit, times the same specular weight. Glossy pixels (roughness under 0.6) are 4% (default) to 20% (atrium) of the frame; the march hits on 16% (default) to 63% (floor) of them. On top of 4.0 and GTAO, mean of six: 0.0469 to 0.0439 and 0.2190 to 0.2121. Per pose: golden 0.0464 and 0.2367, default 0.0087 and 0.0092, arcade 0.0037 and 0.2767, floor 0.0699 and 0.1882, atrium 0.0699 and 0.2722, plants 0.0648 and 0.2898. Limiting it to roughness under 0.4 scores slightly worse at most poses. The ceiling (a perfect specular term on the same glossy pixels) is 0.0399 and 0.1970. The GPU cost was not measured; 0.2 to 0.4 ms is a guess (a half-resolution march of 48 steps), not a measurement.

### Anti-aliasing: still image

GPU prototype TAA: Halton(2, 3) jitter over 8 frames, reprojection of each pixel from depth with last frame's view-projection matrix (the scene is static, so no velocity buffer), history read with a 5-tap Catmull-Rom filter, YCoCg variance clipping (gamma 1), luminance weighting, blend factor 0.1, after 32 frames at one pose. Mean FLIP at 2560x1440 against our own 2x2 supersampled frame (rendered at 5120x2880, boxed down on the CPU, tone mapped with the CPU AgX at our metered EV100):

| Pose | native | native, mip bias -0.5 | TAA | TAA, bias -0.5 | TAA, bias -1 |
|---|---|---|---|---|---|
| golden | 0.0319 | 0.0296 | 0.0332 | 0.0302 | **0.0288** |
| atrium | 0.0392 | 0.0363 | 0.0407 | 0.0372 | **0.0356** |
| plants | 0.0332 | **0.0315** | 0.0350 | 0.0328 | 0.0320 |

- TAA without a mip bias is softer than no AA and scores worse.
- Most of TAA's still-image gain comes from the sharper textures that the jitter makes safe: a mip bias of -0.5 without TAA gets 70% to 140% of it. A bias without TAA shimmers in motion, so it is not offered alone.
- Specular anti-aliasing (Kaplanyan and Hoffman 2016, roughness widened by the normal's screen-space change) made the golden pose worse: 0.0416 alone and 0.0436 with TAA. Dropped.

### Anti-aliasing: motion

A 24-frame camera pan at the golden and plants poses; frames 8 to 23 are scored (TAA has warmed up). "Error" is mean FLIP of each frame against the supersampled frame of the same camera; "flicker" is mean FLIP between consecutive frames. A good TAA lowers error and brings flicker down toward the supersampled sequence's own flicker (which is real content moving), but not far below it (that would be smearing).

| Pan | Method | Error | Flicker |
|---|---|---|---|
| golden, slow (yaw 0.01 degrees per frame, about 0.35 pixels) | supersampled | 0 | 0.0398 |
| | native | 0.0319 | 0.0417 |
| | TAA | 0.0344 | 0.0362 |
| | TAA, bias -1 | 0.0298 | 0.0367 |
| golden, fast (0.1 degrees per frame, about 3.5 pixels) | supersampled | 0 | 0.1671 |
| | native | 0.0320 | 0.1670 |
| | TAA | 0.0346 | 0.1638 |
| | TAA, bias -1 | 0.0299 | 0.1646 |
| plants, slow | supersampled | 0 | 0.0437 |
| | native | 0.0333 | 0.0455 |
| | TAA | 0.0365 | 0.0407 |
| | TAA, bias -1 | 0.0332 | 0.0410 |

- In a slow pan, native frames flicker 5% (golden) and 4% (plants) more than the supersampled sequence: that is the crawling of edges and sub-pixel detail. TAA with bias -1 brings flicker 8% and 6% below the supersampled sequence, a little smoothing, and keeps the error at or below native.
- In a fast pan, flicker is dominated by real content moving and all methods are within 2%.
- These pans only turn the camera. A sideways move, which uncovers surfaces behind columns (disocclusion), and ghosting behind thin objects were not measured; 4.2 adds them.

### Bloom

GPU prototype: the HDR frame is halved, then 6 levels of 13-tap downsampling and tent upsampling, and composited as `mix(scene, bloom, k)`, which keeps the frame's total light. Whole-image HDR mean at the golden pose: 0.39426 without bloom, 0.39411, 0.39410 and 0.39407 at `k` 0.02, 0.04 and 0.08 (within 0.05%; the arcade pose likewise). Images for the operator: `bloom/golden.k{0,0.02,0.04,0.08}.png` and `bloom/arcade.k*.png`. At 0.08 the sunlit floor patch and the brightest walls glow visibly into the shade around them; at 0.02 the glow is hard to see without the image beside it. Cost 0.189 ms (Vulkan) and 0.219 ms (DX12).

For comparison, UE5's default ("Standard") bloom adds light instead of mixing it (intensity 0.675, threshold -1 so every pixel contributes, size scale 4, six Gaussian levels whose first has size 0.3 and tint 0.3465; the other five tints are unsourced). It is not energy-conserving, so its amount does not map onto `k` without matching the two in images.

### Upscaling and sharpening

Not prototyped. At about 1.75 ms for the whole frame at native 2560x1440 there is nothing for an upscaler to buy, and FSR or DLSS would add code or a DLL (DLSS is a DLL, which the operator's "nothing to install" rule forbids). A sharpening pass is taste; with a mip bias of -1, TAA already scores sharper than native against supersampling. Both can come back when a heavier scene makes native resolution too slow.

## Phase budget

Release builds, golden pose, 2560x1440, heater on, 5 alternating runs, medians of the run medians. The bench's `gpu frame` is wrong for prototype builds that add passes (it finds the frame's last timestamp by pass index), so the "frame" column is trunk's frame plus the change in the sum of the pass medians.

| Step | Vulkan: adds, frame | DX12: adds, frame |
|---|---|---|
| trunk | 0.866 | 0.885 |
| 4.0 spec occlusion (main pass) | +0.092, 0.958 | +0.074, 0.959 |
| 4.1 GTAO, 1 slice x 8 steps (prepass pass 0.065 and 0.063, GTAO 0.294 and 0.297, main pass -0.022 and -0.023) | +0.337, 1.295 | +0.338, 1.297 |
| 4.2 TAA (resolve 0.187 and 0.188, main pass +0.051 and +0.058 for the mip bias) | +0.24, 1.53 | +0.25, 1.55 |
| 4.3 bloom (with the cap of 256; 0.19 and 0.22 without it) | +0.21, 1.74 | +0.24, 1.79 |
| all four in one build, measured with GTAO at 2 slices x 8 steps | +0.955, 1.82 | +0.979, 1.86 |

The measured build with all four (pass sums 1.785 and 1.848 ms against trunk's 0.830 and 0.870) matches the sum of the steps with GTAO at 2 slices (0.96 and 0.98 ms) within 0.01 ms, so the steps add up as measured. The phase budget asked for in question 6 is 2.5 ms, which leaves about 0.75 ms for what the PRs find (for example a wider TAA neighbourhood or a better AO upsample). Each PR's perf box has its own limit, below.

## 4.0 `spec-occlusion`: occlude sky reflections along the reflection

Why: the largest gap per millisecond in the phase. In the prototype it takes the mean of six from 0.0650 to 0.0561 (EV15) and from 0.2751 to 0.2408 (auto-exposed) for 0.07 to 0.09 ms.

- [x] Depends on: trunk (phase 3 done). Branch `engine/p4.0-spec-occlusion` from `engine/phase4` (`8ded639`).
- [x] Files: `src/shader.wgsl`, `src/probes.rs` (the CPU copy of `probe_irradiance` and its tests), `tests/golden/`. Also `CLAUDE.md` and `docs/CHANGELOG.md`.
- [x] Change: built as described, ported from the prototype's variant `spec8` without its switches.
  - **One lookup, two directions.** There is still one `probe_irradiance`; it now takes the second direction `d` and returns a `ProbeLight` with `normal` and `along`. The weights are computed once, from the point and the normal, and each probe's irradiance is read at `probe_oct(n)` and at `probe_oct(d)`. `--probes-debug` asks for `d = n` and keeps `normal`.
  - **The reflection scale** is `clamp(E(r) / sky_irradiance(r), 0, 4)` per channel, 0 where the open sky gives no light, times the **horizon fade** `horizon_fade(r, n_geometric) = clamp(1 + 1.3 dot(r, n_geometric), 0, 1)²`, a new function.
  - **`--probes off` is byte for byte trunk's** (the change is inside the `probes.mode != 0` branch), and so is **`--probes-debug`**: release captures of trunk and of this PR are identical (`cmp`) on Vulkan and DX12, for Sponza at the golden pose (1280x720) and the teapot (800x600) with `--probes off`, and for Sponza with `--probes-debug`.
- [x] Result you see: as planned (review images below). The arcade floor and walls and the vaults reflect less sky, most at the arcade, golden, atrium and plants poses; the default view, which sees open sky, does not change (FLIP against the reference moves by 0.0001). With less glow in the frame the auto exposure meters a little brighter inside: EV100 9.88 to 9.72 at the golden pose, 5.54 to 5.21 at the arcade.
- [x] Unit: met. 170 renderer tests (169 before) and 27 `imgcheck` tests pass; `cargo clippy --all-targets` and `cargo fmt --check` are clean.
  - The 3.2 GPU test now runs the shader's two-direction `probe_irradiance` and the CPU copy on 4096 random points, normals, view directions and second directions, and takes the worse of the two directions' errors: plain median 3.3e-4 and p99 1.2e-3 of the peak, DDGI median 4.2e-4 and p99 8.5e-3 (limits 1e-3 and 2%). It also checks the shader's `horizon_fade` against a CPU copy within 1e-5. Reading the second irradiance at `n` instead of `d` in the shader makes the test fail (plain p99 1.50).
  - Probes in a uniform sky give the sky's irradiance along the normal and along a second random direction, so a reflection scale of 1, within 2e-3 at 500 points in both modes.
  - New `the_horizon_fade_closes_below_the_surface`, on the GPU: 1 for `r` along the geometric normal and in the surface's plane, 0.1225 at `dot = -0.5`, 0 at `dot = -1/1.3 - 0.001`, -0.9 and -1. A fade factor of 1.0 instead of 1.3 in the shader makes it fail.
- [x] Live, reference: met. `verify.ps1 reference` on trunk (`8ded639`) and on this PR, same cached reference, the trunk scores passed as `-BaseScores` (no pose fails). Mean FLIP, EV15 and auto-exposed:

  | Pose | Vulkan trunk | Vulkan 4.0 | DX12 trunk | DX12 4.0 |
  |---|---|---|---|---|
  | golden | 0.0775; 0.3095 | 0.0601; 0.2706 | 0.0778; 0.3096 | 0.0602; 0.2703 |
  | default | 0.0123; 0.0132 | 0.0122; 0.0131 | 0.0122; 0.0130 | 0.0120; 0.0129 |
  | arcade | 0.0057; 0.3403 | 0.0051; 0.2813 | 0.0057; 0.3402 | 0.0052; 0.2811 |
  | floor | 0.0820; 0.2149 | 0.0824; 0.2183 | 0.0819; 0.2143 | 0.0822; 0.2174 |
  | atrium | 0.1010; 0.3629 | 0.0886; 0.3143 | 0.1034; 0.3629 | 0.0908; 0.3141 |
  | plants | 0.0969; 0.3814 | 0.0846; 0.3317 | 0.0984; 0.3813 | 0.0857; 0.3307 |
  | **mean of six** | **0.0626; 0.2704** | **0.0555; 0.2382** | **0.0632; 0.2702** | **0.0560; 0.2378** |

  - The mean of six improves by **0.0071 and 0.0322** on Vulkan and 0.0072 and 0.0325 on DX12 (limits 0.006 and 0.025; prototype 0.0089 and 0.0343 against the component reference).
  - The only pose that gets worse is the floor: +0.0004 and +0.0034 on Vulkan (limit 0.015), as in the prototype (+0.0007 auto-exposed). It looks down at sunlit tiles that see the open sky.
  - DX12 is within 0.0022 of Vulkan (atrium EV15).
  - Our own auto exposure against the auto-exposed reference (`own`) improves too: mean of six 0.2446 to 0.2321 on Vulkan.
- [x] Live, furnace and shadow: met. `verify.ps1 furnace`: 1.0000 for all 12 spheres on Vulkan and DX12, as on trunk (trunk's capture differs in a few bytes but measures the same). `verify.ps1 shadow`: 0.3679 and 1.0000 on Vulkan, 0.3678 and 0.9998 on DX12, the same as 3.3.
- [x] Live, goldens: met. Both recaptured with the release exe on Vulkan (Sponza EV100 9.72, teapot 14.55). A second capture of each is byte-identical, and trunk's release exe gives the old goldens back byte for byte, so release and debug captures agree. Against the old goldens: Sponza mean FLIP 0.138 (most of it the 0.16 EV brighter exposure), teapot 0.0025. DX12 against the new goldens: teapot 3e-5, Sponza 0.0151 (3.3: 0.0139). `--probes off` captures are byte-identical to trunk's (see Change).
- [x] Perf: met. Release, golden pose, 2560x1440, `--bench 600` with the heater, trunk's exe and this PR's alternated, 5 runs each per backend, medians of the run medians in ms (range in brackets):

  | Backend | Build | GPU frame | shadow | main | exposure | tonemap |
  |---|---|---|---|---|---|---|
  | Vulkan | trunk | 0.8602 (0.8407 to 0.8622) | 0.1352 | 0.6277 (0.6134 to 0.6308) | 0.0268 | 0.0338 |
  | Vulkan | 4.0 | 0.9523 (0.9370 to 0.9585) | 0.1352 | 0.7219 (0.7086 to 0.7260) | 0.0269 | 0.0338 |
  | DX12 | trunk | 0.8745 (0.8632 to 0.8796) | 0.1331 | 0.6564 (0.6461 to 0.6584) | 0.0399 | 0.0369 |
  | DX12 | 4.0 | 0.9513 (0.9400 to 0.9523) | 0.1331 | 0.7322 (0.7219 to 0.7332) | 0.0399 | 0.0369 |

  The main pass grows by **0.094 ms on Vulkan and 0.076 ms on DX12** (limit 0.12; prototype 0.092 and 0.074). Paired run by run the change is 0.0931 to 0.0952 and 0.0748 to 0.0758, so the spread is small. The cost is the 8 extra bilinear reads of the irradiance atlas per pixel and one more SH9 evaluation; nothing else in the frame moves. The whole frame is 0.95 ms on both backends, 38% of the phase budget of 2.5 ms. The release exe grew by 1,536 bytes to 33,367,552.
- [x] Review (operator, 2026-12-28: approved after flying through the window): you look at the six poses, before and after, at EV15 and auto-exposed, next to the reference. Images: `scratchpad/p40/review/` (`index.txt` lists them: one sheet per pose with the reference, before and after in both exposures, the single images, and 1280x720 captures with our own auto exposure).


## 4.1 `gtao`: ambient occlusion below the probe spacing

Why: the next gap after 4.0. In the prototype it takes the mean of six from 0.0561 to 0.0469 (EV15) and from 0.2408 to 0.2190 (auto-exposed) for 0.34 ms.

- [x] Depends on: 4.0. Branch `engine/p4.1-gtao` from `engine/phase4` (`ff134d1`).
- [x] Files: new `src/gtao.rs` and `src/gtao.wgsl`, `src/renderer.rs`, `src/shader.wgsl`, `src/main.rs` (`--ao on|off`, the O key), `src/capture.rs`, `src/timing.rs` (the frame time with more passes), `tests/golden/`, `.claude/skills/verify-renderer/` (the shadow check passes `--ao off`). Also `CLAUDE.md` and `docs/CHANGELOG.md`.
- [x] Change: built as described, ported from the prototype's variant `s8_gh10_1x8` without its switches, with these differences:
  - **Depth first.** The prepass is a render pass of its own (`prepass`, depth only: the pipeline has no fragment shader and no colour target) and the depth texture has `TEXTURE_BINDING`. It runs with `--ao off` too, so the frame has the same passes either way.
  - **Textures.** The raw AO is `R32Float` and the blurred AO `Rg32Float` (AO and the distance from the camera plane, which the upsample needs), not `R8Unorm`: wgpu 30 does not allow `R8Unorm` (or `Rg16Float`) as a storage texture without an extra feature. The pass reads the `Depth32Float` view as an unfilterable float texture.
  - **Three biases of the prototype fixed**, each found by the unit test's flat plane: (1) samples land on whole pixels, a little off the slice plane, and on surfaces seen at a grazing angle that alone raised the horizon (a flat floor read 0.962 near its exact integral); each sample now slides along the tangent plane back into the slice plane. (2) Slices are even on screen, not around an off-centre view direction (a flat floor read 0.976 with no samples at all); each slice is now weighted by the angle around the view direction it covers. (3) XeGTAO's fast `acos` (up to 0.009 rad off) is replaced by `acos`. Also: the normal at the screen's edge takes the neighbour that is not the pixel itself (it was NaN), and the noise no longer changes with the frame (no TAA yet, so it would flicker).
  - **Upsample: depth-aware 2x2, kept** (see Perf and Review): bilinear weights times a weight that is 0 at a 5% distance gap, and the texel nearest in distance where all four drop out (masked leaves, which the prepass does not draw). Written with `vec4`s it costs 0.022 ms on Vulkan and 0.021 ms on DX12 over the nearest texel (limit 0.03); the first version, a loop over the four texels, cost 0.06 ms, and packing the AO into two half floats did not help.
  - **Applied** to the diffuse sky light (multi-bounce fit with the base colour) and the sky reflection (Lagarde's specular occlusion) after the probe branch; the sun and emission are not touched.
  - **`--ao off` is byte for byte 4.0's**: release captures of 4.0 (`ff134d1`) and of this PR with `--ao off` are identical (`cmp`) on Vulkan and DX12 for Sponza at the golden pose (1280x720) and the teapot (800x600), for Sponza with `--probes off --exposure-mode manual` (the 2.7 frame), and for `--probes-debug`, which ignores the AO. A first version that scaled the sky terms inside an `if` changed the compiled off path (FLIP up to 0.010); scaling `diffuse_light` and `reflection_scale` keeps it identical.
  - **`--probes off` with AO on**: the AO stays on (the flags are independent), and darkens the unoccluded SH9 sky light; `--probes off --ao off` gives the phase 2 frame. `--reference` does not take `--ao`. In the window, O turns AO on and off and the title shows ` | AO on|off`.
- [x] Result you see: as planned (review images below). Creases where the columns meet the floor, under the plant pots and lamps, in the curtain folds, behind the banners and in the corners of the vaults get darker at every exposure; flat, open floors and walls do not change (the AO image is white there). Our auto exposure meters slightly brighter inside: golden pose EV100 9.72 to 9.53, plants 9.48 to 9.22, default 14.37 unchanged. Known limits: the depth buffer is a height field, so the wall right behind a hanging banner darkens as if the banner were solid to the wall; and masked leaves are not in the prepass, so they take the AO of the texel nearest in distance.
- [x] Unit: met. 176 renderer tests (170 before) and 27 `imgcheck` tests pass; `cargo clippy --all-targets` and `cargo fmt --check` are clean.
  - A CPU copy of `gtao_main` and `gtao_blur`, near its exact integral (64 slices of 64 steps, full resolution, a sharp falloff at radius 0.3), on 512x512 depth buffers seen with a 90 degree field of view: a tilted plane and a floor give 1 within 1e-3 (0.9999994 to 1.0000002); a right-angle corner and a step 0.1 high, at 0.05, 0.1, 0.25 and 0.4 from the wall, match a brute-force, cosine-weighted ray march through the same depth buffer within 0.02 (worst 0.0036; before the three fixes the worst was 0.044, and a flat floor read 0.962).
  - The shader against the CPU copy on the GPU (as 3.2's test does), on a 161x97 depth buffer of a step with sky above it: raw AO median error 1.2e-7, p99 1.0e-4 (max 0.11, where `round` of a step lands on the other pixel); the blur of the GPU's raw AO max error 1.5e-5; the distances within 1e-4.
  - `multi_bounce` and `specular_occlusion` of `shader.wgsl` on the GPU against six hand-computed cases within 1e-5 (for example 0.8979 for visibility 0.5 and albedo 1, 0.500792 for N·V 1, visibility 0.5 and roughness 0.5).
  - New tests for `--ao` parsing and for the frame time spanning all passes (`frame_span`).
- [x] Live, reference: met. `verify.ps1 reference` on this PR with the same cached reference, 4.0's scores (`20261228-000302` and `20261228-001021`) passed as `-BaseScores` (no pose fails). Mean FLIP, EV15 and auto-exposed:

  | Pose | Vulkan 4.0 | Vulkan 4.1 | DX12 4.0 | DX12 4.1 |
  |---|---|---|---|---|
  | golden | 0.0601; 0.2706 | 0.0502; 0.2466 | 0.0602; 0.2703 | 0.0503; 0.2463 |
  | default | 0.0122; 0.0131 | 0.0121; 0.0130 | 0.0120; 0.0129 | 0.0120; 0.0128 |
  | arcade | 0.0051; 0.2813 | 0.0038; 0.2797 | 0.0052; 0.2811 | 0.0038; 0.2795 |
  | floor | 0.0824; 0.2183 | 0.0709; 0.1936 | 0.0822; 0.2174 | 0.0708; 0.1929 |
  | atrium | 0.0886; 0.3143 | 0.0735; 0.2796 | 0.0908; 0.3141 | 0.0756; 0.2794 |
  | plants | 0.0846; 0.3317 | 0.0664; 0.2911 | 0.0857; 0.3307 | 0.0674; 0.2904 |
  | **mean of six** | **0.0555; 0.2382** | **0.0462; 0.2173** | **0.0560; 0.2378** | **0.0467; 0.2169** |

  - The mean of six improves by **0.0093 and 0.0209** on Vulkan and on DX12 (limits 0.006 and 0.015; prototype 0.0092 and 0.0218). Every pose gets better or stays the same.
  - Before the three bias fixes the same build scored 0.0459 and 0.2161 on Vulkan: the biases darkened flat surfaces, which happened to bring the frame a little closer to the reference.
  - Our own auto exposure against the auto-exposed reference (`own`): mean of six 0.2321 to 0.2254 on Vulkan.
- [x] Live, furnace: met with AO on. `verify.ps1 furnace` reads 1.0000 for all 12 spheres on Vulkan and DX12. The AO does darken the spheres' rims where they face each other (the capture differs from 4.0's by mean FLIP 0.0011), but that is outside the inner 80% of each radius that the check measures. `verify.ps1 shadow` (now with `--ao off`): 0.3679 and 1.0000 on Vulkan, 0.3678 and 0.9998 on DX12, as before.
- [x] Live, goldens: met. Both recaptured with the release exe on Vulkan (Sponza EV100 9.53, teapot 14.55). A second capture of each is byte-identical (the noise is fixed per pixel). Against the 4.0 goldens: Sponza mean FLIP 0.113 (the AO and the 0.19 EV brighter exposure), teapot 0.0013. DX12 against the new goldens: Sponza 0.0152, teapot 7e-5. `--ao off` gives the 4.0 goldens back byte for byte (see Change).
- [x] Perf: met. Release, golden pose, 2560x1440, `--bench 600` with the heater, 4.0's exe, this PR's and a throwaway build that reads the nearest AO texel, alternated, 5 runs each per backend, medians of the run medians in ms (range in brackets; one 4.0 Vulkan run dropped its clock, 2.35 ms, which the median leaves out):

  | Backend | Build | GPU frame | shadow | prepass | gtao | main | exposure | tonemap |
  |---|---|---|---|---|---|---|---|---|
  | Vulkan | 4.0 | 0.9564 (0.9339 to 2.3521) | 0.1352 | | | 0.7260 (0.7066 to 1.4300) | 0.0270 | 0.0338 |
  | Vulkan | 4.1 | 1.3404 (1.2964 to 1.3466) | 0.1352 | 0.0614 | 0.2961 (0.2840 to 0.2977) | 0.7332 (0.7117 to 0.7373) | 0.0275 | 0.0338 |
  | Vulkan | 4.1, nearest texel | 1.3169 | 0.1352 | 0.0614 | 0.2954 | 0.7107 | 0.0274 | 0.0338 |
  | DX12 | 4.0 | 0.9533 (0.9370 to 0.9574) | 0.1341 | | | 0.7342 (0.7209 to 0.7373) | 0.0399 | 0.0369 |
  | DX12 | 4.1 | 1.3394 (1.3138 to 1.3425) | 0.1352 | 0.0604 | 0.3031 (0.2970 to 0.3041) | 0.7526 (0.7383 to 0.7537) | 0.0399 | 0.0369 |
  | DX12 | 4.1, nearest texel | 1.3179 | 0.1341 | 0.0604 | 0.3021 | 0.7311 | 0.0399 | 0.0369 |

  Prepass + GTAO + main pass grow by **0.365 ms on Vulkan and 0.382 ms on DX12** (limit 0.42; prototype 0.337 and 0.338); paired run by run 0.349 to 0.368 and 0.374 to 0.384. The GTAO pass is 0.30 ms; moving the prepass out of the main pass makes the main pass 0.015 ms (Vulkan) and 0.003 ms (DX12) cheaper, and the 2x2 upsample adds 0.022 and 0.021 ms back (paired against the nearest texel; limit 0.03). The whole frame is 1.34 ms on both backends, 54% of the phase budget of 2.5 ms. The release exe grew by 27,648 bytes to 33,395,200.
- [x] Review (operator, 2026-12-28: approved after comparing `--ao on` and `--ao off` in the window): you look at the six poses before and after, and the golden pose at 2560x1440 for the half-resolution edges. Images: `scratchpad/p41/review/` (`index.txt` lists them: one sheet per pose with the reference, before and after in both exposures, the single images, 1280x720 captures with our own auto exposure, the golden pose at 2560x1440 before and after and with the nearest texel, two 3x crops of edges, and the AO itself).

## 4.2 `taa`: temporal anti-aliasing

Why: edges and sub-pixel detail crawl when the camera moves, and a console-quality frame does not. The still-image gain is small (0.001 to 0.004 against supersampling at 2560x1440), so this PR is measured mainly in motion. TAA is also what later lets GTAO and any stochastic effect use fewer samples per frame.

- [x] Depends on: 4.1. Branch `engine/p4.2-taa` from `engine/phase4` (`8cc341a`).
- [x] Files: new `src/taa.rs` and `src/taa.wgsl`, `src/renderer.rs` (jitter, previous view-projection, the pass names: `timing.rs` needed no change, the list is in renderer.rs), `src/shader.wgsl` (texture mip bias), `src/exposure.rs` (meters the resolved image), `src/main.rs` (`--aa taa|off`, `--pan`, `--downsample`, `--pan-ages`, the P key), `src/capture.rs` (converged captures, pan sequences, pixel ages), `tools/imgcheck/` (`seq`), `tests/golden/`, `.claude/skills/verify-renderer/` (a `taa` check; the shadow check passes `--aa off`). Also `CLAUDE.md` and `docs/CHANGELOG.md`.
- [x] Change: built as described, ported from the prototype without its switches, with these differences:
  - **Pass order.** shadow, prepass, gtao, main, `taa`, exposure, tonemap. The resolve is an 8x8 compute pass that writes one of two `Rgba16Float` histories; the exposure meter, the tone mapping pass and `--capture-hdr` read the resolved image. With `--aa off` the pass is skipped and the frame is 4.1's.
  - **History colour follows the exposure.** Auto exposure pre-exposes every frame, so the history is scaled by this frame's exposure over last frame's before it is clipped.
  - **Disocclusion (new; the prototype only turned the camera).** On the sideways walk past the arcade columns (below), the first port scored 0.0354 against native's 0.0310: surfaces the columns uncovered inherited the column's colour through the clip box, and pixels 8 frames after they came into view still scored 0.0396 against native's 0.0261. Three changes, each measured on the walk:
    - **Depth rejection.** The pass stores each pixel's distance from the camera plane (`R32Float`, two textures in turn). A pixel drops its history when all 3x3 last-frame pixels around its reprojected position were more than 5% nearer (`UNCOVERED_RATIO`); sky drops it where none of them was sky. 3x3, not the 2x2 a bilinear read touches: with the jitter an edge pixel sees the far side in one frame and the near side in the next, and with 2x2 it dropped its history there, which cut the golden still gain from 0.0031 to 0.0018 (below the limit). Alone: walk 0.0344.
    - **Frame count.** The history's alpha counts the frames it holds (up to 255), and the new frame's share is at least `1 / (count + 1)`, so a pixel that just lost its history averages the next frames equally instead of starting from one noisy frame at 90%. With the rejection: 0.0340.
    - **Motion blend.** The new frame's share grows by `MOTION_BLEND` 0.01 per pixel the history moved, up to `MAX_BLEND` 0.3: every resample of a moving history blurs it. Walk with 0, 0.005, 0.01, 0.02 and 0.03 per pixel: 0.0340, 0.0320, 0.0314, 0.0316, 0.0316; the cap at 0.2, 0.3 and 0.5 on a walk three times faster: 0.0320, 0.0305, 0.0316.
  - **Captures:** with TAA, `--capture` settles the exposure, draws 31 frames at the pose and then the saved one. Two captures are byte-identical (PNG and HDR, golden pose, EV100 9.54). `--bench` times the frames as they come.
  - **Pan sequences:** `--pan N,yaw,side` with `--capture seq.png` draws `N` frames from the `--camera` pose, turning by `yaw` degrees and moving `side` scene units to the right per frame (after converging at the start pose), and saves `seq_000.png` onward, tone mapped on the CPU from the HDR image; `--downsample D` box-filters each frame (5120x2880 with `--downsample 2` is the supersampled sequence); `--pan-ages` saves each pixel's age as `seq_<iii>.age.png` (from the native depth: 0 where all the last frame's pixels a bilinear read touches were 5% nearer). `imgcheck seq <reference> <test> <first> <last> [--ages <prefix>]` prints the mean error per frame against the reference, the flicker (each frame against the next) of both, and with ages the error in 16 age bins plus the rest.
  - **`--aa off`:** release captures of 4.1 (`8cc341a`) and of this PR with `--aa off` are identical (`cmp`) on Vulkan and DX12 for Sponza at the golden pose (1280x720), the teapot (800x600), Sponza with `--probes off --exposure-mode manual`, with `--ao off`, and with `--probes-debug`. The mip bias is a uniform (`frame.mip_bias`, 0 with `--aa off`), and `textureSampleBias` with 0 draws the same frame as `textureSample`.
  - **Window:** the P key turns TAA on and off and prints `Anti-aliasing: taa|off`, the title ends with ` | AA taa|off`, and the history resets on resize, on settling the exposure and when TAA is turned on. Not driven live: this PR's rules were offscreen only, so the operator's fly-through is the check.
  - **GTAO noise stays fixed per pixel.** Rotating it per frame under TAA (with GTAO's blur) scored within noise, measured on the first port: reference scores 0.0003 or less apart at every pose, slow-pan error 0.0338 against 0.0346 and flicker 0.0362 against 0.0359. Rotating it and dropping the blur (0.09 ms cheaper) improved the reference means (EV15 0.0444 to 0.0436, auto-exposed 0.2162 to 0.2140) but made the slow pan's error 0.0426, worse than native's 0.0379. Kept as 4.1 built it.
- [x] Result you see: still frames have smooth edges on columns, spears and chains, and the textures are a little sharper than before but softer than the supersampled frame (review crops). In motion the slow pans crawl less (flicker below native's); fast pans look as they do today. Thin objects in front of a moving background (the lamp chain and the plant on the walk) stay readable, a little softer than supersampled; without the rejection they smeared.
- [x] Unit: met, except the reprojection tolerance. 185 renderer tests (176 before) and 29 `imgcheck` tests pass; `cargo clippy --all-targets` and `cargo fmt --check` are clean.
  - The Halton points against the known fractions; the jitter matrix moves a projected point by the offset.
  - Reprojection of random world points and sky directions between two cameras: worst 0.0023 pixels at 2560x1440, **above the planned 1e-3**: f32 rounding of the matrices and the depth, so the test allows 0.01 pixels. Inferred harmless: the GPU's bilinear weights have 8 fraction bits, a step of 0.004 pixels.
  - The YCoCg round trip and the clip (a colour inside the box stays, one outside moves toward the centre onto the box).
  - The blend of 8 jittered values of equal luminance converges to their mean.
  - The shader against a CPU copy of the whole resolve on the GPU: 12 frames of random half-float images, a camera that moves and turns, an exposure change each frame, and a column in front of the wall on every second frame: relative error median 0.0007, p99 0.0032 (worst 0.0086, from the GPU's 8-bit bilinear weights); 1966 of 10560 pixels dropped their history, and the frame counts match.
  - Pixel ages restart behind a column that moved away and for sky where a wall was; `--aa`, `--pan`, `--downsample` and `--pan-ages` parsing; `imgcheck seq` with and without ages.
- [x] Live, still: met. `verify.ps1 taa`, mean FLIP against our own 2x2 supersampled frame at 2560x1440:

  | Pose | EV100 | native | TAA | gain (limit) |
  |---|---|---|---|---|
  | golden | 9.52 | 0.0378 | 0.0348 | **0.0031** (0.002) |
  | atrium | 9.56 | 0.0473 | 0.0431 | **0.0041** (0.002) |
  | plants | 9.21 | 0.0403 | 0.0374 | **0.0030** (0.001) |

  Vulkan run `20261228-112949-taa-vulkan`. DX12 (`20261228-114147-taa-dx12`): native 0.0373, 0.0465, 0.0395 and TAA 0.0352, 0.0438, 0.0377, gains **0.0021, 0.0027 and 0.0019**: passes, with little margin at the golden pose. DX12's native frames score 0.0006 to 0.0008 closer to its own supersampled frame than Vulkan's, and its TAA frames 0.0003 to 0.0007 farther; not investigated (prototype: 0.0031, 0.0036, 0.0012).
- [x] Live, motion: met for the planned moves; a faster sideways move (extra) misses. 2560x1440, frames 8 to the last scored, each against the supersampled frame of the same camera (error) and the frame before (flicker); fixed EV100 per path:

  | Path | native error | TAA error | native flicker | TAA flicker | supersampled flicker |
  |---|---|---|---|---|---|
  | golden, slow pan (0.01 degrees per frame, 24 frames) | 0.0379 | **0.0346** | 0.0414 | **0.0359** | 0.0394 |
  | golden, fast pan (0.1 degrees) | 0.0378 | 0.0342 | 0.1662 | 0.1634 | 0.1664 |
  | plants, slow pan | 0.0404 | 0.0367 | 0.0472 | 0.0418 | 0.0451 |
  | plants, fast pan | 0.0408 | 0.0362 | 0.1957 | 0.1925 | 0.1953 |
  | sideways walk past the left arcade (`--camera 0.6,-0.45,0.1,0,0`, 0.002 units per frame, 32 frames, EV100 8.82) | 0.0310 | **0.0316** | 0.2247 | 0.2213 | 0.2241 |
  | sideways run (0.006 units per frame, extra) | 0.0277 | 0.0305 | 0.2681 | 0.2664 | 0.2683 |

  - Error: TAA is better than native on every pan and 0.0005 worse on the walk (limit 0.001). The run misses by 0.0028: at about 5 pixels per frame the history is resampled too often to stay sharp, and the motion blend's cap of 0.3 keeps 70% of it. Not a planned check; a velocity-aware or sharper history filter would be its own change.
  - Slow-pan flicker: 13% below native at the golden pose and 11% at plants, and 91% and 93% of the supersampled sequence's (limit 85%): edges stop crawling without smearing real motion.
  - **Disocclusion, measured.** The native run's pixel ages split the walk's error by how long ago each pixel's surface came into view:

    | Frames since uncovered | 0 | 1 | 2 | 4 | 8 | 12 | 15 | 16+ |
    |---|---|---|---|---|---|---|---|---|
    | native | 0.0391 | 0.0237 | 0.0228 | 0.0225 | 0.0261 | 0.0224 | 0.0223 | 0.0318 |
    | TAA | 0.0550 | 0.0325 | 0.0291 | 0.0275 | 0.0292 | 0.0245 | 0.0235 | 0.0318 |
    | first port, no rejection | 0.0851 | | | | 0.0396 | | | 0.0346 |

    A just-uncovered pixel has one jittered frame and no neighbours' agreement, so it is noisier than native for a frame or two (0.0550 against 0.0391), then settles toward native's. **Limit, set from this data:** pooled over 8 to 15 frames after the surface came into view, TAA may score at most 0.004 above native (measured 0.0256 against 0.0233, a gap of 0.0023; the first port's gap was 0.013). `verify.ps1 taa` checks it (`-MaxSettleGap`).
  - **Ghosting behind thin objects, inspected** (strips in the review folder): the hanging lamp's chain in front of the plant and the wall keeps its links readable, a little softer than in the supersampled sequence; without the rejection its links doubled and smeared. Plant leaves stay sharp; the uncovered wall beside the right column shows no trail.

  - `verify.ps1 taa` runs the golden slow pan and the walk. DX12: slow pan error 0.0373 to 0.0349, flicker 0.0420 to 0.0360 (supersampled 0.0395, 91%); walk 0.0308 to 0.0316 (**+0.0008**, limit 0.001, little margin); settled 0.0256 against 0.0226 (gap 0.0030, limit 0.004). The fast pans, the plants pans and the run were measured with the scripts in the review folder, on Vulkan.
- [x] Live, reference: met. `verify.ps1 reference` with the same cached reference, 4.1's scores (`20261228-082547` and `20261228-083253`) passed as `-BaseScores` (no pose fails). Captures converge over 32 frames. Mean FLIP, EV15 and auto-exposed:

  | Pose | Vulkan 4.1 | Vulkan 4.2 | DX12 4.1 | DX12 4.2 |
  |---|---|---|---|---|
  | golden | 0.0502; 0.2466 | 0.0479; 0.2454 | 0.0503; 0.2463 | 0.0480; 0.2456 |
  | default | 0.0121; 0.0130 | 0.0115; 0.0123 | 0.0120; 0.0128 | 0.0113; 0.0121 |
  | arcade | 0.0038; 0.2797 | 0.0037; 0.2790 | 0.0038; 0.2795 | 0.0037; 0.2790 |
  | floor | 0.0709; 0.1936 | 0.0703; 0.1918 | 0.0708; 0.1929 | 0.0702; 0.1911 |
  | atrium | 0.0735; 0.2796 | 0.0701; 0.2789 | 0.0756; 0.2794 | 0.0702; 0.2792 |
  | plants | 0.0664; 0.2911 | 0.0631; 0.2903 | 0.0674; 0.2904 | 0.0632; 0.2908 |
  | **mean of six** | **0.0462; 0.2173** | **0.0444; 0.2163** | **0.0466; 0.2169** | **0.0444; 0.2163** |

  - Every pose gets better or stays the same in both exposures, on both backends (prototype: 0.002 better). The mean of six improves by 0.0018 and 0.0010 on Vulkan, 0.0022 and 0.0006 on DX12.
  - Our own auto exposure (`own`): mean of six 0.2254 to 0.2243 on both backends; plants 0.2788 to 0.2804 on Vulkan (+0.0016) and 0.2793 to 0.2810 on DX12, the only pose that got worse, well inside 0.015. The metered EV100 at the golden pose is 9.56 at 640x360.
- [x] Live, furnace and shadow: met. `verify.ps1 furnace` with TAA on (as the default) reads 1.0000 for every dielectric and 0.9999 to 1.0000 for the metals on Vulkan and DX12 (worst 0.0001), so it keeps TAA on. `verify.ps1 shadow` (now with `--aa off`: TAA's jitter and mip bias moved its means by up to 0.2%, to 0.3671 and 0.999): 0.3679 and 1.0000 on Vulkan, 0.3678 and 0.9998 on DX12, as before.
- [x] Live, goldens: met. Both recaptured with the release exe on Vulkan (Sponza EV100 9.54, teapot 14.55). A second capture of each is byte-identical. Against the 4.1 goldens: Sponza mean FLIP 0.0436, teapot 0.0047 (the anti-aliased edges, the sharper textures and 0.01 EV of exposure). DX12 against the new goldens: Sponza 0.0081, teapot 0.0015 (4.1: 0.0152 and 7e-5; the jitter makes edges differ slightly between backends). `--aa off` gives the 4.1 goldens back byte for byte (see Change).
- [x] Perf: met. Release, golden pose, 2560x1440, `--bench 600` with the heater, 4.1's exe, the first build (nine `textureLoad`s for the 3x3 distance test) and this PR alternated, 5 runs each per backend, medians of the run medians in ms (range in brackets):

  | Backend | Build | frame | main | taa | taa + main change (limit 0.30) |
  |---|---|---|---|---|---|
  | Vulkan | 4.1 | 1.3384 (1.3087 to 1.3435) | 0.7332 | | |
  | Vulkan | first build | 1.6701 (1.6471 to 1.6855) | 0.7834 | 0.2749 (0.2697 to 0.2765) | 0.325 |
  | Vulkan | this PR | 1.6169 (1.5872 to 1.6333) | 0.7875 | 0.2136 (0.2105 to 0.2149) | **0.268** |
  | DX12 | 4.1 | 1.3353 (1.3169 to 1.3414) | 0.7506 | | |
  | DX12 | first build | 1.6640 (1.6425 to 1.6753) | 0.8120 | 0.2662 (0.2621 to 0.2673) | 0.328 |
  | DX12 | this PR | 1.6159 (1.5969 to 1.6210) | 0.8141 | 0.2130 (0.2109 to 0.2140) | **0.277** |

  - The TAA pass plus the main pass's growth is **0.268 ms on Vulkan and 0.277 ms on DX12** (prototype 0.24 and 0.25); paired run by run 0.265 to 0.278 and 0.275 to 0.277. The main pass grows by 0.054 and 0.064 ms, from the mip bias of -1 (sharper texture mips) and the depth buffer it now stores for TAA (not measured apart). The whole frame is 1.62 ms on both backends, 65% of the phase budget of 2.5 ms.
  - **The 3x3 distance test reads with four `textureGather`s.** The first build read the nine last-frame distances with nine `textureLoad`s, and a probe build without the test ran the pass in 0.183 ms on Vulkan (one run), so the loads cost about 0.086 ms. Each gather at a corner of the centre pixel reads the 2x2 pixels around that corner (a nearest sampler clamped to the edge, binding 8), so four gathers read the same 3x3 and the maximum is the same; the pass is 0.061 ms (Vulkan) and 0.053 ms (DX12) cheaper. The frames are the same byte for byte: TAA captures of the first build and this PR at the golden, atrium, plants and arcade poses (1280x720) and the teapot, and every frame of five `--pan` sequences at 1280x720 (the walk, a walk five times faster, the slow and a fast golden pan, a plants pan with a sideways move), on Vulkan and DX12. A build without the test changes those pan frames (FLIP 0.004), so the sequences do exercise it. So the still, motion, reference, furnace, shadow and golden results above stand as measured on the first build.
- [x] Review (operator, 2026-12-28: approved after flying the window and switching TAA with P): you fly the window with `--aa taa` and `--aa off` (P switches), and look at the still captures beside the supersampled frame. Images: `scratchpad/p42/review/` (`index.txt` lists them).

## 4.3 `bloom`: an energy-conserving lens glow

Why: part of UE5's default look (operator decision 1 of phase 2). The reference cannot score it, so this PR checks that it adds no light and leaves the amount to the operator.

- [x] Depends on: 4.2. Branch `engine/p4.3-bloom` from `engine/phase4` (`4f904bb`).
- [x] Files: new `src/bloom.rs` and `src/bloom.wgsl`, `src/renderer.rs` (the pass, its sources and pass name, the title), `src/main.rs` (`--bloom K`, the B key), `tests/golden/`. Also `src/taa.rs` (one doc comment: the bloom pass now reads the history), `.claude/skills/verify-renderer/` (the shadow and TAA checks pass `--bloom 0`; a bloom feature file), `CLAUDE.md` and `docs/CHANGELOG.md`.
- [x] Change: built as described, with these details:
  - **Pass order.** shadow, prepass, gtao, main, taa, `bloom`, exposure, tonemap. One compute pass of 12 dispatches (8x8 threads): `bloom_first`, 5 `bloom_down`, 5 `bloom_up`, `bloom_mix`. The result goes into a texture of its own (the TAA history must stay without bloom, or the glow would build up frame after frame); the exposure meter, the tone mapping pass and `--capture-hdr` read it. With `--bloom 0` the pass is empty but still timed, and the frame is 4.2's.
  - **Levels.** As in the prototype, 6 levels in all, the first downsample halving the frame: 1280x720 down to 40x22 at 2560x1440 (a mip chain; a frame too small for 6 levels gets fewer).
  - **A running average, not a sum.** Each `bloom_up` mixes the coarser level's tent with its own level by `1 / (levels from here down)`, so `up[0]` is the average of the 6 levels, the same value as the prototype's sum divided by 6. The sum would overflow a half float: the sun disc reads 65,486 at the atrium pose, and six levels of it are 6 times that.
  - **The cap (operator, 2026-12-29).** No pixel gives the glow more than `CAP` = 256 (pre-exposed units), and the light above it stays in its pixel: the first level reads `min(frame, 256)` and the mix writes `frame + K (glow - min(frame, 256))`, which below the cap is `mix(frame, glow, K)`, so the cap keeps the light too. Each texel is capped before the bilinear blend (capping the blend would let one bright texel among dark ones give four times the cap), so the first level, `bloom_first`, blends the texels itself: each 8x8 workgroup loads the 22x22 frame texels its taps read into workgroup memory once, capped, and notes whether any was above the cap; only such a workgroup blends by hand, the others take the hardware's blend of the frame, which gives the same. Levels 2 to 6 read capped averages and keep the hardware's blend. Workgroup memory is not zeroed (`zero_initialize_workgroup_memory: false`; `bloom_first` writes it all before reading it, and naga zeroes it from one thread on DX12). At the golden and arcade poses no pixel is above 256, so their images do not change; it acts where the sun disc (up to 60,000) is in view.
  - **The frame's alpha is kept** (TAA's frame count, which `--capture-hdr` writes).
  - **`K` from 0 to 1**, default 0.04 (question 2); anything else exits with code 2, and `--bloom` does not work with `--reference`. In the window **B** steps `K` through 0, 0.02, 0.04 and 0.08 and prints `Bloom: <K>`; the title ends with `| Bloom <K>` (or `off`).
- [x] Result you see: a soft glow around the sunlit floor patch, the sky through the roof opening and bright walls seen from the shade. Measured on the displayed images (2560x1440, our auto exposure, K = 0 against 0.04): the darkest 1% of the sunlit stripe on the arcade floor rises from 0.015 to 0.045, the wall beside the roof opening from 0.614 to 0.709 (mean), the floor beside the golden pose's sunlit patch moves by -0.4%. With the sun disc in view (atrium) the uncapped glow was a white veil over the walls beside the opening (wall mean 0.614 to 0.710 at K = 0.04); with the cap the wall rises to 0.681, the glow of the bright sky in the opening, not of the sun (images `target/p43-keep/review-cap/crops/atrium.wall.k0.04.uncapped-vs-cap.png` and `atrium.640.2x2.png`).
- [x] Unit: met. The CPU copy of the chain at `K` = 1 (the blurred frame alone) keeps the total of random HDR frames (values 0 to 1000, mostly small) within 0.014% to 0.062% on 320x180 and 641x361 (limit 0.1%); on 97x61 a bright pixel at the edge moves it by up to 0.35%, because the clamp at the edge counts edge pixels more than once. A single bright pixel spreads into a glow that falls monotonically along the axes and diagonals out to 99 pixels and is round within 2.3% from 16 pixels on; nearer, the first level's 2x2-pixel texels make it lean to one side (44% at 2 pixels). A 2x2 spot at the centre of a 256x256 frame, which every level mirrors onto itself, gives a glow round within 2.4e-7. `K = 0` returns the frame exactly. The cap keeps the light (a 640x360 frame with a 60,000 disc and 10,000 pixels changes by 0.0015% of its capped light at `K` = 0.04), and a pixel of 60,000 gives exactly the glow of one at the cap. The shader against the CPU copy on the GPU (97x61 random half floats, `K` = 0.5; in the left half a fifth of the values are above the cap, the right half has none, so both of `bloom_first`'s paths run): relative error median 0.0010, p99 0.0014, worst 0.0016 on Vulkan and DX12, and the alpha passes through. `cargo test` (192 and 29 tests), `cargo clippy --all-targets` and `cargo fmt --check` pass.
- [x] Live, energy: met. Whole-frame HDR mean luminance at 2560x1440 at a fixed EV100 (each pose's `--bloom 0` metering, so every `K` is pre-exposed the same), `K` 0 / 0.02 / 0.04 / 0.08: golden 0.44485 / 0.44468 / 0.44466 / 0.44463 (-0.038% to -0.049%), arcade 0.42549 / 0.42534 / 0.42533 / 0.42532 (-0.035% to -0.040%); DX12 within 0.00005 of these (limit 0.1%, prototype 0.05%). Measured again with the cap: the same numbers on both backends (no pixel at these poses is above it).
  - **The -0.035% at any K is the GPU rounding half floats toward zero**, not light lost by the chain: at `K` = 0.02 on the 97x61 test frame, all 17,751 output channels that differ from the CPU copy are below it, on both backends, and the mean bias of truncation over a binade is about 0.034%. The part that grows with `K` is -0.008% at 0.04.
  - **Auto exposure moves a little.** The meter reads the bloomed frame, and bloom lifts the darkest pixels near bright ones, which raises the log-average it meters: EV100 at `K` = 0.04 golden 9.52 to 9.54, arcade 5.12 to 5.14, atrium 9.57 to 9.66 with the cap (9.67 without; 2560x1440). The frame gets that much darker; question 2 assumed no change.
- [x] Live, reference: met, with `--bloom 0` (operator, 2026-12-29). The path-traced reference has no lens, so `verify.ps1 reference` now draws our captures with `--bloom 0` (`-ExtraArgs --bloom,0.04` scores bloom), as the shadow and TAA checks do, and bloom is judged by its energy check and by eye. With `-BaseScores` from 4.2 (`target/verify/20261228-115422-reference-vulkan-1524` and `-120338-reference-dx12-7869`) it gives 4.2's scores exactly on both backends (`scores.json` the same; `target/verify/20261229-110445-reference-vulkan-7593` and `-111528-reference-dx12-281`), as it must: `--bloom 0` is 4.2's frame byte for byte.
  - **The question and the answer.** With bloom at 0.04 and no cap the atrium pose failed: it looks up through the roof opening with the sun disc 10 degrees above the centre, a 40x40 square around the disc holds 45% of the frame's light (2560x1440, HDR luminance), and 4% of it veiled the dark walls (EV15 0.0701 to 0.2248, auto 0.2789 to 0.4889). Options were (a) accept it as the lens the reference lacks, (b) run the check with `--bloom 0`, (c) a cap on what one pixel gives to the glow, with (a) or (b) for the rest, (d) a smaller `K`. **Answer (operator, 2026-12-29): add the cap of 256 and run the check with `--bloom 0`** ((c) with (b)).
  - **For information, bloom on.** `-ExtraArgs --bloom,0.04` with the cap, against 4.2's scores (Vulkan, `target/verify/20261229-184612-reference-vulkan-7690`):

    | Pose | EV15 4.2 / no cap / cap | auto 4.2 / no cap / cap | own 4.2 / no cap / cap (EV100) |
    |---|---|---|---|
    | golden | 0.0479 / 0.0484 / 0.0484 | 0.2454 / 0.2509 / 0.2509 | 0.2476 / 0.2513 / 0.2513 (9.56 / 9.59 / 9.59) |
    | default | 0.0115 / 0.0146 / 0.0146 | 0.0123 / 0.0157 / 0.0157 | 0.0508 / 0.0500 / 0.0500 |
    | arcade | 0.0037 / 0.0037 / 0.0037 | 0.2790 / 0.2863 / 0.2863 | 0.2957 / 0.2970 / 0.2970 |
    | floor | 0.0703 / 0.0735 / 0.0735 | 0.1918 / 0.1988 / 0.1988 | 0.1861 / 0.1911 / 0.1911 |
    | atrium | 0.0701 / 0.2248 / **0.0995** | 0.2789 / 0.4889 / **0.3522** | 0.2851 / 0.3207 / **0.2943** (9.62 / 10.16 / 9.90) |
    | plants | 0.0631 / 0.0642 / 0.0642 | 0.2903 / 0.3015 / 0.3015 | 0.2804 / 0.2872 / 0.2872 |

    The cap changes only the atrium. There it still fails the +0.015 limit (EV15 +0.029, auto +0.073): what is left is the glow of the bright sky in the opening, which a lower cap does not remove either (a cap of 16 still left +0.019 and +0.055). DX12 with the first version of the cap: atrium 0.0996 / 0.3523 / 0.2943 (`target/verify/20261229-113707-reference-dx12-6356`).
- [x] Live, furnace and shadow: met. `verify.ps1 furnace` with bloom on (the default): every dielectric 1.0000, metals 0.9997 to 1.0000 on both backends, so it keeps bloom on. `verify.ps1 shadow` with bloom on read 0.3677 and 0.9961 (bloom moves 0.4% of the sunlit patch into the shade), so it now passes `--bloom 0` and reads 4.2's 0.3679 and 1.0000 on Vulkan, 0.3678 and 0.9998 on DX12.
- [x] Live, TAA: met. `verify.ps1 taa` now draws everything with `--bloom 0`, so it measures TAA alone, and gives 4.2's results: Vulkan still gains 0.0031, 0.0041 and 0.0030, slow pan error 0.0379 to 0.0346, flicker 0.0414 to 0.0359 (supersampled 0.0394), walk 0.0310 to 0.0316, uncovered pixels 0.0233 to 0.0256; DX12 gains 0.0021, 0.0027 and 0.0019, slow pan error 0.0373 to 0.0349, flicker 0.0420 to 0.0360 (supersampled 0.0395), walk 0.0308 to 0.0316, uncovered pixels 0.0226 to 0.0256 (`target/verify/20261228-193221-taa-vulkan-6077` and `-194720-taa-dx12-8905`).
- [x] Live, `--bloom 0`: met. Byte for byte against the 4.2 release exe, PNG and `--capture-hdr`, on Vulkan and DX12: golden and teapot, `--aa off`, `--ao off`, `--probes-debug`, and the 2.7 frame (`--probes off --exposure-mode manual --ao off --aa off`).
- [x] Live, goldens: met. Both recaptured with the release exe on Vulkan (Sponza EV100 9.56, teapot 14.55). A second capture of each is byte-identical. Against the 4.2 goldens: Sponza mean FLIP 0.0427, teapot 0.0097; at a fixed EV100 9.54 bloom alone scores 0.0376 on Sponza, and the 0.02 EV of exposure alone 0.0252. DX12 against the new goldens: Sponza 0.0078, teapot 0.0015 (4.2: 0.0081 and 0.0015). With the cap both goldens capture byte for byte the same again (no pixel at these poses is above 256), twice each, so they stay as they are; DX12 against them still 0.0078 and 0.0015.
- [x] Perf: met, with a thin margin on DX12. **With the cap the `bloom` pass is 0.210 ms on Vulkan and 0.243 ms on DX12** (limit 0.25), against 0.188 and 0.218 for the uncapped 4.3 exe in the same rounds: the median of 5 runs each, alternating, release, golden pose, 2560x1440, `--bench 600`, heater on, no renderer window open and no run with the GPU clocked down; run by run 0.2085 to 0.2107 and 0.2396 to 0.2427. The whole frame goes from 1.807 to 1.825 ms on Vulkan (+0.017) and from 1.826 to 1.850 ms on DX12 (+0.025); no other pass moves by more than 0.01 ms. With the sun in view (atrium, where the most workgroups take the hand blend; 3 rounds) 0.211 and 0.246 ms. The first version of the cap, which blended every first-level tap by hand from 4 capped loads at every level, cost 0.512 and 0.377 ms; loading each workgroup's texels once into workgroup memory, only on the first level, without zeroing that memory first, and only where a texel is above the cap brought it to the numbers above. Against that first version the final one differs by mean FLIP 0.0015 (Vulkan) and 0.0013 (DX12) at `K` = 1 on a 641x363 frame, from the hardware's blend on levels 2 to 6.
  - Before the cap (the first review): the `bloom` pass was **0.185 ms on Vulkan and 0.215 ms on DX12** (limit 0.25; prototype 0.189 and 0.219), the median of 5 runs each, alternating with the 4.2 release exe, golden pose `--camera 1,-0.35,0,-90,5`, 2560x1440, `--bench 600`, heater on; run by run 0.1846 to 0.1860 and 0.2130 to 0.2171. The whole frame goes from 1.572 to 1.779 ms on Vulkan (+0.207) and from 1.597 to 1.801 ms on DX12 (+0.204), 72% of the phase budget of 2.5 ms; no other pass moves by more than 0.01 ms. Two DX12 runs (one of each exe) ran with the GPU clocked down, every pass 1.3 to 1.8 times slower, with no renderer window open; they were replaced by a sixth round (with them the medians are 0.216 ms and 1.815 ms).
- [x] Review (operator, 2026-12-29: approved after flying the window and stepping bloom with B; `K` stays 0.04): you pick `K` from captures at 0.02, 0.04 and 0.08 and in the window (B steps through them). The atrium is decided (reference box). Images with the cap: `target/p43-keep/review-cap/` (`index.txt` lists them, with the numbers; `atrium.640.2x2.png` shows the reference, bloom off, and 0.04 without and with the cap).

## Considered and left out

| Item | Why |
|---|---|
| SSR | 0.0030 and 0.0069 (CPU estimate) for an unmeasured 0.2 to 0.4 ms; phase 6's ray-traced reflections replace it (question 1) |
| A second full DDGI lookup for reflections | the same score as 4.0's shared weights (0.0548 against 0.0561) for four times the cost (+0.37 ms) |
| Lagarde's dominant direction for the reflection lookup | worse than the plain reflection (0.0587 and 0.0596 against 0.0561) |
| GTAO at full resolution | the same score as half resolution for 3.5 times the cost (1.53 ms) |
| Specular anti-aliasing | worse against supersampling at the golden pose (0.0416, and 0.0436 with TAA, against native's 0.0319) |
| Upscaling (FSR, DLSS) | the whole frame fits in about 1.8 ms at native 2560x1440; DLSS is a DLL, which "nothing to install" forbids |
| A sharpening pass | taste; TAA with mip bias -1 already scores sharper than native (question 4) |
| PCSS, cascades, contact shadows | the perfect-sun ceiling after 4.0 and 4.1 is 0.0069 and 0.0062; they stay polish after phase 4 |
| Probes 0.05 apart | 0.0024 and 0.0107 better on top of 4.0 and 4.1, but the bake takes 11.3 s against the 2.5 s load-time limit; possible later with phase 3 decision 5(b) (a longer bake swapped in after the first frame) |
| Motion blur, local exposure, vignette, grain | the reference cannot judge them and they are taste (question 3) |
| A velocity buffer | the scene is static, so depth and the camera give the same motion (question 5) |

## Later work these numbers move

- **SSR moves to phase 6** (question 1). Measured gain on Sponza: 0.0030 and 0.0069, of a 0.0070 and 0.0220 ceiling, for an unmeasured 0.2 to 0.4 ms. Ray-traced reflections in phase 6 reach off-screen geometry too, which SSR cannot.
- **Cascaded shadows, PCSS and contact shadows stay polish after phase 4.** The perfect-sun ceiling after this phase's first two PRs is 0.0069 and 0.0062.
- **The diffuse bias at the plants and arcades** (rank 3) needs a diagnosis before a technique. Denser probes are ruled out (rank 3). Candidates left: the probes' depth test and back-face rule around alpha-masked leaves, the sky light passing through masked leaves in the bake but not in the reference (or the other way), and the two diffuse couplings. It is the largest ceiling left (0.0165 and 0.081).
- **Upscaling** waits for a scene that makes native 2560x1440 too slow.

## Open questions for the operator

1. **Phase 4's scope.**
   - Options:
     - (a) Four PRs as planned: specular occlusion, GTAO, TAA, bloom. SSR moves to phase 6 with ray-traced reflections.
     - (b) The same plus SSR as 4.4 now (estimated 0.2 to 0.4 ms for 0.003 and 0.007).
     - (c) The roadmap's list only: TAA, GTAO, bloom, SSR, without specular occlusion.
   - **Recommendation: (a).** Specular occlusion is the best gain per millisecond in this phase. SSR's gain is a third of GTAO's on Sponza, its cost is unknown, and phase 6 replaces it.
   - **Answer (operator, 2026-12-27): (a).** Four PRs; SSR moves to phase 6.
2. **Bloom amount** (taste; images in `bloom/`).
   - Options:
     - (a) `K` = 0.02: barely visible.
     - (b) `K` = 0.04: a soft glow around the sunlit floor.
     - (c) `K` = 0.08: a clear glow.
     - (d) Match UE5's additive Standard bloom (intensity 0.675) instead, which adds light.
   - **Recommendation: (b) as the default, picked in the window in 4.3's review.** Energy-conserving bloom cannot brighten the frame, so the auto exposure stays right; (d) would need its own exposure correction.
   - **Answer (operator, 2026-12-27): (b).** `K` = 0.04 is the default; the operator confirms it in the window in 4.3's review.
3. **UE5 default-look extras that the reference cannot judge.** UE5 new projects turn on motion blur (amount 0.5, max 5%, target 30 FPS) and local exposure (contrast scale 0.8 for highlights and shadows); its vignette, grain and sharpening defaults were not found in the source reference.
   - Options:
     - (a) None in phase 4; revisit after it.
     - (b) Add motion blur as 4.4 (camera-only, from the same reprojection as TAA).
     - (c) Add local exposure as 4.4.
   - **Recommendation: (a).** None of them can be scored, motion blur hides exactly what 4.2's motion checks measure, and local exposure changes what the auto exposure meters. They are cheap to add once TAA exists.
   - **Answer (operator, 2026-12-27): (a).** None in phase 4; revisit after it.
4. **TAA sharpness.**
   - Options:
     - (a) Mip bias -1 with TAA, no sharpening pass.
     - (b) Mip bias -0.5.
     - (c) No mip bias, plus a sharpening pass.
   - **Recommendation: (a).** It scored best against supersampling at golden and atrium (0.0288 and 0.0356, against -0.5's 0.0302 and 0.0372) and costs 0.05 ms of main pass. Plants prefers -0.5 by 0.001.
   - **Answer (operator, 2026-12-27): (a).** Mip bias -1 with TAA, no sharpening pass.
5. **Motion vectors.**
   - Options:
     - (a) Camera-only reprojection from depth now; a velocity buffer when something in the scene moves.
     - (b) A velocity buffer now (an extra render target in the main pass, about 0.05 to 0.1 ms, an estimate).
   - **Recommendation: (a).** Nothing in the scene moves (Sponza has no animation, and the sun and sky are fixed, phase 2 decision 4), so a velocity buffer would hold the same values the depth gives. The roadmap's "motion vectors" come back with moving objects.
   - **Answer (operator, 2026-12-27): (a).** Camera-only reprojection from depth; a velocity buffer when something moves.
6. **Phase budget.**
   - Options:
     - (a) 2.5 ms for the whole frame at the golden pose (the prototype steps add up to 1.73 to 1.77 ms).
     - (b) 2.0 ms, which fits the prototypes with 0.23 ms to spare.
     - (c) No phase budget, only the per-PR limits.
   - **Recommendation: (a).** It leaves room for what the PRs find, and 14 ms of the 16.7 ms frame for phases 5 and 6.
   - **Answer (operator, 2026-12-27): (a).** 2.5 ms for the whole GPU frame at the golden pose.

## What this plan does not prove yet

- **The component reference is the throwaway tracer at 640x360.** All gap and prototype scores come from it. The shipped `--reference` agrees closely (golden today 0.0775 against 0.0802), and the PR limits are relative for that reason.
- **The TAA prototype is modest and its motion tests only turn the camera.** No sideways move, no disocclusion, no ghosting behind thin objects was measured. Window mode, where frame times vary, was not tried (offscreen only).
- **SSR's cost is an estimate**, and its gain a CPU estimate with our own frame as the reflected light.
- **The half-resolution AO upsample was not inspected at 2560x1440** beyond the scores at 640x360, where it scores the same as full resolution.
- **The cause of the diffuse bias at the plants and arcades is unknown** (rank 3).
- **Bloom's amount has no measurement**, and UE5's Standard bloom levels 2 to 6 are unsourced, so no option is known to match UE5's amount.
- **Some UE5 defaults are unsourced** (vignette, grain, sharpening, the screen percentage TSR uses at 1440p), and UE5's TSR was not compared, only its role.
- **The GPU heater is a bench fix**, as in phase 3.

## Where the evidence is

All under `C:/Users/obb12/AppData/Local/Temp/claude/s/684985851572/scratchpad/p4plan/`; `index.txt` lists the images, and `measurements.csv` gathers every score and bench run behind this plan from the CSVs below, one row each, tagged by its source.

- Prototype code: `wt/` (a detached worktree of `a0370d1`; `src/p4.rs`, `src/p4_post.wgsl`, `src/shader.wgsl`, `src/renderer.rs`, `src/capture.rs`). Scripts: `scripts/` (`env.sh`, `terms.sh`, `gaps.sh`, `variant.sh`, `ao.sh`, `ssr.sh`, `aa.sh`, `motion.sh`, `bench.sh`, `perfsum.sh`).
- Gap table: `gaps.csv` (today), `gaps_after.csv` (after 4.0 and GTAO), with term images in `terms/` and `terms_s8g/`, and the reference composites in `gaps/`.
- Specular variants: `spec.csv`; GTAO: `ao.csv` (CPU), `gpu_variants.csv` and `gtao_sweep.csv` (GPU); each variant's images in `var/<name>/`.
- SSR: `ssr.csv`, the tool in `ssr/`.
- Anti-aliasing: `aa.csv` and `aa/` (still), `motion.csv` and `motion/` (pans).
- Bloom: `bloom/`.
- Perf: `perf.csv` and `perf_summary.txt` (all variants), `perf_gtao.csv` and `perf_gtao_summary.txt` (GTAO settings), `perf_radius.csv` and `perf_radius_summary.txt` (GTAO radii).
- Probe spacing 0.05: `spacing.csv`, images in `var/*_ps05/`.
