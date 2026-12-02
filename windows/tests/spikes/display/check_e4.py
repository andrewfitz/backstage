"""Check recorded E4 evidence without opening a device or changing a display."""

import argparse
import json
from pathlib import Path
import sys

SCENARIOS = {"adapter-loss", "remote-desktop", "display-off"}
MAX_SAMPLE_GAP_MS = 500
RESUME_DELAY_MS = 3000


class EvidenceError(ValueError):
    pass


def require(condition, message):
    if not condition:
        raise EvidenceError(message)


def positive_integer(value):
    return type(value) is int and value > 0


def display_paths(observation):
    status = observation["display"]
    if status["ok"] is False:
        require(bool(status.get("error")), "CCD failure has no diagnostic")
        return None
    require(status["ok"] is True, "CCD status must be a boolean")
    paths = status["snapshot"]["paths"]
    require(isinstance(paths, list), "CCD paths must be a list")
    for path in paths:
        require(isinstance(path["adapter_instance"], str) and path["adapter_instance"],
                "CCD path lacks adapter identity")
        require(isinstance(path["monitor_path"], str), "CCD path lacks monitor identity")
        bounds = path["bounds"]
        require(type(bounds["x"]) is int and type(bounds["y"]) is int
                and positive_integer(bounds["width"]) and positive_integer(bounds["height"]),
                "Invalid CCD placement")
    return paths


def stable_paths(paths, hidden_instance):
    # Adapter LUID and CCD source/target numbers are valid within an adapter
    # lifetime. PnP identity and monitor paths survive adapter re-enumeration.
    originals = []
    hidden = []
    for path in paths:
        identity = (path["adapter_instance"].casefold(), path["monitor_path"].casefold())
        summary = (identity, path["bounds"], path["mode"])
        if identity[0] == hidden_instance:
            hidden.append(summary)
        else:
            originals.append(summary)
    return originals, hidden


def state_at(sample, slot):
    report = sample["observe"]["data"]["driver"]
    require(report["ok"] is True, "No pinned driver GET_STATE evidence")
    status = report["protocol"]["state"]
    require(report["protocol"]["version"]["interface_version"] == 1
            and report["protocol"]["version"]["max_slots"] == 8, "Wrong driver protocol")
    slots = status["slots"]
    require(isinstance(slots, list) and len(slots) == 8, "Missing driver slot state")
    for index, item in enumerate(slots):
        require(type(item["state"]) is int and item["state"] in (0, 1, 2)
                and item["owned_by_caller"] == 0, "Invalid read-only slot state")
        if index != slot - 1:
            require(item["state"] == 0, "Unrelated Backstage slot is in use")
    return status, slots[slot - 1]


def fixture_identity(fixture):
    identity = tuple(fixture[key] for key in ("pid", "created_ms", "hwnd"))
    require(all(positive_integer(part) for part in identity), "Missing fixture process or window identity")
    return identity


def pinned_device(device, instance):
    identity = tuple(device[key].casefold() for key in ("path", "instance", "class"))
    require(identity[0].startswith("\\\\?\\") and identity[1] == instance and identity[2],
            "Inspection did not use the pinned Backstage control interface")
    return identity


def needs_display(result):
    return result["ok"] is False and result.get("needs") == "display"


