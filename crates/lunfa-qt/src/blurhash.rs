//! Blurhash placeholders (#33): what a picture's tile shows before the picture arrives.
//!
//! A blurhash is a few dozen characters the sender puts in the attachment pointer: the
//! picture's colours as a handful of cosine components. [`placeholder_url`] draws it
//! into a tiny bitmap (at most [`SIDE_MAX`] pixels a side) as a `data:` URL, which QML
//! stretches over the tile, smoothly, so it reads as a blurred preview.
//!
//! The decoder follows the algorithm of the reference implementation
//! (<https://github.com/woltapp/blurhash>, `Algorithm.md` and `C/decode.c`, MIT), written
//! here because it is small and the crate takes no new dependency for it. The bitmap is
//! an uncompressed BMP, which Qt reads with no plugin; it is a few kilobytes and lives in
//! memory only.

use crate::attachments::{base83, components};

/// The longest side of the decoded bitmap, in pixels. Qt's smooth scaling does the rest.
const SIDE_MAX: u32 = 32;

/// The blurhash of a picture whose width over height is `aspect`, as a `data:image/bmp`
/// URL, or `None` if the hash is not valid.
pub(crate) fn placeholder_url(hash: &str, aspect: f64) -> Option<String> {
    let (width, height) = bitmap_size(aspect);
    let pixels = decode(hash, width, height)?;
    let bmp = bmp(width, height, &pixels)?;
    Some(format!("data:image/bmp;base64,{}", base64(&bmp)))
}

/// The bitmap's size for this shape: the longer side is [`SIDE_MAX`], the shorter at
/// least 1.
fn bitmap_size(aspect: f64) -> (u32, u32) {
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        1.0
    };
    let side = f64::from(SIDE_MAX);
    // The shorter side, in whole pixels; found by counting, to stay clear of float casts.
    let shorter = |ratio: f64| {
        (1..=SIDE_MAX)
            .find(|&n| f64::from(n) + 0.5 >= side * ratio)
            .unwrap_or(SIDE_MAX)
    };
    if aspect >= 1.0 {
        (SIDE_MAX, shorter(1.0 / aspect))
    } else {
        (shorter(aspect), SIDE_MAX)
    }
}

/// The hash's picture at `width` × `height`, as RGB bytes, top row first.
fn decode(hash: &str, width: u32, height: u32) -> Option<Vec<u8>> {
    let bytes = hash.as_bytes();
    let (nx, ny) = components(bytes)?;
    let count = usize::try_from(nx.checked_mul(ny)?).ok()?;
    let max_ac = (f64::from(base83(bytes.get(1..2)?)?) + 1.0) / 166.0;
    let mut colors: Vec<[f64; 3]> = Vec::with_capacity(count);
    let dc = base83(bytes.get(2..6)?)?;
    colors.push([
        srgb_to_linear(dc >> 16),
        srgb_to_linear((dc >> 8) & 255),
        srgb_to_linear(dc & 255),
    ]);
    for i in 1..count {
        let at = 4 + 2 * i;
        let value = base83(bytes.get(at..at + 2)?)?;
        let channel = |q: u32| sign_pow((f64::from(q) - 9.0) / 9.0, 2.0) * max_ac;
        colors.push([
            channel(value / (19 * 19)),
            channel((value / 19) % 19),
            channel(value % 19),
        ]);
    }
    let table = SrgbTable::new();
    let (w, h) = (f64::from(width), f64::from(height));
    let mut out = Vec::with_capacity(usize::try_from(width * height * 3).ok()?);
    for y in 0..height {
        for x in 0..width {
            let mut pixel = [0.0_f64; 3];
            for j in 0..ny {
                let cos_y = (std::f64::consts::PI * f64::from(y) * f64::from(j) / h).cos();
                for i in 0..nx {
                    let cos_x = (std::f64::consts::PI * f64::from(x) * f64::from(i) / w).cos();
                    let basis = cos_x * cos_y;
                    let index = usize::try_from(i + j * nx).ok()?;
                    let color = colors.get(index)?;
                    for (p, c) in pixel.iter_mut().zip(color) {
                        *p += c * basis;
                    }
                }
            }
            out.extend(pixel.iter().map(|&v| table.to_srgb(v)));
        }
    }
    Some(out)
}

