using System;
using System.ComponentModel;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.IO.Pipes;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using Microsoft.Win32.SafeHandles;

internal sealed class LimitedViewerCallException : Win32Exception
{
    internal readonly string Stage;

    internal LimitedViewerCallException(string stage, int code) : base(code)
    {
        Stage = stage;
    }
}

internal sealed partial class LimitedNativeViewer : IDisposable
{
    private const int TokenQuery = 0x0008;
    private const int TokenAssignPrimary = 0x0001;
    private const int TokenDuplicate = 0x0002;
    private const int TokenUser = 1;
    private const int TokenType = 8;
    private const int TokenStatistics = 10;
    private const int TokenSessionId = 12;
    private const int TokenElevationType = 18;
    private const int TokenLinkedToken = 19;
    private const int TokenElevation = 20;
    private const int TokenIntegrityLevel = 25;
    private const int PrimaryToken = 1;
    private const int FullToken = 2;
    private const int LimitedToken = 3;
    private const int SecurityImpersonation = 2;
    private const int MediumIntegrity = 0x2000;
    private const int HighIntegrity = 0x3000;
    private const uint CreateSuspended = 0x00000004;
    private const uint CreateUnicodeEnvironment = 0x00000400;
    private const uint ExtendedStartupInfoPresent = 0x00080000;
    private const uint CreateNoWindow = 0x08000000;
    private const int JobExtendedLimitInformation = 9;
    private const uint JobActiveProcessLimit = 0x00000008;
    private const uint JobKillOnClose = 0x00002000;
    private const int JobListAttribute = 0x0002000D;
    private const uint WaitSignaled = 0;
    private const uint WaitTimeout = 258;
    private const uint QueryLimitedAndSynchronize = 0x00101000;
    private const string AdminSecurity = "O:BAD:P(A;;GA;;;SY)(A;;GA;;;BA)";
    private const string NativeExecutable = "RdpNativeHost.exe";
    private const string SupervisorExecutable = "ChildSessionProbe.exe";
    private readonly string runId, journal, desktopOption, executable, consoleSid;
    private readonly uint session;
    private readonly bool useShellToken, useScheduledWorker;
    private readonly byte[] input = new byte[1];
#if BACKSTAGE_E5_FRAME_HOLD
    private readonly byte[] frameTargetBytes = new byte[16];
    private int frameTargetOffset = -1;
#endif
    private FileStream executableLock, supervisorLock;
    private NamedPipeServerStream pipe;
    private IAsyncResult pendingInput;
    private SafeProcessHandle viewer, shell;
    private SafeWaitHandle job;
    private IntPtr shellWindow;
    private uint shellPid;
    private long shellCreated;

