"""Deliver three exact diagnostic grants to the disposable ARM recovery clone."""

import argparse
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import socket
import time

import e3_courier as courier
import e3_qmp as qmp


ACTIONS = ("focus-sink", "cross-baseline", "return-origin")
MODES = ("same-output", "lease-edge")
PRIMARY = {"x": 0, "y": 0, "width": 1024, "height": 768}
CONTROL_SLOT = "slot-ready"

CLOCK_READER = r"""
function Read-CalibrationClock {
    Add-Type -TypeDefinition @'
using System.Runtime.InteropServices;
public static class BackstageE3CalibrationClock {
    [DllImport("kernel32.dll")]
    private static extern void GetSystemTimePreciseAsFileTime(out long time);
    public static long UnixNanoseconds() {
        long time;
        GetSystemTimePreciseAsFileTime(out time);
        return checked((time - 116444736000000000L) * 100L);
    }
}
'@
    return [BackstageE3CalibrationClock]::UnixNanoseconds()
}
"""


def point(value):
    return (type(value) is list and len(value) == 2
            and all(type(component) is int and -(2**31) <= component < 2**31 for component in value))


def rectangle(value):
    return (type(value) is dict and set(value) == {"x", "y", "width", "height"}
            and all(type(component) is int and -(2**31) <= component < 2**31 for component in value.values())
            and value["width"] == 1920 and value["height"] == 1080)


def contains(region, position):
    x, y = position
    return (region["x"] <= x < region["x"] + region["width"]
            and region["y"] <= y < region["y"] + region["height"])


def read_plan(path):
    qmp.private_path(path, False)
    with path.open("rb") as source:
        data = source.read(4097)
    qmp.require(len(data) < 4097, "oversized calibration plan")
    plan = json.loads(data)
    qmp.require(type(plan) is dict and set(plan) == {
        "mode", "origin", "delta", "slotBounds", "expectedDisplacement",
        "installerSha256", "workerSha256",
    }, "unexpected private calibration plan")
    delta, origin, slot = plan["delta"], plan["origin"], plan["slotBounds"]
    qmp.require(plan["mode"] in MODES and point(delta) and point(origin) and rectangle(slot)
                and slot == courier.SLOT
                and sum(component != 0 for component in delta) == 1
                and 1 <= sum(abs(component) for component in delta) <= 16
                and contains(PRIMARY, origin) and not contains(slot, origin),
                "calibration origin, slot, or bounded cardinal motion differs from the run design")
    physical = plan["expectedDisplacement"]
    if plan["mode"] == "same-output":
        proposed = [position + change for position, change in zip(origin, delta, strict=True)]
        qmp.require(physical is None and contains(PRIMARY, proposed) and not contains(slot, proposed),
                    "same-output calibration must start and aim on the primary monitor")
    else:
        qmp.require(point(physical) and 1 <= sum(map(abs, physical)) <= 64
                    and all(change * raw > 0 if raw else not change
                            for change, raw in zip(physical, delta, strict=True)),
                    "edge calibration requires a previously measured cardinal physical displacement")
        neighbor = [position + (raw > 0) - (raw < 0)
                    for position, raw in zip(origin, delta, strict=True)]
        proposed = [position + change for position, change in zip(origin, physical, strict=True)]
        qmp.require(contains(slot, neighbor) and contains(slot, proposed) and not contains(PRIMARY, proposed),
                    "edge calibration must aim into the exact leased monitor")
    for field in ("installerSha256", "workerSha256"):
        qmp.require(re.fullmatch("[0-9a-f]{64}", plan[field]), "invalid approved package digest")
    return plan


def move_for(plan, action, actions=ACTIONS):
    qmp.require(action in actions, "request action is outside the sealed trial")
    if action == "focus-sink":
        return None
    sign = -1 if action == "return-origin" else 1
    return [{"type": "rel", "data": {"axis": axis, "value": sign * value}}
            for axis, value in zip(("x", "y"), plan["delta"], strict=True)]