def verify_bundle(bundle):
    require(type(bundle["schema"]) is int and bundle["schema"] == 1,
            "Expected E4 evidence schema 1")
    scenario = bundle["scenario"]
    require(scenario in SCENARIOS, f"Unknown E4 scenario {scenario!r}")
    slot = bundle["slot"]
    require(type(slot) is int and 1 <= slot <= 8, "Invalid test slot")
    instance = bundle["driver_instance"].casefold()
    require(instance.startswith("root\\") and len(instance) > 5, "Expected a pinned root adapter instance")
    rows = bundle["samples"]
    require(isinstance(rows, list) and len(rows) >= 4, "Missing transition observations")

    last = None
    trigger_at = None
    restored_since = None
    suspended_at = None
    resumed_at = None
    for index, sample in enumerate(rows):
        native = sample["observe"]
        require(native["event"] == "observe", "Expected native inspect evidence")
        at = native["ms"]
        require(type(at) is int and at >= 0, "Invalid observation timestamp")
        if last is not None:
            require(0 < at - last <= MAX_SAMPLE_GAP_MS, "Out-of-order observation or sample gap")
        last = at

        evidence = native["data"]
        device = pinned_device(evidence["device"], instance)
        session = evidence["session"]
        owner = session["process"]
        require(positive_integer(owner) and session["elevated"] is False,
                "Observations need the ordinary owner-session token")
        console = session["console"]
        require(type(console) is int and 0 < console <= 0xffffffff, "Missing active console session")
        status, driver_slot = state_at(sample, slot)
        require(status["active_console_session_id"] == console,
                "Driver and Windows disagree about the console session")

        paths = display_paths(evidence)
        originals, hidden = stable_paths(paths, instance) if paths is not None else (None, None)
        signals = sample["signals"]
        power = signals["console_power"]
        remote = signals["remote_takeover"]
        adapter_enabled = signals["adapter_enabled"]
        require(power in ("on", "off") and type(remote) is bool and type(adapter_enabled) is bool,
                "Expected independent console power, RDP and adapter-state evidence")
        if scenario == "adapter-loss":
            triggered = not adapter_enabled and originals == []
        elif scenario == "remote-desktop":
            triggered = remote and console != owner
        else:
            triggered = power == "off"
        healthy = (adapter_enabled and bool(originals) and power == "on" and not remote
                   and console == owner and session["desktop"] == "Default")

        fixture = sample["fixture"]
        require(fixture["alive"] is True and fixture["foreground"] is False,
                "Fixture exited or activated")
        require(type(fixture["activation_events"]) is int and fixture["activation_events"] == 0
                and type(fixture["console_exposures"]) is int and fixture["console_exposures"] == 0,
                "Observed fixture activation or exposure on a console output")
        identity = fixture_identity(fixture)
        backend = sample["backend"]
        if index == 0:
            require(healthy and backend == "display" and driver_slot["state"] == 1 and len(hidden) == 1
                    and driver_slot["owner_session_id"] == owner and fixture["visible"] is True,
                    "Incomplete display baseline")
            require(all(path[0][1] for path in originals + hidden), "Baseline is missing monitor device paths")
            initial = (owner, identity, originals, hidden, device)
            continue

        require(device == initial[4], "Device interface changed during the run")
        require((owner, identity) == initial[:2], "Owner session or fixture was replaced")
        if triggered and trigger_at is None:
            trigger_at = at
        if backend == "suspended":
            require(resumed_at is None, "A second suspension requires a separate evidence run")
            require(trigger_at is not None, "Suspension lacks evidence of its trigger")
            require(driver_slot["state"] == 0 and (hidden is None or not hidden)
                    and fixture["visible"] is False, "Suspended fixture is visible or slot remains active")
            require(needs_display(sample["pixels"]) and needs_display(sample["coordinate_input"])
                    and sample["uia"]["ok"] is True, "Suspended commands did not follow the display contract")
            if suspended_at is None:
                suspended_at = at
            if healthy:
                require(originals == initial[2], "The original console layout changed during recovery")
                if restored_since is None:
                    restored_since = at
            else:
                restored_since = None
        elif backend == "display":
            if suspended_at is None:
                # A sample may land after the trigger and before suspension.
                if healthy:
                    require(originals == initial[2] and hidden == initial[3]
                            and driver_slot["state"] == 1 and driver_slot["owner_session_id"] == owner
                            and fixture["visible"] is True, "The pre-suspension baseline changed")
                else:
                    require(triggered, "Display degraded without an observed trigger")
                continue
            require(suspended_at is not None and restored_since is not None,
                    "Display resumed before a witnessed suspension and recovery")
            require(healthy and at - restored_since >= RESUME_DELAY_MS,
                    "Display resumed before three seconds of witnessed healthy conditions")
            require(driver_slot["state"] == 1 and driver_slot["owner_session_id"] == owner
                    and originals == initial[2] and hidden == initial[3]
                    and fixture["visible"] is True, "Display did not restore the original layout and fixture")
            if resumed_at is None:
                resumed_at = at
        else:
            raise EvidenceError(f"Unexpected display mode {backend!r}")

    require(resumed_at is not None, "Evidence does not include a complete recovery")
    return {"ok": True, "scenario": scenario, "samples": len(rows),
            "trigger_at_ms": trigger_at, "suspended_at_ms": suspended_at, "resumed_at_ms": resumed_at}


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, f"Duplicate evidence key {key!r}")
        result[key] = value
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("evidence", type=Path)
    args = parser.parse_args()
    try:
        bundle = json.loads(args.evidence.read_text(encoding="utf-8-sig"), object_pairs_hook=unique_object)
        result = verify_bundle(bundle)
    except (OSError, ValueError, TypeError, KeyError, IndexError, AttributeError) as error:
        print(json.dumps({"ok": False, "error": str(error)}), file=sys.stderr)
        return 1
    print(json.dumps(result))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
