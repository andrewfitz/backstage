"""Host cursor broker for the exact ARM recovery E3 Microsoft Windows test console."""

import hashlib
import hmac
import json
import os
import re
import secrets
import socket
import struct
import subprocess
import time

import e3_qmp as qmp


DELTA = [-8, 0]
ORIGIN = [0, 32]
SLOT = {"x": -1920, "y": -1016, "width": 1920, "height": 1080}
VECTOR = [{"type": "rel", "data": {"axis": "x", "value": -8}},
          {"type": "rel", "data": {"axis": "y", "value": 0}}]
MAX_FRAME = 65_536
TICKET_TTL_NS = 2_000_000_000
DISPATCH_MARGIN_NS = 250_000_000
BASELINE_RAW_DELAY_NS = 35_000_000
FULL_PHASE_LIMIT_NS = 1_550_000_000_000
FULL_HID_ROUTE = [
    {"absolute": True, "current": False, "index": 1, "name": "QEMU HID Tablet"},
    {"absolute": False, "current": True, "index": 2, "name": "QEMU HID Mouse"},
]
VERSION = "e3-cursor-batch-1"


def tag(key, domain, fields):
    return hmac.new(key, domain + b"\0" + qmp.canonical(fields).encode("ascii"),
                    hashlib.sha256).hexdigest()


def nonce(value):
    return type(value) is str and re.fullmatch("[0-9a-f]{32}", value)


def ints(value, length):
    return type(value) is list and len(value) == length and all(type(part) is int for part in value)


def during(deadline):
    remaining = (deadline - time.monotonic_ns()) / 1_000_000_000
    qmp.require(remaining > 0, "bounded hardware exchange expired")
    return remaining


def signed(key, kind, data):
    frame = dict(data, version=VERSION, kind=kind)
    frame["signature"] = tag(key, b"frame", frame)
    return frame


class Frames:
    """One protected binary length prefix and canonical ASCII JSON object per exchange."""

    def __init__(self, connection, key):
        self.connection = connection
        self.key = key

    def send(self, kind, frame, deadline):
        signed_frame = signed(self.key, kind, frame)
        data = qmp.canonical(signed_frame).encode("ascii")
        qmp.require(len(data) <= MAX_FRAME, "outgoing hardware frame exceeds its bound")
        self.connection.settimeout(during(deadline))
        self.connection.sendall(struct.pack("!I", len(data)) + data)
        return signed_frame

    def _exact(self, length, deadline):
        data = bytearray()
        while len(data) < length:
            self.connection.settimeout(during(deadline))
            part = self.connection.recv(length - len(data))
            qmp.require(part, "protected guest disconnected during the hardware frame")
            data.extend(part)
        return bytes(data)

    def receive(self, kind, deadline):
        size = struct.unpack("!I", self._exact(4, deadline))[0]
        qmp.require(1 <= size <= MAX_FRAME, "invalid protected guest frame length")
        raw = self._exact(size, deadline)
        frame = json.loads(raw)
        qmp.require(type(frame) is dict and frame.get("version") == VERSION and frame.get("kind") == kind
                    and qmp.canonical(frame).encode("ascii") == raw,
                    "unrecognized, out-of-order or noncanonical protected guest frame")
        mac = frame["signature"]
        body = {field: value for field, value in frame.items() if field != "signature"}
        qmp.require(type(mac) is str and hmac.compare_digest(mac, tag(self.key, b"frame", body)),
                    "protected guest frame authentication failed")
        during(deadline)
        return frame


def exact_fields(frame, body):
    qmp.require(set(frame) == set(body) | {"kind", "version", "signature"}
                and all(qmp.canonical(frame[key]) == qmp.canonical(value) for key, value in body.items()),
                "protected guest frame changed a pinned field or shape")


def read_key(path):
    qmp.private_path(path, False)
    with path.open("rb") as source:
        raw = source.read(67)
    qmp.require(re.fullmatch(rb"[0-9a-f]{64}\n?", raw) is not None, "invalid protected 256-bit key")
    key = bytes.fromhex(raw.decode("ascii").strip())
    qmp.require(any(key), "protected key cannot be zero")
    return key


