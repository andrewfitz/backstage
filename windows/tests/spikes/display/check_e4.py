"""Check recorded E4 evidence without opening a device or changing a display."""

import argparse
import json
from pathlib import Path
import re
import sys

SCENARIOS = {"adapter-loss", "remote-desktop", "display-off"}
MAX_SAMPLE_GAP_MS = 500
RESUME_DELAY_MS = 3000
CONSOLE_DISPLAY_STATE = "6fe69556-704a-47a0-8f24-c28d936fda47"
CONTROL_CLASS = "{75af3b33-656e-4d8b-b70a-2b58b93ebb38}"
TEST_INSTANCE = r"root\backstagedisplay\0000"
DN_STARTED = 8
CM_PROB_DISABLED = 22
WTS_ACTIVE = 0
WTS_RDP = 2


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
    require(identity[0].startswith("\\\\?\\") and identity[1] == instance
            and identity[2] == CONTROL_CLASS,
            "Inspection did not use the pinned Backstage control interface")
    return identity


def needs_display(result):
    return result["ok"] is False and result.get("needs") == "display"


def independent_state(samples, nonce, adapter, owner):
    """Match independent source snapshots to the immediately following inspect."""
    previous_power = None
    previous_at = -1
    for row in samples:
        require(row["event"] == "signals" and row["run_nonce"] == nonce
                and type(row["owner_session"]) is int and row["owner_session"] == owner,
                "Independent trace scope changed")
        at = row["ms"]
        require(type(at) is int and at > previous_at, "Invalid independent trace order")
        require(previous_at == -1 or at - previous_at <= MAX_SAMPLE_GAP_MS,
                "Independent trigger trace contains a sampling gap")
        previous_at = at
        cm = row["adapter"]
        require(cm["instance"].casefold() == adapter and type(cm["status"]) is int
                and 0 <= cm["status"] <= 0xffffffff and type(cm["problem"]) is int,
                "Independent PnP observer used a different adapter or invalid status")
        started = bool(cm["status"] & DN_STARTED)
        enabled = started and cm["problem"] == 0
        disabled = not started and cm["problem"] == CM_PROB_DISABLED
        require(enabled or disabled, "PnP adapter state is neither started nor explicitly disabled")
        power = row["power"]
        event_at = power["notified_ms"]
        state = power["value"]
        generation = power["generation"]
        require(power["setting"].casefold() == CONSOLE_DISPLAY_STATE
                and type(state) is int and state in (0, 1, 2)
                and positive_integer(generation)
                and type(event_at) is int and 0 <= event_at <= at,
                "Missing or invalid console display-power notification")
        missed_transition = False
        if previous_power is not None:
            previous_time, previous_value, previous_generation = previous_power
            require(event_at >= previous_time and generation >= previous_generation
                    and (generation != previous_generation or state == previous_value)
                    and (generation != previous_generation + 1 or state != previous_value),
                    "Console power changed without a new native notification")
            missed_transition = generation - previous_generation > 1
        previous_power = event_at, state, generation

        wts = row["sessions"]
        require(isinstance(wts, list) and wts, "Expected an independent WTS session inventory")
        ids = set()
        rdp = set()
        for session in wts:
            sid, connect, protocol = session["id"], session["connect"], session["protocol"]
            require(type(sid) is int and 0 <= sid < 0xffffffff and sid not in ids
                    and type(connect) is int and 0 <= connect <= 9,
                    "Invalid independent WTS session record")
            ids.add(sid)
            if connect == WTS_ACTIVE:
                require(type(protocol) is int and protocol in (0, WTS_RDP),
                        "An active WTS session lacks a verified console or RDP protocol")
                if protocol == WTS_RDP:
                    require(sid != 0, "WTS service session cannot be the remote interactive session")
                    rdp.add(sid)
        require(owner in ids and len(rdp) <= 1, "Ambiguous independent owner/RDP session evidence")
        yield at, state, next(iter(rdp), None), enabled, event_at, missed_transition


