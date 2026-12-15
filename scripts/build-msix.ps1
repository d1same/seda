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
  [string]$OutDir = "",
  [switch]$SkipBuild,
  [switch]$NoDownloadLlama
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$CargoDir = Join-Path $RepoRoot "src-tauri"
$ParentDir = Split-Path -Parent $RepoRoot
if (-not $OutDir) { $OutDir = Join-Path $RepoRoot "dist-msix" }
$PkgJson = Get-Content -Raw (Join-Path $RepoRoot "package.json") | ConvertFrom-Json
$AppVersion = $PkgJson.version.Trim()
if ($AppVersion -notmatch '^\d+\.\d+\.\d+$') {
  throw "Invalid package.json version: '$AppVersion'"
}
$MsixVersion = "$AppVersion.0"

# Pinned llama.cpp runtime (must match src-tauri/src/setup.rs SERVER item)
$LlamaZipUrl = "https://github.com/ggml-org/llama.cpp/releases/download/b11819/llama-b11819-bin-win-vulkan-x64.zip"
$LlamaZipSha256 = "c3b2484d18258425fe3f69d0b6d07dce01501d6e010578dad3e53150a30df557"

# Locate Windows SDK makeappx.exe and makepri.exe (sort by semantic SDK version, not lexicographical string)
$MakeAppx = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin" -Filter "makeappx.exe" -Recurse -ErrorAction SilentlyContinue |
  Where-Object { $_.FullName -like "*\x64\makeappx.exe" } |
  Sort-Object {
    if ($_.FullName -match '\\bin\\(\d+\.\d+\.\d+\.\d+)\\') { [version]$Matches[1] } else { [version]"0.0.0.0" }
  } -Descending |
  Select-Object -First 1 -ExpandProperty FullName
if (-not $MakeAppx) {
  throw "makeappx.exe not found in Windows Kits. Install the Windows 10/11 SDK."
}
$MakePri = Join-Path (Split-Path -Parent $MakeAppx) "makepri.exe"
if (-not (Test-Path -LiteralPath $MakePri)) {
  throw "makepri.exe not found next to $MakeAppx. Install the Windows 10/11 SDK."
}

