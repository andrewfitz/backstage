# Protected E3 cursor pilot host operator

The operator permits baseline one and guarded smoke two on an independently pinned disposable ARM64 clone. The shared transport key and host-only journal key are different for each phase. Only a verified baseline with completed protected installer teardown can unlock guarded smoke. An attempted dispatch consumes its phase. Stage version 3 also pins the exact guest Windows build and update revision, so every pilot receipt is bound to one servicing build. The native ARM64 baseline passed on a previously sealed build. The guarded smoke was interrupted before the host claimed a motion, and full E3 qualification remains open.

## Stage the host inputs

Work in the repository root and keep all operator state, manifests, and copyout files under a private directory owned by the user. Use absolute physical paths and owner-only permissions for state and receipt files. Record SHA-256 values through the approved staging procedure and retain them independently of the copied files.

Create `operator-stage.json` with the following exact fields. Replace every bracketed placeholder with the real protected artifact or independently verified clone pin.

```json
{
  "version": 3,
  "windowsBuild": "<guest CurrentBuildNumber.UBR, such as 26100.9974>",
  "guestUuid": "<canonical lowercase UUID>",
  "launcherPid": 12345,
  "bundle": "<absolute verified UTM bundle path>",
  "disk": "<absolute verified clone qcow2 path>",
  "socket": "<absolute private e3-<clone nonce>.qmp path>",
  "socketDevice": 1,
  "socketInode": 12345,
  "operatorRoute": {"path": "<absolute private typed route record>", "sha256": "<approved operator route SHA-256>"},
  "rawMouseDeviceSha256": "<independently observed RawInput mouse device SHA-256>",
  "artifacts": {
    "bootstrap": {"path": "<Start-ArmE2Verified.ps1>", "sha256": "<approved bootstrap SHA-256>"},
    "archive": {"path": "<protected installer input ZIP>", "sha256": "<approved installer ZIP SHA-256>"},
    "e3Archive": {"path": "<protected E3 cursor input ZIP>", "sha256": "<approved E3 ZIP SHA-256>"}
  },
  "runs": {
    "baseline-1": "C:\\Program Files\\Backstage-E2-e3-pilot-baseline1",
    "guarded-smoke-2": "C:\\Program Files\\Backstage-E2-e3-pilot-guarded2"
  }
}
```

Use the already approved UTM launcher PID and the exact private socket device and inode. A host-local `stat -f '%d %i' <socket>` reports those two numbers without opening QMP. The broker independently checks the UTM launcher executable, owner, disk, clone UUID, peer, socket and relative QEMU HID mouse before dispatching. The private route record uses the existing `e3_courier.py` schema with `bundle`, `disk`, `socket`, `vmUuid`, `nonce`, `launcherPid`, `sshWrapper`, and `sshWrapperSha256`. The stage and route must identify the same clone.

Read `windowsBuild` independently from the guest's `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion` `CurrentBuildNumber` and `UBR` values, joined with a dot. The operator accepts only build 26100 or newer with no leading zeros. Version 2 stages and their state no longer load, so start a fresh pilot lineage after upgrading.

Keep the site-specific SSH wrapper outside the source tree. Its `--e3-loopback-forward LOCAL_PORT GUEST_PORT` mode must accept just those two ports and use the independently pinned guest account, SSH identity, and host key. It must forward only from and to IPv4 loopback and run without a remote shell or terminal. The broker verifies the wrapper owner, mode, and SHA-256 immediately before launching it.

The portable source takes the mouse device pin from the protected stage and per-phase grant. Set it from prior independently recorded native RawInput evidence. A new package requires its own archive and bootstrap pins. Substitute the exact worker archive SHA-256 for the pilot seal marker in `Start-ArmE2Verified.ps1` and independently pin the resulting bootstrap and installer archive. The earlier private seal does not identify the portable source.

```sh
operator=windows/tests/spikes/display/e3_host_operator.py
python3 "$operator" prepare "$state" "$stage_manifest" "$stage_sha"
```

For each phase, `$state/<profile>/guest-grant.json` is the sole secret file to transfer into the trusted, administrator-owned Windows Program Files launcher directory using the approved protected staging procedure. Project only that exact file into the guest and grant it read access required by the protected launcher. Never copy `transport.key`, `host-journal.key` or the full state tree. Keep grant bytes and credential contents out of command-line arguments and logs.

