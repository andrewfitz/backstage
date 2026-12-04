#if BACKSTAGE_E5_FRAME_HOLD
using System;
using System.Globalization;

internal static class E5VisibleProofEntry
{
#if BACKSTAGE_E5_CLOAK_PROOF
    private const string Option = "--cloaked-frame-proof=";
#else
    private const string Option = "--visible-frame-proof=";
#endif

    [STAThread]
    public static int Main(string[] args)
    {
        if (args.Length == 0 || !args[args.Length - 1].StartsWith(Option, StringComparison.Ordinal))
            return ChildSessionProbe.Main(args);
        string[] values = args[args.Length - 1].Substring(Option.Length).Split(',');
        E5PaintRegion region;
        if (!TryOptions(values, out region))
        {
            Console.WriteLine("{\"event\":\"error\",\"stage\":\"invalid_e5_visible_frame_options\"}");
            return 1;
        }
        var connect = new string[args.Length - 1];
        Array.Copy(args, connect, connect.Length);
        return ChildSessionProbe.RunFrameTrial(connect,
            new E5VisibleProofProvider(new ProtectedLauncher(), region, values[0], values[1]));
    }

    internal static bool TryOptions(string[] values, out E5PaintRegion region)
    {
        region = default(E5PaintRegion);
        int left, top, width, height;
        if (values.Length != 6 || !ChildSessionProbe.IsSha256Digest(values[0]) ||
            !ChildSessionProbe.IsSha256Digest(values[1]) ||
            !int.TryParse(values[2], NumberStyles.None, CultureInfo.InvariantCulture, out left) ||
            !int.TryParse(values[3], NumberStyles.None, CultureInfo.InvariantCulture, out top) ||
            !int.TryParse(values[4], NumberStyles.None, CultureInfo.InvariantCulture, out width) ||
            !int.TryParse(values[5], NumberStyles.None, CultureInfo.InvariantCulture, out height) ||
            width < 4 || height < 4 || width > 2048 || height > 2048)
            return false;
        region = new E5PaintRegion(left, top, width, height);
        return true;
    }

    private sealed class ProtectedLauncher : IE5VisibleProofLauncher
    {
        public IE5VisibleProofRun Start(E5VisibleProofRequest request) { return request.Viewer.StartVisibleProof(request); }
    }
}
#endif
