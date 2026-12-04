import copy
import hashlib
import hmac
import json
from queue import Queue
import socket
import struct
import threading
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import e3_loopback_guest as guest


KEY = b"k" * 32
IDENTITY = {
    "guestUuid": "e9efd01d-ee97-446b-8dc6-1012c460cc6d",
    "runNonce": "a" * 32,
    "leaseNonce": "b" * 32,
    "phase": "baseline",
    "origin": [0, 32],
    "bounds": {"x": -1920, "y": -1016, "width": 1920, "height": 1080},
    "sink": {"pid": 5, "birth": 132452514240010112, "hwnd": 7, "thread": 8},
    "fixture": {"pid": 9, "birth": 132452514240010113, "hwnd": 10, "thread": 11},
    "trials": 2,
}


def encode(body):
    return json.dumps(body, sort_keys=True, separators=(",", ":")).encode("ascii")


def signature(body):
    return hmac.new(KEY, b"frame\0" + encode(body), hashlib.sha256).hexdigest()


def frame(kind, body, *, authenticate=True):
    message = {"version": "e3-cursor-batch-1", "kind": kind, **body}
    message["signature"] = signature(message) if authenticate else "0" * 64
    encoded = encode(message)
    return struct.pack(">I", len(encoded)) + encoded


def receive(sock, kind):
    def read_exact(size, part):
        data = bytearray()
        while len(data) < size:
            chunk = sock.recv(size - len(data))
            if not chunk:
                raise AssertionError(
                    f"Truncated E3 mock {kind} response {part}: got {len(data)} of {size} bytes"
                )
            data.extend(chunk)
        return data

    length, = struct.unpack(">I", read_exact(4, "header"))
    message = json.loads(read_exact(length, "body"))
    assert message["kind"] == kind and message["version"] == "e3-cursor-batch-1"
    unsigned = dict(message)
    assert unsigned.pop("signature") == signature(unsigned)
    return message


class Native:
    def __init__(self):
        self.calls = []
        self.abort_time = None

    def arm(self, trial):
        self.calls.append(("arm", trial))
        return {"trial": trial, "callbackArmed": False, "foregroundSink": IDENTITY["sink"],
                "position": [0, 32], "leaseVerified": True}

    def sample(self, trial):
        self.calls.append(("sample", trial))
        return {"position": [-8, 32], "insideLeasedOutput": True, "stableSink": IDENTITY["sink"],
                "leaseVerified": True, "callbackCount": 0, "durationNs": None, "resetPosition": [0, 32]}

    def finish(self):
        self.calls.append(("finish", None))
        return {"leaseRestored": True, "allChildrenJoined": True, "trials": 2}

    def abort(self):
        self.calls.append(("abort", None))
        self.abort_time = time.monotonic_ns()


