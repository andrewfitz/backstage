"""Exercise exact-scope Windows launch refusals, environment, crash, and handoff."""

from __future__ import annotations

import json
from pathlib import Path
import shutil
import subprocess
from uuid import uuid4

from e9 import display_outputs, encloses
from probe_support import ProbeSuite, fixture_record, gate, require
from support import ProcessWait, SuiteSkip

SECRET_NAME = "PHASE2_DISPOSABLE_API_KEY"
CONTROL_NAME = "BACKSTAGE_PHASE2_CONTROL"


class Phase2Suite(ProbeSuite):
    def __init__(self, **kwargs):
        super().__init__(**kwargs)
        self.secret = f"backstage-phase2-{uuid4().hex}"
        # The disposable runner does not forward ordinary shell credentials to
        # test processes. Only the selected launch CLI receives the sentinel.
        baseline = {
            "APPDATA", "COMSPEC", "HOME", "LOCALAPPDATA", "PATH", "SYSTEMDRIVE", "SYSTEMROOT",
            "TEMP", "TMP", "USERPROFILE", "WINDIR", "XDG_CONFIG_HOME",
        }
        self._env = {key: value for key, value in self._env.items()
                     if key.upper() in baseline or key.upper().startswith("BACKSTAGE_")}
        self._direct_daemons = []
        self._documents = []

    def _record(self, event, **fields):
        fields = {key: item.replace(self.secret, "[fixture sentinel]") if isinstance(item, str) else item
                  for key, item in fields.items()}
        super()._record(event, **fields)

    def command(self, *argv, **kwargs):
        if argv and argv[0] == "stop":
            require(self.online_daemon() is not None, "cleanup would stop an unowned daemon")
        try:
            result = super().command(*argv, **kwargs)
        except (AssertionError, OSError, subprocess.TimeoutExpired) as error:
            if self.secret in str(error):
                raise AssertionError("the caller-only sentinel reached CLI diagnostics") from None
            raise
        require(not any(self.secret.encode() in stream for stream in (result.stdout, result.stderr)),
                "the caller-only sentinel reached CLI output")
        return result

    def preflight(self):
        self._daemon_image = self.cli.with_name("backstage-tray.exe").resolve(strict=True)
        super().preflight()

    def daemon_status(self):
        status = self._status()
        require(status.get("ok") is True and Path(status["home"]).resolve() == self.home,
                "daemon status did not authenticate the fresh alternate home")
        return status

    def start_direct(self, name):
        require(self._daemon.verified and self.daemon_status()["daemon"] is None,
                "another live daemon owns the alternate home")
        image = self.cli.with_name("backstage-tray.exe").resolve(strict=True)
        require(image == self._daemon_image,
                "daemon image changed since disposable home preflight")
        prefix = self.output / name
        with prefix.with_suffix(".stdout").open("xb") as stdout, prefix.with_suffix(".stderr").open("xb") as stderr:
            child = subprocess.Popen(
                (str(image), "--home", str(self.home)),
                cwd=self.output,
                env=self._env,
                stdin=subprocess.DEVNULL,
                stdout=stdout,
                stderr=stderr,
                creationflags=subprocess.CREATE_NO_WINDOW,
            )
        self._direct_daemons.append(child)

        def ready():
            require(child.poll() is None, f"{name} exited before serving its alternate home")
            result = self.daemon_status()
            daemon = result["daemon"]
            if daemon is None:
                return None
            require(daemon["pid"] == child.pid, "the alternate home reported an unexpected daemon PID")
            self._daemon.remember()
            return result

        return child, self.eventually(ready, "the directly owned daemon's authenticated IPC")

    def online_daemon(self):
        daemon = self.daemon_status()["daemon"]
        if daemon is None:
            return None
        return next((process for process in self._direct_daemons
                     if process.pid == daemon["pid"] and process.poll() is None), None)

    def crash(self, child):
        require(self.online_daemon() is child,
                "the exact daemon launched by this test must still own the alternate home")
        # Popen terminates via its original process handle on Windows.
        child.kill()
        exit_code = child.wait(timeout=10)
        require(exit_code != 0, "the daemon did not exit with a crash status")
        self._record("daemon-crash", pid=child.pid, exitCode=exit_code)

    def records(self, label):
        directory = self.output / f"{label}-receipts"
        directory.mkdir()
        self._documents.append(directory)
        return directory

    def launch_document(self, label, *, display=None, with_sentinel=False):
        require(self.online_daemon() is not None, "the test daemon is unavailable before launch")
        image = self.image(label)
        records = self.records(label)
        options = []
        if display is not None:
            options.extend(("--display", display))
        if with_sentinel:
            options.extend(("--env", f"{CONTROL_NAME}=control"))
        if with_sentinel:
            self._env[SECRET_NAME] = self.secret
        try:
            result = self.json("launch", image, "--mode", "display", "--no-hook", *options,
                               "--", "--disposable-guest", "phase2", records, timeout=60)
        finally:
            self._env.pop(SECRET_NAME, None)
        require(result.get("ok") is True and result.get("mode") == "display"
                and result.get("containment") == "best-effort" and result.get("launchTier") == "best-effort",
                "expected an explicit best-effort display launch")
        require(self.online_daemon() is not None, "the test daemon is unavailable after launch")
        pid, slot = result.get("pid"), result.get("display")
        require(type(pid) is int and 0 < pid <= 0xFFFFFFFF, "launch returned an invalid fixture PID")
        require(type(slot) is int and 1 <= slot <= 8 and (display is None or slot == display),
                "fixture launch did not report the requested owned slot")
        receipt = fixture_record(records, "phase2", "entry", pid)
        birth = receipt.get("birth")
        require(type(birth) is int and birth > 0, "fixture did not report its process creation time")
        states = json.loads((self.home / "apps.json").read_text(encoding="utf-8"))
        matching = [app for app in states if app.get("pid") == pid
                    and app.get("birth") == birth and Path(app["exe"]).resolve() == image]
        require(len(matching) == 1 and matching[0].get("owner") == {"agent": self.session_id("a")}
                and matching[0].get("mode") == "display" and matching[0].get("display") == slot,
                "the alternate home has no exact persisted ownership for this fixture")
        tracked = ProcessWait(pid, birth)
        self._processes.append(tracked)
        require(not tracked.exited(), "the exact registered fixture already exited")
        return records, receipt, tracked, slot

    def assert_secret_absent(self):
        signatures = (self.secret.encode(), self.secret.encode("utf-16-le"))
        known = [*self.output.glob("*.stdout"), *self.output.glob("*.stderr")]
        for path in (*self.home.rglob("*"), *known):
            if path.is_symlink() or not path.is_file():
                continue
            require(path.resolve().is_relative_to(self.output), "evidence points outside the alternate run")
            with path.open("rb") as stream:
                # Failed runs can contain a large log. Do not load it into memory.
                previous = b""
                while chunk := stream.read(65536):
                    block = previous + chunk
                    require(not any(signature in block for signature in signatures),
                            f"caller-only sentinel reached evidence file {path.relative_to(self.output)}")
                    previous = block[-len(signatures[1]):]

    def cleanup(self):
        try:
            for records in self._documents:
                (records / "stop").touch(exist_ok=True)
            if self._daemon.verified:
                status = self.daemon_status()
                state = self.home / "daemon.json"
                if status["daemon"] is None and state.is_file():
                    stale = json.loads(state.read_text(encoding="utf-8"))
                    require(any(proc.pid == stale.get("pid") and proc.poll() is not None
                                for proc in self._direct_daemons),
                            "the alternate home's stale discovery record is unowned")
                    # If a failure interrupted the crash test, recover only the
                    # stale record left by one of our exited process handles.
                    self.start_direct("cleanup-daemon")
            super().cleanup()
        finally:
            for child in self._direct_daemons:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=10)


