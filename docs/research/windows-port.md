# Backstage on Windows: feasibility study

Researched 28 November 2026 against Backstage 1.5.0. Target: Windows 11, x64 and ARM64, native.

## Verdict

**Feasible on x64 and ARM64, as a new Windows codebase and not a port of the Swift code, and
with weaker guarantees than on macOS for input and for sound.** The hidden display maps to a
documented Windows mechanism (an IddCx indirect display driver), and screenshots, the UI tree,
per-app muting, the tray app and the agent hooks all have public APIs. The hardest parts, in
order of risk, are: **driver signing** (ARM64 Windows only installs driver packages whose
catalog Microsoft has signed, and Microsoft's signing routes need a Hardware Developer Program
account held by an organisation with an EV certificate; on x64 an ordinary code-signing
certificate should be enough, which is inferred and not yet tested); **input without focus**
(Windows has no equivalent of `CGEventPostToPid`, so agents' input goes through UI Automation
and posted window messages, which some apps ignore); **keeping windows off the user's screen,
taskbar and Alt-Tab** (this needs code inside the app, in up to three DLL architectures per
machine, and the window style that hides an app from Alt-Tab also defeats the best capture
API); and **measuring an app's sound while it is muted** (the only evidence found says a muted
app is captured as silence). Effort, for one engineer fluent in Win32 and COM and added up
from the phases below: about 5 person-weeks of spikes, 12 to 16 for an MVP (agents' apps only,
driver test-signed), 3 to 5 to ship it signed, 10 to 14 for parity with macOS, and 3 to 4 of
hardening, which is **33 to 44 person-weeks** in all. The MVP runs on developer machines after
17 to 21 weeks and can ship on x64 after 20 to 26. Shipping on ARM64 waits for the Microsoft
signature, whose lead time I estimate at several weeks of calendar time (certificate, account
approval), so that should start first. Add about half again for an engineer new to Windows
internals.

## How to read this report

- **Nothing here was tested.** No Windows machine was available. Every claim rests on
  documentation or source code read on 28 November 2026.
- **Confidence** in the tables means: *documented* (a primary source says it: Microsoft docs,
  a Microsoft blog, or the source code of the project concerned), *inferred* (follows from the
  documents but no source states it), *unverified* (secondary sources only, or none).
- Sources are cited as `[D4]` and listed at the end. Text in quote marks is the source's
  wording. Quotes from Microsoft Learn pages and from source files were copied from the page
  text. Quotes from GitHub READMEs, forum threads and vendor blogs came through a summarising
  fetcher and may differ from the page in small ways.
- Estimates of effort, of spike size and of lead times are mine. They are not from any source.

## Mechanism table

