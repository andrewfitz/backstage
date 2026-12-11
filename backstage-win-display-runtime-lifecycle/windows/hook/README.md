# Cooperative Windows developer hook

An opted-in fixture starts this DLL on its own GUI thread before it creates any
windows. The hook places new top-level windows on the selected secondary monitor,
vetoes activation, and applies the fixture's taskbar policy. It releases that
policy on the same thread and restores style bits it can still attribute to the
hook. The launcher owns process lifetime, the display lease, and placement after
release. [Win32 CBT callback](https://learn.microsoft.com/en-us/previous-versions/windows/desktop/legacy/ms644977(v=vs.85))

## Launcher contract

1. Verify the opted-in build and its matching DLL as trusted fixture artifacts.
   Start that executable suspended in the user's interactive session. Confirm
   the process image and native machine using the retained process handle and
   assign it to its own kill-on-close job before it runs.
2. Pass only the two fixture endpoints of the anonymous command and reply pipes
   via `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`. Set `BACKSTAGE_FIXTURE_HOOK_V1` in
   this launch's environment to the command-read and reply-write handles in hex,
   separated by `:`. Retain the opposite ends and close the parent's copies of
   the fixture endpoints. Reserve this environment setting for the launcher.
3. Send `wire::Request` with the verified secondary monitor bounds, process ID,
   creation `FILETIME`, machine, taskbar flag, and a fresh random 128-bit capability.
   Resume the fixture and require a matching `wire::Response` in the `Ready`
   phase before attributing any hook behavior to the launch.
4. Send the `RELEASE` byte on the same command pipe. Wait for a corresponding
   `Released` response before releasing the job or moving its windows. A failed
   or missing response leaves the controller responsible for that job.

The fixture consumes the environment setting and clears inherit flags on both
endpoints. Each opted-in child requires its own verified launch identity and new
endpoints. A child cannot use its parent's acknowledgment. The DLL checks its
current process identity independently. Its callbacks operate on the calling
GUI thread. [Windows architecture detection](https://learn.microsoft.com/en-us/windows/win32/api/wow64apiset/nf-wow64apiset-iswow64process2)

The `wire` module defines version 1 as fixed little-endian records, 64 bytes for
startup and 56 bytes for each acknowledgment. The response includes the process
identity, capability, phase, and QPC sample. The native fixture records its own
first-window QPC so the test can compare both events.

## Scope and evidence

- Native x64 and ARM64 are the two build targets. The protocol rejects emulated
  processes and unsupported machines. The normal daemon currently uses tier 2.
- The test checks hidden Win32 window placement and Win32 style readback using a
  single independent controller. Explorer taskbar and Alt-Tab behavior, visible
  first frames, activation on a live desktop, multi-threaded fixtures, audio,
  and owned children need separate measurements before claiming containment.
- The DLL handles application window position messages while enabled. Calls that
  bypass those messages and changes to display topology still require the
  launcher's display and window guards.
- `cargo test --locked` runs portable checks. The [native fixture instructions](examples/README.md)
  cover Windows integration with a disposable desktop and a verified secondary
  display. E13 remains open pending measurements on the production display path.
