# Draws PDF pages with Windows' renderer and with Genesis's (pdfcheck), and
# puts each pair side by side, Genesis on the left:
#   .\pdf\tools\compare.ps1 <file.pdf> <pages, from 1> <out folder> [width]
param([string]$Pdf, [int[]]$Pages, [string]$Out, [int]$Width = 900)
. (Join-Path $PSScriptRoot 'render_windows.ps1')
$root = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$check = Join-Path $root 'target\x86_64-pc-windows-msvc\release\examples\pdfcheck.exe'
$name = [IO.Path]::GetFileNameWithoutExtension($Pdf)
foreach ($page in $Pages) {
    $windows = Join-Path $Out "$name-$page-windows.png"
    $ours = Join-Path $Out "$name-$page-ours.ppm"
    $null = Render-PdfPage $Pdf ($page - 1) $windows $Width
    & $check $Pdf $page $ours $Width (Join-Path $root 'fonts\noto') | Select-Object -Last 1
    python -c @"
from PIL import Image
a = Image.open(r'$ours').convert('RGB'); b = Image.open(r'$windows').convert('RGB')
b = b.resize(a.size)
out = Image.new('RGB', (a.width * 2 + 8, a.height), (128, 128, 128)); out.paste(a, (0, 0)); out.paste(b, (a.width + 8, 0))
out.save(r'$(Join-Path $Out "$name-$page-pair.png")')
"@
}
