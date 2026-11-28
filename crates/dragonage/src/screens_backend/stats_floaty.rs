//! The stats floaties: the name and the health bar over the creatures, which the floaty layer
//! (`floatylayer.gfx`) draws from the engine's stats batch (`BatchUpdateStatsIDs`, `Flags`, `Names`,
//! `CurrentHealths`, `TotalHealths`, `Ranks`, then `ProcessBatchStatsFloaties`, which calls
//! `UpdateFloatyStats(id, flags, name, current, total, rank)` for each entry). There is no separate
//! target frame movie in the install: a creature's name and health bar over its head are the frame.
//!
//! What `DAOrigins.exe` does (verified in the disassembly, pass 235):
//! - The batch is filled by the stats floaty's update (`0x764e40`, vtable `0xb1cf80` slot 4), which runs
//!   for every stats floaty each frame and pushes its entry only when one of the four values changed
//!   from what it pushed last. The entry's id is the floaty's, the name is the creature's display name
//!   (`+0xd4`), the health values are the creature's property 7, current and maximum, as integers.
//! - A creature has a stats floaty (`CCCreature::UpdateFloaties`, `0x6a52c0`, which creates it through
//!   `0x69e4f0` and removes it through `0x69e520`) while it is visible, has a model and stats, is
//!   not down (`0x6a3660`: no stats, or health below 1, counts as down), and is within 50 m of the
//!   controlled character on the ground plane (`0x7c4ae0`: squared distance below `0x451c4000`, 2500).
//! - The floaty is shown (`0x764820`) while its point (the creature's position plus its height, plus
//!   0.1 m) is on screen and the game mode (`0x5d5e70`) is 0, 1 or 12. A stats floaty is always
//!   "important" (virtual slot 2 is "is type 1"), so the hover test that icon floaties go through does
//!   not apply: every creature in range shows its name.
//!   Pass 454: the original's frame (`resave/shots/s2_6.png`) shows no plate over the hero with the cursor and
//!   Tab both up, so the port draws a plate only when it is pointed at or Tab is held (`plate_shown`), and
//!   without one only a hostile keeps its bar (`shown_flags`). The decoded rule above is the engine's flag set;
//!   the port's gate on it is not decoded.
//! - The flags: `SHOW_NAME` always; `SHOW_HEALTH_BAR` as well when the creature is hostile (field
//!   `+0x4e8`), in the party (`+0x4f8`) or its AI state (`+0xc60`, first field) is 1; `HAS_MANA` when its
//!   class uses mana (`0x71a060`); `IS_IN_PARTY` (`+0x4f8`), `IS_DEAD` (`+0x508`), `IS_HOSTILE` (`+0x4e8`).
//!   `SHOW_TARGET` is never set by this function (and the movie's `UpdateData` does not read it).
//! - The rank is the creature's rank (`+0x4b0`): 1 critter, 2 normal, 3 lieutenant, 4 boss, 5 elite boss,
//!   6 player (`Floaty.CREATURE_RANK_*`); the movie draws a boss's health bar bigger and colours the
//!   name by rank.
//!
//! Guesses, not decoded: `+0xc60`'s state 1 is taken as the creature being in combat; `+0x4e8` as hostile
//! toward the controlled character; the stats floaty is shown in every game mode of the port's play
//! view (the mode check is the caller's).

use nwscript::ObjectId;

use crate::rules::stats::PROPERTY_MAX;
use crate::rules::tables::{CURRENT_CLASS, HEALTH};
use crate::world::{object_type, World};

/// `FLOATY_STATS_SHOW_NAME`: the name text is shown.
pub const SHOW_NAME: i32 = 1;
/// `FLOATY_STATS_SHOW_HEALTH_BAR`: the health bar is shown.
pub const SHOW_HEALTH_BAR: i32 = 2;
/// `FLOATY_STATS_SHOW_TARGET`: the target ring (the engine's stats update never sets it).
pub const SHOW_TARGET: i32 = 4;
/// `FLOATY_STATS_HAS_MANA`.
pub const HAS_MANA: i32 = 8;
/// `FLOATY_STATS_IS_DEAD`.
pub const IS_DEAD: i32 = 16;
/// `FLOATY_STATS_IS_HOSTILE`: the movie draws the bar in the hostile colour.
pub const IS_HOSTILE: i32 = 32;
/// `FLOATY_STATS_IS_IN_PARTY`.
pub const IS_IN_PARTY: i32 = 64;

