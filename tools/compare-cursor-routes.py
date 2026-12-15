#!/usr/bin/env python3
"""Usage: python3 tools/compare-cursor-routes.py [--recaptured] [--direct | --seconds | --clicks] SESSION.log | A1.log B1.log B2.log A2.log"""

import csv
import os
import re
import sys


RUNS = (("A1", "main"), ("B1", "direct"), ("B2", "direct"), ("A2", "main"))
ROUTE = "remoteman: cursor route"
RAW = "remoteman: raw batches"
TIMING = "remoteman: cursor timing ms"
CLICKS = "remoteman: cursor down vs Windows query"
COUNT = r"[0-9]{1,19}"
NUMBER = rf"{COUNT}(?:\.[0-9]{{1,2}})?"
BATCHES = re.compile(
    rf"{RAW} offered=({COUNT}) direct=({COUNT}) fallback=({COUNT})"
    rf" observed=({COUNT}) unobserved=({COUNT}) unobserved_pct=({NUMBER})"
)
TIMES = re.compile(
    rf"{TIMING} \(last 16384 per group\)"
    rf" callback_to_present\[(?P<newest>[^\]]+)\] skipped_over_250ms=(?P<skipped>{COUNT})"
    r" oldest_callback_to_present\[(?P<oldest>[^\]]+)\]"
    r" video_received_to_present_moving\[(?P<video_moving>[^\]]+)\]"
    r" video_received_to_present_idle\[(?P<video_idle>[^\]]+)\]"
)
SERIES = re.compile(rf"n=({COUNT})(?: p50=({NUMBER}) p95=({NUMBER}) p99=({NUMBER}))?")
SHOWN = re.compile(
    rf"n=({COUNT})(?: p95=({NUMBER}) max=({NUMBER}) >2px=({NUMBER})%)?"
)
CLICK_HEADER = re.compile(
    rf"{CLICKS} downs=({COUNT}) matched=({COUNT})(?: [a-z0-9_]+={COUNT})*"
    rf" host_px_last=({COUNT}) shown\[([^\]]+)\](?: |$)"
)
CAPTURE = re.compile(
    r"remoteman: capture prediction=true mice=[1-9][0-9]* click=true local=true captured=true"
    r" direct=true abba=false stable=true shadow=false t_s=([0-9]+\.[0-9]{6})"
)
PATH_FIELDS = "main lock overlay stale size prediction unanchored appkit switches reversals".split()
METRIC = re.compile(
    rf"([a-z_]+)\[n=({COUNT})(?: p50=({NUMBER}) p95=({NUMBER}) p99=({NUMBER})"
    rf" max=({NUMBER}) peak_s=({COUNT}\.[0-9]{{6}}))?\]"
)
CLICK_FIELDS = (
    "id t_s gap shown_px predicted_px shown_before_px predicted_before_px host_change_px"
    " shown_predicted_px model_gap_px frame_ms event_send_ms anchor_ms pending oldest_ms"
    " reply_ms next_rx_ms next_rx_change_px source switch_ms turn_ms"
).split()
SECOND_FIELDS = "s steps gt_240hz gt_120hz peak_s gap_ms raw oldest_ms max_frame_ms max_drawable_ms".split()
SECOND = re.compile(
    rf"remoteman: cursor second s=({COUNT}) steps=({COUNT}) gt_240hz=({COUNT}) gt_120hz=({COUNT})"
    rf" peak_s=({COUNT}\.[0-9]{{6}}) gap_ms=({NUMBER}) raw=({COUNT}) oldest_ms=({NUMBER})"
    rf" max_frame_ms=({NUMBER}) max_drawable_ms=(na|{NUMBER})"
)


def block(lines):
    """Keep only one contiguous renderer report, including any click measurement."""
    report = []
    previous = None
    for number, line in enumerate(lines):
        if line.startswith((ROUTE, RAW, TIMING, CLICKS)):
            if len(report) == 4 or (previous is not None and number != previous + 1):
                raise ValueError("multiple or interrupted cursor reports")
            report.append(line.rstrip("\n"))
            previous = number
    if len(report) not in (3, 4) or (len(report) == 4 and not report[3].startswith(CLICKS)):
        raise ValueError("expected one route, raw batches, timing and optional click report")
    return report


