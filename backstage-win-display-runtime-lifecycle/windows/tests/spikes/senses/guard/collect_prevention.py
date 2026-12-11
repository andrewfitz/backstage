"""Collect one E8 phase on an externally pinned Windows guest."""

import argparse
import ctypes
from pathlib import Path
import json
import os
from queue import SimpleQueue
import subprocess
import sys
from threading import Thread
from time import monotonic, sleep
from uuid import uuid4

from check import TEST_KEYS, require

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "suites"))
from guest import add_identity_arguments, verify_identity


def clock(name):
    counter = ctypes.c_longlong()
    if not getattr(ctypes.windll.kernel32, name)(ctypes.byref(counter)):
        raise OSError(f"{name} failed")
    return counter.value


def qpc():
    return clock("QueryPerformanceCounter")


def tick32():
    get_tick_count = ctypes.windll.kernel32.GetTickCount
    get_tick_count.restype = ctypes.c_uint32
    return get_tick_count()


def wait_for(description, deadline, condition, running=()):
    while monotonic() < deadline:
        for process in running:
            if process.poll() is not None:
                raise OSError(f"process {process.pid} exited early ({process.returncode})")
        result = condition()
        if result:
            return result
        sleep(0.02)
    raise TimeoutError(f"timed out waiting for {description}")


def lookup(path, predicate):
    # The native recorder may be writing the last JSONL record during this read.
    content = path.read_text(encoding="utf-8-sig")
    for line in content.splitlines(keepends=True):
        if line.endswith("\n"):
            row = json.loads(line)
            if predicate(row):
                return row
    return None


def signal(control, name):
    marker = control / name
    marker.touch(exist_ok=False)
    print(marker, flush=True)


NO_CONSOLE = getattr(subprocess, "CREATE_NO_WINDOW", 0)


def start(path, command, processes):
    with path.open("xb") as output:
        process = subprocess.Popen(
            [str(part) for part in command],
            stdin=subprocess.DEVNULL,
            stdout=output,
            creationflags=NO_CONSOLE,
        )
    processes.append(process)
    return process


def pump(stream, destination, errors):
    try:
        with stream, destination:
            while data := stream.read1(4096):
                destination.write(data)
                destination.flush()
    except OSError as error:
        errors.put(error)


def start_launcher(path, command, processes):
    # The launcher duplicates and explicitly inherits three pipe handles.
    # Regular file handles and a console handle are rejected by the launcher.
    output = path.open("xb")
    try:
        diagnostic = path.with_suffix(".stderr.log").open("xb")
        try:
            process = subprocess.Popen(
                [str(part) for part in command],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                creationflags=NO_CONSOLE,
            )
        except OSError:
            diagnostic.close()
            raise
    except OSError:
        output.close()
        raise

    processes.append(process)
    errors = SimpleQueue()
    workers = tuple(
        Thread(target=pump, args=(stream, destination, errors), daemon=True)
        for stream, destination in ((process.stdout, output), (process.stderr, diagnostic))
    )
    for worker in workers:
        worker.start()
    return process, workers, errors


def finish_launcher_streams(workers, errors):
    for worker in workers:
        worker.join(timeout=5)
        if worker.is_alive():
            raise OSError("fixture launcher stream did not reach EOF")
    if not errors.empty():
        raise OSError("could not save the fixture launcher stream") from errors.get()


def send(process, command):
    process.stdin.write((command + "\n").encode("ascii"))
    process.stdin.flush()


