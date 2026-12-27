[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$GameDir,

    [Parameter(Mandatory = $false)]
    [string]$RuntimeDir = "",

    [switch]$NoRegister
)

$ErrorActionPreference = "Stop"

$BundleDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$ResolvedGame = (Resolve-Path -LiteralPath $GameDir).Path

if (Test-Path -LiteralPath (Join-Path $ResolvedGame "Conquests\Civ3Conquests.exe")) {
    $GameRoot = $ResolvedGame
    $ConquestsDir = Join-Path $ResolvedGame "Conquests"
} elseif (Test-Path -LiteralPath (Join-Path $ResolvedGame "Civ3Conquests.exe")) {
    $ConquestsDir = $ResolvedGame
    $GameRoot = Split-Path -Parent $ResolvedGame
} else {
    throw "Civ3Conquests.exe was not found in '$ResolvedGame' or '$ResolvedGame\Conquests'."
}

$HasC3x = (Test-Path -LiteralPath (Join-Path $ConquestsDir "default.c3x_config.ini")) -or
          (Test-Path -LiteralPath (Join-Path $ConquestsDir "c3x"))
if (-not $HasC3x) {
    $C3xSubdir = Get-ChildItem -LiteralPath $ConquestsDir -Directory -ErrorAction SilentlyContinue |
        Where-Object {
            ($_.Name -ilike "c3x*") -or
            (Test-Path -LiteralPath (Join-Path $_.FullName "default.c3x_config.ini"))
        } | Select-Object -First 1
    if ($C3xSubdir) {
        $HasC3x = $true
    }
}
if (-not $HasC3x) {
    $ExePath = Join-Path $ConquestsDir "Civ3Conquests.exe"
    if (Test-Path -LiteralPath $ExePath) {
        try {
            $HeaderBytes = New-Object byte[] 4096
            $Stream = [System.IO.File]::OpenRead($ExePath)
            try {
                $ReadLen = $Stream.Read($HeaderBytes, 0, $HeaderBytes.Length)
            } finally {
                $Stream.Dispose()
            }
            $HeaderAscii = [System.Text.Encoding]::ASCII.GetString($HeaderBytes, 0, $ReadLen)
            if ($HeaderAscii.Contains(".c3xdat")) {
                $HasC3x = $true
            }
        } catch {
        }
    }
}
if (-not $HasC3x) {
    Write-Warning "C3X files (default.c3x_config.ini) were not detected in '$ConquestsDir'. Make sure C3X is installed before running Civ3Renderer."
}

$Running = Get-Process -Name "Civ3Conquests", "wine-host" -ErrorAction SilentlyContinue
if ($Running) {
    throw "Civilization III or wine-host is currently running. Close the game before installing."
}

if ([string]::IsNullOrWhiteSpace($RuntimeDir)) {
    $RuntimeDir = Join-Path $GameRoot "civ3r-wow64"
}
$RuntimeDir = [System.IO.Path]::GetFullPath($RuntimeDir)

foreach ($req in @("IFC23.dll", "sound.dll", "dllpath\i386-windows\civ3r_native.dll", "dllpath\x86_64-native\civ3r_native.dll")) {
    $p = Join-Path $BundleDir $req
    if (-not (Test-Path -LiteralPath $p)) {
        throw "Bundle is missing required file: $p"
    }
}

function Backup-OriginalDll {
    param([string]$Dir, [string]$Name, [string]$BackupName)
    $orig = Get-ChildItem -LiteralPath $Dir -File | Where-Object { $_.Name -ieq $BackupName } | Select-Object -First 1
    if ($orig) {
        return
    }
    $cur = Get-ChildItem -LiteralPath $Dir -File | Where-Object { $_.Name -ieq $Name } | Select-Object -First 1
    if (-not $cur) {
        throw "Original $Name not found in '$Dir'."
    }
    Move-Item -LiteralPath $cur.FullName -Destination (Join-Path $Dir $BackupName)
    Write-Host "Backed up $($cur.Name) -> $BackupName"
}

