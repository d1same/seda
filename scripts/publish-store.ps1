<#
.SYNOPSIS
  Builds (optional) and publishes Seda's MSIX package to Microsoft Store via msstore-cli.

.DESCRIPTION
  Automates Microsoft Store updates for Seda (Product ID: 9NJV3C1FTGMK) using the official
  Microsoft Store Developer CLI (`msstore`).

  Credentials are read from environment variables first (ideal for GitHub Actions CI):
    - PARTNER_CENTER_TENANT_ID     (or AZURE_AD_TENANT_ID)
    - PARTNER_CENTER_SELLER_ID     (or SELLER_ID)
    - PARTNER_CENTER_CLIENT_ID     (or AZURE_AD_APPLICATION_CLIENT_ID)
    - PARTNER_CENTER_CLIENT_SECRET (or AZURE_AD_APPLICATION_SECRET)

  Or from a local JSON config file outside the repo (default: %USERPROFILE%\.msstore\seda-store.json):
    {
      "tenantId": "...",
      "sellerId": "...",
      "clientId": "...",
      "clientSecret": "..."
    }

  Never commit credentials into git.

.EXAMPLE
  # Verify Partner Center API authentication (read-only, does not modify any submission):
  .\scripts\publish-store.ps1 -StatusOnly

.EXAMPLE
  # Build MSIX and publish directly to Microsoft Store with release notes:
  .\scripts\publish-store.ps1 -NotesPath notes.md

.EXAMPLE
  # Upload a pre-built MSIX as a draft (do not submit for certification yet):
  .\scripts\publish-store.ps1 -MsixPath ..\installer\Seda_0.4.16_x64.msix -SkipBuild -NoCommit
#>
param(
  [string]$ProductId = "9NJV3C1FTGMK",
  [string]$MsixPath = "",
  [string]$NotesPath = "",
  [string]$ReleaseNotes = "",
  [string]$ConfigPath = (Join-Path $env:USERPROFILE ".msstore\seda-store.json"),
  [string]$OutDir = "",
  [int]$UploadTimeoutSeconds = 600,
  [switch]$SkipBuild,
  [switch]$NoCommit,
  [switch]$StatusOnly,
  [switch]$ResetAfter,
  [switch]$KeepAuth
)

$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$RepoRoot = Split-Path -Parent $PSScriptRoot
$ParentDir = Split-Path -Parent $RepoRoot
$PkgJson = Get-Content -Raw (Join-Path $RepoRoot "package.json") | ConvertFrom-Json
$Version = $PkgJson.version

function Resolve-MsStoreCli {
  if ($env:MSSTORE_CLI_PATH -and (Test-Path -LiteralPath $env:MSSTORE_CLI_PATH)) {
    return $env:MSSTORE_CLI_PATH
  }
  $cmd = Get-Command msstore -ErrorAction SilentlyContinue
  if ($cmd) { return $cmd.Source }

  $candidates = @(
    (Join-Path $env:LOCALAPPDATA "msstore-cli\msstore.exe"),
    (Join-Path $env:LOCALAPPDATA "Microsoft\WinGet\Links\msstore.exe")
  )
  foreach ($c in $candidates) {
    if (Test-Path -LiteralPath $c) { return $c }
  }
  throw @"
Microsoft Store Developer CLI (msstore) was not found.
Install it with:
  winget install "Microsoft Store Developer CLI"
Or download MSStoreCLI-win-x64.zip from https://github.com/microsoft/msstore-cli/releases
"@
}

