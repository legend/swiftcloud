//! The picture themes' backgrounds: drawn here, not shipped as files. Each is a few lines of
//! arithmetic over a 1920 x 1200 picture, which then goes the way of any chosen picture
//! (fitted to the window, blurred, dimmed until the text reads).

use image::RgbImage;

use super::color::Rgb;

pub const SIZE: (u32, u32) = (1920, 1200);

pub struct Scene {
    /// What the settings keep, and the tile's name.
    pub id: &'static str,
    pub name: &'static str,
    pub accent: Rgb,
    art: Art,
}

/// Colours run from the back (or the top) to the front.
enum Art {
    /// Long soft folds across the picture: (edge, depth) of each.
    Folds { sky: [Rgb; 2], folds: &'static [(Rgb, Rgb)], lean: f32, seed: f32 },
    /// Curtains of light over a starry night.
    Aurora { sky: [Rgb; 2], light: [Rgb; 3] },
    /// Clouds of gas among stars.
    Nebula { deep: Rgb, gas: [Rgb; 3] },
    /// Ridges one behind the other, hazier with the distance.
    Ridges { sky: [Rgb; 3], far: Rgb, near: Rgb, sun: Rgb },
    /// Large out-of-focus lights.
    Glow { base: Rgb, lights: &'static [(f32, f32, f32, Rgb)] },
}

const fn c(v: u32) -> Rgb {
    Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub static SCENES: [Scene; 7] = [
    Scene {
        id: "drift",
        name: "Drift",
        accent: c(0x4fc3d9),
        art: Art::Folds {
            sky: [c(0x4a3f86), c(0x1c2260)],
            folds: &[
                (c(0x5b4a9c), c(0x22246a)),
                (c(0xb3565e), c(0x43223f)),
                (c(0x8c4a3c), c(0x35201f)),
                (c(0x3f7a5c), c(0x0c2a22)),
                (c(0x8fa04a), c(0x1d3320)),
                (c(0x6f8a3a), c(0x1a2a14)),
            ],
            lean: 0.42,
            seed: 1.7,
        },
    },
    Scene {
        id: "aurora",
        name: "Aurora",
        accent: c(0x4fe0a0),
        art: Art::Aurora { sky: [c(0x050b1f), c(0x0e2b3a)], light: [c(0x35e08c), c(0x2bb7c9), c(0x8a4fe0)] },
    },
    Scene {
        id: "nebula",
        name: "Nebula",
        accent: c(0xd07bff),
        art: Art::Nebula { deep: c(0x0a0718), gas: [c(0x5a2a9c), c(0xc0387f), c(0x2f6fd0)] },
    },
    Scene {
        id: "ridge",
        name: "Ridge",
        accent: c(0xffa14f),
        art: Art::Ridges {
            sky: [c(0x2b2350), c(0xa4485a), c(0xf0a060)],
            far: c(0x8a4a66),
            near: c(0x120f20),
            sun: c(0xd08a64),
        },
    },
    Scene {
        id: "ember",
        name: "Ember",
        accent: c(0xff6a3d),
        art: Art::Folds {
            sky: [c(0x2a0d18), c(0x14060c)],
            folds: &[
                (c(0x7a1f2c), c(0x2a0a14)),
                (c(0xd0412a), c(0x4a1016)),
                (c(0xf08a3a), c(0x6a1c16)),
                (c(0xb8342c), c(0x300a12)),
                (c(0x5a1420), c(0x12050a)),
            ],
            lean: -0.30,
            seed: 5.1,
        },
    },
    Scene {
        id: "lagoon",
        name: "Lagoon",
        accent: c(0x39c6ff),
        art: Art::Folds {
            sky: [c(0x1f6f9c), c(0x0c2f58)],
            folds: &[
                (c(0x3aa7c9), c(0x114a7c)),
                (c(0x59d0c8), c(0x12607c)),
                (c(0x2a8ab8), c(0x0b3560)),
                (c(0x1c5f9a), c(0x081f44)),
                (c(0x123f74), c(0x050f2a)),
            ],
            lean: 0.16,
            seed: 9.4,
        },
    },
    Scene {
        id: "bloom",
        name: "Bloom",
        accent: c(0xff7fb4),
        art: Art::Glow {
            base: c(0x1c1030),
            lights: &[
                (0.12, 0.18, 0.55, c(0x7a3cff)),
                (0.82, 0.10, 0.50, c(0xff4f9a)),
                (0.62, 0.72, 0.60, c(0xff8a5c)),
                (0.18, 0.92, 0.50, c(0x2f7fff)),
                (0.98, 0.88, 0.38, c(0xc03cff)),
            ],
        },
    },
];

pub fn find(id: &str) -> Option<&'static Scene> {
    SCENES.iter().find(|s| s.id == id)
}

/// A light of its own in linear steps: colours mix as floats, rounded once at the end.
type V = [f32; 3];

fn v(c: Rgb) -> V {
    [f32::from(c.0), f32::from(c.1), f32::from(c.2)]
}

fn mix(a: V, b: V, t: f32) -> V {
    let t = t.clamp(0.0, 1.0);
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn add(a: V, b: V, k: f32) -> V {
    // Screen: light over light never clips.
    let one = |x: f32, y: f32| 255.0 - (255.0 - x) * (255.0 - y * k.clamp(0.0, 1.0)) / 255.0;
    [one(a[0], b[0]), one(a[1], b[1]), one(a[2], b[2])]
}

fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn hash(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77);
    h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
    h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
    ((h ^ (h >> 15)) & 0xFF_FFFF) as f32 / 0xFF_FFFF as f32
}

fn noise(x: f32, y: f32) -> f32 {
    let (fx, fy) = (x.floor(), y.floor());
    let (ix, iy) = (fx as i32, fy as i32);
    let (u, w) = (smooth(0.0, 1.0, x - fx), smooth(0.0, 1.0, y - fy));
    let top = hash(ix, iy) + (hash(ix + 1, iy) - hash(ix, iy)) * u;
    let bottom = hash(ix, iy + 1) + (hash(ix + 1, iy + 1) - hash(ix, iy + 1)) * u;
    top + (bottom - top) * w
}

fn fbm(x: f32, y: f32, octaves: u32) -> f32 {
    let (mut sum, mut amp, mut f) = (0.0, 0.5, 1.0);
    for i in 0..octaves {
        sum += amp * noise(x * f + 17.0 * i as f32, y * f - 9.0 * i as f32);
        amp *= 0.5;
        f *= 2.03;
    }
    sum
}

/// A sparse star field: how bright the sky's point (in pixels of the full picture) is.
fn star(x: f32, y: f32) -> f32 {
    let cell = 22.0;
    let (cx, cy) = ((x / cell).floor() as i32, (y / cell).floor() as i32);
    let h = hash(cx, cy);
    if h < 0.86 {
        return 0.0;
    }
    let (sx, sy) =
        ((cx as f32 + 0.2 + 0.6 * hash(cx + 91, cy)) * cell, (cy as f32 + 0.2 + 0.6 * hash(cx, cy + 57)) * cell);
    let r = 0.7 + 1.1 * hash(cx + 13, cy + 29);
    let d = ((x - sx).powi(2) + (y - sy).powi(2)).sqrt();
    smooth(r + 0.8, r * 0.2, d) * (h - 0.86) / 0.14
}

impl Art {
    /// The colour at `x`, `y` (0…1 each, `x` across 1.6).
    fn at(&self, x: f32, y: f32) -> V {
        let wide = x * 1.6;
        match self {
            Art::Folds { sky, folds, lean, seed } => {
                let mut out = mix(v(sky[0]), v(sky[1]), y * 0.8 + x * 0.4);
                let n = folds.len() as f32;
                for (i, (edge, depth)) in folds.iter().enumerate() {
                    let k = i as f32;
                    let line = 0.02
                        + (k + 0.4) / n * 0.95
                        + lean * (x - 0.5) * (1.0 - 0.35 * k / n)
                        + 0.10 * (wide * (1.5 + 0.23 * k) + seed + k * 1.9).sin()
                        + 0.045 * (wide * (3.1 - 0.2 * k) - seed * 2.0 + k * 0.7).sin();
                    let under = y - line;
                    if under <= -0.004 {
                        continue;
                    }
                    // Lit along the edge, sinking into its own shade; a fold further in.
                    let body = smooth(0.0, 0.42, under);
                    let sheen = 0.5 + 0.5 * (under * 16.0 + wide * 2.2 + k).sin();
                    let mut col = mix(v(*edge), v(*depth), body);
                    col = mix(col, v(*edge), 0.10 * sheen * (1.0 - body));
                    let cover = smooth(-0.004, 0.004, under);
                    // What it lies over is shaded just above the edge.
                    out = mix(out, col, cover);
                }
                out
            }
            Art::Aurora { sky, light } => {
                let mut out = mix(v(sky[0]), v(sky[1]), y);
                out = add(out, [220.0, 230.0, 255.0], star(x * SIZE.0 as f32, y * SIZE.1 as f32) * (1.0 - y) * 0.9);
                for (i, l) in light.iter().enumerate() {
                    let k = i as f32;
                    let foot = 0.62 - 0.13 * k
                        + 0.10 * (wide * (1.7 + 0.5 * k) + 1.3 * k).sin()
                        + 0.05 * (wide * 4.1 - k * 2.0).sin();
                    let up = foot - y;
                    let rays = 0.55 + 0.45 * noise(wide * 26.0 + k * 40.0, up * 1.5);
                    let veil = fbm(wide * 1.8 + 7.0 * k, 3.0 * k, 3);
                    let glow = smooth(-0.02, 0.05, up) * (-up.max(0.0) * 4.2).exp();
                    out = add(out, v(*l), glow * rays * (0.35 + veil));
                }
                // The ground.
                let hill = 0.86 + 0.035 * (wide * 2.3 + 0.6).sin() + 0.03 * (fbm(wide * 3.0, 5.0, 4) - 0.5);
                mix(out, [4.0, 9.0, 14.0], smooth(-0.004, 0.006, y - hill))
            }
            Art::Nebula { deep, gas } => {
                let warp = fbm(wide * 1.6 + 3.0, y * 1.6, 4);
                let mut out = v(*deep);
                out = add(out, [235.0, 230.0, 255.0], star(x * SIZE.0 as f32, y * SIZE.1 as f32) * 0.95);
                for (i, g) in gas.iter().enumerate() {
                    let k = i as f32;
                    let d = fbm(wide * 1.9 + warp * 1.7 + k * 13.0, y * 2.2 - warp * 1.3 + k * 5.0, 5);
                    out = add(out, v(*g), smooth(0.40, 0.80, d) * 0.95);
                }
                let dust = fbm(wide * 3.2 + 40.0, y * 3.2 + warp, 5);
                mix(out, v(*deep), smooth(0.52, 0.74, dust) * 0.55)
            }
            Art::Ridges { sky, far, near, sun } => {
                let mut out = if y < 0.45 {
                    mix(v(sky[0]), v(sky[1]), y / 0.45)
                } else {
                    mix(v(sky[1]), v(sky[2]), (y - 0.45) / 0.25)
                };
                let d = ((wide - 1.10).powi(2) + (y - 0.47).powi(2)).sqrt();
                out = add(out, v(*sun), (-d * 4.5).exp() * 0.65);
                out = mix(out, v(*sun), smooth(0.062, 0.056, d));
                const N: usize = 6;
                for i in 0..N {
                    let k = i as f32 / (N - 1) as f32;
                    let rough = 1.5 + 1.4 * k;
                    let line =
                        0.50 + 0.42 * k - (0.20 - 0.06 * k) * (fbm(wide * rough + 31.0 * i as f32, 2.0 + k, 6) - 0.28);
                    let under = y - line;
                    let col = mix(v(*far), v(*near), k.powf(0.8));
                    // Haze gathers at the foot of each.
                    let col = mix(col, v(sky[1]), smooth(0.0, 0.20, under) * 0.28 * (1.0 - k));
                    out = mix(out, col, smooth(-0.0015, 0.0015, under));
                }
                out
            }
            Art::Glow { base, lights } => {
                let mut out = v(*base);
                let (wx, wy) = (fbm(wide * 1.3, y * 1.3, 3) - 0.45, fbm(wide * 1.3 + 9.0, y * 1.3, 3) - 0.45);
                for (lx, ly, r, col) in *lights {
                    let d = ((wide - lx * 1.6 + wx * 0.5).powi(2) + (y - ly + wy * 0.5).powi(2)).sqrt();
                    out = add(out, v(*col), smooth(*r * 1.25, 0.0, d) * 0.85);
                }
                out
            }
        }
    }
}

/// The scene at a size of its own shape (the tiles' previews are small).
pub fn draw(scene: &Scene, (w, h): (u32, u32)) -> RgbImage {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8) as u32;
    let mut img = RgbImage::new(w, h);
    let rows = h.div_ceil(threads).max(1);
    let stride = w as usize * 3;
    std::thread::scope(|s| {
        for (part, chunk) in img.chunks_mut(stride * rows as usize).enumerate() {
            s.spawn(move || {
                for (i, px) in chunk.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    let (x, y) = (i as u32 % w, part as u32 * rows + i as u32 / w);
                    let col = scene.art.at((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32);
                    // Half a step of noise: long gradients don't band.
                    let grain = hash(x as i32, y as i32) - 0.5;
                    for (o, ch) in px.iter_mut().zip(col) {
                        *o = (ch + grain).round().clamp(0.0, 255.0) as u8;
                    }
                }
            });
        }
    });
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The launch waits 350 ms for a picture (release builds; run by hand).
    #[test]
    #[ignore = "a measurement"]
    fn time_to_draw() {
        for s in &SCENES {
            let t = std::time::Instant::now();
            draw(s, SIZE);
            let full = t.elapsed();
            let t = std::time::Instant::now();
            draw(s, (212, 152));
            println!("{:8} {full:?}, tile {:?}", s.id, t.elapsed());
        }
    }

    #[test]
    fn every_scene_draws_the_same_thing_at_every_size_and_is_a_picture() {
        let mut seen = std::collections::HashSet::new();
        for s in &SCENES {
            assert!(std::ptr::eq(find(s.id).unwrap(), s) && seen.insert(s.name), "{}", s.id);
            let small = draw(s, (160, 100));
            assert_eq!(small, draw(s, (160, 100)), "{}: no randomness", s.id);
            let mean =
                |img: &RgbImage| img.as_raw().iter().map(|&v| f64::from(v)).sum::<f64>() / img.as_raw().len() as f64;
            let (a, b) = (mean(&small), mean(&draw(s, (320, 200))));
            assert!((a - b).abs() < 3.0, "{}: {a} vs {b}", s.id);
            let spread = small.as_raw().iter().max().unwrap() - small.as_raw().iter().min().unwrap();
            assert!(spread > 60, "{}: {spread}", s.id);
        }
        assert!(find("plaid").is_none() && find("").is_none());
    }
}
