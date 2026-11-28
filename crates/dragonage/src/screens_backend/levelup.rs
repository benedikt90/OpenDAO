//! The level-up screen (`levelup.gfx`): what the game gives it of the creature being levelled.
//!
//! The movie reuses the character-creation tokens: `CharGenCreature.*` is the creature (its ID,
//! name, attributes and stats, see [`super::charrecord::creature_values`]). Its point pools are
//! the properties `Attributes.34` (attribute points), `35` (skill points), `36` (talent and spell
//! points) and `38` (specialization points), and the level and class are `15` and `27`
//! (verified in the movie's tokens).

use flash::avm::HostValue;
use nwscript::ObjectId;

use super::charrecord::{self, creature_values};
use crate::rules::tables::LEVEL;
use crate::world::World;

/// The token prefix the level-up movie reads the creature from.
pub const CREATURE: &str = "CharGenCreature";

/// The tokens of the level-up screen for creature `id`, with the level-up flag it reads.
pub fn values(world: &mut World, id: ObjectId) -> Vec<(String, HostValue)> {
    let mut out = creature_values(world, id, CREATURE);
    let pending = is_pending(world, id);
    let level_token = format!("{CREATURE}.Attributes.{LEVEL}.Total");
    if let Some((_, value)) = out.iter_mut().find(|(token, _)| *token == level_token) {
        *value = HostValue::Number(f64::from(world.ability_learning_level(id)));
    }
    out.push((
        format!("{CREATURE}.Stats.CanLevelUp"),
        HostValue::Boolean(pending),
    ));
    // The party pool, counted by the movie's NumPartyPoolMembers
    out.extend(charrecord::pool_values(world));
    out
}

/// The answers the level-up movie's `DAExternalCommands` queries need, published as values under
/// `Query.<name>`: for each specialization (a `cla_data` row with PlayerClass 1) its starting ability,
/// whether creature `id` has it (`HasAbility`) and whether its prerequisites are met
/// (`HasAbilityPreRequisites`), and its achievement (`HasAchievement`, the unlocked names).
///
/// The GUI backend answers the FSCommands from these, using the same rules as manual purchases.
pub fn queries(world: &mut World, id: ObjectId) -> Vec<(String, HostValue)> {
    let mut out = Vec::new();
    let Some(classes) = world.twoda("cla_data") else {
        return out;
    };
    let owned = world.creature_ability_list(id);
    for index in 0..classes.row_count() {
        let Some(row) = classes.row(index) else {
            continue;
        };
        if row.int("PlayerClass") != 1 {
            continue;
        }
        let ability = row.int("StartingAbility1");
        let achievement = row.string("Achievement").to_string();
        let has = owned.contains(&ability);
        let met = world.can_learn_ability(id, ability);
        out.push((
            format!("Query.HasAbility.{}.{ability}", id.0),
            HostValue::Boolean(has),
        ));
        out.push((
            format!("Query.HasAbilityPreRequisites.{}.{ability}", id.0),
            HostValue::Boolean(met),
        ));
        if !achievement.is_empty() {
            let unlocked = world.game.achievements.named.contains(&achievement);
            out.push((
                format!("Query.HasAchievement.{achievement}"),
                HostValue::Boolean(unlocked),
            ));
        }
    }
    out
}

/// Whether creature `id` has its level-up flag set (`CanLevelUp`).
pub fn is_pending(world: &mut World, id: ObjectId) -> bool {
    world.game().int(id, "CanLevelUp") != 0
}

/// Set the level-up flag of creature `id`, as a level gain does (`CanLevelUp`, read by the character
/// record and the portraits).
pub fn set_pending(world: &mut World, id: ObjectId, pending: bool) {
    world.game.set_int(id, "CanLevelUp", i32::from(pending));
}

/// The level-up is over for creature `id` (the screen's `GUILevelUp.CharGenEnd`): its `Level` rises by
/// one and the flag is cleared (or the next level-up starts), see [`World::finish_level_up`].
pub fn finish(world: &mut World, id: ObjectId) {
    world.finish_level_up(id);
}

