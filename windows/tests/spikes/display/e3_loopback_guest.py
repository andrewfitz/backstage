"""Guest side of the fixed E3 cursor batch, staged only with the owned trial.

The protected caller owns the listener and native controller. It supplies a
fresh shared key, exact live identity, and controller methods `arm(trial)`,
`sample(trial)`, `finish()` and `abort()`. The first two return verified
native observations; sample includes the owned, disarmed reset in baseline.
Finish joins every child and restores the lease before returning its proof.
"""

import hashlib
import hmac
import json
import re
import socket
import struct
import time
from uuid import UUID


VERSION = "e3-cursor-batch-1"
MAX_FRAME = 65_536
GRANT_NS = 2_000_000_000
IDLE_NS = 30_000_000_000
ORIGIN = [0, 32]
DELTA = [-8, 0]
BOUNDS = {"x": -1920, "y": -1016, "width": 1920, "height": 1080}
VECTOR = [
    {"type": "rel", "data": {"axis": "x", "value": -8}},
    {"type": "rel", "data": {"axis": "y", "value": 0}},
]


class ProtocolError(ValueError):
    """The single live E3 exchange stopped without a successful close."""


def require(condition, message):
    if not condition:
        raise ProtocolError(message)


def canonical(value):
    try:
        return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True,
                          allow_nan=False).encode("ascii")
    except (ValueError, TypeError, RecursionError) as error:
        raise ProtocolError("Invalid E3 JSON value") from error


def same(left, right):
    return canonical(left) == canonical(right)


def is_hex(value, digits):
    return type(value) is str and re.fullmatch(f"[0-9a-f]{{{digits}}}", value) is not None


def positive(value, bits=64):
    return type(value) is int and 0 < value < 1 << bits


def fields(value, expected, message):
    require(type(value) is dict and value.keys() == expected, message)


def validate_identity(identity):
    fields(identity, {"guestUuid", "runNonce", "leaseNonce", "phase", "origin", "bounds",
                      "sink", "fixture", "trials"}, "Invalid pinned E3 identity fields")
    uuid = identity["guestUuid"]
    try:
        require(type(uuid) is str and str(UUID(uuid)) == uuid and UUID(uuid).int != 0,
                "Noncanonical or nil guest UUID")
    except (ValueError, AttributeError) as error:
        raise ProtocolError("Invalid pinned guest UUID") from error
    require(is_hex(identity["runNonce"], 32) and is_hex(identity["leaseNonce"], 32),
            "Invalid pinned run or lease nonce")
    require(same(identity["origin"], ORIGIN) and same(identity["bounds"], BOUNDS),
            "Unexpected pinned cursor geometry")
    phase, count = identity["phase"], identity["trials"]
    require(type(count) is int and (phase == "baseline" and 1 <= count <= 3
                                   or phase == "guarded-smoke" and 2 <= count <= 3
                                   or phase == "guarded" and count == 10_000),
            "Unexpected pinned phase or trial count")
    for name in ("sink", "fixture"):
        process = identity[name]
        fields(process, {"pid", "birth", "hwnd", "thread"}, "Invalid owned process fields")
        require(positive(process["pid"], 32) and positive(process["thread"], 32)
                and positive(process["birth"]) and positive(process["hwnd"]),
                "Invalid owned process identity")
    require(identity["sink"]["pid"] != identity["fixture"]["pid"]
            and identity["sink"]["hwnd"] != identity["fixture"]["hwnd"],
            "The owned sink and challenger must be distinct")


def bind_loopback(port=0):
    """Create one IPv4 loopback listener. The protected launcher supplies the port."""
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
            listener.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        listener.bind(("127.0.0.1", port))
        listener.listen(1)
        return listener
    except BaseException:
        listener.close()
        raise


def remaining(deadline):
    seconds = (deadline - time.monotonic_ns()) / 1_000_000_000
    require(seconds > 0, "E3 frame deadline expired")
    return seconds


def exact(connection, size, deadline):
    data = bytearray()
    while len(data) < size:
        connection.settimeout(remaining(deadline))
        chunk = connection.recv(size - len(data))
        require(chunk, "E3 host disconnected mid-exchange")
        data.extend(chunk)
    return bytes(data)


