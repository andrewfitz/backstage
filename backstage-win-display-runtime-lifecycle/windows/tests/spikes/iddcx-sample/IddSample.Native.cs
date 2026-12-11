using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Drawing;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Forms;
using System.Windows.Media.Imaging;

namespace BackstageE0
{
    public static class Native
    {
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool IsWow64Process2(IntPtr process, out ushort processMachine, out ushort nativeMachine);

        [DllImport("kernel32.dll")]
        private static extern IntPtr GetCurrentProcess();

        [DllImport("kernel32.dll")]
        public static extern uint WTSGetActiveConsoleSessionId();

        [DllImport("ntdll.dll")]
        private static extern int NtQuerySystemInformation(int type, [In, Out] uint[] info, uint length, out uint resultLength);

        [DllImport("user32.dll", SetLastError = true)]
        private static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);

        [DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        private static extern bool GetUserObjectInformation(IntPtr desktop, int index, StringBuilder name,
            uint bytes, out uint needed);

        [DllImport("user32.dll")]
        private static extern bool CloseDesktop(IntPtr desktop);

        [DllImport("user32.dll", SetLastError = true)]
        public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool SetupCopyOEMInf(string inf, string source, uint mediaType, uint style,
            StringBuilder destination, uint destinationSize, IntPtr requiredSize, IntPtr destinationComponent);

        [StructLayout(LayoutKind.Sequential)]
        private struct DeviceInterface
        {
            public uint Size;
            public Guid Class;
            public uint Flags;
            public UIntPtr Reserved;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct DeviceInfo
        {
            public uint Size;
            public Guid Class;
            public uint DevInst;
            public UIntPtr Reserved;
        }

        [DllImport("setupapi.dll", SetLastError = true)]
        private static extern IntPtr SetupDiCreateDeviceInfoList(IntPtr deviceClass, IntPtr window);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool SetupDiOpenDeviceInterface(IntPtr devices, string path, uint flags,
            ref DeviceInterface deviceInterface);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool SetupDiGetDeviceInterfaceDetail(IntPtr devices, ref DeviceInterface deviceInterface,
            IntPtr detail, uint detailSize, out uint required, ref DeviceInfo device);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool SetupDiGetDeviceInstanceId(IntPtr devices, ref DeviceInfo device,
            StringBuilder instance, uint instanceSize, out uint required);

        [DllImport("setupapi.dll")]
        private static extern bool SetupDiDestroyDeviceInfoList(IntPtr devices);

        private static ushort NativeMachine()
        {
            ushort process, native;
            if (!IsWow64Process2(GetCurrentProcess(), out process, out native))
                throw new Win32Exception();
            return process == 0 ? native : (ushort)0;
        }

        public static bool IsNativeArm64() { return NativeMachine() == 0xaa64; }

        public static bool IsNativeX64() { return NativeMachine() == 0x8664; }

        public static uint CodeIntegrityOptions()
        {
            const int systemCodeIntegrityInformation = 103;
            uint[] info = { 8, 0 };
            uint returned;
            int status = NtQuerySystemInformation(systemCodeIntegrityInformation, info, 8, out returned);
            if (status != 0 || returned != 8)
                throw new InvalidOperationException("Cannot read runtime Code Integrity. NTSTATUS " + status.ToString("X8"));
            return info[1];
        }

        public static string InputDesktopName()
        {
            const uint desktopReadObjects = 1;
            const int objectName = 2;
            IntPtr desktop = OpenInputDesktop(0, false, desktopReadObjects);
            if (desktop == IntPtr.Zero)
                throw new Win32Exception();
            try
            {
                var name = new StringBuilder(256);
                uint needed;
                if (!GetUserObjectInformation(desktop, objectName, name, 512, out needed))
                    throw new Win32Exception();
                return name.ToString();
            }
            finally { CloseDesktop(desktop); }
        }

        public static string StagePackage(string inf)
        {
            const uint sourceIsDirectory = 1;
            const uint noOverwrite = 8;
            var destination = new StringBuilder(1024);
            if (!SetupCopyOEMInf(inf, null, sourceIsDirectory, noOverwrite, destination, 1024,
                    IntPtr.Zero, IntPtr.Zero))
                throw new Win32Exception();
            return System.IO.Path.GetFileName(destination.ToString());
        }

        public static string GetDeviceInstanceId(string interfacePath)
        {
            IntPtr devices = SetupDiCreateDeviceInfoList(IntPtr.Zero, IntPtr.Zero);
            if (devices == new IntPtr(-1))
                throw new Win32Exception();
            try
            {
                var deviceInterface = new DeviceInterface { Size = (uint)Marshal.SizeOf(typeof(DeviceInterface)) };
                if (!SetupDiOpenDeviceInterface(devices, interfacePath, 0, ref deviceInterface))
                    throw new Win32Exception();

                // Passing no detail buffer still fills DeviceInfo for an existing interface.
                const int insufficientBuffer = 122;
                uint required;
                var device = new DeviceInfo { Size = (uint)Marshal.SizeOf(typeof(DeviceInfo)) };
                if (!SetupDiGetDeviceInterfaceDetail(devices, ref deviceInterface, IntPtr.Zero, 0,
                        out required, ref device) && Marshal.GetLastWin32Error() != insufficientBuffer)
                    throw new Win32Exception();

                var instance = new StringBuilder(512);
                if (!SetupDiGetDeviceInstanceId(devices, ref device, instance, 512, out required))
                    throw new Win32Exception();
                return instance.ToString();
            }
            finally { SetupDiDestroyDeviceInfoList(devices); }
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct Luid
        {
            public uint Low;
            public int High;

            public ulong Value { get { return ((ulong)(uint)High << 32) | Low; } }
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct PathSource
        {
            public Luid Adapter;
            public uint Id, ModeIndex, Status;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct PathTarget
        {
            public Luid Adapter;
            public uint Id, ModeIndex, Technology, Rotation, Scaling;
            public uint RateNumerator, RateDenominator, ScanlineOrder, Available, Status;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct DisplayPath
        {
            public PathSource Source;
            public PathTarget Target;
            public uint Flags;
        }

        [StructLayout(LayoutKind.Explicit, Size = 64)]
        private struct DisplayMode
        {
            [FieldOffset(0)] public uint InfoType;
            [FieldOffset(16)] public uint Width;
            [FieldOffset(20)] public uint Height;
            [FieldOffset(24)] public uint PixelFormat;
            [FieldOffset(28)] public int X;
            [FieldOffset(32)] public int Y;
            [FieldOffset(40)] public uint TargetWidth;
            [FieldOffset(44)] public uint TargetHeight;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct DeviceInfoHeader
        {
            public uint Type, Size;
            public Luid Adapter;
            public uint Id;
        }

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        private struct AdapterName
        {
            public DeviceInfoHeader Header;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Path;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct TargetBaseType
        {
            public DeviceInfoHeader Header;
            public uint Technology;
        }

        [DllImport("user32.dll")]
        private static extern int GetDisplayConfigBufferSizes(uint flags, out uint paths, out uint modes);

        [DllImport("user32.dll")]
        private static extern int QueryDisplayConfig(uint flags, ref uint pathCount, [Out] DisplayPath[] paths,
            ref uint modeCount, [Out] DisplayMode[] modes, IntPtr topology);

        [DllImport("user32.dll")]
        private static extern int DisplayConfigGetDeviceInfo(ref AdapterName name);

        [DllImport("user32.dll")]
        private static extern int DisplayConfigGetDeviceInfo(ref TargetBaseType target);

        public sealed class Target
        {
            public ulong AdapterLuid { get; internal set; }
            public string AdapterPath { get; internal set; }
            public ulong SourceAdapterLuid { get; internal set; }
            public uint SourceId { get; internal set; }
            public uint TargetId { get; internal set; }
            public uint BaseTechnology { get; internal set; }
            public Rectangle Bounds { get; internal set; }
            public uint PixelFormat { get; internal set; }
            public uint TargetWidth { get; internal set; }
            public uint TargetHeight { get; internal set; }
            public uint RefreshNumerator { get; internal set; }
            public uint RefreshDenominator { get; internal set; }
            public uint Rotation { get; internal set; }
            public uint Scaling { get; internal set; }
            public uint ScanlineOrder { get; internal set; }
            public bool IsCloned { get; internal set; }
        }

        private static string GetAdapterPath(Luid adapter)
        {
            var name = new AdapterName();
            name.Header.Type = 4; // DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME
            name.Header.Size = (uint)Marshal.SizeOf(typeof(AdapterName));
            name.Header.Adapter = adapter;
            int error = DisplayConfigGetDeviceInfo(ref name);
            if (error != 0)
                throw new Win32Exception(error, "Cannot read display adapter name.");
            return name.Path;
        }

        private static uint GetBaseTechnology(PathTarget path)
        {
            var target = new TargetBaseType();
            target.Header.Type = 6; // DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_BASE_TYPE
            target.Header.Size = (uint)Marshal.SizeOf(typeof(TargetBaseType));
            target.Header.Adapter = path.Adapter;
            target.Header.Id = path.Id;
            int error = DisplayConfigGetDeviceInfo(ref target);
            if (error != 0)
                throw new Win32Exception(error, "Cannot read display target technology.");
            return target.Technology;
        }

        public static Target[] ActiveTargets()
        {
            const uint onlyActivePaths = 2;
            const uint sourceMode = 1;
            const uint targetMode = 2;
            const int insufficientBuffer = 122;
            for (int attempt = 0; attempt < 5; attempt++)
            {
                uint pathCount, modeCount;
                int error = GetDisplayConfigBufferSizes(onlyActivePaths, out pathCount, out modeCount);
                if (error != 0)
                    throw new Win32Exception(error, "Cannot size the active display paths.");
                var paths = new DisplayPath[pathCount];
                var modes = new DisplayMode[modeCount];
                error = QueryDisplayConfig(onlyActivePaths, ref pathCount, paths, ref modeCount, modes, IntPtr.Zero);
                if (error == insufficientBuffer)
                    continue;
                if (error != 0)
                    throw new Win32Exception(error, "Cannot query the active display paths.");

                var targets = new List<Target>();
                for (int i = 0; i < pathCount; i++)
                {
                    DisplayPath path = paths[i];
                    if (path.Source.ModeIndex >= modeCount || modes[path.Source.ModeIndex].InfoType != sourceMode)
                        throw new InvalidOperationException("Active path has no source mode.");
                    DisplayMode mode = modes[path.Source.ModeIndex];
                    DisplayMode signal = path.Target.ModeIndex < modeCount && modes[path.Target.ModeIndex].InfoType == targetMode
                        ? modes[path.Target.ModeIndex] : new DisplayMode();
                    bool cloned = false;
                    for (int j = 0; j < pathCount; j++)
                    {
                        PathSource other = paths[j].Source;
                        bool sameSource = other.Adapter.Value == path.Source.Adapter.Value && other.Id == path.Source.Id;
                        bool samePosition = other.ModeIndex < modeCount && modes[other.ModeIndex].InfoType == sourceMode &&
                            modes[other.ModeIndex].X == mode.X && modes[other.ModeIndex].Y == mode.Y;
                        if (j != i && (sameSource || samePosition))
                            cloned = true;
                    }
                    targets.Add(new Target
                    {
                        AdapterLuid = path.Target.Adapter.Value,
                        AdapterPath = GetAdapterPath(path.Target.Adapter),
                        SourceAdapterLuid = path.Source.Adapter.Value,
                        SourceId = path.Source.Id,
                        TargetId = path.Target.Id,
                        BaseTechnology = GetBaseTechnology(path.Target),
                        Bounds = new Rectangle(mode.X, mode.Y, checked((int)mode.Width), checked((int)mode.Height)),
                        PixelFormat = mode.PixelFormat,
                        TargetWidth = signal.TargetWidth,
                        TargetHeight = signal.TargetHeight,
                        RefreshNumerator = path.Target.RateNumerator,
                        RefreshDenominator = path.Target.RateDenominator,
                        Rotation = path.Target.Rotation,
                        Scaling = path.Target.Scaling,
                        ScanlineOrder = path.Target.ScanlineOrder,
                        IsCloned = cloned
                    });
                }
                return targets.ToArray();
            }
            throw new InvalidOperationException("Display topology did not stabilize.");
        }
    }

    public sealed class SampleDevice : IDisposable
    {
        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        private struct CreateInfo
        {
            public uint Size;
            [MarshalAs(UnmanagedType.LPWStr)] public string Instance;
            public IntPtr HardwareIds, CompatibleIds, ContainerId;
            public uint Capabilities;
            [MarshalAs(UnmanagedType.LPWStr)] public string Description;
            public IntPtr Location, SecurityDescriptor;
        }

        [UnmanagedFunctionPointer(CallingConvention.Winapi, CharSet = CharSet.Unicode)]
        private delegate void CreationCallback(IntPtr handle, int result, IntPtr context,
            [MarshalAs(UnmanagedType.LPWStr)] string instance);

        [DllImport("cfgmgr32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
        private static extern int SwDeviceCreate(string enumerator, string parent, ref CreateInfo info,
            uint count, IntPtr properties, CreationCallback callback, IntPtr context, out IntPtr device);

        [DllImport("cfgmgr32.dll")]
        private static extern void SwDeviceClose(IntPtr handle);

        private IntPtr handle;
        private ManualResetEvent callbackArrived;
        private CreationCallback creationCallback;
        private int callbackResult;

        public const string Enumerator = "BackstageE0Idd";
        public const string Parent = @"HTREE\ROOT\0";
        public string RequestedInstance { get; private set; }
        public string InstanceId { get; private set; }
        public string OpenStage { get; private set; }
        public string CreateHResult { get; private set; }
        public string CallbackHResult { get; private set; }
        public uint CreateInfoSize { get; private set; }

        public SampleDevice()
        {
            RequestedInstance = Guid.NewGuid().ToString("N");
            OpenStage = "not called";
        }

        private static string FormatHResult(int result)
        {
            return "0x" + unchecked((uint)result).ToString("X8");
        }

        public void Open()
        {
            if (OpenStage != "not called")
                throw new InvalidOperationException("This software-device instance has already been used.");

            OpenStage = "prepare SW_DEVICE_CREATE_INFO";
            callbackArrived = new ManualResetEvent(false);
            creationCallback = (device, result, context, instance) =>
            {
                callbackResult = result;
                CallbackHResult = FormatHResult(result);
                InstanceId = instance;
                callbackArrived.Set();
            };

            IntPtr hardwareIds = Marshal.StringToHGlobalUni("IddSampleDriver\0");
            try
            {
                var info = new CreateInfo();
                info.Size = (uint)Marshal.SizeOf(typeof(CreateInfo));
                CreateInfoSize = info.Size;
                info.Instance = RequestedInstance;
                info.HardwareIds = hardwareIds;
                info.CompatibleIds = hardwareIds;
                info.Capabilities = 1 | 2 | 8; // Removable, SilentInstall, DriverRequired
                info.Description = "Backstage E0 Microsoft IddCx sample";
                IntPtr createdHandle;
                int result;
                OpenStage = "SwDeviceCreate call";
                try
                {
                    result = SwDeviceCreate(Enumerator, Parent, ref info, 0, IntPtr.Zero,
                        creationCallback, IntPtr.Zero, out createdHandle);
                }
                catch (DllNotFoundException error)
                {
                    OpenStage = "load cfgmgr32.dll";
                    throw new InvalidOperationException("The CLR could not load cfgmgr32.dll for SwDeviceCreate.", error);
                }
                catch (EntryPointNotFoundException error)
                {
                    OpenStage = "resolve cfgmgr32.dll!SwDeviceCreate";
                    throw new InvalidOperationException("The CLR could not resolve SwDeviceCreate in cfgmgr32.dll.", error);
                }
                CreateHResult = FormatHResult(result);
                if (result < 0)
                    throw new COMException("SwDeviceCreate returned " + CreateHResult + " before callback completion.", result);
                handle = createdHandle;
                if (handle == IntPtr.Zero)
                    throw new InvalidOperationException("SwDeviceCreate returned success without a device handle.");

                OpenStage = "wait for SwDeviceCreate callback";
                if (!callbackArrived.WaitOne(TimeSpan.FromSeconds(20)))
                    throw new TimeoutException("SwDeviceCreate did not deliver its callback.");
                OpenStage = "SwDeviceCreate callback";
                if (callbackResult < 0)
                    throw new COMException("SwDeviceCreate callback returned " + CallbackHResult + ".", callbackResult);
                if (String.IsNullOrEmpty(InstanceId))
                    throw new InvalidOperationException("The SwDeviceCreate callback returned no device instance ID.");
                OpenStage = "opened";
            }
            finally { Marshal.FreeHGlobal(hardwareIds); }
        }

        public void Dispose()
        {
            if (handle != IntPtr.Zero)
            {
                SwDeviceClose(handle);
                handle = IntPtr.Zero;
            }
            GC.KeepAlive(creationCallback);
            creationCallback = null;
            if (callbackArrived != null)
            {
                callbackArrived.Dispose();
                callbackArrived = null;
            }
        }
    }

    public sealed class PatternWindow : Form
    {
        public const int Offset = 64;
        public const int Edge = 256;
        private const int CueCellSize = 5;
        private const int CueColumns = 16;

        private static readonly Color[] first = { Color.Red, Color.Lime, Color.Blue, Color.White };
        private static readonly Color[] second = { Color.Aqua, Color.Fuchsia, Color.Yellow, Color.Black };
        private readonly byte[] cue;
        private readonly bool coverDisplay;
        private int phase, tick;

        public PatternWindow(Rectangle display) : this(display, null) { }

        public PatternWindow(Rectangle display, string frameCue) : this(display, frameCue, false) { }

        public PatternWindow(Rectangle display, string frameCue, bool coverDisplay)
        {
            this.coverDisplay = coverDisplay;
            if (!String.IsNullOrEmpty(frameCue))
                cue = Guid.ParseExact(frameCue, "N").ToByteArray();
            Text = "Backstage E0 IddCx frame pattern";
            AutoScaleMode = AutoScaleMode.None;
            FormBorderStyle = FormBorderStyle.None;
            StartPosition = FormStartPosition.Manual;
            ShowInTaskbar = false;
            TopMost = true;
            DoubleBuffered = true;
            Bounds = coverDisplay ? display : new Rectangle(display.X + Offset, display.Y + Offset, Edge, Edge);
        }

        protected override bool ShowWithoutActivation { get { return true; } }

        protected override CreateParams CreateParams
        {
            get
            {
                CreateParams parameters = base.CreateParams;
                parameters.ExStyle |= 0x08000000; // WS_EX_NOACTIVATE
                return parameters;
            }
        }

        public void PaintFrame(int newPhase)
        {
            phase = newPhase;
            tick++;
            Refresh();
            Application.DoEvents();
        }

        protected override void OnPaint(PaintEventArgs args)
        {
            if (coverDisplay)
            {
                args.Graphics.Clear(Color.Black);
                args.Graphics.TranslateTransform(Offset, Offset);
            }
            Color[] colors = phase == 0 ? first : second;
            for (int i = 0; i < colors.Length; i++)
            {
                using (var brush = new SolidBrush(colors[i]))
                    args.Graphics.FillRectangle(brush, (i % 2) * Edge / 2, (i / 2) * Edge / 2, Edge / 2, Edge / 2);
            }
            // Keep desktop composition active while each phase is sampled.
            args.Graphics.FillRectangle(tick % 2 == 0 ? Brushes.Black : Brushes.White, 8, 8, 24, 24);
            if (cue != null)
            {
                for (int bit = 0; bit < cue.Length * 8; bit++)
                {
                    args.Graphics.FillRectangle(CueBit(cue, bit, phase) ? Brushes.White : Brushes.Black,
                        CueCell(bit));
                }
            }
        }

        private static Rectangle CueCell(int bit)
        {
            // The grid stays clear of the four quadrant samples and the animated tick.
            int x = 144 + (bit % CueColumns) * CueCellSize;
            int y = 210 + (bit / CueColumns) * CueCellSize;
            return new Rectangle(x, y, CueCellSize, CueCellSize);
        }

        private static bool CueBit(byte[] frameCue, int bit, int phase)
        {
            bool set = (frameCue[bit / 8] & (1 << (bit % 8))) != 0;
            return phase == 0 ? set : !set;
        }

        public bool MatchesCapturedFrame(string capture, int phase, int width, int height)
        {
            return IsPattern(capture, phase, width, height, cue);
        }

        public static bool IsPattern(string capture, int phase, int width, int height)
        {
            return IsPattern(capture, phase, width, height, null);
        }

        private static bool IsPattern(string capture, int phase, int width, int height, byte[] frameCue)
        {
            if (String.Equals(Path.GetExtension(capture), ".jxr", StringComparison.OrdinalIgnoreCase))
            {
                // Windows Presentation Foundation exposes the native WIC JPEG XR decoder.
                using (var stream = File.OpenRead(capture))
                {
                    var decoder = new WmpBitmapDecoder(stream, BitmapCreateOptions.PreservePixelFormat,
                        BitmapCacheOption.OnLoad);
                    BitmapFrame frame = decoder.Frames[0];
                    if (frame.PixelWidth != width || frame.PixelHeight != height)
                        return false;
                    var pixels = new FormatConvertedBitmap(frame, System.Windows.Media.PixelFormats.Bgra32, null, 0);
                    int stride = Edge * 4;
                    var patch = new byte[stride * Edge];
                    pixels.CopyPixels(new System.Windows.Int32Rect(Offset, Offset, Edge, Edge), patch, stride, 0);
                    return MatchesPattern(phase, frameCue, (x, y) =>
                    {
                        int index = y * stride + x * 4;
                        return Color.FromArgb(patch[index + 2], patch[index + 1], patch[index]);
                    });
                }
            }

            using (var image = new Bitmap(capture))
            {
                if (image.Width != width || image.Height != height)
                    return false;
                return MatchesPattern(phase, frameCue, (x, y) => image.GetPixel(Offset + x, Offset + y));
            }
        }

        private static bool MatchesPattern(int phase, byte[] frameCue, Func<int, int, Color> readPixel)
        {
            Color[] colors = phase == 0 ? first : second;
            for (int i = 0; i < colors.Length; i++)
            {
                Color pixel = readPixel(((i % 2) * 2 + 1) * Edge / 4, ((i / 2) * 2 + 1) * Edge / 4);
                if (Math.Abs(pixel.R - colors[i].R) > 12 || Math.Abs(pixel.G - colors[i].G) > 12 ||
                    Math.Abs(pixel.B - colors[i].B) > 12)
                    return false;
            }
            if (frameCue != null)
            {
                for (int bit = 0; bit < frameCue.Length * 8; bit++)
                {
                    Rectangle cell = CueCell(bit);
                    Color pixel = readPixel(cell.X + CueCellSize / 2, cell.Y + CueCellSize / 2);
                    int expected = CueBit(frameCue, bit, phase) ? 255 : 0;
                    if (Math.Abs(pixel.R - expected) > 12 || Math.Abs(pixel.G - expected) > 12 ||
                        Math.Abs(pixel.B - expected) > 12)
                        return false;
                }
            }
            return true;
        }
    }
}
