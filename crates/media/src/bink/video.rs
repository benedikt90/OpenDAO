//! Bink video packet decoding into YUV(A) 4:2:0 planes.
//!
//! Port of `Bink::BinkVideoTrack` in `src/video/bink.cpp`. Differences from the C++:
//! - Planes are stored with one extra 8x8 block of padding to the right and bottom, so 16x16
//!   blocks at the edges never write out of the row or buffer. The C++ uses the visible width
//!   as the stride and lets such writes wrap into the next (later overwritten) row.
//! - Motion vectors are checked against the whole 8x8 source area, not just its start.

use aurora::error::format_err;
use aurora::Result;

use super::bits::{BitReader, Huffman};
use super::tables::{HUFF_CODES, HUFF_LENGTHS, INTER_QUANT, INTRA_QUANT, PATTERNS, SCAN};

// Bundles (data types) used by the block decoder.
const SRC_BLOCK_TYPES: usize = 0;
const SRC_SUB_BLOCK_TYPES: usize = 1;
const SRC_COLORS: usize = 2;
const SRC_PATTERN: usize = 3;
const SRC_X_OFF: usize = 4;
const SRC_Y_OFF: usize = 5;
const SRC_INTRA_DC: usize = 6;
const SRC_INTER_DC: usize = 7;
const SRC_RUN: usize = 8;
const SRC_MAX: usize = 9;

// Block types.
const BLOCK_SKIP: u32 = 0;
const BLOCK_SCALED: u32 = 1;
const BLOCK_MOTION: u32 = 2;
const BLOCK_RUN: u32 = 3;
const BLOCK_RESIDUE: u32 = 4;
const BLOCK_INTRA: u32 = 5;
const BLOCK_FILL: u32 = 6;
const BLOCK_INTER: u32 = 7;
const BLOCK_PATTERN: u32 = 8;
const BLOCK_RAW: u32 = 9;

const RLE_LENS: [u32; 4] = [4, 8, 12, 32];

const IDENTITY: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// Symbol translation for a Huffman-coded bundle: which codebook, and the symbol map.
#[derive(Clone, Copy)]
struct Symbols {
    index: usize,
    table: [u8; 16],
}

impl Default for Symbols {
    fn default() -> Self {
        Symbols {
            index: 0,
            table: IDENTITY,
        }
    }
}

/// Buffered values for one data type, filled once per plane row and consumed per block.
#[derive(Default)]
struct Bundle {
    /// Bit lengths of the element count, for even and odd (chroma) planes.
    count_lengths: [u32; 2],
    count_length: u32,
    symbols: Symbols,
    data: Vec<u8>,
    /// Decoded-so-far end; `None` is the C++ null pointer.
    cur_dec: Option<usize>,
    /// Consumed-so-far position.
    cur_ptr: usize,
}

/// Plane geometry: block counts as in the C++, and the padded stride and row count.
#[derive(Clone, Copy)]
struct Geom {
    bw: usize,
    bh: usize,
    stride: usize,
    rows: usize,
}

fn int_log2(v: u32) -> u32 {
    31 - v.leading_zeros()
}

/// A plane and the current block position in it.
struct Plane<'a> {
    dest: &'a mut [u8],
    prev: &'a [u8],
    stride: usize,
    dpos: usize,
    ppos: usize,
}

impl Plane<'_> {
    fn advance(&mut self, blocks: usize) {
        self.dpos += 8 * blocks;
        self.ppos += 8 * blocks;
    }

    /// Fill a `w` by `h` area at the current block with `v`.
    fn fill(&mut self, w: usize, h: usize, v: u8) {
        for j in 0..h {
            let d = self.dpos + j * self.stride;
            self.dest[d..d + w].fill(v);
        }
    }

    /// Write `v` into the 2x2 pixel group at `(x, y)` of the current 16x16 block.
    fn put2x2(&mut self, x: usize, y: usize, v: u8) {
        let d = self.dpos + 2 * y * self.stride + 2 * x;
        self.dest[d] = v;
        self.dest[d + 1] = v;
        self.dest[d + self.stride] = v;
        self.dest[d + self.stride + 1] = v;
    }

    /// Write a value at 8x8 scan position `k` (`coordMap`).
    fn put8(&mut self, k: u8, v: u8) {
        let k = k as usize;
        let d = self.dpos + (k & 7) + (k >> 3) * self.stride;
        self.dest[d] = v;
    }

    /// Write a value at scan position `k` of the 8x8 grid of 2x2 cells of a 16x16 block.
    fn put16(&mut self, k: u8, v: u8) {
        let k = k as usize;
        self.put2x2(k & 7, k >> 3, v);
    }
}

/// One decoded plane set, cropped to the picture size. Chroma planes are `(w+1)/2` wide.
pub(super) struct Planes {
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
    pub alpha: Option<Vec<u8>>,
}

/// Decoder state for one Bink video track.
pub(super) struct VideoTrack {
    width: usize,
    height: usize,
    swap_planes: bool,
    has_alpha: bool,
    /// The FourCC (`BIKf`..`BIKi`); `BIKi` has an extra 32-bit word per plane.
    id: [u8; 4],
    luma: Geom,
    chroma: Geom,
    bundles: Vec<Bundle>,
    codebooks: Vec<Huffman>,
    col_high: [Symbols; 16],
    col_last: usize,
    /// Current and previous planes, in Y, U, V, A order.
    cur: [Vec<u8>; 4],
    old: [Vec<u8>; 4],
}

