import Foundation

// Prints Foundation's folding (TextQuery's options) of every Unicode scalar on its own and
// of base + mark pairs, as "<input scalars>\t<output scalars>" in hex (run.sh writes it to
// engine/target/swift-fold.tsv). The Rust test `unicode::tests::swift_reference` compares
// `unicode::fold` against it.

func hex(_ s: String) -> String {
    s.unicodeScalars.map { String(format: "%04X", $0.value) }.joined(separator: " ")
}

func fold(_ s: String) -> String {
    s.folding(options: [.caseInsensitive, .diacriticInsensitive, .widthInsensitive], locale: nil)
}

var out = ""
for v in UInt32(0x01)...0x10FFFF {
    guard let scalar = Unicode.Scalar(v) else { continue }   // surrogates
    let s = String(Character(scalar))
    out += "\(hex(s))\t\(hex(fold(s)))\n"
}
// Marks after bases of each kind CF distinguishes (Latin, Greek, Cyrillic, kana,
// Devanagari, Hangul, CJK, emoji, space, NUL).
let bases: [UInt32] = [0x61, 0x45, 0x20, 0x3B1, 0x418, 0x1EB9, 0x304B, 0x915, 0xD55C, 0x65E5, 0x1F44D, 0x0]
let marks: [UInt32] = [0x300, 0x301, 0x308, 0x30A, 0x327, 0x344, 0x3099, 0x93F, 0x902, 0xFE0F, 0x200D, 0x200C,
                       0x1F3FD, 0x20DD, 0x5B4, 0x64E]
let seconds: [UInt32?] = [nil] + marks.prefix(3).map { $0 }
for b in bases {
    for m in marks {
        for m2 in seconds {
            var s = String(Unicode.Scalar(b)!)
            s.unicodeScalars.append(Unicode.Scalar(m)!)
            if let m2 { s.unicodeScalars.append(Unicode.Scalar(m2)!) }
            out += "\(hex(s))\t\(hex(fold(s)))\n"
        }
    }
}
FileHandle.standardOutput.write(Data(out.utf8))
