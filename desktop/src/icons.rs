//! Icon resolution for the `Icons.lookup` global: the SF Symbol renders, with the Lucide
//! SVGs (matched to the SF weight and size, design/icons.json) as the stand-in for a
//! symbol nobody rendered.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use slint::Image;

use crate::IconInfo;

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/embedded_icons.rs"));
}

/// The sidebar's large symbol scale relative to medium (icons.json howToSize).
const LARGE_SCALE: f32 = 1.29;

#[derive(Deserialize)]
struct Manifest {
    images: HashMap<String, SfImage>,
}

#[derive(Deserialize)]
struct SfImage {
    files: Vec<String>,
    #[serde(rename = "imageSize")]
    image_size: Size,
    #[serde(rename = "alignmentRect")]
    alignment_rect: Rect,
}

#[derive(Deserialize, Clone, Copy)]
struct Size {
    w: f32,
    h: f32,
}

#[derive(Deserialize, Clone, Copy)]
struct Rect {
    x: f32,
    w: f32,
}

#[derive(Deserialize)]
struct IconMap {
    #[serde(rename = "strokeForWeight")]
    stroke_for_weight: HashMap<String, f32>,
    #[serde(rename = "lucideBoxPerPoint")]
    box_per_point: HashMap<String, f32>,
    symbols: HashMap<String, Symbol>,
}

#[derive(Deserialize)]
struct Symbol {
    lucide: Option<String>,
    #[serde(default)]
    fill: bool,
    #[serde(default)]
    note: String,
}

/// Ink of a Lucide icon drawn in the icons.json box comes out ~13 % larger than the SF
/// symbol's for closed shapes (square, heart, circles; the box factor was calibrated on
/// `plus` only). Measured against the SF captures: the Lucide stand-in uses 0.88 of the
/// box, with the stroke scaled back so its width in points is unchanged (not for the
/// large sidebar scale, which matches as is).
const LUCIDE_BOX_CORRECTION: f32 = 0.88;

/// The drawable elements of a Lucide SVG (`<path …/>`, `<circle …/>`, …).
fn svg_elements(svg: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = svg;
    while let Some(start) = rest.find('<') {
        let tail = &rest[start..];
        let tag = tail[1..].split(|c: char| c.is_whitespace() || c == '>' || c == '/').next().unwrap_or("");
        if !matches!(tag, "path" | "circle" | "rect" | "polygon" | "polyline" | "line" | "ellipse") {
            rest = &tail[1..];
            continue;
        }
        let Some(end) = tail.find("/>") else { break };
        out.push(tail[..end + 2].to_string());
        rest = &tail[end + 2..];
    }
    out
}

fn is_closed(el: &str) -> bool {
    el.starts_with("<circle")
        || el.starts_with("<rect")
        || el.starts_with("<polygon")
        || el.starts_with("<ellipse")
        || el.split("d=\"").nth(1).is_some_and(|d| d.split('"').next().unwrap_or("").contains(['z', 'Z']))
}

fn with_attrs(el: &str, attrs: &str) -> String {
    format!("{} {attrs}/>", el.trim_end_matches("/>").trim_end())
}

/// SVG for an SF `.fill` symbol: the first shape filled; later shapes knocked out of it
/// when SF knocks them out (icons.json note), filled when closed, stroked otherwise.
fn filled_svg(elements: &[String], stroke: f32, knock_out: bool) -> String {
    let head = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"#000\" stroke-width=\"{stroke:.2}\" stroke-linecap=\"round\" stroke-linejoin=\"round\">"
    );
    let mut body = String::new();
    let Some((first, others)) = elements.split_first() else { return head + "</svg>" };
    if knock_out && !others.is_empty() {
        body.push_str("<defs><mask id=\"k\" maskUnits=\"userSpaceOnUse\" x=\"-2\" y=\"-2\" width=\"28\" height=\"28\"><rect x=\"-2\" y=\"-2\" width=\"28\" height=\"28\" fill=\"#fff\" stroke=\"none\"/>");
        for o in others {
            body.push_str(&with_attrs(o, "fill=\"none\" stroke=\"#000\""));
        }
        body.push_str("</mask></defs>");
        body.push_str(&format!("<g mask=\"url(#k)\">{}</g>", with_attrs(first, "fill=\"#000\"")));
    } else {
        body.push_str(&with_attrs(first, "fill=\"#000\""));
        for o in others {
            body.push_str(&if is_closed(o) { with_attrs(o, "fill=\"#000\"") } else { o.clone() });
        }
    }
    head + &body + "</svg>"
}