def check_refusals(suite):
    alias = suite.output / "chrome.exe"
    shutil.copyfile(suite.fixture, alias)
    records = suite.records("forwarder")
    targets = ((f"BackstageProbe_{uuid4().hex}!App", "packaged apps require isolated mode", ()),
               (alias, "known to forward", ("--", "--disposable-guest", "phase2", records)))
    for target, text, arguments in targets:
        result = suite.json("launch", target, "--mode", "display", "--no-hook", *arguments, expected=1)
        require(result.get("ok") is False and result.get("needs") == "isolated"
                and text in result.get("error", "").lower() and "pid" not in result,
                f"expected a target-specific prelaunch refusal for {target}")
        require(suite.json("list", "--all")["apps"] == [], "refusal registered an app")
    require(not any(records.iterdir()), "known-forwarder alias reached the fixture entrypoint")
    require(not any((suite.home / "logs").glob("launch-*.log")), "refusal reached launch log creation")
    return records


def monitor_sample(records, entry, phase, predicate):
    gate(records, phase)
    sample = fixture_record(records, "phase2", phase, entry["pid"])
    require(sample.get("birth") == entry["birth"]
            and type(sample.get("hwnd")) is int and sample["hwnd"] > 0
            and sample.get("visible") is True
            and sample.get("unsavedEditPresent") is True
            and sample.get("diskDocumentUnchanged") is True
            and predicate(sample), f"invalid document and placement observation at {phase}: {sample}")
    return sample


