<#
.SYNOPSIS
  Drives the rust_gpu_renderer window for verification: launch, inspect, screenshot,
  resize, minimize, close, clean up. Every run gets its own folder under target/verify/.

.EXAMPLE
  $run = pwsh -File verify.ps1 launch -Backend vulkan     # prints the run folder
  pwsh -File verify.ps1 doctor     -Run $run
  pwsh -File verify.ps1 screenshot -Run $run -Name first
  pwsh -File verify.ps1 resize     -Run $run -Width 1200 -Height 500
  pwsh -File verify.ps1 minimize   -Run $run
  pwsh -File verify.ps1 restore    -Run $run
  pwsh -File verify.ps1 key        -Run $run -Key W -Ms 1000      # hold W for 1 s (real input)
  pwsh -File verify.ps1 key        -Run $run -Key W,Shift -Ms 250
  pwsh -File verify.ps1 drag       -Run $run -Dx 200 -Dy 0         # right-drag to look around
  pwsh -File verify.ps1 close      -Run $run
  pwsh -File verify.ps1 cleanup    -Run $run

  # No window: draw one frame to a PNG, then compare two PNGs.
  $run = pwsh -File verify.ps1 capture -Out a.png -Backend vulkan -Size 800x600   # prints the run folder
  pwsh -File verify.ps1 compare -A a.png -B tests/golden/teapot.png -MaxFraction 0.001
  # Also fail above a mean FLIP of 0.02, and save FLIP's error heatmap.
  pwsh -File verify.ps1 compare -A tests/golden/teapot.png -B a.png -MaxFlip 0.02 -Heatmap flip.png
  # The same from a chosen camera pose (x,y,z,yaw,pitch; launch and bench take -Camera too).
  pwsh -File verify.ps1 capture -Out side.png -Backend vulkan -Camera 6,1,0,-90,-10

  # No window: time 600 frames, 5 times, in a release build. Prints JSON, then the run folder.
  pwsh -File verify.ps1 bench -Backend vulkan -Size 2560x1440 -Frames 600 -Runs 5
  # The same with 10 x 10 teapots. -ExtraArgs adds flags for the exe (launch, capture and bench).
  pwsh -File verify.ps1 bench -Backend vulkan -Size 2560x1440 -Frames 600 -Runs 5 -ExtraArgs --grid,10

  # Build the release exe and fail if it imports a DLL that a clean Windows PC may not have.
  pwsh -File verify.ps1 imports
  pwsh -File verify.ps1 imports -ExePath other.exe   # check another exe, without building

  # No window: the white furnace. Captures tests/data/spheres.gltf under a uniform sky and fails
  # when a dielectric sphere differs from the sky by more than 1% or a metal one by more than 3%.
  pwsh -File verify.ps1 furnace -Backend vulkan

  # No window: the sun shadow. Measures the floor under an arcade and the sunlit floor patch in
  # Sponza against the 2.6 build (stored values, or -BaseExe). Fails unless the arcade floor loses
  # more than half its light and the patch keeps at least 90%.
  pwsh -File verify.ps1 shadow -Backend vulkan

  # No window: score six Sponza poses against the CPU path-traced reference (mean FLIP at 640x360,
  # at EV100 15 and auto-exposed), drawn with --bloom 0 (the reference has no lens).
  # -Render renders and caches the reference first (about 30 minutes).
  pwsh -File verify.ps1 reference -Render
  pwsh -File verify.ps1 reference -Backend dx12 -BaseScores target/verify/<run>/scores.json

  # No window: the TAA checks. Still and in motion, TAA and native (--aa off) are scored against
  # our own frame supersampled 2x2, at 2560x1440 (release build, several minutes).
  pwsh -File verify.ps1 taa -Backend vulkan
#>
param(
    [Parameter(Mandatory, Position = 0)]
    [ValidateSet('build', 'launch', 'doctor', 'title', 'screenshot', 'resize', 'minimize', 'restore', 'close', 'cleanup', 'capture', 'compare', 'bench', 'key', 'drag', 'imports', 'furnace', 'shadow', 'reference', 'taa')]
    [string]$Command,
    [string]$Run,
    [ValidateSet('default', 'vulkan', 'dx12', 'gl')]
    [string]$Backend = 'default',
    [string]$Name = 'shot',
    [int]$Width = 1200,
    [int]$Height = 500,
    [int]$TimeoutSec = 30,
    [string]$RustLog,
    # capture: the PNG to write and its size.
    # Size is passed to the exe as text, and the exe checks it.
    [string]$Out,
    [string]$Size = '800x600',
    # compare: the two PNGs (A is FLIP's reference), the largest changedFraction and
    # mean FLIP that still pass (no FLIP limit by default), and where to save FLIP's heatmap.
    [string]$A,
    [string]$B,
    [double]$MaxFraction = 0,
    [double]$MaxFlip = [double]::PositiveInfinity,
    [string]$Heatmap,
    # bench: frames measured per run (after 60 warm-up frames), and how many runs.
    # Bench also uses -Size. Locals must not be called $frames or $runs: PowerShell
    # names ignore case, so those would be these parameters.
    [int]$Frames = 600,
    [int]$Runs = 5,
    # capture and bench: more arguments for the exe, added after the others.
    # For example `-ExtraArgs --grid,3` or `-ExtraArgs "--grid 3"`. Each item is also
    # split at spaces and commas, because `pwsh -File` passes `--grid,3` as one string.
    [string[]]$ExtraArgs = @(),
    # launch, capture and bench: the start pose, passed as `--camera <value>`, for
    # example -Camera 6,1,0,-90,-10. Not part of -ExtraArgs, which splits at commas.
    [string]$Camera,
    # key: the keys to hold, comma-separated (letters A-Z and Shift), and for how long.
    # Locals must not be called $key or $ms (PowerShell names ignore case).
    [string]$Key,
    [int]$Ms = 1000,
    # drag: how far to move the mouse with the right button held, in pixels, and in how
    # many steps. Locals must not be called $dx, $dy or $steps.
    [int]$Dx = 0,
    [int]$Dy = 0,
    [int]$Steps = 20,
    # imports: the exe to check. Without it, imports builds and checks the release exe.
    [string]$ExePath,
    # furnace: the largest share by which a dielectric and a metal sphere may differ from the sky.
    [double]$MaxDielectric = 0.01,
    [double]$MaxMetal = 0.03,
    # shadow: the exe whose captures are the "before" values (the 2.6 parent). Without it, shadow
    # uses the values the 2.6 release exe measured on Vulkan (docs/phase-2-plan.md, 2.7).
    [string]$BaseExe,
    # reference: render the six reference poses again (release exe, CPU path tracer, -Spp samples
    # per pixel) instead of reading the cache in target/reference/. -BaseScores is the scores.json
    # of an earlier run: fail when a pose scores worse than it by more than -MaxWorse.
    [switch]$Render,
    [int]$Spp = 1024,
    [string]$BaseScores,
    [double]$MaxWorse = 0.015,
    # taa: still, TAA must beat native's mean FLIP against the 2x2 supersampled frame by
    # -MinStillGain (plants: -MinPlantsGain); in motion, its error may be at most -MaxMotionWorse
    # above native's; on the slow pan its flicker must stay at least -MinFlickerShare of the
    # supersampled sequence's; on the walk, pixels uncovered 8 to 15 frames ago may score at most
    # -MaxSettleGap above native's.
    [double]$MinStillGain = 0.002,
    [double]$MinPlantsGain = 0.001,
    [double]$MaxMotionWorse = 0.001,
    [double]$MinFlickerShare = 0.85,
    [double]$MaxSettleGap = 0.004
)

$ErrorActionPreference = 'Stop'
$Repo = (Resolve-Path (Join-Path $PSScriptRoot '../../../..')).Path
$Exe = Join-Path $Repo 'target/debug/rust_gpu_renderer.exe'

# Newer .NET versions split System.Drawing across more assemblies; reference the ones that exist.
$refs = 'System.Drawing', 'System.Drawing.Common', 'System.Drawing.Primitives', 'System.Private.Windows.GdiPlus', 'System.Private.Windows.Core' |
    Where-Object { try { [void][System.Reflection.Assembly]::Load($_); $true } catch { $false } }
Add-Type -ReferencedAssemblies $refs -TypeDefinition @'
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Text;

