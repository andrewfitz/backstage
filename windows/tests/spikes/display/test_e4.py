import copy
import unittest

from check_e4 import CONSOLE_DISPLAY_STATE, CONTROL_CLASS, TEST_INSTANCE, EvidenceError, verify_bundle

NONCE = "1" * 32
ADAPTER = r"PCI\ADAPTER\0"


def sample(at, scenario, phase):
    real = {
        "adapter_instance": ADAPTER,
        "monitor_path": r"\\?\DISPLAY#REAL#0",
        "source": [1, 0],
        "target": [1, 0],
        "bounds": {"x": 0, "y": 0, "width": 1920, "height": 1080},
        "mode": {"refresh": [60, 1]},
    }
    hidden = copy.deepcopy(real)
    hidden["adapter_instance"] = TEST_INSTANCE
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
                       "instance": TEST_INSTANCE, "class": CONTROL_CLASS},
            "session": {"process": 1, "console": console, "elevated": False, "desktop": "Default"},
            "display": display,
            "driver": {"ok": True, "protocol": {
                "version": {"interface_version": 1, "max_slots": 8},
                "state": {"active_console_session_id": console, "slots": slots},
            }},
        }},
        "raw_signals": {"console_power": power, "remote_takeover": remote, "adapter_enabled": adapter},
        "backend": "display" if attached else "suspended",
        "fixture": {"pid": 23, "created_ms": 5, "hwnd": 33, "alive": True, "visible": attached,
                    "foreground": False, "activation_events": 0, "console_exposures": 0},
        "pixels": {"ok": False, "needs": "display"},
        "coordinate_input": {"ok": False, "needs": "display"},
        "uia": {"ok": True},
    }


def evidence(scenario):
    samples = [sample(100, scenario, "initial"), sample(600, scenario, "trigger")]
    samples += [sample(at, scenario, "recovering") for at in range(1100, 4100, 500)]
    samples += [sample(4100, scenario, "resumed")]
    independent = []
    power_notified = 50
    generation = 1
    previous_power = "on"
    for row in samples:
        at = row["observe"]["ms"]
        state = row.pop("raw_signals")
        if state["console_power"] != previous_power:
            power_notified = at - 10
            previous_power = state["console_power"]
            generation += 1
        adapter = state["adapter_enabled"]
        remote = state["remote_takeover"]
        independent.append({
            "event": "signals", "ms": at - 5, "owner_session": 1, "run_nonce": NONCE,
            "adapter": {"instance": ADAPTER, "status": 8 if adapter else 0,
                        "problem": 0 if adapter else 22},
            "power": {"setting": CONSOLE_DISPLAY_STATE, "notified_ms": power_notified,
                      "value": int(previous_power == "on"), "generation": generation},
            "sessions": [{"id": 1, "connect": 4 if remote else 0, "protocol": 0}]
                        + ([{"id": 2, "connect": 0, "protocol": 2}] if remote else []),
        })
        row["ownership"] = {
            "ms": at - 1, "slot": 1, "run_nonce": NONCE, "owner_session": 1,
            "device": copy.deepcopy(row["observe"]["data"]["device"]),
            "owns_slot": row["backend"] == "display",
            **{key: row["fixture"][key] for key in ("pid", "created_ms", "hwnd")},
        }
    return {"schema": 2, "scenario": scenario, "driver_instance": TEST_INSTANCE,
            "slot": 1, "owner_session": 1, "run_nonce": NONCE,
            "console_adapter_instance": ADAPTER, "samples": samples, "independent": independent}


