//! Conversations and the dialogue screen.
//!
//! A conversation starts with the NPC (`start_talk`), and its lines and replies go to the game's
//! dialogue movie: opened (`open_dialogue`), fed a line at a time (`show_line`, `say_current`), and
//! answered by a reply picked on the screen or by its number (`choose`, `dialogue_pointer`,
//! `dialogue_button`, `dialogue_select`), or chosen by the auto choice (`auto_choose`). The camera
//! shots that frame the talk are `converse` and `talk_shot`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use dragonage::conversation::ConversationRunner;
use dragonage::det::HashMap;
use dragonage::guibackend::Message;
use dragonage::plot::TalkText;
use dragonage::screens_backend::floaty::{FloatyMessage, COLOUR_WHITE};
use dragonage::script::funcs_sound::line_voice;
use dragonage::world::{object_type, World};
use flash::avm::HostValue;
use glam::Vec3;
use nwscript::ObjectId;
use viewer::camera::Camera;
use viewer::gui::Fit;

use crate::conversation_camera::{self, AreaSight, ChosenShot, Shot, HEAD_HEIGHT};
use crate::cutscene_play::CutscenePlay;
use crate::gui_manager::{GuiManager, Requests};

use super::{
    Dialogue, LineCutEnd, Play, Scripts, Talk, CONVERSATION_GAME_MODE, DIALOGUE_SCREEN, FAR_RADIUS, FRAME_MS,
    SELECT_RESPONSE, SKIP_DIALOG, SLIDESHOW_SCREEN,
};

/// 0x6fe4a0 starts with seven seconds; a successful voice start sets two instead. The ambient
/// update (0x6ff713) also waits for this speaker's actual sample to finish.
const AMBIENT_LINE_SECONDS: f32 = 7.0;
const VOICED_BARK_MINIMUM: f32 = 2.0;

fn focus_pull_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("ORIGINS_TALK_FOCUS_PULL").as_deref() == Ok("1"))
}

/// The ambient manager admits a new speaker in the party leader's area and within 35 metres
/// (0x6ff388, then the 3D distance comparison at 0x6ff3bf, including equality).
fn in_bark_range(world: &World, speaker: ObjectId) -> bool {
    let Some(leader) = world.party_leader().and_then(|id| world.object(id)) else {
        return false;
    };
    let Some(speaker) = world.object(speaker) else {
        return false;
    };
    // Persistent party members have no owning area. GetArea resolves them to the active area.
    let leader_area = leader.area.or(world.current_area());
    leader_area.is_some()
        && leader_area == speaker.area.or(world.current_area())
        && Vec3::from_array(leader.position).distance(Vec3::from_array(speaker.position)) <= 35.0
}

/// The seconds the conversation ignores a reply click and the continue after the voice's end auto-selected a lone empty
/// reply (`0x68ddd0` stores 1.0 at `this+0x258`; `0x68d050` and `0x68dc10` return while it is above 0).
const REPLY_LOCK_SECONDS: f32 = 1.0;

/// The subtitle setting (`GameOptions.SubtitlesLevel`) that shows ambient lines as text: 2, "dialogue and ambient"
/// (`GameScreens::subtitles_level`; 0 none, 1 dialogue only).
const AMBIENT_SUBTITLES: i32 = 2;

/// A conversation that started on an ambient line (the line's `Ambient` field, 12207, read by `0x7ef660`). The
/// engine gives it to the ambient dialog manager (`0x7f1ef0`): the player leaves it, no conversation screen or game
/// mode comes, and each line is said over its speaker's head for its time, then the next line follows. A line that is
/// not ambient ends it.
pub(super) struct AmbientTalk {
    conv: Rc<dragonage::conversation::Conversation>,
    resref: String,
    npc: ObjectId,
    parties: [ObjectId; 2],
    line: usize,
    left: f32,
    speaker: ObjectId,
}

impl AmbientTalk {
    fn look_pair(&self, world: &World, hero: ObjectId) -> Option<(ObjectId, ObjectId)> {
        let tag = &self.conv.nodes[self.line].listener;
        look_pair(world, hero, self.npc, self.parties, self.speaker, tag)
    }
}

/// Resolve the line's listener from its explicit role/tag or the other dialogue participant.
fn look_pair(
    world: &World,
    hero: ObjectId,
    owner: ObjectId,
    parties: [ObjectId; 2],
    speaker: ObjectId,
    tag: &str,
) -> Option<(ObjectId, ObjectId)> {
    let listener = if tag.eq_ignore_ascii_case(dragonage::conversation::PLAYER) {
        hero
    } else if tag.eq_ignore_ascii_case("OWNER") {
        owner
    } else if tag.is_empty() {
        parties
            .into_iter()
            .find(|&id| id != speaker && id != ObjectId::INVALID)?
    } else {
        world.line_speaker(tag, ObjectId::INVALID)
    };
    (listener != speaker && speaker != ObjectId::INVALID && listener != ObjectId::INVALID)
        .then_some((speaker, listener))
}

/// A `play reply` waiting for its menu. A reply queued while no conversation is open is meant for the next
/// conversation; a reply queued during one is meant for that conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PendingReply {
    pub(super) strref: u32,
}

/// Whether the conversation screen is on the screen: a talk is open and no cutscene plays. A cutscene hides the
/// screen and pauses the talk (its line, its replies and its clock wait); the screen shows again when it ends.
pub(super) fn screen_shown(talk_open: bool, cutscene_playing: bool) -> bool {
    talk_open && !cutscene_playing
}

/// The queued replies a conversation leaves unmatched when it ends. Each one was meant for this conversation (queued
/// during it, or before it began as its next menu's answer), and a head no later menu offers would block every later
/// talk, so all of them are dropped (the caller logs them).
pub(super) fn drop_queued_replies(queue: &mut VecDeque<PendingReply>) -> Vec<u32> {
    queue.drain(..).map(|reply| reply.strref).collect()
}

/// The index, in a menu offering the string references `offered`, of the queued reply to take. Only the head of
/// the queue is considered (the queue keeps its order), and it is taken (popped) only when the menu offers it; a
/// head the menu does not offer stays queued, and the menu is answered automatically.
pub(super) fn queued_reply_index(
    queue: &mut VecDeque<PendingReply>,
    offered: &[u32],
) -> Option<usize> {
    let wanted = queue.front()?.strref;
    let index = offered.iter().position(|&strref| strref == wanted)?;
    queue.pop_front();
    Some(index)
}

/// The exe's test for the voice-end auto-select (`0x68ddd0`): the line has exactly one reply and its text is empty
/// (the reply's id is -1, or the string built from it has length 0).
pub(super) fn lone_empty_reply(reply_texts: &[String]) -> bool {
    matches!(reply_texts, [only] if only.is_empty())
}

/// Consume this graph statement and any earlier cues that only exist in the timeline.
fn consume_cut_statement(
    statements: &mut Vec<(ObjectId, String, u32)>,
    speaker: ObjectId,
    voice: Option<(&str, u32)>,
) -> bool {
    let Some((bank, line)) = voice else {
        return false;
    };
    let Some(index) = statements.iter().position(|(id, cue_bank, cue_line)| {
        *id == speaker && *cue_line == line && cue_bank.eq_ignore_ascii_case(bank)
    }) else {
        return false;
    };
    statements.drain(..=index);
    true
}

fn is_dialogue_description(text: &str) -> bool {
    text.trim().strip_prefix("<desc>").is_some_and(|body| {
        body.split_once("</desc>").is_some_and(|(_, after)| after.trim().is_empty())
    })
}

/// The shipped action and description captions show their text in parentheses.
fn dialogue_caption(text: &str) -> String {
    for (start, end) in [("<act>", "</act>"), ("<desc>", "</desc>")] {
        if let Some(body) = text
            .strip_prefix(start)
            .and_then(|text| text.strip_suffix(end))
        {
            return format!("({body})");
        }
    }
    text.to_string()
}

impl Play {
    /// `BeginSlideshow(resref)`: the talk waits in the queue like a conversation, then runs on the slideshow screen. The
    /// hero stands in for the speaker.
    pub(super) fn begin_slideshow(&mut self, resref: &str) {
        self.log(format_args!("slideshow {resref}"));
        // The script names the dialogue as a resource (`cutscene_slideshow.dlg`); the conversation is looked up by its resref
        let name = resref.strip_suffix(".dlg").unwrap_or(resref);
        let hero = self.hero;
        self.pending_talks
            .push(hero, name.to_string(), [hero, hero], true);
    }

