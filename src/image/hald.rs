//! Identity Hald colour look-up table (the `hald:N` pseudo-image).
//!
//! A level-`N` Hald CLUT samples the RGB cube on a regular grid of
//! `n = N²` points per channel, stored as an `N³ × N³` image (`n³`
//! pixels). Pixels are laid out row-major with red varying fastest,
//! then green, then blue:
//!
//! ```text
//! i      = y · N³ + x                  (0 … n³ − 1)
//! r_idx  = i mod n
//! g_idx  = ⌊i / n⌋ mod n
//! b_idx  = ⌊i / n²⌋
//! value  = idx / (n − 1)               (per channel, in [0, 1])
//! ```
//!
//! Applying a colour transform to this image and using the result as a
//! CLUT reproduces that transform; the untouched image is the identity
//! table. Alpha is always opaque.
//!
//! Integer output rounds to 16 bits before narrowing to 8 bits. Float
//! output stores each grid coordinate directly.
//!
//! Level rules (taken from the `magick` binary's behaviour): a
//! fractional level truncates, a level below 2 selects the default
//! level 8 (512 × 512). Levels above [`MAX_LEVEL`] are refused: they
//! would exceed 4096 × 4096 and sample the cube more finely than 8-bit
//! output can represent.

use std::collections::BTreeMap;

use oxideav_core::{Error, Result};

use super::Rgba8Image;
use super::canvas::{self, Channels, Dither, Field, Image, RenderConfig, SampleDepth, Samples};

/// Level used when none is given, or when the level is below 2.
pub const DEFAULT_LEVEL: u32 = 8;

/// Largest supported level: 16 → a 4096 × 4096 image whose 256 samples
/// per channel are exactly the 8-bit code values.
pub const MAX_LEVEL: u32 = 16;

/// Normalise a requested level: truncate, below 2 → [`DEFAULT_LEVEL`],
/// above [`MAX_LEVEL`] → error.
pub fn effective_level(level: f64) -> Result<u32> {
    if level.is_nan() || level < 2.0 {
        return Ok(DEFAULT_LEVEL);
    }
    let l = level.trunc();
    if l > MAX_LEVEL as f64 {
        return Err(Error::invalid(format!(
            "hald: level {level} exceeds the maximum {MAX_LEVEL} (a {0}x{0} image)",
            MAX_LEVEL.pow(3)
        )));
    }
    Ok(l as u32)
}

/// Shared representation for normalised colours, grey conversion and
/// rendering a band without allocating the entire table.
struct Identity {
    side: u32,
    codes: Vec<f64>,
}

impl Identity {
    fn new(level: u32) -> Self {
        let n = level * level;
        Self {
            side: level.pow(3),
            codes: (0..n).map(|i| f64::from(i) / f64::from(n - 1)).collect(),
        }
    }
}

impl Field for Identity {
    fn width(&self) -> u32 {
        self.side
    }
    fn height(&self) -> u32 {
        self.side
    }
    fn fill_row(&self, y: u32, x0: u32, out: &mut [[f64; 4]]) {
        let n = self.codes.len();
        let start = (y * self.side + x0) as usize;
        for (i, px) in (start..).zip(out) {
            *px = [
                self.codes[i % n],
                self.codes[(i / n) % n],
                self.codes[i / (n * n)],
                1.0,
            ];
        }
    }
}

/// Emit contiguous red ramps. Green and blue change only between ramps.
fn packed<T: Copy>(codes: &[T], alpha: bool) -> Vec<T> {
    let n = codes.len();
    let channels = if alpha { 4 } else { 3 };
    let mut data = vec![codes[0]; n.pow(3) * channels];
    for (&blue, slab) in codes.iter().zip(data.chunks_exact_mut(n * n * channels)) {
        for (&green, row) in codes.iter().zip(slab.chunks_exact_mut(n * channels)) {
            if alpha {
                for (&red, pixel) in codes.iter().zip(row.as_chunks_mut::<4>().0) {
                    *pixel = [red, green, blue, codes[n - 1]];
                }
            } else {
                for (&red, pixel) in codes.iter().zip(row.as_chunks_mut::<3>().0) {
                    *pixel = [red, green, blue];
                }
            }
        }
    }
    data
}

fn ramp16(n: u32) -> Vec<u16> {
    let max = n - 1;
    (0..n)
        .map(|i| ((i * 65535 + max / 2) / max) as u16)
        .collect()
}

fn ramp8(n: u32) -> Vec<u8> {
    ramp16(n)
        .into_iter()
        .map(|code| ((u32::from(code) + 128) / 257) as u8)
        .collect()
}

/// Render an opaque 8-bit RGBA identity table.
pub fn render_level(level: u32) -> Result<Rgba8Image> {
    let level = effective_level(f64::from(level))?;
    let side = level.pow(3);
    Ok(Rgba8Image {
        width: side,
        height: side,
        pixels: packed(&ramp8(level * level), true),
    })
}

