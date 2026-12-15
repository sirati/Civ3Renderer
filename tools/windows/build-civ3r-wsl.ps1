<#
.SYNOPSIS
    Thin Windows setup bootstrapper for Civ3Renderer.

.DESCRIPTION
    Explains upfront what it will do and links to the manual guide
    (docs/nix-setup.md), asks whether you have Administrator privileges and
    whether you prefer a rootless Docker container (nixos/nix) or NixOS-WSL,
    optionally asks for Desktop and Start Menu shortcuts, boots the chosen
    Linux Nix environment, and hands off to the shared Rust TUI (civ3r-setup)
    for live progress, disk-usage reporting, and keep/delete selection.
#>
[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [string]$GameDir = "",

    [ValidateSet("Auto", "Docker", "NixOsWsl")]
    [string]$Backend = "Auto",

    [string]$RuntimeDir = "",
    [string]$DistroName = "NixOS",
    [string]$DistroLocation = "",
    [string]$ContainerName = "civ3r-nix-builder",
    [string]$DockerVolume = "civ3r-nix-work",
    [string]$RepoUrl = "https://github.com/sirati/Civ3Renderer.git",
    [string]$Branch = "master",
    [string]$RepoDir = "~/Civ3Renderer",
    [int]$Jobs = 0,
    [switch]$BuildOnly,
    [switch]$NoRegister,
    [switch]$DesktopShortcut,
    [switch]$StartMenuShortcut,
    [switch]$NoShortcuts,
    [switch]$Yes,
    [switch]$NoTui,
    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ManualGuideUrl = "https://github.com/sirati/Civ3Renderer/blob/master/docs/nix-setup.md"
$FlakeRef = "github:sirati/Civ3Renderer"

try {
    [Net.ServicePointManager]::SecurityProtocol = `
        [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {}

$DataRoot = if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA "Civ3Renderer" } else { Join-Path ([System.IO.Path]::GetTempPath()) "Civ3Renderer" }
$CacheDir = Join-Path $DataRoot "cache"
if ([string]::IsNullOrWhiteSpace($DistroLocation)) {
    $DistroLocation = Join-Path $DataRoot $DistroName
}
if (-not $DryRun) {
    New-Item -ItemType Directory -Path $CacheDir -Force | Out-Null
}

function Test-IsAdministrator {
    try {
        $id = [Security.Principal.WindowsIdentity]::GetCurrent()
        $p = New-Object Security.Principal.WindowsPrincipal($id)
        return $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    } catch { return $false }
}

function Test-DockerReady {
    if (-not (Get-Command "docker" -ErrorAction SilentlyContinue)) { return $false }
    try {
        $null = & docker info --format "{{.ServerVersion}}" 2>$null
        return ($LASTEXITCODE -eq 0)
    } catch { return $false }
}

function Test-WslReady {
    if (-not (Get-Command "wsl.exe" -ErrorAction SilentlyContinue)) { return $false }
    $prev = $env:WSL_UTF8; $env:WSL_UTF8 = "1"
    try {
        $null = & wsl.exe --status 2>$null
        return ($LASTEXITCODE -eq 0)
    } catch { return $false }
    finally { $env:WSL_UTF8 = $prev }
}

function Get-WslDistros {
    $prev = $env:WSL_UTF8; $env:WSL_UTF8 = "1"
    try {
        $raw = & wsl.exe --list --quiet 2>$null
        if ($LASTEXITCODE -ne 0) { return @() }
        $out = @()
        foreach ($l in $raw) {
            $t = ([string]$l -replace "`0", "").Trim()
            if (-not [string]::IsNullOrWhiteSpace($t)) { $out += $t }
        }
        return $out
    } finally { $env:WSL_UTF8 = $prev }
}

