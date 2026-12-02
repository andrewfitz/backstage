# Phase 6 senses checks

Run the `senses` suite in the dedicated Windows guest using
`BackstageWin32Fixture.exe`. Run it in display and isolated mode. The runner
creates the test profile, tracks the managed fixture and cleans up the session.
Use the [shared live conformance suite](../../../conformance/README.md) for the
other fixture frameworks.

- UI Automation finds the fixture button, password edit and list items, and
  exposes the increment ref in its tree. Invoke by both `press` and `action`,
  and read back the exact counter after each action. Open a secondary window
  through the menu and open and dismiss the modal dialog.
- Capture the fixture window as PNG at the Windows default scale and explicit
  2× scale. Check the PNG stream and dimensions against the response, check the
  common origin and doubled size, and require the marker to change pink, green,
  then pink with the counter. A plain grey, black or white capture fails the
  marker check. Resolve the button's UIA centre into each image through the
  reported origin and scale, then click the corresponding scaled desktop point
  and observe a separate increment for each click.
- Set and read back the edit value. In isolated mode, require real delivery for
  coordinate input, Ctrl+A and Unicode typing, with the final field value
  demonstrating selection replacement. Display mode checks coordinate delivery
  through background routes and text insertion into a cleared field. Posted
  responses must report queued delivery, and the fixture state confirms the
  operation.

## DPI observation

For the 100% and 200% cases, run this same suite once in each separately
prepared guest configuration and collect independent effective DPI for the
display hosting the fixture. Use a per-monitor-DPI-aware observer in the relevant
Windows session. Supply `senses-dpi.json` in the evidence directory for that run.
The suite does not change Windows DPI settings. For example, the display-mode
200% observation uses:

```json
{"mode":"display","expectedDpi":192,"observedDpi":192}
```

Use 96 for 100% and `isolated` for that mode. The observation identifies which
physical DPI setting the live round-trip exercised. The PNG's scale controls
image resampling and is varied independently of display DPI.

## Fixture tone evidence

Use three files in the evidence directory to check a build that supports
guaranteed silent launch in the tested mode. Follow the
[independent audio recorder instructions](../recorders/README.md) in the guest.
Keep the render endpoint inventory and routing stable between runs and all
unrelated playback off. Verify the guest has a usable render endpoint. For
each run, start `audio.exe 20 440`, wait for `ready`, and use the Win32
fixture's **Play Tone** once. Complete the run before accepting `done` and
exit zero. Take the positive control with the ordinary audible fixture. For the
guarded run launch the same fixture through Backstage with `--inaudible`, verify
launch reports `audio: "silent"`, and invoke **Play Tone** on that target.
Confirm the action was delivered during recorder coverage.

Save the control and guarded recorder stdout to `senses-audio-control.jsonl`
and `senses-audio-guarded.jsonl`. Attest the run conditions in
`senses-audio.json`. Record the actual control tone endpoint index and mode.

```json
{
  "mode": "display",
  "fixture": "Backstage Win32 Fixture",
  "action": "Play Tone",
  "sameEndpointInventoryAndRoute": true,
  "allUserEndpointsRecorded": true,
  "bothActionsAfterReadyBeforeDone": true,
  "controlledPlaybackOnly": true,
  "guardedLaunchAudio": "silent",
  "controlRecorderExit": 0,
  "guardedRecorderExit": 0,
  "controlToneEndpointIndex": 0
}
```

The control must detect at least three 440 Hz analysis windows on the documented
endpoint. The guarded run must report zero detections on every user endpoint.
The recorder outputs must be complete, with consistent endpoint counts and no
discontinuities. A quiet guarded endpoint may return zero sample frames. The
check measures the recorder's 440 Hz detection threshold for the fixture's
200 ms tone.

Absent independent DPI or audio evidence produces a partial result for the
respective case. An incomplete audio file set, malformed evidence or failed
positive control fails the suite. The audio evidence covers explicit playback
after launch. First-buffer startup leakage and the later `--audio` measurement
and recording API require separate fixtures or capabilities.
