// Measures how Inter must be set to optically match SF Pro (the macOS system font) at
// each type style the app uses: a size scale (equal cap height), letter spacing (equal
// set width of sample strings) and a variable-weight value (equal ink coverage, i.e.
// stem weight). Output: JSON on stdout, merged into design/tokens.json by
// `design/gen.py --refresh-inter <file>`.
//
//   swiftc -O design/tools/inter-match.swift -o build/tools/inter-match
//   build/tools/inter-match build/fonts/dl/inter/InterVariable.ttf > build/tools/inter.json
//
// SF Pro is measured through NSFont.systemFont (CoreText applies its size-specific
// tracking and Text/Display optical size automatically, as in the app). Inter is the
// variable font with opsz set to the point size (Inter 4: 14…32) and wght searched.
import AppKit
import CoreText

let interPath = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "build/fonts/dl/inter/InterVariable.ttf"
// Variations through CGFont: CTFontDescriptor variation attributes on a file-backed
// descriptor are silently ignored (every wght rendered as the 100 master).
guard let provider = CGDataProvider(url: URL(fileURLWithPath: interPath) as CFURL),
      let interBase = CGFont(provider) else {
    FileHandle.standardError.write(Data("inter-match: can't load \(interPath)\n".utf8)); exit(1)
}

let samples = [
    "Liked Tracks", "Minute (feat. Playboi Carti & Offset)", "3,732 tracks · Synced 1 hr. ago",
    "Search or paste a link", "Recently Added", "0:00 1:56 4:25 37.4M 352.5K",
    "The quick brown fox jumps over the lazy dog",
]

/// Styles to match: every size the app sets (SwiftUI text styles resolve to 10, 11, 12,
/// 13, 15, 17, 22, 26; explicit .system(size:) adds 14, 30, 34) × the weights it uses.
/// Key "<size>-<weight>", e.g. "13-semibold".
let weightTable: [(String, NSFont.Weight, Int)] = [("light", .light, 300), ("regular", .regular, 400), ("medium", .medium, 500),
                                                    ("semibold", .semibold, 600), ("bold", .bold, 700)]
let styles: [(String, CGFloat, NSFont.Weight, Int)] = [10, 11, 12, 13, 14, 15, 17, 22, 26, 30, 34].flatMap { size in
    weightTable.map { ("\(Int(size))-\($0.0)", CGFloat(size), $0.1, $0.2) }
}

func inter(size: CGFloat, wght: Double) -> CTFont {
    let opsz = min(32, max(14, Double(size)))
    let v = interBase.copy(withVariations: ["Weight": wght, "Optical size": opsz] as CFDictionary)!
    return CTFontCreateWithGraphicsFont(v, size, nil, nil)
}

func line(_ s: String, _ font: CTFont, tracking: CGFloat = 0) -> CTLine {
    // Draw in the context's fill colour (white on the black ink bitmap).
    var attrs: [NSAttributedString.Key: Any] = [.font: font, NSAttributedString.Key(kCTForegroundColorFromContextAttributeName as String): true]
    if tracking != 0 { attrs[.kern] = tracking }
    return CTLineCreateWithAttributedString(NSAttributedString(string: s, attributes: attrs))
}

func width(_ s: String, _ font: CTFont, tracking: CGFloat = 0) -> CGFloat {
    CGFloat(CTLineGetTypographicBounds(line(s, font, tracking: tracking), nil, nil, nil))
}

/// Total ink (sum of coverage) of a string rendered at 4x, per point of advance width:
/// a stroke-weight proxy once the sizes match.
func ink(_ s: String, _ font: CTFont, tracking: CGFloat = 0) -> Double {
    let scale: CGFloat = 4
    let l = line(s, font, tracking: tracking)
    let w = Int((CGFloat(CTLineGetTypographicBounds(l, nil, nil, nil)) + 4) * scale)
    let h = Int((CTFontGetSize(font) * 1.6) * scale)
    var buf = [UInt8](repeating: 0, count: w * h)
    let ctx = CGContext(data: &buf, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w,
                        space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue)!
    ctx.setFillColor(gray: 0, alpha: 1); ctx.fill(CGRect(x: 0, y: 0, width: w, height: h))
    ctx.setFillColor(gray: 1, alpha: 1)
    ctx.setShouldSmoothFonts(false)
    ctx.scaleBy(x: scale, y: scale)
    ctx.textPosition = CGPoint(x: 2, y: CTFontGetSize(font) * 0.4)
    CTLineDraw(l, ctx)
    let total = buf.reduce(0) { $0 + Int($1) }
    return Double(total) / 255.0 / Double(scale * scale)
}

