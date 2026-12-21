# Teapot render

The window shows the Utah teapot, tan and lit by the sun from the upper left with a soft highlight, in the middle of a dark blue-grey background, seen from the side with the handle on the left and the spout on the right. It stands still until the user moves the camera. The near side hides the far side (depth buffer), and the outside faces are shown (back-face culling keeps only faces that point at the camera).

## Sub-features

- `render-visible` draws the teapot, centred, with the right colours and shading.
- `render-depth` draws the lid, spout and handle in front of the body when they are closer, with no holes or inside-out faces.
- `render-still` draws the same picture frame after frame when there is no input.

## How to get to it (user POV)

- Start the app and look at the window.

## Driving it with verify.ps1

Preconditions:

- An instance launched by this run, with a passing `doctor` (see [startup-and-backend.md](./startup-and-backend.md)).

- **Look.** Run `pwsh -NoProfile -File $v screenshot -Run $run -Name first`. At 800x600: `coveredFraction` is between 0.03 and 0.10, the `bbox` is roughly in the middle (for example x 300-500, y 210-400), and `background` is about `r 70, g 70, b 91` (AgX, the default tone curve).
- **Check by eye.** Open `$run\first.png` with the Read tool. You should see a whole teapot from the side (body, lid with knob, handle on the left, spout on the right), smooth shading that is brighter on one side, and no missing triangles or see-through patches.
- **Still.** Do not touch the keyboard or mouse. Wait one second, then run `screenshot -Run $run -Name still`. Run `pwsh -NoProfile -File $v compare -A $run\first.png -B $run\still.png`. The exit code is 0 and `exactDifferentPixels` is 0: the teapot has not moved.
- **Proof.** Keep `first.png`, `first.json`, `still.png` and the compare output. Close and clean up after.

## Gotchas

- The screenshot copies from the screen, so the window must be visible. The helper puts it on top for a moment. A locked screen, a screensaver or a minimized RDP session gives a black or stale image. Then `coveredFraction` is near 0 and the problem is the desktop, not the renderer.
- The clear colour is `(0.05, 0.05, 0.08)` in linear space. AgX lifts it a little, and the surface is sRGB, so on screen it reads as about `(70, 70, 91)` (`(63, 63, 80)` after pressing T to `none`). A background near `(16, 16, 27)` means the surface format is not sRGB anymore.
- A still picture also comes from a hung app or a stale screen. Run `doctor` and check that the title still shows FPS, which updates once a second.
- Faces that look inside out (you see the inside of the pot) usually mean the triangle winding or the cull mode changed. Compare with `docs/teapot.png`.
