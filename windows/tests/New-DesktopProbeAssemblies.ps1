[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OutputDirectory,
    [ValidateRange(5, 900)][int]$CompileTimeoutSeconds = 120
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT' -or $env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -or $env:PROCESSOR_ARCHITEW6432) {
    throw 'Prepare the assemblies from a native AMD64 Windows process.'
}
. (Join-Path $PSScriptRoot '..\scripts\WindowsTestContext.ps1')
$framework = Join-Path $env:SystemRoot 'Microsoft.NET\Framework64\v4.0.30319'
$compiler = Join-Path $framework 'csc.exe'
$compilerHash = (Get-FileHash -LiteralPath $compiler -Algorithm SHA256).Hash.ToLowerInvariant()
$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
if (Test-Path -LiteralPath $output) { throw 'Choose a new output directory.' }
[void](New-Item -Path $output -ItemType Directory)

function Write-Report($Path, $Data) {
    [IO.File]::WriteAllText($Path, ($Data | ConvertTo-Json -Depth 6) + [Environment]::NewLine,
        [Text.UTF8Encoding]::new($false))
}

function Compile-Assembly([string]$Name, [string]$Source, [string[]]$References) {
    $sourcePath = (Resolve-Path -LiteralPath $Source).Path
    $sourceHash = (Get-FileHash -LiteralPath $sourcePath -Algorithm SHA256).Hash.ToLowerInvariant()
    $dll = Join-Path $output "$Name.dll"
    $arguments = @('/nologo', '/noconfig', '/target:library', '/platform:x64', '/optimize+',
        ('/out:"{0}"' -f $dll), ('"{0}"' -f $sourcePath))
    foreach ($reference in $References) {
        $arguments += '/reference:"{0}"' -f (Join-Path $framework $reference)
    }

    $info = [Diagnostics.ProcessStartInfo]::new($compiler, ($arguments -join ' '))
    $info.WorkingDirectory = $framework
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $process = [Diagnostics.Process]::Start($info)
    try {
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        $receipt = [ordered]@{
            compiler = $compiler; compilerSha256 = $compilerHash; pid = $process.Id
            sourceSha256 = $sourceHash; timeoutSeconds = $CompileTimeoutSeconds
        }
        Write-Report (Join-Path $output "$Name.start.json") $receipt
        $receipt.timedOut = -not $process.WaitForExit($CompileTimeoutSeconds * 1000)
        if ($receipt.timedOut) {
            try { $process.Kill() } catch { if (-not $process.HasExited) { throw } }
            if (-not $process.WaitForExit(10000)) { throw "Compiler $($process.Id) did not exit." }
        }
        $receipt.exitCode = $process.ExitCode
        $receipt.outputComplete = [Threading.Tasks.Task]::WaitAll([Threading.Tasks.Task[]]@($stdout, $stderr), 10000)
        if ($receipt.outputComplete) {
            [IO.File]::WriteAllText((Join-Path $output "$Name.stdout.txt"), $stdout.Result)
            [IO.File]::WriteAllText((Join-Path $output "$Name.stderr.txt"), $stderr.Result)
        }
        Write-Report (Join-Path $output "$Name.exit.json") $receipt
        if ($receipt.timedOut -or $receipt.exitCode -ne 0 -or -not $receipt.outputComplete) {
            throw "$Name compilation did not pass. See compiler receipts in $output."
        }
    } finally {
        try {
            if (-not $process.HasExited) {
                $process.Kill()
                if (-not $process.WaitForExit(10000)) { throw "Compiler $($process.Id) did not exit." }
            }
        } finally { $process.Dispose() }
    }
    Assert-BackstageTestImage -Path $dll -Machine 0x8664 -Dll
    if ((Get-FileHash -LiteralPath $sourcePath -Algorithm SHA256).Hash -ine $sourceHash) {
        throw "Source changed while compiling $Name."
    }
    [ordered]@{ sha256 = (Get-FileHash -LiteralPath $dll -Algorithm SHA256).Hash.ToLowerInvariant()
        sourceSha256 = $sourceHash }
}

$native = Compile-Assembly 'DesktopProbe.Native' (Join-Path $PSScriptRoot 'DesktopProbe.Native.cs') @('System.dll', 'System.Drawing.dll')
$fixture = Compile-Assembly 'PhaseZeroFixture' (Join-Path $PSScriptRoot '..\fixtures\winforms\PhaseZeroFixture.cs') @('System.dll', 'System.Drawing.dll', 'System.Windows.Forms.dll')
$manifest = Join-Path $output 'manifest.json'
Write-Report $manifest ([ordered]@{ schema = 1; architecture = 'x64'; native = $native; fixture = $fixture })
[ordered]@{ outputDirectory = $output; manifestSha256 = (Get-FileHash -LiteralPath $manifest -Algorithm SHA256).Hash.ToLowerInvariant() } |
    ConvertTo-Json
