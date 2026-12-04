"""Streaming verification for the independent native ordinary E3 cursor evidence."""

from contextlib import ExitStack
import hashlib
import hmac
import os
import stat

import e3_hardware_batch_host as broker
import e3_host_operator as pilot
import e3_qmp as qmp


COUNT = 10_000
MODE = "guarded"
PRIMARY_BOUNDS = {"x": 0, "y": 0, "width": 1024, "height": 768}
STDERR = {f"{role}.stderr.txt" for role in pilot.CHILDREN}
STREAMS = STDERR | {f"{role}.jsonl" for role in pilot.CHILDREN} | {"loopback-wire.jsonl"}
MAX_STREAM = 96 * 1024**2
MAX_LINE = 65_536
MAX_RECORDS = 100_000
RESTORED = {"allSlotsFree": True, "originalTopologyRestored": True,
            "originalSavedTopologyRestored": True, "releaseErrors": []}

require = pilot.require


def stat_key(info):
    return (info.st_dev, info.st_ino, info.st_size, info.st_mode, info.st_mtime_ns, info.st_ctime_ns)


class Lines:
    def __init__(self, path, meta=None):
        self.path, self.meta = path, meta
        self.records = 0
        self.consumed = 0
        self.digest = hashlib.sha256()

    def __enter__(self):
        qmp.private_path(self.path, False)
        fd = os.open(self.path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        self.file = os.fdopen(fd, "rb")
        self.start = os.fstat(fd)
        try:
            require(stat.S_ISREG(self.start.st_mode) and self.start.st_nlink == 1
                    and self.start.st_size <= MAX_STREAM, "invalid full evidence file")
            if self.meta is not None:
                require(self.start.st_size == self.meta["bytes"], "full stream size differs from signed result")
        except BaseException:
            self.file.close()
            raise
        return self

    def __exit__(self, *args):
        self.file.close()

    def next(self):
        raw = self.file.readline(MAX_LINE + 1)
        require(0 < len(raw) <= MAX_LINE and raw.endswith(b"\n") and self.records < MAX_RECORDS,
                "missing, excessive or truncated full evidence record")
        self.consumed += len(raw)
        require(self.consumed <= self.start.st_size, "full evidence grew past its fixed byte bound")
        self.records += 1
        self.digest.update(raw)
        return pilot.object_json(raw)

    def complete(self):
        require(not self.file.read(1) and stat_key(self.start) == stat_key(os.fstat(self.file.fileno()))
                == stat_key(self.path.stat(follow_symlinks=False)), "extra or changed full evidence bytes")
        if self.meta is not None:
            require(self.meta["sha256"] == self.digest.hexdigest()
                    and (self.meta["records"] is None or self.meta["records"] == self.records),
                    "full stream hash or record count differs from signed result")

    def discard_bytes(self):
        while self.consumed < self.start.st_size:
            chunk = self.file.read(min(65536, self.start.st_size - self.consumed))
            require(chunk, "full binary evidence was truncated")
            self.consumed += len(chunk)
            self.digest.update(chunk)
        self.complete()


class WireAudit:
    def __init__(self, journal, wire, context, identity):
        self.journal, self.wire, self.context, self.identity = journal, wire, context, identity
        self.previous = "0" * 64
        self.guest_issued = 0
        self.host_after = 0
        self.guest_first = None
        self.host_first = None
        self.seen = set()
        hello = self.host("hello", "hello", "guest")
        self.session = hello["sessionNonce"]
        require(broker.nonce(self.session), "invalid full host session nonce")
        self.common = {"identity": identity, "sessionNonce": self.session}
        broker.exact_fields(hello, self.common)

    def wire_frame(self, kind, direction):
        row = self.wire.next()
        require(set(row) == {"direction", "frame"} and row["direction"] == direction,
                "unexpected full guest wire direction")
        pilot.signed_body(self.context, row["frame"], kind)
        return row["frame"]

    def host(self, kind, frame_kind, direction, *, before=None):
        row = self.journal.next()
        require(set(row) == {"kind", "previous", "payload", "hostJournalSignature"}
                and row["kind"] == kind and row["previous"] == self.previous
                and pilot.valid_hash(row["hostJournalSignature"]), "invalid full host journal order")
        body = {key: value for key, value in row.items() if key != "hostJournalSignature"}
        require(hmac.compare_digest(row["hostJournalSignature"], broker.tag(self.context.host, b"host-journal", body)),
                "full host-only journal signature differs")
        self.previous = row["hostJournalSignature"]
        if kind == "hello":
            begin = self.wire_frame("begin", "host")
            broker.exact_fields(begin, {"identity": self.identity, "sessionNonce": row["payload"]["sessionNonce"]})
        if before is not None:
            broker.exact_fields(self.wire_frame(before[0], "host"), before[1])
        wire = self.wire_frame(frame_kind, direction)
        require(pilot.canonical(wire) == pilot.canonical(row["payload"]), "full guest wire differs from independent host journal")
        return wire

    def trial(self, trial):
        # The offer is in the wire alone, so compare its exact fields to the host-authenticated arm.
        offer = self.wire_frame("offer", "host")
        challenge = offer["challenge"]
        require(broker.nonce(challenge) and challenge not in self.seen, "replayed full grant challenge")
        self.seen.add(challenge)
        common = {"sessionNonce": self.session, "runNonce": self.identity["runNonce"],
                  "leaseNonce": self.identity["leaseNonce"], "phase": "guarded",
                  "trial": trial, "challenge": challenge, "delta": broker.DELTA}
        broker.exact_fields(offer, common)
        arm = self.host("claim", "armed", "guest")
        lower, upper = arm["guestIssuedNs"], arm["guestExpiresNs"]
        require(type(lower) is int and type(upper) is int and self.guest_issued < lower
                and upper - lower == broker.TICKET_TTL_NS, "invalid full guest monotonic grant")
        self.guest_issued = lower
        if self.guest_first is None:
            self.guest_first = lower
        require(lower - self.guest_first < broker.FULL_PHASE_LIMIT_NS, "full guest logical arm clock exceeded its absolute budget")
        broker.exact_fields(arm, dict(common, guestIssuedNs=lower, guestExpiresNs=upper,
                                      arm={"trial": trial, "callbackArmed": True,
                                           "foregroundSink": self.identity["sink"],
                                           "position": broker.ORIGIN, "leaseVerified": True}))
        receipt = self.host("receipt", "receipt", "host")
        motion = receipt["hostMotionNs"]
        require(broker.ints(motion, 2) and self.host_after < motion[0] < motion[1]
                and motion[1] - motion[0] < broker.TICKET_TTL_NS, "invalid full host monotonic motion")
        self.host_after = motion[1]
        if self.host_first is None:
            self.host_first = motion[0]
        require(self.host_after - self.host_first < broker.FULL_PHASE_LIMIT_NS, "full host motion clock exceeded its absolute budget")
        fixed = dict(common, armedSignature=arm["signature"], vector=broker.VECTOR, qmpReply={},
                     qemuName=self.context.scope.route.name, launcherPid=self.context.scope.pid,
                     hostMotionNs=motion)
        host_signature = receipt["hostSignature"]
        require(pilot.valid_hash(host_signature)
                and hmac.compare_digest(host_signature, broker.tag(self.context.host, b"host-receipt", fixed)),
                "full motion lacks the pinned host-only receipt")
        broker.exact_fields(receipt, dict(fixed, hostSignature=host_signature))
        sample = self.host("sample", "sample", "guest")
        duration = sample["durationNs"]
        require(type(duration) is int and 0 < duration < 2**64, "invalid full guard callback duration")
        broker.exact_fields(sample, dict(common, receiptSignature=receipt["signature"], hostSignature=host_signature,
                                         position=broker.ORIGIN, insideLeasedOutput=False,
                                         stableSink=self.identity["sink"], leaseVerified=True,
                                         callbackCount=1, durationNs=duration, resetPosition=None))
        return duration

    def close(self, count):
        closed = self.host("closed", "closed", "guest", before=("finish", self.common))
        broker.exact_fields(closed, dict(self.common, trials=count, leaseRestored=True, allChildrenJoined=True))
        self.journal.complete()
        self.wire.complete()


class NativeAudit:
    def __init__(self, control, observer, identity, count):
        self.control, self.observer = control, observer
        self.identity, self.count = identity, count
        placement = control.next()
        require(placement["event"] == "diagnostic-edge-placement", "missing native placement evidence")
        geometry = placement["data"]
        require(geometry["sharedEdgePixels"] == 64 and geometry["persisted"] is False
                and geometry["primaryBounds"] == PRIMARY_BOUNDS and geometry["slotBounds"] == identity["bounds"]
                and type(geometry["savedBefore"]) is dict and geometry["savedBefore"] == geometry["savedAfter"]
                and type(geometry["activeBefore"]) is dict and type(geometry["activeAfter"]) is dict
                and geometry["activeBefore"] != geometry["activeAfter"], "native readback changed pinned wide geometry")
        slot = control.next()
        require(slot["event"] == "slot-ready" and slot["run_nonce"] == identity["runNonce"]
                and slot["bounds"] == identity["bounds"] and slot["fixture_pid"] == identity["fixture"]["pid"]
                and slot["fixture_birth_100ns"] == identity["fixture"]["birth"], "native lease evidence differs")
        ready = control.next()
        self.frequency = ready["qpc_frequency"]
        require(type(self.frequency) is int and self.frequency > 0, "invalid native QPC frequency")
        self.qpc = 0
        self.first_arm = None
        self.check(ready, "ready")
        self.point(observer.next(), "ready", None, observer=True)

    def check(self, row, event, trial=None):
        require(row["event"] == event and (row.get("trial") is None if trial is None else
                                           type(row.get("trial")) is int and row["trial"] == trial)
                and row["run_nonce"] == self.identity["runNonce"]
                and row["cursor_mode"] == MODE and row["trial_count"] == self.count
                and row["front_integrity"] == row["probe_integrity"] == 8192
                and row["qpc_frequency"] == self.frequency
                and type(row["qpc"]) is int and self.qpc < row["qpc"], "native trial role, scope or QPC order changed")
        for role in ("sink", "fixture"):
            for source, field in (("pid", "pid"), ("birth_100ns", "birth"), ("window", "hwnd"), ("thread", "thread")):
                actual = row[f"{role}_{source}"]
                require(type(actual) is int and actual == self.identity[role][field], "native process, window or thread changed")
        self.qpc = row["qpc"]

    def point(self, row, event, trial, *, observer=False):
        self.check(row, event, trial)
        require(all(type(row[key]) is int for key in ("x", "y")) and [row["x"], row["y"]] == broker.ORIGIN,
                "native cursor left the guarded origin")
        if observer:
            require(row["foreground_is_sink"] is True and row["inside_hidden"] is False,
                    "independent native observer lost the foreground or cursor origin")

    def trial(self, trial, duration):
        self.point(self.control.next(), "cursor-armed", trial)
        if trial == 1:
            self.first_arm = self.qpc
        self.point(self.observer.next(), "cursor-origin", trial, observer=True)
        callback = self.control.next()
        self.check(callback, "mouse_hook", trial)
        end = callback["qpc_end"]
        require(type(end) is int and self.qpc < end and callback["suppressed"] is True
                and type(callback["target_x"]) is int and -16 <= callback["target_x"] <= -1
                and callback["target_y"] == broker.ORIGIN[1]
                and callback["duration_ns"] == duration == (end - self.qpc) * 1_000_000_000 // self.frequency,
                "native QPC callback does not match the exact independently observed wire trial")
        self.qpc = end
        crossing = self.control.next()
        self.point(crossing, "cursor-crossing", trial)
        require(crossing["inside_hidden"] is False, "native probe entered the guarded output")
        self.point(self.observer.next(), "crossing", trial, observer=True)

    def close(self, p99):
        self.point(self.observer.next(), "done", None, observer=True)
        self.observer_done = self.qpc
        summary = self.control.next()
        self.check(summary, "cursor-repeat-summary")
        self.control_summary = self.qpc
        require(summary["cursor_only"] is True and summary["count"] == self.count
                and summary["hook_p99_ns"] == p99, "independent native callback percentile changed")
        self.check(self.control.next(), "done")
        self.control_done = self.qpc
        final = self.control.next()
        require(final["event"] == "production-cleanup" and final["data"] == RESTORED, "native lease teardown is unverified")
        self.control.complete()
        self.observer.complete()


def recorders(stream, role, identity):
    def endpoint(row, event):
        sink, fixture = identity["sink"], identity["fixture"]
        require(row["event"] == event and row["run_nonce"] == identity["runNonce"]
                and row["sink_pid"] == sink["pid"] and row["sink_birth_100ns"] == sink["birth"]
                and int(row["sink_window" if role == "events" else "window"], 16) == sink["hwnd"]
                and type(row["qpc"]) is int and row["qpc"] > 0, "native foreground recorder endpoint changed")
        if role == "events":
            require(row["fixture_pid"] == fixture["pid"] and row["fixture_birth_100ns"] == fixture["birth"]
                    and row["sink_foreground"] is True and row["fixture_foreground"] is False,
                    "native foreground recorder did not retain the exact sink")
        return row["qpc"]

    start = endpoint(stream.next(), "ready")
    while (row := stream.next())["event"] != "done":
        if role == "events":
            require(row["event"] in {"cursor", "window_create", "window_destroy", "window_show",
                                     "window_hide", "window_move"}, "native foreground changed or recorder emitted unexpected event")
        else:
            require(False, "unexpected sink input during the fixed cursor-only experiment")
    end = endpoint(row, "done")
    require(end > start, "native foreground recorder clock moved backward")
    stream.complete()
    return start, end


def verify(joined, journal, context, identity, meta, host, *, count=COUNT):
    require(set(meta) == STREAMS and identity["trials"] == count, "unexpected full native stream manifest")
    for name, details in meta.items():
        require(type(details) is dict and set(details) == {"bytes", "records", "sha256"}
                and type(details["bytes"]) is int and 0 <= details["bytes"] <= MAX_STREAM
                and pilot.valid_hash(details["sha256"])
                and (details["records"] is None if name in STDERR else
                     type(details["records"]) is int and 0 < details["records"] <= MAX_RECORDS),
                "unbounded or unexpected native stream metadata")
    with ExitStack() as stack:
        streams = {name: stack.enter_context(Lines(joined / name, meta[name])) for name in STREAMS}
        wire = WireAudit(stack.enter_context(Lines(journal)), streams["loopback-wire.jsonl"], context, identity)
        native = NativeAudit(streams["control.jsonl"], streams["observer.jsonl"], identity, count)
        durations = []
        for trial in range(1, count + 1):
            duration = wire.trial(trial)
            native.trial(trial, duration)
            durations.append(duration)
        p99 = sorted(durations)[(count * 99 + 99) // 100 - 1]
        require(p99 < 1_000_000 and host["callbackP99Ns"] == p99, "the guarded p99 exceeds the one millisecond gate or host disagrees")
        wire.close(count)
        require(wire.previous == host["journalSignature"], "full host evidence terminator changed")
        native.close(p99)
        events_start, events_end = recorders(streams["events.jsonl"], "events", identity)
        sink_start, sink_end = recorders(streams["sink.jsonl"], "sink", identity)
        require(events_start < native.first_arm and sink_start < native.first_arm
                and native.observer_done < events_end < native.control_summary
                and native.control_done < sink_end, "independent foreground and sink clocks did not cover all full trials")
        for name in STDERR:
            streams[name].discard_bytes()
    return p99