# Always verify pinned SHA-256 of the llama.cpp runtime archive (even on CI cache hits or local
# builds) and extract into a fresh GUID temp directory before staging into the MSIX.
$LlamaZipName = "llama-b11819-bin-win-vulkan-x64.zip"
$LlamaZipPath = Join-Path $LlamaDir $LlamaZipName
$VerifiedLlamaDir = $null
if (-not $NoDownloadLlama) {
  New-Item -ItemType Directory -Force -Path $LlamaDir | Out-Null
  $needDownload = $true
  if (Test-Path -LiteralPath $LlamaZipPath) {
    $cachedHash = (Get-FileHash -LiteralPath $LlamaZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($cachedHash -eq $LlamaZipSha256) {
      Write-Host "Verified cached llama.cpp archive SHA-256 ($LlamaZipPath)."
      $needDownload = $false
    } else {
      Write-Warning "Cached llama.cpp archive failed SHA-256 verification (got $cachedHash); re-downloading."
      Remove-Item -Force -ErrorAction SilentlyContinue -LiteralPath $LlamaZipPath
    }
  }
  if ($needDownload) {
    Write-Host "Downloading pinned llama.cpp runtime (b11819)..."
    $tmpZip = Join-Path $env:TEMP ("seda-llama-" + [Guid]::NewGuid().ToString("N") + ".zip")
    $prevProgress = $ProgressPreference
    $ProgressPreference = "SilentlyContinue"
    try {
      Invoke-WebRequest -Uri $LlamaZipUrl -OutFile $tmpZip -UseBasicParsing
      $actualHash = (Get-FileHash -LiteralPath $tmpZip -Algorithm SHA256).Hash.ToLowerInvariant()
      if ($actualHash -ne $LlamaZipSha256) {
        throw "SHA-256 mismatch for llama.cpp zip: expected $LlamaZipSha256, got $actualHash"
      }
      Move-Item -LiteralPath $tmpZip -Destination $LlamaZipPath -Force
    } finally {
      $ProgressPreference = $prevProgress
      if (Test-Path -LiteralPath $tmpZip) { Remove-Item -Force -ErrorAction SilentlyContinue -LiteralPath $tmpZip }
    }
  }
  $VerifiedLlamaDir = Join-Path $env:TEMP ("seda-llama-extract-" + [Guid]::NewGuid().ToString("N"))
  New-Item -ItemType Directory -Force -Path $VerifiedLlamaDir | Out-Null
  Expand-Archive -LiteralPath $LlamaZipPath -DestinationPath $VerifiedLlamaDir -Force
  if (-not (Test-Path -LiteralPath (Join-Path $VerifiedLlamaDir "llama-server.exe"))) {
    throw "Verified llama.cpp archive did not contain llama-server.exe"
  }
  $LlamaSourceDir = $VerifiedLlamaDir
} else {
  if (Test-Path -LiteralPath $LlamaZipPath) {
    $actualHash = (Get-FileHash -LiteralPath $LlamaZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actualHash -ne $LlamaZipSha256) {
      throw "SHA-256 mismatch for local llama.cpp zip ($LlamaZipPath): expected $LlamaZipSha256, got $actualHash"
    }
    $VerifiedLlamaDir = Join-Path $env:TEMP ("seda-llama-extract-" + [Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $VerifiedLlamaDir | Out-Null
    Expand-Archive -LiteralPath $LlamaZipPath -DestinationPath $VerifiedLlamaDir -Force
    $LlamaSourceDir = $VerifiedLlamaDir
  } elseif (-not (Test-Path -LiteralPath (Join-Path $LlamaDir "llama-server.exe"))) {
    throw "llama-server.exe not found in $LlamaDir. Omit -NoDownloadLlama or place verified $LlamaZipName in $LlamaDir."
  } else {
    $LlamaSourceDir = $LlamaDir
  }
}

# Resolve Cargo target directory (matches src-tauri/.cargo/config.toml "../../b")
$DefaultTargetDir = Join-Path $ParentDir "b"
$TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { $DefaultTargetDir }

# Build Store binary (`npx tauri build --no-bundle --features store` embeds dist/ and disables GitHub self-updater)
if (-not $SkipBuild) {
  # Load helper functions (Repair-VulkanShaderSteps) from release.ps1 without executing it
  $ReleaseScript = Join-Path $PSScriptRoot "release.ps1"
  if (Test-Path -LiteralPath $ReleaseScript) {
    . $ReleaseScript
  }

  # Initialize Visual Studio developer environment if link.exe is not yet on PATH
  if (-not (Get-Command link.exe -ErrorAction SilentlyContinue)) {
    $VsCandidates = @(
      "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\Common7\Tools\Launch-VsDevShell.ps1",
      "C:\Program Files\Microsoft Visual Studio\2022\Enterprise\Common7\Tools\Launch-VsDevShell.ps1",
      "C:\Program Files\Microsoft Visual Studio\2022\Professional\Common7\Tools\Launch-VsDevShell.ps1",
      "C:\Program Files\Microsoft Visual Studio\2022\Community\Common7\Tools\Launch-VsDevShell.ps1"
    )
    $VsDevShell = $VsCandidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if ($VsDevShell) {
      & $VsDevShell -Arch amd64 -SkipAutomaticLocation | Out-Null
    }
  }

  # Ensure CMAKE points to a real cmake.exe so .cargo/config.toml's BuildTools fallback doesn't fail on CI/Enterprise VS
  if (-not $env:CMAKE -or -not (Test-Path -LiteralPath $env:CMAKE)) {
    $cmakeCmd = Get-Command cmake.exe -ErrorAction SilentlyContinue
    if ($cmakeCmd) {
      $env:CMAKE = $cmakeCmd.Source
    }
  }

  # Keep local build path names out of the shipped binary and configure MSVC / MSBuild workarounds
  $env:RUSTFLAGS = "--remap-path-prefix=$env:USERPROFILE=~ --remap-path-prefix=$RepoRoot=seda"
  foreach ($name in @("CL", "_CL_")) {
    $cur = [Environment]::GetEnvironmentVariable($name, "Process")
    if ([string]::IsNullOrWhiteSpace($cur)) { Set-Item "Env:$name" "/FS" }
    elseif ($cur -notmatch '(^|\s)/FS(\s|$)') { Set-Item "Env:$name" ($cur.Trim() + " /FS") }
  }
  $env:TrackFileAccess = "false"
  $env:MSBUILDDISABLENODEREUSE = "1"
  $ShaderDir = if ($env:SEDA_SHADER_DIR) { $env:SEDA_SHADER_DIR } else { (Join-Path $ParentDir "shader") -replace '\\', '/' }
  $env:SEDA_SHADER_DIR = $ShaderDir
  $env:CARGO_TARGET_DIR = $TargetDir -replace '\\', '/'
  $env:CARGO_BUILD_TARGET_DIR = $env:CARGO_TARGET_DIR
  New-Item -ItemType Directory -Force -Path $TargetDir, $ShaderDir | Out-Null

  # Serialize MSBuild custom build steps (prevents whisper-rs-sys Vulkan shader build race on Windows)
  $props = @"
<Project>
  <PropertyGroup>
    <TrackFileAccess>false</TrackFileAccess>
  </PropertyGroup>
  <Target Name="SedaSerialCustomBuild" BeforeTargets="CustomBuild">
    <ItemGroup>
      <CustomBuild>
        <BuildInParallel>false</BuildInParallel>
      </CustomBuild>
    </ItemGroup>
  </Target>
</Project>
"@.Trim() + "`r`n"
  [System.IO.File]::WriteAllText((Join-Path $TargetDir "Directory.Build.targets"), $props, [System.Text.UTF8Encoding]::new($false))

  Push-Location $RepoRoot
  try {
    # Fetch crates first so Repair-VulkanShaderSteps can patch whisper-rs-sys even on a fresh CI runner
    & cargo fetch --locked --manifest-path (Join-Path $CargoDir "Cargo.toml")
    if ($LASTEXITCODE -ne 0) {
      throw "cargo fetch failed with exit code $LASTEXITCODE"
    }
    if (Get-Command Repair-VulkanShaderSteps -ErrorAction SilentlyContinue) {
      Repair-VulkanShaderSteps $TargetDir
    }
    & npx.cmd tauri build --no-bundle --features store -- --locked
    if ($LASTEXITCODE -ne 0) {
      throw "tauri build failed with exit code $LASTEXITCODE"
    }
  } finally {
    Pop-Location
  }
}

$ExePath = Join-Path $TargetDir "release\seda.exe"
if (-not (Test-Path -LiteralPath $ExePath)) {
  $FallbackExe = Join-Path $CargoDir "target\release\seda.exe"
  if (Test-Path -LiteralPath $FallbackExe) {
    $ExePath = $FallbackExe
  } else {
    throw "Built seda.exe not found at $ExePath (or $FallbackExe)"
  }
}

# Stage MSIX layout in an unpredictable GUID temp directory
$StageDir = Join-Path $env:TEMP ("seda-msix-stage-" + [Guid]::NewGuid().ToString("N"))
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
  Get-ChildItem -Path $LlamaSourceDir -Filter $pat -File -ErrorAction SilentlyContinue | ForEach-Object {
    Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $StageLlama $_.Name) -Force
  }
}
foreach ($reqFile in @("llama-server.exe", "llama.dll", "ggml.dll", "ggml-base.dll")) {
  if (-not (Test-Path -LiteralPath (Join-Path $StageLlama $reqFile))) {
    throw "Failed to stage required llama runtime file: $reqFile (check $LlamaSourceDir)"
  }
}
if ($VerifiedLlamaDir -and (Test-Path -LiteralPath $VerifiedLlamaDir)) {
  Remove-Item -Recurse -Force -ErrorAction SilentlyContinue -LiteralPath $VerifiedLlamaDir
}

# 3. Visual tile assets (base + scale-200 high-DPI + unplated taskbar/Start target sizes)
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

$MasterIcon = Join-Path $IconsDir "icon.png"
if ((Test-Path $MasterIcon) -and (Test-Path $MakePri)) {
  Add-Type -AssemblyName System.Drawing
  $srcImg = [System.Drawing.Image]::FromFile($MasterIcon)
  try {
    $saveResized = {
      param([string]$Name, [int]$Px)
      $bmp = New-Object System.Drawing.Bitmap($Px, $Px, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
      $g = [System.Drawing.Graphics]::FromImage($bmp)
      try {
        $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
        $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
        $g.Clear([System.Drawing.Color]::Transparent)
        $g.DrawImage($srcImg, 0, 0, $Px, $Px)
        $bmp.Save((Join-Path $AssetsDir $Name), [System.Drawing.Imaging.ImageFormat]::Png)
      } finally {
        $g.Dispose()
        $bmp.Dispose()
      }
    }
    # High-DPI (200%) visual assets + crisp unplated taskbar/Start icons (Dark & Light Windows themes, all DPI scales)
    & $saveResized "StoreLogo.scale-200.png" 100
    & $saveResized "Square44x44Logo.scale-200.png" 88
    & $saveResized "Square71x71Logo.scale-200.png" 142
    & $saveResized "Square150x150Logo.scale-200.png" 300
    foreach ($sz in @(16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 256)) {
      & $saveResized "Square44x44Logo.targetsize-$sz.png" $sz
      & $saveResized "Square44x44Logo.targetsize-${sz}_altform-unplated.png" $sz
      & $saveResized "Square44x44Logo.targetsize-${sz}_altform-lightunplated.png" $sz
    }
  } finally {
    $srcImg.Dispose()
  }
}

# 4. Generate AppxManifest.xml (XML-escaped literal replacements, safe against special chars and regex $)
$escXml = { param([string]$s) [System.Security.SecurityElement]::Escape($s) }
$Template = Get-Content -Raw (Join-Path $RepoRoot "store\AppxManifest.template.xml")
$Manifest = $Template.
  Replace("__IDENTITY_NAME__", (& $escXml $IdentityName)).
  Replace("__PUBLISHER__", (& $escXml $Publisher)).
  Replace("__PUBLISHER_DISPLAY_NAME__", (& $escXml $PublisherDisplayName)).
  Replace("__VERSION__", (& $escXml $MsixVersion))
$ManifestPath = Join-Path $StageDir "AppxManifest.xml"
[System.IO.File]::WriteAllText(
  $ManifestPath,
  $Manifest,
  [System.Text.UTF8Encoding]::new($false)
)

# 4b. Generate a single unified resources.pri (no split scale PRI files for single-MSIX Store packages)
if (Test-Path $MakePri) {
  $PriCfg = Join-Path $env:TEMP "seda-priconfig-$AppVersion.xml"
  & $MakePri createconfig /cf $PriCfg /dq en-US /o | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "makepri createconfig failed with exit code $LASTEXITCODE" }
  # Strip <packaging> autoResourcePackage splits so all scale/targetsize variants stay in one resources.pri
  $cfgXml = [System.IO.File]::ReadAllText($PriCfg) -replace '(?s)<packaging>.*?</packaging>', ''
  [System.IO.File]::WriteAllText($PriCfg, $cfgXml, [System.Text.UTF8Encoding]::new($false))
  & $MakePri new /pr $StageDir /cf $PriCfg /mn $ManifestPath /of (Join-Path $StageDir "resources.pri") /o | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "makepri new failed with exit code $LASTEXITCODE" }
  Remove-Item -Force -ErrorAction SilentlyContinue $PriCfg
}

# 5. Pack MSIX
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutMsix = Join-Path $OutDir "Seda_${AppVersion}_x64.msix"
if (Test-Path $OutMsix) { Remove-Item -Force $OutMsix }
& $MakeAppx pack /d $StageDir /p $OutMsix /o
if ($LASTEXITCODE -ne 0) {
  throw "makeappx failed with exit code $LASTEXITCODE"
}

$info = Get-Item $OutMsix
Write-Host ("Built MSIX: {0} ({1:N2} MiB)" -f $info.FullName, ($info.Length / 1MB))
