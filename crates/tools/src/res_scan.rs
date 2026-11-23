//! `res-scan`: an independent census of a Dragon Age install's archives and loose files.
//!
//! It walks every file under the install, finds archives by their magic (ERF, MOD, HAK, SAV or
//! RIM, ASCII or UTF-16LE), and reads each resource table from the raw bytes. It shares no code
//! with `aurora::erf`, `aurora::resman` or the install indexer in `aurora::dao`, so a name it
//! finds that the port's index does not is a gap in the index, and a name it does not find is
//! absent from the install.
//!
//! Options:
//!   --check <file>   for each `name.ext` line of the file, where it is (or ABSENT)
//!   --rml-models     the placed-model names of every unencrypted, uncompressed RML
//!   --base-only      leave out Addins/ and Offers/ (the base install)
//!
//! Supported: ERF and RIM V2.0, V2.1 and V2.2 (the versions the install holds). Other versions
//! are listed as errors.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};

use crate::game_dir;

/// The magics that mark an archive: ERF, MOD, HAK, SAV and RIM.
const ARCHIVE_MAGICS: &[&[u8; 4]] = &[b"ERF ", b"MOD ", b"HAK ", b"SAV ", b"RIM "];

/// One resource of an archive, as its table lists it.
struct Res {
    index: usize,
    stem: String,
    ext: String,
    offset: u64,
    packed: u64,
    unpacked: u64,
}

/// One archive's table, with its encryption and compression flags.
struct Archive {
    path: String,
    version: String,
    enc: u32,
    comp: u32,
    res: Vec<Res>,
}

/// One loose (non-archive) file.
struct Loose {
    path: String,
    stem: String,
    ext: String,
    size: u64,
}

#[derive(Default)]
struct Scan {
    files: usize,
    archives: Vec<Archive>,
    loose: Vec<Loose>,
    errors: Vec<(String, String)>,
}

pub fn cli(args: &[String]) -> Result<()> {
    let mut check = None;
    let mut rml_models = false;
    let mut base_only = false;
    let mut dir = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--check" => check = Some(it.next().ok_or_else(|| anyhow!("--check needs a file"))?),
            "--rml-models" => rml_models = true,
            "--base-only" => base_only = true,
            other if other.starts_with("--") => bail!("unknown option {other}"),
            other => dir = Some(other.to_owned()),
        }
    }
    let root = game_dir(dir.as_ref())?;

    let mut scan = Scan::default();
    walk(&root, "", &mut scan)?;
    if base_only {
        scan.archives.retain(|a| !is_addin(&a.path));
        scan.loose.retain(|l| !is_addin(&l.path));
    }
    summary(&scan);

    if let Some(file) = check {
        check_names(&scan, file)?;
    }
    if rml_models {
        rml_model_names(&root, &scan)?;
    }
    Ok(())
}

/// Whether a relative path is under an add-in or offer directory.
fn is_addin(rel: &str) -> bool {
    rel.starts_with("Addins/") || rel.starts_with("Offers/")
}

/// The first 16 bytes of a file, decoded as an archive's magic and version. A UTF-16LE magic has
/// zero bytes in the second, fourth, sixth and eighth positions.
struct Head {
    magic: [u8; 4],
    version: [u8; 4],
    utf16: bool,
}

fn read_head(bytes: &[u8]) -> Option<Head> {
    if bytes.len() < 8 {
        return None;
    }
    let b = bytes;
    if b[1] == 0 && b[3] == 0 && b[5] == 0 && b[7] == 0 {
        if b.len() < 16 {
            return None;
        }
        return Some(Head {
            magic: [b[0], b[2], b[4], b[6]],
            version: [b[8], b[10], b[12], b[14]],
            utf16: true,
        });
    }
    Some(Head {
        magic: [b[0], b[1], b[2], b[3]],
        version: [b[4], b[5], b[6], b[7]],
        utf16: false,
    })
}

