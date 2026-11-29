//! The colour arithmetic of Settings › Appearance: parsing, luminance, and the two rules
//! that keep the window readable whatever is chosen.
//!
//! Text follows the look (light or dark), never the background, so the background gives
//! way: in the dark look a page colour is mixed toward black until white text reads on it,
//! in the light look toward white until black text does (`readable_page`). The hue stays;
//! only the lightness moves, and only as far as needed. An accent that would vanish on the
//! page moves the other way (`visible_on`).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

pub const BLACK: Rgb = Rgb(0, 0, 0);
pub const WHITE: Rgb = Rgb(255, 255, 255);
/// Text and symbols on a light accent.
pub const INK: Rgb = Rgb(0x1a, 0x1a, 0x1a);

/// The lightest a page may be under white text, and the darkest under black text
/// (relative luminance). The secondary text (half-transparent) still reads at these.
pub const DARK_PAGE_MAX: f32 = 0.10;
pub const LIGHT_PAGE_MIN: f32 = 0.66;
/// Above this an accent takes dark text. SoundCloud's orange (0.28) keeps the Mac app's
/// white, as do the system's blue and red.
const LIGHT_ACCENT: f32 = 0.36;
/// The least an accent must differ from the page (an accent is mostly shapes, not text).
const ACCENT_CONTRAST: f32 = 1.7;

