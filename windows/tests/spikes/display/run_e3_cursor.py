"""Run the one-callback E3 commissioning protocol from the pinned medium console."""

import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
from queue import Empty, Queue
import subprocess
import sys
from threading import Thread
import time
from uuid import UUID


def require(value, message):
    if not value:
        raise RuntimeError(message)


def write_json(path, data):
    pending = path.with_suffix(".pending")
    with pending.open("x", encoding="ascii") as output:
        json.dump(data, output, indent=2)
    pending.rename(path)


class Child:
    def __init__(self, stage, output, name, image, arguments):
        self.name = name
        self.rows = []
        self.messages = Queue()
        self.stderr = (output / f"{name}.stderr.txt").open("xb")
        try:
            self.process = subprocess.Popen([str(stage / image), *map(str, arguments)],
                                            cwd=stage, stdin=subprocess.PIPE,
                                            stdout=subprocess.PIPE, stderr=self.stderr,
                                            encoding="utf-8",
                                            creationflags=subprocess.CREATE_NO_WINDOW)
        except BaseException:
            self.stderr.close()
            raise
        self.reader = Thread(target=self.read_stdout, args=(output,), daemon=True)
        self.reader.start()

    def read_stdout(self, output):
        try:
            with (output / f"{self.name}.jsonl").open("x", encoding="utf-8") as log:
                for line in self.process.stdout:
                    log.write(line)
                    log.flush()
                    row = json.loads(line)
                    self.rows.append(row)
                    self.messages.put(row)
        finally:
            self.messages.put(None)

    def expect(self, event, timeout=20):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                row = self.messages.get(timeout=max(0, deadline - time.monotonic()))
            except Empty:
                break
            if row is None:
                raise RuntimeError(f"{self.name} exited before {event}")
            if row["event"] == event:
                return row
        raise RuntimeError(f"{self.name} timed out before {event}")

    def send(self, text):
        self.process.stdin.write(text + "\n")
        self.process.stdin.flush()

    def join(self, timeout):
        code = self.process.wait(timeout=timeout)
        self.reader.join(timeout=3)
        require(not self.reader.is_alive(), f"{self.name} output did not close")
        require(code == 0, f"{self.name} exited with {code}")

    def finish(self):
        self.process.stdin.close()
        forced = False
        try:
            self.process.wait(timeout=34)
        except subprocess.TimeoutExpired:
            forced = True
            self.process.kill()
            self.process.wait(timeout=5)
        self.reader.join(timeout=3)
        self.stderr.close()
        return {"name": self.name, "exit": self.process.returncode,
                "joined": not self.reader.is_alive(), "forced": forced}


def sink_bounds(sink):
    user = ctypes.WinDLL("user32", use_last_error=True)
    window = wintypes.HWND(int(sink["window"], 16))
    pid = wintypes.DWORD()
    rect = wintypes.RECT()
    require(user.GetWindowThreadProcessId(window, ctypes.byref(pid))
            and pid.value == sink["sink_pid"]
            and user.GetWindowRect(window, ctypes.byref(rect)), "key fixture window changed")
    return dict(left=rect.left, top=rect.top, right=rect.right, bottom=rect.bottom)


def receipt(output, name, data):
    path = output / f"{name}.receipt.json"
    write_json(output / f"{name}.request.json", dict(data, action=name))
    deadline = time.monotonic() + 13
    while time.monotonic() < deadline:
        if path.is_file():
            record = json.loads(path.read_bytes())
            require(record["action"] == name and UUID(record["uuid"]) == UUID(data["uuid"])
                    and record["runNonce"] == data["runNonce"] and record["success"] is True,
                    f"{name} receipt does not match the pinned run")
            return record
        time.sleep(0.1)
    raise RuntimeError(f"timed out waiting for {name} hardware receipt")


