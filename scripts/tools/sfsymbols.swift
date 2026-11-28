// SF Symbols for the Slint port's parity mode: renders every symbol/size/weight listed
// in design/icons.json to white-on-transparent PNGs (1x and 2x) so they can be tinted.
//
//   swiftc -O scripts/tools/sfsymbols.swift -o build/tools/sfsymbols
//   build/tools/sfsymbols                       # render design/icons.json → build/sf-symbols/
//   build/tools/sfsymbols --validate < names    # print the names that are real SF Symbols
//   build/tools/sfsymbols --calibrate           # JSON: SF stroke/extent per weight vs Lucide
//   build/tools/sfsymbols --ink <name> <weight>[:small|large] <size>…   # ink bounds (pt) per size
//
// LICENSE: Apple's SF Symbols license allows use on Apple platforms only. The PNGs land
// in build/ (gitignored) and must never be committed or shipped; the Slint build
// generates them locally on macOS. Lucide (design/icons/lucide/, ISC) is what ships.
import AppKit

let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
let args = Array(CommandLine.arguments.dropFirst())

func weight(_ name: String) -> NSFont.Weight {
    switch name {
    case "ultraLight": return .ultraLight
    case "thin": return .thin
    case "light": return .light
    case "medium": return .medium
    case "semibold": return .semibold
    case "bold": return .bold
    case "heavy": return .heavy
    case "black": return .black
    default: return .regular
    }
}

func symbolScale(_ name: String?) -> NSImage.SymbolScale {
    switch name { case "small": return .small; case "large": return .large; default: return .medium }
}

func symbol(_ name: String, size: CGFloat, weight w: String, scale: String? = nil) -> NSImage? {
    // SwiftUI's Image(systemName:) with .font(.system(size:weight:)) uses the medium
    // symbol scale; sidebar (source list) icons use the row font with the large scale.
    let cfg = NSImage.SymbolConfiguration(pointSize: size, weight: weight(w), scale: symbolScale(scale))
    return NSImage(systemSymbolName: name, accessibilityDescription: nil)?.withSymbolConfiguration(cfg)
}

/// White-on-transparent bitmap of a symbol at `scale` pixels per point.
func render(_ image: NSImage, scale: CGFloat) -> NSBitmapImageRep {
    let w = Int((image.size.width * scale).rounded(.up)), h = Int((image.size.height * scale).rounded(.up))
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h, bitsPerSample: 8,
                               samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
                               bytesPerRow: 0, bitsPerPixel: 0)!
    rep.size = image.size
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    let rect = NSRect(origin: .zero, size: image.size)
    image.draw(in: rect)
    NSColor.white.set()
    rect.fill(using: .sourceAtop)   // template: keep the symbol's alpha, paint it white
    NSGraphicsContext.restoreGraphicsState()
    return rep
}

/// Ink bounds (points, top-left origin) of a rendered rep.
func inkBounds(_ rep: NSBitmapImageRep, scale: CGFloat) -> CGRect? {
    var minX = Int.max, minY = Int.max, maxX = -1, maxY = -1
    for y in 0..<rep.pixelsHigh { for x in 0..<rep.pixelsWide {
        if let c = rep.colorAt(x: x, y: y), c.alphaComponent > 0.35 {
            minX = min(minX, x); maxX = max(maxX, x); minY = min(minY, y); maxY = max(maxY, y)
        }
    } }
    guard maxX >= 0 else { return nil }
    return CGRect(x: CGFloat(minX) / scale, y: CGFloat(minY) / scale,
                  width: CGFloat(maxX - minX + 1) / scale, height: CGFloat(maxY - minY + 1) / scale)
}

func r(_ v: CGFloat) -> Double { (Double(v) * 100).rounded() / 100 }

if args.first == "--validate" {
    while let line = readLine() {
        let n = line.trimmingCharacters(in: .whitespaces)
        if !n.isEmpty, NSImage(systemSymbolName: n, accessibilityDescription: nil) != nil { print(n) }
    }
    exit(0)
}

if args.first == "--ink", args.count >= 4 {
    for s in args[3...] {
        let ws = args[2].split(separator: ":").map(String.init)
        guard let img = symbol(args[1], size: CGFloat(Double(s)!), weight: ws[0], scale: ws.count > 1 ? ws[1] : nil) else { print("no symbol"); exit(1) }
        let b = inkBounds(render(img, scale: 4), scale: 4)!
        print("\(s)pt image \(r(img.size.width))x\(r(img.size.height)) ink \(r(b.width))x\(r(b.height)) at \(r(b.minX)),\(r(b.minY))")
    }
    exit(0)
}