    /// Start the talk `resref`. A slideshow (`BeginSlideshow`) runs the same lines on the slideshow screen, each with its
    /// picture; the hero is its speaker (no creature speaks in it).
    pub(super) fn start_talk(
        &mut self,
        npc: ObjectId,
        resref: &str,
        parties: [ObjectId; 2],
        slideshow: bool,
    ) {
        if dragonage::conversation::talk_log_enabled() {
            println!("[talk] start at frame {}", self.frame);
        }
        if self.talk.is_some() {
            return;
        }
        let Some(conv) = self.world.conversation(resref) else {
            println!("[play] no conversation {resref}");
            return;
        };
        let hero = self.hero;
        self.world.begin_conversation_record();
        let (started, line, replies) = {
            let mut callbacks = Scripts {
                world: &mut self.world,
                area: &self.area,
                npc,
                hero,
            };
            let mut runner = ConversationRunner::new(&conv, &mut callbacks);
            let started = runner
                .start_preferring(preferred_roots(resref, &self.hud_area.resref))
                .is_some();
            if !started {
                runner.end();
            }
            (started, runner.current(), runner.replies())
        };
        if !started {
            println!("[play] conversation {resref} has no line to start at");
            return;
        }
        if let Some(line) = line.filter(|&l| conv.nodes[l].ambient != 0) {
            let speaker = self.world.line_speaker(&conv.nodes[line].speaker, npc);
            if !in_bark_range(&self.world, speaker) {
                return;
            }
            println!("[talk] {resref} is ambient");
            let (speaker, left) = self.ambient_say(&conv, npc, line);
            self.ambient_talks.push(AmbientTalk {
                conv,
                resref: resref.to_string(),
                npc,
                parties,
                line,
                left,
                speaker,
            });
            self.sync_ambient_dialogs();
            return;
        }
        // The two creatures the script named enter the dialogue: their commands are cleared (the exe's enter-dialogue
        // routine), so a walk the hero was on does not run on through the talk. A conversation between two other
        // creatures leaves the hero's order alone.
        for id in parties {
            self.world.enter_dialogue(id);
        }
        // The hero's click orders end with the talk, as its commands do: a scripted attack chain or a click on a hostile
        // does not swing on through the replies (the player cannot click during a talk).
        if parties.contains(&hero) {
            self.attacking = None;
            self.attack_prefix = None;
        }
        let partner = parties
            .into_iter()
            .find(|&id| id != npc && id != ObjectId::INVALID)
            .unwrap_or(npc);
        if npc != partner {
            let at = |w: &World, id| w.object(id).map(|o| o.position);
            if let (Some(a), Some(b)) = (at(&self.world, partner), at(&self.world, npc)) {
                let toward = [b[0] - a[0], b[1] - a[1], 0.0];
                self.world.face_direction(partner, toward);
                self.world.face_direction(npc, toward.map(|c| -c));
            }
        }
        self.talk = Some(Talk {
            conv,
            npc,
            partner,
            line,
            replies,
            held_expression: None,
            shot: None,
            revert_speaker: None,
            slideshow,
            dof: None,
            focus_pull: conversation_camera::FocusPull::default(),
            focus_pull_allowed: true,
            camera: String::new(),
            shot_camera: String::new(),
            authored: None,
            fixed_shot: None,
            held_cut: None,
            cut_statements: Vec::new(),
            staged_partner: None,
            stage_headtracks: Vec::new(),
            stage_poses: HashMap::default(),
            later_shots: Vec::new(),
            line_clock: 0.0,
            line_in_progress: false,
            cut_end: None,
        });
        self.world.set_talk_participants(parties);
        self.open_dialogue(if slideshow {
            SLIDESHOW_SCREEN
        } else {
            DIALOGUE_SCREEN
        });
        self.say_current();
    }

    /// The line's listener (`Listener`, 12203, 1,440 lines) turns to face the speaker when the line starts. GUESSED
    /// from the field's use: the exe's ambient manager reads it (audit-dialogue-progression-audio.md 1.9) but the
    /// turn itself was not traced. The hero is not turned (the talk start already faces it to the NPC), and a listener
    /// that is the speaker, or whose tag names no creature, is left alone.
    fn face_line_listener(&mut self, speaker: ObjectId, listener: &str, npc: ObjectId) {
        if listener.is_empty() || listener.eq_ignore_ascii_case(dragonage::conversation::PLAYER) {
            return;
        }
        let listener = if listener.eq_ignore_ascii_case("OWNER") {
            npc
        } else {
            self.world.line_speaker(listener, ObjectId::INVALID)
        };
        if listener == speaker || listener == self.hero {
            return;
        }
        let at = |w: &World, id| w.object(id).map(|o| o.position);
        if let (Some(from), Some(to)) = (at(&self.world, listener), at(&self.world, speaker)) {
            self.world
                .face_direction(listener, [to[0] - from[0], to[1] - from[1], 0.0]);
        }
    }

    fn reset_line_animation(&mut self, speaker: ObjectId) {
        if self
            .acting
            .get(&speaker)
            .is_some_and(|action| action.dialogue)
        {
            self.acting.remove(&speaker);
        }
    }

    fn start_line_animation(&mut self, speaker: ObjectId, id: Option<i32>) {
        let Some(id) = id else { return };
        let Some(actor) = self.tracked.iter().find(|actor| actor.object == speaker) else {
            return;
        };
        let gesture = self.anim.dialogue_gesture(&actor.trees, id);
        if gesture.clips.is_empty() && gesture.looping.is_none() {
            self.reset_line_animation(speaker);
            return;
        }
        let mut action = super::Acting::new(
            self.elapsed,
            gesture.clips.into_iter().map(|clip| (clip, 1.0)).collect(),
        );
        action.dialogue = true;
        action.after = gesture.looping;
        self.act(speaker, action);
    }

    /// Say an ambient line over its speaker's head (the manager's floaty, `0x6fe4a0`: style 3, white).
    fn ambient_say(
        &mut self,
        conv: &dragonage::conversation::Conversation,
        npc: ObjectId,
        line: usize,
    ) -> (ObjectId, f32) {
        let node = &conv.nodes[line];
        let speaker = self.world.line_speaker(&node.speaker, npc);
        self.start_line_animation(speaker, node.animation);
        let voiced = line_voice(conv, line);
        let sample = voiced.and_then(|(bank, str_ref)| {
            self.audio
                .as_mut()?
                .play_bark(&self.world, speaker, bank, str_ref)
        });
        let minimum = if sample.is_some() {
            VOICED_BARK_MINIMUM
        } else {
            AMBIENT_LINE_SECONDS
        };
        if voiced.is_some() {
            self.world.start_line_face(speaker, conv, line);
        }
        let text = self.line_text(&node.text.clone());
        if text.is_empty() {
            return (speaker, minimum);
        }
        println!(
            "[talk] (ambient) {}: {text}",
            self.world.object_name_text(speaker)
        );

        // The bark's text is its subtitle: the player's setting shows it at level 2 only (the voice plays either way)
        if self.subtitles_level() < AMBIENT_SUBTITLES {
            return (speaker, minimum);
        }
        let Some(hud) = self.hud.as_mut() else {
            return (speaker, minimum);
        };
        let message = FloatyMessage {
            object: speaker,
            text,
            style: 3,
            colour: COLOUR_WHITE,
            duration: sample.unwrap_or_default().max(minimum),
        };
        if let Err(e) = self.floaties.message(hud, &message) {
            self.log(format_args!("ambient line not shown: {e:#}"));
        }
        (speaker, minimum)
    }

    /// The player's subtitle setting now (`GameOptions.SubtitlesLevel`): the Options screen's, else the config file's.
    fn subtitles_level(&self) -> i32 {
        self.game_screens
            .as_ref()
            .map_or_else(crate::options_file::saved_subtitles, |g| {
                g.subtitles_level()
            })
    }

    /// Run the ambient conversations on: a line whose time is up gives way to the first line it leads to (a player line
    /// in between is passed through), and the talk ends at a line that is not ambient or at the last line.
    pub(super) fn ambient_frame(&mut self, dt: f32) {
        self.restart_saved_ambient_talks();
        self.ambient_frame_inner(dt);
        let staged = self.talk.as_ref().into_iter().flat_map(|talk| {
            talk.stage_headtracks
                .iter()
                .filter_map(move |&(actor, target, start, stop)| {
                    (talk.line_clock >= start && talk.line_clock < stop).then_some((actor, target))
                })
        });
        self.ambient_look.advance_targets(
            &self.world,
            self.ambient_talks
                .iter()
                .filter_map(|talk| talk.look_pair(&self.world, self.hero))
                .flat_map(|(speaker, listener)| [(speaker, listener), (listener, speaker)])
                .chain(staged),
            dt,
        );
        // Cutscene-owned poses are excluded from the fallback by pose_models.
        let target = self.talk.as_ref().and_then(|talk| {
            let line = talk.conv.nodes.get(talk.line?)?;
            let speaker = if line.is_reply {
                self.hero
            } else {
                self.world.line_speaker(&line.speaker, talk.npc)
            };
            let listener_tag = if line.is_reply { "OWNER" } else { &line.listener };
            look_pair(
                &self.world,
                self.hero,
                talk.npc,
                [talk.partner, talk.npc],
                speaker,
                listener_tag,
            )
        });
        let explicit: std::collections::HashSet<_> = self
            .talk
            .as_ref()
            .into_iter()
            .flat_map(|talk| {
                talk.stage_headtracks
                    .iter()
                    .filter_map(move |&(actor, _, start, stop)| {
                        (talk.line_clock >= start && talk.line_clock < stop).then_some(actor)
                    })
            })
            .collect();
        if std::env::var_os("ORIGINS_EYE_DEBUG").is_some() && self.frame % 120 == 0 {
            if let Some(talk) = self.talk.as_ref() {
                for &(actor, target, start, stop) in &talk.stage_headtracks {
                    if talk.line_clock >= start && talk.line_clock < stop {
                        let tag = |id| self.world.object(id).map_or("?", |o| o.tag.as_str());
                        eprintln!(
                            "[eye-track] actor {:?} {} target {:?} {}",
                            actor,
                            tag(actor),
                            target,
                            tag(target)
                        );
                    }
                }
            }
            eprintln!(
                "[eye-pair] frame {} target {:?} explicit {:?} cutscene {}",
                self.frame,
                target,
                explicit,
                self.cutscene.is_some()
            );
        }
        for &actor in &explicit {
            self.dialogue_look.clear_actor(actor);
        }
        let heights = self
            .tracked
            .iter()
            .filter_map(|t| t.height.map(|h| (t.object, h)))
            .collect();
        self.dialogue_look.advance_targets_with_heights(
            &self.world,
            target
                .into_iter()
                .flat_map(|(speaker, listener)| [(speaker, listener), (listener, speaker)])
                .filter(|(actor, _)| !explicit.contains(actor)),
            &heights,
            dt,
        );
        self.sync_ambient_dialogs();
    }

