# E0 child-session connection probe

Run the probe on the dedicated Windows 11 test VM while its console user is signed in. It hosts the inbox Remote Desktop ActiveX control in a small guest window, connects to the loopback child session, and records whether the control completed logon and WTS reported a new active child ID. The probe uses the logged-in Windows session for authentication. It stops on a reported authentication dialog or logon error. [Microsoft child-session API](https://learn.microsoft.com/en-us/windows/win32/termserv/child-sessions)

From the checkout, run the read-only inspection over SSH as the same account that is signed in to the console.

```powershell
$probe = '.\windows\tests\spikes\child-session\Invoke-ChildSessionProbe.ps1'
powershell.exe -NoProfile -File $probe -ScheduleInteractive
```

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

For a prebuilt run, compile `ChildSessionProbe.cs` with the C# compiler against the .NET Framework 4.8.1 reference assemblies. Use `/target:exe`, the guest's platform, and references to `mscorlib.dll`, `System.dll`, `System.Drawing.dll`, and `System.Windows.Forms.dll`. Place the executable in a fresh directory writable by the console account. Invoke it with `Inspect`, `Connect`, or `EnableTemporarily` from that account's interactive task or desktop, and capture stdout and the process exit code. [Microsoft .NET Framework reference assemblies](https://www.nuget.org/packages/Microsoft.NETFramework.ReferenceAssemblies.net481/)

A passing connection has matching child IDs in `owned_child_observed`, `connected`, and `child_cleanup`, a `setting_after` value matching `preflight`, and exit code 0. The `process_machine` and `native_machine` fields identify the actual viewer supervisor and guest architecture (`0xAA64` is ARM64, `0x8664` is x64). The log contains WTS IDs, booleans, and numeric connection or failure codes. [WTS child ID](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsgetchildsessionid), [ActiveX events](https://learn.microsoft.com/en-us/windows/win32/termserv/imstscaxevents-interface), [Windows machine codes](https://learn.microsoft.com/en-us/windows/win32/debug/pe-format#machine-types)

The probe refuses to connect if a child is already associated with its parent or another user session is present. The supervisor watches the viewer process, checks that any candidate for logoff was created by that connection, verifies the candidate ID disappeared, and restores the prior machine setting. If the session changed without ownership evidence, the probe reports `child_cleanup_unverified` and leaves that session untouched. Use the serial VM slot for the entire connection and cleanup. [WTS setting](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsenablechildsessions), [WTS logoff](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtslogoffsession)

E5 can reuse the connection evidence to test viewer visibility, rendering, stage startup, capture, input, and audio. E0 uses a visible, nonactivating viewer to reduce the variables in the connection test.

## E0 result on Windows 11 Pro ARM64

The native ARM64 executable ran in console session 1 on build 26100. WTS showed no existing child and a disabled machine setting. The temporary enable succeeded. The viewer reached the watchdog limit before emitting any connection events, and the connection attempt exited with `viewer_watchdog_timeout`. The supervisor found no child to clean up and restored the setting to disabled. A separate read-only invocation from the same console confirmed that state and an empty child ID after the attempt.

The inbox compilation task reached its task limit before it wrote a result. The native executable supplied the evidence above. The connection, child logon, and viewer rendering remain unverified on this image.
