param(
    [Parameter(Mandatory)][int]$CallerPid,
    [string]$Executable,
    [string]$SuiteHome
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;

public static class StartupObservation {
    [DllImport("kernel32.dll")] public static extern uint WTSGetActiveConsoleSessionId();
    [DllImport("kernel32.dll", SetLastError=true)] static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool GetProcessTimes(IntPtr process, out long created, out long exited, out long kernel, out long user);
    [DllImport("advapi32.dll", SetLastError=true)] static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
    [DllImport("advapi32.dll", SetLastError=true)] static extern bool GetTokenInformation(IntPtr token, int kind, IntPtr data, int size, out int actual);
    [DllImport("advapi32.dll")] static extern IntPtr GetSidSubAuthorityCount(IntPtr sid);
    [DllImport("advapi32.dll")] static extern IntPtr GetSidSubAuthority(IntPtr sid, uint index);
    [DllImport("shell32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern IntPtr CommandLineToArgvW(string command, out int count);
    [DllImport("kernel32.dll")] static extern IntPtr LocalFree(IntPtr memory);
    [DllImport("user32.dll", SetLastError=true)] static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
    [DllImport("user32.dll", SetLastError=true)] static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool GetUserObjectInformation(IntPtr obj, int index, StringBuilder value, int size, out int needed);

    public static string InputDesktop() {
        IntPtr desktop = OpenInputDesktop(0, false, 0x0001); // DESKTOP_READOBJECTS
        if (desktop == IntPtr.Zero) throw new Win32Exception();
        try {
            StringBuilder name = new StringBuilder(256);
            int needed;
            if (!GetUserObjectInformation(desktop, 2, name, name.Capacity * 2, out needed)) {
                throw new Win32Exception();
            }
            return name.ToString();
        } finally { CloseDesktop(desktop); }
    }

    public sealed class Facts {
        public int pid, session, integrity;
        public long birth;
        public bool elevated;
        public string user;
    }

    static IntPtr TokenInfo(IntPtr token, int kind) {
        int length;
        GetTokenInformation(token, kind, IntPtr.Zero, 0, out length);
        if (length <= 0) throw new Win32Exception();
        IntPtr buffer = Marshal.AllocHGlobal(length);
        if (GetTokenInformation(token, kind, buffer, length, out length)) return buffer;
        int error = Marshal.GetLastWin32Error();
        Marshal.FreeHGlobal(buffer);
        throw new Win32Exception(error);
    }

    static int TokenNumber(IntPtr token, int kind) {
        IntPtr buffer = TokenInfo(token, kind);
        try { return Marshal.ReadInt32(buffer); }
        finally { Marshal.FreeHGlobal(buffer); }
    }

    public static Facts Inspect(int pid) {
        IntPtr process = OpenProcess(0x1000, false, pid);
        if (process == IntPtr.Zero) throw new Win32Exception();
        try {
            long created, exited, kernel, userTime;
            if (!GetProcessTimes(process, out created, out exited, out kernel, out userTime)) {
                throw new Win32Exception();
            }
            IntPtr token;
            if (!OpenProcessToken(process, 8, out token)) throw new Win32Exception();
            try {
                IntPtr user = TokenInfo(token, 1);
                IntPtr label = IntPtr.Zero;
                try {
                    label = TokenInfo(token, 25);
                    IntPtr sid = Marshal.ReadIntPtr(label);
                    uint last = (uint)(Marshal.ReadByte(GetSidSubAuthorityCount(sid)) - 1);
                    return new Facts {
                        pid = pid, birth = created, session = TokenNumber(token, 12),
                        elevated = TokenNumber(token, 20) != 0,
                        integrity = Marshal.ReadInt32(GetSidSubAuthority(sid, last)),
                        user = new SecurityIdentifier(Marshal.ReadIntPtr(user)).Value
                    };
                } finally {
                    Marshal.FreeHGlobal(user);
                    if (label != IntPtr.Zero) Marshal.FreeHGlobal(label);
                }
            } finally { CloseHandle(token); }
        } finally { CloseHandle(process); }
    }

    public static bool HasHome(string command, string home) {
        int count;
        IntPtr argv = CommandLineToArgvW(command, out count);
        if (argv == IntPtr.Zero) throw new Win32Exception();
        try {
            for (int i = 1; i + 1 < count; i++) {
                string flag = Marshal.PtrToStringUni(Marshal.ReadIntPtr(argv, i * IntPtr.Size));
                string arg = Marshal.PtrToStringUni(Marshal.ReadIntPtr(argv, (i + 1) * IntPtr.Size));
                if (flag == "--home" && String.Equals(arg, home, StringComparison.OrdinalIgnoreCase)) return true;
            }
            return false;
        } finally { LocalFree(argv); }
    }
}
'@

$call = [StartupObservation]::Inspect($CallerPid)
$daemons = @()
if ($Executable -and $SuiteHome) {
    foreach ($process in Get-CimInstance Win32_Process -Filter "Name = 'backstage-tray.exe'") {
        if ($process.ExecutablePath -ieq $Executable -and $process.CommandLine -and
            [StartupObservation]::HasHome($process.CommandLine, $SuiteHome)) {
            $daemons += [StartupObservation]::Inspect([int]$process.ProcessId)
        }
    }
}

# Independently query the process session without interacting with any window.
$callerProcess = Get-Process -Id $CallerPid
[ordered]@{
    caller = $call
    consoleSession = [StartupObservation]::WTSGetActiveConsoleSessionId()
    callerProcessSession = $callerProcess.SessionId
    inputDesktop = [StartupObservation]::InputDesktop()
    daemons = $daemons
} | ConvertTo-Json -Depth 5 -Compress
