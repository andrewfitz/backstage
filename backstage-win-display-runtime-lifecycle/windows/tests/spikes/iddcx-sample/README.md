# Microsoft IddCx sample in the ARM64 guest

E0 checks whether Windows in a disposable ARM64 VM can deliver changing desktop frames to Microsoft's Indirect Display Driver sample. It creates one software devnode and lets the driver expose its built-in monitors. The same build can produce an x64 package for E1.

## Build

Use the [26H2 Enterprise WDK](https://learn.microsoft.com/en-us/windows-hardware/drivers/other-wdk-downloads) for Windows build 28000. The sample is pinned to [Windows-driver-samples revision 39e0588](https://github.com/microsoft/Windows-driver-samples/tree/39e0588ea6fed6b58ae127f3ffed33c9ef7d0b98/video/IndirectDisplay) under the [Microsoft Public License](Microsoft-Sample-LICENSE.txt).

Create the source archive with Git, then copy it and this directory's scripts to the guest.

~~~sh
git init microsoft-driver-samples
git -C microsoft-driver-samples fetch --depth 1 https://github.com/microsoft/Windows-driver-samples.git 39e0588ea6fed6b58ae127f3ffed33c9ef7d0b98
git -C microsoft-driver-samples archive --format=zip --output="../microsoft-sample.zip" FETCH_HEAD LICENSE Directory.Build.props video/IndirectDisplay
~~~

Mount the ISO and run the following commands from a Windows command prompt. Replace D: with the ISO mount letter. The last command builds both architectures by default. Pass -Platform ARM64 to build only the E0 package.

~~~cmd
D:\LaunchBuildEnv.cmd x86_arm64
SetupVSEnv.cmd
powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\BackstageE0\Build-IddSample.ps1 -SourceArchive C:\BackstageE0\microsoft-sample.zip -OutputDirectory C:\BackstageE0\build
~~~

For unattended builds, call BuildEnv\SetupBuildEnv.cmd x86_arm64 and BuildEnv\SetupVSEnv.cmd from your batch file. LaunchBuildEnv.cmd opens a new interactive shell.

The build checks the upstream source hashes before applying one change to the extracted copy. It guards the call to AvRevertMmThreadCharacteristics so it only runs after successful Multimedia Class Scheduler Service registration. The native EWDK reported the unguarded call as C28183. Code analysis stays enabled. The build records the patch in package.json, preserves MSBuild binary logs, and puts driver packages under build\ARM64 and build\x64.

## Check frames

Run from elevated, native Windows PowerShell in the signed-in VM console. The ARM64 run requires Secure Boot already off and TESTSIGN active in the current boot. Supply the computer name and MachineGuid recorded for the dedicated guest and the MAC address assigned in its UTM configuration. The MAC address distinguishes an APFS clone from its original. Obtain MachineGuid from HKLM:\SOFTWARE\Microsoft\Cryptography while provisioning the guest.

~~~cmd
powershell.exe -NoProfile -STA -ExecutionPolicy Bypass -File C:\BackstageE0\Invoke-IddSample.ps1 -PackageDirectory C:\BackstageE0\build\ARM64 -ExpectedComputerName GUEST-NAME -ExpectedMachineGuid GUEST-GUID -ExpectedMacAddress GUEST-MAC
~~~

### SetupAPI comparison

Append -Enumeration Root to run the separate root-device comparison. Copy IddSample.RootDevice.cs alongside the probe scripts. The SetupAPI path registers a unique root device with the pinned INF's Root\IddSampleDriver hardware ID. It limits compatible driver enumeration to the hash-verified published OEM INF and installs the selected driver on that precise devnode. It checks the same driver binding and frames as the software-device run, and records each SetupAPI stage and any Win32 error. Cleanup removes the exact root instance before removing the staged package. The SetupAPI and software-device paths both use Windows PnP. [Microsoft SetupAPI device registration](https://learn.microsoft.com/en-us/windows/win32/api/setupapi/nf-setupapi-setupdiregisterdeviceinfo).

### Display and cleanup evidence

The script signs the package using a local test certificate, checks its catalog, stages it, and verifies which INF Windows selected for the new devnode. By default it requires exactly one active, extended target on that adapter. For several active extended sample displays, append -UseFrameCue. This selects a non-primary sample path with a desktop rectangle separate from every other active path. It checks the cue window's actual placement and verifies a per-run 128-bit grid in each frame. The grid is encoded from the recorded GUID's .NET byte representation, least-significant bit first, and inverted in the second phase. The cue identifies the dump target empirically, and both frames must share that target. The script uses the existing display layout.

If every sample display is disconnected or cloned, extend one sample monitor in Display Settings while the probe waits. Keep the guest console display active. Pass -DisplayWaitSeconds 120 for that run.

Each capture uses two fresh nonzero IddCx triggers. The report records the trigger and observed file counts for each phase. Use -FrameWaitSeconds to extend the capture wait independently of display enumeration.

The script paints two four-quadrant patterns on the selected output. It reads PNG and JPEG XR dumps from acquired swap-chain frames. Plain color verification requires a matching adapter LUID. Cue verification identifies the dump key from pixels because the dump adapter ID can differ from the display configuration LUID. Both frames must use one dump key in presentation order, and the script rechecks the active path after the final frame. The result JSON records the display path, PnP status, observed dump keys, frame formats, numbers and hashes. Keep it and the two selected images from the reported ProgramData directory. If capture fails, the capture subdirectory holds the raw dumps for diagnosis. [Microsoft IddCx frame capture](https://learn.microsoft.com/en-us/windows-hardware/drivers/display/indirect-display-debugging#indirect-display-screen-capture-debug-functionality), [Windows JPEG XR codec](https://learn.microsoft.com/en-us/windows/win32/wic/jpeg-xr-codec).

Software-device cleanup closes the handle and removes the exact device instance if PnP kept a disconnected entry. Both trials verify the instance is absent, check the staged OEM INF's hash before removing the package, clear the certificate and IddCx debug settings, and verify the console paths, modes and placement match the pre-install state. Let the script finish cleanup. After a forced termination, use the recorded device instance, OEM INF and certificate thumbprint to identify its residue, or restore the disposable guest's test-mode checkpoint. The probe refuses an existing sample package or IddCx debug configuration.

The result records the direct SwDeviceCreate HRESULT, the separate callback HRESULT and any callback device ID. If the callback omits the ID, cleanup queries PnP for a new instance with the probe's unique token and uses the exact ID PnP returns. The pinned sample app also uses the HTREE root and links Swdevice.lib. The probe binds the documented Cfgmgr32.dll export. [Microsoft SwDeviceCreate](https://learn.microsoft.com/en-us/windows/win32/api/swdevice/nf-swdevice-swdevicecreate).
