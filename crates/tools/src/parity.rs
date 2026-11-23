//! Canonical text dumps for the differential test against the C++ engine.
//!
//! Each subcommand prints the same text as the standalone C++ harness that is described in
//! `src-rs/PARITY.md`, so the two outputs can be diffed directly. Floats are printed as their
//! bit patterns, so the comparison is exact.
//!
//!   parity res <game_dir>                    effective resources: `<hash> <size>` per line
//!   parity gff4 <game_dir> <name.ext>...     field-by-field dump of each GFF4 resource
//!   parity gda <game_dir> <name[,name]>...   table cells; comma-separated names are merged (M2DA)
//!   parity tlk <file> <encoding>             every entry of a TLK file
//!   parity erf <file>...                     resource tables, plus CRCs of 5 sampled entries
//!   parity ncs <game_dir> <name.ncs>...      parse result per compiled script
//!   parity dds <game_dir> <name.dds>...      header fields, mip layout and FNV-1a of mip 0 as RGBA
//!   parity mmh <game_dir> <name.mmh>...      node and mesh counts; per mesh vertex/index counts, bounds, sums
//!   parity gff3 <game_dir> <name.ext>...     field-by-field dump of each GFF3 resource

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use anyhow::{bail, Result};
use aurora::dao::{index_dao, index_dao_with_names};
use aurora::erf::{self, Archive};
use aurora::filetype;
use aurora::gda::Table;
use aurora::gff4::{Field, FieldType, Gff4, Struct};
use aurora::hash::HashAlgo;
use aurora::resman::ResMan;
use aurora::tlk::{GffTalkTable, TalkTable};
use encoding_rs::Encoding;
use nwscript::Ncs;

const USAGE: &str = "usage:
  tools parity res <game_dir>
  tools parity gff4 <game_dir> <name.ext>...
  tools parity gda <game_dir> <name[,name...]>...
  tools parity tlk <file> <cp1250|cp1251|cp1252|cp932|cp936|cp949|cp950>
  tools parity erf <file>...
  tools parity ncs <game_dir> <name.ncs>...
  tools parity dds <game_dir> <name.dds>...
  tools parity mmh <game_dir> <name.mmh>...
  tools parity gff3 <game_dir> <name.ext>...
(an argument `@file` is replaced by the lines of that file)";

/// Entries of a TLK file are read up to this index, as the C++ harness does.
const TLK_LIMIT: u32 = 1_000_000;

/// `kFieldIDInvalid`: the sound ID of an entry without a sound.
const NO_SOUND_ID: u32 = u32::MAX;

/// Arguments with a leading `@` are replaced by the non-empty lines of that file, so that a long
/// list (every archive of an install) need not go on the command line.
fn expand(args: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for arg in args {
        match arg.strip_prefix('@') {
            Some(path) => {
                let text = fs::read_to_string(path)?;
                out.extend(text.lines().filter(|l| !l.is_empty()).map(str::to_string));
            }
            None => out.push(arg.clone()),
        }
    }
    Ok(out)
}

pub fn cli(args: &[String]) -> Result<()> {
    let args = expand(args)?;
    let Some((cmd, rest)) = args.split_first() else {
        bail!(USAGE);
    };
    match (cmd.as_str(), rest) {
        ("res", [dir]) => res(Path::new(dir)),
        ("gff4", [dir, names @ ..]) if !names.is_empty() => gff4(Path::new(dir), names),
        ("gda", [dir, specs @ ..]) if !specs.is_empty() => gda(Path::new(dir), specs),
        ("tlk", [file, enc]) => tlk(Path::new(file), enc),
        ("erf", files) if !files.is_empty() => erf(files),
        ("ncs", [dir, names @ ..]) if !names.is_empty() => ncs(Path::new(dir), names),
        ("dds", [dir, names @ ..]) if !names.is_empty() => dds(Path::new(dir), names),
        ("mmh", [dir, names @ ..]) if !names.is_empty() => mmh(Path::new(dir), names),
        ("gff3", [dir, names @ ..]) if !names.is_empty() => gff3(Path::new(dir), names),
        _ => bail!(USAGE),
    }
}

