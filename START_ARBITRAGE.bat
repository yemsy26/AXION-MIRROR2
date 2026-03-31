@echo off
title AXION ARBITRAGE DEFI

echo ===================================================
echo   AXION MIRROR - ARBITRAGE FLASH LOAN EDITION
echo ===================================================

for /f %%I in ('powershell -NoProfile -Command "Get-Date -Format yyyy-MM-dd_HH-mm-ss"') do set "AXION_RUN_ID=%%I"
set "AXION_LOG_ROOT=core\logs"
echo [LOGS] Run ID: %AXION_RUN_ID%
set "AXION_BINARY_STALE="

echo [1] Preparando Motor de Arbitraje Institucional en Rust...
cd /d "%~dp0core"
where cargo >nul 2>nul
if not errorlevel 1 (
    cargo build --release
) else (
    echo [WARN] Cargo no esta disponible en PATH. Se intentara usar el binario ya compilado.
    if exist "target\release\axion-core.exe" (
        powershell -NoProfile -Command "$src = Get-Item '%~dp0core\src\main.rs'; $bin = Get-Item '%~dp0core\target\release\axion-core.exe'; if($src.LastWriteTimeUtc -gt $bin.LastWriteTimeUtc){ exit 42 } else { exit 0 }"
        if errorlevel 42 (
            set "AXION_BINARY_STALE=1"
            echo [WARN] El binario core\target\release\axion-core.exe es mas antiguo que core\src\main.rs.
            echo [WARN] El motor puede arrancar, pero no reflejara los ultimos cambios de Rust en consola o ACKs.
            echo [WARN] Para ver el runtime actualizado necesitas recompilar cuando cargo este disponible.
        )
    )
)

echo [2] Cerrando instancias previas de motor y scanner...
taskkill /F /IM axion-core.exe >nul 2>nul
powershell -NoProfile -Command "$scannerProcs = Get-CimInstance Win32_Process -Filter \"name = 'python.exe'\" | Where-Object { $_.CommandLine -like '*polygon_scanner.py*' }; if($scannerProcs){ $scannerProcs | ForEach-Object { Stop-Process -Id $_.ProcessId -Force } }"
timeout /t 2 >nul

echo [3] Iniciando Ejecutor Atomico en ventana dedicada...
if exist "target\release\axion-core.exe" (
    start "AXION-CORE (Arbitrage)" cmd /k "cd /d ""%~dp0core\target\release"" && set AXION_RUN_ID=%AXION_RUN_ID% && set AXION_LOG_ROOT=..\..\logs && axion-core.exe"
) else (
    echo [ERROR] No se encontro core\target\release\axion-core.exe y cargo no esta disponible para compilar.
    pause
    exit /b 1
)

echo [4] Esperando que el motor abra el socket 127.0.0.1:3030...
set AXION_READY=
for /L %%I in (1,1,20) do (
    powershell -NoProfile -Command "$client = New-Object Net.Sockets.TcpClient; try { $client.Connect('127.0.0.1', 3030); if($client.Connected){ exit 0 } else { exit 1 } } catch { exit 1 } finally { if($client){ $client.Dispose() } }"
    if not errorlevel 1 (
        set AXION_READY=1
        goto scanner
    )
    timeout /t 1 >nul
)

:scanner
if not defined AXION_READY echo [WARN] Motor no confirmo socket a tiempo. El scanner intentara reconectar igualmente.

echo [5] Iniciando Scanner de Liquidity Pools (DEX) en ventana dedicada...
cd /d "%~dp0"
start "AXION-SCANNER (Polygon)" cmd /k "cd /d ""%~dp0"" && set AXION_RUN_ID=%AXION_RUN_ID% && set AXION_LOG_ROOT=core\logs && python scanners\polygon_scanner.py"

echo [OK] Motor y scanner fueron lanzados en ventanas separadas.
if defined AXION_BINARY_STALE echo [WARN] Ejecutando un binario Rust desactualizado respecto a core\src\main.rs.
echo [INFO] AXION-CORE muestra el runtime del motor.
echo [INFO] AXION-SCANNER muestra la ingesta, heartbeats y eventos capturados.
pause
