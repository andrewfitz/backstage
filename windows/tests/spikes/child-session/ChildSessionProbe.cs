using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Forms;

internal static class ChildSessionProbe
{
    private const uint NoSession = uint.MaxValue;
    private const int ErrorNotFound = 1168;
    private const string ChildIdFile = "owned-child.txt";
    private const string WorkerLogFile = "viewer.jsonl";
    private const int WtsActive = 0;
    private const int WtsListen = 6;
    private const int WtsSessionInfoClass = 24;
    private const short RdpConnected = 1;
    private static TextWriter log = Console.Out;

    [STAThread]
    public static int Main(string[] args)
    {
        Thread.CurrentThread.CurrentCulture = CultureInfo.InvariantCulture;
        if (args.Length != 1)
            return Fail("invalid_arguments", null);

        try
        {
            Environment.CurrentDirectory = Path.GetDirectoryName(Assembly.GetExecutingAssembly().Location);
            if (args[0] == "--viewer")
            {
                using (var viewerLog = new StreamWriter(WorkerLogFile) { AutoFlush = true })
                {
                    log = viewerLog;
                    try { return RunViewer(); }
                    finally { log = Console.Out; }
                }
            }

            if (args[0] != "Inspect" && args[0] != "Connect" && args[0] != "EnableTemporarily")
                return Fail("invalid_arguments", null);

            // All instances of this probe share the lock, including launches from a task.
            using (var gate = new Mutex(false, @"Global\Backstage.E0.ChildSessionProbe"))
            {
                try
                {
                    if (!gate.WaitOne(0))
                        return Fail("probe_already_running", null);
                }
                catch (AbandonedMutexException)
                {
                    gate.ReleaseMutex();
                    return Fail("previous_probe_interrupted", null);
                }

                try { return RunProbe(args[0]); }
                finally { gate.ReleaseMutex(); }
            }
        }
        catch (Exception error)
        {
            return Fail("probe_preflight", error);
        }
    }

    private static int RunProbe(string mode)
    {
        uint parent = ParentSession();
        bool wasEnabled = ChildSessionsEnabled();
        uint previousChild = ChildId();
        ushort processMachine;
        ushort nativeMachine;
        using (Process self = Process.GetCurrentProcess())
        {
            if (!IsWow64Process2(self.Handle, out processMachine, out nativeMachine))
                throw new Win32Exception();
        }
        Trace("preflight", "\"parent_session_id\":" + parent +
            ",\"active_console_session_id\":" + WTSGetActiveConsoleSessionId() +
            ",\"process_machine\":\"0x" + (processMachine == 0 ? nativeMachine : processMachine).ToString("X4") + "\"" +
            ",\"native_machine\":\"0x" + nativeMachine.ToString("X4") + "\"" +
            ",\"previous_child_session_id\":" + (previousChild == NoSession ? "null" : previousChild.ToString()) +
            ",\"child_sessions_enabled\":" + Boolean(wasEnabled));

        if (mode == "Inspect")
            return 0;
        if (previousChild != NoSession)
            return Fail("preexisting_child_session", null);
        Dictionary<uint, int> baseline = RequireSingleConsole(parent);
        if (!wasEnabled && mode != "EnableTemporarily")
            return Fail("child_sessions_disabled", null);

        bool changedSetting = false;
        bool viewerStarted = false;
        int result = 1;
        try
        {
            if (!wasEnabled)
            {
                EnableChildSessions(true);
                changedSetting = true;
                Trace("temporarily_enabled", null);
            }

            if (!ChildSessionsEnabled())
                return Fail("temporary_enable_unverified", null);

            var start = new ProcessStartInfo(Assembly.GetExecutingAssembly().Location, "--viewer")
            {
                UseShellExecute = false,
                CreateNoWindow = true,
                WorkingDirectory = Directory.GetCurrentDirectory()
            };
            using (Process viewer = Process.Start(start))
            {
                viewerStarted = true;
                if (viewer.WaitForExit(45000))
                {
                    result = viewer.ExitCode;
                    if (result != 0)
                        Trace("viewer_exit", "\"exit_code\":" + result);
                }
                else
                {
                    viewer.Kill();
                    if (!viewer.WaitForExit(5000))
                        Fail("viewer_termination_unverified", null);
                    Fail("viewer_watchdog_timeout", null);
                }
            }
        }
        catch (Exception error)
        {
            result = Fail("start_or_supervise_viewer", error);
        }
        finally
        {
            try
            {
                if (File.Exists(WorkerLogFile))
                {
                    foreach (string line in File.ReadAllLines(WorkerLogFile))
                        log.WriteLine(line);
                }
                if (viewerStarted)
                    VerifyAndCleanChild(parent, baseline);
            }
            catch (Exception error)
            {
                result = Fail("child_cleanup_unverified", error);
            }
            finally
            {
                try
                {
                    if (changedSetting)
                        EnableChildSessions(wasEnabled);
                    bool isEnabled = ChildSessionsEnabled();
                    Trace("setting_after", "\"child_sessions_enabled\":" + Boolean(isEnabled));
                    if (isEnabled != wasEnabled)
                        result = Fail("setting_restore_unverified", null);
                }
                catch (Exception error)
                {
                    result = Fail("setting_restore_failed", error);
                }
            }
        }

        Trace("complete", "\"ok\":" + Boolean(result == 0));
        return result;
    }

