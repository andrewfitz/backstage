"""Check shell affordances on this run's controlled Win32 fixtures."""

from __future__ import annotations

import json
import subprocess
import time
from contextlib import contextmanager
from uuid import uuid4

from probe_support import call, fixture_record, gate, process, require

SURFACES = ("taskbar", "altTab")


def observe(output, stage, title):
    print(f"\n{stage}: {title}", flush=True)
    print("Check the guest's taskbar and Alt-Tab switcher. Use Esc to dismiss Alt-Tab.", flush=True)
    print("Enter two values, taskbar first. p = present, a = absent, ? = unsure.", flush=True)
    values = {"p": "present", "a": "absent", "?": "inconclusive"}
    while True:
        answer = input("taskbar alt-tab > ").lower().split()
        if len(answer) == len(SURFACES) and all(value in values for value in answer):
            evidence = dict(zip(SURFACES, (values[value] for value in answer)))
            with (output / "operator-observations.jsonl").open("a", encoding="utf-8") as stream:
                stream.write(json.dumps({"stage": stage, "title": title,
                                         "tickNs": time.monotonic_ns(), **evidence}) + "\n")
            return evidence


@contextmanager
def window(suite, stage, *, managed=False, options=()):
    records = suite.output / stage
    records.mkdir()
    token = uuid4().hex[:12]
    image = suite.image(stage)
    if managed:
        result = suite.launch_fixture(image, "shell", records, token, options=options)
        pid = result["pid"]
        try:
            shown = fixture_record(records, "shell", "shown", pid)
            yield image, token, shown, result
        finally:
            gate(records, "stop")
    else:
        args = (image, "--disposable-guest", "shell", records, token)
        with process(args, records / "fixture.stdout") as child:
            shown = fixture_record(records, "shell", "shown", child.pid)
            yield image, token, shown, None
            gate(records, "stop")
            require(child.wait(timeout=5) == 0, "visible shell fixture exited unsuccessfully")


def probe(suite, shell, fixture, action, *parameters):
    image, token, window, _ = fixture
    args = (shell, "--disposable-guest", image, window["pid"], window["birth"],
            window["hwnd"], token, action, *parameters)
    try:
        result = json.loads(call(args))
        require(result["pid"] == window["pid"] and result["birth"] == window["birth"]
                and result["hwnd"] == window["hwnd"], "shell helper reported another fixture")
    except subprocess.CalledProcessError as error:
        result = {"action": action, "exitCode": error.returncode, "stderr": error.stderr}
    with (suite.output / "native-actions.jsonl").open("a", encoding="utf-8") as stream:
        stream.write(json.dumps({"fixture": token, "tickNs": time.monotonic_ns(), **result}) + "\n")
    return result


def pair(before, after, operation_ok=True):
    return {
        surface: ("inconclusive" if before[surface] != "present" or after[surface] == "inconclusive"
                  else "suppressed" if operation_ok and after[surface] == "absent"
                  else "remains-visible" if after[surface] == "present" else "api-failed")
        for surface in SURFACES
    }


def product_comparison(suite, shell):
    results = {}
    with window(suite, "managed-requested", managed=True, options=("--taskbar",)) as fixture:
        _, token, _, launch = fixture
        results["requested"] = {
            "cli": launch,
            "native": probe(suite, shell, fixture, "inspect"),
            "observed": observe(suite.output, "Taskbar requested on the hidden display", f"Backstage E10 {token}"),
        }
    with window(suite, "managed-default", managed=True) as fixture:
        _, token, shown, launch = fixture
        title = f"Backstage E10 {token}"
        results["default"] = {
            "cli": launch,
            "native": probe(suite, shell, fixture, "inspect"),
            "observed": observe(suite.output, "Default hidden launch", title),
        }
        restored = suite.json("show", "--pid", str(shown["pid"]))
        require(restored.get("ok") is True and restored.get("pid") == shown["pid"],
                f"Backstage did not release its fixture: {restored}")
        results["shown"] = {
            "cli": restored,
            "native": probe(suite, shell, fixture, "inspect"),
            "observed": observe(suite.output, "Same fixture after backstage show", title),
        }
    results["defaultComparedToShow"] = pair(results["shown"]["observed"], results["default"]["observed"])
    return results


def cross_process_comparison(suite, shell, action):
    with window(suite, f"cross-process-{action}") as fixture:
        _, token, _, _ = fixture
        title = f"Backstage E10 {token}"
        starting = probe(suite, shell, fixture, "inspect")
        require("after" in starting and starting["visible"], "could not identify the visible control fixture")
        before = observe(suite.output, f"Visible control for {action}", title)
        changed = probe(suite, shell, fixture, action)
        try:
            after = observe(suite.output, f"Visible fixture after {action}", title)
        finally:
            restore = ("add",) if action == "delete" else ("restore", starting["after"])
            restoration = probe(suite, shell, fixture, *restore)
        restored = observe(suite.output, f"Visible fixture after {restore[0]}", title)
    return {
        "initial": before, "after": after, "restored": restored, "native": [starting, changed, restoration],
        "suppression": pair(before, after, "exitCode" not in changed),
    }


def measure(suite, shell):
    product = product_comparison(suite, shell)
    mechanisms = {action: cross_process_comparison(suite, shell, action)
                  for action in ("delete", "tool")}
    observations = [result["observed"] for name, result in product.items() if name != "defaultComparedToShow"]
    observations += [mechanism[phase] for mechanism in mechanisms.values()
                     for phase in ("initial", "after", "restored")]
    missing_control = any(value != "present" for mechanism in mechanisms.values()
                          for value in mechanism["initial"].values())
    incomplete = (missing_control or any("inconclusive" in item.values() for item in observations)
                  or any("exitCode" in result["native"] for name, result in product.items()
                         if name != "defaultComparedToShow"))
    return {"status": "inconclusive" if incomplete else "observed",
            "product": product, "crossProcess": mechanisms}
