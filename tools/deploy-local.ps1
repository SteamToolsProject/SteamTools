# SteamTools 本机一键部署脚本
#
# 改完代码后运行本脚本: 构建 -> 备份旧 DLL -> 关 Steam -> 复制新 DLL ->
# 重启 Steam -> 查 host.log 确认 init complete, 然后手动看商店按钮和面板.
#
# 用法:
#   pwsh tools/deploy-local.ps1                    # 全流程 (含测试)
#   pwsh tools/deploy-local.ps1 -SkipChecks        # 跳过测试快速部署
#   pwsh tools/deploy-local.ps1 -NoRestart         # 只复制不重启
#   pwsh tools/deploy-local.ps1 -WhatIf            # 干跑, 只打印步骤
#   pwsh tools/deploy-local.ps1 -SteamRoot <path>  # 手动指定 Steam 根目录 (含 steam.exe)
#
# 注意: Steam 根目录在 Program Files 时需要管理员权限复制;
# 本脚本不自动提权, 也不自动改 steamtools.toml. 路径只在控制台打印, 不落盘.

[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$SteamRoot = "",
    [switch]$SkipChecks,
    [switch]$NoRestart,
    [switch]$Yes
)

$ErrorActionPreference = 'Stop'

function Log([string]$msg) { Write-Host "[deploy] $msg" -ForegroundColor Cyan }
function Warn([string]$msg) { Write-Host "[deploy] $msg" -ForegroundColor Yellow }

$RepoRoot = Split-Path -Parent $PSScriptRoot
$Artifacts = @('stbase.dll', 'dwmapi.dll', 'xinput1_4.dll')
$LegacyConnectHelperFile = 'stt-connect-helper.exe'

function Find-SteamRoot {
    $candidates = @()
    if ($SteamRoot) { $candidates += $SteamRoot }
    foreach ($key in @('HKCU:\Software\Valve\Steam', 'HKLM:\SOFTWARE\WOW6432Node\Valve\Steam', 'HKLM:\SOFTWARE\Valve\Steam')) {
        try {
            $props = Get-ItemProperty -Path $key -ErrorAction Stop
            if ($props.SteamPath) { $candidates += [string]$props.SteamPath }
            if ($props.InstallPath) { $candidates += [string]$props.InstallPath }
        } catch { }
    }
    foreach ($c in $candidates) {
        if ($c -and (Test-Path -LiteralPath (Join-Path $c 'steam.exe'))) { return $c }
    }
    throw "找不到含 steam.exe 的 Steam 根目录. 请用 -SteamRoot 手动指定."
}

function Invoke-Step([string]$name, [string]$file, [string[]]$stepArgs) {
    Log "== $name =="
    if ($WhatIfPreference) { return }
    & $file @stepArgs
    if ($LASTEXITCODE -ne 0) { throw "step failed: $name (exit $LASTEXITCODE)" }
}

