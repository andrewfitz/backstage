"""Deliver exact E3 grants to the pinned ARM recovery clone."""

import argparse
import base64
from dataclasses import dataclass
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import time
from types import SimpleNamespace
from uuid import UUID

from e3_qmp import private_path, prove_local, read_request, require, signature, timely


HELPER = Path(__file__).with_name("e3_qmp.py")
HELPER_HASH = "3a38982529193416c73587250003a56affb1a127334d1a24711b4663e633919b"
REMOTE = Path(__file__).with_name("e3_courier_guest.ps1")
REMOTE_HASH = "4db392fcffa78cd1869a48d58f689cfb02cdf3715ffd7a2499bd14a566f7103d"
POWERSHELL = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
ACTIONS = ("focus-sink", "cross-baseline", "return-origin", "cross-guarded")
SLOT = {"x": -1920, "y": -1079, "width": 1920, "height": 1080}
ORIGIN = [0, 0]
DESTINATION = [-1, 0]


@dataclass(frozen=True)
class OperatorRoute:
    bundle: Path
    disk: Path
    socket: Path
    uuid: UUID
    name: str
    pid: int
    ssh_wrapper: Path
    ssh_wrapper_sha256: str

    def verify_wrapper(self):
        private_path(self.ssh_wrapper, False)
        with self.ssh_wrapper.open("rb") as source:
            info = os.fstat(source.fileno())
            body = source.read(65_537)
        current = self.ssh_wrapper.lstat()
        require(0 < len(body) <= 65_536 and stat.S_ISREG(info.st_mode)
                and info.st_uid == os.getuid() and info.st_mode & 0o7100 == 0o100
                and (info.st_dev, info.st_ino, info.st_mode) == (current.st_dev, current.st_ino, current.st_mode)
                and hashlib.sha256(body).hexdigest() == self.ssh_wrapper_sha256,
                "the exact operator SSH wrapper is unavailable or differs from its independent SHA-256 pin")

    def scope(self, evidence, seal_key):
        return SimpleNamespace(evidence=evidence, seal_key=seal_key, bundle=self.bundle,
                               disk=self.disk, socket=self.socket, uuid=self.uuid,
                               name=self.name, pid=self.pid)


def read_route(pin):
    private_path(pin, False)
    with pin.open("rb") as source:
        payload = source.read(16_385)
    require(0 < len(payload) <= 16_384, "invalid operator route record size")
    return parse_route(json.loads(payload), live=True)


def parse_route(data, *, live):
    fields = {"bundle", "disk", "socket", "vmUuid", "nonce", "launcherPid", "sshWrapper", "sshWrapperSha256"}
    require(type(data) is dict and set(data) == fields and type(data["launcherPid"]) is int
            and 0 < data["launcherPid"] < 2**31
            and all(type(data[field]) is str for field in fields - {"launcherPid"})
            and re.fullmatch("[0-9a-f]{12}", data["nonce"])
            and re.fullmatch("[0-9a-f]{64}", data["sshWrapperSha256"]), "invalid operator route record")
    vm = UUID(data["vmUuid"])
    require(vm.int != 0, "invalid pinned VM UUID")
    bundle, disk, endpoint, wrapper = (Path(data[field]) for field in ("bundle", "disk", "socket", "sshWrapper"))
    require(all(path.is_absolute() and path.resolve(strict=True) == path
                for path in (bundle, disk, wrapper))
            and endpoint.is_absolute() and endpoint.resolve(strict=live) == endpoint,
            "operator route paths must be absolute and canonical")
    app_group = Path.home() / "Library/Group Containers/WDNLXAD4W8.com.utmapp.UTM"
    require(bundle.suffix == ".utm" and bundle.is_dir() and disk.suffix == ".qcow2"
            and disk.is_file() and disk.is_relative_to(bundle / "Data")
            and endpoint.parent == app_group.resolve(strict=True)
            and endpoint.name == f'e3-{data["nonce"]}.qmp', "operator route does not name the exact UTM clone and monitor")
    route = OperatorRoute(bundle, disk, endpoint, vm, f'backstage-e3-{data["nonce"]}',
                          data["launcherPid"], wrapper, data["sshWrapperSha256"])
    route.verify_wrapper()
    if not live:
        return route
    try:
        name, _, _ = prove_local(route)
    except subprocess.SubprocessError as error:
        raise ValueError("cannot prove the exact local UTM launcher and open disk") from error
    require(name == route.name, "independently pinned QEMU run name differs from the active clone")
    return route


def verify_qmp_helper():
    require(hashlib.sha256(HELPER.read_bytes()).hexdigest() == HELPER_HASH,
            "QMP helper differs from the approved sealed build")


def encode(value):
    return base64.b64encode(value).decode("ascii")


def decode(value):
    return base64.b64decode(value, validate=True)


def save(path, contents):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "wb") as output:
        output.write(contents)
        output.flush()
        os.fsync(output.fileno())


