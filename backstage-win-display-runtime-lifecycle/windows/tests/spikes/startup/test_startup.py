"""Portable assertions for the native startup evidence checks."""

from copy import deepcopy
import json
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Barrier, Lock
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

from capture import drain
from run import (
    SentinelLeak, check_diagnostics, check_native, check_prepare_capture, check_sentinel_files,
    check_sentinel_replies, run, run_pair, sentinel_signatures,
)
from support import DisposableDaemon, daemon_task_suffix


def observed():
    caller = {
        "pid": 8, "session": 3, "integrity": 0x3000, "elevated": True, "user": "S-1-5-21-1001",
    }
    return {
        "caller": caller, "consoleSession": 3, "callerProcessSession": 3, "inputDesktop": "Default",
        "daemons": [caller | {"pid": 42, "integrity": 0x2000, "elevated": False}],
    }


def status():
    return {
        "ok": True, "home": "test-home", "version": "1.0.0", "mode": "automatic", "driver": {},
        "elevated": False, "session": {"id": "test", "from": "BACKSTAGE_SESSION"}, "managedApps": [],
        "settings": {"autoHide": True, "hotkey": "off", "startAtLogin": False, "autoSend": []},
        "daemon": {
            "pid": 42,
            "console": {"activeUnlockedConsole": True, "consoleDisplayOn": True, "sessionDisplayOn": True},
            "guard": {"qualified": False, "reason": "guard qualification pending"},
        },
    }


