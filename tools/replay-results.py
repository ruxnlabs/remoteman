"""Usage: python3 tools/replay-results.py CAPTURES PATH_TO_SWIFT_AB_ANALYSIS

Use the Swift A/B's report and nearest-rank percentiles. Fail on mismatched
window settings, missing audits, duplicate frames or incomplete traces.
"""
import csv
import sys
from pathlib import Path
from collections import defaultdict

def measure(trace, bar):
    events = defaultdict(dict)
    with trace.open() as stream:
        for row in csv.DictReader(stream):
            n, t, u = (int(row[key]) for key in ("frame", "time_ns", "extra"))
            entries = events[row["event"]]
            assert n not in entries, (trace, "duplicate", n)
            entries[n] = (t, u)
    decoded, draw, gpu, pres = (events[key] for key in ("decoded", "drawable", "gpu", "display"))
    start = min(received for _, received in decoded.values()) + 5_000_000_000
    end = start + 18_000_000_000
    log = trace.with_suffix(".log").read_text()
    assert "stream=HEVC 4:4:4 10-bit 3440×1440 @240 hardware=true frames=5760 present=arrival pick=early" in log
    audits = [dict(item.split("=", 1) for item in line.split()[1:])
              for line in log.splitlines() if line.startswith("audit ")]
    before = max(i for i, a in enumerate(audits) if int(a["ns"]) <= start)
    after = min(i for i, a in enumerate(audits) if int(a["ns"]) >= end)
    expected = dict(display="PD34", hz="240.0", maxHz="240", frame="3344x1296", pixels="3344x1264",
                    scale="1.0", layer="CAMetalLayer", format="94", count="2", vsync="false",
                    visible="true", key="true", full="false", bar="true" if bar == "on" else "false")
    audited = audits[before:after + 1]
    for a in audited:
        assert expected.items() <= a.items(), (trace, a)
    assert all(int(b["ns"])-int(a["ns"]) < 1_100_000_000 for a,b in zip(audited,audited[1:]))
    assert min(t for t,_ in pres.values()) < start < end < max(t for t,_ in pres.values())
    shows = sorted((t,n) for n,(t,_) in pres.items() if start <= t < end)
    ages = [(t-decoded[n][0])/1e6 for t,n in shows]
    assert min(ages) >= 0
    return dict(ages=ages,
                gpu_display=[(t-gpu[n][0])/1e6 for t,n in shows],
                wait=[(u-t)/1e6 for t,u in draw.values() if start<=u<end],
                gaps=[(t-s)/1e6 for (s,_),(t,_) in zip(shows,shows[1:])],
                n_decode=sum(start<=t<end for t,_ in decoded.values()),
                skipped=sum(start<=t<end and n not in pres for n,(t,_) in decoded.items()),
                seconds=18)

def result(data, swift):
    return {**swift.report(data),
            "gap_p50_ms": round(swift.percentile(data["gaps"], .50), 3),
            "gap_p95_ms": round(swift.percentile(data["gaps"], .95), 3)}

if __name__ == "__main__":
    folder = Path(sys.argv[1])
    sys.dont_write_bytecode = True  # Leave the reference analysis directory untouched.
    sys.path.insert(0, str(Path(sys.argv[2]).resolve()))
    import drawable_results as swift
    pools, runs = {}, []
    for trace in sorted(folder.glob("run-*.csv")):
        bar = trace.stem.split("-")[-1]
        assert bar in {"on", "off"}
        data = measure(trace, bar)
        runs.append(dict(run=trace.stem, bar=bar, **result(data, swift)))
        if bar not in pools:
            pools[bar] = data
        else:
            for k, v in data.items():
                pools[bar][k] += v
    assert {row["bar"] for row in runs} == {"on","off"}
    swift.save(folder/"runs.csv", runs)
    swift.save(folder/"summary.csv", [dict(bar=b, **result(pools[b],swift)) for b in ("on","off")])
