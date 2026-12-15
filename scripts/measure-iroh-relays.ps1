# Opt-in, synthetic public relay measurements. Never opens a customer session.
param([ValidateRange(1,10)][int] $Rounds = 3, [string[]] $CargoOptions = @())
$ErrorActionPreference = 'Stop'
$previous = $env:ORAX_QA_RELAY
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $artifacts = cargo test --locked -p boundary-session --lib --no-run --message-format=json @CargoOptions
    if ($LASTEXITCODE) { throw 'Could not build the session tests.' }
    $test = @($artifacts | ForEach-Object { $_ | ConvertFrom-Json } |
        Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'boundary_session' -and $_.executable })
    if ($test.Count -ne 1) { throw 'Expected one boundary-session test executable.' }
    $regions = @('east','eu','ap','west')
    for ($round = 0; $round -lt $Rounds; $round++) {
        for ($i = 0; $i -lt $regions.Count; $i++) {
            $env:ORAX_QA_RELAY = $regions[($round + $i) % $regions.Count]
            $lines = & ($test[0].executable) public_relay_carries_a_frame_without_direct_ip_transport --ignored --nocapture
            $ok = $LASTEXITCODE -eq 0
            $match = [regex]::Match(($lines -join "`n"), 'region=(\w+) setup_ms=(\d+) ready_to_decode_ms=(\d+) total_ms=(\d+)')
            if (!$ok -or !$match.Success -or $match.Groups[1].Value -ne $env:ORAX_QA_RELAY) {
                throw "Relay measurement failed for $env:ORAX_QA_RELAY in round $($round+1)"
            }
            [pscustomobject]@{
                Round = $round + 1
                Region = $env:ORAX_QA_RELAY
                SetupMs = [int]$match.Groups[2].Value
                ReadyToDecodeMs = [int]$match.Groups[3].Value
                TotalMs = [int]$match.Groups[4].Value
            }
        }
    }
} finally {
    $env:ORAX_QA_RELAY = $previous
    Pop-Location
}
