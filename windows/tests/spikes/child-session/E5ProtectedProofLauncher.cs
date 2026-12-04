#if BACKSTAGE_E5_FRAME_HOLD
using System;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Text;
using System.Threading;
using Microsoft.Win32.SafeHandles;

internal sealed class E5ProtectedCleanupException : Exception
{
    internal E5ProtectedCleanupException(Exception error) : base("Protected paint cleanup is unverified.", error) {}
}

internal sealed partial class LimitedNativeViewer
{
    private IE5VisibleProofRun StartVisibleProof(E5VisibleProofRequest request)
    {
        if (!useScheduledWorker || request.ChildRunId != runId || !ChildSessionProbe.E5ChildStillOwned(request.Child, journal))
            throw new InvalidOperationException("The visible proof requires the exact protected owned child.");
        VerifyFrameTarget(request.Viewer);
        return new ProtectedProofRun(this, request);
    }

    // Allow read-only identity checks across the dedicated test user's
    // two sessions, for this probe's process and primary token only.
    private sealed class SupervisorQueryAccess : IDisposable
    {
        private const uint DaclInformation = 4;
        internal const int ReadControlAndWriteDac = 0x00060000;
        private readonly SafeHandle handle;
        private readonly string stage;
        private readonly byte[] original;
        private bool restored;

        internal SupervisorQueryAccess(SafeHandle handle, string sid, int rights, string stage)
        {
            this.handle = handle;
            this.stage = stage;
            try
            {
                if (handle.IsInvalid) throw LastCallFailure(stage + "_acl_open");
                uint required;
                if (GetKernelObjectSecurity(handle, DaclInformation, null, 0, out required) ||
                    Marshal.GetLastWin32Error() != 122 || required == 0 || required > 65536)
                    throw LastCallFailure(stage + "_acl_size");
                original = new byte[required];
                if (!GetKernelObjectSecurity(handle, DaclInformation, original, required, out required))
                    throw LastCallFailure(stage + "_acl_read");
                var descriptor = new CommonSecurityDescriptor(false, false, original, 0);
                if ((descriptor.ControlFlags & ControlFlags.DiscretionaryAclPresent) == 0 ||
                    descriptor.DiscretionaryAcl == null || !descriptor.IsDiscretionaryAclCanonical)
                    throw new ScheduledWorkerStageException(stage + "_acl_refused", new InvalidOperationException());
                descriptor.DiscretionaryAcl.AddAccess(AccessControlType.Allow, new SecurityIdentifier(sid),
                    rights, InheritanceFlags.None, PropagationFlags.None);
                var updated = new byte[descriptor.BinaryLength];
                descriptor.GetBinaryForm(updated, 0);
                if (!SetKernelObjectSecurity(handle, DaclInformation, updated))
                    throw LastCallFailure(stage + "_acl_grant");
            }
            catch
            {
                handle.Dispose();
                throw;
            }
        }

        public void Dispose()
        {
            if (restored) return;
            if (!SetKernelObjectSecurity(handle, DaclInformation, original))
                throw LastCallFailure(stage + "_acl_restore");
            restored = true;
            handle.Dispose();
        }

        [DllImport("advapi32.dll", SetLastError = true)]
        private static extern bool GetKernelObjectSecurity(SafeHandle handle, uint information,
            [Out] byte[] descriptor, uint bytes, out uint needed);

        [DllImport("advapi32.dll", SetLastError = true)]
        private static extern bool SetKernelObjectSecurity(SafeHandle handle, uint information, byte[] descriptor);
    }

    private sealed class ProtectedProofRun : IE5VisibleProofRun
    {
        private const string TaskLimit = "PT1M";
        private const string CapturedLine = E5VisibleProofProvider.Captured;
        private readonly LimitedNativeViewer owner;
        private readonly E5VisibleProofRequest request;
        private readonly string taskName, fixturePath, fixtureArgs, runnerPath;
        private FileStream runnerLock;
        private SupervisorQueryAccess supervisorProcessAccess, supervisorTokenAccess;
        private IE5ChildRendezvous child;
        private SafeProcessHandle runner, fixture;
        private SafeWaitHandle job;
        private AnonymousPipeServerStream output;
        private object folder;
        private Guid instance;
        private readonly E5PaintTaskCustody taskCustody = new E5PaintTaskCustody();
        private bool stopped;

