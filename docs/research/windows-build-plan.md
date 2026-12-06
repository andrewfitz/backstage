# Backstage for Windows: build plan

A build plan for a native Windows version of Backstage, x64 and ARM64, with the same contract
as the Mac app (1.5.1): the same `backstage` commands, JSON, sessions, skill and hook.

- **Target:** Windows 11 24H2 and later (build 26100+). I test on 26H2, with one optional
  smoke run on a 24H2 snapshot. Nothing older, and no compatibility code for older versions
  of anything. Windows 11 26H1 (ARM64, Snapdragon X2 PCs) passes the build check but is
  untested: it runs on no machine I can reach.
- **Cost:** nothing. What money would add is in section 13.
- **"I"** is Claude, the coding agent working in this repository. I write the code and run
  the experiments and tests, in Windows VMs in UTM on this Mac and on GitHub's hosted runners.
- **Nothing here has run on Windows yet.** Where a design rests on a fact I haven't confirmed,
  it says *unverified* and names the experiment that settles it. Numbers in brackets are
  sources at the end. The feasibility study [`windows-port.md`](windows-port.md) holds the
  background and the sources for everything not cited here.
- There are no dates or durations: steps are ordered by dependency.

## 1. What gets built

Two places to run an app out of the user's sight, chosen by one setting.

1. **The hidden display** ("display mode", primary). A virtual monitor made by our own
   driver, on the user's own desktop. It covers the whole Mac feature list, including "send
   your own apps backstage". Its weak point is input: Windows has no way to send real input
   to one background app, so agents' input goes through UI Automation and posted messages,
   and some apps ignore those.
2. **The isolated desktop** (the fallback). A Remote Desktop child session of the same user:
   a second desktop with its own windows, cursor, focus and sound. No driver, real input. It
   can't take an app that is already running, there is one per machine, and it needs Windows
   Pro or higher.

`backstage settings mode automatic|display|isolated` decides where agents' launches go.

The pieces:

| Piece | Language | What it is |
|---|---|---|
| `backstage-tray.exe` | Rust | The tray app and daemon. Runs in the user's session, never elevated. Owns everything: the display, launches, capture, input, audio, guards |
| `backstage.exe` | Rust | The CLI. A thin client that forwards over a per-user named pipe |
| `BackstageDisplay` | C++ | A user-mode (UMDF) IddCx display driver: up to eight virtual monitors |
| `backstage-hook` DLLs | C | Loaded into the user's own dev builds at launch, so their windows never appear on the real screen |
| `backstage-stage.exe`, `backstage-viewer.exe` | Rust | The helper inside the isolated desktop, and the process that keeps that session connected |
| `backstage-setup.exe`, `backstage-install.exe` | Rust | The only elevated code: driver install and removal; and the launcher around the installer |

**What ships first is a developer preview.** It is unsigned and has been tested only in
virtual machines. Who can run it:

| | Works when |
|---|---|
| Isolated desktop, x64 and ARM64 | Windows Pro or higher (Home is expected not to work; E5 checks). An administrator enables child sessions once, at install |
| Hidden display, x64 | Any edition, if experiment E1 passes: the installer signs the driver on that PC with a throwaway certificate (section 7) |
| Hidden display, ARM64 | Only on a machine in Windows test-signing mode. ARM64 needs a Microsoft-certified driver for anything else, and certification is deferred (section 13) |
| Any PC with Smart App Control on | Nothing runs: it blocks unsigned programs and has no per-app exception [18] |

## 2. Key technical choices

| Choice | Reason |
|---|---|
| Rust for the daemon and CLI; C++ for the driver; C for the hook DLLs | Rust has first-class Win32/COM bindings and builds for both architectures. The driver starts from Microsoft's C++ IddCx sample. The hook DLL must be tiny and build for four ABIs |
| The daemon is a tray app in the user's session, not a service | A service has no desktop. One process owns hooks, capture, audio and job handles |
| The daemon never runs elevated | An elevated daemon would launch agents' apps as administrator and turn the pipe into a UAC bypass. If started elevated it relaunches itself through a per-user scheduled task and exits |
| The tray app is `backstage-tray.exe`; the CLI is `backstage.exe` | Windows file names ignore case, so `Backstage.exe` and `backstage.exe` can't share a directory |
| Per-user named pipe with a random name, user-only DACL, first-instance flag, remote clients rejected | Only the same user's unsandboxed processes can drive the user's apps; nobody can squat the name |
| The CLI sends named `BACKSTAGE_*` settings, not its whole environment. A launched app gets the user's normal environment plus the caller's `PATH`, a short list of dev variables, and `--env` | Agents' shells hold API keys. Dev builds still need `PATH` to find their DLLs |
| A UMDF IddCx driver that discards frames | User-mode, so a bug can't crash the kernel. It never reads pixels. Capture happens in the user's session |
| A monitor belongs to the file handle that plugged it, with a linger after the handle closes | A daemon restart or update causes no display change, and a dead daemon's monitor goes away by itself |
| Backstage owns only process trees it created | It must never mute, move or kill a program the user was already running |
| One kill-on-close job object per launch; `show` clears that flag before handing the app over | Agents' apps die with the daemon instead of landing on the user's screen. A process can't leave a job, so a shared job would kill an app after `show` [5] |
| Packaged apps, shell-opened documents and programs that forward to a running copy are not started on the hidden display | They can't be started hidden, and Windows may hand the request to the user's own running instance [3][4]. Under `automatic` they go to the isolated desktop |
| Where an app runs is decided before it starts, from static facts | Starting it to look at it, then restarting elsewhere, would run it twice |
| Screenshots are built from the app's own window surfaces over a grey background | A crop of the monitor can contain another session's app, a stray window or the wallpaper |
| Agents' input never uses `SendInput` on the user's desktop | Real input would move the user's cursor and focus. If background input can't do it, the command says `needs: real-input` |
| One hook DLL per ABI (x86, x64, ARM64, ARM64EC), picked by the loader; it must acknowledge before the launch counts as hooked | "The DLL loaded" proves nothing about whether its hooks are in |
| The fallback is a Remote Desktop child session | Same user and files, real input, no driver. It is what Power Automate and UiPath ship [9]. MXC containers and the agent workspace can't show or drive a GUI app today |
| The parent session finds the child session and hands the helper a one-use token | The helper has no API to ask "who is my parent"; without the token any process could pose as it |
| Hooks answer with JSON and exit 0, in each agent's own shape, named by `--host` | `powershell -Command` turns exit code 2 into 1 [13], which agents read as a failed hook and let through |
| The Codex rule that runs `backstage` outside Codex's sandbox is off by default | With it, any sandboxed Codex turn can start any program unsandboxed through `backstage launch` [11] |
| Inno Setup behind a small launcher of ours; per-machine install | MSIX can't carry a driver or an injected DLL. Inno can't return custom exit codes or run a step as the invoking user after elevation [15] |
| WinSparkle with the existing Sparkle EdDSA key, plus an EdDSA-signed manifest | Updates don't depend on a code-signing certificate. The manifest covers version and architecture, which the feed's text doesn't sign |
| Windows releases are never marked "latest" on GitHub; Windows copies read one permanent feed URL | Every shipped Mac copy reads its feed from `releases/latest`. An installed Windows copy can only ever be reached through the URL it was built with |
| x64 driver: signed on each PC with a throwaway key. ARM64: test-signing mode only | Certification is deferred. A user-mode driver on x64 can be trusted locally; ARM64 release catalogs must be signed by Microsoft's certification programme [1] |
| One command-line toolchain in the VM: the EWDK | It carries MSVC, the linker, the SDK and the WDK in one image [20]. No IDE anywhere |
| One repository, with the shared contract in `spec/` and a conformance suite run against both binaries | The Mac and Windows products share commands, JSON, hook decisions and the skill; one pull request changes all three |

## 3. Architecture

```
 agent's shell (PowerShell, Git Bash, cmd; also an SSH login)
   │  backstage.exe   (CLI: parses, works out the agent session, forwards)
   │       │ named pipe, this user only
   ▼       ▼
 backstage-tray.exe   (tray app and daemon; user's session; medium integrity)
   ├─ registry: apps, agent sessions, displays, settings, journals
   ├─ display backend                         ├─ isolated backend
   │    driver client ─► BackstageDisplay     │    backstage-viewer.exe (RDP control, hidden)
   │    launcher: jobs, hidden first show,    │       │ loopback RDP: a child session
   │       hook DLL for dev builds            │       ▼
   │    capture from window surfaces          │    backstage-stage.exe (inside the session):
   │    UIA + posted input                    │       launch, capture, UIA, real input,
   │    audio: session mute + journal         │       audio; talks back over a second pipe
   │    guards: cursor, focus, keyboard,      │
   │       stray windows                      │
   ├─ tray menu, preview, hotkey, auto-send, updater
   └─ backstage-setup.exe (elevated, on demand): driver install, repair, removal
```

### 3.1 Starting the daemon

- At sign-in, if the user turned Start at Login on: an `HKCU\…\Run` entry.
- On demand: the CLI starts `backstage-tray.exe` detached. From an SSH login (Session 0) or an
  elevated shell it asks Task Scheduler to run a per-user task instead, which starts the
  daemon in the user's interactive session at medium integrity (unverified; E12).