/// How far to move an icon drawn centred in its `side` square so that the centre of its ink
/// (the stroked bounding box, from usvg) lands on the square's centre.
fn ink_offset(svg: &[u8], side: f32) -> (f32, f32) {
    let Ok(tree) = resvg::usvg::Tree::from_data(svg, &resvg::usvg::Options::default()) else { return (0.0, 0.0) };
    let b = tree.root().abs_stroke_bounding_box();
    let scale = side / tree.size().width();
    (side / 2.0 - (b.x() + b.width() / 2.0) * scale, side / 2.0 - (b.y() + b.height() / 2.0) * scale)
}

pub struct IconProvider {
    sf_dir: PathBuf,
    manifest: Option<Manifest>,
    map: IconMap,
    cache: RefCell<HashMap<String, IconInfo>>,
    warned: RefCell<std::collections::HashSet<String>>,
}

/// "13" / "13.6" / "5.04", as the manifest keys spell sizes.
fn size_key(size: f32) -> String {
    let s = format!("{:.2}", size);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_string()
}

impl IconProvider {
    /// `sf_dir`: the SF Symbol renders (the repository's, or a bundle's); None reads
    /// nothing and every icon falls to its Lucide stand-in.
    pub fn new(sf_dir: Option<&Path>) -> Self {
        let manifest = sf_dir
            .and_then(|d| std::fs::read_to_string(d.join("manifest.json")).ok())
            .and_then(|s| serde_json::from_str::<Manifest>(&s).ok());
        let map: IconMap = serde_json::from_str(embedded::ICONS_JSON).expect("design/icons.json");
        IconProvider {
            sf_dir: sf_dir.map(Path::to_path_buf).unwrap_or_default(),
            manifest,
            map,
            cache: RefCell::new(HashMap::new()),
            warned: RefCell::new(Default::default()),
        }
    }

    pub fn has_sf_symbols(&self) -> bool {
        self.manifest.is_some()
    }

    pub fn lookup(&self, name: &str, size: f32, weight: &str, large: bool) -> IconInfo {
        let key = format!("{name}@{}-{weight}{}", size_key(size), if large { "-large" } else { "" });
        if let Some(hit) = self.cache.borrow().get(&key) {
            return hit.clone();
        }
        let info = self
            .sf(name, size, weight, large)
            .or_else(|| self.lucide(name, size, weight, large))
            .unwrap_or_else(|| {
                // "" is no symbol (a text-only button), not a missing one.
                if !name.is_empty() && self.warned.borrow_mut().insert(name.to_string()) {
                    swiftcloud_core::diag!("[icons] no icon for {name}");
                }
                IconInfo {
                    image: Image::default(),
                    width: 0.0,
                    height: 0.0,
                    layout_width: 0.0,
                    dx: 0.0,
                    dy: 0.0,
                    found: false,
                }
            });
        self.cache.borrow_mut().insert(key, info.clone());
        info
    }

    fn sf(&self, name: &str, size: f32, weight: &str, large: bool) -> Option<IconInfo> {
        let manifest = self.manifest.as_ref()?;
        let suffix = format!("-{weight}{}", if large { "-large" } else { "" });
        let key = format!("{name}@{}{suffix}", size_key(size));
        // The exact size, else the nearest render of the same symbol and weight, scaled: a
        // size nobody rendered yet still draws the SF symbol rather than its Lucide stand-in.
        let (entry, scale) = match manifest.images.get(&key) {
            Some(entry) => (entry, 1.0),
            None => {
                let prefix = format!("{name}@");
                let nearest = manifest
                    .images
                    .iter()
                    .filter_map(|(k, e)| {
                        let at = k.strip_prefix(&prefix)?.strip_suffix(&suffix)?.parse::<f32>().ok()?;
                        Some((at, e))
                    })
                    .min_by(|a, b| (a.0 - size).abs().total_cmp(&(b.0 - size).abs()));
                let Some((at, entry)) = nearest else {
                    if self.warned.borrow_mut().insert(key.clone()) {
                        swiftcloud_core::diag!(
                            "[icons] SF render {key} missing; using Lucide (run design/tools/refresh.sh)"
                        );
                    }
                    return None;
                };
                (entry, size / at)
            }
        };
        // Prefer the @2x file (Retina); Slint scales it to the point size.
        let file = entry.files.iter().find(|f| f.contains("@2x")).or(entry.files.first())?;
        let image = Image::load_from_path(&self.sf_dir.join(file)).ok()?;
        Some(IconInfo {
            image,
            width: entry.image_size.w * scale,
            height: entry.image_size.h * scale,
            layout_width: entry.alignment_rect.w * scale,
            // SwiftUI puts the alignment rect in the slot, so the image's left edge sits
            // at the slot's (less the rect's own x), not centred on it.
            dx: ((entry.image_size.w - entry.alignment_rect.w) / 2.0 - entry.alignment_rect.x) * scale,
            dy: 0.0,
            found: true,
        })
    }

