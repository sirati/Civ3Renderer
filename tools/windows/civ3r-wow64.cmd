@echo off
setlocal EnableExtensions

set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"

if exist "%ROOT%\civ3r-paths.cmd" call "%ROOT%\civ3r-paths.cmd"

set "VIEWER=native-fullscreen"
set "GAME_RENDER=off"
set "GAME_WINDOW=hide"

:parse_args
if "%~1"=="" goto done_args
if /I "%~1"=="--window" (
    set "VIEWER=native"
    shift
    goto parse_args
)
if /I "%~1"=="--fullscreen" (
    set "VIEWER=native-fullscreen"
    shift
    goto parse_args
)
if /I "%~1"=="--compare" (
    set "GAME_RENDER=on"
    set "GAME_WINDOW=show"
    shift
    goto parse_args
)
if /I "%~1"=="--show-game-window" (
    set "GAME_WINDOW=show"
    shift
    goto parse_args
)
if /I "%~1"=="--game" (
    set "CIV3R_CONQUESTS=%~2"
    shift
    shift
    goto parse_args
)
echo Unknown option: %~1 >&2
exit /b 1

:done_args
if not defined CIV3R_CONQUESTS (
    echo civ3r-wow64: game directory not configured. Pass --game "C:\Path\To\Civilization III Complete\Conquests" or run install-windows.ps1. >&2
    exit /b 1
)
if exist "%CIV3R_CONQUESTS%\Conquests\Civ3Conquests.exe" (
    set "CIV3R_CONQUESTS=%CIV3R_CONQUESTS%\Conquests"
)
if not exist "%CIV3R_CONQUESTS%\Civ3Conquests.exe" (
    echo civ3r-wow64: Civ3Conquests.exe not found in "%CIV3R_CONQUESTS%" >&2
    exit /b 1
)
if not exist "%ROOT%\runtime\wine-host.exe" (
    echo civ3r-wow64: missing "%ROOT%\runtime\wine-host.exe" >&2
    exit /b 1
)

set "WINEDLLPATH=%ROOT%\dllpath"
set "WINEDLLOVERRIDES=civ3r_native=b;dplaysvr.exe,dplayx,dpmodemx,dpnet,dpnhpast,dpnhupnp,dpnsvr.exe,dpwsockx=n,b"
if not defined WINEDEBUG set "WINEDEBUG=-all"
set "CIV3R_VIEWER=%VIEWER%"
set "CIV3R_GAME_RENDER=%GAME_RENDER%"
set "CIV3R_GAME_WINDOW=%GAME_WINDOW%"
if exist "%CIV3R_CONQUESTS%\steam_api.dll" (
    if not defined SteamAppId set "SteamAppId=3910"
    if not defined SteamGameId set "SteamGameId=3910"
)

pushd "%CIV3R_CONQUESTS%"
"%ROOT%\runtime\wine-host.exe" --wine-components "%CIV3R_CONQUESTS%\Civ3Conquests.exe"
set "RC=%ERRORLEVEL%"
popd
exit /b %RC%
