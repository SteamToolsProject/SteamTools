# 本地和 CI 共用同一份分发清单, 不把 dist 中残留的旧助手装进 ZIP.
param(
    [ValidatePattern('^[A-Za-z0-9_.-]+$')]
    [string]$Tag = 'local'
)

$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    New-Item -ItemType Directory -Force -Path dist | Out-Null
    $dlls = @('stbase.dll', 'dwmapi.dll', 'xinput1_4.dll')
    foreach ($name in $dlls) {
        Copy-Item -LiteralPath "target/release/$name" -Destination dist -Force
    }
    Copy-Item -LiteralPath LICENSE, README.md -Destination dist -Force
    # 自更新读取 sha256sum 格式, 文件名不能包含目录.
    $dlls | ForEach-Object {
        $hash = (Get-FileHash -LiteralPath "dist/$_" -Algorithm SHA256).Hash
        "{0}  {1}" -f $hash.ToLowerInvariant(), $_
    } | Set-Content -LiteralPath dist/checksums.sha256 -Encoding ascii
    $files = $dlls + @('checksums.sha256', 'LICENSE', 'README.md')
    $dist = (Resolve-Path -LiteralPath dist).Path
    $zip = Join-Path $dist "SteamTools-$Tag-win64.zip"
    $temp = "$zip.$([guid]::NewGuid().ToString('N')).tmp"
    # 旧版 PowerShell 7 自带的 .NET 没有 SmallestSize.
    $level = if ([Enum]::IsDefined([IO.Compression.CompressionLevel], 'SmallestSize')) {
        [IO.Compression.CompressionLevel]::SmallestSize
    } else {
        [IO.Compression.CompressionLevel]::Optimal
    }
    try {
        $archive = [IO.Compression.ZipFile]::Open($temp, [IO.Compression.ZipArchiveMode]::Create)
        try {
            foreach ($name in $files) {
                $source = Join-Path $dist $name
                [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $source, $name, $level)
            }
        } finally {
            $archive.Dispose()
        }
        [IO.File]::Move($temp, $zip, $true)
    } finally {
        [IO.File]::Delete($temp)
    }
    Write-Host "[package] $zip"
} finally {
    Pop-Location
}
