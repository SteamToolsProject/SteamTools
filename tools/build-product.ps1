# 构建可分发的三个 DLL. 先构建独立助手, 避免宿主 build.rs 递归调用 Cargo.
param([switch]$Verify)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$previousHelper = $env:STT_CONNECT_HELPER
Push-Location $repo
try {
    cargo build --locked --profile connect -p stt-steamclient --bin stt-connect-helper
    if ($LASTEXITCODE -ne 0) { throw '联机助手构建失败.' }

    $stage = if ($env:STT_CONNECT_SIGN_THUMBPRINT) { 'signed' } else { 'unsigned' }
    $env:STT_CONNECT_HELPER = & "$PSScriptRoot\prepare-connect-helper.ps1" -DestinationDirectory (Join-Path $repo "target\connect\$stage")
    if (-not $env:STT_CONNECT_HELPER -or -not (Test-Path -LiteralPath $env:STT_CONNECT_HELPER -PathType Leaf)) {
        throw '没有可内嵌的联机助手.'
    }
    cargo build --locked --release -p stt-loader-dwmapi -p stt-loader-xinput
    if ($LASTEXITCODE -ne 0) { throw '加载器构建失败.' }
    cargo build --locked --profile host-release -p stt-host -p stt-store-accel
    if ($LASTEXITCODE -ne 0) { throw '宿主构建失败.' }
    cargo build --locked --release -p stt-update --bin stt-maintenance
    if ($LASTEXITCODE -ne 0) { throw '安装维护程序构建失败.' }

    # 保留发布目录约定. 替换目录项, 避免写穿 Cargo 已有的硬链接.
    $hostDll = Join-Path $repo 'target\release\stbase.dll'
    $temp = "$hostDll.$([guid]::NewGuid().ToString('N')).tmp"
    try {
        [IO.File]::Copy((Join-Path $repo 'target\host-release\stbase.dll'), $temp)
        [IO.File]::Move($temp, $hostDll, $true)
    } finally {
        [IO.File]::Delete($temp)
    }

    if ($Verify) {
        if (-not (Test-Path -LiteralPath (Join-Path $repo 'target\release\stt-maintenance.exe') -PathType Leaf)) {
            throw '缺少安装维护程序.'
        }
        cargo test --locked --profile host-release -p stt-host --lib connect_bundle::tests -- --test-threads=1 --nocapture
        if ($LASTEXITCODE -ne 0) { throw '联机组件解压验证失败.' }
    }
} finally {
    $env:STT_CONNECT_HELPER = $previousHelper
    Pop-Location
}
