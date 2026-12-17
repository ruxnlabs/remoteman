"""Usage: python3 -IB tools/tests/test_read_hid_lab.py"""

import json
import runpy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


SCRIPT = Path(__file__).resolve().parents[1] / "read-hid-lab.py"
report = runpy.run_path(str(SCRIPT))["report"]
HEADER = ("number,event,submit_qpc,message_qpc,us,target_x,target_y,client_x,client_y,"
          "shift,left,repeat,match,extra")


def capture(mode="Array", *, v2=True, trial=0, total=4, delay=80, omit=False,
            extra=None, base=0):
    head = (f"#mode={mode},qpc_hz=10000000,screen=1920x1080,"
            "client_origin_x=640,client_origin_y=360")
    if trial:
        head += f",trial={trial},trials={total}"
    lines = [head, HEADER + (",return_qpc,dispatch_qpc" if v2 else "")]
    calls = []
    base += 10000 * trial
    separate = mode == "Separate"
    a, b = "160,140,160,140", "480,190,480,190"
    events = [
        ("ShiftDown", 1000, 1030, ",,,", "true,false"),
        ("Position", 1100 if separate else 1200, 1130 if separate else 1230, a, "true,false"),
        ("Press", 1200, 1200 + delay, a, "true,true"),
        ("Drag", 1400, 1430, b, "true,true"),
        ("Release", 1600, 1630, b, "true,false"),
        ("ShiftUp", 1800, 1830, ",,,", "false,false"),
    ]
    for event, start, message, point, state in events:
        start += base
        message += base
        if event == "Position" and omit:
            continue
        if v2 and (separate or event != "Position"):
            complete = start + (10 if mode == "Hid" else 5)
            calls.append(f"#call,{event},{start},{start+5},{complete}")
        lines.append(f"{len(lines)-1},{event},{start},{message},{(message-start)/10:.3f},"
                     f"{point},{state},false,true,false" + (f",{start+5},{message+1}" if v2 else ""))
        if extra == event:
            position = event == "Position"
            at = base + (1240 if position else 1615)
            match = "true" if position else "false"
            lines.append(f"{len(lines)-1},{event},,{at},,{point},true,false,false,{match},true"
                         + (f",,{at+1}" if v2 else ""))
    lines.extend(calls)
    if separate:
        lines.append("#position_to_press_submit_us=10.000")
    lines.append(f"#position_to_press_us={delay/10 + (10 if separate else 0):.3f}")
    if omit:
        lines.append(f"#missing,Position,{base+1200}")
    lines.extend(["#valid=true",
                  f"#ordered=true,missing={int(omit)},duplicates={int(bool(extra))},unsent=0"])
    return "\n".join(lines) + "\n"


def series(delays, **changes):
    return "".join(capture(mode, trial=i, total=len(delays), delay=delay,
                           **(changes if i == 2 else {}))
                   for i, (mode, delay) in enumerate(zip(("Array", "Hid", "Hid", "Array") * 3, delays), 1))


