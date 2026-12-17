#!/usr/bin/env python3
"""Usage: python3 -IB tools/read-hid-lab.py RUN.csv > hid.json

Read stdout from one hid-lab invocation. Check the original process exit
status separately. A single trial cannot establish a difference. For each
numbered Array/Hid/Hid/Array block, compare the two means only for phases
present in all four valid trials. Difference n counts blocks, by_mode n
counts observations. Even the longest series has only six trials per mode.
Missing or repeated moves have no message timing. Their API calls are
counted independently. p95 and p99 use nearest rank.

All intervals use local QPC. A call ends at return, completion can include
waiting for pending I/O, message is dequeue and dispatch is WndProc entry.
No timing of physical input, rendering or network transport is available.

Exit 0 for valid input, 1 for a recorded failure (only earlier complete
blocks contribute), 2 for malformed or inconsistent input (no report).
"""

import argparse
import json
import re
from collections import Counter, defaultdict, namedtuple
from pathlib import Path


HEADER = re.compile(
    r"#mode=(Separate|Array|Combined|Hid),qpc_hz=([0-9]+),screen=([0-9]+)x([0-9]+),"
    r"client_origin_x=([0-9]+),client_origin_y=([0-9]+)(?:,trial=([0-9]+),trials=(4|8|12))?"
)
COLUMNS = ("number,event,submit_qpc,message_qpc,us,target_x,target_y,client_x,client_y,"
           "shift,left,repeat,match,extra")
V2 = COLUMNS + ",return_qpc,dispatch_qpc"
Row = namedtuple("Row", V2, defaults=("", ""))
ORDER = ("ShiftDown", "Position", "Press", "Drag", "Release", "ShiftUp")
ABBA = ("Array", "Hid", "Hid", "Array")
POINT = {"Position": ("160", "140"), "Press": ("160", "140"),
         "Drag": ("480", "190"), "Release": ("480", "190")}


def check(condition, reason):
    if not condition:
        raise ValueError(reason)


def tick(value):
    check(re.fullmatch(r"[1-9][0-9]{0,18}", value) and int(value) < 2**63, "invalid QPC")
    return int(value)


def validate_message(row, extra, separate, released):
    event = row.event
    point = POINT.get(event, ("", ""))
    check((row.target_x, row.target_y) == (row.client_x, row.client_y) == point,
          f"{event}: wrong target or client coordinates")
    check(row.repeat == "false" and row.shift == str(event != "ShiftUp").lower(),
          f"{event}: repeat or wrong Shift state")
    # A combined position can already carry the button bit. The lab also
    # records a redundant move at B with the button up on release.
    check(row.left in ("true", "false"), "invalid left state")
    matches = event == "Position" or (row.left == "true") == (event in ("Press", "Drag"))
    check(row.match == str(matches).lower() and
          (matches or (extra and event == "Drag" and released)), f"{event}: wrong button state or match")
    if event == "Position" and separate and not extra:
        check(row.left == "false", "button down before separate press")


def records_from_trial(lines, v2):
    rows, calls, missing, notes = [], {}, {}, {}
    for line in lines[2:-2]:
        fields = line.split(",")
        if fields[0] == "#call":
            check(v2 and not (missing or notes) and len(fields) == 5 and fields[1] not in calls,
                  "invalid or duplicate #call")
            calls[fields[1]] = tuple(map(tick, fields[2:]))
        elif fields[0] == "#missing":
            check("#aborted" not in notes and len(fields) == 3 and fields[1] in ORDER
                  and fields[1] not in missing, "invalid #missing")
            missing[fields[1]] = tick(fields[2])
        elif line.startswith("#"):
            key, sep, value = line.partition("=")
            check(sep and key not in notes and "#aborted" not in notes, "invalid comment")
            if key != "#aborted":
                check(not missing and key in ("#position_to_press_us", "#position_to_press_submit_us"),
                      "unexpected comment")
            notes[key] = value
        else:
            check(not (calls or missing or notes) and len(rows) < 32 and len(fields) == (16 if v2 else 14),
                  "invalid message row")
            row = Row(*fields)
            check(row.number == str(len(rows) + 1) and row.event in ORDER, "invalid number or event")
            rows.append(row)

    return rows, calls, missing, notes


