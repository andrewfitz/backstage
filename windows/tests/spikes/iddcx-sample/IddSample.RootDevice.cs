using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;

namespace BackstageE0
{
    public sealed class RootSampleDevice
    {
        private const uint HardwareIdProperty = 0x1; // SPDRP_HARDWAREID
        private const uint RegisterDevice = 0x19; // DIF_REGISTERDEVICE
        private const uint EnumerateSingleInf = 0x00010000; // DI_ENUMSINGLEINF
        private const uint QuietInstall = 0x00800000; // DI_QUIETINSTALL
        private const uint CompatibleDriver = 0x2; // SPDIT_COMPATDRIVER
        private const uint NoFinishInstallUi = 0x2; // DIIDFLAG_NOFINISHINSTALLUI
        public const string HardwareId = @"ROOT\IddSampleDriver";

        [StructLayout(LayoutKind.Sequential)]
        private struct DeviceInfo
        {
            public uint Size;
            public Guid Class;
            public uint DevInst;
            public UIntPtr Reserved;
        }

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        private struct DeviceInstallParams
        {
            public uint Size, Flags, FlagsEx;
            public IntPtr Parent, MessageHandler, HandlerContext, FileQueue;
            public UIntPtr ClassInstallReserved;
            public uint Reserved;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string DriverPath;
        }

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        private struct DriverInfo
        {
            public uint Size, DriverType;
            public UIntPtr Reserved;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string Description;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string Manufacturer;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string Provider;
            public System.Runtime.InteropServices.ComTypes.FILETIME Date;
            public ulong Version;
        }

        [DllImport("setupapi.dll", SetLastError = true)]
        private static extern IntPtr SetupDiCreateDeviceInfoList(ref Guid deviceClass, IntPtr window);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool SetupDiCreateDeviceInfo(IntPtr list, string instanceId, ref Guid deviceClass,
            string description, IntPtr window, uint flags, ref DeviceInfo device);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool SetupDiSetDeviceRegistryProperty(IntPtr list, ref DeviceInfo device,
            uint property, byte[] value, uint valueLength);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool SetupDiGetDeviceInstallParams(IntPtr list, ref DeviceInfo device,
            ref DeviceInstallParams parameters);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool SetupDiSetDeviceInstallParams(IntPtr list, ref DeviceInfo device,
            ref DeviceInstallParams parameters);

        [DllImport("setupapi.dll", SetLastError = true)]
        private static extern bool SetupDiBuildDriverInfoList(IntPtr list, ref DeviceInfo device, uint driverType);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool SetupDiEnumDriverInfo(IntPtr list, ref DeviceInfo device, uint driverType,
            uint index, ref DriverInfo driver);

        [DllImport("setupapi.dll", SetLastError = true)]
        private static extern bool SetupDiCallClassInstaller(uint function, IntPtr list, ref DeviceInfo device);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool SetupDiGetDeviceInstanceId(IntPtr list, ref DeviceInfo device,
            StringBuilder instanceId, uint capacity, out uint needed);

        [DllImport("newdev.dll", SetLastError = true)]
        private static extern bool DiInstallDevice(IntPtr window, IntPtr list, ref DeviceInfo device,
            ref DriverInfo driver, uint flags, out bool restartRequired);

        [DllImport("setupapi.dll")]
        private static extern bool SetupDiDestroyDeviceInfoList(IntPtr list);

        public RootSampleDevice()
        {
            RequestedInstance = @"ROOT\BackstageE0IddRoot\" + Guid.NewGuid().ToString("N");
            Stage = "not called";
        }

        public string RequestedInstance { get; private set; }
        public string InstanceId { get; private set; }
        public string Stage { get; private set; }
        public bool OwnsCandidate { get; private set; }
        public bool RestartRequired { get; private set; }
        public string Win32Error { get; private set; }

        public void Open(string publishedInf)
        {
            Open(publishedInf, null);
        }

