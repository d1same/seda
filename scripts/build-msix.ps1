<#
.SYNOPSIS
  Builds a Microsoft Store-ready x64 MSIX package for Seda with llama-server bundled.

.DESCRIPTION
  1. Builds the frontend (`npm run build`) and `seda.exe` with `--features store`
     (which disables the GitHub self-updater and loads the bundled `llama\llama-server.exe`).
  2. Stages `seda.exe`, required `llama-server.exe` + Vulkan/CPU runtime DLLs, visual tile
     assets, and a generated `AppxManifest.xml`.
  3. Packs `Seda_<version>_x64.msix` using Windows SDK `makeappx.exe`.

.EXAMPLE
  # Build with your Microsoft Partner Center identity values (found under Product identity):
  .\scripts\build-msix.ps1 `
    -IdentityName "12345Publisher.Seda" `
    -Publisher "CN=XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX" `
    -PublisherDisplayName "Your Publisher Name"
#>
param(
  [string]$IdentityName = "Disame.Seda",
  [string]$Publisher = "CN=CC350014-1964-4C3C-BCF7-6D4262F0EC93",
  [string]$PublisherDisplayName = "Disame",
  [string]$LlamaDir = (Join-Path $env:LOCALAPPDATA "SedaModels\llama"),
  [string]$OutDir = "Z:\Projects\Whisper\installer",
  [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$CargoDir = Join-Path $RepoRoot "src-tauri"
$PkgJson = Get-Content -Raw (Join-Path $RepoRoot "package.json") | ConvertFrom-Json
$Version = $PkgJson.version
$MsixVersion = "$Version.0"

# Locate Windows SDK makeappx.exe
$MakeAppx = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin" -Filter "makeappx.exe" -Recurse -ErrorAction SilentlyContinue |
  Where-Object { $_.FullName -like "*\x64\makeappx.exe" } |
  Sort-Object FullName -Descending |
  Select-Object -First 1 -ExpandProperty FullName
if (-not $MakeAppx) {
  throw "makeappx.exe not found in Windows Kits. Install the Windows 10/11 SDK."
}

# Verify llama-server runtime directory exists
if (-not (Test-Path (Join-Path $LlamaDir "llama-server.exe"))) {
  throw "llama-server.exe not found in $LlamaDir. Run Seda setup once or pass -LlamaDir."
}

# Build Store binary (`npx tauri build --no-bundle --features store` embeds dist/ and disables GitHub self-updater)
if (-not $SkipBuild) {
  & "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\Common7\Tools\Launch-VsDevShell.ps1" -Arch amd64 -SkipAutomaticLocation | Out-Null
  if (-not $env:CARGO_TARGET_DIR) {
    $env:CARGO_TARGET_DIR = "Z:/Projects/Whisper/b"
  }
  Push-Location $RepoRoot
  try {
    npx tauri build --no-bundle --features store
    if ($LASTEXITCODE -ne 0) {
      throw "tauri build failed with exit code $LASTEXITCODE"
    }
  } finally {
    Pop-Location
  }
}

$TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $CargoDir "target" }
$ExePath = Join-Path $TargetDir "release\seda.exe"
if (-not (Test-Path $ExePath)) {
  throw "Built seda.exe not found at $ExePath"
}

# Stage MSIX layout
$StageDir = Join-Path $env:TEMP "seda-msix-stage-$Version"
if (Test-Path $StageDir) { Remove-Item -Recurse -Force $StageDir }
$AssetsDir = Join-Path $StageDir "Assets"
$StageLlama = Join-Path $StageDir "llama"
New-Item -ItemType Directory -Force -Path $AssetsDir, $StageLlama | Out-Null

# 1. App binary
Copy-Item -LiteralPath $ExePath -Destination (Join-Path $StageDir "seda.exe") -Force

# 2. Only the runtime files llama-server.exe needs (skip unused CLI/bench tools)
$LlamaPatterns = @(
  "llama-server.exe",
  "llama-server-impl.dll",
  "llama.dll",
  "llama-common.dll",
  "mtmd.dll",
  "ggml.dll",
  "ggml-base.dll",
  "ggml-vulkan.dll",
  "ggml-cpu-*.dll",
  "libomp.dll",
  "LICENSE-LLVM-OpenMP"
)
foreach ($pat in $LlamaPatterns) {
  Get-ChildItem -Path $LlamaDir -Filter $pat -File -ErrorAction SilentlyContinue | ForEach-Object {
    Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $StageLlama $_.Name) -Force
  }
}
if (-not (Test-Path (Join-Path $StageLlama "llama-server.exe"))) {
  throw "Failed to stage llama-server.exe"
}

# 3. Visual tile assets
$IconsDir = Join-Path $CargoDir "icons"
$RequiredAssets = @(
  "StoreLogo.png",
  "Square44x44Logo.png",
  "Square71x71Logo.png",
  "Square150x150Logo.png"
)
foreach ($a in $RequiredAssets) {
  $src = Join-Path $IconsDir $a
  if (-not (Test-Path $src)) { throw "Missing icon asset: $src" }
  Copy-Item -LiteralPath $src -Destination (Join-Path $AssetsDir $a) -Force
}

# 4. Generate AppxManifest.xml
$Template = Get-Content -Raw (Join-Path $RepoRoot "store\AppxManifest.template.xml")
$Manifest = $Template `
  -replace "__IDENTITY_NAME__", $IdentityName `
  -replace "__PUBLISHER__", $Publisher `
  -replace "__PUBLISHER_DISPLAY_NAME__", $PublisherDisplayName `
  -replace "__VERSION__", $MsixVersion
[System.IO.File]::WriteAllText(
  (Join-Path $StageDir "AppxManifest.xml"),
  $Manifest,
  [System.Text.UTF8Encoding]::new($false)
)

# 5. Pack MSIX
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutMsix = Join-Path $OutDir "Seda_${Version}_x64.msix"
if (Test-Path $OutMsix) { Remove-Item -Force $OutMsix }
& $MakeAppx pack /d $StageDir /p $OutMsix /o
if ($LASTEXITCODE -ne 0) {
  throw "makeappx failed with exit code $LASTEXITCODE"
}

$info = Get-Item $OutMsix
Write-Host ("Built MSIX: {0} ({1:N2} MiB)" -f $info.FullName, ($info.Length / 1MB))
