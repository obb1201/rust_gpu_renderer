# Bench and GPU timing

When the GPU supports timestamp queries, the renderer asks it to write its clock at the start and end of each render pass, and reads the numbers back a frame or more later without making the CPU wait. With `--bench <frames>`, the renderer opens no window. It draws 60 warm-up frames that are not counted, then `<frames>` frames offscreen, waiting for the GPU after each one, and prints how long they took. The window frame rate can't measure speed, because vsync holds it near 60 FPS. This probe is what every later PR's perf check uses.

## Sub-features

- `bench-output` prints exactly these lines after the usual `Using GPU: ...` and `Loaded ...` lines, then exits with code 0. Every number has 4 decimals:
  - `bench: <frames> frames at WxH on <gpu label>`
  - `gpu frame ms: median X p95 Y max Z` (from the first pass's begin to the last pass's end)
  - `gpu pass main ms: median X p95 Y max Z` and `gpu pass tonemap ms: median X p95 Y max Z` (one line per pass, in frame order: `main` draws the scene into the HDR texture, `tonemap` writes the output; since P7)
  - `cpu frame ms: median X p95 Y max Z` (from just before `draw` to when the GPU has finished the frame)
- `bench-heater` (since 3.0) prints `Bench heater: 20000 iterations after each frame` before the `bench:` line. After each frame is done and timed, an ALU-only compute pass (about 1 ms on the RTX 3090) keeps the GPU busy, outside every timed pass, so its clock does not drop between frames while other programs load the CPU. `--no-heater` turns it off (and is an error without `--bench`); use it to compare with builds older than 3.0, which have no heater. Measured on 2026-12-23 while `--reference` loaded all 16 CPU threads, Sponza golden pose, 2560x1440, Vulkan, 3 alternating runs: GPU frame median 0.4905 to 0.4946 ms with the heater, 0.5356 to 0.5376 ms without (p95 up to 0.757).
- `bench-unsupported` prints `gpu frame ms: unsupported` (and no pass lines) when the adapter has no `TIMESTAMP_QUERY`, and still exits 0.
- `bench-reacts` gives a lower GPU median at a smaller size: more pixels means more clearing and depth testing.
- `bench-args` rejects bad arguments with one `error: ... usage: ...` line on stderr and exit code 2: `--bench` with no count, `--bench 0`, `--bench 10 --time 1` (an unknown flag) and `--bench 10 --capture a.png`.
- `title-gpu` puts ` | GPU 0.12 ms` after the FPS part of the window title (the average GPU frame time over the same second as the FPS, 2 decimals), followed by ` | <tone curve>` (since P7, for example ` | agx`, the default). The start of the title and the `FPS (... ms)` part are unchanged. Without timestamp support the GPU part is left out.

## How to get to it (user POV)

- Run `cargo run --release -- --bench 600 --size 2560x1440` (or `target\release\rust_gpu_renderer.exe` with the same flags). Set `WGPU_BACKEND` to choose the backend. `--size` defaults to 800x600.
- Run the app with no flags and read the window title.

## Driving it with verify.ps1

Preconditions:

- No desktop or window is needed for `bench`. It runs `cargo build --release` itself.

- **Bench.** Run `pwsh -NoProfile -File $v bench -Backend vulkan -Size 2560x1440 -Frames 600 -Runs 5`. The exit code is 0. The JSON has non-zero `gpuMedianOfMedians` and `cpuMedianOfMedians`, and five `gpuMedians`. The JSON covers only the whole frame; the per-pass medians are in the `bench-<i>.txt` files. The last line is the run folder. Each `bench-<i>.txt` in it holds the five lines above, and each `bench-<i>-stderr.txt` is empty. Repeat with `-Backend dx12`.
- **Reacts to the work.** Run the same with `-Size 640x360`. Its `gpuMedianOfMedians` must be lower than at 2560x1440 by more than both spreads. Measured on the RTX 3090 (Vulkan): 0.0041 ms at 640x360, 0.0102 ms at 2560x1440 and 0.0512 ms at 7680x4320.
- **Bad arguments.** Run the exe with each of the four cases in `bench-args`. Each exits with code 2.
- **Title.** `launch`, then `title` twice 2 seconds apart. Both contain `FPS` and `GPU <ms> ms` with a non-zero value. Then `close` (exit code 0) and `cleanup`. Do this on `vulkan` and `dx12`.
- **Proof.** Keep the bench run folder and the JSON. For the title, keep the launch run folder.

