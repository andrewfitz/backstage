"""Protected ordinary E3 cursor-repeat worker. The one-pair route is unchanged."""

from contextlib import ExitStack
import ctypes
from ctypes import wintypes
import hashlib
import hmac
import json
from pathlib import Path
from queue import Empty
import re
import runpy
import sys
import time
from uuid import UUID, uuid4

STAGE = Path(__file__).resolve().parent
_protocol = runpy.run_path(str(STAGE / "e3_loopback_guest.py"))
_existing = runpy.run_path(str(STAGE / "run_e3_cursor.py"))
BOUNDS, ORIGIN, bind_loopback, canonical, is_hex, positive, serve, validate_identity = (
    _protocol[name] for name in ("BOUNDS", "ORIGIN", "bind_loopback", "canonical", "is_hex",
                                 "positive", "serve", "validate_identity")
)
Child, SinkSetup, bounds, require, write_json, winapi = (
    _existing[name] for name in ("Child", "SinkSetup", "bounds", "require", "write_json", "winapi")
)
PRIMARY = {"x": 0, "y": 0, "width": 1024, "height": 768}
FULL_HOST_INPUT_NS = 1_550_000_000_000
RESTORED = {"allSlotsFree": True, "originalTopologyRestored": True,
            "originalSavedTopologyRestored": True, "releaseErrors": []}
MODES = {
    **{f"cursor-repeat-baseline-{n}": ("baseline", n) for n in range(1, 4)},
    **{f"cursor-repeat-guarded-smoke-{n}": ("guarded-smoke", n) for n in (2, 3)},
    "cursor-repeat-guarded": ("guarded", 10_000),
}
INPUTS = (
    "backstage-display-probe.exe", "guard-observe.exe", "events.exe", "keys.exe",
    "e8-launch.exe", "e8-fixture.exe", "run_e3_cursor.py", "run_e3_cursor_repeat.py", "e3_loopback_guest.py",
)


def next_record(child, event, timeout=5):
    validate = getattr(child, "check_streams", None)
    if validate is not None:
        validate()
    try:
        row = child.messages.get(timeout=timeout)
    except Empty as error:
        if validate is not None:
            validate()
        raise RuntimeError(f"{child.name} did not emit {event}") from error
    if validate is not None:
        validate()
    require(type(row) is dict and row.get("event") == event,
            f"{child.name} violated the next expected {event} record")
    return row


def coordinates(row):
    point = [row.get("x"), row.get("y")]
    require(all(type(n) is int and -(1 << 31) <= n < 1 << 31 for n in point),
            "Invalid native physical cursor sample")
    return point


def owned_process(row, role):
    return {
        "pid": row[f"{role}_pid"], "birth": row[f"{role}_birth_100ns"],
        "hwnd": row[f"{role}_window"], "thread": row[f"{role}_thread"],
    }


def last_record(process):
    if hasattr(process, "last_record"):
        return process.last_record
    return process.rows[-1] if process.rows else None


def foreground_seen(process):
    if hasattr(process, "foreground_seen"):
        return process.foreground_seen
    return any(row.get("event") == "foreground" for row in process.rows)


def cleanup_reports(process):
    if hasattr(process, "cleanup_reports"):
        return process.cleanup_reports
    return [row.get("data") for row in process.rows if row.get("event") == "production-cleanup"]


def begin_cleanup(processes):
    deadline = time.monotonic() + 34
    for process in processes:
        begin = getattr(process, "begin_finish", None)
        if begin is not None:
            begin(deadline)


def raw_clock():
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    ticks = winapi(kernel, "GetTickCount64", ctypes.c_uint64)
    qpc = winapi(kernel, "QueryPerformanceCounter", wintypes.BOOL, ctypes.POINTER(ctypes.c_int64))

    def read():
        stamp = ctypes.c_int64()
        require(qpc(ctypes.byref(stamp)), "Cannot read native RawInput QPC")
        return {"tick64Ms": ticks(), "qpc": stamp.value, "monotonicNs": time.monotonic_ns()}

    return read


