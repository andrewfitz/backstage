param(
    [ValidateSet('Preflight', 'Inspect', 'Cleanup')][string]$Operation,
    [ValidatePattern('^[0-9a-f]{1,16}$')][string]$HomeSuffix,
    [string]$SuiteHome,
    [string]$Executable
)

function Get-ExactTask($Folder, [string]$Name) {
    try {
        $Folder.GetTask($Name)
    } catch {
        $errorDetail = $_.Exception
        while ($null -ne $errorDetail) {
            if ($errorDetail.HResult -eq -2147024894) { return $null } # ERROR_FILE_NOT_FOUND
            $errorDetail = $errorDetail.InnerException
        }
        throw
    }
}

function Convert-ExecutablePath([string]$Path) {
    if ($Path.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) {
        return '\\' + $Path.Substring(8)
    }
    if ($Path.StartsWith('\\?\', [StringComparison]::OrdinalIgnoreCase)) {
        return $Path.Substring(4)
    }
    return $Path
}

function Invoke-SuiteTask($Folder, [string]$UserSid, [string]$Operation,
                         [string]$HomeSuffix, [string]$SuiteHome, [string]$Executable) {
    $name = "Backstage Daemon $UserSid $HomeSuffix"
    $task = Get-ExactTask $Folder $name
    if ($null -eq $task) { return 'absent' }
    if ($Operation -eq 'Preflight') {
        throw "The disposable Backstage home already has a scheduled task: \$name"
    }

    $definition = $task.Definition
    $principal = $definition.Principal
    $owner = [string]$principal.UserId
    if ($owner -notmatch '^S-\d(-\d+)+$') {
        $owner = [Security.Principal.NTAccount]::new($owner).Translate([Security.Principal.SecurityIdentifier]).Value
    }
    if ($task.Path -cne "\$name" -or $owner -cne $UserSid -or
        $principal.LogonType -ne 3 -or $principal.RunLevel -ne 0 -or
        $definition.Triggers.Count -ne 0 -or $definition.Actions.Count -ne 1) {
        throw "The scheduled task identity or definition changed: \$name"
    }
    $action = $definition.Actions.Item(1)
    $actualPath = Convert-ExecutablePath $action.Path
    $expectedPath = Convert-ExecutablePath $Executable
    $tail = $SuiteHome.Length - $SuiteHome.TrimEnd('\').Length
    $expectedArgs = '--scheduled --home "' + $SuiteHome + ('\' * $tail) + '"'
    if ($action.Type -ne 0 -or -not [string]::Equals($actualPath, $expectedPath, [StringComparison]::OrdinalIgnoreCase) -or
        $action.Arguments -cne $expectedArgs) {
        throw "The scheduled task action does not match the fixture's Backstage home and daemon: \$name"
    }
    if ($task.State -in 2, 4) { throw "The disposable Backstage task is active: \$name" }

    if ($Operation -eq 'Inspect') { return 'verified' }

    $Folder.DeleteTask($name, 0)
    if ($null -ne (Get-ExactTask $Folder $name)) { throw "The disposable Backstage task still exists: \$name" }
    return 'deleted'
}

if ($MyInvocation.InvocationName -ne '.') {
    $ErrorActionPreference = 'Stop'
    [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
    if (-not ($Operation -and $HomeSuffix -and $SuiteHome -and $Executable)) {
        throw 'A suite task operation needs the exact disposable home and daemon.'
    }
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        $service = New-Object -ComObject 'Schedule.Service'
        $service.Connect()
        Invoke-SuiteTask ($service.GetFolder('\')) $identity.User.Value $Operation $HomeSuffix $SuiteHome $Executable
    } finally {
        $identity.Dispose()
    }
}