/// The squared distance (on the ground plane, metres) within which a creature has a stats floaty (the
/// float `0x451c4000` the engine compares with).
pub const RANGE_SQUARED: f32 = 2500.0;

/// What the floaty layer is told of one creature.
#[derive(Debug, Clone, PartialEq)]
pub struct StatsFloaty {
    pub object: ObjectId,
    pub flags: i32,
    pub name: String,
    pub current: i32,
    pub total: i32,
    pub rank: i32,
}

/// The flags of a creature (`0x764e40`): the name always, the health bar for a hostile or party creature or one in
/// combat, then mana, dead, hostile and party.
pub fn flags(hostile: bool, in_party: bool, in_combat: bool, uses_mana: bool, dead: bool) -> i32 {
    let mut flags = SHOW_NAME;
    if hostile || in_party || in_combat {
        flags |= SHOW_HEALTH_BAR;
    }
    if uses_mana {
        flags |= HAS_MANA;
    }
    if in_party {
        flags |= IS_IN_PARTY;
    }
    if dead {
        flags |= IS_DEAD;
    }
    if hostile {
        flags |= IS_HOSTILE;
    }
    flags
}

/// Whether a creature's name plate is up this frame: the creature under the cursor, or every creature while the
/// HighlightObjects key (Tab, `KeyBindings.ini`) is held. The original's frame (`resave/shots/s2_6.png`) has no
/// plate over its party with the cursor and Tab both up.
pub fn plate_shown(hovered: bool, all: bool) -> bool {
    hovered || all
}

/// The flags a stats floaty is drawn with this frame (`engine` is [`flags`]), or None when it is not drawn. A plate
/// is the name and the health bar. Without one, only a hostile creature is drawn, with its bar and no name: the
/// engine's bar flag for a hostile (the rule the decoded flags give); a party member's or a neutral's bar waits for
/// its plate.
pub fn shown_flags(engine: i32, plate: bool) -> Option<i32> {
    if plate {
        Some(engine | SHOW_NAME | SHOW_HEALTH_BAR)
    } else if engine & IS_HOSTILE != 0 {
        Some((engine & !SHOW_NAME) | SHOW_HEALTH_BAR)
    } else {
        None
    }
}

