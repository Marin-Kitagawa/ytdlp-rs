# Build the Android app: Rust core -> libytdlp_rs.so -> APK.
#
# Prerequisites this machine does NOT have yet:
#   1. Android NDK            (sdkmanager "ndk;30.0.16248370")
#   2. Rust Android targets   (rustup target add aarch64-linux-android x86_64-linux-android)
#   3. cargo-ndk              (cargo install cargo-ndk)
#   4. Gradle 9.9.2 or Android Studio (for the wrapper)
#
# Usage:  pwsh -File scripts/build-android.ps1 [-Release]

param([switch]$Release)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$sdk = Join-Path $env:LOCALAPPDATA "Android\Sdk"
$ndkRoot = Join-Path $sdk "ndk"

if (-not (Test-Path $ndkRoot)) {
    Write-Host "Android NDK not installed." -ForegroundColor Yellow
    Write-Host 'Install it from Android Studio SDK Manager, or: sdkmanager "ndk;30.0.16248370"'
    exit 1
}

$ndk = Get-ChildItem $ndkRoot -Directory | Sort-Object Name -Descending | Select-Object -First 1
$env:ANDROID_NDK_HOME = $ndk.FullName
$env:ANDROID_NDK_ROOT = $ndk.FullName
Write-Host "Using NDK $($ndk.Name)"

rustup target add aarch64-linux-android x86_64-linux-android
if ($LASTEXITCODE -ne 0) { throw "could not add Rust Android targets" }

if (-not (Get-Command cargo-ndk -ErrorAction SilentlyContinue)) {
    cargo install cargo-ndk
    if ($LASTEXITCODE -ne 0) { throw "could not install cargo-ndk" }
}

$cargoArgs = @(
    "ndk",
    "-t", "arm64-v8a",
    "-t", "x86_64",
    "-o", "android/app/src/main/jniLibs",
    "build",
    "-p", "ytdlp-ffi"
)
if ($Release) { $cargoArgs += "--release" }

Push-Location $root
try {
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo ndk failed" }
} finally {
    Pop-Location
}

$gradlew = Join-Path $root "android\gradlew.bat"
if (-not (Test-Path $gradlew)) {
    Write-Host "Gradle wrapper missing. Generate it once:" -ForegroundColor Yellow
    Write-Host "  cd android"
    Write-Host "  gradle wrapper --gradle-version 9.9.2"
    Write-Host "Or open the android/ folder in Android Studio."
    exit 1
}

Push-Location (Join-Path $root "android")
try {
    $task = if ($Release) { "assembleRelease" } else { "assembleDebug" }
    & $gradlew $task
} finally {
    Pop-Location
}