def shown_clicks(line):
    # Only the presented position measures the error visible at button down.
    header = CLICK_HEADER.match(line)
    stats = header and SHOWN.fullmatch(header[4])
    if not stats or line.count(" shown[") != 1:
        raise ValueError("invalid shown click summary")
    downs, matched, retained = map(int, header.groups()[:3])
    if not downs or matched > downs or retained != min(matched, 4096):
        raise ValueError("inconsistent click counts")
    n, p95, maximum, over = stats.groups()
    count = int(n)
    if count > retained or bool(count) != bool(p95) or (
        count and (float(p95) > float(maximum) or float(over) > 100)
    ):
        raise ValueError("inconsistent shown click summary")
    return count, p95


def summarize(run, route, lines):
    report = block(lines)
    if report[0] != f"{ROUTE}={route}":
        raise ValueError(f"expected route={route} in A1 B1 B2 A2 order")
    raw = BATCHES.fullmatch(report[1])
    times = TIMES.fullmatch(report[2])
    if not raw or not times:
        raise ValueError("invalid or out-of-order raw batches or cursor timing")
    offered, direct, fallback, observed, missed = map(int, raw.groups()[:5])
    if not offered or direct + fallback > offered or observed + missed != offered:
        raise ValueError("inconsistent batch counts")
    if abs(float(raw[6]) - 100 * missed / offered) > 0.0050001:
        raise ValueError("inconsistent unobserved percentage")
    if route == "main" and (direct or fallback):
        raise ValueError("main run reports direct attempts")
    if route == "direct" and not direct:
        raise ValueError("direct route was never used")

    skipped = int(times["skipped"])
    row = dict(run=run, route=route, offered=offered, direct=direct, fallback=fallback,
               direct_pct=f"{100 * direct / offered:.2f}", observed=observed,
               unobserved=missed, unobserved_pct=raw[6], skipped_over_250ms=skipped)
    warnings = []
    for name in ("oldest", "newest", "video_moving", "video_idle"):
        stats = SERIES.fullmatch(times[name])
        if not stats:
            raise ValueError(f"invalid {name} timing")
        n = int(stats[1])
        if n > 16384 or bool(n) != bool(stats[2]):
            raise ValueError(f"inconsistent {name} sample count")
        if n and not (float(stats[2]) <= float(stats[3]) <= float(stats[4])):
            raise ValueError(f"invalid {name} percentile order")
        row[f"{name}_n"] = n
        for rank, value in zip((50, 95, 99), stats.groups()[1:]):
            row[f"{name}_p{rank}_ms"] = value
        if n == 0:
            warnings.append(f"no {name} samples")
        elif n < 100:
            warnings.append(f"small {name} sample (n={n}, p99 is the maximum)")

    # The renderer counts every presentation but keeps a bounded series for each group.
    if row["newest_n"] != min(16384, observed - skipped) or row["oldest_n"] > row["newest_n"]:
        raise ValueError("inconsistent callback and observed counts")
    if row["newest_n"] and float(row["newest_p99_ms"]) > 250:
        raise ValueError("newest callback exceeds the 250 ms cutoff")

    row["shown_n"] = row["shown_p95_px"] = None
    if len(report) == 4:
        count, p95 = shown_clicks(report[3])
        row["shown_n"], row["shown_p95_px"] = count, p95
        if count < 20:
            warnings.append(f"small shown click sample (n={count})")
    for warning in warnings:
        print(f"{run}: warning: {warning}", file=sys.stderr)
    return row


def crossover(lines):
    """Only accept one complete capture, with all four timed boundaries."""
    rows = []
    current = None
    expected = "start 1 seconds=7"
    for line in lines:
        if line.startswith("remoteman: ABBA "):
            marker = line.rstrip().removeprefix("remoteman: ABBA ")
            if current is not None:
                run, route = RUNS[len(rows)]
                rows.append(summarize(run, route, current))
                current = None
            if marker != expected:
                raise ValueError("unexpected block order")
            if marker == "complete":
                expected = None
            elif marker.startswith("start "):
                expected = f"result {len(rows) + 1}"
            else:
                current = []
                expected = "complete" if len(rows) == 3 else f"start {len(rows) + 2} seconds=7"
        elif current is not None:
            current.append(line)
    if expected is not None or len(rows) != 4:
        raise ValueError("incomplete ABBA capture")
    return rows