fn walk(dir: &Path, rel: &str, scan: &mut Scan) -> Result<()> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<_>>()?;
    entries.sort();
    for path in entries {
        let name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n.to_owned(),
            None => continue,
        };
        let child = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            walk(&path, &child, scan)?;
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        scan.files += 1;
        let size = meta.len();
        let mut f = File::open(&path)?;
        let mut head_bytes = [0u8; 16];
        let n = f.read(&mut head_bytes)?;
        let head = read_head(&head_bytes[..n]);
        let is_archive = head
            .as_ref()
            .is_some_and(|h| ARCHIVE_MAGICS.iter().any(|m| **m == h.magic));
        if is_archive {
            let head = head.expect("checked above");
            match parse_archive(&mut f, size, &head) {
                Ok(archive) => scan.archives.push(Archive {
                    path: child,
                    ..archive
                }),
                Err(e) => scan.errors.push((child, format!("{e:#}"))),
            }
        } else {
            let (stem, ext) = split_name(&name);
            scan.loose.push(Loose {
                path: child,
                stem,
                ext,
                size,
            });
        }
    }
    Ok(())
}

/// Parse an archive's resource table from its raw bytes.
fn parse_archive(f: &mut File, size: u64, head: &Head) -> Result<Archive> {
    let version = String::from_utf8_lossy(&head.version).into_owned();
    let base = if head.utf16 { 16 } else { 8 };
    // (count offset, resource list offset, name length, has an unpacked size, ASCII names)
    let (count_at, list_at, name_len, has_unpacked, ascii_names, enc, comp) = match version.as_str()
    {
        "V2.0" => (base, 0x20, 64, false, false, 0, 0),
        "V2.1" => (base + 8, 0x20, 32, true, true, 0, 5),
        "V2.2" => {
            let flags = read_u32(f, base + 16)?;
            (
                base,
                0x38,
                64,
                true,
                false,
                (flags >> 4) & 0xF,
                (flags >> 29) & 0x7,
            )
        }
        other => bail!("unsupported archive version {other:?}"),
    };
    let count = read_u32(f, count_at)? as u64;
    let entry_len = name_len + if has_unpacked { 12 } else { 8 };
    if list_at + count * entry_len > size {
        bail!("resource table beyond the end of the file");
    }
    f.seek(SeekFrom::Start(list_at))?;
    let mut table = vec![0u8; (count * entry_len) as usize];
    f.read_exact(&mut table)?;

    let mut res = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        let e = &table[i * entry_len as usize..(i + 1) * entry_len as usize];
        let full = if ascii_names {
            ascii_str(&e[..name_len as usize])
        } else {
            utf16_str(&e[..name_len as usize])
        };
        let rest = &e[name_len as usize..];
        let le =
            |o: usize| u32::from_le_bytes([rest[o], rest[o + 1], rest[o + 2], rest[o + 3]]) as u64;
        let offset = le(0);
        let packed = le(4);
        let unpacked = if has_unpacked { le(8) } else { packed };
        let (stem, ext) = split_name(&full);
        res.push(Res {
            index: i,
            stem,
            ext,
            offset,
            packed,
            unpacked,
        });
    }
    Ok(Archive {
        path: String::new(),
        version,
        enc,
        comp,
        res,
    })
}

