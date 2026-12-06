"""Offline checks for the protected cursor host operator. No VM or SSH I/O."""

from pathlib import Path
import re
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import e3_host_operator as op


class OperatorTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.root.chmod(0o700)
        self.state = self.root / "state"
        self.stage = {
            "version": op.STAGE_VERSION, "guestUuid": "12345678-1234-4234-9234-123456789012", "launcherPid": 35,
            "bundle": "/unused/clone.utm", "disk": "/unused/clone.utm/Data/clone.qcow2",
            "socket": "/unused/e3-123456789abc.qmp", "socketDevice": 1, "socketInode": 99,
            "windowsBuild": "26100.9974",
            "operatorRoute": {"path": "/unused/operator-route.json", "sha256": "1" * 64},
            "rawMouseDeviceSha256": "2" * 64,
            "artifacts": {name: {"path": "/unused/" + name, "sha256": "4" * 64} for name in op.ARTIFACTS},
            "runs": {"baseline-1": r"C:\Program Files\Backstage-E2-e3-pilot-baseline1",
                     "guarded-smoke-2": r"C:\Program Files\Backstage-E2-e3-pilot-guarded2"},
        }
        self.prove_stage = op.prove_stage
        check = patch.object(op, "prove_stage", side_effect=lambda stage, **_: op.structure(stage))
        check.start()
        self.addCleanup(check.stop)
        stage, self.stage_pin = self.put("stage.json", self.stage)
        op.prepare(self.state, stage, self.stage_pin)

    def put(self, name, value):
        path = self.root / name
        data = value if isinstance(value, bytes) else op.canonical(value)
        op.commit_file(path, data)
        return path, op.sha(data)

    def context(self, profile="baseline-1"):
        return op.staged_phase(self.state, self.stage_pin, profile)

    def ready(self, profile="baseline-1", *, variation=None):
        context = self.context(profile)
        suffix = "1" if profile == "baseline-1" else "2"
        identity = {"guestUuid": str(context.scope.uuid), "runNonce": suffix * 32, "leaseNonce": "b" + suffix * 31,
                    "phase": context.phase, "origin": op.broker.ORIGIN, "bounds": op.broker.SLOT,
                    "sink": {"pid": 10, "birth": 100, "hwnd": 120, "thread": 40},
                    "fixture": {"pid": 11, "birth": 101, "hwnd": 121, "thread": 41}, "trials": context.count}
        body = {"identity": identity, "port": context.guest_port, "operatorNonce": context.operator_nonce,
                "windowsBuild": self.stage["windowsBuild"]}
        if variation:
            body.update(variation)
        receipt = dict(body, signature=op.broker.tag(context.shared, b"ready", body))
        return self.put(f"{profile}-ready.json", receipt)

    def dispatch(self, receipt, profile="baseline-1", **kwargs):
        return op.dispatch(self.state, self.stage_pin, profile, *receipt, **kwargs)

    def test_dry_run_checks_receipt_without_claim_or_network(self):
        ready = self.ready()
        with patch.object(op.broker, "run_phase") as run:
            reply = self.dispatch(ready, dry_run=True)
            run.assert_not_called()
        self.assertFalse(reply["wouldDispatch"])
        self.assertFalse((self.context().directory / "claim.json").exists())

    def test_prepared_grants_match_the_protected_staging_input(self):
        helper = (Path(__file__).parent / "Stage-E3PilotGrant.ps1").read_text()
        pattern = re.search(r"\$line -cnotmatch '([^']+)'", helper)[1]
        for profile in ("baseline-1", "guarded-smoke-2"):
            grant = (self.context(profile).directory / "guest-grant.json").read_bytes()
            self.assertNotIn(b"\n", grant)
            self.assertIsNotNone(re.fullmatch(pattern, grant.decode("ascii")))
            self.assertNotIn(b"host", grant)
            self.assertEqual(op.object_json(grant)["rawMouseDeviceSha256"], self.stage["rawMouseDeviceSha256"])

    def test_stage_checks_the_route_digest_and_its_exact_clone_scope(self):
        bundle = self.root / "test.utm"
        disk = bundle / "Data" / "test.qcow2"
        disk.parent.mkdir(parents=True)
        disk.touch()
        parent = self.root / "Library/Group Containers/WDNLXAD4W8.com.utmapp.UTM"
        parent.mkdir(parents=True, mode=0o700)
        endpoint = parent / "e3-123456789abc.qmp"
        wrapper, wrapper_hash = self.put("wrapper", b"#!/bin/sh\nexit 1\n")
        wrapper.chmod(0o700)
        route_path, route_hash = self.put("operator-route.json", {
            "vmUuid": self.stage["guestUuid"], "launcherPid": self.stage["launcherPid"],
            "bundle": str(bundle), "disk": str(disk), "socket": str(endpoint), "nonce": "123456789abc",
            "sshWrapper": str(wrapper), "sshWrapperSha256": wrapper_hash,
        })
        artifacts = {}
        for name in op.ARTIFACTS:
            path, digest = self.put(name, name.encode("ascii"))
            artifacts[name] = {"path": str(path), "sha256": digest}
        stage = dict(self.stage, bundle=str(bundle), disk=str(disk), socket=str(endpoint), artifacts=artifacts,
                     operatorRoute={"path": str(route_path), "sha256": route_hash})
        with patch.object(Path, "home", return_value=self.root), patch.object(op.qmp, "prove_local") as prove:
            scope = self.prove_stage(stage)
            self.assertEqual(scope.route.ssh_wrapper, wrapper)
            prove.assert_not_called()
            with self.assertRaisesRegex(ValueError, "different clones"):
                self.prove_stage(dict(stage, launcherPid=stage["launcherPid"] + 1))
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                self.prove_stage(dict(stage, operatorRoute=dict(stage["operatorRoute"], sha256="f" * 64)))
            prove.return_value = (scope.route.name, 1, 98)
            with self.assertRaisesRegex(ValueError, "QMP socket differs"):
                self.prove_stage(stage, live=True)

    def test_replay_after_uncertain_dispatch_stops(self):
        ready = self.ready()
        with patch.object(op.broker, "run_phase", side_effect=ValueError("uncertain")) as run:
            with self.assertRaisesRegex(ValueError, "uncertain"):
                self.dispatch(ready)
            with self.assertRaisesRegex(ValueError, "already claimed"):
                self.dispatch(ready)
            run.assert_called_once()

    def test_wrong_ready_nonce_stops_even_if_guest_signed_it(self):
        with patch.object(op.broker, "run_phase") as run:
            with self.assertRaisesRegex(ValueError, "staging"):
                self.dispatch(self.ready(variation={"operatorNonce": "f" * 32}))
            run.assert_not_called()

    def test_previous_servicing_build_stops_even_if_guest_signed_it(self):
        with patch.object(op.broker, "run_phase") as run:
            with self.assertRaisesRegex(ValueError, "staging"):
                self.dispatch(self.ready(variation={"windowsBuild": "26100.9711"}))
            run.assert_not_called()

    def test_wrong_ready_hash_stops(self):
        ready, _ = self.ready()
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            self.dispatch((ready, "0" * 64), dry_run=True)

    def test_guard_requires_verified_baseline(self):
        with patch.object(op.broker, "run_phase") as run:
            with self.assertRaises(FileNotFoundError):
                self.dispatch(self.ready("guarded-smoke-2"), "guarded-smoke-2")
            run.assert_not_called()

    def fake_broker(self, scope, identity, evidence, shared_file, host_file, local, guest,
                    *, first_motion_delay_ns):
        self.assertEqual((local, guest, identity["trials"]), (55231, 54231, 1))
        self.assertEqual(first_motion_delay_ns, 35_000_000)
        evidence.mkdir(mode=0o700)
        shared = op.broker.read_key(shared_file)
        host = op.broker.read_key(host_file)
        session = "c" * 32
        context = {"identity": identity, "sessionNonce": session}
        packet = {"sessionNonce": session, "runNonce": identity["runNonce"], "leaseNonce": identity["leaseNonce"],
                  "phase": identity["phase"], "trial": 1, "challenge": "d" * 32, "delta": op.broker.DELTA}

        def sign(kind, body):
            return op.broker.signed(shared, kind, body)

        hello = sign("hello", context)
        armed = sign("armed", dict(packet, guestIssuedNs=205, guestExpiresNs=2000000205))
        grant = dict(packet, armedSignature=armed["signature"], qmpReply={}, vector=op.broker.VECTOR,
                     hostMotionNs=[20, 23])
        grant["hostSignature"] = op.broker.tag(host, b"host-receipt", grant)
        receipt = sign("receipt", grant)
        sample = sign("sample", dict(packet, receiptSignature=receipt["signature"], hostSignature=grant["hostSignature"]))
        closed = sign("closed", dict(context, trials=1, leaseRestored=True, allChildrenJoined=True))
        rows = []
        previous = "0" * 64
        for kind, frame in (("hello", hello), ("claim", armed), ("receipt", receipt), ("sample", sample), ("closed", closed)):
            event = {"kind": kind, "previous": previous, "payload": frame}
            previous = op.broker.tag(host, b"host-journal", event)
            rows.append(op.canonical(dict(event, hostJournalSignature=previous)) + b"\n")
        op.commit_file(evidence / "host-journal.jsonl", b"".join(rows))
        wire = [{"direction": direction, "frame": frame} for direction, frame in (
            ("host", sign("begin", context)), ("guest", hello), ("host", sign("offer", packet)), ("guest", armed),
            ("host", receipt), ("guest", sample), ("host", sign("finish", context)), ("guest", closed))]
        wire_bytes = b"".join(op.canonical(row) + b"\n" for row in wire)
        self.wire = self.put("wire.jsonl", wire_bytes)
        witness = {
            "identity": identity, "scope": packet,
            "grant": {key: armed[key] for key in ("signature", "guestIssuedNs", "guestExpiresNs")},
            "receipt": {key: receipt[key] for key in ("signature", "hostSignature", "hostMotionNs")},
            "window": {name: {"qpc": qpc, "tick64Ms": tick, "monotonicNs": mono}
                       for name, qpc, tick, mono in (("beforeGrant", 100, 10, 200), ("grantPublished", 110, 11, 210),
                                                     ("receiptObserved", 120, 13, 220), ("captureEnded", 160, 17, 260))},
            "packet": {"device": self.stage["rawMouseDeviceSha256"], "delta": [-8, 0], "flags": 0, "buttonFlags": 0,
                       "observedUnixNs": 1000, "messageTick32Ms": 12, "messageTick64Ms": 12,
                       "tick64Ms": 16, "qpc": 150, "monotonicNs": 250},
            "nativeQpc": dict(zip(("controlArmed", "observerArmed", "controlCrossed", "observerCrossed",
                                   "resetAuthorized", "controlReturned", "observerReturned"), (80, 90, 170, 180, 190, 200, 210))),
        }
        witness["signature"] = op.broker.tag(shared, b"baseline-raw", witness)
        self.witness = self.put("baseline-raw-input.json", witness)
        result = {"cursorRepeatComplete": True, "leaseRestored": True, "allChildrenJoined": True,
                  "identity": identity, "transcriptSha256": self.wire[1],
                  "guestRawInputWitness": True, "baselineRawInputSha256": self.witness[1],
                  "windowsBuild": self.stage["windowsBuild"],
                  "processes": [{"name": name, "exit": 0, "errors": [], "joined": True, "forced": False}
                                for name in op.CHILDREN]}
        result["signature"] = op.broker.tag(shared, b"result", result)
        self.result = self.put("result.json", result)
        console = {phase: {"ok": True, "childrenJoined": True, "phase": phase, "topology": {"same": True},
                           "windowsBuild": self.stage["windowsBuild"]}
                   for phase in ("Baseline", "Exercise", "Restored")}
        console["Exercise"]["e3Cursor"] = {"measurement": result, "archiveSha256": "4" * 64}
        installer = {"exercise": "E3Cursor", "platform": "ARM64", "phase": "complete", "ok": True,
                     "windowsBuild": self.stage["windowsBuild"],
                     "error": None, "cleanupErrors": [], "exerciseProcessExit": "verified",
                     "nativeProcessExit": "verified", "runId": "5" * 32, "e3ArchiveSha256": "4" * 64,
                     "archiveSha256": "4" * 64, "baselinePnp": [1], "restoredPnp": [1], "console": console,
                     "consoleTaskExit": {phase: 0x2E21 for phase in console}}
        self.installer = self.put("installer.json", installer)
        return {"phase": "baseline", "runNonce": identity["runNonce"], "trials": 1, "closed": True,
                "callbackP99Ns": None, "journalSignature": previous, "fullE3Qualified": False}

    def test_live_contract_mock_and_independent_post_join(self):
        ready = self.ready()
        self.assertTrue(self.dispatch(ready, execute=self.fake_broker)["hostJournalVerified"])
        proof = op.verify(self.state, self.stage_pin, "baseline-1", *self.result, *self.wire, *self.installer, *self.witness)
        self.assertFalse(proof["fullE3Qualified"])
        guard = self.dispatch(self.ready("guarded-smoke-2"), "guarded-smoke-2", dry_run=True)
        self.assertEqual((guard["localPort"], guard["guestPort"], guard["trials"]), (55232, 54232, 2))

    def test_recovery_proves_new_route_and_consumes_original_guard_claim(self):
        self.dispatch(self.ready(), execute=self.fake_broker)
        op.verify(self.state, self.stage_pin, "baseline-1", *self.result, *self.wire, *self.installer, *self.witness)
        ready = self.ready("guarded-smoke-2")
        replacement = dict(self.stage, launcherPid=36, socketInode=100)
        path, digest = self.put("recovery.json", replacement)
        options = {"recovery_stage": path, "recovery_sha": digest}
        scope = op.structure(replacement)
        scope.route = SimpleNamespace(name="verified-replacement")
        with patch.object(op, "prove_stage", side_effect=lambda stage, **_: (
            scope if stage == replacement else op.structure(stage)
        )), patch.object(op.qmp, "prove_local", return_value=(scope.route.name, *scope.peer)) as prove, \
                patch.object(op.broker, "run_phase", side_effect=ValueError("uncertain")) as run:
            guard = self.dispatch(ready, "guarded-smoke-2", dry_run=True, **options)
            self.assertFalse(guard["wouldDispatch"])
            prove.assert_not_called()
            with self.assertRaisesRegex(ValueError, "uncertain"):
                self.dispatch(ready, "guarded-smoke-2", **options)
            prove.assert_called_once_with(scope)
            self.assertIs(run.call_args.args[0], scope)
            context = self.context("guarded-smoke-2")
            claim = op.read_host_seal(context, "claim.json", b"host-operator-claim")
            self.assertEqual(claim["recoveryStageSha256"], digest)
            with self.assertRaisesRegex(ValueError, "already claimed"):
                self.dispatch(ready, "guarded-smoke-2")
            run.assert_called_once()

    def test_recovery_refuses_changed_baseline_inputs_and_unverified_baseline(self):
        ready = self.ready("guarded-smoke-2")
        path, digest = self.put("recovery.json", dict(self.stage, rawMouseDeviceSha256="7" * 64))
        options = {"recovery_stage": path, "recovery_sha": digest, "dry_run": True}
        with self.assertRaises(FileNotFoundError):
            self.dispatch(ready, "guarded-smoke-2", **options)
        baseline = self.ready()
        with self.assertRaisesRegex(ValueError, "requires guarded smoke"):
            self.dispatch(baseline, **options)
        self.dispatch(baseline, execute=self.fake_broker)
        op.verify(self.state, self.stage_pin, "baseline-1", *self.result, *self.wire, *self.installer, *self.witness)
        with self.assertRaisesRegex(ValueError, "changed the baseline"):
            self.dispatch(ready, "guarded-smoke-2", **options)
        self.assertFalse((self.context("guarded-smoke-2").directory / "claim.json").exists())

    def test_unrestored_installer_cannot_unlock_guard(self):
        self.dispatch(self.ready(), execute=self.fake_broker)
        report = op.object_json(self.installer[0].read_bytes())
        report["restoredPnp"] = [2]
        changed = self.put("unrestored.json", report)
        with self.assertRaisesRegex(ValueError, "PnP"):
            op.verify(self.state, self.stage_pin, "baseline-1", *self.result, *self.wire, *changed, *self.witness)
        self.assertFalse((self.context().directory / "verified.json").exists())

    def test_restored_console_from_another_build_cannot_unlock_guard(self):
        self.dispatch(self.ready(), execute=self.fake_broker)
        report = op.object_json(self.installer[0].read_bytes())
        report["console"]["Restored"]["windowsBuild"] = "26100.9711"
        changed = self.put("other-build.json", report)
        with self.assertRaisesRegex(ValueError, "Windows servicing build"):
            op.verify(self.state, self.stage_pin, "baseline-1", *self.result, *self.wire, *changed, *self.witness)
        self.assertFalse((self.context().directory / "verified.json").exists())

    def test_signed_result_from_another_build_cannot_unlock_guard(self):
        self.dispatch(self.ready(), execute=self.fake_broker)
        result = op.object_json(self.result[0].read_bytes())
        result.pop("signature")
        result["windowsBuild"] = "26100.9711"
        result["signature"] = op.broker.tag(self.context().shared, b"result", result)
        changed = self.put("other-build-result.json", result)
        with self.assertRaisesRegex(ValueError, "signed native guest completion"):
            op.verify(self.state, self.stage_pin, "baseline-1", *changed, *self.wire, *self.installer, *self.witness)
        self.assertFalse((self.context().directory / "verified.json").exists())

    def test_stage_requires_version_3_and_one_exact_servicing_build(self):
        self.assertEqual(op.STAGE_VERSION, 3)
        op.structure(self.stage)
        with self.assertRaisesRegex(ValueError, "unexpected protected stage"):
            op.structure(dict(self.stage, version=2))
        with self.assertRaisesRegex(ValueError, "unexpected protected stage"):
            op.structure({key: value for key, value in self.stage.items() if key != "windowsBuild"})
        for build in ("22631.4317", "26100.09974", "26100", "26100.9974.1", " 26100.9974", 26100.9974, None):
            with self.assertRaisesRegex(ValueError, "Windows servicing build"):
                op.structure(dict(self.stage, windowsBuild=build))

    def test_recovery_cannot_move_the_guard_to_another_build(self):
        baseline = self.ready()
        self.dispatch(baseline, execute=self.fake_broker)
        op.verify(self.state, self.stage_pin, "baseline-1", *self.result, *self.wire, *self.installer, *self.witness)
        path, digest = self.put("recovery.json", dict(self.stage, launcherPid=36, windowsBuild="26100.9711"))
        with self.assertRaisesRegex(ValueError, "Windows build"):
            self.dispatch(self.ready("guarded-smoke-2"), "guarded-smoke-2", dry_run=True,
                          recovery_stage=path, recovery_sha=digest)
        self.assertFalse((self.context("guarded-smoke-2").directory / "claim.json").exists())

    def test_baseline_requires_its_independent_raw_input_file(self):
        self.dispatch(self.ready(), execute=self.fake_broker)
        with self.assertRaisesRegex(ValueError, "RawInput witness"):
            op.verify(self.state, self.stage_pin, "baseline-1", *self.result, *self.wire, *self.installer)

    def test_signed_stale_raw_input_cannot_satisfy_baseline(self):
        self.dispatch(self.ready(), execute=self.fake_broker)
        context = self.context()
        witness = op.object_json(self.witness[0].read_bytes())
        witness["packet"]["messageTick32Ms"] = witness["packet"]["messageTick64Ms"] = 11
        witness.pop("signature")
        witness["signature"] = op.broker.tag(context.shared, b"baseline-raw", witness)
        identity = witness["identity"]
        wire = self.wire[0].read_bytes()
        with self.assertRaisesRegex(ValueError, "published grant"):
            op.check_raw_input(context, identity, witness, op.validate_wire(context, identity, wire))

    def test_signed_raw_packet_from_another_device_cannot_satisfy_baseline(self):
        self.dispatch(self.ready(), execute=self.fake_broker)
        context = self.context()
        witness = op.object_json(self.witness[0].read_bytes())
        witness["packet"]["device"] = "f" * 64
        witness.pop("signature")
        witness["signature"] = op.broker.tag(context.shared, b"baseline-raw", witness)
        identity = witness["identity"]
        with self.assertRaisesRegex(ValueError, "approved physical route"):
            op.check_raw_input(context, identity, witness, op.validate_wire(context, identity, self.wire[0].read_bytes()))

    def test_forward_uses_only_verified_wrapper_and_two_loopback_ports(self):
        calls = []
        wrapper = self.root / "pinned-forward.sh"
        route = SimpleNamespace(ssh_wrapper=wrapper, verify_wrapper=lambda: calls.append(wrapper))
        self.assertEqual(op.broker.forward_argv(route, 55231, 54231),
                         [str(wrapper), "--e3-loopback-forward", "55231", "54231"])
        with self.assertRaisesRegex(ValueError, "loopback port"):
            op.broker.forward_argv(route, 22, 54231)
        self.assertEqual(calls, [wrapper])

    def test_tick_fence_respects_window_and_cannot_apply_to_guard(self):
        ready, _ = self.ready()
        identity = op.object_json(ready.read_bytes())["identity"]
        phase = op.broker.Broker(None, None, identity, None, None, first_motion_delay_ns=35_000_000)
        with patch.object(op.broker.time, "monotonic_ns", side_effect=[100, 200, 35_000_100, 35_000_101]), \
                patch.object(op.broker.time, "sleep") as sleep:
            phase.await_baseline_tick_fence(40_000_000)
            sleep.assert_called_once()
            self.assertAlmostEqual(sleep.call_args.args[0], 0.0349999)
        with patch.object(op.broker.time, "monotonic_ns", return_value=100):
            with self.assertRaisesRegex(ValueError, "cannot cover"):
                phase.await_baseline_tick_fence(25_000_000)
        with self.assertRaisesRegex(ValueError, "only baseline"):
            op.broker.Broker(None, None, dict(identity, phase="guarded-smoke", trials=2), None, None,
                             first_motion_delay_ns=35_000_000)


if __name__ == "__main__":
    unittest.main()
