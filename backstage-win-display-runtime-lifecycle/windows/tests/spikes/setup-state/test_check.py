"""Exercise setup-state comparison on synthetic captures."""

from argparse import Namespace
from copy import deepcopy
import unittest

from check import EvidenceError, compare


def as_stage(snapshot, stage, second):
    result = deepcopy(snapshot)
    result["stage"] = stage
    result["capturedAt"] = f"2026-12-01T17:00:{second:02}.000000Z"
    return result


def reg(data, kind="String"):
    return {"kind": kind, "data": data}


def baseline():
    return {
        "schema": 1, "source": "synthetic", "stage": "before", "capturedAt": "2026-12-01T17:00:00.000000Z",
        "host": {"name": "TEST-GUEST", "guid": "950a4b99-d2b0-4c74-aea1-e10c61a77ca5", "mac": "02cc00000005",
                 "profileSid": "S-1-5-21-1000", "collectorSid": "S-1-5-21-1001", "build": 26100},
        "selection": {"installDirectory": r"C:\Program Files\Backstage", "uninstallKeys": ["Synthetic_is1"],
                      "deviceInstancePrefix": "ROOT\\DISPLAY\\", "hardwareId": r"ROOT\BackstageDisplay",
                      "driverProvider": "Backstage Test", "driverInf": "BackstageDisplay.inf",
                      "signerSubjectPrefix": "CN=Backstage Setup Test ", "pathAliases": [r"%ProgramFiles%\Backstage"]},
        "state": {
            "registry": {
                "uninstall": {f"{hive}/Registry{view}/Synthetic_is1": None
                              for hive in ("machine", "profile") for view in (64, 32)},
                "path": {"machine": reg(r"%SystemRoot%\system32;C:\Other Tool", "ExpandString"),
                         "profile": reg(r"C:\UserTool")},
                "run": {"Registry64": None, "Registry32": None},
            },
            "devices": [], "drivers": [], "signers": [], "task": None,
            "childSessions": {"enabled": False, "error": None},
            "installDirectoryPresent": False, "machineJsonSha256": None,
        },
    }


def installed(*, driver=True, isolated=True):
    snapshot = as_stage(baseline(), "installed", 1)
    state = snapshot["state"]
    state["installDirectoryPresent"] = True
    state["machineJsonSha256"] = "a" * 64
    registry = state["registry"]
    registry["path"]["machine"]["data"] += ";" + snapshot["selection"]["pathAliases"][0]
    registry["uninstall"]["machine/Registry64/Synthetic_is1"] = {
        "values": {"DisplayName": reg("Backstage"), "DisplayVersion": reg("1.0")}, "children": {},
    }
    if driver:
        state["devices"] = [{"instanceId": r"ROOT\DISPLAY\0001", "present": True, "class": "Display", "status": "OK",
                             "hardwareIds": [r"ROOT\BackstageDisplay"], "driverInf": "oem42.inf", "problemCode": 0}]
        state["drivers"] = [{"publishedInf": "oem42.inf", "originalInf": r"C:\DriverStore\BackstageDisplay.inf",
                             "provider": "Backstage Test", "class": "Display", "version": "1.0",
                             "files": {"BackstageDisplay.inf": "b" * 64, "BackstageDisplay.cat": "c" * 64}}]
        state["signers"] = [{"store": store, "thumbprint": "1" * 40, "subject": "CN=Backstage Setup Test 1",
                             "issuer": "CN=Backstage Setup Test 1", "serial": "11", "hasPrivateKey": False}
                            for store in ("LocalMachine/Root", "LocalMachine/TrustedPublisher")]
    state["childSessions"]["enabled"] = isolated
    return snapshot


def daemon_task(snapshot, tray):
    sid = snapshot["host"]["profileSid"]
    return {
        "path": "\\Backstage Daemon " + sid,
        "principalSid": sid,
        "xml": '<Task xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">'
               '<Principals><Principal id="Backstage">'
               f'<UserId>{sid}</UserId><LogonType>InteractiveToken</LogonType>'
               '<RunLevel>LeastPrivilege</RunLevel></Principal></Principals>'
               '<Actions Context="Backstage"><Exec>'
               f'<Command>{tray}</Command><Arguments>--scheduled</Arguments>'
               '</Exec></Actions></Task>',
    }


def options(mode, **overrides):
    return Namespace(**({"mode": mode, "driver": True, "isolated": True, "task": False,
                        "run_entry": False, "version": None} | overrides))