def dispatch(args, key, request, plan, actions=ACTIONS, freshness=qmp.timely):
    name, device, inode = qmp.prove_local(args)
    qmp.require(name == request["qemuName"] and request["launcherPid"] == args.pid,
                "live QEMU monitor differs from the exact signed request")
    action = request["action"]
    qmp.require(plan["runNonce"] == request["runNonce"] and plan["launcherPid"] == args.pid
                and plan["uuid"] == str(args.uuid) and plan["name"] == name
                and plan["mode"] == request["calibrationMode"]
                and (action != "focus-sink" or "approvedMove" not in request),
                "calibration authorization changed before dispatch")
    events = move_for(plan, action, actions)
    qmp.require(qmp.canonical(request.get("approvedMove")) == qmp.canonical(events),
                "guest motion differs from the independently pinned calibration vector")
    freshness(request)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        connection.settimeout(3)
        connection.connect(str(args.socket))
        current = args.socket.lstat()
        qmp.require(connection.getsockopt(0, 2) == args.pid
                    and (current.st_dev, current.st_ino) == (device, inode),
                    "kernel QMP peer or socket identity changed")
        with connection.makefile("rb") as stream:
            monitor = qmp.Monitor(connection, stream)
            greeting = monitor.response()["QMP"]
            monitor.request("qmp_capabilities")
            qmp.require(monitor.request("query-name")["name"] == name, "QEMU name differs")
            status = monitor.request("query-status")
            qmp.require(status["running"] is True and status["status"] == "running",
                        "QEMU is not running")
            mice = monitor.request("query-mice")
            if events:
                relative = [mouse for mouse in mice if mouse["absolute"] is False]
                qmp.require(len(relative) == 1 and relative[0]["name"] == "QEMU HID Mouse",
                            "expected exactly one relative QEMU HID mouse")
            if action == "cross-guarded":
                previous = args.receipts / f'{request["runNonce"]}-cross-baseline.json'
                baseline = json.loads(previous.read_bytes())
                qmp.require(baseline["move"] == events and baseline["mouseDevices"] == mice
                            and baseline["name"] == name and baseline["launcherPid"] == args.pid
                            and baseline["uuid"] == str(args.uuid),
                            "guarded grant differs from the proven baseline HID route")
            qmp.require(qmp.prove_local(args) == (name, device, inode),
                        "QMP launch scope changed before dispatch")
            freshness(request)
            index = actions.index(action)
            nonce = request["runNonce"]
            qmp.require(not index or (args.claims / f"{nonce}-{actions[index - 1]}").is_file(),
                        "the preceding action was never claimed for this native run")
            courier.save(args.claims / f"{nonce}-{action}", (request["signature"] + "\n").encode("ascii"))
            receipt_path = args.receipts / f'{request["runNonce"]}-{action}.json'
            with receipt_path.open("xb") as output:
                freshness(request)
                issued = time.time_ns()
                start = time.monotonic_ns()
                reply = monitor.request("input-send-event", {"events": events}) if events else None
                receipt = {
                    "name": name, "uuid": str(args.uuid), "launcherPid": args.pid,
                    "status": status, "mouseDevices": mice, "greeting": greeting,
                    "move": events, "hostMonotonicNs": [start, time.monotonic_ns()],
                    "qmpReply": reply, "action": action, "runNonce": request["runNonce"],
                    "requestId": request["requestId"], "requestSignature": request["signature"],
                    "dispatchedUnixNs": issued, "success": True, "calibrationMode": plan["mode"],
                }
                receipt["signature"] = qmp.signature(key, b"receipt", receipt)
                encoded = (json.dumps(receipt, sort_keys=True) + "\n").encode("ascii")
                output.write(encoded)
                output.flush()
                os.fsync(output.fileno())
    return encoded


