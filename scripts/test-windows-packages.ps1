# Install, upgrade, launch, and uninstall round-trip test for the Windows Setup installer
# (SebWatch-setup-<version>.exe). Runs elevated on Windows (e.g. GitHub Actions windows-latest).
# Usage: scripts\test-windows-packages.ps1 [-Setup <path>]
# One PASS or FAIL line per check; Inno Setup and app logs in target\logs\.
param(
    [string]$Setup = ''
)

$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$packagesDir = Join-Path $repoRoot 'target\packages'
$logsDir = Join-Path $repoRoot 'target\logs'
New-Item -ItemType Directory -Path $logsDir -Force | Out-Null

# Read expected version from the workspace Cargo.toml.
$cargoToml = Get-Content -Path (Join-Path $repoRoot 'Cargo.toml') -Raw
$expectedVersion = ''
if ($cargoToml -match '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"') {
    $expectedVersion = $Matches[1]
}

if (-not $Setup) {
    $found = Get-ChildItem -Path $packagesDir -Filter 'SebWatch-setup-*.exe' -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime | Select-Object -Last 1
    if (-not $found) {
        Write-Output "MISSING: Windows Setup installer in $packagesDir (run scripts/package windows or pass -Setup)"
        exit 1
    }
    $Setup = $found.FullName
} elseif (-not (Test-Path $Setup)) {
    Write-Output "MISSING: $Setup not found"
    exit 1
}
$Setup = (Resolve-Path $Setup).Path

# Runs a native executable without turning stderr into a terminating PowerShell error.
function Invoke-Native([string]$File, [string[]]$Arguments) {
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $out = & $File @Arguments 2>&1
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prev
    }
    return @{
        ExitCode = $code
        Output   = (($out | ForEach-Object { $_.ToString() }) -join "`n")
    }
}

$installDir = Join-Path $env:ProgramFiles 'SebWatch'
$shortcutPath = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs\SebWatch.lnk'
$regPath = 'HKLM:\SOFTWARE\SebWatch'
$arpKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{4F3A7B6E-8C2D-4E91-A5B0-9D1C6E3F2A84}_is1'

# Preflight: refuse to run if SebWatch is already running or installed, so local runs cannot
# overwrite and then uninstall a real install.
$existing = @(Get-Process -Name 'sebwatch' -ErrorAction SilentlyContinue)
if ($existing.Count -gt 0) {
    $pids = ($existing | ForEach-Object { $_.Id }) -join ', '
    Write-Output "FAIL preflight: close existing sebwatch.exe before running this test (PIDs: $pids)"
    exit 1
}
$existingSvc = Invoke-Native 'sc.exe' @('query', 'SebWatchHelper')
if ($existingSvc.ExitCode -ne 1060) {
    Write-Output "FAIL preflight: SebWatchHelper service already exists (sc.exe query exited $($existingSvc.ExitCode)); uninstall SebWatch first"
    exit 1
}
if (Test-Path -LiteralPath $installDir) {
    Write-Output "FAIL preflight: $installDir already exists; uninstall SebWatch first"
    exit 1
}
if (Test-Path -LiteralPath $regPath) {
    Write-Output "FAIL preflight: $regPath already exists; uninstall SebWatch first"
    exit 1
}