impl VideoTrack {
    pub fn new(width: u32, height: u32, swap_planes: bool, has_alpha: bool, id: [u8; 4]) -> Self {
        let (width, height) = (width as usize, height as usize);
        let bw = (width + 7) >> 3;
        let bh = (height + 7) >> 3;
        let cbw = (width + 15) >> 4;
        let cbh = (height + 15) >> 4;
        let luma = Geom {
            bw,
            bh,
            // One extra block: a 16x16 block may start in the last block column or row.
            stride: (bw + 1) * 8,
            rows: (bh + 1) * 8,
        };
        let chroma = Geom {
            bw: cbw,
            bh: cbh,
            stride: (cbw + 1) * 8,
            rows: (cbh + 1) * 8,
        };

        // Element-count bit lengths, per the C++ `initBundles`: index 0 is luma, 1 is chroma.
        // Element-count bit lengths: index 0 is for luma, index 1 for chroma.
        let cbw_of = [bw as u32, cbw as u32];
        let cw_of = [width as u32, (width >> 1) as u32];
        let mut bundles: Vec<Bundle> = (0..SRC_MAX).map(|_| Bundle::default()).collect();
        for i in 0..2 {
            let w = cw_of[i].max(8);
            let cb = cbw_of[i];
            let per_8x8 = int_log2((w >> 3) + 511) + 1;
            let per_16x16 = int_log2(((w + 7) >> 4) + 511) + 1;
            let colors = int_log2(cb * 64 + 511) + 1;
            let pattern = int_log2((cb << 3) + 511) + 1;
            let run = int_log2(cb * 48 + 511) + 1;
            bundles[SRC_BLOCK_TYPES].count_lengths[i] = per_8x8;
            bundles[SRC_SUB_BLOCK_TYPES].count_lengths[i] = per_16x16;
            bundles[SRC_COLORS].count_lengths[i] = colors;
            bundles[SRC_PATTERN].count_lengths[i] = pattern;
            for src in [SRC_X_OFF, SRC_Y_OFF, SRC_INTRA_DC, SRC_INTER_DC] {
                bundles[src].count_lengths[i] = per_8x8;
            }
            bundles[SRC_RUN].count_lengths[i] = run;
        }
        let blocks = bw * bh;
        for b in &mut bundles {
            b.data = vec![0u8; blocks * 64];
        }

        let luma_len = luma.stride * luma.rows;
        let chroma_len = chroma.stride * chroma.rows;
        let planes = || {
            [
                vec![0u8; luma_len],
                vec![0u8; chroma_len],
                vec![0u8; chroma_len],
                vec![255u8; luma_len],
            ]
        };
        let codebooks = (0..16)
            .map(|i| Huffman::new(&HUFF_LENGTHS[i], &HUFF_CODES[i]))
            .collect();

        VideoTrack {
            width,
            height,
            swap_planes,
            has_alpha,
            id,
            luma,
            chroma,
            bundles,
            codebooks,
            col_high: [Symbols::default(); 16],
            col_last: 0,
            cur: planes(),
            old: planes(),
        }
    }

    /// Decode one video packet and return its planes; the packet becomes the reference frame.
    pub fn decode_frame(&mut self, bits: &mut BitReader) -> Result<Planes> {
        if self.has_alpha {
            if self.id == *b"BIKi" {
                bits.skip(32)?;
            }
            self.decode_plane(bits, 3, false)?;
        }

        if self.id == *b"BIKi" {
            bits.skip(32)?;
        }

        for i in 0..3 {
            let plane = if i == 0 || !self.swap_planes {
                i
            } else {
                i ^ 3
            };
            self.decode_plane(bits, plane, i != 0)?;

            if bits.pos() >= bits.size() {
                break;
            }
        }

        let out = self.cropped();
        for i in 0..4 {
            std::mem::swap(&mut self.cur[i], &mut self.old[i]);
        }
        Ok(out)
    }

    fn cropped(&self) -> Planes {
        let (w, h) = (self.width, self.height);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let crop = |plane: &[u8], geom: Geom, pw: usize, ph: usize| {
            let mut out = Vec::with_capacity(pw * ph);
            for y in 0..ph {
                out.extend_from_slice(&plane[y * geom.stride..y * geom.stride + pw]);
            }
            out
        };
        Planes {
            y: crop(&self.cur[0], self.luma, w, h),
            u: crop(&self.cur[1], self.chroma, cw, ch),
            v: crop(&self.cur[2], self.chroma, cw, ch),
            alpha: self.has_alpha.then(|| crop(&self.cur[3], self.luma, w, h)),
        }
    }

    fn decode_plane(&mut self, bits: &mut BitReader, plane: usize, is_chroma: bool) -> Result<()> {
        let geom = if is_chroma { self.chroma } else { self.luma };
        // Take the buffers out so the block decoder can borrow `self` mutably.
        let mut dest = std::mem::take(&mut self.cur[plane]);
        let prev = std::mem::take(&mut self.old[plane]);
        let res = self.decode_plane_blocks(bits, &mut dest, &prev, geom, is_chroma);
        self.cur[plane] = dest;
        self.old[plane] = prev;
        res
    }

