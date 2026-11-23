//! `lod-census`: which level of detail each model and room layout uses, across an install.
//!
//! Two passes, either or both:
//! - `--fields` walks every RML, ARL and MMH and tallies the GFF4 fields they hold, by struct and
//!   by field id. The ids are the port's `F_*` constants and the C++ `src/aurora/gff4fields.h`
//!   names, so a switch distance or a LOD flag shows up even where the port does not read it.
//! - `--models` groups the MMH names into families (`<base>` and `<base>_<digit>`), parses each
//!   variant with the viewer's loader, and counts meshes, vertices and triangles per variant, with
//!   the texture slots of its materials. `--families <file>` limits it to the bases in the file.
//!
//! The report is Markdown, written to `--out` (or stdout).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use aurora::filetype;
use aurora::gff4::{FieldType, Gff4, Struct};
use render::model_dragonage::{msh_name, MaterialData, ModelData};

/// Deeper nesting than this is cut off, in case a reference cycle is followed.
const MAX_DEPTH: usize = 64;

const USAGE: &str =
    "usage: tools lod-census [--fields] [--models] [--families <file>] [--out <file>] [game_dir]
  --fields     tally the GFF4 fields of every RML, ARL and MMH
  --models     parse the model families and count vertices and triangles per variant
  --families   with --models, only the bases listed in the file (one per line)
  --names      measure exactly the MMH names listed in the file (`_ll`, `_lc`, `_1`, ...)
  (game_dir defaults to $DAO_PATH; with neither flag both passes run)";

/// A GFF4 field key: struct label, field id, field kind, is a list.
type FieldKey = (String, u32, String, bool);

/// One variant of a family: `None` is the bare name (`<base>`), `Some(d)` is `<base>_<d>`.
type Variant = Option<u8>;

/// What one model variant holds.
#[derive(Debug, Default, Clone)]
struct Measured {
    meshes: usize,
    vertices: usize,
    triangles: usize,
    /// Material object names, sorted.
    materials: BTreeSet<String>,
    /// Texture slots of the materials, as `slot=resource`, sorted.
    textures: BTreeSet<String>,
    /// Why the variant could not be measured, if it could not.
    error: Option<String>,
}

pub fn cli(args: &[String]) -> Result<()> {
    let mut fields = false;
    let mut models = false;
    let mut families: Option<PathBuf> = None;
    let mut names: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut dir: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--fields" => fields = true,
            "--models" => models = true,
            "--families" => {
                families = Some(PathBuf::from(it.next().ok_or_else(|| anyhow!(USAGE))?))
            }
            "--names" => names = Some(PathBuf::from(it.next().ok_or_else(|| anyhow!(USAGE))?)),
            "--out" => out = Some(PathBuf::from(it.next().ok_or_else(|| anyhow!(USAGE))?)),
            other if other.starts_with("--") => {
                return Err(anyhow!("{USAGE}\nunknown option {other}"))
            }
            other => dir = Some(PathBuf::from(other)),
        }
    }
    if !fields && !models && names.is_none() {
        fields = true;
        models = true;
    }
    let game_dir = match dir {
        Some(dir) => dir,
        None => PathBuf::from(
            std::env::var_os("DAO_PATH").ok_or_else(|| anyhow!("{USAGE}\nDAO_PATH is not set"))?,
        ),
    };
    let wanted = families.map(|path| read_family_list(&path)).transpose()?;
    let named = names.map(|path| read_family_list(&path)).transpose()?;

    let (rm, names) = crate::index_dao_with_names(&game_dir)?;
    let mut report = String::new();

    if fields {
        field_pass(&rm, &names, &mut report)?;
        gda_pass(&rm, &names, &mut report)?;
    }
    if models {
        model_pass(&rm, &names, wanted.as_ref(), &mut report)?;
    }
    if let Some(list) = &named {
        named_pass(&rm, list, &mut report)?;
    }

    match out {
        Some(path) => {
            fs::write(&path, &report).with_context(|| format!("writing {}", path.display()))?;
            eprintln!("wrote {}", path.display());
        }
        None => print!("{report}"),
    }
    Ok(())
}

fn read_family_list(path: &Path) -> Result<BTreeSet<String>> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect())
}

