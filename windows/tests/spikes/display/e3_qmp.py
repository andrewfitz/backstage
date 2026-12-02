"""Inventory a dedicated UTM monitor or send one explicitly scoped pointer move."""

import argparse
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
    qemu_args = [entry["String"] for entry in config["QEMU"]["AdditionalArguments"]]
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
    parser.add_argument("--move-relative", nargs=2, type=int, metavar=("DX", "DY"))
    parser.add_argument("--move-absolute", nargs=2, type=int, metavar=("X", "Y"))
    args = parser.parse_args()
    try:
        name, dev, inode = prove_local(args)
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
                if args.move_absolute is not None or args.move_relative is not None:
                    require((args.move_absolute is None) != (args.move_relative is None),
                            "choose exactly one movement kind")
                    absolute = args.move_absolute is not None
                    values = args.move_absolute if absolute else args.move_relative
                    require(all(0 <= v <= 0x7FFF if absolute else -2000 <= v <= 2000
                                for v in values) and (absolute or any(values)),
                            "pointer movement is outside the commissioning bounds")
                    require(any(device["absolute"] == absolute for device in mice),
                            "QEMU has no pointer device matching the requested movement kind")
                    require(prove_local(args) == (name, dev, inode), "QMP scope changed")
                    events = [{"type": "abs" if absolute else "rel",
                               "data": {"axis": axis, "value": value}}
                              for axis, value in zip(("x", "y"), values)]
                    start = time.monotonic_ns()
                    reply = monitor.request("input-send-event", {"events": events})
                    result.update(move=events, hostMonotonicNs=[start, time.monotonic_ns()],
                                  qmpReply=reply)
        print(json.dumps(result, sort_keys=True))
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"E3 QMP: {error}\n")


if __name__ == "__main__":
    main()
