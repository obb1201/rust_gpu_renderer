# Temporal anti-aliasing: sharper stills, edges that stop crawling

Since phase 4 PR 4.2 every frame is drawn with its projection moved by a sub-pixel Halton(2, 3) offset (8 offsets), and a compute pass after the main pass blends it with the frames before it (`src/taa.rs`, `src/taa.wgsl`). Each pixel finds where it was last frame from its depth and the camera, reads the old result there, clips it to the colours around the pixel in this frame, and mixes 10% of the new frame in. So edges and fine texture detail average over many offsets, as if the frame were supersampled, while the camera stands still or moves slowly. The material textures are read one mip level sharper (mip bias -1), and the blend averages away the aliasing that brings. `--aa off` draws 4.1's frame byte for byte.

The path-traced reference cannot judge anti-aliasing (it is supersampled itself), so `verify.ps1 taa` scores TAA against our own frame drawn at twice the size with `--aa off` and averaged 2x2, at 2560x1440.

## Sub-features

- `taa-still` still captures at the golden, atrium and plants poses: TAA (32 frames at the pose) is closer to the supersampled frame than native (`--aa off`) by at least 0.002 mean FLIP (plants: 0.001).
- `taa-motion-slow` a slow pan at the golden pose (0.01 degrees, about 0.35 pixels, per frame): TAA's per-frame error is not worse than native's by more than 0.001, its flicker (FLIP of each frame against the next) is below native's, and it is at least 85% of the supersampled sequence's flicker (TAA does not smear what really moves).
- `taa-motion-walk` a sideways walk past the left arcade's columns (0.002 scene units per frame): the same error limit, and the pixels a column uncovered 8 to 15 frames ago score at most 0.004 above native's on the same pixels.
- `taa-off` `--aa off` captures are byte-identical to 4.1's (check with a 4.1 exe, both backends, `cmp`).
- `taa-deterministic` two TAA captures with the same flags are byte-identical, PNG and `--capture-hdr` (each capture draws 32 frames at the pose, from a fresh history).
- `taa-window` the P key turns TAA on and off and prints `Anti-aliasing: taa|off`; the title ends with ` | AA taa|off`. The history resets on resize and when TAA is turned on.

## How to get to it (user POV)

- `rust_gpu_renderer --scene assets/external/sponza/Sponza.gltf` opens with TAA. Fly slowly past the columns (W/A/S/D, no Shift) and look at the column edges, the lamp chains and the plant leaves: they no longer crawl. Press P to compare with `--aa off`.
- `--capture out.png --aa taa` (the default) and `--capture out.png --aa off` at the same pose give the still pair.
- `--pan N,yaw,side --capture seq.png` draws `N` frames, turning by `yaw` degrees and moving `side` scene units sideways per frame from the `--camera` pose, and saves `seq_000.png` to `seq_<N-1>.png`; `--downsample 2` box-filters each frame (a 5120x2880 frame becomes a 2560x1440 supersampled one) and `--pan-ages` also saves each pixel's age (frames since its surface came into view) as `seq_<iii>.age.png`. `imgcheck seq ss native 8 23 --ages native` scores frames 8 to 23 of `native_*.png` against `ss_*.png`.

## Driving it with verify.ps1

Preconditions: Sponza and the default sky (`scripts/fetch-assets.ps1`). No window.

- **TAA.** `pwsh -NoProfile -File $v taa -Backend vulkan`, then `-Backend dx12`. It builds the release exe and, in a new run folder `target/verify/<time>-taa-<backend>-<n>/`, captures the three still poses (`<pose>.ss.png`, `.native.png`, `.taa.png` and FLIP heatmaps) and the two pans (`slow/` and `walk/`, each with `ss_*`, `native_*` (with `.age.png` ages) and `taa_*` frames), everything at the EV100 our auto exposure meters with `--aa off` at the start pose and tone mapped by `imgcheck tonemap`. Prints one JSON line (`still`: per pose `ev100`, `native`, `taa`, `gain`; `motion`: per pan `nativeError`, `taaError`, `nativeFlicker`, `taaFlicker`, `ssFlicker`, and for the walk `nativeSettled`, `taaSettled`, `nativeUncovered`, `taaUncovered`; `pass`), then the run folder, and exits 1 on a fail. About 6 minutes. The limits are parameters: `-MinStillGain`, `-MinPlantsGain`, `-MaxMotionWorse`, `-MinFlickerShare`, `-MaxSettleGap`.
- **Measured** on 2026-12-28 (RTX 3090). Vulkan: still gains 0.0031 (golden), 0.0041 (atrium), 0.0030 (plants); slow pan error 0.0379 to 0.0346, flicker 0.0414 to 0.0359 (supersampled 0.0394); walk error 0.0310 to 0.0316, uncovered pixels 8 to 15 frames old 0.0233 to 0.0256. DX12: gains 0.0021, 0.0027, 0.0019; slow pan 0.0373 to 0.0349, flicker 0.0420 to 0.0360 (0.0395); walk 0.0308 to 0.0316, settled 0.0226 to 0.0256. All pass; DX12 has little margin at the golden still and on the walk.
- **Proof.** Keep the run folder and `scores.json`.

## Gotchas

- Every TAA capture draws 32 frames, so a capture takes a little longer, and the first frame of the window is not yet anti-aliased.
- The motion checks score each frame against the supersampled frame of the same camera, through the CPU tone curve, at a fixed EV100, so auto exposure does not move between the sequences.
- Pixels a column has just uncovered have no history; they start from the single jittered frame and take the next frames at equal shares (the frame count is in the history's alpha). They are noisier than native for a few frames (age 0 scores 0.055 against native's 0.039 on the walk); the settle check is from 8 frames on.
- A faster sideways move (0.006 units per frame, `side_run` in the PR's measurements) scores worse than native: resampling the history every frame blurs it. The motion blend (0.01 more per pixel moved, up to 0.3) limits that but does not remove it.
- `verify.ps1 shadow` runs the exe under test with `--aa off` too: the jitter and the mip bias move its means by up to 0.2%.
- Since PR 4.3 every image of the check is drawn with `--bloom 0`, which gives 4.2's frames byte for byte, so it measures TAA alone.
