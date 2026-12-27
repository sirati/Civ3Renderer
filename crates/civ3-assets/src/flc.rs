//! Autodesk Animator Pro FLC (8-bit animation), as used for Civilization III
//! units and leaderheads.
//!
//! Every frame is decoded to a full image: FLC frames are deltas against the
//! previous one, so they are applied in order onto a running canvas.

use crate::{Palette, Rgb};

#[derive(Debug, thiserror::Error)]
pub enum FlcError {
    #[error("not an FLC/FLI file")]
    NotFlc,
    #[error("FLC data ends early")]
    Truncated,
    #[error("unsupported FLC colour depth {0}")]
    Depth(u16),
    #[error("frame {frame}, chunk type {chunk}: {source}")]
    InChunk { frame: usize, chunk: u16, source: Box<FlcError> },
}

/// One fully composed frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub pixels: Vec<u8>,
    /// Palette in effect for this frame.
    pub palette: Palette,
    /// Delay before the next frame in milliseconds (0 = use `Flc::speed_ms`).
    pub delay_ms: u16,
}

#[derive(Clone, Debug)]
pub struct Flc {
    pub width: u32,
    pub height: u32,
    /// Default delay between frames in milliseconds.
    pub speed_ms: u32,
    pub frames: Vec<Frame>,
    /// Frame count stated in the header (may be fewer than `frames`).
    pub header_frames: usize,
    /// The 128-byte file header, for format extensions stored in its
    /// reserved fields (Civilization III keeps animation layout there).
    pub header: [u8; 128],
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn u8(&mut self) -> Result<u8, FlcError> {
        let v = *self.bytes.get(self.at).ok_or(FlcError::Truncated)?;
        self.at += 1;
        Ok(v)
    }
    fn i8(&mut self) -> Result<i8, FlcError> {
        Ok(self.u8()? as i8)
    }
    fn u16(&mut self) -> Result<u16, FlcError> {
        Ok(u16::from_le_bytes([self.u8()?, self.u8()?]))
    }
    fn u32(&mut self) -> Result<u32, FlcError> {
        Ok(u32::from_le_bytes([self.u8()?, self.u8()?, self.u8()?, self.u8()?]))
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], FlcError> {
        let end = self.at.checked_add(n).ok_or(FlcError::Truncated)?;
        let s = self.bytes.get(self.at..end).ok_or(FlcError::Truncated)?;
        self.at = end;
        Ok(s)
    }
}

const FLI_MAGIC: u16 = 0xAF11;
const FLC_MAGIC: u16 = 0xAF12;
const FRAME_CHUNK: u16 = 0xF1FA;

const COLOR_256: u16 = 4;
const DELTA_FLC: u16 = 7;
const COLOR_64: u16 = 11;
const DELTA_FLI: u16 = 12;
const BLACK: u16 = 13;
const BYTE_RUN: u16 = 15;
const FLI_COPY: u16 = 16;

/// Files up to this size are read in a single I/O call by [`dimensions`] and
/// [`layout_file`] to avoid hundreds of per-chunk seek+read syscalls.
const SINGLE_READ_LIMIT: u64 = 2 * 1024 * 1024;

/// The frame size and how many frames [`decode`] makes of the file at
/// `file`, from its header and the headers of its chunks. Small files (up to
/// 2 MiB) are read once into memory to avoid per-chunk seek/read syscalls.
pub fn dimensions(file: &mut (impl std::io::Read + std::io::Seek)) -> Result<(u32, u32, usize), FlcError> {
    let layout = read_layout_fast(file, true)?;
    Ok((layout.width, layout.height, layout.frames))
}

/// Fast single-read [`Layout`] for a file on disk: reads files up to 2 MiB in
/// one call and falls back to seeking [`layout_reader`] for larger files.
pub fn layout_file(path: &std::path::Path) -> Result<Layout, FlcError> {
    let mut file = std::fs::File::open(path).map_err(|_| FlcError::NotFlc)?;
    read_layout_fast(&mut file, false)
}

