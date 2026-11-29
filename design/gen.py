#!/usr/bin/env python3 -I
"""design/tokens.json → design/generated/theme.slint + design/generated/Tokens.swift.

    python3 -I design/gen.py                      # regenerate both files
    python3 -I design/gen.py --check              # Theme.swift + component constants still match
                                                  # tokens.json, generated files are current,
                                                  # icons.json covers every SF Symbol in the app
    python3 -I design/gen.py --refresh-system build/tools/system.json   # merge resolver output
    python3 -I design/gen.py --refresh-inter  build/tools/inter.json    # merge Inter adjustments
    python3 -I design/gen.py --refresh-observed   # colours sampled in design/measurements/*.json

Refresh options rewrite the "refreshed" sections of tokens.json, then regenerate.
No dependencies beyond the standard library. Never edits anything under NativeCloud/.
"""
import ast
import json
import os
import re
import subprocess
import sys

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
TOKENS = os.path.join(ROOT, "design", "tokens.json")
GEN = os.path.join(ROOT, "design", "generated")
SLINT_OUT = os.path.join(GEN, "theme.slint")
SWIFT_OUT = os.path.join(GEN, "Tokens.swift")
# The SwiftUI reference: the classic app in its own repo (SWIFTCLOUD_CLASSIC, default ../NativeCloud).
CLASSIC = os.environ.get("SWIFTCLOUD_CLASSIC") or os.path.normpath(os.path.join(ROOT, "..", "NativeCloud"))
THEME_SWIFT = os.path.join(CLASSIC, "NativeCloud", "Design", "Theme.swift")

# Semantic system colours carried into `color` (the rest stay in colorSystem).
SEMANTIC = ["label", "secondaryLabel", "tertiaryLabel", "quaternaryLabel", "separator", "grid",
            "windowBackground", "controlBackground", "underPageBackground", "textBackground",
            "placeholderText", "selectedContentBackground", "unemphasizedSelectedContentBackground",
            "controlAccent", "keyboardFocusIndicator", "link", "systemRed", "systemOrange", "systemGreen",
            "systemBlue", "systemGray", "alternatingRowOdd"]
OBSERVED_CAPTURES = {"light": "likes-1200x800", "dark": "likes-dark-1200x800"}

CSS_WEIGHT = {"ultraLight": 100, "thin": 200, "light": 300, "regular": 400, "medium": 500,
              "semibold": 600, "bold": 700, "heavy": 800, "black": 900}


# ---------------------------------------------------------------- helpers

def load():
    return json.load(open(TOKENS))


def save(t):
    with open(TOKENS, "w") as f:
        json.dump(t, f, indent=1, ensure_ascii=False)
        f.write("\n")


def parse_hex(h):
    h = h.lstrip("#")
    r, g, b = int(h[0:2], 16), int(h[2:4], 16), int(h[4:6], 16)
    a = int(h[6:8], 16) if len(h) == 8 else 255
    return [r, g, b, a]


def to_hex(c):
    r, g, b, a = (max(0, min(255, int(round(v)))) for v in c)
    return "#%02X%02X%02X" % (r, g, b) if a == 255 else "#%02X%02X%02X%02X" % (r, g, b, a)


def with_opacity(h, o):
    c = parse_hex(h)
    c[3] = c[3] * o
    return to_hex(c)


def kebab(s):
    return re.sub(r"(?<=[a-z0-9])([A-Z])", r"-\1", s).replace("_", "-").lower()


def num(v):
    """Compact number literal: 4 → '4', 12.59 → '12.59'."""
    if isinstance(v, bool):
        raise TypeError(v)
    f = float(v)
    return str(int(f)) if f == int(f) else ("%.4f" % f).rstrip("0").rstrip(".")


def get(t, path):
    cur = t
    for p in path.split("."):
        cur = cur[p]
    return cur


# ---------------------------------------------------------------- refresh

def refresh_system(t, path):
    s = json.load(open(path))
    t["colorSystem"] = {mode: {k: v["hex"] for k, v in sorted(cols.items())} for mode, cols in s["colors"].items()}
    t["type"]["textStyles"] = {k: {"size": v["size"], "weight": v["weight"], "cssWeight": v["cssWeight"],
                                   "lineHeight": v["swiftUILineHeight"], "linePitch": v["swiftUILinePitch"],
                                   "ascender": v["ascender"], "descender": v["descender"], "capHeight": v["capHeight"],
                                   "xHeight": v["xHeight"]}
                               for k, v in sorted(s["textStyles"].items())}
    t["type"]["explicitSizes"] = {k: {"size": v["size"], "weight": v["weight"], "lineHeight": v["swiftUILineHeight"]}
                                  for k, v in sorted(s["explicitFonts"].items())}
    t["controls"]["measured"] = s["controls"]
    t["meta"]["capturedOn"]["system"] = s.get("os")
    derive_colors(t)


