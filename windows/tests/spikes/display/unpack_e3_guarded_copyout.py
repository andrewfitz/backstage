"""Verify and assemble only the exact, completed guarded cursor copyout."""

import argparse
import base64
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import stat
from tempfile import TemporaryDirectory

from unpack_e3_pilot_copyout import require, unique


PAGE = 256 * 1024
MIB = 1024 * 1024
LIMITS = {
    "protected-result.json": (2 * MIB, None), "result.json": (64 * 1024, None),
    "loopback-ready.json": (8 * 1024, None), "loopback-wire.jsonl": (64 * MIB, 40_004),
    "control.jsonl": (28 * MIB, 30_006), "observer.jsonl": (20 * MIB, 20_002),
    "events.jsonl": (10 * MIB, 65_536), "sink.jsonl": (4 * MIB, 65_536),
    **{f"{role}.stderr.txt": (PAGE, None) for role in ("control", "observer", "events", "sink")},
}


def digest(data):
    return sha256(data).hexdigest()


def hex_pin(value, digits):
    return type(value) is str and re.fullmatch(f"[0-9a-f]{{{digits}}}", value) is not None


def file_identity(value):
    return (value.st_dev, value.st_ino, value.st_mode, value.st_nlink,
            value.st_size, value.st_mtime_ns, value.st_ctime_ns)


def bounded_file(path, maximum):
    require(path.is_absolute() and path.resolve(strict=True) == path, "expected a physical absolute copyout path")
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as stream:
        before = os.fstat(stream.fileno())
        require(stat.S_ISREG(before.st_mode) and before.st_nlink == 1 and 0 < before.st_size <= maximum,
                "copyout input is nonregular, empty, linked or oversized")
        result = stream.read(before.st_size)
        require(len(result) == before.st_size and stream.read(1) == b"" and
                file_identity(before) == file_identity(os.fstat(stream.fileno())) ==
                file_identity(path.stat(follow_symlinks=False)), "copyout input changed during read")
        return result


def decode_record(data, marker):
    match = re.fullmatch(marker + rb" ([A-Za-z0-9+/]+={0,2})\r?\n?", data)
    require(match is not None, "expected exactly one guarded copyout record")
    content = base64.b64decode(match[1], validate=True)
    record = json.loads(content, object_pairs_hook=unique)
    require(type(record) is dict, "guarded copyout record must be a JSON object")
    return content, record


def read_manifest(path, pin, operator_nonce, run_id, run_nonce):
    raw, manifest = decode_record(bounded_file(path, 8192), b"E3-CURSOR-MANIFEST")
    require(hex_pin(pin, 64) and digest(raw) == pin, "guarded manifest SHA-256 did not match the independent pin")
    require(all(hex_pin(value, 32) for value in (operator_nonce, run_id, run_nonce)), "invalid independent run pins")
    require(set(manifest) == {"version", "phase", "operatorNonce", "runId", "runNonce", "files"} and
            type(manifest["version"]) is int and manifest["version"] == 1 and manifest["phase"] == "guarded" and
            (manifest["operatorNonce"], manifest["runId"], manifest["runNonce"]) == (operator_nonce, run_id, run_nonce),
            "guarded manifest did not match the independently pinned run")
    files = manifest["files"]
    require(type(files) is list and len(files) == len(LIMITS), "guarded manifest omitted a required file")
    raw_total = 0
    for item, (role, (max_bytes, max_records)) in zip(files, LIMITS.items(), strict=True):
        require(type(item) is dict and set(item) == {"role", "size", "records", "sha256"} and
                item["role"] == role and type(item["size"]) is int and 0 <= item["size"] <= max_bytes and
                hex_pin(item["sha256"], 64), "invalid, unordered or conflicting guarded file metadata")
        if max_records is None:
            require(item["records"] is None, "non-JSONL file has a record count")
            if not role.endswith(".stderr.txt"):
                require(item["size"] > 0, "missing guarded metadata file")
        else:
            require(type(item["records"]) is int and 2 <= item["records"] <= max_records and
                    item["size"] >= item["records"], "unexpected guarded native record count")
        if role == "loopback-wire.jsonl":
            require(item["records"] == 40_004, "guarded wire recording is incomplete")
        if item["size"] == 0:
            require(item["sha256"] == digest(b""), "invalid empty guarded stream hash")
        if role.endswith((".jsonl", ".stderr.txt")):
            raw_total += item["size"]
    require(raw_total <= 128 * MIB, "guarded native recording exceeded its aggregate cap")
    return raw, files