/// Fast single-read [`dimensions`] for a file on disk.
pub fn dimensions_file(path: &std::path::Path) -> Result<(u32, u32, usize), FlcError> {
    let mut file = std::fs::File::open(path).map_err(|_| FlcError::NotFlc)?;
    let layout = read_layout_fast(&mut file, true)?;
    Ok((layout.width, layout.height, layout.frames))
}

/// Read only the file header and each top-level chunk's six-byte header.
/// Chunk bodies are skipped by seeking. The complete 128-byte header keeps
/// Civilization III's direction/block/anchor and timing extension fields.
/// Like [`layout`], this counts every physical frame chunk, including ring
/// frames beyond the count stated in the header; it does not decode pixels.
/// The reader must represent a whole file and support seeking to its end.
pub fn layout_reader(file: &mut (impl std::io::Read + std::io::Seek)) -> Result<Layout, FlcError> {
    read_layout(file, false)
}

fn read_layout_fast(file: &mut (impl std::io::Read + std::io::Seek), check_depth: bool) -> Result<Layout, FlcError> {
    use std::io::SeekFrom;
    let len = file.seek(SeekFrom::End(0)).map_err(|_| FlcError::NotFlc)?;
    if len < 128 {
        return Err(FlcError::NotFlc);
    }
    if len <= SINGLE_READ_LIMIT {
        file.seek(SeekFrom::Start(0)).map_err(|_| FlcError::NotFlc)?;
        let mut bytes = Vec::with_capacity(len as usize);
        file.read_to_end(&mut bytes).map_err(|_| FlcError::Truncated)?;
        if check_depth {
            if bytes.len() < 128 {
                return Err(FlcError::NotFlc);
            }
            let magic = u16::from_le_bytes([bytes[4], bytes[5]]);
            if magic != FLC_MAGIC && magic != FLI_MAGIC {
                return Err(FlcError::NotFlc);
            }
            let depth = u16::from_le_bytes([bytes[12], bytes[13]]);
            if depth != 8 && depth != 0 {
                return Err(FlcError::Depth(depth));
            }
        }
        return layout(&bytes);
    }
    read_layout(file, check_depth)
}

fn read_layout(file: &mut (impl std::io::Read + std::io::Seek), check_depth: bool) -> Result<Layout, FlcError> {
    use std::io::SeekFrom;
    file.seek(SeekFrom::Start(0)).map_err(|_| FlcError::NotFlc)?;
    let mut header = [0u8; 128];
    file.read_exact(&mut header).map_err(|_| FlcError::NotFlc)?;
    let word = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
    let magic = word(4);
    if magic != FLC_MAGIC && magic != FLI_MAGIC { return Err(FlcError::NotFlc); }
    let (width, height, depth) = (word(8) as u32, word(10) as u32, word(12));
    // dimensions historically validates depth; layout exposes metadata even
    // for depths the pixel decoder does not support. Keep both contracts.
    if check_depth && depth != 8 && depth != 0 { return Err(FlcError::Depth(depth)); }
    let len = file.seek(SeekFrom::End(0)).map_err(|_| FlcError::Truncated)?;
    let mut at = match u32::from_le_bytes(header[80..84].try_into().unwrap()) {
        off if magic == FLC_MAGIC && off != 0 => u64::from(off),
        _ => 128,
    };
    let mut frames = 0;
    while at.checked_add(6).is_some_and(|end| end <= len) {
        let mut chunk = [0u8; 6];
        file.seek(SeekFrom::Start(at)).and_then(|_| file.read_exact(&mut chunk)).map_err(|_| FlcError::Truncated)?;
        let size = u64::from(u32::from_le_bytes(chunk[..4].try_into().unwrap()));
        if size < 6 { return Err(FlcError::Truncated); }
        frames += usize::from(u16::from_le_bytes([chunk[4], chunk[5]]) == FRAME_CHUNK);
        at = at.checked_add(size).ok_or(FlcError::Truncated)?;
    }
    Ok(Layout { width, height, frames, header })
}

/// What [`decode`] tells of a file without decoding its frames: its size,
/// header and how many frame chunks it has (`Flc::frames`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub width: u32,
    pub height: u32,
    pub frames: usize,
    pub header: [u8; 128],
}

