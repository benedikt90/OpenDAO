//! `script-audit`: run every compiled script of an install under the VM and write the report.
//!
//! The work is in `dragonage::audit`; this is the command line around it.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use aurora::dao::{index_addin_with_names, index_dao_with_names};
use aurora::resman::ResMan;
use dragonage::audit::flow::{self, Flow};
use dragonage::audit::report::{self, summaries};
use dragonage::audit::run::{audit, shared};
use dragonage::audit::{Options, Status};
use dragonage::campaigns::Campaigns;

const USAGE: &str = "usage: tools script-audit [--out <file>] [--only a,b,c] [--jobs <n>] [--steps <n>]
         [--campaign <uid>] [--flow <areas>] [--sweep] [--ticks <n>] [--no-scripts] [--no-addins] [game_dir]
  runs every script (or --only the named ones) in its contexts and writes the Markdown report;
  --flow N also enters the first N areas of each campaign in one world, --sweep enters every
  area in a world of its own, --no-scripts skips the per-script runs (game_dir defaults to $DAO_PATH)";

struct Args {
    out: Option<PathBuf>,
    only: Option<Vec<String>>,
    jobs: usize,
    steps: u64,
    campaign: Option<String>,
    flow: usize,
    sweep: bool,
    ticks: usize,
    scripts: bool,
    addins: bool,
    dir: Option<PathBuf>,
}

fn parse(args: &[String]) -> Result<Args> {
    let mut a = Args {
        out: None,
        only: None,
        jobs: std::thread::available_parallelism().map_or(4, |n| n.get().min(8)),
        steps: Options::default().step_limit,
        campaign: None,
        flow: 0,
        sweep: false,
        ticks: 30,
        scripts: true,
        addins: true,
        dir: None,
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |what: &str| -> Result<String> {
            it.next()
                .cloned()
                .ok_or_else(|| anyhow!("{arg} needs {what}\n{USAGE}"))
        };
        match arg.as_str() {
            "--out" => a.out = Some(PathBuf::from(value("a file")?)),
            "--only" => {
                a.only = Some(
                    value("names")?
                        .split(',')
                        .map(|s| s.trim().to_ascii_lowercase())
                        .collect(),
                )
            }
            "--jobs" => a.jobs = value("a number")?.parse()?,
            "--steps" => a.steps = value("a number")?.parse()?,
            "--campaign" => a.campaign = Some(value("a campaign uid")?),
            "--flow" => a.flow = value("a number")?.parse()?,
            "--ticks" => a.ticks = value("a number")?.parse()?,
            "--sweep" => a.sweep = true,
            "--no-scripts" => a.scripts = false,
            "--no-addins" => a.addins = false,
            other if other.starts_with("--") => bail!("unknown option {other}\n{USAGE}"),
            dir => a.dir = Some(PathBuf::from(dir)),
        }
    }
    Ok(a)
}

/// The install with an add-in's resources on top: the packages its campaign lists, then the
/// add-in's own `core` and `module` folders.
pub(crate) fn index_with_addin(
    game_dir: &std::path::Path,
    addin: &str,
    packages: &[String],
) -> Result<(ResMan, Vec<(String, u16)>)> {
    let (mut rm, mut names) = index_dao_with_names(game_dir)?;
    for (index, package) in packages.iter().enumerate() {
        names.extend(aurora::dao::index_campaign_dir(
            &mut rm,
            &game_dir.join("packages").join(package),
            1000 + index as u32 * 500,
        )?);
    }
    names.extend(index_addin_with_names(
        &mut rm,
        &game_dir.join("Addins").join(addin),
    )?);
    names.sort_unstable();
    names.dedup();
    Ok((rm, names))
}