    /// Keep the native save's ambient dialogue records current, including a bark that
    /// starts after this frame's ambient updates and before the next autosave.
    fn sync_ambient_dialogs(&mut self) {
        let live = self
            .ambient_talks
            .iter()
            .map(|t| dragonage::save_story_so_far::AmbientDialog {
                owner: t.npc,
                speaker: t.speaker,
                resref: t.resref.clone(),
                strref: t.conv.nodes[t.line].text.strref,
            })
            .collect();
        self.world.set_ambient_dialogs(live);
    }

    /// The ambient conversations a load restored start again at their saved line (pass 799, GUESSED: the exe's restart of
    /// the manager's queue is not traced; the line is found by its talk string among the dialog's ambient lines).
    fn restart_saved_ambient_talks(&mut self) {
        for saved in self.world.take_saved_ambient_dialogs() {
            let Some(conv) = self.world.conversation(&saved.resref) else {
                continue;
            };
            let Some(line) = conv
                .nodes
                .iter()
                .position(|n| n.ambient != 0 && n.text.strref == saved.strref)
            else {
                continue;
            };
            let (speaker, left) = self.ambient_say(&conv, saved.owner, line);
            self.ambient_talks.push(AmbientTalk {
                conv,
                resref: saved.resref,
                npc: saved.owner,
                parties: [self.hero, saved.owner],
                line,
                left,
                speaker,
            });
        }
    }

    fn ambient_frame_inner(&mut self, dt: f32) {
        // ClearAmbientDialogs (0x6510f0) ends the ambient conversations of the creature it names, or all of them
        for who in self.world.take_ambient_clears() {
            let audio = &mut self.audio;
            self.ambient_talks.retain(|t| {
                let keep = who != ObjectId::INVALID && t.npc != who;
                if !keep {
                    if let Some(audio) = audio {
                        audio.stop_bark(t.speaker);
                    }
                }
                keep
            });
        }
        let hero = self.hero;
        let mut i = 0;
        while i < self.ambient_talks.len() {
            let talk = &mut self.ambient_talks[i];
            talk.left -= dt;
            if talk.left > 0.0
                || self
                    .audio
                    .as_ref()
                    .is_some_and(|a| a.bark_playing(talk.speaker))
            {
                i += 1;
                continue;
            }
            let (conv, npc, from) = (talk.conv.clone(), talk.npc, talk.line);
            if conv.nodes[from].revert_anim {
                let speaker = talk.speaker;
                self.reset_line_animation(speaker);
            }
            self.world.set_dialog_ambient(true);
            let next = {
                let mut callbacks = Scripts {
                    world: &mut self.world,
                    area: &self.area,
                    npc,
                    hero,
                };
                let mut runner = ConversationRunner::resume(&conv, &mut callbacks, from);
                let next = runner
                    .replies()
                    .first()
                    .copied()
                    .and_then(|to| runner.choose(to).ok())
                    .and_then(|()| runner.current())
                    .filter(|&l| l != from && conv.nodes[l].ambient != 0);
                if next.is_none() {
                    runner.end();
                }
                next
            };
            self.world.set_dialog_ambient(false);
            match next {
                Some(line) => {
                    let (speaker, left) = self.ambient_say(&conv, npc, line);
                    let talk = &mut self.ambient_talks[i];
                    talk.line = line;
                    talk.speaker = speaker;
                    talk.left = left;
                    i += 1;
                }
                None => {
                    self.ambient_talks.remove(i);
                }
            }
        }
    }

    /// Open the conversation screen for the talk: the screen is made once, and pushed for each talk.
    pub(super) fn open_dialogue(&mut self, screen: &str) {
        if self.dialogue.is_none() {
            let requests = Rc::new(RefCell::new(Requests::default()));
            match GuiManager::new(self.rm.clone(), &[], requests) {
                Ok(screens) => {
                    self.dialogue = Some(Dialogue {
                        screens,
                        seen: 0,
                        shown: 0,
                        continues: false,
                        pressed: false,
                        serial: 0,
                    });
                }
                Err(e) => {
                    self.log(format_args!(
                        "no dialogue screen, the lines go to the console: {e:#}"
                    ));
                    return;
                }
            }
        }
        let Some(dialogue) = self.dialogue.as_mut() else {
            return;
        };
        if let Err(e) = dialogue.screens.push(screen) {
            eprintln!("error: {e:#}");
            self.dialogue = None;
        }
        if let Some(dialogue) = self.dialogue.as_mut() {
            // The root frame of the movie sets its scene class, and the scene starts only after
            // that frame: run one frame, then start the scene again.
            dialogue.screens.update(FRAME_MS);
            dialogue.screens.restart_top_scene();
            dialogue.seen = 0;
            dialogue.shown = 0;
            dialogue.continues = false;
            // The movie registers the token observers of a conversation when the game mode
            // becomes its conversation mode (ChangeGameModes, mode 4). Without the mode, no
            // line or response is ever pushed to it.
            dialogue.screens.set_value(
                "GameModeController.CurrentGameMode",
                HostValue::Number(CONVERSATION_GAME_MODE),
            );
            // `show_line` sets HasVO and publishes replies when the line finishes.
            dialogue
                .screens
                .set_value("Conversation.HasVO", HostValue::Boolean(false));
        }
    }

    pub(super) fn dialogue_line_in_progress(&self) -> bool {
        self.talk.as_ref().is_some_and(|talk| talk.line_in_progress)
    }

    /// The authored camera of a line cut's shot: its camera place carried with its stage's `actor1` and `actor2` places
    /// (`conversation_camera::authored`). None when the shot has no `JumpToCamera` or its stage does not load.
    fn load_authored(
        &self,
        shot: &dragonage::cutscene::LineShot,
    ) -> Option<conversation_camera::Authored> {
        let place = shot.place.as_ref()?;
        let stage = aurora::filetype::from_extension("stg")
            .and_then(|ty| self.rm.get(&place.stage, ty).ok())
            .and_then(|data| dragonage::cutscene::Stage::parse(&data).ok())?;
        conversation_camera::authored(place, &stage, &shot.camera)
    }

    /// Take the shots a line's cut switches to as the line plays (`Line::later_shots`): the stage camera and the depth of
    /// field of the camera the cut's next `MakeActiveCamera` names, when the line's clock reaches its start.
    fn advance_line_shots(&mut self, dt: f32) {
        let Some(talk) = self.talk.as_mut() else {
            return;
        };
        talk.line_clock += dt;
        let cut_end = talk.cut_end;
        let cut_over = match cut_end {
            Some(LineCutEnd::Embedded(end)) => talk.line_clock >= end,
            Some(LineCutEnd::Playback) => self.world.game().cutscene.is_none(),
            None => false,
        };
        let due = due_shots(&mut talk.later_shots, talk.line_clock);
        for shot in due {
            println!(
                "[talk] line cut shot at {:.1} s: stage camera {}, depth of field {:?}",
                self.talk.as_ref().map_or(0.0, |t| t.line_clock),
                shot.camera,
                shot.dof
            );
            let authored = self.load_authored(&shot);
            let Some(talk) = self.talk.as_mut() else {
                return;
            };
            if !shot.camera.is_empty() {
                talk.camera = shot.camera;
                talk.authored = authored.or(talk.authored.take());
            }
            talk.focus_pull.reset();
            talk.focus_pull_allowed = false;
            talk.dof = shot.dof;
        }
        // The cut's end (`0x7cd290`, the exe's cutscene branch of `0x68ddd0`, which stores the 1 s lock at `0x68e065`):
        // a lone empty reply is taken then. The cut's voice-over holds the end like it holds a cutscene's.
        if cut_over && !self.audio.as_ref().is_some_and(|audio| audio.line_voice_playing()) {
            if let Some(talk) = self.talk.as_mut() {
                talk.cut_end = None;
            }
            if matches!(cut_end, Some(LineCutEnd::Playback)) {
                self.finish_spoken_line();
            } else if !self.dialogue_line_in_progress() {
                self.select_lone_empty_reply();
            }
        }
    }

