// Image helper for desktop/tools/compare.sh (CoreGraphics only, no dependencies).
// All coordinates on the command line are points; images are 2x window captures.
//
//   imgtool crop  <in.png> <x> <y> <w> <h> <out.png> [zoom]
//   imgtool pixel <in.png> <x> <y>                      sRGB hex of the pixel at (x, y) pt
//   imgtool compare <ref.png> <ours.png> <out-prefix> <regions.json>
//
// compare writes <prefix>-sbs.png (reference | ours), <prefix>-diff.png (amplified
// absolute difference), <prefix>-overlay.png (reference ink magenta, ours green, shared
// ink dark) and prints a JSON report: per region mean difference (0-255), share of
// pixels that differ by more than 40, the best whole-pixel shift, and per probe the ink
// bounding boxes of both images and their deltas in points.
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

struct Img {
    var w: Int, h: Int
    var px: [UInt8]   // RGBA, sRGB, premultiplied over white is not applied
    func at(_ x: Int, _ y: Int) -> (Int, Int, Int, Int) {
        let i = (y * w + x) * 4
        return (Int(px[i]), Int(px[i + 1]), Int(px[i + 2]), Int(px[i + 3]))
    }
}

let srgb = CGColorSpace(name: CGColorSpace.sRGB)!

func load(_ path: String) -> Img {
    guard let src = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil),
          let cg = CGImageSourceCreateImageAtIndex(src, 0, nil) else { fatalError("cannot read \(path)") }
    let w = cg.width, h = cg.height
    var px = [UInt8](repeating: 0, count: w * h * 4)
    px.withUnsafeMutableBytes { buf in
        let ctx = CGContext(data: buf.baseAddress, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                            space: srgb, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
        ctx.draw(cg, in: CGRect(x: 0, y: 0, width: w, height: h))
    }
    return Img(w: w, h: h, px: px)
}

