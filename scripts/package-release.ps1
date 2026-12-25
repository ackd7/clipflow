param(
    [string]$Version = "0.3.0"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
Write-Host "==> Building release binary..."
cargo build --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$exe = Join-Path $root "target\release\clipflow.exe"
$dist = Join-Path $root "dist"
if (Test-Path $dist) { Remove-Item $dist -Recurse -Force }
New-Item -ItemType Directory -Path $dist | Out-Null

# 1. Portable Edition (ZIP)
$portableDir = Join-Path $dist "clipflow-v$Version-x86_64-portable"
New-Item -ItemType Directory -Path $portableDir | Out-Null
Copy-Item $exe -Destination (Join-Path $portableDir "clipflow.exe")
Copy-Item (Join-Path $root "LICENSE") -Destination (Join-Path $portableDir "LICENSE")
Set-Content -Path (Join-Path $portableDir "portable.flag") -Value "Portable mode enabled: history.db and images are stored in .\data\" -Encoding UTF8

$portableReadme = @(
    "ClipFlow v$Version 便携版（Portable Edition）",
    "============================================",
    "",
    "1. 双击 clipflow.exe 运行，程序将静默驻留任务栏右下角托盘。",
    "2. 按 Win+V 或左键点击托盘图标呼出剪贴板面板。",
    "3. 同目录存在 portable.flag 时自动启用便携模式：",
    "   所有剪贴板历史记录（history.db）与图片缓存均保存在本目录下的 data\ 文件夹中，",
    "   可直接拷贝整个文件夹或放进 U 盘随身携带，不会写入系统 AppData 目录。",
    "4. 如需切换回系统默认存储位置（%LOCALAPPDATA%\ClipFlow），删除 portable.flag 即可。"
)
[System.IO.File]::WriteAllLines((Join-Path $portableDir "README-便携版说明.txt"), $portableReadme, [System.Text.UTF8Encoding]::new($false))

$portableZip = Join-Path $dist "clipflow-v$Version-x86_64-portable.zip"
Compress-Archive -Path "$portableDir\*" -DestinationPath $portableZip -Force
Remove-Item $portableDir -Recurse -Force

# 2. Installer Edition (NSIS Setup EXE)
$makensis = @(
    (Get-Command makensis -ErrorAction SilentlyContinue | ForEach-Object { $_.Source }),
    "C:\Program Files (x86)\NSIS\makensis.exe",
    "C:\Program Files\NSIS\makensis.exe"
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1

if (-not $makensis) {
    throw "makensis.exe (NSIS) not found. Please install NSIS to build the setup installer."
}

Write-Host "==> Building NSIS installer with $makensis..."
& $makensis "/INPUTCHARSET" "UTF8" "/DAPP_VERSION=$Version" (Join-Path $root "installer\clipflow.nsi")
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$setupExe = Join-Path $dist "clipflow-v$Version-x86_64-setup.exe"

Write-Host ""
Write-Host "==> Release artifacts ready:"
foreach ($file in @($setupExe, $portableZip)) {
    $info = Get-Item $file
    $hash = (Get-FileHash $file -Algorithm SHA256).Hash
    Write-Host ("  {0}  ({1} MB)  SHA256={2}" -f $info.Name, [math]::Round($info.Length / 1MB, 2), $hash)
}
