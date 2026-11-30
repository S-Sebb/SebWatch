# Checks SebWatch's Windows memory split on a real PC against what Windows' own tools report
# (the figures Task Manager shows), in the background: nothing opens on screen.
#   pwsh scripts/test-windows-memory.ps1 <path to windows_memory.exe>
# Build the example on Linux with the MinGW toolchain:
#   cargo build --release --target x86_64-pc-windows-gnu -p sebwatch-core --example windows_memory
# One line per check; exit 0 only when all pass.
param([Parameter(Mandatory)][string]$Exe)
$ErrorActionPreference = 'Stop'
if (-not (Test-Path $Exe)) { Write-Output "MISSING: $Exe not found"; exit 1 }

$failed = 0
function Check($name, $ok, $detail) {
    if ($ok) { Write-Output "PASS $name ($detail)" } else { Write-Output "FAIL $name ($detail)"; $script:failed = 1 }
}
$MiB = 1MB

$out = & $Exe 2>&1 | Out-String
$code = $LASTEXITCODE
# Out-String ends lines in CRLF, which `$` in the patterns below doesn't match before.
$out = $out -replace "`r`n", "`n"
Write-Output $out.TrimEnd()
Check 'example: parts sum to total, remainder, available, apps' ($code -eq 0) "exit $code"

function Mib($pattern) {
    $m = [regex]::Match($out, "(?m)^\s*([\d.]+) MiB\s+$pattern")
    if ($m.Success) { [double]$m.Groups[1].Value } else { $null }
}
$total = [double]([regex]::Match($out, 'of total ([\d.]+) MiB').Groups[1].Value)
$available = Mib 'available'
$apps = Mib 'Apps$'
$compressed = Mib 'Compressed memory'
$pf = [regex]::Match($out, 'page file: ([\d.]+) MiB used of ([\d.]+) MiB')
$commit = [regex]::Match($out, 'commit: ([\d.]+) MiB of ([\d.]+) MiB')

# Windows' figures, read right after.
$os = Get-CimInstance Win32_OperatingSystem
$counters = (Get-Counter '\Memory\Available Bytes', '\Memory\Committed Bytes', '\Memory\Commit Limit').CounterSamples
$value = { param($n) ($counters | Where-Object Path -like "*$n").CookedValue / $MiB }
$within = { param($a, $b, $tolerance) [math]::Abs($a - $b) -le $tolerance }

$osTotal = $os.TotalVisibleMemorySize / 1KB
Check 'total RAM' (& $within $total $osTotal 1) ("{0:N0} MiB, Windows {1:N0}" -f $total, $osTotal)
$avail = & $value 'available bytes'
Check 'available' (& $within $available $avail ($total * 0.03)) ("{0:N0} MiB, Windows {1:N0}" -f $available, $avail)
$used = & $value 'committed bytes'; $limit = & $value 'commit limit'
Check 'commit charge' ((& $within ([double]$commit.Groups[1].Value) $used ($total * 0.03)) -and (& $within ([double]$commit.Groups[2].Value) $limit 1)) `
    ("{0} of {1} MiB, Windows {2:N0} of {3:N0}" -f $commit.Groups[1].Value, $commit.Groups[2].Value, $used, $limit)

$files = @(Get-CimInstance Win32_PageFileUsage)
$pfSize = ($files | Measure-Object AllocatedBaseSize -Sum).Sum
$pfUsed = ($files | Measure-Object CurrentUsage -Sum).Sum
Check 'page file' ((& $within ([double]$pf.Groups[2].Value) $pfSize 2) -and (& $within ([double]$pf.Groups[1].Value) $pfUsed 64)) `
    ("{0} used of {1} MiB, Windows {2} of {3}" -f $pf.Groups[1].Value, $pf.Groups[2].Value, $pfUsed, $pfSize)

$store = Get-Process -Name 'Memory Compression' -ErrorAction SilentlyContinue
if ($store) {
    $ws = $store.WorkingSet64 / $MiB
    Check 'compressed memory' (& $within $compressed $ws ([math]::Max(16, $ws * 0.1))) ("{0:N0} MiB, Memory Compression's working set {1:N0}" -f $compressed, $ws)
} else {
    Write-Output "SKIP compressed memory (memory compression is off)"
}

# Every process's private working set but the kernel's, as Task Manager's Details tab sums it
# (-notcontains ignores case; PDH names instances in lower case).
$kernel = '_Total', 'Idle', 'System', 'Registry', 'Memory Compression', 'Secure System'
$private = (Get-Counter '\Process(*)\Working Set - Private').CounterSamples |
    Where-Object { $kernel -notcontains $_.InstanceName }
$sum = ($private | Measure-Object CookedValue -Sum).Sum / $MiB
Check "apps' RAM" (& $within $apps $sum ([math]::Max(128, $sum * 0.05))) ("{0:N0} MiB, Windows {1:N0}" -f $apps, $sum)

exit $failed
