[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Zip,
    [Parameter(Mandatory = $true)][string]$Media,
    [Parameter(Mandatory = $true)][ValidateSet('480', '540', '576', '2160hdr')][string]$Case,
    [ValidateRange(20, 180)][int]$Seconds = 45,
    [string]$Ffprobe = 'ffprobe.exe',
    [switch]$DriverTimingDiagnostic,
    [switch]$Warm,
    [switch]$Interactive
)
$ErrorActionPreference = 'Stop'
function Get-VerifiedMedia($Streams, [string]$Scenario) {
    $video = @($Streams | Where-Object { $_ -and $_.disposition.attached_pic -ne 1 })
    if ($video.Count -ne 1) { throw 'Supply a clip with exactly one video stream, apart from cover art.' }
    $stream = $video[0]
    $expectedHeight = if ($Scenario -eq '2160hdr') { 2160 } else { [int]$Scenario }
    if ($stream.height -ne $expectedHeight -or $stream.width -le 0 -or
        ($Scenario -eq '2160hdr' -and $stream.width -notin 3840, 4096)) {
        throw "Measured source dimensions $($stream.width)x$($stream.height) do not match case $Scenario."
    }
    if ($Scenario -eq '2160hdr' -and
        ($stream.color_transfer -ne 'smpte2084' -or $stream.color_primaries -ne 'bt2020')) {
        throw 'The 2160hdr case requires HDR10 source metadata (PQ transfer and BT.2020 primaries).'
    }
    return $stream
}

function Get-PlaybackEvidence($Lines, $Rows, [string]$Scenario, [bool]$IsInteractive, [bool]$DriverOptIn) {
    $first = $Lines | Where-Object { $_ -match '^rpv: first_media_ms=' } | Select-Object -First 1
    if (-not $first) { throw 'The player did not log a first media frame.' }
    $frame = [regex]::Match(
        [string]$first, '^rpv: first_media_ms=(\d+\.\d+) automated=\S+ hwdec=\S+ hdr=(true|false) refresh_ns=(\d+) seq=(\d+)$')
    if (-not $frame.Success) { throw 'The player did not log a first media frame.' }
    $hdr = $frame.Groups[2].Value -eq 'true'
    if ($Scenario -eq '2160hdr') {
        $hdrSurface = $Lines -match '^rpv: HDR surface_active=1 colorspace=HDR10_ST2084 depth=10\b'
        $hdrFallback = $Lines -match '^rpv: HDR fallback to SDR:'
        if (-not $hdr -or -not $hdrSurface -or $hdrFallback) {
            throw 'HDR output was not confirmed by the first media frame and the HDR10 surface log.'
        }
    }

    $modes = @($Lines | ForEach-Object {
        if ($_ -match '^rpv: tempo de apresenta\u00e7\u00e3o via (\S+)$') { $Matches[1] }
    } | Sort-Object -Unique)
    $mode = if ($modes.Count -eq 1) { $modes[0] } else { 'unknown_or_mixed' }
    if ($mode -eq 'present_timing' -and (
        ($Lines -match '^rpv: present_timing setup failed') -or
        ($Lines -match '^rpv: present caps .*monotonic: false') -or
        -not ($Lines -match '^rpv: present caps .*monotonic: true'))) {
        $mode = 'unknown_or_mixed'
    }
    $result = [ordered]@{
        first_media_log = $first
        first_media_ms = [double]::Parse($frame.Groups[1].Value, [Globalization.CultureInfo]::InvariantCulture)
        reported_hdr = $hdr
        first_media_reported_refresh_ns = [uint64]$frame.Groups[3].Value
        presentation_mode = $mode
        driver_timing_opt_in = $DriverOptIn
        driver_timing_verified = $false
        timing_status = 'interactive'
    }
    if ($IsInteractive) { return $result }

    $firstSequence = [uint64]$frame.Groups[4].Value
    $parsed = foreach ($row in $Rows) {
        $sequence = [uint64]0
        $pts = [int64]0
        $time = [uint64]0
        if ([uint64]::TryParse($row.seq, [ref]$sequence) -and $sequence -ge $firstSequence -and $sequence -gt 0 -and
            [int64]::TryParse($row.source_pts_us, [ref]$pts) -and $pts -ge 0 -and
            [uint64]::TryParse($row.actual_ns, [ref]$time) -and $time -gt 0) {
            [pscustomobject]@{ Sequence = $sequence; Pts = $pts; Time = $time }
        }
    }
    $samples = @($parsed | Sort-Object Sequence)
    $result['timed_present_count'] = $samples.Count
    $result['distinct_source_pts'] = @($samples | Select-Object -ExpandProperty Pts -Unique).Count
    if ($samples.Count -lt 2 -or $result['distinct_source_pts'] -lt 2) {
        $result['timing_status'] = 'no_moving_playback'
        return $result
    }
    $startTime = [decimal]$samples[0].Time
    $span = ([decimal]$samples[-1].Time - $startTime) / 1e9
    $result['clock_sample_span_seconds'] = $span
    $intervals = @(for ($i = 1; $i -lt $samples.Count; $i++) {
        $a = $samples[$i - 1]
        $b = $samples[$i]
        if ($b.Sequence -le $a.Sequence -or $b.Time -lt $a.Time) {
            $result['timing_status'] = 'invalid_sequence'
            break
        }
        if ($b.Sequence - $a.Sequence -eq 1 -and $b.Time -gt $a.Time) {
            [pscustomobject]@{
                At = ([decimal]$b.Time - $startTime) / 1e9
                Ms = ([decimal]$b.Time - [decimal]$a.Time) / 1e6
            }
        }
    })
    if ($result['timing_status'] -eq 'invalid_sequence') { return $result }
    $result['timing_status'] = switch ($mode) {
        'cpu' { 'cpu_submission_only' }
        'present_wait2' { 'cpu_after_present_wait2_only' }
        'present_timing' { 'insufficient_driver_intervals' }
        default { 'unknown_or_mixed_clock' }
    }
    if ($mode -ne 'present_timing' -or $span -lt 10) { return $result }

    foreach ($window in 'first_half_second', 'last_ten_seconds') {
        $selected = @(if ($window -eq 'first_half_second') {
            $intervals | Where-Object At -le 0.5
        } else {
            $intervals | Where-Object At -gt ([Math]::Max(0.5, $span - 10))
        })
        $result[$window] = @{ samples = $selected.Count }
        if ($selected.Count -gt 0) {
            $sorted = @($selected.Ms | Sort-Object)
            $result[$window]['p99_ms'] = $sorted[[int][Math]::Ceiling($sorted.Count * 0.99) - 1]
            $result[$window]['max_ms'] = $sorted[-1]
        }
    }
    if ($result['first_half_second'].samples -gt 0 -and $result['last_ten_seconds'].samples -gt 0) {
        $result['driver_timing_verified'] = $true
        $result['timing_status'] = if ($DriverOptIn) { 'driver_opt_in' } else { 'driver_default' }
    }
    return $result
}

