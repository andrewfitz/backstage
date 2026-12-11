"""Check QEMU relative mouse delivery on an owned medium-console E3 sink."""

import ctypes
from ctypes import wintypes as win
import hashlib
import hmac
import json
from pathlib import Path
import re
import runpy
import sys
import time
from uuid import UUID, uuid4


WIDE_GUARD_MODE = "lease-edge-64-guarded-reset"
WIDE_BASELINE_WINDOW_CLASS = "wide-diagnostic-baseline-22s"
GUARDED_SETUP_MODES = ("lease-edge-guarded-reset", WIDE_GUARD_MODE)
SETUP_MODES = ("lease-edge-setup", *GUARDED_SETUP_MODES)


def require(value, message):
    if not value:
        raise RuntimeError(message)


class RawRegistration(ctypes.Structure):
    _fields_ = [("page", ctypes.c_uint16), ("usage", ctypes.c_uint16), ("flags", ctypes.c_uint32),
                ("target", win.HWND)]


class RawHeader(ctypes.Structure):
    _fields_ = [("kind", ctypes.c_uint32), ("size", ctypes.c_uint32), ("device", win.HANDLE),
                ("parameter", win.WPARAM)]


class RawPacket(ctypes.Structure):
    _fields_ = [("header", RawHeader), ("flags", ctypes.c_uint16), ("buttons", ctypes.c_uint32),
                ("raw_buttons", ctypes.c_uint32), ("x", ctypes.c_int32), ("y", ctypes.c_int32),
                ("extra", ctypes.c_uint32)]


class RawMouse:
    def __init__(self, setup, winapi, *, clock=None):
        self.target = None
        self.setup = setup
        self.clock = clock
        self.devices = {}
        user = ctypes.WinDLL("user32", use_last_error=True)
        point = ctypes.POINTER
        word = win.WPARAM
        message = win.LPARAM
        create = winapi(user, "CreateWindowExW", win.HWND, win.DWORD, win.LPCWSTR, win.LPCWSTR,
                        win.DWORD, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
                        win.HWND, win.HMENU, win.HINSTANCE, ctypes.c_void_p)
        self.destroy = winapi(user, "DestroyWindow", win.BOOL, win.HWND)
        self.register = winapi(user, "RegisterRawInputDevices", win.BOOL, point(RawRegistration), win.UINT, win.UINT)
        self.peek = winapi(user, "PeekMessageW", win.BOOL, point(win.MSG), win.HWND, win.UINT, win.UINT, win.UINT)
        self.cleanup_message = winapi(user, "DefWindowProcW", message, win.HWND, win.UINT, word, message)
        self.read = winapi(user, "GetRawInputData", win.UINT, win.HANDLE, win.UINT, ctypes.c_void_p,
                           point(ctypes.c_uint32), win.UINT)
        self.device_info = winapi(user, "GetRawInputDeviceInfoW", win.UINT, win.HANDLE, win.UINT,
                                  ctypes.c_void_p, point(ctypes.c_uint32))
        self.target = create(0, "Static", "", 0, 0, 0, 0, 0, win.HWND(-3), None, None, None)
        require(self.target, "cannot create the private Raw Input message window")
        try:
            self.set_registration(0x100, self.target)  # RIDEV_INPUTSINK
        except BaseException:
            self.destroy(self.target)
            raise

    def set_registration(self, flags, target):
        registration = RawRegistration(1, 2, flags, target)  # Generic Desktop mouse usage
        require(self.register(ctypes.byref(registration), 1, ctypes.sizeof(registration)),
                "cannot update the private mouse Raw Input registration")

    def close(self):
        try:
            self.set_registration(1, None)  # RIDEV_REMOVE requires no target.
        finally:
            require(self.destroy(self.target), "cannot close the private Raw Input message window")

    def device(self, handle):
        if handle not in self.devices:
            require(handle and len(self.devices) < 8, "raw mouse device identity is unavailable")
            count = ctypes.c_uint32()
            name = 0x20000007  # RIDI_DEVICENAME
            status = self.device_info(handle, name, None, ctypes.byref(count))
            require(status != 0xFFFFFFFF and 0 < count.value <= 4096, "cannot size the raw mouse device name")
            buffer = ctypes.create_unicode_buffer(count.value + 1)
            count.value += 1
            status = self.device_info(handle, name, buffer, ctypes.byref(count))
            require(status != 0xFFFFFFFF and buffer.value, "cannot read the raw mouse device name")
            self.devices[handle] = hashlib.sha256(buffer.value.encode("utf-16-le")).hexdigest()
        return self.devices[handle]

    def pump(self, frames):
        require(self.setup.foreground() == self.setup.hwnd, "owned sink lost foreground during calibration")
        message = win.MSG()
        for _ in range(128):
            if not self.peek(ctypes.byref(message), self.target, 0x00FF, 0x00FF, 1):  # WM_INPUT, PM_REMOVE
                return
            try:
                packet = RawPacket()
                size = ctypes.c_uint32(ctypes.sizeof(packet))
                count = self.read(message.lParam, 0x10000003, ctypes.byref(packet), ctypes.byref(size),
                                  ctypes.sizeof(RawHeader))  # RID_INPUT
                require(count == ctypes.sizeof(packet) and packet.header.kind == 0
                        and packet.header.size == count, "unexpected raw mouse frame size or type")
                if packet.x == packet.y == packet.buttons == 0:
                    continue
                require(len(frames) < 8, "unexpected raw mouse activity during calibration")
                frame = dict(delta=[packet.x, packet.y], buttonFlags=packet.buttons,
                             flags=packet.flags, observedUnixNs=time.time_ns(),
                             device=self.device(packet.header.device))
                if self.clock is not None:
                    frame.update(messageTick32Ms=int(message.time), **self.clock())
                frames.append(frame)
            finally:
                self.cleanup_message(self.target, message.message, message.wParam, message.lParam)
        raise RuntimeError("raw mouse stream did not drain")


