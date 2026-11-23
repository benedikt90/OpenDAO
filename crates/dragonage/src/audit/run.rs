//! Execute plans: build a world, set up the context, run the script with each event, record.

use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use aurora::resman::ResMan;
use nwscript::{ObjectId, Variable};

use super::plan::{events_for, plans_for, roles_of, Plan, PlanKind, Role};
use super::scan::Index;
use super::{Audit, Options, Record, Status};
use crate::abilities::AbilityUse;
use crate::area::{load_area, Area};
use crate::campaign::Campaign;
use crate::events::{Event, EventType};
use crate::spawn::Placement;
use crate::world::{object_type, Object, World};

/// What every world of an audit is built from.
pub struct Shared {
    pub rm: Arc<ResMan>,
    pub names: Vec<(String, u16)>,
    pub campaign: Campaign,
    pub area: Area,
    pub index: Index,
    pub options: Options,
    /// A creature blueprint that makes a plain creature, a placeable blueprint likewise.
    pub stock_creature: String,
    pub stock_placeable: String,
    pub stock_item: String,
}

/// A world with a module, a hero, an area and a few objects to point events at.
pub struct Fixture {
    pub world: World,
    pub hero: ObjectId,
    pub module: ObjectId,
    pub area: ObjectId,
    pub npc: ObjectId,
    pub foe: ObjectId,
    pub placeable: ObjectId,
}

fn at(area: ObjectId, x: f32) -> Placement {
    Placement {
        area: Some(area),
        position: [x, 0.0, 0.0],
        orientation: [0.0, 0.0, 0.0, 1.0],
    }
}

impl Fixture {
    /// Build the world the way a game start does: module, hero, module start, the entry area.
    pub fn build(sh: &Shared) -> Result<Fixture, String> {
        let mut world = World::new(sh.rm.clone());
        world.set_resource_names(&sh.names);
        world.set_instruction_limit(Some(sh.options.step_limit));
        world
            .load_module(&sh.campaign)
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
        let module = world.module().ok_or("no module")?;
        let area = world
            .enter_area(&sh.area)
            .map_err(|e| format!("area: {e}"))?;

        let mut creatures = Vec::new();
        let mut placeables = Vec::new();
        for id in world.area_instances() {
            match world.object(id).map(|o| o.object_type) {
                Some(t) if t & object_type::CREATURE != 0 && id != hero => creatures.push(id),
                Some(t) if t & object_type::PLACEABLE != 0 => placeables.push(id),
                _ => {}
            }
        }
        let stock = |world: &mut World, kind, resref: &str, x| {
            world
                .spawn(kind, resref, "", at(area, x))
                .map_err(|e| format!("stock {resref}: {e}"))
        };
        let npc = match creatures.first() {
            Some(&c) => c,
            None => stock(&mut world, object_type::CREATURE, &sh.stock_creature, 2.0)?,
        };
        let foe = match creatures.get(1) {
            Some(&c) => c,
            None => stock(&mut world, object_type::CREATURE, &sh.stock_creature, 4.0)?,
        };
        let placeable = match placeables.first() {
            Some(&p) => p,
            None => stock(&mut world, object_type::PLACEABLE, &sh.stock_placeable, 6.0)?,
        };
        if let Some(o) = world.object_mut(hero) {
            o.area = Some(area);
        }
        Ok(Fixture {
            world,
            hero,
            module,
            area,
            npc,
            foe,
            placeable,
        })
    }
}

/// A snapshot of the world's counters, to tell what one run added.
struct Window {
    errors: usize,
    warnings: u64,
    warning_texts: usize,
    unimplemented: BTreeMap<String, u64>,
    runs: u64,
}

impl Window {
    fn of(world: &World, script: &str) -> Window {
        let s = world.stats();
        Window {
            errors: s.errors.len(),
            warnings: s.warnings,
            warning_texts: s.warning_texts.len(),
            unimplemented: s.unimplemented.clone(),
            runs: s.scripts.get(script).copied().unwrap_or(0)
                + s.scripts
                    .get(&format!("{script}.ncs"))
                    .copied()
                    .unwrap_or(0),
        }
    }
}

/// The error text without the leading `script: `, and the offset it names.
fn split_error(message: &str, script: &str) -> (String, Option<usize>) {
    let rest = message
        .strip_prefix(script)
        .and_then(|r| r.strip_prefix(':'))
        .unwrap_or(message)
        .trim_start();
    let (pc, rest) = match rest.strip_prefix("at 0x") {
        Some(r) => {
            let hex: String = r.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
            let after = r[hex.len()..].trim_start_matches(':').trim_start();
            (usize::from_str_radix(&hex, 16).ok(), after)
        }
        None => (None, rest),
    };
    (rest.to_string(), pc)
}

