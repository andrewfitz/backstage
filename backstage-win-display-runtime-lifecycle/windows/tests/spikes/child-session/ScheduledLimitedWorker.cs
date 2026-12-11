using System;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.IO.Pipes;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.Win32.SafeHandles;

internal sealed class ScheduledWorkerStageException : Exception
{
    internal readonly string Stage;

    internal ScheduledWorkerStageException(string stage, Exception cause) : base(stage, cause)
    {
        Stage = stage;
        HResult = cause.HResult;
    }
}

internal sealed partial class LimitedNativeViewer
{
    private const string WorkerArgument = "--scheduled-medium-worker";
    private const string WorkerPipePrefix = @"\\.\pipe\Backstage.E0.ChildWorker.";
    private const string WorkerTaskPrefix = "Backstage E0 limited worker ";
    private const string WorkerTaskLimit = "PT4M";
    private const uint ProcessDuplicateHandle = 0x40;
    private const uint QueryJobAccess = 0x04;
    private const int WorkerReplyBytes = 24;
    private const int WorkerStartupMs = 25000;
    private const int WorkerViewerStartMs = 15000;
    private const int WorkerContactMs = 35000;
    private const int WorkerSupervisionMs = 160000;
    private const int WorkerJoinMs = 12000;
    private const int SchedulerJoinMs = 8000;
    private const byte WorkerCreate = (byte)'P';
    private const byte WorkerResume = (byte)'R';

    private readonly string[] scheduledDigests;
    private NamedPipeServerStream schedulerPipe;
    private SafeProcessHandle scheduledWorker;
    private object schedulerFolder, ownRunningTask;
    private string workerTaskName, workerTaskPath, workerTaskArgs;
    private Guid schedulerInstance;
    private long scheduledAuthenticationId, workerCreated, viewerCreated, workerJobHandle;
    private uint workerPid, viewerPid;
    private bool scheduledRegistrationAttempted, scheduledRunAttempted, scheduledViewerRequested, scheduledContainmentVerified;

    public bool ScheduledTaskNeedsJoin { get { return scheduledRegistrationAttempted; } }

    private void LaunchScheduledWorker()
    {
        string stage = "scheduled_worker_console_identity";
        try { LaunchScheduledWorker(ref stage); }
        catch (LimitedViewerCallException) { throw; }
        catch (Exception error) { throw new ScheduledWorkerStageException(stage, error); }
    }