Backup-OriginalDll -Dir $ConquestsDir -Name "IFC23.dll" -BackupName "ifc23_orig.dll"
Backup-OriginalDll -Dir $ConquestsDir -Name "sound.dll" -BackupName "sound_orig.dll"

Copy-Item -LiteralPath (Join-Path $BundleDir "IFC23.dll") -Destination (Join-Path $ConquestsDir "IFC23.dll") -Force
Copy-Item -LiteralPath (Join-Path $BundleDir "sound.dll") -Destination (Join-Path $ConquestsDir "sound.dll") -Force
Copy-Item -LiteralPath (Join-Path $BundleDir "dllpath\i386-windows\civ3r_native.dll") -Destination (Join-Path $ConquestsDir "civ3r_native.dll") -Force

$SteamShim = Join-Path $BundleDir "steam_api.dll"
$HasSteam = (Get-ChildItem -LiteralPath $ConquestsDir -File | Where-Object { $_.Name -ieq "steam_api.dll" -or $_.Name -ieq "steam_api_orig.dll" } | Select-Object -First 1)
if ((Test-Path -LiteralPath $SteamShim) -and $HasSteam) {
    Backup-OriginalDll -Dir $ConquestsDir -Name "steam_api.dll" -BackupName "steam_api_orig.dll"
    Copy-Item -LiteralPath $SteamShim -Destination (Join-Path $ConquestsDir "steam_api.dll") -Force
}

New-Item -ItemType Directory -Path $RuntimeDir -Force | Out-Null

