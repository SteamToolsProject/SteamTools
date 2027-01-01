# 构建可分发的三个 DLL. 先构建独立助手, 避免宿主 build.rs 递归调用 Cargo.
param(
    [switch]$Verify,
    [ValidateRange(1, 32)]
    [int]$PatternCount = 4,
    [string]$PatternRef = $env:STT_PATTERN_REF
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$previousHelper = $env:STT_CONNECT_HELPER
$previousPatternSource = $env:STT_PATTERN_SOURCE
Push-Location $repo
try {
    $patternSource = $env:STT_PATTERN_SOURCE
    if (-not $patternSource) {
        $prepareArgs = @{
            DestinationDirectory = Join-Path $repo 'target\pattern-bundle'
            LatestPerComponent = $PatternCount
        }
        if ($PatternRef) {
            $prepareArgs.Ref = $PatternRef
        }
        $patternSource = & "$PSScriptRoot\prepare-pattern-bundle.ps1" @prepareArgs
        if (-not $patternSource) { throw '特征资源准备失败.' }
    }
    if (-not [IO.Path]::IsPathRooted($patternSource)) {
        $patternSource = Join-Path $repo $patternSource
    }
    $patternSource = [IO.Path]::GetFullPath($patternSource)
    if (-not (Test-Path -LiteralPath (Join-Path $patternSource 'source-commit.txt') -PathType Leaf)) {
        throw "特征资源目录无效: $patternSource"
    }
    $env:STT_PATTERN_SOURCE = $patternSource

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
        cargo test --locked --profile host-release -p stt-host --lib bundled_patterns_parse_when_present -- --test-threads=1 --nocapture
        if ($LASTEXITCODE -ne 0) { throw '内嵌特征验证失败.' }
    }
} finally {
    $env:STT_CONNECT_HELPER = $previousHelper
    $env:STT_PATTERN_SOURCE = $previousPatternSource
    Pop-Location
}