/// The [`Layout`] of an FLC/FLI file: its frame chunks counted, not decoded.
pub fn layout(bytes: &[u8]) -> Result<Layout, FlcError> {
    if bytes.len() < 128 {
        return Err(FlcError::NotFlc);
    }
    let mut r = Reader { bytes, at: 4 };
    let magic = r.u16()?;
    if magic != FLC_MAGIC && magic != FLI_MAGIC {
        return Err(FlcError::NotFlc);
    }
    let _frame_count = r.u16()?;
    let width = r.u16()? as u32;
    let height = r.u16()? as u32;
    let mut header = [0u8; 128];
    header.copy_from_slice(&bytes[..128]);
    let first_frame = match u32::from_le_bytes(bytes[80..84].try_into().unwrap()) as usize {
        off if magic == FLC_MAGIC && off != 0 => off,
        _ => 128,
    };
    r.at = first_frame;
    let mut frames = 0;
    while r.at.checked_add(6).is_some_and(|end| end <= bytes.len()) {
        let start = r.at;
        let size = r.u32()? as usize;
        let kind = r.u16()?;
        if size < 6 {
            return Err(FlcError::Truncated);
        }
        frames += (kind == FRAME_CHUNK) as usize;
        r.at = match start.checked_add(size) {
            Some(next) => next,
            None => break,
        };
    }
    Ok(Layout { width, height, frames, header })
}

pub fn decode(bytes: &[u8]) -> Result<Flc, FlcError> {
    decode_up_to(bytes, None)
}

/// Decodes FLC/FLI frames from `bytes`, stopping after frame index `max_frame`
/// (inclusive) when `Some`. Because FLC frames only depend on earlier frames,
/// callers that only need early frames (e.g. scenario preview stills or single
/// unit frames) avoid decoding trailing frames.
pub fn decode_up_to(bytes: &[u8], max_frame: Option<usize>) -> Result<Flc, FlcError> {
    if bytes.len() < 128 {
        return Err(FlcError::NotFlc);
    }
    let mut r = Reader { bytes, at: 4 };
    let magic = r.u16()?;
    if magic != FLC_MAGIC && magic != FLI_MAGIC {
        return Err(FlcError::NotFlc);
    }
    let frame_count = r.u16()? as usize;
    let width = r.u16()? as u32;
    let height = r.u16()? as u32;
    let depth = r.u16()?;
    if depth != 8 && depth != 0 {
        return Err(FlcError::Depth(depth));
    }
    let _flags = r.u16()?;
    let speed = r.u32()?;
    // FLI speed is in 1/70 s; FLC speed is in milliseconds.
    let speed_ms = if magic == FLI_MAGIC { speed * 1000 / 70 } else { speed };
    let mut header = [0u8; 128];
    header.copy_from_slice(&bytes[..128]);
    let first_frame = if magic == FLC_MAGIC {
        let off = u32::from_le_bytes(bytes[80..84].try_into().unwrap()) as usize;
        if off == 0 { 128 } else { off }
    } else {
        128
    };

    let canvas_len = (width as usize).checked_mul(height as usize).ok_or(FlcError::Truncated)?;
    let mut canvas = vec![0u8; canvas_len];
    let mut palette = Palette::default();
    let mut frames = Vec::with_capacity(frame_count.min(4096));
    r.at = first_frame;
    // Decode every frame chunk in the file: Civilization III files hold more
    // than the header's frame count (one extra per direction).
    while r.at.checked_add(6).is_some_and(|end| end <= bytes.len()) {
        let start = r.at;
        let size = r.u32()? as usize;
        let kind = r.u16()?;
        if size < 6 {
            return Err(FlcError::Truncated);
        }
        let next_frame = start.checked_add(size);
        if kind != FRAME_CHUNK {
            // Prefix chunks and the like: skip.
            r.at = match next_frame {
                Some(next) => next,
                None => break,
            };
            continue;
        }
        let chunks = r.u16()?;
        let delay_ms = r.u16()?;
        r.at = start.checked_add(16).ok_or(FlcError::Truncated)?;
        let frame_end = next_frame.map_or(bytes.len(), |end| end.min(bytes.len()));
        for _ in 0..chunks {
            let cstart = r.at;
            let declared = r.u32()? as usize;
            let ckind = r.u16()?;
            // Civilization III's exporter leaves the size of palette chunks
            // uninitialised (0xCDCDCDCD). A size running past the frame (or
            // overflowing 32-bit `usize`) is therefore treated as unknown:
            // decode up to the frame end and advance by what the chunk
            // actually consumed.
            let cend = cstart.checked_add(declared);
            let trusted = declared >= 6 && cend.is_some_and(|end| end <= frame_end);
            let body_start = cstart.checked_add(6).ok_or(FlcError::Truncated)?;
            let body_end = if trusted { cend.unwrap() } else { frame_end };
            let body = bytes.get(body_start..body_end).ok_or(FlcError::Truncated)?;
            let mut c = Reader { bytes: body, at: 0 };
            let decoded = match ckind {
                COLOR_256 => apply_colors(&mut c, &mut palette, |v| v),
                COLOR_64 => apply_colors(&mut c, &mut palette, |v| (v << 2) | (v >> 4)),
                BYTE_RUN => byte_run(&mut c, &mut canvas, width as usize, height as usize),
                DELTA_FLC => delta_flc(&mut c, &mut canvas, width as usize),
                DELTA_FLI => delta_fli(&mut c, &mut canvas, width as usize),
                BLACK => {
                    canvas.fill(0);
                    Ok(())
                }
                FLI_COPY => {
                    let n = canvas.len();
                    c.take(n).map(|d| canvas.copy_from_slice(d))
                }
                _ => Ok(()), // postage stamps, etc.
            };
            decoded.map_err(|e| FlcError::InChunk { frame: frames.len(), chunk: ckind, source: Box::new(e) })?;
            r.at = if trusted {
                cend.unwrap()
            } else {
                body_start.checked_add(c.at).ok_or(FlcError::Truncated)?
            };
        }
        frames.push(Frame { pixels: canvas.clone(), palette: palette.clone(), delay_ms });
        if max_frame.is_some_and(|limit| frames.len() > limit) {
            break;
        }
        r.at = match next_frame {
            Some(next) => next,
            None => break,
        };
    }
    Ok(Flc { width, height, speed_ms, header_frames: frame_count, frames, header })
}

