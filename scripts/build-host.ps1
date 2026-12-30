# Builds the 64-bit native host, and the 32-bit one it hands 32-bit plugins to.
#
# The 32-bit standard library is downloaded from static.rust-lang.org into
# .toolchain\ inside this project, so the system's Rust is not changed. Needs
# the MSVC x86 build tools.

$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot
$target = 'i686-pc-windows-msvc'
$version = (rustc -vV | Select-String '^release: (.+)').Matches[0].Groups[1].Value
$sysroot = Join-Path $repo ".toolchain\rust-$version"

if (-not (Test-Path "$sysroot\lib\rustlib\$target\lib")) {
    $name = "rust-std-$version-$target"
    $url = "https://static.rust-lang.org/dist/$name.tar.xz"
    $work = Join-Path $repo ".toolchain\download"
    New-Item -ItemType Directory -Force $work, $sysroot | Out-Null
    Invoke-WebRequest $url -OutFile "$work\$name.tar.xz"
    $content = (Invoke-WebRequest "$url.sha256").Content
    if ($content -is [byte[]]) { $content = [Text.Encoding]::ASCII.GetString($content) }
    $expected = $content.Split()[0]
    $actual = (Get-FileHash "$work\$name.tar.xz" -Algorithm SHA256).Hash
    if ($actual -ne $expected) { throw "Checksum mismatch for $name" }
    & "$env:SystemRoot\System32\tar.exe" -xf "$work\$name.tar.xz" -C $work
    if ($LASTEXITCODE) { throw 'Could not unpack the download' }
    Copy-Item "$work\$name\rust-std-$target\lib" $sysroot -Recurse -Force
    Remove-Item $work -Recurse -Force
}

Push-Location $repo
try {
    cargo build --release -p player-web
    if ($LASTEXITCODE) { throw '64-bit build failed' }
    # With --target, these flags apply to 32-bit code only, not build scripts.
    $env:CARGO_ENCODED_RUSTFLAGS = "--sysroot=$sysroot"
    cargo build --release -p player-web --target $target
    if ($LASTEXITCODE) { throw '32-bit build failed' }
    Copy-Item "target\$target\release\flash-player-host.exe" 'target\release\flash-player-host32.exe' -Force
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $null
    Pop-Location
}