def refresh_inter(t, path):
    s = json.load(open(path))
    t["fonts"]["ship"]["adjust"] = {k: {"size": v["interSize"], "sizeScale": v["sizeScale"], "weight": v["interWeight"],
                                        "letterSpacing": v["letterSpacing"], "letterSpacingEm": v["letterSpacingEm"],
                                        "widthError": v["widthErrorMaxAfterTracking"]}
                                    for k, v in sorted(s["styles"].items(), key=lambda kv: (kv[1]["sfSize"], kv[1]["sfWeight"]))}
    t["fonts"]["ship"]["samples"] = s["samples"]


def refresh_observed(t):
    obs = {}
    for mode, name in OBSERVED_CAPTURES.items():
        m = json.load(open(os.path.join(ROOT, "design", "measurements", name + ".json")))
        o = {k: v for k, v in m["observedColors"].items() if v}
        o["text"] = m.get("observedTextColors", {})
        obs[mode] = o
    obs["note"] = ("Composited on-screen colours (sRGB) from the captures, inactive window, wallpaper tinting on "
                   "in dark mode. Materials (sidebar, toolbar, .bar, glass) have no fixed colour; these are the "
                   "parity targets for flat fills.")
    t["colorObserved"] = obs
    derive_colors(t)


def derive_colors(t):
    """`color`: the semantic system colours + app colours derived by colorRules + material
    fills taken from the observed captures."""
    rules = t["colorRules"]
    out = {}
    for mode in ("light", "dark"):
        sysc = t["colorSystem"].get(mode, {})
        if not sysc:
            continue
        c = {k: sysc[k] for k in SEMANTIC if k in sysc}
        for alias in ("primary", "secondary", "tertiary", "quaternary"):
            c[alias] = sysc[rules[alias]]
        c["accent"] = t["accent"]["accent"]
        c["danger"] = sysc[t["accent"]["dangerFrom"]]
        c["verifiedBlue"] = t["accent"]["verifiedBlue"][mode]
        for k, rule in rules.items():
            if isinstance(rule, list):
                src, o = rule[0], rule[1]
                base = src if src.startswith("#") else (t["accent"]["accent"] if src == "accent" else sysc[src])
                c[k] = with_opacity(base, o)
        obs = t.get("colorObserved", {}).get(mode, {})
        for k in ("sidebarBackground", "toolbarBackground", "contentBackground", "playerBarBackground",
                  "playerBarDivider", "sidebarSelection", "glassButtonFill"):
            if k in obs:
                c[k] = obs[k]
        out[mode] = dict(sorted(c.items()))
    t["color"] = out


# ---------------------------------------------------------------- resolved type styles

def resolved_styles(t):
    """Each app style → SF Pro size/weight/letter-spacing + line height."""
    ty = t["type"]
    adjust = t["fonts"]["ship"].get("adjust", {})
    explicit = ty.get("explicitSizes", {})
    by_size = {}
    for v in ty.get("textStyles", {}).values():
        by_size.setdefault(v["size"], v["lineHeight"])
    for v in explicit.values():
        by_size.setdefault(v["size"], v["lineHeight"])
    out = {}
    for name, st in ty["styles"].items():
        size, weight = st["size"], st["weight"]
        if "textStyle" in st and st["textStyle"] in ty.get("textStyles", {}):
            lh = ty["textStyles"][st["textStyle"]]["lineHeight"]
        else:
            lh = by_size.get(size) or round(size * 1.21)
        a = adjust.get(f"{int(size)}-{weight}") or adjust.get(f"{int(size)}-regular") or {}
        out[name] = {
            "size": size, "weight": CSS_WEIGHT[weight], "lineHeight": lh,
            "letterSpacing": st.get("tracking", 0),
            "shipSize": a.get("size", size), "shipWeight": int(round(a.get("weight", CSS_WEIGHT[weight]))),
            "shipLetterSpacing": round(a.get("letterSpacing", 0) + st.get("tracking", 0), 3),
            "tabular": bool(st.get("tabular", False)), "uppercase": bool(st.get("uppercase", False)),
            "sizeLarge": st.get("sizeLarge"),
        }
    return out


