[CmdletBinding()]
param(
    [ValidateSet('Connect', 'EnableTemporarily')]
    [string]$Mode = 'EnableTemporarily',
    [Parameter(Mandatory)][string]$ExpectedComputerName,
    [Parameter(Mandatory)][string]$ExpectedMachineGuid,
    [Parameter(Mandatory)][string]$ExpectedMacAddress,
    [Parameter(Mandatory)][string]$ExpectedSupervisorSha256,
    [Parameter(Mandatory)][string]$ExpectedViewerSha256,
    [switch]$ExplicitDesktopSize,
    [switch]$UseInteractiveShellToken,
    [switch]$UseScheduledMediumWorker,
    [string]$ExpectedFrameFixtureSha256,
    [string]$ExpectedFrameRunnerSha256,
    [string]$VisibleFrameRegion,
    [switch]$UseCloakedFrameProof
)

$ErrorActionPreference = 'Stop'
$kit = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'BackstageTests\E0ChildSession'
$supervisor = Join-Path $kit 'ChildSessionProbe.exe'
$viewer = Join-Path $kit 'RdpNativeHost.exe'
$frameRequested = $ExpectedFrameFixtureSha256 -or $ExpectedFrameRunnerSha256 -or $VisibleFrameRegion -or $UseCloakedFrameProof
$trustedOwners = @('S-1-5-18', 'S-1-5-32-544', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
$modifyMask = [Security.AccessControl.FileSystemRights]'Write, Delete, DeleteSubdirectoriesAndFiles, ChangePermissions, TakeOwnership'

function Assert-ProtectedPath([string]$Path) {
    if ((Get-Item -LiteralPath $Path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'Protected kit paths cannot contain reparse points.'
    }
    $acl = Get-Acl -LiteralPath $Path
    $sidType = [Security.Principal.SecurityIdentifier]
    if ($acl.GetOwner($sidType).Value -notin $trustedOwners) { throw 'Protected kit ownership differs.' }
    foreach ($rule in $acl.GetAccessRules($true, $true, $sidType)) {
        if ($rule.AccessControlType -eq 'Allow' -and
            -not ($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -and
            ($rule.FileSystemRights -band $modifyMask) -and $rule.IdentityReference.Value -notin $trustedOwners) {
            throw 'An untrusted principal has write access to the protected kit.'
        }
    }
}

$supervisorLock = $viewerLock = $frameFixtureLock = $frameRunnerLock = $sha256 = $null
$stage = 'protected_kit_preflight'
$code = 1
try {
    if ($PSCommandPath -ine (Join-Path $kit 'Invoke-LinkedChildSessionProbe.ps1')) { throw 'Install the launcher in the protected kit.' }
    if ($UseScheduledMediumWorker -and ($UseInteractiveShellToken -or -not $ExplicitDesktopSize -or
        (-not $frameRequested -and $Mode -ne 'EnableTemporarily'))) {
        throw 'The scheduled diagnostic requires its explicit enable and 1024 x 768 options.'
    }
    if ($frameRequested -and ($Mode -ne 'Connect' -or -not $UseScheduledMediumWorker -or
        $ExpectedFrameFixtureSha256 -cnotmatch '\A[0-9a-fA-F]{64}\z' -or
        $ExpectedFrameRunnerSha256 -cnotmatch '\A[0-9a-fA-F]{64}\z' -or
        $VisibleFrameRegion -cnotmatch '\A[0-9]{1,5}(?:,[0-9]{1,5}){3}\z')) {
        throw 'Visible frame proof requires the scheduled fresh-sign-in Connect, both image hashes and an exact region.'
    }
    $account = [Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        $principal = [Security.Principal.WindowsPrincipal]::new($account)
        if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
            throw 'The supervisor requires an existing elevated console.'
        }
    } finally { $account.Dispose() }
    Assert-ProtectedPath (Split-Path (Split-Path $kit))
    Assert-ProtectedPath (Split-Path $kit)
    Assert-ProtectedPath $kit
    Assert-ProtectedPath $PSCommandPath
    Assert-ProtectedPath $supervisor
    Assert-ProtectedPath $viewer
    $expectedFiles = @('Invoke-LinkedChildSessionProbe.ps1', 'ChildSessionProbe.exe', 'RdpNativeHost.exe')
    if ($frameRequested) { $expectedFiles += 'E5ChildPaintFixture.exe', 'E5VisibleProof.exe' }
    foreach ($entry in Get-ChildItem -LiteralPath $kit -Force) {
        if ($entry.Name -in $expectedFiles -and -not $entry.PSIsContainer) { continue }
        if ($entry.Name -ieq 'Recovery' -and $entry.PSIsContainer) {
            Assert-ProtectedPath $entry.FullName
            if (-not (Get-ChildItem -LiteralPath $entry.FullName -Force)) { continue }
        }
        throw 'The protected kit contains unexpected entry or retained recovery.'
    }
    if ($ExpectedSupervisorSha256 -cnotmatch '\A[0-9a-fA-F]{64}\z' -or
        $ExpectedViewerSha256 -cnotmatch '\A[0-9a-fA-F]{64}\z') { throw 'Both external hashes are required.' }

    $stage = 'protected_kit_digest'
    $supervisorLock = [IO.File]::OpenRead($supervisor)
    $viewerLock = [IO.File]::OpenRead($viewer)
    $sha256 = [Security.Cryptography.SHA256]::Create()
    $supervisorHash = [BitConverter]::ToString($sha256.ComputeHash($supervisorLock)).Replace('-', '')
    $viewerHash = [BitConverter]::ToString($sha256.ComputeHash($viewerLock)).Replace('-', '')
    if ($supervisorHash -ine $ExpectedSupervisorSha256 -or $viewerHash -ine $ExpectedViewerSha256) {
        throw 'A protected executable differs from its external hash.'
    }
    if ($frameRequested) {
        $fixture = Join-Path $kit 'E5ChildPaintFixture.exe'
        $runner = Join-Path $kit 'E5VisibleProof.exe'
        Assert-ProtectedPath $fixture
        Assert-ProtectedPath $runner
        $frameFixtureLock = [IO.File]::OpenRead($fixture)
        $frameRunnerLock = [IO.File]::OpenRead($runner)
        $fixtureHash = [BitConverter]::ToString($sha256.ComputeHash($frameFixtureLock)).Replace('-', '')
        $runnerHash = [BitConverter]::ToString($sha256.ComputeHash($frameRunnerLock)).Replace('-', '')
        if ($fixtureHash -ine $ExpectedFrameFixtureSha256 -or $runnerHash -ine $ExpectedFrameRunnerSha256) {
            throw 'A protected frame proof executable differs from its external hash.'
        }
    }

    $stage = 'protected_supervisor_launch'
    $tokenOption = if ($UseScheduledMediumWorker) { '--native-host-scheduled' }
                   elseif ($UseInteractiveShellToken) { '--native-host-shell' }
                   else { '--native-host-limited' }
    $options = @("$tokenOption=$ExpectedSupervisorSha256,$ExpectedViewerSha256")
    if ($ExplicitDesktopSize) { $options += '--desktop-1024x768' }
    if ($frameRequested) {
        $proofOption = if ($UseCloakedFrameProof) { '--cloaked-frame-proof' } else { '--visible-frame-proof' }
        $options += "$proofOption=$ExpectedFrameFixtureSha256,$ExpectedFrameRunnerSha256,$VisibleFrameRegion"
    }
    Push-Location -LiteralPath $kit
    try {
        & $supervisor $Mode $ExpectedComputerName $ExpectedMachineGuid $ExpectedMacAddress @options
        $code = $LASTEXITCODE
    } finally { Pop-Location }
} catch {
    [ordered]@{event = 'error'; stage = $stage; hresult = ('0x{0:X8}' -f $_.Exception.HResult)} | ConvertTo-Json -Compress
} finally {
    if ($sha256) { $sha256.Dispose() }
    if ($frameRunnerLock) { $frameRunnerLock.Dispose() }
    if ($frameFixtureLock) { $frameFixtureLock.Dispose() }
    if ($viewerLock) { $viewerLock.Dispose() }
    if ($supervisorLock) { $supervisorLock.Dispose() }
}
exit $code
