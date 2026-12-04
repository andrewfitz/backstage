import hashlib
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import time
import unittest
from unittest.mock import patch

import e3_repeat_streams as streams


class StreamTests(unittest.TestCase):
    def spawn(self, output, role, source):
        python = Path(sys.executable)
        return streams.StreamChild(python.parent, output, role, python.name, ("-c", source))

    def test_passive_stream_retains_every_line_with_no_duplicate_log_queue(self):
        with TemporaryDirectory() as folder:
            output = Path(folder)
            child = self.spawn(output, "events", '''
import sys
print('{"event":"ready"}', flush=True)
for n in range(5000):
    print('{"event":"cursor","sample":%d}' % n)
print('{"event":"foreground"}')
assert sys.stdin.readline().strip() == "finish"
print('{"event":"done"}')
print("stderr specimen", file=sys.stderr)
''')
            try:
                self.assertEqual(child.messages.get(timeout=5), {"event": "ready"})
                child.send("finish")
                child.join(8)
                self.assertTrue(child.messages.empty())
                self.assertEqual(child.messages.maxsize, 16)
                self.assertEqual(child.last_record, {"event": "done"})
                self.assertTrue(child.foreground_seen)
                for name, records in (("events.jsonl", 5003), ("events.stderr.txt", None)):
                    stored = (output / name).read_bytes()
                    self.assertEqual(child.metadata()[name], {
                        "bytes": len(stored), "records": records, "sha256": hashlib.sha256(stored).hexdigest(),
                    })
            finally:
                self.assertTrue(child.finish()["joined"])

    def test_evidence_limit_does_not_block_child_drain_and_forbids_success(self):
        with TemporaryDirectory() as folder, patch.dict(streams.ROLE_LIMITS, {"events": (1024, 2)}):
            output = Path(folder)
            child = self.spawn(output, "events", '''
for n in range(50000):
    print('{"event":"cursor","sample":%d}' % n)
''')
            try:
                with self.assertRaisesRegex(RuntimeError, "exceeded its evidence bound"):
                    child.join(8)
                self.assertEqual(child.metadata()["events.jsonl"]["records"], 2)
                self.assertLess((output / "events.jsonl").stat().st_size, 1024)
            finally:
                self.assertTrue(child.finish()["joined"])

    def test_active_handoff_backpressure_fails_closed_at_sixteen_records(self):
        with TemporaryDirectory() as folder:
            output = Path(folder)
            child = self.spawn(output, "control", '''
for n in range(1000):
    print('{"event":"cursor-armed","sample":%d}' % n)
''')
            try:
                with self.assertRaisesRegex(RuntimeError, "handoff queue exceeded its bound"):
                    child.join(8)
                self.assertEqual(child.messages.qsize(), 16)
            finally:
                child.begin_finish(time.monotonic() + 5)
                self.assertTrue(child.finish()["joined"])


if __name__ == "__main__":
    unittest.main()
