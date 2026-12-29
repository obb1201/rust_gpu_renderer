---
name: verify-renderer
description: Drive the real rust_gpu_renderer desktop window on Windows (launch with a chosen wgpu backend, read the title, screenshot, resize, minimize, close), render one frame to a PNG without a window and compare it with a golden image, and capture evidence that a change works. Use after any change to src/, shaders, assets or dependencies, or when asked to prove the renderer still draws, stays still, resizes or picks the right backend.
---

# Verify the renderer

The app is a single Windows desktop window (winit + wgpu) that draws the Utah teapot. The scene stands still: only the camera moves it on screen. A user can: pick a backend with `WGPU_BACKEND`, watch the window (the title shows GPU, backend and FPS), fly the camera (W, A, S, D, Q, E, Shift, right-drag to look, wheel for speed), resize or minimize the window, and close it. `--camera x,y,z,yaw,pitch` sets the start pose in every mode, the exposure is metered (`--exposure-mode auto`, the default), `--ev100` fixes it, and `--sun` sets the sun. Behind the scene it draws a sky photo (Poly Haven's Kloofendal, fetched by `scripts/fetch-assets.ps1`), whose sun lights the scene; `--env <file.hdr>|uniform:<nits>`, `--env-rotate` and `--sun-lux` change the sky. With `--capture <out.png>` it opens no window and instead draws one frame into a PNG, which is the same on every run. With `--bench <frames>` it draws many frames without a window and prints GPU and CPU times. `cargo test` covers `math.rs`, `obj.rs`, `camera.rs`, the timing stats and the argument parsing, but never draws anything. This skill is how you prove the real app works.

Everything goes through one helper, `scripts/verify.ps1` (PowerShell 7). Below, `$v` is its path:

```powershell
$v = '<repo>\.claude\skills\verify-renderer\scripts\verify.ps1'
```

Run each command as `pwsh -NoProfile -File $v <command> ...`. Commands that act on a running instance take `-Run <run folder>`, which `launch` prints as its last output line.

Features and their exact recipes are in [features/README.md](features/README.md). Read the index, then the feature file for what you changed.

## Launch

1. Build once: `pwsh -NoProfile -File $v build` (runs `cargo build`, which builds the renderer and `imgcheck`; the helper drives `target/debug/rust_gpu_renderer.exe`).
2. Start an instance:

   ```powershell
   $run = pwsh -NoProfile -File $v launch -Backend vulkan | Select-Object -Last 1
   ```

   `-Backend` is `default` (wgpu picks), `vulkan`, `dx12` or `gl`. `-RustLog warn` sets `RUST_LOG` to show more wgpu logging. `-TimeoutSec` defaults to 30. Since PR 3.1 the exe bakes the probe volume before the window opens, which the debug exe does slowly (about 7 s for the teapot and 10 s for Sponza; 1.8 s for Sponza in release): give Sponza `-TimeoutSec 60`, or add `--probes off` to `-ExtraArgs` when the probe lighting does not matter (it draws the phase 2 frame). Offscreen `capture`, `furnace`, `shadow` and `reference` wait for the bake too (Sponza captures about 10 s longer). `-Camera x,y,z,yaw,pitch` starts the camera at that pose (passed as `--camera`). `-ExtraArgs` adds more flags, as for `capture`; for Sponza pass one string: `-ExtraArgs '--scene assets/external/sponza/Sponza.gltf'`. A full path with a drive letter needs the colon form, `-ExtraArgs:--scene,C:/.../Sponza.gltf`: through `pwsh -File`, `-ExtraArgs --scene,C:/...` fails with `Missing an argument for parameter 'ExtraArgs'`. The title's GPU time is higher than `bench`'s. Measured at the atrium pose on 2026-12-19: about 2.5 ms in the debug window, 0.3 to 0.8 ms in a release window, and 0.2 ms in bench. The window waits for vsync, so the GPU lowers its clock, and debug builds add wgpu checks. Compare frame times with `bench` only.

   The screenshot checks (`coveredFraction`, `bbox`, `background`) count the pixels that differ from the top-left corner, so they need a flat background. Since PR 2.5 the sky photo fills it, so launch with `-ExtraArgs --env,uniform:2000` for them: a flat grey sky, `(71, 71, 71)` with AgX, and no sun, so the teapot gets only that sky's light. With the sky photo the teapot capture gives `coveredFraction` 0.87.

**Ready** means both: stdout has `Loaded ... triangles`, and the window title contains `FPS`. The title only shows FPS after a full second of frames was drawn and presented, so this proves real rendering, not just a live process. Launch exits 1 and prints `NOT READY` if this doesn't happen in time. Then read `stdout.txt` and `stderr.txt` in the run folder.

Each launch makes a new run folder, `target/verify/<time>-<backend>-<n>/`. Several instances can run side by side: there are no ports or shared data. Never drive an instance that a run of yours did not start.

**Teardown:** `close` (the normal path, see Drive), then always `cleanup`.

## Doctor

```powershell
pwsh -NoProfile -File $v doctor -Run $run
```

Read-only. Prints JSON and exits 1 unless all of these hold:

- `processAlive`: the process with the saved PID and start time is still running (so it is ours, not a reused PID).
- `windowValid`: the saved window handle still exists. `title` shows GPU, backend and FPS.
- `binaryFresh`: the exe is newer than every file in `src/` and `assets/`. If false, you are testing an old build: close, `build`, launch again.
- `stderrErrors` is false: no `ERROR` or `panicked` in stderr.

Run doctor right after launch, and again whenever something looks wrong.

## Drive

| Command | User action it stands for | Output |
|---|---|---|
| `title -Run $run` | Read the title bar | the title text |
| `screenshot -Run $run -Name <n>` | Look at the window | `<n>.png` plus `<n>.json`: size, `coveredFraction` (share of pixels that are not the clear colour), `bbox` of drawn pixels, background colour, title |
| `resize -Run $run -Width W -Height H` | Drag the window border | client size before and after (W x H is the outer size, so the client is a bit smaller) |
| `minimize -Run $run` / `restore -Run $run` | Minimize button / click the taskbar | `iconic` state, still alive, title after restore |
| `close -Run $run` | Click the X button (sends `WM_CLOSE`) | `exited`, `exitCode`. Exits 1 unless the app quit by itself with code 0 |
| `key -Run $run -Key K [-Ms N]` | Hold keys on the keyboard | Makes the window the foreground window, waits for an idle desktop, holds the keys (`W`, or a comma list like `W,Shift`; letters A-Z and `Shift`) for `N` ms (default 1000) with `SendInput`, then releases them. JSON: `keys`, `ms`, `focus` (how it got the foreground: `already`, `direct`, `attach` or `click`), `foregroundAfter`, `foreground`, and `pose`, the `--camera` pose the app printed afterwards. Exits 1 if the window lost the foreground |
| `drag -Run $run -Dx X -Dy Y [-Steps S]` | Hold the right mouse button in the window and move the mouse | Same focus and idle steps, then puts the cursor in the middle of the client area, presses the right button, moves by `X`, `Y` pixels in `S` relative moves (default 20), one about every 16 ms, and releases. JSON: `dx`, `dy`, `steps`, `focus`, `foregroundAfter`, `foreground`, `pose`. Exits 1 if the window lost the foreground |
| `capture -Out <png> [-Backend B] [-Size WxH] [-Camera P] [-ExtraArgs A]` | Run `rust_gpu_renderer --capture <png> --size WxH [--camera P] [A]` (no window). `-Camera` takes `x,y,z,yaw,pitch`. `-ExtraArgs` adds more flags, for example `-ExtraArgs --grid,3`. It splits at commas, so pass a pose with `-Camera`, not here | a new run folder `target/verify/<time>-capture-<backend>-<n>/` with `stdout.txt`, `stderr.txt`, `exitcode.txt` and a copy of the PNG. Prints the run folder last. Exits 1 if the exe failed or wrote no PNG. Default size: `800x600` |
| `compare -A <png> -B <png> [-MaxFraction F] [-MaxFlip M] [-Heatmap <png>]` | Put two images side by side | JSON: `a`, `b`, `size`, `changedFraction` (share of pixels that differ by more than 24 in a channel), `changedPixels`, `exactDifferentPixels` (pixels whose bytes differ at all), and NVIDIA FLIP's `meanFlip` and `p99Flip` (how different the images look, 0 same to 1 most different, with `A` as the reference; run by `target/debug/imgcheck.exe`, which `build` makes). `-Heatmap` saves FLIP's per-pixel error as a PNG (black is no error) and adds `heatmap`. Exits 1 if the sizes differ, `changedFraction` is above `F` (default 0) or `meanFlip` is above `M` (default: no limit) |
| `bench [-Backend B] [-Size WxH] [-Frames N] [-Runs R] [-Camera P] [-ExtraArgs A]` | Run `rust_gpu_renderer --bench N --size WxH [--camera P] [A]` (no window) `R` times in a release build. `-Camera` and `-ExtraArgs` as for `capture` | runs `cargo build --release` once, then a new run folder `target/verify/<time>-bench-<backend>-<n>/` with `bench-<i>.txt` (stdout) and `bench-<i>-stderr.txt` per run. Prints JSON: `backend`, `size`, `frames`, `runs`, `gpuMedianOfMedians`, `gpuSpread`, `cpuMedianOfMedians`, `cpuSpread`, `gpuMedians` (spread = highest minus lowest run median, in ms). Prints the run folder last. Exits 1 if a run fails, or prints a 0 or NaN GPU median while timestamps are supported. Defaults: `800x600`, 600 frames, 5 runs |
| `imports [-ExePath E]` | Copy the exe to a clean Windows PC and run it | builds the release exe (with `-ExePath`, checks `E` instead, without building), then prints JSON: `exe`, `sizeBytes`, `imports` (the DLLs in its import and delay-load tables) and `disallowed`. Exits 1 if it imports any DLL outside the allowed list: Windows system DLLs, the `api-ms-win-*` sets, `vulkan-1.dll` and `opengl32.dll`. See [features/single-exe.md](features/single-exe.md) |
| `furnace [-Backend B] [-MaxDielectric D] [-MaxMetal M]` | Look at white spheres under a uniform grey sky | builds, captures `tests/data/spheres.gltf` at 1280x720 under a uniform sky with `--tonemap none` into a new run folder `target/verify/<time>-furnace-<backend>-<n>/` (`furnace.png`, `measured.png`, `stdout.txt`), then prints `imgcheck furnace`'s JSON: `background`, `metal` and `dielectric` (each sphere's mean divided by the sky's), `worstMetal`, `worstDielectric`. Prints the run folder last. Exits 1 if a dielectric sphere is more than `D` (default 0.01) or a metal one more than `M` (default 0.03) away from 1. See [features/furnace.md](features/furnace.md) |
| `shadow [-Backend B] [-BaseExe E]` | Look at Sponza's sunlit floor patch and the floor under an arcade | builds, captures Sponza at two poses with `--tonemap none --exposure -1` into a new run folder `target/verify/<time>-shadow-<backend>-<n>/`, measures one pixel rectangle in each with `imgcheck regions` (the exe under test with `--probes off --ao off --aa off --bloom 0`, so only the shadow map differs from 2.6), and prints one JSON line: `arcadeFloorRatio`, `floorPatchRatio`, `before`, `after`, `pass`. Prints the run folder last. "Before" is the 2.6 build: stored values, or the captures of exe `E`. Exits 1 if the arcade floor keeps 50% or more of its light or the patch less than 90%. See [features/shadow.md](features/shadow.md) |
| `reference [-Backend B] [-Render] [-Spp N] [-BaseScores <json>] [-MaxWorse W] [-ExtraArgs A]` | Hold six Sponza views next to a path-traced ground truth | with `-Render`, builds the release exe and renders the six reference poses with `--reference` (CPU, `N` samples per pixel, default 1024, about 30 minutes) into `target/reference/<pose>.png`, `.hdr` and `.emul.hdr`, plus `render.json` (samples, size, commit, seconds per pose). Without it, reads that cache and fails if it is missing. Then builds, captures our six poses at 640x360 with backend `B` at a manual EV100 15, again with `--exposure` set to `imgcheck autoev` of the reference, and once with the exe's own auto exposure (since 3.3), into a new run folder `target/verify/<time>-reference-<backend>-<n>/` (`<pose>.png`, `<pose>.ae.png`, `<pose>.own.png`, `<pose>.ref.ae.png`, FLIP heatmaps `<pose>.flip.png`, `<pose>.ae.flip.png` and `<pose>.own.flip.png`, `scores.json`). Prints a table and one JSON line: per pose `ev15`, `auto` and `own` (mean FLIP against the reference; `own` against the auto-exposed reference), `autoEv`, `ownEv100` (the EV100 our auto exposure metered) and `targetEv100` (15 minus `autoEv`). Prints the run folder last. Exits 1 if a pose scores worse than the `scores.json` given in `-BaseScores` by more than `W` (default 0.015, the reference's noise). See [features/reference.md](features/reference.md) |
| `taa [-Backend B] [-MinStillGain G] [-MinPlantsGain P] [-MaxMotionWorse M] [-MinFlickerShare F] [-MaxSettleGap S]` | Compare still and moving Sponza frames with and without TAA beside a supersampled frame | builds the release exe, then in a new run folder `target/verify/<time>-taa-<backend>-<n>/` captures the golden, atrium and plants poses at 2560x1440 native (`--aa off`), with TAA, and supersampled 2x2, all with `--bloom 0` (since 4.3), and two `--pan` sequences (a slow pan at the golden pose and a sideways walk past the left arcade), all at the EV100 our auto exposure meters with `--aa off`. Prints one JSON line (`still`: per pose `native`, `taa`, `gain`; `motion`: per pan error and flicker of both and of the supersampled sequence, and for the walk the error of pixels uncovered 8 to 15 frames ago; `pass`) and the run folder. Exits 1 if a still pose gains less than `G` (default 0.002; plants `P`, 0.001), a pan errs more than `M` (0.001) above native, the slow pan flickers as much as native or less than `F` (0.85) of the supersampled flicker, or the walk's uncovered pixels score more than `S` (0.004) above native's. See [features/taa.md](features/taa.md) |

