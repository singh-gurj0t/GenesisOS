# Renders PDF pages with Windows' own PDF engine (Windows.Data.Pdf, through
# WinRT), as a reference for Genesis's: Render-PdfPage <pdf> <page index,
# from 0> <out.png> <width in pixels>. Dot-source this file first:
#   . .\pdf\tools\render_windows.ps1
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null = [Windows.Storage.StorageFile, Windows.Storage, ContentType = WindowsRuntime]
$null = [Windows.Data.Pdf.PdfDocument, Windows.Data.Pdf, ContentType = WindowsRuntime]
$null = [Windows.Storage.Streams.InMemoryRandomAccessStream, Windows.Storage.Streams, ContentType = WindowsRuntime]

$asTask = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 }
function Wait-PdfOperation($operation, [Type]$result) {
    $method = ($asTask | Where-Object { $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0].MakeGenericMethod($result)
    $task = $method.Invoke($null, @($operation))
    $null = $task.Wait(-1)
    $task.Result
}
function Wait-PdfAction($action) {
    $method = ($asTask | Where-Object { $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncAction' })[0]
    $task = $method.Invoke($null, @($action))
    $null = $task.Wait(-1)
}

function Get-PdfPageCount([string]$pdf) {
    $file = Wait-PdfOperation ([Windows.Storage.StorageFile]::GetFileFromPathAsync($pdf)) ([Windows.Storage.StorageFile])
    $document = Wait-PdfOperation ([Windows.Data.Pdf.PdfDocument]::LoadFromFileAsync($file)) ([Windows.Data.Pdf.PdfDocument])
    $document.PageCount
}

function Render-PdfPage([string]$pdf, [int]$index, [string]$out, [int]$width) {
    $file = Wait-PdfOperation ([Windows.Storage.StorageFile]::GetFileFromPathAsync($pdf)) ([Windows.Storage.StorageFile])
    $document = Wait-PdfOperation ([Windows.Data.Pdf.PdfDocument]::LoadFromFileAsync($file)) ([Windows.Data.Pdf.PdfDocument])
    $page = $document.GetPage([uint32]$index)
    $options = New-Object Windows.Data.Pdf.PdfPageRenderOptions
    $options.DestinationWidth = [uint32]$width
    $options.DestinationHeight = [uint32][Math]::Round($width * $page.Size.Height / $page.Size.Width)
    $stream = New-Object Windows.Storage.Streams.InMemoryRandomAccessStream
    Wait-PdfAction ($page.RenderToStreamAsync($stream, $options))
    $reader = [System.IO.WindowsRuntimeStreamExtensions]::AsStreamForRead($stream.GetInputStreamAt(0))
    $bytes = New-Object byte[] $stream.Size
    $null = $reader.Read($bytes, 0, $bytes.Length)
    [System.IO.File]::WriteAllBytes($out, $bytes)
    "$out : page $($index + 1) of $($document.PageCount), $($page.Size.Width) x $($page.Size.Height) points"
}