def check_request(raw, request, plan, nonce=None, client=None):
    qmp.require(request["action"] in ACTIONS and request["calibrationMode"] == plan["mode"]
                and request["origin"] == plan["origin"] and request["slotBounds"] == plan["slotBounds"]
                and request["primaryBounds"] == [0, 0, 1024, 768]
                and request["expectedDisplacement"] == plan["expectedDisplacement"],
                "signed guest calibration differs from the independently authorized mode and geometry")
    rows = [json.loads(line) for line in raw.split(b"\n")[:-1] if line]
    slots = [row for row in rows if row["event"] == CONTROL_SLOT]
    qmp.require(len(slots) == 1 and slots[0]["run_nonce"] == request["runNonce"]
                and slots[0]["bounds"] == plan["slotBounds"]
                and type(slots[0]["fixture_pid"]) is int and slots[0]["fixture_pid"] > 0
                and (nonce is None or request["runNonce"] == nonce),
                "signed request differs from the exact live controller lease")
    action = request["action"]
    if action == "focus-sink":
        focus = request["focus"]
        qmp.require(focus["foregroundObserved"] is True and focus["fallbackClientPoint"] is None,
                    "native calibration sink requires manual focus; no grant sent")
        target = (None if plan["mode"] == "same-output" else
                  [a + b for a, b in zip(plan["origin"], plan["expectedDisplacement"], strict=True)])
        qmp.require(focus["origin"] == plan["origin"] and focus["destination"] == target,
                    "native focus preparation differs from the authorized calibration")
        client = request["clientBounds"]
        qmp.require(type(client) is list and len(client) == 4 and all(type(v) is int for v in client)
                    and 0 <= client[0] < client[2] <= 1024 and 0 <= client[1] < client[3] <= 768,
                    "owned calibration client lies outside the pinned primary monitor")
        if plan["mode"] == "same-output":
            x, y = plan["origin"]
            x_margin, y_margin = (64, 16) if plan["delta"][0] else (16, 64)
            qmp.require(client[0] + x_margin <= x < client[2] - x_margin
                        and client[1] + y_margin <= y < client[3] - y_margin,
                        "same-output origin lacks the required client-area inset")
        return client
    expected_point = plan["origin"] if action == "cross-baseline" else request["observedForward"]
    qmp.require(point(expected_point), "invalid signed forward position")
    event = "calibration-armed" if action == "cross-baseline" else "calibration-forward"
    qmp.require(sum(row["event"] == event and [row.get("x"), row.get("y")] == expected_point
                    and row.get("inside_hidden") is
                        (action == "return-origin" and plan["mode"] == "lease-edge")
                    for row in rows) == 1, "live native controller has not reached the calibration phase")
    if action == "return-origin":
        displacement = [position - start for position, start in zip(expected_point, plan["origin"], strict=True)]
        qmp.require(request["rawForward"] == plan["delta"]
                    and re.fullmatch("[0-9a-f]{64}", request["rawDevice"])
                    and 1 <= sum(map(abs, displacement)) <= 64
                    and all(actual * raw > 0 if raw else not actual
                            for actual, raw in zip(displacement, plan["delta"], strict=True)),
                    "forward raw input differs from the approved vector or exact device receipt")
        if plan["mode"] == "same-output":
            x, y = expected_point
            qmp.require(client[0] <= x < client[2] and client[1] <= y < client[3],
                        "forward calibration left the independently checked owned client")
        else:
            position = [a + b for a, b in zip(plan["origin"], plan["expectedDisplacement"], strict=True)]
            qmp.require(expected_point == position, "edge calibration differed from measured physical result")
    return client


