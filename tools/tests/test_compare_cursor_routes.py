"""Run with python3 -IB tools/tests/test_compare_cursor_routes.py."""

import csv
import io
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


HERE = Path(__file__).resolve().parent
SCRIPT = HERE.parent / "compare-cursor-routes.py"
CLICKS = (
    "remoteman: cursor down vs Windows query downs=4 matched=4 unanswered=0 motion_mismatch=0"
    " invalid=0 no_frame=0 ambiguous=0 older_250ms=0 hidden=0 resized=0 invalid_frame=0"
    " motion_ahead=0 host_px_last=4 shown[n=4 p95=1.25 max=1.25 >2px=0.00%]"
    " motion_id_gap[known=0 unknown=4 behind=0] predicted[n=4 p95=9.00 max=9.00 >2px=100.00%]"
    " shadow[n=0] paired_predicted[n=0] paired_shadow[n=0]\n"
)


def report(route):
    counts = "direct=150 fallback=20" if route == "direct" else "direct=0 fallback=0"
    return (
        f"remoteman: cursor route={route}\n"
        f"remoteman: raw batches offered=200 {counts} observed=160 unobserved=40 unobserved_pct=20.00\n"
        "remoteman: cursor timing ms (last 16384 per group)"
        " callback_to_present[n=159 p50=1.00 p95=3.00 p99=5.00] skipped_over_250ms=1"
        " oldest_callback_to_present[n=158 p50=2.00 p95=4.00 p99=8.00]"
        " video_received_to_present_moving[n=120 p50=3.00 p95=5.00 p99=7.00]"
        " video_received_to_present_idle[n=110 p50=2.00 p95=3.00 p99=4.00]\n"
    )


def continuous():
    return (
        "remoteman: capture prediction=true mice=1 click=true local=true captured=true"
        " direct=true abba=false stable=true shadow=false t_s=12.000000\n"
        "remoteman: cursor history frames=240 raw=202 waits=244 frame_limit=16384 raw_limit=65536"
        " wait_limit=16384 quiet_ms=16 stall_ms=16\n"
        "remoteman: cursor cadence ms frame[n=0] video[n=0] next_drawable[n=0] failed=0"
        " move_active[n=5 p50=1.20 p95=7.20 p99=7.20 max=7.20 peak_s=12.800000]"
        " move_pause[n=0] move_sparse[n=0] unknown=0 stall_duration[n=0]\n"
        "remoteman: cursor corrections same_id_px[n=0] tail_px[n=0] tail_since_raw_ms[n=0]\n"
        "remoteman: cursor second s=12 steps=4 gt_240hz=1 gt_120hz=0 peak_s=12.800000 gap_ms=7.20"
        " raw=7 oldest_ms=6.20 max_frame_ms=4.00 max_drawable_ms=5.50\n"
        "remoteman: cursor second s=13 steps=1 gt_240hz=0 gt_120hz=0 peak_s=13.050000 gap_ms=1.20"
        " raw=1 oldest_ms=0.20 max_frame_ms=1.20 max_drawable_ms=na\n"
        + report("direct") + CLICKS
        + "".join(
            f"remoteman: cursor click id={i} t_s=13.000000 gap=na shown_px=1.25 predicted_px=9.00"
            " shown_before_px=1.25 predicted_before_px=9.00 host_change_px=0.00 shown_predicted_px=7.75"
            " model_gap_px=0.00 frame_ms=1.00 event_send_ms=0.50 anchor_ms=2.00 pending=1 oldest_ms=1.00"
            " reply_ms=7.00 next_rx_ms=na next_rx_change_px=na source=raw switch_ms=na turn_ms=na\n"
            for i in [3, 5, 7, 9]
        )
        + "remoteman: cursor paths main=30 lock=18 overlay=1 stale=0 size=0 prediction=1"
        " unanchored=2 appkit=4 switches=4 reversals=10 anchor_ms[n=0]\n"
    )