fn apply_colors(c: &mut Reader, palette: &mut Palette, scale: impl Fn(u8) -> u8) -> Result<(), FlcError> {
    let packets = c.u16()?;
    let mut index = 0usize;
    for _ in 0..packets {
        index += c.u8()? as usize;
        let n = match c.u8()? {
            0 => 256,
            n => n as usize,
        };
        for _ in 0..n {
            let rgb = Rgb(scale(c.u8()?), scale(c.u8()?), scale(c.u8()?));
            if index < 256 {
                palette.0[index] = rgb;
            }
            index += 1;
        }
    }
    Ok(())
}

fn byte_run(c: &mut Reader, canvas: &mut [u8], width: usize, height: usize) -> Result<(), FlcError> {
    for y in 0..height {
        let _packets = c.u8()?;
        let line = &mut canvas[y * width..(y + 1) * width];
        let mut x = 0;
        while x < width {
            let n = c.i8()?;
            if n >= 0 {
                let v = c.u8()?;
                let n = (n as usize).min(width - x);
                line[x..x + n].fill(v);
                x += n;
            } else {
                let n = ((-(n as i32)) as usize).min(width - x);
                line[x..x + n].copy_from_slice(c.take(n)?);
                x += n;
            }
        }
    }
    Ok(())
}

