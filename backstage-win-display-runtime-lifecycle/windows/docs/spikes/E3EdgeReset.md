# ARM recovery E3 edge setup

This host-only kit runs an independently pinned edge diagnostic on the
disposable ARM recovery clone. Preserve the prior same-output result showing
physical 226 → 218 → 225 after symmetric raw HID reports. This edge experiment
uses a separately witnessed guard-disarmed reset instead of a hardware inverse.

Use a new mode-0600 key and private host plan for each protected run. Pin the
approved installer and worker archive digests independently. Prepare the
dedicated guest route separately. [Operator route pin](E3.md#operator-route-pin)

Both one-pixel edge modes use the following motion and geometry.

```json
{
  "mode": "lease-edge-setup",
  "origin": [0, 0],
  "delta": [-8, 0],
  "slotBounds": {"x": -1920, "y": -1079, "width": 1920, "height": 1080},
  "expectedDisplacement": null,
  "maximumPhysicalDelta": 16,
  "installerSha256": "<approved seven-input installer SHA-256>",
  "workerSha256": "<approved edge worker SHA-256>"
}
```

```sh
python3 "$kit/e3_edge_reset_host.py" \
  --run "$protected_run" --route-pin "$private_route_pin" \
  --seal-key "$private_seal_key_file" \
  --plan "$private_host_plan" --evidence "$fresh_host_evidence"
```

Start the courier first. Dispatch the exact protected installer with matching
`E3CalibrationMode`, `E3MaximumPhysicalDelta`, origin, lease, and motion pins.
The setup mode sends one relative HID movement. Use a fresh protected run with
`lease-edge-guarded-reset` for the guarded mode. Its courier requires the
positive native crossing, signed local reset, and subsequent native guard arm
on the same lease before repeating the exact HID vector on the same device.
The default pointer settings apply to both phases.

The host retains the original QMP receipts, guest clock brackets, signed reset
and raw witnesses, independent cursor and focus records, and protected cleanup
report. A bounded guarded callback measures this one crossing. Full E3
qualification still requires the repeated trials.

After a failed one-pixel-edge positive control, the distinct
`lease-edge-64-guarded-reset` worker may temporarily place its owned slot at
`{"x":-1920,"y":-1016,"width":1920,"height":1080}`. The host plan for that
mode requires `origin: [0,32]`, the existing `[-8,0]` movement and
`maximumPhysicalDelta: 16`. Use that mode only with the independently
approved wider-edge worker. The courier checks that its native placement
proof changes only the owned path position and preserves saved topology.
It retains the signed baseline-attempt record even if the cursor fails to
cross. Guard dispatch still requires a successful independent crossing
and a verified disarmed reset on that same lease.

The wider diagnostic grants a signed 22-second window only to
`cross-baseline`. The native worker confirms its unguarded trial is still
live before issuing that grant. Focus and guarded motion use the original
13-second grants. In the native ARM64 completion, the unguarded cursor
crossed the seam, the disarmed setup reset joined, and the same hardware
vector produced one suppressed callback. Full E3 qualification remains open.
