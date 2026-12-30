# Registers the FlashInjector native host with Google Chrome for the current user.
# Build it first:  cargo build --release -p player-web
# Undo with:       .\scripts\install-chrome.ps1 -Uninstall
param([switch]$Uninstall)
$ErrorActionPreference = 'Stop'

$name = 'org.flashinjector.host'
$key = "HKCU:\Software\Google\Chrome\NativeMessagingHosts\$name"
$dir = Join-Path $env:LOCALAPPDATA 'FlashInjector'
$manifest = Join-Path $dir "$name.json"

if ($Uninstall) {
    if (Test-Path $key) { Remove-Item $key }
    if (Test-Path $manifest) { Remove-Item $manifest }
    Write-Host 'FlashInjector host unregistered from Chrome.'
    return
}

$exe = Join-Path (Split-Path $PSScriptRoot) 'target\release\flash-player-host.exe'
if (-not (Test-Path $exe)) { throw "Host not built: $exe" }

New-Item -ItemType Directory -Force $dir | Out-Null
@{
    name            = $name
    description     = 'FlashInjector native messaging host'
    path            = $exe
    type            = 'stdio'
    allowed_origins = @('chrome-extension://dcikaadaeajidejkoekdflmfdgeoldcb/')
} | ConvertTo-Json | Set-Content $manifest -Encoding ascii

New-Item -Path $key -Force | Out-Null
Set-Item -Path $key -Value $manifest
Write-Host "Registered $name -> $manifest"
