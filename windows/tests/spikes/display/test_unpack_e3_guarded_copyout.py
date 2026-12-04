import base64
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

import unpack_e3_guarded_copyout as copyout
import unpack_e3_pilot_copyout as pilot_copyout


def framed(marker, body):
    return marker + b" " + base64.b64encode(body) + b"\n"


class GuardedCopyoutTests(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.chunks = self.root / "chunks"
        self.chunks.mkdir()
        self.native = {role: b"{}\n" * 2 if role.endswith("jsonl") else b"{}"
                       for role in copyout.LIMITS}
        self.native["loopback-wire.jsonl"] = b"{}\n" * 40_004
        self.native["control.jsonl"] = b"a" * copyout.PAGE + b"\n{}\n"
        self.native["sink.stderr.txt"] = b""
        self.files = [dict(role=role, size=len(data), sha256=copyout.digest(data),
                           records=data.count(b"\n") if role.endswith("jsonl") else None)
                      for role, data in self.native.items()]
        self.identity = ("a" * 32, "b" * 32, "c" * 32)
        self.manifest_path = self.root / "manifest.out"
        self.manifest = dict(version=1, phase="guarded", operatorNonce=self.identity[0],
                             runId=self.identity[1], runNonce=self.identity[2], files=self.files)
        self.pin = self.write_manifest()
        for index, (role, offset, size) in enumerate(copyout.pages(self.files)):
            data = self.native[role][offset:offset + size]
            record = dict(version=1, manifestSha256=self.pin, role=role, offset=offset, size=size,
                          sha256=copyout.digest(data), base64=base64.b64encode(data).decode("ascii"))
            (self.chunks / f"{index:04d}.chunk").write_bytes(
                framed(b"E3-CURSOR-CHUNK", json.dumps(record).encode())
            )

    def write_manifest(self):
        payload = json.dumps(self.manifest).encode()
        self.manifest_path.write_bytes(framed(b"E3-CURSOR-MANIFEST", payload))
        return copyout.digest(payload)

    def assemble(self):
        raw, files = copyout.read_manifest(self.manifest_path, self.pin, *self.identity)
        output = self.root / "output"
        copyout.assemble(files, raw, self.pin, self.chunks, output)
        return output

    def test_full_guarded_single_record_courier_only_allows_ready_and_status(self):
        for mode, name in (("Ready", "loopback-ready.json"), ("Status", "protected-result.json")):
            with self.subTest(mode=mode):
                data = b'{"sample":true}'
                fields = {"base64": base64.b64encode(data).decode("ascii"), "sha256": copyout.digest(data)}
                body = dict(mode=mode, phase="guarded", operatorNonce=self.identity[0], files={name: fields})
                record = framed(b"E3-PILOT-EVIDENCE", json.dumps(body).encode())
                self.assertEqual(pilot_copyout.unpack(record, mode, "guarded", self.identity[0]), {name: data})
        for mode in ("Joined", "Diagnostic"):
            with self.subTest(mode=mode), self.assertRaisesRegex(ValueError, "manifest and chunk reader"):
                pilot_copyout.unpack(b"", mode, "guarded", self.identity[0])

    def test_exact_pages_and_empty_stderr_are_assembled(self):
        output = self.assemble()
        for role, data in self.native.items():
            self.assertEqual((output / role).read_bytes(), data)
        self.assertEqual(copyout.digest((output / "manifest.json").read_bytes()), self.pin)

    def test_missing_or_swapped_chunk_never_publishes(self):
        first = self.chunks / "0000.chunk"
        first.write_bytes((self.chunks / "0001.chunk").read_bytes())
        with self.assertRaisesRegex(ValueError, "sequential slot"):
            self.assemble()
        self.assertFalse((self.root / "output").exists())
        first.unlink()
        with self.assertRaises(FileNotFoundError):
            self.assemble()
        self.assertFalse((self.root / "output").exists())

    def test_unlisted_role_and_wrong_nonce_are_refused(self):
        with self.assertRaisesRegex(ValueError, "pinned run"):
            copyout.read_manifest(self.manifest_path, self.pin, *self.identity[:2], "1" * 32)
        self.files[-1]["role"] = "..\\secret"
        self.pin = self.write_manifest()
        with self.assertRaisesRegex(ValueError, "conflicting guarded file"):
            self.assemble()

    def test_foreign_chunk_symlink_is_refused(self):
        first = self.chunks / "0000.chunk"
        moved = self.root / "moved"
        first.rename(moved)
        first.symlink_to(moved)
        with self.assertRaisesRegex(ValueError, "physical absolute"):
            self.assemble()
        self.assertFalse((self.root / "output").exists())


if __name__ == "__main__":
    unittest.main()
