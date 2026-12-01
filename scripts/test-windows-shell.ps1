# Run by scripts/test-windows-shell in the run user's Remote Desktop session on TCSBackEnd, with the
# run's folder as its argument. Writes one line per check to out\results.txt, each app's stderr to
# out\*.err, then out\done.txt. Stops only the processes it started.
param([string]$dir)
$ErrorActionPreference = 'Stop'
$out = "$dir\out"
$results = "$out\results.txt"
# A failure outside the checks (a type that doesn't compile: Windows PowerShell treats warnings as
# errors) says so and ends.
trap { Add-Content -Encoding UTF8 $results "FAIL run: $_"; Set-Content "$out\done.txt" 'done'; exit 1 }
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
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32.dll")] public static extern bool RegisterHotKey(IntPtr h, int id, uint mods, uint vk);
    [DllImport("user32.dll")] public static extern bool UnregisterHotKey(IntPtr h, int id);
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)] public static extern uint ExtractIconEx(string file, int index, IntPtr[] large, IntPtr[] small, uint n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, System.Text.StringBuilder s, int n);
    public static IntPtr Shown(uint pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            var t = new System.Text.StringBuilder(256); GetWindowText(h, t, 256);
            if (p == pid && IsWindowVisible(h) && t.ToString().StartsWith("SebWatch")) { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    [StructLayout(LayoutKind.Sequential)] public struct MSG { public IntPtr h; public uint m; public IntPtr w; public IntPtr l; public uint t; public int x; public int y; }
    [DllImport("user32.dll")] public static extern bool PeekMessage(out MSG m, IntPtr h, uint min, uint max, uint remove);
    // Whether a hotkey this thread registered went off since the last look.
    public static bool HotkeyFired() { MSG m; return PeekMessage(out m, IntPtr.Zero, 0x0312, 0x0312, 1); }
    // Presses the keys in order and lets them go in reverse, held as long as a person would: the
    // menu's poll needs a chord down for about 100 ms to see it.
    public static void Press(params byte[] keys) {
        foreach (var k in keys) keybd_event(k, 0, 0, UIntPtr.Zero);
        System.Threading.Thread.Sleep(250);
        for (int i = keys.Length - 1; i >= 0; i--) keybd_event(keys[i], 0, 2, UIntPtr.Zero);
    }
}
'@
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$WIN = 0x5B; $CTRL = 0x11; $ALT = 0x12; $ESC = 0x1B; $F7 = 0x76; $F8 = 0x77; $F9 = 0x78
$TAB = 0x09; $ENTER = 0x0D; $HOME = 0x24; $DOWN = 0x28
function Line($s) { Add-Content -Encoding UTF8 $results $s }
$started = New-Object System.Collections.Generic.List[int]
$settings = "$env:APPDATA\sebwatch\settings"

function Launch($name) {
    $p = Start-Process "$dir\sebwatch.exe" -PassThru -RedirectStandardError "$out\$name.err" -RedirectStandardOutput "$out\$name.out"
    $started.Add($p.Id)
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $h = [IntPtr]::Zero
    while ($h -eq [IntPtr]::Zero -and $clock.ElapsedMilliseconds -lt 30000 -and -not $p.HasExited) {
        Start-Sleep -Milliseconds 100
        $h = [W]::Shown([uint32]$p.Id)
    }
    if ($h -eq [IntPtr]::Zero) { throw "no window for $name" }
    # Its listening window and shortcut come right after the main window.
    Start-Sleep 2
    @{ p = $p; h = $h }
}

# Whether $a's window is restored and in front within 3 s.
function Raised($a) {
    for ($i = 0; $i -lt 30; $i++) {
        if (-not [W]::IsIconic($a.h) -and [W]::GetForegroundWindow() -eq $a.h) { return $true }
        Start-Sleep -Milliseconds 100
    }
    $false
}
function State($a) { "iconic $([W]::IsIconic($a.h)), in front $([W]::GetForegroundWindow() -eq $a.h)" }
function Minimise($a) { [void][W]::ShowWindow($a.h, 6); Start-Sleep 1 }
function Quit($a) {
    Stop-Process -Id $a.p.Id -Force
    if (-not $a.p.WaitForExit(10000)) { throw 'SebWatch still running 10 s after it was stopped' }
}
# Whether $a's window shows a text named $name, as UI Automation (Slint's AccessKit tree) sees it.
function Shows($a, $name) {
    $root = [Windows.Automation.AutomationElement]::FromHandle($a.h)
    $named = New-Object Windows.Automation.PropertyCondition ([Windows.Automation.AutomationElement]::NameProperty), $name
    $found = $root.FindFirst([Windows.Automation.TreeScope]::Descendants, $named)
    $found -and -not $found.Current.IsOffscreen
}
function Key($k) { [W]::Press($k); Start-Sleep -Milliseconds 300 }
# Raises $a with its shortcut, then opens the menu from the keyboard (Tab to the menu button) and
# starts recording (Home, then Down past the four themes to Change shortcut…). Menu keys go only to
# SebWatch in front, and the chord only once the menu says it is recording.
function Recorder($a, [byte[]]$raise) {
    Minimise $a
    [W]::Press($raise)
    if (-not (Raised $a)) { throw "the shortcut didn't raise SebWatch to open the recorder: $(State $a)" }
    Key $TAB; Key $ENTER; Key $HOME
    foreach ($i in 1..4) { Key $DOWN }
    Key $ENTER
    if (-not (Shows $a 'Press the new shortcut')) { throw "not recording after Change shortcut…: $(State $a)" }
}

try {
    $n = [W]::ExtractIconEx("$dir\sebwatch.exe", -1, $null, $null, 0)
    if ($n -ge 1) { Line "PASS icon: $n in the exe" } else { Line 'FAIL icon: none in the exe' }

    Remove-Item $settings -ErrorAction SilentlyContinue
    $a = Launch 'first'
    Minimise $a
    $b = Start-Process "$dir\sebwatch.exe" -PassThru -RedirectStandardError "$out\second.err" -RedirectStandardOutput "$out\second.out"
    $started.Add($b.Id)
    $exited = $b.WaitForExit(10000)
    if ($exited -and -not $a.p.HasExited) { Line "PASS second start exits (code $($b.ExitCode))" } else { Line "FAIL second start exits: exited $exited" }
    if (Raised $a) { Line 'PASS second start raises the first' } else { Line "FAIL second start raises the first: $(State $a)" }

    # Nothing saved: Win+Esc, or Ctrl+Alt+Esc where Windows keeps Win+Esc. The one that worked
    # opens the recorder below.
    Minimise $a
    [W]::Press($WIN, $ESC)
    $default = [byte[]]@($WIN, $ESC)
    if (Raised $a) {
        Line 'PASS default shortcut: Win+Esc raises the window'
    } else {
        Minimise $a
        [W]::Press($CTRL, $ALT, $ESC)
        $default = [byte[]]@($CTRL, $ALT, $ESC)
        if (Raised $a) { Line 'PASS default shortcut: Ctrl+Alt+Esc raises the window (Win+Esc not given)' }
        else { Line "FAIL default shortcut: neither Win+Esc nor Ctrl+Alt+Esc raises it ($(State $a))" }
    }
    Quit $a

    # Win+Esc held by another app (here, this script) at start: Ctrl+Alt+Esc instead.
    if ([W]::RegisterHotKey([IntPtr]::Zero, 7, 0x4008, $ESC)) {
        $a = Launch 'fallback'
        Minimise $a
        [W]::Press($CTRL, $ALT, $ESC)
        if (Raised $a) { Line 'PASS fallback: Ctrl+Alt+Esc while Win+Esc is taken' } else { Line "FAIL fallback: $(State $a)" }
        [void][W]::UnregisterHotKey([IntPtr]::Zero, 7)
        Quit $a
    } else {
        Line 'PASS fallback: Windows gives no app Win+Esc here, so the default check covered it'
    }

    # Recording: a Win chord is saved without opening Start; a free chord is saved; one another
    # process holds (this script: Ctrl+Alt+F8) goes to that process, and the menu, polling the
    # keys held, names it as taken and keeps the old keys.
    Remove-Item $settings -ErrorAction SilentlyContinue
    $a = Launch 'record'
    Recorder $a $default
    [W]::Press($WIN, $F7)
    Start-Sleep 1
    $text = Get-Content $settings -Raw -ErrorAction SilentlyContinue
    if ($text -match 'shortcut=Win\+F7' -and [W]::GetForegroundWindow() -eq $a.h) { Line 'PASS recorder saves a Win chord (Win+F7, no Start menu)' }
    else { Line "FAIL recorder saves a Win chord: settings '$text', $(State $a)" }
    Quit $a
    $a = Launch 'record-free'
    Recorder $a @($WIN, $F7)
    [W]::Press($CTRL, $ALT, $F7)
    Start-Sleep 1
    $text = Get-Content $settings -Raw -ErrorAction SilentlyContinue
    if ($text -match 'shortcut=Ctrl\+Alt\+F7') { Line 'PASS recorder saves a free chord (Ctrl+Alt+F7)' } else { Line "FAIL recorder saves a free chord: settings '$text'" }
    Quit $a
    if ([W]::RegisterHotKey([IntPtr]::Zero, 8, 0x4003, $F8)) {
        $a = Launch 'record-taken'
        Recorder $a @($CTRL, $ALT, $F7)
        [W]::Press($CTRL, $ALT, $F8)
        Start-Sleep 1
        $fired = [W]::HotkeyFired()
        $shown = Shows $a 'Ctrl+Alt+F8 is taken by another app.'
        # Recording stopped at F8: F9 now changes nothing.
        [W]::Press($CTRL, $ALT, $F9)
        Start-Sleep 1
        $text = Get-Content $settings -Raw -ErrorAction SilentlyContinue
        if ($fired -and $shown -and $text -match 'shortcut=Ctrl\+Alt\+F7') { Line 'PASS recorder catches a chord another app holds (Ctrl+Alt+F8)' }
        else { Line "FAIL recorder catches a chord another app holds: reached that app $fired, taken shown $shown, settings '$text'" }
        [void][W]::UnregisterHotKey([IntPtr]::Zero, 8)
        Quit $a
    } else {
        Line 'FAIL recorder catches a chord another app holds: Ctrl+Alt+F8 not free to hold'
    }

    # Keys saved in %APPDATA%\sebwatch\settings.
    New-Item -ItemType Directory (Split-Path $settings) -Force | Out-Null
    Set-Content $settings "shortcut=Ctrl+Alt+F9" -Encoding ASCII
    $a = Launch 'saved'
    Minimise $a
    [W]::Press($CTRL, $ALT, $F9)
    if (Raised $a) { Line 'PASS saved shortcut: Ctrl+Alt+F9 from %APPDATA%\sebwatch\settings' } else { Line "FAIL saved shortcut: $(State $a)" }
    Quit $a
} catch {
    Line "FAIL run: $_"
} finally {
    foreach ($id in $started) { Stop-Process -Id $id -Force -ErrorAction SilentlyContinue }
    Set-Content "$out\done.txt" 'done'
}
