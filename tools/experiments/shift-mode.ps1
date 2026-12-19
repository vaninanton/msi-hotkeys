# Performance-mode ("shift mode") experiment: do any of three candidate
# controls change anything observable (CPU performance, boost, throughput,
# temperature, fan, power LED colour)?
#
# WRITES to the embedded controller through WMI (root\WMI), class MSI_System:
#   A: MSI_System[7]  (EC 0xF2)  shift mode: 0xC2 eco, 0xC1 comfort, 0xC0 sport, 0xC4 turbo
#   B: MSI_System[0]  (EC 0xE4 bits 0..2)  original -bor 2 ("turbo" bit)
#   C: MSI_System[1]  (EC 0xE4 bits 3..7)  original -bor 1 ("eco" bit); bit 1
#                     (touchpad state) is preserved because only bit 0 is OR-ed in
# No other byte and no other value is ever written. The original values are
# read before any write and put back in finally, so the restore happens on an
# error or a closed window too; a cold boot resets the controller regardless.
#
# Needs: an elevated session, and only for board MS-1796 (MSI GL72). Do not
# run it on any other machine. Mains power is required.
#
# Runtime with the defaults: about ten and a half minutes (20 s settle, then
# 13 phases of 45 s: base, C2, base, C1, base, C0, base, C4, base, turbo bit,
# base, eco bit, base). Every test state is bracketed by the ORIGINAL state, so
# each has a baseline on both sides.
#
# Load: ONE hidden process (-LoadThreads to change) running a fixed-work loop
# that writes how many rounds it finished in each second to a file in $env:TEMP;
# the sampler logs it as it/s, a throughput number independent of Windows
# performance counters. One thread is used because the CPU cycled thermally on
# its own under all-core load (boost to 85 C, clamp, cool, repeat) and drowned
# the signal.
#
# WHAT TO WATCH
#  - The POWER LED COLOUR during each phase; note the wall-clock time of each
#    change and match it to the log ($env:TEMP\msi-shift-mode-test.log).
#  - In the log: perfMax (max over cores of PercentProcessorPerformance, over
#    100 means boost), it/s (throughput), cpu temperature, rpm. A mode matters
#    only if its SUMMARY line differs from BOTH neighbouring base lines. The
#    table of all SUMMARY lines is repeated at the very end of the log.
param(
    [int]$PhaseSeconds = 45,
    [int]$LoadThreads = 1
)

