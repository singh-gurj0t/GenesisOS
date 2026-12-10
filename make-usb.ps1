# Puts Genesis on a USB stick, to start a real PC from.
#   .\make-usb.ps1 -Drive E:
#   .\make-usb.ps1 -Drive E: -Resolution 1920x1080
#
# The stick must already be formatted FAT32 (PCs start from FAT32). Nothing
# on it is erased: Genesis adds an EFI\BOOT\BOOTX64.EFI file (replacing one
# already there) and a genesis folder. If you let it name the stick GENESIS,
# Genesis also keeps your account, settings and files on it.
#
# Then, on the PC: turn Secure Boot off in its firmware setup (Genesis's
# bootloader isn't signed), and pick the stick from its boot menu. On HP
# laptops, F10 at power-on opens the setup and F9 the boot menu. See
# docs\real-hardware.md first.
param(
    [Parameter(Mandatory)] [string]$Drive,
    [string]$Resolution = 'auto'
)

$ErrorActionPreference = 'Stop'
$letter = $Drive.TrimEnd(':', '\').ToUpper()
if ($letter.Length -ne 1) { throw "-Drive should be a drive letter, such as E:" }

$volume = Get-Volume -DriveLetter $letter -ErrorAction SilentlyContinue
if (-not $volume) { throw "There's no drive $letter`:." }
if ($PSScriptRoot.ToUpper().StartsWith("$letter`:")) { throw "$letter`: is the drive this project is on; pick the USB stick's letter." }
$disk = Get-Partition -DriveLetter $letter -ErrorAction SilentlyContinue | Get-Disk -ErrorAction SilentlyContinue
if (-not $disk) { throw "Windows doesn't show $letter`: as a partition on a disk, so this can't check it's a USB drive. If it's your USB stick and you've just formatted it, check its letter in File Explorer (it may have changed), or unplug it and plug it back in." }
if ($disk.BusType -ne 'USB') { throw "$letter`: isn't a USB drive (it's on $($disk.BusType)). To keep your other drives safe, only USB drives are allowed." }
if ($volume.FileSystemType -ne 'FAT32') { throw "$letter`: is $($volume.FileSystemType), but a PC can only start from FAT32. Format it as FAT32 first (this erases it), then run this again." }
if ($letter -eq $env:SystemDrive.TrimEnd(':')) { throw "$letter`: is the drive Windows runs from." }

& "$PSScriptRoot\run.ps1" -Release -BuildOnly -Resolution $Resolution
if ($LASTEXITCODE) { exit $LASTEXITCODE }
$targetDir = if ($PSScriptRoot.Length -gt 100) { "$env:LOCALAPPDATA\genesis-os\target" } else { "$PSScriptRoot\target" }
$esp = "$targetDir\esp"

$name = if ($volume.FileSystemLabel) { "'$($volume.FileSystemLabel)'" } else { '(no name)' }
Write-Host ""
Write-Host ("Drive {0}: {1}, {2:n1} GB, FAT32, {3} {4}" -f $letter, $name, ($volume.Size / 1GB), $disk.FriendlyName, $disk.BusType)
Write-Host "Genesis will add EFI\BOOT\BOOTX64.EFI and a genesis folder (about 3 MB)."
if (Test-Path "$letter`:\EFI\BOOT\BOOTX64.EFI") {
    Write-Host "This stick already starts something else (EFI\BOOT\BOOTX64.EFI): that file will be replaced." -ForegroundColor Yellow
}
$answer = Read-Host "Type yes to go ahead"
if ($answer -ne 'yes') { Write-Host 'Nothing was changed.'; return }

New-Item -ItemType Directory -Force "$letter`:\EFI\BOOT" | Out-Null
Copy-Item "$esp\EFI\BOOT\BOOTX64.EFI" "$letter`:\EFI\BOOT\BOOTX64.EFI" -Force
Copy-Item "$esp\genesis" "$letter`:\" -Recurse -Force

# Named GENESIS, the stick also becomes Genesis's /data: your account,
# settings and files live on it (Genesis's own files stay protected).
if ($volume.FileSystemLabel -ne 'GENESIS') {
    Write-Host ""
    Write-Host "Genesis can keep your account, settings and files on this stick if it's named GENESIS."
    if ((Read-Host "Rename the stick GENESIS? Type yes, or press Enter to leave its name") -eq 'yes') {
        Set-Volume -DriveLetter $letter -NewFileSystemLabel 'GENESIS'
        Write-Host "The stick is now called GENESIS."
    }
}
Write-Host ""
Write-Host "Genesis is on $letter`:. To start it:" -ForegroundColor Green
Write-Host "  1. Have your BitLocker recovery key to hand (aka.ms/myrecoverykey): turning Secure Boot off can make Windows ask for it."
Write-Host "  2. In the PC's firmware setup (F10 on HP), turn Secure Boot off."
Write-Host "  3. Restart with the stick in, open the boot menu (F9 on HP) and choose the USB stick."