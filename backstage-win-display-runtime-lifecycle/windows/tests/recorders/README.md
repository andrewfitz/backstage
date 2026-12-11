# Phase 0 observation recorders

These test executables run independently of Backstage in the signed-in, interactive
Windows 11 test desktop. Run them inside the dedicated test guest with controlled
windows, test input and audio. Standard output is newline-delimited JSON during
recording. Redirect it to a file if a harness needs to keep evidence. Startup and
capture failures go to standard error and produce a nonzero exit code.

## Build

From an EWDK developer command prompt configured for the guest's target architecture,
run `windows\tests\recorders\build.cmd`. It uses the EWDK's C++ compiler and Windows
SDK libraries. The four executables are in `windows\tests\recorders\build`.
Run the recorder executables in the Windows guest's signed-in desktop session.

## Record

Examples below use PowerShell in the recorder directory. The first argument is
the recording duration in seconds. When coordinating across processes, wait for
each recorder's `ready` record before performing the relevant fixture action.
Require exit code zero and a final `done` record before accepting evidence.

| Recorder | Example | Evidence |
| --- | --- | --- |
| Pixels | `.\build\pixels.exe --list`, then `.\build\pixels.exe 20 DISPLAY1 DISPLAY2 > pixels.jsonl` | Enumerate attached outputs and supply every user output explicitly. Use the pre-test desktop inventory to identify user outputs after Backstage adds its own display. Each desktop image update reports exact BGRA-derived counts for `#EA34B9` and `#24C78F`, the output, dimensions, presentation QPC and DXGI frame metadata. Pixel data stays in memory. |
| Events | `.\build\events.exe 20 $fixturePid > events.jsonl` | Window create, destroy, show, hide and location events from the selected fixture process. Foreground events reveal whether the new foreground window belongs to that fixture. Cursor observations report whether position, shape or visibility changed without recording coordinates or shape data. |
| Keys | `.\build\keys.exe 20 > keys.jsonl` | Visible test window. Focus it manually before the test interval of interest. Its message handler records virtual key, scan code, key direction, repeat count and extended-key flag from key messages delivered while the test window is focused. |
| Audio | `.\build\audio.exe 20 440 > audio.jsonl` | WASAPI loopback attempts every active render endpoint present at startup. Output contains per-endpoint sample and detection counts, discontinuities and peak amplitude at the selected frequency. Endpoint indexes are local to the run. Audio samples are analyzed in memory and discarded. |

The event recorder requires the fixture PID. For launch-time window evidence,
register it using the PID before the fixture starts creating windows, if the
fixture or harness can wait at startup. WinEvents carry a 32-bit system tick
timestamp. Cursor changes are sampled, so brief movement between samples can be
missed.

For a case with a run nonce, pass it as the third argument after the duration
and PID. The recorder opens the fixture process, reads its Windows creation
time and holds the handle for the recording. The `ready` and `done` records
contain `fixture_pid`, `fixture_birth_100ns`, `run_nonce` and monotonic `qpc`
bounds for comparison with the caller's action timestamps. The nonce is 32
lowercase hexadecimal digits. An exited fixture invalidates the recording. In
this mode, both boundary rows include the foreground HWND and PID. Foreground
callbacks carry the expanded system uptime of the event, the callback's uptime
and QPC, and the originating thread ID.

For a test that needs to correlate foreground transitions with focused key
delivery, start `keys SECONDS RUN_NONCE` and wait for its `ready` record. Then
start `events SECONDS FIXTURE_PID RUN_NONCE SINK_PID` with the same nonce and
the PID from the key sink's `ready` record. Give the key sink enough time to
outlast the entire event recording. Match both recorders' sink PID, creation
time and window handle at their boundaries.

The key sink adds `run_nonce`, `qpc`, `sink_pid` and `sink_birth_100ns`
to both boundaries and reports the same `window` in each. Key rows add a
QPC timestamp sampled inside the focused test window's message handler.
This mode accepts only the E8 test keys `A`, `S`, `D`, `F`, `J`, `K`
and `L`. Any other focused key ends the recording with a generic stream
error. The recorder omits that key from the stream.