#[allow(clippy::too_many_arguments)]
fn record(
    world: &World,
    win: &Window,
    script: &str,
    role: Role,
    context: &str,
    event: i32,
    started: Instant,
) -> Record {
    let s = world.stats();
    let mut status = Status::Ok;
    let mut detail = String::new();
    let mut pc = None;
    // Errors raised by the script under test come first; the others (a nested script, a script
    // the context's setup ran) are named in the detail.
    let new_errors = &s.errors[win.errors.min(s.errors.len())..];
    let own = new_errors.iter().find(|e| {
        e.strip_prefix(script)
            .is_some_and(|r| r.starts_with(':') || r.starts_with(".ncs:"))
    });
    if let Some(e) = own.or(new_errors.first()) {
        let name = e.split(':').next().unwrap_or("");
        let (text, at) = split_error(e, name);
        pc = at;
        status = if text.contains("instruction limit") {
            Status::Loop
        } else if text.contains("illegal opcode") || text.contains("unexpected end") {
            Status::Load
        } else {
            Status::VmError
        };
        detail = if name.eq_ignore_ascii_case(script) || own.is_some() {
            text
        } else {
            format!("in {name}: {text}")
        };
    }
    let mut unregistered = BTreeMap::new();
    for (name, n) in &s.unimplemented {
        let before = win.unimplemented.get(name).copied().unwrap_or(0);
        if *n > before {
            unregistered.insert(name.clone(), n - before);
        }
    }
    let warnings = s.warnings.saturating_sub(win.warnings);
    if status == Status::Ok && !unregistered.is_empty() {
        status = Status::Unregistered;
    }
    if status == Status::Ok && warnings > 0 {
        status = Status::Warning;
    }
    let runs_now = s.scripts.get(script).copied().unwrap_or(0)
        + s.scripts
            .get(&format!("{script}.ncs"))
            .copied()
            .unwrap_or(0);
    Record {
        script: script.to_string(),
        role,
        context: context.to_string(),
        event,
        status,
        detail,
        pc,
        unregistered,
        warnings,
        warning_texts: s.warning_texts[win.warning_texts.min(s.warning_texts.len())..].to_vec(),
        micros: started.elapsed().as_micros() as u64,
        executed: runs_now > win.runs,
    }
}

/// The event `ty` as the engine would send it to `owner` in this fixture.
fn make_event(fx: &Fixture, ty: i32, owner: ObjectId, plan: &Plan) -> Event {
    let mut ev = Event::new(EventType(ty), fx.hero, owner);
    // PLACEABLE_COLLISION / PLACEABLE_ONCLICK name the placeable as the event's target and go to a creature, which
    // forwards them with `SignalEvent(GetEventTarget(ev), ev)`; the receiver is kept apart from the target.
    if matches!(ty, 77 | 78) && owner != fx.placeable {
        ev = Event::new(EventType(ty), fx.hero, fx.placeable).delivered_to(owner);
    }
    // Objects: 0 the actor (the hero), 1 the other party (a creature), 2 the area, 3 an enemy.
    let other = if owner == fx.npc { fx.foe } else { fx.npc };
    ev.set_object(0, fx.hero);
    ev.set_object(1, other);
    ev.set_object(2, fx.area);
    ev.set_object(3, fx.foe);
    for i in 0..4 {
        ev.set_int(i, 0);
    }
    for i in 0..3 {
        ev.set_float(i, 0.0);
    }
    match ty {
        // PERCEPTION_APPEAR / DISAPPEAR: the creature seen is the event's creator and object 0.
        25 | 26 => {
            ev.creator = other;
            ev.set_object(0, other);
        }
        // DAMAGED, DEATH: the hero did it.
        2 | 4 => ev.set_float(0, 5.0),
        // COMMAND_PENDING: attack the other creature, main hand.
        35 | 36 => {
            ev.set_object(0, owner);
            ev.set_int(0, 1);
        }
        // ATTACK_IMPACT: a hit, main hand.
        29 => {
            ev.set_object(0, owner);
            ev.set_int(0, 1);
        }
        // INVENTORY_ADDED / REMOVED, EQUIP / UNEQUIP: the item is object 0.
        6 | 7 | 11 | 12 => {}
        _ => {}
    }
    if let PlanKind::Plot(plo) = &plan.kind {
        // SET_PLOT / GET_PLOT: string 0 the plot, int 1 the flag, 2 and 3 the value.
        ev.variables
            .set("event:s:0".to_string(), Variable::String(plo.clone()));
        ev.set_int(1, 0);
        ev.set_int(2, 1);
        ev.set_int(3, 1);
    }
    ev
}

