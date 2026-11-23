//! The module-level flow of a campaign: load the module, start it, enter areas (spawning every
//! creature and placeable of each with its real scripts) and tick, counting what breaks.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use aurora::resman::ResMan;

use crate::area::load_area;
use crate::campaign::Campaign;
use crate::world::World;

/// What entering one area did.
#[derive(Clone, Debug, Default)]
pub struct AreaFlow {
    pub area: String,
    pub creatures: usize,
    pub placeables: usize,
    pub waypoints: usize,
    pub millis: u64,
    /// The area did not load or enter: why.
    pub failure: Option<String>,
    /// VM errors during the area's load and ticks, first few.
    pub errors: Vec<String>,
    pub error_count: usize,
    pub unregistered: BTreeMap<String, u64>,
    pub warnings: u64,
    /// Scripts run to completion.
    pub runs: u64,
}

/// A campaign's flow.
#[derive(Clone, Debug, Default)]
pub struct Flow {
    pub campaign: String,
    pub mode: String,
    pub ticks: usize,
    pub areas_in_campaign: usize,
    /// Errors of the module load and start (before any area).
    pub start_errors: Vec<String>,
    pub areas: Vec<AreaFlow>,
    pub seconds: f64,
}

/// Run counters across a world's stats, for differencing.
fn counters(w: &World) -> (usize, u64, u64, BTreeMap<String, u64>) {
    let s = w.stats();
    (
        s.errors.len(),
        s.warnings,
        s.scripts.values().sum(),
        s.unimplemented.clone(),
    )
}

/// Enter `node` in `world` and tick it, recording the delta.
fn enter(
    world: &mut World,
    rm: &ResMan,
    node: &crate::campaign::RimNode,
    ticks: usize,
) -> AreaFlow {
    let started = Instant::now();
    let mut flow = AreaFlow {
        area: node.area.clone(),
        ..Default::default()
    };
    let before = counters(world);
    match load_area(rm, &node.area, &node.environment) {
        Ok(area) => {
            flow.creatures = area.creatures.len();
            flow.placeables = area.placeables.len();
            flow.waypoints = area.waypoints.len();
            match world.enter_area(&area) {
                Ok(_) => {
                    for _ in 0..ticks {
                        world.tick(0.1);
                    }
                }
                Err(e) => flow.failure = Some(format!("enter: {e}")),
            }
        }
        Err(e) => flow.failure = Some(format!("load: {e}")),
    }
    let after = counters(world);
    let stats = world.stats();
    flow.error_count = after.0 - before.0.min(after.0);
    flow.errors = stats.errors[before.0.min(stats.errors.len())..]
        .iter()
        .take(5)
        .cloned()
        .collect();
    flow.warnings = after.1.saturating_sub(before.1);
    flow.runs = after.2.saturating_sub(before.2);
    for (name, n) in &after.3 {
        let b = before.3.get(name).copied().unwrap_or(0);
        if *n > b {
            flow.unregistered.insert(name.clone(), n - b);
        }
    }
    flow.millis = started.elapsed().as_millis() as u64;
    flow
}

fn module_world(
    rm: &Arc<ResMan>,
    names: &[(String, u16)],
    campaign: &Campaign,
    limit: u64,
) -> Result<(World, Vec<String>), String> {
    let mut world = World::new(rm.clone());
    world.set_resource_names(names);
    world.set_instruction_limit(Some(limit));
    world
        .load_module(campaign)
        .map_err(|e| format!("module: {e}"))?;
    let hero = world.create_fake_pc();
    if let Some(o) = world.object_mut(hero) {
        o.resref = "default_player".to_string();
        o.script = Some("player_core".to_string());
        o.active = true;
        o.enable_events(true);
    }
    world.set_player_class(hero, 1, 1);
    world.enter_module(hero);
    let errors = world.stats().errors.clone();
    Ok((world, errors))
}

/// One world, areas entered one after another in tree order, as a play session moves.
pub fn sequential(
    rm: &Arc<ResMan>,
    names: &[(String, u16)],
    campaign: &Campaign,
    count: usize,
    ticks: usize,
    limit: u64,
) -> Flow {
    let started = Instant::now();
    let mut flow = Flow {
        campaign: campaign.uid.clone(),
        mode: format!("one world, first {count} areas in tree order"),
        ticks,
        areas_in_campaign: campaign.areas().len(),
        ..Default::default()
    };
    match module_world(rm, names, campaign, limit) {
        Ok((mut world, errors)) => {
            flow.start_errors = errors;
            let nodes = campaign.areas();
            // The entry area first, then the rest in tree order.
            let mut order: Vec<_> = nodes
                .iter()
                .filter(|n| n.area.eq_ignore_ascii_case(&campaign.entry_area))
                .collect();
            order.extend(
                nodes
                    .iter()
                    .filter(|n| !n.area.eq_ignore_ascii_case(&campaign.entry_area)),
            );
            for node in order.into_iter().take(count) {
                flow.areas.push(enter(&mut world, rm, node, ticks));
            }
        }
        Err(e) => flow.start_errors.push(e),
    }
    flow.seconds = started.elapsed().as_secs_f64();
    flow
}