def verify_witness(raw, key, plan, receipts, clocks, runner):
    rows = [json.loads(line) for line in raw.splitlines() if line]
    actions = tuple(row["action"] for row in rows)
    qmp.require(actions == ACTIONS[1:1 + len(rows)], "unexpected native witness chronology")
    for row in rows:
        source = receipts[row["action"]]
        bracket = clocks[row["action"]]
        qmp.require(hmac.compare_digest(row["signature"], qmp.signature(key, b"calibration", row))
                    and row["requestSignature"] == source["requestSignature"]
                    and row["requestId"] == source["requestId"]
                    and row["runNonce"] == source["runNonce"]
                    and row["calibrationMode"] == plan["mode"]
                    and row["origin"] == plan["origin"] and row["slotBounds"] == plan["slotBounds"],
                    "raw/physical witness does not match the independently retained host receipt")
        qmp.require(row["clock"] == bracket and all(type(frame["observedUnixNs"]) is int
                        and bracket["lowerGuestUnixNs"] <= frame["observedUnixNs"] <= bracket["upperGuestUnixNs"]
                        for frame in row["raw"]),
                    "native Raw Input falls outside its exact guest clock bracket")
    if not runner["calibrated"]:
        return
    qmp.require(len(rows) == 2, "completed calibration lacks both independent witnesses")
    forward, inverse = rows
    device = runner["measurement"]["rawDevice"]
    qmp.require(re.fullmatch("[0-9a-f]{64}", device), "missing stable raw device identity")
    for row, sign, event in ((forward, 1, "calibration-forward"), (inverse, -1, "calibration-return")):
        qmp.require(type(row["raw"]) is list and len(row["raw"]) == 1, "ambiguous raw motion")
        frame = row["raw"][0]
        native = row["native"]
        qmp.require(frame["device"] == device and frame["delta"] == [sign * v for v in plan["delta"]]
                    and frame["buttonFlags"] == 0 and not (frame["flags"] & 7)
                    and row["position"] == [native["x"], native["y"]] and native["event"] == event
                    and native["inside_hidden"] is (sign == 1 and plan["mode"] == "lease-edge"),
                    "raw report or physical witness differs from the approved calibration")
    measured = [position - start for position, start in zip(forward["position"], plan["origin"], strict=True)]
    qmp.require(inverse["position"] == plan["origin"] == runner["measurement"]["returned"]
                and measured == runner["measurement"]["displacement"]
                and (plan["expectedDisplacement"] is None or measured == plan["expectedDisplacement"]),
                "native calibration does not restore the physical origin")