if ($env:OS -ne 'Windows_NT') { throw 'Run on Windows.' }
if ($Interactive -and $DriverTimingDiagnostic) { throw 'Collect diagnostic timing in a separate, timed run.' }
if (Get-Process -Name rpv, rpv-setup -ErrorAction SilentlyContinue) {
    throw 'Close rpv yourself before starting this proof.'
}

$zipFile = Get-Item -LiteralPath $Zip
if ($zipFile.PSIsContainer) { throw 'Choose the portable ZIP file.' }
$zipPath = $zipFile.FullName
$inputFile = Get-Item -LiteralPath $Media
if ($inputFile.PSIsContainer) { throw 'Choose a media file, not a folder.' }
$zipHash = (Get-FileHash -LiteralPath $zipPath).Hash
if ($zipHash -ne '66FD447FD8CB95939CE544B2A005FCFDCA891B684AFBA5CA28563D2BE3E05E54') {
    throw "Expected the public rpv 0.4.0 x64 ZIP. Received SHA-256 $zipHash."
}
if (Get-ChildItem Env: | Where-Object Name -like 'RPV_*') {
    throw 'Remove RPV_* overrides from this PowerShell session before testing.'
}
$probeCommand = Get-Command -Name $Ffprobe -CommandType Application -ErrorAction SilentlyContinue |
    Select-Object -First 1
$source = $null
$probeJson = $null
if ($probeCommand) {
    $probeJson = & $probeCommand.Source -v error -protocol_whitelist file -select_streams v -show_streams -of json -i $inputFile.FullName | Out-String
    if ($LASTEXITCODE -ne 0) { throw 'The external media probe failed.' }
    $source = Get-VerifiedMedia (($probeJson | ConvertFrom-Json).streams) $Case
} else {
    Write-Warning 'Source dimensions and input HDR mode need separate evidence for this media SHA-256.'
}
$root = New-Item -ItemType Directory -Path (Join-Path $env:TEMP ('rpv-proof-' + [guid]::NewGuid()))
$local = New-Item -ItemType Directory -Path (Join-Path $root.FullName 'local')
$roaming = New-Item -ItemType Directory -Path (Join-Path $root.FullName 'roaming\rpv') -Force
Set-Content -LiteralPath (Join-Path $roaming.FullName 'rpv.conf') -Value 'auto-update=no' -Encoding ASCII
$player = Join-Path $root.FullName 'rpv\bin\rpv.exe'
Expand-Archive -LiteralPath $zipPath -DestinationPath $root.FullName
$playerHash = (Get-FileHash -LiteralPath $player).Hash
if ((Get-Item -LiteralPath $player).VersionInfo.ProductVersion -ne '0.4.0') {
    throw 'Unexpected version resource in the verified ZIP.'
}
$csv = Join-Path $root.FullName 'presentation.csv'
if ($source) {
    $probeJson | Set-Content -LiteralPath (Join-Path $root.FullName 'media-probe.json') -Encoding UTF8
}
$stderr = Join-Path $root.FullName 'stderr.txt'
$stdout = Join-Path $root.FullName 'stdout.txt'
$argsList = @(
    '--fullscreen', '--hwdec', 'auto', '--interp', 'camera', '--pacing', 'nearest',
    '--cadence-dedup', 'off', '--image-quality', '--image-deband', '--image-clean',
    '--image-grain', '--image-chroma-guided', '--image-dering',
    '--image-grain-guard', '--image-neural', 'auto'
)
if ($Case -eq '2160hdr') { $argsList += '--hdr' }
if (-not $Interactive) { $argsList += @('--log-timing', $csv, '--duration', "$Seconds") }
$argsList += $inputFile.FullName

