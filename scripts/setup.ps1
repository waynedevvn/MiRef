[CmdletBinding()]
param([switch]$Web, [switch]$Yes)
$ErrorActionPreference = 'Stop'
function Step([string]$Message) { Write-Host "`n==> $Message" }
function Hint([string]$Message) { Write-Host "    $Message" }
Step 'Checking rustup'
if (-not (Get-Command rustup -ErrorAction SilentlyContinue)) {
  $winget = Get-Command winget -ErrorAction SilentlyContinue
  if (-not $winget) { throw 'rustup is missing. Install it from https://rustup.rs, then run this script again.' }
  if (-not $Yes) { $answer = Read-Host 'Install rustup via winget now? [y/N]'; if ($answer -notmatch '^[Yy]$') { throw 'Install rustup from https://rustup.rs, then run this script again.' } }
  winget install --id Rustlang.Rustup --exact --accept-source-agreements --accept-package-agreements
  $env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
} else { rustup --version }
$root = Split-Path -Parent $PSScriptRoot
$toolchainFile = Join-Path $root 'spikes\gpui-native\rust-toolchain.toml'
$toolchain = '1.98'
if (Test-Path $toolchainFile) {
  $match = Select-String -Path $toolchainFile -Pattern '^channel\s*=\s*"([^"]+)"' | Select-Object -First 1
  if ($match) { $toolchain = $match.Matches[0].Groups[1].Value }
}
Step "Installing Rust toolchain $toolchain msvc"
rustup toolchain install "$toolchain-x86_64-pc-windows-msvc"
Step 'Checking Visual Studio Build Tools'
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
if (Test-Path $vswhere) {
  $vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
  if ($vs) { Write-Host "C++ workload found: $vs" } else { Hint 'Install Visual Studio Build Tools with the Desktop development with C++ workload.' }
} else { Hint 'Install Visual Studio Build Tools with the Desktop development with C++ workload; vswhere.exe was not found.' }
if ($Web) {
  Step 'Checking web prerequisites'; rustup target add wasm32-unknown-unknown
  $node = Get-Command node -ErrorAction SilentlyContinue
  if ($node) { $major = [int]((& node -p 'process.versions.node.split(".")[0]')); if ($major -ge 20) { node --version } else { Hint 'Install Node.js >= 20 from https://nodejs.org/' } } else { Hint 'Install Node.js >= 20 from https://nodejs.org/' }
  if (Get-Command pnpm -ErrorAction SilentlyContinue) { pnpm --version } else { Hint "pnpm is missing; run 'corepack enable' or install it from https://pnpm.io/installation." }
  if (-not (Get-Command wasm-pack -ErrorAction SilentlyContinue)) { Hint 'Install wasm-pack from https://rustwasm.github.io/wasm-pack/installer/' }
  if (-not (Get-Command wasm-opt -ErrorAction SilentlyContinue)) { Hint 'Install wasm-opt from a Binaryen release: https://github.com/WebAssembly/binaryen/releases' }
}
Write-Host "`nNext: scripts\build.ps1"
