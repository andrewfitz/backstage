#!/usr/bin/env python3
"""Run Backstage Phase 2d and launch experiments E9, E10 and E13 in a disposable Windows guest."""

from __future__ import annotations

import argparse
import os
import sys
import traceback
from pathlib import Path
from tempfile import mkdtemp

import e9
import e10
import e13
import phase2
from probe_support import (
    FIXTURE,
    REPOSITORY_OUTPUT,
    SHELL,
    ProbeSuite,
    check_desktop,
    dump,
)

EXIT_CODES = {"passed": 0, "observed": 0, "failed": 1, "inconclusive": 3, "interrupted": 130}
RECORDER_DIR = Path(__file__).resolve().parents[2] / "recorders" / "build"


def main(argv=None):
    # probe_support places the shared Windows suite helpers on the import path.
    from guest import add_identity_arguments, verify_identity

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("experiment", choices=("e9", "e10", "e13", "phase2"))
    parser.add_argument("binary", type=Path, help="the checkout's built backstage.exe")
    parser.add_argument("--native-dir", type=Path, help="built launcher probe executables")
    parser.add_argument("--recorders", type=Path, default=RECORDER_DIR, help="built E0 recorder executables")
    parser.add_argument("--output", type=Path, default=REPOSITORY_OUTPUT, help="parent for fresh evidence directories")
    parser.add_argument("--race-output", help="pre-existing DXGI output where race windows request placement")
    parser.add_argument("--parent-abi", choices=e13.TARGETS, help="E13 parent fixture ABI")
    parser.add_argument("--child-abi", choices=e13.TARGETS, help="E13 child fixture ABI")
    parser.add_argument("--disposable-guest", action="store_true", help="enable live operations in a test VM")
    add_identity_arguments(parser)
    args = parser.parse_args(argv)
    if not args.disposable_guest:
        parser.error("live experiments require --disposable-guest")
    if os.name != "nt" or sys.getwindowsversion().build < 26100:
        parser.error("live launch experiments require Windows 11 build 26100 or later")
    if args.experiment == "e10" and (not sys.stdin.isatty() or args.race_output):
        parser.error("E10 requires an interactive guest terminal and no --race-output")
    if args.experiment == "e13":
        if args.native_dir or not args.parent_abi or not args.child_abi:
            parser.error("E13 uses local fixture builds selected by --parent-abi and --child-abi")
    elif not args.native_dir or args.parent_abi or args.child_abi:
        parser.error("E9, E10 and Phase 2 require --native-dir and take no ABI options")
    if args.experiment == "phase2" and args.race_output:
        parser.error("Phase 2 handoff uses the verified primary physical output")
    try:
        check_desktop()
        verify_identity(args)
    except (AssertionError, OSError, ValueError) as error:
        parser.error(str(error))

    cli = args.binary.resolve()
    pixel = args.recorders.resolve() / "pixels.exe"
    events = args.recorders.resolve() / "events.exe"
    host = None
    if args.experiment == "e13":
        try:
            host = e13.host_abi()
        except (AssertionError, OSError) as error:
            parser.error(str(error))
        if any(abi not in e13.HOST_ABIS[host] for abi in (args.parent_abi, args.child_abi)):
            parser.error(f"{host} expects fixture ABIs from {', '.join(e13.HOST_ABIS[host])}")
        if not args.output.resolve().is_relative_to(REPOSITORY_OUTPUT.parents[2]):
            parser.error("E13 requires fixture copies inside the checkout for dev-build eligibility")
        fixture = e13.fixture_for(args.parent_abi)
        required = (cli, fixture, e13.fixture_for(args.child_abi), pixel, events)
    else:
        fixture = args.native_dir.resolve() / FIXTURE
        shell = args.native_dir.resolve() / SHELL
        required = (cli, fixture, *{
            "e9": (pixel, events),
            "e10": (shell,),
            "phase2": (pixel, cli.with_name("backstage-tray.exe")),
        }[args.experiment])
    if cli.name.lower() != "backstage.exe" or any(not path.is_file() for path in required):
        parser.error(f"build and provide all required executables: {', '.join(map(str, required))}")
    args.output.mkdir(exist_ok=True, parents=True)
    output = Path(mkdtemp(prefix=f"{args.experiment}-", dir=args.output)).resolve()
    print(f"Evidence directory: {output}", flush=True)

    from support import SuiteSkip

    suite = None
    try:
        suite_type = phase2.Phase2Suite if args.experiment == "phase2" else ProbeSuite
        suite = suite_type(experiment=args.experiment, cli=cli, fixture=fixture, output=output / "run")
        suite.preflight()
        if args.experiment == "e9":
            result = e9.measure(suite, pixel, events, args.race_output)
        elif args.experiment == "e10":
            result = e10.measure(suite, shell)
        elif args.experiment == "phase2":
            result = phase2.measure(suite, pixel)
        else:
            result = e13.measure(suite, pixel, events, args.race_output, host, args.parent_abi, args.child_abi)
    except SuiteSkip as error:
        result = {"status": "inconclusive", "reason": str(error)}
    except KeyboardInterrupt:
        result = {"status": "interrupted"}
    except Exception:  # noqa: BLE001 - preserve diagnostics and fixture cleanup at the runner boundary
        result = {"status": "failed", "error": traceback.format_exc()}
    finally:
        if suite is not None:
            try:
                suite.cleanup()
            except (Exception, KeyboardInterrupt):  # noqa: BLE001 - preserve cleanup failures in the result
                result["cleanupError"] = traceback.format_exc()
                if result["status"] != "interrupted":
                    result["status"] = "failed"
    result.update(experiment=args.experiment, exitCode=EXIT_CODES[result["status"]])
    dump(output / "result.json", result)
    print(f"{args.experiment}: {result['status']}")
    for key in ("reason", "error", "cleanupError"):
        if key in result:
            print(result[key], file=sys.stderr)
    return result["exitCode"]


if __name__ == "__main__":
    sys.exit(main())