    fn decode_plane_blocks(
        &mut self,
        bits: &mut BitReader,
        dest: &mut [u8],
        prev: &[u8],
        geom: Geom,
        is_chroma: bool,
    ) -> Result<()> {
        for src in 0..SRC_MAX {
            self.bundles[src].count_length = self.bundles[src].count_lengths[is_chroma as usize];
            self.read_bundle(bits, src)?;
        }

        let mut pl = Plane {
            dest,
            prev,
            stride: geom.stride,
            dpos: 0,
            ppos: 0,
        };

        for block_y in 0..geom.bh {
            self.read_block_types(bits, SRC_BLOCK_TYPES)?;
            self.read_block_types(bits, SRC_SUB_BLOCK_TYPES)?;
            self.read_colors(bits)?;
            self.read_patterns(bits)?;
            self.read_motion_values(bits, SRC_X_OFF)?;
            self.read_motion_values(bits, SRC_Y_OFF)?;
            self.read_dcs(bits, SRC_INTRA_DC, 11, false)?;
            self.read_dcs(bits, SRC_INTER_DC, 11, true)?;
            self.read_runs(bits)?;

            pl.dpos = 8 * block_y * geom.stride;
            pl.ppos = pl.dpos;

            let mut block_x = 0;
            while block_x < geom.bw {
                let block_type = self.bundle_value(SRC_BLOCK_TYPES)? as u32;

                // A 16x16 block on an odd row is the lower half of one decoded on the row above.
                if (block_y & 1) == 1 && block_type == BLOCK_SCALED {
                    block_x += 2;
                    pl.advance(2);
                    continue;
                }

                match block_type {
                    BLOCK_SKIP => block_skip(&mut pl),
                    BLOCK_SCALED => {
                        self.block_scaled(bits, &mut pl)?;
                        block_x += 1;
                        pl.advance(1);
                    }
                    BLOCK_MOTION => self.block_motion(&mut pl)?,
                    BLOCK_RUN => self.block_run(bits, &mut pl)?,
                    BLOCK_RESIDUE => self.block_residue(bits, &mut pl)?,
                    BLOCK_INTRA => self.block_intra(bits, &mut pl)?,
                    BLOCK_FILL => self.block_fill(&mut pl)?,
                    BLOCK_INTER => self.block_inter(bits, &mut pl)?,
                    BLOCK_PATTERN => self.block_pattern(&mut pl)?,
                    BLOCK_RAW => self.block_raw(&mut pl)?,
                    other => return format_err(format!("Bink: unknown block type {other}")),
                }

                block_x += 1;
                pl.advance(1);
            }
        }

        bits.align32()
    }

    fn read_bundle(&mut self, bits: &mut BitReader, src: usize) -> Result<()> {
        if src == SRC_COLORS {
            for i in 0..16 {
                self.col_high[i] = read_symbols(bits)?;
            }
            self.col_last = 0;
        }

        if src != SRC_INTRA_DC && src != SRC_INTER_DC {
            self.bundles[src].symbols = read_symbols(bits)?;
        }

        let b = &mut self.bundles[src];
        b.cur_dec = Some(0);
        b.cur_ptr = 0;
        Ok(())
    }

    fn get_symbol(&self, bits: &mut BitReader, symbols: &Symbols) -> Result<u8> {
        let idx = self.codebooks[symbols.index].decode(bits)?;
        Ok(symbols.table[idx as usize])
    }

    /// Element count for a bundle, read from the bit stream when the previous batch is used up.
    fn read_bundle_count(&mut self, bits: &mut BitReader, src: usize) -> Result<usize> {
        let b = &mut self.bundles[src];
        match b.cur_dec {
            None => return Ok(0),
            Some(dec) if dec > b.cur_ptr => return Ok(0),
            _ => {}
        }
        let n = bits.bits(b.count_length)?;
        if n == 0 {
            b.cur_dec = None;
        }
        Ok(n as usize)
    }

    /// The next value of a bundle, with the C++ `getBundleValue` widening.
    fn bundle_value(&mut self, src: usize) -> Result<i32> {
        let b = &mut self.bundles[src];
        let p = b.cur_ptr;
        let bytes = b.data.get(p..p + 2).or_else(|| b.data.get(p..p + 1));
        let Some(bytes) = bytes else {
            return format_err("Bink: bundle read out of range");
        };
        if src < SRC_X_OFF || src == SRC_RUN {
            b.cur_ptr = p + 1;
            Ok(bytes[0] as i32)
        } else if src == SRC_X_OFF || src == SRC_Y_OFF {
            b.cur_ptr = p + 1;
            Ok(bytes[0] as i8 as i32)
        } else {
            let Some(&[lo, hi]) = bytes.first_chunk::<2>() else {
                return format_err("Bink: bundle read out of range");
            };
            b.cur_ptr = p + 2;
            Ok(i16::from_le_bytes([lo, hi]) as i32)
        }
    }

    /// `n` raw bytes from a bundle's colour data, advancing its read pointer.
    fn take_bytes(&mut self, src: usize, n: usize) -> Result<&[u8]> {
        let b = &mut self.bundles[src];
        let start = b.cur_ptr;
        let end = start + n;
        if end > b.data.len() {
            return format_err("Bink: raw block out of range");
        }
        b.cur_ptr = end;
        Ok(&b.data[start..end])
    }

    fn read_block_types(&mut self, bits: &mut BitReader, src: usize) -> Result<()> {
        let n = self.read_bundle_count(bits, src)?;
        if n == 0 {
            return Ok(());
        }
        let (dec, dec_end) = self.reserve(src, n)?;

        if bits.bit()? == 1 {
            let v = bits.bits(4)? as u8;
            self.bundles[src].data[dec..dec_end].fill(v);
            self.bundles[src].cur_dec = Some(dec_end);
            return Ok(());
        }

        let symbols = self.bundles[src].symbols;
        let mut cur = dec;
        let mut last = 0u8;
        loop {
            let v = self.get_symbol(bits, &symbols)?;
            if v < 12 {
                last = v;
                self.put_byte(src, &mut cur, v, dec_end)?;
            } else {
                let run = RLE_LENS[(v - 12) as usize] as usize;
                if cur + run > dec_end {
                    return format_err("Bink: block type run out of bounds");
                }
                self.bundles[src].data[cur..cur + run].fill(last);
                cur += run;
            }
            if cur >= dec_end {
                break;
            }
        }
        self.bundles[src].cur_dec = Some(cur);
        Ok(())
    }