public static class VR {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder sb, int max);
    [DllImport("kernel32.dll")] public static extern IntPtr GetStdHandle(int which);
    [DllImport("kernel32.dll")] public static extern bool SetHandleInformation(IntPtr h, uint mask, uint flags);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] static extern bool BringWindowToTop(IntPtr h);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, IntPtr pid);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] static extern bool AttachThreadInput(uint from, uint to, bool attach);
    [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] static extern uint MapVirtualKey(uint code, uint mapType);
    [DllImport("user32.dll", SetLastError = true)] static extern uint SendInput(uint n, INPUT[] inputs, int size);

    // The INPUT struct of SendInput: a type, then a mouse or keyboard event in the same bytes.
    [StructLayout(LayoutKind.Sequential)] struct MOUSEINPUT { public int dx, dy; public uint mouseData, dwFlags, time; public IntPtr dwExtraInfo; }
    [StructLayout(LayoutKind.Sequential)] struct KEYBDINPUT { public ushort wVk, wScan; public uint dwFlags, time; public IntPtr dwExtraInfo; }
    [StructLayout(LayoutKind.Explicit)] struct INPUTUNION { [FieldOffset(0)] public MOUSEINPUT mi; [FieldOffset(0)] public KEYBDINPUT ki; }
    [StructLayout(LayoutKind.Sequential)] struct INPUT { public uint type; public INPUTUNION u; }

    static void Send(INPUT input) {
        if (SendInput(1, new[] { input }, Marshal.SizeOf(typeof(INPUT))) != 1)
            throw new Exception("SendInput failed, error " + Marshal.GetLastWin32Error());
    }

    // Presses or releases a key, given its virtual-key code. It is sent as a scan code (where
    // the key sits on the keyboard), because winit reads physical keys from the scan code.
    public static void Key(ushort vk, bool down) {
        var input = new INPUT { type = 1 };   // INPUT_KEYBOARD
        input.u.ki.wScan = (ushort)MapVirtualKey(vk, 0);   // MAPVK_VK_TO_VSC
        input.u.ki.dwFlags = 0x0008u | (down ? 0u : 0x0002u);   // SCANCODE, plus KEYUP to release
        Send(input);
    }

    // Moves the mouse by (dx, dy) pixels, relative to where it is.
    public static void MouseMove(int dx, int dy) {
        var input = new INPUT { type = 0 };   // INPUT_MOUSE
        input.u.mi.dx = dx; input.u.mi.dy = dy; input.u.mi.dwFlags = 0x0001;   // MOVE (relative)
        Send(input);
    }

    public static void RightButton(bool down) { MouseButton(down ? 0x0008u : 0x0010u); }   // RIGHTDOWN or RIGHTUP
    static void LeftClick() { MouseButton(0x0002u); MouseButton(0x0004u); }   // LEFTDOWN, LEFTUP

    static void MouseButton(uint flags) {
        var input = new INPUT { type = 0 };
        input.u.mi.dwFlags = flags;
        Send(input);
    }

    // Puts the cursor in the middle of the window's client area.
    public static void CursorToClientCenter(IntPtr h) {
        var size = ClientSize(h);
        var p = new POINT { X = size[0] / 2, Y = size[1] / 2 };
        ClientToScreen(h, ref p);
        SetCursorPos(p.X, p.Y);
    }

    // Makes h the foreground window, so it receives the keys and clicks SendInput makes.
    // Windows refuses SetForegroundWindow from a background process unless, for example, its
    // thread shares input state with the foreground thread. Returns how it worked ("already",
    // "direct", "attach" or "click"), or null if it failed.
    public static string Focus(IntPtr h) {
        if (GetForegroundWindow() == h) return "already";
        if (IsIconic(h)) ShowWindow(h, 9);   // SW_RESTORE
        for (int attempt = 0; attempt < 3; attempt++) {
            if (SetForegroundWindow(h) && Settled(h)) return "direct";
            // Share input state with the foreground window's thread, which lifts the rule.
            uint fg = GetWindowThreadProcessId(GetForegroundWindow(), IntPtr.Zero), me = GetCurrentThreadId();
            if (fg != 0 && fg != me && AttachThreadInput(me, fg, true)) {
                try { BringWindowToTop(h); SetForegroundWindow(h); } finally { AttachThreadInput(me, fg, false); }
                if (Settled(h)) return "attach";
            }
        }
        // Last resort, what a user does: click the window. Windows always lets a click
        // activate the window under it. Topmost for a moment, so no other window is in the way.
        // The renderer ignores the left button. (An ALT tap would also work, but it can open
        // the menu of whatever window has the focus.)
        IntPtr topmost = new IntPtr(-1), notTopmost = new IntPtr(-2);
        SetWindowPos(h, topmost, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0040);   // NOSIZE | NOMOVE | SHOWWINDOW
        try { CursorToClientCenter(h); LeftClick(); } finally { SetWindowPos(h, notTopmost, 0, 0, 0, 0, 0x0001 | 0x0002); }
        return Settled(h) ? "click" : null;
    }

    // Milliseconds since the last keyboard or mouse input on this desktop, from anyone.
    [StructLayout(LayoutKind.Sequential)] struct LASTINPUTINFO { public uint cbSize, dwTime; }
    [DllImport("user32.dll")] static extern bool GetLastInputInfo(ref LASTINPUTINFO info);
    public static uint IdleMs() {
        var info = new LASTINPUTINFO { cbSize = (uint)Marshal.SizeOf(typeof(LASTINPUTINFO)) };
        GetLastInputInfo(ref info);
        return (uint)Environment.TickCount - info.dwTime;
    }

    // "title (process id)" of the foreground window, to say who has the focus.
    public static string ForegroundText() {
        var h = GetForegroundWindow();
        uint pid;
        GetWindowThreadProcessId(h, out pid);
        return "'" + Title(h) + "' (pid " + pid + ")";
    }
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);

    // kernel32's Sleep, because the assembly list above leaves out System.Threading.Thread.
    [DllImport("kernel32.dll")] static extern void Sleep(uint ms);
    // True once h is the foreground window, checking for up to half a second.
    static bool Settled(IntPtr h) {
        for (int i = 0; i < 10; i++) { if (GetForegroundWindow() == h) return true; Sleep(50); }
        return false;
    }

    // Stops a child process from inheriting this script's stdin/stdout/stderr. Otherwise the
    // renderer keeps the caller's output pipe open and the caller waits until the renderer exits.
    public static void NoInheritStdHandles() {
        foreach (var which in new[] { -10, -11, -12 }) SetHandleInformation(GetStdHandle(which), 1, 0);
    }

    public static string Title(IntPtr h) { var sb = new StringBuilder(512); GetWindowText(h, sb, sb.Capacity); return sb.ToString(); }

    public static int[] ClientSize(IntPtr h) { RECT r; GetClientRect(h, out r); return new[] { r.Right - r.Left, r.Bottom - r.Top }; }

    // Copies the window's client area from the screen. The window must be on top and visible.
    public static Bitmap Capture(IntPtr h) {
        var size = ClientSize(h);
        var p = new POINT();
        ClientToScreen(h, ref p);
        var bmp = new Bitmap(size[0], size[1], PixelFormat.Format32bppArgb);
        using (var g = Graphics.FromImage(bmp)) g.CopyFromScreen(p.X, p.Y, 0, 0, new Size(size[0], size[1]));
        return bmp;
    }

    static byte[] Bytes(Bitmap b) {
        var data = b.LockBits(new Rectangle(0, 0, b.Width, b.Height), ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
        var bytes = new byte[data.Stride * b.Height];
        Marshal.Copy(data.Scan0, bytes, 0, bytes.Length);
        b.UnlockBits(data);
        return bytes;
    }

    static bool Differs(byte[] a, int i, byte[] b, int j) {
        return Math.Abs(a[i] - b[j]) > 24 || Math.Abs(a[i + 1] - b[j + 1]) > 24 || Math.Abs(a[i + 2] - b[j + 2]) > 24;
    }

    // Returns [coveredFraction, minX, minY, maxX, maxY, bgR, bgG, bgB]. "Covered" means the
    // pixel differs from the clear colour (sampled near the top-left corner) by more than 24 in a
    // channel. A 2-pixel border is skipped: the window edge can show stray pixels.
    public static double[] Coverage(Bitmap b) {
        var px = Bytes(b);
        int n = 0, minX = int.MaxValue, minY = int.MaxValue, maxX = -1, maxY = -1;
        int c = (4 * b.Width + 4) * 4;
        var bg = new byte[] { px[c], px[c + 1], px[c + 2] };
        for (int y = 2; y < b.Height - 2; y++)
            for (int x = 2; x < b.Width - 2; x++) {
                int i = (y * b.Width + x) * 4;
                if (Differs(px, i, bg, 0)) {
                    n++;
                    if (x < minX) minX = x; if (y < minY) minY = y;
                    if (x > maxX) maxX = x; if (y > maxY) maxY = y;
                }
            }
        return new double[] { (double)n / ((b.Width - 4) * (b.Height - 4)), minX, minY, maxX, maxY, bg[2], bg[1], bg[0] };
    }

    // Fraction of pixels that changed between two same-size captures.
    public static double Diff(Bitmap a, Bitmap b) {
        if (a.Width != b.Width || a.Height != b.Height) return -1;
        return (double)DiffCounts(a, b)[0] / (a.Width * a.Height);
    }

    // Returns [changed, exact] for two same-size images. "changed" counts pixels that differ by
    // more than 24 in a colour channel (as Diff does). "exact" counts pixels whose bytes differ at
    // all, alpha included, so exact = 0 means the two images are truly identical.
    public static int[] DiffCounts(Bitmap a, Bitmap b) {
        var pa = Bytes(a); var pb = Bytes(b);
        int changed = 0, exact = 0;
        for (int i = 0; i < pa.Length; i += 4) {
            if (Differs(pa, i, pb, i)) changed++;
            if (pa[i] != pb[i] || pa[i + 1] != pb[i + 1] || pa[i + 2] != pb[i + 2] || pa[i + 3] != pb[i + 3]) exact++;
        }
        return new[] { changed, exact };
    }

    // Names of the DLLs a 64-bit PE file (exe or dll) imports: the normal import table, then
    // the delay-load table. Both must be present at run time, so both count.
    public static string[] PeImports(string path) {
        var f = System.IO.File.ReadAllBytes(path);
        int pe = BitConverter.ToInt32(f, 0x3C);
        if (BitConverter.ToUInt32(f, pe) != 0x4550) throw new Exception(path + " is not a PE file");
        int sections = BitConverter.ToUInt16(f, pe + 6);
        int optSize = BitConverter.ToUInt16(f, pe + 20);
        int opt = pe + 24;
        if (BitConverter.ToUInt16(f, opt) != 0x20B) throw new Exception(path + " is not a 64-bit PE file");
        int dirs = opt + 112, secTable = opt + optSize;
        Func<uint, int> fileOffset = rva => {
            for (int s = 0; s < sections; s++) {
                int h = secTable + 40 * s;
                uint va = BitConverter.ToUInt32(f, h + 12), size = Math.Max(BitConverter.ToUInt32(f, h + 8), BitConverter.ToUInt32(f, h + 16));
                if (rva >= va && rva < va + size) return (int)(rva - va + BitConverter.ToUInt32(f, h + 20));
            }
            throw new Exception("RVA 0x" + rva.ToString("X") + " is in no section");
        };
        Func<uint, string> cString = rva => {
            int start = fileOffset(rva), end = start;
            while (f[end] != 0) end++;
            return Encoding.ASCII.GetString(f, start, end - start);
        };
        // A newline-separated list: the assembly list above leaves out System.Collections.
        var names = new StringBuilder();
        // Import directory (index 1): 20-byte descriptors, name RVA at +12, ends with zeros.
        uint imports = BitConverter.ToUInt32(f, dirs + 8 * 1);
        if (imports != 0)
            for (int d = fileOffset(imports); BitConverter.ToUInt32(f, d + 12) != 0; d += 20) names.Append(cString(BitConverter.ToUInt32(f, d + 12))).Append('\n');
        // Delay-load directory (index 13): 32-byte descriptors, name RVA at +4.
        uint delay = BitConverter.ToUInt32(f, dirs + 8 * 13);
        if (delay != 0)
            for (int d = fileOffset(delay); BitConverter.ToUInt32(f, d + 4) != 0; d += 32) names.Append(cString(BitConverter.ToUInt32(f, d + 4))).Append('\n');
        return names.ToString().Split(new[] { '\n' }, StringSplitOptions.RemoveEmptyEntries);
    }
}
'@
# Use real pixels, not DPI-scaled ones, so screen coordinates match the window. -4 = per-monitor v2.
[void][VR]::SetProcessDpiAwarenessContext([IntPtr]::new(-4))

