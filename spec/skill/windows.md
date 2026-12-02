---
name: backstage
description: Launch, test, screenshot and click through Windows GUI apps on a hidden display or an isolated desktop. Use whenever you need to run a GUI executable to verify a build, reproduce a bug, run a UI check, or examine an app. Use backstage show when the user explicitly asks to see the app or when computer-use tools need to reach it.
---

# backstage: use GUI apps without touching the user's screen

`backstage` runs Windows apps on a hidden display or an isolated desktop. Use screenshots
and the accessibility tree to inspect an app and send clicks, typing and menu actions while the
user keeps working.

## First decide: is this for you, or for the user?

**For you: run it hidden with `backstage launch`.** This is the default. It covers anything you
do to check or understand your own work:
- launching an app you just built to confirm it starts, renders, or behaves
- reproducing a bug, smoke testing, or clicking through a flow
- taking screenshots to look at the UI yourself, before/after comparisons
- exploring an unfamiliar app or checking how a system app behaves
- anything where the user said "test", "check", "verify", "make sure", "does it work",
  "debug", "screenshot", "try it", or similar
- any case where you're unsure

**For the user: put it on their screen with `backstage show`.** Only do this when the request is
for *them* to see or use it now: "open it", "show me", "let me see", "pull it up", "launch it
for me", "I want to try it", "demo it", or a final hand-off they asked for. The one other case:
you'll drive the app with computer-use tools that work on the user's screen (below).
- For a hidden-display app, `backstage show --pid P` hands over the running instance.
  For an isolated app it opens the viewer and raises the app there. Add `--relaunch`
  to start a fresh copy on the user's desktop.
- `backstage show <app|file|url>` opens something on the user's screen.
- Use `backstage launch` in place of `start`, `Start-Process`, `Invoke-Item`, `explorer`,
  or running the GUI app's `.exe` directly. The agent hook can block these commands.

**Driving it with computer-use tools?** Tools that screenshot the user's screen and move their
real mouse can't see the hidden display: use `backstage show` (see
[Computer-use tools](#computer-use-tools)).

When you finish hidden work the user might want to see, say so and offer:
"Want me to open it on your screen?" Otherwise don't show it unasked.

## Core loop

PowerShell

```powershell
backstage launch '.\out\MyApp.exe'
backstage screenshot
backstage tree
backstage find --role button --text Save
backstage press w8432.0.3
backstage key ctrl+s
backstage wait --text Saved --timeout 10
backstage quit
```

Git Bash

```bash
backstage launch ./out/MyApp.exe
backstage screenshot
backstage tree
backstage click --ref w8432.0.3
backstage type "hello" --ref w8432.0.5
backstage key ctrl+s
backstage wait --text Saved --timeout 10
backstage quit
```

- **Building first.** Build as usual, then use `backstage launch` on the `.exe`. Pass app
  arguments after `--` and environment variables with `--env K=V`.
- **Seeing:** prefer `tree`/`find` for structure and text, and `screenshot` for visual checks.
  Re-run `tree`/`find` after the UI changes, because refs can go stale.
- **Coordinates.** Inspect `path`, `origin`, and `scale` in the screenshot result. To
  convert image pixels to display points, divide by the reported scale and add the origin.
- **Full-display shots.** Use `backstage window fill` to fill the display, or
  `backstage window size 1280 800` to set a size in points.
- **Acting.** Use UI Automation via `press`, `set`, or `menu` when the app exposes the control.
  Examples of action names are `invoke`, `toggle`, and `expand`. Coordinate input, such as
  `click 412 230`, can reach custom-drawn views. Check the resulting UI after queued input.
- **Several displays.** In display mode, use `launch --display new` when you need a separate
  display, for example for multi-monitor testing or a full-screen window. Move an app with
  `move --display N`, take a full screenshot of your session's apps on that display with
  `screenshot --full --display N`, and remove the extra display with `close-display N`.
- **A window you didn't launch on the display** (one of the user's own apps reopening where it
  last was): the daemon returns it to the user's screen within seconds; `backstage recover`
  does it now. Never `launch` or drive it: it's the user's.
- **Several apps:** commands target your most recent launch. Pass `--pid P` (from
  `launch`/`list`) to be explicit.
- **Sessions.** Each agent session only sees and drives the apps it launched. Use
  `backstage list --all` to identify ownership. `backstage stop` quits your session's apps.
  Reserve `stop --all` for an explicit request to quit apps in every session.
- **Apps the user sent backstage.** Work on them only when asked and select one explicitly
  with `--pid P` or `--app`. Find them with `backstage list --all` under session `user`.
  Use `backstage show --pid P` to give an app back to the user.
- **Subagents.** Give each subagent that launches its own apps a distinct session. Set
  `$env:BACKSTAGE_SESSION = 'unique-name'` in PowerShell or prefix each Git Bash call with
  `BACKSTAGE_SESSION=unique-name backstage …`. If tool calls start fresh shells, set the
  variable in each call.
- **Sound.** Use `launch --inaudible` if a launch must be silent from the start. Check the
  reported audio mode. See [Checking sound](#checking-sound).
- **Output.** Commands such as `launch`, `screenshot`, and `find` return JSON on stdout.
  Use `tree --json` for machine-readable accessibility output. Errors come back as
  `{"ok": false, "error": …}` with exit status 1.

## Which mode am I in?

Check `mode` and `modeReason` in the launch result. Use `backstage status` to see available
modes or `backstage doctor` to diagnose one.

- **Automatic** is the default. Backstage chooses a mode before starting the app.
- **Display** uses a hidden monitor on the user's desktop. UI Automation and posted input
  depend on the app. Use `--mode display` when you need a feature tied to the hidden monitor.
- **Isolated** uses a separate desktop with real input. Use `--mode isolated` to select it
  for a launch. It requires Windows Pro or higher with the child session available.

Use `backstage settings mode automatic|display|isolated` to set the default. Existing apps
stay in their launch mode. A launch with `--strict` requires full containment.
`--strict=windows` also accepts containment of app windows on the hidden display.

If an input command reports `"needs": "real-input"`, use an accessibility action if the
control supports one. If you need real input, save any work, quit the managed instance, and
relaunch with `--mode isolated` if available. Inspect the app before repeating an action
whose delivery was unknown.

## Checking sound

A hooked hidden-display app or an isolated app can be silent from the start. Other apps
may report that muting happened after launch, that audio is attenuated, or that muting is
unsupported. Use `--inaudible` to require silence before an app starts.

When sound measurement is available, opt in with `launch --audio`. Run `backstage audio`
for levels and the clock, `backstage wait --sound` to detect playback, or `backstage audio
record --seconds 5` for a WAV file.

## Computer-use tools

Windows screen tools in the Claude and Codex apps act on the user's desktop. For a
hidden-display app, use `backstage show --pid P` when you need to drive the handed-over app
with these tools. For an isolated app, the same command opens its viewer. Keep using
Backstage's own input commands for hidden work.

## Limits to know

- A hidden-display app can share taskbar and notification surfaces with the user.
  Select isolated mode when the work requires full containment.
- Programs that forward to another instance can fail with `"forwarded": true`.
  Use `backstage list` to confirm what Backstage actually launched.
- Elevated apps are outside the unelevated daemon's control. Starting apps requires
  a signed-in Windows desktop.
- In display mode, `"needs": "display"` can mean the display is suspended. Check
  `backstage status`. An accessibility query can still work if the app is running.
- Use `set` or `type` to enter app text without relying on the user's clipboard.
- Use `backstage quit` when you finish with an app.
