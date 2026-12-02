$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)

$machine = [Microsoft.Win32.RegistryKey]::OpenBaseKey(
    [Microsoft.Win32.RegistryHive]::LocalMachine, [Microsoft.Win32.RegistryView]::Registry64)
try {
    $key = $machine.OpenSubKey('SOFTWARE\Microsoft\Cryptography')
    if ($null -eq $key) { throw 'MachineGuid registry key is missing.' }
    try {
        $guid = [guid]$key.GetValue('MachineGuid')
    } finally {
        $key.Dispose()
    }
} finally {
    $machine.Dispose()
}

$macs = @(Get-CimInstance -ClassName Win32_NetworkAdapter | ForEach-Object {
    if ($_.MACAddress) { [string]$_.MACAddress }
})
[ordered]@{ name = [Environment]::MachineName; guid = $guid.ToString(); macs = $macs } | ConvertTo-Json -Compress
