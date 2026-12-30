# 只在副本上签名, 避免 Cargo 复用上次构建的签名. 默认不使用任何证书.
param(
    [Parameter(Mandatory = $true)]
    [string]$DestinationDirectory,
    [string]$Thumbprint = $env:STT_CONNECT_SIGN_THUMBPRINT
)

$ErrorActionPreference = 'Stop'
$source = Join-Path (Split-Path -Parent $PSScriptRoot) 'target\release\stt-connect-helper.exe'
$info = (Get-Item -LiteralPath $source).VersionInfo
$name = $info.FileDescription
if ($name -cne 'SteamTools 联机组网' -or $info.OriginalFilename -cne "$name.exe") {
    throw '联机辅助程序名称不匹配, 请重新构建 stt-connect-helper.'
}

$folder = New-Item -ItemType Directory -Force -Path $DestinationDirectory
$destination = Join-Path $folder.FullName $info.OriginalFilename
if (-not $Thumbprint) {
    Copy-Item -LiteralPath $source -Destination $destination -Force
    Write-Host "[connect] 未配置签名证书, UAC 可能显示 $($info.OriginalFilename)"
    return $destination
}

# 仅使用明确指定的当前用户代码签名证书, 不导入证书或修改信任设置.
if ($Thumbprint -notmatch '^[0-9a-fA-F]{40}$') { throw '代码签名证书指纹格式无效.' }
$signTool = (Get-Command signtool.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
if (-not $signTool) {
    $sdk = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin\*\x64\signtool.exe'
    $signTool = (Get-Item -Path $sdk -ErrorAction SilentlyContinue | Sort-Object FullName -Descending | Select-Object -First 1).FullName
}
if (-not $signTool) { throw '未找到 Windows SDK SignTool, 已停止打包.' }

$temp = Join-Path $folder.FullName ("helper-" + [guid]::NewGuid().ToString('N') + ".exe")
try {
    Copy-Item -LiteralPath $source -Destination $temp
    # /d 写入 Authenticode 的程序名. /sha1 仅用于选证书, 文件摘要使用 SHA-256.
    & $signTool sign /q /sha1 $Thumbprint /fd SHA256 /d $name $temp | Out-Host
    if ($LASTEXITCODE -ne 0) { throw '联机辅助程序签名失败, 已停止打包.' }
    $signature = Get-AuthenticodeSignature -LiteralPath $temp
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Thumbprint -ne $Thumbprint) {
        throw '联机辅助程序签名验证失败, 已停止打包.'
    }
    Copy-Item -LiteralPath $temp -Destination $destination -Force
    Write-Host "[connect] 已验证 $name 的代码签名"
    return $destination
} finally {
    if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp -Force }
}
