@echo off
chcp 65001 >nul
setlocal
set "GODOT_EXE=U:\anti\yz\tools\godot\Godot_v4.3-stable_win64.exe"
set "PROJ_DIR=U:\anti\yz\projects\darklord_ere_ios\project"
set "ASSET_DIR=U:\anti\yz\raw_games\1"
set "LCSE_ASSET_DIR=%ASSET_DIR%"
set "LOG_DIR=U:\anti\yz\scratchpad\261212"
if not exist "%LOG_DIR%" mkdir "%LOG_DIR%"
if not exist "%GODOT_EXE%" (
    echo [ERROR] Godot 4.3 not found: %GODOT_EXE%
    pause
    exit /b 1
)
start "Darklord_ERE_PC" "%GODOT_EXE%" --path "%PROJ_DIR%" --log-file "%LOG_DIR%\godot_pc_play.log" -- --asset-dir="%ASSET_DIR%"
endlocal
