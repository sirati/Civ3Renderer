//! ZSoft PCX, as used by Civilization III: version 5, 8 bits per pixel, one
//! plane, RLE encoded, with a 256-colour palette appended to the file.

use crate::{Palette, Rgb};

#[derive(Debug, thiserror::Error)]
pub enum PcxError {
    #[error("not a PCX file")]
    NotPcx,
    #[error("unsupported PCX format: {bits} bpp × {planes} planes")]
    Unsupported { bits: u8, planes: u8 },
    #[error("PCX data ends early")]
    Truncated,
    #[error("PCX has no 256-colour palette")]
    NoPalette,
}

/// A decoded 8-bit paletted image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Indexed {
    pub width: u32,
    pub height: u32,
    /// Row-major palette indices.
    pub pixels: Vec<u8>,
    pub palette: Palette,
}

impl Indexed {
    pub fn get(&self, x: u32, y: u32) -> u8 {
        self.pixels[(y * self.width + x) as usize]
    }

    /// The `w × h` region at (`x`, `y`), keeping the palette.
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Indexed {
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for row in y..y + h {
            let start = (row * self.width + x) as usize;
            pixels.extend_from_slice(&self.pixels[start..start + w as usize]);
        }
        Indexed { width: w, height: h, pixels, palette: self.palette.clone() }
    }
}

/// The size of the image whose file starts with `header` (its first 128
/// bytes, or more), as [`decode`] makes it.
pub fn dimensions(header: &[u8]) -> Result<(u32, u32), PcxError> {
    if header.len() < 128 || header[0] != 0x0A || header[2] != 1 {
        return Err(PcxError::NotPcx);
    }
    let bits = header[3];
    let planes = header[65];
    if bits != 8 || planes != 1 {
        return Err(PcxError::Unsupported { bits, planes });
    }
    let word = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]) as u32;
    let (xmin, ymin, xmax, ymax) = (word(4), word(6), word(8), word(10));
    let width = xmax.checked_sub(xmin).and_then(|d| d.checked_add(1)).ok_or(PcxError::NotPcx)?;
    let height = ymax.checked_sub(ymin).and_then(|d| d.checked_add(1)).ok_or(PcxError::NotPcx)?;
    Ok((width, height))
}

/// Reads the trailing 256-colour palette (the `0x0C` marker plus 768 RGB bytes)
/// from `data` without decoding pixel data. Accepts either a full PCX byte slice
/// or a 769-byte file tail.
pub fn read_palette(data: &[u8]) -> Result<Palette, PcxError> {
    let tail = data.len().checked_sub(769).ok_or(PcxError::NoPalette)?;
    if data[tail] != 0x0C {
        return Err(PcxError::NoPalette);
    }
    let mut colors = [Rgb::default(); 256];
    let rgb = &data[tail + 1..];
    for (i, c) in colors.iter_mut().enumerate() {
        let p = i * 3;
        *c = Rgb(rgb[p], rgb[p + 1], rgb[p + 2]);
    }
    Ok(Palette(colors))
}

/// Seeks to the last 769 bytes of `file` and reads the PCX palette without
/// reading or decoding the image body.
pub fn read_palette_reader(file: &mut (impl std::io::Read + std::io::Seek)) -> Result<Palette, PcxError> {
    use std::io::SeekFrom;
    file.seek(SeekFrom::End(-769)).map_err(|_| PcxError::NoPalette)?;
    let mut tail = [0u8; 769];
    file.read_exact(&mut tail).map_err(|_| PcxError::NoPalette)?;
    read_palette(&tail)
}

pub fn decode(bytes: &[u8]) -> Result<Indexed, PcxError> {
    let (width, height) = dimensions(bytes)?;
    let word = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]) as u32;
    // Scanlines are padded to an even byte count.
    let stride = word(66).max(width) as usize;
    let w = width as usize;
    let h = height as usize;
    let total = w.checked_mul(h).ok_or(PcxError::Truncated)?;

    let mut pixels = vec![0u8; total];
    let mut at = 128usize;
    let len = bytes.len();
    for y in 0..h {
        let row = &mut pixels[y * w..(y + 1) * w];
        let mut x = 0usize;
        while x < stride {
            if at >= len {
                return Err(PcxError::Truncated);
            }
            let b = bytes[at];
            at += 1;
            if b & 0xC0 == 0xC0 {
                if at >= len {
                    return Err(PcxError::Truncated);
                }
                let value = bytes[at];
                at += 1;
                // A run may spill over the end of the line; the excess is
                // dropped, as real encoders never produce it for 8 bpp.
                let n = ((b & 0x3F) as usize).min(stride - x);
                if x < w {
                    let vis = n.min(w - x);
                    row[x..x + vis].fill(value);
                }
                x += n;
            } else {
                if x < w {
                    row[x] = b;
                }
                x += 1;
            }
        }
    }

    // The palette is the last 769 bytes: a 0x0C marker and 256 RGB triples.
    let tail = bytes.len().checked_sub(769).ok_or(PcxError::NoPalette)?;
    if tail < at {
        return Err(PcxError::NoPalette);
    }
    let palette = read_palette(&bytes[tail..])?;
    Ok(Indexed { width, height, pixels, palette })
}