class SetupStateTests(unittest.TestCase):
    def test_clean_install_for_each_feature_choice(self):
        for driver in (False, True):
            for isolated in (False, True):
                with self.subTest(driver=driver, isolated=isolated):
                    trial = compare(baseline(), installed(driver=driver, isolated=isolated),
                                    options("installed", driver=driver, isolated=isolated, version="1.0"))
                    self.assertTrue(trial["ok"], trial["error"])
                    self.assertEqual(trial["source"], "synthetic")

    def test_exact_repair_or_rollback(self):
        before = baseline()
        after = as_stage(before, "rolled-back", 2)
        self.assertEqual(compare(before, after, options("restored"))["changes"], [])
        before = installed()
        after = as_stage(before, "repaired", 2)
        self.assertTrue(compare(before, after, options("repair"))["ok"])
        after["state"]["registry"]["path"]["machine"]["kind"] = "String"
        trial = compare(before, after, options("restored"))
        self.assertFalse(trial["ok"])
        self.assertEqual(trial["changes"][0]["path"], "state/registry/path/machine/kind")

    def test_diff_reports_exact_data_without_an_equality_assertion(self):
        before = baseline()
        after = as_stage(before, "changed", 2)
        after["state"]["registry"]["path"]["profile"]["data"] += ";C:\\Extra"
        trial = compare(before, after, options("diff"))
        self.assertTrue(trial["ok"])
        self.assertEqual(trial["changes"], [{"path": "state/registry/path/profile/data",
                                            "before": r"C:\UserTool", "after": r"C:\UserTool;C:\Extra"}])

    def test_phantom_and_signer_leftovers_are_failures(self):
        for variant in ("phantom", "key", "previous-signer", "wrong-binding", "missing-catalog"):
            with self.subTest(variant=variant):
                candidate = installed()
                state = candidate["state"]
                if variant == "phantom":
                    state["devices"].append(state["devices"][0] | {"instanceId": r"ROOT\DISPLAY\0002", "present": False})
                elif variant == "key":
                    state["signers"][0]["hasPrivateKey"] = True
                elif variant == "previous-signer":
                    state["signers"].append(state["signers"][0] | {"thumbprint": "2" * 40})
                elif variant == "wrong-binding":
                    state["devices"][0]["driverInf"] = "oem43.inf"
                else:
                    del state["drivers"][0]["files"]["BackstageDisplay.cat"]
                self.assertFalse(compare(baseline(), candidate, options("installed"))["ok"])

    def test_upgrade_preserves_device_and_rotates_signer(self):
        before = installed()
        after = as_stage(before, "upgraded", 2)
        state = after["state"]
        state["registry"]["uninstall"]["machine/Registry64/Synthetic_is1"]["values"]["DisplayVersion"] = reg("1.1")
        state["drivers"][0]["files"]["BackstageDisplay.cat"] = "d" * 64
        self.assertFalse(compare(before, after, options("upgrade", version="1.1"))["ok"])
        for signer in state["signers"]:
            signer["thumbprint"] = "3" * 40
        self.assertTrue(compare(before, after, options("upgrade", version="1.1"))["ok"])
        state["devices"][0]["instanceId"] = r"ROOT\DISPLAY\0002"
        self.assertFalse(compare(before, after, options("upgrade", version="1.1"))["ok"])

    def test_installer_cannot_change_unrelated_path_or_child_setting(self):
        candidate = installed(isolated=False)
        candidate["state"]["registry"]["path"]["machine"]["data"] = candidate["state"]["registry"]["path"]["machine"]["data"].replace("Other Tool", "Wrong Tool")
        self.assertFalse(compare(baseline(), candidate, options("installed", isolated=False))["ok"])
        self.assertFalse(compare(baseline(), installed(), options("installed", isolated=False))["ok"])

    def test_task_and_run_entry_are_owned_and_opted_in(self):
        candidate = installed()
        tray = candidate["selection"]["installDirectory"] + "\\backstage-tray.exe"
        state = candidate["state"]
        state["task"] = daemon_task(candidate, tray)
        state["registry"]["run"]["Registry64"] = reg('"' + tray + '"')
        self.assertTrue(compare(baseline(), candidate, options("installed", task=True, run_entry=True))["ok"])
        self.assertFalse(compare(baseline(), candidate, options("installed"))["ok"])
        state["task"]["principalSid"] = candidate["host"]["collectorSid"]
        self.assertFalse(compare(baseline(), candidate, options("installed", task=True, run_entry=True))["ok"])

    def test_daemon_task_principal_and_triggers_are_checked_on_install_and_repair(self):
        candidate = installed()
        tray = candidate["selection"]["installDirectory"] + "\\backstage-tray.exe"
        candidate["state"]["task"] = daemon_task(candidate, tray)
        xml = candidate["state"]["task"]["xml"]
        variants = [
            ("empty triggers", xml.replace("<Principals>", "<Triggers/><Principals>"), None),
            ("elevated", xml.replace("LeastPrivilege", "HighestAvailable"), "RunLevel"),
            ("password logon", xml.replace("InteractiveToken", "Password"), "LogonType"),
            ("missing logon type", xml.replace("<LogonType>InteractiveToken</LogonType>", ""), "LogonType"),
            ("logon trigger", xml.replace("<Principals>", "<Triggers><LogonTrigger/></Triggers><Principals>"),
             "unexpected triggers"),
            ("wrong principal in XML", xml.replace(candidate["host"]["profileSid"], candidate["host"]["collectorSid"]),
             "another principal"),
            ("wrong action context", xml.replace('Context="Backstage"', 'Context="Different"'), "another principal"),
        ]
        for variant, changed_xml, error in variants:
            with self.subTest(variant=variant):
                candidate["state"]["task"]["xml"] = changed_xml
                for mode, before, after in (("installed", baseline(), candidate),
                                            ("repair", candidate, as_stage(candidate, "repaired", 2))):
                    trial = compare(before, after, options(mode, task=True))
                    if error is None:
                        self.assertTrue(trial["ok"], trial["error"])
                    else:
                        self.assertFalse(trial["ok"], mode)
                        self.assertIn(error, trial["error"])

    def test_reject_different_host_missing_field_and_unobserved_child_flag(self):
        before = baseline()
        after = as_stage(before, "other", 2)
        after["host"]["mac"] = "02cc00000006"
        with self.assertRaisesRegex(EvidenceError, "different host"):
            compare(before, after, options("restored"))
        after = as_stage(before, "missing", 2)
        del after["state"]["drivers"]
        with self.assertRaisesRegex(EvidenceError, "installer state"):
            compare(before, after, options("restored"))
        before["state"]["childSessions"] = {"enabled": None, "error": 50}
        self.assertFalse(compare(before, as_stage(before, "unobserved", 3), options("restored"))["ok"])


if __name__ == "__main__":
    unittest.main()