def guest_program(plan, actions=ACTIONS, edge_reset=False):
    original = courier.REMOTE.read_bytes()
    qmp.require(hashlib.sha256(original).hexdigest() == courier.REMOTE_HASH,
                "sealed transport source differs")
    updated = original.decode("ascii")
    replacements = {
        "-cne 'E3Cursor'": "-cne 'E3Calibration'",
        "e02cb456462858d90c893ea0bd2c2745a331f56504f6d6c05d789dbe463c75b0": plan["workerSha256"],
        "8c2a567149dd7ba2915bd7608e090802df9212f1b4fcedd8ce415b3b5f36006e": plan["installerSha256"],
        "@('focus-sink', 'cross-baseline', 'return-origin', 'cross-guarded')":
            "@(" + ", ".join(f"'{action}'" for action in actions) + ")",
        "@('request', 'receipt', 'final')": "@('request', 'clock', 'receipt', 'final')",
        "function Reply($Object)": CLOCK_READER + "\nfunction Reply($Object)",
        "    $receipts = @{}": "    $receipts = @{}; $clocks = @{}",
        '                $receipts[$action] = Read-Evidence (Join-Path $console "$action.receipt.json") 16384':
            '                $receipts[$action] = Read-Evidence (Join-Path $console "$action.receipt.json") 16384\n'
            '                $clocks[$action] = Read-Evidence (Join-Path $console "$action.clock.json") 4096',
        "65536); receipts=$receipts": "65536); receipts=$receipts; clocks=$clocks;\n"
            "                witness=(Read-Evidence (Join-Path $console 'calibration.jsonl') 131072)",
        """            Reply @{ state='request'; request=$request; installerRun=$report.runId;
                control=(Read-Evidence (Join-Path $console 'control.jsonl') 131072) }""":
            """            $sample = if ($command.action -cne 'focus-sink') { Read-CalibrationClock }
            Reply @{ state='request'; request=$request; installerRun=$report.runId;
                guestUnixNs=$sample; control=(Read-Evidence (Join-Path $console 'control.jsonl') 131072) }""",
        "$bytes = [Convert]::FromBase64String($command.receipt)":
            """if ($command.verb -ceq 'clock') {
    $sample = Read-CalibrationClock
    if ($sample -ge $command.expiresUnixNs) { throw 'Calibration clock exchange expired.' }
    Reply @{ state='clock'; guestUnixNs=$sample; request=$command.request; installerRun=$report.runId }
    exit 0
}
$clockPath = Join-Path $console "$($command.action).clock.json"
$clockBytes = $null
if ($command.action -cne 'focus-sink') {
    $clockBytes = [Convert]::FromBase64String($command.clock)
    if (!$clockBytes.Length -or $clockBytes.Length -gt 4096 -or [IO.File]::Exists($clockPath)) {
        throw 'Invalid or repeated calibration clock bracket.'
    }
}
$bytes = [Convert]::FromBase64String($command.receipt)""",
        "[IO.File]::Move($pending, $receiptPath)\nReply @{ state='delivered'; receipt=(Read-Evidence $receiptPath 16384) }":
            """if ($clockBytes) {
    $clockPending = "$clockPath.courier.pending"
    $clockOutput = [IO.File]::Open($clockPending, 'CreateNew', 'Write', 'None')
    try { $clockOutput.Write($clockBytes, 0, $clockBytes.Length); $clockOutput.Flush($true) }
    finally { $clockOutput.Dispose() }
    [IO.File]::Move($clockPending, $clockPath)
}
[IO.File]::Move($pending, $receiptPath)
Reply @{ state='delivered'; receipt=(Read-Evidence $receiptPath 16384);
    clock=(Read-Evidence $clockPath 4096) }""",
    }
    if edge_reset:
        replacements["                witness=(Read-Evidence (Join-Path $console 'calibration.jsonl') 131072)"] = (
            "                witness=(Read-Evidence (Join-Path $console 'calibration.jsonl') 131072);"
            "\n                reset=(Read-Evidence (Join-Path $console 'cursor-reset.json') 8192);"
            "\n                control=(Read-Evidence (Join-Path $console 'control.jsonl') 131072);"
            "\n                attempt=(Read-Evidence (Join-Path $console 'baseline-attempt.json') 32768);"
            "\n                observer=(Read-Evidence (Join-Path $console 'observer.jsonl') 65536);"
            "\n                events=(Read-Evidence (Join-Path $console 'events.jsonl') 131072)"
        )
        replacements["guestUnixNs=$sample; control=(Read-Evidence (Join-Path $console 'control.jsonl') 131072) }"] = (
            "guestUnixNs=$sample; control=(Read-Evidence (Join-Path $console 'control.jsonl') 131072);"
            "\n                reset=(Read-Evidence (Join-Path $console 'cursor-reset.json') 8192);"
            "\n                attempt=(Read-Evidence (Join-Path $console 'baseline-attempt.json') 32768);"
            "\n                witness=(Read-Evidence (Join-Path $console 'calibration.jsonl') 131072) }"
        )
    for old, new in replacements.items():
        qmp.require(updated.count(old) == 1, "unexpected protected courier transport layout")
        updated = updated.replace(old, new)
    return updated.encode("ascii")


def guest_clock(request, value):
    qmp.require(type(value) is int and value % 100 == 0
                and request["issuedUnixNs"] <= value < request["expiresUnixNs"],
                "guest-local precise clock sample lies outside the exact signed grant")
    return value


