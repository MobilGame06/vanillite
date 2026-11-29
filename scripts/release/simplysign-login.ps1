<#
.SYNOPSIS
Logs in to SimplySign Desktop without a person, for the signing job of the release workflow.

.DESCRIPTION
SimplySign Desktop has no command-line login, only its login dialog. This script starts it
(installed before, see .github/workflows/release.yml), fills the dialog with the account (e-mail)
and a TOTP code computed from the secret of the SimplySign app's QR code, and waits until a code
signing certificate with a private key appears in Cert:\CurrentUser\My. A rejected code is
retried with the code of a later TOTP period, at most $MaxSubmits times in all: repeated wrong
codes can lock the Certum account. The account and the secret come from environment variables
and are never printed; the code is masked in the workflow log.

Environment: CERTUM_SIMPLYSIGN_USER (the SimplySign account e-mail), CERTUM_TOTP_URI (the
otpauth:// URI of the QR code, or its Base32 secret). docs/development.md, "Signing the Windows
build".
#>
# Write-Host on purpose: progress for the workflow log, no pipeline output.
[Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSAvoidUsingWriteHost', '')]
param(
    [string] $ExePath,
    [int] $MaxSubmits = 3,
    [int] $TimeoutSeconds = 240
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'totp.ps1')

$user = $env:CERTUM_SIMPLYSIGN_USER
if (-not $user) { throw 'CERTUM_SIMPLYSIGN_USER is not set.' }
if (-not $env:CERTUM_TOTP_URI) { throw 'CERTUM_TOTP_URI is not set.' }
$totp = ConvertFrom-OtpAuthUri $env:CERTUM_TOTP_URI
Write-Host "TOTP: $($totp.Algorithm), $($totp.Digits) digits, $($totp.Period) s period"

if (-not $ExePath) {
    $ExePath = @(${env:ProgramFiles}, ${env:ProgramFiles(x86)}) | Where-Object { $_ -and (Test-Path -LiteralPath (Join-Path $_ 'Certum')) } |
        ForEach-Object { Get-ChildItem -LiteralPath (Join-Path $_ 'Certum') -Recurse -Filter 'SimplySignDesktop.exe' -ErrorAction SilentlyContinue } |
        Select-Object -First 1 -ExpandProperty FullName
    if (-not $ExePath) { throw 'SimplySignDesktop.exe not found under Program Files\Certum: is SimplySign Desktop installed?' }
}

# Settings for an unattended start: the login dialog opens by itself, no autostart, English,
# certificates stay registered while connected.
$settings = 'HKCU:\Software\Certum\SimplySign'
New-Item -Path $settings -Force | Out-Null
foreach ($entry in @{ ShowLoginDialogOnStart = 1; ShowLoginDialogOnAppRequest = 1; Autostart = 0; LangID = 9; UnregisterCertificatesOnDisconnect = 0 }.GetEnumerator()) {
    Set-ItemProperty -Path $settings -Name $entry.Key -Value $entry.Value -Type DWord
}

Add-Type @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
public static class SoulshaleWindows {
    public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc proc, IntPtr lParam);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll")] static extern int GetWindowTextLength(IntPtr hWnd);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    struct RECT { public int Left, Top, Right, Bottom; }
    // Visible, titled top-level windows of a process, largest first.
    public static IntPtr[] Of(uint pid) {
        var found = new List<KeyValuePair<long, IntPtr>>();
        EnumWindows((h, l) => {
            uint p;
            GetWindowThreadProcessId(h, out p);
            RECT r;
            if (p == pid && IsWindowVisible(h) && GetWindowTextLength(h) > 0 && GetWindowRect(h, out r))
                found.Add(new KeyValuePair<long, IntPtr>((long)(r.Right - r.Left) * (r.Bottom - r.Top), h));
            return true;
        }, IntPtr.Zero);
        found.Sort((a, b) => b.Key.CompareTo(a.Key));
        var result = new IntPtr[found.Count];
        for (int i = 0; i < found.Count; i++) result[i] = found[i].Value;
        return result;
    }
}
'@

$shell = New-Object -ComObject WScript.Shell

function Get-AppWindow { @([SoulshaleWindows]::Of([uint32] $script:app.Id)) }

function Select-AppWindow([IntPtr] $Handle) {
    for ($i = 0; $i -lt 10; $i++) {
        [void] [SoulshaleWindows]::SetForegroundWindow($Handle)
        Start-Sleep -Milliseconds 300
        if ([SoulshaleWindows]::GetForegroundWindow() -eq $Handle) { return }
    }
    Write-Host '::warning::Could not bring the SimplySign window to the foreground.'
}

# Types text by pasting it: SendKeys into the Qt dialog can drop characters.
function Send-Text([string] $Text) {
    Set-Clipboard -Value $Text
    $shell.SendKeys('^a'); Start-Sleep -Milliseconds 120
    $shell.SendKeys('{DEL}'); Start-Sleep -Milliseconds 120
    $shell.SendKeys('^v'); Start-Sleep -Milliseconds 250
    Set-Clipboard -Value ' '
}

function Get-Period { [long] [Math]::Floor([DateTimeOffset]::UtcNow.ToUnixTimeSeconds() / $totp.Period) }

# A code from a period after $After with at least 10 s left (a period is never used twice:
# SimplySign rejects a code again in the period of a rejected one).
function Get-Code([long] $After) {
    while ($true) {
        $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
        $left = $totp.Period - ($now % $totp.Period)
        if ((Get-Period) -gt $After -and $left -ge 10) { break }
        Start-Sleep -Seconds ([Math]::Max(1, $left))
    }
    $code = Get-Totp -Key $totp.Key -Algorithm $totp.Algorithm -Digits $totp.Digits -Period $totp.Period
    Write-Host "::add-mask::$code"
    $code
}

# Closes a modal window over the login dialog: the "new version" question (never "Yes",
# which downloads an update) or the "invalid user name or token" message. $true once gone.
function Close-Popup([IntPtr] $Login) {
    foreach ($keys in '%n', '{TAB} ', '{ENTER}') {
        $popup = @(Get-AppWindow | Where-Object { $_ -ne $Login })
        if ($popup.Count -eq 0) { return $true }
        Select-AppWindow $popup[0]
        $shell.SendKeys($keys)
        Start-Sleep -Milliseconds 800
    }
    @(Get-AppWindow | Where-Object { $_ -ne $Login }).Count -eq 0
}

# PowerShell unrolls the returned array: an empty one arrives as $null, so callers wrap the
# call in @() (StrictMode has no .Count on $null).
function Get-SigningCertificate {
    @(Get-ChildItem Cert:\CurrentUser\My -ErrorAction SilentlyContinue | Where-Object {
            $_.HasPrivateKey -and ($_.EnhancedKeyUsageList | Where-Object { $_.ObjectId -eq '1.3.6.1.5.5.7.3.3' })
        })
}

Write-Host "Starting $ExePath"
$app = Start-Process -FilePath $ExePath -PassThru
$deadline = (Get-Date).AddSeconds(60)
while (@(Get-AppWindow).Count -eq 0) {
    if ($app.HasExited) { throw "SimplySign Desktop exited at start (exit code $($app.ExitCode))." }
    if ((Get-Date) -gt $deadline) { throw 'SimplySign Desktop opened no window within 60 s.' }
    Start-Sleep -Seconds 1
}
$login = @(Get-AppWindow)[0]
# The update check may open its question a moment later; close it before typing.
for ($i = 0; $i -lt 5; $i++) {
    Start-Sleep -Seconds 1
    [void] (Close-Popup $login)
}

$submits = 0
$lastPeriod = -1
function Submit-Login([switch] $TokenOnly) {
    $code = Get-Code $script:lastPeriod
    if (-not $TokenOnly) {
        Select-AppWindow $login
        Send-Text $user
        $shell.SendKeys('{TAB}'); Start-Sleep -Milliseconds 250
    }
    # After a rejection the dialog keeps the account and focuses the empty token field.
    Send-Text $code
    $shell.SendKeys('{ENTER}')
    $script:lastPeriod = Get-Period
    $script:submits++
    Write-Host "Login submitted ($script:submits/$MaxSubmits)"
}

Submit-Login
$deadline = (Get-Date).AddSeconds($TimeoutSeconds)
while (@(Get-SigningCertificate).Count -eq 0) {
    if ($app.HasExited) { throw "SimplySign Desktop exited during the login (exit code $($app.ExitCode))." }
    if ((Get-Date) -gt $deadline) { throw "No code signing certificate in Cert:\CurrentUser\My $TimeoutSeconds s after the login." }
    if (@(Get-AppWindow | Where-Object { $_ -ne $login }).Count -gt 0) {
        if ($submits -ge $MaxSubmits) {
            throw "SimplySign rejected the login $submits times; stopped so the account is not locked. Check CERTUM_SIMPLYSIGN_USER and CERTUM_TOTP_URI (docs/development.md, 'Signing the Windows build')."
        }
        Write-Host 'Login dialog shows a message (rejected code or update question); closing it and retrying with a new code'
        if (Close-Popup $login) { Submit-Login -TokenOnly }
    }
    Start-Sleep -Seconds 3
}
foreach ($certificate in @(Get-SigningCertificate)) {
    Write-Host "Certificate available: $($certificate.Subject), thumbprint $($certificate.Thumbprint), valid until $($certificate.NotAfter.ToString('yyyy-MM-dd'))"
}
