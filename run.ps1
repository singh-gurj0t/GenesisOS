# Builds Genesis OS and boots it in QEMU.
#   .\run.ps1              build, then boot full screen, sized like your display
#   .\run.ps1 -Windowed    same, in a window
#   .\run.ps1 -Resolution 1280x800
#                          use another screen size (the closest mode of that shape)
#   .\run.ps1 -Release     an optimized build
#   .\run.ps1 -Headless    no window: boot, save serial.log and screen.png, quit
#   .\run.ps1 -Headless -Type help,uptime
#                          same, but type these commands into the OS first
#   .\run.ps1 -FreshDisk   start over with a blank data disk
#   .\run.ps1 -Nvme        also attach target\nvme.img as an NVMe drive, as a
#                          laptop has
#   .\run.ps1 -Usb         also a USB controller, with a USB keyboard and
#                          mouse (which then get the typing and the pointer)
#   .\run.ps1 -Laptop      a PC like a laptop started from a USB stick: boots
#                          from a USB drive, with an NVMe drive, a USB keyboard
#                          and mouse, and no SATA disks
#   .\run.ps1 -Hub         plug the USB keyboard and mouse (and, with -Laptop,
#                          the stick) into a USB hub instead of the PC
#   .\run.ps1 -Cpus 16     give the virtual PC 16 processor cores (4 normally)
#   .\run.ps1 -Memory 2G   give it 2 GiB of memory (512 MiB normally; Wine wants more)
#   .\run.ps1 -Headless -TestDisk test-data-2.img
#                          a headless run's data disk by another name in
#                          target (test-data.img normally): two test runs
#                          at once, each on its own disk
#   .\run.ps1 -CpuFeatures '+sha-ni,+ssse3,+sse4.1'
#                          give its processor more features than the plain
#                          64-bit one (here, SHA instructions, which password
#                          hashing uses when it finds them)
#   .\run.ps1 -Laptop -Stick stick.img
#                          the same, starting from a USB stick image (in
#                          target\) instead of this build's boot files
#   .\run.ps1 -BuildOnly   just build, and put the boot files in target\esp
#                          (for make-usb.ps1 and install-dual-boot.ps1)
#   .\run.ps1 -Tether      no network card: the connection comes from a USB
#                          network device instead, as from a phone sharing its
#                          connection over USB (RNDIS)
#   .\run.ps1 -Tether -Cable
#                          both: the network card, and the phone kept in
#                          reserve for when the cable is out
#   .\run.ps1 -Software    emulate the processor in software (slow), instead
#                          of running on the real one through Windows'
#                          hypervisor
param(
    [switch]$Release,
    [switch]$Headless,
    [string[]]$Type = @(),
    [int]$TimeoutSeconds = 60,
    [switch]$FreshDisk,
    [string]$Resolution = 'auto',
    [switch]$Windowed,
    [switch]$Software,
    [switch]$Nvme,
    [switch]$Usb,
    [switch]$Laptop,
    [switch]$Hub,
    [switch]$Tether,
    [switch]$Cable,
    [switch]$BuildOnly,
    # Changes one program after signing, to see the bootloader notice.
    [switch]$TamperTest,
    [int]$Cpus = 4,
    [ValidatePattern('^[0-9]+[MG]$')][string]$Memory = '512M',
    [ValidatePattern('^test-data[A-Za-z0-9_-]*\.img$')][string]$TestDisk = 'test-data.img',
    [string]$CpuFeatures = '',
    [string]$Stick = ''
)
if ($Laptop) { $Nvme = $true; $Usb = $true }
if ($Hub -or $Tether) { $Usb = $true }

$ErrorActionPreference = 'Stop'