impl Rgb {
    /// `#RRGGBB` (the `#` is optional); `short` also takes `#RGB`.
    pub fn parse(text: &str, short: bool) -> Option<Rgb> {
        let t = text.trim();
        let t = t.strip_prefix('#').unwrap_or(t);
        if !t.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let v = u32::from_str_radix(t, 16).ok()?;
        match t.len() {
            6 => Some(Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)),
            3 if short => {
                let d = |shift: u32| ((v >> shift) & 0xf) as u8 * 17;
                Some(Rgb(d(8), d(4), d(0)))
            }
            _ => None,
        }
    }

    pub fn hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.0, self.1, self.2)
    }

    pub fn slint(self) -> slint::Color {
        slint::Color::from_rgb_u8(self.0, self.1, self.2)
    }

    /// `self` with `t` (0…1) of `other` over it.
    pub fn mix(self, other: Rgb, t: f32) -> Rgb {
        let m = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
        Rgb(m(self.0, other.0), m(self.1, other.1), m(self.2, other.2))
    }

    /// WCAG relative luminance.
    pub fn luminance(self) -> f32 {
        let l = |c: u8| {
            let c = f32::from(c) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * l(self.0) + 0.7152 * l(self.1) + 0.0722 * l(self.2)
    }

    /// WCAG contrast ratio (1…21).
    pub fn contrast(self, other: Rgb) -> f32 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

/// `color` mixed toward `to` in steps until `done` (or all the way): how much it took.
fn mixed_until(color: Rgb, to: Rgb, done: impl Fn(Rgb) -> bool) -> f32 {
    (0..=50).map(|i| i as f32 / 50.0).find(|&t| done(color.mix(to, t))).unwrap_or(1.0)
}

fn page_reads(color: Rgb, dark: bool) -> bool {
    let l = color.luminance();
    if dark {
        l <= DARK_PAGE_MAX
    } else {
        l >= LIGHT_PAGE_MIN
    }
}

/// How much of the look's end of the scale (black or white) `color` needs over it before
/// the look's text reads on it.
pub fn needed_dim(color: Rgb, dark: bool) -> f32 {
    mixed_until(color, if dark { BLACK } else { WHITE }, |c| page_reads(c, dark))
}

/// The page a chosen colour gives in this look. Darkening keeps the hue by itself; for the
/// light look a colour is first brightened as far as it goes (a navy becomes a blue, not a
/// grey) and only then paled.
pub fn readable_page(color: Rgb, dark: bool) -> Rgb {
    if dark || page_reads(color, dark) {
        return color.mix(BLACK, if dark { needed_dim(color, true) } else { 0.0 });
    }
    let most = color.0.max(color.1).max(color.2);
    if most == 0 {
        return WHITE;
    }
    let up = |c: u8| (u32::from(c) * 255 / u32::from(most)) as u8;
    let bright = Rgb(up(color.0), up(color.1), up(color.2));
    let t = mixed_until(color, bright, |c| page_reads(c, false));
    let lifted = color.mix(bright, t);
    // A page, not a highlighter: paler still than it has to be.
    lifted.mix(WHITE, needed_dim(lifted, false)).mix(WHITE, 0.45)
}

/// The accent as it is drawn on `page`: itself unless it would vanish there.
pub fn visible_on(accent: Rgb, page: Rgb) -> Rgb {
    let to = if page.luminance() < 0.18 { WHITE } else { BLACK };
    accent.mix(to, mixed_until(accent, to, |c| c.contrast(page) >= ACCENT_CONTRAST))
}

/// Text and symbols on an accent fill.
pub fn on_accent(accent: Rgb) -> Rgb {
    if accent.luminance() > LIGHT_ACCENT {
        INK
    } else {
        WHITE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_parse_or_are_refused() {
        assert_eq!(Rgb::parse("#FF5500", false), Some(Rgb(255, 0x55, 0)));
        assert_eq!(Rgb::parse(" 0a84ff ", false), Some(Rgb(0x0a, 0x84, 0xff)));
        assert_eq!(Rgb::parse("#f50", true), Some(Rgb(255, 0x55, 0)));
        for bad in ["", "#", "#f50", "#12345", "#1234567", "#GG0000", "+12345", "red", "#ééé"] {
            assert_eq!(Rgb::parse(bad, false), None, "{bad}");
        }
        assert_eq!(Rgb(255, 0x55, 0).hex(), "#FF5500");
    }

    #[test]
    fn luminance_and_contrast_are_the_wcag_ones() {
        assert_eq!((BLACK.luminance(), WHITE.luminance()), (0.0, 1.0));
        assert!((Rgb(255, 0x55, 0).luminance() - 0.278).abs() < 0.005);
        assert!((BLACK.contrast(WHITE) - 21.0).abs() < 0.01);
    }

    #[test]
    fn white_stays_on_orange_and_dark_text_goes_on_light_accents() {
        for dark_enough in ["#FF5500", "#0A84FF", "#A855F7", "#E5383B", "#000000"] {
            assert_eq!(on_accent(Rgb::parse(dark_enough, false).unwrap()), WHITE, "{dark_enough}");
        }
        for light in ["#FFB020", "#4FD1B0", "#FFFFFF", "#FFFF00"] {
            assert_eq!(on_accent(Rgb::parse(light, false).unwrap()), INK, "{light}");
        }
    }

    /// Whatever is chosen, the look's text reads on it: 4.5:1 for the labels.
    #[test]
    fn every_page_colour_ends_up_readable_in_both_looks() {
        for v in (0..=255u32).step_by(51) {
            for w in (0..=255u32).step_by(51) {
                for c in [Rgb(v as u8, w as u8, 128), Rgb(128, v as u8, w as u8), Rgb(v as u8, 0, w as u8)] {
                    let (d, l) = (readable_page(c, true), readable_page(c, false));
                    assert!(d.mix(WHITE, 0.847).contrast(d) >= 4.5, "{} on {}", c.hex(), d.hex());
                    assert!(l.mix(BLACK, 0.847).contrast(l) >= 4.5, "{} on {}", c.hex(), l.hex());
                }
            }
        }
        // A colour that already reads isn't touched.
        assert_eq!(readable_page(Rgb(0x0f, 0x17, 0x30), true), Rgb(0x0f, 0x17, 0x30));
        assert_eq!(readable_page(WHITE, false), WHITE);
    }

    #[test]
    fn an_accent_never_vanishes_into_the_page() {
        assert!(visible_on(BLACK, Rgb(0x27, 0x2c, 0x30)).contrast(Rgb(0x27, 0x2c, 0x30)) >= ACCENT_CONTRAST);
        assert!(visible_on(WHITE, WHITE).contrast(WHITE) >= ACCENT_CONTRAST);
        assert_eq!(visible_on(Rgb(255, 0x55, 0), Rgb(0x27, 0x2c, 0x30)), Rgb(255, 0x55, 0));
        assert_eq!(visible_on(Rgb(255, 0x55, 0), WHITE), Rgb(255, 0x55, 0));
    }
}
