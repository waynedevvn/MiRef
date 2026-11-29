[CmdletBinding()]
param([switch]$Run)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$native = Join-Path $root 'spikes\gpui-native'
Write-Host 'Building native desktop app...'
Push-Location $native
try { cargo build --release } finally { Pop-Location }
$release = Join-Path $native 'target\release'; $dist = Join-Path $root 'dist\local'
New-Item -ItemType Directory -Force $dist | Out-Null
Copy-Item (Join-Path $release 'miref-gpui.exe') (Join-Path $dist 'MiRef.exe') -Force
$thumb = Join-Path $release 'miref_thumbs_win.dll'
if (-not (Test-Path $thumb)) { $thumb = Join-Path $root 'target\release\miref_thumbs_win.dll' }
if (Test-Path $thumb) { Copy-Item $thumb $dist -Force }
Copy-Item (Join-Path $root 'LICENSE') $dist -Force; Copy-Item (Join-Path $root 'NOTICE') $dist -Force; Copy-Item (Join-Path $root 'LICENSE-ATTRIBUTION.md') $dist -Force; Copy-Item (Join-Path $root 'LICENSE-INTERNAL-USE') $dist -Force
Write-Host "Built local app in $dist"
if ($Run) { Start-Process (Join-Path $dist 'MiRef.exe') }