        internal ProtectedProofRun(LimitedNativeViewer owner, E5VisibleProofRequest request)
        {
            this.owner = owner;
            this.request = request;
            taskName = "Backstage E5 paint " + request.ChildRunId;
            fixturePath = Path.Combine(KitPath(), E5VisibleProofRequest.FixtureImage);
            fixtureArgs = "--await-rendezvous " + request.ChildRunId;
            runnerPath = Path.Combine(KitPath(), E5VisibleProofRequest.RunnerImage);
            try
            {
                VerifyProtected(runnerPath, false);
                runnerLock = OpenVerifiedFile(runnerPath, request.RunnerSha256);
                StartFixtureTask();
            }
            catch
            {
                try { E5FrameHold.StopWithRetry(Stop); }
                catch (Exception cleanup) { throw new E5ProtectedCleanupException(cleanup); }
                throw;
            }
        }

        private void StartFixtureTask()
        {
            dynamic scheduler = Activator.CreateInstance(Type.GetTypeFromProgID("Schedule.Service", true));
            scheduler.Connect();
            dynamic root = scheduler.GetFolder(@"\");
            folder = root;
            if (FindTask() != null) throw new InvalidOperationException("The exact paint fixture task already exists.");
            dynamic definition = scheduler.NewTask(0);
            definition.RegistrationInfo.Source = taskName;
            definition.Principal.UserId = owner.consoleSid;
            definition.Principal.LogonType = 3;
            definition.Principal.RunLevel = 0;
            definition.Settings.ExecutionTimeLimit = TaskLimit;
            definition.Settings.MultipleInstances = 2;
            definition.Settings.DisallowStartIfOnBatteries = false;
            definition.Settings.StopIfGoingOnBatteries = false;
            definition.Settings.Hidden = true;
            dynamic action = definition.Actions.Create(0);
            action.Path = fixturePath;
            action.WorkingDirectory = KitPath();
            action.Arguments = fixtureArgs;

            owner.Record("paint-task.txt", taskName);
            taskCustody.BeginCreate();
            dynamic task = root.RegisterTaskDefinition(taskName, definition, 0x12, owner.consoleSid, null, 3, AdminSecurity);
            VerifyTask(task);
            taskCustody.ConfirmCreate();
            owner.Record("paint-registered.txt", taskName);
            if (!ChildSessionProbe.E5ChildStillOwned(request.Child, owner.journal))
                throw new InvalidOperationException("The child changed before paint dispatch.");
            // Spend the short invitation lifetime on dispatch and authentication.
            // Opening it also locks the digest-pinned fixture before the task can run.
            using (Process self = Process.GetCurrentProcess())
            {
                const int dac = SupervisorQueryAccess.ReadControlAndWriteDac;
                supervisorProcessAccess = new SupervisorQueryAccess(OpenProcess(dac, false, (uint)self.Id),
                    owner.consoleSid, (int)QueryLimitedAndSynchronize, "e5_supervisor_process");
                SafeAccessTokenHandle token;
                if (!OpenProcessToken(self.SafeHandle, dac, out token))
                    throw LastCallFailure("e5_supervisor_token_acl_open");
                supervisorTokenAccess = new SupervisorQueryAccess(token, owner.consoleSid, TokenQuery, "e5_supervisor_token");
            }
            child = request.OpenChildRendezvous();
            dynamic running = task.RunEx(null, 4, checked((int)request.Child.SessionId), null);
            if (!Guid.TryParse((string)running.InstanceGuid, out instance) || instance == Guid.Empty)
                throw new InvalidOperationException("The scheduled paint instance identity is unavailable.");
            owner.Record("paint-instance.txt", instance.ToString("D"));
            ChildSessionProbe.Trace("e5_paint_task_started", "\"child_session_id\":" + request.Child.SessionId);
        }

        private object FindTask()
        {
            dynamic root = folder;
            try { return root.GetTask(taskName); }
            catch (Exception error)
            {
                if (ChildSessionSafety.TaskSchedulerReportsMissingTask(error)) return null;
                throw;
            }
        }

        private void VerifyTask(dynamic task)
        {
            VerifyWorkerTaskSecurity(task);
            dynamic definition = task.Definition;
            dynamic principal = definition.Principal;
            dynamic settings = definition.Settings;
            string sid = principal.UserId;
            if (!sid.StartsWith("S-1-", StringComparison.OrdinalIgnoreCase))
                sid = ((SecurityIdentifier)new NTAccount(sid).Translate(typeof(SecurityIdentifier))).Value;
            if ((string)task.Path != @"\" + taskName || (string)definition.RegistrationInfo.Source != taskName ||
                !string.Equals(sid, owner.consoleSid, StringComparison.OrdinalIgnoreCase) || (int)principal.LogonType != 3 ||
                (int)principal.RunLevel != 0 || (int)definition.Triggers.Count != 0 || (int)definition.Actions.Count != 1 ||
                (string)settings.ExecutionTimeLimit != TaskLimit || (int)settings.MultipleInstances != 2 || !(bool)settings.Hidden)
                throw new InvalidOperationException("The effective paint fixture task differs.");
            dynamic action = definition.Actions.Item(1);
            if ((int)action.Type != 0 || !string.Equals((string)action.Path, fixturePath, StringComparison.OrdinalIgnoreCase) ||
                (string)action.Arguments != fixtureArgs ||
                !string.Equals((string)action.WorkingDirectory, KitPath(), StringComparison.OrdinalIgnoreCase))
                throw new InvalidOperationException("The effective protected paint action differs.");
        }

        public bool TryGetExit(out int exitCode, out string resultLine)
        {
            exitCode = 1;
            resultLine = null;
            if (stopped) return true;
            if (runner == null)
            {
                try
                {
                    if (!child.Poll()) return false;
                }
                catch (ScheduledWorkerStageException) { throw; }
                catch (LimitedViewerCallException) { throw; }
                catch (Exception cause) { throw new ScheduledWorkerStageException("e5_child_pipe_exchange", cause); }
                fixture = child.ProcessHandle;
                owner.VerifyFrameTarget(request.Viewer);
                ChildSessionProbe.Trace("e5_paint_rendezvous_verified", "\"child_session_id\":" + request.Child.SessionId);
                StartRunner();
                return false;
            }
            uint state = WaitForSingleObject(runner, 0);
            if (state == WaitTimeout) return false;
            if (state != WaitSignaled || !GetExitCodeProcess(runner, out exitCode))
                throw new InvalidOperationException("The held proof runner exit is unavailable.");
            resultLine = ReadRunnerResult();
            if (string.Equals(resultLine, CapturedLine, StringComparison.Ordinal) &&
                WaitForSingleObject(fixture, 0) == WaitSignaled)
                ChildSessionProbe.Trace("e5_paint_runner_confirmed", "\"child_session_id\":" + request.Child.SessionId);
            else
                exitCode = exitCode == 0 ? 1 : exitCode;
            ChildSessionProbe.Trace("e5_paint_runner_exit", "\"exit_code\":" + exitCode);
            TraceRunnerStartupRefusal(exitCode);
            return true;
        }

        private static void TraceRunnerStartupRefusal(int code)
        {
            string stage = code switch
            {
                60 => "challenge",
                61 => "transport",
                62 => "pipe_type",
                63 => "fixture_process",
                64 => "region",
                65 => "viewer_process",
                66 => "control_window",
                67 => "root_window",
                68 => "client_dimensions",
                69 => "client_mapping",
                70 => "monitor_bounds",
                71 => "sample_point",
                72 => "wgc_target",
                73 => "arguments",
                74 => "dpi_context",
                75 => "fixture_image",
                76 => "child_session",
                _ => null
            };
            if (stage != null)
                ChildSessionProbe.Trace("e5_paint_capture_startup_refused_stage", "\"stage\":\"" + stage + "\",\"exit_code\":" + code);
        }

        private string ReadRunnerResult()
        {
            uint ready;
            if (!PeekE5Output(output.SafePipeHandle, IntPtr.Zero, 0, IntPtr.Zero, out ready, IntPtr.Zero) ||
                ready == 0 || ready > 256)
                return null;
            var buffer = new byte[ready];
            int read = output.Read(buffer, 0, buffer.Length);
            if (read != buffer.Length) return null;
            string text = Encoding.ASCII.GetString(buffer);
            string result = text.EndsWith("\r\n", StringComparison.Ordinal) ? text.Substring(0, text.Length - 2) :
                text.EndsWith("\n", StringComparison.Ordinal) ? text.Substring(0, text.Length - 1) : null;
            switch (result)
            {
                case CapturedLine: ChildSessionProbe.Trace("e5_paint_capture_completed", null); break;
#if BACKSTAGE_E5_CLOAK_PROOF
                case "{\"event\":\"cloaked_frame_proof\",\"result\":\"cloaked_wgc_unavailable\"}":
                    ChildSessionProbe.Trace("e5_cloaked_wgc_unavailable", null); break;
                case "{\"event\":\"cloaked_frame_proof\",\"result\":\"cloaked_wgc_no_readable_pixels\"}":
                    ChildSessionProbe.Trace("e5_cloaked_wgc_no_readable_pixels", null); break;
                case "{\"event\":\"cloaked_frame_proof\",\"result\":\"cloaked_wgc_target_unverified\"}":
                    ChildSessionProbe.Trace("e5_cloaked_wgc_target_unverified", null); break;
                case "{\"event\":\"cloaked_frame_proof\",\"result\":\"cloaked_wgc_pixels_unverified\"}":
                    ChildSessionProbe.Trace("e5_cloaked_wgc_pixels_unverified", null); break;
#endif
#if BACKSTAGE_E5_CLOAK_PROOF
                case "{\"event\":\"cloaked_frame_proof\",\"result\":\"startup_refused\"}":
#else
                case "{\"event\":\"visible_frame_proof\",\"result\":\"startup_refused\"}":
#endif
                    ChildSessionProbe.Trace("e5_paint_capture_startup_refused", null); break;
                case "{\"event\":\"visible_frame_proof\",\"result\":\"transport_failed\"}":
                    ChildSessionProbe.Trace("e5_paint_capture_transport_failed", null); break;
                case "{\"event\":\"visible_frame_proof\",\"result\":\"capture_unverified\"}":
                    ChildSessionProbe.Trace("e5_paint_capture_unverified", null); break;
                case "{\"event\":\"visible_frame_proof\",\"result\":\"fixture_join_unverified\"}":
                    ChildSessionProbe.Trace("e5_paint_capture_join_unverified", null); break;
                case "{\"event\":\"visible_frame_proof\",\"result\":\"expired\"}":
                    ChildSessionProbe.Trace("e5_paint_capture_expired", null); break;
            }
            return result;
        }

        private void StartRunner()
        {
            using (SafePipeHandle pipe = child.TakeRunnerPipe())
            using (Process self = Process.GetCurrentProcess())
            using (SafeWaitHandle viewerHandle = DuplicateForRunner(self, request.Viewer.Process.DangerousGetHandle(), false))
            using (SafeWaitHandle fixtureHandle = DuplicateForRunner(self, fixture.DangerousGetHandle(), false))
            using (SafeWaitHandle pipeHandle = DuplicateForRunner(self, pipe.DangerousGetHandle(), true))
            {
                output = new AnonymousPipeServerStream(PipeDirection.In, HandleInheritability.Inheritable, 512);
                job = CreateViewerJob();
                IntPtr stdout = output.ClientSafePipeHandle.DangerousGetHandle();
                IntPtr[] handles = { viewerHandle.DangerousGetHandle(), fixtureHandle.DangerousGetHandle(),
                                     pipeHandle.DangerousGetHandle(), stdout };
                E5FrameTarget target = request.Viewer;
                E5PaintRegion roi = request.Region;
            ChildSessionProbe.Trace("e5_paint_capture_region", "\"client_width\":" + target.Width +
                ",\"client_height\":" + target.Height + ",\"left\":" + roi.Left + ",\"top\":" + roi.Top +
                ",\"width\":" + roi.Width + ",\"height\":" + roi.Height);
                string command = string.Format(CultureInfo.InvariantCulture,
                    "\"{0}\" {1} {2} {3} {4} {5} {6} {7} {8} {9} {10} {11} {12} {13} {14} {15} {16} {17} {18} {19}",
                    runnerPath, handles[0].ToInt64(), target.Pid, target.Created, target.Window.ToInt64(),
                    target.WindowThread, target.Width, target.Height, roi.Left, roi.Top, roi.Width, roi.Height,
                    handles[1].ToInt64(), child.Pid, child.Created, request.Child.SessionId, request.Child.LogonTime,
                    handles[2].ToInt64(),
#if BACKSTAGE_E5_CLOAK_PROOF
                    "--verified-duplex-cloaked",
#else
                    "--verified-duplex",
#endif
                    request.Nonce);
                using (SafeWaitHandle thread = CreateProofRunner(runnerPath, command, job, handles, stdout, out runner))
                {
                    output.DisposeLocalCopyOfClientHandle();
                    bool member;
                    if (!IsProcessInJob(runner, job, out member) || !member ||
                        !string.Equals(QueryImage(runner), runnerPath, StringComparison.OrdinalIgnoreCase))
                        throw new InvalidOperationException("The held proof runner differs from the protected job and image.");
                    using (SafeAccessTokenHandle token = OpenQueryToken(runner))
                        if (!string.Equals(VerifyToken(token, HighIntegrity, FullToken, true, owner.session),
                                           owner.consoleSid, StringComparison.Ordinal))
                            throw new InvalidOperationException("The parent-console proof runner token changed.");
                    if (ResumeThread(thread) != 1)
                        throw LastCallFailure("e5_paint_resume_runner");
                }
            }
        }

        private static SafeWaitHandle DuplicateForRunner(Process self, IntPtr handle, bool sameAccess)
        {
            SafeWaitHandle copy;
            uint access = sameAccess ? 0 : QueryLimitedAndSynchronize;
            if (!DuplicateHandle(self.SafeHandle, handle, self.SafeHandle, out copy, access, true, sameAccess ? 2u : 0u))
                throw LastCallFailure("e5_paint_runner_handle_list");
            return copy;
        }

        private static SafeWaitHandle CreateProofRunner(string path, string command, SafeWaitHandle job,
            IntPtr[] handles, IntPtr stdout, out SafeProcessHandle process)
        {
            IntPtr bytes = IntPtr.Zero;
            InitializeProcThreadAttributeList(IntPtr.Zero, 2, 0, ref bytes);
            if (bytes == IntPtr.Zero) throw LastCallFailure("e5_paint_runner_attribute_size");
            IntPtr attributes = Marshal.AllocHGlobal(bytes);
            var pinned = GCHandle.Alloc(handles, GCHandleType.Pinned);
            IntPtr jobs = IntPtr.Zero;
            bool initialized = false;
            try
            {
                initialized = InitializeProcThreadAttributeList(attributes, 2, 0, ref bytes);
                if (!initialized) throw LastCallFailure("e5_paint_runner_attribute_init");
                jobs = Marshal.AllocHGlobal(IntPtr.Size);
                Marshal.WriteIntPtr(jobs, job.DangerousGetHandle());
                const int handleListAttribute = 0x00020002;
                if (!UpdateProcThreadAttribute(attributes, 0, (IntPtr)JobListAttribute, jobs,
                        (IntPtr)IntPtr.Size, IntPtr.Zero, IntPtr.Zero) ||
                    !UpdateProcThreadAttribute(attributes, 0, (IntPtr)handleListAttribute, pinned.AddrOfPinnedObject(),
                        (IntPtr)(handles.Length * IntPtr.Size), IntPtr.Zero, IntPtr.Zero))
                    throw LastCallFailure("e5_paint_runner_attribute_bind");
                var startup = new StartupInfoEx();
                startup.Startup.Size = Marshal.SizeOf(typeof(StartupInfoEx));
                startup.Startup.Desktop = @"winsta0\default";
                startup.Startup.Flags = 0x100; // STARTF_USESTDHANDLES
                startup.Startup.StandardInput = startup.Startup.StandardOutput = startup.Startup.StandardError = stdout;
                startup.Attributes = attributes;
                ProcessInformation information;
                const uint flags = CreateSuspended | CreateUnicodeEnvironment | ExtendedStartupInfoPresent | CreateNoWindow;
                if (!CreateProcess(path, new StringBuilder(command), IntPtr.Zero, IntPtr.Zero, true, flags, IntPtr.Zero,
                                   KitPath(), ref startup, out information))
                    throw LastCallFailure("e5_paint_runner_create");
                process = new SafeProcessHandle(information.Process, true);
                return new SafeWaitHandle(information.Thread, true);
            }
            finally
            {
                if (initialized) DeleteProcThreadAttributeList(attributes);
                if (jobs != IntPtr.Zero) Marshal.FreeHGlobal(jobs);
                pinned.Free();
                Marshal.FreeHGlobal(attributes);
            }
        }

        private void RemoveTask()
        {
            bool inspecting = taskCustody.NeedsInspection;
            dynamic task = inspecting ? FindTask() : null;
            E5TaskCleanup plan = taskCustody.Plan(task != null);
            if (plan == E5TaskCleanup.Complete)
            {
                if (inspecting) ChildSessionProbe.Trace("e5_paint_task_joined_and_removed", null);
                return;
            }
            if (plan != E5TaskCleanup.OwnedTask)
                throw new InvalidOperationException("The paint task creation or removal outcome is unresolved.");
            VerifyTask(task);
            var deadline = Stopwatch.StartNew();
            bool stopSent = false;
            while (true)
            {
                dynamic instances = task.GetInstances(0);
                int count = instances.Count;
                if (count == 0 && (int)task.State != 2 && (int)task.State != 4) break;
                if (count != 1 || deadline.ElapsedMilliseconds >= 1000)
                    throw new InvalidOperationException("Paint task join is uncertain.");
                dynamic live = instances.Item(1);
                Guid actual;
                if (!Guid.TryParse((string)live.InstanceGuid, out actual) || actual != instance ||
                    instance == Guid.Empty || (string)live.Path != @"\" + taskName)
                    throw new InvalidOperationException("The scheduled paint task instance changed.");
                if (!stopSent) { live.Stop(); stopSent = true; }
                Thread.Sleep(50);
            }
            VerifyTask(task);
            if (!stopSent && instance != Guid.Empty)
            {
                try
                {
                    int lastResult = task.LastTaskResult;
                    ChildSessionProbe.Trace("e5_paint_task_last_result",
                        "\"code\":" + unchecked((uint)lastResult).ToString(CultureInfo.InvariantCulture));
                }
                catch (Exception error)
                {
                    ChildSessionProbe.Trace("e5_paint_task_result_unavailable",
                        "\"hresult\":\"0x" + error.HResult.ToString("X8") + "\"");
                }
            }
            dynamic root = folder;
            taskCustody.BeginDelete();
            root.DeleteTask(taskName, 0);
            if (taskCustody.Plan(FindTask() != null) != E5TaskCleanup.Complete)
                throw new InvalidOperationException("The paint task removal is unresolved.");
            ChildSessionProbe.Trace("e5_paint_task_joined_and_removed", null);
        }

        public void Stop()
        {
            if (stopped) return;
            if (job != null)
            {
                job.Dispose();
                job = null;
            }
            bool runnerJoined = runner == null || WaitForSingleObject(runner, 1000) == WaitSignaled;
            try { RemoveTask(); }
            finally
            {
                try
                {
                    if (supervisorTokenAccess != null)
                    {
                        supervisorTokenAccess.Dispose();
                        supervisorTokenAccess = null;
                    }
                }
                finally
                {
                    if (supervisorProcessAccess != null)
                    {
                        supervisorProcessAccess.Dispose();
                        supervisorProcessAccess = null;
                    }
                }
            }
            bool fixtureJoined = fixture == null || WaitForSingleObject(fixture, 1000) == WaitSignaled;
            if (!runnerJoined || !fixtureJoined)
                throw new InvalidOperationException("The protected proof processes could not be joined.");
            try
            {
                if (output != null) output.Dispose();
            }
            finally
            {
                try { if (runner != null) runner.Dispose(); }
                finally
                {
                    try { if (child != null) child.Dispose(); }
                    finally { if (runnerLock != null) runnerLock.Dispose(); }
                }
            }
            stopped = true;
        }

        [DllImport("kernel32.dll", EntryPoint = "PeekNamedPipe", SetLastError = true)]
        private static extern bool PeekE5Output(SafePipeHandle pipe, IntPtr buffer, uint size, IntPtr read,
                                               out uint available, IntPtr left);
    }
}
#endif
