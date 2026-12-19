# Capture

With `--capture <out.png>`, the renderer opens no window. It draws one frame of the teapot into an offscreen texture, with the animation clock set to `--time` seconds, saves it as a PNG and exits with code 0. The same flags give the same image on every run, so later changes can be checked against a saved known-good frame, the golden image `tests/golden/teapot.png` (Vulkan, `--size 800x600 --time 1`).

## Sub-features

- `capture-png` writes a PNG of the given size that shows the whole teapot, lit and centred, and prints `Saved <path> (WxH, t=T)`.
- `capture-deterministic` gives a byte-identical image when run twice with the same flags on the same backend.
- `capture-backends` gives the same image (at most 0.001 changed) on `vulkan` and `dx12`.
- `capture-golden` matches `tests/golden/teapot.png` at `--size 800x600 --time 1`.
- `capture-args` rejects bad arguments with a one-line usage error on stderr and exit code 2: `--size` or `--time` without `--capture`, `--capture` with no path, a bad value such as `--time abc` or `--size 0x600`, and an unknown flag. A failed capture (for example, the output folder doesn't exist) prints the error on stderr and exits 1.

## How to get to it (user POV)

- Run `cargo run -- --capture out.png --size 800x600 --time 1` (or the exe in `target/debug/` with the same flags). Set `WGPU_BACKEND` to choose the backend, as in window mode.

## Driving it with verify.ps1

Preconditions:

- `pwsh -NoProfile -File $v build` succeeded after your last source change. No desktop or window is needed.

- **Capture.** Run `$run = pwsh -NoProfile -File $v capture -Out <scratch>\vk1.png -Backend vulkan -Size 800x600 -Time 1 | Select-Object -Last 1`. Exit code 0. `$run\stdout.txt` holds `Using GPU: ... | Vulkan`, `Loaded ... 3644 vertices, 6320 triangles` and `Saved ... (800x600, t=1)`. `$run\stderr.txt` is empty and `$run\exitcode.txt` is `0`.
- **Check by eye.** Open the PNG with the Read tool. You should see the whole teapot, orange-tan, centred, lit from one side, on a blue-grey background of about `(63, 63, 80)`.
- **Same twice.** Capture again to `vk2.png` with the same flags. Run `pwsh -NoProfile -File $v compare -A <scratch>\vk1.png -B <scratch>\vk2.png`. `exactDifferentPixels` is 0 and the exit code is 0.
- **Same on DX12.** Capture with `-Backend dx12` to `dx12.png`. Run `compare -A vk1.png -B dx12.png -MaxFraction 0.001`. The exit code is 0. On the RTX 3090 both backends gave a byte-identical image (`exactDifferentPixels: 0`).
- **Golden.** Run `compare -A tests\golden\teapot.png -B <scratch>\vk1.png`. `exactDifferentPixels` is 0. A PR that changes the picture on purpose replaces the golden image and says so.
- **Grid.** Capture with `-ExtraArgs --grid,3`. stdout has `Grid: 3 x 3 = 9 instances`. Open the PNG: 9 teapots in a 3x3 grid, all facing the same way. With `-ExtraArgs --grid,1` the PNG matches the golden image with `exactDifferentPixels` 0.
- **Bad arguments.** Run the exe with `--size 800x600`, with `--capture` alone and with `--capture x.png --time abc`. Each prints one `error: ... usage: ...` line on stderr and exits with code 2.
- **Proof.** Keep each run folder (`stdout.txt`, `stderr.txt`, `exitcode.txt`, the PNG copy) and the `compare` JSON.

## Gotchas

- A 0 is only proof when the two files came from separate runs. `compare` does see small changes: a capture at `-Time 1.01` against one at `-Time 1` (the teapot turned 0.6 degrees) gave `exactDifferentPixels` 8140 and `changedFraction` 0.000515.
- `changedFraction` ignores differences of 24 or less per channel, so it can be 0 while the images still differ slightly. Use `exactDifferentPixels` when you need "truly identical".
- `-Out` is turned into a full path from your current folder, because the exe runs in the repo folder. An `-Out` in a folder that doesn't exist makes the capture fail with exit code 1.
- The capture uses an `Rgba8UnormSrgb` texture. The window uses an sRGB surface format too, so a capture and a window screenshot have the same colours. A background near `(13, 13, 20)` means the sRGB conversion was lost.
- A different GPU or driver can round some pixels differently. The golden image was made on an RTX 3090 with driver 617.24. On other hardware, expect a small `changedFraction` rather than 0.
