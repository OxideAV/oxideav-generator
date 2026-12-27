//! Colour parser (CSS Color 4 and X11 colour names, hex, and the
//! `rgb()` / `gray()` / `hsl()` / `hsv()` / `hwb()` / `cmyk()` /
//! `lab()` / `lch()` / `oklab()` / `oklch()` functional forms — see
//! [`parse_color`]), plus the shared 256-entry default palette used by
//! fractal / plasma / Perlin generators.

use oxideav_core::{Error, Result};

use super::gradient::{GradientColorspace, model_to_srgb};
use super::x11_names::X11_COLORS;

/// Parse a colour string into RGBA8 bytes.
///
/// Accepts (all case-insensitive, surrounding whitespace ignored):
/// - the 148 CSS Color 4 named colours plus `transparent` / `none`
///   (see [`NAMED_COLORS`])
/// - the X11 colour names CSS does not have — the numbered shades
///   (`red3`, `SteelBlue4`, …) and names such as `LightGoldenrod` or
///   `NavyBlue`; spaces inside a name are ignored (`light goldenrod`).
///   A name both tables define (`gray`, `green`, `maroon`, `purple`)
///   has its CSS value
/// - `grayN` / `greyN` for `N ∈ 0..=100` — the X11 percent greys
///   ImageMagick resolves (`gray50` is 127, not 128)
/// - `#RGB`, `#RGBA` (4-bit per component, expanded by repetition),
///   `#RRGGBB`, `#RRGGBBAA`, `#RRRRGGGGBBBB`, `#RRRRGGGGBBBBAAAA`
///   (16-bit per component, reduced to 8-bit by `round(v / 257)`)
/// - `rgb(r, g, b)` / `rgba(r, g, b, a)` and the `srgb()` / `srgba()`
///   spellings — components as 0–255 numbers (fractions allowed,
///   rounded half-up, clamped) or percentages; alpha as 0–1 or a
///   percentage
/// - `gray(v)` / `grey(v)` / `graya(v, a)` — one 0–255 number or
///   percentage, optional alpha
/// - `hsl(h, s%, l%)` / `hsla(h, s%, l%, a)` — CSS Color 4 §7 HSL,
///   hue in degrees (any real, wrapped) or as a percentage of a turn,
///   saturation / lightness as percentages or 0–1 fractions
/// - `hsv(h, s%, v%)` / `hsb(h, s%, b%)` (+ `hsva` / `hsba`) — the
///   hexcone model: `v` is the largest component, `s` the relative
///   distance of the smallest from it
/// - `hwb(h, w%, b%)` (+ `hwba`) — CSS Color 4 §8: the pure hue mixed
///   with white and black; `w + b ≥ 100%` is the grey `w / (w + b)`
/// - `cmyk(c, m, y, k)` (+ `cmyka`) — percentages or 0–1 fractions,
///   converted without a profile: `r = (1 − c)(1 − k)` (CSS Color 4
///   §14.2)
/// - `lab(L, a, b)` / `lch(L, C, h)` (+ `laba` / `lcha`, `cielab`) —
///   CIELAB relative to D50, `L` 0–100 (or a percentage), `a` / `b` /
///   `C` as numbers (a percentage is of 125, of 150 for `C`)
/// - `oklab(L, a, b)` / `oklch(L, C, h)` — `L` 0–1 (or a percentage),
///   `a` / `b` / `C` as numbers (a percentage is of 0.4)
///
/// Colours outside the sRGB gamut are clamped per component. Every
/// functional form takes an optional trailing alpha, and separates its
/// arguments with commas, spaces or `/`.
pub fn parse_color(s: &str) -> Result<[u8; 4]> {
    parse_both(s).map(|(bytes, _)| bytes)
}

/// Parse a colour string into unit-range `[r, g, b, a]` floats at the
/// precision it was written with.
///
/// Accepts exactly what [`parse_color`] accepts. Named colours and the
/// short hex forms are their 8-bit value over 255; the 16-bit hex
/// forms `#RRRRGGGGBBBB` and `#RRRRGGGGBBBBAAAA` keep all 16 bits
/// (`v / 65535`); functional forms keep the value they were written
/// with (`rgb(10%, 20%, 30%)` is `[0.1, 0.2, 0.3, 1.0]`,
/// `rgba(255, 0, 0, 0.3)` has alpha 0.3), so 16-bit and float images
/// receive the colour at full precision. Rounding the result to 8 bits
/// gives [`parse_color`]'s bytes, except for fractional 0–255 channel
/// numbers, which that function rounds half-up first.
pub fn parse_color_unit(s: &str) -> Result<[f64; 4]> {
    parse_both(s).map(|(_, unit)| unit)
}

