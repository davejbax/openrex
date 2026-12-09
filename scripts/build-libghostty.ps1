# Build libghostty-vt from pinned Ghostty sources with Zig, for one Rust
# target, into third_party\libghostty-vt\<rust-target>\{lib,include}.
#
#   .\scripts\build-libghostty.ps1 [-Target x86_64-pc-windows-msvc]
#
# Needs Zig 0.17 on PATH (or $env:ZIG). Set $env:GHOSTTY_SRC to use an
# existing Ghostty checkout instead of cloning.
param(
    [string]$Target = "",
    [string]$Ref = $(if ($env:GHOSTTY_REF) { $env:GHOSTTY_REF } else { "vt-1.0.2" })
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$zig = if ($env:ZIG) { $env:ZIG } else { "zig" }

if (-not $Target) {
    $Target = (rustc -vV | Select-String '^host: (.*)$').Matches[0].Groups[1].Value
}
$zigTarget = switch ($Target) {
    "x86_64-pc-windows-msvc"      { "x86_64-windows-msvc" }
    "aarch64-pc-windows-msvc"     { "aarch64-windows-msvc" }
    "x86_64-pc-windows-gnu"       { "x86_64-windows-gnu" }
    "x86_64-pc-windows-gnullvm"   { "x86_64-windows-gnu" }
    "aarch64-pc-windows-gnullvm"  { "aarch64-windows-gnu" }
    default { throw "don't know the Zig target for $Target" }
}

$src = if ($env:GHOSTTY_SRC) { $env:GHOSTTY_SRC } else { Join-Path $root "third_party\ghostty-src" }
if (-not $env:GHOSTTY_SRC) {
    if (-not (Test-Path (Join-Path $src ".git"))) {
        git clone --quiet --depth 1 --branch $Ref https://github.com/ghostty-org/ghostty.git $src
    } else {
        git -C $src fetch --quiet --depth 1 origin tag $Ref
        git -C $src checkout --quiet $Ref
    }
}

$out = Join-Path $root "third_party\libghostty-vt\$Target"
if (Test-Path $out) { Remove-Item -Recurse -Force $out }
Write-Host "building libghostty-vt ($Ref) for $zigTarget -> $out"
Push-Location $src
try {
    & $zig build -Demit-lib-vt -Doptimize=ReleaseFast "-Dtarget=$zigTarget" --prefix $out
    if ($LASTEXITCODE -ne 0) { throw "zig build failed" }
} finally {
    Pop-Location
}
Get-ChildItem (Join-Path $out "lib")