$ErrorActionPreference = 'Stop'
$log = Join-Path $env:TEMP 'msi-shift-mode-test.log'
Set-Content -Path $log -Value ("=== shift mode test, {0} ===" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'))
function Say { param([string] $Text) Add-Content -Path $log -Value ("{0}  {1}" -f (Get-Date -Format 'HH:mm:ss'), $Text) }

$SampleEvery = 2    # seconds between samples
$allowed = @{ 7 = @(); 0 = @(); 1 = @() }   # filled once the originals are known

function Read-Window {
    param([string] $Class, [string] $Property)
    @(Get-CimInstance -Namespace root\WMI -ClassName $Class |
        Sort-Object { [int](($_.InstanceName -split '_')[-1]) } |
        ForEach-Object { [int]$_.$Property })
}
function Get-Sys {
    param([int] $Index)
    Get-CimInstance -Namespace root\WMI -ClassName MSI_System -Filter ("InstanceName='ACPI\\PNP0C14\\0_{0}'" -f $Index)
}
function Set-Sys {
    param([int] $Index, [int] $Value)
    $v = $Value -band 0xFF
    # Only the six test values and the originals may ever be written.
    if (($Index -notin 0, 1, 7) -or ($allowed[$Index] -notcontains $v)) {
        throw ("refusing to write [{0}] = 0x{1:X2}" -f $Index, $v)
    }
    $p = Get-Sys $Index
    Set-CimInstance -InputObject $p -Property @{ System = [byte]$v }
    $back = [int](Get-Sys $Index).System
    Say ("wrote [{0}] = 0x{1:X2}, reads back 0x{2:X2}" -f $Index, $v, $back)
    if ($back -ne $v) { Say 'WRITE DID NOT STICK' }
}
# Write only when the byte differs; log either way.
function Set-SysIfNeeded {
    param([int] $Index, [int] $Value)
    $v = $Value -band 0xFF
    $now = [int](Get-Sys $Index).System
    if ($now -eq $v) {
        Say ("[{0}] already 0x{1:X2}, no write" -f $Index, $v)
    } else {
        Set-Sys -Index $Index -Value $v
    }
}

# --- load -------------------------------------------------------------------
$workerPath = Join-Path $env:TEMP 'msi-shift-load.ps1'
$loadFiles = @()
$load = @()
$workerCode = @'
param([string]$Out)
$sw = [Diagnostics.Stopwatch]::StartNew()
$n = 0
$next = 1000
while ($true) {
    $x = 0
    for ($i = 0; $i -lt 2000; $i++) { $x = $x + $i }
    $n++
    if ($sw.ElapsedMilliseconds -ge $next) {
        [IO.File]::AppendAllText($Out, "$n`r`n")
        $n = 0
        $next += 1000
    }
}
'@

function Read-LastLine {
    param([string] $Path)
    $fs = $null
    try {
        $fs = New-Object IO.FileStream($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
        $sr = New-Object IO.StreamReader($fs)
        $last = $null
        while (($line = $sr.ReadLine()) -ne $null) { if ($line.Trim() -ne '') { $last = $line.Trim() } }
        return $last
    } finally {
        if ($fs) { $fs.Dispose() }
    }
}
# Iterations in the last full second, summed over the load processes; $null on failure.
function Read-Bench {
    try {
        $sum = 0
        $got = 0
        foreach ($f in $loadFiles) {
            $l = Read-LastLine $f
            if ($l) { $sum += [int64]$l; $got++ }
        }
        if ($got -eq 0) { return $null }
        return $sum
    } catch { return $null }
}

# --- sampling ---------------------------------------------------------------
function Fmt {
    param($Value, [string] $Format = '{0}')
    if ($null -eq $Value) { return '--' }
    return ($Format -f $Value)
}
function Sample {
    param([string] $Tag, $Store)
    $perfT = $null; $perfMax = $null
    try {
        $rows = @(Get-CimInstance Win32_PerfFormattedData_Counters_ProcessorInformation)
        $tot = $rows | Where-Object { $_.Name -eq '_Total' } | Select-Object -First 1
        if ($tot) { $perfT = [int]$tot.PercentProcessorPerformance }
        $cores = @($rows | Where-Object { $_.Name -ne '_Total' -and $_.Name -ne '0,_Total' -and $_.Name -notlike '*_Total' })
        if ($cores.Count -gt 0) {
            $perfMax = [int](($cores | ForEach-Object { [int]$_.PercentProcessorPerformance } | Measure-Object -Maximum).Maximum)
        }
    } catch { }

    $its = Read-Bench

    $cpuT = $null; $gpuT = $null; $c71 = $null
    try { $cpu = Read-Window 'MSI_CPU' 'CPU'; $cpuT = $cpu[1]; $c71 = $cpu[2] } catch { }
    try { $vga = Read-Window 'MSI_VGA' 'VGA'; $gpuT = $vga[1] } catch { }
    # Same rule as the Rust program: MSI_VGA[1] is zero while the card sleeps.
    $gpuWord = '--'
    $gpuAwake = $null
    if ($null -ne $gpuT) {
        if ($gpuT -eq 0) { $gpuWord = 'asleep'; $gpuAwake = 0 } else { $gpuWord = 'awake'; $gpuAwake = 1 }
    }

    $period = $null; $rpm = $null
    try {
        $ap = Read-Window 'MSI_AP' 'AP'
        $period = ($ap[3] -shl 8) -bor $ap[2]
        if ($period -gt 0) { $rpm = [int][math]::Round(478000 / $period) } else { $rpm = 0 }
    } catch { $period = $null; $rpm = $null }

    $s0 = $null; $s1 = $null; $s7 = $null; $s11 = $null
    try {
        $sys = Read-Window 'MSI_System' 'System'
        $s0 = $sys[0]; $s1 = $sys[1]; $s7 = $sys[7]; $s11 = $sys[11]
    } catch { }

    Say ("{0,-14} perfT={1,4}% perfMax={2,4}% it/s={3,6} cpu={4,3}C gpu={5,3}C {6,-6} period={7,4} rpm={8,5} 0x71={9,3} S0={10} S1={11} S7={12} S11={13}" -f `
        $Tag, (Fmt $perfT), (Fmt $perfMax), (Fmt $its), (Fmt $cpuT), (Fmt $gpuT), $gpuWord,
        (Fmt $period), (Fmt $rpm), (Fmt $c71),
        (Fmt $s0 '{0:X2}'), (Fmt $s1 '{0:X2}'), (Fmt $s7 '{0:X2}'), (Fmt $s11 '{0:X2}'))

    [void]$Store.Add([pscustomobject]@{ PerfMax = $perfMax; Its = $its; Cpu = $cpuT; Rpm = $rpm; GpuAwake = $gpuAwake })
}

function Mean {
    param($Values)
    $v = @($Values | Where-Object { $null -ne $_ })
    if ($v.Count -eq 0) { return $null }
    return ($v | Measure-Object -Average).Average
}
function Max {
    param($Values)
    $v = @($Values | Where-Object { $null -ne $_ })
    if ($v.Count -eq 0) { return $null }
    return ($v | Measure-Object -Maximum).Maximum
}

$summaries = New-Object System.Collections.ArrayList
function Summarise {
    param([string] $Tag, $Store)
    $n = $Store.Count
    $pm = @($Store | ForEach-Object { $_.PerfMax } | Where-Object { $null -ne $_ })
    $boost = $null
    if ($pm.Count -gt 0) { $boost = 100.0 * @($pm | Where-Object { $_ -gt 105 }).Count / $pm.Count }
    $aw = @($Store | ForEach-Object { $_.GpuAwake } | Where-Object { $null -ne $_ })
    $awake = $null
    if ($aw.Count -gt 0) { $awake = 100.0 * ($aw | Measure-Object -Sum).Sum / $aw.Count }
    $line = ("SUMMARY {0,-14} n={1,2} perfMax mean={2,5} max={3,4} boost={4,4}%  it/s mean={5,7}  cpu mean={6,5} max={7,3}C  rpm mean={8,5}  gpuAwake={9,4}%" -f `
        $Tag, $n,
        (Fmt (Mean $pm) '{0:N0}'), (Fmt (Max $pm)), (Fmt $boost '{0:N0}'),
        (Fmt (Mean ($Store | ForEach-Object { $_.Its })) '{0:N0}'),
        (Fmt (Mean ($Store | ForEach-Object { $_.Cpu })) '{0:N1}'),
        (Fmt (Max ($Store | ForEach-Object { $_.Cpu }))),
        (Fmt (Mean ($Store | ForEach-Object { $_.Rpm })) '{0:N0}'),
        (Fmt $awake '{0:N0}'))
    Say $line
    [void]$summaries.Add($line)
}

function Phase {
    param([string] $Tag)
    Say ("--- phase: {0} ({1} s) ---" -f $Tag, $PhaseSeconds)
    $store = New-Object System.Collections.ArrayList
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $nextTick = 0.0
    while ($sw.Elapsed.TotalSeconds -lt $PhaseSeconds) {
        Sample $Tag $store
        $nextTick += $SampleEvery
        $wait = [math]::Min($nextTick, $PhaseSeconds) - $sw.Elapsed.TotalSeconds
        if ($wait -gt 0) { Start-Sleep -Milliseconds ([int]($wait * 1000)) }
    }
    Summarise $Tag $store
}

# --- run --------------------------------------------------------------------
try {
    Set-Content -Path $workerPath -Value $workerCode
    for ($n = 0; $n -lt $LoadThreads; $n++) {
        $out = Join-Path $env:TEMP ("msi-shift-load-{0}.txt" -f $n)
        Set-Content -Path $out -Value ''
        $loadFiles += $out
        $argText = '-NoProfile -ExecutionPolicy Bypass -File "{0}" -Out "{1}"' -f $workerPath, $out
        $load += Start-Process -FilePath 'powershell.exe' -ArgumentList $argText -WindowStyle Hidden -PassThru
    }
    Say ("started {0} load process(es): {1}" -f $LoadThreads, (($load | ForEach-Object { $_.Id }) -join ' '))
    Say 'waiting 20 s for temperature and fan to settle'
    Start-Sleep -Seconds 20

    # Originals first, before any write.
    $orig7 = [int](Get-Sys 7).System
    $orig0 = [int](Get-Sys 0).System
    $orig1 = [int](Get-Sys 1).System
    Say ("originals: [7]=0x{0:X2} [0]=0x{1:X2} [1]=0x{2:X2}" -f $orig7, $orig0, $orig1)
    $allowed[7] = @(0xC2, 0xC1, 0xC0, 0xC4, $orig7)
    $allowed[0] = @(($orig0 -bor 2), $orig0)
    $allowed[1] = @(($orig1 -bor 1), $orig1)

    try {
        $tests = @(
            @{ Tag = 'F2=C2 eco';     V7 = 0xC2;  V0 = $orig0;        V1 = $orig1 },
            @{ Tag = 'F2=C1 comfort'; V7 = 0xC1;  V0 = $orig0;        V1 = $orig1 },
            @{ Tag = 'F2=C0 sport';   V7 = 0xC0;  V0 = $orig0;        V1 = $orig1 },
            @{ Tag = 'F2=C4 turbo';   V7 = 0xC4;  V0 = $orig0;        V1 = $orig1 },
            @{ Tag = 'E4 turbo bit';  V7 = $orig7; V0 = ($orig0 -bor 2); V1 = $orig1 },
            @{ Tag = 'E4 eco bit';    V7 = $orig7; V0 = $orig0;        V1 = ($orig1 -bor 1) }
        )
        $baseN = 0
        $steps = @()
        $steps += , @{ Tag = ''; V7 = $orig7; V0 = $orig0; V1 = $orig1 }
        foreach ($t in $tests) {
            $steps += , $t
            $steps += , @{ Tag = ''; V7 = $orig7; V0 = $orig0; V1 = $orig1 }
        }
        foreach ($s in $steps) {
            $tag = $s.Tag
            if ($tag -eq '') { $baseN++; $tag = "base $baseN" }
            Set-SysIfNeeded -Index 7 -Value $s.V7
            Set-SysIfNeeded -Index 0 -Value $s.V0
            Set-SysIfNeeded -Index 1 -Value $s.V1
            Phase $tag
        }
    }
    catch {
        Say ("ERROR: {0}" -f $_.Exception.Message)
    }
    finally {
        # Each restore in its own try/catch so one failure does not skip the others.
        try { Set-Sys -Index 7 -Value $orig7 } catch { Say ("RESTORE of [7] FAILED: {0}" -f $_.Exception.Message) }
        try { Set-Sys -Index 0 -Value $orig0 } catch { Say ("RESTORE of [0] FAILED: {0}" -f $_.Exception.Message) }
        try { Set-Sys -Index 1 -Value $orig1 } catch { Say ("RESTORE of [1] FAILED: {0}" -f $_.Exception.Message) }
        try {
            $b7 = [int](Get-Sys 7).System
            $b0 = [int](Get-Sys 0).System
            $b1 = [int](Get-Sys 1).System
            Say ("restored: [7]=0x{0:X2} [0]=0x{1:X2} [1]=0x{2:X2}  (expected [7]=0x{3:X2} [0]=0x{4:X2} [1]=0x{5:X2})" -f `
                $b7, $b0, $b1, $orig7, $orig0, $orig1)
            if (($b7 -ne $orig7) -or ($b0 -ne $orig0) -or ($b1 -ne $orig1)) {
                Say 'RESTORE MISMATCH - a cold boot resets the controller'
            }
        } catch {
            Say ("RESTORE READ-BACK FAILED: {0} - a cold boot resets the controller" -f $_.Exception.Message)
        }
    }
}
catch {
    Say ("ERROR: {0}" -f $_.Exception.Message)
}
finally {
    foreach ($proc in $load) {
        try { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue } catch { }
    }
    foreach ($f in $loadFiles + $workerPath) {
        try { Remove-Item -Path $f -Force -ErrorAction SilentlyContinue } catch { }
    }
    Say 'load stopped, temp files removed'
    Say '=== SUMMARY TABLE ==='
    foreach ($l in $summaries) { Say $l }
    Say 'done'
}
