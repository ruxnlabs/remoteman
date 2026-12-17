#!/usr/bin/env python3
"""Usage: python3 -IB tools/read-input-timing.py HOST.csv [APP.csv] [--mac MAC.log] > timing.json

Supply APP only for the same recording on the same Windows system. The
headers check run and QPC frequency but cannot identify a machine or boot.
Incomplete files produce no report. A valid report can contain missing or
unusable messages, which are enumerated by ID and excluded from app timings.

With input-receiver.exe RUN NEW.csv [SECONDS] --positions, app v2 adds
desktop_x,desktop_y,shift for button messages. The optional app.buttons list
contains only matched presses and releases in host ID order. Coordinates are
signed physical desktop pixels. Shift is the flag on that specific message.

Use --mac with one connection's log. Only the clock record carries a run.
Host v3 supplies the desktop area and a QPC/session clock sample. mac.events
reports the local send interval for presses and the local clock sample
interval for keys. Estimates end at the receiver's GetMessage and dispatch,
excluding rendering. Half RTT plus the two sampling half-spans omits drift,
timestamp quantization and AppKit event timestamp error.
For viewers with click routing timestamps, mac.click_paths groups the
observed routes. The raw mouse callback runs independently of AppKit.
Use APP and --mac with --mac-abba for standard/early/early/standard or
--raw-abba for early/raw/raw/early. The latter compares time from the
identified raw down, including on the early path. An AppKit timestamp is
optional on the raw path. Neither the motion source nor the raw down is
evidence of an AppKit event time.
mac.raw_abba requires a matched window target and raw down on each press.
Shown positions, event times and clock estimates have separate coverage.
Negative raw_minus_early_us favors raw. The uncertainty of a difference
of two means uses half the sum of the four individual clock bounds.
For a single uninterrupted primary-button comparison, by_assignment
keeps the original slots even on fallback. Only full groups containing
all four values of a metric contribute to its timing difference.
mac.raw_fallbacks counts declined attempts by direction and reason. Those
lines have no host sequence and never advance or repair a comparison block.

Queue phases include skipped events. Desktop and cursor phases count actual
calls. SendInput and end-to-end phases require full acceptance. The app
phases additionally require a tag and a unique, plausible message. Each
phase reports its own n. Nearest-rank percentiles use integer QPC deltas.
"""

import argparse
import json
import math
from collections import Counter, defaultdict, namedtuple
from pathlib import Path


HOST = namedtuple("Host", """
    id kind route seq recv queued dequeued desk_start desk_end desktop
    before_start before_end send_start send_end after_start after_end done
    requested accepted tagged
""")
HOST_V2 = namedtuple("HostV2", (*HOST._fields, "worker", "desk_path"))
POSITION = ("target_x", "target_y", "area_left", "area_top", "area_width", "area_height")
HOST_V3 = namedtuple("HostV3", (*HOST_V2._fields, *POSITION, "clock_qpc", "clock_us", "clock_span"))
APP = namedtuple("App", "id kind get dispatch")
APP_V2 = namedtuple("AppV2", (*APP._fields, "desktop_x", "desktop_y", "shift"))
KINDS = ("rel", "abs", "button_down", "button_up", "key_down", "key_up")
ROUTES = ("stream", "preview", "datagram")
I64_MAX = (1 << 63) - 1
U64_MAX = (1 << 64) - 1
LIMITS = {"id": 65535, "seq": U64_MAX, "clock_us": U64_MAX, "desktop": 1, "tagged": 1, "worker": 1,
          "requested": (1 << 32) - 1, "accepted": (1 << 32) - 1}
WEAK_N = 100


def number(field, token, maximum=I64_MAX):
    if not token.isascii() or not token.isdecimal() or len(token) > 20 or int(token) > maximum:
        raise ValueError(f"invalid {field}")
    return int(token)


def coordinate(field, token):
    if token.startswith("-"):
        return -number(field, token[1:], 1 << 31)
    return number(field, token, (1 << 31) - 1)