Every action is also written, with a timestamp, to `actions.log` in the run folder.

Thresholds that mean "working" with the teapot at the default 800x600 window: `coveredFraction` about 0.03 to 0.10, `bbox` near the middle of the window, and two screenshots a second apart with no input `compare` with `changedFraction` 0 (the scene stands still). A blank or black frame gives `coveredFraction` near 0. Always open the PNG with the Read tool as well. The numbers catch "nothing drawn", but only your eyes catch wrong colours, inside-out faces or stretched shapes.

## Evidence

Everything stays in the run folder, `target/verify/<run-id>/`: `stdout.txt`, `stderr.txt`, `actions.log`, `state.json`, and each screenshot's `.png` and `.json`. Report the run folder path with your result.

Proof standards:

- Use the real user path: the real exe, the real `WGPU_BACKEND` variable, real window messages. No test-only code paths or flags.
- Capture the action and the state it produced: a screenshot before and after a resize, not only after.
- Check side effects as well as pixels: stdout lines (GPU, model loaded and its counts), an empty stderr, and the exit code after close.
- When a change touches backend-specific code (surface, formats, present), prove it on both `vulkan` and `dx12`.
- Report anything you could not drive as not verified, with the reason. Never count a different path as proof.

## Cleanup

```powershell
pwsh -NoProfile -File $v cleanup -Run $run
```

