# E3 ARM recovery calibration courier

Start this host-only courier before starting the independently approved protected
calibration installer on the ARM recovery clone. Keep the couriers, PowerShell
transport and QMP helper together. Use the exact fresh `Backstage-E2-...`
installer directory, independently validated route, and private seal key.
[Operator route pin](E3.md#operator-route-pin)

```sh
python3 "$kit/e3_calibration_host.py" \
  --run "$protected_run" --route-pin "$private_route_pin" \
  --seal-key "$private_seal_key_file" \
  --plan "$private_host_plan" \
  --evidence "$fresh_host_evidence"
```

The mode-0600 plan is root-controlled. Fill the two digests using the approved
protected installer archive and diagnostic worker archive. Pass the same
calibration settings to the protected guest bootstrap separately.

```json
{
  "mode": "same-output",
  "origin": [226, 111],
  "delta": [-8, 0],
  "slotBounds": {"x": -1920, "y": -1079, "width": 1920, "height": 1080},
  "expectedDisplacement": null,
  "installerSha256": "<protected installer archive SHA-256>",
  "workerSha256": "<diagnostic worker archive SHA-256>"
}
```

An optional edge replay must use a new protected run, fresh key and evidence
directory. Use `lease-edge` with the exact externally pinned shared edge and
the measured physical displacement from a successful same-output run using the
same relative vector. The courier and guest both verify the live lease geometry.

The courier only acknowledges an already focused owned sink. It grants the
forward vector and its inverse only when the protected task and native phase
agree. A missing or ineffective forward report ends that run without the
inverse. The host reconciles the recovered guest receipts with the separately
retained host receipts and one-shot claims, checks the signed Raw Input and
physical-position witnesses, and retains the protected installer cleanup report.
Each movement also gets a separately signed `.clock.json` from exact pinned
guest clock reads before and after QMP dispatch. The host compares both copies
of that bracket and the original QMP receipt byte-for-byte. The witness must
fall inside the guest clock bracket, with no host-to-guest wall-clock adjustment.
Calibration success measures pointer delivery and restoration. Guarded E3
commissioning requires its own run.
