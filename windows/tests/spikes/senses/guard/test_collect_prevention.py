import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

from collect_prevention import finish_launcher_streams, lookup, send, start_launcher, wait_for
from time import monotonic


STRICT_PIPE_CHILD = """
import os
import stat
import sys

if os.name == "nt":
    import ctypes
    import msvcrt
    get_file_type = ctypes.windll.kernel32.GetFileType
    get_file_type.argtypes = [ctypes.c_void_p]
    for fd in range(3):
        assert get_file_type(msvcrt.get_osfhandle(fd)) == 3
else:
    assert all(stat.S_ISFIFO(os.fstat(fd).st_mode) for fd in range(3))

print('{"event":"ready"}', flush=True)
sys.stderr.buffer.write(b"x" * 262144)
sys.stderr.buffer.flush()
assert sys.stdin.buffer.readline() == b"done\\n"
print('{"event":"done"}', flush=True)
sys.stderr.write("diagnostic without a newline")
sys.exit(int(sys.argv[1]))
"""


class LauncherPipeTests(unittest.TestCase):
    def run_launcher(self, exit_code):
        with TemporaryDirectory() as directory:
            output = Path(directory) / "fixture.jsonl"
            process, workers, errors = start_launcher(
                output, [sys.executable, "-c", STRICT_PIPE_CHILD, str(exit_code)], []
            )
            try:
                wait_for("child ready", monotonic() + 5, lambda:
                         lookup(output, lambda row: row.get("event") == "ready"), (process,))
                self.assertIsNone(process.poll())
                send(process, "done")
                self.assertEqual(process.wait(timeout=5), exit_code)
                finish_launcher_streams(workers, errors)
                self.assertEqual([json.loads(line)["event"] for line in
                                  output.read_text(encoding="utf-8").splitlines()],
                                 ["ready", "done"])
                self.assertEqual(output.with_suffix(".stderr.log").read_bytes(),
                                 b"x" * 262144 + b"diagnostic without a newline")
            finally:
                process.stdin.close()
                if process.poll() is None:
                    process.terminate()
                    process.wait(timeout=5)
                finish_launcher_streams(workers, errors)

    def test_uses_three_pipes_and_delivers_records_before_exit(self):
        self.run_launcher(0)

    def test_drains_both_streams_at_nonzero_exit(self):
        self.run_launcher(7)


if __name__ == "__main__":
    unittest.main()