func save(_ img: Img, _ path: String) {
    var px = img.px
    let cg: CGImage = px.withUnsafeMutableBytes { buf in
        let ctx = CGContext(data: buf.baseAddress, width: img.w, height: img.h, bitsPerComponent: 8, bytesPerRow: img.w * 4,
                            space: srgb, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
        return ctx.makeImage()!
    }
    let dest = CGImageDestinationCreateWithURL(URL(fileURLWithPath: path) as CFURL, UTType.png.identifier as CFString, 1, nil)!
    CGImageDestinationAddImage(dest, cg, nil)
    CGImageDestinationFinalize(dest)
}

/// Flattens transparent corners onto white so both captures compare like for like.
func flatten(_ img: Img) -> Img {
    var o = img
    for i in stride(from: 0, to: o.px.count, by: 4) {
        let a = Int(o.px[i + 3])
        if a < 255 {
            for c in 0..<3 { o.px[i + c] = UInt8(min(255, Int(o.px[i + c]) + (255 - a))) }
            o.px[i + 3] = 255
        }
    }
    return o
}

func crop(_ img: Img, _ x: Int, _ y: Int, _ w: Int, _ h: Int) -> Img {
    var o = Img(w: w, h: h, px: [UInt8](repeating: 255, count: w * h * 4))
    for yy in 0..<h {
        let sy = y + yy
        guard sy >= 0 && sy < img.h else { continue }
        for xx in 0..<w {
            let sx = x + xx
            guard sx >= 0 && sx < img.w else { continue }
            let s = (sy * img.w + sx) * 4, d = (yy * w + xx) * 4
            for c in 0..<4 { o.px[d + c] = img.px[s + c] }
        }
    }
    return o
}

func zoom(_ img: Img, _ k: Int) -> Img {
    guard k > 1 else { return img }
    var o = Img(w: img.w * k, h: img.h * k, px: [UInt8](repeating: 0, count: img.w * k * img.h * k * 4))
    for y in 0..<o.h { for x in 0..<o.w {
        let s = ((y / k) * img.w + x / k) * 4, d = (y * o.w + x) * 4
        for c in 0..<4 { o.px[d + c] = img.px[s + c] }
    } }
    return o
}

func lum(_ p: (Int, Int, Int, Int)) -> Int { (p.0 * 299 + p.1 * 587 + p.2 * 114) / 1000 }

struct Rect: Codable { var x: Double, y: Double, w: Double, h: Double }
struct Region: Codable { var name: String; var rect: Rect }
struct Probe: Codable { var name: String; var rect: Rect; var threshold: Int? }
struct Spec: Codable { var scale: Double; var regions: [Region]; var probes: [Probe] }

/// Most common colour in the box (quantised), used as the background for ink detection.
func background(_ img: Img, _ x0: Int, _ y0: Int, _ x1: Int, _ y1: Int) -> (Int, Int, Int) {
    var hist: [Int: Int] = [:]
    for y in stride(from: y0, to: y1, by: 1) { for x in stride(from: x0, to: x1, by: 2) {
        let p = img.at(x, y); let key = (p.0 >> 2) << 12 | (p.1 >> 2) << 6 | (p.2 >> 2)
        hist[key, default: 0] += 1
    } }
    let k = hist.max { $0.value < $1.value }?.key ?? 0
    return (((k >> 12) & 63) << 2 + 2, ((k >> 6) & 63) << 2 + 2, (k & 63) << 2 + 2)
}

/// Ink bounding box (points) of pixels that differ from the probe's background.
func inkBox(_ img: Img, _ r: Rect, _ s: Double, _ thr: Int) -> [String: Double]? {
    let x0 = max(0, Int(r.x * s)), y0 = max(0, Int(r.y * s))
    let x1 = min(img.w, Int((r.x + r.w) * s)), y1 = min(img.h, Int((r.y + r.h) * s))
    guard x1 > x0, y1 > y0 else { return nil }
    let bg = background(img, x0, y0, x1, y1)
    var minX = Int.max, minY = Int.max, maxX = -1, maxY = -1
    for y in y0..<y1 { for x in x0..<x1 {
        let p = img.at(x, y)
        let d = max(abs(p.0 - bg.0), abs(p.1 - bg.1), abs(p.2 - bg.2))
        if d > thr { minX = min(minX, x); maxX = max(maxX, x); minY = min(minY, y); maxY = max(maxY, y) }
    } }
    guard maxX >= 0 else { return nil }
    return ["x": Double(minX) / s, "y": Double(minY) / s, "w": Double(maxX - minX + 1) / s, "h": Double(maxY - minY + 1) / s]
}

func regionStats(_ a: Img, _ b: Img, _ r: Rect, _ s: Double) -> [String: Any] {
    let x0 = max(0, Int(r.x * s)), y0 = max(0, Int(r.y * s))
    let x1 = min(a.w, b.w, Int((r.x + r.w) * s)), y1 = min(a.h, b.h, Int((r.y + r.h) * s))
    func score(_ dx: Int, _ dy: Int, step: Int) -> (Double, Double) {
        var sum = 0, n = 0, over = 0
        for y in stride(from: y0, to: y1, by: step) {
            let by = y + dy; guard by >= 0 && by < b.h else { continue }
            for x in stride(from: x0, to: x1, by: step) {
                let bx = x + dx; guard bx >= 0 && bx < b.w else { continue }
                let p = a.at(x, y), q = b.at(bx, by)
                let d = (abs(p.0 - q.0) + abs(p.1 - q.1) + abs(p.2 - q.2)) / 3
                sum += d; n += 1; if d > 40 { over += 1 }
            }
        }
        return n == 0 ? (0, 0) : (Double(sum) / Double(n), Double(over) / Double(n))
    }
    let (mean, over) = score(0, 0, step: 1)
    var best = (0, 0, Double.greatestFiniteMagnitude)
    for dy in -6...6 { for dx in -6...6 {
        let m = score(dx, dy, step: 3).0
        if m < best.2 { best = (dx, dy, m) }
    } }
    return ["mean": (mean * 100).rounded() / 100, "over40": (over * 1000).rounded() / 10,
            "bestShiftPt": [Double(best.0) / s, Double(best.1) / s],
            "meanAtBestShift": (score(best.0, best.1, step: 1).0 * 100).rounded() / 100]
}

let args = CommandLine.arguments
switch args.count > 1 ? args[1] : "" {
case "crop":
    let img = load(args[2]); let s = 2.0
    let c = crop(img, Int(Double(args[3])! * s), Int(Double(args[4])! * s), Int(Double(args[5])! * s), Int(Double(args[6])! * s))
    save(zoom(c, args.count > 8 ? Int(args[8])! : 1), args[7])
case "pixel":
    let img = load(args[2]); let p = img.at(Int(Double(args[3])! * 2), Int(Double(args[4])! * 2))
    print(String(format: "#%02X%02X%02X a=%d", p.0, p.1, p.2, p.3))
case "ink":
    // imgtool ink <in.png> x y w h: background and strongest ink colour in the box.
    let img = load(args[2]); let s = 2.0
    let r = Rect(x: Double(args[3])!, y: Double(args[4])!, w: Double(args[5])!, h: Double(args[6])!)
    let x0 = Int(r.x * s), y0 = Int(r.y * s), x1 = Int((r.x + r.w) * s), y1 = Int((r.y + r.h) * s)
    let bg = background(img, x0, y0, x1, y1)
    var best = (0, 0, 0, 0), bd = -1
    for y in y0..<y1 { for x in x0..<x1 {
        let p = img.at(x, y); let d = abs(p.0 - bg.0) + abs(p.1 - bg.1) + abs(p.2 - bg.2)
        if d > bd { bd = d; best = p }
    } }
    print(String(format: "bg #%02X%02X%02X ink #%02X%02X%02X", bg.0, bg.1, bg.2, best.0, best.1, best.2),
          inkBox(img, r, s, 30) ?? [:])
case "runs":
    // imgtool runs <in.png> y x0 x1 [thr]: runs of pixels that differ from the colour
    // at x0 along the row y (edges of buttons, fields, pills), in points.
    let img = load(args[2]); let s = 2.0
    let y = Int(Double(args[3])! * s), x0 = Int(Double(args[4])! * s), x1 = Int(Double(args[5])! * s)
    let thr = args.count > 6 ? Int(args[6])! : 6
    let bg = img.at(x0, y)
    var out: [String] = [], start = -1
    for x in x0...x1 {
        let p = img.at(min(x, img.w - 1), y)
        let d = max(abs(p.0 - bg.0), abs(p.1 - bg.1), abs(p.2 - bg.2))
        if d > thr && start < 0 { start = x }
        if (d <= thr || x == x1) && start >= 0 { out.append(String(format: "%.1f-%.1f", Double(start) / s, Double(x) / s)); start = -1 }
    }
    print(out.joined(separator: " "))
case "compare":
    let a = flatten(load(args[2])), b = flatten(load(args[3])), prefix = args[4]
    let spec = try! JSONDecoder().decode(Spec.self, from: Data(contentsOf: URL(fileURLWithPath: args[5])))
    let s = spec.scale
    let w = max(a.w, b.w), h = max(a.h, b.h)
    // Side by side with a 16 px gutter.
    var sbs = Img(w: w * 2 + 16, h: h, px: [UInt8](repeating: 128, count: (w * 2 + 16) * h * 4))
    for (img, ox) in [(a, 0), (b, w + 16)] {
        for y in 0..<img.h { for x in 0..<img.w {
            let sIdx = (y * img.w + x) * 4, d = (y * sbs.w + x + ox) * 4
            for c in 0..<4 { sbs.px[d + c] = img.px[sIdx + c] }
        } }
    }
    save(sbs, prefix + "-sbs.png")
    var diff = Img(w: w, h: h, px: [UInt8](repeating: 255, count: w * h * 4))
    var over = Img(w: w, h: h, px: [UInt8](repeating: 255, count: w * h * 4))
    for y in 0..<min(a.h, b.h) { for x in 0..<min(a.w, b.w) {
        let p = a.at(x, y), q = b.at(x, y), i = (y * w + x) * 4
        let d = min(255, ((abs(p.0 - q.0) + abs(p.1 - q.1) + abs(p.2 - q.2)) / 3) * 3)
        // Diff: white = equal, dark red = different.
        diff.px[i] = UInt8(255 - d / 3); diff.px[i + 1] = UInt8(255 - d); diff.px[i + 2] = UInt8(255 - d)
        // Overlay: darkness of the reference in red/blue, of ours in green.
        let la = lum(p), lb = lum(q)
        over.px[i] = UInt8(lb); over.px[i + 1] = UInt8(la); over.px[i + 2] = UInt8(lb)
        diff.px[i + 3] = 255; over.px[i + 3] = 255
    } }
    save(diff, prefix + "-diff.png")
    save(over, prefix + "-overlay.png")
    var report: [String: Any] = ["size": ["ref": [a.w, a.h], "ours": [b.w, b.h]]]
    var regions: [[String: Any]] = []
    for r in spec.regions { var st = regionStats(a, b, r.rect, s); st["name"] = r.name; regions.append(st) }
    report["regions"] = regions
    var probes: [[String: Any]] = []
    for p in spec.probes {
        let thr = p.threshold ?? 30
        let ra = inkBox(a, p.rect, s, thr), rb = inkBox(b, p.rect, s, thr)
        var e: [String: Any] = ["name": p.name]
        if let ra { e["ref"] = ra }
        if let rb { e["ours"] = rb }
        if let ra, let rb {
            e["dx"] = rb["x"]! - ra["x"]!; e["dy"] = rb["y"]! - ra["y"]!
            e["dw"] = rb["w"]! - ra["w"]!; e["dh"] = rb["h"]! - ra["h"]!
        }
        probes.append(e)
    }
    report["probes"] = probes
    let data = try! JSONSerialization.data(withJSONObject: report, options: [.prettyPrinted, .sortedKeys])
    print(String(data: data, encoding: .utf8)!)
default:
    print("usage: imgtool crop|pixel|compare …")
    exit(2)
}
