# E1 x64 local IddCx signing

Use the disposable x64 Windows VM for this trial. Build the Microsoft x64 sample package with the [E0 build script](../iddcx-sample/README.md). Copy the E1 directory and its sibling iddcx-sample directory to the x64 guest, keeping them side by side. The x64 guest needs the 26H2 EWDK media for local signing. The trial uses a self-signed code-signing certificate made inside that guest.

Use elevated, native Windows PowerShell. Set the name and MachineGuid from the disposable guest and the unique MAC from its UTM configuration.

~~~powershell
$probe = 'C:\BackstageE1\iddcx-x64-signing\Invoke-IddX64Signing.ps1'
$identity = @{
    ExpectedComputerName = 'GUEST-NAME'
    ExpectedMachineGuid = 'GUEST-GUID'
    ExpectedMacAddress = 'GUEST-MAC'
    TrialDirectory = 'C:\ProgramData\Backstage-E1-Trial'
}
$expiry = [datetime]'<future expiry with UTC offset>'
& $probe @identity -Mode Prepare -PackageDirectory C:\BackstageE1\build\x64 -KitRoot 'D:\Program Files\Windows Kits\10' -CertificateExpiry $expiry
~~~

Use a fresh trial directory for each signer. Prepare signs the DLL, regenerates and signs the catalog, exports the public certificate and deletes the private key. It records the hashes and expiry in trial.json. The package carries no trusted timestamp. Use the same prepared trial directory across boot configurations.

Append -Enumeration Root to Prepare for the explicit SetupAPI root-device trial. The saved method applies to Control, SecureBoot, both expiry modes, and Cleanup. A different method requires a fresh trial directory. Software enumeration is the default, including for existing trials that predate this option.

## Valid certificate trials

Run the probe from the unlocked console or from an elevated interactive scheduled task. E1 uses the E0 frame cue to identify an extended sample output when several sample monitors are active. It verifies the two patterns from JPEG XR or PNG dumps under one dump key, even if Windows reports a different adapter identifier for that key. The probe keeps the existing display layout. If all sample monitors are inactive or mirrored, extend a sample monitor in Display Settings while the probe waits and keep the original console output active.

Use -FrameWaitSeconds to extend the per-phase capture wait. The report records each trigger and its observed file counts.

1. Boot the disposable x64 VM with Secure Boot off and TESTSIGN active. Run the signing control.

   ~~~powershell
   & $probe @identity -Mode Control
   ~~~

2. Boot with Secure Boot on and TESTSIGN inactive. Run the same package with local trust. Use the retention switch on the trial intended for the expiry checks.

   ~~~powershell
   & $probe @identity -Mode SecureBoot -RetainForExpiry
   ~~~

3. If the VM supports memory integrity, repeat the local signing trial with it enabled and require observed enforcement. Use a fresh trial when another trial's package is retained for expiry.

   ~~~powershell
   & $probe @identity -Mode SecureBoot -RequireMemoryIntegrity
   ~~~

The probe checks the running boot, stages only the sample package and verifies which exact INF bound its uniquely named sample devnode. It identifies the resulting display through SetupAPI and checks two patterns in IddCx swap-chain dumps. Reports include the enumeration method, PnP problem code, boot and Code Integrity flags, catalog trust, sample-related Code Integrity and Defender events, and the paths and hashes of the two frames. Treat a known Defender status or Smart App Control state as configuration evidence. An event or a reproducible behavioral difference is needed to attribute a block to one of those features. [Microsoft Smart App Control states](https://learn.microsoft.com/windows/apps/develop/smart-app-control/test-your-app-with-smart-app-control).

## Expired certificate trials

After the recorded expiry, reboot the retained trial's x64 guest with Secure Boot on and TESTSIGN inactive. Use the existing staged package first, then test a fresh install of the same bytes. The first command checks the boot timestamp and removes the staged sample package after the load attempt. The second command tests staging again with the original signer still trusted, then clears trial trust.

~~~powershell
& $probe @identity -Mode ExpiredLoad
& $probe @identity -Mode ExpiredReinstall
~~~

Collect each mode's result.json and matched frame images from its subdirectory. Compare the boot state, package hashes and result phases. A valid control paired with a failed Secure Boot trial makes local signing unsupported in that tested configuration. A valid Secure Boot trial paired with an expired load or reinstall failure leaves the plan's timestamp decision open until the relevant result is recorded.

## Cleanup

The root trial records its exact instance after SetupAPI creates it and before persistent registration. Software enumeration closes its device handle before removing any disconnected entry. Both trials remove only the recorded device, verify its absence and compare the resulting console topology with the original baseline. They delete the OEM package only when its INF and stored catalog match. Signer preflight checks both certificate stores before importing anything. The trial records each import in trial.json and rolls back only those entries. Device, package and certificate cleanup are attempted independently.

The x64 control stopped during signer trust when the PowerShell certificate import returned access denied. A follow-up audit opened both logical stores for read/write and found the TrustedPublisher physical certificate key absent. The first CryptoAPI control created the backing store but stopped when the certificate provider could not immediately read back the publisher. With the backing store present, the exact retry verified both trust entries and staged the package. The trial now opens both normal physical stores before querying their logical views, then uses CryptoAPI to add the exact public signer only if a matching entry is absent. It records each successful add before checking readback. A denied add reports the store and native error and stops before staging. [Microsoft test certificate installation guidance](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/installing-a-test-certificate-on-a-test-computer)

A successful Secure Boot trial explicitly retained for expiry keeps the staged package and public trust for the next boot. For interrupted trials or to discard retained state, run this on the same disposable guest.

~~~powershell
& $probe @identity -Mode Cleanup
~~~

Recover an interrupted Prepare from the guest checkpoint if it ended before writing trial.json. Use the checkpoint for older trial residue without recorded device or certificate ownership. Keep the trial evidence directory for the E1 write-up.

Run Test-IddSampleTrust.ps1 for mocked signer and rollback checks and Test-IddX64TrialState.ps1 for persisted enumeration and exact-device cleanup checks. The sibling iddcx-sample/Test-IddSampleFrames.ps1 checks frame artifact selection, ordering, hashes and topology rechecks with a mocked decoder. These tests run independently of the VM.