/// The 8-bit and the full-precision reading of one colour string.
fn parse_both(s: &str) -> Result<([u8; 4], [f64; 4])> {
    let trimmed = s.trim();
    let of_bytes = |b: [u8; 4]| (b, b.map(|v| f64::from(v) / 255.0));
    if let Some(hex) = trimmed.strip_prefix('#') {
        let bytes = parse_hex(hex)
            .ok_or_else(|| Error::invalid(format!("color: '#{hex}' is not a valid hex colour")))?;
        if hex.len() == 12 || hex.len() == 16 {
            let word = |i: usize| -> f64 {
                // `parse_hex` has validated the digits.
                f64::from(u16::from_str_radix(&hex[4 * i..4 * i + 4], 16).unwrap_or(0)) / 65535.0
            };
            let alpha = if hex.len() == 16 { word(3) } else { 1.0 };
            return Ok((bytes, [word(0), word(1), word(2), alpha]));
        }
        return Ok(of_bytes(bytes));
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some((func, args)) = lower.split_once('(') {
        if let Some(args) = args.strip_suffix(')') {
            return parse_functional(func.trim(), args, trimmed);
        }
        return Err(Error::invalid(format!("color: unknown colour {trimmed:?}")));
    }
    if let Some(rgba) = named(&lower) {
        return Ok(of_bytes(rgba));
    }
    // X11 spells its names with or without spaces.
    if lower.contains(' ') {
        let joined: String = lower.split_whitespace().collect();
        if let Some(rgba) = named(&joined) {
            return Ok(of_bytes(rgba));
        }
    }
    Err(Error::invalid(format!("color: unknown colour {trimmed:?}")))
}

/// A lower-case colour name: CSS first, then the X11 percent greys,
/// then the remaining X11 names.
fn named(lower: &str) -> Option<[u8; 4]> {
    if let Some((_, c)) = NAMED_COLORS.iter().find(|(n, _)| *n == lower) {
        return Some(*c);
    }
    if let Some(level) = parse_x11_gray(lower) {
        return Some([level, level, level, 255]);
    }
    X11_COLORS
        .binary_search_by(|(n, _)| (*n).cmp(lower))
        .ok()
        .map(|i| {
            let [r, g, b] = X11_COLORS[i].1;
            [r, g, b, 255]
        })
}

/// `gray0` … `gray100` / `grey0` … `grey100`. Anything else (no digits,
/// above 100, leading `+`, …) is `None` so the caller falls through to
/// its own error.
fn parse_x11_gray(lower: &str) -> Option<u8> {
    let digits = lower
        .strip_prefix("gray")
        .or_else(|| lower.strip_prefix("grey"))?;
    if digits.is_empty() || digits.len() > 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: usize = digits.parse().ok()?;
    X11_GRAY_LEVELS.get(n).copied()
}

/// The functional forms listed on [`parse_color`].
fn parse_functional(func: &str, args: &str, original: &str) -> Result<([u8; 4], [f64; 4])> {
    let bad = || Error::invalid(format!("color: malformed colour {original:?}"));
    let parts: Vec<&str> = args
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    // `count` components, then an optional alpha.
    let alpha_after = |count: usize| -> Result<(u8, f64)> {
        if parts.len() != count && parts.len() != count + 1 {
            return Err(bad());
        }
        match parts.get(count) {
            Some(p) => {
                let a = unit_fraction(p).ok_or_else(bad)?;
                Ok((quantize_unit(a), a))
            }
            None => Ok((255, 1.0)),
        }
    };
    // Colour computed in unit range: the bytes are its rounding.
    let computed = |rgb: [f64; 3], alpha: (u8, f64)| {
        let [r, g, b] = rgb.map(|c| {
            if c.is_finite() {
                c.clamp(0.0, 1.0)
            } else {
                0.0
            }
        });
        (
            [
                quantize_unit(r),
                quantize_unit(g),
                quantize_unit(b),
                alpha.0,
            ],
            [r, g, b, alpha.1],
        )
    };
    let fraction = |i: usize| unit_fraction(parts[i]).ok_or_else(bad);
    let hue = |i: usize| hue_degrees(parts[i]).ok_or_else(bad);
    // A number, or a percentage of `full`.
    let scaled = |i: usize, full: f64| -> Result<f64> {
        let p = parts[i];
        let v: f64 = match p.strip_suffix('%') {
            Some(pct) => pct.parse::<f64>().map_err(|_| bad())? / 100.0 * full,
            None => p.parse().map_err(|_| bad())?,
        };
        if v.is_finite() { Ok(v) } else { Err(bad()) }
    };
    match func {
        "rgb" | "rgba" | "srgb" | "srgba" => {
            let a = alpha_after(3)?;
            let (r, ru) = channel_255(parts[0]).ok_or_else(bad)?;
            let (g, gu) = channel_255(parts[1]).ok_or_else(bad)?;
            let (b, bu) = channel_255(parts[2]).ok_or_else(bad)?;
            Ok(([r, g, b, a.0], [ru, gu, bu, a.1]))
        }
        "gray" | "grey" | "graya" | "greya" => {
            let a = alpha_after(1)?;
            let (v, vu) = channel_255(parts[0]).ok_or_else(bad)?;
            Ok(([v, v, v, a.0], [vu, vu, vu, a.1]))
        }
        "hsl" | "hsla" => {
            let a = alpha_after(3)?;
            let (r, g, b) = hsl_to_rgb_f64(hue(0)?, fraction(1)?, fraction(2)?);
            Ok(computed([r, g, b], a))
        }
        "hsv" | "hsva" | "hsb" | "hsba" => {
            let a = alpha_after(3)?;
            Ok(computed(hsv_to_rgb(hue(0)?, fraction(1)?, fraction(2)?), a))
        }
        "hwb" | "hwba" => {
            let a = alpha_after(3)?;
            Ok(computed(hwb_to_rgb(hue(0)?, fraction(1)?, fraction(2)?), a))
        }
        "cmyk" | "cmyka" => {
            let a = alpha_after(4)?;
            let k = fraction(3)?;
            let rgb = [fraction(0)?, fraction(1)?, fraction(2)?].map(|c| (1.0 - c) * (1.0 - k));
            Ok(computed(rgb, a))
        }
        "lab" | "laba" | "cielab" | "cielaba" | "lch" | "lcha" | "oklab" | "oklaba" | "oklch"
        | "oklcha" => {
            let a = alpha_after(3)?;
            let ok = func.starts_with("ok");
            let polar = func.contains("lch");
            let space = match (ok, polar) {
                (false, false) => GradientColorspace::Lab,
                (false, true) => GradientColorspace::Lch,
                (true, false) => GradientColorspace::Oklab,
                (true, true) => GradientColorspace::Oklch,
            };
            // Percent references of CSS Color 4 §9.3 / §9.4.
            let (l_full, ab_full, c_full) = if ok {
                (1.0, 0.4, 0.4)
            } else {
                (100.0, 125.0, 150.0)
            };
            let l = scaled(0, l_full)?.clamp(0.0, l_full);
            let v = if polar {
                [l, scaled(1, c_full)?.max(0.0), hue(2)?]
            } else {
                [l, scaled(1, ab_full)?, scaled(2, ab_full)?]
            };
            Ok(computed(model_to_srgb(space, v), a))
        }
        _ => Err(Error::invalid(format!(
            "color: unknown colour function {func:?} in {original:?}"
        ))),
    }
}

/// `0..=255` number (fractional allowed, clamped; the byte is rounded
/// half-up) or `N%` of 255, as byte and as unit fraction.
fn channel_255(p: &str) -> Option<(u8, f64)> {
    if let Some(pct) = p.strip_suffix('%') {
        let v: f64 = pct.parse().ok()?;
        if v.is_nan() {
            return None;
        }
        let unit = (v / 100.0).clamp(0.0, 1.0);
        return Some((quantize_unit(unit), unit));
    }
    let v: f64 = p.parse().ok()?;
    if v.is_nan() {
        return None;
    }
    Some((
        v.round().clamp(0.0, 255.0) as u8,
        (v / 255.0).clamp(0.0, 1.0),
    ))
}

/// A hue in degrees: a number, `Ndeg`, or `N%` of a turn.
fn hue_degrees(p: &str) -> Option<f64> {
    let v: f64 = match p.strip_suffix('%') {
        Some(pct) => pct.parse::<f64>().ok()? * 3.6,
        None => p.strip_suffix("deg").unwrap_or(p).parse().ok()?,
    };
    v.is_finite().then_some(v)
}

/// Hexcone HSV → RGB (A. R. Smith, "Color Gamut Transform Pairs",
/// SIGGRAPH 1978): hue in degrees, `s` / `v` in `[0, 1]`.
fn hsv_to_rgb(hue: f64, s: f64, v: f64) -> [f64; 3] {
    let h = hue.rem_euclid(360.0) / 60.0;
    let f = |n: f64| {
        let k = (n + h) % 6.0;
        v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)
    };
    [f(5.0), f(3.0), f(1.0)]
}

