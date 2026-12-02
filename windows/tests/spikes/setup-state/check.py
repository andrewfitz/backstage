"""Compare captured Windows installer state without running Windows or Backstage."""

import argparse
from datetime import datetime
import json
import ntpath
from pathlib import Path
import re
import sys
from uuid import UUID
from xml.etree import ElementTree


VIEWS = ("Registry64", "Registry32")
SIGNER_STORES = {f"{scope}/{store}" for scope in ("LocalMachine", "CurrentUser")
                 for store in ("Root", "TrustedPublisher", "My")}
STATE_FIELDS = {"registry", "devices", "drivers", "signers", "task", "childSessions",
                "installDirectoryPresent", "machineJsonSha256"}
SHA256 = re.compile(r"[0-9a-f]{64}")
SID = re.compile(r"S-\d+(?:-\d+)+")
TASK_NS = "{http://schemas.microsoft.com/windows/2004/02/mit/task}"


class EvidenceError(ValueError):
    pass


def require(condition, message):
    if not condition:
        raise EvidenceError(message)


def match(pattern, value):
    return isinstance(value, str) and bool(re.fullmatch(pattern, value))


def fields(value, names, label):
    require(isinstance(value, dict) and set(value) == set(names), f"missing or unknown fields in {label}")


def registry_value(value, label):
    if value is None:
        return
    fields(value, ("kind", "data"), label)
    kind, data = value["kind"], value["data"]
    types = {"String": str, "ExpandString": str, "Binary": str, "None": str,
             "DWord": int, "QWord": int, "MultiString": list}
    require(kind in types and type(data) is types[kind], f"invalid registry type/data for {label}")
    if kind == "MultiString":
        require(all(isinstance(item, str) for item in data), f"invalid multi-string in {label}")


def registry_tree(tree, label):
    if tree is None:
        return
    fields(tree, ("values", "children"), label)
    require(isinstance(tree["values"], dict) and isinstance(tree["children"], dict), f"invalid registry tree for {label}")
    for name, value in tree["values"].items():
        require(value is not None, f"missing value for {label}/{name}")
        registry_value(value, f"{label}/{name}")
    for name, child in tree["children"].items():
        require(child is not None, f"missing subtree for {label}/{name}")
        registry_tree(child, f"{label}/{name}")


def validate_registry(registry, selection):
    fields(registry, ("uninstall", "run", "path"), "registry")
    names = {f"{scope}/{view}/{key}" for scope in ("machine", "profile")
             for view in VIEWS for key in selection["uninstallKeys"]}
    fields(registry["uninstall"], names, "owned uninstall keys")
    for label, tree in registry["uninstall"].items():
        registry_tree(tree, label)
    for category, names in (("run", VIEWS), ("path", ("machine", "profile"))):
        fields(registry[category], names, f"registry/{category}")
        for name, value in registry[category].items():
            registry_value(value, f"registry/{category}/{name}")
            require(value is None or value["kind"] in {"String", "ExpandString"},
                    f"expected a string registry value for registry/{category}/{name}")