class SuspendedEvidenceTests(unittest.TestCase):
    def test_all_three_triggers(self):
        for scenario in ("adapter-loss", "remote-desktop", "display-off"):
            with self.subTest(scenario=scenario):
                self.assertTrue(verify_bundle(evidence(scenario))["ok"])

    def test_backstage_devnode_cannot_be_the_adapter_loss_trigger(self):
        bundle = evidence("adapter-loss")
        bundle["console_adapter_instance"] = TEST_INSTANCE
        for record in bundle["independent"]:
            record["adapter"]["instance"] = TEST_INSTANCE
        with self.assertRaisesRegex(EvidenceError, "separately pinned original adapter"):
            verify_bundle(bundle)

    def test_original_adapter_loss_still_requires_backstage_control_interface(self):
        bundle = evidence("adapter-loss")
        driver = bundle["samples"][1]["observe"]["data"]["driver"]
        driver.clear()
        driver.update(ok=False, error="Backstage control interface unavailable")
        with self.assertRaisesRegex(EvidenceError, "No pinned driver GET_STATE evidence"):
            verify_bundle(bundle)

    def test_rejects_early_resume_and_sample_gaps(self):
        bundle = evidence("adapter-loss")
        for field in ("observe", "ownership"):
            bundle["samples"][-1][field]["ms"] -= 1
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
        bundle["independent"][1]["power"].update(value=1, generation=1)
        bundle["independent"][2]["power"]["generation"] = 1
        for row in bundle["independent"][3:]:
            row["power"]["generation"] = 1
        with self.assertRaisesRegex(EvidenceError, "lacks current independent evidence"):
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
        with self.assertRaisesRegex(EvidenceError, "only during a verified RDP transition"):
            verify_bundle(bundle)

    def test_rejects_uia_or_fixture_continuity_failure(self):
        bundle = evidence("display-off")
        bundle["samples"][1]["uia"]["ok"] = False
        with self.assertRaisesRegex(EvidenceError, "display contract"):
            verify_bundle(bundle)
        bundle = evidence("display-off")
        bundle["samples"][2]["fixture"]["created_ms"] += 1
        bundle["samples"][2]["ownership"]["created_ms"] += 1
        with self.assertRaisesRegex(EvidenceError, "fixture was replaced"):
            verify_bundle(bundle)

    def test_rejects_changed_control_interface(self):
        bundle = evidence("remote-desktop")
        bundle["samples"][2]["observe"]["data"]["device"]["path"] += "other"
        bundle["samples"][2]["ownership"]["device"]["path"] += "other"
        with self.assertRaisesRegex(EvidenceError, "Device interface changed"):
            verify_bundle(bundle)

    def test_rejects_stale_or_unrelated_trigger(self):
        bundle = evidence("display-off")
        bundle["independent"][1]["power"].update(notified_ms=50, generation=1)
        with self.assertRaisesRegex(EvidenceError, "without a new native notification"):
            verify_bundle(bundle)
        bundle = evidence("adapter-loss")
        bundle["independent"][1]["adapter"]["instance"] += "other"
        with self.assertRaisesRegex(EvidenceError, "used a different adapter"):
            verify_bundle(bundle)
        bundle = evidence("remote-desktop")
        bundle["independent"][1]["sessions"][-1]["connect"] = 4
        with self.assertRaisesRegex(EvidenceError, "only during a verified RDP transition"):
            verify_bundle(bundle)

    def test_rejects_stale_or_spliced_observer(self):
        bundle = evidence("display-off")
        bundle["independent"][1]["run_nonce"] = "2" * 32
        with self.assertRaisesRegex(EvidenceError, "trace scope changed"):
            verify_bundle(bundle)
        bundle = evidence("display-off")
        del bundle["independent"][2]
        with self.assertRaisesRegex(EvidenceError, "signal|sampling gap"):
            verify_bundle(bundle)
        bundle = evidence("remote-desktop")
        bundle["samples"][1]["ownership"]["ms"] = 99
        with self.assertRaisesRegex(EvidenceError, "observation is stale"):
            verify_bundle(bundle)

    def test_rejects_an_unattested_fixture_or_slot(self):
        bundle = evidence("display-off")
        bundle["samples"][2]["ownership"]["owns_slot"] = True
        with self.assertRaisesRegex(EvidenceError, "did not attest"):
            verify_bundle(bundle)
        bundle = evidence("display-off")
        bundle["samples"][2]["ownership"]["hwnd"] += 1
        with self.assertRaisesRegex(EvidenceError, "owned fixture identity disagrees"):
            verify_bundle(bundle)

    def test_intermediate_off_notification_restarts_healthy_witness(self):
        bundle = evidence("display-off")
        off = copy.deepcopy(bundle["independent"][3])
        off["ms"] += 100
        off["power"].update(value=0, notified_ms=off["ms"], generation=4)
        for row in bundle["independent"][4:]:
            row["power"].update(notified_ms=off["ms"] + 10, generation=5)
        bundle["independent"].insert(4, off)
        with self.assertRaisesRegex(EvidenceError, "three seconds"):
            verify_bundle(bundle)

    def test_coalesced_power_transition_restarts_healthy_witness(self):
        bundle = evidence("display-off")
        switched = bundle["independent"][4]
        for row in bundle["independent"][4:]:
            row["power"].update(generation=5, notified_ms=switched["ms"] - 10)
        with self.assertRaisesRegex(EvidenceError, "three seconds"):
            verify_bundle(bundle)

    def test_past_trigger_cannot_explain_a_later_suspension(self):
        bundle = evidence("display-off")
        transient = bundle["samples"][1]
        transient["backend"] = "display"
        with self.assertRaisesRegex(EvidenceError, "lacks current independent evidence"):
            verify_bundle(bundle)

    def test_ccd_failure_only_allowed_during_witnessed_remote_takeover(self):
        bundle = evidence("display-off")
        bundle["samples"][1]["observe"]["data"]["display"] = {"ok": False, "error": "CCD unavailable"}
        with self.assertRaisesRegex(EvidenceError, "only during a verified RDP transition"):
            verify_bundle(bundle)


if __name__ == "__main__":
    unittest.main()