/// CSS Color 4 §8.1 HWB → RGB: hue in degrees, whiteness / blackness
/// in `[0, 1]`.
fn hwb_to_rgb(hue: f64, white: f64, black: f64) -> [f64; 3] {
    if white + black >= 1.0 {
        let gray = white / (white + black);
        return [gray; 3];
    }
    let (r, g, b) = hsl_to_rgb_f64(hue, 1.0, 0.5);
    [r, g, b].map(|c| c * (1.0 - white - black) + white)
}

/// `0..=1` fraction or `N%` → f64 in `[0, 1]`.
fn unit_fraction(p: &str) -> Option<f64> {
    let v: f64 = match p.strip_suffix('%') {
        Some(pct) => pct.parse::<f64>().ok()? / 100.0,
        None => p.parse().ok()?,
    };
    (!v.is_nan()).then(|| v.clamp(0.0, 1.0))
}

/// `[0, 1]` → 8-bit, rounded half-up.
fn quantize_unit(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// CSS Color 4 §7.1 HSL → RGB (`hslToRgb` sample algorithm): hue in
/// degrees, `s` / `l` in `[0, 1]`; returns RGB in `[0, 1]`.
fn hsl_to_rgb_f64(hue: f64, s: f64, l: f64) -> (f64, f64, f64) {
    let h = hue.rem_euclid(360.0) / 30.0;
    let a = s * l.min(1.0 - l);
    let f = |n: f64| {
        let k = (n + h) % 12.0;
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    };
    (f(0.0), f(8.0), f(4.0))
}

fn parse_hex(s: &str) -> Option<[u8; 4]> {
    fn h(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    }
    // 16-bit component → 8-bit, `round(v / 257)`.
    fn wide(b: &[u8]) -> Option<u8> {
        let v = (h(b[0])? as u32) << 12
            | (h(b[1])? as u32) << 8
            | (h(b[2])? as u32) << 4
            | h(b[3])? as u32;
        Some(((v + 128) / 257) as u8)
    }
    let bytes = s.as_bytes();
    match bytes.len() {
        3 => {
            let r = h(bytes[0])?;
            let g = h(bytes[1])?;
            let b = h(bytes[2])?;
            Some([r * 17, g * 17, b * 17, 255])
        }
        4 => {
            let r = h(bytes[0])?;
            let g = h(bytes[1])?;
            let b = h(bytes[2])?;
            let a = h(bytes[3])?;
            Some([r * 17, g * 17, b * 17, a * 17])
        }
        6 => {
            let r = h(bytes[0])? * 16 + h(bytes[1])?;
            let g = h(bytes[2])? * 16 + h(bytes[3])?;
            let b = h(bytes[4])? * 16 + h(bytes[5])?;
            Some([r, g, b, 255])
        }
        8 => {
            let r = h(bytes[0])? * 16 + h(bytes[1])?;
            let g = h(bytes[2])? * 16 + h(bytes[3])?;
            let b = h(bytes[4])? * 16 + h(bytes[5])?;
            let a = h(bytes[6])? * 16 + h(bytes[7])?;
            Some([r, g, b, a])
        }
        12 => Some([
            wide(&bytes[0..4])?,
            wide(&bytes[4..8])?,
            wide(&bytes[8..12])?,
            255,
        ]),
        16 => Some([
            wide(&bytes[0..4])?,
            wide(&bytes[4..8])?,
            wide(&bytes[8..12])?,
            wide(&bytes[12..16])?,
        ]),
        _ => None,
    }
}

/// Named colour table — the complete CSS Color Level 4 §6.1 "Named
/// colors" list (148 keywords; W3C CSS Color 4 staged at
/// `docs/text/opentype/spec/w3c-css-color-4.html`), plus the
/// `transparent` / `none` aliases for fully transparent black. All
/// names are matched case-insensitively.
pub static NAMED_COLORS: &[(&str, [u8; 4])] = &[
    ("transparent", [0, 0, 0, 0]),
    ("none", [0, 0, 0, 0]),
    ("aliceblue", [240, 248, 255, 255]),
    ("antiquewhite", [250, 235, 215, 255]),
    ("aqua", [0, 255, 255, 255]),
    ("aquamarine", [127, 255, 212, 255]),
    ("azure", [240, 255, 255, 255]),
    ("beige", [245, 245, 220, 255]),
    ("bisque", [255, 228, 196, 255]),
    ("black", [0, 0, 0, 255]),
    ("blanchedalmond", [255, 235, 205, 255]),
    ("blue", [0, 0, 255, 255]),
    ("blueviolet", [138, 43, 226, 255]),
    ("brown", [165, 42, 42, 255]),
    ("burlywood", [222, 184, 135, 255]),
    ("cadetblue", [95, 158, 160, 255]),
    ("chartreuse", [127, 255, 0, 255]),
    ("chocolate", [210, 105, 30, 255]),
    ("coral", [255, 127, 80, 255]),
    ("cornflowerblue", [100, 149, 237, 255]),
    ("cornsilk", [255, 248, 220, 255]),
    ("crimson", [220, 20, 60, 255]),
    ("cyan", [0, 255, 255, 255]),
    ("darkblue", [0, 0, 139, 255]),
    ("darkcyan", [0, 139, 139, 255]),
    ("darkgoldenrod", [184, 134, 11, 255]),
    ("darkgray", [169, 169, 169, 255]),
    ("darkgreen", [0, 100, 0, 255]),
    ("darkgrey", [169, 169, 169, 255]),
    ("darkkhaki", [189, 183, 107, 255]),
    ("darkmagenta", [139, 0, 139, 255]),
    ("darkolivegreen", [85, 107, 47, 255]),
    ("darkorange", [255, 140, 0, 255]),
    ("darkorchid", [153, 50, 204, 255]),
    ("darkred", [139, 0, 0, 255]),
    ("darksalmon", [233, 150, 122, 255]),
    ("darkseagreen", [143, 188, 143, 255]),
    ("darkslateblue", [72, 61, 139, 255]),
    ("darkslategray", [47, 79, 79, 255]),
    ("darkslategrey", [47, 79, 79, 255]),
    ("darkturquoise", [0, 206, 209, 255]),
    ("darkviolet", [148, 0, 211, 255]),
    ("deeppink", [255, 20, 147, 255]),
    ("deepskyblue", [0, 191, 255, 255]),
    ("dimgray", [105, 105, 105, 255]),
    ("dimgrey", [105, 105, 105, 255]),
    ("dodgerblue", [30, 144, 255, 255]),
    ("firebrick", [178, 34, 34, 255]),
    ("floralwhite", [255, 250, 240, 255]),
    ("forestgreen", [34, 139, 34, 255]),
    ("fuchsia", [255, 0, 255, 255]),
    ("gainsboro", [220, 220, 220, 255]),
    ("ghostwhite", [248, 248, 255, 255]),
    ("gold", [255, 215, 0, 255]),
    ("goldenrod", [218, 165, 32, 255]),
    ("gray", [128, 128, 128, 255]),
    ("green", [0, 128, 0, 255]),
    ("greenyellow", [173, 255, 47, 255]),
    ("grey", [128, 128, 128, 255]),
    ("honeydew", [240, 255, 240, 255]),
    ("hotpink", [255, 105, 180, 255]),
    ("indianred", [205, 92, 92, 255]),
    ("indigo", [75, 0, 130, 255]),
    ("ivory", [255, 255, 240, 255]),
    ("khaki", [240, 230, 140, 255]),
    ("lavender", [230, 230, 250, 255]),
    ("lavenderblush", [255, 240, 245, 255]),
    ("lawngreen", [124, 252, 0, 255]),
    ("lemonchiffon", [255, 250, 205, 255]),
    ("lightblue", [173, 216, 230, 255]),
    ("lightcoral", [240, 128, 128, 255]),
    ("lightcyan", [224, 255, 255, 255]),
    ("lightgoldenrodyellow", [250, 250, 210, 255]),
    ("lightgray", [211, 211, 211, 255]),
    ("lightgreen", [144, 238, 144, 255]),
    ("lightgrey", [211, 211, 211, 255]),
    ("lightpink", [255, 182, 193, 255]),
    ("lightsalmon", [255, 160, 122, 255]),
    ("lightseagreen", [32, 178, 170, 255]),
    ("lightskyblue", [135, 206, 250, 255]),
    ("lightslategray", [119, 136, 153, 255]),
    ("lightslategrey", [119, 136, 153, 255]),
    ("lightsteelblue", [176, 196, 222, 255]),
    ("lightyellow", [255, 255, 224, 255]),
    ("lime", [0, 255, 0, 255]),
    ("limegreen", [50, 205, 50, 255]),
    ("linen", [250, 240, 230, 255]),
    ("magenta", [255, 0, 255, 255]),
    ("maroon", [128, 0, 0, 255]),
    ("mediumaquamarine", [102, 205, 170, 255]),
    ("mediumblue", [0, 0, 205, 255]),
    ("mediumorchid", [186, 85, 211, 255]),
    ("mediumpurple", [147, 112, 219, 255]),
    ("mediumseagreen", [60, 179, 113, 255]),
    ("mediumslateblue", [123, 104, 238, 255]),
    ("mediumspringgreen", [0, 250, 154, 255]),
    ("mediumturquoise", [72, 209, 204, 255]),
    ("mediumvioletred", [199, 21, 133, 255]),
    ("midnightblue", [25, 25, 112, 255]),
    ("mintcream", [245, 255, 250, 255]),
    ("mistyrose", [255, 228, 225, 255]),
    ("moccasin", [255, 228, 181, 255]),
    ("navajowhite", [255, 222, 173, 255]),
    ("navy", [0, 0, 128, 255]),
    ("oldlace", [253, 245, 230, 255]),
    ("olive", [128, 128, 0, 255]),
    ("olivedrab", [107, 142, 35, 255]),
    ("orange", [255, 165, 0, 255]),
    ("orangered", [255, 69, 0, 255]),
    ("orchid", [218, 112, 214, 255]),
    ("palegoldenrod", [238, 232, 170, 255]),
    ("palegreen", [152, 251, 152, 255]),
    ("paleturquoise", [175, 238, 238, 255]),
    ("palevioletred", [219, 112, 147, 255]),
    ("papayawhip", [255, 239, 213, 255]),
    ("peachpuff", [255, 218, 185, 255]),
    ("peru", [205, 133, 63, 255]),
    ("pink", [255, 192, 203, 255]),
    ("plum", [221, 160, 221, 255]),
    ("powderblue", [176, 224, 230, 255]),
    ("purple", [128, 0, 128, 255]),
    ("rebeccapurple", [102, 51, 153, 255]),
    ("red", [255, 0, 0, 255]),
    ("rosybrown", [188, 143, 143, 255]),
    ("royalblue", [65, 105, 225, 255]),
    ("saddlebrown", [139, 69, 19, 255]),
    ("salmon", [250, 128, 114, 255]),
    ("sandybrown", [244, 164, 96, 255]),
    ("seagreen", [46, 139, 87, 255]),
    ("seashell", [255, 245, 238, 255]),
    ("sienna", [160, 82, 45, 255]),
    ("silver", [192, 192, 192, 255]),
    ("skyblue", [135, 206, 235, 255]),
    ("slateblue", [106, 90, 205, 255]),
    ("slategray", [112, 128, 144, 255]),
    ("slategrey", [112, 128, 144, 255]),
    ("snow", [255, 250, 250, 255]),
    ("springgreen", [0, 255, 127, 255]),
    ("steelblue", [70, 130, 180, 255]),
    ("tan", [210, 180, 140, 255]),
    ("teal", [0, 128, 128, 255]),
    ("thistle", [216, 191, 216, 255]),
    ("tomato", [255, 99, 71, 255]),
    ("turquoise", [64, 224, 208, 255]),
    ("violet", [238, 130, 238, 255]),
    ("wheat", [245, 222, 179, 255]),
    ("white", [255, 255, 255, 255]),
    ("whitesmoke", [245, 245, 245, 255]),
    ("yellow", [255, 255, 0, 255]),
    ("yellowgreen", [154, 205, 50, 255]),
];

/// `gray0` … `gray100` (and the `grey` spelling) — the X11 percent-grey
/// names ImageMagick resolves. The 8-bit levels are NOT a simple
/// `round(n · 2.55)` (gray50 is 127, gray10 is 26, gray90 is 229), so
/// the table was transcribed from the `magick` binary's own answers
/// (`magick -size 1x1 xc:grayN -depth 8 txt:`), one entry per percent.
static X11_GRAY_LEVELS: [u8; 101] = [
    0, 3, 5, 8, 10, 13, 15, 18, 20, 23, 26, 28, 31, 33, 36, 38, 41, 43, 46, 48, 51, 54, 56, 59, 61,
    64, 66, 69, 71, 74, 77, 79, 82, 84, 87, 89, 92, 94, 97, 99, 102, 105, 107, 110, 112, 115, 117,
    120, 122, 125, 127, 130, 133, 135, 138, 140, 143, 145, 148, 150, 153, 156, 158, 161, 163, 166,
    168, 171, 173, 176, 179, 181, 184, 186, 189, 191, 194, 196, 199, 201, 204, 207, 209, 212, 214,
    217, 219, 222, 224, 227, 229, 232, 235, 237, 240, 242, 245, 247, 250, 252, 255,
];

/// 256-entry default palette — a smooth viridis-ish gradient through
/// black → blue → cyan → green → yellow → red → white. Used by
/// fractal / plasma / Perlin renderers when no `palette=` override
/// is given.
pub fn default_palette() -> [[u8; 4]; 256] {
    let mut palette = [[0u8; 4]; 256];
    for (i, slot) in palette.iter_mut().enumerate() {
        let t = i as f32 / 255.0;
        let (r, g, b) = viridis(t);
        *slot = [r, g, b, 255];
    }
    palette
}

/// Approximate viridis colour map. Continuous, monotonic luminance,
/// reads well at greyscale.
fn viridis(t: f32) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    // Five-stop linear interpolation: dark purple → blue → green → yellow → light yellow.
    let stops: [(f32, [f32; 3]); 5] = [
        (0.00, [0.267, 0.005, 0.329]),
        (0.25, [0.230, 0.299, 0.546]),
        (0.50, [0.128, 0.567, 0.551]),
        (0.75, [0.369, 0.789, 0.382]),
        (1.00, [0.993, 0.906, 0.144]),
    ];
    for w in stops.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        if t <= t1 {
            let local = (t - t0) / (t1 - t0).max(1e-6);
            let r = c0[0] + local * (c1[0] - c0[0]);
            let g = c0[1] + local * (c1[1] - c0[1]);
            let b = c0[2] + local * (c1[2] - c0[2]);
            return (
                (r * 255.0).clamp(0.0, 255.0) as u8,
                (g * 255.0).clamp(0.0, 255.0) as u8,
                (b * 255.0).clamp(0.0, 255.0) as u8,
            );
        }
    }
    (255, 255, 0)
}

