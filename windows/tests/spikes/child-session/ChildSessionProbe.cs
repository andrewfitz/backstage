using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.Globalization;
using System.IO;
using System.Net.NetworkInformation;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Forms;
using Microsoft.Win32;

internal static class ChildSessionProbe
{
    private const uint NoSession = ChildSessionSafety.NoSession;
    private const int ErrorNotFound = 1168;
    private const string ChildIdFile = "owned-child.txt";
    private const string WorkerLogFile = "viewer.jsonl";
    private const string WorkerStageFile = "viewer-stage.txt";
    private const string NativeErrorFile = "native-com-error.json";
    private const string GateName = @"Global\Backstage.E0.ChildSessionProbe";
    private const int StartBudgetMs = 45000;
    private const int OverallBudgetMs = 100000;
    private const int WtsActive = 0;
    private const int WtsListen = ChildSessionSafety.WtsListen;
    private const int WtsSessionInfoClass = 24;
    private const short RdpConnected = 1;
    private const uint InProcessServer = 1;
    private static readonly Guid RdpClass = new Guid("1DF7C823-B2D4-4B54-975A-F2AC5D7CF8B8");
    private static string viewerStage = "viewer_bootstrap";
    private static TextWriter log = Console.Out;

#if BACKSTAGE_E5_FRAME_HOLD
#if !BACKSTAGE_E5_FRESH_SIGN_IN
#error The E5 frame hold requires the fresh-sign-in supervisor build.
#endif
    private static IE5FrameProof activeFrameProof;

    // Only a dedicated compiled entry point can opt in. Ordinary Main callers
    // keep the qualified connection-only path.
    internal static int RunFrameTrial(string[] args, IE5FrameProof proof)
    {
        if (proof == null || Interlocked.CompareExchange(ref activeFrameProof, proof, null) != null)
            return Fail("frame_proof_provider_required", null);
        try { return Main(args); }
        finally { Interlocked.Exchange(ref activeFrameProof, null); }
    }
#endif