fn level_from_query(query: &BTreeMap<String, String>) -> Result<u32> {
    let level = match query.get("level").map(|s| s.trim()) {
        None | Some("") => DEFAULT_LEVEL as f64,
        Some(s) => s
            .parse::<f64>()
            .map_err(|_| Error::invalid(format!("hald: level {s:?} is not a number")))?,
    };
    effective_level(level)
}

/// Render an identity table. The level sets the side length, so `w` and
/// `h` are ignored.
pub fn render(query: &BTreeMap<String, String>) -> Result<Rgba8Image> {
    render_level(level_from_query(query)?)
}

/// Render a Hald table at the requested precision and channel count.
pub fn render_image(query: &BTreeMap<String, String>) -> Result<Image> {
    let cfg = RenderConfig::from_query(query)?;
    let level = level_from_query(query)?;
    if !matches!(cfg.channels, Channels::Rgb | Channels::Rgba)
        || cfg.dither != Dither::None
        || cfg.threads > 1
    {
        return Ok(canvas::render(&Identity::new(level), &cfg));
    }
    let n = level * level;
    let side = level.pow(3);
    let alpha = cfg.channels == Channels::Rgba;
    let samples = match cfg.depth {
        SampleDepth::U8 => Samples::U8(packed(&ramp8(n), alpha)),
        SampleDepth::U16 => Samples::U16(packed(&ramp16(n), alpha)),
        SampleDepth::F32 => {
            let codes: Vec<_> = (0..n).map(|i| i as f32 / (n - 1) as f32).collect();
            Samples::F32(packed(&codes, alpha))
        }
    };
    Ok(Image {
        width: side,
        height: side,
        channels: cfg.channels,
        samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(level: &str) -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        m.insert("level".to_string(), level.to_string());
        m
    }

    #[test]
    fn level_two_matches_magick_bytes() {
        // `magick hald:2 -depth 8 rgb:-`: 8x8, 4 samples per channel
        // (0, 0x55, 0xaa, 0xff), red fastest.
        let img = render(&q("2")).unwrap();
        assert_eq!((img.width, img.height), (8, 8));
        let s = [0u8, 0x55, 0xaa, 0xff];
        for i in 0..64usize {
            let px = &img.pixels[i * 4..i * 4 + 4];
            assert_eq!(px, [s[i % 4], s[(i / 4) % 4], s[i / 16], 255], "pixel {i}");
        }
    }

    #[test]
    fn deep_channels_are_evaluated_on_the_original_lattice() {
        let mut query = q("3");
        query.insert("channels".into(), "rgb".into());
        query.insert("depth".into(), "16".into());
        let img = render_image(&query).unwrap();
        assert_eq!(&img.as_u16().unwrap()[3..6], &[8192, 0, 0]);
        query.insert("depth".into(), "float".into());
        let img = render_image(&query).unwrap();
        assert_eq!(&img.as_f32().unwrap()[3..6], &[0.125, 0.0, 0.0]);
    }

    #[test]
    fn packed_ramps_match_the_threaded_canvas() {
        for level in ["2", "3", "5", "8"] {
            for channels in ["rgb", "rgba"] {
                for depth in ["8", "16", "float"] {
                    let mut query = q(level);
                    query.insert("channels".into(), channels.into());
                    query.insert("depth".into(), depth.into());
                    let packed = render_image(&query).unwrap();
                    query.insert("threads".into(), "3".into());
                    let threaded = render_image(&query).unwrap();
                    assert!(
                        packed == threaded,
                        "level {level}, {channels}, depth {depth}"
                    );
                }
            }
        }
    }

    #[test]
    fn level_rules() {
        assert_eq!(effective_level(0.0).unwrap(), 8);
        assert_eq!(effective_level(1.0).unwrap(), 8);
        assert_eq!(effective_level(-3.0).unwrap(), 8);
        assert_eq!(effective_level(2.5).unwrap(), 2);
        assert_eq!(effective_level(16.0).unwrap(), 16);
        assert!(effective_level(17.0).is_err());
        assert!(render(&q("abc")).is_err());
        let d = render(&BTreeMap::new()).unwrap();
        assert_eq!((d.width, d.height), (512, 512));
    }

    #[test]
    fn level_sixteen_is_the_exact_8bit_cube() {
        let img = render_level(16).unwrap();
        assert_eq!((img.width, img.height), (4096, 4096));
        // Every (r, g, b) code triple appears exactly once, at index
        // r + 256 g + 65536 b.
        for (i, px) in img.pixels.as_chunks::<4>().0.iter().enumerate() {
            assert_eq!(
                *px,
                [
                    (i & 255) as u8,
                    ((i >> 8) & 255) as u8,
                    (i >> 16) as u8,
                    255
                ]
            );
        }
    }

    #[test]
    fn corners_are_black_and_white() {
        for level in 2..=MAX_LEVEL.min(9) {
            let img = render_level(level).unwrap();
            let s = img.width;
            assert_eq!(img.get(0, 0), [0, 0, 0, 255]);
            assert_eq!(img.get(s - 1, s - 1), [255, 255, 255, 255]);
        }
    }
}