def delta(events):
    require(type(events) is list and len(events) == 2, "expected one relative HID vector")
    values = []
    for event, axis in zip(events, ("x", "y"), strict=True):
        require(type(event) is dict and set(event) == {"type", "data"} and event["type"] == "rel"
                and type(event["data"]) is dict and set(event["data"]) == {"axis", "value"}
                and event["data"]["axis"] == axis and type(event["data"]["value"]) is int,
                "invalid relative HID motion")
        values.append(event["data"]["value"])
    require(sum(value != 0 for value in values) == 1 and 1 <= sum(map(abs, values)) <= 16,
            "relative HID vector exceeds the calibration bound")
    return values


def same_direction(left, right):
    return all(a * b > 0 if a else b == 0 for a, b in zip(left, right, strict=True))


def read_record(path, maximum):
    with path.open("rb") as source:
        payload = source.read(maximum + 1)
    require(0 < len(payload) <= maximum, "invalid calibration evidence size")
    return json.loads(payload)


def verify_clock(clock, request, receipt, signature, key, observed):
    shared = ("action", "runNonce", "requestId")
    fields = {*shared, "requestSignature", "receiptSignature", "lowerGuestUnixNs", "upperGuestUnixNs", "signature"}
    require(type(clock) is dict and set(clock) == fields
            and all(clock[field] == request[field] for field in shared)
            and clock["requestSignature"] == request["signature"]
            and clock["receiptSignature"] == receipt["signature"]
            and hmac.compare_digest(clock["signature"], signature(key, b"clock", clock)),
            "calibration clock does not bind the exact request and receipt")
    lower, upper = (clock[field] for field in ("lowerGuestUnixNs", "upperGuestUnixNs"))
    require(type(lower) is int and type(upper) is int
            and request["issuedUnixNs"] <= lower <= upper <= observed < request["expiresUnixNs"],
            "calibration clock bracket is outside the guest grant window")
    return clock


def grant_terms(name, mode, now, baseline_arm_started):
    if name == "cross-baseline" and mode == WIDE_GUARD_MODE:
        # The native crossing wait starts after the worker sends arm-baseline.
        # Reserve at least four seconds of its 30-second wait after expiry.
        require(baseline_arm_started is not None and 0 <= now - baseline_arm_started <= 4,
                "the native wide-baseline wait cannot cover a 22-second grant")
        return 22, {"windowClass": WIDE_BASELINE_WINDOW_CLASS}
    return 13, {}


