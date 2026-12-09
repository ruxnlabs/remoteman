#!/usr/bin/env python3
"""compare-live-click.py A1 B1 B2 A2 — summarize four 20-click crossover blocks next to the input directories."""
import csv
import math
import statistics
import sys
from pathlib import Path

runs=[Path(s) for s in sys.argv[1:]]
if len(runs)!=4:
    sys.exit(__doc__)
pool={'gpui':[], 'swift':[]}
def stats(label, values):
    a=sorted(values)
    return [label,len(a),min(a),round(statistics.median(a),4),a[math.ceil(.95*len(a))-1],max(a)]
rows=[]
for i,(run,viewer) in enumerate(zip(runs,['gpui','swift','swift','gpui']),1):
    setup=(run/'setup.txt').read_text().splitlines()
    assert setup[0]==viewer and sum('2232x1198 HEVC-10-bit 4:4:4' in line for line in setup)==2, run
    with (run/'clicks.csv').open() as f:
        clicks=list(csv.DictReader(f))
    assert len(clicks)==20 and all(c['status']=='ok' for c in clicks),run
    values=[float(c['click_ms']) for c in clicks]
    rows.append(stats(f'{i}-{viewer}',values))
    pool[viewer]+=values
rows.extend(stats(viewer,v) for viewer,v in pool.items())
with (runs[0].parent/'vergleich.csv').open('w') as f:
    w=csv.writer(f)
    w.writerow(['block_or_viewer','clicks','min_ms','median_ms','p95_ms','max_ms'])
    w.writerows(rows)
for r in rows: print(*r)
