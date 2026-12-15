param(
    [Parameter(Mandatory = $true)][int]$ProcessId,
    [Parameter(Mandatory = $true)][string]$Source,
    [Parameter(Mandatory = $true)][string]$Destination,
    [Parameter(Mandatory = $true)][string]$AppPath,
    [Parameter(Mandatory = $false)][string]$Cleanup
)

$ErrorActionPreference = 'Stop'
$log = Join-Path $env:TEMP 'MegaSyncUnlocked-update.log'
function Write-UpdateLog([string]$Message) {
    try { Add-Content -LiteralPath $log -Value ("{0:u} {1}" -f (Get-Date), $Message) } catch { }
}

Write-UpdateLog "Portable update started (pid $ProcessId)."

# Wait for the running app to release its EXE/DLL locks, then give WebView2 a moment to exit.
$deadline = (Get-Date).AddMinutes(3)
while ((Get-Process -Id $ProcessId -ErrorAction SilentlyContinue) -and (Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 400
}
Start-Sleep -Milliseconds 800

if (-not (Test-Path -LiteralPath $Source -PathType Container)) {
    Write-UpdateLog "Staged update folder is missing: $Source"
    exit 1
}
if (-not (Test-Path -LiteralPath $Destination -PathType Container)) {
    Write-UpdateLog "Destination folder is missing: $Destination"
    exit 1
}

try {
    $skip = @('install.mutex', 'state.db', 'settings.json')
    $items = Get-ChildItem -LiteralPath $Source -Recurse -Force
    foreach ($item in $items) {
        $relative = [System.IO.Path]::GetRelativePath($Source, $item.FullName)
        if ($skip -contains $item.Name) { continue }

        $target = Join-Path $Destination $relative
        if ($item.PSIsContainer) {
            if (-not (Test-Path -LiteralPath $target -PathType Container)) {
                New-Item -ItemType Directory -Path $target -Force | Out-Null
            }
            continue
        }

        $parent = Split-Path -Parent $target
        if (-not (Test-Path -LiteralPath $parent -PathType Container)) {
            New-Item -ItemType Directory -Path $parent -Force | Out-Null
        }
        Copy-Item -LiteralPath $item.FullName -Destination $target -Force
    }
    Write-UpdateLog "Portable files copied to $Destination"
}
catch {
    Write-UpdateLog "Portable update failed: $($_.Exception.Message)"
    exit 1
}

if (-not (Test-Path -LiteralPath $AppPath)) {
    Write-UpdateLog "Updated executable not found: $AppPath"
    exit 1
}

Start-Process -FilePath $AppPath
Write-UpdateLog "Updated portable app relaunched."

if ($Cleanup -and (Test-Path -LiteralPath $Cleanup -PathType Container)) {
    try { Remove-Item -LiteralPath $Cleanup -Recurse -Force } catch { }
}