class CursorRoutes(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(dir=HERE)
        self.addCleanup(directory.cleanup)
        self.paths = [Path(directory.name) / str(i) for i in range(4)]
        for path, route in zip(self.paths, ("main", "direct", "direct", "main")):
            path.write_text(report(route))

    def compare(self, *paths):
        result = subprocess.run([sys.executable, "-IB", SCRIPT, *(paths or self.paths)],
                                text=True, capture_output=True)
        self.assertNotIn("PRIVATE", result.stdout + result.stderr)
        return result

    def reject(self, *paths):
        result = self.compare(*paths)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertIn("A2", result.stderr)

    def test_separate_runs_and_shown_only(self):
        self.paths[1].write_text("PRIVATE\n" + report("direct").replace("p99=8", "p99=9")
                                 + CLICKS + "PRIVATE\n")
        result = self.compare()
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = list(csv.DictReader(io.StringIO(result.stdout)))
        self.assertEqual([r["run"] for r in rows], ["A1", "B1", "B2", "A2"])
        self.assertEqual([r["oldest_p99_ms"] for r in rows], ["8.00", "9.00", "8.00", "8.00"])
        for key, value in dict(newest_n="159", newest_p50_ms="1.00", video_idle_p95_ms="3.00",
                               video_moving_n="120", direct_pct="75.00", unobserved="40",
                               shown_n="4", shown_p95_px="1.25").items():
            self.assertEqual(rows[1][key], value)
        self.assertEqual(rows[0]["shown_n"], "")
        self.assertIn("small shown click sample", result.stderr)

    def test_single_session(self):
        events = "".join(
            f"remoteman: ABBA start {i} seconds=7\nPRIVATE\nremoteman: ABBA result {i}\n" + report(route)
            for i, route in enumerate(["main", "direct", "direct", "main"], start=1)
        )
        session = events + "remoteman: ABBA complete\n"
        self.paths[0].write_text(session)
        result = self.compare(self.paths[0])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(result.stdout.splitlines()), 5)
        for invalid in [events, session + session, session.replace("result 3", "result 2")]:
            self.paths[0].write_text(invalid)
            self.assertNotEqual(self.compare(self.paths[0]).returncode, 0)

    def test_missing_and_small_samples(self):
        self.paths[0].write_text(report("main").replace("n=158", "n=5").replace(
            "n=110 p50=2.00 p95=3.00 p99=4.00", "n=0") + CLICKS.replace(
            "n=4 p95=1.25 max=1.25 >2px=0.00%", "n=0").replace("hidden=0", "hidden=4"))
        result = self.compare()
        self.assertEqual(result.returncode, 0, result.stderr)
        row = next(csv.DictReader(io.StringIO(result.stdout)))
        self.assertEqual((row["video_idle_n"], row["video_idle_p99_ms"]), ("0", ""))
        self.assertEqual((row["shown_n"], row["shown_p95_px"]), ("0", ""))
        self.assertIn("no video_idle", result.stderr)
        self.assertIn("small oldest", result.stderr)

    def test_reject_mixed_or_invalid_reports(self):
        good = report("main")
        for bad in (good * 2, good.split("\n", 1)[1], good + "PRIVATE\n" + CLICKS,
                    good.replace("raw batches", "PRIVATE\nremoteman: raw batches"),
                    good.replace("route=main", "route=direct"), good.replace("direct=0", "direct=1"),
                    good.replace("p50=1.00", "p50=PRIVATE"), good.replace("p95=4.00", "p95=9.00"),
                    good.replace("unobserved=40", "unobserved=41"), good.replace("20.00", "0.00"),
                    good.replace("n=159", "n=160"), good + CLICKS.replace("1.25", "nan"),
                    good + CLICKS.replace("shown[n=4", "shown[n=5")):
            with self.subTest(bad=bad):
                self.paths[3].write_text(bad)
                self.reject()

    def test_reject_duplicate_file_and_unused_direct_path(self):
        self.reject(*self.paths[:3], self.paths[0])
        self.paths[2].write_text(report("direct").replace("direct=150", "direct=0"))
        result = self.compare()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("B2", result.stderr)
        self.assertEqual(result.stdout, "")

    def test_bounded_series(self):
        self.paths[0].write_text(report("main").replace("offered=200", "offered=25000")
                                 .replace("observed=160", "observed=20000")
                                 .replace("unobserved=40", "unobserved=5000")
                                 .replace("n=159", "n=16384"))
        result = self.compare()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")

    def test_continuous_direct_and_clicks(self):
        path = self.paths[0]
        path.write_text("PRIVATE\n" + continuous())
        result = self.compare("--direct", path)
        self.assertEqual(result.returncode, 0, result.stderr)
        row, = csv.DictReader(io.StringIO(result.stdout))
        self.assertEqual((row["lock"], row["move_active_p99_ms"], row["before_n"]), ("18", "7.20", "4"))
        result = self.compare("--clicks", path)
        self.assertEqual(result.returncode, 0, result.stderr)
        clicks = list(csv.DictReader(io.StringIO(result.stdout)))
        self.assertEqual([r["id"] for r in clicks], ["3", "5", "7", "9"])
        self.assertEqual((clicks[1]["gap"], clicks[1]["host_change_px"]), ("", "0.00"))
        path.write_text(continuous().replace("raw=202", "raw=201").replace("frames=240", "frames=18000"))
        result = self.compare("--direct", path)
        self.assertIn("missing raw timestamps", result.stderr)
        self.assertIn("reached capacity", result.stderr)

    def test_seconds_and_missing_or_impossible_peaks(self):
        path = self.paths[0]
        good = continuous()
        path.write_text(good)
        result = self.compare("--seconds", path)
        self.assertEqual(result.returncode, 0, result.stderr)
        a, b = csv.DictReader(io.StringIO(result.stdout))
        self.assertEqual((a["gap_ms"], a["oldest_ms"], b["max_drawable_ms"]), ("7.20", "6.20", ""))
        for bad in [good.replace("steps=4", "steps=1"), good.replace("gt_240hz=1", "gt_240hz=9"),
                    good.replace("s=13 steps=", "s=12 steps="), good.replace("gap_ms=7.20", "gap_ms=9.20"),
                    good.replace("oldest_ms=6.20", "oldest_ms=9.20"), good.replace("raw=7 ", "raw=PRIVATE ")]:
            path.write_text(bad)
            result = self.compare("--seconds", path)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")

    def test_direct_refuses_mixed_profiles_and_truncated_details(self):
        good = continuous()
        for bad in [good + good, good + "remoteman: ABBA complete\n",
                    good.replace("mice=1", "mice=0"), good.replace("local=true", "local=false"),
                    good.replace("lock=18", "lock=17"), good.replace("max=7.20", "max=1.00"),
                    good.replace("cursor click id=5", "PRIVATE"), good.replace("id=5", "id=3"),
                    good.replace("source=raw", "source=PRIVATE"), good.replace("gap=na", "gap=na x=PRIVATE")]:
            with self.subTest(bad=bad):
                self.paths[0].write_text(bad)
                result = self.compare("--direct", self.paths[0])
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")

    def test_recapture_requires_opt_in_and_one_report(self):
        path = self.paths[0]
        first, rest = continuous().split("\n", 1)
        second = first.replace("t_s=12.000000", "t_s=12.500000")
        twice = "\n".join((first, second, rest))
        path.write_text(twice)
        self.assertNotEqual(self.compare("--direct", path).returncode, 0)
        result = self.compare("--recaptured", "--direct", path)
        self.assertEqual(result.returncode, 0, result.stderr)
        row, = csv.DictReader(io.StringIO(result.stdout))
        self.assertEqual((row["captures"], row["last_capture_s"]), ("2", "12.500000"))
        self.assertIn("whole connection", result.stderr)
        for bad in [twice + continuous(), twice.replace(second, first), continuous() + second,
                    twice.replace(first, first.replace("direct=true", "direct=false")),
                    twice.replace(second, second.replace("abba=false", "abba=true"))]:
            path.write_text(bad)
            self.assertNotEqual(self.compare("--recaptured", "--clicks", path).returncode, 0)

    def test_direct_without_down(self):
        path = self.paths[0]
        path.write_text("".join(line for line in continuous().splitlines(True)
                                if not line.startswith(("remoteman: cursor click ", "remoteman: cursor down "))))
        result = self.compare("--clicks", path)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(result.stdout.splitlines()), 1)
        self.assertIn("no pre-down", result.stderr)


if __name__ == "__main__":
    unittest.main()