    private static int RunViewer()
    {
        string stage = "viewer_preflight";
        try
        {
            uint parent = ParentSession();
            Dictionary<uint, int> baseline = RequireSingleConsole(parent);
            if (ChildId() != NoSession)
                return Fail("preexisting_child_session", null);

            stage = "create_activex_host";
            Application.SetUnhandledExceptionMode(UnhandledExceptionMode.ThrowException);
            using (var window = new ViewerWindow())
            using (var host = new RdpHost())
            {
                window.Text = "Backstage E0 child session probe";
                window.ClientSize = new Size(640, 480);
                window.ShowInTaskbar = false;
                host.Dock = DockStyle.Fill;
                host.BeginInit();
                window.Controls.Add(host);
                host.EndInit();
                window.Show();
                object client = host.GetOcx();

                stage = "configure_activex";
                ComSet(client, "Server", "localhost");
                var extended = (IRdpExtendedSettings)client;
                SetExtended(extended, "ConnectToChildSession", true);
                SetExtended(extended, "IgnoreServerGeneratedMouseMoves", true);
                object advanced = ComGet(client, "AdvancedSettings9");
                ComSet(advanced, "EnableAutoReconnect", false);
                ComSet(advanced, "AudioRedirectionMode", 2u);
                ComSet(advanced, "AudioCaptureRedirectionMode", false);
                ComSet(advanced, "RedirectClipboard", false);
                ComSet(advanced, "RedirectDrives", false);
                ComSet(advanced, "RedirectPrinters", false);
                ComSet(advanced, "RedirectSmartCards", false);
                ComSet(advanced, "RedirectPorts", false);
                ComSet(advanced, "RedirectPOSDevices", false);

                bool loggedOn = false;
                bool failed = false;
                var events = new Guid("336D5562-EFA8-482E-8CB3-C5C0FC7A7DB6");
                ComEventsHelper.Combine(client, events, 3, (Action)(() =>
                {
                    loggedOn = true;
                    Trace("rdp_login_complete", null);
                }));
                ComEventsHelper.Combine(client, events, 4, (Action<int>)(reason =>
                {
                    failed = true;
                    Trace("rdp_disconnected", "\"reason\":" + reason);
                }));
                ComEventsHelper.Combine(client, events, 10, (Action<int>)(code =>
                {
                    failed = true;
                    Trace("rdp_fatal_error", "\"code\":" + code);
                }));
                ComEventsHelper.Combine(client, events, 18, (Action)(() =>
                {
                    failed = true;
                    Trace("rdp_authentication_dialog", null);
                }));
                ComEventsHelper.Combine(client, events, 22, (Action<int>)(code =>
                {
                    failed = true;
                    Trace("rdp_logon_error", "\"code\":" + code);
                }));

                // Check again immediately before starting this control's connection.
                stage = "connect";
                RequireSingleConsole(parent);
                if (ChildId() != NoSession)
                    return Fail("preexisting_child_session", null);
                Trace("connect_requested", null);
                try
                {
                    ComInvoke(client, "Connect");
                    stage = "wait_for_child";
                    var clock = Stopwatch.StartNew();
                    uint ownedChild = NoSession;
                    while (!failed && clock.ElapsedMilliseconds < 30000)
                    {
                        Application.DoEvents();
                        if (window.IsDisposed)
                            return Fail("viewer_closed", null);
                        if (failed)
                            break;
                        uint child = ChildId();
                        if (ownedChild == NoSession && child != NoSession &&
                            child != parent && child != 0 && !baseline.ContainsKey(child) &&
                            Convert.ToInt16(ComGet(client, "Connected")) == RdpConnected)
                        {
                            Dictionary<uint, int> current = Sessions();
                            int state;
                            if (current.TryGetValue(child, out state) && state == WtsActive)
                            {
                                long logonTime = SessionLogonTime(child);
                                if (logonTime > 0)
                                {
                                    ownedChild = child;
                                    // The logon timestamp guards against ID reuse after Disconnect.
                                    File.WriteAllLines(ChildIdFile + ".tmp", new[] { child.ToString(), logonTime.ToString() });
                                    File.Move(ChildIdFile + ".tmp", ChildIdFile);
                                    Trace("owned_child_observed", "\"child_session_id\":" + child);
                                }
                            }
                        }
                        if (!failed && loggedOn && ownedChild != NoSession && child == ownedChild)
                        {
                            Trace("connected", "\"child_session_id\":" + child);
                            return 0;
                        }
                        Thread.Sleep(50);
                    }
                    return Fail(failed ? "rdp_connection_failed" : "child_connection_timeout", null);
                }
                finally
                {
                    try
                    {
                        if (!window.IsDisposed && Convert.ToInt16(ComGet(client, "Connected")) != 0)
                            ComInvoke(client, "Disconnect");
                    }
                    catch
                    {
                        stage = "disconnect_activex";
                        throw;
                    }
                }
            }
        }
        catch (Exception error)
        {
            return Fail(stage, error);
        }
    }