    /// Whether the conversation's 1 s input lock is on (`Play::reply_lock`): a reply click (`0x68d050`) or the continue
    /// action (`0x68dc10`) returns at once while the exe's timer `+0x258` is above 0, so `what` is dropped.
    fn reply_locked(&self, what: &str) -> bool {
        let locked = self.reply_lock > 0.0 && self.talk.is_some();
        if locked && dragonage::conversation::talk_log_enabled() {
            println!(
                "[talk] {what} is ignored: the input lock of {:.2} s is on",
                self.reply_lock
            );
        }
        locked
    }

    /// Whether the conversation screen is open for the talk.
    pub(super) fn dialogue_open(&self) -> bool {
        self.talk.is_some() && self.dialogue.as_ref().is_some_and(|d| d.screens.has_open())
    }

    /// Whether the conversation screen is drawn and takes the input: open, and no cutscene plays (see [`screen_shown`]).
    pub(super) fn dialogue_shown(&self) -> bool {
        screen_shown(
            self.dialogue_open(),
            self.cutscene.is_some() || self.world.game().cutscene.is_some(),
        )
    }

    /// Close the conversation screen, and the talk with it.
    pub(super) fn close_dialogue(&mut self) {
        if let Some(dialogue) = self.dialogue.as_mut() {
            while dialogue.screens.hide_top() {}
        }
    }

    /// The text of a talk line: its own text, or the talk table's string when it has none.
    pub(super) fn line_text(&mut self, text: &TalkText) -> String {
        if text.text.is_empty() {
            self.world
                .string_table_text(text.strref as i32)
                .unwrap_or_default()
        } else {
            text.text.clone()
        }
    }

    /// Give the conversation screen the current line and its responses. A line whose replies are
    /// all the NPC's own next lines has no responses: the screen shows a continue button instead,
    /// and its SelectResponse 0 takes the first reply.
    fn show_line(&mut self, finishing: bool) {
        let (conv, current, reply_ids, ready) = {
            let Some(talk) = self.talk.as_ref() else {
                return;
            };
            let Some(current) = talk.line else {
                return;
            };
            let ready = !talk.line_in_progress;
            let replies = if ready { talk.replies.clone() } else { Vec::new() };
            (Rc::clone(&talk.conv), current, replies, ready)
        };
        let caption = self.line_text(&conv.nodes[current].text);
        let description = is_dialogue_description(&caption);
        let line = dialogue_caption(&caption);
        let subtitles = self.subtitles_level();
        // The slideshow's picture: the line's texture (the movie's `Conversation.Picture`). The picture is fed, and the
        // movie's `LoadImageWithCallback` draws it (pass 606: `slide_a.png` and `slide_b.png` of `end_slides`).
        let picture = self
            .talk
            .as_ref()
            .filter(|t| t.slideshow)
            .and_then(|t| t.line.map(|l| t.conv.nodes[l].slide_show_texture.clone()));
        let mut responses: Vec<(String, i32)> =
            if reply_ids.iter().all(|&r| !conv.nodes[r].is_reply) {
                Vec::new()
            } else {
                reply_ids
                    .iter()
                    .map(|&r| {
                        let reply = &conv.nodes[r];
                        let text = dialogue_caption(&self.line_text(&reply.text));
                        // The native builder (0x690810) adds the localized label only to a nonempty line.
                        if reply.icon > 0 && !text.is_empty() {
                            let icon = reply.icon as i32;
                            let label = dragonage::script::funcs_m2da::dialogue_icon_label(
                                &mut self.world,
                                icon,
                            );
                            (format!("({label}) {text}"), icon)
                        } else {
                            (text, 0)
                        }
                    })
                    .collect()
            };
        if let [(text, _)] = responses.as_mut_slice() {
            if description && text.is_empty() {
                *text = self
                    .world
                    .string_table_text(181_162)
                    .unwrap_or_else(|| "(Continue.)".into());
            }
        }
        let Some(dialogue) = self.dialogue.as_mut() else {
            return;
        };
        dialogue.serial += 1;
        dialogue.pressed = false;
        let screens = &mut dialogue.screens;
        screens.set_value("Conversation.HasVO", HostValue::Boolean(!ready));
        screens.set_value(
            "ClientOptions.GameOptions.SubtitlesLevel",
            HostValue::Number(f64::from(subtitles)),
        );
        screens.set_value("Conversation.NPCLine", HostValue::String(line.as_str().into()));
        // The caption token can be unchanged. Refresh it now instead of using the movie's
        // OnNPCLineFinished timer, which delays the caption after the response page appears.
        if finishing && subtitles == 0 {
            // Start at the movie's refresh pose so the caption is readable with the replies.
            if let Some(vm) = screens.vm_of(DIALOGUE_SCREEN) {
                use flash::avm::Value;
                if let Ok(Value::Object(conversation)) = vm.get_variable("Conversation") {
                    let _ = vm.set_member(conversation, "m_bPlayMainTextIntro", Value::Boolean(false));
                    let _ = vm.call_method(conversation, "UpdateMainText", &[Value::String(line.into())]);
                }
            } else {
                screens.refresh_observers(SLIDESHOW_SCREEN, "Conversation.NPCLine");
            }
        }
        if let Some(picture) = picture {
            screens.set_value("Conversation.Picture", HostValue::String(picture.into()));
        }
        screens.set_conversation_responses(&responses, dialogue.shown, dialogue.serial, ready);
        if finishing && ready {
            screens.reveal_finished_conversation_responses();
        }
        dialogue.shown = responses.len();
        dialogue.continues = ready
            && (responses.is_empty() || (responses.len() == 1 && responses[0].0.is_empty()));
    }

    /// The screen sent a SelectResponse: the reply with that index, or the end of the talk when
    /// there are no replies left.
    pub(super) fn response_from_screen(&mut self, index: usize) {
        if self.dialogue_line_in_progress() || self.reply_locked("a reply click") {
            return;
        }
        let at_end = self.talk.as_ref().is_some_and(|t| t.replies.is_empty());
        if at_end {
            self.end_talk();
        } else {
            self.choose(index);
        }
    }

    /// A pointer event for the conversation screen at window pixel `at`: a press (Some(true)), a
    /// release (Some(false)), or a move (None).
    pub(super) fn dialogue_pointer(&mut self, at: (f64, f64), press: Option<bool>) {
        if self.dialogue_line_in_progress() {
            return;
        }
        let Some(dialogue) = self.dialogue.as_mut() else {
            return;
        };
        let Some(stage) = dialogue.screens.top_stage() else {
            return;
        };
        let (x, y) = Fit::new(stage, self.size).to_stage(at.0, at.1);
        let Some(player) = dialogue.screens.top() else {
            return;
        };
        match press {
            Some(true) => player.mouse_down(x, y),
            Some(false) => player.mouse_up(x, y),
            None => player.mouse_move(x, y),
        }
    }

    /// A left button press (true) or release (false) at window pixel `at` on the conversation
    /// screen. On a line with no responses the release is the Select action, which goes on to the
    /// next line: the screen has nothing else to click.
    pub(super) fn dialogue_button(&mut self, at: (f64, f64), pressed: bool) {
        if self.dialogue_line_in_progress() {
            return;
        }
        let Some(dialogue) = self.dialogue.as_mut() else {
            return;
        };
        let was_pressed = std::mem::replace(&mut dialogue.pressed, pressed);
        if !pressed && !was_pressed {
            return;
        }
        self.dialogue_pointer(at, Some(pressed));
        if !pressed && self.dialogue.as_ref().is_some_and(|d| d.continues) {
            self.dialogue_select();
        }
    }

    /// Queue the answer to a waiting `reply STRREF` when the menu on screen offers it: the reply's index among the
    /// menu's replies is chosen, and the request is done. True when an answer was queued this frame.
    pub(super) fn take_pending_reply(&mut self) -> bool {
        if self.dialogue_line_in_progress() || self.cinematic_active() {
            return false;
        }
        let Some(talk) = self.talk.as_ref() else {
            return false;
        };
        let offered: Vec<u32> = talk
            .replies
            .iter()
            .map(|&line| talk.conv.nodes[line].text.strref)
            .collect();
        if dragonage::conversation::talk_log_enabled() && !self.pending_replies.is_empty() {
            println!(
                "[queue] head {:?} of {:?}; the menu offers {:?}",
                self.pending_replies.front(),
                self.pending_replies,
                offered
            );
        }
        let Some(index) = queued_reply_index(&mut self.pending_replies, &offered) else {
            return false;
        };
        self.auto_clock = 0.0;
        self.choices.push_back(index);
        true
    }

