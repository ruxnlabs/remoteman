#!/usr/bin/env python3
"""Usage: python3 -IB tools/read-input-timing.py HOST.csv [APP.csv] > timing.json

Supply APP only for the same recording on the same Windows system. The
headers check run and QPC frequency but cannot identify a machine or boot.
Incomplete files produce no report. A valid report can contain missing or
unusable messages, which are enumerated by ID and excluded from app timings.

Queue phases include skipped events. Desktop and cursor phases count actual
calls. SendInput and end-to-end phases require full acceptance. The app
phases additionally require a tag and a unique, plausible message. Each
phase reports its own n. Nearest-rank percentiles use integer QPC deltas.
"""

import argparse
import json
from collections import Counter, defaultdict, namedtuple
from pathlib import Path


HOST = namedtuple("Host", """
    id kind route seq recv queued dequeued desk_start desk_end desktop
    before_start before_end send_start send_end after_start after_end done
    requested accepted tagged
""")
HOST_V2 = namedtuple("HostV2", (*HOST._fields, "worker", "desk_path"))
APP = namedtuple("App", "id kind get dispatch")
KINDS = ("rel", "abs", "button_down", "button_up", "key_down", "key_up")
ROUTES = ("stream", "preview", "datagram")
I64_MAX = (1 << 63) - 1
U64_MAX = (1 << 64) - 1
LIMITS = {"id": 65535, "seq": U64_MAX, "desktop": 1, "tagged": 1, "worker": 1,
          "requested": (1 << 32) - 1, "accepted": (1 << 32) - 1}
WEAK_N = 100


def number(field, token, maximum=I64_MAX):
    if not token.isascii() or not token.isdecimal() or len(token) > 20 or int(token) > maximum:
        raise ValueError(f"invalid {field}")
    return int(token)


def validate_host(row, expected_id):
    if row.id != expected_id:
        raise ValueError(f"expected consecutive host id {expected_id}")
    if row.kind not in KINDS or row.route not in ROUTES:
        raise ValueError("invalid host kind or route")
    if (row.route == "datagram" and row.seq) or (row.route == "preview" and not row.seq):
        raise ValueError("invalid sequence for route")
    if row.accepted > row.requested:
        raise ValueError("accepted exceeds requested")
    if isinstance(row, HOST_V2):
        if row.desk_path not in ("full", "fast", "fallback", "none"):
            raise ValueError("invalid desktop check")
        if (row.desk_path == "none") != (row.requested == 0):
            raise ValueError("desktop check inconsistent with injection")
        if row.desk_path == "fast" and not row.desktop:
            raise ValueError("unconfirmed fast desktop check")
    if not (0 < row.recv <= row.queued and row.dequeued > 0 and row.done > 0):
        raise ValueError("invalid recv, queued, dequeued or done")
    # The reader and handler may disagree by one tick. Never turn a
    # negative interval into a zero-latency sample.
    if row.dequeued < row.queued - 1:
        raise ValueError("dequeued before queued")
    if not row.requested:
        if any((row.desk_start, row.desk_end, row.desktop, row.before_start,
                row.before_end, row.send_start, row.send_end, row.after_start,
                row.after_end, row.tagged)):
            raise ValueError("unexpected injection fields on skipped event")
    elif not all((row.desk_start, row.desk_end, row.send_start, row.send_end)):
        raise ValueError("missing desktop or SendInput timestamp")
    if (bool(row.before_start) != bool(row.before_end) or
            bool(row.after_start) != bool(row.after_end)):
        raise ValueError("incomplete cursor probe")
    times = [t for t in (row.dequeued, row.desk_start, row.desk_end,
                         row.before_start, row.before_end, row.send_start,
                         row.send_end, row.after_start, row.after_end, row.done) if t]
    if times != sorted(times):
        raise ValueError("non-monotonic handler timestamps")


