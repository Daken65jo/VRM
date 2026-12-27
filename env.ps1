# Dot-source in PowerShell to use an existing local Windows toolchain.
$env:Path = "$PSScriptRoot\.tools\node;$PSScriptRoot\.tools\w64devkit\bin;$HOME\.cargo\bin;$env:Path"
