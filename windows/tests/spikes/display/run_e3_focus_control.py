"""Run the one-shot ordinary E3 focus diagnostic from the pinned medium console."""

import hashlib
import json
from datetime import datetime, timedelta, timezone
from pathlib import Path
from subprocess import TimeoutExpired
import sys
import time


FILES = (
    "backstage-display-probe.exe", "e8-launch.exe", "e8-fixture.exe", "events.exe",
    "keys.exe", "run_e3_cursor.py", "check_e3_focus_control.py", "run_e3_focus_control.py",
)
PINS = ("computer", "machineGuid", "mac", "devicePath", "instanceId", "interfaceGuid")


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def check_stage(config, stage):
    require(set(config["inputs"]) == set(FILES), "Expected one hash for every staged file")
    for name in FILES:
        digest = hashlib.sha256((stage / name).read_bytes()).hexdigest()
        require(digest == config["inputs"][name], f"Stage hash mismatch for {name}")

def activate_owned_sink(setup, slot_ready, sink_ready, output, write_json):
    with setup.physical_coordinates():
        original, _ = setup.primary_sink_snapshot()
        before = setup.physical_cursor()
        slot = slot_ready["bounds"]
        require(not (slot["x"] <= before[0] < slot["x"] + slot["width"]
                     and slot["y"] <= before[1] < slot["y"] + slot["height"]),
                "The physical pointer started inside the leased display")
        previously_focused = setup.foreground() == setup.hwnd
        accepted = setup.request_owned_foreground()
        observed_bounds, _ = setup.primary_sink_snapshot()
        focused = setup.foreground() == setup.hwnd
        after = setup.physical_cursor()
        write_json(output / "sink-native-setup.json", {
            "run_nonce": slot_ready["run_nonce"], "controller_slot_ready": slot_ready,
            "sink_ready": sink_ready, "sink_thread": setup.thread, "window_bounds": original,
            "foreground_already_owned": previously_focused,
            "native_request_accepted": accepted, "owned_foreground_observed": focused,
            "pointer_before": before, "pointer_after": after,
            "geometry_preserved": observed_bounds == original,
        })
        require(observed_bounds == original and before == after and focused
                and (previously_focused or accepted),
                "Protected native setup did not attain exact owned foreground with unchanged pointer and geometry")


def wait_for_owned_foreground(setup, slot_ready, sink_ready, output, write_json):
    with setup.physical_coordinates():
        original, center = setup.primary_sink_snapshot()
        slot = slot_ready["bounds"]
        outside = not (slot["x"] <= center.x < slot["x"] + slot["width"]
                       and slot["y"] <= center.y < slot["y"] + slot["height"])
        require(outside, "The owned sink setup point is inside the leased display")
        deadline = time.monotonic() + 18
        if setup.foreground() != setup.hwnd:
            setup.check_fallback_point(center)
            remaining = deadline - time.monotonic()
            require(remaining > 0, "The owned sink setup window expired before publication")
            write_json(output / "sink-click-target.json", {
                "run_nonce": slot_ready["run_nonce"], "sink_pid": setup.pid,
                "sink_birth_100ns": setup.birth, "sink_thread": setup.thread,
                "sink_window": hex(setup.hwnd), "window_bounds": original,
                "physical_client_point": [center.x, center.y],
                "setup_window_seconds": 18,
                "setup_expires_utc": (datetime.now(timezone.utc)
                                      + timedelta(seconds=remaining)).isoformat(),
                "controller_slot_ready": slot_ready,
                "sink_ready": sink_ready,
            })
        while time.monotonic() < deadline:
            observed, _ = setup.primary_sink_snapshot()
            require(observed == original, "The owned sink moved during setup")
            if setup.foreground() == setup.hwnd:
                return
            time.sleep(0.025)
        raise RuntimeError("The operator did not focus the exact owned test key sink")


