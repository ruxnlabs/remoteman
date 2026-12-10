#!/usr/bin/env python3
"""read-live-click.py RUN_DIR — match Quartz mouse-downs to the first changed WindowServer frame."""
import bisect
import csv
import math
import statistics
import sys
from pathlib import Path

run = Path(sys.argv[1])
def read(name):
    with (run/name).open() as f:
        return list(csv.DictReader(f))

frames = sorted(read('frames.csv'), key=lambda f:int(f['display_ns']))
times = [int(f['display_ns']) for f in frames]
def ratios(row):
    return int(row['blue_pixels'])/int(row['total_pixels']), int(row['white_pixels'])/int(row['total_pixels'])
def selected(row):
    b,w = ratios(row)
    return b>.72 and w<.2
def cleared(row):
    b,w = ratios(row)
    return b<.28 and w>.45

events = read('events.csv')
result = []
with (run/'clicks.csv').open('w') as f:
    writer = csv.writer(f)
    writer.writerow(['trial','down_ns','up_ns','first_clear_display_ns','click_ms','status'])
    for i, event in enumerate(events):
        down, up = int(event['down_ns']), int(event['up_ns'])
        start = bisect.bisect_right(times, down)
        stop = bisect.bisect_left(times, min(down+1_000_000_000, int(events[i+1]['down_ns']) if i+1<len(events) else down+1_000_000_000))
        hit = next((j for j in range(start,stop) if cleared(frames[j])),None)
        status = 'ok' if start and selected(frames[start-1]) and hit is not None else 'unmatched'
        display = times[hit] if hit is not None else None
        dt = (display-down)/1e6 if display else None
        writer.writerow([event['trial'],down,up,display,round(dt,4) if dt is not None else '',status])
        if status=='ok':
            result.append(dt)
print(f"clicks={len(events)} matched={len(result)}")
if result:
    a = sorted(result)
    print(f"min_ms={a[0]:.3f} median_ms={statistics.median(a):.3f} p95_ms={a[math.ceil(.95*len(a))-1]:.3f} max_ms={a[-1]:.3f}")