function Find-Civ3Installations {
    $candidates = @(
        "C:\Program Files (x86)\Steam\steamapps\common\Sid Meier's Civilization III Complete",
        "C:\Program Files\Steam\steamapps\common\Sid Meier's Civilization III Complete",
        "D:\SteamLibrary\steamapps\common\Sid Meier's Civilization III Complete",
        "C:\GOG Games\Civilization III Complete",
        "C:\Program Files (x86)\GOG Galaxy\Games\Civilization III Complete",
        "C:\Games\Civilization III Complete",
        "D:\Games\Civilization III Complete"
    )
    $found = @()
    foreach ($c in $candidates) {
        if ((Test-Path -LiteralPath (Join-Path $c "Conquests\Civ3Conquests.exe")) -or
            (Test-Path -LiteralPath (Join-Path $c "Civ3Conquests.exe"))) {
            $found += $c
        }
    }
    return $found
}

function Resolve-Civ3Paths {
    param([string]$InputPath)
    if ([string]::IsNullOrWhiteSpace($InputPath)) { return $null }
    $trimmed = $InputPath.Trim().Trim('"')
    if (-not (Test-Path -LiteralPath $trimmed)) { return $null }
    $resolved = (Resolve-Path -LiteralPath $trimmed).Path
    if (Test-Path -LiteralPath (Join-Path $resolved "Conquests\Civ3Conquests.exe")) {
        $conquests = Join-Path $resolved "Conquests"
        $root = $resolved
    } elseif (Test-Path -LiteralPath (Join-Path $resolved "Civ3Conquests.exe")) {
        $conquests = $resolved
        $root = Split-Path -Parent $resolved
    } else { return $null }
    $hasC3x = (Test-Path -LiteralPath (Join-Path $conquests "default.c3x_config.ini")) -or
              (Test-Path -LiteralPath (Join-Path $conquests "c3x"))
    return [PSCustomObject]@{ GameRoot = $root; ConquestsDir = $conquests; HasC3x = $hasC3x }
}

function Convert-WinToWslPath {
    param([string]$WinPath)
    $full = [System.IO.Path]::GetFullPath($WinPath)
    if ($full -match '^([A-Za-z]):\\(.*)$') {
        return "/mnt/$($Matches[1].ToLowerInvariant())/$($Matches[2] -replace '\\', '/')"
    }
    throw "Cannot convert '$WinPath' to a /mnt/<drive> WSL path."
}

function New-WindowsShortcut {
    param([string]$ShortcutPath, [string]$TargetPath, [string]$WorkingDirectory, [string]$IconLocation = "")
    $parent = Split-Path -Parent $ShortcutPath
    if (-not (Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $shell = New-Object -ComObject WScript.Shell
    $sc = $shell.CreateShortcut($ShortcutPath)
    $sc.TargetPath = $TargetPath
    $sc.WorkingDirectory = $WorkingDirectory
    $sc.Description = "Civilization III: Conquests (Civ3Renderer)"
    if (-not [string]::IsNullOrWhiteSpace($IconLocation)) { $sc.IconLocation = $IconLocation }
    $sc.Save()
}

function Parse-ActionFile {
    param([string]$Path)
    $map = @{}
    if (Test-Path -LiteralPath $Path) {
        foreach ($line in (Get-Content -LiteralPath $Path)) {
            $idx = $line.IndexOf('=')
            if ($idx -gt 0) {
                $map[$line.Substring(0, $idx).Trim()] = $line.Substring($idx + 1).Trim()
            }
        }
    }
    return $map
}

function Invoke-WslBashB64 {
    param([string]$Distro, [string]$Script)
    $lf = $Script -replace "`r`n", "`n"
    $b64 = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($lf))
    & wsl.exe -d $Distro -- /bin/sh -c "printf '%s' '$b64' | base64 -d | /bin/bash -l"
    return $LASTEXITCODE
}

function Invoke-DockerBashB64 {
    param([string]$Container, [string]$Script, [string[]]$ExtraArgs = @())
    $lf = $Script -replace "`r`n", "`n"
    $b64 = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($lf))
    $args = @("exec") + $ExtraArgs + @($Container, "sh", "-c", "printf '%s' '$b64' | base64 -d | sh")
    & docker @args
    return $LASTEXITCODE
}

# ---------------------------------------------------------------------------
# 1. Upfront disclosure, admin question, backend choice, shortcuts & game dir
# ---------------------------------------------------------------------------

