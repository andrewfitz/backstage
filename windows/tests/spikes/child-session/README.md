# E0 child-session connection probe

Run the probe on the dedicated Windows 11 test VM while its console user is signed in. It hosts the inbox Remote Desktop ActiveX control in a small guest window, connects to the loopback child session, and records whether the control completed logon and WTS reported a new active child ID. The probe uses the logged-in Windows session for authentication. It stops on a reported authentication dialog or logon error. [Microsoft child-session API](https://learn.microsoft.com/en-us/windows/win32/termserv/child-sessions)

From the checkout, run the read-only inspection over SSH as the same account that is signed in to the console.

```powershell
$probe = '.\windows\tests\spikes\child-session\Invoke-ChildSessionProbe.ps1'
powershell.exe -NoProfile -File $probe -ScheduleInteractive
```

Use `-Mode Diagnose` to test the viewer in the same console while leaving the WTS setting untouched. It checks ActiveX registration, class-factory and license status, control creation, its STA message loop, the child-session properties, and the event subscription. The standalone executable accepts the same `Diagnose` argument.

For a connection, supply the computer name and MachineGuid recorded for the dedicated guest and the distinct NIC MAC assigned in its UTM configuration. A disk clone can have the original machine name and MachineGuid. The executable reads the local machine name and registry and requires exactly one interface with the expected MAC before it can connect or enable WTS. The operator pins all three values before dispatch.

```powershell
$guest = @{
    ExpectedComputerName = 'GUEST-NAME'
    ExpectedMachineGuid = 'GUEST-GUID'
    ExpectedMacAddress = 'GUEST-MAC'
}

# When child sessions are already enabled
& $probe -ScheduleInteractive -Mode Connect @guest
```

For an elevated connection attempt or temporary WTS enable, use the protected prebuilt launcher below from the dedicated VM's elevated interactive console. Both the executable and the source-compiling wrapper allow ordinary `Connect` only from an unelevated medium-integrity process with WTS already enabled.

Add `-OutputPath <path>` to keep the JSON Lines output. Add `-CompileOnly` to check compilation using inbox Windows PowerShell and .NET Framework. A scheduled run uses the caller's existing interactive logon and unregisters its task after the run.

For a prebuilt run, compile `ChildSessionProbe.cs`, `ChildSessionSafety.cs`, `LimitedNativeViewer.cs`, and `ScheduledLimitedWorker.cs` together against the .NET Framework 4.8.1 reference assemblies. Use `/target:exe`, the guest's platform, and references to `mscorlib.dll`, `System.dll`, `System.Core.dll`, `System.Drawing.dll`, `System.Windows.Forms.dll`, and `Microsoft.CSharp.dll`. Invoke the executable from the console account's interactive task or desktop and capture stdout and its exit code. `Inspect` and `Diagnose` take no pins. Pass the same three pins as positional arguments to the connection modes. [Microsoft .NET Framework reference assemblies](https://www.nuget.org/packages/Microsoft.NETFramework.ReferenceAssemblies.net481/)

```powershell
.\ChildSessionProbe.exe Connect GUEST-NAME GUEST-GUID GUEST-MAC
```

A passing connection has matching child IDs in `owned_child_observed`, `connected`, and `child_cleanup`, a `setting_after` value matching `preflight`, and exit code 0. The `process_machine` and `native_machine` fields identify the actual viewer supervisor and guest architecture (`0xAA64` is ARM64, `0x8664` is x64). The log contains WTS IDs, booleans, and numeric connection or failure codes. [WTS child ID](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsgetchildsessionid), [ActiveX events](https://learn.microsoft.com/en-us/windows/win32/termserv/imstscaxevents-interface), [Windows machine codes](https://learn.microsoft.com/en-us/windows/win32/debug/pe-format#machine-types)

The probe refuses to connect if a child is already associated with its parent or another user session is present. The supervisor waits for the viewer to exit and verifies the recorded child ID and WTS logon timestamp before logging it off. It checks for an empty child association and other sessions again immediately before disabling a temporary setting. Use the serial VM slot for the entire connection and cleanup. [WTS setting](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsenablechildsessions), [WTS logoff](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtslogoffsession)

An uncertain cleanup returns a structured error and retains the recovery record outside the viewer's temporary directory. `child_recovery_retained` supplies the run ID under `%LOCALAPPDATA%\BackstageTests\ChildSessionRecovery`. The record includes the original setting and parent session, the owned child ID and logon timestamp when established, and separate observations of any unverified candidates. `setting_restore_deferred` means the shared setting stayed enabled pending verified cleanup. The recovery record blocks another connection from that console profile until the retained attempt is resolved. Inspection and diagnosis remain available.

Run the deterministic safety checks from this directory with PowerShell. They use simulated identities and session inventories and a temporary filesystem directory.

```powershell
Add-Type -Path ./ChildSessionSafety.cs, ./ChildSessionSafety.Tests.cs
[ChildSessionSafetyTests]::Run()
```

E5 can reuse the connection evidence to test viewer visibility, rendering, stage startup, capture, input, and audio. E0 uses a visible, nonactivating viewer to reduce the variables in the connection test.

## E0 result on Windows 11 Pro ARM64

The initial native ARM64 executable ran in console session 1 on build 26100. WTS showed no existing child and a disabled machine setting. The temporary enable succeeded. The viewer reached the watchdog limit before emitting any connection events, and the connection attempt exited with `viewer_watchdog_timeout`. The supervisor found no child to clean up and restored the setting to disabled. A separate read-only invocation from the same console confirmed that state and an empty child ID after the attempt.

The inbox compilation task reached its task limit before it wrote a result. The native executable supplied the evidence above. The connection, child logon, and viewer rendering remain unverified on this image.

The updated viewer runs WinForms' STA message loop before setting properties or connecting. The supervisor reports the last flushed stage and which limit elapsed. `viewer_bootstrap` indicates it received no managed-entry checkpoint. `com_class_factory` and `activex_license_query` isolate the standalone COM checks. The `axhost_*` stages cover WinForms containment, `rdp_connect` covers the connection call, and `wait_for_child` covers WTS and ActiveX observation after the call returns. `Diagnose` emits `viewer_diagnosed` once the control is ready to connect. [Microsoft RDP ActiveX class](https://learn.microsoft.com/en-us/windows/win32/termserv/msrdpclient12notsafeforscripting), [child-session property](https://learn.microsoft.com/en-us/windows/win32/termserv/imsrdpextendedsettings-property), [ActiveX class factory](https://learn.microsoft.com/en-us/windows/win32/api/ocidl/nn-ocidl-iclassfactory2)

Offline inspection of Microsoft's ARM64 `mstscax.dll` build 26100.9549 found the class GUIDs for client versions 10–12, the IDs for `IMsRdpExtendedSettings` and `IMsTscAxEvents`, and the names `ConnectToChildSession`, `IgnoreServerGeneratedMouseMoves`, and `AdvancedSettings9`. The guest's registered class, license status, and live interface behavior are recorded by `Diagnose`. [Microsoft symbol server binary](https://msdl.microsoft.com/download/symbols/mstscax.dll/B56F3AE6FCA000/mstscax.dll)

On the 26100.9711 ARM64 guest, `Diagnose` reached the viewer's managed entry and initialized STA OLE. The process registry view reported `mstscax.dll` for classes 10, 11, and 12. The inbox DLL reported file version `6.2.26100.9711`. `CoGetClassObject` for class 12 with `CLSCTX_INPROC_SERVER` and `IID_IClassFactory` returned `0x80040111` (`CLASS_E_CLASSNOTAVAILABLE`) before licensing or AxHost creation. Classes 10 and 11 were observed in the registry during this run. The task skipped the connection and postflight confirmed a disabled WTS setting and an empty child ID. [COM class factory API](https://learn.microsoft.com/en-us/windows/win32/api/combaseapi/nf-combaseapi-cogetclassobject), [class availability HRESULT](https://learn.microsoft.com/en-us/windows/win32/api/combaseapi/nf-combaseapi-dllgetclassobject)

## Native factory matrix

Build `RdpFactoryMatrix.cpp` from the ARM64 or x64 EWDK shell.

```bat
cl /nologo /std:c++17 /EHsc /W4 /WX /MT RdpFactoryMatrix.cpp /link ole32.lib advapi32.lib uuid.lib
```

Run each class in its own bounded interactive task on Windows 11 24H2 for each architecture under test. Supply `12`, `11`, or `10` as the sole argument and save stdout separately. The matrix executable prints its actual process architecture and token elevation, and reads the merged, machine and user `InprocServer32` keys in the default, explicit 64-bit and explicit 32-bit views. The effective COM configuration depends on the process token and UAC state. [Registry views](https://learn.microsoft.com/en-us/windows/win32/winprog64/accessing-an-alternate-registry-view), [merged classes registry](https://learn.microsoft.com/en-us/windows/win32/sysinfo/merged-view-of-hkey-classes-root)

Each invocation queries `IClassFactory` and `IClassFactory2` independently, reads the license status when available, and attempts `CoCreateInstance` and interface discovery. Activation uses `CLSCTX_INPROC_SERVER` (`0x1`) in the process's architecture. The `CLSCTX_ACTIVATE_32_BIT_SERVER` and `CLSCTX_ACTIVATE_64_BIT_SERVER` flags select the architecture of out-of-process servers. This probe stops after local activation and interface checks. A `complete` event marks collected results, including any rejected HRESULTs. Use the evidence to select a single class that activates and exposes the required interfaces on the supported architectures. [COM activation contexts](https://learn.microsoft.com/en-us/windows/win32/api/wtypesbase/ne-wtypesbase-clsctx), [class licensing interface](https://learn.microsoft.com/en-us/windows/win32/api/ocidl/nn-ocidl-iclassfactory2)

### Native ARM64 results on build 26100.9711

| Class | `IClassFactory` | `IClassFactory2` | `CoCreateInstance` | Required interfaces |
| --- | --- | --- | --- | --- |
| 12 | `0x80040111` | `0x80040111` | `0x80040111` | Instance unavailable |
| 11 | `S_OK` | `0x80040111` | `S_OK` | Extended settings, dispatch, `AdvancedSettings9` and the RDP event connection point all resolved |
| 10 | `S_OK` | `0x80040111` | `S_OK` | Extended settings, dispatch, `AdvancedSettings9` and the RDP event connection point all resolved |

All three used the native ARM64 console with STA OLE and `mstscax.dll` loaded. Machine and merged registrations pointed to `mstscax.dll` with `Apartment` threading in all three registry views. Each per-user lookup returned `ERROR_FILE_NOT_FOUND`.

The class 11 E0 probe records the licensed factory as optional diagnostic evidence and creates the unlicensed control through in-process `CoCreateInstance`, which uses the standard factory. [Class 11 control](https://learn.microsoft.com/en-us/windows/win32/termserv/msrdpclient11notsafeforscripting), [standard instance creation](https://learn.microsoft.com/en-us/windows/win32/api/combaseapi/nf-combaseapi-cocreateinstance)

For a separately pinned native diagnostic, compile the viewer with `/DBACKSTAGE_E0_DIAGNOSTIC_RDP_CLASS10`. The viewer reports `native_rdp_control_class` with value 10 at creation and uses class 10 for the same guarded child-session sequence. Compare one limited-token trial at 1024×768 against the same-build class 11 result. The default build selects class 11. [Class 10 control](https://learn.microsoft.com/en-us/windows/win32/termserv/msrdpclient10notsafeforscripting)

Live class 11 `Diagnose` reached the STA message loop and AxHost handle creation on ARM64. Standard `CoCreateInstance` returned `S_OK`. The last checkpoint was `axhost_com_instance_ready` inside the host's handle creation. The stage watchdog stopped the worker before `axhost_handle_ready` or `viewer_diagnosed`. The task skipped the connection. An independent postflight confirmed that the WTS setting was still disabled and the child ID remained empty. Task Scheduler confirmed removal of the temporary task. The child connection and x64 runtime matrix remain unverified.

### Native OLE viewer

`RdpNativeHost.cpp` hosts class 11 in a fixed-size, nonactivating Win32 window from the signed-in console. It emits a marker before and after each OLE call, including client-site attachment, persistence initialization, in-place display and detachment. `native_host_ready` requires a valid control window beneath the host. A successful process exit also requires teardown to finish.

```bat
cl /nologo /std:c++17 /EHsc /W4 /WX /MT RdpNativeHost.cpp /link ole32.lib oleaut32.lib user32.lib uuid.lib wtsapi32.lib advapi32.lib
```

Run `RdpNativeHost.exe` without arguments in a bounded interactive task and capture stdout for read-only containment. The host reports `native_host_ready` after confirming that the ActiveX window belongs to the local container. [Client-site attachment](https://learn.microsoft.com/en-us/windows/win32/api/oleidl/nf-oleidl-ioleobject-setclientsite), [persistence initialization](https://learn.microsoft.com/en-us/windows/win32/api/ocidl/nf-ocidl-ipersiststreaminit-initnew), [OLE activation](https://learn.microsoft.com/en-us/windows/win32/api/oleidl/nf-oleidl-ioleobject-doverb)

Place the same-architecture `RdpNativeHost.exe` alongside the prebuilt C# supervisor. Run native diagnosis first and check for `native_host_ready` and exit code 0. A supervised connection checks containment again, configures the fixed loopback child-session properties, and subscribes to the RDP events before requesting authorization. The supervisor rechecks the guest pins and WTS inventory at that point. In temporary-enable mode it enables WTS only after that readiness check. [Child-session property](https://learn.microsoft.com/en-us/windows/win32/termserv/imsrdpextendedsettings-property), [RDP connection events](https://learn.microsoft.com/en-us/windows/win32/termserv/imstscaxevents-interface)

```powershell
.\ChildSessionProbe.exe Diagnose --native-host
# On a guest where WTS is already enabled
.\ChildSessionProbe.exe Connect GUEST-NAME GUEST-GUID GUEST-MAC --native-host
```

For the PowerShell wrapper, place `RdpNativeHost.exe` alongside the script and pass `-NativeHost` with the same modes and pins. The stable connection evidence combines `rdp_login_complete`, a durable WTS child ID and logon timestamp, and `native_connection_confirmed`. The supervisor authorizes the native worker to disconnect after recording ownership. It handles logoff and restoration using the same rules as the managed path. Both the native wait and the supervisor watchdog are bounded. An authentication warning is an observable failure, and the host accepts no credential inputs. [Connected state](https://learn.microsoft.com/en-us/windows/win32/termserv/imstscax-connected)

### Live ARM64 native result

The limited-token console diagnosis produced `native_host_ready` and exited 0. Client-site attachment, persistence initialization, in-place activation, child-window verification and OLE teardown all returned `S_OK`. WTS was disabled and the parent had no child session.

The guarded elevated run passed the external pins and empty-session checks. Loopback property verification and event subscription succeeded before the supervisor temporarily enabled WTS and authorized the call. `Connect` returned `0x80020009` (`DISP_E_EXCEPTION`). The trace recorded no connecting, authentication, or logon event and no child ID. That run captured the dispatch HRESULT alone. [Automation exception reporting](https://learn.microsoft.com/en-us/windows/win32/api/oaidl/nf-oaidl-idispatch-invoke)

The native disconnect and teardown steps returned `S_OK`. The supervisor reported `child_cleanup` with `no_child` and restored WTS to disabled. A separate inspection confirmed the disabled setting and an empty child ID. Both interactive tasks were removed. This run verified native containment and cleanup on ARM64. A child connection remains unconfirmed.

### Connect diagnostics

The native worker rechecks the disconnected control state, fixed `localhost` server, `ConnectToChildSession`, and WTS enabled and empty-child state after authorization and just before `Connect`. A failed required readback stops the connection. The worker also attempts to read `IgnoreServerGeneratedMouseMoves` and reports the HRESULT if the control does not expose that getter. Its setter must succeed. The configured loopback, child-session flag, event subscription and pre-Connect WTS enable match the documented sequence and the E0 plan. Audio mode 2 is the documented “Do not play” setting. The observed dispatch HRESULT alone leaves the cause of the failure unresolved. [Child-session sequence](https://learn.microsoft.com/en-us/windows/win32/termserv/child-sessions), [required Connect property](https://learn.microsoft.com/en-us/windows/win32/termserv/imstscax-connect), [audio mode](https://learn.microsoft.com/en-us/windows/win32/termserv/imsrdpclientadvancedsettings5-audioredirectionmode)

On a failed `Connect` invocation, the worker takes ownership of the immediate thread `IErrorInfo` before another COM call. The `native_connect_com_error` event exposes the dispatch HRESULT and numeric exception codes. `native_com_details_retained` identifies a private JSON report under `%LOCALAPPDATA%\BackstageTests\ChildSessionDiagnostics\<run-id>.json`. It contains the `EXCEPINFO` fields, deferred-fill result, available `IErrorInfo` fields and `ISupportErrorInfo` results. It includes ActiveX-supplied text, so keep the report in the test account profile and share only the required redacted fields. `native_com_scratch_retained` identifies a scratch directory preserved after an unsuccessful report move or unverified worker termination. [EXCEPINFO](https://learn.microsoft.com/en-us/windows/win32/api/oaidl/ns-oaidl-excepinfo), [IErrorInfo lifetime](https://learn.microsoft.com/en-us/windows/win32/api/oleauto/nf-oleauto-geterrorinfo), [error-info support](https://learn.microsoft.com/en-us/windows/win32/api/oaidl/nn-oaidl-isupporterrorinfo)

The ARM64 diagnostic run verified the disconnected state, loopback server, both extended settings and enabled WTS with no child. `Connect` returned `DISP_E_EXCEPTION` (`0x80020009`) with `EXCEPINFO.scode` set to `E_INVALIDARG` (`0x80070057`). The exception contained no source, description, or deferred fill. `GetErrorInfo` returned `S_FALSE`, and the control returned `E_NOINTERFACE` for `ISupportErrorInfo`. No RDP event or child ID was observed. The temporary task was removed, and independent inspection confirmed the original disabled WTS setting and an empty child ID. [COM HRESULTs](https://learn.microsoft.com/en-us/windows/win32/com/com-error-codes-1)

`IMsTscAx::Connect` has no method arguments, and the documented `Server` requirement passed readback. `UserName` is optional and child sessions normally use the existing logon. The probe leaves the class's authentication level, color depth and `RDPPort` defaults in place. The effective desktop dimensions were unmeasured. With zero or unset desktop dimensions, the control uses its own dimensions, so the contained control's client rectangle and desktop dimension properties are concrete readbacks for this failure. Microsoft does not document a specific `E_INVALIDARG` cause for `Connect`. [Connect](https://learn.microsoft.com/en-us/windows/win32/termserv/imstscax-connect), [UserName](https://learn.microsoft.com/en-us/windows/win32/termserv/imstscax-username), [desktop width](https://learn.microsoft.com/en-us/windows/win32/termserv/imstscax-desktopwidth), [desktop height](https://learn.microsoft.com/en-us/windows/win32/termserv/imstscax-desktopheight), [color depth](https://learn.microsoft.com/en-us/windows/win32/termserv/imsrdpclient-colordepth), [authentication level](https://learn.microsoft.com/en-us/windows/win32/termserv/imsrdpclientadvancedsettings4-authenticationlevel), [RDPPort](https://learn.microsoft.com/en-us/windows/win32/termserv/imsrdpclientadvancedsettings-rdpport)

The current native host reports the host and contained control's client dimensions in their Win32 client coordinate space, the control's DPI, and readbacks for `DesktopWidth`, `DesktopHeight`, `ColorDepth`, and `RDPPort`. A guarded connection measures them immediately before the final WTS readback and `Connect`. Run `RdpNativeHost.exe` or `ChildSessionProbe.exe Diagnose --native-host` in the signed-in console to collect the same measurements without enabling WTS or attempting a connection. [Client dimensions](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getclientrect)

Append `--desktop-1024x768` after `--native-host`, or use `-ExplicitDesktopSize` with `-NativeHost` in the PowerShell wrapper, for a separate size experiment. The host logs `native_desktop_size_opt_in` before setting both documented desktop dimensions and requires exact readback of the chosen 1024 × 768 size. Diagnose still skips the connection in this mode. The default path measures the class defaults.

### CredSSP connection trial

The native viewer now reads the control's initial `EnableCredSspSupport` value and sets it to
`VARIANT_TRUE` through `AdvancedSettings9` after configuring the loopback child session. It
requires a strict boolean readback before requesting authorization and again immediately before
the final WTS check and `Connect`. `Diagnose` records the initial property without setting it.
The viewer still accepts no credentials. [CredSSP property](https://learn.microsoft.com/en-us/windows/win32/termserv/imsrdpclientadvancedsettings6-enablecredsspsupport)

Build and run the settings test with the guest's architecture. Its simulated `IDispatch` validates
the boolean setter argument and checks false, true, malformed and failed readbacks without
creating the RDP control or touching WTS.

```bat
cl /nologo /std:c++17 /EHsc /W4 /WX /MT RdpConnectionSettings.Tests.cpp /link oleaut32.lib uuid.lib
RdpConnectionSettings.Tests.exe
```

`RdpLogonEvent.Tests.cpp` checks the native event classification with any C++17 compiler.
The viewer records `OnLogonError(-2)` as `rdp_logon_continuing` and still requires completed
logon and an owned WTS child. Other logon error values or malformed event arguments end the
connection attempt. [OnLogonError event codes](https://learn.microsoft.com/en-us/windows/win32/termserv/imstscaxevents-onlogonerror)

In the guarded trial, expect `native_initial_EnableCredSspSupport`,
`native_set_EnableCredSspSupport`, `native_verify_EnableCredSspSupport` and
`native_preconnect_EnableCredSspSupport`. Match the boolean `native_control_property` records to
those stages. Keep the same protected scheduled worker, native class and 1024 × 768 geometry for
comparison. If the viewer reaches `Connect`, collect its HRESULT, the first RDP event, any owned
child ID and the independent postflight. The Windows API also documents a credential-prompt
exception when the parent user signs in before child sessions are enabled. If temporary enable
still fails, a separate experiment would need a dedicated clone signed in after WTS enable and a
guarded run for that baseline. The dedicated supervisor build symbol
`BACKSTAGE_E5_FRESH_SIGN_IN` gives the protected scheduled-worker path this
enabled WTS baseline and requires `Connect`. It delegates restoring the
original disabled setting to the separate controller for that experiment.
The ordinary build keeps the temporary-enable scheduled-worker route.
[Child session sign-in](https://learn.microsoft.com/en-us/windows/win32/termserv/child-sessions)

### Limited Interactive connection experiment

For the separate DWM-cloaked class 11 trial, build `RdpNativeHost.cpp` with
`/DBACKSTAGE_E5_DIAGNOSTIC_CLOAKED` and add `dwmapi.lib` to the link command.
Use this viewer's own digest in the existing protected fresh-sign-in route.
`native_cloak_state` reports app cloak flags, the window's visible style, and
minimized status. Require successful cloak checks at the first show, immediately
before connection, at login and at owned-child release. A successful trial
provides a cloaked child connection. E5's frame test also needs a child-side
paint fixture and matched capture from the viewer while it is cloaked.

Build the standalone child paint fixture and portable protocol test with C++17.

```bat
cl /nologo /std:c++17 /EHsc /W4 /WX /MT E5ChildPaintFixture.cpp /link user32.lib gdi32.lib wtsapi32.lib
cl /nologo /std:c++17 /EHsc /W4 /WX /MT E5ViewerCapture.cpp /link user32.lib gdi32.lib dwmapi.lib
cl /nologo /std:c++17 /EHsc /W4 /WX /MT E5VisibleProof.cpp /link user32.lib gdi32.lib dwmapi.lib wtsapi32.lib
cl /nologo /std:c++17 /EHsc /W4 /WX /MT E5ChildPaintProtocol.Tests.cpp
cl /nologo /std:c++17 /EHsc /W4 /WX /MT E5VisibleProof.Tests.cpp
E5ChildPaintProtocol.Tests.exe
E5VisibleProof.Tests.exe
```

The future visible-control launcher passes the persisted child session ID and
WTS logon time as decimal arguments followed by a fresh, lowercase 32-digit
hex nonce. Launch only the digest-pinned fixture in that owned child's default
desktop, inherit only its command and acknowledgement pipe handles, and keep a
verified process handle for joining. `ready`, `painted A` and `painted B` report
fixture state. The fixture accepts `A`, `B`, `Q` in that order and requires all
three commands before its 20-second deadline.

The coordinator consumes samples from a separate capture of the pinned viewer
window. `E5ViewerCapture` provides a single-shot visible-window check. Run it
in the active console with a restricted inherited viewer process handle carrying
`PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE`. Pass that handle's value,
the known PID, that process's creation FILETIME, the pinned window handle,
the expected client width and height, and the window-relative left, top, width
and height of the mapped rectangle, all in decimal. Finish with the nonce and
`A` or `B`. Success means the phase matched. Exit 2 reports valid capture with
a pattern mismatch. Exit 1 reports invalid arguments or unverified capture.
The output contains a capture tick and match status. The reusable
`capture_visible` function supplies the 16 sampled pixels to a controller in
memory. It requires Per-Monitor V2 DPI awareness on the calling thread.

Map the 320 × 320 fixture at child-desktop origin (64, 64) through the
actual viewer's scale, padding and clipping. Read the center of each of its
16 tiles in row order and use capture timestamps on the same monotonic clock
as the coordinator. Send `A` and capture its fresh pattern, then send `B` and
capture the changed pattern. Send `Q` only after both sample sets match and
join the pinned fixture before releasing the child. The pipe callbacks alone
show that GDI paint completed in the fixture. The independent viewer samples
are the rendering evidence.

The adapter uses screen pixels and rejects a cloaked or minimized viewer,
an out-of-bounds region, and a foreign hit-test window at a sample point.
It rechecks process identity, window geometry and sample-point ownership after
capture and leaves focus and display settings alone. A hit test alone cannot
exclude transient overlap during capture. The 16-color nonce match is still
required, and the adapter emits no image or raw sample colors.

The ordinary supervisor releases the child immediately after ownership and
logon. For the separate frame trial, compile the managed probe with
`BACKSTAGE_E5_FRESH_SIGN_IN` and `BACKSTAGE_E5_FRAME_HOLD`, including
`E5FrameHold.cs`, `E5VisibleProofProvider.cs`, `E5PendingChild.cs`,
`E5ChildRendezvous.cs`, `E5ProtectedProofLauncher.cs`, `E5PaintTaskCustody.cs`
and `E5VisibleProofEntry.cs`.
Select `E5VisibleProofEntry` as the managed entry point. Compile the visible
viewer with `BACKSTAGE_E5_FRAME_HOLD`. Use the protected launcher with the
scheduled fresh-sign-in `Connect`, both frame binary SHA-256 pins and
`-VisibleFrameRegion <left,top,width,height>`. The standard `Main` never
requests a frame hold. The architecture-specific fixture with invitation
mode uses `/SUBSYSTEM:WINDOWS /ENTRY:mainCRTStartup` so the scheduled task
opens no console window before the fixture authenticates its grant.

The `H` request follows durable WTS ownership and native logon. The viewer
returns its contained control's HWND and client dimensions in a `W` packet.
The supervisor pins those to the held viewer process, creation time and
window thread. A proof provider gets the borrowed process handle and exact
owned child record. Its nonblocking poll must return `Captured` only after both
independent pattern samples have matched and the fixture has exited. The
supervisor rechecks the window identity and WTS child before sending `F`
to finish the frame trial. The hold budgets are 24 seconds in the supervisor
and 25 seconds in the viewer, subject to the existing outer watchdog. A failed
provider is stopped before the supervisor joins its viewer and applies the
existing child cleanup. The paint fixture and coordinator do not set WTS or
install a Run entry.

Include `E5VisibleProofProvider.cs` to use the visible provider. Construct it
with an exact mapped region, the fixture and runner SHA-256 pins, and a trusted
`IE5VisibleProofLauncher`. Include `E5PendingChild.cs` and
`E5ChildRendezvous.cs` for `request.OpenChildRendezvous()`. This entry requires
the existing protected scheduled worker and a live child that matches the
durable ownership record. It locks the digest-verified fixture in the protected
kit and publishes `paint-pending.txt` in that run's recovery journal with read
access for the selected account. The invitation contains the run, nonce,
parent PID and creation FILETIME, child session and logon FILETIME, and an
issue time and expiry. Its pipe name is derived from the run and nonce. Keep the
lease and protected fixture lock open through runner completion.

The endpoint rejects remote clients and listens for a single connection within
3.5 seconds. It verifies the kernel-reported peer PID, the held fixture process
and creation time, the protected image path, its same-user unelevated Medium
token, and the active child logon against WTS and the protected record. It renames
the invitation to `paint-claimed.txt` before sending `G`. A refusal or timeout
closes the pipe and retires an unclaimed invitation as `paint-cancelled.txt`.
The launcher polls this lease without blocking. After grant, it can borrow the
verified process handle and take an owned duplicate of the connected pipe once
with `TakeRunnerPipe()`. Taking it closes the original parent endpoint. Mark
only that duplicate and the other verified process handles inheritable for
the runner's handle list, then close the launcher-owned duplicate after process
creation. The lease retains the fixture process and locked image.
[Named pipe client PID](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getnamedpipeclientprocessid),
[Local pipe creation](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-createnamedpipea)

Compile the fixed fixture with `/DBACKSTAGE_E5_CHILD_RENDEZVOUS` and add
`advapi32.lib`, `shell32.lib`, `ole32.lib`, and `uuid.lib` to its link command.
The external startup route can invoke the digest-pinned
`E5ChildPaintFixture.exe --await-rendezvous <run-id>` using the launch request's
`ChildRunId`. The parent console exits before any record I/O. In the child the
fixture waits up to eight seconds for the one protected pending file, refuses
reparse points and writable or untrusted records, and reads the nonce from that
file. It opens no other invitation path. The parent allows starts in that window
only if the fixture started after or at the verified child logon. The existing
`--rendezvous <run-id> <nonce>` command remains available for an already
published record. Both entries verify the
invitation, local child desktop, and pinned high-integrity parent process and
pipe session. It reads exactly `G` during the invitation window. It then uses
the same duplex pipe for `ready`, `A`, `B`, `Q` and paint acknowledgements. It
creates the window only after authenticated grant and the first paint command.
Run `E5ChildInvitation.Tests.cpp` to check the wire parser and expiry on any
C++17 host. No startup registration is performed by this source.

The protected launcher starts that fixed consumer through a temporary
InteractiveToken task in the owned child's exact session. It retains the
task definition and running instance identity, launches the proof runner in a
one-process kill-on-close job on the parent console, and passes only its
four listed handles. It retries unverified process joins. Creation must return
success and the effective task definition must verify before any stop or delete.
An ambiguous create keeps its protected recovery record and grants no task
cleanup authority. After a delete request, cleanup retry only verifies absence.
The provider
supplies the single-use nonce and requires the held runner's zero exit and exact
captured result. The native runner also checks that the fixture image is the
fixed sibling of the runner in the kit and that its held PID, creation time,
session and WTS logon match. The launcher is responsible for verifying both SHA-256
pins before process creation; the runner's sibling check supplements that pin.

The launcher invokes `E5VisibleProof.exe` on the active parent console. It passes
the viewer process handle, PID, creation FILETIME, HWND, thread ID, client width,
and client height, then the mapped left, top, width and height. It follows those
with the fixture process handle, PID, creation FILETIME, child session ID and
WTS logon FILETIME, then the verified duplex pipe handle, `--verified-duplex`,
and the nonce. The earlier explicit pipe pair can still use those same slots
for command-write and acknowledgement-read handles. All numeric values are
decimal. The runner accepts one attempt
with a 20-second total deadline. It consumes `ready`, `painted A` and `painted B`
in order, captures both matching patterns from the actual viewer, sends `Q` and
waits for the pinned fixture's successful exit. Failure closes the command pipe;
the launcher must still terminate or join the owned processes before release.
Only the final result is emitted. No viewer pixels are written to disk or stdout.
The duplex runner checks the kernel peer and uses an overlapped event that does
not post completions to the original parent port. Each I/O wait is capped at
100 ms and remaining proof time. A timed-out call is cancelled; the runner
keeps the operation storage valid through process exit if cancellation cannot
be confirmed during its bounded drain.
[Overlapped completion events](https://learn.microsoft.com/en-us/windows/win32/api/ioapiset/nf-ioapiset-getqueuedcompletionstatus),
[Cancelling overlapped I/O](https://learn.microsoft.com/en-us/windows/win32/api/ioapiset/nf-ioapiset-cancelioex)

After an exact visible frame trial qualifies, the separate cloaked experiment
uses `BACKSTAGE_E5_CLOAK_PROOF` in the managed entry, native runner and viewer.
Combine it with `BACKSTAGE_E5_FRAME_HOLD` and the native viewer's
`BACKSTAGE_E5_DIAGNOSTIC_CLOAKED`. Statically link the locked
`wgc-proof` crate into the runner. The launcher adds `-UseCloakedFrameProof`
and the same proven physical region. The native runner accepts only the
cloaked pipe option and the supervisor accepts only the cloaked result feed.
The WGC adapter checks that the fixed protected viewer image, held process,
root class, child control and app cloak agree before and after each capture.
The scoped capture source refuses a changed window or foreign descendants.
Its only output to the runner is the 16 requested in-memory pixel samples.
The runner still requires both matching fresh patterns in order and a joined
fixture. `e5_cloaked_wgc_no_readable_pixels` and the other unverified outcomes
are failed frame trials. They provide no positive rendering evidence.

Install `Invoke-LinkedChildSessionProbe.ps1` and the same-architecture prebuilt `ChildSessionProbe.exe` and `RdpNativeHost.exe` under `%ProgramFiles%\BackstageTests\E0ChildSession` in the dedicated guest. Use administrators or system ownership and write access for the kit, with read and execute access for the console account. Run the protected launcher from an existing elevated console for the signed-in user. Supply separate SHA-256 digests from the external trusted build. The launcher checks ownership, checks both digests, and holds both binaries open without write or delete sharing before invoking the supervisor. The supervisor independently repeats the checks before launching the viewer.

```powershell
$kit = Join-Path $env:ProgramFiles 'BackstageTests\E0ChildSession'
& (Join-Path $kit 'Invoke-LinkedChildSessionProbe.ps1') @guest `
    -ExpectedSupervisorSha256 $supervisorSha256 -ExpectedViewerSha256 $viewerSha256
```

The elevated supervisor obtains the active console account's linked medium token and creates the verified viewer suspended on `winsta0\default` in a private, single-process kill-on-close job. It checks the actual executable, job membership, user SID, console session, integrity, elevation and logon LUID before resuming the exact worker. It then requires the kernel-reported pipe peer PID to match the still-live held process handle before it can enable WTS and authorize `Connect`. The worker checks the elevated server and stays in the protected working directory. The launch uses the caller's existing Windows rights. A token, process creation, job, or channel failure ends the attempt before WTS enable. [Linked token](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-token_linked_token), [process creation](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-createprocessasuserw), [job assignment at creation](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute)

The supervisor stops only the process identified by its original creation handle and checks that it exited before WTS cleanup and restoration. Recovery records stay in the protected kit's `Recovery` folder if cleanup is uncertain. Use `limited_viewer_diagnostics_retained` to find the viewer's absolute output under console-user `%TEMP%\BackstageE0Child-<run-id>`. Add `-ExplicitDesktopSize` for the separate size opt-in. [Named pipe client identity](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getnamedpipeclientprocessid), [job limits](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)

The guarded ARM64 linked-token run ended during viewer startup with Win32 1346 (`ERROR_BAD_IMPERSONATION_LEVEL`). Its trace did not locate the specific call. No worker readiness, temporary enable, geometry opt-in, RDP event or child ID was observed. Independent inspection confirmed disabled WTS and no child before and after. The exact temporary task and protected kit were removed. The current supervisor reports individual Win32 call stages, including `limited_get_linked_token`, `limited_duplicate_linked_token`, and `limited_create_process_as_user`. A linked token handle provides an identity reference. An identification-level impersonation token permits identity queries and lacks impersonation rights. The observed error alone does not establish the handle's actual type or level. [Win32 1346](https://learn.microsoft.com/en-us/windows/win32/debug/system-error-codes--1300-1699-), [linked token](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-token_linked_token), [impersonation levels](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ne-winnt-security_impersonation_level)

Add `-UseInteractiveShellToken` to explicitly select the active console's existing medium Explorer token for a separate trial. The supervisor opens only the process owning `GetShellWindow`. It verifies the live creation identity, Windows Resource Protection status and write ACLs of the exact system `explorer.exe`, the matching console session, user SID, medium integrity, and the logon LUID from the queryable linked **medium** token. The check repeats before the owned viewer is created, resumed, and authorized to connect. This selection uses the existing supervisor rights, requires the same protected prebuilt kit, and fails before WTS authorization if the selected identity or resource protection cannot be verified. [Shell window](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getshellwindow), [protected system files](https://learn.microsoft.com/en-us/windows/win32/api/sfc/nf-sfc-sfcisfileprotected), [token logon identity](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-token_statistics)

The ARM64 shell-token trial verified the Explorer token and failed at `limited_create_process_as_user` with Win32 1314. Independent inspection found WTS disabled and no child before and after. The trial removed the exact temporary task and protected kit.

Use `-UseScheduledMediumWorker -ExplicitDesktopSize` with `EnableTemporarily` and a disabled WTS baseline to test the separate launch path. The high supervisor registers one on-demand, time-limited task for its exact console SID with `InteractiveToken` and limited run level. The protected executable's worker mode owns a one-process kill-on-close job and creates the pinned native viewer in that job while suspended. The high supervisor verifies the running task identity, the nonce-scoped pipe peer, both live process identities, their exact image paths and Medium tokens, and the job limits and membership. The worker and viewer must share the console Explorer's logon LUID. The supervisor repeats the checks before authorizing WTS or sending Connect.

The worker closes its job when its supervisor channel closes or its watchdog expires. The supervisor joins the exact worker and viewer and removes the verified task definition before WTS cleanup. An unresolved join retains the protected recovery record. The evidence records the running task instance and kernel pipe peer separately. This path does not depend on Task Scheduler Operational logging.

The native x64 comparison kit builds the supervisor and the two native viewers with `BACKSTAGE_E5_NATIVE_X64_DIAGNOSTIC`. Its protected path is `Program Files\BackstageTests\E5ChildSessionX64`. Both builds require native AMD64 and the existing protected Medium launch. The viewer checks the active console input desktop and exact 1024×768 both before requesting authorization and before Connect. The two packages differ in which native control class the viewer instantiates. [Native machine check](https://learn.microsoft.com/en-us/windows/win32/api/wow64apiset/nf-wow64apiset-iswow64process2), [Input desktop check](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-openinputdesktop)
