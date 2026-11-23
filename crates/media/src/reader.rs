//! Bounds-checked little-endian cursor over a byte slice, shared by the FMOD parsers.

use aurora::error::format_err;
use aurora::Result;
use byteorder::{ByteOrder, LittleEndian};

pub(crate) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Reader { data, pos: 0 }
    }

    /// The whole underlying slice, independent of the cursor.
    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    /// Current offset from the start of the slice.
    pub fn position(&self) -> usize {
        self.pos
    }

    /// Move the cursor to an absolute offset. Offsets past the end are clamped by the next read.
    pub fn set_position(&mut self, pos: usize) {
        self.pos = pos;
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        match self.pos.checked_add(n) {
            Some(end) if end <= self.data.len() => {
                let bytes = &self.data[self.pos..end];
                self.pos = end;
                Ok(bytes)
            }
            _ => format_err(format!(
                "unexpected end of data at offset {:#x} (need {n} bytes)",
                self.pos
            )),
        }
    }

    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }

    pub fn u16_le(&mut self) -> Result<u16> {
        Ok(LittleEndian::read_u16(self.take(2)?))
    }

    pub fn u32_le(&mut self) -> Result<u32> {
        Ok(LittleEndian::read_u32(self.take(4)?))
    }

    pub fn i32_le(&mut self) -> Result<i32> {
        Ok(LittleEndian::read_i32(self.take(4)?))
    }

    pub fn f32_le(&mut self) -> Result<f32> {
        Ok(LittleEndian::read_f32(self.take(4)?))
    }

    /// A u32 length followed by that many bytes of NUL-terminated text.
    pub fn lstr(&mut self) -> Result<String> {
        let len = self.u32_le()? as usize;
        Ok(fixed_str(self.take(len)?))
    }
}

/// Every file under `dir` (recursively) whose extension matches `ext`, case-insensitively.
#[cfg(test)]
pub(crate) fn files_with_extension(dir: &std::path::Path, ext: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(ext))
            {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// Text up to the first NUL, one char per byte (the formats only use ASCII names).
pub(crate) fn fixed_str(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    bytes[..end].iter().map(|&b| b as char).collect()
}
