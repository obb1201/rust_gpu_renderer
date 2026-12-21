# Single exe: nothing to install

The release exe must run on a clean Windows PC with nothing installed (`CLAUDE.md`, "Nothing to install"). The MSVC C runtime is linked into it (`+crt-static` in `.cargo/config.toml`), and DX12 compiles shaders with the DXC built into it (wgpu's `static-dxc` feature), so it needs no `vcruntime140.dll`, `msvcp140.dll` or `dxcompiler.dll`. Since PR 2.0.

## Sub-features

- `exe-imports` the release exe imports only DLLs that ship with Windows (for example `kernel32.dll`, `user32.dll`, `dxgi.dll`, the `api-ms-win-*` sets) or with the GPU driver (`vulkan-1.dll`, `opengl32.dll`).
- `exe-alone` the release exe, copied alone into an empty folder, captures Sponza when given the scene's full path.
- `dx12-dxc` DX12 compiles shaders with the built-in DXC, not FXC. `WGPU_DX12_COMPILER=fxc` (or `dxc`, `staticdxc`, `auto`) still overrides it, for comparisons.

## How to get to it (user POV)

- Copy `target\release\rust_gpu_renderer.exe` to another folder or PC and run it.

## Driving it with verify.ps1

Preconditions: none. `imports` builds the release exe itself.

- **Imports.** Run `pwsh -NoProfile -File $v imports`. It builds the release exe, then prints JSON: `exe`, `sizeBytes`, `imports` (every DLL in the import and delay-load tables, lower case, sorted) and `disallowed`. The exit code is 0 and `disallowed` is empty. `imports` has no `vcruntime140.dll`, `msvcp140.dll`, `dxcompiler.dll` or `api-ms-win-crt-*` (the UCRT is linked in too). `-ExePath <exe>` checks another exe without building, for example a build of an older commit.
- **Alone in a folder.** Copy the release exe into a new, empty folder. In that folder, with `$env:PATH = 'C:\Windows\System32;C:\Windows'` and `$env:WGPU_BACKEND` set to `dx12`, then `vulkan`, run `.\rust_gpu_renderer.exe --capture sponza.png --size 1280x720 --camera 1,-0.35,0,-90,5 --scene <repo>/assets/external/sponza/Sponza.gltf`. Each run exits 0 and saves the PNG, and the PNGs `compare` with `tests/golden/sponza-textured.png` as in [capture.md](./capture.md).
- **DXC in use.** In the same folder, run the DX12 capture with `$env:RUST_LOG = 'wgpu_hal::dx12::instance=debug'`. stderr has `Using static DXC for shader compilation`. wgpu logs the compiler at debug level, so `RUST_LOG=info` does not show it. With `$env:WGPU_DX12_COMPILER = 'fxc'` the line says `Using FXC for shader compilation`.
- **Proof.** Keep the `imports` JSON and the capture output.

## Gotchas

- vcruntime140.dll is in `System32` on most developer PCs, so a run on this PC can't prove the exe works without it. The `imports` check is the proof.
- Building needs network access once: `mach-dxcompiler-rs` downloads its prebuilt static DXC library with `curl` and checks its SHA-256. It picks the static-CRT build because `.cargo/config.toml` sets `+crt-static`.
- The exe is about 31 MB (32,726,016 bytes on 2026-12-20, against 9,771,520 before): DXC is about 23 MB of it.
