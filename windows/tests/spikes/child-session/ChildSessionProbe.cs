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
using Microsoft.Win32;

internal static class ChildSessionProbe
{
    private const uint NoSession = uint.MaxValue;
    private const int ErrorNotFound = 1168;
    private const string ChildIdFile = "owned-child.txt";
    private const string WorkerLogFile = "viewer.jsonl";
    private const string WorkerStageFile = "viewer-stage.txt";
    private const int StartBudgetMs = 45000;
    private const int OverallBudgetMs = 100000;
    private const int WtsActive = 0;
    private const int WtsListen = 6;
    private const int WtsSessionInfoClass = 24;
    private const short RdpConnected = 1;
    private const uint InProcessServer = 1;
    private static readonly Guid RdpClass = new Guid("1DF7C823-B2D4-4B54-975A-F2AC5D7CF8B8");
    private static string viewerStage = "viewer_bootstrap";
    private static TextWriter log = Console.Out;

    [STAThread]
    public static int Main(string[] args)
    {
        Thread.CurrentThread.CurrentCulture = CultureInfo.InvariantCulture;
        if (args.Length != 1)
            return Fail("invalid_arguments", null);

        try
        {
            if (args[0] == "--viewer" || args[0] == "--viewer-diagnose")
            {
                using (var file = new FileStream(WorkerLogFile, FileMode.CreateNew, FileAccess.Write, FileShare.Read))
                using (var viewerLog = new StreamWriter(file) { AutoFlush = true })
                {
                    log = viewerLog;
                    try
                    {
                        Stage("viewer_managed_entry");
                        return RunViewer(args[0] == "--viewer-diagnose");
                    }
                    catch (Exception error) { return Fail(viewerStage, error); }
                    finally { log = Console.Out; }
                }
            }

            if (args[0] != "Inspect" && args[0] != "Diagnose" && args[0] != "Connect" && args[0] != "EnableTemporarily")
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
        bool diagnose = mode == "Diagnose";
        if (previousChild != NoSession)
            return Fail("preexisting_child_session", null);
        Dictionary<uint, int> baseline = RequireSingleConsole(parent);
        if (!wasEnabled && !diagnose && mode != "EnableTemporarily")
            return Fail("child_sessions_disabled", null);

        bool changedSetting = false;
        bool viewerStarted = false;
        bool viewerExited = false;
        int result = 1;
        string scratch = Path.Combine(Path.GetTempPath(), "BackstageE0Child-" + Guid.NewGuid().ToString("N"));
        try
        {
            Directory.CreateDirectory(scratch);
            if (!wasEnabled && !diagnose)
            {
                EnableChildSessions(true);
                changedSetting = true;
                Trace("temporarily_enabled", null);
            }

            if (!diagnose && !ChildSessionsEnabled())
                return Fail("temporary_enable_unverified", null);

            var start = new ProcessStartInfo(Assembly.GetExecutingAssembly().Location, diagnose ? "--viewer-diagnose" : "--viewer")
            {
                UseShellExecute = false,
                CreateNoWindow = true,
                WorkingDirectory = scratch
            };
            Trace("viewer_launch", null);
            using (Process viewer = Process.Start(start))
            {
                viewerStarted = true;
                try { result = WatchViewer(viewer, Path.Combine(scratch, WorkerStageFile)); }
                finally
                {
                    if (!viewer.HasExited)
                        TerminateViewer(viewer);
                    viewerExited = viewer.HasExited;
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
                try
                {
                    ReplayViewerLog(Path.Combine(scratch, WorkerLogFile));
                }
                catch (Exception error)
                {
                    result = Fail("read_viewer_trace", error);
                }
                if (viewerStarted && !viewerExited)
                    result = Fail("viewer_termination_unverified", null);
                else if (viewerStarted && !diagnose)
                    VerifyAndCleanChild(parent, baseline, Path.Combine(scratch, ChildIdFile));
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
                try
                {
                    if (Directory.Exists(scratch))
                        Directory.Delete(scratch, true);
                }
                catch (Exception error)
                {
                    result = Fail("viewer_scratch_cleanup", error);
                }
            }
        }

        Trace("complete", "\"ok\":" + Boolean(result == 0));
        return result;
    }

    private static void ReplayViewerLog(string path)
    {
        if (!File.Exists(path))
            return;
        using (var file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite))
        using (var reader = new StreamReader(file))
        {
            string line;
            while ((line = reader.ReadLine()) != null)
            {
                if (line.StartsWith("{\"event\":\"") && line.EndsWith("}"))
                    log.WriteLine(line);
            }
        }
    }

    private static int WatchViewer(Process viewer, string checkpoint)
    {
        var overall = Stopwatch.StartNew();
        var stageClock = Stopwatch.StartNew();
        string stage = "viewer_bootstrap";
        int budgetMs = StartBudgetMs;

        while (!viewer.WaitForExit(200))
        {
            try
            {
                string[] parts;
                using (var file = new FileStream(checkpoint, FileMode.Open, FileAccess.Read, FileShare.ReadWrite))
                using (var reader = new StreamReader(file))
                    parts = reader.ReadToEnd().Split(new[] { "\r\n", "\n" }, StringSplitOptions.RemoveEmptyEntries);
                int nextBudget;
                if (parts.Length == 2 && parts[0] != stage && IsStageName(parts[0]) &&
                    int.TryParse(parts[1], out nextBudget) && nextBudget > 0 && nextBudget <= OverallBudgetMs)
                {
                    stage = parts[0];
                    budgetMs = nextBudget;
                    stageClock.Restart();
                }
            }
            catch (IOException)
            {
                // The viewer can be starting up or replacing the current checkpoint.
            }

            if (overall.ElapsedMilliseconds < OverallBudgetMs && stageClock.ElapsedMilliseconds < budgetMs)
                continue;

            bool overallLimit = overall.ElapsedMilliseconds >= OverallBudgetMs;
            Trace("error", "\"stage\":\"viewer_watchdog_timeout\",\"viewer_stage\":\"" + stage +
                "\",\"limit\":\"" + (overallLimit ? "overall" : "stage") +
                "\",\"limit_ms\":" + (overallLimit ? OverallBudgetMs : budgetMs));
            return 1;
        }

        int result = viewer.ExitCode;
        Trace("viewer_exit", "\"exit_code\":" + result + ",\"exit_hex\":\"0x" + result.ToString("X8") + "\"");
        return result;
    }

    private static void TerminateViewer(Process viewer)
    {
        try { viewer.Kill(); }
        catch (InvalidOperationException)
        {
            if (!viewer.HasExited)
                throw;
        }
        if (!viewer.WaitForExit(5000))
            throw new TimeoutException("The viewer did not exit after termination.");
    }

    private static void Stage(string stage, int budgetMs = 20000)
    {
        viewerStage = stage;
        Trace("viewer_stage", "\"stage\":\"" + stage + "\",\"budget_ms\":" + budgetMs);
        File.WriteAllLines(WorkerStageFile, new[] { stage, budgetMs.ToString() });
    }

    private static bool IsStageName(string stage)
    {
        foreach (char character in stage)
        {
            if ((character < 'a' || character > 'z') && (character < 'A' || character > 'Z') &&
                (character < '0' || character > '9') && character != '_')
                return false;
        }
        return stage.Length > 0 && stage.Length <= 64;
    }

    private static int RunViewer(bool diagnose)
    {
        try
        {
            Stage("viewer_preflight");
            uint parent = ParentSession();
            Dictionary<uint, int> baseline = RequireSingleConsole(parent);
            if (ChildId() != NoSession)
                return Fail("preexisting_child_session", null);

            Stage("inspect_rdp_registration");
            InspectRdpRegistration();
            Stage("ole_initialize");
            Application.SetUnhandledExceptionMode(UnhandledExceptionMode.ThrowException);
            if (Application.OleRequired() != ApartmentState.STA)
                return Fail("viewer_not_sta", null);
            InspectClassFactory();

            Stage("create_viewer_form");
            using (var window = new ViewerWindow())
            using (var timer = new System.Windows.Forms.Timer { Interval = 50 })
            using (var context = new ApplicationContext())
            {
                window.Text = "Backstage E0 child session probe";
                window.ClientSize = new Size(640, 480);
                window.ShowInTaskbar = false;
                RdpHost host = null;
                object client = null;
                bool connectRequested = false;
                bool loggedOn = false;
                bool failed = false;
                int result = -1;
                var connectionClock = new Stopwatch();
                uint ownedChild = NoSession;
                Action<int> finish = code =>
                {
                    result = code;
                    timer.Stop();
                    window.Close();
                };

                window.FormClosing += (sender, args) =>
                {
                    timer.Stop();
                    if (connectRequested)
                    {
                        Stage("disconnect_activex");
                        if (Convert.ToInt16(ComGet(client, "Connected")) != 0)
                            ComInvoke(client, "Disconnect");
                    }
                    Stage("dispose_activex");
                };

                timer.Tick += (sender, args) =>
                {
                    if (failed || connectionClock.ElapsedMilliseconds >= 30000)
                    {
                        finish(Fail(failed ? "rdp_connection_failed" : "child_connection_timeout", null));
                        return;
                    }

                    uint child = ChildId();
                    if (ownedChild == NoSession && child != NoSession && child != parent && child != 0 &&
                        !baseline.ContainsKey(child) && Convert.ToInt16(ComGet(client, "Connected")) == RdpConnected)
                        ownedChild = RecordActiveChild(child);
                    if (loggedOn && ownedChild != NoSession && child == ownedChild)
                    {
                        Trace("connected", "\"child_session_id\":" + child);
                        finish(0);
                    }
                };

                window.Shown += (sender, args) =>
                {
                    Stage("viewer_window_shown");
                    window.BeginInvoke((Action)(() =>
                    {
                        Stage("get_activex_object");
                        client = host.GetOcx();
                        ConfigureClient(client);
                        Stage("subscribe_activex_events");
                        SubscribeEvents(client, () => loggedOn = true, () => failed = true);
                        if (diagnose)
                        {
                            Trace("viewer_diagnosed", null);
                            finish(0);
                            return;
                        }

                        Stage("viewer_connection_preflight");
                        RequireSingleConsole(parent);
                        if (ChildId() != NoSession)
                        {
                            finish(Fail("preexisting_child_session", null));
                            return;
                        }
                        Stage("rdp_connect");
                        connectRequested = true;
                        Trace("connect_requested", null);
                        ComInvoke(client, "Connect");
                        Trace("connect_returned", null);
                        Stage("wait_for_child", 35000);
                        connectionClock.Start();
                        timer.Start();
                    }));
                };

                EventHandler startWindow = null;
                startWindow = (sender, args) =>
                {
                    Application.Idle -= startWindow;
                    Stage("viewer_message_loop_ready");
                    context.MainForm = window;
                    Stage("create_axhost");
                    host = new RdpHost { Dock = DockStyle.Fill };
                    Stage("axhost_begin_init");
                    host.BeginInit();
                    window.Controls.Add(host);
                    Stage("axhost_end_init");
                    host.EndInit();
                    Stage("show_activex_window");
                    window.Show();
                };
                Application.Idle += startWindow;
                Stage("viewer_message_loop_start", 30000);
                try { Application.Run(context); }
                finally { Application.Idle -= startWindow; }
                Trace("viewer_message_loop_exit", null);
                return result >= 0 ? result : Fail("viewer_closed", null);
            }
        }
        catch (Exception error)
        {
            return Fail(viewerStage, error);
        }
    }

    private static uint RecordActiveChild(uint child)
    {
        int state;
        if (!Sessions().TryGetValue(child, out state) || state != WtsActive)
            return NoSession;
        long logonTime = SessionLogonTime(child);
        if (logonTime <= 0)
            return NoSession;

        // The logon timestamp guards against ID reuse after Disconnect.
        File.WriteAllLines(ChildIdFile + ".tmp", new[] { child.ToString(), logonTime.ToString() });
        File.Move(ChildIdFile + ".tmp", ChildIdFile);
        Trace("owned_child_observed", "\"child_session_id\":" + child);
        return child;
    }

    private static void ConfigureClient(object client)
    {
        Stage("query_rdp_extended_settings");
        var extended = (IRdpExtendedSettings)client;
        SetExtended(extended, "ConnectToChildSession", true);
        SetExtended(extended, "IgnoreServerGeneratedMouseMoves", true);
        SetClientProperty(client, "Server", "localhost");
        Stage("get_AdvancedSettings9");
        object advanced = ComGet(client, "AdvancedSettings9");
        SetClientProperty(advanced, "EnableAutoReconnect", false);
        SetClientProperty(advanced, "AudioRedirectionMode", 2u);
        SetClientProperty(advanced, "AudioCaptureRedirectionMode", false);
        SetClientProperty(advanced, "RedirectClipboard", false);
        SetClientProperty(advanced, "RedirectDrives", false);
        SetClientProperty(advanced, "RedirectPrinters", false);
        SetClientProperty(advanced, "RedirectSmartCards", false);
        SetClientProperty(advanced, "RedirectPorts", false);
        SetClientProperty(advanced, "RedirectPOSDevices", false);
    }

    private static void InspectRdpRegistration()
    {
        Guid[] classes =
        {
            new Guid("3F859AA3-C2D4-4FAA-B0E4-FD0C9C4E5E3A"),
            RdpClass,
            new Guid("A0C63C30-F08D-4AB4-907C-34905D770C7D")
        };
        for (int i = 0; i < classes.Length; i++)
        {
            using (RegistryKey key = Registry.ClassesRoot.OpenSubKey(@"CLSID\" + classes[i].ToString("B") + @"\InprocServer32"))
            {
                string server = key == null ? null : key.GetValue(null) as string;
                bool inbox = server != null && string.Equals(Path.GetFileName(server.Trim('"')), "mstscax.dll", StringComparison.OrdinalIgnoreCase);
                Trace("rdp_class_registration", "\"client_class\":" + (12 - i) +
                    ",\"selected\":" + Boolean(classes[i] == RdpClass) +
                    ",\"registered\":" + Boolean(key != null) + ",\"uses_mstscax\":" + Boolean(inbox));
            }
        }
        string inboxLibrary = Path.Combine(Environment.SystemDirectory, "mstscax.dll");
        if (File.Exists(inboxLibrary))
        {
            FileVersionInfo version = FileVersionInfo.GetVersionInfo(inboxLibrary);
            Trace("mstscax_version", "\"version\":\"" + version.FileMajorPart + "." +
                version.FileMinorPart + "." + version.FileBuildPart + "." + version.FilePrivatePart + "\"");
        }
    }

    private static void InspectClassFactory()
    {
        Stage("com_class_factory", 30000);
        Guid clsid = RdpClass;
        Guid iid = new Guid("00000001-0000-0000-C000-000000000046");
        IntPtr factory;
        int hr = CoGetClassObject(ref clsid, InProcessServer, IntPtr.Zero, ref iid, out factory);
        Trace("com_class_factory_result", "\"hresult\":\"0x" + hr.ToString("X8") + "\"");
        Marshal.ThrowExceptionForHR(hr);
        Marshal.Release(factory);

        Stage("activex_license_query");
        iid = typeof(ILicensedClassFactory).GUID;
        hr = CoGetClassObject(ref clsid, InProcessServer, IntPtr.Zero, ref iid, out factory);
        Trace("activex_license_factory", "\"available\":" + Boolean(hr >= 0) + ",\"hresult\":\"0x" + hr.ToString("X8") + "\"");
        if (hr < 0)
            return;
        try
        {
            object instance = Marshal.GetObjectForIUnknown(factory);
            try
            {
                var licensing = (ILicensedClassFactory)instance;
                var info = new LicenceInfo { Size = Marshal.SizeOf(typeof(LicenceInfo)) };
                Stage("activex_license_status");
                hr = licensing.GetLicInfo(ref info);
                Trace("activex_license", "\"factory2\":true,\"hresult\":\"0x" + hr.ToString("X8") +
                    "\",\"runtime_key_available\":" + Boolean(info.RuntimeKeyAvailable) +
                    ",\"machine_licensed\":" + Boolean(info.LicenseVerified));
            }
            finally { Marshal.ReleaseComObject(instance); }
        }
        finally { Marshal.Release(factory); }
    }

    private static void SubscribeEvents(object client, Action logon, Action failure)
    {
        var events = new Guid("336D5562-EFA8-482E-8CB3-C5C0FC7A7DB6");
        ComEventsHelper.Combine(client, events, 1, (Action)(() => Trace("rdp_connecting", null)));
        ComEventsHelper.Combine(client, events, 2, (Action)(() => Trace("rdp_transport_connected", null)));
        ComEventsHelper.Combine(client, events, 3, (Action)(() =>
        {
            logon();
            Trace("rdp_login_complete", null);
        }));
        ComEventsHelper.Combine(client, events, 4, (Action<int>)(reason =>
        {
            failure();
            Trace("rdp_disconnected", "\"reason\":" + reason);
        }));
        ComEventsHelper.Combine(client, events, 10, (Action<int>)(code =>
        {
            failure();
            Trace("rdp_fatal_error", "\"code\":" + code);
        }));
        ComEventsHelper.Combine(client, events, 18, (Action)(() =>
        {
            failure();
            Trace("rdp_authentication_dialog", null);
        }));
        ComEventsHelper.Combine(client, events, 22, (Action<int>)(code =>
        {
            failure();
            Trace("rdp_logon_error", "\"code\":" + code);
        }));
    }

    private static void VerifyAndCleanChild(uint parent, Dictionary<uint, int> baseline, string ownershipPath)
    {
        uint ownedChild = NoSession;
        long logonTime = 0;
        string[] ownership = File.Exists(ownershipPath) ? File.ReadAllLines(ownershipPath) : new string[0];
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

    private static void SetClientProperty(object target, string name, object value)
    {
        Stage("set_" + name);
        ComSet(target, name, value);
    }

    private static void ComInvoke(object target, string name)
    {
        target.GetType().InvokeMember(name, BindingFlags.InvokeMethod, null, target, null);
    }

    private static void SetExtended(IRdpExtendedSettings settings, string key, object value)
    {
        Stage("set_" + key);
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
        internal RdpHost() : base(RdpClass.ToString()) { }

        protected override object CreateInstanceCore(Guid clsid)
        {
            Stage("axhost_standard_activation", 30000);
            Guid iid = new Guid("00000000-0000-0000-C000-000000000046");
            IntPtr instance;
            // Use the standard IClassFactory path exercised by the native matrix.
            int hr = CoCreateInstance(ref clsid, IntPtr.Zero, InProcessServer, ref iid, out instance);
            Trace("axhost_standard_activation_result", "\"hresult\":\"0x" + hr.ToString("X8") + "\"");
            Marshal.ThrowExceptionForHR(hr);
            try
            {
                object control = Marshal.GetObjectForIUnknown(instance);
                Stage("axhost_com_instance_ready");
                return control;
            }
            finally { Marshal.Release(instance); }
        }

        protected override void CreateHandle()
        {
            Stage("axhost_create_handle", 30000);
            base.CreateHandle();
            Stage("axhost_handle_ready");
        }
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

    [ComImport]
    [Guid("B196B28F-BAB4-101A-B69C-00AA00341D07")]
    [InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface ILicensedClassFactory
    {
        void CreateInstance(IntPtr outer, ref Guid iid, out IntPtr instance);
        void LockServer([MarshalAs(UnmanagedType.Bool)] bool locked);
        [PreserveSig] int GetLicInfo(ref LicenceInfo info);
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct LicenceInfo
    {
        internal int Size;
        [MarshalAs(UnmanagedType.Bool)] internal bool RuntimeKeyAvailable;
        [MarshalAs(UnmanagedType.Bool)] internal bool LicenseVerified;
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

    [DllImport("ole32.dll")]
    private static extern int CoGetClassObject(ref Guid clsid, uint context, IntPtr server, ref Guid iid, out IntPtr factory);

    [DllImport("ole32.dll")]
    private static extern int CoCreateInstance(ref Guid clsid, IntPtr outer, uint context, ref Guid iid, out IntPtr instance);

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