def parse_app(record, values):
    ident, kind, get, dispatch, *position = values
    if kind not in ("move", *KINDS[2:]):
        raise ValueError("invalid app kind")
    base = (number("id", ident, LIMITS["id"]), kind, number("get", get), number("dispatch", dispatch))
    if record is APP:
        return APP(*base)
    if kind not in ("button_down", "button_up"):
        if any(position):
            raise ValueError("unexpected position or Shift on non-button message")
        return APP_V2(*base, None, None, None)
    x, y, shift = position
    if shift not in ("0", "1"):
        raise ValueError("invalid shift")
    return APP_V2(*base, coordinate("desktop_x", x), coordinate("desktop_y", y), int(shift))


def parse_host(record, values):
    base = [v if k in ("kind", "route", "desk_path") else number(k, v, LIMITS.get(k, I64_MAX))
            for k, v in zip(HOST_V2._fields, values)]
    if record is not HOST_V3:
        return record(*base)
    position = values[len(HOST_V2._fields):-3]
    if any(position):
        x, y, left, top = (coordinate(k, v) for k, v in zip(POSITION[:4], position[:4]))
        width, height = (number(k, v, (1 << 32) - 1) for k, v in zip(POSITION[4:], position[4:]))
        if not (left <= x < left + width <= 1 << 31 and top <= y < top + height <= 1 << 31):
            raise ValueError("invalid desktop area or target")
        position = (x, y, left, top, width, height)
    else:
        position = (None,) * len(POSITION)
    qpc, us, span = (number(k, v, LIMITS.get(k, I64_MAX))
                     for k, v in zip(HOST_V3._fields[-3:], values[-3:]))
    if (not qpc or not us) and any((qpc, us, span)):
        raise ValueError("incomplete host clock sample")
    if span // 2 > qpc or qpc + (span + 1) // 2 > I64_MAX:
        raise ValueError("invalid host clock span")
    return record(*base, *position, qpc, us, span)


def validate_host(row, expected_id):
    if row.id != expected_id:
        raise ValueError(f"expected consecutive host id {expected_id}")
    if row.kind not in KINDS or row.route not in ROUTES:
        raise ValueError("invalid host kind or route")
    if (row.route == "datagram" and row.seq) or (row.route == "preview" and not row.seq):
        raise ValueError("invalid sequence for route")
    if row.accepted > row.requested:
        raise ValueError("accepted exceeds requested")
    if isinstance(row, HOST_V3) and row.clock_qpc and row.clock_qpc - row.clock_span // 2 != row.done:
        raise ValueError("host clock bracket must begin at done")
    if isinstance(row, HOST_V3) and row.target_x is not None and row.kind not in ("abs", "button_down", "button_up"):
        raise ValueError("unexpected target on host event")
    if isinstance(row, (HOST_V2, HOST_V3)):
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
            if role == "host" and header[:2] == ["#rm-input-v3", role]:
                record = HOST_V3
            elif header[:2] == ["#rm-input-v2", role]:
                record = HOST_V2 if role == "host" else APP_V2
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
                if role == "app":
                    row = parse_app(record, values)
                else:
                    row = parse_host(record, values)
                if not row.id:
                    raise ValueError("zero id")
                if role == "host":
                    validate_host(row, line - 2)
                    if record is not HOST and rows and row.worker != rows[1].worker:
                        raise ValueError("input consumer changed during recording")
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


def matched_buttons(host, matched):
    """Yield (host row, app v2 row) for unique validated button IDs in host order."""
    for ident, row in host.items():
        msg = matched.get(ident)
        if isinstance(msg, APP_V2) and msg.desktop_x is not None:
            yield row, msg


CLOCK = namedtuple("Clock", "run kind event_ns mac_ns host_us rtt_us span_ns")
PRESS = namedtuple("Press", "motion event_ns send_ns shown target width height stages")
STAGES = namedtuple("Stages", "path raw monitor route lock end")
MAC_KINDS = ("button_down", "key_down", "key_up")
RAW_FALLBACK_REASONS = ("ownership", "focus", "controls", "device", "keyboard", "queued_input",
                        "stale", "presentation", "expired", "device_busy", "device_time", "buttons")


