# Teapot render

The window shows the Utah teapot, orange-tan and lit from one side, in the middle of a dark blue-grey background, turning slowly around its vertical axis. The near side hides the far side (depth buffer), and the outside faces are shown (back-face culling keeps only faces that point at the camera).

## Sub-features

- `render-visible` draws the teapot, centred, with the right colours and shading.
- `render-depth` draws the lid, spout and handle in front of the body when they are closer, with no holes or inside-out faces.
- `render-spin` turns the teapot from frame to frame.

## How to get to it (user POV)

- Start the app and look at the window.

## Driving it with verify.ps1

Preconditions:

- An instance launched by this run, with a passing `doctor` (see [startup-and-backend.md](./startup-and-backend.md)).

- **Look.** Run `pwsh -NoProfile -File $v screenshot -Run $run -Name first`. At 800x600: `coveredFraction` is between 0.03 and 0.10, the `bbox` is roughly in the middle (for example x 300-500, y 210-400), and `background` is about `r 63, g 63, b 80`.
- **Check by eye.** Open `$run\first.png` with the Read tool. You should see a whole teapot (body, lid with knob, spout, handle when it faces the camera), smooth shading that is brighter on one side, and no missing triangles or see-through patches.
- **Spin.** Run `pwsh -NoProfile -File $v spin -Run $run`. `changedFraction` is above 0.005 (about 0.02 is normal). Open `shot-spin-a.png` and `shot-spin-b.png`: the spout or handle has moved.
- **Proof.** Keep `first.png`, `first.json`, both spin PNGs and the spin output. Close and clean up after.

## Gotchas

- The screenshot copies from the screen, so the window must be visible. The helper puts it on top for a moment. A locked screen, a screensaver or a minimized RDP session gives a black or stale image. Then `coveredFraction` is near 0 and the problem is the desktop, not the renderer.
- The clear colour is `(0.05, 0.05, 0.08)` in linear space. The surface is sRGB, so on screen it reads as about `(63, 63, 80)`. A background near `(13, 13, 20)` means the surface format is not sRGB anymore.
- The teapot turns slowly. If the two spin frames land on almost the same angle, `changedFraction` can be low. Run `spin` again before you call it a failure.
- Faces that look inside out (you see the inside of the pot) usually mean the triangle winding or the cull mode changed. Compare with `docs/teapot.png`.