/// Quoted C-like string with the same escapes as the C++ harness: `"` and `\` are backslashed,
/// and every byte outside printable ASCII is `\xNN`.
fn esc(s: &str) -> String {
    let mut o = String::from("\"");
    for &c in s.as_bytes() {
        match c {
            b'"' | b'\\' => {
                o.push('\\');
                o.push(c as char);
            }
            0x20..=0x7e => o.push(c as char),
            _ => {
                let _ = write!(o, "\\x{c:02x}");
            }
        }
    }
    o.push('"');
    o
}

/// The bytes of the resource `name.ext`, looked up by name and extension. `None` if the engine
/// would not find one.
fn lookup(rm: &ResMan, spec: &str) -> Option<aurora::Result<Vec<u8>>> {
    let (stem, ext) = spec.rsplit_once('.')?;
    let type_id = filetype::from_extension(ext)?;
    if !rm.has(stem, type_id) {
        return None;
    }
    Some(rm.get(stem, type_id))
}

/// The effective resource of every key, with its size and the name of the key when the index
/// has one (`?` for hash-only entries).
fn res(dir: &Path) -> Result<()> {
    let (rm, names) = index_dao_with_names(dir)?;
    let mut by_hash = HashMap::new();
    for (name, type_id) in &names {
        let full = format!("{name}{}", filetype::extension(*type_id));
        by_hash.insert(HashAlgo::Fnv64.hash(&full), full);
    }
    for (hash, size) in rm.effective_sizes()? {
        let name = by_hash.get(&hash).map_or("?", String::as_str);
        println!("{hash:#018X} {size} {name}");
    }
    Ok(())
}

fn gff4(dir: &Path, names: &[String]) -> Result<()> {
    let rm = index_dao(dir)?;
    for name in names {
        println!("== {name}");
        match lookup(&rm, name) {
            None => println!("MISSING"),
            Some(Err(_)) => println!("ERROR"),
            Some(Ok(data)) => match canonical_gff4(data) {
                Ok(text) => print!("{text}"),
                Err(_) => println!("ERROR"),
            },
        }
    }
    Ok(())
}

/// The canonical dump of one GFF4 file: a header, then one line per field.
fn canonical_gff4(data: Vec<u8>) -> aurora::Result<String> {
    let gff = Gff4::parse(data)?;
    let mut out = format!(
        "# type={:08x} typever={:08x} platform={:08x} be={}\n",
        gff.type_id(),
        gff.type_version(),
        gff.platform(),
        u8::from(gff.is_big_endian())
    );
    write_fields(&gff.top_level(), "", &mut out)?;
    Ok(out)
}

/// Write one line per field of `s`, with the path of the line made from its parents.
fn write_fields(s: &Struct<'_>, path: &str, out: &mut String) -> aurora::Result<()> {
    for field in s.fields()? {
        write_field(s, field, path, out)?;
    }
    Ok(())
}