fn read_u32(f: &mut File, at: u64) -> Result<u32> {
    f.seek(SeekFrom::Start(at))?;
    let mut b = [0u8; 4];
    f.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

/// A NUL-terminated ASCII name.
fn ascii_str(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    b[..end].iter().map(|&c| c as char).collect()
}

/// A NUL-terminated UTF-16LE name, read in aligned 16-bit units.
fn utf16_str(b: &[u8]) -> String {
    let units: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// The lowercase stem and extension (without the dot) of a file name. A name with no extension,
/// or a leading dot only, has an empty extension.
fn split_name(full: &str) -> (String, String) {
    let base = full.rsplit(['/', '\\']).next().unwrap_or(full);
    match base.rfind('.') {
        Some(i) if i > 0 => (base[..i].to_lowercase(), base[i + 1..].to_lowercase()),
        _ => (base.to_lowercase(), String::new()),
    }
}

fn summary(scan: &Scan) {
    let mut by_version: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut entries = 0usize;
    for a in &scan.archives {
        let e = by_version.entry(a.version.as_str()).or_default();
        e.0 += 1;
        e.1 += a.res.len();
        entries += a.res.len();
    }
    println!(
        "files {} archives {} entries {} loose {} errors {}",
        scan.files,
        scan.archives.len(),
        entries,
        scan.loose.len(),
        scan.errors.len()
    );
    for (version, (archives, res)) in &by_version {
        println!("  {version}: {archives} archives, {res} entries");
    }
    for (path, e) in scan.errors.iter().take(20) {
        println!("  error {path}: {e}");
    }
}

/// For each `name.ext` line of `file`, every place the name is found, or ABSENT.
fn check_names(scan: &Scan, file: &str) -> Result<()> {
    let text = fs::read_to_string(file).with_context(|| format!("reading {file}"))?;
    let (mut found, mut absent) = (0usize, 0usize);
    for line in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let (stem, ext) = split_name(line);
        if ext.is_empty() {
            println!("SKIP {line} (no extension)");
            continue;
        }
        let mut hits = Vec::new();
        for a in &scan.archives {
            for r in a.res.iter().filter(|r| r.stem == stem && r.ext == ext) {
                hits.push(format!(
                    "{} #{} {} enc={} comp={} size={}",
                    a.path, r.index, a.version, a.enc, a.comp, r.unpacked
                ));
            }
        }
        for l in scan.loose.iter().filter(|l| l.stem == stem && l.ext == ext) {
            hits.push(format!("loose {} size={}", l.path, l.size));
        }
        if hits.is_empty() {
            absent += 1;
            println!("ABSENT {line}");
        } else {
            found += 1;
            for h in hits {
                println!("FOUND {line}  {h}");
            }
        }
    }
    println!("checked: found {found}, absent {absent}");
    Ok(())
}

/// The placed-model names of every RML that is stored unencrypted and uncompressed, one
/// `container<TAB>room<TAB>model` line each, and the count of the RMLs that were skipped.
fn rml_model_names(root: &Path, scan: &Scan) -> Result<()> {
    let mut skipped = 0usize;
    let mut models = 0usize;
    for a in &scan.archives {
        for r in a.res.iter().filter(|r| r.ext == "rml") {
            if a.enc != 0 || a.comp != 0 {
                skipped += 1;
                continue;
            }
            let mut f = File::open(root.join(&a.path))?;
            f.seek(SeekFrom::Start(r.offset))?;
            let mut bytes = vec![0u8; r.packed as usize];
            f.read_exact(&mut bytes)?;
            let layout = render::model_dragonage::RoomModels::parse(&bytes)
                .with_context(|| format!("parsing {}/{}.rml", a.path, r.stem))?;
            for m in &layout.models {
                println!("MODEL\t{}\t{}\t{}", a.path, r.stem, m.resref);
                models += 1;
            }
        }
    }
    println!("rml models {models}, rml in encrypted or compressed archives skipped {skipped}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_split_and_lowercase() {
        assert_eq!(
            split_name("Ter_DirtRock_D.DDS"),
            ("ter_dirtrock_d".into(), "dds".into())
        );
        assert_eq!(split_name("a/b/c.mmh"), ("c".into(), "mmh".into()));
        assert_eq!(split_name("noext"), ("noext".into(), String::new()));
        assert_eq!(split_name(".hidden"), (".hidden".into(), String::new()));
    }

    #[test]
    fn utf16_names_stop_at_the_terminator() {
        let mut b = Vec::new();
        for c in "rock01.mao".encode_utf16() {
            b.extend_from_slice(&c.to_le_bytes());
        }
        b.resize(64, 0);
        assert_eq!(utf16_str(&b), "rock01.mao");
    }

    #[test]
    fn utf16_magic_is_detected() {
        let head = read_head(b"E\0R\0F\0 \0V\x002\x00.\x000\x00").expect("head");
        assert!(head.utf16);
        assert_eq!(&head.magic, b"ERF ");
        assert_eq!(&head.version, b"V2.0");
        let ascii = read_head(b"ERF V2.1").expect("head");
        assert!(!ascii.utf16);
        assert_eq!(&ascii.version, b"V2.1");
    }
}
