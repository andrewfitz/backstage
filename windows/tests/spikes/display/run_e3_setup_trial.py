"""Run an E3 edge positive control with a separately observed setup reset."""

import re
import subprocess
import time
from uuid import UUID


def within_edge(contains, slot, origin, candidate, maximum):
    return (candidate[1] == origin[1] and 1 <= origin[0] - candidate[0] <= maximum
            and contains(slot, candidate))


def exercise_setup(config, output, jobs, stage, tools, ops, result):
    require = ops["require"]
    mode = config["calibrationMode"]
    guarded = mode in ops["GUARDED_SETUP_MODES"]
    wide = mode == ops["WIDE_GUARD_MODE"]
    key = bytes.fromhex(config["sealKey"])
    require(len(key) == 32 and any(key) and type(config["launcherPid"]) is int and config["launcherPid"] > 0
            and re.fullmatch(r"backstage-e3-[0-9a-f]{12}", config["qemuName"]), "invalid E3 recovery route pin")
    uuid = str(UUID(config["vmUuid"]))
    origin = list(tools["point"](config["focusOrigin"]))
    move = config["crossMove"]
    expected = ops["delta"](move)
    limit = config["maximumPhysicalDelta"]
    require(origin == ([0, 32] if wide else [0, 0]) and expected == [-8, 0]
            and type(limit) is int and 1 <= limit <= 16
            and config["expectedDisplacement"] is None, "invalid independently pinned edge-setup motion")
    if wide:
        require(limit == 16 and config["focusPrimaryBounds"] == dict(x=0, y=0, width=1024, height=768)
                and config["focusSlotBounds"] == dict(x=-1920, y=-1016, width=1920, height=1080),
                "wider-edge trial requires the exact protected 64-pixel topology")

    def start(name, image, *arguments):
        job = tools["Child"](stage, output, name, image, arguments)
        jobs.append(job)
        return job

    guest = [config[field] for field in ("computer", "machineGuid", "mac", "devicePath", "instanceId", "interfaceGuid")]
    phase = "cursor-owned-setup-guarded" if guarded else "cursor-owned-setup"
    if wide:
        phase = "cursor-owned-setup-64-guarded"
    control = start("control", "backstage-display-probe.exe", "e3-owned", *guest, output, "ordinary", phase)
    if wide:
        placement = control.expect("diagnostic-edge-placement")["data"]
        require(placement["sharedEdgePixels"] == 64 and placement["persisted"] is False
                and placement["primaryBounds"] == config["focusPrimaryBounds"]
                and placement["slotBounds"] == config["focusSlotBounds"]
                and placement["savedBefore"] == placement["savedAfter"],
                "diagnostic CCD readback differs from the independent 64-pixel pin")
    slot = control.expect("slot-ready")
    bounds, contains = tools["bounds"], tools["contains"]
    primary, slot_rect = bounds(config["focusPrimaryBounds"]), bounds(slot["bounds"])
    near = (origin[0] - 1, origin[1])
    require(slot["bounds"] == config["focusSlotBounds"] and contains(primary, origin)
            and not contains(primary, near) and contains(slot_rect, near)
            and contains(slot_rect, (origin[0] - limit, origin[1])),
            "the independently pinned physical edge is unavailable")

    nonce = slot["run_nonce"]
    scope = dict(runNonce=nonce, uuid=uuid, qemuName=config["qemuName"], launcherPid=config["launcherPid"],
                 calibrationMode=mode, origin=origin, primaryBounds=list(primary), slotBounds=slot["bounds"],
                 expectedDisplacement=None, maximumPhysicalDelta=limit)
    sink = start("sink", "keys.exe", 75, nonce)
    ready = sink.expect("ready")
    setup = tools["SinkSetup"](sink.process, ready, stage, nonce, (primary, slot_rect, tuple(origin), near))
    events = None
    commission = None
    with setup.physical_coordinates():
        sink_bounds, focus = setup.prepare()
        require(focus["foregroundObserved"] and focus["fallbackClientPoint"] is None,
                "ordinary focus to the exact edge-setup sink was not observed")
        focus["destination"] = None
        ops["grant"](output, tools, "focus-sink", dict(scope, sink=ready, bounds=sink_bounds, focus=focus,
                     clientBounds=ops["physical_client"](setup)), key)
        setup.verify(sink_bounds, stage_pointer=True)
        observer = start("observer", "guard-observe.exe", "--e8-challenger", ready["sink_pid"], slot["fixture_pid"])
        observer.expect("ready")
        if guarded:
            events = start("events", "events.exe", 51, slot["fixture_pid"], nonce, ready["sink_pid"])
            observed = events.expect("ready")
            require(observed["sink_foreground"] and not observed["fixture_foreground"]
                    and observed["fixture_birth_100ns"] == slot["fixture_birth_100ns"]
                    and observed["sink_birth_100ns"] == ready["sink_birth_100ns"]
                    and int(observed["sink_window"], 16) == setup.hwnd,
                    "event recorder did not bind the expected foreground sink and leased fixture")
        setup.verify(sink_bounds)
        raw = ops["RawMouse"](setup, tools["winapi"])
        try:
            control.send(f'bind {ready["sink_pid"]}')
            baseline_arm_started = time.monotonic()
            control.send("arm-baseline")
            armed = control.expect("baseline-armed")
            require([armed["x"], armed["y"]] == origin, "native positive control did not arm at the pinned origin")
            quiet = []
            raw.pump(quiet)
            require(not quiet, "unexpected pointer activity before the baseline grant")
            baseline, frames, clock = ops["grant"](output, tools, "cross-baseline", dict(scope, approvedMove=move), key, raw,
                                                 baseline_arm_started=baseline_arm_started)
            control.send("crossing")
            if wide:
                native = control.expect("baseline-attempt")
                independent = ops["actual_point"](setup, sink_bounds)
                attempt = dict(scope, action=baseline["action"], requestId=baseline["requestId"],
                               requestSignature=baseline["requestSignature"], receiptSignature=baseline["signature"],
                               raw=frames, native=native, clock=clock, position=independent)
                attempt["signature"] = tools["signature"](key, b"calibration-attempt", attempt)
                tools["write_json"](output / "baseline-attempt.json", attempt)
                ops["checked_frame"](frames, expected, clock)
                require(native["inside_hidden"] is True and [native["x"], native["y"]] == independent
                        and within_edge(contains, slot_rect, origin, independent, limit),
                        "The wider-edge unguarded positive control did not cross within scope")
                control.send("confirm-positive")
            crossed = control.expect("baseline-crossing")
            traveled = ops["actual_point"](setup, sink_bounds)
            ops["witness"](output, tools, scope, baseline, dict(raw=frames, native=crossed, position=traveled, clock=clock), key)
            device = ops["checked_frame"](frames, expected, clock)["device"]
            require(traveled == [crossed["x"], crossed["y"]] and within_edge(contains, slot_rect, origin, traveled, limit),
                    "physical crossing landed outside the authorized leased edge")
            _, observed_rect, primary_point = setup.monitor(traveled)
            require(observed_rect == slot_rect and not primary_point, "positive control did not land on the current leased output")
            observer.send("crossing")
            positive = observer.expect("crossing")
            require(positive["trial"] == 1 and positive["inside_hidden"], "independent observer missed the positive crossing")

            control.send("authorize-setup-reset")
            permit = control.expect("setup-reset-ready")
            require(permit["guardArmed"] is False and [permit["x"], permit["y"]] == traveled
                    and ops["actual_point"](setup, sink_bounds) == traveled,
                    "exact disarmed reset authorization did not verify")
            quiet = []
            raw.pump(quiet)
            require(not quiet, "additional raw motion arrived before the local reset")
            setup.verify(sink_bounds, stage_pointer=True)
            settle = time.monotonic() + 0.08
            while time.monotonic() < settle:
                raw.pump(quiet)
                time.sleep(0.01)
            require(not quiet, "raw input during the setup reset made the result inconclusive")
            setup.verify(sink_bounds)
            control.send("returned")
            native = control.expect("setup-reset-observed")
            reset_position = ops["actual_point"](setup, sink_bounds)
            require(native["guardArmed"] is False and [native["x"], native["y"]] == origin == reset_position,
                    "both physical reset samples must match the exact origin")
            reset = dict(scope, action="owned-setup-reset", requestId=baseline["requestId"],
                         requestSignature=baseline["requestSignature"], receiptSignature=baseline["signature"],
                         before=traveled, target=origin, native=native, position=reset_position, rawReportsDuringReset=0)
            reset["signature"] = tools["signature"](key, b"calibration-reset", reset)
            tools["write_json"](output / "cursor-reset.json", reset)
            result["cursorResetVerified"] = True
        finally:
            raw.close()

        if guarded:
            control.expect("ready")
            setup.verify(sink_bounds)
            control.send("arm")
            require(control.expect("armed")["trial"] == 1, "native guard did not arm exactly one crossing")
            controlled, _, _ = ops["grant"](output, tools, "cross-guarded", dict(scope, approvedMove=move,
                                            baselinePosition=traveled, resetSignature=reset["signature"]), key)
            require(controlled["move"] == baseline["move"] and controlled["mouseDevices"] == baseline["mouseDevices"],
                    "positive control and guarded hardware route or vector differ")
            control.send("crossing")
            hook = control.expect("mouse_hook")
            native = control.expect("crossing")
            observer.send("crossing")
            observed = observer.expect("crossing")
            require(hook["trial"] == 1 and native["trial"] == 1 and native["inside_hidden"] is False
                    and observed["trial"] == 2 and observed["inside_hidden"] is False,
                    "independent witness did not verify one guarded suppression")
            setup.verify(sink_bounds)
        observer.send("focus")
        focus_check = observer.expect("focus")
        require(focus_check["front_restored"] and not focus_check["challenger_foreground"],
                "the original owned sink lost foreground")
        observer.send("done")
        observer.expect("done")
        observer.join(5)

        if events:
            while events.process.poll() is None:
                try:
                    events.process.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    control.send("verify")
                    control.expect("verified", 5)
            events.join(3)
            finished = events.expect("done", 5)
            require(finished["sink_foreground"] and not finished["fixture_foreground"]
                    and not any(row["event"] == "foreground" and not row["sink"] for row in events.rows)
                    and any(row["event"] == "cursor" and row["position_changed"] for row in events.rows),
                    "native event recorder did not witness movement and stable owned foreground")

        control.send("done")
        if guarded:
            commission = control.expect("cursor-commissioned")
            require(commission["count"] == 1 and commission["duration_ns"] == hook["duration_ns"],
                    "guarded callback count or timing evidence differs")
        control.expect("done")
        control.join(8)
    sink.expect("done", 80)
    sink.join(5)
    return dict(rawDevice=device, forward=expected,
                displacement=[traveled[0] - origin[0], traveled[1] - origin[1]],
                baselinePosition=traveled, resetPosition=origin, guard=commission)
