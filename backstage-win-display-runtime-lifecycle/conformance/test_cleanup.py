"""Exercise live runner cleanup without starting a Windows or Mac daemon."""

from contextlib import ExitStack, redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from conformance import run
from windows.tests.suites import support


class LiveCleanup(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        temp = stack.enter_context(TemporaryDirectory())
        self.root = Path(temp).resolve()
        self.work = self.root / "run"
        self.work.mkdir()
        self.state = self.work / "state" / "daemon.json"
        self.cli = self.root / "backstage.exe"
        self.tray = self.cli.with_name("backstage-tray.exe")
        self.fixture = self.root / "fixture.exe"
        for executable in self.cli, self.tray, self.fixture:
            executable.touch()
        self.calls = []
        self.task_exists = False
        self.launch_fails = False
        self.removal_fails = False
        self.output = stack.enter_context(redirect_stdout(io.StringIO()))
        self.errors = stack.enter_context(redirect_stderr(io.StringIO()))
        stack.enter_context(patch.object(run, "mkdtemp", return_value=str(self.work)))
        stack.enter_context(patch.object(run.Suite, "invoke", autospec=True, side_effect=self.invoke))
        stack.enter_context(patch.object(support, "system_powershell", side_effect=self.task))
        stack.enter_context(patch.object(support, "ProcessWait", side_effect=self.process_wait))

    def process_wait(self, pid, started_at):
        self.calls.append(("open", pid, started_at))
        return self

    def exited(self):
        self.calls.append(("exited",))
        return not self.state.exists()

    def close(self):
        self.calls.append(("close",))

    def task(self, script, *args):
        self.assertEqual(script.name, "SuiteTask.ps1")
        operation = args[1]
        self.assertEqual(args, (
            "-Operation", operation, "-HomeSuffix", support.daemon_task_suffix(self.state.parent),
            "-SuiteHome", str(self.state.parent), "-Executable", self.tray,
        ))
        self.assertTrue(self.state.parent.is_dir())
        self.calls.append((operation,))
        if operation == "Preflight":
            if self.task_exists:
                raise OSError("the exact-home task already exists")
            return "absent"
        self.assertFalse(self.state.exists())
        self.assertIn(("exited",), self.calls)
        if self.removal_fails:
            raise OSError("the exact-home task definition changed")
        self.assertTrue(self.task_exists)
        self.task_exists = False
        return "deleted"

    def invoke(self, suite, argv, **kwargs):
        self.calls.append(tuple(argv))
        if argv == ["status"]:
            body = {
                "ok": True, "home": str(suite.state), "version": "test",
                "daemon": {"pid": 71} if self.state.is_file() else None,
                "session": {"id": "conformance-a", "from": "BACKSTAGE_SESSION"},
                "managedApps": [], "settings": {
                    "autoHide": True, "hotkey": "", "startAtLogin": False, "autoSend": [],
                }, "mode": "display", "driver": True, "elevated": False,
            }
        elif argv[0] == "launch":
            self.assertEqual(suite.env["BACKSTAGE_HOME"], str(self.state.parent))
            self.state.write_text('{"pid": 71, "started_at": 10}', encoding="utf-8")
            self.task_exists = True
            if self.launch_fails:
                raise subprocess.TimeoutExpired(argv, 60)
            body = {}
        elif argv == ["stop", "--all"]:
            self.assertEqual(suite.env["BACKSTAGE_HOME"], str(self.state.parent))
            self.state.unlink()
            body = {"ok": True}
        else:
            self.fail(f"unexpected CLI call: {argv}")
        return subprocess.CompletedProcess(argv, 0, json.dumps(body).encode(), b"")

    def run_windows(self):
        argv = ["run.py", str(self.cli), "--platform", "windows", "--suite", "live",
                "--fixture", str(self.fixture)]
        with patch.object(sys, "argv", argv):
            return run.main()

    def successful_walk(self, suite, args, daemon):
        # Exercise the shared lifecycle while skipping the fixture's unrelated UI checks.
        suite.response(["launch", str(self.fixture)])
        daemon.remember()

    def test_success_removes_task_after_daemon_exits_and_then_removes_home(self):
        with patch.object(run, "check_live", side_effect=self.successful_walk):
            self.assertEqual(self.run_windows(), 0)
        self.assertEqual(self.calls, [
            ("status",), ("Preflight",), ("launch", str(self.fixture)), ("open", 71, 10),
            ("status",), ("stop", "--all"), ("exited",), ("Cleanup",), ("close",),
        ])
        self.assertFalse(self.task_exists)
        self.assertFalse(self.work.exists())

    def test_idle_daemon_still_waits_for_task_registration_without_discovery_file(self):
        def walk(suite, args, daemon):
            self.successful_walk(suite, args, daemon)
            self.state.unlink()

        with patch.object(run, "check_live", side_effect=walk):
            self.assertEqual(self.run_windows(), 0)
        self.assertNotIn(("stop", "--all"), self.calls)
        self.assertIn(("exited",), self.calls)
        self.assertIn(("Cleanup",), self.calls)
        self.assertFalse(self.task_exists)
        self.assertFalse(self.work.exists())

    def test_launch_timeout_removes_task_and_keeps_original_failure(self):
        self.launch_fails = True
        self.assertEqual(self.run_windows(), 1)
        self.assertIn("FAIL live display:", self.errors.getvalue())
        self.assertFalse(self.task_exists)
        self.assertFalse(self.work.exists())
        self.assertIn(("open", 71, 10), self.calls)
        self.assertIn(("Cleanup",), self.calls)

    def test_failed_task_removal_preserves_the_home_and_both_failures(self):
        self.launch_fails = self.removal_fails = True
        self.assertEqual(self.run_windows(), 1)
        errors = self.errors.getvalue()
        self.assertIn("FAIL live display:", errors)
        self.assertIn("FAIL cleanup of live Windows test home:", errors)
        self.assertIn(str(self.work), errors)
        self.assertTrue(self.task_exists)
        self.assertTrue(self.state.parent.is_dir())
        self.assertEqual(self.calls[-1], ("close",))

    def test_preflight_collision_leaves_task_and_home_untouched(self):
        self.task_exists = True
        self.assertEqual(self.run_windows(), 1)
        self.assertEqual(self.calls, [("status",), ("Preflight",)])
        self.assertTrue(self.task_exists)
        self.assertTrue(self.state.parent.is_dir())

    def test_mac_launch_timeout_stops_only_the_test_session(self):
        def invoke(suite, argv, **kwargs):
            self.calls.append(tuple(argv))
            state = suite.state / "daemon.json"
            if argv[0] == "launch":
                state.touch()
                raise subprocess.TimeoutExpired(argv, 60)
            self.assertEqual(argv, ["stop"])
            self.assertTrue(state.is_file())
            return subprocess.CompletedProcess(argv, 0, b'{"ok": true}', b"")

        argv = ["run.py", str(self.cli), "--platform", "macos", "--suite", "live",
                "--fixture", str(self.fixture)]
        with patch.object(sys, "argv", argv), patch.object(run.Suite, "invoke", new=invoke):
            self.assertEqual(run.main(), 1)
        self.assertEqual(self.calls, [("launch", str(self.fixture)), ("stop",)])
        self.assertIn("FAIL live display:", self.errors.getvalue())


if __name__ == "__main__":
    unittest.main()
