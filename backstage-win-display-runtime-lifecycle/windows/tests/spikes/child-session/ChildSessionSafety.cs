using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Text.RegularExpressions;

internal sealed class GuestPins
{
    internal readonly string ComputerName;
    internal readonly Guid MachineGuid;
    internal readonly string MacAddress;

    private GuestPins(string computerName, Guid machineGuid, string macAddress)
    {
        ComputerName = computerName;
        MachineGuid = machineGuid;
        MacAddress = macAddress;
    }

    internal static GuestPins Parse(string name, string guid, string mac)
    {
        Guid machineGuid;
        if (name == null || !Regex.IsMatch(name, @"\A[A-Za-z0-9][A-Za-z0-9_-]{0,14}\z") ||
            !Guid.TryParse(guid, out machineGuid) || machineGuid == Guid.Empty ||
            mac == null || !Regex.IsMatch(mac, @"\A(?:[0-9A-Fa-f]{12}|(?:[0-9A-Fa-f]{2}[:-]){5}[0-9A-Fa-f]{2})\z"))
            return null;
        string normalized = mac.Replace(":", "").Replace("-", "").ToUpperInvariant();
        if (normalized == "000000000000" || (Convert.ToByte(normalized.Substring(0, 2), 16) & 1) != 0)
            return null;
        return new GuestPins(name, machineGuid, normalized);
    }

    internal string Mismatch(string actualName, string actualGuid, IEnumerable<string> adapterMacs)
    {
        if (!string.Equals(ComputerName, actualName, StringComparison.OrdinalIgnoreCase))
            return "guest_identity_computer_name_mismatch";
        Guid guid;
        if (!Guid.TryParse(actualGuid, out guid) || MachineGuid != guid)
            return "guest_identity_machine_guid_mismatch";
        int matches = 0;
        foreach (string mac in adapterMacs)
        {
            if (string.Equals(MacAddress, mac, StringComparison.OrdinalIgnoreCase))
                matches++;
        }
        return matches == 1 ? null : "guest_identity_nic_mismatch";
    }
}

internal sealed class ChildOwnership
{
    internal readonly uint SessionId;
    internal readonly long LogonTime;

    internal ChildOwnership(uint sessionId, long logonTime)
    {
        SessionId = sessionId;
        LogonTime = logonTime;
    }

    internal void Save(string path)
    {
        string pending = path + ".tmp";
        using (var file = new FileStream(pending, FileMode.CreateNew, FileAccess.Write))
        using (var writer = new StreamWriter(file))
        {
            writer.WriteLine(SessionId.ToString(CultureInfo.InvariantCulture));
            writer.WriteLine(LogonTime.ToString(CultureInfo.InvariantCulture));
            writer.Flush();
            file.Flush(true);
        }
        File.Move(pending, path);
    }

    internal static ChildOwnership Read(string path)
    {
        string[] lines;
        try { lines = File.ReadAllLines(path); }
        catch (FileNotFoundException)
        {
            try { File.GetAttributes(path + ".tmp"); }
            catch (FileNotFoundException) { return null; }
            throw new InvalidDataException("An ownership write was interrupted.");
        }

        uint id;
        long logon;
        if (lines.Length != 2 || !uint.TryParse(lines[0], NumberStyles.None, CultureInfo.InvariantCulture, out id) ||
            !long.TryParse(lines[1], NumberStyles.None, CultureInfo.InvariantCulture, out logon) || logon <= 0)
            throw new InvalidDataException("The child ownership record is invalid.");
        return new ChildOwnership(id, logon);
    }
}

internal enum ChildCleanup
{
    Clear,
    LogoffOwned,
    Unverified
}

internal static class ChildSessionSafety
{
    internal const uint NoSession = uint.MaxValue;
    internal const int WtsListen = 6;

    internal static bool AllowsUnprotectedMutation(string mode, Func<bool> verifyUnelevatedMedium)
    {
        return mode == "Connect" && verifyUnelevatedMedium();
    }

    internal static bool TaskSchedulerReportsMissingTask(Exception error)
    {
        const int missingTask = unchecked((int)0x80070002);
        var invocation = error as TargetInvocationException;
        return error.HResult == missingTask ||
               (invocation != null && invocation.InnerException != null && invocation.InnerException.HResult == missingTask);
    }

    internal static ChildCleanup Evaluate(uint parent, IDictionary<uint, int> baseline, uint associated,
                                          IDictionary<uint, int> current, ChildOwnership own, long? currentLogon)
    {
        uint ownedId = own == null ? NoSession : own.SessionId;
        int parentState;
        if (!current.TryGetValue(parent, out parentState) || parentState != 0)
            return ChildCleanup.Unverified;
        if (own != null && (ownedId == 0 || ownedId == parent || ownedId == NoSession || baseline.ContainsKey(ownedId)))
            return ChildCleanup.Unverified;
        foreach (var session in current)
        {
            if (session.Key != 0 && session.Key != parent && session.Key != ownedId && session.Value != WtsListen)
                return ChildCleanup.Unverified;
        }
        if (associated != NoSession && (own == null || associated != ownedId))
            return ChildCleanup.Unverified;
        int childState;
        if (own != null && current.TryGetValue(ownedId, out childState))
            return childState != WtsListen && currentLogon == own.LogonTime ? ChildCleanup.LogoffOwned : ChildCleanup.Unverified;
        return associated == NoSession ? ChildCleanup.Clear : ChildCleanup.Unverified;
    }

    internal static bool RestoreTemporarySetting(bool restoreNeeded, ChildCleanup cleanup, Action restore)
    {
        if (!restoreNeeded)
            return true;
        if (cleanup != ChildCleanup.Clear)
            return false;
        restore();
        return true;
    }
}
