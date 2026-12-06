# Ordinary guarded E3 10,000 host operator

This operator admits exactly 10,000 guarded cursor trials on the existing disposable ARM64 recovery clone. It requires completed and independently verified baseline one and guarded smoke two receipts from the same protected host stage. An incomplete, failed, or missing pilot receipt blocks the full phase. Only ordinary guarded cursor behavior is in scope.

## Staging lineage

Keep the pilot state and full stage in separate owner-only directories. Start with the version 3 stage schema from the [pilot host operator](E3HostOperator.md), including the independently pinned `operatorRoute`, `rawMouseDeviceSha256` and `windowsBuild`. Supply the independently verified hashes and absolute paths of the new protected bootstrap and its two input archives. The unsigned driver DLL, INF and control contract inside the main ZIP must match the pilot bytes exactly.

Replace the pilot `runs` object with one `run` string for a fresh direct child of `C:\Program Files`, such as `C:\Program Files\Backstage-E2-e3-pilot-full-unique-token`. Add three exact fields.

| Field | Value |
|---|---|
| `pilotState` | Absolute path to the previously authenticated host pilot state |
| `pilotStageSha256` | Independently recorded SHA-256 of the pilot's exact `stage.json` |
| `pilotVerified` | An object with `baseline-1` and `guarded-smoke-2` keys and the independently recorded SHA-256 of each phase's `verified.json` |

The operator reauthenticates those receipts and their host journals. Clone, launcher, QMP socket device and inode, operator route, RawInput device pin and Windows build must match the same stage for both pilots and the full run. Both verified pilot receipts must record that build. A guarded smoke recovered on a replacement launcher is ineligible for the full run. Both pilot identities must retain the same wide geometry. Baseline must have verified the pinned RawInput witness. Guarded smoke must have verified two native callbacks and complete installer teardown.

Build and independently pin a version 3 package. Include `e3_repeat_streams.py` in the full worker ZIP, substitute its archive SHA-256 for `__E3_FULL_WORKER_SHA256__` in the bootstrap, and retain the independently pinned pilot worker SHA-256 for the pilot marker. The earlier private package and stage receipts have their own lineage.

```sh
operator=windows/tests/spikes/display/e3_full_operator.py
python3 "$operator" prepare "$state" "$stage_sha" "$full_stage"
```

Transfer only `$state/guest-grant.json` through the protected grant helper. The only approved ordinary guest mode is `cursor-repeat-guarded`. Prepare native Windows PowerShell parsing and the staged copyout through the approved protected launcher before starting the guest worker.

Use the authenticated pilot launcher parameters with the two full-run ZIPs, the full bootstrap and its archive pin, the full stage's fresh run directory, `E3PilotMode = 'cursor-repeat-guarded'` and `E3PilotWindowsBuild` set to the stage `windowsBuild`. Set `E3PilotGrant` to the staged owner-protected `e3-pilot-guarded-<unique-token>.json`. Use process-scoped `RemoteSigned` with Windows PowerShell 5.1. Parse the exact staged bootstrap, grant and copyout helpers, both installer ZIP scripts, and the rendered launcher on that interpreter before running protected tasks.

## Authenticate the live phase

Use the exact bounded native ready receipt and its independently recorded SHA-256.

```sh
python3 unpack_e3_pilot_copyout.py Ready guarded "$operator_nonce" "$ready_stdout" "$ready_dir"
ready="$ready_dir/loopback-ready.json"
python3 "$operator" dispatch "$state" "$stage_sha" --ready "$ready" --ready-sha256 "$ready_sha" --dry-run
python3 "$operator" dispatch "$state" "$stage_sha" --ready "$ready" --ready-sha256 "$ready_sha"
```

The route-pinned SSH wrapper forwards host IPv4 loopback `55233` to guest IPv4 loopback `54233` using its dedicated forward mode. The full stage requires fresh run and lease nonces. Before opening SSH or QMP, the host durably claims this one attempt in the full state and the existing pilot lineage. An uncertain abort consumes the attempt.

After each authenticated grant, the broker checks the exact QMP peer, socket, status, name, and known relative HID route before dispatching only `[-8,0]`. It never reconnects after an authenticated exchange and stops at the first ambiguous motion, receipt, or expiry.

## Verify exact joined copyout

Use the protected manifest and narrow chunk reader to reconstruct the original files. The joined directory contains the three JSON receipts, four recorder JSONL files, four corresponding stderr files, the wire JSONL, and optionally the exact raw `manifest.json` produced by the chunk assembler.

Pass `-Phase guarded` and the matching public `-OperatorNonce` to the protected reader. For a clean joined run, use `-Mode Manifest`, then run `unpack_e3_guarded_copyout.py plan` with the exact manifest envelope, its independently pinned decoded SHA-256, the operator nonce, installer run ID and run nonce. Collect the returned numbered pages with `-Mode Chunk`, `-Role`, `-Offset` and `-ManifestSha256`. Run `unpack_e3_guarded_copyout.py assemble` with the same pins, the page directory and a fresh output directory. For an incomplete or recovery-required run use `-Mode Status` and decode it with `unpack_e3_pilot_copyout.py Status guarded`.

```sh
python3 "$operator" verify "$state" "$stage_sha" --joined "$joined" \
  --manifest "$manifest" --manifest-sha256 "$manifest_sha"
```

The verifier streams all 10,000 trials through the host journal, guest wire, and independent native QPC control and observer streams. It checks one suppressed callback per trial, exact position, clock ordering and computed duration, and sink and foreground recorder coverage. It requires matching native, host and guest p99 below one millisecond plus clean installer, process and lease restoration proof. The signed guest result, the installer and every console phase must report the staged Windows build. The resulting receipt records the ordinary cursor result and leaves `fullE3Qualified` false.
