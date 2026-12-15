[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$GameDir
)

$ErrorActionPreference = "Stop"

$ResolvedGame = (Resolve-Path -LiteralPath $GameDir).Path
if (Test-Path -LiteralPath (Join-Path $ResolvedGame "Conquests\Civ3Conquests.exe")) {
    $ConquestsDir = Join-Path $ResolvedGame "Conquests"
} elseif (Test-Path -LiteralPath (Join-Path $ResolvedGame "Civ3Conquests.exe")) {
    $ConquestsDir = $ResolvedGame
} else {
    throw "Civ3Conquests.exe was not found in '$ResolvedGame' or '$ResolvedGame\Conquests'."
}

foreach ($pair in @(
    @("ifc23_orig.dll", "IFC23.dll"),
    @("sound_orig.dll", "sound.dll"),
    @("steam_api_orig.dll", "steam_api.dll")
)) {
    $backup = Get-ChildItem -LiteralPath $ConquestsDir -File | Where-Object { $_.Name -ieq $pair[0] } | Select-Object -First 1
    if ($backup) {
        $target = Join-Path $ConquestsDir $pair[1]
        if (Test-Path -LiteralPath $target) {
            Remove-Item -LiteralPath $target -Force
        }
        Move-Item -LiteralPath $backup.FullName -Destination $target
        Write-Host "Restored $($pair[1])"
    }
}

$native = Join-Path $ConquestsDir "civ3r_native.dll"
if (Test-Path -LiteralPath $native) {
    Remove-Item -LiteralPath $native -Force
    Write-Host "Removed civ3r_native.dll"
}

Write-Host "Civ3Renderer uninstalled from $ConquestsDir."
