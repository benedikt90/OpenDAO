//! Sound sets and voice-overs: `PlaySoundSet` and `SetSoundSet`, and the voice-over of a
//! conversation line.
//!
//! An object speaks with its sound set. `SetSoundSet` gives it one, which is kept as a value of the
//! object; otherwise the set is the `SoundSet` field of the object's blueprint (a UTC, for a
//! creature). `PlaySoundSet` queues the entry with that set, and the app plays it from the set's
//! table (`media::soundset`). The entry numbers and the voice lines are described there.
//!
//! [`World::queue_line_voice`] queues the voice-over of a conversation line for the app to play as
//! it shows the line. Nothing is queued for the player's lines, for lines marked no-voice in game,
//! or for a line with no talk string.
//!
//! `PlaySoundSet(object, type, chance)` (verified `FUN_006b5740`, see NOTES): the entry is a sound type
//! id, the third argument a probability. `PlaySoundObject`, `StopSoundObject` and
//! `ActivateSoundByTag` have no `COMMAND_` registration in the executable, but the shipped scripts
//! do call them (`tools ncs-census`: PlaySoundObject 8 call sites, StopSoundObject 2, ActivateSoundByTag
//! in 62 scripts). They only record a request; the app plays all three on the area's ambient entries
//! (`ActivateSoundByTag` pass 223, the other two pass 603): a sound object is a `SoundList` entry.

use aurora::filetype;
use aurora::gff3::Gff3;
use nwscript::{FunctionContext, ObjectId, Variable};

use super::funcs_object::object_param;
use super::host::{DaHost, WorldRoutineFn};
use crate::conversation::{Conversation, PLAYER};
use crate::cutscene::SpokenLine;
use crate::game_state::SoundRequest;
use crate::world::World;

/// The routines of this module, by NWScript name.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("PlaySoundSet", play_sound_set),
    ("SetSoundSet", set_sound_set),
];

/// Register every routine in this module with `host`, by name. Registered after the others, so
/// these take the names over.
pub fn register(host: &mut DaHost<'_>) {
    for &(name, routine) in ROUTINES {
        assert!(
            host.register_world_by_name(name, routine),
            "{name} is not in the DA:O table"
        );
    }
}

/// The key of an object's sound set in [`crate::game_state::GameState`], as SetSoundSet sets it.
pub(crate) const SOUND_SET_KEY: &str = "SoundSet";