    /// The `auto` policy (see [`Op::Auto`]): with a talk open, answer with its first reply, or
    /// continue a line that has none, once a second. Lines are read at the pace of the clock.
    pub(super) fn auto_choose(&mut self, dt: f32) {
        if let Some(left) = self.auto_again {
            let left = left - dt;
            if left <= 0.0 {
                self.auto_again = None;
                if let Some(goal) = self.auto_goal {
                    self.walk_to(goal);
                }
            } else {
                self.auto_again = Some(left);
            }
        }
        // The second is counted from the end of the line's voice-over, not from its start
        if self.dialogue_line_in_progress() {
            self.auto_clock = 0.0;
            return;
        }
        let Some(talk) = self.talk.as_ref() else {
            self.auto_clock = 0.0;
            return;
        };
        self.auto_clock += dt;
        if self.auto_clock < 1.0 {
            return;
        }
        // A line with a reply (one empty reply included) takes its first reply; a line with no reply at all goes on
        // with the screen's continue button (or Select). The Taig scout's last line (one empty reply) was once sent to
        // the continue button because choosing that reply stalled the hero; that case is not re-checked yet (round 82).
        if self.reply_lock > 0.0 {
            return;
        }
        let continues = self.dialogue.as_ref().is_some_and(|d| d.continues);
        self.auto_clock = 0.0;
        if continues || talk.replies.is_empty() {
            self.dialogue_select();
        } else {
            self.choices.push_back(0);
        }
    }

    pub(super) fn dialogue_select(&mut self) {
        if self.dialogue_line_in_progress() || self.reply_locked("the continue") {
            return;
        }
        // A line with a reply to take (one empty reply counts) is answered by that reply. The movie's continue button
        // only shows a lone empty reply when it has responses (its HasResponses is false for one), so it stalls the
        // talk: Teagan's line at the mill ("Isolde, can you excuse us", the reply strref 121127) waited for a click.
        if self.talk.as_ref().is_some_and(|t| !t.replies.is_empty()) {
            self.choices.push_back(0);
            return;
        }
        // The slideshow movie has no continue button: any key or click sends its `SkipDialogMessage`, which past the
        // last line ends the talk (the exe's handler is not decoded)
        if self.talk.as_ref().is_some_and(|t| t.slideshow) {
            self.end_talk();
            return;
        }
        let Some(dialogue) = self.dialogue.as_mut() else {
            return;
        };
        if dialogue.continues {
            dialogue
                .screens
                .call_top("Conversation.ContinueButtonAction", &[]);
        } else {
            dialogue
                .screens
                .call_top("FocusManager.OnAction", &["Select"]);
        }
    }

    /// Take the line's lone empty reply at once and arm the 1 s input lock (`0x68d020(0)`, `this+0x258`), as the exe's update
    /// does when a voice ends or a line cut is over. False when the line does not end in one empty reply.
    fn select_lone_empty_reply(&mut self) -> bool {
        // A spoken line can select an empty reply when it finishes. An authored description
        // stays on screen for Continue, as in the proprietor's refusal.
        if let Some(caption) = self
            .talk
            .as_ref()
            .and_then(|talk| talk.line.map(|line| talk.conv.nodes[line].text.clone()))
        {
            if is_dialogue_description(&self.line_text(&caption)) {
                return false;
            }
        }
        // (the exe's list holds the player's replies; the NPC lines that follow a line are not in it)
        let reply_texts: Vec<Option<TalkText>> = self.talk.as_ref().map_or_else(Vec::new, |t| {
            t.replies
                .iter()
                .map(|&r| {
                    Some(&t.conv.nodes[r])
                        .filter(|n| n.is_reply)
                        .map(|n| n.text.clone())
                })
                .collect()
        });
        let reply_texts: Vec<String> = reply_texts
            .iter()
            .map(|t| {
                t.as_ref()
                    .map_or_else(|| "(next line)".into(), |t| self.line_text(t))
            })
            .collect();
        if !lone_empty_reply(&reply_texts) {
            return false;
        }
        self.choices.push_back(0);
        self.reply_lock = REPLY_LOCK_SECONDS;
        true
    }

    /// Retain the shot and note the authored statements that can account for subsequent
    /// uncut dialogue nodes. Those nodes still run their graph actions and offer their replies.
    pub(super) fn hold_line_cut(&mut self, ended: CutscenePlay, skipped: bool) {
        let Some(talk) = self.talk.as_mut() else {
            return;
        };
        if matches!(talk.cut_end, Some(LineCutEnd::Playback)) {
            talk.cut_statements = ended.dialogue_statements(skipped);
            if let Some(line) = talk.line {
                let speaker = self.world.line_speaker(&talk.conv.nodes[line].speaker, talk.npc);
                consume_cut_statement(&mut talk.cut_statements, speaker, line_voice(&talk.conv, line));
            }
        }
        talk.held_cut = ended.has_camera().then_some(ended);
    }

    /// Continue through the graph nodes already spoken within the preceding cut, preserving its
    /// pose, camera and attachments until the player chooses or a new statement takes over.
    fn show_staged_statement(&mut self, line: usize) -> bool {
        let Some(talk) = self.talk.as_mut() else {
            return false;
        };
        let node = &talk.conv.nodes[line];
        let speaker = self.world.line_speaker(&node.speaker, talk.npc);
        let covered = !node.is_reply && node.cut_resref.is_empty()
            && consume_cut_statement(&mut talk.cut_statements, speaker, line_voice(&talk.conv, line));
        if !covered {
            talk.cut_statements.clear();
            return false;
        }
        talk.cut_end = None;
        talk.later_shots.clear();
        talk.line_in_progress = true;
        let name_ref = self.world.object(speaker).map_or(0, |o| o.loc_name.str_ref);
        self.world.record_conversation_line(name_ref, node.text.strref, false);
        self.finish_spoken_line();
        true
    }

    /// Publish the response page after speech, or keep the native automatic transition
    /// for a line whose only reply is empty.
    fn finish_spoken_line(&mut self) {
        let Some(talk) = self.talk.as_mut() else {
            return;
        };
        if let Some(face) = talk.held_expression.take() {
            self.world.stop_line_face(&face);
        }
        if let Some(cut) = talk.held_cut.as_mut() {
            cut.stop_spoken_faces(&mut self.world);
        }
        if !std::mem::take(&mut talk.line_in_progress) {
            return;
        }
        if let Some(dialogue) = self.dialogue.as_mut() {
            dialogue.seen = dialogue.screens.messages().len();
        }
        if !self.select_lone_empty_reply() {
            self.show_line(true);
        }
    }

    /// An audio update has attempted the queued line. A sample that could not be played
    /// completes here too, so a bad or unavailable sample cannot strand its response page.
    pub(super) fn line_voice_finished(&mut self) {
        let voice_playing = self.audio.as_mut().is_some_and(|audio| {
            audio.take_line_voice_end();
            audio.line_voice_playing()
        });
        if !voice_playing && !self.cinematic_active() && self.talk.as_ref().is_some_and(|talk| {
            talk.line_in_progress && !matches!(talk.cut_end, Some(LineCutEnd::Playback))
        }) {
            self.finish_spoken_line();
        }
    }

    /// Escape ends the current dialogue line as a unit, leaving its caption and replies on screen.
    pub(super) fn skip_dialogue_line(&mut self) -> bool {
        let Some(talk) = self.talk.as_ref() else {
            return false;
        };
        let line_cut = matches!(talk.cut_end, Some(LineCutEnd::Playback))
            && self.world.game().cutscene.as_ref().is_some_and(|cut| !cut.moves_actors);
        if self.cinematic_active() && !line_cut {
            return false;
        }
        if !talk.line_in_progress && talk.held_expression.is_none() {
            return true;
        }
        let speaker = talk.line.map(|line| {
            let node = &talk.conv.nodes[line];
            self.world.line_speaker(&node.speaker, talk.npc)
        });

        self.world.discard_queued_line_voices();
        if let Some(audio) = self.audio.as_mut() {
            audio.skip_line_voice();
            audio.take_line_voice_end();
        }
        if line_cut {
            if let Some(mut cut) = self.cutscene.take() {
                cut.stop_started_sounds(&mut self.world);
                cut.stop_spoken_faces(&mut self.world);
                cut.end_movie();
                let held = cut.skip_dialogue(&mut self.world);
                self.hold_line_cut(held, true);
            } else if let Some(owner) = self.world.game().cutscene.as_ref().map(|cut| cut.object) {
                if let Some(script) = self.world.end_cutscene() {
                    use dragonage::events::{Event, EventType};
                    let event = Event::new(EventType::INVALID, owner, owner).into_value();
                    self.world.run_script(&script, &event);
                }
            }
        }
        if let Some(speaker) = speaker {
            self.reset_line_animation(speaker);
        }
        if let Some(talk) = self.talk.as_mut() {
            talk.cut_end = None;
            talk.later_shots.clear();
            talk.stage_headtracks.clear();
        }
        self.choices.clear();
        self.auto_clock = 0.0;
        self.reply_lock = 0.0;
        self.finish_spoken_line();
        true
    }

