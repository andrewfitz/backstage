#if BACKSTAGE_E5_FRAME_HOLD
using System;

internal static class E5FrameHoldTests
{
    private sealed class Proof : IE5FrameProof
    {
        internal int Stopped;
        internal ChildOwnership Child;
        internal E5FrameTarget Target;
        internal Func<E5FrameResult> Result = () => E5FrameResult.Pending;
        internal bool ThrowOnBegin;

        public void Begin(E5FrameTarget target, ChildOwnership child)
        {
            Target = target;
            Child = child;
            if (ThrowOnBegin) throw new InvalidOperationException();
        }

        public E5FrameResult Poll() { return Result(); }
        public void Stop() { ++Stopped; }
    }

    private static void Require(bool predicate)
    {
        if (!predicate) throw new InvalidOperationException("E5 frame hold test failed.");
    }


    private sealed class VisibleRun : IE5VisibleProofRun
    {
        internal bool Exited;
        internal int ExitCode;
        internal int Stops;
        internal bool FailFirstStop;
        internal string Line;
        public bool TryGetExit(out int exitCode, out string resultLine)
        {
            exitCode = ExitCode;
            resultLine = Line;
            return Exited;
        }
        public void Stop()
        {
            ++Stops;
            if (FailFirstStop && Stops == 1) throw new InvalidOperationException("transient cleanup failure");
        }
    }

    private sealed class Launcher : IE5VisibleProofLauncher
    {
        internal E5VisibleProofRequest Request;
        internal int Starts;
        internal readonly VisibleRun Run = new VisibleRun();
        public IE5VisibleProofRun Start(E5VisibleProofRequest request)
        {
            ++Starts;
            Request = request;
            return Run;
        }
    }

    private static bool Refused(Action attempt)
    {
        try { attempt(); }
        catch (InvalidOperationException) { return true; }
        return false;
    }

    private static void TestVisibleProvider(ChildOwnership owner)
    {
        var launcher = new Launcher();
        var region = new E5PaintRegion(64, 64, 320, 320);
        string fixtureDigest = new string('a', 64), runnerDigest = new string('b', 64);
        var proof = new E5VisibleProofProvider(launcher, region, fixtureDigest, runnerDigest);
        Require(proof.Poll() == E5FrameResult.Failed);
        using (var held = new Microsoft.Win32.SafeHandles.SafeProcessHandle(new IntPtr(123), false))
        {
            const string runId = "1234567890abcdef1234567890abcdef";
            var target = new E5FrameTarget(held, 321, 456, new IntPtr(789), 42, 1024, 768, childRunId: runId);
            var clipped = new E5VisibleProofProvider(launcher, new E5PaintRegion(900, 64, 320, 320), fixtureDigest, runnerDigest);
            Require(Refused(() => clipped.Begin(target, owner)) && launcher.Starts == 0);
            var invalid = new E5VisibleProofProvider(launcher, region, fixtureDigest, runnerDigest);
            Require(Refused(() => invalid.Begin(target, new ChildOwnership(0, 5))) && launcher.Starts == 0);
            proof.Begin(target, owner);
            Require(launcher.Starts == 1 && launcher.Request.Viewer == target && launcher.Request.Child == owner &&
                    launcher.Request.FixtureSha256 == fixtureDigest && launcher.Request.RunnerSha256 == runnerDigest &&
                    launcher.Request.ChildRunId == runId && launcher.Request.Region.Left == 64 && launcher.Request.Nonce.Length == 32 &&
                    launcher.Request.Nonce.Trim("0123456789abcdef".ToCharArray()).Length == 0);
            Require(Refused(() => proof.Begin(target, owner)) && launcher.Starts == 1);
            Require(proof.Poll() == E5FrameResult.Pending);
            launcher.Run.Exited = true;
            launcher.Run.Line = E5VisibleProofProvider.Captured;
            launcher.Run.ExitCode = 1;
            Require(proof.Poll() == E5FrameResult.Failed);
            launcher.Run.ExitCode = 0;
            Require(proof.Poll() == E5FrameResult.Captured);
            string otherMode = launcher.Run.Line.Contains("cloaked") ? "visible" : "cloaked";
            launcher.Run.Line = "{\"event\":\"" + otherMode + "_frame_proof\",\"result\":\"captured\"}";
            Require(proof.Poll() == E5FrameResult.Failed);
            launcher.Run.Line = E5VisibleProofProvider.Captured;
            launcher.Run.Line += "\nextra";
            Require(proof.Poll() == E5FrameResult.Failed);
            launcher.Run.FailFirstStop = true;
            E5FrameHold.StopWithRetry(proof.Stop);
            proof.Stop();
            Require(launcher.Run.Stops == 2 && !held.IsClosed && proof.Poll() == E5FrameResult.Failed);
        }
    }