def validate_inventories(state, selection):
    for key in ("devices", "drivers", "signers"):
        require(isinstance(state[key], list), f"missing {key} inventory")
    for row in state["devices"]:
        fields(row, ("instanceId", "present", "class", "status", "hardwareIds", "driverInf", "problemCode"), "device")
        require(isinstance(row["instanceId"], str) and row["instanceId"].casefold().startswith(selection["deviceInstancePrefix"].casefold())
                and type(row["present"]) is bool and isinstance(row["hardwareIds"], list)
                and all(isinstance(item, str) for item in row["hardwareIds"])
                and selection["hardwareId"].casefold() in {item.casefold() for item in row["hardwareIds"]},
                "device inventory contains an invalid or unowned instance")
        require(all(isinstance(row[key], str) for key in ("class", "status"))
                and (row["driverInf"] is None or isinstance(row["driverInf"], str))
                and (row["problemCode"] is None or type(row["problemCode"]) is int), "device properties are malformed")
    for row in state["drivers"]:
        fields(row, ("publishedInf", "originalInf", "provider", "class", "version", "files"), "driver")
        require(match(r"(?i)oem\d+\.inf", row["publishedInf"])
                and isinstance(row["originalInf"], str)
                and ntpath.basename(row["originalInf"]).casefold() == selection["driverInf"].casefold()
                and isinstance(row["provider"], str) and row["provider"].casefold() == selection["driverProvider"].casefold()
                and all(isinstance(row[key], str) and row[key] for key in ("class", "version")), "invalid or unowned driver package")
        require(isinstance(row["files"], dict) and row["files"]
                and all(match(SHA256, digest) for digest in row["files"].values())
                and selection["driverInf"].casefold() in {name.casefold() for name in row["files"]}, "missing file hashes for staged driver")
    for row in state["signers"]:
        fields(row, ("store", "thumbprint", "subject", "issuer", "serial", "hasPrivateKey"), "signer")
        require(row["store"] in SIGNER_STORES and match(r"[0-9A-F]{40}", row["thumbprint"])
                and isinstance(row["subject"], str) and row["subject"].casefold().startswith(selection["signerSubjectPrefix"].casefold())
                and all(isinstance(row[key], str) and row[key] for key in ("issuer", "serial"))
                and type(row["hasPrivateKey"]) is bool, "invalid or unowned signer")
    identities = ([row["instanceId"].casefold() for row in state["devices"]],
                  [row["publishedInf"].casefold() for row in state["drivers"]],
                  [(row["store"], row["thumbprint"]) for row in state["signers"]])
    require(all(len(names) == len(set(names)) for names in identities), "snapshot contains duplicate inventory identities")