def read_capture(path, role):
    record = HOST if role == "host" else APP
    rows = {}
    duplicates = Counter()
    line = 0
    try:
        # Both writers emit plain decimal and fixed ASCII fields only.
        # Bound each line, and keep only the first row for a duplicated ID.
        with path.open(encoding="utf-8") as file:
            def fields():
                nonlocal line
                line += 1
                raw = file.readline(512)
                if not raw:
                    raise ValueError("truncated capture (missing header or #end)")
                if len(raw) == 512:
                    raise ValueError("oversized record")
                return raw.rstrip("\n").split(",")

            header = fields()
            if role == "host" and header[:2] == ["#rm-input-v2", "host"]:
                record = HOST_V2
            elif header[:2] != ["#rm-input-v1", role]:
                raise ValueError(f"unsupported {role} header")
            if len(header) != 4:
                raise ValueError(f"invalid {role} header")
            run = number("run", header[2], 255)
            freq = number("frequency", header[3])
            if not run or not freq:
                raise ValueError("run and frequency must be positive")
            if fields() != list(record._fields):
                raise ValueError(f"invalid {role} columns")
            while True:
                values = fields()
                if values[0] == "#end":
                    if len(values) != 3 or number("rows", values[1], U64_MAX) != line - 3:
                        raise ValueError("invalid #end row count")
                    dropped = number("dropped", values[2], U64_MAX)
                    if dropped:
                        raise ValueError(f"capture overflow: {dropped} dropped")
                    if file.read(1):
                        raise ValueError("data after #end")
                    return run, freq, rows, duplicates
                # Both writers stop recording at u16::MAX, including
                # repeated IDs in the receiver buffer.
                if line - 2 > 65535:
                    raise ValueError("capture exceeds writer capacity")
                if len(values) != len(record._fields):
                    raise ValueError("incorrect field count")
                row = record(*(v if k in ("kind", "route", "desk_path") else number(k, v, LIMITS.get(k, I64_MAX))
                               for k, v in zip(record._fields, values)))
                if not row.id:
                    raise ValueError("zero id")
                if role == "host":
                    validate_host(row, line - 2)
                    if record is HOST_V2 and rows and row.worker != rows[1].worker:
                        raise ValueError("input consumer changed during recording")
                elif row.kind not in ("move", *KINDS[2:]):
                    raise ValueError("invalid app kind")
                if row.id in rows:
                    duplicates[row.id] += 1
                else:
                    rows[row.id] = row
    except ValueError as error:
        raise ValueError(f"{role} line {line}: {error}") from error


def accepted(row):
    return row.requested > 0 and row.accepted == row.requested


def match(host, app, duplicates):
    matched = {}
    issues = {name: [] for name in (
        "missing", "duplicate", "unknown_id", "untagged", "not_accepted",
        "wrong_kind", "missing_timestamp", "dispatch_before_get", "early",
        "one_tick_early",
    )}
    for ident, msg in app.items():
        row = host.get(ident)
        if ident in duplicates:
            issues["duplicate"].append(ident)
        if row is None:
            issues["unknown_id"].append(ident)
        elif not accepted(row):
            issues["not_accepted"].append(ident)
        elif not row.tagged:
            issues["untagged"].append(ident)
        elif ident in duplicates:
            continue  # Never take the first, last or most plausible message.
        elif msg.kind != ("move" if row.kind in ("rel", "abs") else row.kind):
            issues["wrong_kind"].append(ident)
        elif not msg.get or not msg.dispatch:
            issues["missing_timestamp"].append(ident)
        elif msg.dispatch < msg.get:
            issues["dispatch_before_get"].append(ident)
        elif msg.get < row.send_start:
            issue = "one_tick_early" if msg.get == row.send_start - 1 else "early"
            issues[issue].append(ident)
        else:
            matched[ident] = msg  # Reception may precede the return of SendInput.
    eligible = {r.id for r in host.values() if accepted(r) and r.tagged}
    issues["missing"] = sorted(eligible.difference(app))
    extra = sum(duplicates.values())
    return matched, {
        "rows": len(app) + extra, "duplicate_extra_rows": extra,
        "eligible": len(eligible), "matched": len(matched),
        "unmatched_eligible": len(eligible) - len(matched),
        "unmatched_rows": len(app) + extra - len(matched),
        "issues": {key: {"n": len(ids), "ids": ids} for key, ids in issues.items()},
    }


def statistics(samples, freq):
    n = len(samples)
    if not n:
        return {"n": 0, "weak_n": True}
    # Integer ticks throughout ranking and threshold comparison, including
    # when QPC is larger than 2**53. Stable ties select the first host ID.
    peak = max(samples, key=lambda pair: pair[0])
    ticks = sorted(value for value, _ in samples)
    over = sum(value * 1_000_000 > 100 * freq for value in ticks)
    result = {"n": n, "weak_n": n < WEAK_N, "gt_100us": over,
              "gt_100us_fraction": over / n, "max_id": peak[1].id,
              "max_route": peak[1].route, "max_us": peak[0] * 1_000_000 / freq}
    for percentile in (50, 95, 99):
        rank = (percentile * n + 99) // 100
        result[f"p{percentile}_us"] = ticks[rank - 1] * 1_000_000 / freq
    return result


