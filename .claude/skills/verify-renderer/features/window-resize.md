# Window resize and minimize

When the user resizes the window, the image fills the new size and keeps its proportions (the teapot is not stretched), and the depth buffer follows the new size. When the user minimizes and restores it, the app keeps running and goes on drawing.

## Sub-features

- `resize-fill` fills the new client area after a resize.
- `resize-aspect` keeps the teapot's shape (the projection uses the new aspect ratio).
- `resize-depth` still sorts depth correctly after a resize (no broken or flickering surfaces).
- `minimize-survive` keeps the app alive while minimized (a size of 0 is skipped) and drawing again after restore.

## How to get to it (user POV)

- Drag a window border or corner.
- Click the minimize button, then click the app on the taskbar.

## Driving it with verify.ps1

Preconditions:

- An instance launched by this run with `-ExtraArgs --env,uniform:2000` (a flat grey sky, so `bbox` and `coveredFraction` work; see SKILL.md), with a passing `doctor`.

- **Before.** Run `pwsh -NoProfile -File $v screenshot -Run $run -Name before-resize`. The size is `800x600`.
- **Wide resize.** Run `pwsh -NoProfile -File $v resize -Run $run -Width 1200 -Height 500`. `clientAfter` is about `1184x461`.
- **After.** Run `pwsh -NoProfile -File $v screenshot -Run $run -Name after-resize`. The size equals `clientAfter`, and the `bbox` is centred horizontally (its middle is near width/2). Open the PNG: the teapot is the same shape as in `before-resize.png`, not wider, and no part of it is broken.
- **Tall resize.** Run `resize -Width 500 -Height 900` and take a screenshot named `after-tall`. The teapot is the same shape again, but larger: its height follows the window height (about 1.4 times larger for a client height of about 861 instead of 600), and it may be cut off at the sides.
- **Minimize.** Run `pwsh -NoProfile -File $v minimize -Run $run`. `iconic` is true and `alive` is true.
- **Restore.** Run `pwsh -NoProfile -File $v restore -Run $run`. `iconic` is false, and the title still shows FPS. Run `doctor`: it passes, with nothing in stderr.
- **Drawing again.** Run `screenshot -Run $run -Name after-restore`. The size equals the one in `after-tall.json`, and `coveredFraction` and `bbox` are close to `after-tall.json` (the scene stands still, so the picture comes back the same). A black or empty picture means drawing did not resume.
- **Proof.** Keep the before, after and after-tall PNGs and JSONs, the resize output, the minimize and restore output, and the doctor result after restore.

## Gotchas

- `-Width` and `-Height` set the outer window size, including the title bar and borders. Check the client size from the `resize` output or the screenshot JSON, not the numbers you passed.
- Height fixes the view (a 45° vertical field of view), so after a resize the teapot's on-screen height follows the window height, and its width follows that, not the window width. A teapot that gets wider when only the width grows means the aspect ratio is stuck.
- While minimized the window has size 0. The app must skip that resize. A crash here shows up as `alive=false` and a wgpu panic in `stderr.txt`.
- Screenshots of a minimized window are meaningless. Restore it first.