/// Format `<path>/<label:08x>:<type>[]` followed by ` = <value>`. Nested structs write their
/// own lines below it.
fn write_field(s: &Struct<'_>, f: Field, path: &str, out: &mut String) -> aurora::Result<()> {
    let label = f.label;
    let p = format!(
        "{path}/{label:08x}:{}{}",
        type_code(f.kind),
        if f.is_list { "[]" } else { "" }
    );
    let value = match f.kind {
        FieldType::Uint8 | FieldType::Uint16 | FieldType::Uint32 | FieldType::Uint64 => {
            if f.is_list {
                join(&s.get_uint_list(label)?.unwrap_or_default(), |x| {
                    x.to_string()
                })
            } else {
                s.get_uint(label)?.unwrap_or(0).to_string()
            }
        }
        FieldType::Sint8 | FieldType::Sint16 | FieldType::Sint32 | FieldType::Sint64 => {
            if f.is_list {
                join(&s.get_sint_list(label)?.unwrap_or_default(), |x| {
                    x.to_string()
                })
            } else {
                s.get_sint(label)?.unwrap_or(0).to_string()
            }
        }
        FieldType::Float32 => {
            if f.is_list {
                join(&s.get_f32_list(label)?.unwrap_or_default(), |x| bits32(*x))
            } else {
                bits32(s.get_f32(label)?.unwrap_or(0.0))
            }
        }
        FieldType::Float64 => {
            if f.is_list {
                join(&s.get_f64_list(label)?.unwrap_or_default(), |x| bits64(*x))
            } else {
                bits64(s.get_f64(label)?.unwrap_or(0.0))
            }
        }
        FieldType::Vector3f
        | FieldType::Vector4f
        | FieldType::Quaternionf
        | FieldType::Color4f
        | FieldType::Matrix4x4f => {
            if f.is_list {
                join(&s.get_vector_matrix_list(label)?.unwrap_or_default(), |v| {
                    format!("({})", bits_list(v))
                })
            } else {
                format!(
                    "({})",
                    bits_list(&s.get_vector_matrix(label)?.unwrap_or_default())
                )
            }
        }
        FieldType::String | FieldType::AsciiString => {
            if f.is_list {
                join(&s.get_string_list(label)?.unwrap_or_default(), |x| esc(x))
            } else {
                esc(&s.get_string(label)?.unwrap_or_default())
            }
        }
        FieldType::TlkString => {
            let tlk_text = |(r, text): &(u32, String)| format!("{r}:{}", esc(text));
            if f.is_list {
                join(
                    &s.get_talk_string_list(label)?.unwrap_or_default(),
                    tlk_text,
                )
            } else {
                s.get_talk_string(label)?
                    .as_ref()
                    .map_or_else(|| "none".to_string(), tlk_text)
            }
        }
        FieldType::NdsFixed => "skip-ndsfixed".to_string(),
        FieldType::Struct | FieldType::Generic => {
            return write_nested(s, f, &p, out);
        }
    };
    let _ = writeln!(out, "{p} = {value}");
    Ok(())
}

/// Struct, generic and struct-list fields: a header line, then the lines of the children.
fn write_nested(s: &Struct<'_>, f: Field, p: &str, out: &mut String) -> aurora::Result<()> {
    if f.kind == FieldType::Generic {
        match s.get_generic(f.label)? {
            None => {
                let _ = writeln!(out, "{p} = null");
            }
            Some(child) => {
                let _ = writeln!(out, "{p} = generic");
                write_fields(&child, p, out)?;
            }
        }
    } else if f.is_list {
        let items = s.get_struct_list(f.label)?.unwrap_or_default();
        let _ = writeln!(out, "{p} = list{}", items.len());
        for (i, item) in items.iter().enumerate() {
            let ip = format!("{p}[{i}]");
            match item {
                None => {
                    let _ = writeln!(out, "{ip} = null");
                }
                Some(child) => write_fields(child, &ip, out)?,
            }
        }
    } else {
        match s.get_struct(f.label)? {
            None => {
                let _ = writeln!(out, "{p} = null");
            }
            Some(child) => {
                let _ = writeln!(out, "{p} = struct");
                write_fields(&child, p, out)?;
            }
        }
    }
    Ok(())
}

/// The C++ `GFF4Struct::FieldType` value, which both sides print.
fn type_code(kind: FieldType) -> u32 {
    match kind {
        FieldType::Uint8 => 0,
        FieldType::Sint8 => 1,
        FieldType::Uint16 => 2,
        FieldType::Sint16 => 3,
        FieldType::Uint32 => 4,
        FieldType::Sint32 => 5,
        FieldType::Uint64 => 6,
        FieldType::Sint64 => 7,
        FieldType::Float32 => 8,
        FieldType::Float64 => 9,
        FieldType::Vector3f => 10,
        FieldType::Vector4f => 12,
        FieldType::Quaternionf => 13,
        FieldType::String => 14,
        FieldType::Color4f => 15,
        FieldType::Matrix4x4f => 16,
        FieldType::TlkString => 17,
        FieldType::NdsFixed => 18,
        FieldType::AsciiString => 20,
        FieldType::Struct => 65534,
        FieldType::Generic => 65535,
    }
}

