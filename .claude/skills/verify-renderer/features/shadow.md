# Sun shadow: the arcades are in shade

The sun gives about 65% of the light that reaches a sunlit floor. Since PR 2.7 a shadow map blocks it wherever something stands between a point and the sun, so sunlight through the atrium's roof opening falls in a patch on the floor and the floor under the arcades is in shade. `verify.ps1 shadow` measures both against the 2.6 build, which had no shadows.

## Sub-features

- `shadow-arcade` the floor under the left arcade, seen along the arcade (`--camera 0.6,-0.45,0.45,-90,-5`, rectangle x 480, y 460, 480 x 240 at 1280x720), keeps less than half its 2.6 luminance.
- `shadow-patch` the sunlit floor patch at the golden pose (`--camera 1,-0.35,0,-90,5`, rectangle x 420, y 655, 180 x 60) keeps at least 90% of its 2.6 luminance.
- `shadow-cutout` masked materials (Sponza's plants) cast leaf-shaped shadows, not square ones.

## How to get to it (user POV)

- `rust_gpu_renderer --scene assets/external/sponza/Sponza.gltf --capture shadow.png --size 1280x720 --camera 0.3,-0.3,0.0,90,-30` looks down on the sunlit patch: a bright band with sharp, slightly soft edges and the thin shadows of the lamp wires and a hanging lamp in it, and no stripes or moire inside it (shadow acne).
- `--camera 0.6,-0.5,0.05,240,20` looks up at the ivy on a column: sun spots fall through the leaves onto the column and the ivy.

## Driving it with verify.ps1

Preconditions: Sponza and the default sky (`scripts/fetch-assets.ps1`). `shadow` builds the debug exe first.

- **Shadow.** Run `pwsh -NoProfile -File $v shadow -Backend vulkan`, then `-Backend dx12`. It captures both poses with `--tonemap none --exposure -1` (linear light, nothing clips) and, for the exe under test only, `--probes off --exposure-mode manual --ao off --aa off --bloom 0`, runs `imgcheck regions` on each rectangle, and prints one JSON line: `arcadeFloorRatio` and `floorPatchRatio` (after divided by before), the `before` and `after` mean luminances, and `pass`; then the run folder. Without `-BaseExe` the "before" values are the ones the 2.6 release exe (7b48b15) measured on Vulkan: arcade floor 0.12796, floor patch 0.12161. With `-BaseExe <exe>` it captures that exe too. Exits 1 when the arcade ratio is 0.5 or more or the patch ratio is below 0.9. Measured on 2026-12-22 (RTX 3090, both backends, `-BaseExe` the 2.6 exe): arcade 0.3679, patch 1.0000.
- **Proof.** Keep the run folder: the captures and `*-marked.png` (each rectangle outlined in red).

## Gotchas

- The golden pose shows no floor under the arcades: the curtains hide it, and the arcade parts it does show mostly face away from the sun, so their light hardly changes (the red curtain under the left arcade kept 90%). That is why the arcade is measured from its own pose.
- The rectangles are fixed pixels. A change to the camera, field of view or scene fit moves what they cover; check `*-marked.png`.
- Since PR 3.2 the probes light the sky term, and they take away the sky light the atrium floor cannot see: with probes the sunlit patch keeps only 78% of its 2.6 light (0.0953) and the arcade floor 0.02% (2e-5), though the sun reaches the patch as before. So the check captures the exe under test with `--probes off`, the 2.7 frame, and measures the shadow map alone (0.3679 and 1.0000 on Vulkan, 0.3678 and 0.9998 on DX12, 2026-12-24).
- Since PR 4.1 the AO also darkens the sky light in corners, such as where the arcade floor meets the columns, so the exe under test also gets `--ao off`: still 0.3679 and 1.0000 on Vulkan, 0.3678 and 0.9998 on DX12 (2026-12-28).
- Since PR 4.2 TAA's jitter and the textures' mip bias of -1 move the means by up to 0.2% (0.3671 and 0.999 on Vulkan with TAA on), so the exe under test also gets `--aa off`: 0.3679 and 1.0000 on Vulkan, 0.3678 and 0.9998 on DX12 (2026-12-28).
- Since PR 4.3 bloom moves 0.4% of the sunlit patch's light into the shade around it (0.3677 and 0.9961 on Vulkan with `--bloom 0.04`), so the exe under test also gets `--bloom 0`, which draws 4.2's frame byte for byte: the same 0.3679 and 1.0000 on Vulkan, 0.3678 and 0.9998 on DX12 (2026-12-28).
