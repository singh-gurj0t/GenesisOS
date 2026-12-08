# Exports the root certificates Genesis trusts for HTTPS: the ones in this
# Windows PC's "Third-Party Root Certification Authorities" store (the
# public roots of Microsoft's root program, not anything installed locally)
# that are valid now and approved for server authentication.
#
# Writes tls\roots\roots.der (the certificates, one after another) and
# tls\roots\roots.txt (their names). Windows fetches roots as it meets
# them, so running this again later can find more.
#
#   .\tools\export-roots.ps1

$ErrorActionPreference = 'Stop'
$serverAuthentication = '1.3.6.1.5.5.7.3.1'
$now = Get-Date
$roots = Get-ChildItem Cert:\LocalMachine\AuthRoot |
    Where-Object { $_.NotAfter -gt $now -and $_.NotBefore -lt $now } |
    Where-Object { $_.EnhancedKeyUsageList.ObjectId -contains $serverAuthentication } |
    Sort-Object { $_.GetNameInfo('SimpleName', $false) }

$folder = Join-Path $PSScriptRoot '..\tls\roots'
New-Item -ItemType Directory -Force $folder | Out-Null
$stream = [IO.File]::Create((Join-Path $folder 'roots.der'))
foreach ($root in $roots) {
    $stream.Write($root.RawData, 0, $root.RawData.Length)
}
$stream.Close()
$names = $roots | ForEach-Object { '{0}  (until {1:yyyy-MM-dd})' -f $_.GetNameInfo('SimpleName', $false), $_.NotAfter }
$header = "The root certificates Genesis trusts for HTTPS, exported $($now.ToString('yyyy-MM-dd')) by tools\export-roots.ps1."
[IO.File]::WriteAllLines((Join-Path $folder 'roots.txt'), @($header, '') + $names)
Write-Host "Exported $($roots.Count) root certificates to $folder"
