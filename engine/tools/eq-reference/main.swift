import Foundation
func g(_ d: Double) -> String { let s = String(format: "%.17g", d); return s.contains(".") || s.contains("e") ? s : s + ".0" }
func gf(_ f: Float) -> String { let s = String(format: "%.9g", Double(f)); return s.contains(".") || s.contains("e") ? s : s + ".0" }
let presets: [(String, EQPreset)] = [("base", .base), ("bass_boost", .bassBoost), ("warm", .warm), ("ambient", .ambient)]
func autoPreamp(_ p: EQPreset) -> Double {
    var flat = p; flat.preampDB = 0
    let peak = EQMath.logFrequencies(count: 400).map { EQMath.responseDB(flat, at: $0) }.max() ?? 0
    return -(max(peak, 0) * 10).rounded(.up) / 10
}
var out = "// Generated from CoreKit Equalizer.swift (swiftc, engine/tools/eq-reference/run.sh). Do not edit by hand.\n"
out += "#[test]\n#[allow(clippy::excessive_precision, clippy::unreadable_literal)]\nfn swift_reference() {\n"
out += "    let presets = [EqPreset::base(), EqPreset::bass_boost(), EqPreset::warm(), EqPreset::ambient()];\n"
out += "    let close = |a: f64, b: f64, what: &str| assert!((a - b).abs() <= 1e-12 * b.abs().max(1.0), \"{what}: rust {a:e} swift {b:e}\");\n"
for (pi, (_, p)) in presets.enumerated() {
    for sr in [44_100.0, 48_000.0] {
        for (bi, band) in p.bands.enumerated() {
            let k = EQMath.coefficients(band, sampleRate: sr)
            out += "    { let k = coefficients(&presets[\(pi)].bands[\(bi)], \(g(sr))); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([\(g(k.b0)), \(g(k.b1)), \(g(k.b2)), \(g(k.a1)), \(g(k.a2))]) { close(a, b, \"coef p\(pi) b\(bi) sr\(Int(sr))\"); } }\n"
        }
        for f in [20.0, 65.0, 100.0, 440.0, 1000.0, 3000.0, 9000.0, 15000.0, 20000.0] {
            out += "    close(response_db(&presets[\(pi)], \(g(f)), \(g(sr))), \(g(EQMath.responseDB(p, at: f, sampleRate: sr))), \"resp p\(pi) f\(Int(f)) sr\(Int(sr))\");\n"
        }
    }
    out += "    assert_eq!(presets[\(pi)].auto_preamp_db(), \(g(autoPreamp(p))), \"auto preamp p\(pi)\");\n"
    // DSP: deterministic pseudo-noise through the cascade, 256-frame blocks.
    let c = BiquadCascade(sampleRate: 44_100)
    c.configure(p)
    var buf = (0..<2048).map { i in Float(sin(Double(i) * 0.37) * 0.5 + sin(Double(i) * 0.011) * 0.4) }
    buf.withUnsafeMutableBufferPointer { b in var o = 0; while o < 2048 { c.process(b.baseAddress! + o, frames: 256, channel: 1); o += 256 } }
    let picks = [0, 1, 255, 256, 1000, 2047]
    out += "    { let mut c = BiquadCascade::new(44_100.0); c.configure(&presets[\(pi)]); let mut buf: Vec<f32> = (0..2048).map(|i| ((i as f64 * 0.37).sin() * 0.5 + (i as f64 * 0.011).sin() * 0.4) as f32).collect(); for b in buf.chunks_mut(256) { c.process(b, 1); }\n"
    out += "      for (i, v) in [\(picks.map { "(\($0), \(gf(buf[$0]))f32)" }.joined(separator: ", "))] { assert_eq!(buf[i], v, \"dsp p\(pi) sample {i}\"); } }\n"
}
out += "}\n"
print(out, terminator: "")
