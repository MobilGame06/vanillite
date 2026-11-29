<#
.SYNOPSIS
TOTP (RFC 6238) for the unattended SimplySign login of the release workflow.

.DESCRIPTION
Dot-source this file. ConvertFrom-OtpAuthUri reads an otpauth:// URI (the content of the QR
code a TOTP app scans) or a bare Base32 secret; Get-Totp computes the code for a point in time.
Tests: scripts/release/totp.tests.ps1 (RFC 6238 appendix B vectors).
#>

Set-StrictMode -Version Latest

# Decodes RFC 4648 Base32 (case-insensitive; spaces, dashes and '=' padding ignored).
function ConvertFrom-Base32([string] $Text) {
    $alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'
    $clean = ($Text -replace '[\s=-]', '').ToUpperInvariant()
    if ($clean.Length -eq 0) { throw 'The TOTP secret is empty.' }
    $bytes = New-Object System.Collections.Generic.List[byte]
    $buffer = 0
    $bits = 0
    foreach ($c in $clean.ToCharArray()) {
        $value = $alphabet.IndexOf($c)
        if ($value -lt 0) { throw "The TOTP secret is not Base32 (character '$c')." }
        $buffer = (($buffer -shl 5) -bor $value) -band 0xFFFF
        $bits += 5
        if ($bits -ge 8) {
            $bits -= 8
            $bytes.Add([byte](($buffer -shr $bits) -band 0xFF))
        }
    }
    , $bytes.ToArray()
}

# Reads an otpauth://totp/...?secret=...&algorithm=...&digits=...&period=... URI or a bare
# Base32 secret into @{ Key; Algorithm; Digits; Period }. A bare secret, or a URI without
# them, gets the parameters of Certum's SimplySign QR code: SHA256, 6 digits, 30 seconds.
function ConvertFrom-OtpAuthUri([string] $Value) {
    $Value = $Value.Trim()
    $params = @{}
    if ($Value -match '^otpauth://') {
        if ($Value -notmatch '^otpauth://totp/') { throw 'The otpauth URI is not a TOTP URI (otpauth://totp/...).' }
        $query = if ($Value.Contains('?')) { $Value.Substring($Value.IndexOf('?') + 1) } else { '' }
        foreach ($pair in $query.Split('&')) {
            if (-not $pair) { continue }
            $kv = $pair.Split('=', 2)
            $params[[Uri]::UnescapeDataString($kv[0]).ToLowerInvariant()] =
                if ($kv.Count -gt 1) { [Uri]::UnescapeDataString($kv[1]) } else { '' }
        }
        if (-not $params['secret']) { throw 'The otpauth URI has no secret parameter.' }
        $secret = $params['secret']
    }
    else {
        $secret = $Value
    }
    $algorithm = if ($params['algorithm']) { $params['algorithm'].ToUpperInvariant() -replace '-', '' } else { 'SHA256' }
    if ($algorithm -notin @('SHA1', 'SHA256', 'SHA512')) { throw "Unsupported TOTP algorithm '$algorithm'." }
    $digits = if ($params['digits']) { [int] $params['digits'] } else { 6 }
    if ($digits -lt 6 -or $digits -gt 10) { throw "Unsupported TOTP length $digits." }
    $period = if ($params['period']) { [int] $params['period'] } else { 30 }
    if ($period -lt 1) { throw "Invalid TOTP period $period." }
    @{ Key = (ConvertFrom-Base32 $secret); Algorithm = $algorithm; Digits = $digits; Period = $period }
}

# The TOTP code for $UnixTime (seconds since 1970-01-01 UTC; default now).
function Get-Totp {
    param(
        [Parameter(Mandatory = $true)] [byte[]] $Key,
        [string] $Algorithm = 'SHA1',
        [int] $Digits = 6,
        [int] $Period = 30,
        [long] $UnixTime = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    )
    $counter = [long] [Math]::Floor($UnixTime / $Period)
    $message = [BitConverter]::GetBytes($counter)
    if ([BitConverter]::IsLittleEndian) { [Array]::Reverse($message) }
    $hmac = switch ($Algorithm) {
        'SHA1' { New-Object System.Security.Cryptography.HMACSHA1 (, $Key) }
        'SHA256' { New-Object System.Security.Cryptography.HMACSHA256 (, $Key) }
        'SHA512' { New-Object System.Security.Cryptography.HMACSHA512 (, $Key) }
        default { throw "Unsupported TOTP algorithm '$Algorithm'." }
    }
    try { $hash = $hmac.ComputeHash($message) } finally { $hmac.Dispose() }
    $offset = $hash[$hash.Length - 1] -band 0x0F
    $binary = (([long] ($hash[$offset] -band 0x7F)) -shl 24) -bor
        (([long] $hash[$offset + 1]) -shl 16) -bor (([long] $hash[$offset + 2]) -shl 8) -bor [long] $hash[$offset + 3]
    ($binary % [long] [Math]::Pow(10, $Digits)).ToString().PadLeft($Digits, '0')
}
