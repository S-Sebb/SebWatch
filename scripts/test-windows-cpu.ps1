# Checks SebWatch's Windows CPU readings on a real PC against Windows' own counters, in the
# background: nothing opens on screen. A busy loop of one core and a steady writer of about
# 8 MB/s to a temporary file run as hidden processes while the example reads; both are stopped
# and the file deleted at the end.
#   pwsh scripts/test-windows-cpu.ps1 <path to windows_cpu.exe>
# Build the example on Linux with the MinGW toolchain:
#   cargo build --release --target x86_64-pc-windows-gnu -p sebwatch-core --example windows_cpu
# One line per check; exit 0 only when all pass.
param([Parameter(Mandatory)][string]$Exe, [double]$Seconds = 8)
$ErrorActionPreference = 'Stop'
if (-not (Test-Path $Exe)) { Write-Output "MISSING: $Exe not found"; exit 1 }

$failed = 0
function Check($name, $ok, $detail) {
    if ($ok) { Write-Output "PASS $name ($detail)" } else { Write-Output "FAIL $name ($detail)"; $script:failed = 1 }
}
function Number($pattern) {
    $m = [regex]::Match($out, "(?m)^$pattern")
    if ($m.Success) { [double]$m.Groups[1].Value } else { $null }
}

# Windows' own counters, read in this process (WMI's provider would add its own CPU use):
# Processor(_Total) and PhysicalDisk(_Total), the counters Task Manager and Resource Monitor show.
$counters = @{
    cpu   = [Diagnostics.PerformanceCounter]::new('Processor', '% Processor Time', '_Total')
    read  = [Diagnostics.PerformanceCounter]::new('PhysicalDisk', 'Disk Read Bytes/sec', '_Total')
    write = [Diagnostics.PerformanceCounter]::new('PhysicalDisk', 'Disk Write Bytes/sec', '_Total')
}
function Samples { $s = @{}; foreach ($k in $counters.Keys) { $s[$k] = $counters[$k].NextSample() }; $s }
function Rate($a, $b, $k) { [Diagnostics.CounterSample]::Calculate($a[$k], $b[$k]) }
$cores = [Environment]::ProcessorCount

# A hidden process each, started from encoded commands so no quoting reaches the command line.
function Hidden($script) {
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($script))
    Start-Process powershell.exe -ArgumentList '-NoProfile', '-NonInteractive', '-EncodedCommand', $encoded `
        -WindowStyle Hidden -PassThru
}
$file = Join-Path $env:TEMP "sebwatch-disk-test-$PID.bin"
$busy = Hidden 'while ($true) {}'
# 256 KB written through to the disk about every 20 ms, in a 64 MB file. Windows PowerShell
# 5.1 needs the enums typed to pick the constructor.
$writer = Hidden @"
`$f = [IO.FileStream]::new('$file', [IO.FileMode]::Create, [IO.FileAccess]::Write, [IO.FileShare]::None, 4096, [IO.FileOptions]::WriteThrough)
`$b = [byte[]]::new(256KB)
while (`$true) { `$f.Write(`$b, 0, `$b.Length); if (`$f.Position -ge 64MB) { `$f.Position = 0 }; Start-Sleep -Milliseconds 20 }
"@
try {
    Start-Sleep -Seconds 2
    if (-not ((Test-Path $file) -and (Get-Item $file).Length -gt 0)) {
        Write-Output "MISSING: the disk writer didn't start ($file empty)"; exit 1
    }
    $p = Get-Process -Id $busy.Id
    $cpu0 = $p.TotalProcessorTime; $clock = [Diagnostics.Stopwatch]::StartNew(); $s0 = Samples
    $out = & $Exe $Seconds $busy.Id 2>&1 | Out-String
    $code = $LASTEXITCODE
    $s1 = Samples; $p.Refresh(); $cpu1 = $p.TotalProcessorTime; $clock.Stop()
} finally {
    Stop-Process -Id $busy.Id, $writer.Id -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item $file -Force -ErrorAction SilentlyContinue
}
$out = $out -replace "`r`n", "`n"
Write-Output $out.TrimEnd()
Check 'example runs' ($code -eq 0) "exit $code"

$process = Number "process $($busy.Id) ([\d.]+) cores"
$windows = ($cpu1 - $cpu0).TotalSeconds / $clock.Elapsed.TotalSeconds
Check 'busy process' ($null -ne $process -and [math]::Abs($process - $windows) -le 0.15) `
    ("{0} cores, Windows {1:N2}" -f $process, $windows)

$app = Number 'app ([\d.]+) cores'
Check "busy process's app" ($null -ne $app -and $app -ge $process - 0.05) `
    ("{0} cores, its process {1}" -f $app, $process)

$whole = Number 'whole ([\d.]+) cores'
$windowsWhole = (Rate $s0 $s1 'cpu') / 100 * $cores
Check 'whole system' ($null -ne $whole -and [math]::Abs($whole - $windowsWhole) -le [math]::Max(0.6, $windowsWhole * 0.15)) `
    ("{0} cores, Windows {1:N2}" -f $whole, $windowsWhole)

$apps = Number 'apps ([\d.]+) cores'
Check 'apps within the whole' ($null -ne $apps -and $apps -le $whole + 0.2 -and $apps -ge $process) `
    ("{0} cores of {1}" -f $apps, $whole)

$disk = Number 'disk ([\d.]+) bytes/s'
$windowsDisk = (Rate $s0 $s1 'read') + (Rate $s0 $s1 'write')
Check 'disk tile' ($null -ne $disk -and $disk -ge 2MB -and [math]::Abs($disk - $windowsDisk) -le [math]::Max(2MB, $windowsDisk * 0.25)) `
    ("{0:N1} MB/s, Windows {1:N1}" -f ($disk / 1MB), ($windowsDisk / 1MB))

$start = Number 'start (\d+)'
$windowsStart = ([DateTimeOffset]$busy.StartTime).ToUnixTimeSeconds()
Check 'start time' ($null -ne $start -and [math]::Abs($start - $windowsStart) -le 2) "$start, Windows $windowsStart"

$about = [regex]::Match($out, '(?m)^about (.*)$').Groups[1].Value
Check 'image path' ($about -like '*\powershell.exe') $about

exit $failed