if args.first == "--calibrate" {
    // SF "plus" at 100 pt per weight: arm extent L (caps included) and stroke t. Lucide's
    // plus is two 14-unit lines (5→19) on a 24 grid with round caps, so a Lucide stroke s
    // has the same t/L proportion when s / (14 + s) = t / L.
    var out: [String: Any] = [:]
    for w in ["ultraLight", "thin", "light", "regular", "medium", "semibold", "bold", "heavy", "black"] {
        let img = symbol("plus", size: 100, weight: w)!
        let rep = render(img, scale: 2)
        let b = inkBounds(rep, scale: 2)!
        // Stroke: vertical ink run at 20% from the left end of the horizontal arm.
        let x = Int((b.minX + b.width * 0.2) * 2)
        var run = 0
        for y in 0..<rep.pixelsHigh where (rep.colorAt(x: x, y: y)?.alphaComponent ?? 0) > 0.5 { run += 1 }
        let t = CGFloat(run) / 2, L = b.width
        let s = 14 * t / (L - t)
        out[w] = ["plusExtentAt100pt": r(L), "strokeAt100pt": r(t), "lucideStrokeWidth": r(s),
                  // Lucide box side per SF point size so the plus extents match.
                  "lucideBoxPerPoint": (Double(24 * L / (14 + s) / 100) * 1000).rounded() / 1000]
    }
    let data = try! JSONSerialization.data(withJSONObject: out, options: [.prettyPrinted, .sortedKeys])
    FileHandle.standardOutput.write(data); print()
    exit(0)
}

// Render mode.
let iconsURL = root.appendingPathComponent("design/icons.json")
let outDir = root.appendingPathComponent("build/sf-symbols")
try FileManager.default.createDirectory(at: outDir, withIntermediateDirectories: true)
let doc = try JSONSerialization.jsonObject(with: Data(contentsOf: iconsURL)) as! [String: Any]
let symbols = doc["symbols"] as! [String: [String: Any]]
var manifest: [String: Any] = [:]
var count = 0, missing: [String] = []
for (name, entry) in symbols.sorted(by: { $0.key < $1.key }) {
    if (entry["system"] as? Bool) == true { continue }   // drawn by AppKit, not an SF Symbol
    let renders = entry["renders"] as? [[String: Any]] ?? [["size": 13, "weight": "regular"]]
    for spec in renders {
        let size = CGFloat((spec["size"] as? NSNumber)?.doubleValue ?? 13)
        let w = spec["weight"] as? String ?? "regular"
        let sc = spec["scale"] as? String
        guard let img = symbol(name, size: size, weight: w, scale: sc) else { missing.append(name); continue }
        let base = "\(name)@\(r(size))-\(w)\(sc.map { "-" + $0 } ?? "")".replacingOccurrences(of: ".0-", with: "-")
        if manifest[base] != nil { continue }   // same size/weight listed for several uses
        for scale in [1, 2] {
            let rep = render(img, scale: CGFloat(scale))
            let file = outDir.appendingPathComponent(base + (scale == 2 ? "@2x" : "") + ".png")
            try rep.representation(using: .png, properties: [:])!.write(to: file)
            count += 1
        }
        let ink = inkBounds(render(img, scale: 4), scale: 4)
        // alignmentRect: where SwiftUI aligns the symbol (its baseline sits at the rect's bottom).
        let a = img.alignmentRect
        manifest[base] = ["symbol": name, "size": Double(size), "weight": w, "scale": sc ?? "medium",
                          "imageSize": ["w": r(img.size.width), "h": r(img.size.height)],
                          "alignmentRect": ["x": r(a.minX), "y": r(a.minY), "w": r(a.width), "h": r(a.height)],
                          "ink": ink.map { ["x": r($0.minX), "y": r($0.minY), "w": r($0.width), "h": r($0.height)] } as Any,
                          "files": [base + ".png", base + "@2x.png"]]
    }
}
let m = try JSONSerialization.data(withJSONObject: ["note": "SF Symbols: Apple platforms only. Never commit or ship.",
                                                    "images": manifest], options: [.prettyPrinted, .sortedKeys])
try m.write(to: outDir.appendingPathComponent("manifest.json"))
print("sfsymbols: \(count) PNGs for \(manifest.count) symbol/size/weight combos → build/sf-symbols/")
if !missing.isEmpty { print("sfsymbols: not found on this macOS: \(Set(missing).sorted().joined(separator: ", "))") }