fn join<T>(items: &[T], f: impl Fn(&T) -> String) -> String {
    format!("[{}]", items.iter().map(f).collect::<Vec<_>>().join(","))
}

fn bits32(v: f32) -> String {
    format!("{:08x}", v.to_bits())
}

fn bits64(v: f64) -> String {
    format!("{:016x}", v.to_bits())
}

fn bits_list(v: &[f32]) -> String {
    v.iter().map(|x| bits32(*x)).collect::<Vec<_>>().join(" ")
}

fn gda(dir: &Path, specs: &[String]) -> Result<()> {
    let rm = index_dao(dir)?;
    let gda_type = filetype::from_extension("gda").unwrap_or(0);
    for spec in specs {
        println!("== {spec}");
        if let Some(missing) = spec.split(',').find(|n| !rm.has(n, gda_type)) {
            println!("MISSING {missing}");
            continue;
        }
        match gda_table(&rm, spec, gda_type) {
            Ok(table) => print!("{}", canonical_table(&table)),
            Err(_) => println!("ERROR"),
        }
    }
    Ok(())
}

/// The GDAs named by `spec`, merged in order.
fn gda_table(rm: &ResMan, spec: &str, gda_type: u16) -> aurora::Result<Table> {
    let mut tables = Vec::new();
    for name in spec.split(',') {
        tables.push(Table::from_gda(&rm.get(name, gda_type)?)?);
    }
    Table::merge(tables)
}

/// A header line, then one line per row with its cells, all as escaped strings.
fn canonical_table(t: &Table) -> String {
    let mut out = String::from("H");
    for h in t.headers() {
        out.push('\t');
        out += &esc(h);
    }
    out.push('\n');
    for r in 0..t.row_count() {
        let _ = write!(out, "R{r}");
        if let Some(row) = t.row(r) {
            for c in 0..t.column_count() {
                out.push('\t');
                out += &esc(row.string(c));
            }
        }
        out.push('\n');
    }
    out
}

/// Every entry of a talk table, as `index, sound resref, sound ID, text`. Like
/// `TalkTable::load`, the format is picked from the header: `TLK ` for the binary table, anything
/// else for the GFF-based one (which has no sound fields, so those print empty).
fn tlk(file: &Path, enc: &str) -> Result<()> {
    let encoding = encoding_for(enc)?;
    let data = fs::read(file)?;
    if data.starts_with(b"TLK ") {
        let table = match TalkTable::parse(data, encoding) {
            Ok(table) => table,
            Err(_) => {
                println!("ERROR");
                return Ok(());
            }
        };
        for i in 0..TLK_LIMIT {
            if table.has_entry(i) {
                println!(
                    "{i}\t{}\t{}\t{}",
                    esc(table.sound_res_ref(i).unwrap_or("")),
                    table.sound_id(i).unwrap_or(NO_SOUND_ID),
                    esc(&table.get(i).unwrap_or_default())
                );
            }
        }
    } else {
        let table = match GffTalkTable::parse(data) {
            Ok(table) => table,
            Err(_) => {
                println!("ERROR");
                return Ok(());
            }
        };
        for i in 0..TLK_LIMIT {
            if let Some(text) = table.get(i) {
                println!("{i}\t\"\"\t{NO_SOUND_ID}\t{}", esc(&text));
            }
        }
    }
    Ok(())
}

/// The decoder for a code page name, as the C++ `Common::Encoding` values are named.
fn encoding_for(name: &str) -> Result<&'static Encoding> {
    Ok(match name {
        "cp1250" => encoding_rs::WINDOWS_1250,
        "cp1251" => encoding_rs::WINDOWS_1251,
        "cp1252" => encoding_rs::WINDOWS_1252,
        "cp932" => encoding_rs::SHIFT_JIS,
        "cp936" => encoding_rs::GBK,
        "cp949" => encoding_rs::EUC_KR,
        "cp950" => encoding_rs::BIG5,
        // The GFF string encoding. Only the GFF talk table path reads it, and that path decodes
        // UTF-16 itself, so this is accepted for the C++ harness's override.
        "utf16le" => encoding_rs::UTF_16LE,
        _ => bail!("unknown encoding {name}"),
    })
}