/// Encodes an image as a PCX (used for tests and tools).
pub fn encode(img: &Indexed) -> Vec<u8> {
    let stride = img.width.next_multiple_of(2) as usize;
    let mut out = vec![0u8; 128];
    out[0] = 0x0A;
    out[1] = 5;
    out[2] = 1;
    out[3] = 8;
    out[8..10].copy_from_slice(&((img.width - 1) as u16).to_le_bytes());
    out[10..12].copy_from_slice(&((img.height - 1) as u16).to_le_bytes());
    out[65] = 1;
    out[66..68].copy_from_slice(&(stride as u16).to_le_bytes());
    out[68] = 1;
    for y in 0..img.height {
        let mut row: Vec<u8> = (0..img.width).map(|x| img.get(x, y)).collect();
        row.resize(stride, 0);
        let mut i = 0;
        while i < row.len() {
            let v = row[i];
            let mut n = 1;
            while i + n < row.len() && row[i + n] == v && n < 63 {
                n += 1;
            }
            if n > 1 || v & 0xC0 == 0xC0 {
                out.push(0xC0 | n as u8);
            }
            out.push(v);
            i += n;
        }
    }
    out.push(0x0C);
    for c in &img.palette.0 {
        out.extend_from_slice(&[c.0, c.1, c.2]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_odd_widths_runs_and_high_values() {
        let mut palette = Palette::default();
        for (i, c) in palette.0.iter_mut().enumerate() {
            *c = Rgb(i as u8, 255 - i as u8, (i * 7) as u8);
        }
        for (w, h) in [(1, 1), (3, 2), (128, 64), (131, 5)] {
            let pixels = (0..w * h).map(|i| if i % 5 < 3 { 0xC7 } else { (i * 13) as u8 }).collect();
            let img = Indexed { width: w, height: h, pixels, palette: palette.clone() };
            let encoded = encode(&img);
            assert_eq!(decode(&encoded).unwrap(), img);
            assert_eq!(read_palette(&encoded).unwrap(), palette);
            assert_eq!(read_palette_reader(&mut std::io::Cursor::new(&encoded)).unwrap(), palette);
        }
    }

    #[test]
    fn rejects_malformed_xmax_lt_xmin_and_ymax_lt_ymin() {
        let mut hdr = vec![0u8; 128];
        hdr[0] = 0x0A;
        hdr[2] = 1;
        hdr[3] = 8;
        hdr[65] = 1;
        // xmin = 10, xmax = 5 -> must error instead of wrapping to 65532.
        hdr[4..6].copy_from_slice(&10u16.to_le_bytes());
        hdr[8..10].copy_from_slice(&5u16.to_le_bytes());
        assert!(matches!(dimensions(&hdr), Err(PcxError::NotPcx)));
        assert!(matches!(decode(&hdr), Err(PcxError::NotPcx)));

        // Valid x, malformed ymin = 20 > ymax = 10.
        hdr[4..6].copy_from_slice(&0u16.to_le_bytes());
        hdr[8..10].copy_from_slice(&5u16.to_le_bytes());
        hdr[6..8].copy_from_slice(&20u16.to_le_bytes());
        hdr[10..12].copy_from_slice(&10u16.to_le_bytes());
        assert!(matches!(dimensions(&hdr), Err(PcxError::NotPcx)));
    }

    #[test]
    fn direct_decode_handles_runs_crossing_width_and_stride_padding() {
        let mut palette = Palette::default();
        palette.0[42] = Rgb(10, 20, 30);
        // 3x2 image with stride 6: a single RLE run of length 10 spills past width (3) and stride (6).
        let mut bytes = vec![0u8; 128];
        bytes[0] = 0x0A;
        bytes[1] = 5;
        bytes[2] = 1;
        bytes[3] = 8;
        bytes[8..10].copy_from_slice(&2u16.to_le_bytes()); // width = 3
        bytes[10..12].copy_from_slice(&1u16.to_le_bytes()); // height = 2
        bytes[65] = 1;
        bytes[66..68].copy_from_slice(&6u16.to_le_bytes()); // stride = 6
        // Row 0: run of 10 x 42 (clamped to stride 6, visible 3).
        bytes.extend_from_slice(&[0xC0 | 10, 42]);
        // Row 1: literal 1, 2, then run of 5 x 7 (1 visible + 3 padding, clamped to stride 6).
        bytes.extend_from_slice(&[1, 2, 0xC0 | 5, 7]);
        bytes.push(0x0C);
        for c in &palette.0 {
            bytes.extend_from_slice(&[c.0, c.1, c.2]);
        }
        let decoded = decode(&bytes).unwrap();
        assert_eq!(decoded.width, 3);
        assert_eq!(decoded.height, 2);
        assert_eq!(decoded.pixels, vec![42, 42, 42, 1, 2, 7]);
        assert_eq!(decoded.palette, palette);
    }
}
