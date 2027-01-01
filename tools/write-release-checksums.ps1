# 从相同的三个打包文件生成公开校验清单和便携版安装记录.
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$Dist
)

$ErrorActionPreference = 'Stop'
$names = @('stbase.dll', 'dwmapi.dll', 'xinput1_4.dll')
$digests = foreach ($name in $names) {
    $file = Join-Path $Dist $name
    (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
}
$lines = for ($i = 0; $i -lt $names.Length; $i++) {
    '{0}  {1}' -f $digests[$i], $names[$i]
}
$data = Join-Path $Dist 'steamtools'
New-Item -Path $data -ItemType Directory -Force | Out-Null
Set-Content -LiteralPath (Join-Path $Dist 'checksums.sha256') -Encoding ascii -Value $lines
Set-Content -LiteralPath (Join-Path $data 'installed.sha256') -Encoding ascii -Value ($digests + @('-', '-', '-'))
