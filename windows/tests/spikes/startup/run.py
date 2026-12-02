"""Verify cold startup through the exact-home Windows scheduled task."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import mkdtemp
from threading import Barrier
from uuid import uuid4

from jsonschema import Draft202012Validator

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parents[1] / "suites"))
from capture import captured_start
from guest import add_identity_arguments, system_powershell, verify_identity
from support import DisposableDaemon, require

RESULT_SCHEMA = HERE.parents[3] / "spec" / "results" / "results.schema.json"


def validate_result(name, result):
    schema = json.loads(RESULT_SCHEMA.read_text(encoding="utf-8"))
    Draft202012Validator({**schema, "$ref": f"#/$defs/{name}"}).validate(result)


def pid_from(result):
    validate_result("start", result)
    pid = result.get("pid")
    require(result.get("ok") is True and type(pid) is int and pid > 0, f"invalid startup result: {result}")
    return pid


def check_native(observation, *, elevated, pid=None):
    console = observation["consoleSession"]
    caller = observation["caller"]
    require(type(console) is int and 0 < console < 0xFFFFFFFF and
            caller["session"] == observation["callerProcessSession"] == console,
            "the probe must run in the active signed-in console session")
    require(observation["inputDesktop"] == "Default", "the console input desktop is not Default")
    require(caller["elevated"] is elevated and caller["integrity"] == (0x3000 if elevated else 0x2000),
            "the probe must use the expected console token integrity and elevation")
    if pid is not None:
        daemons = observation["daemons"]
        require(len(daemons) == 1 and daemons[0]["pid"] == pid,
                f"expected exactly one live daemon for the disposable home, PID {pid}: {daemons}")
        daemon = daemons[0]
        require(daemon["session"] == console and daemon["user"] == caller["user"]
                and daemon["integrity"] == 0x2000 and daemon["elevated"] is False,
                f"daemon did not use the same console user's unelevated medium token: {daemon}")


def check_prepare_capture(observation, discovery, pid):
    check_native(observation, elevated=False, pid=pid)
    birth = observation["daemons"][0].get("birth")
    require(type(birth) is int and birth > 0
            and discovery.get("pid") == pid and discovery.get("started_at") == birth,
            "the tray observed after captured start is not the discovered process identity")


def check_diagnostics(status, doctor, pid, report):
    for name, result in (("status", status), ("doctor", doctor)):
        validate_result(f"{name}-windows", result)
        daemon = result.get("daemon")
        require(isinstance(daemon, dict) and daemon.get("pid") == pid and result.get("elevated") is False,
                f"{name} disagrees with the native process identity")
        require(result.get("managedApps") == [], f"{name} reported unexpected managed apps")
        report[name] = result
        missing = [field for field in ("console", "guard") if field not in daemon]
        if missing:
            report.setdefault("missingDiagnostics", {})[name] = missing
        if "console" in daemon:
            console = daemon["console"]
            for fact in ("activeUnlockedConsole", "consoleDisplayOn", "sessionDisplayOn"):
                require(isinstance(console, dict) and console.get(fact) is True,
                        f"{name} did not observe {fact}: {console}")
        if "guard" in daemon:
            guard = daemon["guard"]
            require(isinstance(guard, dict) and type(guard.get("qualified")) is bool,
                    f"{name} has no guard qualification fact: {guard}")
            if not guard["qualified"]:
                require(isinstance(guard.get("reason"), str) and guard["reason"],
                        f"{name} has no reason for the unqualified guard")


class SentinelLeak(AssertionError):
    """The caller-only sentinel reached a reply or an owned file."""


def sentinel_signatures(sentinel):
    return tuple(sentinel.encode(encoding) for encoding in ("utf-8", "utf-16-le", "utf-16-be"))


def check_sentinel_replies(signatures, replies):
    for response in replies:
        if any(value in response for value in signatures):
            raise SentinelLeak("a test CLI response contained the caller sentinel")


def read_checked_file(output, file, signatures):
    data = file.read_bytes()
    if any(value in data for value in signatures):
        raise SentinelLeak(f"the caller sentinel was persisted in {file.relative_to(output)}")
    return data


def check_sentinel_files(output, signatures):
    for file in output.rglob("*"):
        if file.is_file():
            read_checked_file(output, file, signatures)


def run_pair(command):
    gate = Barrier(2)

    def start():
        gate.wait(timeout=5)
        return command("start")

    with ThreadPoolExecutor(max_workers=2) as executor:
        clients = [executor.submit(start) for _ in range(2)]
        results = [client.result() for client in clients]
    pids = [pid_from(result) for result in results]
    require(pids[0] == pids[1], f"concurrent starts returned different daemon PIDs: {pids}")
    return pids[0], results


def setup(args):
    if args.stage == "prepare":
        require(args.trial is None, "prepare chooses a fresh temporary trial directory")
        trial = Path(mkdtemp(prefix="backstage-startup-")).resolve()
        (trial / "state").mkdir()
        (trial / "profile").mkdir()
        print(f"Trial directory: {trial}", flush=True)
    else:
        require(args.trial is not None, "verify and cleanup need the prepared --trial path")
        trial = args.trial.resolve(strict=True)
        require(trial.name.startswith("backstage-startup-") and (trial / "prepared.json").is_file(),
                "expected a trial directory created by prepare")
    return trial


def run(args):
    require(os.name == "nt", "the live startup probe requires Windows")
    verify_identity(args)
    executable = args.binary.resolve(strict=True)
    require(executable.is_file() and executable.name.lower() == "backstage.exe",
            "supply the trusted test build's backstage.exe")
    tray = executable.with_name("backstage-tray.exe").resolve(strict=True)
    trial = setup(args)
    home = (trial / "state").resolve(strict=True)
    profile = (trial / "profile").resolve(strict=True)
    require(home.parent == profile.parent == trial, "trial state and profile must be local to the trial directory")
    env = {key: value for key, value in os.environ.items() if not key.upper().startswith("BACKSTAGE_")}
    env.update(BACKSTAGE_HOME=str(home), BACKSTAGE_SESSION="native-startup-probe", BACKSTAGE_TRAY="off",
               HOME=str(profile), USERPROFILE=str(profile), APPDATA=str(profile), LOCALAPPDATA=str(profile))
    sentinel = uuid4().hex
    signatures = sentinel_signatures(sentinel)
    replies = []

    def command(verb, *options, check=True):
        command_env = env
        if args.stage == "verify" and verb == "start":
            command_env = env | {"BACKSTAGE_STARTUP_PROBE_SENTINEL": sentinel}
        arguments = [str(executable), verb, *options]
        if verb == "start":
            result = captured_start(arguments, env=command_env, directory=executable.parent, timeout=30)
        else:
            result = subprocess.run(arguments, env=command_env, cwd=executable.parent,
                                    stdin=subprocess.DEVNULL, capture_output=True, timeout=30,
                                    creationflags=subprocess.CREATE_NO_WINDOW, check=False)
        replies.extend((result.stdout, result.stderr))
        value = json.loads(result.stdout)
        require(isinstance(value, dict) and (result.returncode == 0 or not check),
                f"{verb} exited {result.returncode}")
        return value

    def status():
        return command("status")

    def stop():
        return command("stop", "--all")

    def observe(census=False):
        arguments = ["-CallerPid", str(os.getpid())]
        if census:
            arguments.extend(("-Executable", str(tray), "-SuiteHome", str(home)))
        return json.loads(system_powershell(HERE / "Observe-Startup.ps1", *arguments))

    scheduled_tasks = []
    daemon = DisposableDaemon(home, executable, record_task=lambda **value: scheduled_tasks.append(value))
    prepared = trial / "prepared.json"
    report = {"stage": args.stage, "home": str(home), "scheduledTask": scheduled_tasks}
    keep_task = False
    joined = False
    try:
        initial = observe()
        report["initialNative"] = initial
        if args.stage != "cleanup":
            check_native(initial, elevated=args.stage == "verify")
        owner = {"sid": initial["caller"]["user"], "binary": str(executable), "home": str(home)}
        if args.stage != "prepare":
            require(json.loads(prepared.read_text(encoding="utf-8")) == owner,
                    "this user, binary, or home differs from the prepared trial")
        daemon.preflight(status, prepared_task=args.stage != "prepare")
        if args.stage == "prepare":
            report["prepareStart"] = command("start")
            pid = pid_from(report["prepareStart"])
            daemon.remember()
            # The CLI and both capture writers must be gone before this
            # independent census can confirm the same tray is still serving.
            report["prepareNative"] = observe(census=True)
            discovery = json.loads((home / "daemon.json").read_text(encoding="utf-8"))
            check_prepare_capture(report["prepareNative"], discovery, pid)
            keep_task = True
        elif args.stage == "verify":
            require(observe(census=True)["daemons"] == [], "the prepared home already has a tray process")
            pid, report["starts"] = run_pair(command)
            daemon.remember()
            report["native"] = observe(census=True)
            check_native(report["native"], elevated=True, pid=pid)
            # This readable discovery record disappears during daemon shutdown.
            read_checked_file(trial, home / "daemon.json", signatures)
            status_result = status()
            doctor_result = command("doctor", check=False)
            check_sentinel_replies(signatures, replies)
            check_diagnostics(status_result, doctor_result, pid, report)
    except Exception as error:
        report["failure"] = type(error).__name__
        if isinstance(error, SentinelLeak):
            report["sentinelLeaked"] = True
        raise
    finally:
        try:
            if daemon.verified:
                try:
                    daemon.cleanup(status, stop, keep_task=keep_task)
                    joined = True
                    if keep_task:
                        prepared.write_text(json.dumps(owner) + "\n", encoding="utf-8")
                except Exception:
                    if keep_task:
                        daemon.cleanup(status, stop)
                        joined = True
                    raise
        finally:
            daemon.close()
            report_file = trial / f"{args.stage}.json"
            try:
                check_sentinel_replies(signatures, replies)
                if joined:
                    # daemon.lock is an exclusively opened, unwritten marker.
                    # It persists after the owning process exits and is scanned here.
                    check_sentinel_files(trial, signatures)
            except SentinelLeak:
                report["sentinelLeaked"] = True
                raise
            except OSError as error:
                report["sentinelScanFailure"] = type(error).__name__
                raise
            finally:
                if report.get("sentinelLeaked"):
                    report = {"stage": args.stage, "sentinelLeaked": True, "scheduledTask": scheduled_tasks}
                report_file.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    if report.get("missingDiagnostics"):
        print(f"Partial native evidence. Missing provider facts: {report['missingDiagnostics']}")
        return 3
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", choices=("prepare", "verify", "cleanup"))
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--trial", type=Path)
    add_identity_arguments(parser)
    return run(parser.parse_args())


if __name__ == "__main__":
    sys.exit(main())