/// Start the level-up of creature `id` (the screen's `GUILevelUp.CharGenStart`): the creation script
/// `sys_chargen` runs its `Chargen Mode : Levelup` branch, which is the one that grants the level's
/// points and runs the autolevel. The mode is the module's local `CHARGEN_MODE` (0 while creating a
/// character), set for the event and cleared after it. Returns false if the script failed.
pub fn start(world: &mut World, id: ObjectId) -> bool {
    let Some(module) = world.module() else {
        return false;
    };
    world.game.set_int(module, "CHARGEN_MODE", 1);
    // sys_chargen stores the event's integer 0 as CHARGEN_MODE (0 creates a character, anything else is the
    // level-up), so the event must carry it: 3 is the integer the movie sends with CharGenStart.
    let ok = world.chargen_event(id, crate::events::EventType::CHARGEN_START, &[3]);
    world.game.set_int(module, "CHARGEN_MODE", 0);
    ok
}

/// The level-up screen's Auto button (`GUILevelUp.AutoLevelUp <creature>`; the movie sends it, then
/// `GUI.HideFullScreenGUI`): the creature's points are spent by event 56 of `sys_chargen`, the autolevel a
/// companion with `SetAutoLevelUp` gets (`World::autolevel_companion`), and the closing screen finishes the
/// level-up. The exe has the message (`AutoLevelUpMessage`, RTTI getter 0x6526c0, name at 0xb07dd8); its handler was
/// not traced, so that the engine answers it with event 56 is GUESSED from the shared name. Held off like the
/// companions' own (`AUTOLEVEL_BUSY`: event 56 sets CanLevelUp itself). Returns false when no level-up is pending.
pub fn auto_level_up(world: &mut World, id: ObjectId) -> bool {
    if world.game().int(id, "CanLevelUp") == 0 {
        return false;
    }
    let busy = world.game.int(id, "AUTOLEVEL_BUSY");
    world.game.set_int(id, "AUTOLEVEL_BUSY", 1);
    let ok = world.chargen_event(id, crate::events::EventType::AUTOLEVEL, &[]);
    world.game.set_int(id, "AUTOLEVEL_BUSY", busy);
    // event 56 clears the flag as it ends a level; the screen's close finishes the level
    world.game.set_int(id, "CanLevelUp", 1);
    ok
}

/// Spend `points` of attribute `attribute` on creature `id` (negative takes them back): the
/// creation script's event 50 (`CHARGEN_ASSIGN_ATTRIBUTES`). The level-up movie sends the same
/// message, and the level-up path of `sys_chargen` is the same script; not verified in the level-up
/// screen yet. Returns false if the script failed.
pub fn assign_attribute(world: &mut World, id: ObjectId, attribute: i32, points: i32) -> bool {
    world.chargen_event(
        id,
        crate::events::EventType::CHARGEN_ASSIGN_ATTRIBUTES,
        &[attribute, points],
    )
}

