//! `ncs-census`: count the ACTION routines that every compiled script in an install calls.
//!
//! Each NCS resource is decoded instruction by instruction. An ACTION call site adds one to its
//! routine's call count, and the routine's script count goes up once per script that uses it.
//! The output is a Markdown table of the most-called routines.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use aurora::dao::index_dao_with_names;
use aurora::filetype;
use dragonage::script::host::DaHost;
use dragonage::script::tables::dao_function;
use dragonage::world::World;
use nwscript::{decode, Ncs, Operands, ENTRY_OFFSET};

/// Rows of the table written by default.
const DEFAULT_TOP: usize = 150;

/// The verification notes, read from the source tree at run time.
const NOTES_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../NOTES.md");

const USAGE: &str = "usage: tools ncs-census [--out <file>] [--top <n>] [--only a,b,c] [game_dir]
  (game_dir defaults to $DAO_PATH; --top defaults to 150; --only counts just the named scripts)";

/// Call counts of one routine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Count {
    /// Static ACTION call sites, summed over every script.
    pub sites: u64,
    /// Scripts that contain at least one call site.
    pub scripts: u64,
}

/// The result over a set of scripts.
#[derive(Debug, Default)]
pub struct Census {
    /// Scripts decoded without error.
    pub decoded: usize,
    /// Scripts that failed to decode, with the error text.
    pub failed: Vec<(String, String)>,
    /// Counts by ACTION routine id, in id order.
    pub routines: BTreeMap<u16, Count>,
}

/// The ACTION call sites in one NCS file, as routine id to count.
pub fn count_script(bytes: &[u8]) -> Result<HashMap<u16, u64>, nwscript::Error> {
    let ncs = Ncs::parse(bytes)?;
    let code = ncs.code();
    let mut calls = HashMap::new();
    let mut pc = ENTRY_OFFSET;
    while pc < code.len() {
        let ins = decode(code, pc)?;
        if let Operands::Action { routine, .. } = ins.operands {
            *calls.entry(routine).or_insert(0) += 1;
        }
        pc += ins.len;
    }
    Ok(calls)
}

impl Census {
    /// Add one script's call sites to the totals.
    pub fn add_script(&mut self, name: &str, bytes: &[u8]) {
        match count_script(bytes) {
            Ok(calls) => {
                self.decoded += 1;
                for (id, n) in calls {
                    let count = self.routines.entry(id).or_default();
                    count.sites += n;
                    count.scripts += 1;
                }
            }
            Err(e) => self.failed.push((name.to_owned(), e.to_string())),
        }
    }

    /// Total ACTION call sites over all scripts.
    pub fn total_sites(&self) -> u64 {
        self.routines.values().map(|c| c.sites).sum()
    }
}

/// Decode every NCS resource of the install at `game_dir`.
/// The scripts whose bytes contain `text` (`--contains`): a string constant of the script, as its
/// raw NCS bytes, so a script that names an area or a tag is found without decoding it.
fn scripts_containing(game_dir: &Path, text: &str) -> Result<Vec<String>> {
    let (rm, names) = index_dao_with_names(game_dir)?;
    let ncs = filetype::from_extension("ncs").context("ncs file type unknown")?;
    let needle = text.as_bytes();
    let mut found = Vec::new();
    for (name, type_id) in &names {
        if *type_id != ncs {
            continue;
        }
        if let Ok(bytes) = rm.get(name, ncs) {
            if bytes.windows(needle.len()).any(|w| w == needle) {
                found.push(name.clone());
            }
        }
    }
    found.sort();
    found.dedup();
    Ok(found)
}

/// The scripts that call routine `id`, with the number of call sites in each (`--callers`).
fn script_callers(game_dir: &Path, id: u16) -> Result<Vec<(String, u64)>> {
    let (rm, names) = index_dao_with_names(game_dir)?;
    let ncs = filetype::from_extension("ncs").context("ncs file type unknown")?;
    let mut found = Vec::new();
    for (name, type_id) in &names {
        if *type_id != ncs {
            continue;
        }
        if let Ok(bytes) = rm.get(name, ncs) {
            if let Ok(calls) = count_script(&bytes) {
                if let Some(&n) = calls.get(&id) {
                    found.push((name.clone(), n));
                }
            }
        }
    }
    found.sort();
    Ok(found)
}

fn scan_install(
    game_dir: &Path,
    only: Option<&HashSet<String>>,
) -> Result<(Census, HashSet<&'static str>)> {
    let (rm, names) = index_dao_with_names(game_dir)?;
    let ncs = filetype::from_extension("ncs").context("ncs file type unknown")?;
    let rm = Arc::new(rm);

    let mut census = Census::default();
    for (name, type_id) in &names {
        if *type_id != ncs || only.is_some_and(|set| !set.contains(&name.to_ascii_lowercase())) {
            continue;
        }
        match rm.get(name, ncs) {
            Ok(bytes) => census.add_script(name, &bytes),
            Err(e) => census.failed.push((name.clone(), format!("read: {e}"))),
        }
    }

    // The routines that have no DaHost registration, by name. Taken from a host over an empty world.
    let mut world = World::new(rm);
    let unregistered: HashSet<&'static str> =
        DaHost::dao(&mut world).unregistered().into_iter().collect();
    Ok((census, unregistered))
}

