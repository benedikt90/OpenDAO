//! Command-line tools for inspecting Aurora resources.
//!
//! Subcommands:
//!   erf-list <file>              list the resources of an ERF or RIM
//!   erf-extract <file> <outdir>  write every resource of an ERF or RIM to a directory
//!   gff4-dump <file>             dump a GFF4 file as JSON-like text
//!   gda-dump <resname> [dir]     dump a GDA (GFF4) resource from a Dragon Age install
//!   gda-table <resname> [dir]    print a GDA as a table: header names, then one row per line
//!   gfx-as <name> [dir]          disassemble the ActionScript of a GFX movie, constants resolved
//!   res-cat <name.ext> [dir]     write one resource of a Dragon Age install to stdout
//!   tlk <text|id> [dir]           the English talk table: an entry by id, or the entries that contain text
//!   res-ls [dir]                 list the resources of a Dragon Age install
//!   res-save <name.ext> <out> [dir]  write one resource of a Dragon Age install to a file
//!   dds2png <in.dds> <out.png>   decode a DDS file (a save's screen.dds, a texture) to a PNG
//!   ncs-dis <name> [dir]         disassemble a compiled script (NCS) of a Dragon Age install
//!   dlg-dump <name> [dir]        a conversation's lines, with the plot flags named and the cutscenes
//!   ncs-census [--out f] [--top n] [dir]
//!                                count the ACTION routines called by every compiled script
//!   lod-census [--fields] [--models] [--families f] [--out f] [dir]
//!                                the GFF4 fields of the RML, ARL and MMH files, and the vertex and
//!                                triangle counts of each model's LOD variants
//!   script-audit [--out f] [--only a,b] [--flow n] [--sweep] [dir]
//!                                run every compiled script under the VM in its contexts and write
//!                                the report (see src-rs/AUDIT.md)
//!   parity <cmd> ...             canonical dumps for the differential test against the C++ engine
//!                                (see src-rs/PARITY.md)
//!   res-scan [--check f] [--rml-models] [--base-only] [dir]
//!                                an independent census of the archives and loose files, read from
//!                                the raw bytes (no port index); see src-rs/gaps/area-census.md
//!
//! For the last three, `dir` defaults to the `DAO_PATH` environment variable. `DAO_ADDIN=<folder under
//! Addins>` (Awakening: `dao_prc_ep_1`) adds an add-in's resources to every command that reads the install.

mod audit;
mod census;
mod dlg;
mod gfx_as;
mod gui_messages;
mod lod;
mod parity;
mod res_scan;

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use aurora::erf::{self, Archive};
use aurora::filetype;
use aurora::gff4::{Field, FieldType, Gff4, Struct, Version};