def make_clock(guest, request, envelope, receipt, key, delivery):
    lower = guest_clock(request, envelope["guestUnixNs"])
    reply = guest.call("clock", timeout=8, **delivery)
    qmp.require(reply["state"] == "clock" and reply["installerRun"] == delivery["installerRun"]
                and reply["request"] == delivery["request"],
                "upper guest clock sample does not belong to the exact live request")
    upper = guest_clock(request, reply["guestUnixNs"])
    qmp.require(lower < upper, "guest clock did not advance across the exact native grant")
    bracket = {
        "action": request["action"], "runNonce": request["runNonce"], "requestId": request["requestId"],
        "requestSignature": request["signature"], "receiptSignature": receipt["signature"],
        "lowerGuestUnixNs": lower, "upperGuestUnixNs": upper,
    }
    bracket["signature"] = qmp.signature(key, b"clock", bracket)
    return (json.dumps(bracket, sort_keys=True) + "\n").encode("ascii")


def finalize(guest, args, plan, installer, nonce, key):
    final = courier.wait_for(guest, "final", 125, "final")
    evidence = args.evidence
    protected = courier.decode(final["report"])
    courier.save(evidence / "installer-result.json", protected)
    report = json.loads(protected)
    qmp.require(report["runId"] == installer and report["phase"] == "complete"
                and report["exercise"] == "E3Calibration" and report["exerciseProcessExit"] == "verified"
                and report["cleanupErrors"] == [], "protected installer did not verify cleanup")
    qmp.require(final["runner"], "native calibration runner result is absent")
    runner_bytes = courier.decode(final["runner"])
    courier.save(evidence / "guest-runner-result.json", runner_bytes)
    witness = courier.decode(final["witness"]) if final["witness"] else b""
    if witness:
        courier.save(evidence / "calibration.jsonl", witness)
    runner = json.loads(runner_bytes)
    qmp.require(runner["cleanupVerified"] is True and runner["calibrationMode"] == plan["mode"],
                "native calibration cleanup or mode is unverified")
    matched, clocks = {}, {}
    for action in ACTIONS:
        name = f"{nonce}-{action}"
        expected = args.receipts / f"{name}.json"
        delivered = final["receipts"][action]
        clock = final["clocks"][action]
        if not expected.exists():
            qmp.require(not delivered and not clock, "guest claims an undispatched calibration receipt")
            continue
        qmp.require(delivered and bool(clock) == (action != "focus-sink"),
                    f"host dispatched {action} but the correct guest receipt and clock set did not return")
        actual = courier.decode(delivered)
        courier.save(evidence / "guest-receipts" / f"{action}.receipt.json", actual)
        durable = expected.read_bytes()
        claim = (args.claims / name).read_text().strip()
        receipt = json.loads(durable)
        qmp.require(actual == durable and claim == receipt["requestSignature"],
                    f"{action} differs from the durable host receipt or one-shot claim")
        matched[action] = receipt
        if action == "focus-sink":
            continue
        clock_bytes = courier.decode(clock)
        owned = (args.receipts / f"{name}.clock.json").read_bytes()
        courier.save(evidence / "guest-receipts" / f"{action}.clock.json", clock_bytes)
        bracket = json.loads(owned)
        qmp.require(clock_bytes == owned and bracket["receiptSignature"] == receipt["signature"]
                    and hmac.compare_digest(bracket["signature"], qmp.signature(key, b"clock", bracket)),
                    f"{action} clock differs from the independently retained host bracket")
        clocks[action] = bracket
    calibrated = runner["calibrated"] is True and report["ok"] is True
    qmp.require(not calibrated or len(matched) == len(ACTIONS),
                "calibration result lacks all matched receipts or the independent witness")
    verify_witness(witness, key, plan, matched, clocks, runner)
    return dict(calibrationMode=plan["mode"], calibrated=calibrated,
                cleanupVerified=True, matchedHostReceipts=len(matched), runNonce=nonce)