/// Apply the level-up movie's signed selection through the shared character-creation rules.
pub fn assign_ability(world: &mut World, id: ObjectId, ability: i32, specialization: bool) -> bool {
    world.assign_chargen_ability(id, ability, specialization)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::*;
    use crate::chargen::{POOL_ATTRIBUTES, POOL_SKILLS, POOL_SPECIALIZATION, POOL_TALENTS};
    use crate::events::EventType;
    use crate::rules::tables::{HEALTH, LEVEL, MANA_STAMINA, STRENGTH};

    /// A human warrior hero made by the creation script (race 3, class 1), with the health and stamina
    /// the class row gives. Needs DAO_PATH.
    fn warrior(game: &std::path::Path) -> (World, ObjectId) {
        let (rm, names) = aurora::dao::index_dao_with_names(game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.set_creature_blueprint(hero, "default_hm_noble");
        world.set_player_class(hero, 1, 1);
        world.set_creature_race(hero, 3);
        assert!(world.chargen_event(hero, EventType::CHARGEN_SELECT_RACE, &[0, 3]));
        assert!(world.chargen_event(hero, EventType::CHARGEN_SELECT_CLASS, &[0, 1]));
        world.clear_base(hero, HEALTH);
        world.clear_base(hero, MANA_STAMINA);
        (world, hero)
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn manual_spell_learning_respects_authored_level_and_preserves_points() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (mut world, hero) = warrior(&game);
        // A stale class marker must not let a warrior buy a mage spell, even if
        // another script granted the marker and its normal prerequisites are met.
        world.grant_class_abilities(hero, 2);
        world.rules.set_base(hero, POOL_TALENTS, 3.0);
        assert!(!world.assign_chargen_ability(hero, 200254, false));
        assert_eq!(world.creature_property(hero, POOL_TALENTS, 1), 3.0);
        world.set_player_class(hero, 2, 1);
        world.grant_class_abilities(hero, 2);
        let bolt = 200254;
        let shield = 200255;
        let staff_focus = 200256;

        world.rules.set_base(hero, POOL_TALENTS, 3.0);
        assert!(world.assign_chargen_ability(hero, bolt, false));
        assert!(!world.assign_chargen_ability(hero, shield, false));
        assert_eq!(world.creature_property(hero, POOL_TALENTS, 1), 2.0);
        assert!(!world.creature_ability_list(hero).contains(&shield));

        // The level-up spends level 3's points before the character record is committed.
        world.rules.set_base(hero, LEVEL, 2.0);
        world.set_experience(hero, 4501.0);
        assert!(is_pending(&mut world, hero));
        assert_eq!(world.ability_learning_level(hero), 3.0);
        assert_eq!(world.creature_property(hero, LEVEL, 1), 2.0);
        assert!(assign_ability(&mut world, hero, shield, false));
        assert!(world.creature_ability_list(hero).contains(&shield));
        let points = world.creature_property(hero, POOL_TALENTS, 1);
        assert!(!world.assign_chargen_ability(hero, staff_focus, false));
        assert_eq!(world.creature_property(hero, POOL_TALENTS, 1), points);
        assert!(!world.creature_ability_list(hero).contains(&staff_focus));

        // The movie can still undo a purchase and refund its point.
        assert!(assign_ability(&mut world, hero, -shield, false));
        assert_eq!(world.creature_property(hero, POOL_TALENTS, 1), points + 1.0);
        assert!(!world.creature_ability_list(hero).contains(&shield));
        assert!(world.assign_chargen_ability(hero, shield, false));

        world.rules.set_base(hero, LEVEL, 6.0);
        assert!(world.assign_chargen_ability(hero, staff_focus, false));
        assert!(world.creature_ability_list(hero).contains(&staff_focus));
    }

    /// The level-up of a real hero, from the XP that makes it due to the finished level. The points come
    /// from `cla_data` (warrior: a talent every level, a skill every 3), the purchases are the creation
    /// scripts' events 50 and 51, and finishing raises Level and health (6 per level).
    /// Needs DAO_PATH pointing at a Dragon Age: Origins install.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_warrior_levels_up_from_xp_through_the_scripts() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (mut world, hero) = warrior(&game);
        assert_eq!(
            world.creature_property(hero, HEALTH, 1),
            100.0,
            "a human warrior's health"
        );
        let attributes = world.creature_property(hero, POOL_ATTRIBUTES, 1);
        let talents = world.creature_property(hero, POOL_TALENTS, 1);

        world.set_hero_for_tests(hero);
        // Level 2 at 2001 XP: due, not yet raised; the points are granted.
        world.set_experience(hero, 2001.0);
        assert_eq!(
            world.creature_property(hero, LEVEL, 1),
            1.0,
            "the level waits for the finish"
        );
        assert_eq!(world.game.int(hero, "CanLevelUp"), 1);
        assert_eq!(
            world.creature_property(hero, POOL_ATTRIBUTES, 1),
            attributes + 3.0
        );
        assert_eq!(
            world.creature_property(hero, POOL_TALENTS, 1),
            talents + 1.0
        );

        // The screen's start runs sys_chargen's level-up branch, which only logs (the points are already
        // granted): the pool is unchanged. The purchases are the scripts' own.
        start(&mut world, hero);
        assert_eq!(
            world.creature_property(hero, POOL_ATTRIBUTES, 1),
            attributes + 3.0
        );
        let strength = world.creature_property(hero, STRENGTH, 1);
        assert!(world.chargen_event(hero, EventType::CHARGEN_ASSIGN_ATTRIBUTES, &[STRENGTH, 1]));
        assert_eq!(world.creature_property(hero, STRENGTH, 1), strength + 1.0);
        assert_eq!(
            world.creature_property(hero, POOL_ATTRIBUTES, 1),
            attributes + 2.0
        );
        let ability = 3009;
        assert!(world.chargen_event(hero, EventType::CHARGEN_ASSIGN_ABILITIES, &[ability, 0]));
        assert_eq!(world.creature_property(hero, POOL_TALENTS, 1), talents);
        assert!(world.creature_ability_list(hero).contains(&ability));

        // Finishing raises the level, clears the flag and updates health (HealthPerLevel 6).
        world.finish_level_up(hero);
        assert_eq!(world.creature_property(hero, LEVEL, 1), 2.0);
        assert_eq!(world.game.int(hero, "CanLevelUp"), 0);
        assert_eq!(world.creature_property(hero, HEALTH, 1), 106.0);
        assert_eq!(world.creature_property(hero, POOL_SPECIALIZATION, 1), 0.0);
        // The story so far gained the level-up's snapshot (pass 799): id 100002, level 2, the new total health, the six
        // attributes with the point just put on Strength, and the ability bought
        let [aurora::gff4_write::Value::Struct(snapshot)] = world.game.story.level_ups.as_slice()
        else {
            panic!("one snapshot")
        };
        let int = |label| snapshot.get(label).and_then(crate::save_session::int_of);
        assert_eq!(int(16971), Some(100_002));
        assert_eq!(int(16977), Some(2));
        assert_eq!(int(16980), Some(106));
        let Some(aurora::gff4_write::Value::List(_, attributes)) = snapshot.get(16987) else {
            panic!("attributes")
        };
        assert_eq!(attributes.len(), 6);
        let Some(aurora::gff4_write::Value::List(_, talents)) = snapshot.get(16985) else {
            panic!("talents")
        };
        assert!(talents.contains(&aurora::gff4_write::Value::Uint32(ability as u32)));
    }

    /// The first specialization point comes at level 7 (`exptable` SpecPoint) for the hero, and the
    /// class rates give the talents (every level) and skills (every 3rd) of levels 2 to 7.
    /// Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_hero_gets_the_specialization_point_at_level_seven() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (mut world, hero) = warrior(&game);
        world.set_hero_for_tests(hero);
        let attributes = world.creature_property(hero, POOL_ATTRIBUTES, 1);
        let talents = world.creature_property(hero, POOL_TALENTS, 1);
        let skills = world.creature_property(hero, POOL_SKILLS, 1);

        world.set_experience(hero, 19501.0);
        let mut finished = 0;
        while world.game.int(hero, "CanLevelUp") != 0 {
            world.finish_level_up(hero);
            finished += 1;
        }
        assert_eq!(finished, 6, "levels 2 to 7");
        assert_eq!(world.creature_property(hero, LEVEL, 1), 7.0);
        assert_eq!(world.creature_property(hero, POOL_SPECIALIZATION, 1), 1.0);
        assert_eq!(
            world.creature_property(hero, POOL_ATTRIBUTES, 1),
            attributes + 18.0
        );
        assert_eq!(
            world.creature_property(hero, POOL_TALENTS, 1),
            talents + 6.0
        );
        assert_eq!(world.creature_property(hero, POOL_SKILLS, 1), skills + 2.0);
        assert_eq!(world.creature_property(hero, HEALTH, 1), 136.0);
    }

    /// The second specialization point comes at level 14 (`exptable` SpecPoint 2): the reward code (`addxp`, 0x1675..0x186E)
    /// adds one when the pool is below 2, so a hero who kept the first point holds 2 and one who spent it holds 1. A
    /// companion gets none (`grant_level_points` reads the hero only). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_hero_gets_the_second_specialization_point_at_level_fourteen() {
        for spent in [false, true] {
            let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
            let (mut world, hero) = warrior(&game);
            world.set_hero_for_tests(hero);
            let xp = world.rules.tables().xp_for_level_at(7).expect("level 7") as f32;
            world.set_experience(hero, xp);
            while world.game.int(hero, "CanLevelUp") != 0 {
                world.finish_level_up(hero);
            }
            assert_eq!(world.creature_property(hero, POOL_SPECIALIZATION, 1), 1.0);
            if spent {
                world.rules.set_base(hero, POOL_SPECIALIZATION, 0.0);
            }
            let xp = world.rules.tables().xp_for_level_at(14).expect("level 14") as f32;
            world.set_experience(hero, xp);
            while world.game.int(hero, "CanLevelUp") != 0 {
                world.finish_level_up(hero);
            }
            assert_eq!(world.creature_property(hero, LEVEL, 1), 14.0);
            assert_eq!(
                world.creature_property(hero, POOL_SPECIALIZATION, 1),
                if spent { 1.0 } else { 2.0 },
                "spent the first point: {spent}"
            );
        }
    }

    /// A companion with AutoLevelUp, due to level 2 (its points are granted as the hero's are). Event 56
    /// of sys_chargen (the level-up's end, which calls the `AL:` helper on the object) spends its
    /// attribute points, as the autolevel does. The port runs it where the level becomes due
    /// (`World::autolevel_companion`, test `a_companion_due_for_a_level_is_autoleveled_at_a_kill`); this test
    /// sends the event by hand, which spends the attribute points and leaves Level and CanLevelUp to that
    /// wrapper. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_companion_autolevel_spends_its_attribute_points_at_event_56() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (mut world, _hero) = warrior(&game);
        let mut object =
            crate::world::Object::new(crate::world::object_type::CREATURE, "gen00fl_alistair");
        object.resref = "gen00fl_alistair".to_string();
        let ally = world.insert(object);
        assert!(world.ensure_creature(ally));
        world.set_player_class(ally, 1, 1);
        world.game.set_int(ally, "AutoLevelUp", 1);
        world.set_experience(ally, 2001.0);
        assert_eq!(world.creature_property(ally, POOL_ATTRIBUTES, 1), 3.0);
        assert!(world.chargen_event(ally, EventType(56), &[]));
        assert_eq!(world.creature_property(ally, POOL_ATTRIBUTES, 1), 0.0);
        assert_eq!(
            world.creature_property(ally, LEVEL, 1),
            1.0,
            "event 56 does not raise Level"
        );
    }

    /// The Auto button (pass 681): a hero due for level 2 has the attribute points spent by event 56 and the level
    /// finished by the closing screen. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_auto_button_spends_the_points_and_the_close_finishes_the_level() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (mut world, hero) = warrior(&game);
        world.set_hero_for_tests(hero);
        assert!(!auto_level_up(&mut world, hero), "nothing pending yet");
        world.set_experience(hero, 2001.0);
        let before = world.creature_property(hero, POOL_ATTRIBUTES, 1);
        assert!(before >= 3.0, "the level's 3 points are in the pool");
        assert!(auto_level_up(&mut world, hero));
        assert_eq!(world.creature_property(hero, POOL_ATTRIBUTES, 1), 0.0);
        assert_eq!(world.game.int(hero, "CanLevelUp"), 1, "the close finishes");
        finish(&mut world, hero);
        assert_eq!(world.creature_property(hero, LEVEL, 1), 2.0);
        assert_eq!(world.game.int(hero, "CanLevelUp"), 0);
    }

    /// The character creation's own CHARGEN_START (event 44, mode 0: `sys_chargen`'s create branch at 0x1F17 sets the
    /// starting properties, the attributes to 10 among them) is not sent by the port's creator (pass 681). Sent first,
    /// as the movie sends it (`CharGen.StartScene`, before any selection), it leaves the hero the selections make as
    /// the same hero, so the creator does not need it; sent after the selections it would undo the race's and class's
    /// bonuses, which is why it is not simply added. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_create_mode_start_event_before_the_selections_changes_nothing() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (mut plain, a) = warrior(&game);
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        let b = world.create_fake_pc();
        world.set_creature_blueprint(b, "default_hm_noble");
        world.set_player_class(b, 1, 1);
        world.set_creature_race(b, 3);
        assert!(world.chargen_event(b, EventType::CHARGEN_START, &[0]));
        assert!(world.chargen_event(b, EventType::CHARGEN_SELECT_RACE, &[0, 3]));
        assert!(world.chargen_event(b, EventType::CHARGEN_SELECT_CLASS, &[0, 1]));
        world.clear_base(b, HEALTH);
        world.clear_base(b, MANA_STAMINA);
        let props = |w: &mut World, id| -> Vec<f32> {
            (0..52).map(|p| w.creature_property(id, p, 1)).collect()
        };
        let (with, without) = (props(&mut world, b), props(&mut plain, a));
        let differ: Vec<(usize, f32, f32)> = (0..52)
            .filter(|&p| with[p] != without[p])
            .map(|p| (p, with[p], without[p]))
            .collect();
        assert_eq!(differ, vec![], "property, with START, without");
    }

    /// The tactics rows (pass 590): `sys_chargen` sizes the list by the level and the Combat Tactics ranks the creature
    /// has (event 59, `SetNumTactics`, 0x6D58), and finishing a level-up sends it (`World::size_tactics_for_level`). A
    /// level 7 warrior has the 4 rows of `exptable`; with rank 100110 taken, the next level-up gives 5. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_combat_tactics_rank_grows_the_tactics_list() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (mut world, hero) = warrior(&game);
        world.set_hero_for_tests(hero);
        world.set_experience(hero, 19501.0);
        while world.game.int(hero, "CanLevelUp") != 0 {
            world.finish_level_up(hero);
        }
        assert_eq!(world.creature_property(hero, LEVEL, 1), 7.0);
        assert_eq!(world.ai.tactics(hero).len(), 4, "level 7, no rank");
        assert!(world.creature_property(hero, POOL_SKILLS, 1) >= 1.0);
        assert!(world.chargen_event(hero, EventType::CHARGEN_ASSIGN_ABILITIES, &[100110, 0]));
        world.set_experience(hero, 24501.0);
        world.finish_level_up(hero);
        assert_eq!(world.creature_property(hero, LEVEL, 1), 8.0);
        assert_eq!(world.ai.tactics(hero).len(), 5, "level 8 with rank 1");
    }

    /// Pass 781 (GUESSED rule from `player_core` event 1028): a companion recruited at hero level 5 arrives at level 6 (a plot
    /// companion at hero level 2 to 12 is one above), once; a second recruit changes nothing. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_freshly_recruited_companion_arrives_at_the_heros_level() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (mut world, hero) = warrior(&game);
        world.set_hero_for_tests(hero);
        world.rules.set_base(hero, LEVEL, 5.0);
        let ally = world
            .spawn(
                crate::world::object_type::CREATURE,
                "gen00fl_alistair",
                "",
                crate::ai_sweep::place(0.0),
            )
            .expect("alistair");
        assert!(world.ensure_creature(ally));
        assert_eq!(world.creature_property(ally, LEVEL, 1), 1.0);
        world.scale_new_follower(ally);
        assert_eq!(world.creature_property(ally, LEVEL, 1), 6.0);
        world.rules.set_base(hero, LEVEL, 9.0);
        world.scale_new_follower(ally);
        assert_eq!(world.creature_property(ally, LEVEL, 1), 6.0, "once");
    }

    /// A health base that is SET (a blueprint's, a save's) grows with the level by the class row's `HealthPerLevel` (pass 690):
    /// Alistair's blueprint holds 120, and a level-up left it at 120 for every level. A companion's autolevel then spends
    /// its talent point too: `sys_chargen`'s `AL:` helper asks `IsAbilityAvailable` of a talent it does not own, which is the
    /// prerequisite test of the exe's routine (0x71bef0), and the old owned-only answer refused every one. The first talent of
    /// `ALAlistair` is Shield Bash (617). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_autoleveled_companion_grows_its_health_and_spends_its_talent_point() {
        use crate::rules::tables::EXPERIENCE;
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (mut world, _hero) = warrior(&game);
        let ally = world
            .spawn(
                crate::world::object_type::CREATURE,
                "gen00fl_alistair",
                "",
                crate::ai_sweep::place(0.0),
            )
            .expect("alistair");
        assert!(world.ensure_creature(ally));
        world.game.set_int(ally, "AutoLevelUp", 1);
        let health = world.creature_property(ally, HEALTH, 1);
        assert_eq!(world.creature_property(ally, LEVEL, 1), 1.0);
        world.rules.set_base(ally, EXPERIENCE, 2001.0);
        assert!(world.autolevel_companion(ally));
        assert_eq!(world.creature_property(ally, LEVEL, 1), 2.0);
        assert_eq!(world.creature_property(ally, HEALTH, 1), health + 6.0);
        assert_eq!(world.creature_property(ally, POOL_TALENTS, 1), 0.0);
        assert!(world.creature_ability_list(ally).contains(&617));
        // the routine answers the prerequisites for an ability the creature does not own
        assert!(
            !world.ability_prerequisites_met(ally, 3009),
            "Final Blow needs 3006 and level 12"
        );
        assert!(
            world.ability_prerequisites_met(ally, 617),
            "Shield Bash needs nothing but the class"
        );
    }

    /// A new hero holds the abilities its class starts with, `StartingAbility1` and `StartingAbility2` of `cla_data` (pass
    /// 688): the prerequisite of every talent chain (`PrereqAbility` 4022, 4023, 4020) and, for the rogue, Dirty Fighting
    /// (603), which every real rogue hero of the 21 saves holds beside 4020. The creation granted only the first. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_new_hero_holds_the_starting_abilities_of_its_class() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        for (class, expected) in [(1u32, vec![4022]), (2, vec![4023]), (3, vec![4020, 603])] {
            let (mut world, hero) = warrior(&game);
            world.grant_class_abilities(hero, class);
            let owned = world.creature_ability_list(hero);
            for ability in &expected {
                assert!(
                    owned.contains(ability),
                    "class {class} holds {ability}: {owned:?}"
                );
            }
            // and the prerequisite test of a class talent now passes (Precise Striking 19 needs 4022, Dexterity 10)
            if class == 1 {
                assert!(world.ability_prerequisites_met(hero, 19));
            }
        }
    }
}
