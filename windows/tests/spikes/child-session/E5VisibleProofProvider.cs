#if BACKSTAGE_E5_FRAME_HOLD
using System;
using System.Security.Cryptography;

internal struct E5PaintRegion
{
    internal readonly int Left, Top, Width, Height;

    internal E5PaintRegion(int left, int top, int width, int height)
    {
        Left = left;
        Top = top;
        Width = width;
        Height = height;
    }

    internal bool IsWithin(E5FrameTarget target)
    {
        return Left >= 0 && Top >= 0 && Width >= 4 && Width <= 2048 && Height >= 4 && Height <= 2048 &&
               target.Width > 0 && target.Height > 0 &&
               Left <= target.Width - Width && Top <= target.Height - Height;
    }
}

internal sealed class E5VisibleProofRequest
{
    internal const string FixtureImage = "E5ChildPaintFixture.exe";
    internal const string RunnerImage = "E5VisibleProof.exe";

    internal readonly E5FrameTarget Viewer;
    internal readonly ChildOwnership Child;
    internal readonly E5PaintRegion Region;
    internal readonly string FixtureSha256;
    internal readonly string RunnerSha256;
    internal readonly string Nonce;
    internal string ChildRunId { get { return Viewer.ChildRunId; } }

    internal E5VisibleProofRequest(E5FrameTarget viewer, ChildOwnership child, E5PaintRegion region,
                                   string fixtureSha256, string runnerSha256, string nonce)
    {
        Viewer = viewer;
        Child = child;
        Region = region;
        FixtureSha256 = fixtureSha256;
        RunnerSha256 = runnerSha256;
        Nonce = nonce;
    }

    internal IE5ChildRendezvous OpenChildRendezvous()
    {
        return Viewer.OpenChildRendezvous(Child, Nonce, FixtureSha256);
    }
}

internal interface IE5VisibleProofLauncher
{
    // Retain verified executable files open without write/delete sharing.
    // Start only the fixed fixture on the exact owned child desktop, with its
    // command and acknowledgement handles. Give the fixed runner on the parent
    // console the verified duplex pipe or exclusive opposite endpoints, plus
    // query/synchronize process handles. Keep the exact process handles and kill-on-close jobs. Start is
    // nonblocking and must roll back any acquired resources on exception.
    IE5VisibleProofRun Start(E5VisibleProofRequest request);
}

internal interface IE5VisibleProofRun
{
    // Return completion from the held runner process and its private stdout.
    // Stop releases owned pipes/job handles, never the borrowed viewer handle.
    bool TryGetExit(out int exitCode, out string resultLine);
    void Stop();
}

internal sealed class E5VisibleProofProvider : IE5FrameProof
{
#if BACKSTAGE_E5_CLOAK_PROOF
    internal const string Captured = "{\"event\":\"cloaked_frame_proof\",\"result\":\"captured\"}";
#else
    internal const string Captured = "{\"event\":\"visible_frame_proof\",\"result\":\"captured\"}";
#endif
    private readonly IE5VisibleProofLauncher launcher;
    private readonly E5PaintRegion region;
    private readonly string fixtureSha256, runnerSha256;
    private bool used;
    private IE5VisibleProofRun run;

    internal E5VisibleProofProvider(IE5VisibleProofLauncher launcher, E5PaintRegion region,
                                    string fixtureSha256, string runnerSha256)
    {
        if (launcher == null || !IsDigest(fixtureSha256) || !IsDigest(runnerSha256))
            throw new ArgumentException("A launcher and both exact file digests are required.");
        this.launcher = launcher;
        this.region = region;
        this.fixtureSha256 = fixtureSha256;
        this.runnerSha256 = runnerSha256;
    }

    public void Begin(E5FrameTarget viewer, ChildOwnership child)
    {
        if (used) throw new InvalidOperationException("The visible frame proof is single use.");
        used = true;
        if (viewer == null || viewer.Pid == 0 || viewer.Created <= 0 || viewer.Window == IntPtr.Zero ||
            viewer.WindowThread == 0 || viewer.Process == null || viewer.Process.IsClosed || viewer.Process.IsInvalid ||
            child == null || child.SessionId == 0 || child.SessionId == ChildSessionSafety.NoSession || child.LogonTime <= 0 ||
            !region.IsWithin(viewer))
            throw new InvalidOperationException("The visible frame proof requires a pinned viewer, owned child and exact capture region.");

        var random = new byte[16];
        using (RandomNumberGenerator generator = RandomNumberGenerator.Create())
            generator.GetBytes(random);
        string nonce = BitConverter.ToString(random).Replace("-", "").ToLowerInvariant();
        run = launcher.Start(new E5VisibleProofRequest(viewer, child, region, fixtureSha256, runnerSha256, nonce));
        if (run == null) throw new InvalidOperationException("The launcher did not retain the visible frame proof run.");
    }

    public E5FrameResult Poll()
    {
        if (run == null) return E5FrameResult.Failed;
        int code;
        string line;
        if (!run.TryGetExit(out code, out line)) return E5FrameResult.Pending;
        return code == 0 && string.Equals(Captured, line, StringComparison.Ordinal)
            ? E5FrameResult.Captured : E5FrameResult.Failed;
    }

    public void Stop()
    {
        var owned = run;
        if (owned != null) owned.Stop();
        run = null;
    }

    private static bool IsDigest(string value)
    {
        if (value == null || value.Length != 64) return false;
        foreach (char c in value)
            if (!Uri.IsHexDigit(c)) return false;
        return true;
    }
}
#endif