def signed(key, kind, body):
    frame = dict(body, version=VERSION, kind=kind)
    frame["signature"] = hmac.new(key, b"frame\0" + canonical(frame), hashlib.sha256).hexdigest()
    return frame


def send(connection, key, kind, body, deadline, audit):
    frame = signed(key, kind, body)
    encoded = canonical(frame)
    require(len(encoded) <= MAX_FRAME, "Overlong E3 guest frame")
    connection.settimeout(remaining(deadline))
    connection.sendall(struct.pack(">I", len(encoded)) + encoded)
    if audit is not None:
        audit("guest", frame)
    return frame["signature"]


def receive(connection, key, kind, deadline, audit):
    size, = struct.unpack(">I", exact(connection, 4, deadline))
    require(0 < size <= MAX_FRAME, "Invalid E3 frame length")
    encoded = exact(connection, size, deadline)
    try:
        frame = json.loads(encoded)
    except (ValueError, RecursionError) as error:
        raise ProtocolError("Invalid E3 frame JSON") from error
    require(type(frame) is dict and canonical(frame) == encoded, "Noncanonical E3 frame")
    require(frame.get("version") == VERSION and frame.get("kind") == kind,
            f"Expected E3 {kind} frame")
    signature = frame.pop("signature", None)
    require(is_hex(signature, 64), "Invalid E3 frame signature")
    expected = hmac.new(key, b"frame\0" + canonical(frame), hashlib.sha256).hexdigest()
    require(hmac.compare_digest(signature, expected), "Invalid E3 frame signature")
    if audit is not None:
        audit("host", dict(frame, signature=signature))
    frame.pop("kind")
    frame.pop("version")
    return frame, signature


def validate_arm(arm, identity, trial):
    fields(arm, {"trial", "callbackArmed", "foregroundSink", "position", "leaseVerified"},
           "Unexpected native arm observation")
    require(type(arm["trial"]) is int and arm["trial"] == trial
            and arm["callbackArmed"] is (identity["phase"] != "baseline")
            and arm["leaseVerified"] is True and same(arm["foregroundSink"], identity["sink"])
            and same(arm["position"], ORIGIN), "Native arm did not preserve the pinned scope")


def validate_sample(sample, identity):
    fields(sample, {"position", "insideLeasedOutput", "stableSink", "leaseVerified",
                    "callbackCount", "durationNs", "resetPosition"}, "Unexpected native cursor sample")
    require(sample["leaseVerified"] is True and same(sample["stableSink"], identity["sink"]),
            "Native sample did not preserve the pinned scope")
    require(type(sample["callbackCount"]) is int, "Invalid native callback count")
    if identity["phase"] != "baseline":
        require(same(sample["position"], ORIGIN) and sample["insideLeasedOutput"] is False
                and sample["callbackCount"] == 1 and positive(sample["durationNs"])
                and sample["resetPosition"] is None,
                "Expected one guarded callback at the unchanged origin")
    else:
        position = sample["position"]
        require(type(position) is list and len(position) == 2 and all(type(n) is int for n in position)
                and -16 <= position[0] <= -1 and position[1] == ORIGIN[1]
                and sample["insideLeasedOutput"] is True and sample["callbackCount"] == 0
                and sample["durationNs"] is None and same(sample["resetPosition"], ORIGIN),
                "Expected the disarmed crossing and exact owned reset")


