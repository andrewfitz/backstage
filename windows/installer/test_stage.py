import hashlib
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import tomllib
import unittest

from stage import INSTALLER_DIR


VERSION = tomllib.loads((INSTALLER_DIR.parent / "Cargo.toml").read_text())["workspace"]["package"]["version"]
MACHINES = {"x64": 0x8664, "arm64": 0xAA64}
BASE_PAYLOAD = {
    "cli": "backstage.exe",
    "tray": "backstage-tray.exe",
    "stage": "backstage-stage.exe",
    "guard": "backstage-install-guard.exe",
}
UPDATER = "backstage-update.exe"


def pe_fixture(machine, flags=0x0002):
    data = bytearray(64 + 24 + 112)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 60, 64)
    data[64:68] = b"PE\0\0"
    struct.pack_into("<H", data, 68, machine)
    struct.pack_into("<HHH", data, 84, 112, flags, 0x020B)
    return data


class StageUpdaterTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.product = self.root / "product"
        self.product.mkdir()

    def pin(self, name, data):
        (self.product / name).write_bytes(data)
        return hashlib.sha256(data).hexdigest()

    def run_stage(self, arch, updater_digest=None):
        stage_dir = self.root / f"stage-{arch}"
        flags = []
        for label, name in BASE_PAYLOAD.items():
            digest = self.pin(name, pe_fixture(MACHINES[arch]))
            flags.extend([f"--{label}-sha256", digest])
        if updater_digest is not None:
            flags.extend(["--updater-sha256", updater_digest])
        result = subprocess.run(
            [sys.executable, str(INSTALLER_DIR / "stage.py"), "--arch", arch,
             "--version", VERSION, "--product", str(self.product), "--stage", str(stage_dir), *flags],
            capture_output=True, text=True,
        )
        return result, stage_dir

    def test_optional_native_updater_is_staged_and_pinned_in_the_script(self):
        for arch, machine in MACHINES.items():
            with self.subTest(arch=arch):
                updater = pe_fixture(machine)
                digest = self.pin(UPDATER, updater)
                result, stage_dir = self.run_stage(arch, digest)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual((stage_dir / "payload" / UPDATER).read_bytes(), updater)
                script = (stage_dir / "Backstage.iss").read_text()
                self.assertIn("#define WithUpdater 1", script)
                self.assertIn(f'GetSHA256OfFile("payload\\{UPDATER}")) != "{digest}"', script)

    def test_historical_invocation_omits_unpinned_updater(self):
        self.pin(UPDATER, pe_fixture(MACHINES["x64"]))
        result, stage_dir = self.run_stage("x64")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            {path.name for path in (stage_dir / "payload").iterdir()}, set(BASE_PAYLOAD.values())
        )
        self.assertIn("#define WithUpdater 0", (stage_dir / "Backstage.iss").read_text())

    def test_rejects_bad_updater_before_reserving_stage(self):
        updater = pe_fixture(MACHINES["x64"])
        cases = [
            (None, "0" * 64, "expected a regular payload file"),
            (updater, "not a hash", "expected a lowercase SHA-256"),
            (updater, "0" * 64, "SHA-256 does not match"),
            (pe_fixture(MACHINES["arm64"]), None, "wrong PE machine"),
            (pe_fixture(MACHINES["x64"], flags=0x2002), None, "expected a PE32+ executable"),
        ]
        for data, digest, diagnostic in cases:
            with self.subTest(diagnostic=diagnostic):
                if data is not None:
                    actual_digest = self.pin(UPDATER, data)
                    if digest is None:
                        digest = actual_digest
                result, stage_dir = self.run_stage("x64", digest)
                self.assertEqual(result.returncode, 1)
                self.assertIn(diagnostic, result.stderr)
                self.assertFalse(stage_dir.exists())


if __name__ == "__main__":
    unittest.main()
