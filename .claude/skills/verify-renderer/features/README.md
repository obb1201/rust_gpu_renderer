# Renderer verification map

This folder is the maintained source for verifying what a user of `rust_gpu_renderer` can see and do. Read this index before you drive the app, then use the matching feature file as the recipe. The harness is `scripts/verify.ps1`, described in [../SKILL.md](../SKILL.md). Below, `$v` is its path and `$run` is the run folder that `launch` prints.

## Baseline preconditions

- Windows, PowerShell 7 (`pwsh`), a GPU with Vulkan and DX12 drivers, and an unlocked desktop (screenshots copy from the screen).
- `pwsh -NoProfile -File $v build` succeeded after your last source change.
- No renderer from an earlier run of yours is still running. If one is, `close` it first (see Gotchas).
- Model: `assets/teapot.obj`, the Utah teapot, 3644 vertices and 6320 triangles.
- The sky photo is in `assets/external/sky/` (run `pwsh -File scripts/fetch-assets.ps1` once; a second run downloads nothing). Without it the renderer falls back to a flat sky and the golden images do not match.
- For screenshot checks, launch with `-ExtraArgs --env,uniform:2000` (a flat grey sky), so `coveredFraction` and `bbox` measure the teapot, not the sky photo.

## Driving conventions

- Start every recipe with a fresh `launch` and a passing `doctor`.
- Give the backend explicitly (`-Backend vulkan` or `-Backend dx12`) unless the recipe tests `default`.
- One instance per run folder. Pass the same `-Run $run` to every command of that recipe.
- End every recipe with `close`, then `cleanup`, even after a failure.

## Proof and skip reporting

- Report the run folder, the backend, and the feature and sub-feature IDs you covered.
- UI proof is a PNG you have looked at (Read tool) plus its `.json` numbers.
- Process proof is `stdout.txt`, an empty `stderr.txt`, and the `close` exit code.
- If a step can't be driven (for example the `gl` backend fails on this machine), report it as not verified, with the command and its output. Don't count another backend as proof.

## Features

- [Startup and backend choice](./startup-and-backend.md): GPU and backend chosen with `WGPU_BACKEND`, the stdout lines, the title with GPU, backend and FPS.
- [Teapot render](./teapot-render.md): the teapot is drawn lit, centred, and still.
- [Window resize and minimize](./window-resize.md): the image follows the new window size without stretching, and minimize/restore doesn't crash or freeze.
- [Close](./close.md): the X button ends the app cleanly with exit code 0.
- [Capture](./capture.md): `--capture` draws one frame to a PNG without a window, the same on every run and on Vulkan and DX12, and it matches the golden image `tests/golden/teapot.png`.
- [Camera](./camera.md): the fly camera (WASD, QE, Shift, right-drag look, wheel speed), driven with real input by `key` and `drag`, plus `--camera` for a start pose in every mode.
- [Single exe](./single-exe.md): the release exe imports only Windows and GPU-driver DLLs (`imports`), runs alone in an empty folder, and compiles DX12 shaders with its built-in DXC.
- [White furnace](./furnace.md): white spheres under a uniform sky look like the sky (`furnace`), so sky light neither gains nor loses energy.
- [Sun shadow](./shadow.md): the sunlit floor patch keeps its light and the floor under the arcades loses most of it (`shadow`); plants cast cut-out shadows.
- [Bench and GPU timing](./bench.md): `--bench` times frames offscreen with GPU timestamps and prints median, p95 and max; the window title shows the GPU frame time. A GPU heater keeps the clock up between frames.
- [Reference score](./reference.md): `--reference` renders a frame with the CPU path tracer, and `reference` scores six Sponza poses against it with FLIP, at EV100 15 and auto-exposed.
- [Bloom](./bloom.md): `--bloom K` mixes a blurred copy of the frame in after TAA; `--bloom 0` draws 4.2's frame, the B key steps K in the window.
- [Temporal anti-aliasing](./taa.md): `taa` scores TAA and `--aa off` against our own 2x2 supersampled frame, still at three poses and in motion (a slow pan and a sideways walk past columns), for error, flicker and how fast uncovered pixels settle.
