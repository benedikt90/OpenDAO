//! The audit as Markdown (`src-rs/AUDIT.md`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use super::flow::Flow;
use super::{Audit, Record, Role, Status};

/// The outcome of one script over all its runs.
#[derive(Clone, Debug)]
pub struct ScriptSummary {
    pub name: String,
    pub roles: Vec<Role>,
    pub status: Status,
    /// The first record with the worst status.
    pub worst: Option<Record>,
    /// Every unregistered routine it hit, anywhere.
    pub unregistered: BTreeSet<String>,
    pub runs: usize,
    pub micros: u64,
}

/// One summary per script, in name order.
pub fn summaries(audit: &Audit) -> Vec<ScriptSummary> {
    let mut by_script: BTreeMap<&str, Vec<&Record>> = BTreeMap::new();
    for r in &audit.records {
        by_script.entry(r.script.as_str()).or_default().push(r);
    }
    audit
        .scripts
        .iter()
        .map(|name| {
            let records = by_script.get(name.as_str()).cloned().unwrap_or_default();
            let mut status = records
                .iter()
                .map(|r| r.status)
                .min()
                .unwrap_or(Status::NotReached);
            if matches!(status, Status::Ok | Status::Warning) && !records.iter().any(|r| r.executed)
            {
                status = Status::NotReached;
            }
            let worst = records
                .iter()
                .find(|r| r.status == status)
                .cloned()
                .cloned();
            let mut unregistered = BTreeSet::new();
            for r in &records {
                unregistered.extend(r.unregistered.keys().cloned());
            }
            ScriptSummary {
                name: name.clone(),
                roles: audit.roles.get(name).cloned().unwrap_or_default(),
                status,
                worst,
                unregistered,
                runs: records.len(),
                micros: records.iter().map(|r| r.micros).sum(),
            }
        })
        .collect()
}

/// Counts of scripts by status.
pub fn tally(summaries: &[ScriptSummary]) -> BTreeMap<Status, usize> {
    let mut t = BTreeMap::new();
    for s in summaries {
        *t.entry(s.status).or_default() += 1;
    }
    t
}

/// The share of scripts that ran clean (status Ok or Warning).
pub fn ok_rate(summaries: &[ScriptSummary]) -> (usize, usize) {
    let ok = summaries
        .iter()
        .filter(|s| matches!(s.status, Status::Ok | Status::Warning))
        .count();
    (ok, summaries.len())
}

/// How many of the scripts that do not run clean are explained (see [`EXPLAINED`]): the original cannot run them either.
pub fn explained_count(summaries: &[ScriptSummary]) -> usize {
    summaries
        .iter()
        .filter(|s| !matches!(s.status, Status::Ok | Status::Warning))
        .filter(|s| explanation(&s.name).is_some())
        .count()
}

/// Why a script that does not run clean is expected not to: scripts compiled against an older
/// routine table than the shipped executable's, and one with an opcode this VM (and the C++ one)
/// does not know.
const EXPLAINED: &[(&str, &str)] = &[
    (
        "addenemytoparty",
        "stale test script: calls routine 396, which the routine table names InvalidFunction396 with no arguments",
    ),
    (
        "removeenemyfromparty",
        "stale test script: routine 397 (InvalidFunction397) has no arguments in the table",
    ),
    (
        "addtwoplustwo",
        "stale unit test: routine 10 (InvalidFunction10, a print) has no arguments in the table",
    ),
    (
        "mgb_test1",
        "stale unit test: routine 10 (InvalidFunction10, a print) has no arguments in the table",
    ),
    (
        "auto_addition",
        "stale unit test compiled when routine 23 took one string (now SetFacingPosition with two arguments)",
    ),
    (
        "intfloatconversions",
        "stale unit test compiled when routine 23 took one string (now SetFacingPosition with two arguments)",
    ),
    (
        "combat_iteration",
        "stale unit test: routine 19 is called with a tag and returns an object (a lookup by tag in the old table), where the table now has Effect(int); routine 10 is a print",
    ),
    (
        "addremovenpcfromparty",
        "stale unit test: routine 19 is called with a tag and returns an object (a lookup by tag in the old table), where the table now has Effect(int)",
    ),
    (
        "combateveryoneimmortal",
        "the only STORESTATE in the install, followed by opcode 0x2E that no NCS decoder knows (an old compiler's output)",
    ),
];

fn explanation(script: &str) -> Option<&'static str> {
    EXPLAINED
        .iter()
        .find(|(name, _)| *name == script)
        .map(|(_, why)| *why)
}

/// Collapse numbers and quoted names so equal errors group.
fn normalise(detail: &str) -> String {
    let mut out = String::new();
    let mut digits = false;
    for c in detail.chars() {
        if c.is_ascii_digit() {
            if !digits {
                out.push('N');
            }
            digits = true;
        } else {
            digits = false;
            out.push(c);
        }
    }
    out.chars().take(100).collect()
}