    private static void TestPaintTaskCustody()
    {
        var custody = new E5PaintTaskCustody();
        Require(!custody.NeedsInspection && custody.Plan(true) == E5TaskCleanup.Complete);
        custody.BeginCreate();
        Require(!custody.NeedsInspection && custody.Plan(true) == E5TaskCleanup.Unresolved &&
                custody.Plan(false) == E5TaskCleanup.Unresolved && Refused(custody.BeginDelete));

        var created = new E5PaintTaskCustody();
        created.BeginCreate();
        created.ConfirmCreate();
        Require(created.NeedsInspection && created.Plan(true) == E5TaskCleanup.OwnedTask &&
                created.Plan(false) == E5TaskCleanup.Unresolved && created.Plan(true) == E5TaskCleanup.OwnedTask);
        created.BeginDelete();
        Require(created.Plan(true) == E5TaskCleanup.Unresolved && Refused(created.BeginDelete));
        Require(created.Plan(false) == E5TaskCleanup.Complete && !created.NeedsInspection);
    }


    private static void TestPendingChild()
    {
        const string run = "1234567890abcdef1234567890abcdef", nonce = "abcdef1234567890abcdef1234567890";
        long issued = DateTime.UtcNow.ToFileTimeUtc();
        var invitation = new E5PendingChild(run, nonce, 101, issued - 20, new ChildOwnership(3, issued - 10), issued);
        string wire = invitation.Serialize();
        var copy = E5PendingChild.Parse(wire);
        Require(copy != null && copy.RunId == run && copy.Nonce == nonce && copy.ParentPid == 101 &&
                copy.SessionId == 3 && copy.LogonTime == issued - 10 && copy.Issued == issued &&
                copy.PipeName == @"\\.\pipe\Backstage.E5.ChildPaint." + run + "." + nonce);
        Require(E5PendingChild.Parse(wire + "extra") == null);
        Require(E5PendingChild.Parse(wire.Replace(run, run.ToUpperInvariant())) == null);
        Require(E5PendingChild.Parse(wire.Replace("\n101\n", "\n0101\n")) == null);
        Require(E5PendingChild.Parse(wire.Replace("\n3\n", "\n4294967295\n")) == null);
        Require(E5PendingChild.Parse(wire.Replace("\n", "\r\n")) == null);
        Require(!invitation.TryClaim(issued - 1, 102, issued - 1, 3, issued - 10));
        Require(!invitation.TryClaim(invitation.Expires, 102, issued, 3, issued - 10));
        Require(!invitation.TryClaim(issued + 1, 101, issued, 3, issued - 10));
        Require(!invitation.TryClaim(issued + 1, 102, issued - 11, 3, issued - 10));
        Require(!invitation.TryClaim(issued + 1, 102, issued + 2, 3, issued - 10));
        Require(!invitation.TryClaim(issued + 1, 102, issued, 2, issued - 10));
        Require(!invitation.TryClaim(issued + 1, 102, issued, 3, issued - 9));
        int winners = 0;
        System.Threading.Tasks.Parallel.For(0, 8, attempt =>
        {
            if (invitation.TryClaim(issued + 1, (uint)(102 + attempt), issued, 3, issued - 10))
                System.Threading.Interlocked.Increment(ref winners);
        });
        Require(winners == 1 && !invitation.TryClaim(issued + 1, 102, issued, 3, issued - 10));

        long earlyWindow = E5PendingChild.EarlyStartBudgetMs * TimeSpan.TicksPerMillisecond;
        long olderLogon = issued - earlyWindow - 10;
        var early = new E5PendingChild(run, nonce, 101, olderLogon - 1, new ChildOwnership(3, olderLogon), issued);
        Require(!early.TryClaim(issued + 1, 102, issued - earlyWindow, 3, olderLogon));
        Require(early.TryClaim(issued + 1, 102, issued - earlyWindow + 1, 3, olderLogon));
        Require(!early.TryClaim(issued + 1, 102, issued - 1, 3, olderLogon));

        var handoff = new E5PipeHandoff();
        winners = 0;
        System.Threading.Tasks.Parallel.For(0, 8, attempt =>
        {
            if (handoff.TryTake()) System.Threading.Interlocked.Increment(ref winners);
        });
        Require(winners == 1 && !handoff.TryTake());
    }

