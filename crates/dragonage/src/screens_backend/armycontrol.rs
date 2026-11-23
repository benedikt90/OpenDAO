//! The campaign's registered plot actions and the positional buttons read by armycontrol.gfx.

use flash::avm::HostValue;
use nwscript::ObjectId;

use crate::events::{Event, EventType};
use crate::game_state::GLOBAL;
use crate::world::World;

pub const MOVIE: &str = "armycontrol";
pub const USE: &str = "ArmyControl.UsePlotAction";
pub const ACKNOWLEDGE: &str = "ArmyControl.AcknowledgeUpdated";
pub const NEW_SET: &str = "ArmyControl.NewActionSet";
const MINIMUM_SLOTS: usize = 5;

#[derive(Default)]
pub(crate) struct PlotActions {
    pub entries: Vec<PlotAction>,
    slots: Vec<i32>,
    activation: u64,
}

pub(crate) struct PlotAction {
    pub id: i32,
    set: i32,
    pub state: i32,
    pub count: i32,
    pub updated: bool,
    cooldown: Option<Cooldown>,
}

pub(crate) struct Cooldown {
    pub total: f32,
    pub remaining: f32,
    pub event: EventType,
    pub caller: ObjectId,
    pub target: ObjectId,
    pub script: String,
}

impl PlotActions {
    pub(crate) fn entry(&self, id: i32) -> Option<&PlotAction> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub(crate) fn entry_mut(&mut self, id: i32) -> Option<&mut PlotAction> {
        self.entries.iter_mut().find(|entry| entry.id == id)
    }
}

impl World {
    /// The manager registers the nonzero ID/ActionSet rows of M2DA 142 in table order (0x6fda30).
    pub(crate) fn initialize_plot_actions(&mut self) {
        self.game.plot_actions = PlotActions::default();
        if let Some(table) = self.twoda("plotactiondefines") {
            self.game.plot_actions.entries = (0..table.row_count())
                .filter_map(|i| table.row(i))
                .filter_map(|row| {
                    let id = row.int("ID");
                    let set = row.int("ActionSet");
                    (id != 0 && set != 0).then_some(PlotAction {
                        id,
                        set,
                        state: 0,
                        count: -1,
                        updated: false,
                        cooldown: None,
                    })
                })
                .collect();
        }
        self.game.set_int(GLOBAL, "PlotActionsEnabled", 1);
        self.game.set_int(GLOBAL, "PlotActionSet", 0);
    }

    /// Rebuild the active slots from known, non-invalid actions, even on a repeat selection (0x6fdb40).
    pub(crate) fn select_plot_action_set(&mut self, set: i32) {
        self.game.set_int(GLOBAL, "PlotActionSet", set);
        let actions = &mut self.game.plot_actions;
        actions.slots.clear();
        if set != 0 {
            actions.slots.extend(
                actions
                    .entries
                    .iter()
                    .filter(|entry| entry.set == set && entry.state != 0)
                    .map(|entry| entry.id),
            );
            actions
                .slots
                .resize(actions.slots.len().max(MINIMUM_SLOTS), 0);
            actions.activation = actions.activation.wrapping_add(1);
        }
    }

    pub fn set_plot_action_state(&mut self, action: i64, state: i32) {
        let Ok(id) = i32::try_from(action) else {
            return;
        };
        let actions = &mut self.game.plot_actions;
        let Some(entry) = actions.entry_mut(id) else {
            return;
        };
        let old = entry.state;
        entry.state = state;
        if matches!(old, 0 | 2) && state == 1 {
            entry.updated = true;
        }
        // Preserve the other button positions when an action leaves or becomes available.
        if state == 0 {
            if let Some(slot) = actions.slots.iter_mut().find(|slot| **slot == id) {
                *slot = 0;
            }
        } else if old == 0 && state == 1 {
            if let Some(slot) = actions.slots.iter_mut().find(|slot| **slot == 0) {
                *slot = id;
            }
        }
    }

    pub(crate) fn plot_action_state(&self, id: i32) -> i32 {
        self.game
            .plot_actions
            .entry(id)
            .map_or(0, |entry| entry.state)
    }

