"""Inventory a dedicated UTM monitor or send one explicitly scoped pointer move."""

import argparse
import hashlib
import hmac
import json
import os
from pathlib import Path
import plistlib
import re
import socket
import stat
import subprocess
import time
from uuid import UUID


def require(value, message):
    if not value:
        raise ValueError(message)


def signature(key, domain, record):
    body = {field: value for field, value in record.items() if field != "signature"}
    payload = json.dumps(body, sort_keys=True, separators=(",", ":")).encode("ascii")
    return hmac.new(key, domain + b"\0" + payload, hashlib.sha256).hexdigest()


def timely(request):
    now = time.time_ns()
    issue = request["issuedUnixNs"]
    end = request["expiresUnixNs"]
    require(type(issue) is int and type(end) is int and end - issue == 13_000_000_000
            and issue <= now < end - 250_000_000,
            "the authenticated request is outside its dispatch window")


def private_path(path, directory):
    require(path.is_absolute() and path.resolve(strict=True) == path,
            "use an absolute private path without symlinks")
    info = path.lstat()
    require(info.st_uid == os.getuid() and info.st_mode & 0o077 == 0
            and (stat.S_ISDIR if directory else stat.S_ISREG)(info.st_mode),
            "private host key or claim directory ownership is invalid")


def read_request(args, name):
    private_path(args.seal_key, False)
    private_path(args.claims, True)
    key = bytes.fromhex(args.seal_key.read_text().strip())
    require(len(key) == 32, "the commissioning key must be 256 bits")
    with args.request.open("rb") as source:
        raw = source.read(16384)
        require(not source.read(1), "oversized commissioning request")
    request = json.loads(raw)
    require(hmac.compare_digest(request["signature"], signature(key, b"request", request))
            and UUID(request["uuid"]) == args.uuid and request["qemuName"] == name
            and request["launcherPid"] == args.pid
            and re.fullmatch("[0-9a-f]{32}", request["runNonce"])
            and re.fullmatch("[0-9a-f]{32}", request["requestId"])
            and request["action"] in ("focus-sink", "cross-baseline", "return-origin", "cross-guarded"),
            "request authentication or exact QMP binding failed")
    timely(request)
    return key, request


def approved_move(request, mice):
    move = request["approvedMove"]
    require(isinstance(move, list) and len(move) == 2, "expected one native pointer vector")
    kind = move[0]["type"]
    require(kind in ("abs", "rel") and any(device["absolute"] == (kind == "abs") for device in mice),
            "QEMU has no pointer device matching the requested movement kind")
    for event, axis in zip(move, ("x", "y"), strict=True):
        require(set(event) == {"type", "data"} and event["type"] == kind
                and set(event["data"]) == {"axis", "value"} and event["data"]["axis"] == axis,
                "invalid authenticated pointer vector")
        value = event["data"]["value"]
        require(type(value) is int and (0 <= value <= 0x7FFF if kind == "abs" else -2000 <= value <= 2000),
                "pointer movement is outside the commissioning bounds")
    require(kind == "abs" or any(event["data"]["value"] for event in move),
            "empty relative movement")
    return move


def claim_request(root, request):
    sequence = ("focus-sink", "cross-baseline", "return-origin", "cross-guarded")
    index = sequence.index(request["action"])
    prefix = request["runNonce"]
    require(not index or (root / f"{prefix}-{sequence[index - 1]}").is_file(),
            "the preceding action was never claimed for this native run")
    claim = root / f'{prefix}-{request["action"]}'
    with claim.open("x", encoding="ascii") as decision:
        decision.write(request["signature"] + "\n")
        decision.flush()
        os.fsync(decision.fileno())


def prove_local(args):
    bundle = args.bundle.resolve(strict=True)
    config = plistlib.loads((bundle / "config.plist").read_bytes())
    require(config["Backend"] == "QEMU" and UUID(config["Information"]["UUID"]) == args.uuid,
            "UTM bundle backend or UUID differs from the supplied pin")
    disk = args.disk.resolve(strict=True)
    require(disk.is_relative_to(bundle / "Data") and disk.suffix == ".qcow2",
            "disk is outside the pinned bundle")
    launcher = subprocess.check_output(["ps", "-p", str(args.pid), "-o", "comm="],
                                       text=True).strip()
    require(launcher == "/Applications/UTM.app/Contents/XPCServices/QEMUHelper.xpc/"
            "Contents/MacOS/QEMULauncher.app/Contents/MacOS/QEMULauncher",
            "the pinned process is not the installed UTM QEMU launcher")
    open_paths = subprocess.check_output(["lsof", "-a", "-Fn", "-p", str(args.pid)],
                                         text=True).splitlines()
    endpoint = args.socket
    require(endpoint.parent.resolve(strict=True) == endpoint.parent
            and re.fullmatch(r"e3-[0-9a-f]{12}\.qmp", endpoint.name),
            "use a dedicated absolute QMP socket")
    parent = endpoint.parent.stat()
    info = endpoint.lstat()
    require(parent.st_uid == info.st_uid == os.getuid()
            and parent.st_mode & 0o077 == 0 and stat.S_ISSOCK(info.st_mode),
            "the QMP socket is outside the private current-user directory")
    name = endpoint.name.removesuffix(".qmp")
    vm_name = "backstage-" + name
    qemu_args = config["QEMU"]["AdditionalArguments"]
    require(type(qemu_args) is list and all(type(entry) is str for entry in qemu_args),
            "invalid UTM QEMU argument list")
    require(qemu_args[-4:] == ["-name", vm_name, "-qmp",
                             "unix:" + endpoint.name + ",server=on,wait=off"],
            "the pinned bundle does not specify the exact private QMP monitor")
    open_names = {Path(row[1:]).name for row in open_paths if row.startswith("n")}
    require(f"n{disk}" in open_paths and endpoint.name in open_names
            and str(args.uuid).upper() + ".spice" in open_names,
            "the launcher does not own the pinned disk, private QMP and clone SPICE listener")
    return vm_name, info.st_dev, info.st_ino