/// HSL → RGB (each in 0..1). Used by gradient_animate's hue rotation.
pub fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let (r, g, b) = if s == 0.0 {
        (l, l, l)
    } else {
        let q = if l < 0.5 {
            l * (1.0 + s)
        } else {
            l + s - l * s
        };
        let p = 2.0 * l - q;
        (
            hue_to_rgb(p, q, h + 1.0 / 3.0),
            hue_to_rgb(p, q, h),
            hue_to_rgb(p, q, h - 1.0 / 3.0),
        )
    };
    (
        (r * 255.0).clamp(0.0, 255.0) as u8,
        (g * 255.0).clamp(0.0, 255.0) as u8,
        (b * 255.0).clamp(0.0, 255.0) as u8,
    )
}

fn hue_to_rgb(p: f32, q: f32, mut t: f32) -> f32 {
    if t < 0.0 {
        t += 1.0;
    }
    if t > 1.0 {
        t -= 1.0;
    }
    if t < 1.0 / 6.0 {
        p + (q - p) * 6.0 * t
    } else if t < 1.0 / 2.0 {
        q
    } else if t < 2.0 / 3.0 {
        p + (q - p) * (2.0 / 3.0 - t) * 6.0
    } else {
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_red_is_pure_red() {
        assert_eq!(parse_color("red").unwrap(), [255, 0, 0, 255]);
    }

    #[test]
    fn hex_six_digit() {
        assert_eq!(parse_color("#ff0000").unwrap(), [255, 0, 0, 255]);
        assert_eq!(parse_color("#00FF00").unwrap(), [0, 255, 0, 255]);
    }

    #[test]
    fn hex_eight_digit_with_alpha() {
        assert_eq!(parse_color("#ff000080").unwrap(), [255, 0, 0, 128]);
    }

    #[test]
    fn hex_three_digit_short_form() {
        // #f00 expands to #ff0000.
        assert_eq!(parse_color("#f00").unwrap(), [255, 0, 0, 255]);
    }

    #[test]
    fn unknown_color_errors() {
        assert!(parse_color("ferocious-pink").is_err());
    }

    #[test]
    fn case_insensitive_named() {
        assert_eq!(parse_color("RED").unwrap(), [255, 0, 0, 255]);
        assert_eq!(parse_color("Red").unwrap(), [255, 0, 0, 255]);
    }

    #[test]
    fn palette_endpoints_sane() {
        let p = default_palette();
        // First entry should be dark, last bright.
        let dark_lum = (p[0][0] as u32 + p[0][1] as u32 + p[0][2] as u32) / 3;
        let bright_lum = (p[255][0] as u32 + p[255][1] as u32 + p[255][2] as u32) / 3;
        assert!(dark_lum < bright_lum);
    }

    #[test]
    fn unit_parse_keeps_sixteen_bit_hex_and_matches_the_byte_parse_elsewhere() {
        assert_eq!(
            parse_color_unit("#00008000ffff").unwrap(),
            [0.0, 32768.0 / 65535.0, 1.0, 1.0]
        );
        assert_eq!(
            parse_color_unit(" #ffff000000014000 ").unwrap(),
            [1.0, 0.0, 1.0 / 65535.0, 16384.0 / 65535.0]
        );
        // Names and short hex are their bytes over 255.
        for c in ["red", "#abc", "#336699cc", "gray50", "SteelBlue4"] {
            let bytes = parse_color(c).unwrap();
            assert_eq!(
                parse_color_unit(c).unwrap(),
                bytes.map(|v| f64::from(v) / 255.0)
            );
        }
        assert!(parse_color_unit("#12345").is_err());
        assert!(parse_color_unit("#gggghhhhiiii").is_err());
        assert!(parse_color_unit("nocolour").is_err());
    }

    fn close(got: [f64; 4], want: [f64; 4]) {
        for (g, w) in got.iter().zip(want) {
            assert!((g - w).abs() < 1e-9, "{got:?} vs {want:?}");
        }
    }

    #[test]
    fn functional_forms_keep_their_written_precision() {
        close(
            parse_color_unit("rgb(10%, 20%, 30%)").unwrap(),
            [0.1, 0.2, 0.3, 1.0],
        );
        close(
            parse_color_unit("rgba(255,0,0,0.3)").unwrap(),
            [1.0, 0.0, 0.0, 0.3],
        );
        close(
            parse_color_unit("rgb(10.5,20.25,30)").unwrap(),
            [10.5 / 255.0, 20.25 / 255.0, 30.0 / 255.0, 1.0],
        );
        close(
            parse_color_unit("gray(50%, 25%)").unwrap(),
            [0.5, 0.5, 0.5, 0.25],
        );
        close(
            parse_color_unit("hsl(200,40%,70%)").unwrap(),
            [0.58, 0.74, 0.82, 1.0],
        );
        // Out-of-range components are clamped, not wrapped.
        close(
            parse_color_unit("rgba(300,-5,0,7)").unwrap(),
            [1.0, 0.0, 0.0, 1.0],
        );
    }

    #[test]
    fn byte_reading_of_the_established_forms_is_unchanged() {
        for (c, want) in [
            ("rgb(10.5,20.25,30)", [11, 20, 30, 255]),
            ("rgba(255,0,0,0.5)", [255, 0, 0, 128]),
            ("rgb(10%,20%,30%)", [26, 51, 77, 255]),
            ("srgba(1,2,3,50%)", [1, 2, 3, 128]),
            ("gray(50%)", [128, 128, 128, 255]),
            ("gray(100)", [100, 100, 100, 255]),
            ("hsl(120,50%,50%)", [64, 191, 64, 255]),
            ("hsla(0,100%,50%,0.3)", [255, 0, 0, 77]),
            ("hsl(120deg 100% 25% / 50%)", [0, 128, 0, 128]),
            ("#00008000ffff", [0, 128, 255, 255]),
            ("gray", [128, 128, 128, 255]),
            ("grey50", [127, 127, 127, 255]),
        ] {
            assert_eq!(parse_color(c).unwrap(), want, "{c}");
        }
    }

    #[test]
    fn x11_names_fill_in_around_the_css_names() {
        for (c, want) in [
            ("red3", [205, 0, 0]),
            ("SteelBlue4", [54, 100, 139]),
            ("LightGoldenrod", [238, 221, 130]),
            ("light goldenrod", [238, 221, 130]),
            ("Navy Blue", [0, 0, 128]),
            ("snow4", [139, 137, 137]),
            ("violetred", [208, 32, 144]),
            // Names both tables define keep the CSS value.
            ("green", [0, 128, 0]),
            ("maroon", [128, 0, 0]),
            ("purple", [128, 0, 128]),
            ("light blue", [173, 216, 230]),
        ] {
            let [r, g, b] = want;
            assert_eq!(parse_color(c).unwrap(), [r, g, b, 255], "{c}");
        }
        // Sorted (the lookup is a binary search), lower case, and
        // disjoint from the CSS table.
        assert!(X11_COLORS.windows(2).all(|w| w[0].0 < w[1].0));
        for (name, _) in X11_COLORS {
            assert_eq!(*name, name.to_ascii_lowercase());
            assert!(!NAMED_COLORS.iter().any(|(n, _)| n == name), "{name}");
            assert!(parse_x11_gray(name).is_none(), "{name}");
        }
        assert!(parse_color("red5").is_err());
        assert!(parse_color("light  ").is_err());
    }

    #[test]
    fn hsv_hwb_and_cmyk() {
        close(
            parse_color_unit("hsv(120,100%,50%)").unwrap(),
            [0.0, 0.5, 0.0, 1.0],
        );
        close(
            parse_color_unit("hsb(200,40%,70%)").unwrap(),
            [0.42, 0.7 - 0.28 / 3.0, 0.7, 1.0],
        );
        // A percentage hue is a fraction of the turn; hues wrap.
        assert_eq!(
            parse_color_unit("hsb(25%,100%,100%)").unwrap(),
            parse_color_unit("hsb(90,100%,100%)").unwrap()
        );
        assert_eq!(parse_color("hsb(480,100%,100%)").unwrap(), [0, 255, 0, 255]);
        assert_eq!(parse_color("hsv(-120,1,1)").unwrap(), [0, 0, 255, 255]);
        assert_eq!(
            parse_color("hsva(0,0%,100%,0.5)").unwrap(),
            [255, 255, 255, 128]
        );
        // The six sector boundaries.
        for (h, want) in [
            (0, [255, 0, 0]),
            (60, [255, 255, 0]),
            (120, [0, 255, 0]),
            (180, [0, 255, 255]),
            (240, [0, 0, 255]),
            (300, [255, 0, 255]),
        ] {
            let [r, g, b] = want;
            assert_eq!(
                parse_color(&format!("hsv({h},100%,100%)")).unwrap(),
                [r, g, b, 255]
            );
            assert_eq!(
                parse_color(&format!("hwb({h},0%,0%)")).unwrap(),
                [r, g, b, 255]
            );
        }
        close(
            parse_color_unit("hwb(120,10%,20%)").unwrap(),
            [0.1, 0.8, 0.1, 1.0],
        );
        // Whiteness + blackness past 100 % is a grey in their ratio.
        close(
            parse_color_unit("hwb(120,90%,30%,0.5)").unwrap(),
            [0.75, 0.75, 0.75, 0.5],
        );
        close(
            parse_color_unit("cmyk(10%,20%,30%,40%)").unwrap(),
            [0.54, 0.48, 0.42, 1.0],
        );
        close(
            parse_color_unit("cmyka(0, 1, 1, 0, 25%)").unwrap(),
            [1.0, 0.0, 0.0, 0.25],
        );
        assert_eq!(parse_color("cmyk(0,0,0,100%)").unwrap(), [0, 0, 0, 255]);
    }

    #[test]
    fn perceptual_colour_functions() {
        assert_eq!(parse_color("lab(100,0,0)").unwrap(), [255, 255, 255, 255]);
        assert_eq!(parse_color("lab(0,0,0)").unwrap(), [0, 0, 0, 255]);
        assert_eq!(parse_color("oklab(1,0,0)").unwrap(), [255, 255, 255, 255]);
        assert_eq!(parse_color("oklch(0,0,0)").unwrap(), [0, 0, 0, 255]);
        // L* 50 is 18.4 % luminance: sRGB 119.
        assert_eq!(parse_color("lab(50,0,0)").unwrap(), [119, 119, 119, 255]);
        assert_eq!(
            parse_color("cielab(50%,0,0,0.5)").unwrap(),
            [119, 119, 119, 128]
        );
        // The polar forms are the rectangular ones in polar
        // coordinates (C = 50 at 53.13° is a = 30, b = 40).
        let h = 40f64.atan2(30.0).to_degrees();
        close(
            parse_color_unit(&format!("lch(60,50,{h})")).unwrap(),
            parse_color_unit("lab(60,30,40)").unwrap(),
        );
        let h = 0.08f64.atan2(-0.06).to_degrees();
        close(
            parse_color_unit(&format!("oklch(0.7,0.1,{h})")).unwrap(),
            parse_color_unit("oklab(70%,-0.06,0.08)").unwrap(),
        );
        // Percent references: 125 for a / b, 150 for C, 0.4 in Oklab.
        close(
            parse_color_unit("lab(60,20%,-40%)").unwrap(),
            parse_color_unit("lab(60,25,-50)").unwrap(),
        );
        close(
            parse_color_unit("lch(60,20%,30)").unwrap(),
            parse_color_unit("lch(60,30,30)").unwrap(),
        );
        close(
            parse_color_unit("oklch(0.7,25%,120)").unwrap(),
            parse_color_unit("oklch(0.7,0.1,120)").unwrap(),
        );
        // OkLCh(0.7, 0.1, 120°): a muted yellow-green, here to four
        // decimals (the `magick` binary answers the same 16-bit value,
        // 38627 / 43106 / 24265).
        let c = parse_color_unit("oklch(0.7,0.1,120)").unwrap();
        for (g, w) in c.iter().zip([38627.0, 43106.0, 24265.0, 65535.0]) {
            assert_eq!((g * 65535.0).round(), w);
        }
        // Colours outside the gamut are clamped per component.
        let c = parse_color_unit("lab(50,120,-120)").unwrap();
        assert!(c.iter().all(|v| (0.0..=1.0).contains(v)));
        assert!(c.contains(&0.0) && c.contains(&1.0));
    }

    #[test]
    fn malformed_functional_colours_are_refused() {
        for c in [
            "hsv(1,2)",
            "hsv(1,2,3,4,5)",
            "cmyk(1,2,3)",
            "hwb(a,1,1)",
            "lab(nan,0,0)",
            "lab(50,inf,0)",
            "rgb(nan,0,0)",
            "rgba(1,2,3,nan)",
            "hsl(inf,1,1)",
            "rgb(1,2,3",
            "xyz(1,2,3)",
            "graya()",
            "oklch(0.5,0.1)",
        ] {
            assert!(parse_color(c).is_err(), "{c}");
            assert!(parse_color_unit(c).is_err(), "{c}");
        }
    }
}