def collect(args):
    verify_identity(args)
    require(2 <= len(args.sequence) <= 200 and all(key in TEST_KEYS for key in args.sequence),
            "use 2 to 200 test letters from asdfjkl")

    mode, sequence = args.mode, args.sequence
    nonce = uuid4().hex
    frequency = clock("QueryPerformanceFrequency")
    directory = args.evidence / mode
    directory.mkdir(parents=True)
    control = args.control / f"{mode}-{nonce}"
    control.mkdir(parents=True)

    fixture_path = directory / "fixture.jsonl"
    keys_path = directory / "keys.jsonl"
    events_path = directory / "events.jsonl"
    processes = []
    launcher_streams = None

    def await_marker(name, running, deadline):
        wait_for(name, deadline, (control / name).is_file, running)

    try:
        fixture, workers, errors = start_launcher(
            fixture_path,
            (args.launcher, "--run-nonce", nonce, "--mode", mode, "--x", args.x, "--y", args.y),
            processes,
        )
        launcher_streams = workers, errors
        fixture_ready = wait_for("fixture ready", monotonic() + 15, lambda:
                                 lookup(fixture_path, lambda row: row["event"] == "ready"),
                                 (fixture,))
        duration = min(500, max(60, 10 * len(sequence) + 20))
        keys = start(keys_path, (args.recorders / "keys.exe", duration + 75, nonce), processes)
        wait_for("key sink ready", monotonic() + 15, lambda:
                 lookup(keys_path, lambda row: row["event"] == "ready"), (keys, fixture))

        signal(control, "focus-sink")
        await_marker("sink-focused", (keys, fixture), monotonic() + 45)
        events = start(events_path, (args.recorders / "events.exe", duration,
                       fixture_ready["fixture_pid"], nonce, keys.pid), processes)
        capture_deadline = monotonic() + duration
        running = (keys, fixture, events)
        event_ready = wait_for("foreground recorder ready", monotonic() + 15, lambda:
                               lookup(events_path, lambda row: row["event"] == "ready"), running)
        require(event_ready["sink_foreground"] is True,
                "the owned sink must be foreground when event recording starts")

        pending = directory / "stimulus.partial"
        with pending.open("x", encoding="utf-8", newline="\n") as trace:
            def record(event, timestamp, **fields):
                row = dict(event=event, qpc=timestamp, run_nonce=nonce,
                           mode=mode, qpc_frequency=frequency, **fields)
                trace.write(json.dumps(row) + "\n")
                trace.flush()

            record("ready", qpc())
            for trial, letter in enumerate(sequence, start=1):
                prefix = f"trial-{trial:03d}"
                signal(control, f"{prefix}-focus-sink")
                await_marker(f"{prefix}-armed", running, capture_deadline)
                fields = {}
                if mode != "baseline":
                    fields["attempt_command_qpc"] = qpc()
                    fields["attempt_command_tick32"] = tick32()
                    send(fixture, f"attempt {trial}")
                    wait_for(f"activation request {trial}", capture_deadline, lambda:
                             lookup(fixture_path, lambda row: row["event"] == "activation_attempt"
                                    and row["attempt_id"] == trial), running)
                sleep(0.25)
                opened = qpc()
                fields["physical_start_tick32"] = tick32()
                signal(control, f"{prefix}-press-{letter}")
                await_marker(f"{prefix}-released", running, capture_deadline)
                # Drain scheduling latency after the operator confirms release.
                sleep(0.1)
                record("physical_key", opened, qpc_end=qpc(), trial=trial,
                       letter=letter, **fields)
            signal(control, "restore-sink")
            await_marker("sink-restored", running, capture_deadline)
            record("done", qpc())

        if events.wait(timeout=duration + 3) != 0:
            raise OSError("event recorder exited unsuccessfully")
        send(fixture, "done")
        fixture_exit = fixture.wait(timeout=10)
        finish_launcher_streams(*launcher_streams)
        launcher_streams = None
        if fixture_exit != 0:
            raise OSError(f"fixture launcher exited with code {fixture_exit}; see fixture.stderr.log")
        if keys.wait(timeout=80) != 0:
            raise OSError("key recorder exited unsuccessfully")
        for path in (keys_path, fixture_path, events_path):
            require(lookup(path, lambda row: row["event"] == "done"),
                    f"{path.name}: recorder did not report successful completion")
        pending.rename(directory / "stimulus.jsonl")
    finally:
        for process in reversed(processes):
            if process.stdin:
                try:
                    process.stdin.close()
                    process.wait(timeout=2)
                except (BrokenPipeError, subprocess.TimeoutExpired):
                    pass
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=10)
        if launcher_streams:
            finish_launcher_streams(*launcher_streams)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=("baseline", "unguarded", "guarded"), required=True)
    parser.add_argument("--sequence", required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--control", type=Path, required=True)
    parser.add_argument("--launcher", type=Path, required=True)
    parser.add_argument("--recorders", type=Path, required=True)
    parser.add_argument("--x", type=int, required=True)
    parser.add_argument("--y", type=int, required=True)
    add_identity_arguments(parser)
    args = parser.parse_args()
    try:
        if os.name != "nt":
            raise OSError("collection requires the signed-in Windows test guest")
        collect(args)
    except (OSError, ValueError, KeyError, subprocess.TimeoutExpired) as error:
        print(f"E8 prevention collection failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