# By default Genesis takes the shape and size of your display: its real
# resolution, before Windows display scaling (but no bigger than 2560x1600,
# which keeps QEMU quick).
if ($Resolution -eq 'auto') {
    $screen = Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue |
        Where-Object { $_.CurrentHorizontalResolution -and $_.CurrentVerticalResolution } |
        Sort-Object CurrentHorizontalResolution -Descending | Select-Object -First 1
    $width, $height = if ($screen) { $screen.CurrentHorizontalResolution, $screen.CurrentVerticalResolution } else { 1920, 1080 }
    $shrink = [Math]::Max(1.0, [Math]::Max($width / 2560, $height / 1600))
    $Resolution = '{0}x{1}' -f [int]($width / $shrink), [int]($height / $shrink)
}
if ($Resolution -notmatch '^(\d+)x(\d+)$') { throw "-Resolution should look like 1920x1080, not '$Resolution'." }
# QEMU's graphics card only manages widths in multiples of 8 (asked for
# 1366, it draws 1360 while the firmware still reports 1366, which slants
# the picture), so ask for no more than that; the bootloader then picks the
# closest mode of the same shape.
$Resolution = '{0}x{1}' -f ([int]$Matches[1] - [int]$Matches[1] % 8), [int]$Matches[2]
$env:Path = "$env:USERPROFILE\.cargo\bin;" + $env:Path
$qemuDir = 'C:\Program Files\qemu'

# Windows build tools fail on paths over 260 characters, so a deep project
# folder builds somewhere short instead.
$targetDir = if ($PSScriptRoot.Length -gt 100) { "$env:LOCALAPPDATA\genesis-os\target" } else { "$PSScriptRoot\target" }
$env:CARGO_TARGET_DIR = $targetDir

$profileArgs = @(if ($Release) { '--release' })
Push-Location $PSScriptRoot
try {
    cargo build -p genesis-boot --target x86_64-unknown-uefi @profileArgs
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    # The kernel runs on bare metal without SSE, so it never has vector
    # registers of its own to save.
    cargo build -p genesis-kernel --target x86_64-unknown-none @profileArgs
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    # Programs (everything in programs\) use the processor's floating point
    # and vector registers, which the kernel keeps for each thread: they're
    # built for a target that has them (see .cargo\config.toml).
    $programs = Get-ChildItem "$PSScriptRoot\programs" -Directory | ForEach-Object { '-p'; $_.Name }
    cargo build @programs --target x86_64-unknown-linux-gnu @profileArgs
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} finally {
    Pop-Location
}