    pub fn set_plot_action_count(&mut self, id: i32, count: i32) {
        if let Some(entry) = self.game.plot_actions.entry_mut(id) {
            entry.count = count;
        }
    }

    pub(crate) fn plot_action_count(&self, id: i32) -> i32 {
        self.game
            .plot_actions
            .entry(id)
            .map_or(0, |entry| entry.count)
    }

    pub(crate) fn set_plot_action_timer(&mut self, id: i32, cooldown: Cooldown) {
        if let Some(entry) = self.game.plot_actions.entry_mut(id) {
            entry.cooldown = Some(cooldown);
        }
    }

    pub fn plot_action_cooldown(&self, id: i32) -> f64 {
        self.game
            .plot_actions
            .entry(id)
            .map_or(0.0, |entry| entry.cooldown_fraction())
    }

    /// The native update at 0x6fc7b0 iterates the current slots and subtracts the frame delta.
    pub(crate) fn tick_plot_actions(&mut self, dt: f32) {
        if self.game.plot_actions.slots.is_empty() || !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let Some(creator) = self.party_leader() else {
            return;
        };
        let actions = &mut self.game.plot_actions;
        let mut completed = Vec::new();
        for &id in &actions.slots {
            let Some(entry) = actions.entries.iter_mut().find(|entry| entry.id == id) else {
                continue;
            };
            let Some(timer) = &mut entry.cooldown else {
                continue;
            };
            if timer.remaining <= 0.0 {
                continue;
            }
            timer.remaining = (timer.remaining - dt).max(0.0);
            if timer.remaining == 0.0 {
                if let Some(completed_timer) = entry.cooldown.take() {
                    completed.push((id, completed_timer));
                }
            }
        }
        for (id, timer) in completed {
            if timer.target == ObjectId::INVALID {
                continue;
            }
            let mut event =
                Event::new(timer.event, creator, ObjectId::INVALID).delivered_to(timer.target);
            event.caller = timer.caller;
            event.set_int(0, id);
            if timer.script.is_empty() {
                self.dispatch(event);
            } else {
                self.as_fresh_event(|world| world.run_script(&timer.script, &event.into_value()));
            }
        }
    }
}

impl PlotAction {
    fn cooldown_fraction(&self) -> f64 {
        self.cooldown.as_ref().map_or(0.0, |timer| {
            if timer.total > 0.0 {
                f64::from(timer.remaining / timer.total)
            } else {
                1.0
            }
        })
    }
}

pub fn action_set(world: &World) -> i32 {
    world.game().int(GLOBAL, "PlotActionSet")
}

pub(crate) fn activation(world: &World) -> u64 {
    world.game.plot_actions.activation
}

pub fn enabled(world: &World) -> bool {
    world.game().int(GLOBAL, "PlotActionsEnabled") != 0
}

/// ArmyStickyButton indexes the vector by button position. ArmyId is the table row inside that position.
pub fn values(world: &World) -> Vec<(String, HostValue)> {
    let mut out = vec![
        (
            "ArmyControl.ActionSet".into(),
            number(action_set(world).into()),
        ),
        (
            "ArmyControl.Enabled".into(),
            number(f64::from(u8::from(enabled(world)))),
        ),
    ];
    let actions = &world.game.plot_actions;
    for (slot, &id) in actions.slots.iter().enumerate() {
        let prefix = format!("ArmyControl.Armies.{slot}");
        let entry = actions.entry(id);
        out.push((format!("{prefix}.ArmyId"), number(id.into())));
        out.push((
            format!("{prefix}.State"),
            number(entry.map_or(0, |e| e.state).into()),
        ));
        out.push((
            format!("{prefix}.Health"),
            number(entry.map_or(-1, |e| e.count).into()),
        ));
        out.push((
            format!("{prefix}.CooldownPercent"),
            number(entry.map_or(0.0, PlotAction::cooldown_fraction)),
        ));
        out.push((
            format!("{prefix}.Updated"),
            HostValue::Boolean(entry.is_some_and(|e| e.updated)),
        ));
    }
    out
}

