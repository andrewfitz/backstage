# E0 child-session connection probe

Run the probe on the dedicated Windows 11 test VM while its console user is signed in. It hosts the inbox Remote Desktop ActiveX control in a small guest window, connects to the loopback child session, and records whether the control completed logon and WTS reported a new active child ID. The probe uses the logged-in Windows session for authentication. It stops on a reported authentication dialog or logon error. [Microsoft child-session API](https://learn.microsoft.com/en-us/windows/win32/termserv/child-sessions)

From the checkout, run the read-only inspection over SSH as the same account that is signed in to the console.

```powershell
$probe = '.\windows\tests\spikes\child-session\Invoke-ChildSessionProbe.ps1'
powershell.exe -NoProfile -File $probe -ScheduleInteractive
```

Use `-Mode Diagnose` to test the viewer in the same console while leaving the WTS setting untouched. It checks ActiveX registration, class-factory and license status, control creation, its STA message loop, the child-session properties, and the event subscription. The standalone executable accepts the same `Diagnose` argument.

When the inspection shows child sessions are enabled, use the limited interactive task.

```powershell
powershell.exe -NoProfile -File $probe -ScheduleInteractive -Mode Connect
```

When the setting is disabled, run the temporary-enable mode from the dedicated VM's signed-in administrator PowerShell, or from an administrator SSH session for that same account.

```powershell
# From the signed-in administrative desktop
powershell.exe -NoProfile -File $probe -Mode EnableTemporarily

# From administrator SSH
powershell.exe -NoProfile -File $probe -ScheduleInteractive -Mode EnableTemporarily
```

Add `-OutputPath <path>` to keep the JSON Lines output. Add `-CompileOnly` to check compilation using inbox Windows PowerShell and .NET Framework. A scheduled run uses the caller's existing interactive logon and unregisters its task after the run.

For a prebuilt run, compile `ChildSessionProbe.cs` with the C# compiler against the .NET Framework 4.8.1 reference assemblies. Use `/target:exe`, the guest's platform, and references to `mscorlib.dll`, `System.dll`, `System.Drawing.dll`, and `System.Windows.Forms.dll`. Invoke the executable with `Inspect`, `Diagnose`, `Connect`, or `EnableTemporarily` from the console account's interactive task or desktop, and capture stdout and the process exit code. Each run uses a fresh temporary directory for its viewer checkpoints and session ownership evidence. [Microsoft .NET Framework reference assemblies](https://www.nuget.org/packages/Microsoft.NETFramework.ReferenceAssemblies.net481/)

A passing connection has matching child IDs in `owned_child_observed`, `connected`, and `child_cleanup`, a `setting_after` value matching `preflight`, and exit code 0. The `process_machine` and `native_machine` fields identify the actual viewer supervisor and guest architecture (`0xAA64` is ARM64, `0x8664` is x64). The log contains WTS IDs, booleans, and numeric connection or failure codes. [WTS child ID](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsgetchildsessionid), [ActiveX events](https://learn.microsoft.com/en-us/windows/win32/termserv/imstscaxevents-interface), [Windows machine codes](https://learn.microsoft.com/en-us/windows/win32/debug/pe-format#machine-types)

The probe refuses to connect if a child is already associated with its parent or another user session is present. The supervisor watches the viewer process, checks that any candidate for logoff was created by that connection, verifies the candidate ID disappeared, and restores the prior machine setting. If the session changed without ownership evidence, the probe reports `child_cleanup_unverified` and leaves that session untouched. Use the serial VM slot for the entire connection and cleanup. [WTS setting](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsenablechildsessions), [WTS logoff](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtslogoffsession)

E5 can reuse the connection evidence to test viewer visibility, rendering, stage startup, capture, input, and audio. E0 uses a visible, nonactivating viewer to reduce the variables in the connection test.

## E0 result on Windows 11 Pro ARM64

The initial native ARM64 executable ran in console session 1 on build 26100. WTS showed no existing child and a disabled machine setting. The temporary enable succeeded. The viewer reached the watchdog limit before emitting any connection events, and the connection attempt exited with `viewer_watchdog_timeout`. The supervisor found no child to clean up and restored the setting to disabled. A separate read-only invocation from the same console confirmed that state and an empty child ID after the attempt.

The inbox compilation task reached its task limit before it wrote a result. The native executable supplied the evidence above. The connection, child logon, and viewer rendering remain unverified on this image.

The updated viewer runs WinForms' STA message loop before setting properties or connecting. The supervisor reports the last flushed stage and which limit elapsed. `viewer_bootstrap` indicates it received no managed-entry checkpoint. `com_class_factory` and `activex_license_query` isolate the standalone COM checks. The `axhost_*` stages cover WinForms containment, `rdp_connect` covers the connection call, and `wait_for_child` covers WTS and ActiveX observation after the call returns. `Diagnose` emits `viewer_diagnosed` once the control is ready to connect. [Microsoft RDP ActiveX class](https://learn.microsoft.com/en-us/windows/win32/termserv/msrdpclient12notsafeforscripting), [child-session property](https://learn.microsoft.com/en-us/windows/win32/termserv/imsrdpextendedsettings-property), [ActiveX class factory](https://learn.microsoft.com/en-us/windows/win32/api/ocidl/nn-ocidl-iclassfactory2)

Offline inspection of Microsoft's ARM64 `mstscax.dll` build 26100.9549 found the class GUIDs for client versions 10–12, the IDs for `IMsRdpExtendedSettings` and `IMsTscAxEvents`, and the names `ConnectToChildSession`, `IgnoreServerGeneratedMouseMoves`, and `AdvancedSettings9`. The guest's registered class, license status, and live interface behavior are recorded by `Diagnose`. [Microsoft symbol server binary](https://msdl.microsoft.com/download/symbols/mstscax.dll/B56F3AE6FCA000/mstscax.dll)