Invoke the independently pinned protected guest bootstrap on the approved guest with the existing guest identity, EWDK, wide geometry, and artifact pins. Supply the corresponding `-RunDirectory`, `-E3Cursor`, `-E3CalibrationMode lease-edge-64-guarded-reset`, `-E3PilotMode cursor-repeat-baseline-1`, `-E3PilotGrant <protected guest grant path>` and `-E3PilotWindowsBuild <stage windowsBuild>`. The bootstrap, the elevated installer and the limited console worker each refuse a different build. The installer and all three console phases report the build they observed. Start the guarded profile only after baseline verification and use `cursor-repeat-guarded-smoke-2` for it.

## Authenticate readiness and dispatch once

Copy out the single bounded `<RunDirectory>\console\E3Cursor\loopback-ready.json` through the approved protected read-only copyout. Pin its SHA-256 from that transfer. The ready envelope binds the host nonce from the secret grant, the exact phase and count, the observed Windows build, the loopback port, the live UUID and lease nonce, and both owned process IDs, creation times, window handles and window threads.

```sh
python3 "$operator" dispatch "$state" "$stage_sha" baseline-1 \
  --ready "$ready" --ready-sha256 "$ready_sha" --dry-run
python3 "$operator" dispatch "$state" "$stage_sha" baseline-1 \
  --ready "$ready" --ready-sha256 "$ready_sha"
```

Dry run checks stage structure, bytes and signatures and leaves no claim. Live dispatch adds the local VM proof and commits a private one-use claim before calling the fixed broker. The only forwards are host `55231` to guest `54231` and host `55232` to guest `54232`. Both endpoints use IPv4 loopback. The broker uses a host-key-pinned SSH connection without a shell. Baseline one waits 35 ms after the authenticated arm, then checks the deadline and live route immediately before motion so the native RawInput message can fall on a later Win32 clock tick. If the phase stops with a claim and no verified receipt, preserve the state and use the protected recovery procedure.

## Verify joined guest evidence

After the entire protected installer exits, fetch the bounded native `console\E3Cursor\result.json`, `console\E3Cursor\loopback-wire.jsonl`, and elevated `protected\result.json` using the protected copyout. Fetch `console\E3Cursor\baseline-raw-input.json` for baseline only. Preserve their independently recorded hashes. The host operator authenticates the signed native completion, its Windows build and the exact guest transcript, matches it to the separate host-only journal, compares the guest result against the installer-archived result, requires the installer and every console phase to report the staged build, and requires restored installer, fixture and display state. Guarded smoke dispatch also requires the verified baseline to carry the same build. The baseline also requires a guest RawInput packet within the exact signed grant and crossing interval.

```sh
python3 "$operator" verify "$state" "$stage_sha" baseline-1 \
  --result "$guest_result" --result-sha256 "$guest_result_sha" \
  --wire "$guest_wire" --wire-sha256 "$guest_wire_sha" \
  --installer-result "$installer_result" --installer-result-sha256 "$installer_result_sha" \
  --baseline-raw-input "$baseline_witness" --baseline-raw-input-sha256 "$baseline_witness_sha"
```

Repeat the grant, readiness, dispatch, and verification steps with `guarded-smoke-2` after verified baseline. Omit both baseline witness options for guarded smoke. Keep `verified.json`, the independent guest copyout and the host broker evidence for each phase. Raw per-process evidence is still required for any higher-level E3 review.

## Recover guarded smoke after a clone restart

If the clone restarts before any guarded claim, retain the original operator state and the verified baseline. Independently pin a replacement stage manifest with the current launcher and private monitor route. Keep the original clone UUID, bundle, disk, Windows build, RawInput pin, protected run directories, and artifact digests. Retain both manifests and their independent SHA-256 records. If the interrupted installer created any tasks, processes, devices, packages, or certificates, reconcile those against the protected evidence before starting guarded smoke.

Run only the guarded installer with the original guarded grant and the newly pinned launcher. Use the original `state` and `stage_sha` for readiness, dispatch, and joined verification. Supply the replacement manifest only to guarded dispatch and use both options during its dry run and live invocation.

```sh
python3 "$operator" dispatch "$state" "$stage_sha" guarded-smoke-2 \
  --ready "$ready" --ready-sha256 "$ready_sha" \
  --recovery-stage "$replacement_stage" --recovery-stage-sha256 "$replacement_stage_sha"
```

The recovery uses the original guarded claim and consumes it exactly once. The claim records the replacement manifest digest. The joined verification still requires an independently completed guarded installer and teardown. This procedure uses the earlier physical baseline and avoids another baseline package installation after recovery. The guarded installer still stages its own package.