impl World {
    /// The stats floaties of the area: one entry for each creature that has one (see the module docs), in
    /// creation order. The distance is measured from the controlled character.
    pub fn stats_floaties(&mut self) -> Vec<StatsFloaty> {
        let area = self.current_area();
        let Some(leader) = self.party_leader() else {
            return Vec::new();
        };
        let Some(centre) = self.object(leader).map(|o| o.position) else {
            return Vec::new();
        };
        let party = self.party_members();
        // The party first (the hero and the followers are creatures of the area whether or not the searches list them)
        let mut ids: Vec<ObjectId> = party.clone();
        for &id in self.searchable_ids() {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let candidates: Vec<ObjectId> = ids
            .into_iter()
            .filter(|&id| {
                self.object(id).is_some_and(|o| {
                    o.object_type & object_type::CREATURE != 0
                        && (party.contains(&id) || o.area == area)
                        && o.active
                        && !o.static_creature
                        && !self.is_cutscene_hidden(id)
                        && self.creature_alpha(id) > 0.0
                        && {
                            let (dx, dy) = (o.position[0] - centre[0], o.position[1] - centre[1]);
                            dx * dx + dy * dy < RANGE_SQUARED
                        }
                })
            })
            .collect();
        let mut out = Vec::new();
        for id in candidates {
            // No stats, or a health below 1, is a creature that is down: it has no floaty
            if !self.rules.creatures.contains_key(&id) || self.is_down(id) {
                continue;
            }
            let current = self.creature_property_read(id, HEALTH, 0);
            if current < 1.0 {
                continue;
            }
            let total = self.creature_property_read(id, HEALTH, PROPERTY_MAX);
            let class = self
                .rules
                .creatures
                .get(&id)
                .and_then(|c| c.bases.get(&CURRENT_CLASS))
                .and_then(|&class| self.rules.tables().class(class as i32));
            let uses_mana = class.is_some_and(|c| c.uses_mana);
            let hostile = id != leader && self.hostility(leader, id) == Some(crate::ai::HOSTILE);
            let in_party = party.contains(&id);
            let in_combat = self.is_in_combat(id);
            let name = self.object_name_text(id);
            out.push(StatsFloaty {
                object: id,
                flags: flags(hostile, in_party, in_combat, uses_mana, false),
                name,
                current: current as i32,
                total: total as i32,
                rank: self.creature_rank(id),
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::rules::tables::testing::table;
    use crate::rules::tables::Tables;
    use crate::rules::Rules;
    use crate::world::test_world;

    /// A world with a hero at the origin, a foe 5 m away (hostile group), a bystander 8 m away, and a far creature.
    fn scene() -> (World, ObjectId, ObjectId, ObjectId, ObjectId) {
        let mut world = test_world();
        // Health is a depletable pool in the properties table (id 7), so a current value below the maximum can be held
        world.rules = Rules::for_tests(Tables::from_source(|name| match name {
            "properties" => Some(table(
                "2DA V2.0\n\n  ID Stat Type Min Max\n\
                 7 Health DEPLETABLE 0 9999\n",
            )),
            _ => None,
        }));
        world.set_perception(false);
        let hero = world.create_fake_pc();
        let foe = world.create_fake_pc();
        let bystander = world.create_fake_pc();
        let far = world.create_fake_pc();
        world.set_party(vec![hero]);
        world.set_hero_for_tests(hero);
        for (id, x) in [(hero, 0.0), (foe, 5.0), (bystander, 8.0), (far, 80.0)] {
            world.object_mut(id).unwrap().position = [x, 0.0, 0.0];
            world.object_mut(id).unwrap().name = format!("n{}", id.0);
            world.ensure_creature(id);
            world.rules.set_base(id, HEALTH, 100.0);
            world.rules.set_current(id, HEALTH, 100.0);
        }
        world.debug_set_group_hostility(0, 5, true);
        world.script.state.cache_group(foe, 5);
        world.script.state.cache_group(bystander, 0);
        world.script.state.cache_group(far, 5);
        (world, hero, foe, bystander, far)
    }

    #[test]
    fn creatures_within_fifty_metres_have_a_stats_floaty() {
        let (mut world, hero, foe, bystander, far) = scene();
        let ids: Vec<ObjectId> = world.stats_floaties().iter().map(|f| f.object).collect();
        assert!(ids.contains(&hero) && ids.contains(&foe) && ids.contains(&bystander));
        assert!(!ids.contains(&far), "80 m away is out of range");
    }

    #[test]
    fn the_hostile_creature_gets_a_health_bar_and_the_bystander_a_name() {
        let (mut world, hero, foe, bystander, _) = scene();
        let floaties = world.stats_floaties();
        let of = |id: ObjectId| floaties.iter().find(|f| f.object == id).unwrap().clone();
        let foe_entry = of(foe);
        assert_eq!(
            foe_entry.flags,
            SHOW_NAME | SHOW_HEALTH_BAR | IS_HOSTILE,
            "{foe_entry:?}"
        );
        assert_eq!((foe_entry.current, foe_entry.total), (100, 100));
        assert_eq!(foe_entry.name, format!("n{}", foe.0));
        assert_eq!(of(bystander).flags, SHOW_NAME);
        assert_eq!(
            of(hero).flags,
            SHOW_NAME | SHOW_HEALTH_BAR | IS_IN_PARTY,
            "the hero is in the party"
        );
    }

    #[test]
    fn a_wounded_creature_reports_its_health() {
        let (mut world, _, foe, _, _) = scene();
        world.rules.set_current(foe, HEALTH, 37.0);
        let entry = world
            .stats_floaties()
            .into_iter()
            .find(|f| f.object == foe)
            .unwrap();
        assert_eq!((entry.current, entry.total), (37, 100));
    }

    #[test]
    fn an_inactive_creature_has_no_floaty_until_activated() {
        let (mut world, _, foe, _, _) = scene();
        world.debug_set_object_active(foe, false);
        assert!(!world.stats_floaties().iter().any(|f| f.object == foe));
        world.debug_set_object_active(foe, true);
        assert!(world.stats_floaties().iter().any(|f| f.object == foe));
    }

    #[test]
    fn a_creature_that_is_down_has_no_floaty() {
        let (mut world, hero, foe, _, _) = scene();
        world.script.state.mark_dead(foe, true);
        let ids: Vec<ObjectId> = world.stats_floaties().iter().map(|f| f.object).collect();
        assert!(!ids.contains(&foe), "a dead creature loses its floaty");
        world.rules.set_current(hero, HEALTH, 0.0);
        let ids: Vec<ObjectId> = world.stats_floaties().iter().map(|f| f.object).collect();
        assert!(!ids.contains(&hero), "health below 1 is down");
    }

    #[test]
    fn a_neutral_creature_shows_its_name_only() {
        assert_eq!(flags(false, false, false, false, false), SHOW_NAME);
    }

    #[test]
    fn a_hostile_creature_shows_the_bar_in_the_hostile_colour() {
        assert_eq!(
            flags(true, false, false, false, false),
            SHOW_NAME | SHOW_HEALTH_BAR | IS_HOSTILE
        );
    }

    #[test]
    fn a_party_member_shows_the_bar_and_is_marked() {
        assert_eq!(
            flags(false, true, false, true, false),
            SHOW_NAME | SHOW_HEALTH_BAR | HAS_MANA | IS_IN_PARTY
        );
    }

    #[test]
    fn a_neutral_creature_in_combat_shows_the_bar() {
        assert_eq!(
            flags(false, false, true, false, false),
            SHOW_NAME | SHOW_HEALTH_BAR
        );
    }

    #[test]
    fn a_plate_is_up_for_the_creature_under_the_cursor_or_while_tab_is_held() {
        assert!(plate_shown(true, false));
        assert!(plate_shown(false, true));
        assert!(
            !plate_shown(false, false),
            "nobody points at it and Tab is up"
        );
    }

    #[test]
    fn without_a_plate_only_a_hostile_keeps_its_bar() {
        let neutral = flags(false, false, false, false, false);
        assert_eq!(
            shown_flags(neutral, false),
            None,
            "a neutral creature shows nothing"
        );
        let party = flags(false, true, false, false, false);
        assert_eq!(
            shown_flags(party, false),
            None,
            "the hero's bar is up only with its plate"
        );
        let hostile = flags(true, false, false, false, false);
        assert_eq!(
            shown_flags(hostile, false),
            Some(SHOW_HEALTH_BAR | IS_HOSTILE),
            "a hostile keeps its bar, without the name"
        );
    }

    #[test]
    fn a_plate_shows_the_name_and_the_bar() {
        let party = flags(false, true, false, false, false);
        assert_eq!(
            shown_flags(party, true),
            Some(SHOW_NAME | SHOW_HEALTH_BAR | IS_IN_PARTY)
        );
        let neutral = flags(false, false, false, false, false);
        assert_eq!(
            shown_flags(neutral, true),
            Some(SHOW_NAME | SHOW_HEALTH_BAR)
        );
    }

    #[test]
    fn the_target_flag_is_never_set() {
        for bits in 0..32 {
            let f = flags(
                bits & 1 != 0,
                bits & 2 != 0,
                bits & 4 != 0,
                bits & 8 != 0,
                bits & 16 != 0,
            );
            assert_eq!(f & SHOW_TARGET, 0);
        }
    }
}
