# Transcodes with Windows' own media transcoder (Media Foundation, through
# WinRT): Transcode-Audio <in> <outDir> <outName> <Flac|Wav|Mp3|M4a> [Auto|High|Medium|Low]
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null = [Windows.Storage.StorageFile, Windows.Storage, ContentType = WindowsRuntime]
$null = [Windows.Storage.StorageFolder, Windows.Storage, ContentType = WindowsRuntime]
$null = [Windows.Media.Transcoding.MediaTranscoder, Windows.Media.Transcoding, ContentType = WindowsRuntime]
$null = [Windows.Media.MediaProperties.MediaEncodingProfile, Windows.Media.MediaProperties, ContentType = WindowsRuntime]

$extensions = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 }
function Wait-Operation($operation, [Type]$result) {
    $method = ($extensions | Where-Object { $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0].MakeGenericMethod($result)
    $task = $method.Invoke($null, @($operation))
    $null = $task.Wait(-1)
    $task.Result
}
function Wait-Progress($operation) {
    $method = ($extensions | Where-Object { $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncActionWithProgress`1' })[0].MakeGenericMethod([double])
    $task = $method.Invoke($null, @($operation))
    $null = $task.Wait(-1)
}

function Convert-Audio([string]$in, [string]$outDir, [string]$name, [string]$kind, [string]$quality = 'Auto') {
    $source = Wait-Operation ([Windows.Storage.StorageFile]::GetFileFromPathAsync($in)) ([Windows.Storage.StorageFile])
    $folder = Wait-Operation ([Windows.Storage.StorageFolder]::GetFolderFromPathAsync($outDir)) ([Windows.Storage.StorageFolder])
    $target = Wait-Operation ($folder.CreateFileAsync($name, [Windows.Storage.CreationCollisionOption]::ReplaceExisting)) ([Windows.Storage.StorageFile])
    $q = [Windows.Media.MediaProperties.AudioEncodingQuality]::$quality
    $profile = switch ($kind) {
        'Flac' { [Windows.Media.MediaProperties.MediaEncodingProfile]::CreateFlac($q) }
        'Wav' { [Windows.Media.MediaProperties.MediaEncodingProfile]::CreateWav($q) }
        'Mp3' { [Windows.Media.MediaProperties.MediaEncodingProfile]::CreateMp3($q) }
        'M4a' { [Windows.Media.MediaProperties.MediaEncodingProfile]::CreateM4a($q) }
    }
    $transcoder = New-Object Windows.Media.Transcoding.MediaTranscoder
    $prepared = Wait-Operation ($transcoder.PrepareFileTranscodeAsync($source, $target, $profile)) ([Windows.Media.Transcoding.PrepareTranscodeResult])
    if (-not $prepared.CanTranscode) { return "can't: $($prepared.FailureReason)" }
    Wait-Progress ($prepared.TranscodeAsync())
    $a = $profile.Audio
    "$name : $($a.SampleRate) Hz, $($a.ChannelCount) ch, $($a.BitsPerSample) bits"
}
