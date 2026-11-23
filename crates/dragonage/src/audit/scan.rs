//! What the install says about each script: who references it (blueprints, areas, conversations,
//! plots, cutscenes, tables, other scripts) and what the bytecode itself does.

use std::collections::{BTreeMap, BTreeSet};

use crate::det::{HashMap, HashSet};
use aurora::filetype;
use aurora::gda::Table;
use aurora::gff3::{FieldType, Gff3, Struct as Gff3Struct};
use aurora::resman::ResMan;
use nwscript::{decode, Constant, Ncs, Opcode, Operands, ENTRY_OFFSET};

use crate::conversation::Conversation;
use crate::cutscene::Cutscene;
use crate::plot::Plot;

/// Where a script is named.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ref {
    /// A creature blueprint (`.utc`), through the field `field`.
    Utc {
        resref: String,
        field: String,
    },
    Utp {
        resref: String,
        field: String,
    },
    Utt {
        resref: String,
        field: String,
    },
    Uti {
        resref: String,
        field: String,
    },
    /// An area (`.are`): the field path, `OnEnter` or `CreatureList/Script`.
    Are {
        resref: String,
        path: String,
    },
    /// A conversation line condition, action or end action.
    DlgCond {
        dlg: String,
        line: usize,
        param: i64,
    },
    DlgAction {
        dlg: String,
        line: usize,
        param: i64,
    },
    DlgEnd {
        dlg: String,
    },
    Plot {
        plo: String,
    },
    Cutscene {
        cut: String,
    },
    /// A table cell in a column whose name says script.
    Table {
        table: String,
        id: i32,
        column: String,
    },
    Campaign,
    /// A string constant of another script.
    Script {
        caller: String,
    },
}

/// The bytecode facts of one script.
#[derive(Clone, Debug, Default)]
pub struct Analysis {
    pub load_error: Option<String>,
    /// Calls `GetEventType` (routine 111).
    pub uses_event_type: bool,
    /// Calls any `GetEvent*` routine.
    pub uses_event: bool,
    /// Integers compared for equality, in code order (the event switch of an event script).
    pub compared: Vec<i32>,
    pub routines: BTreeSet<u16>,
    /// String constants.
    pub strings: BTreeSet<String>,
    /// Code size in bytes.
    pub size: usize,
}

/// The install's script facts.
#[derive(Default)]
pub struct Index {
    /// Script names, lowercase, sorted.
    pub scripts: Vec<String>,
    pub analysis: HashMap<String, Analysis>,
    pub refs: HashMap<String, Vec<Ref>>,
    /// Creature and placeable blueprints by the conversation they carry (lowercase dlg name).
    pub speakers: HashMap<String, Vec<String>>,
    /// Conversation names read.
    pub dialogs: Vec<String>,
    /// Plot names read.
    pub plots: Vec<String>,
    /// Each plot file's GUID and flag ids, by lowercase plot name.
    pub plot_flags: HashMap<String, (String, Vec<i64>)>,
    /// Resources read, by kind.
    pub counts: BTreeMap<&'static str, usize>,
    /// Resources that could not be read or parsed, with the reason.
    pub failures: Vec<(String, String)>,
}

fn is_script_label(label: &str) -> bool {
    let l = label.to_ascii_lowercase();
    l.contains("script") || (l.starts_with("on") && l.len() > 2)
}