/// The sound set an object speaks with: the one SetSoundSet gave it, else the `SoundSet` field of
/// its blueprint. Empty when it has neither (or the object does not exist).
pub(crate) fn sound_set_of(world: &World, object: ObjectId) -> String {
    if let Some(Variable::String(set)) = world.game().value(object, SOUND_SET_KEY) {
        return set.clone();
    }
    let Some(resref) = world.object(object).map(|o| o.resref.clone()) else {
        return String::new();
    };
    if resref.is_empty() {
        return String::new();
    }
    let Some(ty) = filetype::from_extension("utc") else {
        return String::new();
    };
    let Ok(data) = world.resources().get(&resref, ty) else {
        return String::new();
    };
    let Ok(gff) = Gff3::parse_expecting(&data, u32::from_be_bytes(*b"UTC ")) else {
        return String::new();
    };
    gff.top()
        .get_string("SoundSet")
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// `PlaySoundSet(object, type, chance)`. Nothing is queued when the object has no sound set. The
/// third argument is the probability that the line plays (0 = the type's `Probability` column of
/// `ss_types`), see [`SoundRequest::PlaySet`].
fn play_sound_set(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), nwscript::Error> {
    let object = object_param(world, ctx, 0).unwrap_or(ObjectId::INVALID);
    let entry = ctx.params[1].as_int()?;
    let chance = ctx.params[2].as_float()?;
    world.queue_sound_set(object, entry, chance);
    Ok(())
}

/// `SetSoundSet(object, set)`: the object speaks with `set` from now on.
fn set_sound_set(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), nwscript::Error> {
    let object = object_param(world, ctx, 0).unwrap_or(ObjectId::INVALID);
    let set = ctx.params[1].as_str()?.to_string();
    world.game.set(object, SOUND_SET_KEY, Variable::String(set));
    Ok(())
}

/// The voice bank and talk string whose sample a conversation line speaks, None for a line that has no voice-over to
/// ask for: a player's line, a line marked no-voice in game, a line with no talk string, a conversation with no bank.
pub fn line_voice(conv: &Conversation, line: usize) -> Option<(&str, u32)> {
    let node = conv.nodes.get(line)?;
    let silent = node.speaker.eq_ignore_ascii_case(PLAYER)
        || node.no_vo_ingame
        || node.text.strref == u32::MAX
        || conv.vo_bank.is_empty();
    (!silent).then_some((conv.vo_bank.as_str(), node.text.strref))
}

impl World {
    /// Queue sound set entry `entry` (a sound type of `ss_types`) of `object` with probability `chance`: what
    /// `PlaySoundSet` does, and what the character creation's voice test (`GUI.TestSoundSet`) asks for. False, with
    /// nothing queued, when the object has no sound set.
    pub fn queue_sound_set(&mut self, object: ObjectId, entry: i32, chance: f32) -> bool {
        let set = sound_set_of(self, object);
        if set.is_empty() {
            return false;
        }
        self.game.sounds.push(SoundRequest::PlaySet {
            object,
            set,
            entry,
            chance,
        });
        true
    }

    /// Pass 784, GUESSED: a party member that newly sees a hostile creature outside combat barks "enemies sighted"
    /// (`ss_types` 8 to 13 and 65, `Probability` 0.3, a 20 s pause between two). The exe's own senders of the entry
    /// routine `0x6b5740` are the script function, the message handler `0x60ba40` and two UI notice handlers
    /// (`0x766040`, `0x7661b0`); none is a perception update, so a shipped script or the unread message sender does
    /// this in the original. The type follows the target's `race_base` row (Animal 5, Beast 6, Darkspawn 7, Dragon 8,
    /// Demons 11); no table names the undead (type 8), so every other race says OTHER (13).
    pub(crate) fn sighted_bark(&mut self, perceiver: ObjectId, other: ObjectId) {
        const PAUSE: std::time::Duration = std::time::Duration::from_secs(20);
        let now = self.now();
        if self.ai.sighted_bark_at.is_some_and(|t| now < t + PAUSE)
            || self.in_combat_mode()
            || self.hostility(perceiver, other) != Some(crate::ai::HOSTILE)
            || self.game.int(other, "Stealth") != 0
            || !self.party_members().contains(&perceiver)
        {
            return;
        }
        let race = self.rules.creatures.get(&other).map_or(0, |c| c.race);
        let entry = match race {
            5 => 11,
            6 => 12,
            7 => 9,
            8 => 10,
            11 => 65,
            _ => 13,
        };
        if self.queue_sound_set(perceiver, entry, 0.0) {
            self.ai.sighted_bark_at = Some(now);
        }
    }

    /// Pass 784, GUESSED: a party member's player-ordered use of a placeable ends well: "task complete" (`ss_types`
    /// 31, `Probability` 0.4). The sender in the original is not among the callers of `0x6b5740`.
    pub(crate) fn task_complete_bark(&mut self, owner: ObjectId, target: ObjectId) {
        let placeable = self
            .object(target)
            .is_some_and(|o| o.object_type & crate::world::object_type::PLACEABLE != 0);
        if placeable && self.party_members().contains(&owner) {
            self.queue_sound_set(owner, 31, 0.0);
        }
    }

    /// Pass 798: the leader acknowledges a player's order. `player_core` answers PLAYER_COMMAND_ADDED (94) with a bark:
    /// the case at 0xFD1 hands `GetEventInteger(0)` and bark class 12 to the chooser at 0x7849, which maps class 12 to
    /// `ss_types` 28 (`EXPLORE START TASK`) and rolls the `commands.gda` row `SoundsetProbability` of the command type
    /// (0.25 for attack, move, use and ability orders, 1.0 for unlock). So the event's integer is the command type (read
    /// from the script's use of it; the exe's sender `0x73cd7a` was not read again), where the port sent 0, a row with no
    /// probability, so the bark never played. GUESSED: the 2 s pause, which keeps a run of clicks from barking in a row.
    pub fn player_command_added(&mut self, lead: ObjectId, command_type: i32) {
        const PAUSE: std::time::Duration = std::time::Duration::from_secs(2);
        let now = self.now();
        if self.ai.command_bark_at.is_some_and(|t| now < t + PAUSE) {
            return;
        }
        self.ai.command_bark_at = Some(now);
        let mut event =
            crate::events::Event::new(crate::events::EventType::PLAYER_COMMAND_ADDED, lead, lead);
        event.set_int(0, command_type);
        self.dispatch(event);
    }

    /// Queue the voice-over of line `line` of `conv`, spoken by `source` (the emitter the app plays
    /// it at). Does nothing for a player's line, a line marked no-voice in game, or a line with no
    /// talk string. A line with no sample in the voice bank plays nothing, without a message.
    pub fn queue_line_voice(&mut self, source: ObjectId, conv: &Conversation, line: usize) {
        let Some((bank, str_ref)) = line_voice(conv, line) else {
            return;
        };
        self.game.sounds.push(SoundRequest::LineVoice {
            source,
            bank: bank.to_string(),
            str_ref,
        });
    }

    /// Queue the voice-over of a cutscene's spoken line (a type 23 track). The sample is named
    /// after the line's talk string in the voice bank the track names, exactly like a
    /// conversation line: 2,612 of the 2,909 spoken lines of the install's cutscenes find it as
    /// `<strref>_m` in their `vobank`. The track's `vo_resref` is the lipsync set (the bank's
    /// name), NOT a sample name. Start its FaceFX at the same track event as the voice. Returns
    /// whether the actor has a FaceFX animation for the statement.
    pub fn queue_spoken_line_voice(&mut self, source: ObjectId, line: &SpokenLine) -> bool {
        let Some((bank, str_ref)) = line.voice() else {
            return false;
        };
        self.game.sounds.push(SoundRequest::LineVoice {
            source,
            bank: bank.to_string(),
            str_ref,
        });
        self.start_face(source, str_ref)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::Line;
    use crate::plot::TalkText;
    use crate::script::host::testing::invoke;
    use crate::world::test_world;

    fn line(speaker: &str, strref: u32) -> Line {
        Line {
            speaker: speaker.to_string(),
            text: TalkText {
                strref,
                text: String::new(),
            },
            ..Default::default()
        }
    }

    fn conversation(lines: Vec<Line>) -> Conversation {
        Conversation {
            roots: vec![0],
            nodes: lines,
            vo_bank: "alistair_main".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn set_sound_set_gives_the_object_its_set_and_play_sound_set_queues_it() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "PlaySoundSet",
                vec![
                    Variable::Object(pc),
                    Variable::Int(1800),
                    Variable::Float(0.5),
                ],
            );
        }
        assert!(
            world.take_sound_requests().is_empty(),
            "an object with no set plays nothing"
        );
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetSoundSet",
                vec![Variable::Object(pc), Variable::String("ss_alistair".into())],
            );
            invoke(
                &mut h,
                "PlaySoundSet",
                vec![
                    Variable::Object(pc),
                    Variable::Int(1800),
                    Variable::Float(0.5),
                ],
            );
        }
        assert_eq!(
            world.take_sound_requests(),
            vec![SoundRequest::PlaySet {
                object: pc,
                set: "ss_alistair".to_string(),
                entry: 1800,
                chance: 0.5,
            }]
        );
    }

    #[test]
    fn a_missing_object_plays_nothing() {
        let mut world = test_world();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "PlaySoundSet",
                vec![
                    Variable::Object(ObjectId::INVALID),
                    Variable::Int(100),
                    Variable::Float(0.0),
                ],
            );
        }
        assert!(world.take_sound_requests().is_empty());
    }

    #[test]
    fn npc_lines_queue_their_voice_and_others_do_not() {
        let mut world = test_world();
        let npc = world.create_fake_pc();
        let mut silent = line("OWNER", 7);
        silent.no_vo_ingame = true;
        let conv = conversation(vec![
            line("OWNER", 234578),
            line(PLAYER, 234570),
            silent,
            line("OWNER", u32::MAX),
        ]);
        for i in 0..conv.nodes.len() {
            world.queue_line_voice(npc, &conv, i);
        }
        assert_eq!(
            world.take_sound_requests(),
            vec![SoundRequest::LineVoice {
                source: npc,
                bank: "alistair_main".to_string(),
                str_ref: 234578,
            }]
        );
    }

    /// Pass 784 (GUESSED rule): a party member that newly sees a hostile outside combat barks "enemies sighted" by the
    /// target's race, then keeps quiet for 20 s; a creature outside the party does not bark.
    #[test]
    fn a_party_member_sighting_a_hostile_barks_once_per_pause() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let foe = world.create_fake_pc();
        world.script.state.cache_group(hero, 7);
        world.script.state.cache_group(foe, 8);
        world.set_group_hostility(7, 8, 1);
        world.set_voice_set(hero, "ss_pc_hm_01");
        world.set_voice_set(foe, "ss_pc_hm_01");
        world.sighted_bark(foe, hero);
        assert!(
            world.take_sound_requests().is_empty(),
            "a foe is not in the party"
        );
        world.ensure_creature(foe);
        world.rules.creatures.get_mut(&foe).unwrap().race = 7;
        world.sighted_bark(hero, foe);
        let asked = world.take_sound_requests();
        assert!(
            matches!(asked[..], [SoundRequest::PlaySet { entry: 9, .. }]),
            "darkspawn: {asked:?}"
        );
        world.sighted_bark(hero, foe);
        assert!(world.take_sound_requests().is_empty(), "the pause holds");
    }

    /// Pass 784 (GUESSED rule): a party member's finished use of a placeable says "task complete" (31).
    #[test]
    fn a_finished_use_of_a_placeable_plays_task_complete() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.set_voice_set(hero, "ss_pc_hm_01");
        let chest = world.insert(crate::world::Object::new(
            crate::world::object_type::PLACEABLE,
            "chest",
        ));
        world.task_complete_bark(hero, hero);
        assert!(
            world.take_sound_requests().is_empty(),
            "a creature is no task"
        );
        world.task_complete_bark(hero, chest);
        let asked = world.take_sound_requests();
        assert!(
            matches!(asked[..], [SoundRequest::PlaySet { entry: 31, .. }]),
            "{asked:?}"
        );
    }

    /// Pass 798: with the order's command type as the event integer, the leader's acknowledgement plays `EXPLORE START TASK`
    /// (28): an unlock order has probability 1.0 in `commands.gda`, an invalid command (type 0) has none. The pause holds.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_order_makes_the_leader_say_start_task() {
        use std::path::PathBuf;
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        world.ensure_module();
        let at = crate::spawn::Placement {
            area: None,
            position: [0.0; 3],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let hero = world
            .spawn(
                crate::world::object_type::CREATURE,
                "gen00fl_alistair",
                "",
                at,
            )
            .expect("spawn");
        world.join_party(hero);
        world.set_voice_set(hero, "ss_pc_hm_01");
        world.take_sound_requests();
        world.player_command_added(hero, 0);
        assert!(
            world.take_sound_requests().is_empty(),
            "type 0 has no probability"
        );
        world.advance_time(5.0);
        world.player_command_added(hero, 24);
        let asked = world.take_sound_requests();
        assert!(
            asked
                .iter()
                .any(|r| matches!(r, SoundRequest::PlaySet { entry: 28, .. })),
            "{asked:?}"
        );
        world.player_command_added(hero, 24);
        assert!(world.take_sound_requests().is_empty(), "the pause holds");
    }

    #[test]
    fn cutscene_lines_queue_their_voice_by_bank_and_talk_string() {
        let mut world = test_world();
        let npc = world.create_fake_pc();
        let mut spoken = SpokenLine {
            vo_resref: "arl100cr_isolde".into(),
            vobank: "arl100cr_isolde".into(),
            text: crate::plot::TalkText {
                strref: 117981,
                text: String::new(),
            },
            ..Default::default()
        };
        world.queue_spoken_line_voice(npc, &spoken);
        spoken.vobank.clear();
        world.queue_spoken_line_voice(npc, &spoken);
        assert_eq!(
            world.take_sound_requests(),
            vec![SoundRequest::LineVoice {
                source: npc,
                bank: "arl100cr_isolde".to_string(),
                str_ref: 117981,
            }]
        );
    }

    #[test]
    fn a_conversation_without_a_voice_bank_queues_nothing() {
        let mut world = test_world();
        let mut conv = conversation(vec![line("OWNER", 5)]);
        conv.vo_bank.clear();
        world.queue_line_voice(ObjectId::INVALID, &conv, 0);
        world.queue_line_voice(ObjectId::INVALID, &conv, 9);
        assert!(world.take_sound_requests().is_empty());
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;
    use crate::world::{object_type, test_world, Object};

    /// The voice test of the character creation: an object with a sound set queues the entry, one without queues nothing.
    #[test]
    fn a_sound_set_entry_is_queued_for_an_object_that_has_a_set() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        assert!(!world.queue_sound_set(hero, 1, 1.0), "no set yet");
        world.set_voice_set(hero, "ss_pc_hm_01");
        assert!(world.queue_sound_set(hero, 1, 1.0));
        assert_eq!(
            world.take_sound_requests(),
            vec![SoundRequest::PlaySet {
                object: hero,
                set: "ss_pc_hm_01".to_string(),
                entry: 1,
                chance: 1.0,
            }]
        );
    }
}