    private void LaunchScheduledWorker(ref string stage)
    {
        using (Process self = Process.GetCurrentProcess())
        {
            using (SafeAccessTokenHandle high = OpenQueryToken(self.SafeHandle))
            using (SafeAccessTokenHandle linked = QueryLinkedToken(high))
            using (SafeAccessTokenHandle shellToken = QueryShellMediumToken(linked, false))
                scheduledAuthenticationId = AuthenticationId(shellToken);

            string channel = Guid.NewGuid().ToString("N");
            long supervisorCreated = CreationTime(self.SafeHandle);
            stage = "scheduled_worker_channel_setup";
            pipe = OpenPipe(consoleSid, runId);
            schedulerPipe = OpenLocalPipe(consoleSid, WorkerPipePrefix + channel);
            IAsyncResult listening = schedulerPipe.BeginWaitForConnection(null, null);
            using (listening.AsyncWaitHandle)
            {
                StartWorkerTask(channel, self.Id, supervisorCreated, ref stage);
                stage = "scheduled_worker_channel_wait";
                if (!listening.AsyncWaitHandle.WaitOne(WorkerStartupMs))
                    throw new LimitedViewerCallException("scheduled_worker_channel_timeout", 258);
                schedulerPipe.EndWaitForConnection(listening);
            }
            stage = "scheduled_worker_process_identity";
            if (!GetNamedPipeClientProcessId(schedulerPipe.SafePipeHandle, out workerPid) || workerPid == 0)
                throw LastCallFailure("scheduled_worker_channel_peer");
            scheduledWorker = OpenProcess(QueryLimitedAndSynchronize | ProcessDuplicateHandle, false, workerPid);
            if (scheduledWorker.IsInvalid) throw LastCallFailure("scheduled_open_worker_process");
            workerCreated = CreationTime(scheduledWorker);
            if (workerCreated <= supervisorCreated)
                throw new InvalidOperationException("The scheduled worker predates this supervisor.");
            VerifyWorkerProcess();
            VerifyWorkerInstance();
            VerifyShellStillCurrent();
            Record("scheduled-worker-process.txt", ProcessEvidence(workerPid, workerCreated));

            stage = "scheduled_worker_viewer_creation_request";
            scheduledViewerRequested = true;
            schedulerPipe.WriteByte(WorkerCreate);
            byte[] response = ReadWorkerBytes(schedulerPipe, WorkerReplyBytes, WorkerViewerStartMs, null);
            int win32 = BitConverter.ToInt32(response, 0);
            if (win32 != 0) throw new LimitedViewerCallException("scheduled_worker_create_or_validate_viewer", win32);
            stage = "scheduled_worker_suspended_viewer_identity";
            viewerPid = BitConverter.ToUInt32(response, 4);
            viewerCreated = BitConverter.ToInt64(response, 8);
            workerJobHandle = BitConverter.ToInt64(response, 16);
            if (viewerPid == 0 || viewerCreated < workerCreated || workerJobHandle <= 0)
                throw new InvalidOperationException("Invalid owned viewer creation identity.");
            viewer = OpenProcess(QueryLimitedAndSynchronize, false, viewerPid);
            if (viewer.IsInvalid) throw LastCallFailure("scheduled_open_viewer_process");
            VerifyScheduledPair();
            scheduledContainmentVerified = true;
            Record("limited-process.txt", ProcessEvidence(viewerPid, viewerCreated));

            stage = "scheduled_worker_viewer_resume";
            IAsyncResult waiting = pipe.BeginWaitForConnection(null, null);
            using (waiting.AsyncWaitHandle)
            {
                schedulerPipe.WriteByte(WorkerResume);
                Resumed = true;
                if (!waiting.AsyncWaitHandle.WaitOne(WorkerContactMs))
                    throw new LimitedViewerCallException("scheduled_viewer_channel_timeout", 258);
                pipe.EndWaitForConnection(waiting);
            }
            stage = "scheduled_worker_viewer_channel_identity";
            uint peer;
            if (!GetNamedPipeClientProcessId(pipe.SafePipeHandle, out peer))
                throw LastCallFailure("scheduled_viewer_channel_peer");
            if (peer != viewerPid) throw new InvalidOperationException("Unexpected viewer channel peer.");
            VerifyScheduledPair();
            pendingInput = pipe.BeginRead(input, 0, input.Length, null, null);
        }
    }

