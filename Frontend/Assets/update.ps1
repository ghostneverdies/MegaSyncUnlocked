param(
    [Parameter(Mandatory = $true)][int]$ProcessId,
    [Parameter(Mandatory = $true)][string]$Installer,
    [Parameter(Mandatory = $true)][string]$AppPath
)

$ErrorActionPreference = 'SilentlyContinue'

$deadline = (Get-Date).AddMinutes(3)
while ((Get-Process -Id $ProcessId -ErrorAction SilentlyContinue) -and (Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 400
}
Start-Sleep -Milliseconds 800

if (-not (Test-Path -LiteralPath $Installer)) { exit 1 }

Start-Process -FilePath $Installer -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/CLOSEAPPLICATIONS' -Wait

if (Test-Path -LiteralPath $AppPath) {
    Start-Process -FilePath $AppPath
}