def check_identity(identity, scope):
    qmp.require(type(identity) is dict and set(identity) == {
        "guestUuid", "runNonce", "leaseNonce", "phase", "origin", "bounds", "sink", "fixture", "trials",
    }, "invalid independently pinned native batch identity")
    qmp.require(identity["guestUuid"] == str(scope.uuid)
                and nonce(identity["runNonce"]) and nonce(identity["leaseNonce"])
                and identity["phase"] in ("baseline", "guarded-smoke", "guarded")
                and qmp.canonical(identity["origin"]) == qmp.canonical(ORIGIN)
                and qmp.canonical(identity["bounds"]) == qmp.canonical(SLOT)
                and type(identity["trials"]) is int,
                "batch identity differs from the exact wide-edge test scope or counts")
    allowed = {"baseline": range(1, 4), "guarded-smoke": range(2, 4), "guarded": (10_000,)}
    qmp.require(identity["trials"] in allowed[identity["phase"]], "batch count differs from its signed phase")
    for role in ("sink", "fixture"):
        process = identity[role]
        qmp.require(type(process) is dict and set(process) == {"pid", "birth", "hwnd", "thread"}
                    and all(type(value) is int and 0 < value < 2**(32 if field in ("pid", "thread") else 64)
                            for field, value in process.items()),
                    "native process identity lacks PID, creation time, HWND or thread")
    qmp.require(identity["sink"]["pid"] != identity["fixture"]["pid"]
                and identity["sink"]["hwnd"] != identity["fixture"]["hwnd"],
                "foreground sink and challenger must be separate owned processes and windows")


def forward_argv(route, local_port, guest_port):
    """Invoke the independently pinned operator wrapper's dedicated forward mode."""
    qmp.require(all(type(port) is int and 49152 <= port <= 65535 for port in (local_port, guest_port)),
                "each endpoint requires an independently pinned high loopback port")
    route.verify_wrapper()
    return [str(route.ssh_wrapper), "--e3-loopback-forward", str(local_port), str(guest_port)]


class ExactMotion:
    """One continuously pinned QMP socket. The broker is its only caller."""

    def __init__(self, scope, *, check_name_each_move=False):
        self.scope = scope
        self.pin = qmp.prove_local(scope)
        qmp.require(self.pin == (scope.route.name, *scope.peer),
                    "live hardware broker endpoint differs from the independent operator pin")
        self.connection = None
        self.stream = None
        self.check_name_each_move = check_name_each_move

    def __enter__(self):
        connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.connection = connection
        try:
            connection.settimeout(3)
            connection.connect(str(self.scope.socket))
            self.check_peer()
            self.stream = connection.makefile("rb")
            self.monitor = qmp.Monitor(connection, self.stream)
            self.monitor.response()["QMP"]
            self.monitor.request("qmp_capabilities")
            qmp.require(self.monitor.request("query-name")["name"] == self.pin[0],
                        "live QMP name differs from the exact recovery clone")
            self.mice = self.monitor.request("query-mice")
            relative = [device for device in self.mice if device["absolute"] is False]
            qmp.require(len(relative) == 1 and relative[0]["name"] == "QEMU HID Mouse",
                        "expected one exact relative virtual USB mouse")
            if self.check_name_each_move:
                qmp.require(qmp.canonical(self.mice) == qmp.canonical(FULL_HID_ROUTE),
                            "full guarded QMP device list differs from the pinned wide positive control")
        except BaseException:
            self.__exit__(None, None, None)
            raise
        return self

    def __exit__(self, _kind, _error, _traceback):
        if self.stream:
            self.stream.close()
        if self.connection:
            self.connection.close()

    def check_peer(self):
        info = self.scope.socket.lstat()
        qmp.require(self.connection.getsockopt(0, 2) == self.scope.pid
                    and (info.st_dev, info.st_ino) == self.pin[1:],
                    "QMP peer or private socket inode changed")

    def move(self, deadline, *, recheck):
        self.check_peer()
        if recheck:
            qmp.require(qmp.prove_local(self.scope) == self.pin,
                        "independent QMP process, disk or configured endpoint changed")
        self.connection.settimeout(during(deadline))
        state = self.monitor.request("query-status")
        qmp.require(state["running"] is True and state["status"] == "running",
                    "exact QEMU recovery clone is not running")
        if self.check_name_each_move:
            self.connection.settimeout(during(deadline))
            qmp.require(self.monitor.request("query-name")["name"] == self.pin[0],
                        "full guarded grant QMP name changed")
        self.connection.settimeout(during(deadline))
        qmp.require(self.monitor.request("query-mice") == self.mice,
                    "native HID route changed from the proven positive control")
        self.check_peer()
        before = time.monotonic_ns()
        self.connection.settimeout(during(deadline))
        reply = self.monitor.request("input-send-event", {"events": VECTOR})
        after = time.monotonic_ns()
        qmp.require(reply == {} and after < deadline, "exact hardware dispatch was late or unconfirmed")
        return {"vector": VECTOR, "qmpReply": reply, "hostMotionNs": [before, after],
                "qemuName": self.pin[0], "launcherPid": self.scope.pid}