/// The field ids of a dump, one per key of every struct (`"0x70170000": ...`). A key's top 16
/// bits, byte-swapped, are the id (`0x70170000` is 6000), as in the dump's `F_*` constants.
fn dump_key_ids(text: &str) -> Vec<u32> {
    let mut ids = Vec::new();
    for line in text.lines() {
        let line = line.trim_start();
        let Some(rest) = line.strip_prefix("\"0x") else {
            continue;
        };
        let Some(hex) = rest.get(..8) else {
            continue;
        };
        if !rest[8..].starts_with("\":") {
            continue;
        }
        if let Ok(key) = u32::from_str_radix(hex, 16) {
            ids.push(u32::from(((key >> 16) as u16).swap_bytes()));
        }
    }
    ids
}

/// The struct tag as text (`RML `), or hex when it is not printable.
fn tag_text(label: u32) -> String {
    let bytes = label.to_be_bytes();
    if bytes.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        format!("0x{label:08x}")
    }
}

/// Walk the struct tree of one file, counting each field key once per occurrence.
fn walk(st: &Struct<'_>, depth: usize, tally: &mut BTreeMap<FieldKey, usize>) -> Result<()> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    let label = tag_text(st.label());
    for field in st.fields()? {
        let key = (
            label.clone(),
            field.label,
            format!("{:?}", field.kind),
            field.is_list,
        );
        *tally.entry(key).or_default() += 1;
        // Typed structs and generic (untyped) structs both hold fields; the MMH nodes are generic.
        match (field.kind, field.is_list) {
            (FieldType::Struct, true) => {
                for child in st
                    .get_struct_list(field.label)?
                    .unwrap_or_default()
                    .into_iter()
                    .flatten()
                {
                    walk(&child, depth + 1, tally)?;
                }
            }
            (FieldType::Struct, false) => {
                if let Some(child) = st.get_struct(field.label)? {
                    walk(&child, depth + 1, tally)?;
                }
            }
            // The MMH node list (6999) is a generic whose fields are the child nodes, as in
            // `child_structs`; its list flag does not change how it is read.
            (FieldType::Generic, _) => {
                if let Some(child) = st.get_generic(field.label)? {
                    walk(&child, depth + 1, tally)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// The field census: per file type, the fields of every file (RML, ARL and MMH).
fn field_pass(
    rm: &aurora::resman::ResMan,
    names: &[(String, u16)],
    report: &mut String,
) -> Result<()> {
    let kinds = [("RML", "rml"), ("ARL", "arl"), ("MMH", "mmh")];
    let _ = writeln!(report, "## GFF4 field census (RML, ARL, MMH)\n");
    let _ = writeln!(
        report,
        "Each row is one field key of one struct: `files` is the number of files that hold it, `count` the total occurrences.\n"
    );
    for (label, ext) in kinds {
        let ty = filetype::from_extension(ext).ok_or_else(|| anyhow!("no type for {ext}"))?;
        let mut tally: BTreeMap<FieldKey, (usize, usize)> = BTreeMap::new();
        // Every key of the dump, at any depth: the generic nodes of an MMH are read by id but
        // enumerated by index, so only the dump shows their ids.
        let mut any_depth: BTreeMap<u32, (usize, usize)> = BTreeMap::new();
        let mut files = 0usize;
        let mut failed = 0usize;
        for (name, file_ty) in names {
            if *file_ty != ty {
                continue;
            }
            let Ok(bytes) = rm.get(name, ty) else {
                failed += 1;
                continue;
            };
            let Ok(gff) = Gff4::parse(bytes) else {
                failed += 1;
                continue;
            };
            files += 1;
            let mut per_file = BTreeMap::new();
            if walk(&gff.top_level(), 0, &mut per_file).is_err() {
                failed += 1;
                continue;
            }
            for (key, count) in per_file {
                let entry = tally.entry(key).or_default();
                entry.0 += 1;
                entry.1 += count;
            }
            let mut ids: BTreeMap<u32, usize> = BTreeMap::new();
            if let Ok(text) = crate::dump_gff(&gff) {
                for id in dump_key_ids(&text) {
                    *ids.entry(id).or_default() += 1;
                }
            }
            for (id, count) in ids {
                let entry = any_depth.entry(id).or_default();
                entry.0 += 1;
                entry.1 += count;
            }
        }
        let _ = writeln!(report, "### {label}: {files} files ({failed} unreadable)\n");
        let _ = writeln!(
            report,
            "By struct (the typed structs; generic nodes are not named here):\n"
        );
        let _ = writeln!(
            report,
            "| struct | field id | kind | list | files | count |"
        );
        let _ = writeln!(report, "|---|---:|---|---|---:|---:|");
        for ((st, id, kind, list), (files, count)) in &tally {
            let _ = writeln!(
                report,
                "| {st} | {id} | {kind} | {list} | {files} | {count} |"
            );
        }
        let _ = writeln!(report, "\nEvery field id at any depth (from the dump):\n");
        let _ = writeln!(report, "| field id | files | count |");
        let _ = writeln!(report, "|---:|---:|---:|");
        for (id, (files, count)) in &any_depth {
            let _ = writeln!(report, "| {id} | {files} | {count} |");
        }
        let _ = writeln!(report);
    }
    Ok(())
}

/// The GDA tables: every table with a column about level of detail or distance, and the
/// `LODDistance` values where a table has that column (`gda::find_gda_header` names the hashes).
fn gda_pass(
    rm: &aurora::resman::ResMan,
    names: &[(String, u16)],
    report: &mut String,
) -> Result<()> {
    let gda_ty = filetype::from_extension("gda").ok_or_else(|| anyhow!("no gda type"))?;
    let mut tables = 0usize;
    let mut failed = 0usize;
    let mut with_column: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut lod_rows: Vec<String> = Vec::new();
    for (name, ty) in names {
        if *ty != gda_ty {
            continue;
        }
        let Ok(bytes) = rm.get(name, gda_ty) else {
            failed += 1;
            continue;
        };
        let Ok(table) = aurora::gda::Table::from_gda(&bytes) else {
            failed += 1;
            continue;
        };
        tables += 1;
        let hits: Vec<String> = table
            .headers()
            .iter()
            .filter(|h| {
                let l = h.to_ascii_lowercase();
                l.contains("lod") || l.contains("distance") || l.contains("detail")
            })
            .cloned()
            .collect();
        for header in hits {
            with_column.entry(header).or_default().push(name.clone());
        }
        if let (Some(lod), Some(first)) = (
            table.column_index("LODDistance"),
            table.column_index("Name").or(Some(0)),
        ) {
            for i in 0..table.row_count() {
                if let Some(row) = table.row(i) {
                    lod_rows.push(format!(
                        "{name}: {} = {}",
                        row.string(first),
                        row.string(lod)
                    ));
                }
            }
        }
    }
    let _ = writeln!(
        report,
        "## GDA tables with a level-of-detail or distance column\n"
    );
    let _ = writeln!(report, "{tables} tables read, {failed} unreadable.\n");
    let _ = writeln!(report, "| column | tables | examples |");
    let _ = writeln!(report, "|---|---:|---|");
    for (header, tabs) in &with_column {
        let examples: Vec<&str> = tabs.iter().take(6).map(String::as_str).collect();
        let _ = writeln!(
            report,
            "| {header} | {} | {} |",
            tabs.len(),
            examples.join(", ")
        );
    }
    let _ = writeln!(
        report,
        "\n`LODDistance` rows: {} (first 60 shown)\n",
        lod_rows.len()
    );
    for row in lod_rows.iter().take(60) {
        let _ = writeln!(report, "- {row}");
    }
    let _ = writeln!(report);
    Ok(())
}

/// The suffix class of an MMH name, for the naming census.
fn suffix_class(name: &str) -> String {
    let b = name.as_bytes();
    if b.len() >= 2 && b[b.len() - 2] == b'_' && b[b.len() - 1].is_ascii_digit() {
        return format!("_{}", b[b.len() - 1] as char);
    }
    if let Some((_, suffix)) = name.rsplit_once('_') {
        if suffix.chars().all(|c| c.is_ascii_digit()) {
            return "_<number>".to_owned();
        }
        if suffix.starts_with("lod") {
            return "_lod*".to_owned();
        }
        if suffix == "ll" || suffix == "lc" || suffix == "low" || suffix == "lowlod" {
            return format!("_{suffix}");
        }
        return "other _<word>".to_owned();
    }
    "bare".to_owned()
}

/// `base` and the variant digit of `name`: `brc999d_10_0` is (`brc999d_10`, Some(0)).
fn split_variant(name: &str) -> (String, Variant) {
    let b = name.as_bytes();
    if b.len() >= 3 && b[b.len() - 2] == b'_' && b[b.len() - 1].is_ascii_digit() {
        (
            name[..name.len() - 2].to_owned(),
            Some(b[b.len() - 1] - b'0'),
        )
    } else {
        (name.to_owned(), None)
    }
}

fn variant_label(variant: Variant) -> String {
    match variant {
        None => "bare".to_owned(),
        Some(d) => format!("_{d}"),
    }
}

/// Parse one model variant and measure it.
fn measure(rm: &aurora::resman::ResMan, name: &str) -> Measured {
    let mmh_ty = filetype::from_extension("mmh").unwrap_or_default();
    let msh_ty = filetype::from_extension("msh").unwrap_or_default();
    let mao_ty = filetype::from_extension("mao").unwrap_or_default();
    let mut out = Measured::default();
    let mmh = match rm.get(name, mmh_ty) {
        Ok(bytes) => bytes,
        Err(e) => {
            out.error = Some(format!("{e:#}"));
            return out;
        }
    };
    let msh = match msh_name(&mmh) {
        Ok(reference) if !reference.is_empty() => {
            let base = match reference.rsplit_once('.') {
                Some((stem, ext)) if ext.eq_ignore_ascii_case("msh") => stem.to_owned(),
                _ => reference,
            };
            rm.get(&base, msh_ty).ok()
        }
        _ => None,
    };
    let model = match ModelData::parse(&mmh, msh.as_deref()) {
        Ok(model) => model,
        Err(e) => {
            out.error = Some(format!("{e:#}"));
            return out;
        }
    };
    out.meshes = model.meshes.len();
    for mesh in &model.meshes {
        out.vertices += mesh.vertices.positions.len();
        out.triangles += mesh.indices.len() / 3;
        if out.materials.insert(mesh.material_name.clone()) {
            if let Ok(bytes) = rm.get(&mesh.material_name, mao_ty) {
                if let Ok(mao) = MaterialData::parse(&bytes) {
                    for (slot, res) in &mao.textures {
                        out.textures.insert(format!("{slot}={res}"));
                    }
                }
            }
        }
    }
    out
}

/// Measure exact model names, one row each: the names given with `--names`.
fn named_pass(
    rm: &aurora::resman::ResMan,
    list: &BTreeSet<String>,
    report: &mut String,
) -> Result<()> {
    let _ = writeln!(report, "## Named models\n");
    let _ = writeln!(
        report,
        "| model | meshes | vertices | triangles | materials | texture slots | error |"
    );
    let _ = writeln!(report, "|---|---:|---:|---:|---:|---:|---|");
    for name in list {
        let m = measure(rm, name);
        let error = m.error.clone().unwrap_or_default();
        let _ = writeln!(
            report,
            "| {name} | {} | {} | {} | {} | {} | {} |",
            m.meshes,
            m.vertices,
            m.triangles,
            m.materials.len(),
            m.textures.len(),
            error
        );
    }
    let _ = writeln!(report);
    Ok(())
}

/// The model pass: families with at least two variants, measured per variant.
fn model_pass(
    rm: &aurora::resman::ResMan,
    names: &[(String, u16)],
    wanted: Option<&BTreeSet<String>>,
    report: &mut String,
) -> Result<()> {
    let mmh_ty = filetype::from_extension("mmh").unwrap_or_default();

    // The naming census, over every MMH.
    let mut classes: BTreeMap<String, usize> = BTreeMap::new();
    let mut families: BTreeMap<String, BTreeSet<Variant>> = BTreeMap::new();
    let mut mmh_total = 0usize;
    for (name, ty) in names {
        if *ty != mmh_ty {
            continue;
        }
        mmh_total += 1;
        *classes.entry(suffix_class(name)).or_default() += 1;
        let (base, variant) = split_variant(name);
        families.entry(base).or_default().insert(variant);
    }
    let all_families = families.values().filter(|v| v.len() >= 2).count();

    let _ = writeln!(report, "## Model naming census\n");
    let _ = writeln!(report, "{mmh_total} MMH resources. Name suffix classes:\n");
    let _ = writeln!(report, "| suffix | MMH names |");
    let _ = writeln!(report, "|---|---:|");
    for (class, count) in &classes {
        let _ = writeln!(report, "| {class} | {count} |");
    }
    let _ = writeln!(
        report,
        "\n{all_families} families have at least two variants (`<base>` or `<base>_<d>`).\n"
    );

    // The families measured: all, or the listed bases.
    let selected: Vec<(String, BTreeSet<Variant>)> = families
        .into_iter()
        .filter(|(base, variants)| variants.len() >= 2 && wanted.is_none_or(|w| w.contains(base)))
        .collect();

    let _ = writeln!(report, "## Model variants: vertices and triangles\n");
    let _ = writeln!(report, "{} families measured.\n", selected.len());
    let _ = writeln!(
        report,
        "| family | variant | meshes | vertices | triangles | materials | texture slots |"
    );
    let _ = writeln!(report, "|---|---|---:|---:|---:|---:|---:|");

    // Per family, the variants measured, for the summary.
    let mut highest: BTreeMap<String, usize> = BTreeMap::new();
    let mut zero_vs_one = [0usize; 3]; // _0 more triangles than _1, equal, fewer
    let mut tex_differs = 0usize;
    let mut tex_examples: Vec<String> = Vec::new();
    let mut errors = 0usize;
    let mut measured_families = 0usize;

    for (base, variants) in &selected {
        let mut rows: Vec<(Variant, Measured)> = Vec::new();
        for variant in variants {
            let name = match variant {
                None => base.clone(),
                Some(d) => format!("{base}_{d}"),
            };
            rows.push((*variant, measure(rm, &name)));
        }
        rows.sort_by_key(|(v, _)| v.map_or(-1i32, i32::from));
        let usable: Vec<&(Variant, Measured)> =
            rows.iter().filter(|(_, m)| m.error.is_none()).collect();
        if usable.len() < 2 {
            errors += rows.iter().filter(|(_, m)| m.error.is_some()).count();
            continue;
        }
        measured_families += 1;
        for (variant, m) in &rows {
            match &m.error {
                Some(e) => {
                    errors += 1;
                    let _ = writeln!(
                        report,
                        "| {base} | {} | error: {e} | | | | |",
                        variant_label(*variant)
                    );
                }
                None => {
                    let _ = writeln!(
                        report,
                        "| {base} | {} | {} | {} | {} | {} | {} |",
                        variant_label(*variant),
                        m.meshes,
                        m.vertices,
                        m.triangles,
                        m.materials.len(),
                        m.textures.len()
                    );
                }
            }
        }
        // The variant with the most triangles, and the largest vertex count, per family.
        // Ties go to the lower variant (the bare name, then `_0`): `rev` makes `max_by_key` keep the first.
        if let Some((top, _)) = usable.iter().rev().max_by_key(|(_, m)| m.triangles) {
            *highest.entry(variant_label(*top)).or_default() += 1;
        }
        let find = |d: Option<u8>| usable.iter().find(|(v, _)| *v == d).map(|(_, m)| m);
        if let (Some(a), Some(b)) = (find(Some(0)), find(Some(1))) {
            match a.triangles.cmp(&b.triangles) {
                std::cmp::Ordering::Greater => zero_vs_one[0] += 1,
                std::cmp::Ordering::Equal => zero_vs_one[1] += 1,
                std::cmp::Ordering::Less => zero_vs_one[2] += 1,
            }
        }
        // Do the variants draw with different textures?
        let texture_sets: BTreeSet<&BTreeSet<String>> =
            usable.iter().map(|(_, m)| &m.textures).collect();
        if texture_sets.len() > 1 {
            tex_differs += 1;
            if tex_examples.len() < 12 {
                tex_examples.push(base.clone());
            }
        }
    }

    let _ = writeln!(report, "\n## Summary\n");
    let _ = writeln!(
        report,
        "- families measured with at least two readable variants: {measured_families}"
    );
    let _ = writeln!(report, "- unreadable variants: {errors}");
    let _ = writeln!(report, "- variant with the most triangles, per family:");
    for (label, count) in &highest {
        let _ = writeln!(report, "  - {label}: {count}");
    }
    let _ = writeln!(
        report,
        "- `_0` against `_1` (triangles): `_0` more {}, equal {}, fewer {}",
        zero_vs_one[0], zero_vs_one[1], zero_vs_one[2]
    );
    let _ = writeln!(
        report,
        "- families whose variants use different texture slots: {tex_differs}"
    );
    if !tex_examples.is_empty() {
        let _ = writeln!(report, "  - examples: {}", tex_examples.join(", "));
    }
    let _ = writeln!(report);
    Ok(())
}