def run(config, output, jobs):
    stage = Path(__file__).resolve().parent
    for name in ("backstage-display-probe.exe", "guard-observe.exe", "events.exe", "keys.exe",
                 "e8-launch.exe", "e8-fixture.exe", "run_e3_cursor.py"):
        digest = hashlib.sha256((stage / name).read_bytes()).hexdigest()
        require(digest == config["inputs"][name].lower(), f"staging hash mismatch for {name}")

    def start(name, image, *arguments):
        child = Child(stage, output, name, image, arguments)
        jobs.append(child)
        return child

    pins = [config[key] for key in ("computer", "machineGuid", "mac", "devicePath",
                                    "instanceId", "interfaceGuid")]
    control = start("control", "backstage-display-probe.exe", "e3-owned", *pins, output,
                    "ordinary", "cursor-commission")
    slot = control.expect("slot-ready")
    sink = start("sink", "keys.exe", 75, slot["run_nonce"])
    sink_ready = sink.expect("ready")
    scope = dict(runNonce=slot["run_nonce"], uuid=config["vmUuid"])
    receipt(output, "focus-sink", dict(scope, sink=sink_ready, bounds=sink_bounds(sink_ready),
                                     slotBounds=slot["bounds"]))
    events = start("events", "events.exe", 51, slot["fixture_pid"], slot["run_nonce"],
                   sink_ready["sink_pid"])
    ready = events.expect("ready")
    require(ready["sink_foreground"] and not ready["fixture_foreground"]
            and ready["fixture_birth_100ns"] == slot["fixture_birth_100ns"]
            and ready["sink_birth_100ns"] == sink_ready["sink_birth_100ns"],
            "event recorder did not bind the expected fixture processes and focused sink")
    observer = start("observer", "guard-observe.exe", "--e8-challenger", sink_ready["sink_pid"],
                     slot["fixture_pid"])
    observer.expect("ready")
    control.send(f'bind {sink_ready["sink_pid"]}')
    control.send("arm-baseline")
    origin = control.expect("baseline-armed")
    pointer = dict(scope, origin=[origin["x"], origin["y"]], slotBounds=slot["bounds"])
    baseline = receipt(output, "cross-baseline", pointer)
    control.send("crossing")
    crossed = control.expect("baseline-crossing")
    observer.send("crossing")
    sample = observer.expect("crossing")
    require(sample["inside_hidden"] and sample["trial"] == 1,
            "independent pointer sample did not witness the positive control")
    pointer["destination"] = [crossed["x"], crossed["y"]]
    receipt(output, "return-origin", pointer)
    control.send("returned")
    control.expect("ready")
    control.send("arm")
    control.expect("armed")
    guarded = receipt(output, "cross-guarded", pointer)
    require(baseline["move"] == guarded["move"] and baseline["name"] == guarded["name"]
            and baseline["launcherPid"] == guarded["launcherPid"]
            and baseline["qmpReply"] == guarded["qmpReply"] == {},
            "baseline and guarded moves have different QMP receipts")
    control.send("crossing")
    measurement = control.expect("mouse_hook")
    native = control.expect("crossing")
    observer.send("crossing")
    sample = observer.expect("crossing")
    require(measurement["trial"] == 1 and not native["inside_hidden"]
            and not sample["inside_hidden"] and sample["trial"] == 2,
            "independent pointer sample did not witness expected suppression")
    observer.send("focus")
    focus = observer.expect("focus")
    require(focus["front_restored"] and not focus["challenger_foreground"],
            "the original sink lost foreground")
    observer.send("done")
    observer.expect("done")
    observer.join(5)
    while events.process.poll() is None:
        try:
            events.process.wait(timeout=4)
        except subprocess.TimeoutExpired:
            control.send("verify")
            control.expect("verified", 5)
    events.join(3)
    done = events.expect("done", 5)
    require(done["sink_foreground"] and not done["fixture_foreground"]
            and not any(row["event"] == "foreground" and not row["sink"] for row in events.rows)
            and any(row["event"] == "cursor" and row["position_changed"] for row in events.rows),
            "native event recorder did not witness movement and stable foreground")
    control.send("done")
    result = control.expect("cursor-commissioned")
    control.expect("done")
    control.join(8)
    sink.expect("done", 20)
    sink.join(5)
    return result


def main():
    config = json.loads(Path(sys.argv[1]).read_bytes())
    output = Path(config["output"])
    require(output.is_absolute(), "the private evidence directory must be absolute")
    output.mkdir()
    jobs = []
    result = {"commissioned": False}
    try:
        result["measurement"] = run(config, output, jobs)
    except Exception as error:
        result["error"] = str(error)
    finally:
        result["processes"] = [job.finish() for job in jobs]
        control = next((job for job in jobs if job.name == "control"), None)
        reports = [row["data"] for row in control.rows
                   if row["event"] == "production-cleanup"] if control else []
        result["cleanupVerified"] = len(reports) == 1 and all(
            reports[0][key] is True for key in ("allSlotsFree", "originalTopologyRestored",
                                                "originalSavedTopologyRestored")
        ) and reports[0]["releaseErrors"] == []
        result["commissioned"] = bool(result["cleanupVerified"] and "measurement" in result
                                      and all(p["joined"] and p["exit"] == 0 and not p["forced"]
                                              for p in result["processes"]))
        write_json(output / "result.json", result)
    return 0 if result["commissioned"] else 1


if __name__ == "__main__":
    sys.exit(main())