Push-Location $RepoRoot
try {
    $steamHome = Find-SteamRoot
    Log "Steam root: $steamHome"

    if (-not $SkipChecks) {
        Invoke-Step "cargo test" "cargo" @('test', '-p', 'stt-host', '-p', 'stt-config', '-p', 'stt-steamui', '--all-features', '--', '--test-threads=1')
    } else {
        Log "跳过测试 (-SkipChecks)"
    }

    $uiDir = Join-Path $RepoRoot 'crates\stt-steamui\ui'
    if (Test-Path -LiteralPath (Join-Path $uiDir 'node_modules')) {
        Invoke-Step "panel UI build" "npm" @('--prefix', $uiDir, 'run', 'build')
    } else {
        Warn "node_modules 不存在, 跳过 UI 构建; 需要时先在 crates\stt-steamui\ui 运行 npm ci"
    }

    Invoke-Step "cargo build --release" "cargo" @('build', '-p', 'stt-host', '-p', 'stt-store-accel', '-p', 'stt-loader-dwmapi', '-p', 'stt-loader-xinput', '--release')
    Invoke-Step "cargo build connect helper --release" "cargo" @('build', '-p', 'stt-steamclient', '--bin', 'stt-connect-helper', '--release')
    # 关闭 Steam 前完成签名检查, 失败时不打断用户.
    if ($WhatIfPreference) {
        $ConnectHelperFile = 'SteamTools 联机组网.exe'
    } else {
        $connectHelper = & "$PSScriptRoot\prepare-connect-helper.ps1" -DestinationDirectory (Join-Path $RepoRoot 'target\release\connect')
        $ConnectHelperFile = Split-Path -Leaf $connectHelper
    }

    foreach ($name in $Artifacts) {
        $built = Join-Path $RepoRoot "target\release\$name"
        if (-not (Test-Path -LiteralPath $built)) { throw "构建产物缺失: $name" }
        $hash = (Get-FileHash -LiteralPath $built -Algorithm SHA256).Hash
        $size = (Get-Item -LiteralPath $built).Length
        Log ("{0} sha256={1}... {2} bytes" -f $name, $hash.Substring(0, 12), $size)
    }

    $tomlPath = Join-Path $steamHome 'steamtools.toml'
    if (Test-Path -LiteralPath $tomlPath) {
        $tomlText = Get-Content -LiteralPath $tomlPath -Raw -ErrorAction SilentlyContinue
        if ($tomlText -notmatch 'enabled\s*=\s*false') {
            Warn "steamtools.toml 未明确关闭自更新: 本机新 DLL 可能在下次启动被自更新换回 Release 版; 请临时确认 [update] enabled = false 或确认版本号高于线上发布版"
        }
    }

    $running = Get-Process -Name steam -ErrorAction SilentlyContinue
    if ($running) {
        if ($WhatIfPreference) {
            Log "[dryrun] Steam 正在运行, 正式部署时会先确认再关闭"
        } elseif (-not $Yes) {
            $answer = Read-Host "Steam 正在运行, 继续将关闭 Steam (未完成下载会中断). 是否继续? (y/n)"
            if ($answer -notin @('y', 'Y', 'yes')) { throw "已取消" }
        }
        if ($WhatIfPreference) {
            Log "[dryrun] 将关闭 steam 进程"
        } else {
            Log "关闭 Steam..."
            $running | ForEach-Object { $_.CloseMainWindow() | Out-Null }
            Start-Sleep -Seconds 5
            foreach ($p in (Get-Process -Name steam -ErrorAction SilentlyContinue)) {
                Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
            }
            $deadline = (Get-Date).AddSeconds(15)
            while ((Get-Process -Name steam -ErrorAction SilentlyContinue) -and (Get-Date) -lt $deadline) {
                Start-Sleep -Milliseconds 500
            }
            if (Get-Process -Name steam -ErrorAction SilentlyContinue) {
                throw "Steam 未退出, 中止部署. 请先完全退出 Steam (含托盘图标) 再重试."
            }
            # 提权后的联机辅助进程不是 steam 子进程, 等它随连接断开自行退出.
            $helperNames = @($LegacyConnectHelperFile, $ConnectHelperFile) | ForEach-Object { [System.IO.Path]::GetFileNameWithoutExtension($_) }
            $helperDeadline = (Get-Date).AddSeconds(10)
            while ((($helperNames | ForEach-Object { Get-Process -Name $_ -ErrorAction SilentlyContinue }) | Select-Object -First 1) -and (Get-Date) -lt $helperDeadline) {
                Start-Sleep -Milliseconds 200
            }
            if (($helperNames | ForEach-Object { Get-Process -Name $_ -ErrorAction SilentlyContinue }) | Select-Object -First 1) {
                throw "联机辅助进程 ($($helperNames -join ', ')) 未退出 (可能以管理员身份运行), 请手动结束后再重试."
            }
        }
    }

    $backupDir = Join-Path $env:TEMP ("steamtools-deploy-backup-" + (Get-Date -Format 'yyyyMMddHHmmss'))
    $backed = $false
    if ($WhatIfPreference) {
        Log "[dryrun] 将备份已有 DLL 到 $backupDir 并复制三个新 DLL 到 Steam 根, 并安装 steamtools\connect\steam_api64.dll 与 $ConnectHelperFile"
    } else {
        foreach ($name in $Artifacts) {
            $dest = Join-Path $steamHome $name
            if (Test-Path -LiteralPath $dest) {
                if (-not $backed) {
                    New-Item -ItemType Directory -Force -Path $backupDir | Out-Null
                    $backed = $true
                }
                Copy-Item -LiteralPath $dest -Destination $backupDir -Force
            }
        }
        if ($backed) { Log "旧 DLL 已备份到 $backupDir" }
        foreach ($name in $Artifacts) {
            $built = Join-Path $RepoRoot "target\release\$name"
            $dest = Join-Path $steamHome $name
            try {
                Copy-Item -LiteralPath $built -Destination $dest -Force
            } catch {
                throw "复制 $name 失败 ($($_.Exception.Message)). 请完全退出 Steam 后重试; Steam 根目录在 Program Files 时请用管理员身份运行本脚本."
            }
            Log "installed $name"
        }
        $connectDll = Join-Path $RepoRoot 'assets\steam_api64.dll'
        if (Test-Path -LiteralPath $connectDll) {
            $connectDir = Join-Path $steamHome 'steamtools\connect'
            New-Item -ItemType Directory -Force -Path $connectDir | Out-Null
            Copy-Item -LiteralPath $connectDll -Destination (Join-Path $connectDir 'steam_api64.dll') -Force
            Log "installed steamtools\connect\steam_api64.dll"
        } else {
            Warn "缺少 assets\steam_api64.dll, 联机工具将不可用"
        }
        $wintunDll = Join-Path $RepoRoot 'assets\wintun.dll'
        if (Test-Path -LiteralPath $wintunDll) {
            $connectDir = Join-Path $steamHome 'steamtools\connect'
            New-Item -ItemType Directory -Force -Path $connectDir | Out-Null
            Copy-Item -LiteralPath $wintunDll -Destination (Join-Path $connectDir 'wintun.dll') -Force
            Log "installed steamtools\connect\wintun.dll"
        } else {
            Warn "缺少 assets\wintun.dll, TUN 模式将不可用"
        }
        if (Test-Path -LiteralPath $connectHelper) {
            $connectDir = Join-Path $steamHome 'steamtools\connect'
            New-Item -ItemType Directory -Force -Path $connectDir | Out-Null
            Copy-Item -LiteralPath $connectHelper -Destination (Join-Path $connectDir $ConnectHelperFile) -Force
            Log "installed steamtools\connect\$ConnectHelperFile"
            $legacyHelper = Join-Path $connectDir $LegacyConnectHelperFile
            if (Test-Path -LiteralPath $legacyHelper) {
                try {
                    Remove-Item -LiteralPath $legacyHelper -Force
                    Log "removed old steamtools\connect\$LegacyConnectHelperFile"
                } catch {
                    Warn "未能删除旧联机辅助进程文件 $legacyHelper ($($_.Exception.Message))"
                }
            }
        } else {
            Warn "缺少 target\release\stt-connect-helper.exe, 联机工具将不可用"
        }
    }

    if ($NoRestart) {
        Log "跳过重启 (-NoRestart). 请手动启动 Steam 后验证."
    } elseif ($WhatIfPreference) {
        Log "[dryrun] 将启动 Steam 并等待 host.log 的 status=init complete"
    } else {
        $logPath = Join-Path $steamHome 'steamtools\host.log'
        $mark = 0
        if (Test-Path -LiteralPath $logPath) { $mark = (Get-Item -LiteralPath $logPath).Length }
        Log "启动 Steam..."
        Start-Process -FilePath (Join-Path $steamHome 'steam.exe') -WorkingDirectory $steamHome
        $ready = $false
        $deadline = (Get-Date).AddSeconds(90)
        while ((Get-Date) -lt $deadline) {
            Start-Sleep -Seconds 2
            if (Test-Path -LiteralPath $logPath) {
                $content = Get-Content -LiteralPath $logPath -Tail 400 -ErrorAction SilentlyContinue
                if ($content -match 'status=init complete') { $ready = $true; break }
            }
        }
        if (-not $ready) {
            Warn "90 秒内未在 host.log 看到 status=init complete. 请查看 steamtools\host.log 的最新会话是否启动成功."
        } else {
            $content = Get-Content -LiteralPath $logPath -Tail 400 -ErrorAction SilentlyContinue
            foreach ($line in $content) {
                if ($line -match 'status=init complete|config_ui=|catalog_add=store_inject|package=|library_ux=|update=|pipe_up') {
                    Log $line
                }
            }
            Log "host 启动确认完成"
        }
    }

    Log "请手动验证: 商店详情页「添加入库」按钮; 顶部导航栏 SteamTools 入口; 面板「已添加」页."
    Log "完成."
} finally {
    Pop-Location
}