fn cell(s: &str) -> String {
    s.replace('|', "/").replace('\n', " ")
}

/// Render the report.
pub fn render(audit: &Audit, flows: &[Flow], title_note: &str) -> String {
    let sums = summaries(audit);
    let (ok, total) = ok_rate(&sums);
    let tally = tally(&sums);
    let mut o = String::new();
    let _ = writeln!(o, "# Script execution audit\n");
    let _ = writeln!(
        o,
        "Generated by `tools script-audit` ({title_note}). Every compiled script of the install is run under the VM \
         in the contexts the engine runs it in; this file is the report. Regenerate with `cargo run --release -p tools -- \
         script-audit --out AUDIT.md` (needs `DAO_PATH`).\n"
    );
    let _ = writeln!(
        o,
        "**{ok} of {total} scripts run clean ({:.1}%)** over {} runs in {:.0} s.\n",
        100.0 * ok as f64 / total.max(1) as f64,
        audit.records.len(),
        audit.seconds
    );
    let explained = explained_count(&sums);
    if explained > 0 {
        let _ = writeln!(
            o,
            "{explained} of the {} that do not run clean cannot run in the original either, as far as it is read (stale test scripts: the executable \
             registers no routine 10 and has a different 19 and 23; one script with an old compiler's opcode 0x2E that no \
             decoder knows); {} are unexplained.\n",
            total - ok,
            total - ok - explained
        );
    }
    let _ = writeln!(o, "| Status | Scripts |\n|---|---:|");
    for (status, n) in &tally {
        let _ = writeln!(o, "| {} | {n} |", status.label());
    }
    let _ = writeln!(o);

    // By role.
    let _ = writeln!(o, "## By role\n");
    let _ = writeln!(
        o,
        "A script counts under every role it has. Clean means ok or ok with warnings.\n"
    );
    let _ = writeln!(o, "| Role | Scripts | Clean | Unregistered | VM error | Step limit | Other |\n|---|---:|---:|---:|---:|---:|---:|");
    let mut roles: BTreeMap<Role, Vec<&ScriptSummary>> = BTreeMap::new();
    for s in &sums {
        for &r in &s.roles {
            roles.entry(r).or_default().push(s);
        }
    }
    for (role, list) in &roles {
        let count = |f: &dyn Fn(Status) -> bool| list.iter().filter(|s| f(s.status)).count();
        let clean = count(&|s| matches!(s, Status::Ok | Status::Warning));
        let unreg = count(&|s| s == Status::Unregistered);
        let vm = count(&|s| s == Status::VmError);
        let lp = count(&|s| s == Status::Loop);
        let other = list.len() - clean - unreg - vm - lp;
        let _ = writeln!(
            o,
            "| {} | {} | {clean} | {unreg} | {vm} | {lp} | {other} |",
            role.label(),
            list.len()
        );
    }
    let _ = writeln!(o);

    // Unregistered routines.
    let mut routines: BTreeMap<&str, (usize, u64)> = BTreeMap::new();
    for s in &sums {
        for name in &s.unregistered {
            routines.entry(name.as_str()).or_default().0 += 1;
        }
    }
    for r in &audit.records {
        for (name, n) in &r.unregistered {
            routines.entry(name.as_str()).or_default().1 += n;
        }
    }
    if !routines.is_empty() {
        let mut ranked: Vec<_> = routines.into_iter().collect();
        ranked.sort_by(|a, b| {
            b.1 .0
                .cmp(&a.1 .0)
                .then(b.1 .1.cmp(&a.1 .1))
                .then(a.0.cmp(b.0))
        });
        let _ = writeln!(o, "## Unregistered routines hit\n");
        let _ = writeln!(
            o,
            "Scripts that called the routine in any run, and the calls made. A call returns the zero value of the routine's type.\n"
        );
        let _ = writeln!(o, "| Routine | Scripts | Calls |\n|---|---:|---:|");
        for (name, (scripts, calls)) in ranked.iter().take(80) {
            let _ = writeln!(o, "| `{name}` | {scripts} | {calls} |");
        }
        if ranked.len() > 80 {
            let _ = writeln!(o, "\n({} more routines not shown)", ranked.len() - 80);
        }
        let _ = writeln!(o);
    }

    // Errors by kind.
    let mut errors: BTreeMap<(Status, String), Vec<&ScriptSummary>> = BTreeMap::new();
    for s in &sums {
        if matches!(
            s.status,
            Status::Panic | Status::Load | Status::VmError | Status::Loop
        ) {
            if let Some(w) = &s.worst {
                errors
                    .entry((s.status, normalise(&w.detail)))
                    .or_default()
                    .push(s);
            }
        }
    }
    if !errors.is_empty() {
        let mut ranked: Vec<_> = errors.into_iter().collect();
        ranked.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
        let _ = writeln!(o, "## Errors by kind\n");
        let _ = writeln!(
            o,
            "| Kind | Error | Scripts | Examples |\n|---|---|---:|---|"
        );
        for ((status, text), list) in ranked.iter().take(60) {
            let examples: Vec<&str> = list.iter().take(3).map(|s| s.name.as_str()).collect();
            let _ = writeln!(
                o,
                "| {} | {} | {} | {} |",
                status.label(),
                cell(text),
                list.len(),
                examples.join(", ")
            );
        }
        let _ = writeln!(o);
    }

    // Per script: the ones that are not clean.
    let _ = writeln!(o, "## Scripts that did not run clean\n");
    let _ = writeln!(
        o,
        "`pc` is the byte offset of the instruction the VM stopped at (`tools ncs-dis`). `ev` is the event type of the failing run.\n"
    );
    let _ = writeln!(
        o,
        "| Script | Role | Status | Context | ev | pc | Detail |\n|---|---|---|---|---:|---|---|"
    );
    for s in &sums {
        if matches!(s.status, Status::Ok | Status::Warning) {
            continue;
        }
        let roles: Vec<&str> = s.roles.iter().map(|r| r.label()).collect();
        match &s.worst {
            Some(w) => {
                let detail = if w.detail.is_empty() {
                    s.unregistered
                        .iter()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                } else {
                    w.detail.clone()
                };
                let detail = match explanation(&s.name) {
                    Some(why) => format!("{detail} (explained: {why})"),
                    None => detail,
                };
                let _ = writeln!(
                    o,
                    "| `{}` | {} | {} | {} | {} | {} | {} |",
                    s.name,
                    roles.join("/"),
                    s.status.label(),
                    cell(&w.context),
                    w.event,
                    w.pc.map(|p| format!("0x{p:X}")).unwrap_or_default(),
                    cell(&detail.chars().take(400).collect::<String>())
                );
            }
            None => {
                let _ = writeln!(
                    o,
                    "| `{}` | {} | {} | | | | no context ran it |",
                    s.name,
                    roles.join("/"),
                    s.status.label()
                );
            }
        }
    }
    let _ = writeln!(o);

    // Warnings.
    let mut warned: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for r in &audit.records {
        for w in &r.warning_texts {
            warned.entry(normalise(w)).or_default().insert(&r.script);
        }
    }
    if !warned.is_empty() {
        let _ = writeln!(o, "## VM warnings\n");
        let _ = writeln!(o, "| Warning | Scripts | Examples |\n|---|---:|---|");
        for (w, scripts) in &warned {
            let ex: Vec<&str> = scripts.iter().take(3).copied().collect();
            let _ = writeln!(o, "| {} | {} | {} |", cell(w), scripts.len(), ex.join(", "));
        }
        let _ = writeln!(o);
    }

    // Slowest.
    let mut slow: Vec<&ScriptSummary> = sums.iter().collect();
    slow.sort_by_key(|a| std::cmp::Reverse(a.micros));
    let _ = writeln!(o, "## Slowest scripts\n");
    let _ = writeln!(o, "| Script | Runs | Time (ms) |\n|---|---:|---:|");
    for s in slow.iter().take(10) {
        let _ = writeln!(o, "| `{}` | {} | {} |", s.name, s.runs, s.micros / 1000);
    }
    let _ = writeln!(o);

    // Clean scripts, compact.
    let _ = writeln!(o, "## Scripts that ran clean\n");
    let _ = writeln!(o, "Listed under their first role.\n");
    let mut clean: BTreeMap<Role, Vec<&str>> = BTreeMap::new();
    for s in &sums {
        if matches!(s.status, Status::Ok | Status::Warning) {
            clean
                .entry(s.roles.first().copied().unwrap_or(Role::Other))
                .or_default()
                .push(&s.name);
        }
    }
    for (role, names) in &clean {
        let _ = writeln!(
            o,
            "**{}** ({}): {}\n",
            role.label(),
            names.len(),
            names.join(" ")
        );
    }

    // What the index saw.
    let _ = writeln!(o, "## Install\n");
    let counts: Vec<String> = audit
        .index_counts
        .iter()
        .map(|(k, v)| format!("{v} {k}"))
        .collect();
    let _ = writeln!(o, "Read for references: {}.", counts.join(", "));
    if !audit.index_failures.is_empty() {
        let _ = writeln!(
            o,
            "\nResources that did not read ({}):",
            audit.index_failures.len()
        );
        for (name, why) in audit.index_failures.iter().take(20) {
            let _ = writeln!(o, "- `{name}`: {}", cell(why));
        }
    }
    let _ = writeln!(o);

    if !flows.is_empty() {
        let _ = writeln!(o, "## Module flow\n");
        for f in flows {
            o.push_str(&f.render());
        }
    }
    o
}
