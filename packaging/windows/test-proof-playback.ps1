param([string]$Sample480)
$ErrorActionPreference = 'Stop'
$tokens = $null
$parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile(
    (Join-Path $PSScriptRoot 'proof-playback.ps1'), [ref]$tokens, [ref]$parseErrors)
if ($parseErrors.Count -gt 0) { throw ($parseErrors -join [Environment]::NewLine) }
if ($ast.Extent.Text -notmatch 'EnvironmentVariables\[''RPV_TRACE_OPEN''\]\s*=') {
    throw 'The launched player cannot emit the first-media marker without RPV_TRACE_OPEN.'
}
foreach ($definition in $ast.FindAll({param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst]
}, $false)) {
    . ([scriptblock]::Create($definition.Extent.Text))
}

function Assert($condition, $message) {
    if (-not $condition) { throw $message }
}
function Reject([scriptblock]$action, [string]$message) {
    try { & $action } catch { if ($_.Exception.Message -like "*$message*") { return }; throw }
    throw "Expected rejection containing '$message'"
}

foreach ($height in 480, 540, 576) {
    $media = Get-VerifiedMedia @([pscustomobject]@{width = 720; height = $height}) "$height"
    Assert ($media.height -eq $height) 'Source height changed'
}
$hdr10 = [pscustomobject]@{width = 3840; height = 2160; color_transfer = 'smpte2084'; color_primaries = 'bt2020'}
Assert ((Get-VerifiedMedia @($hdr10) '2160hdr').width -eq 3840) '4K HDR source was rejected'
Reject { Get-VerifiedMedia @($hdr10) '480' } 'source dimensions'
Reject { Get-VerifiedMedia @([pscustomobject]@{width = 1920; height = 2160}) '2160hdr' } 'source dimensions'
Reject { Get-VerifiedMedia @([pscustomobject]@{width = 3840; height = 2160; color_transfer = 'bt709'}) '2160hdr' } 'HDR10'
Reject { Get-VerifiedMedia @($hdr10, $hdr10) '2160hdr' } 'one video stream'

$first = 'rpv: first_media_ms=750.35 automated=true hwdec=true hdr=true refresh_ns=6060606 seq=2'
$hdrSurface = 'rpv: HDR surface_active=1 colorspace=HDR10_ST2084 depth=10 peak_nits=800'
$driver = 'rpv: tempo de apresentação via present_timing'
$driverCaps = 'rpv: present caps PresentCaps { absolute: true, monotonic: true, vrr: false, min_refresh_ns: 6060606 }'
$unstableCaps = $driverCaps.Replace('monotonic: true', 'monotonic: false')
$csv = @'
seq,source_pts_us,target_ns,actual_ns,refresh_ns,audio_clock_ns
10,10000000,0,11000000000,6060606,0
2,0,0,1000000000,6060606,0
999,-1,0,90000000000,6060606,0
0,100,0,20000000000,6060606,0
12,10100000,0,0,6060606,0
11,10066700,0,11066500000,6060606,0
3,100000,0,1100000000,6060606,0
before-not-numeric,100,0,22200000000,6060606,0
'@ | ConvertFrom-Csv
$evidence = Get-PlaybackEvidence @($driver, $driverCaps, $hdrSurface, $first) $csv '2160hdr' $false $true
Assert ($evidence.driver_timing_verified -and $evidence.timing_status -eq 'driver_opt_in') 'Driver samples were not classified separately'
Assert ($evidence.timed_present_count -eq 4 -and $evidence.distinct_source_pts -eq 4) 'Invalid or zero rows were counted'
Assert ($evidence.first_half_second.samples -eq 1 -and $evidence.first_half_second.p99_ms -eq 100) 'Unordered presents skewed the opening'
Assert ($evidence.last_ten_seconds.samples -eq 1 -and $evidence.last_ten_seconds.p99_ms -eq 66.5) 'Gap or arrival order skewed p99'
Assert ($evidence.first_media_ms -eq 750.35 -and $evidence.reported_hdr) 'First frame metadata was lost'

foreach ($mode in 'cpu', 'present_wait2') {
    $evidence = Get-PlaybackEvidence @("rpv: tempo de apresentação via $mode", $first) $csv '480' $false $false
    Assert ($evidence.presentation_mode -eq $mode -and -not $evidence.driver_timing_verified) 'Host clock was labeled driver timing'
    Assert (-not $evidence.Contains('first_half_second')) 'Host sample intervals were labeled display timing'
}
$evidence = Get-PlaybackEvidence @($driver, $driverCaps, 'rpv: present_timing setup failed (error), falling back', $first) $csv '480' $false $true
Assert (-not $evidence.driver_timing_verified) 'Fallback samples were accepted as driver timing'
$evidence = Get-PlaybackEvidence @($driver, $driverCaps, $first, $unstableCaps) $csv '480' $false $true
Assert (-not $evidence.driver_timing_verified) 'An ambiguous clock change was accepted as driver timing'
$duplicate = @($csv) + @($csv[0])
$evidence = Get-PlaybackEvidence @($driver, $driverCaps, $first) $duplicate '480' $false $true
Assert ($evidence.timing_status -eq 'invalid_sequence' -and -not $evidence.driver_timing_verified) 'Duplicate sequence was accepted'
$backward = @($csv)
$backward[0].actual_ns = '1050000000'
$evidence = Get-PlaybackEvidence @($driver, $driverCaps, $first) $backward '480' $false $true
Assert ($evidence.timing_status -eq 'invalid_sequence' -and -not $evidence.driver_timing_verified) 'Timestamp reversal was accepted'
$evidence = Get-PlaybackEvidence @($driver, $driverCaps, $first) @() '480' $false $true
Assert ($evidence.timing_status -eq 'no_moving_playback') 'Empty timing passed'
Reject { Get-PlaybackEvidence @($driver) $csv '480' $false $true } 'first media'
Reject { Get-PlaybackEvidence @($driver, $driverCaps, $hdrSurface, ($first.Replace('hdr=true', 'hdr=false'))) $csv '2160hdr' $false $true } 'HDR output'
$evidence = Get-PlaybackEvidence @($driver, $driverCaps, $hdrSurface, $first, 'rpv: HDR surface_active=0 restored=1') $csv '2160hdr' $false $true
Assert ($evidence.reported_hdr) 'Successful HDR playback was rejected because the player restored SDR on exit'
Reject { Get-PlaybackEvidence @($driver, $driverCaps, $first) $csv '2160hdr' $false $true } 'HDR output'
Reject { Get-PlaybackEvidence @($driver, $driverCaps, $hdrSurface, $first, 'rpv: HDR fallback to SDR: unsupported') $csv '2160hdr' $false $true } 'HDR output'
if ($Sample480) {
    $observed = & ffprobe -v error -protocol_whitelist file -select_streams v -show_streams -of json -i $Sample480 | Out-String
    Assert ($LASTEXITCODE -eq 0) 'ffprobe failed on the actual sample'
    $media = Get-VerifiedMedia (($observed | ConvertFrom-Json).streams) '480'
    Assert ($media.width -gt 0 -and $media.codec_name) 'Real media stream metadata was lost'
    Write-Host "External probe verified ${Sample480}: $($media.width)x$($media.height) $($media.codec_name)"
}
Write-Host 'Playback evidence checks passed (source, HDR, first picture, clock origin and ordered samples).'
