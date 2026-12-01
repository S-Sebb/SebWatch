# Run by scripts/test-windows-frame (through test-windows-renderer's session) in the test user's
# Remote Desktop session on TCSBackEnd, with the run's folder as its argument. Checks SebWatch's
# own title bar (#121) with real pointer input in Windows Light and SebChat: Windows sees the
# Maximise button as its maximise button (Snap layouts), and it hovers and clicks; double click,
# drag, resize down to the minimum size, the window menu. Writes one line per check to
# out\results.txt, captures to out\*.png, then out\done.txt. Stops only the processes it started.
# $scale is the session's requested scaling in percent.
param([string]$dir, [int]$scale = 100)
$ErrorActionPreference = 'Stop'
$out = "$dir\out"
$results = "$out\results.txt"
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class W {
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr h);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("kernel32.dll")] public static extern IntPtr GetConsoleWindow();
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, System.Text.StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, uint d, UIntPtr e);
    [DllImport("user32.dll")] public static extern void keybd_event(byte k, byte s, uint f, UIntPtr e);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string c, string t);
    public static IntPtr Visible(uint pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            var t = new System.Text.StringBuilder(256); GetWindowText(h, t, 256);
            if (p == pid && IsWindowVisible(h) && t.ToString().StartsWith("SebWatch")) { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
}
'@
function Line($s) { Add-Content -Encoding UTF8 $results $s }
$started = New-Object System.Collections.Generic.List[int]

function Launch($name, $theme) {
    New-Item -ItemType Directory "$env:APPDATA\sebwatch" -Force | Out-Null
    # On a 1280 x 800 session: at 150 % the window, near its 760 x 480 minimum, fits beside the
    # taskbar with room for the drag.
    $size = if ($scale -ge 150) { '780x485' } else { '900x560' }
    Set-Content "$env:APPDATA\sebwatch\settings" "theme=$theme`nsize=$size" -Encoding ASCII
    $p = Start-Process "$dir\sebwatch.exe" -PassThru -RedirectStandardError "$out\$name.err" -RedirectStandardOutput "$out\$name.out"
    $started.Add($p.Id)
    $h = [IntPtr]::Zero
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($h -eq [IntPtr]::Zero -and $clock.ElapsedMilliseconds -lt 30000 -and -not $p.HasExited) {
        Start-Sleep -Milliseconds 100
        $h = [W]::Visible([uint32]$p.Id)
    }
    if ($h -eq [IntPtr]::Zero) { throw "no $name window" }
    # On the wallpaper, not on this script's console.
    [void][W]::ShowWindow([W]::GetConsoleWindow(), 0)
    Start-Sleep 3
    # In the top left corner, so its edges stay on the screen after the drag.
    [void][W]::SetWindowPos($h, [IntPtr]::Zero, 0, 0, 0, 0, 0x5)  # SWP_NOSIZE | SWP_NOZORDER
    Start-Sleep 1
    [void][W]::SetForegroundWindow($h)
    @{ p = $p; h = $h }
}

# The window's client area on screen and its scale.
function Client($h) {
    $r = New-Object W+RECT; [void][W]::GetClientRect($h, [ref]$r)
    $o = New-Object W+POINT; [void][W]::ClientToScreen($h, [ref]$o)
    @{ x = $o.X; y = $o.Y; w = $r.Right; h = $r.Bottom; s = [W]::GetDpiForWindow($h) / 96.0 }
}
function Hit($h, $x, $y) {
    $l = [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF))
    [int][W]::SendMessage($h, 0x84, [IntPtr]::Zero, $l)  # WM_NCHITTEST
}
# The run of x (logical, from the window's left) where the hit test says HTMAXBUTTON, on a row.
function MaxSpan($h, $ly) {
    $c = Client $h
    $y = $c.y + [int]($ly * $c.s)
    $xs = @(0..($c.w - 1) | Where-Object { (Hit $h ($c.x + $_) $y) -eq 9 })
    if (-not $xs) { return $null }
    @{ from = [math]::Round($xs[0] / $c.s, 1); to = [math]::Round(($xs[-1] + 1) / $c.s, 1); right = [math]::Round($c.w / $c.s, 1) }
}
function Move($x, $y) { [void][W]::SetCursorPos($x, $y); Start-Sleep -Milliseconds 60 }
function Down { [W]::mouse_event(0x2, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 60 }
function Up { [W]::mouse_event(0x4, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 60 }
function RightClick { [W]::mouse_event(0x8, 0, 0, 0, [UIntPtr]::Zero); [W]::mouse_event(0x10, 0, 0, 0, [UIntPtr]::Zero) }
function Click($x, $y) { Move $x $y; Down; Up }
function Drag($x, $y, $dx, $dy) {
    Move $x $y; Down
    foreach ($i in 1..10) { Move ($x + $dx * $i / 10) ($y + $dy * $i / 10) }
    Start-Sleep -Milliseconds 300; Up; Start-Sleep 1
}
function Zoomed($h, $want) {
    for ($i = 0; $i -lt 30 -and [W]::IsZoomed($h) -ne $want; $i++) { Start-Sleep -Milliseconds 100 }
    [W]::IsZoomed($h) -eq $want
}
# The window with 24 px round it, as DWM composites it.
function Capture($h, $name) {
    $r = New-Object W+RECT; [void][W]::GetWindowRect($h, [ref]$r)
    $x = [math]::Max(0, $r.Left - 24); $y = [math]::Max(0, $r.Top - 24)
    $b = New-Object System.Drawing.Bitmap(($r.Right - $x + 24), ($r.Bottom - $y + 24))
    $g = [System.Drawing.Graphics]::FromImage($b)
    $g.CopyFromScreen($x, $y, 0, 0, $b.Size)
    $b.Save("$out\$name.png", [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $b.Dispose()
}
function Pixel($x, $y) {
    $b = New-Object System.Drawing.Bitmap(1, 1)
    $g = [System.Drawing.Graphics]::FromImage($b); $g.CopyFromScreen($x, $y, 0, 0, $b.Size)
    $c = $b.GetPixel(0, 0); $g.Dispose(); $b.Dispose(); $c.ToArgb()
}
function Check($name, [scriptblock]$test) {
    try {
        $r = & $test
        if ($r -is [array]) { $r = $r[-1] }
        if ($r -like 'PASS*' -or $r -like 'FAIL*' -or $r -like 'SKIP*') { Line "$r" } else { Line "FAIL ${name}: $r" }
    } catch { Line "FAIL ${name}: $_" }
}

try {
    $a = Launch 'light' 'light'
    $h = $a.h
    $c = Client $h
    $s = $c.s
    $got = [math]::Round($s * 100)
    if ($got -eq $scale) { Line "PASS scale: $got %, window $($c.w)x$($c.h) px" } else { Line "FAIL scale: $got %, asked for $scale %" }
    Capture $h 'windows-light'
    # Windows Light: 46 px caption buttons at the right edge inside the 1 px outline, Maximise the
    # second from the right; below the 6 px top resize edge.
    Check 'snap button' {
        $span = MaxSpan $h 16
        $want = @(($span.right - 1 - 92), ($span.right - 1 - 46))
        if ($span -and [math]::Abs($span.from - $want[0]) -le 1 -and [math]::Abs($span.to - $want[1]) -le 1) {
            "PASS snap button: HTMAXBUTTON at x $($span.from)-$($span.to) of $($span.right)"
        } else { "FAIL snap button: HTMAXBUTTON at $($span.from)-$($span.to) of $($span.right), want $($want -join '-')" }
    }
    $maxX = $c.x + [int](($c.w / $s - 1 - 69) * $s); $barY = $c.y + [int](16 * $s)
    Check 'snap button edges' {
        $top = Hit $h $maxX ($c.y + [int](2 * $s)); $close = Hit $h ($c.x + $c.w - [int](24 * $s)) $barY
        if ($top -eq 1 -and $close -eq 1) { 'PASS snap button edges: top edge and Close are the window''s' } else { "FAIL snap button edges: top edge $top, Close $close (want 1, 1)" }
    }
    Check 'maximise hover' {
        $corner = @(($maxX - [int](20 * $s)), ($c.y + [int](28 * $s)))
        Move ($c.x + [int](300 * $s)) $barY; Start-Sleep 1
        $before = Pixel $corner[0] $corner[1]
        Move $maxX $barY; Start-Sleep 1
        $after = Pixel $corner[0] $corner[1]
        Capture $h 'windows-light-maximise-hover'
        if ($before -ne $after) { 'PASS maximise hover: the button lights up' } else { "FAIL maximise hover: no change at the button's corner ($before)" }
    }
    Check 'maximise click' {
        Click $maxX $barY
        if (-not (Zoomed $h $true)) { return 'FAIL maximise click: not maximised' }
        Start-Sleep 1
        Capture $h 'windows-light-maximised'
        $m = Client $h
        Click ($m.x + [int](($m.w / $s - 69) * $s)) ($m.y + [int](16 * $s))
        if (Zoomed $h $false) { 'PASS maximise click: maximises, then restores' } else { 'FAIL maximise click: Restore left it maximised' }
    }
    Start-Sleep 1
    $c = Client $h
    $barY = $c.y + [int](16 * $s)
    Check 'double click' {
        $x = $c.x + [int](300 * $s)
        Click $x $barY; Click $x $barY
        if (-not (Zoomed $h $true)) { return 'FAIL double click: not maximised' }
        Start-Sleep 1
        $m = Client $h
        Click $x ($m.y + [int](16 * $s)); Click $x ($m.y + [int](16 * $s))
        if (Zoomed $h $false) { 'PASS double click: maximises, then restores' } else { 'FAIL double click: still maximised' }
    }
    Start-Sleep 1
    $c = Client $h
    Check 'drag' {
        Drag ($c.x + [int](300 * $s)) ($c.y + [int](16 * $s)) 60 8
        $n = Client $h
        if ([math]::Abs($n.x - $c.x - 60) -le 2 -and [math]::Abs($n.y - $c.y - 8) -le 2 -and $n.w -eq $c.w) {
            'PASS drag: the window follows the pointer'
        } else { "FAIL drag: moved by $($n.x - $c.x),$($n.y - $c.y), want 60,8" }
    }
    $c = Client $h
    Check 'minimum size' {
        Drag ($c.x + $c.w - [int](2 * $s)) ($c.y + [int]($c.h / 2)) (-600) 0
        Drag ($c.x + [int]($c.w / 3)) ($c.y + $c.h - [int](2 * $s)) 0 (-500)
        $n = Client $h
        $w = [math]::Round($n.w / $s); $hh = [math]::Round($n.h / $s)
        if ([math]::Abs($w - 760) -le 1 -and [math]::Abs($hh - 480) -le 1) { "PASS minimum size: resized down to ${w}x$hh" } else { "FAIL minimum size: ${w}x$hh, want 760x480" }
    }
    $c = Client $h
    Check 'window menu' {
        Move ($c.x + [int](300 * $s)) ($c.y + [int](16 * $s)); RightClick
        $menu = [IntPtr]::Zero
        for ($i = 0; $i -lt 30 -and $menu -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 100; $menu = [W]::FindWindow('#32768', $null) }
        Capture $h 'windows-light-window-menu'
        [W]::keybd_event(0x1B, 0, 0, [UIntPtr]::Zero); [W]::keybd_event(0x1B, 0, 2, [UIntPtr]::Zero)
        Start-Sleep 1
        if ($menu -ne [IntPtr]::Zero -and [W]::IsWindowVisible($menu) -eq $false) { 'PASS window menu: opens on a right click, Escape closes it' }
        elseif ($menu -ne [IntPtr]::Zero) { 'FAIL window menu: still open after Escape' } else { 'FAIL window menu: none' }
    }
    Stop-Process -Id $a.p.Id -Force; Start-Sleep 1

    $a = Launch 'dark' 'dark'
    Capture $a.h 'windows-dark'
    Stop-Process -Id $a.p.Id -Force; Start-Sleep 1

    # SebChat: its 34 px Maximise button, inside its 9 px shadow and 3 px outline, 8 px padding,
    # 6 px gaps; the bar 44 px high.
    $a = Launch 'sebchat' 'sebchat'
    $h = $a.h
    Capture $h 'sebchat'
    Check 'snap button (SebChat)' {
        $span = MaxSpan $h 25
        $want = @(($span.right - 9 - 3 - 8 - 34 - 6 - 34), ($span.right - 9 - 3 - 8 - 34 - 6))
        if ($span -and [math]::Abs($span.from - $want[0]) -le 1 -and [math]::Abs($span.to - $want[1]) -le 1) {
            "PASS snap button (SebChat): HTMAXBUTTON at x $($span.from)-$($span.to) of $($span.right)"
        } else { "FAIL snap button (SebChat): HTMAXBUTTON at $($span.from)-$($span.to) of $($span.right), want $($want -join '-')" }
    }
    Stop-Process -Id $a.p.Id -Force
} catch {
    Line "FAIL run: $_"
} finally {
    foreach ($id in $started) { Stop-Process -Id $id -Force -ErrorAction SilentlyContinue }
    Set-Content "$out\done.txt" 'done'
}