    public static void Main()
    {
        var descriptor = new byte[] { 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32, 0x10, 0, 0, 4, 0, 0, 0, 3, 0, 0 };
        IntPtr hwnd;
        int width, height;
        Require(E5FrameTarget.Decode(descriptor, out hwnd, out width, out height) &&
                hwnd.ToInt64() == 0x001032547698badcL && width == 1024 && height == 768);
        Require(!E5FrameTarget.Decode(new byte[15], out hwnd, out width, out height));
        descriptor[11] = 0x80;
        Require(!E5FrameTarget.Decode(descriptor, out hwnd, out width, out height));
        Require(!E5FrameTarget.Decode(new byte[16], out hwnd, out width, out height));

        long tick = 100;
        var provider = new Proof();
        var owner = new ChildOwnership(3, 12345);
        var target = new E5FrameTarget(null, 321, 456, new IntPtr(789), 42, 1024, 768);
        var hold = new E5FrameHold(provider, () => tick);
        Require(hold.Expired && hold.Poll() == E5FrameResult.Failed);
        hold.Request(owner);
        Require(!hold.Expired && hold.Poll() == E5FrameResult.Pending);
        hold.Begin(target);
        Require(provider.Child == owner && provider.Target == target && hold.Poll() == E5FrameResult.Pending);
        provider.Result = () => E5FrameResult.Captured;
        Require(hold.Poll() == E5FrameResult.Captured);
        provider.Result = () => E5FrameResult.Failed;
        Require(hold.Poll() == E5FrameResult.Failed);
        provider.Result = () =>
        {
            tick += E5FrameHold.BudgetMs;
            return E5FrameResult.Captured;
        };
        Require(hold.Poll() == E5FrameResult.Failed && hold.Expired);
        hold.Stop();
        Require(provider.Stopped == 1);

        var failed = new Proof { ThrowOnBegin = true };
        var failedHold = new E5FrameHold(failed, () => tick);
        failedHold.Request(owner);
        bool failedToStart = false;
        try { failedHold.Begin(target); }
        catch (InvalidOperationException) { failedToStart = true; }
        finally { failedHold.Stop(); }
        Require(failedToStart && failed.Stopped == 1);

        var noTarget = new Proof();
        var expiredBeforeTarget = new E5FrameHold(noTarget, () => tick);
        expiredBeforeTarget.Request(owner);
        tick += E5FrameHold.BudgetMs;
        Require(expiredBeforeTarget.Poll() == E5FrameResult.Failed);
        expiredBeforeTarget.Stop();
        Require(noTarget.Target == null && noTarget.Stopped == 0);
        TestVisibleProvider(owner);
        TestPendingChild();
        TestPaintTaskCustody();
        Console.WriteLine("E5 frame hold and visible provider tests passed.");
    }
}
#endif
