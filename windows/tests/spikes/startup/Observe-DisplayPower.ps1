[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^S-1-5-21-(\d+-){3}\d+$')][string]$ConsoleUserSid,
    [Parameter(Mandatory)][string]$ExpectedComputerName,
    [Parameter(Mandatory)][guid]$ExpectedMachineGuid,
    [Parameter(Mandatory)][ValidatePattern('^(?:[0-9A-Fa-f]{2}[:-]){5}[0-9A-Fa-f]{2}$')]
    [string]$ExpectedMacAddress,
    [switch]$WakeOnce
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$suites = Join-Path (Split-Path (Split-Path $PSScriptRoot)) 'suites'
$guest = & (Join-Path $suites 'GuestIdentity.ps1') | ConvertFrom-Json
$expectedMac = $ExpectedMacAddress -replace '[:-]'
if ($guest.name -ine $ExpectedComputerName -or [guid]$guest.guid -ne $ExpectedMachineGuid -or
    @($guest.macs | Where-Object { ($_ -replace '[:-]') -ieq $expectedMac }).Count -ne 1) {
    throw 'The live guest does not match its provisioned identity.'
}
$native = & (Join-Path $PSScriptRoot 'Observe-Startup.ps1') -CallerPid $PID | ConvertFrom-Json
if ($native.caller.user -cne $ConsoleUserSid -or $native.caller.elevated -ne $false -or
    $native.caller.integrity -ne 0x2000 -or $native.consoleSession -eq 0 -or
    $native.consoleSession -eq [uint32]::MaxValue -or
    $native.consoleSession -ne $native.caller.session -or
    $native.consoleSession -ne $native.callerProcessSession -or $native.inputDesktop -cne 'Default') {
    throw 'The power probe requires the pinned medium-integrity console user on Default.'
}

Add-Type -ReferencedAssemblies 'System.dll', 'System.Drawing.dll', 'System.Windows.Forms.dll' -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Forms;

public sealed class BackstageStartupPowerWindow : NativeWindow
{
    const int WM_POWERBROADCAST = 0x0218;
    const int PBT_POWERSETTINGCHANGE = 0x8013;
    const uint ES_DISPLAY_REQUIRED = 0x00000002;
    static readonly Guid ConsoleDisplay = new Guid("6fe69556-704a-47a0-8f24-c28d936fda47");
    static readonly Guid SessionDisplay = new Guid("2b84c20e-ad23-4ddf-93db-05ffbd7efca5");
    readonly List<Notice> events = new List<Notice>();

    [DllImport("user32.dll", SetLastError=true)]
    static extern IntPtr RegisterPowerSettingNotification(IntPtr recipient, ref Guid setting, uint flags);
    [DllImport("user32.dll", SetLastError=true)]
    static extern bool UnregisterPowerSettingNotification(IntPtr notification);
    [DllImport("kernel32.dll")]
    static extern uint SetThreadExecutionState(uint flags);
    [DllImport("kernel32.dll")]
    static extern ulong GetTickCount64();
    [DllImport("kernel32.dll")]
    static extern uint WTSGetActiveConsoleSessionId();
    [DllImport("kernel32.dll")]
    static extern uint GetCurrentProcessId();
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool ProcessIdToSessionId(uint pid, out uint session);
    [DllImport("user32.dll", SetLastError=true)]
    static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
    [DllImport("user32.dll", SetLastError=true)]
    static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool GetUserObjectInformation(IntPtr obj, int index, StringBuilder value, int size, out int needed);

    public sealed class Notice
    {
        public string setting;
        public int dataLength;
        public uint? value;
        public ulong tickMs;
    }

    public sealed class Result
    {
        public bool consoleRegistered;
        public bool sessionRegistered;
        public int consoleRegistrationError;
        public int sessionRegistrationError;
        public ulong beganTickMs;
        public ulong baselineEndTickMs;
        public ulong? wakeTickMs;
        public uint? previousExecutionState;
        public string wakeOmitted;
        public ulong endedTickMs;
        public Notice[] notices;
        public bool tooManyNotices;
    }

    bool traceOverflow;

    protected override void WndProc(ref Message message)
    {
        if (message.Msg == WM_POWERBROADCAST &&
            message.WParam.ToInt64() == PBT_POWERSETTINGCHANGE && message.LParam != IntPtr.Zero)
        {
            Guid id = (Guid)Marshal.PtrToStructure(message.LParam, typeof(Guid));
            if (id == ConsoleDisplay || id == SessionDisplay)
            {
                int length = Marshal.ReadInt32(message.LParam, 16);
                if (events.Count < 256)
                {
                    events.Add(new Notice {
                        setting = id == ConsoleDisplay ? "console" : "session",
                        dataLength = length,
                        tickMs = GetTickCount64(),
                        value = length == 4 ? (uint?)unchecked((uint)Marshal.ReadInt32(message.LParam, 20)) : null
                    });
                }
                else traceOverflow = true;
                message.Result = new IntPtr(1);
                return;
            }
        }
        base.WndProc(ref message);
    }

    static bool InExactConsole(uint expected)
    {
        uint current;
        if (!ProcessIdToSessionId(GetCurrentProcessId(), out current) ||
            current != expected || WTSGetActiveConsoleSessionId() != expected)
            return false;
        IntPtr desktop = OpenInputDesktop(0, false, 1); // DESKTOP_READOBJECTS
        if (desktop == IntPtr.Zero) return false;
        try
        {
            var name = new StringBuilder(256);
            int needed;
            return GetUserObjectInformation(desktop, 2, name, name.Capacity * 2, out needed) &&
                   name.ToString() == "Default" && WTSGetActiveConsoleSessionId() == expected;
        }
        finally { CloseDesktop(desktop); }
    }

    static void Observe(int milliseconds)
    {
        var clock = Stopwatch.StartNew();
        while (clock.ElapsedMilliseconds < milliseconds)
        {
            Application.DoEvents();
            Thread.Sleep(15);
        }
        Application.DoEvents();
    }

    public static Result Run(uint expectedSession, bool wake)
    {
        if (!InExactConsole(expectedSession)) throw new InvalidOperationException("The console changed before observation.");
        var listener = new BackstageStartupPowerWindow();
        listener.CreateHandle(new CreateParams {
            Caption = "Backstage test power observation",
            Style = unchecked((int)0x80000000), // WS_POPUP, hidden
            ExStyle = 0x08000080 // WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
        });
        var result = new Result { beganTickMs = GetTickCount64() };
        IntPtr console = IntPtr.Zero, session = IntPtr.Zero;
        try
        {
            Guid consoleId = ConsoleDisplay, sessionId = SessionDisplay;
            console = RegisterPowerSettingNotification(listener.Handle, ref consoleId, 0);
            result.consoleRegistered = console != IntPtr.Zero;
            if (!result.consoleRegistered) result.consoleRegistrationError = Marshal.GetLastWin32Error();
            session = RegisterPowerSettingNotification(listener.Handle, ref sessionId, 0);
            result.sessionRegistered = session != IntPtr.Zero;
            if (!result.sessionRegistered) result.sessionRegistrationError = Marshal.GetLastWin32Error();
            Observe(1250);
            result.baselineEndTickMs = GetTickCount64();
            if (wake)
            {
                if (console == IntPtr.Zero || session == IntPtr.Zero)
                    result.wakeOmitted = "Both notification registrations are required for the wake comparison.";
                else if (!InExactConsole(expectedSession))
                    result.wakeOmitted = "The exact interactive console is no longer available.";
                else
                {
                    result.wakeTickMs = GetTickCount64();
                    result.previousExecutionState = SetThreadExecutionState(ES_DISPLAY_REQUIRED);
                }
            }
            Observe(2500);
            result.endedTickMs = GetTickCount64();
            result.notices = listener.events.ToArray();
            result.tooManyNotices = listener.traceOverflow;
            return result;
        }
        finally
        {
            if (session != IntPtr.Zero) UnregisterPowerSettingNotification(session);
            if (console != IntPtr.Zero) UnregisterPowerSettingNotification(console);
            listener.DestroyHandle();
        }
    }
}
'@

$observation = [BackstageStartupPowerWindow]::Run([uint32]$native.consoleSession, $WakeOnce.IsPresent)
[ordered]@{
    caller = $native.caller
    consoleSession = $native.consoleSession
    inputDesktop = $native.inputDesktop
    oneShotRequested = $WakeOnce.IsPresent
    power = $observation
} | ConvertTo-Json -Depth 6
