# Builds the Windows host's installer, the one downloadable file remoteman-host-setup-VERSION.exe,
# on Windows, in one command:
#   powershell -ExecutionPolicy Bypass -File scripts\win-host-setup.ps1 [-Version 0.1.0] [-Out FOLDER]
#                                                                       [-Payload FOLDER] [-NoApp]
# 1. builds remoteman-host.exe (cargo, MSVC; CMake from Visual Studio Build Tools, for Opus);
# 2. builds remoteman's display driver (windows\display-driver\build.ps1: Build Tools and the
#    driver kit's NuGet packages, in $env:REMOTEMAN_WDK or C:\rm\wdk\packages);
# 3. builds Remoteman Host, the app (crates\remoteman-host-app-windows\stage.ps1), if its crate
#    is here and -NoApp isn't given;
# 4. gathers the files to install (the payload) in the out folder's payload\:
#      remoteman-host.exe, setup.ps1 (windows\host-installer), driver\pkg\RemotemanDisplay.dll
#      and .inf, driver\vdd_settings.xml and the driver's two licences, and app\ (the app, one
#      exe: it is GPUI's and needs no runtime);
# 5. builds the installer (crates\remoteman-host-installer-windows) and packs the payload into it
#    (remoteman-host-setup --pack); its pages are GPUI's and need no runtime.
# -Payload FOLDER packs that folder as the payload instead of steps 1 to 4 (it must have
# setup.ps1).
# -Stage does steps 1 to 4, builds the installer and stops before it packs, for a release that
# signs its files (scripts\win-release.ps1 -Stop inner). The payload then also has what only a
# signed release carries, both made here unsigned:
#   driver\pkg\RemotemanDisplay.cat  the driver's catalog over its DLL and INF (New-FileCatalog,
#                                    version 2, which holds the DLL's Authenticode hash, so
#                                    signing the DLL after doesn't change it): once signed,
#                                    setup.ps1 installs the driver with it and adds no certificate;
#   uninstall.exe                    the uninstaller, which an install otherwise writes itself
#                                    and so could never be signed.
# The signed payload is packed with -Payload. docs/WINDOWS-PACKAGING.md has the rest.
param([string]$Version = '', [string]$Out = '', [string]$Payload = '', [switch]$NoApp, [switch]$Stage)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
if (-not $Out) { $Out = Join-Path $root 'target\installer' }
New-Item -ItemType Directory -Force $Out | Out-Null
if (-not $Version) {
  $line = Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
  $Version = $line.Matches[0].Groups[1].Value
}

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (Test-Path $vswhere) {
  $vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
  $cmake = "$vs\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin"
  if (-not (Get-Command cmake -ErrorAction SilentlyContinue) -and (Test-Path $cmake)) { $env:PATH = "$cmake;$env:PATH" }
}

Push-Location $root
try {
  if (-not $Payload) {
    & cargo build --release --locked -p remoteman-host-windows -p remoteman-vcam-windows
    if ($LASTEXITCODE -ne 0) { throw "the host's build failed ($LASTEXITCODE)" }
    $driverOut = Join-Path $root 'windows\display-driver\out'
    & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'windows\display-driver\build.ps1') -Out $driverOut
    if ($LASTEXITCODE -ne 0) { throw "the driver's build failed ($LASTEXITCODE)" }
    $appStage = Join-Path $root 'crates\remoteman-host-app-windows\stage.ps1'
    $withApp = (Test-Path $appStage) -and -not $NoApp
    $appOut = Join-Path $Out 'app-folder'
    if ($withApp) {
      & powershell -NoProfile -ExecutionPolicy Bypass -File $appStage -Out $appOut
      if ($LASTEXITCODE -ne 0) { throw "the app's build failed ($LASTEXITCODE)" }
    }
    $Payload = Join-Path $Out 'payload'
    if (Test-Path $Payload) { Remove-Item -Recurse -Force $Payload }
    New-Item -ItemType Directory -Force "$Payload\driver\pkg", "$Payload\vcam" | Out-Null
    Copy-Item (Join-Path $root 'target\release\remoteman-host.exe'), (Join-Path $root 'windows\host-installer\setup.ps1') $Payload
    Copy-Item (Join-Path $root 'target\release\remoteman_vcam_windows.dll') "$Payload\vcam"
    Copy-Item (Join-Path $driverOut 'RemotemanDisplay.dll'), (Join-Path $driverOut 'RemotemanDisplay.inf') "$Payload\driver\pkg"
    foreach ($f in 'vdd_settings.xml', 'LICENSE', 'LICENSE-MS-PL') { Copy-Item (Join-Path $driverOut $f) "$Payload\driver" }
    if ($withApp) { Copy-Item -Recurse $appOut "$Payload\app" }
  }
  if (-not (Test-Path (Join-Path $Payload 'setup.ps1'))) { throw "$Payload has no setup.ps1" }

  & cargo build --release --locked -p remoteman-host-installer-windows
  if ($LASTEXITCODE -ne 0) { throw "the installer's build failed ($LASTEXITCODE)" }
  # The pages are GPUI's and need no runtime beside them: only the payload is packed.
  $meta = & cargo metadata --format-version 1 --locked | ConvertFrom-Json
  $release = Join-Path $meta.target_directory 'release'

  $setup = Join-Path $Out "remoteman-host-setup-$Version.exe"
  $exe = Join-Path $release 'remoteman-host-setup.exe'
  $report = Join-Path $Out 'pack.txt'
  if ($Stage) {
    # The catalog names every file in the folder, so it's made outside and moved in.
    $package = Join-Path $Payload 'driver\pkg'
    $catalog = Join-Path $Out 'RemotemanDisplay.cat'
    Remove-Item $catalog, (Join-Path $package 'RemotemanDisplay.cat') -ErrorAction SilentlyContinue
    New-FileCatalog -Path $package -CatalogFilePath $catalog -CatalogVersion 2.0 | Out-Null
    Move-Item $catalog (Join-Path $package 'RemotemanDisplay.cat') -Force
    $uninstaller = Join-Path $Payload 'uninstall.exe'
    $p = Start-Process -FilePath $exe -ArgumentList @('--pack', '--uninstaller', '--version', $Version, '--out', "`"$uninstaller`"") `
      -NoNewWindow -Wait -PassThru -RedirectStandardOutput $report
    Get-Content $report
    if ($p.ExitCode -ne 0) { throw "making the uninstaller failed ($($p.ExitCode))" }
    "staged, not packed: $Payload, with the driver's catalog and the uninstaller, both unsigned"
    return
  }
  # The installer is a windowed program: started this way so that it is waited for.
  $p = Start-Process -FilePath $exe -ArgumentList @('--pack', '--payload', "`"$Payload`"", '--version', $Version, '--out', "`"$setup`"") `
    -NoNewWindow -Wait -PassThru -RedirectStandardOutput $report
  Get-Content $report
  if ($p.ExitCode -ne 0) { throw "packing failed ($($p.ExitCode))" }
} finally { Pop-Location }