def pages(files):
    for item in files:
        for offset in range(0, item["size"], PAGE):
            yield item["role"], offset, min(PAGE, item["size"] - offset)


def read_chunk(path, pin, role, offset, size):
    _, record = decode_record(bounded_file(path, 512 * 1024), b"E3-CURSOR-CHUNK")
    require(set(record) == {"version", "manifestSha256", "role", "offset", "size", "sha256", "base64"} and
            type(record["version"]) is int and record["version"] == 1 and record["manifestSha256"] == pin and
            record["role"] == role and type(record["offset"]) is int and record["offset"] == offset and
            type(record["size"]) is int and record["size"] == size and type(record["base64"]) is str and
            len(record["base64"]) == ((size + 2) // 3) * 4 and hex_pin(record["sha256"], 64),
            "guarded page is incomplete or does not match its pinned sequential slot")
    data = base64.b64decode(record["base64"], validate=True)
    require(len(data) == size and digest(data) == record["sha256"], "guarded page bytes failed their declared hash")
    return data


def assemble(files, manifest, pin, chunks, output):
    require(chunks.is_absolute() and chunks.resolve(strict=True) == chunks and chunks.is_dir(),
            "expected a physical guarded chunks directory")
    require(output.is_absolute() and output.parent.resolve(strict=True) == output.parent and not output.exists(),
            "expected a fresh guarded output directory under a physical parent")
    expected_pages = sum(1 for _ in pages(files))
    with os.scandir(chunks) as items:
        for count, entry in enumerate(items, 1):
            require(count <= expected_pages and re.fullmatch(r"[0-9]{4}\.chunk", entry.name),
                    "unexpected guarded chunks directory entry")
    with TemporaryDirectory(dir=output.parent) as temporary:
        incoming = Path(temporary)
        ordinal = 0
        for item in files:
            role = item["role"]
            checksum = sha256()
            records = 0
            end = b""
            with (incoming / role).open("xb") as target:
                for _, offset, size in pages([item]):
                    data = read_chunk(chunks / f"{ordinal:04d}.chunk", pin, role, offset, size)
                    target.write(data)
                    checksum.update(data)
                    records += data.count(b"\n")
                    end = data[-1:]
                    ordinal += 1
            require(checksum.hexdigest() == item["sha256"], "assembled guarded file failed its full SHA-256")
            if item["records"] is not None:
                require(records == item["records"] and end == b"\n", "assembled guarded JSONL count or final line differs")
        (incoming / "manifest.json").write_bytes(manifest)
        output.mkdir(mode=0o700)
        for item in files:
            os.link(incoming / item["role"], output / item["role"])
        os.link(incoming / "manifest.json", output / "manifest.json")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("plan", "assemble"))
    parser.add_argument("manifest", type=Path)
    parser.add_argument("manifest_sha256")
    parser.add_argument("operator_nonce")
    parser.add_argument("run_id")
    parser.add_argument("run_nonce")
    parser.add_argument("--chunks", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    try:
        raw, files = read_manifest(args.manifest, args.manifest_sha256, args.operator_nonce, args.run_id, args.run_nonce)
        if args.mode == "plan":
            require(args.chunks is None and args.output is None, "plan does not use output paths")
            for index, (role, offset, size) in enumerate(pages(files)):
                print(f"{index:04d}.chunk\t{role}\t{offset}\t{size}")
        else:
            require(args.chunks is not None and args.output is not None, "assemble needs both chunks and output directories")
            assemble(files, raw, args.manifest_sha256, args.chunks, args.output)
    except (OSError, ValueError, TypeError, KeyError, RecursionError) as error:
        parser.exit(1, f"Guarded copyout rejected: {' '.join(str(error).splitlines())[:240]}\n")


if __name__ == "__main__":
    main()