class HidLab(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name) / "hid.csv"

    def read(self, text):
        self.path.write_text(text, encoding="utf-8")
        return report(self.path)

    def reject_changes(self, text, changes):
        for old, new in changes:
            with self.subTest(old=old, new=new):
                self.assertIn(old, text)
                with self.assertRaises(ValueError):
                    self.read(text.replace(old, new, 1))

    def test_single_and_original_format(self):
        for mode in ("Separate", "Array", "Combined", "Hid"):
            for v2 in (False, True):
                data = self.read(capture(mode, v2=v2, base=2**54).replace("\n", "\r\n"))
                self.assertTrue(data["valid"])
                self.assertEqual(data["kind"], "single")
                self.assertEqual(data["csv_version"], 1 + v2)
                self.assertIsNone(data["hid_minus_array"])
                group = data["by_mode"][mode]
                press = group["Press"]
                self.assertEqual(press["submit_to_message"]["median_us"], 8)
                self.assertEqual("submit_to_return" in group["Position"], v2 and mode == "Separate")
                if mode == "Separate":
                    self.assertEqual(press["position_to_press_submit"]["median_us"], 10)
                    self.assertEqual(press["position_to_press"]["median_us"], 18)
                if v2:
                    self.assertEqual(press["submit_to_return"]["median_us"], 0.5)
                    self.assertEqual(press["submit_to_complete"]["median_us"], 1 if mode == "Hid" else 0.5)
                    self.assertEqual(press["submit_to_dispatch"]["median_us"], 8.1)
                    self.assertEqual(press["message_to_dispatch"]["median_us"], 0.1)
                else:
                    self.assertEqual(set(group["Drag"]), {"submit_to_message"})

    def test_difference_uses_only_complete_matched_blocks(self):
        # Per-block Press differences are +2 and -4 us. Position is unique only in block 2.
        data = self.read(series([50, 60, 100, 70, 90, 50, 70, 110], omit=True))
        self.assertEqual(data["kind"], "abba")
        self.assertEqual(data["abba_blocks"], 2)
        self.assertEqual(data["trials"][1]["missing"], ["Position"])
        self.assertEqual(data["by_mode"]["Hid"]["Position"]["submit_to_message"]["n"], 3)
        self.assertEqual(data["by_mode"]["Array"]["Press"]["submit_to_message"],
                         {"n": 4, "median_us": 8, "p95_us": 11, "p99_us": 11})
        diff = data["hid_minus_array"]
        self.assertEqual(diff["Position"]["submit_to_message"]["n"], 1)
        self.assertEqual(diff["Press"]["submit_to_message"],
                         {"n": 2, "median_us": -1, "p95_us": 2, "p99_us": 2})
        self.assertEqual(diff["Press"]["submit_to_return"]["median_us"], 0)
        self.assertEqual(diff["Press"]["submit_to_complete"]["median_us"], 0.5)
        self.assertEqual(self.read(series([80] * 12))["abba_blocks"], 3)

    def test_ambiguous_movement_never_supplies_a_message_time(self):
        for event in ("Position", "Drag"):
            data = self.read(series([80] * 4, extra=event))
            self.assertEqual(data["trials"][1]["duplicates"], {event: 1})
            self.assertEqual(data["by_mode"]["Hid"][event]["submit_to_message"]["n"], 1)
            diff = data["hid_minus_array"]
            self.assertNotIn("submit_to_message", diff.get(event, {}))
            self.assertIn("submit_to_dispatch", diff["Release"])
        self.assertNotIn("Drag", self.read(capture(v2=False, extra="Drag"))["by_mode"]["Array"])
        self.assertNotIn("Position", self.read(capture(v2=False, omit=True))["by_mode"]["Array"])
        self.reject_changes(capture(extra="Drag"), [
            ("Drag,,1615", "Drag,1400,1615"), ("true,,1616", "true,1405,1616"),
            ("Drag,,1615,", "Drag,,1603,"), ("duplicates=1", "duplicates=0"),
            ("false,true,,1616", "false,false,,1616"),
        ])

    def test_forged_valid_and_match_do_not_override_the_rows(self):
        self.reject_changes(capture(), [
            ("qpc_hz=10000000", "qpc_hz=0"), ("1920x1080", "800x600"),
            ("return_qpc,dispatch_qpc", "dispatch_qpc,return_qpc"), ("ShiftUp", "ShiftDown"),
            ("3,Press", "4,Press"), ("2,Position", "2,Press"), ("#ordered=true", "#ordered=false"),
            ("160,140,160,140", "159,140,159,140"), ("480,190,480,190", "480,190,-4,190"),
            ("140,true,true", "140,false,true"), ("140,true,true", "140,true,false"),
            ("190,true,false", "190,true,true"), ("true,false,false,true", "true,false,true,true"),
            ("false,true,false,1005", "false,false,false,1005"), ("unsent=0", "unsent=1"),
            ("#valid=true", "#aborted=focus lost\n#valid=true"), ("#position_to_press_us=8", "#position_to_press_us=9"),
        ])
        self.reject_changes(capture("Separate"), [("140,true,false", "140,true,true")])
        self.assertTrue(self.read(capture("Combined").replace("140,true,false", "140,true,true"))["valid"])
        self.reject_changes(capture(omit=True), [("#missing,Position,1200", "#missing,Position,1201")])
        lines = capture().splitlines()
        lines[3], lines[4] = "2" + lines[4][1:], "3" + lines[3][1:]
        with self.assertRaisesRegex(ValueError, "ordered"):
            self.read("\n".join(lines))

    def test_call_order_precision_and_qpc(self):
        self.reject_changes(capture(), [
            ("1030,3.000", "1030,3.001"), ("1005,1031", "1005,1029"),
            ("1005,1031", "1005,1201"), ("1005,1031", "1005,9223372036854775808"),
            ("Position,1200", "Position,1199"), ("1205,1231", "1204,1231"),
            ("Press,1200,1205,1205", "Press,1200,1205,1206"), ("1005,1005", "999,999"),
            ("#call,Press", "#call,Position"), ("#call,Press", "#call,Press,1200,1205,1205\n#call,Press"),
            ("#call,Press,1200,1205,1205\n", ""), ("#call,Drag", "#call,Release"),
        ])
        self.reject_changes(capture("Hid"), [("1205,1210", "1205,1204"), ("1205,1210", "1205,1231")])
        self.reject_changes(capture(v2=False), [("Position,1200,1230,3.000", "Position,1199,1230,3.100")])
        lines = capture().splitlines()
        lines[7], lines[8] = lines[8], lines[7]
        with self.assertRaisesRegex(ValueError, "message row"):
            self.read("\n".join(lines))

    def test_no_inferred_or_cross_recording_abba(self):
        text = series([80] * 4)
        self.reject_changes(text, [
            ("trial=2", "trial=3"), ("trials=4", "trials=8"), ("#mode=Hid", "#mode=Array"),
            ("client_origin_y=360", "client_origin_y=359"), ("trials=4", "trials=1"),
        ])
        for bad in ("", text.rsplit("#mode=", 1)[0], text + "junk", capture() * 4,
                    text.replace(capture("Hid", trial=2), capture("Hid", trial=2, base=-10000))):
            with self.assertRaises(ValueError):
                self.read(bad)

    def test_abort_after_a_complete_block_preserves_only_that_block(self):
        complete = series([80] * 4).replace("trials=4", "trials=8")
        partial = capture(trial=5, total=8).split("2,Position")[0] + (
            "#call,ShiftDown,51000,51005,51005\n#call,Press,51200,51205,51205\n"
            "#missing,Position,51200\n#missing,Press,51200\n#aborted=missing Press\n"
            "#valid=false\n#ordered=true,missing=2,duplicates=0,unsent=3\n")
        data = self.read(complete + partial)
        self.assertFalse(data["valid"])
        self.assertEqual(data["abba_blocks"], 1)
        self.assertEqual(data["trials"][-1]["missing"], ["Position", "Press"])
        self.assertEqual(data["by_mode"]["Array"]["ShiftDown"]["submit_to_return"]["n"], 2)
        self.reject_changes(complete + partial, [("unsent=3", "unsent=4"),
                                                 ("#missing,Press,51200", "#missing,Press,51201")])

    def test_cli_aborted_and_truncated_run(self):
        def cli(text):
            self.path.write_text(text)
            return subprocess.run([sys.executable, "-IB", SCRIPT, self.path], capture_output=True, text=True)

        self.assertEqual(cli(capture()).returncode, 0)
        data = capture(trial=1) + capture("Hid", trial=2).replace("#valid=true", "#aborted=focus lost\n#valid=false")
        result = cli(data)
        self.assertEqual(result.returncode, 1)
        parsed = json.loads(result.stdout)
        self.assertFalse(parsed["valid"])
        self.assertEqual(parsed["by_mode"], {})
        self.assertEqual(parsed["hid_minus_array"], {})
        result = cli(data.rsplit("#ordered", 1)[0])
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")
        self.assertNotIn("Traceback", result.stderr)


if __name__ == "__main__":
    unittest.main()
