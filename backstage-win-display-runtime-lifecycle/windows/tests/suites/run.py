#!/usr/bin/env python3
"""Run the local Windows mechanism suites in a dedicated test guest."""

from __future__ import annotations

import argparse
import importlib
import json
import os
from pathlib import Path
import sys
from tempfile import mkdtemp
import traceback

from guest import add_identity_arguments, verify_identity
from support import Suite, SuiteSkip


SUITES = {
    "lifecycle": "Launch, session ownership, quit, and idle lifecycle",
    "desktop": "Display allocation, ownership, and suspended-state evidence",
    "senses": "Fixture UI Automation, input, capture, DPI, and audio evidence",
    "load": "Two-session load, concurrency, and bounded soak",
}
EXIT_CODES = {"passed": 0, "failed": 1, "partial": 3, "skipped": 77, "interrupted": 130}
DEFAULT_OUTPUT = Path(__file__).resolve().parents[2] / "test-results" / "mechanisms"


def dump(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")


def run_suite(name, args, output):
    result = {"suite": name, "mode": args.mode, "status": "passed"}
    suite = None
    try:
        suite = Suite(
            name=name, cli=args.binary, fixture=args.fixture, mode=args.mode,
            output=output, evidence=args.evidence, fixture_arguments=args.fixture_arg,
            iterations=args.iterations, soak_seconds=args.soak_seconds,
        )
        suite.preflight()
        importlib.import_module(name).run(suite)
        if suite.skipped:
            result["status"] = "partial"
    except SuiteSkip as error:
        result.update(status="skipped", reason=str(error))
    except KeyboardInterrupt:
        result.update(status="interrupted", reason="operator interrupted live tests")
    except Exception as error:
        result.update(status="failed", reason=str(error), traceback=traceback.format_exc())
    finally:
        if suite is not None:
            result["skippedChecks"] = suite.skipped
            try:
                suite.cleanup()
            except KeyboardInterrupt:
                result["status"] = "interrupted"
                result["cleanupError"] = "operator interrupted the disposable daemon cleanup"
            except Exception as error:
                if result["status"] != "interrupted":
                    result["status"] = "failed"
                result["cleanupError"] = str(error)
    result["exitCode"] = EXIT_CODES[result["status"]]
    dump(output / "result.json", result)
    print(f"{name}: {result['status']} ({result['exitCode']})", flush=True)
    for key in ("reason", "cleanupError"):
        if key in result:
            print(f"  {result[key]}", flush=True)
    for skipped in result.get("skippedChecks", ()):
        print(f"  skipped {skipped['name']}: {skipped['reason']}", flush=True)
    return result


def overall(results):
    statuses = {result["status"] for result in results}
    if "interrupted" in statuses:
        return "interrupted"
    if "failed" in statuses:
        return "failed"
    if len(statuses) == 1:
        return statuses.pop()
    return "partial"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", type=Path, help="the checkout's built backstage.exe")
    parser.add_argument("--fixture", type=Path, help="a built Windows Backstage test fixture")
    parser.add_argument("--fixture-arg", action="append", default=[], help="append one argument to fixture launches")
    parser.add_argument("--mode", choices=("display", "isolated"), help="backend the guest has prepared")
    parser.add_argument("--suite", choices=tuple(SUITES), action="append", help="select suites in the requested order")
    parser.add_argument("--disposable-guest", action="store_true", help="run live fixture operations in the test guest")
    add_identity_arguments(parser)
    parser.add_argument("--evidence", type=Path, help="directory of separately collected observations")
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT, help="parent for new per-run evidence directories")
    parser.add_argument("--iterations", type=int, default=8, help="maximum load rounds")
    parser.add_argument("--soak-seconds", type=int, default=0, help="requested load scheduling window")
    parser.add_argument("--list", action="store_true", help="list suites without running test programs")
    args = parser.parse_args(argv)
    if args.list:
        for name, description in SUITES.items():
            print(f"{name}: {description}")
        return 0

    if not args.disposable_guest or not args.mode:
        parser.error("live checks require --disposable-guest and --mode")
    if os.name != "nt" or sys.getwindowsversion().build < 26100:
        parser.error("live mechanism suites require Windows 11 build 26100 or later")
    if not args.binary or not args.binary.is_file() or args.binary.name.lower() != "backstage.exe":
        parser.error("provide a built backstage.exe")
    if not args.fixture or not args.fixture.is_file() or args.fixture.suffix.lower() != ".exe":
        parser.error("provide a built test fixture executable with --fixture")
    if not 1 <= args.iterations <= 2000 or not 0 <= args.soak_seconds <= 3600:
        parser.error("--iterations must be 1–2000 and --soak-seconds must be 0–3600")
    if args.evidence and not args.evidence.is_dir():
        parser.error("--evidence must be an existing directory")
    args.binary = args.binary.resolve()
    args.fixture = args.fixture.resolve()
    args.evidence = args.evidence.resolve() if args.evidence else None
    try:
        verify_identity(args)
    except (OSError, ValueError) as error:
        parser.error(str(error))

    args.output.mkdir(parents=True, exist_ok=True)
    output = Path(mkdtemp(prefix=f"{args.mode}-", dir=args.output)).resolve()
    results = []
    for name in dict.fromkeys(args.suite or SUITES):
        results.append(run_suite(name, args, output / name))
        if results[-1]["status"] == "interrupted" or "cleanupError" in results[-1]:
            break
    status = overall(results)
    dump(output / "summary.json", {"mode": args.mode, "status": status,
                                   "exitCode": EXIT_CODES[status], "suites": results})
    print(f"Results: {output}")
    return EXIT_CODES[status]


if __name__ == "__main__":
    sys.exit(main())