    /// Run the conversation screen for a frame: the requests it made, its own frame, and the
    /// responses it sent. The talk ends when the screen closes itself.
    pub(super) fn dialogue_frame(&mut self, dt: f32) {
        // A cutscene pauses the talk: the screen is not run, and its requests and responses wait
        if self.cutscene.is_some() || self.world.game().cutscene.is_some() {
            return;
        }
        self.reply_lock = (self.reply_lock - dt).max(0.0);
        self.advance_line_shots(dt);
        let holds = self.dialogue_line_in_progress();
        let Some(dialogue) = self.dialogue.as_mut() else {
            return;
        };
        if !dialogue.screens.has_open() {
            return;
        }
        dialogue.screens.apply_requests();
        dialogue.screens.update((dt * 1000.0) as u32);
        dialogue.screens.deliver_tokens();
        dialogue.screens.fit_conversation_backdrops(self.size);
        let messages = dialogue.screens.messages();
        let start = dialogue.seen.min(messages.len());
        dialogue.seen = messages.len();
        if holds {
            return;
        }
        let fresh: Vec<Message> = messages[start..].to_vec();
        let open = dialogue.screens.has_open();
        for message in fresh {
            if message.name == SELECT_RESPONSE {
                if let Some(index) = message
                    .args
                    .first()
                    .and_then(|a| a.trim().parse::<usize>().ok())
                {
                    self.response_from_screen(index);
                    break;
                }
            } else if message.name == SKIP_DIALOG {
                self.dialogue_select();
                break;
            }
        }
        if !open && self.talk.is_some() {
            // The screen closed itself, as the conversation's outro does
            self.end_talk();
        }
    }

    /// Print the current line of the conversation, and the replies, and show them on the screen.
    /// With no replies the line is the last one: the screen waits for its continue, and the console
    /// ends the talk.
    pub(super) fn say_current(&mut self) {
        self.choices.clear();
        if let Some(talk) = self.talk.as_mut() {
            if let Some(face) = talk.held_expression.take() {
                self.world.stop_line_face(&face);
            }
        }
        if let Some(speaker) = self.talk.as_mut().and_then(|t| t.revert_speaker.take()) {
            self.reset_line_animation(speaker);
        }
        let Some(talk) = self.talk.as_ref() else {
            return;
        };
        let Some(line) = talk.line else {
            return;
        };
        if self.show_staged_statement(line) {
            return;
        }
        let talk = self.talk.as_ref().expect("the conversation is still open");
        let node = &talk.conv.nodes[line];
        let line_talk = node.text.clone();
        let has_authored_shot = node.shot.is_some();
        let line_dof = node.shot.as_ref().and_then(|shot| shot.dof);
        let later_shots = node.later_shots.clone();
        let cut_name = node.cut_resref.rsplit_once('.')
            .map_or(node.cut_resref.as_str(), |(stem, _)| stem);
        let named_cut = self.world.game().cutscene.as_ref().filter(|playback| {
            !node.is_reply && !playback.moves_actors && playback.name.eq_ignore_ascii_case(cut_name)
        });
        let cut_voices_line = named_cut.is_some_and(|playback| {
            line_voice(&talk.conv, line).is_some_and(|(bank, str_ref)| {
                playback.cutscene.voices_line(bank, str_ref)
            })
        });
        let cut_end = if named_cut.is_some() {
            Some(LineCutEnd::Playback)
        } else if node.cut_seconds > 0.0 && !node.is_reply {
            Some(LineCutEnd::Embedded(node.cut_seconds))
        } else {
            None
        };
        let line_in_progress = named_cut.is_some()
            || line_voice(&talk.conv, line).is_some_and(|(bank, str_ref)| {
                self.audio.as_mut().is_some_and(|audio| audio.line_has_voice(bank, str_ref))
            });
        let line_camera = node
            .shot
            .as_ref()
            .map(|shot| shot.camera.clone())
            .filter(|camera| !camera.is_empty());
        let line_authored = node.shot.as_ref().and_then(|shot| self.load_authored(shot));
        let (line_index, is_reply) = (line, node.is_reply);
        let placed_stage = node
            .placed_stage
            .as_ref()
            .filter(|_| !is_reply)
            .and_then(|placement| {
                let stage = self.area.stages.iter().find(|stage| {
                    stage.active && stage.tag.eq_ignore_ascii_case(&placement.name)
                })?;
                Some((stage, placement))
            });
        let fixed_shot = placed_stage.and_then(|(stage, _)| {
            let camera = crate::cutscene_play::dialogue_stage_camera(
                &self.rm,
                stage,
                line_camera.as_deref()?,
            )?;
            let eye = Vec3::from(camera.position);
            let forward = glam::Quat::from_array(camera.orientation).normalize() * Vec3::Y;
            let reach = line_dof.map_or(1.0, |dof| dof[0].max(1.0));
            let fov = (camera.fov.is_finite() && (1.0..179.0).contains(&camera.fov))
                .then(|| camera.fov.to_radians());
            Some((
                Shot {
                    eye,
                    look: eye + forward * reach,
                },
                fov,
            ))
        });
        // A free-standing two-person stage fixes actor2 on the NPC and moves actor1 to its
        // authored mark. The camera is anchored there too, so the near shoulder stays in frame.
        let mut staged_partner = None;
        if placed_stage.is_none() && talk.partner != talk.npc {
            if let Some(authored) = line_authored
                .as_ref()
                .filter(|a| a.stage_owner == Some(true))
            {
                let partner = self.world.object(talk.partner).map(|o| Vec3::from(o.position));
                let npc = self.world.object(talk.npc).map(|o| Vec3::from(o.position));
                if let Some((partner, mut position)) = partner.zip(npc).and_then(|(partner, npc)| {
                    conversation_camera::staged_actor1(authored, partner, npc).map(|p| (partner, p))
                }) {
                    let clear = self.world.area_collision().is_none_or(|collision| {
                        let start = partner + Vec3::Z;
                        let delta = position + Vec3::Z - start;
                        !collision
                            .ray_cast(start.to_array(), delta.to_array())
                            .is_some_and(|hit| hit.distance < delta.length() - 0.05)
                    });
                    if clear {
                        if let Some(floor) = self
                            .world
                            .area_collision()
                            .and_then(|c| c.snap_floor_height(position.to_array()))
                        {
                            position.z = floor;
                        }
                        if let Some(object) = self.world.object_mut(talk.partner) {
                            object.position = position.to_array();
                            staged_partner = Some((partner, position));
                        }
                    }
                }
            }
        }
        let mut stage_headtracks = Vec::new();
        let mut stage_poses = HashMap::default();
        if let Some((stage, placement)) = placed_stage {
            let tracked = self.tracked_objects();
            let owner = talk.npc;
            stage_headtracks = crate::cutscene_play::dialogue_headtracks(
                &self.world, &placement.actors, &tracked, owner,
            );
            stage_poses.extend(crate::cutscene_play::dialogue_base_poses(
                &self.world, &placement.actors, &tracked, owner,
            ).into_iter().filter_map(|(object, state, speed)| {
                self.anim.in_tree(&placement.blendtree, &state).map(|found| (object, (found.clip, speed)))
            }));
            crate::cutscene_play::place_dialogue_actors(
                &mut self.world,
                &self.rm,
                stage,
                &placement.actors,
                &tracked,
                owner,
            );
        }
        // An NPC line is spoken by the object its speaker tag names (a companion's line in a camp conversation), else by the
        // conversation's NPC: the name, voice and face are the speaker's.
        let speaker_npc = if node.is_reply {
            talk.npc
        } else {
            self.world.line_speaker(&node.speaker, talk.npc)
        };
        let no_cut = !node.has_cut && node.cut_resref.is_empty();
        let listener = if node.is_reply {
            String::new()
        } else {
            node.listener.clone()
        };
        let gesture = no_cut.then_some(node.animation).flatten();
        let revert = (no_cut && node.revert_anim).then_some(speaker_npc);
        let speaker = if node.is_reply {
            "You".to_string()
        } else {
            // The name the talk table gives, and the tag only when the object has no name at all
            let tag = self
                .world
                .object(speaker_npc)
                .map(|o| o.tag.clone())
                .unwrap_or_default();
            let name = if self.world.object(speaker_npc).is_some() {
                self.world.object_name_text(speaker_npc)
            } else {
                String::new()
            };
            if name.is_empty() {
                tag
            } else {
                name
            }
        };
        self.start_line_animation(speaker_npc, gesture);
        let npc = self.talk.as_ref().map_or(speaker_npc, |t| t.npc);
        if no_cut {
            self.face_line_listener(speaker_npc, &listener, npc);
        }
        if let Some(talk) = self.talk.as_mut() {
            talk.revert_speaker = revert;
            talk.fixed_shot = fixed_shot;
            talk.stage_headtracks = stage_headtracks;
            if !is_reply {
                talk.stage_poses = stage_poses;
            }
            if let Some((before, staged)) = staged_partner {
                let original = talk.staged_partner.map_or(before, |(original, _)| original);
                talk.staged_partner = Some((original, staged));
            }
        }
        let text = self.line_text(&line_talk);
        println!("[talk] {speaker}: {text}");
        // The journal's history keeps the NPC's lines (the player's are kept when chosen, see `choose`)
        if !is_reply {
            let name_ref = self
                .world
                .object(speaker_npc)
                .map_or(0, |o| o.loc_name.str_ref);
            self.world
                .record_conversation_line(name_ref, line_talk.strref, false);
        }
        if let (Some(talk), Some(camera)) = (self.talk.as_mut(), line_camera) {
            println!(
                "[talk] line cut shot: stage camera {camera} (authored place {})",
                line_authored.is_some()
            );
            talk.camera = camera;
            talk.focus_pull.reset();
            talk.focus_pull_allowed = false;
            talk.authored = line_authored.or(talk.authored.take());
        } else if let Some(talk) = self.talk.as_mut().filter(|t| t.authored.is_none()) {
            // A line with no cut, in a talk no line of which had one: the exe's automatic camera, `camera_selection.gda`'s
            // Close Up (weight 0.95) or Wide (0.05), on the speaker (GUESSED: the pick is a hash of the line, not the exe's
            // draw; which row the exe reads for which line is not decoded)
            talk.camera = auto_camera(line_index, is_reply).to_string();
            talk.focus_pull_allowed = true;
        }
        if let Some(talk) = self.talk.as_mut().filter(|_| has_authored_shot) {
            println!("[talk] line cut shot: depth of field {line_dof:?}");
            talk.dof = line_dof;
            talk.focus_pull.reset();
            talk.focus_pull_allowed = false;
        }
        // The line's cut may cut to another camera while it plays
        if let Some(talk) = self.talk.as_mut() {
            talk.later_shots = later_shots;
            talk.line_clock = 0.0;
            talk.line_in_progress = line_in_progress;
            talk.cut_end = cut_end;
            if !matches!(cut_end, Some(LineCutEnd::Playback)) {
                talk.held_cut = None;
            }
        }
        let mut started_face = false;
        if let Some(talk) = self.talk.as_ref() {
            // A named cut can schedule the dialogue's own line later, alongside other statements.
            // Let its track start both the sample and the face at the authored time.
            if !cut_voices_line {
                self.world.queue_line_voice(speaker_npc, &talk.conv, line);
                started_face = self.world.start_line_face(speaker_npc, &talk.conv, line);
            }
        }
        let face = if started_face {
            self.world.speaking_line(speaker_npc).cloned()
        } else {
            None
        };
        if let Some(talk) = self.talk.as_mut() {
            talk.held_expression = face;
        }
        let reply_talks: Vec<TalkText> = {
            let talk = self.talk.as_ref().expect("checked above");
            talk.replies
                .iter()
                .map(|&r| talk.conv.nodes[r].text.clone())
                .collect()
        };
        let replies: Vec<String> = reply_talks.iter().map(|t| self.line_text(t)).collect();
        if replies.is_empty() && !self.dialogue_open() {
            self.end_talk();
            return;
        }
        // The strref is what `play reply STRREF` takes (pass 721: a script is written from the log, not from the dump)
        for (number, reply) in replies.iter().enumerate() {
            println!(
                "[talk]   {}) {reply}  <{}>",
                number + 1,
                reply_talks[number].strref
            );
        }
        self.show_line(false);
    }