/// How NOTES.md describes a routine: `verified`, `unverified`, `mixed`, `noted` (named without a
/// status) or `-` (not mentioned).
///
/// Heuristic over the notes text. A mention counts as verified when it sits in a section whose
/// title says so and the mention itself does not say unverified. A mention in an "unverified"
/// section, or one that says unverified, not verified or not checked, counts as unverified.
pub fn notes_status(name: &str, notes: &str) -> &'static str {
    let (mut verified, mut unverified, mut noted) = (false, false, false);
    for section in notes.split("\n## ") {
        let (title, body) = section.split_once('\n').unwrap_or((section, ""));
        let title = title.to_lowercase();
        let section_unverified = title.contains("unverified");
        let section_verified = title.contains("verified") && !section_unverified;
        for paragraph in body.split("\n\n") {
            for item in paragraph.split("\n- ") {
                if !contains_word(item, name) {
                    continue;
                }
                let lower = item.to_lowercase();
                if lower.contains("unverified")
                    || lower.contains("not verified")
                    || lower.contains("not checked")
                    || section_unverified
                {
                    unverified = true;
                } else if section_verified {
                    verified = true;
                } else {
                    noted = true;
                }
            }
        }
    }
    match (verified, unverified, noted) {
        (true, true, _) => "mixed",
        (true, false, _) => "verified",
        (false, true, _) => "unverified",
        (false, false, true) => "noted",
        (false, false, false) => "-",
    }
}

/// True when `word` occurs in `text` as a whole identifier.
fn contains_word(text: &str, word: &str) -> bool {
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(word).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + word.len()..].chars().next();
        !before.is_some_and(is_ident) && !after.is_some_and(is_ident)
    })
}

/// One row of the table.
struct Row {
    id: u16,
    name: &'static str,
    count: Count,
    registered: bool,
    notes: &'static str,
}

/// The Markdown report: a summary, then the `top` most-called routines.
fn render(
    census: &Census,
    unregistered: &HashSet<&'static str>,
    notes: &str,
    top: usize,
) -> String {
    let mut rows: Vec<Row> = census
        .routines
        .iter()
        .map(|(&id, &count)| {
            let name = dao_function(id).map_or("?", |f| f.name);
            let registered = dao_function(id).is_some() && !unregistered.contains(name);
            Row {
                id,
                name,
                count,
                registered,
                notes: notes_status(name, notes),
            }
        })
        .collect();
    rows.sort_by(|a, b| b.count.sites.cmp(&a.count.sites).then(a.id.cmp(&b.id)));

    let registered_used = rows.iter().filter(|r| r.registered).count();
    let mut out = String::new();
    let _ = writeln!(out, "# NCS ACTION call census");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "Generated by `tools ncs-census` from the Dragon Age: Origins install. Static counts: a call site is one ACTION \
         instruction in the compiled bytecode, so a routine called in a loop in the source still counts once."
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- Scripts decoded: {}, failed: {}",
        census.decoded,
        census.failed.len()
    );
    let _ = writeln!(out, "- ACTION call sites: {}", census.total_sites());
    let _ = writeln!(
        out,
        "- Distinct routines called: {} ({} registered in DaHost, {} not)",
        rows.len(),
        registered_used,
        rows.len() - registered_used
    );
    let _ = writeln!(out, "- NOTES column: `verified` / `unverified` / `mixed` / `noted` (named, no status) / `-` (not mentioned); see `notes_status` in `tools/src/census.rs`.");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Rank | ID | Name | Call sites | Scripts | DaHost | NOTES |"
    );
    let _ = writeln!(out, "|---:|---:|---|---:|---:|:---:|---|");
    for (i, r) in rows.iter().take(top).enumerate() {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} |",
            i + 1,
            r.id,
            r.name,
            r.count.sites,
            r.count.scripts,
            if r.registered { "yes" } else { "no" },
            r.notes
        );
    }
    out
}

/// The NOTES.md text, or empty when the source tree is not there.
fn read_notes() -> String {
    fs::read_to_string(PathBuf::from(NOTES_PATH)).unwrap_or_default()
}