/// Run one plan: set up, then run the script with each event. Returns the records.
fn run_plan(sh: &Shared, script: &str, plan: &Plan) -> Vec<Record> {
    let started = Instant::now();
    let analysis = sh.index.analysis.get(script).cloned().unwrap_or_default();
    let mk = |status: Status, detail: String| Record {
        script: script.to_string(),
        role: plan.role,
        context: plan.label.clone(),
        event: -1,
        status,
        detail,
        pc: None,
        unregistered: BTreeMap::new(),
        warnings: 0,
        warning_texts: Vec::new(),
        micros: started.elapsed().as_micros() as u64,
        executed: false,
    };
    if let Some(e) = &analysis.load_error {
        return vec![mk(Status::Load, e.clone())];
    }
    let mut fx = match Fixture::build(sh) {
        Ok(fx) => fx,
        Err(e) => return vec![mk(Status::NotReached, format!("fixture: {e}"))],
    };

    // The owner of the events.
    let setup = Window::of(&fx.world, script);
    let area = fx.area;
    let owner = match &plan.kind {
        PlanKind::Module => fx.module,
        PlanKind::Area => fx.area,
        PlanKind::Creature(bp) => {
            let resref = bp.clone().unwrap_or_else(|| sh.stock_creature.clone());
            match fx
                .world
                .spawn(object_type::CREATURE, &resref, "", at(area, 3.0))
            {
                Ok(id) => id,
                Err(e) => return vec![mk(Status::NotReached, format!("context: {e}"))],
            }
        }
        PlanKind::Placeable(bp) => {
            let resref = bp.clone().unwrap_or_else(|| sh.stock_placeable.clone());
            match fx
                .world
                .spawn(object_type::PLACEABLE, &resref, "", at(area, 3.0))
            {
                Ok(id) => id,
                Err(e) => return vec![mk(Status::NotReached, format!("context: {e}"))],
            }
        }
        PlanKind::Trigger(bp) => {
            let mut o = Object::new(
                object_type::TRIGGER,
                bp.as_deref().unwrap_or("audit_trigger"),
            );
            o.resref = bp.clone().unwrap_or_default();
            o.area = Some(area);
            o.active = true;
            o.enable_events(true);
            fx.world.insert(o)
        }
        PlanKind::Item(bp) => {
            let resref = bp.clone().unwrap_or_else(|| sh.stock_item.clone());
            let item = fx.world.new_item(&resref, "", 1, at(area, 0.0));
            if let Some(o) = fx.world.object_mut(item) {
                o.enable_events(true);
            }
            fx.world.give_item(fx.hero, item);
            item
        }
        PlanKind::Line { dlg, .. } => {
            // The speaker is a creature that carries the conversation, if the install has one.
            let speaker = sh
                .index
                .speakers
                .get(dlg)
                .and_then(|v| v.iter().find(|s| s.ends_with(".utc")))
                .map(|s| s.trim_end_matches(".utc").to_string());
            match speaker {
                Some(resref) => fx
                    .world
                    .spawn(object_type::CREATURE, &resref, "", at(area, 3.0))
                    .unwrap_or(fx.npc),
                None => fx.npc,
            }
        }
        PlanKind::Plot(_) | PlanKind::Hero | PlanKind::Cutscene(_) => fx.hero,
        PlanKind::Ability(_) => fx.hero,
    };
    // The script under test is the owner's script for the run, whatever its blueprint says.
    if let Some(o) = fx.world.object_mut(owner) {
        if !matches!(plan.kind, PlanKind::Module | PlanKind::Area) {
            o.enable_events(true);
        }
    }
    let mut out = Vec::new();
    let setup_record = record(
        &fx.world,
        &setup,
        script,
        plan.role,
        &plan.label,
        3,
        started,
    );
    // Errors of the script under test while the context was set up (a blueprint's own SPAWN)
    // count as a run of the script.
    if setup_record.executed || setup_record.status != Status::Ok {
        out.push(Record {
            event: 3,
            context: format!("{} (setup)", plan.label),
            ..setup_record
        });
    }

    if let PlanKind::Ability(ids) = &plan.kind {
        out.extend(run_abilities(sh, &mut fx, script, plan, ids));
        return out;
    }

    // A plot script runs once per flag of its plot, for a set and a get of it.
    if let PlanKind::Plot(plo) = &plan.kind {
        let (guid, flags) = sh
            .index
            .plot_flags
            .get(plo)
            .cloned()
            .filter(|(_, flags)| !flags.is_empty())
            .unwrap_or_else(|| (plo.clone(), vec![0]));
        for flag in super::plan::spread(&flags, sh.options.max_events / 3 + 1) {
            for ty in [27, 28] {
                let mut ev = make_event(&fx, ty, owner, plan);
                ev.variables
                    .set("event:s:0".to_string(), Variable::String(guid.clone()));
                ev.set_int(1, flag as i32);
                ev.set_int(2, 1);
                ev.set_int(3, 0);
                let win = Window::of(&fx.world, script);
                let t = Instant::now();
                fx.world.run_script(script, &ev.into_value());
                for _ in 0..2 {
                    fx.world.tick(0.25);
                }
                let label = format!("{} flag {flag}", plan.label);
                out.push(record(&fx.world, &win, script, plan.role, &label, ty, t));
            }
        }
        return out;
    }

    let events: Vec<i32> = match &plan.kind {
        PlanKind::Line { .. } | PlanKind::Cutscene(_) | PlanKind::Hero => {
            let e = match &plan.kind {
                PlanKind::Line { .. } => 18,
                PlanKind::Cutscene(_) => 0,
                _ => 0,
            };
            vec![e]
        }
        _ => events_for(plan.role, &analysis, sh.options.max_events),
    };
    for ty in events {
        let mut ev = make_event(&fx, ty, owner, plan);
        if let PlanKind::Line { param, .. } = &plan.kind {
            ev.set_int(0, *param as i32);
        }
        if matches!(plan.kind, PlanKind::Cutscene(_) | PlanKind::Hero) && ty == 0 {
            ev = Event::new(EventType::INVALID, fx.hero, owner);
        }
        let win = Window::of(&fx.world, script);
        let t = Instant::now();
        fx.world.run_script(script, &ev.into_value());
        // Let what the script queued run: delayed events, commands, the creatures it spawned.
        for _ in 0..4 {
            fx.world.tick(0.25);
        }
        out.push(record(
            &fx.world,
            &win,
            script,
            plan.role,
            &plan.label,
            ty,
            t,
        ));
    }
    out
}

