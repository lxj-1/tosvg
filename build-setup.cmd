@echo off
setlocal
cd /d "%~dp0"
set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
for /f "tokens=2 delims==" %%a in ('findstr /b "version" Cargo.toml') do set VER=%%a
set VER=%VER:"=%
set VER=%VER: =%
echo tosvg version: %VER%
cargo build --release || exit /b 1
copy /y target\release\tosvg.exe tosvg.exe >nul
copy /y target\release\tosvg.exe installer\payload\tosvg.exe >nul
cargo build --release --manifest-path installer\Cargo.toml || exit /b 1
if not exist dist mkdir dist
copy /y installer\target\release\tosvg-setup.exe "dist\tosvg-Setup-%VER%.exe" >nul
echo Built dist\tosvg-Setup-%VER%.exe
