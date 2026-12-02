"""Exercise the production PnP stop and watchdog with a portable callback model."""

import os
from pathlib import Path
import subprocess
import tempfile

tests = Path(__file__).resolve().parent
source = (tests.parent / "Control.cpp").read_text(encoding="utf-8")
classes = source[source.index("class ControlLock"):source.index("template <typename Callback>")]
stop_start = source.index("NTSTATUS BsdControlStop")
stop = source[stop_start:source.index("_Use_decl_annotations_", stop_start)]
with tempfile.TemporaryDirectory(prefix="backstage-control-drain-") as directory:
    work = Path(directory)
    (work / "ControlDrainForTest.h").write_text(classes + stop, encoding="utf-8")
    executable = work / "control_drain_model"
    subprocess.run(
        [
            os.environ.get("CXX", "c++"), "-std=c++17", "-pthread", "-Wall",
            "-Wextra", "-Werror", "-I", directory,
            str(tests / "control_drain_model.cpp"), "-o", str(executable),
        ],
        check=True,
    )
    for scenario, expected in (("complete", 0), ("arrival", 8), ("departure", 9)):
        result = subprocess.run([str(executable), scenario], timeout=10)
        if result.returncode != expected:
            raise SystemExit(f"{scenario}: expected exit {expected}, got {result.returncode}")
    print("Passed PnP drain completion, stalled arrival, and stalled departure with blocked reporting")