    [STAThread]
    public static int Main(string[] args)
    {
        Thread.CurrentThread.CurrentCulture = CultureInfo.InvariantCulture;
        if (args.Length == 0)
            return Fail("invalid_arguments", null);

        try
        {
            if (args[0] == "--scheduled-medium-worker")
                return LimitedNativeViewer.RunScheduledWorker(args);

            if (args[0] == "--viewer" || args[0] == "--viewer-diagnose")
            {
                if (args.Length != 1)
                    return Fail("invalid_arguments", null);
                bool diagnose = args[0] == "--viewer-diagnose";
                GuestPins pins = null;
                string journal = null;
                if (!diagnose)
                {
                    if (!LimitedNativeViewer.CurrentTokenIsUnelevatedMedium())
                        return Fail("protected_prebuilt_supervisor_required", null);
                    if (!Console.IsInputRedirected || !SupervisorHoldsGate(GateName))
                        return Fail("viewer_supervisor_required", null);
                    Guid run;
                    if (!Guid.TryParseExact(Console.ReadLine(), "N", out run) ||
                        !SupervisorHoldsGate(GateName + "." + run.ToString("N")))
                        return Fail("viewer_supervisor_required", null);
                    pins = GuestPins.Parse(Console.ReadLine(), Console.ReadLine(), Console.ReadLine());
                    if (pins == null)
                        return Fail("guest_identity_pins_required", null);
                    journal = Path.Combine(RecoveryRoot(), run.ToString("N"));
                    if (!File.Exists(Path.Combine(journal, "attempt.txt")))
                        return Fail("viewer_supervisor_required", null);
                }
                using (var file = new FileStream(WorkerLogFile, FileMode.CreateNew, FileAccess.Write, FileShare.Read))
                using (var viewerLog = new StreamWriter(file) { AutoFlush = true })
                {
                    log = viewerLog;
                    try
                    {
                        Stage("viewer_managed_entry");
                        return RunViewer(diagnose, pins, journal);
                    }
                    catch (Exception error) { return Fail(viewerStage, error); }
                    finally { log = Console.Out; }
                }
            }

            if (args[0] != "Inspect" && args[0] != "Diagnose" && args[0] != "Connect" && args[0] != "EnableTemporarily")
                return Fail("invalid_arguments", null);
            const string explicitSizeOption = "--desktop-1024x768";
            const string limitedOption = "--native-host-limited=";
            const string shellOption = "--native-host-shell=";
            const string scheduledOption = "--native-host-scheduled=";
            bool explicitDesktopSize = args[args.Length - 1] == explicitSizeOption;
            int argumentCount = args.Length - (explicitDesktopSize ? 1 : 0);
            string hostOption = argumentCount > 0 ? args[argumentCount - 1] : "";
            bool useShellToken = hostOption.StartsWith(shellOption, StringComparison.Ordinal);
            bool useScheduledWorker = hostOption.StartsWith(scheduledOption, StringComparison.Ordinal);
            string protectedOption = useScheduledWorker ? scheduledOption : useShellToken ? shellOption : limitedOption;
            string[] limitedDigests = hostOption.StartsWith(protectedOption, StringComparison.Ordinal) ?
                hostOption.Substring(protectedOption.Length).Split(',') : null;
            bool nativeHost = hostOption == "--native-host" || limitedDigests != null;
            if (explicitDesktopSize && !nativeHost)
                return Fail("invalid_arguments", null);
            if (nativeHost)
                --argumentCount;
            bool mutating = args[0] == "Connect" || args[0] == "EnableTemporarily";
#if BACKSTAGE_E5_NATIVE_X64_DIAGNOSTIC
            if (mutating && !useScheduledWorker)
                return Fail("e5_x64_requires_scheduled_worker", null);
#endif
#if BACKSTAGE_E5_FRESH_SIGN_IN
            const string scheduledMode = "Connect";
#else
            const string scheduledMode = "EnableTemporarily";
#endif
            if (useScheduledWorker && (args[0] != scheduledMode || !explicitDesktopSize))
                return Fail("invalid_scheduled_worker_mode", null);
#if BACKSTAGE_E5_FRAME_HOLD
            if (activeFrameProof != null && (!useScheduledWorker || args[0] != "Connect"))
                return Fail("frame_hold_protected_fresh_route_required", null);
#endif
            if (limitedDigests != null && (!mutating || limitedDigests.Length != 2 ||
                !IsSha256Digest(limitedDigests[0]) || !IsSha256Digest(limitedDigests[1])))
                return Fail("invalid_limited_kit_digests_or_mode", null);
            if (mutating && limitedDigests == null &&
                !ChildSessionSafety.AllowsUnprotectedMutation(args[0], LimitedNativeViewer.CurrentTokenIsUnelevatedMedium))
                return Fail("protected_prebuilt_supervisor_required", null);
            GuestPins expected = null;
            if (mutating)
            {
                if (argumentCount != 4 || (expected = GuestPins.Parse(args[1], args[2], args[3])) == null)
                    return Fail("guest_identity_pins_required", null);
                string mismatch = GuestIdentityMismatch(expected);
                if (mismatch != null)
                    return Fail(mismatch, null);
            }
            else if (argumentCount != 1 || (nativeHost && args[0] == "Inspect"))
                return Fail("invalid_arguments", null);

            // All instances of this probe share the lock, including launches from a task.
            using (var gate = new Mutex(false, GateName))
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

                try { return RunProbe(args[0], expected, nativeHost, explicitDesktopSize ? explicitSizeOption : null, limitedDigests, useShellToken, useScheduledWorker); }
                finally { gate.ReleaseMutex(); }
            }
        }
        catch (Exception error)
        {
            return Fail("probe_preflight", error);
        }
    }

    internal static bool IsSha256Digest(string value)
    {
        if (value.Length != 64) return false;
        foreach (char digit in value)
            if (!Uri.IsHexDigit(digit)) return false;
        return true;
    }

    private static string GuestIdentityMismatch(GuestPins pins)
    {
        using (var machine = RegistryKey.OpenBaseKey(RegistryHive.LocalMachine, RegistryView.Registry64))
        using (var crypto = machine.OpenSubKey(@"SOFTWARE\Microsoft\Cryptography"))
        {
            var macs = new List<string>();
            foreach (var adapter in NetworkInterface.GetAllNetworkInterfaces())
                macs.Add(adapter.GetPhysicalAddress().ToString());
            return pins.Mismatch(Environment.MachineName, crypto == null ? null : crypto.GetValue("MachineGuid") as string, macs);
        }
    }

    private static bool SupervisorHoldsGate(string name)
    {
        Mutex gate;
        if (!Mutex.TryOpenExisting(name, out gate))
            return false;
        using (gate)
        {
            try
            {
                if (!gate.WaitOne(0))
                    return true;
            }
            catch (AbandonedMutexException) { }
            gate.ReleaseMutex();
            return false;
        }
    }

    private static string ProbeDataRoot()
    {
        string local = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        if (string.IsNullOrEmpty(local))
            throw new IOException("The local application data directory is unavailable.");
        return Path.Combine(local, "BackstageTests");
    }

    private static string RecoveryRoot()
    {
        return Path.Combine(ProbeDataRoot(), "ChildSessionRecovery");
    }

    private static int PrepareConnection(GuestPins pins, uint parent, Dictionary<uint, int> baseline,
                                         bool wasEnabled, Action markEnabled)
    {
        string mismatch = GuestIdentityMismatch(pins);
        if (mismatch != null)
            return Fail(mismatch, null);
        if (AssessCleanup(parent, baseline, null) != ChildCleanup.Clear)
            return Fail("preexisting_child_session", null);
        if (ChildSessionsEnabled() != wasEnabled)
            return Fail("child_sessions_setting_changed", null);
        if (!wasEnabled)
        {
            EnableChildSessions(true);
            markEnabled();
            Trace("temporarily_enabled", null);
            if (!ChildSessionsEnabled())
                return Fail("temporary_enable_unverified", null);
        }
        return 0;
    }

    private static int RunProbe(string mode, GuestPins pins, bool nativeHost, string desktopSizeOption, string[] limitedDigests,
                                bool useShellToken, bool useScheduledWorker)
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