fn srgb_to_linear(value: u32) -> f64 {
    let v = f64::from(value) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn sign_pow(value: f64, exp: f64) -> f64 {
    value.abs().powf(exp).copysign(value)
}

/// Each sRGB byte's linear value, to turn linear light back into the nearest byte
/// without a float-to-int cast.
struct SrgbTable([f64; 256]);

impl SrgbTable {
    fn new() -> Self {
        let mut table = [0.0; 256];
        for (value, slot) in (0_u32..).zip(table.iter_mut()) {
            *slot = srgb_to_linear(value);
        }
        Self(table)
    }

    fn to_srgb(&self, linear: f64) -> u8 {
        let above = self.0.partition_point(|&v| v < linear);
        let index = match above {
            0 => 0,
            256.. => 255,
            n => {
                let (low, high) = (self.0.get(n - 1), self.0.get(n));
                match (low, high) {
                    (Some(low), Some(high)) if linear - low < high - linear => n - 1,
                    _ => n,
                }
            }
        };
        u8::try_from(index).unwrap_or(u8::MAX)
    }
}

/// An uncompressed 24-bit BMP of `pixels` (RGB, top row first).
pub(crate) fn bmp(width: u32, height: u32, pixels: &[u8]) -> Option<Vec<u8>> {
    let row = width.checked_mul(3)?;
    let padded = row.checked_add(3)? / 4 * 4;
    let data = padded.checked_mul(height)?;
    let size = data.checked_add(54)?;
    let mut out = Vec::with_capacity(usize::try_from(size).ok()?);
    // BITMAPFILEHEADER
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&54_u32.to_le_bytes());
    // BITMAPINFOHEADER: bottom-up rows, 24 bits, no compression.
    out.extend_from_slice(&40_u32.to_le_bytes());
    out.extend_from_slice(&i32::try_from(width).ok()?.to_le_bytes());
    out.extend_from_slice(&i32::try_from(height).ok()?.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&24_u16.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&data.to_le_bytes());
    out.extend_from_slice(&[0; 16]);
    let row = usize::try_from(row).ok()?;
    let pad = usize::try_from(padded).ok()? - row;
    for line in pixels.chunks(row).rev() {
        for rgb in line.chunks(3) {
            if let [r, g, b] = rgb {
                out.extend_from_slice(&[*b, *g, *r]);
            }
        }
        out.extend(std::iter::repeat_n(0, pad));
    }
    Some(out)
}

/// Standard base64 with padding (RFC 4648, section 4).
pub(crate) fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let sextet = |n: u32, shift: u32| {
        let index = usize::try_from((n >> shift) & 63).unwrap_or(0);
        char::from(ALPHABET.get(index).copied().unwrap_or(b'A'))
    };
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut n = 0_u32;
        for (i, &b) in chunk.iter().enumerate() {
            n |= u32::from(b) << (16 - 8 * u32::try_from(i).unwrap_or(0));
        }
        out.push(sextet(n, 18));
        out.push(sextet(n, 12));
        out.push(if chunk.len() > 1 { sextet(n, 6) } else { '=' });
        out.push(if chunk.len() > 2 { sextet(n, 0) } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference implementation's example hash.
    const EXAMPLE: &str = "LEHV6nWB2yk8pyo0adR*.7kCMdnj";

    #[test]
    fn a_valid_hash_becomes_a_small_bmp_url() {
        let url = placeholder_url(EXAMPLE, 4.0 / 3.0).unwrap();
        assert!(url.starts_with("data:image/bmp;base64,Qk"), "{url:.40}");
        assert!(url.len() < 6_000, "a few kilobytes: {}", url.len());
    }

    #[test]
    fn invalid_hashes_draw_nothing() {
        for hash in [
            "",
            "00ab",
            "LEHV6nWB2yk8pyo0adR*.7kCMdn",
            "LEHV6nWB2yk8pyo0adR*.7kCMdn\"",
            "é0ABCD",
        ] {
            assert_eq!(placeholder_url(hash, 1.0), None, "{hash}");
        }
    }

    #[test]
    fn the_bitmap_keeps_the_picture_s_shape() {
        assert_eq!(bitmap_size(1.0), (32, 32));
        assert_eq!(bitmap_size(2.0), (32, 16));
        assert_eq!(bitmap_size(0.5), (16, 32));
        assert_eq!(bitmap_size(100.0), (32, 1));
        assert_eq!(bitmap_size(f64::NAN), (32, 32));
    }

    #[test]
    fn a_one_colour_hash_decodes_to_that_colour() {
        // 1x1 components: only the average colour, #204060.
        let pixels = decode("003v,b", 4, 2).unwrap();
        assert_eq!(pixels.len(), 4 * 2 * 3);
        for rgb in pixels.chunks(3) {
            assert_eq!(rgb, [0x20, 0x40, 0x60]);
        }
    }

    #[test]
    fn the_example_averages_to_its_dc_colour_and_is_not_flat() {
        // The DC component is the picture's average colour: the decoded pixels average
        // close to it (in sRGB, so only roughly), and the AC components make them vary.
        let pixels = decode(EXAMPLE, 32, 32).unwrap();
        let dc = crate::attachments::blurhash_color(EXAMPLE).unwrap();
        let want: Vec<i64> = (0..3)
            .map(|i| i64::from_str_radix(dc.get(1 + 2 * i..3 + 2 * i).unwrap(), 16).unwrap())
            .collect();
        for (channel, want) in want.iter().enumerate() {
            let values: Vec<i64> = pixels
                .iter()
                .skip(channel)
                .step_by(3)
                .map(|&v| i64::from(v))
                .collect();
            let mean = values.iter().sum::<i64>() / i64::try_from(values.len()).unwrap();
            assert!(
                (mean - want).abs() <= 25,
                "channel {channel}: {mean} vs {want}"
            );
            let (min, max) = (values.iter().min().unwrap(), values.iter().max().unwrap());
            assert!(max - min > 10, "channel {channel} is flat");
        }
    }

    #[test]
    fn bmp_rows_are_padded_and_bottom_up() {
        // 1x2: top red, bottom blue; each 3-byte row padded to 4.
        let bmp = bmp(1, 2, &[255, 0, 0, 0, 0, 255]).unwrap();
        assert_eq!(bmp.len(), 54 + 8);
        assert_eq!(bmp.get(54..62), Some(&[255, 0, 0, 0, 0, 0, 255, 0][..]));
    }

    #[test]
    fn base64_matches_the_rfc() {
        for (raw, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(raw.as_bytes()), coded);
        }
    }
}
