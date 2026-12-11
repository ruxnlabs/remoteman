"""Score one switch towards the ClearType target in a display-patch --text CSV."""

import argparse
import csv
import json
import math
from pathlib import Path


def read_samples(path):
    samples = []
    with path.open(newline="") as stream:
        for row in csv.DictReader(stream):
            stamp = int(row["display_ns"])
            errors = [float(row[name + "_mae"]) for name in ("marker", "black", "red", "blue", "cyan")]
            if not all(math.isfinite(value) and 0 <= value <= 255 for value in errors):
                raise ValueError("Invalid pixel error")
            if samples and stamp <= samples[-1][0]:
                raise ValueError("Display timestamps must increase")
            samples.append((stamp, errors))
    return samples


def measure(samples, start, duration_ms, glyph_limit, marker_limit):
    # Include the first complete sample at or beyond the endpoint as the final check.
    # The target must still be held at that point. Do not extrapolate across an idle tail.
    end = start + duration_ms * 1_000_000
    before = [sample for sample in samples if sample[0] < start]
    within = [sample for sample in samples if start <= sample[0] < end]
    tail = next((sample for sample in samples if sample[0] >= end), None)
    if not before or before[-1][1][0] <= marker_limit:
        return {"status": "missing_previous_scene"}
    if not tail:
        return {"status": "incomplete_observation", "samples_in_window": len(within)}
    checked = within + [tail]
    representative = next((t for t, errors in checked if errors[0] <= marker_limit), None)
    previous = before[-1][0]
    largest_gap = 0
    onset = None
    onset_previous = None
    for stamp, errors in checked:
        largest_gap = max(largest_gap, stamp - previous)
        if errors[0] > marker_limit or max(errors[1:]) > glyph_limit:
            onset = None
        elif onset is None:
            onset, onset_previous = stamp, previous
        previous = stamp
    if tail[1][0] > marker_limit:
        status = "target_missing_at_final_check"
    elif onset is None:
        status = "no_sustained_pass_observed"
    elif onset > end:
        status = "first_sustained_pass_observed_after_endpoint"
    else:
        status = "observed"
    result = {
        "status": status,
        "observation_ms": duration_ms,
        "samples_in_window": len(within),
        "last_check_ms": (tail[0] - start) / 1e6,
        "largest_sample_gap_ms": largest_gap / 1e6,
        "first_target_marker_ms": (representative - start) / 1e6 if representative is not None else None,
    }
    if onset is not None:
        result.update(
            sharp_display_ns=onset,
            last_nonpassing_or_trigger_ms=max(0, onset_previous - start) / 1e6,
            observed_sharp_ms=(onset - start) / 1e6,
        )
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("csv", type=Path)
    parser.add_argument("start_ns", type=int, help="Mac monotonic timestamp of switch trigger")
    parser.add_argument("--duration-ms", type=int, default=1000)
    parser.add_argument("--glyph-limit", type=float, default=5)
    parser.add_argument("--marker-limit", type=float, default=32)
    args = parser.parse_args()
    if args.duration_ms <= 0 or not all(0 <= limit <= 255 for limit in (args.glyph_limit, args.marker_limit)):
        parser.error("Use a positive observation duration and error thresholds in 0..255")
    print(json.dumps(measure(read_samples(args.csv), args.start_ns, args.duration_ms, args.glyph_limit, args.marker_limit)))