def measure(suite, pixel):
    daemon, status = suite.start_direct("original-daemon")
    driver = status.get("driver", {})
    if driver.get("available") is not True or driver.get("suspended") is not False:
        raise SuiteSkip(f"display backend did not report qualified availability: {driver.get('reason')}")
    physical = display_outputs(pixel)
    refused = check_refusals(suite)
    _, managed, managed_exit, slot = suite.launch_document("managed")
    records, document, document_exit, _ = suite.launch_document("handoff", display=slot, with_sentinel=True)
    require(document.get("callerSecretPresent") is False and document.get("explicitEnvPresent") is True,
            "the fixture received the caller-only sentinel or missed the explicit --env control")
    suite.assert_secret_absent()

    # A launch may return before the tracker handles its first reveal.
    suite.eventually(lambda: suite.json("windows", "--pid", document["pid"]).get("windows"),
                     "the qualified tracker to reveal the fixture on its hidden monitor")
    attached = display_outputs(pixel)
    added = set(attached) - set(physical)
    require(len(added) == 1 and all(attached.get(name) == rect for name, rect in physical.items()),
            "expected one new Backstage output and stable original user outputs")
    hidden = attached[next(iter(added))]
    require(all(hidden[2] <= rect[0] or rect[2] <= hidden[0] or hidden[3] <= rect[1]
                or rect[3] <= hidden[1] for rect in physical.values()),
            "the new Backstage output overlaps an original user output")

    def hidden_position(row):
        return (row.get("primary") is False and tuple(row.get("monitor", ())) == hidden
                and encloses(hidden, row["rect"]))

    def primary_position(row):
        monitor = tuple(row.get("monitor", ()))
        return row.get("primary") is True and monitor in physical.values() and encloses(monitor, row["rect"])

    before = monitor_sample(records, document, "before-handoff", hidden_position)
    result = suite.json("show", "--pid", document["pid"])
    require(result.get("ok") is True, "the owned document handoff failed")
    after = monitor_sample(records, document, "after-handoff", primary_position)
    require(display_outputs(pixel) == attached, "output topology changed during handoff")
    require(before["hwnd"] == after["hwnd"], "handoff replaced the original window")
    pid_set = {app["pid"] for app in suite.json("list", "--all")["apps"]}
    require(pid_set == {managed["pid"]} and not managed_exit.exited() and not document_exit.exited(),
            "handoff did not release only the exact document")
    suite.crash(daemon)
    suite.eventually(managed_exit.exited, "the still-managed job process to exit after daemon crash")
    require(not document_exit.exited() and suite.daemon_status()["daemon"] is None,
            "the handed-off fixture exited, or an unexpected daemon owns the test home")
    survived = monitor_sample(records, document, "after-crash", primary_position)
    after_crash = display_outputs(pixel)
    require(all(after_crash.get(name) == rect for name, rect in physical.items()),
            "the fixture survived but the original user outputs changed during the crash")
    require(survived["hwnd"] == before["hwnd"] and not document_exit.exited(),
            "the original unsaved window did not survive the daemon crash")

    suite.start_direct("replacement-daemon")
    require(suite.json("list", "--all")["apps"] == [], "the restarted daemon retained stale registry ownership")
    require(json.loads((suite.home / "apps.json").read_text(encoding="utf-8")) == [],
            "the restarted daemon did not persist removal of the stale process")
    require(not any(refused.iterdir()), "known-forwarder alias reached its entrypoint after refusal")
    suite.assert_secret_absent()
    return {"status": "passed", "physicalOutputsBeforeLaunch": physical,
            "handoff": [before, after, survived], "managedProcess": managed,
            "callerSecretAbsent": True, "packagedAndKnownForwarderRefused": True}
