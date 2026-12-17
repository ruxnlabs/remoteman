#!/usr/bin/env python3
"""What NVENC's split encoding costs the picture, from the streams the Windows host's
`split_quality` test writes (crates/remoteman-host-windows/src/splittest.rs).

    tools/split-quality.py DIR [--hevc-decoder PATH] [--baseline SPLIT]

DIR holds streams.tsv, the streams and the pictures that went in. Each stream is decoded (AV1
with dav1d; HEVC with tools/hevc-to-yuv.swift, compiled: `swiftc -O tools/hevc-to-yuv.swift`)
and compared with libvmaf's `vmaf` tool: PSNR of the luma and VMAF, over the pictures after the
first 30. Then, for each kind of picture, size and codec, how many more bits a split needs for
the same quality as the baseline split (BD-rate, with straight lines between the measured
points). Scores are kept in DIR/scores.json, so a second run only measures what is new.
"""
import json, math, os, subprocess, sys, tempfile

SKIP = 30


def score(d, row, hevc_decoder):
    name, content, w, h, codec = row[0], row[1], int(row[2]), int(row[3]), row[4]
    leave = int(row[11]) if len(row) > 11 else SKIP  # pictures of the stream before the first compared
    ref = os.path.join(d, f"{content}-{w}x{h}.yuv")
    with tempfile.TemporaryDirectory(dir=d) as tmp:
        yuv, out = os.path.join(tmp, "d.yuv"), os.path.join(tmp, "s.json")
        if codec == "av1":
            subprocess.run(["dav1d", "-q", "-i", os.path.join(d, name), "-o", yuv], check=True)
            skip = leave
        else:
            subprocess.run([hevc_decoder, os.path.join(d, name), yuv, str(leave)], check=True, stderr=subprocess.DEVNULL)
            skip = 0
        model = "version=vmaf_4k_v0.6.1" if h >= 2000 else "version=vmaf_v0.6.1"
        subprocess.run(["vmaf", "-r", ref, "-d", yuv, "-w", str(w), "-h", str(h), "-p", "420", "-b", "10", "--frame_skip_dist", str(skip),
                        "--threads", str(os.cpu_count() or 8), "--feature", "psnr", "--model", model, "--json", "-o", out, "-q"], check=True)
        got = json.load(open(out))
        frames = got["frames"]
        return {"frames": len(frames), "psnr_y": got["pooled_metrics"]["psnr_y"]["mean"], "psnr_y_min": got["pooled_metrics"]["psnr_y"]["min"],
                "vmaf": got["pooled_metrics"]["vmaf"]["mean"], "vmaf_min": got["pooled_metrics"]["vmaf"]["min"]}


def log_rate_at(points, q):
    """log10 of the rate at quality q, on straight lines between the points (sorted by quality)."""
    for (q0, r0), (q1, r1) in zip(points, points[1:]):
        if q0 <= q <= q1:
            t = 0 if q1 == q0 else (q - q0) / (q1 - q0)
            return math.log10(r0) + (math.log10(r1) - math.log10(r0)) * t
    return None


def bd_rate(base, other):
    """How many more bits `other` needs than `base` for the same quality, in percent, over the
    qualities both reach; None where they do not overlap."""
    base, other = sorted(base), sorted(other)
    lo, hi = max(base[0][0], other[0][0]), min(base[-1][0], other[-1][0])
    if hi <= lo:
        return None
    n, total = 400, 0.0
    for i in range(n + 1):
        q = lo + (hi - lo) * i / n
        total += log_rate_at(other, q) - log_rate_at(base, q)
    return (10 ** (total / (n + 1)) - 1) * 100


def main():
    args = sys.argv[1:]
    d = args[0]
    hevc = args[args.index("--hevc-decoder") + 1] if "--hevc-decoder" in args else "hevc-to-yuv"
    baseline = args[args.index("--baseline") + 1] if "--baseline" in args else "0"
    rows = {}
    for line in open(os.path.join(d, "streams.tsv")):
        row = line.rstrip("\n").split("\t")
        if os.path.exists(os.path.join(d, row[0])):
            rows[row[0]] = row  # the last line for a name is the stream that is there
    kept = os.path.join(d, "scores.json")
    scores = json.load(open(kept)) if os.path.exists(kept) else {}
    for name, row in rows.items():
        key = name + "@" + row[8]
        if key not in scores:
            scores[key] = score(d, row, hevc)
            json.dump(scores, open(kept, "w"), indent=1)
            print(f"  measured {name}: PSNR-Y {scores[key]['psnr_y']:.2f} dB, VMAF {scores[key]['vmaf']:.1f}", file=sys.stderr)
    groups = {}
    for name, row in rows.items():
        s = scores[name + "@" + row[8]]
        groups.setdefault((row[1] + (" after a loss" if "-recover" in name else ""), f"{row[2]}x{row[3]}", row[4]), {}).setdefault(row[7], []).append(
            {"asked": int(row[5]), "rate": float(row[8]), "qp": float(row[9]), "ms": float(row[10]), **s})
    for (content, size, codec), splits in sorted(groups.items()):
        print(f"\n{content} {size} {codec}")
        for split, runs in sorted(splits.items()):
            runs.sort(key=lambda r: r["asked"])
            took = sorted(r["ms"] for r in runs)[len(runs) // 2]
            line = f"  split {split}: encode {took:.2f} ms |"
            for r in runs:
                line += f" {r['rate']:6.1f} Mbit/s {r['psnr_y']:5.2f} dB VMAF {r['vmaf']:5.1f} (worst {r['vmaf_min']:5.1f}) |"
            print(line)
        if baseline in splits:
            for split, runs in sorted(splits.items()):
                if split == baseline:
                    continue
                by_psnr = bd_rate([(r["psnr_y"], r["rate"]) for r in splits[baseline]], [(r["psnr_y"], r["rate"]) for r in runs])
                by_vmaf = bd_rate([(r["vmaf"], r["rate"]) for r in splits[baseline]], [(r["vmaf"], r["rate"]) for r in runs])
                say = lambda v: "no overlap" if v is None else f"{v:+.1f}%"
                print(f"  split {split} against split {baseline}: bits for the same PSNR-Y {say(by_psnr)}, for the same VMAF {say(by_vmaf)}")


main()
