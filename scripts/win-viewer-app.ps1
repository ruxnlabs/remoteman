# remoteman for Windows (crates\remoteman-viewer-app-windows), built on Windows:
#
#   powershell -ExecutionPolicy Bypass -File scripts\win-viewer-app.ps1 [-Out target\viewer-app]
#       the folder that runs with nothing installed: remoteman.exe (the engine is linked in; the
#       app is GPUI's, drawn with DirectX, and needs no runtime beside it) and FFmpeg's
#       avcodec-63, avutil-61 and swresample-7
#   powershell -ExecutionPolicy Bypass -File scripts\win-viewer-app.ps1 -Msix [-Out target\viewer-msix]
#       the MSIX for the Microsoft Store: remoteman_VERSION_x64.msix in -Out, unsigned (the Store
#       signs what is uploaded), with the same files and the package's assets
#
# Needs Rust (MSVC), Build Tools with CMake (Opus), FFmpeg 9 LGPL shared in -Ffmpeg (C:\ffmpeg),
# libclang in -Libclang (C:\rm\llvm\bin), and for -Msix the Windows SDK's makeappx.exe. Nothing
# is installed or signed.
param([string]$Out = "", [switch]$Msix, [string]$Ffmpeg = "C:\ffmpeg", [string]$Libclang = "C:\rm\llvm\bin",
      [string]$Version = "0.1.0.0")
$root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$crate = Join-Path $root "crates\remoteman-viewer-app-windows"
# For cargo only, not the machine: FFmpeg, libclang, CMake.
$env:FFMPEG_DIR = $Ffmpeg
$env:LIBCLANG_PATH = $Libclang
$cmake = Get-ChildItem "${env:ProgramFiles(x86)}\Microsoft Visual Studio\*\BuildTools\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin" -ErrorAction SilentlyContinue | Select-Object -First 1
if ($cmake -and -not ($env:PATH -like "*$($cmake.FullName)*")) { $env:PATH = "$($cmake.FullName);$env:PATH" }
$ffmpegDlls = "avcodec-63.dll", "avutil-61.dll", "swresample-7.dll"

function Size([string]$path) {
  $files = Get-ChildItem -Recurse -File $path
  "{0} files, {1:N0} bytes ({2:N1} MB)" -f $files.Count, ($files | Measure-Object Length -Sum).Sum, (($files | Measure-Object Length -Sum).Sum / 1MB)
}

Push-Location $root
try {
  if (-not $Out) { $Out = Join-Path $root $(if ($Msix) { "target\viewer-msix" } else { "target\viewer-app" }) }
  cargo build --release --locked -p remoteman-viewer-app-windows
  if ($LASTEXITCODE -ne 0) { throw "the build failed ($LASTEXITCODE)" }
  $meta = cargo metadata --format-version 1 --locked --no-deps | ConvertFrom-Json
  $release = Join-Path $meta.target_directory "release"
  # The folder (for -Msix, the package's layout): the exe under the name people see, FFmpeg's DLLs.
  $folder = if ($Msix) { Join-Path $Out "layout" } else { $Out }
  if (Test-Path $folder) { Remove-Item -Recurse -Force $folder }
  New-Item -ItemType Directory -Force $folder | Out-Null
  Copy-Item (Join-Path $release "remoteman-app.exe") (Join-Path $folder "remoteman.exe")
  foreach ($dll in $ffmpegDlls) { Copy-Item (Join-Path $Ffmpeg "bin\$dll") $folder }
  if (-not $Msix) {
    "staged into {0}: {1}" -f $Out, (Size $Out)
    return
  }
  New-Item -ItemType Directory -Force (Join-Path $folder "Assets") | Out-Null
  Copy-Item (Join-Path $crate "package\Assets\*.png") (Join-Path $folder "Assets")
  $manifest = [xml](Get-Content (Join-Path $crate "package\AppxManifest.xml"))
  $manifest.Package.Identity.Version = $Version
  $manifest.Save((Join-Path $folder "AppxManifest.xml"))
  $makeappx = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\makeappx.exe" | Sort-Object FullName | Select-Object -Last 1
  if (-not $makeappx) { throw "no makeappx.exe (the Windows SDK)" }
  $package = Join-Path $Out ("remoteman_{0}_x64.msix" -f $Version)
  & $makeappx.FullName pack /o /d $folder /p $package | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "makeappx failed ($LASTEXITCODE)" }
  "made $package ({0:N1} MB); its layout: {1}" -f ((Get-Item $package).Length / 1MB), (Size $folder)
} finally { Pop-Location }