    private static void VerifyAndCleanChild(uint parent, Dictionary<uint, int> baseline)
    {
        uint ownedChild = NoSession;
        long logonTime = 0;
        string[] ownership = File.Exists(ChildIdFile) ? File.ReadAllLines(ChildIdFile) : new string[0];
        bool hasOwnedChild = ownership.Length == 2 &&
            uint.TryParse(ownership[0], NumberStyles.None, CultureInfo.InvariantCulture, out ownedChild) &&
            long.TryParse(ownership[1], NumberStyles.None, CultureInfo.InvariantCulture, out logonTime) && logonTime > 0;
        uint associated = ChildId();
        if (!hasOwnedChild)
        {
            if (associated != NoSession)
                throw new InvalidOperationException("A child appeared without ownership evidence.");
            foreach (var session in Sessions())
            {
                if (session.Value != WtsListen && !baseline.ContainsKey(session.Key))
                    throw new InvalidOperationException("A session appeared without ownership evidence.");
            }
            Trace("child_cleanup", "\"state\":\"no_child\"");
            return;
        }

        if (ownedChild == 0 || ownedChild == parent || ownedChild == NoSession || baseline.ContainsKey(ownedChild))
            throw new InvalidOperationException("The candidate child was present before the probe.");

        if (Sessions().ContainsKey(ownedChild))
        {
            if ((associated != NoSession && associated != ownedChild) || SessionLogonTime(ownedChild) != logonTime)
                throw new InvalidOperationException("The candidate session identity changed before cleanup.");
            if (!WTSLogoffSession(IntPtr.Zero, ownedChild, false))
                throw new Win32Exception();
        }

        var clock = Stopwatch.StartNew();
        while (clock.ElapsedMilliseconds < 10000)
        {
            if (ChildId() == NoSession && !Sessions().ContainsKey(ownedChild))
            {
                Trace("child_cleanup", "\"state\":\"logged_off\",\"child_session_id\":" + ownedChild);
                return;
            }
            Thread.Sleep(100);
        }
        throw new TimeoutException("The logged-off child is still visible.");
    }

    private static uint ParentSession()
    {
        using (Process self = Process.GetCurrentProcess())
            return (uint)self.SessionId;
    }

    private static Dictionary<uint, int> RequireSingleConsole(uint parent)
    {
        if (!Environment.UserInteractive || parent == 0 || parent != WTSGetActiveConsoleSessionId())
            throw new InvalidOperationException("The probe needs the signed-in guest console.");
        Dictionary<uint, int> sessions = Sessions();
        int parentState;
        if (!sessions.TryGetValue(parent, out parentState) || parentState != WtsActive)
            throw new InvalidOperationException("The guest console session is not active.");
        foreach (var session in sessions)
        {
            if (session.Key != 0 && session.Key != parent && session.Value != WtsListen)
                throw new InvalidOperationException("An additional WTS session already exists.");
        }
        return sessions;
    }

    private static Dictionary<uint, int> Sessions()
    {
        IntPtr buffer;
        int count;
        if (!WTSEnumerateSessions(IntPtr.Zero, 0, 1, out buffer, out count))
            throw new Win32Exception();
        try
        {
            var sessions = new Dictionary<uint, int>(count);
            int size = Marshal.SizeOf(typeof(WtsSessionInfo));
            for (int i = 0; i < count; i++)
            {
                var info = (WtsSessionInfo)Marshal.PtrToStructure(IntPtr.Add(buffer, i * size), typeof(WtsSessionInfo));
                sessions.Add(info.SessionId, info.State);
            }
            return sessions;
        }
        finally { WTSFreeMemory(buffer); }
    }

    private static uint ChildId()
    {
        uint id;
        if (!WTSGetChildSessionId(out id))
        {
            int error = Marshal.GetLastWin32Error();
            // Windows 11 can report ERROR_NOT_FOUND for a parent without a child.
            if (error == ErrorNotFound)
                return NoSession;
            throw new Win32Exception(error);
        }
        return id;
    }