$adapters = Get-CimInstance Win32_VideoController |
    Select-Object Name, DriverVersion, CurrentRefreshRate, CurrentHorizontalResolution, CurrentVerticalResolution
$metadata = [ordered]@{
    version = '0.4.0'
    portable_sha256 = $zipHash
    player_sha256 = $playerHash
    media_sha256 = (Get-FileHash -LiteralPath $inputFile.FullName).Hash
    media_bytes = $inputFile.Length
    case = $Case
    source_status = if ($source) { 'external_probe_verified' } else { 'external_evidence_required' }
    source_width = $source.width
    source_height = $source.height
    source_color_transfer = $source.color_transfer
    source_color_primaries = $source.color_primaries
    driver_timing_opt_in = [bool]$DriverTimingDiagnostic
    requested_warm = [bool]$Warm
    interactive = [bool]$Interactive
    windows_build = [Environment]::OSVersion.Version.ToString()
    adapters = @($adapters)
    flags = @($argsList[0..($argsList.Count - 2)])
    requested_duration_seconds = if ($Interactive) { $null } else { $Seconds }
    started_utc = [DateTime]::UtcNow.ToString('o')
}
$notes = Join-Path $root.FullName 'result.json'
$metadata | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $notes -Encoding UTF8
Write-Host "Evidence directory: $($root.FullName)"

$start = New-Object System.Diagnostics.ProcessStartInfo
$start.FileName = $player
$start.Arguments = ($argsList | ForEach-Object { '"' + $_ + '"' }) -join ' '
$start.WorkingDirectory = $root.FullName
$start.UseShellExecute = $false
$start.RedirectStandardError = $true
$start.RedirectStandardOutput = $true
$start.StandardErrorEncoding = [Text.Encoding]::UTF8
$start.StandardOutputEncoding = [Text.Encoding]::UTF8
$start.EnvironmentVariables['RPV_TRACE_OPEN'] = '1'
if ($DriverTimingDiagnostic) { $start.EnvironmentVariables['RPV_PRESENT_TIMING'] = '1' }
$start.EnvironmentVariables['LOCALAPPDATA'] = $local.FullName
$start.EnvironmentVariables['APPDATA'] = $roaming.Parent.FullName
$start.EnvironmentVariables['TEMP'] = $root.FullName
$start.EnvironmentVariables['TMP'] = $root.FullName
$process = [System.Diagnostics.Process]::Start($start)
try {
    $readError = $process.StandardError.ReadToEndAsync()
    $readOutput = $process.StandardOutput.ReadToEndAsync()
    $limit = if ($Interactive) { 600 } else { $Seconds + 45 }
    if (-not $process.WaitForExit($limit * 1000)) {
        $metadata['timed_out'] = $true
        $process.Kill()
        $process.WaitForExit()
    }
    $metadata['exit_code'] = $process.ExitCode
    [IO.File]::WriteAllText($stderr, $readError.GetAwaiter().GetResult())
    [IO.File]::WriteAllText($stdout, $readOutput.GetAwaiter().GetResult())
} finally {
    $process.Dispose()
}
try {
    if ($metadata['timed_out'] -or $metadata['exit_code'] -ne 0) {
        throw "Player did not exit successfully. See $notes and $stderr."
    }
    $rows = if (Test-Path -LiteralPath $csv) { Import-Csv -LiteralPath $csv } else { @() }
    $lines = Get-Content -LiteralPath $stderr -Encoding UTF8
    $evidence = Get-PlaybackEvidence $lines $rows $Case ([bool]$Interactive) ([bool]$DriverTimingDiagnostic)
    foreach ($key in $evidence.Keys) { $metadata[$key] = $evidence[$key] }
    if (-not $Interactive -and ($evidence.clock_sample_span_seconds -lt 10 -or
        $evidence.timing_status -in 'no_moving_playback', 'invalid_sequence')) {
        throw "Playback timing is incomplete. Inspect $notes and $csv for the partial result."
    }
    if ($DriverTimingDiagnostic -and -not $evidence.driver_timing_verified) {
        throw "The diagnostic run did not verify driver presentation timing. See $notes and $stderr."
    }
} catch {
    $metadata['probe_error'] = $_.Exception.Message
    throw
} finally {
    $metadata | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $notes -Encoding UTF8
}
Write-Host "Playback evidence saved to $notes ($($metadata['timing_status']))"