def flat_metrics(t):
    """Scalar metrics as (kebab-name, value) pairs; formulas and notes are skipped."""
    pairs = []

    def walk(prefix, v):
        if isinstance(v, dict):
            for k, x in v.items():
                if k in ("measured1200", "about", "note"):
                    continue
                walk(prefix + [k], x)
        elif isinstance(v, (int, float)) and not isinstance(v, bool):
            pairs.append(("-".join(kebab(p) for p in prefix), v))
    walk([], t["metrics"])
    return pairs


# ---------------------------------------------------------------- Slint

def from_accent(value, t):
    """The Slint expression for a colour that is the accent (or the accent at an opacity),
    so it follows `Theme.accent-base`; None for any other colour."""
    r, g, b, a = parse_hex(value)
    if (r, g, b) != tuple(parse_hex(t["accent"]["accent"])[:3]):
        return None
    if a == 255:
        return "accent-base"
    # Slint cuts the alpha down to 8 bits: the fraction keeps it on the token's byte.
    return f"accent-base.with-alpha({int(a)}.2 / 255)"


def gen_slint(t):
    L = []
    w = L.append
    w("// GENERATED by design/gen.py from design/tokens.json. Do not edit.")
    w("// Lengths are logical px (= macOS points). Theme.dark switches light/dark.")
    w("")
    w("export struct TextStyle {")
    w("    family: string,")
    w("    size: length,")
    w("    weight: int,")
    w("    letter-spacing: length,")
    w("    line-height: length,")
    w("    tabular: bool,")
    w("}")
    w("")
    w("export global Theme {")
    w("    in-out property <bool> dark: false;")
    w("    /// macOS sidebar size (System Settings > Appearance): 1 small, 2 medium, 3 large.")
    w("    in-out property <int> sidebar-size-mode: 2;")
    w("")
    w("    /// The theme colour (Settings > Appearance, src/appearance.rs): the app's own unless")
    w("    /// one was chosen. Every accent below derives from it.")
    w(f"    in-out property <color> accent-base: {t['accent']['accent'].lower()};")
    w("    /// Text and symbols on an accent fill: dark on a light theme colour (Rust decides).")
    w("    in-out property <color> on-accent: #ffffff;")
    w("")
    w("    out property <string> font-family: \"SF Pro\";")
    w("")
    w("    // Spacing")
    for k, v in t["space"].items():
        w(f"    out property <length> space-{kebab(k)}: {num(v)}px;")
    w("    // Radii")
    for k, v in t["radius"].items():
        w(f"    out property <length> radius-{kebab(k)}: {num(v)}px;")
    w("")
    w("    // Colours (light / dark)")
    light, dark = t["color"].get("light", {}), t["color"].get("dark", {})
    for k in sorted(set(light) | set(dark)):
        lv, dv = light.get(k, dark.get(k)), dark.get(k, light.get(k))
        derived = from_accent(lv, t) if lv == dv else None
        if derived:
            w(f"    out property <color> {kebab(k)}: {derived};")
        elif lv == dv:
            w(f"    out property <color> {kebab(k)}: {lv.lower()};")
        else:
            w(f"    out property <color> {kebab(k)}: dark ? {dv.lower()} : {lv.lower()};")
    w("")
    w("    // Type styles (SF Pro, as the app sets it)")
    for name, s in resolved_styles(t).items():
        size = f"{num(s['size'])}px"
        if s["sizeLarge"]:
            big = s["sizeLarge"]
            size = f"sidebar-size-mode == 3 ? {num(big)}px : {num(s['size'])}px"
        w(f"    out property <TextStyle> {kebab(name)}: {{")
        w(f"        family: font-family,")
        w(f"        size: {size},")
        w(f"        weight: {s['weight']},")
        w(f"        letter-spacing: {num(s['letterSpacing'])}px,")
        w(f"        line-height: {num(s['lineHeight'])}px,")
        w(f"        tabular: {'true' if s['tabular'] else 'false'},")
        w("    };")
    w("")
    w("    // Metrics")
    for k, v in flat_metrics(t):
        if k.endswith("factor"):   # unitless multipliers (e.g. play icon = size * factor)
            w(f"    out property <float> {k}: {num(v)};")
        else:
            w(f"    out property <length> {k}: {num(v)}px;")
    sb = t["metrics"]["sidebar"]
    w("    out property <length> sidebar-row-height-current: sidebar-size-mode == 3 ? %spx : sidebar-size-mode == 1 ? %spx : %spx;"
      % (num(sb["rowHeight"]["large"]), num(sb["rowHeight"]["small"]), num(sb["rowHeight"]["medium"])))
    w("    out property <length> sidebar-icon-size-current: sidebar-size-mode == 3 ? %spx : %spx;"
      % (num(sb["iconSize"]["large"]), num(sb["iconSize"]["medium"])))
    w("    out property <length> sidebar-text-x-current: sidebar-size-mode == 3 ? %spx : %spx;"
      % (num(sb["textX"]["large"]), num(sb["textX"]["medium"])))
    w("")
    w("    // Breakpoints (window / column widths)")
    for k, v in t["breakpoints"].items():
        w(f"    out property <length> breakpoint-{kebab(k)}: {num(v)}px;")
    w("}")
    return "\n".join(L) + "\n"


