$ErrorActionPreference = 'Stop'
$dir = Join-Path $PSScriptRoot 'src-tauri\runtime'
$expected = '1A65D5B0B10D8D9A81D2824A3538046A40ED3607C906B335A166ADD87613F705'
$ffmpeg = Join-Path $dir 'ffmpeg.exe'
$probe = Join-Path $dir 'ffprobe.exe'
$probeHash = '54B944D6095C4588D7548424D7ACD5118390A9D4F01B1C92F841547FC9A7429C'
$player = Join-Path $PSScriptRoot 'src-tauri\player'
$dll = Join-Path $player 'libmpv-2.dll'
$dllHash = 'E38319752B698D15A38B8AFB89AEB94120E7842AFCED81C81F7EBBB05D224F1F'
function Test-VrmBinary($path,$hash) {
    (Test-Path -LiteralPath $path) -and (Get-FileHash -LiteralPath $path).Hash -eq $hash
}
$stage = New-Item -ItemType Directory -Path (Join-Path $env:TEMP ([guid]::NewGuid().ToString()))
if (!(Test-VrmBinary $dll $dllHash)) {
    $archive = Join-Path $stage 'mpv.7z'
    Invoke-WebRequest -UseBasicParsing -Uri 'https://github.com/zhongfly/mpv-winbuild/releases/download/2026-12-22-af4a2cd749/mpv-dev-lgpl-x86_64-20261222-git-af4a2cd749.7z' -OutFile $archive
    if (!(Test-VrmBinary $archive '3D9CE512900FA2978C2F928C2FC457FFC6F65CA40AC0FC57B377847386D75771')) { throw 'Unexpected mpv archive' }
    & "$env:SystemRoot\System32\tar.exe" -xf $archive -C $stage
    $binary = Join-Path $stage 'libmpv-2.dll'
    if (!(Test-VrmBinary $binary $dllHash)) { throw 'Unexpected libmpv build' }
    New-Item -ItemType Directory -Force -Path $player | Out-Null
    Copy-Item -LiteralPath $binary -Destination $dll
}
if (!(Test-VrmBinary $ffmpeg $expected) -or !(Test-VrmBinary $probe $probeHash)) {
$zip = Join-Path $stage 'ffmpeg.zip'
Invoke-WebRequest -UseBasicParsing -Uri 'https://github.com/GyanD/codexffmpeg/releases/download/8.1/ffmpeg-8.1-essentials_build.zip' -OutFile $zip
Expand-Archive -LiteralPath $zip -DestinationPath $stage
$build = Join-Path $stage 'ffmpeg-8.1-essentials_build'
$binary = Join-Path $build 'bin\ffmpeg.exe'
if ((Get-FileHash $binary).Hash -ne $expected) { throw 'Unexpected FFmpeg binary' }
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$probeSource = Join-Path $build 'bin\ffprobe.exe'
if (!(Test-VrmBinary $probeSource $probeHash)) { throw 'Unexpected ffprobe binary' }
Copy-Item -LiteralPath $probeSource -Destination $probe
Copy-Item -LiteralPath $binary -Destination $ffmpeg
Copy-Item -LiteralPath (Join-Path $build 'LICENSE') -Destination (Join-Path $dir 'FFmpeg-LICENSE')
Copy-Item -LiteralPath (Join-Path $build 'README.txt') -Destination (Join-Path $dir 'FFmpeg-README.txt')
}
if ($stage.Parent.FullName -eq (Get-Item $env:TEMP).FullName -and $stage.Name -match '^[a-f0-9-]{36}$') {
    Remove-Item -LiteralPath $stage.FullName -Recurse -Force
}
