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
using System.Threading;
using Microsoft.Win32.SafeHandles;

internal sealed class LimitedNativeViewer : IDisposable
{
    private const int InteractiveToken = 3;
    private const int LimitedRunLevel = 0;
    private const int UseSessionId = 4;
    private const int CreateOnlyWithoutPrincipalAce = 0x12;
    private const int ExecAction = 0;
    private const int TokenQuery = 0x0008;
    private const int TokenElevation = 20;
    private const int TokenIntegrityLevel = 25;
    private const int MediumIntegrity = 0x2000;
    private const int HighIntegrity = 0x3000;
    private const int FileNotFound = unchecked((int)0x80070002);
    private const string TaskSecurity = "O:BAD:P(A;;GA;;;SY)(A;;GA;;;BA)";
    private const string NativeExecutable = "RdpNativeHost.exe";
    private const string SupervisorExecutable = "ChildSessionProbe.exe";
    private readonly string runId, taskName, journal, desktopOption, executable, consoleSid;
    private readonly uint session;
    private readonly byte[] input = new byte[1];
    private FileStream executableLock;
    private NamedPipeServerStream pipe;
    private IAsyncResult pendingInput;
    private object folder, task, instance;
    private bool registrationAttempted;
    private Process viewer;

    private static string KitPath()
    {
        return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "BackstageTests", "E0ChildSession");
    }

    public static string RecoveryPath()
    {
        return Path.Combine(KitPath(), "Recovery");
    }

    public LimitedNativeViewer(string runId, string journal, string desktopOption, string expectedHash, uint session)
    {
        this.runId = runId;
        this.journal = journal;
        this.desktopOption = desktopOption;
        this.session = session;
        taskName = "Backstage E0 Limited " + runId;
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
            consoleSid = QueryToken(self, HighIntegrity, true);
        if (!string.Equals(consoleSid, ActiveConsoleUser(session), StringComparison.Ordinal))
            throw new InvalidOperationException("The supervisor must be the signed-in console account.");

        executableLock = new FileStream(executable, FileMode.Open, FileAccess.Read, FileShare.Read);
        try
        {
            using (var hash = SHA256.Create())
                if (!string.Equals(BitConverter.ToString(hash.ComputeHash(executableLock)).Replace("-", ""),
                                   expectedHash, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidOperationException("The native viewer digest does not match the external pin.");
        }
        catch
        {
            executableLock.Dispose();
            throw;
        }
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
        pipe = OpenPipe(consoleSid, runId);
        object scheduler = Activator.CreateInstance(Type.GetTypeFromProgID("Schedule.Service", true));
        Call(scheduler, "Connect", null, null, null, null);
        folder = Call(scheduler, "GetFolder", @"\");
        object definition = Call(scheduler, "NewTask", 0);
        Set(Get(definition, "RegistrationInfo"), "Source", taskName);
        object principal = Get(definition, "Principal");
        Set(principal, "UserId", consoleSid);
        Set(principal, "LogonType", InteractiveToken);
        Set(principal, "RunLevel", LimitedRunLevel);
        object settings = Get(definition, "Settings");
        Set(settings, "ExecutionTimeLimit", "PT2M");
        Set(settings, "MultipleInstances", 2); // TASK_INSTANCES_IGNORE_NEW
        Set(settings, "DisallowStartIfOnBatteries", false);
        Set(settings, "StopIfGoingOnBatteries", false);
        object action = Call(Get(definition, "Actions"), "Create", ExecAction);
        Set(action, "Path", executable);
        Set(action, "WorkingDirectory", Path.GetDirectoryName(executable));
        using (Process self = Process.GetCurrentProcess())
        {
            string arguments = string.Format(CultureInfo.InvariantCulture, "--supervised-connect-limited {0} {1} {2}",
                                             self.Id, self.StartTime.ToUniversalTime().ToFileTimeUtc(), runId);
            Set(action, "Arguments", desktopOption == null ? arguments : arguments + " " + desktopOption);
        }

        Record("limited-task.txt", taskName);
        registrationAttempted = true;
        task = Call(folder, "RegisterTaskDefinition", taskName, definition, CreateOnlyWithoutPrincipalAce,
                    consoleSid, null, InteractiveToken, TaskSecurity);
        VerifyTask(task);

        IAsyncResult waiting = pipe.BeginWaitForConnection(null, null);
        using (waiting.AsyncWaitHandle)
        {
            DateTime launch = DateTime.UtcNow;
            instance = Call(task, "RunEx", null, UseSessionId, checked((int)session), null);
            Guid instanceId = Guid.Parse((string)Get(instance, "InstanceGuid"));
            Record("limited-instance.txt", instanceId.ToString("D"));
            if (!waiting.AsyncWaitHandle.WaitOne(35000)) throw new TimeoutException("The Limited viewer did not open its channel.");
            pipe.EndWaitForConnection(waiting);

            uint pid;
            if (!GetNamedPipeClientProcessId(pipe.SafePipeHandle, out pid)) throw new Win32Exception();
            viewer = Process.GetProcessById(checked((int)pid));
            DateTime started = viewer.StartTime.ToUniversalTime();
            if (viewer.HasExited || viewer.SessionId != session || started < launch ||
                !string.Equals(QueryImage(viewer), executable, StringComparison.OrdinalIgnoreCase) ||
                !string.Equals(QueryToken(viewer, MediumIntegrity, false), consoleSid, StringComparison.Ordinal))
                throw new InvalidOperationException("The Limited viewer process identity or token could not be verified.");
            Record("limited-process.txt", pid.ToString(CultureInfo.InvariantCulture) + " " +
                   started.ToFileTimeUtc().ToString(CultureInfo.InvariantCulture));
        }
        pendingInput = pipe.BeginRead(input, 0, input.Length, null, null);
    }

    public bool HasExited { get { return viewer.HasExited; } }
    public int ExitCode { get { return viewer.ExitCode; } }
    public bool WaitForExit(int milliseconds) { return viewer.WaitForExit(milliseconds); }

    public int ReadStatus()
    {
        if (!pendingInput.IsCompleted) return 0;
        if (pipe.EndRead(pendingInput) == 0) return -1;
        int status = input[0];
        pendingInput = pipe.BeginRead(input, 0, input.Length, null, null);
        return status;
    }

    public void Send(byte command)
    {
        if (viewer.HasExited) throw new InvalidOperationException("The verified Limited viewer has exited.");
        pipe.WriteByte(command);
        pipe.Flush();
    }

    public bool StopAndRemove()
    {
        if (!registrationAttempted) return true;
        if (task == null) return false;
        VerifyTask(Call(folder, "GetTask", taskName));
        if (InstanceCount() != 0)
        {
            if (instance == null) return false;
            try { Call(instance, "Stop"); }
            catch (Exception)
            {
                // The scheduler may report that the exact instance exited between the count and Stop.
                if (InstanceCount() != 0 || (viewer != null && !viewer.HasExited)) throw;
            }
        }
        var timeout = Stopwatch.StartNew();
        while (InstanceCount() != 0 || (viewer != null && !viewer.HasExited))
        {
            if (timeout.ElapsedMilliseconds >= 10000) return false;
            Thread.Sleep(50);
        }
        Call(folder, "DeleteTask", taskName, 0);
        try { Call(folder, "GetTask", taskName); }
        catch (TargetInvocationException error)
        {
            if (error.InnerException != null && error.InnerException.HResult == FileNotFound) return true;
            throw;
        }
        catch (COMException error)
        {
            if (error.HResult == FileNotFound) return true;
            throw;
        }
        return false;
    }

    private void VerifyTask(object registered)
    {
        if ((string)Get(registered, "Path") != "\\" + taskName ||
            (string)Get(Get(Get(registered, "Definition"), "RegistrationInfo"), "Source") != taskName)
            throw new InvalidOperationException("The registered Limited task identity differs from the owned task.");
    }

    private int InstanceCount() { return (int)Get(Call(task, "GetInstances", 0), "Count"); }

    private void Record(string name, string value)
    {
        using (var file = new FileStream(Path.Combine(journal, name), FileMode.CreateNew, FileAccess.Write, FileShare.Read))
        {
            byte[] bytes = Encoding.ASCII.GetBytes(value + "\n");
            file.Write(bytes, 0, bytes.Length);
            file.Flush(true);
        }
    }

    private static object Call(object target, string name, params object[] args)
    {
        return target.GetType().InvokeMember(name, BindingFlags.InvokeMethod, null, target, args, CultureInfo.InvariantCulture);
    }

    private static object Get(object target, string name)
    {
        return target.GetType().InvokeMember(name, BindingFlags.GetProperty, null, target, null, CultureInfo.InvariantCulture);
    }

    private static void Set(object target, string name, object value)
    {
        target.GetType().InvokeMember(name, BindingFlags.SetProperty, null, target, new[] { value }, CultureInfo.InvariantCulture);
    }

    public void Dispose()
    {
        if (pipe != null) pipe.Dispose();
        if (viewer != null) viewer.Dispose();
        if (executableLock != null) executableLock.Dispose();
    }

    private static string QueryImage(Process process)
    {
        var path = new StringBuilder(32768);
        int length = path.Capacity;
        if (!QueryFullProcessImageName(process.SafeHandle, 0, path, ref length)) throw new Win32Exception();
        return path.ToString();
    }

    private static string QueryToken(Process process, int expectedIntegrity, bool elevated)
    {
        IntPtr token;
        if (!OpenProcessToken(process.SafeHandle, TokenQuery, out token)) throw new Win32Exception();
        try
        {
            int elevation, size;
            if (!GetTokenInformation(token, TokenElevation, out elevation, sizeof(int), out size)) throw new Win32Exception();
            GetTokenInformation(token, TokenIntegrityLevel, IntPtr.Zero, 0, out size);
            if (size <= 0 || size > 65536) throw new Win32Exception();
            IntPtr info = Marshal.AllocHGlobal(size);
            try
            {
                if (!GetTokenInformation(token, TokenIntegrityLevel, info, size, out size)) throw new Win32Exception();
                IntPtr sid = Marshal.ReadIntPtr(info);
                if (!IsValidSid(sid)) throw new InvalidOperationException("The integrity SID is invalid.");
                int count = Marshal.ReadByte(GetSidSubAuthorityCount(sid));
                if (count < 1 || Marshal.ReadInt32(GetSidSubAuthority(sid, count - 1)) != expectedIntegrity || (elevation != 0) != elevated)
                    throw new InvalidOperationException("The process token does not have the configured elevation and integrity.");
            }
            finally { Marshal.FreeHGlobal(info); }
            using (var identity = new WindowsIdentity(token)) return identity.User.Value;
        }
        finally { CloseHandle(token); }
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
        if (!WTSQuerySessionInformation(IntPtr.Zero, session, field, out value, out size)) throw new Win32Exception();
        try { return size > 0 ? Marshal.PtrToStringUni(value) : null; }
        finally { WTSFreeMemory(value); }
    }

    private static NamedPipeServerStream OpenPipe(string sid, string runId)
    {
        const uint DuplexOverlappedFirstInstance = 0x40080003;
        const uint RejectRemoteClients = 0x08;
        var descriptor = new RawSecurityDescriptor(TaskSecurity + "(A;;0x12008b;;;" + sid + ")S:(ML;;NW;;;ME)");
        var bytes = new byte[descriptor.BinaryLength];
        descriptor.GetBinaryForm(bytes, 0);
        var pinned = GCHandle.Alloc(bytes, GCHandleType.Pinned);
        try
        {
            var security = new SecurityAttributes { Length = Marshal.SizeOf(typeof(SecurityAttributes)), Descriptor = pinned.AddrOfPinnedObject() };
            SafePipeHandle handle = CreateNamedPipe(@"\\.\pipe\Backstage.E0.ChildSession." + runId,
                                                  DuplexOverlappedFirstInstance, RejectRemoteClients, 1, 64, 64, 0, ref security);
            if (handle.IsInvalid)
            {
                int error = Marshal.GetLastWin32Error();
                handle.Dispose();
                throw new Win32Exception(error);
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

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern SafePipeHandle CreateNamedPipe(string name, uint openMode, uint pipeMode, uint instances,
                                                        uint outputBufferSize, uint inputBufferSize, uint timeout, ref SecurityAttributes attributes);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetNamedPipeClientProcessId(SafePipeHandle pipe, out uint pid);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool QueryFullProcessImageName(SafeProcessHandle process, int flags, StringBuilder path, ref int size);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(IntPtr handle);
    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool OpenProcessToken(SafeProcessHandle process, int access, out IntPtr token);
    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool GetTokenInformation(IntPtr token, int field, out int value, int size, out int length);
    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool GetTokenInformation(IntPtr token, int field, IntPtr value, int size, out int length);
    [DllImport("advapi32.dll")]
    private static extern bool IsValidSid(IntPtr sid);
    [DllImport("advapi32.dll")]
    private static extern IntPtr GetSidSubAuthorityCount(IntPtr sid);
    [DllImport("advapi32.dll")]
    private static extern IntPtr GetSidSubAuthority(IntPtr sid, int index);
    [DllImport("wtsapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool WTSQuerySessionInformation(IntPtr server, uint session, int field, out IntPtr value, out int size);
    [DllImport("wtsapi32.dll")]
    private static extern void WTSFreeMemory(IntPtr buffer);
}