/// Word-oriented delta (FLC chunk 7, "SS2").
fn delta_flc(c: &mut Reader, canvas: &mut [u8], width: usize) -> Result<(), FlcError> {
    if width == 0 {
        return Err(FlcError::Truncated);
    }
    let height = canvas.len() / width;
    let lines = c.u16()?;
    let mut y = 0usize;
    for _ in 0..lines {
        // Opcode words before the packet count: line skips, and the value of
        // the last pixel for odd widths.
        let packets = loop {
            let w = c.u16()?;
            match w >> 14 {
                0b11 => {
                    let skip = (-(w as i16) as i32) as usize;
                    y = y.checked_add(skip).ok_or(FlcError::Truncated)?;
                }
                0b10 => {
                    if y < height {
                        canvas[y * width + width - 1] = w as u8;
                    }
                }
                _ => break w,
            }
        };
        let mut x = 0usize;
        for _ in 0..packets {
            x = x.checked_add(c.u8()? as usize).ok_or(FlcError::Truncated)?;
            let n = c.i8()?;
            if n >= 0 {
                let data = c.take(n as usize * 2)?;
                let at = y.checked_mul(width).and_then(|o| o.checked_add(x)).ok_or(FlcError::Truncated)?;
                let end = at.checked_add(data.len()).ok_or(FlcError::Truncated)?;
                canvas.get_mut(at..end).ok_or(FlcError::Truncated)?.copy_from_slice(data);
                x = x.checked_add(data.len()).ok_or(FlcError::Truncated)?;
            } else {
                let (a, b) = (c.u8()?, c.u8()?);
                for _ in 0..-(n as i32) {
                    let at = y.checked_mul(width).and_then(|o| o.checked_add(x)).ok_or(FlcError::Truncated)?;
                    let end = at.checked_add(2).ok_or(FlcError::Truncated)?;
                    let pair = canvas.get_mut(at..end).ok_or(FlcError::Truncated)?;
                    pair[0] = a;
                    pair[1] = b;
                    x = x.checked_add(2).ok_or(FlcError::Truncated)?;
                }
            }
        }
        y = y.checked_add(1).ok_or(FlcError::Truncated)?;
    }
    Ok(())
}

/// Byte-oriented delta (FLI chunk 12, "LC").
fn delta_fli(c: &mut Reader, canvas: &mut [u8], width: usize) -> Result<(), FlcError> {
    let mut y = c.u16()? as usize;
    let lines = c.u16()?;
    for _ in 0..lines {
        let packets = c.u8()?;
        let mut x = 0usize;
        for _ in 0..packets {
            x = x.checked_add(c.u8()? as usize).ok_or(FlcError::Truncated)?;
            let n = c.i8()?;
            let at = y.checked_mul(width).and_then(|o| o.checked_add(x)).ok_or(FlcError::Truncated)?;
            if n >= 0 {
                let data = c.take(n as usize)?;
                let end = at.checked_add(data.len()).ok_or(FlcError::Truncated)?;
                canvas.get_mut(at..end).ok_or(FlcError::Truncated)?.copy_from_slice(data);
                x = x.checked_add(data.len()).ok_or(FlcError::Truncated)?;
            } else {
                let v = c.u8()?;
                let n = (-(n as i32)) as usize;
                let end = at.checked_add(n).ok_or(FlcError::Truncated)?;
                canvas.get_mut(at..end).ok_or(FlcError::Truncated)?.fill(v);
                x = x.checked_add(n).ok_or(FlcError::Truncated)?;
            }
        }
        y = y.checked_add(1).ok_or(FlcError::Truncated)?;
    }
    Ok(())
}

#[cfg(test)]
mod layout_reader_tests {
    use super::*;
    use std::io::{Cursor, Read, Seek, SeekFrom};

