//! `tools dlg-dump <name> [dir]`: a conversation (`.dlg`) as its lines. Each line shows its speaker, its text (the
//! talk table's when the file has none), its condition and action with the plot flags named (from the install's
//! `.plo` files), its script conditions, its cutscene, its active tags and its children.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result};
use aurora::filetype;
use dragonage::conversation::Conversation;
use dragonage::plot::{Plot, PlotCond};

/// The plot GUID to (plot resref, flag id to flag name), from every `.plo` of the install.
type PlotNames = HashMap<String, (String, HashMap<i64, String>)>;

/// Print the conversation `name` (a `.dlg` resref) of the install at `game_dir`.
pub fn dlg_dump(name: &str, game_dir: &Path) -> Result<()> {
    let (rm, names) = crate::index_dao_with_names(game_dir)?;
    let stem = name.strip_suffix(".dlg").unwrap_or(name);
    let dlg_type = filetype::from_extension("dlg").context("dlg file type unknown")?;
    let plo_type = filetype::from_extension("plo").context("plo file type unknown")?;

    let data = rm
        .get(stem, dlg_type)
        .with_context(|| format!("reading {stem}.dlg"))?;
    let conv = Conversation::parse(&data).with_context(|| format!("parsing {stem}.dlg"))?;

    let mut plots: PlotNames = HashMap::new();
    for (plo, ty) in &names {
        if *ty != plo_type {
            continue;
        }
        let Ok(bytes) = rm.get(plo, plo_type) else {
            continue;
        };
        let Ok(plot) = Plot::parse(&bytes) else {
            continue;
        };
        for entry in &plot.entries {
            let flags = entry.flags.iter().map(|f| (f.id, f.name.clone())).collect();
            plots.insert(entry.guid.clone(), (entry.resref.clone(), flags));
        }
    }

    let talk = dragonage::guibackend::load_talk_table(&rm).ok();

    let mut out = String::new();
    let _ = writeln!(
        out,
        "{stem}.dlg: {} lines, roots {:?}, vo_bank {:?}",
        conv.nodes.len(),
        conv.roots,
        conv.vo_bank
    );
    if conv.end != PlotCond::default() {
        let _ = writeln!(out, "end: {}", cond_text(&conv.end, &plots));
    }
    for (i, line) in conv.nodes.iter().enumerate() {
        let kind = if line.is_reply { "REPLY" } else { "NPC" };
        let text = if line.text.text.is_empty() {
            talk.as_ref()
                .and_then(|t| t.text(line.text.strref))
                .unwrap_or_default()
        } else {
            line.text.text.clone()
        };
        let _ = writeln!(
            out,
            "[{i}] {kind} {} strref={} {:?}",
            line.speaker,
            line.text.strref,
            text.replace('\n', " ")
        );
        if !line.stage_name.is_empty() {
            let _ = writeln!(out, "    stage: {}", line.stage_name);
        }
        if line.cond != PlotCond::default() {
            let _ = writeln!(out, "    if: {}", cond_text(&line.cond, &plots));
        }
        if line.action != PlotCond::default() {
            let _ = writeln!(out, "    do: {}", cond_text(&line.action, &plots));
        }
        if line.has_cut || !line.cut_resref.is_empty() {
            let _ = writeln!(
                out,
                "    cut: {:?} (embedded={})",
                line.cut_resref, line.has_cut
            );
        }
        if line.visibility != 0 {
            let _ = writeln!(out, "    visibility: {}", line.visibility);
        }
        for tag in &line.active {
            let _ = writeln!(out, "    active: {}={}", tag.key, tag.value);
        }
        if !line.children.is_empty() {
            let _ = writeln!(out, "    children: {:?}", line.children);
        }
    }
    print!("{out}");
    Ok(())
}

/// A plot flag test or action as `plot.flag_name[id]==value`, plus a script call, or `-` for none.
fn cond_text(c: &PlotCond, plots: &PlotNames) -> String {
    let mut parts = Vec::new();
    if let Some((guid, flag, value)) = c.flag_use() {
        let (plot, flag_name) = match plots.get(guid) {
            Some((resref, flags)) => (
                resref.as_str(),
                flags.get(&flag).map(String::as_str).unwrap_or("?"),
            ),
            None => ("?", "?"),
        };
        parts.push(format!(
            "{plot}.{flag_name}[{flag}]={}",
            if value { "set" } else { "clear" }
        ));
    }
    if !c.script.is_empty() {
        parts.push(format!("script {}({})", c.script, c.param));
    }
    if parts.is_empty() {
        "-".to_string()
    } else {
        parts.join(" + ")
    }
}
