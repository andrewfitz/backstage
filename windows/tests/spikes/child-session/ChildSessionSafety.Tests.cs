using System;
using System.Collections.Generic;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;

public static class ChildSessionSafetyTests
{
    private const string Machine = "E0-CLONE";
    private const string Guid = "41522c7d-9c8e-46bb-a049-7390fc679f21";
    private const string Mac = "02AB01020203";
    private const uint Parent = 1;
    private const uint Child = 4;
    private const long Logon = 100000;

    public static void Run()
    {
        GuestIdentity();
        UnprotectedMutationRequiresUnelevatedConnect();
        MissingTaskLookupUsesHResult();
        CleanupFailurePreservesOwnership();
        VerifiedCleanupRestoresSetting();
        Console.WriteLine("Child-session safety checks passed");
    }

    private static void MissingTaskLookupUsesHResult()
    {
        const int missing = unchecked((int)0x80070002);
        Exception mapped = Marshal.GetExceptionForHR(missing);
        Check(ChildSessionSafety.TaskSchedulerReportsMissingTask(mapped), "recognize the CLR's mapped missing-task error");
        Check(ChildSessionSafety.TaskSchedulerReportsMissingTask(new COMException(null, missing)), "recognize the raw COM missing-task error");
        Check(ChildSessionSafety.TaskSchedulerReportsMissingTask(new TargetInvocationException(mapped)), "recognize a reflected missing-task error");
        Check(!ChildSessionSafety.TaskSchedulerReportsMissingTask(new UnauthorizedAccessException()), "an access denial never proves absence");
        Check(!ChildSessionSafety.TaskSchedulerReportsMissingTask(new DirectoryNotFoundException()), "a missing task folder never proves absence");
    }

    private static void UnprotectedMutationRequiresUnelevatedConnect()
    {
        Check(ChildSessionSafety.AllowsUnprotectedMutation("Connect", () => true),
            "allow a medium unelevated connection with the current shared setting");
        Check(!ChildSessionSafety.AllowsUnprotectedMutation("Connect", () => false),
            "reject an elevated or unverified raw connection");
        int tokenChecks = 0;
        Check(!ChildSessionSafety.AllowsUnprotectedMutation("EnableTemporarily", () => { ++tokenChecks; return true; }),
            "the protected supervisor is required to enable WTS under any token");
        Check(tokenChecks == 0, "reject raw temporary enable before token-dependent preparation");
    }

    private static void GuestIdentity()
    {
        GuestPins pins = GuestPins.Parse(Machine, Guid, "02:AB:01:02:02:03");
        Check(pins != null, "accept explicit valid pins");
        Check(pins.Mismatch("e0-clone", Guid, new[] { Mac }) == null, "accept the intended guest");
        Check(pins.Mismatch("OTHER", Guid, new[] { Mac }) == "guest_identity_computer_name_mismatch", "reject a wrong name");
        Check(pins.Mismatch(Machine, "011bc5b3-8d24-4984-a87b-4d7f22ad1a37", new[] { Mac }) == "guest_identity_machine_guid_mismatch",
            "reject a wrong MachineGuid");
        Check(pins.Mismatch(Machine, Guid, new[] { "02AB01020204" }) == "guest_identity_nic_mismatch",
            "reject a disk clone without the pinned MAC");
        Check(pins.Mismatch(Machine, Guid, new[] { Mac, Mac }) == "guest_identity_nic_mismatch", "reject ambiguous NICs");
        Check(GuestPins.Parse(Machine, Guid, null) == null, "require all three pins");
    }