def parse_clock(fields):
    kind = fields["kind"]
    run = number("run", fields["run"], 255)
    if not run or kind not in MAC_KINDS:
        raise ValueError("invalid run or kind")
    return CLOCK(run, kind, *(number(k, fields[k], U64_MAX) for k in CLOCK._fields[2:]))


def parse_fallback(fields):
    down, reason = fields["down"], fields["reason"]
    if down not in ("0", "1") or reason not in RAW_FALLBACK_REASONS:
        raise ValueError("invalid raw fallback")
    return ("button_down" if down == "1" else "button_up"), reason


def click_stages(fields, event, send):
    """Keep AppKit's serial intervals separate from the independent raw callback."""
    names = ("raw_ns", "monitor_ns", "route_ns", "lock_ns", "core_end_ns")
    if "path" not in fields and not any(k in fields for k in names):
        return None  # Prior viewer.

    def stamp(k):
        return None if fields[k] == "na" else number(k, fields[k], U64_MAX)

    raw, monitor, route, lock, end = map(stamp, names)
    path = fields["path"]
    if path not in ("early", "standard", "raw") or (path == "early" and not monitor):
        raise ValueError("invalid click path")
    if not route or not lock or not end or not (route <= lock <= send <= end):
        raise ValueError("invalid button dispatch order")
    if path == "raw" and (not raw or raw > route or monitor is not None):
        raise ValueError("invalid raw dispatch")
    if ((monitor is not None and not 0 < monitor <= route) or
            (event and event > (monitor or route)) or
            (raw is not None and not 0 < raw <= lock)):
        raise ValueError("invalid callback time")
    return STAGES(path, raw, monitor, route, lock, end)


def click_intervals(press, include_raw):
    path, raw, monitor, route, lock, end = press.stages
    event, send = press.event_ns, press.send_ns
    result = dict(path=path, route_to_lock_us=(lock - route) / 1000,
                  lock_to_send_us=(send - lock) / 1000, core_us=(end - send) / 1000)
    if monitor:
        result.update(monitor_to_route_us=(route - monitor) / 1000,
                      monitor_to_send_us=(send - monitor) / 1000)
        if event:
            result["event_to_monitor_us"] = (monitor - event) / 1000
        if raw:
            # Signed: the raw queue may be scheduled after the local monitor.
            result["monitor_minus_raw_us"] = (monitor - raw) / 1000
    if raw:
        result["raw_to_send_us"] = (send - raw) / 1000
        if include_raw:
            # Only on the raw path is the callback necessarily before routing.
            result.update(raw_to_route_us=(route - raw) / 1000, raw_to_lock_us=(lock - raw) / 1000)
    return result


def parse_press(fields):
    def value(key):
        return number(key, fields[key], U64_MAX)

    width, height = value("width"), value("height")

    def point(name):
        x, y = value(name + "_x"), value(name + "_y")
        if x >= width or y >= height:
            raise ValueError("point outside video")
        return x, y

    shown = None
    if (fields["shown_x"], fields["shown_y"]) != ("na", "na"):
        shown = point("shown")
    logical, target = point("logical"), point("target")
    mode, origin = fields["mode"], fields["origin"]
    # On a raw down the later NSEvent frame is an independent observation.
    # It may disagree with the chosen point or be unavailable altogether.
    if fields.get("path") == "raw":
        valid = ((origin == "presented" and mode == "presented") or
                 (origin == "logical" and target == logical))
    else:
        presented = mode == "presented" and shown is not None
        valid = origin == ("presented" if presented else "logical") and target == (shown if presented else logical)
    if mode not in ("logical", "presented") or not valid:
        raise ValueError("inconsistent cursor target")
    event = None if fields["event_ns"] == "na" else value("event_ns")
    send = value("send_ns")
    if not send or (event and (send < event or value("event_send_ns") != send - event)):
        raise ValueError("invalid local send interval")
    try:
        stages = click_stages(fields, event, send)
    except (KeyError, ValueError):
        stages = {}  # Bad optional diagnostics do not erase a valid target.
    return PRESS(value("motion"), event, send, shown, target, width, height, stages)


