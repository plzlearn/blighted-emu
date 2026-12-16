# SPDX-License-Identifier: AGPL-3.0-or-later
# Builds a signed Project NP launcher release on Windows and writes the update folder that
# edge-http serves from [launcher] update_dir (docs/launcher.md, "Updates"):
#
#   local-data/launcher-release/<version>/
#     ProjectNP_<version>_x64-setup.exe      the installer: give it to new players, and the
#                                            launcher's own update downloads it
#     ProjectNP_<version>_x64-setup.exe.sig  its updater signature
#     latest.json                            the updater manifest that names the installer
#
# The version is the one in bins/launcher/Cargo.toml: raise it before each release, or the
# launchers already out there see nothing new. The update signing key is
# local-data/launcher-signing/updater.key (made with `cargo tauri signer generate`; its public
# key is in bins/launcher/tauri.conf.json). Keep a copy of it somewhere safe: without it no
# launcher out there takes another update, and every player has to install by hand again.
#
# The script builds and writes files only. It prints the commands that copy the folder to the
# server; run them yourself.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\launcher-release.ps1 -Notes "- New login page"

param(
    # The release notes the update pop-up shows; one change per line, each starting with "- ".
    [string]$Notes = "",
    # Where players' launchers fetch updates from; the same host as tauri.conf.json's endpoint.
    [string]$BaseUrl = "https://login.jebs.world:8443/launcher/update",
    # The server folder of [launcher] update_dir, for the printed copy commands.
    [string]$ServerDir = "/home/ubuntu/Project-Undying/local-data/launcher-update"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$launcherDir = Join-Path $root "bins\launcher"
$keyFile = Join-Path $root "local-data\launcher-signing\updater.key"

if (-not (Test-Path $keyFile)) {
    throw "No update signing key at $keyFile. Make one with: cargo tauri signer generate -w `"$keyFile`""
}

$cargoToml = Get-Content (Join-Path $launcherDir "Cargo.toml") -Raw
if ($cargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
    throw "No version in bins/launcher/Cargo.toml"
}
$version = $Matches[1]
Write-Host "Building the Project NP launcher $version"

$env:TAURI_SIGNING_PRIVATE_KEY = (Get-Content $keyFile -Raw).Trim()
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = ""
Push-Location $launcherDir
try {
    & cargo tauri build --bundles nsis
    if ($LASTEXITCODE -ne 0) { throw "cargo tauri build failed ($LASTEXITCODE)" }
}
finally {
    Pop-Location
    Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY -ErrorAction SilentlyContinue
    Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
}

# Tauri names the installer after productName ("Project NP"); edge-http serves only plain file
# names, so the release copy has no space.
$nsisDir = Join-Path $root "target\release\bundle\nsis"
$built = Join-Path $nsisDir "Project NP_${version}_x64-setup.exe"
$builtSig = "$built.sig"
foreach ($file in @($built, $builtSig)) {
    if (-not (Test-Path -LiteralPath $file)) { throw "The build made no $file" }
}

$outDir = Join-Path $root "local-data\launcher-release\$version"
New-Item -ItemType Directory -Force $outDir | Out-Null
$installerName = "ProjectNP_${version}_x64-setup.exe"
Copy-Item -LiteralPath $built (Join-Path $outDir $installerName) -Force
Copy-Item -LiteralPath $builtSig (Join-Path $outDir "$installerName.sig") -Force

$manifest = [ordered]@{
    version   = $version
    notes     = $Notes
    pub_date  = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
    platforms = [ordered]@{
        "windows-x86_64" = [ordered]@{
            signature = (Get-Content -LiteralPath $builtSig -Raw).Trim()
            url       = "$BaseUrl/$installerName"
        }
    }
}
# UTF-8 without a byte order mark: the updater's JSON reader refuses one.
$json = $manifest | ConvertTo-Json -Depth 5
[System.IO.File]::WriteAllText((Join-Path $outDir "latest.json"), $json, (New-Object System.Text.UTF8Encoding $false))

Write-Host ""
Write-Host "Release $version is in $outDir"
Write-Host "Copy it to the server (the installer first, latest.json last, so no launcher sees a"
Write-Host "manifest whose installer is not there yet):"
$ssh = "ssh -i ~/.ssh/projectnp_ed25519"
Write-Host "  $ssh ubuntu@51.222.11.75 `"mkdir -p $ServerDir`""
Write-Host "  scp -i ~/.ssh/projectnp_ed25519 `"$outDir\$installerName`" `"$outDir\$installerName.sig`" ubuntu@51.222.11.75:$ServerDir/"
Write-Host "  scp -i ~/.ssh/projectnp_ed25519 `"$outDir\latest.json`" ubuntu@51.222.11.75:$ServerDir/"