def check_raw_packet(packet, device, lower, upper):
    require(packet["device"] == device and packet["delta"] == [-8, 0]
            and packet["flags"] == 0 and packet["buttonFlags"] == 0,
            "RawInput does not match one approved relative packet from the pinned mouse")
    stamp = packet["messageTick32Ms"]
    observed = packet["tick64Ms"]
    require(type(stamp) is int and 0 <= stamp < 1 << 32 and type(observed) is int
            and 0 < observed <= upper["tick64Ms"], "Invalid native RawInput clock")
    # MSG.time uses the low 32 bits of the Windows tick clock. Reconstruct
    # the most recent matching tick on the same boot, including across wrap.
    arrival = observed - ((observed - stamp) & 0xffff_ffff)
    require(lower["tick64Ms"] < arrival <= observed
            and lower["qpc"] < packet["qpc"] <= upper["qpc"]
            and lower["monotonicNs"] < packet["monotonicNs"] <= upper["monotonicNs"],
            "RawInput arrival does not prove a position after the issued grant")
    return arrival


class BaselineRaw:
    def __init__(self, raw, clock, device, output, key, identity, result):
        self.raw, self.clock, self.device = raw, clock, device
        self.output, self.key, self.identity, self.result = output, key, identity, result
        self.closed = False
        self.lower = None
        self.published = None
        self.evidence = None

    def drain(self, settle=False):
        frames = []
        deadline = time.monotonic() + (0.08 if settle else 0)
        while True:
            self.raw.pump(frames)
            require(not frames, "Unexpected RawInput outside the single baseline grant")
            if time.monotonic() >= deadline:
                return
            time.sleep(0.008)

    def prepare_grant(self):
        self.drain()
        require(self.lower is None, "Only baseline trial one can issue a RawInput grant")
        self.lower = self.clock()
        return self.lower["qpc"]

    def sent(self):
        require(self.lower is not None and self.published is None, "Unexpected RawInput grant publication")
        self.published = self.clock()

    def receipt(self, scope, grant, receipt, receipt_signature):
        require(scope["phase"] == "baseline" and scope["trial"] == 1
                and self.published is not None and self.evidence is None,
                "RawInput requires the single live baseline grant")
        received = self.clock()
        require(self.lower["monotonicNs"] <= grant["guestIssuedNs"] <= self.published["monotonicNs"]
                <= received["monotonicNs"] < grant["guestExpiresNs"],
                "Signed RawInput receipt fell outside the guest grant")
        frames = []
        deadline = min(time.monotonic_ns() + 120_000_000, grant["guestExpiresNs"])
        while time.monotonic_ns() < deadline:
            self.raw.pump(frames)
            require(len(frames) <= 1, "Multiple RawInput packets arrived during the baseline grant")
            time.sleep(0.008)
        self.raw.pump(frames)
        captured = self.clock()
        require(len(frames) == 1 and captured["monotonicNs"] < grant["guestExpiresNs"],
                "Expected exactly one mouse RawInput packet before the baseline grant expired")
        arrived = check_raw_packet(frames[0], self.device, self.published, captured)
        self.evidence = {
            "identity": self.identity, "scope": scope, "grant": grant,
            "receipt": {"signature": receipt_signature, "hostSignature": receipt["hostSignature"],
                        "hostMotionNs": receipt["hostMotionNs"]},
            "window": {"beforeGrant": self.lower, "grantPublished": self.published,
                       "receiptObserved": received, "captureEnded": captured},
            "packet": dict(frames[0], messageTick64Ms=arrived),
        }

    def record(self, samples):
        require(self.evidence is not None, "No baseline RawInput witness can be finalized")
        self.evidence["nativeQpc"] = samples
        self.evidence["signature"] = hmac.new(self.key, b"baseline-raw\0" + canonical(self.evidence),
                                              hashlib.sha256).hexdigest()
        path = self.output / "baseline-raw-input.json"
        write_json(path, self.evidence)
        self.result["baselineRawInputSha256"] = hashlib.sha256(path.read_bytes()).hexdigest()

    def close(self):
        if not self.closed:
            self.closed = True
            self.raw.close()