Write-Host ""
Write-Host "==============================================================================" -ForegroundColor Cyan
Write-Host "  Civ3Renderer - Guided Windows Setup" -ForegroundColor White
Write-Host "==============================================================================" -ForegroundColor Cyan
Write-Host ""
Write-Host "What this script will do:" -ForegroundColor Yellow
Write-Host "  1. Prepare a Linux Nix environment using your chosen mode:"
Write-Host "     - Rootless container (Docker 'nixos/nix'): no new WSL distro, no host"
Write-Host "       admin rights required, and easy to remove after compiling."
Write-Host "     - NixOS-WSL: enables WSL2 (needs admin once if not yet enabled),"
Write-Host "       downloads & imports NixOS-WSL into $DistroLocation."
Write-Host "  2. Launch the shared Rust progress TUI (civ3r-setup) inside the Linux"
Write-Host "     environment to clone $RepoUrl and compile 'nix run .#build-windows'."
Write-Host "  3. Copy the compiled bundle into Windows, back up IFC23.dll and sound.dll,"
Write-Host "     install Civ3Renderer, optionally add Desktop/Start Menu shortcuts, and"
Write-Host "     keep or delete the build environment according to your choice in the TUI."
Write-Host ""
Write-Host "Prefer to follow the manual step-by-step commands instead?" -ForegroundColor DarkCyan
Write-Host "  $ManualGuideUrl" -ForegroundColor Cyan
Write-Host ""

$dockerOk = if ($DryRun) { $true } else { Test-DockerReady }
$wslOk = if ($DryRun) { $true } else { Test-WslReady }
$SelectedBackend = $Backend
$NoRegisterEffective = [bool]$NoRegister
$WantDesktop = [bool]$DesktopShortcut
$WantStartMenu = [bool]$StartMenuShortcut
$TotalCpus = [Math]::Max(1, [Environment]::ProcessorCount)
$EffectiveJobs = if ($Jobs -gt 0) { [Math]::Min($TotalCpus, $Jobs) } else { 0 }
$PrefetchJob = $null

