import unittest

from run_e3_calibration import WIDE_GUARD_MODE, checked_frame, grant_terms, verify_clock
from run_e3_cursor import signature
from run_e3_cursor import contains
from run_e3_setup_trial import within_edge


class CalibrationClockTests(unittest.TestCase):
    def setUp(self):
        self.key = bytes([17]) * 32
        self.issued = 1_796_251_006_250_838_300
        self.observed_raw = self.issued + 3_054_634_000
        self.request = dict(action="cross-baseline", runNonce="a" * 32, requestId="b" * 32,
                            signature="c" * 64, issuedUnixNs=self.issued,
                            expiresUnixNs=self.issued + 13_000_000_000)
        self.receipt = dict(signature="d" * 64, dispatchedUnixNs=self.observed_raw + 88_790_700)
        self.raw = dict(delta=[-8, 0], flags=0, buttonFlags=0, observedUnixNs=self.observed_raw)

    def clock(self, **changes):
        value = {field: self.request[field] for field in ("action", "runNonce", "requestId")}
        value.update(requestSignature=self.request["signature"], receiptSignature=self.receipt["signature"],
                     lowerGuestUnixNs=self.observed_raw - 120_000_000,
                     upperGuestUnixNs=self.observed_raw + 60_000_000)
        value.update(changes)
        value["signature"] = signature(self.key, b"clock", value)
        return value

    def verify(self, clock, observed=None):
        if observed is None:
            observed = self.observed_raw + 250_000_000
        return verify_clock(clock, self.request, self.receipt, signature, self.key, observed)

    def test_raw_motion_uses_guest_bracket_with_host_clock_ahead(self):
        self.assertLess(self.raw["observedUnixNs"], self.receipt["dispatchedUnixNs"])
        self.assertEqual(checked_frame([self.raw], [-8, 0], self.verify(self.clock())), self.raw)

    def test_clock_binding_window_and_integrity(self):
        for changes in (dict(action="return-origin"), dict(requestId="0" * 32), dict(runNonce="0" * 32),
                        dict(requestSignature="e" * 64), dict(receiptSignature="e" * 64),
                        dict(lowerGuestUnixNs=True), dict(lowerGuestUnixNs=self.issued - 1),
                        dict(upperGuestUnixNs=self.observed_raw + 300_000_000),
                        dict(upperGuestUnixNs=self.observed_raw - 125_000_000)):
            with self.subTest(changes=changes), self.assertRaises(RuntimeError):
                self.verify(self.clock(**changes))
        with self.assertRaises(RuntimeError):
            self.verify(dict(self.clock(), lowerGuestUnixNs=self.observed_raw))
        with self.assertRaises(RuntimeError):
            self.verify(self.clock(), observed=self.request["expiresUnixNs"])

    def test_raw_outside_bracket_or_with_wrong_shape_is_refused(self):
        clock = self.verify(self.clock())
        for reports in ([], [self.raw, self.raw], [dict(self.raw, buttonFlags=1)],
                        [dict(self.raw, flags=1)], [dict(self.raw, delta=[-7, 0])],
                        [dict(self.raw, observedUnixNs=clock["lowerGuestUnixNs"] - 1)],
                        [dict(self.raw, observedUnixNs=clock["upperGuestUnixNs"] + 1)]):
            with self.subTest(reports=reports), self.assertRaises(RuntimeError):
                checked_frame(reports, [-8, 0], clock)


class OwnedEdgeTests(unittest.TestCase):
    def test_only_fresh_wide_unguarded_baseline_can_use_extended_window(self):
        self.assertEqual(grant_terms("cross-baseline", WIDE_GUARD_MODE, 10, 6),
                         (22, {"windowClass": "wide-diagnostic-baseline-22s"}))
        for action, mode in (("focus-sink", WIDE_GUARD_MODE), ("cross-guarded", WIDE_GUARD_MODE),
                             ("cross-baseline", "lease-edge-guarded-reset"), ("cross-baseline", "same-output")):
            self.assertEqual(grant_terms(action, mode, 10, 0), (13, {}))
        for started in (None, 5.99, 10.01):
            with self.subTest(started=started), self.assertRaisesRegex(RuntimeError, "native wide-baseline wait"):
                grant_terms("cross-baseline", WIDE_GUARD_MODE, 10, started)

    def test_observed_magnitude_may_vary_within_the_same_pinned_edge(self):
        span = (-1920, -1079, 0, 1)
        for position in ([-1, 0], [-6, 0], [-8, 0], [-16, 0]):
            self.assertTrue(within_edge(contains, span, [0, 0], position, 16))
        for position in ([0, 0], [1, 0], [-17, 0], [-6, 1], [-6, -1]):
            self.assertFalse(within_edge(contains, span, [0, 0], position, 16))
        self.assertFalse(within_edge(contains, (-1920, -1080, 0, 0), [0, 0], [-8, 0], 16))


if __name__ == "__main__":
    unittest.main()
