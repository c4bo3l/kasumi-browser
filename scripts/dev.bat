@echo off
setlocal enabledelayedexpansion

REM Dev-mode launcher for Kasumi Browser on Windows.
REM Equivalent of `npm run dev`.
REM
REM Builds the shared library and stages CEF bootstrap.exe as
REM target\<profile>\kasumi-browser.exe next to kasumi-browser.dll so Windows
REM development runs through the sandboxed CEF bootstrap and never launches the
REM direct binary with a null sandbox_info.

cd /d "%~dp0.."

if "%RUST_LOG%"=="" set RUST_LOG=info
set "TARGET_PROFILE=debug"
set "CARGO_PROFILE="
set "CLEAN_CACHE=0"

:parse_args
if "%~1"=="" goto args_done
if /I "%~1"=="--clean" (
    set "CLEAN_CACHE=1"
    shift
    goto parse_args
)
if /I "%~1"=="--release" (
    set "TARGET_PROFILE=release"
    set "CARGO_PROFILE=--release"
    shift
    goto parse_args
)
echo Unknown option: %1 1>&2
exit /b 1

:args_done

if "%CLEAN_CACHE%"=="1" (
    echo Cleaning runtime/CEF caches...
    if exist target\cache rmdir /s /q target\cache
    if exist target\cef_cache rmdir /s /q target\cef_cache
)

echo Building Kasumi Browser library (%TARGET_PROFILE%)...
cargo build %CARGO_PROFILE% --lib
if errorlevel 1 exit /b 1

set "TARGET_DIR=target\%TARGET_PROFILE%"
if not exist "%TARGET_DIR%\bootstrap.exe" (
    echo error: missing %TARGET_DIR%\bootstrap.exe; CEF runtime staging did not run 1>&2
    exit /b 1
)
if not exist "%TARGET_DIR%\kasumi_browser_client.dll" (
    echo error: missing %TARGET_DIR%\kasumi_browser_client.dll 1>&2
    exit /b 1
)

REM bootstrap.exe loads the sibling DLL matching its executable stem:
REM kasumi-browser.exe -> kasumi-browser.dll.
copy /Y "%TARGET_DIR%\bootstrap.exe" "%TARGET_DIR%\kasumi-browser.exe" >nul
if errorlevel 1 exit /b 1
copy /Y "%TARGET_DIR%\kasumi_browser_client.dll" "%TARGET_DIR%\kasumi-browser.dll" >nul
if errorlevel 1 exit /b 1
if not exist "%TARGET_DIR%\kasumi-browser.exe" (
    echo error: failed to stage %TARGET_DIR%\kasumi-browser.exe 1>&2
    exit /b 1
)
if not exist "%TARGET_DIR%\kasumi-browser.dll" (
    echo error: failed to stage %TARGET_DIR%\kasumi-browser.dll 1>&2
    exit /b 1
)

py -3 scripts\embed-windows-icon.py --target "%TARGET_DIR%\kasumi-browser.exe" --icon assets\icons\windows\kasumi-browser.ico 2>nul
if errorlevel 1 (
    python scripts\embed-windows-icon.py --target "%TARGET_DIR%\kasumi-browser.exe" --icon assets\icons\windows\kasumi-browser.ico 2>nul
)
if errorlevel 1 echo warning: Python 3 not found; staged bootstrap keeps the CEF icon 1>&2

echo Starting Kasumi Browser (%TARGET_PROFILE%, RUST_LOG=%RUST_LOG%)...
"%TARGET_DIR%\kasumi-browser.exe"