fn erf(files: &[String]) -> Result<()> {
    for file in files {
        println!("== {file}");
        let archive = match Archive::open_path(Path::new(file)) {
            Ok(archive) => archive,
            Err(_) => {
                println!("ERROR");
                continue;
            }
        };
        match erf_listing(&archive) {
            Ok(text) => print!("{text}"),
            Err(_) => println!("ERROR"),
        }
    }
    Ok(())
}

/// The resource table of an archive, then the CRC-32 of the data of five entries picked at 10%,
/// 30%, 50%, 70% and 90% of the table.
fn erf_listing(archive: &Archive) -> aurora::Result<String> {
    let resources = archive.resources();
    let n = resources.len();
    let mut out = format!("# count={n}\n");
    for (i, r) in resources.iter().enumerate() {
        let type_id = if r.type_id == erf::FILE_TYPE_NONE {
            u32::MAX
        } else {
            u32::from(r.type_id)
        };
        let size = archive.resource_size(r.index).unwrap_or(0);
        let _ = writeln!(out, "{i}\t{}\t{type_id}\t{size}", esc(&r.name));
    }

    let mut picks: Vec<usize> = Vec::new();
    for j in 0..5 {
        if n == 0 {
            break;
        }
        let idx = (2 * j + 1) * n / 10;
        if !picks.contains(&idx) {
            picks.push(idx);
        }
    }
    for idx in picks {
        let data = archive.read(idx)?;
        let _ = writeln!(out, "crc\t{idx}\t{:08x}", crc32(&data));
    }
    Ok(out)
}