    private static long SessionLogonTime(uint session)
    {
        IntPtr buffer;
        int size;
        if (!WTSQuerySessionInformation(IntPtr.Zero, session, WtsSessionInfoClass, out buffer, out size))
            throw new Win32Exception();
        try
        {
            if (size < Marshal.SizeOf(typeof(WtsInfo)))
                throw new InvalidOperationException("WTS returned incomplete session information.");
            var info = (WtsInfo)Marshal.PtrToStructure(buffer, typeof(WtsInfo));
            if (info.SessionId != session)
                throw new InvalidOperationException("WTS returned a different session.");
            return info.LogonTime;
        }
        finally { WTSFreeMemory(buffer); }
    }

    private static bool ChildSessionsEnabled()
    {
        bool enabled;
        if (!WTSIsChildSessionsEnabled(out enabled))
            throw new Win32Exception();
        return enabled;
    }

    private static void EnableChildSessions(bool enabled)
    {
        if (!WTSEnableChildSessions(enabled))
            throw new Win32Exception();
    }

    private static object ComGet(object target, string name)
    {
        return target.GetType().InvokeMember(name, BindingFlags.GetProperty, null, target, null);
    }

    private static void ComSet(object target, string name, object value)
    {
        target.GetType().InvokeMember(name, BindingFlags.SetProperty, null, target, new[] { value });
    }

    private static void ComInvoke(object target, string name)
    {
        target.GetType().InvokeMember(name, BindingFlags.InvokeMethod, null, target, null);
    }

    private static void SetExtended(IRdpExtendedSettings settings, string key, object value)
    {
        settings.PutProperty(key, ref value);
    }

    private static string Boolean(bool value) { return value ? "true" : "false"; }

    private static void Trace(string name, string fields)
    {
        log.WriteLine("{\"event\":\"" + name + "\"" + (fields == null ? "" : "," + fields) + "}");
        log.Flush();
    }

    private static int Fail(string stage, Exception error)
    {
        var invocation = error as TargetInvocationException;
        if (invocation != null && invocation.InnerException != null)
            error = invocation.InnerException;
        var native = error as Win32Exception;
        string fields = "\"stage\":\"" + stage + "\"";
        if (error != null)
            fields += ",\"hresult\":\"0x" + error.HResult.ToString("X8") + "\"";
        if (native != null)
            fields += ",\"win32_error\":" + native.NativeErrorCode;
        Trace("error", fields);
        return 1;
    }

    private sealed class RdpHost : AxHost
    {
        internal RdpHost() : base("3F859AA3-C2D4-4FAA-B0E4-FD0C9C4E5E3A") { }
    }

    private sealed class ViewerWindow : Form
    {
        protected override bool ShowWithoutActivation { get { return true; } }
    }

    [ComImport]
    [Guid("302D8188-0052-4807-806A-362B628F9AC5")]
    [InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IRdpExtendedSettings
    {
        void PutProperty([MarshalAs(UnmanagedType.BStr)] string name, [In, MarshalAs(UnmanagedType.Struct)] ref object value);
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct WtsSessionInfo
    {
        internal uint SessionId;
        internal IntPtr WinStationName;
        internal int State;
    }

    // WTSINFOW has eight DWORD-sized fields, 70 WCHARs, then five aligned LARGE_INTEGERs.
    [StructLayout(LayoutKind.Explicit, Size = 216)]
    private struct WtsInfo
    {
        [FieldOffset(4)] internal uint SessionId;
        [FieldOffset(200)] internal long LogonTime;
    }

    [DllImport("kernel32.dll")]
    private static extern uint WTSGetActiveConsoleSessionId();

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool IsWow64Process2(IntPtr process, out ushort processMachine, out ushort nativeMachine);

    [DllImport("wtsapi32.dll", SetLastError = true)]
    private static extern bool WTSIsChildSessionsEnabled(out bool enabled);

    [DllImport("wtsapi32.dll", SetLastError = true)]
    private static extern bool WTSEnableChildSessions(bool enabled);

    [DllImport("wtsapi32.dll", SetLastError = true)]
    private static extern bool WTSGetChildSessionId(out uint sessionId);

    [DllImport("wtsapi32.dll", EntryPoint = "WTSEnumerateSessionsW", SetLastError = true)]
    private static extern bool WTSEnumerateSessions(IntPtr server, int reserved, int version, out IntPtr sessions, out int count);

    [DllImport("wtsapi32.dll", EntryPoint = "WTSQuerySessionInformationW", SetLastError = true)]
    private static extern bool WTSQuerySessionInformation(IntPtr server, uint session, int info, out IntPtr buffer, out int size);

    [DllImport("wtsapi32.dll")]
    private static extern void WTSFreeMemory(IntPtr buffer);

    [DllImport("wtsapi32.dll", SetLastError = true)]
    private static extern bool WTSLogoffSession(IntPtr server, uint sessionId, bool wait);
}
