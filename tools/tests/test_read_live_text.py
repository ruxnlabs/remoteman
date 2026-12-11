"""Regression cases for scoring an observed switch at a fixed horizon."""

import importlib.util
import unittest
from pathlib import Path


spec = importlib.util.spec_from_file_location("read_live_text", Path(__file__).resolve().parents[1] / "read-live-text.py")
reader = importlib.util.module_from_spec(spec)
spec.loader.exec_module(reader)


class LiveTextTests(unittest.TestCase):
    def measure(self, rows):
        samples = [(1_000_000_000 + ms * 1_000_000, [marker, 0, text, 0, 0]) for ms, marker, text in rows]
        return reader.measure(samples, 1_000_000_000, 1000, 5, 32)

    def test_blurry_frame_restarts_the_sustained_observation(self):
        result = self.measure([(-5, 80, 90), (10, 4, 20), (20, 4, 2), (25, 4, 7), (40, 4, 2), (1000, 4, 2)])
        self.assertEqual(result["status"], "observed")
        self.assertEqual(result["first_target_marker_ms"], 10)
        self.assertEqual(result["last_nonpassing_or_trigger_ms"], 25)
        self.assertEqual(result["observed_sharp_ms"], 40)

    def test_missing_final_sample(self):
        result = self.measure([(-1, 200, 200), (30, 0, 0), (999, 0, 0)])
        self.assertEqual(result["status"], "incomplete_observation")
        self.assertNotIn("sharp_display_ns", result)

    def test_first_target_can_appear_after_the_endpoint(self):
        result = self.measure([(-50, 180, 90), (500, 140, 50), (1030, 4, 1)])
        self.assertEqual(result["status"], "first_sustained_pass_observed_after_endpoint")
        self.assertEqual(result["first_target_marker_ms"], 1030)
        self.assertEqual(result["observed_sharp_ms"], 1030)

    def test_final_marker_must_still_match(self):
        result = self.measure([(-10, 150, 100), (30, 1, 1), (1020, 100, 1)])
        self.assertEqual(result["status"], "target_missing_at_final_check")
        self.assertNotIn("sharp_display_ns", result)

    def test_preexisting_target_cannot_establish_a_switch(self):
        self.assertEqual(self.measure([(-25, 4, 2), (1020, 4, 2)])["status"], "missing_previous_scene")


if __name__ == "__main__":
    unittest.main()