def direct_capture(lines, recaptured=False):
    """Validate one connection. Multiple capture starts require explicit opt-in."""
    def one(prefix):
        found = [line.rstrip() for line in lines if line.startswith(prefix)]
        if len(found) != 1:
            raise ValueError(f"expected exactly one {prefix} line")
        return found[0]

    starts = []
    reporting = False
    for line in lines:
        if line.startswith(("remoteman: cursor history ", ROUTE, RAW, TIMING, CLICKS)):
            reporting = True
        if line.startswith("remoteman: ABBA "):
            raise ValueError("unexpected ABBA block")
        if not line.startswith("remoteman: capture "):
            continue
        capture = CAPTURE.fullmatch(line.rstrip())
        if not capture or reporting or (starts and float(starts[-1]) >= float(capture[1])):
            raise ValueError("invalid or out-of-order direct capture")
        starts.append(capture[1])
    if not starts or (len(starts) > 1 and not recaptured):
        raise ValueError("expected one capture per connection, use --recaptured for a focus change")
    row = summarize("direct", "direct", lines)
    row["start_s"] = starts[0]
    if recaptured:
        row["captures"] = len(starts)
        row["last_capture_s"] = starts[-1]
        print(f"direct: {len(starts)} captures, percentiles and counters cover the whole connection", file=sys.stderr)
    paths = one("remoteman: cursor paths ")
    for key in PATH_FIELDS:
        counts = re.findall(rf" {key}=({COUNT})(?= |$)", paths)
        if len(counts) != 1:
            raise ValueError("invalid cursor paths")
        row[key] = int(counts[0])
    if (row["main"] + row["direct"] + row["fallback"] != row["offered"]
            or sum(row[key] for key in PATH_FIELDS[1:6]) != row["fallback"]):
        raise ValueError("inconsistent fallback counts")

    history = one("remoteman: cursor history ")
    for key in ("frames", "raw", "waits", "frame_limit", "raw_limit", "wait_limit", "quiet_ms", "stall_ms"):
        counts = re.findall(rf" {key}=({COUNT})(?= |$)", history)
        if len(counts) != 1:
            raise ValueError("invalid cursor history")
        row[key] = int(counts[0])
    if row["raw"] != row["offered"] + row["unanchored"]:
        print("direct: warning: missing raw timestamps", file=sys.stderr)
    if any(row[key] > row[limit] for key, limit in
           (("frames", "frame_limit"), ("raw", "raw_limit"), ("waits", "wait_limit"))):
        print("direct: warning: cursor history reached capacity", file=sys.stderr)

    cadence = one("remoteman: cursor cadence ms ")
    for key in ("failed", "unknown"):
        counts = re.findall(rf" {key}=({COUNT})(?= |$)", cadence)
        if len(counts) != 1:
            raise ValueError("invalid cadence counts")
        row[key] = int(counts[0])
    for line, names in [
        (cadence, "frame video next_drawable move_active move_pause move_sparse stall_duration"),
        (one("remoteman: cursor corrections "), "same_id_px tail_px tail_since_raw_ms"),
        (paths, "anchor_ms"),
    ]:
        metrics = METRIC.findall(line)
        if [m[0] for m in metrics] != names.split():
            raise ValueError("missing or malformed cursor measurements")
        for name, n, p50, p95, p99, maximum, peak in metrics:
            if (int(n) > 16384 or bool(int(n)) != bool(p50)
                    or (p50 and not float(p50) <= float(p95) <= float(p99) <= float(maximum))):
                raise ValueError("inconsistent cursor percentiles")
            unit = "" if name.endswith(("_px", "_ms")) else "_ms"
            row[name + "_n"] = int(n)
            for label, value in zip(("p50", "p95", "p99", "max"), (p50, p95, p99, maximum)):
                row[f"{name}_{label}{unit}"] = value
            row[name + "_peak_s"] = peak
    if row["unknown"] or not row["move_active_n"]:
        print("direct: warning: incomplete active movement coverage", file=sys.stderr)

    seconds = []
    for line in lines:
        if not line.startswith("remoteman: cursor second "):
            continue
        match = SECOND.fullmatch(line.rstrip())
        if not match:
            raise ValueError("invalid cursor second")
        second, steps, over240, over120 = map(int, match.groups()[:4])
        # Rounding to microseconds can put the printed peak on the next boundary.
        if (not steps or not over120 <= over240 <= steps or not second <= float(match[5]) <= second + 1
                or not int(match[7]) or float(match[8]) > float(match[6]) or float(match[9]) > float(match[6])
                or (seconds and second <= int(seconds[-1]["s"]))):
            raise ValueError("inconsistent cursor second")
        seconds.append(dict(zip(SECOND_FIELDS, (None if v == "na" else v for v in match.groups()))))
    if (sum(int(s["steps"]) for s in seconds) != row["move_active_n"]
            or (seconds and max(float(s["gap_ms"]) for s in seconds) != float(row["move_active_max_ms"]))):
        raise ValueError("per-second gaps do not match active movement")
    for key in ("gt_240hz", "gt_120hz"):
        row[key] = sum(int(s[key]) for s in seconds)

    # Export an allowlist only. Never copy coordinates or arbitrary log text.
    clicks = []
    prefix = "remoteman: cursor click "
    for line in lines:
        if not line.startswith(prefix):
            continue
        fields = line[len(prefix):].split()
        if len(fields) != len(CLICK_FIELDS):
            raise ValueError("incomplete click detail")
        click = {}
        for key, token in zip(CLICK_FIELDS, fields):
            name, _, value = token.partition("=")
            pattern = {"source": "raw|appkit|na", "id": "[0-9]{1,20}", "t_s": r"[0-9]+\.[0-9]{6}",
                       "pending": "na|[0-9]+", "gap": "na|[0-9]{1,20}"}.get(key, rf"na|{NUMBER}")
            if name != key or not re.fullmatch(pattern, value):
                raise ValueError("invalid click detail")
            click[key] = None if value == "na" else value
        if int(click["id"]) <= (int(clicks[-1]["id"]) if clicks else 0):
            raise ValueError("duplicate or misordered click")
        clicks.append(click)
    retained = int(CLICK_HEADER.match(one(CLICKS))[3]) if row["shown_n"] is not None else 0
    if len(clicks) != retained or sum(c["shown_px"] is not None for c in clicks) != (row["shown_n"] or 0):
        raise ValueError("click detail count does not match summary")
    row["before_n"] = sum(c["host_change_px"] is not None for c in clicks)
    if not row["before_n"]:
        print("direct: warning: no pre-down samples", file=sys.stderr)
    return row, clicks, seconds