class Monitor:
    def __init__(self, connection, stream):
        self.connection = connection
        self.stream = stream
        self.serial = 0

    def response(self):
        line = self.stream.readline(256 * 1024)
        require(line.endswith(b"\n"), "incomplete QMP response")
        return json.loads(line)

    def request(self, command, arguments=None):
        self.serial += 1
        request = {"execute": command, "id": self.serial}
        if arguments is not None:
            request["arguments"] = arguments
        self.connection.sendall(json.dumps(request).encode("ascii") + b"\n")
        for _ in range(100):
            response = self.response()
            if response.get("id") == self.serial:
                require("return" in response, f"{command} failed: {response}")
                return response["return"]
            require("event" in response, "unexpected QMP response")
        raise ValueError("too many asynchronous QMP messages")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle", required=True, type=Path)
    parser.add_argument("--disk", required=True, type=Path)
    parser.add_argument("--uuid", required=True, type=UUID)
    parser.add_argument("--pid", required=True, type=int)
    parser.add_argument("--socket", required=True, type=Path)
    parser.add_argument("--request", type=Path, help="authenticate and claim one live guest request")
    parser.add_argument("--seal-key", type=Path)
    parser.add_argument("--claims", type=Path)
    parser.add_argument("--acknowledge-focused-sink", action="store_true",
                        help="acknowledge manual restoration to the exact owned sink without QMP input")
    args = parser.parse_args()
    try:
        name, dev, inode = prove_local(args)
        require((args.request is None and args.seal_key is None and args.claims is None
                 and not args.acknowledge_focused_sink)
                or (args.request is not None and args.seal_key is not None and args.claims is not None),
                "live request dispatch requires the private key and claims directory")
        key, request = read_request(args, name) if args.request is not None else (None, None)
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
            connection.settimeout(3)
            connection.connect(str(args.socket))
            # Darwin sys/un.h specifies SOL_LOCAL = 0 and LOCAL_PEERPID = 2.
            require(connection.getsockopt(0, 2) == args.pid,
                    "the connected QMP server is not the pinned launcher")
            after = args.socket.lstat()
            require((after.st_dev, after.st_ino) == (dev, inode), "QMP socket was replaced")
            with connection.makefile("rb") as stream:
                monitor = Monitor(connection, stream)
                greeting = monitor.response()["QMP"]
                monitor.request("qmp_capabilities")
                require(monitor.request("query-name")["name"] == name, "QEMU run name differs")
                status = monitor.request("query-status")
                require(status["running"] is True and status["status"] == "running",
                        "QEMU is not actively running")
                mice = monitor.request("query-mice")
                result = {"name": name, "uuid": str(args.uuid), "launcherPid": args.pid,
                          "status": status, "mouseDevices": mice, "greeting": greeting}
                if request is not None:
                    focus = request["action"] == "focus-sink"
                    require(focus == args.acknowledge_focused_sink,
                            "the owned focus confirmation must be explicitly acknowledged")
                    events = None if focus else approved_move(request, mice)
                    require(prove_local(args) == (name, dev, inode), "QMP scope changed")
                    timely(request)
                    claim_request(args.claims, request)
                    timely(request)
                    dispatched = time.time_ns()
                    start = time.monotonic_ns()
                    reply = None if focus else monitor.request("input-send-event", {"events": events})
                    result.update(move=events, hostMonotonicNs=[start, time.monotonic_ns()],
                                  qmpReply=reply, action=request["action"],
                                  runNonce=request["runNonce"], requestId=request["requestId"],
                                  requestSignature=request["signature"], dispatchedUnixNs=dispatched,
                                  success=True)
                    result["signature"] = signature(key, b"receipt", result)
        print(json.dumps(result, sort_keys=True))
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"E3 QMP: {error}\n")


if __name__ == "__main__":
    main()
