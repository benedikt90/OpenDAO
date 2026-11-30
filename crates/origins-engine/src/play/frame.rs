//! The frame: the world's work on each frame, and the GPU and loading screen of the scene.
//!
//! `step_world` runs the world for the time that has passed, in fixed steps, and `cutscene_frame`
//! plays the cutscene the world is playing. `setup_gpu` builds the GPU resources the scene draws
//! with, and `loading_clear` shows the loading screen over the old scene while the next area is
//! built.

use dragonage::events::EventType;
use nwscript::ObjectId;
use viewer::gpu::Gpu;
use viewer::window::Live;

use crate::area_scene::InstanceKind;
use crate::cutscene_play::CutscenePlay;
use crate::screens::subtitles;

use super::{MovementSample, Play, MAX_STEPS, STEP};

/// A conversation to start: the NPC, the resref, and the two creatures that enter the dialogue (the speaker and the
/// listener the script named).
/// A talk to start: the speaker, the conversation, its two parties and whether it is a slideshow (see `start_talk`).
pub(super) type TalkRequest = (ObjectId, String, [ObjectId; 2], bool);

/// The conversations scripts began while another talk runs, in order.
/// Each starts when the talk before it ends (`BeginConversation` queues its request for the UI),
/// so a request is not lost, and the talk that runs is not replaced.
#[derive(Default)]
pub(super) struct TalkQueue(std::collections::VecDeque<TalkRequest>);

impl TalkQueue {
    pub(super) fn push(
        &mut self,
        npc: ObjectId,
        resref: String,
        parties: [ObjectId; 2],
        slideshow: bool,
    ) {
        self.0.push_back((npc, resref, parties, slideshow));
    }