This stops the renderer only if it is still the process this run started (same PID and start time). It never kills by process name, and never deletes the run folder. Run it after every run, failed ones too. The evidence stays in `target/verify/`. Note that `cargo clean` deletes it.

## Helpers

`scripts/verify.ps1` is the only helper script. `compare`, `furnace`, `shadow` and `reference` also run the dev tool `imgcheck` (crate `tools/imgcheck`) for the FLIP score, the furnace measurement, the shadow regions, and the reference's tone mapping and auto exposure. The helper's commands are: `build`, `launch`, `doctor`, `title`, `screenshot`, `resize`, `minimize`, `restore`, `close`, `cleanup`, `key`, `drag`, `capture`, `compare`, `bench`, `imports`, `furnace`, `shadow` and `reference`. `capture`, `compare`, `bench`, `imports`, `furnace`, `shadow` and `reference` need no window and no unlocked desktop. `bench`, `imports` and `reference -Render` (for the path tracer) drive `target/release/rust_gpu_renderer.exe`, and the other commands drive the debug exe. `launch`, `capture`, `furnace`, `shadow` and `reference` run `cargo build` first, so they never run an exe older than the source. Usage examples are in the comment at the top of the script. It needs PowerShell 7 (`pwsh`) on Windows, and an unlocked desktop, because screenshots copy pixels from the screen. `key` and `drag` send real input to the whole desktop with `SendInput`, so they also need a desktop nobody else is using: they wait for 1 second without input before they start.