def validate(snapshot):
    fields(snapshot, ("schema", "source", "stage", "capturedAt", "host", "selection", "state"), "snapshot")
    require(type(snapshot["schema"]) is int and snapshot["schema"] == 1, "expected setup-state schema 1")
    require(snapshot["source"] in {"windows", "synthetic"} and match(r"[a-z][a-z0-9-]{0,47}", snapshot["stage"]),
            "invalid snapshot provenance or stage")
    timestamp = snapshot["capturedAt"]
    require(match(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{6}Z", timestamp), "invalid snapshot UTC timestamp")
    datetime.fromisoformat(timestamp[:-1])
    host = snapshot["host"]
    fields(host, ("name", "guid", "mac", "build", "profileSid", "collectorSid"), "guest identity")
    require(isinstance(host["name"], str) and host["name"] and UUID(host["guid"]).int
            and match(r"[0-9a-f]{12}", host["mac"]) and host["mac"] != "000000000000"
            and not int(host["mac"][:2], 16) & 1 and type(host["build"]) is int and host["build"] >= 26100
            and all(match(SID, host[key]) for key in ("profileSid", "collectorSid")), "invalid pinned guest or profile")
    selection = snapshot["selection"]
    required = {"installDirectory", "uninstallKeys", "deviceInstancePrefix", "hardwareId", "driverInf", "driverProvider", "signerSubjectPrefix"}
    require(isinstance(selection, dict) and required <= selection.keys() <= required | {"pathAliases"}, "invalid ownership selection fields")
    uninstall = selection["uninstallKeys"]
    aliases = selection.get("pathAliases", [])
    require(isinstance(uninstall, list) and uninstall and all(match(r"[a-zA-Z0-9_.{}-]+", value) for value in uninstall)
            and len({name.casefold() for name in uninstall}) == len(uninstall)
            and isinstance(aliases, list) and all(isinstance(value, str) and value and ';' not in value for value in aliases)
            and match(r"(?i)[a-z]:\\[^\r\n]+\\Backstage", selection["installDirectory"])
            and match(r"(?i)(ROOT|SWD)\\[a-z0-9_.&-]+\\", selection["deviceInstancePrefix"])
            and isinstance(selection["hardwareId"], str) and "backstage" in selection["hardwareId"].casefold()
            and match(r"(?i)Backstage[a-z0-9_-]*\.inf", selection["driverInf"])
            and isinstance(selection["driverProvider"], str) and selection["driverProvider"].strip()
            and match(r"(?i)CN=Backstage .+", selection["signerSubjectPrefix"]), "invalid owned installer identifiers")
    state = snapshot["state"]
    fields(state, STATE_FIELDS, "installer state")
    validate_registry(state["registry"], selection)
    validate_inventories(state, selection)
    child = state["childSessions"]
    fields(child, ("enabled", "error"), "child sessions")
    require((type(child["enabled"]) is bool and child["error"] is None)
            or (child["enabled"] is None and type(child["error"]) is int and child["error"] >= 0), "malformed child-session evidence")
    require(type(state["installDirectoryPresent"]) is bool
            and (state["machineJsonSha256"] is None or match(SHA256, state["machineJsonSha256"])), "invalid install directory or machine.json evidence")
    if state["task"] is not None:
        task = state["task"]
        fields(task, ("path", "principalSid", "xml"), "default daemon task")
        require(task["path"] == "\\Backstage Daemon " + host["profileSid"] and match(SID, task["principalSid"])
                and isinstance(task["xml"], str) and task["xml"].strip(), "invalid default daemon task evidence")
    return snapshot


def normalize_path(path):
    return ntpath.normcase(ntpath.normpath(path.strip().strip('"'))).removeprefix("\\\\?\\")


def path_parts(registry_value):
    return registry_value["data"].split(";") if registry_value is not None else []


def owned_path(selection, part):
    aliases = [selection["installDirectory"], *selection.get("pathAliases", [])]
    return normalize_path(part) in {normalize_path(alias) for alias in aliases}


def app_entries(state):
    return {key: row for key, row in state["registry"]["uninstall"].items() if row is not None}


def app_version(tree):
    values = {name.casefold(): value for name, value in tree["values"].items()}
    record = values.get("displayversion")
    require(record is not None and isinstance(record["data"], str) and record["data"], "uninstall key has no DisplayVersion")
    return record["data"]


def verify_daemon(snapshot, expect_task, expect_run):
    state = snapshot["state"]
    exe = normalize_path(snapshot["selection"]["installDirectory"] + "\\backstage-tray.exe")
    task = state["task"]
    require((task is not None) == expect_task, "default daemon task presence differs from the requested stage")
    if task is not None:
        root = ElementTree.fromstring(task["xml"])
        require(root.tag == TASK_NS + "Task", "default daemon task XML has the wrong root")
        principals = root.findall(TASK_NS + "Principals")
        require(len(principals) == 1 and len(principals[0]) == 1
                and principals[0][0].tag == TASK_NS + "Principal", "default daemon task must have one principal")
        principal = principals[0][0]
        user_ids = principal.findall(TASK_NS + "UserId")
        user_id = user_ids[0].text if len(user_ids) == 1 else None
        # The collector resolves account names to SIDs using Task Scheduler's live principal.
        require(task["principalSid"] == snapshot["host"]["profileSid"]
                and user_id and user_id.strip() and principal.find(TASK_NS + "GroupId") is None
                and (not match(SID, user_id) or user_id == task["principalSid"]),
                "default daemon task has another principal")
        # Match the effective interactive-token, least-privilege and trigger-free policy in SuiteTask.ps1.
        for field, expected in (("LogonType", "InteractiveToken"), ("RunLevel", "LeastPrivilege")):
            entries = principal.findall(TASK_NS + field)
            require(len(entries) == 1 and entries[0].text == expected,
                    f"default daemon task requires {field} {expected}")
        require(not any(len(triggers) for triggers in root.findall(TASK_NS + "Triggers")),
                "default daemon task has unexpected triggers")
        action_groups = root.findall(TASK_NS + "Actions")
        require(len(action_groups) == 1 and len(action_groups[0]) == 1, "default daemon task must have one action")
        actions = action_groups[0]
        context = actions.get("Context")
        require(context is None or context == principal.get("id"), "default daemon task action has another principal")
        exec_action = actions.find(TASK_NS + "Exec")
        require(exec_action is not None and normalize_path(exec_action.findtext(TASK_NS + "Command", "")) == exe
                and exec_action.findtext(TASK_NS + "Arguments") == "--scheduled", "default daemon task action is not the installed tray")
    run_values = [value for value in state["registry"]["run"].values() if value is not None]
    require(bool(run_values) == expect_run, "Backstage Run value presence differs from the requested stage")
    require(all(normalize_path(value["data"]) == exe for value in run_values), "Run value does not name the installed tray")


def installed_shape(snapshot, options, check_version=True):
    state, selection = snapshot["state"], snapshot["selection"]
    require(state["installDirectoryPresent"] and state["machineJsonSha256"] is not None,
            "install directory or machine.json is missing")
    entries = app_entries(state)
    require(len(entries) == 1 and next(iter(entries)).startswith("machine/"), "expected exactly one machine uninstall key")
    row = next(iter(entries.values()))
    product = next((value["data"] for name, value in row["values"].items() if name.casefold() == "displayname"), None)
    require(isinstance(product, str) and re.match(r"(?i)^Backstage(?:\s|$)", product), "uninstall key does not identify Backstage")
    version = app_version(row)
    if check_version and options.version:
        require(version == options.version, f"expected installed version {options.version}, got {version}")
    path = state["registry"]["path"]
    require(sum(owned_path(selection, part) for part in path_parts(path["machine"])) == 1
            and not any(owned_path(selection, part) for part in path_parts(path["profile"])), "expected exactly one machine PATH entry")
    devices, drivers, signers = (state[key] for key in ("devices", "drivers", "signers"))
    if options.driver:
        require(len(devices) == len(drivers) == 1, "expected one devnode including phantoms and one staged package")
        device, driver = devices[0], drivers[0]
        require(device["present"] and device["problemCode"] == 0 and isinstance(device["driverInf"], str)
                and device["driverInf"].casefold() == driver["publishedInf"].casefold(), "the Backstage device is phantom, unhealthy or bound to another package")
        require(any(name.casefold().endswith(".cat") for name in driver["files"]), "the staged package is missing its catalog")
        require(len(signers) == 2 and {row["store"] for row in signers} == {"LocalMachine/Root", "LocalMachine/TrustedPublisher"}
                and len({row["thumbprint"] for row in signers}) == 1 and not any(row["hasPrivateKey"] for row in signers),
                "expected one public-only signer in the two machine trust stores and no key residue")
    else:
        require(not (devices or drivers or signers), "unexpected Backstage device, package or signer with the display driver deselected")
    require(type(state["childSessions"]["enabled"]) is bool, "the child-session flag could not be read")
    if options.isolated:
        require(state["childSessions"]["enabled"], "isolated installation did not enable child sessions")
    verify_daemon(snapshot, options.task, options.run_entry)
    return version


def compare_install(before, after, options):
    baseline, result, selection = before["state"], after["state"], before["selection"]
    require(not baseline["installDirectoryPresent"] and baseline["machineJsonSha256"] is None
            and not app_entries(baseline) and not any(baseline[key] for key in ("devices", "drivers", "signers", "task"))
            and not any(baseline["registry"]["run"].values()), "clean-install baseline contains owned Backstage state")
    installed_shape(after, options)
    old_path, new_path = (state["registry"]["path"] for state in (baseline, result))
    require(not any(owned_path(selection, part) for value in old_path.values() for part in path_parts(value)),
            "clean-install baseline already contained a Backstage PATH segment")
    require(new_path["profile"] == old_path["profile"], "install changed the profile PATH")
    old_parts = path_parts(old_path["machine"])
    new_parts = [part for part in path_parts(new_path["machine"]) if not owned_path(selection, part)]
    require(new_parts == old_parts and (old_path["machine"] is None or new_path["machine"]["kind"] == old_path["machine"]["kind"]),
            "install changed the unrelated machine PATH segments, order or type")
    require(type(baseline["childSessions"]["enabled"]) is bool, "the baseline child-session flag could not be read")
    if not options.isolated:
        require(baseline["childSessions"] == result["childSessions"], "install changed unselected child-session support")


def snapshot_changes(before, after, path="state"):
    if isinstance(before, dict) and isinstance(after, dict):
        for key in sorted(before.keys() | after.keys()):
            if key in before and key in after:
                yield from snapshot_changes(before[key], after[key], path + "/" + key)
            else:
                yield {"path": path + "/" + key, "before": before.get(key), "after": after.get(key),
                       "beforePresent": key in before, "afterPresent": key in after}
    elif json.dumps(before, sort_keys=True) != json.dumps(after, sort_keys=True):
        yield {"path": path, "before": before, "after": after}


def compare(before, after, options):
    validate(before)
    validate(after)
    for key in ("source", "host", "selection"):
        require(before[key] == after[key], f"snapshots have different {key}")
    require(before["capturedAt"] < after["capturedAt"], "after snapshot must be captured later than before")
    changes = list(snapshot_changes(before["state"], after["state"]))
    error = None
    try:
        if options.mode in {"restored", "repair"}:
            require(not changes, "captured installer state differs from the reference")
            require(type(after["state"]["childSessions"]["enabled"]) is bool, "child-session state was not observed")
            if options.mode == "repair":
                installed_shape(after, options)
        elif options.mode == "installed":
            compare_install(before, after, options)
        elif options.mode == "upgrade":
            old_ver = installed_shape(before, options, check_version=False)
            require(installed_shape(after, options) != old_ver, "upgrade did not change the Backstage version")
            for key in ("path", "run"):
                require(before["state"]["registry"][key] == after["state"]["registry"][key], f"upgrade changed {key}")
            require(before["state"]["task"] == after["state"]["task"], "upgrade changed the default daemon task")
            require(before["state"]["childSessions"] == after["state"]["childSessions"], "upgrade changed child-session choice")
            if options.driver:
                require(before["state"]["devices"][0]["instanceId"] == after["state"]["devices"][0]["instanceId"],
                        "upgrade replaced the existing device instance")
                if before["state"]["drivers"] != after["state"]["drivers"]:
                    require(before["state"]["signers"][0]["thumbprint"] != after["state"]["signers"][0]["thumbprint"],
                            "a changed driver package did not rotate its one-time signer")
    except (EvidenceError, ElementTree.ParseError) as failure:
        error = str(failure)
    return {"ok": error is None, "mode": options.mode, "source": before["source"],
            "before": before["stage"], "after": after["stage"], "error": error, "changes": changes}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("diff", "restored", "installed", "repair", "upgrade"))
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--driver", action="store_true", help="expect a healthy display driver and signer")
    parser.add_argument("--isolated", action="store_true", help="expect child sessions enabled")
    parser.add_argument("--task", action="store_true", help="expect the per-user task after first run")
    parser.add_argument("--run-entry", action="store_true", help="expect Backstage set to start at sign-in")
    parser.add_argument("--version", help="expected installed DisplayVersion")
    options = parser.parse_args(argv)
    try:
        before, after = (json.loads(path.read_text(encoding="utf-8-sig")) for path in (options.before, options.after))
        report = compare(before, after, options)
    except (OSError, ValueError, TypeError, KeyError, AttributeError) as error:
        report = {"ok": False, "mode": options.mode, "error": str(error)}
    print(json.dumps(report, indent=2))
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
