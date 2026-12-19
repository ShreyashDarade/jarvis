# Starts Jarvis: builds the Go gateway, then runs it (it starts the Python AI service itself).
# Windows UI control (typing, clicking and key presses in a chosen window) is ON by default.
# What Jarvis may do is chosen once, in the first-run setup screen in the browser; it never asks again.
# Use -NoWindowsUi to turn the tools off entirely.
# Usage:  .\start.ps1 [-NoWindowsUi]
param(
    [switch]$NoWindowsUi
)
$ErrorActionPreference = "Stop"
$root = $PSScriptRoot

$env:JARVIS_WINDOWS_UI_CONTROL = if ($NoWindowsUi) { "0" } else { "1" }

# The key may come from the environment or from the repo-root .env (the gateway reads it; it is never printed).
$hasKey = [bool]$env:OPENAI_API_KEY
if (-not $hasKey -and (Test-Path "$root\.env")) {
    $hasKey = [bool](Select-String -Path "$root\.env" -Pattern '^\s*OPENAI_API_KEY\s*=\s*\S' -Quiet)
}
if (-not $hasKey) {
    Write-Error "OPENAI_API_KEY is not set in your environment or in $root\.env."
}
if (Get-Process jarvis -ErrorAction SilentlyContinue) {
    Write-Error "Jarvis is already running. Run .\stop.ps1 first."
}

Push-Location "$root\backend"
try {
    go build -o jarvis.exe ./cmd/jarvis
    if ($LASTEXITCODE -ne 0) { throw "go build failed" }
    .\jarvis.exe
} finally {
    Pop-Location
}