class StartupTests(unittest.TestCase):
    def test_captured_start_waits_for_both_eofs_after_child_exit(self):
        child = Mock(args=["backstage.exe", "start"])
        child.poll.return_value = 0
        with patch("capture.time.monotonic", side_effect=[0, 30]):
            with self.assertRaises(subprocess.TimeoutExpired):
                drain(child, 30, peek=lambda stream: 0 if stream is child.stdout else None)
        result = drain(child, 30, peek=lambda _: None)
        self.assertEqual((result.returncode, result.stdout, result.stderr), (0, b"", b""))

    def test_capture_completion_requires_same_live_tray_birth(self):
        census = observed()
        census["caller"].update(elevated=False, integrity=0x2000)
        census["daemons"][0]["birth"] = 12345
        check_prepare_capture(census, {"pid": 42, "started_at": 12345}, 42)
        with self.assertRaisesRegex(AssertionError, "process identity"):
            check_prepare_capture(census, {"pid": 42, "started_at": 12346}, 42)

    def test_concurrent_starts_agree_on_one_pid(self):
        entered = Barrier(2)

        def start(verb):
            self.assertEqual(verb, "start")
            entered.wait(timeout=2)
            return {"ok": True, "pid": 42}

        self.assertEqual(run_pair(start)[0], 42)
        pids = iter((41, 42))
        lock = Lock()

        def divergent(verb):
            with lock:
                return {"ok": True, "pid": next(pids)}

        with self.assertRaisesRegex(AssertionError, "different daemon PIDs"):
            run_pair(divergent)

    def test_native_facts_require_the_console_users_single_medium_daemon(self):
        baseline = observed()
        check_native(baseline, elevated=True, pid=42)
        for patch in ({"elevated": True}, {"integrity": 0x3000}, {"session": 4}, {"user": "other"}):
            with self.subTest(patch=patch):
                changed = deepcopy(baseline)
                changed["daemons"][0].update(patch)
                with self.assertRaisesRegex(AssertionError, "console user's"):
                    check_native(changed, elevated=True, pid=42)
        with self.assertRaisesRegex(AssertionError, "exactly one"):
            check_native(baseline | {"daemons": baseline["daemons"] * 2}, elevated=True, pid=42)

    def test_status_and_doctor_preserve_and_validate_provider_evidence(self):
        baseline = status()
        outcome = {}
        doctor = deepcopy(baseline)
        del doctor["daemon"]["guard"]
        check_diagnostics(baseline, doctor, 42, outcome)
        self.assertEqual(outcome["missingDiagnostics"], {"doctor": ["guard"]})
        doctor["daemon"]["console"]["consoleDisplayOn"] = False
        with self.assertRaisesRegex(AssertionError, "consoleDisplayOn"):
            check_diagnostics(baseline, doctor, 42, {})

    def test_sentinel_in_reply_or_utf16_file_fails(self):
        with TemporaryDirectory() as folder:
            output = Path(folder)
            signatures = sentinel_signatures("sentinel")
            check_sentinel_replies(signatures, [b"safe"])
            check_sentinel_files(output, signatures)
            with self.assertRaisesRegex(AssertionError, "CLI response"):
                check_sentinel_replies(signatures, [b"sentinel"])
            (output / "leak.log").write_bytes("sentinel".encode("utf-16-le"))
            with self.assertRaisesRegex(AssertionError, "leak.log"):
                check_sentinel_files(output, signatures)

    def test_verify_checks_discovery_live_and_lock_after_joined_cleanup(self):
        for contents in (b"", "test-sentinel".encode("utf-16-be")):
            with self.subTest(leak=bool(contents)), TemporaryDirectory() as folder:
                trial = Path(folder).resolve()
                home = trial / "state"
                home.mkdir()
                (trial / "profile").mkdir()
                binary = trial / "backstage.exe"
                binary.touch()
                binary.with_name("backstage-tray.exe").touch()
                (trial / "prepared.json").write_text(json.dumps({
                    "sid": observed()["caller"]["user"], "binary": str(binary), "home": str(home),
                }), encoding="utf-8")
                discovery = home / "daemon.json"
                discovery.write_text('{"pid":42}', encoding="utf-8")
                marker = home / "daemon.lock"
                marker.write_bytes(contents)
                daemon = Mock(verified=True)
                joined = False
                reads = []
                real_read = Path.read_bytes

                def read_file(path):
                    if path == marker and not joined:
                        raise PermissionError("the daemon has the lock open exclusively")
                    if path in (marker, discovery):
                        reads.append((path.name, joined))
                    return real_read(path)

                def cleanup(*_args, **_kwargs):
                    nonlocal joined
                    discovery.unlink()
                    joined = True

                daemon.cleanup.side_effect = cleanup
                caller_only = observed() | {"daemons": []}
                observations = [json.dumps(row) for row in (caller_only, caller_only, observed())]
                started = subprocess.CompletedProcess([], 0, b'{"ok":true,"pid":42}', b"")
                diagnostic = subprocess.CompletedProcess([], 0, json.dumps(status()).encode(), b"")
                args = SimpleNamespace(stage="verify", binary=binary, trial=trial)
                fake_os = SimpleNamespace(name="nt", environ={}, getpid=lambda: 8)
                with patch("run.os", fake_os), patch("run.verify_identity"), patch("run.setup", return_value=trial), \
                        patch("run.DisposableDaemon", return_value=daemon), \
                        patch("run.captured_start", return_value=started), \
                        patch("run.system_powershell", side_effect=observations), \
                        patch("run.uuid4", return_value=SimpleNamespace(hex="test-sentinel")), \
                        patch("run.subprocess.run", return_value=diagnostic), \
                        patch.object(subprocess, "CREATE_NO_WINDOW", 0, create=True), \
                        patch.object(Path, "read_bytes", read_file):
                    if contents:
                        with self.assertRaisesRegex(SentinelLeak, r"state[/\\]daemon.lock"):
                            run(args)
                    else:
                        self.assertEqual(run(args), 0)
                self.assertEqual(reads, [("daemon.json", False), ("daemon.lock", True)])
                report = json.loads((trial / "verify.json").read_text(encoding="utf-8"))
                self.assertEqual(report.get("sentinelLeaked", False), bool(contents))

    def test_prepare_preserves_verified_task_and_verify_cleans_the_same_task(self):
        with TemporaryDirectory() as folder:
            home = Path(folder).resolve()
            cli = home / "backstage.exe"
            tray = home / "backstage-tray.exe"
            tray.touch()
            daemon = DisposableDaemon(home, cli)

            def offline():
                return {"ok": True, "home": str(home), "daemon": None}

            with patch("support.system_powershell", side_effect=["absent", "verified", "verified", "deleted"]) as task:
                daemon.preflight(offline)
                daemon.cleanup(offline, self.fail, keep_task=True)
                daemon.preflight(offline, prepared_task=True)
                daemon.cleanup(offline, self.fail)
            self.assertEqual([call.args[2] for call in task.call_args_list],
                             ["Preflight", "Inspect", "Inspect", "Cleanup"])
            for call in task.call_args_list:
                self.assertEqual(call.args[3:], ("-HomeSuffix", daemon_task_suffix(home),
                                                "-SuiteHome", str(home), "-Executable", tray))


if __name__ == "__main__":
    unittest.main()