    /// The next conversation to start, if no talk runs now.
    pub(super) fn next_if_free(&mut self, talk_running: bool) -> Option<TalkRequest> {
        if talk_running {
            None
        } else {
            self.0.pop_front()
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Drop the waiting conversations (an area change ends them).
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

impl Play {
    /// Give every tracked object its picking id, and write every transform again.
    pub(super) fn setup_gpu(&mut self, live: &Live<'_>) {
        for &draw in &self.orphan_draws {
            live.set_hidden(draw, true);
        }
        if let Some(draw) = self.aim_draw {
            live.set_hidden(draw, true);
        }
        for (index, tracked) in self.tracked.iter_mut().enumerate() {
            tracked.last = None;
            // Waypoints are markers of the scene builder: the game does not show them
            if let InstanceKind::Waypoint(_) = tracked.kind {
                if std::env::var_os("ORIGINS_SHOW_WAYPOINTS").is_none() {
                    for &(draw, _) in &tracked.draws {
                        live.set_hidden(draw, true);
                    }
                }
            }
            // The lights of the object's effects light its draws and no other object's.
            for &(draw, _) in &tracked.draws {
                live.set_light_tag(draw, tracked.object.0);
            }
            for &(draw, _) in &tracked.draws {
                live.renderer
                    .set_pick_id(live.gpu, live.scene, draw, index as u32 + 1);
            }
        }
        self.gpu_setup = false;
    }

    /// The loading screen: one frame the window shows over the old scene.
    pub(super) fn loading_clear(&self, gpu: &Gpu, target: &wgpu::TextureView) {
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("loading"),
            });
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("loading"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.02,
                            g: 0.02,
                            b: 0.03,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
        }
        gpu.queue.submit(Some(encoder.finish()));
    }

    /// Run the world for the time that has passed, in fixed steps.
    /// Each tracked object of the area with the poses of its models.
    pub(super) fn tracked_objects(&self) -> Vec<(ObjectId, Vec<usize>)> {
        self.tracked
            .iter()
            .map(|t| (t.object, t.poses.clone()))
            .collect()
    }

    /// Bind a queued cut only once its scene contains the necessary actors and props.
    pub(super) fn begin_prepared_cutscene(&mut self) -> bool {
        if self.cutscene.is_some() || self.world.game().cutscene.is_none() {
            return false;
        }
        // A script can start a cut after this frame's scene preparation. Keep the previous shot
        // until the replacement has been built and the new cut can be bound.
        let Some(owned) = self.cutscene_owned.take() else {
            return false;
        };
        let tracked = self.tracked_objects();
        let subtitles = self
            .game_screens
            .as_ref()
            .map_or_else(crate::options_file::saved_subtitles, |g| g.subtitles_level());
        let audio = self.audio.as_ref().and_then(|a| a.output_commands());
        let Some(mut cutscene) =
            CutscenePlay::begin(&mut self.world, &self.rm, &tracked, subtitles, audio)
        else {
            return false;
        };
        cutscene.own(owned);
        if let Some(talk) = &mut self.talk {
            talk.held_cut = None;
        }
        self.cutscene = Some(cutscene);
        subtitles::open_for(&mut self.subtitles, &self.rm);
        true
    }

    /// Advance the bound cut. Retain the last shot of a line while the player replies.
    pub(super) fn cutscene_frame(&mut self, dt: f32) {
        self.begin_prepared_cutscene();
        if self.cutscene.is_none() && self.world.game().cutscene.is_some() {
            return;
        }
        // A previous movie remains visible until the next cut binds or a world update
        // completes without a queued cut.
        self.movie_handoff = None;
        // A spoken line's voice-over holds the cutscene's end (`0x7cf840` counts the running statements in the
        // cutscene's +0xe8, `0x7cd290` finishes only at 0). A line cut's voice is the talk's line, not a statement.
        let voice_runs = self.audio.as_ref().is_some_and(|a| a.line_voice_playing());
        let own_cut = self
            .world
            .game()
            .cutscene
            .as_ref()
            .is_some_and(|p| p.moves_actors);
        // The hold matters at the run time only; the log line is its first frame
        let due = self
            .world
            .game()
            .cutscene
            .as_ref()
            .is_some_and(|p| p.time + dt >= p.cutscene.duration);
        let held = own_cut && voice_runs && due;
        let was_held = self
            .world
            .game()
            .cutscene
            .as_ref()
            .is_some_and(|p| p.end_held);
        if held && !was_held {
            self.log(format_args!(
                "the cutscene's run time is up, its end waits for the line's voice-over (0x7cd290)"
            ));
        }
        self.world.set_cutscene_end_held(held);
        if let Some(cutscene) = self.cutscene.as_mut() {
            if !cutscene.advance(&mut self.world, dt) {
                self.movie_handoff = cutscene.take_finished_movie();
                let ended = self.cutscene.take();
                if let Some(ended) = ended.filter(|_| !own_cut) {
                    self.hold_line_cut(ended, false);
                }
                if let Some(movie) = self.subtitles.as_mut() {
                    movie.set_text("");
                }
            } else if let Some(movie) = self.subtitles.as_mut() {
                movie.set_text(cutscene.subtitle().unwrap_or(""));
            }
        }
        if let Some(movie) = self.subtitles.as_mut() {
            if self.cutscene.is_none() && self.talk.as_ref().is_none_or(|t| t.held_cut.is_none()) {
                movie.close();
            }
            movie.update((dt * 1000.0) as u32);
        }
    }

    /// A fullscreen cinematic movie owns presentation, including its frame during a handoff.
    pub(crate) fn draw_cinematic_movie(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        size: (u32, u32),
    ) -> bool {
        if self.cutscene.as_mut().is_some_and(|cutscene| cutscene.movie(gpu, target, format, size)) {
            true
        } else if let Some(picture) = self.movie_handoff.as_mut() {
            picture.draw(gpu, target, format, size);
            true
        } else {
            false
        }
    }

    /// The tutorial hears which screen the player opened (pass 749): the inventory, the tactics screen and the level-up
    /// screen send TRAINING_GUI_INVENTORY_OPENED, TRAINING_GUI_TACTICS_OPENED and TRAINING_GUI_LEVLUP_OPENED to
    /// `genev_tutorial` while a `BeginTrainingStep` waits for them. A screen is noticed when it becomes the top one.
    fn note_training_screen(&mut self) {
        let top = self
            .game_screens
            .as_ref()
            .and_then(|game| game.top_movie())
            .map(str::to_string);
        if top == self.last_top_movie {
            return;
        }
        let event = match top.as_deref() {
            Some("inventory") => Some(EventType::TRAINING_GUI_INVENTORY_OPENED),
            Some("tactics") => Some(EventType::TRAINING_GUI_TACTICS_OPENED),
            Some("levelup") => Some(EventType::TRAINING_GUI_LEVLUP_OPENED),
            _ => None,
        };
        let before = std::mem::replace(&mut self.last_top_movie, top.clone());
        if let Some(event) = event {
            self.world.training_event(event);
        }
        // The module's own screen events (pass 751): GUI_OPENED with the screen's id, CHAR_RECORD_OPENED, and
        // OPTIONS_CHANGED when the options screen closes
        if let Some(id) = top.as_deref().and_then(dragonage::events::gui_screen_id) {
            self.world.gui_opened(id);
        }
        if top.as_deref() == Some("characterrecord") {
            self.world.char_record_opened();
        }
        if before.as_deref() == Some("optionsmenu") {
            self.world.options_changed();
        }
    }

    pub(super) fn movement_fraction(&self) -> f32 {
        if self.talk.is_some() || self.cutscene.is_some() {
            1.0
        } else {
            (self.accumulator / STEP).clamp(0.0, 1.0)
        }
    }

    pub(super) fn step_world(&mut self, dt: f32) {
        self.world.resume_area_list();
        self.world.advance_play_time(dt);
        self.note_training_screen();
        // AutoPauseCombat: the module script pauses the game itself (pass 656, `module_core` 0xCC4: the module's
        // request to change the game mode to combat (event 1021) from explore, with `GetAutoPauseCombatStatus()` on,
        // delays event 2001 by 0.5 s, whose handler 0xC6F calls `ToggleGamePause(1)` if the mode is still explore or
        // combat). The call lands in `World::game.paused`; it pauses the world as Space does, and the player's Space
        // resumes. The check comes before the early return below, so a menu holding the world does not lose it.
        if self.world.take_pause_request() {
            self.user_paused = true;
            self.log(format_args!(
                "AutoPauseCombat: the module script paused the game (ToggleGamePause)"
            ));
        }
        // The in-game menu pauses the world: it is not stepped, and no time builds up for later
        // The world map's trail holds the old area too: nothing ticks (no AI, combat, movement, script timers or
        // heartbeats) until the trail ends and the trip loads the destination. The GUI and the map movie still run
        // (`screens_frame`). This is the original's behaviour as far as known (the old area does not play on under the
        // trail); the exe was not traced for a pause flag on the map.
        if self.game_paused() || self.trail.is_some() {
            return;
        }
        self.accumulator += dt;
        let mut steps = 0;
        while self.accumulator >= STEP && steps < MAX_STEPS {
            let interpolate = self.talk.is_none() && self.cutscene.is_none();
            for tracked in &mut self.tracked {
                tracked.loco.step = if interpolate
                    && !matches!(tracked.kind, InstanceKind::Waypoint(_) | InstanceKind::Placeable(_))
                {
                    self.world.object(tracked.object).map(|object| {
                        let sample = MovementSample::of(object);
                        (sample, sample)
                    })
                } else {
                    None
                };
            }
            self.world.tick_simulation(STEP);
            for tracked in &mut self.tracked {
                if let Some((_, after)) = &mut tracked.loco.step {
                    if let Some(object) = self.world.object(tracked.object) {
                        *after = MovementSample::of(object);
                    }
                }
            }
            self.accumulator -= STEP;
            steps += 1;
        }
        if steps == MAX_STEPS {
            self.accumulator = 0.0;
            for tracked in &mut self.tracked {
                tracked.loco.step = None;
            }
        }
        // The hero does not attack on its own while a cutscene plays (the combat AI is suspended too).
        if self.cutscene.is_none() {
            self.keep_attacking();
        }
        if self.frame.is_multiple_of(30) && std::env::var_os("DAO_COMBAT_LOG").is_some() {
            self.combat_log();
        }
        if self.frame.is_multiple_of(60) && std::env::var_os("DAO_ROSTER_LOG").is_some() {
            self.roster_log();
        }
        self.handle_requests();
        self.ambient_frame(dt);
        for conversation in self.world.take_conversations() {
            // An empty resref runs the listener's own conversation (a placeable's `Conversation`).
            let resref = if conversation.resref.is_empty() {
                match self.world.object(conversation.listener) {
                    Some(o) if !o.conversation.is_empty() => o.conversation.clone(),
                    other => {
                        println!(
                            "[talk] dropped: {:?} has no conversation ({:?})",
                            conversation.listener,
                            other.map(|o| o.conversation.clone())
                        );
                        continue;
                    }
                }
            } else {
                conversation.resref.clone()
            };
            println!(
                "[talk] BeginConversation {resref:?} speaker {:?} listener {:?}",
                conversation.speaker, conversation.listener
            );
            // A request that comes while a talk runs waits for it (BeginConversation queues it for the
            // UI): the talk that ends first is not replaced, and the request is not lost.
            let npc = if conversation.speaker == self.hero {
                conversation.listener
            } else {
                conversation.speaker
            };
            let parties = [conversation.speaker, conversation.listener];
            self.pending_talks.push(npc, resref, parties, false);
        }
        // A conversation a script begins waits while a talk runs, and while a cutscene plays (its talk is paused)
        let waiting = self.talk.is_some() || self.world.game().cutscene.is_some();
        if let Some((npc, resref, parties, slideshow)) = self.pending_talks.next_if_free(waiting) {
            self.start_talk(npc, &resref, parties, slideshow);
        }
    }
}
