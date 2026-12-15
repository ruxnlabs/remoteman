"""Run with python3 -IB tools/tests/test_read_input_timing.py."""

import json
import runpy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


SCRIPT = Path(__file__).resolve().parents[1] / "read-input-timing.py"
report = runpy.run_path(str(SCRIPT))["report"]
HOST = ("id,kind,route,seq,recv,queued,dequeued,desk_start,desk_end,desktop,"
        "before_start,before_end,send_start,send_end,after_start,after_end,"
        "done,requested,accepted,tagged")
APP = "id,kind,get,dispatch"


def capture(rows, role="host", run=7, freq=10_000_000):
    header = HOST if role == "host" else APP
    return "\n".join([f"#rm-input-v1,{role},{run},{freq}", header, *rows, f"#end,{len(rows)},0", ""])


def worker_capture(rows):
    return capture(rows).replace("#rm-input-v1", "#rm-input-v2").replace(HOST, HOST + ",worker,desk_path")


def event(i, kind="rel", **changes):
    t = i * 10_000
    row = dict(zip(HOST.split(","), [
        i, kind, "stream", 0, t, t+10, t+30, t+31, t+34, 1, 0, 0,
        t+50, t+110, 0, 0, t+157, 1, 1, 1,
    ]))
    row.update(changes)
    return ",".join(map(str, row.values()))