/// Abilities: through the engine's own path (`ability_core`), then the spell script directly.
fn run_abilities(
    sh: &Shared,
    fx: &mut Fixture,
    script: &str,
    plan: &Plan,
    ids: &[i32],
) -> Vec<Record> {
    let mut out = Vec::new();
    let chosen = super::plan::spread(ids, sh.options.max_contexts + 3);
    if chosen.is_empty() {
        // No ability row names it: call it with the three ability events.
        for ty in [1005, 1006, 1007] {
            let mut ev = make_event(fx, ty, fx.hero, plan);
            ev.set_int(0, 0);
            let win = Window::of(&fx.world, script);
            let t = Instant::now();
            fx.world.run_script(script, &ev.into_value());
            out.push(record(
                &fx.world,
                &win,
                script,
                plan.role,
                &plan.label,
                ty,
                t,
            ));
        }
        return out;
    }
    let (caster, target) = (fx.hero, fx.foe);
    let pos = fx
        .world
        .object(target)
        .map(|o| o.position)
        .unwrap_or_default();
    for id in chosen {
        let usage = AbilityUse {
            ability: id,
            target,
            location: Some(pos),
        };
        let label = format!("{} ability {id} via ability_core", plan.label);
        let win = Window::of(&fx.world, script);
        let t = Instant::now();
        let accepted = fx.world.ability_begin(caster, &usage);
        let delay = fx.world.cast_delay(usage.ability);
        fx.world.ability_cast(caster, &usage, delay);
        fx.world.ability_launch(caster, &usage);
        fx.world.ability_impact(caster, &usage);
        for _ in 0..4 {
            fx.world.tick(0.25);
        }
        let mut r = record(&fx.world, &win, script, plan.role, &label, 31, t);
        if !r.executed && r.status == Status::Ok {
            r.detail = format!("ability_core did not run it (pending result {accepted:?})");
        }
        out.push(r);

        // The spell script itself, with the events ability_core hands it.
        for ty in [1005, 1006, 1007] {
            let mut ev = make_event(fx, ty, caster, plan);
            ev.set_object(0, caster);
            ev.set_object(1, ObjectId::INVALID);
            ev.set_object(2, target);
            ev.set_int(0, id);
            let label = format!("{} ability {id} direct", plan.label);
            let win = Window::of(&fx.world, script);
            let t = Instant::now();
            fx.world.run_script(script, &ev.into_value());
            fx.world.tick(0.25);
            out.push(record(&fx.world, &win, script, plan.role, &label, ty, t));
        }
    }
    out
}