def run(config, stage, output, jobs, child_class, checker, sink_setup, write_json):
    def start(name, image, *args):
        child = child_class(stage, output, name, image, args)
        jobs.append(child)
        return child

    count = config.get("focusTrials", 1)
    require(type(count) is int and count in (1, 2, 10_000), "Expected an admitted focus trial count")
    phase = "intrusion-yield" if count == 1 else f"intrusion-repeat-{count}"
    limit = 1120 if count == 10_000 else 45
    deadline = time.monotonic() + (1090 if count == 10_000 else 40)
    pins = [config[field] for field in PINS]
    controller = start("controller", "backstage-display-probe.exe", "e3-owned",
                       *pins, output, "ordinary", phase)
    slot = controller.expect("slot-ready")
    nonce = slot["run_nonce"]
    sink = start("sink", "keys.exe", limit, nonce, "--finish-stdin")
    owned = sink.expect("ready", timeout=3)
    sink_identity = checker.identity(dict(owned, sink_window=owned["window"]), "sink")
    require(owned["run_nonce"] == nonce and sink_identity[0] == sink.process.pid,
            "The key sink ready record did not match the owned process")
    setup = sink_setup(sink.process, owned, stage, nonce)
    mode = config.get("setupMode", "native-owned")
    if mode == "manual-owned":
        wait_for_owned_foreground(setup, slot, owned, output, write_json)
    else:
        require(mode == "native-owned", "Unknown protected focus setup mode")
        activate_owned_sink(setup, slot, owned, output, write_json)
    observer = start("observer", "events.exe", limit if count > 1 else 20, slot["fixture_pid"], nonce,
                     sink.process.pid, "--finish-stdin")
    ready = observer.expect("ready", timeout=3)
    require(ready["run_nonce"] == nonce and checker.identity(ready, "foreground") == sink_identity,
            "The independent recorder did not start at the original sink")
    controller.send(f"bind {sink.process.pid}")
    controller.expect("ready", timeout=3)
    for trial in range(1, count + 1):
        require(time.monotonic() < deadline, "Protected focus trial deadline expired before dispatch")
        controller.send("focus")
        attempted = controller.expect("activation_attempt", timeout=2)
        notice = controller.expect("guard-interruption-observed", timeout=2)
        taken = observer.expect("foreground", timeout=2)
        challenge = checker.identity(attempted, "fixture")
        require(taken["run_nonce"] == notice["run_nonce"] == nonce
                and challenge[0] == slot["fixture_pid"] and challenge[1] == slot["fixture_birth_100ns"]
                and challenge == checker.identity(taken, "foreground")
                and challenge == checker.identity(notice, "foreground")
                and taken["foreground_thread"] == notice["foreground_thread"]
                and attempted["qpc"] <= taken["qpc"],
                "The independent recorder did not see the exact owned activation")
        if count > 1:
            require(attempted["attempt_id"] == notice["attempt_id"] == trial,
                    "The exact guard notice belongs to another focus trial")
        controller.send(f"yield {nonce}")
        controller.expect("sink-after-fixture-yield", timeout=2)
        restored = observer.expect("foreground", timeout=2)
        require(restored["run_nonce"] == nonce
                and checker.identity(restored, "foreground") == sink_identity
                and restored["foreground_thread"] == ready["foreground_thread"],
                "The independent recorder did not see the original sink return")
        if trial < count:
            controller.send(f"rearm {nonce} {trial}")
            armed = controller.expect("focus-cycle-rearmed", timeout=2)
            require(armed["run_nonce"] == nonce and armed["attempt_id"] == trial
                    and checker.identity(armed, "foreground") == sink_identity
                    and restored["qpc"] <= armed["qpc"],
                    "The fresh guard did not rearm behind the exact restored sink")
    observer.send(f"finish {nonce}")
    observer.expect("done", timeout=10)
    observer.join(3)
    controller.send("done")
    controller.join(8)
    sink.send(f"finish {nonce}")
    sink.join(5)
    return (checker.verify(controller.rows, observer.rows) if count == 1
            else checker.verify_repeat(controller.rows, observer.rows, count))


def finish_failed_recorders(jobs):
    controller = next((job for job in jobs if job.name == "controller"), None)
    slot = next((row for row in controller.rows if row["event"] == "slot-ready"), None) if controller else None
    if slot is None:
        return []
    errors = []
    for job in reversed(jobs):
        if job.name in {"observer", "sink"} and job.process.poll() is None:
            try:
                job.send(f"finish {slot['run_nonce']}")
                job.join(5)
            except (RuntimeError, OSError, TimeoutExpired) as error:
                errors.append(f"{job.name}: {error}")
    return errors


def main():
    require(len(sys.argv) == 2, "usage: run_e3_focus_control.py CONFIG.json")
    config = json.loads(Path(sys.argv[1]).read_bytes())
    stage = Path(__file__).resolve().parent
    check_stage(config, stage)
    # Isolated Python does not implicitly add the script directory.
    sys.path.insert(0, str(stage))
    import check_e3_focus_control as checker
    from run_e3_cursor import Child, SinkSetup, write_json

    output = Path(config["output"])
    require(output.is_absolute(), "The private evidence directory must be absolute")
    output.mkdir()
    jobs = []
    result = {}
    try:
        result["measurement"] = run(config, stage, output, jobs, Child, checker, SinkSetup, write_json)
    except Exception as error:
        result["error"] = str(error)
        result["recorderCleanupErrors"] = finish_failed_recorders(jobs)
    finally:
        result["processes"] = []
        for job in jobs:
            try:
                result["processes"].append(job.finish())
            except Exception as error:
                result["processes"].append({"name": job.name, "joined": False, "errors": [str(error)]})
        controller = next((job for job in jobs if job.name == "controller"), None)
        reports = [row.get("data", {}) for row in controller.rows
                   if row.get("event") == "production-cleanup"] if controller else []
        result["cleanupVerified"] = len(reports) == 1 and all(
            reports[0].get(field) is True for field in
            ("allSlotsFree", "originalTopologyRestored", "originalSavedTopologyRestored")
        ) and reports[0].get("releaseErrors") == []
        result["diagnosticComplete"] = bool("measurement" in result and result["cleanupVerified"]
            and len(result["processes"]) == 3 and all(
                row["joined"] and row["exit"] == 0 and not row["forced"] and not row["errors"]
                for row in result["processes"]
            ))
        write_json(output / "result.json", result)
    return 0 if result["diagnosticComplete"] else 1


if __name__ == "__main__":
    sys.exit(main())