class LoopbackTests(unittest.TestCase):
    def start_trial(self, native=None, receipt_witness=None, hard_deadline_ns=None):
        native = native or Native()
        listener = guest.bind_loopback()
        self.addCleanup(listener.close)
        endpoint = listener.getsockname()
        outcome = Queue()

        def run():
            try:
                guest.serve(listener, KEY, IDENTITY, native, receipt_witness=receipt_witness,
                            hard_deadline_ns=hard_deadline_ns)
            except Exception as error:
                outcome.put(error)
            else:
                outcome.put(None)

        server = threading.Thread(target=run)
        server.start()
        self.addCleanup(server.join, 4)
        sock = socket.create_connection(endpoint, timeout=3)
        self.addCleanup(sock.close)
        self.assertEqual(endpoint[0], "127.0.0.1")
        return sock, native, outcome

    def begin(self, sock):
        hello = {"identity": IDENTITY, "sessionNonce": "c" * 32}
        payload = frame("begin", hello)
        for start, end in ((0, 1), (1, 4), (4, 30), (30, len(payload))):
            sock.sendall(payload[start:end])
        self.assertEqual(receive(sock, "hello")["identity"], IDENTITY)
        return hello

    def offer(self, sock, trial):
        scope = {"sessionNonce": "c" * 32, "runNonce": "a" * 32, "leaseNonce": "b" * 32,
                 "phase": "baseline", "trial": trial, "challenge": f"{trial:032x}", "delta": [-8, 0]}
        sock.sendall(frame("offer", scope))
        return scope, receive(sock, "armed")

    def receipt(self, scope, armed, **overrides):
        return {**scope, "armedSignature": armed["signature"], "hostSignature": "e" * 64,
                "vector": [{"type": "rel", "data": {"axis": "x", "value": -8}},
                           {"type": "rel", "data": {"axis": "y", "value": 0}}],
                "qmpReply": {}, "hostMotionNs": [100 * scope["trial"], 100 * scope["trial"] + 1],
                "qemuName": "owned-vm", "launcherPid": 773, **overrides}

    def test_complete_baseline_over_one_socket(self):
        witnessed = []
        sock, native, outcome = self.start_trial(receipt_witness=lambda *values: witnessed.append(values))
        hello = self.begin(sock)
        for trial in (1, 2):
            scope, armed = self.offer(sock, trial)
            self.assertEqual(armed["guestExpiresNs"] - armed["guestIssuedNs"], 2_000_000_000)
            self.assertEqual(armed["arm"]["trial"], trial)
            receipt = self.receipt(scope, armed)
            payload = frame("receipt", receipt)
            sock.sendall(payload)
            sample = receive(sock, "sample")
            self.assertEqual(sample["receiptSignature"], json.loads(payload[4:])["signature"])
            self.assertEqual(witnessed[-1], (scope, {
                "signature": armed["signature"], "guestIssuedNs": armed["guestIssuedNs"],
                "guestExpiresNs": armed["guestExpiresNs"],
            }, receipt, sample["receiptSignature"]))
            self.assertEqual(sample["hostSignature"], receipt["hostSignature"])
            self.assertEqual(sample["resetPosition"], [0, 32])
        sock.sendall(frame("finish", hello))
        closed = receive(sock, "closed")
        self.assertTrue(closed["leaseRestored"] and closed["allChildrenJoined"])
        self.assertEqual(closed["trials"], 2)
        self.assertIsNone(outcome.get(timeout=3))
        self.assertEqual(native.calls, [("arm", 1), ("sample", 1), ("arm", 2), ("sample", 2),
                                        ("finish", None)])

    def test_invalid_auth_and_oversized_length_cannot_arm(self):
        for payload in (frame("begin", {"identity": IDENTITY, "sessionNonce": "c" * 32},
                              authenticate=False), struct.pack(">I", 65537)):
            with self.subTest(payload=payload[:4]):
                sock, native, outcome = self.start_trial()
                sock.sendall(payload)
                self.assertIsInstance(outcome.get(timeout=3), guest.ProtocolError)
                self.assertEqual(native.calls, [("abort", None)])
                self.assertEqual(sock.recv(1), b"")

    def test_wrong_receipt_waits_out_possible_grant_then_aborts(self):
        with patch.object(guest, "GRANT_NS", 300_000_000):
            sock, native, outcome = self.start_trial(
                receipt_witness=lambda *_: self.fail("Invalid receipt cannot reach RawInput binding"))
            self.begin(sock)
            scope, armed = self.offer(sock, 1)
            wrong = self.receipt(scope, armed, armedSignature="1" * 64)
            sock.sendall(frame("receipt", wrong))
            self.assertIsInstance(outcome.get(timeout=3), guest.ProtocolError)
            self.assertGreaterEqual(native.abort_time, armed["guestExpiresNs"])
            self.assertEqual(native.calls, [("arm", 1), ("abort", None)])

    def test_partial_receipt_disconnect_never_reopens(self):
        with patch.object(guest, "GRANT_NS", 300_000_000):
            sock, native, outcome = self.start_trial()
            self.begin(sock)
            scope, armed = self.offer(sock, 1)
            sock.sendall(frame("receipt", self.receipt(scope, armed))[:11])
            endpoint = sock.getpeername()
            sock.shutdown(socket.SHUT_WR)
            self.assertIsInstance(outcome.get(timeout=3), guest.ProtocolError)
            self.assertEqual(native.calls, [("arm", 1), ("abort", None)])
            self.assertGreaterEqual(native.abort_time, armed["guestExpiresNs"])
            with self.assertRaises(OSError):
                socket.create_connection(endpoint, timeout=1)

    def test_guarded_requires_exactly_the_single_callback_and_unchanged_origin(self):
        identity = copy.deepcopy(IDENTITY)
        identity.update(phase="guarded", trials=10000)
        guest.validate_identity(identity)
        guarded = {"position": [0, 32], "insideLeasedOutput": False, "stableSink": identity["sink"],
                   "leaseVerified": True, "callbackCount": 1, "durationNs": 718, "resetPosition": None}
        guest.validate_sample(guarded, identity)
        with self.assertRaises(guest.ProtocolError):
            guest.validate_sample(dict(guarded, callbackCount=True), identity)
        with self.assertRaises(guest.ProtocolError):
            guest.validate_sample(dict(guarded, resetPosition=[0, 32]), identity)
        with self.assertRaises(guest.ProtocolError):
            guest.validate_identity(dict(identity, trials=3))
        guest.validate_identity(dict(identity, phase="guarded-smoke", trials=3))
        with self.assertRaises(guest.ProtocolError):
            guest.validate_identity(dict(identity, phase="guarded-smoke", trials=10000))

    def test_cutoff_nearer_than_a_complete_grant_refuses_to_arm(self):
        sock, native, outcome = self.start_trial(hard_deadline_ns=time.monotonic_ns() + 1_500_000_000)
        self.begin(sock)
        scope = {"sessionNonce": "c" * 32, "runNonce": "a" * 32, "leaseNonce": "b" * 32,
                 "phase": "baseline", "trial": 1, "challenge": "d" * 32, "delta": [-8, 0]}
        sock.sendall(frame("offer", scope))
        error = outcome.get(timeout=3)
        self.assertIsInstance(error, guest.ProtocolError)
        self.assertIn("grant fits before the batch cutoff", str(error))
        self.assertEqual(native.calls, [("abort", None)])

    def test_full_guarded_transcript_uses_one_session_for_exactly_10000_mock_trials(self):
        identity = dict(IDENTITY, phase="guarded", trials=10000)
        session = {"identity": identity, "sessionNonce": "c" * 32}

        class Guard:
            seen = 0
            aborted = False

            def arm(self, trial):
                assert trial == self.seen + 1
                return {"trial": trial, "callbackArmed": True, "foregroundSink": identity["sink"],
                        "position": [0, 32], "leaseVerified": True}

            def sample(self, trial):
                assert trial == self.seen + 1
                self.seen = trial
                return {"position": [0, 32], "insideLeasedOutput": False, "stableSink": identity["sink"],
                        "leaseVerified": True, "callbackCount": 1, "durationNs": 9, "resetPosition": None}

            def finish(self):
                return {"leaseRestored": True, "allChildrenJoined": True, "trials": self.seen}

            def abort(self):
                self.aborted = True

        native = Guard()
        listener = guest.bind_loopback()
        self.addCleanup(listener.close)
        endpoint = listener.getsockname()
        outcome = Queue()
        frames = 0

        def audit(_direction, _message):
            nonlocal frames
            frames += 1

        # Transcript length is a protocol assertion. Advance the guest clock with
        # frame progress so the batch deadline does not depend on runner load.
        def transcript_time_ns():
            return (frames + 1) * 100_000

        def run():
            try:
                clock = SimpleNamespace(monotonic_ns=transcript_time_ns, sleep=time.sleep)
                with patch.object(guest, "time", clock):
                    guest.serve(listener, KEY, identity, native, audit=audit,
                                hard_deadline_ns=transcript_time_ns() + 45_000_000_000)
            except Exception as error:
                outcome.put(error)
            else:
                outcome.put(None)

        server = threading.Thread(target=run)
        server.start()
        self.addCleanup(server.join, 4)
        with socket.create_connection(endpoint, timeout=3) as sock:
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            sock.sendall(frame("begin", session))
            self.assertEqual(receive(sock, "hello")["identity"], identity)
            for trial in range(1, 10001):
                scope = {"sessionNonce": session["sessionNonce"], "runNonce": identity["runNonce"],
                         "leaseNonce": identity["leaseNonce"], "phase": "guarded", "trial": trial,
                         "challenge": f"{trial:032x}", "delta": [-8, 0]}
                sock.sendall(frame("offer", scope))
                armed = receive(sock, "armed")
                sock.sendall(frame("receipt", self.receipt(scope, armed)))
                self.assertEqual(receive(sock, "sample")["trial"], trial)
            sock.sendall(frame("finish", session))
            self.assertEqual(receive(sock, "closed")["trials"], 10000)
        self.assertIsNone(outcome.get(timeout=3))
        self.assertEqual(frames, 40004)
        self.assertEqual(native.seen, 10000)
        self.assertFalse(native.aborted)


if __name__ == "__main__":
    unittest.main()
