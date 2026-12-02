"""Courier for the exact ARM recovery edge test with one disarmed cursor reset."""

import argparse
import hmac
import json
from pathlib import Path
import re

import e3_calibration_host as calibration
import e3_courier as courier
import e3_qmp as qmp


SETUP = "lease-edge-setup"
GUARDED = "lease-edge-guarded-reset"
WIDE = "lease-edge-64-guarded-reset"
DELTA = [-8, 0]
ORIGIN = [0, 0]
WIDE_ORIGIN = [0, 32]
WIDE_SLOT = {"x": -1920, "y": -1016, "width": 1920, "height": 1080}
PRIMARY = [0, 0, 1024, 768]
DIAGNOSTIC_BASELINE_WINDOW = "wide-diagnostic-baseline-22s"


def actions(plan):
    prefix = ("focus-sink", "cross-baseline")
    return prefix + ("cross-guarded",) if plan["mode"] in (GUARDED, WIDE) else prefix


def edge_freshness(request):
    diagnostic_baseline = request["calibrationMode"] == WIDE and request["action"] == "cross-baseline"
    if diagnostic_baseline:
        qmp.require(request.get("windowClass") == DIAGNOSTIC_BASELINE_WINDOW,
                    "wide unguarded positive control lacks its exact diagnostic window class")
        qmp.timely(request, window_ns=22_000_000_000)
    else:
        qmp.require("windowClass" not in request, "this edge grant cannot use the wider diagnostic window")
        qmp.timely(request)


def dispatch_edge(args, key, request, plan, known):
    return calibration.dispatch(args, key, request, plan, known, freshness=edge_freshness)


def read_plan(path):
    qmp.private_path(path, False)
    with path.open("rb") as source:
        raw = source.read(4097)
    qmp.require(len(raw) <= 4096, "oversized private edge plan")
    plan = json.loads(raw)
    wide = plan["mode"] == WIDE
    qmp.require(set(plan) == {"mode", "origin", "delta", "slotBounds", "expectedDisplacement",
                             "maximumPhysicalDelta", "installerSha256", "workerSha256"}
                and plan["mode"] in (SETUP, GUARDED, WIDE)
                and qmp.canonical(plan["origin"]) == qmp.canonical(WIDE_ORIGIN if wide else ORIGIN)
                and qmp.canonical(plan["delta"]) == qmp.canonical(DELTA)
                and qmp.canonical(plan["slotBounds"]) == qmp.canonical(WIDE_SLOT if wide else courier.SLOT)
                and plan["expectedDisplacement"] is None
                and type(plan["maximumPhysicalDelta"]) is int and 1 <= plan["maximumPhysicalDelta"] <= 16
                and (not wide or plan["maximumPhysicalDelta"] == 16),
                "plan differs from the independently pinned edge, origin or HID vector")
    for field in ("installerSha256", "workerSha256"):
        qmp.require(re.fullmatch("[0-9a-f]{64}", plan[field]), "invalid approved package digest")
    return plan


def controls(raw):
    return [json.loads(line) for line in raw.split(b"\n")[:-1] if line]


def exact_event(rows, name):
    matches = [row for row in rows if row["event"] == name]
    qmp.require(len(matches) == 1, f"expected one native {name} event")
    return matches[0]


def point_of(row):
    value = [row["x"], row["y"]]
    qmp.require(calibration.point(value), "invalid physical controller coordinate")
    return value


def match_scope(row, plan, nonce):
    qmp.require(row["runNonce"] == nonce and row["calibrationMode"] == plan["mode"]
                and row["origin"] == plan["origin"] and row["slotBounds"] == plan["slotBounds"]
                and row["primaryBounds"] == PRIMARY and row["expectedDisplacement"] is None
                and row["maximumPhysicalDelta"] == plan["maximumPhysicalDelta"],
                "signed edge evidence differs from the approved scope")


