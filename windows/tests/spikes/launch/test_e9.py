"""Regression tests for E9 desktop duplication coverage."""

import unittest

from e9 import MARKER_PIXELS, output_measurement


def frame(qpc, *, marked=False, accumulated=1, masked=False):
    return {
        "present_qpc": qpc,
        "pink": MARKER_PIXELS if marked else 0,
        "accumulated": accumulated,
        "masked": masked,
    }


class CoverageTests(unittest.TestCase):
    def test_suspect_acquisition_crosses_stage_with_no_presents(self):
        before_control = [frame(20, marked=True), frame(30)]
        after_control = [frame(220, marked=True), frame(230)]
        for metadata in ({"accumulated": 2}, {"masked": True}):
            with self.subTest(metadata=metadata):
                rows = [*before_control, frame(210, **metadata), *after_control]
                result = output_measurement(rows, before=100, limit=200, frequency=1000)
                self.assertEqual(result["positiveFrames"], 0)
                self.assertIsNone(result["exposureMs"])
                self.assertEqual(result["maskedOrAccumulatedQpc"], [210])

    def test_suspect_acquisition_after_valid_post_boundary_frame(self):
        rows = [frame(20, marked=True), frame(30), frame(200),
                frame(210, accumulated=2), frame(220, marked=True), frame(230)]
        result = output_measurement(rows, before=100, limit=200, frequency=1000)
        self.assertEqual(result["exposureMs"], 0)
        self.assertEqual(result["maskedOrAccumulatedQpc"], [])
