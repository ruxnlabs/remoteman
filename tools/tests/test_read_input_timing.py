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
EXTRA = "target_x,target_y,area_left,area_top,area_width,area_height,clock_qpc,clock_us,clock_span"
AREA = "-576,-482,-1280,-960,1280,960"
EMPTY = ",,,,,"
PRESS = ("remoteman: cursor absolute event_ns=1250000000 send_ns=1262000000 event_send_ns=12000000 "
         "click=46 motion=45 shown_x=352 shown_y=239 logical_x=370 logical_y=234 target_x=352 "
         "target_y=239 width=640 height=480 frame_age_ns=125000000 source=raw late=1 "
         "mode=presented origin=presented")
CLOCK = ("remoteman: input clock run=7 seq=46 kind=button_down event_ns=0 "
         "mac_ns=1262100000 host_us=323400 rtt_us=500 span_ns=4000")
STAGES = (" raw_ns=1251750000 monitor_ns=1251500000 route_ns=1251750000 "
          "lock_ns=1252000000 core_end_ns=1262120000 path=early")
RAW_STAGES = (" raw_ns=1261750000 monitor_ns=na route_ns=1261800000 "
              "lock_ns=1261900000 core_end_ns=1262120000 path=raw")
RAW_PRESS = PRESS.replace("event_ns=1250000000", "event_ns=na").replace(
    "event_send_ns=12000000", "event_send_ns=na") + RAW_STAGES
FALLBACK = "remoteman: cursor raw fallback raw_ns=1251750000 down=1 reason=presentation"


def capture(rows, role="host", run=7, freq=10_000_000):
    header = HOST if role == "host" else APP
    return "\n".join([f"#rm-input-v1,{role},{run},{freq}", header, *rows, f"#end,{len(rows)},0", ""])


def worker_capture(rows):
    return capture(rows).replace("#rm-input-v1", "#rm-input-v2").replace(HOST, HOST + ",worker,desk_path")


def position_capture(rows):
    return capture(rows, "app").replace("#rm-input-v1", "#rm-input-v2").replace(APP, APP + ",desktop_x,desktop_y,shift")


def v3_capture(rows):
    return worker_capture(rows).replace("#rm-input-v2", "#rm-input-v3").replace(
        "worker,desk_path", "worker,desk_path," + EXTRA)