const USAGE: &str = "usage:
  tools erf-list <file>
  tools erf-extract <file> <outdir>
  tools gff4-dump <file>
  tools das-splice <base.das> <donor.das> <out.das> <label>...   (base with the donor's top-level fields)
  tools gff3-dump <file>                (a GFF3 such as a UTC V3.2)
  tools gda-dump <resname> [game_dir]
  tools gda-table <prefix> [game_dir]   (the GDAs starting with prefix, merged)
  tools gfx-as <name> [game_dir]
  tools gui-messages [--md] [--src <src-rs>] [game_dir]   (every send of the GUI movies against the port's handlers)
  tools res-cat <name.ext> [game_dir]
  tools tlk <text|id> [game_dir]
  tools res-ls [game_dir]
  tools res-save <name.ext> <outfile> [game_dir]
  tools dds2png <in.dds> <out.png>
  tools ncs-dis <name> [game_dir]
  tools dlg-dump <name> [game_dir]
  tools ncs-census [--out <file>] [--top <n>] [game_dir]
  tools script-audit [--out <file>] [--only a,b,c] [--jobs <n>] [--flow <areas>] [--sweep] [game_dir]
  tools parity res|gff4|gda|tlk|erf|ncs ... (see `tools parity` in src-rs/PARITY.md)
  tools res-scan [--check <file>] [--rml-models] [--base-only] [game_dir]
(game_dir defaults to $DAO_PATH)";

/// Decode the DDS file `input` (mip 0) and write it as a PNG.
fn dds2png(input: &Path, output: &Path) -> Result<()> {
    let bytes = fs::read(input).with_context(|| format!("reading {}", input.display()))?;
    let image = render::dds::parse(&bytes).map_err(|e| anyhow!("{}: {e}", input.display()))?;
    let (width, height) = (image.width, image.height);
    let rgba = image.to_rgba8(0);
    image::RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| {
            anyhow!(
                "{}: the pixel data does not fit {width}x{height}",
                input.display()
            )
        })?
        .save(output)
        .with_context(|| format!("writing {}", output.display()))
}

/// Deeper nesting than this is cut off, in case a GFF4 reference cycle is followed.
const MAX_DEPTH: usize = 64;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((cmd, rest)) = args.split_first() else {
        bail!(USAGE);
    };

    match (cmd.as_str(), rest) {
        ("erf-list", [file]) => erf_list(Path::new(file)),
        ("erf-extract", [file, outdir]) => erf_extract(Path::new(file), Path::new(outdir)),
        ("gff4-dump", [file]) => gff4_dump(Path::new(file)),
        ("das-splice", [base, donor, out, labels @ ..]) if !labels.is_empty() => {
            das_splice(Path::new(base), Path::new(donor), Path::new(out), labels)
        }
        ("gff3-dump", [file]) => gff3_dump(Path::new(file)),
        ("gda-dump", [name, dir @ ..]) => gda_dump(name, &game_dir(dir.first())?),
        ("gda-table", [prefix, dir @ ..]) => gda_table(prefix, &game_dir(dir.first())?),
        ("gfx-as", [name, dir @ ..]) => gfx_as::gfx_as(name, &game_dir(dir.first())?),
        ("gfx-tl", [name, filter, dir @ ..]) => {
            gfx_as::gfx_timelines(name, filter, &game_dir(dir.first())?)
        }
        ("gfx-exports", [name, dir @ ..]) => gfx_as::gfx_exports(name, &game_dir(dir.first())?),
        ("gui-messages", rest) => gui_messages::cli(rest),
        ("res-cat", [file, dir @ ..]) => res_cat(file, &game_dir(dir.first())?),
        ("tlk", [query, dir @ ..]) => tlk(query, &game_dir(dir.first())?),
        ("res-ls", dir) => res_ls(&game_dir(dir.first())?),
        ("res-save", [name, out, dir @ ..]) => {
            res_save(name, Path::new(out), &game_dir(dir.first())?)
        }
        ("dds2png", [input, output]) => dds2png(Path::new(input), Path::new(output)),
        ("ncs-dis", [name, dir @ ..]) => ncs_dis(name, &game_dir(dir.first())?),
        ("dlg-dump", [name, dir @ ..]) => dlg::dlg_dump(name, &game_dir(dir.first())?),
        ("ncs-census", rest) => census::cli(rest),
        ("lod-census", rest) => lod::cli(rest),
        ("script-audit", rest) => audit::cli(rest),
        ("parity", rest) => parity::cli(rest),
        ("res-scan", rest) => res_scan::cli(rest),
        _ => bail!(USAGE),
    }
}

/// The install's resources, plus the add-in named by `DAO_ADDIN` (a folder under `Addins`, e.g.
/// `dao_prc_ep_1` for Awakening) when it is set.
fn index_dao(game_dir: &Path) -> Result<aurora::resman::ResMan> {
    Ok(index_dao_with_names(game_dir)?.0)
}

fn index_dao_with_names(game_dir: &Path) -> Result<(aurora::resman::ResMan, Vec<(String, u16)>)> {
    if let Some(addin) = std::env::var_os("DAO_ADDIN") {
        let addin = addin.to_string_lossy().into_owned();
        let campaigns = dragonage::campaigns::Campaigns::discover(game_dir);
        if let Some(c) = campaigns.playable.iter().find(|c| {
            c.uid.eq_ignore_ascii_case(&addin) || c.addin_base.eq_ignore_ascii_case(&addin)
        }) {
            return Ok(campaigns.mount(game_dir, c)?);
        }
        if let Some(c) = campaigns.addins.iter().find(|c| {
            c.uid.eq_ignore_ascii_case(&addin) || c.addin_base.eq_ignore_ascii_case(&addin)
        }) {
            return audit::index_with_addin(game_dir, &c.addin_base, &c.packages);
        }
        return audit::index_with_addin(game_dir, &addin, &[]);
    }
    Ok(aurora::dao::index_dao_with_names(game_dir)?)
}