def verify_placement(rows, plan):
    event = exact_event(rows, "diagnostic-edge-placement")
    proof = event["data"]
    primary = dict(zip(("x", "y", "width", "height"), PRIMARY, strict=True))
    qmp.require(proof["sharedEdgePixels"] == 64 and proof["persisted"] is False
                and proof["primaryBounds"] == primary and proof["slotBounds"] == plan["slotBounds"]
                and proof["savedBefore"] == proof["savedAfter"]
                and isinstance(proof["savedBefore"]["paths"], list),
                "the temporary diagnostic edge changed the saved topology or does not match the pin")
    before, after = proof["activeBefore"]["paths"], proof["activeAfter"]["paths"]
    qmp.require(len(before) == len(after) == 2, "expected one original path and one owned test path")
    instance = r"root\backstagedisplay\0000"
    owned = [index for index, path in enumerate(before) if path["adapter_instance"].casefold() == instance]
    qmp.require(len(owned) == 1, "temporary diagnostic placement lacks one exact owned adapter")
    index = owned[0]
    original = before[1 - index]
    prior = before[index]
    old = prior["bounds"]
    updated = dict(prior, bounds=dict(old, x=plan["slotBounds"]["x"], y=plan["slotBounds"]["y"]))
    qmp.require(after[1 - index] == original and original["bounds"] == primary
                and after[index] == updated and after[index]["bounds"] == plan["slotBounds"]
                and prior != updated and prior["source"] != original["source"]
                and prior["monitor_path"] != original["monitor_path"]
                and rows.index(event) < rows.index(exact_event(rows, "slot-ready")),
                "temporary edge changed more than the owned test path position")


def check_request(rows, request, plan, nonce):
    match_scope(request, plan, nonce)
    slot = exact_event(rows, "slot-ready")
    qmp.require(slot["run_nonce"] == nonce and slot["bounds"] == plan["slotBounds"]
                and type(slot["fixture_pid"]) is int and slot["fixture_pid"] > 0,
                "protected lease differs from the signed edge request")
    if plan["mode"] == WIDE:
        verify_placement(rows, plan)
    if request["action"] == "focus-sink":
        focus = request["focus"]
        qmp.require(focus["foregroundObserved"] is True and focus["fallbackClientPoint"] is None
                    and focus["origin"] == plan["origin"] and focus["destination"] is None,
                    "owned sink requires manual activation or changed position")
    else:
        qmp.require(point_of(exact_event(rows, "baseline-armed")) == plan["origin"],
                    "native baseline did not arm at the exact approved origin")


def owned_record(data, key, domain, primary, receipt, plan, nonce):
    row = json.loads(data)
    match_scope(row, plan, nonce)
    qmp.require(row["action"] == primary
                and row["requestId"] == receipt["requestId"]
                and row["requestSignature"] == receipt["requestSignature"]
                and hmac.compare_digest(row["signature"], qmp.signature(key, domain, row)),
                "witness differs from the authenticated host baseline grant")
    return row


def verify_baseline(raw, rows, receipts, clocks, key, plan, nonce):
    lines = raw.splitlines()
    qmp.require(len(lines) == 1, "expected only one signed independent raw baseline witness")
    receipt = receipts["cross-baseline"]
    clock = clocks["cross-baseline"]
    sample = owned_record(lines[0], key, b"calibration", "cross-baseline", receipt, plan, nonce)
    native = exact_event(rows, "baseline-crossing")
    position = point_of(native)
    qmp.require(sample["native"] == native and sample["position"] == position
                and sample["clock"] == clock and len(sample["raw"]) == 1 and position[1] == plan["origin"][1]
                and -plan["maximumPhysicalDelta"] <= position[0] < 0
                and calibration.contains(plan["slotBounds"], position),
                "unprotected baseline did not reach the exact leased output within the approved band")
    frame = sample["raw"][0]
    qmp.require(frame["delta"] == DELTA and frame["buttonFlags"] == 0 and not (frame["flags"] & 7)
                and re.fullmatch("[0-9a-f]{64}", frame["device"])
                and type(frame["observedUnixNs"]) is int
                and clock["lowerGuestUnixNs"] <= frame["observedUnixNs"] <= clock["upperGuestUnixNs"],
                "baseline raw witness did not receive the exact relative HID move in its guest clock bracket")
    return position, frame["device"]


