"""Bounded subprocess and wire evidence for the full E3 cursor-only profile."""

import hashlib
import json
from queue import Full, Queue
import subprocess
import threading
import time


MIB = 1024 * 1024
LINE_BYTES = 64 * 1024
STDERR_BYTES = 256 * 1024
WIRE_BYTES = 64 * MIB
WIRE_RECORDS = 40_004
ROLE_LIMITS = {
    "control": (28 * MIB, 30_006),
    "observer": (20 * MIB, 20_002),
    "events": (10 * MIB, 65_536),
    "sink": (4 * MIB, 65_536),
}


class Evidence:
    def __init__(self, path, max_bytes, max_records=None):
        self.name = path.name
        self.file = path.open("xb")
        self.max_bytes = max_bytes
        self.max_records = max_records
        self.bytes = 0
        self.records = 0 if max_records is not None else None
        self.digest = hashlib.sha256()

    def write(self, data):
        if self.bytes + len(data) > self.max_bytes or (
            self.records is not None and self.records >= self.max_records
        ):
            raise RuntimeError(f"{self.name} exceeded its evidence bound")
        if self.file.write(data) != len(data):
            raise OSError(f"Short evidence write to {self.name}")
        self.file.flush()
        self.bytes += len(data)
        self.digest.update(data)
        if self.records is not None:
            self.records += 1

    def metadata(self):
        return {"bytes": self.bytes, "records": self.records, "sha256": self.digest.hexdigest()}

    def close(self):
        self.file.close()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()


class StreamChild:
    """Retain only handoff records and small summaries while logs stream to disk."""

    def __init__(self, stage, output, name, image, arguments):
        self.name = name
        self.messages = Queue(maxsize=16)
        self.last_record = None
        self.foreground_seen = False
        self.cleanup_reports = []
        self.errors = []
        self.finish_deadline = None
        self.stdin_closed = False
        self.stdout = Evidence(output / f"{name}.jsonl", *ROLE_LIMITS[name])
        try:
            self.stderr = Evidence(output / f"{name}.stderr.txt", STDERR_BYTES)
        except BaseException:
            self.stdout.close()
            raise
        try:
            self.process = subprocess.Popen(
                [str(stage / image), *map(str, arguments)], cwd=stage, stdin=subprocess.PIPE,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )
        except BaseException:
            self.stdout.close()
            self.stderr.close()
            raise
        self.readers = [threading.Thread(target=read, args=(pipe, stream), daemon=True)
                        for read, pipe, stream in (
                            (self.read_stdout, self.process.stdout, self.stdout),
                            (self.read_stderr, self.process.stderr, self.stderr))]
        started = []
        try:
            for reader in self.readers:
                reader.start()
                started.append(reader)
        except BaseException:
            self.process.kill()
            self.process.wait(timeout=5)
            for reader in started:
                reader.join(timeout=3)
            for pipe, stream in ((self.process.stdout, self.stdout), (self.process.stderr, self.stderr)):
                pipe.close()
                stream.close()
            raise

    def accept(self, row):
        event = row.get("event")
        if type(event) is not str:
            raise ValueError("Missing native event name")
        if self.last_record is not None and self.last_record["event"] in ("done", "production-cleanup"):
            if not (self.name == "control" and self.last_record["event"] == "done"
                    and event == "production-cleanup"):
                raise ValueError("Native output followed its terminal record")
        self.last_record = row
        self.foreground_seen |= event == "foreground"
        if event == "production-cleanup" and self.name == "control":
            self.cleanup_reports.append(row.get("data"))
        if self.name in ("control", "observer") or event == "ready":
            try:
                self.messages.put_nowait(row)
            except Full as error:
                raise ValueError("Native handoff queue exceeded its bound") from error

    def read_stdout(self, pipe, stream):
        try:
            with pipe, stream:
                try:
                    while line := pipe.readline(LINE_BYTES + 1):
                        if len(line) > LINE_BYTES or not line.endswith(b"\n"):
                            raise ValueError("Oversized or truncated native JSONL record")
                        stream.write(line)
                        row = json.loads(line)
                        if type(row) is not dict:
                            raise ValueError("Expected native JSON object")
                        self.accept(row)
                except Exception as error:
                    self.errors.append(f"stdout: {error}")
                    while pipe.read(65536):
                        pass
        except Exception as error:
            self.errors.append(f"stdout capture: {error}")

    def read_stderr(self, pipe, stream):
        try:
            with pipe, stream:
                try:
                    while block := pipe.read(8192):
                        stream.write(block)
                except Exception as error:
                    self.errors.append(f"stderr: {error}")
                    while pipe.read(65536):
                        pass
        except Exception as error:
            self.errors.append(f"stderr capture: {error}")

    def check_streams(self):
        if self.errors:
            raise RuntimeError(f"{self.name} evidence reader failed: {self.errors[0]}")

    def send(self, command):
        self.check_streams()
        self.process.stdin.write(command.encode("ascii") + b"\n")
        self.process.stdin.flush()

    def join_readers(self, deadline):
        for reader in self.readers:
            reader.join(max(0, deadline - time.monotonic()))
        return not any(reader.is_alive() for reader in self.readers)

    def join(self, timeout):
        code = self.process.wait(timeout=timeout)
        if not self.join_readers(time.monotonic() + 3):
            raise RuntimeError(f"{self.name} evidence streams did not drain")
        self.check_streams()
        if code != 0 or not self.messages.empty():
            raise RuntimeError(f"{self.name} exited with {code} or left unread handoff records")

    def begin_finish(self, deadline):
        if not self.stdin_closed:
            self.finish_deadline = deadline
            self.stdin_closed = True
            try:
                self.process.stdin.close()
            except Exception as error:
                self.errors.append(f"close stdin: {error}")

    def finish(self):
        forced = False
        self.begin_finish(time.monotonic() + 34)
        try:
            try:
                self.process.wait(timeout=max(0, self.finish_deadline - time.monotonic()))
            except subprocess.TimeoutExpired:
                forced = True
                self.process.kill()
                self.process.wait(timeout=5)
        except Exception as error:
            self.errors.append(f"join process: {error}")
        joined = self.join_readers(time.monotonic() + 3)
        if not joined:
            self.errors.append("evidence streams did not drain")
        return {"name": self.name, "exit": self.process.returncode, "errors": list(self.errors),
                "joined": joined and self.process.returncode is not None, "forced": forced}

    def metadata(self):
        return {stream.name: stream.metadata() for stream in (self.stdout, self.stderr)}