#if BACKSTAGE_E5_NATIVE_X64_DIAGNOSTIC
        if (processMachine != 0 || nativeMachine != 0x8664)
            return Fail("e5_requires_native_amd64", null);
#endif
        if (mode == "Inspect")
            return 0;
        bool diagnose = mode == "Diagnose";
        if (previousChild != NoSession)
            return Fail("preexisting_child_session", null);
#if BACKSTAGE_E5_FRESH_SIGN_IN
        if (useScheduledWorker && !wasEnabled)
            return Fail("fresh_sign_in_requires_enabled_wts_baseline", null);
#else
        if (useScheduledWorker && wasEnabled)
            return Fail("scheduled_worker_requires_disabled_wts_baseline", null);
#endif
        Dictionary<uint, int> baseline = RequireSingleConsole(parent);
        if (!wasEnabled && !diagnose && mode != "EnableTemporarily")
            return Fail("child_sessions_disabled", null);

        bool enabledByProbe = false;
        bool viewerStarted = false;
        bool viewerExited = false;
        bool cleanupVerified = false;
        bool settingVerified = false;
        bool useLimitedViewer = limitedDigests != null;
        bool keepNativeScratch = useLimitedViewer;
        int result = 1;
        string runId = Guid.NewGuid().ToString("N");
        string scratch = Path.Combine(Path.GetTempPath(), "BackstageE0Child-" + runId);
        string journal = null;
        Mutex viewerPermit = null;
        LimitedNativeViewer limited = null;
#if BACKSTAGE_E5_FRAME_HOLD
        E5FrameHold frameHold = activeFrameProof == null ? null : new E5FrameHold(activeFrameProof);
        bool frameCleanupVerified = true;
