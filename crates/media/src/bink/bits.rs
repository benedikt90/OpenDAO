//! LSB-first bit reader and the Huffman decoder used by the Bink video codec.
//!
//! The reader matches `Common::BitStream32LELSB`: bits are taken from the lowest bit of
//! each byte first, and only whole 32-bit words are readable (the size is rounded down to
//! a multiple of 4 bytes). The Huffman decoder matches `Common::Huffman` with LSB-first
//! reads: code bit `k` is the `k`-th bit read.

use aurora::error::format_err;
use aurora::Result;

/// LSB-first bit cursor over a byte slice.
pub(super) struct BitReader<'a> {
    data: &'a [u8],
    /// Position in bits.
    pos: usize,
    /// Readable size in bits (rounded down to whole 32-bit words, as the C++ does).
    size: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        BitReader {
            data,
            pos: 0,
            size: (data.len() & !3) * 8,
        }
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub fn bit(&mut self) -> Result<u32> {
        if self.pos >= self.size {
            return format_err("Bink: end of bit stream reached");
        }
        let b = (self.data[self.pos >> 3] >> (self.pos & 7)) & 1;
        self.pos += 1;
        Ok(b as u32)
    }

    /// Read an `n`-bit value (`n <= 32`), first bit in bit 0.
    pub fn bits(&mut self, n: u32) -> Result<u32> {
        let mut v = 0u32;
        for i in 0..n {
            v |= self.bit()? << i;
        }
        Ok(v)
    }

    pub fn skip(&mut self, n: usize) -> Result<()> {
        if self.size.saturating_sub(self.pos) < n {
            return format_err("Bink: skip past end of bit stream");
        }
        self.pos += n;
        Ok(())
    }

    /// Skip to the next 32-bit boundary, as the C++ does after each plane and audio block.
    pub fn align32(&mut self) -> Result<()> {
        if self.pos & 0x1F != 0 {
            self.skip(32 - (self.pos & 0x1F))?;
        }
        Ok(())
    }

    /// Up to `n` upcoming bits without consuming them, and how many of them exist.
    fn peek(&self, n: u32) -> (u32, u32) {
        let avail = (self.size - self.pos).min(n as usize) as u32;
        let mut v = 0u32;
        for i in 0..avail {
            let p = self.pos + i as usize;
            v |= (((self.data[p >> 3] >> (p & 7)) & 1) as u32) << i;
        }
        (v, avail)
    }
}

/// A prefix code over 16 symbols, with the symbol being the index into the code list.
pub(super) struct Huffman {
    max_len: u32,
    /// Indexed by the next `max_len` bits (LSB first): `(code length, symbol)`, length 0 = unused.
    table: Vec<(u8, u8)>,
}

impl Huffman {
    /// Build the decoder from per-symbol code lengths and codes (`Common::Huffman` with the
    /// default symbol = index).
    pub fn new(lengths: &[u8], codes: &[u32]) -> Self {
        let max_len = lengths.iter().copied().max().unwrap_or(0) as u32;
        let mut table = vec![(0u8, 0u8); 1 << max_len];
        // Shorter codes first, so a (non-prefix-free) overlap resolves like the C++ search.
        for len in 1..=max_len {
            for (sym, (&l, &code)) in lengths.iter().zip(codes.iter()).enumerate() {
                if l as u32 != len {
                    continue;
                }
                let mask = (1usize << len) - 1;
                for (idx, slot) in table.iter_mut().enumerate() {
                    if slot.0 == 0 && (idx & mask) == code as usize {
                        *slot = (len as u8, sym as u8);
                    }
                }
            }
        }
        Huffman { max_len, table }
    }

    /// Decode one symbol (`0..16`).
    pub fn decode(&self, bits: &mut BitReader) -> Result<u8> {
        let (peek, avail) = bits.peek(self.max_len);
        let (len, sym) = self.table[peek as usize];
        if len == 0 {
            return format_err("Bink: unknown Huffman code");
        }
        if u32::from(len) > avail {
            return format_err("Bink: end of bit stream reached");
        }
        bits.skip(len as usize)?;
        Ok(sym)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bink::tables::{HUFF_CODES, HUFF_LENGTHS};

    #[test]
    fn lsb_first_bit_order() {
        // 0b1010_0101 read LSB first gives 1,0,1,0,0,1,0,1.
        let data = [0xA5u8, 0, 0, 0];
        let mut r = BitReader::new(&data);
        let bits: Vec<u32> = (0..8).map(|_| r.bit().unwrap()).collect();
        assert_eq!(bits, [1, 0, 1, 0, 0, 1, 0, 1]);

        let mut r = BitReader::new(&data);
        assert_eq!(r.bits(4).unwrap(), 0x5);
        assert_eq!(r.bits(4).unwrap(), 0xA);
    }

    #[test]
    fn reads_stop_at_whole_words() {
        // 5 bytes: only the first 4 are readable, as in BitStream32LELSB.
        let data = [0xFFu8; 5];
        let mut r = BitReader::new(&data);
        assert_eq!(r.size(), 32);
        r.skip(32).unwrap();
        assert!(r.bit().is_err());
    }

    #[test]
    fn huffman_table_zero_is_identity() {
        // Table 0 of the Bink codebooks: all 4-bit codes, symbol == code. Symbol 5 is 0b0101,
        // which is read LSB first as bits 1,0,1,0.
        let h = Huffman::new(&HUFF_LENGTHS[0], &HUFF_CODES[0]);
        let data = [0b0000_0101u8, 0, 0, 0];
        let mut r = BitReader::new(&data);
        assert_eq!(h.decode(&mut r).unwrap(), 5);
        assert_eq!(r.pos(), 4);
    }

    #[test]
    fn huffman_table_one_variable_length() {
        // Table 1: symbol 0 is the 1-bit code 0, symbols 1..15 are 4..5-bit codes.
        // A single 0 bit must decode to symbol 0 and consume one bit.
        let h = Huffman::new(&HUFF_LENGTHS[1], &HUFF_CODES[1]);
        let data = [0b0000_0000u8, 0, 0, 0];
        let mut r = BitReader::new(&data);
        assert_eq!(h.decode(&mut r).unwrap(), 0);
        assert_eq!(r.pos(), 1);
    }

    #[test]
    fn huffman_lengths_satisfy_kraft_inequality() {
        // A prefix code's code lengths always satisfy sum(2^-len) <= 1.
        for (i, lengths) in HUFF_LENGTHS.iter().enumerate() {
            let kraft: f64 = lengths.iter().map(|&l| 0.5f64.powi(l as i32)).sum();
            assert!(kraft <= 1.0 + 1e-9, "table {i} Kraft sum {kraft}");
        }
    }
}