    private void VerifyWorkerProcess()
    {
        if (scheduledWorker.IsInvalid || workerCreated <= 0 ||
            GetProcessId(scheduledWorker) != workerPid || CreationTime(scheduledWorker) != workerCreated ||
            WaitForSingleObject(scheduledWorker, 0) != WaitTimeout ||
            !string.Equals(QueryImage(scheduledWorker), workerTaskPath, StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("The exact scheduled worker process changed.");
        VerifyMediumProcess(scheduledWorker, session, consoleSid, scheduledAuthenticationId);
    }

    private void VerifyScheduledPair()
    {
        VerifyWorkerInstance();
        VerifyWorkerProcess();
        if (viewer.IsInvalid || GetProcessId(viewer) != viewerPid || CreationTime(viewer) != viewerCreated ||
            HasExited || !string.Equals(QueryImage(viewer), executable, StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("The exact scheduled viewer process changed.");
        VerifyMediumProcess(viewer, session, consoleSid, scheduledAuthenticationId);
        SafeWaitHandle queryJob;
        using (Process self = Process.GetCurrentProcess())
            if (!DuplicateHandle(scheduledWorker, new IntPtr(workerJobHandle), self.SafeHandle,
                                 out queryJob, QueryJobAccess, false, 0))
                throw LastCallFailure("scheduled_duplicate_query_job_handle");
        using (queryJob)
        {
            bool member;
            if (!IsProcessInJob(viewer, queryJob, out member))
                throw LastCallFailure("scheduled_verify_viewer_job_member");
            JobLimits limits;
            if (!QueryInformationJobObject(queryJob, JobExtendedLimitInformation, out limits,
                                           Marshal.SizeOf(typeof(JobLimits)), IntPtr.Zero))
                throw LastCallFailure("scheduled_verify_viewer_job_limits");
            if (!member || limits.Basic.LimitFlags != (JobActiveProcessLimit | JobKillOnClose) ||
                limits.Basic.ActiveProcessLimit != 1)
                throw new InvalidOperationException("The exact viewer is outside the required one-process kill-on-close job.");
        }
    }

    private static void VerifyMediumProcess(SafeProcessHandle process, uint session, string sid, long authenticationId)
    {
        using (SafeAccessTokenHandle token = OpenQueryToken(process))
            if (!string.Equals(VerifyToken(token, MediumIntegrity, LimitedToken, false, session), sid, StringComparison.Ordinal) ||
                AuthenticationId(token) != authenticationId)
                throw new InvalidOperationException("The process does not match the expected Medium interactive logon.");
    }

    private void StartWorkerTask(string channel, int supervisorPid, long supervisorCreated, ref string stage)
    {
        workerTaskName = WorkerTaskPrefix + channel;
        workerTaskPath = Path.Combine(KitPath(), SupervisorExecutable);
        workerTaskArgs = string.Format(CultureInfo.InvariantCulture, "{0} {1} {2} {3} {4} {5} {6}",
            WorkerArgument, supervisorPid, supervisorCreated, channel, runId, scheduledDigests[0], scheduledDigests[1]);
        stage = "scheduled_worker_scheduler_activation";
        dynamic scheduler = Activator.CreateInstance(Type.GetTypeFromProgID("Schedule.Service", true));
        stage = "scheduled_worker_scheduler_connect";
        scheduler.Connect();
        stage = "scheduled_worker_scheduler_root";
        dynamic folder = scheduler.GetFolder(@"\");
        schedulerFolder = folder;
        stage = "scheduled_worker_exact_task_lookup";
        if (FindWorkerTask() != null) throw new InvalidOperationException("The exact worker task already exists.");
        ChildSessionProbe.Trace("scheduled_worker_exact_task_absent", null);

        stage = "scheduled_worker_exact_task_definition";
        dynamic definition = scheduler.NewTask(0);
        definition.RegistrationInfo.Source = workerTaskName;
        definition.Principal.UserId = consoleSid;
        definition.Principal.LogonType = 3; // TASK_LOGON_INTERACTIVE_TOKEN
        definition.Principal.RunLevel = 0; // TASK_RUNLEVEL_LUA
        definition.Settings.ExecutionTimeLimit = WorkerTaskLimit;
        definition.Settings.MultipleInstances = 2; // TASK_INSTANCES_IGNORE_NEW
        definition.Settings.DisallowStartIfOnBatteries = false;
        definition.Settings.StopIfGoingOnBatteries = false;
        dynamic action = definition.Actions.Create(0); // TASK_ACTION_EXEC
        action.Path = workerTaskPath;
        action.WorkingDirectory = KitPath();
        action.Arguments = workerTaskArgs;

        stage = "scheduled_worker_task_recovery_record";
        Record("scheduled-worker-task.txt", workerTaskName);
        stage = "scheduled_worker_exact_task_registration";
        scheduledRegistrationAttempted = true;
        dynamic task = folder.RegisterTaskDefinition(workerTaskName, definition, 0x12, consoleSid, null, 3, AdminSecurity);
        stage = "scheduled_worker_effective_task_verification";
        VerifyWorkerTask(task);
        stage = "scheduled_worker_exact_session_dispatch";
        scheduledRunAttempted = true;
        dynamic running = task.RunEx(null, 4, (int)session, null); // TASK_RUN_USE_SESSION_ID
        ownRunningTask = running;
        stage = "scheduled_worker_exact_instance_identity";
        if (!Guid.TryParse((string)running.InstanceGuid, out schedulerInstance) || schedulerInstance == Guid.Empty)
            throw new InvalidOperationException("The scheduled worker instance identity was unavailable.");
        Record("scheduled-worker-instance.txt", schedulerInstance.ToString("D"));
    }

    private object FindWorkerTask()
    {
        dynamic folder = schedulerFolder;
        try { return folder.GetTask(workerTaskName); }
        catch (Exception error)
        {
            // The CLR can translate this Scheduler HRESULT to FileNotFoundException.
            if (ChildSessionSafety.TaskSchedulerReportsMissingTask(error)) return null;
            throw;
        }
    }

    private void VerifyWorkerTask(dynamic task)
    {
        VerifyWorkerTaskSecurity(task);
        dynamic definition = task.Definition;
        dynamic settings = definition.Settings;
        dynamic principal = definition.Principal;
        string sid = principal.UserId;
        if (!sid.StartsWith("S-1-", StringComparison.OrdinalIgnoreCase))
            sid = ((SecurityIdentifier)new NTAccount(sid).Translate(typeof(SecurityIdentifier))).Value;
        if ((string)task.Path != @"\" + workerTaskName || (string)definition.RegistrationInfo.Source != workerTaskName ||
            !string.Equals(sid, consoleSid, StringComparison.OrdinalIgnoreCase) || (int)principal.LogonType != 3 ||
            (int)principal.RunLevel != 0 || (int)definition.Triggers.Count != 0 || (int)definition.Actions.Count != 1 ||
            (string)settings.ExecutionTimeLimit != WorkerTaskLimit || (int)settings.MultipleInstances != 2)
            throw new InvalidOperationException("The worker task's effective identity or settings differ.");
        dynamic action = definition.Actions.Item(1);
        if ((int)action.Type != 0 || !string.Equals((string)action.Path, workerTaskPath, StringComparison.OrdinalIgnoreCase) ||
            !string.Equals((string)action.WorkingDirectory, KitPath(), StringComparison.OrdinalIgnoreCase) ||
            (string)action.Arguments != workerTaskArgs)
            throw new InvalidOperationException("The worker task's effective protected action differs.");
    }

    private static void VerifyWorkerTaskSecurity(dynamic task)
    {
        var security = new RawSecurityDescriptor((string)task.GetSecurityDescriptor(5)); // owner and DACL
        if (security.Owner == null || !security.Owner.IsWellKnown(WellKnownSidType.BuiltinAdministratorsSid) ||
            security.DiscretionaryAcl == null || (security.ControlFlags & ControlFlags.DiscretionaryAclProtected) == 0)
            throw new InvalidOperationException("The worker task requires Administrator ownership and a protected DACL.");
        foreach (GenericAce rule in security.DiscretionaryAcl)
        {
            var entry = rule as QualifiedAce;
            if (entry == null || (entry.AceQualifier == AceQualifier.AccessAllowed &&
                !entry.SecurityIdentifier.IsWellKnown(WellKnownSidType.BuiltinAdministratorsSid) &&
                !entry.SecurityIdentifier.IsWellKnown(WellKnownSidType.LocalSystemSid)))
                throw new InvalidOperationException("The worker task grants access outside the trusted task principals.");
        }
    }

    private void VerifyWorkerInstance()
    {
        dynamic task = FindWorkerTask();
        if (task == null) throw new InvalidOperationException("The temporary worker task is absent.");
        VerifyWorkerTask(task);
        dynamic instances = task.GetInstances(0);
        dynamic instance = (int)instances.Count == 1 ? instances.Item(1) : null;
        if (instance == null || !IsOwnWorkerInstance(instance) || (int)instance.State != 4)
            throw new InvalidOperationException("The exact worker task instance is not running.");
    }

    private bool IsOwnWorkerInstance(dynamic instance)
    {
        Guid actual;
        return schedulerInstance != Guid.Empty && Guid.TryParse((string)instance.InstanceGuid, out actual) &&
               actual == schedulerInstance && (string)instance.Path == @"\" + workerTaskName;
    }

    private bool StopScheduledWorker()
    {
        if (schedulerPipe != null)
        {
            schedulerPipe.Dispose();
            schedulerPipe = null;
        }
        bool workerExited = scheduledWorker != null && !scheduledWorker.IsInvalid &&
                            WaitForSingleObject(scheduledWorker, WorkerJoinMs) == WaitSignaled;
        if (!scheduledRegistrationAttempted) return true;

        dynamic task = FindWorkerTask();
        if (task == null) return !scheduledRunAttempted;
        VerifyWorkerTask(task);
        var wait = Stopwatch.StartNew();
        bool stopRequested = false;
        while (true)
        {
            dynamic instances = task.GetInstances(0);
            if ((int)instances.Count == 0 && (int)task.State != 2 && (int)task.State != 4) break;
            if ((int)instances.Count != 1 || !IsOwnWorkerInstance(instances.Item(1)) || wait.ElapsedMilliseconds >= SchedulerJoinMs)
                return false;
            if (!stopRequested)
            {
                dynamic running = ownRunningTask;
                if (running == null || !IsOwnWorkerInstance(running)) return false;
                running.Stop();
                stopRequested = true;
            }
            Thread.Sleep(100);
        }
        dynamic folder = schedulerFolder;
        VerifyWorkerTask(task);
        folder.DeleteTask(workerTaskName, 0);
        if (FindWorkerTask() != null) return false;

        if (scheduledWorker != null && !scheduledWorker.IsInvalid)
            workerExited = workerExited || WaitForSingleObject(scheduledWorker, WorkerJoinMs) == WaitSignaled;
        if (!scheduledViewerRequested) return scheduledWorker == null || workerExited;
        if (scheduledContainmentVerified)
            return workerExited && WaitForExit(WorkerJoinMs);
        int workerExitCode;
        return workerExited && GetExitCodeProcess(scheduledWorker, out workerExitCode) && workerExitCode == 0;
    }

    internal static int RunScheduledWorker(string[] args)
    {
        uint supervisorPid;
        long supervisorCreated;
        if (args.Length != 7 || !uint.TryParse(args[1], NumberStyles.None, CultureInfo.InvariantCulture, out supervisorPid) ||
            supervisorPid == 0 || !long.TryParse(args[2], NumberStyles.None, CultureInfo.InvariantCulture, out supervisorCreated) ||
            supervisorCreated <= 0 || !ValidRunId(args[3]) || !ValidRunId(args[4]) ||
            !ChildSessionProbe.IsSha256Digest(args[5]) || !ChildSessionProbe.IsSha256Digest(args[6]))
            return 1;
        string kit = KitPath();
        string supervisorPath = Path.Combine(kit, SupervisorExecutable);
        string viewerPath = Path.Combine(kit, NativeExecutable);
        if (!string.Equals(Assembly.GetExecutingAssembly().Location, supervisorPath, StringComparison.OrdinalIgnoreCase))
            return 1;
        DirectoryInfo parent = Directory.GetParent(kit);
        VerifyProtected(parent.Parent.FullName, true);
        VerifyProtected(parent.FullName, true);
        VerifyProtected(kit, true);
        VerifyProtected(supervisorPath, false);
        VerifyProtected(viewerPath, false);
        uint session = WTSGetActiveConsoleSessionId();
        if (session == 0 || session == uint.MaxValue) return 1;

        using (FileStream supervisorPin = OpenVerifiedFile(supervisorPath, args[5]))
        using (FileStream viewerPin = OpenVerifiedFile(viewerPath, args[6]))
        using (Process self = Process.GetCurrentProcess())
        using (SafeAccessTokenHandle selfToken = OpenQueryToken(self.SafeHandle))
        using (SafeProcessHandle supervisor = OpenProcess(QueryLimitedAndSynchronize, false, supervisorPid))
        {
            string sid = VerifyToken(selfToken, MediumIntegrity, LimitedToken, false, session);
            long authenticationId = AuthenticationId(selfToken);
            if (supervisor.IsInvalid || GetProcessId(supervisor) != supervisorPid || CreationTime(supervisor) != supervisorCreated ||
                WaitForSingleObject(supervisor, 0) != WaitTimeout ||
                !string.Equals(QueryImage(supervisor), supervisorPath, StringComparison.OrdinalIgnoreCase))
                return 1;
            using (SafeAccessTokenHandle high = OpenQueryToken(supervisor))
                if (!string.Equals(VerifyToken(high, HighIntegrity, FullToken, true, session), sid, StringComparison.Ordinal))
                    return 1;
            using (NamedPipeClientStream control = ConnectWorkerControl(args[3], supervisorPid))
            {
                if (ReadWorkerBytes(control, 1, WorkerStartupMs, supervisor)[0] != WorkerCreate)
                    return 1;
                string command = string.Format(CultureInfo.InvariantCulture,
                    "\"{0}\" --supervised-connect-limited {1} {2} {3} --desktop-1024x768",
                    viewerPath, supervisorPid, supervisorCreated, args[4]);
                return OwnScheduledViewer(control, supervisor, viewerPath, command, session, sid, authenticationId);
            }
        }
    }

    private static int OwnScheduledViewer(NamedPipeClientStream control, SafeProcessHandle supervisor,
        string viewerPath, string command, uint session, string sid, long authenticationId)
    {
        SafeProcessHandle child = null;
        SafeWaitHandle childJob = null;
        bool joined = true;
        bool reported = false;
        try
        {
            childJob = CreateViewerJob();
            using (SafeWaitHandle thread = CreateSuspendedViewer(null, viewerPath, childJob, command, out child))
            {
                bool containsViewer;
                if (!IsProcessInJob(child, childJob, out containsViewer))
                    throw LastCallFailure("scheduled_worker_query_viewer_job");
                uint pid = GetProcessId(child);
                long created = CreationTime(child);
                if (!containsViewer || pid == 0 || created <= 0 ||
                    !string.Equals(QueryImage(child), viewerPath, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidOperationException("The worker's suspended viewer failed process verification.");
                VerifyMediumProcess(child, session, sid, authenticationId);
                SendWorkerReply(control, 0, pid, created, childJob.DangerousGetHandle().ToInt64());
                reported = true;
                if (ReadWorkerBytes(control, 1, WorkerContactMs, supervisor)[0] != WorkerResume)
                    throw new InvalidOperationException("The worker did not receive the exact resume command.");
                uint resumes = ResumeThread(thread);
                if (resumes == uint.MaxValue) throw LastCallFailure("scheduled_worker_resume_viewer");
                if (resumes != 1) throw new InvalidOperationException("The worker viewer did not resume exactly once.");
                Task<int> untilClosed = control.ReadAsync(new byte[1], 0, 1);
                var elapsed = Stopwatch.StartNew();
                while (!untilClosed.IsCompleted && WaitForSingleObject(supervisor, 0) == WaitTimeout &&
                       elapsed.ElapsedMilliseconds < WorkerSupervisionMs)
                    Thread.Sleep(100);
            }
        }
        catch (LimitedViewerCallException error)
        {
            if (!reported) TrySendWorkerError(control, error.NativeErrorCode);
        }
        catch (Exception)
        {
            if (!reported) TrySendWorkerError(control, 13);
        }
        finally
        {
            if (childJob != null) childJob.Dispose();
            if (child != null)
            {
                joined = WaitForSingleObject(child, WorkerJoinMs) == WaitSignaled;
                if (!joined && TerminateProcess(child, 1))
                    joined = WaitForSingleObject(child, WorkerJoinMs) == WaitSignaled;
                child.Dispose();
            }
        }
        // Zero means every possibly created viewer was joined, including an interrupted startup.
        return joined ? 0 : 1;
    }

    private static bool ValidRunId(string text)
    {
        Guid id;
        return Guid.TryParseExact(text, "N", out id) && id != Guid.Empty && id.ToString("N") == text;
    }

    private static string ProcessEvidence(uint pid, long created)
    {
        return pid.ToString(CultureInfo.InvariantCulture) + " " + created.ToString(CultureInfo.InvariantCulture);
    }

    private static NamedPipeClientStream ConnectWorkerControl(string channel, uint supervisorPid)
    {
        const uint readAndWriteData = 0x80000002;
        const uint overlappedIdentification = 0x40110000;
        SafePipeHandle handle = CreateFile(WorkerPipePrefix + channel, readAndWriteData, 0, IntPtr.Zero, 3,
                                         overlappedIdentification, IntPtr.Zero);
        try
        {
            uint peer;
            if (handle.IsInvalid || !GetNamedPipeServerProcessId(handle, out peer) || peer != supervisorPid)
                throw LastCallFailure("scheduled_worker_supervisor_channel");
            NamedPipeClientStream stream = new NamedPipeClientStream(PipeDirection.InOut, true, true, handle);
            handle = null;
            return stream;
        }
        finally { if (handle != null) handle.Dispose(); }
    }

    private static byte[] ReadWorkerBytes(PipeStream pipeStream, int count, int timeout, SafeProcessHandle supervisor)
    {
        var elapsed = Stopwatch.StartNew();
        byte[] bytes = new byte[count];
        for (int received = 0; received < count;)
        {
            Task<int> read = pipeStream.ReadAsync(bytes, received, count - received);
            while (!read.IsCompleted)
            {
                if (elapsed.ElapsedMilliseconds >= timeout ||
                    (supervisor != null && WaitForSingleObject(supervisor, 0) != WaitTimeout))
                    throw new LimitedViewerCallException("scheduled_worker_protocol_timeout", 258);
                Thread.Sleep(50);
            }
            int actual = read.GetAwaiter().GetResult();
            if (actual == 0) throw new EndOfStreamException("The exact worker control channel closed.");
            received += actual;
        }
        return bytes;
    }

    private static void SendWorkerReply(PipeStream pipeStream, int error, uint pid, long created, long jobHandle)
    {
        byte[] bytes = new byte[WorkerReplyBytes];
        Buffer.BlockCopy(BitConverter.GetBytes(error), 0, bytes, 0, 4);
        Buffer.BlockCopy(BitConverter.GetBytes(pid), 0, bytes, 4, 4);
        Buffer.BlockCopy(BitConverter.GetBytes(created), 0, bytes, 8, 8);
        Buffer.BlockCopy(BitConverter.GetBytes(jobHandle), 0, bytes, 16, 8);
        pipeStream.Write(bytes, 0, bytes.Length);
    }

    private static void TrySendWorkerError(PipeStream pipeStream, int error)
    {
        try { SendWorkerReply(pipeStream, error == 0 ? 13 : error, 0, 0, 0); }
        catch (IOException) { }
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool DuplicateHandle(SafeProcessHandle source, IntPtr sourceHandle, SafeProcessHandle target,
                                              out SafeWaitHandle result, uint access, bool inherit, uint options);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool QueryInformationJobObject(SafeWaitHandle job, int infoClass, out JobLimits limits,
                                                        int length, IntPtr returnedLength);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern SafePipeHandle CreateFile(string path, uint access, uint share, IntPtr attributes,
                                                   uint disposition, uint flags, IntPtr template);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetNamedPipeServerProcessId(SafePipeHandle pipe, out uint pid);
}