fn game_dir(arg: Option<&String>) -> Result<PathBuf> {
    arg.map(PathBuf::from)
        .or_else(|| std::env::var_os("DAO_PATH").map(PathBuf::from))
        .ok_or_else(|| anyhow!("no game directory given and DAO_PATH is not set"))
}

fn open_archive(file: &Path) -> Result<Archive> {
    Archive::open_path(file).with_context(|| format!("opening {}", file.display()))
}

/// `name.ext` for a resource. Hash-only entries are named by their hash.
fn file_name(name: &str, name_hash: Option<u64>, type_id: u16) -> String {
    let base = if name.is_empty() {
        format!("{:016x}", name_hash.unwrap_or(0))
    } else {
        name.replace(['/', '\\'], "_")
    };
    format!("{base}{}", filetype::extension(type_id))
}

fn erf_list(file: &Path) -> Result<()> {
    let archive = open_archive(file)?;
    for r in archive.resources() {
        let type_name = if r.type_id == erf::FILE_TYPE_NONE {
            "unknown".to_string()
        } else {
            filetype::extension(r.type_id)
                .trim_start_matches('.')
                .to_string()
        };
        println!(
            "{:>6}  {:<48} {:>4}  {}",
            r.index,
            file_name(&r.name, r.name_hash, r.type_id),
            r.type_id,
            type_name
        );
    }
    println!("{} resources", archive.resources().len());
    Ok(())
}

fn erf_extract(file: &Path, outdir: &Path) -> Result<()> {
    let archive = open_archive(file)?;
    fs::create_dir_all(outdir).with_context(|| format!("creating {}", outdir.display()))?;

    let mut count = 0usize;
    for r in archive.resources() {
        let data = archive.read(r.index)?;
        let path = outdir.join(file_name(&r.name, r.name_hash, r.type_id));
        fs::write(&path, data).with_context(|| format!("writing {}", path.display()))?;
        count += 1;
    }
    println!("extracted {count} resources to {}", outdir.display());
    Ok(())
}

/// A save made of `base` with the donor's top-level fields `labels` (numbers, e.g. 16002 the player record): what
/// bisects which part of a save another reader does not take.
fn das_splice(base: &Path, donor: &Path, out: &Path, labels: &[String]) -> Result<()> {
    let mut root = dragonage::das::parse(&std::fs::read(base)?)?;
    let donor = dragonage::das::parse(&std::fs::read(donor)?)?;
    for label in labels {
        let label: u32 = label
            .parse()
            .map_err(|_| anyhow::anyhow!("label {label:?} is not a number"))?;
        match donor.get(label) {
            Some(value) => root.set(label, value.clone()),
            None => {
                root.remove(label);
            }
        }
    }
    std::fs::write(out, dragonage::das::write(&root)?)?;
    Ok(())
}

fn gff4_dump(file: &Path) -> Result<()> {
    let data = fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let gff = Gff4::parse(data).with_context(|| format!("parsing {}", file.display()))?;
    println!("{}", dump_gff(&gff)?);
    Ok(())
}

fn gff3_dump(file: &Path) -> Result<()> {
    let data = fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let gff =
        aurora::gff3::Gff3::parse(&data).with_context(|| format!("parsing {}", file.display()))?;
    let mut out = String::new();
    dump_gff3_struct(&gff.top(), 0, &mut out);
    print!("{out}");
    Ok(())
}