if ($Yes -or [Console]::IsInputRedirected) {
    if ($SelectedBackend -eq "Auto") {
        $SelectedBackend = if ($dockerOk -and (-not $wslOk)) { "Docker" } else { "NixOsWsl" }
    }
    if ($EffectiveJobs -le 0) { $EffectiveJobs = $TotalCpus }
} else {
    $adminAns = Read-Host "1. Do you have Administrator privileges on this Windows machine? [Y/n]"
    $hasAdmin = ([string]::IsNullOrWhiteSpace($adminAns) -or $adminAns.Trim().ToLowerInvariant() -in @("y", "yes"))

    if ($SelectedBackend -eq "Auto") {
        $dockerTag = if ($dockerOk) { "Docker running" } else { "Docker Desktop not detected" }
        $wslTag = if ($wslOk) { "WSL2 ready" } else { "needs admin once to enable WSL2" }
        if ($hasAdmin) {
            Write-Host ""
            Write-Host "2. Do you want a rootless container or an admin-capable NixOS-WSL install?" -ForegroundColor White
            Write-Host "  [1] Rootless container  (Docker 'nixos/nix'; $dockerTag; easiest cleanup)"
            Write-Host "  [2] NixOS-WSL           ($wslTag; installs NixOS in WSL2 + registers DirectPlay)"
            $defPick = if ($dockerOk) { "1" } else { "2" }
            while ($true) {
                $p = Read-Host "Select mode [1/2] (default: $defPick)"
                if ([string]::IsNullOrWhiteSpace($p)) { $p = $defPick }
                if ($p.Trim() -eq "1") { $SelectedBackend = "Docker"; break }
                if ($p.Trim() -eq "2") { $SelectedBackend = "NixOsWsl"; break }
                Write-Host "Enter 1 or 2." -ForegroundColor Red
            }
        } else {
            Write-Host ""
            Write-Host "Continuing without Administrator privileges:" -ForegroundColor Yellow
            Write-Host "  [1] Docker container  ($dockerTag)"
            Write-Host "  [2] Existing WSL2     ($wslTag)"
            $defPick = if ($dockerOk) { "1" } else { "2" }
            while ($true) {
                $p = Read-Host "Select non-admin backend [1/2] (default: $defPick)"
                if ([string]::IsNullOrWhiteSpace($p)) { $p = $defPick }
                if ($p.Trim() -eq "1") { $SelectedBackend = "Docker"; break }
                if ($p.Trim() -eq "2") { $SelectedBackend = "NixOsWsl"; break }
                Write-Host "Enter 1 or 2." -ForegroundColor Red
            }
            $NoRegisterEffective = $true
        }
    }

    # Start background Nix prefetch & eval if the chosen environment is already up,
    # so dependencies download and evaluate while the user answers the remaining prompts.
    if ((-not $DryRun) -and $SelectedBackend -eq "Docker" -and $dockerOk) {
        $cState = (& docker container inspect -f "{{.State.Running}}" $ContainerName 2>$null | Out-String).Trim()
        if ($LASTEXITCODE -eq 0 -and $cState -eq "true") {
            Write-Host "(Prefetching Nix dependencies and evaluating flake in the background...)" -ForegroundColor DarkGray
            $PrefetchJob = Start-Job -ScriptBlock {
                param($cn, $ref, $br)
                $sh = "set -eu`nprog=`$(nix --extra-experimental-features 'nix-command flakes' --option sandbox false eval --raw '$ref/$br#apps.x86_64-linux.build-windows.program' 2>/dev/null || true)`n[ -n `"`$prog`" ] && printf '%s\n' `"`$prog`" > /work/.prefetched-build-prog || true`nnix --extra-experimental-features 'nix-command flakes' --option sandbox false build --no-link '$ref/$br#setup-tui' >/dev/null 2>&1 || true`n"
                $b64 = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($sh))
                & docker exec -e HOME=/work/home $cn sh -c "printf '%s' '$b64' | base64 -d | sh"
            } -ArgumentList $ContainerName, $FlakeRef, $Branch
        }
    } elseif ((-not $DryRun) -and $SelectedBackend -eq "NixOsWsl" -and $wslOk) {
        $existingNow = Get-WslDistros | Where-Object { $_ -ieq $DistroName } | Select-Object -First 1
        if ($existingNow) {
            Write-Host "(Prefetching Nix dependencies and evaluating flake in the background...)" -ForegroundColor DarkGray
            $PrefetchJob = Start-Job -ScriptBlock {
                param($dn, $ref, $br)
                $env:WSL_UTF8 = "1"
                $sh = "set -eu`nprog=`$(nix --extra-experimental-features 'nix-command flakes' eval --raw '$ref/$br#apps.x86_64-linux.build-windows.program' 2>/dev/null || true)`n[ -n `"`$prog`" ] && printf '%s\n' `"`$prog`" > `"`$HOME/.civ3r-prefetched-build-prog`" || true`nnix --extra-experimental-features 'nix-command flakes' build --no-link '$ref/$br#setup-tui' >/dev/null 2>&1 || true`n"
                $b64 = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($sh))
                & wsl.exe -d $dn -- /bin/sh -c "printf '%s' '$b64' | base64 -d | /bin/bash -l"
            } -ArgumentList $existingNow, $FlakeRef, $Branch
        }
    }

    if ($EffectiveJobs -le 0) {
        $defJobs = if ($TotalCpus -gt 2) { $TotalCpus - 2 } else { $TotalCpus }
        Write-Host ""
        while ($true) {
            $jAns = Read-Host "How many CPU cores/jobs should compilation use? [1-$TotalCpus] (default: $defJobs)"
            if ([string]::IsNullOrWhiteSpace($jAns)) { $EffectiveJobs = $defJobs; break }
            if ($jAns.Trim() -match '^\d+$') {
                $v = [int]$jAns.Trim()
                if ($v -ge 1 -and $v -le $TotalCpus) { $EffectiveJobs = $v; break }
            }
            Write-Host "Enter an integer between 1 and $TotalCpus." -ForegroundColor Red
        }
    }

    if ((-not $BuildOnly) -and (-not $NoShortcuts)) {
        Write-Host ""
        if (-not $DesktopShortcut) {
            $a = Read-Host "Create a Desktop shortcut for Civilization III (Civ3Renderer)? [Y/n]"
            $WantDesktop = ([string]::IsNullOrWhiteSpace($a) -or $a.Trim().ToLowerInvariant() -in @("y", "yes"))
        }
        if (-not $StartMenuShortcut) {
            $a = Read-Host "Create a Start Menu shortcut for Civilization III (Civ3Renderer)? [Y/n]"
            $WantStartMenu = ([string]::IsNullOrWhiteSpace($a) -or $a.Trim().ToLowerInvariant() -in @("y", "yes"))
        }
    }

    Write-Host ""
    $go = Read-Host "Proceed using $SelectedBackend ($EffectiveJobs core(s))? [Y/n]"
    if (-not [string]::IsNullOrWhiteSpace($go) -and $go.Trim().ToLowerInvariant() -notin @("y", "yes")) {
        if ($null -ne $PrefetchJob) { Stop-Job $PrefetchJob -ErrorAction SilentlyContinue; Remove-Job $PrefetchJob -Force -ErrorAction SilentlyContinue }
        Write-Host "Cancelled. Manual instructions: $ManualGuideUrl" -ForegroundColor Yellow
        exit 0
    }
}

