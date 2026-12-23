<#
.SYNOPSIS
    Opens Rominals in its own black-and-amber PowerShell window.

.DESCRIPTION
    Saves a console profile for windows titled "Rominals" (colours, font and
    size), then opens one. Other PowerShell windows are not affected. To undo,
    delete the registry key HKCU:\Console\Rominals.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\rominals-terminal.ps1 AAOI
#>
param(
    [string]$Ticker = '',
    # Used by the window this script opens.
    [switch]$Run
)

$ErrorActionPreference = 'Stop'
$title = 'Rominals'
$backend = Join-Path (Split-Path $PSScriptRoot -Parent) 'backend_rominals'
$exe = Join-Path $backend 'target\release\backend_rominals.exe'

if ($Ticker -and $Ticker -notmatch '^[A-Za-z0-9.^-]+$') {
    throw "Ticker can only include letters, numbers, '.', '-', and '^'."
}

if ($Run) {
    # Pick up settings saved with setx after this session started.
    [Environment]::GetEnvironmentVariables('User').GetEnumerator() |
        Where-Object { $_.Key -like 'ROMINALS_*' } |
        ForEach-Object { Set-Item "env:$($_.Key)" $_.Value }
    # Inherited from some tools; it would strip the dashboard's colours.
    Remove-Item env:NO_COLOR -ErrorAction SilentlyContinue
    $Host.UI.RawUI.WindowTitle = $title
    function prompt { "ROMINALS $(Get-Location)> " }
    Set-Location $backend
    if ($Ticker) { & $exe $Ticker } else { & $exe }
    return
}

if (-not (Test-Path $exe)) {
    Push-Location $backend
    try { cargo build --release } finally { Pop-Location }
    if (-not (Test-Path $exe)) { throw 'The release build failed.' }
}

# The console stores colours as 0x00BBGGRR.
function ConvertTo-ConsoleColor([int]$Red, [int]$Green, [int]$Blue) {
    ($Blue -shl 16) -bor ($Green -shl 8) -bor $Red
}

$key = "HKCU:\Console\$title"
if (-not (Test-Path $key)) { New-Item $key | Out-Null }
$settings = @{
    ColorTable00     = ConvertTo-ConsoleColor 0 0 0
    ColorTable06     = ConvertTo-ConsoleColor 255 153 0
    ScreenColors     = 0x06          # amber (6) on black (0)
    PopupColors      = 0x60
    FontFamily       = 0x36          # TrueType
    FontWeight       = 400
    FontSize         = 18 -shl 16
}
foreach ($name in $settings.Keys) {
    Set-ItemProperty $key $name $settings[$name] -Type DWord
}
Set-ItemProperty $key FaceName 'Consolas' -Type String

$tickerArgument = if ($Ticker) { " -Ticker $Ticker" } else { '' }
$command = "start `"$title`" /max powershell.exe -NoLogo -NoProfile -NoExit " +
    "-ExecutionPolicy Bypass -File `"$PSCommandPath`" -Run$tickerArgument"
Start-Process cmd.exe -ArgumentList "/s /c `"$command`"" -WindowStyle Hidden
