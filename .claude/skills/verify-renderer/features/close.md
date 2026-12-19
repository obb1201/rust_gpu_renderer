# Close

When the user clicks the window's X button, the app ends right away and cleanly: the window goes away, nothing is printed to stderr, and the exit code is 0.

## Sub-features

- `close-x` ends the app with exit code 0 when the X button is clicked.
- `close-clean` writes no error or panic to stderr while shutting down (GPU objects are dropped in a safe order).

## How to get to it (user POV)

- Click the X in the title bar (or press Alt+F4).

## Driving it with verify.ps1

Preconditions:

- An instance launched by this run, with a passing `doctor`.

- **Close.** Run `pwsh -NoProfile -File $v close -Run $run`. The output is `exited: true`, `exitCode: 0`, and the command's own exit code is 0.
- **Gone.** Run `pwsh -NoProfile -File $v doctor -Run $run`. `processAlive` and `windowValid` are false (doctor exits 1 here, which is expected).
- **Clean shutdown.** Check `$run\stderr.txt`: it is empty.
- **Cleanup.** Run `pwsh -NoProfile -File $v cleanup -Run $run`. It prints `cleanup: nothing to stop` and `Evidence kept in ...`.
- **Proof.** Keep the close output, `stderr.txt` and `actions.log`.

## Gotchas

- `close` sends the same message (`WM_CLOSE`) as the X button. It does not kill the process. If the app doesn't quit within 10 seconds, `close` exits 1 and the renderer may still be running. Then run `cleanup`, which kills it, and report the close as failed.
- If `exitCode` is empty, the process ended before the helper could read its code. Run it again before you report anything.
- Close before you rebuild. Windows locks a running `target/debug/rust_gpu_renderer.exe`, so `cargo build` fails to link while an instance is open.