# ---------------------------------------------------------------- Swift

def swift_rgba(h):
    r, g, b, a = parse_hex(h)
    return "RGBA(%s, %s, %s, %s)" % tuple(num(round(v / 255, 4)) for v in (r, g, b, a))


def camel(s):
    parts = re.split(r"[-_]", s)
    return parts[0] + "".join(p[:1].upper() + p[1:] for p in parts[1:])


def gen_swift(t):
    L = []
    w = L.append
    w("// GENERATED by design/gen.py from design/tokens.json. Do not edit.")
    w("// Toolkit-neutral (CoreGraphics only) so the app can adopt it later via a thin")
    w("// SwiftUI extension; nothing in NativeCloud/ uses it yet.")
    w("import CoreGraphics")
    w("")
    w("enum Tokens {")
    w("    struct RGBA: Hashable, Sendable { let r, g, b, a: CGFloat; init(_ r: CGFloat, _ g: CGFloat, _ b: CGFloat, _ a: CGFloat) { self.r = r; self.g = g; self.b = b; self.a = a } }")
    w("    struct Dynamic: Hashable, Sendable { let light: RGBA; let dark: RGBA }")
    w("    struct TextStyle: Hashable, Sendable {")
    w("        let size: CGFloat; let weight: Int; let letterSpacing: CGFloat; let lineHeight: CGFloat; let tabular: Bool")
    w("        /// Inter (ship) equivalents.")
    w("        let shipSize: CGFloat; let shipWeight: Int; let shipLetterSpacing: CGFloat")
    w("    }")
    w("")
    w("    enum Space {")
    for k, v in t["space"].items():
        w(f"        static let {k}: CGFloat = {num(v)}")
    w("    }")
    w("")
    w("    enum Radius {")
    for k, v in t["radius"].items():
        w(f"        static let {k}: CGFloat = {num(v)}")
    w("    }")
    w("")
    w(f"    static let accentSoftOpacity: CGFloat = {num(t['accent']['accentSoftOpacity'])}")
    w("")
    w("    enum Color {")
    light, dark = t["color"].get("light", {}), t["color"].get("dark", {})
    for k in sorted(set(light) | set(dark)):
        lv, dv = light.get(k, dark.get(k)), dark.get(k, light.get(k))
        w(f"        static let {k} = Dynamic(light: {swift_rgba(lv)}, dark: {swift_rgba(dv)})")
    w("    }")
    w("")
    w("    enum Font {")
    w(f"        static let shipFamily = \"{t['fonts']['ship']['family']}\"")
    for name, s in resolved_styles(t).items():
        w(f"        static let {name} = TextStyle(size: {num(s['size'])}, weight: {s['weight']}, letterSpacing: {num(s['letterSpacing'])}, "
          f"lineHeight: {num(s['lineHeight'])}, tabular: {'true' if s['tabular'] else 'false'}, "
          f"shipSize: {num(s['shipSize'])}, shipWeight: {s['shipWeight']}, shipLetterSpacing: {num(s['shipLetterSpacing'])})")
    w("    }")
    w("")
    w("    enum Metrics {")
    for k, v in flat_metrics(t):
        w(f"        static let {camel(k)}: CGFloat = {num(v)}")
    w("    }")
    w("")
    w("    enum Breakpoint {")
    for k, v in t["breakpoints"].items():
        w(f"        static let {k}: CGFloat = {num(v)}")
    w("    }")
    w("}")
    return "\n".join(L) + "\n"