    fn read_patterns(&mut self, bits: &mut BitReader) -> Result<()> {
        let src = SRC_PATTERN;
        let n = self.read_bundle_count(bits, src)?;
        if n == 0 {
            return Ok(());
        }
        let (dec, dec_end) = self.reserve(src, n)?;
        let mut cur = dec;
        while cur < dec_end {
            let symbols = self.bundles[src].symbols;
            let lo = self.get_symbol(bits, &symbols)?;
            let hi = self.get_symbol(bits, &symbols)?;
            self.bundles[src].data[cur] = lo | (hi << 4);
            cur += 1;
        }
        self.bundles[src].cur_dec = Some(cur);
        Ok(())
    }

    fn read_colors(&mut self, bits: &mut BitReader) -> Result<()> {
        let src = SRC_COLORS;
        let n = self.read_bundle_count(bits, src)?;
        if n == 0 {
            return Ok(());
        }
        let (dec, dec_end) = self.reserve(src, n)?;

        if bits.bit()? == 1 {
            let v = self.read_color(bits)?;
            self.bundles[src].data[dec..dec_end].fill(v);
            self.bundles[src].cur_dec = Some(dec_end);
            return Ok(());
        }

        let mut cur = dec;
        while cur < dec_end {
            let v = self.read_color(bits)?;
            self.bundles[src].data[cur] = v;
            cur += 1;
        }
        self.bundles[src].cur_dec = Some(cur);
        Ok(())
    }

    /// One colour value: a high nibble from the codebook chosen by the previous high nibble,
    /// then a low nibble. Pixel values are remapped to signed-ish range unless BIKi.
    fn read_color(&mut self, bits: &mut BitReader) -> Result<u8> {
        let high_sym = self.col_high[self.col_last];
        let high = self.get_symbol(bits, &high_sym)?;
        self.col_last = high as usize;
        let symbols = self.bundles[SRC_COLORS].symbols;
        let low = self.get_symbol(bits, &symbols)?;
        let mut v = ((high as u32) << 4 | low as u32) as u8;
        if self.id != *b"BIKi" {
            let sign = ((v as i8) as i32) >> 7;
            v = ((((v & 0x7F) as i32) ^ sign) - sign) as u8;
            v = v.wrapping_add(0x80);
        }
        Ok(v)
    }

    fn read_runs(&mut self, bits: &mut BitReader) -> Result<()> {
        let src = SRC_RUN;
        let n = self.read_bundle_count(bits, src)?;
        if n == 0 {
            return Ok(());
        }
        let (dec, dec_end) = self.reserve(src, n)?;
        if bits.bit()? == 1 {
            let v = bits.bits(4)? as u8;
            self.bundles[src].data[dec..dec_end].fill(v);
            self.bundles[src].cur_dec = Some(dec_end);
            return Ok(());
        }
        let symbols = self.bundles[src].symbols;
        let mut cur = dec;
        while cur < dec_end {
            self.bundles[src].data[cur] = self.get_symbol(bits, &symbols)?;
            cur += 1;
        }
        self.bundles[src].cur_dec = Some(cur);
        Ok(())
    }

    fn read_motion_values(&mut self, bits: &mut BitReader, src: usize) -> Result<()> {
        let n = self.read_bundle_count(bits, src)?;
        if n == 0 {
            return Ok(());
        }
        let (dec, dec_end) = self.reserve(src, n)?;

        if bits.bit()? == 1 {
            let mut v = bits.bits(4)? as i32;
            if v != 0 {
                let sign = -(bits.bit()? as i32);
                v = (v ^ sign) - sign;
            }
            self.bundles[src].data[dec..dec_end].fill(v as u8);
            self.bundles[src].cur_dec = Some(dec_end);
            return Ok(());
        }

        let symbols = self.bundles[src].symbols;
        let mut cur = dec;
        loop {
            let mut v = self.get_symbol(bits, &symbols)? as i32;
            if v != 0 {
                let sign = -(bits.bit()? as i32);
                v = (v ^ sign) - sign;
            }
            self.bundles[src].data[cur] = v as u8;
            cur += 1;
            if cur >= dec_end {
                break;
            }
        }
        self.bundles[src].cur_dec = Some(cur);
        Ok(())
    }

    fn read_dcs(
        &mut self,
        bits: &mut BitReader,
        src: usize,
        start_bits: u32,
        has_sign: bool,
    ) -> Result<()> {
        let length = self.read_bundle_count(bits, src)?;
        if length == 0 {
            return Ok(());
        }
        let dec = self.bundles[src].cur_dec.unwrap_or(0);
        if dec + 2 * length > self.bundles[src].data.len() {
            return format_err("Bink: DC values out of bounds");
        }
        let data = &mut self.bundles[src].data;
        let mut out = dec;

        let mut v = bits.bits(start_bits - has_sign as u32)? as i32;
        if v != 0 && has_sign {
            let sign = -(bits.bit()? as i32);
            v = (v ^ sign) - sign;
        }
        put_i16(data, &mut out, v);
        let rest = length - 1;

        for i in (0..rest).step_by(8) {
            let length2 = (rest - i).min(8);
            let b_size = bits.bits(4)?;
            if b_size != 0 {
                for _ in 0..length2 {
                    let mut v2 = bits.bits(b_size)? as i32;
                    if v2 != 0 {
                        let sign = -(bits.bit()? as i32);
                        v2 = (v2 ^ sign) - sign;
                    }
                    v += v2;
                    put_i16(data, &mut out, v);
                    if !(-32768..=32767).contains(&v) {
                        return format_err(format!("Bink: DC value out of bounds: {v}"));
                    }
                }
            } else {
                for _ in 0..length2 {
                    put_i16(data, &mut out, v);
                }
            }
        }

        self.bundles[src].cur_dec = Some(out);
        Ok(())
    }