def main(paths):
    recaptured = paths[:1] == ["--recaptured"]
    if recaptured:
        paths = paths[1:]
        if len(paths) != 2 or paths[0] not in ("--direct", "--seconds", "--clicks"):
            sys.exit(__doc__)
    if len(paths) == 2 and paths[0] in ("--direct", "--seconds", "--clicks"):
        try:
            with open(paths[1], encoding="utf-8", errors="replace") as log:
                row, clicks, seconds = direct_capture(list(log), recaptured)
            if paths[0] == "--direct":
                return write([row])
            fields, rows = (SECOND_FIELDS, seconds) if paths[0] == "--seconds" else (CLICK_FIELDS, clicks)
            writer = csv.DictWriter(sys.stdout, fieldnames=fields, lineterminator="\n")
            writer.writeheader()
            return writer.writerows(rows)
        except OSError:
            sys.exit("cannot read viewer log")
        except ValueError as error:
            sys.exit(f"direct: {error}")
    if len(paths) == 1:
        try:
            with open(paths[0], encoding="utf-8", errors="replace") as log:
                return write(crossover(log))
        except OSError:
            sys.exit("cannot read viewer log")
        except ValueError as error:
            sys.exit(f"session: {error}")
    if len(paths) != len(RUNS):
        sys.exit(__doc__)
    rows = []
    seen = set()
    for (run, route), path in zip(RUNS, paths):
        try:
            with open(path, encoding="utf-8", errors="replace") as log:
                stat = os.fstat(log.fileno())
                identity = stat.st_dev, stat.st_ino
                if identity in seen:
                    raise ValueError("log file used twice")
                seen.add(identity)
                rows.append(summarize(run, route, log))
        except OSError:
            sys.exit(f"{run}: cannot read viewer log")
        except ValueError as error:
            sys.exit(f"{run}: {error}")
    write(rows)


def write(rows):
    writer = csv.DictWriter(sys.stdout, fieldnames=rows[0], lineterminator="\n")
    writer.writeheader()
    writer.writerows(rows)


if __name__ == "__main__":
    main(sys.argv[1:])