function Get-StoreCredentials([string]$JsonPath) {
  $tenantId = if ($env:PARTNER_CENTER_TENANT_ID) { $env:PARTNER_CENTER_TENANT_ID } else { $env:AZURE_AD_TENANT_ID }
  $sellerId = if ($env:PARTNER_CENTER_SELLER_ID) { $env:PARTNER_CENTER_SELLER_ID } else { $env:SELLER_ID }
  $clientId = if ($env:PARTNER_CENTER_CLIENT_ID) { $env:PARTNER_CENTER_CLIENT_ID } else { $env:AZURE_AD_APPLICATION_CLIENT_ID }
  $clientSecret = if ($env:PARTNER_CENTER_CLIENT_SECRET) { $env:PARTNER_CENTER_CLIENT_SECRET } else { $env:AZURE_AD_APPLICATION_SECRET }

  if ((-not $tenantId -or -not $sellerId -or -not $clientId -or -not $clientSecret) -and (Test-Path -LiteralPath $JsonPath)) {
    $cfg = Get-Content -Raw -LiteralPath $JsonPath | ConvertFrom-Json
    if (-not $tenantId) { $tenantId = $cfg.tenantId }
    if (-not $sellerId) { $sellerId = $cfg.sellerId }
    if (-not $clientId) { $clientId = $cfg.clientId }
    if (-not $clientSecret) { $clientSecret = $cfg.clientSecret }
  }

  $missing = @()
  if ([string]::IsNullOrWhiteSpace($tenantId)) { $missing += "PARTNER_CENTER_TENANT_ID (tenantId)" }
  if ([string]::IsNullOrWhiteSpace($sellerId)) { $missing += "PARTNER_CENTER_SELLER_ID (sellerId)" }
  if ([string]::IsNullOrWhiteSpace($clientId)) { $missing += "PARTNER_CENTER_CLIENT_ID (clientId)" }
  if ([string]::IsNullOrWhiteSpace($clientSecret)) { $missing += "PARTNER_CENTER_CLIENT_SECRET (clientSecret)" }

  if ($missing.Count -gt 0) {
    throw "Missing Microsoft Store credentials: $($missing -join ', '). Set env vars or create $JsonPath (see store/STORE_LISTING.md)."
  }

  return [pscustomobject]@{
    TenantId     = $tenantId.Trim().Trim([char]0xFEFF)
    SellerId     = $sellerId.Trim().Trim([char]0xFEFF)
    ClientId     = $clientId.Trim().Trim([char]0xFEFF)
    ClientSecret = $clientSecret.Trim().Trim([char]0xFEFF)
  }
}

function Format-StoreReleaseNotes([string]$Raw) {
  if ([string]::IsNullOrWhiteSpace($Raw)) { return "" }
  # Strip invisible automation tags such as <!-- [skip-store] -->
  $clean = [regex]::Replace($Raw, '<!--\s*\[skip-store\]\s*-->', '', 'IgnoreCase')
  $clean = $clean -replace '\r\n', "`n"
  $clean = [regex]::Replace($clean, "`n{3,}", "`n`n").Trim()
  # Microsoft Store ReleaseNotes field allows up to 1500 characters
  if ($clean.Length -gt 1500) {
    $clean = $clean.Substring(0, 1497).TrimEnd() + "..."
  }
  return $clean
}

function Invoke-MsStore([string]$Exe, [string[]]$CliArgs, [switch]$CaptureStdout) {
  # Native tools like msstore write progress to stderr; use Continue so PowerShell 5.1 relies on exit code
  $prev = $ErrorActionPreference
  $ErrorActionPreference = "Continue"
  try {
    if ($CaptureStdout) {
      $out = & $Exe @CliArgs
      $code = $LASTEXITCODE
      return [pscustomobject]@{ ExitCode = $code; Output = ($out -join "`n") }
    } else {
      & $Exe @CliArgs
      return [pscustomobject]@{ ExitCode = $LASTEXITCODE; Output = "" }
    }
  } finally {
    $ErrorActionPreference = $prev
  }
}

$Msstore = Resolve-MsStoreCli
$Creds = Get-StoreCredentials $ConfigPath

