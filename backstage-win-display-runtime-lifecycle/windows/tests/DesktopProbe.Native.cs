using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Text;

public static class BackstageDesktopProbe
{
    private const uint DisplayRequired = 0x00000002;
    private const uint Continuous = 0x80000000;

    [StructLayout(LayoutKind.Sequential)]
    private struct Point
    {
        public int X;
        public int Y;
    }

    [DllImport("kernel32.dll")]
    public static extern uint WTSGetActiveConsoleSessionId();

    [DllImport("kernel32.dll")]
    private static extern uint SetThreadExecutionState(uint flags);

    public static uint HoldDisplayAwake()
    {
        uint previous = SetThreadExecutionState(Continuous | DisplayRequired);
        if (previous == 0)
            throw new InvalidOperationException("Could not request the fixture display to stay awake.");
        return previous;
    }

    public static uint RestoreExecutionState(uint previous)
    {
        uint released = SetThreadExecutionState(Continuous | previous);
        if (released == 0)
            throw new InvalidOperationException("Could not restore the fixture worker's execution state.");
        return released;
    }

    [DllImport("wtsapi32.dll", SetLastError = true)]
    private static extern bool WTSIsChildSessionsEnabled(out bool enabled);

    [DllImport("wtsapi32.dll", SetLastError = true)]
    private static extern bool WTSGetChildSessionId(out uint sessionId);

    [DllImport("winmm.dll")]
    public static extern uint waveOutGetNumDevs();

    [DllImport("user32.dll")]
    public static extern bool SetProcessDPIAware();

    [DllImport("user32.dll", SetLastError = true)]
    private static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool CloseDesktop(IntPtr desktop);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool GetUserObjectInformation(
        IntPtr desktop, int index, StringBuilder name, uint size, out uint needed);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool ClientToScreen(IntPtr window, ref Point point);

    [DllImport("user32.dll")]
    private static extern IntPtr WindowFromPoint(Point point);

    [DllImport("user32.dll")]
    private static extern IntPtr GetAncestor(IntPtr window, uint flags);

    [DllImport("user32.dll")]
    private static extern bool IsWindowVisible(IntPtr window);

    [DllImport("user32.dll")]
    private static extern bool IsIconic(IntPtr window);

    public sealed class PixelSample
    {
        public string Color { get; set; }
        public int ScreenX { get; set; }
        public int ScreenY { get; set; }
        public bool FixtureVisible { get; set; }
        public bool FixtureMinimized { get; set; }
        public bool PointHitsFixture { get; set; }
    }

    public static int QueryChildSessions(out bool enabled)
    {
        return WTSIsChildSessionsEnabled(out enabled) ? 0 : Marshal.GetLastWin32Error();
    }

    public static int QueryChildSessionId(out uint sessionId)
    {
        return WTSGetChildSessionId(out sessionId) ? 0 : Marshal.GetLastWin32Error();
    }

    public static string InputDesktopName()
    {
        const uint DesktopReadObjects = 0x0001;
        const int UserObjectName = 2;
        IntPtr desktop = OpenInputDesktop(0, false, DesktopReadObjects);
        if (desktop == IntPtr.Zero)
            throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());

        try
        {
            var name = new StringBuilder(256);
            uint capacity = (uint)(name.Capacity * sizeof(char));
            uint needed;
            if (!GetUserObjectInformation(desktop, UserObjectName, name, capacity, out needed))
                throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            return name.ToString();
        }
        finally
        {
            CloseDesktop(desktop);
        }
    }

    public static PixelSample ObserveScreenPixel(IntPtr window, int clientX, int clientY)
    {
        var point = new Point { X = clientX, Y = clientY };
        if (!ClientToScreen(window, ref point))
            throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());

        using (var bitmap = new Bitmap(1, 1, PixelFormat.Format32bppArgb))
        {
            using (Graphics graphics = Graphics.FromImage(bitmap))
                graphics.CopyFromScreen(point.X, point.Y, 0, 0, bitmap.Size);

            Color color = bitmap.GetPixel(0, 0);
            const uint RootAncestor = 2;
            IntPtr hit = WindowFromPoint(point);
            return new PixelSample
            {
                Color = String.Format("{0:X2}{1:X2}{2:X2}", color.R, color.G, color.B),
                ScreenX = point.X,
                ScreenY = point.Y,
                FixtureVisible = IsWindowVisible(window),
                FixtureMinimized = IsIconic(window),
                PointHitsFixture = hit != IntPtr.Zero && GetAncestor(hit, RootAncestor) == window
            };
        }
    }
}
