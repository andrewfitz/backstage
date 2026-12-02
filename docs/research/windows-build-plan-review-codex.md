# Second adversarial review of the Windows build plan

**Verdict: revise before implementation.** The proposed CLI and tray cannot be installed under their specified names on ordinary Windows. More seriously, Backstage could terminate an editor after handing it to the user, enroll an already-running app in a kill job, or expose another app's pixels in an agent screenshot. Resolve those ownership and privacy contracts before building the shared command layer. The public ARM64 driver also needs its own distribution decision. A successful installation in the lab cannot settle it.

**44 findings: 5 critical, 32 major, 6 minor and 1 nit.** The review covers the revised plan dated 1 December 2026. “Plan” line references point to [that revision](windows-build-plan.md). Documented evidence identifies an API contract, source location or explicit plan conflict. Inferences identify consequences of combining those facts. Windows runtime behavior needing hardware or a current agent installation is marked or described as unverified. This was a source review without live product tests.

## Findings

### 1. Critical — The CLI and daemon have the same Windows filename

**Plan** §§3.1, 4.2 and 6.2, lines 383–384, 1206–1207 and 1650. Both executables go in the same directory. On a normal Windows volume, installing one replaces or conflicts with the other. The same collision can happen in Cargo's output directory.

**Evidence — documented.** Windows preserves the spelling of a filename but normally ignores case when looking it up. [Microsoft file naming rules](https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file)

**Fix.** Keep the public console program `backstage.exe`. Name the GUI binary `backstage-tray.exe`. Change the Cargo targets, scheduled task, Run entry, shortcuts, IPC server-image check, classifier and installer inventory together. In step 2b, install both in a default NTFS directory and verify that a CLI invocation returns JSON and the tray process has a different image path.

### 2. Critical — The root job will kill an app already handed to the user

**Plan** §§2.1 and 3.3, lines 206 and 577–602. Moving the windows and dropping the registry entry leaves the process in the kill-on-close root job. Closing Backstage can then destroy an editor the user is actively using. The injected placement and mute rules also need a handover operation.

**Evidence — documented.** A process's association with a Windows job is permanent. Closing the last handle to a kill-on-close job terminates its members, including nested jobs. The Mac menu promises handover of the running instance and explicitly distinguishes apps that stay inaudible. [Microsoft job objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects) · `Sources/backstage/StatusMenu.swift:733`

**Fix.** Give each owned launch an independent kill-on-close job, with no enclosing kill-on-close job. On display handover, disarm that job's kill-on-close limit, release in-process placement, focus and audio controls as supported, restore windows and retire ownership. Acknowledge handover only after the transition succeeds. Test with an unsaved document and a child window. After `show`, kill the daemon, restart it, then quit it normally. Both windows and the unsaved edit must survive, and a newly opened window must stay on the user's display.

### 3. Critical — Shell activation can enroll the user's existing process in a kill job

**Plan** §3.3, lines 573–574 and 586–593. The proposed late assignment also covers a pre-existing handler or COM server. The alternative when assignment fails is to terminate its PID explicitly. Either route can close a user's unrelated documents. Sometimes there is no PID to enroll.

**Evidence — documented.** Shell execution can succeed through DDE without returning a process handle. Packaged activation returns the PID of the instance fulfilling the contract, with no guarantee that the call created it. [Microsoft shell execution](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-shellexecuteinfow) · [Packaged activation](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-iapplicationactivationmanager-activateapplication)

**Fix.** Reserve termination rights for a process tree whose creation Backstage owns. Route known shared or brokered targets to an available isolated desktop before activation. In explicit display mode refuse targets whose independent instance cannot be guaranteed. Treat an unexpected forward or missing handle as an unsuccessful managed launch. Never adopt, mute or kill the receiver by name or by a newly observed HWND. Test an already-open browser/editor with unsaved work, a forwarded document and two concurrent agent launches.

### 4. Critical — A rectangle mask can disclose another app's pixels

**Plan** §§2.2, 3.4 and 9.1, lines 220–224, 668–691 and 2295. A monitor frame already contains the composed desktop. An allowed window's rectangle can contain a foreign popup, pixels visible through transparency, or a different window that moved between enumeration and capture. The overlap fallback only mentions another agent. Clone mode and recycled output names also invalidate the promise that the captured source belongs solely to Backstage.

**Evidence — documented mechanism, inferred disclosure.** DXGI supplies the desktop image for an output. The Mac explicitly filters by owned windows, and its two-agent test checks the absence of foreign pixels. [Desktop Duplication](https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/desktop-dup-api) · `Sources/backstage/main.swift:264` · `tests/multi.sh:131`

**Fix.** Produce agent images from positively identified target-window surfaces composited over a neutral background. Use per-window WGC where S4 proves it, bounded per-window rendering where faithful, or return a capture-unavailable error. Reserve whole-output capture for uses that actually permit the whole output. Invalidate on topology/session change and reject a cloned, primary, ambiguous or stale source. Test both backends with a moving foreign sentinel, translucent windows, owned popups, and a straying user window. No sentinel pixel may occur in any agent PNG or JPEG.

### 5. Critical — A working attested catalog is treated as approval for a public release

**Plan** G0/G2/G4, §6.1 and R1–R4, especially lines 1421–1434, 1483–1491, 1548–1556, 1611 and 2415–2418. The plan conflates four decisions: what the dashboard will sign, what stages, what starts, and which distribution Microsoft supports. A third-party package failing on one VM also cannot establish that every ARM64 IDD requires HLK for technical reasons.

**Evidence — documented policy, unverified product result.** Microsoft describes attestation as “For testing purposes only”, distinguishes it from certification, and explicitly restricts retail Windows Update publication. Its public-release PnP guidance specifies WHQL for architectures other than x86/amd64. Its x64 user-mode signing guidance allows a third-party publisher route subject to policy and trust. None establishes permission for Backstage's proposed public ARM64 sideload. Bare `pnputil /add-driver` stages the package. [Signing options](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/driver-signing-offerings) · [PnP signing requirements](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/pnp-device-installation-signing-requirements--windows-vista-and-later-) · [PnPUtil](https://learn.microsoft.com/en-us/windows-hardware/drivers/devtest/pnputil-command-syntax)

**Fix.** Make S0 a staging observation with known package provenance and an inconclusive outcome. For each architecture record the submitted target, returned catalog and covered files, matching devnode, running UMDF device, working monitor, security settings and SetupAPI log. Require WHCP/HLK for public ARM64 display mode unless the user obtains written Microsoft confirmation covering this product and channel. Qualify the x64 UMDF publisher-signed route separately on a clean client. Keep testing, public distribution and Windows Update as separate gate decisions. Retain the lab cost and the user's submission role.

### 6. Major — Skill installation silently grants broad unsandboxed execution

**Plan** §§2.3, 7.2 and 9.6, lines 254–255, 1933–1964 and 2387–2391. Installing a skill without hooks installs an allow rule for every Backstage subcommand. That includes arbitrary executable launch, caller-chosen environments, GUI control and file outputs. The updater can recreate it. A notice and an opt-out change the default trust granted by a skill installation.