    /// Choose the reply at index `number` (0-based) of the talk's replies. The number keys and the
    /// screen's SelectResponse give indexes like this; the console numbers the replies from 1.
    pub(super) fn choose(&mut self, number: usize) {
        let hero = self.hero;
        let Some(talk) = self.talk.as_mut() else {
            return;
        };
        let Some(&line) = talk.replies.get(number) else {
            return;
        };
        let conv = talk.conv.clone();
        let npc = talk.npc;
        let from = talk.line.unwrap_or(0);
        let (result, current, replies, spoken) = {
            let mut callbacks = Scripts {
                world: &mut self.world,
                area: &self.area,
                npc,
                hero,
            };
            let mut runner = ConversationRunner::resume(&conv, &mut callbacks, from);
            let result = runner.choose(line);
            (
                result,
                runner.current(),
                runner.replies(),
                runner.spoken().to_vec(),
            )
        };
        let Some(talk) = self.talk.as_mut() else {
            return;
        };
        if let Err(e) = result {
            println!("[play] cannot choose that reply: {e}");
            return;
        }
        talk.line = current;
        talk.replies = replies;
        let selected = &conv.nodes[line];
        let implicit = selected.is_reply && selected.text.text.is_empty()
            && (selected.text.strref == 0 || selected.blank_in_table);
        if !implicit {
            talk.cut_statements.clear();
        }
        let terminal_reply =
            current.is_some_and(|line| conv.nodes[line].is_reply) && talk.replies.is_empty();
        // The reply the player chose is echoed; the NPC's answer is the current line
        for &echoed in spoken.iter().filter(|&&n| conv.nodes[n].is_reply) {
            let text = self.line_text(&conv.nodes[echoed].text.clone());
            println!("[talk] You: {text}");
            self.world
                .record_conversation_line(0, conv.nodes[echoed].text.strref, true);
        }
        // A terminal player reply has no next speaker. Close the dialogue so a screen opened
        // by its action receives the next input.
        if terminal_reply {
            self.end_talk();
        } else {
            self.say_current();
        }
    }

    pub(super) fn end_talk(&mut self) {
        self.choices.clear();
        let Some(talk) = self.talk.take() else {
            return;
        };
        if let Some(face) = &talk.held_expression {
            self.world.stop_line_face(face);
        }
        if let Some(speaker) = talk.revert_speaker {
            self.reset_line_animation(speaker);
        }
        if let Some((original, staged)) = talk.staged_partner {
            if let Some(partner) = self.world.object_mut(talk.partner) {
                if Vec3::from(partner.position).distance(staged) < 0.05 {
                    partner.position = original.to_array();
                }
            }
        }
        self.world.set_talk_running(false);
        self.close_dialogue();
        let mut callbacks = Scripts {
            world: &mut self.world,
            area: &self.area,
            npc: talk.npc,
            hero: self.hero,
        };
        ConversationRunner::resume(&talk.conv, &mut callbacks, talk.line.unwrap_or(0)).end();
        println!("[talk] (the conversation ends) at frame {}", self.frame);
        let dropped = drop_queued_replies(&mut self.pending_replies);
        if !dropped.is_empty() {
            println!(
                "[queue] dropped {dropped:?} when the conversation ended (no menu offered them)"
            );
        }
    }

    /// Move the camera to the conversation's shot, or back to the hero's orbit once the talk ends.
    /// `camera` is the orbit as it is this frame. The move takes a few tenths of a second.
    pub(super) fn converse(&mut self, camera: &mut Camera, target: Vec3, dt: f32) {
        let shot = self.talk_shot();
        if shot.is_none() && self.view.is_none() {
            return;
        }
        let orbit = Shot {
            eye: camera.eye,
            look: target,
        };
        let goal = shot.unwrap_or(orbit);
        let next = conversation_camera::approach(self.view.unwrap_or(orbit), goal, dt);
        if shot.is_none() && conversation_camera::settled(next, goal) {
            self.view = None;
            return;
        }
        self.view = Some(next);
        if focus_pull_enabled() {
            if let Some(talk) = self
                .talk
                .as_mut()
                .filter(|talk| talk.dof.is_none() && talk.focus_pull_allowed)
            {
                let target = next.eye.distance(next.look);
                let focus = talk.focus_pull.update(target, dt);
                static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                if *TRACE.get_or_init(|| std::env::var_os("ORIGINS_TALK_FOCUS_LOG").is_some()) {
                    eprintln!(
                        "[talk focus] camera={} target={target:.3} focus={focus:.3}",
                        talk.camera
                    );
                }
            }
        }
        *camera = next.camera(FAR_RADIUS);
        if let Some(fov) = self
            .talk
            .as_ref()
            .and_then(|talk| talk.fixed_shot)
            .and_then(|(_, fov)| fov)
        {
            camera.fov_y = conversation_camera::stage_vertical_fov(fov, self.size);
        }
        if std::env::var_os("DAO_COMPUTED_CAMERA").is_none()
            && self.talk.as_ref().is_none_or(|t| t.fixed_shot.is_none())
        {
            if let Some(fov) = self
                .talk
                .as_ref()
                .and_then(|talk| talk.authored.as_ref())
                .and_then(|authored| authored.fov_y)
            {
                camera.fov_y = conversation_camera::stage_vertical_fov(fov, self.size);
            }
        }
    }

    /// The active talk camera's depth of field. Only automatically framed shots use the default.
    pub(super) fn talk_dof(&self, size: (u32, u32)) -> Option<viewer::dof::DofParams> {
        let talk = self.talk.as_ref()?;
        let authored = talk.dof.or_else(|| {
            talk.focus_pull_allowed.then_some(conversation_camera::DEFAULT_TALK_DOF)
        })?;
        let mut dof = conversation_camera::dof(self.view?, authored, size);
        if focus_pull_enabled() && talk.dof.is_none() && talk.focus_pull_allowed {
            if let Some(focus) = talk.focus_pull.current() {
                dof.focus = focus;
            }
        }
        Some(dof)
    }

