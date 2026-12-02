#Requires -Version 5.1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$env:PSModulePath = Join-Path $PSHOME 'Modules'
$line = [Console]::ReadLine()
if (!$line -or $line.Length -gt 65536) { throw 'Invalid courier envelope.' }
$command = $line | ConvertFrom-Json
$actions = @('focus-sink', 'cross-baseline', 'return-origin', 'cross-guarded')
if ($command.run -cnotmatch '^Backstage-E2-[A-Za-z0-9_-]{1,70}$' -or
    $command.verb -cnotin @('request', 'receipt', 'final')) { throw 'Invalid courier scope.' }
$run = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) $command.run
$console = Join-Path $run 'console\E3Cursor'
$reportPath = Join-Path $run 'protected\result.json'

function Read-Evidence([string]$Path, [int]$Maximum) {
    if (![IO.File]::Exists($Path)) { return $null }
    for ($dir = [IO.FileInfo]::new($Path).Directory; $dir; $dir = $dir.Parent) {
        if (!$dir.Exists -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw 'An evidence ancestor redirects.'
        }
    }
    try { $file = Get-Item -LiteralPath $Path -Force }
    catch [System.Management.Automation.ItemNotFoundException] { return $null }
    if ($file.Length -gt $Maximum -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Unexpected evidence file.'
    }
    try { $stream = [IO.File]::Open($Path, 'Open', 'Read', 'ReadWrite,Delete') }
    catch {
        if ($_.Exception.InnerException -is [IO.FileNotFoundException] -or
            $_.Exception.InnerException -is [IO.DirectoryNotFoundException]) { return $null }
        throw
    }
    try {
        if ($stream.Length -gt $Maximum) { throw 'Evidence grew beyond its bound.' }
        return [Convert]::ToBase64String([IO.BinaryReader]::new($stream).ReadBytes([int]$stream.Length))
    } finally { $stream.Dispose() }
}

function Decode-Report([string]$Encoded) {
    if (!$Encoded) { return $null }
    $json = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($Encoded)).TrimStart([char]0xFEFF)
    return ($json | ConvertFrom-Json)
}

function Read-Report { Decode-Report (Read-Evidence $reportPath 1048576) }

function Assert-Live($Report) {
    if (!$Report -or $Report.phase -cne 'exercise' -or $Report.exercise -cne 'E3Cursor' -or
        $Report.runId -cnotmatch '^[0-9a-f]{32}$' -or
        $Report.e3ArchiveSha256 -cne 'e02cb456462858d90c893ea0bd2c2745a331f56504f6d6c05d789dbe463c75b0' -or
        $Report.archiveSha256 -ine '8c2a567149dd7ba2915bd7608e090802df9212f1b4fcedd8ce415b3b5f36006e') {
        throw 'The exact protected E3 installer is not exercising.'
    }
    $taskName = "Backstage ARM E2 $($Report.runId)-Exercise"
    if ($Report.plannedTasks -cnotcontains $taskName) { throw 'Unexpected protected task plan.' }
    $task = Get-ScheduledTask -TaskName $taskName -TaskPath '\'
    $worker = "$run.inputs\Run-ArmE2Console.ps1"
    $config = "$run\inputs\config.json"
    $exe = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    if ($task.State -ne 'Running' -or @($task.Actions).Count -ne 1 -or
        $task.Actions[0].Execute -ine $exe -or $task.Principal.LogonType -ne 'Interactive' -or
        $task.Principal.RunLevel -ne 'Limited' -or
        !$task.Actions[0].Arguments.Contains('"' + $worker + '"') -or
        !$task.Actions[0].Arguments.Contains('"' + $config + '"') -or
        !$task.Actions[0].Arguments.EndsWith(' -Phase Exercise')) {
        throw 'The exact protected limited task is not running.'
    }
}

function Reply($Object) { [Console]::WriteLine(($Object | ConvertTo-Json -Compress -Depth 12)) }
$clock = [Diagnostics.Stopwatch]::StartNew()
if ($command.verb -ceq 'final') {
    do {
        $encodedReport = Read-Evidence $reportPath 1048576
        $report = Decode-Report $encodedReport
        if ($report -and $report.phase -cin @('complete','recovery-required')) {
            $receipts = @{}
            foreach ($action in $actions) {
                $receipts[$action] = Read-Evidence (Join-Path $console "$action.receipt.json") 16384
            }
            Reply @{ state='final'; report=$encodedReport;
                runner=(Read-Evidence (Join-Path $console 'result.json') 65536); receipts=$receipts }
            exit 0
        }
        Start-Sleep -Milliseconds 200
    } while ($clock.Elapsed.TotalSeconds -lt 12)
    Reply @{ state='pending' }
    exit 0
}
if ($command.action -cnotin $actions) { throw 'Unknown courier action.' }
$requestPath = Join-Path $console "$($command.action).request.json"
$receiptPath = Join-Path $console "$($command.action).receipt.json"
if ($command.verb -ceq 'request') {
    do {
        $request = Read-Evidence $requestPath 16384
        if ($request) {
            $report = Read-Report
            Assert-Live $report
            Reply @{ state='request'; request=$request; installerRun=$report.runId;
                control=(Read-Evidence (Join-Path $console 'control.jsonl') 131072) }
            exit 0
        }
        if ($command.action -cne 'focus-sink') {
            $control = Read-Evidence (Join-Path $console 'control.jsonl') 131072
            $stderr = Read-Evidence (Join-Path $console 'control.stderr.txt') 65536
            if ($control -and $stderr) {
                $text = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($control))
                if ($text -cmatch '(?m)^\{[^\r\n]*"event":"production-cleanup"[^\r\n]*\}\r?$') {
                    Reply @{ state='controller-stopped'; control=$control; stderr=$stderr }
                    exit 0
                }
            }
        }
        $report = Read-Report
        if ($report -and $report.phase -cin @('complete','recovery-required')) {
            Reply @{ state='finished' }
            exit 0
        }
        Start-Sleep -Milliseconds 200
    } while ($clock.Elapsed.TotalSeconds -lt 12)
    Reply @{ state='pending' }
    exit 0
}

$report = Read-Report
Assert-Live $report
if ($report.runId -cne $command.installerRun -or
    (Read-Evidence $requestPath 16384) -cne $command.request -or
    $command.expiresUnixNs -isnot [long] -or
    [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() -ge [Math]::Floor($command.expiresUnixNs / 1000000)) {
    throw 'The grant is expired or its exact native request changed.'
}
$bytes = [Convert]::FromBase64String($command.receipt)
if (!$bytes.Length -or $bytes.Length -gt 16384 -or [IO.File]::Exists($receiptPath)) {
    throw 'Invalid or repeated courier receipt.'
}
$pending = "$receiptPath.courier.pending"
$output = [IO.File]::Open($pending, 'CreateNew', 'Write', 'None')
try { $output.Write($bytes, 0, $bytes.Length); $output.Flush($true) }
finally { $output.Dispose() }
[IO.File]::Move($pending, $receiptPath)
Reply @{ state='delivered'; receipt=(Read-Evidence $receiptPath 16384) }