def trial(lines, mode, hz, v2):
    rows, calls, missing, notes = records_from_trial(lines, v2)
    counts = Counter(row.event for row in rows)
    duplicates = {e: n - 1 for e, n in counts.items() if n > 1}
    ordered = list(counts) == [e for e in ORDER if e in counts]
    check(lines[-2] in ("#valid=true", "#valid=false"), "missing #valid")
    summary = re.fullmatch(r"#ordered=(true|false),missing=([0-6]),duplicates=([0-9]+),unsent=([0-6])",
                           lines[-1])
    check(summary and summary[1] == str(ordered).lower() and int(summary[2]) == len(missing)
          and int(summary[3]) == sum(duplicates.values()), "inconsistent #ordered summary")
    valid = lines[-2] == "#valid=true"
    info = dict(mode=mode, valid=valid, ordered=ordered, missing=list(missing),
                duplicates=duplicates, unsent=int(summary[4]), aborted="#aborted" in notes)
    separate = mode == "Separate"
    steps = ORDER if separate else tuple(e for e in ORDER if e != "Position")
    if v2:
        check(tuple(calls) == steps[:len(calls)], "incorrect #call sequence")
        submitted = {e: call[0] for e, call in calls.items()}
        if not separate and "Press" in submitted:
            submitted["Position"] = submitted["Press"]
        check(info["unsent"] == len(ORDER) - len(submitted)
              and missing == {e: t for e, t in submitted.items() if e not in counts},
              "inconsistent missing or unsent calls")
    if not valid:
        return info, {}, None

    check(not info["aborted"] and ordered and not info["unsent"] and set(steps) <= counts.keys()
          and set(missing) == set(ORDER) - counts.keys(), "incomplete, aborted or unordered trial")
    check(duplicates.keys() <= {"Position", "Drag"}, "duplicate key or button")
    samples = {}
    if v2:
        for event, (start, returned, complete) in calls.items():
            check(start <= returned <= complete and (mode == "Hid" or returned == complete),
                  f"{event}: invalid API time")
            samples[event, "submit_to_return"] = returned - start
            samples[event, "submit_to_complete"] = complete - start
    else:
        for row in rows:
            if row.event in steps and row.event not in calls:
                calls[row.event] = (tick(row.submit_qpc), None, None)

    if not separate:
        calls["Position"] = calls["Press"]
    if missing:
        check(missing["Position"] == calls["Press"][0], "wrong missing position submission")

    def micros(delta):
        return f"{delta * 1_000_000.0 / hz:.3f}"

    seen = set()
    pending = iter(steps)
    waiting = next(pending)
    previous = 0
    for row in rows:
        event = row.event
        extra = event in seen
        check(row.extra == str(extra).lower(), f"{event}: inconsistent extra flag")
        message = tick(row.message_qpc)
        end = tick(row.dispatch_qpc) if v2 else message
        check(previous <= message <= end, "non-monotonic window QPC")
        if waiting:
            submit, _, done = calls[waiting]
            check((done or submit) <= message, f"{event}: dequeue before call completion")
        previous = end
        validate_message(row, extra, separate, message >= calls["Release"][0])
        if extra:
            check(not (row.submit_qpc or row.return_qpc or row.us), "timed extra move")
            check(("Drag" if event == "Position" else "ShiftUp") not in seen, "late extra move")
            continue
        start, returned, complete = calls[event]
        check(tick(row.submit_qpc) == start and (not v2 or tick(row.return_qpc) == returned)
              and (complete or start) <= message and row.us == micros(message - start),
              f"{event}: inconsistent call, message or elapsed time")
        # The single-threaded pump confirms each step before the next call.
        if event == waiting:
            waiting = next(pending, None)
            if waiting:
                check(end <= calls[waiting][0], f"{waiting}: overlapping steps")
        seen.add(event)
        if event not in duplicates:
            samples[event, "submit_to_message"] = message - start
            if v2:
                samples[event, "submit_to_dispatch"] = end - start
                samples[event, "message_to_dispatch"] = end - message

    gap = calls["Press"][0] - calls["Position"][0]
    duration = gap + samples["Press", "submit_to_message"]
    expected = {}
    if separate:
        expected["#position_to_press_submit_us"] = micros(gap)
        samples["Press", "position_to_press_submit"] = gap
        samples["Press", "position_to_press"] = duration
    expected["#position_to_press_us"] = micros(duration)
    check(list(notes.items()) == list(expected.items()), "inconsistent position-to-press interval")
    first = calls["ShiftDown"][0]
    check(previous - first <= hz, "trial exceeds one second")
    return info, samples, (first, previous)