class Repeat:
    def __init__(self, identity, setup, sink_bounds, control_ready, processes, results, raw=None):
        self.identity = identity
        self.setup = setup
        self.sink_bounds = sink_bounds
        self.control, self.observer, self.events, self.sink = processes
        self.results = results
        self.frequency = control_ready["qpc_frequency"]
        require(positive(self.frequency), "Invalid native QPC frequency")
        self.completed = 0
        self.armed = None
        self.last_qpc = control_ready["qpc"]
        require(positive(self.last_qpc), "Invalid native ready QPC")
        self.durations = []
        self.query_qpc = None
        self.raw = raw
        self.arm_qpc = None

    def record(self, child, event, trial=None):
        row = next_record(child, event)
        require(row.get("run_nonce") == self.identity["runNonce"]
                and row.get("cursor_mode") == self.identity["phase"]
                and type(row.get("trial_count")) is int and row["trial_count"] == self.identity["trials"]
                and row.get("qpc_frequency") == self.frequency
                and row.get("front_integrity") == 0x2000 and row.get("probe_integrity") == 0x2000
                and owned_process(row, "sink") == self.identity["sink"]
                and owned_process(row, "fixture") == self.identity["fixture"]
                and positive(row.get("qpc")) and row["qpc"] > self.last_qpc
                and (trial is None or type(row.get("trial")) is int and row["trial"] == trial),
                f"{child.name} {event} did not retain the exact scoped identity and QPC order")
        self.last_qpc = row["qpc"]
        return row

    def witness(self, event, trial, point, inside):
        row = self.record(self.observer, event, trial)
        require(coordinates(row) == point and row.get("inside_hidden") is inside
                and row.get("foreground_is_sink") is True, "Independent observer disagreed with native cursor scope")
        return row["qpc"]

    def verify_position(self, expected):
        observed_bounds, _ = self.setup.snapshot()
        cursor = wintypes.POINT()
        require(observed_bounds == self.sink_bounds and self.setup.foreground() == self.setup.hwnd
                and self.setup.cursor(ctypes.byref(cursor)) and [cursor.x, cursor.y] == expected,
                "Exact owned foreground, window bounds or cursor position changed")
        _, monitor, primary = self.setup.monitor(expected)
        require(monitor == bounds(PRIMARY if expected == ORIGIN else BOUNDS)
                and primary is (expected == ORIGIN), "Physical cursor no longer identifies the exact output")

    def grant_lower_qpc(self):
        if self.query_qpc is None:
            self.query_qpc = ctypes.WinDLL("kernel32", use_last_error=True).QueryPerformanceCounter
            self.query_qpc.argtypes = (ctypes.POINTER(ctypes.c_int64),)
            self.query_qpc.restype = wintypes.BOOL
        ticks = ctypes.c_int64()
        require(self.query_qpc(ctypes.byref(ticks)), "Cannot timestamp the owned arm before issuing the wire grant")
        return ticks.value

    def check_passive_streams(self):
        if hasattr(self.events, "check_streams"):
            self.events.check_streams()
            self.sink.check_streams()
            require(not self.events.foreground_seen,
                    "The independent recorder observed a transient foreground change")

    def arm(self, trial):
        require(self.armed is None and trial == self.completed + 1,
                "Cannot arm a different native cursor trial")
        self.check_passive_streams()
        self.setup.verify(self.sink_bounds)
        if self.raw is not None:
            self.raw.drain()
        self.control.send(f"arm {trial}")
        origin = self.record(self.control, "cursor-armed", trial)
        require(coordinates(origin) == ORIGIN, "Native cursor did not arm at the exact origin")
        self.observer.send(f"arm {trial}")
        independent = self.witness("cursor-origin", trial, ORIGIN, False)
        issued_lower = self.raw.prepare_grant() if self.raw is not None else self.grant_lower_qpc()
        require(issued_lower > self.last_qpc, "Owned arm timestamp did not follow the independent witness")
        self.last_qpc = issued_lower
        self.arm_qpc = {"controlArmed": origin["qpc"], "observerArmed": independent}
        self.armed = trial
        return {"trial": trial, "callbackArmed": self.identity["phase"] != "baseline",
                "foregroundSink": self.identity["sink"], "position": ORIGIN, "leaseVerified": True}

    def sample(self, trial):
        require(self.armed == trial, "Received hardware proof for an unarmed native trial")
        self.control.send(f"crossing {trial}")
        guarded = self.identity["phase"] != "baseline"
        if guarded:
            hook = self.record(self.control, "mouse_hook", trial)
            duration = hook.get("duration_ns")
            require(hook.get("suppressed") is True and positive(hook.get("qpc_end"))
                    and hook["qpc_end"] > hook["qpc"] and positive(duration)
                    and duration == (hook["qpc_end"] - hook["qpc"]) * 1_000_000_000 // self.frequency
                    and type(hook.get("target_x")) is int and -16 <= hook["target_x"] <= -1
                    and type(hook.get("target_y")) is int and hook["target_y"] == 32,
                    "Native hook did not attest one scoped suppressed callback")
            self.last_qpc = hook["qpc_end"]
            self.durations.append(duration)
        else:
            duration = None
        crossed = self.record(self.control, "cursor-crossing", trial)
        position = coordinates(crossed)
        require(crossed.get("inside_hidden") is (not guarded)
                and (position == ORIGIN if guarded else -16 <= position[0] <= -1 and position[1] == 32),
                "Native cursor did not demonstrate the pinned outcome")
        self.observer.send(f"crossing {trial}")
        cross_qpc = self.witness("crossing", trial, position, not guarded)
        self.verify_position(position)
        reset = None
        if not guarded:
            if self.raw is not None:
                self.raw.drain()
            self.control.send(f"reset {trial}")
            permit = self.record(self.control, "cursor-reset-ready", trial)
            require(permit.get("guard_armed") is False and coordinates(permit) == position,
                    "Native exact owned reset permission did not verify")
            self.verify_position(position)
            self.setup.verify(self.sink_bounds, stage_pointer=True)
            self.control.send(f"returned {trial}")
            observed = self.record(self.control, "cursor-reset-observed", trial)
            require(observed.get("guard_armed") is False and coordinates(observed) == ORIGIN,
                    "Native reset did not return to the pinned origin with the guard disarmed")
            self.observer.send(f"returned {trial}")
            reset_qpc = self.witness("cursor-reset-observed", trial, ORIGIN, False)
            self.verify_position(ORIGIN)
            if self.raw is not None:
                self.raw.drain(settle=True)
                self.raw.record(dict(self.arm_qpc, controlCrossed=crossed["qpc"], observerCrossed=cross_qpc,
                                     resetAuthorized=permit["qpc"], controlReturned=observed["qpc"],
                                     observerReturned=reset_qpc))
            reset = ORIGIN
        self.armed = None
        self.completed = trial
        self.check_passive_streams()
        return {"position": position, "insideLeasedOutput": not guarded,
                "stableSink": self.identity["sink"], "leaseVerified": True,
                "callbackCount": int(guarded), "durationNs": duration, "resetPosition": reset}

    def finish_recorder(self, process):
        process.send(f'finish {self.identity["runNonce"]}')
        # Windows recorder stdin must remain open through its quiet drain and exit.
        process.join(8)
        final = last_record(process)
        require(final is not None and final.get("event") == "done",
                f"{process.name} did not report a final native drain")
        return final

    def check_recorder(self, recording):
        sink, fixture = self.identity["sink"], self.identity["fixture"]
        require(recording.get("run_nonce") == self.identity["runNonce"]
                and recording.get("sink_foreground") is True and recording.get("fixture_foreground") is False
                and recording.get("sink_pid") == sink["pid"] and recording.get("sink_birth_100ns") == sink["birth"]
                and int(recording["sink_window"], 16) == sink["hwnd"]
                and recording.get("fixture_pid") == fixture["pid"]
                and recording.get("fixture_birth_100ns") == fixture["birth"],
                "Independent recorder did not bind the exact ordinary fixtures")

    def finish(self):
        require(self.completed == self.identity["trials"] and self.armed is None,
                "Native repeat is incomplete")
        self.verify_position(ORIGIN)
        if self.raw is not None:
            self.raw.drain()
            self.raw.close()
        self.observer.send("done")
        final = self.record(self.observer, "done")
        require(coordinates(final) == ORIGIN and final.get("inside_hidden") is False
                and final.get("foreground_is_sink") is True, "Independent final origin changed")
        self.observer.join(8)
        recorded = self.finish_recorder(self.events)  # Both owned windows must still exist here.
        self.check_recorder(recorded)
        require(not foreground_seen(self.events),
                "The independent recorder observed a transient foreground change")
        require(positive(recorded.get("qpc")) and recorded["qpc"] > self.last_qpc,
                "Independent recorder ended before the final cursor observation")
        self.last_qpc = recorded["qpc"]
        self.control.send("done")
        summary = self.record(self.control, "cursor-repeat-summary")
        durations = sorted(self.durations)
        p99 = durations[(len(durations) * 99 + 99) // 100 - 1] if durations else None
        require(summary.get("count") == self.completed and summary.get("cursor_only") is True,
                "Native summary did not report the exact cursor-only repeat")
        require("hook_p99_ns" in summary and summary["hook_p99_ns"] == p99,
                "Native summary does not match the per-trial hook timing")
        self.record(self.control, "done")
        released = next_record(self.control, "production-cleanup", 25)["data"]
        require(released == RESTORED,
                "Protected active and saved topology restoration could not be verified")
        self.control.join(8)
        self.finish_recorder(self.sink)
        for process in (self.events, self.observer, self.control, self.sink):
            verify_joined(process, self.results)
        return {"leaseRestored": True, "allChildrenJoined": True, "trials": self.completed}

    def abort(self):
        # Close exact retained handles. Never apply a synthetic reset on failure.
        try:
            if self.raw is not None:
                self.raw.close()
        finally:
            owned = (self.events, self.observer, self.control, self.sink)
            begin_cleanup(owned)
            for process in owned:
                if not any(item["name"] == process.name for item in self.results):
                    finish_join(process, self.results)


def finish_join(process, results):
    try:
        result = process.finish()
    except BaseException as error:
        result = {"name": process.name, "joined": False, "errors": [str(error)]}
    results.append(result)
    return result


def verify_joined(process, results):
    result = finish_join(process, results)
    require(result["joined"] and result["exit"] == 0 and not result["errors"] and not result["forced"],
            f"{process.name} did not join cleanly")


def batch_key(config):
    value = config["loopbackKey"]
    require(is_hex(value, 64), "Repeat requires a fresh protected authentication key")
    key = bytes.fromhex(value)
    require(any(key), "Repeat requires a fresh protected authentication key")
    return key


def read_windows_build():
    import winreg

    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
                        access=winreg.KEY_READ | winreg.KEY_WOW64_64KEY) as version:
        build, _ = winreg.QueryValueEx(version, "CurrentBuildNumber")
        revision, _ = winreg.QueryValueEx(version, "UBR")
    return f"{build}.{revision}"