def verify_attempt(raw, rows, receipts, clocks, key, plan, nonce):
    receipt = receipts["cross-baseline"]
    attempt = owned_record(raw, key, b"calibration-attempt", "cross-baseline", receipt, plan, nonce)
    event = exact_event(rows, "baseline-attempt")
    clock = clocks["cross-baseline"]
    position = point_of(event)
    qmp.require(attempt["receiptSignature"] == receipt["signature"] and attempt["clock"] == clock
                and attempt["native"] == event and attempt["position"] == position
                and type(attempt["raw"]) is list
                and event["inside_hidden"] is calibration.contains(plan["slotBounds"], position)
                and rows.index(exact_event(rows, "baseline-armed")) < rows.index(event),
                "diagnostic baseline attempt differs from the independent receipt or native observation")
    return attempt


def verify_reset(raw, rows, before, baseline, key, plan, nonce):
    reset = owned_record(raw, key, b"calibration-reset", "owned-setup-reset", baseline, plan, nonce)
    ready = exact_event(rows, "setup-reset-ready")
    native = exact_event(rows, "setup-reset-observed")
    qmp.require(reset["receiptSignature"] == baseline["signature"] and reset["before"] == before
                and reset["target"] == reset["position"] == plan["origin"] and reset["native"] == native
                and point_of(native) == plan["origin"] and native["guardArmed"] is False
                and point_of(ready) == before and ready["guardArmed"] is False
                and rows.index(exact_event(rows, "baseline-crossing")) < rows.index(ready) < rows.index(native)
                and type(reset["rawReportsDuringReset"]) is int and reset["rawReportsDuringReset"] == 0,
                "native controller did not verify the solely authorized guard-disarmed position reset")
    return reset


def check_guard(rows, runner, observer, events, sink):
    hook = exact_event(rows, "mouse_hook")
    result = exact_event(rows, "cursor-commissioned")
    crossing = exact_event(rows, "crossing")
    qmp.require(hook["trial"] == 1 and type(hook["duration_ns"]) is int
                and hook["duration_ns"] >= 0
                and crossing["trial"] == 1 and crossing["inside_hidden"] is False
                and result["count"] == 1 and result["duration_ns"] == hook["duration_ns"]
                and runner["measurement"]["guard"] == result,
                "guard did not suppress one bounded native callback")
    check_observer(observer, guarded=True)
    event_rows = controls(events)
    qmp.require(event_rows[0]["event"] == "ready" and event_rows[-1]["event"] == "done"
                and event_rows[0]["sink_pid"] == event_rows[-1]["sink_pid"] == sink["sink_pid"]
                and event_rows[0]["sink_birth_100ns"] == event_rows[-1]["sink_birth_100ns"] == sink["sink_birth_100ns"]
                and event_rows[0]["sink_foreground"] is True and event_rows[-1]["sink_foreground"] is True
                and event_rows[0]["fixture_foreground"] is False and event_rows[-1]["fixture_foreground"] is False
                and any(row["event"] == "cursor" and row["position_changed"] for row in event_rows)
                and not any(row["event"] == "foreground" and not row["sink"] for row in event_rows),
                "independent event recorder did not verify stable owned foreground")