    /// Reserve `n` decoded elements of a bundle: returns `(start, end)` byte offsets.
    fn reserve(&self, src: usize, n: usize) -> Result<(usize, usize)> {
        let b = &self.bundles[src];
        let dec = b.cur_dec.unwrap_or(0);
        let end = dec + n;
        if end > b.data.len() {
            return format_err(format!("Bink: bundle {src} overflow"));
        }
        Ok((dec, end))
    }

    fn put_byte(&mut self, src: usize, cur: &mut usize, v: u8, dec_end: usize) -> Result<()> {
        if *cur >= dec_end {
            return format_err("Bink: bundle overflow");
        }
        self.bundles[src].data[*cur] = v;
        *cur += 1;
        Ok(())
    }

    fn block_scaled(&mut self, bits: &mut BitReader, pl: &mut Plane) -> Result<()> {
        match self.bundle_value(SRC_SUB_BLOCK_TYPES)? as u32 {
            BLOCK_RUN => self.block_scaled_run(bits, pl),
            BLOCK_INTRA => self.block_scaled_intra(bits, pl),
            BLOCK_FILL => {
                let v = self.bundle_colour()?;
                pl.fill(16, 16, v);
                Ok(())
            }
            BLOCK_PATTERN => self.block_scaled_pattern(pl),
            BLOCK_RAW => self.block_scaled_raw(pl),
            other => format_err(format!("Bink: invalid 16x16 block type {other}")),
        }
    }

    fn bundle_colour(&mut self) -> Result<u8> {
        Ok(self.bundle_value(SRC_COLORS)? as u8)
    }

    fn block_scaled_run(&mut self, bits: &mut BitReader, pl: &mut Plane) -> Result<()> {
        let scan = &PATTERNS[bits.bits(4)? as usize];
        let mut i = 0usize;
        let mut sc = 0usize;
        loop {
            let run = self.bundle_value(SRC_RUN)? as usize + 1;
            i += run;
            if i > 64 {
                return format_err("Bink: run went out of bounds");
            }
            if bits.bit()? == 1 {
                let v = self.bundle_colour()?;
                for _ in 0..run {
                    pl.put16(scan[sc], v);
                    sc += 1;
                }
            } else {
                for _ in 0..run {
                    let v = self.bundle_colour()?;
                    pl.put16(scan[sc], v);
                    sc += 1;
                }
            }
            if i >= 63 {
                break;
            }
        }
        if i == 63 {
            let v = self.bundle_colour()?;
            pl.put16(scan[sc], v);
        }
        Ok(())
    }

    fn block_scaled_intra(&mut self, bits: &mut BitReader, pl: &mut Plane) -> Result<()> {
        let mut block = [0i16; 64];
        block[0] = self.bundle_value(SRC_INTRA_DC)? as i16;
        read_dct_coeffs(bits, &mut block, true)?;
        idct(&mut block);
        for j in 0..8 {
            for i in 0..8 {
                pl.put2x2(i, j, block[j * 8 + i] as u8);
            }
        }
        Ok(())
    }

    fn block_scaled_pattern(&mut self, pl: &mut Plane) -> Result<()> {
        let col = [self.bundle_colour()?, self.bundle_colour()?];
        for j in 0..8 {
            let mut v = self.bundle_value(SRC_PATTERN)? as u8;
            for i in 0..8 {
                pl.put2x2(i, j, col[(v & 1) as usize]);
                v >>= 1;
            }
        }
        Ok(())
    }

    fn block_scaled_raw(&mut self, pl: &mut Plane) -> Result<()> {
        for j in 0..8 {
            let mut row = [0u8; 8];
            row.copy_from_slice(self.take_bytes(SRC_COLORS, 8)?);
            for (i, &v) in row.iter().enumerate() {
                pl.put2x2(i, j, v);
            }
        }
        Ok(())
    }

    fn block_motion(&mut self, pl: &mut Plane) -> Result<()> {
        let x_off = self.bundle_value(SRC_X_OFF)? as isize;
        let y_off = self.bundle_value(SRC_Y_OFF)? as isize;
        let stride = pl.stride;
        let src = pl.ppos as isize + y_off * stride as isize + x_off;
        let in_bounds = src >= 0 && {
            let end = src as usize + 7 * stride + 8;
            end <= pl.prev.len()
        };
        if !in_bounds {
            return format_err(format!("Bink: copy out of bounds ({x_off}, {y_off})"));
        }
        let src = src as usize;
        for j in 0..8 {
            let d = pl.dpos + j * stride;
            let s = src + j * stride;
            pl.dest[d..d + 8].copy_from_slice(&pl.prev[s..s + 8]);
        }
        Ok(())
    }

    fn block_run(&mut self, bits: &mut BitReader, pl: &mut Plane) -> Result<()> {
        let scan = &PATTERNS[bits.bits(4)? as usize];
        let mut i = 0usize;
        let mut sc = 0usize;
        loop {
            let run = self.bundle_value(SRC_RUN)? as usize + 1;
            i += run;
            if i > 64 {
                return format_err("Bink: run went out of bounds");
            }
            if bits.bit()? == 1 {
                let v = self.bundle_colour()?;
                for _ in 0..run {
                    pl.put8(scan[sc], v);
                    sc += 1;
                }
            } else {
                for _ in 0..run {
                    let v = self.bundle_colour()?;
                    pl.put8(scan[sc], v);
                    sc += 1;
                }
            }
            if i >= 63 {
                break;
            }
        }
        if i == 63 {
            let v = self.bundle_colour()?;
            pl.put8(scan[sc], v);
        }
        Ok(())
    }

    fn block_residue(&mut self, bits: &mut BitReader, pl: &mut Plane) -> Result<()> {
        self.block_motion(pl)?;
        let masks = bits.bits(7)? as i32;
        let mut block = [0i16; 64];
        read_residue(bits, &mut block, masks)?;
        let stride = pl.stride;
        for i in 0..8 {
            let d = pl.dpos + i * stride;
            for j in 0..8 {
                pl.dest[d + j] = pl.dest[d + j].wrapping_add(block[i * 8 + j] as u8);
            }
        }
        Ok(())
    }