The event recorder holds both process handles, finds the sole
`BackstageTestKeySink` window owned by the sink process, and fails if either
process or the sink window goes away during acquisition. Its boundary rows
carry both process identities, `sink_window`, `fixture_foreground` and
`sink_foreground`. Foreground rows add `run_nonce`, `sink` and the QPC
timestamp sampled in the callback. A fixture foreground row also carries
its `fixture_window`. The existing `tick32_ms` field is the system event
timestamp. Callback delivery can lag it.

The event recorder samples its initial foreground state before its
`ready` QPC bound and drains queued events before sampling the final
foreground state and emitting `done`. Its `done` QPC bound is taken
before this final drain. Read both streams through EOF and require exit
code zero and their final `done` records before accepting the evidence.

## Private E3 finish profile

For a protected repeat pilot that owns both processes, opt in with
`keys SECONDS RUN_NONCE --finish-stdin` and
`events SECONDS FIXTURE_PID RUN_NONCE SINK_PID --finish-stdin`. Supply one
inherited stdin pipe per recorder. Wait for both `ready` lines, then send
exactly `finish RUN_NONCE` followed by LF or CRLF when that recorder's work
is complete. Keep the pipe open until the original process exits.

Finish the event recorder while the exact sink and fixture are still live.
It drains delivered WinEvents before its final QPC and foreground sample.
Read through both streams' EOF, require each matching `done` record and join
each retained process handle with exit code zero. The key recorder keeps
the same owned, focused-window key filter. An early EOF, a foreign nonce,
a malformed signal or an elapsed deadline produces a failed recording.

`SECONDS` is a hard cutoff of 1 through 1,800 seconds in this test profile.
The 30-minute ceiling bounds the pilot. Full E3 repeat duration still needs
native measurement. Timed mode retains its 1 through 600 second limit.

Run the portable finish-line test with a C++20 compiler from this directory.

```sh
c++ -std=c++20 test_finish_input.cpp -o /tmp/test_finish_input
/tmp/test_finish_input
```

## Check coverage in the guest

1. Confirm the display names and desktop rectangles with `pixels --list`. Record
   the selected outputs and wait for an initial `frame` on each before the flash
   check. Trigger a visible fixture flash and verify an
   expected reserved-color count on at least one recorded frame for that output.
   The [Win32 fixture](../../fixtures/win32/README.md) has an isolated
   `--one-frame-flash` positive control that displays only the reserved marker.
   Use the fixture's known occupied pixel area to distinguish a flash from
   incidental pixels. Repeat with Backstage's hidden run. Multi-frame
   accumulation (`accumulated > 1`) can conceal a brief flash, and `masked: true`
   marks a frame with protected content. Treat missing baseline coverage and
   gaps during the action as inconclusive. Re-list outputs if display topology
   changes. The duplication run fails if DXGI reports capture loss.
2. With `events`, move and focus the fixture, move the guest cursor, then move
   focus away. Verify the corresponding fixture and cursor records. For a
   negative check, keep guest interactions idle except for the operation under
   test and compare the resulting records.
3. With `keys`, focus the sink and press a known test key. Verify its press and
   release. Then move focus to another fixture and press the same test key.
   Verify the sink records only the pair it received while focused.
4. With `audio`, play a known fixture tone at the chosen frequency and confirm
   `tone_windows > 0` on its routed endpoint. The shared fixtures use 440 Hz.
   The detector accepts integer frequencies from 300 through 8000 Hz.
   It checks approximately 20 ms of signal
   per window and requires at least 0.02 full-scale tone amplitude and four
   times the amplitude at both neighboring frequencies (±100 Hz). Use a stable
   tone and keep all other render activity off in the guest. Then repeat in the
   muted case and compare the results. A quiet endpoint can deliver no packets.
   Use a positive control on the same route and account for discontinuity or
   endpoint changes before interpreting a zero count.

API references: [Desktop Duplication](https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/desktop-dup-api),
[WinEvents](https://learn.microsoft.com/en-us/windows/win32/winauto/registering-a-hook-function),
[WASAPI loopback](https://learn.microsoft.com/en-us/windows/win32/coreaudio/loopback-recording).