    struct Count<R> { inner: R, bytes: usize, reads: Vec<(u64, usize)>, short: usize }
    impl<R: Read + Seek> Read for Count<R> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let at = self.inner.stream_position()?;
            let limit = out.len().min(self.short);
            let n = self.inner.read(&mut out[..limit])?;
            self.bytes += n; self.reads.push((at, n)); Ok(n)
        }
    }
    impl<R: Seek> Seek for Count<R> {
        fn seek(&mut self, at: SeekFrom) -> std::io::Result<u64> { self.inner.seek(at) }
    }

    fn sample(magic: u16, first: u32, chunks: &[(u16, usize)]) -> Vec<u8> {
        let mut bytes = vec![0; 128];
        bytes[4..6].copy_from_slice(&magic.to_le_bytes());
        bytes[6..8].copy_from_slice(&1u16.to_le_bytes());
        bytes[8..10].copy_from_slice(&49u16.to_le_bytes());
        bytes[10..12].copy_from_slice(&31u16.to_le_bytes());
        bytes[12..14].copy_from_slice(&8u16.to_le_bytes());
        bytes[16..20].copy_from_slice(&73u32.to_le_bytes());
        bytes[80..84].copy_from_slice(&first.to_le_bytes());
        bytes[0x62..0x6c].copy_from_slice(&[3, 0, 7, 0, 9, 0, 240, 0, 240, 0]);
        if magic == FLC_MAGIC && first > 128 { bytes.resize(first as usize, 0xA5); }
        for &(kind, size) in chunks {
            bytes.extend_from_slice(&(size as u32).to_le_bytes());
            bytes.extend_from_slice(&kind.to_le_bytes());
            bytes.resize(bytes.len() + size - 6, 0xCD);
        }
        bytes
    }

    fn spans(bytes: &[u8]) -> Vec<(u64, u64)> {
        let magic = u16::from_le_bytes(bytes[4..6].try_into().unwrap());
        let offset = u32::from_le_bytes(bytes[80..84].try_into().unwrap());
        let mut at = if magic == FLC_MAGIC && offset != 0 { offset as usize } else { 128 };
        let mut spans = vec![(0, 128)];
        while at + 6 <= bytes.len() {
            spans.push((at as u64, at as u64 + 6));
            at += u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        }
        spans
    }

    fn assert_reads_only_headers<R>(reader: &Count<R>, bytes: &[u8]) {
        let allowed = spans(bytes);
        assert_eq!(reader.bytes as u64, allowed.iter().map(|(a, b)| b - a).sum::<u64>());
        assert!(reader.reads.iter().all(|&(at, n)| allowed.iter().any(|&(a, b)| at >= a && at + n as u64 <= b)), "pixel/palette chunk body was read");
    }

    #[test]
    fn seeks_prefixes_ring_frames_and_all_civ3_header_extensions_without_payload_reads() {
        for magic in [FLC_MAGIC, FLI_MAGIC] {
            for first in [0, 128, 256] {
                let bytes = sample(magic, first, &[(0xF100, 400_000), (FRAME_CHUNK, 1_000_000), (FRAME_CHUNK, 700_000)]);
                let expected = layout(&bytes).unwrap();
                assert_eq!(expected.frames, 2, "physical frames exceed declared count1");
                let mut reader = Count { inner: Cursor::new(&bytes), bytes: 0, reads: Vec::new(), short: usize::MAX };
                assert_eq!(layout_reader(&mut reader).unwrap(), expected);
                assert_reads_only_headers(&reader, &bytes);
                assert_eq!(reader.bytes, 146);
                assert_eq!(dimensions(&mut Cursor::new(&bytes)).unwrap(), (49, 31, 2));
            }
        }
    }

    #[test]
    fn exact_short_reads_and_legacy_truncation_validation_match_full_byte_layout() {
        let bytes = sample(FLC_MAGIC, 256, &[(FRAME_CHUNK, 500), (0xF100, 80), (FRAME_CHUNK, 300)]);
        let mut reader = Count { inner: Cursor::new(&bytes), bytes: 0, reads: Vec::new(), short: 1 };
        assert_eq!(layout_reader(&mut reader).unwrap(), layout(&bytes).unwrap());
        assert_reads_only_headers(&reader, &bytes);
        // Preserve existing metadata validation, including partial trailing
        // headers and declared bodies extending past EOF. Pixel validation
        // belongs to decode; metadata readers never pretend to decode them.
        for end in 0..bytes.len() {
            let actual = layout_reader(&mut Cursor::new(&bytes[..end])).map_err(|e| e.to_string());
            let expected = layout(&bytes[..end]).map_err(|e| e.to_string());
            assert_eq!(actual, expected, "truncated at{end}");
        }
        let mut bad = sample(FLC_MAGIC, 0, &[(FRAME_CHUNK, 6)]);
        bad[128..132].copy_from_slice(&5u32.to_le_bytes());
        assert!(matches!(layout_reader(&mut Cursor::new(&bad)), Err(FlcError::Truncated)));
        bad[4..6].copy_from_slice(&0u16.to_le_bytes());
        assert!(matches!(layout_reader(&mut Cursor::new(&bad)), Err(FlcError::NotFlc)));
    }

    #[test]
    fn chunk_header_disappearing_after_length_probe_is_reported_truncated() {
        struct Vanished(Cursor<Vec<u8>>);
        impl Read for Vanished {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                let left = 130usize.saturating_sub(self.0.position() as usize);
                let n = out.len().min(left);
                self.0.read(&mut out[..n])
            }
        }
        impl Seek for Vanished {
            fn seek(&mut self, at: SeekFrom) -> std::io::Result<u64> { self.0.seek(at) }
        }
        let bytes = sample(FLC_MAGIC, 0, &[(FRAME_CHUNK, 6)]);
        assert!(matches!(layout_reader(&mut Vanished(Cursor::new(bytes))), Err(FlcError::Truncated)));
    }

    #[test]
    fn dimensions_keeps_depth_validation_while_layout_preserves_opaque_header_metadata() {
        let mut bytes = sample(FLC_MAGIC, 0, &[(FRAME_CHUNK, 6)]);
        bytes[12..14].copy_from_slice(&16u16.to_le_bytes());
        assert_eq!(layout_reader(&mut Cursor::new(&bytes)).unwrap(), layout(&bytes).unwrap());
        assert!(matches!(dimensions(&mut Cursor::new(&bytes)), Err(FlcError::Depth(16))));
    }

    #[test]
    fn delta_flc_rejects_zero_width_without_div_by_zero_panic() {
        let mut body = Vec::new();
        // Subchunk: DELTA_FLC (7) with 1 line
        body.extend_from_slice(&8u32.to_le_bytes());
        body.extend_from_slice(&DELTA_FLC.to_le_bytes());
        body.extend_from_slice(&1u16.to_le_bytes());
        let frame_size = (16 + body.len()) as u32;
        let mut bytes = vec![0u8; 128];
        bytes[4..6].copy_from_slice(&FLC_MAGIC.to_le_bytes());
        bytes[6..8].copy_from_slice(&1u16.to_le_bytes());
        bytes[8..10].copy_from_slice(&0u16.to_le_bytes()); // width == 0
        bytes[10..12].copy_from_slice(&4u16.to_le_bytes());
        bytes[12..14].copy_from_slice(&8u16.to_le_bytes());
        bytes[80..84].copy_from_slice(&128u32.to_le_bytes());
        bytes.extend_from_slice(&frame_size.to_le_bytes());
        bytes.extend_from_slice(&FRAME_CHUNK.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // 1 subchunk
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 6]);
        bytes.extend_from_slice(&body);
        assert!(matches!(decode(&bytes), Err(FlcError::InChunk { chunk: DELTA_FLC, .. })));
    }

    #[test]
    fn decode_handles_uninitialized_0xcdcdcdcd_palette_chunk_size_safely() {
        let mut body = Vec::new();
        // Subchunk 1: COLOR_256 with Civ3's uninitialized 0xCDCDCDCD size (1 packet, skip 0, 1 colour = (11, 22, 33)).
        body.extend_from_slice(&0xCDCD_CDCDu32.to_le_bytes());
        body.extend_from_slice(&COLOR_256.to_le_bytes());
        body.extend_from_slice(&1u16.to_le_bytes()); // 1 packet
        body.push(0); // skip 0
        body.push(1); // 1 colour
        body.extend_from_slice(&[11, 22, 33]);
        // Subchunk 2: FLI_COPY for a 2x2 frame
        body.extend_from_slice(&10u32.to_le_bytes());
        body.extend_from_slice(&FLI_COPY.to_le_bytes());
        body.extend_from_slice(&[5, 6, 7, 8]);

        let frame_size = (16 + body.len()) as u32;
        let mut bytes = vec![0u8; 128];
        bytes[4..6].copy_from_slice(&FLC_MAGIC.to_le_bytes());
        bytes[6..8].copy_from_slice(&1u16.to_le_bytes());
        bytes[8..10].copy_from_slice(&2u16.to_le_bytes());
        bytes[10..12].copy_from_slice(&2u16.to_le_bytes());
        bytes[12..14].copy_from_slice(&8u16.to_le_bytes());
        bytes[80..84].copy_from_slice(&128u32.to_le_bytes());
        bytes.extend_from_slice(&frame_size.to_le_bytes());
        bytes.extend_from_slice(&FRAME_CHUNK.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes()); // 2 subchunks
        bytes.extend_from_slice(&50u16.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 6]);
        bytes.extend_from_slice(&body);

        let flc = decode(&bytes).unwrap();
        assert_eq!(flc.frames.len(), 1);
        assert_eq!(flc.frames[0].palette.get(0), Rgb(11, 22, 33));
        assert_eq!(flc.frames[0].pixels, vec![5, 6, 7, 8]);
    }

    #[test]
    fn decode_up_to_matches_full_decode_prefix() {
        let mut bytes = vec![0u8; 128];
        bytes[4..6].copy_from_slice(&FLC_MAGIC.to_le_bytes());
        bytes[6..8].copy_from_slice(&6u16.to_le_bytes());
        bytes[8..10].copy_from_slice(&2u16.to_le_bytes());
        bytes[10..12].copy_from_slice(&2u16.to_le_bytes());
        bytes[12..14].copy_from_slice(&8u16.to_le_bytes());
        bytes[80..84].copy_from_slice(&128u32.to_le_bytes());
        for f in 0..6u8 {
            let mut body = Vec::new();
            body.extend_from_slice(&10u32.to_le_bytes());
            body.extend_from_slice(&FLI_COPY.to_le_bytes());
            body.extend_from_slice(&[f + 1, f + 2, f + 3, f + 4]);
            let frame_size = (16 + body.len()) as u32;
            bytes.extend_from_slice(&frame_size.to_le_bytes());
            bytes.extend_from_slice(&FRAME_CHUNK.to_le_bytes());
            bytes.extend_from_slice(&1u16.to_le_bytes());
            bytes.extend_from_slice(&50u16.to_le_bytes());
            bytes.extend_from_slice(&[0u8; 6]);
            bytes.extend_from_slice(&body);
        }
        let full = decode(&bytes).unwrap();
        assert_eq!(full.frames.len(), 6);
        let partial = decode_up_to(&bytes, Some(2)).unwrap();
        assert_eq!(partial.frames.len(), 3, "0..=2 decoded");
        assert_eq!(partial.frames, full.frames[..3]);
        assert_eq!(decode_up_to(&bytes, None).unwrap().frames, full.frames);
    }

    #[test]
    #[ignore = "requires read-only CIV3_INSTALL assets"]
    fn real_flcs_match_full_byte_layout_and_read_only_chunk_headers() {
        let files = crate::GameFiles::complete(std::env::var("CIV3_INSTALL").expect("CIV3_INSTALL"));
        let names = [
            "Art/Units/Artillery/ArtilleryAttackA.flc", "Art/Units/Artillery/ArtilleryDefault.flc",
            "Art/Units/Artillery/ArtilleryRun.flc", "Art/Units/Artillery/ArtilleryDeath.flc",
            "Art/Units/Artillery/ArtilleryFortify.flc", "Art/Units/Artillery/ArtilleryFidget.flc",
            "Art/Units/Worker Modern Times/WorkerModernRun.flc", "Art/Units/Worker Modern Times/WorkerModernRoad.flc",
            "Art/Animations/Cursor/Cursor.flc", "Art/Animations/SDI/Laser.flc", "Art/Animations/SAM/SamAttackA.flc",
            "Art/Flics/BS_A01.flc", "Art/Flics/Al_c01.flc",
        ];
        let (mut full, mut bounded, mut frames) = (0, 0, 0);
        for name in names {
            let path = files.resolve(name).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            let expected = layout(&bytes).unwrap();
            let mut reader = Count { inner: std::fs::File::open(&path).unwrap(), bytes: 0, reads: Vec::new(), short: usize::MAX };
            let actual = layout_reader(&mut reader).unwrap();
            assert_eq!(actual, expected, "{name}");
            assert_reads_only_headers(&reader, &bytes);
            full += bytes.len(); bounded += reader.bytes; frames += actual.frames;
            eprintln!("{name}: full={} bounded={} frames={}", bytes.len(), reader.bytes, actual.frames);
        }
        eprintln!("FLC read-only parity:13files {frames}frames full={full}bytes bounded={bounded}bytes");
        assert!(bounded * 20 < full);
    }
}