def grant(output, tools, name, data, key, raw=None, *, baseline_arm_started=None):
    motion = name != "focus-sink"
    now = time.time_ns()
    start = time.monotonic()
    seconds, window = grant_terms(name, data.get("calibrationMode"), start, baseline_arm_started)
    deadline = start + seconds
    request = dict(data, **window, action=name, requestId=uuid4().hex, issuedUnixNs=now,
                   expiresUnixNs=now + seconds * 1_000_000_000)
    request["signature"] = tools["signature"](key, b"request", request)
    tools["write_json"](output / f"{name}.request.json", request)
    path = output / f"{name}.receipt.json"
    frames = []
    try:
        while time.monotonic() < deadline:
            if raw:
                raw.pump(frames)
            if path.is_file():
                reply = read_record(path, 16_384)
                require(hmac.compare_digest(reply["signature"], tools["signature"](key, b"receipt", reply))
                        and reply["action"] == name and UUID(reply["uuid"]) == UUID(data["uuid"])
                        and reply["name"] == data["qemuName"] and reply["launcherPid"] == data["launcherPid"]
                        and reply["runNonce"] == data["runNonce"] and reply["success"] is True
                        and reply["requestId"] == request["requestId"]
                        and reply["requestSignature"] == request["signature"]
                        and reply["move"] == data.get("approvedMove")
                        and reply["qmpReply"] == ({} if motion else None)
                        and type(reply["dispatchedUnixNs"]) is int and reply["dispatchedUnixNs"] > 0
                        and (motion or now <= reply["dispatchedUnixNs"] < request["expiresUnixNs"]),
                        "calibration receipt differs from the signed run")
                clock = None
                if motion:
                    clock = verify_clock(read_record(output / f"{name}.clock.json", 4096), request, reply,
                                         tools["signature"], key, time.time_ns())
                if raw:
                    settle = min(deadline, time.monotonic() + 0.35)
                    while time.monotonic() < settle:
                        raw.pump(frames)
                        time.sleep(0.01)
                return reply, frames, clock
            time.sleep(0.015)
    except BaseException:
        # Hold the owned processes and lease until a valid in-flight grant can no longer dispatch.
        time.sleep(max(0, deadline - time.monotonic()) + 0.05)
        raise
    raise RuntimeError(f"calibration receipt timed out for {name}")


def actual_point(setup, sink_bounds):
    current, _ = setup.snapshot()
    p = win.POINT()
    require(current == sink_bounds and setup.foreground() == setup.hwnd and setup.cursor(ctypes.byref(p)),
            "calibration sink geometry, foreground, or cursor changed")
    return [p.x, p.y]


def physical_client(setup):
    rect = win.RECT()
    require(setup.client_rect(setup.hwnd, ctypes.byref(rect)), "cannot sample owned client bounds")
    left, right = win.POINT(rect.left, rect.top), win.POINT(rect.right, rect.bottom)
    require(setup.screen_point(setup.hwnd, ctypes.byref(left))
            and setup.screen_point(setup.hwnd, ctypes.byref(right)), "cannot map the owned client bounds")
    return [left.x, left.y, right.x, right.y]


def checked_frame(frames, vector, clock):
    require(len(frames) == 1, f"expected exactly one raw mouse frame, observed {len(frames)}")
    frame = frames[0]
    require(frame["delta"] == vector and not frame["buttonFlags"] and not (frame["flags"] & 7),
            "raw mouse frame differs from the approved relative motion")
    require(clock["lowerGuestUnixNs"] <= frame["observedUnixNs"] <= clock["upperGuestUnixNs"],
            "raw mouse frame lies outside the authenticated guest dispatch bracket")
    return frame


def witness(output, tools, scope, reply, fields, key):
    record = dict(scope, **fields, action=reply["action"], requestId=reply["requestId"],
                  requestSignature=reply["requestSignature"])
    record["signature"] = tools["signature"](key, b"calibration", record)
    with (output / "calibration.jsonl").open("a", encoding="ascii") as evidence:
        evidence.write(json.dumps(record, sort_keys=True) + "\n")
    return record