def run(guest, args, plan, send=dispatch):
    evidence = args.evidence
    evidence.mkdir(mode=0o700)
    qmp.private_path(evidence, True)
    for directory in ("requests", "claims", "host-receipts", "guest-receipts"):
        (evidence / directory).mkdir(mode=0o700)
    args.claims = evidence / "claims"
    args.receipts = evidence / "host-receipts"
    host_plan = None
    nonce = installer = client = key = None
    failure = None
    try:
        for action in ACTIONS:
            envelope = courier.wait_for(guest, "request", 165 if not nonce else 24, "request",
                                       evidence=evidence, action=action)
            raw = courier.decode(envelope["request"])
            control = courier.decode(envelope["control"])
            args.request = evidence / "requests" / f"{action}.request.json"
            courier.save(args.request, raw)
            courier.save(evidence / "requests" / f"{action}.control.jsonl", control)
            key, request = qmp.read_request(args, args.name)
            qmp.require(request["action"] == action, "unexpected native calibration action")
            if action != "focus-sink":
                guest_clock(request, envelope["guestUnixNs"])
            if not nonce:
                installer = envelope["installerRun"]
                qmp.require(re.fullmatch("[0-9a-f]{32}", installer), "invalid protected installer run")
                nonce = request["runNonce"]
            qmp.require(envelope["installerRun"] == installer and request["runNonce"] == nonce,
                        "protected calibration run changed")
            client = check_request(control, request, plan, nonce, client)
            if host_plan is None:
                host_plan = dict(plan, runNonce=nonce, launcherPid=args.pid, uuid=str(args.uuid), name=args.name)
                courier.save(evidence / "bound-host-plan.json", qmp.canonical(host_plan).encode("ascii"))
            receipt = send(args, key, request, host_plan)
            accepted = json.loads(receipt)
            qmp.require(hmac.compare_digest(accepted["signature"], qmp.signature(key, b"receipt", accepted))
                        and accepted["requestSignature"] == request["signature"],
                        "locally captured calibration grant differs from the request")
            scope = dict(action=action, installerRun=installer, request=courier.encode(raw),
                         expiresUnixNs=request["expiresUnixNs"])
            payload = dict(scope, receipt=courier.encode(receipt))
            if action != "focus-sink":
                clock = make_clock(guest, request, envelope, accepted, key, scope)
                courier.save(args.receipts / f"{nonce}-{action}.clock.json", clock)
                payload["clock"] = courier.encode(clock)
            delivered = guest.call("receipt", timeout=8, **payload)
            qmp.require(delivered["state"] == "delivered" and courier.decode(delivered["receipt"]) == receipt
                        and delivered["clock"] == payload.get("clock"),
                        "guest did not preserve the exact calibration receipt and clock bracket")
    except (OSError, KeyError, TypeError, ValueError) as error:
        failure = str(error)
    if not installer:
        raise ValueError(failure or "no protected calibration run")
    result = finalize(guest, args, plan, installer, nonce, key)
    if failure:
        result.update(calibrated=False, error=failure)
    courier.save(evidence / "host-result.json", (json.dumps(result, sort_keys=True) + "\n").encode("ascii"))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", required=True)
    parser.add_argument("--route-pin", required=True, type=Path)
    parser.add_argument("--seal-key", required=True, type=Path)
    parser.add_argument("--evidence", required=True, type=Path)
    parser.add_argument("--plan", required=True, type=Path)
    args = parser.parse_args()
    try:
        qmp.require(re.fullmatch(r"Backstage-E2-[A-Za-z0-9_-]{1,70}", args.run), "invalid exact trial name")
        qmp.private_path(args.seal_key, False)
        plan = read_plan(args.plan)
        courier.verify_qmp_helper()
        route = courier.read_route(args.route_pin)
        scope = route.scope(args.evidence, args.seal_key)
        guest = courier.Guest(args.run, guest_program(plan), args.evidence, route)
        result = run(guest, scope, plan)
        print(json.dumps(result, sort_keys=True))
        return 0 if result["calibrated"] else 1
    except (OSError, KeyError, TypeError, ValueError) as error:
        parser.exit(1, f"E3 calibration host: {error}\n")


if __name__ == "__main__":
    raise SystemExit(main())
