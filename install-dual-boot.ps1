# Installs Genesis next to Windows, on this PC's own drive, as a second
# entry in its boot menu (Windows stays the default). Run PowerShell as
# administrator:
#   .\install-dual-boot.ps1              install, or update to this build
#   .\install-dual-boot.ps1 -Uninstall   take it out again
#
# What it changes: it copies Genesis (about 3 MB) into the EFI system
# partition, in its own folders (\genesis and \EFI\Genesis; Windows' files
# are left alone), and adds a "Genesis OS" boot entry with bcdedit. Read
# docs\real-hardware.md first, and have your BitLocker recovery key to hand.
param([switch]$Uninstall)

$ErrorActionPreference = 'Stop'
$identity = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $identity.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'This changes how the PC starts, so it needs an administrator PowerShell (right-click PowerShell, "Run as administrator").'
}
$loaderPath = '\EFI\Genesis\BOOTX64.EFI'

# Things that can stop Genesis starting, or make Windows ask for its recovery key.
try { $secureBoot = Confirm-SecureBootUEFI } catch { $secureBoot = $null }
if ($secureBoot -and -not $Uninstall) {
    Write-Host 'Secure Boot is on. Genesis won''t start until you turn it off in the firmware setup (F10 on HP laptops).' -ForegroundColor Yellow
}
try { $bitlocker = (Get-BitLockerVolume -MountPoint $env:SystemDrive -ErrorAction Stop).ProtectionStatus } catch { $bitlocker = $null }
if ("$bitlocker" -eq 'On') {
    Write-Host 'BitLocker protects this drive. Changing how the PC starts can make Windows ask for the recovery key at the next start.' -ForegroundColor Yellow
    Write-Host 'Make sure you have it (aka.ms/myrecoverykey), or pause BitLocker first with:  Suspend-BitLocker -MountPoint C: -RebootCount 1' -ForegroundColor Yellow
}

if (-not $Uninstall) {
    & "$PSScriptRoot\run.ps1" -Release -BuildOnly
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
}
$targetDir = if ($PSScriptRoot.Length -gt 100) { "$env:LOCALAPPDATA\genesis-os\target" } else { "$PSScriptRoot\target" }
$esp = "$targetDir\esp"

# The boot entries that start Genesis.
function Find-GenesisEntries {
    $blocks = ((bcdedit /enum all) -join "`n") -split "`n\s*`n"
    $blocks | Where-Object { $_ -match [regex]::Escape($loaderPath) } | ForEach-Object { [regex]::Match($_, '\{[0-9a-fA-F-]{36}\}').Value } | Where-Object { $_ }
}

Write-Host ''
if ($Uninstall) {
    Write-Host 'This takes Genesis out of the EFI system partition and the boot menu.'
} else {
    Write-Host 'This copies Genesis into the EFI system partition (in \genesis and \EFI\Genesis) and adds "Genesis OS" to the boot menu.'
}
if ((Read-Host 'Type yes to go ahead') -ne 'yes') { Write-Host 'Nothing was changed.'; return }

# Give the EFI system partition a drive letter for a moment.
$letter = [char[]]([int][char]'Z'..[int][char]'P') | Where-Object { -not (Test-Path "$($_):\") } | Select-Object -First 1
if (-not $letter) { throw 'There''s no free drive letter to open the EFI system partition with.' }
mountvol "$($letter):" /S
if ($LASTEXITCODE) { throw 'Couldn''t open the EFI system partition (is this PC starting in UEFI mode?).' }
try {
    $root = "$($letter):"
    if (-not (Test-Path "$root\EFI\Microsoft\Boot\bootmgfw.efi")) { throw "$root doesn't look like Windows' EFI system partition, so nothing was changed." }
    if ($Uninstall) {
        Remove-Item "$root\genesis", "$root\EFI\Genesis" -Recurse -Force -ErrorAction SilentlyContinue
        foreach ($entry in Find-GenesisEntries) { bcdedit /delete $entry | Out-Null }
        Write-Host 'Genesis is gone from the EFI system partition and the boot menu.' -ForegroundColor Green
        return
    }
    $free = ([IO.DriveInfo]::new("$root\")).AvailableFreeSpace
    if ($free -lt 10MB) { throw ("The EFI system partition has only {0:n1} MB free; Genesis needs about 3 MB and some to spare." -f ($free / 1MB)) }
    New-Item -ItemType Directory -Force "$root\EFI\Genesis" | Out-Null
    Copy-Item "$esp\EFI\BOOT\BOOTX64.EFI" "$root$loaderPath" -Force
    Copy-Item "$esp\genesis" "$root\" -Recurse -Force

    $existing = @(Find-GenesisEntries)
    if ($existing.Count -gt 0) {
        Write-Host "Updated Genesis; its boot entry is already there ($($existing[0]))." -ForegroundColor Green
        return
    }
    $copied = bcdedit /copy '{bootmgr}' /d 'Genesis OS'
    $entry = [regex]::Match("$copied", '\{[0-9a-fA-F-]{36}\}').Value
    if (-not $entry) { throw "bcdedit didn't make the entry: $copied" }
    bcdedit /set $entry path $loaderPath | Out-Null
    bcdedit /set '{fwbootmgr}' displayorder $entry /addlast | Out-Null
    Write-Host "Genesis is installed, as boot entry $entry." -ForegroundColor Green
    Write-Host 'Windows still starts by default. To start Genesis, open the boot menu at power-on (F9 on HP laptops) and choose Genesis OS.'
    Write-Host 'To keep your account and files, give Genesis a partition of its own labelled GENESIS: see docs\real-hardware.md.'
} finally {
    mountvol "$($letter):" /D
}