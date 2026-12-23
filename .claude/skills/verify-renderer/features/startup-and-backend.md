# Startup and backend choice

When the user starts the renderer, it picks a GPU and a graphics backend (Vulkan, DX12, or whatever wgpu picks when none is set), prints which one it uses and how big the loaded model is, and shows the GPU, backend and frame rate in the window title.

## Sub-features

- `start-stdout` prints `Using GPU: <name> | <Backend> [| driver <v>]` and `Loaded <path>: 1 mesh, 3644 vertices, 6320 triangles`.
- `start-title` sets the title to `Rust GPU Renderer | <GPU> | <Backend> | <n> FPS (<ms> ms)`, updated once a second.
- `backend-vulkan` uses Vulkan when `WGPU_BACKEND=vulkan`.
- `backend-dx12` uses DX12 when `WGPU_BACKEND=dx12`.
- `backend-default` starts with no `WGPU_BACKEND` set, on whatever wgpu picks.

## How to get to it (user POV)

- Run `cargo run` (no variable set).
- Run `$env:WGPU_BACKEND="vulkan"; cargo run` or `$env:WGPU_BACKEND="dx12"; cargo run` in PowerShell.

## Driving it with verify.ps1

Preconditions:

- Baseline preconditions from the index hold, and the build is fresh.

- **Launch on Vulkan.** Run `$run = pwsh -NoProfile -File $v launch -Backend vulkan | Select-Object -Last 1`. The last line it prints before the run folder is `ready: title='Rust GPU Renderer | ... | Vulkan | ... FPS (...)'`.
- **Doctor.** Run `pwsh -NoProfile -File $v doctor -Run $run`. Exit code 0. `stdout` holds `Using GPU: ... | Vulkan` and `Loaded ...teapot.obj: 1 mesh, 3644 vertices, 6320 triangles`.
- **Title updates.** Run `pwsh -NoProfile -File $v title -Run $run` twice, two seconds apart. Both contain `| Vulkan |` and `FPS`. The FPS number can change between the two.
- **Close.** Run `close`, then `cleanup` (see [close.md](./close.md)).
- **Repeat on DX12.** Do the same with `-Backend dx12`. The title and stdout say `Dx12`. DX12 does not report a driver version, so there is no `driver` part.
- **Default.** Do the same with `-Backend default`. It starts and the title names some backend. Write down which one.
- **Proof.** For each backend, keep `stdout.txt` and the doctor JSON from its run folder.

## Gotchas

- The FPS is capped at the monitor's refresh rate (about 60), because the present mode is Fifo (vsync). An FPS near 60 is normal, not a slowdown.
- `launch` sets `WGPU_BACKEND` only for the renderer it starts. Your own shell's `WGPU_BACKEND` doesn't matter, and the helper doesn't change it.
- A backend that can't start shows up as `NOT READY`, with a panic message in `stderr.txt` (for example `no GPU adapter found`). Report that as a failure of that backend. Don't fall back to another one.
- The backend name in the title is Rust's `Debug` spelling: `Vulkan`, `Dx12`, `Gl`.
- Since PR 3.1 the window opens only after the probe bake: about 7 s for the teapot in the debug exe. The stdout line `Probes: ... baked in X ms` comes before the title shows FPS.