        public void Open(string publishedInf, Action<string> recordOwnership)
        {
            if (Stage != "not called")
                throw new InvalidOperationException("This root device instance has already been used.");

            string installedInfDirectory = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "INF");
            if (!String.Equals(Path.GetDirectoryName(publishedInf), installedInfDirectory, StringComparison.OrdinalIgnoreCase) ||
                !Regex.IsMatch(Path.GetFileName(publishedInf), @"^oem[0-9]+\.inf$", RegexOptions.IgnoreCase))
                throw new ArgumentException("Expected the verified OEM INF in the Windows INF directory.", "publishedInf");

            // The pinned INF declares the Display device class.
            var displayClass = new Guid("4d36e968-e325-11ce-bfc1-08002be10318");
            Stage = "SetupDiCreateDeviceInfoList";
            IntPtr list = SetupDiCreateDeviceInfoList(ref displayClass, IntPtr.Zero);
            Check(list != new IntPtr(-1));

            try
            {
                var device = new DeviceInfo { Size = (uint)Marshal.SizeOf(typeof(DeviceInfo)) };
                Stage = "SetupDiCreateDeviceInfo";
                // Supplying a full ID with no generation flag makes an existing ID a failure.
                Check(SetupDiCreateDeviceInfo(list, RequestedInstance, ref displayClass,
                    "Backstage E0 Microsoft IddCx root sample", IntPtr.Zero, 0, ref device));
                OwnsCandidate = true;
                if (recordOwnership != null)
                {
                    Stage = "record exact root device ownership";
                    recordOwnership(RequestedInstance);
                }
                byte[] hardwareIds = Encoding.Unicode.GetBytes(HardwareId + "\0\0");
                Stage = "SetupDiSetDeviceRegistryProperty (hardware ID)";
                Check(SetupDiSetDeviceRegistryProperty(list, ref device, HardwareIdProperty, hardwareIds,
                    (uint)hardwareIds.Length));

                var parameters = new DeviceInstallParams { Size = (uint)Marshal.SizeOf(typeof(DeviceInstallParams)) };
                Stage = "SetupDiGetDeviceInstallParams";
                Check(SetupDiGetDeviceInstallParams(list, ref device, ref parameters));
                parameters.Flags |= EnumerateSingleInf | QuietInstall;
                parameters.DriverPath = publishedInf;
                Stage = "SetupDiSetDeviceInstallParams (single OEM INF)";
                Check(SetupDiSetDeviceInstallParams(list, ref device, ref parameters));
                Stage = "SetupDiCallClassInstaller (DIF_REGISTERDEVICE)";
                Check(SetupDiCallClassInstaller(RegisterDevice, list, ref device));

                var instanceId = new StringBuilder(512);
                uint needed;
                Stage = "SetupDiGetDeviceInstanceId";
                Check(SetupDiGetDeviceInstanceId(list, ref device, instanceId, 512, out needed));
                InstanceId = instanceId.ToString();
                if (!String.Equals(InstanceId, RequestedInstance, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidOperationException("The registered device ID differs from the requested root instance.");

                Stage = "SetupDiBuildDriverInfoList (single OEM INF)";
                Check(SetupDiBuildDriverInfoList(list, ref device, CompatibleDriver));
                var driver = new DriverInfo { Size = (uint)Marshal.SizeOf(typeof(DriverInfo)) };
                Stage = "SetupDiEnumDriverInfo (single OEM INF)";
                Check(SetupDiEnumDriverInfo(list, ref device, CompatibleDriver, 0, ref driver));

                bool restartRequired;
                Stage = "DiInstallDevice (selected OEM INF)";
                Check(DiInstallDevice(IntPtr.Zero, list, ref device, ref driver, NoFinishInstallUi, out restartRequired));
                RestartRequired = restartRequired;
                if (restartRequired)
                    throw new InvalidOperationException("The root sample requested a Windows restart.");
                Stage = "opened";
            }
            finally { SetupDiDestroyDeviceInfoList(list); }
        }

        private void Check(bool succeeded)
        {
            if (succeeded)
                return;
            int error = Marshal.GetLastWin32Error();
            Win32Error = "0x" + unchecked((uint)error).ToString("X8");
            throw new Win32Exception(error, Stage + " failed (" + Win32Error + "): " + new Win32Exception(error).Message);
        }
    }
}
