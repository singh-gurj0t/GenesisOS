# The 3D checks in QEMU, headless, on a release build already made here
# (`.\run.ps1 -Release -BuildOnly`), with the test disk's Mesa and Wine
# (part 83's pristine disk has them). Builds nothing: run tests\3d\build.py
# first. Serves tests\3d\out on 127.0.0.1:18097 (QEMU's 10.0.2.2), waits
# while two Genesis VMs run, signs in, runs the steps in Alpine's shell,
# and keeps the serial log (from "==== start" on), the screenshots and the
# host's processor load (typeperf, every 5 s) in -Out. Never prints the
# password. Takes about 18 minutes: run it in the background.
#
#   & .\tests\3d\checks.ps1 -Out C:\...\3d-out
#
# Expect gltest's, wgltest's and d3d9test's "PASS" lines, each with the
# frames a second it drew. Times are the cycle counter's at -CycleMhz:
# the guest's own clock runs slow in QEMU, and QEMU hides the CPUID leaves
# that give the counter's rate (2688 MHz on the i7-12650H, which WHPX
# passes through).
param(
    [Parameter(Mandatory)][string]$Out,
    [string]$Account = "$PSScriptRoot\..\test-account.txt",
    [int]$CycleMhz = 2688
)
$root = (Resolve-Path "$PSScriptRoot\..\..").Path
$port = 18097
$steps = @(
    "export CYCLE_MHZ=$CycleMhz", '@wait 2',
    "for f in gltest wgltest.exe d3d9test.exe; do wget -q -O /tmp/`$f http://10.0.2.2:$port/`$f; done; chmod +x /tmp/gltest", '@wait 12',
    # gltest MODE SECONDS WIDTH HEIGHT INTERVAL CUBES
    '/tmp/gltest offscreen 10 640 480', '@wait 22',
    '/tmp/gltest offscreen 10 1280 720', '@wait 22',
    '/tmp/gltest offscreen 10 1280 720 0 400', '@wait 22',
    '/tmp/gltest window 15 640 480 0', '@wait 12', "@shot $Out\gl-640", '@wait 13',
    '/tmp/gltest window 10 640 480 1', '@wait 22',
    '/tmp/gltest window 15 1280 720 0 400', '@wait 13', "@shot $Out\gl-1280-400", '@wait 12',
    # Wine's desktop started first, as a busy computer can keep a
    # program's first window waiting past Wine's ten seconds. Nothing is
    # typed while Wine's windows are up (WINEDLLOVERRIDES keeps Mono's
    # installer from asking).
    'export WINEDLLOVERRIDES="mscoree,mshtml="', '@wait 3',
    'wineserver -p; wine cmd /c echo Wine is up', '@wait 75',
    'for a in "wgltest 15 656 519 0 1" "wgltest 15 656 519 0 400" "d3d9test 15 656 519 0 1" "d3d9test 15 656 519 0 400"; do set -- $a; wine /tmp/$1.exe $2 $3 $4 $5 $6; done; echo wine-done',
    '@wait 50', "@shot $Out\wine-50", '@wait 50', "@shot $Out\wine-100", '@wait 50', "@shot $Out\wine-150",
    '@wait 50', "@shot $Out\wine-200", '@wait 50', "@shot $Out\wine-250", '@wait 60', "@shot $Out\wine-310", '@wait 90')

New-Item -ItemType Directory -Force $Out | Out-Null
$pw = ((Get-Content $Account) | Where-Object { $_ -like 'password=*' }) -replace '^password=', ''
$all = @('@wait 50', $pw, '@wait 25', 'sh', '@wait 10', 'echo ==== start', '@wait 2') + $steps + @('echo ==== done', '@wait 3')
$targetDir = "$root\target"
if (Get-NetTCPConnection -LocalPort $port -State Listen -ErrorAction SilentlyContinue) { "port $port is taken"; return }
$python = (Get-Command python).Source
$server = Start-Process $python -ArgumentList '-I', '-m', 'http.server', $port, '--bind', '127.0.0.1', '--directory', "$PSScriptRoot\out" -PassThru -WindowStyle Hidden
Start-Sleep -Seconds 2
try {
    Push-Location $root
    for ($try = 0; $try -lt 40; $try++) {
        # At most two Genesis VMs on the machine.
        while ((Get-CimInstance Win32_Process -Filter "Name like 'qemu-system%'" | Where-Object { $_.CommandLine -like '*ich9-intel-hda*' }).Count -ge 2) { Start-Sleep -Seconds 60 }
        Remove-Item "$targetDir\serial.log" -ErrorAction SilentlyContinue
        $others = @(Get-CimInstance Win32_Process -Filter "Name like 'qemu-system%'" | Where-Object { $_.CommandLine -like '*ich9-intel-hda*' }).Count
        "other Genesis VMs at the start: $others" | Out-File -Encoding utf8 "$Out\host.txt"
        Remove-Item "$Out\host-load.csv" -ErrorAction SilentlyContinue
        $sampler = Start-Process typeperf -ArgumentList '"\Processor(_Total)\% Processor Time"', '-si', '5', '-sc', '400', '-o', "`"$Out\host-load.csv`"" -PassThru -WindowStyle Hidden
        & .\run.ps1 -Release -Headless -TimeoutSeconds 400 -Memory 2G -Type $all | Out-Null
        Stop-Process -Id $sampler.Id -ErrorAction SilentlyContinue
        if (Test-Path "$targetDir\serial.log") { break }
        Start-Sleep -Seconds 20
    }
} finally {
    Pop-Location
    Stop-Process -Id $server.Id -ErrorAction SilentlyContinue
}
if (-not (Test-Path "$targetDir\serial.log")) { 'QEMU did not run'; return }
$log = Get-Content "$targetDir\serial.log"
$from = ($log | Select-String -Pattern '==== start' | Select-Object -First 1).LineNumber
$log | Select-Object -Skip ([Math]::Max(0, $from - 1)) | ForEach-Object { $_.Substring(0, [Math]::Min(400, $_.Length)) } | Out-File -Encoding utf8 "$Out\log.txt"
Remove-Item "$targetDir\serial.log" -ErrorAction SilentlyContinue
Get-Content "$Out\log.txt" | Select-String -Pattern 'PASS|FAIL|llvmpipe|adapter|panic|EXCEPTION' | ForEach-Object { $_.Line }