    fn block_intra(&mut self, bits: &mut BitReader, pl: &mut Plane) -> Result<()> {
        let mut block = [0i16; 64];
        block[0] = self.bundle_value(SRC_INTRA_DC)? as i16;
        read_dct_coeffs(bits, &mut block, true)?;
        idct_put(pl, &block);
        Ok(())
    }

    fn block_fill(&mut self, pl: &mut Plane) -> Result<()> {
        let v = self.bundle_colour()?;
        pl.fill(8, 8, v);
        Ok(())
    }

    fn block_inter(&mut self, bits: &mut BitReader, pl: &mut Plane) -> Result<()> {
        self.block_motion(pl)?;
        let mut block = [0i16; 64];
        block[0] = self.bundle_value(SRC_INTER_DC)? as i16;
        read_dct_coeffs(bits, &mut block, false)?;
        idct_add(pl, &mut block);
        Ok(())
    }

    fn block_pattern(&mut self, pl: &mut Plane) -> Result<()> {
        let col = [self.bundle_colour()?, self.bundle_colour()?];
        let stride = pl.stride;
        for i in 0..8 {
            let mut v = self.bundle_value(SRC_PATTERN)? as u8;
            let d = pl.dpos + i * stride;
            for j in 0..8 {
                pl.dest[d + j] = col[(v & 1) as usize];
                v >>= 1;
            }
        }
        Ok(())
    }

    fn block_raw(&mut self, pl: &mut Plane) -> Result<()> {
        let stride = pl.stride;
        for i in 0..8 {
            let mut row = [0u8; 8];
            row.copy_from_slice(self.take_bytes(SRC_COLORS, 8)?);
            let d = pl.dpos + i * stride;
            pl.dest[d..d + 8].copy_from_slice(&row);
        }
        Ok(())
    }
}

/// Store a DC value as little-endian i16 at `*pos`, advancing it.
fn put_i16(data: &mut [u8], pos: &mut usize, v: i32) {
    let [lo, hi] = (v as i16).to_le_bytes();
    data[*pos] = lo;
    data[*pos + 1] = hi;
    *pos += 2;
}

/// `block_skip`: copy the 8x8 block from the previous frame.
fn block_skip(pl: &mut Plane) {
    let stride = pl.stride;
    for j in 0..8 {
        let d = pl.dpos + j * stride;
        let s = pl.ppos + j * stride;
        pl.dest[d..d + 8].copy_from_slice(&pl.prev[s..s + 8]);
    }
}

/// Read a symbol translation for a Huffman-coded bundle (C++ `readHuffman`).
fn read_symbols(bits: &mut BitReader) -> Result<Symbols> {
    let index = bits.bits(4)? as usize;
    let mut sym = Symbols {
        index,
        table: IDENTITY,
    };
    if index == 0 {
        // The first codebook always gives raw nibbles.
        return Ok(sym);
    }

    if bits.bit()? == 1 {
        // Explicit symbol selection, then the unused symbols in ascending order.
        let mut has = [false; 16];
        let mut length = bits.bits(3)? as usize;
        for i in 0..=length {
            let s = bits.bits(4)? as usize;
            sym.table[i] = s as u8;
            has[s] = true;
        }
        for (i, &seen) in has.iter().enumerate() {
            if seen {
                continue;
            }
            length += 1;
            if length > 15 {
                return format_err("Bink: invalid Huffman symbol selection");
            }
            sym.table[length] = i as u8;
        }
        return Ok(sym);
    }

    // Symbol shuffling: a sequence of merges of interleaved halves.
    let depth = bits.bits(2)?;
    let mut inp = IDENTITY;
    let mut out = [0u8; 16];
    for i in 0..=depth {
        let size = 1usize << i;
        let src = inp;
        for j in (0..16).step_by(size * 2) {
            merge_symbols(bits, &mut out[j..], &src[j..], size)?;
        }
        std::mem::swap(&mut inp, &mut out);
    }
    sym.table = inp;
    Ok(sym)
}

/// Merge two sorted runs of `size` symbols, choosing from either run per bit.
fn merge_symbols(bits: &mut BitReader, dst: &mut [u8], src: &[u8], size: usize) -> Result<()> {
    let mut s1 = 0usize;
    let mut s2 = size;
    let mut size1 = size;
    let mut size2 = size;
    let mut d = 0usize;
    loop {
        if bits.bit()? == 0 {
            dst[d] = src[s1];
            s1 += 1;
            size1 -= 1;
        } else {
            dst[d] = src[s2];
            s2 += 1;
            size2 -= 1;
        }
        d += 1;
        if size1 == 0 || size2 == 0 {
            break;
        }
    }
    while size1 > 0 {
        dst[d] = src[s1];
        s1 += 1;
        size1 -= 1;
        d += 1;
    }
    while size2 > 0 {
        dst[d] = src[s2];
        s2 += 1;
        size2 -= 1;
        d += 1;
    }
    Ok(())
}