def check_observer(observer, guarded):
    samples = controls(observer)
    positions = [row for row in samples if row["event"] == "crossing"]
    qmp.require(len(positions) == (2 if guarded else 1) and positions[0]["inside_hidden"] is True
                and positions[0]["trial"] == 1
                and (not guarded or (positions[1]["inside_hidden"] is False and positions[1]["trial"] == 2))
                and samples[0]["event"] == "ready" and samples[-1]["event"] == "done",
                "independent cursor witness did not verify the requested edge samples")
    focus = exact_event(samples, "focus")
    qmp.require(focus["front_restored"] is True and focus["challenger_foreground"] is False,
                "independent sampled focus did not remain at the owned sink")


def records(final, args, known, nonce, key):
    receipts, clocks = {}, {}
    for action in known:
        host = args.receipts / f"{nonce}-{action}.json"
        delivered, guest_clock = final["receipts"][action], final["clocks"][action]
        if not host.exists():
            qmp.require(not delivered and not guest_clock, "guest claims an undispatched edge grant")
            continue
        qmp.require(delivered and bool(guest_clock) == (action != "focus-sink"),
                    "guest did not return its exact edge receipt and clock set")
        raw = courier.decode(delivered)
        courier.save(args.evidence / "guest-receipts" / f"{action}.receipt.json", raw)
        receipt = json.loads(raw)
        qmp.require(raw == host.read_bytes()
                    and receipt["requestSignature"] == (args.claims / f"{nonce}-{action}").read_text().strip(),
                    "edge receipt differs from its durable host proof")
        receipts[action] = receipt
        if guest_clock:
            raw = courier.decode(guest_clock)
            courier.save(args.evidence / "guest-receipts" / f"{action}.clock.json", raw)
            bracket = json.loads(raw)
            qmp.require(raw == (args.receipts / f"{nonce}-{action}.clock.json").read_bytes()
                        and bracket["receiptSignature"] == receipt["signature"]
                        and hmac.compare_digest(bracket["signature"], qmp.signature(key, b"clock", bracket)),
                        "edge bracket differs from its durable host proof")
            clocks[action] = bracket
    return receipts, clocks


