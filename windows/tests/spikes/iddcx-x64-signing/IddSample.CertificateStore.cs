using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Cryptography.X509Certificates;

namespace BackstageE1
{
    public static class CertificateStore
    {
        private static readonly IntPtr SystemRegistryUnicode = new IntPtr(13);
        private const uint LocalMachine = 0x00020000;
        private const uint AddNew = 1;

        [DllImport("crypt32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
        private static extern IntPtr CertOpenStore(IntPtr provider, uint encoding, IntPtr cryptProvider,
            uint flags, string name);

        [DllImport("crypt32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CertAddCertificateContextToStore(IntPtr store, IntPtr certificate,
            uint disposition, IntPtr addedContext);

        [DllImport("crypt32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CertCloseStore(IntPtr store, uint flags);

        private static IntPtr Open(string name)
        {
            if (name != "Root" && name != "TrustedPublisher")
                throw new ArgumentException("Unexpected trial certificate store.", "name");

            // Allow CryptoAPI to initialize the normal physical store if it is absent.
            IntPtr store = CertOpenStore(SystemRegistryUnicode, 0, IntPtr.Zero, LocalMachine, name);
            if (store == IntPtr.Zero)
                throw StoreError("Open", name, Marshal.GetLastWin32Error());
            return store;
        }

        public static void Initialize(string name)
        {
            CertCloseStore(Open(name), 0);
        }

        public static void Add(string name, X509Certificate2 certificate)
        {
            IntPtr store = Open(name);
            try
            {
                bool added = CertAddCertificateContextToStore(store, certificate.Handle, AddNew, IntPtr.Zero);
                int error = added ? 0 : Marshal.GetLastWin32Error();
                GC.KeepAlive(certificate);
                if (!added)
                    throw StoreError("Add signer to", name, error);
            }
            finally
            {
                CertCloseStore(store, 0);
            }
        }

        private static Win32Exception StoreError(string operation, string name, int error)
        {
            return new Win32Exception(error, String.Format("{0} LocalMachine {1} failed (0x{2:X8}): {3}",
                operation, name, error, new Win32Exception(error).Message));
        }
    }
}