function Write-Step([string]$RunDir, [string]$Text) {
    $line = "$(Get-Date -Format 'HH:mm:ss.fff') $Text"
    Add-Content -Path (Join-Path $RunDir 'actions.log') -Value $line
    Write-Host $line
}

function Get-State([string]$RunDir) {
    if (-not $RunDir) { throw 'Pass -Run <run folder> (printed by launch).' }
    $file = Join-Path $RunDir 'state.json'
    if (-not (Test-Path $file)) { throw "No state.json in $RunDir" }
    Get-Content $file -Raw | ConvertFrom-Json
}

# Returns the process only if it is still the one this run started (same id and start time).
function Get-OurProcess($State) {
    $p = Get-Process -Id $State.pid -ErrorAction SilentlyContinue
    if ($p -and $p.StartTime.Ticks -eq [int64]$State.startTicks) { return $p }
    return $null
}

function Save-Shot([string]$RunDir, [IntPtr]$Hwnd, [string]$ShotName) {
    $HWND_TOPMOST = [IntPtr]::new(-1); $HWND_NOTOPMOST = [IntPtr]::new(-2)
    $flags = 0x0001 -bor 0x0002 -bor 0x0040   # NOSIZE | NOMOVE | SHOWWINDOW
    [void][VR]::SetWindowPos($Hwnd, $HWND_TOPMOST, 0, 0, 0, 0, $flags)
    Start-Sleep -Milliseconds 300   # let a few frames reach the screen
    try {
        $bmp = [VR]::Capture($Hwnd)
    } finally {
        [void][VR]::SetWindowPos($Hwnd, $HWND_NOTOPMOST, 0, 0, 0, 0, $flags)
    }
    $path = Join-Path $RunDir "$ShotName.png"
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    $c = [VR]::Coverage($bmp)
    $stats = [ordered]@{
        file = $path; width = $bmp.Width; height = $bmp.Height
        coveredFraction = [math]::Round($c[0], 4)
        bbox = @{ minX = $c[1]; minY = $c[2]; maxX = $c[3]; maxY = $c[4] }
        background = @{ r = $c[5]; g = $c[6]; b = $c[7] }
        title = [VR]::Title($Hwnd)
    }
    $stats | ConvertTo-Json | Set-Content (Join-Path $RunDir "$ShotName.json")
    return @{ bitmap = $bmp; stats = $stats }
}

# Reads X from a bench line like "gpu frame ms: median X p95 Y max Z". $null if the line is missing.
function Get-BenchMedian([string]$Text, [string]$Label) {
    if ($Text -notmatch "(?m)^$Label`: median (\S+)") { return $null }
    $value = 0.0
    # Invariant culture: the exe always writes "0.0102", whatever the PC's language settings.
    if (-not [double]::TryParse($Matches[1], [System.Globalization.NumberStyles]::Float, [cultureinfo]::InvariantCulture, [ref]$value)) { return $null }
    return $value
}

# Turns -ExtraArgs into a flat list of exe arguments, split at spaces and commas.
function Split-ExtraArgs([string[]]$Items) {
    @($Items | ForEach-Object { $_ -split "[\s,]+" } | Where-Object { $_ })
}

# The middle value. With an even count, the mean of the two middle values.
function Get-Median([double[]]$Values) {
    $sorted = @($Values | Sort-Object)
    $n = $sorted.Count
    if ($n % 2 -eq 1) { return $sorted[[int](($n - 1) / 2)] }
    return ($sorted[$n / 2 - 1] + $sorted[$n / 2]) / 2
}

# The highest minus the lowest value.
function Get-Spread([double[]]$Values) {
    $m = $Values | Measure-Object -Minimum -Maximum
    return [math]::Round($m.Maximum - $m.Minimum, 4)
}

# Turns a key name from -Key into a virtual-key code: a letter A-Z, or Shift (left Shift).
function Get-VirtualKey([string]$KeyName) {
    if ($KeyName -ieq 'Shift') { return [uint16]0xA0 }   # VK_LSHIFT
    if ($KeyName -match '^[A-Za-z]$') { return [uint16][char]$KeyName.ToUpper() }
    throw "Unknown key '$KeyName'. Use letters A-Z or Shift."
}

# Makes the window the foreground window, so it gets the input SendInput makes. Throws if
# Windows refuses. Returns how it got there (see VR.Focus).
function Set-Foreground([IntPtr]$Hwnd) {
    $how = [VR]::Focus($Hwnd)
    if (-not $how) { throw "Could not make the renderer the foreground window. The foreground is $([VR]::ForegroundText())." }
    return $how
}

# Waits until nobody has touched the keyboard or mouse for a second, up to 30 seconds.
# Real input from a person at the PC would mix with ours: raw mouse motion from any mouse
# turns the camera, and a click elsewhere takes the focus. Throws if the desktop stays busy.
function Wait-Idle {
    $deadline = (Get-Date).AddSeconds(30)
    while ([VR]::IdleMs() -lt 1000) {
        if ((Get-Date) -gt $deadline) { throw 'Someone is using the keyboard or mouse. Real input mixes with the test input, so try again when the desktop is idle.' }
        Start-Sleep -Milliseconds 200
    }
}

# The last "Camera: --camera x,y,z,yaw,pitch" line the app printed, or $null. The app prints
# it when a move key or the right mouse button is released.
function Get-LastPose([string]$RunDir) {
    Start-Sleep -Milliseconds 100   # the app prints it on the frame after the release
    $line = Get-Content (Join-Path $RunDir 'stdout.txt') | Where-Object { $_ -match '^Camera: --camera ' } | Select-Object -Last 1
    if ($line) { return $line -replace '^Camera: --camera ', '' }
    return $null
}