def read_mac(path, run, issues):
    # A cursor line has no run of its own. Never pick one by file order,
    # proximity or timestamp, even when only one duplicate looks usable.
    clocks, presses, fallbacks = {}, {}, {}
    with path.open(encoding="utf-8", errors="replace") as log:
        for line, raw in enumerate(log, 1):
            if "remoteman: input clock " in raw:
                marker, key, rows, parse, label = "input clock", "seq", clocks, parse_clock, "clock"
            elif "remoteman: cursor absolute " in raw:
                marker, key, rows, parse, label = "cursor absolute", "click", presses, parse_press, "cursor"
            elif "remoteman: cursor raw fallback " in raw:
                marker, key, rows = "cursor raw fallback", "raw_ns", fallbacks
                parse, label = parse_fallback, "raw_fallback"
            else:
                continue
            tokens = raw.split("remoteman: " + marker + " ", 1)[1].split()
            fields = {k: v for k, sep, v in (token.partition("=") for token in tokens) if sep}
            try:
                seq = number(key, fields[key], U64_MAX)
                if not seq:
                    raise ValueError("unnumbered")
            except (KeyError, ValueError):
                issues[f"invalid_{label}_lines"].append(line)
                continue
            try:
                if len(fields) != len(tokens):
                    raise ValueError("malformed fields")
                row = parse(fields)
            except (KeyError, ValueError):
                issues[f"invalid_{label}_lines"].append(line)
                row = None
            if rows is clocks and row and row.run != run:
                issues["wrong_run"].append(seq)
                row = None
            if seq in rows:
                issues[f"duplicate_{label}"].append(seq)
                row = None
            rows[seq] = row
    return clocks, presses, fallbacks


def window_position(result, press, target, msg, issues):
    if not isinstance(msg, APP_V2):
        issues["missing_window_position"].append(result["seq"])
        return
    x = msg.desktop_x - target.area_left
    y = msg.desktop_y - target.area_top
    if not (0 <= x < target.area_width and 0 <= y < target.area_height):
        issues["window_outside_area"].append(result["seq"])
        return
    # Cursor feedback uses the pixel origin, including on scaled displays.
    x = x * press.width / target.area_width
    y = y * press.height / target.area_height
    result.update(window_x_px=x, window_y_px=y,
                  window_to_target_px=math.dist((x, y), press.target),
                  window_to_host_target_px=math.hypot(
                      (msg.desktop_x - target.target_x) * press.width / target.area_width,
                      (msg.desktop_y - target.target_y) * press.height / target.area_height))
    if press.shown is not None:
        result["window_to_shown_px"] = math.dist((x, y), press.shown)


def estimate_latency(result, row, msg, clock, event, send, freq, issues, raw=None):
    if not clock.host_us or not isinstance(row, HOST_V3) or not row.clock_us:
        issues["missing_sync"].append(row.seq)
        return
    # Translate through the shared session clock. Subtract like epochs
    # before scaling so large QPC and uptime values retain individual ticks.
    clock_delta_ns = (row.clock_us - clock.host_us) * 1000

    def elapsed_us(start, qpc):
        ns = clock.mac_ns - start + clock_delta_ns
        return (ns * freq + (qpc - row.clock_qpc) * 1_000_000_000) / (1000 * freq)

    sampling = (clock.span_ns / 1000 + row.clock_span * 1_000_000 / freq) / 2
    uncertainty = clock.rtt_us / 2 + sampling
    if elapsed_us(send, row.recv) + uncertainty < 0:
        issues["implausible_sync"].append(row.seq)
        return
    # Both origins use the same clock exchange. Never infer one from the other.
    estimates = {}
    implausible = False
    for name, start in (("event", event), ("raw", raw)):
        if not start:
            continue
        get = elapsed_us(start, msg.get)
        if get < 0:
            implausible = True
            continue
        estimates[f"{name}_to_get_est_us"] = get
        estimates[f"{name}_to_dispatch_est_us"] = elapsed_us(start, msg.dispatch)
    if implausible:
        issues["implausible_sync"].append(row.seq)
    if estimates:
        result.update(estimates, rtt_us=clock.rtt_us, sampling_uncertainty_us=sampling, uncertainty_us=uncertainty)


