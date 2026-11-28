// Resolves the macOS system values the app relies on (semantic colors per appearance,
// SwiftUI text styles, control heights) to concrete numbers, as JSON on stdout.
// design/gen.py --refresh-system merges the result into design/tokens.json.
//
//   swiftc -O design/tools/system-tokens.swift -o build/tools/system-tokens && build/tools/system-tokens
//
// Text styles come from NSFont.preferredFont(forTextStyle:) (size, weight) and from
// laying a SwiftUI Text out in an NSHostingView (the line height SwiftUI really uses).
// Control heights are SwiftUI's own fitting sizes for the button styles the app uses.
import AppKit
import SwiftUI

func rgba(_ c: NSColor) -> [String: Double] {
    let s = c.usingColorSpace(.sRGB) ?? c.usingColorSpace(.deviceRGB)!
    func r(_ v: CGFloat) -> Double { (Double(v) * 10000).rounded() / 10000 }
    return ["r": r(s.redComponent), "g": r(s.greenComponent), "b": r(s.blueComponent), "a": r(s.alphaComponent)]
}

func hex(_ c: NSColor) -> String {
    let s = c.usingColorSpace(.sRGB)!
    let r = Int((s.redComponent * 255).rounded()), g = Int((s.greenComponent * 255).rounded())
    let b = Int((s.blueComponent * 255).rounded()), a = Int((s.alphaComponent * 255).rounded())
    return a == 255 ? String(format: "#%02X%02X%02X", r, g, b) : String(format: "#%02X%02X%02X%02X", r, g, b, a)
}

let colors: [(String, NSColor)] = [
    ("label", .labelColor), ("secondaryLabel", .secondaryLabelColor),
    ("tertiaryLabel", .tertiaryLabelColor), ("quaternaryLabel", .quaternaryLabelColor),
    ("separator", .separatorColor), ("grid", .gridColor),
    ("windowBackground", .windowBackgroundColor), ("controlBackground", .controlBackgroundColor),
    ("underPageBackground", .underPageBackgroundColor), ("textBackground", .textBackgroundColor),
    ("control", .controlColor), ("controlText", .controlTextColor),
    ("disabledControlText", .disabledControlTextColor), ("placeholderText", .placeholderTextColor),
    ("selectedContentBackground", .selectedContentBackgroundColor),
    ("unemphasizedSelectedContentBackground", .unemphasizedSelectedContentBackgroundColor),
    ("selectedText", .selectedTextColor), ("selectedTextBackground", .selectedTextBackgroundColor),
    ("alternatingRowEven", NSColor.alternatingContentBackgroundColors[0]),
    ("alternatingRowOdd", NSColor.alternatingContentBackgroundColors[1]),
    ("link", .linkColor), ("controlAccent", .controlAccentColor), ("keyboardFocusIndicator", .keyboardFocusIndicatorColor),
    ("systemRed", .systemRed), ("systemOrange", .systemOrange), ("systemYellow", .systemYellow),
    ("systemGreen", .systemGreen), ("systemBlue", .systemBlue), ("systemGray", .systemGray),
    ("systemFill", .systemFill), ("secondarySystemFill", .secondarySystemFill),
    ("tertiarySystemFill", .tertiarySystemFill), ("quaternarySystemFill", .quaternarySystemFill),
    ("quinarySystemFill", .quinarySystemFill),
    ("white", .white), ("black", .black),
]

var colorOut: [String: Any] = [:]
for (name, appearanceName) in [("light", NSAppearance.Name.aqua), ("dark", NSAppearance.Name.darkAqua)] {
    var dict: [String: Any] = [:]
    NSAppearance(named: appearanceName)!.performAsCurrentDrawingAppearance {
        for (key, c) in colors { dict[key] = ["hex": hex(c), "rgba": rgba(c)] }
    }
    colorOut[name] = dict
}

// MARK: Text styles

let weightNames: [(CGFloat, String)] = [
    (-0.8, "ultraLight"), (-0.6, "thin"), (-0.4, "light"), (0, "regular"), (0.23, "medium"),
    (0.3, "semibold"), (0.4, "bold"), (0.56, "heavy"), (0.62, "black"),
]
func weightName(_ w: CGFloat) -> String {
    weightNames.min { abs($0.0 - w) < abs($1.0 - w) }!.1
}
func cssWeight(_ n: String) -> Int {
    ["ultraLight": 100, "thin": 200, "light": 300, "regular": 400, "medium": 500, "semibold": 600,
     "bold": 700, "heavy": 800, "black": 900][n]!
}

@MainActor func fitting<V: View>(_ v: V) -> CGSize {
    let h = NSHostingView(rootView: v.fixedSize())
    return h.fittingSize
}

let styles: [(String, NSFont.TextStyle, Font)] = [
    ("largeTitle", .largeTitle, .largeTitle), ("title1", .title1, .title), ("title2", .title2, .title2),
    ("title3", .title3, .title3), ("headline", .headline, .headline), ("subheadline", .subheadline, .subheadline),
    ("body", .body, .body), ("callout", .callout, .callout), ("footnote", .footnote, .footnote),
    ("caption1", .caption1, .caption), ("caption2", .caption2, .caption2),
]

