#if BACKSTAGE_E5_FRAME_HOLD
using System;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Text;
using Microsoft.Win32.SafeHandles;

internal sealed partial class LimitedNativeViewer
{
    private IE5ChildRendezvous OpenChildRendezvous(ChildOwnership child, string nonce, string fixtureSha256)
    {
        if (!useScheduledWorker || !ChildSessionProbe.IsSha256Digest(fixtureSha256) ||
            !ChildSessionProbe.E5ChildStillOwned(child, journal) ||
            !string.Equals(journal, Path.Combine(RecoveryPath(), runId), StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("The child rendezvous requires the protected owned child.");
        VerifyBeforeConnect();
        return new ChildRendezvous(child, runId, nonce, consoleSid, journal, fixtureSha256);
    }

    // Sole owner of the authenticated endpoint, locked image and peer process.
    // The launcher must retain this object until the runner and fixture join.
    private sealed class ChildRendezvous : IE5ChildRendezvous
    {
        internal const string PendingFile = "paint-pending.txt";
        private readonly ChildOwnership child;
        private readonly string sid, journal, fixturePath, pendingPath, claimedPath, cancelledPath;
        private readonly E5PendingChild invitation;
        private readonly Stopwatch lifetime = Stopwatch.StartNew();
        private readonly E5PipeHandoff pipeHandoff = new E5PipeHandoff();
        private FileStream fixtureFile;
        private NamedPipeServerStream channel;
        private SafeProcessHandle process;
        private IAsyncResult waiting, granting;
        private uint peerPid;
        private long peerCreated;
        private bool published, delivered, disposed;

        internal ChildRendezvous(ChildOwnership child, string runId, string nonce, string sid, string journal, string digest)
        {
            this.child = child;
            this.sid = sid;
            this.journal = journal;
            string kit = KitPath();
            fixturePath = Path.Combine(kit, E5VisibleProofRequest.FixtureImage);
            pendingPath = Path.Combine(journal, PendingFile);
            claimedPath = Path.Combine(journal, "paint-claimed.txt");
            cancelledPath = Path.Combine(journal, "paint-cancelled.txt");

            try
            {
                VerifyProtected(Path.GetDirectoryName(Path.GetDirectoryName(kit)), true);
                VerifyProtected(Path.GetDirectoryName(kit), true);
                VerifyProtected(kit, true);
                VerifyProtected(RecoveryPath(), true);
                VerifyProtected(journal, true);
                VerifyProtected(fixturePath, false);
                if (File.Exists(claimedPath) || File.Exists(cancelledPath))
                    throw new InvalidOperationException("The child rendezvous invitation was already used.");
                fixtureFile = OpenVerifiedFile(fixturePath, digest);
                using (Process self = Process.GetCurrentProcess())
                    invitation = new E5PendingChild(runId, nonce, (uint)self.Id, self.StartTime.ToUniversalTime().ToFileTimeUtc(),
                                                    child, DateTime.UtcNow.ToFileTimeUtc());
                channel = OpenLocalPipe(sid, invitation.PipeName);
                waiting = channel.BeginWaitForConnection(null, null);
                Publish();
            }
            catch
            {
                Dispose();
                throw;
            }
        }

        private void Publish()
        {
            if (!Live() || !ChildSessionProbe.E5ChildStillOwned(child, journal))
                throw new InvalidOperationException("The owned child changed before publishing the invitation.");
            var admins = new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid, null);
            var system = new SecurityIdentifier(WellKnownSidType.LocalSystemSid, null);
            var security = new FileSecurity();
            security.SetOwner(admins);
            security.SetAccessRuleProtection(true, false);
            security.AddAccessRule(new FileSystemAccessRule(admins, FileSystemRights.FullControl, AccessControlType.Allow));
            security.AddAccessRule(new FileSystemAccessRule(system, FileSystemRights.FullControl, AccessControlType.Allow));
            security.AddAccessRule(new FileSystemAccessRule(new SecurityIdentifier(sid),
                FileSystemRights.Read, AccessControlType.Allow));
            string staging = pendingPath + ".tmp";
            using (var file = new FileStream(staging, FileMode.CreateNew, FileSystemRights.Write,
                FileShare.None, 256, FileOptions.None, security))
            {
                byte[] bytes = Encoding.ASCII.GetBytes(invitation.Serialize());
                file.Write(bytes, 0, bytes.Length);
                file.Flush(true);
            }
            File.Move(staging, pendingPath);
            published = true;
        }

        // Pending returns false. A failed/expired peer permanently burns this
        // endpoint and closes it. A successful poll transfers no handles by
        // itself; the caller can access the borrowed handles on this lease.
        private static ScheduledWorkerStageException RendezvousRefused(string stage)
        {
            return new ScheduledWorkerStageException(stage, new InvalidOperationException());
        }

        public bool Poll()
        {
            if (disposed || delivered)
                throw new InvalidOperationException("The child rendezvous is no longer pending.");
            try
            {
                if (!Live())
                    throw RendezvousRefused(waiting == null ? "e5_child_grant_expired" : "e5_child_connect_expired");
                if (!ChildSessionProbe.E5ChildStillOwned(child, journal))
                    throw RendezvousRefused("e5_child_rendezvous_wts_changed");
                if (waiting != null)
                {
                    if (!waiting.IsCompleted) return false;
                    channel.EndWaitForConnection(waiting);
                    waiting = null;
                    if (!GetNamedPipeClientProcessId(channel.SafePipeHandle, out peerPid) || peerPid == 0)
                        throw LastCallFailure("e5_child_rendezvous_peer");
                    VerifyPipeSession();
                    process = OpenProcess(QueryLimitedAndSynchronize, false, peerPid);
                    if (process.IsInvalid)
                        throw LastCallFailure("e5_child_rendezvous_process");
                    peerCreated = CreationTime(process);
                    VerifyPeer();
                    if (!invitation.TryClaim(DateTime.UtcNow.ToFileTimeUtc(), peerPid, peerCreated, child.SessionId, child.LogonTime))
                        throw RendezvousRefused("e5_child_invitation_claim_refused");
                    File.Move(pendingPath, claimedPath);
                    published = false;
                    VerifyPeer();
                    granting = channel.BeginWrite(new byte[] { (byte)'G' }, 0, 1, null, null);
                }
                if (!granting.IsCompleted) return false;
                channel.EndWrite(granting);
                VerifyPeer();
                delivered = true;
                return true;
            }
            catch
            {
                Dispose();
                throw;
            }
        }

        public SafeProcessHandle ProcessHandle { get { RequireDelivered(); return process; } }
        public uint Pid { get { RequireDelivered(); return peerPid; } }
        public long Created { get { RequireDelivered(); return peerCreated; } }
        public SafePipeHandle TakeRunnerPipe()
        {
            RequireDelivered();
            if (!pipeHandoff.TryTake())
                throw new InvalidOperationException("The verified duplex pipe was already handed off.");
            SafePipeHandle duplicate = null;
            try
            {
                VerifyPeer();
                using (Process self = Process.GetCurrentProcess())
                {
                    const uint duplicateSameAccess = 2;
                    if (!DuplicateE5PipeHandle(self.SafeHandle, channel.SafePipeHandle, self.SafeHandle,
                            out duplicate, 0, false, duplicateSameAccess))
                        throw LastCallFailure("e5_child_rendezvous_duplicate_pipe");
                }
                channel.Dispose();
                channel = null;
                return duplicate;
            }
            catch
            {
                if (duplicate != null) duplicate.Dispose();
                Dispose();
                throw;
            }
        }

        private bool Live()
        {
            return lifetime.ElapsedMilliseconds < E5PendingChild.BudgetMs && invitation.IsLive(DateTime.UtcNow.ToFileTimeUtc());
        }

        private void RequireDelivered()
        {
            if (disposed || !delivered)
                throw new InvalidOperationException("The child rendezvous has no verified peer.");
        }

        private void VerifyPeer()
        {
            VerifyPipeSession();
            uint currentPeer;
            if (!Live()) throw RendezvousRefused("e5_child_peer_expired");
            if (!ChildSessionProbe.E5ChildStillOwned(child, journal))
                throw RendezvousRefused("e5_child_rendezvous_wts_changed");
            if (!GetNamedPipeClientProcessId(channel.SafePipeHandle, out currentPeer))
                throw LastCallFailure("e5_child_rendezvous_peer_recheck");
            if (currentPeer != peerPid || GetProcessId(process) != peerPid)
                throw RendezvousRefused("e5_child_peer_pid_changed");
            if (WaitForSingleObject(process, 0) != WaitTimeout)
                throw RendezvousRefused("e5_child_peer_process_ended");
            if (peerCreated != CreationTime(process))
                throw RendezvousRefused("e5_child_peer_birth_changed");
            if (!string.Equals(QueryImage(process), fixturePath, StringComparison.OrdinalIgnoreCase))
                throw RendezvousRefused("e5_child_peer_image_changed");
            using (SafeAccessTokenHandle token = OpenQueryToken(process))
            {
                if (TokenNumber(token, TokenType) != PrimaryToken || TokenNumber(token, TokenSessionId) != child.SessionId ||
                    TokenNumber(token, TokenElevation) != 0 || IntegrityLevel(token) != MediumIntegrity ||
                    !string.Equals(TokenUserSid(token), sid, StringComparison.Ordinal))
                    throw RendezvousRefused("e5_child_peer_token_refused");
            }
        }

        private void VerifyPipeSession()
        {
            uint peerSession;
            if (!GetNamedPipeClientSessionId(channel.SafePipeHandle, out peerSession))
                throw LastCallFailure("e5_child_rendezvous_session");
            if (peerSession != child.SessionId)
                throw RendezvousRefused("e5_child_peer_session_mismatch");
        }

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool GetNamedPipeClientSessionId(SafePipeHandle pipe, out uint session);

        [DllImport("kernel32.dll", EntryPoint = "DuplicateHandle", SetLastError = true)]
        private static extern bool DuplicateE5PipeHandle(SafeProcessHandle source, SafePipeHandle pipe,
            SafeProcessHandle target, out SafePipeHandle duplicate, uint access, bool inherit, uint options);

        public void Dispose()
        {
            if (disposed) return;
            disposed = true;
            try { if (channel != null) channel.Dispose(); }
            finally
            {
                try { if (process != null) process.Dispose(); }
                finally
                {
                    try { if (fixtureFile != null) fixtureFile.Dispose(); }
                    finally { if (published) File.Move(pendingPath, cancelledPath); }
                }
            }
        }
    }
}
#endif