def v3_event(i, kind="button_down", seq=46, area=AREA, sample=None, **changes):
    if sample is None:
        sample = f"{i * 10000 + 167},323500,20"
    return event(i, kind, seq=seq, **changes) + f",1,fast,{area},{sample}"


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
        self.mac = Path(directory.name) / "mac.log"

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

    def test_positions_match_by_id_and_preserve_timing_with_both_host_versions(self):
        events = [event(1, "button_down"), event(2, "rel"), event(3, "key_up"), event(4, "button_up")]
        messages = ["4,button_up,40070,40080,0,-80,0", "2,move,20070,20080,,,",
                    "3,key_up,30070,30080,,,", "1,button_down,10070,10080,-34688,0,1"]
        for host in (capture(events), worker_capture([e + ",1,fast" for e in events])):
            self.host.write_text(host)
            self.app.write_text(position_capture(messages))
            data = report(self.host, self.app)
            self.assertEqual(data["app"].pop("buttons"), [
                {"id": 1, "kind": "button_down", "desktop_x": -34688, "desktop_y": 0, "shift": 1},
                {"id": 4, "kind": "button_up", "desktop_x": 0, "desktop_y": -80, "shift": 0},
            ])
            self.app.write_text(capture([m.rsplit(",", 3)[0] for m in messages], "app"))
            self.assertEqual(data, report(self.host, self.app))

    def test_positions_exclude_unmatched_or_ambiguous_messages(self):
        self.host.write_text(capture([event(1, "button_down"), event(2, "button_down", tagged=0),
                                      event(3, "button_down"), event(4, "button_up"), event(5, "button_up")]))
        self.app.write_text(position_capture([
            "1,button_down,10070,10080,1,1,0", "1,button_down,10081,10082,2,2,1",
            "2,button_down,20070,20080,3,3,1", "3,button_down,30010,30020,4,4,0",
            "4,button_down,40070,40080,5,5,0", "5,button_up,50070,50080,-2147483648,2147483647,0",
            "6,button_up,60070,60080,6,6,1",
        ]))
        app = report(self.host, self.app)["app"]
        self.assertEqual(app["buttons"], [
            {"id": 5, "kind": "button_up", "desktop_x": -(1 << 31), "desktop_y": (1 << 31)-1, "shift": 0},
        ])
        for issue, ident in [("duplicate", 1), ("untagged", 2), ("early", 3), ("wrong_kind", 4), ("unknown_id", 6)]:
            self.assertEqual(app["issues"][issue]["ids"], [ident])

    def test_positions_require_complete_signed_pixels_and_shift_only_on_buttons(self):
        self.host.write_text(capture([event(1, "button_down")]))
        for row in [
            *("1,button_down,10070,10080," + fields for fields in (
                ",,", "1,,0", ",2,1", "0,0,", "1,2,2", "0,+2,0", "-2147483649,0,0",
                "0,2147483648,1", "0,１,0", "0,--1,1", "0,1,00", "0,1",
            )),
            "1,move,10070,10080,0,0,0", "1,key_up,10070,10080,,,1", "1,key_down,10070,10080,1,,",
        ]:
            with self.subTest(row=row):
                self.app.write_text(position_capture([row]))
                with self.assertRaisesRegex(ValueError, "app line 3"):
                    report(self.host, self.app)

    def test_v3_legacy_click_uses_previous_area_and_button_clock(self):
        self.host.write_text(v3_capture([
            v3_event(1, "abs", 45, sample="0,0,0"),
            v3_event(2, area=EMPTY, route="preview"),
        ]))
        self.app.write_text(position_capture(["2,button_down,20070,20090,-570,-474,1"]))
        self.mac.write_text(f"no unrelated log content in report\n[time] {CLOCK}\n{PRESS}\n")
        result = self.cli(self.host, self.app, "--mac", self.mac)
        self.assertEqual(result.returncode, 0, result.stderr)
        data = json.loads(result.stdout)
        self.assertEqual(data["mac"]["issues"], {})
        self.assertEqual(data["mac"]["events"], [{
            "id": 2, "seq": 46, "kind": "button_down", "motion": 45, "target_id": 1,
            "event_to_send_us": 12000, "window_x_px": 355, "window_y_px": 243,
            "window_to_shown_px": 5, "window_to_target_px": 5, "window_to_host_target_px": 5,
            "event_to_get_est_us": 12190.3, "event_to_dispatch_est_us": 12192.3,
            "rtt_us": 500, "sampling_uncertainty_us": 3, "uncertainty_us": 253,
        }])
        self.assertEqual(data["app"]["issues"]["missing"]["ids"], [1])
        self.assertTrue(data["by_kind"]["abs"]["worker"])
        self.assertEqual(data["by_kind"]["button_down"]["phases"]["desktop_fast"]["n"], 1)
        self.assertNotIn("mac", report(self.host, self.app))

    def combined(self, clock=CLOCK, press=PRESS, area=AREA, sample=None,
                 app="1,button_down,10070,10090,-576,-482,0"):
        self.host.write_text(v3_capture([v3_event(1, area=area, sample=sample)]))
        self.app.write_text(position_capture([app]))
        self.mac.write_text(press.replace("motion=45", "motion=46") + "\n" + clock + "\n")
        return report(self.host, self.app, self.mac)["mac"]

    def test_press_stages_split_dispatch_and_keep_raw_parallel(self):
        data = self.combined(press=PRESS + STAGES)
        self.assertEqual(data["issues"], {})
        event, = data["events"]
        self.assertEqual(event["monitor_minus_raw_us"], -250)
        self.assertEqual(event["raw_to_send_us"], 10250)
        self.assertNotIn("raw_to_dispatch_est_us", event)
        self.assertEqual(event["event_to_monitor_us"], 1500)
        self.assertEqual(event["monitor_to_send_us"], 10500)
        self.assertEqual(event["core_us"], 120)
        self.assertEqual(sum(event[f"{stage}_us"] for stage in (
            "event_to_monitor", "monitor_to_route", "route_to_lock", "lock_to_send")),
            event["event_to_send_us"])
        early = data["click_paths"]["early"]
        self.assertEqual((early["presses"], early["matched_shown"], early["exact_shown"]), (1, 1, 1))
        self.assertEqual(early["phases"]["event_to_monitor_us"]["p50"], 1500)
        self.assertEqual(early["phases"]["monitor_minus_raw_us"]["p99"], -250)
        self.assertNotIn("standard", data["click_paths"])
        self.assertNotIn("click_paths", self.combined())

    def test_raw_down_is_not_an_appkit_timestamp(self):
        data = self.combined(press=RAW_PRESS.replace("source=raw", "source=appkit"),
                             clock=CLOCK.replace("event_ns=0", "event_ns=1261750000"))
        self.assertEqual(data["issues"], {})
        row, = data["events"]
        self.assertEqual(row["path"], "raw")
        self.assertEqual((row["raw_to_route_us"], row["raw_to_lock_us"], row["raw_to_send_us"]),
                         (50, 150, 250))
        self.assertEqual((row["raw_to_get_est_us"], row["raw_to_dispatch_est_us"]), (440.3, 442.3))
        self.assertEqual((row["rtt_us"], row["sampling_uncertainty_us"], row["uncertainty_us"]),
                         (500, 3, 253))
        self.assertEqual(row["window_to_shown_px"], 0)
        self.assertEqual(row["window_to_target_px"], 0)
        path = data["click_paths"]["raw"]
        self.assertEqual((path["presses"], path["matched_shown"], path["exact_target"]), (1, 1, 1))
        self.assertEqual(path["phases"]["raw_to_dispatch_est_us"]["p50"], 442.3)
        for fields in (row, path["phases"]):
            self.assertFalse(any("event_to_" in k or "monitor" in k for k in fields))

    def test_raw_separates_appkit_time_and_both_points(self):
        # A later AppKit frame can disagree with the presented target used
        # for the raw press. Keep the error even in presented mode.
        press = PRESS.replace("target_x=352 target_y=239", "target_x=355 target_y=243")
        data = self.combined(press=press + RAW_STAGES)
        self.assertEqual(data["issues"], {})
        row, = data["events"]
        self.assertEqual((row["event_to_send_us"], row["raw_to_send_us"]), (12000, 250))
        self.assertEqual((row["event_to_dispatch_est_us"], row["raw_to_dispatch_est_us"]),
                         (12192.3, 442.3))
        self.assertEqual((row["shown_x_px"], row["shown_y_px"]), (352, 239))
        self.assertEqual((row["target_x_px"], row["target_y_px"]), (355, 243))
        self.assertEqual(row["target_to_shown_px"], 5)
        path = data["click_paths"]["raw"]
        self.assertEqual((path["exact_shown"], path["exact_target"], path["max_target_error_px"]), (1, 0, 5))
        for bad in (press + STAGES, press + RAW_STAGES.replace("path=raw", "path=standard"),
                    press.replace("presented", "logical") + RAW_STAGES):
            self.assertEqual(self.combined(press=bad)["issues"], {"invalid_cursor_lines": [1]})

    def test_raw_invalid_boundary_never_supplies_a_time_or_erases_positions(self):
        for bad in ("raw_ns=na", "raw_ns=0", "raw_ns=1261800001", "raw_ns=18446744073709551616",
                    "monitor_ns=1261700000", "route_ns=1261900001", "lock_ns=1262000001",
                    "core_end_ns=1261999999"):
            with self.subTest(bad=bad):
                name = bad.split("=")[0]
                press = " ".join(bad if s.startswith(name + "=") else s for s in RAW_PRESS.split())
                data = self.combined(press=press)
                self.assertEqual(data["issues"]["invalid_click_stages"], [46])
                row, = data["events"]
                self.assertEqual(row["window_to_shown_px"], 0)
                self.assertNotIn("raw_to_send_us", row)
                self.assertNotIn("raw_to_dispatch_est_us", row)
                self.assertNotIn("event_to_send_us", row)

    def test_raw_intervals_preserve_nanoseconds_and_zeroes_at_large_uptime(self):
        base = 2**62
        press = RAW_PRESS.replace("send_ns=1262000000", f"send_ns={base}").replace(
            RAW_STAGES, f" raw_ns={base-1} monitor_ns=na route_ns={base} lock_ns={base}"
                        f" core_end_ns={base+3000} path=raw")
        clock = CLOCK.replace("mac_ns=1262100000", f"mac_ns={base+2000}").replace("span_ns=4000", "span_ns=3")
        data = self.combined(press=press, clock=clock)
        self.assertEqual(data["issues"], {})
        row, = data["events"]
        self.assertEqual((row["raw_to_send_us"], row["raw_to_dispatch_est_us"]), (0.001, 94.301))
        self.assertEqual(row["uncertainty_us"], 251.0015)
        self.assertEqual(data["click_paths"]["raw"]["phases"]["lock_to_send_us"]["p50"], 0)

    def test_raw_window_timing_needs_sync_but_not_a_shown_point(self):
        for issue, changes in [
            ("missing_sync", dict(sample="0,0,0")),
            ("implausible_sync", dict(sample="10167,320000,20")),
            ("invalid_mac_time", dict(clock=CLOCK.replace("1262100000", "1262000001"))),
        ]:
            with self.subTest(issue=issue):
                data = self.combined(press=RAW_PRESS, **changes)
                self.assertEqual(data["issues"], {issue: [46]})
                row, = data["events"]
                self.assertEqual(row["raw_to_send_us"], 250)
                self.assertEqual(row["window_to_target_px"], 0)
                self.assertNotIn("raw_to_dispatch_est_us", row)
                self.assertNotIn("uncertainty_us", row)
        press = RAW_PRESS.replace("shown_x=352 shown_y=239", "shown_x=na shown_y=na")
        data = self.combined(press=press)
        self.assertEqual(data["issues"], {"missing_shown": [46]})
        path = data["click_paths"]["raw"]
        self.assertEqual((path["matched_shown"], path["matched_target"]), (0, 1))
        self.assertEqual(path["phases"]["raw_to_dispatch_est_us"]["n"], 1)

    def test_standard_without_monitor_or_raw_has_no_invented_times(self):
        data = self.combined(press=PRESS + " raw_ns=na monitor_ns=na route_ns=1262000000 "
                             "lock_ns=1262000000 core_end_ns=1262200000 path=standard")
        self.assertEqual(data["issues"], {})
        phases = data["click_paths"]["standard"]["phases"]
        self.assertNotIn("monitor_to_route_us", phases)
        self.assertNotIn("raw_to_send_us", phases)
        self.assertEqual(phases["route_to_lock_us"]["p95"], 0)

    def test_bad_optional_click_timing_keeps_coordinates(self):
        for old, new in (("path=early", "path=other"), ("monitor_ns=1251500000", "monitor_ns=na"),
                         ("1251500000", "1249999999"), ("1252000000", "1251400000"),
                         ("1262120000", "1261999999"), ("raw_ns=1251750000", "raw_ns=1262120001"),
                         (" route_ns=1251750000", ""), ("lock_ns=1252000000", "lock_ns=na")):
            with self.subTest(old=old, new=new):
                data = self.combined(press=PRESS + STAGES.replace(old, new))
                self.assertEqual(data["issues"], {"invalid_click_stages": [46]})
                self.assertEqual(data["events"][0]["window_to_shown_px"], 0)
                self.assertNotIn("click_paths", data)

    def test_abba_keeps_original_block_boundaries_and_errors(self):
        order = ["standard", "early", "early", "standard"] * 3 + ["standard"]
        rows, messages, log = [], [], []
        for i, path in enumerate(order, 1):
            seq = 45 + i
            rows.append(v3_event(i, seq=seq))
            if i != 3:  # no receiver message
                x = -574 if i == 6 else -576
                messages.append(f"{i},button_down,{10000*i+70},{10000*i+90},{x},-482,0")
            if i != 11:  # no matching Mac press, even though Windows saw it
                stages = STAGES.replace("path=early", f"path={path}")
                if path == "early":
                    stages = stages.replace("monitor_ns=1251500000", "monitor_ns=1251600000")
                log.extend([CLOCK.replace("seq=46", f"seq={seq}"),
                            PRESS.replace("click=46 motion=45", f"click={seq} motion={seq}") + stages])
        self.host.write_text(v3_capture(rows))
        self.app.write_text(position_capture(messages))
        self.mac.write_text("\n".join(reversed(log)))
        result = self.cli(self.host, self.app, "--mac", self.mac, "--mac-abba")
        self.assertEqual(result.returncode, 0, result.stderr)
        p = json.loads(result.stdout)["mac"]["abba"]
        self.assertEqual(p["blocks"], 1)
        self.assertEqual(p["incomplete_ids"], [[1, 2, 3, 4]])
        self.assertEqual(p["unpaired_ids"], [[9, 10, 11, 12], [13]])
        self.assertEqual(p["paths"]["early"]["exact_shown"], 1)
        self.assertEqual(p["paths"]["early"]["max_error_px"], 1)
        self.assertEqual(p["early_minus_standard_us"]["monitor_to_send_us"],
                         {"blocks": 1, "mean": -100, "early_faster": 1})
        self.assertNotEqual(self.cli(self.host, "--mac-abba").returncode, 0)

    def test_raw_abba_uses_host_down_order_and_independent_coverage(self):
        order = ["early", "raw", "raw", "early"] * 6 + ["early"]
        order[5] = "early"  # Opt-out in the second block.
        rows, messages, log = [], [], []
        for i, path in enumerate(order, 1):
            ident = 2 * i - 1
            seq = 100 + ident
            rows.extend([v3_event(ident, seq=seq), v3_event(ident + 1, "button_up", seq + 1)])
            if i != 10:  # no receiver message
                x = -574 if i == 2 else -576
                messages.append(f"{ident},button_down,{10000*ident+70},{10000*ident+90},{x},-482,0")
            clock = CLOCK.replace("seq=46", f"seq={seq}")
            if i == 23:  # local intervals still usable
                clock = clock.replace("host_us=323400", "host_us=0")
            log.append(clock)
            if i == 18:  # missing Mac press
                continue
            if path == "early":
                press = PRESS + STAGES
                if i == 13:
                    press = press.replace("raw_ns=1251750000", "raw_ns=na")
            else:
                press = RAW_PRESS if i < 21 else PRESS + RAW_STAGES
                if i == 3:  # no NSEvent frame, but a real target and window position
                    press = press.replace("shown_x=352 shown_y=239", "shown_x=na shown_y=na")
            log.append(press.replace("click=46 motion=45", f"click={seq} motion={seq}"))
        # A declined attempt can have no corresponding host message.
        log.extend([FALLBACK, FALLBACK.replace("1251750000", "1270000000").replace("presentation", "queued_input"),
                    FALLBACK.replace("1251750000 down=1 reason=presentation", "1280000000 down=0 reason=stale")])
        self.host.write_text(v3_capture(rows))
        self.app.write_text(position_capture(list(reversed(messages))))
        self.mac.write_text("\n".join(reversed(log)))
        result = self.cli(self.host, self.app, "--mac", self.mac, "--raw-abba")
        self.assertEqual(result.returncode, 0, result.stderr)
        mac = json.loads(result.stdout)["mac"]
        self.assertNotIn("abba", mac)
        self.assertNotIn("missing_event", mac["issues"])
        self.assertEqual(mac["raw_fallbacks"], {"button_down": {"presentation": 1, "queued_input": 1},
                                                "button_up": {"stale": 1}})
        self.assertEqual(mac["click_paths"]["raw"]["matched_target"], 9)
        p = mac["raw_abba"]
        self.assertEqual(p["blocks"], 2)
        planned = p["by_assignment"]
        self.assertEqual(planned["blocks"], 6)
        self.assertEqual(planned["all_presses_by_slot"],
                         {"early": {"early": 13}, "raw": {"early": 1, "raw": 10, "unknown": 1}})
        estimate = planned["raw_slot_minus_early_slot_us"]
        # Retain the fallback and missing window sample for local timing.
        # The missing raw timestamp and absent press still break their groups.
        self.assertEqual(estimate["raw_to_send_us"], {"blocks": 4, "mean": -8750, "raw_slot_faster": 4})
        self.assertEqual(estimate["raw_to_dispatch_est_us"]["blocks"], 2)
        self.assertEqual(estimate["raw_to_dispatch_est_us"]["mean_uncertainty_us"], 506)
        self.assertEqual(p["unpaired_ids"], [[9, 11, 13, 15]])
        self.assertEqual(p["deviations"], [{"id": 11, "expected": "raw", "actual": "early"}])
        self.assertEqual(p["incomplete_ids"], [[17, 19, 21, 23], [25, 27, 29, 31],
                                               [33, 35, 37, 39], [49]])
        self.assertEqual([b["ids"] for b in p["block_deltas"]], [[1, 3, 5, 7], [41, 43, 45, 47]])
        self.assertEqual(p["block_deltas"][0]["uncertainty_us"], 506)
        self.assertNotIn("uncertainty_us", p["block_deltas"][1])
        self.assertEqual(p["paths"]["raw"]["matched_shown"], 3)
        self.assertEqual(p["paths"]["raw"]["exact_shown"], 2)
        self.assertEqual(p["paths"]["raw"]["exact_target"], 3)
        self.assertEqual(p["paths"]["raw"]["max_target_error_px"], 1)
        phases = p["paths"]["raw"]["phases"]
        self.assertEqual((phases["raw_to_send_us"]["n"], phases["raw_to_dispatch_est_us"]["n"]), (4, 3))
        self.assertEqual((phases["event_to_send_us"]["n"], phases["event_to_dispatch_est_us"]["n"]), (2, 1))
        d = p["raw_minus_early_us"]
        self.assertEqual(d["raw_to_send_us"], {"blocks": 2, "mean": -10000, "raw_faster": 2})
        self.assertEqual(d["raw_to_dispatch_est_us"], {"blocks": 1, "mean": -10000,
                                                       "raw_faster": 1, "mean_uncertainty_us": 506})
        self.assertEqual(d["event_to_send_us"]["blocks"], 1)
        self.assertNotIn("event_to_dispatch_est_us", d)

    def test_raw_fallbacks_distinguish_active_device_clock_and_button_state(self):
        reasons = ["device_busy", "device_time", "buttons"]
        rows = [FALLBACK.replace("presentation", name).replace("1251750000", str(1251750000 + i))
                for i, name in enumerate(reasons)]
        data = self.combined(press=RAW_PRESS, clock="\n".join([CLOCK, *rows]))
        self.assertEqual(data["raw_fallbacks"]["button_down"], {name: 1 for name in reasons})

    def test_raw_fallbacks_exclude_duplicate_and_invalid_lines(self):
        data = self.combined(press=RAW_PRESS, clock="\n".join([
            CLOCK, FALLBACK, FALLBACK, FALLBACK.replace("1251750000", "na"),
            FALLBACK.replace("1251750000", "10").replace("presentation", "PRIVATE"),
        ]))
        self.assertEqual(data["issues"], {"duplicate_raw_fallback": [1251750000],
                                          "invalid_raw_fallback_lines": [5, 6]})
        self.assertEqual(data["raw_fallbacks"], {"button_down": {}, "button_up": {}})
        self.assertNotIn("PRIVATE", json.dumps(data))
        self.assertEqual(data["click_paths"]["raw"]["presses"], 1)

    def test_raw_abba_requires_app_and_mac_and_one_plan(self):
        for args in [(self.host, self.app), (self.host, "--mac", self.mac),
                     (self.host, self.app, "--mac", self.mac, "--mac-abba")]:
            with self.subTest(args=args):
                result = self.cli(*args, "--raw-abba")
                self.assertEqual(result.returncode, 2)
                self.assertEqual(result.stdout, "")
                self.assertIn("--raw-abba", result.stderr.splitlines()[-1])

    def test_combined_click_separates_presented_and_logical_distances(self):
        press = PRESS.replace("logical_x=370 logical_y=234", "logical_x=355 logical_y=243").replace(
            "target_x=352 target_y=239", "target_x=355 target_y=243").replace("presented", "logical")
        data = self.combined(press=press, area="-570,-474,-1280,-960,1280,960")
        self.assertEqual(data["issues"], {})
        row, = data["events"]
        self.assertEqual((row["target_id"], row["motion"]), (1, 46))
        self.assertEqual((row["window_to_shown_px"], row["window_to_target_px"]), (0, 5))
        self.assertEqual(row["window_to_host_target_px"], 5)
        self.assertEqual(report(self.host, mac_path=self.mac)["mac"]["events"][0],
                         {"id": 1, "kind": "button_down", "seq": 46, "motion": 46,
                          "target_id": 1, "event_to_send_us": 12000})

    def test_keys_use_clock_event_only_and_keep_large_tick_precision(self):
        base = 2**62
        self.host.write_text(v3_capture([
            v3_event(1, "key_down", 46, EMPTY, f"{base+12},{base+20},5", recv=base, queued=base+1,
                     dequeued=base+2, desk_start=base+3, desk_end=base+4, send_start=base+5,
                     send_end=base+8, done=base+10),
            v3_event(2, "key_up", 47, EMPTY),
        ]))
        self.app.write_text(capture([f"1,key_down,{base+6},{base+9}", "2,key_up,20070,20080"], "app"))
        down = (f"remoteman: input clock run=7 kind=key_down seq=46 event_ns={base} "
                f"mac_ns={base+5000} host_us={base} rtt_us=11 span_ns=1000")
        up = CLOCK.replace("button_down", "key_up").replace("seq=46", "seq=47").replace(
            "event_ns=0", "event_ns=1250000000")
        self.mac.write_text(up + "\n" + down)
        data = report(self.host, self.app, self.mac)["mac"]
        self.assertEqual(data["issues"], {})
        first, second = data["events"]
        self.assertEqual(first["event_to_get_est_us"], 24.4)
        self.assertEqual(first["event_to_dispatch_est_us"], 24.7)
        self.assertEqual(first["uncertainty_us"], 6.25)
        self.assertEqual((first["event_to_mac_clock_us"], first["mac_span_ns"]), (5, 1000))
        self.assertEqual(second["event_to_dispatch_est_us"], 12191.3)
        self.assertNotIn("event_to_send_us", first)
        self.assertNotIn("window_x_px", first)

    def test_old_hosts_with_mac_have_only_local_timings(self):
        events = [event(1, "button_down", seq=46), event(2, "key_up", seq=47)]
        self.app.write_text(position_capture(["1,button_down,10070,10090,-576,-482,0", "2,key_up,20070,20090,,,"]))
        self.mac.write_text("\n".join([PRESS.replace("motion=45", "motion=46"), CLOCK,
                                       CLOCK.replace("button_down", "key_up").replace("seq=46", "seq=47")]))
        for data in (capture(events), worker_capture([e + ",1,fast" for e in events])):
            self.host.write_text(data)
            mac = report(self.host, self.app, self.mac)["mac"]
            self.assertEqual(mac["issues"], {"missing_target": [46], "missing_sync": [46], "missing_event": [47]})
            mouse, key = mac["events"]
            self.assertEqual(mouse["event_to_send_us"], 12000)
            self.assertNotIn("window_x_px", mouse)
            self.assertNotIn("event_to_get_est_us", mouse)
            self.assertNotIn("event_to_dispatch_est_us", key)

    def test_no_latency_without_sync_or_usable_receiver(self):
        for issue, changes in [
            ("missing_sync", dict(sample="0,0,0")),
            ("missing_sync", dict(clock=CLOCK.replace("host_us=323400", "host_us=0"))),
            ("implausible_sync", dict(sample="10167,320000,20")),
            ("invalid_mac_time", dict(clock=CLOCK.replace("1262100000", "1200000000"))),
            ("invalid_mac_time", dict(clock=CLOCK.replace("1262100000", "1262000001"))),
            ("missing_event", dict(press=PRESS.replace("1250000000", "na").replace("=12000000 ", "=na "))),
        ]:
            with self.subTest(issue=issue):
                data = self.combined(**changes)
                self.assertEqual(data["issues"][issue], [46])
                row, = data["events"]
                self.assertNotIn("event_to_get_est_us", row)
                self.assertIn("window_x_px", row)
                self.assertEqual("event_to_send_us" in row, issue != "missing_event")
        self.combined()
        msg = "1,button_down,10070,10090,-576,-482,0"
        for rows in [[], [msg, msg], [msg.replace("10070", "10040")]]:
            self.app.write_text(position_capture(rows))
            row, = report(self.host, self.app, self.mac)["mac"]["events"]
            self.assertNotIn("event_to_get_est_us", row)
            self.assertNotIn("window_x_px", row)

    def test_missing_positions_do_not_invent_coordinates_or_lose_timing(self):
        press = PRESS.replace("shown_x=352 shown_y=239", "shown_x=na shown_y=na").replace(
            "origin=presented", "origin=logical").replace("logical_x=370 logical_y=234", "logical_x=352 logical_y=239")
        data = self.combined(press=press)
        self.assertEqual(data["issues"], {"missing_shown": [46]})
        self.assertNotIn("window_to_shown_px", data["events"][0])
        self.assertEqual(data["events"][0]["window_to_target_px"], 0)
        for issue, changes in [
            ("missing_target", dict(area=EMPTY)),
            ("window_outside_area", dict(app="1,button_down,10070,10090,0,-482,0")),
        ]:
            data = self.combined(**changes)
            self.assertEqual(data["issues"][issue], [46])
            self.assertNotIn("window_x_px", data["events"][0])
            self.assertIn("event_to_get_est_us", data["events"][0])
        self.combined()
        self.app.write_text(capture(["1,button_down,10070,10090"], "app"))
        self.assertEqual(report(self.host, self.app, self.mac)["mac"]["issues"], {"missing_window_position": [46]})

    def test_never_select_ambiguous_or_unrelated_log_rows(self):
        for issue, changes in [
            ("missing_cursor", dict(press="")), ("missing_clock", dict(clock="")),
            ("duplicate_clock", dict(clock=CLOCK + "\n" + CLOCK)),
            ("duplicate_cursor", dict(press=PRESS + "\n" + PRESS)),
            ("duplicate_cursor", dict(press=PRESS + "\n" + PRESS.replace("width=640", "width=0"))),
            ("wrong_run", dict(clock=CLOCK.replace("run=7", "run=8"))),
            ("wrong_run", dict(clock=CLOCK + "\n" + CLOCK.replace("run=7", "run=8"))),
            ("wrong_kind", dict(clock=CLOCK.replace("button_down", "key_down"))),
            ("invalid_clock_lines", dict(clock=CLOCK.replace("span_ns=4000", "span_ns=-1"))),
            ("invalid_cursor_lines", dict(press=PRESS.replace("shown_y=239", "shown_y=na"))),
            ("invalid_cursor_lines", dict(press=PRESS.replace("=12000000 ", "=12000001 "))),
            ("invalid_cursor_lines", dict(press=PRESS.replace("send_ns=1262000000", "send_ns=1249999999"))),
            ("invalid_cursor_lines", dict(press=PRESS.replace("click=46", "click=0"))),
            ("invalid_motion", dict(press=PRESS.replace("motion=45", "motion=44"))),
            ("unknown_host_seq", dict(clock=CLOCK.replace("seq=46", "seq=47"))),
        ]:
            with self.subTest(issue=issue):
                data = self.combined(**changes)
                self.assertIn(issue, data["issues"])
                self.assertEqual(data["events"], [])

    def test_reject_duplicate_sequences_and_nonadjacent_legacy_motion(self):
        self.mac.write_text(CLOCK + "\n" + PRESS)
        for rows in [
            [v3_event(1, "abs", 45), v3_event(2, "rel", 0, EMPTY), v3_event(3, area=EMPTY)],
            [v3_event(1, "abs", 45), v3_event(2, "abs", 45), v3_event(3, area=EMPTY)],
            [v3_event(1, "abs", 45), v3_event(2, area=EMPTY), v3_event(3, area=EMPTY)],
            [v3_event(1, "abs", 45), v3_event(2)],
        ]:
            self.host.write_text(v3_capture(rows))
            data = report(self.host, mac_path=self.mac)["mac"]
            self.assertTrue(data["issues"])
            self.assertEqual(data["events"], [])

    def test_v3_validates_all_columns_and_preserves_old_checks(self):
        for row in [
            *(v3_event(1, area=area) for area in ("1,,,,,", "0,0,0,0,0,1", "4,3,0,0,4,4",
                                                 "0,0,0,0,2,-2", "0,0,-2147483649,0,1,1")),
            *(v3_event(1, sample=sample) for sample in ("0,1,1", "1,0,0", "0,0,1", "1,2,-1", "2,1,10", ",,")),
            v3_event(1, sample="10030,323500,20"), v3_event(1, sample="10168,323500,20"),
            v3_event(1, "key_up"), v3_event(1, desktop=0), v3_event(1) + ",",
        ]:
            with self.subTest(row=row):
                self.host.write_text(v3_capture([row]))
                with self.assertRaisesRegex(ValueError, "host line 3"):
                    report(self.host)
        self.host.write_text(v3_capture([v3_event(1)]).replace("clock_us,clock_span", "clock_span,clock_us"))
        with self.assertRaisesRegex(ValueError, "columns"):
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