    fn lucide(&self, name: &str, size: f32, weight: &str, large: bool) -> Option<IconInfo> {
        let sym = self.map.symbols.get(name);
        let lucide = sym.and_then(|s| s.lucide.as_deref()).unwrap_or(name);
        let (_, bytes) = embedded::LUCIDE.iter().find(|(n, _)| *n == lucide)?;
        let per_pt = self.map.box_per_point.get(weight).copied().unwrap_or(1.234);
        // The large (sidebar) scale already lands on the SF ink size without the correction.
        let correction = if large { 1.0 } else { LUCIDE_BOX_CORRECTION };
        let side = size * per_pt * if large { LARGE_SCALE } else { 1.0 } * correction;
        let stroke = self.map.stroke_for_weight.get(weight).copied().unwrap_or(1.65) / correction;
        let source = String::from_utf8_lossy(bytes);
        let svg = if sym.is_some_and(|s| s.fill) {
            let knock = sym.is_some_and(|s| s.note.contains("knock"));
            filled_svg(&svg_elements(&source), stroke, knock)
        } else {
            source
                .replace("stroke-width=\"2\"", &format!("stroke-width=\"{stroke:.2}\""))
                .replace("currentColor", "#000")
        };
        let image = Image::load_from_svg_data(svg.as_bytes()).ok()?;
        // Lucide draws its ink anywhere in the 24 box (send leans, rotate-cw's arrow head
        // pokes one side); SF symbols are drawn to centre in their alignment rect. The
        // offset that centres the ink's box on the slot is what `Icon.optical` applies.
        let (dx, dy) = ink_offset(svg.as_bytes(), side);
        Some(IconInfo { image, width: side, height: side, layout_width: side, dx, dy, found: true })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lucide's ink offsets (what `Icon.optical` applies): symmetric shapes need none, a
    /// triangle's box leans, and a glyph's ink centre is never moved off its own box.
    #[test]
    fn ink_offsets() {
        let p = IconProvider::new(None);
        let get = |n: &str| p.lookup(n, 13.0, "regular", false);
        for centred in
            ["plus", "arrow.clockwise", "arrow.down.circle", "ellipsis", "paperplane.fill", "magnifyingglass"]
        {
            let i = get(centred);
            assert!(i.found && i.dx.abs() < 0.1 && i.dy.abs() < 0.1, "{centred}: {} {}", i.dx, i.dy);
        }
        // The play triangle's ink box runs from unit 6 to 20 of the 24-unit box: its centre
        // is one unit right of the box centre, which is 0.59 pt at the 14.1 pt box.
        let play = get("play.fill");
        assert!((play.dx + 0.59).abs() < 0.05, "{}", play.dx);
        // A missing icon is no offset.
        assert_eq!((get("no.such.symbol").dx, get("no.such.symbol").dy), (0.0, 0.0));
    }

    #[test]
    fn fill_svg() {
        let (_, bytes) = embedded::LUCIDE.iter().find(|(n, _)| *n == "play").unwrap();
        let els = svg_elements(&String::from_utf8_lossy(bytes));
        println!("{}", filled_svg(&els, 2.0, false));
        let (_, bytes) = embedded::LUCIDE.iter().find(|(n, _)| *n == "circle-arrow-down").unwrap();
        println!("{}", filled_svg(&svg_elements(&String::from_utf8_lossy(bytes)), 2.0, true));
    }
}
