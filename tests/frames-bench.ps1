# Times the desktop's drawing in three everyday situations, with the
# terminal's `frames` command, and prints what it reported. Runs headless on
# target\test-data.img (never the real data disk); the test account's
# password is read from tests\test-account.txt.
#
#   .\tests\frames-bench.ps1
#
# 1. Sitting idle for ten seconds (the clock, the terminal's cursor).
# 2. The pointer passing along the shelf, then the launcher opening and
#    closing.
# 3. Dragging the terminal window across the screen.
# 4. Typing in the terminal while it fills the screen (with Task Manager
#    behind it).

$pw = (Get-Content "$PSScriptRoot\test-account.txt" | Where-Object { $_ -like 'password=*' }) -replace '^password=', ''
$steps = @('@wait 40', $pw, '@wait 25', 'frames', '@wait 10', 'frames')
# Along the shelf.
$steps += '@move -300 495'
for ($i = 0; $i -lt 12; $i++) { $steps += '@move 50 0'; $steps += '@wait 1' }
$steps += @('@key meta_l', '@wait 4', '@key esc', '@wait 4', 'frames')
# Drag the terminal by its title bar.
$steps += @('@move -860 -951', '@wait 1', '@down')
for ($i = 0; $i -lt 12; $i++) { $steps += '@move 30 15' }
$steps += @('@up', '@wait 3', 'frames', '@wait 3')
# Typing in the terminal, maximized.
$steps += @('@key meta_l-up', '@wait 6', 'frames', 'help', '@wait 2', 'help', '@wait 2', 'mem', '@wait 2', 'help', '@wait 2', 'frames', '@wait 3')

& "$PSScriptRoot\..\run.ps1" -Release -Headless -Resolution 1920x1080 -TimeoutSeconds 240 -Type $steps | Out-Null
$log = Get-Content "$PSScriptRoot\..\target\serial.log"
$start = ($log | Select-String -Pattern 'frames' -SimpleMatch | Select-Object -First 1).LineNumber
$log[($start - 1)..($log.Count - 1)] | Where-Object { $_ -notmatch '^genesis:' -or $_ -match 'frames' }
