import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from check import check_e8


NONCES = {"baseline": "a" * 32, "challenge": "b" * 32, "guarded": "c" * 32}


def write_log(path: Path, events: list[dict]) -> None:
    path.write_text("\n".join(json.dumps(row) for row in events), encoding="utf-8")


def key_log(nonce: str, keys: list[tuple[int, int, bool]]) -> list[dict]:
    rows = [{"event": "ready", "run_nonce": nonce}]
    rows.extend({"event": "key", "run_nonce": nonce, "elapsed_ms": index,
                 "vk": vk, "scan": scan, "repeat": 1, "down": down, "extended": False}
                for index, (vk, scan, down) in enumerate(keys, start=1))
    rows.append({"event": "done", "run_nonce": nonce})
    return rows


def event_log(nonce: str, challenger: bool) -> list[dict]:
    return [
        {"event": "ready", "run_nonce": nonce, "fixture_foreground": False},
        {"event": "foreground", "run_nonce": nonce, "fixture": challenger},
        {"event": "done", "run_nonce": nonce},
    ]


class CheckE8Tests(unittest.TestCase):
    def test_rejects_a_spliced_event_record(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            expected = [(0x41, 0x1E, down) for down in (True, False)]
            paths = {
                "keys_baseline": root / "baseline-keys.jsonl",
                "keys_challenge": root / "challenge-keys.jsonl",
                "events_challenge": root / "challenge-events.jsonl",
                "keys_guarded": root / "guarded-keys.jsonl",
                "events_guarded": root / "guarded-events.jsonl",
                "challenger_text": root / "challenger.txt",
            }
            write_log(paths["keys_baseline"], key_log(NONCES["baseline"], expected))
            write_log(paths["keys_challenge"], key_log(NONCES["challenge"], []))
            write_log(paths["events_challenge"], event_log(NONCES["challenge"], True))
            write_log(paths["keys_guarded"], key_log(NONCES["guarded"], expected))
            guarded_events = event_log(NONCES["guarded"], True)
            guarded_events[1]["run_nonce"] = "b" * 32
            write_log(paths["events_guarded"], guarded_events)
            paths["challenger_text"].write_text("", encoding="utf-8")
            args = type("Args", (), {"sequence": "a", **paths})()
            with self.assertRaisesRegex(ValueError, "record run nonce mismatch"):
                check_e8(args)

    def test_rejects_reused_phase_nonce(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            expected = [(0x41, 0x1E, down) for down in (True, False)]
            paths = {
                "keys_baseline": root / "baseline-keys.jsonl",
                "keys_challenge": root / "challenge-keys.jsonl",
                "events_challenge": root / "challenge-events.jsonl",
                "keys_guarded": root / "guarded-keys.jsonl",
                "events_guarded": root / "guarded-events.jsonl",
                "challenger_text": root / "challenger.txt",
            }
            write_log(paths["keys_baseline"], key_log(NONCES["baseline"], expected))
            write_log(paths["keys_challenge"], key_log(NONCES["baseline"], []))
            write_log(paths["events_challenge"], event_log(NONCES["baseline"], True))
            write_log(paths["keys_guarded"], key_log(NONCES["guarded"], expected))
            write_log(paths["events_guarded"], event_log(NONCES["guarded"], True))
            paths["challenger_text"].write_text("", encoding="utf-8")
            args = type("Args", (), {"sequence": "a", **paths})()
            with self.assertRaisesRegex(ValueError, "distinct run nonces"):
                check_e8(args)


if __name__ == "__main__":
    unittest.main()