def summarize(trials, hz):
    groups = defaultdict(list)
    for samples in trials:
        for key, ticks in samples.items():
            groups[key].append(ticks)
    result = {}
    for (event, phase), values in sorted(groups.items()):
        values.sort()
        n = len(values)
        middle = values[(n - 1) // 2] + values[n // 2]
        result.setdefault(event, {})[phase] = {
            "n": n, "median_us": middle * 500_000 / hz,
            "p95_us": values[(95 * n - 1) // 100] * 1_000_000 / hz,
            "p99_us": values[(99 * n - 1) // 100] * 1_000_000 / hz,
        }
    return result


def report(path):
    with path.open(encoding="utf-8-sig") as source:
        data = source.read(1_000_001)
    check(len(data) <= 1_000_000, "capture too large")
    records = []
    for line in data.removesuffix("\n").split("\n"):
        if line.startswith("#mode="):
            records.append([])
        check(records and len(records) <= 12 and len(line) <= 4096, "invalid capture")
        records[-1].append(line)

    trials, samples = [], []
    previous = 0
    for number, lines in enumerate(records, 1):
        header = HEADER.fullmatch(lines[0])
        check(header and len(lines) >= 4 and lines[1] in (COLUMNS, V2), "invalid header or columns")
        mode, freq, width, height, x, y, index, total = header.groups()
        v2 = lines[1] == V2
        if number == 1:
            hz = tick(freq)
            w, h, ox, oy = map(int, (width, height, x, y))
            check(800 <= w <= 16384 and 600 <= h <= 16384 and ox + 640 <= w and oy + 360 <= h,
                  "invalid screen or client origin")
            expected = int(total or 1)
            context = (v2, freq, width, height, x, y, total)
        check(context == (v2, freq, width, height, x, y, total), "capture settings changed")
        if total:
            check(v2 and index == str(number) and number <= expected and mode == ABBA[(number - 1) % 4],
                  "invalid ABBA order or trial number")
        else:
            check(number == 1, "multiple independent runs")
        try:
            info, times, bounds = trial(lines, mode, hz, v2)
        except ValueError as error:
            raise ValueError(f"trial {number}: {error}") from error
        if bounds:
            check(previous < bounds[0], "overlapping trials")
            previous = bounds[1]
        else:
            check(number == len(records), "trial after failure")
        if total:
            info["trial"] = number
        trials.append(info)
        samples.append(times)

    valid = all(t["valid"] for t in trials)
    check(len(trials) == expected or not valid, "incomplete sequence")
    by_mode, differences = defaultdict(list), []
    size = 4 if total else 1
    for i in range(0, len(samples), size):
        block = samples[i:i + size]
        if len(block) != size or not all(block):
            continue
        for t, times in zip(trials[i:], block):
            by_mode[t["mode"]].append(times)
        if total:
            a, b, c, d = block
            common = a.keys() & b.keys() & c.keys() & d.keys()
            differences.append({k: b[k] + c[k] - a[k] - d[k] for k in common})
    return {
        "schema": "rm-hid-lab-report-v1", "csv_version": 2 if v2 else 1,
        "qpc_hz": hz, "screen": [w, h], "client_origin": [ox, oy], "valid": valid,
        "kind": "abba" if total else "single", "expected_trials": expected, "trials": trials,
        "percentiles": "nearest_rank",
        "by_mode": {mode: summarize(group, hz) for mode, group in by_mode.items()},
        "abba_blocks": len(differences),
        "hid_minus_array": summarize(differences, 2 * hz) if total else None,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("csv", type=Path)
    try:
        result = report(parser.parse_args().csv)
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2, allow_nan=False))
    raise SystemExit(0 if result["valid"] else 1)