/// Parse the subcommand arguments, run the census and write the report.
pub fn cli(args: &[String]) -> Result<()> {
    let mut out: Option<PathBuf> = None;
    let mut top = DEFAULT_TOP;
    let mut dir: Option<PathBuf> = None;
    let mut only: Option<HashSet<String>> = None;
    let mut callers: Option<u16> = None;
    let mut contains: Option<String> = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--out" => out = Some(PathBuf::from(it.next().ok_or_else(|| anyhow!(USAGE))?)),
            "--top" => {
                top = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(|| anyhow!(USAGE))?
            }
            "--only" => {
                let list = it.next().ok_or_else(|| anyhow!(USAGE))?;
                only = Some(list.split(',').map(|n| n.to_ascii_lowercase()).collect());
            }
            "--contains" => {
                contains = Some(it.next().ok_or_else(|| anyhow!(USAGE))?.clone());
            }
            "--callers" => {
                callers = Some(
                    it.next()
                        .and_then(|v| v.parse().ok())
                        .ok_or_else(|| anyhow!(USAGE))?,
                )
            }
            flag if flag.starts_with("--") => bail!(USAGE),
            path => {
                if dir.replace(PathBuf::from(path)).is_some() {
                    bail!(USAGE);
                }
            }
        }
    }
    let game_dir = match dir {
        Some(d) => d,
        None => std::env::var_os("DAO_PATH")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("no game directory given and DAO_PATH is not set"))?,
    };

    if let Some(id) = callers {
        for (name, n) in script_callers(&game_dir, id)? {
            println!("{name}\t{n}");
        }
        return Ok(());
    }
    if let Some(text) = contains {
        for name in scripts_containing(&game_dir, &text)? {
            println!("{name}");
        }
        return Ok(());
    }
    let (census, unregistered) = scan_install(&game_dir, only.as_ref())?;
    for (name, err) in &census.failed {
        eprintln!("warning: {name}: {err}");
    }
    let report = render(&census, &unregistered, &read_notes(), top);
    match out {
        Some(path) => {
            fs::write(&path, &report).with_context(|| format!("writing {}", path.display()))?;
            eprintln!(
                "wrote {} ({} scripts, {} call sites)",
                path.display(),
                census.decoded,
                census.total_sites()
            );
        }
        None => print!("{report}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal NCS file: header, then the given instructions.
    fn ncs(code: &[u8]) -> Vec<u8> {
        let mut out = b"NCS V1.0B".to_vec();
        let size = (ENTRY_OFFSET + code.len()) as u32;
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(code);
        out
    }

    #[test]
    fn counts_action_call_sites() {
        // ACTION routine 5, argc 0, twice, then ACTION routine 9, argc 1, then RETN.
        let code = [
            0x05, 0x00, 0x00, 0x05, 0x00, // ACTION 5/0
            0x05, 0x00, 0x00, 0x05, 0x00, // ACTION 5/0
            0x05, 0x00, 0x00, 0x09, 0x01, // ACTION 9/1
            0x20, 0x00, // RETN
        ];
        let calls = count_script(&ncs(&code)).unwrap();
        assert_eq!(calls.get(&5), Some(&2));
        assert_eq!(calls.get(&9), Some(&1));
        assert_eq!(calls.len(), 2);
    }

    #[test]
    fn scripts_counted_once_each() {
        let one = ncs(&[
            0x05, 0x00, 0x00, 0x05, 0x00, 0x05, 0x00, 0x00, 0x05, 0x00, 0x20, 0x00,
        ]);
        let two = ncs(&[0x05, 0x00, 0x00, 0x05, 0x00, 0x20, 0x00]);
        let mut census = Census::default();
        census.add_script("a", &one);
        census.add_script("b", &two);
        assert_eq!(census.decoded, 2);
        assert_eq!(
            census.routines[&5],
            Count {
                sites: 3,
                scripts: 2
            }
        );
        assert_eq!(census.total_sites(), 3);
    }

    #[test]
    fn bad_script_is_reported_not_counted() {
        let mut census = Census::default();
        census.add_script("bad", b"not a script at all");
        assert_eq!(census.decoded, 0);
        assert_eq!(census.failed.len(), 1);
        assert!(census.routines.is_empty());
    }

    #[test]
    fn notes_status_follows_section_and_wording() {
        let notes = "# notes\n\
            ## Verified against DAOrigins.exe\n\
            Confirmed:\n\
            - GetTeam is a team lookup.\n\
            - SignalEvent queues an event.\n\
            \n\
            Not verified yet: HandleEvent is open.\n\
            \n\
            ## Group routines (unverified)\n\
            - GetGroupId is a cache.\n\
            ## Other\n\
            - StringRight is mentioned here.\n";
        assert_eq!(notes_status("GetTeam", notes), "verified");
        assert_eq!(notes_status("SignalEvent", notes), "verified");
        assert_eq!(notes_status("HandleEvent", notes), "unverified");
        assert_eq!(notes_status("GetGroupId", notes), "unverified");
        assert_eq!(notes_status("StringRight", notes), "noted");
        assert_eq!(notes_status("Missing", notes), "-");
        // A substring of another name is not a mention.
        assert_eq!(notes_status("GetTea", notes), "-");
    }
}
