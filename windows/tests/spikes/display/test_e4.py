import copy
import unittest

from check_e4 import EvidenceError, verify_bundle


def sample(at, scenario, phase):
    real = {
        "adapter_instance": r"PCI\ADAPTER\0",
        "monitor_path": r"\\?\DISPLAY#REAL#0",
        "source": [1, 0],
        "target": [1, 0],
        "bounds": {"x": 0, "y": 0, "width": 1920, "height": 1080},
        "mode": {"refresh": [60, 1]},
    }
    hidden = copy.deepcopy(real)
    hidden["adapter_instance"] = r"ROOT\BACKSTAGE\0"
    hidden["monitor_path"] = r"\\?\DISPLAY#HIDDEN#0"
    hidden["bounds"]["x"] = 1920
    attached = phase in ("initial", "resumed")
    triggered = phase == "trigger"
    adapter = not (triggered and scenario == "adapter-loss")
    remote = triggered and scenario == "remote-desktop"
    power = "off" if triggered and scenario == "display-off" else "on"
    slots = [{"state": 0, "owned_by_caller": 0, "owner_session_id": 0} for _ in range(8)]
    slots[0]["state"] = 1 if attached else 0
    slots[0]["owner_session_id"] = 1 if attached else 0
    paths = ([real] if adapter else []) + ([hidden] if attached else [])
    display = ({"ok": False, "error": "CCD access denied in the remote session"}
               if remote else {"ok": True, "snapshot": {"paths": paths}})
    console = 0xffffffff if remote else 1
    return {
        "observe": {"event": "observe", "ms": at, "data": {
            "device": {"path": r"\\?\ROOT#BACKSTAGE#0#{control}",
                       "instance": r"ROOT\BACKSTAGE\0", "class": "{class}"},
            "session": {"process": 1, "console": console, "elevated": False, "desktop": "Default"},
            "display": display,
            "driver": {"ok": True, "protocol": {
                "version": {"interface_version": 1, "max_slots": 8},
                "state": {"active_console_session_id": console, "slots": slots},
            }},
        }},
        "signals": {"console_power": power, "remote_takeover": remote, "adapter_enabled": adapter},
        "backend": "display" if attached else "suspended",
        "fixture": {"pid": 23, "created_ms": 5, "hwnd": 33, "alive": True, "visible": attached,
                    "foreground": False, "activation_events": 0, "console_exposures": 0},
        "pixels": {"ok": False, "needs": "display"},
        "coordinate_input": {"ok": False, "needs": "display"},
        "uia": {"ok": True},
    }


def evidence(scenario):
    return {"schema": 1, "scenario": scenario, "driver_instance": r"ROOT\BACKSTAGE\0", "slot": 1,
            "samples": [sample(100, scenario, "initial"), sample(600, scenario, "trigger")]
            + [sample(at, scenario, "recovering") for at in range(1100, 4100, 500)]
            + [sample(4100, scenario, "resumed")]}


class SuspendedEvidenceTests(unittest.TestCase):
    def test_all_three_triggers(self):
        for scenario in ("adapter-loss", "remote-desktop", "display-off"):
            with self.subTest(scenario=scenario):
                self.assertTrue(verify_bundle(evidence(scenario))["ok"])

    def test_rejects_early_resume_and_sample_gaps(self):
        bundle = evidence("adapter-loss")
        bundle["samples"][-1]["observe"]["ms"] -= 1
        with self.assertRaisesRegex(EvidenceError, "three seconds"):
            verify_bundle(bundle)
        bundle = evidence("adapter-loss")
        del bundle["samples"][3]
        with self.assertRaisesRegex(EvidenceError, "sample gap"):
            verify_bundle(bundle)

    def test_rejects_substituted_console_monitor_and_changed_bounds(self):
        for key, value in [("monitor_path", "other"), ("bounds", {"x": 1, "y": 1, "width": 1200, "height": 800})]:
            with self.subTest(key=key):
                bundle = evidence("adapter-loss")
                display = bundle["samples"][-1]["observe"]["data"]["display"]
                display["snapshot"]["paths"][0][key] = value
                with self.assertRaisesRegex(EvidenceError, "restore the original"):
                    verify_bundle(bundle)

    def test_accepts_reenumerated_ccd_ids(self):
        bundle = evidence("adapter-loss")
        real = bundle["samples"][-1]["observe"]["data"]["display"]["snapshot"]["paths"][0]
        real["source"] = [99, 2]
        real["target"] = [99, 4]
        self.assertTrue(verify_bundle(bundle)["ok"])

    def test_rejects_activation_and_false_suspension(self):
        bundle = evidence("display-off")
        bundle["samples"][-1]["fixture"]["activation_events"] = 1
        with self.assertRaisesRegex(EvidenceError, "activation or exposure"):
            verify_bundle(bundle)
        bundle = evidence("display-off")
        bundle["samples"][1]["signals"]["console_power"] = "on"
        with self.assertRaisesRegex(EvidenceError, "lacks evidence"):
            verify_bundle(bundle)

    def test_rejects_unplug_failure_and_rdp_without_session_change(self):
        bundle = evidence("remote-desktop")
        data = bundle["samples"][1]["observe"]["data"]
        data["driver"]["protocol"]["state"]["slots"][0]["state"] = 2
        with self.assertRaisesRegex(EvidenceError, "remains active"):
            verify_bundle(bundle)
        bundle = evidence("remote-desktop")
        data = bundle["samples"][1]["observe"]["data"]
        data["session"]["console"] = data["driver"]["protocol"]["state"]["active_console_session_id"] = 1
        with self.assertRaisesRegex(EvidenceError, "lacks evidence"):
            verify_bundle(bundle)

    def test_rejects_uia_or_fixture_continuity_failure(self):
        bundle = evidence("display-off")
        bundle["samples"][1]["uia"]["ok"] = False
        with self.assertRaisesRegex(EvidenceError, "display contract"):
            verify_bundle(bundle)
        bundle = evidence("display-off")
        bundle["samples"][2]["fixture"]["created_ms"] += 1
        with self.assertRaisesRegex(EvidenceError, "fixture was replaced"):
            verify_bundle(bundle)

    def test_rejects_changed_control_interface(self):
        bundle = evidence("remote-desktop")
        bundle["samples"][2]["observe"]["data"]["device"]["path"] += "other"
        with self.assertRaisesRegex(EvidenceError, "Device interface changed"):
            verify_bundle(bundle)


if __name__ == "__main__":
    unittest.main()
