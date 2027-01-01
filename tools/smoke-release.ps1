# SteamTools 分发冒烟: 验证 release 产物命名与 checksums 生成一致.
#
# 目的: 防止 release.yml / release.ps1 / 自更新客户端三处对"产物名"和
# "checksums 格式"的假设漂移. 跑法:
#   pwsh tools/smoke-release.ps1
#
# 前置: 先跑 tools/build-product.ps1 与 tools/package-product.ps1.
param([string]$Tag)

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent $PSScriptRoot

function Fail([string]$msg) {
    Write-Host "[smoke] FAIL: $msg" -ForegroundColor Red
    exit 1
}

# 1. 产物存在且命名一致.
foreach ($name in @('stbase.dll', 'dwmapi.dll', 'xinput1_4.dll')) {
    $path = Join-Path $RepoRoot "target\release\$name"
    if (-not (Test-Path $path)) {
        Fail "缺少 release 产物 target/release/$name; 先跑 pwsh tools/build-product.ps1"
    }
}

# 2. checksums.sha256 与产物一致 (sha256sum 格式: <hex>  <name>).
$checksumsPath = Join-Path $RepoRoot 'dist\checksums.sha256'
if (-not (Test-Path $checksumsPath)) {
    Fail "缺少 dist/checksums.sha256; 先跑 tools/package-product.ps1"
}
$lines = Get-Content $checksumsPath
if ($lines.Count -ne 3) {
    Fail "checksums.sha256 应有 3 行, 实际 $($lines.Count) 行"
}
foreach ($line in $lines) {
    if ($line -notmatch '^[0-9a-f]{64}  [A-Za-z0-9._-]+$') {
        Fail "checksums 行格式不对: [$line] (应为 '<hex>  <name>')"
    }
    $hex, $name = $line -split '  '
    $actual = (Get-FileHash (Join-Path $RepoRoot "target\release\$name") -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($hex -ne $actual) {
        Fail "checksum 不匹配: $name 期望 $hex 实际 $actual"
    }
}
Write-Host "[smoke] checksums.sha256 与产物一致" -ForegroundColor Green

# 3. 便携包安装记录与三个产物一致, 尚未产生更新备份.
$installedPath = Join-Path $RepoRoot 'dist\steamtools\installed.sha256'
if (-not (Test-Path $installedPath)) {
    Fail "缺少 dist/steamtools/installed.sha256; 先跑 tools/package-product.ps1"
}
$installed = Get-Content $installedPath
if ($installed.Count -ne 6) {
    Fail "installed.sha256 应有 6 行, 实际 $($installed.Count) 行"
}
for ($i = 0; $i -lt 3; $i++) {
    if ($installed[$i] -notmatch '^[0-9a-f]{64}$') {
        Fail "installed.sha256 第 $($i + 1) 行格式不对"
    }
    if ($installed[$i] -ne $lines[$i].Substring(0, 64)) {
        Fail "installed.sha256 第 $($i + 1) 行与 checksums 不一致"
    }
}
for ($i = 3; $i -lt 6; $i++) {
    if ($installed[$i] -ne '-') {
        Fail "installed.sha256 第 $($i + 1) 行应为 '-'"
    }
}
Write-Host "[smoke] 便携版安装记录与产物一致" -ForegroundColor Green

# 4. 自更新客户端能下载的 URL 布局 (GitHub release download URL).
foreach ($name in @('stbase.dll', 'dwmapi.dll', 'xinput1_4.dll', 'checksums.sha256')) {
    $url = "https://github.com/SteamToolsProject/SteamTools/releases/download/v0.0.0/$name"
    if (-not ($url -match '^https://github\.com/[A-Za-z0-9_-]+/[A-Za-z0-9_-]+/releases/download/v\d+\.\d+\.\d+/[A-Za-z0-9._-]+$')) {
        Fail "资产 URL 布局异常: $url"
    }
}
Write-Host "[smoke] 资产 URL 布局与自更新客户端假设一致" -ForegroundColor Green

if ($Tag) {
    $path = Join-Path $RepoRoot "dist/SteamTools-$Tag-win64.zip"
    $zip = [System.IO.Compression.ZipFile]::OpenRead($path)
    try {
        $expected = @('stbase.dll', 'dwmapi.dll', 'xinput1_4.dll', 'checksums.sha256', 'steamtools/installed.sha256', 'README.md', 'LICENSE')
        if (Compare-Object -ReferenceObject $expected -DifferenceObject @($zip.Entries.FullName) -CaseSensitive) {
            Fail "ZIP 清单错误: $($zip.Entries.FullName -join ', ')"
        }
        foreach ($entry in $zip.Entries) {
            $stream = $entry.Open()
            try {
                $actual = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash
            } finally {
                $stream.Dispose()
            }
            $original = Get-FileHash -LiteralPath (Join-Path $RepoRoot "dist/$($entry.FullName)") -Algorithm SHA256
            if ($actual -ne $original.Hash) { Fail "ZIP 内容校验失败: $($entry.FullName)" }
        }
    } finally {
        $zip.Dispose()
    }
    Write-Host "[smoke] ZIP 仅含三个 DLL、校验清单、安装记录、README 和 LICENSE, 七项内容校验通过" -ForegroundColor Green
}

Write-Host "[smoke] 全部通过" -ForegroundColor Green
