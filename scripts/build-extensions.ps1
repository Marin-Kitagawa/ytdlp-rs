# Copy the shared popup into the Chromium and Firefox extension folders.
# The manifests stay in each target folder; everything else comes from src/.

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$src = Join-Path $root "extensions\src"

foreach ($target in @("chromium", "firefox")) {
    $dest = Join-Path $root "extensions\$target"
    New-Item -ItemType Directory -Force $dest | Out-Null
    Copy-Item (Join-Path $src "popup.html") $dest -Force
    Copy-Item (Join-Path $src "popup.css") $dest -Force
    Copy-Item (Join-Path $src "popup.js") $dest -Force

    $icons = Join-Path $dest "icons"
    New-Item -ItemType Directory -Force $icons | Out-Null
    Copy-Item (Join-Path $src "icons\*.png") $icons -Force
    Write-Host "Updated extensions\$target"
}