fn dump_gff3_struct(st: &aurora::gff3::Struct<'_>, depth: usize, out: &mut String) {
    use aurora::gff3::FieldType as T;
    let pad = "  ".repeat(depth);
    for name in st.field_names() {
        let Some(ty) = st.field_type(name) else {
            continue;
        };
        match ty {
            T::Struct => {
                let _ = writeln!(out, "{pad}{name}: struct");
                if let Ok(s) = st.strukt(name) {
                    dump_gff3_struct(&s, depth + 1, out);
                }
            }
            T::List => {
                let _ = writeln!(out, "{pad}{name}: list");
                if let Ok(l) = st.list(name) {
                    for (i, s) in l.iter().enumerate() {
                        let _ = writeln!(out, "{pad}  [{i}] id {}", s.id());
                        dump_gff3_struct(&s, depth + 2, out);
                    }
                }
            }
            T::ExoString | T::ResRef => {
                let _ = writeln!(
                    out,
                    "{pad}{name} = {:?}",
                    st.get_string(name).ok().flatten()
                );
            }
            T::Float | T::Double => {
                let _ = writeln!(
                    out,
                    "{pad}{name} = {:?}",
                    st.get_double(name).ok().flatten()
                );
            }
            T::Vector => {
                let _ = writeln!(
                    out,
                    "{pad}{name} = {:?}",
                    st.get_vector(name).ok().flatten()
                );
            }
            T::Orientation => {
                let _ = writeln!(
                    out,
                    "{pad}{name} = {:?}",
                    st.get_orientation(name).ok().flatten()
                );
            }
            T::LocString | T::Void => {
                let _ = writeln!(out, "{pad}{name}: {ty:?}");
            }
            _ => {
                let _ = writeln!(out, "{pad}{name} = {:?}", st.get_sint(name).ok().flatten());
            }
        }
    }
}

fn gda_dump(name: &str, game_dir: &Path) -> Result<()> {
    let name = name.strip_suffix(".gda").unwrap_or(name);
    let rm = index_dao(game_dir)?;
    let gda_type = filetype::from_extension("gda").context("gda file type unknown")?;
    let data = rm.get(name, gda_type)?;
    let gff = Gff4::parse(data).with_context(|| format!("parsing {name}.gda"))?;
    println!("{}", dump_gff(&gff)?);
    Ok(())
}

/// Write the resource `name.ext` to stdout.
fn res_cat(file: &str, game_dir: &Path) -> Result<()> {
    use std::io::Write as _;
    let (name, ext) = file
        .rsplit_once('.')
        .context("give the resource as name.ext")?;
    let kind = filetype::from_extension(ext).with_context(|| format!("unknown file type {ext}"))?;
    let rm = index_dao(game_dir)?;
    let data = rm
        .get(name, kind)
        .with_context(|| format!("reading {file}"))?;
    std::io::stdout().write_all(&data)?;
    Ok(())
}

/// Look up the English talk table (`core_en-us.tlk`): a number is a string reference, any other
/// text is searched for (case-insensitively).
fn tlk(query: &str, game_dir: &Path) -> Result<()> {
    let rm = index_dao(game_dir)?;
    let kind = filetype::from_extension("tlk").context("tlk file type unknown")?;
    // The core table unless DAO_TLK names another (the campaign's is singleplayer_en-us)
    let name = std::env::var("DAO_TLK").unwrap_or_else(|_| "core_en-us".to_string());
    let data = rm.get(&name, kind)?;
    let table =
        aurora::tlk::GffTalkTable::parse(data).with_context(|| format!("reading {name}.tlk"))?;
    if let Ok(id) = query.parse::<u32>() {
        println!("{id}: {}", table.get(id).unwrap_or_default());
        return Ok(());
    }
    let needle = query.to_lowercase();
    let mut found: Vec<(u32, &str)> = table
        .iter()
        .filter(|(_, text)| text.to_lowercase().contains(&needle))
        .collect();
    found.sort();
    for (id, text) in found {
        println!("{id}: {}", text.replace('\n', " "));
    }
    Ok(())
}

