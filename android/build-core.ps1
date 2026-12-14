# Build the Rust side of the Android app (crates/remoteman-android: the shared core, video
# decoder, and sound) into android/app/src/main/jniLibs for phones, TVs, and the emulator.
#   android\build-core.ps1                      release, all ABIs (arm64-v8a, armeabi-v7a, x86_64)
#   android\build-core.ps1 -DebugBuild          debug, all ABIs
#   android\build-core.ps1 -Abi x86_64          single ABI (faster for emulator iteration)
# Needs the NDK and CMake (Android Studio SDK Tools or `android sdk install`), cargo-ndk,
# and Rust targets aarch64-linux-android, armv7-linux-androideabi, x86_64-linux-android.
param(
    [switch]$DebugBuild,
    [string[]]$Abi = @("arm64-v8a", "armeabi-v7a", "x86_64")
)

$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
Push-Location $repo
try {
    $sdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME }
        elseif ($env:ANDROID_SDK_ROOT) { $env:ANDROID_SDK_ROOT }
        else { Join-Path $env:LOCALAPPDATA "Android\Sdk" }

    if (-not $env:ANDROID_NDK_HOME) {
        $ndkRoot = Join-Path $sdk "ndk"
        if (Test-Path $ndkRoot) {
            $latest = Get-ChildItem $ndkRoot -Directory | Sort-Object {
                try { [version]$_.Name } catch { [version]"0.0.0" }
            } | Select-Object -Last 1
            if ($latest) { $env:ANDROID_NDK_HOME = $latest.FullName }
        }
    }
    if (-not $env:ANDROID_NDK_HOME -or -not (Test-Path $env:ANDROID_NDK_HOME)) {
        throw "No Android NDK found under $sdk\ndk (set ANDROID_NDK_HOME or install via SDK Tools / android sdk install)."
    }

    # Add SDK CMake (and Ninja) to PATH for opusic-c's bundled libopus build if not already on PATH.
    $cmakeRoot = Join-Path $sdk "cmake"
    if (Test-Path $cmakeRoot) {
        $cmakeDir = Get-ChildItem $cmakeRoot -Directory | Sort-Object {
            try { [version]$_.Name } catch { [version]"0.0.0" }
        } | Select-Object -Last 1
        if ($cmakeDir) {
            $cmakeBin = Join-Path $cmakeDir.FullName "bin"
            if (Test-Path $cmakeBin) {
                $env:PATH = "$cmakeBin;$env:PATH"
            }
        }
    }

    $argsList = @("ndk")
    foreach ($a in $Abi) {
        $argsList += @("-t", $a)
    }
    $argsList += @("-P", "29", "-o", "android\app\src\main\jniLibs", "build")
    if (-not $DebugBuild) {
        $argsList += "--release"
    }
    $argsList += @("-p", "remoteman-android")

    Write-Host "ANDROID_NDK_HOME=$env:ANDROID_NDK_HOME"
    Write-Host "Running: cargo $($argsList -join ' ')"
    & cargo @argsList
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
} finally {
    Pop-Location
}