- One daemon per home: at start the daemon opens `daemon.lock` in its home with no sharing.
  A second one fails that open and exits. It then writes `daemon.json` (PID, start time, the
  pipe's name) by rename, after the pipe is listening.
- Everything per-user (the scheduled task, the offer to install the skill and hooks) is done
  by the daemon at its first run in each profile, not by the installer, which may be running
  as a different, administrator account.
- The daemon, never the CLI, starts apps: the job must outlive the command, and an agent's
  own job or sandbox must not own the app.

### 3.2 The driver

`BackstageDisplay`, a UMDF 2 IddCx driver in C++, forked from Microsoft's IndirectDisplay
sample.

- **Device.** One root-enumerated device, one IddCx adapter, eight monitor slots. Each slot
  has a fixed EDID serial, connector index and container ID, so Windows remembers its layout.
  Modes from 800×600 to 3840×2160 at 60 Hz, SDR. The EDID's physical size is chosen so Windows
  picks 100% scaling (200% for `BACKSTAGE_SCALE=2`).
- **Frames.** Per monitor, a worker thread and a Direct3D device on the render adapter IddCx
  names. It waits on the next-frame event, acquires the buffer, reports it processed, and
  releases it unread. The loop is needed so composition doesn't stall. It stops on unassign
  or device loss.
- **Control.** A device interface with six fixed-size I/O controls (appendix A). `PLUG`
  returns an opaque lease ID; `CLAIM` needs it.
- **Lease and linger.** A monitor belongs to the handle that plugged it. When the handle
  closes, the slot lingers (15 s for slot 1 of the default home, 0 otherwise, as on the Mac)
  and a new daemon can claim it.
- **Who may call.** Interactive users, medium integrity and above. The driver itself refuses
  `PLUG` and `CLAIM` from a session that isn't the active console session, and a one-second
  timer unplugs monitors whose owner has left the console. Otherwise a disconnected user's
  process could plug a monitor onto someone else's desktop.
- **Identity.** Friendly name "Backstage". The EDID manufacturer field uses the reserved `CID`
  value with a placeholder block for now; registering a real ID is deferred (section 13).

**Layout.** The daemon, not the driver, places a new monitor: fresh `QueryDisplayConfig`,
edit only our own paths, `SetDisplayConfig` with save-to-database. It re-asserts its layout
on every display change, because Windows keys saved layouts by the set of connected displays
and may mirror a set it hasn't seen. If Windows moved one of the user's own paths as a side
effect, the daemon puts it back and journals the change; a journalled change is undone later
only if the layout still has the values Backstage wrote. Microsoft says monitors must share
part of an edge [10], so the hidden monitor sits on the smallest shared edge Windows accepts
and the cursor guard keeps the pointer out (E2 finds what Windows accepts).

**Suspended.** If no real display is on, or the user's session leaves the console (fast user
switching, Remote Desktop), or the graphics adapter resets, Windows could make the hidden
monitor the user's desktop. The daemon hides managed windows, unplugs its monitors and marks
display mode *suspended*; apps keep running. Pixel and coordinate commands answer
`{"ok": false, "needs": "display"}`; UI Automation still works. When a display is back for
3 s it re-plugs and re-shows without activating. If the user sets the hidden monitor to
duplicate, or to be the only display, Backstage suspends instead of fighting.

### 3.3 Launching and containment (display mode)

**Before the app starts**, the daemon decides where it runs from: `--mode` or the setting;
flags that need a backend (`--display`, `--strict`, `--audio`, `--inaudible`); what kind of
target it is; a shipped table of per-application facts (for example, Chromium-family browsers
need real input for coordinate clicks); and which backends are available.

| Tier | For | How | Result |
|---|---|---|---|
| 1. Hooked | The user's dev builds (below) | `CreateProcessW` suspended; a loader of the target's architecture loads the hook DLL; resume. Inside, a thread `WH_CBT` hook moves each window to the hidden monitor at creation, vetoes activation and sets `WS_EX_TOOLWINDOW`. The DLL acknowledges over `BACKSTAGE_HOOK_ACK` | `containment: "windows"`: no window of the app's tree shows on the user's screen |
| 2. Hidden first show | Other programs Backstage can start with `CreateProcessW` | `STARTUPINFO` with `SW_HIDE` and a position on the hidden monitor; move the first window there; show without activating. Later windows are caught by a WinEvent hook and moved | `containment: "best-effort"`: a later window may show for up to 50 ms |
| Not on the hidden display | Packaged apps; documents and URLs opened by association; programs known to forward to a running copy (browsers, Office, VS Code); any tier 2 target whose executable the user already has running; elevated targets | Under `automatic`, started in the isolated desktop. Under `--mode display`, or with no isolated desktop, refused before anything starts | `containment: "full"` in the isolated desktop |

- **Dev build** means: an executable under the launching session's project root (the nearest
  ancestor of its working directory with a `.git`), not under a dependency directory
  (`node_modules`, `.venv`, `vendor`, package caches), and unsigned or test-signed. Each child
  process is judged the same way. `settings hook-dll off` and `launch --no-hook` turn it off.
- **Children.** The app's job reports new processes; the DLL also intercepts process creation
  in its own process (Microsoft Detours, pinned), starts the child suspended, loads the
  matching DLL and resumes. A child that isn't a dev build behaves as tier 2.
- **`--open FILE|URL`** is appended to the command line of the process Backstage creates. It
  never goes through the shell.
- **Forwarding.** If a started process hands its work to a running copy and exits, the launch
  fails with `{"ok": false, "forwarded": true}`. Backstage does nothing to the receiver.
- **`--strict`** accepts only `full`; `--strict=windows` accepts `full` or `windows`.
- **Shell surfaces.** Toasts, notification-area icons and taskbar flashes are drawn by the
  shell the user shares with the app. Only the isolated desktop confines them, which is why
  tier 1 is `windows` and not `full`. Console children are created with `CREATE_NO_WINDOW`.

