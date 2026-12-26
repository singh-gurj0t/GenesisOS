# Counts what wakes the processor while the desktop is left alone, with the
# terminal's `wakeups` command, and how much of this PC's time QEMU takes for
# it. Runs headless on target\test-data.img (never the real data disk); the
# test account's password is read from tests\test-account.txt.
#
#   .\tests\idle-bench.ps1            the desktop as it is after signing in
#   .\tests\idle-bench.ps1 -Usb       with a USB keyboard and mouse as well
#   .\tests\idle-bench.ps1 -Before 'browser'   typed first
#
# (On mains, with little else running: a laptop on battery slows down, and
# QEMU then takes longer for the same work. What's counted doesn't change.)
param([switch]$Usb, [string[]]$Before = @(), [int]$Seconds = 20)

$target = "$PSScriptRoot\..\target"
$pw = (Get-Content "$PSScriptRoot\test-account.txt" | Where-Object { $_ -like 'password=*' }) -replace '^password=', ''
$steps = @('@wait 40', $pw, '@wait 40') + $Before + @('@wait 15', "wakeups $Seconds", '@until 120 went to sleep', '@wait 2')
$others = @(Get-Process 'qemu-system*' -ErrorAction SilentlyContinue).Id

# (The VM's processor time is read every second by a thread of this script's
# own, as run.ps1 only comes back once the VM is over.)
$watch = [powershell]::Create().AddScript({
    param($others, $log)
    $seen = @()
    while ($true) {
        Start-Sleep -Seconds 1
        $vm = Get-Process 'qemu-system*' -ErrorAction SilentlyContinue | Where-Object { $_.Id -notin $others } | Select-Object -First 1
        if ($vm) { $seen += [pscustomobject]@{ At = Get-Date; Used = $vm.TotalProcessorTime.TotalSeconds } }
        elseif ($seen) { return $seen }
    }
}).AddArgument($others)
$watching = $watch.BeginInvoke()
& "$PSScriptRoot\..\run.ps1" -Release -Headless -Usb:$Usb -TimeoutSeconds 240 -Type $steps | Out-Null
$seen = @($watch.EndInvoke($watching)); $watch.Dispose()

$log = Get-Content "$target\serial.log"
$start = ($log | Select-String -Pattern 'went to sleep' -SimpleMatch | Select-Object -Last 1).LineNumber
if (-not $start) { throw 'the VM did not get as far as counting: see target\serial.log' }
$log[($start - 1)..($log.Count - 1)] | Where-Object { $_ -match '^In \d+ s|TURNS|^ +\d+\.\d +\d+\.\d%' }
$last = $seen[-3]; $first = $seen | Where-Object { ($last.At - $_.At).TotalSeconds -le $Seconds } | Select-Object -First 1
"QEMU took {0:N1}% of one of this PC's processors meanwhile." -f (100 * ($last.Used - $first.Used) / ($last.At - $first.At).TotalSeconds)
