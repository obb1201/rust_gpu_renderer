# Reference score: our frame against a path-traced ground truth

Since phase 3 PR 3.0 the renderer has a second way to draw a frame: `--reference <out.png> --spp N` renders it on the CPU with a hand-written path tracer (`src/trace.rs`). It uses the same triangles, textures, materials, sky and sun as `--capture`, and adds what the GPU renderer leaves out: the sky hidden by geometry, and light that bounces. So the gap between the two is what the renderer still gets wrong about light. `verify.ps1 reference` measures that gap at six Sponza poses, and every phase 3 PR that changes the look must not make a pose worse by more than the reference's own noise (0.015).

## Sub-features

- `reference-render` `--reference out.png --spp N --size WxH` prints `Path tracer: ... ready in X ms`, progress lines `Reference: k/h rows after X s`, `Reference: WxH, N samples per pixel, rendered in X s`, and `Saved out.png, out.hdr, out.emul.hdr (WxH)`, then exits 0. `out.hdr` is all light, `out.emul.hdr` the renderer's light model (hard sun with its shadow, sky without occlusion, no bounces), both raw HDR, pre-exposed by `--ev100`. `out.png` is `out.hdr` through the renderer's tone curve.
- `reference-deterministic` the same flags give byte-identical files (each pixel has its own fixed random sequence).
- `reference-args` `--spp 0`, `--spp` without `--reference`, `--reference r.jpg`, and `--reference` with `--capture` or `--bench` each exit with code 2.
- `reference-score` `verify.ps1 reference` prints mean FLIP per pose at EV100 15 and auto-exposed, and fails against `-BaseScores` when a pose got worse by more than 0.015. Measured on 2026-12-23 (RTX 3090, reference at 1024 samples, commit 52f2f03), EV15 then auto, Vulkan: golden 0.4731 and 0.7675, default 0.0146 and 0.0157, arcade 0.6644 and 0.9248, floor 0.4788 and 0.6323, atrium 0.4199 and 0.7234, plants 0.4119 and 0.7645; auto EV 5.78, 0.67, 9.75, 4.23, 5.32, 6.31. DX12 within 0.0024.

## How to get to it (user POV)

- `target\release\rust_gpu_renderer.exe --scene assets/external/sponza/Sponza.gltf --camera 1,-0.35,0,-90,5 --size 640x360 --spp 64 --reference golden.png` takes about 25 s and shows the golden pose much darker than `--capture` inside the arcades, with light bounced from the sunlit floor onto the walls and columns, and some noise. With `--spp 1024` (6 to 7 minutes) the noise is gone.
- `imgcheck tonemap golden.hdr golden-ae.png --exposure <ev>`, with `<ev>` from `imgcheck autoev golden.hdr`, opens it up to a mid-grey average.

## Driving it with verify.ps1

Preconditions: Sponza and the default sky (`scripts/fetch-assets.ps1`).

- **Render the reference** (once per change to the scene, the sky, the BRDF or the tracer): `pwsh -NoProfile -File $v reference -Render`. It builds the release exe and renders the six poses at 640x360 and 1024 samples into `target/reference/` (`<pose>.png`, `.hdr`, `.emul.hdr`, and `render.json` with the samples, size, commit and seconds per pose). `-Spp` changes the sample count; use a small one (4) only to try the script, never as the cache you score against.
- **Score.** `pwsh -NoProfile -File $v reference -Backend vulkan`, then `-Backend dx12`. It captures our six poses twice (EV100 15, and `--exposure` set to the reference's auto EV), tone maps the reference with the same auto EV, and prints a table and one JSON line per pose: `ev15`, `auto` and `autoEv`. Save the run folder's `scores.json`; the next PR passes it as `-BaseScores` and fails if a pose gets worse by more than `-MaxWorse` (0.015).
- **Proof.** Keep the run folder: our captures (`<pose>.png`, `<pose>.ae.png`), the auto-exposed reference (`<pose>.ref.ae.png`), the FLIP heatmaps (`<pose>.flip.png`, `<pose>.ae.flip.png`) and `scores.json`.

## Gotchas

- The reference is CPU only, so `-Backend` changes only our captures.
- Rendering loads all CPU threads for about half an hour. A `bench` run meanwhile is valid only with the heater on (the default since 3.0).
- The reference reads textures at full size per sample, while the renderer filters mipmaps, so even the same light model ("emul") differs from our capture by FLIP 0.01 to 0.1. Scores are for comparing builds, not absolute.
