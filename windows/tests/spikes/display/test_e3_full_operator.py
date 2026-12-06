"""Portable full-size and replay tests with no real SSH, QMP or guest."""

from contextlib import ExitStack
import hashlib
from pathlib import Path
import re
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import e3_full_evidence as evidence
import e3_full_operator as op
import e3_hardware_batch_host as broker
import e3_host_operator as pilot


class FullTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.root.chmod(0o700)
        self.scope = SimpleNamespace(route=SimpleNamespace(name="backstage-e3-123456789abc"), pid=123)
        self.identity = {
            "guestUuid": "12345678-1234-4234-9234-123456789012", "runNonce": "d" * 32,
            "leaseNonce": "e" * 32, "phase": "guarded", "origin": broker.ORIGIN,
            "bounds": broker.SLOT, "trials": evidence.COUNT,
            "sink": {"pid": 10, "birth": 20, "hwnd": 30, "thread": 40},
            "fixture": {"pid": 11, "birth": 21, "hwnd": 31, "thread": 41},
        }
        self.context = SimpleNamespace(scope=self.scope, host=b"h" * 32, shared=b"s" * 32)

    def packet_fixture(self):
        count = evidence.COUNT
        native = {"run_nonce": self.identity["runNonce"], "cursor_mode": "guarded", "trial_count": count,
                  "front_integrity": 8192, "probe_integrity": 8192, "qpc_frequency": 10_000_000}
        for role in ("sink", "fixture"):
            item = self.identity[role]
            native.update({f"{role}_pid": item["pid"], f"{role}_birth_100ns": item["birth"],
                           f"{role}_window": item["hwnd"], f"{role}_thread": item["thread"]})
        window = {"x": 0, "y": 32}
        observed = dict(window, foreground_is_sink=True, inside_hidden=False)
        session = {"identity": self.identity, "sessionNonce": "f" * 32}
        previous = "0" * 64
        stats = {}
        with ExitStack() as tracker:
            files = {}
            for role in evidence.STREAMS | {"host-journal.jsonl"}:
                path = self.root / role
                files[role] = tracker.enter_context(path.open("xb"))
                path.chmod(0o600)
                stats[role] = {"records": 0, "bytes": 0, "digest": hashlib.sha256()}

            def row(role, data):
                raw = pilot.canonical(data) + b"\n"
                files[role].write(raw)
                info = stats[role]
                info["records"] += 1
                info["bytes"] += len(raw)
                info["digest"].update(raw)

            def frame(direction, kind, data, journal_kind=None):
                nonlocal previous
                payload = broker.signed(self.context.shared, kind, data)
                row("loopback-wire.jsonl", {"direction": direction, "frame": payload})
                if journal_kind is not None:
                    item = {"kind": journal_kind, "previous": previous, "payload": payload}
                    previous = broker.tag(self.context.host, b"host-journal", item)
                    row("host-journal.jsonl", dict(item, hostJournalSignature=previous))
                return payload["signature"]

            def observation(role, event, qpc, **data):
                row(role + ".jsonl", dict(native, event=event, qpc=qpc, **data))

            control, observer = "control.jsonl", "observer.jsonl"
            row(control, {"event": "diagnostic-edge-placement", "data": {
                "sharedEdgePixels": 64, "persisted": False, "primaryBounds": evidence.PRIMARY_BOUNDS,
                "slotBounds": broker.SLOT, "savedBefore": {"paths": []}, "savedAfter": {"paths": []},
                "activeBefore": {"paths": []}, "activeAfter": {"paths": [1]}}})
            row(control, {"event": "slot-ready", "run_nonce": self.identity["runNonce"], "bounds": broker.SLOT,
                          "fixture_pid": 11, "fixture_birth_100ns": 21})
            observation("control", "ready", 10)
            observation("observer", "ready", 20, **observed)
            frame("host", "begin", session)
            frame("guest", "hello", session, "hello")
            for trial in range(1, count + 1):
                packet = {"sessionNonce": session["sessionNonce"], "runNonce": self.identity["runNonce"],
                          "leaseNonce": self.identity["leaseNonce"], "phase": "guarded", "trial": trial,
                          "challenge": f"{trial:032x}", "delta": broker.DELTA}
                base = trial * 100
                frame("host", "offer", packet)
                arm = frame("guest", "armed", dict(packet, guestIssuedNs=base,
                            guestExpiresNs=base + broker.TICKET_TTL_NS,
                            arm={"trial": trial, "callbackArmed": True, "position": broker.ORIGIN,
                                 "foregroundSink": self.identity["sink"], "leaseVerified": True}), "claim")
                receipt = dict(packet, armedSignature=arm, vector=broker.VECTOR, qmpReply={},
                               qemuName=self.scope.route.name, launcherPid=self.scope.pid,
                               hostMotionNs=[base + 2, base + 3])
                receipt["hostSignature"] = broker.tag(self.context.host, b"host-receipt", receipt)
                signature = frame("host", "receipt", receipt, "receipt")
                frame("guest", "sample", dict(packet, receiptSignature=signature,
                      hostSignature=receipt["hostSignature"], position=broker.ORIGIN,
                      insideLeasedOutput=False, stableSink=self.identity["sink"], leaseVerified=True,
                      callbackCount=1, durationNs=100, resetPosition=None), "sample")
                observation("control", "cursor-armed", base + 1, trial=trial, **window)
                observation("observer", "cursor-origin", base + 2, trial=trial, **observed)
                observation("control", "mouse_hook", base + 3, qpc_end=base + 4,
                            suppressed=True, target_x=-1, target_y=32, duration_ns=100, trial=trial)
                observation("control", "cursor-crossing", base + 5, trial=trial, inside_hidden=False, **window)
                observation("observer", "crossing", base + 6, trial=trial, **observed)
            base = count * 100 + 100
            observation("observer", "done", base + 1, **observed)
            observation("control", "cursor-repeat-summary", base + 3, cursor_only=True, count=count, hook_p99_ns=100)
            observation("control", "done", base + 4)
            row(control, {"event": "production-cleanup", "data": evidence.RESTORED})
            endpoint = {"run_nonce": self.identity["runNonce"], "sink_pid": 10, "sink_birth_100ns": 20}
            events = dict(endpoint, sink_window="1e", fixture_pid=11, fixture_birth_100ns=21,
                          sink_foreground=True, fixture_foreground=False)
            for name, common, end in (("events.jsonl", events, base + 2),
                                      ("sink.jsonl", dict(endpoint, window="1e"), base + 5)):
                row(name, dict(common, event="ready", qpc=5))
                row(name, dict(common, event="done", qpc=end))
            frame("host", "finish", session)
            frame("guest", "closed", dict(session, trials=count, leaseRestored=True, allChildrenJoined=True), "closed")
        meta = {name: {"sha256": row["digest"].hexdigest(), "bytes": row["bytes"],
                       "records": None if name in evidence.STDERR else row["records"]}
                for name, row in stats.items() if name in evidence.STREAMS}
        return meta, {"callbackP99Ns": 100, "journalSignature": previous}

    def test_full_ten_thousand_streams_and_no_truncation(self):
        meta, host = self.packet_fixture()
        journal = self.root / "host-journal.jsonl"
        self.assertEqual(evidence.verify(self.root, journal, self.context, self.identity, meta, host), 100)
        with journal.open("ab") as stream:
            stream.write(b"x")
        with self.assertRaisesRegex(ValueError, "extra or changed"):
            evidence.verify(self.root, journal, self.context, self.identity, meta, host)

    def pilot_admission(self, stage, baseline, get_pilot):
        paths = {key: "d" * 64 for key in op.PROTECTED_MEMBERS}
        before = dict(self.identity, trials=1, phase="baseline")
        stack = ExitStack()
        for item in (
            patch.object(op, "pilot_lineage", return_value=(self.root, {"runs": {}, "artifacts": stage["artifacts"]})),
            patch.object(pilot, "prove_stage", return_value=SimpleNamespace(uuid=before["guestUuid"])),
            patch.object(op, "bytes_from_archive", return_value=paths),
            patch.object(pilot, "current_file"), patch.object(pilot, "staged_phase", side_effect=get_pilot),
            patch.object(pilot, "read_host_seal", return_value=baseline),
            patch.object(pilot, "accept_host", return_value=({"profile": "baseline-1", "identity": before},
                                                           {"journalSignature": "4" * 64})),
        ):
            stack.enter_context(item)
        return stack

    def baseline_proof(self, **changes):
        return dict({
            "profile": "baseline-1", "runNonce": self.identity["runNonce"], "leaseNonce": self.identity["leaseNonce"],
            "hostJournalSignature": "4" * 64, "guestResultSha256": "5" * 64, "guestTranscriptSha256": "6" * 64,
            "installerResultSha256": "7" * 64, "installerRunId": "8" * 32, "windowsBuild": "26100.9974",
            "fullE3Qualified": False, "baselineRawInputSha256": "9" * 64,
        }, **changes)

    def test_pilot_receipt_from_another_servicing_build_cannot_admit_full_run(self):
        stage = {"pilotStageSha256": "b" * 64, "windowsBuild": "26100.9974",
                 "pilotVerified": {profile: "c" * 64 for profile in pilot.PROFILES},
                 "artifacts": {"archive": {"path": "/unused/archive"}}}
        calls = []

        def get_pilot(_path, _pin, name):
            calls.append(name)
            return SimpleNamespace(directory=self.root, shared=b"1" * 32, host=b"2" * 32, phase="baseline")

        with self.pilot_admission(stage, self.baseline_proof(windowsBuild="26100.9711"), get_pilot):
            with self.assertRaisesRegex(ValueError, "pilot did not independently verify"):
                op.prove_full(stage)
        self.assertEqual(calls, ["baseline-1"])

    def test_missing_smoke_cannot_prepare_full_phase(self):
        stage = {"pilotStageSha256": "b" * 64, "windowsBuild": "26100.9974",
                 "pilotVerified": {profile: "c" * 64 for profile in pilot.PROFILES},
                 "artifacts": {"archive": {"path": "/unused/archive"}}}
        paths = {key: "d" * 64 for key in op.PROTECTED_MEMBERS}
        calls = []

        def get_pilot(_path, _pin, name):
            calls.append(name)
            if name == "guarded-smoke-2":
                raise FileNotFoundError("no verified guarded smoke")
            return SimpleNamespace(directory=self.root, shared=b"1" * 32, host=b"2" * 32, phase="baseline")

        before = dict(self.identity, trials=1, phase="baseline")
        baseline = {
            "profile": "baseline-1", "runNonce": before["runNonce"], "leaseNonce": before["leaseNonce"],
            "hostJournalSignature": "4" * 64, "guestResultSha256": "5" * 64, "guestTranscriptSha256": "6" * 64,
            "installerResultSha256": "7" * 64, "installerRunId": "8" * 32, "windowsBuild": "26100.9974",
            "fullE3Qualified": False, "baselineRawInputSha256": "9" * 64,
        }
        with patch.object(op, "pilot_lineage", return_value=(self.root, {"runs": {}, "artifacts": stage["artifacts"]})), \
                patch.object(pilot, "prove_stage", return_value=SimpleNamespace(uuid=before["guestUuid"])), \
                patch.object(op, "bytes_from_archive", return_value=paths), \
                patch.object(pilot, "current_file"), patch.object(pilot, "staged_phase", side_effect=get_pilot), \
                patch.object(pilot, "read_host_seal", return_value=baseline), \
                patch.object(pilot, "accept_host", return_value=({"profile": "baseline-1", "identity": before},
                                                               {"journalSignature": "4" * 64})):
            with self.assertRaisesRegex(FileNotFoundError, "no verified guarded smoke"):
                op.prove_full(stage)
        self.assertEqual(calls, ["baseline-1", "guarded-smoke-2"])

    def test_no_replay_even_with_fresh_full_state(self):
        self.context.prior = self.root
        self.context.previous = []
        self.context.stage = {"pilotStageSha256": "c" * 64, "pilotVerified": {}}
        state = self.root / "state"
        state.mkdir(mode=0o700)
        self.context.directory = state
        with patch.object(op, "context_for", return_value=self.context), \
                patch.object(pilot, "authenticate_ready", return_value=self.identity), \
                patch.object(broker, "run_phase", side_effect=ValueError("uncertain native wait")) as run:
            self.assertFalse(op.dispatch(state, "1" * 64, None, "3" * 64, dry_run=True)["wouldDispatch"])
            with self.assertRaisesRegex(ValueError, "uncertain"):
                op.dispatch(state, "1" * 64, None, "3" * 64)
            other = self.root / "new-state"
            other.mkdir(mode=0o700)
            with self.assertRaisesRegex(ValueError, "already attempted"):
                op.dispatch(other, "2" * 64, None, "4" * 64)
            run.assert_called_once()

    def test_v3_stage_and_grant_retain_the_independent_route_device_and_build_pins(self):
        prior = self.root / "prior"
        prior.mkdir(mode=0o700)
        fields = dict(version=pilot.STAGE_VERSION, windowsBuild="26100.9974",
                      guestUuid=self.identity["guestUuid"], launcherPid=123,
                      bundle="/unused/clone.utm", disk="/unused/clone.utm/Data/clone.qcow2",
                      socket="/unused/e3-123456789abc.qmp", socketInode=3, socketDevice=1,
                      operatorRoute=dict(path="/unused/operator-route.json", sha256="1" * 64),
                      rawMouseDeviceSha256="2" * 64, artifacts={})
        old = dict(fields, runs={"baseline-1": r"C:\Program Files\Backstage-E2-e3-pilot-baseline",
                                 "guarded-smoke-2": r"C:\Program Files\Backstage-E2-e3-pilot-smoke"})
        old_raw = pilot.canonical(old)
        pilot.commit_file(prior / "stage.json", old_raw)
        stage = dict(fields, run=r"C:\Program Files\Backstage-E2-e3-pilot-full", pilotState=str(prior),
                     pilotStageSha256=pilot.sha(old_raw),
                     pilotVerified={name: "3" * 64 for name in pilot.PROFILES})
        self.assertEqual(op.pilot_lineage(stage), (prior, old))
        self.assertEqual(pilot.STAGE_VERSION, 3)
        for version in (1, 2):
            with self.assertRaisesRegex(ValueError, "invalid ordinary"):
                op.pilot_lineage(dict(stage, version=version))
        without_build = {key: value for key, value in stage.items() if key != "windowsBuild"}
        with self.assertRaisesRegex(ValueError, "invalid ordinary"):
            op.pilot_lineage(without_build)
        with self.assertRaisesRegex(ValueError, "differs from the pilot"):
            op.pilot_lineage(dict(stage, windowsBuild="26100.9711"))
        with self.assertRaisesRegex(ValueError, "differs from the pilot"):
            op.pilot_lineage(dict(stage, operatorRoute=dict(fields["operatorRoute"], sha256="4" * 64)))
        with self.assertRaisesRegex(ValueError, "differs from the pilot"):
            op.pilot_lineage(dict(stage, rawMouseDeviceSha256="5" * 64))

        path = self.root / "stage.json"
        raw = pilot.canonical(stage)
        pilot.commit_file(path, raw)
        state = self.root / "full"
        keys = {n.to_bytes(32, "big") for n in range(4)}
        with patch.object(op, "prove_full", return_value=(self.scope, prior, [], keys)):
            op.prepare(state, path, pilot.sha(raw))
            op.context_for(state, pilot.sha(raw))
        grant = (state / "guest-grant.json").read_bytes()
        helper = (Path(__file__).parent / "Stage-E3PilotGrant.ps1").read_text()
        pattern = re.search(r"\$line -cnotmatch '([^']+)'", helper)[1]
        self.assertIsNotNone(re.fullmatch(pattern, grant.decode("ascii")))
        self.assertEqual(pilot.object_json(grant)["rawMouseDeviceSha256"], fields["rawMouseDeviceSha256"])

    def test_recovered_pilot_does_not_authorize_full_route(self):
        stage = {"pilotStageSha256": "1" * 64, "pilotVerified": {"baseline-1": "2" * 64},
                 "artifacts": {"archive": {"path": "/unused/archive"}}}
        members = {name: "3" * 64 for name in op.PROTECTED_MEMBERS}
        with patch.object(op, "pilot_lineage", return_value=(self.root, dict(stage, runs={}))), \
                patch.object(pilot, "prove_stage"), patch.object(op, "bytes_from_archive", return_value=members), \
                patch.object(pilot, "staged_phase", return_value=SimpleNamespace(directory=self.root)), \
                patch.object(pilot, "current_file"), patch.object(pilot, "read_host_seal", return_value={}), \
                patch.object(pilot, "accept_host", return_value=({"recoveryStageSha256": "4" * 64}, {})):
            with self.assertRaisesRegex(ValueError, "same launcher and route"):
                op.prove_full(stage)


if __name__ == "__main__":
    unittest.main()