/// Print the table merged from every GDA whose name starts with `prefix`, the way the engine's
/// M2DA registry builds a sheet.
fn gda_table(prefix: &str, game_dir: &Path) -> Result<()> {
    let (rm, names) = index_dao_with_names(game_dir)?;
    let gda_type = filetype::from_extension("gda").context("gda file type unknown")?;
    let prefix = prefix.to_ascii_lowercase();
    let mut tables = Vec::new();
    for (stem, ty) in &names {
        if *ty == gda_type && stem.to_ascii_lowercase().starts_with(&prefix) {
            let data = rm.get(stem, gda_type)?;
            tables.push(aurora::gda::Table::from_gda(&data)?);
        }
    }
    let table = aurora::gda::Table::merge(tables)?;
    table.write_ascii(&mut std::io::stdout().lock())?;
    Ok(())
}

/// Resource type id of a compiled script (`.ncs`).
const NCS_TYPE: u16 = 2010;

fn ncs_dis(name: &str, game_dir: &Path) -> Result<()> {
    let (rm, names) = index_dao_with_names(game_dir)?;
    if name == "all" {
        // Every compiled script, each under a `### name` header line.
        for (stem, _) in names.iter().filter(|(_, t)| *t == NCS_TYPE) {
            if let Ok(data) = rm.get(stem, NCS_TYPE) {
                println!("### {stem}");
                print!("{}", nwscript::disasm::disassemble(&data));
            }
        }
        return Ok(());
    }
    let stem = name.strip_suffix(".ncs").unwrap_or(name);
    let data = rm
        .get(stem, NCS_TYPE)
        .with_context(|| format!("reading {stem}.ncs"))?;
    print!(
        "{}",
        annotate_routines(&nwscript::disasm::disassemble(&data))
    );
    Ok(())
}

/// The disassembly with each `routine=N` followed by the DAO routine's name, e.g. `routine=111(GetEventType)`.
fn annotate_routines(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    for line in text.lines() {
        let mut rest = line;
        while let Some(pos) = rest.find("routine=") {
            let (head, tail) = rest.split_at(pos + "routine=".len());
            out.push_str(head);
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            out.push_str(&digits);
            if let Some(f) = digits
                .parse::<u16>()
                .ok()
                .and_then(dragonage::script::tables::dao_function)
            {
                let _ = write!(out, "({})", f.name);
            }
            rest = &tail[digits.len()..];
        }
        out.push_str(rest);
        out.push('\n');
    }
    out
}

fn res_ls(game_dir: &Path) -> Result<()> {
    let (_rm, names) = index_dao_with_names(game_dir)?;
    for (name, type_id) in &names {
        println!("{name}{}", filetype::extension(*type_id));
    }
    eprintln!("{} unique resources", names.len());
    Ok(())
}

/// Write one resource (`name.ext`) of the install to `out`.
fn res_save(file: &str, out: &Path, game_dir: &Path) -> Result<()> {
    let (stem, ext) = file
        .rsplit_once('.')
        .ok_or_else(|| anyhow!("resource needs an extension: {file}"))?;
    let ty = filetype::from_extension(ext).ok_or_else(|| anyhow!("unknown extension {ext}"))?;
    let (rm, _) = index_dao_with_names(game_dir)?;
    let data = rm.get(stem, ty)?;
    fs::write(out, &data)?;
    eprintln!("{} bytes", data.len());
    Ok(())
}

/// Dump a whole GFF4 file as a JSON-like object: its type, version and top-level struct.
fn dump_gff(gff: &Gff4) -> aurora::Result<String> {
    let version = match gff.version() {
        Version::V40 => "V4.0",
        Version::V41 => "V4.1",
    };
    let mut out = String::new();
    out.push('{');
    out.push_str(&format!(
        "\n  \"type\": {},",
        json_str(&tag(gff.type_id().to_be_bytes()))
    ));
    out.push_str(&format!(
        "\n  \"type_version\": {},",
        json_str(&tag(gff.type_version().to_be_bytes()))
    ));
    out.push_str(&format!("\n  \"version\": {},", json_str(version)));
    out.push_str(&format!(
        "\n  \"platform\": {},",
        json_str(&tag(gff.platform().to_be_bytes()))
    ));
    out.push_str(&format!("\n  \"big_endian\": {},", gff.is_big_endian()));
    out.push_str("\n  \"data\": ");
    write_struct(gff, &gff.top_level(), 1, &mut out)?;
    out.push_str("\n}");
    Ok(out)
}