Teapot baselines, RTX 3090, driver 617.24, 2560x1440, 600 frames, 5 runs (2026-12-18):

| Backend | GPU median of medians | GPU spread | CPU median of medians | CPU spread |
|---|---|---|---|---|
| vulkan | 0.0102 ms | 0 | 0.2097 ms | 0.0158 ms |
| dx12 | 0.0082 ms | 0 | 0.2907 ms | 0.0266 ms |

Heavier baseline for later PRs, 100 teapots (`-ExtraArgs --grid,10`), same settings (2026-12-18, P3): vulkan GPU median of medians 0.0553 ms, spread 0, CPU 0.2397 ms.

Sponza baseline (2026-12-18, P5), same settings plus `-Camera 1,-0.35,0,-90,5 -ExtraArgs --scene,assets/external/sponza/Sponza.gltf`:

| Backend | GPU median of medians | GPU spread | CPU median of medians | CPU spread |
|---|---|---|---|---|
| vulkan | 0.1055 ms | 0.0103 ms | 0.2703 ms | 0.0368 ms |
| dx12 | 0.1009 ms | 0.0010 ms | 0.3432 ms | 0.0640 ms |

At 640x360 Sponza takes 0.0246 ms on Vulkan, so at 2560x1440 most of the time grows with the pixel count.

Textured Sponza baseline (2026-12-19, P6: base colour textures with mipmaps, 16x anisotropic filtering, masked plants), same settings. This is the parent number for P7:

| Backend | GPU median of medians | GPU spread | CPU median of medians | CPU spread |
|---|---|---|---|---|
| vulkan | 0.1157 ms | 0.0102 ms | 0.3301 ms | 0.0277 ms |
| dx12 | 0.1178 ms | 0.0052 ms | 0.4294 ms | 0.0321 ms |

P5 re-measured in the same sitting, right before: vulkan 0.0963 ms (spread 0.0133), dx12 0.1004 ms (spread 0.0010). Two more back-to-back Vulkan pairs gave P5 0.1014 / P6 0.1147 and P5 0.1055 / P6 0.1075. Texturing costs roughly 0.01 to 0.02 ms (10 to 20%) at this pose. The teapot is unchanged at 0.0102 ms on Vulkan.

HDR and tone mapping baseline (2026-12-19, P7: `Rgba16Float` scene target plus a full-screen tone mapping pass, defaults `none` and EV 0), same settings. The parent (P6, `75be47a`) was built in a `git worktree` and the two release exes were run alternately, parent then P7, five times each, one run per call (the per-pass medians come from the bench text, not the `verify.ps1` JSON):

| Backend | Line | P6 median (spread) | P7 median (spread) |
|---|---|---|---|
| vulkan | gpu frame | 0.1055 (0.0103) | 0.1853 (0.0154) |
| vulkan | gpu pass main | 0.1055 (0.0103) | 0.1505 (0.0134) |
| vulkan | gpu pass tonemap | - | 0.0266 (0.0010) |
| vulkan | cpu frame | 0.3267 (0.0206) | 0.4200 (0.0264) |
| dx12 | gpu frame | 0.1075 (0.0102) | 0.1741 (0.0082) |
| dx12 | gpu pass main | 0.1075 (0.0102) | 0.1464 (0.0082) |
| dx12 | gpu pass tonemap | - | 0.0256 (0.0010) |
| dx12 | cpu frame | 0.4249 (0.0082) | 0.5189 (0.0143) |