class Broker:
    def __init__(self, frames, motion, identity, host_key, journal, *, first_motion_delay_ns=0):
        self.frames = frames
        self.motion = motion
        self.identity = identity
        self.host_key = host_key
        self.journal = journal
        self.previous = "0" * 64
        qmp.require(type(first_motion_delay_ns) is int and
                    (first_motion_delay_ns == 0 or (first_motion_delay_ns == BASELINE_RAW_DELAY_NS
                                                     and identity["phase"] == "baseline" and identity["trials"] == 1)),
                    "only baseline one may opt in to the raw input tick fence")
        self.first_motion_delay_ns = first_motion_delay_ns

    def await_baseline_tick_fence(self, deadline):
        if not self.first_motion_delay_ns:
            return
        until = time.monotonic_ns() + self.first_motion_delay_ns
        qmp.require(until < deadline, "authenticated baseline grant cannot cover the raw input tick fence")
        while (remaining := until - time.monotonic_ns()) > 0:
            time.sleep(remaining / 1_000_000_000)
        during(deadline)

    def record(self, kind, payload):
        event = dict(kind=kind, previous=self.previous, payload=payload)
        event["hostJournalSignature"] = tag(self.host_key, b"host-journal", event)
        self.previous = event["hostJournalSignature"]
        self.journal.write(qmp.canonical(event) + "\n")
        self.journal.flush()
        os.fsync(self.journal.fileno())

    def run(self):
        identity = self.identity
        guarded = identity["phase"] in ("guarded-smoke", "guarded")
        session = secrets.token_hex(16)
        start = time.monotonic_ns()
        phase_end = start + (FULL_PHASE_LIMIT_NS if identity["phase"] == "guarded" else 7_200_000_000_000)
        context = {"identity": identity, "sessionNonce": session}
        self.frames.send("begin", context, start + 5_000_000_000)
        hello = self.frames.receive("hello", start + 5_000_000_000)
        exact_fields(hello, context)
        self.record("hello", hello)
        durations = []
        for trial in range(1, identity["trials"] + 1):
            offer_ns = time.monotonic_ns()
            deadline = min(phase_end, offer_ns + TICKET_TTL_NS)
            packet = {"sessionNonce": session, "runNonce": identity["runNonce"], "leaseNonce": identity["leaseNonce"],
                      "phase": identity["phase"], "trial": trial, "challenge": secrets.token_hex(16), "delta": DELTA}
            self.frames.send("offer", packet, deadline)
            arm = self.frames.receive("armed", deadline)
            lower, upper = arm["guestIssuedNs"], arm["guestExpiresNs"]
            qmp.require(type(lower) is int and type(upper) is int and lower > 0 and upper - lower == TICKET_TTL_NS,
                        "guest arm lacks its exact bounded lifetime")
            expected_arm = {"trial": trial, "callbackArmed": guarded, "foregroundSink": identity["sink"],
                            "position": ORIGIN, "leaseVerified": True}
            exact_fields(arm, dict(packet, guestIssuedNs=lower, guestExpiresNs=upper, arm=expected_arm))
            self.record("claim", arm)
            dispatch_deadline = deadline - DISPATCH_MARGIN_NS
            self.await_baseline_tick_fence(dispatch_deadline)
            motion = self.motion.move(dispatch_deadline, recheck=trial == 1 or trial % 200 == 0)
            grant = dict(packet, armedSignature=arm["signature"], **motion)
            grant["hostSignature"] = tag(self.host_key, b"host-receipt", grant)
            # Preserve the exact outbound bytes independently before the guest can answer.
            receipt = signed(self.frames.key, "receipt", grant)
            self.record("receipt", receipt)
            qmp.require(self.frames.send("receipt", grant, deadline) == receipt, "receipt serialization changed")
            result = self.frames.receive("sample", deadline)
            position = result["position"]
            duration = result["durationNs"]
            qmp.require(ints(position, 2) and
                        (position == ORIGIN if guarded else -16 <= position[0] < 0 and position[1] == ORIGIN[1]),
                        "independent native pointer sample did not demonstrate the expected physical result")
            qmp.require(type(duration) is int and 0 < duration < 2**64 if guarded else duration is None,
                        "native mouse callback evidence differs from the phase")
            exact_fields(result, dict(packet, receiptSignature=receipt["signature"], hostSignature=grant["hostSignature"],
                                      position=position, insideLeasedOutput=not guarded, stableSink=identity["sink"],
                                      leaseVerified=True, callbackCount=1 if guarded else 0, durationNs=duration,
                                      resetPosition=None if guarded else ORIGIN))
            self.record("sample", result)
            if guarded:
                durations.append(duration)
        close_deadline = min(phase_end, time.monotonic_ns() + 30_000_000_000)
        self.frames.send("finish", context, close_deadline)
        closed = self.frames.receive("closed", close_deadline)
        exact_fields(closed, dict(context, trials=identity["trials"], leaseRestored=True, allChildrenJoined=True))
        self.record("closed", closed)
        p99 = sorted(durations)[(len(durations) * 99 + 99) // 100 - 1] if durations else None
        result = {"phase": identity["phase"], "runNonce": identity["runNonce"], "trials": identity["trials"],
                  "closed": True, "callbackP99Ns": p99, "journalSignature": self.previous,
                  "fullE3Qualified": False}
        if identity["phase"] == "guarded":
            result["phaseDurationNs"] = time.monotonic_ns() - start
            qmp.require(0 < result["phaseDurationNs"] < FULL_PHASE_LIMIT_NS,
                        "full guarded broker closed outside its absolute budget")
        return result


def verify_journal(path, shared_key, host_key, identity):
    """Check the private one-claim/receipt/sample chain independently of guest export."""
    qmp.private_path(path, False)
    previous = "0" * 64
    session = None
    count = identity["trials"]
    with path.open("rb") as stream:
        def read(expected_kind, frame_kind):
            nonlocal previous
            raw = stream.readline(MAX_FRAME + 2048)
            qmp.require(raw.endswith(b"\n") and len(raw) < MAX_FRAME + 2048,
                        "missing or oversized private hardware journal record")
            event = json.loads(raw)
            payload = event["payload"]
            digest = event["hostJournalSignature"]
            entry = {"kind": expected_kind, "previous": previous, "payload": payload}
            qmp.require(set(event) == set(entry) | {"hostJournalSignature"}
                        and event["kind"] == expected_kind and event["previous"] == previous
                        and hmac.compare_digest(digest, tag(host_key, b"host-journal", entry)),
                        "private hardware journal order or authenticator changed")
            body = {field: value for field, value in payload.items()
                    if field not in ("kind", "version", "signature")}
            qmp.require(payload == signed(shared_key, frame_kind, body),
                        "native frame bytes differ from the exact signed journal")
            previous = digest
            return payload, body

        hello, _ = read("hello", "hello")
        session = hello["sessionNonce"]
        qmp.require(nonce(session), "journal has no exact broker session")
        exact_fields(hello, {"identity": identity, "sessionNonce": session})
        seen = set()
        for trial in range(1, count + 1):
            claim, _ = read("claim", "armed")
            receipt, receipt_body = read("receipt", "receipt")
            sample, _ = read("sample", "sample")
            challenge = claim["challenge"]
            qmp.require(nonce(challenge) and challenge not in seen, "private journal reused an armed challenge")
            seen.add(challenge)
            shared = dict(sessionNonce=session, runNonce=identity["runNonce"], leaseNonce=identity["leaseNonce"],
                          phase=identity["phase"], trial=trial, challenge=challenge, delta=DELTA)
            qmp.require(all(qmp.canonical(row[key]) == qmp.canonical(value)
                            for row in (claim, receipt, sample) for key, value in shared.items()),
                        "private hardware journal changed phase or trial scope")
            host_signature = receipt_body.pop("hostSignature")
            qmp.require(hmac.compare_digest(host_signature, tag(host_key, b"host-receipt", receipt_body))
                        and receipt["armedSignature"] == claim["signature"]
                        and receipt["qmpReply"] == {} and receipt["vector"] == VECTOR
                        and sample["receiptSignature"] == receipt["signature"]
                        and sample["hostSignature"] == host_signature,
                        "native sample differs from the sole independent hardware receipt")
        closed, _ = read("closed", "closed")
        exact_fields(closed, {"identity": identity, "sessionNonce": session, "trials": count,
                              "leaseRestored": True, "allChildrenJoined": True})
        qmp.require(not stream.read(1), "extra private hardware journal records")
    return previous


def run_phase(scope, identity, evidence, shared_key, host_key, local_port, guest_port,
              *, first_motion_delay_ns=0):
    """Run an explicitly approved phase. Never reconnect after the first authenticated exchange."""
    check_identity(identity, scope)
    first, second = read_key(shared_key), read_key(host_key)
    qmp.require(not hmac.compare_digest(first, second), "host-only key and guest credential must be separate")
    evidence.mkdir(mode=0o700)
    qmp.private_path(evidence, True)
    ssh_argv = forward_argv(scope.route, local_port, guest_port)
    log_fd = os.open(evidence / "ssh.stderr.txt", os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(log_fd, "wb") as log:
        forward = subprocess.Popen(ssh_argv, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=log)
        connection = None
        try:
            deadline = time.monotonic_ns() + 10_000_000_000
            while connection is None:
                qmp.require(forward.poll() is None, "pinned loopback SSH forward failed")
                try:
                    connection = socket.create_connection(("127.0.0.1", local_port), timeout=min(0.5, during(deadline)))
                except ConnectionRefusedError:
                    time.sleep(0.05)
            connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            journal = evidence / "host-journal.jsonl"
            with connection:
                journal_fd = os.open(journal, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                with os.fdopen(journal_fd, "w", encoding="ascii") as out, \
                        ExactMotion(scope, check_name_each_move=identity["phase"] == "guarded") as motion:
                    result = Broker(Frames(connection, first), motion, identity, second, out,
                                    first_motion_delay_ns=first_motion_delay_ns).run()
                    if identity["phase"] == "guarded":
                        result["qmpMouseDevices"] = motion.mice
            qmp.require(verify_journal(journal, first, second, identity) == result["journalSignature"],
                        "durable independent journal differs from the live run")
            return result
        finally:
            if forward.poll() is None:
                forward.terminate()
                try:
                    forward.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    forward.kill()
                    forward.wait(timeout=3)