**Jobs.** Each launch gets its own job with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`; the daemon
holds the only handle. `quit --force` terminates that job. If the daemon dies, agents' apps
die with it (on the Mac a hard kill leaves them running on the user's screen). Apps the user
sent backstage are never in a job and are never force-quit.

**`show --pid` is a transaction:** clear kill-on-close on the app's job; tell the hook DLL to
let go and wait for its answer; undo the mute and window styles Backstage wrote; move the
windows to the user's monitor; drop the registry entry. Only then `ok`. A failed step undoes
the earlier ones. After `show`, Backstage has no hold on the app.

**Guards**, all in the daemon, installed only while a hidden monitor is plugged:

| Guard | Mechanism |
|---|---|
| Cursor | `WH_MOUSE_LL`: a move onto a hidden monitor is swallowed and the cursor put back. A 50 ms check as backup |
| Focus | `EVENT_SYSTEM_FOREGROUND`: if a managed app takes the foreground, give it back to the user's previous window (from inside the app by the hook DLL; else `AttachThreadInput`; else `WS_EX_NOACTIVATE` on managed windows) |
| Keyboard | `WH_KEYBOARD_LL`: while a managed window holds the foreground, every key that isn't Backstage's own is held, then replayed to the window the user was typing in. If that window is gone or the desktop switched, the keys are dropped and the tray says typing was interrupted |
| Strays | Each second, windows of unmanaged processes sitting on a slot this daemon owns, longer than `BACKSTAGE_STRAY_GRACE`, are moved to the primary monitor without activation. Windows of processes Backstage once launched are left to an explicit `recover`, as on the Mac |

The hooks live on a dedicated thread with a bare message loop and no locks, COM or
allocation; a second thread reinstalls them every 5 s. If the guards turn out blind while an
elevated window is in front (E3), display-mode operations that could move focus or the
cursor pause until it isn't.

### 3.4 Capture

An image returned to an agent contains only windows of that agent session's apps, drawn at
their positions over a neutral grey. Sources, in order; E6 decides which ship:

1. The window's own surface, with Windows.Graphics.Capture per window. Works when the window
   is covered. Windows may show a prompt or draw a border for an unpackaged app (unverified).
2. `PrintWindow(PW_RENDERFULLCONTENT)` in a disposable worker with a 2 s limit, because it
   can hang on a hung app.
3. Desktop Duplication of the hidden output, only when the output is positively ours (not
   mirrored, not primary) and every window on it belongs to the requesting session. The
   daemon holds one duplicator per output. It can't run while the lock screen or a UAC
   prompt is up, and Windows allows four duplicating programs per session [6].

If none works the answer is `capture unavailable` with the reason; never a stale frame or a
physical output. Screenshot results carry `origin`, `scale`, `mode` and `display`; the rule
is `point = origin + imagePixel / scale`, as on the Mac. All Backstage binaries are
`PerMonitorV2` DPI-aware. The tray preview is one DWM thumbnail per managed window, laid out
on a scaled map of the display.

### 3.5 UI tree and input

One `IUIAutomation` client in the daemon with 2 s connection and transaction timeouts. Roles
are UIA control types; actions are UIA patterns. Refs are `w<HWND>.<child path>`, re-checked
against the UIA runtime ID.

| Command | How, in display mode |
|---|---|
| `press`, `click --ref` | The element's own pattern (`Invoke`, `Toggle`, `SelectionItem`, `ExpandCollapse`); else a posted click at its centre |
| `set --ref` | `ValuePattern.SetValue`: replaces the whole value |
| `menu` | `WM_COMMAND` for classic menus (no menu opens); UIA expand and invoke for the rest |
| `click x y`, `hover`, `drag` | Posted mouse messages. Never a UIA action on whatever is under the point |
| `type` | `EM_REPLACESEL` for standard edit controls; else `WM_CHAR` to the focused child. Inserts at the caret or fails. `TextPattern` is read-only [8], and `SetValue` would replace |
| `key` | Posted key messages only. Many apps read the real modifier state and ignore posted shortcuts |
| `scroll` | `WM_MOUSEWHEEL` and `WM_MOUSEHWHEEL` at the point |

- **Pretend activation.** A window that was never activated has no focused child, and
  single-window toolkits (Chromium, WPF, WinUI, Qt Quick, Flutter) track focus from
  `WM_ACTIVATE`. Before the first key or click the daemon sends the window `WM_NCACTIVATE`,
  `WM_ACTIVATE` and `WM_SETFOCUS` without changing the real foreground. Hooked apps do it from
  inside and also answer `GetForegroundWindow` with their own window. Unverified; E7.
- **When it can't be done:** `{"ok": false, "needs": "real-input", "hint": "relaunch with
  --mode isolated"}`.
- **Results** say `via` (`uia`, `message`, `posted`, `in-process`, `real`) and `delivery`
  (`confirmed`, or `queued` for a posted message). A timed-out action is reported as unknown
  and not retried: a second `Invoke` on "Delete" is worse than an honest unknown.
- Chromium, Electron and WebView2 apps are launched with `--force-renderer-accessibility` and
  `--disable-features=CalculateNativeWinOcclusion`.

### 3.6 Sound

- **Mute.** For each render endpoint the daemon registers for new audio sessions, then
  enumerates the ones that exist. A session is muted (`ISimpleAudioVolume`) only if every
  process on it belongs to one managed app.
- **Journal.** Windows remembers a session's mute across restarts. Before each write the
  daemon journals what it found and what it wrote; on `show`, `quit`, daemon start and
  uninstall it restores a value only if the session still has the value Backstage wrote.
- **First sound.** Hooked apps mute themselves from the DLL before any stream starts. Others
  can be heard until the session notification is handled (E11 measures the gap).
- **`audio` in results:** `silent` (hooked app, or isolated desktop), `muted-after-start`
  (tier 2), `attenuated` (below), `unsupported` (exclusive-mode streams, shared sessions).
  `--inaudible` succeeds only where `silent` is possible, decided before launch.
- **Measuring** (`--audio`, `audio`, `wait --sound`, `audio record`) comes after the first
  preview. Candidates, settled by E11: process-loopback capture with the session volume at
  −100 dB and the samples scaled back up; the session's peak meter, which reportedly still
  reads while muted; or metering render buffers in the hook DLL.

### 3.7 IPC and state

- **Pipe.** `\\.\pipe\backstage.<SID>.<random>`, name published in `daemon.json`. Server:
  first-instance flag, remote clients rejected, DACL for the user only; refuses to serve if
  its own token is elevated. Client: checks the pipe's owner and that the server process is
  the installed `backstage-tray.exe`.
- **Frames.** Length-prefixed JSON. Request: protocol number, `argv`, `cwd`, the named
  `BACKSTAGE_*` settings, the agent session, client PID; for `launch`, also `PATH` and the
  allow-listed dev variables. Reply: `stdout`/`stderr` chunks, then `exit`. A client that
  disconnects cancels its command. Frames are capped at 1 MiB.
- **Sandboxed agents** (Codex's Windows sandbox runs commands as another user or under a
  restricted token) can't open the pipe. The DACL is not widened; see section 9.
- **Files**, under `%LOCALAPPDATA%\Backstage` (`BACKSTAGE_HOME`): `daemon.json`, `apps.json`
  (the registry), `settings.json`, `displays.json` (lease IDs), `installed.json` (the exact
  hook entries `install` wrote), `journal\` (mute, window styles, display layout), `logs\`,
  `shots\<session>\`. Machine-wide, under `%ProgramData%\Backstage`: `machine.json` (which
  components were installed, the driver's device instance ID, the certificate thumbprint).
- **Agent sessions** follow `Session.swift`'s rules: `BACKSTAGE_SESSION`; else the nearest
  agent ancestor and its session variable (`CLAUDE_CODE_SESSION_ID`, `CODEX_THREAD_ID`,
  `GROK_SESSION_ID`, `OPENCODE_SESSION_ID`); else the console's owning shell; else the nearest
  non-shell ancestor. Ancestors come from a process snapshot, each link checked by start
  time, because Windows reuses PIDs.

### 3.8 The mode setting and the isolated desktop

| `mode` | Meaning |
|---|---|
| `automatic` (default) | The hidden display when it works and can take this launch; otherwise the isolated desktop. The result says which and why |
| `display` | Only the hidden display. If it can't take the launch, the launch fails with the reason |
| `isolated` | Agents' apps always go to the isolated desktop |

Set with `backstage settings mode`, the tray's Mode submenu, `BACKSTAGE_MODE` for one command,
or `launch --mode` for one app. The mode is recorded per app at launch; changing the setting
moves nothing, and both backends can run side by side. A mode this machine can't use is shown
as unavailable with the reason.

`automatic` picks the isolated desktop when: the driver isn't installed or didn't start; the
daemon isn't on the console; display mode is suspended; the target can't be started on the
hidden display (section 3.3); `--strict` was given; or the app is on the "needs real input"
list.

Everything the user does to their own apps (Send Front Window, the hotkey, auto-send) uses
the hidden display whatever the setting says, because a running app can't change session.

| | Hidden display | Isolated desktop |
|---|---|---|
| Input | UIA and posted messages; app-dependent | Real input |
| Send your own running apps; auto-send | Yes | No |
| `show --pid` keeps the running app | Yes | No: a viewer window, or `--relaunch` |
| Several displays, `move`, `close-display` | Yes | No (one desktop) |
| Toasts, tray icons, taskbar flashes kept away | No | Yes |
| Packaged apps, shell-opened documents | No | Yes |
| Windows Home | Yes | No |
| Needs a driver | Yes | No |

**How the isolated desktop is built.**

- `backstage-setup.exe enable-isolated` calls `WTSEnableChildSessions` once (needs an
  administrator).
- `backstage-viewer.exe` hosts the Remote Desktop client control, sets `ConnectToChildSession`,
  turns off every redirection the product doesn't use (clipboard, drives, printers,
  microphone), sets `IgnoreServerGeneratedMouseMoves`, and connects. Its window is never
  minimised (a minimised RDP client stops rendering) and is kept out of sight: cloaked, or
  off-screen, whichever E5 shows keeps the session rendering.
- **Handshake.** The daemon writes a pending record with a one-use token and tells the viewer
  to connect. When the connection is up, the daemon calls `WTSGetChildSessionId` from its own
  session. `backstage-stage.exe` starts inside the child (an `HKCU\…\Run` entry that exits at
  once when there is no pending record; or the control's `StartProgram`, if client Windows
  honours it), connects to the stage pipe with the token, and the daemon checks the token, the
  client's session ID and its image.
- The helper serves the same backend calls as the display backend, with real input
  (`SendInput` inside that session). One lock serialises all input in the session: it has one
  cursor and one focus. The helper brings the target to that session's foreground, checks it
  is there, then sends.
- **Sound.** Audio redirection is set before connecting so that nothing reaches the user's
  speakers (`AudioRedirectionMode` "do not play", or the viewer muting its own session; E5).
  `--audio` captures that app's process tree only.
- **Viewer.** "Open Isolated Desktop" shows the same window at a normal size. `show --pid`
  raises the app there. While the user is using the viewer, agents' input waits.
- **Lifetime.** Started on the first isolated launch; logged off 10 minutes after its last
  app quits, on `stop --all`, at shutdown and before updates. Backstage only ever disconnects
  a child session it connected.

Known costs, from Microsoft's and Power Automate's pages [9]: one child session per machine
(Power Automate or UiPath using theirs blocks ours); no Windows Home; a PIN-only sign-in may
get a password prompt; the user's startup apps also start inside it; Office can't run in
both sessions at once; rendering may be software-only.

## 4. Parity with the Mac

Every public command and option not listed is the same as on the Mac, with the same JSON.
"Display" and "isolated" are where the app runs.

| Area | On Windows |
|---|---|
| `launch` targets | `.exe` path, `.lnk`, name on `PATH`, App Paths name. A packaged app's AppUserModelID only in the isolated desktop. Result has `appId` for `bundleID` |
| `launch --dock` | `--taskbar` |
| `launch --env` | The app gets the user's normal environment, the caller's `PATH`, a short dev allow-list, and `--env` |
| `launch --display N\|new`, `move`, `close-display` | Display only |
| `launch --open` | Appended to the app's command line; never the shell |
| `launch --audio`, `audio`, `wait --sound`, `audio record` | After the first preview, by E11's route. May report `attenuated` |
| `launch --inaudible` | Only where `silent` is possible; decided before start |
| New launch options | `--mode display\|isolated`, `--strict[=windows]`, `--no-hook` |
| New result fields | `mode`, `modeReason`, `launchTier`, `containment`, `capabilities`, `dpiAwareness`; `forwarded` on failure |
| `show --pid` | Display: hands the running app over. Isolated: opens the viewer with the app raised; `--relaunch` starts a fresh copy on the user's desktop |
| `status` | No permission fields. Adds `mode`, `driver`, `elevated`; `monitor` and a ready `ffmpeg` argument replace the screencapture fields |
| `doctor` | Checks the Windows build (26100+), the driver, the monitor and layout, the guards, capture, mute, the hook DLLs, the isolated desktop |
| `cleanup-displays`, `BACKSTAGE_LOCAL`, the CLI-install menu item | Removed: nothing to clean up, no stand-alone CLI build, the installer puts the CLI on `PATH` |
| `settings hotkey` | Default `ctrl+alt+win+b` (`ctrl+alt+shift+b` if that won't register). Modifier names `ctrl`, `alt`, `shift`, `win` |
| `settings auto-send` | Rules name an executable path or AppUserModelID. A matching app is sent as is: its window moves to the hidden display and its process keeps running (never relaunched, since a saved preference doesn't show the app's state survives a restart). Needs display mode |
| New settings | `mode`; `hook-dll on\|off` |
| `screenshot` | Built from window surfaces. Default scale 1 (the Mac's is 2). `--full` takes `--display N` or `--mode isolated` when a session has apps on both |
| `tree`, `find`, `action` | UIA control types and pattern names (`invoke`, `toggle`, `expand`, `select`, `scroll-into-view`, …) |
| `click x y`, `drag`, `hover`, `key`, `type` | Display: posted messages; may answer `needs: real-input`. Isolated: real input |
| Input results | Add `via` and `delivery` |
| `install` | Same eleven agents (`--claude`, `--codex`, `--grok`, `--opencode`, `--antigravity`, `--copilot`, `--kiro`, `--vibe`, `--qwen`, `--kimi`, `--deepseek`). Adds `--codex --host-rule`. `hook pre-tool-use` adds `--json --host <name>` |
| `BACKSTAGE_SHOW=1` | Also `$env:BACKSTAGE_SHOW=1; …` and `set "BACKSTAGE_SHOW=1" && …` |
| Environment | `BACKSTAGE_HOME` defaults to `%LOCALAPPDATA%\Backstage`; `BACKSTAGE_SCALE` defaults to 1; `BACKSTAGE_MENUBAR` becomes `BACKSTAGE_TRAY`; adds `BACKSTAGE_MODE`, `BACKSTAGE_SUSPEND_TIMEOUT` |
| Tray | The app count is drawn into the icon. Preview is a small window first, in the menu later. Adds a Mode submenu, Install Display Driver, Open Isolated Desktop, Quit Backstage. Force Quit is its own item |
| Never sent backstage | Explorer and shell hosts, anything under `%WinDir%`, Backstage itself, full-screen exclusive apps, elevated apps |
| Permissions | None to grant. One administrator approval at install |
| Daemon killed hard | Agents' apps end with it (their jobs close). On the Mac they land on the user's screen |
| No real display, or the console goes elsewhere | Apps are suspended, not shown on a stand-in display |
| Locked screen | Screenshots may be unavailable in display mode (E6); the isolated desktop is expected to keep working |
| Elevated apps | Can't be driven or moved by an unelevated daemon; refused |
| Headless use over SSH with nobody signed in | Not supported: there is no desktop |
| Smaller differences | `launch` starts the app in the caller's working directory. `BACKSTAGE_INAUDIBLE_DYLIB` has no equivalent (release builds load the hook DLL only from the install directory). `BACKSTAGE_LAUNCH_DEADLINE` matters only for packaged apps. The hidden `__` test commands get Windows counterparts (`__tray-render`, `__stage`, `__setup`, `__classify`) |

## 5. Experiments

Each is a throwaway program in a VM and a short write-up in `windows/docs/spikes/`. Each
decides something. Timing results come from the ARM64 VM only; the x64 VM is emulated.

| # | Question | How | Decides |
|---|---|---|---|
| E0 | Can the VMs do the job? | Drive both VMs over SSH with a harness in the signed-in session. In the ARM64 VM, test-signing on: does Microsoft's IddCx sample show a changing picture with no real GPU; does a child session connect. Is the emulated x64 VM usable for a ten-step UI walk | No frames on ARM64 → develop display mode on x64. x64 VM unusable → x64 is built on CI and only smoke-tested, E1 can't run, and the x64 hidden display isn't offered. Both → display mode is built but untested, and the preview is the isolated desktop |
| E1 | Does x64 take a driver signed on the machine, with Secure Boot on and no test mode? | In the x64 VM: make a certificate, sign the sample driver's catalog, trust it, delete the key, install. First the same package with test-signing on, as a control. Also: with memory integrity on, if the emulated VM can turn it on; does it still load and reinstall after the certificate expires; what Defender and Smart App Control do | Pass → x64 hidden display by local signing. Fail → x64 display mode needs test mode, like ARM64. Fails after expiry → add a timestamp at signing |
| E2 | Does an IddCx monitor behave? | Plug and unplug from an unelevated process; lease and linger across a client restart; layout saved and restored; the smallest shared edge Windows accepts; default topology for a monitor it hasn't seen; which scaling it picks | The layout rule, and whether the first plug must happen at install |
| E3 | Do the cursor and focus guards hold? | Scripted pointer crossings and focus grabs, 10,000 each, with a normal and with an elevated window in front; hook latency | Under 1 ms at the 99th percentile and nothing on the hidden monitor → as designed. Blind under elevation → pause while elevated. Can't hold at all → agents default to the isolated desktop |
| E4 | What does Windows do with the hidden monitor when no real display is left? | Disable the VM's display adapter; take the console with Remote Desktop; display-off power state | Confirms the suspended rule, or shows it needs a stand-in monitor |
| E5 | Is the child session a workable hidden desktop? | Connect with the viewer visible, cloaked, off-screen: does it keep rendering and can the helper capture and send input. Helper start routes. Audio modes. Is there a dialog at connect. Pro and Enterprise, and a Home image (Power Automate says child sessions don't work on Home [9]; unverified for the raw API) | Renders hidden → as designed. Works on Home → Home gets the isolated desktop too. Needs a visible window → the isolated desktop is a small visible window, and `automatic` doesn't pick it silently. Needs a service → no isolated desktop |
| E6 | Which capture sources are correct and clean? | Each source against six framework fixtures, with a differently coloured foreign window overlapping, while locked, and across a UAC prompt | Which of the three sources ship, and what works while locked |
| E7 | How far does input without focus go? | Each UIA pattern and posted gesture on the six fixtures plus Notepad, Chrome and VS Code, with and without pretend activation | The per-application "needs real input" list. If keyboard or pointer input fails on most, agents' launches default to the isolated desktop where it exists |
| E8 | Does the keyboard guard lose or misdeliver keys? | A known key stream typed into the VM as hardware input (UTM's virtual keyboard) while a hidden app keeps taking focus | Zero misdelivered → as designed |
| E9 | How well does tier 2 hide a launch? | Fixtures with a splash, a late second window and a child window; time each on a real output | Later windows under 50 ms → tier 2 ships. Over → those apps go to the isolated desktop |
| E10 | Can a hidden app be kept off the taskbar and Alt-Tab from outside? | `ITaskbarList::DeleteTab`; cross-process `WS_EX_TOOLWINDOW` | The tier 2 route, or a documented limit |
| E11 | Can sound be muted cleanly and still measured? | Time from first sample to mute; journal restore after a kill; loopback while muted and at −100 dB; the peak meter while muted; an in-process tap | The `--audio` route, and whether tier 2 can be `silent` |
| E12 | Do the agents' hooks behave as documented on Windows? | Each agent natively: an allowed and a denied command, a missing hook program, the shell each uses, the session ID each gives; Codex in each sandbox mode; starting the daemon from SSH | Fixes section 9's tables. A host whose shell isn't known gets no hook until it is |
| E13 | Does the hook DLL work in every ABI? | Load and acknowledge before the first window, in the process and in a child, for x64 and x86 on x64 and ARM64, ARM64EC, x64 and x86 on ARM64 | Which ABIs get tier 1; the rest stay tier 2 |
| E14 | What can the hosted runners do? | Interactive desktop, UIA, capture, driver install, child sessions, audio device, on `windows-latest` and `windows-11-arm` | What runs in CI and what runs only in the VMs |

## 6. Build order

"VM" is the ARM64 VM; "x64 VM" the emulated one, for function only.

### Phase 0: set up

| Step | Deliverable | Proved by |
|---|---|---|
| 0.1 | Two Windows 11 26H2 VMs in UTM (ARM64 native, x64 emulated [17]), each with OpenSSH, an auto-signed-in test user, and snapshots: clean; test-signing on; Secure Boot on. Optionally a 24H2 snapshot for one smoke run | I can start them with `utmctl` and run a window in the signed-in session over SSH |
| 0.2 | Toolchain in the ARM64 VM (section 6.1) | The IddCx sample, a C DLL and a Rust binary build for x64 and ARM64 from one script |
| 0.3 | Repository: `windows/` workspace, `spec/`, `conformance/`, CI workflows | A push builds both architectures on the hosted runners |
| 0.4 | Test harness, fixtures (first cut) and recorders (section 10) | The pixel recorder catches a one-frame flash; each fixture answers the scripted walk |
| 0.5 | E0 | Written up |

### 6.1 Toolchain

- **In the VM: the EWDK**, one ISO with MSVC, the linker, the Windows SDK and the WDK [20].
  Mount it, run `LaunchBuildEnv.cmd`, and build everything from that shell: the driver
  (`msbuild`), the hook DLLs and loaders (`cl`), and Rust.
- **Rust** comes from rustup, with targets `x86_64-`, `aarch64-` and `i686-pc-windows-msvc`.
  `cargo` is run inside the EWDK environment, so rustc finds `link.exe` and the libraries on
  `PATH` and `LIB`. (Inferred: rustc looks for a Visual Studio install first and falls back
  to the environment. Step 0.2 checks it; if it fails, the linker path is set per target in
  `.cargo/config.toml`.)
- **x64 binaries** are cross-built in the ARM64 VM; the emulated x64 VM only runs them.
- **Installer:** Inno Setup. **Updater:** WinSparkle 0.9.4 through FFI.
- **Crates:** `windows` (Win32, COM, WinRT), `tokio`, `serde`. UI Automation, audio and
  capture are called through `windows` directly. The CLI parser is hand-written from
  `spec/commands.json`, because error texts are part of the contract.
- **CI** uses what the hosted runner images already carry, with the image label pinned and
  the tool versions printed in the log. The driver builds on `windows-11-arm` for both
  architectures (that image has the WDK; `windows-latest` doesn't [22]). `windows-latest` is
  Windows Server: it builds and unit-tests, nothing more.
- No Visual Studio IDE anywhere.

### 6.2 Repository layout

```
spec/            commands.json, result schemas, hook cases, skill template, session cases
conformance/     run.py: runs any backstage binary against spec/ (offline and live suites)
Sources/ …       macOS, unchanged
windows/
  crates/        backstage-core (no Win32: args, sessions, registry, placement, settings)
                 backstage-ipc, -win, -display, -capture, -uia, -input, -audio, -guard,
                 -launch, -backend (trait Backend: display and isolated), -agents,
                 -trayui, -update
                 bins: backstage-daemon (backstage-tray.exe), backstage-cli (backstage.exe),
                 backstage-stage, backstage-viewer, backstage-setup, backstage-install
  hook/          C: hook DLLs per ABI, loaders
  driver/        C++: BackstageDisplay
  installer/  fixtures/  tests/  docs/
```

`backstage-core`, the shell tokenisers and the classifier build and test on the Mac. The
isolated backend reuses the capture, UIA, input, launch and audio crates from inside the
session. The skill's source of truth moves to `spec/skill/SKILL.md.tmpl`, which generates
both `Skill.swift` and the Rust text.

### Phase 1: experiments

E1 first for x64, then E2 to E7 (they decide the architecture), then E8 to E14. After E2–E7:

| Hidden display | Isolated desktop | Then |
|---|---|---|
| Works | Works | Build both as planned |
| Works | Doesn't | Build display mode; the setting shows Isolated as unavailable |
| Works, input weak | Works | Build both; agents' launches default to the isolated desktop where it exists |
| Doesn't | Works | Build the isolated desktop only: agents-only, Pro and above |
| Doesn't | Doesn't | Stop |

### Phase 2: core (display mode, agents' apps, one display)

| Step | Deliverable | Proved by |
|---|---|---|
| 2a | `spec/` extracted from the Swift code; `conformance/run.py` | Offline suites green against the Mac binary; the Mac's own suites still pass |
| 2b | CLI, daemon skeleton, pipe, agent sessions, registry, settings, never-elevated rule | Offline conformance green on Windows. Started from an elevated prompt, the daemon is medium-integrity. Two `start`s at once leave one daemon. A secret in the caller's environment reaches no file, log or launched app |
| 2c | Driver 1.0, display client, layout, cursor guard. E1 repeated on our own driver | `doctor` shows a monitor with frames flowing; a daemon restart causes no display change; the cursor can't enter; a `PLUG` from a disconnected session is refused |
| 2d | Launch decision, tier 2, refusals, jobs, placement, `list`, `quit`, `logs`, `windows`, `window`, `show` | Fixtures launch with nothing on the user's output (pixel recorder). Packaged and forwarding targets are refused with nothing started. Killing the daemon ends agents' apps. After `show`, killing the daemon leaves the app and its unsaved document alone |
| 2e | The suspended rule and layout journal | With the adapter disabled, the console taken, and display-off: no managed window on a user output; apps intact afterwards; the user's own layout changes survive |
| 2f | Hook DLL for native x64 and ARM64: loader, acknowledgment, placement, activation veto, self-mute, pretend activation, children | Dev-build fixtures (Win32, WPF, Qt, Electron's child) show zero frames on the user's output. Defender raises nothing |
| 2g | Capture and `screenshot` | Pixel tests against fixture colours; a foreign-coloured overlapping window never appears in an image; `origin` and `scale` are right at 100% and 200% |
| 2h | UIA: `tree`, `find`, `wait`, `press`, `set`, `focus`, `action`, `menu` | The scripted walk on every fixture; a hung provider times out in 2 s |
| 2i | Input: `click`, `type`, `key`, `scroll`, `drag`, `hover`; focus and keyboard guards | E7's support table reproduced by tests. A click at a point found in a screenshot hits its control at 100% and 200%. No user keystroke misdelivered while agents type |
| 2j | Mute and journal | A fixture that plays at start is silent at a loopback recorder when hooked; killing and restarting the daemon restores every mute it still owns |
| 2k | Tray: icon, app list, preview window, Show on My Screen, Quit, settings items | Menu-model test (`__tray-render`) |
| 2l | Hook classifier, `hook --json --host`, `install`/`uninstall` for Claude Code and Codex, the Windows skill | Hook cases green in every payload and reply shape; install and uninstall in a throwaway profile; one scripted session per agent |

Exit: live conformance green in display mode, and the pixel recorder shows what each launch
promised (nothing for `windows`, under 50 ms for `best-effort`).

### Phase 3: the isolated desktop

| Step | Deliverable | Proved by |
|---|---|---|
| 3a | Viewer, child-session enable, handshake, stage pipe, lifetime | The session comes up hidden and ends with the daemon; a helper with no pending record exits; a foreign child session is never disconnected |
| 3b | `backstage-stage.exe`: launch, capture, UIA, real input, audio | Live conformance green under `BACKSTAGE_MODE=isolated`. An agent command racing a user click in the viewer never types into the wrong window |
| 3c | The `mode` setting, the launch decision across backends, `--mode`, `--strict` | With the driver disabled, `automatic` falls back. A counter fixture started under `automatic` has run exactly once. Each "No" in section 3.8's table returns a structured error |
| 3d | `show --pid` viewer and `--relaunch`; tray items; `status`, `doctor`, skill text | Menu-model test; both agents drive a fixture in each mode |

### Phase 4: the developer preview

| Step | Deliverable | Proved by |
|---|---|---|
| 4a | Launcher and installer; `backstage-setup` (local signing, driver install, repair, removal); uninstall | Clean install, repair, upgrade and uninstall on each image; a before-and-after snapshot of registry, driver store, device tree, certificate stores and `PATH` shows no difference; exactly one device node and one certificate after repair and upgrade |
| 4b | Release build in CI | The release's files match the CI build by hash |
| 4c | WinSparkle, the feed, the signed manifest, driver update | Update from the previous build on both architectures. An altered installer, an older one, one for the other architecture and an altered manifest are each refused. A Mac copy of 1.5.1 still finds its own update after a Windows release |
| 4d | README and troubleshooting for Windows | It quotes the real SmartScreen and UAC prompts and says who can run the preview |

Release: **developer preview 0.9** as a GitHub release, not marked latest. Agents' apps;
Claude Code and Codex.

### Phase 5: parity

Each step ships as its own preview.

| Step | Deliverable | Proved by |
|---|---|---|
| 5a | Hook DLLs for x86 and ARM64EC; cross-architecture children | E13's table, by test |
| 5b | Send Front Window Backstage, the hotkey, refusal and caution lists, journalled window styles | Port of `tests/send.sh`; after a killed daemon the journals repair everything |
| 5c | Auto-send | Port of `tests/autosend.sh`; a rule added while an editor has unsaved work loses nothing |
| 5d | Several displays: `--display`, `move`, `close-display`, reservations | Ports of `tests/multidisplay.sh`, `displays.sh`, `strays.sh` |
| 5e | Sound measuring: `--audio`, `audio`, `wait --sound`, `audio record`, the tray meter | Port of `tests/audio.sh`: levels within 1 dB |
| 5f | Preview picture in the menu, send cue, screen-reader notifications | Menu-model tests |
| 5g | Grok Build, OpenCode, Antigravity, Copilot CLI, Kiro, Vibe, Qwen Code, Kimi Code | Hook cases in each payload shape; one scripted session each |
| 5h | The remaining display-change handling: Remote Desktop, user switching, graphics resets | No managed window on a user's or remote viewer's output in any of them |

### Phase 6: hardening

Ports of the remaining Mac suites, a two-session load run, a soak run, the setup suite with
each install step forced to fail, an in-place Windows update, two users signed in, and the
optional smoke run on 24H2. The plan
ends at a hardened preview; 1.0 needs what section 13 defers.

## 7. Signing

Nothing is signed by a certificate authority.

**The app and installer are unsigned.** On Windows 11 that means:

- SmartScreen warns on the downloaded installer ("if there's no reputation… presents a
  warning to the user" [19]); the user clicks through.
- The elevation prompt shows an unknown publisher.
- With Smart App Control on, nothing runs: "There is currently no way to bypass Smart App
  Control protection for individual apps" [18]. Signing the app with the machine's own
  certificate wouldn't help: it "only considers certificates issued by trusted providers" [18].
- Defender may flag an unsigned program that installs input hooks. Files can be submitted to
  Microsoft for review.

**The driver on x64: signed on each PC.** `backstage-setup.exe install-driver`, already
elevated:

1. Makes an RSA key and a self-signed certificate: a subject unique to this install,
   code-signing usage only, valid for one day.
2. Signs the driver's catalog (built unsigned in CI) with SHA-256, using the signing API in
   Windows.
3. Adds the certificate, without the key, to the machine's Trusted Root and Trusted
   Publishers stores. With the signer in Trusted Publishers, Windows installs the driver
   without a prompt [2].
4. Destroys the key. Nothing else can ever be signed with it.
5. Installs the driver and records the certificate's thumbprint in `machine.json`.

A driver update repeats this with a fresh key and removes the old certificate after the new
driver is verified. Uninstall removes the certificate from both stores. No key is shared
between machines or kept anywhere. That this works with Secure Boot on and no test mode is
unverified until E1; a user-mode driver has no kernel part for kernel signing policy to
refuse, and other virtual display drivers install this way.

Two things to know. Microsoft says putting a signer in Trusted Publishers "should never be
followed for any driver package that is distributed outside your organization" [2]; the
danger it guards against is a publisher key many machines trust, which this design doesn't
have. And a managed PC may refuse locally added roots; there the driver step fails and the
app runs in the isolated desktop.

**The driver on ARM64: test-signing mode only.** Windows on ARM64 requires release catalogs
"to have been signed by WHQL" [1], so a locally trusted certificate isn't enough. The same
local signing produces a test signature, honoured only where the owner has turned on
test-signing mode (Secure Boot off, `bcdedit /set testsigning on` [7]). Backstage never
changes boot settings. Where test mode is on, the tray offers "Install Display Driver (test mode)".

**Development** uses the same local signing in the VMs.

**Certification is deferred:** section 13.

## 8. Installer and updates

**Installer.** One per architecture, per-machine, under `%ProgramFiles%\Backstage`. What users
download is `Backstage-<ver>-<arch>.exe`: our launcher with the Inno Setup installer inside.

The launcher exists for three things Inno Setup can't do:

- **Exit codes** of our own: 20 in use, 22 nothing can work on this PC, 23 another install is
  running. Inno's are a fixed list [15].
- **A step as the invoking user.** It starts unelevated, then runs an elevated copy of itself
  for the machine work; the unelevated half does per-user clean-up at uninstall.
- **The "in use" check.** The elevated half takes a lock file under `%ProgramData%\Backstage`
  that every daemon honours (no new launches while it exists), lists Backstage processes in
  every session, and stops with exit 20 if any daemon has apps running. It never closes
  another user's apps.

What it does, with one UAC prompt:

1. Checks the build (26100+) and architecture. If neither mode can work on this PC (ARM64
   Home outside test mode), it says so and installs nothing.
2. Copies files, adds the directory to the machine `PATH`, writes `machine.json`.
3. Display driver (ticked by default where it can work; the page says: "adds a display driver
   and a one-time certificate to this PC's trusted certificates"): local signing, then find
   our device node by its recorded instance ID or create it, install the package on it,
   check it is bound and started and a test monitor shows frames, then plug slot 1 once and
   save the layout. A failed update keeps the previous driver bound.
4. Isolated desktop (ticked by default on Pro and above): enable child sessions, recording
   whether they were already on.
5. Doesn't start the daemon. The user opens Backstage from the Start menu, or the first
   `backstage` command starts it.

Silent install: `/VERYSILENT`, with `/NODRIVER`, `/NOISOLATED`, `/FORCECLOSE`. Repair and
upgrade keep the choices recorded in `machine.json`.

**Updates.** WinSparkle [16] reads `appcast-windows.xml` from one permanent URL (GitHub Pages
for this repository), with `windows-x64` and `windows-arm64` items. Before running a download the
app checks the EdDSA signature over the installer, and checks the file's hash, version
(higher than the running one) and architecture against a manifest signed with the same key.
It runs the launcher with fixed arguments and ignores any in the feed. The daemon shuts down
cleanly first (agents' apps quit, sent apps handed back) and raises slot 1's linger so the
new daemon claims the same monitor. The app accepts exactly the driver interface version it
was built with; when the driver changes, the update replaces it before the new daemon starts.

Release steps: tag → CI builds → draft GitHub release, not marked latest → on this Mac the
installers and manifest are signed with the Sparkle key → publish → then the feed is replaced.

**Uninstall** leaves the machine as it found it: stop the daemon (agents' apps quit, sent
apps handed back with their styles), restore journalled mutes and layout changes Backstage
still owns, log off the isolated session, remove the skill and exactly the hook entries
`installed.json` records, the scheduled task and `Run` entry; then, elevated: remove the
device, the driver package and the certificate, put the child-session setting back if
Backstage turned it on and nothing else uses it, and delete the files.

## 9. Agent integrations

Eleven agents, as in the Mac's current tree: Claude Code, Codex, Grok Build, OpenCode, Google
Antigravity (app and `agy` CLI), GitHub Copilot CLI, Kiro CLI, Mistral Vibe, Qwen Code, Kimi
Code and DeepSeek Harness (skill only, `%USERPROFILE%\.dsh\skills`). Only the current version of each (Gemini CLI, which Antigravity CLI replaced for free-tier users, is not covered). `install` writes the skill and, with `--hooks`, merges one hook
entry into the agent's own configuration; `uninstall` removes exactly what `installed.json`
recorded and leaves everything else.

**Grok Build** replaced Cursor on 30 November 2026 and is one agent under `--grok`, with two
install targets: its terminal agent `grok`, and its desktop app, which still uses the
`.cursor` directory.

| Agent | Skill | Hook |
|---|---|---|
| Claude Code | `%USERPROFILE%\.claude\skills\backstage\` | `settings.json`, `PreToolUse`, matcher `Bash\|PowerShell`, exec form (`command` + `args`), timeout 5 s |
| Codex | `%USERPROFILE%\.codex\skills\backstage\` | `hooks.json`, `PreToolUse`, matcher `Bash`, the PowerShell form in `commandWindows`. Codex asks the user to trust a new hook before it runs |
| Grok Build, `grok` | `%USERPROFILE%\.grok\skills\backstage\` | Its own file `%USERPROFILE%\.grok\hooks\backstage.json`, `PreToolUse`, matcher `Bash` |
| Grok Build, desktop app | `%USERPROFILE%\.cursor\skills\backstage\` | `%USERPROFILE%\.cursor\hooks.json`, `beforeShellExecution`, PowerShell form |
| OpenCode 2 | `%USERPROFILE%\.config\opencode\skills\backstage\` | A plugin file that calls `backstage.exe hook pre-tool-use` directly |
| Antigravity | `%USERPROFILE%\.gemini\config\skills\backstage\` | `%USERPROFILE%\.gemini\config\hooks.json`, a top-level `backstage` entry, `PreToolUse`, matcher `^run_command$` (command in `toolCall.args.CommandLine`), timeout 5 s, PowerShell form (as Gemini CLI runs hooks) |
| Copilot CLI | `%USERPROFILE%\.copilot\skills\backstage\` | Its own file `%USERPROFILE%\.copilot\hooks\backstage.json`, `version: 1`, `preToolUse`, matcher `powershell`, `timeoutSec: 5` (a timeout fails open; any other hook failure denies, so the command must step aside when backstage is missing). The command is in the `powershell` field: `if (-not (Test-Path -LiteralPath '…' -PathType Leaf)) { exit 0 }; & '…' hook pre-tool-use --json --host copilot`. Whether Copilot reads that field rather than the cross-platform `command` is for E12 to confirm |
| Kiro CLI | `%USERPROFILE%\.kiro\skills\backstage\` | Its own file `%USERPROFILE%\.kiro\hooks\backstage.json`, `version: "v1"`, trigger `PreToolUse`, matcher `^execute_pwsh$`, timeout 5, PowerShell form (assumed from its PowerShell shell tool) |
| Mistral Vibe | `%USERPROFILE%\.vibe\skills\backstage\` | A `[[hooks]]` table named `backstage` in `%USERPROFILE%\.vibe\hooks.toml`, `type = "pre_tool"`, `match = "re:bash\|process_start"` (the Mac's), timeout 5, quoted-path form; its Windows shell tool's name and the shell it runs hooks through are for E12 to confirm |
| Qwen Code | `%USERPROFILE%\.qwen\skills\backstage\` | `%USERPROFILE%\.qwen\settings.json`, `PreToolUse`, matcher `^run_shell_command$`, timeout 5, PowerShell form (assumed from Gemini CLI) |
| Kimi Code | `%USERPROFILE%\.kimi-code\skills\backstage\` | A `[[hooks]]` table in `%USERPROFILE%\.kimi-code\config.toml` with only `event`, `matcher`, `command`, `timeout` (other keys stop Kimi loading its config), matcher `^Bash$` (the Mac's), quoted-path form; its Windows shell tool's name is for E12 to confirm |
| DeepSeek Harness | `%USERPROFILE%\.dsh\skills\backstage\` | None: skill only |

Every hook command names the installed `backstage.exe` by absolute path, in the form the
host's shell needs: exec form where there is one; `& 'C:\Program Files\Backstage\backstage.exe' …`
for PowerShell; `"C:\Program Files\Backstage\backstage.exe" …` (the quoted-path form, as cmd
and `CreateProcess` read it) for Vibe and Kimi Code, both Python, assumed to run hooks through
a shell, which is cmd on Windows. Never the bare word: cmd looks in the current directory
first, and a hook runs with a repository as its working directory. Backstage merges its TOML
table as text between marker comments, and `installed.json` records the exact lines and the
line breaks added before them, so uninstall gives back the file as it was. If the agent
rewrote the file and dropped the markers, the table is found by its command, as on the Mac.

**Replies.** `backstage hook pre-tool-use --json --host <name>` always exits 0:

| `--host` | Denies with |
|---|---|
| `claude`, `codex` | `{"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "…"}}` |
| `grok` | `{"decision": "deny", "reason": "…"}` [12] |
| `grok-app` | `{"permission": "deny", "user_message": "…", "agent_message": "…"}`; allows with `{"permission": "allow"}` |
| `antigravity` | `{"decision": "deny", "reason": "…"}`; allows with `{"decision": "allow"}` (a decision is required) |
| `vibe` | `{"decision": "deny", "reason": "…"}` (Vibe treats a non-zero exit as a hook failure, not a deny) |
| `copilot` | `{"permissionDecision": "deny", "permissionDecisionReason": "…"}` |
| `kiro`, `qwen`, `kimi` | `{"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "…"}}` (Kiro 3.4+; Kiro's exact nesting is for E12 to confirm). Installed with `--json --host`, because PowerShell reports a native exit 2 as 1; the direct form's exit 2 with stderr also works for all three |
| OpenCode's plugin | Exit status 2 and stderr (no shell in between) |

Hosts without an allow form above allow with `{}`; whether Copilot and Vibe read that as no
objection (the Mac prints nothing) is for E12 to confirm.

The hook fails open: a missing or crashed hook must not stop every shell command. Where and
how each agent runs hooks on Windows is from their documentation [11][12][14] and is
confirmed by E12.

**Codex's sandbox.** A sandboxed Codex command can't open the user-only pipe, so by default
Codex asks the user before running `backstage`. `install --codex --host-rule` writes a Codex
rule (`%USERPROFILE%\.codex\rules\backstage.rules`, `prefix_rule` with `decision = "allow"`)
that runs it outside the sandbox without asking [11]. It is opt-in because it gives every
sandboxed turn a way to start programs unsandboxed.

**The classifier** answers: would this shell command put something on the user's screen? The
payload doesn't always say which shell, so a plain string is read with three tokenisers
(POSIX for Git Bash, PowerShell, cmd) and denied if any finds a blocked form.

| Blocked | Notes |
|---|---|
| `start …`; `Start-Process`, `saps`; `Invoke-Item`, `ii` | Except `start /b` or `-NoNewWindow` with a console program |
| `explorer`; `mshta`, `wt`, `control`, `*.msc`, `ms-settings:` and other URLs | |
| `rundll32` with `url.dll,FileProtocolHandler`, `shell32.dll,ShellExec_RunDLL` and the like | Other `rundll32` uses pass |
| `[Diagnostics.Process]::Start(…)`, `Shell.Application`, `WScript.Shell.Run` | Unless the target resolves to a console program |
| A document as the command word (`report.pdf`, `index.html`, `app.lnk`) | cmd and PowerShell open it in its app. Not scripts, and not when the shell is known to be POSIX |
| A GUI executable as the command word | The word is resolved as the shell would resolve it and the PE header's subsystem read. Console programs pass |
| Nested shells: `cmd /c`, `powershell -Command`, `-EncodedCommand`, `bash -c`, `iex` | Recurse, depth 3 |

A GUI program passes only as a known program in a tested invocation: `msiexec /qn`,
`regsvr32 /s`, Chromium browsers with `--headless`, `Unity.exe -batchmode -nographics`,
`godot.exe --headless`, `soffice.exe --headless`, `devenv.exe /build`, and Backstage's own
installed binaries. Build tools that happen to run the app (`cargo run`, `npm start`) and
console-subsystem debug builds that open a window are not blocked, as on the Mac; the skill
says to launch what you built with `backstage launch`. Bypass: `BACKSTAGE_SHOW=1` before the
command, or `backstage show`. The classifier's own work stays under 15 ms: no daemon, no COM,
no network.

Tests: about 250 cases in `spec/hook/cases.jsonl`, run on the Mac and in CI in every payload
shape: each blocked verb; aliases and case; nesting; sequences; documents; console programs
and builds that must pass; look-alikes (`npm start`, `docker start`, `Start-Sleep`,
`./build.sh`); here-strings that only mention a blocked command; the no-window programs and
the same flags on programs that ignore them; the bypass; malformed input.

**The skill** is generated from the shared template. The Windows text differs in: `.exe`
examples, `ctrl` for `cmd`, the never-run list (`start`, `Start-Process`, `Invoke-Item`,
`explorer`, the app's `.exe`), PowerShell and Git Bash examples side by side, a "which mode
am I in" section, and what to do on `needs: real-input`.

**Computer-use tools.** On Windows both Claude's and ChatGPT's computer use act on the real
desktop. An app they should drive must be on the user's screen (`backstage show`) or, for the
isolated desktop, in the viewer window.

## 10. Testing

| Layer | What | Where |
|---|---|---|
| Unit | `backstage-core`, tokenisers and classifier, the guards' decision functions, config editors, pipe framing | The Mac; CI on both architectures |
| Conformance, offline | Every command refusal, hook decisions, install and uninstall, session derivation, `skill` output, from `spec/` | The Mac (against the Swift binary too); CI |
| Conformance, live | The scripted walk on each fixture, in each mode, checked against the result schemas | The VMs; `windows-11-arm` where E14 allows |
| Mechanism suites | Ports of the Mac's shell suites, plus Windows-only ones: mode switching, ownership, capture cleanliness, journals, suspended display, DPI, input semantics | The VMs |
| Driver | I/O control fuzzing, plug storms, lease and linger, frame loop under device loss | The VMs |
| Setup | Install, repair, upgrade, uninstall, with steps forced to fail | VM snapshots |

**Recorders** (test-only, sharing no code with the product) are what prove nothing reaches
the user's screen. The pixel recorder duplicates every user output and looks for the
fixtures' reserved colours and tags; the event log records window, foreground and cursor
events; a key sink records what the user's foreground window received; a loopback recorder
listens on every audio endpoint.

**Fixtures:** one small app per framework with the same named controls (a button, a counter
label, text and password fields, a list, a menu, a dialog, a second window, a tone): Win32,
WPF, WinUI 3 (unpackaged and packaged), Electron, Qt (Widgets and Quick), Flutter. Plus a
"hostile" Win32 app with switches: splash first, grabs the foreground, late window, child GUI
process, single-instance forwarding, plays in the first 50 ms, ignores `WM_CLOSE`, posts a
toast, hangs.

**What a VM can't show**, and so is untested until someone has hardware: a physical monitor
blanking or rearranging when the virtual one arrives; laptop lids, docks and real sleep; real
GPUs and hybrid graphics; HDMI, USB and Bluetooth audio; touchpads and pens; timing on x64;
third-party antivirus. The README lists these. The preview's users are the first to run it
on real hardware.

## 11. Risks

1. **Input without focus is too weak** for Chromium-family and custom-drawn apps. E7 measures
   it; the isolated desktop is the per-app way out, and may become the default for agents.
2. **Local signing on x64 doesn't work**, or Defender objects to the added certificate. Then
   x64 display mode needs test mode too, until certification is taken up (section 13).
3. **Nothing is tested on real hardware.** Monitors, sleep, GPUs and audio devices are where
   a display driver and a mute manager go wrong.
4. **The emulated x64 VM is too slow to test in.** Then x64 is built in CI and smoke-tested
   only.
5. **Smart App Control and Defender** keep people from running an unsigned preview.
6. **The child session won't render hidden**, needs a service, or prompts for a password at
   every connect. Then there is no hidden fallback, and ARM64 outside test mode has nothing.
7. **A virtual monitor disturbs the user's screen**: mirroring, rearranged displays, or the
   hidden monitor becoming the desktop when the real one sleeps. The layout and suspended
   rules exist for this and can only be approximated in a VM.
8. **Security products read the technique as malware**: suspended-process DLL loading and
   low-level input hooks. Injection is limited to dev builds and can be turned off.
9. **Agents' hook formats drift**, or a sandbox blocks the pipe. The offline hook suite runs
   against each agent's newest release before every Backstage release.
10. **A Windows release breaks the Mac's update feed.** Windows releases are never marked
    latest, and a release check requires a macOS item in whatever `releases/latest` serves.

## 12. What I need from the user

- The two Windows VMs in UTM: let me create them, or create them and tell me their names.
- Sign Claude Code and Codex in once inside the ARM64 VM (the other agents later).
- The Sparkle key: sign each release's installers and manifest on this Mac, or let me run
  `sign_update` here.
- Say when to push, tag and release. A standing yes to pushing work branches would let CI run
  without asking each time.

Questions that block work:

1. May I change the Mac side as part of this: `spec/` and `conformance/` added, `Skill.swift`
   generated from a shared template, the Mac binary made to pass the shared suite?
2. The Windows feed's permanent URL: GitHub Pages for this repository, unless you would
   rather point a domain you own at it.
3. If E7 shows background input is weak, may agents' launches default to the isolated desktop
   where it exists, leaving the hidden display for Home and for your own apps?

## 13. Deferred: certification and distribution

Nothing above depends on anything here. This is what buying and certifying would add, for
when you choose to.

| Item | Unlocks | Cost |
|---|---|---|
| A signing identity for the app: Azure Artifact Signing | Runs with Smart App Control on; a publisher name at the elevation prompt; SmartScreen reputation that carries across releases; winget | About $120 a year |
| An EV code-signing certificate | The Microsoft Hardware Developer Program account; an x64 driver signed by a named publisher instead of a per-PC certificate | About $290–410 a year; a hardware token up to $379 once |
| The Hardware Developer Program, then WHCP certification with the HLK | The hidden display on ARM64 for ordinary users. Attestation signing alone is "for testing purposes only" [1] | No programme fee found. Lab hardware about $1,500–3,000 (my estimate) |
| A registered monitor manufacturer ID | A permanent EDID identity. New three-letter PNP IDs are no longer issued; the route is an IEEE company ID [21] | $910 once |
| Test PCs: an x64 desktop, an x64 laptop with hybrid graphics, an ARM64 laptop | Everything section 10 lists as untested; Windows 11 26H1, which runs only on Snapdragon X2 hardware | About $1,600–2,600 (my estimate) |
| winget and Scoop manifests | `winget install Backstage` | Free, but realistic only with a signed installer |
| A release called 1.0 | | Hardware testing and a signing identity first |

Reasons to pick one up: people can't run the preview because of Smart App Control (sign the
app); E1 fails (the EV certificate); demand for the hidden display on ARM64 or ARM64 Home
(certification); bug reports that don't reproduce in a VM (a test PC).

When a signed driver arrives it replaces the locally signed one through the ordinary driver
update, which then removes the PC's own certificate. Nothing has to be migrated.

## Appendix A. The driver's I/O controls

```c
#define BSD_INTERFACE_VERSION 1
#define BSD_MAX_SLOTS         8

#define IOCTL_BSD_GET_VERSION CTL_CODE(FILE_DEVICE_UNKNOWN, 0x800, METHOD_BUFFERED, FILE_READ_ACCESS)
#define IOCTL_BSD_GET_STATE   CTL_CODE(FILE_DEVICE_UNKNOWN, 0x801, METHOD_BUFFERED, FILE_READ_ACCESS)
#define IOCTL_BSD_PLUG        CTL_CODE(FILE_DEVICE_UNKNOWN, 0x802, METHOD_BUFFERED, FILE_WRITE_ACCESS)
#define IOCTL_BSD_UNPLUG      CTL_CODE(FILE_DEVICE_UNKNOWN, 0x803, METHOD_BUFFERED, FILE_WRITE_ACCESS)
#define IOCTL_BSD_CLAIM       CTL_CODE(FILE_DEVICE_UNKNOWN, 0x804, METHOD_BUFFERED, FILE_WRITE_ACCESS)
#define IOCTL_BSD_SET_LINGER  CTL_CODE(FILE_DEVICE_UNKNOWN, 0x805, METHOD_BUFFERED, FILE_WRITE_ACCESS)

typedef struct { UINT32 interfaceVersion; } BSD_HELLO;                 /* GET_VERSION in  */
typedef struct { UINT32 interfaceVersion, driverVersion, maxSlots; } BSD_VERSION; /* out  */
typedef struct { UINT8  bytes[16]; } BSD_LEASE;                        /* opaque         */
typedef struct { UINT32 slot, width, height, scalePercent; } BSD_PLUG; /* out: BSD_LEASE */
typedef struct { UINT32 slot; } BSD_SLOT;                              /* UNPLUG         */
typedef struct { UINT32 slot; BSD_LEASE lease; } BSD_CLAIM;            /* out: BSD_LEASE */
typedef struct { UINT32 slot, seconds; } BSD_LINGER;                   /* 0..300         */
typedef struct { UINT32 state;            /* 0 free, 1 plugged, 2 lingering */
                 UINT32 ownerSessionId, ownedByCaller;
                 UINT32 width, height, scalePercent, lingerRemainingMs; } BSD_SLOT_STATE;
typedef struct { UINT32 activeConsoleSessionId;
                 BSD_SLOT_STATE slots[BSD_MAX_SLOTS]; } BSD_STATE;
```

- `GET_VERSION` is a handshake: until a handle has presented exactly the driver's interface
  version, every other control answers `STATUS_REVISION_MISMATCH`.
- `STATUS_ACCESS_DENIED`: `PLUG` or `CLAIM` from outside the console session; a wrong lease;
  `UNPLUG` or `SET_LINGER` on a handle that doesn't own the slot.
- `STATUS_DEVICE_BUSY`: the slot is held by another handle. `STATUS_NOT_FOUND`: the slot is
  free. `STATUS_INVALID_PARAMETER`: a size, slot or linger out of range (width 800–3840,
  height 600–2160, scale 100 or 200).

## Sources

Read on 1 December 2026. The feasibility study lists the rest.

1. Microsoft, driver signing: "Attestation signed drivers for testing scenarios… For testing purposes only"; ARM64 release catalogs must be "signed by WHQL". https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/driver-signing-offerings , https://learn.microsoft.com/en-us/windows-hardware/drivers/install/pnp-device-installation-signing-requirements--windows-vista-and-later-
2. Microsoft, Trusted Publishers certificate store. https://learn.microsoft.com/en-us/windows-hardware/drivers/install/trusted-publishers-certificate-store
3. Microsoft, `IApplicationActivationManager::ActivateApplication`: no position or hidden option; returns "the process ID of the app instance that fulfills this contract". https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-iapplicationactivationmanager-activateapplication
4. Microsoft, `SHELLEXECUTEINFOW`: "`hProcess` will be NULL if no process was launched". https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-shellexecuteinfow
5. Microsoft, Job Objects: "After a process is associated with a job, the association cannot be broken." https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects
6. Microsoft, `IDXGIOutput1::DuplicateOutput`: four processes per session; `E_ACCESSDENIED` on the secure desktop. https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgioutput1-duplicateoutput
7. Microsoft, the TESTSIGNING boot option ("requires disabling Secure Boot"). https://learn.microsoft.com/en-us/windows-hardware/drivers/install/the-testsigning-boot-configuration-option
8. Microsoft, UI Automation TextPattern overview: "do not provide a means to insert or modify text". https://learn.microsoft.com/en-us/dotnet/framework/ui-automation/ui-automation-textpattern-overview
9. Microsoft, Run desktop flows in picture-in-picture (Power Automate): child-session limits. https://learn.microsoft.com/en-us/power-automate/desktop-flows/run-desktop-flows-pip ; RDP control properties: https://learn.microsoft.com/en-us/windows/win32/termserv/imsrdpextendedsettings-property
10. Microsoft, About multiple display monitors: monitors must share part of an edge. https://learn.microsoft.com/en-us/windows/win32/gdi/about-multiple-display-monitors
11. Codex docs: rules ("Run the command outside the sandbox without prompting"), hooks, Windows sandbox. https://learn.chatgpt.com/docs/agent-configuration/rules , https://learn.chatgpt.com/docs/hooks , https://learn.chatgpt.com/docs/windows/windows-sandbox
12. Grok Build docs: hooks for `grok` and for the desktop app. https://docs.grok.com/build/features/hooks , https://docs.grok.com/build/agents-window/hooks
13. Microsoft, about_pwsh: the exit code of `-Command`. https://learn.microsoft.com/powershell/module/microsoft.powershell.core/about/about_pwsh
14. Claude Code docs: hooks, settings, skills. https://code.claude.com/docs/en/hooks ; OpenCode docs: https://opencode.ai/docs/
15. Inno Setup help: exit codes; `runasoriginaluser`. https://jrsoftware.org/ishelp/topic_setupexitcodes.htm , https://jrsoftware.org/ishelp/topic_runsection.htm
16. WinSparkle. https://github.com/vslavik/winsparkle
17. UTM: Windows guide, QEMU settings, scripting. https://docs.getutm.app/guides/windows/ , https://docs.getutm.app/settings-qemu/qemu/ , https://docs.getutm.app/scripting/scripting/
18. Microsoft, Smart App Control. https://support.microsoft.com/en-us/topic/what-is-smart-app-control-285ea03d-fa88-4d56-882e-6698afdb7003 , https://learn.microsoft.com/en-us/windows/apps/develop/smart-app-control/code-signing-for-smart-app-control
19. Microsoft Defender SmartScreen. https://learn.microsoft.com/en-us/windows/security/operating-system-security/virus-and-threat-protection/microsoft-defender-smartscreen/
20. Microsoft, Download the WDK: the EWDK is "a standalone, self-contained command-line environment for building drivers. It includes Visual Studio Build Tools, the SDK, and the WDK"; it runs natively on ARM64. https://learn.microsoft.com/en-us/windows-hardware/drivers/download-the-wdk
21. UEFI Forum PNP ID registry; IEEE company ID. https://uefi.org/PNP_ACPI_Registry , https://standards.ieee.org/products-programs/regauth/cid/
22. GitHub-hosted runners (free for public repositories; `windows-latest`, `windows-11-arm`) and runner images. https://docs.github.com/en/actions/reference/runners/github-hosted-runners , https://github.com/actions/runner-images