let lm = NSLayoutManager()
var typeOut: [String: Any] = [:]
MainActor.assumeIsolated {
    for (name, ts, swiftFont) in styles {
        let f = NSFont.preferredFont(forTextStyle: ts)
        let traits = f.fontDescriptor.object(forKey: .traits) as? [NSFontDescriptor.TraitKey: Any] ?? [:]
        let w = (traits[.weight] as? CGFloat) ?? 0
        let wn = weightName(w)
        let one = fitting(Text("Ag").font(swiftFont))
        let two = fitting(Text("Ag\nAg").font(swiftFont))
        typeOut[name] = [
            "size": Double(f.pointSize),
            "weight": wn,
            "cssWeight": cssWeight(wn),
            "fontName": f.fontName,
            "ascender": (Double(f.ascender) * 100).rounded() / 100,
            "descender": (Double(f.descender) * 100).rounded() / 100,
            "leading": (Double(f.leading) * 100).rounded() / 100,
            "capHeight": (Double(f.capHeight) * 100).rounded() / 100,
            "xHeight": (Double(f.xHeight) * 100).rounded() / 100,
            "appKitLineHeight": Double(lm.defaultLineHeight(for: f)),
            // SwiftUI's one-line box and line pitch (two lines minus one).
            "swiftUILineHeight": Double(one.height),
            "swiftUILinePitch": Double(two.height - one.height),
        ]
    }
}

// Explicit sizes the app uses via .system(size:weight:) — line heights for those too.
var explicitOut: [String: Any] = [:]
MainActor.assumeIsolated {
    for (size, weight, wn) in [(30.0, Font.Weight.bold, "bold"), (34, .bold, "bold"), (26, .bold, "bold"),
                               (13, .semibold, "semibold"), (12, .regular, "regular"), (10, .regular, "regular"),
                               (14, .semibold, "semibold"), (11, .regular, "regular")] {
        let one = fitting(Text("Ag").font(.system(size: size, weight: weight)))
        let f = NSFont.systemFont(ofSize: size, weight: .regular)
        explicitOut["\(Int(size))-\(wn)"] = ["size": size, "weight": wn, "cssWeight": cssWeight(wn),
                                              "swiftUILineHeight": Double(one.height),
                                              "appKitLineHeight": Double(lm.defaultLineHeight(for: f))]
    }
}

// MARK: Control metrics

var controlOut: [String: Any] = [:]
MainActor.assumeIsolated {
    let sizes: [(String, ControlSize)] = [("mini", .mini), ("small", .small), ("regular", .regular),
                                          ("large", .large), ("extraLarge", .extraLarge)]
    var glass: [String: Any] = [:], prominent: [String: Any] = [:], bordered: [String: Any] = [:]
    for (n, cs) in sizes {
        let icon = fitting(Button {} label: { Image(systemName: "arrow.clockwise") }.buttonStyle(.glass).controlSize(cs))
        let label = fitting(Button {} label: { Label("Play", systemImage: "play.fill") }.buttonStyle(.glass).controlSize(cs))
        let text = fitting(Button("Shuffle") {}.buttonStyle(.glass).controlSize(cs))
        glass[n] = ["iconOnly": ["w": icon.width, "h": icon.height], "iconLabel": ["w": label.width, "h": label.height],
                    "textOnly": ["w": text.width, "h": text.height]]
        let p = fitting(Button {} label: { Label("Shuffle", systemImage: "shuffle") }.buttonStyle(.glassProminent).controlSize(cs))
        prominent[n] = ["iconLabel": ["w": p.width, "h": p.height]]
        let b = fitting(Button("Play") {}.buttonStyle(.bordered).controlSize(cs))
        bordered[n] = ["textOnly": ["w": b.width, "h": b.height]]
    }
    controlOut["glassButton"] = glass
    controlOut["glassProminentButton"] = prominent
    controlOut["borderedButton"] = bordered
    let picker = fitting(Picker("Sort", selection: .constant(0)) { Text("Recently Added").tag(0) }.pickerStyle(.menu))
    controlOut["menuPicker"] = ["label": "Sort / Recently Added", "w": picker.width, "h": picker.height]
    let slider = fitting(Slider(value: .constant(0.5)).controlSize(.mini).frame(width: 90))
    controlOut["miniSlider"] = ["w": slider.width, "h": slider.height]
    controlOut["systemFontSize"] = ["regular": NSFont.systemFontSize(for: .regular), "small": NSFont.systemFontSize(for: .small),
                                    "mini": NSFont.systemFontSize(for: .mini), "large": NSFont.systemFontSize(for: .large)]
}

let out: [String: Any] = [
    "generatedBy": "design/tools/system-tokens.swift",
    "os": ProcessInfo.processInfo.operatingSystemVersionString,
    "colors": colorOut, "textStyles": typeOut, "explicitFonts": explicitOut, "controls": controlOut,
]
let data = try! JSONSerialization.data(withJSONObject: out, options: [.prettyPrinted, .sortedKeys])
FileHandle.standardOutput.write(data)
print()
