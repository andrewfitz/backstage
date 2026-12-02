"""Compile the production shutdown logic against a portable event and callback model."""

import os
from pathlib import Path
import subprocess
import tempfile

tests = Path(__file__).resolve().parent
source = (tests.parent / "Driver.cpp").read_text(encoding="utf-8")
worker = source[source.index("[[noreturn]] void FailDriver"):source.index("struct MonitorContext")]
# Replace the renderer only. The event waits, references, callbacks' Stop entry
# point and deletion election come from the production class.
render_start = worker.index("    void ConsumeFrames()")
render_end = worker.index("    const IDDCX_ADAPTER adapter_", render_start)
worker = (
    worker[:render_start]
    + "    void ConsumeFrames() { (void)renderAdapter_; render([this] { return FinishFrame(); }); }\n\n"
    + worker[render_end:]
)
with tempfile.TemporaryDirectory(prefix="backstage-frame-worker-") as directory:
    work = Path(directory)
    (work / "FrameWorkerForTest.h").write_text(worker, encoding="utf-8")
    executable = work / "frame_worker_model"
    subprocess.run(
        [
            os.environ.get("CXX", "c++"),
            "-std=c++17",
            "-pthread",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-I",
            directory,
            str(tests / "frame_worker_model.cpp"),
            "-o",
            str(executable),
        ],
        check=True,
    )
    subprocess.run([str(executable)], check=True, timeout=15)
