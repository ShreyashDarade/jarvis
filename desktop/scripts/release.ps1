<#
  Builds a release of Jarvis.exe and everything published with it:
    dist\JarvisSetup.exe     the installer people download (carries Jarvis.exe inside it)
    dist\Jarvis.exe          the program itself, for portable use (icon and version embedded)
    dist\SHA256SUMS.txt      SHA-256 of every file in dist (the in-app updater checks it)
    dist\sbom.cdx.json       CycloneDX 1.5 software bill of materials from Cargo.lock
  Signing: set JARVIS_SIGN_THUMBPRINT to the thumbprint of a code-signing certificate in the
  current user's store and the exe is signed (and time-stamped) with signtool before hashing.
  Usage:  powershell -File scripts\release.ps1
#>
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "build failed" }
$dist = Join-Path $root "dist"
New-Item -ItemType Directory -Force $dist | Out-Null
Copy-Item target\release\Jarvis.exe $dist\Jarvis.exe -Force

# The installer carries this exact Jarvis.exe inside it.
$env:JARVIS_EXE = (Resolve-Path target\release\Jarvis.exe).Path
Push-Location setup
$env:CARGO_TARGET_DIR = (Resolve-Path ..\target).Path
cargo build --release
$code = $LASTEXITCODE
Remove-Item Env:CARGO_TARGET_DIR
Pop-Location
if ($code -ne 0) { throw "installer build failed" }
Copy-Item target\release\JarvisSetup.exe $dist\JarvisSetup.exe -Force

if ($env:JARVIS_SIGN_THUMBPRINT) {
  $signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" | Sort-Object FullName | Select-Object -Last 1
  & $signtool.FullName sign /sha1 $env:JARVIS_SIGN_THUMBPRINT /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 "$dist\Jarvis.exe" "$dist\JarvisSetup.exe"
  if ($LASTEXITCODE -ne 0) { throw "signing failed" }
  & $signtool.FullName verify /pa "$dist\Jarvis.exe"
} else {
  Write-Host "Not signed: set JARVIS_SIGN_THUMBPRINT to sign with your code-signing certificate."
}

# Software bill of materials: every crate in the build, with version, licence and source.
$meta = cargo metadata --format-version 1 --locked | ConvertFrom-Json
$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
$components = foreach ($p in ($meta.packages | Sort-Object name, version)) {
  if ($p.name -eq "jarvis-desktop") { continue }
  $c = [ordered]@{ type = "library"; name = $p.name; version = $p.version; purl = "pkg:cargo/$($p.name)@$($p.version)" }
  if ($p.license) { $c.licenses = @(@{ expression = $p.license }) }
  if ($p.repository) { $c.externalReferences = @(@{ type = "vcs"; url = $p.repository }) }
  $c
}
$sbom = [ordered]@{
  bomFormat = "CycloneDX"; specVersion = "1.5"; version = 1
  metadata = [ordered]@{ timestamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ"); component = [ordered]@{ type = "application"; name = "Jarvis"; version = $version } }
  components = @($components)
}
$sbom | ConvertTo-Json -Depth 8 | Set-Content -Encoding utf8 "$dist\sbom.cdx.json"

# Checksums last, over the final files.
Get-ChildItem $dist -File | Where-Object Name -ne "SHA256SUMS.txt" | ForEach-Object {
  "{0}  {1}" -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name
} | Set-Content -Encoding ascii "$dist\SHA256SUMS.txt"
$size = (Get-Item "$dist\Jarvis.exe").Length / 1MB
Write-Host ("Jarvis {0}: {1:N1} MB, {2} components in the SBOM" -f $version, $size, @($components).Count)
Get-Content "$dist\SHA256SUMS.txt"