if ($null -ne $PrefetchJob) {
    Wait-Job $PrefetchJob | Out-Null
    Remove-Job $PrefetchJob -Force -ErrorAction SilentlyContinue
}

$GameInfo = $null
if ((-not $BuildOnly) -and (-not $DryRun)) {
    if (-not [string]::IsNullOrWhiteSpace($GameDir)) {
        $GameInfo = Resolve-Civ3Paths -InputPath $GameDir
        if ($null -eq $GameInfo) { throw "Civ3Conquests.exe was not found in '$GameDir' or '$GameDir\Conquests'." }
    } elseif (-not [Console]::IsInputRedirected) {
        Write-Host ""
        $detected = Find-Civ3Installations
        if ($detected.Count -gt 0) {
            Write-Host "Detected Civilization III installations:" -ForegroundColor Green
            for ($i = 0; $i -lt $detected.Count; $i++) { Write-Host ("  [{0}] {1}" -f ($i + 1), $detected[$i]) }
        }
        while ($null -eq $GameInfo -and (-not $BuildOnly)) {
            $prompt = if ($detected.Count -gt 0) { "Enter [1-$($detected.Count)], a full folder path, or 'build-only'" } else { "Enter path to Civilization III Complete (or 'build-only')" }
            $ans = Read-Host $prompt
            if ([string]::IsNullOrWhiteSpace($ans)) { continue }
            if ($ans.Trim().ToLowerInvariant() -eq "build-only") { $BuildOnly = $true; break }
            $cand = $ans.Trim()
            if ($detected.Count -gt 0 -and $cand -match '^\d+$') {
                $idx = [int]$cand - 1
                if ($idx -ge 0 -and $idx -lt $detected.Count) { $cand = $detected[$idx] }
            }
            $GameInfo = Resolve-Civ3Paths -InputPath $cand
            if ($null -eq $GameInfo) { Write-Host "Civ3Conquests.exe not found in '$cand'." -ForegroundColor Red }
        }
    } else {
        throw "Specify -GameDir '<path to Civilization III Complete>' or pass -BuildOnly."
    }
}

$EffectiveRuntimeDir = $RuntimeDir
if ([string]::IsNullOrWhiteSpace($EffectiveRuntimeDir)) {
    $EffectiveRuntimeDir = if ($BuildOnly -or $null -eq $GameInfo) { Join-Path $DataRoot "dist\windows" } else { Join-Path $GameInfo.GameRoot "civ3r-wow64" }
}

# ---------------------------------------------------------------------------
# 2. Boot container or NixOS-WSL and hand off to shared Rust TUI (civ3r-setup)
# ---------------------------------------------------------------------------

$tuiFlags = @("--host-os", "windows", "--target", "windows", "--repo-url", $RepoUrl, "--branch", $Branch, "--jobs", [string]$EffectiveJobs)
if ($Yes) { $tuiFlags += "--yes" }
if ($NoTui) { $tuiFlags += "--no-tui" }
if ($DryRun) { $tuiFlags += "--dry-run" }

$ActionFileHost = Join-Path $CacheDir "civ3r-actions.env"
if (Test-Path -LiteralPath $ActionFileHost) { Remove-Item -LiteralPath $ActionFileHost -Force }