def serve(listener, key, identity, native, *, host_route=None, audit=None, receipt_witness=None,
          hard_deadline_ns=None):
    """Serve one fixed transcript. Any error revokes this run with no reconnect."""
    hold_until = None
    cleaned = False

    def idle_deadline():
        deadline = time.monotonic_ns() + IDLE_NS
        return min(deadline, hard_deadline_ns) if hard_deadline_ns is not None else deadline

    try:
        require(type(key) is bytes and len(key) == 32, "Invalid per-run E3 key")
        validate_identity(identity)
        # Freeze the pins so a mutable caller object cannot change them mid-trial.
        identity = json.loads(canonical(identity))
        require(listener.family == socket.AF_INET and listener.getsockname()[0] == "127.0.0.1",
                "E3 requires an exact IPv4 loopback listener")
        listener.settimeout(remaining(idle_deadline()))
        connection, peer = listener.accept()
        with connection:
            require(peer[0] == "127.0.0.1", "E3 peer is not loopback")
            connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            hello, _ = receive(connection, key, "begin", idle_deadline(), audit)
            fields(hello, {"identity", "sessionNonce"}, "Unexpected E3 begin fields")
            require(same(hello["identity"], identity) and is_hex(hello["sessionNonce"], 32),
                    "E3 begin did not identify the exact live run")
            send(connection, key, "hello", hello, idle_deadline(), audit)
            session = {"sessionNonce": hello["sessionNonce"], "runNonce": identity["runNonce"],
                       "leaseNonce": identity["leaseNonce"], "phase": identity["phase"]}
            challenges = set()
            route = host_route
            last_host_motion = 0
            for trial in range(1, identity["trials"] + 1):
                offer, _ = receive(connection, key, "offer", idle_deadline(), audit)
                challenge = offer.get("challenge")
                scope = dict(session, trial=trial, challenge=challenge, delta=DELTA)
                require(is_hex(challenge, 32) and challenge not in challenges and same(offer, scope),
                        "E3 offer did not identify the next fixed trial")
                require(hard_deadline_ns is None or time.monotonic_ns() + GRANT_NS < hard_deadline_ns,
                        "No bounded E3 grant fits before the batch cutoff")
                challenges.add(challenge)
                arm = native.arm(trial)
                validate_arm(arm, identity, trial)
                issued = time.monotonic_ns()
                require(hard_deadline_ns is None or issued + GRANT_NS < hard_deadline_ns,
                        "Native arm did not finish before the batch cutoff")
                hold_until = issued + GRANT_NS
                armed_signature = send(connection, key, "armed",
                                       dict(scope, guestIssuedNs=issued, guestExpiresNs=hold_until, arm=arm),
                                       hold_until, audit)
                receipt, receipt_signature = receive(connection, key, "receipt", hold_until, audit)
                fields(receipt, {*scope, "armedSignature", "hostSignature", "vector", "qmpReply",
                                 "hostMotionNs", "qemuName", "launcherPid"}, "Unexpected E3 receipt fields")
                motion = receipt["hostMotionNs"]
                receipt_route = (receipt["qemuName"], receipt["launcherPid"])
                require(same({name: receipt[name] for name in scope}, scope)
                        and receipt["armedSignature"] == armed_signature
                        and is_hex(receipt["hostSignature"], 64)
                        and same(receipt["vector"], VECTOR) and same(receipt["qmpReply"], {})
                        and type(motion) is list and len(motion) == 2 and all(positive(t) for t in motion)
                        and last_host_motion < motion[0] < motion[1] and positive(receipt["launcherPid"], 32)
                        and type(receipt["qemuName"]) is str and 0 < len(receipt["qemuName"]) <= 256
                        and receipt["qemuName"].isascii() and receipt["qemuName"].isprintable()
                        and (route is None or receipt_route == route),
                        "Receipt did not attest the exact armed relative step")
                route = receipt_route
                last_host_motion = motion[1]
                remaining(hold_until)
                if receipt_witness is not None:
                    receipt_witness(scope, {
                        "signature": armed_signature, "guestIssuedNs": issued, "guestExpiresNs": hold_until,
                    }, receipt, receipt_signature)
                    remaining(hold_until)
                sample = native.sample(trial)
                validate_sample(sample, identity)
                send(connection, key, "sample",
                     dict(scope, **sample, receiptSignature=receipt_signature,
                          hostSignature=receipt["hostSignature"]),
                     idle_deadline(), audit)
                hold_until = None
            finish, _ = receive(connection, key, "finish", idle_deadline(), audit)
            remaining(idle_deadline())
            require(same(finish, hello), "E3 finish did not match the established run")
            proof = native.finish()
            expected = {"leaseRestored": True, "allChildrenJoined": True, "trials": identity["trials"]}
            require(same(proof, expected), "Native E3 cleanup is unproven")
            cleaned = True
            send(connection, key, "closed", dict(hello, **proof), time.monotonic_ns() + IDLE_NS, audit)
    finally:
        listener.close()
        if not cleaned:
            if hold_until is not None:
                # A partially written grant may still have reached the host.
                delay = max(0, hold_until - time.monotonic_ns()) / 1_000_000_000
                if delay:
                    time.sleep(delay)
            native.abort()
