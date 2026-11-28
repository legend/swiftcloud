// Dumps a process's accessibility tree as JSON: role, subrole, identifier, title,
// description, value and frame (window coordinates, points, origin top-left) of every
// element under its windows. Used for layout measurements of the real app.
//
//   swiftc -O scripts/tools/axdump.swift -o build/tools/axdump
//   build/tools/axdump <pid> [out.json] [--max-depth N]
//
// Needs the Accessibility permission for the calling process (the terminal / agent);
// exits 2 with a message when it isn't granted. Read-only: it never performs actions.
import AppKit
import ApplicationServices

let args = CommandLine.arguments
guard args.count >= 2, let pid = pid_t(args[1]) else {
    FileHandle.standardError.write(Data("usage: axdump <pid> [out.json] [--max-depth N]\n".utf8)); exit(64)
}
let outPath = args.count >= 3 && !args[2].hasPrefix("--") ? args[2] : nil
var maxDepth = 60
if let i = args.firstIndex(of: "--max-depth"), i + 1 < args.count, let n = Int(args[i + 1]) { maxDepth = n }

guard AXIsProcessTrusted() else {
    FileHandle.standardError.write(Data("axdump: accessibility access not granted to this process\n".utf8)); exit(2)
}

let app = AXUIElementCreateApplication(pid)
AXUIElementSetMessagingTimeout(app, 5)

func attr(_ e: AXUIElement, _ name: String) -> CFTypeRef? {
    var v: CFTypeRef?
    return AXUIElementCopyAttributeValue(e, name as CFString, &v) == .success ? v : nil
}
func string(_ e: AXUIElement, _ name: String) -> String? {
    guard let v = attr(e, name) else { return nil }
    if let s = v as? String { return s.isEmpty ? nil : s }
    if let n = v as? NSNumber { return n.stringValue }
    return nil
}
func point(_ e: AXUIElement) -> CGPoint? {
    guard let v = attr(e, kAXPositionAttribute), CFGetTypeID(v) == AXValueGetTypeID() else { return nil }
    var p = CGPoint.zero
    return AXValueGetValue(v as! AXValue, .cgPoint, &p) ? p : nil
}
func size(_ e: AXUIElement) -> CGSize? {
    guard let v = attr(e, kAXSizeAttribute), CFGetTypeID(v) == AXValueGetTypeID() else { return nil }
    var s = CGSize.zero
    return AXValueGetValue(v as! AXValue, .cgSize, &s) ? s : nil
}
func children(_ e: AXUIElement) -> [AXUIElement] {
    (attr(e, kAXChildrenAttribute) as? [AXUIElement]) ?? []
}
func r(_ v: CGFloat) -> Double { (Double(v) * 100).rounded() / 100 }

var count = 0
var skipped = 0
/// The window's bounds in window coordinates: subtrees entirely outside it (the
/// thousands of off-screen rows a SwiftUI List exposes) are skipped, not walked.
var windowBounds = CGRect.infinite
func node(_ e: AXUIElement, origin: CGPoint, depth: Int) -> [String: Any] {
    count += 1
    var d: [String: Any] = [:]
    for (k, a) in [("role", kAXRoleAttribute), ("subrole", kAXSubroleAttribute), ("id", kAXIdentifierAttribute),
                   ("title", kAXTitleAttribute), ("description", kAXDescriptionAttribute),
                   ("help", kAXHelpAttribute), ("roleDescription", kAXRoleDescriptionAttribute)] {
        if let s = string(e, a) { d[k] = s }
    }
    if let v = string(e, kAXValueAttribute) { d["value"] = String(v.prefix(200)) }
    if let p = point(e), let s = size(e) {
        d["frame"] = ["x": r(p.x - origin.x), "y": r(p.y - origin.y), "w": r(s.width), "h": r(s.height)]
    }
    if let enabled = attr(e, kAXEnabledAttribute) as? Bool, !enabled { d["enabled"] = false }
    if depth < maxDepth {
        let kids = children(e).compactMap { c -> [String: Any]? in
            if let p = point(c), let s = size(c),
               !CGRect(x: p.x - origin.x, y: p.y - origin.y, width: s.width, height: s.height).intersects(windowBounds) {
                skipped += 1
                return nil
            }
            return node(c, origin: origin, depth: depth + 1)
        }
        if !kids.isEmpty { d["children"] = kids }
    }
    return d
}

let windows = (attr(app, kAXWindowsAttribute) as? [AXUIElement]) ?? []
var out: [[String: Any]] = []
for w in windows {
    let origin = point(w) ?? .zero
    windowBounds = CGRect(origin: .zero, size: size(w) ?? CGSize(width: 1e6, height: 1e6))
    var n = node(w, origin: origin, depth: 0)
    if let s = size(w) { n["screenFrame"] = ["x": r(origin.x), "y": r(origin.y), "w": r(s.width), "h": r(s.height)] }
    out.append(n)
}
let json = try JSONSerialization.data(withJSONObject: ["pid": Int(pid), "elements": count, "offscreenSkipped": skipped, "windows": out],
                                      options: [.prettyPrinted, .sortedKeys])
if let outPath { try json.write(to: URL(fileURLWithPath: outPath)) } else { FileHandle.standardOutput.write(json) }
FileHandle.standardError.write(Data("axdump: \(count) elements (\(skipped) off-screen skipped) in \(windows.count) window(s)\n".utf8))
