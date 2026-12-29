# White furnace: sky light keeps energy

Under a sky that is the same brightness in every direction, a white surface that neither gains nor loses energy looks exactly like the sky behind it, whatever its roughness or metalness. `verify.ps1 furnace` captures `tests/data/spheres.gltf` (6 x 2 white spheres: metal on top, dielectric below, roughness 0, 0.2, 0.4, 0.6, 0.8, 1 from left to right) under such a sky and measures each sphere against the sky. It came with PR 2.6, which lights the scene with the sky (split sum, SH9 diffuse weighted by `1 - specular albedo`, Filament's energy compensation).

## Sub-features

- `furnace-dielectric` every dielectric sphere's mean is within 1% of the sky.
- `furnace-metal` every metal sphere's mean is within 3% of the sky. Without energy compensation the roughest metal reflects only about 40% of the light.
- `furnace-catches-bugs` a shader without the `1 - specular albedo` weighting of the diffuse sky light fails `furnace-dielectric`.

## How to get to it (user POV)

- `rust_gpu_renderer --scene tests/data/spheres.gltf --env uniform:0.5029 --tonemap none --ev100 -0.263 --camera 0,0,2.3,0,0 --capture furnace.png --size 1280x720`, then look: the spheres should vanish into the grey.
- `cargo run --example make_spheres` writes the sphere file again.

## Driving it with verify.ps1

Preconditions: none. `furnace` builds the debug exe first.

- **Furnace.** Run `pwsh -NoProfile -File $v furnace -Backend vulkan`, then `-Backend dx12`. It prints one JSON line from `imgcheck furnace`, then the run folder: `background` (the sky's linear luminance, 0.50289), `metal` and `dielectric` (each sphere's mean luminance divided by the sky's, left to right), `worstMetal` and `worstDielectric` (the largest difference from 1). It exits 1 when `worstDielectric` is above `-MaxDielectric` (default 0.01) or `worstMetal` above `-MaxMetal` (default 0.03). Measured on 2026-12-20 (RTX 3090, both backends): all 12 spheres 1.0000. Open `furnace.png` in the run folder: a flat grey image (`(188, 188, 188)`) with the spheres at most faintly visible as rings at their rims. Open `measured.png`: red discs inside every sphere (the measured pixels) and green bands at the top and bottom (the sky).
- **Catches bugs.** Measured on 2026-12-20 with a throwaway build whose sky diffuse light was `(1 - metallic) * base * sky_irradiance(n)` (no `1 - spec_dielectric`): dielectrics 1.0369, 1.0378, 1.0381, 1.0360, 1.0239, 1.0127, so `furnace` fails; metals stay at 1.0000.
- **Proof.** Keep the run folder (`furnace.png`, `measured.png`, `stdout.txt`, `actions.log`).

## Gotchas

- The capture is 8-bit sRGB, and near the sky's brightness one code step is 1.2% of the light. A sky of exactly 0.5 nits lands on the edge between codes 187 and 188, and then a sphere 0.01% brighter than the sky read as 1.2% brighter. 0.5029 nits puts the sky on the centre of code 188, so a sphere reads exactly 1.0000 while it is within 0.6% of the sky. To measure finer than that, capture with `--exposure` raised in 8 steps of 0.00215 EV and average: on 2026-12-20 that gave metals 0.9985 to 1.0000 and dielectrics 1.0000 to 1.0023.
- `imgcheck furnace` does not find the spheres in the image; it works out where they are from the layout of `examples/make_spheres.rs` and the camera above. Change one, change all three. `measured.png` shows where it measured.
- Only the inner 80% of each sphere's radius is measured. The rims, seen at grazing angles, reflect the most specular light, so a bug there shows less in the mean than it would over the whole sphere.
- Since PR 4.2 the capture is anti-aliased with TAA (32 frames at the pose). The sky is uniform and the spheres' inner 80% has no edges, so TAA leaves the measurement as it was: 1.0000 for every dielectric and 0.9999 to 1.0000 for the metals on both backends (2026-12-28). The check keeps TAA on.
- Since PR 4.3 the capture has bloom (K = 0.04, the default). Bloom moves light but adds none, and the uniform sky and spheres give it almost nothing to move: 1.0000 for every dielectric and 0.9997 to 1.0000 for the metals on both backends (2026-12-28), so the check keeps it on.