$SrcPath = (Resolve-Path -LiteralPath $BundleDir).Path
$DstPath = (Resolve-Path -LiteralPath $RuntimeDir).Path
if ($SrcPath.TrimEnd('\') -ine $DstPath.TrimEnd('\')) {
    foreach ($sub in @("dllpath", "runtime", "directplay")) {
        $src = Join-Path $BundleDir $sub
        if (Test-Path -LiteralPath $src) {
            $dst = Join-Path $RuntimeDir $sub
            if (Test-Path -LiteralPath $dst) {
                Remove-Item -LiteralPath $dst -Recurse -Force
            }
            Copy-Item -LiteralPath $src -Destination $dst -Recurse -Force
        }
    }
    foreach ($file in @("civ3r-wow64.cmd", "uninstall-windows.ps1")) {
        $src = Join-Path $BundleDir $file
        if (Test-Path -LiteralPath $src) {
            Copy-Item -LiteralPath $src -Destination (Join-Path $RuntimeDir $file) -Force
        }
    }
}

$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$PathsCmd = "@echo off`r`nchcp 65001 >nul 2>&1`r`nset `"CIV3R_CONQUESTS=$ConquestsDir`"`r`n"
[System.IO.File]::WriteAllText((Join-Path $RuntimeDir "civ3r-paths.cmd"), $PathsCmd, $Utf8NoBom)

$PlayCmd = "@echo off`r`ncall `"%~dp0civ3r-wow64.cmd`" %*`r`n"
$LauncherPath = Join-Path $RuntimeDir "Play Civilization III (Civ3Renderer).cmd"
[System.IO.File]::WriteAllText($LauncherPath, $PlayCmd, $Utf8NoBom)

$WineHost = Join-Path $RuntimeDir "runtime\wine-host.exe"
$SysRoot = if ([string]::IsNullOrWhiteSpace($env:SystemRoot)) { "C:\Windows" } else { $env:SystemRoot }
$RegSvr = Join-Path $SysRoot "SysWOW64\regsvr32.exe"
$DpSrc = Join-Path $RuntimeDir "directplay"
$DpDst = Join-Path $RuntimeDir "runtime\native-wine\i386-windows"

function Test-DirectPlayClsidValid {
    param(
        [string]$Clsid,
        [string]$SysRoot,
        [string]$DpDir
    )
    $keyPath = "HKLM:\SOFTWARE\WOW6432Node\Classes\CLSID\$Clsid\InprocServer32"
    if (-not (Test-Path -LiteralPath $keyPath)) {
        return $false
    }
    try {
        $item = Get-ItemProperty -LiteralPath $keyPath -ErrorAction Stop
        $prop = $item.PSObject.Properties['(default)']
        if (-not $prop -or [string]::IsNullOrWhiteSpace([string]$prop.Value)) {
            return $false
        }
        $raw = ([string]$prop.Value).Trim().Trim('"').Trim()
        if ([string]::IsNullOrWhiteSpace($raw)) {
            return $false
        }
        $expanded = [Environment]::ExpandEnvironmentVariables($raw)
        if ($expanded.Contains('\') -or $expanded.Contains('/') -or $expanded.Contains(':')) {
            if ([IO.File]::Exists($expanded)) {
                return $true
            }
            $normRoot = $SysRoot.TrimEnd('\', '/')
            $sys32Prefix = "$normRoot\system32\"
            if ($expanded.Replace('/', '\').ToLowerInvariant().StartsWith($sys32Prefix.ToLowerInvariant())) {
                $rest = $expanded.Replace('/', '\').Substring($sys32Prefix.Length)
                if ([IO.File]::Exists((Join-Path "$normRoot\SysWOW64" $rest))) {
                    return $true
                }
            }
            return $false
        }
        if ([IO.File]::Exists((Join-Path "$SysRoot\SysWOW64" $expanded))) {
            return $true
        }
        if ([IO.File]::Exists((Join-Path $DpDir $expanded))) {
            return $true
        }
        return $false
    } catch {
        return $false
    }
}

function Test-DirectPlayRegistered {
    param(
        [string]$SysRoot,
        [string]$DpDir
    )
    if (-not (Test-Path -LiteralPath "HKLM:\SOFTWARE\WOW6432Node\Microsoft\DirectPlay8\Service Providers")) {
        return $false
    }
    foreach ($clsid in @(
        "{286F484D-375E-4458-A272-B138E2F80A6A}",
        "{EBFE7BA0-628D-11D2-AE0F-006097B01411}",
        "{D1EB6D20-8923-11D0-9D97-00A0C90A43CB}"
    )) {
        if (-not (Test-DirectPlayClsidValid -Clsid $clsid -SysRoot $SysRoot -DpDir $DpDir)) {
            return $false
        }
    }
    return $true
}

if (Test-Path -LiteralPath $DpSrc) {
    New-Item -ItemType Directory -Path $DpDst -Force | Out-Null
    Copy-Item -Path (Join-Path $DpSrc "*") -Destination $DpDst -Force

    $DpRegistered = Test-DirectPlayRegistered -SysRoot $SysRoot -DpDir $DpDst
    if ((-not $NoRegister) -and (-not $DpRegistered)) {
        if (Test-Path -LiteralPath $RegSvr) {
            Write-Host "Registering DirectPlay 8 DLLs in the 32-bit registry view..."
            foreach ($dll in @("dplayx.dll", "dpnet.dll", "dpnhpast.dll", "dpnhupnp.dll")) {
                $dllPath = Join-Path $DpDst $dll
                if (Test-Path -LiteralPath $dllPath) {
                    $proc = Start-Process -FilePath $RegSvr -ArgumentList "/s `"$dllPath`"" -WorkingDirectory $DpDst -Wait -PassThru
                    if ($proc.ExitCode -ne 0) {
                        Write-Warning "regsvr32 returned $($proc.ExitCode) for $dll (LAN/Direct IP multiplayer may need Administrator rights to register DirectPlay)."
                    }
                }
            }
        } else {
            Write-Warning "32-bit regsvr32.exe was not found at '$RegSvr'; DirectPlay 8 DLLs were not registered."
        }
    }
}

Write-Host ""
Write-Host "Civ3Renderer installed."
Write-Host "  Game folder: $ConquestsDir"
Write-Host "  Runtime dir: $RuntimeDir"
Write-Host "  Launch with: $LauncherPath"
if (-not (Test-Path -LiteralPath $WineHost)) {
    Write-Warning "WineWoW64onWindows runtime (runtime\wine-host.exe) was not included in this bundle. Copy the runtime\ directory into '$RuntimeDir\runtime' before launching."
}