**Evidence — documented.** The Codex rule allows a matching command to run outside the sandbox without prompting. Mac skill-only installation promises skills only. [Codex rules](https://learn.chatgpt.com/docs/agent-configuration/rules) · `Sources/backstage/Agents.swift:746`

**Fix.** Default to skill-only or skill-plus-hook as requested. Give broad host execution its own explicit user opt-in, independent of hook trust. Do not install or restore that rule on unattended refresh. Use the installed executable's verified absolute path if supported by the current rule engine. Record the actual result for each current sandbox and admin policy, including a policy that forbids elevation. “An approval is required or policy denies access” is a valid result.

### 7. Major — G3 requires an impossible packaged launch and does not measure the actual promise

**Plan** §§3.3, 5 and 8.2, lines 573–574, 1468, 1504, 1514–1520 and 2192–2194. Tier 3 admits a visible first window. G3 forbids it in display mode, including on Home where the child session may be unavailable. For tier 2 the pass limit can simply be the worst value measured by S14. Its proposed remedy of hiding a window “on creation” has no implementation in the asynchronous observer.

**Evidence — documented.** Packaged activation has no initial position or visibility control. Win32 windows can be created visible, and a show event reports an event that has already occurred. [Activation API](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-iapplicationactivationmanager-activateapplication) · [Windows window visibility](https://learn.microsoft.com/en-us/windows/win32/winmsg/window-features) · plan:1468

**Fix.** Give S14 a predeclared limit and report the maximum and failures separately. Gate a strict launch on zero user-screen frames and successful containment. For unsupported launch paths, pass by refusing *before* activation or selecting a verified invisible backend. Any visible-launch option requires a separate product decision and an explicit contract. Run the packaged fixture through forced display on Home and automatic on Pro. Test a visible-at-creation splash, a helper window and a child that shows immediately.

### 8. Major — The fallback decision can require starting the app twice

**Plan** §§3.4 and 3.6.3, lines 744–753 and 1028–1050. The routing probe classifies an app by its live HWND/UIA tree, then promises to start that app in another Windows session. The first instance may already have opened a document, taken a profile lock or performed a side effect. An app can also support UIA buttons while requiring real pointer input for its canvas.

**Evidence — inferred from the specified order.** The plan makes mode immutable at launch (line 986). The HWND-based probe requires a live instance (line 745).

**Fix.** Resolve overrides, required flags, package metadata, verified app-specific capability records and backend availability before spawning. Return actual per-operation capabilities discovered afterwards. An unsupported operation should leave the running app in place and return its reason. Require an explicit relaunch request to discard state. Test an app which increments a counter on startup and an app mixing native controls with a custom canvas. One launch must increment the counter exactly once.

### 9. Major — The keyboard watchdog bypasses the guard branch it claims to test

**Plan** §§3.3, 7.5 and 8.2, lines 650–653, 1508, 2113–2120 and 2176–2188. The synthetic keystroke source uses `SendInput`, while the production guard lets injected keys pass. Neither passing nor failing this suite determines how a user's keystrokes behave. Accessibility tools can also produce injected input on a user's behalf. Replaying held keys into a newly selected foreground window can deliver text to the wrong person or document.

**Evidence — documented flag, inferred test gap.** A low-level hook can tell that a key was injected. The flag does not identify its author. `SendInput` inserts events into the system input stream. [Low-level key event flags](https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-kbdllhookstruct/) · [SendInput](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput)

**Fix.** Exercise the same decision routine in deterministic tests, then validate the production hook with physical keyboard input or an external HID test source. Account separately for accessibility input and Backstage's own replay. Bind replay to the original sink, session, input desktop and foreground identity. If any changes, stop replay and surface an interrupted-input result. Test modifiers, focus changes by the user, sink exit, lock and UAC. Count missing, duplicated and misdelivered events.

### 10. Major — Silent upgrades cannot inspect other users through the normal daemon pipe

**Plan** §§3.5, 6.4 and 6.5, lines 798–814, 1745–1759 and 1774–1784. Setup must ask *every* daemon whether it is idle, but each endpoint authenticates only its own user. An elevated installer running as another administrator or SYSTEM fails that check. An idle reply can also become stale before files are replaced. A helper process in an isolated session can still hold a binary open.

**Evidence — documented plan conflict.** The security test at line 2321 requires other users to be refused. Random pipe names live in per-home files. The update gate depends on the opposite at line 1746.

**Fix.** Add a machine-wide maintenance interlock for the installed version. Cover all homes and parent/child sessions. Once maintenance begins, prevent new launches and daemon startup. Ask only same-user daemons to drain. If any other user or unknown holder is active, return “in use” before modifying anything and identify the session requiring action. Test SYSTEM deployment, over-the-shoulder elevation, two users, a custom home, and a launch racing an upgrade. Apply the same preflight before any per-user uninstall mutation.

### 11. Major — The proposed hook can allow the exact command it means to deny

**Plan** §§7.2, 7.4 and 9.6, particularly lines 1885–1893, 1920 and 2098. Grok Build's terminal accepts a Claude-style registration envelope but has its own event fields and decision. Claude Code and Codex also require the nested event name missing from the example.

**Evidence — documented.** The Grok terminal supplies `hookEventName`, `sessionId`, `toolName` and `toolInput`. Its `Bash` matcher maps to the native tool. The desktop has a different event and reply. A malformed desktop permission reply blocks, while a crash or timeout allows by default. [Grok terminal contract](https://docs.grok.com/build/features/hooks) · [Grok desktop contract](https://docs.grok.com/build/agents-window/hooks) · [Claude hooks](https://code.claude.com/docs/en/hooks) · [Codex hooks](https://learn.chatgpt.com/docs/hooks)

**Fix.** Install one Grok integration with two adapters. Write the terminal registration in `.grok/hooks/backstage.json`, match `Bash`, read `toolInput.command` and return `{"decision":"deny","reason":"…"}`. In `.cursor/hooks.json`, use `beforeShellExecution` and `{"permission":"deny","user_message":"…","agent_message":"…"}`. For Claude and Codex emit `{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"…"}}`. Remove the Grok 1.0 matcher and shell guesses. After S11 passes, include detected Grok surfaces in no-flag installs, as `Sources/backstage/Agents.swift:679` does. Have S11 verify an actual allowed and denied launch, imported hooks, duplicate loading, missing executable and malformed reply in each current host. Test OpenCode's permission plugin through its own native host as well.

### 12. Major — UIAccess is an unsuitable release dependency

**Plan** §§3.1, 3.3, S3/S6 and step 6i, especially lines 390, 650–652, 1446, 1452 and 1570. The proposed signed helper is the fallback for an elevated foreground app. Installing in Program Files and signing do not establish that an agent automation utility qualifies, or that a standard user's helper can control an elevated app.

**Evidence — documented guidance, unverified guard behavior.** Microsoft reserves UIAccess for assistive technology, discourages other applications from using it and distinguishes the integrity level available to a standard user from the administrator case. A UIAccess manifest does not grant elevation. [Microsoft UI Automation security](https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-securityoverview)

**Fix.** Remove UIAccess as a required shipping remedy. Make G1 decide whether the normal medium-integrity guard meets the promised behavior for a standard account and a split-token administrator. If it cannot, suspend the affected display operations or refuse them and explain the available isolated setting. Test elevated foreground, ordinary desktop, lock and secure desktop independently. Keep a user-approved accessibility-specific design outside this gate unless the publisher establishes eligibility.

### 13. Major — The stage helper cannot discover its parent as specified

**Plan** §§3.1, 3.6.1–2 and 6.5, lines 919–931, 946–961 and 1799–1802. The Run entry says to query the child session “of its parent”. The ordinary tray may start twice and share the same home. A stage launched in another product's child could attach to the wrong daemon. Logging off that session or disabling the machine setting can affect unrelated work.

**Evidence — documented.** `WTSGetChildSessionId` takes an output pointer and queries the calling session's child. It has no parent-session input. A child runs startup programs. Microsoft's API describes one active connected child per machine. Products using the API need not be in the plan's list. [WTSGetChildSessionId](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsgetchildsessionid) · [Child sessions](https://learn.microsoft.com/en-us/windows/win32/termserv/child-sessions) · [Power Automate PiP](https://learn.microsoft.com/en-us/power-automate/desktop-flows/run-desktop-flows-pip)

**Fix.** Have the parent query its child ID after its own connection succeeds. Bind that ID, the parent session, authenticated stage image and a one-use launch token in the stage handshake. A child Run entry without a matching pending connection exits. Suppress normal tray startup there. Disconnect only connections Backstage owns. Before logoff account for unmanaged work in that child. Leave the machine setting enabled if another consumer cannot be ruled out. Test a foreign PiP already running, parent disconnect/reconnect, two homes, child startup at login and a viewer crash.

### 14. Major — The isolated backend can capture unrelated audio and accept competing input

**Plan** §§2.1–2, 3.6.2 and 9.1, lines 184–185, 230–232, 963–980 and 2298. The matrix promises session-endpoint measurement and unconditional inaudibility. The architecture redirects playback to the viewer and measures a process tree. Session audio includes other agents and startup applications. The viewer's foreground notification also races stage actions such as `press`, `set` and `menu`.

**Evidence — documented mechanism, unverified result on a child session.** RDP specifies client playback, remote playback and suppression as different modes. `RedirectionWarningDialogVersion` chooses a dialog version, with no documented “suppress consent” value. A child's real input goes to its foreground. [RDP audio modes](https://learn.microsoft.com/en-us/windows/win32/termserv/imsrdpclientsecuredsettings-autoredirectionmode) · [RDP extended settings](https://learn.microsoft.com/en-us/windows/win32/termserv/imsrdpextendedsettings-property) · [SendInput](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput)

**Fix.** Use app-tree capture only. Establish silence before connecting or starting any app, disable microphone and other unused redirections, and grant `--inaudible` only for a route measured to be silent. If Windows requires consent or a visible viewer, mark unattended fallback unavailable until the user explicitly opens it. Serialize viewer handover with *all* mutating operations. Recheck the child foreground target immediately before delivery. S10 should run distinct tones in two agent apps and one startup app, plus user clicks during automation. Require target-only WAVs, zero parent output and no input delivered to another app.

### 15. Major — Development and release gates contain unreachable branches

**Plan** G0–G4 and phase 4, lines 78–84, 1429–1434, 1454–1462, 1483–1496, 1533–1538 and 1671–1672. G2 requires an approved account and returned attestation even to decide “account refused”. The installer skips a valid x64 publisher-signed package under the very stopgap G2 proposes. G1 has no executable path for several capture/foreground failures. An always-visible viewer is counted as a possible invisible fallback.

**Evidence — documented plan conflict.** G2's entry condition and refusal row are adjacent at lines 1483–1489. Phase 2 explicitly uses a test-signed driver. S10a describes a visibility failure, and §1 promises hidden operation.

**Fix.** Separate the test-driver development gate from public distribution. Close either on a recorded pass, failure, or unavailable prerequisite. Use a per-architecture release table with separate cells for qualified display and qualified invisible child mode. Ship only cells with a passing functional and distribution gate. A refused account can leave isolated development open. Make the installer consume the approved package for the actual cell. Keep the mode setting visible with an unavailable reason. Explicitly map S4/S6/S10 failures to restricted capabilities, refusal or no release.

### 16. Major — Several phase acceptance tests still precede their instruments

**Plan** §5.2, lines 1399–1401, 1468–1481, 1503–1512 and 1526–1529. The additions to phase 0 help, but 2d requires managed apps before 2e. S14 and 2f need the hostile/child fixtures and pixel watchdog from 2m. The screenshot click test in 2g needs 2i. The keystroke test in 2i needs 2m. The 3c hotkey test needs the phase 6 user-send feature. An isolated-only branch still depends on display implementation through 3b.

**Evidence — documented.** The deliverables and dependencies are explicit in those rows. S7 also requests retail security settings that the test-signing snapshot deliberately disables.

**Fix.** Put the minimal visible-at-creation, packaged, child-window and key-sink fixtures, plus independent pixel and input recording, before the first spike using each. Put launch before the app-survival part of 2d. Move click/DPI acceptance after 2i, hotkey acceptance after 6b, and connect 3a to S10b for its measured startup criterion. Split backend-neutral tests from display-specific implementation so isolated-only can proceed. Give S7 its own clean retail environment and runnable signed fixtures. Require a producer for every acceptance input in the dependency table.

### 17. Major — The ARM64 qualification matrix assumes media or hardware it may never acquire

**Plan** §§1, 5.1–2, 8.4 and 11, especially lines 1345, 1396, 1430–1434, 1548–1555 and 2469. The alternate VM image is optional at setup but the later gate relies on testing both release families. A UTM-only failure is enough to declare ARM64 child sessions unavailable. A minimum INF build does not enforce an exact client release, and some preview builds share a retail base number.

**Evidence — documented release families, unverified ARM64 runtime.** Microsoft lists 26H2 as build 26300 and 26H1 as 28000 for selected new devices. INF target decorations specify a minimum. Power Automate's Home exclusion and admin requirement are evidence about that product. The raw child API gives no native ARM64/Home qualification. [Windows release information](https://learn.microsoft.com/en-us/windows/release-health/windows11-release-information) · [INF model matching](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/inf-manufacturer-section) · [PiP requirements](https://learn.microsoft.com/en-us/power-automate/desktop-flows/run-desktop-flows-pip)

**Fix.** In U8 specify access to a shipping 26H1 Snapdragon X2 client if a representative image is unavailable, plus a 26H2 ARM64 client for hardware-dependent claims. Test factory Home before any Pro upgrade, then Pro with ordinary and administrative accounts. Record OS, edition, native control availability, render adapter and enable/connect results. A VM failure is inconclusive until reproduced on the target hardware. Use one support predicate for installer, CLI and doctor covering workstation type, native architecture and qualified build families at current servicing revisions. Mark untested hardware cells unqualified.

### 18. Major — The IddCx frame loop omits its completion contract

**Plan** §§3.2 and 9.2, lines 451–454 and 2309. “Discards the frames” leaves out an operation needed even by a driver that never copies pixels. A wedged swap chain would invalidate later capture and placement results.

**Evidence — documented.** IddCx requires the driver to report the current frame processed before getting another. The sample manages the device, pending-frame event, completion and swap-chain teardown. [IddCxSwapChainFinishedProcessingFrame](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/iddcx/nf-iddcx-iddcxswapchainfinishedprocessingframe) · [Microsoft sample driver](https://github.com/microsoft/Windows-driver-samples/blob/main/video/IndirectDisplay/IddSampleDriver/Driver.cpp)

**Fix.** Specify per-monitor swap-chain ownership, the render adapter supplied by IddCx, acquire/release and finish-processing calls, event-driven waits and cancellation on unassign or device loss. Pass S1 with a changing per-slot counter over multiple frames, simultaneous monitors, repeated assign/unassign and graphics-device recovery. Seeing a monitor in Settings proves enumeration only.

### 19. Major — Display restoration can overwrite a user's newer layout

**Plan** §§3.2, 6.2 and 6.5, lines 492–514, 525–555, 1687–1688 and 1788–1792. An active display path can remain present while its panel powers down. Reasserting a saved topology can reverse a deliberate Win+P change, a dock rearrangement or a change made from another Backstage home. A cloned target shares a source with another display until cloning is removed.

**Evidence — documented mechanism, inferred failure.** Windows exposes separate power notifications and topology APIs. Applying a supplied configuration can change the active topology and persist it. [Power setting GUIDs](https://learn.microsoft.com/en-us/windows/win32/power/power-setting-guids) · [SetDisplayConfig](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setdisplayconfig)

**Fix.** Track display power as well as active paths. Invalidate input and frames on a transition. Obtain a fresh topology, identify Backstage's specific adapter/target, and validate that only its paths would change before applying. Suspend when the user chooses cloning or a safe extension cannot be formed. Restore only still-owned changes against the current layout. Test two homes, Win+P, a powered-down but enumerated panel, a disconnected dock and a user's rearrangement between install and uninstall.

### 20. Major — The capture spike misstates the duplication limit and has an unbounded last resort

**Plan** §§3.4 and 8.2, lines 670–691 and 2176–2194. Four is the default number of simultaneous *applications* using duplication in a session. A single process can duplicate each output once. This changes whether eight slots, multiple homes and a watchdog can coexist. The proposed `PrintWindow` fallback can hang the daemon on the target app. A black picture alone cannot establish failure.

**Evidence — documented.** The duplicating D3D device must belong to the output's adapter. Access, session disconnect and duplication contention have distinct errors. `PrintWindow` is synchronous and depends on the target. WGC borderless access has a capability and consent contract. UAC policy controls whether the secure desktop is used. [DuplicateOutput](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgioutput1-duplicateoutput) · [PrintWindow](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-printwindow) · [WGC border control](https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.graphicscapturesession.isborderrequired) · [UAC settings](https://learn.microsoft.com/en-us/windows/security/application-security/application-control/user-account-control/settings-and-configuration)

**Fix.** Use one duplicator per eligible output per capture process. Resolve adapter/output identity again on loss. Distinguish timeout on a static frame, contention, protected content, session switch and permanent failure. Bound per-window rendering in a disposable worker. Never substitute a physical output or stale pre-lock image. Test all eight slots in one daemon, competing capture applications, an intentionally black window, a hung app, protected content, hybrid graphics and both UAC policies. Test WGC consent on a fresh standard-user account before promising prompt-free capture.

### 21. Major — Input can report success after doing nothing or doing the wrong operation

**Plan** §§2.2 and 3.4, lines 235–245 and 716–748. Posting a message only queues it. Invoking a control cannot stand in for a right click, double click, drag or raw click. Reading a field and appending text loses its selection and caret. Retrying an action through another rung can submit a form twice. Wheel messages take screen coordinates, and horizontal scrolling needs its own message.

**Evidence — documented.** Microsoft distinguishes queueing from processing. XAML controls may ignore posted messages. The two wheel axes have documented direction, delta units and coordinate conventions. The Mac API explicitly supports raw clicks and insertion at the focused element. [PostMessageW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-postmessagew) · [WM_MOUSEHWHEEL](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-mousehwheel) · [Windows App Development CLI UI automation](https://learn.microsoft.com/en-us/windows/apps/dev-tools/winapp-cli/ui-automation) · `Sources/backstage/main.swift:109`

**Fix.** Define permitted implementations per requested gesture. Keep `set` as whole-value replacement. For `type`, require an insertion-capable target or report unsupported. Do not read back a password to synthesize typing. Expose “queued, unconfirmed” separately from confirmed effect and never retry an ambiguous non-idempotent action automatically. Map horizontal/vertical wheel coordinates, units and signs separately. Test a selected substring, a password control, a counted submit, a context menu and a horizontal scroll at negative desktop coordinates.

### 22. Major — Audio ownership and crash recovery use the wrong lifetime

**Plan** §3.4, 2j, 6.5 and R12, lines 755–768, 1509 and 1784–1788. Subscribing to new sessions misses an already-playing app the user sends. A session can span processes. Endpoint, PID, start time and session *instance* identify a historical instance that may be gone when persistent mixer state needs repair. Blind replay also overwrites later user changes.

**Evidence — documented.** Microsoft requires an MTA and initialization via the session enumerator for notifications. A session can report `AUDCLNT_S_NO_SINGLE_PROCESS`. The logical session identifier differs from the instance identifier. [Session registration](https://learn.microsoft.com/en-us/windows/win32/api/audiopolicy/nf-audiopolicy-iaudiosessionmanager2-registersessionnotification) · [GetProcessId](https://learn.microsoft.com/en-us/windows/win32/api/audiopolicy/nf-audiopolicy-iaudiosessioncontrol2-getprocessid) · [GetSessionIdentifier](https://learn.microsoft.com/en-us/windows/win32/api/audiopolicy/nf-audiopolicy-iaudiosessioncontrol2-getsessionidentifier)

**Fix.** Register and enumerate existing sessions on each relevant endpoint, reconcile notifications and endpoint changes, then verify exclusive ownership before muting. Journal the logical and instance identities, original value, value written and change context. Restore only a change Backstage still owns. Define what happens if the old instance is gone and precise restoration is impossible. Test an already-playing adopted app, two copies sharing a mixer session, manual volume changes, endpoint switching, crash and next launch.

### 23. Major — The silence gate cannot detect several real speaker leaks

**Plan** §§2.1, 3.4, S9, 2j and 6e. The non-hooked route admits a startup leak. The measuring route deliberately outputs attenuated samples. Step 2j accepts silence on one loopback meter. None of that establishes the speaker or system-wide `--inaudible` guarantee for arbitrary app/output combinations.

**Evidence — documented limitation, unverified measurement.** Session-volume controls apply to shared-mode streams. Exclusive-mode streams have a different control path. A meter observing one output cannot establish what a second output played. The plan's S9 first-sound bound and 2j's inaudibility requirement differ. [Microsoft exclusive-mode streams](https://learn.microsoft.com/en-us/windows/win32/coreaudio/exclusive-mode-streams) · plan:765–788, 1470, 1509

**Fix.** Define distinct results for digital silence, measured attenuation and unsupported streams. Gate strict silence before launch, or refuse when no qualified route exists. Test a tone in the first render buffer, exclusive/shared output, HDMI/USB and default-device changes, another instance playing normally, and a concurrent recording. Include independent physical-output observation where an OS loopback cannot witness the signal. Keep the −100 dB route opt-in as attenuated measurement and test actual level and restored volume.

### 24. Major — The updater authenticates different bytes from the ones the plan names

**Plan** §§4.1, 6.1, 6.4 and 9.7, lines 1133–1138, 1540, 1613 and 2402–2406. The claimed EdDSA-signed feed entry and the test that any changed entry is refused do not follow from signing the downloaded installer. Feed metadata can also supply installer arguments that conflict with the local busy/force-close decision.

**Evidence — documented.** WinSparkle verifies the downloaded update file. The RSS enclosure can supply `sparkle:installerArguments`. The upstream documentation explicitly describes architecture selection by WinSparkle DLL as well. [Signing an installer](https://winsparkle.org/guides/getting-started/) · [WinSparkle appcast fields](https://winsparkle.org/guides/publishing-updates/)

**Fix.** Sign the final Authenticode-signed installer bytes on the release Mac. Validate the expected publisher, architecture and monotonic embedded version locally. Use fixed approved arguments and local affirmative consent for destructive closure. If stock WinSparkle cannot enforce the arguments and §9.7 needs authenticated metadata, verify a separately signed manifest before invoking the installer. Split the tests into altered binary, altered metadata, changed options, wrong architecture and replay of an older valid installer.

### 25. Major — Unifying release tags strands existing Windows updaters

**Plan** §4.1 and §6.4, lines 1123–1132 and 1731–1735. Existing Windows installs keep polling the fixed `win-feed` asset. Once publishing switches to the merged appcast on another tag, those copies stop seeing updates. GitHub immutable releases would also prevent replacing that asset.

**Evidence — documented URL contract, inferred client outcome.** The two literal URLs in §4.1 differ. Published release immutability can lock assets. The Mac feed address is embedded by `Tools/make-app.sh:40`. [GitHub release management](https://docs.github.com/en/repositories/releasing-projects-on-github/managing-releases-in-a-repository)

**Fix.** Choose one permanent Windows feed endpoint before the first beta, on a host that supports atomic replacement. Keep publishing the current Windows entries there across all tag policies. Upload immutable installers first, validate their URLs and signatures, then publish the feed. Preserve the Mac latest-release rule. Gate the separate-to-unified tag transition with installed first-release Windows clients of both architectures and a Mac client.

### 26. Major — Inno cannot guarantee the expected user identity or early exit code

**Plan** §§6.2–6.5, lines 1691–1704, 1745–1751 and 1774–1784. `runasoriginaluser` is a Setup [Run] facility. Setup already started as administrator or SYSTEM has no original unelevated user to recover. The proposed fallback scheduled task is itself created on first run. The custom code 20 is also specified for an early abort.

**Evidence — documented.** Inno documents the elevation limitation and flag scope. `GetCustomSetupExitCode` is evaluated after successful completion. A nonempty `PrepareToInstall` result normally exits with 7. WinGet supports an `InstallerReturnCode`/ `ReturnResponse` mapping. [Inno Run flags](https://jrsoftware.org/inno-setup/documentation/topic_runsection.htm) · [Inno events](https://jrsoftware.org/inno-setup/documentation/topic_scriptevents.htm) · [Setup exit codes](https://jrsoftware.org/inno-setup/documentation/topic_setupexitcodes.htm) · [WinGet installer schema](https://github.com/microsoft/winget-cli/blob/master/schemas/JSON/manifests/v1.12.0/manifest.installer.1.12.0.json)

**Fix.** Defer per-profile setup to the first normal interactive launch if no suitable token exists. Use a signed unelevated per-user cleanup entry point before machine removal. Define SYSTEM install/uninstall explicitly. If distinct 20/21 busy results are required, return them from a tested launcher before starting Inno, and declare the appropriate installer type and switches to WinGet. Disable automatic Restart Manager closure during preflight. Test silent success, early busy refusal, right-click elevation, SYSTEM and alternate admin credentials. Assert the exit code and the SID whose profile actually changed.

### 27. Major — Repair and upgrade can duplicate the device or re-enable a declined feature

**Plan** §§6.2–6.5, lines 1671–1690 and 1752–1766. The installer creates a root node each time and compares staged package versions. A staged package can be current while the live device is absent, failed or still bound to an older package. Update defaults can re-enable a driver or child sessions the user declined.

**Evidence — documented mechanism, inferred failure.** Microsoft's DevCon guidance explicitly says each `install` invocation creates a root device and directs subsequent calls to update the existing one. [Installing a driver package](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/using-the-devcon-tool-to-install-a-driver-package) · plan:1671–1690, 1761–1766

**Fix.** Persist component choices and the original child-session setting in machine-owned state before modification. Locate the owned devnode by stable instance identity, create only if absent, and verify its bound driver, service status and working monitor. Keep the last working package until the new binding passes or pending reboot completes. Test repair twice, a missing node with a staged package, interrupted upgrade, pending reboot, and an update retaining each declined component.

### 28. Major — “Dev build” is inferred from properties that also match unrelated software

**Plan** §§3.3 and 9.4, lines 572, 604–620 and 2341–2355. Unsigned software or executables under a checkout can be third-party tools. A child executable can have an entirely different owner and provenance. These rules conflict with the promise to instrument only the agent's own builds. A signature-based exclusion alone also misses unsigned third-party software.

**Evidence — inferred from the written predicate.** Copying a vendor dependency into a checkout changes its location, not its origin. The stated security boundary in §9.4 is narrower than the implementation in §3.3.

**Fix.** Require a positively identified, opt-in build target under an approved workspace and a Backstage-owned launch. Evaluate each eligible child separately. Default unknown binaries, shared brokers, adopted apps and third-party dependencies to an uninstrumented supported route or refusal. Include the selected reason in `launch`. Test an unsigned downloaded utility, a signed dependency in a checkout and a heterogeneous child tree. Keep the global off switch authoritative.

### 29. Major — An Arm64X forwarder is confused with an initialized implementation

**Plan** §§3.3, 4.5, S7 and 6a, lines 625–638, 1476–1481 and 1562. A pure forwarder contains no implementation code. Observing it loaded does not prove the required target implementation initialized before window creation. The plan also asks for native ARM64EC cases on an x64 PC without identifying a supported runtime or Detours revision with that target.

**Evidence — documented ABI, unverified product behavior.** Microsoft distinguishes Arm64X forwarders from hybrid implementation binaries, and ARM64EC from native ARM64. The released Detours 4.0.1 build rules differ from the current source tree. [Building Arm64X binaries](https://learn.microsoft.com/en-us/windows/arm/arm64x-build) · [ARM64EC interoperability](https://learn.microsoft.com/en-us/windows/arm/arm64ec) · [Detours release makefile](https://github.com/microsoft/Detours/blob/v4.0.1/src/Makefile) · [Current makefile](https://github.com/microsoft/Detours/blob/main/src/Makefile)

**Fix.** Prefer selecting a supported implementation by the actual app ABI. If retaining a forwarder, require a positive initialization acknowledgment from the implementation in the controlled fixture. Pin the reviewed dependency revision and its license. Publish a host × target matrix, with x86/x64 on x64 and native, emulated and EC cases on compatible ARM64 hardware. A load-only result or unsupported combination cannot satisfy S7.

### 30. Major — The pipe design lacks single-daemon ownership and a stage data contract

**Plan** §§3.5–3.6 and appendices A.2–3, lines 798–832, 958–962 and 2631–2714. Two cold-start clients can each create a valid pipe with a different random name and race to publish the same home file. The appendix specifies CLI stdout frames but leaves the stage's backend calls, large media responses and ownership of a launch after disconnect unspecified.

**Evidence — inferred from the interfaces.** First-instance protection applies to one pipe name. A UHD raw frame occupies about 32 MiB and a 15-second, stereo 48 kHz float WAV about 5.5 MiB. The 1 MiB frame cap is reasonable, but the stage needs a specified way to split, cancel and reassemble these results. The CLI schema has no operation identifier for a launch whose reply was lost. Plan:2633–2667, 2691–2714.

**Fix.** Serialize daemon election for the canonical home and logon session, publish the authenticated endpoint atomically and reconcile a stale owner. Define stage request IDs, app identity, bounded media chunks or access-controlled handles, cancellation and a final commit/abort response. Specify when a disconnected launch is kept, reaped or queryable by the same request ID. Give protocol-mismatch recovery an independent entry point, such as the running tray's Quit command. The recommended `stop --all` would traverse the same rejected protocol. Test parallel first launch, daemon death during publication, client disconnect immediately after process creation and a cancelled large media response.

### 31. Major — The screen watchdog cannot attribute a changed rectangle to an app

**Plan** §8.2, lines 2173–2194. Counting all dirty rectangles outside the marker counts a clock tick, another window or the taskbar as a leak. Conversely, a captured desktop update can coalesce several presented frames. One capture stream on “the user's monitor” also misses a flash on a second physical display. A clean log cannot establish the stated zero-frame result.

**Evidence — documented.** DXGI reports changed and moved regions. Regions can be coalesced. They carry no originating HWND or PID. The plan already distinguishes physical monitor blanking from desktop composition. [Desktop Duplication API](https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/desktop-dup-api) · plan:2178–2179, 2270–2282

**Fix.** Paint identifiable patterns in every fixture surface, including its splash, popup and child. Observe all active user outputs and correlate pixel detections with foreground and window events. Record lost/coalesced frames and unavailable intervals as inconclusive. Validate the detector with a deliberate one-frame fixture flash and with unrelated desktop animation. Use independent display observation for physical blanking. State the detection coverage alongside each pass.

### 32. Major — The plan assigns driver approval to the coding agent

**Plan** §§1 and 5.1–2, lines 70, 1317–1329, 1340–1352 and 1405–1419. S0 explicitly has Claude click a UAC prompt. Administrative SSH is proposed for unattended privileged work. Neither a VM nor possession of an admin session transfers the user's reserved responsibility for approving driver installs.

**Evidence — documented requirement and plan text.** The request assigns approval to the user. U1–U12 already distinguish user purchases, identity verification, enrollment and signing submissions from Claude's preparation. The driver approval is missing from that list.

**Fix.** Add a user action for approving installation, replacement and repair of the named driver on the specified VM or PC. Claude prepares the exact package/version, target and rollback, waits for approval, then performs the approved operations and checks their result. The user handles any Windows consent or credential prompt. Record any user-approved unattended test procedure and its narrow scope. Replace the S0 prompt-click criterion with observation of the result. Leave purchases, organization verification, Microsoft enrollment and submissions with the user.

### 33. Major — The proposed EDID manufacturer ID cannot be registered

**Plan** §§3.2 and 11, lines 451–463 and 2477–2483. The “register or pick an unassigned three-letter ID” response to the first review cannot produce a valid new public monitor identity. Copying the Microsoft sample also gives the monitor a fresh container GUID on arrival, undermining the plan's stable identity.

**Evidence — documented.** UEFI stopped issuing three-letter PnP IDs. Its EDID instructions require a publisher without an existing ID to use the reserved `CID` with an IEEE CID or OUI in the appropriate product-identification block. IEEE lists $910 for public CID registration. The sample creates the container ID dynamically. [UEFI registry](https://uefi.org/PNP_ACPI_Registry) · [IEEE fee](https://standards-support.ieee.org/hc/en-us/articles/43725656163604-Company-ID-CID-Price) · [Microsoft sample](https://github.com/microsoft/Windows-driver-samples/blob/main/video/IndirectDisplay/IddSampleDriver/Driver.cpp)

**Fix.** Use an existing ID lawfully assigned to the publishing organization, or have the user obtain a CID and encode the specified data block. Persist distinct per-slot serial, connector and container identities. Check all eight across restart, adapter reset, reinstall and docking. Add the conditional $910 user purchase to §11. On the plan's own subtotal this makes the one-off range about $2,810–4,810 when required, before hardware qualification or certification contingencies.

### 34. Major — The shared skill and CLI disagree about what a full screenshot may show

**Plan** §§2.2, 3.6.3, 4.4 and 7.5, lines 220–224, 984–990, 1248–1269 and 2113–2126. One agent can own apps on both backends. A full screenshot has no selected app and the isolated backend rejects a display number. There is no deterministic way to ask for the isolated surface in that mixed case. The Mac skill also describes cross-session pixels that the implementation filters. A viewer opening leaves the isolated app managed, even where guidance implies handover.

**Evidence — documented.** Mac refuses unqualified full capture on multiple occupied slots and returns the selected slot and PIDs. The skill's example and actual two-agent test disagree. Plan:206 explicitly leaves the isolated app managed. `Sources/backstage/main.swift:264`, `Sources/backstage/Skill.swift:83`, `tests/multi.sh:131`.

**Fix.** Add an explicit surface selector to full capture, e.g. `--mode isolated` or `--mode display --display N`. If several surfaces qualify and none is selected, return the choices without capturing. Specify `origin`, `scale`, `mode`, optional slot and actual PIDs. Make help, skill and viewer guidance agree that the human viewer can see the shared desktop while an agent screenshot contains only its session's windows. Test one agent on both backends alongside a second agent, and verify the first agent can still stop the app after opening its viewer.

### 35. Major — Auto-send relaunch and stray recovery can act on the wrong user's work

**Plan** §§2.1, 2.4 and 5.2, especially lines 204, 212, 274–283 and step 6b. The matrix says “Same” for recovery but names only monitor classification and moving an HWND. It also lacks a state-preserving rule for enabling auto-send on an already-running editor. Relaunching an arbitrary Windows app does not reconstruct multiple open documents or unsaved state from its title.

**Evidence — documented Mac behavior, inferred Windows failure.** Mac sends an already-running app as-is, tracks launches in progress and distinguishes managed helpers from stray windows. Graceful shutdown of user-sent apps has special handling. `Sources/backstage/AutoSend.swift:158`, `Sources/backstage/AutoSend.swift:240`, `Sources/backstage/StrayWindows.swift:54`, `docs/USAGE.md:304`.

**Fix.** Applying a new rule to a running process must adopt it in place. Use relaunch only on an eligible fresh launch with reconstructible target/arguments/documents, otherwise adopt in place or leave the original running. Preserve the explicit-show exemption. Specify `close-display` as extra slots only, migrating apps live and requiring `--force` for foreign reservations or occupants. On `stop --all`, request polite quit from a user-sent app and hand it back if it refuses. Scope recovery to owned slots, exclude all managed trees and pending launches across homes, revalidate PID/start time and HWND ownership immediately before moving, and preserve the automatic/manual eligibility distinction. Test a two-document unsaved editor, a concurrent launch, a helper popup, another home and an app refusing polite quit.

### 36. Major — The release can expose secrets from every CLI invocation

**Plan** §§2.1, 3.5, 9.1 and A.2, lines 180, 812–814 and 2643–2656. A status or screenshot request is required to transmit the caller's entire environment. Launch also gives arbitrary GUI apps all of the calling agent's credentials even though the reason given is DLL discovery via PATH. Forwarding caller-supplied Backstage control variables can also undermine invariants such as the trusted hook directory if overrides reach production.

**Evidence — documented design, inferred disclosure.** A.2 makes `env` mandatory on every request. The installer and security section rely on installed binaries loading from a protected directory. The Mac contract uses explicit repeatable `--env` to pass caller-selected values. Plan:180, 313, 2354. `Sources/backstage/main.swift:24`.

**Fix.** Build the launch environment from the target user's normal environment plus documented development values such as PATH and explicit `--env` overrides. Send only command-specific context on non-launch requests. Reserve internal control names case-insensitively and keep test DLL overrides out of release builds. Redact environment values from diagnostics and persisted requests. Verify with a sentinel credential that ordinary queries and an unrelated launched fixture cannot read it, then verify a deliberate `--env` reaches the target.

### 37. Major — Global shell surfaces are missing from the invisibility gate

**Plan** §§2.7, 3.3, 8.2–3 and G3. Hiding an HWND and its taskbar entry does not suppress an app notification, a notification-area icon, a shell-owned activation surface or a newly allocated visible console. The hostile fixture includes a tray icon but the gate observes windows of the launched PID. A notification drawn by the shell can pass that test.

**Evidence — documented mechanism, unverified coverage.** Windows applications can post app notifications presented by the shell and register notification-area icons. The Mac contract includes protecting the user's screen and shell. [Microsoft app notifications](https://learn.microsoft.com/en-us/windows/apps/design/shell/tiles-and-notifications/toast-notifications-overview) · [Notification area](https://learn.microsoft.com/en-us/windows/win32/shell/notification-area) · plan:2173–2179, 2211

**Fix.** Add a start-time toast, tray icon, taskbar flash, console child and notification activation to the fixture. Inspect the real shell visually and through its APIs while the fixture runs and after exit. Use invisible process creation where Backstage owns console startup. For shell surfaces that cannot be confined per app on the shared desktop, qualify the isolated backend or refuse strict display containment. Do not change the user's global notification preferences.

### 38. Minor — The matrix omits public command forms and coordinate rules

**Plan** §§2.1–2, 3.4 and step 2a, lines 193–206, 220–241, 693–706 and 1500. Several command rows omit selectors and supported argument forms. “Pixels” at 200% also conflicts with the screenshot rule that coordinates use one logical point and native image pixels require division by scale.

**Evidence — documented.** `Util.swift` accepts `--app` on logs, move and show, positional text and `--window` on wait, `--out` on audio record, and `--scale` on hover, drag and scroll. Its click parser accepts `--raw` with coordinates too. A single-window capture returns an offset. `Sources/backstage/Util.swift:129`, `:161`, `:179`, `:190`, `:249`; `Sources/backstage/main.swift:297`.

**Fix.** Add these forms to the matrix or explicitly reference a shared selector column from each affected command. Cover repeatable `--open` and `--env`, `--`, mutually exclusive selectors and flags, and output path conflicts. Use logical surface coordinates in CLI results and document `point = origin + imagePixel / scale` on both axes. Apply target-specific DPI conversion only at the Win32 boundary. Test default and single-window crops, all four pointer gestures, and a 200% hidden monitor independent of primary-monitor DPI.

### 39. Minor — The preview API takes windows, and the parity plan omits picture interaction

**Plan** §§2.4, 3.4 and 2k, lines 268–270, 690–691 and 1510. DWM does not take a monitor handle as a thumbnail source. The first-release preview is missing from its implementation step. Pointing inside the Mac preview identifies a window and shows its app name, in addition to highlighting from a menu row.

**Evidence — documented.** DWM requires top-level source and destination HWNDs. Mac implements hit-testing inside the picture and exposes names and a close action. [DwmRegisterThumbnail](https://learn.microsoft.com/en-us/windows/win32/api/dwmapi/nf-dwmapi-dwmregisterthumbnail) · `Sources/backstage/MenuPreview.swift:447`, `:463`, `:495`; `Sources/backstage/StatusMenu.swift:465`.

**Fix.** In 2k use an on-demand downsampled frame from a qualified capture path or explicitly composite eligible top-level window thumbnails. Pause while the preview is closed. Add picture hover/name, reverse row highlighting, pagination, extra-display close with app migration and keyboard/Narrator equivalents to the menu acceptance table. Test an omitted/closed source, popup, two pages and first-display close refusal.

### 40. Minor — Per-home idle defaults and monitor lease recovery are underspecified

**Plan** §§2.1, 2.5, 3.2 and A.1, lines 194–197, 301–309, 465–470 and 2620–2629. The Mac's default home keeps the status item, while custom homes auto-hide. Only its primary display normally lingers across explicit stop in the default home. The Windows driver gives every closed handle a default linger, and any competing home in the same logon session can issue a bare slot-number claim.

**Evidence — documented.** `Settings.keep` depends on the home. The Mac docs specify zero default linger for other homes and immediate removal on idle exit and for extra displays. The proposed claim contains only a slot. `Sources/backstage/Settings.swift:52`, `docs/USAGE.md:332`; plan:2605–2613.

**Fix.** State the default for each home, slot role and shutdown reason. Preserve the existing default-home stop/start behavior and explicitly label any intended change on crash. Include an opaque lease-recovery ID per owned home/slot and check size, scale and owner before claim. Define ownership checks for unplug and linger changes. Test idle vs explicit stop, multiple homes in one Windows session, extra-slot release and a competing claim during update.

### 41. Minor — Hook configuration cleanup can delete another tool's configuration

**Plan** §§6.4–5 and 7.2, lines 1768–1770, 1792–1799 and 1913–1922. Treating any command whose path ends in `backstage.exe` and whose arguments start with the hook verb as owned can remove user-authored entries. Deleting the entire Grok terminal file loses unrelated entries added since install. A bare command in a project-controlled shell also makes program resolution uncertain.

**Evidence — documented.** The Mac editor removes just its marked entry and deletes its own file only if nothing meaningful remains. Explicit `--grok` covers the terminal and an already configured desktop. `Sources/backstage/Agents.swift:539`, `:679`; `tests/agent-config.sh:26`.

**Fix.** Record the exact normalized installed entry, host and program identity per profile. Merge under a lock and replace atomically. Preserve modified and unrelated entries, including other Grok hooks, and delete an empty owned file only. Use protected absolute paths with the host's documented native command form or verified shell quoting. Gate with a custom wrapper, a mixed-content file, malformed config, simultaneous installs, and each Grok surface installed alone and together.

### 42. Minor — The classifier gives generic “headless” arguments too much authority

**Plan** §7.3, particularly line 2023. Program names such as windowed language launchers can start GUI applications. A flag printed in a build tool's help or named `--headless` has no universal Windows semantics. The broad exemptions admit visible launches while promising to prevent them.

**Evidence — inferred from the rule and fixtures.** The classifier has no evidence that an unknown executable honors its arguments. The plan's own GUI fixture set includes applications whose window behavior the project controls. Plan:2023–2035, 2196–2216.

**Fix.** Scope noninteractive exceptions to a resolved, known executable and tested invocation. Leave unknown GUI binaries under the ordinary launch rule. Treat the hook as guidance with explicit coverage and give intentional user-visible launches the documented opt-in. Add both genuine headless tooling and benign GUI fixtures that ignore conventional flags to §7.4.

### 43. Minor — Hosted driver builds select an outdated toolchain by accident

**Plan** §§4.5, 5.2 and 8.4, lines 1397 and 2226–2246. Building x64 on the Server 2022 image because a WDK happens to be present makes x64 and ARM64 use different tool generations. A Server run also cannot satisfy the release's Windows 11 client-only runtime check.

**Evidence — documented.** Microsoft pairs the current released WDK with VS 2026 and directs VS 2022 users to a different WDK. The plan identifies VS 2022 on its x64 driver runner. [Microsoft WDK download and supported toolchain](https://learn.microsoft.com/en-us/windows-hardware/drivers/download-the-wdk)

**Fix.** Provision the same current released WDK, matching SDK build and supported VS 2026 toolset for both architectures. Pin the resolved versions for a release and log them in the artifacts. Refresh together when the supported release changes. Treat Server as compile/unit-test infrastructure. Execute release conformance on the specified client builds without relaxing the product check.

### 44. Nit — The driver appendix promises a version error it cannot encode

**Plan** Appendix A.1, lines 2602–2615 and 2621–2625. Mutating request structures carry neither a size/version header nor a version-specific control number. The documented wrong-size error and “newer interface version” error cannot be distinguished from their bytes.

**Evidence — documented.** In the supplied C declarations only the response to `GET_VERSION` contains an interface version. `BSD_SLOT` contains just a number.

**Fix.** Require an exact `GET_VERSION` handshake before mutation. Return revision mismatch at the client on unequal interface versions, and invalid parameter for a malformed request in the agreed version. Alternatively add a validated size and version header. Test equal-sized unknown revisions and invalid lengths. Neither solution requires compatibility with older releases.

## Checked and found correct

- The revision contains dependencies, order and acceptance criteria without a project timeline or effort estimate. The remaining monthly or annual figures are prices. Test timeouts and release dates describe behavior and supported products. Organization verification, certificate and PC purchases, the Microsoft hardware account and attestation submission are marked as user actions. Finding 32 identifies the missing approval.
- The fallback is a real user setting in both the CLI and tray. Automatic, forced display and forced isolated modes are specified. A change applies to future launches. User-send and auto-send require an available hidden display regardless of the agent setting. Keep that distinction. Plan:140–149, 983–1027.
- Windows 11 26H2 is build 26300, generally available on 29 September 2026. The enablement package covers eligible 24H2 and 25H2 systems. Microsoft explicitly lists Snapdragon 850 support for 26H2. The separate 26H1 family, build 28000, applies to selected new devices. Supporting these two current families does not require supporting older client releases. [Windows release information](https://learn.microsoft.com/en-us/windows/release-health/windows11-release-information) · [KB5121794](https://support.microsoft.com/en-us/servicing/os/windows-11/2026/09/kb5121794-feature-update-to-windows-11-version-26h2) · [Windows lifecycle](https://learn.microsoft.com/en-us/lifecycle/products/windows-11-home-and-pro)
- One machine-wide active and connected child session, shared user-profile data, parent logoff, probable Home limitations and administrative enablement are material constraints. The revision correctly attributes the edition/admin evidence to products that ship PiP. Pro on ARM64, rendering with a hidden viewer, Credential Guard and passwordless accounts still need the proposed native tests. [Microsoft child sessions](https://learn.microsoft.com/en-us/windows/win32/termserv/child-sessions) · [Power Automate PiP](https://learn.microsoft.com/en-us/power-automate/desktop-flows/run-desktop-flows-pip)
- UMDF 2 with IddCx is a reasonable native driver model. Keeping capture out of the driver and keeping the interactive daemon at medium integrity are sound choices. Desktop Duplication on a qualified output is a reasonable experiment. Access to a secure desktop is restricted. WGC window capture, consent, HDR and adapter reset merit separate tests. [IddCx overview](https://learn.microsoft.com/en-us/windows-hardware/drivers/display/indirect-display-driver-model-overview) · [DuplicateOutput](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgioutput1-duplicateoutput)
- The revision distinguishes launch tier from input capability, recognizes that UIA TextPattern cannot insert text, keeps agent `SendInput` off the user's desktop, and labels the proposed −100 dB measurement route as attenuated. Preserve those decisions when fixing the operation and audio contracts. Plan:190, 716–747, 769–788.
- Grok Build is one agent with a terminal and a desktop app. The current paths and public `--grok` flag are right. References to the removed `--cursor` flag describe its removal. The `.cursor` directory is the current desktop integration path. Codex hook trust is a real user action. The Mac OpenCode 2 plugin already uses the permission hook and provides a current fixture to port. [Grok surface comparison](https://docs.grok.com/build/agents-window/hooks) · [Codex hook trust](https://learn.chatgpt.com/docs/hooks) · `Sources/backstage/Agents.swift:620`, `:679`, `tests/opencode-plugin-check.mjs`
- Inno Setup 7.1.1 is a released version. Its author requests a commercial license but says the purchase is optional. Native per-architecture payloads with a machine installer and a separate native helper are viable. A Microsoft dashboard EV credential and application Authenticode signing serve distinct purposes. Keep the existing cost lines and the contingent certification budget. [Inno downloads](https://jrsoftware.org/inno-setup/downloads) · [Inno licensing](https://jrsoftware.org/isorder.php) · [Microsoft driver signing](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/driver-signing-offerings)
- Keeping a Windows-only tag away from GitHub's latest-release pointer protects the Mac update URL. Keeping the private signing key on the release Mac also matches the current release tooling. WinSparkle documents both Windows platform tags and selection by DLL architecture. Findings 24 and 25 concern the signed object and the Windows client's permanent feed address. `Tools/make-app.sh:40`, `Tools/release-app.sh:32` · [WinSparkle publishing](https://winsparkle.org/guides/publishing-updates/)

## Sources

- Review baseline and historical context: [revised plan](windows-build-plan.md), [first review and its 50 findings](windows-build-plan-review.md), [feasibility study](windows-port.md), and the supplied local research note `/tmp/bs-hook/windows-research-2026-12-01.md`. The research note supplied leads. The findings cite the governing source or identify the remaining uncertainty.
- Mac product contract: [CLI and dispatch](../../Sources/backstage/main.swift), [argument validation](../../Sources/backstage/Util.swift), [tray menu](../../Sources/backstage/StatusMenu.swift), [interactive preview](../../Sources/backstage/MenuPreview.swift), [settings](../../Sources/backstage/Settings.swift), [agent installers](../../Sources/backstage/Agents.swift), [agent skill](../../Sources/backstage/Skill.swift), [usage guide](../USAGE.md), [README](../../README.md), [changelog](../../CHANGELOG.md), [release tooling](../../Tools/) and [test suites](../../tests/).
- Primary Windows implementation references include the [IddCx sample](https://github.com/microsoft/Windows-driver-samples/blob/main/video/IndirectDisplay/IddSampleDriver/Driver.cpp), [PnP release-signing requirements](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/pnp-device-installation-signing-requirements--windows-vista-and-later-), [job objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects), [UIAccess guidance](https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-securityoverview) and [child sessions](https://learn.microsoft.com/en-us/windows/win32/termserv/child-sessions). Individual findings link the specific graphics, input, audio, installer and release contracts.
- Current integration specifications: [Claude Code](https://code.claude.com/docs/en/hooks), [Codex](https://learn.chatgpt.com/docs/hooks), [Grok terminal](https://docs.grok.com/build/features/hooks), [Grok desktop](https://docs.grok.com/build/agents-window/hooks), [Inno Setup](https://jrsoftware.org/inno-setup/documentation/), [WinSparkle](https://winsparkle.org/guides/publishing-updates/) and the [WinGet installer schema](https://github.com/microsoft/winget-cli/blob/master/schemas/JSON/manifests/v1.12.0/manifest.installer.1.12.0.json).

## Summary

**44 findings: 5 critical, 32 major, 6 minor and 1 nit.** The ten highest-priority changes are:

1. Give the CLI and tray distinct filenames so both can be installed on Windows.
2. Release the app's kill-on-close policy before handing its running windows to the user.
3. Never grant termination rights over a shell or COM activation receiver without proof of ownership.
4. Build agent screenshots from owned window surfaces so foreign pixels cannot leak through a crop.
5. Qualify public driver distribution per architecture separately from staging and runtime tests.
6. Make the Codex host-execution rule a separate explicit opt-in.
7. Replace G3's impossible packaged-launch test with pre-activation refusal or proven containment.
8. Choose a backend before launch so fallback cannot open a document or run startup code twice.
9. Test the real keyboard-guard branch and prevent replay into a different foreground window.
10. Coordinate upgrades across users, homes and child sessions before replacing any binaries.