def summarize(rows, matched, freq):
    # Each phase has its own denominator. Missing probes and messages
    # contribute no timing. No timestamp is borrowed from a neighbouring ID.
    samples = {key: [] for key in (
        "recv_to_queued", "queued_to_dequeued", "desktop", "cursor_before",
        "cursor_after", "send_input", "queued_to_send_end", "recv_to_send_end",
        "queued_to_done", "recv_to_done",
    )}
    if matched is not None:
        for start in ("send_start", "queued", "recv"):
            for end in ("get", "dispatch"):
                samples[f"{start}_to_{end}"] = []
    v2 = isinstance(rows[0], HOST_V2)
    if v2:
        samples["dequeued_to_desk"] = []
        for path in ("full", "fast", "fallback"):
            samples[f"desktop_{path}"] = []
    for row in rows:
        def add(key, start, end):
            if start and end >= start:
                samples[key].append((end - start, row))

        add("recv_to_queued", row.recv, row.queued)
        add("queued_to_dequeued", row.queued, row.dequeued)
        add("desktop", row.desk_start, row.desk_end)
        if v2 and row.requested:
            add("dequeued_to_desk", row.dequeued, row.desk_start)
            add(f"desktop_{row.desk_path}", row.desk_start, row.desk_end)
        add("cursor_before", row.before_start, row.before_end)
        add("cursor_after", row.after_start, row.after_end)
        if not accepted(row):
            continue
        add("send_input", row.send_start, row.send_end)
        add("queued_to_send_end", row.queued, row.send_end)
        add("recv_to_send_end", row.recv, row.send_end)
        add("queued_to_done", row.queued, row.done)
        add("recv_to_done", row.recv, row.done)
        if matched is not None and row.id in matched:
            msg = matched[row.id]
            for start in ("send_start", "queued", "recv"):
                add(f"{start}_to_get", getattr(row, start), msg.get)
                add(f"{start}_to_dispatch", getattr(row, start), msg.dispatch)

    result = {
        "events": len(rows),
        "routes": dict(Counter(r.route for r in rows)),
        "skipped": sum(not r.requested for r in rows),
        "failed": sum(r.accepted < r.requested for r in rows),
        "partial": sum(0 < r.accepted < r.requested for r in rows),
        "desktop_failed": sum(r.requested > 0 and not r.desktop for r in rows),
        "accepted": sum(accepted(r) for r in rows),
        "untagged_accepted": sum(accepted(r) and not r.tagged for r in rows),
        "eligible": sum(accepted(r) and r.tagged for r in rows),
        "dequeued_one_tick_early": sum(r.dequeued < r.queued for r in rows),
        "min_nonempty_n": min((len(v) for v in samples.values() if v), default=0),
        "phases": {key: statistics(values, freq) for key, values in samples.items()},
    }
    if v2:
        result["worker"] = bool(rows[0].worker)
        result["desktop_checks"] = dict(Counter(r.desk_path for r in rows))
    return result


def report(host_path, app_path=None):
    run, freq, host, _ = read_capture(host_path, "host")
    matched = app_summary = None
    if app_path is not None:
        app_run, app_freq, app, duplicates = read_capture(app_path, "app")
        if (app_run, app_freq) != (run, freq):
            raise ValueError("app and host must have the same run and QPC frequency")
        matched, app_summary = match(host, app, duplicates)
    groups = defaultdict(list)
    for row in host.values():
        groups[row.kind].append(row)
    by_kind = {}
    for kind in KINDS:
        rows = groups[kind]
        if not rows:
            by_kind[kind] = {"events": 0}
            continue
        summary = summarize(rows, matched, freq)
        if len(summary["routes"]) > 1:
            summary["by_route"] = {
                route: summarize([r for r in rows if r.route == route], matched, freq)
                for route in summary["routes"]
            }
        by_kind[kind] = summary
    return {
        "schema": "rm-input-report-v1", "run": run, "frequency_hz": freq,
        "clock": "same Windows boot QPC required", "host_rows": len(host),
        "percentiles": "nearest_rank", "weak_n_below": WEAK_N,
        "by_kind": by_kind, "app": app_summary,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", type=Path)
    parser.add_argument("app", type=Path, nargs="?", help="same recording, machine and boot only")
    args = parser.parse_args()
    try:
        result = report(args.host, args.app)
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
