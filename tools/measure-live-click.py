#!/usr/bin/env python3
"""measure-live-click.py OUTPUT_DIR — run after selecting 20 m's in the verified German Run dialog, 2232×1274 GPUI window on PD34."""
import argparse
import csv
import random
import re
import subprocess
import sys
import time
from pathlib import Path

tools = Path(__file__).resolve().parents[2]
check = tools / 'live-check'
parser = argparse.ArgumentParser()
parser.add_argument('output', type=Path)
parser.add_argument('--trials', type=int, default=40)
parser.add_argument('--height', type=int, default=1274)
parser.add_argument('--patch-y', type=int, default=1114)
parser.add_argument('--click-y', type=float, default=.8783)
args = parser.parse_args()
out = args.output
out.mkdir(exist_ok=True, parents=True)
frames = out / 'frames.csv'
rng = random.Random(731)

def window():
    return subprocess.check_output([check, 'window'], text=True).strip()

def last_state():
    lines = frames.read_text().splitlines()
    for row in reversed(lines):
        fields = row.split(',')
        if len(fields) == 4 and all(s.isdigit() for s in fields):
            _, blue, white, total = map(int, fields)
            return blue/total, white/total
    return 0, 0

def wait_state(selected):
    deadline = time.monotonic() + 2
    while time.monotonic() < deadline:
        b, w = last_state()
        matches = (b > .72 and w < .20) if selected else (b < .28 and w > .45)
        if matches:
            return
        time.sleep(.02)
    raise RuntimeError(f"unconfirmed selection state (selected={selected}, blue={b}, white={w})")

geometry = window()
m = re.fullmatch(rf'\d+ \(([\d.]+), ([\d.]+), 2232.0, {args.height}.0\) front true', geometry)
if not m:
    sys.exit('Expected foreground test window with requested geometry')
x, y = (int(float(v)) for v in m.groups())
print(geometry, flush=True)
with frames.open('x') as raw, (out/'events.csv').open('x') as events:
    cap = subprocess.Popen([tools/'display-patch', str(x+100), str(y+args.patch_y), '64', '8', '120'], stdout=raw)
    try:
        log = csv.writer(events)
        log.writerow(['trial', 'down_ns', 'up_ns'])
        subprocess.run([check, 'move', '0.148', str(args.click_y)], check=True)
        for trial in range(1, args.trials+1):
            wait_state(True)
            time.sleep(rng.uniform(.31, .76))
            if window() != geometry:
                raise RuntimeError('Test window moved or lost focus')
            wait_state(True)
            pair = subprocess.check_output([check, 'timed-click', '0.148', str(args.click_y)], text=True).splitlines()
            down, up = map(int, pair)
            log.writerow([trial, down, up])
            events.flush()
            wait_state(False)
            if trial != args.trials:
                subprocess.run([check, 'select-line'], check=True)
        time.sleep(.3)
    finally:
        if cap.poll() is None:
            cap.terminate()
        cap.wait()
