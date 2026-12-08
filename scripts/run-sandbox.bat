@echo off
chcp 65001 >nul
set "CINEMA_DATA_DIR=D:\dev\cinema-sandbox-data"
set "CINEMA_LIBMPV=D:\dev\cinema\src-tauri\target\release\libmpv-2.dll"
echo [AI Cinema v0.2.0 隔离沙盒试跑]
echo 元数据沙盒目录: %CINEMA_DATA_DIR%
echo (不会修改 D:\AI播放器元数据 中的生产库)
echo.
cd /d "D:\dev\cinema\src-tauri\target\release"
start "" "cinema-desktop.exe"
