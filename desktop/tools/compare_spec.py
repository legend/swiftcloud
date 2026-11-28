#!/usr/bin/env python3 -I
"""Comparison spec for desktop/tools/compare.sh, built from a design/measurements JSON.

    python3 -I desktop/tools/compare_spec.py spec  <measurement.json>  > spec.json
    python3 -I desktop/tools/compare_spec.py report <report.json> [--md]

`spec` lists the regions (sidebar / toolbar / header / list / player bar) and the ink
probes: boxes around measured elements in which both captures' ink bounding boxes are
compared. `report` prints the per-region numbers and every probe that is off by more
than 1.5 pt. No dependencies.
"""
import json
import sys


def grow(f, dx=3, dy=3):
    return {"x": f["x"] - dx, "y": f["y"] - dy, "w": f["w"] + 2 * dx, "h": f["h"] + 2 * dy}


def box(x, y, w, h):
    return {"x": x, "y": y, "w": w, "h": h}


def spec(m):
    W, H = m["window"]["w"], m["window"]["h"]
    sb = m["sidebar"]["width"]
    pb_y = H - 72
    regions = [
        {"name": "toolbar", "rect": box(sb, 0, W - sb, 52)},
        {"name": "sidebar", "rect": box(0, 52, sb, pb_y - 52)},
        {"name": "header", "rect": box(sb, 52, W - sb, 186)},
        {"name": "list", "rect": box(sb, 238, W - sb, pb_y - 238)},
        {"name": "playerBar", "rect": box(0, pb_y, W, 72)},
        {"name": "window", "rect": box(0, 0, W, H)},
    ]
    probes = [
        {"name": "toolbar.title", "rect": box(sb + 4, 8, 260, 36)},
        {"name": "sidebar.searchField", "rect": grow(m["sidebar"]["searchField"], 2, 2), "threshold": 6},
        {"name": "sidebar.searchText", "rect": box(34, 63, 180, 24)},
    ]
    for r in m["sidebar"]["rows"]:
        row = r["row"]
        if row["y"] + row["h"] > pb_y - 60:  # under the account card
            continue
        if r["kind"] == "header":
            probes.append({"name": f"sidebar.header.{r['label']}", "rect": box(8, row["y"], 140, row["h"])})
            continue
        y, h = row["y"] + 1, row["h"] - 2
        probes.append({"name": f"sidebar.icon.{r['label']}", "rect": box(12, y, 34, h), "threshold": 12})
        probes.append({"name": f"sidebar.text.{r['label']}", "rect": box(45, y, 135, h)})
        if r.get("badge"):
            probes.append({"name": f"sidebar.badge.{r['label']}", "rect": box(180, y, 44, h)})
        if r.get("selected"):
            probes.append({"name": "sidebar.selection", "rect": box(4, row["y"] - 2, sb - 6, row["h"] + 4), "threshold": 4})
    card = m["sidebar"]["accountFooterButton"]
    probes.append({"name": "sidebar.account.text", "rect": box(card["x"] + 34, card["y"] - 2, 80, card["h"] + 4)})
    p = m["page"]
    probes += [
        {"name": "page.title", "rect": box(sb + 30, 70, 260, 44)},
        {"name": "page.subtitle", "rect": box(sb + 30, 113, 260, 20)},
        {"name": "filter.field", "rect": grow(p["filterField"]["box"], 3, 3), "threshold": 6},
        {"name": "filter.placeholder", "rect": box(p["filterField"]["textFrame"]["x"] - 2, 158, 260, 20)},
        {"name": "filter.icon", "rect": box(278, 158, 22, 20)},
        {"name": "sort.label", "rect": grow(p["sortLabel"], 3, 3)},
        {"name": "sort.popup", "rect": grow(p["sortPopUp"], 3, 3), "threshold": 6},
        {"name": "selectAll.box", "rect": grow(p["selectAllRow"]["checkbox"], 4, 4)},
        {"name": "selectAll.label", "rect": box(294, 198, 200, 32)},
    ]
    for k, f in p["headerButtons"].items():
        probes.append({"name": f"header.button.{k}", "rect": grow(f, 3, 3), "threshold": 6})
        probes.append({"name": f"header.button.{k}.content", "rect": box(f["x"] + 3, f["y"] + 4, f["w"] - 6, f["h"] - 8), "threshold": 30})
    cols = m["list"]["columns"]
    for i in range(3):
        y = m["list"]["firstRowY"] + 48 * i
        probes += [
            {"name": f"row{i+1}.checkbox", "rect": box(268, y + 8, 28, 32)},
            {"name": f"row{i+1}.number", "rect": box(300, y + 8, 52, 32)},
            {"name": f"row{i+1}.artwork", "rect": box(352, y + 2, 50, 44), "threshold": 12},
            {"name": f"row{i+1}.title", "rect": box(404, y + 6, 500 if W > 1000 else 300, 18)},
            {"name": f"row{i+1}.artist", "rect": box(404, y + 25, 200, 18)},
            {"name": f"row{i+1}.heart", "rect": grow({"x": cols["heart"]["x"], "y": y + cols["heart"]["y"], "w": cols["heart"]["w"], "h": cols["heart"]["h"]}, 5, 5)},
            {"name": f"row{i+1}.duration", "rect": grow({"x": cols["duration"]["x"], "y": y + cols["duration"]["y"], "w": cols["duration"]["w"], "h": cols["duration"]["h"]}, 8, 5)},
        ]
        if "plays" in cols:
            probes.append({"name": f"row{i+1}.plays", "rect": box(cols["playsIcon"]["x"] - 8, y + 12, cols["plays"]["x"] + cols["plays"]["w"] - cols["playsIcon"]["x"] + 12, 24)})
    e = m["playerBar"]["elements"]
    probes.append({"name": "player.divider", "rect": box(300, pb_y - 3, 200, 6), "threshold": 6})
    for k in ["artworkButton", "heart", "shuffle", "previous", "playPause", "next", "repeat", "queue",
              "equalizer", "nowPlaying", "airplay", "mute", "volume", "waveform"]:
        if k in e:
            probes.append({"name": f"player.{k}", "rect": grow(e[k], 3, 3), "threshold": 12 if k != "volume" else 8})
    probes += [
        {"name": "player.title", "rect": box(e["title"]["x"] - 3, e["title"]["y"], 190, e["title"]["h"])},
        {"name": "player.artist", "rect": box(e["artist"]["x"] - 3, e["artist"]["y"], 120, e["artist"]["h"])},
        {"name": "player.elapsed", "rect": grow(e["elapsed"], 6, 2)},
        {"name": "player.duration", "rect": grow(e["duration"], 6, 2)},
    ]
    return {"scale": 2.0, "regions": regions, "probes": probes}