def verify_bundle(bundle):
    require(type(bundle["schema"]) is int and bundle["schema"] == 2,
            "Expected E4 evidence schema 2 with independent trigger records")
    scenario = bundle["scenario"]
    require(scenario in SCENARIOS, f"Unknown E4 scenario {scenario!r}")
    slot = bundle["slot"]
    require(type(slot) is int and 1 <= slot <= 8, "Invalid test slot")
    instance = bundle["driver_instance"].casefold()
    require(instance == TEST_INSTANCE, "Expected the exact Backstage test devnode instance")
    rows = bundle["samples"]
    require(isinstance(rows, list) and len(rows) >= 4, "Missing transition observations")
    nonce = bundle["run_nonce"]
    require(isinstance(nonce, str) and re.fullmatch(r"[0-9a-f]{32}", nonce),
            "Invalid E4 run nonce")
    owner_id = bundle["owner_session"]
    require(positive_integer(owner_id), "Missing exact owner session")
    adapter = bundle["console_adapter_instance"].casefold()
    require(adapter and adapter != instance, "Expected a separately pinned original adapter instance")
    independent = list(independent_state(bundle["independent"], nonce, adapter, owner_id))
    cursor = 0
    preceding = None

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
        uninterrupted = True
        while cursor < len(independent) and independent[cursor][0] <= at:
            preceding = independent[cursor]
            _, observed_power, observed_remote, observed_adapter, _, missed_transition = preceding
            uninterrupted &= (observed_power == 1 and observed_remote is None and observed_adapter
                              and not missed_transition)
            cursor += 1
        require(preceding is not None and at - preceding[0] <= MAX_SAMPLE_GAP_MS,
                "Native inspect lacks contemporaneous independent trigger evidence")
        _, power, remote, adapter_enabled, power_event_at, _ = preceding

        evidence = native["data"]
        device = pinned_device(evidence["device"], instance)
        session = evidence["session"]
        owner = session["process"]
        require(type(owner) is int and owner == owner_id and session["elevated"] is False,
                "Observations need the ordinary owner-session token")
        console = session["console"]
        require(type(console) is int and 0 < console <= 0xffffffff, "Missing active console session")
        status, driver_slot = state_at(sample, slot)
        require(status["active_console_session_id"] == console,
                "Driver and Windows disagree about the console session")
        require(driver_slot["state"] != 1 or driver_slot["owner_session_id"] == owner,
                "The active test lease is owned by a different console session")

        paths = display_paths(evidence)
        originals, hidden = stable_paths(paths, instance) if paths is not None else (None, None)
        if scenario == "adapter-loss":
            triggered = not adapter_enabled and originals == [] and power == 1 and remote is None
        elif scenario == "remote-desktop":
            triggered = (remote is not None and console != owner and console in (remote, 0xffffffff)
                         and power == 1 and adapter_enabled)
        else:
            triggered = (index > 0 and power == 0 and power_event_at >= baseline_at
                         and adapter_enabled and remote is None)
        healthy = (adapter_enabled and bool(originals) and power == 1 and remote is None
                   and console == owner and session["desktop"] == "Default")
        require(paths is not None or (scenario == "remote-desktop" and triggered),
                "CCD observations may be inaccessible only during a verified RDP transition")

        fixture = sample["fixture"]
        require(fixture["alive"] is True and fixture["foreground"] is False,
                "Fixture exited or activated")
        require(type(fixture["activation_events"]) is int and fixture["activation_events"] == 0
                and type(fixture["console_exposures"]) is int and fixture["console_exposures"] == 0,
                "Observed fixture activation or exposure on a console output")
        identity = fixture_identity(fixture)
        corroboration = sample["ownership"]
        require(corroboration["run_nonce"] == nonce
                and type(corroboration["owner_session"]) is int and corroboration["owner_session"] == owner
                and type(corroboration["slot"]) is int and corroboration["slot"] == slot
                and pinned_device(corroboration["device"], instance) == device
                and fixture_identity(corroboration) == identity,
                "Private runner, pinned driver, or owned fixture identity disagrees")
        measured = corroboration["ms"]
        require(type(measured) is int and at - MAX_SAMPLE_GAP_MS <= measured <= at,
                "Private fixture or lease observation is stale")
        backend = sample["backend"]
        require(type(corroboration["owns_slot"]) is bool
                and corroboration["owns_slot"] == (driver_slot["state"] == 1),
                "Private runner did not attest the observed lease state")
        if index == 0:
            require(healthy and backend == "display" and driver_slot["state"] == 1 and len(hidden) == 1
                    and driver_slot["owner_session_id"] == owner and fixture["visible"] is True,
                    "Incomplete display baseline")
            require(all(path[0][1] for path in originals + hidden), "Baseline is missing monitor device paths")
            require(any(path[0][0] == adapter for path in originals),
                    "Pinned console adapter is absent from the original CCD paths")
            if scenario == "adapter-loss":
                require(all(path[0][0] == adapter for path in originals),
                        "Adapter-loss baseline has an unpinned original adapter")
            baseline_at = at
            initial = (owner, identity, originals, hidden, device)
            continue

        require(device == initial[4], "Device interface changed during the run")
        require((owner, identity) == initial[:2], "Owner session or fixture was replaced")
        if not uninterrupted:
            restored_since = None
        if backend == "suspended":
            require(resumed_at is None, "A second suspension requires a separate evidence run")
            if suspended_at is None:
                require(triggered, "Suspension lacks current independent evidence of its trigger")
                if trigger_at is None:
                    trigger_at = at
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
                dimmed = (power == 2 and adapter_enabled and remote is None
                          and console == owner and session["desktop"] == "Default")
                if healthy or dimmed:
                    trigger_at = None
                    require(originals == initial[2] and hidden == initial[3]
                            and driver_slot["state"] == 1 and driver_slot["owner_session_id"] == owner
                            and fixture["visible"] is True, "The pre-suspension baseline changed")
                else:
                    require(triggered, "Display degraded without an observed trigger")
                    if trigger_at is None:
                        trigger_at = at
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
    require(trigger_at is not None, "Evidence does not include a witnessed trigger")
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
