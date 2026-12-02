#Requires -Version 5.1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Exercise the actual native launcher with an inert PowerShell child.
$tokens = $null
$errors = $null
$runner = Join-Path $PSScriptRoot 'Invoke-ArmE2.ps1'
$ast = [System.Management.Automation.Language.Parser]::ParseFile($runner, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
$definition = $ast.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Invoke-LoggedNative'
}, $false)
if (-not $definition) { throw 'The native launcher is absent.' }
. ([scriptblock]::Create($definition.Extent.Text))

function Save-Report {
    $entry = $report.native[$scenario.name]
    $samples.Add([pscustomobject]@{
        state = $report.nativeProcessExit; pid = $entry.pid; code = $entry.exitCode; drained = $entry.logsDrained
    })
}

$protected = Join-Path ([IO.Path]::GetTempPath()) ('backstage-e2-native-' + [guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($protected) | Out-Null
$child = Join-Path $protected 'fixture child.ps1'
try {
    [IO.File]::WriteAllText($child, @'
param([string]$Kind, [string]$Tag)
if ($Kind -eq 'timeout') {
    [Console]::Out.WriteLine('child active')
    [Console]::Out.Flush()
    [Threading.Thread]::Sleep(30000)
}
[Console]::Out.Write($Tag + ('o' * 100000))
[Console]::Error.Write('e' * 100000)
if ($Kind -eq 'failure') { exit 17 }
exit 0
'@)
    $program = (Get-Process -Id $PID).Path
    $tag = 'argument with spaces\'
    foreach ($scenario in @(
        @{ name = 'success'; limit = 15; code = 0; timeout = $false },
        @{ name = 'failure'; limit = 15; code = 17; timeout = $false },
        @{ name = 'timeout'; limit = 2; code = $null; timeout = $true }
    )) {
        $TaskWaitSeconds = $scenario.limit
        $report = @{ phase = 'fixture'; native = @{}; nativeProcessExit = 'not-started' }
        $samples = [Collections.Generic.List[object]]::new()
        $message = $null
        try {
            Invoke-LoggedNative $scenario.name $program @('-NoProfile', '-NonInteractive', '-File', $child, $scenario.name, $tag)
        } catch { $message = $_.Exception.Message }
        $entry = $report.native[$scenario.name]
        if ($samples[0].state -ne 'unverified' -or $null -ne $samples[0].pid -or
            $samples[-1].state -ne 'verified' -or $samples[-1].pid -le 0 -or
            $samples[-1].code -isnot [int] -or -not $samples[-1].drained -or $entry.timedOut -ne $scenario.timeout) {
            throw "The $($scenario.name) case did not persist launch and terminal evidence. $message"
        }
        if ($scenario.timeout) {
            if ($message -notlike '*exceeded its deadline*') { throw "Timeout did not fail: $message" }
            continue
        }
        if ($entry.exitCode -ne $scenario.code -or ($scenario.code -eq 0 -and $message) -or
            ($scenario.code -ne 0 -and $message -notlike "*exited with $($scenario.code)*")) {
            throw "Incorrect native exit handling for $($scenario.name): $message"
        }
        $stdout = [IO.File]::ReadAllText((Join-Path $protected "$($scenario.name).stdout.txt"))
        $stderr = [IO.File]::ReadAllText((Join-Path $protected "$($scenario.name).stderr.txt"))
        if ($stdout -cne ($tag + ('o' * 100000)) -or $stderr -cne ('e' * 100000)) {
            throw "The native launcher lost log bytes or changed a quoted argument in $($scenario.name)."
        }
    }
} finally {
    foreach ($file in [IO.Directory]::EnumerateFiles($protected)) { [IO.File]::Delete($file) }
    [IO.Directory]::Delete($protected)
}
Write-Output 'ARM E2 retains native exit codes, drains both logs and fails bounded timeouts.'