The main pass grew by about 0.04 ms because the scene target now has 8 bytes per pixel instead of 4: with the HDR format switched to `Rgba8Unorm` as a test (everything else the same), the main pass went back to 0.107 to 0.117 ms, the parent's level. `Rg11b10Ufloat` (4 bytes, float, needs the `RG11B10UFLOAT_RENDERABLE` feature) gave 0.112 to 0.122 ms, but 27% of Sponza pixels and 98% of teapot pixels moved by 1 or 2 levels. The whole frame is also about 0.008 ms longer than the two passes added up. That gap is likely the barrier between them, where the GPU finishes writing the HDR texture before the tone mapping pass reads it (not measured on its own).

Sky pass (2026-12-20, PR 2.5): the sky is drawn last in the main pass, only where no surface is, so it has no line of its own; its cost is the main pass difference against the parent (`engine/phase2`, `a9e46ed`, release, five alternating runs, 2560x1440, 600 frames). With the whole screen sky (`--camera 0,10,0,280,47.9`, teapot out of view; three runs each) the main pass went from 0.0092 to 0.0502 ms on Vulkan and from 0.0072 to 0.0502 ms on DX12: the sky costs about 0.04 ms at most. At the default teapot pose, 0.0522 to 0.0840 (Vulkan) and 0.0543 to 0.0932 (DX12). At the Sponza golden pose, where no sky shows, the main pass did not move: 0.2191 to 0.2181 (Vulkan), 0.2232 to 0.2263 (DX12, inside the 5% rule).

## Gotchas

- Vulkan Sponza medians move between batches by more than one batch's spread: three P5 batches in one sitting gave 0.0963, 0.1014 and 0.1055 ms, and in the first the five runs fell steadily from 0.1055 to 0.0922. When a PR lands within a step or two of its limit, run another parent-then-PR pair and report every batch. DX12 is much steadier (spread about 0.001 ms).
- `pwsh -File verify.ps1 ... -ExtraArgs --scene,C:/path/Sponza.gltf` fails with "Missing an argument for parameter 'ExtraArgs'": with `-File`, an argument that starts with `-` and holds a `:` is read as `-name:value`. Use a relative path, or call the script through `pwsh -Command "& 'verify.ps1' bench ... -ExtraArgs '--scene','C:/path/Sponza.gltf'"` (needed to bench a `git worktree` of the parent against this checkout's Sponza).

- On the RTX 3090 the GPU clock reports 1 ns per tick, but the timestamps move in steps of 1024 ns (seen in the raw values). So every GPU time is a whole number of 1.024 µs steps, and the teapot frame is only about 10 steps long. That is why the GPU spread is 0: every run lands on the same step. A change smaller than one step (about 10% of the teapot frame) can't be seen. Heavier scenes will have many more steps.
- The CPU median drifts between batches more than within one: on Vulkan at 2560x1440, one batch gave 0.1658 ms and another, three minutes later, 0.2097 ms, while each batch's own spread was under 0.03 ms. The GPU median did not move. Compare CPU numbers only within one sitting, and run the two sides back to back.
- The GPU time is much smaller than the CPU time. The CPU time includes recording, submitting and waiting for the GPU, so for the teapot it is mostly fixed driver overhead.
- The window title's GPU time can read higher than bench (for example 0.04 ms instead of 0.01 ms). The window draws only 60 frames a second, and the GPU likely lowers its clocks between frames. Bench keeps it busy. Use bench for comparisons, not the title.
- Every bench frame draws the same view: the pose you gave, or the default one. Until 2026-12-19 the scene spun through about one full turn during a run, so older numbers (P2 to P7) average many views and do not compare with newer ones. At the Sponza golden pose, 2560x1440 on Vulkan, measured back to back in one sitting: the spinning build gave main pass 0.153 ms (median) and 0.189 ms (p95); the still build gives 0.182 to 0.186 ms. The still golden view costs about what the slowest views of the turn cost. The default pose, which looks at the whole building from outside, gives a main pass of about 0.034 to 0.039 ms.
- Use the release build for numbers you compare. A debug build makes the CPU numbers much larger.
- In window mode, a frame that starts while the last timing result is still waiting to be read is not timed. So the title averages fewer samples than frames. That is on purpose: the CPU never waits for the GPU.
- PowerShell variable names ignore case, so a local `$frames` in `verify.ps1` would be the `-Frames` parameter. Use other names.
