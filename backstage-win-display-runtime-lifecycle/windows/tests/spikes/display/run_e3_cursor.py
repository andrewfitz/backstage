"""Run the one-callback E3 commissioning protocol from the pinned medium console."""

import ctypes
from ctypes import wintypes
from contextlib import contextmanager
import hashlib
import hmac
import json
import os
from pathlib import Path
from queue import Empty, Queue
import re
import subprocess
import sys
from threading import Thread
import time
from uuid import UUID, uuid4


def require(value, message):
    if not value:
        raise RuntimeError(message)


def write_json(path, data):
    pending = path.with_suffix(".pending")
    with pending.open("x", encoding="ascii") as output:
        json.dump(data, output, indent=2)
    pending.rename(path)


def signature(key, domain, record):
    body = {field: value for field, value in record.items() if field != "signature"}
    payload = json.dumps(body, sort_keys=True, separators=(",", ":")).encode("ascii")
    return hmac.new(key, domain + b"\0" + payload, hashlib.sha256).hexdigest()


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
        errors = []
        forced = False
        try:
            self.process.stdin.close()
        except Exception as error:
            errors.append(f"close stdin: {error}")
        try:
            try:
                self.process.wait(timeout=34)
            except subprocess.TimeoutExpired:
                forced = True
                self.process.kill()
                self.process.wait(timeout=5)
        except Exception as error:
            errors.append(f"join process: {error}")
        try:
            self.reader.join(timeout=3)
        except Exception as error:
            errors.append(f"join reader: {error}")
        try:
            self.stderr.close()
        except Exception as error:
            errors.append(f"close stderr: {error}")
        return {"name": self.name, "exit": self.process.returncode, "errors": errors,
                "joined": not self.reader.is_alive() and self.process.returncode is not None,
                "forced": forced}


def point(value):
    require(type(value) is list and len(value) == 2 and all(
        type(component) is int and -(2**31) <= component < 2**31 for component in value
    ), "invalid physical point")
    return tuple(value)


def bounds(value):
    require(type(value) is dict and set(value) == {"x", "y", "width", "height"}
            and all(type(component) is int for component in value.values())
            and value["width"] > 0 and value["height"] > 0, "invalid physical rectangle")
    left, top = value["x"], value["y"]
    return (*point([left, top]), *point([left + value["width"], top + value["height"]]))


def contains(rectangle, coordinate):
    left, top, right, bottom = rectangle
    x, y = coordinate
    return left <= x < right and top <= y < bottom


def relative_step(value):
    require(type(value) is list and len(value) == 2, "expected one relative hardware step")
    steps = []
    for event, axis in zip(value, ("x", "y"), strict=True):
        require(type(event) is dict and set(event) == {"type", "data"} and event["type"] == "rel"
                and type(event["data"]) is dict and set(event["data"]) == {"axis", "value"}
                and event["data"]["axis"] == axis and type(event["data"]["value"]) is int,
                "expected one exact relative hardware step")
        steps.append(event["data"]["value"])
    require(sum(abs(component) for component in steps) == 1, "expected a unit cardinal hardware step")
    return tuple(steps)


def focus_geometry(config, slot_bounds):
    primary = bounds(config["focusPrimaryBounds"])
    slot = bounds(slot_bounds)
    require(slot == bounds(config["focusSlotBounds"]), "leased slot bounds differ from the run pin")
    origin = point(config["focusOrigin"])
    step = relative_step(config["crossMove"])
    require(relative_step(config["returnMove"]) == tuple(-component for component in step),
            "return vector is not the exact inverse of the crossing")
    destination = point([origin[0] + step[0], origin[1] + step[1]])
    require(contains(primary, origin) and not contains(slot, origin)
            and contains(slot, destination) and not contains(primary, destination),
            "pinned origin and one-unit destination do not straddle the leased display boundary")
    return primary, slot, origin, destination


def winapi(library, name, result, *parameters):
    function = getattr(library, name)
    function.restype = result
    function.argtypes = parameters
    return function


def as_rect(rect):
    return rect.left, rect.top, rect.right, rect.bottom


class MonitorInfo(ctypes.Structure):
    _fields_ = [("size", wintypes.DWORD), ("monitor", wintypes.RECT),
                ("work", wintypes.RECT), ("flags", wintypes.DWORD)]


class GuiThreadInfo(ctypes.Structure):
    _fields_ = [("size", wintypes.DWORD), ("flags", wintypes.DWORD), ("active", wintypes.HWND),
                ("focus", wintypes.HWND), ("capture", wintypes.HWND), ("menu_owner", wintypes.HWND),
                ("move_size", wintypes.HWND), ("caret", wintypes.HWND), ("caret_rect", wintypes.RECT)]