/// CRC-32 (IEEE, as zlib's `crc32`).
fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, entry) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *entry = c;
    }
    let mut crc = !0u32;
    for &b in data {
        crc = table[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

fn ncs(dir: &Path, names: &[String]) -> Result<()> {
    let rm = index_dao(dir)?;
    for name in names {
        print!("{name}\t");
        match lookup(&rm, name) {
            None => println!("MISSING"),
            Some(Err(_)) => println!("ERROR"),
            Some(Ok(data)) => match Ncs::parse(&data) {
                Ok(_) => println!("OK"),
                Err(_) => println!("ERROR"),
            },
        }
    }
    Ok(())
}

/// Header fields as the raw little-endian words, so both sides can print them without
/// interpreting the pixel format. `None` for data that is not a DDS of either kind.
fn dds_header(data: &[u8]) -> String {
    let word = |o: usize| -> u32 {
        data.get(o..o + 4)
            .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    if data.starts_with(b"DDS ") {
        format!(
            "std:size={:x}:flags={:x}:fourcc={}:bits={:x}:masks={:x}/{:x}/{:x}/{:x}:caps2={:x}:mips={:x}",
            word(4),
            word(8),
            data.get(84..88)
                .map_or_else(String::new, |b| String::from_utf8_lossy(b).into_owned()),
            word(88),
            word(92),
            word(96),
            word(100),
            word(104),
            word(112),
            word(28)
        )
    } else {
        format!(
            "bw:width={:x}:height={:x}:bpp={:x}:size={:x}",
            word(0),
            word(4),
            word(8),
            word(12)
        )
    }
}

/// FNV-1a 64 over the bytes of one image.
fn fnv1a64(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Textures: the decoded mip 0 of layer 0 in 8-bit RGBA, top row first. With `PARITY_DUMP=<dir>`
/// the RGBA bytes of each texture are also written to `<dir>/<name>.rgba`, for pixel comparison.
fn dds(dir: &Path, names: &[String]) -> Result<()> {
    let rm = index_dao(dir)?;
    let dump = std::env::var_os("PARITY_DUMP").map(std::path::PathBuf::from);
    for name in names {
        println!("== {name}");
        match lookup(&rm, name) {
            None => println!("MISSING"),
            Some(Err(_)) => println!("ERROR"),
            Some(Ok(data)) => {
                let header = dds_header(&data);
                match render::dds::parse(&data) {
                    Err(_) => println!("hdr={header}\nERROR"),
                    Ok(img) => {
                        let rgba = img.to_rgba8(0);
                        let dims: Vec<String> = (0..img.mip_count)
                            .map(|m| {
                                let mip = img.mipmap(0, m).expect("mip in range");
                                format!("{}x{}", mip.width, mip.height)
                            })
                            .collect();
                        println!(
                            "hdr={header}\nmips={} layers={} cube={} dims={} rgba={:016x}",
                            img.mip_count,
                            img.layers,
                            u8::from(img.is_cubemap),
                            dims.join(","),
                            fnv1a64(&rgba)
                        );
                        if let Some(d) = &dump {
                            fs::write(d.join(format!("{name}.rgba")), &rgba)?;
                            fs::write(d.join(format!("{name}.raw")), &data)?;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// `esc` for raw bytes.
fn esc_bytes(b: &[u8]) -> String {
    let mut o = String::from("\"");
    for &c in b {
        match c {
            b'"' | b'\\' => {
                o.push('\\');
                o.push(c as char);
            }
            0x20..=0x7e => o.push(c as char),
            _ => {
                let _ = write!(o, "\\x{c:02x}");
            }
        }
    }
    o.push('"');
    o
}

/// The canonical dump of one GFF3 file: a header, then one line per field, with each list
/// entry and nested struct written below its parent line.
fn canonical_gff3(data: &[u8]) -> aurora::Result<String> {
    let gff = aurora::gff3::Gff3::parse(data)?;
    let mut out = format!("# type={:08x}\n", gff.file_type());
    write_struct3(&gff.top(), "", &mut out)?;
    Ok(out)
}

fn write_struct3(s: &aurora::gff3::Struct<'_>, path: &str, out: &mut String) -> aurora::Result<()> {
    use aurora::gff3::FieldType as F3;
    for label in s.field_names() {
        let Some(kind) = s.field_type(label) else {
            continue;
        };
        let p = format!("{path}/{label}:{}", kind as u32);
        let value = match kind {
            F3::Byte | F3::Uint16 | F3::Uint32 | F3::Uint64 | F3::StrRef => {
                s.get_uint(label)?.unwrap_or(0).to_string()
            }
            F3::Char => s.get_char(label)?.unwrap_or(0).to_string(),
            F3::Sint16 | F3::Sint32 | F3::Sint64 => s.get_sint(label)?.unwrap_or(0).to_string(),
            F3::Float | F3::Double => bits64(s.get_double(label)?.unwrap_or(0.0)),
            F3::ExoString | F3::ResRef => esc_bytes(s.get_data(label)?.unwrap_or_default()),
            F3::Void => {
                let d = s.get_data(label)?.unwrap_or_default();
                format!("len={} fnv={:016x}", d.len(), fnv1a64(d))
            }
            F3::LocString => s
                .get_locstring(label)
                .map_or_else(|| "none".to_string(), loc_text),
            F3::Vector => s
                .get_vector(label)?
                .map_or_else(|| "none".to_string(), |v| format!("({})", bits_list(&v))),
            F3::Orientation => s
                .get_orientation(label)?
                .map_or_else(|| "none".to_string(), |v| format!("({})", bits_list(&v))),
            F3::Struct => {
                let child = s.strukt(label)?;
                let _ = writeln!(out, "{p} = struct id={:08x}", child.id());
                write_struct3(&child, &p, out)?;
                continue;
            }
            F3::List => {
                let list = s.list(label)?;
                let _ = writeln!(out, "{p} = list n={}", list.len());
                for (i, child) in list.iter().enumerate() {
                    let cp = format!("{p}[{i}]");
                    let _ = writeln!(out, "{cp} = struct id={:08x}", child.id());
                    write_struct3(&child, &cp, out)?;
                }
                continue;
            }
        };
        let _ = writeln!(out, "{p} = {value}");
    }
    Ok(())
}

/// A LocString: its StrRef, then each (raw language id, text) pair in id order.
fn loc_text(ls: &aurora::gff3::LocString) -> String {
    let mut strings = ls.strings.clone();
    strings.sort_by_key(|s| s.0);
    let mut out = format!("strref={:08x} n={}", ls.str_ref, strings.len());
    for (id, text) in &strings {
        let _ = write!(out, " {id}:{}", esc(text));
    }
    out
}

fn gff3(dir: &Path, names: &[String]) -> Result<()> {
    let rm = index_dao(dir)?;
    for name in names {
        println!("== {name}");
        match lookup(&rm, name) {
            None => println!("MISSING"),
            Some(Err(_)) => println!("ERROR"),
            Some(Ok(data)) => match canonical_gff3(&data) {
                Ok(text) => print!("{text}"),
                Err(_) => println!("ERROR"),
            },
        }
    }
    Ok(())
}

/// Sum of a float slice in f64, in order, as bits. The C++ harness sums the same values in the same order.
fn sum_bits<const N: usize>(items: &[[f32; N]]) -> u64 {
    let mut s = 0.0f64;
    for v in items {
        for c in v {
            s += f64::from(*c);
        }
    }
    s.to_bits()
}

/// Node count of a hierarchy, including the roots.
fn count_nodes(nodes: &[render::model_dragonage::ModelNode]) -> usize {
    nodes.iter().map(|n| 1 + count_nodes(&n.children)).sum()
}

/// Models: node and mesh counts, and per mesh the vertex and index counts, position bounds,
/// sums of positions and of the first UV set, and the index sum. Floats are bit patterns.
fn mmh(dir: &Path, names: &[String]) -> Result<()> {
    use render::model_dragonage::ModelData;
    let rm = index_dao(dir)?;
    for name in names {
        println!("== {name}");
        let Some(mmh) = lookup(&rm, name) else {
            println!("MISSING");
            continue;
        };
        let Ok(mmh) = mmh else {
            println!("ERROR");
            continue;
        };
        let msh_file = render::model_dragonage::msh_name(&mmh).unwrap_or_default();
        let msh_stem = msh_file
            .rsplit_once('.')
            .map_or(msh_file.as_str(), |(s, _)| s)
            .to_string();
        let msh = if msh_stem.is_empty() {
            None
        } else {
            lookup(&rm, &format!("{msh_stem}.msh")).and_then(Result::ok)
        };
        match ModelData::parse(&mmh, msh.as_deref()) {
            Err(_) => println!("ERROR"),
            Ok(model) => {
                println!(
                    "nodes={} meshes={}",
                    count_nodes(&model.roots),
                    model.meshes.len()
                );
                let mut lines: Vec<String> = model
                    .meshes
                    .iter()
                    .map(|m| {
                        let v = &m.vertices;
                        let bounds = m.bounds.map_or_else(
                            || "none".to_string(),
                            |b| {
                                format!(
                                    "{:08x}{:08x}{:08x}/{:08x}{:08x}{:08x}",
                                    b.min[0].to_bits(),
                                    b.min[1].to_bits(),
                                    b.min[2].to_bits(),
                                    b.max[0].to_bits(),
                                    b.max[1].to_bits(),
                                    b.max[2].to_bits()
                                )
                            },
                        );
                        let index_sum: u64 = m.indices.iter().map(|&i| u64::from(i)).sum();
                        format!(
                            "mesh vcount={} icount={} bounds={} psum={:016x} uv0sum={:016x} idxsum={}",
                            v.positions.len(),
                            m.indices.len(),
                            bounds,
                            sum_bits(&v.positions),
                            sum_bits(&v.uv0),
                            index_sum
                        )
                    })
                    .collect();
                lines.sort();
                for l in lines {
                    println!("{l}");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_zlib() {
        // zlib's crc32 of "123456789" is the standard check value.
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn esc_escapes_like_the_cpp_harness() {
        assert_eq!(esc("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(esc("\n\x7f\u{e9}"), "\"\\x0a\\x7f\\xc3\\xa9\"");
    }

    #[test]
    fn float_bits_are_exact() {
        assert_eq!(bits32(1.0), "3f800000");
        assert_eq!(bits64(-0.0), "8000000000000000");
    }
}