def generate(t, write=True):
    files = {SLINT_OUT: gen_slint(t), SWIFT_OUT: gen_swift(t)}
    if write:
        os.makedirs(GEN, exist_ok=True)
        for p, s in files.items():
            with open(p, "w") as f:
                f.write(s)
            print(os.path.relpath(p, ROOT))
    return files


# ---------------------------------------------------------------- check

def safe_eval(expr, names):
    """Arithmetic on numbers and known names only (Theme.swift constant expressions)."""
    expr = re.sub(r"0x([0-9A-Fa-f]+)", lambda m: str(int(m.group(1), 16)), expr)
    tree = ast.parse(expr, mode="eval")

    def ev(n):
        if isinstance(n, ast.Expression): return ev(n.body)
        if isinstance(n, ast.Constant) and isinstance(n.value, (int, float)): return n.value
        if isinstance(n, ast.BinOp):
            a, b = ev(n.left), ev(n.right)
            return {ast.Add: a + b, ast.Sub: a - b, ast.Mult: a * b, ast.Div: a / b if b else None}[type(n.op)]
        if isinstance(n, ast.Name): return names[n.id]
        if isinstance(n, ast.Attribute): return names[f"{ev_name(n.value)}.{n.attr}"]
        raise ValueError(f"unsupported expression: {expr}")

    def ev_name(n):
        return n.id if isinstance(n, ast.Name) else f"{ev_name(n.value)}.{n.attr}"
    return ev(tree)


def theme_swift_values():
    src = open(THEME_SWIFT).read()
    vals = {}
    m = re.search(r"static let accent = Color\(red: ([^,]+), green: ([^,]+), blue: ([^)]+)\)", src)
    if m:
        vals["accent"] = to_hex([safe_eval(x.strip(), {}) * 255 for x in m.groups()] + [255])
    m = re.search(r"static let accentSoft = accent\.opacity\(([\d.]+)\)", src)
    if m:
        vals["accentSoftOpacity"] = float(m.group(1))
    for enum in ("Space", "Radius"):
        b = re.search(r"enum %s \{(.*?)\n    \}" % enum, src, re.S)
        if b:
            for k, v in re.findall(r"static let (\w+): CGFloat = ([\d.]+)", b.group(1)):
                vals[f"{enum}.{k}"] = float(v)
    names = {k: v for k, v in vals.items() if isinstance(v, float)}
    m = re.search(r"static let playerBarHeight: CGFloat = ([\d.]+)", src)
    if m:
        vals["playerBarHeight"] = names["playerBarHeight"] = float(m.group(1))
    m = re.search(r"static let bottomClearance: CGFloat = ([^\n]+)", src)
    if m:
        vals["bottomClearance"] = float(safe_eval(m.group(1).strip(), names))
    return vals


# Component constants outside Theme.swift: (file, regex with one number group, token path).
CODE_CHECKS = [
    ("NativeCloud/Design/TrackList.swift", r"defaultMinListRowHeight, (\d+)", "metrics.trackList.rowHeight"),
    ("NativeCloud/Design/TrackList.swift", r"Artwork\(url: track\.displayArtworkURL, size: (\d+)", "metrics.trackList.artwork"),
    ("NativeCloud/Design/TrackList.swift", r"\$0\.size\.width < (\d+)", "metrics.trackList.compactBelowWidth"),
    ("NativeCloud/Design/TrackList.swift", r"\.frame\(width: (\d+), alignment: \.trailing\)\n\s*}\n\n\s*let liked", "metrics.trackList.playsWidth"),
    ("NativeCloud/Navigation/RootView.swift", r"navigationSplitViewColumnWidth\(min: (\d+)", "metrics.sidebar.minWidth"),
    ("NativeCloud/Navigation/RootView.swift", r"navigationSplitViewColumnWidth\(min: \d+, ideal: (\d+)", "metrics.sidebar.width"),
    ("NativeCloud/Navigation/RootView.swift", r"navigationSplitViewColumnWidth\(min: \d+, ideal: \d+, max: (\d+)", "metrics.sidebar.maxWidth"),
    ("NativeCloud/Navigation/RootView.swift", r"\.frame\(minWidth: (\d+), maxWidth: \.infinity, minHeight: 0", "metrics.detail.minWidth"),
    ("NativeCloud/Navigation/RootView.swift", r"\.frame\(minWidth: (\d+), minHeight: \d+\)", "metrics.window.minWidth"),
    ("NativeCloud/Navigation/RootView.swift", r"\.frame\(minWidth: \d+, minHeight: (\d+)\)", "metrics.window.minHeight"),
    ("NativeCloud/Player/PlayerBar.swift", r"width < (\d+) \? 200 : 280", "breakpoints.playerInfoNarrow"),
    ("NativeCloud/Player/PlayerBar.swift", r"if width >= (\d+) \{", "breakpoints.playerWaveformHidden"),
    ("NativeCloud/Player/PlayerBar.swift", r"\.frame\(width: width >= (\d+) \? 230", "breakpoints.playerRightNarrow"),
    ("NativeCloud/Player/PlayerBar.swift", r"Artwork\(url: track\.displayArtworkURL, size: (\d+)", "metrics.playerBar.info.artwork"),
    ("NativeCloud/Player/PlayerBar.swift", r"size == \.large \? 64 : (\d+)", "metrics.playerBar.transport.playSize"),
    ("NativeCloud/Player/PlayerBar.swift", r"size == \.large \? 20 : (\d+)", "metrics.playerBar.transport.iconSize"),
    ("NativeCloud/Player/PlayerBar.swift", r"\.frame\(width: (\d+)\)\n\s*\.tint", "metrics.playerBar.right.volumeSliderWidth"),
    ("NativeCloud/Design/Components.swift", r"\.font\(\.system\(size: (\d+), weight: \.bold\)\)\n\s*\.lineLimit\(1\)\n\s*if let subtitle", "type.styles.pageTitle.size"),
    ("NativeCloud/Features/LikesView.swift", r"\.frame\(maxWidth: (\d+)\)", "metrics.filterBar.fieldMaxWidth"),
]