class GuestPollTimeout(TimeoutError):
    """An isolated timeout in a read-only protected courier exchange."""


class Guest:
    def __init__(self, run, script, evidence, route):
        self.run = run
        self.evidence = evidence
        self.route = route
        self.script = encode(script).encode("ascii")
        loader = (
            "$ErrorActionPreference='Stop';"
            "$source=[Console]::ReadLine();"
            "if (!$source -or $source.Length -gt 20000) { throw 'Unexpected courier bootstrap.' };"
            "$text=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($source));"
            "& ([scriptblock]::Create($text))"
        )
        self.argv = [str(route.ssh_wrapper), POWERSHELL, "-NoLogo", "-NoProfile", "-NonInteractive",
                     "-EncodedCommand", encode(loader.encode("utf-16le"))]

    def call(self, verb, timeout, **payload):
        self.route.verify_wrapper()
        request = json.dumps(dict(payload, verb=verb, run=self.run)).encode("ascii")
        try:
            process = subprocess.run(self.argv, input=self.script + b"\n" + request + b"\n",
                                     capture_output=True, timeout=timeout)
        except subprocess.TimeoutExpired as error:
            action = payload.get("action", "installer completion")
            message = f"pinned guest courier {verb} timed out for {action}"
            if verb in ("request", "final"):
                raise GuestPollTimeout(message) from error
            raise ValueError(message) from error
        if process.returncode:
            save(self.evidence / f"guest-{verb}.stderr.txt", process.stderr[:65536])
        require(process.returncode == 0, f"pinned guest courier {verb} failed")
        require(len(process.stdout) <= 2_000_000, "oversized guest courier response")
        value = json.loads(process.stdout)
        require(isinstance(value, dict), "invalid guest courier response")
        return value


def wait_for(guest, verb, seconds, expected, evidence=None, **payload):
    require(verb in ("request", "final"), "only read-only courier polling can be retried")
    deadline = time.monotonic_ns() + int(seconds * 1_000_000_000)
    while (remaining := deadline - time.monotonic_ns()) > 0:
        try:
            response = guest.call(verb, timeout=min(remaining / 1_000_000_000, 19), **payload)
        except GuestPollTimeout:
            continue
        if time.monotonic_ns() >= deadline:
            break
        if response["state"] == expected:
            return response
        if response["state"] == "controller-stopped" and evidence is not None:
            save(evidence / "terminal-control.jsonl", decode(response["control"]))
            save(evidence / "terminal-control.stderr.txt", decode(response["stderr"]))
            raise ValueError(f"native controller stopped before {payload['action']}; logs retained")
        require(response["state"] == "pending", f"guest stopped before {payload.get('action', verb)}")
    raise ValueError(f"deadline expired waiting for {payload.get('action', verb)}")


def check_control(raw, request):
    rows = [json.loads(line) for line in raw.split(b"\n")[:-1] if line]
    slot = [row for row in rows if row["event"] == "slot-ready"]
    require(len(slot) == 1 and slot[0]["run_nonce"] == request["runNonce"]
            and slot[0]["bounds"] == request["slotBounds"] == SLOT
            and type(slot[0]["fixture_pid"]) is int and slot[0]["fixture_pid"] > 0,
            "signed request differs from the exact live controller slot")
    if request["action"] == "focus-sink":
        focus = request["focus"]
        require(focus["origin"] == ORIGIN and focus["destination"] == DESTINATION
                and focus["primaryBounds"] == [0, 0, 1024, 768],
                "signed focus request points outside planned geometry")
        require(focus["foregroundObserved"] is True and focus["fallbackClientPoint"] is None,
                "owned sink needs manual focus fallback; no input or grant sent")
        return
    require(request["origin"] == ORIGIN, "crossing origin differs from the independently pinned point")
    native = {
        "cross-baseline": ("baseline-armed", {"x": 0, "y": 0}),
        "return-origin": ("baseline-crossing", {"x": -1, "y": 0}),
        "cross-guarded": ("armed", {"trial": 1}),
    }
    event, fields = native[request["action"]]
    require(any(row["event"] == event and all(row.get(k) == v for k, v in fields.items())
                for row in rows), "live native controller has not reached the requested phase")
    if request["action"] != "cross-baseline":
        require(request["destination"] == DESTINATION, "signed destination differs from the host pin")


def compare_final(guest, evidence, installer_run, nonce):
    final = wait_for(guest, "final", 125, "final")
    report_bytes = decode(final["report"])
    save(evidence / "installer-result.json", report_bytes)
    runner_bytes = decode(final["runner"]) if final["runner"] else None
    if runner_bytes:
        save(evidence / "guest-runner-result.json", runner_bytes)
    report = json.loads(report_bytes)
    require(report["runId"] == installer_run and report["phase"] == "complete"
            and report["ok"] is True and report["exerciseProcessExit"] == "verified"
            and report["cleanupErrors"] == [], "protected installer did not confirm driver and task cleanup")
    runner = json.loads(runner_bytes)
    require(runner["commissioned"] is True and runner["cleanupVerified"] is True,
            "guest runner did not confirm native commissioning and topology cleanup")
    for action in ACTIONS:
        actual = decode(final["receipts"][action])
        expected = (evidence / "host-receipts" / f"{nonce}-{action}.json").read_bytes()
        save(evidence / "guest-receipts" / f"{action}.receipt.json", actual)
        claim = (evidence / "claims" / f"{nonce}-{action}").read_text().strip()
        require(actual == expected and json.loads(expected)["requestSignature"] == claim,
                f"{action} final guest receipt differs from the durable host receipt or claim")


