#!/usr/bin/env python3 -I
"""Turns a raw accessibility dump (scripts/tools/axdump.swift) plus the window's 2x
screenshot into design/measurements/<name>.json: the layout numbers the Slint port needs
for the sidebar, the Liked Tracks header + list and the player bar.

    python3 -I design/tools/clean_ax.py likes-1200x800 [more names…]

Inputs: build/measurements/<name>.ax.json and build/measurements/<name>.srgb.png (the
capture converted to sRGB by design/tools/measure-all.sh). AX gives element frames;
what AX merges (a track row is one combined element, sidebar icons have no element) is
measured from pixels: a column is "ink" where it differs from the row's background.
All values are points in window coordinates, origin top-left. No dependencies.
"""
import json
import os
import struct
import sys
import zlib

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
RAW = os.path.join(ROOT, "build", "measurements")
OUT = os.path.join(ROOT, "design", "measurements")


# ---------------------------------------------------------------- PNG (8-bit RGB/RGBA)

def read_png(path):
    data = open(path, "rb").read()
    assert data[:8] == b"\x89PNG\r\n\x1a\n", path
    i, idat, w = 8, [], 0
    while i < len(data):
        (length,) = struct.unpack(">I", data[i:i + 4])
        kind = data[i + 4:i + 8]
        body = data[i + 8:i + 8 + length]
        if kind == b"IHDR":
            w, h, depth, ctype, _, _, interlace = struct.unpack(">IIBBBBB", body)
            assert depth == 8 and ctype in (2, 6) and interlace == 0, "unsupported PNG"
            bpp = 4 if ctype == 6 else 3
        elif kind == b"IDAT":
            idat.append(body)
        i += 12 + length
    raw = zlib.decompress(b"".join(idat))
    stride = w * bpp
    rows, prev = [], bytearray(stride)
    pos = 0
    for _ in range(h):
        f = raw[pos]; line = bytearray(raw[pos + 1:pos + 1 + stride]); pos += 1 + stride
        if f == 1:
            for x in range(bpp, stride): line[x] = (line[x] + line[x - bpp]) & 255
        elif f == 2:
            for x in range(stride): line[x] = (line[x] + prev[x]) & 255
        elif f == 3:
            for x in range(stride):
                a = line[x - bpp] if x >= bpp else 0
                line[x] = (line[x] + ((a + prev[x]) >> 1)) & 255
        elif f == 4:
            for x in range(stride):
                a = line[x - bpp] if x >= bpp else 0
                b = prev[x]; c = prev[x - bpp] if x >= bpp else 0
                p = a + b - c; pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[x] = (line[x] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append(bytes(line)); prev = line
    return Image(w, h, bpp, rows)


class Image:
    def __init__(self, w, h, bpp, rows):
        self.w, self.h, self.bpp, self.rows = w, h, bpp, rows
        self.scale = 2

    def px(self, x, y):
        """Pixel at device coordinates."""
        x = min(max(int(x), 0), self.w - 1); y = min(max(int(y), 0), self.h - 1)
        r = self.rows[y]; o = x * self.bpp
        return r[o], r[o + 1], r[o + 2]

    def at(self, xp, yp):
        """Pixel at a point coordinate (centre of the 2x2 block's first pixel)."""
        return self.px(xp * self.scale, yp * self.scale)

    def hex_at(self, xp, yp):
        return "#%02X%02X%02X" % self.at(xp, yp)


def diff(a, b):
    return max(abs(a[0] - b[0]), abs(a[1] - b[1]), abs(a[2] - b[2]))


def ink_columns(img, x0, x1, y0, y1, bg, thr=22):
    """Device columns in [x0, x1) (points) that have any pixel differing from bg."""
    s = img.scale
    cols = []
    for X in range(int(x0 * s), int(x1 * s)):
        hit = False
        for Y in range(int(y0 * s), int(y1 * s)):
            if diff(img.px(X, Y), bg) > thr:
                hit = True; break
        cols.append(hit)
    return cols


def segments(cols, x0, merge_gap_px=10, min_px=2, scale=2):
    """Runs of ink columns (gaps <= merge_gap_px merged), as point ranges."""
    segs, start, last = [], None, None
    for i, hit in enumerate(cols):
        if hit:
            if start is None: start = i
            elif i - last > merge_gap_px + 1:
                segs.append((start, last)); start = i
            last = i
    if start is not None: segs.append((start, last))
    out = []
    for a, b in segs:
        if b - a + 1 >= min_px:
            out.append({"x": round(x0 + a / scale, 1), "w": round((b - a + 1) / scale, 1)})
    return out


def ink_rows(img, x0, x1, y0, y1, bg, thr=22):
    """First and last point row with ink in a box (glyph/icon vertical extent)."""
    s = img.scale
    hits = []
    for Y in range(int(y0 * s), int(y1 * s)):
        for X in range(int(x0 * s), int(x1 * s)):
            if diff(img.px(X, Y), bg) > thr:
                hits.append(Y); break
    if not hits: return None
    return {"y": round(hits[0] / s, 1), "h": round((hits[-1] - hits[0] + 1) / s, 1)}


def ink_color(img, x0, y0, x1, y1, bg):
    """The pixel in a box that differs most from bg: a text run's solid colour."""
    best, col = -1, None
    for Y in range(int(y0 * img.scale), int(y1 * img.scale)):
        for X in range(int(x0 * img.scale), int(x1 * img.scale)):
            c = img.px(X, Y); d = diff(c, bg)
            if d > best: best, col = d, c
    return "#%02X%02X%02X" % col if col else None


# ---------------------------------------------------------------- AX helpers

def flatten(node, out, depth=0, parents=()):
    n = dict(node); n.pop("children", None); n["depth"] = depth; n["parents"] = parents
    out.append(n)
    for c in node.get("children", []):
        flatten(c, out, depth + 1, parents + (node.get("role", ""),))
    return out


def label(n):
    return n.get("title") or n.get("description") or n.get("value") or ""


def fr(n):
    f = n.get("frame")
    return {k: f[k] for k in ("x", "y", "w", "h")} if f else None


def find(nodes, role=None, text=None, pred=None):
    for n in nodes:
        if role and n.get("role") != role: continue
        if text is not None and not label(n).startswith(text): continue
        if pred and not pred(n): continue
        return n
    return None


def find_all(nodes, role=None, pred=None):
    return [n for n in nodes if (not role or n.get("role") == role) and (not pred or pred(n))]


# ---------------------------------------------------------------- measurement

def measure(name):
    ax = json.load(open(os.path.join(RAW, name + ".ax.json")))
    img = read_png(os.path.join(RAW, name + ".srgb.png"))
    win = ax["windows"][0]
    W, H = win["frame"]["w"], win["frame"]["h"]
    img.scale = img.w / W
    nodes = flatten(win, [])
    out = {"name": name, "window": {"w": W, "h": H, "scale": img.scale},
           "source": "AX tree (scripts/tools/axdump.swift) + pixel analysis of the sRGB capture"}

    toolbar = find(nodes, "AXToolbar")
    out["window"]["toolbarHeight"] = fr(toolbar)["h"] if toolbar else None
    out["window"]["trafficLights"] = {n.get("subrole"): fr(n) for n in nodes
                                      if n.get("subrole") in ("AXCloseButton", "AXMinimizeButton", "AXFullScreenButton")}
    tb_title = find(nodes, "AXStaticText", pred=lambda n: n.get("depth") == 1)
    if tb_title: out["window"]["toolbarTitle"] = {"text": label(tb_title), "frame": fr(tb_title)}
    hide = find(nodes, "AXButton", "Hide Sidebar")
    if hide: out["window"]["sidebarToggle"] = fr(hide)

    # ---- Sidebar
    splitter = find(nodes, "AXSplitter")
    sb_w = fr(splitter)["x"] if splitter else None
    outline = find(nodes, "AXOutline", pred=lambda n: label(n) == "Sidebar")
    search = find(nodes, "AXTextField", pred=lambda n: n.get("subrole") == "AXSearchField")
    sidebar = {"width": sb_w, "splitterX": sb_w, "listFrame": fr(outline) if outline else None,
               "searchField": fr(search) if search else None}
    sb_bg = img.at(sb_w - 30, 95) if sb_w else (0, 0, 0)
    rows = []
    row_nodes = find_all(nodes, "AXRow", pred=lambda n: n.get("subrole") == "AXOutlineRow" and fr(n)["w"] <= (sb_w or 0) + 1)
    # Each sidebar row: the AXRow, its cell and its text/heading children follow it in order.
    idx = {id(n): i for i, n in enumerate(nodes)}
    for r in row_nodes:
        i = idx[id(r)]
        kids = [n for n in nodes[i + 1:i + 6] if n["depth"] > r["depth"]]
        cell = next((k for k in kids if k.get("role") == "AXCell"), None)
        text = next((k for k in kids if k.get("role") in ("AXStaticText", "AXHeading")), None)
        f = fr(r)
        if f["y"] + f["h"] > H - 72: continue
        entry = {"kind": "header" if text and text.get("role") == "AXHeading" else "item",
                 "label": label(text) if text else "", "row": f, "cell": fr(cell) if cell else None,
                 "textElement": fr(text) if text else None}
        if entry["kind"] == "item" and f["y"] + f["h"] < H - 140:
            cy0, cy1 = f["y"] + 3, f["y"] + f["h"] - 3
            # Row background: the selection pill's fill (it spans x 10…226) or the sidebar.
            bg = img.at(sb_w - 16, f["y"] + 8)
            segs = segments(ink_columns(img, 12, sb_w - 8, cy0, cy1, bg), 12, merge_gap_px=10)
            entry["inkSegments"] = segs
            if segs:
                icon = segs[0]
                entry["icon"] = dict(icon, **(ink_rows(img, icon["x"], icon["x"] + icon["w"], cy0, cy1, bg) or {}))
            if len(segs) > 1:
                t = segs[1]
                entry["text"] = dict(t, **(ink_rows(img, t["x"], t["x"] + t["w"], cy0, cy1, bg) or {}))
            if len(segs) > 2:
                b = segs[-1]
                entry["badge"] = dict(b, **(ink_rows(img, b["x"], b["x"] + b["w"], cy0, cy1, bg) or {}))
            if diff(bg, sb_bg) > 6:
                entry["selected"] = True
                entry["selectionColor"] = "#%02X%02X%02X" % bg
                # Selection pill extent: scan the row's middle line for the bg colour.
                y = f["y"] + f["h"] / 2
                xs = [X for X in range(0, int(sb_w * img.scale)) if diff(img.px(X, y * img.scale), bg) < 4]
                ys = [Y for Y in range(int(f["y"] * img.scale) - 8, int((f["y"] + f["h"]) * img.scale) + 8)
                      if diff(img.px((sb_w - 16) * img.scale, Y), bg) < 4]
                if xs and ys:
                    entry["selectionRect"] = {"x": xs[0] / img.scale, "w": (xs[-1] - xs[0] + 1) / img.scale,
                                              "y": ys[0] / img.scale, "h": (ys[-1] - ys[0] + 1) / img.scale}
        rows.append(entry)
    sidebar["rows"] = rows
    items = [r for r in rows if r["kind"] == "item"]
    heads = [r for r in rows if r["kind"] == "header"]
    if items:
        sidebar["itemRowHeight"] = items[0]["row"]["h"]
        sidebar["cellInsetX"] = items[0]["cell"]["x"] if items[0]["cell"] else None
        sidebar["cellWidth"] = items[0]["cell"]["w"] if items[0]["cell"] else None
        icons = [r["icon"] for r in items if "icon" in r and r["label"] not in ("Your Profile",)]
        texts = [r["text"] for r in items if "text" in r]
        if icons:
            sidebar["iconLeftX"] = min(i["x"] for i in icons)
            sidebar["iconMaxW"] = max(i["w"] for i in icons)
            sidebar["iconMaxH"] = max(i.get("h", 0) for i in icons)
        if texts:
            sidebar["textX"] = round(sum(t["x"] for t in texts) / len(texts), 1)
            sidebar["textGlyphHeight_capToBaseline"] = max(t.get("h", 0) for t in texts)
    if heads:
        sidebar["sectionHeaderRowHeight"] = heads[0]["row"]["h"]
        sidebar["sectionHeaderTextX"] = heads[0]["textElement"]["x"]
        gaps = []
        for a, b in zip(rows, rows[1:]):
            g = b["row"]["y"] - (a["row"]["y"] + a["row"]["h"])
            if g > 0.5: gaps.append(g)
        sidebar["sectionGap"] = max(gaps) if gaps else 0
    acct = find(nodes, "AXButton", pred=lambda n: "@" in label(n))
    if acct:
        sidebar["accountFooterButton"] = fr(acct)
        # Card extent: material differs from the sidebar background below/around it.
        f = fr(acct)
        x = f["x"] + f["w"] - 4
        ys = [Y / img.scale for Y in range(int((f["y"] - 20) * img.scale), int((f["y"] + f["h"] + 20) * img.scale))
              if diff(img.px(x * img.scale, Y), sb_bg) > 3]
        sidebar["accountFooterCardApproxY"] = {"top": ys[0], "bottom": ys[-1]} if ys else None
    out["sidebar"] = sidebar

    # ---- Page header (first row of the content outline)
    content = find(nodes, "AXOutline", pred=lambda n: label(n) != "Sidebar")
    cf = fr(content)
    page = {"contentFrame": cf}
    title = find(nodes, "AXStaticText", "Liked Tracks", pred=lambda n: n["depth"] > 3 and fr(n)["x"] > cf["x"])
    sub = find(nodes, "AXStaticText", pred=lambda n: "tracks" in label(n) and n["depth"] > 3)
    content_bg = img.at(cf["x"] + cf["w"] - 30, cf["y"] + 10)
    if title:
        t = fr(title)
        page["title"] = {"text": label(title), "frame": t, "xFromContent": t["x"] - cf["x"],
                         "glyphs": ink_rows(img, t["x"], t["x"] + t["w"], t["y"], t["y"] + t["h"], content_bg)}
    if sub:
        s = fr(sub)
        page["subtitle"] = {"text": label(sub), "frame": s,
                            "glyphs": ink_rows(img, s["x"], s["x"] + s["w"], s["y"], s["y"] + s["h"], content_bg)}
    buttons = {}
    for key, t in (("sync", "Refresh"), ("download", "Arrow Down Circle"), ("play", "Play"), ("shuffle", "Shuffle")):
        b = find(nodes, "AXButton", t, pred=lambda n: n["depth"] > 3 and fr(n)["y"] < cf["y"] + 140)
        if b: buttons[key] = fr(b)
    page["headerButtons"] = buttons
    if len(buttons) >= 2:
        xs = sorted(buttons.values(), key=lambda f: f["x"])
        page["headerButtonGaps"] = [round(b["x"] - (a["x"] + a["w"]), 1) for a, b in zip(xs, xs[1:])]
        page["headerButtonsRightInset"] = round(cf["x"] + cf["w"] - (xs[-1]["x"] + xs[-1]["w"]), 1)
    sh = buttons.get("shuffle")
    if sh:
        page["shuffleFill"] = img.hex_at(sh["x"] + 8, sh["y"] + sh["h"] / 2)
    pl = buttons.get("play")
    if pl:
        page["glassButtonFill"] = img.hex_at(pl["x"] + 8, pl["y"] + pl["h"] / 2)
    filt = find(nodes, "AXTextField", pred=lambda n: n.get("subrole") != "AXSearchField" and n["depth"] > 3)
    fimg = find(nodes, "AXImage", "Filter")
    if filt:
        # Field background box: scan the field's centre line for its fill.
        f = fr(filt); y = f["y"] + f["h"] / 2
        fill = img.at(f["x"] + 30, y)
        xs = [X for X in range(int(cf["x"] * img.scale), int((cf["x"] + cf["w"]) * img.scale)) if diff(img.px(X, y * img.scale), fill) < 3]
        ys = [Y for Y in range(int((f["y"] - 15) * img.scale), int((f["y"] + f["h"] + 15) * img.scale)) if diff(img.px((f["x"] + 30) * img.scale, Y), fill) < 3]
        page["filterField"] = {"textFrame": f, "iconFrame": fr(fimg) if fimg else None,
                               "box": {"x": xs[0] / img.scale, "w": (xs[-1] - xs[0] + 1) / img.scale,
                                       "y": ys[0] / img.scale, "h": (ys[-1] - ys[0] + 1) / img.scale} if xs and ys else None,
                               "fill": "#%02X%02X%02X" % fill}
    sort_l = find(nodes, "AXStaticText", "Sort")
    sort_p = find(nodes, "AXPopUpButton")
    page["sortLabel"] = fr(sort_l) if sort_l else None
    page["sortPopUp"] = fr(sort_p) if sort_p else None
    rows_c = find_all(nodes, "AXRow", pred=lambda n: fr(n)["x"] >= cf["x"] - 1)
    if rows_c: page["headerRow"] = fr(rows_c[0])
    sel = find(nodes, "AXButton", "Select", pred=lambda n: label(n) == "Select")
    sel_t = find(nodes, "AXStaticText", "Select all")
    if len(rows_c) > 1:
        page["selectAllRow"] = {"row": fr(rows_c[1]), "checkbox": fr(sel) if sel else None, "label": fr(sel_t) if sel_t else None}
    out["page"] = page

    # ---- Track rows
    track_rows = []
    for r in rows_c[2:]:
        i = idx[id(r)]
        btn = next((n for n in nodes[i + 1:i + 4] if n.get("role") == "AXButton"), None)
        f = fr(r)
        if not btn or f["y"] + f["h"] > H - 72: continue
        track_rows.append((r, btn))
    lst = {"rowHeight": fr(track_rows[0][0])["h"] if track_rows else None,
           "rowCount_visible": len(track_rows)}
    if track_rows:
        r0, b0 = track_rows[0]
        rf, bf = fr(r0), fr(b0)
        lst["firstRowY"] = rf["y"]
        lst["rowContentFrame"] = bf
        lst["rowContentInsetLeft"] = round(bf["x"] - cf["x"], 1)
        lst["rowContentInsetRight"] = round(cf["x"] + cf["w"] - (bf["x"] + bf["w"]), 1)
        # Columns: union of ink across visible rows (first row has the verified badge,
        # others show the download glyph), measured on the first non-current row.
        cols_rows = []
        for r, b in track_rows[:6]:
            f = fr(r)
            bg = img.at(f["x"] + f["w"] - 4, f["y"] + 2)
            segs = segments(ink_columns(img, f["x"], f["x"] + f["w"] - 1, f["y"] + 3, f["y"] + f["h"] - 3, bg), f["x"], merge_gap_px=14)
            detail = []
            for s in segs:
                v = ink_rows(img, s["x"], s["x"] + s["w"], f["y"] + 1, f["y"] + f["h"] - 1, bg)
                d = dict(s); d.update({"y": v["y"] - f["y"], "h": v["h"]} if v else {})
                detail.append(d)
            cols_rows.append({"label": label(b)[:60], "rowY": f["y"], "segments": detail})
        lst["inkByRow"] = cols_rows
        # Named columns from row index 2 (not current, no badge): checkbox, number,
        # artwork, title/artist block, [download glyph], plays, heart, duration.
        ref = cols_rows[2]["segments"] if len(cols_rows) > 2 else cols_rows[0]["segments"]
        named = {}
        if len(ref) >= 5:
            named["checkbox"], named["number"], named["artwork"] = ref[0], ref[1], ref[2]
            named["duration"], named["heart"] = ref[-1], ref[-2]
            rest = ref[3:-2]
            # Plays ("▶ 148.3K", 64pt wide, right-aligned before the heart) is hidden in
            # compact rows (list < 720pt); its icon is a separate ink run just left of it.
            if len(rest) >= 2 and named["heart"]["x"] - rest[-1]["x"] < 90:
                named["plays"] = rest.pop()
                if len(rest) >= 2 and named["plays"]["x"] - (rest[-1]["x"] + rest[-1]["w"]) < 12:
                    named["playsIcon"] = rest.pop()
            if rest:
                named["titleBlock"] = {"x": rest[0]["x"], "w": round(rest[-1]["x"] + rest[-1]["w"] - rest[0]["x"], 1)}
                if len(rest) > 1: named["downloadedGlyph"] = rest[-1]
        lst["columns"] = named
        art = named.get("artwork")
        if art:
            # Title and artist lines: ink rows to the right of the artwork.
            f = fr(track_rows[2][0]) if len(track_rows) > 2 else rf
            bg = img.at(f["x"] + f["w"] - 4, f["y"] + 2)
            tx = art["x"] + art["w"] + 4
            line_ys = []
            prev = False
            for Y in range(int(f["y"] * img.scale), int((f["y"] + f["h"]) * img.scale)):
                hit = any(diff(img.px(X, Y), bg) > 40 for X in range(int(tx * img.scale), int((tx + 60) * img.scale)))
                if hit and not prev: line_ys.append([Y, Y])
                if hit: line_ys[-1][1] = Y
                prev = hit
            lst["textLinesInk"] = [{"y": round(a / img.scale - f["y"], 1), "h": round((b - a + 1) / img.scale, 1)} for a, b in line_ys]
        lst["colors"] = {
            "rowBackground": img.hex_at(rf["x"] + rf["w"] - 4, rf["y"] + 2),
        }
    out["list"] = lst

    # ---- Player bar
    bar = {"height": None}
    # Divider: scan up from the bottom at x = content centre for the line above the bar.
    xs_mid = W * 0.5 + 60
    bar_bg = img.at(xs_mid, H - 4)
    top = None
    for Y in range(int((H - 1) * img.scale), int((H - 120) * img.scale), -1):
        if diff(img.px(xs_mid * img.scale, Y), bar_bg) > 6:
            top = Y; break
    if top is not None:
        bar["dividerY"] = round(top / img.scale, 1)
        bar["height"] = round(H - (top + 1) / img.scale, 1)
        bar["dividerColor"] = "#%02X%02X%02X" % img.px(xs_mid * img.scale, top)
    bar["frame"] = {"x": 0, "y": H - 72, "w": W, "h": 72}
    bar["background"] = "#%02X%02X%02X" % bar_bg
    pb = {}
    play_nodes = [n for n in nodes if n["depth"] == 2 and n.get("frame") and fr(n)["y"] > H - 80]
    names = ["artworkButton", "title", "artist", "heart", "shuffle", "previous", "playPause", "next", "repeat",
             "queue", "equalizer", "nowPlaying", "airplay", "mute", "volume", "elapsed", "waveform", "duration"]
    order = [n for n in play_nodes]
    for n in order:
        l = label(n); f = fr(n)
        key = None
        if n.get("role") == "AXButton" and l == "": key = "artworkButton"
        elif l in ("Unlike", "Like"): key = "heart"
        elif l.startswith("Shuffle"): key = "shuffle"
        elif l == "Back": key = "previous"
        elif l in ("Play", "Pause"): key = "playPause"
        elif l == "Forward": key = "next"
        elif l.startswith("Repeat"): key = "repeat"
        elif l == "List": key = "queue"
        elif l == "Three Vertical Sliders": key = "equalizer"
        elif l == "Enter Full Screen": key = "nowPlaying"
        elif "external playback" in l: key = "airplay"
        elif l in ("Mute", "Unmute") or l.startswith("Speaker"): key = "mute"
        elif n.get("role") == "AXSlider": key = "volume"
        elif l == "Playback position": key = "waveform"
        elif n.get("role") == "AXStaticText" and ":" in l:
            key = "elapsed" if "elapsed" not in pb else "duration"
        elif n.get("role") == "AXButton" and "title" not in pb: key = "title"
        elif n.get("role") == "AXButton": key = "artist"
        if key and key not in pb: pb[key] = f
    bar["elements"] = pb
    if "artworkButton" in pb:
        a = pb["artworkButton"]
        bar["artworkInk"] = segments(ink_columns(img, 0, a["x"] + a["w"] + 4, a["y"] + 10, a["y"] + a["h"] - 10, bar_bg), 0)[:1]
        v = ink_rows(img, a["x"] + 10, a["x"] + 30, a["y"] - 4, a["y"] + a["h"] + 4, bar_bg)
        if v: bar["artworkInk"][0].update(v) if bar["artworkInk"] else None
    pp = pb.get("playPause")
    if pp: bar["playPauseFill"] = img.hex_at(pp["x"] + 6, pp["y"] + pp["h"] / 2)
    sh = pb.get("shuffle")
    if sh:
        # The "on" dot under shuffle (4x4 at the button's bottom).
        bar["shuffleOnDot"] = ink_rows(img, sh["x"] + sh["w"] / 2 - 2, sh["x"] + sh["w"] / 2 + 2, sh["y"] + 29, sh["y"] + sh["h"] + 4, bar_bg)
    if "waveform" in pb:
        w = pb["waveform"]
        bar["waveformInk"] = ink_rows(img, w["x"], w["x"] + w["w"], w["y"] - 2, w["y"] + w["h"] + 2, bar_bg, thr=10)
    out["playerBar"] = bar

    # Colours as composited on screen (sRGB). Materials (sidebar, toolbar, player bar's
    # .bar, glass) depend on the wallpaper and window state; the capture is of an
    # inactive window (a background test instance), so selection and prominent tints
    # show their inactive look.
    sel_row = next((r for r in out["sidebar"]["rows"] if r.get("selected")), None)
    out["observedColors"] = {
        "windowState": "inactive (background test instance)",
        "sidebarBackground": img.hex_at(sb_w - 5, 300) if sb_w else None,
        "toolbarBackground": img.hex_at(cf["x"] + cf["w"] / 2, 20),
        "contentBackground": img.hex_at(cf["x"] + cf["w"] - 30, cf["y"] + 10),
        "sidebarSelection": sel_row.get("selectionColor") if sel_row else None,
        "filterFieldFill": page.get("filterField", {}).get("fill"),
        "glassButtonFill": page.get("glassButtonFill"),
        "glassProminentButtonFill": page.get("shuffleFill"),
        "playerBarBackground": bar.get("background"),
        "playerBarDivider": bar.get("dividerColor"),
        "playButtonFill": bar.get("playPauseFill"),
    }
    # Text colours (strongest ink pixel of a run). Sidebar text sits on vibrancy, so it
    # doesn't equal labelColor over the sidebar colour.
    sbg = img.at(sb_w - 5, 300)
    tc = {}
    item = next((r for r in out["sidebar"]["rows"] if r["kind"] == "item" and not r.get("selected") and "text" in r), None)
    if item:
        t = item["text"]; tc["sidebarItem"] = ink_color(img, t["x"], t["y"], t["x"] + t["w"], t["y"] + t["h"], sbg)
    if sel_row and "text" in sel_row:
        t = sel_row["text"]; sb = img.at(sb_w - 16, sel_row["row"]["y"] + 8)
        tc["sidebarItemSelected"] = ink_color(img, t["x"], t["y"], t["x"] + t["w"], t["y"] + t["h"], sb)
        if "badge" in sel_row:
            b = sel_row["badge"]; tc["sidebarBadge"] = ink_color(img, b["x"], b["y"], b["x"] + b["w"], b["y"] + b["h"], sb)
    head = next((r for r in out["sidebar"]["rows"] if r["kind"] == "header"), None)
    if head:
        t = head["textElement"]; tc["sidebarSectionHeader"] = ink_color(img, t["x"], t["y"], t["x"] + t["w"], t["y"] + t["h"], sbg)
    tbg = img.at(cf["x"] + cf["w"] / 2, 20)
    tc["toolbarTitle"] = ink_color(img, cf["x"] + 16, 14, cf["x"] + 60, 38, tbg)
    if title:
        t = fr(title); tc["pageTitle"] = ink_color(img, t["x"], t["y"], t["x"] + 60, t["y"] + t["h"], content_bg)
    if sub:
        s_ = fr(sub); tc["pageSubtitle"] = ink_color(img, s_["x"], s_["y"], s_["x"] + 60, s_["y"] + s_["h"], content_bg)
    cols = out["list"].get("columns", {})
    if len(track_rows) > 2:
        ry = fr(track_rows[2][0])["y"]; rbg = img.at(fr(track_rows[2][0])["x"] + fr(track_rows[2][0])["w"] - 4, ry + 2)
        for key, col in (("rowNumber", "number"), ("rowPlays", "plays"), ("rowDuration", "duration"), ("rowHeart", "heart")):
            c = cols.get(col)
            if c: tc[key] = ink_color(img, c["x"], ry + c["y"], c["x"] + c["w"], ry + c["y"] + c["h"], rbg)
        tb = cols.get("titleBlock")
        if tb:
            lines = out["list"].get("textLinesInk", [])
            if len(lines) >= 2:
                tc["rowTitle"] = ink_color(img, tb["x"], ry + lines[0]["y"], tb["x"] + 40, ry + lines[0]["y"] + lines[0]["h"], rbg)
                tc["rowArtist"] = ink_color(img, tb["x"], ry + lines[1]["y"], tb["x"] + 40, ry + lines[1]["y"] + lines[1]["h"], rbg)
    out["observedTextColors"] = tc
    return out


def main(names):
    for name in names:
        m = measure(name)
        path = os.path.join(OUT, name + ".json")
        with open(path, "w") as f:
            json.dump(m, f, indent=1, sort_keys=False)
            f.write("\n")
        print(os.path.relpath(path, ROOT))


if __name__ == "__main__":
    main(sys.argv[1:] or ["likes-1200x800"])