fn write_struct(gff: &Gff4, s: &Struct<'_>, depth: usize, out: &mut String) -> aurora::Result<()> {
    let fields = s.fields()?;
    if fields.is_empty() {
        out.push_str("{}");
        return Ok(());
    }
    if depth > MAX_DEPTH {
        out.push_str("\"<max depth>\"");
        return Ok(());
    }

    out.push('{');
    for (i, field) in fields.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('\n');
        indent(out, depth + 1);
        out.push_str(&json_str(&label_name(field.label, gff.is_big_endian())));
        out.push_str(": ");

        // A value that fails to read is shown as an error, so the rest of the dump still prints.
        let mut value = String::new();
        if let Err(e) = write_value(gff, s, field, depth + 1, &mut value) {
            value = json_str(&format!("<error: {e}>"));
        }
        out.push_str(&value);
    }
    out.push('\n');
    indent(out, depth);
    out.push('}');
    Ok(())
}

fn write_value(
    gff: &Gff4,
    s: &Struct<'_>,
    field: &Field,
    depth: usize,
    out: &mut String,
) -> aurora::Result<()> {
    let label = field.label;
    let list = field.is_list;
    match field.kind {
        FieldType::Uint8 | FieldType::Uint16 | FieldType::Uint32 | FieldType::Uint64 => {
            if list {
                s.get_uint_list(label)?.json(out)
            } else {
                s.get_uint(label)?.json(out)
            }
        }
        FieldType::Sint8 | FieldType::Sint16 | FieldType::Sint32 | FieldType::Sint64 => {
            if list {
                s.get_sint_list(label)?.json(out)
            } else {
                s.get_sint(label)?.json(out)
            }
        }
        FieldType::Float32 => {
            if list {
                s.get_f32_list(label)?.json(out)
            } else {
                s.get_f32(label)?.json(out)
            }
        }
        FieldType::Float64 => {
            if list {
                s.get_f64_list(label)?.json(out)
            } else {
                s.get_f64(label)?.json(out)
            }
        }
        // A list of 3-vectors is stored 16 bytes an element in the game's saves (the last 4 stale)
        FieldType::Vector3f if list => s
            .get_vector3_list_padded(label)?
            .map(|v| v.into_iter().map(|a| a.to_vec()).collect::<Vec<_>>())
            .json(out),
        FieldType::Vector3f
        | FieldType::Vector4f
        | FieldType::Quaternionf
        | FieldType::Color4f
        | FieldType::Matrix4x4f => {
            if list {
                s.get_vector_matrix_list(label)?.json(out)
            } else {
                s.get_vector_matrix(label)?.json(out)
            }
        }
        FieldType::String | FieldType::AsciiString => {
            if list {
                s.get_string_list(label)?.json(out)
            } else {
                s.get_string(label)?.json(out)
            }
        }
        FieldType::TlkString => {
            if list {
                s.get_talk_string_list(label)?.json(out)
            } else {
                s.get_talk_string(label)?.json(out)
            }
        }
        FieldType::NdsFixed => {
            let raw = s
                .get_data(label)?
                .map(|b| b.iter().map(|x| format!("{x:02x}")).collect::<String>());
            raw.json(out);
        }
        FieldType::Struct => {
            if list {
                match s.get_struct_list(label)? {
                    None => out.push_str("null"),
                    Some(items) => {
                        out.push('[');
                        for (i, item) in items.iter().enumerate() {
                            if i > 0 {
                                out.push_str(", ");
                            }
                            match item {
                                Some(st) => write_struct(gff, st, depth, out)?,
                                None => out.push_str("null"),
                            }
                        }
                        out.push(']');
                    }
                }
            } else {
                write_optional_struct(gff, s.get_struct(label)?, depth, out)?;
            }
        }
        FieldType::Generic => {
            write_optional_struct(gff, s.get_generic(label)?, depth, out)?;
        }
    }
    Ok(())
}

