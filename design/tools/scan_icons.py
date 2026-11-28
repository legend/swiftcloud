#!/usr/bin/env python3 -I
"""Keeps design/icons.json in step with the SF Symbols the app uses.

    python3 -I design/tools/scan_icons.py            # refresh `uses`, add new symbols, copy Lucide SVGs
    python3 -I design/tools/scan_icons.py --check    # exit 1 if icons.json misses a symbol / SVG

Scans NativeCloud/**/*.swift for string literals shaped like symbol names, keeps the ones
build/tools/sfsymbols --validate accepts (or that icons.json already lists), records
where each is used, and adds unknown ones with "lucide": null for a human to map.
Lucide SVGs are copied from an unpacked lucide-static package (default
build/lucide-dl/x/package, fetched by design/tools/refresh.sh) into design/icons/lucide/.
Curated fields (renders, lucide, strokeWidth, fill, match, note) are never overwritten.
"""
import json
import os
import re
import shutil
import subprocess
import sys

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
ICONS = os.path.join(ROOT, "design", "icons.json")
LUCIDE_OUT = os.path.join(ROOT, "design", "icons", "lucide")
LUCIDE_PKG = os.environ.get("LUCIDE_PKG", os.path.join(ROOT, "build", "lucide-dl", "x", "package"))
LITERAL = re.compile(r'"([a-z0-9]+(?:\.[a-z0-9]+)*)"')


def scan():
    """{candidate: [file:line, …]} for every symbol-shaped literal in the app."""
    found = {}
    classic = os.environ.get("SWIFTCLOUD_CLASSIC") or os.path.join(ROOT, "..", "NativeCloud")
    base = os.path.join(classic, "NativeCloud")
    roots = [(base, False)]
    # This app's own UI uses symbols too (some with no classic-app use, e.g. chevron.left):
    # scan its Slint icon positions (name:/symbol:/lookup args) — quoted words elsewhere
    # are weights and action names, not symbols.
    roots.append((os.path.join(ROOT, "desktop", "ui"), True))
    slint_icon = re.compile(r'\bname\s*:\s*"|\bsymbol\s*:\s*"|lookup\(\s*"')
    for base, slint in roots:
      for dirpath, _, files in os.walk(base):
        for f in sorted(files):
            if not (f.endswith(".swift") or (slint and f.endswith(".slint"))):
                continue
            p = os.path.join(dirpath, f)
            for i, line in enumerate(open(p, encoding="utf-8"), 1):
                if slint and not slint_icon.search(line):
                    continue
                for m in LITERAL.finditer(line):
                    found.setdefault(m.group(1), []).append(f"{os.path.relpath(p, ROOT)}:{i}")
    return found


def validate(names):
    tool = os.path.join(ROOT, "build", "tools", "sfsymbols")
    if not os.path.exists(tool):
        return None
    out = subprocess.run([tool, "--validate"], input="\n".join(names), capture_output=True, text=True, check=True)
    return set(out.stdout.split())


def main():
    check = "--check" in sys.argv
    doc = json.load(open(ICONS))
    symbols = doc["symbols"]
    ignore = set(doc.get("notSymbols", []))
    found = scan()
    candidates = [n for n in found if n not in ignore]
    valid = validate(candidates)
    problems = []
    for name in sorted(candidates):
        known = name in symbols
        if valid is not None and name not in valid and not known:
            continue  # bundle ids, defaults keys, file names…
        if valid is None and not known:
            # Without the validator (non-macOS), only dotted names can be flagged.
            if "." not in name:
                continue
            problems.append(f"unmapped literal (validate on macOS): {name}")
            continue
        uses = found[name]
        if not known:
            problems.append(f"new symbol not in icons.json: {name}")
            symbols[name] = {"lucide": None, "match": "todo", "renders": [{"size": 13, "weight": "regular"}]}
        symbols[name]["uses"] = uses
    for name, e in symbols.items():
        if not e.get("system") and name not in found:
            problems.append(f"listed but no longer used: {name}")
        lu = e.get("lucide")
        if lu and not os.path.exists(os.path.join(LUCIDE_OUT, lu + ".svg")):
            src = os.path.join(LUCIDE_PKG, "icons", lu + ".svg")
            if not check and os.path.exists(src):
                os.makedirs(LUCIDE_OUT, exist_ok=True)
                shutil.copyfile(src, os.path.join(LUCIDE_OUT, lu + ".svg"))
            else:
                problems.append(f"missing Lucide SVG design/icons/lucide/{lu}.svg")
    if not check:
        lic = os.path.join(LUCIDE_PKG, "LICENSE")
        if os.path.exists(lic):
            shutil.copyfile(lic, os.path.join(LUCIDE_OUT, "LICENSE"))
        doc["symbols"] = dict(sorted(symbols.items()))
        with open(ICONS, "w") as f:
            json.dump(doc, f, indent=1, ensure_ascii=False)
            f.write("\n")
    for p in problems:
        print(p)
    if check and problems:
        sys.exit(1)
    print(f"icons: {sum(1 for e in symbols.values() if not e.get('system'))} SF Symbols, "
          f"{sum(1 for e in symbols.values() if e.get('system'))} system-drawn glyphs")


if __name__ == "__main__":
    main()