#endif
        try
        {
            if (!useLimitedViewer) Directory.CreateDirectory(scratch);
            if (!diagnose)
            {
                string ordinaryRecovery = RecoveryRoot();
                string limitedRecovery = LimitedNativeViewer.RecoveryPath();
                if (HasRecovery(ordinaryRecovery) || HasRecovery(limitedRecovery))
                    return Fail("pending_child_recovery", null);
                string recoveryRoot = useLimitedViewer ? limitedRecovery : ordinaryRecovery;
                string attemptPath = Path.Combine(recoveryRoot, runId);
                if (useLimitedViewer)
                {
                    limited = new LimitedNativeViewer(runId, attemptPath, desktopSizeOption, limitedDigests, parent, useShellToken, useScheduledWorker);
                    LimitedNativeViewer.CreateRecoveryDirectory(recoveryRoot);
                    LimitedNativeViewer.CreateRecoveryDirectory(attemptPath);
                }
                else
                    Directory.CreateDirectory(attemptPath);
                journal = attemptPath;
                using (var file = new FileStream(Path.Combine(journal, "attempt.txt"), FileMode.CreateNew, FileAccess.Write))
                using (var writer = new StreamWriter(file))
                {
                    writer.WriteLine("mode=" + mode);
                    writer.WriteLine("parent_session_id=" + parent);
                    writer.WriteLine("child_sessions_originally_enabled=" + Boolean(wasEnabled));
                    writer.Flush();
                    file.Flush(true);
                }
                Trace("child_recovery_armed", "\"run_id\":\"" + runId + "\"");
                if (!useLimitedViewer)
                {
                    bool created;
                    var permit = new Mutex(true, GateName + "." + runId, out created);
                    if (!created)
                    {
                        permit.Dispose();
                        return Fail("viewer_supervisor_permit_unavailable", null);
                    }
                    viewerPermit = permit;
                }
            }
            Func<int> prepare = () => PrepareConnection(pins, parent, baseline, wasEnabled, () => enabledByProbe = true);
            if (!diagnose && !nativeHost)
            {
                int prepared = prepare();
                if (prepared != 0)
                    return prepared;
            }

            if (limited != null)
            {
                string tokenSource = useScheduledWorker ? "interactive_limited_task" : useShellToken ? "console_explorer" : "linked_token";
                Trace("limited_viewer_token_source", "\"source\":\"" + tokenSource + "\"");
                limited.Launch();
                Trace("limited_viewer_verified", "\"integrity\":\"medium\",\"elevated\":false");
                if (useScheduledWorker)
                    Trace("scheduled_worker_and_job_verified", "\"same_logon\":true,\"kill_on_close\":true,\"active_process_limit\":1");
                Func<int> protectedPrepare = () =>
                {
                    limited.VerifyBeforeConnect();
                    return prepare();
                };
                result = ObserveNativeConnection(poll => WatchLimitedViewer(limited, poll
#if BACKSTAGE_E5_FRAME_HOLD
                    , frameHold != null
#endif
                    ), () => limited.HasExited, limited.Send, Path.Combine(journal, ChildIdFile), parent, baseline, protectedPrepare
#if BACKSTAGE_E5_FRAME_HOLD
                    , frameHold, limited
#endif
                    );
            }
            else
                result = LaunchLocalViewer(nativeHost, diagnose, desktopSizeOption, scratch, runId, journal, pins,
                    parent, baseline, prepare, ref viewerStarted, ref viewerExited);
        }
        catch (Exception error)
        {
#if BACKSTAGE_E5_FRAME_HOLD
            if (error is E5ProtectedCleanupException) frameCleanupVerified = false;
#endif
            result = Fail("start_or_supervise_viewer", error);
        }
        finally
        {
#if BACKSTAGE_E5_FRAME_HOLD
            if (frameHold != null)
            {
                try { E5FrameHold.StopWithRetry(frameHold.Stop); }
                catch (Exception error)
                {
                    frameCleanupVerified = false;
                    result = Fail("native_frame_proof_cleanup", error);
                }
            }
#endif
            if (limited != null)
            {
                try
                {
                    viewerStarted = limited.ProcessCreated || limited.ScheduledTaskNeedsJoin;
                    viewerExited = limited.Stop();
                    if (viewerExited && limited.ProcessCreated) Trace("limited_viewer_process_exited", null);
                    if (viewerExited && limited.ScheduledTaskNeedsJoin) Trace("scheduled_worker_task_joined_and_removed", null);
                }
                catch (Exception error) { result = Fail("limited_viewer_process_cleanup", error); }
                finally
                {
                    try { limited.Dispose(); }
                    catch (Exception error) { result = Fail("limited_viewer_release", error); }
                }
                if (limited.Resumed) Trace("limited_viewer_diagnostics_retained", "\"run_id\":\"" + runId + "\"");
            }
            if (viewerPermit != null)
            {
                viewerPermit.ReleaseMutex();
                viewerPermit.Dispose();
            }
            try
            {
                if (!useLimitedViewer)
                {
                    try { ReplayViewerLog(Path.Combine(scratch, WorkerLogFile)); }
                    catch (Exception error) { result = Fail("read_viewer_trace", error); }
                }
                if (nativeHost && !useLimitedViewer)
                {
                    keepNativeScratch = viewerStarted && !viewerExited;
                    if (!keepNativeScratch)
                    {
                        try { RetainNativeErrorReport(scratch, runId); }
                        catch (Exception error)
                        {
                            keepNativeScratch = true;
                            result = Fail("retain_native_com_details", error);
                        }
                    }
                    if (keepNativeScratch)
                        Trace("native_com_scratch_retained", "\"run_id\":\"" + runId + "\"");
                }
                if (viewerStarted && !viewerExited)
                    result = Fail("viewer_termination_unverified", null);
                else if (journal != null)
                {
                    VerifyAndCleanChild(parent, baseline, Path.Combine(journal, ChildIdFile));
                    cleanupVerified = true;
                }
            }
            catch (Exception error)
            {
                result = Fail("child_cleanup_unverified", error);
            }
            finally
            {
                try
                {
                    bool restoreNeeded = enabledByProbe && ChildSessionsEnabled();
                    // Recheck immediately before changing the shared setting.
                    if (restoreNeeded && cleanupVerified)
                        cleanupVerified = AssessCleanup(parent, baseline, null) == ChildCleanup.Clear;
                    if (!ChildSessionSafety.RestoreTemporarySetting(restoreNeeded,
                            cleanupVerified ? ChildCleanup.Clear : ChildCleanup.Unverified, () => EnableChildSessions(false)))
                        result = Fail("setting_restore_deferred", null);
                    bool isEnabled = ChildSessionsEnabled();
                    Trace("setting_after", "\"child_sessions_enabled\":" + Boolean(isEnabled));
                    settingVerified = isEnabled == wasEnabled;
                    if (!settingVerified && (!enabledByProbe || cleanupVerified))
                        result = Fail("setting_restore_unverified", null);
                }
                catch (Exception error)
                {
                    result = Fail("setting_restore_failed", error);
                }
                if (journal != null)
                {
                    if (cleanupVerified && settingVerified
#if BACKSTAGE_E5_FRAME_HOLD
                        && frameCleanupVerified
#endif
                    )
                    {
                        try { Directory.Delete(journal, true); }
                        catch (Exception error) { result = Fail("recovery_record_cleanup", error); }
                    }
                    else
                    {
                        RecordUnverifiedObservations(journal, parent);
                        Trace("child_recovery_retained", "\"run_id\":\"" + runId + "\"");
                    }
                }
                try
                {
                    if (!keepNativeScratch && Directory.Exists(scratch))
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

    private static bool HasRecovery(string root)
    {
        try { return Directory.GetDirectories(root).Length != 0; }
        catch (DirectoryNotFoundException) { return false; }
    }

    private static int LaunchLocalViewer(bool nativeHost, bool diagnose, string desktopSizeOption, string scratch,
        string runId, string journal, GuestPins pins, uint parent, Dictionary<uint, int> baseline, Func<int> prepare,
        ref bool viewerStarted, ref bool viewerExited)
    {
        string executable = Assembly.GetExecutingAssembly().Location;
        string arguments = diagnose ? "--viewer-diagnose" : "--viewer";
        if (nativeHost)
        {
            executable = Path.Combine(Path.GetDirectoryName(executable), "RdpNativeHost.exe");
            arguments = diagnose ? "--supervised-diagnose" : "--supervised-connect";
            if (desktopSizeOption != null)
                arguments += " " + desktopSizeOption;
        }
        var start = new ProcessStartInfo(executable, arguments)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            WorkingDirectory = scratch,
            RedirectStandardInput = !diagnose
        };
        Trace("viewer_launch", null);
        using (Process viewer = Process.Start(start))
        {
            viewerStarted = true;
            try
            {
                string checkpoint = Path.Combine(scratch, WorkerStageFile);
                if (diagnose)
                    return WatchViewer(viewer, checkpoint);
                if (nativeHost)
                {
                    Stream pipe = viewer.StandardInput.BaseStream;
                    Action<byte> send = command =>
                    {
                        pipe.WriteByte(command);
                        pipe.Flush();
                    };
                    return ObserveNativeConnection(poll => WatchViewer(viewer, checkpoint, poll), () => viewer.HasExited,
                        send, Path.Combine(journal, ChildIdFile), parent, baseline, prepare);
                }
                using (StreamWriter input = viewer.StandardInput)
                {
                    input.WriteLine(runId);
                    input.WriteLine(pins.ComputerName);
                    input.WriteLine(pins.MachineGuid.ToString("D"));
                    input.WriteLine(pins.MacAddress);
                }
                return WatchViewer(viewer, checkpoint);
            }
            finally
            {
                if (!viewer.HasExited)
                    TerminateViewer(viewer);
                viewerExited = viewer.HasExited;
            }
        }
    }

    private static void RetainNativeErrorReport(string scratch, string runId)
    {
        string source = Path.Combine(scratch, NativeErrorFile);
        if (!File.Exists(source))
            return;
        string diagnostics = Path.Combine(ProbeDataRoot(), "ChildSessionDiagnostics");
        Directory.CreateDirectory(diagnostics);
        File.Move(source, Path.Combine(diagnostics, runId + ".json"));
        Trace("native_com_details_retained", "\"run_id\":\"" + runId + "\"");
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

    private static int ObserveNativeConnection(Func<Func<string, int?>, int> watch, Func<bool> hasExited,
        Action<byte> send, string ownershipPath, uint parent, Dictionary<uint, int> baseline, Func<int> prepare
#if BACKSTAGE_E5_FRAME_HOLD
        , E5FrameHold frameHold = null, LimitedNativeViewer frameViewer = null
#endif
        )
    {
        bool authorized = false;
        bool confirmed = false;
        uint ownedChild = NoSession;
        int result = watch(stage =>
        {
            if (stage == "native_waiting_for_authorization" && !authorized)
            {
                if (hasExited())
                    return Fail("native_viewer_exited_before_authorization", null);
                int prepared = prepare();
                if (prepared != 0)
                    return prepared;
                send((byte)'C');
                authorized = true;
                Trace("native_connect_authorized", null);
            }
#if BACKSTAGE_E5_FRAME_HOLD
            if (!confirmed && frameHold != null && frameHold.Requested)
            {
                if (frameHold.Expired || hasExited()) return Fail("native_frame_hold_expired", null);
                if (AssessCleanup(parent, baseline, frameHold.Child) != ChildCleanup.LogoffOwned)
                    return Fail("native_frame_child_ownership_unverified", null);
                if (stage != "native_frame_target_live") return null;
                if (frameHold.Target == null) frameHold.Begin(frameViewer.GetFrameTarget());
                E5FrameResult proof = frameHold.Poll();
                if (proof == E5FrameResult.Pending) return null;
                if (proof != E5FrameResult.Captured) return Fail("native_frame_proof_unverified", null);
                frameViewer.VerifyFrameTarget(frameHold.Target);
                if (AssessCleanup(parent, baseline, frameHold.Child) != ChildCleanup.LogoffOwned || frameHold.Expired)
                    return Fail("native_frame_release_unverified", null);
                send((byte)'F');
                confirmed = true;
                Trace("native_frame_proof_confirmed", "\"child_session_id\":" + frameHold.Child.SessionId);
                Trace("connected", "\"child_session_id\":" + frameHold.Child.SessionId);
                return null;
            }
#endif
            if (!authorized || confirmed ||
                (stage != "native_transport_live" && stage != "native_login_live"))
                return null;

            uint child = ChildId();
            if (child == NoSession || child == 0 || child == parent || baseline.ContainsKey(child) || hasExited())
                return null;
            if (ownedChild == NoSession)
                ownedChild = RecordActiveChild(child, ownershipPath);
            if (stage == "native_login_live" && ownedChild == child)
            {
                ChildOwnership owner = ChildOwnership.Read(ownershipPath);
                if (owner == null || AssessCleanup(parent, baseline, owner) != ChildCleanup.LogoffOwned)
                    return Fail("native_connection_ownership_unverified", null);
#if BACKSTAGE_E5_FRAME_HOLD
                if (frameHold != null)
                {
                    frameHold.Request(owner);
                    send((byte)'H');
                    Trace("native_frame_hold_requested", "\"child_session_id\":" + child);
                    return null;
                }
#endif
                send((byte)'D');
                confirmed = true;
                Trace("connected", "\"child_session_id\":" + child);
            }
            return null;
        });
        return result == 0 && !confirmed ? Fail("native_connection_unverified", null) : result;
    }

    private static int WatchLimitedViewer(LimitedNativeViewer viewer, Func<string, int?> poll
#if BACKSTAGE_E5_FRAME_HOLD
        , bool frameHoldEnabled
#endif
        )
    {
        var timer = Stopwatch.StartNew();
        string stage = null;
        while (!viewer.WaitForExit(50))
        {
            if (timer.ElapsedMilliseconds >= (stage == null ? StartBudgetMs : OverallBudgetMs))
                return Fail("limited_viewer_watchdog_timeout", null);
            int status = viewer.ReadStatus();
            if (status == -1)
            {
                if (viewer.WaitForExit(1000)) break;
                return Fail("limited_viewer_channel_closed", null);
            }
            if (status == 'R' && stage == null)
                stage = "native_waiting_for_authorization";
            else if (status == 'T' && stage == "native_waiting_for_authorization")
                stage = "native_transport_live";
            else if (status == 'L' && (stage == "native_waiting_for_authorization" || stage == "native_transport_live"))
                stage = "native_login_live";
#if BACKSTAGE_E5_FRAME_HOLD
            else if (frameHoldEnabled && status == 'W' && stage == "native_login_live")
                stage = "native_frame_target_live";
#endif
            else if (status != 0)
                return Fail("limited_viewer_protocol", null);
            int? stop = poll(stage);
            if (stop.HasValue) return stop.Value;
        }
        int result = viewer.ExitCode;
        Trace("viewer_exit", "\"exit_code\":" + result + ",\"exit_hex\":\"0x" + result.ToString("X8") + "\"");
        return result;
    }

    private static int WatchViewer(Process viewer, string checkpoint, Func<string, int?> poll = null)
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
            {
                int? stop = poll == null ? null : poll(stage);
                if (stop.HasValue)
                    return stop.Value;
                continue;
            }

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

    private static int RunViewer(bool diagnose, GuestPins pins, string journal)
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
                        ownedChild = RecordActiveChild(child, Path.Combine(journal, ChildIdFile));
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
                        string mismatch = GuestIdentityMismatch(pins);
                        if (mismatch != null || !SupervisorHoldsGate(GateName + "." + Path.GetFileName(journal)))
                        {
                            finish(Fail(mismatch ?? "viewer_supervisor_required", null));
                            return;
                        }
                        RequireSingleConsole(parent);
                        if (ChildId() != NoSession)
                        {
                            finish(Fail("preexisting_child_session", null));
                            return;
                        }
                        if (!ChildSessionsEnabled())
                        {
                            finish(Fail("child_sessions_disabled", null));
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

    private static uint RecordActiveChild(uint child, string ownershipPath)
    {
        int state;
        if (!Sessions().TryGetValue(child, out state) || state != WtsActive)
            return NoSession;
        long logonTime = SessionLogonTime(child);
        if (logonTime <= 0)
            return NoSession;

        // Persist the pair before advertising ownership to the supervisor.
        new ChildOwnership(child, logonTime).Save(ownershipPath);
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
        ChildOwnership owner = ChildOwnership.Read(ownershipPath);
        ChildCleanup decision = AssessCleanup(parent, baseline, owner);
        if (decision == ChildCleanup.Unverified)
            throw new InvalidOperationException("A session identity or its ownership could not be verified.");
        if (decision == ChildCleanup.LogoffOwned)
        {
            if (!WTSLogoffSession(IntPtr.Zero, owner.SessionId, false))
                throw new Win32Exception();
            var clock = Stopwatch.StartNew();
            while (clock.ElapsedMilliseconds < 10000)
            {
                decision = AssessCleanup(parent, baseline, null);
                if (decision == ChildCleanup.Clear)
                    break;
                Thread.Sleep(100);
            }
            if (decision != ChildCleanup.Clear)
                throw new TimeoutException("WTS did not confirm removal of the child and a clear console.");
        }
        Trace("child_cleanup", owner == null ? "\"state\":\"no_child\"" :
            "\"state\":\"logged_off\",\"child_session_id\":" + owner.SessionId);
    }

    private static ChildCleanup AssessCleanup(uint parent, Dictionary<uint, int> baseline, ChildOwnership owner)
    {
        if (WTSGetActiveConsoleSessionId() != parent)
            return ChildCleanup.Unverified;
        uint associated = ChildId();
        Dictionary<uint, int> current = Sessions();
        long? time = owner != null && current.ContainsKey(owner.SessionId)
            ? (long?)SessionLogonTime(owner.SessionId) : null;
        return ChildSessionSafety.Evaluate(parent, baseline, associated, current, owner, time);
    }

    private static void RecordUnverifiedObservations(string journal, uint parent)
    {
        try
        {
            var candidates = new List<uint>();
            foreach (var session in Sessions())
            {
                if (session.Key != 0 && session.Key != parent && session.Value != WtsListen)
                    candidates.Add(session.Key);
            }
            uint associated = ChildId();
            if (associated != NoSession && !candidates.Contains(associated))
                candidates.Add(associated);
            var records = new List<string>();
            foreach (uint id in candidates)
            {
                string time = "unavailable";
                try { time = SessionLogonTime(id).ToString(); }
                catch (Win32Exception) { }
                catch (InvalidOperationException) { }
                records.Add(id + " " + time);
            }
            if (records.Count != 0)
                File.WriteAllLines(Path.Combine(journal, "unverified-candidates.txt"), records);
        }
        catch (Exception error)
        {
            Fail("child_recovery_observation_failed", error);
        }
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

#if BACKSTAGE_E5_FRAME_HOLD
    internal static bool E5ChildStillOwned(ChildOwnership child, string journal)
    {
        uint parent = ParentSession();
        if (child == null || parent == 0 || WTSGetActiveConsoleSessionId() != parent ||
            child.SessionId == 0 || child.SessionId == NoSession || child.SessionId == parent ||
            child.LogonTime <= 0 || ChildId() != child.SessionId)
            return false;
        var recorded = ChildOwnership.Read(Path.Combine(journal, ChildIdFile));
        if (recorded == null || recorded.SessionId != child.SessionId || recorded.LogonTime != child.LogonTime)
            return false;
        Dictionary<uint, int> current = Sessions();
        int parentState, childState;
        if (!current.TryGetValue(parent, out parentState) || parentState != WtsActive ||
            !current.TryGetValue(child.SessionId, out childState) || childState != WtsActive)
            return false;
        foreach (var session in current)
        {
            if (session.Key != 0 && session.Key != parent && session.Key != child.SessionId && session.Value != WtsListen)
                return false;
        }
        return SessionLogonTime(child.SessionId) == child.LogonTime;
    }
#endif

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

    internal static void Trace(string name, string fields)
    {
        log.WriteLine("{\"event\":\"" + name + "\"" + (fields == null ? "" : "," + fields) + "}");
        log.Flush();
    }

    private static int Fail(string stage, Exception error)
    {
        var scheduled = error as ScheduledWorkerStageException;
        if (scheduled != null) error = scheduled.InnerException;
        var invocation = error as TargetInvocationException;
        if (invocation != null && invocation.InnerException != null)
            error = invocation.InnerException;
        var native = error as Win32Exception;
        var limitedCall = error as LimitedViewerCallException;
        string exact = limitedCall != null ? limitedCall.Stage : scheduled != null ? scheduled.Stage : null;
        string fields = exact == null ? "\"stage\":\"" + stage + "\"" :
            "\"stage\":\"" + exact + "\",\"context\":\"" + stage + "\"";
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