if ($DryRun) {
    Write-Host "[dry-run] Backend: $SelectedBackend | RuntimeDir: $EffectiveRuntimeDir | Shortcuts: Desktop=$WantDesktop StartMenu=$WantStartMenu"
    Write-Host "[dry-run] Would launch shared Rust TUI ($FlakeRef/$Branch#setup-tui) with: $($tuiFlags -join ' ')"
    exit 0
}

if ($SelectedBackend -eq "Docker") {
    if (-not (Test-DockerReady)) {
        throw "Docker daemon is not running. Start Docker Desktop or re-run with -Backend NixOsWsl."
    }
    Write-Host "==> Starting nixos/nix container '$ContainerName'..." -ForegroundColor Cyan
    & docker pull nixos/nix:latest
    if ($LASTEXITCODE -ne 0) { throw "docker pull nixos/nix:latest failed." }
    $null = & docker volume create $DockerVolume
    $running = (& docker container inspect -f "{{.State.Running}}" $ContainerName 2>$null)
    if ($LASTEXITCODE -ne 0) {
        & docker run -d --name $ContainerName -v "${DockerVolume}:/work" nixos/nix:latest sleep infinity | Out-Null
    } elseif (($running | Out-String).Trim() -ne "true") {
        & docker start $ContainerName | Out-Null
    }
    $null = Invoke-DockerBashB64 -Container $ContainerName -Script @'
set -eu
mkdir -p /etc/nix /work/home /work/cargo /work/rustup
if ! grep -q experimental-features /etc/nix/nix.conf 2>/dev/null; then
  printf 'experimental-features = nix-command flakes\nsandbox = false\n' >> /etc/nix/nix.conf
fi
'@

    $savedFlag = @()
    $savedProg = (& docker exec $ContainerName sh -c 'cat /work/.prefetched-build-prog 2>/dev/null || true' | Out-String).Trim()
    if (-not [string]::IsNullOrWhiteSpace($savedProg)) {
        $savedFlag = @("--saved-build-prog", $savedProg)
    }

    $ttyArgs = if ([Console]::IsInputRedirected -or [Console]::IsOutputRedirected) { @("-i") } else { @("-it") }
    $execArgs = @("exec") + $ttyArgs + @(
        "-e", "HOME=/work/home", "-e", "CARGO_HOME=/work/cargo", "-e", "RUSTUP_HOME=/work/rustup",
        "-e", "CARGO_BUILD_JOBS=$EffectiveJobs",
        $ContainerName,
        "nix", "--extra-experimental-features", "nix-command flakes", "--option", "sandbox", "false",
        "--max-jobs", [string]$EffectiveJobs, "--cores", [string]$EffectiveJobs,
        "run", "$FlakeRef/$Branch#setup-tui", "--",
        "--backend", "docker", "--repo-dir", "/work/Civ3Renderer",
        "--action-file", "/work/.civ3r-actions", "--log-file", "/work/civ3r-setup.log"
    ) + $savedFlag + $tuiFlags
    & docker @execArgs
    if ($LASTEXITCODE -ne 0) { throw "civ3r-setup failed inside Docker container (exit code $LASTEXITCODE)." }

    $null = & docker cp "${ContainerName}:/work/.civ3r-actions" $ActionFileHost 2>$null
    $actions = Parse-ActionFile -Path $ActionFileHost

    Write-Host "==> Copying compiled Windows bundle out of container to $EffectiveRuntimeDir..." -ForegroundColor Cyan
    New-Item -ItemType Directory -Path $EffectiveRuntimeDir -Force | Out-Null
    & docker cp "${ContainerName}:/work/Civ3Renderer/dist/windows/." $EffectiveRuntimeDir
    if ($LASTEXITCODE -ne 0) { throw "docker cp failed." }

    if ($actions["DELETE_ENV"] -eq "1") {
        Write-Host "==> Deleting Docker container '$ContainerName' and volume '$DockerVolume'..." -ForegroundColor Yellow
        $null = & docker rm -f $ContainerName 2>$null
        $null = & docker volume rm $DockerVolume 2>$null
    }
} else {
    if (-not (Test-WslReady)) {
        if (-not (Test-IsAdministrator)) {
            throw "WSL2 is not enabled yet. Re-run PowerShell as Administrator to install WSL2 automatically, then reboot."
        }
        Write-Host "==> Enabling WSL2..." -ForegroundColor Cyan
        & wsl.exe --install --no-distribution
        if ($LASTEXITCODE -ne 0) {
            Write-Host "==> Inbox wsl.exe did not support --no-distribution; enabling Windows features and installing Microsoft WSL MSI..." -ForegroundColor Yellow
            Enable-WindowsOptionalFeature -Online -FeatureName VirtualMachinePlatform -All -NoRestart | Out-Null
            Enable-WindowsOptionalFeature -Online -FeatureName Microsoft-Windows-Subsystem-Linux -All -NoRestart | Out-Null
            $rel = Invoke-RestMethod "https://api.github.com/repos/microsoft/WSL/releases/latest"
            $msiUrl = ($rel.assets | Where-Object { $_.name -like "*x64.msi" } | Select-Object -First 1).browser_download_url
            $msiPath = Join-Path $CacheDir "wsl.msi"
            & curl.exe -fL $msiUrl -o $msiPath
            if ($LASTEXITCODE -ne 0) { throw "Failed to download Microsoft WSL MSI." }
            $msiProc = Start-Process msiexec.exe -ArgumentList "/i `"$msiPath`" /qn /norestart" -Wait -PassThru
            if ($msiProc.ExitCode -ne 0 -and $msiProc.ExitCode -ne 3010) { throw "WSL MSI installation failed with exit code $($msiProc.ExitCode)." }
        }
        if (-not (Test-WslReady)) {
            Write-Host "WSL2 enabled; reboot Windows and re-run this script to finish installing NixOS-WSL." -ForegroundColor Yellow
            exit 0
        }
    }
    $null = & wsl.exe --set-default-version 2 2>$null

    $distros = Get-WslDistros
    $existing = $distros | Where-Object { $_ -ieq $DistroName } | Select-Object -First 1
    if (-not $existing) {
        $wslImg = Join-Path $CacheDir "nixos.wsl"
        if (-not (Test-Path -LiteralPath $wslImg)) {
            Write-Host "==> Downloading latest NixOS-WSL image (~600 MB)..." -ForegroundColor Cyan
            & curl.exe -fL "https://github.com/nix-community/NixOS-WSL/releases/latest/download/nixos.wsl" -o $wslImg
            if ($LASTEXITCODE -ne 0) { throw "Failed to download nixos.wsl." }
        }
        New-Item -ItemType Directory -Path $DistroLocation -Force | Out-Null
        Write-Host "==> Importing NixOS-WSL as '$DistroName' into $DistroLocation..." -ForegroundColor Cyan
        & wsl.exe --import $DistroName $DistroLocation $wslImg --version 2
        if ($LASTEXITCODE -ne 0) { throw "wsl --import failed." }
    } else {
        $DistroName = $existing
    }

    # Ensure nix-daemon is up (restart once on first NixOS-WSL boot if needed)
    $rc = Invoke-WslBashB64 -Distro $DistroName -Script "nix --extra-experimental-features 'nix-command flakes' store info >/dev/null 2>&1"
    if ($rc -ne 0) {
        $null = & wsl.exe --terminate $DistroName 2>$null
        Start-Sleep -Seconds 2
    }

    $actionWsl = Convert-WinToWslPath -WinPath $ActionFileHost
    $flagsJoined = ($tuiFlags | ForEach-Object { "'" + ($_ -replace "'", "'\\''") + "'" }) -join " "
    $wslScript = @"
set -euo pipefail
export PATH="/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:`$HOME/.nix-profile/bin:`$PATH"
export CARGO_BUILD_JOBS=$EffectiveJobs
mkdir -p "`$HOME/.config/nix"
grep -q experimental-features "`$HOME/.config/nix/nix.conf" 2>/dev/null || printf 'experimental-features = nix-command flakes\n' >> "`$HOME/.config/nix/nix.conf"
RAW='$RepoDir'
case "`$RAW" in
  "~") RD="`$HOME" ;;
  "~/"*) RD="`$HOME/`${RAW#~/}" ;;
  *) RD="`$RAW" ;;