/// Read the DCT coefficients of an 8x8 block (C++ `readDCTCoeffs`).
fn read_dct_coeffs(bits: &mut BitReader, block: &mut [i16; 64], is_intra: bool) -> Result<()> {
    let mut coef_count = 0usize;
    let mut coef_idx = [0usize; 64];

    let mut list_start = 64usize;
    let mut list_end = 64usize;

    let mut coef_list = [0i32; 128];
    let mut mode_list = [0i32; 128];
    for (c, m) in [(4, 0), (24, 0), (44, 0), (1, 3), (2, 3), (3, 3)] {
        coef_list[list_end] = c;
        mode_list[list_end] = m;
        list_end += 1;
    }

    let mut nbits = bits.bits(4)? as i32 - 1;
    let mut mask = 1i32 << nbits.max(0);
    while nbits >= 0 {
        let mut list_pos = list_start;

        while list_pos < list_end {
            if (mode_list[list_pos] | coef_list[list_pos]) == 0 || bits.bit()? == 0 {
                list_pos += 1;
                continue;
            }

            let mut ccoef = coef_list[list_pos];
            let mode = mode_list[list_pos];

            match mode {
                0 | 2 => {
                    if mode == 0 {
                        coef_list[list_pos] = ccoef + 4;
                        mode_list[list_pos] = 1;
                    } else {
                        coef_list[list_pos] = 0;
                        mode_list[list_pos] = 0;
                        list_pos += 1;
                    }
                    for _ in 0..4 {
                        if bits.bit()? == 1 {
                            list_start -= 1;
                            coef_list[list_start] = ccoef;
                            mode_list[list_start] = 3;
                        } else {
                            let t = read_coef_value(bits, nbits, mask)?;
                            block[SCAN[ccoef as usize] as usize] = t as i16;
                            coef_idx[coef_count] = ccoef as usize;
                            coef_count += 1;
                        }
                        ccoef += 1;
                    }
                }
                1 => {
                    mode_list[list_pos] = 2;
                    for _ in 0..3 {
                        ccoef += 4;
                        coef_list[list_end] = ccoef;
                        mode_list[list_end] = 2;
                        list_end += 1;
                    }
                }
                3 => {
                    let t = read_coef_value(bits, nbits, mask)?;
                    block[SCAN[ccoef as usize] as usize] = t as i16;
                    coef_idx[coef_count] = ccoef as usize;
                    coef_count += 1;
                    coef_list[list_pos] = 0;
                    mode_list[list_pos] = 0;
                    list_pos += 1;
                }
                _ => {}
            }
        }

        mask >>= 1;
        nbits -= 1;
    }

    let quant_idx = bits.bits(4)? as usize;
    let quant = if is_intra {
        &INTRA_QUANT[quant_idx]
    } else {
        &INTER_QUANT[quant_idx]
    };
    block[0] = dequant(block[0], quant[0], true);

    for &idx in coef_idx.iter().take(coef_count) {
        let pos = SCAN[idx] as usize;
        block[pos] = dequant(block[pos], quant[idx], false);
    }
    Ok(())
}

/// A coefficient magnitude with its sign, as the C++ `readDCTCoeffs` inner branch.
fn read_coef_value(bits: &mut BitReader, nbits: i32, mask: i32) -> Result<i32> {
    if nbits == 0 {
        Ok(1 - ((bits.bit()? as i32) << 1))
    } else {
        let t = bits.bits(nbits as u32)? as i32 | mask;
        let sign = -(bits.bit()? as i32);
        Ok((t ^ sign) - sign)
    }
}

/// Dequantise one coefficient (C++ `dequant`).
fn dequant(input: i16, quant: u32, dc: bool) -> i16 {
    let prod = (input as i32 as u32).wrapping_mul(quant) as i32;
    let mut res = prod >> 11;
    if !dc {
        res = res.clamp(-32768, 32767);
    }
    res as i16
}

