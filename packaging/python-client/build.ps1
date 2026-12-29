$ErrorActionPreference = 'Stop'

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = Split-Path -Parent (Split-Path -Parent $here)
$pythonApp = 'E:\Development\fanqie-publisher-main'
$browserRoot = Join-Path $env:LOCALAPPDATA 'ms-playwright'
$icon = Join-Path $repo 'apps\desktop\src-tauri\icons\icon.ico'

if (-not (Test-Path -LiteralPath (Join-Path $pythonApp 'fanqie_gui.py'))) {
    throw "找不到 Python 客户端源码：$pythonApp"
}
foreach ($dir in @('chromium-1260', 'chromium_headless_shell-1260')) {
    if (-not (Test-Path -LiteralPath (Join-Path $browserRoot $dir))) {
        throw "找不到 Playwright 浏览器目录：$(Join-Path $browserRoot $dir)"
    }
}

Push-Location $here
try {
    Remove-Item -LiteralPath (Join-Path $here 'build') -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath (Join-Path $here 'dist') -Recurse -Force -ErrorAction SilentlyContinue
    $args = @(
        '-m', 'PyInstaller',
        '--noconfirm', '--clean', '--onedir', '--windowed',
        '--name', 'FanqiePublisher',
        '--icon', $icon,
        '--paths', $pythonApp,
        '--add-data', "$pythonApp\tools;tools",
        '--add-data', "$browserRoot\chromium-1260;ms-playwright\chromium-1260",
        '--add-data', "$browserRoot\chromium_headless_shell-1260;ms-playwright\chromium_headless_shell-1260",
        '--collect-all', 'playwright',
        '--specpath', $here,
        'launcher.py'
    )
    & python @args
    if ($LASTEXITCODE -ne 0) { throw "PyInstaller 失败，exit=$LASTEXITCODE" }
    if (-not (Test-Path -LiteralPath (Join-Path $here 'dist\FanqiePublisher\FanqiePublisher.exe'))) {
        throw 'PyInstaller 没有生成 FanqiePublisher.exe'
    }
} finally {
    Pop-Location
}

$makensis = Join-Path $env:LOCALAPPDATA 'tauri\NSIS-3.13\makensis.exe'
if (-not (Test-Path -LiteralPath $makensis)) {
    $makensis = 'makensis.exe'
}
Push-Location $here
try {
    & $makensis 'installer.nsi'
    if ($LASTEXITCODE -ne 0) { throw "NSIS 失败，exit=$LASTEXITCODE" }
} finally {
    Pop-Location
}

$installer = Join-Path $here 'FanqiePublisher_0.1.0_x64-setup.exe'
Get-Item -LiteralPath $installer | Select-Object FullName, Length, LastWriteTime