def report(path, md=False):
    r = json.load(open(path))
    lines = []
    lines.append("region        mean  >40%   shift(pt)  mean@shift")
    for g in r["regions"]:
        lines.append(f"{g['name']:<12} {g['mean']:5.2f} {g['over40']:5.1f}   {g['bestShiftPt'][0]:+.1f},{g['bestShiftPt'][1]:+.1f}   {g['meanAtBestShift']:5.2f}")
    off, ok, missing = [], 0, []
    for p in r["probes"]:
        if "dx" not in p:
            missing.append(p["name"])
            continue
        worst = max(abs(p["dx"]), abs(p["dy"]), abs(p["dw"]), abs(p["dh"]))
        if worst > 1.5:
            off.append((worst, p))
        else:
            ok += 1
    lines.append(f"probes within 1.5 pt: {ok}/{ok + len(off)}" + (f"  (no ink in one image: {', '.join(missing)})" if missing else ""))
    for worst, p in sorted(off, key=lambda t: -t[0]):
        lines.append(f"  {p['name']:<32} dx {p['dx']:+5.1f} dy {p['dy']:+5.1f} dw {p['dw']:+5.1f} dh {p['dh']:+5.1f}")
    print("\n".join(lines))


if __name__ == "__main__":
    if sys.argv[1] == "spec":
        print(json.dumps(spec(json.load(open(sys.argv[2]))), indent=1))
    else:
        report(sys.argv[2])