pub fn command(name: &str, args: &[String]) -> Option<usize> {
    if name != USE {
        return None;
    }
    let index = args.first()?.trim().parse::<f64>().ok()?;
    (index.fract() == 0.0 && index >= 0.0 && index <= f64::from(u32::MAX)).then_some(index as usize)
}

pub fn acknowledge(world: &mut World, id: i32) {
    if let Some(entry) = world.game.plot_actions.entry_mut(id) {
        entry.updated = false;
    }
}

/// 0x6fc480 resolves the movie's slot before sending USE_PLOT_ACTION to the controlled actor's area.
pub fn apply_slot(world: &mut World, slot: usize) -> String {
    let Some(&id) = world.game.plot_actions.slots.get(slot) else {
        return format!("use slot {slot}: no button");
    };
    dispatch_use(world, id)
}

/// The replay harness names the action ID directly.
pub fn apply(world: &mut World, id: i32) -> String {
    if id == 0 || !world.game.plot_actions.slots.contains(&id) {
        return format!("use {id}: not an action of set {}", action_set(world));
    }
    dispatch_use(world, id)
}

fn dispatch_use(world: &mut World, action: i32) -> String {
    let Some(actor) = world.party_leader() else {
        return format!("use {action}: no controlled creature");
    };
    let Some(area) = world
        .object(actor)
        .and_then(|object| object.area)
        .or_else(|| world.current_area())
    else {
        return format!("use {action}: no area");
    };
    let mut event =
        Event::new(EventType::USE_PLOT_ACTION, actor, ObjectId::INVALID).delivered_to(area);
    event.caller = area;
    event.set_int(0, action);
    world.dispatch(event);
    format!("used plot action {action}")
}

pub fn debug(world: &mut World, what: &str, a: i32, b: i32) -> bool {
    match what {
        "set" => world.select_plot_action_set(a),
        "enable" => world
            .game
            .set_int(GLOBAL, "PlotActionsEnabled", i32::from(a != 0)),
        "state" => world.set_plot_action_state(a.into(), b),
        "count" => world.set_plot_action_count(a, b),
        _ => return false,
    }
    true
}