    /// The shot of the talk, chosen when the talk starts and again only when a speaker has moved
    /// ([`conversation_camera::MOVED`]), so the camera does not jitter between lines. None when no
    /// creature owns the conversation.
    pub(super) fn talk_shot(&mut self) -> Option<Shot> {
        let talk = self.talk.as_ref()?;
        let (partner, npc) = (talk.partner, talk.npc);
        let feet = [
            self.world.object(partner)?.position,
            self.world
                .object(npc)
                .filter(|o| o.object_type == object_type::CREATURE)?
                .position,
        ];
        let heads = feet.map(|p| Vec3::from(p) + Vec3::Z * HEAD_HEIGHT);
        let talk = self.talk.as_mut()?;
        if let Some((shot, _)) = talk.fixed_shot {
            talk.shot = Some(ChosenShot { shot, heads });
            return Some(shot);
        }
        // DAO_COMPUTED_CAMERA=1 keeps the computed shot (a before / after comparison of the authored camera)
        let computed_only = std::env::var_os("DAO_COMPUTED_CAMERA").is_some();
        if let Some(authored) = talk.authored.as_ref().filter(|_| !computed_only) {
            let shot = conversation_camera::authored_shot(
                authored,
                Vec3::from(feet[0]),
                Vec3::from(feet[1]),
            );
            talk.shot = Some(ChosenShot { shot, heads });
            return Some(shot);
        }
        let moved = talk.shot.as_ref().is_none_or(|chosen| {
            heads
                .iter()
                .zip(&chosen.heads)
                .any(|(now, then)| now.distance(*then) > conversation_camera::MOVED)
        });
        // A line whose cut names another stage camera takes another shot
        if moved || talk.shot_camera != talk.camera {
            talk.shot_camera.clone_from(&talk.camera);
            let style = conversation_camera::style(&talk.camera);
            let shots = conversation_camera::candidates_styled(style, heads[0], heads[1]);
            let index = match self.world.area_collision() {
                Some(collision) if collision.has_geometry() => conversation_camera::choose(
                    &AreaSight {
                        collision,
                        props: &self.props,
                    },
                    &shots,
                    heads,
                ),
                _ => 0,
            };
            talk.shot = Some(ChosenShot {
                shot: shots[index],
                heads,
            });
        }
        talk.shot.as_ref().map(|chosen| chosen.shot)
    }
}

/// The roots a conversation starts at before its own order, by the area it is held in (GUESSED). The Orzammar
/// commander's `orz200_commander` has the coronation question at roots 41 (the crowning's delay flag is set) and 42
/// (the Anvil of the Void plot is done); the exe reaches them only by the line-id start of `0x7f2210` (the ambient
/// manager's queue field 9), and root 6 (no condition) wins the plain start. In the Assembly, where the crown scene is,
/// those two come first: his reply 98 sets `orz340pt_assembly` 16, the ceremony's start flag no script sets.
fn preferred_roots(resref: &str, area: &str) -> &'static [usize] {
    match (resref, area) {
        ("orz200_commander", "orz340ar_assembly") => &[41, 42],
        _ => &[],
    }
}

/// The stage camera name the automatic camera takes for a line with no cut: Close Up on the speaker, or Wide for 5% of
/// the lines (`camera_selection.gda`: Close Up 0.95, Wide 0.05), the draw being a hash of the line index (GUESSED).
fn auto_camera(line: usize, is_reply: bool) -> &'static str {
    let draw = (line as u32).wrapping_mul(2_654_435_761) >> 16;
    if draw % 100 < 5 {
        "cam_wide"
    } else if is_reply {
        "cam_actor1_cu"
    } else {
        "cam_actor2_cu"
    }
}

/// The shots of `later` (earliest first) whose start the line's clock has reached, taken off the list in order.
fn due_shots(
    later: &mut Vec<(f32, dragonage::cutscene::LineShot)>,
    clock: f32,
) -> Vec<dragonage::cutscene::LineShot> {
    let due = later.partition_point(|(start, _)| *start <= clock);
    later.drain(..due).map(|(_, shot)| shot).collect()
}

#[cfg(test)]
mod animation_tests;

#[cfg(test)]
mod queue_tests {
    use std::collections::VecDeque;

    use super::{
        drop_queued_replies, due_shots, lone_empty_reply, preferred_roots, queued_reply_index,
        screen_shown, PendingReply,
    };

    /// The commander's coronation roots come first in the Assembly only.
    #[test]
    fn the_commanders_coronation_roots_are_preferred_in_the_assembly() {
        assert_eq!(
            preferred_roots("orz200_commander", "orz340ar_assembly"),
            &[41, 42]
        );
        assert!(preferred_roots("orz200_commander", "orz200ar_commons").is_empty());
        assert!(preferred_roots("alistair_main", "orz340ar_assembly").is_empty());
    }

    /// A line whose cut cuts to another camera at 3.1 s keeps its first shot until the line's clock reaches that time.
    #[test]
    fn a_later_shot_is_taken_when_the_lines_clock_reaches_it() {
        let shot = |camera: &str| dragonage::cutscene::LineShot {
            camera: camera.into(),
            ..Default::default()
        };
        let mut later = vec![(3.1, shot("actor1")), (6.0, shot("cam_wide"))];
        assert!(due_shots(&mut later, 3.0).is_empty());
        assert_eq!(due_shots(&mut later, 3.2)[0].camera, "actor1");
        assert_eq!(later.len(), 1, "taken once");
        assert_eq!(due_shots(&mut later, 99.0)[0].camera, "cam_wide");
        assert!(later.is_empty());
    }

    /// The screen is drawn only while its talk is open and no cutscene plays: a cutscene hides the talk, and the talk
    /// comes back when the cutscene ends.
    #[test]
    fn the_talk_screen_is_hidden_while_a_cutscene_plays() {
        assert!(screen_shown(true, false));
        assert!(!screen_shown(true, true), "a cutscene hides the open talk");
        assert!(!screen_shown(false, false), "no talk, no screen");
        assert!(!screen_shown(false, true));
    }

    fn reply(strref: u32) -> PendingReply {
        PendingReply { strref }
    }

    /// Two queued replies, each offered by its own menu in turn, are both taken (auto talk answers the rest).
    #[test]
    fn two_queued_replies_across_two_menus_are_both_taken() {
        let mut queue = VecDeque::from([reply(292518), reply(114666)]);
        // The first menu offers 292518 as its third reply: it is taken, and the queue moves on
        assert_eq!(
            queued_reply_index(&mut queue, &[114665, 114486, 292518]),
            Some(2)
        );
        assert_eq!(queue.front().map(|r| r.strref), Some(114666));
        // The next menu offers 114666 first: taken at index 0
        assert_eq!(queued_reply_index(&mut queue, &[114666, 114667]), Some(0));
        assert!(queue.is_empty());
    }

    /// A conversation that ends drops the replies it did not take, whether queued during it or before it began: a head
    /// no menu offered does not block the next talk.
    #[test]
    fn a_conversation_that_ends_drops_the_replies_it_did_not_offer() {
        let mut queue = VecDeque::from([reply(115055), reply(114928)]);
        assert_eq!(drop_queued_replies(&mut queue), vec![115055, 114928]);
        assert!(queue.is_empty());
        // The next talk's menu is answered by auto talk, not held back by the dropped head
        assert_eq!(queued_reply_index(&mut queue, &[114922]), None);
    }

    /// A reply queued for the next conversation that the conversation never offers is dropped at its end, and it does
    /// not block a later reply: the later one is taken by the menu that offers it.
    #[test]
    fn an_unoffered_idle_reply_is_dropped_at_the_end_and_does_not_block_a_later_one() {
        let mut queue = VecDeque::from([reply(124250)]);
        // The conversation's menu does not offer 124250: auto talk answers it, and the reply stays queued meanwhile
        assert_eq!(queued_reply_index(&mut queue, &[124249, 124251]), None);
        assert_eq!(drop_queued_replies(&mut queue), vec![124250]);
        // A reply queued for a later conversation is taken by that conversation's menu
        queue.push_back(reply(124251));
        assert_eq!(queued_reply_index(&mut queue, &[124249, 124251]), Some(1));
        assert!(queue.is_empty());
    }

    /// The head is the only candidate: a later queued reply the menu offers is not taken out of order.
    #[test]
    fn only_the_head_of_the_queue_is_taken() {
        let mut queue = VecDeque::from([reply(1), reply(2)]);
        assert_eq!(queued_reply_index(&mut queue, &[2, 3]), None);
        assert_eq!(
            queue.len(),
            2,
            "a head the menu does not offer stays queued"
        );
        assert_eq!(queued_reply_index(&mut queue, &[1, 2]), Some(0));
        assert_eq!(queue.front().map(|r| r.strref), Some(2));
    }

    /// `0x68ddd0`: only a lone reply with no text is selected when the voice ends.
    #[test]
    fn a_lone_empty_reply_is_the_auto_select() {
        let t = |s: &str| s.to_string();
        assert!(lone_empty_reply(&[t("")]));
        assert!(!lone_empty_reply(&[t("Yes.")]));
        assert!(!lone_empty_reply(&[t(""), t("")]), "two replies are a menu");
        assert!(!lone_empty_reply(&[]), "no reply ends the talk");
    }
}