    private static void CleanupFailurePreservesOwnership()
    {
        string temp = Path.Combine(Path.GetTempPath(), "ChildSafety-" + System.Guid.NewGuid().ToString("N"));
        string scratch = Path.Combine(temp, "scratch");
        string recovery = Path.Combine(temp, "recovery");
        Directory.CreateDirectory(scratch);
        Directory.CreateDirectory(recovery);
        try
        {
            string path = Path.Combine(recovery, "owned-child.txt");
            Check(ChildOwnership.Read(path) == null, "a fresh journal has no ownership record");
            new ChildOwnership(Child, Logon).Save(path);
            File.WriteAllText(Path.Combine(scratch, "viewer.jsonl"), "fixture");
            Directory.Delete(scratch, true);
            ChildOwnership ownership = ChildOwnership.Read(path);
            Check(ownership.SessionId == Child && ownership.LogonTime == Logon, "retain the tuple outside scratch");

            var baseline = ConsoleSessions();
            var current = ConsoleSessions();
            current.Add(Child, 4);
            AssertDeferred(ChildSessionSafety.Evaluate(Parent, baseline, Child, current, null, null),
                "defer when an associated child has no ownership");
            AssertDeferred(ChildSessionSafety.Evaluate(Parent, baseline, Child, current, ownership, Logon + 1),
                "defer when the session ID was reused");
            current.Add(5, 0);
            AssertDeferred(ChildSessionSafety.Evaluate(Parent, baseline, Child, current, ownership, Logon),
                "defer with a possible foreign session even when our tuple matches");
            current.Remove(Child);
            AssertDeferred(ChildSessionSafety.Evaluate(Parent, baseline, ChildSessionSafety.NoSession, current, ownership, null),
                "a foreign session prevents restoration after our child is gone");
            Check(File.Exists(path), "uncertain ownership leaves recovery evidence intact");

            File.WriteAllText(path + ".tmp", "interrupted");
            File.Delete(path);
            try
            {
                ChildOwnership.Read(path);
                throw new InvalidOperationException("Expected an interrupted proof to be rejected");
            }
            catch (InvalidDataException) { }
            Check(File.Exists(path + ".tmp"), "retain an interrupted proof for review");
        }
        finally { Directory.Delete(temp, true); }
    }

    private static void VerifiedCleanupRestoresSetting()
    {
        var baseline = ConsoleSessions();
        var current = ConsoleSessions();
        current.Add(Child, 4);
        var owner = new ChildOwnership(Child, Logon);
        ChildCleanup decision = ChildSessionSafety.Evaluate(Parent, baseline, ChildSessionSafety.NoSession, current, owner, Logon);
        Check(decision == ChildCleanup.LogoffOwned, "recognize the owned, disconnected child");
        int restoreCalls = 0;
        Check(!ChildSessionSafety.RestoreTemporarySetting(true, decision, () => restoreCalls++),
            "wait for actual removal before restoring");
        current.Remove(Child);
        decision = ChildSessionSafety.Evaluate(Parent, baseline, ChildSessionSafety.NoSession, current, owner, null);
        Check(ChildSessionSafety.RestoreTemporarySetting(true, decision, () => restoreCalls++), "restore after verified removal");
        Check(restoreCalls == 1, "restore the prior setting exactly once");
        Check(ChildSessionSafety.RestoreTemporarySetting(false, decision, () => restoreCalls++), "Connect can leave an enabled setting in place");
        Check(restoreCalls == 1, "leave the original enabled setting alone");
        Check(ChildSessionSafety.Evaluate(Parent, baseline, ChildSessionSafety.NoSession, current, null, null) == ChildCleanup.Clear,
            "a failed connection with an empty console can restore");
        current.Remove(Parent);
        AssertDeferred(ChildSessionSafety.Evaluate(Parent, baseline, ChildSessionSafety.NoSession, current, owner, null),
            "defer when the original console is no longer visible");
    }

    private static Dictionary<uint, int> ConsoleSessions()
    {
        return new Dictionary<uint, int> { { 0, 4 }, { Parent, 0 }, { 65536, ChildSessionSafety.WtsListen } };
    }

    private static void AssertDeferred(ChildCleanup decision, string label)
    {
        Check(decision == ChildCleanup.Unverified, label);
        bool restored = false;
        Check(!ChildSessionSafety.RestoreTemporarySetting(true, decision, () => restored = true) && !restored,
            "an unverified session prevents disabling WTS");
    }

    private static void Check(bool predicate, string label)
    {
        if (!predicate) throw new InvalidOperationException(label);
    }
}