/// The script-valued string fields of a GFF3 struct and everything below it, as (path, value).
fn collect_scripts(s: &Gff3Struct<'_>, path: &str, out: &mut Vec<(String, String)>, depth: u32) {
    if depth > 8 {
        return;
    }
    for label in s.field_names() {
        let here = if path.is_empty() {
            label.clone()
        } else {
            format!("{path}/{label}")
        };
        match s.field_type(label) {
            Some(FieldType::ExoString | FieldType::ResRef) => {
                if is_script_label(label) {
                    if let Ok(Some(v)) = s.get_string(label) {
                        if !v.is_empty() {
                            out.push((here, v));
                        }
                    }
                }
            }
            Some(FieldType::Struct) => {
                if let Ok(c) = s.strukt(label) {
                    collect_scripts(&c, &here, out, depth + 1);
                }
            }
            Some(FieldType::List) => {
                if let Ok(l) = s.list(label) {
                    for c in l.iter() {
                        collect_scripts(&c, &here, out, depth + 1);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Decode `bytes` and note what the script does.
pub fn analyse(bytes: &[u8]) -> Analysis {
    let mut a = Analysis::default();
    let ncs = match Ncs::parse(bytes) {
        Ok(n) => n,
        Err(e) => {
            a.load_error = Some(e.to_string());
            return a;
        }
    };
    let code = ncs.code();
    a.size = code.len();
    let mut pc = ENTRY_OFFSET;
    let mut last_int: Option<i32> = None;
    while pc < code.len() {
        let ins = match decode(code, pc) {
            Ok(i) => i,
            Err(e) => {
                a.load_error = Some(format!("at 0x{pc:06X}: {}", e.root()));
                return a;
            }
        };
        match (&ins.opcode, &ins.operands) {
            (Opcode::Action, Operands::Action { routine, .. }) => {
                a.routines.insert(*routine);
                if *routine == 111 {
                    a.uses_event_type = true;
                }
                if matches!(
                    *routine,
                    109 | 111 | 113 | 115 | 117 | 119 | 126 | 131 | 735
                ) {
                    a.uses_event = true;
                }
            }
            (Opcode::Const, Operands::Constant(Constant::String(s))) => {
                a.strings.insert(s.clone());
            }
            (Opcode::Equal, _) if ins.ty == nwscript::ncs::ty::INT_INT => {
                if let Some(n) = last_int {
                    a.compared.push(n);
                }
            }
            _ => {}
        }
        last_int = match (&ins.opcode, &ins.operands) {
            (Opcode::Const, Operands::Constant(Constant::Int(n))) => Some(*n),
            _ => None,
        };
        pc += ins.len;
    }
    a
}

/// The `ID` column of row `r`, or the row index if the table has none.
fn id_of(table: &Table, r: usize) -> i32 {
    match (table.column_index("ID"), table.row(r)) {
        (Some(c), Some(row)) => row.int(c),
        _ => r as i32,
    }
}

fn ty(ext: &str) -> u16 {
    filetype::from_extension(ext).expect("known file type")
}

impl Index {
    /// Read the install. `names` is the sorted resource list of the install; `entry_scripts` are
    /// the campaign scripts to count as references.
    pub fn build(rm: &ResMan, names: &[(String, u16)], entry_scripts: &[String]) -> Index {
        let ncs_ty = ty("ncs");
        let mut ix = Index::default();
        for (name, t) in names {
            if *t == ncs_ty {
                let key = name.to_ascii_lowercase();
                ix.scripts.push(key.clone());
                match rm.get(name, ncs_ty) {
                    Ok(bytes) => {
                        ix.analysis.insert(key, analyse(&bytes));
                    }
                    Err(e) => ix.failures.push((format!("{name}.ncs"), e.to_string())),
                }
            }
        }
        ix.scripts.sort();
        ix.scripts.dedup();
        let known: HashSet<String> = ix.scripts.iter().cloned().collect();

        let add = |refs: &mut HashMap<String, Vec<Ref>>, script: &str, r: Ref| {
            let key = script
                .trim_end_matches(".ncs")
                .trim_end_matches(".nss")
                .to_ascii_lowercase();
            if known.contains(&key) {
                refs.entry(key).or_default().push(r);
            }
        };

        // Blueprints and areas.
        let gff3 = [
            ("utc", "creatures"),
            ("utp", "placeables"),
            ("utt", "triggers"),
            ("uti", "items"),
            ("are", "areas"),
        ];
        for (ext, kind) in gff3 {
            let t = ty(ext);
            for (name, nt) in names {
                if *nt != t {
                    continue;
                }
                let Ok(bytes) = rm.get(name, t) else {
                    ix.failures
                        .push((format!("{name}.{ext}"), "unreadable".into()));
                    continue;
                };
                let Ok(gff) = Gff3::parse(&bytes) else {
                    ix.failures
                        .push((format!("{name}.{ext}"), "not a GFF3".into()));
                    continue;
                };
                *ix.counts.entry(kind).or_default() += 1;
                let top = gff.top();
                let mut found = Vec::new();
                collect_scripts(&top, "", &mut found, 0);
                for (path, script) in found {
                    let resref = name.to_ascii_lowercase();
                    let field = path.clone();
                    let r = match ext {
                        "utc" => Ref::Utc { resref, field },
                        "utp" => Ref::Utp { resref, field },
                        "utt" => Ref::Utt { resref, field },
                        "uti" => Ref::Uti { resref, field },
                        _ => Ref::Are { resref, path },
                    };
                    add(&mut ix.refs, &script, r);
                }
                if matches!(ext, "utc" | "utp") {
                    if let Ok(Some(conv)) = top.get_string("Conversation") {
                        if !conv.is_empty() {
                            ix.speakers
                                .entry(conv.to_ascii_lowercase())
                                .or_default()
                                .push(format!("{}.{ext}", name.to_ascii_lowercase()));
                        }
                    }
                }
            }
        }

        // Conversations.
        let dlg_ty = ty("dlg");
        for (name, nt) in names {
            if *nt != dlg_ty {
                continue;
            }
            let Ok(bytes) = rm.get(name, dlg_ty) else {
                continue;
            };
            match Conversation::parse(&bytes) {
                Ok(conv) => {
                    let dlg = name.to_ascii_lowercase();
                    ix.dialogs.push(dlg.clone());
                    for (i, line) in conv.nodes.iter().enumerate() {
                        if !line.cond.script.is_empty() {
                            add(
                                &mut ix.refs,
                                &line.cond.script,
                                Ref::DlgCond {
                                    dlg: dlg.clone(),
                                    line: i,
                                    param: line.cond.param,
                                },
                            );
                        }
                        if !line.action.script.is_empty() {
                            add(
                                &mut ix.refs,
                                &line.action.script,
                                Ref::DlgAction {
                                    dlg: dlg.clone(),
                                    line: i,
                                    param: line.action.param,
                                },
                            );
                        }
                    }
                    if !conv.end.script.is_empty() {
                        add(&mut ix.refs, &conv.end.script, Ref::DlgEnd { dlg });
                    }
                }
                Err(e) => ix.failures.push((format!("{name}.dlg"), e.to_string())),
            }
        }

        // Plots.
        let plo_ty = ty("plo");
        for (name, nt) in names {
            if *nt != plo_ty {
                continue;
            }
            let Ok(bytes) = rm.get(name, plo_ty) else {
                continue;
            };
            match Plot::parse(&bytes) {
                Ok(plot) => {
                    ix.plots.push(name.to_ascii_lowercase());
                    if let Some(first) = plot.entries.first() {
                        ix.plot_flags.insert(
                            name.to_ascii_lowercase(),
                            (
                                first.guid.clone(),
                                plot.entries
                                    .iter()
                                    .flat_map(|e| e.flags.iter().map(|f| f.id))
                                    .collect(),
                            ),
                        );
                    }
                    for e in &plot.entries {
                        if !e.script.is_empty() {
                            add(
                                &mut ix.refs,
                                &e.script,
                                Ref::Plot {
                                    plo: name.to_ascii_lowercase(),
                                },
                            );
                        }
                    }
                }
                Err(e) => ix.failures.push((format!("{name}.plo"), e.to_string())),
            }
        }

        // Cutscenes.
        let cut_ty = ty("cut");
        for (name, nt) in names {
            if *nt != cut_ty {
                continue;
            }
            let Ok(bytes) = rm.get(name, cut_ty) else {
                continue;
            };
            match Cutscene::parse(&bytes) {
                Ok(cut) => {
                    *ix.counts.entry("cutscenes").or_default() += 1;
                    if !cut.end_script.is_empty() {
                        add(
                            &mut ix.refs,
                            &cut.end_script,
                            Ref::Cutscene {
                                cut: name.to_ascii_lowercase(),
                            },
                        );
                    }
                }
                Err(e) => ix.failures.push((format!("{name}.cut"), e.to_string())),
            }
        }

        // Tables: any cell of a column whose header says script.
        let gda_ty = ty("gda");
        for (name, nt) in names {
            if *nt != gda_ty {
                continue;
            }
            let Ok(bytes) = rm.get(name, gda_ty) else {
                continue;
            };
            let Ok(table) = Table::from_gda(&bytes) else {
                continue;
            };
            let columns: Vec<(usize, String)> = table
                .headers()
                .iter()
                .enumerate()
                .filter(|(_, h)| h.to_ascii_lowercase().contains("script"))
                .map(|(i, h)| (i, h.clone()))
                .collect();
            if columns.is_empty() {
                continue;
            }
            for r in 0..table.row_count() {
                let Some(row) = table.row(r) else { continue };
                for (c, header) in &columns {
                    let v = row.string(*c);
                    if !v.is_empty() && v != "****" {
                        add(
                            &mut ix.refs,
                            v,
                            Ref::Table {
                                table: name.to_ascii_lowercase(),
                                id: id_of(&table, r),
                                column: header.clone(),
                            },
                        );
                    }
                }
            }
        }

        for s in entry_scripts {
            if !s.is_empty() {
                add(&mut ix.refs, s, Ref::Campaign);
            }
        }

        // Other scripts' string constants.
        let mut callers: Vec<(String, String)> = Vec::new();
        for (caller, a) in &ix.analysis {
            for s in &a.strings {
                let k = s.trim_end_matches(".ncs").to_ascii_lowercase();
                if k.len() >= 5 && k != *caller && known.contains(&k) {
                    callers.push((k, caller.clone()));
                }
            }
        }
        for (script, caller) in callers {
            add(&mut ix.refs, &script, Ref::Script { caller });
        }
        for refs in ix.refs.values_mut() {
            refs.sort();
            refs.dedup();
        }
        ix
    }
}
