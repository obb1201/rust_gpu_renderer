# Capture

With `--capture <out.png>`, the renderer opens no window. It draws one frame of the teapot into an offscreen texture, saves it as a PNG and exits with code 0. The same flags give the same image on every run, so later changes can be checked against a saved known-good frame, the golden image `tests/golden/teapot.png` (Vulkan, `--size 800x600`, default camera).

## Sub-features

- `capture-png` writes a PNG of the given size that shows the whole teapot, lit and centred, and prints `Saved <path> (WxH)`.
- `capture-deterministic` gives a byte-identical image when run twice with the same flags on the same backend.
- `capture-backends` gives the same image (at most 0.001 changed) on `vulkan` and `dx12`.
- `capture-golden` matches `tests/golden/teapot.png` at `--size 800x600`.
- `capture-args` rejects bad arguments with a one-line usage error on stderr and exit code 2: `--size` without `--capture` or `--bench`, `--capture` with no path, a bad value such as `--size 0x600`, and an unknown flag such as `--time 1` (the scene has no clock). A failed capture (for example, the output folder doesn't exist) prints the error on stderr and exits 1.
- `capture-sponza` draws the Khronos Sponza scene (`--scene assets/external/sponza/Sponza.gltf`, fetched by `scripts/fetch-assets.ps1`) from a fixed pose inside the atrium, and matches the golden image `tests/golden/sponza-textured.png` (Vulkan, `--size 1280x720 --camera 1,-0.35,0,-90,5`).

- `capture-flip`: `compare` scores every same-size pair with NVIDIA FLIP (`meanFlip`, `p99Flip`), which sees brightness and colour changes that `changedFraction` misses. Limits for phase 2: same backend and build, mean FLIP at most 0.001; Vulkan against DX12, at most 0.02.
- `capture-tone` applies `--tonemap none|reinhard|aces|agx` and `--exposure EV` to the capture. The defaults are `agx` and 0. `--tonemap none --exposure 0` draws the same picture as before HDR.

## How to get to it (user POV)

- Run `cargo run -- --capture out.png --size 800x600` (or the exe in `target/debug/` with the same flags). Set `WGPU_BACKEND` to choose the backend, as in window mode.

## Driving it with verify.ps1

Preconditions:

- `pwsh -NoProfile -File $v build` succeeded after your last source change. No desktop or window is needed.

- **Capture.** Run `$run = pwsh -NoProfile -File $v capture -Out <scratch>\vk1.png -Backend vulkan -Size 800x600 | Select-Object -Last 1`. Exit code 0. `$run\stdout.txt` holds `Using GPU: ... | Vulkan`, `Loaded ... 3644 vertices, 6320 triangles` and `Saved ... (800x600)`. `$run\stderr.txt` is empty and `$run\exitcode.txt` is `0`.
- **Check by eye.** Open the PNG with the Read tool. You should see the whole teapot from the side (handle on the left, spout on the right), orange-tan, centred, lit from one side, on a blue-grey background of `(70, 70, 91)` (AgX; `(63, 63, 80)` with `--tonemap none`).
- **Same twice.** Capture again to `vk2.png` with the same flags. Run `pwsh -NoProfile -File $v compare -A <scratch>\vk1.png -B <scratch>\vk2.png`. `exactDifferentPixels` is 0 and the exit code is 0.
- **Same on DX12.** Capture with `-Backend dx12` to `dx12.png`. Run `compare -A vk1.png -B dx12.png -MaxFraction 0.001`. The exit code is 0. On the RTX 3090 the two backends gave byte-identical teapots (`exactDifferentPixels: 0`, 2026-12-19).
- **Golden.** Run `compare -A tests\golden\teapot.png -B <scratch>\vk1.png -MaxFraction 0.001`. `exactDifferentPixels` is 0 on Vulkan and DX12 (the golden was recaptured on 2026-12-19, when the spin was removed and AgX became the default tone curve). Any changed pixel is a real change. A PR that changes the picture on purpose replaces the golden image and says so.
- **Grid.** Capture with `-ExtraArgs --grid,3`. stdout has `Grid: 3 x 3 = 9 instances`. Open the PNG: 9 teapots in a 3x3 grid, all facing the same way. With `-ExtraArgs --grid,1` the PNG matches a capture without the flag with `exactDifferentPixels` 0.
- **Sponza.** Run `pwsh -File scripts/fetch-assets.ps1` once (it downloads nothing when the files are already there and verified). Then `$run = pwsh -NoProfile -File $v capture -Out <scratch>\sponza.png -Backend vulkan -Size 1280x720 -Camera 1,-0.35,0,-90,5 -ExtraArgs --scene,assets/external/sponza/Sponza.gltf | Select-Object -Last 1`. stdout has `Images: 69 decoded in <ms> ms, 380.3 MB with mips`, then `Materials: 25 (24 with normal maps, 24 with metallic-roughness, 0 with occlusion, 0 emissive), tangents: 102 from file, 0 generated`, and then `Loaded assets/external/sponza/Sponza.gltf: 103 meshes, 192496 vertices, 262267 triangles`, and stderr is empty. Open the PNG: the view looks down the atrium through a big arch, textured: sandstone walls, columns and arches, a tiled floor, red, green and blue curtains with gold patterns (upright, not mirrored), the lion head relief upright on the far wall, and ivy on the columns, flower pots and hanging chains, all lit from one side. Zoom into the ivy (for example a 3x crop around pixels 300..580, 420..640): there are gaps between the leaves, not grey squares. Run `compare -A tests\golden\sponza-textured.png -B <scratch>\sponza.png`: `exactDifferentPixels` is 0 on Vulkan. With `-Backend dx12` and `-MaxFraction 0.001` it passes, but only just: on the RTX 3090 with AgX, `changedFraction` 0.000895 and 368934 pixels differ at all (0.000697 with `--tonemap none`; with DXC since PR 2.0, 368902 pixels from the debug exe and 368923 from the release exe, mean FLIP 0.0087), because the two drivers filter textures (anisotropic filtering) slightly differently.

- **Far floor, no sparkle.** Capture Sponza the same way with `-Camera 1,-0.48,0,-90,-1` (low, looking down the long floor at a grazing angle). Open the PNG and zoom into the far floor (for example a 3x crop around pixels 460..820, 355..445): it is smooth, with clean tile seams and no salt-and-pepper noise. That is what mipmaps and anisotropic filtering buy. A still frame only stands in for the window check (fly to the far end and watch the floor), which needs a desktop.
- **Tone curves.** Capture Sponza at the golden pose once per curve and exposure, adding `-ExtraArgs --scene,assets/external/sponza/Sponza.gltf,--tonemap,<curve>,--exposure,<EV>` with `<curve>` each of `none`, `reinhard`, `aces`, `agx`. `--tonemap agx --exposure 0` (the default) matches `sponza-textured.png` with `exactDifferentPixels` 0 on Vulkan. Open the others and check, on the RTX 3090 (2026-12-19): at EV 0, `reinhard` is a little darker and flatter than `none` (image mean 50.0 against 51.8 out of 255; it maps 1 to 0.5); `aces` is much darker (mean 26.5) with deep, saturated curtains and near-black shadows; `agx` is a touch brighter than `none` (mean 54.5) and less saturated. This scene has no light brighter than 1 yet (diffuse light times a colour of at most 1; the brightest pixel at EV 0 is 178), so roll-off only shows at higher exposure: at `--exposure 3`, `none` clips 99% of the sunlit floor (pixels 560..760, 600..715) to flat 255, while `reinhard`, `aces` and `agx` clip none of it and keep the tile pattern. At EV +1.5 `none` clips only 0.01% of the image.
- **Bad arguments.** Run the exe with `--size 800x600`, with `--capture` alone and with `--capture x.png --time 1`. Also `--scene model.glb` (only `.gltf` and `.obj` are read), `--tonemap filmic` and `--exposure NaN`. Each prints one `error: ... usage: ...` line on stderr and exits with code 2.
- **Proof.** Keep each run folder (`stdout.txt`, `stderr.txt`, `exitcode.txt`, the PNG copy) and the `compare` JSON.

## Gotchas

- A Sponza capture takes about 7 seconds in a debug build: building the mip chains runs in our own crate, which a debug build does not optimise. Dependencies (the JPEG decoder) are optimised even in debug builds, see `Cargo.toml`.
- A 0 is only proof when the two files came from separate runs. `compare` does see small changes: a capture at `-Camera 0,2,6,0.02,-18.43` against the golden (the camera turned 0.02 degrees) gave `exactDifferentPixels` 13974 and `changedFraction` 0.00046.
- `pwsh -File verify.ps1 capture ... -ExtraArgs --scene,C:/full/path.gltf` fails with `Missing an argument for parameter 'ExtraArgs'`: `pwsh -File` reads a value that starts with `-` and holds a colon as a `-name:value` flag. Relative paths work. For a full path write `-ExtraArgs:--scene,C:/full/path.gltf` (`bench` and `launch` too), or call the script inside PowerShell as `& $v capture ... -ExtraArgs "--scene,C:/full/path.gltf"`.
- `compare` needs `target/debug/imgcheck.exe`; `build` makes it. FLIP treats `-A` as the reference, so put the golden or the older image first.
- `changedFraction` ignores differences of 24 or less per channel, so it can be 0 while the images still differ slightly. Use `exactDifferentPixels` when you need "truly identical".
- `-Out` is turned into a full path from your current folder, because the exe runs in the repo folder. An `-Out` in a folder that doesn't exist makes the capture fail with exit code 1.
- The capture uses an `Rgba8UnormSrgb` texture. The window uses an sRGB surface format too, so a capture and a window screenshot have the same colours. A background near `(16, 16, 27)` (AgX) or `(13, 13, 20)` (`none`) means the sRGB conversion was lost.
- A different GPU or driver can round some pixels differently. The golden image was made on an RTX 3090 with driver 617.24. On other hardware, expect a small `changedFraction` rather than 0.
