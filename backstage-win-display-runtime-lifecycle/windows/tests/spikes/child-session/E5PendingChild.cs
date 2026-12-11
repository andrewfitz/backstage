#if BACKSTAGE_E5_FRAME_HOLD
using System;
using System.Globalization;
using System.Threading;
using Microsoft.Win32.SafeHandles;

internal interface IE5ChildRendezvous : IDisposable
{
    bool Poll();
    SafeProcessHandle ProcessHandle { get; }
    uint Pid { get; }
    long Created { get; }
    SafePipeHandle TakeRunnerPipe();
}

internal sealed class E5PipeHandoff
{
    private int taken;

    internal bool TryTake()
    {
        return Interlocked.CompareExchange(ref taken, 1, 0) == 0;
    }
}

// A wire invitation, not authority to start the fixture or receive its paint
// commands. The live parent must still verify its pipe peer and WTS ownership.
internal sealed class E5PendingChild
{
    internal const int BudgetMs = 3500;
    internal const int EarlyStartBudgetMs = 8000;
    private const long BudgetTicks = BudgetMs * TimeSpan.TicksPerMillisecond;
    private const long EarlyStartBudgetTicks = EarlyStartBudgetMs * TimeSpan.TicksPerMillisecond;
    private const string Version = "BackstageE5Child1";
    private int claimed;

    internal readonly string RunId, Nonce;
    internal readonly uint ParentPid, SessionId;
    internal readonly long ParentCreated, LogonTime, Issued, Expires;

    internal E5PendingChild(string runId, string nonce, uint parentPid, long parentCreated,
                           ChildOwnership child, long issued)
    {
        if (!Hex32(runId) || !Hex32(nonce) || parentPid == 0 || parentCreated <= 0 ||
            child == null || child.SessionId == 0 || child.SessionId == ChildSessionSafety.NoSession ||
            child.LogonTime <= 0 || issued < child.LogonTime || issued < parentCreated ||
            issued > DateTime.MaxValue.ToFileTimeUtc() - BudgetTicks)
            throw new ArgumentException("Invalid child rendezvous identity.");
        RunId = runId;
        Nonce = nonce;
        ParentPid = parentPid;
        ParentCreated = parentCreated;
        SessionId = child.SessionId;
        LogonTime = child.LogonTime;
        Issued = issued;
        Expires = issued + BudgetTicks;
    }

    internal string PipeName { get { return @"\\.\pipe\Backstage.E5.ChildPaint." + RunId + "." + Nonce; } }

    internal string Serialize()
    {
        return string.Join("\n", new[]
        {
            Version, RunId, Nonce, ParentPid.ToString(CultureInfo.InvariantCulture),
            ParentCreated.ToString(CultureInfo.InvariantCulture), SessionId.ToString(CultureInfo.InvariantCulture),
            LogonTime.ToString(CultureInfo.InvariantCulture), Issued.ToString(CultureInfo.InvariantCulture),
            Expires.ToString(CultureInfo.InvariantCulture), ""
        });
    }

    internal static E5PendingChild Parse(string text)
    {
        if (text == null || text.Length > 256) return null;
        string[] values = text.Split('\n');
        uint parentPid, sessionId;
        long parentCreated, logonTime, issued, expires;
        if (values.Length != 10 || values[0] != Version || values[9] != "" ||
            !uint.TryParse(values[3], NumberStyles.None, CultureInfo.InvariantCulture, out parentPid) ||
            !long.TryParse(values[4], NumberStyles.None, CultureInfo.InvariantCulture, out parentCreated) ||
            !uint.TryParse(values[5], NumberStyles.None, CultureInfo.InvariantCulture, out sessionId) ||
            !long.TryParse(values[6], NumberStyles.None, CultureInfo.InvariantCulture, out logonTime) ||
            !long.TryParse(values[7], NumberStyles.None, CultureInfo.InvariantCulture, out issued) ||
            !long.TryParse(values[8], NumberStyles.None, CultureInfo.InvariantCulture, out expires))
            return null;
        try
        {
            var record = new E5PendingChild(values[1], values[2], parentPid, parentCreated,
                                            new ChildOwnership(sessionId, logonTime), issued);
            return record.Expires == expires && record.Serialize() == text ? record : null;
        }
        catch (ArgumentException) { return null; }
    }

    internal bool IsLive(long utcFileTime)
    {
        return utcFileTime >= Issued && utcFileTime < Expires;
    }

    internal bool TryClaim(long utcFileTime, uint peerPid, long peerCreated, uint peerSession, long peerLogon)
    {
        if (!IsLive(utcFileTime) || peerPid == 0 || peerPid == ParentPid ||
            peerCreated < LogonTime || peerCreated > utcFileTime ||
            (peerCreated < Issued && Issued - peerCreated >= EarlyStartBudgetTicks) ||
            peerSession != SessionId || peerLogon != LogonTime)
            return false;
        return Interlocked.CompareExchange(ref claimed, 1, 0) == 0;
    }

    private static bool Hex32(string value)
    {
        if (value == null || value.Length != 32) return false;
        foreach (char c in value)
            if (!(c >= '0' && c <= '9') && !(c >= 'a' && c <= 'f')) return false;
        return true;
    }
}
#endif
