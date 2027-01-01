#requires -Version 5.1
# Read-only. Run while Steam is open. No raw logs, paths or IDs in the report.
[CmdletBinding()]
param([string]$Checksums)

$ErrorActionPreference = 'Stop'
trap { Write-Output 'check=inconclusive (cannot read process or files)'; exit 1 }
$clients = @(Get-Process -Name steam -ErrorAction SilentlyContinue)
if ($clients.Count -ne 1 -or !$clients[0].Path) {
    Write-Output 'check=need_one_readable_steam_process'
    exit 1
}
$client = $clients[0]
$root = [IO.Path]::GetDirectoryName($client.Path)
$started = ([DateTimeOffset]$client.StartTime).ToUnixTimeMilliseconds()
$data = Join-Path $root 'steamtools'
$tables = Split-Path -Parent $PSScriptRoot
$core = @('stbase.dll', 'dwmapi.dll', 'xinput1_4.dll')

function Get-InstallDigest([string]$Name) {
    $path = Join-Path $root $Name
    $stream = $sha = $null
    try {
        if (!(Test-Path -LiteralPath $path)) { return '-' }
        $item = Get-Item -LiteralPath $path -Force
        if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return '!' }
        $stream = [IO.File]::OpenRead($path)
        $sha = [Security.Cryptography.SHA256]::Create()
        return [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '')
    } catch { return '!' }
    finally {
        if ($stream) { $stream.Dispose() }
        if ($sha) { $sha.Dispose() }
    }
}

function Read-InstallTable([string]$List, [int]$Offset) {
    $path = Join-Path $tables $List
    if (!(Test-Path -LiteralPath $path)) { return }
    foreach ($line in [IO.File]::ReadLines($path)) {
        $row = $line.Split(' ')
        if ($row.Count -ne ($Offset + 3) -or $row[0] -notmatch '^v?\d+\.\d+\.\d+(-fix)?$') { continue }
        $hashes = $row[$Offset..($Offset + 2)]
        if (($hashes[0..1] -notmatch '^[0-9a-f]{64}$').Count -or $hashes[2] -notmatch '^([0-9a-f]{64}|-)$') { continue }
        [PSCustomObject]@{ Version = $row[0]; Hashes = $hashes }
    }
}

function Get-ReleaseMatch($Rows, [string[]]$Digests) {
    if (!$Rows.Count) { return 'no_table' }
    foreach ($row in $Rows) {
        if (($row.Hashes -join ' ') -eq ($Digests -join ' ')) { return $row.Version }
    }
    return 'no_match'
}

$actual = @($core | ForEach-Object { Get-InstallDigest $_ })
$ostHost = Get-InstallDigest 'OpenSteamTool.dll'
$ost = @($ostHost, $actual[1], $actual[2])
$saved = @($core[1..2] | Where-Object { (Get-InstallDigest "$_.stt-paused") -ne '-' })
$markers = $ostHost -ne '-' -or (Test-Path -LiteralPath (Join-Path $root 'opensteamtool.toml')) -or
    (Test-Path -LiteralPath (Join-Path $root 'opensteamtool'))
$stRows = @(Read-InstallTable 'legacy-releases.txt' 1)
$ostRows = @(Read-InstallTable 'ost-releases.txt' 2)
$ostHashes = @($ostRows | ForEach-Object { $_.Hashes })
Write-Output "steamtools_release=$(Get-ReleaseMatch $stRows $actual) ost_release=$(Get-ReleaseMatch $ostRows $ost) ost_data=$markers saved_slots=$($saved.Count)"

$receipt = Join-Path $data 'installed.sha256'
$record = @()
$state = 'absent'
if (Test-Path -LiteralPath $receipt) {
    $state = 'invalid'
    if ((Get-Item -LiteralPath $receipt).Length -le 1024) {
        $lines = [IO.File]::ReadAllLines($receipt)
        if ($lines.Count -eq 6 -and ($lines[0..2] -notmatch '^[0-9a-f]{64}$').Count -eq 0 -and
            ($lines[3..5] -notmatch '^([0-9a-f]{64}|-)$').Count -eq 0) {
            $record = $lines
            $state = 'present'
        }
    }
}
Write-Output "receipt=$state"
$expected = @{}
if ($Checksums) {
    foreach ($line in [IO.File]::ReadAllLines((Resolve-Path -LiteralPath $Checksums).Path)) {
        if ($line -notmatch '^([0-9a-f]{64})\s+(\S+)$' -or $Matches[2] -notin $core -or $expected.ContainsKey($Matches[2])) {
            Write-Output 'check=invalid_reference'
            exit 1
        }
        $expected[$Matches[2]] = $Matches[1]
    }
    if ($expected.Count -ne 3) { Write-Output 'check=invalid_reference'; exit 1 }
}
for ($i = 0; $i -lt $core.Count; $i++) {
    $name = $core[$i]
    $file = switch ($actual[$i]) { '-' { 'missing' } '!' { 'unreadable' } default { 'present' } }
    $summary = "$name=$file"
    if ($file -eq 'present' -and $ostRows.Count) { $summary += " known_ost=$($actual[$i] -in $ostHashes)" }
    if ($file -eq 'present' -and $record.Count) { $summary += " receipt_match=$($actual[$i] -eq $record[$i])" }
    if ($expected.Count) { $summary += " package_match=$($actual[$i] -eq $expected[$name])" }
    Write-Output $summary
}

# Both PID and time are needed because Windows reuses process IDs.
$id = $client.Id
foreach ($log in 'loader', 'host') {
    $path = Join-Path $data "$log.log"
    $events = @()
    $reader = $null
    try {
        if (Test-Path -LiteralPath $path) {
            # The running host keeps the log open for writing and may rotate it.
            $share = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
            $reader = [IO.StreamReader]::new([IO.File]::Open($path, 'Open', 'Read', $share))
            while ($null -ne ($line = $reader.ReadLine())) {
                if ($line -notmatch '^ts_unix_ms=(\d{1,15}) ' -or [long]$Matches[1] -lt $started) { continue }
                if ($log -eq 'loader') {
                    if ($line -match " pid=$id proxy=(dwmapi|xinput1_4) event=host_load ok=([01]) restored=(none|old|new|old_over_broken) .*?win_err=(\d{1,10})(?: |$)") {
                        $events += "$($Matches[1]) ok=$($Matches[2]) restored=$($Matches[3]) win_err=$($Matches[4])"
                    }
                } elseif ($line -match " session=stt-$id-(\d{1,15})-\d+ " -and [long]$Matches[1] -ge $started -and
                    $line -match ' message="(host_init=starting|host_init=failed|status=init complete)(?: |")') {
                    $events += $Matches[1]
                }
            }
        }
        if (!$events.Count) { $events = @('not_observed') }
    } catch { $events = @('unreadable') }
    finally { if ($reader) { $reader.Dispose() } }
    Write-Output "$log [$($events -join ', ')]"
}
if ($client.HasExited) { Write-Output 'check=steam_restarted_repeat_check'; exit 1 }
