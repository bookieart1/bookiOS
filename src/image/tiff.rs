/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! TIFF 6.0, first directory, one uncompressed interleaved RGB(A) strip.
//! Used by applications that embed their particle textures in a plist.
//! https://www.itu.int/itudoc/itu-t/com16/tiff-fx/docs/tiff6.pdf

use super::Image;

pub(super) fn decode(bytes: &[u8]) -> Option<Image> {
    let little = match bytes.get(..4)? {
        b"MM\0*" => false,
        b"II*\0" => true,
        _ => return None,
    };
    let short = |data: &[u8]| {
        let raw = data.get(..2)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(raw)
        } else {
            u16::from_be_bytes(raw)
        })
    };
    let long = |data: &[u8]| {
        let raw = data.get(..4)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(raw)
        } else {
            u32::from_be_bytes(raw)
        })
    };

    let first = long(bytes.get(4..)?)? as usize;
    if first < 8 || first % 2 != 0 {
        return None;
    }
    let dir = bytes.get(first..)?;
    let count = usize::from(short(dir)?);
    // Include space for the pointer to the next directory.
    dir.get(..2 + count * 12 + 4)?;
    let entries = dir[2..2 + count * 12].chunks_exact(12);
    let mut fields = [None; 84];
    for e in entries {
        let tag = short(e)? as usize;
        if !matches!(tag, 256..=259 | 262 | 266 | 273 | 274 | 277..=279 | 284 | 317 | 338 | 339) {
            continue;
        }
        let slot = &mut fields[tag - 256];
        if slot.replace(e).is_some() {
            return None;
        }
    }
    let scalar = |tag: usize, default: Option<u32>| {
        let Some(e) = fields[tag - 256] else {
            return default;
        };
        if long(&e[4..])? != 1 {
            return None;
        }
        match short(&e[2..])? {
            3 => Some(u32::from(short(&e[8..])?)),
            4 => long(&e[8..]),
            _ => None,
        }
    };
    let width = scalar(256, None)?;
    let height = scalar(257, None)?;
    let samples = scalar(277, None)?;
    if width == 0
        || height == 0
        || !matches!(samples, 3 | 4)
        || scalar(262, None)? != 2
        || scalar(278, Some(u32::MAX))? < height
    {
        return None;
    }
    // Compression, bit order, orientation, planar configuration and predictor.
    for tag in [259, 266, 274, 284, 317] {
        if scalar(tag, Some(1))? != 1 {
            return None;
        }
    }
    for (tag, expected) in [(258, 8), (339, 1)] {
        let Some(e) = fields[tag - 256] else {
            if tag == 339 {
                continue;
            }
            return None;
        };
        if short(&e[2..])? != 3 || long(&e[4..])? != samples {
            return None;
        }
        let data = bytes
            .get(long(&e[8..])? as usize..)?
            .get(..samples as usize * 2)?;
        for value in data.chunks_exact(2) {
            if short(value)? != expected {
                return None;
            }
        }
    }
    let alpha = scalar(338, Some(0))?;
    if !matches!((samples, alpha), (3, 0) | (4, 1 | 2)) {
        return None;
    }
    let pixels = width.checked_mul(height)?;
    let len = pixels.checked_mul(samples)?;
    let offset = scalar(273, None)? as usize;
    if offset < 8 || scalar(279, None)? != len {
        return None;
    }
    let data = bytes.get(offset..)?.get(..len as usize)?;
    // Check dimensions and source length before any allocation.
    let mut out = Vec::new();
    out.try_reserve_exact(pixels.checked_mul(4)? as usize)
        .ok()?;
    for px in data.chunks_exact(samples as usize) {
        let a = px.get(3).copied().unwrap_or(255);
        for &c in &px[..3] {
            // ExtraSamples 1 is already premultiplied, 2 is straight.
            out.push(if alpha == 2 {
                (c as u16 * a as u16 / 255) as u8
            } else {
                c
            });
        }
        out.push(a);
    }
    Some(Image::from_pixel_vec(out, (width, height)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(le: bool, alpha: u16) -> Vec<u8> {
        let short = |n: u16| if le { n.to_le_bytes() } else { n.to_be_bytes() };
        let long = |n: u32| if le { n.to_le_bytes() } else { n.to_be_bytes() };
        let mut b = if le { b"II".to_vec() } else { b"MM".to_vec() };
        b.extend(short(42));
        b.extend(long(32));
        b.extend([
            255, 64, 2, 128, 0, 0, 0, 0, 64, 13, 20, 255, 12, 24, 99, 255,
        ]);
        for _ in 0..4 {
            b.extend(short(8));
        }
        b.extend(short(12));
        for (tag, value) in [
            (256, 2),
            (257, 2),
            (258, 24),
            (259, 1),
            (262, 2),
            (273, 8),
            (274, 1),
            (277, 4),
            (278, 2),
            (279, 16),
            (284, 1),
            (338, alpha),
        ] {
            b.extend(short(tag));
            b.extend(short(if matches!(tag, 273 | 279) { 4 } else { 3 }));
            b.extend(long(if tag == 258 { 4 } else { 1 }));
            if matches!(tag, 258 | 273 | 279) {
                b.extend(long(value.into()));
            } else {
                b.extend(short(value));
                b.extend([0, 0]);
            }
        }
        b.extend(long(0));
        b
    }

    #[test]
    fn phase26_tiff_strip_keeps_rows_channels_and_alpha_convention() {
        for little in [false, true] {
            let img = Image::from_bytes(&fixture(little, 2)).unwrap();
            assert_eq!(img.dimensions(), (2, 2));
            assert_eq!(
                img.pixels(),
                &[128, 32, 1, 128, 0, 0, 0, 0, 64, 13, 20, 255, 12, 24, 99, 255]
            );
            let mut associated = fixture(little, 1);
            associated[8] = 98;
            assert_eq!(
                &decode(&associated).unwrap().pixels()[..4],
                &[98, 64, 2, 128]
            );
        }
    }

    #[test]
    fn phase26_tiff_bad_ranges_and_unsupported_layouts_are_rejected() {
        let b = fixture(false, 2);
        for end in 0..b.len() {
            assert!(decode(&b[..end]).is_none());
        }
        for (tag, value) in [
            (258, 0xffff_fff0u32),
            (259, 5 << 16),
            (273, 0xffff_fff8),
            (274, 4 << 16),
            (277, 2 << 16),
            (278, 1 << 16),
            (279, 15),
            (284, 2 << 16),
            (338, 0),
        ] {
            let mut bad = b.clone();
            let e = bad[34..]
                .chunks_exact_mut(12)
                .find(|e| u16::from_be_bytes([e[0], e[1]]) == tag)
                .unwrap();
            e[8..].copy_from_slice(&value.to_be_bytes());
            assert!(decode(&bad).is_none());
        }
    }
}

#[cfg(test)]
#[test]
fn phase26_rgb_strip_is_opaque_and_overflow_dimensions_fail() {
    let mut b = b"II*\0\x08\0\0\0\x09\0".to_vec();
    let start = 8 + 2 + 9 * 12 + 4;
    for (tag, ty, count, value) in [
        (256u16, 4u16, 1u32, 2u32),
        (257, 4, 1, 1),
        (258, 3, 3, start),
        (259, 3, 1, 1),
        (262, 3, 1, 2),
        (273, 4, 1, start + 6),
        (277, 3, 1, 3),
        (278, 4, 1, 1),
        (279, 4, 1, 6),
    ] {
        b.extend(tag.to_le_bytes());
        b.extend(ty.to_le_bytes());
        b.extend(count.to_le_bytes());
        b.extend(value.to_le_bytes());
    }
    b.extend([0; 4]);
    b.extend([8, 0, 8, 0, 8, 0, 2, 32, 43, 202, 77, 56]);
    assert_eq!(
        decode(&b).unwrap().pixels(),
        &[2, 32, 43, 255, 202, 77, 56, 255]
    );
    b[18..22].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(decode(&b).is_none());
}