# Configure msstore-cli with service principal credentials (never print secret values)
Write-Host "Configuring msstore CLI for Store product $ProductId..."
$cfgRes = Invoke-MsStore $Msstore @(
  "reconfigure",
  "--tenantId", $Creds.TenantId,
  "--sellerId", $Creds.SellerId,
  "--clientId", $Creds.ClientId,
  "--clientSecret", $Creds.ClientSecret
)
$Creds.ClientSecret = ""
if ($cfgRes.ExitCode -ne 0) {
  throw "msstore reconfigure failed with exit code $($cfgRes.ExitCode)"
}

try {
  if ($StatusOnly) {
    Write-Host "Checking submission status for $ProductId (read-only)..."
    $statusRes = Invoke-MsStore $Msstore @("submission", "status", $ProductId)
    if ($statusRes.ExitCode -ne 0) {
      throw "msstore submission status failed with exit code $($statusRes.ExitCode)"
    }
    return
  }

  # Resolve or build MSIX package
  if (-not $SkipBuild -and -not $MsixPath) {
    $buildArgs = @{}
    if ($OutDir) { $buildArgs.OutDir = $OutDir }
    Write-Host "Building Store MSIX for Seda $Version..."
    & (Join-Path $PSScriptRoot "build-msix.ps1") @buildArgs
  }

  if (-not $MsixPath) {
    $searchDirs = @()
    if ($OutDir) { $searchDirs += $OutDir }
    $searchDirs += (Join-Path $RepoRoot "dist-msix")
    $searchDirs += (Join-Path $ParentDir "installer")
    foreach ($dir in $searchDirs) {
      $candidate = Join-Path $dir "Seda_${Version}_x64.msix"
      if (Test-Path -LiteralPath $candidate) {
        $MsixPath = $candidate
        break
      }
    }
  }

  if (-not $MsixPath -or -not (Test-Path -LiteralPath $MsixPath)) {
    throw "MSIX package not found. Pass -MsixPath or omit -SkipBuild to build Seda_${Version}_x64.msix."
  }
  $MsixPath = (Resolve-Path -LiteralPath $MsixPath).Path
  $msixInfo = Get-Item -LiteralPath $MsixPath
  Write-Host ("Publishing {0} ({1:N2} MiB) to Microsoft Store ({2})..." -f $msixInfo.Name, ($msixInfo.Length / 1MB), $ProductId)

  # Load optional release notes ("What's new in this version")
  $notesText = $ReleaseNotes
  if (-not $notesText -and $NotesPath) {
    $notesText = [System.IO.File]::ReadAllText((Resolve-Path -LiteralPath $NotesPath).Path)
  }
  $notesText = Format-StoreReleaseNotes $notesText

  if ($notesText) {
    # Step 1: Create draft submission and upload MSIX without committing yet
    Write-Host "Uploading MSIX as draft so release notes can be updated before commit..."
    $pubRes = Invoke-MsStore $Msstore @(
      "publish", $MsixPath,
      "--appId", $ProductId,
      "--uploadTimeout", "$UploadTimeoutSeconds",
      "--noCommit"
    )
    if ($pubRes.ExitCode -ne 0) {
      throw "msstore publish (--noCommit) failed with exit code $($pubRes.ExitCode)"
    }

    # Step 2: Fetch draft JSON, update ReleaseNotes across listings, and PUT back
    Write-Host "Updating Store listing release notes..."
    $getRes = Invoke-MsStore $Msstore @("submission", "get", $ProductId, "--output-stream", "Stderr") -CaptureStdout
    if ($getRes.ExitCode -ne 0) {
      throw "Could not retrieve draft submission JSON (exit $($getRes.ExitCode)); aborting instead of publishing stale release notes."
    }
    $tmpJson = Join-Path $env:TEMP ("seda-store-sub-" + [Guid]::NewGuid().ToString("N") + ".json")
    try {
      $sub = $getRes.Output | ConvertFrom-Json
      $updatedAny = $false
      $listingsProp = $sub.PSObject.Properties | Where-Object { $_.Name -ieq "Listings" } | Select-Object -First 1
      if ($listingsProp -and $listingsProp.Value) {
        foreach ($localeProp in $listingsProp.Value.PSObject.Properties) {
          $listingObj = $localeProp.Value
          if (-not $listingObj) { continue }
          $baseProp = $listingObj.PSObject.Properties | Where-Object { $_.Name -ieq "BaseListing" } | Select-Object -First 1
          if ($baseProp -and $baseProp.Value) {
            $rnProp = $baseProp.Value.PSObject.Properties | Where-Object { $_.Name -ieq "ReleaseNotes" } | Select-Object -First 1
            $rnKey = if ($rnProp) { $rnProp.Name } else { "ReleaseNotes" }
            $baseProp.Value | Add-Member -NotePropertyName $rnKey -NotePropertyValue $notesText -Force
            $updatedAny = $true
          }
        }
      }
      if (-not $updatedAny) {
        throw "No Store listing BaseListing entries found to update ReleaseNotes."
      }
      $jsonPayload = $sub | ConvertTo-Json -Depth 30
      [System.IO.File]::WriteAllText($tmpJson, $jsonPayload, [System.Text.UTF8Encoding]::new($false))
      $updRes = Invoke-MsStore $Msstore @("submission", "update", $ProductId, $tmpJson, "--output-stream", "Stderr") -CaptureStdout
      if ($updRes.ExitCode -ne 0) {
        throw "Updating release notes failed (exit $($updRes.ExitCode)); aborting before commit."
      }
      Write-Host "Updated Store listing release notes."
    } finally {
      if (Test-Path -LiteralPath $tmpJson) { Remove-Item -Force -ErrorAction SilentlyContinue -LiteralPath $tmpJson }
    }

    # Step 3: Commit & poll unless -NoCommit was requested
    if ($NoCommit) {
      Write-Host "Draft submission uploaded and left uncommitted (-NoCommit). Review it in Partner Center."
    } else {
      Write-Host "Committing submission to Microsoft Store certification..."
      $commitRes = Invoke-MsStore $Msstore @("submission", "publish", $ProductId)
      if ($commitRes.ExitCode -ne 0) {
        throw "msstore submission publish failed with exit code $($commitRes.ExitCode)"
      }
      Write-Host "Waiting for Microsoft Store commit verification..."
      $pollRes = Invoke-MsStore $Msstore @("submission", "poll", $ProductId)
      if ($pollRes.ExitCode -ne 0) {
        throw "msstore submission poll reported an error (exit $($pollRes.ExitCode))"
      }
      Write-Host "Microsoft Store submission committed and queued for certification!"
    }
  } else {
    $pubArgs = @(
      "publish", $MsixPath,
      "--appId", $ProductId,
      "--uploadTimeout", "$UploadTimeoutSeconds"
    )
    if ($NoCommit) { $pubArgs += "--noCommit" }
    $pubRes = Invoke-MsStore $Msstore $pubArgs
    if ($pubRes.ExitCode -ne 0) {
      throw "msstore publish failed with exit code $($pubRes.ExitCode)"
    }
    if ($NoCommit) {
      Write-Host "Draft submission uploaded and left uncommitted (-NoCommit). Review it in Partner Center."
    } else {
      Write-Host "Microsoft Store submission committed and queued for certification!"
    }
  }
} finally {
  # Always remove persisted MSStore.CLI credentials on exit unless -KeepAuth was explicitly passed.
  # Never call interactive `msstore reconfigure --reset`, which blocks in non-TTY CI.
  if (-not $KeepAuth -or $ResetAfter) {
    $msstoreDir = Join-Path $env:LOCALAPPDATA "Microsoft\MSStore.CLI"
    if (Test-Path -LiteralPath $msstoreDir) {
      Remove-Item -Recurse -Force -ErrorAction SilentlyContinue -LiteralPath $msstoreDir
    }
  }
}
