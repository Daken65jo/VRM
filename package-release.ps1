param(
    [string]$OutDir = (Join-Path (Split-Path $PSScriptRoot -Parent) 'VRM-Release'),
    [string]$ZipPath = (Join-Path (Split-Path $PSScriptRoot -Parent) 'VRM-v1.0-Portable.zip')
)
$ErrorActionPreference = 'Stop'

$root = $PSScriptRoot
$outDir = $OutDir
$zipPath = $ZipPath

# 1. Ensure local toolchain is available if installed under .tools
if (Test-Path "$root\.tools\node") {
    $env:Path = "$root\.tools\node;$root\.tools\w64devkit\bin;$HOME\.cargo\bin;$env:Path"
}

# 2. Verify pinned runtime binaries (ffmpeg.exe, ffprobe.exe, libmpv-2.dll)
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$root\setup-runtime.ps1"

# 3. Build production frontend bundle
Push-Location $root
try {
    & npm.cmd run build
    if ($LASTEXITCODE -ne 0) { throw "Frontend build failed ($LASTEXITCODE)" }
} finally {
    Pop-Location
}

# 4. Build optimized Rust release binary (with embedded frontend assets)
Push-Location "$root\src-tauri"
try {
    & cargo build --release --features custom-protocol
    if ($LASTEXITCODE -ne 0) { throw "Cargo release build failed ($LASTEXITCODE)" }
} finally {
    Pop-Location
}

# 5. Stop any running portable VRM instance before refreshing D:\VRM-Release\
Get-Process vrm,ffmpeg,ffprobe -ErrorAction Ignore | Where-Object { $_.Path -and $_.Path.StartsWith("$outDir\", [System.StringComparison]::OrdinalIgnoreCase) } | Stop-Process -Force -ErrorAction Ignore
Start-Sleep -Milliseconds 300
if (Test-Path -LiteralPath "$outDir\vrm.exe") {
    try {
        [System.IO.File]::Open("$outDir\vrm.exe", 'Open', 'ReadWrite', 'None').Close()
    } catch {
        throw "D:\VRM-Release\vrm.exe is currently running (possibly elevated). Exit VRM from the system tray first, then rerun package-release.ps1."
    }
}
if (Test-Path -LiteralPath $outDir) {
    Remove-Item -LiteralPath $outDir -Recurse -Force
}
New-Item -ItemType Directory -Path "$outDir\runtime", "$outDir\player" -Force | Out-Null

$releaseDir = "$root\src-tauri\target\release"
Copy-Item -LiteralPath "$releaseDir\vrm.exe" -Destination "$outDir\vrm.exe"

$wv2 = "$releaseDir\WebView2Loader.dll"
if (!(Test-Path -LiteralPath $wv2)) {
    $wv2 = "$root\src-tauri\target\debug\WebView2Loader.dll"
}
if (Test-Path -LiteralPath $wv2) {
    Copy-Item -LiteralPath $wv2 -Destination "$outDir\WebView2Loader.dll"
}

Copy-Item -Path "$root\src-tauri\runtime\ffmpeg.exe" -Destination "$outDir\runtime\ffmpeg.exe"
Copy-Item -Path "$root\src-tauri\runtime\ffprobe.exe" -Destination "$outDir\runtime\ffprobe.exe"
Copy-Item -Path "$root\src-tauri\runtime\FFmpeg-LICENSE" -Destination "$outDir\runtime\FFmpeg-LICENSE"
Copy-Item -Path "$root\src-tauri\runtime\FFmpeg-README.txt" -Destination "$outDir\runtime\FFmpeg-README.txt"
Copy-Item -Path "$root\src-tauri\player\libmpv-2.dll" -Destination "$outDir\player\libmpv-2.dll"
Copy-Item -Path "$root\src-tauri\mpv-LICENSE.txt" -Destination "$outDir\mpv-LICENSE.txt"
if (Test-Path -LiteralPath "$root\LICENSE") {
    Copy-Item -LiteralPath "$root\LICENSE" -Destination "$outDir\LICENSE"
}

# 6. Write concise UTF-8 Arabic README (with BOM for Windows Notepad)
$arabicReadme = @"
VRM v1.0 — أداة حفظ لقطات الألعاب الخفيفة (Windows 11)
=====================================================

1. طريقة التشغيل:
   - فك الضغط في أي مجلد على جهازك (مثلاً C:\Apps\VRM أو D:\VRM-Release).
   - احتفظ بمجلدَي runtime و player وبملف WebView2Loader.dll بجانب vrm.exe.
   - شغّل vrm.exe مباشرة — لا يحتاج تثبيتًا ولا صلاحيات مسؤول (Admin).

2. ملاحظة شاشة حماية Windows SmartScreen (عند التشغيل الأول فقط):
   - لأن البرنامج مفتوح المصدر وغير موقّع بشهادة مدفوعة، قد تظهر رسالة زرقاء من Windows Defender SmartScreen.
   - اضغط "معلومات إضافية" (More info) ثم "التشغيل على أي حال" (Run anyway).

3. الاختصارات الافتراضية (قابلة للتعديل من الإعدادات):
   - Alt + F10 : حفظ آخر دقائق اللعب (Replay Buffer) بثلاثة مسارات صوتية معزولة (اللعبة / الديسكورد / المايك).
   - Alt + F12 : التقاط لقطة شاشة (PNG) للشاشة التي عليها مؤشر الفأرة فقط ونسخها تلقائيًا للحافظة (Ctrl+V في Discord).

4. توفير الذاكرة وعلبة النظام (System Tray):
   - عند إغلاق النافذة (X)، يُدمَّر متصفح الواجهة فورًا ويبقى VRM يعمل في الخلفية بعلبة النظام باستهلاك ذاكرة ضئيل (~10 MB في وضع الخمول).
   - انقر على أيقونة VRM في علبة النظام لفتح النافذة، أو انقر بالزر الأيمن واختر "خروج" لإغلاقه نهائيًا.
   - يمكنك تفعيل "تشغيل VRM في الخلفية عند بدء تشغيل Windows" من الإعدادات ليبدأ صامتًا في علبة النظام.

5. مكان حفظ اللقطات الافتراضي:
   - %USERPROFILE%\Videos\VRM (ويمكن تغييره من تبويب الإعدادات).
"@
[System.IO.File]::WriteAllText("$outDir\اقرأني.txt", $arabicReadme, [System.Text.UTF8Encoding]::new($true))

# 7. Create ready-to-share portable ZIP archive
if (Test-Path -LiteralPath $zipPath) {
    Remove-Item -LiteralPath $zipPath -Force
}
Compress-Archive -Path $outDir -DestinationPath $zipPath -Force

# 8. Print contents and exact sizes in MiB
$files = Get-ChildItem -LiteralPath $outDir -Recurse -File
$totalBytes = ($files | Measure-Object -Property Length -Sum).Sum
$totalMiB = [math]::Round($totalBytes / 1MB, 2)
$zipBytes = (Get-Item -LiteralPath $zipPath).Length
$zipMiB = [math]::Round($zipBytes / 1MB, 2)

$files | Select-Object @{N='File';E={$_.FullName.Substring($outDir.Length + 1)}}, @{N='MiB';E={[math]::Round($_.Length / 1MB, 2)}} | Format-Table -AutoSize
Write-Host "Portable Release Folder: $outDir ($totalMiB MiB / $totalBytes bytes)"
Write-Host "Portable ZIP Archive:    $zipPath ($zipMiB MiB / $zipBytes bytes)"
