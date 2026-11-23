//! Name hashes used to key resources (src/common/hash.h).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HashAlgo {
    Djb2,
    Fnv32,
    Fnv64,
    Crc32,
}

pub fn djb2(s: &str) -> u64 {
    let mut h: u32 = 5381;
    for c in s.chars() {
        h = h.wrapping_mul(33).wrapping_add(c as u32);
    }
    h as u64
}

pub fn fnv32(s: &str) -> u64 {
    let mut h: u32 = 0x811C9DC5;
    for c in s.chars() {
        h = h.wrapping_mul(16777619) ^ (c as u32);
    }
    h as u64
}

/// FNV-1 over code points (multiply, then xor), as the C++ does.
pub fn fnv64(s: &str) -> u64 {
    let mut h: u64 = 0xCBF29CE484222325;
    for c in s.chars() {
        h = h.wrapping_mul(1099511628211) ^ (c as u64);
    }
    h
}

impl HashAlgo {
    pub fn hash(self, s: &str) -> u64 {
        match self {
            HashAlgo::Djb2 => djb2(s),
            HashAlgo::Fnv32 => fnv32(s),
            HashAlgo::Fnv64 => fnv64(s),
            HashAlgo::Crc32 => {
                // ponytail: bitwise CRC32, only the Sonic/NDS paths use it
                let mut crc = !0u32;
                for b in s.bytes() {
                    crc ^= b as u32;
                    for _ in 0..8 {
                        crc = if crc & 1 != 0 {
                            (crc >> 1) ^ 0xEDB88320
                        } else {
                            crc >> 1
                        };
                    }
                }
                (!crc) as u64
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_values() {
        assert_eq!(fnv64(""), 0xCBF29CE484222325);
        assert_eq!(djb2("a"), 5381 * 33 + 97);
        assert_eq!(HashAlgo::Crc32.hash("123456789"), 0xCBF43926);
    }
}
