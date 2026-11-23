//! Baseline script execution audit: run every compiled script of an install under the VM, in the
//! contexts the engine runs it in, and record what breaks.
//!
//! [`scan`] reads the install (who names each script, what each script's bytecode does). [`plan`]
//! turns that into runs: a role per script, and for each role a representative context (module,
//! area, creature, placeable, trigger, item, conversation line, plot, ability, ...) with the
//! events the script handles. [`run`] executes the plans against fresh worlds and returns one
//! [`Record`] per run. [`report`] renders the records as Markdown. The `tools script-audit`
//! command drives all of it; see `src-rs/AUDIT.md` for a result.

pub mod flow;
pub mod plan;
pub mod report;
pub mod run;
pub mod scan;

use std::collections::BTreeMap;

pub use plan::Role;

/// The result of one run, worst first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Status {
    /// The host panicked.
    Panic,
    /// The file does not decode (bad opcode, truncated, unreadable).
    Load,
    /// The VM stopped with an error.
    VmError,
    /// The instruction limit was reached.
    Loop,
    /// The script completed but called a routine that is not registered.
    Unregistered,
    /// The script was never reached in any context we built.
    NotReached,
    /// The script completed and the VM worked around a fault (an array read past the end, ...).
    Warning,
    /// The script completed.
    Ok,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Panic => "panic",
            Status::Load => "load error",
            Status::VmError => "vm error",
            Status::Loop => "step limit",
            Status::Unregistered => "unregistered",
            Status::NotReached => "not reached",
            Status::Warning => "ok, warnings",
            Status::Ok => "ok",
        }
    }
}

/// One execution of a script.
#[derive(Clone, Debug)]
pub struct Record {
    pub script: String,
    pub role: Role,
    /// The context, e.g. `utc bdn100cr_guard` or `dlg arl100_x line 12`.
    pub context: String,
    /// The event type the script was run with, -1 for none.
    pub event: i32,
    pub status: Status,
    /// The first error or panic text, without the script name.
    pub detail: String,
    /// The byte offset the VM stopped at.
    pub pc: Option<usize>,
    /// Unregistered routines hit, with call counts.
    pub unregistered: BTreeMap<String, u64>,
    pub warnings: u64,
    /// Warning texts (the first few).
    pub warning_texts: Vec<String>,
    pub micros: u64,
    /// Whether the script under test completed at least once in this run.
    pub executed: bool,
}

/// Knobs of an audit.
#[derive(Clone, Debug)]
pub struct Options {
    /// Instructions one script may execute.
    pub step_limit: u64,
    /// Only these scripts (lowercase names), or all.
    pub only: Option<Vec<String>>,
    /// Worker threads.
    pub jobs: usize,
    /// Most events one script is run with per context.
    pub max_events: usize,
    /// Most representative contexts per role.
    pub max_contexts: usize,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            step_limit: 3_000_000,
            only: None,
            jobs: 4,
            max_events: 24,
            max_contexts: 3,
        }
    }
}

/// The audit of an install.
#[derive(Default)]
pub struct Audit {
    pub records: Vec<Record>,
    /// Scripts that no context could be built for, with the roles tried.
    pub scripts: Vec<String>,
    pub roles: BTreeMap<String, Vec<Role>>,
    pub index_counts: BTreeMap<&'static str, usize>,
    pub index_failures: Vec<(String, String)>,
    pub seconds: f64,
}

impl Audit {
    /// The worst status of `script`, over its records.
    pub fn status_of(&self, script: &str) -> Status {
        self.records
            .iter()
            .filter(|r| r.script == script)
            .map(|r| r.status)
            .min()
            .unwrap_or(Status::NotReached)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use aurora::dao::index_dao_with_names;

    use super::plan::{by_name, events_for, roles_of, spread, Role};
    use super::scan::{Analysis, Ref};
    use super::*;
    use crate::campaigns::Campaigns;

    #[test]
    fn names_imply_roles() {
        assert_eq!(by_name("creature_core"), Some(Role::Creature));
        assert_eq!(by_name("arl100ar_redcliffe_village"), Some(Role::Area));
        assert_eq!(by_name("bdn100cr_trian"), Some(Role::Creature));
        assert_eq!(by_name("arl100ip_chantry_board"), Some(Role::Placeable));
        assert_eq!(by_name("denpt_talked_to"), Some(Role::Plot));
        assert_eq!(by_name("zz_goto"), Some(Role::Debug));
        assert_eq!(by_name("spell_singletarget"), Some(Role::Ability));
        assert_eq!(by_name("addxp"), None);
    }

    #[test]
    fn references_beat_names_and_helpers_are_found() {
        let refs = vec![Ref::DlgCond {
            dlg: "d".into(),
            line: 3,
            param: 0,
        }];
        assert_eq!(roles_of("whatever", &refs), vec![Role::ConvCondition]);
        let called = vec![Ref::Script { caller: "x".into() }];
        assert_eq!(roles_of("addxp", &called), vec![Role::Helper]);
        assert_eq!(roles_of("addxp", &[]), vec![Role::Other]);
    }

    #[test]
    fn a_script_that_ignores_the_event_type_runs_once() {
        let quiet = Analysis::default();
        assert_eq!(events_for(Role::Creature, &quiet, 24).len(), 1);
        let switching = Analysis {
            uses_event_type: true,
            compared: vec![3, 4, 1010, 77, 99999],
            ..Default::default()
        };
        let events = events_for(Role::Creature, &switching, 24);
        assert!(events.contains(&1010) && events.contains(&4));
        // 77 is a placeable event, which also reaches creatures; 99999 is no event type at all.
        assert!(events.contains(&77) && !events.contains(&99999));
    }

    #[test]
    fn spread_keeps_the_ends() {
        let items: Vec<i32> = (0..10).collect();
        assert_eq!(spread(&items, 3), vec![0, 4, 9]);
        assert_eq!(spread(&items, 20), items);
    }

    /// Real data: the rules scripts, a creature, a placeable and an ability script, which between
    /// them reach the VM, the host and the event plumbing, all run clean. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn core_scripts_run_clean() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let found = Campaigns::discover(&game);
        let campaign = found.campaign("Single Player").expect("campaign").clone();
        let only: Vec<String> = [
            "creature_core",
            "player_core",
            "rules_core",
            "ability_core",
            "module_core",
            "area_core",
            "placeable_core",
            "trigger_core",
            "spell_singletarget",
            "arl100ip_chantry_board",
            "setss",
        ]
        .map(String::from)
        .to_vec();
        let options = Options {
            only: Some(only.clone()),
            jobs: 2,
            ..Options::default()
        };
        let sh = run::shared(Arc::new(rm), names, campaign, options).expect("shared");
        let audit = run::audit(Arc::new(sh));
        for script in &only {
            let status = audit.status_of(script);
            assert!(
                matches!(status, Status::Ok | Status::Warning),
                "{script}: {status:?} {:?}",
                audit
                    .records
                    .iter()
                    .filter(|r| &r.script == script && r.status != Status::Ok)
                    .take(2)
                    .collect::<Vec<_>>()
            );
        }
    }
}