Add-Type -Language CSharp @'
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class SebWatchPkgWin32 {
    public delegate bool EnumProc(IntPtr hwnd, IntPtr lparam);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr lparam);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr hwnd, StringBuilder sb, int max);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam);

    public static IntPtr FindWindowForPid(uint pid, string prefix) {
        IntPtr found = IntPtr.Zero;
        EnumWindows(delegate(IntPtr h, IntPtr l) {
            uint p = 0;
            GetWindowThreadProcessId(h, out p);
            if (p == pid && IsWindowVisible(h)) {
                StringBuilder sb = new StringBuilder(256);
                GetWindowText(h, sb, sb.Capacity);
                if (sb.ToString().StartsWith(prefix, StringComparison.OrdinalIgnoreCase)) {
                    found = h;
                    return false;
                }
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    public static void RequestClose(IntPtr hwnd) {
        PostMessage(hwnd, 0x0010, IntPtr.Zero, IntPtr.Zero);
    }
}
'@

$script:Failed = $false
$script:StartedProcs = New-Object System.Collections.Generic.List[System.Diagnostics.Process]

function Invoke-Check([string]$Name, [scriptblock]$Body) {
    try {
        & $Body
        Write-Output "PASS $Name"
    } catch {
        Write-Output ("FAIL {0}: {1}" -f $Name, $_.Exception.Message)
        $script:Failed = $true
    }
}

function Test-WindowLaunches([string]$ExePath, [string[]]$Arguments, [string]$TitlePrefix, [string]$Tag) {
    $tempHome = Join-Path ([IO.Path]::GetTempPath()) ("sebwatch-pkg-" + $Tag + "-" + [guid]::NewGuid().ToString('N'))
    $tempRoaming = Join-Path $tempHome 'roaming'
    $tempLocal = Join-Path $tempHome 'local'
    New-Item -ItemType Directory -Path $tempRoaming, $tempLocal -Force | Out-Null

    $origAppData = $env:APPDATA
    $origLocalAppData = $env:LOCALAPPDATA
    $proc = $null
    $appOut = Join-Path $logsDir "windows-packages-$Tag.out.log"
    $appErr = Join-Path $logsDir "windows-packages-$Tag.err.log"

    try {
        $env:APPDATA = $tempRoaming
        $env:LOCALAPPDATA = $tempLocal
        try {
            $startParams = @{
                FilePath               = $ExePath
                PassThru               = $true
                RedirectStandardOutput = $appOut
                RedirectStandardError  = $appErr
            }
            if ($Arguments -and $Arguments.Count -gt 0) {
                $startParams.ArgumentList = $Arguments
            }
            $proc = Start-Process @startParams
            $script:StartedProcs.Add($proc)
        } finally {
            $env:APPDATA = $origAppData
            $env:LOCALAPPDATA = $origLocalAppData
        }

        $hwnd = [IntPtr]::Zero
        $clock = [Diagnostics.Stopwatch]::StartNew()
        while ($hwnd -eq [IntPtr]::Zero -and $clock.ElapsedMilliseconds -lt 30000 -and -not $proc.HasExited) {
            Start-Sleep -Milliseconds 200
            $hwnd = [SebWatchPkgWin32]::FindWindowForPid([uint32]$proc.Id, $TitlePrefix)
        }
        if ($proc.HasExited) {
            throw "exited early with code $($proc.ExitCode) (see $appErr)"
        }
        if ($hwnd -eq [IntPtr]::Zero) {
            throw "window '$TitlePrefix' did not appear within 30 s (see $appErr)"
        }

        # Let it survive the initial refresh tick.
        Start-Sleep -Seconds 2
        if ($proc.HasExited) {
            throw "exited shortly after showing its window (code $($proc.ExitCode); see $appErr)"
        }

        [SebWatchPkgWin32]::RequestClose($hwnd)
        if (-not $proc.WaitForExit(5000)) {
            $proc.Kill()
            if (-not $proc.WaitForExit(10000)) {
                throw "process $($proc.Id) did not exit after stop"
            }
        }
    } finally {
        if ($proc -and -not $proc.HasExited) {
            try {
                $proc.Kill()
                [void]$proc.WaitForExit(10000)
            } catch {
            }
        }
        Remove-Item -Path $tempHome -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Invoke-SilentUninstall([string]$LogFile) {
    $unins = Join-Path $installDir 'unins000.exe'
    if (-not (Test-Path -LiteralPath $unins)) {
        return
    }
    $p = Start-Process -FilePath $unins `
        -ArgumentList @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=$LogFile") `
        -Wait -PassThru
    if ($p.ExitCode -ne 0) {
        throw "unins000.exe exited with code $($p.ExitCode) (see $LogFile)"
    }
    # Inno's uninstaller hands off to a temporary copy in %TEMP%; wait for it to finish cleaning up.
    $deadline = (Get-Date).AddMinutes(2)
    while ((Test-Path -LiteralPath $arpKey) -or (Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$env:TEMP\*-uninstall.tmp\*" })) {
        if ((Get-Date) -gt $deadline) {
            throw "uninstaller did not finish within 2 minutes"
        }
        Start-Sleep -Milliseconds 500
    }
}

$installLog = Join-Path $logsDir 'setup-install.log'
$upgradeLog = Join-Path $logsDir 'setup-upgrade.log'
$uninstallLog = Join-Path $logsDir 'setup-uninstall.log'
$installed = $false

try {
    # 1. Silent Setup install
    Invoke-Check 'setup-install' {
        $p = Start-Process -FilePath $Setup `
            -ArgumentList @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/NOUSERSTEPS', "/LOG=$installLog") `
            -Wait -PassThru
        if (Test-Path -LiteralPath $installDir) {
            $script:installed = $true
        }
        if ($p.ExitCode -ne 0) {
            throw "Setup exited with code $($p.ExitCode) (see $installLog)"
        }
        $script:installed = $true
    }

    if ($installed) {
        # 2. Installed files (binaries, icon, license, and uninstaller look assets)
        Invoke-Check 'setup-files' {
            $expectedFiles = @(
                'sebwatch.exe',
                'sebwatch-net.exe',
                'LICENSE',
                'sebwatch.ico',
                'unins000.exe',
                'look\cloth.png',
                'look\small-1.png',
                'look\small-2.png',
                'look\Jersey10-Regular.ttf',
                'look\Nunito-Bold.ttf',
                'look\OFL-Jersey10.txt',
                'look\OFL-Nunito.txt'
            )
            foreach ($rel in $expectedFiles) {
                $path = Join-Path $installDir $rel
                if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
                    throw "missing $path"
                }
            }
        }

        # 3. All-users Start Menu shortcut
        Invoke-Check 'setup-shortcut' {
            if (-not (Test-Path -LiteralPath $shortcutPath -PathType Leaf)) {
                throw "missing $shortcutPath"
            }
            $shell = New-Object -ComObject WScript.Shell
            $lnk = $shell.CreateShortcut($shortcutPath)
            $expectedTarget = Join-Path $installDir 'sebwatch.exe'
            if ($lnk.TargetPath -ine $expectedTarget) {
                throw "shortcut target '$($lnk.TargetPath)' != '$expectedTarget'"
            }
        }

        # 4. Registry marker and Add/Remove Programs registration
        Invoke-Check 'setup-registry' {
            if (-not (Test-Path -LiteralPath $regPath)) {
                throw "missing registry key $regPath"
            }
            $val = (Get-ItemProperty -LiteralPath $regPath -Name 'InstallDir').InstallDir
            if (-not $val) {
                throw "InstallDir value is empty"
            }
            if ($val.TrimEnd('\') -ine $installDir.TrimEnd('\')) {
                throw "InstallDir '$val' != '$installDir'"
            }

            if (-not (Test-Path -LiteralPath $arpKey)) {
                throw "Add/Remove Programs key $arpKey not found"
            }
            $arp = Get-ItemProperty -LiteralPath $arpKey
            if ($arp.DisplayName -ne 'SebWatch') {
                throw "ARP DisplayName '$($arp.DisplayName)' != 'SebWatch'"
            }
            if ($arp.Publisher -ne 'S-Sebb') {
                throw "ARP Publisher '$($arp.Publisher)' != 'S-Sebb'"
            }
            if ($expectedVersion -and $arp.DisplayVersion -ne $expectedVersion) {
                throw "ARP DisplayVersion '$($arp.DisplayVersion)' != '$expectedVersion'"
            }
        }

        # 5. SebWatchHelper service running, auto-start, failure recovery configured
        Invoke-Check 'setup-service' {
            $q = Invoke-Native 'sc.exe' @('query', 'SebWatchHelper')
            if ($q.ExitCode -ne 0) {
                throw "sc.exe query SebWatchHelper exited $($q.ExitCode): $($q.Output)"
            }
            $svc = Get-Service -Name 'SebWatchHelper'
            if ($svc.Status -ne 'Running') {
                throw "SebWatchHelper status is $($svc.Status), expected Running"
            }
            if ($svc.StartType -ne 'Automatic') {
                throw "SebWatchHelper start type is $($svc.StartType), expected Automatic"
            }
            $qc = Invoke-Native 'sc.exe' @('qc', 'SebWatchHelper')
            if ($qc.ExitCode -ne 0 -or $qc.Output -notmatch 'sebwatch-net\.exe') {
                throw "sc.exe qc SebWatchHelper missing sebwatch-net.exe: $($qc.Output)"
            }
            $qf = Invoke-Native 'sc.exe' @('qfailure', 'SebWatchHelper')
            if ($qf.ExitCode -ne 0 -or $qf.Output -notmatch 'RESTART') {
                throw "sc.exe qfailure SebWatchHelper missing RESTART recovery: $($qf.Output)"
            }
        }

        # 6. SebWatchETW kernel session active
        Invoke-Check 'setup-etw' {
            $etw = Invoke-Native 'logman.exe' @('query', 'SebWatchETW', '-ets')
            if ($etw.ExitCode -ne 0 -or $etw.Output -notmatch 'SebWatchETW') {
                throw "SebWatchETW session not active (exit $($etw.ExitCode)): $($etw.Output)"
            }
        }

        # 7. Named pipe \\.\pipe\sebwatch-net returns a valid protocol-1 snapshot
        Invoke-Check 'setup-pipe' {
            $lines = $null
            $lastErr = $null
            for ($attempt = 1; $attempt -le 3; $attempt++) {
                $pipe = $null
                $reader = $null
                try {
                    $pipe = New-Object System.IO.Pipes.NamedPipeClientStream(
                        '.', 'sebwatch-net', [System.IO.Pipes.PipeDirection]::In)
                    $pipe.Connect(3000)
                    $reader = New-Object System.IO.StreamReader($pipe, [System.Text.Encoding]::UTF8)
                    $buf = New-Object System.Collections.Generic.List[string]
                    while ($buf.Count -lt 100000) {
                        $readTask = $reader.ReadLineAsync()
                        if (-not $readTask.Wait(5000)) {
                            throw "timed out waiting for line from \\.\pipe\sebwatch-net"
                        }
                        $line = $readTask.Result
                        if ($null -eq $line) { break }
                        $buf.Add($line)
                        if ($line -eq 'end') { break }
                    }
                    $lines = $buf
                    break
                } catch {
                    $lastErr = $_
                    Start-Sleep -Milliseconds 500
                } finally {
                    if ($reader) { $reader.Dispose() }
                    if ($pipe) { $pipe.Dispose() }
                }
            }
            if (-not $lines) {
                throw "failed to read \\.\pipe\sebwatch-net: $lastErr"
            }
            if ($lines.Count -lt 4) {
                throw "helper reply too short ($($lines.Count) lines)"
            }
            $expectedHeader = if ($expectedVersion) { "sebwatch-net 1 $expectedVersion" } else { 'sebwatch-net 1 ' }
            if ($expectedVersion) {
                if ($lines[0] -ne $expectedHeader) {
                    throw "unexpected header '$($lines[0])', expected '$expectedHeader'"
                }
            } elseif (-not $lines[0].StartsWith($expectedHeader)) {
                throw "unexpected header '$($lines[0])', expected prefix '$expectedHeader'"
            }
            if (-not ($lines | Where-Object { $_ -match '^generation \d+$' })) {
                throw "missing generation line in helper reply"
            }
            if (-not ($lines | Where-Object { $_ -eq 'capabilities disk' })) {
                throw "missing 'capabilities disk' line in helper reply"
            }
            if ($lines[$lines.Count - 1] -ne 'end') {
                throw "helper reply not terminated with 'end' (last line: '$($lines[$lines.Count - 1])')"
            }
        }

        # 8. Installed sebwatch.exe launches cleanly
        Invoke-Check 'setup-starts' {
            Test-WindowLaunches -ExePath (Join-Path $installDir 'sebwatch.exe') -Arguments @() -TitlePrefix 'SebWatch' -Tag 'app'
        }

        # 9. Setup wizard launches cleanly at Common settings
        Invoke-Check 'setup-wizard' {
            Test-WindowLaunches -ExePath (Join-Path $installDir 'sebwatch.exe') -Arguments @('--setup-step', '2') -TitlePrefix 'SebWatch Setup' -Tag 'wizard'
        }

        # 10. In-place silent upgrade while SebWatchHelper is running
        Invoke-Check 'setup-upgrade' {
            $p = Start-Process -FilePath $Setup `
                -ArgumentList @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/NOUSERSTEPS', "/LOG=$upgradeLog") `
                -Wait -PassThru
            if ($p.ExitCode -ne 0) {
                throw "upgrade Setup exited with code $($p.ExitCode) (see $upgradeLog)"
            }
            $svc = Get-Service -Name 'SebWatchHelper'
            if ($svc.Status -ne 'Running') {
                throw "SebWatchHelper status after upgrade is $($svc.Status), expected Running"
            }
        }

        # 11. Silent uninstall
        Invoke-Check 'setup-uninstall' {
            Invoke-SilentUninstall -LogFile $uninstallLog
            $script:installed = $false
        }

        # 12. Nothing left behind after uninstall
        Invoke-Check 'setup-nothing-left' {
            $q = $null
            $deadline = [Diagnostics.Stopwatch]::StartNew()
            do {
                $q = Invoke-Native 'sc.exe' @('query', 'SebWatchHelper')
                if ($q.ExitCode -ne 1072) { break }
                Start-Sleep -Milliseconds 250
            } while ($deadline.ElapsedMilliseconds -lt 10000)
            if ($q.ExitCode -ne 1060) {
                throw "SebWatchHelper still present (sc.exe query exited $($q.ExitCode))"
            }

            $etw = Invoke-Native 'logman.exe' @('query', 'SebWatchETW', '-ets')
            if ($etw.ExitCode -eq 0) {
                throw "SebWatchETW session still active after uninstall"
            }

            $pipeStillUp = $false
            $pipeCheck = $null
            try {
                $pipeCheck = New-Object System.IO.Pipes.NamedPipeClientStream(
                    '.', 'sebwatch-net', [System.IO.Pipes.PipeDirection]::In)
                $pipeCheck.Connect(250)
                $pipeStillUp = $true
            } catch {
                $pipeStillUp = $false
            } finally {
                if ($pipeCheck) { $pipeCheck.Dispose() }
            }
            if ($pipeStillUp) {
                throw "\\.\pipe\sebwatch-net still accepting connections after uninstall"
            }

            if (Test-Path -LiteralPath $arpKey) {
                throw "Add/Remove Programs entry $arpKey still present after uninstall"
            }
            if (Test-Path -LiteralPath $installDir) {
                throw "$installDir still exists after uninstall"
            }
            if (Test-Path -LiteralPath $shortcutPath) {
                throw "$shortcutPath still exists after uninstall"
            }
            if (Test-Path -LiteralPath $regPath) {
                throw "$regPath still exists after uninstall"
            }
        }
    }
} finally {
    foreach ($p in $script:StartedProcs) {
        try {
            if (-not $p.HasExited) {
                $p.Kill()
                [void]$p.WaitForExit(10000)
            }
        } catch {
        } finally {
            $p.Dispose()
        }
    }
    if ($installed) {
        try {
            Invoke-SilentUninstall -LogFile (Join-Path $logsDir 'setup-cleanup-uninstall.log')
        } catch {
        }
    }
}

if ($script:Failed) {
    exit 1
}
exit 0