    private static string KitPath()
    {
#if BACKSTAGE_E5_NATIVE_X64_DIAGNOSTIC
        const string kit = "E5ChildSessionX64";
#else
        const string kit = "E0ChildSession";
#endif
        return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "BackstageTests", kit);
    }

    public static string RecoveryPath()
    {
        return Path.Combine(KitPath(), "Recovery");
    }

    public LimitedNativeViewer(string runId, string journal, string desktopOption, string[] expectedHashes, uint session,
                               bool useShellToken, bool useScheduledWorker)
    {
        this.runId = runId;
        this.journal = journal;
        this.desktopOption = desktopOption;
        this.session = session;
        this.useShellToken = useShellToken || useScheduledWorker;
        this.useScheduledWorker = useScheduledWorker;
        if (useScheduledWorker) scheduledDigests = (string[])expectedHashes.Clone();
        string kit = KitPath();
        string supervisor = Path.Combine(kit, SupervisorExecutable);
        executable = Path.Combine(kit, NativeExecutable);
        if (!string.Equals(Assembly.GetExecutingAssembly().Location, supervisor, StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("The Limited probe must run from the protected Program Files kit.");
        DirectoryInfo testRoot = Directory.GetParent(kit);
        VerifyProtected(testRoot.Parent.FullName, true);
        VerifyProtected(testRoot.FullName, true);
        VerifyProtected(kit, true);
        VerifyProtected(supervisor, false);
        VerifyProtected(executable, false);
        using (Process self = Process.GetCurrentProcess())
        using (SafeAccessTokenHandle token = OpenQueryToken(self.SafeHandle))
            consoleSid = VerifyToken(token, HighIntegrity, FullToken, true, session);
        if (!string.Equals(consoleSid, ActiveConsoleUser(session), StringComparison.Ordinal))
            throw new InvalidOperationException("The supervisor must be the signed-in console account.");

        supervisorLock = OpenVerifiedFile(supervisor, expectedHashes[0]);
        try
        {
            executableLock = OpenVerifiedFile(executable, expectedHashes[1]);
        }
        catch
        {
            supervisorLock.Dispose();
            throw;
        }
    }

    private static FileStream OpenVerifiedFile(string path, string expectedHash)
    {
        var lockedFile = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read);
        try
        {
            using (var hash = SHA256.Create())
                if (!string.Equals(BitConverter.ToString(hash.ComputeHash(lockedFile)).Replace("-", ""),
                                   expectedHash, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidOperationException("A protected executable digest does not match its external pin.");
            return lockedFile;
        }
        catch { lockedFile.Dispose(); throw; }
    }

    private static void VerifyProtected(string path, bool directory)
    {
        if ((File.GetAttributes(path) & FileAttributes.ReparsePoint) != 0)
            throw new InvalidOperationException("The Limited kit cannot use reparse points.");
        FileSystemSecurity security = directory ? (FileSystemSecurity)Directory.GetAccessControl(path) : File.GetAccessControl(path);
        var owner = (SecurityIdentifier)security.GetOwner(typeof(SecurityIdentifier));
        if (!CanModifyKit(owner))
            throw new InvalidOperationException("The Limited kit owner is not a system administrator.");
        const FileSystemRights modification = FileSystemRights.Write | FileSystemRights.Delete |
            FileSystemRights.DeleteSubdirectoriesAndFiles | FileSystemRights.ChangePermissions | FileSystemRights.TakeOwnership;
        foreach (FileSystemAccessRule rule in security.GetAccessRules(true, true, typeof(SecurityIdentifier)))
            if (rule.AccessControlType == AccessControlType.Allow && (rule.PropagationFlags & PropagationFlags.InheritOnly) == 0 &&
                (rule.FileSystemRights & modification) != 0 && !CanModifyKit((SecurityIdentifier)rule.IdentityReference))
                throw new InvalidOperationException("The Limited kit is writable by an untrusted principal.");
    }

    private static bool CanModifyKit(SecurityIdentifier sid)
    {
        return sid.IsWellKnown(WellKnownSidType.LocalSystemSid) || sid.IsWellKnown(WellKnownSidType.BuiltinAdministratorsSid) ||
               sid.Value == "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
    }

    public static void CreateRecoveryDirectory(string directory)
    {
        var admins = new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid, null);
        var users = new SecurityIdentifier(WellKnownSidType.BuiltinUsersSid, null);
        var system = new SecurityIdentifier(WellKnownSidType.LocalSystemSid, null);
        var security = new DirectorySecurity();
        security.SetOwner(admins);
        security.SetAccessRuleProtection(true, false);
        const InheritanceFlags inherit = InheritanceFlags.ContainerInherit | InheritanceFlags.ObjectInherit;
        security.AddAccessRule(new FileSystemAccessRule(admins, FileSystemRights.FullControl, inherit, PropagationFlags.None, AccessControlType.Allow));
        security.AddAccessRule(new FileSystemAccessRule(system, FileSystemRights.FullControl, inherit, PropagationFlags.None, AccessControlType.Allow));
        security.AddAccessRule(new FileSystemAccessRule(users, FileSystemRights.ListDirectory | FileSystemRights.ReadAttributes, AccessControlType.Allow));
        Directory.CreateDirectory(directory, security);
        VerifyProtected(directory, true);
    }

    public void Launch()
    {
        if (useScheduledWorker)
        {
            LaunchScheduledWorker();
            return;
        }
        pipe = OpenPipe(consoleSid, runId);
        job = CreateViewerJob();
        using (Process self = Process.GetCurrentProcess())
        using (SafeAccessTokenHandle token = SelectMediumToken(self.SafeHandle))
        {
            string arguments = string.Format(CultureInfo.InvariantCulture, "\"{0}\" --supervised-connect-limited {1} {2} {3}",
                                             executable, self.Id, self.StartTime.ToUniversalTime().ToFileTimeUtc(), runId);
            if (desktopOption != null) arguments += " " + desktopOption;
            long authId = AuthenticationId(token);
            VerifyShellStillCurrent();
            using (SafeWaitHandle thread = CreateSuspendedViewer(token, executable, job, arguments, out viewer))
            {
                uint expectedPid = GetProcessId(viewer);
                if (expectedPid == 0) throw LastCallFailure("limited_get_launched_process_id");
                bool inJob;
                if (!IsProcessInJob(viewer, job, out inJob)) throw LastCallFailure("limited_query_launched_process_job");
                if (!inJob || !string.Equals(QueryImage(viewer), executable, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidOperationException("The suspended viewer's process, image, or job could not be verified.");
                using (SafeAccessTokenHandle actual = OpenQueryToken(viewer))
                {
                    if (!string.Equals(VerifyToken(actual, MediumIntegrity, LimitedToken, false, session), consoleSid, StringComparison.Ordinal) ||
                        AuthenticationId(actual) != authId)
                        throw new InvalidOperationException("The viewer token does not match the linked console logon.");
                }
                Record("limited-process.txt", expectedPid.ToString(CultureInfo.InvariantCulture) + " " +
                       CreationTime(viewer).ToString(CultureInfo.InvariantCulture));
                IAsyncResult waiting = pipe.BeginWaitForConnection(null, null);
                using (waiting.AsyncWaitHandle)
                {
                    VerifyShellStillCurrent();
                    uint previousSuspendCount = ResumeThread(thread);
                    if (previousSuspendCount == uint.MaxValue) throw LastCallFailure("limited_resume_viewer_thread");
                    if (previousSuspendCount != 1)
                        throw new InvalidOperationException("The verified suspended viewer could not be resumed exactly once.");
                    Resumed = true;
                    if (!waiting.AsyncWaitHandle.WaitOne(35000))
                        throw new TimeoutException("The verified Limited viewer did not open its channel.");
                    pipe.EndWaitForConnection(waiting);
                    uint peerPid;
                    if (!GetNamedPipeClientProcessId(pipe.SafePipeHandle, out peerPid))
                        throw LastCallFailure("limited_get_viewer_pipe_client_pid");
                    if (peerPid != expectedPid || HasExited)
                        throw new InvalidOperationException("The channel peer is not the exact launched process.");
                }
            }
        }
        pendingInput = pipe.BeginRead(input, 0, input.Length, null, null);
    }

    private SafeAccessTokenHandle SelectMediumToken(SafeProcessHandle supervisor)
    {
        using (SafeAccessTokenHandle high = OpenQueryToken(supervisor))
        using (SafeAccessTokenHandle source = QueryLinkedToken(high))
        {
            if (useShellToken) return OpenShellMediumToken(source);
            return DuplicateMediumToken(source, "limited_duplicate_linked_token");
        }
    }

    private static SafeAccessTokenHandle QueryLinkedToken(SafeAccessTokenHandle high)
    {
        int length;
        IntPtr linked;
        if (!GetTokenInformation(high, TokenLinkedToken, out linked, IntPtr.Size, out length))
            throw LastCallFailure("limited_get_linked_token");
        if (linked == IntPtr.Zero) throw new InvalidOperationException("The linked token is unavailable.");
        return new SafeAccessTokenHandle(linked);
    }

    private SafeAccessTokenHandle OpenShellMediumToken(SafeAccessTokenHandle linkedReference)
    {
        using (SafeAccessTokenHandle token = QueryShellMediumToken(linkedReference, true))
            return DuplicateMediumToken(token, "limited_duplicate_shell_token");
    }

    private SafeAccessTokenHandle QueryShellMediumToken(SafeAccessTokenHandle linkedReference, bool forDuplication)
    {
        VerifyMediumAccount(linkedReference);
        long expectedLogon = AuthenticationId(linkedReference);
        shellWindow = GetShellWindow();
        if (shellWindow == IntPtr.Zero) throw new InvalidOperationException("The active console has no shell window.");
        if (GetWindowThreadProcessId(shellWindow, out shellPid) == 0 || shellPid == 0)
            throw LastCallFailure("limited_get_shell_window_process_id");
        shell = OpenProcess(QueryLimitedAndSynchronize, false, shellPid);
        if (shell.IsInvalid) throw LastCallFailure("limited_open_shell_process");
        uint actualPid = GetProcessId(shell);
        if (actualPid == 0) throw LastCallFailure("limited_get_shell_process_id");
        if (actualPid != shellPid) throw new InvalidOperationException("The shell process identity changed.");
        shellCreated = CreationTime(shell);
        if (shellCreated <= 0) throw new InvalidOperationException("The shell creation identity is unavailable.");
        string windows = Environment.GetFolderPath(Environment.SpecialFolder.Windows);
        string explorer = Path.Combine(windows, "explorer.exe");
        if (!string.Equals(QueryImage(shell), explorer, StringComparison.OrdinalIgnoreCase) ||
            !SfcIsFileProtected(IntPtr.Zero, explorer))
            throw new InvalidOperationException("The console shell is not the protected Windows Explorer image.");
        VerifyProtected(windows, true);
        VerifyProtected(explorer, false);
        VerifyShellStillCurrent();

        SafeAccessTokenHandle token;
        if (!OpenProcessToken(shell, TokenQuery | (forDuplication ? TokenDuplicate : 0), out token))
            throw LastCallFailure("limited_open_shell_process_token");
        try
        {
            VerifyMediumAccount(token);
            if (TokenNumber(token, TokenType) != PrimaryToken || AuthenticationId(token) != expectedLogon)
                throw new InvalidOperationException("The shell token does not match the linked interactive logon.");
            return token;
        }
        catch { token.Dispose(); throw; }
    }

    private SafeAccessTokenHandle DuplicateMediumToken(SafeAccessTokenHandle source, string stage)
    {
        SafeAccessTokenHandle primary;
        if (!DuplicateTokenEx(source, TokenQuery | TokenAssignPrimary | TokenDuplicate, IntPtr.Zero,
                              SecurityImpersonation, PrimaryToken, out primary))
            throw LastCallFailure(stage);
        try
        {
            VerifyMediumAccount(primary);
            if (TokenNumber(primary, TokenType) != PrimaryToken || AuthenticationId(primary) != AuthenticationId(source))
                throw new InvalidOperationException("The worker token differs from its selected console logon.");
            return primary;
        }
        catch { primary.Dispose(); throw; }
    }

    private void VerifyMediumAccount(SafeAccessTokenHandle token)
    {
        if (TokenNumber(token, TokenElevationType) != LimitedToken || TokenNumber(token, TokenElevation) != 0 ||
            TokenNumber(token, TokenSessionId) != session || IntegrityLevel(token) != MediumIntegrity ||
            !string.Equals(TokenUserSid(token), consoleSid, StringComparison.Ordinal))
            throw new InvalidOperationException("The token is not the unelevated medium token for the active console account.");
    }

    private void VerifyShellStillCurrent()
    {
        if (!useShellToken) return;
        uint currentPid;
        if (shellWindow == IntPtr.Zero || GetShellWindow() != shellWindow ||
            GetWindowThreadProcessId(shellWindow, out currentPid) == 0 || currentPid != shellPid ||
            WaitForSingleObject(shell, 0) != WaitTimeout || CreationTime(shell) != shellCreated ||
            WTSGetActiveConsoleSessionId() != session)
            throw new InvalidOperationException("The selected console shell changed before viewer authorization.");
    }

    public void VerifyBeforeConnect()
    {
        VerifyShellStillCurrent();
        if (useScheduledWorker) VerifyScheduledPair();
    }

    private static SafeWaitHandle CreateViewerJob()
    {
        SafeWaitHandle handle = CreateJobObject(IntPtr.Zero, null);
        if (handle.IsInvalid)
        {
            int error = Marshal.GetLastWin32Error();
            handle.Dispose();
            throw new LimitedViewerCallException("limited_create_viewer_job", error);
        }
        var information = new JobLimits();
        information.Basic.LimitFlags = JobActiveProcessLimit | JobKillOnClose;
        information.Basic.ActiveProcessLimit = 1;
        if (SetInformationJobObject(handle, JobExtendedLimitInformation, ref information, Marshal.SizeOf(typeof(JobLimits))))
            return handle;
        int result = Marshal.GetLastWin32Error();
        handle.Dispose();
        throw new LimitedViewerCallException("limited_set_viewer_job_limits", result);
    }

    private static SafeWaitHandle CreateSuspendedViewer(SafeAccessTokenHandle token, string executable, SafeWaitHandle job,
                                                        string arguments, out SafeProcessHandle viewer)
    {
        IntPtr attributeBytes = IntPtr.Zero;
        InitializeProcThreadAttributeList(IntPtr.Zero, 1, 0, ref attributeBytes);
        if (attributeBytes == IntPtr.Zero) throw LastCallFailure("limited_size_process_attribute_list");
        IntPtr attributes = Marshal.AllocHGlobal(attributeBytes);
        IntPtr jobList = IntPtr.Zero;
        IntPtr environment = IntPtr.Zero;
        bool initialized = false;
        try
        {
            initialized = InitializeProcThreadAttributeList(attributes, 1, 0, ref attributeBytes);
            if (!initialized) throw LastCallFailure("limited_initialize_process_attribute_list");
            jobList = Marshal.AllocHGlobal(IntPtr.Size);
            Marshal.WriteIntPtr(jobList, job.DangerousGetHandle());
            if (!UpdateProcThreadAttribute(attributes, 0, (IntPtr)JobListAttribute, jobList, (IntPtr)IntPtr.Size,
                                           IntPtr.Zero, IntPtr.Zero))
                throw LastCallFailure("limited_bind_job_process_attribute");
            if (token != null && !CreateEnvironmentBlock(out environment, token, false))
                throw LastCallFailure("limited_create_viewer_environment");
            var startup = new StartupInfoEx();
            startup.Startup.Size = Marshal.SizeOf(typeof(StartupInfoEx));
            startup.Startup.Desktop = @"winsta0\default";
            startup.Attributes = attributes;
            ProcessInformation created;
            const uint flags = CreateSuspended | CreateUnicodeEnvironment | ExtendedStartupInfoPresent | CreateNoWindow;
            var command = new StringBuilder(arguments);
            string directory = Path.GetDirectoryName(executable);
            bool success = token == null ?
                CreateProcess(executable, command, IntPtr.Zero, IntPtr.Zero, false, flags, IntPtr.Zero, directory, ref startup, out created) :
                CreateProcessAsUser(token, executable, command, IntPtr.Zero, IntPtr.Zero,
                                    false, flags, environment, directory, ref startup, out created);
            if (!success)
                throw LastCallFailure(token == null ? "scheduled_worker_create_process" : "limited_create_process_as_user");
            viewer = new SafeProcessHandle(created.Process, true);
            return new SafeWaitHandle(created.Thread, true);
        }
        finally
        {
            if (environment != IntPtr.Zero) DestroyEnvironmentBlock(environment);
            if (initialized) DeleteProcThreadAttributeList(attributes);
            if (jobList != IntPtr.Zero) Marshal.FreeHGlobal(jobList);
            Marshal.FreeHGlobal(attributes);
        }
    }

    public bool ProcessCreated { get { return viewer != null || scheduledViewerRequested; } }
    public bool Resumed { get; private set; }
    public bool HasExited { get { return WaitForExit(0); } }

    public int ExitCode
    {
        get
        {
            int result;
            if (!HasExited) throw new InvalidOperationException("The viewer has not exited.");
            if (!GetExitCodeProcess(viewer, out result)) throw LastCallFailure("limited_get_viewer_exit_code");
            return result;
        }
    }

    public bool WaitForExit(int milliseconds)
    {
        uint result = WaitForSingleObject(viewer, checked((uint)milliseconds));
        if (result == WaitSignaled) return true;
        if (result == WaitTimeout) return false;
        throw LastCallFailure("limited_wait_for_viewer_process");
    }

    public int ReadStatus()
    {
        if (!pendingInput.IsCompleted) return 0;
        if (pipe.EndRead(pendingInput) == 0) return -1;
        int status = input[0];
        pendingInput = pipe.BeginRead(input, 0, input.Length, null, null);
#if BACKSTAGE_E5_FRAME_HOLD
        if (frameTargetOffset >= 0)
        {
            frameTargetBytes[frameTargetOffset++] = (byte)status;
            if (frameTargetOffset < frameTargetBytes.Length) return 0;
            frameTargetOffset = -1;
            return 'W';
        }
        if (status == 'W')
        {
            frameTargetOffset = 0;
            return 0;
        }
#endif
        return status;
    }

#if BACKSTAGE_E5_FRAME_HOLD
    internal E5FrameTarget GetFrameTarget()
    {
        IntPtr window;
        int width, height;
        if (!E5FrameTarget.Decode(frameTargetBytes, out window, out width, out height))
            throw new InvalidOperationException("Invalid viewer frame target descriptor.");
        uint windowPid;
        uint windowThread = GetWindowThreadProcessId(window, out windowPid);
        if (windowThread == 0 || windowPid != GetProcessId(viewer))
            throw new InvalidOperationException("The reported window is not owned by the pinned viewer.");
        var target = new E5FrameTarget(viewer, windowPid, CreationTime(viewer), window, windowThread, width, height,
                                       OpenChildRendezvous, runId, StartVisibleProof);
        VerifyFrameTarget(target);
        return target;
    }

    internal void VerifyFrameTarget(E5FrameTarget target)
    {
        VerifyBeforeConnect();
        uint pid;
        FrameClientRect area;
        if (target.Process != viewer || target.Pid == 0 || target.Pid != GetProcessId(viewer) ||
            target.Created <= 0 || target.Created != CreationTime(viewer) || HasExited ||
            GetWindowThreadProcessId(target.Window, out pid) != target.WindowThread || pid != target.Pid ||
            !GetClientRect(target.Window, out area) || area.Left != 0 || area.Top != 0 ||
            area.Right != target.Width || area.Bottom != target.Height)
            throw new InvalidOperationException("The pinned viewer frame target changed.");
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct FrameClientRect { internal int Left, Top, Right, Bottom; }

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool GetClientRect(IntPtr window, out FrameClientRect area);
#endif

    public void Send(byte command)
    {
        if (HasExited) throw new InvalidOperationException("The verified Limited viewer has exited.");
        if (command == (byte)'C') VerifyBeforeConnect();
        pipe.WriteByte(command);
        pipe.Flush();
    }

    public bool Stop()
    {
        if (useScheduledWorker) return StopScheduledWorker();
        if (viewer == null || HasExited) return true;
        if (!TerminateProcess(viewer, 1) && !HasExited) return false;
        return WaitForExit(10000);
    }

    private void Record(string name, string value)
    {
        using (var file = new FileStream(Path.Combine(journal, name), FileMode.CreateNew, FileAccess.Write, FileShare.Read))
        {
            byte[] bytes = Encoding.ASCII.GetBytes(value + "\n");
            file.Write(bytes, 0, bytes.Length);
            file.Flush(true);
        }
    }

    public void Dispose()
    {
        if (job != null) job.Dispose();
        if (pipe != null) pipe.Dispose();
        if (schedulerPipe != null) schedulerPipe.Dispose();
        if (scheduledWorker != null) scheduledWorker.Dispose();
        if (viewer != null) viewer.Dispose();
        if (shell != null) shell.Dispose();
        executableLock.Dispose();
        supervisorLock.Dispose();
    }

    private static string QueryImage(SafeProcessHandle process)
    {
        var path = new StringBuilder(32768);
        int length = path.Capacity;
        if (!QueryFullProcessImageName(process, 0, path, ref length)) throw LastCallFailure("limited_query_process_image");
        return path.ToString();
    }

    private static long CreationTime(SafeProcessHandle process)
    {
        long creation, exit, kernel, user;
        if (!GetProcessTimes(process, out creation, out exit, out kernel, out user)) throw LastCallFailure("limited_get_process_times");
        return creation;
    }

    private static SafeAccessTokenHandle OpenQueryToken(SafeProcessHandle process)
    {
        SafeAccessTokenHandle token;
        if (!OpenProcessToken(process, TokenQuery, out token)) throw LastCallFailure("limited_open_query_process_token");
        return token;
    }

    private static int TokenNumber(SafeAccessTokenHandle token, int field)
    {
        int result, size;
        if (!GetTokenInformation(token, field, out result, sizeof(int), out size)) throw LastCallFailure(TokenStage(field));
        return result;
    }

    public static bool CurrentTokenIsUnelevatedMedium()
    {
        using (Process self = Process.GetCurrentProcess())
        using (SafeAccessTokenHandle token = OpenQueryToken(self.SafeHandle))
            return TokenNumber(token, TokenElevation) == 0 && IntegrityLevel(token) == MediumIntegrity;
    }

    private static string VerifyToken(SafeAccessTokenHandle token, int expectedIntegrity, int elevationType, bool elevated, uint session)
    {
        if (TokenNumber(token, TokenType) != PrimaryToken || TokenNumber(token, TokenElevationType) != elevationType ||
            (TokenNumber(token, TokenElevation) != 0) != elevated || TokenNumber(token, TokenSessionId) != session)
            throw new InvalidOperationException("The process token type, elevation, or console session differs from the expected token.");
        if (IntegrityLevel(token) != expectedIntegrity)
            throw new InvalidOperationException("The process token does not have the configured integrity.");
        return TokenUserSid(token);
    }

    private static string TokenUserSid(SafeAccessTokenHandle token)
    {
        IntPtr user = TokenBuffer(token, TokenUser);
        try { return new SecurityIdentifier(Marshal.ReadIntPtr(user)).Value; }
        finally { Marshal.FreeHGlobal(user); }
    }

    private static int IntegrityLevel(SafeAccessTokenHandle token)
    {
        IntPtr info = TokenBuffer(token, TokenIntegrityLevel);
        try
        {
            IntPtr sid = Marshal.ReadIntPtr(info);
            if (!IsValidSid(sid)) throw new InvalidOperationException("The integrity SID is invalid.");
            int count = Marshal.ReadByte(GetSidSubAuthorityCount(sid));
            if (count < 1) throw new InvalidOperationException("The process integrity SID has no subauthority.");
            return Marshal.ReadInt32(GetSidSubAuthority(sid, count - 1));
        }
        finally { Marshal.FreeHGlobal(info); }
    }

    private static long AuthenticationId(SafeAccessTokenHandle token)
    {
        IntPtr information = TokenBuffer(token, TokenStatistics);
        try
        {
            // TOKEN_STATISTICS begins with TokenId (LUID) followed by AuthenticationId (LUID).
            return Marshal.ReadInt64(information, sizeof(long));
        }
        finally { Marshal.FreeHGlobal(information); }
    }

    private static IntPtr TokenBuffer(SafeAccessTokenHandle token, int field)
    {
        int size;
        GetTokenInformation(token, field, IntPtr.Zero, 0, out size);
        if (size <= 0 || size > 65536) throw LastCallFailure(TokenStage(field));
        IntPtr value = Marshal.AllocHGlobal(size);
        if (GetTokenInformation(token, field, value, size, out size)) return value;
        int error = Marshal.GetLastWin32Error();
        Marshal.FreeHGlobal(value);
        throw new LimitedViewerCallException(TokenStage(field), error);
    }

    private static string TokenStage(int field)
    {
        return "limited_query_token_information_" + field.ToString(CultureInfo.InvariantCulture);
    }

    private static LimitedViewerCallException LastCallFailure(string stage)
    {
        return new LimitedViewerCallException(stage, Marshal.GetLastWin32Error());
    }

    private static string ActiveConsoleUser(uint session)
    {
        const int User = 5, Domain = 7;
        string name = SessionString(session, User);
        string domain = SessionString(session, Domain);
        if (string.IsNullOrEmpty(domain) || string.IsNullOrEmpty(name))
            throw new InvalidOperationException("The signed-in WTS account could not be identified.");
        return ((SecurityIdentifier)new NTAccount(domain, name).Translate(typeof(SecurityIdentifier))).Value;
    }

    private static string SessionString(uint session, int field)
    {
        IntPtr value;
        int size;
        if (!WTSQuerySessionInformation(IntPtr.Zero, session, field, out value, out size)) throw LastCallFailure("limited_query_console_user");
        try { return size > 0 ? Marshal.PtrToStringUni(value) : null; }
        finally { WTSFreeMemory(value); }
    }

    private static NamedPipeServerStream OpenPipe(string sid, string runId)
    {
        return OpenLocalPipe(sid, @"\\.\pipe\Backstage.E0.ChildSession." + runId);
    }

    private static NamedPipeServerStream OpenLocalPipe(string sid, string name)
    {
        const uint DuplexOverlappedFirstInstance = 0x40080003;
        const uint RejectRemoteClients = 0x08;
        var descriptor = new RawSecurityDescriptor(AdminSecurity + "(A;;0x12008b;;;" + sid + ")S:(ML;;NW;;;ME)");
        var bytes = new byte[descriptor.BinaryLength];
        descriptor.GetBinaryForm(bytes, 0);
        var pinned = GCHandle.Alloc(bytes, GCHandleType.Pinned);
        try
        {
            var security = new SecurityAttributes { Length = Marshal.SizeOf(typeof(SecurityAttributes)), Descriptor = pinned.AddrOfPinnedObject() };
            SafePipeHandle handle = CreateNamedPipe(name,
                                                  DuplexOverlappedFirstInstance, RejectRemoteClients, 1, 64, 64, 0, ref security);
            if (handle.IsInvalid)
            {
                int error = Marshal.GetLastWin32Error();
                handle.Dispose();
                throw new LimitedViewerCallException("limited_create_viewer_pipe", error);
            }
            try { return new NamedPipeServerStream(PipeDirection.InOut, true, false, handle); }
            catch { handle.Dispose(); throw; }
        }
        finally { pinned.Free(); }
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct SecurityAttributes
    {
        public int Length;
        public IntPtr Descriptor;
        public int InheritHandle;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct StartupInfo
    {
        public int Size;
        public string Reserved, Desktop, Title;
        public int X, Y, Width, Height, XChars, YChars, Fill, Flags;
        public short ShowWindow, ReservedBytes;
        public IntPtr ReservedData, StandardInput, StandardOutput, StandardError;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct StartupInfoEx
    {
        public StartupInfo Startup;
        public IntPtr Attributes;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessInformation
    {
        public IntPtr Process, Thread;
        public uint ProcessId, ThreadId;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct BasicJobLimits
    {
        public long ProcessTime, JobTime;
        public uint LimitFlags;
        public UIntPtr MinimumWorkingSet, MaximumWorkingSet;
        public uint ActiveProcessLimit;
        public UIntPtr Affinity;
        public uint PriorityClass, SchedulingClass;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct JobLimits
    {
        public BasicJobLimits Basic;
        public ulong ReadOperations, WriteOperations, OtherOperations, ReadBytes, WriteBytes, OtherBytes;
        public UIntPtr ProcessMemory, JobMemory, PeakProcessMemory, PeakJobMemory;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern SafeWaitHandle CreateJobObject(IntPtr attributes, string name);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool SetInformationJobObject(SafeWaitHandle job, int informationClass, ref JobLimits limits, int length);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool IsProcessInJob(SafeProcessHandle process, SafeWaitHandle job, out bool result);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool InitializeProcThreadAttributeList(IntPtr attributes, int count, uint flags, ref IntPtr size);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool UpdateProcThreadAttribute(IntPtr attributes, uint flags, IntPtr attribute, IntPtr value,
                                                        IntPtr size, IntPtr previous, IntPtr outputSize);
    [DllImport("kernel32.dll")]
    private static extern void DeleteProcThreadAttributeList(IntPtr attributes);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint ResumeThread(SafeWaitHandle thread);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint GetProcessId(SafeProcessHandle process);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern SafeProcessHandle OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll")]
    private static extern uint WTSGetActiveConsoleSessionId();
    [DllImport("user32.dll")]
    private static extern IntPtr GetShellWindow();
    [DllImport("user32.dll", SetLastError = true)]
    private static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
    [DllImport("sfc.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    private static extern bool SfcIsFileProtected(IntPtr rpc, string path);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetProcessTimes(SafeProcessHandle process, out long creation, out long exit, out long kernel, out long user);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint WaitForSingleObject(SafeProcessHandle process, uint milliseconds);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetExitCodeProcess(SafeProcessHandle process, out int code);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool TerminateProcess(SafeProcessHandle process, uint code);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern SafePipeHandle CreateNamedPipe(string name, uint openMode, uint pipeMode, uint instances,
                                                        uint outputBufferSize, uint inputBufferSize, uint timeout, ref SecurityAttributes attributes);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetNamedPipeClientProcessId(SafePipeHandle pipe, out uint pid);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool QueryFullProcessImageName(SafeProcessHandle process, int flags, StringBuilder path, ref int size);
    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool OpenProcessToken(SafeProcessHandle process, int access, out SafeAccessTokenHandle token);
    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool GetTokenInformation(SafeAccessTokenHandle token, int field, out int value, int size, out int length);
    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool GetTokenInformation(SafeAccessTokenHandle token, int field, out IntPtr value, int size, out int length);
    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool GetTokenInformation(SafeAccessTokenHandle token, int field, IntPtr value, int size, out int length);
    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CreateProcessAsUser(SafeAccessTokenHandle token, string application, StringBuilder command,
        IntPtr processAttributes, IntPtr threadAttributes, bool inheritHandles, uint creationFlags, IntPtr environment,
        string directory, ref StartupInfoEx startup, out ProcessInformation created);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CreateProcess(string application, StringBuilder command,
        IntPtr processAttributes, IntPtr threadAttributes, bool inheritHandles, uint creationFlags, IntPtr environment,
        string directory, ref StartupInfoEx startup, out ProcessInformation created);
    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool DuplicateTokenEx(SafeAccessTokenHandle source, int access, IntPtr attributes,
                                                int impersonationLevel, int type, out SafeAccessTokenHandle target);
    [DllImport("advapi32.dll")]
    private static extern bool IsValidSid(IntPtr sid);
    [DllImport("advapi32.dll")]
    private static extern IntPtr GetSidSubAuthorityCount(IntPtr sid);
    [DllImport("advapi32.dll")]
    private static extern IntPtr GetSidSubAuthority(IntPtr sid, int index);
    [DllImport("userenv.dll", SetLastError = true)]
    private static extern bool CreateEnvironmentBlock(out IntPtr environment, SafeAccessTokenHandle token, bool inherit);
    [DllImport("userenv.dll")]
    private static extern bool DestroyEnvironmentBlock(IntPtr environment);
    [DllImport("wtsapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool WTSQuerySessionInformation(IntPtr server, uint session, int field, out IntPtr value, out int size);
    [DllImport("wtsapi32.dll")]
    private static extern void WTSFreeMemory(IntPtr buffer);
}
