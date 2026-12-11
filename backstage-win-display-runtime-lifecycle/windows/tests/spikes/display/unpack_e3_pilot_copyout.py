"""Verify and unpack the fixed E3 cursor-pilot evidence courier."""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import re
import tempfile


LIMITS = {
    "protected-result.json": 2 * 1024 * 1024,
    "baseline-raw-input.json": 64 * 1024,
    "loopback-ready.json": 8 * 1024,
    "result.json": 64 * 1024,
    "loopback-wire.jsonl": 512 * 1024,
    "control.jsonl": 512 * 1024,
    "observer.jsonl": 512 * 1024,
    "events.jsonl": 512 * 1024,
    "sink.jsonl": 512 * 1024,
}


def require(valid, message):
    if not valid:
        raise ValueError(message)


def unique(pairs):
    value = {}
    for key, item in pairs:
        require(key not in value, "Duplicate E3 copyout field")
        value[key] = item
    return value


def unpack(data, mode, phase, nonce):
    require(phase != "guarded" or mode in ("Ready", "Status"),
            "Full guarded copyout uses the manifest and chunk reader")
    require(re.fullmatch(r"[0-9a-f]{32}", nonce), "Invalid host operator nonce")
    match = re.fullmatch(rb"E3-PILOT-EVIDENCE ([A-Za-z0-9+/]+={0,2})\r?\n?", data)
    require(match, "Expected exactly one E3 pilot courier record")
    outer = json.loads(base64.b64decode(match[1], validate=True), object_pairs_hook=unique)
    require(outer.keys() == {"mode", "phase", "operatorNonce", "files"} and
            (outer["mode"], outer["phase"], outer["operatorNonce"]) == (mode, phase, nonce),
            "Pilot copyout identity differed")
    names = {
        "Ready": {"loopback-ready.json"},
        "Status": {"protected-result.json"},
        "Joined": set(LIMITS) - (set() if phase == "baseline" else {"baseline-raw-input.json"}),
        "Diagnostic": set(LIMITS) - (set() if phase == "baseline" else {"baseline-raw-input.json"}),
    }[mode]
    shared = outer["files"].keys()
    require(({"protected-result.json"} <= shared <= names if mode == "Diagnostic" else shared == names),
            "Unexpected E3 copyout filenames")
    result = {}
    for name, record in outer["files"].items():
        require(record.keys() == {"base64", "sha256"} and
                len(record["base64"]) <= ((LIMITS[name] + 2) // 3) * 4,
                "Invalid pilot copyout member")
        raw = base64.b64decode(record["base64"], validate=True)
        require(0 < len(raw) <= LIMITS[name] and hashlib.sha256(raw).hexdigest() == record["sha256"],
                "Pilot copied bytes exceed their bound or have a different SHA-256")
        result[name] = raw
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("Ready", "Status", "Joined", "Diagnostic"))
    parser.add_argument("phase", choices=("baseline", "guarded-smoke", "guarded"))
    parser.add_argument("operator_nonce")
    parser.add_argument("record", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    require(not args.output.exists(), "Expected a fresh copyout directory")
    cap = 10 * 1024 * 1024
    with args.record.open("rb") as source:
        data = source.read(cap + 1)
    require(len(data) <= cap, "Copyout record exceeded its bound")
    files = unpack(data, args.mode, args.phase, args.operator_nonce)
    with tempfile.TemporaryDirectory(dir=args.output.parent) as temporary:
        pending = Path(temporary) / "received"
        pending.mkdir(mode=0o700)
        for name, raw in files.items():
            path = pending / name
            path.write_bytes(raw)
            path.chmod(0o600)
        pending.rename(args.output)


if __name__ == "__main__":
    main()