def run(config, output, stage, jobs, result):
    windows_build = read_windows_build()
    require(windows_build == config["windowsBuild"], "Unexpected Windows servicing build for E3 readiness")
    phase, count = MODES[config["repeatMode"]]
    require(config["focusPrimaryBounds"] == PRIMARY and config["focusSlotBounds"] == BOUNDS
            and config["focusOrigin"] == ORIGIN and config["maximumPhysicalDelta"] == 16,
            "Repeat requires the protected 64-pixel edge and exact physical origin")
    require_raw = phase == "baseline" and count == 1
    full = phase == "guarded"
    inputs = (*INPUTS, "run_e3_calibration.py") if require_raw else INPUTS
    if full:
        inputs = (*inputs, "e3_repeat_streams.py")
    for name in inputs:
        expected = config["inputs"][name].lower()
        require(is_hex(expected, 64) and hashlib.sha256((stage / name).read_bytes()).hexdigest() == expected,
                f"Protected repeat input hash mismatch for {name}")
    if require_raw:
        device_pin = config.get("rawMouseDeviceSha256")
        require(is_hex(device_pin, 64) and device_pin != "0" * 64,
                "RawInput pilot requires an independent protected mouse device pin")
    streams = runpy.run_path(str(stage / "e3_repeat_streams.py")) if full else None
    child_class = streams["StreamChild"] if full else Child
    if full:
        result["streams"] = {}
    key = batch_key(config)
    operator_nonce = config["operatorNonce"]
    require(is_hex(operator_nonce, 32), "Invalid protected operator nonce")
    port = config["loopbackPort"]
    require(type(port) is int and 1024 <= port <= 65_535, "Invalid protected guest loopback port")
    vm_uuid = str(UUID(config["vmUuid"]))
    require(vm_uuid == config["vmUuid"] and UUID(vm_uuid).int != 0
            and re.fullmatch(r"backstage-e3-[0-9a-f]{12}", config["qemuName"])
            and positive(config["launcherPid"], 32), "Invalid authorized hardware route")

    def start(role, image, *arguments):
        process = child_class(stage, output, role, image, arguments)
        jobs.append(process)
        return process

    guest = [config[field] for field in ("computer", "machineGuid", "mac", "devicePath",
                                        "instanceId", "interfaceGuid")]
    control = start("control", "backstage-display-probe.exe", "e3-owned", *guest, output,
                    "ordinary", config["repeatMode"])
    placement = next_record(control, "diagnostic-edge-placement", 25)["data"]
    require(placement.get("sharedEdgePixels") == 64 and placement.get("persisted") is False
            and placement.get("primaryBounds") == PRIMARY and placement.get("slotBounds") == BOUNDS
            and placement.get("savedBefore") is not None and placement["savedBefore"] == placement.get("savedAfter"),
            "Native temporary edge placement did not preserve protected geometry")
    slot = next_record(control, "slot-ready")
    require(slot.get("bounds") == BOUNDS and is_hex(slot.get("run_nonce"), 32),
            "Native leased output or fixture nonce changed")
    nonce = slot["run_nonce"]
    seconds = 1800 if phase == "guarded" else 140
    sink = start("sink", "keys.exe", seconds, nonce, "--finish-stdin")
    sink_ready = next_record(sink, "ready")
    geometry = (bounds(PRIMARY), bounds(BOUNDS), tuple(ORIGIN), (-1, 32))
    setup = SinkSetup(sink.process, sink_ready, stage, nonce, geometry)
    with ExitStack() as held:
        held.enter_context(setup.physical_coordinates())
        sink_bounds, focus = setup.prepare()
        require(focus["foregroundObserved"] and focus["fallbackClientPoint"] is None,
                "Ordinary focus did not reach the exact owned repeat sink")
        setup.verify(sink_bounds, stage_pointer=True)
        control.send(f'bind {sink_ready["sink_pid"]}')
        ready = next_record(control, "ready")
        hard_deadline_ns = time.monotonic_ns() + FULL_HOST_INPUT_NS if full else None
        identity = {"guestUuid": vm_uuid, "runNonce": nonce, "leaseNonce": uuid4().hex,
                    "phase": phase, "trials": count, "origin": ORIGIN, "bounds": BOUNDS,
                    "sink": owned_process(ready, "sink"), "fixture": owned_process(ready, "fixture")}
        validate_identity(identity)
        require(ready.get("run_nonce") == nonce and ready.get("cursor_mode") == phase
                and ready.get("trial_count") == count and ready.get("front_integrity") == 0x2000
                and ready.get("probe_integrity") == 0x2000
                and identity["sink"] == {"pid": setup.pid, "birth": setup.birth,
                                         "hwnd": setup.hwnd, "thread": setup.thread}
                and identity["fixture"]["pid"] == slot["fixture_pid"]
                and identity["fixture"]["birth"] == slot["fixture_birth_100ns"],
                "Native cursor controller did not bind the exact ordinary fixtures")
        observer = start("observer", "guard-observe.exe", "--e3-cursor-repeat", config["repeatMode"],
                         setup.pid, setup.birth, setup.hwnd, identity["fixture"]["pid"],
                         identity["fixture"]["birth"], identity["fixture"]["hwnd"], nonce)
        events = start("events", "events.exe", seconds, identity["fixture"]["pid"], nonce, setup.pid,
                       "--finish-stdin")
        raw = None
        if require_raw:
            raw_mouse = runpy.run_path(str(stage / "run_e3_calibration.py"))["RawMouse"]
            clock = raw_clock()
            raw = BaselineRaw(raw_mouse(setup, winapi, clock=clock), clock, device_pin,
                              output, key, identity, result)
            held.callback(raw.close)
        repeat = Repeat(identity, setup, sink_bounds, ready, (control, observer, events, sink),
                        result["processes"], raw)
        witness = repeat.record(observer, "ready")
        require(coordinates(witness) == ORIGIN and witness.get("inside_hidden") is False
                and witness.get("foreground_is_sink") is True, "Independent observer did not bind the owned origin")
        repeat.check_recorder(next_record(events, "ready"))
        repeat.verify_position(ORIGIN)
        listener = held.enter_context(bind_loopback(port))
        result["identity"] = identity
        readiness = {"identity": identity, "port": port, "operatorNonce": operator_nonce,
                     "windowsBuild": windows_build}
        readiness["signature"] = hmac.new(key, b"ready\0" + canonical(readiness), hashlib.sha256).hexdigest()
        wire_path = output / "loopback-wire.jsonl"
        if full:
            transcript = held.enter_context(streams["Evidence"](
                wire_path, streams["WIRE_BYTES"], streams["WIRE_RECORDS"]))
        else:
            transcript = held.enter_context(wire_path.open("xb"))
            digest = hashlib.sha256()

        def audit(direction, message):
            if raw is not None and direction == "guest" and message["kind"] == "armed":
                raw.sent()
            encoded = canonical({"direction": direction, "frame": message}) + b"\n"
            transcript.write(encoded)
            if not full:
                transcript.flush()
                digest.update(encoded)

        write_json(output / "loopback-ready.json", readiness)
        try:
            serve(listener, key, identity, repeat,
                  host_route=(config["qemuName"], config["launcherPid"]), audit=audit,
                  receipt_witness=raw.receipt if raw is not None else None,
                  hard_deadline_ns=hard_deadline_ns)
        finally:
            if full:
                result["streams"][wire_path.name] = transcript.metadata()
                result["transcriptSha256"] = result["streams"][wire_path.name]["sha256"]
            else:
                result["transcriptSha256"] = digest.hexdigest()
    require(not require_raw or "baselineRawInputSha256" in result,
            "The baseline pilot has no signed RawInput witness")
    if full:
        require(transcript.metadata()["records"] == streams["WIRE_RECORDS"]
                and control.metadata()["control.jsonl"]["records"] == streams["ROLE_LIMITS"]["control"][1]
                and observer.metadata()["observer.jsonl"]["records"] == streams["ROLE_LIMITS"]["observer"][1],
                "Full worker did not retain the exact 10,000-trial transcript")
    require(read_windows_build() == windows_build, "Windows servicing build changed during E3 motion")
    result["windowsBuild"] = windows_build
    result["guestRawInputWitness"] = require_raw
    result["cursorRepeatComplete"] = True