func r(_ v: Double, _ p: Double = 1000) -> Double { (v * p).rounded() / p }

var out: [String: Any] = [:]
for (name, size, weight, css) in styles {
    let sf = NSFont.systemFont(ofSize: size, weight: weight) as CTFont
    let sfCap = CTFontGetCapHeight(sf), sfX = CTFontGetXHeight(sf)
    let sfW = samples.map { width($0, sf) }
    let sfInk = samples.map { ink($0, sf) }

    // 1. Size: equal cap height (using a regular-weight Inter; cap height doesn't vary with wght).
    let probe = inter(size: size, wght: Double(css))
    let scale = sfCap / CTFontGetCapHeight(probe)
    let iSize = size * scale

    // 2. Weight: bisection on wght for equal ink per unit advance width (tracking-neutral).
    func inkRatio(_ wght: Double) -> Double {
        let f = inter(size: iSize, wght: wght)
        var a = 0.0, b = 0.0
        for (i, s) in samples.enumerated() {
            a += ink(s, f) / Double(width(s, f)); b += sfInk[i] / Double(sfW[i])
        }
        return a / b
    }
    if ProcessInfo.processInfo.environment["INTER_DEBUG"] != nil {
        FileHandle.standardError.write(Data("\(name) ratio@100=\(inkRatio(100)) @400=\(inkRatio(400)) @900=\(inkRatio(900)) sfInk0=\(sfInk[0]) w=\(sfW[0])\n".utf8))
    }
    var lo = 100.0, hi = 900.0
    for _ in 0..<22 { let mid = (lo + hi) / 2; if inkRatio(mid) < 1 { lo = mid } else { hi = mid } }
    let wght = (lo + hi) / 2
    let f = inter(size: iSize, wght: wght)

    // 3. Tracking: per-character spacing (pt) so the samples' total width matches.
    var num = 0.0, den = 0.0
    for (i, s) in samples.enumerated() {
        let n = Double(s.count)
        num += Double(sfW[i] - width(s, f)); den += n
    }
    let tracking = num / den
    let tracked = samples.enumerated().map { Double(width($1, f, tracking: CGFloat(tracking)) / sfW[$0]) }
    let worst = tracked.map { abs($0 - 1) }.max() ?? 0

    // Same-size alternative (keeps layout metrics, compensates width only).
    let same = inter(size: size, wght: Double(css))
    var num2 = 0.0
    for (i, s) in samples.enumerated() { num2 += Double(sfW[i] - width(s, same)) }

    out[name] = [
        "sfSize": Double(size), "sfWeight": css,
        "sfCapHeight": r(Double(sfCap)), "sfXHeight": r(Double(sfX)),
        "interSize": r(Double(iSize), 100), "sizeScale": r(Double(scale), 10000),
        "interWeight": r(wght, 1), "letterSpacing": r(tracking, 1000),
        "letterSpacingEm": r(tracking / Double(iSize), 10000),
        "interXHeightAtSize": r(Double(CTFontGetXHeight(f))),
        "widthErrorMaxAfterTracking": r(worst, 10000),
        "sameSize": ["letterSpacing": r(num2 / den, 1000), "weight": css],
    ]
}

let doc: [String: Any] = [
    "generatedBy": "design/tools/inter-match.swift",
    "inter": URL(fileURLWithPath: interPath).lastPathComponent,
    "method": "size: equal cap height; weight: wght with equal ink per advance (4x render); letterSpacing: equal total width over the sample strings",
    "samples": samples, "styles": out,
]
FileHandle.standardOutput.write(try! JSONSerialization.data(withJSONObject: doc, options: [.prettyPrinted, .sortedKeys]))
print()
