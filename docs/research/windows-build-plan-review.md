# Review of the Windows build plan

Reviewed 1 December 2026: `docs/research/windows-build-plan.md` (2,170 lines), against
`docs/research/windows-port.md`, the research report `/tmp/bs-hook/windows-research-2026-12-01.md`,
the Mac source at 1.5.1, and primary sources on the web. Line numbers are the plan's.

## Verdict

The plan is careful about its sources and most of the facts I re-checked hold (list near the
end). It should not be executed as written, for three reasons. First, its release scheme would
break auto-update for every shipped Mac copy. Second, nothing stops the daemon from running
elevated, which turns the pipe into a way round UAC. Third, the order of work puts the things
the product's promise rests on after the gates and the public beta that are meant to prove
them: the hook DLL for agents' own builds (phase 6a), the test fixtures and screen watchdog
(step 2k), the cursor-guard spike (after G1), and handling of sleep, lid and a monitor going
away (step 6h). Gate G3 cannot pass as worded, by the plan's own description of tier 2.
Beyond those, the design has holes a Windows reviewer would expect to see closed on paper:
one job object per agent session (so `quit --force` kills the session's other apps), no way
for the hook DLL or the hidden first show to reach child processes, no DPI story, no rule for
an elevated foreground window, and a driver that trusts any interactive user. The plan also
misses three facts that change decisions: Codex documents a rule that runs a command outside
its sandbox, Windows 11 26H1 exists and is ARM64-only, and Microsoft documents that Desktop
Duplication cannot see the secure desktop. The effort total is internally consistent but the
calendar and several derived numbers are not.

**Findings by severity: 3 critical, 19 major, 20 minor, 8 nits (50 in all).**

Evidence labels are the plan's: *documented* (a primary source, the repo, or the plan's own
text says it; I read it today), *inferred* (follows from documented facts), *unverified* (from
my own knowledge of Windows or secondary sources; not checked today). Where a finding rests on
an unverified Windows behaviour, the fix is a line added to a spike, not a claim that the plan
is wrong.

---

## Critical

### 1. One releases page with `win-v…` tags breaks auto-update for every shipped Mac copy

- **Severity:** critical
- **Where:** section 4.1 lines 863–864 and 873–875; section 6.1 line 1240; section 6.4 lines
  1338–1341; section 8.4 lines 1759–1760.
- **What's wrong:** The plan wants "one releases page, one appcast" and tags `win-v0.9.0` for
  Windows releases. Shipped Mac apps fetch their feed from
  `releases/latest/download/appcast.xml`. The first Windows release that GitHub marks "latest"
  makes every Mac copy download the Windows release's `appcast.xml` (or get a 404 if it has
  none). Mac updates stop, silently. The README's download link has the same problem. The plan
  also says the feed is signed with the EdDSA key "in the release Mac's keychain" while the
  release pipeline is "tag → hosted build → signing → installer → draft release with the
  appcast": hosted CI has no access to that key, and Sparkle's `generate_appcast` rebuilds the
  feed from the DMGs in one folder, which would drop Windows items.
- **Evidence (documented):** `Tools/make-app.sh:40`:
  `<key>SUFeedURL</key><string>https://github.com/andrewfitz/backstage/releases/latest/download/appcast.xml</string>`.
  `README.md:66` links `releases/latest`. `Tools/release-app.sh:32–40` generates the feed with
  `generate_appcast --account backstage`.
- **Fix:** Replace the second bullet of 4.1 (lines 863–864) with:

  > - One issue tracker and one changelog. **Releases need care**, because shipped Mac apps
  >   read their update feed from `releases/latest/download/appcast.xml`
  >   (`Tools/make-app.sh:40`):
  >   1. Until both platforms ship from one tag, every Windows release is published with "Set
  >      as the latest release" off (`gh release create --latest=false`), so `releases/latest`
  >      always resolves to a Mac release.
  >   2. Windows builds read their own feed at a fixed URL:
  >      `https://github.com/andrewfitz/backstage/releases/download/win-feed/appcast-windows.xml`
  >      (a release named `win-feed` whose one asset is replaced on each Windows release).
  >   3. When the tags are unified, every release uploads one merged `appcast.xml` with the
  >      newest macOS item and the newest `windows-x64` and `windows-arm64` items. A release
  >      check fails if the file a tag is about to publish has no macOS item.
  >   4. Windows feed items are signed with the Sparkle EdDSA key on the release Mac
  >      (`sign_update`), as a manual step after CI has built and Authenticode-signed the
  >      installers. `generate_appcast` is not used for the merged file; a small script merges
  >      items.

  Add to the phase 4c acceptance (line 1173): "a Mac copy of 1.5.1 still finds its update
  after a Windows release is published". Add a row to section 6.1's key table saying where the
  EdDSA signing happens. Add question 20 to section 12: "May the Sparkle key be stored as a
  GitHub environment secret for the release workflow, or does it stay on the release Mac (a
  manual step per Windows release)?"

### 2. Nothing stops the daemon from running elevated

