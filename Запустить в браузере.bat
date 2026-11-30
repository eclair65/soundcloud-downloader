@echo off
chcp 65001 >nul
cd /d "%~dp0"
echo Запускаю SoundCloud Downloader в браузере...
echo Не закрывайте это окно, пока пользуетесь приложением.
echo.
set SCD_HEADLESS=1
"SoundCloud Downloader.exe"
pause