def click_paths(events, include_raw=False):
    """Report each stage with its own denominator, including valid zeroes."""
    paths = {}
    for path in ("standard", "early", "raw"):
        clicks = [r for r in events if r.get("path") == path]
        if not clicks:
            continue
        positions = [r["window_to_shown_px"] for r in clicks if "window_to_shown_px" in r]
        phases = {}
        for field in ("event_to_monitor_us", "monitor_minus_raw_us", "raw_to_send_us",
                      "monitor_to_route_us", "route_to_lock_us", "lock_to_send_us",
                      "monitor_to_send_us", "event_to_send_us", "core_us",
                      "event_to_dispatch_est_us", "uncertainty_us", "raw_to_route_us",
                      "raw_to_lock_us", "raw_to_get_est_us", "raw_to_dispatch_est_us"):
            values = sorted(r[field] for r in clicks if field in r)
            n = len(values)
            if n:
                phases[field] = {"n": n, "weak_n": n < WEAK_N, "max": values[-1],
                                 **{f"p{p}": values[(n * p - 1) // 100] for p in (50, 95, 99)}}
        paths[path] = {"presses": len(clicks), "matched_shown": len(positions),
                       "exact_shown": positions.count(0), "max_error_px": max(positions, default=None),
                       "phases": phases}
        if include_raw:
            targets = [r["window_to_target_px"] for r in clicks if "window_to_target_px" in r]
            paths[path].update(matched_target=len(targets), exact_target=targets.count(0),
                               max_target_error_px=max(targets, default=None))
    return paths


def correlate(path, run, freq, host, matched, *, raw_abba=False):
    issues = defaultdict(list)
    clocks, presses, fallbacks = read_mac(path, run, issues)
    # Earlier viewers also logged raw boundaries. Keep their reports unchanged
    # unless the caller explicitly requests a comparison from that origin.
    include_raw = raw_abba or bool(fallbacks) or any(
        p and p.stages and p.stages.path == "raw" for p in presses.values())
    counts = Counter(row.seq for row in host.values() if row.seq)
    issues["duplicate_host_seq"] = sorted(seq for seq, n in counts.items() if n > 1)
    issues["unknown_host_seq"] = sorted((clocks.keys() | presses.keys()) - counts.keys())
    buttons = {r.seq for r in host.values() if r.kind == "button_down"}
    issues["unexpected_cursor"] = sorted((presses.keys() & counts.keys()) - buttons)
    events = []
    for row in host.values():
        seq = row.seq
        if row.kind not in MAC_KINDS:
            if seq in clocks:
                issues["wrong_kind"].append(seq)
            continue
        if not seq:
            issues["unnumbered_host_ids"].append(row.id)
            continue
        if seq not in clocks:
            issues["missing_clock"].append(seq)
        if row.kind == "button_down" and seq not in presses:
            issues["missing_cursor"].append(seq)
        clock = clocks.get(seq)
        if not clock or counts[seq] != 1:
            continue
        if clock.kind != row.kind:
            issues["wrong_kind"].append(seq)
            continue
        msg = matched.get(row.id)
        result = {"seq": seq, "id": row.id, "kind": row.kind}
        event = send = clock.event_ns
        raw = None
        if row.kind == "button_down":
            press = presses.get(seq)
            if not press:
                continue
            if press.motion == seq:
                target = row
            else:
                target = host.get(row.id - 1)
                if (not press.motion or press.motion + 1 != seq or counts[press.motion] != 1 or
                        not target or target.kind != "abs" or target.seq != press.motion or
                        getattr(row, "target_x", None) is not None):
                    issues["invalid_motion"].append(seq)
                    continue
            event, send = press.event_ns, press.send_ns
            result.update(motion=press.motion, target_id=target.id)
            if press.stages == {}:
                issues["invalid_click_stages"].append(seq)
            elif press.stages:
                result.update(click_intervals(press, include_raw))
                if include_raw:
                    raw = press.stages.raw
            if include_raw:
                result.update(target_x_px=press.target[0], target_y_px=press.target[1])
                if press.shown is not None:
                    result.update(shown_x_px=press.shown[0], shown_y_px=press.shown[1],
                                  target_to_shown_px=math.dist(press.target, press.shown))
            if event:
                result["event_to_send_us"] = (send - event) / 1000
            if press.shown is None:
                issues["missing_shown"].append(seq)
            if getattr(target, "target_x", None) is None:
                issues["missing_target"].append(seq)
            elif msg:
                window_position(result, press, target, msg, issues)
        events.append(result)
        if not event and result.get("path") != "raw":
            issues["missing_event"].append(seq)
        if not event and not raw:
            continue
        # CoreClient samples after enqueue. For keys the only earlier
        # timestamp available is the AppKit event itself.
        if (clock.mac_ns - clock.span_ns // 2 < send or
                clock.mac_ns + (clock.span_ns + 1) // 2 > U64_MAX):
            issues["invalid_mac_time"].append(seq)
        else:
            if row.kind != "button_down":
                # The key log provides a dispatch clock sample, no send stamp.
                result["event_to_mac_clock_us"] = (clock.mac_ns - event) / 1000
                result["mac_span_ns"] = clock.span_ns
            if msg:
                estimate_latency(result, row, msg, clock, event, send, freq, issues, raw)
    result = {"events": events, "issues": {k: v for k, v in issues.items() if v},
              "uncertainty": "half RTT + sampling half-spans, excluding drift and timestamp precision"}
    paths = click_paths(events, include_raw)
    if paths:
        result["click_paths"] = paths
    if fallbacks or raw_abba:
        # A declined attempt can also be a local click with no host message.
        rejections = {"button_down": Counter(), "button_up": Counter()}
        for fallback in fallbacks.values():
            if fallback:
                kind, reason = fallback
                rejections[kind][reason] += 1
        result["raw_fallbacks"] = {kind: dict(counts) for kind, counts in rejections.items()}
    return result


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
    v2 = isinstance(rows[0], (HOST_V2, HOST_V3))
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


def block_differences(block, measures, raw):
    differences = {}
    for key in measures:
        if all(key in e for e in block):
            a, b, c, d = (e[key] for e in block)
            differences[key] = math.fsum((b, c, -a, -d)) / 2 if raw else (b + c - a - d) / 2
    return differences


def mean_differences(groups, measures, second):
    comparison = {}
    for key in measures:
        values = [diff[key] for diff, _ in groups if key in diff]
        if not values:
            continue
        comparison[key] = {"blocks": len(values), "mean": sum(values) / len(values),
                           f"{second}_faster": sum(v < 0 for v in values)}
        if key.endswith("_est_us"):
            bounds = [bound for diff, bound in groups if key in diff and bound is not None]
            if len(bounds) == len(values):
                comparison[key]["mean_uncertainty_us"] = sum(bounds) / len(values)
    return comparison


def paired_clicks(host, events, *, raw=False):
    """Keep blocks aligned with actual host downs even when a sample is unusable."""
    first, second = ("early", "raw") if raw else ("standard", "early")
    plan = [first, second, second, first]
    presses = {e["id"]: e for e in events if e["kind"] == "button_down"}
    order = [row.id for row in host.values() if row.kind == "button_down"]
    kept, incomplete, unpaired = [], [], []
    if raw:
        # A missing AppKit copy also leaves its displayed point unknown.
        # The actual send and the window's target check remain independent.
        required = ("window_to_target_px", "raw_to_send_us")
        measures = ("raw_to_route_us", "route_to_lock_us", "raw_to_lock_us", "lock_to_send_us",
                    "raw_to_send_us", "core_us", "raw_to_get_est_us", "raw_to_dispatch_est_us",
                    "event_to_send_us", "event_to_dispatch_est_us")
    else:
        required = ("window_to_shown_px", "event_to_send_us", "monitor_to_send_us")
        measures = ("event_to_monitor_us", "monitor_to_send_us", "event_to_send_us",
                    "event_to_dispatch_est_us")
    paired, assigned = [], []
    slots = {path: Counter() for path in (first, second)}
    details, deviations = [], []
    for i in range(0, len(order), 4):
        ids = order[i:i + 4]
        block = [presses.get(key, {}) for key in ids]
        paths = [e.get("path") for e in block]
        differences = block_differences(block, measures, raw) if len(ids) == 4 else {}
        bound = None
        if raw:
            for ident, actual, expected in zip(ids, paths, plan):
                slots[expected][actual or "unknown"] += 1
                if actual and actual != expected:
                    deviations.append({"id": ident, "expected": expected, "actual": actual})
            if any(key.endswith("_est_us") for key in differences):
                # Each of the four clock errors enters with weight +/- 1/2.
                bound = sum(e["uncertainty_us"] for e in block) / 2
            if len(ids) == 4:
                # Do not let a veto, a missing receiver sample or the actual
                # route change which two presses were offered direct dispatch.
                assigned.append((differences, bound))
        if raw and (len(ids) != 4 or None in paths):
            incomplete.append(ids)
            continue
        if paths != plan:
            unpaired.append(ids)
            continue
        if any(key not in e for e in block for key in required):
            incomplete.append(ids)
            continue
        kept.extend(block)
        # A nonzero target error must remain visible in the matched sample.
        paired.append((differences, bound))
        if raw:
            detail = {"ids": ids, "raw_minus_early_us": differences}
            if bound is not None:
                detail["uncertainty_us"] = bound
            details.append(detail)
    comparison = mean_differences(paired, measures, second)
    result = {"blocks": len(kept) // 4, "incomplete_ids": incomplete,
              "unpaired_ids": unpaired, "paths": click_paths(kept, raw),
              f"{second}_minus_{first}_us": comparison}
    if raw:
        result["block_deltas"] = details
        result["deviations"] = deviations
        result["by_assignment"] = {
            "blocks": len(assigned),
            "all_presses_by_slot": {name: dict(counts) for name, counts in slots.items()},
            "raw_slot_minus_early_slot_us": mean_differences(assigned, measures, "raw_slot"),
        }
    return result


def report(host_path, app_path=None, mac_path=None, *, mac_abba=False, raw_abba=False):
    if mac_abba and raw_abba:
        raise ValueError("choose either --mac-abba or --raw-abba")
    if (mac_abba or raw_abba) and (app_path is None or mac_path is None):
        option = "--raw-abba" if raw_abba else "--mac-abba"
        raise ValueError(f"{option} requires APP and --mac")
    run, freq, host, _ = read_capture(host_path, "host")
    matched = app_summary = None
    if app_path is not None:
        app_run, app_freq, app, duplicates = read_capture(app_path, "app")
        if (app_run, app_freq) != (run, freq):
            raise ValueError("app and host must have the same run and QPC frequency")
        matched, app_summary = match(host, app, duplicates)
        buttons = [
            {"id": row.id, "kind": row.kind, "desktop_x": msg.desktop_x,
             "desktop_y": msg.desktop_y, "shift": msg.shift}
            for row, msg in matched_buttons(host, matched)
        ]
        if buttons:
            app_summary["buttons"] = buttons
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
    result = {
        "schema": "rm-input-report-v1", "run": run, "frequency_hz": freq,
        "clock": "same Windows boot QPC required", "host_rows": len(host),
        "percentiles": "nearest_rank", "weak_n_below": WEAK_N,
        "by_kind": by_kind, "app": app_summary,
    }
    if mac_path is not None:
        result["mac"] = correlate(mac_path, run, freq, host, matched or {}, raw_abba=raw_abba)
        if mac_abba:
            result["mac"]["abba"] = paired_clicks(host, result["mac"]["events"])
        if raw_abba:
            result["mac"]["raw_abba"] = paired_clicks(host, result["mac"]["events"], raw=True)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", type=Path)
    parser.add_argument("app", type=Path, nargs="?", help="same recording, machine and boot only")
    parser.add_argument("--mac", type=Path, help="Mac input clock and absolute press log for this run")
    parser.add_argument("--mac-abba", action="store_true",
                        help="compare complete standard/early/early/standard press blocks")
    parser.add_argument("--raw-abba", action="store_true",
                        help="compare complete early/raw/raw/early press blocks from raw down")
    args = parser.parse_args()
    try:
        result = report(args.host, args.app, args.mac, mac_abba=args.mac_abba, raw_abba=args.raw_abba)
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
