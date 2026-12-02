#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ConfigPath,
    [Parameter(Mandatory)][ValidateSet('Baseline', 'Exercise', 'Restored')][string]$Phase
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$config = Get-Content -LiteralPath $ConfigPath -Raw | ConvertFrom-Json
$out = Join-Path $config.output $Phase
$result = [ordered]@{ ok = $false; phase = $Phase; error = $null; topology = $null; childrenJoined = $true }

function Invoke-LoggedProbe([string]$Name, [string]$Program, [string[]]$ProbeArguments) {
    if ($ProbeArguments -match '["\r\n]') { throw 'Unexpected character in a probe argument.' }
    $arguments = ($ProbeArguments | ForEach-Object { '"' + ($_ -replace '(\\+)$', '$1$1') + '"' }) -join ' '
    $launch = @{
        FilePath = $Program
        WorkingDirectory = Split-Path -Parent $Program
        ArgumentList = $arguments
        NoNewWindow = $true
        Wait = $true
        PassThru = $true
        RedirectStandardOutput = Join-Path $out "$Name.stdout.txt"
        RedirectStandardError = Join-Path $out "$Name.stderr.txt"
    }
    # Windows PowerShell -Wait joins the process and all its descendants.
    $result.childrenJoined = $false
    $process = Start-Process @launch
    if (-not $process) { throw "No process completion evidence for $Name." }
    try {
        $code = $process.ExitCode
        if ($code -isnot [int]) { throw "No process exit code evidence for $Name." }
        $result.childrenJoined = $true
        if ($code -ne 0) { throw "$Name exited with $code." }
    } finally { $process.Dispose() }
}

function Assert-Complete([string]$Name) {
    $lines = @(Get-Content -LiteralPath (Join-Path $out "$Name.stdout.txt"))
    if (-not $lines.Count) { throw "$Name produced no evidence." }
    $record = $lines[-1] | ConvertFrom-Json
    if ($record.event -ne 'complete' -or $record.data.ok -ne $true) {
        throw "$Name did not report successful completion."
    }
}

function Read-ConsoleTopology([string]$Name) {
    Invoke-LoggedProbe $Name $probe (@('console-topology') + $pins)
    $records = @(Get-Content -LiteralPath (Join-Path $out "$Name.stdout.txt") | ConvertFrom-Json)
    if ($records.Count -ne 1 -or $records[0].event -ne 'console-topology' -or
        -not $records[0].data.active.paths.Count -or -not $records[0].data.saved.paths.Count) {
        throw 'Console topology evidence is incomplete.'
    }
    return $records[0].data
}

function Assert-Baseline([string]$After) {
    $observed = Read-ConsoleTopology "topology-$After"
    if (($observed | ConvertTo-Json -Depth 20 -Compress) -cne
        ($config.baselineTopology | ConvertTo-Json -Depth 20 -Compress)) {
        throw "The original active or saved topology is unverified after $After."
    }
}

function Invoke-Exercise {
    Assert-Baseline 'staging'
    Invoke-LoggedProbe 'discover' $probe (@('discover') + $pins)
    $events = @(Get-Content -LiteralPath (Join-Path $out 'discover.stdout.txt') | ConvertFrom-Json |
        Where-Object { $_.event -eq 'interface' })
    if ($events.Count -ne 1) { throw 'Discovery did not return exactly one Backstage interface.' }
    $device = $events[0].data
    $interfaceGuid = [guid]'75af3b33-656e-4d8b-b70a-2b58b93ebb38'
    $expectedPath = '\\?\ROOT#BACKSTAGEDISPLAY#0000#{' + $interfaceGuid.ToString('D') + '}'
    if ($device.instanceId -ine 'ROOT\BACKSTAGEDISPLAY\0000' -or
        [guid]$device.interfaceGuid -ne $interfaceGuid -or $device.devicePath -ine $expectedPath) {
        throw 'Discovery did not identify the exact trial devnode and control interface.'
    }
    $result.device = $device
    Invoke-LoggedProbe 'control-contract' $contract @($device.devicePath)
    Assert-Baseline 'control-contract'
    $pinnedInterface = $pins + @($device.devicePath, $device.instanceId, $device.interfaceGuid)
    $slot = 2
    foreach ($scale in '100', '200') {
        $name = "e2-$scale"
        Invoke-LoggedProbe $name $probe (@('e2') + $pinnedInterface + @([string]$slot, '1920', '1080', $scale))
        Assert-Complete $name
        Assert-Baseline $name
        $slot++
    }
    foreach ($scale in '100', '200') {
        $name = "production-e2-$scale"
        $privateHome = Join-Path $out "production-home-$scale"
        New-Item -Path $privateHome -ItemType Directory | Out-Null
        $slot = if ($scale -eq '100') { '1' } else { '4' }
        Invoke-LoggedProbe $name $probe (@('production-e2') + $pinnedInterface +
            @($slot, '1920', '1080', $scale, $privateHome))
        $records = @(Get-Content -LiteralPath (Join-Path $out "$name.stdout.txt") | ConvertFrom-Json)
        $restored = @($records | Where-Object { $_.event -eq 'production-cleanup' })
        if ($restored.Count -ne 1 -or -not $restored[0].data.allSlotsFree -or
            -not $restored[0].data.originalTopologyRestored -or
            -not $restored[0].data.originalSavedTopologyRestored -or $restored[0].data.releaseErrors.Count) {
            throw 'Production E2 did not verify slot and topology cleanup.'
        }
        Assert-Baseline $name
    }
}

