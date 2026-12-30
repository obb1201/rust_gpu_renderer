# Bloom: bright areas glow softly

Since phase 4 PR 4.3 a compute pass after TAA (`src/bloom.rs`, `src/bloom.wgsl`) blurs the frame through 6 levels (half the frame down to 1/64, Jimenez's 13-tap downsample, a 3x3 tent back up, the average of all levels) and mixes it in as `mix(frame, blur, K)`. Each level keeps the frame's mean, so bloom moves light from bright areas into the dark ones around them and adds none. No pixel gives the glow more than `bloom::CAP` (256, pre-exposed; operator, 2026-12-29): the rest of its light stays in place, so the sun disc (up to 60,000) glows like any other bright pixel instead of veiling the walls around it. `K` is the operator's pick, default 0.04. The path-traced reference has no lens, so bloom has its own checks: energy, shape, and the operator's eye.

## Sub-features

- `bloom-off` `--bloom 0` draws 4.2's frame byte for byte, PNG and `--capture-hdr`, on both backends (compare with a 4.2 exe and `cmp`; the bloom pass is then empty but still timed).
- `bloom-energy` at a fixed `--ev100`, the whole-frame HDR mean (`imgcheck regions <hdr> all=0,0,W,H`) at the golden and arcade poses stays within 0.1% of `--bloom 0` for K = 0.02 to 0.08 (measured -0.04% to -0.05%; about -0.035% of it at any K is the GPU rounding the output's half floats toward zero).
- `bloom-glow` a soft glow around the sunlit floor patch, the sky through the roof opening and bright walls seen from the shade; the darkest pixels next to bright ones rise most.
- `bloom-cap` with the sun disc in view (`--camera 0.7,-0.55,0.1,280,38`) the walls beside it get no white veil; the glow there comes from the bright sky in the opening. At the golden and arcade poses no pixel is above the cap, so the cap changes nothing there.
- `bloom-window` the B key steps K through 0, 0.02, 0.04, 0.08 and prints `Bloom: off|<K>`; the title ends with ` | Bloom off|<K>`.
- `bloom-flag` `--bloom K` takes 0 to 1; anything else, or `--bloom` with `--reference`, exits with code 2.

## How to get to it (user POV)

- `rust_gpu_renderer --scene assets/external/sponza/Sponza.gltf` opens with bloom at 0.04. Press B to step through the amounts and look at the roof opening and the sunlit floor from the arcades.
- `--capture out.png --bloom 0` and `--capture out.png --bloom 0.08` at the same pose give a pair to flip between.

## Gotchas

- Auto exposure meters the bloomed frame. Bloom adds no light but lifts the darkest pixels near bright ones, which raises the log-average the meter uses: at K = 0.04 the metered EV100 rises by 0.02 (golden) to 0.09 (atrium), so the frame gets slightly darker. Compare HDR means at a fixed `--ev100`.
- `verify.ps1 shadow` and `verify.ps1 taa` run with `--bloom 0`, so they measure the shadow map and TAA alone. `verify.ps1 reference` runs with `--bloom 0` too (operator, 2026-12-29): the path-traced reference has no lens, so it scores 4.2's numbers exactly. `-ExtraArgs --bloom,0.04` scores bloom for information: the five poses without the sun stay within +0.015 of `--bloom 0`, and the `atrium` pose, which has the sun disc in view, fails (EV15 0.0701 to 0.0995, auto 0.2789 to 0.3522 with the cap; 0.2248 and 0.4889 without it). That fail is the lens the reference lacks, not a regression. `verify.ps1 furnace` keeps bloom on and still reads 0.9997 to 1.0000.