def courier(guest, options, invoke=subprocess.run):
    evidence = options.evidence
    evidence.mkdir(mode=0o700)
    private_path(evidence, True)
    for directory in ("requests", "claims", "host-receipts", "guest-receipts"):
        (evidence / directory).mkdir(mode=0o700)
    pinned = SimpleNamespace(seal_key=options.seal_key, claims=evidence / "claims",
                             receipts=evidence / "host-receipts", uuid=options.uuid, pid=options.pid)
    motion = evidence / "motion-pin.json"
    installer_run = None
    nonce = None
    for action in ACTIONS:
        response = wait_for(guest, "request", 165 if action == "focus-sink" else 24,
                            "request", evidence=evidence, action=action)
        raw = decode(response["request"])
        pinned.request = evidence / "requests" / f"{action}.request.json"
        save(pinned.request, raw)
        key, request = read_request(pinned, options.name)
        require(request["action"] == action, "unexpected signed request action")
        status = decode(response["control"])
        save(evidence / "requests" / f"{action}.control.jsonl", status)
        check_control(status, request)
        if not nonce:
            installer_run = response["installerRun"]
            require(re.fullmatch("[0-9a-f]{32}", installer_run), "invalid protected installer run ID")
            nonce = request["runNonce"]
            save(motion, json.dumps(dict(uuid=str(options.uuid), name=options.name,
                                        launcherPid=options.pid, runNonce=nonce,
                                        crossDelta=[-1, 0])).encode("ascii"))
        require(request["runNonce"] == nonce and response["installerRun"] == installer_run,
                "native lease or protected installer changed between grants")
        helper = [sys.executable, str(options.helper), *options.qmp_arguments,
                  "--request", str(pinned.request), "--seal-key", str(pinned.seal_key),
                  "--claims", str(pinned.claims), "--motion-pin", str(motion),
                  "--receipts", str(pinned.receipts)]
        if action == "focus-sink":
            helper.append("--acknowledge-focused-sink")
        timely(request)
        process = invoke(helper, capture_output=True, timeout=5)
        if process.returncode:
            save(evidence / f"qmp-{action}.stderr.txt", process.stderr[:65536])
        require(process.returncode == 0, f"scoped QMP helper refused {action}")
        durable = (pinned.receipts / f"{nonce}-{action}.json").read_bytes()
        answer = json.loads(durable)
        require(process.stdout == durable and answer["requestSignature"] == request["signature"]
                and hmac.compare_digest(answer["signature"], signature(key, b"receipt", answer)),
                "scoped QMP receipt differs from the durable authenticated host record")
        delivery = guest.call("receipt", timeout=8, action=action, installerRun=installer_run,
                              request=encode(raw), receipt=encode(durable),
                              expiresUnixNs=request["expiresUnixNs"])
        require(delivery["state"] == "delivered" and decode(delivery["receipt"]) == durable,
                f"guest did not preserve the exact {action} receipt")
    compare_final(guest, evidence, installer_run, nonce)
    return nonce


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", required=True, help="fresh Backstage-E2-<suffix> on the recovery VM")
    parser.add_argument("--route-pin", required=True, type=Path)
    parser.add_argument("--seal-key", required=True, type=Path)
    parser.add_argument("--evidence", required=True, type=Path)
    args = parser.parse_args()
    try:
        require(re.fullmatch(r"Backstage-E2-[A-Za-z0-9_-]{1,70}", args.run), "invalid exact trial name")
        private_path(args.seal_key, False)
        verify_qmp_helper()
        route = read_route(args.route_pin)
        remote = REMOTE.read_bytes()
        require(hashlib.sha256(remote).hexdigest() == REMOTE_HASH,
                "guest courier differs from the approved sealed build")
        options = route.scope(args.evidence, args.seal_key)
        options.helper = HELPER
        options.qmp_arguments = ["--bundle", str(route.bundle), "--disk", str(route.disk), "--uuid", str(route.uuid),
                                 "--pid", str(route.pid), "--socket", str(route.socket)]
        nonce = courier(Guest(args.run, remote, args.evidence, route), options)
        print(json.dumps({"commissioned": True, "runNonce": nonce, "receiptCount": len(ACTIONS)}))
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        parser.exit(1, f"E3 courier: {error}\n")


if __name__ == "__main__":
    main()