- **Severity:** critical
- **Where:** section 3.1 lines 352–353 ("the CLI starts `Backstage.exe` detached
  (`CreateProcessW`…)"); section 6.2 step 4 lines 1309–1310 (the installer "starts
  `Backstage.exe`"); section 9.3 lines 1818–1821.
- **What's wrong:** A child process gets its parent's token. A developer who runs the first
  `backstage` command from an administrator terminal, or an elevated installer that starts the
  daemon directly, produces a high-integrity daemon. From then on every agent's app runs as
  administrator, and any medium-integrity process of the user can ask the pipe to `launch` any
  program elevated. That is a UAC bypass shipped by design. Section 9.3 only covers the
  opposite case (an elevated client and a medium daemon). The low-level hooks, UI Automation
  and job objects all still work when elevated, so nothing would fail and nobody would notice.
- **Evidence (inferred):** the plan's lines above; Microsoft's UAC page, quoted in the research
  report section 7.6: "Child processes inherit the user's access token from the parent
  process." That Task Scheduler starts a task at medium integrity unless "run with highest
  privileges" is set is unverified; S11 already tests the task.
- **Fix:** Add to "Starting the daemon" in 3.1, after line 359:

  > - **Never elevated.** `Backstage.exe` reads its own token at start
  >   (`GetTokenInformation` with `TokenElevation` and `TokenIntegrityLevel`). If it is
  >   elevated it does not serve the pipe: it asks Task Scheduler to run the per-user
  >   `Backstage` task (registered without "run with highest privileges") and exits. The CLI
  >   applies the same rule before starting the daemon: from an elevated shell it runs the
  >   task and never calls `CreateProcessW`. The installer starts the daemon through the task
  >   or with Inno Setup's `runasoriginaluser` flag, never as a child of elevated Setup.
  >   Reason: an elevated daemon would run agents' apps as administrator and let any
  >   medium-integrity process of the user start programs elevated through the pipe.

  Add to 9.3 (after line 1821): "The server refuses to start when its own token is elevated;
  a test starts `Backstage.exe` from an elevated prompt and expects a medium-integrity daemon
  or none." Add to S11's experiment (line 1109): "the task started from an elevated shell and
  from an elevated SSH login yields a medium-integrity daemon". Add to step 2b's acceptance
  (line 1136): "started from an elevated prompt, the daemon runs at medium integrity".

### 3. Gate G3 cannot pass as worded, and the public beta ships without the mechanism for agents' own builds

- **Severity:** critical
- **Where:** tier table lines 442–443; step 2d line 1138; G3 lines 1150–1153; phase 4e line
  1175; phase 6a line 1196; S7 lines 1113–1117; summary table lines 45–49.
- **What's wrong:** Phase 2 builds launch tiers 2 and 3 only. Tier 1 (the hook DLL, the only
  tier that places a window before it shows) arrives in step 6a, weeks 42 and later, after the
  public beta at week 41. Three consequences:
  1. G3 demands "zero frames with a managed window on a user monitor across the suite", and
     step 2d demands "nothing on the user's monitor (watchdog)". Tier 2's own row says "A later
     window can flash for a few milliseconds", and tier 3's says "The window appears on the
     user's screen until it is moved". The fixtures include a second window, a modal dialog, a
     5-second-late window, a child GUI process and a packaged app. The gate fails by
     construction.
  2. The product's main use is an agent launching the build it just made. In the beta those
     builds get tier 2: later windows flash, the taskbar and Alt-Tab entry may stay (R11), the
     first sound can be heard (line 281), and shortcuts with modifiers mostly fail (line 187).
     On the Mac these are exactly the cases the injected library exists for.
  3. Defender, Smart App Control and antivirus testing in 4e covers "launch (tiers 2 and 3)".
     Injection, the technique most likely to be flagged (R14, impact "a quarantined install is
     a dead product"), is first tested after the public release, and S7's Defender check sits
     inside phase 6a.
- **Evidence (documented):** the plan's own lines above.
- **Fix:** Move a cut-down hook DLL before the alpha gate and reword the gate.
  1. Insert in the phase 2 table after 2d:

     > | 2d-2 | Hook DLL, first cut: native x64 on x64 PCs and native ARM64 on ARM64 PCs only. Loader, placement at `HCBT_CREATEWND`, activation veto, tool-window style, self-mute at start. Spike S7 for these two cases, including the Defender and Smart App Control check | 2.5 | 2d | The dev-build fixtures (Win32, WPF, Qt) show zero frames on the user's monitor in the placement suite; no detection on a clean machine with Defender and Smart App Control on |

     Reduce 6a to "x86, ARM64EC and the Arm64X forwarder; key-state and cursor shims" at
     1–1.5 pw. Net effort change: about +0.5 pw. Phase 2 becomes 18.5–22.5 pw, weeks 11–31;
     shift later phases by three weeks.
  2. Replace G3 (lines 1150–1153) with:

     > **Gate G3 (alpha exit).** Live conformance green in display mode on x64 and ARM64. The
     > watchdog records: for tier 1 fixtures, zero frames with a managed window on a user
     > monitor; for tier 2 and 3 fixtures, no first window on a user monitor, each later window
     > there for no longer than the bound S14 measured (target 50 ms), and no foreground change
     > lasting longer than S6's bound; zero cursor moves it didn't expect. A week of the
     > engineer's own daily use with Claude Code and Codex.

  3. Add spike S14 to batch 2 (2 days): "Hidden launch without injection. For the six
     fixtures plus Notepad, Chrome and VS Code: does `SW_HIDE` as the first show state hide the
     first window; how is 'the first real top-level window' told from helper windows (IME,
     `.NET-BroadcastEventWindow`, GDI+); how long is a later window visible before the WinEvent
     hook moves it; where do unowned second windows open. Passes when the first window is never
     visible on a user monitor for five of six fixtures." The plan has no spike for tier 2,
     which is the path every signed app takes.
  4. Change 4e's acceptance (line 1175) to "launch (tiers 1, 2 and 3)".

---

## Major

### 4. Spikes and early steps depend on fixtures and a watchdog that are built last

- **Severity:** major
- **Where:** step 2k line 1145; S4, S5, S9, S10 lines 1086–1089 and 1108; steps 2c–2g lines
  1137–1141.
- **What's wrong:** S4, S5, S9 and S10 (weeks 2–10) each need "all six fixtures". Steps 2c and
  2d are accepted by the watchdog. Both are delivered by step 2k, the last step of phase 2,
  which also depends on S13. No earlier step builds either.
- **Evidence (documented):** S4 "All six fixtures"; S5 "Six fixtures plus Notepad…"; S10 "(5)
  Helper: launch, UIA, `SendInput`, capture, for the six fixtures"; 2c "cursor can't enter
  (watchdog)"; 2k "Fixtures, live conformance, the screen watchdog, CI wiring | 1.5 | S13".
- **Fix:** Add to phase 0's table: "0.10 | Fixtures, first cut: Win32, WPF, Electron, Qt
  Widgets, Flutter, WinUI 3 unpackaged; each with the named controls of section 8.3 and a Play
  button | Engineer | 4 days | S4". Add to step 2c's "Depends on": "watchdog (event and cursor
  halves), built here: 0.5 pw". Reword 2k to "Remaining fixtures (packaged WinUI 3, Qt Quick,
  hostile), the watchdog's Desktop Duplication, keystroke and audio halves, live conformance,
  CI wiring | 1". Phase 0 becomes 2.3 pw. Totals move by about +0.8 pw.

### 5. One job object per agent session is the wrong shape, and two launch routes escape it

- **Severity:** major
- **Where:** section 2.1 line 140; section 3.3 lines 447–458; tier table lines 443–444; mute
  rule lines 552–554.
- **What's wrong:**
  1. `quit --force` is "`TerminateJobObject`", and the job is "per agent session". Force-quitting
     one app ends every app that session launched.
  2. "Every launched process goes into a job object" is not true for tier 3 (the process is
     created by the system's activation broker, not by the daemon) nor for documents and URLs
     started with `ShellExecuteExW` when the shell hands the request to an existing process or
     a COM server. Those apps are not ended when the daemon dies, so "nothing falls onto the
     user's screen" (line 449) does not hold for them, and the mute rule "sessions whose
     process is in a managed job" misses them.
- **Evidence (documented for 1, inferred for 2):** line 140; lines 447–449; line 444 ("returns
  the process ID; then find the frame window").
- **Fix:** Replace lines 447–449 with:

  > Every process the daemon creates goes into **its own job object, nested inside one root
  > job per daemon** (nested jobs exist since Windows 8). The root job has
  > `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`; the daemon holds the only handle to it. `quit
  > --force` calls `TerminateJobObject` on the app's own job. Each app job is associated with
  > an I/O completion port, so the daemon hears `JOB_OBJECT_MSG_NEW_PROCESS` for every child
  > (finding 11 uses this). Processes the daemon did not create (packaged apps, shell-activated
  > documents) are added with `AssignProcessToJobObject` as soon as their PID is known; if that
  > fails, the registry records `"job": false`, `launch` adds a `warning`, and the daemon's
  > shutdown and crash paths end that PID explicitly. The mute and input rules key on the
  > registry's PID tree, not on job membership alone.

  Change line 140 to "then `TerminateJobObject` on the app's own job with `--force`". Add to
  S14 (finding 3): "can a packaged app's process be assigned to our job after activation".

### 6. Codex documents a way to run `backstage` outside its sandbox; the plan says none is documented

- **Severity:** major
- **Where:** summary risk 5 lines 76–79; section 3.5.1 lines 604–607; section 7.2 lines
  1504–1511; R16 line 1909; question 19 lines 2031–2033.
- **What's wrong:** The plan treats "a rule that exempts `backstage`" as undocumented and makes
  Codex's sandbox its fifth main risk, with "Codex is dropped from the Windows beta" as the
  fallback. Codex's Rules page documents exactly that rule. The Windows sandbox page links to
  it ("rules for specific exceptions"). The plan also misses the other side: such a rule means
  a sandboxed Codex turn can start any program outside its sandbox through `backstage launch`.
  That is true on the Mac today and belongs in the security section.
- **Evidence (documented):** https://learn.chatgpt.com/codex/rules : `decision = "allow"` is
  "Run the command outside the sandbox without prompting"; user rules live in
  `~/.codex/rules/` (example `~/.codex/rules/default.rules`); "Rules are experimental and may
  change." The page gives no Windows path (the `%USERPROFILE%\.codex\rules\` form is inferred).
  https://learn.chatgpt.com/docs/windows/windows-sandbox names the three sandboxes as the plan
  says.
- **Fix:** Replace the first bullet at lines 1504–1506 with:

  > - `backstage` commands from a sandboxed Codex turn will probably fail to reach the daemon.
  >   Codex's documented answer is a rule: a `prefix_rule` with `decision = "allow"` means "Run
  >   the command outside the sandbox without prompting" [N65, Rules page]. `backstage install
  >   --codex` writes `%USERPROFILE%\.codex\rules\backstage.rules`:
  >
  >   ```python
  >   prefix_rule(
  >       pattern = ["backstage"],
  >       decision = "allow",
  >       justification = "backstage talks to its own daemon and starts apps hidden",
  >       match = ["backstage screenshot", "backstage launch app.exe"],
  >   )
  >   ```
  >
  >   and `uninstall` removes it. Rules are marked experimental; the page shows no Windows
  >   path; whether a PowerShell command line matches a prefix rule, and whether the rule works
  >   in each of the three sandboxes, is for S11.

  Add to section 9.6: "With that rule, a sandboxed Codex turn can start any program outside
  Codex's sandbox by passing it to `backstage launch`. `install` says so before writing the
  rule, and `install --codex --no-rule` skips it (Codex then asks each time)." Change risk 5
  (line 76) and R16's trigger to "the rule doesn't work on Windows → documented approval
  step". Reword question 19 to ask whether writing the allow rule by default is acceptable,
  given what it lets a sandboxed turn do. Add the Rules page to [N65].

### 7. Windows 11 26H1 is missing from the target and the test matrix

- **Severity:** major
- **Where:** line 3 ("Target: Windows 11 24H2 and later"); phase 0 items 0.6–0.7; S2 line 1087
  ("clean Windows 11 25H2"); section 8.5; section 11.1 line 1940; question 7.
- **What's wrong:** 26H1 shipped in 2026 for ARM64 only, on Snapdragon X2 PCs, on a different
  Windows core from 24H2 and 25H2. An ARM64 laptop bought today may come with it. The plan's
  ARM64 work (driver signing policy, IddCx, child sessions, the Arm64X hook DLL, emulation) is
  the part most exposed to a core change, and the plan never names the release. The Partner
  Center signature list has a separate ARM64 entry for it.
- **Evidence (documented):** Microsoft's OS code list has
  `WINDOWS_v100_ARM64_26H1_FULL | Windows 11 Client, version 26H1 ARM64` and no x64 26H1 entry
  (https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/get-product-data).
  Microsoft's support page for 26H1 (via search today): first devices use Snapdragon X2; "not
  designed to be offered or installed on existing devices"; "based on a different Windows core
  than Windows 11, versions 24H2 and 25H2". `IMsRdpExtendedSettings` already has a property
  "Introduced in Windows 11 version 26H1".
- **Fix:** Change line 3 to "Target: Windows 11 24H2 and 25H2 (x64 and ARM64) and 26H1 (ARM64
  only; it ships on Snapdragon X2 PCs and is built on a different Windows core)". In 0.7 add
  a second VM snapshot set on 26H1 ARM64 (from the ISO). In S0, S2 (ARM64 half) and S10 add
  "on 25H2 and on 26H1". In section 11.1's ARM64 row add: "note which release the machine
  ships with; the VM covers the other one". In the attestation submission (phase 5) request
  both ARM64 signatures (`…ARM64_GE_FULL`/`…ARM64_25H2_FULL` and `…ARM64_26H1_FULL`). Add 26H1
  to phase 8's list.

### 8. A sleeping or unplugged monitor is handled only after the beta, and it may put the user's desktop on the hidden display

- **Severity:** major (critical if S12 confirms the behaviour)
- **Where:** section 2.7 line 287 ("Open") and line 290; driver table line 372 (a "stand-in"
  slot for an undesigned feature); S12 line 1110 (batch 2); step 6h line 1203 (weeks 42–56);
  section 9.1 line 1785; strays guard line 489.
- **What's wrong:** When the last real monitor goes away (a DisplayPort monitor powered off or
  asleep, a laptop lid closed with no external screen, a KVM switch), the hidden monitor is the
  only display left. Windows would then make it primary and move the user's windows and
  taskbar onto it. The Mac README describes the same thing on macOS and the stand-in display
  exists because of it. On Windows the plan defers the design to step 6h, after the public
  beta. Until then: the strays guard's rule "move to the primary monitor" has no target; the
  privacy statement "Never the user's monitors… no code path captures a user monitor" is
  false, because the hidden monitor now *is* the user's desktop; and `screenshot --full`
  depends on the mask alone. This is the normal state of a desktop PC whose owner has walked
  away, which is when agents are most likely to be working.
- **Evidence:** documented for the plan's schedule and for macOS (`README.md`, Limits: "With no
  real display, macOS would make the hidden display your main screen"). That Windows does the
  same with an IddCx monitor is unverified (it is why people install virtual display drivers on
  headless PCs); the research report section 6f has reports of a virtual display "becoming
  primary".
- **Fix:**
  1. Move one day of S12 into batch 1 as S12a: "Power off the only real monitor (DisplayPort
     and HDMI); close a laptop lid with no external screen; sleep and wake. Does the hidden
     monitor become primary; where do the user's windows go; do they come back." Add its result
     to G1's display column.
  2. Add a rule to section 3.2 now (replace line 287's "Design after S12" too):

     > **No real monitor.** The daemon counts active paths that are not its own
     > (`QueryDisplayConfig`). When the count reaches zero it hides managed windows
     > (`SW_HIDE`), unplugs every hidden monitor, and marks display mode `suspended`; apps keep
     > running; `screenshot` and coordinate input answer `{"ok": false, "needs": "display",
     > "error": "no real display is on"}`; UIA commands still work. When a real monitor has
     > been back for 3 s it re-plugs and shows the windows. S12a decides whether a stand-in is
     > needed on top of this; until then the driver has 8 slots, not 9.

  3. Move the "no monitor, sleep, lid" half of 6h (1 pw) into phase 2 as step 2c-2, and add to
     G3: "a 50-cycle sleep/wake loop and ten monitor power cycles leave the watchdog log empty
     and no user window on a hidden monitor".
  4. Change section 9.1's first row to say "…and never while a real monitor is absent: the
     hidden monitors are unplugged first".

### 9. Gate G1 leaves out the spikes the plan itself calls decisive, and two of its spikes can't be run as scoped

- **Severity:** major
- **Where:** batch 1 lines 1081–1090; G1 lines 1092–1100; batch 2 lines 1102–1111; phase 0
  items 0.6–0.7; section 11.1.
- **What's wrong:**
  1. S1's own row says "The cursor guard carries everything either way (S3 is critical)", and
     the plan "assumes" corner parking fails. S3 runs after G1. A display mode whose cursor
     can wander onto an invisible monitor is not a product, and G1 is the gate that decides
     whether to build display mode.
  2. S1 must find the "default topology for a never-seen monitor on a desktop and on a
     laptop". The x64 machine is "desktop or mini PC"; the only laptop is the ARM64 one, bought
     "by phase 5 at the latest". There is no x64 laptop at any point, so the laptop default
     (clone first, per [N22]), lid, dock and hybrid-GPU behaviour are never seen on x64, the
     platform of the first beta.
  3. S10 has nine parts across Home and Pro, x64 and ARM64, four account types (password,
     PIN-only, passwordless Microsoft account, Entra-joined), five window states and six
     fixtures, in five days. An Entra-joined test machine needs a tenant with device join and a
     licence; none is planned.
  4. Phase 0 (1.5 pw) and batch 1 (26 days = 5.2 pw) are 6.7 person-weeks in the six calendar
     weeks before G1.
- **Evidence (documented):** the plan's lines above.
- **Fix:** Move S3 (2 days) and S12a (1 day, finding 8) into batch 1. Give S10 7 days and
  split it: S10a (3 days, batch 1: enable, connect, five window states, start the helper,
  drive three fixtures, password account, on x64 Pro and the ARM64 VM) decides G1; S10b (4
  days, batch 2: credentials matrix, audio, lock and sleep, shutdown, remaining fixtures)
  refines. Batch 1 becomes 27 days; set G1 at "end of week 8". Add to G1's display column
  "S3" and "S12a". Add to phase 0: "0.11 | A used x64 laptop with an Intel or AMD integrated
  GPU plus a discrete GPU, Windows 11 Home | User | A week | S1, S12a" and a row in 11.1
  ($400–700, my estimate). Add to 11.1 "Entra ID P1 trial or one licence for a joined test
  machine, if S10b tests Entra join".

### 10. The guards are probably blind while the user works in an elevated window

- **Severity:** major
- **Where:** guards table lines 486–488; hook hygiene lines 492–499; S3 and S6 rows; R9, R10;
  section 3.1 line 327.
- **What's wrong:** The daemon runs at medium integrity with no `uiAccess`. User Interface
  Privilege Isolation keeps a lower-integrity process's hooks from seeing input meant for a
  higher-integrity one. While the user's foreground window belongs to an elevated process
  (an administrator terminal, Task Manager, an installer), the cursor and keyboard hooks would
  receive nothing: the pointer can cross onto the hidden monitor, and the keyboard guard can't
  hold keys. The plan knows the rule for *driving* elevated apps (line 289) but never applies
  it to its own guards. Developers use elevated terminals daily.
- **Evidence (unverified here; documented in the plan's inputs):** research report section 7.5
  quotes Microsoft: a UIAccess process can "Use read input for all integrity levels by using
  low-level hooks, raw input, GetKeyState…", which implies a process without it cannot. The
  study cites AutoHotkey's FAQ for the same effect [study P1].
- **Fix:** Add to S3's experiment (line 1106): "repeat every crossing attempt with an elevated
  window in the foreground (Task Manager, an administrator terminal)". Add to S6's (line
  1090): "keyboard hold-and-replay with an elevated foreground window". Add to the cursor
  guard's Rule cell (line 486): "If S3 shows the hook is blind under an elevated foreground
  window, the 50 ms position check becomes a 4 ms check while the foreground process is
  elevated, and the hooks move into the `uiAccess` helper". Reword line 327's condition from
  "only if S6 demands it" to "only if S3 or S6 demands it". Add to R9's trigger: "blind under
  elevated foreground → hooks hosted in the `uiAccess` helper; per-machine install mandatory
  for display mode".

### 11. Neither the hook DLL nor the hidden first show reaches child processes

- **Severity:** major
- **Where:** tier table lines 442–443; lines 460–475; S7 lines 1113–1117; step 6a.
- **What's wrong:** On the Mac the injected library reaches children for free, because
  `DYLD_INSERT_LIBRARIES` is an environment variable. On Windows the plan loads the DLL into
  the one process the daemon creates, and `STARTUPINFO`'s show state applies to that process
  only. Many dev builds show their window from a child: a venv's `python.exe` (a launcher that
  starts the real interpreter), `npm`/`node` starting `electron.exe`, a test runner starting
  the app under test, launcher stubs, a `dotnet` host. Those windows appear on the user's
  screen in full, possibly with focus, until the asynchronous WinEvent hook moves them. The
  plan's "hostile" fixture has "spawns a child GUI process", so the tests will catch it, but
  the design has no answer and S7's pass line doesn't mention children.
- **Evidence (documented for the Mac, inferred for Windows):** `Sources/backstage/Launch.swift:246`
  (`DYLD_INSERT_LIBRARIES`); README Limits ("Children of an inaudible app load the library too
  when they accept it"); plan line 442 (loader acts on the created process).
- **Fix:** Add after line 475:

  > **Children.** Each app job reports new processes on its completion port
  > (`JOB_OBJECT_MSG_NEW_PROCESS`). For a tier 1 app the daemon runs the loader of the child's
  > architecture against the new PID at once. This is a race with the child's first window
  > (the child is not suspended), so the hook DLL also hooks process creation in-process
  > (`CreateProcessInternalW`, with Detours, on the architectures where S7 shows it works) and
  > passes itself on with the child suspended. For tier 2 apps, children can't be started
  > hidden; their first window is moved by the WinEvent hook and may flash.

  Add to S7's pass line: "…and in a child the fixture starts 200 ms after launch". Add to the
  tier table's "What the user might see" for tier 2: "A window opened by a child process
  appears on the user's screen until it is moved". Note in section 4.5 that Detours is then
  needed for placement too, not "only if phase 6 needs API interception".

### 12. Keyboard input in display mode has no route into a window that was never activated

- **Severity:** major
- **Where:** section 2.2 lines 179, 186–187; ladder lines 529–538; S5 line 1089; README
  Limits ("The app thinks it's active").
- **What's wrong:** Rung 3 posts keys "to the window under the point or the focused child". A
  window that has never been activated has no focused child, and single-window toolkits
  (Chromium, WPF, WinUI, Qt Quick, Flutter) keep keyboard focus as internal state that follows
  `WM_ACTIVATE` and `WM_SETFOCUS`. `focus <ref>` (UIA `SetFocus`) activates the window, which
  the focus guard then undoes, on the user's screen. The Mac solves the same problem with one
  private "you're active" event before the first input. The plan has no Windows equivalent, so
  `type` and `key` rest on rung 1 alone for most modern apps, and S5's pass line ("`type`,
  plain `key`… work on at least five of six fixtures") is optimistic.
- **Evidence (documented for the Mac; inferred for Windows):** `README.md` Limits: "Before an
  agent's first input, the app gets one private 'you're active' event, without which AppKit
  eats clicks." Research report section 3.3: UIA `SetFocus` "should be assumed to steal
  foreground"; section 3.2 (Raymond Chen): posted key messages "don't update the keyboard shift
  states".
- **Fix:** Add a rung to the ladder between 2 and 3 (line 532):

  > 2b. **Pretend activation** (once per window, before the first key or click): send the
  > window `WM_NCACTIVATE(TRUE)`, `WM_ACTIVATE(WA_ACTIVE)` and `WM_SETFOCUS` without changing
  > the real foreground, so the toolkit's own focus state is set; tier 1 apps do this from the
  > hook DLL and also answer `GetForegroundWindow`/`GetFocus` with their own window. Unverified
  > idea; S5 measures it per framework.

  Add to S5's experiment: "for each framework: posted keys with and without pretend
  activation; whether the caret, text input and accelerators then work; whether the app tries
  to take the real foreground in response". Change the S5 pass line to count `type` and `key`
  separately from `press`/`set`/`menu`, so a weak keyboard result is visible at G1.

### 13. DPI is missing from the design

- **Severity:** major
- **Where:** section 2.2 line 167; section 3.2 lines 414–417; section 3.4; section 4.5; S4, S5.
- **What's wrong:** The plan sets the hidden monitor's scale and says nothing else. Two things
  need a decision before any code:
  1. The daemon's own DPI awareness. Unless `Backstage.exe`, `backstage-stage.exe` and the
     watchdog are per-monitor-v2 aware, every rectangle they read or set (`GetWindowRect`,
     `SetWindowPos`, UIA bounding rectangles, monitor rectangles) is scaled by the user's
     primary monitor's factor.
  2. Target apps that are DPI-unaware or system-aware. Started while the user's primary is at
     150% or 200% and then shown on a 100% monitor, such an app is bitmap-scaled by Windows.
     Its screenshot is blurred, and posted mouse messages need client coordinates in the app's
     own (virtualised) units while UIA rectangles are physical. The contract "screenshot pixel
     == click point" breaks unless the input layer converts.
  The plan also never states how hidden-monitor coordinates (origin at the monitor's top-left,
  per the help text) map to Windows' virtual-screen coordinates, or that they must be
  recomputed when the layout changes.
- **Evidence:** documented absence in the plan ("DPI" appears only for the tray at line 1679
  and the undocumented scale call). The behaviours are unverified here (standard Windows DPI
  virtualisation).
- **Fix:** Add a subsection to 3.4:

  > **Coordinates and DPI.** All Backstage binaries declare `PerMonitorV2` DPI awareness in
  > their manifests. Commands take and return coordinates relative to the app's hidden
  > monitor's top-left, in that monitor's pixels; the daemon adds the monitor's virtual-screen
  > origin from `GetMonitorInfo` on every call (the origin changes when the user's layout
  > does). Before posting a mouse message the input layer converts with
  > `PhysicalToLogicalPointForPerMonitorDPI` for the target window. `launch` reports
  > `"dpiAwareness": "unaware" | "system" | "per-monitor"` (`GetProcessDpiAwareness`), and for
  > the first two adds a `warning` that the picture is scaled by Windows.

  Add to S4 and S5: "repeat with the user's primary monitor at 150% and 200%, with a
  DPI-unaware and a per-monitor fixture". Add a DPI-unaware switch to the Win32 fixture in 8.3.
  Add a test to 2e's acceptance: "a click at the centre of a control found in a screenshot
  hits it, for unaware, system-aware and per-monitor fixtures at primary scale 100% and 200%".

### 14. Desktop Duplication is documented not to see the secure desktop; the plan treats the locked screen as unknown

- **Severity:** major
- **Where:** capture list lines 503–514; section 2.7 line 288; S4 line 1088; R13 line 1906.
- **What's wrong:** The plan picks Desktop Duplication as the primary capture route and says
  "whether capture works while locked is unknown (S4)". Microsoft's page says a duplication
  can't be created without access to the current desktop, and names the secure desktop. The
  lock screen and every UAC prompt switch to it. So with the chosen route, screenshots fail
  while the PC is locked, and each UAC prompt invalidates the open duplication (the plan has
  no re-create path). Corporate PCs lock themselves after a few minutes. R13 rates this
  "M / M–H" and its answer is "don't lock". For a tool whose point is agents working while the
  user is away, that is a headline limit, and it may make the isolated mode (whose session
  "cannot be locked") the only mode that works unattended.
- **Evidence (documented):**
  https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgioutput1-duplicateoutput :
  "E_ACCESSDENIED if the application does not have access privilege to the current desktop
  image. For example, only an application that runs at LOCAL_SYSTEM can access the secure
  desktop"; `DXGI_ERROR_UNSUPPORTED` advice to "wait for system notification of desktop
  switches… and then call DuplicateOutput again". Whether `PrintWindow` or WGC still return
  the app's pixels while locked is unverified (research report 5.8).
- **Fix:** Change line 288's Windows cell to "Desktop Duplication cannot run while the secure
  desktop is up (documented [N-new]); whether `PrintWindow(PW_RENDERFULLCONTENT)` still works
  while locked is for S4; the isolated desktop is expected to keep working (S10)". Add to the
  capture list after line 508: "The daemon listens for `EVENT_SYSTEM_DESKTOPSWITCH` and
  re-creates the duplication after every switch (lock, unlock, UAC prompt); a `screenshot`
  during a switch retries once, then falls to route 3." Change R13 to likelihood H and its
  mitigation to "`PrintWindow` fallback while locked if S4 allows; else `automatic` prefers the
  isolated desktop while the console is locked, and `status` says display-mode screenshots are
  unavailable while locked". Add to S10 part 8: "while the parent is locked, does the helper
  still capture and drive". Add the page to the sources.

### 15. The driver trusts any interactive user and does nothing about the console changing hands

- **Severity:** major
- **Where:** section 3.2 lines 384–388 and 426–431; section 9.2 line 1798.
- **What's wrong:** "Any process of a signed-in user can then add a monitor", and monitors
  "belong to the console, not to a user". With fast user switching, a process in user B's
  disconnected session can plug a monitor onto user A's desktop, where no Backstage guard is
  running: A's cursor can leave the visible screens and A's windows can be placed out of
  sight. The plan has the driver "note" the session of the plugging process but not refuse
  anything, and relies on each daemon to unplug when its session leaves the console. A hung
  daemon keeps its file handle open, so the lease never expires and the monitor stays on the
  next user's desktop. The plan's assessment ("a local user can do anyway by installing any
  virtual-display tool with admin help") skips that this driver is already installed.
- **Evidence (inferred):** the plan's lines above; `WTSGetActiveConsoleSessionId` is a
  documented API. That a low-integrity process could send an I/O control declared with
  `FILE_ANY_ACCESS` through a read-only handle is unverified.
- **Fix:** Replace lines 426–431 with:

  > **More than one signed-in user.** IddCx monitors belong to the console. The driver
  > enforces ownership itself: `PLUG` and `CLAIM` fail with access-denied unless the
  > requesting process's session (`WdfRequestGetRequestorProcessId`, `ProcessIdToSessionId`)
  > is the active console session (`WTSGetActiveConsoleSessionId`). A one-second timer in the
  > driver compares the active console session with each monitor's owner session and unplugs
  > monitors whose owner is no longer on the console, whatever the client is doing. The daemon
  > still reacts to `WM_WTSSESSION_CHANGE` (hide windows first, then unplug; re-plug on
  > return), which is the graceful path; the driver's timer is the backstop for a hung or
  > stopped daemon. All I/O controls are declared with `FILE_WRITE_ACCESS`, and the device's
  > SDDL carries a medium mandatory label, so low-integrity and AppContainer processes can't
  > call them.

  Add to section 9.2's "Any local user can plug monitors" row: "Only a process in the active
  console session can; enforced in the driver". Add to the driver suite in 8.1: "a `PLUG` from
  a disconnected session is refused; a monitor whose owner session leaves the console is gone
  within 2 s with the client suspended in a debugger".

### 16. Per-user install and uninstall steps run as the wrong user when a standard user elevates with someone else's password

- **Severity:** major
- **Where:** section 6.2 steps 4–5 lines 1309–1312; section 6.5 steps 1–6 lines 1369–1385;
  section 3.1 lines 354–356.
- **What's wrong:** On a PC where the user is a standard user and UAC asks for an
  administrator's credentials, the installer and uninstaller run as that administrator. Their
  `HKCU`, `%LOCALAPPDATA%` and Task Scheduler identity are the administrator's. So "creates
  the per-user scheduled task for the installing user", "`backstage install --hooks` as the
  user", the `Run` entry, the journal replays and `backstage uninstall` all act on the wrong
  profile, or need a de-elevation the plan doesn't describe. Separately, the task is created
  only "for the installing user": a second user of the same PC has no task, so `start` from
  SSH fails for them, and the "never elevated" rule of finding 2 has nothing to run.
- **Evidence (inferred):** the plan's lines; over-the-shoulder elevation is standard UAC
  behaviour (unverified today). Inno Setup's `runasoriginaluser` flag exists for [Run] entries
  (from memory; its availability in [UninstallRun] is unverified).
- **Fix:** Replace steps 4 and 5 of 6.2 with:

  > 4. Starts `Backstage.exe` as the user who launched Setup (`runasoriginaluser`), not
  >    elevated. **Everything per-user is done by the daemon at its first run in each
  >    profile**, not by Setup: the on-demand scheduled task, the offer to install the skill
  >    and hooks, and the first-run tray tip. `backstage start` creates the task if it is
  >    missing. A second user gets the same on their first run.

  Replace 6.5 steps 1–6's subject with: "The uninstaller, before elevating, runs `backstage
  __uninstall-user` as the invoking user: stop the daemon, replay the journals, log off the
  isolated session, unplug, `backstage uninstall` for all agents, delete the task and the
  `Run` entry. A `Run` value or task left in another user's profile points at a missing file
  and does nothing; the uninstaller lists the profiles that still have one, next to its list
  of leftover hook entries." Add both cases
  (standard user with a separate administrator; two users) to phase 4a's acceptance and the
  phase 7 uninstall test.

### 17. The isolated mode's constraint table is missing facts that are on the pages the plan cites

- **Severity:** major
- **Where:** section 3.6.1 table lines 690–704; section 3.6.2 lines 708–735; `automatic` rules
  lines 786–799; S10 line 1086; step 3a line 1159.
- **What's wrong and evidence:**
  1. *(documented)* The RDP control now shows a **connection security dialog** before
     connecting: `RedirectionWarningDialogVersion`, "default value is 2, which shows the new
     connection security dialog introduced with the April 2026 security update"
     (https://learn.microsoft.com/en-us/windows/win32/termserv/imsrdpextendedsettings-property).
     Whether it appears for a child session is not stated. The plan doesn't mention it.
  2. *(documented property, inferred effect)* The same page has
     `IgnoreServerGeneratedMouseMoves`: "If True, mouse move generated programmatically in the
     remote session are ignored". Without it, an RDP client applies the server's pointer
     position updates, so `SendInput` moves in the isolated session could move the user's real
     pointer while the viewer window has focus. The plan promises "full separation of cursor".
  3. *(documented)* Power Automate's prerequisites the table omits: the user needs the "Allow
     Log On Locally" and "Access this computer from the network" rights; "Ensure that you can
     connect to localhost via RDP… If a certificate validation error occurs… picture-in-picture
     will not work"; the Mobile Devices service "isn't compatible with child sessions"; VPN
     clients (Zscaler) cause sign-out issues; "The default timeout to start a process in a
     picture-in-picture is 120 seconds"
     (https://learn.microsoft.com/en-us/power-automate/desktop-flows/run-desktop-flows-pip).
     Step 3a's "Session up in under 10 s" has no support.
  4. *(documented)* "A **system** can only have one active and connected child session": the
     limit is per machine. A second signed-in user, and a second `BACKSTAGE_HOME` (the test
     suites), can't have their own. The plan only mentions other products.
  5. *(unverified)* `automatic` falls back to the isolated desktop when "the user is connected
     over Remote Desktop" (line 796). No source says a child session can be opened from inside
     a remote session; S10 part 8 tests the parent being *taken over*, not started remote.
  6. *(unverified)* `StartProgram` is, as far as I know, honoured only by Remote Desktop
     Session Host servers, not by client editions of Windows. The plan treats it as the first
     choice. And Credential Guard (on by default on domain- or Entra-joined Enterprise PCs)
     blocks single sign-on with default credentials for Remote Desktop, which would mean a
     password prompt at every connect on exactly the corporate Pro/Enterprise PCs the fallback
     targets.
  7. *(documented)* Other properties worth setting: `AudioPlaybackDevice` = `"none"` ("to
     disable audio playback"), `DesktopScaleFactor`, `EnableFrameBufferRedirection` (shared
     frame buffer "for a loopback connection").
- **Fix:** Add rows to the table at lines 690–704 for items 1–5 with the quotes above. In 3.6.2
  add: "sets `IgnoreServerGeneratedMouseMoves` to True, `RedirectionWarningDialogVersion` as S10
  finds necessary, `AudioPlaybackDevice` to `none` if S10 shows apps still get an endpoint".
  Add to S10's experiment: "(10) is the April 2026 connection security dialog shown for a
  child session, and which property suppresses it; (11) with the viewer focused, does a
  `SendInput` move in the child move the real pointer, with and without
  `IgnoreServerGeneratedMouseMoves`; (12) open a child session from a parent that is itself a
  Remote Desktop session; (13) Credential Guard on (an Enterprise VM joined to Entra or a
  domain); (14) time from connect to helper ready, cold and warm". Move S10's `StartProgram`
  test into S0 (day 1) and state the assumed default as "a `Run` entry that exits unless it
  finds itself in a child session; Explorer and the user's startup apps do start". Change 3a's
  acceptance to "Session up in under the time S10 measured (Power Automate allows 120 s)". In
  the `automatic` rules (line 788) add "no other user of this PC holds the child session" and
  make the Remote Desktop case conditional on S10 part 12. Add to section 8: "mechanism suites
  for the isolated mode can't run in a second `BACKSTAGE_HOME` beside the developer's own
  isolated desktop; they take the child session exclusively".

### 18. A silent upgrade quits agents' apps without asking

- **Severity:** major
- **Where:** section 6.4 lines 1346–1351 and 1362; section 6.2 lines 1314–1315; section 6.3.
- **What's wrong:** "The update is offered, not forced, while apps are running" describes the
  WinSparkle path. winget is "the recommended way to install", and "`winget upgrade` works
  alongside: both paths run the same installer". People run `winget upgrade --all` routinely,
  and management tools run it for them. The plan doesn't say what the silent installer does
  when agents' apps (and apps the user sent backstage) are running. As written, it asks the
  daemon to shut down and they are quit.
- **Evidence (documented in the plan; winget detail unverified):** lines above. winget
  manifests can map an installer exit code to a meaning with `ExpectedReturnCodes`
  (`ReturnResponse: packageInUse`), from memory.
- **Fix:** Add to 6.4:

  > - **Silent runs** (`/VERYSILENT`, so winget and management tools): Setup first asks every
  >   running daemon, over the pipe, whether it is idle. If any has managed apps, Setup exits
  >   with code 20 and changes nothing, unless `/FORCECLOSE` was given. The winget manifest
  >   maps it: `ExpectedReturnCodes: [{InstallerReturnCode: 20, ReturnResponse:
  >   packageInUse}]`. The tray then shows "An update is waiting for 3 apps to finish".

  Add to 4a's acceptance: "a silent upgrade with a managed app running exits 20 and leaves the
  app running; with `/FORCECLOSE` it quits apps politely and upgrades". Confirm the manifest
  field names in step 4d.

### 19. The calendar and several derived numbers don't follow from the plan's own figures

- **Severity:** major
- **Where:** lines 40–54; phase table lines 1022–1042; line 1165; R19 line 1912; section 11.2
  lines 1954–1968.
- **What's wrong (all documented, from the plan's text):**
  1. Phase 5 (1–2 pw) has no calendar slot. Weeks 1–60 are fully assigned to the other phases
     (10 + 18 + 7 + 6 + 15 + 4). With one engineer, 1.0 is week 61–62 at the earliest.
  2. "About 14 months" equals 60 weeks only with no holidays, leave or illness; 54–65
     person-weeks at about 46 working weeks a year is 14 to 17 months. "Public beta at 9 to
     10" has the same problem (week 41 is 9.4 months of uninterrupted work).
  3. "Two engineers… bring 1.0 to about 9 months: phases 3, 2j–2k and most of 6 don't depend
     on the low-level work." By the step list, 6a, 6b, 6d, 6e, 6h and 6i (10–12.5 of phase 6's
     13–16 pw) are driver, hook, guard or audio work.
  4. "Phase 3 can run in parallel with phase 2 from step 2b on" (line 1165), but 3b "reuses
     `capture`, `uia`, `input`, `launch` and `audio`" (line 940), which are steps 2d–2h.
  5. "The smallest shippable product… isolated mode only (phases 0, part of 1, 2a, 2b, 2f, 2j,
     2k, 3, 4) is about 20–24 person-weeks." The listed items add up to 24–26 (1.5 + at least
     2 + 9.5 + 6–7 + 5–6), and the list omits 2d (launch, `list`, `quit`, `logs`, `windows`),
     2e (capture), 2g (input commands) and 2i (tray, `show`), which that product needs and
     which 3b assumes exist. A defensible figure is 29–33. R19 quotes "about 22 pw".
  6. The explanation of the rise from the study's 33–44 lists +6.5, +1.5, +4, +3, +3, +1.5 =
     19.5, but the totals rose by 21. The summary says the difference is "mostly" the
     fallback, which is 6.5 of 21.
  7. Phase 2 is given as 16–20 pw but its steps sum to 19 with no ranges; phase 4 as 5–6 with
     steps summing to 5–5.5.
- **Fix:** Give phase 5 its weeks (insert after phase 4, or state "phase 6 slips by 1–2 weeks
  when phase 5 runs"). Replace line 51–52 with: "54 to 65 person-weeks to 1.0. For one
  engineer fluent in Win32, COM and Rust that is 14 to 17 calendar months allowing for leave
  and holidays, with a public beta at 10 to 12; about 10 months with two." Replace the
  two-engineer sentence at lines 1035–1037 with: "Two engineers split as driver, hooks,
  guards, capture and audio (2c–2h, 6a, 6b, 6d, 6e, 6h, 6i: about 30 pw) and CLI, agents,
  spec, tray, installer and the isolated mode's shell (2a, 2b, 2i–2k, 3a, 3c–3e, 4, 6c, 6f,
  6g: about 26 pw); 3b waits for 2d–2g." Replace line 1165 with "3a, 3c and 3e can run beside
  phase 2; 3b and 3d need steps 2d–2g". Replace lines 1967–1968 and R19's figure with
  "isolated mode only (phases 0, S0/S10/S11/S13, 2a, 2b, 2d–2g without the display backend,
  2i–2k, 3, 4) is about 29–33 person-weeks". Fix the decomposition so it sums, and change
  "mostly that the fallback is now a built, tested mode" to "about a third of it is the
  fallback; the rest is a larger first release, the shared spec, and more spike and shipping
  time". Apply the effort changes from findings 3, 4, 8 and 9 to every total (sections 1, 5
  and 11.2).

### 20. "Isolated mode" is used as a global state, but the design records mode per app

- **Severity:** major
- **Where:** summary lines 94–102; section 2.1 lines 155, 157; section 2.4 lines 219–220;
  section 3.6.3 lines 762–779 and 801–802; section 9.1 line 1787; line 1839.
- **What's wrong:** Three definitions are in use. (a) The setting's value `isolated`: "Agents'
  apps always go to the isolated desktop, even with the driver present." (b) A per-app
  property. (c) A machine state in which display mode is unavailable. The summary and the
  matrix say Send Front Window and the hotkey are "disabled in isolated mode"; line 801 says
  they need display mode to be *available*; line 843 says sent apps "stay on the hidden
  monitor… whatever the setting says". So with `mode = isolated` and a working driver, a
  reader can't tell whether the hotkey works. Likewise "In isolated-only mode the hooks are not
  installed at all" (line 1787) names a state that is never defined. Separately, "Auto-send,
  relaunch hidden: Yes (relaunched in the isolated desktop)" takes the *user's* app and
  restarts it in a session where browsers get a different profile and Office can't run beside
  the user's copy (the plan's own table, line 700): that is not the user's app any more.
- **Evidence (documented):** the plan's lines above.
- **Fix:** Add at the top of 3.6.3:

  > **Three words.** The *setting* (`automatic`, `display`, `isolated`) decides where
  > **agents' launches** go and nothing else. Each *app* has a mode, fixed when it starts.
  > *Display mode is available* when the conditions in rule 2 below hold. Everything the user
  > does to their own apps (Send Front Window, the hotkey, Send To, auto-send in both forms,
  > Recover) needs display mode to be available and ignores the setting. The low-level hooks
  > are installed while at least one hidden monitor is plugged, and at no other time.

  Then: in the summary (line 99) and the matrix (lines 155, 157, 219, 220) replace "in
  isolated mode" with "when display mode is unavailable". In the feature table change
  "Auto-send, relaunch hidden | Yes | Yes (relaunched in the isolated desktop)" to "…| Yes |
  No: a user's app is never moved to the isolated desktop", and drop "'Relaunch Hidden' is
  forced on in isolated mode" from line 216. In 9.1 and 9.4 replace "in isolated-only mode"
  with "while no hidden monitor is plugged (for example when the driver isn't installed)".

### 21. The top risk has a cheap early test the plan doesn't run

- **Severity:** major
- **Where:** summary risk 1 lines 63–66; S2 line 1087; G2; R1 line 1894; phase 5.
- **What's wrong:** R1 has two halves: will Microsoft sign an ARM64 package by attestation,
  and will retail ARM64 Windows *install* an attestation-signed package. The plan waits for
  its own account (weeks 3–10 or later) to learn either. The second half needs no account:
  install somebody else's attestation-signed ARM64 driver package on the ARM64 VM with Secure
  Boot on and test signing off, and read the catalog's signer and EKUs. The plan's own source
  names a candidate. The plan also overstates that source: the Microsoft employee first wrote
  the opposite, later edited the comment, and says of himself "I don't even work adjacent to
  driver signing bits"; the user report doesn't say whether Secure Boot was on.
- **Evidence (documented):** https://github.com/pbatard/libwdi/issues/289 : 16 May 2026,
  libusb-win32 1.4.0.2 installed on ARM64 "as it has Windows attestation signature as well";
  19 Jan 2024 comment, edited to "Attestation signing for ARM64 Client is supported", with the
  caveats above. Microsoft's dashboard documents ARM64 signature codes for every client
  release (`WINDOWS_v100_ARM64_GE_FULL`, `…_25H2_FULL`, `…_26H1_FULL`) without saying whether
  an attestation submission may request them
  (https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/get-product-data).
  The attestation how-to's only architecture sentence is "they must support x86, x64, or they
  must all support both".
- **Fix:** Add to S0 (day 1, after line 1070): "With Secure Boot **on** and test signing off:
  install an existing attestation-signed ARM64 driver package (libusb-win32 1.4.0.2 is
  reported to carry one [N9]) with `pnputil /add-driver`. Record whether it stages, and the
  catalog's signer and EKUs (`signtool verify /v /pa`; the attestation EKU versus the WHQL
  one). This answers the install half of R1 in week 1." Add to gate G0's question: "…and does
  retail ARM64 accept somebody else's attestation-signed package?" with "If no: ARM64 display
  mode needs WHCP certification (the account and EV certificate are needed either way); tell
  the user in week 1, so the HLK decision of G2 and G4 is made months earlier". Add to phase 0 item 0.4: "On the first sign-in to Partner Center,
  check whether the attestation form's Requested Signatures list offers the ARM64 entries, and
  record it". In R1, replace "one informal comment by a Microsoft employee" with "one comment
  by a Microsoft employee who says he doesn't work near driver signing and who first wrote the
  opposite".

### 22. Graphics driver updates, adapter resets and hybrid GPUs are not in the tests or the risk register

- **Severity:** major
- **Where:** S1, S12; section 8.5; section 10; section 3.2 "Frames".
- **What's wrong:** An IddCx adapter renders on a real GPU. When that GPU's driver is updated
  or resets (routine: vendor updaters, Windows Update, a driver timeout), every display path
  is torn down and rebuilt. The driver must survive device loss on its Direct3D device and
  pick the render adapter again; the daemon's duplication is lost; Windows may rearrange
  windows. Laptops with an integrated and a discrete GPU add the choice of render adapter. The
  plan lists sleep, lock, Remote Desktop and user switching for S12 but not this, and the
  hardware list has no hybrid-GPU machine.
- **Evidence (unverified; secondary):** research report section 6f: the Virtual Display
  Driver README "warns of 'display-priority problems or a black screen' after GPU/chipset
  driver updates"; Microsoft documents `IddCxAdapterSetRenderAdapter` and that the OS "may
  choose a different adapter" ([N6] in the plan).
- **Fix:** Add to S12's experiment: "restart the graphics driver (Win+Ctrl+Shift+B), disable
  and re-enable the GPU in Device Manager, and install a GPU driver update, each with apps on
  the hidden monitor; on the hybrid-GPU laptop, repeat on battery and on mains". Add to the
  driver row of 8.1: "device-lost and render-adapter change handled without a host crash;
  monitors come back within 5 s with the same identity". Add a risk row:

  > | R22 | A graphics driver update or reset tears down the hidden monitor; windows scatter or the driver host crashes; hybrid-GPU laptops pick a different render adapter | M | M–H | Handle device loss in the driver; daemon hides managed windows on adapter loss and re-plugs; test on a hybrid-GPU laptop | S12 finds windows on the user's screen after a reset → hide-then-re-plug on `WM_DISPLAYCHANGE` with zero hidden monitors; quit agents' apps if re-plug fails for 5 s |

---

## Minor

### 23. `type` cites a UIA pattern that can't insert text

- **Severity:** minor
- **Where:** section 2.2 line 186; ladder rung 2 line 531.
- **What's wrong:** "`ValuePattern`/`TextPattern` insertion when the target is a text control".
  `TextPattern` is read-only. `ValuePattern.SetValue` replaces the whole value (the Mac's
  `type` inserts at the caret) and multi-line edit controls don't implement it.
- **Evidence (documented, in the plan's own input):** research report section 3.3, quoting
  Microsoft: "The TextPattern classes do not provide a means to insert or modify text";
  "multi-line edit controls do not [implement IValueProvider]… ITextProvider does not support
  setting the value of a control".
- **Fix:** Replace the display-mode cell of line 186 with: "`EM_REPLACESEL` for Win32 edit and
  rich-edit controls (inserts at the caret, as on macOS). For other single-line text controls
  with `--ref`: `ValuePattern.SetValue` of the current value plus the text (it replaces the
  whole value; the result says `"via": "value"`). Otherwise posted `WM_CHAR` after pretend
  activation (3.4). `TextPattern` is read-only and is not used. Multi-line and rich text
  controls outside Win32 have no UIA route." Change the verdict to "Same for Win32 edit
  controls; Worse elsewhere in display mode".

### 24. The Mac's crash behaviour is described wrongly, twice

- **Severity:** minor
- **Where:** section 2.7 lines 284–285; section 3.3 lines 451–455.
- **What's wrong:** "A daemon crash… macOS: The apps keep running; the next daemon adopts
  them" and "a daemon *crash*, which on macOS leaves the apps running". The Mac daemon installs
  a crash handler that kills agents' apps first. Only a hard kill leaves them, with their
  windows on the user's screen. So the Windows behaviour is the same as the Mac's for crashes,
  and the "work in progress is lost on a crash" regret is unfounded.
- **Evidence (documented):** `Sources/backstage/Daemon.swift:291–293`: "A crash kills the
  managed apps first (C handler, fixed PID table): otherwise their windows land on the user's
  screen and their audio comes out unmuted." `README.md` Limits: "Normal stops, and crashes
  caught by signals, quit the apps first."
- **Fix:** Line 285: macOS cell "A crash the daemon catches kills agents' apps first
  (`bs_crash_install`); after `kill -9` they keep running and their windows land on the user's
  screen"; Windows cell unchanged; verdict "Same for crashes; Better for a hard kill". Replace
  the sentence at lines 452–454 with: "That is also what the Mac does on an update and on any
  crash it can catch. The difference is a hard kill: on macOS the apps survive and land on the
  user's screen; on Windows they end."

### 25. Hotkey: the Mac does detect conflicts, and two per-home rules are missing

- **Severity:** minor
- **Where:** section 2.1 lines 155–156; question 18.
- **What's wrong:** "a combo another app holds fails with a clear error, which macOS can't
  detect" is false: the Mac reports both a combo taken by another app and one that is a system
  shortcut. Not carried over: the default hotkey is registered only by the default home's
  daemon, and Start at Login is refused outside the default home. Without the first rule every
  test home's daemon would try to grab the same combo.
- **Evidence (documented):** `Sources/backstage/Settings.swift:205–222` (`eventHotKeyExistsErr`
  → "is already taken by another app"), `:176–193` (`systemShortcutConflict`), `:57–63`
  (`effectiveHotKey`: "off" by default outside the default home), `:242`. Unverified: the
  `RegisterHotKey` page says shortcuts "that involve the WINDOWS key are reserved for use by
  the operating system", which touches the proposed default `ctrl+alt+win+b`.
- **Fix:** In line 155 replace "which macOS can't detect" with "as on macOS" and the verdict
  with "Changed". Append to the cell: "Registered by default only in the default home; another
  `BACKSTAGE_HOME` registers a hotkey only if its own settings name one (as
  `Settings.effectiveHotKey`)." Append to line 156: "Default home only." Add to question 18:
  "Microsoft's `RegisterHotKey` page reserves Windows-key shortcuts for the system; S6 checks
  the combo registers on 24H2, 25H2 and 26H1, and the fallback default is `ctrl+alt+shift+b`."

### 26. Items missing from the parity matrix

- **Severity:** minor
- **Where:** section 2 (all tables); section 3.5.2.
- **What's wrong and evidence (documented, repo):** checked item by item against `main.swift`'s
  help, `Util.swift`'s option table, `StatusMenu.swift`, `Settings.swift`, README and USAGE.
  Every command and option is present. These behaviours are not:
  1. **App selection** (`main.swift` help, "APP SELECTION"): `--pid`, or `--app NAME`; default
     is the session's most recent launch; apps the user sent are reached only by an explicit
     selector. No row says what `--app` matches on Windows.
  2. **Several homes side by side** (USAGE "Displays"): each `BACKSTAGE_HOME` has its own
     daemon and display; slot 1 is the default home, 2–6 other homes and extras, 7–8 the test
     suites. Line 249 says only "Same". The driver is machine-wide and the isolated desktop is
     one per machine, so both need a rule.
  3. **Preview highlight** (README "Menu bar"): "Point at an app's row and its windows are
     picked out."
  4. **Published audio files** (USAGE "The published files"):
     `$BACKSTAGE_HOME/audio/<pid>-<birth>.json` and `.pcm`. Absent from the file table.
  5. **Variables**: `BACKSTAGE_USER_LAUNCH` (`AutoSend.swift:251`, `Session.swift:71`),
     `BACKSTAGE_CAPTURE_RETRY` (`Capture.swift:105`), `BACKSTAGE_INAUDIBLE_LOG`
     (`inaudible.c:328`).
  6. **`settings hook-dll on|off`** appears in 2.5 (line 243) but not among the `settings`
     rows of 2.1.
  7. **The launched app's environment.** The pipe request carries only "the `BACKSTAGE_*`
     environment" (line 600). The app inherits the daemon's environment from sign-in, not the
     agent's shell's. On Windows, dev builds often find their DLLs through `PATH` (Qt, vcpkg,
     conda), so a build that runs from the agent's shell can fail under `launch` with a missing
     DLL. The Mac has the same rule ("as any app opened from Finder does"), but there it
     rarely bites.
  8. **Display identity for other tools** (USAGE "For display and color tools"): fixed vendor,
     model and serial numbers that display utilities can match and skip.
- **Fix:** Add rows:

  > | App selection: `--pid P`, `--app NAME`, default | Name or bundle id within the session; default the session's latest launch; user-sent apps only by explicit selector | `--app` matches the executable's file name without `.exe`, the window title's app name, or an AppUserModelID; same defaults | Same | Changed: what a name matches |
  > | Several `BACKSTAGE_HOME`s | Each has its own daemon and display slot (1 default, 2–6 others, 7–8 tests) | Same slot table; the driver arbitrates slots between daemons (a slot held by another handle answers "in use") | One isolated desktop per machine: only the first home to connect gets it; others answer "the isolated desktop is in use by another Backstage home" | Same / Worse |
  > | Preview: pointing at an app's row picks out its windows | Yes | Parity release, with the owner-drawn preview (`WM_MENUSELECT`) | Same | Same later |
  > | `audio\<pid>-<start>.json`, `.pcm` | Published by the daemon | Kept, same format, if S9 finds a capture route | Same | Same |

  In 2.5's internal-variables row add the three names (`BACKSTAGE_INAUDIBLE_LOG` becomes
  `BACKSTAGE_HOOK_LOG`). Add `settings hook-dll on|off` to 2.1. For item 7 add to line 127:
  "The CLI sends its whole environment; the app starts with the caller's `PATH` and other
  variables, minus `BACKSTAGE_*` internals. (Changed from macOS on purpose: Windows dev builds
  depend on `PATH` for DLLs.)" and add `env` to the request at line 600. For item 8 add a
  paragraph to 3.2 listing the EDID manufacturer and product codes and the monitor's friendly
  name as a published, stable contract.

### 27. Losing display mode quits agents' apps when hiding them would do

- **Severity:** minor
- **Where:** section 3.6.3 lines 845–849; R15.
- **What's wrong:** On an unplanned loss (a Remote Desktop connection taking the console is
  the common one) the daemon hides agents' windows, tries for 5 s, then quits the apps. A
  developer who connects to their workstation from home would end every agent's running app
  by doing so. Hidden windows don't fall onto anyone's screen; the apps can stay alive with
  `screenshot` unavailable until the console returns.
- **Evidence (documented):** the plan's lines; `SW_HIDE` is already the plan's first step.
- **Fix:** Replace "tries to re-plug for 5 s, and if that fails quits agents' apps" with
  "keeps them hidden and running, marks them `"display": "suspended"`, hides any new window
  they open, and re-plugs when display mode is available again; commands that need pixels or
  coordinates answer `needs: display`. Agents' apps are quit only if the user chooses 'Quit
  suspended apps' or after `BACKSTAGE_IDLE_TIMEOUT`." Keep "sent apps go back to the user".

### 28. `inputTier` is asked to report the launch tier

- **Severity:** minor
- **Where:** lines 136–137, 463–464, 540–543, 526–528.
- **What's wrong:** Launch tiers are 1 (hooked), 2, 3. `inputTier` has the values `uia`,
  `posted`, `real-input-only`. Line 463 says "`launch --inaudible` and the `inputTier` field
  tell the agent which [launch tier] it got"; they can't. The per-command `via` field (line
  527) is in no result schema or matrix row.
- **Evidence (documented):** the plan's lines.
- **Fix:** In line 137 change "adds `mode` and `inputTier`" to "adds `mode`, `launchTier`
  (`"hooked"`, `"hidden-first-show"`, `"packaged"`) and `inputTier`". Replace the last sentence
  at lines 463–464 with "`launchTier` tells the agent which it got." Add a row to 2.2:
  "Input results | `{"ok": true}` | adds `via`: `"uia"`, `"message"`, `"posted"`,
  `"in-process"` | adds `via: "real"` | Added".

### 29. The driver install steps are probably in the wrong order

- **Severity:** minor
- **Where:** section 6.2 step 2 lines 1296–1304.
- **What's wrong:** The plan stages the package with `DiInstallDriverW` and then creates the
  root-enumerated device node. `DiInstallDriverW` installs the driver "on devices present in
  the system that the driver supports"; if the device node doesn't exist yet there is nothing
  to bind, and creating it afterwards may leave it without a driver until something triggers
  an install. `devcon install` creates the node first and then updates its driver.
- **Evidence (unverified; from memory of the `DiInstallDriver` page and `devcon`'s source).**
- **Fix:** Reorder the two sub-bullets: "creates the root-enumerated device node…; then
  installs the package on it with `UpdateDriverForPlugAndPlayDevicesW` (hardware ID, INF path)
  or `DiInstallDriverW`". Add to S1: "confirm the order of calls that leaves the device
  started on a clean machine, without a reboot, from a non-interactive elevated process".

### 30. Small hardening gaps in the pipe, the elevated helper and the guards

- **Severity:** minor
- **Where:** section 3.5.1 lines 586–598; section 3.1 line 326; guards lines 487–488 and 495;
  ladder line 538.
- **What's wrong (inferred):**
  1. The pipe name is predictable (`backstage.<SID>.<hash>`). Another local user can create
     that name first; `FILE_FLAG_FIRST_PIPE_INSTANCE` then makes the real daemon fail. That is
     a denial of service by any local account. `daemon.json` already carries "pipe name".
  2. `backstage-setup.exe` runs elevated. The plan doesn't say it takes no path arguments. If
     it accepted an INF or DLL path from its (medium-integrity) caller it would install
     whatever it was handed.
  3. The keyboard guard decides from a "managed foreground flag" in a snapshot fed by an
     out-of-context (asynchronous) WinEvent. Keys typed between the real foreground change and
     the event's delivery go to the hidden app.
  4. "Never `SendInput` on the user's desktop" (line 538) contradicts "held and replayed"
     (line 488): replaying the user's keys is `SendInput` on the user's desktop.
- **Fix:** (1) Line 586: "Name: `\\.\pipe\backstage.<user SID>.<16 random hex>`, chosen at each
  daemon start and published in `daemon.json` (readable by the user only). The CLI reads it
  from there." (2) Add to line 326: "It takes verbs only (`install-driver`, `repair-driver`,
  `remove-driver`, `enable-isolated`, `disable-isolated`), finds the package next to its own
  image, and verifies its own image path is under `%ProgramFiles%`." (3) Line 495: "the
  keyboard procedure calls `GetForegroundWindow` itself and looks the window's process up in
  the lock-free managed set; the WinEvent only triggers the hand-back." (4) Line 538: "Never
  `SendInput` for an agent's input on the user's desktop. (The keyboard guard replays the
  user's own held keys with `SendInput`, tagged in `dwExtraInfo`.)"

### 31. S6 doesn't say which ways of giving focus back it will try

- **Severity:** minor
- **Where:** S6 line 1090; focus guard line 487.
- **What's wrong:** The daemon is not the foreground process when a managed app takes focus,
  so a plain `SetForegroundWindow` is expected to fail. The spike says "restore with and
  without `uiAccess`" and nothing between.
- **Evidence (unverified; common Windows practice).**
- **Fix:** Add to S6's experiment: "Techniques, in this order: (a) for tier 1 apps the hook
  DLL, which is inside the foreground process and so is allowed to, calls
  `SetForegroundWindow(previous)` itself; (b) `AttachThreadInput` to the managed window's
  thread, then `SetForegroundWindow`, with a 100 ms guard against a hung target; (c)
  cross-process `WS_EX_NOACTIVATE` on managed top-level windows, to stop activation by a
  click in Alt-Tab; (d) the `uiAccess` helper. Record success rate and time for each."

### 32. The hook's 15 ms budget can't be met end to end on Windows

- **Severity:** minor
- **Where:** section 7.3 lines 1589–1592; section 7.4 line 1630; line 940.
- **What's wrong:** "The whole hook must stay under 15 ms… Timing is asserted in CI: 99th
  percentile under 15 ms." Starting any process on Windows with real-time antivirus on usually
  costs more than that by itself, and three agents wrap the hook in `powershell -Command`,
  whose own start-up is in the hundreds of milliseconds, before every shell command.
- **Evidence (unverified; my estimate of process start cost).**
- **Fix:** Replace with: "The classifier's own work (after `main` starts, before exit) must
  stay under 15 ms at the 99th percentile; CI asserts that with an in-process timer. S11
  measures the end-to-end cost per agent (exec form, PowerShell wrapper, cmd), and the README
  states it. If the PowerShell wrapper costs more than 300 ms per command, `install` says so
  for that agent."

### 33. The classifier's GUI test misses the most common dev builds, and blocks some headless tools

- **Severity:** minor
- **Where:** section 7.3 line 1565; "Not blocked, on purpose" lines 1569–1572.
- **What's wrong:** The rule blocks a program whose PE subsystem is GUI. Debug builds of many
  GUI apps are console-subsystem: Rust (Tauri's template sets the GUI subsystem only in
  release), Go without `-H windowsgui`, SDL and GLFW programs, anything run through
  `python.exe` or `java.exe`. Those pass the hook and open on the user's screen. That is
  fail-open and matches the Mac (which doesn't block bare executables), but the plan should
  say so. In the other direction, GUI-subsystem tools that run headless are blocked:
  `Unity.exe -batchmode`, `godot.exe --headless`, `soffice.exe --headless`,
  `inkscape.exe --export-…`, `devenv.exe /build` when called with the extension.
- **Evidence (unverified; from knowledge of those toolchains).**
- **Fix:** Add to "Not blocked, on purpose": "console-subsystem programs that open a window
  (debug builds from Rust, Go, SDL/GLFW, and interpreters). The hook can't tell them from
  command-line tools; the skill carries the rule." Extend the exception list in line 1565
  with `-batchmode`, `-nographics`, `--headless`, `--export-*`, `/build`, `/rebuild`,
  `--version`, `--help`. Add both groups to the look-alike and headless test groups in 7.4.

### 34. Power Automate's second mode is not in the list of candidates

- **Severity:** minor
- **Where:** section 3.6.1 lines 676–681.
- **What's wrong:** The page the plan cites for child sessions now describes two modes. The
  second, "Virtual desktop (Preview)", "Runs the automation in a fully isolated virtual
  desktop environment" "within the same user session". The plan lists two rejected candidates
  and doesn't mention this one.
- **Evidence (documented):** the Power Automate page: virtual desktop mode's limits are
  "Physical UI automation isn't supported", "Screenshots and image‑based actions don't work",
  and "Some identity methods (such as PIN sign‑in or Azure AD join) might not be supported".
  The page doesn't say how the mode is built.
- **Fix:** Add a row to the table: "Power Automate's 'virtual desktop' picture-in-picture mode
  (preview) | A second desktop inside the user's own session. Microsoft's page lists no
  screenshots and no physical mouse or keyboard input there [N10], the two things the fallback
  exists for. No public API is named. Re-check yearly."

### 35. What a second monitor does to the user's own apps is not listed

- **Severity:** minor
- **Where:** section 2.7; section 8.1 manual checks; section 10.
- **What's wrong:** In display mode the user's PC has one more monitor than they can see.
  Things that react to that: PowerPoint and other presenters put the slide show on the
  "second monitor"; Win+P offers "Second screen only"; "Show my taskbar on all displays"
  puts a taskbar there; screen-share pickers in Teams and Zoom list it; `mstsc /multimon`
  spans it; apps reopen where they were last closed. The strays guard and layout re-assert
  cover some. None is in the limits, the manual checklist or the risks.
- **Evidence (unverified; general Windows behaviour).** The Mac README lists the analogous
  limit ("A 'Backstage' monitor shows in System Settings › Displays").
- **Fix:** Add a row to 2.7: "The user's own apps see one more monitor | A 'Backstage' monitor
  in Displays | The same, plus: presentation software may send the slide show there; Win+P and
  screen-share pickers list it; a taskbar may be drawn on it. The daemon re-asserts 'extend'
  after Win+P; the strays guard returns windows; the README lists the rest | Same class of
  limit, more visible". Add those five cases to the ~80 manual checks. Add to S1: "PowerPoint
  slide show, Win+P each option, taskbar on all displays: what happens and what the daemon
  must undo".

### 36. S4 tests capture with HDR off only

- **Severity:** minor
- **Where:** S4 line 1088; driver table line 373.
- **What's wrong:** Many current laptops and monitors run with HDR or automatic colour
  management on. S4's checklist says "HDR off" and never the opposite. The driver section
  doesn't say the virtual monitor must stay SDR (IddCx 1.10 adds HDR10 and wide gamut).
- **Evidence (documented):** S4's text; the IddCx versions page (1.10: "Add HDR10, SDR Wide
  Color Gamut (WCG)…").
- **Fix:** In S4 replace "HDR off" with "with HDR off and on for the user's monitor, and with
  a window dragged from an HDR monitor to the hidden one before capture: fixture colours must
  still match within 2/255". Add to the Monitors row at line 373: "SDR, sRGB, 8 bits per
  channel; the driver does not report HDR or wide-gamut support".

### 37. Costs that are missing

- **Severity:** minor
- **Where:** section 11.1; summary lines 56–59.
- **What's wrong (documented absence; prices are my estimates):**
  1. An x64 laptop with hybrid graphics (finding 9): $400–700 used.
  2. A Windows 11 Pro licence for the ARM64 laptop (they ship with Home; the isolated mode
     and S2 need Pro on real ARM64 hardware): about $100–200.
  3. A second ARM64 release to test (finding 7): no money if the VM covers it, but a line.
  4. An Entra-joined test machine for S10 (a tenant with device join; a licence or trial).
  5. The WHCP route if R1 or R2 fires: an HLK controller (Windows Server), two clients per
     architecture, and the weeks. The plan says "2 to 4 weeks plus lab hardware" with no
     figure; it should carry one, since it is the stated fallback for the top risk.
  6. Lead time, not money: a D-U-N-S number can take weeks, and it gates items 0.2 and 0.4.
  7. Artifact Signing "doesn't support free, trial, or sponsored Azure subscriptions"
     (https://learn.microsoft.com/en-us/azure/artifact-signing/faq, documented): a
     pay-as-you-go subscription must exist before item 0.5.
- **Fix:** Add rows for 1, 2, 4 and 5 (5 as "contingent: about $1,500–3,000 of hardware, my
  estimate"). Add 6 to item 0.1's lead time ("days to 4 weeks if a D-U-N-S number must be
  issued") and 7 to item 0.5. Update the one-off total to about $1,900–3,800.

### 38. Gaps in the test strategy

- **Severity:** minor
- **Where:** section 8.1, 8.3, 8.5; phase 7.
- **What's wrong (documented absence):**
  1. No failure-injection for install: the driver package staged but the device fails to
     start; setup killed half-way; a reboot pending. `doctor`'s repair path is never tested.
  2. No Windows feature-update test (24H2 → 25H2 in place) for whether the driver package and
     the root device node survive.
  3. No automated two-user test (fast user switching), though 3.2 designs for it.
  4. No test with a standard user and a separate administrator (finding 16).
  5. No test that an elevated start yields a medium daemon (finding 2).
  6. Section 8.1 says "1 walk × 6 fixtures × 2 modes"; section 8.3 has seven fixtures, two of
     them with two builds.
  7. The watchdog's Desktop Duplication half uses one of the four duplications a session may
     have, and the hooks under test share the machine with the watchdog's own 1 ms polling;
     the suite should record the watchdog's own overhead.
- **Fix:** Add a "Setup" row to 8.1: "install with each step forced to fail; kill setup at
  each step; verify `doctor` reports and repairs; in-place feature update keeps the driver;
  standard user with a separate administrator; two users with fast user switching | Test PC,
  VM snapshots | 12 cases". Correct the count to "1 walk × 9 fixture builds × 2 modes".

### 39. Measuring route (a) is quiet, not silent, and sits on the plan's own threshold

- **Severity:** minor
- **Where:** section 3.4 lines 563–572; S9's pass line (line 1108); section 2.1 line 130.
- **What's wrong:** Route (a) sets the session volume to 0.0001 and multiplies the capture by
  10,000. A full-scale sound then reaches the endpoint, and any screen share, at exactly
  −80 dBFS. S9 passes only if "nothing above −80 dBFS reaches the default endpoint or a system
  loopback capture", so route (a) fails or passes on rounding. The volume mixer would also
  show the app at 0%, and the user or a mixer tool can change it.
- **Evidence (documented in the plan; the technique is from [N33], unverified).**
- **Fix:** In line 568 change "0.0001 (−80 dB…)" to "0.00001 (−100 dB), giving 20 dB of margin
  under the −80 dBFS floor; float capture has the precision (S9 confirms the measured level is
  within 1 dB after scaling)". Add: "The daemon watches `OnSimpleVolumeChanged` for that
  session and re-applies the value; `launch --audio` on Windows reports `"audio":
  "measured-attenuated"` and the skill says a screen share carries it at −100 dB." Change S9's
  pass line to "nothing above −90 dBFS…".

### 40. Uninstall and upgrade paths with no rule

- **Severity:** minor
- **Where:** section 6.4, 6.5.
- **What's wrong (documented absence):**
  1. Downgrade: an older installer run over a newer install with a newer driver. Not
     mentioned.
  2. A silent uninstall (`winget uninstall`) while another user's daemon runs: 6.5 step 1 says
     the uninstaller "says so and stops", which in silent mode is a failure with no message.
  3. The app updates while a hidden monitor lingers and the new daemon doesn't accept the old
     driver's version ("the driver's version is one this app accepts", line 785): nobody
     claims the monitor, it unplugs after 300 s, and the user's layout changes then.
  4. An upgrade of the app while the isolated session's helper (`backstage-stage.exe`, running
     from Program Files) is alive: the file is in use.
- **Fix:** Add to 6.4: "Setup refuses to install an older app over a newer one unless
  `/DOWNGRADE` is given; a downgrade never replaces a newer driver." "The driver's interface
  version is in `GET_VERSION`; every app release accepts the current and the previous driver
  interface." "Setup ends the isolated session (through the daemon) before copying files."
  Add to 6.5 step 1: "In silent mode it exits with code 21 and writes the reason to the
  Setup log and the event log."

### 41. Places where a reader can't start work

- **Severity:** minor
- **Where:** as listed.
- **What's wrong (documented absence):**
  1. Line 375: the six I/O controls have names but no structures, access bits or error codes.
  2. Line 460–462: "built on this machine" and "lives under the agent's working directory"
     have no test. How is "built on this machine" decided?
  3. Line 540–541: the launch probe ("is it Chromium") has no method (module list? window
     class `Chrome_WidgetWin_1`? command line?).
  4. Line 599–603: the pipe protocol has field names but no schema, no limits per field, and
     no description of cancellation frames.
  5. Line 921: `trait Backend` is named; its methods are not.
  6. Line 157: auto-send detection "chosen in phase 6c" between two mechanisms, with no spike.
  7. Lines 395–401: "the smallest shared edge Windows accepts" is the layout the whole product
     assumes, with no fallback layout written down if S1 finds Windows snaps monitors to a
     full shared edge.
  8. Line 742: "While the viewer is open and focused, agents' input commands wait": who
     decides, and what does the agent see?
- **Fix:** Add an appendix "Interfaces" with (1) a C header for the I/O controls, (4) a JSON
  Schema for request and reply frames, (5) the trait's method list. For 2: "an executable is
  a dev build if it has no Authenticode signature, or its signer chains to no root in the
  machine store, or its path is under the request's `cwd` or under a directory containing
  `.git`". For 3: "Chromium if any top-level window has class `Chrome_WidgetWin_*`". For 6:
  add the choice to S14. For 7: "fallback: hidden monitors stacked below the primary with a
  full shared edge; the cursor guard is then the only barrier". For 8: "the stage helper
  refuses input while the viewer has the real foreground; the command returns `{"ok": false,
  "error": "the user is using the isolated desktop's viewer", "retryAfter": 2}` at its
  timeout."

### 42. Rows the risk register lacks

- **Severity:** minor
- **Where:** section 10.
- **What's wrong:** Risks raised by findings above have no row, so nothing triggers a change
  of plan when they occur.
- **Evidence (documented absence):** section 10 has R1–R21; none covers these.
- **Fix:** Add (R22 is in finding 22):

  > | R23 | The last real monitor sleeps or is unplugged and Windows makes the hidden monitor primary (finding 8) | H | H | Unplug hidden monitors when no real one is active; S12a in batch 1 | S12a confirms → rule in 3.2 is mandatory before any alpha; stand-in only if apps break while unplugged |
  > | R24 | Guards blind under an elevated foreground window (finding 10) | M | H | Test in S3/S6; hooks in the `uiAccess` helper | Blind → helper is mandatory, per-machine install only |
  > | R25 | Desktop Duplication unavailable while locked or during UAC prompts (finding 14) | H | M–H | Re-create on desktop switch; `PrintWindow` fallback; isolated desktop while locked | Nothing captures while locked in display mode → `automatic` prefers isolated when the console is locked |
  > | R26 | A Windows release of Backstage breaks the Mac's update feed or changes the shipping Mac product (finding 1; phase 2a moves `Skill.swift`) | M | H | Separate feeds until unified; Mac suites must pass before any Windows tag | A Mac copy fails to find its update → unpublish, fix the feed |
  > | R27 | Windows 11 26H1 (ARM64, new core) behaves differently for the driver, child sessions or emulation (finding 7) | M | M | Test on 25H2 and 26H1 from S0 on | A 26H1-only failure → ARM64 support is stated per release |
  > | R28 | Per-user steps run in the wrong profile; a second user has no task or hooks (finding 16) | M | M | Daemon does per-user setup at first run | None |

---

## Nits

### 43. IddCx 1.11 exists

- **Severity:** nit
- **Where:** section 4.5 line 1011.
- **What's wrong:** The cited page lists IddCx 1.11 (0x1B00: "Add D3D12, DisplayID only,
  atomic I2C…"). Building against 1.10 is still right for a 24H2 floor.
- **Evidence (documented):** https://learn.microsoft.com/en-us/windows-hardware/drivers/display/iddcx-versions
- **Fix:** Append to the Driver row: "IddCx 1.11 (0x1B00) exists; nothing in it is needed."

### 44. The week-1 Codex pipe probe is in the summary but not in phase 0

- **Severity:** nit
- **Where:** summary lines 42 and 78–79; phase 0 table; S11 line 1109 (batch 2).
- **What's wrong:** The summary schedules the probe in week 1 "as part of S11"; S11 is in
  batch 2 (weeks 7–10) and phase 0's table has no such item.
- **Evidence (documented):** the plan's text.
- **Fix:** Add to phase 0: "0.12 | Probe: from a command run by Codex in each Windows sandbox
  mode, open a named pipe whose DACL names only the user; then with the rule of finding 6 |
  Engineer | Half a day | 2b, 2j".

### 45. "BKS" as the EDID manufacturer ID

- **Severity:** nit
- **Where:** driver table line 373.
- **What's wrong:** EDID manufacturer IDs are three-letter PNP IDs from a public registry.
  "BKS" may belong to someone.
- **Evidence (unverified).**
- **Fix:** Add: "Check the UEFI Forum's PNP ID list; register an ID or pick an unassigned
  one before the driver is first signed (the ID can't change later without losing saved
  layouts)."

### 46. "Every concrete restriction is about Windows Update"

- **Severity:** nit
- **Where:** R2 line 1895; line 2073.
- **What's wrong:** The attestation section also says "Attestation signing only works on
  Windows 10 Desktop and later", and the page says Windows Server 2016 and later "doesn't
  accept attested device and filter driver signing submissions".
- **Evidence (documented):** https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/driver-signing-offerings
- **Fix:** "…though the concrete restrictions are about Windows Update, Windows Server and
  special binaries (ELAM, Windows Hello), none of which applies here."

### 47. `set BACKSTAGE_SHOW=1 && <cmd>`

- **Severity:** nit
- **Where:** section 2.3 line 201; line 1623.
- **What's wrong:** In cmd, the space before `&&` becomes part of the value (`"1 "`). The hook
  reads the text, so it works, but anything that reads the variable would not see `1`.
- **Evidence (unverified; long-standing cmd behaviour).**
- **Fix:** Recognise and document `set "BACKSTAGE_SHOW=1" && <cmd>` as well, and use that
  spelling in the skill.

### 48. `hookDll` is spelled three ways

- **Severity:** nit
- **Where:** line 243 (`true`/`false`, `settings hook-dll on|off`); line 1838 (`hookDll: off`).
- **What's wrong:** One setting, three spellings; a reader can't tell the file's value type.
- **Evidence (documented):** the plan's text.
- **Fix:** Use `"hookDll": true|false` in the file and `settings hook-dll on|off` on the
  command line everywhere.

### 49. "Six fixtures"

- **Severity:** nit
- **Where:** S4, S5, S10, 2d; section 8.3.
- **What's wrong:** 8.3 lists seven fixtures (Win32, WPF, WinUI 3, Electron, Qt 6, Flutter,
  hostile). The spikes' pass lines ("five of six") don't say which six.
- **Evidence (documented):** the plan's text.
- **Fix:** "the six framework fixtures (not the hostile one)".

### 50. Citations a reader can't follow

- **Severity:** nit
- **Where:** `[N9b]` line 1914, `[N9c]` line 2072; "the brief" at lines 1250, 1429, 1934,
  2057, 2068; [N72] out of order in the source list.
- **What's wrong:** The source list has one `[N9]` with parts (a) to (c). "The brief" is not
  a document the reader has.
- **Evidence (documented):** the plan's text.
- **Fix:** Write `[N9 (b)]`, `[N9 (c)]`. Replace "the brief" with what it was ("the user's
  instructions for this plan") or cite the underlying source.

---

## Checked and found correct (don't change these)

Read today at the primary source unless marked.

**Driver and signing**
- The ARM64 rule and its quote: "editions for architectures other than x86 and amd64 require
  catalog files… signed by WHQL" (PnP device installation signing requirements; it is a Note
  that begins "Some editions of Windows may require").
- Attestation quotes: "For testing purposes only…", "supports Windows Desktop kernel mode and
  user mode drivers", "indicates that Windows trusts the driver", "can't be published to
  Windows Update for retail audiences", "Sign the CAB file with your EV certificate".
- Registration: "You only need the certificate to register… You don't need to sign your driver
  with it"; the questionnaire sentence; the four agreements; a free Entra directory. No fee is
  stated. No registration pause is stated.
- IddCx: the `DeviceGroupId` INF line for 1.9 and later; 0x1A80 is IddCx 1.10 ("Windows 2024").
- Artifact Signing: no EV certificates; three-day certificates.

**Isolated mode**
- Child sessions: "one active and connected child session", the smart-card exception, "cannot
  be locked", `ConnectToChildSession` through `IMsRdpExtendedSettings`; the
  `WTSEnableChildSessions` page states no privilege.
- Power Automate: administrator rights to enable; Home unsupported; the PIN, startup-apps,
  clipboard, Office, restart, Entra and credential-delegation sentences are quoted exactly.
- UiPath: Home unsupported; PIN works only the first time.

**Capture**
- Desktop Duplication: four processes per session; fails while the session is disconnected.

**Toolchain**
- Crate versions on crates.io: `windows` and `windows-sys` 0.101.0 (30 Nov 2026),
  `uiautomation` 0.25.3, `wasapi` 0.28.0, `windows-capture` 2.0.1, `interprocess` 2.4.11,
  `tokio` 1.54.1.
- Inno Setup 7.1.1 (28 Oct 2026). WinSparkle 0.9.4, with ARM64 and EdDSA support.
- GitHub runners: `windows-latest` is Windows Server 2025; `windows-2022`; `windows-11-arm`.

**Agents**
- Claude Code: exec form (`command` + `args`, no shell, needs a real executable on Windows);
  `onFailure` (needs v2.1.295 or later; worth a line in `install`); default timeout 600 s;
  the `Bash|PowerShell` matcher; "PowerShell started no program"; the PowerShell tool is on
  automatically without Git Bash and by default with it for claude.ai and Console accounts;
  "Claude treats PowerShell as the primary shell"; a command that times out moves to the
  background; the JSON deny shape.
- Codex: `%USERPROFILE%\.codex\hooks.json`; `commandWindows`; matcher `Bash`; the trust
  sentence; the three sandboxes and their quoted descriptions; "private desktop".
- Cursor: `cursor.com/docs/hooks` returns 308 to `docs.grok.com/build/agents-window/hooks`;
  PowerShell on Windows; "Invalid JSON… blocks the action"; fail-open by default;
  user hooks run from `~/.cursor/`.
- Grok: the README's "best-effort" and "not currently tested" wording; the install command.
- OpenCode: v1.19.6 carries "Latest"; v2.4.3 is the newest tag.

**Against the repo**
- Every command, alias and option in `Util.swift`'s table and `main.swift`'s help has a row in
  sections 2.1–2.3; every hidden command has a row in 2.6; every menu item in
  `StatusMenu.swift` has a row in 2.4 (the behaviours in finding 26 aside).
- The OpenCode plugin uses `ctx.permission.hook("evaluate", …)` and tests
  `event.action !== "shell"` (`Agents.swift:615–616`). Session variables
  (`Session.swift:117`), tool names (`Agents.swift:9`), hook timeout 5, the ownership comment
  (`Agents.swift:447`), the 15 s ring (`Audio.swift:15`), display slots 1–8
  (`Display.swift:62`), the CHANGELOG 1.5.0 and README watchdog quotes.

**Arithmetic**
- Phase efforts sum to 54–65. Spike days sum to 26 + 16 = 42. The steps of phases 3 and 6 sum
  to their ranges. Cost totals match their rows.

## Not checked (silence here is not confirmation)

- The two audio measurements [N33] and everything in section 3.4 that rests on them.
- The winget validation quotes [N55, N56], Scoop [N57], WiX [N46], Velopack [N50].
- Prices [N36, N38, N58, N59] and the 460-day certificate limit [N41].
- UTM's Secure Boot firmware [N5], the Detours issues [N27], the MXC repository [N12], the
  agent workspace page [N13], SmartBear [N14], Sunshine [N31].
- The quotes from "About multiple display monitors" [N21] and `SetDisplayConfig` [N22] (I took
  them from the research report, which marks them documented).
- `about_pwsh`'s exit-code text [N69] (it matches what I know of PowerShell; not re-read).
- The Claude Code sentence "A hook that matches only `Bash` never fires there": I read the
  first third of the hooks page and did not find it; it may be further down.
- Everything the plan takes from the agents' source code: shell selection order, job objects,
  `CODEX_THREAD_ID`, `OPENCODE_SESSION_ID`, Grok's tool names and hook file forms.
- The "Cursor is now Grok Build" banner (the hooks page I fetched has none).
- Smart App Control pages [N37]; the study's claims beyond those quoted in the plan.

## Sources

Fetched 1 December 2026.

- Microsoft, PnP device installation signing requirements (3 Mar 2022; updated 18 Jul 2025). https://learn.microsoft.com/en-us/windows-hardware/drivers/install/pnp-device-installation-signing-requirements--windows-vista-and-later-
- Microsoft, Attestation sign Windows drivers (15 Jul 2025; updated 14 Apr 2026). https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-attestation
- Microsoft, Driver signing options (23 Mar 2026). https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/driver-signing-offerings
- Microsoft, Register for the Hardware Developer Program (11 Aug 2026). https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/hardware-program-register
- Microsoft, Get product data: operating system codes (12 Sep 2024; updated 19 May 2026). https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/get-product-data
- Microsoft, IddCx versions (1 Apr 2026) and IddCx 1.9 updates (11 Aug 2022). https://learn.microsoft.com/en-us/windows-hardware/drivers/display/iddcx-versions , https://learn.microsoft.com/en-us/windows-hardware/drivers/display/iddcx1.9-updates
- Microsoft, Child sessions (31 May 2018; updated 13 Mar 2025). https://learn.microsoft.com/en-us/windows/win32/termserv/child-sessions
- Microsoft, WTSEnableChildSessions. https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsenablechildsessions
- Microsoft, IMsRdpExtendedSettings::Property (24 Oct 2025; updated 14 Apr 2026). https://learn.microsoft.com/en-us/windows/win32/termserv/imsrdpextendedsettings-property
- Microsoft, Run a desktop flow in picture-in-picture (20 Feb 2026; updated 24 Aug 2026). https://learn.microsoft.com/en-us/power-automate/desktop-flows/run-desktop-flows-pip
- UiPath, Picture-in-Picture known issues and limitations. https://docs.uipath.com/assistant/standalone/2021.10/user-guide/pip-known-issues-and-limitations
- Microsoft, IDXGIOutput1::DuplicateOutput. https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgioutput1-duplicateoutput
- Microsoft, Artifact Signing FAQ (17 Nov 2026). https://learn.microsoft.com/en-us/azure/artifact-signing/faq
- Microsoft, Windows 11, version 26H1 (support page, via search) and "What to know about Windows 11, version 26H1". https://support.microsoft.com/en-us/servicing/os/windows/2026/02/windows-11-version-26h1 , https://techcommunity.microsoft.com/blog/windows-itpro-blog/what-to-know-about-windows-11-version-26h1/4491941
- libwdi issue 289, "Windows 11 on ARM64 Support" (secondary). https://github.com/pbatard/libwdi/issues/289
- Claude Code docs: hooks (first 100,000 characters), tools reference. https://code.claude.com/docs/en/hooks , https://code.claude.com/docs/en/tools-reference
- Codex docs: hooks, Windows sandbox, rules. https://learn.chatgpt.com/docs/hooks , https://learn.chatgpt.com/docs/windows/windows-sandbox , https://learn.chatgpt.com/codex/rules
- Grok Build docs (formerly Cursor's): hooks. https://docs.grok.com/build/agents-window/hooks (reached by a 308 redirect from https://cursor.com/docs/hooks)
- Grok Build repository README. https://github.com/xai-org/grok-build
- OpenCode releases. https://github.com/anomalyco/opencode/releases
- crates.io API for `windows`, `windows-sys`, `uiautomation`, `wasapi`, `windows-capture`, `interprocess`, `tokio`. https://crates.io/api/v1/crates/windows
- Inno Setup downloads. https://jrsoftware.org/isdl.php . WinSparkle releases. https://github.com/vslavik/winsparkle/releases
- GitHub, actions/runner-images README. https://github.com/actions/runner-images
- The repository at 1.5.1: `Sources/backstage/{main,Util,Settings,StatusMenu,Agents,Session,Daemon,Launch,AutoSend,Capture}.swift`, `Sources/BackstageInaudible/inaudible.c`, `Tools/make-app.sh`, `Tools/release-app.sh`, `README.md`, `docs/USAGE.md`, `CHANGELOG.md`.
- `/tmp/bs-hook/windows-research-2026-12-01.md` (the research report; cited by its section numbers).