fn write_optional_struct(
    gff: &Gff4,
    st: Option<Struct<'_>>,
    depth: usize,
    out: &mut String,
) -> aurora::Result<()> {
    match st {
        Some(st) => write_struct(gff, &st, depth, out),
        None => {
            out.push_str("null");
            Ok(())
        }
    }
}

/// JSON encoding for the values the dump prints.
trait Json {
    fn json(&self, out: &mut String);
}

impl Json for u64 {
    fn json(&self, out: &mut String) {
        let _ = write!(out, "{self}");
    }
}

impl Json for u32 {
    fn json(&self, out: &mut String) {
        let _ = write!(out, "{self}");
    }
}

impl Json for i64 {
    fn json(&self, out: &mut String) {
        let _ = write!(out, "{self}");
    }
}

impl Json for f32 {
    fn json(&self, out: &mut String) {
        if self.is_finite() {
            let _ = write!(out, "{self:?}");
        } else {
            out.push_str(&json_str(&format!("{self}")));
        }
    }
}

impl Json for f64 {
    fn json(&self, out: &mut String) {
        if self.is_finite() {
            let _ = write!(out, "{self:?}");
        } else {
            out.push_str(&json_str(&format!("{self}")));
        }
    }
}

impl Json for String {
    fn json(&self, out: &mut String) {
        out.push_str(&json_str(self));
    }
}

impl Json for bool {
    fn json(&self, out: &mut String) {
        out.push_str(if *self { "true" } else { "false" });
    }
}

impl<T: Json> Json for Vec<T> {
    fn json(&self, out: &mut String) {
        out.push('[');
        for (i, v) in self.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            v.json(out);
        }
        out.push(']');
    }
}

impl<T: Json> Json for Option<T> {
    fn json(&self, out: &mut String) {
        match self {
            Some(v) => v.json(out),
            None => out.push_str("null"),
        }
    }
}

impl<A: Json, B: Json> Json for (A, B) {
    fn json(&self, out: &mut String) {
        out.push('[');
        self.0.json(out);
        out.push_str(", ");
        self.1.json(out);
        out.push(']');
    }
}

fn indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A 4-byte tag as text when every byte is printable ASCII, else as hex.
fn tag(bytes: [u8; 4]) -> String {
    if bytes.iter().all(|b| (0x20..0x7f).contains(b)) {
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        format!("0x{:08x}", u32::from_be_bytes(bytes))
    }
}

/// Field labels are read with the file's byte order, so decode them the same way. Labels that
/// are not printable tags show as hex.
fn label_name(label: u32, big_endian: bool) -> String {
    let bytes = if big_endian {
        label.to_be_bytes()
    } else {
        label.to_le_bytes()
    };
    tag(bytes)
}

#[cfg(test)]
mod tests {
    use super::annotate_routines;

    #[test]
    fn routine_ids_get_their_dao_names() {
        let text = "000097  ACTION        routine=108 argc=0\n000237  ACTION        routine=999999 argc=2\n000013  RETN\n";
        let out = annotate_routines(text);
        assert_eq!(
            out,
            "000097  ACTION        routine=108(GetCurrentEvent) argc=0\n000237  ACTION        routine=999999 argc=2\n000013  RETN\n"
        );
    }
}

#[cfg(test)]
mod dds2png_tests {
    use super::*;

    /// A DXT1 file written by the port's encoder decodes to a PNG of the same size, with the colour kept.
    #[test]
    fn a_dxt1_screen_decodes_to_a_png() {
        let pixels: Vec<u8> = (0..8 * 8).flat_map(|_| [200u8, 40, 40, 255]).collect();
        let dds = render::dds_encode::encode_dxt1(8, 8, &pixels);
        let dir = std::env::temp_dir().join(format!("dds2png-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (input, output) = (dir.join("a.dds"), dir.join("a.png"));
        fs::write(&input, dds).unwrap();
        dds2png(&input, &output).unwrap();
        let png = image::open(&output).unwrap().to_rgba8();
        assert_eq!(png.dimensions(), (8, 8));
        let p = png.get_pixel(3, 3).0;
        assert!(p[0] > 180 && p[1] < 70 && p[2] < 70, "{p:?}");
        let _ = fs::remove_dir_all(&dir);
    }
}