| macOS mechanism (file) | Windows equivalent | Confidence | Main risks |
|---|---|---|---|
| Hidden display: private `CGVirtualDisplay` (`Display.swift`) | IddCx indirect display driver (UMDF), monitors plugged and unplugged by I/O control from the daemon | Documented as a supported use [D1] | Signing, above all on ARM64; an administrator must install it |
| Display in a helper process so daemon restarts don't blink the monitor (`DisplayHost.swift`) | Not needed as a process: the monitor lives in the driver host. A keep-alive lease replaces the host's lease | Inferred (parsec-vdd documents the keep-alive pattern [D10]) | Driver must hold the monitor across a daemon restart |
| Parking at a corner so the cursor can't reach it; warp back (`Display.swift`) | Place the monitor with `SetDisplayConfig`, plus a low-level mouse hook that refuses moves onto it | Unverified. Windows forbids gaps [D13]; corner-only contact is not documented; Windows 11 lets the cursor "jump over areas where it would previously get stuck" [D16] | "It is undefined how GDI will rearrange the sources surfaces to enforce its layout rules" [D14] |
| Fixed display identities (eight serials) | Fixed EDID and `ConnectorIndex` per slot [D12]; Windows keeps layouts in a database keyed by the connected displays [D17] | Documented | Default topology for a never-seen monitor (extend or duplicate) is not documented |
| Stand-in display when no monitor is left (`StandIn.swift`) | A second IddCx monitor as the stand-in for console streaming. Inside an RDP session no console virtual monitor exists at all [D18] | Unverified | Behaviour when the last monitor goes and on RDP connect needs a spike |
| Hidden launch with no Dock tile: private LaunchServices option (`LaunchServices.swift`) | `CreateProcess` with `STARTF_USESHOWWINDOW`/`SW_HIDE`, then move and show without activating; taskbar button removed with `WS_EX_TOOLWINDOW` (in-process) or `ITaskbarList::DeleteTab` | Documented for the first window only [L1]; `DeleteTab` on another process's window is unverified | Apps with splash screens, apps that show their window another way |
| Windows placed before first show: injected dylib swizzles `NSWindow` (`inaudible.c`) | Injected DLL: `WH_CBT`/`HCBT_CREATEWND` "can set the initial size and position of the window" [L5], or detours on `CreateWindowExW`/`ShowWindow` | Documented | Four process architectures on ARM64; processes that refuse injection; antivirus reputation |
| Windows opened later by apps that can't be injected: AX observer and 50 ms polling | `SetWinEventHook` out-of-context (`EVENT_OBJECT_SHOW`), then `SetWindowPos` | Documented as asynchronous [L4], so a window can show briefly | Same few-millisecond flash as on macOS |
| Muting: Core Audio process taps (`AudioTaps.swift`) | Per-session mute: `IAudioSessionManager2` and `ISimpleAudioVolume::SetMute` on every render endpoint | Documented API, but the cast used to reach another app's session is undocumented [A3] | Mute persists across restarts [A1]; first sound can be heard; exclusive-mode streams are not muted [A5] |
| Inaudible everywhere: `kAudioHardwarePropertyProcessIsAudible = 0` from the injected dylib | No equivalent found. Possible in-process substitute: the injected DLL zeroes the app's render buffers | Unverified | Design idea only |
| Metering and `audio record` from the muted tap | Process loopback capture (`AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`) | Unverified, and the evidence is against it: a muted app is captured as silence [A8] | `--audio` may need another design on Windows |
| Screenshots: ScreenCaptureKit filtered to the app's windows (`Capture.swift`) | `Windows.Graphics.Capture` per window or per monitor; `PrintWindow` with `PW_RENDERFULLCONTENT` as the second route | Documented API [C1]; consent and border behaviour for unpackaged apps is not documented | Menus and popups are separate windows; tool windows can't be captured by WGC [C5] |
| UI tree, press, set, focus: Accessibility (`AX.swift`) | UI Automation: tree walk, `Invoke`, `Value`, `Toggle`, `ExpandCollapse`, `SelectionItem`, `ScrollItem` | Documented [I1] | Custom-drawn UI has no tree, as on macOS; virtualized lists [I3] |
| Click, type, key, drag, scroll: `CGEventPostToPid` (`Input.swift`) | Posted window messages; `SendInput` only as a consented, foreground last resort | Documented as not equivalent to real input [I6] | Modifier shortcuts, drags, hover, Chromium coordinate clicks |
| Input guard: CGEvent tap (`InputGuard.swift`) | Foreground watcher (`EVENT_SYSTEM_FOREGROUND`) plus `WH_KEYBOARD_LL`/`WH_MOUSE_LL` hooks, which see whether an event was injected [I8] | Documented pieces; the combination is a design | A hook that takes over 1 s is "silently removed" [I9] |
| Focus handed back when a hidden app activates itself | `SetForegroundWindow` from the daemon; reliable only with `uiAccess` [P1] | Documented | `uiAccess` needs a signed binary in Program Files [P2] |
| Send Front Window Backstage, auto-send (`SendBackstage.swift`, `AutoSend.swift`) | `SetWindowPos` onto the hidden monitor; `RegisterHotKey` for the shortcut | Inferred | Taskbar button and Alt-Tab entry of the sent app remain unless removed |
| Stray windows returned (`StrayWindows.swift`) | `EnumWindows`, `MonitorFromWindow`, `SetWindowPos` | Inferred | Win+Shift+Arrow moves a user's window between monitors [D19] |
| Teardown quits apps before the display goes | Job object with kill-on-close, held by the daemon: closing the last handle "terminates all associated processes" [P5] | Documented | Better than macOS: a killed daemon takes agents' apps with it |
| Permissions held by one app; CLI proxied over a Unix socket (`AppMode.swift`) | Tray app in the user's session; CLI talks to it over a named pipe | Secondary: a shipping tool reports that a process in Session 0 has no desktop and uses this shape [R1] | None serious; no service needed |
| Agent skill and hook (`Agents.swift`) | Same idea; different tool names, shells, paths and plugin APIs per agent | Documented for all four agents [X1][X2][X3][X4] | The command classifier needs PowerShell and cmd rules |
| Sparkle updates, notarized DMG, Homebrew cask | WinSparkle (reads Sparkle's appcast format [K9]), signed EXE/MSI installer, winget | Documented | Elevation for updates under Program Files |

## 1. Hidden display

### 1.1 Options compared

| | Apps keep rendering | Can be captured | A running user app can be moved there | User's cursor and keyboard | Install friction |
|---|---|---|---|---|---|
| **A. IddCx virtual monitor** | Yes: an ordinary monitor of the desktop [D1] | Yes, with the normal capture APIs (inferred; Sunshine captures such displays [C9]) | Yes, `SetWindowPos` | Cursor can reach it unless a mouse hook stops it (1.3); keyboard reaches a window there only if it becomes the foreground window | Administrator install; driver signing (1.2) |
| **B. Separate desktop** (`CreateDesktop`) | Partly: "Windows does not render any GUI elements to desktops which are not active" [H3] (secondary) | Only `PrintWindow` window by window, with gaps for GPU-drawn apps [H3] (secondary) | **No**: "Windows doesn't provide a way to move a window from one desktop object to another" [H1] | Cannot reach it: only the input desktop "receives user input" [H2] | No driver or admin. Microsoft Defender for Endpoint flags it [H4] |
| **C. Cloaked or off-screen windows** | Cloaked: "still composed by DWM" [H5]. Chromium treats windows off the screen or on another virtual desktop as occluded and stops rendering [H7] | Unverified for WGC | Only with code inside the app: cross-process cloaking is refused [H6] (secondary) | Off-screen: the cursor can't get there. Cloaked: the window sits under the user's cursor, and whether it takes clicks is unverified | None |
| **D. Windows Sandbox or Hyper-V** | Yes, in a VM | No documented way from the host | No | Fully separate | Pro, Enterprise or Education only [H9][H10]; on ARM64 the sandbox has no GPU [H9] |
| **E. Separate session** (RDP child session, MXC session container) | Yes, in its own session | By a helper inside the session (inferred) | No | Fully separate: "isolated desktop, clipboard, UI, and input boundaries" [H13] | No driver. Child sessions: one at a time, enabled by an API call [H11]. MXC: recent builds only, preview API, separate account [H13] |

**A. IddCx virtual monitor** is the only option that keeps Backstage's model whole: one
session, one user, the user's own running apps can be sent there and brought back, and popups
and menus land on the hidden monitor because it is a real monitor. It is the recommended
primary. Its costs are the driver (1.2) and the fact that the hidden monitor is part of the
user's desktop, so the cursor, window shortcuts, the taskbar and Alt-Tab all know about it
(1.3).

**B. Separate desktop.** Input isolation is perfect and free, but three documented limits
rule it out as the primary: windows cannot move between desktops [H1]; messages and hooks stay
inside one desktop ("Window messages can be sent only between processes that are on the same
desktop" [H2]), so the daemon needs a helper process on the hidden desktop for UI Automation
and input; and each desktop needs its own Explorer for a shell [H1]. Capture is the weak
point: a hidden desktop is not composed, so capture means `PrintWindow` per window, and
"some applications don't properly handle WM_PRINT or WM_PRINTCLIENT messages" [H3]. Whether
packaged (UWP) apps start on a second desktop is unverified; one report says they don't [H3].
The technique is what hVNC malware uses, and Microsoft added a `DesktopName` field to Defender
for Endpoint so analysts can "hunt for suspicious interactive process executed on so called
'hidden desktops'" [H4]. A developer tool that looks like that to endpoint security is a
support burden in any company.

**C. Cloak or off-screen.** `DWMWA_CLOAK` "Cloaks the window such that it is not visible to
the user. The window is still composed by DWM" [H5], and a cloaked window "still has the
WS_VISIBLE window style, its coordinates are still within the bounds of the monitor, it still
gets WM_PAINT messages" [H5]. But only the app itself and the shell can cloak a window; another
process gets access denied [H6] (secondary), so it needs the injected DLL. Moving windows to a
Task View virtual desktop has the same limit through the public API ("the only thing you can
do is make one window join another window's virtual desktop" [H8]); the tools that do it use
internal interfaces whose GUIDs change between Windows builds [H8]. Chromium's occlusion
tracker marks a window on another virtual desktop as occluded ("rendering stops, and js is
throttled" [H7]), so Electron apps would freeze. Windows parked off the edge of the desktop
would also drop their menus and popups onto the nearest real monitor (inferred: popup placement
is relative to a monitor's work area). Useful as a helper, not as the hidden display.

**D. Windows Sandbox, Hyper-V.** A different machine, not a hidden display: the user's
files, logins and running apps aren't there, "closing it deletes all software, files, and
state" [H9], Home editions are excluded [H9][H10], and on ARM64 the sandbox renders with
software only ("vGPU (virtualized GPU): Enabled on non-Arm64 devices" [H9]). The `wsb` CLI can
start a sandbox and run commands in it [H9], but there is no documented way to capture its
screen from the host. Not suitable.

**E. A separate session** is the serious alternative, and the way Microsoft itself solved
this problem. Three forms exist:

- *Child sessions.* "a special loopback Remote Desktop session that is tied to a user's
  existing session"; "A system can only have one active and connected child session at any
  given time"; enabled by calling `WTSEnableChildSessions` [H11]. Microsoft Research's UFO²
  agent uses "Windows Remote Desktop loopback" for its picture-in-picture agent desktop [R2].
  Which Windows 11 editions allow it is not stated in the current docs.
- *Agent workspace.* Windows 11's own agent feature "runs in a separate Windows session,
  allowing agents to interact with apps in parallel to your own session", with "its own
  account" per agent; off by default and still a preview [H12]. The documented way in for third
  parties is to register an MCP server; there is no documented API to launch and drive an
  arbitrary app there [H12].
- *MXC session container.* Microsoft Execution Containers became generally available on
  7 October 2026, and "Only Windows supports a session container, which runs an agent on the
  user's device in a separate, OS-isolated session with its own local agent identity and
  isolated desktop, clipboard, UI, and input boundaries" [H13]. Its SDK is open source, but
  the session backend calls a WinRT API marked Preview, needs Windows 11 24H2 build 26100.9550
  or later, and denies UI by default [H13].

A session gives each side its own cursor, focus, input queue and audio, with no driver. It
solves hard parts 1, 2 and most of 3 at once. What it cannot do: move a running app between
sessions (so Send Front Window Backstage becomes quit-and-relaunch, as auto-send already is on
macOS), run the app as the same user with the user's settings (MXC uses a separate account), or
show more than one hidden surface (child sessions). It is the fallback if the driver cannot be
signed for ARM64 or if background input proves too weak, and it deserves a spike (S10) before
the architecture is fixed.

### 1.2 The driver and its signing

**What it is.** An indirect display driver is "the third party-provided UMDF driver for the
device"; it "uses a user-mode model and doesn't support kernel-mode components" and "runs in
Session 0 without any components running in the user session" [D1]. Microsoft lists "Creating
virtual monitors for applications such as virtual desktop environments (virtual displays)" as a
typical use [D1]. Unlike `CGVirtualDisplay`, this is a public API with a Microsoft sample [D1].
All of Microsoft's tooling and samples for it are C and C++ with the WDK (no page states a
language rule); Microsoft's Rust driver crates are "not yet recommended for production use"
[G7].

**Signing routes.**

| Route | What Microsoft says | Consequence |
|---|---|---|
| Your own code-signing certificate signs the catalog | "the catalog file of the driver package must be signed by WHQL or signed by a third-party release certificate" [D3]. A package from "a publisher of unknown trust" shows an administrator a dialog with "the option to always trust the publisher" [D3]. But: "editions for architectures other than x86 and amd64 require catalog files for driver packages signed for release to have been signed by WHQL" [D3] | Works on **x64** with one trust prompt during install (inferred; the open-source Virtual Display Driver ships this way [D7]). **Does not install on ARM64.** That project says the same from the field: "ARM64 Support in Windows 11 24H2 or later may require test signing be enabled" [D7], and ARM64 users report "Driver package catalog file certificate does not belong to Trusted Root Certificates, and Code Integrity is enforced" [D8] |
| Attestation signing in Partner Center | "For testing purposes only, you can submit your drivers for attestation signing, which doesn't require HLK testing"; "Attestation signing supports Windows Desktop kernel mode and user mode drivers"; "An attestation signature from Microsoft indicates that Windows trusts the driver"; "Attestation signed drivers can't be published to Windows Update for retail audiences" [D4] (page dated March 2026) | A Microsoft signature without lab testing. Backstage's installer carries the driver, so the Windows Update limit doesn't matter. Two risks: Microsoft now words this route as for testing, and whether an attestation signature satisfies the ARM64 "signed by WHQL" rule is **unverified** (the signer is the same Microsoft publisher, and one ARM64 report says a WHQL catalog was what worked [D8]) |
| WHCP certification with the HLK | "A dashboard signed driver that has passed the Hardware Lab Kit (HLK) tests works on Windows Vista and later"; "HLK testing is the recommended method" [D4] | The certain route for ARM64. Needs an HLK run per architecture. The HLK has indirect-display tests [D9]; whether a software-only monitor can pass them is unverified |

Both Microsoft routes need a Hardware Developer Program account. Its prerequisites (page
dated August 2026): "You must have an extended validation (EV) code signing certificate … You
only need the certificate to register for the Hardware Developer Program. You don't need to
sign your driver with it"; sign-in with "your organization's Microsoft Entra ID global
administrator account"; "a legal contact who has the authority to sign agreements on behalf of
your organization"; and "a questionnaire requiring more information about your business" [D5].
Microsoft's own signing service cannot stand in: "Artifact Signing doesn't issue Extended
Validation (EV) certificates. There's no plan to issue EV certificates in the future" [K5].
**So ARM64 support requires a registered organisation.** This is a business step, not an
engineering one, and it gates the ARM64 half of the brief.

**ARM64 build.** Not a problem: since WDK 10.0.26100.1 "the WDK now supports development,
testing, and deployment of drivers on Arm64 machines" [D6].

**Adding and removing displays at runtime.** The driver reports each monitor with
`IddCxMonitorArrival` [D2] and exposes control to user mode through I/O control calls.
parsec-vdd documents the pattern: "up to 16 displays can be added per adapter", and "The
driver must be pinged periodically to keep added displays alive", otherwise "all of them will
be unplugged after about a second" [D10]. That keep-alive is the lease `DisplayHost.swift`
implements, with a better property: the monitor lives in the driver host, so a daemon restart
or upgrade causes no display change as long as the next daemon pings in time.

- *Admin rights.* Installing the package and creating its device node needs an administrator
  (the `pnputil` docs say "Run as Administrator" [K3]). Afterwards, plugging a monitor is an
  I/O control call on the device. The default security descriptors for devices "allow full
  access for system administrators and read/write/execute access for users", and the INF can
  set another one [D11]. So the unelevated daemon should be able to add and remove monitors.
  Inferred, not tested (S1).
- *Stable identity.* `IDDCX_MONITOR_INFO` carries the EDID and a `ConnectorIndex` that "should
  not change for this connector across system reboot or driver upgrade" [D12]. Windows stores
  layouts per set of connected displays: `SetDisplayConfig` can "Add or update settings to the
  persistence database" [D17]. A fixed EDID per slot is the equivalent of `displaySerial(slot:)`.
- *Changing the user's layout.* Adding any monitor makes Windows apply a topology. What it
  picks for a monitor it has never seen (extend or duplicate) is not documented, so the daemon
  must set the layout itself with `SetDisplayConfig` and save it [D17]. Whether the user's
  monitors blink when a virtual one arrives is unverified (S1).

### 1.3 Living on the user's desktop

**Cursor.** Parking as on macOS is not available as documented behaviour. "GDI has strict
rules about how the source surfaces can be arranged in the desktop space. For example, there
cannot be any gaps between source surfaces, and there can be no overlaps" [D13], and
"It is undefined how GDI will rearrange the sources surfaces to enforce its layout rules"
[D14]. A new monitor must be "adjacent to at least one pixel of the display area of an existing
monitor" [D15]; whether touching at a corner alone counts is not stated. Windows 11 also
works against corner parking: "It is now easier to move your cursor and windows between
monitors, by letting your cursor jump over areas where it would previously get stuck",
controlled by "Ease cursor movement between displays" [D16] (its default is not documented).
So the guard has to be active:

- a `WH_MOUSE_LL` hook in the daemon that swallows a move whose target lies on the hidden
  monitor. The hook can "return a nonzero value to prevent the system from passing the message
  to … the target window procedure" [I9]. That this keeps the cursor out of a region is
  inferred, not documented (S3);
- as backup, the macOS behaviour: if the cursor is found there, put it back;
- `ClipCursor` is the documented confinement API, but it confines to one rectangle and "The
  cursor is a shared resource" [D20] that games and other apps also set. Not suitable alone.

**Keyboard.** Windows sends keys to "the foreground thread that created the window with the
keyboard focus" [I7]. A hidden app that is not the foreground app gets none of the user's
typing: "the window is not the foreground window, so your input doesn't actually go to it, but
the window doesn't know that" [I10]. This is better than macOS, where an open menu in a
background app takes the keyboard. The guard only has to deal with a hidden window *becoming*
the foreground window (section 5).

**Window shortcuts and remembered positions.** Win+Shift+Left/Right will "Move an app or
window in the desktop from one monitor to another" [D19], so the user can send a window to the
hidden monitor by accident, and Windows has a setting "Remember window locations based on
monitor connection" [D21]. Stray-window recovery is needed exactly as on macOS.

**Taskbar and Alt-Tab.** Being on another monitor hides nothing. "The Shell creates a button
on the taskbar whenever an application creates a window that isn't owned"; to prevent it,
"create the unowned window with the WS_EX_TOOLWINDOW extended style" or give it a hidden owner
[L3]. Alt-Tab follows the same owner and style rules [L3]. Section 2 covers how to apply this
from outside the app.

**Remote sessions and no monitor.** In an RDP session "the remote IDDs control all the
monitors", and a console driver is not loaded for a remote session [D18]. So when the user
connects by RDP the hidden monitor is not part of that session's desktop. What happens to the
windows on it is unverified. For console streaming (Parsec, Sunshine) and a switched-off
monitor, users of virtual display drivers report the virtual display becoming primary [D7]
(secondary), which is the situation `StandIn.swift` handles. Windows also has a setting
"Minimize windows when a monitor is disconnected" [D21] that changes what the user sees when
the hidden monitor goes. All of this needs spike S12.

**Lock screen and display off.** Chromium marks its windows occluded when the screen is locked
or the display is off [H7]. Electron and Chrome apps would stop rendering while the user is
away, which is when agents often work. For apps Backstage launches, the fix is the feature
switch `--disable-features=CalculateNativeWinOcclusion` [H7]. Whether capture works at all
while the session is locked is unverified (S4).

## 2. Hidden launch and placing windows before they show

### 2.1 What the launcher can do from outside

| Tool | Documented behaviour | Limit |
|---|---|---|
| `STARTUPINFO.wShowWindow` with `STARTF_USESHOWWINDOW` | "the first time ShowWindow is called, its nCmdShow parameter is ignored" and `wShowWindow` is used [L1] | Only the first `ShowWindow` call. A splash screen uses it up; a window shown by `WS_VISIBLE` or `SetWindowPos` is not covered |
| `STARTUPINFO.dwX/dwY` with `STARTF_USEPOSITION` | "the specified position is used the first time the new process calls CreateWindow to create an overlapped window if the x parameter of CreateWindow is CW_USEDEFAULT" [L1] | Only apps that let Windows choose the position |
| `ShellExecuteEx` with `SEE_MASK_HMONITOR` | The window manager puts a new window "onto the specified monitor" when the process was started this way [L2] | Same condition: apps that restore their own saved position ignore it |
| Owned windows | "If the window was created with an owner, then the window goes onto the monitor associated with the owner window" [L2] | Helps: dialogs of an app already on the hidden monitor tend to open there |

There is no documented way to make an arbitrary new process open its first window on a chosen
monitor without code running inside it.

**The tier without injection** (signed apps, browsers, anything that refuses a DLL): start the
process with `SW_HIDE` as its first show state, wait for its first top-level window, move it to
the hidden monitor with `SetWindowPos`, then show it with `SW_SHOWNOACTIVATE` ("the window is
not activated" [L1]). Later windows are caught by an out-of-context WinEvent hook. Those
notifications are queued ("the system must queue events … this method is asynchronous" [L4]),
so a later window can appear on the user's screen for a moment before it is moved. This is the
same limit the macOS README states for signed apps.

A process the daemon starts normally cannot take the foreground: its window "sits in the
background (since the window manager won't let it steal foreground activation)" [I10]. The
exceptions are in the `SetForegroundWindow` rules (section 5).

**Taskbar and Alt-Tab without injection.** The documented ways to keep a window off the
taskbar are a window style or a hidden owner [L3], and both are set by the app itself. From
outside there is `ITaskbarList::DeleteTab`, documented only as "Deletes an item from the
taskbar" [L3]. Reports say it works on another process's window but that the button comes back
when the window is activated or shown again (secondary, unverified; S8), so the daemon would
have to repeat it. Nothing from outside removes the Alt-Tab entry. So in this tier a hidden app
may show in Alt-Tab, and if the user picks it, the focus guard hands focus back, as the macOS
version does for the Dock tile of an app the user sent backstage.

### 2.2 The tier with injection

For dev builds and test runners, a DLL loaded at process start does what
`libbackstage-inaudible.dylib` does on macOS. Windows gives better hook points than AppKit
swizzling:

- `WH_CBT` with `HCBT_CREATEWND`: "The system calls the hook procedure before sending the
  WM_CREATE or WM_NCCREATE message to the window", and "By changing these parameters, a CBTProc
  hook procedure can set the initial size and position of the window" [L5]. A thread-scoped CBT
  hook installed by the DLL inside its own process needs no cross-process hooking.
- The same hook can refuse activation and focus: for `HCBT_ACTIVATE` and `HCBT_SETFOCUS`, "the
  return value must be 0 to allow the operation, or 1 to prevent it" [L5].
- `WM_WINDOWPOSCHANGING` is "Sent to a window whose size, position, or place in the Z order is
  about to change", and "modifying any of the values in WINDOWPOS affects the window's new
  size, position" [L6]. `WM_SHOWWINDOW` is not a reliable point: it "is not sent" in some cases
  [L6].
- The DLL can also add `WS_EX_TOOLWINDOW` at creation, which removes the taskbar button and the
  Alt-Tab entry [L3]. See 4.3 for what that costs in capture.

Loading the DLL at launch: create the process suspended and add the DLL to its import table.
Detours' `DetourCreateProcessWithDllEx` does this, with a helper process when parent and child
differ in 32/64 bits [L8].

### 2.3 Architectures on ARM64

| Target process on an ARM64 PC | DLL it can load | Source |
|---|---|---|
| Native ARM64 | ARM64, or Arm64X | "an Arm64 process can only load Arm64 binaries" [L7] |
| ARM64EC, and emulated x64 | x64, ARM64EC, or Arm64X | "An x64 or Arm64EC process can load and call into both x64 and Arm64EC binaries" [L7] |
| Emulated x86 | x86 only | runs under WOW64 [L7] |

One Arm64X DLL covers the two 64-bit cases: Microsoft lists "A single binary that gets injected
into an x64 or Arm64 process" as a use for Arm64X [L7]. So the port ships three injected DLLs:
x64 and x86 for x64 PCs, Arm64X and x86 for ARM64 PCs (the x86 one is shared).

Hooking inside emulated x64 processes works for exported system functions because of
fast-forward sequences: `GetProcAddress` returns x64 code that "passes for a legitimate x64
function, satisfying most of the hooking logic currently available" [L7]. Detours added an
ARM64EC build target in April 2025 and support for hooking ARM64EC code in August 2026; an x64
build of Detours returns `ERROR_NOT_SUPPORTED` on ARM64EC targets, and issues with x64 Detours
under emulation remain open [L8]. MinHook, PolyHook 2 and safetyhook are x86/x64 only [L9].
Using the CBT hook rather than API detours avoids most of this, since a window hook is an OS
callback, not a code patch.

Not verified: how `DetourCreateProcessWithDllEx` behaves with an ARM64 parent and an emulated
x64 child (its code only distinguishes 32 from 64 bit [L8]), and how global hooks behave across
ARM64 and x64 processes (the docs only discuss 32 and 64 bit [L10]).

### 2.4 What refuses injection

- Processes that set a signature policy: `MicrosoftSignedOnly` will "prevent the process from
  loading images that are not signed by Microsoft" [L11].
- Chromium: its sandboxed processes block "Global Window Hooks", and Chrome's browser process
  blocks third-party code injection [L12].
- Protected processes, where "non-protected processes … won't be able to inject threads" [L11].
- Processes at a higher integrity level: a lower-privilege process cannot "Perform dynamic link
  library (DLL) injection to a process running with higher rights" [P1].
- Store apps: hook DLLs "are not loaded in-process for the Windows Store app processes … unless
  they are installed by either UIAccess processes (accessibility tools)" [L10].

These fall back to the tier without injection, as hardened-runtime apps do on macOS.

**Reputation.** Microsoft says Defender has "instrumented related function calls and built
statistical models to detect a broad range of malicious injection techniques" [L13]. Whether
launch-time import-table injection by a signed tool is flagged is unverified (S7). Smart App
Control "will block execution of unsigned files", and its checks "apply to all executable
files" [K6], so every binary and DLL Backstage ships must be signed.

**Global hooks are not recommended.** A system-wide `WH_CBT` hook would give pre-show placement
for every app, including auto-send rules, but it loads Backstage's DLL into every GUI process
on the desktop, needs one hook host per architecture [L10], and is the pattern security tools
watch. Use the WinEvent observer for apps Backstage did not launch.

## 3. Per-process audio

### 3.1 Muting

`IAudioSessionManager2::GetSessionEnumerator` lists the sessions on one render endpoint, and
`IAudioSessionControl2` gives each session's process ID [A2]. Muting another app's session is
done by casting the session control to `ISimpleAudioVolume` and calling `SetMute`. That cast
is not in Microsoft's documentation, which says an app "should not attempt to … control the
volume level of a session that is owned by another, unrelated application" [A1]; it is what
EarTrumpet and similar tools do [A3]. New sessions are announced through
`IAudioSessionNotification::OnSessionCreated` [A4].

Constraints:

- **Every endpoint.** "Each session is associated with only one audio endpoint device" [A1],
  so the daemon watches every render endpoint, and new endpoints as they appear.
- **First sound.** "The default volume level of the new session is 1.0" [A1]. A new session can
  be heard until the notification is handled. How long that is, is unverified (S9). On macOS
  the tap is in place before the first sample; on Windows this is a small regression for apps
  that can't be injected.
- **Mute outlives the app.** "By default, the volume and mute settings for a rendering session
  are persistent across system restarts", and a new instance of the app "inherits the
  previously saved volume and mute settings" [A1]. If Backstage mutes `Foo.exe` and the user
  later opens their own `Foo.exe`, it starts muted. Backstage must keep a journal of what it
  muted, unmute on `show` and quit, and repair leftovers at daemon start. Mute also shows in the
  user's Volume Mixer [A1].
- **Children.** Chromium plays audio from "a separate process on Windows", and WebView2 has
  "the Audio service process" [A6], so muting follows the process tree, as the macOS taps do.

For apps with the injected DLL there is a cleaner route: mute from inside. The DLL can mute
the app's own session before any stream plays, and a stream's owner can pass
`AUDCLNT_STREAMFLAGS_NOPERSIST`, which "disables persistence of the volume and mute settings"
[A1]. Design idea, not verified.

### 3.2 What can't be muted

- **Exclusive-mode streams.** The session volume controls "have no effect on exclusive-mode
  streams" [A5].
- **System sounds.** "an application can play a sound through the system session for
  notification sounds by calling the PlaySound function" [A1]. That session is shared by all
  apps, so a hidden app's beep is audible, as `NSBeep` is on macOS.
- **ASIO and kernel streaming.** One forum report says ASIO bypasses Windows volume entirely
  [A8]. Unverified.
- **Screen sharing and recordings.** Whether a session-muted app is still heard by system
  loopback capture is not documented. No Windows equivalent of the macOS inaudible flag was
  found.

### 3.3 Measuring (`launch --audio`, `audio`, `wait --sound`, `audio record`)

Process loopback captures "audio rendered by the specified process and its child processes"
[A7], works from an unpackaged desktop app (OBS ships it [A7]), and needs Windows 10 build
20348 or later, which every Windows 11 has. The problem is the combination with muting.
Microsoft documents nothing on it. The author of the best-known capture plugin says a muted
application cannot be captured, "thanks to the nature of the API", and OBS users report the
same [A8] (secondary, partly from 2021). On macOS one tap mutes and measures; on Windows the
two fight.

Ways out, none verified:

1. The per-session peak meter (`IAudioMeterInformation` from the session control, used by
   EarTrumpet [A3]). Whether it reads before or after session mute is not documented. If
   before, it gives `audio` and `wait --sound`, but not `audio record`.
2. For injected apps, tap inside the process: the DLL meters and zeroes the app's render
   buffers. This would also be the equivalent of inaudible mode.
3. Route the app to a virtual audio endpoint and capture there. Needs a second driver, a
   kernel-mode one, and an undocumented routing interface [A3]. Not recommended.

Plan the MVP without audio measurement and settle it in spike S9.

## 4. Screenshots

### 4.1 Windows.Graphics.Capture

`IGraphicsCaptureItemInterop::CreateForWindow` and `CreateForMonitor` work from Win32 code on
Windows 10 1903 and later [C1].

- **Consent.** The documented consent and capability rules (`graphicsCaptureProgrammatic`,
  `RequestAccessAsync`) are written for packaged apps [C2]. For an unpackaged desktop app the
  docs are silent; OBS and Chromium's WebRTC call the interop methods with no access request
  [C4][C5]. No prompt is expected. Unverified.
- **Yellow border.** "a yellow notification border is drawn by the system around the actively
  captured item" [C3]. `GraphicsCaptureSession.IsBorderRequired` turns it off; it needs build
  20348, "which practically means Windows 11" [C5]. The docs describe a consent prompt and a
  manifest capability for it [C2], again in packaged-app terms; OBS requests borderless access
  and WebRTC just sets the property [C4][C5]. Whether an unpackaged app sees a prompt is
  unverified (S4). The border is drawn around the captured item, so for a window on the hidden
  monitor it would be drawn there, out of the user's sight. Whether it then appears in the
  captured frame is unverified. If another app requires the border for the same item, it is
  shown [C2].
- **What a window capture includes.** Owned popups, drop-downs and tooltips are separate
  windows and are left out by default. `IncludeSecondaryWindows` (Windows 11 24H2) adds windows
  "that have either the WS_POPUP or WS_EX_TOOLWINDOW styles that intersect the main window",
  but they "are clipped if they go outside the bounds of the main top level window" [C2].
  Menus are not named in the docs.
- **What it can't capture.** Minimized windows [C5]. Windows with `WS_EX_TOOLWINDOW`: "WGC
  fails to capture windows with the WS_EX_TOOLWINDOW style" [C5]. Windows that opted out with
  `SetWindowDisplayAffinity` [C8].
- **Monitor capture.** `CreateForMonitor` on the hidden monitor returns everything on it,
  menus and popups included. Sunshine captures displays with Desktop Duplication or WGC, and
  its documentation lists virtual displays among them [C9] (secondary). Desktop Duplication
  allows "only four processes" at once per session [C9], so capture belongs in the daemon.

### 4.2 PrintWindow and DWM thumbnails

`PrintWindow` with `PW_RENDERFULLCONTENT` is not in Microsoft's documentation. Chromium's
source says it "is undocumented, but works starting in Windows 8.1. It allows for capturing the
contents of the window that are drawn using DirectComposition", and it works "even when the
window's partially occluded" [C6]. WebRTC's GDI capturer uses it and composites overlapping
owned popups into the frame itself [C6]. Cua Driver, a shipping Windows automation tool,
starts with `PrintWindow` and falls back to WGC when that returns a black frame from UWP,
WinUI, or DirectComposition surfaces" [R1].

The DWM thumbnail API draws a live copy of a window into a window of your own: "Thumbnails are
rendered directly to the destination window" [C7]. The pixels can't be read back, so it is no
use for screenshots, but it is the cheap way to build the tray menu's live picture
(`MenuPreview.swift`) with no capture session at all.

### 4.3 Recommended capture design

The macOS filter "this display, only these windows" has no single Windows equivalent, and the
style that hides a window from Alt-Tab (`WS_EX_TOOLWINDOW`) is the one WGC can't capture. So:

- **Session screenshots:** capture the hidden monitor once (WGC or Desktop Duplication), then
  crop to the session's windows using their rectangles. Menus and popups come for free. The
  daemon already places apps so they don't overlap; where another session's window overlaps,
  fall back to per-window `PrintWindow` composited in z-order.
- **`screenshot --full`:** the same monitor capture, masked to the session's windows.
- Coordinates stay simple if the hidden monitor runs at 100% scale by default, so one pixel is
  one coordinate unit; a 200% monitor then matches `--scale 2`. Setting a monitor's scale has
  no documented API; Windows picks it from the EDID's physical size, so the driver's EDID
  decides. Unverified (S1).

No source reports anything like the macOS 27 hang when two processes capture at once; WGC
expects "multiple simultaneous capture sessions" [C3].

## 5. UI tree and input without the real cursor or focus

### 5.1 UI Automation

UI Automation exists to let tools "manipulate the UI by means other than standard input", and
test tools "use UI Automation instead of the mouse and keyboard to 'drive' other applications"
[I1]. It maps closely onto `AX.swift`:

| backstage command | macOS | Windows |
|---|---|---|
| `tree`, `find`, refs | AX tree walk | UIA tree walk with a cache request; `RuntimeId` plus child path for refs |
| `press` | `AXPress` | `InvokePattern`; `TogglePattern`, `ExpandCollapsePattern`, `SelectionItemPattern` by control type; `LegacyIAccessible.DoDefaultAction` as fallback |
| `set` | set `AXValue` | `ValuePattern.SetValue` (element must be enabled and not read-only [I2]); `RangeValuePattern` |
| `focus` | set `AXFocused` | `SetFocus` (may make the app try to activate itself) |
| `menu "File > Save"` | AX menu bar | `ExpandCollapse` and `Invoke` on menu items |
| scrolling to an element | (not needed) | `ScrollItemPattern`; `VirtualizedItemPattern.Realize` for unrealized rows |

Constraints:

- **No statement about background windows.** The pattern pages state no focus or foreground
  requirement, and none says patterns work on windows that aren't in front. `Invoke` "is an
  asynchronous call", and its behaviour "depends on the implementation" [I2]. Needs the test
  matrix in S5.
- **Virtualized content.** "Virtualized items do not exist in the tree" until realized [I3].
- **Framework coverage.** Microsoft provides providers for "the standard controls that are
  supplied with Microsoft Win32, Windows Forms, and Windows Presentation Foundation", and
  WinUI's "built-in controls already provide UI Automation support" [I4]. Chromium:
  "Accessibility features in Chrome are off by default and enabled automatically on-demand",
  can be forced with `--force-renderer-accessibility`, and has native UIA by default from
  Chrome 138 [I5]. Electron enables accessibility "in the presence of assistive technology"
  [I5]. Qt has a UIA backend since 5.11; Flutter implements MSAA, with native UIA behind a build
  flag [I5].
- **Elevated apps.** "An application that doesn't have UIAccess in the manifest starts with
  medium IL and cannot access elevated … process UI" [P2]. Backstage should refuse elevated
  targets with a clear error.
- **Hangs.** Cua Driver reports that UIA can hang on subtree cache calls for some toolkits
  and uses MSAA there [R1]. The macOS code already runs AX calls in child processes for the same
  reason.

### 5.2 Posted messages, `SendInput`, and what is missing

There is no documented way to deliver real input to a chosen window or process that is not in
front. Microsoft's answer: "use UI Automation to drive the target program, or if the target
program's support for UI Automation is insufficient, you can use SendInput" [I6].

| Route | Cursor and focus | What breaks |
|---|---|---|
| UIA patterns | Untouched | Custom-drawn UI; anything that is a gesture and not an action (drag, hover) |
| `PostMessage` of `WM_LBUTTONDOWN`, `WM_KEYDOWN`, `WM_CHAR` to the window | Untouched | Keyboard state: the app "is going to see the 'real' shift state and not the fake state that your posted messages have generated" [I6], so Ctrl+S and friends fail in many apps. Posted messages skip the input queue, hooks and correct ordering [I6]. Cua Driver lists Chromium coordinate clicks, GTK buttons, VCL accelerator keys and WPF drags as needing real input [R1]. Apps that read the real cursor position won't see the click |
| `SendInput` | **Moves the real cursor and types into the foreground window**: it "inserts the events … into the keyboard or mouse input stream" [I7] | Nothing breaks in the app; everything breaks for the user. Subject to UIPI [I7] |
| Touch or pen injection (`InjectSyntheticPointerInput`) | Takes screen coordinates, so it can target the hidden monitor without the mouse [I11] | Whether it activates the target window or moves the hidden mouse position is not documented; an older Microsoft note says "touch input moves the logical mouse cursor" sometimes [I11]. Spike S5 |
| Inside injected apps | Untouched | The DLL can set the thread's key state before a posted shortcut, and answer `GetCursorPos` with the synthetic position. This recovers most of `CGEventPostToPid` for dev builds. Design idea, unverified |

Recommended ladder, the one Cua Driver also uses [R1]: UIA pattern for the element under the
point; else posted messages; else return a structured "needs foreground" error that the agent
can answer by using `backstage show` or an explicit `--foreground` flag. Never fall back to
`SendInput` silently.

Expect `click x y`, `type` and plain keys to work widely, and `key ctrl+s`, `drag`, `hover` and
`scroll` to be app-dependent. This is the largest functional gap against macOS.

### 5.3 Keeping the user's input out, and focus

The Windows threat is narrower than the macOS one (1.3): the user's keys only reach a hidden
app if one of its windows becomes the foreground window. That can happen when:

- the app activates itself and Windows allows it. A process may set the foreground window if,
  among other conditions, "The foreground lock time-out has expired", "There is currently no
  foreground window", or "The calling process received the last input event" [I10];
- an automation call (`SetFocus`, some default actions) makes the app activate;
- the user picks it in Alt-Tab or on the taskbar, if its entries were not removed.

The guard:

1. **Prevent.** Show windows with `SW_SHOWNOACTIVATE`; in injected apps veto `HCBT_ACTIVATE`
   [L5]; remove taskbar and Alt-Tab entries.
2. **Detect and restore.** An `EVENT_SYSTEM_FOREGROUND` WinEvent hook sees a managed window come
   to the front; the daemon gives the foreground back to the user's last window.
   `SetForegroundWindow` from a background process is normally refused: "An application cannot
   force a window to the foreground while the user is working with another window" [I10]. A
   process with `uiAccess` "Has the ability to set the foreground window" [P1]. This is the
   strongest reason for the daemon, or a small helper, to have `uiAccess` (section 6).
3. **Cover the gap.** A `WH_KEYBOARD_LL` hook runs in the daemon ("is not injected into another
   process"), can swallow a key by returning nonzero, and can tell injected events from real
   ones: "Testing LLKHF_INJECTED (bit 4) will tell you whether the event was injected" [I8][I9].
   While a managed window holds the foreground, real keys are held back and replayed after the
   foreground is restored. This is `InputGuard.swift`'s classify-and-redirect, with
   `dwExtraInfo` as the tag.

Hook hygiene matters more than on macOS: "on Windows 7 and later, the hook is silently removed
without being called. There is no way for the application to know whether the hook is removed",
and the limit is at most one second [I9]. Run the hooks on a dedicated thread that does nothing
else, and re-install them on a timer.

Open questions for S6: whether an open menu in a background window can take the user's keyboard
(nothing documented; the foreground rule suggests not); whether "No menus are active" in the
`SetForegroundWindow` conditions [I10] is system-wide, so that a hidden app's open menu blocks
focus changes in the user's apps; and a popup menu shown by a non-foreground window "will not
disappear when the user clicks outside of the menu" [I12], which may leave menus stuck open
until the agent closes them.

## 6. Permissions and process model

**What carries over and what doesn't.** `AppMode.swift` exists because macOS credits
permissions to the responsible app, so every command runs as Backstage.app's child. Windows has
no such consent system: UI Automation, capture and audio sessions need no user grant. The
daemon-plus-thin-CLI split is still right, for three other reasons:

- **Session 0.** Services and SSH logins run in Session 0, which "has no interactive desktop"
  [R1]. A CLI started by an agent over SSH can do nothing itself; it must reach a process in the
  user's session. Cua Driver uses the same shape: CLI calls go "over a named pipe to the daemon
  that actually has the desktop attached" [R1].
- **One owner** for the low-level hooks, the capture session, the audio watchers and the
  display lease.
- **`uiAccess`**, if used, belongs to one signed binary.

**Shape.** A tray app in the user's session is the daemon, started at sign-in from the Run key.
`backstage.exe` is a console CLI that works out the session and the calling agent, then sends
the command over a named pipe whose ACL admits only the user. No Windows service is needed: a
service lives in Session 0 and could not do the work. Windows does have `AF_UNIX` sockets, so
the existing `exec.sock` framing could be reused, but they are stream-only with "no support for
ancillary data" [P3], and a named pipe gives the server the client's process ID and a
per-user ACL directly. Use a named pipe.

**Integrity levels and UIPI.** A lower-integrity process cannot "Use SendMessage or PostMessage
to application windows running with higher rights. These APIs return success but silently drop
the window message", cannot hook them, and cannot inject into them [P1]. So an unelevated
Backstage cannot drive an elevated app, and must say so and not fail silently.

**`uiAccess`.** A process with `uiAccess` "Has the ability to set the foreground window", "Can
drive any application window using SendInput function", and can read input "for all integrity
levels using low-level hooks" [P1]. Requirements: "Be signed using an Authenticode code signing
certificate", "installed in a secure location that requires a user account control (UAC) prompt
for access. For example, the Program Files folder", and a manifest flag [P2]. Two cautions:

- For an administrator, such a process "starts as 'high' IL" [P2]. Apps the daemon starts would
  inherit that token (inferred; whether the `uiAccess` flag itself is inherited by children is
  unverified). Agents' apps must not run elevated, and the daemon has to be the one that
  starts them (see below). So `uiAccess`, if needed, goes in a small helper that only restores
  focus, and never in the daemon.
- Without `uiAccess` the low-level keyboard hook does not see keys headed for elevated windows
  (secondary [P1]), which is harmless here.

Recommendation: build the MVP with an ordinary medium-integrity daemon and no `uiAccess`, and
let spike S6 decide whether focus restore needs the helper.

**Who starts the app.** The daemon, not the CLI. The CLI sends the target, arguments,
environment and working directory over the pipe, much as `AppMode.swift` passes the working
directory and settings today. Three
reasons: a CLI in Session 0 cannot start anything on the desktop; the job object that ties an
app's life to Backstage must be held by a process that outlives the command (a job closed by an
exiting CLI would kill the app); and an app started as a child of the agent's shell may be
killed with the agent's own job or sandbox (unverified, S11).

**Administrator rights** are needed once, for the driver and the per-machine install, and
again for driver updates. **SmartScreen** judges the installer by reputation that builds with
downloads (section 8). There is no notarization step.

## 7. Language and code reuse

### 7.1 What the existing Swift is made of

Counted from `Sources/` at 1.5.0: 14,086 lines of Swift in 35 files, 23 of which import
AppKit, plus the 352-line injected C library. The split is by file and approximate.

| Group | Files | Lines | On Windows |
|---|---|---|---|
| Portable logic with small shims | `Skill`, `Version`, `Util`, `Session`, `State`, `Settings`, `Launching`, `Agents`, `MultiDisplay`, `Audio` (CLI side), `AppMode`, `CommandLineTool`, `AudioLevels` | about 3,650 (25%) | The logic carries over. The shims are real: `proc_pidinfo`, `sysctl`, `getsid`, `flock` and Unix sockets in `Session.swift`, `State.swift` and `AppMode.swift` each need a Windows form |
| Mixed | `main.swift` | 890 (6%) | Argument parsing and dispatch carry over; command bodies call AX and CoreGraphics directly |
| Bound to macOS APIs | `AX`, `Input`, `InputGuard`, `Capture`, `Display`, `DisplayHost`, `DisplayRegistry`, `StandIn`, `LaunchServices`, `Launch`, `Inaudible`, `AudioHAL`, `AudioTaps`, `SendBackstage`, `AutoSend`, `StrayWindows`, `Daemon`, `StatusMenu`, `MenuMeter`, `MenuPreview`, `Updater`, and `inaudible.c` (the 266 lines in `CBackstageAudio` and `CVirtualDisplay` are macOS-only too and not counted) | about 9,900 (69%) | Rewritten. `Daemon.swift`'s orchestration (placement, ownership, reaping, teardown order) is a design to copy, not code to share |
| Tests | `tests/` | 7,280 | The suite list and the watchdog idea carry over; the scripts and probes don't |

What carries over as a specification: the command grammar and JSON shapes (`docs/USAGE.md`),
the session rules, the ownership model, the registry and launch-record files, the hook's
decision table and its tests (`tests/agents.sh`), the skill text, and the settings file.

Session derivation needs rework, not translation. Parent PID and creation time are documented
(`PROCESSENTRY32.th32ParentProcessID`, `GetProcessTimes` [X6]). Reading another process's
environment is not: the documented structure exposes only the image path and command line
[X6]. The rule "a variable counts only if that agent set it and didn't inherit it" depends on
reading ancestors' environments, so on Windows it either reads undocumented memory or is
dropped in favour of the IDs agents now hand over: Claude Code sets `CLAUDE_CODE_SESSION_ID`
"in Bash and PowerShell tool subprocesses" [X1], and Codex and Cursor pass a session or
conversation ID on the hook's stdin [X2][X3]. There is no `getsid`; a console window or the
nearest non-shell ancestor replaces rule 4.

### 7.2 Language options

| Option | For | Against |
|---|---|---|
| **Swift on Windows** | swift.org ships x86_64 and arm64 Windows toolchains, SwiftPM builds on Windows, and Foundation is in the toolchain [G1]. The portable quarter could be shared | Win32 is reachable through the `WinSDK` module, but COM and WinRT (UI Automation, WASAPI, Windows.Graphics.Capture are all COM or WinRT) have no first-party interop; the one generator is a third party's [G2]. The Swift runtime must be shipped; static linking was experimental and "Foundation support is absent" in 2025 [G2]. The macOS code would first need its portable parts cut away from AppKit |
| **Rust with `windows-rs`** | `aarch64-pc-windows-msvc` and `x86_64-pc-windows-msvc` are both "Tier 1 with host tools" [G3]. Microsoft's `windows` crate gives "Typed Win32, COM, and WinRT bindings", with features for UI Automation, audio and Graphics.Capture [G4]. One static executable, fast start, no runtime to install. `arm64ec` is Tier 2 [G3] | A second language in the project. No sharing with the Swift code |
| **C# / .NET** | Fastest to write UI Automation and WinRT code. Native AOT supports Windows x64 and Arm64 and "can run on machines that don't have the .NET runtime installed" [G5] | Native AOT has "No built-in COM"; COM needs source-generated wrappers, which CsWin32 can emit [G5]. A garbage-collected process is a poor home for low-level hooks with a one-second deadline. The injected DLL can't be C# |
| **C++** | Everything is native; the driver and the injected DLL must be C or C++ anyway | Slowest and least safe for 15,000 lines of daemon. C++/WinRT is "in maintenance mode" [G6] |

### 7.3 Recommendation

**A separate Windows codebase in Rust, sharing a specification with the macOS one, not a
core.** Reasons:

- Only a quarter of the Swift is portable, and it is the easy quarter. Sharing it costs a
  refactor of a shipping product (23 files import AppKit) and brings Swift's weakest area on
  Windows, COM and WinRT, into the 69% that has to be written new.
- The Windows work is dominated by COM, WinRT and Win32, and `windows-rs` is the best-supported
  projection of all three outside C++, on both architectures.
- The CLI is run many times per agent turn, so start-up time and a single small executable
  matter.

Structure:

- `backstage.exe`: the CLI. Parses, resolves the session, talks to the pipe.
- `Backstage.exe`: the tray daemon. Same Rust workspace; backends for display control, UIA,
  capture, audio, hooks.
- `backstage-hook` DLLs (x64, Arm64X, x86): C or C++, kept tiny, as `inaudible.c` is.
- `BackstageDisplay`: the IddCx driver, C++, forked from Microsoft's sample or an MIT-licensed
  derivative [D1][D7].
- Shared with macOS, as data both test suites read: the command and JSON contract, the hook
  decision cases, and the skill text.

C# is a reasonable second choice if development speed matters more than hook timing and binary
size. Swift is the right choice only if one shared core is a goal in itself.

## 8. Packaging and updates

**MSIX is out.** "MSIX doesn't support Windows drivers", and a packaged app's modules may not
be "loaded in-process to processes that are not in your Windows app package" [K1], which rules
out the injected DLL too.

**Installer.** A signed EXE or MSI (Inno Setup, or WiX) that elevates once and:

1. adds the driver package: `pnputil /add-driver <inf> /install` [K3];
2. creates the root-enumerated device node. `pnputil` has no verb for that. Microsoft's own
   replacement, DevGen, "is not allowed to be redistributed" [K3]; `SwDeviceCreate` needs an
   administrator, and "After this handle is closed, PnP will remove the device" [K3].
   Open-source installers use the MIT-licensed `nefcon` or SetupAPI calls [K4]. DIFx is
   deprecated and has no ARM64 binaries [K3];
3. installs the app. Two layouts are possible. Everything per-machine under Program Files is
   simplest and is required for `uiAccess`, but every update then needs elevation. Splitting
   the rarely-changing privileged parts (driver, optional `uiAccess` helper) from a per-user app
   lets the app update silently. Decide after S6.

**Code signing.** Artifact Signing (the renamed Trusted Signing) is "Microsoft's recommended
code signing service for non-Store distribution" and "Starts at $9.99/month" [K6].
Eligibility: organisations in a listed set of countries, and "Individual developers must be
located in the United States or Canada" [K5]. It gives no instant reputation: "SmartScreen
reputation builds up automatically. The prompt stops appearing once the file hash has
sufficient download history" [K5]. Nor does an EV certificate any more: "EV certificates no
longer bypass SmartScreen" [K6]. Expect SmartScreen warnings on early releases; "it can take
several weeks and hundreds of clean installs" [K6]. Artifact Signing cannot open the Hardware
Developer Program account (it issues no EV certificates [K5]), and whether its certificate can
sign the x64 driver package is unverified (S2).

**winget.** The manifest schema accepts `inno`, `wix`, `burn`, `msi` and `exe` installers and
an `arm64` architecture entry; updates are pull requests to `microsoft/winget-pkgs`, which
`wingetcreate update … --submit` automates [K7]. The policies page says nothing about
installers that add drivers, but submissions are installed automatically during validation
[K7], and a driver trust prompt could fail that. Unverified.

**Updates.** WinSparkle ships "x86, x64 and arm64" binaries and "uses the same mechanism for
signing and signature verification as the Sparkle Project does" (EdDSA), and an appcast can
hold both platforms through `sparkle:os`, with `windows-arm64` and `windows-x64` values [K9].
The existing appcast and signing key can serve Windows. Velopack is per-user by default, and
its only custom step is a hook with a 30-second limit and no documented elevation [K8], so it
can't install a driver. Use WinSparkle with Backstage's own installer, and version the driver
separately so most updates don't touch it.

## 9. Agents on Windows

The hook and the skill work on Windows for all four agents, but not unchanged. Per agent:

| | Shell the agent runs commands in | Hook mechanism on Windows | Paths | Changes needed |
|---|---|---|---|---|
| **Claude Code** | Git Bash (`Bash` tool) and/or PowerShell (`PowerShell` tool); "If Git for Windows is not installed, Claude Code uses PowerShell as the shell tool instead" [X1] | `PreToolUse`; exit code 2 denies, as on macOS. "Match `Bash\|PowerShell` in hooks that inspect shell commands", because "A hook that matches only `Bash` never fires there" [X1] | "On Windows, `~/.claude` means `%USERPROFILE%\.claude`" [X1] | Matcher `Bash\|PowerShell`. Register the hook in exec form (`command` plus `args`), which "requires `command` to resolve to a real executable such as a `.exe`"; a quoted path in shell form is printed by PowerShell, not run [X1] |
| **Codex** | PowerShell for the native Windows agent [X2] | `hooks.json` with `PreToolUse`; shell commands "Match as `Bash`" with the text in `tool_input.command`; exit code 2 or a JSON decision denies; a Windows-only `commandWindows` override exists [X2] | `%USERPROFILE%\.codex\hooks.json` [X2] | The command text is PowerShell although the tool is called `Bash`. "Non-managed hooks must be reviewed and trusted before they run", and changed hooks are "skipped until trusted" [X2], so `backstage install` can't activate the hook alone. Hooks fail open [X2]. Exit code 2 through PowerShell needs a test (S11) |
| **Cursor** | Not documented | `beforeShellExecution` in `hooks.json`; "On Windows, the desktop app runs hook commands through PowerShell and pipes the JSON into the command"; JSON on stdout, and exit code 2 also blocks [X3] | `~/.cursor/hooks.json`; the Windows expansion is not stated [X3] | The command must be valid PowerShell: call the `.exe` with `&` |
| **OpenCode** | First found of pwsh, powershell, Git Bash, cmd.exe (from source) [X4] | A plugin, as on macOS. The V2 plugin API replaced `tool.execute.before` with `ctx.tool.hook("execute.before", …)` [X4] | `%USERPROFILE%\.config\opencode` unless `XDG_CONFIG_HOME` is set (from source) [X4] | Plugin written for the V2 API; tool name is `shell` |

Skills: Claude Code reads `~/.claude/skills/<name>/SKILL.md` [X1]; Cursor reads
`~/.cursor/skills/` and also the Claude and Codex folders [X3]; OpenCode reads
`~/.config/opencode/skills` and `~/.claude/skills` [X4]; Codex documents `$HOME/.agents/skills`
[X2].

**The command classifier must be rewritten.** `screenIntrusion` in `Agents.swift` knows the
`open` command, executables inside app bundles, and `osascript`, and parses POSIX shell. On
Windows it needs three grammars (POSIX for Git Bash, PowerShell, cmd) and these verbs:

- cmd: `start`, and a bare document name, since "You can run non-executable files through
  their file association by typing the name of the file as a command" [X5];
- PowerShell: `Start-Process` (aliases `saps`, `start`), `Invoke-Item` (alias `ii`), the call
  operator `&` on an executable path [X5];
- any shell: a path to a GUI executable, `explorer.exe <path>`, `rundll32 url.dll,…`, and
  nested forms such as `cmd /c start …` or `powershell -c "Start-Process …"` (from general
  knowledge, not cited);
- from WSL: `explorer.exe`, `cmd.exe /c start`, `wslview` (not cited).

One thing is easier than on macOS: whether running `foo.exe` opens a window can be read from
the file. A PE header says whether the program is a GUI or a console program, which replaces
the app-bundle path test.

**Sandboxes.** Codex's recommended Windows sandbox is `mxc` [X2]. Whether a sandboxed command
can open Backstage's named pipe is not documented (S11). Claude Code has no sandbox on Windows
[X1].

Grok was not researched.

## Recommended architecture

```
agent shell ── backstage.exe (CLI) ──named pipe──► Backstage.exe (tray daemon, user session)
                                                      ├─ launcher: one job object per session; apps start
                                                      │    hidden; hook DLL added for dev builds
                                                      ├─ display client ──IOCTL──► BackstageDisplay (IddCx driver, Session 0)
                                                      ├─ UIA + posted input
                                                      ├─ capture (hidden monitor, cropped to the session's windows)
                                                      ├─ audio session watcher (mute, journal)
                                                      ├─ guards: foreground watcher, low-level keyboard and mouse hooks
                                                      └─ tray menu (DWM thumbnails), hotkey, updates
```

1. **Hidden display:** an IddCx monitor per slot, fixed EDIDs, plugged by the daemon over I/O
   control with a keep-alive lease. The daemon sets and saves the layout and guards the cursor
   with a low-level mouse hook.
2. **Launch:** the daemon starts the app, with the environment and working directory the CLI
   sent, in a job object with kill-on-close that the daemon holds [P5], hidden on first show.
   Dev builds get the hook DLL, which places windows at creation, vetoes activation and hides
   them from the taskbar and Alt-Tab. Other apps are moved once their first window exists,
   watched by a WinEvent hook afterwards, and have their taskbar buttons deleted from outside
   if S8 shows that works.
3. **See and act:** UIA for the tree and actions; posted messages for coordinates and typing; a
   structured refusal where only real input would work. Monitor capture cropped to the
   session's windows.
4. **Focus and input guard:** prevent, detect and restore, cover the gap (5.3).
5. **Sound:** session mute across all endpoints, journalled and undone on show, quit and crash.
   Measurement after spike S9.
6. **Process model:** tray daemon plus CLI over a named pipe; no service; `uiAccess` only if S6
   shows focus restore needs it.
7. **Fallback kept open:** if S2 shows ARM64 signing is out of reach, or S5 shows background
   input is too weak, run agents' apps in a separate session (1.1, option E) and keep the
   virtual monitor for x64 and for Send Front Window Backstage.

Where Windows is the easier platform: the display API is public; the display survives daemon
restarts without a host process; job objects make teardown reliable even when the daemon is
killed; background windows don't receive the user's typing; there are no permission prompts.

## Phased plan

Person-weeks assume one engineer fluent in Win32 and COM. They are estimates.

**Phase 0: decide (about 5 weeks).** Spikes S1, S2, S4, S5, S6 and S10. Start the organisation,
EV certificate and Hardware Developer Program registration on day one; it runs on the calendar
in parallel. Ends with a go or no-go on the virtual-monitor architecture and on ARM64.

**Phase 1: MVP (12 to 16 weeks).** Agents' apps only, one hidden display, x64 and ARM64 user
mode from the first commit (the driver test-signed on developer machines).

- Commands: `start`, `stop`, `status`, `doctor`, `launch`, `list`, `quit`, `logs`, `show`,
  `screenshot`, `windows`, `window`, `tree`, `find`, `press`, `set`, `focus`, `click`, `type`,
  `key`, `menu`, `wait`, `install`, `uninstall`, `skill`, `hook`.
- Sessions and ownership as on macOS, using agent-provided session IDs.
- Launch without injection; focus guard; cursor guard. Taskbar buttons removed with
  `DeleteTab` if S8 shows it works from outside; the Alt-Tab entry stays until the hook DLL
  arrives in phase 3.
- Session mute with the journal. No `--audio`.
- Tray icon with the app list, Show on My Screen, Quit.
- Skill and hook for Claude Code and Codex.
- A fixture app and an end-to-end suite with a screen watchdog, as `tests/e2e.sh` has.

Out of the MVP: Send Front Window Backstage, auto-send, several displays, the stand-in display,
audio measurement, the injected DLL, the live preview, Cursor and OpenCode.

**Phase 2: ship (3 to 5 weeks, plus signing lead time).** Production-signed driver for both
architectures, installer, code signing, WinSparkle, winget manifest. Add 2 to 4 weeks and lab
hardware if ARM64 needs an HLK pass.

**Phase 3: parity (10 to 14 weeks).** Hook DLL in three architectures; in-process placement,
mute and taskbar hiding; Send Front Window Backstage and the hotkey; auto-send; stray windows;
several displays and reservations; stand-in and remote-session handling; audio measurement by
whichever route S9 finds; live preview; Cursor and OpenCode; `uiAccess` helper if needed.

**Phase 4: harden (3 to 4 weeks).** The remaining test suites (placement, focus, concurrency,
restart, displays), load testing, antivirus and Smart App Control checks, documentation.

## Open questions and spikes

Each spike is an experiment that settles one risky point. Days are working days for one person.
The first six gate the architecture.

| # | Question | Experiment | Days |
|---|---|---|---|
| S1 | Does an IddCx monitor behave as the hidden display needs? | Fork the sample driver, test-signed. Add and remove monitors by I/O control from an unelevated process; keep-alive across a client restart; fixed EDIDs. Check: do the user's monitors blink or rearrange on add and remove; default topology; can the layout be set and remembered; does corner-only placement hold; which scale Windows picks | 5 |
| S2 | Which signature installs where? | x64: install a package signed with an ordinary certificate (and with Artifact Signing) on clean Windows 11 25H2 with Smart App Control and memory integrity on; record the prompts. ARM64: same package (expected to fail), then an attestation-signed one once the account exists | 3, plus calendar |
| S4 | Which capture route gives correct pictures? | On the virtual monitor: WGC per window, WGC per monitor, Desktop Duplication, `PrintWindow`. Check: consent or border for an unpackaged app; border pixels in frames; menus and popups; tool-style windows; while the session is locked or the display is off; Win32, WPF, WinUI 3, Electron, Qt and Flutter fixtures | 4 |
| S5 | How far does input without focus go? | Same fixtures, windows never in front: each UIA pattern; posted click, double-click, right-click, drag, scroll, text, plain keys, modifier shortcuts; menus. Then touch and pen injection: does it activate the window or move the mouse position. Produces the support matrix for the skill text | 5 |
| S6 | Can focus be kept and restored? | Launch apps that try to take the foreground; measure how often they succeed. Restore with and without `uiAccess`. Low-level keyboard hook: swallow and replay during the gap. Does an open menu in a background window take keys or block `SetForegroundWindow` for others. Do children of a `uiAccess` process inherit it | 3 |
| S10 | Is a separate session a workable fallback? | Child session: availability on Windows 11 Home and Pro, x64 and ARM64; start-up cost; whether the user's startup apps run again; a helper inside it that launches, captures and drives. MXC session container: can it show a GUI at all; can the agent account read a build directory | 4 |
| S3 | Does the cursor guard hold? | Low-level mouse hook with "Ease cursor movement between displays" on and off; fast flicks; Win+Shift+Arrow and Snap onto the hidden monitor | 2 |
| S7 | Does injection work everywhere it should? | Launch-time DLL load into x64, ARM64, ARM64EC, emulated x64 and x86 fixtures on an ARM64 PC; one Arm64X DLL for both 64-bit cases; CBT hook placement before first paint (watchdog sampling the user's screen); the `SW_HIDE` first-show route on 20 real apps; Defender's reaction | 5 |
| S8 | Can a hidden app be kept off the taskbar and Alt-Tab from outside? | `ITaskbarList::DeleteTab` on another process's window: does it work, does the button return on activation. Cross-process `WS_EX_TOOLWINDOW`. Effect of each on capture | 2 |
| S9 | Can sound be muted cleanly and still measured? | Time from first sample to mute; mute persistence and the journal repair; session peak meter while muted; process loopback while muted on 25H2; in-process buffer tap in an injected fixture | 3 |
| S11 | Do the hooks behave as documented? | Claude Code with and without Git Bash (exec-form hook, `Bash\|PowerShell`); Codex (trust review, exit code 2 under PowerShell, `mxc` sandbox reaching the pipe); Cursor; OpenCode V2 plugin. Which session ID each provides. Whether a process started under an agent's tool shell is killed with the agent's job or sandbox | 3 |
| S12 | What happens when the display situation changes? | Last physical monitor off; lid closed; RDP connect and disconnect; Parsec or Sunshine; sleep and wake; lock. Where do hidden windows go, and does anything reach a viewer | 2 |

Total: 41 days. S1, S2, S4, S5, S6 and S10 (24 days) are phase 0; the rest fall inside the
phases that need them.

Questions no spike settles:

- Will Microsoft keep attestation signing open for a retail product? Its docs now say "For
  testing purposes only" [D4].
- Can a software-only virtual monitor pass WHCP certification?
- Is there an organisation to hold the Hardware Developer Program account?

## Side findings for the macOS product

Seen while researching agent integrations; not verified against a running agent.

- Codex's documentation now gives `$HOME/.agents/skills` as the user skills folder [X2].
  `backstage install` writes to `~/.codex/skills`. Cursor still lists `~/.codex/skills` as a
  Codex folder [X3], so it may still work; worth a check.
- OpenCode's V2 plugin API changed how hooks are registered [X4]. The plugin `backstage
  install` writes may need the same migration on macOS.
- Codex hooks must be "reviewed and trusted before they run" [X2]. The README's install
  instructions don't mention that step.
- While this report was being written, the installed pre-tool-use hook blocked a shell command
  that only appended text to this file. The text, inside a quoted here-document, mentioned the
  path of an executable inside an app bundle, and `screenIntrusion` read the here-document's
  body as commands. A false positive worth a test case.

## Sources

Dates are the page's own date where it shows one. I read the sources in the "Display and
driver" and "Prior art" groups, and [P5], directly. The other groups were collected by
research passes that returned verbatim quotes with their URLs; I did not re-open those pages.
"Secondary" marks forums, blogs and third-party code.

**Display and driver**

- [D1] Microsoft, Indirect display driver model overview (5 Nov 2025). https://learn.microsoft.com/en-us/windows-hardware/drivers/display/indirect-display-driver-model-overview. Sample: https://github.com/Microsoft/Windows-driver-samples/tree/main/video/IndirectDisplay
- [D2] Microsoft, IddCxMonitorArrival. https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/iddcx/nf-iddcx-iddcxmonitorarrival
- [D3] Microsoft, PnP device installation signing requirements (3 Mar 2022). https://learn.microsoft.com/en-us/windows-hardware/drivers/install/pnp-device-installation-signing-requirements--windows-vista-and-later-. Digital signatures and PnP device installation (3 Mar 2022; not re-opened). https://learn.microsoft.com/windows-hardware/drivers/install/digital-signatures-and-pnp-device-installation--windows-vista-and-late
- [D4] Microsoft, Driver signing options (23 Mar 2026). https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/driver-signing-offerings. Attestation sign Windows drivers (15 Jul 2025). https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-attestation
- [D5] Microsoft, Register for the Microsoft Windows Hardware Developer Program (11 Aug 2026). https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/hardware-program-register
- [D6] Microsoft, Building Arm64 drivers with the WDK (21 Nov 2025). https://learn.microsoft.com/en-us/windows-hardware/drivers/develop/building-arm64-drivers
- [D7] Secondary. Virtual Display Driver README. https://github.com/VirtualDrivers/Virtual-Display-Driver. SudoVDA (MIT). https://github.com/SudoMaker/SudoVDA
- [D8] Secondary. Microsoft Q&A, "Windows 11 ARM64 driver install signature validation" (2021 to 2024). https://learn.microsoft.com/en-us/answers/questions/650810/windows-11-arm64-driver-install-signature-validati. OSR, "Can't install our driver on ARM-based systems" (May 2024). https://community.osr.com/t/cant-install-our-driver-on-arm-based-systems/58747
- [D9] Microsoft, HLK test reference, Indirect Display Mode Change (seen in search results only, not read). https://learn.microsoft.com/en-ca/windows-hardware/test/hlk/testref/3c2be2fe-06c8-4dcd-ad1e-35a42018d63b
- [D10] Secondary. parsec-vdd README. https://github.com/nomi-san/parsec-vdd
- [D11] Microsoft, Creating secure device installations. https://learn.microsoft.com/en-us/windows-hardware/drivers/install/creating-secure-device-installations
- [D12] Microsoft, IDDCX_MONITOR_INFO. https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/iddcx/ns-iddcx-iddcx_monitor_info
- [D13] Microsoft, DISPLAYCONFIG_SOURCE_MODE (not re-opened). https://learn.microsoft.com/en-us/windows/win32/api/wingdi/ns-wingdi-displayconfig_source_mode
- [D14] Microsoft, Desktop layout (not re-opened). https://learn.microsoft.com/en-us/windows-hardware/drivers/display/desktop-layout
- [D15] Microsoft, ChangeDisplaySettingsExW (not re-opened). https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-changedisplaysettingsexw
- [D16] Microsoft, Announcing Windows 11 Insider Preview Build 22557 (16 Feb 2022; not re-opened). https://blogs.windows.com/windows-insider/2022/02/16/announcing-windows-11-insider-preview-build-22557/
- [D17] Microsoft, Connecting and configuring displays (24 Apr 2025; not re-opened). https://learn.microsoft.com/en-us/windows-hardware/drivers/display/connecting-and-configuring-displays. SetDisplayConfig. https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setdisplayconfig
- [D18] Microsoft, IddCx 1.4 updates for remote IDDs (28 Sep 2020; not re-opened). https://learn.microsoft.com/en-us/windows-hardware/drivers/display/iddcx1.4-updates-for-remote-idds
- [D19] Microsoft, Keyboard shortcuts in Windows (not re-opened). https://support.microsoft.com/en-us/windows/keyboard-shortcuts-in-windows-dcc61a57-8ff0-cffe-9796-cb9706c75eec
- [D20] Microsoft, ClipCursor (not re-opened). https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-clipcursor
- [D21] Microsoft, How to use multiple monitors in Windows (setting names only). https://support.microsoft.com/windows/how-to-use-multiple-monitors-in-windows-3d5c15dc-cc63-d850-aeb6-b41778147554

**Alternatives to a virtual monitor**

- [H1] Microsoft Sysinternals, Desktops (12 Oct 2021). https://learn.microsoft.com/en-us/sysinternals/downloads/desktops
- [H2] Microsoft, Desktops. https://learn.microsoft.com/en-us/windows/win32/winstation/desktops
- [H3] Secondary. MalwareTech, Hidden VNC for beginners (2015). https://www.malwaretech.com/2015/09/hidden-vnc-for-beginners.html. Stack Overflow questions 55075688 and 59137148. https://stackoverflow.com/questions/55075688 , https://stackoverflow.com/questions/59137148
- [H4] Microsoft, Detect suspicious processes running on hidden desktops (13 Jun 2024). https://techcommunity.microsoft.com/blog/microsoftthreatprotectionblog/detect-suspicious-processes-running-on-hidden-desktops/4072322
- [H5] Microsoft, DWMWINDOWATTRIBUTE. https://learn.microsoft.com/en-us/windows/win32/api/dwmapi/ne-dwmapi-dwmwindowattribute. Raymond Chen on cloaking (2 Mar 2020). https://devblogs.microsoft.com/oldnewthing/20200302-00/?p=103507
- [H6] Secondary. Stack Overflow question 55273112, `DWMWA_CLOAK` access denied. https://stackoverflow.com/questions/55273112
- [H7] Chromium, native window occlusion tracker: source, design note, feature flag. https://chromium.googlesource.com/chromium/src/+/main/ui/aura/native_window_occlusion_tracker_win.cc , https://chromium.googlesource.com/chromium/src/+/main/docs/windows_native_window_occlusion_tracking.md , https://chromium.googlesource.com/chromium/src/+/main/ui/base/ui_base_features.cc
- [H8] Raymond Chen on MoveWindowToDesktop (23 Nov 2020). https://devblogs.microsoft.com/oldnewthing/20201123-00/?p=104476. Secondary: MScholtes/VirtualDesktop README. https://github.com/MScholtes/VirtualDesktop
- [H9] Microsoft, Windows Sandbox: overview (8 Oct 2026), install, `.wsb` configuration and CLI pages. https://learn.microsoft.com/en-us/windows/security/application-security/application-isolation/windows-sandbox/
- [H10] Microsoft, Hyper-V requirements (28 Oct 2025). https://learn.microsoft.com/en-us/virtualization/hyper-v-on-windows/reference/hyper-v-requirements
- [H11] Microsoft, Child sessions. https://learn.microsoft.com/en-us/windows/win32/termserv/child-sessions
- [H12] Microsoft, Experimental agentic features (updated 5 Dec 2025). https://support.microsoft.com/en-us/windows/ai/ai-features/experimental-agentic-features. MCP server containment (4 Dec 2025). https://learn.microsoft.com/en-us/windows/ai/mcp/servers/mcp-containment
- [H13] Microsoft, Microsoft Execution Containers (7 Oct 2026). https://blogs.windows.com/windowsdeveloper/2026/10/07/microsoft-execution-containers-policy-driven-containment-for-ai-agents/. SDK and its requirements. https://github.com/microsoft/mxc

**Launch, hooks, injection**

- [L1] Microsoft, STARTUPINFOW. https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ns-processthreadsapi-startupinfow. ShowWindow. https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-showwindow
- [L2] Microsoft, SHELLEXECUTEINFOW. https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-shellexecuteinfow. Raymond Chen on which monitor a new window goes to (26 Nov 2012). https://devblogs.microsoft.com/oldnewthing/20121126-00/?p=5993
- [L3] Microsoft, The Taskbar. https://learn.microsoft.com/en-us/windows/win32/shell/taskbar. Raymond Chen on taskbar rules (2003) and Alt-Tab rules (2007). https://devblogs.microsoft.com/oldnewthing/20031229-00/?p=41283 , https://devblogs.microsoft.com/oldnewthing/20071008-00/?p=24863. ITaskbarList::DeleteTab. https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-itaskbarlist-deletetab
- [L4] Microsoft, SetWinEventHook. https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwineventhook. Out-of-context hook functions. https://learn.microsoft.com/en-us/windows/win32/winauto/out-of-context-hook-functions
- [L5] Microsoft, CBTProc. https://learn.microsoft.com/en-us/windows/win32/winmsg/cbtproc
- [L6] Microsoft, WM_WINDOWPOSCHANGING. https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-windowposchanging. WM_SHOWWINDOW. https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-showwindow
- [L7] Microsoft, Arm64EC (24 Mar 2026). https://learn.microsoft.com/en-us/windows/arm/arm64ec. Arm64X PE files. https://learn.microsoft.com/en-us/windows/arm/arm64x-pe. x86 emulation on Arm. https://learn.microsoft.com/en-us/windows/arm/apps-on-arm-x86-emulation. Arm64EC ABI. https://learn.microsoft.com/en-us/windows/arm/arm64ec-abi
- [L8] Microsoft Detours. Wiki: https://github.com/microsoft/Detours/wiki. ARM64EC target (merged 2 Apr 2025): https://github.com/microsoft/Detours/pull/338. Hooking ARM64EC code (merged 24 Aug 2026): https://github.com/microsoft/Detours/pull/388. Open items: https://github.com/microsoft/Detours/issues/292 , https://github.com/microsoft/Detours/pull/385. DetourCreateProcessWithDllEx: https://github.com/microsoft/Detours/wiki/DetourCreateProcessWithDllEx
- [L9] MinHook, PolyHook 2 and safetyhook READMEs. https://github.com/TsudaKageyu/minhook , https://github.com/stevemk14ebr/PolyHook_2_0 , https://github.com/cursey/safetyhook
- [L10] Microsoft, SetWindowsHookExW. https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowshookexw
- [L11] Microsoft, PROCESS_MITIGATION_BINARY_SIGNATURE_POLICY. https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-process_mitigation_binary_signature_policy. Protecting anti-malware services. https://learn.microsoft.com/en-us/windows/win32/services/protecting-anti-malware-services-
- [L12] Chromium, sandbox design. https://chromium.googlesource.com/chromium/src/+/main/docs/design/sandbox.md. Reducing Chrome crashes caused by third-party software (2017). https://blog.chromium.org/2017/11/reducing-chrome-crashes-caused-by-third.html
- [L13] Microsoft, Uncovering cross-process injection with Windows Defender ATP (8 Mar 2017). https://www.microsoft.com/en-us/security/blog/2017/03/08/uncovering-cross-process-injection-with-windows-defender-atp/

**UI Automation, input, focus**

- [I1] Microsoft, UI Automation overview and clients overview. https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-uiautomationoverview , https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-clientsoverview
- [I2] Microsoft, Implementing Invoke. https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-implementinginvoke. IUIAutomationValuePattern::SetValue. https://learn.microsoft.com/en-us/windows/win32/api/uiautomationclient/nf-uiautomationclient-iuiautomationvaluepattern-setvalue
- [I3] Microsoft, Working with virtualized items. https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-workingwithvirtualizeditems
- [I4] Microsoft, UI Automation providers overview. https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-providersoverview. Custom automation peers. https://learn.microsoft.com/en-us/windows/apps/design/accessibility/custom-automation-peers
- [I5] Chromium accessibility overview. https://chromium.googlesource.com/chromium/src/+/main/docs/accessibility/overview.md. Chrome, Windows UIA support update (14 Aug 2025). https://developer.chrome.com/blog/windows-uia-support-update. Electron accessibility. https://github.com/electron/electron/blob/main/docs/tutorial/accessibility.md. Qt 5.11 changes. https://github.com/qt/qtbase/blob/5.15/dist/changes-5.11.0. Flutter, Accessibility on Windows. https://github.com/flutter/flutter/blob/master/docs/platforms/desktop/windows/Accessibility-on-Windows.md
- [I6] Raymond Chen, "You can't simulate keyboard input with PostMessage" (30 May 2005). https://devblogs.microsoft.com/oldnewthing/20050530-11/?p=35513. Follow-ups (25 Sep 2015, 19 Mar 2025). https://devblogs.microsoft.com/oldnewthing/20150925-00/?p=91511 , https://devblogs.microsoft.com/oldnewthing/20250319-00/?p=110979
- [I7] Microsoft, SendInput. https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput. About keyboard input. https://learn.microsoft.com/en-us/windows/win32/inputdev/about-keyboard-input
- [I8] Microsoft, KBDLLHOOKSTRUCT and MSLLHOOKSTRUCT. https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-kbdllhookstruct , https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-msllhookstruct
- [I9] Microsoft, LowLevelKeyboardProc. https://learn.microsoft.com/en-us/windows/win32/winmsg/lowlevelkeyboardproc
- [I10] Microsoft, SetForegroundWindow (6 Oct 2025). https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setforegroundwindow. Raymond Chen (16 Oct 2013, 16 Nov 2026). https://devblogs.microsoft.com/oldnewthing/20131016-00/?p=2913 , https://devblogs.microsoft.com/oldnewthing/20261116-01/?p=112863
- [I11] Microsoft, InjectSyntheticPointerInput. https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-injectsyntheticpointerinput. InjectTouchInput. https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-injecttouchinput. Touch injection note (Windows 8 era). https://learn.microsoft.com/en-us/previous-versions/windows/hardware/design/dn613882(v=vs.85)
- [I12] Microsoft, TrackPopupMenu. https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-trackpopupmenu

**Audio**

- [A1] Microsoft, Audio sessions (11 Mar 2025). https://learn.microsoft.com/en-us/windows/win32/coreaudio/audio-sessions. Session volume controls. https://learn.microsoft.com/en-us/windows/win32/coreaudio/session-volume-controls. AUDCLNT_STREAMFLAGS constants. https://learn.microsoft.com/en-us/windows/win32/coreaudio/audclnt-streamflags-xxx-constants. ISimpleAudioVolume. https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nn-audioclient-isimpleaudiovolume
- [A2] Microsoft, IAudioSessionManager2::GetSessionEnumerator. https://learn.microsoft.com/en-us/windows/win32/api/audiopolicy/nf-audiopolicy-iaudiosessionmanager2-getsessionenumerator. IAudioSessionControl2::GetSessionIdentifier. https://learn.microsoft.com/en-us/windows/win32/api/audiopolicy/nf-audiopolicy-iaudiosessioncontrol2-getsessionidentifier
- [A3] Secondary. EarTrumpet source: session mute and meter; per-app routing. https://github.com/File-New-Project/EarTrumpet/blob/master/EarTrumpet/DataModel/WindowsAudio/Internal/AudioDeviceSession.cs , https://github.com/File-New-Project/EarTrumpet/blob/master/EarTrumpet/DataModel/WindowsAudio/Internal/AudioPolicyConfigService.cs
- [A4] Microsoft, IAudioSessionNotification::OnSessionCreated. https://learn.microsoft.com/en-us/windows/win32/api/audiopolicy/nf-audiopolicy-iaudiosessionnotification-onsessioncreated. RegisterSessionNotification. https://learn.microsoft.com/en-us/windows/win32/api/audiopolicy/nf-audiopolicy-iaudiosessionmanager2-registersessionnotification
- [A5] Microsoft, Exclusive-mode streams (17 Jul 2026). https://learn.microsoft.com/en-us/windows/win32/coreaudio/exclusive-mode-streams
- [A6] Chromium, audio service README. https://chromium.googlesource.com/chromium/src/+/main/services/audio/README.md. Microsoft, WebView2 process model. https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/process-model
- [A7] Microsoft, AUDIOCLIENT_ACTIVATION_TYPE and AUDIOCLIENT_ACTIVATION_PARAMS. https://learn.microsoft.com/en-us/windows/win32/api/audioclientactivationparams/ne-audioclientactivationparams-audioclient_activation_type , https://learn.microsoft.com/en-us/windows/win32/api/audioclientactivationparams/ns-audioclientactivationparams-audioclient_activation_params. ApplicationLoopback sample. https://github.com/microsoft/windows-classic-samples/blob/main/Samples/ApplicationLoopback/README.md. OBS source. https://github.com/obsproject/obs-studio/blob/master/plugins/win-wasapi/win-wasapi.cpp
- [A8] Secondary. win-capture-audio issue 23 (26 Aug 2021). https://github.com/bozbez/win-capture-audio/issues/23. OBS forum threads. https://obsproject.com/forum/threads/bypass-windows-volume-level-in-capture.176825/ , https://obsproject.com/forum/threads/how-do-i-mute-audio-from-a-certain-window-while-still-making-it-so-you-can-hear-in-the-recording.163301/

**Capture**

- [C1] Microsoft, IGraphicsCaptureItemInterop::CreateForWindow. https://learn.microsoft.com/en-us/windows/win32/api/windows.graphics.capture.interop/nf-windows-graphics-capture-interop-igraphicscaptureiteminterop-createforwindow
- [C2] Microsoft, GraphicsCaptureSession.IsBorderRequired and IncludeSecondaryWindows (23 Jul 2026). https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.graphicscapturesession.isborderrequired , https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.graphicscapturesession.includesecondarywindows. GraphicsCaptureItem.TryCreateFromWindowId. https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.graphicscaptureitem.trycreatefromwindowid
- [C3] Microsoft, Screen capture (27 Aug 2026). https://learn.microsoft.com/en-us/windows/apps/develop/media-authoring-processing/screen-capture
- [C4] OBS source, winrt-capture.cpp. https://github.com/obsproject/obs-studio/blob/master/libobs-winrt/winrt-capture.cpp
- [C5] WebRTC source, WGC capturer. https://webrtc.googlesource.com/src/+/refs/heads/main/modules/desktop_capture/win/wgc_capturer_win.h , https://webrtc.googlesource.com/src/+/refs/heads/main/modules/desktop_capture/win/wgc_capture_session.cc
- [C6] Chromium source, snapshot_win.cc. https://chromium.googlesource.com/chromium/src/+/refs/heads/main/ui/snapshot/snapshot_win.cc. WebRTC GDI window capturer. https://webrtc.googlesource.com/src/+/refs/heads/main/modules/desktop_capture/win/window_capturer_win_gdi.cc. Microsoft, PrintWindow (lists only `PW_CLIENTONLY`). https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-printwindow
- [C7] Microsoft, DWM thumbnail overview. https://learn.microsoft.com/en-us/windows/win32/dwm/thumbnail-ovw. DwmRegisterThumbnail. https://learn.microsoft.com/en-us/windows/win32/api/dwmapi/nf-dwmapi-dwmregisterthumbnail
- [C8] Microsoft, SetWindowDisplayAffinity. https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowdisplayaffinity
- [C9] Secondary: Sunshine configuration. https://docs.lizardbyte.dev/projects/sunshine/latest/md_docs_2configuration.html. Microsoft, IDXGIOutput1::DuplicateOutput. https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgioutput1-duplicateoutput

**Process model and permissions**

- [P1] Microsoft, Windows Integrity Mechanism Design (Vista era). https://learn.microsoft.com/en-us/previous-versions/dotnet/articles/bb625963(v=msdn.10). Secondary, for hooks and elevated windows: AutoHotkey FAQ. https://www.autohotkey.com/docs/v2/FAQ.htm
- [P2] Microsoft, UI Automation security overview (18 Feb 2026). https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-securityoverview. UAC settings and configuration (8 Oct 2026). https://learn.microsoft.com/en-us/windows/security/application-security/application-control/user-account-control/settings-and-configuration
- [P3] Microsoft, AF_UNIX comes to Windows (19 Dec 2017). https://devblogs.microsoft.com/commandline/af_unix-comes-to-windows/
- [P5] Microsoft, Job objects (14 Jul 2025). https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects

**Languages**

- [G1] Swift.org, Install Swift on Windows. https://www.swift.org/install/windows/. Swift 6.4 released. https://www.swift.org/blog/swift-6.4-released/. swift-foundation README. https://github.com/swiftlang/swift-foundation/blob/main/README.md
- [G2] WinSDK module map. https://github.com/swiftlang/swift/blob/main/stdlib/public/Platform/winsdk.modulemap. swift-winrt. https://github.com/thebrowsercompany/swift-winrt. Secondary: Swift forums, Upcoming changes to Windows Swift SDKs (25 Jul 2025). https://forums.swift.org/t/upcoming-changes-to-windows-swift-sdks/81313
- [G3] Rust, Windows MSVC platform support. https://doc.rust-lang.org/nightly/rustc/platform-support/windows-msvc.html. Rust 1.91.0 (30 Oct 2025). https://blog.rust-lang.org/2025/10/30/Rust-1.91.0/. arm64ec target. https://doc.rust-lang.org/nightly/rustc/platform-support/arm64ec-pc-windows-msvc.html
- [G4] microsoft/windows-rs, `windows` crate. https://github.com/microsoft/windows-rs/blob/master/crates/libs/windows/readme.md
- [G5] Microsoft, Native AOT deployment (3 Nov 2026). https://learn.microsoft.com/dotnet/core/deploying/native-aot/. CsWin32. https://github.com/microsoft/CsWin32
- [G6] C++/WinRT maintainer comment (23 Mar 2023). https://github.com/microsoft/cppwinrt/issues/1289#issuecomment-1481303844
- [G7] microsoft/windows-drivers-rs README. https://github.com/microsoft/windows-drivers-rs/blob/main/README.md

**Packaging and signing**

- [K1] Microsoft, Prepare to package a desktop application (MSIX). https://learn.microsoft.com/windows/msix/desktop/desktop-to-uwp-prepare
- [K3] Microsoft, PnPUtil command syntax. https://learn.microsoft.com/windows-hardware/drivers/devtest/pnputil-command-syntax. DevCon migration and DevGen. https://learn.microsoft.com/windows-hardware/drivers/devtest/devcon-migration , https://learn.microsoft.com/windows-hardware/drivers/devtest/devgen. SwDeviceCreate. https://learn.microsoft.com/windows/win32/api/swdevice/nf-swdevice-swdevicecreate. DIFx guidelines. https://learn.microsoft.com/previous-versions/windows/drivers/install/difx-guidelines
- [K4] nefcon (MIT). https://github.com/nefarius/nefcon
- [K5] Microsoft, Artifact Signing quickstart (21 May 2026) and FAQ (17 Nov 2026). https://learn.microsoft.com/azure/trusted-signing/quickstart , https://learn.microsoft.com/azure/trusted-signing/faq
- [K6] Microsoft, SmartScreen reputation for Windows app developers (4 May 2026). https://learn.microsoft.com/windows/apps/package-and-deploy/smartscreen-reputation
- [K7] winget installer manifest schema. https://github.com/microsoft/winget-cli/blob/master/schemas/JSON/manifests/latest/manifest.installer.latest.json. Microsoft, winget manifest, repository and policies pages. https://learn.microsoft.com/windows/package-manager/package/manifest , https://learn.microsoft.com/windows/package-manager/package/repository , https://learn.microsoft.com/windows/package-manager/package/windows-package-manager-policies
- [K8] Velopack docs: Windows packaging; hooks. https://docs.velopack.io/packaging/operating-systems/windows , https://docs.velopack.io/integrating/hooks
- [K9] WinSparkle README and publishing guide. https://github.com/vslavik/winsparkle/blob/master/README.md , https://winsparkle.org/guides/publishing-updates/

**Agents** (these pages show no dates and change often)

- [X1] Claude Code docs: setup, tools reference, hooks, settings, environment variables. https://code.claude.com/docs/en/setup , https://code.claude.com/docs/en/tools-reference , https://code.claude.com/docs/en/hooks , https://code.claude.com/docs/en/settings , https://code.claude.com/docs/en/env-vars
- [X2] Codex docs: Windows, hooks, skills. https://learn.chatgpt.com/docs/windows/windows-sandbox , https://learn.chatgpt.com/docs/windows/windows-app , https://learn.chatgpt.com/docs/hooks , https://learn.chatgpt.com/docs/build-skills. Source. https://github.com/openai/codex
- [X3] Cursor docs: hooks, skills. https://cursor.com/docs/hooks , https://cursor.com/docs/skills
- [X4] OpenCode docs and source. https://opencode.ai/docs/ , https://opencode.ai/docs/skills/ , https://github.com/anomalyco/opencode/blob/dev/packages/util/src/global-roots.ts , https://github.com/anomalyco/opencode/blob/dev/packages/core/src/shell/select.ts , https://github.com/anomalyco/opencode/blob/dev/services/site/src/docs/content/build/plugins/migrate-v1.mdx
- [X5] Microsoft, `start` command. https://learn.microsoft.com/windows-server/administration/windows-commands/start. Start-Process. https://learn.microsoft.com/powershell/module/microsoft.powershell.management/start-process. Invoke-Item. https://learn.microsoft.com/powershell/module/microsoft.powershell.management/invoke-item. about_Operators. https://learn.microsoft.com/powershell/module/microsoft.powershell.core/about/about_operators
- [X6] Microsoft, PROCESSENTRY32. https://learn.microsoft.com/windows/win32/api/tlhelp32/ns-tlhelp32-processentry32. GetProcessTimes. https://learn.microsoft.com/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes. RTL_USER_PROCESS_PARAMETERS. https://learn.microsoft.com/windows/win32/api/winternl/ns-winternl-rtl_user_process_parameters

**Prior art**

- [R1] Cua, Inside Windows computer use (27 May 2026). https://cua.ai/blog/inside-windows-computer-use. The no-foreground contract. https://cua.ai/docs/concepts/the-no-foreground-contract
- [R2] Microsoft, UFO² overview. https://microsoft.github.io/UFO/ufo2/overview
