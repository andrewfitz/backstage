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

A passing connection has matching child IDs in `owned_child_observed`, `connected`, and `child_cleanup`, a `setting_after` value matching `preflight`, and exit code 0. The `process_machine` and `native_machine` fields identify the actual viewer supervisor and guest architecture (`0xAA64` is ARM64, `0x8664` is x64). The log contains WTS IDs, booleans, and numeric connection or failure codes. [WTS child ID](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsgetchildsessionid), [ActiveX events](https://learn.microsoft.com/en-us/windows/win32/termserv/imstscaxevents-interface), [Windows machine codes](https://learn.microsoft.com/en-us/windows/win32/debug/pe-format#machine-types)

The probe refuses to connect if a child is already associated with its parent or another user session is present. The supervisor watches the viewer process, checks that any candidate for logoff was created by that connection, verifies the candidate ID disappeared, and restores the prior machine setting. If the session changed without ownership evidence, the probe reports `child_cleanup_unverified` and leaves that session untouched. Use the serial VM slot for the entire connection and cleanup. [WTS setting](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsenablechildsessions), [WTS logoff](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtslogoffsession)

E5 can reuse the connection evidence to test viewer visibility, rendering, stage startup, capture, input, and audio. E0 uses a visible, nonactivating viewer to reduce the variables in the connection test.
