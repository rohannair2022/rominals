<#
.SYNOPSIS
    Sets up Rominals on Windows: Rust, Ollama, the default model and git hooks.

.DESCRIPTION
    Checks for each prerequisite and installs what is missing with winget.
    Run it from the repo root in PowerShell:

        powershell -ExecutionPolicy Bypass -File scripts\setup-windows.ps1

    Pass -Model to pull a different Ollama model, or -SkipInstall to only
    report what is missing.
#>
param(
    [string]$Model = $(if ($env:ROMINALS_LLM_MODEL) { $env:ROMINALS_LLM_MODEL } else { "qwen2.5:3b" }),
    [switch]$SkipInstall
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot

function Test-Tool([string]$Name) {
    return [bool](Get-Command $Name -ErrorAction SilentlyContinue)
}

function Update-SessionPath {
    $machine = [Environment]::GetEnvironmentVariable("Path", "Machine")
    $user = [Environment]::GetEnvironmentVariable("Path", "User")
    $env:Path = "$machine;$user"
}

function Install-WithWinget([string]$Id, [string]$Label, [string[]]$ExtraArgs = @()) {
    if ($SkipInstall) {
        Write-Host "  missing: $Label (winget install $Id)" -ForegroundColor Yellow
        return
    }
    if (-not (Test-Tool "winget")) {
        throw "winget is not available. Install $Label manually, then rerun this script."
    }
    Write-Host "  installing $Label..." -ForegroundColor Cyan
    $wingetArgs = @("install", "--id", $Id, "--exact", "--accept-source-agreements", "--accept-package-agreements") + $ExtraArgs
    & winget @wingetArgs
    Update-SessionPath
}

Write-Host "Rust toolchain" -ForegroundColor Green
if (Test-Tool "cargo") {
    Write-Host "  found: $(cargo --version)"
} else {
    # The MSVC Rust toolchain links with the Visual Studio C++ build tools.
    Install-WithWinget "Microsoft.VisualStudio.2022.BuildTools" "Visual Studio C++ build tools" @(
        "--override", "--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
    )
    Install-WithWinget "Rustlang.Rustup" "Rust (rustup)"
    $cargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
    if (Test-Path $cargoBin) { $env:Path = "$cargoBin;$env:Path" }
}

Write-Host "Ollama" -ForegroundColor Green
if (Test-Tool "ollama") {
    Write-Host "  found: $(ollama --version)"
} else {
    Install-WithWinget "Ollama.Ollama" "Ollama"
}

if ((Test-Tool "ollama") -and -not $SkipInstall) {
    Write-Host "Model $Model" -ForegroundColor Green
    # `ollama pull` talks to the Ollama server; the installer starts the tray
    # app, but start a server here if none is answering yet.
    try {
        Invoke-RestMethod -Uri "http://127.0.0.1:11434/api/tags" -TimeoutSec 3 | Out-Null
    } catch {
        Start-Process -FilePath "ollama" -ArgumentList "serve" -WindowStyle Hidden
        Start-Sleep -Seconds 3
    }
    ollama pull $Model
}

Write-Host "Git hooks" -ForegroundColor Green
if (Test-Tool "git") {
    git -C $repoRoot config core.hooksPath .githooks
    Write-Host "  core.hooksPath set to .githooks"
} else {
    Write-Host "  git not found; skipped" -ForegroundColor Yellow
}

Write-Host ""
Write-Host "Done. Open a new terminal if Rust or Ollama was just installed, then run:" -ForegroundColor Green
Write-Host "  cd backend_rominals"
Write-Host "  cargo run --release"