class SinkSetup:
    def __init__(self, process, ready, stage, nonce, geometry=None):
        self.process = process
        self.pid = process.pid
        self.hwnd = int(ready["window"], 16)
        self.birth = ready["sink_birth_100ns"]
        require(self.pid == ready["sink_pid"] and ready["run_nonce"] == nonce
                and 0 < self.hwnd < 2**(8 * ctypes.sizeof(wintypes.HWND))
                and type(self.birth) is int and self.birth > 0, "sink READY identity differs from spawned fixture")
        self.image = stage / "keys.exe"
        # Popen retains this kernel handle until child teardown, even if its PID is reused.
        self.handle = wintypes.HANDLE(int(process._handle))
        if geometry is not None:
            self.primary, self.slot, self.origin, self.destination = geometry

        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        user = ctypes.WinDLL("user32", use_last_error=True)
        dwm = ctypes.WinDLL("dwmapi", use_last_error=True)
        dword, hwnd = wintypes.DWORD, wintypes.HWND
        filetime = ctypes.POINTER(wintypes.FILETIME)
        pdword = ctypes.POINTER(dword)
        prect = ctypes.POINTER(wintypes.RECT)
        ppoint = ctypes.POINTER(wintypes.POINT)
        self.process_id = winapi(kernel, "GetProcessId", dword, wintypes.HANDLE)
        self.process_times = winapi(kernel, "GetProcessTimes", wintypes.BOOL, wintypes.HANDLE,
                                    filetime, filetime, filetime, filetime)
        self.process_image = winapi(kernel, "QueryFullProcessImageNameW", wintypes.BOOL,
                                    wintypes.HANDLE, dword, wintypes.LPWSTR, pdword)
        self.process_session = winapi(kernel, "ProcessIdToSessionId", wintypes.BOOL, dword, pdword)
        self.console_session = winapi(kernel, "WTSGetActiveConsoleSessionId", dword)
        self.window_pid = winapi(user, "GetWindowThreadProcessId", dword, hwnd, pdword)
        self.window_class = winapi(user, "GetClassNameW", ctypes.c_int, hwnd, wintypes.LPWSTR, ctypes.c_int)
        self.window_root = winapi(user, "GetAncestor", hwnd, hwnd, wintypes.UINT)
        self.enabled = winapi(user, "IsWindowEnabled", wintypes.BOOL, hwnd)
        self.visible = winapi(user, "IsWindowVisible", wintypes.BOOL, hwnd)
        self.minimized = winapi(user, "IsIconic", wintypes.BOOL, hwnd)
        self.window_rect = winapi(user, "GetWindowRect", wintypes.BOOL, hwnd, prect)
        self.client_rect = winapi(user, "GetClientRect", wintypes.BOOL, hwnd, prect)
        self.screen_point = winapi(user, "ClientToScreen", wintypes.BOOL, hwnd, ppoint)
        self.window_at = winapi(user, "WindowFromPoint", hwnd, wintypes.POINT)
        self.gui_thread = winapi(user, "GetGUIThreadInfo", wintypes.BOOL, dword, ctypes.POINTER(GuiThreadInfo))
        self.key_state = winapi(user, "GetAsyncKeyState", wintypes.SHORT, ctypes.c_int)
        self.top_window = winapi(user, "GetTopWindow", hwnd, hwnd)
        self.related_window = winapi(user, "GetWindow", hwnd, hwnd, wintypes.UINT)
        self.foreground = winapi(user, "GetForegroundWindow", hwnd)
        self.request_foreground = winapi(user, "SetForegroundWindow", wintypes.BOOL, hwnd)
        self.cursor = winapi(user, "GetPhysicalCursorPos", wintypes.BOOL, ppoint)
        self.stage_cursor = winapi(user, "SetPhysicalCursorPos", wintypes.BOOL, ctypes.c_int, ctypes.c_int)
        self.monitor_at = winapi(user, "MonitorFromPoint", wintypes.HMONITOR, wintypes.POINT, dword)
        self.monitor_info = winapi(user, "GetMonitorInfoW", wintypes.BOOL, wintypes.HMONITOR,
                                   ctypes.POINTER(MonitorInfo))
        self.dpi_context = winapi(user, "SetThreadDpiAwarenessContext", wintypes.HANDLE, wintypes.HANDLE)
        self.dwm_attribute = winapi(dwm, "DwmGetWindowAttribute", wintypes.LONG, hwnd, dword, pdword, dword)
        self.thread = None
        self.identity()

    def identity(self):
        result = wintypes.DWORD()
        run_session, sink_session = wintypes.DWORD(), wintypes.DWORD()
        times = [wintypes.FILETIME() for _ in range(4)]
        image = ctypes.create_unicode_buffer(32768)
        size = wintypes.DWORD(len(image))
        name = ctypes.create_unicode_buffer(64)
        cloaked = wintypes.DWORD()
        thread = self.window_pid(self.hwnd, ctypes.byref(result))
        require(self.process.poll() is None and self.process_id(self.handle) == self.pid
                and self.process_times(self.handle, *(ctypes.byref(value) for value in times))
                and (times[0].dwHighDateTime << 32 | times[0].dwLowDateTime) == self.birth
                and self.process_image(self.handle, 0, image, ctypes.byref(size))
                and os.path.samefile(image.value, self.image)
                and self.process_session(os.getpid(), ctypes.byref(run_session))
                and self.process_session(self.pid, ctypes.byref(sink_session))
                and run_session.value == sink_session.value == self.console_session() != 0xFFFFFFFF
                and thread and self.thread in (None, thread) and result.value == self.pid
                and self.window_root(self.hwnd, 2) == self.hwnd  # GA_ROOT
                and self.window_class(self.hwnd, name, len(name)) and name.value == "BackstageTestKeySink"
                and self.enabled(self.hwnd) and self.visible(self.hwnd) and not self.minimized(self.hwnd)
                and self.dwm_attribute(self.hwnd, 14, ctypes.byref(cloaked), ctypes.sizeof(cloaked)) == 0
                and not cloaked.value, "exact live sink identity or visibility changed")
        self.thread = thread

    def monitor(self, coordinate):
        handle = self.monitor_at(wintypes.POINT(*coordinate), 0)  # MONITOR_DEFAULTTONULL
        info = MonitorInfo(size=ctypes.sizeof(MonitorInfo))
        require(handle and self.monitor_info(handle, ctypes.byref(info)), "physical point has no active monitor")
        return handle, as_rect(info.monitor), bool(info.flags & 1)  # MONITORINFOF_PRIMARY

    @contextmanager
    def physical_coordinates(self):
        previous = self.dpi_context(wintypes.HANDLE(-4))  # DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
        require(previous, "physical per-monitor DPI context is unavailable")
        try:
            yield
        finally:
            require(self.dpi_context(previous), "cannot restore the prior DPI context")

    def snapshot(self):
        self.identity()
        primary, primary_bounds, is_primary = self.monitor(self.origin)
        slot, slot_bounds, slot_primary = self.monitor(self.destination)
        require(primary != slot and is_primary and not slot_primary
                and primary_bounds == self.primary and slot_bounds == self.slot,
                "active adjacent physical monitor geometry differs from the pinned run")
        return self.primary_sink_snapshot(primary_bounds)

    def primary_sink_snapshot(self, expected_primary=None):
        self.identity()
        outer, client = wintypes.RECT(), wintypes.RECT()
        require(self.window_rect(self.hwnd, ctypes.byref(outer))
                and self.client_rect(self.hwnd, ctypes.byref(client)), "sink rectangle unavailable")
        left, top, right, bottom = as_rect(outer)
        _, primary_bounds, is_primary = self.monitor((left, top))
        require(left < right and top < bottom and is_primary
                and (expected_primary is None or primary_bounds == expected_primary)
                and contains(primary_bounds, (right - 1, bottom - 1)),
                "sink is outside the primary monitor")
        require(client.right - client.left >= 32 and client.bottom - client.top >= 32,
                "sink client area is too small for a safe activation point")
        center = wintypes.POINT((client.left + client.right) // 2, (client.top + client.bottom) // 2)
        require(self.screen_point(self.hwnd, ctypes.byref(center))
                and contains(primary_bounds, (center.x, center.y)), "sink client point is outside the primary")
        return dict(zip(("left", "top", "right", "bottom"), (left, top, right, bottom), strict=True)), center

    def check_fallback_point(self, center):
        # These are the E7 owned-activation preconditions for a click target.
        gui = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        name = ctypes.create_unicode_buffer(64)
        require(self.gui_thread(0, ctypes.byref(gui)) and gui.active and not gui.capture and not gui.menu_owner
                and not (gui.flags & 0x1e) and self.window_class(gui.active, name, len(name))
                and name.value != "#32770" and not self.related_window(gui.active, 4),
                "a menu, capture, move/resize, or owned dialog prevents safe sink activation")
        buttons_and_modifiers = (1, 2, 4, 5, 6, 0x10, 0x11, 0x12, 0x5b, 0x5c)
        require(all(self.key_state(key) >= 0 for key in buttons_and_modifiers),
                "a pointer button or keyboard modifier is held")
        candidate = self.top_window(None)
        for _ in range(256):
            require(candidate, "sink is absent from the desktop z-order")
            if candidate == self.hwnd:
                break
            cloaked = wintypes.DWORD()
            if self.visible(candidate) and not (
                self.dwm_attribute(candidate, 14, ctypes.byref(cloaked), ctypes.sizeof(cloaked)) == 0
                and cloaked.value
            ):
                rect = wintypes.RECT()
                require(self.window_rect(candidate, ctypes.byref(rect))
                        and not contains(as_rect(rect), (center.x, center.y)),
                        "another visible window covers the sink activation point")
            candidate = self.related_window(candidate, 2)  # GW_HWNDNEXT
        self.identity()
        require(candidate == self.hwnd and self.window_at(center) == self.hwnd,
                "the validated client activation point does not hit the owned sink")

    def prepare(self):
        window_bounds, _ = self.snapshot()
        requested = self.request_owned_foreground()
        current_bounds, center = self.snapshot()
        require(current_bounds == window_bounds, "sink moved while requesting foreground")
        focused = self.foreground() == self.hwnd
        if not focused:
            self.check_fallback_point(center)
        return window_bounds, dict(foregroundObserved=focused, foregroundRequestReported=requested,
                                   fallbackClientPoint=None if focused else [center.x, center.y],
                                   origin=list(self.origin), destination=list(self.destination),
                                   primaryBounds=list(self.primary))

    def request_owned_foreground(self):
        requested = False
        if self.foreground() != self.hwnd:
            self.identity()
            requested = bool(self.request_foreground(self.hwnd))
            deadline = time.monotonic() + 0.3
            while self.foreground() != self.hwnd and time.monotonic() < deadline:
                time.sleep(0.02)
        return requested

    def physical_cursor(self):
        cursor = wintypes.POINT()
        require(self.cursor(ctypes.byref(cursor)), "cannot sample the physical pointer")
        return cursor.x, cursor.y

    def verify(self, window_bounds, stage_pointer=False):
        current_bounds, _ = self.snapshot()
        require(current_bounds == window_bounds and self.foreground() == self.hwnd,
                "exact sink geometry or foreground disagrees with the signed setup")
        cursor = wintypes.POINT()
        require(self.cursor(ctypes.byref(cursor)), "cannot sample the physical pointer")
        if stage_pointer and (cursor.x, cursor.y) != self.origin:
            self.identity()
            require(self.foreground() == self.hwnd and self.stage_cursor(*self.origin),
                    "one-time physical setup position was refused")
            require(self.cursor(ctypes.byref(cursor)), "cannot verify the physical setup position")
        self.identity()
        require((cursor.x, cursor.y) == self.origin and self.foreground() == self.hwnd,
                "physical pointer origin or exact foreground did not verify")


def receipt(output, name, data, key):
    path = output / f"{name}.receipt.json"
    deadline = time.monotonic() + 13
    issue = time.time_ns()
    request = dict(data, action=name, requestId=uuid4().hex, issuedUnixNs=issue,
                   expiresUnixNs=issue + 13_000_000_000)
    request["signature"] = signature(key, b"request", request)
    write_json(output / f"{name}.request.json", request)
    try:
        while time.monotonic() < deadline:
            if path.is_file():
                record = json.loads(path.read_bytes())
                require(hmac.compare_digest(record["signature"], signature(key, b"receipt", record))
                        and record["action"] == name and UUID(record["uuid"]) == UUID(data["uuid"])
                        and record["runNonce"] == data["runNonce"] and record["success"] is True
                        and record["requestId"] == request["requestId"]
                        and record["requestSignature"] == request["signature"]
                        and record["name"] == data["qemuName"]
                        and record["launcherPid"] == data["launcherPid"]
                        and record["move"] == data.get("approvedMove")
                        and issue <= record["dispatchedUnixNs"] <= request["expiresUnixNs"],
                        f"{name} receipt does not match the pinned run")
                return record
            time.sleep(0.1)
    except BaseException:
        # Keep the controller and lease up until the dispatched request has
        # expired, including when a malformed receipt arrives before expiry.
        time.sleep(max(0, deadline - time.monotonic()) + 0.05)
        raise
    raise RuntimeError(f"timed out waiting for {name} hardware receipt")


def run(config, output, jobs):
    stage = Path(__file__).resolve().parent
    focus_geometry(config, config["focusSlotBounds"])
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
    key = bytes.fromhex(config["sealKey"])
    require(len(key) == 32 and type(config["launcherPid"]) is int and config["launcherPid"] > 0,
            "invalid operator key or launcher PID pin")
    vm_uuid = str(UUID(config["vmUuid"]))
    require(re.fullmatch(r"backstage-e3-[0-9a-f]{12}", config["qemuName"]), "invalid pinned QEMU run name")
    control = start("control", "backstage-display-probe.exe", "e3-owned", *pins, output,
                    "ordinary", "cursor-commission")
    slot = control.expect("slot-ready")
    geometry = focus_geometry(config, slot["bounds"])
    sink = start("sink", "keys.exe", 75, slot["run_nonce"])
    sink_ready = sink.expect("ready")
    scope = dict(runNonce=slot["run_nonce"], uuid=vm_uuid,
                 qemuName=config["qemuName"], launcherPid=config["launcherPid"])
    setup = SinkSetup(sink.process, sink_ready, stage, slot["run_nonce"], geometry)
    with setup.physical_coordinates():
        sink_bounds, focus = setup.prepare()
    focused = receipt(output, "focus-sink", dict(scope, sink=sink_ready, bounds=sink_bounds,
                                               focus=focus, slotBounds=slot["bounds"]), key)
    with setup.physical_coordinates():
        setup.verify(sink_bounds, stage_pointer=True)
    observed = dict(scope, sink=sink_ready, bounds=sink_bounds, origin=focus["origin"], foreground=True,
                    requestId=focused["requestId"], requestSignature=focused["requestSignature"])
    observed["signature"] = signature(key, b"setup", observed)
    write_json(output / "focus-sink.verified.json", observed)
    events = start("events", "events.exe", 51, slot["fixture_pid"], slot["run_nonce"],
                   sink_ready["sink_pid"])
    ready = events.expect("ready")
    require(ready["sink_foreground"] and not ready["fixture_foreground"]
            and ready["fixture_birth_100ns"] == slot["fixture_birth_100ns"]
            and ready["sink_birth_100ns"] == sink_ready["sink_birth_100ns"]
            and int(ready["sink_window"], 16) == setup.hwnd,
            "event recorder did not bind the expected fixture processes and focused sink")
    observer = start("observer", "guard-observe.exe", "--e8-challenger", sink_ready["sink_pid"],
                     slot["fixture_pid"])
    observer.expect("ready")
    with setup.physical_coordinates():
        setup.verify(sink_bounds)
    control.send(f'bind {sink_ready["sink_pid"]}')
    control.send("arm-baseline")
    origin = control.expect("baseline-armed")
    require([origin["x"], origin["y"]] == focus["origin"], "native baseline did not arm at the signed origin")
    pointer = dict(scope, origin=[origin["x"], origin["y"]], slotBounds=slot["bounds"])
    crossing_move = config["crossMove"]
    baseline = receipt(output, "cross-baseline", dict(pointer, approvedMove=crossing_move), key)
    control.send("crossing")
    crossed = control.expect("baseline-crossing")
    require([crossed["x"], crossed["y"]] == focus["destination"],
            "native baseline did not reach the signed one-step destination")
    observer.send("crossing")
    sample = observer.expect("crossing")
    require(sample["inside_hidden"] and sample["trial"] == 1,
            "independent pointer sample did not witness the positive control")
    pointer["destination"] = [crossed["x"], crossed["y"]]
    receipt(output, "return-origin", dict(pointer, approvedMove=config["returnMove"]), key)
    control.send("returned")
    control.expect("ready")
    control.send("arm")
    control.expect("armed")
    guarded = receipt(output, "cross-guarded", dict(pointer, approvedMove=crossing_move), key)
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
        result["processes"] = []
        for job in jobs:
            try:
                result["processes"].append(job.finish())
            except BaseException as error:
                result["processes"].append({"name": job.name, "joined": False,
                                            "errors": [f"unexpected cleanup failure: {error}"]})
        control = next((job for job in jobs if job.name == "control"), None)
        reports = [row["data"] for row in control.rows
                   if row["event"] == "production-cleanup"] if control else []
        result["cleanupVerified"] = len(reports) == 1 and all(
            reports[0][key] is True for key in ("allSlotsFree", "originalTopologyRestored",
                                                "originalSavedTopologyRestored")
        ) and reports[0]["releaseErrors"] == []
        result["commissioned"] = bool(result["cleanupVerified"] and "measurement" in result
                                      and all(p["joined"] and p["exit"] == 0 and not p["forced"]
                                              and not p["errors"]
                                              for p in result["processes"]))
        write_json(output / "result.json", result)
    return 0 if result["commissioned"] else 1


if __name__ == "__main__":
    sys.exit(main())