def check():
    t = load()
    errors = []
    vals = theme_swift_values()
    expect = {"accent": t["accent"]["accent"], "accentSoftOpacity": t["accent"]["accentSoftOpacity"],
              "playerBarHeight": t["metrics"]["playerBar"]["height"], "bottomClearance": t["metrics"]["bottomClearance"]}
    for k, v in t["space"].items():
        expect[f"Space.{k}"] = v
    for k in ("xs", "s", "m", "l"):
        expect[f"Radius.{k}"] = t["radius"][k]
    for k, v in vals.items():
        if k not in expect:
            errors.append(f"Theme.swift has {k} = {v}, not in tokens.json")
    for k, v in expect.items():
        if k not in vals:
            errors.append(f"tokens.json {k} = {v}: not found in Theme.swift")
        elif (isinstance(v, str) and v.upper() != str(vals[k]).upper()) or (not isinstance(v, str) and abs(float(v) - float(vals[k])) > 1e-6):
            errors.append(f"{k}: Theme.swift {vals[k]} != tokens.json {v}")
    for rel, rx, path in CODE_CHECKS:
        src = open(os.path.join(CLASSIC, rel)).read()
        m = re.search(rx, src)
        if not m:
            errors.append(f"{rel}: pattern for {path} not found (code changed? update CODE_CHECKS)")
        elif float(m.group(1)) != float(get(t, path)):
            errors.append(f"{rel}: {path} is {m.group(1)} in code, {get(t, path)} in tokens.json")
    for p, s in generate(t, write=False).items():
        if not os.path.exists(p) or open(p).read() != s:
            errors.append(f"{os.path.relpath(p, ROOT)} is stale: run design/gen.py")
    r = subprocess.run([sys.executable, "-I", os.path.join(ROOT, "design", "tools", "scan_icons.py"), "--check"],
                       capture_output=True, text=True)
    if r.returncode != 0:
        errors += ["icons.json: " + line for line in r.stdout.splitlines() if not line.startswith("icons:")]
    for e in errors:
        print("MISMATCH " + e)
    print(f"check: {len(vals)} Theme.swift values, {len(CODE_CHECKS)} component constants, generated files, icons: "
          + ("OK" if not errors else f"{len(errors)} problem(s)"))
    return 1 if errors else 0


def main(argv):
    if "--check" in argv:
        sys.exit(check())
    t = load()
    if "--refresh-system" in argv:
        refresh_system(t, argv[argv.index("--refresh-system") + 1])
    if "--refresh-inter" in argv:
        refresh_inter(t, argv[argv.index("--refresh-inter") + 1])
    if "--refresh-observed" in argv:
        refresh_observed(t)
    if any(a.startswith("--refresh") for a in argv):
        save(t)
        print("design/tokens.json")
    generate(t)


if __name__ == "__main__":
    main(sys.argv[1:])
