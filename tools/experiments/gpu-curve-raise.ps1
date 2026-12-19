# GPU fan curve experiment: does the GPU curve drive the (single) fan?
#
# WRITES to the embedded controller through WMI (root\WMI):
#   MSI_VGA[12..17]  GPU fan curve values  -> 100
#   MSI_VGA[5]       first GPU temperature point -> 30 (below the current GPU
#                    temperature, so the curve output becomes non-zero)
# The original values are remembered and put back in finally, so the restore
# happens on an error or a closed window too; a cold boot resets the
# controller regardless.
#
# Needs: an elevated session, Cooler Boost OFF, and only for board MS-1796
# (MSI GL72). Do not run it on any other machine.
#
# The discrete NVIDIA GPU is kept awake for the whole run by a hidden
# nvidia-smi polling loop (stopped at the end), so its temperature stays valid.
$ErrorActionPreference = 'Stop'
$log = Join-Path $env:TEMP 'msi-gpu-curve-test.log'
Set-Content -Path $log -Value ("=== gpu curve test, {0} ===" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'))
function Say { param([string] $Text) Add-Content -Path $log -Value ("{0}  {1}" -f (Get-Date -Format 'HH:mm:ss'), $Text) }

function Read-Window {
    param([string] $Class, [string] $Property)
    Get-CimInstance -Namespace root\WMI -ClassName $Class |
        Sort-Object { [int](($_.InstanceName -split '_')[-1]) } |
        ForEach-Object { [int]$_.$Property }
}
function Get-Point {
    param([int] $Index)
    Get-CimInstance -Namespace root\WMI -ClassName MSI_VGA -Filter ("InstanceName='ACPI\\PNP0C14\\0_{0}'" -f $Index)
}
function Sample {
    param([string] $Tag)
    $cpu = Read-Window 'MSI_CPU' 'CPU'
    $vga = Read-Window 'MSI_VGA' 'VGA'
    $ap  = Read-Window 'MSI_AP'  'AP'
    $period = $ap[2]
    $rpm = 0
    if ($period -gt 0) { $rpm = [int][math]::Round(478000 / $period) }
    Say ("{0,-9} period={1,3} rpm={2,5}  0x71={3,3}  0x89={4,3}  cpu={5}C  gpu={6}C  0x33=0x{7:X2}  cpucurve={8}  gputemps={9}  gpucurve={10}" -f `
        $Tag, $period, $rpm, $cpu[2], $vga[2], $cpu[1], $vga[1], $cpu[0],
        (($cpu[12..17]) -join ' '), (($vga[5..10]) -join ' '), (($vga[12..17]) -join ' '))
}

$smi = $null
$smiOut = Join-Path $env:TEMP 'msi-gpu-curve-smi.txt'
try {
    # Keep the discrete GPU awake for the whole run.
    $exe = $null
    $cmd = Get-Command 'nvidia-smi.exe' -ErrorAction SilentlyContinue
    if ($cmd) { $exe = $cmd.Source }
    elseif (Test-Path 'C:\Windows\System32\nvidia-smi.exe') { $exe = 'C:\Windows\System32\nvidia-smi.exe' }
    if ($exe) {
        $smi = Start-Process -FilePath $exe -ArgumentList '--query-gpu=temperature.gpu --format=csv -l 1' `
            -WindowStyle Hidden -PassThru -RedirectStandardOutput $smiOut
        Say ("nvidia-smi started, pid {0} ({1})" -f $smi.Id, $exe)
    } else {
        Say 'nvidia-smi NOT found, GPU may sleep and its temperature may be stale'
    }
    Start-Sleep -Seconds 6

    $curveIdx = 12..17
    $tempIdx = 5
    $original = @{}
    foreach ($i in (@($tempIdx) + $curveIdx)) { $original[$i] = [int](Get-Point $i).VGA }
    Say ("original first temp point [5]: " + $original[$tempIdx])
    Say ("original gpu curve [12..17]: " + (($curveIdx | ForEach-Object { $original[$_] }) -join ' '))

    try {
        Say '--- before ---'
        1..6 | ForEach-Object { Sample 'before'; Start-Sleep -Seconds 1 }

        Say 'writing 100 into gpu curve values [12..17]'
        foreach ($i in $curveIdx) {
            $p = Get-Point $i
            Set-CimInstance -InputObject $p -Property @{ VGA = [byte]100 }
        }
        $after = $curveIdx | ForEach-Object { [int](Get-Point $_).VGA }
        Say ("read back: " + ($after -join ' '))
        if (($after | Where-Object { $_ -ne 100 }).Count -gt 0) { Say 'WRITE DID NOT STICK on at least one curve point' }

        Say 'writing 30 into first gpu temperature point [5]'
        $p = Get-Point $tempIdx
        Set-CimInstance -InputObject $p -Property @{ VGA = [byte]30 }
        $t = [int](Get-Point $tempIdx).VGA
        Say ("read back [5]: " + $t)
        if ($t -ne 30) { Say 'WRITE DID NOT STICK on the temperature point' }

        Say '--- after write, 25 s ---'
        1..25 | ForEach-Object { Sample 'raised'; Start-Sleep -Seconds 1 }
    }
    catch {
        Say ("ERROR: {0}" -f $_.Exception.Message)
    }
    finally {
        try {
            # Temperature point first, then the curve values.
            $p = Get-Point $tempIdx
            Set-CimInstance -InputObject $p -Property @{ VGA = [byte]$original[$tempIdx] }
            foreach ($i in $curveIdx) {
                $p = Get-Point $i
                Set-CimInstance -InputObject $p -Property @{ VGA = [byte]$original[$i] }
            }
            $backT = [int](Get-Point $tempIdx).VGA
            $back = $curveIdx | ForEach-Object { [int](Get-Point $_).VGA }
            $got = "$backT | " + ($back -join ' ')
            $exp = ("{0} | " -f $original[$tempIdx]) + (($curveIdx | ForEach-Object { $original[$_] }) -join ' ')
            Say ("restored: " + $got + "  (expected " + $exp + ")")
            if ($got -ne $exp) { Say 'RESTORE MISMATCH - a cold boot resets the controller' }
        } catch {
            Say ("RESTORE FAILED: {0} - a cold boot resets the controller" -f $_.Exception.Message)
        }
        Say '--- after restore, 15 s ---'
        1..15 | ForEach-Object { Sample 'restored'; Start-Sleep -Seconds 1 }
        Say 'done'
    }
}
catch {
    Say ("ERROR: {0}" -f $_.Exception.Message)
}
finally {
    if ($smi) {
        try { Stop-Process -Id $smi.Id -Force -ErrorAction SilentlyContinue } catch { }
    }
}