# The boot drive: the firmware starts EFI\BOOT\BOOTX64.EFI (our bootloader),
# which loads genesis\kernel.elf. QEMU turns this folder into a FAT drive.
$profileDir = if ($Release) { 'release' } else { 'debug' }
$esp = "$targetDir\esp"
Remove-Item -Recurse -Force $esp -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force "$esp\EFI\BOOT", "$esp\genesis\programs" | Out-Null
Copy-Item "$targetDir\x86_64-unknown-uefi\$profileDir\genesis-boot.efi" "$esp\EFI\BOOT\BOOTX64.EFI"
# A development build's files are mostly debug information (a debug
# Browser is 76 MB, 5 MB of it the program itself). The copies on the boot
# drive leave it out, so the bootloader reads and checks far less at
# startup; the whole files stay in target\ for reading crash addresses.
# (With the toolchain's objcopy; without it, the files go as they are.)
$host_triple = ((rustc -vV) -match '^host: ' -replace '^host: ', '')
$objcopy = Join-Path (rustc --print sysroot) "lib\rustlib\$host_triple\bin\rust-objcopy.exe"
function Copy-Elf($from, $to) {
    if (-not $Release -and (Test-Path $objcopy)) {
        & $objcopy --strip-debug $from $to
        if ($LASTEXITCODE -eq 0) { return }
    }
    Copy-Item $from $to
}
Copy-Elf "$targetDir\x86_64-unknown-none\$profileDir\genesis-kernel" "$esp\genesis\kernel.elf"
foreach ($program in Get-ChildItem "$PSScriptRoot\programs" -Directory) {
    Copy-Elf "$targetDir\x86_64-unknown-linux-gnu\$profileDir\$($program.Name)" "$esp\genesis\programs\$($program.Name).elf"
}
# Pictures for the desktop: the wallpapers and app icons (see assets\README.md).
# (Their contents go into the folder, so a folder left over can't end up
# holding a second copy inside it.)
New-Item -ItemType Directory -Force "$esp\genesis\assets" | Out-Null
Copy-Item "$PSScriptRoot\assets\*" "$esp\genesis\assets\" -Recurse -Force
# Fonts, with their licences (see fonts\README.md): programs read them
# from genesis\fonts.
New-Item -ItemType Directory -Force "$esp\genesis\fonts" | Out-Null
Copy-Item "$PSScriptRoot\fonts\noto\*" "$esp\genesis\fonts\" -Force
# Intel Wi-Fi firmware, when it's been downloaded (see firmware\README.md):
# the `wifi` command reads it. It isn't signed with Genesis's key: the card
# checks Intel's signature on it itself.
if (Test-Path "$PSScriptRoot\firmware\iwlwifi") {
    New-Item -ItemType Directory -Force "$esp\genesis\firmware" | Out-Null
    Copy-Item "$PSScriptRoot\firmware\iwlwifi\*" "$esp\genesis\firmware\"
}
# The same for Intel's Bluetooth firmware (`bluetooth start` reads it).
if (Test-Path "$PSScriptRoot\firmware\ibt") {
    New-Item -ItemType Directory -Force "$esp\genesis\firmware" | Out-Null
    Copy-Item "$PSScriptRoot\firmware\ibt\*" "$esp\genesis\firmware\"
}
# The screen size the bootloader aims for.
[System.IO.File]::WriteAllText("$esp\genesis\display.txt", $Resolution)
# Signed for Secure Boot, where this PC has Genesis's key (made by
# tools\secureboot\make-key.ps1; see docs\secure-boot.md): the bootloader,
# and the list of the kernel's and programs' hashes that it checks. The
# certificate goes alongside, for enrolling from the drive.
$signingKey = "$env:USERPROFILE\.genesis\secure-boot\genesis-secure-boot.key.der"
$certificate = "$PSScriptRoot\secureboot\genesis-secure-boot.cer"
if ((Test-Path $signingKey) -and (Test-Path $certificate)) {
    $toolDir = "$env:LOCALAPPDATA\genesis-os\secureboot-tool"
    $previousTarget = $env:CARGO_TARGET_DIR
    $env:CARGO_TARGET_DIR = $toolDir
    cargo build -q --release --manifest-path "$PSScriptRoot\tools\secureboot\Cargo.toml"
    $built = $LASTEXITCODE
    $env:CARGO_TARGET_DIR = $previousTarget
    if ($built -ne 0) { exit $built }
    $sign = "$toolDir\release\genesis-sign.exe"
    & $sign efi $signingKey $certificate "$esp\EFI\BOOT\BOOTX64.EFI" "$esp\EFI\BOOT\BOOTX64.signed" | Out-Null
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    Move-Item -Force "$esp\EFI\BOOT\BOOTX64.signed" "$esp\EFI\BOOT\BOOTX64.EFI"
    & $sign files $signingKey "$esp\genesis" | Out-Null
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    Copy-Item $certificate "$esp\genesis-secure-boot.cer"
    if ($TamperTest) {
        Add-Content -Path "$esp\genesis\programs\hello.elf" -Value 'tampered' -Encoding Ascii
    }
}
if ($BuildOnly) {
    Write-Host "Boot files ready in $esp (screen $Resolution)"
    return
}

# UEFI firmware for the virtual PC. Its settings file (which remembers the
# boot order) must be a writable copy; the laptop-like PC has its own, so
# its boot order (the USB stick) never sticks to the usual one.
New-Item -ItemType Directory -Force "$targetDir\firmware" | Out-Null
Copy-Item "$qemuDir\share\edk2-x86_64-code.fd" "$targetDir\firmware\code.fd"
# Each layout keeps its own firmware settings, so the boot entries one
# remembers don't send another to the wrong drive.
$varsName = if ($Laptop -and $Hub) { 'vars-hub.fd' } elseif ($Laptop) { 'vars-laptop.fd' } else { 'vars.fd' }
if (-not (Test-Path "$targetDir\firmware\$varsName")) {
    Copy-Item "$qemuDir\share\edk2-i386-vars.fd" "$targetDir\firmware\$varsName"
}

# A second disk for the OS's own files. It keeps its contents between runs.
# Headless (test) runs get a disk of their own, so tests never touch your
# account or files.
$dataName = if ($Headless) { $TestDisk } else { 'data.img' }
$dataDisk = "$targetDir\$dataName"
if ($FreshDisk -or -not (Test-Path $dataDisk)) {
    $file = [System.IO.File]::Create($dataDisk)
    # (The test disk is bigger: Linux programs as big as Wine go on it.)
    $file.SetLength($(if ($Headless) { 4GB } else { 128MB }))
    $file.Close()
}

