"""Run the one-shot ordinary E3 focus diagnostic from the pinned medium console."""

import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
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


def wait_for_owned_foreground(window, pid):
    user32 = ctypes.WinDLL("user32", use_last_error=True)
    foreground = user32.GetForegroundWindow
    foreground.argtypes = []
    foreground.restype = wintypes.HWND
    owner_of = user32.GetWindowThreadProcessId
    owner_of.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    owner_of.restype = wintypes.DWORD
    deadline = time.monotonic() + 12
    while time.monotonic() < deadline:
        owner = wintypes.DWORD()
        if foreground() == window and owner_of(window, ctypes.byref(owner)) and owner.value == pid:
            return
        time.sleep(0.025)
    raise RuntimeError("The operator did not focus the exact owned test key sink")


def run(config, stage, output, jobs, child_class, checker):
    def start(name, image, *args):
        child = child_class(stage, output, name, image, args)
        jobs.append(child)
        return child

    pins = [config[field] for field in PINS]
    controller = start("controller", "backstage-display-probe.exe", "e3-owned",
                       *pins, output, "ordinary", "intrusion-yield")
    slot = controller.expect("slot-ready")
    nonce = slot["run_nonce"]
    sink = start("sink", "keys.exe", 26, nonce)
    owned = sink.expect("ready", timeout=3)
    sink_identity = checker.identity(dict(owned, sink_window=owned["window"]), "sink")
    require(owned["run_nonce"] == nonce and sink_identity[0] == sink.process.pid,
            "The key sink ready record did not match the owned process")
    print("Focus the window titled Backstage test key sink within 12 seconds. "
          "Keep the pointer outside the leased output and leave the sink in foreground.",
          flush=True)
    wait_for_owned_foreground(sink_identity[2], sink_identity[0])
    observer = start("observer", "events.exe", 7, slot["fixture_pid"], nonce, sink.process.pid)
    ready = observer.expect("ready", timeout=3)
    require(ready["run_nonce"] == nonce and checker.identity(ready, "foreground") == sink_identity,
            "The independent recorder did not start at the original sink")
    controller.send(f"bind {sink.process.pid}")
    controller.expect("ready", timeout=3)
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
    controller.send("yield")
    controller.expect("sink-after-fixture-yield", timeout=2)
    observer.expect("done", timeout=10)
    observer.join(3)
    controller.send("done")
    controller.join(8)
    sink.join(27)
    return checker.verify(controller.rows, observer.rows)


def main():
    require(len(sys.argv) == 2, "usage: run_e3_focus_control.py CONFIG.json")
    config = json.loads(Path(sys.argv[1]).read_bytes())
    stage = Path(__file__).resolve().parent
    check_stage(config, stage)
    # Isolated Python does not implicitly add the script directory.
    sys.path.insert(0, str(stage))
    import check_e3_focus_control as checker
    from run_e3_cursor import Child, write_json

    output = Path(config["output"])
    require(output.is_absolute(), "The private evidence directory must be absolute")
    output.mkdir()
    jobs = []
    result = {}
    try:
        result["measurement"] = run(config, stage, output, jobs, Child, checker)
    except Exception as error:
        result["error"] = str(error)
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