esac
SAVED_ARGS=()
if [ -s "`$HOME/.civ3r-prefetched-build-prog" ]; then
  SAVED_ARGS=(--saved-build-prog "`$(cat "`$HOME/.civ3r-prefetched-build-prog")")
fi
nix --extra-experimental-features 'nix-command flakes' --max-jobs $EffectiveJobs --cores $EffectiveJobs \
  run '$FlakeRef/$Branch#setup-tui' -- \
  --backend nixos-wsl --repo-dir "`$RD" --action-file '$actionWsl' --log-file "`$HOME/civ3r-setup.log" \
  "`${SAVED_ARGS[@]}" $flagsJoined
"@
    $rc = Invoke-WslBashB64 -Distro $DistroName -Script $wslScript
    if ($rc -ne 0) { throw "civ3r-setup failed inside NixOS-WSL (exit code $rc)." }

    $actions = Parse-ActionFile -Path $ActionFileHost

    Write-Host "==> Copying compiled Windows bundle out of WSL to $EffectiveRuntimeDir..." -ForegroundColor Cyan
    New-Item -ItemType Directory -Path $EffectiveRuntimeDir -Force | Out-Null
    $runtimeWsl = Convert-WinToWslPath -WinPath $EffectiveRuntimeDir
    $copyScript = @"
set -euo pipefail
RAW='$RepoDir'
case "`$RAW" in
  "~") RD="`$HOME" ;;
  "~/"*) RD="`$HOME/`${RAW#~/}" ;;
  *) RD="`$RAW" ;;
