# Remoteman Host's folder as the installer carries it, built here on Windows:
#   powershell -File crates\remoteman-host-app-windows\stage.ps1 [-Out target\host-app]
# Only remoteman-host-app.exe: the app is GPUI's, drawn with DirectX, and needs nothing beside it
# (no Windows App Runtime any more).
param([string]$Out = "")
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
if (-not $Out) { $Out = Join-Path $root "target\host-app" }
Push-Location $root
try {
  cargo build --release --locked -p remoteman-host-app-windows
  if ($LASTEXITCODE -ne 0) { throw "the build failed ($LASTEXITCODE)" }
  $meta = cargo metadata --format-version 1 --locked --no-deps | ConvertFrom-Json
  $release = Join-Path $meta.target_directory "release"
  if (Test-Path $Out) { Remove-Item -Recurse -Force $Out }
  New-Item -ItemType Directory -Force $Out | Out-Null
  Copy-Item (Join-Path $release "remoteman-host-app.exe") $Out
  $files = Get-ChildItem -Recurse -File $Out
  "staged into {0}: {1} files, {2:N0} bytes" -f $Out, $files.Count, ($files | Measure-Object Length -Sum).Sum
} finally { Pop-Location }
