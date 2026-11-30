# Run by scripts/test-windows-renderer in the test user's Remote Desktop session on TCSBackEnd.
# Writes one line per check to out\results.txt, each app's stderr to out\*.err, then out\done.txt.
$ErrorActionPreference = 'Stop'
$dir = 'C:\sebwatch-test'
$out = "$dir\out"
$results = "$out\results.txt"
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class W {
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("kernel32.dll")] public static extern IntPtr GetConsoleWindow();
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, System.Text.StringBuilder s, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr h, System.Text.StringBuilder s, int n);
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int L, T, R, B; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out Rect r);
    public static string All(uint pid) {
        var all = new System.Collections.Generic.List<string>();
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p == pid) {
                var t = new System.Text.StringBuilder(256); GetWindowText(h, t, 256);
                var c = new System.Text.StringBuilder(256); GetClassName(h, c, 256);
                Rect r; GetWindowRect(h, out r);
                all.Add(string.Format("{0} '{1}' {2} visible={3} iconic={4} {5}x{6}", h, t, c, IsWindowVisible(h), IsIconic(h), r.R - r.L, r.B - r.T));
            }
            return true;
        }, IntPtr.Zero);
        return string.Join(" | ", all);
    }
    public static IntPtr Visible(uint pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            var t = new System.Text.StringBuilder(256); GetWindowText(h, t, 256);
            // Its own window, not the console's or winit's helper.
            if (p == pid && IsWindowVisible(h) && t.ToString().StartsWith("SebWatch")) { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
}
'@
function Line($s) { Add-Content -Encoding UTF8 $results $s }
function Reads($err) { @(Select-String -Path $err -Pattern '^sebwatch-test: read' -ErrorAction SilentlyContinue).Count }

# Starts SebWatch; returns the process, its window, its stderr file and the ms until the window showed.
function Launch($name, $backend) {
    if ($backend) { $env:SLINT_BACKEND = $backend } else { Remove-Item Env:SLINT_BACKEND -ErrorAction SilentlyContinue }
    $err = "$out\$name.err"
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process "$dir\sebwatch.exe" -PassThru -RedirectStandardError $err -RedirectStandardOutput "$out\$name.out"
    $h = [IntPtr]::Zero
    while ($h -eq [IntPtr]::Zero -and $clock.ElapsedMilliseconds -lt 30000 -and -not $p.HasExited) {
        Start-Sleep -Milliseconds 20
        $h = [W]::Visible([uint32]$p.Id)
    }
    @{ p = $p; h = $h; err = $err; ms = $clock.ElapsedMilliseconds }
}

try {
    # Startup: with the failed OpenGL attempt (default) and straight to software, each going first
    # in turn. The first start after the copy is slow either way (a cold start, likely a scan).
    $times = @{ default = @(); software = @() }
    foreach ($i in 1..4) {
        $order = if ($i % 2) { 'software', 'default' } else { 'default', 'software' }
        foreach ($mode in $order) {
            $backend = if ($mode -eq 'software') { 'winit-software' } else { $null }
            $a = Launch "start-$mode-$i" $backend
            if ($a.h -eq [IntPtr]::Zero) {
                Line "FAIL window ($mode, start $i): none in 30 s, exited $($a.p.HasExited)"
            } else {
                $times[$mode] += $a.ms
            }
            Start-Sleep 2
            if (-not $a.p.HasExited) { Stop-Process -Id $a.p.Id -Force }
            Start-Sleep 1
        }
    }
    if ($times.default.Count -eq 4) { Line "PASS window opens without OpenGL 2.0 (4 of 4 starts)" }
    Line "INFO startup to visible window, ms (software went first in starts 1 and 3): default (failed GL, then software) $($times.default -join ', '); SLINT_BACKEND=winit-software $($times.software -join ', ')"

    # Minimised: readings stop, and start again once restored.
    $a = Launch 'minimise' $null
    if ($a.h -eq [IntPtr]::Zero) { throw 'no window for the minimise check' }
    Start-Sleep 7
    $windows = [W]::All([uint32]$a.p.Id)
    if ($windows -match 'ConsoleWindowClass visible=True') { Line "FAIL no console window: $windows" } else { Line 'PASS no console window' }
    $shown = Reads $a.err
    [void][W]::ShowWindow($a.h, 6)  # SW_MINIMIZE
    Start-Sleep 3  # a reading already due may still come
    $iconic = [W]::IsIconic($a.h)
    $before = Reads $a.err
    Start-Sleep 10
    $during = (Reads $a.err) - $before
    [void][W]::ShowWindow($a.h, 9)  # SW_RESTORE
    Start-Sleep 5
    $after = (Reads $a.err) - $before - $during
    $line = "readings: $shown in the first 7 s, $during in 10 s minimised (iconic $iconic), $after in 5 s after restoring"
    if ($shown -ge 3 -and $iconic -and $during -eq 0 -and $after -ge 2) { Line "PASS minimised pause, $line" } else { Line "FAIL minimised pause, $line" }

    Stop-Process -Id $a.p.Id -Force

    # In SebChat's theme, whose 9 px hard shadow sits on a transparent margin, left up for the
    # screen capture over Remote Desktop (DWM's composite, as the user sees it).
    New-Item -ItemType Directory "$env:APPDATA\sebwatch" -Force | Out-Null
    Set-Content "$env:APPDATA\sebwatch\settings" "theme=sebchat`nsize=900x560" -Encoding ASCII
    $a = Launch 'shot' $null
    # On the desktop's wallpaper, not on this script's black console: a black margin would hide there.
    [void][W]::ShowWindow([W]::GetConsoleWindow(), 0)
    Start-Sleep 5
    Set-Content "$out\shot-ready.txt" 'ready'
    Start-Sleep 25
    Stop-Process -Id $a.p.Id -Force

    $hidden = Select-String -Path "$out\*.err" -Pattern 'refreshing even while hidden' -ErrorAction SilentlyContinue
    if ($hidden) { Line "FAIL notifier: $($hidden[0].Line)" } else { Line 'PASS no "refreshing even while hidden"' }
} catch {
    Line "FAIL run: $_"
} finally {
    Get-Process sebwatch -ErrorAction SilentlyContinue | Stop-Process -Force
    Set-Content "$out\done.txt" 'done'
}