class InputTiming(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.host = Path(directory.name) / "host.csv"
        self.app = Path(directory.name) / "app.csv"

    def cli(self, *files):
        return subprocess.run([sys.executable, "-IB", SCRIPT, *files],
                              capture_output=True, text=True)

    def test_worker_with_fallback_fast_and_skipped_checks_matches_v1_app(self):
        self.host.write_text(worker_capture([
            event(1) + ",1,fallback", event(2, desk_end=20032) + ",1,fast",
            event(3, requested=0, accepted=0, tagged=0, desktop=0, desk_start=0,
                  desk_end=0, send_start=0, send_end=0) + ",1,none",
        ]))
        self.app.write_text(capture(["1,move,10072,10123", "2,move,20072,20123"], "app"))
        data = report(self.host, self.app)
        self.assertEqual(data["app"]["matched"], 2)
        group = data["by_kind"]["rel"]
        self.assertTrue(group["worker"])
        self.assertEqual(group["desktop_checks"], {"fallback": 1, "fast": 1, "none": 1})
        phases = group["phases"]
        self.assertEqual(phases["desktop_full"]["n"], 0)
        self.assertEqual(phases["desktop_fast"]["p50_us"], 0.1)
        self.assertEqual(phases["desktop_fallback"]["p50_us"], 0.3)
        self.assertEqual(phases["dequeued_to_desk"]["n"], 2)
        self.assertEqual(phases["desktop"]["n"], 2)
        self.host.write_text(worker_capture([event(1) + ",0,full"]))
        self.assertFalse(report(self.host)["by_kind"]["rel"]["worker"])

    def test_worker_report_rejects_mixed_modes_and_unconfirmed_fast_checks(self):
        for rows in [
            [event(1) + ",1,full", event(2) + ",0,full"], [event(1) + ",2,full"],
            [event(1) + ",0,unknown"], [event(1) + ",1,none"],
            [event(1, desktop=0) + ",1,fast"], [event(1)],
        ]:
            with self.subTest(rows=rows):
                self.host.write_text(worker_capture(rows))
                with self.assertRaises(ValueError):
                    report(self.host)

    def test_receive_during_send_and_distinct_phase_boundaries(self):
        self.host.write_text(capture([event(
            1, "button_down", route="preview", seq=95, before_start=10035,
            before_end=10042, after_start=10111, after_end=10120,
        )]).replace("\n", "\r\n"))
        self.app.write_text(capture(["1,button_down,10072,10123"], "app"))
        result = self.cli(self.host, self.app)
        self.assertEqual(result.returncode, 0, result.stderr)
        data = json.loads(result.stdout)
        self.assertEqual(data["app"]["matched"], 1)
        group = data["by_kind"]["button_down"]
        self.assertEqual(group["routes"], {"preview": 1})
        expected = {
            "recv_to_queued": 1, "queued_to_dequeued": 2, "desktop": 0.3,
            "cursor_before": 0.7, "cursor_after": 0.9, "send_input": 6,
            "queued_to_send_end": 10, "recv_to_send_end": 11,
            "queued_to_done": 14.7, "recv_to_done": 15.7,
            "send_start_to_get": 2.2, "send_start_to_dispatch": 7.3,
            "queued_to_get": 6.2, "queued_to_dispatch": 11.3,
            "recv_to_get": 7.2, "recv_to_dispatch": 12.3,
        }
        self.assertEqual({k: p["p50_us"] for k, p in group["phases"].items()}, expected)
        self.assertTrue(all(p["weak_n"] for p in group["phases"].values()))

    def test_host_only_nearest_rank_routes_and_exact_threshold(self):
        rows = [event(i, send_end=i*10000+50+10*i, done=i*10000+2000)
                for i in range(1, 101)]
        rows.append(event(101, route="datagram", send_end=1011051, done=1012000))
        self.host.write_text(capture(rows))
        result = self.cli(self.host)
        self.assertEqual(result.returncode, 0, result.stderr)
        data = json.loads(result.stdout)
        self.assertIsNone(data["app"])
        group = data["by_kind"]["rel"]
        self.assertNotIn("recv_to_get", group["phases"])
        self.assertEqual(group["phases"]["cursor_after"]["n"], 0)
        send = group["phases"]["send_input"]
        self.assertEqual(send["n"], 101)
        self.assertEqual([send[f"p{q}_us"] for q in (50, 95, 99)], [51, 96, 100])
        self.assertEqual((send["max_us"], send["max_id"], send["max_route"]),
                         (100.1, 101, "datagram"))
        self.assertEqual((send["gt_100us"], send["gt_100us_fraction"]), (1, 1/101))
        self.assertFalse(group["by_route"]["stream"]["phases"]["send_input"]["weak_n"])
        self.assertEqual(group["by_route"]["datagram"]["min_nonempty_n"], 1)

    def test_skipped_failed_partial_untagged_and_independent_probes(self):
        self.host.write_text(capture([
            event(1, requested=0, accepted=0, tagged=0, desktop=0, desk_start=0,
                  desk_end=0, send_start=0, send_end=0),
            event(2, accepted=0, desktop=0, send_end=20150),
            event(3, requested=2, accepted=1),
            event(4, tagged=0), event(5, "button_down", after_start=50120, after_end=50120),
        ]))
        self.app.write_text(capture([f"{i},move,{i*10000+70},{i*10000+80}" for i in range(1, 5)], "app"))
        data = report(self.host, self.app)
        group = data["by_kind"]["rel"]
        for key, n in {"skipped": 1, "failed": 2, "partial": 1, "desktop_failed": 1,
                       "accepted": 1, "untagged_accepted": 1, "eligible": 0}.items():
            self.assertEqual(group[key], n, key)
        for key, n in {"recv_to_queued": 4, "desktop": 3, "send_input": 1,
                       "queued_to_send_end": 1, "recv_to_send_end": 1, "recv_to_get": 0}.items():
            self.assertEqual(group["phases"][key]["n"], n, key)
        probes = data["by_kind"]["button_down"]["phases"]
        self.assertEqual(probes["cursor_after"]["max_us"], 0)
        self.assertEqual(probes["cursor_before"]["n"], 0)
        issues = data["app"]["issues"]
        self.assertEqual(issues["not_accepted"]["ids"], [1, 2, 3])
        self.assertEqual(issues["untagged"]["ids"], [4])
        self.assertEqual(issues["missing"]["ids"], [5])

    def test_unique_id_only_and_no_repair_across_gaps(self):
        self.host.write_text(capture([event(i) for i in range(1, 9)] + [event(9, "abs")]))
        self.app.write_text(capture([
            "1,move,10050,10050", "2,move,20060,20080", "2,key_up,20080,20090",
            "4,key_down,40060,40070", "5,move,50048,50052", "6,move,60049,60050",
            "7,move,70060,70059", "8,move,80070,0", "9,move,90060,90070",
            "65535,move,100000,100010",
        ], "app"))
        data = report(self.host, self.app)
        app = data["app"]
        self.assertEqual((app["matched"], app["eligible"], app["unmatched_eligible"]), (2, 9, 7))
        self.assertEqual((app["unmatched_rows"], app["duplicate_extra_rows"]), (8, 1))
        for key, i in {"duplicate": 2, "missing": 3, "wrong_kind": 4, "early": 5,
                       "one_tick_early": 6, "dispatch_before_get": 7,
                       "missing_timestamp": 8, "unknown_id": 65535}.items():
            self.assertEqual(app["issues"][key], {"n": 1, "ids": [i]})
        rel = data["by_kind"]["rel"]
        self.assertEqual(rel["phases"]["send_input"]["n"], 8)
        self.assertEqual(rel["phases"]["recv_to_get"]["n"], 1)
        self.assertEqual(rel["phases"]["send_start_to_get"]["max_us"], 0)
        self.assertEqual(data["by_kind"]["abs"]["phases"]["recv_to_dispatch"]["max_id"], 9)

    def test_exact_ticks_large_qpc_and_one_tick_reversal(self):
        base = 2**62
        self.host.write_text(capture([event(
            1, "key_up", seq=2**64-1, recv=base, queued=base+2, dequeued=base+1,
            desk_start=base+3, desk_end=base+4, send_start=base+5,
            send_end=base+6, done=base+7,
        )], freq=3_000_000))
        group = report(self.host)["by_kind"]["key_up"]
        self.assertEqual(group["dequeued_one_tick_early"], 1)
        self.assertEqual(group["phases"]["queued_to_dequeued"]["n"], 0)
        self.assertEqual(group["phases"]["send_input"]["p99_us"], 1/3)

    def test_empty_app_counts_missing_without_changing_host_phases(self):
        self.host.write_text(capture([event(1, "key_down"), event(2, "button_up")]))
        self.app.write_text(capture([], "app"))
        solo = report(self.host)
        paired = report(self.host, self.app)
        self.assertEqual(paired["app"]["issues"]["missing"]["ids"], [1, 2])
        for kind in ("key_down", "button_up"):
            phases = paired["by_kind"][kind]["phases"]
            self.assertEqual(phases["send_start_to_get"], {"n": 0, "weak_n": True})
            for name, stats in solo["by_kind"][kind]["phases"].items():
                self.assertEqual(phases[name], stats)

    def test_app_capacity_counts_duplicate_rows(self):
        self.host.write_text(capture([event(1)]))
        self.app.write_text(capture(["1,move,10060,10070"] * 65536, "app"))
        with self.assertRaisesRegex(ValueError, "capacity"):
            report(self.host, self.app)

    def test_reject_incomplete_or_corrupt_capture_on_either_side(self):
        for role, path, row in [("host", self.host, event(1)), ("app", self.app, "1,move,10060,10070")]:
            self.host.write_text(capture([event(1)]))
            valid = capture([row], role)
            files = [self.host] if role == "host" else [self.host, self.app]
            for bad in [
                valid.split("#end")[0], valid.replace("#end,1", "#end,2"),
                valid.replace("#end,1,0", "#end,1,1"), valid+"\n", "\ufeff"+valid,
                valid.replace(",7,", ",0,"), valid.replace(",7,", ",256,"),
                valid.replace("10000000", "0"), valid.replace("10000000", str(2**63)),
                valid.replace("id,kind", "kind,id"), valid.replace(row, row+","),
                valid.replace(row, "65536"+row[1:]), valid.replace(row, "0"+row[1:]),
                valid.replace(row, "+1"+row[1:]), valid.replace(row, "１"+row[1:]),
                valid.replace(row, "1,PRIVATE," + row.split(",", 2)[2]),
            ]:
                with self.subTest(role=role, bad=bad):
                    path.write_text(bad)
                    with self.assertRaises(ValueError):
                        report(*files)
            path.write_bytes(b"\xff")
            with self.assertRaises(ValueError):
                report(*files)

    def test_reject_invalid_host_structure(self):
        for rows in [
            [event(1), event(1)], [event(1), event(3)], [event(1, seq=2**64)],
            [event(1, accepted=2)], [event(1, requested=2**32)], [event(1, tagged=2)],
            [event(1, route="datagram", seq=1)], [event(1, route="preview", seq=0)],
            [event(1, route="unknown")], [event(1, recv=0)], [event(1, queued=9999)],
            [event(1, dequeued=10008)], [event(1, desk_end=10030)], [event(1, desktop=2)],
            [event(1, send_start=0)], [event(1, send_end=10160)], [event(1, done=2**63)],
            [event(1, after_start=10120)], [event(1, before_start=10040, before_end=10051)],
            [event(1, requested=0, accepted=0, tagged=0)],
        ]:
            with self.subTest(rows=rows):
                self.host.write_text(capture(rows))
                with self.assertRaises(ValueError):
                    report(self.host)

    def test_no_partial_output_for_incompatible_files(self):
        self.host.write_text(capture([event(1)]))
        for app in [capture([], "app", run=8), capture([], "app", freq=1),
                    capture([], "host"), capture(["1,PRIVATE,1,2"], "app")]:
            self.app.write_text(app)
            result = self.cli(self.host, self.app)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertNotIn("PRIVATE", result.stderr)
            self.assertNotIn("Traceback", result.stderr)


if __name__ == "__main__":
    unittest.main()