try {
    New-Item -Path $out -ItemType Directory | Out-Null
    $probe = Join-Path $PSScriptRoot 'backstage-display-probe.exe'
    $contract = Join-Path $PSScriptRoot 'control-contract.exe'
    $pins = @($config.computer, $config.machineGuid, $config.mac)
    $verifiedInputs = [ordered]@{}
    foreach ($property in $config.inputs.PSObject.Properties) {
        $name = $property.Name
        $hash = (Get-FileHash -LiteralPath (Join-Path $PSScriptRoot $name)).Hash
        if ($hash -ine $property.Value) { throw "Console input failed verification: $name." }
        $verifiedInputs[$name] = $hash
    }
    $result.inputEvidence = [ordered]@{
        archiveSha256 = $config.archiveSha256; unsignedFiles = $verifiedInputs
        signedFiles = [ordered]@{}
    }
    if ($Phase -eq 'Exercise') {
        $signedPins = @{
            'BackstageDisplay.inf' = $verifiedInputs['BackstageDisplay.inf']
            'BackstageDisplay.dll' = $config.signedDllSha256
            'BackstageDisplay.cat' = $config.catalogSha256
        }
        foreach ($name in $signedPins.Keys) {
            $hash = (Get-FileHash -LiteralPath (Join-Path $config.signedPackage $name)).Hash
            if ($hash -ine $signedPins[$name]) { throw "Console package failed verification: $name." }
            $result.inputEvidence.signedFiles[$name] = $hash
        }
    }
    $nativeSource = Join-Path $PSScriptRoot 'IddSample.Native.cs'
    $result.childrenJoined = $false
    Add-Type -Path $nativeSource -ReferencedAssemblies 'System.dll', 'System.Drawing.dll', 'System.Windows.Forms.dll'
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Principal;

public static class ArmE2Token {
    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool GetTokenInformation(IntPtr token, int informationClass,
        IntPtr information, int length, out int needed);

    public static string Integrity() {
        using (var identity = WindowsIdentity.GetCurrent()) {
            int needed;
            GetTokenInformation(identity.Token, 25, IntPtr.Zero, 0, out needed);
            if (needed <= 0) throw new Win32Exception();
            IntPtr info = Marshal.AllocHGlobal(needed);
            try {
                if (!GetTokenInformation(identity.Token, 25, info, needed, out needed))
                    throw new Win32Exception();
                return new SecurityIdentifier(Marshal.ReadIntPtr(info)).Value;
            } finally { Marshal.FreeHGlobal(info); }
        }
    }
}
'@
    $result.childrenJoined = $true
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        $session = [Diagnostics.Process]::GetCurrentProcess().SessionId
        $integrity = [ArmE2Token]::Integrity()
        $result.session = $session
        $result.integrity = $integrity
        if ($identity.User.Value -ne $config.consoleSid -or $session -eq 0 -or
            $session -ne [BackstageE0.Native]::WTSGetActiveConsoleSessionId() -or
            $integrity -ne 'S-1-16-8192' -or
            [BackstageE0.Native]::InputDesktopName() -ne 'Default') {
            throw 'An unlocked active console with a medium-integrity user token is required.'
        }
    } finally { $identity.Dispose() }
    if (-not [BackstageE0.Native]::IsNativeArm64()) { throw 'Expected native ARM64 PowerShell.' }
    if ([BackstageE0.Native]::SetThreadDpiAwarenessContext([IntPtr](-4)) -eq [IntPtr]::Zero) {
        throw 'Cannot set per-monitor DPI awareness.'
    }

    if ($Phase -eq 'Exercise') { Invoke-Exercise }
    else { $result.topology = Read-ConsoleTopology 'topology' }
    $result.ok = $true
} catch {
    $result.error = $_.ToString()
} finally {
    $pending = Join-Path $config.output "$Phase.pending"
    $finished = Join-Path $config.output "$Phase.json"
    $result | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $pending -Encoding UTF8
    Move-Item -LiteralPath $pending -Destination $finished
}
# Reserve both joined codes for completed workers. Exceptions while publishing
# the atomic result and workers with unknown descendant state use other codes.
if (-not $result.childrenJoined) { exit 1 }
if ($result.ok) { exit 0x2E21 }
exit 0x2E22