switch ($Command) {
    'build' {
        Push-Location $Repo
        try { cargo build; if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" } } finally { Pop-Location }
    }

    'launch' {
        # Build first, so the exe always matches the source. On 2026-12-20 a stale debug exe
        # (left from a deliberately broken experiment) made a wrong golden pass its check.
        Push-Location $Repo
        try { cargo build 2>&1 | Out-Host; if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" } } finally { Pop-Location }
        $id = "$(Get-Date -Format 'yyyyMMdd-HHmmss')-$Backend-$(Get-Random -Maximum 9999)"
        $runDir = Join-Path $Repo "target/verify/$id"
        New-Item -ItemType Directory -Force $runDir | Out-Null
        $stdout = Join-Path $runDir 'stdout.txt'; $stderr = Join-Path $runDir 'stderr.txt'

        # The child inherits this script's environment, so set the backend here only.
        if ($Backend -eq 'default') { Remove-Item Env:WGPU_BACKEND -ErrorAction SilentlyContinue } else { $env:WGPU_BACKEND = $Backend }
        if ($RustLog) { $env:RUST_LOG = $RustLog }
        [VR]::NoInheritStdHandles()
        # Start-Process refuses an empty -ArgumentList, so pass it only when there are flags.
        $launchArgs = @{}
        $exeFlags = @()
        if ($Camera) { $exeFlags += @('--camera', $Camera) }
        $exeFlags += Split-ExtraArgs $ExtraArgs
        if ($exeFlags.Count -gt 0) { $launchArgs.ArgumentList = $exeFlags }
        $p = Start-Process -FilePath $Exe -WorkingDirectory $Repo -PassThru -RedirectStandardOutput $stdout -RedirectStandardError $stderr @launchArgs

        $state = [ordered]@{ pid = $p.Id; startTicks = $p.StartTime.Ticks; backend = $Backend; exe = $Exe; hwnd = 0 }
        $state | ConvertTo-Json | Set-Content (Join-Path $runDir 'state.json')
        Write-Step $runDir "launched pid=$($p.Id) backend=$Backend args=$($exeFlags -join ' ')"

        # Ready = the model loaded (stdout) AND the title shows a frame rate, which only
        # happens after a full second of frames was rendered and presented.
        $deadline = (Get-Date).AddSeconds($TimeoutSec)
        $ready = $false
        while ((Get-Date) -lt $deadline) {
            if ($p.HasExited) { break }
            $p.Refresh()
            $hwnd = $p.MainWindowHandle
            if ($hwnd -ne [IntPtr]::Zero) {
                $state.hwnd = [int64]$hwnd
                $title = [VR]::Title($hwnd)
                $loaded = (Test-Path $stdout) -and ((Get-Content $stdout -Raw) -match 'Loaded .* triangles')
                if ($loaded -and $title -match 'FPS') { $ready = $true; break }
            }
            Start-Sleep -Milliseconds 250
        }
        $state | ConvertTo-Json | Set-Content (Join-Path $runDir 'state.json')
        if (-not $ready) {
            Write-Step $runDir "NOT READY after ${TimeoutSec}s (exited=$($p.HasExited)). See stdout.txt / stderr.txt."
            Write-Output $runDir
            exit 1
        }
        Write-Step $runDir "ready: title='$([VR]::Title([IntPtr]$state.hwnd))'"
        Write-Output $runDir
    }

    'doctor' {
        $s = Get-State $Run
        $p = Get-OurProcess $s
        $hwnd = [IntPtr][int64]$s.hwnd
        $newestSrc = Get-ChildItem (Join-Path $Repo 'src'), (Join-Path $Repo 'assets') -File -Recurse | Sort-Object LastWriteTime -Descending | Select-Object -First 1
        $exeTime = (Get-Item $Exe).LastWriteTime
        $stderr = Get-Content (Join-Path $Run 'stderr.txt') -Raw -ErrorAction SilentlyContinue
        $report = [ordered]@{
            processAlive  = [bool]$p
            startedByRun  = [bool]$p
            windowValid   = ($hwnd -ne [IntPtr]::Zero) -and [VR]::IsWindow($hwnd)
            title         = if ([VR]::IsWindow($hwnd)) { [VR]::Title($hwnd) } else { '' }
            binaryFresh   = $exeTime -ge $newestSrc.LastWriteTime
            binaryTime    = $exeTime.ToString('s'); newestSource = "$($newestSrc.Name) $($newestSrc.LastWriteTime.ToString('s'))"
            stderrErrors  = [bool]($stderr -match 'ERROR|panicked')
            stdout        = (Get-Content (Join-Path $Run 'stdout.txt') -ErrorAction SilentlyContinue) -join ' / '
        }
        $report | ConvertTo-Json
        $ok = $report.processAlive -and $report.windowValid -and $report.binaryFresh -and -not $report.stderrErrors
        if (-not $ok) { exit 1 }
    }

    'title' {
        $s = Get-State $Run
        [VR]::Title([IntPtr][int64]$s.hwnd)
    }

    'screenshot' {
        $s = Get-State $Run
        if (-not (Get-OurProcess $s)) { throw 'Renderer from this run is not running.' }
        $shot = Save-Shot $Run ([IntPtr][int64]$s.hwnd) $Name
        Write-Step $Run "screenshot $Name covered=$($shot.stats.coveredFraction) size=$($shot.stats.width)x$($shot.stats.height)"
        $shot.stats | ConvertTo-Json
    }

    'resize' {
        $s = Get-State $Run
        if (-not (Get-OurProcess $s)) { throw 'Renderer from this run is not running.' }
        $hwnd = [IntPtr][int64]$s.hwnd
        $before = [VR]::ClientSize($hwnd)
        [void][VR]::SetWindowPos($hwnd, [IntPtr]::Zero, 0, 0, $Width, $Height, 0x0002 -bor 0x0004)  # NOMOVE | NOZORDER
        Start-Sleep -Milliseconds 500
        $after = [VR]::ClientSize($hwnd)
        Write-Step $Run "resize window to ${Width}x${Height}: client $($before -join 'x') -> $($after -join 'x')"
        [ordered]@{ clientBefore = $before -join 'x'; clientAfter = $after -join 'x' } | ConvertTo-Json
    }

    'minimize' {
        $s = Get-State $Run
        $hwnd = [IntPtr][int64]$s.hwnd
        [void][VR]::ShowWindow($hwnd, 6)   # SW_MINIMIZE
        Start-Sleep -Milliseconds 1500
        $alive = [bool](Get-OurProcess $s)
        Write-Step $Run "minimize: iconic=$([VR]::IsIconic($hwnd)) alive=$alive"
        [ordered]@{ iconic = [VR]::IsIconic($hwnd); alive = $alive } | ConvertTo-Json
    }

    'restore' {
        $s = Get-State $Run
        $hwnd = [IntPtr][int64]$s.hwnd
        [void][VR]::ShowWindow($hwnd, 9)   # SW_RESTORE
        Start-Sleep -Milliseconds 1500     # long enough for the FPS title to refresh
        Write-Step $Run "restore: iconic=$([VR]::IsIconic($hwnd)) title='$([VR]::Title($hwnd))'"
        [ordered]@{ iconic = [VR]::IsIconic($hwnd); title = [VR]::Title($hwnd) } | ConvertTo-Json
    }

    'close' {
        # WM_CLOSE is what the title-bar X button sends; winit turns it into CloseRequested.
        $s = Get-State $Run
        $p = Get-OurProcess $s
        if (-not $p) { throw 'Renderer from this run is not running.' }
        $null = $p.Handle   # open the handle now, or ExitCode is unreadable after exit
        [void][VR]::PostMessage([IntPtr][int64]$s.hwnd, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)
        $exited = $p.WaitForExit(10000)
        $code = if ($exited) { $p.ExitCode } else { $null }
        Write-Step $Run "close: exited=$exited exitCode=$code"
        [ordered]@{ exited = $exited; exitCode = $code } | ConvertTo-Json
        if (-not $exited -or $code -ne 0) { exit 1 }
    }

    'key' {
        # Holds real keys (SendInput) for -Ms milliseconds while the renderer has focus.
        $s = Get-State $Run
        if (-not (Get-OurProcess $s)) { throw 'Renderer from this run is not running.' }
        if (-not $Key) { throw 'Pass -Key <keys>, for example -Key W or -Key W,Shift.' }
        $hwnd = [IntPtr][int64]$s.hwnd
        $keyNames = @($Key -split '[\s,]+' | Where-Object { $_ })
        $codes = @($keyNames | ForEach-Object { Get-VirtualKey $_ })
        Wait-Idle
        $how = Set-Foreground $hwnd
        $pressed = [System.Collections.Generic.List[uint16]]::new()
        try {
            foreach ($code in $codes) { [VR]::Key($code, $true); $pressed.Add($code) }
            Start-Sleep -Milliseconds $Ms
        } finally {
            # Release in reverse order, even after an error, so no key stays held system-wide.
            $pressed.Reverse()
            foreach ($code in $pressed) { [VR]::Key($code, $false) }
        }
        Start-Sleep -Milliseconds 200   # let the app draw a few frames after the release
        $fgAfter = [VR]::GetForegroundWindow() -eq $hwnd
        $fgText = [VR]::ForegroundText()
        $pose = Get-LastPose $Run
        Write-Step $Run "key $($keyNames -join '+') held ${Ms}ms focus=$how foregroundAfter=$fgAfter foreground=$fgText pose=$pose"
        [ordered]@{ keys = $keyNames; ms = $Ms; focus = $how; foregroundAfter = $fgAfter; foreground = $fgText; pose = $pose } | ConvertTo-Json
        if (-not $fgAfter) { exit 1 }
    }

    'drag' {
        # Presses the right mouse button in the middle of the window, moves the mouse by
        # -Dx, -Dy in -Steps relative moves (SendInput), then releases the button.
        $s = Get-State $Run
        if (-not (Get-OurProcess $s)) { throw 'Renderer from this run is not running.' }
        if ($Steps -lt 1) { throw '-Steps must be at least 1.' }
        $hwnd = [IntPtr][int64]$s.hwnd
        Wait-Idle
        $how = Set-Foreground $hwnd
        [VR]::CursorToClientCenter($hwnd)
        Start-Sleep -Milliseconds 50
        [VR]::RightButton($true)
        try {
            Start-Sleep -Milliseconds 50
            for ($i = 1; $i -le $Steps; $i++) {
                # Each step goes to the next point on the line, so the steps add up to exactly -Dx, -Dy.
                $stepX = [math]::Floor($Dx * $i / $Steps) - [math]::Floor($Dx * ($i - 1) / $Steps)
                $stepY = [math]::Floor($Dy * $i / $Steps) - [math]::Floor($Dy * ($i - 1) / $Steps)
                [VR]::MouseMove([int]$stepX, [int]$stepY)
                Start-Sleep -Milliseconds 16   # about one frame at 60 FPS
            }
        } finally {
            [VR]::RightButton($false)
        }
        Start-Sleep -Milliseconds 200
        $fgAfter = [VR]::GetForegroundWindow() -eq $hwnd
        $fgText = [VR]::ForegroundText()
        $pose = Get-LastPose $Run
        Write-Step $Run "drag right button by ($Dx, $Dy) in $Steps steps focus=$how foregroundAfter=$fgAfter foreground=$fgText pose=$pose"
        [ordered]@{ dx = $Dx; dy = $Dy; steps = $Steps; focus = $how; foregroundAfter = $fgAfter; foreground = $fgText; pose = $pose } | ConvertTo-Json
        if (-not $fgAfter) { exit 1 }
    }

    'cleanup' {
        # Stops only the process this run started. Never touches the evidence files.
        $s = Get-State $Run
        $p = Get-OurProcess $s
        if ($p) { Stop-Process -Id $p.Id -Force; Write-Step $Run "cleanup: killed pid=$($p.Id)" }
        else { Write-Step $Run 'cleanup: nothing to stop' }
        Write-Host "Evidence kept in $Run"
    }

    'capture' {
        # Runs the exe in capture mode (no window) and waits for it to finish.
        # Build first, so the exe always matches the source. On 2026-12-20 a stale debug exe
        # (left from a deliberately broken experiment) made a wrong golden pass its check.
        Push-Location $Repo
        try { cargo build 2>&1 | Out-Host; if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" } } finally { Pop-Location }
        if (-not $Out) { throw 'Pass -Out <png>.' }
        # The exe runs in the repo folder, so turn a relative -Out into a full path first.
        $outPath = [System.IO.Path]::GetFullPath($Out, $PWD.Path)
        $id = "$(Get-Date -Format 'yyyyMMdd-HHmmss')-capture-$Backend-$(Get-Random -Maximum 9999)"
        $runDir = Join-Path $Repo "target/verify/$id"
        New-Item -ItemType Directory -Force $runDir | Out-Null
        $stdout = Join-Path $runDir 'stdout.txt'; $stderr = Join-Path $runDir 'stderr.txt'

        # The child inherits this script's environment, so set the backend here only.
        if ($Backend -eq 'default') { Remove-Item Env:WGPU_BACKEND -ErrorAction SilentlyContinue } else { $env:WGPU_BACKEND = $Backend }
        if ($RustLog) { $env:RUST_LOG = $RustLog }
        $exeArgs = @('--capture', "`"$outPath`"", '--size', $Size)
        if ($Camera) { $exeArgs += '--camera', $Camera }
        $exeArgs += Split-ExtraArgs $ExtraArgs
        Write-Step $runDir "capture backend=$Backend args=$($exeArgs -join ' ')"
        $p = Start-Process -FilePath $Exe -ArgumentList $exeArgs -WorkingDirectory $Repo -Wait -PassThru -NoNewWindow `
            -RedirectStandardOutput $stdout -RedirectStandardError $stderr
        $code = $p.ExitCode
        Set-Content (Join-Path $runDir 'exitcode.txt') $code

        $saved = (Test-Path $outPath)
        if ($saved) { Copy-Item $outPath (Join-Path $runDir (Split-Path $outPath -Leaf)) }
        Write-Step $runDir "capture: exitCode=$code saved=$saved out=$outPath"
        Get-Content $stdout
        Write-Output $runDir
        if ($code -ne 0 -or -not $saved) { exit 1 }
    }

    'compare' {
        # Compares two PNGs pixel by pixel. Read-only, so it makes no run folder.
        if (-not $A -or -not $B) { throw 'Pass -A <png> -B <png>.' }
        # .NET resolves relative paths against its own folder, not PowerShell's, so resolve them here.
        $pathA = (Resolve-Path $A).Path; $pathB = (Resolve-Path $B).Path
        $bmpA = [System.Drawing.Bitmap]::new($pathA); $bmpB = [System.Drawing.Bitmap]::new($pathB)
        try {
            $sameSize = $bmpA.Width -eq $bmpB.Width -and $bmpA.Height -eq $bmpB.Height
            $report = [ordered]@{ a = $pathA; b = $pathB; size = "$($bmpA.Width)x$($bmpA.Height)" }
            if ($sameSize) {
                $counts = [VR]::DiffCounts($bmpA, $bmpB)
                $report.changedFraction = [math]::Round([VR]::Diff($bmpA, $bmpB), 6)
                $report.changedPixels = $counts[0]
                $report.exactDifferentPixels = $counts[1]
            } else {
                $report.size = "$($bmpA.Width)x$($bmpA.Height) vs $($bmpB.Width)x$($bmpB.Height)"
            }
        } finally {
            # A loaded Bitmap keeps its file locked until it is disposed.
            $bmpA.Dispose(); $bmpB.Dispose()
        }
        if ($sameSize) {
            # FLIP (0 = same, 1 = most different) sees brightness and colour changes that
            # changedFraction misses, such as +0.5 EV.
            $imgcheck = Join-Path $Repo 'target/debug/imgcheck.exe'
            if (-not (Test-Path $imgcheck)) { throw "No binary at $imgcheck. Run: verify.ps1 build" }
            $flipArgs = @('flip', $pathA, $pathB)
            if ($Heatmap) {
                $heatmapPath = [IO.Path]::GetFullPath($Heatmap, (Get-Location).Path)
                $flipArgs += '--heatmap', $heatmapPath
            }
            $flip = & $imgcheck @flipArgs | ConvertFrom-Json
            if ($LASTEXITCODE -ne 0) { throw "imgcheck flip failed ($LASTEXITCODE)" }
            $report.meanFlip = $flip.mean
            $report.p99Flip = $flip.p99
            if ($Heatmap) { $report.heatmap = $heatmapPath }
        }
        $report | ConvertTo-Json
        if (-not $sameSize -or $report.changedFraction -gt $MaxFraction -or $report.meanFlip -gt $MaxFlip) { exit 1 }
    }

    'bench' {
        # Times frames in a release build: a debug build measures the debug CPU code, not the renderer.
        Push-Location $Repo
        try { cargo build --release | Out-Host; if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed ($LASTEXITCODE)" } } finally { Pop-Location }
        $releaseExe = Join-Path $Repo 'target/release/rust_gpu_renderer.exe'

        $id = "$(Get-Date -Format 'yyyyMMdd-HHmmss')-bench-$Backend-$(Get-Random -Maximum 9999)"
        $runDir = Join-Path $Repo "target/verify/$id"
        New-Item -ItemType Directory -Force $runDir | Out-Null

        # -Environment changes variables for the child process only. A $null value removes one.
        $childEnv = @{ WGPU_BACKEND = if ($Backend -eq 'default') { $null } else { $Backend } }
        if ($RustLog) { $childEnv.RUST_LOG = $RustLog }
        $exeArgs = @('--bench', $Frames, '--size', $Size)
        if ($Camera) { $exeArgs += '--camera', $Camera }
        $exeArgs += Split-ExtraArgs $ExtraArgs
        Write-Step $runDir "bench backend=$Backend runs=$Runs args=$($exeArgs -join ' ')"

        $gpuMedians = @(); $cpuMedians = @(); $failures = @(); $gpuSupported = $true
        for ($i = 1; $i -le $Runs; $i++) {
            $outFile = Join-Path $runDir "bench-$i.txt"
            $errFile = Join-Path $runDir "bench-$i-stderr.txt"
            $p = Start-Process -FilePath $releaseExe -ArgumentList $exeArgs -WorkingDirectory $Repo -Wait -PassThru -NoNewWindow `
                -Environment $childEnv -RedirectStandardOutput $outFile -RedirectStandardError $errFile
            $text = Get-Content $outFile -Raw
            $gpu = Get-BenchMedian $text 'gpu frame ms'
            $cpu = Get-BenchMedian $text 'cpu frame ms'
            Write-Step $runDir "bench run ${i}: exitCode=$($p.ExitCode) gpuMedian=$gpu cpuMedian=$cpu"

            if ($p.ExitCode -ne 0 -or $null -eq $cpu) { $failures += "run ${i}: exitCode=$($p.ExitCode), see $outFile"; continue }
            $cpuMedians += $cpu
            if ($text -match '(?m)^gpu frame ms: unsupported') { $gpuSupported = $false }
            elseif ($null -eq $gpu -or [double]::IsNaN($gpu) -or $gpu -le 0) { $failures += "run ${i}: bad GPU median '$gpu'" }
            else { $gpuMedians += $gpu }
        }

        $haveGpu = $gpuSupported -and $gpuMedians.Count -gt 0
        $haveCpu = $cpuMedians.Count -gt 0
        [ordered]@{
            backend            = $Backend
            size               = $Size
            frames             = $Frames
            runs               = $Runs
            gpuMedianOfMedians = if ($haveGpu) { Get-Median $gpuMedians } else { $null }
            gpuSpread          = if ($haveGpu) { Get-Spread $gpuMedians } else { $null }
            cpuMedianOfMedians = if ($haveCpu) { Get-Median $cpuMedians } else { $null }
            cpuSpread          = if ($haveCpu) { Get-Spread $cpuMedians } else { $null }
            gpuMedians         = @($gpuMedians)
        } | ConvertTo-Json
        foreach ($f in $failures) { Write-Step $runDir "FAILED $f" }
        Write-Output $runDir
        if ($failures.Count -gt 0) { exit 1 }
    }

    'furnace' {
        # The white furnace (docs/phase-2-plan.md, 2.6): every sphere of tests/data/spheres.gltf is white
        # and lit only by a uniform sky, so a surface that keeps and loses no energy looks exactly like
        # the sky behind it. Build first, like capture, so the exe matches the source.
        Push-Location $Repo
        try { cargo build 2>&1 | Out-Host; if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" } } finally { Pop-Location }
        $id = "$(Get-Date -Format 'yyyyMMdd-HHmmss')-furnace-$Backend-$(Get-Random -Maximum 9999)"
        $runDir = Join-Path $Repo "target/verify/$id"
        New-Item -ItemType Directory -Force $runDir | Out-Null
        $stdout = Join-Path $runDir 'stdout.txt'; $stderr = Join-Path $runDir 'stderr.txt'
        $png = Join-Path $runDir 'furnace.png'

        if ($Backend -eq 'default') { Remove-Item Env:WGPU_BACKEND -ErrorAction SilentlyContinue } else { $env:WGPU_BACKEND = $Backend }
        # EV100 -0.263 makes the exposure 1 (--ev100 alone means a manual exposure, not metered), and --tonemap none writes the HDR value as it is. A sky of
        # 0.5029 nits then lands on the centre of 8-bit sRGB code 188. One code step is 1.2% of the light
        # here; with the sky at 0.5, on the edge between codes 187 and 188, a sphere 0.01% brighter read
        # as 1.2% brighter. The camera and the 1280x720 size (wide enough for all 6 columns) must match
        # `imgcheck furnace`, which works out where each sphere is.
        $scene = Join-Path $Repo 'tests/data/spheres.gltf'
        $exeArgs = @('--capture', "`"$png`"", '--size', '1280x720', '--scene', "`"$scene`"", '--env', 'uniform:0.5029',
            '--tonemap', 'none', '--ev100', '-0.263', '--camera', '0,0,2.3,0,0')
        Write-Step $runDir "furnace backend=$Backend args=$($exeArgs -join ' ')"
        $p = Start-Process -FilePath $Exe -ArgumentList $exeArgs -WorkingDirectory $Repo -Wait -PassThru -NoNewWindow `
            -RedirectStandardOutput $stdout -RedirectStandardError $stderr
        if ($p.ExitCode -ne 0 -or -not (Test-Path $png)) { Get-Content $stderr; throw "furnace capture failed ($($p.ExitCode))" }

        # The measured pixels, marked in measured.png: red inside each sphere, green for the sky.
        $imgcheck = Join-Path $Repo 'target/debug/imgcheck.exe'
        $line = & $imgcheck furnace $png --marked (Join-Path $runDir 'measured.png')
        if ($LASTEXITCODE -ne 0) { throw "imgcheck furnace failed ($LASTEXITCODE)" }
        $result = $line | ConvertFrom-Json
        $pass = $result.worstDielectric -le $MaxDielectric -and $result.worstMetal -le $MaxMetal
        Write-Step $runDir "furnace: $line pass=$pass"
        $line
        Write-Output $runDir
        if (-not $pass) { exit 1 }
    }

    'shadow' {
        # The sun shadow check (docs/phase-2-plan.md, 2.7): the floor under the left arcade, which the
        # sun reached before 2.7, must lose more than half its light, and the sunlit patch on the atrium
        # floor at the golden pose must keep at least 90% of it. Captures use --tonemap none and one stop
        # less exposure, so the 8-bit output is linear light (no region clips) up to the sRGB encoding,
        # which imgcheck undoes. Build first, like capture, so the exe matches the source.
        Push-Location $Repo
        try { cargo build 2>&1 | Out-Host; if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" } } finally { Pop-Location }
        $id = "$(Get-Date -Format 'yyyyMMdd-HHmmss')-shadow-$Backend-$(Get-Random -Maximum 9999)"
        $runDir = Join-Path $Repo "target/verify/$id"
        New-Item -ItemType Directory -Force $runDir | Out-Null
        if ($Backend -eq 'default') { Remove-Item Env:WGPU_BACKEND -ErrorAction SilentlyContinue } else { $env:WGPU_BACKEND = $Backend }
        $imgcheck = Join-Path $Repo 'target/debug/imgcheck.exe'
        $scene = Join-Path $Repo 'assets/external/sponza/Sponza.gltf'
        # Each pose and the one pixel rectangle (x, y, width, height at 1280x720) measured in it.
        $checks = @(
            @{ Name = 'arcade_floor'; Camera = '0.6,-0.45,0.45,-90,-5'; Rect = '480,460,480,240' },
            @{ Name = 'floor_patch'; Camera = '1,-0.35,0,-90,5'; Rect = '420,655,180,60' }
        )
        # $More adds flags for one exe only: an older -BaseExe may not know them.
        function Measure-Shadow([string]$ExeToRun, [string]$Tag, [string[]]$More = @()) {
            $means = @{}
            foreach ($c in $checks) {
                $png = Join-Path $runDir "$Tag-$($c.Name).png"
                $exeArgs = @('--capture', "`"$png`"", '--size', '1280x720', '--scene', "`"$scene`"", '--camera', $c.Camera,
                    '--tonemap', 'none', '--exposure', '-1') + $More
                $p = Start-Process -FilePath $ExeToRun -ArgumentList $exeArgs -WorkingDirectory $Repo -Wait -PassThru -NoNewWindow `
                    -RedirectStandardOutput (Join-Path $runDir "$Tag-$($c.Name)-stdout.txt") -RedirectStandardError (Join-Path $runDir "$Tag-$($c.Name)-stderr.txt")
                if ($p.ExitCode -ne 0) { throw "$Tag capture of $($c.Name) failed ($($p.ExitCode))" }
                $line = & $imgcheck regions $png "$($c.Name)=$($c.Rect)" --marked (Join-Path $runDir "$Tag-$($c.Name)-marked.png")
                if ($LASTEXITCODE -ne 0) { throw "imgcheck regions failed ($LASTEXITCODE)" }
                Write-Step $runDir "shadow ${Tag}: $line"
                $means[$c.Name] = ($line | ConvertFrom-Json).($c.Name).mean
            }
            $means
        }
        # Since 3.2 the probes also take away sky light the floor can't see (the sunlit patch keeps 78% of
        # its 2.6 light), so the shadow map is measured with --probes off, the 2.7 frame. Since 3.3 the
        # exposure is metered by default, so the captures fix it at EV100 15 (--exposure-mode manual).
        # Since 4.1 ambient occlusion also darkens the sky light in corners, so it is off too.
        # Since 4.2 TAA's jitter and texture mip bias move the means by up to 0.2% (0.3671 and 0.999
        # with TAA), so it is off too. Since 4.3 bloom moves 0.4% of the sunlit patch's light into
        # the shade around it (0.3677 and 0.9961 with bloom), so it is off too.
        $after = Measure-Shadow $Exe 'after' @('--probes', 'off', '--exposure-mode', 'manual', '--ao', 'off', '--aa', 'off', '--bloom', '0')
        # The 2.6 parent (7b48b15), release, Vulkan. DX12 measured the same to 3 digits.
        $before = if ($BaseExe) { Measure-Shadow ([IO.Path]::GetFullPath($BaseExe, $PWD.Path)) 'before' } else { @{ arcade_floor = 0.12796; floor_patch = 0.12161 } }
        $arcade = $after.arcade_floor / $before.arcade_floor
        $patch = $after.floor_patch / $before.floor_patch
        $pass = $arcade -lt 0.5 -and $patch -ge 0.9
        $result = [ordered]@{ arcadeFloorRatio = [math]::Round($arcade, 4); floorPatchRatio = [math]::Round($patch, 4); before = $before; after = $after; pass = $pass }
        Write-Step $runDir "shadow: arcade=$arcade patch=$patch pass=$pass"
        $result | ConvertTo-Json -Compress
        Write-Output $runDir
        if (-not $pass) { exit 1 }
    }

    'reference' {
        # The reference score (docs/phase-3-plan.md, "How every PR is verified"): six Sponza poses, each
        # scored with mean FLIP against the path-traced reference at 640x360, once at EV100 15 and once
        # with both images exposed so the reference's log-average luminance is 0.18. The reference is
        # rendered by the release exe's --reference (CPU only, so -Backend does not change it) and
        # cached in target/reference/; render it again after a change to the scene, sky or BRDF.
        Push-Location $Repo
        try {
            cargo build 2>&1 | Out-Host; if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
            if ($Render) { cargo build --release 2>&1 | Out-Host; if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed ($LASTEXITCODE)" } }
        } finally { Pop-Location }
        $id = "$(Get-Date -Format 'yyyyMMdd-HHmmss')-reference-$Backend-$(Get-Random -Maximum 9999)"
        $runDir = Join-Path $Repo "target/verify/$id"
        New-Item -ItemType Directory -Force $runDir | Out-Null
        $cache = Join-Path $Repo 'target/reference'
        New-Item -ItemType Directory -Force $cache | Out-Null
        $imgcheck = Join-Path $Repo 'target/debug/imgcheck.exe'
        $scene = Join-Path $Repo 'assets/external/sponza/Sponza.gltf'
        $refSize = '640x360'
        $poses = [ordered]@{
            golden = '1,-0.35,0,-90,5'; default = '0,2,6,0,-18.43'; arcade = '0.6,-0.45,0.45,-90,-5'
            floor = '0.3,-0.3,0.0,90,-30'; atrium = '0.7,-0.55,0.1,280,38'; plants = '0.6,-0.5,0.05,240,20'
        }

        if ($Render) {
            $releaseExe = Join-Path $Repo 'target/release/rust_gpu_renderer.exe'
            $seconds = [ordered]@{}
            foreach ($pose in $poses.Keys) {
                $png = Join-Path $cache "$pose.png"
                $exeArgs = @('--reference', "`"$png`"", '--spp', $Spp, '--size', $refSize, '--scene', "`"$scene`"", '--camera', $poses[$pose])
                Write-Step $runDir "reference render $pose args=$($exeArgs -join ' ')"
                $start = Get-Date
                $p = Start-Process -FilePath $releaseExe -ArgumentList $exeArgs -WorkingDirectory $Repo -Wait -PassThru -NoNewWindow `
                    -RedirectStandardOutput (Join-Path $runDir "render-$pose-stdout.txt") -RedirectStandardError (Join-Path $runDir "render-$pose-stderr.txt")
                if ($p.ExitCode -ne 0) { throw "reference render of $pose failed ($($p.ExitCode))" }
                $seconds[$pose] = [math]::Round(((Get-Date) - $start).TotalSeconds, 1)
                Write-Step $runDir "reference render ${pose}: $($seconds[$pose]) s"
            }
            $commit = (git -C $Repo rev-parse --short HEAD)
            [ordered]@{ spp = $Spp; size = $refSize; commit = $commit; seconds = $seconds } | ConvertTo-Json | Set-Content (Join-Path $cache 'render.json')
        }
        foreach ($pose in $poses.Keys) {
            if (-not (Test-Path (Join-Path $cache "$pose.hdr"))) { throw "No cached reference for $pose in $cache. Run: verify.ps1 reference -Render" }
        }

        if ($Backend -eq 'default') { Remove-Item Env:WGPU_BACKEND -ErrorAction SilentlyContinue } else { $env:WGPU_BACKEND = $Backend }
        function Invoke-Capture([string]$Png, [string]$PoseCamera, [string[]]$More) {
            # --bloom 0 since 4.3: bloom is a lens, which the reference does not have (operator,
            # 2026-12-29). -ExtraArgs comes after it, so -ExtraArgs --bloom,0.04 scores bloom.
            $exeArgs = @('--capture', "`"$Png`"", '--size', $refSize, '--scene', "`"$scene`"", '--camera', $PoseCamera, '--bloom', '0') + $More + (Split-ExtraArgs $ExtraArgs)
            $tag = [IO.Path]::GetFileNameWithoutExtension($Png)
            $p = Start-Process -FilePath $Exe -ArgumentList $exeArgs -WorkingDirectory $Repo -Wait -PassThru -NoNewWindow `
                -RedirectStandardOutput (Join-Path $runDir "$tag-stdout.txt") -RedirectStandardError (Join-Path $runDir "$tag-stderr.txt")
            if ($p.ExitCode -ne 0) { throw "capture $tag failed ($($p.ExitCode))" }
        }
        function Get-Flip([string]$Reference, [string]$Test, [string]$Map) {
            $line = & $imgcheck flip $Reference $Test --heatmap $Map
            if ($LASTEXITCODE -ne 0) { throw "imgcheck flip failed ($LASTEXITCODE)" }
            [math]::Round(($line | ConvertFrom-Json).mean, 4)
        }
        $scores = [ordered]@{}
        foreach ($pose in $poses.Keys) {
            $refHdr = Join-Path $cache "$pose.hdr"
            $ev = (& $imgcheck autoev $refHdr | ConvertFrom-Json).ev
            if ($LASTEXITCODE -ne 0) { throw "imgcheck autoev failed ($LASTEXITCODE)" }
            $evText = $ev.ToString('0.####', [cultureinfo]::InvariantCulture)
            $refAe = Join-Path $runDir "$pose.ref.ae.png"
            & $imgcheck tonemap $refHdr $refAe --exposure $evText | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "imgcheck tonemap failed ($LASTEXITCODE)" }
            # EV15 and auto fix the exposure (since 3.3 the exe meters its own by default), so both
            # columns compare the light alone. "own" is the exe's own auto exposure (no exposure flags)
            # against the auto-exposed reference, and ownEv100 the EV100 it metered, against
            # targetEv100, the EV100 that gives the reference's log-average 0.18 (15 - autoEv).
            $ours = Join-Path $runDir "$pose.png"; $oursAe = Join-Path $runDir "$pose.ae.png"; $oursOwn = Join-Path $runDir "$pose.own.png"
            Invoke-Capture $ours $poses[$pose] @('--exposure-mode', 'manual')
            Invoke-Capture $oursAe $poses[$pose] @('--exposure-mode', 'manual', '--exposure', $evText)
            Invoke-Capture $oursOwn $poses[$pose] @()
            $metered = Select-String -Path (Join-Path $runDir "$pose.own-stdout.txt") -Pattern 'Auto exposure: EV100 (-?[0-9.]+)' |
                Select-Object -First 1
            if (-not $metered) { throw "capture $pose.own printed no 'Auto exposure' line" }
            $scores[$pose] = [ordered]@{
                ev15  = Get-Flip (Join-Path $cache "$pose.png") $ours (Join-Path $runDir "$pose.flip.png")
                auto  = Get-Flip $refAe $oursAe (Join-Path $runDir "$pose.ae.flip.png")
                own   = Get-Flip $refAe $oursOwn (Join-Path $runDir "$pose.own.flip.png")
                autoEv = [math]::Round($ev, 2)
                ownEv100 = [double]::Parse($metered.Matches[0].Groups[1].Value, [cultureinfo]::InvariantCulture)
                targetEv100 = [math]::Round(15 - $ev, 2)
            }
            Write-Step $runDir "reference ${pose}: ev15=$($scores[$pose].ev15) auto=$($scores[$pose].auto) own=$($scores[$pose].own) autoEv=$evText ownEv100=$($scores[$pose].ownEv100)"
        }
        $scores | ConvertTo-Json | Set-Content (Join-Path $runDir 'scores.json')

        $worse = @()
        if ($BaseScores) {
            $base = Get-Content ([IO.Path]::GetFullPath($BaseScores, $PWD.Path)) -Raw | ConvertFrom-Json
            foreach ($pose in $poses.Keys) {
                foreach ($column in 'ev15', 'auto') {
                    $delta = $scores[$pose].$column - $base.$pose.$column
                    if ($delta -gt $MaxWorse) { $worse += "$pose $column worse by $([math]::Round($delta, 4))" }
                }
            }
        }
        Write-Host ('{0,-8} {1,8} {2,8} {3,8} {4,8} {5,9} {6,9}' -f 'pose', 'EV15', 'auto', 'own', 'autoEV', 'ownEV100', 'target')
        foreach ($pose in $poses.Keys) {
            $s = $scores[$pose]
            Write-Host ('{0,-8} {1,8:0.0000} {2,8:0.0000} {3,8:0.0000} {4,8:0.00} {5,9:0.00} {6,9:0.00}' -f $pose, $s.ev15, $s.auto, $s.own, $s.autoEv, $s.ownEv100, $s.targetEv100)
        }
        foreach ($w in $worse) { Write-Step $runDir "FAILED $w" }
        $scores | ConvertTo-Json -Compress
        Write-Output $runDir
        if ($worse.Count -gt 0) { exit 1 }
    }

    'taa' {
        # The TAA checks (docs/phase-4-plan.md, 4.2). The path-traced reference can't judge
        # anti-aliasing, so TAA is scored against our own frame supersampled 2x2 (drawn at twice
        # the size with --aa off, averaged in HDR, then tone mapped), at 2560x1440. Still: golden,
        # atrium and plants, native (--aa off) and TAA (32 frames at the pose). Motion: --pan
        # sequences, each frame scored against the supersampled frame of the same camera (error)
        # and against the frame before it (flicker). Every image of a pose uses the EV100 our auto
        # exposure meters there with --aa off, and goes through imgcheck's CPU AgX. Release build:
        # the 5120x2880 sequences are slow in debug.
        Push-Location $Repo
        try { cargo build --release 2>&1 | Out-Host; if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed ($LASTEXITCODE)" } } finally { Pop-Location }
        $releaseExe = Join-Path $Repo 'target/release/rust_gpu_renderer.exe'
        $imgcheck = Join-Path $Repo 'target/release/imgcheck.exe'
        $id = "$(Get-Date -Format 'yyyyMMdd-HHmmss')-taa-$Backend-$(Get-Random -Maximum 9999)"
        $runDir = Join-Path $Repo "target/verify/$id"
        New-Item -ItemType Directory -Force $runDir | Out-Null
        if ($Backend -eq 'default') { Remove-Item Env:WGPU_BACKEND -ErrorAction SilentlyContinue } else { $env:WGPU_BACKEND = $Backend }
        $scene = Join-Path $Repo 'assets/external/sponza/Sponza.gltf'
        $size = '2560x1440'; $bigSize = '5120x2880'
        # Since 4.3 every image is drawn with --bloom 0, so the check measures TAA alone.
        function Invoke-Renderer([string]$Tag, [string[]]$More) {
            $exeArgs = @('--scene', "`"$scene`"", '--bloom', '0') + $More
            $stdout = Join-Path $runDir "$Tag-stdout.txt"
            $p = Start-Process -FilePath $releaseExe -ArgumentList $exeArgs -WorkingDirectory $Repo -Wait -PassThru -NoNewWindow `
                -RedirectStandardOutput $stdout -RedirectStandardError (Join-Path $runDir "$Tag-stderr.txt")
            if ($p.ExitCode -ne 0) { throw "$Tag failed ($($p.ExitCode))" }
            Get-Content $stdout -Raw
        }
        function Invoke-ImgCheck([string[]]$Items) {
            $line = & $imgcheck @Items
            if ($LASTEXITCODE -ne 0) { throw "imgcheck $($Items[0]) failed ($LASTEXITCODE)" }
            $line
        }
        # The EV100 our auto exposure meters at a pose, as text for --ev100.
        function Get-Ev100([string]$Tag, [string]$PoseCamera) {
            $text = Invoke-Renderer "$Tag-meter" @('--capture', "`"$(Join-Path $runDir "$Tag-meter.png")`"", '--size', $size, '--camera', $PoseCamera, '--aa', 'off')
            if ($text -notmatch 'Auto exposure: EV100 (-?[0-9.]+)') { throw "$Tag printed no 'Auto exposure' line" }
            $Matches[1]
        }
        $fails = @()
        $result = [ordered]@{ still = [ordered]@{}; motion = [ordered]@{} }

        # Still: TAA must beat native by $MinStillGain (plants $MinPlantsGain: its leaves already
        # come out close to the supersampled frame).
        $stills = [ordered]@{ golden = '1,-0.35,0,-90,5'; atrium = '0.7,-0.55,0.1,280,38'; plants = '0.6,-0.5,0.05,240,20' }
        foreach ($pose in $stills.Keys) {
            $ev = Get-Ev100 $pose $stills[$pose]
            $common = @('--camera', $stills[$pose], '--ev100', $ev)
            $big = Join-Path $runDir "$pose.ss.big.hdr"
            Invoke-Renderer "$pose.ss" (@('--capture-hdr', "`"$big`"", '--size', $bigSize, '--aa', 'off') + $common) | Out-Null
            $ssHdr = Join-Path $runDir "$pose.ss.hdr"
            Invoke-ImgCheck @('down', $big, $ssHdr, '2') | Out-Null
            Remove-Item $big
            $scores = [ordered]@{ ev100 = [double]::Parse($ev, [cultureinfo]::InvariantCulture) }
            foreach ($m in @(@('ss', $null), @('native', 'off'), @('taa', 'taa'))) {
                $hdr = Join-Path $runDir "$pose.$($m[0]).hdr"
                if ($m[1]) { Invoke-Renderer "$pose.$($m[0])" (@('--capture-hdr', "`"$hdr`"", '--size', $size, '--aa', $m[1]) + $common) | Out-Null }
                Invoke-ImgCheck @('tonemap', $hdr, (Join-Path $runDir "$pose.$($m[0]).png")) | Out-Null
                Remove-Item $hdr
            }
            foreach ($m in 'native', 'taa') {
                $line = Invoke-ImgCheck @('flip', (Join-Path $runDir "$pose.ss.png"), (Join-Path $runDir "$pose.$m.png"), '--heatmap', (Join-Path $runDir "$pose.$m.flip.png"))
                $scores[$m] = [math]::Round(($line | ConvertFrom-Json).mean, 5)
            }
            $scores.gain = [math]::Round($scores.native - $scores.taa, 5)
            $limit = if ($pose -eq 'plants') { $MinPlantsGain } else { $MinStillGain }
            if ($scores.gain -lt $limit) { $fails += "still $pose gains $($scores.gain), below $limit" }
            $result.still[$pose] = $scores
            Write-Step $runDir "taa still ${pose}: $($scores | ConvertTo-Json -Compress)"
        }

        # Motion: a slow pan at the golden pose (0.01 degrees, about 0.35 pixels, per frame) and a
        # sideways walk past the left arcade's columns, the curtain, the hanging lamp's chains and a
        # plant. Frames from 8 on are scored (TAA has warmed up). The native run also saves each
        # pixel's age, the frames since its surface came into view (--pan-ages), so the walk's
        # uncovered pixels can be scored on their own.
        $pans = [ordered]@{
            slow = @{ Camera = '1,-0.35,0,-90,5'; Pan = '24,0.01,0'; Last = 23 }
            walk = @{ Camera = '0.6,-0.45,0.1,0,0'; Pan = '32,0,0.002'; Last = 31 }
        }
        foreach ($name in $pans.Keys) {
            $pan = $pans[$name]
            $ev = Get-Ev100 $name $pan.Camera
            $dir = Join-Path $runDir $name
            New-Item -ItemType Directory -Force $dir | Out-Null
            $common = @('--camera', $pan.Camera, '--ev100', $ev, '--pan', $pan.Pan)
            Invoke-Renderer "$name.ss" (@('--capture', "`"$(Join-Path $dir 'ss.png')`"", '--size', $bigSize, '--downsample', '2', '--aa', 'off') + $common) | Out-Null
            Invoke-Renderer "$name.native" (@('--capture', "`"$(Join-Path $dir 'native.png')`"", '--size', $size, '--aa', 'off', '--pan-ages') + $common) | Out-Null
            Invoke-Renderer "$name.taa" (@('--capture', "`"$(Join-Path $dir 'taa.png')`"", '--size', $size) + $common) | Out-Null
            $seq = @{}
            foreach ($m in 'native', 'taa') {
                $seq[$m] = Invoke-ImgCheck @('seq', (Join-Path $dir 'ss'), (Join-Path $dir $m), '8', "$($pan.Last)", '--ages', (Join-Path $dir 'native')) | ConvertFrom-Json
            }
            $scores = [ordered]@{
                ev100 = [double]::Parse($ev, [cultureinfo]::InvariantCulture)
                nativeError = $seq.native.error; taaError = $seq.taa.error
                nativeFlicker = $seq.native.flicker; taaFlicker = $seq.taa.flicker; ssFlicker = $seq.taa.referenceFlicker
            }
            if ($seq.taa.error -gt $seq.native.error + $MaxMotionWorse) { $fails += "$name error $($seq.taa.error) worse than native $($seq.native.error) by more than $MaxMotionWorse" }
            if ($name -eq 'slow') {
                # Edges crawl less (flicker below native's), but TAA does not smear what really
                # moves (at least $MinFlickerShare of the supersampled sequence's flicker).
                if ($seq.taa.flicker -ge $seq.native.flicker) { $fails += "slow flicker $($seq.taa.flicker) not below native $($seq.native.flicker)" }
                if ($seq.taa.flicker -lt $MinFlickerShare * $seq.taa.referenceFlicker) { $fails += "slow flicker $($seq.taa.flicker) below $MinFlickerShare of the supersampled $($seq.taa.referenceFlicker)" }
            } else {
                # Uncovered pixels settle: 8 to 15 frames after their surface came into view
                # (the native run's ages), TAA's error there is at most $MaxSettleGap above
                # native's on the same pixels.
                $pooled = {
                    param($bins)
                    $sum = 0.0; $count = 0.0
                    foreach ($b in $bins[8..15]) { $sum += $b[0] * $b[1]; $count += $b[1] }
                    $sum / $count
                }
                $scores.nativeSettled = [math]::Round((& $pooled $seq.native.errorByAge), 5)
                $scores.taaSettled = [math]::Round((& $pooled $seq.taa.errorByAge), 5)
                $scores.nativeUncovered = $seq.native.errorByAge[0][0]; $scores.taaUncovered = $seq.taa.errorByAge[0][0]
                if ($scores.taaSettled -gt $scores.nativeSettled + $MaxSettleGap) { $fails += "walk: pixels uncovered 8 to 15 frames ago score $($scores.taaSettled), more than $MaxSettleGap above native's $($scores.nativeSettled)" }
            }
            $result.motion[$name] = $scores
            Write-Step $runDir "taa motion ${name}: $($scores | ConvertTo-Json -Compress)"
        }
        $result.pass = $fails.Count -eq 0
        $result | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $runDir 'scores.json')
        foreach ($f in $fails) { Write-Step $runDir "FAILED $f" }
        $result | ConvertTo-Json -Depth 5 -Compress
        Write-Output $runDir
        if ($fails.Count -gt 0) { exit 1 }
    }
    'imports' {
        # The exe must run on a clean Windows PC (CLAUDE.md, "Nothing to install"), so it may
        # import only DLLs that ship with Windows or with the GPU driver. Read-only: no run folder.
        if ($ExePath) {
            $target = (Resolve-Path $ExePath).Path
        } else {
            Push-Location $Repo
            try { cargo build --release | Out-Host; if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed ($LASTEXITCODE)" } } finally { Pop-Location }
            $target = Join-Path $Repo 'target/release/rust_gpu_renderer.exe'
        }
        # Windows system DLLs, plus the driver's vulkan-1.dll and opengl32.dll. Not on the list,
        # on purpose: vcruntime140.dll and msvcp140.dll (the Visual C++ Redistributable) and
        # dxcompiler.dll (the DirectX SDK), which a clean PC may not have.
        $allowed = @(
            'kernel32.dll', 'kernelbase.dll', 'ntdll.dll', 'user32.dll', 'gdi32.dll', 'advapi32.dll',
            'ole32.dll', 'oleaut32.dll', 'shell32.dll', 'shlwapi.dll', 'comctl32.dll', 'comdlg32.dll',
            'imm32.dll', 'dwmapi.dll', 'uxtheme.dll', 'propsys.dll', 'userenv.dll', 'ws2_32.dll',
            'bcrypt.dll', 'bcryptprimitives.dll', 'crypt32.dll', 'secur32.dll', 'version.dll',
            'winmm.dll', 'setupapi.dll', 'cfgmgr32.dll', 'hid.dll', 'dbghelp.dll', 'combase.dll',
            'd3d12.dll', 'dxgi.dll', 'dcomp.dll', 'd3dcompiler_47.dll',
            'vulkan-1.dll', 'opengl32.dll'
        )
        $dlls = @([VR]::PeImports($target) | ForEach-Object { $_.ToLowerInvariant() } | Sort-Object -Unique)
        $bad = @($dlls | Where-Object { $_ -notlike 'api-ms-win-*' -and $allowed -notcontains $_ })
        [ordered]@{
            exe        = $target
            sizeBytes  = (Get-Item $target).Length
            imports    = $dlls
            disallowed = $bad
        } | ConvertTo-Json
        if ($bad.Count -gt 0) { exit 1 }
    }
}
