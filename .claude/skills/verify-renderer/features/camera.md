# Camera

The window has a fly camera. Hold W or S to move forward or back along the view direction, A or D to move sideways, and Q or E to move down or up. Hold Shift to move 4 times faster. Hold the right mouse button and move the mouse to look around. The mouse wheel changes the move speed. `--camera x,y,z,yaw,pitch` sets the start pose in window, capture and bench mode. The default pose is the fixed view the renderer had before the camera existed, so captures with the default camera still match `tests/golden/teapot.png`. The teapot keeps spinning in window mode. Its spin is separate from the camera.

## Sub-features

- `camera-move`: W, A, S, D, Q and E move the camera at 3 units per second (the scene is scaled to a 3-unit box), and Shift makes it 12. Moving is multiplied by the frame time, so the speed doesn't depend on the frame rate.
- `camera-look`: with the right button held, the camera turns 0.003 radians per pixel of raw mouse motion (200 pixels is 34.38 degrees). Mouse right turns right, and mouse up looks up. Pitch stops at plus or minus 89 degrees. The cursor is hidden and kept in the window while looking.
- `camera-speed`: each wheel notch multiplies the speed by 1.25 (or divides by it), between 0.1 and 100. stdout prints `Move speed: X units/s`.
- `camera-pose-print`: releasing a move key or the right button prints `Camera: --camera x,y,z,yaw,pitch` (angles in degrees) on stdout, ready to paste into a capture command.
- `camera-focus`: when the window loses focus, every held key and the right button are released, so the camera stops.
- `camera-arg`: `--camera x,y,z,yaw,pitch` sets the start pose. A wrong number of values, a non-number, NaN or inf, or a pitch outside -89 to 89 prints one `error: bad --camera ...` line and exits with code 2.
- `camera-golden`: `--capture` with no `--camera` matches the golden image.

## How to get to it (user POV)

- Run `cargo run`, click the window, and hold W. Hold the right mouse button and drag. Turn the mouse wheel.
- Run `cargo run -- --capture side.png --time 1 --camera 6,1,0,-90,-10` to capture the teapot from the side (from +x, looking along -x, which is yaw -90).

## Driving it with verify.ps1

Preconditions:

- `build` succeeded after your last source change. An unlocked desktop that **nobody else is using**. `key` and `drag` send real input to the whole desktop with `SendInput`, so a person's mouse or keyboard mixes with it. Both commands first wait until there has been no input for 1 second (up to 30 seconds).
- Read each step's `pose` in the `key` and `drag` output. It is the pose the app printed after the step, so it shows exactly what the camera did.

Recipe, on `vulkan` and then `dx12`:

- **Start.** `$run = pwsh -NoProfile -File $v launch -Backend vulkan | Select-Object -Last 1`, then `doctor`. Take `screenshot -Name before`.
- **Move.** `pwsh -NoProfile -File $v key -Run $run -Key W -Ms 1000`. `focus` is set and `foregroundAfter` is true. `pose` is about `0,1.03,3.08,0,-18.43`: about 3 units along the view direction from `0,2,6`. `screenshot -Name after-w`: the `bbox` height is about twice the `before` height. Then `key -Key S -Ms 1000` brings `pose` back to about `0,2,6` and the height back to about the `before` height.
- **Look sideways.** `drag -Run $run -Dx 200 -Dy 0`. `pose` yaw is exactly `34.38`. `screenshot`: the `bbox` centre x moves left, from about 400 to about 50, with most of the teapot past the left edge. `drag -Dx -200 -Dy 0` brings yaw back to `0`.
- **Look up.** `drag -Run $run -Dx 0 -Dy -100`. `pose` pitch goes from `-18.43` to `-1.25` (+17.19 degrees). `screenshot`: the `bbox` centre y moves down, from about 315 to about 515: looking up moves the scene down on screen. `drag -Dy 100` brings pitch back.
- **Shift.** `key -Run $run -Key W,Shift -Ms 250` moves about 3 units (12 units per second for a quarter of a second).
- **End.** `doctor` passes and `stderr.txt` is empty. `close` exits 0, then `cleanup`.
- **Capture.** `capture -Out <scratch>\default.png -Backend vulkan -Time 1`, then `compare -A tests\golden\teapot.png -B <scratch>\default.png -MaxFraction 0.001`. Exit code 0. `capture -Out <scratch>\side.png -Time 1 -Camera 6,1,0,-90,-10`, then open the PNG: the teapot is centred, seen from the side with the spout toward the camera on the right and the handle hidden behind the body.
- **Proof.** Keep the run folder: the screenshots, `actions.log` (each step with its focus method and pose), and `stdout.txt` (every `Camera:` line).

Measured on the RTX 3090, 800x600 window (2026-12-18): `before` bbox height 194, after W 408 (vulkan) and 378 (dx12), after S 190. After `-Dx 200` the centre x went from 402 to 73.5 (vulkan) and 45.5 (dx12). After `-Dy -100` the centre y went from about 313 to 516.

## Gotchas

- The teapot spins, so the `bbox` width and area change by up to about 50% with no input at all (the handle and spout turn in and out of view). Compare the `bbox` height, which barely changes with the spin, or better, the printed `pose`.
- Raw mouse motion (`DeviceEvent::MouseMotion`) is what turns the camera, and Windows delivers `SendInput` relative moves to it 1:1. It also counts every real mouse on the PC. During one test someone moved the real mouse, and a 200-pixel drag turned the camera 195 degrees. If a `pose` is not what the step should give, the desktop was in use. Run the step again.
- `key` and `drag` must make the renderer the foreground window first, or Windows sends the input elsewhere. Windows refuses `SetForegroundWindow` from a background process in some states. `Focus` tries it directly, then with `AttachThreadInput` (sharing input state with the foreground window's thread), up to 3 times, then clicks the middle of the window as a user would. Each command logs the method (`already`, `direct`, `attach` or `click`) and checks `GetForegroundWindow` afterwards. `foregroundAfter: false` means something took the focus during the step, and the command exits 1.
- Minimizing the renderer can give the focus to its console window (the exe is a console program, so `launch` opens a console for it).
- `-Camera` is a separate parameter of `launch`, `capture` and `bench`. Don't pass `--camera` through `-ExtraArgs`: it splits values at commas.
- `key` and `drag` release every key and button in a `finally` block, so a failed step doesn't leave a key held on the desktop.
