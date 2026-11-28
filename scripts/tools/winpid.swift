// Prints the window number of a process's main window (for `screencapture -l`): its
// largest normal-layer window, since a focused app can also own small helper windows.
import CoreGraphics
let pid = Int32(CommandLine.arguments[1])!
let list = CGWindowListCopyWindowInfo([.optionAll], kCGNullWindowID) as! [[String: Any]]
var best: (area: Double, number: Any)?
for w in list where (w[kCGWindowOwnerPID as String] as? Int32) == pid && (w[kCGWindowLayer as String] as? Int) == 0 {
    let b = w[kCGWindowBounds as String] as? [String: Any] ?? [:]
    guard let h = b["Height"] as? Double, let wd = b["Width"] as? Double, h > 300 else { continue }
    if best == nil || wd * h > best!.area { best = (wd * h, w[kCGWindowNumber as String]!) }
}
if let best { print(best.number) }
