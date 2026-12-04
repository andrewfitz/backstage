"""Exercise live runner cleanup without starting a Windows or Mac daemon."""

from contextlib import ExitStack, redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path
import struct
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

    def run_windows(self, mode="display"):
        argv = ["run.py", str(self.cli), "--platform", "windows", "--suite", "live",
                "--mode", mode, "--fixture", str(self.fixture)]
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

    def test_failed_work_removal_reports_failure_after_task_cleanup(self):
        with patch.object(run, "check_live", side_effect=self.successful_walk), patch.object(
            run.shutil, "rmtree", side_effect=OSError("directory is busy")
        ):
            self.assertEqual(self.run_windows(), 1)
        self.assertIn("FAIL removal of live Windows test work directory:", self.errors.getvalue())
        self.assertIn(str(self.work), self.errors.getvalue())
        self.assertFalse(self.task_exists)
        self.assertTrue(self.work.exists())

    def live_fixture(self, mode):
        counter = 0
        value = ""
        selected = False
        menu_open = False
        dialog_open = False
        running = False
        button = {"role": "button", "title": "Increment", "ref": "button",
                  "frame": {"x": 0, "y": 0, "w": 10, "h": 10}}
        edit = {"role": "edit", "title": "Text", "ref": "edit"}
        app = {"pid": 81, "name": "fixture", "session": "conformance-a",
               "path": str(self.fixture), "windows": [], "audio": "off"}

        def invoke(suite, argv, **kwargs):
            nonlocal counter, value, selected, menu_open, dialog_open, running
            verb, *tail = argv
            if verb in {"status", "stop", "launch"}:
                result = self.invoke(suite, argv, **kwargs)
                if verb == "launch":
                    self.assertEqual(tail, [str(self.fixture), "--mode", mode])
                    running = True
                    body = {**app, "log": "",
                            "mode": mode, "modeReason": "", "launchTier": "", "capabilities": {},
                            "dpiAwareness": "", "containment": "full" if mode == "isolated" else "windows"}
                    if mode == "display":
                        body["display"] = 1
                    result.stdout = json.dumps(body).encode()
                return result

            status = 0
            body = {"ok": True, "via": "uia", "delivery": "confirmed"}
            if verb == "list":
                session = (kwargs.get("env") or suite.env)["BACKSTAGE_SESSION"]
                body = {"session": session, "apps": [app] if running and session == app["session"] else []}
            else:
                self.assertEqual(tail[:2], ["--pid", "81"])
                tail = tail[2:]
                if verb == "logs":
                    self.assertEqual(kwargs["env"], {"BACKSTAGE_SESSION": "conformance-b"})
                    status, body = 1, {"ok": False, "error": "another session"}
                elif verb == "wait":
                    title = tail[1]
                    if title.startswith("Counter:"):
                        self.assertEqual(title, f"Counter: {counter}")
                    elif title == "Second Window":
                        self.assertTrue(menu_open)
                    elif title == "Fixture Dialog":
                        self.assertTrue(dialog_open)
                    elif title in {"initial value", "conformance text"}:
                        self.assertEqual(tail[-2:], ["--role", "edit"])
                        self.assertEqual(value, title)
                    else:
                        self.assertEqual(title, "Increment")
                    element = {**edit, "value": value} if tail[-2:] == ["--role", "edit"] else {
                        **button, "title": title,
                    }
                    body = {"ok": True, "element": element, "seconds": 0}
                elif verb == "find":
                    element = {
                        "Increment": button, "Text": edit,
                        "Alpha": {"role": "listitem", "ref": "alpha"},
                        "Open Dialog": {"role": "button", "ref": "dialog"},
                    }[tail[-1]]
                    body = {"pid": 81, "count": 1, "elements": [element]}
                elif verb == "tree":
                    body = {"pid": 81, "elements": [button, edit, {"role": "edit", "ref": "redacted"}]}
                elif verb == "windows":
                    body = {"pid": 81, "windows": [{"title": "Fixture", "ref": "window", "index": 0, "role": "window"}]}
                elif verb == "screenshot":
                    path = Path(tail[1])
                    path.write_bytes(b"\x89PNG\r\n\x1a\n" + b"\0" * 4 + b"IHDR" + struct.pack(">II", 10, 10))
                    body = {"path": str(path), "width": 10, "height": 10,
                            "origin": {"x": 0, "y": 0}, "scale": 1}
                elif verb == "press" and tail == ["dialog"]:
                    dialog_open = True
                elif verb in {"press", "action", "click"}:
                    counter += 1
                elif verb == "set":
                    if tail[1] == "":
                        self.assertEqual(mode, "display")
                    value = tail[1]
                elif verb == "key":
                    self.assertEqual(mode, "isolated")
                    self.assertEqual(tail, ["ctrl+a"])
                    selected = True
                elif verb == "type":
                    value = tail[0] if selected else value + tail[0]
                    body["chars"] = len(tail[0])
                elif verb == "menu":
                    menu_open = True
                elif verb == "quit":
                    running = False
                    body = {"ok": True, "pid": 81}
                else:
                    self.assertEqual(verb, "focus")
            return subprocess.CompletedProcess(argv, status, json.dumps(body).encode(), b"")

        with patch.object(run.Suite, "invoke", new=invoke):
            self.assertEqual(self.run_windows(mode), 0, self.errors.getvalue())
        self.assertFalse(running)
        self.assertFalse(self.task_exists)
        self.assertFalse(self.work.exists())

    def test_live_windows_display_clears_the_field_without_a_modifier(self):
        self.live_fixture("display")

    def test_live_windows_isolated_uses_the_keyboard_to_select_text(self):
        self.live_fixture("isolated")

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