/// Run every plan of `script`, catching panics.
pub fn audit_script(sh: &Shared, script: &str) -> Vec<Record> {
    let refs = sh.index.refs.get(script).map_or(&[][..], Vec::as_slice);
    let _ = roles_of(script, refs);
    let plans = plans_for(script, &sh.index, sh.options.max_contexts);
    let mut records = Vec::new();
    for plan in &plans {
        let started = Instant::now();
        match catch_unwind(AssertUnwindSafe(|| run_plan(sh, script, plan))) {
            Ok(mut r) => records.append(&mut r),
            Err(payload) => {
                let text = payload
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "panic".into());
                records.push(Record {
                    script: script.to_string(),
                    role: plan.role,
                    context: plan.label.clone(),
                    event: -1,
                    status: Status::Panic,
                    detail: text,
                    pc: None,
                    unregistered: BTreeMap::new(),
                    warnings: 0,
                    warning_texts: Vec::new(),
                    micros: started.elapsed().as_micros() as u64,
                    executed: false,
                });
            }
        }
    }
    records
}

/// Audit the install's scripts on `options.jobs` threads.
pub fn audit(sh: Arc<Shared>) -> Audit {
    let started = Instant::now();
    let scripts: Vec<String> = match &sh.options.only {
        Some(only) => sh
            .index
            .scripts
            .iter()
            .filter(|s| only.iter().any(|o| o == *s))
            .cloned()
            .collect(),
        None => sh.index.scripts.clone(),
    };
    let next = Arc::new(AtomicUsize::new(0));
    let results: Arc<Mutex<Vec<Record>>> = Arc::new(Mutex::new(Vec::new()));
    let scripts = Arc::new(scripts);
    let mut handles = Vec::new();
    for _ in 0..sh.options.jobs.max(1) {
        let (sh, next, results, scripts) =
            (sh.clone(), next.clone(), results.clone(), scripts.clone());
        handles.push(std::thread::spawn(move || loop {
            let i = next.fetch_add(1, Ordering::SeqCst);
            let Some(script) = scripts.get(i) else { break };
            let records = audit_script(&sh, script);
            if let Ok(mut all) = results.lock() {
                all.extend(records);
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    let mut records = std::mem::take(&mut *results.lock().expect("results"));
    records.sort_by(|a, b| (&a.script, &a.context, a.event).cmp(&(&b.script, &b.context, b.event)));
    // A script with a context that never ran it, and no other record that did, was not reached.
    let mut roles = BTreeMap::new();
    for s in scripts.iter() {
        let refs = sh.index.refs.get(s).map_or(&[][..], Vec::as_slice);
        roles.insert(s.clone(), roles_of(s, refs));
    }
    Audit {
        records,
        scripts: scripts.to_vec(),
        roles,
        index_counts: sh.index.counts.clone(),
        index_failures: sh.index.failures.clone(),
        seconds: started.elapsed().as_secs_f64(),
    }
}

/// Load the pieces of an audit for `campaign`.
pub fn shared(
    rm: Arc<ResMan>,
    names: Vec<(String, u16)>,
    campaign: Campaign,
    options: Options,
) -> Result<Shared, String> {
    let node = campaign
        .area_node(&campaign.entry_area)
        .ok_or("the campaign's entry area has no node")?;
    let area = load_area(&rm, &node.area, &node.environment).map_err(|e| e.to_string())?;
    let entry = vec![
        campaign.entry_script.clone(),
        campaign.entry_client_script.clone(),
    ];
    let index = Index::build(&rm, &names, &entry);
    let first = |ext: &str, prefix: &str| {
        let t = aurora::filetype::from_extension(ext)?;
        names
            .iter()
            .find(|(n, ty)| *ty == t && n.starts_with(prefix))
            .map(|(n, _)| n.clone())
    };
    Ok(Shared {
        stock_creature: first("utc", "gen00fl_alistair")
            .or_else(|| first("utc", "gen00fl_"))
            .ok_or("no stock creature")?,
        stock_placeable: first("utp", "gen_ip_bodybag")
            .or_else(|| first("utp", ""))
            .ok_or("no stock placeable")?,
        stock_item: first("uti", "gen_im_")
            .or_else(|| first("uti", ""))
            .ok_or("no stock item")?,
        rm,
        names,
        campaign,
        area,
        index,
        options,
    })
}