def main():
    require(len(sys.argv) == 2, "Expected the protected cursor-repeat config")
    config = json.loads(Path(sys.argv[1]).read_bytes())
    key = batch_key(config)
    output = Path(config["output"])
    require(output.is_absolute(), "The protected evidence directory must be absolute")
    output.mkdir()
    jobs = []
    result = {"cursorRepeatComplete": False, "processes": [], "guestRawInputWitness": False}
    try:
        run(config, output, STAGE, jobs, result)
    except Exception as error:
        result["error"] = str(error)
    finally:
        order = {name: index for index, name in enumerate(("events", "observer", "control", "sink"))}
        outstanding = [job for job in jobs
                       if not any(item["name"] == job.name for item in result["processes"])]
        begin_cleanup(outstanding)
        for job in sorted(jobs, key=lambda child: order[child.name]):
            if not any(item["name"] == job.name for item in result["processes"]):
                finish_join(job, result["processes"])
        control = next((job for job in jobs if job.name == "control"), None)
        reports = cleanup_reports(control) if control else []
        result["leaseRestored"] = reports == [RESTORED]
        result["allChildrenJoined"] = all(row["joined"] and not row["errors"]
                                          for row in result["processes"])
        if "streams" in result:
            for job in jobs:
                if any(item["name"] == job.name and item["joined"] for item in result["processes"]):
                    result["streams"].update(job.metadata())
        result["signature"] = hmac.new(key, b"result\0" + canonical(result), hashlib.sha256).hexdigest()
        write_json(output / "result.json", result)
    return 0 if result["cursorRepeatComplete"] else 1


if __name__ == "__main__":
    sys.exit(main())
