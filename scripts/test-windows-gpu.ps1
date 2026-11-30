# Checks SebWatch's GPU reading on a real Windows PC against Windows' own counters, what reading
# costs, and that reading doesn't wake a sleeping GPU, in the background: nothing opens on screen.
#   pwsh scripts/test-windows-gpu.ps1 <path to windows_gpu.exe>
# Build the example on Linux with the MinGW toolchain:
#   cargo build --release --target x86_64-pc-windows-gnu -p sebwatch-core --example windows_gpu
# One line per check; exit 0 only when all pass.
param([Parameter(Mandatory)][string]$Exe)
$ErrorActionPreference = 'Stop'
if (-not (Test-Path $Exe)) { Write-Output "MISSING: $Exe not found"; exit 1 }
$display = @(Get-PnpDevice -Class Display -PresentOnly)
if (-not $display) { Write-Output "MISSING: no display adapter"; exit 1 }

$failed = 0
function Check($name, $ok, $detail) {
    if ($ok) { Write-Output "PASS $name ($detail)" } else { Write-Output "FAIL $name ($detail)"; $script:failed = 1 }
}
$MiB = 1MB
$within = { param($a, $b, $tolerance) [math]::Abs($a - $b) -le $tolerance }

# Each display adapter's power state, D0 (on) to D3 (asleep): CM_POWER_DATA's most recent state.
function PowerStates {
    $states = @{}
    foreach ($d in $display) {
        $data = (Get-PnpDeviceProperty -InstanceId $d.InstanceId -KeyName DEVPKEY_Device_PowerData).Data
        $states[$d.FriendlyName] = if ($data) { 'D' + ([BitConverter]::ToInt32($data, 4) - 1) } else { '?' }
    }
    $states
}
$before = PowerStates
Write-Output ("power before: " + (($before.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join ', '))

# The example reads for about 20 s; the power states are sampled meanwhile, every 200 ms.
$job = Start-Job -ScriptBlock {
    param($ids)
    $seen = @{}
    while ($true) {
        foreach ($id in $ids) {
            $data = (Get-PnpDeviceProperty -InstanceId $id -KeyName DEVPKEY_Device_PowerData).Data
            if ($data) { $seen["$id D$([BitConverter]::ToInt32($data, 4) - 1)"] = 1 }
        }
        if (Test-Path "$env:TEMP\sebwatch-gpu-done") { return $seen.Keys }
        Start-Sleep -Milliseconds 200
    }
} -ArgumentList (, @($display.InstanceId))
Remove-Item "$env:TEMP\sebwatch-gpu-done" -ErrorAction SilentlyContinue
$out = & $Exe 30 2>&1 | Out-String
$code = $LASTEXITCODE
# Windows' figures, read right after.
$engines = (Get-Counter '\GPU Engine(*)\Utilization Percentage' -SampleInterval 1 -MaxSamples 1).CounterSamples
$adapterMem = (Get-Counter '\GPU Adapter Memory(*)\Dedicated Usage').CounterSamples
$processMem = (Get-Counter '\GPU Process Memory(*)\Dedicated Usage').CounterSamples
New-Item "$env:TEMP\sebwatch-gpu-done" -ItemType File -Force | Out-Null
$during = Receive-Job $job -Wait -AutoRemoveJob
Remove-Item "$env:TEMP\sebwatch-gpu-done"
$after = PowerStates
$out = $out -replace "`r`n", "`n"
Write-Output $out.TrimEnd()
Check 'example runs' ($code -eq 0) "exit $code"

$read = [regex]::Match($out, 'read ([\d.]+) ms wall, ([\d.]+) ms cpu')
$first = [regex]::Match($out, 'first ([\d.]+) ms wall')
# Thread CPU time comes in scheduler ticks (15.6 ms), so wall time is the bound.
Check 'read cost' ($read.Success -and [double]$read.Groups[1].Value -lt 20) `
    ("first {0} ms, then {1} ms wall, {2} ms cpu a refresh, {3}" -f $first.Groups[1].Value, $read.Groups[1].Value, $read.Groups[2].Value, [regex]::Match($out, "private bytes \S+ MiB").Value)

$nvidia = [regex]::Match($out, '(?m)^nvidia busy (\d+) used_mib ([\d.]+) total_mib ([\d.]+)')
$nvidiaDevice = $display | Where-Object { $_.InstanceId -like 'PCI\VEN_10DE*' }
if ($nvidiaDevice) {
    Check 'NVIDIA GPU found' $nvidia.Success $nvidiaDevice[0].FriendlyName
}
if ($nvidia.Success) {
    # Its size from the driver's registry entry; DXGI's is that less what the driver reserves.
    $class = 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}'
    $sizes = Get-ChildItem $class -ErrorAction SilentlyContinue | ForEach-Object {
        (Get-ItemProperty $_.PSPath -Name 'HardwareInformation.qwMemorySize' -ErrorAction SilentlyContinue).'HardwareInformation.qwMemorySize'
    } | Where-Object { $_ } | ForEach-Object { $_ / $MiB }
    $total = [double]$nvidia.Groups[3].Value
    Check 'NVIDIA dedicated memory' (@($sizes | Where-Object { $total -le $_ -and $total -ge $_ * 0.95 }).Count -gt 0) `
        ("{0:N0} MiB, driver {1}" -f $total, (($sizes | ForEach-Object { '{0:N0}' -f $_ }) -join ' / '))
    $used = [double]$nvidia.Groups[2].Value
    $windows = $adapterMem | ForEach-Object { $_.CookedValue / $MiB }
    $nearest = ($windows | Sort-Object { [math]::Abs($_ - $used) } | Select-Object -First 1)
    Check 'NVIDIA memory in use' (& $within $used $nearest 64) ("{0:N0} MiB, Windows {1:N0}" -f $used, $nearest)

    # Windows' busiest engine of each adapter, every process summed per engine.
    $perEngine = @{}
    foreach ($s in $engines) {
        if ($s.InstanceName -match 'luid_(0x[0-9a-f]+_0x[0-9a-f]+)_phys_(\d+)_eng_(\d+)') {
            $key = "$($Matches[1]) $($Matches[2]) $($Matches[3])"
            $perEngine[$key] = $perEngine[$key] + $s.CookedValue
        }
    }
    $busiest = @{}
    foreach ($k in $perEngine.Keys) {
        $luid = $k.Split(' ')[0]
        $busiest[$luid] = [math]::Max([double]$busiest[$luid], $perEngine[$k])
    }
    $busy = [double]$nvidia.Groups[1].Value
    $nearest = ($busiest.Values | Sort-Object { [math]::Abs($_ - $busy) } | Select-Object -First 1)
    Check 'NVIDIA busy' (& $within $busy $nearest 15) ("{0}%, Windows {1:N0}% (a second apart)" -f $busy, $nearest)

    $apps = [double]([regex]::Match($out, 'nvidia_apps_mib ([\d.]+)').Groups[1].Value)
    $all = ($processMem | Measure-Object CookedValue -Sum).Sum / $MiB
    Check "apps' VRAM" ($apps -le $all + 64) ("{0:N0} MiB, every process on every GPU {1:N0}" -f $apps, $all)
}
$other = [regex]::Match($out, '(?m)^other (\w+) busy ([\d.]+) vram_mib (\S+)')
if ($display | Where-Object { $_.InstanceId -match 'PCI\\VEN_(8086|1002)' }) {
    Check 'Intel or AMD GPU found' $other.Success $other.Value
}

# Asleep before, asleep throughout: the reads didn't wake it.
foreach ($d in $display) {
    $name = $d.FriendlyName
    $woke = @($during | Where-Object { $_ -like "$($d.InstanceId) D0" })
    if ($before[$name] -eq 'D3') {
        Check "$name stays asleep" ($woke.Count -eq 0 -and $after[$name] -eq 'D3') ("before D3, during " + (@($during | Where-Object { $_ -like "$($d.InstanceId) *" } | ForEach-Object { $_.Split(' ')[-1] }) -join '/') + ", after $($after[$name])")
    } else {
        Write-Output "SKIP $name stays asleep (awake before the read: $($before[$name]))"
    }
}
exit $failed