# Relative paths from here on: QEMU mis-parses drive letters and spaces in some options.
Push-Location $targetDir
try {
    # Run Genesis on the real processor through the Windows Hypervisor
    # Platform when it's there, many times faster than emulating one; QEMU
    # falls back to emulating it if not.
    $accelerators = if ($Software) { @('-accel', 'tcg') } else { @('-accel', 'whpx,kernel-irqchip=off', '-accel', 'tcg') }
    # (invtsc: its cycle counter is as steady as the PC's, which Genesis
    # counts the time by. An emulated one isn't.)
    $cpu = 'qemu64,-svm' + $(if ($Software) { '' } else { ',+invtsc' }) + $(if ($CpuFeatures) { ",$CpuFeatures" } else { '' })
    $qemuArgs = $accelerators + @(
        '-machine', 'q35', '-cpu', $cpu, '-m', $Memory, '-smp', "$Cpus", '-rtc', 'base=localtime',
        # Networking: an Intel e1000 card behind QEMU's built-in router
        # (10.0.2.2), which shares your PC's connection.
        # (-Tether: none, the connection comes over USB instead.)
        '-nic', $(if ($Tether -and -not $Cable) { 'none' } else { 'user,model=e1000' }),
        # Sound: an Intel HD Audio controller with a speaker codec. Played
        # through Windows, or recorded to audio.wav in headless runs (at
        # 48 kHz, the card's own rate, so the recording holds exactly what
        # Genesis played rather than QEMU's resampling of it).
        '-audiodev', $(if ($Headless) { 'wav,id=snd0,path=audio.wav,out.frequency=48000' } else { 'dsound,id=snd0' }),
        '-device', 'ich9-intel-hda', '-device', $(if ($Headless) { 'hda-output,audiodev=snd0' } else { 'hda-micro,audiodev=snd0' }),
        '-drive', 'if=pflash,format=raw,readonly=on,file=firmware/code.fd',
        '-drive', "if=pflash,format=raw,file=firmware/$varsName"
    )
    # With -Hub, USB devices go into ports of a hub on the controller's first port.
    $usbPort = @{}
    # (QEMU's firmware can't follow a boot order to a stick behind a hub,
    # so then it finds the stick by itself.)
    if ($Hub) { $usbPort = @{ kbd = ',port=1.1'; mouse = ',port=1.2'; stick = ',port=1.3' } }
    $bootIndex = if ($Hub) { '' } else { ',bootindex=0' }
    if ($Usb) {
        # (With MSI, as Intel's controllers interrupt; QEMU's own way is MSI-X
        # only, which Genesis doesn't use.)
        $qemuArgs += '-device', 'qemu-xhci,id=xhci,p2=8,p3=8,msi=on'
        if ($Hub) { $qemuArgs += '-device', 'usb-hub,bus=xhci.0,port=1' }
        $qemuArgs += '-device', "usb-kbd,bus=xhci.0$($usbPort.kbd)", '-device', "usb-mouse,bus=xhci.0$($usbPort.mouse)"
        # A phone sharing its connection: a USB network device (QEMU's
        # speaks RNDIS) behind the same built-in router.
        if ($Tether) { $qemuArgs += '-netdev', 'user,id=phone', '-device', 'usb-net,netdev=phone,bus=xhci.0' }
    }
    if ($Laptop) {
        # The boot files on a USB stick, and no SATA disks.
        $stickFile = if ($Stick) { $Stick } else { 'fat:rw:esp' }
        $qemuArgs += '-drive', "if=none,id=stick,format=raw,file=$stickFile", '-device', "usb-storage,bus=xhci.0,drive=stick$bootIndex$($usbPort.stick)"
    } else {
        $qemuArgs += '-drive', 'format=raw,file=fat:rw:esp', '-drive', "format=raw,file=$dataName"
    }
    if ($Nvme) {
        if (-not (Test-Path nvme.img)) {
            $file = [System.IO.File]::Create("$targetDir\nvme.img")
            $file.SetLength(64MB)
            $file.Close()
        }
        $qemuArgs += '-drive', 'if=none,id=nvm,format=raw,file=nvme.img', '-device', 'nvme,serial=GENESIS01,drive=nvm'
    }

    if (-not $Headless) {
        # QEMU's SDL window scales the picture on the graphics card. (Its GTK
        # window scales in software, on every refresh of the screen, which
        # starves the virtual PC: Genesis then takes most of a minute to
        # start, and lags.) Windows display scaling is kept out of the way
        # (for this QEMU only, through a compatibility setting in its
        # environment), so on a screen the OS's size it shows pixel for pixel.
        Write-Host "Screen: $Resolution"
        $display = @('-display', 'sdl') + $(if ($Windowed) { @() } else { @('-full-screen') })
        $savedLayer = $env:__COMPAT_LAYER
        $env:__COMPAT_LAYER = 'HighDpiAware'
        try {
            Write-Host 'Click inside to use the mouse. Ctrl+Alt+G lets go of it; Ctrl+Alt+F switches full screen.'
            & "$qemuDir\qemu-system-x86_64.exe" @qemuArgs @display -serial stdio
        } finally {
            $env:__COMPAT_LAYER = $savedLayer
        }
        return
    }

    Remove-Item serial.log, screen.png, audio.wav, monitor.log, until.log -ErrorAction SilentlyContinue
    # -no-reboot makes QEMU exit when the OS restarts, so `reboot` ends the run.
    # QEMU's monitor, for typing and screenshots: port 55555, or the next free
    # one while another run (from another worktree, say) has it.
    $monitorPort = 55555
    while (Get-NetTCPConnection -LocalPort $monitorPort -ErrorAction SilentlyContinue) { $monitorPort++ }
    $qemuArgs += '-display', 'none', '-no-reboot', '-serial', 'file:serial.log', '-monitor', "tcp:127.0.0.1:$monitorPort,server=on,wait=off"
    $qemu = Start-Process "$qemuDir\qemu-system-x86_64.exe" -ArgumentList $qemuArgs -PassThru -NoNewWindow

    # Wait for the shell prompt (or a crash), type the commands, then take a
    # screenshot and shut down.
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    # (Case matters: the boot log mentions "CPU exception handlers".)
    $booted = { (Test-Path serial.log) -and (Select-String -Path serial.log -Pattern 'genesis:/|KERNEL PANIC|CPU EXCEPTION:' -CaseSensitive -Quiet) }
    while ((Get-Date) -lt $deadline -and -not $qemu.HasExited -and -not (& $booted)) {
        Start-Sleep -Milliseconds 500
    }
    if ($qemu.HasExited) {
        Write-Host "QEMU exited early with code $($qemu.ExitCode)"
    } else {
        Start-Sleep -Milliseconds 500
        $monitor = [System.Net.Sockets.TcpClient]::new('127.0.0.1', $monitorPort)
        $writer = [System.IO.StreamWriter]::new($monitor.GetStream())
        $writer.NewLine = "`n"
        $writer.AutoFlush = $true

        # QEMU names keys rather than characters. A backspace character ("`b") presses Backspace.
        $keyNames = @{ ' ' = 'spc'; '-' = 'minus'; '=' = 'equal'; '.' = 'dot'; ',' = 'comma'; '/' = 'slash'; ';' = 'semicolon'; "'" = 'apostrophe'; "`b" = 'backspace';
                      '&' = 'shift-7'; '!' = 'shift-1'; '+' = 'shift-equal'; '*' = 'shift-8'; '%' = 'shift-5'; '?' = 'shift-slash'; ':' = 'shift-semicolon'; '_' = 'shift-minus';
                      '(' = 'shift-9'; ')' = 'shift-0'; '[' = 'bracket_left'; ']' = 'bracket_right'; '{' = 'shift-bracket_left'; '}' = 'shift-bracket_right';
                      '<' = 'shift-comma'; '>' = 'shift-dot'; '"' = 'shift-apostrophe'; '`' = 'grave_accent'; '~' = 'shift-grave_accent'; '$' = 'shift-4';
                      '|' = 'shift-backslash'; '\' = 'backslash'; '#' = 'shift-3'; '@' = 'shift-2'; '^' = 'shift-6' }
        # The OS may turn the computer off or restart before the end, which
        # closes QEMU and its monitor.
        try {
        foreach ($command in $Type) {
            # Special steps: @move dx dy, @wheel n, @click, @rightclick, @down, @up,
            # @key name (as QEMU names keys, e.g. pgup, alt-tab), @hold name ms
            # (the key held down that long), @shot name, @wait seconds,
            # @until seconds text (until the serial log has a line with that text,
            # a regular expression, or that long: then until.log says so),
            if ($command.StartsWith('@')) {
                switch -Regex ($command) {
                    '^@move (-?\d+) (-?\d+)$' {
                        # A PS/2 packet carries at most 127 pixels each way, and QEMU
                        # holds back the rest until the next mouse event, so send
                        # big moves in small steps.
                        $dx, $dy = [int]$Matches[1], [int]$Matches[2]
                        while ($dx -ne 0 -or $dy -ne 0) {
                            $stepX = [Math]::Max(-120, [Math]::Min(120, $dx))
                            $stepY = [Math]::Max(-120, [Math]::Min(120, $dy))
                            $writer.WriteLine("mouse_move $stepX $stepY")
                            Start-Sleep -Milliseconds 30
                            $dx -= $stepX
                            $dy -= $stepY
                        }
                    }
                    '^@wheel (.+)$' { $writer.WriteLine("mouse_move 0 0 $($Matches[1])") }
                    '^@key (.+)$' { $writer.WriteLine("sendkey $($Matches[1])") }
                    '^@hold (\S+) (\d+)$' { $writer.WriteLine("sendkey $($Matches[1]) $($Matches[2])"); Start-Sleep -Milliseconds ([int]$Matches[2]) }
                    '^@click$' { $writer.WriteLine('mouse_button 1'); Start-Sleep -Milliseconds 200; $writer.WriteLine('mouse_button 0') }
                    '^@rightclick$' { $writer.WriteLine('mouse_button 2'); Start-Sleep -Milliseconds 200; $writer.WriteLine('mouse_button 0') }
                    '^@doubleclick$' {
                        foreach ($i in 1, 2) { $writer.WriteLine('mouse_button 1'); Start-Sleep -Milliseconds 60; $writer.WriteLine('mouse_button 0'); Start-Sleep -Milliseconds 60 }
                    }
                    '^@down$' { $writer.WriteLine('mouse_button 1') }
                    '^@up$' { $writer.WriteLine('mouse_button 0') }
                    '^@shot (.+)$' { $writer.WriteLine("screendump $($Matches[1]).png -f png") }
                    '^@wait (\d+)$' { Start-Sleep -Seconds ([int]$Matches[1]) }
                    '^@until (\d+) (.+)$' {
                        $last = (Get-Date).AddSeconds([int]$Matches[1])
                        $text = $Matches[2]
                        $there = { (Test-Path serial.log) -and (Select-String -Path serial.log -Pattern $text -CaseSensitive -Quiet) }
                        while (-not (& $there) -and (Get-Date) -lt $last -and -not $qemu.HasExited) { Start-Sleep -Seconds 1 }
                        if (-not (& $there)) { Add-Content -Path until.log -Value "never came: $text" }
                    }
                    '^@monitor (.+)$' {
                        # A QEMU monitor command; its reply goes to monitor.log.
                        $stream = $monitor.GetStream()
                        while ($stream.DataAvailable) { [void]$stream.ReadByte() }
                        $writer.WriteLine($Matches[1])
                        Start-Sleep -Milliseconds 800
                        $reply = New-Object System.Text.StringBuilder
                        while ($stream.DataAvailable) { [void]$reply.Append([char]$stream.ReadByte()) }
                        Add-Content -Path monitor.log -Value "> $($Matches[1])`n$reply"
                    }
                }
                Start-Sleep -Milliseconds 700
                continue
            }
            foreach ($c in $command.ToCharArray()) {
                $key = if ($keyNames.ContainsKey([string]$c)) { $keyNames[[string]$c] }
                       elseif ([char]::IsUpper($c)) { "shift-$([char]::ToLower($c))" }
                       else { [string]$c }
                $writer.WriteLine("sendkey $key")
                Start-Sleep -Milliseconds 150
            }
            $writer.WriteLine('sendkey ret')
            Start-Sleep -Milliseconds 800
        }

        if (-not $qemu.HasExited) {
            $writer.WriteLine('screendump screen.png -f png')
            Start-Sleep -Seconds 1
            $writer.WriteLine('quit')
            Write-Host "Screenshot: $targetDir\screen.png"
        }
        } catch [System.Management.Automation.MethodInvocationException] {
            Write-Host 'QEMU closed: the OS turned the computer off or restarted.'
        }
        $qemu.WaitForExit(10000) | Out-Null
        $monitor.Dispose()
    }

    if (Test-Path serial.log) { Get-Content serial.log }
} finally {
    Pop-Location
}
