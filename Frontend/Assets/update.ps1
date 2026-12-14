param(
    [Parameter(Mandatory = $true)][int]$ProcessId,
    [Parameter(Mandatory = $true)][string]$Installer,
    [Parameter(Mandatory = $true)][string]$AppPath
)

$ErrorActionPreference = 'SilentlyContinue'

# Wait for the running app to fully exit so the installer can replace its files.
$deadline = (Get-Date).AddMinutes(3)
while ((Get-Process -Id $ProcessId -ErrorAction SilentlyContinue) -and (Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 400
}
Start-Sleep -Milliseconds 800

if (-not (Test-Path -LiteralPath $Installer)) { exit 1 }

# Inno Setup silent install. The installer replaces the installed copy in place.
Start-Process -FilePath $Installer -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/CLOSEAPPLICATIONS' -Wait

# Bring the updated app back.
if (Test-Path -LiteralPath $AppPath) {
    Start-Process -FilePath $AppPath
}
