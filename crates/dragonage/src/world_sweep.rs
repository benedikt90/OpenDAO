//! The world objects sweep (pass 685): every waypoint, trigger, trap, container and other placeable of the base game's
//! areas, run through the engine's own paths in a test world, and every area transition the data names resolved to a
//! loadable area and a waypoint on its navigation grid.
//!
//! Per area (the Single Player campaign's, the same walk as the lock sweep): the area is entered by a hero (its load
//! scripts run); every waypoint's script resolves in the install; every trap (a placeable of base type 7) is walked onto by
//! the hero (ENTER must reach it when its area of effect exists: `World::trap_zone`); every trigger gets the hero walked onto
//! its footprint and off it (the ENTER and the EXIT run its script, a destination it names is asked for with
//! `DoAreaTransition`); every placeable that is not a lock (pass 676 swept the locks) is used by the hero (the USE event
//! with the action its state offers), and a container's stock is opened and taken into the pack. A VM error during any of
//! these is a failure of that object. The transitions the triggers and placeables ask for are then resolved the way
//! `Play::switch_area` does (`area_node`, `load_area`, then `place_hero`'s waypoint choice) and the waypoint is checked
//! against the area's navigation grid.
//!
//! Run: `DAO_PATH=... cargo test --release -p dragonage --lib world_sweep -- --ignored --nocapture`.
#![cfg(test)]

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use aurora::dao::index_dao_with_names;
use aurora::filetype;
use aurora::resman::ResMan;
use nwscript::{ObjectId, Variable};

use crate::area::{load_area, Area};
use crate::campaigns::Campaigns;
use crate::events::{Event, EventType};
use crate::physics::NavMesh;
use crate::placeable::{Placeable, LOCKED_STATE};
use crate::world::{object_type, World};

