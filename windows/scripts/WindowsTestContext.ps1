function Get-BackstageTestTarget {
    param([ValidateSet('x64', 'ARM64')][string]$Architecture)
    if ($Architecture -eq 'ARM64') {
        return @{ Architecture = 'ARM64'; Rust = 'aarch64-pc-windows-msvc'; Machine = 0xAA64 }
    }
    return @{ Architecture = 'x64'; Rust = 'x86_64-pc-windows-msvc'; Machine = 0x8664 }
}

function Initialize-BackstageTestProcess {
    if ('BackstageBuildTestToken' -as [type]) { return }
    Add-Type -TypeDefinition @'
using Microsoft.Win32.SafeHandles;
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;

public static class BackstageBuildTestToken
{
    [DllImport("kernel32.dll")]
    private static extern IntPtr GetCurrentProcess();

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool IsWow64Process2(IntPtr process, out ushort processMachine, out ushort nativeMachine);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool OpenProcessToken(IntPtr process, uint access, out SafeAccessTokenHandle token);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool GetTokenInformation(SafeAccessTokenHandle token, int informationClass,
        out uint elevation, uint bufferLength, out uint returnedLength);

    public static bool IsElevated()
    {
        const uint tokenQuery = 0x8;
        const int tokenElevation = 20;
        SafeAccessTokenHandle token;
        if (!OpenProcessToken(GetCurrentProcess(), tokenQuery, out token))
            throw new Win32Exception(Marshal.GetLastWin32Error());
        using (token)
        {
            uint elevation, returnedLength;
            if (!GetTokenInformation(token, tokenElevation, out elevation, sizeof(uint), out returnedLength))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            return elevation != 0;
        }
    }

    public static ushort NativeMachine()
    {
        ushort processMachine, nativeMachine;
        if (!IsWow64Process2(GetCurrentProcess(), out processMachine, out nativeMachine))
            throw new Win32Exception(Marshal.GetLastWin32Error());
        return nativeMachine;
    }
}
'@
}

function Test-ElevatedSession {
    Initialize-BackstageTestProcess
    return [BackstageBuildTestToken]::IsElevated()
}

function Get-NativeTestMachine {
    Initialize-BackstageTestProcess
    return [BackstageBuildTestToken]::NativeMachine()
}

function Assert-BackstageTestImage {
    param([string]$Path, [uint16]$Machine, [switch]$Dll)

    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        if ($reader.BaseStream.Length -lt 64 -or $reader.ReadUInt16() -ne 0x5A4D) {
            throw "Missing DOS header in $Path."
        }
        $reader.BaseStream.Position = 0x3C
        $pe = $reader.ReadUInt32()
        if ($pe -lt 64 -or $pe -gt ($reader.BaseStream.Length - 26)) { throw "Invalid PE header offset in $Path." }
        $reader.BaseStream.Position = $pe
        if ($reader.ReadUInt32() -ne 0x4550) { throw "Missing PE header in $Path." }
        $actual = $reader.ReadUInt16()
        if ($actual -ne $Machine) { throw ('{0} has PE machine 0x{1:X4}; expected 0x{2:X4}.' -f $Path, $actual, $Machine) }
        $reader.BaseStream.Position = $pe + 22
        $characteristics = $reader.ReadUInt16()
        if ($reader.ReadUInt16() -ne 0x20B -or -not ($characteristics -band 0x0002) -or
            (($characteristics -band 0x2000) -ne 0) -ne $Dll.IsPresent) {
            throw "Unexpected executable image type in $Path."
        }
    } finally { $reader.Dispose() }
}
