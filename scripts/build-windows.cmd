@echo off
setlocal EnableExtensions DisableDelayedExpansion

rem Google Android SDK Platform-Tools for Windows, pinned for reproducible releases.
set "PLATFORM_TOOLS_VERSION=37.0.3"
set "PLATFORM_TOOLS_SHA256=89D108360A3BF2924D3BEA837239EDACCC22FD6FF5BEFD3787C4348A9FE4F09D"
set "PLATFORM_TOOLS_URL=https://dl.google.com/android/repository/platform-tools_r37.0.3-win.zip"

for %%I in ("%~dp0..") do set "ROOT=%%~fI"
set "STAGE=%ROOT%\target\windows-bundle"
if not exist "%STAGE%" mkdir "%STAGE%" || exit /b 1

rem Optional local archive override; it is always checked against the pinned hash.
if defined JOYRUNST_PLATFORM_TOOLS_ZIP (
  set "ARCHIVE=%JOYRUNST_PLATFORM_TOOLS_ZIP%"
) else (
  set "ARCHIVE=%STAGE%\platform-tools_r37.0.3-win.zip"
  if not exist "%STAGE%\platform-tools_r37.0.3-win.zip" (
    echo Downloading Google Android Platform-Tools %PLATFORM_TOOLS_VERSION%...
    curl.exe --fail --location --retry 3 --connect-timeout 30 --output "%STAGE%\platform-tools_r37.0.3-win.zip.partial" "%PLATFORM_TOOLS_URL%"
    if errorlevel 1 exit /b 1
    move /y "%STAGE%\platform-tools_r37.0.3-win.zip.partial" "%STAGE%\platform-tools_r37.0.3-win.zip" >nul || exit /b 1
  )
)

if not exist "%ARCHIVE%" (
  echo ERROR: Platform-Tools archive not found: "%ARCHIVE%" 1>&2
  exit /b 1
)
powershell.exe -NoProfile -Command "$h = (Get-FileHash -LiteralPath $env:ARCHIVE -Algorithm SHA256).Hash; if ($h -ne $env:PLATFORM_TOOLS_SHA256) { Write-Error ('Platform-Tools SHA256 mismatch: ' + $h); exit 1 }"
if errorlevel 1 exit /b 1

tar.exe -xf "%ARCHIVE%" -C "%STAGE%" platform-tools/adb.exe platform-tools/AdbWinApi.dll platform-tools/AdbWinUsbApi.dll platform-tools/NOTICE.txt platform-tools/source.properties
if errorlevel 1 exit /b 1
for %%F in (adb.exe AdbWinApi.dll AdbWinUsbApi.dll NOTICE.txt source.properties) do (
  if not exist "%STAGE%\platform-tools\%%F" (
    echo ERROR: Missing extracted Platform-Tools file: %%F 1>&2
    exit /b 1
  )
)

rem Produce optimized frontend assets regardless of Trunk's default build profile.
set "TRUNK_BUILD_RELEASE=true"
pushd "%ROOT%\app\src-tauri" || exit /b 1
cargo tauri build --bundles nsis,msi --config tauri.bundle-windows.conf.json --ci
set "RESULT=%ERRORLEVEL%"
popd
if not "%RESULT%"=="0" exit /b %RESULT%
echo Windows installers are available under target\release\bundle.
exit /b 0
