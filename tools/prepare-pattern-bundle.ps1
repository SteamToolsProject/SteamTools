# 发版前从特征库选当前稳定版和最近几份 pattern, 生成只供编译消费的临时目录.
param(
    [Parameter(Mandatory = $true)]
    [string]$DestinationDirectory,

    [ValidateRange(1, 32)]
    [int]$LatestPerComponent = 4,

    [string]$RepositoryUrl = 'https://github.com/SteamToolsProject/SteamTools-Patterns.git',

    [string]$Ref = 'main'
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$targetRoot = [IO.Path]::GetFullPath((Join-Path $repo 'target'))
if (-not [IO.Path]::IsPathRooted($DestinationDirectory)) {
    $DestinationDirectory = Join-Path $repo $DestinationDirectory
}
$destination = [IO.Path]::GetFullPath($DestinationDirectory)
$relative = [IO.Path]::GetRelativePath($targetRoot, $destination)
if ([string]::IsNullOrWhiteSpace($relative) -or $relative -eq '.' -or $relative -eq '..' -or
    $relative.StartsWith('../') -or $relative.StartsWith('..\')) {
    throw "pattern bundle destination must be a child of $targetRoot"
}

$nonce = [guid]::NewGuid().ToString('N')
New-Item -ItemType Directory -Force -Path $targetRoot | Out-Null
$checkout = Join-Path $targetRoot "pattern-source-$nonce"
$stage = Join-Path $targetRoot "pattern-bundle-$nonce"

function Invoke-Git([string[]]$Arguments) {
    $process = [System.Diagnostics.Process]::new()
    $start = $process.StartInfo
    $start.FileName = 'git.exe'
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    foreach ($argument in $Arguments) {
        $start.ArgumentList.Add($argument)
    }
    [void]$process.Start()
    $stderrTask = $process.StandardError.ReadToEndAsync()
    $stdout = $process.StandardOutput.ReadToEnd()
    $process.WaitForExit()
    $stderr = $stderrTask.GetAwaiter().GetResult()
    if ($process.ExitCode -ne 0) {
        throw "git $($Arguments -join ' ') failed with exit code $($process.ExitCode): $($stderr.Trim())"
    }
    return @($stdout -split '\r?\n' | Where-Object { $_ -ne '' })
}

try {
    Invoke-Git @('-c', 'core.autocrlf=false', 'clone', '--quiet', '--single-branch', '--branch', $Ref, $RepositoryUrl, $checkout) | Out-Null
    $commit = (Invoke-Git @('-C', $checkout, 'rev-parse', 'HEAD') | Select-Object -First 1).Trim()
    if ($commit -notmatch '^[0-9a-f]{40}$') {
        throw "invalid pattern source commit: $commit"
    }

    $manifestPath = Join-Path $checkout 'manifests\stable.json'
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        throw "pattern repository has no stable manifest at $commit"
    }
    $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json -AsHashtable
    if ($manifest.schema -ne 1 -or $manifest.channel -cne 'stable' -or
        $manifest.components -isnot [System.Collections.IDictionary]) {
        throw "pattern repository has an unsupported stable manifest at $commit"
    }

    $components = @('steamclient', 'steamui')
    $selected = @{}
    foreach ($component in $components) {
        $selected[$component] = [System.Collections.Generic.List[string]]::new()
    }
    foreach ($component in $components) {
        if (-not $manifest.components.ContainsKey($component)) {
            throw "stable manifest has no $component entry at $commit"
        }
        $entry = $manifest.components[$component]
        if ($entry.sha256 -isnot [string] -or $entry.sha256 -notmatch '^[0-9a-fA-F]{64}$') {
            throw "stable manifest has an invalid $component DLL hash"
        }
        $expected = "$component/$($entry.sha256.ToLowerInvariant()).toml"
        if ($entry.pattern -cne $expected) {
            throw "stable manifest has an invalid $component pattern path"
        }
        $selected[$component].Add($expected)
    }

    foreach ($component in $components) {
        $recent = Invoke-Git @('-C', $checkout, 'log', '--format=', '--name-only', "--", ":(glob)$component/*.toml")
        foreach ($path in $recent) {
            if ($selected[$component].Count -ge $LatestPerComponent) {
                break
            }
            $path = $path.Trim()
            if ($path -cmatch "^$component/[0-9a-f]{64}\.toml$" -and -not $selected[$component].Contains($path)) {
                $selected[$component].Add($path)
            }
        }
    }

    New-Item -ItemType Directory -Force -Path $stage | Out-Null
    $files = [System.Collections.Generic.List[object]]::new()
    foreach ($component in $components) {
        if ($selected[$component].Count -eq 0) {
            throw "pattern repository has no usable $component files at $commit"
        }
        $componentDirectory = Join-Path $stage $component
        New-Item -ItemType Directory -Force -Path $componentDirectory | Out-Null
        foreach ($path in $selected[$component]) {
            $source = Join-Path $checkout ($path.Replace('/', '\'))
            if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
                throw "selected pattern file is missing: $path"
            }
            $info = Get-Item -LiteralPath $source
            if ($info.Length -le 0 -or $info.Length -gt 1MB) {
                throw "selected pattern has an invalid size: $path ($($info.Length) bytes)"
            }
            $destinationFile = Join-Path $componentDirectory $info.Name
            Copy-Item -LiteralPath $source -Destination $destinationFile
            $files.Add([ordered]@{
                path = $path
                sha256 = (Get-FileHash -LiteralPath $destinationFile -Algorithm SHA256).Hash.ToLowerInvariant()
                bytes = $info.Length
            })
        }
    }

    [IO.File]::WriteAllText((Join-Path $stage 'source-commit.txt'), $commit)
    $metadata = [ordered]@{
        schema = 1
        repository = $RepositoryUrl
        ref = $Ref
        commit = $commit
        latest_per_component = $LatestPerComponent
        files = @($files | Sort-Object { $_.path })
    }
    $metadata | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $stage 'bundle.json') -Encoding utf8

    if (Test-Path -LiteralPath $destination) {
        $existing = Get-Item -LiteralPath $destination -Force
        if ($existing.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "pattern bundle destination cannot be a link: $destination"
        }
        Remove-Item -LiteralPath $destination -Recurse -Force
    }
    [IO.Directory]::Move($stage, $destination)
    Write-Host "[patterns] $($files.Count) files from $commit selected for $destination"
    return $destination
}
finally {
    foreach ($temporary in @($checkout, $stage)) {
        if (Test-Path -LiteralPath $temporary) {
            Remove-Item -LiteralPath $temporary -Recurse -Force
        }
    }
}
