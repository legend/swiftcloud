#!/usr/bin/env python3 -I
"""Rows / probe spec / report for desktop/tools/calibrate.sh. No dependencies."""
import json
import os
import sys

SAMPLES = [
    "Minute (feat. Playboi Carti & Offset) Search or paste a link",
    "3,732 tracks · Synced 1 hr. ago · The quick brown fox jumps",
]
# (size, css weight) pairs the UI uses.
STYLES = [(9, 400), (10, 400), (10, 600), (11, 400), (11, 600), (12, 400), (12, 600), (13, 400),
          (13, 600), (14, 400), (15, 400), (15, 600), (17, 700), (20, 400), (22, 700), (26, 700),
          (30, 700), (34, 700)]
PITCH = 30
TOP = 40


NAMES = {300: "light", 400: "regular", 500: "medium", 600: "semibold", 700: "bold"}


def rows(ship=False):
    """Rows for both renderers. With ship, the Slint side gets the Inter size / weight /
    tracking from tokens.json (fonts.ship.adjust) for the SF size / weight in the row;
    CoreText always draws SF at the row's size / weight."""
    adjust = {}
    if ship:
        root = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
        adjust = json.load(open(os.path.join(root, "design", "tokens.json")))["fonts"]["ship"]["adjust"]
    out = []
    for size, weight in STYLES:
        for t in SAMPLES:
            r = {"text": t, "size": size, "weight": weight, "slint_size": size, "slint_weight": weight, "slint_tracking": 0}
            a = adjust.get(f"{size}-{NAMES[weight]}")
            if a:
                r.update(slint_size=a["size"], slint_weight=a["weight"], slint_tracking=a["letterSpacing"])
            out.append(r)
    return out


def spec(rs):
    probes = [{"name": str(i), "rect": {"x": 10, "y": TOP + i * PITCH + 1, "w": 880, "h": PITCH - 2}} for i in range(len(rs))]
    return {"scale": 2.0, "regions": [], "probes": probes}


def report(rs, rep):
    by = {}
    for p in rep["probes"]:
        i = int(p["name"])
        if "dw" not in p:
            continue
        r = rs[i]
        n = len(r["text"]) - 1
        by.setdefault((r["size"], r["weight"]), []).append((-p["dw"] / n, p["dx"], p["dy"], p["ref"]["y"] - (TOP + i * PITCH)))
    print("size weight  tracking(pt/glyph)  dx    dy   ink-top-in-row(ref)")
    for k in sorted(by):
        v = by[k]
        t = sum(x[0] for x in v) / len(v)
        print(f"{k[0]:4} {k[1]:5}   {t:+.3f}  (min {min(x[0] for x in v):+.3f} max {max(x[0] for x in v):+.3f})  {sum(x[1] for x in v)/len(v):+.2f} {sum(x[2] for x in v)/len(v):+.2f}  {v[0][3]:.1f}")
    # Per size (weights averaged): the table for Look.sf-tracking.
    sizes = {}
    for (size, _), v in by.items():
        sizes.setdefault(size, []).extend(x[0] for x in v)
    print("table: " + ", ".join(f"[{s}, {sum(v)/len(v):.3f}]" for s, v in sorted(sizes.items())))


if __name__ == "__main__":
    if sys.argv[1] == "rows":
        print(json.dumps(rows(len(sys.argv) > 2 and sys.argv[2] == "--ship"), ensure_ascii=False))
    elif sys.argv[1] == "spec":
        print(json.dumps(spec(json.load(open(sys.argv[2])))))
    else:
        report(json.load(open(sys.argv[2])), json.load(open(sys.argv[3])))
