import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

from phase2 import Phase2Suite, measure, monitor_sample
from support import SuiteSkip


class Phase2Tests(unittest.TestCase):
    def test_unqualified_backend_stops_before_fixture_or_output_operations(self):
        status = {"driver": {"available": False, "suspended": False, "reason": "guard pending"}}
        suite = SimpleNamespace(start_direct=Mock(return_value=(object(), status)))
        with patch("phase2.display_outputs") as outputs:
            with self.assertRaisesRegex(SuiteSkip, "guard pending"):
                measure(suite, "unused")
            outputs.assert_not_called()

    def test_crash_refuses_a_live_daemon_with_another_identity(self):
        child = Mock(pid=42)
        child.poll.return_value = None
        suite = Phase2Suite.__new__(Phase2Suite)
        suite._direct_daemons = [child]
        suite.daemon_status = Mock(return_value={"daemon": {"pid": 24}})
        with self.assertRaisesRegex(AssertionError, "exact daemon"):
            suite.crash(child)
        child.kill.assert_not_called()

    def test_handoff_sample_rejects_a_reused_pid(self):
        entry = {"pid": 7, "birth": 10}
        wrong = {"pid": 7, "birth": 11, "hwnd": 200, "visible": True,
                 "unsavedEditPresent": True, "diskDocumentUnchanged": True}
        with patch("phase2.gate"), patch("phase2.fixture_record", return_value=wrong):
            with self.assertRaisesRegex(AssertionError, "invalid document"):
                monitor_sample(None, entry, "after-handoff", lambda _: True)

    def test_sentinel_search_detects_a_split_utf16_value(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory).resolve()
            home = output / "state"
            home.mkdir()
            suite = SimpleNamespace(output=output, home=home, secret="test-run-sentinel")
            log = home / "launch.log"
            log.write_bytes(b"unrelated content")
            Phase2Suite.assert_secret_absent(suite)
            log.write_bytes(b"a" * 65532 + suite.secret.encode("utf-16-le"))
            with self.assertRaisesRegex(AssertionError, "sentinel reached evidence file"):
                Phase2Suite.assert_secret_absent(suite)


if __name__ == "__main__":
    unittest.main()
