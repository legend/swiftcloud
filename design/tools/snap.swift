// snap <html> <out.png> <width> <height> <scale>: renders a page with WebKit and saves it.
import AppKit
import WebKit

let a = CommandLine.arguments
let (src, out) = (URL(fileURLWithPath: a[1]), URL(fileURLWithPath: a[2]))
let (w, h, scale) = (Double(a[3])!, Double(a[4])!, Double(a[5])!)

class Delegate: NSObject, WKNavigationDelegate {
    func webView(_ web: WKWebView, didFinish _: WKNavigation!) {
        // Fonts and the dot's script settle first.
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) {
            let cfg = WKSnapshotConfiguration()
            cfg.rect = CGRect(x: 0, y: 0, width: w, height: h)
            cfg.snapshotWidth = NSNumber(value: w * scale / (NSScreen.main?.backingScaleFactor ?? 1))
            web.takeSnapshot(with: cfg) { img, err in
                guard let img, let cg = img.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
                    print("failed: \(String(describing: err))"); exit(1)
                }
                let rep = NSBitmapImageRep(cgImage: cg)
                try! rep.representation(using: .png, properties: [:])!.write(to: out)
                print("wrote \(rep.pixelsWide)x\(rep.pixelsHigh)")
                exit(0)
            }
        }
    }
}

let app = NSApplication.shared
let web = WKWebView(frame: CGRect(x: 0, y: 0, width: w, height: h))
let d = Delegate()
web.navigationDelegate = d
web.loadFileURL(src, allowingReadAccessTo: URL(fileURLWithPath: "/"))
DispatchQueue.main.asyncAfter(deadline: .now() + 20) { print("timed out"); exit(2) }
app.run()