esac
mkdir -p '$runtimeWsl'
cp -R --no-preserve=mode "`$RD/dist/windows/." '$runtimeWsl/'
"@
    $rc = Invoke-WslBashB64 -Distro $DistroName -Script $copyScript
    if ($rc -ne 0) { throw "Failed to copy dist/windows out of WSL (exit code $rc)." }

    if ($actions["DELETE_ENV"] -eq "1") {
        Write-Host "==> Unregistering NixOS-WSL distribution '$DistroName' as requested..." -ForegroundColor Yellow
        $null = & wsl.exe --unregister $DistroName 2>$null
    }
}

# ---------------------------------------------------------------------------
# 3. Install into Civilization III & create requested shortcuts
# ---------------------------------------------------------------------------

if ($BuildOnly) {
    Write-Host ""
    Write-Host "Bundle ready at: $EffectiveRuntimeDir" -ForegroundColor Green
    exit 0
}

$installer = Join-Path $EffectiveRuntimeDir "install-windows.ps1"
if (-not (Test-Path -LiteralPath $installer)) {
    throw "Expected installer script not found at '$installer'."
}

$installParams = @{ GameDir = $GameInfo.ConquestsDir; RuntimeDir = $EffectiveRuntimeDir }
if ($NoRegisterEffective) { $installParams["NoRegister"] = $true }
& $installer @installParams

$launcherPath = Join-Path $EffectiveRuntimeDir "Play Civilization III (Civ3Renderer).cmd"
$iconExe = Join-Path $GameInfo.ConquestsDir "Civ3Conquests.exe"
$iconLoc = if (Test-Path -LiteralPath $iconExe) { "$iconExe,0" } else { "" }

if ($WantDesktop) {
    $deskLnk = Join-Path ([Environment]::GetFolderPath("Desktop")) "Civilization III (Civ3Renderer).lnk"
    New-WindowsShortcut -ShortcutPath $deskLnk -TargetPath $launcherPath -WorkingDirectory $EffectiveRuntimeDir -IconLocation $iconLoc
    Write-Host "Created Desktop shortcut: $deskLnk" -ForegroundColor Green
}
if ($WantStartMenu) {
    $startLnk = Join-Path ([Environment]::GetFolderPath("Programs")) "Civilization III (Civ3Renderer).lnk"
    New-WindowsShortcut -ShortcutPath $startLnk -TargetPath $launcherPath -WorkingDirectory $EffectiveRuntimeDir -IconLocation $iconLoc
    Write-Host "Created Start Menu shortcut: $startLnk" -ForegroundColor Green
}