fn number(n: f64) -> HostValue {
    HostValue::Number(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::tables::testing;
    use crate::world::test_world;

    fn army_world() -> World {
        let mut world = test_world();
        world.script.twodas.preset(
            "plotactiondefines",
            testing::table(
                "ID Label ActionSet\n1 Redcliffe 1\n4 Golems 1\n9 Wolf 2\n20001 Siege 10\n",
            ),
        );
        world.initialize_plot_actions();
        world
    }

    #[test]
    fn positional_buttons_keep_their_slots_until_the_set_is_selected_again() {
        let mut world = army_world();
        assert!(values(&world)
            .iter()
            .all(|(token, _)| !token.contains("Armies")));
        world.set_plot_action_state(4, 1);
        world.select_plot_action_set(1);
        world.set_plot_action_state(1, 1);
        let value = |w: &World, name: &str| {
            values(w)
                .into_iter()
                .find(|(token, _)| token == name)
                .unwrap()
                .1
        };
        assert_eq!(value(&world, "ArmyControl.Armies.0.ArmyId"), number(4.0));
        assert_eq!(value(&world, "ArmyControl.Armies.1.ArmyId"), number(1.0));
        assert_eq!(value(&world, "ArmyControl.Armies.4.ArmyId"), number(0.0));
        assert_eq!(
            value(&world, "ArmyControl.Armies.1.Updated"),
            HostValue::Boolean(true)
        );

        world.set_plot_action_state(4, 0);
        assert_eq!(value(&world, "ArmyControl.Armies.0.ArmyId"), number(0.0));
        assert_eq!(value(&world, "ArmyControl.Armies.1.ArmyId"), number(1.0));
        acknowledge(&mut world, 1);
        world.set_plot_action_state(1, 3);
        world.set_plot_action_state(1, 1);
        assert_eq!(
            value(&world, "ArmyControl.Armies.1.Updated"),
            HostValue::Boolean(false)
        );
        world.set_plot_action_state(1, 2);
        world.set_plot_action_state(1, 1);
        assert_eq!(
            value(&world, "ArmyControl.Armies.1.Updated"),
            HostValue::Boolean(true)
        );
        let previous_activation = activation(&world);
        world.select_plot_action_set(1);
        assert_ne!(activation(&world), previous_activation);
        assert_eq!(value(&world, "ArmyControl.Armies.0.ArmyId"), number(1.0));
        assert_eq!(value(&world, "ArmyControl.Armies.1.ArmyId"), number(0.0));
    }

    #[test]
    fn the_movie_uses_slot_zero_of_the_selected_action_set() {
        assert_eq!(command(USE, &["0".into()]), Some(0));
        assert_eq!(command(USE, &["-1".into()]), None);
        assert_eq!(command(USE, &["1.5".into()]), None);
        assert_eq!(command(USE, &[]), None);
        assert_eq!(command("GUI.HideFullScreenGUI", &["3".into()]), None);
        let mut world = army_world();
        world.set_plot_action_state(20001, 2);
        world.select_plot_action_set(10);
        world.game.set_int(GLOBAL, "PlotActionsEnabled", 0);
        assert_eq!(apply_slot(&mut world, 20001), "use slot 20001: no button");
        assert_eq!(
            apply_slot(&mut world, 0),
            "use 20001: no controlled creature"
        );
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        assert_eq!(apply_slot(&mut world, 0), "use 20001: no area");
        let area = world.insert(crate::world::Object::new(
            crate::world::object_type::AREA,
            "a",
        ));
        world.current_area = Some(area);
        assert_eq!(apply_slot(&mut world, 0), "used plot action 20001");
        assert!(world
            .dispatched
            .iter()
            .any(|&(to, ty)| to == area && ty == EventType::USE_PLOT_ACTION));
    }

    #[test]
    #[ignore = "needs a retail DAO_PATH with Origins and Awakening"]
    fn installed_awakening_siege_script_populates_and_runs_the_army_buttons() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let campaigns = crate::campaigns::Campaigns::discover(&game);
        let base = campaigns.campaign("Single Player").expect("Origins");
        let (rm, names) = campaigns.mount(&game, base).expect("Origins mount");
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        world.load_module(base).unwrap();
        assert_eq!(world.game.plot_actions.entries.len(), 11);
        assert_eq!(world.plot_action_count(1), -1);
        assert_eq!(world.plot_action_count(20001), 0);

        let awakening = campaigns.campaign("DAO_PRC_EP_1").expect("Awakening");
        let (rm, names) = campaigns.mount(&game, awakening).expect("Awakening mount");
        let rm = std::sync::Arc::new(rm);
        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        world.load_module(awakening).unwrap();
        let hero = world.create_fake_pc();
        world.enter_module_from_save(hero);
        let node = awakening
            .area_node("vgk400ar_siege_ext_a")
            .expect("siege area");
        let area = crate::area::load_area(&rm, &node.area, &node.environment).unwrap();
        let area = world.enter_area_from_save(&area).unwrap();

        assert_eq!(world.game.plot_actions.entries.len(), 23);
        assert_eq!(world.plot_action_count(20001), -1);
        assert!(world.set_party_plot_flag_notify("vgk400pt_siege", 1));
        assert_eq!(action_set(&world), 10);
        assert_eq!(
            world.game.plot_actions.slots,
            [20000, 20001, 20002, 20003, 20004]
        );
        assert_eq!(world.plot_action_state(20000), 3);
        assert_eq!(world.plot_action_state(20001), 2);
        assert_eq!(world.plot_action_count(20002), -1);
        assert_eq!(world.plot_action_cooldown(20001), 1.0);
        assert_eq!(world.plot_action_cooldown(20004), 1.0);
        world.tick_plot_actions(2.0);
        assert!((world.plot_action_cooldown(20001) - 0.6).abs() < 1e-6);
        assert_eq!(apply_slot(&mut world, 2), "used plot action 20002");
        assert!(world
            .dispatched
            .iter()
            .any(|&(to, ty)| to == area && ty == EventType::USE_PLOT_ACTION));
    }
}
