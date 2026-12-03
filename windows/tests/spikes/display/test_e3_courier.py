import hashlib
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from uuid import uuid4

import e3_courier as courier
from e3_edge_reset_host import DIAGNOSTIC_BASELINE_WINDOW, WIDE, edge_freshness


class OperatorRouteTests(unittest.TestCase):
    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        bundle = self.root / "test.utm"
        disk = bundle / "Data" / "test.qcow2"
        disk.parent.mkdir(parents=True)
        disk.touch()
        endpoint = self.root / "Library" / "Group Containers" / "WDNLXAD4W8.com.utmapp.UTM"
        endpoint.mkdir(parents=True, mode=0o700)
        nonce = "1" * 12
        sock = endpoint / f"e3-{nonce}.qmp"
        sock.touch()
        self.wrapper = self.root / "wrapper"
        body = b"#!/bin/sh\nexit 1\n"
        self.wrapper.write_bytes(body)
        self.wrapper.chmod(0o700)
        self.pin = self.root / "route.json"
        self.values = dict(bundle=str(bundle), disk=str(disk), socket=str(sock), vmUuid=str(uuid4()),
                           nonce=nonce, launcherPid=os.getpid(), sshWrapper=str(self.wrapper),
                           sshWrapperSha256=hashlib.sha256(body).hexdigest())
        self.name = f"backstage-e3-{nonce}"
        patcher = patch.object(courier.Path, "home", return_value=self.root)
        patcher.start()
        self.addCleanup(patcher.stop)
        patcher = patch.object(courier, "prove_local", return_value=(self.name, 0, 0))
        self.prove = patcher.start()
        self.addCleanup(patcher.stop)

    def load(self, **changes):
        self.pin.write_text(json.dumps(dict(self.values, **changes)), encoding="utf-8")
        self.pin.chmod(0o600)
        return courier.read_route(self.pin)

    def test_uses_verified_independent_pins(self):
        route = self.load()
        self.prove.assert_called_once_with(route)
        self.assertEqual(route.pid, os.getpid())
        self.assertEqual(route.name, self.name)
        self.assertEqual(route.scope(self.root, self.pin).disk, Path(self.values["disk"]))
        courier.verify_qmp_helper()

    def test_refuses_wrong_scope_or_wrapper_before_use(self):
        outside = self.root / "outside.qcow2"
        outside.touch()
        socket = Path(self.values["socket"])
        alias = self.root / "alias"
        alias.symlink_to(self.wrapper)
        for changes in (dict(launcherPid=True), dict(nonce="f" * 12), dict(disk=str(outside)),
                        dict(socket=socket.name), dict(sshWrapperSha256="0" * 64),
                        dict(sshWrapper=str(alias)), dict(unexpected="field")):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.load(**changes)
        self.prove.assert_not_called()
        self.prove.return_value = ("wrong-run", 0, 0)
        with self.assertRaisesRegex(ValueError, "run name differs"):
            self.load()

    def test_wrapper_is_rechecked_for_each_invocation(self):
        route = self.load()
        guest = courier.Guest("Backstage-E2-test", b"test script", self.root, route)
        self.wrapper.write_bytes(b"changed")
        with patch.object(courier.subprocess, "run") as invoke:
            with self.assertRaisesRegex(ValueError, "SSH wrapper"):
                guest.call("request", 1)
            invoke.assert_not_called()

    def test_offline_route_keeps_the_canonical_socket_binding_without_a_live_vm(self):
        endpoint = Path(self.values["socket"])
        endpoint.rename(endpoint.with_suffix(".expired"))
        route = courier.parse_route(self.values, live=False)
        self.assertEqual(route.socket, endpoint)
        self.assertEqual(route.name, self.name)
        self.prove.assert_not_called()
        with self.assertRaises(FileNotFoundError):
            courier.parse_route(self.values, live=True)


class EdgeWindowTests(unittest.TestCase):
    def test_diagnostic_window_is_limited_to_the_exact_wide_baseline(self):
        request = {
            "calibrationMode": WIDE,
            "action": "cross-baseline",
            "issuedUnixNs": 1_000_000_000,
            "expiresUnixNs": 23_000_000_000,
            "windowClass": DIAGNOSTIC_BASELINE_WINDOW,
        }
        with patch("e3_qmp.time.time_ns", return_value=14_334_800_000):
            edge_freshness(request)
            with self.assertRaisesRegex(ValueError, "cannot use the wider"):
                edge_freshness(dict(request, action="cross-guarded"))
            with self.assertRaisesRegex(ValueError, "diagnostic window class"):
                edge_freshness(dict(request, windowClass="other"))
        with patch("e3_qmp.time.time_ns", return_value=22_750_000_000):
            with self.assertRaisesRegex(ValueError, "outside its dispatch window"):
                edge_freshness(request)


if __name__ == "__main__":
    unittest.main()