def exercise(config, output, jobs, stage, tools):
    mode = config["calibrationMode"]
    require(mode in ("same-output", "lease-edge"), "unknown E3 calibration mode")
    key = bytes.fromhex(config["sealKey"])
    require(len(key) == 32 and any(key) and type(config["launcherPid"]) is int and config["launcherPid"] > 0
            and re.fullmatch("backstage-e3-[0-9a-f]{12}", config["qemuName"]), "invalid E3 recovery route pin")
    uuid = str(UUID(config["vmUuid"]))
    origin = list(tools["point"](config["focusOrigin"]))
    forward = delta(config["crossMove"])
    reverse = delta(config["returnMove"])
    require(reverse == [-value for value in forward], "return must be the approved inverse vector")
    expected = config["expectedDisplacement"]
    if mode == "same-output":
        require(expected is None, "same-output calibration must measure its physical displacement")
    else:
        expected = list(tools["point"](expected))
        require(same_direction(forward, expected) and 1 <= sum(map(abs, expected)) <= 64,
                "edge proof requires one separately calibrated physical displacement")

    def start(name, image, *arguments):
        child = tools["Child"](stage, output, name, image, arguments)
        jobs.append(child)
        return child

    pins = [config[field] for field in ("computer", "machineGuid", "mac", "devicePath", "instanceId", "interfaceGuid")]
    control = start("control", "backstage-display-probe.exe", "e3-owned", *pins, output, "ordinary", "cursor-calibration")
    slot = control.expect("slot-ready")
    primary = tools["bounds"](config["focusPrimaryBounds"])
    slot_rect = tools["bounds"](slot["bounds"])
    contains = tools["contains"]
    require(slot["bounds"] == config["focusSlotBounds"] and contains(primary, origin)
            and not contains(slot_rect, origin), "active lease geometry differs from the protected calibration pin")
    if expected:
        slot_point = [x + step for x, step in zip(origin, expected, strict=True)]
        unit_point = [x + (step > 0) - (step < 0) for x, step in zip(origin, expected, strict=True)]
        require(contains(slot_rect, unit_point) and not contains(primary, unit_point)
                and contains(slot_rect, slot_point), "expected edge proof is not across an exact shared boundary")
    else:
        slot_point = list(slot_rect[:2])

    nonce = slot["run_nonce"]
    scope = dict(runNonce=nonce, uuid=uuid, qemuName=config["qemuName"], launcherPid=config["launcherPid"],
                 calibrationMode=mode, origin=origin, primaryBounds=list(primary), slotBounds=slot["bounds"],
                 expectedDisplacement=expected)
    sink = start("sink", "keys.exe", 65, nonce)
    ready = sink.expect("ready")
    setup = tools["SinkSetup"](sink.process, ready, stage, nonce, (primary, slot_rect, tuple(origin), tuple(slot_point)))
    with setup.physical_coordinates():
        sink_bounds, focus = setup.prepare()
        client = physical_client(setup)
        require(focus["foregroundObserved"] is True and focus["fallbackClientPoint"] is None,
                "ordinary focus to the exact calibration sink was not observed")
        if mode == "same-output":
            margin_x, margin_y = (64, 16) if forward[0] else (16, 64)
            inset = (client[0] + margin_x, client[1] + margin_y, client[2] - margin_x, client[3] - margin_y)
            require(contains(inset, origin) and setup.window_at(win.POINT(*origin)) == setup.hwnd,
                    "same-output origin lacks clearance inside the exposed owned client area")
            focus["destination"] = None
        grant(output, tools, "focus-sink", dict(scope, sink=ready, bounds=sink_bounds, focus=focus,
                                               clientBounds=client), key)
        setup.verify(sink_bounds, stage_pointer=True)
        raw = RawMouse(setup, tools["winapi"])
        try:
            control.send(f'bind {ready["sink_pid"]}')
            control.send("calibration-arm")
            armed = control.expect("calibration-armed")
            require([armed["x"], armed["y"]] == origin and not armed["inside_hidden"], "native calibration origin changed")
            quiet = []
            raw.pump(quiet)
            require(not quiet, "unexpected pointer movement before the calibration grant")

            receipt, reports, clock = grant(output, tools, "cross-baseline", dict(scope, approvedMove=config["crossMove"]), key, raw)
            control.send("calibration-forward")
            sample = control.expect("calibration-forward")
            traveled = actual_point(setup, sink_bounds)
            witness(output, tools, scope, receipt, dict(raw=reports, native=sample, position=traveled, clock=clock), key)
            device = checked_frame(reports, forward, clock)["device"]
            require(traveled == [sample["x"], sample["y"]], "independent forward pointer samples disagree")
            displacement = [x - y for x, y in zip(traveled, origin, strict=True)]
            require(same_direction(forward, displacement) and 1 <= sum(map(abs, displacement)) <= 64,
                    "raw report arrived without the expected physical displacement")
            if mode == "same-output":
                require(not sample["inside_hidden"] and contains(client, traveled)
                        and setup.window_at(win.POINT(*traveled)) == setup.hwnd,
                        "physical calibration exited the exact owned client area")
            else:
                require(sample["inside_hidden"] and displacement == expected,
                        "edge crossing did not match the independently calibrated displacement")

            quiet = []
            raw.pump(quiet)
            require(not quiet and actual_point(setup, sink_bounds) == traveled,
                    "pointer changed before the inverse calibration grant")
            receipt, reports, clock = grant(output, tools, "return-origin", dict(scope, approvedMove=config["returnMove"],
                                           observedForward=traveled, rawDevice=device, rawForward=forward), key, raw)
            control.send("calibration-return")
            sample = control.expect("calibration-return")
            returned = actual_point(setup, sink_bounds)
            witness(output, tools, scope, receipt, dict(raw=reports, native=sample, position=returned, clock=clock), key)
            require(checked_frame(reports, reverse, clock)["device"] == device and returned == origin
                    and [sample["x"], sample["y"]] == origin and not sample["inside_hidden"],
                    "raw inverse or the exact independent physical origin did not verify")
        finally:
            raw.close()
    control.send("done")
    control.expect("done")
    control.join(8)
    sink.expect("done", 70)
    sink.join(5)
    return dict(rawDevice=device, forward=forward, displacement=displacement, returned=returned)