/// Read a residue block (C++ `readResidue`). `masks_count` limits the number of refinements.
fn read_residue(bits: &mut BitReader, block: &mut [i16; 64], masks_count: i32) -> Result<()> {
    let mut masks_count = masks_count;
    let mut nz_coeff = [0usize; 64];
    let mut nz_count = 0usize;

    let mut list_start = 64usize;
    let mut list_end = 64usize;

    let mut coef_list = [0i32; 128];
    let mut mode_list = [0i32; 128];
    for (c, m) in [(4, 0), (24, 0), (44, 0), (0, 2)] {
        coef_list[list_end] = c;
        mode_list[list_end] = m;
        list_end += 1;
    }

    let mut mask = 1i32 << bits.bits(3)?;
    while mask != 0 {
        for &pos in &nz_coeff[..nz_count] {
            if bits.bit()? == 0 {
                continue;
            }
            if block[pos] < 0 {
                block[pos] = block[pos].wrapping_sub(mask as i16);
            } else {
                block[pos] = block[pos].wrapping_add(mask as i16);
            }
            masks_count -= 1;
            if masks_count < 0 {
                return Ok(());
            }
        }

        let mut list_pos = list_start;
        while list_pos < list_end {
            if (coef_list[list_pos] | mode_list[list_pos]) == 0 || bits.bit()? == 0 {
                list_pos += 1;
                continue;
            }

            let mut ccoef = coef_list[list_pos];
            let mode = mode_list[list_pos];

            match mode {
                0 | 2 => {
                    if mode == 0 {
                        coef_list[list_pos] = ccoef + 4;
                        mode_list[list_pos] = 1;
                    } else {
                        coef_list[list_pos] = 0;
                        mode_list[list_pos] = 0;
                        list_pos += 1;
                    }
                    for _ in 0..4 {
                        if bits.bit()? == 1 {
                            list_start -= 1;
                            coef_list[list_start] = ccoef;
                            mode_list[list_start] = 3;
                        } else {
                            let pos = SCAN[ccoef as usize] as usize;
                            nz_coeff[nz_count] = pos;
                            nz_count += 1;
                            let sign = -(bits.bit()? as i32);
                            block[pos] = ((mask ^ sign) - sign) as i16;
                            masks_count -= 1;
                            if masks_count < 0 {
                                return Ok(());
                            }
                        }
                        ccoef += 1;
                    }
                }
                1 => {
                    mode_list[list_pos] = 2;
                    for _ in 0..3 {
                        ccoef += 4;
                        coef_list[list_end] = ccoef;
                        mode_list[list_end] = 2;
                        list_end += 1;
                    }
                }
                3 => {
                    let pos = SCAN[ccoef as usize] as usize;
                    nz_coeff[nz_count] = pos;
                    nz_count += 1;
                    let sign = -(bits.bit()? as i32);
                    block[pos] = ((mask ^ sign) - sign) as i16;
                    coef_list[list_pos] = 0;
                    mode_list[list_pos] = 0;
                    list_pos += 1;
                    masks_count -= 1;
                    if masks_count < 0 {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }

        mask >>= 1;
    }
    Ok(())
}

/// The 1-D inverse transform of the Bink IDCT, on raw integers.
fn idct_1d(s: [i32; 8]) -> [i32; 8] {
    const A1: i32 = 2896; // (1/sqrt(2)) << 12
    const A2: i32 = 2217;
    const A3: i32 = 3784;
    const A4: i32 = -5352;

    let a0 = s[0] + s[4];
    let a1 = s[0] - s[4];
    let a2 = s[2] + s[6];
    let a3 = (A1 * (s[2] - s[6])) >> 11;
    let a4 = s[5] + s[3];
    let a5 = s[5] - s[3];
    let a6 = s[1] + s[7];
    let a7 = s[1] - s[7];
    let b0 = a4 + a6;
    let b1 = (A3 * (a5 + a7)) >> 11;
    let b2 = ((A4 * a5) >> 11) - b0 + b1;
    let b3 = ((A1 * (a6 - a4)) >> 11) - b2;
    let b4 = ((A2 * a7) >> 11) + b3 - b1;
    [
        a0 + a2 + b0,
        a1 + a3 - a2 + b2,
        a1 - a3 + a2 + b3,
        a0 - a2 - b4,
        a0 - a2 + b4,
        a1 - a3 + a2 - b3,
        a1 + a3 - a2 - b2,
        a0 + a2 - b0,
    ]
}

/// Row rounding of the second pass.
fn munge_row(x: i32) -> i32 {
    (x + 0x7F) >> 8
}

/// First pass of the IDCT: columns, stored as 16-bit like the C++ `temp` array.
fn idct_columns(block: &[i16; 64]) -> [i16; 64] {
    let mut temp = [0i16; 64];
    for i in 0..8 {
        if (1..8).all(|k| block[i + 8 * k] == 0) {
            for k in 0..8 {
                temp[i + 8 * k] = block[i];
            }
        } else {
            let col: [i32; 8] = std::array::from_fn(|k| block[i + 8 * k] as i32);
            let out = idct_1d(col);
            for k in 0..8 {
                temp[i + 8 * k] = out[k] as i16;
            }
        }
    }
    temp
}

/// The full 2-D IDCT, in place (C++ `IDCT`).
fn idct(block: &mut [i16; 64]) {
    let temp = idct_columns(block);
    for i in 0..8 {
        let row: [i32; 8] = std::array::from_fn(|k| temp[8 * i + k] as i32);
        let out = idct_1d(row);
        for (k, &v) in out.iter().enumerate() {
            block[8 * i + k] = munge_row(v) as i16;
        }
    }
}

/// IDCT and store into the plane (C++ `IDCTPut`). Values wrap to 8 bits, as in the C++.
fn idct_put(pl: &mut Plane, block: &[i16; 64]) {
    let temp = idct_columns(block);
    let stride = pl.stride;
    for i in 0..8 {
        let row: [i32; 8] = std::array::from_fn(|k| temp[8 * i + k] as i32);
        let out = idct_1d(row);
        let d = pl.dpos + i * stride;
        for (k, &v) in out.iter().enumerate() {
            pl.dest[d + k] = munge_row(v) as u8;
        }
    }
}

/// IDCT and add to the plane (C++ `IDCTAdd`).
fn idct_add(pl: &mut Plane, block: &mut [i16; 64]) {
    idct(block);
    let stride = pl.stride;
    for i in 0..8 {
        let d = pl.dpos + i * stride;
        for k in 0..8 {
            pl.dest[d + k] = pl.dest[d + k].wrapping_add(block[8 * i + k] as u8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idct_of_dc_only_block_is_flat() {
        // A DC-only block of 1024: the column pass gives 1024 down column 0, the row pass
        // spreads it, and the final rounding ((1024 + 0x7F) >> 8) gives 4 everywhere.
        let mut block = [0i16; 64];
        block[0] = 1024;
        idct(&mut block);
        assert!(block.iter().all(|&v| v == 4), "not flat: {block:?}");
    }

    #[test]
    fn idct_1d_matches_known_vector() {
        // Only s[0] set: every output is s[0].
        let out = idct_1d([100, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(out, [100; 8]);

        // Only s[1] set, hand-expanded from the butterfly definition.
        let out = idct_1d([0, 64, 0, 0, 0, 0, 0, 0]);
        let b0 = 64;
        let b1 = (3784 * 64) >> 11;
        let b2 = -b0 + b1;
        let b3 = ((2896 * 64) >> 11) - b2;
        let b4 = ((2217 * 64) >> 11) + b3 - b1;
        assert_eq!(out, [b0, b2, b3, -b4, b4, -b3, -b2, -b0]);
    }

    #[test]
    fn dequant_scales_by_quant_over_2048() {
        // quant 0x10000 is 1.0 in 16.16, so the result is input * 2^16 / 2^11 = input * 32.
        assert_eq!(dequant(3, 0x10000, true), 3 * 32);
        assert_eq!(dequant(-3, 0x10000, false), -3 * 32);
        // Non-DC values are clipped to the i16 range.
        assert_eq!(dequant(i16::MAX, 0x10000, false), 32767);
    }
}
