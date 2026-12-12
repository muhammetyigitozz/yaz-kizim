@echo off
REM Yaz Kizim - Windows derleme betigi
REM Visual Studio gerektirmeyen GNU araç zinciriyle derler.
setlocal
cd /d "%~dp0kaynak"

where rustup >nul 2>nul
if errorlevel 1 (
  echo.
  echo Rust kurulu degil. PowerShell'de su iki komutu calistir:
  echo     Invoke-WebRequest https://win.rustup.rs/x86_64 -OutFile $env:TEMP\rustup-init.exe
  echo     ^& $env:TEMP\rustup-init.exe -y --default-host x86_64-pc-windows-gnu --profile minimal
  echo Kurulum bitince YENI bir komut penceresinde bu dosyayi tekrar calistir.
  echo.
  pause
  exit /b 1
)

where dlltool >nul 2>nul
if errorlevel 1 (
  echo.
  echo dlltool.exe bulunamadi. MinGW-w64 gerekli.
  echo Yonetici PowerShell'de:   choco install mingw -y
  echo Sonra yeni bir pencerede bu dosyayi tekrar calistir.
  echo.
  pause
  exit /b 1
)

echo GNU arac zinciri hazirlaniyor (ilk seferde birkac dakika surer)...
rustup toolchain install stable-x86_64-pc-windows-gnu --profile minimal
if errorlevel 1 goto hata

echo Derleniyor (ilk derleme 5-10 dakika surebilir)...
cargo +stable-x86_64-pc-windows-gnu build --release
if errorlevel 1 goto hata

powershell -NoProfile -Command "Copy-Item 'target\release\yaz_kizim.exe' -Destination ('..\Yaz K' + [char]0x131 + 'z' + [char]0x131 + 'm.exe') -Force"
if errorlevel 1 goto hata

echo.
echo Bitti. Program bir ust klasorde hazir.
pause
exit /b 0

:hata
echo.
echo Derleme sirasinda hata oldu. Yukaridaki hata mesajina bak.
pause
exit /b 1
