# Teapot render

The window shows the Utah teapot, tan and lit by the sun from the upper left with a soft highlight, in front of the sky photo (pale cloudy sky above, a blurred blue mirror of it below the horizon), seen from the side with the handle on the left and the spout on the right. It stands still until the user moves the camera. The near side hides the far side (depth buffer), and the outside faces are shown (back-face culling keeps only faces that point at the camera).

## Sub-features

- `render-visible` draws the teapot, centred, with the right colours and shading.
- `render-depth` draws the lid, spout and handle in front of the body when they are closer, with no holes or inside-out faces.
- `render-still` draws the same picture frame after frame when there is no input.

## How to get to it (user POV)

- Start the app and look at the window.

## Driving it with verify.ps1

Preconditions:

- An instance launched by this run with `-ExtraArgs --env,uniform:2000` (a flat grey sky, so the coverage numbers work), with a passing `doctor` (see [startup-and-backend.md](./startup-and-backend.md)).

- **Look.** Run `pwsh -NoProfile -File $v screenshot -Run $run -Name first`. At 800x600: `coveredFraction` is between 0.03 and 0.10, the `bbox` is roughly in the middle (for example x 230-575, y 215-405), and `background` is about `r 71, g 71, b 71` (AgX, the default tone curve). Measured on 2026-12-20 with `--capture` and the same flags (a capture and a window screenshot have the same colours): `coveredFraction` 0.0745, `bbox` 227,215 to 574,406.
- **Check by eye.** Open `$run\first.png` with the Read tool. You should see a whole teapot from the side (body, lid with knob, handle on the left, spout on the right), smooth shading, and no missing triangles or see-through patches. The uniform sky has no sun, so the shading is soft; without the flag the sun lights it from the upper left, in front of the sky photo.
- **Still.** Do not touch the keyboard or mouse. Wait one second, then run `screenshot -Run $run -Name still`. Run `pwsh -NoProfile -File $v compare -A $run\first.png -B $run\still.png`. The exit code is 0 and `exactDifferentPixels` is 0: the teapot has not moved.
- **Proof.** Keep `first.png`, `first.json`, `still.png` and the compare output. Close and clean up after.

## Gotchas

- The screenshot copies from the screen, so the window must be visible. The helper puts it on top for a moment. A locked screen, a screensaver or a minimized RDP session gives a black or stale image. Then `coveredFraction` is near 0 and the problem is the desktop, not the renderer.
- With `--env uniform:2000` the background is 2000 nits, about 0.05 after the default exposure (EV100 15). AgX lifts it a little, and the surface is sRGB, so on screen it reads as about `(71, 71, 71)` (`(64, 64, 64)` after pressing T to `none`). A background near `(16, 16, 16)` means the surface format is not sRGB anymore.
- Without `--env uniform:...` the sky photo fills the background, the top-left corner is no longer the background colour of the whole window, and `coveredFraction` is about 0.87.
- A still picture also comes from a hung app or a stale screen. Run `doctor` and check that the title still shows FPS, which updates once a second.
- Faces that look inside out (you see the inside of the pot) usually mean the triangle winding or the cull mode changed. Compare with `tests/golden/teapot.png`.