def main():
    config = json.loads(Path(sys.argv[1]).read_bytes())
    stage = Path(__file__).resolve().parent
    mode = config["calibrationMode"]
    owned_setup = mode in SETUP_MODES
    names = ("run_e3_calibration.py", "run_e3_cursor.py", "backstage-display-probe.exe", "keys.exe",
             "e8-launch.exe", "e8-fixture.exe")
    if owned_setup:
        names += ("run_e3_setup_trial.py", "guard-observe.exe", "events.exe")
    for name in names:
        require(hashlib.sha256((stage / name).read_bytes()).hexdigest() == config["inputs"][name].lower(),
                f"staging hash mismatch for {name}")
    tools = runpy.run_path(str(stage / "run_e3_cursor.py"))
    output = Path(config["output"])
    require(output.is_absolute(), "the private evidence directory must be absolute")
    output.mkdir()
    jobs = []
    result = {"calibrated": False, "calibrationMode": mode}
    if owned_setup:
        result.update(diagnosticComplete=False, guardCommissioned=False, cursorResetVerified=False,
                      inverseAttempted=False, inverseExact=None)
    try:
        if owned_setup:
            setup = runpy.run_path(str(stage / "run_e3_setup_trial.py"))["exercise_setup"]
            result["measurement"] = setup(config, output, jobs, stage, tools, globals(), result)
        else:
            result["measurement"] = exercise(config, output, jobs, stage, tools)
    except Exception as error:
        result["error"] = str(error)
    finally:
        result["processes"] = []
        for job in jobs:
            try:
                result["processes"].append(job.finish())
            except Exception as error:
                result["processes"].append({"name": job.name, "joined": False, "errors": [str(error)]})
        control = next((job for job in jobs if job.name == "control"), None)
        reports = [row["data"] for row in control.rows if row["event"] == "production-cleanup"] if control else []
        result["cleanupVerified"] = len(reports) == 1 and all(
            reports[0][field] is True for field in ("allSlotsFree", "originalTopologyRestored", "originalSavedTopologyRestored")
        ) and reports[0]["releaseErrors"] == []
        complete = bool(result["cleanupVerified"] and "measurement" in result and all(
            row["joined"] and row["exit"] == 0 and not row["forced"] and not row["errors"] for row in result["processes"]
        ))
        if owned_setup:
            result["diagnosticComplete"] = complete and result["cursorResetVerified"]
            result["guardCommissioned"] = result["diagnosticComplete"] and mode in GUARDED_SETUP_MODES
        else:
            result["calibrated"] = complete
        tools["write_json"](output / "result.json", result)
    return 0 if result.get("diagnosticComplete", result["calibrated"]) else 1


if __name__ == "__main__":
    sys.exit(main())