def finalize(guest, args, plan, known, installer, nonce, key, sink):
    final = courier.wait_for(guest, "final", 150, "final")
    out = args.evidence
    artifacts = {
        "report": "installer-result.json", "runner": "guest-runner-result.json",
        "witness": "calibration.jsonl", "reset": "cursor-reset.json", "control": "control.jsonl",
        "observer": "observer.jsonl", "events": "events.jsonl", "attempt": "baseline-attempt.json",
    }
    available = {name: courier.decode(final[name]) for name in artifacts if final[name]}
    for name, data in available.items():
        courier.save(out / artifacts[name], data)
    report = json.loads(available["report"])
    qmp.require(report["runId"] == installer and report["phase"] == "complete"
                and report["exercise"] == "E3Calibration" and report["exerciseProcessExit"] == "verified"
                and report["cleanupErrors"] == [], "protected edge installer cleanup is unverified")
    runner = json.loads(available["runner"])
    qmp.require(runner["cleanupVerified"] is True and runner["calibrationMode"] == plan["mode"]
                and runner["calibrated"] is False and runner["inverseAttempted"] is False
                and runner["inverseExact"] is None, "edge diagnostic must not qualify a hardware inverse")
    receipts, clocks = records(final, args, known, nonce, key)
    attempt = None
    if plan["mode"] == WIDE and "attempt" in available:
        rows = controls(available["control"])
        verify_placement(rows, plan)
        attempt = verify_attempt(available["attempt"], rows, receipts, clocks, key, plan, nonce)
    completed = runner["diagnosticComplete"] is True and report["ok"] is True
    guarded = False
    if completed:
        qmp.require(tuple(receipts) == known and runner["cursorResetVerified"] is True,
                    "completed edge trial lacks all approvals or the verified reset")
        rows = controls(available["control"])
        before, device = verify_baseline(available["witness"], rows, receipts, clocks, key, plan, nonce)
        if plan["mode"] == WIDE:
            qmp.require(attempt and attempt["native"]["inside_hidden"] is True
                        and attempt["position"] == before
                        and attempt["raw"] == json.loads(available["witness"])["raw"]
                        and available["attempt"] == (out / "pre-guard-attempt.json").read_bytes(),
                        "wide baseline attempt differs from the already authorized positive control")
        verify_reset(available["reset"], rows, before, receipts["cross-baseline"], key, plan, nonce)
        measurement = runner["measurement"]
        qmp.require(measurement["rawDevice"] == device and measurement["forward"] == DELTA
                    and measurement["baselinePosition"] == before
                    and measurement["displacement"] == [before[0] - plan["origin"][0], before[1] - plan["origin"][1]]
                    and measurement["resetPosition"] == plan["origin"],
                    "joined trial report differs from the independent baseline and reset")
        if plan["mode"] in (GUARDED, WIDE):
            qmp.require(runner["guardCommissioned"] is True,
                        "guarded edge report did not commission the bounded trial")
            qmp.require(available["reset"] == (out / "pre-guard-reset.json").read_bytes()
                        and available["witness"] == (out / "pre-guard-witness.jsonl").read_bytes(),
                        "native baseline or reset proof changed after the guarded grant")
            check_guard(rows, runner, available["observer"], available["events"], sink)
            guarded = True
        else:
            qmp.require(runner["guardCommissioned"] is False and measurement["guard"] is None,
                        "setup-only run unexpectedly reported a guard")
            check_observer(available["observer"], guarded=False)
    return dict(calibrationMode=plan["mode"], diagnosticComplete=completed, guardCommissioned=guarded,
                guardDurationNs=runner["measurement"]["guard"]["duration_ns"] if guarded else None,
                baselineAttempt=({"position": attempt["position"], "insideLeasedOutput": attempt["native"]["inside_hidden"],
                                  "rawReportCount": len(attempt["raw"])} if attempt else None),
                fullE3Qualified=False, inverseAttempted=False, matchedHostReceipts=len(receipts),
                cleanupVerified=True, runNonce=nonce)