pub fn cli(args: &[String]) -> Result<()> {
    let a = parse(args)?;
    let game_dir = a
        .dir
        .clone()
        .or_else(|| std::env::var_os("DAO_PATH").map(PathBuf::from))
        .ok_or_else(|| anyhow!("no game directory given and DAO_PATH is not set"))?;
    // A host panic is a finding, reported per script; the default hook would print each one.
    std::panic::set_hook(Box::new(|_| {}));

    let found = Campaigns::discover(&game_dir);
    let base = found
        .campaign("Single Player")
        .context("no Single Player campaign")?
        .clone();
    let (rm, names) = index_dao_with_names(&game_dir)?;
    let rm = Arc::new(rm);
    let options = Options {
        step_limit: a.steps,
        only: a.only.clone(),
        jobs: a.jobs,
        ..Options::default()
    };

    let mut note = String::from("Single Player");
    let mut audit_result = dragonage::audit::Audit::default();
    if a.scripts {
        eprintln!("indexing the install ...");
        let sh = Arc::new(
            shared(rm.clone(), names.clone(), base.clone(), options).map_err(|e| anyhow!(e))?,
        );
        eprintln!(
            "{} scripts, running on {} threads ...",
            sh.index.scripts.len(),
            a.jobs
        );
        audit_result = audit(sh);
        let sums = summaries(&audit_result);
        let (ok, total) = report::ok_rate(&sums);
        eprintln!(
            "{ok} of {total} scripts clean ({:.1}%) in {:.0} s",
            100.0 * ok as f64 / total.max(1) as f64,
            audit_result.seconds
        );
        for (status, n) in report::tally(&sums) {
            eprintln!("  {:>14}  {n}", status.label());
        }
        if a.only.is_some() {
            for s in &sums {
                if s.status != Status::Ok {
                    eprintln!(
                        "{} [{}]: {}",
                        s.name,
                        s.status.label(),
                        s.worst
                            .as_ref()
                            .map(|w| format!(
                                "{} ev {} pc {:?} {} {:?}",
                                w.context, w.event, w.pc, w.detail, w.unregistered
                            ))
                            .unwrap_or_default()
                    );
                }
            }
        }
    }

    if a.addins && (a.scripts || a.only.is_some()) {
        // Scripts an add-in brings: audit them in a world of that add-in's campaign.
        let base_scripts: std::collections::HashSet<String> =
            audit_result.scripts.iter().cloned().collect();
        let ncs = aurora::filetype::from_extension("ncs").context("ncs type")?;
        let mut campaigns: Vec<dragonage::campaign::Campaign> = found.playable.clone();
        campaigns.extend(found.addins.iter().cloned());
        for c in campaigns {
            if c.uid == base.uid || c.addin_base.is_empty() || c.entry_area.is_empty() {
                continue;
            }
            let (r, n) = index_with_addin(&game_dir, &c.addin_base, &c.packages)?;
            let new: Vec<String> = n
                .iter()
                .filter(|(name, t)| *t == ncs && !base_scripts.contains(&name.to_ascii_lowercase()))
                .map(|(name, _)| name.to_ascii_lowercase())
                .filter(|name| a.only.as_ref().is_none_or(|only| only.contains(name)))
                .collect();
            if new.is_empty() {
                continue;
            }
            eprintln!("{}: {} scripts of its own ...", c.uid, new.len());
            let options = Options {
                step_limit: a.steps,
                only: Some(new),
                jobs: a.jobs,
                ..Options::default()
            };
            let sh = match shared(Arc::new(r), n, c.clone(), options) {
                Ok(sh) => Arc::new(sh),
                Err(e) => {
                    eprintln!("{}: {e}", c.uid);
                    continue;
                }
            };
            let extra = audit(sh);
            let sums = summaries(&extra);
            let (ok, total) = report::ok_rate(&sums);
            eprintln!("{}: {ok} of {total} clean", c.uid);
            audit_result.records.extend(extra.records);
            audit_result.scripts.extend(extra.scripts);
            audit_result.roles.extend(extra.roles);
            audit_result.seconds += extra.seconds;
            let _ = write!(note, ", {} scripts", c.uid);
        }
    }

    let mut flows: Vec<Flow> = Vec::new();
    if a.flow > 0 || a.sweep {
        let mut campaigns: Vec<dragonage::campaign::Campaign> = found.playable.clone();
        campaigns.extend(found.addins.iter().cloned());
        for c in campaigns {
            if a.campaign
                .as_deref()
                .is_some_and(|u| !c.uid.eq_ignore_ascii_case(u))
            {
                continue;
            }
            // An add-in that extends a campaign has no entry area of its own: it adds areas and
            // resources to the original campaign. Run it as that campaign with its files indexed.
            let (crm, cnames, run_as) = if c.is_addin() {
                let Some(parent) = found.campaign(&c.extends_uid) else {
                    continue;
                };
                let (r, n) = index_with_addin(&game_dir, &c.addin_base, &c.packages)?;
                let mut merged = parent.clone();
                merged.tree = c.tree.clone().or(merged.tree);
                (Arc::new(r), n, merged)
            } else if c.uid == base.uid {
                (rm.clone(), names.clone(), c.clone())
            } else {
                let (r, n) = if c.addin_base.is_empty() {
                    index_dao_with_names(&game_dir)?
                } else {
                    index_with_addin(&game_dir, &c.addin_base, &c.packages)?
                };
                (Arc::new(r), n, c.clone())
            };
            if run_as.areas().is_empty() {
                continue;
            }
            if a.flow > 0 || a.sweep {
                let _ = write!(note, "; flow {}", c.uid);
            }
            if a.flow > 0 {
                eprintln!("flow {} first {} areas ...", c.uid, a.flow);
                let f = flow::sequential(&crm, &cnames, &run_as, a.flow, a.ticks, a.steps);
                eprintln!("{}", f.render());
                flows.push(f);
            }
            if a.sweep {
                eprintln!("sweep {} ...", c.uid);
                let f = flow::sweep(&crm, &cnames, &run_as, a.ticks, a.steps, a.jobs);
                eprintln!("{}", f.render());
                flows.push(f);
            }
        }
    }

    if let Some(out) = &a.out {
        let text = report::render(&audit_result, &flows, &note);
        std::fs::write(out, text).with_context(|| format!("writing {}", out.display()))?;
        eprintln!("wrote {}", out.display());
    }
    Ok(())
}
