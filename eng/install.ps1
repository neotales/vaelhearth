$ErrorActionPreference = "Stop"

$Version = if ($env:VAELHEARTH_VERSION) { $env:VAELHEARTH_VERSION } else { "latest" }
$Repo = if ($env:VAELHEARTH_REPO) { $env:VAELHEARTH_REPO } else { "neotales/vaelhearth" }
$InstallDir = if ($env:VAELHEARTH_INSTALL_DIR) { $env:VAELHEARTH_INSTALL_DIR } else { Join-Path $HOME ".local\bin" }

$Arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
$TargetArch = switch ($Arch.ToString()) {
  "X64"   { "x86_64" }
  "Arm64" { "aarch64" }
  default { throw "Unsupported Windows architecture: $Arch" }
}
$Target = "$TargetArch-pc-windows-msvc"

if ($Version -eq "latest") {
  $BaseUrl = "https://github.com/$Repo/releases/latest/download"
  $Archive = "vhearth-latest-$Target.zip"
} else {
  $BaseUrl = "https://github.com/$Repo/releases/download/$Version"
  $Archive = "vhearth-$Version-$Target.zip"
}

$Tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("vaelhearth-install-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $Tmp | Out-Null

try {
  $ArchivePath = Join-Path $Tmp $Archive
  $SumsPath = Join-Path $Tmp "SHA256SUMS"
  Invoke-WebRequest -Uri "$BaseUrl/$Archive" -OutFile $ArchivePath
  Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS" -OutFile $SumsPath

  $Line = Get-Content $SumsPath | Where-Object { $_ -match [regex]::Escape($Archive) } | Select-Object -First 1
  if (-not $Line) { throw "Checksum entry for $Archive missing in SHA256SUMS" }
  $ExpectedHash = ($Line -split "\s+")[0].ToLowerInvariant()
  $ActualHash = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($ActualHash -ne $ExpectedHash) {
    throw "SHA256 mismatch for $Archive (expected $ExpectedHash, got $ActualHash)"
  }

  New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
  Expand-Archive -Path $ArchivePath -DestinationPath $InstallDir -Force
  Write-Host "Installed vhearth.exe and vh.exe into $InstallDir"
} finally {
  Remove-Item -Recurse -Force $Tmp -ErrorAction SilentlyContinue
}
