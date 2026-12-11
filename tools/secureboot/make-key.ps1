# Makes Genesis's Secure Boot signing key, once, with OpenSSL:
#
#   .\tools\secureboot\make-key.ps1
#
# - The private key goes in your user folder, outside the project
#   (%USERPROFILE%\.genesis\secure-boot), so copying or sharing the project
#   never shares it. Keep a copy somewhere safe: whoever has it can sign
#   programs your PC will trust once the certificate is enrolled.
# - The certificate (the public half) goes in the project, as
#   secureboot\genesis-secure-boot.cer: the bootloader is built to trust it,
#   and you enroll it in MokManager (see docs\secure-boot.md).
#
# It refuses to replace an existing key: an enrolled certificate only
# trusts its own key, so a new one means enrolling again. -Force replaces it.

param([switch]$Force)
$ErrorActionPreference = 'Stop'

$openssl = (Get-Command openssl -ErrorAction SilentlyContinue).Source
if (-not $openssl) { $openssl = 'C:\Program Files\Git\mingw64\bin\openssl.exe' }
if (-not (Test-Path $openssl)) { throw 'OpenSSL is needed (it comes with Git for Windows).' }

$private = Join-Path $env:USERPROFILE '.genesis\secure-boot'
$project = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$certificate = Join-Path $project 'secureboot\genesis-secure-boot.cer'
if ((Test-Path "$private\genesis-secure-boot.key.der") -and -not $Force) {
    Write-Host "There's a key already, in $private. Keep using it; -Force makes a new one (and the new certificate must be enrolled again)."
    exit 0
}
New-Item -ItemType Directory -Force $private, (Split-Path $certificate) | Out-Null

# (OpenSSL writes progress dots to stderr, which PowerShell 5.1 would take
# as failure: only its exit code counts.)
$ErrorActionPreference = 'Continue'

# RSA 2048 (what shim and firmware all accept), SHA-256, for code signing,
# valid 20 years (Secure Boot doesn't look at the dates, but tools do).
& $openssl req -x509 -newkey rsa:2048 -nodes -sha256 -days 7300 `
    -subj '/CN=Genesis OS Secure Boot signing key' `
    -addext 'keyUsage=critical,digitalSignature' -addext 'extendedKeyUsage=codeSigning' `
    -keyout "$private\genesis-secure-boot.key.pem" -out "$private\genesis-secure-boot.cer.pem" 2>&1 | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'OpenSSL could not make the key.' }
& $openssl pkey -in "$private\genesis-secure-boot.key.pem" -outform DER -out "$private\genesis-secure-boot.key.der"
if ($LASTEXITCODE -ne 0) { throw 'OpenSSL could not write the key.' }
& $openssl x509 -in "$private\genesis-secure-boot.cer.pem" -outform DER -out $certificate
if ($LASTEXITCODE -ne 0) { throw 'OpenSSL could not write the certificate.' }
Copy-Item $certificate "$private\genesis-secure-boot.cer"

Write-Host "Made Genesis's Secure Boot key."
Write-Host "  Private key (keep it safe, never share it): $private"
Write-Host "  Certificate (to enroll):                   $certificate"