def run(guest, args, plan, send=dispatch_edge):
    evidence = args.evidence
    evidence.mkdir(mode=0o700)
    qmp.private_path(evidence, True)
    for directory in ("requests", "claims", "host-receipts", "guest-receipts"):
        (evidence / directory).mkdir(mode=0o700)
    args.claims = evidence / "claims"
    args.receipts = evidence / "host-receipts"
    known = actions(plan)
    installer = nonce = host_plan = key = sink = None
    receipts, clocks = {}, {}
    failure = None
    try:
        for action in known:
            response = courier.wait_for(guest, "request", 165 if not nonce else 24, "request",
                                        evidence=evidence, action=action)
            request_bytes = courier.decode(response["request"])
            control = courier.decode(response["control"])
            args.request = evidence / "requests" / f"{action}.request.json"
            courier.save(args.request, request_bytes)
            courier.save(evidence / "requests" / f"{action}.control.jsonl", control)
            key, request = qmp.read_request(args, args.name, freshness=edge_freshness)
            qmp.require(request["action"] == action, "unexpected native edge action")
            if action != "focus-sink":
                calibration.guest_clock(request, response["guestUnixNs"])
            if installer is None:
                installer = response["installerRun"]
                qmp.require(re.fullmatch("[0-9a-f]{32}", installer), "invalid protected installer run")
                nonce = request["runNonce"]
            qmp.require(response["installerRun"] == installer, "protected installer run changed")
            rows = controls(control)
            check_request(rows, request, plan, nonce)
            if action == "focus-sink":
                sink = request["sink"]
                host_plan = dict(plan, runNonce=nonce, launcherPid=args.pid, uuid=str(args.uuid), name=args.name)
                courier.save(evidence / "bound-host-plan.json", qmp.canonical(host_plan).encode("ascii"))
            if action == "cross-guarded":
                raw, reset_bytes = courier.decode(response["witness"]), courier.decode(response["reset"])
                courier.save(evidence / "pre-guard-witness.jsonl", raw)
                courier.save(evidence / "pre-guard-reset.json", reset_bytes)
                before, _ = verify_baseline(raw, rows, receipts, clocks, key, plan, nonce)
                if plan["mode"] == WIDE:
                    attempt_bytes = courier.decode(response["attempt"])
                    courier.save(evidence / "pre-guard-attempt.json", attempt_bytes)
                    attempt = verify_attempt(attempt_bytes, rows, receipts, clocks, key, plan, nonce)
                    qmp.require(attempt["native"]["inside_hidden"] is True and attempt["position"] == before
                                and attempt["raw"] == json.loads(raw)["raw"],
                                "wider protected crossing attempt differs from its approved positive proof")
                reset = verify_reset(reset_bytes, rows, before, receipts["cross-baseline"], key, plan, nonce)
                armed = exact_event(rows, "armed")
                qmp.require(request["resetSignature"] == reset["signature"] and request["baselinePosition"] == before
                            and armed["trial"] == 1
                            and rows.index(exact_event(rows, "setup-reset-observed")) < rows.index(armed),
                            "guarded grant lacks the exact disarmed reset and subsequent native arm")
            receipt = send(args, key, request, host_plan, known)
            accepted = json.loads(receipt)
            qmp.require(accepted["requestSignature"] == request["signature"]
                        and hmac.compare_digest(accepted["signature"], qmp.signature(key, b"receipt", accepted)),
                        "durable edge receipt differs from the exact request")
            receipts[action] = accepted
            scope = dict(action=action, installerRun=installer, request=courier.encode(request_bytes),
                         expiresUnixNs=request["expiresUnixNs"])
            payload = dict(scope, receipt=courier.encode(receipt))
            if action != "focus-sink":
                clock = calibration.make_clock(guest, request, response, accepted, key, scope)
                clocks[action] = json.loads(clock)
                courier.save(args.receipts / f"{nonce}-{action}.clock.json", clock)
                payload["clock"] = courier.encode(clock)
            delivered = guest.call("receipt", timeout=8, **payload)
            qmp.require(delivered["state"] == "delivered" and courier.decode(delivered["receipt"]) == receipt
                        and delivered["clock"] == payload.get("clock"), "guest edge grant did not round-trip")
    except (OSError, KeyError, TypeError, ValueError) as error:
        failure = str(error)
    if not installer:
        raise ValueError(failure or "protected edge trial did not start")
    result = finalize(guest, args, plan, known, installer, nonce, key, sink)
    if failure:
        result.update(diagnosticComplete=False, guardCommissioned=False, error=failure)
    courier.save(evidence / "host-result.json", (json.dumps(result, sort_keys=True) + "\n").encode("ascii"))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", required=True)
    parser.add_argument("--route-pin", type=Path, required=True)
    parser.add_argument("--seal-key", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--plan", type=Path, required=True)
    args = parser.parse_args()
    try:
        qmp.require(re.fullmatch(r"Backstage-E2-[A-Za-z0-9_-]{1,70}", args.run), "invalid exact trial name")
        qmp.private_path(args.seal_key, False)
        plan = read_plan(args.plan)
        courier.verify_qmp_helper()
        route = courier.read_route(args.route_pin)
        scope = route.scope(args.evidence, args.seal_key)
        guest = courier.Guest(args.run, calibration.guest_program(plan, actions(plan), edge_reset=True),
                              args.evidence, route)
        result = run(guest, scope, plan)
        print(json.dumps(result, sort_keys=True))
        return 0 if result["diagnosticComplete"] else 1
    except (OSError, KeyError, TypeError, ValueError) as error:
        parser.exit(1, f"E3 owned reset host: {error}\n")


if __name__ == "__main__":
    raise SystemExit(main())
