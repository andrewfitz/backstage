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

## Valid certificate trials

Run the probe from the unlocked console or from an elevated interactive scheduled task. If the sample's displays come up mirrored or disconnected, extend one of the sample displays in the guest's Display Settings while the probe is waiting.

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

The probe checks the running boot, stages only the sample package and verifies which exact INF bound its uniquely named software devnode. It identifies the resulting display through SetupAPI and checks two patterns in IddCx swap-chain dumps. Reports include PnP problem code, boot and Code Integrity flags, catalog trust, sample-related Code Integrity and Defender events, and the paths and hashes of the two frames. Treat a known Defender status or Smart App Control state as configuration evidence. An event or a reproducible behavioral difference is needed to attribute a block to one of those features. [Microsoft Smart App Control states](https://learn.microsoft.com/windows/apps/develop/smart-app-control/test-your-app-with-smart-app-control).

## Expired certificate trials

After the recorded expiry, reboot the retained trial's x64 guest with Secure Boot on and TESTSIGN inactive. Use the existing staged package first, then test a fresh install of the same bytes. The first command checks the boot timestamp and removes the staged sample package after the load attempt. The second command tests staging again with the original signer still trusted, then clears trial trust.

~~~powershell
& $probe @identity -Mode ExpiredLoad
& $probe @identity -Mode ExpiredReinstall
~~~

Collect each mode's result.json and matched PNGs from its subdirectory. Compare the boot state, package hashes and result phases. A valid control paired with a failed Secure Boot trial makes local signing unsupported in that tested configuration. A valid Secure Boot trial paired with an expired load or reinstall failure leaves the plan's timestamp decision open until the relevant result is recorded.

## Cleanup

Each trial closes its own software-device handle and checks that its instance disappeared. It removes its exact OEM package only if the INF and stored catalog match the trial, with no forced device uninstall. A successful Secure Boot trial explicitly retained for expiry leaves only the staged package and public trust for the next boot. For interrupted trials or to discard retained state, run this on the same disposable guest.

~~~powershell
& $probe @identity -Mode Cleanup
~~~

Recover an interrupted Prepare from the guest checkpoint if it ended before writing trial.json. Keep the trial evidence directory for the E1 write-up.
