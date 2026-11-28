// Renders calibration strings with the system font (CoreText, like SwiftUI) at the same
// positions as `swiftcloud --calibrate` draws them, into a 2x PNG.
//   sf-render <rows.json> <out.png> [pitch]
// rows.json: [{"text": "...", "size": 13, "weight": 400}, ...]
import AppKit

let args = CommandLine.arguments
let rows = try! JSONSerialization.jsonObject(with: Data(contentsOf: URL(fileURLWithPath: args[1]))) as! [[String: Any]]
let pitch = args.count > 3 ? Double(args[3])! : 30
let w = 900.0, h = Double(rows.count) * pitch + 60
let scale = 2.0
let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(w * scale), pixelsHigh: Int(h * scale),
                           bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                           colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
rep.size = NSSize(width: w, height: h)
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
NSColor.white.setFill()
NSRect(x: 0, y: 0, width: w, height: h).fill()
func weight(_ css: Int) -> NSFont.Weight {
    switch css {
    case ..<350: return .light
    case ..<450: return .regular
    case ..<550: return .medium
    case ..<650: return .semibold
    case ..<750: return .bold
    default: return .heavy
    }
}
for (i, r) in rows.enumerated() {
    let font = NSFont.systemFont(ofSize: r["size"] as! Double, weight: weight(r["weight"] as! Int))
    let s = NSAttributedString(string: r["text"] as! String, attributes: [.font: font, .foregroundColor: NSColor.black])
    let lineH = font.ascender - font.descender
    let top = 40 + Double(i) * pitch + (pitch - lineH) / 2
    // AppKit's origin is bottom-left.
    s.draw(at: NSPoint(x: 20, y: h - top - lineH - font.descender + font.descender))
}
NSGraphicsContext.restoreGraphicsState()
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: args[2]))