/// A counted kind of object and the ones that failed, by name and reason.
#[derive(Default)]
struct Table {
    kinds: BTreeMap<&'static str, (usize, usize)>,
    fails: Vec<(&'static str, String, String)>,
    /// The cursor over each placeable that names a destination, counted.
    cursors: BTreeMap<String, usize>,
}

impl Table {
    fn note(&mut self, kind: &'static str, name: String, problem: Option<String>) {
        let entry = self.kinds.entry(kind).or_default();
        entry.0 += 1;
        match problem {
            None => entry.1 += 1,
            Some(why) => self.fails.push((kind, name, why)),
        }
    }
}

/// A transition some object asked for: where from, the area tag and the waypoint tag.
struct Asked {
    from: String,
    kind: &'static str,
    area: String,
    waypoint: String,
}

fn text(v: Option<&Variable>) -> String {
    match v {
        Some(Variable::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// The new VM errors since `before`, as one text, or None.
fn new_errors(world: &World, before: usize) -> Option<String> {
    let errors = &world.stats().errors;
    (errors.len() > before).then(|| {
        format!(
            "{} error(s), first: {}",
            errors.len() - before,
            errors[before]
        )
    })
}

fn script_exists(rm: &ResMan, cache: &mut HashMap<String, bool>, script: &str) -> bool {
    let ncs = filetype::from_extension("ncs").expect("ncs");
    *cache
        .entry(script.to_ascii_lowercase())
        .or_insert_with(|| rm.get(script, ncs).is_ok())
}

/// The transitions asked since the last drain: `(area, waypoint)` of each `DoAreaTransition` request.
fn drain_transitions(world: &mut World) -> Vec<(String, String)> {
    world
        .take_requests()
        .into_iter()
        .filter(|r| r.routine == "DoAreaTransition")
        .map(|r| (text(r.args.first()), text(r.args.get(1))))
        .collect()
}

/// What the world did on the USE of a placeable that asked for nothing: the events dispatched to it and its state.
fn what_happened(world: &World, id: ObjectId) -> String {
    let events: Vec<_> = world
        .dispatched
        .iter()
        .filter(|&&(to, _)| to == id)
        .map(|&(_, ty)| ty)
        .collect();
    let o = world.object(id);
    format!(
        "events {events:?}, state {:?}, usable {}, active {}",
        o.and_then(|o| o.overrides.placeable_state),
        o.is_some_and(|o| o.usable),
        o.is_some_and(|o| o.active)
    )
}

fn sweep_area(
    rm: &Arc<ResMan>,
    names: &[(String, u16)],
    campaign: &crate::campaign::Campaign,
    area: &Area,
    scripts: &mut HashMap<String, bool>,
    table: &mut Table,
    asked: &mut Vec<Asked>,
) {
    let mut world = World::new(rm.clone());
    world.set_resource_names(names);
    world.set_perception(false);
    world.load_module(campaign).expect("module");
    let hero = world.create_fake_pc();
    world.enter_module(hero);
    let before = world.stats().errors.len();
    let entered = world.enter_area(area);
    let load_problem = entered
        .err()
        .map(|e| format!("enter_area: {e:#}"))
        .or_else(|| new_errors(&world, before));
    table.note("area load", area.resref.clone(), load_problem);
    world.take_requests();
    let far = [-9000.0, -9000.0, -9000.0];
    let place = |world: &mut World, at: [f32; 3]| {
        world.object_mut(hero).expect("hero").position = at;
    };
    place(&mut world, far);

    for w in &area.waypoints {
        let name = format!("{}:{}", area.resref, w.tag);
        let problem = w
            .script
            .as_ref()
            .filter(|s| !script_exists(rm, scripts, s))
            .map(|s| format!("script {s} is not in the install"));
        table.note("waypoint script", name, problem);
    }

    let in_area: Vec<ObjectId> = world
        .objects_in_order()
        .into_iter()
        .filter(|&id| {
            world
                .object(id)
                .is_some_and(|o| o.area.is_some() && o.area == world.current_area)
        })
        .collect();
    let of_type = |world: &World, ty: u32| -> Vec<ObjectId> {
        in_area
            .iter()
            .copied()
            .filter(|&id| world.object(id).is_some_and(|o| o.object_type & ty != 0))
            .collect()
    };
    let label = |world: &World, id: ObjectId| {
        world
            .object(id)
            .map(|o| format!("{}:{}:{}", area.resref, o.tag, o.resref))
    };

    // Traps: the hero walks onto each one. A trap with an area of effect must be entered.
    world.tick(0.05);
    for id in of_type(&world, object_type::PLACEABLE) {
        if !world.is_trap(id) {
            continue;
        }
        let Some(name) = label(&world, id) else {
            continue;
        };
        let zone = world.trap_zone(id);
        let Some(at) = world.object(id).map(|o| o.position) else {
            continue;
        };
        let errors = world.stats().errors.len();
        world.dispatched.clear();
        place(&mut world, at);
        world.tick(0.05);
        world.tick(0.05);
        // The ENTER goes to the trap's own zone when its script armed one (pass 734), else to the trap itself.
        let zoned = world.has_anchored_zone(id);
        let entered = world.dispatched.iter().any(|&(to, ty)| {
            ty == EventType::ENTER
                && (to == id
                    || (zoned
                        && world
                            .object(to)
                            .is_some_and(|o| o.object_type == object_type::AREA_OF_EFFECT)))
        });
        let problem = new_errors(&world, errors).or_else(|| {
            (zone.is_some() && !entered && !world.trap_disarmed(id))
                .then(|| "its area of effect exists but the hero on it sent no ENTER".to_string())
        });
        table.note(
            if zone.is_some() {
                "trap with an area of effect"
            } else {
                "trap with none (never entered)"
            },
            name,
            problem,
        );
        place(&mut world, far);
        world.tick(0.05);
        // a trap may have downed the hero: it gets up `GET_UP_DELAY` after combat (pass 765), before the next trap is tried
        if world.is_dying(hero) {
            world.tick(crate::death::GET_UP_DELAY + 0.1);
        }
        world.take_requests();
    }

    // Triggers: the first tick seeds, the hero walked in fires ENTER, walked out EXIT.
    for id in of_type(&world, object_type::TRIGGER) {
        let Some(name) = label(&world, id) else {
            continue;
        };
        let (script, destination) = {
            let Some(o) = world.object(id) else {
                continue;
            };
            (
                o.script.clone(),
                (
                    text(o.vars.get("TRIGGER_AT_DEST_AREA_TAG")),
                    text(o.vars.get("TRIGGER_AT_DEST_TAG")),
                ),
            )
        };
        let mut problem = script
            .as_ref()
            .filter(|s| !script_exists(rm, scripts, s))
            .map(|s| format!("script {s} is not in the install"));
        let inside = world.triggers.volume(id).and_then(|v| v.interior_point());
        let Some(inside) = inside else {
            let problem = problem.or(Some("the footprint has no interior point".to_string()));
            table.note("trigger", name, problem);
            continue;
        };
        let errors = world.stats().errors.len();
        world.dispatched.clear();
        place(&mut world, inside);
        world.tick(0.05);
        let entered = world
            .dispatched
            .iter()
            .any(|&(to, ty)| to == id && ty == EventType::ENTER);
        place(&mut world, far);
        world.tick(0.05);
        let exited = world
            .dispatched
            .iter()
            .any(|&(to, ty)| to == id && ty == EventType::EXIT);
        let active = world.object(id).is_some_and(|o| o.active);
        problem = problem.or_else(|| new_errors(&world, errors));
        if problem.is_none() && active && !(entered && exited) {
            problem = Some(format!("active, but ENTER {entered} EXIT {exited}"));
        }
        let wants = !destination.0.is_empty()
            && !destination.0.eq_ignore_ascii_case("none")
            && !destination.1.is_empty()
            && !destination.1.eq_ignore_ascii_case("none");
        let requests = drain_transitions(&mut world);
        for (to, waypoint) in &requests {
            asked.push(Asked {
                from: name.clone(),
                kind: "trigger transition",
                area: to.clone(),
                waypoint: waypoint.clone(),
            });
        }
        if wants && active && problem.is_none() && requests.is_empty() {
            problem = Some(format!(
                "names {:?}/{:?} but ENTER asked for no DoAreaTransition",
                destination.0, destination.1
            ));
        }
        if wants {
            table.note("trigger naming a destination", name.clone(), None);
        }
        table.note("trigger", name, problem);
    }

    // The other placeables (the locks were swept in pass 676): USE by the hero; a container's stock is taken.
    place(&mut world, far);
    let mut batch = 0;
    for id in of_type(&world, object_type::PLACEABLE) {
        let Some(name) = label(&world, id) else {
            continue;
        };
        let (resref, script, state) = {
            let Some(o) = world.object(id) else {
                continue;
            };
            (
                o.resref.clone(),
                o.script.clone(),
                o.overrides.placeable_state,
            )
        };
        if state == Some(LOCKED_STATE) {
            continue;
        }
        let mut problem = script
            .as_ref()
            .filter(|s| !script_exists(rm, scripts, s))
            .map(|s| format!("script {s} is not in the install"));
        // A container is stocked before its USE, as `Body::Use` does (`stock_on_first_use`).
        let stock: Vec<_> = world
            .blueprint(&resref, "utp", b"UTP ")
            .and_then(|gff| Placeable::from_gff3(&gff.top(), None).ok())
            .map(|record| record.item_list)
            .unwrap_or_default();
        world.stock_on_first_use(id);
        let held_at_use = world.inventory_of(id).map_or(0, |i| i.all().count());
        let errors = world.stats().errors.len();
        world.dispatched.clear();
        world.begin_placeable_use(id);
        world.dispatch(Event::new(EventType::USE, hero, id));
        problem = problem.or_else(|| new_errors(&world, errors));
        let mut requests = drain_transitions(&mut world);
        let destination = world
            .object(id)
            .map(|o| text(o.vars.get("PLC_AT_DEST_AREA_TAG")))
            .unwrap_or_default();
        // A transition door may queue its action: give it ticks (the others wait for the batch's).
        for _ in 0..8 {
            if !requests.is_empty()
                || destination.is_empty()
                || destination.eq_ignore_ascii_case("none")
            {
                break;
            }
            world.tick(0.1);
            requests = drain_transitions(&mut world);
        }
        if !destination.is_empty() && !destination.eq_ignore_ascii_case("none") {
            let why = (requests.is_empty() && destination != "world_map").then(|| {
                format!(
                    "names {destination:?} but its USE asked for no DoAreaTransition ({})",
                    what_happened(&world, id)
                )
            });
            table.note("placeable naming a destination", name.clone(), why);
            if let Some(cursor) = world.placeable_cursor(id, true) {
                if cursor != "area_transition" {
                    eprintln!("SWEEP cursor {cursor} over {name}");
                }
                *table.cursors.entry(cursor).or_default() += 1;
            }
        }
        for (to, waypoint) in &requests {
            asked.push(Asked {
                from: name.clone(),
                kind: "placeable transition",
                area: to.clone(),
                waypoint: waypoint.clone(),
            });
        }
        batch += 1;
        if batch % 25 == 0 {
            let errors = world.stats().errors.len();
            world.tick(0.05);
            if let Some(why) = new_errors(&world, errors) {
                table.note("tick after 25 uses", area.resref.clone(), Some(why));
            }
        }
        if !stock.is_empty() && world.contains(id) {
            let held: Vec<ObjectId> = world
                .inventory_of(id)
                .map(|i| i.all().collect())
                .unwrap_or_default();
            let uti = filetype::from_extension("uti").unwrap();
            let missing: Vec<&str> = stock
                .iter()
                .map(|s| s.resref.as_str())
                .filter(|r| rm.get(r.trim_end_matches(".uti"), uti).is_err())
                .collect();
            let mut taken = 0;
            for &item in &held {
                if world.take_into_backpack(item, hero) {
                    taken += 1;
                }
            }
            let cstock = if problem.is_none() && held_at_use < stock.len() {
                let have: Vec<String> = held
                    .iter()
                    .filter_map(|&i| world.object(i).map(|o| o.resref.clone()))
                    .collect();
                let want: Vec<&str> = stock.iter().map(|s| s.resref.as_str()).collect();
                Some(format!(
                    "stock {want:?}, container held {held_at_use} at the USE: {have:?}"
                ))
            } else if problem.is_none() && !missing.is_empty() {
                Some(format!("stock items not in the install: {missing:?}"))
            } else if problem.is_none() && taken != held.len() {
                Some(format!("took {taken} of {} into the pack", held.len()))
            } else {
                None
            };
            table.note("container", name, problem.or(cstock));
        } else {
            table.note("placeable", name, problem);
        }
    }
    let errors = world.stats().errors.len();
    for _ in 0..4 {
        world.tick(0.05);
    }
    if let Some(why) = new_errors(&world, errors) {
        table.note("tick after the uses", area.resref.clone(), Some(why));
    }
    drain_transitions(&mut world);
}

#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn every_world_object_of_the_base_game_runs_by_its_rule() {
    let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let (rm, names) = index_dao_with_names(&game).expect("index the install");
    let rm = Arc::new(rm);
    let found = Campaigns::discover(&game);
    let campaign = found.campaign("Single Player").expect("single player");
    let nodes = campaign.areas();
    let only = std::env::var("SWEEP_ONLY").ok();
    let mut table = Table::default();
    let mut asked: Vec<Asked> = Vec::new();
    let mut scripts = HashMap::new();
    let started = std::time::Instant::now();
    let mut areas: Vec<Area> = Vec::new();
    for node in &nodes {
        if only
            .as_ref()
            .is_some_and(|o| !node.area.contains(o.as_str()))
        {
            continue;
        }
        let Ok(area) = load_area(&rm, &node.area, &node.environment) else {
            continue;
        };
        sweep_area(
            &rm,
            &names,
            campaign,
            &area,
            &mut scripts,
            &mut table,
            &mut asked,
        );
        eprintln!(
            "SWEEP {} ({:.0}s)",
            area.resref,
            started.elapsed().as_secs_f64()
        );
        areas.push(area);
    }

    // The navigation check: each area's waypoints, and the transitions that arrive in it.
    let mut mine: HashMap<&str, Vec<&Asked>> = HashMap::new();
    for a in &asked {
        if a.area.eq_ignore_ascii_case("none") {
            table.note(
                "transition named none",
                format!("{} -> {}/{}", a.from, a.area, a.waypoint),
                None,
            );
            continue;
        }
        match campaign.area_node(&a.area) {
            None => table.note(
                a.kind,
                format!("{} -> {}/{}", a.from, a.area, a.waypoint),
                Some("the target area is not in the campaign".into()),
            ),
            Some(node) => mine.entry(node.area.as_str()).or_default().push(a),
        }
    }
    for area in &areas {
        let Ok(nav) = NavMesh::build(&rm, area) else {
            table.note(
                "navigation grid",
                area.resref.clone(),
                Some("no grid".into()),
            );
            continue;
        };
        let near = |at: [f32; 3]| {
            nav.nearest_walkable_point(at)
                .is_some_and(|p| (p[0] - at[0]).hypot(p[1] - at[1]) <= 2.0)
        };
        for w in &area.waypoints {
            let problem = (!near(w.position)).then(|| "more than 2 m from a walkable cell".into());
            table.note(
                "waypoint on the grid",
                format!("{}:{}", area.resref, w.tag),
                problem,
            );
        }
        for a in mine.get(area.resref.as_str()).into_iter().flatten() {
            // `Play::place_hero`: the tagged waypoint, else the start point, else the first.
            let tagged = area
                .waypoints
                .iter()
                .find(|w| !a.waypoint.is_empty() && w.tag == a.waypoint);
            let chosen = tagged
                .or_else(|| area.waypoints.iter().find(|w| w.tag == area.start_point))
                .or(area.waypoints.first());
            let problem = match chosen {
                None => Some("the area has no waypoint".to_string()),
                Some(_) if tagged.is_none() => Some(format!(
                    "waypoint {:?} is not in {} (the hero goes to the start point)",
                    a.waypoint, area.resref
                )),
                Some(w) if !near(w.position) => {
                    Some("the waypoint is more than 2 m from a walkable cell".to_string())
                }
                Some(_) => None,
            };
            table.note(
                a.kind,
                format!("{} -> {}/{}", a.from, a.area, a.waypoint),
                problem,
            );
        }
    }

    eprintln!(
        "SWEEP table: {} areas, {:.0} s",
        areas.len(),
        started.elapsed().as_secs_f64()
    );
    for (kind, (total, ok)) in &table.kinds {
        eprintln!("SWEEP kind: {total:6} {ok:6} ok  {kind}");
    }
    eprintln!(
        "SWEEP cursor over a placeable that names a destination: {:?}",
        table.cursors
    );
    // The area transition cursor comes from the placeables (`StateCnt_AreaTransition`, action 15), not from a trigger: no
    // base trigger names a destination, so `World::area_transition_at` shows it for none of them.
    assert!(
        table
            .cursors
            .get("area_transition")
            .is_some_and(|&n| n > 300),
        "{:?}",
        table.cursors
    );
    assert!(!table.kinds.contains_key("trigger naming a destination"));
    for (kind, name, why) in &table.fails {
        eprintln!("SWEEP fail [{kind}] {name}: {why}");
    }
    assert!(table.kinds.get("trigger").is_some_and(|k| k.0 > 3000));
    // What holds today: no VM error on any object, every container gives its stock, every transition a placeable asks for
    // resolves to an area and a waypoint on its grid. The other fails (off-grid effect waypoints, transitions that wait on
    // their own script's picker or plot) are listed above, not asserted.
    let broken: Vec<_> = table
        .fails
        .iter()
        .filter(|(kind, _, _)| {
            [
                "area load",
                "trigger",
                "placeable",
                "container",
                "tick",
                "trap",
                "placeable transition",
                "trigger transition",
            ]
            .iter()
            .any(|k| kind.starts_with(k))
                && !kind.contains("naming a destination")
        })
        .collect();
    assert!(broken.is_empty(), "{broken:#?}");
}
