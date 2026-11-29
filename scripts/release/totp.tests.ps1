<#
.SYNOPSIS
Tests scripts/release/totp.ps1 against the RFC 6238 appendix B vectors and the otpauth parser.
Run: pwsh -NoProfile -File scripts/release/totp.tests.ps1 (exit code 1 on a failure).
#>
# Write-Host on purpose: a test script reporting to the console.
[Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSAvoidUsingWriteHost', '')]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'totp.ps1')

function ConvertTo-Base32([byte[]] $Bytes) {
    $alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'
    $out = New-Object Text.StringBuilder
    $buffer = 0
    $bits = 0
    foreach ($b in $Bytes) {
        $buffer = (($buffer -shl 8) -bor $b) -band 0xFFFF
        $bits += 8
        while ($bits -ge 5) {
            $bits -= 5
            [void] $out.Append($alphabet[($buffer -shr $bits) -band 31])
        }
    }
    if ($bits -gt 0) { [void] $out.Append($alphabet[($buffer -shl (5 - $bits)) -band 31]) }
    $out.ToString()
}

$failures = 0
function Assert-Equal($Expected, $Actual, [string] $What) {
    if ($Expected -ne $Actual) {
        Write-Host "FAIL $What`: expected '$Expected', got '$Actual'"
        $script:failures++
    }
}

# RFC 6238 appendix B: the ASCII seeds repeat "1234567890" to 20, 32 and 64 bytes.
$seeds = @{
    SHA1 = [Text.Encoding]::ASCII.GetBytes('12345678901234567890')
    SHA256 = [Text.Encoding]::ASCII.GetBytes('12345678901234567890123456789012')
    SHA512 = [Text.Encoding]::ASCII.GetBytes('1234567890123456789012345678901234567890123456789012345678901234')
}
$vectors = @(
    @(59, '94287082', '46119246', '90693936'),
    @(1111111109, '07081804', '68084774', '25091201'),
    @(1111111111, '14050471', '67062674', '99943326'),
    @(1234567890, '89005924', '91819424', '93441116'),
    @(2000000000, '69279037', '90698825', '38618901'),
    @(20000000000, '65353130', '77737706', '47863826')
)
foreach ($v in $vectors) {
    $i = 1
    foreach ($algorithm in 'SHA1', 'SHA256', 'SHA512') {
        Assert-Equal $v[$i] (Get-Totp -Key $seeds[$algorithm] -Algorithm $algorithm -Digits 8 -UnixTime $v[0]) "$algorithm at $($v[0])"
        $i++
    }
}

# The otpauth parser: Base32 round trip, parameters, defaults.
$b32 = ConvertTo-Base32 $seeds.SHA256
$uri = ConvertFrom-OtpAuthUri "otpauth://totp/Certum:someone%40example.com?secret=$($b32.ToLowerInvariant())&issuer=Certum&algorithm=SHA256&digits=8&period=30"
Assert-Equal 'SHA256' $uri.Algorithm 'URI algorithm'
Assert-Equal 8 $uri.Digits 'URI digits'
Assert-Equal 30 $uri.Period 'URI period'
Assert-Equal '91819424' (Get-Totp -Key $uri.Key -Algorithm $uri.Algorithm -Digits $uri.Digits -Period $uri.Period -UnixTime 1234567890) 'URI code'
# Certum's form: SHA256, 6 digits, a padded secret; bare secrets get the same parameters.
$padded = (ConvertTo-Base32 $seeds.SHA256) + '===='
$certum = ConvertFrom-OtpAuthUri "otpauth://totp/Certum:someone?secret=$padded&issuer=Certum&algorithm=SHA256&digits=6&period=30"
Assert-Equal '119246' (Get-Totp -Key $certum.Key -Algorithm $certum.Algorithm -Digits $certum.Digits -Period $certum.Period -UnixTime 59) 'Certum URI code'
foreach ($secret in $padded, $padded.TrimEnd('=')) {
    $bare = ConvertFrom-OtpAuthUri $secret
    Assert-Equal 'SHA256' $bare.Algorithm 'bare secret algorithm'
    Assert-Equal 6 $bare.Digits 'bare secret digits'
    Assert-Equal '119246' (Get-Totp -Key $bare.Key -Algorithm $bare.Algorithm -UnixTime 59) "bare secret code ($secret)"
}
foreach ($bad in 'otpauth://hotp/x?secret=GEZDGNBV', 'otpauth://totp/x?issuer=Certum', 'not base32!', 'otpauth://totp/x?secret=GEZDGNBV&algorithm=MD5') {
    $threw = $false
    try { ConvertFrom-OtpAuthUri $bad | Out-Null } catch { $threw = $true }
    Assert-Equal $true $threw "rejects '$bad'"
}

if ($failures -gt 0) {
    Write-Host "$failures TOTP test(s) failed"
    exit 1
}
Write-Host 'TOTP tests passed'
