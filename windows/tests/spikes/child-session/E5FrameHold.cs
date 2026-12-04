#if BACKSTAGE_E5_FRAME_HOLD
using System;
using System.Diagnostics;
using Microsoft.Win32.SafeHandles;

internal sealed class E5FrameTarget
{
    // Borrowed from the existing protected viewer job. A provider may duplicate it
    // with restricted rights for capture, but must not close the borrowed handle.
    internal readonly SafeProcessHandle Process;
    internal readonly uint Pid;
    internal readonly long Created;
    internal readonly IntPtr Window;
    internal readonly uint WindowThread;
    internal readonly int Width;
    internal readonly int Height;
    internal readonly string ChildRunId;
    private readonly Func<ChildOwnership, string, string, IE5ChildRendezvous> openRendezvous;
    private readonly Func<E5VisibleProofRequest, IE5VisibleProofRun> launchProof;

    internal E5FrameTarget(SafeProcessHandle process, uint pid, long created, IntPtr window, uint windowThread, int width, int height,
                           Func<ChildOwnership, string, string, IE5ChildRendezvous> openRendezvous = null,
                           string childRunId = null, Func<E5VisibleProofRequest, IE5VisibleProofRun> launchProof = null)
    {
        Process = process;
        Pid = pid;
        Created = created;
        Window = window;
        WindowThread = windowThread;
        Width = width;
        Height = height;
        ChildRunId = childRunId;
        this.openRendezvous = openRendezvous;
        this.launchProof = launchProof;
    }

    internal IE5VisibleProofRun StartVisibleProof(E5VisibleProofRequest request)
    {
        if (launchProof == null || request.Viewer != this)
            throw new InvalidOperationException("The viewer has no matching protected proof launcher.");
        return launchProof(request);
    }

    internal IE5ChildRendezvous OpenChildRendezvous(ChildOwnership child, string nonce, string digest)
    {
        if (openRendezvous == null)
            throw new InvalidOperationException("The pinned viewer has no protected child rendezvous.");
        return openRendezvous(child, nonce, digest);
    }

    internal static bool Decode(byte[] bytes, out IntPtr window, out int width, out int height)
    {
        window = IntPtr.Zero;
        width = height = 0;
        if (bytes == null || bytes.Length != 16 || !BitConverter.IsLittleEndian || IntPtr.Size != 8)
            return false;
        long hwnd = BitConverter.ToInt64(bytes, 0);
        width = BitConverter.ToInt32(bytes, 8);
        height = BitConverter.ToInt32(bytes, 12);
        if (hwnd == 0 || width <= 0 || width > 32768 || height <= 0 || height > 32768)
            return false;
        window = new IntPtr(hwnd);
        return true;
    }
}

internal enum E5FrameResult { Pending, Captured, Failed }

internal interface IE5FrameProof
{
    // All methods are nonblocking. Captured requires both independently captured
    // patterns in order and successful join of the owned child paint fixture.
    void Begin(E5FrameTarget target, ChildOwnership child);
    E5FrameResult Poll();
    void Stop();
}

internal sealed class E5FrameHold
{
    internal const int BudgetMs = 24000;
    private readonly IE5FrameProof proof;
    private readonly Func<long> now;
    private long startedAt;
    internal ChildOwnership Child { get; private set; }
    internal E5FrameTarget Target { get; private set; }
    internal bool Requested { get { return Child != null; } }

    internal E5FrameHold(IE5FrameProof proof, Func<long> now = null)
    {
        this.proof = proof;
        if (now == null)
        {
            var clock = Stopwatch.StartNew();
            now = () => clock.ElapsedMilliseconds;
        }
        this.now = now;
    }

    internal void Request(ChildOwnership child)
    {
        if (Requested || child == null)
            throw new InvalidOperationException("The frame hold requires one owned child.");
        Child = child;
        startedAt = now();
    }

    internal bool Expired
    {
        get
        {
            long elapsed = now() - startedAt;
            return !Requested || elapsed < 0 || elapsed >= BudgetMs;
        }
    }

    internal void Begin(E5FrameTarget target)
    {
        if (Expired || Target != null || target == null)
            throw new InvalidOperationException("The frame hold cannot begin without a live target.");
        Target = target;
        proof.Begin(target, Child);
    }

    internal E5FrameResult Poll()
    {
        if (Expired) return E5FrameResult.Failed;
        if (Target == null) return E5FrameResult.Pending;
        E5FrameResult result = proof.Poll();
        return Expired ? E5FrameResult.Failed : result;
    }

    internal void Stop()
    {
        if (Target != null) proof.Stop();
    }

    internal static void StopWithRetry(Action stop)
    {
        try { stop(); }
        catch { stop(); }
    }
}
#endif