/// Every area in a world of its own, on `jobs` threads: module load, module start, enter, ticks.
pub fn sweep(
    rm: &Arc<ResMan>,
    names: &[(String, u16)],
    campaign: &Campaign,
    ticks: usize,
    limit: u64,
    jobs: usize,
) -> Flow {
    let started = Instant::now();
    let nodes: Vec<crate::campaign::RimNode> = campaign.areas().into_iter().cloned().collect();
    let mut flow = Flow {
        campaign: campaign.uid.clone(),
        mode: "every area in a fresh world".into(),
        ticks,
        areas_in_campaign: nodes.len(),
        ..Default::default()
    };
    let nodes = Arc::new(nodes);
    let next = Arc::new(AtomicUsize::new(0));
    let out: Arc<Mutex<Vec<(usize, AreaFlow)>>> = Arc::new(Mutex::new(Vec::new()));
    let names = Arc::new(names.to_vec());
    let campaign = Arc::new(campaign.clone());
    let mut handles = Vec::new();
    for _ in 0..jobs.max(1) {
        let (rm, names, campaign, nodes, next, out) = (
            rm.clone(),
            names.clone(),
            campaign.clone(),
            nodes.clone(),
            next.clone(),
            out.clone(),
        );
        handles.push(std::thread::spawn(move || loop {
            let i = next.fetch_add(1, Ordering::SeqCst);
            let Some(node) = nodes.get(i) else { break };
            let one =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    match module_world(&rm, &names, &campaign, limit) {
                        Ok((mut world, _)) => enter(&mut world, &rm, node, ticks),
                        Err(e) => AreaFlow {
                            area: node.area.clone(),
                            failure: Some(e),
                            ..Default::default()
                        },
                    }
                }))
                .unwrap_or_else(|_| AreaFlow {
                    area: node.area.clone(),
                    failure: Some("panic".into()),
                    ..Default::default()
                });
            if let Ok(mut v) = out.lock() {
                v.push((i, one));
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    let mut all = std::mem::take(&mut *out.lock().expect("flow results"));
    all.sort_by_key(|(i, _)| *i);
    flow.areas = all.into_iter().map(|(_, a)| a).collect();
    flow.seconds = started.elapsed().as_secs_f64();
    flow
}

impl Flow {
    /// (areas entered, areas with a failure, areas with VM errors, VM errors, unregistered calls).
    pub fn totals(&self) -> (usize, usize, usize, usize, u64) {
        let failed = self.areas.iter().filter(|a| a.failure.is_some()).count();
        let with_errors = self.areas.iter().filter(|a| a.error_count > 0).count();
        let errors = self.areas.iter().map(|a| a.error_count).sum();
        let unreg = self
            .areas
            .iter()
            .flat_map(|a| a.unregistered.values())
            .sum();
        (self.areas.len(), failed, with_errors, errors, unreg)
    }

    pub fn render(&self) -> String {
        let (n, failed, with_errors, errors, unreg) = self.totals();
        let mut o = String::new();
        let _ = writeln!(
            o,
            "### {} ({})\n\n{n} of {} areas, {} ticks of 0.1 s each; {failed} failed to enter, {with_errors} with VM \
             errors ({errors} errors), {unreg} unregistered calls, {:.0} s.\n",
            self.campaign, self.mode, self.areas_in_campaign, self.ticks, self.seconds
        );
        if !self.start_errors.is_empty() {
            let _ = writeln!(o, "Module start errors: {}\n", self.start_errors.join("; "));
        }
        let creatures: usize = self.areas.iter().map(|a| a.creatures).sum();
        let placeables: usize = self.areas.iter().map(|a| a.placeables).sum();
        let runs: u64 = self.areas.iter().map(|a| a.runs).sum();
        let warnings: u64 = self.areas.iter().map(|a| a.warnings).sum();
        let millis: u64 = self.areas.iter().map(|a| a.millis).sum();
        let _ = writeln!(
            o,
            "{creatures} creatures and {placeables} placeables spawned, {runs} script runs, {warnings} VM warnings, \
             {millis} ms in the areas.\n"
        );
        let mut by_routine: BTreeMap<&str, u64> = BTreeMap::new();
        for a in &self.areas {
            for (k, v) in &a.unregistered {
                *by_routine.entry(k.as_str()).or_default() += v;
            }
        }
        if !by_routine.is_empty() {
            let mut ranked: Vec<_> = by_routine.into_iter().collect();
            ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            let list: Vec<String> = ranked
                .iter()
                .take(25)
                .map(|(k, v)| format!("`{k}` {v}"))
                .collect();
            let _ = writeln!(o, "Unregistered routines hit: {}\n", list.join(", "));
        }
        let bad: Vec<&AreaFlow> = self
            .areas
            .iter()
            .filter(|a| a.failure.is_some() || a.error_count > 0)
            .collect();
        if !bad.is_empty() {
            let _ = writeln!(
                o,
                "| Area | Creatures | Failure or first error |\n|---|---:|---|"
            );
            for a in bad.iter().take(60) {
                let what = a
                    .failure
                    .clone()
                    .or_else(|| a.errors.first().cloned())
                    .unwrap_or_default();
                let _ = writeln!(
                    o,
                    "| `{}` | {} | {} |",
                    a.area,
                    a.creatures,
                    what.replace('|', "/").chars().take(160).collect::<String>()
                );
            }
            let _ = writeln!(o);
        }
        let slow: Vec<String> = {
            let mut v: Vec<&AreaFlow> = self.areas.iter().collect();
            v.sort_by_key(|a| std::cmp::Reverse(a.millis));
            v.iter()
                .take(5)
                .map(|a| format!("`{}` {} ms", a.area, a.millis))
                .collect()
        };
        if !slow.is_empty() {
            let _ = writeln!(o, "Slowest areas: {}.\n", slow.join(", "));
        }
        o
    }
}
