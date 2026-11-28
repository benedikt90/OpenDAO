//! Area transitions, the world map's travel and the camp.
//!
//! `transition_to` leaves the area for another (a script's `DoAreaTransition`, or the window): the
//! loading screen opens (`open_loading`) and `switch_area` loads the new area on the next frame,
//! its objects into the world and its scene to the window (`adopt`). `travel` runs a trip on the
//! world map, and `enter_camp` and `leave_camp` take the party to the camp and back. `place_hero`,
//! `party_creatures`, `rebuild_party` and `extra_followers` put the party in the area and build the
//! models of its followers.

use dragonage::area::load_area;
use dragonage::creature::Creature;
use dragonage::det::HashMap;
use dragonage::events::EventType;
use dragonage::gui_options;
use dragonage::hud_backend::{HudArea, HudFeed};
use glam::Mat4;
use nwscript::ObjectId;

use crate::area_scene::{self, Appearances, AreaScene, InstanceKind};
use crate::conversation_camera;
use crate::screens::{loading, worldmap, Floaties};
use crate::Sky;

use super::{
    Acting, Play, TripPins, WornOfParty, CAMP_AREA, CAMP_ENTRANCE, CAMP_STORED_AREA, ENDGAME_CAMP,
    ENDGAME_CAMP_ENTRANCE,
};

/// HARNESS ONLY: the reach autofight fights a random encounter with (`play autofight 25`, the value the playthroughs use).
/// Frames the loading screen is drawn before the area is built. The exe's area-transition mode (`GameModeLoading`,
/// tick function 0x6c8420) moves one state per tick: 1 pushes the screen (0x6c5ee0), 2 resumes the game clock, and
/// 10 builds the party's place and falls into 0xd, which waits while objects still load (0x6c6ee0), then 0xe pops
/// the screen. So two loading frames are drawn before the build, the port's one plus this one. There is no minimum
/// time (the `GetTickCount` at 0x6c8420 state 1 feeds a frames-per-second log line, `0x6c5ee0`, and nothing else).
pub(super) const LOADING_HOLD_FRAMES: u32 = 1;

const ENCOUNTER_REACH: f32 = 25.0;
/// HARNESS ONLY: the tag of a random encounter area's exit (`TRANSITION_TO_WORLD_MAP "rand"` resumes the trip from it).
const ENCOUNTER_EXIT: &str = "wmt_rand_encounter_exit";
/// HARNESS ONLY: frames before the first try of the exit, so the encounter's cutscene and its first blows come first.
const ENCOUNTER_FIRST_EXIT: u64 = 1_800;
/// HARNESS ONLY: frames between two tries of the exit (a try is refused in combat, or its walk is cut short).
const ENCOUNTER_EXIT_GAP: u64 = 1_500;
/// HARNESS ONLY: how long `travel-resolve` waits for an encounter to end before the script goes on (frames).
const TRAVEL_RESOLVE_LIMIT: u64 = 40_000;

/// HARNESS ONLY: a `travel-resolve` in progress: when it started, when the exit may next be tried, how many tries were
/// made, and the autofight reach and the auto-talk setting the encounter found (both restored after it).
#[derive(Clone, Copy, Debug)]
pub(super) struct TravelResolve {
    started: u64,
    exit_at: u64,
    exits: u32,
    was: Option<f32>,
    talk_was: bool,
}

/// What the `travel-resolve` op does on a frame: Done (no encounter, or it is over), Wait (the fight goes on), or Exit
/// (queue the use of the encounter's exit, then wait again).
#[derive(Debug)]
pub(super) enum TravelStep {
    Done,
    Wait,
    Exit(String),
}

/// `Party.PartyPickerGUIStatus` for a picker the player can use (2; 0 no use, 1 read only).
const PICKER_IN_USE: i32 = 2;

/// Store the trip's destination where the travel scripts read it (`WM_STORED_AREA` and `WM_STORED_WP`).
fn set_stored(world: &mut dragonage::world::World, area: &str, waypoint: &str) {
    dragonage::script::funcs_object::set_module_string_local(world, "WM_STORED_AREA", area);
    dragonage::script::funcs_object::set_module_string_local(world, "WM_STORED_WP", waypoint);
}

impl Play {
    /// Take over a built area: its tracked objects, its sky, and the hero at the waypoint `tag`
    /// (or the start point). The scene itself is handed to the window by [`Host::take_scene`].
    pub(super) fn adopt(&mut self, area_scene: AreaScene, waypoint: Option<&str>, same_area: bool) {
        let AreaScene {
            built,
            instances,
            room_draws,
            cutscene_props,
        } = area_scene;
        self.cutscene_props = cutscene_props;
        self.room_draws = room_draws;
        self.room_fog.clear();
        self.acting.clear();
        // The fits of the last area's animations (see `ambient_play::AmbientAnims::clear`)
        self.ambient.clear();
        // The track plans of the area being left (see `Play::plan_of`)
        self.layer_plans.clear();
        self.aim_draw = None;
        if let Some(talk) = &mut self.talk {
            // A held cut's pose indices refer to the scene it was drawn in.
            talk.held_cut = None;
        }
        self.tracked = self.track(&instances, &built.scene);
        self.pose_dead_on_load();
        self.pose_placeables_in_state();
        // The placeables' boxes block walks and sight while they block (a closed door)
        self.set_placeable_boxes(&built.scene);
        self.props = self
            .tracked
            .iter()
            .filter(|t| matches!(t.kind, InstanceKind::Placeable(_)))
            .filter_map(|t| {
                conversation_camera::bounds(&built.scene, t.draws.iter().map(|&(d, _)| d))
            })
            .collect();
        self.mirror = built
            .scene
            .palette
            .iter()
            .map(Mat4::to_cols_array)
            .collect();
        self.posed_at = vec![None; built.scene.poses.len()];
        self.sky = Sky::all(&built.scene, &built.backgrounds, self.sky_radius);
        if let Some(waypoint) = waypoint {
            self.place_hero(waypoint);
        }
        self.hover = None;
        self.selected = None;
        self.hover_shown = None;
        self.target_shown = None;
        self.hover_frame = None;
        // Draw indices belong to the old upload, including any loot shimmer still lit.
        self.hover_draws.clear();
        self.target_draws.clear();
        self.shimmer_draws.clear();
        // A hover pick in flight was of the old area's objects (`tracked` is rebuilt for the new one)
        self.hover_forget();
        self.gpu_setup = true;
        if same_area {
            self.vfx.rebuild_area_scene(&built.scene);
        } else {
            self.vfx.enter_area(&built.scene);
        }
        self.pending_scene = Some(built.scene);
        for warning in &built.warnings {
            eprintln!("warning: {warning}");
        }
    }

    /// The party's followers and their creatures, for the scene to build their models.
    pub(super) fn party_creatures(&self) -> (Vec<ObjectId>, Vec<Creature>) {
        let mut ids = Vec::new();
        let mut creatures = Vec::new();
        for id in self.extra_followers() {
            let Some(resref) = self.world.object(id).map(|o| o.resref.clone()) else {
                continue;
            };
            if let Some(mut creature) = area_scene::blueprint_creature(&self.rm, &resref) {
                // Equipment as the world has it (the follower may have been given other items, or
                // wears the items a save gave it): the model is drawn with what it wears
                let worn = self.world.equipment_of(id);
                if !worn.is_empty() {
                    creature.equipped = worn;
                }
                creature.template_resref = resref;
                ids.push(id);
                creatures.push(creature);
            }
        }
        (ids, creatures)
    }

    /// The hero as the scene draws it: the creature the session loaded (or the blueprint), with the gear the world has it
    /// wearing. Scripts and the inventory change the worn items after the load, and the followers' models take the
    /// world's gear (`party_creatures`); the hero's took the load's, so an area change drew the gear the hero had at
    /// the load, not the gear he was wearing when he left.
    fn hero_model(&self) -> Option<Creature> {
        let mut hero = self
            .hero_creature
            .clone()
            .or_else(|| area_scene::hero_blueprint(&self.rm))?;
        let worn = self.world.equipment_of(self.hero);
        if !worn.is_empty() {
            hero.equipped = worn;
        }
        Some(hero)
    }

    /// Put the party's leader at the waypoint tagged `tag`, or the area's start point, or its first waypoint. The
    /// leader is the selected member (the hero when none is selected): the followers gather around it after the
    /// switch (`gather_followers`), so a companion who leads must not stay where the last area left her.
    pub(super) fn place_hero(&mut self, tag: &str) {
        let waypoint = self
            .area
            .waypoints
            .iter()
            .find(|w| !tag.is_empty() && w.tag == tag)
            .or_else(|| {
                self.area
                    .waypoints
                    .iter()
                    .find(|w| w.tag == self.area.start_point)
            })
            .or(self.area.waypoints.first());
        let Some(waypoint) = waypoint else {
            return;
        };
        let (position, orientation) = (waypoint.position, waypoint.orientation);
        let leader = self.world.party_leader().unwrap_or(self.hero);
        let floor = self
            .world
            .area_collision()
            .and_then(|collision| collision.snap_floor_height(position));
        if floor.is_none() {
            self.world.place(leader, position);
        }
        if let Some(hero) = self.world.object_mut(leader) {
            if let Some(z) = floor {
                hero.position = [position[0], position[1], z];
            }
            hero.orientation = orientation;
        }
    }

    /// The hero's display name (empty before a hero exists).
    pub fn hero_name(&self) -> String {
        self.world
            .hero()
            .and_then(|h| self.world.object(h))
            .map(|o| o.display_name().to_string())
            .unwrap_or_default()
    }

    /// The session as a save: the `.das` tree and the `.das.met` fields (the area, the time played,
    /// the hero's level and name). See `dragonage::save_snapshot`.
    pub fn save_tree(
        &mut self,
    ) -> anyhow::Result<(aurora::gff4_write::Record, aurora::gff4_write::Record)> {
        // MODULE_PRE_SAVE (62): the module's script runs before a save is written (the exe's one send site is `0x5d6c93`; that it
        // is the module that receives it and the hero that triggers it is GUESSED from the five handlers, `sp_module` among them)
        if let Some(module) = self.world.module() {
            self.world.fire(
                module,
                dragonage::events::EventType::MODULE_PRE_SAVE,
                self.hero,
            );
        }
        self.world.visit_controlled_map_position();
        // A new game's first save writes its quests into the journal (the original rebuilds nothing from flags)
        self.world.ensure_journal_baseline();
        let clock = dragonage::save_snapshot::Clock {
            seconds: self.world.played_seconds(),
        };
        let root = dragonage::save_snapshot::compact_ids(&self.world.snapshot(clock)?);
        let hero = self.hero_name();
        let met = self.world.slot_metadata(&self.hud_area.name, &hero, clock);
        Ok((root, met))
    }

    /// Leave the current area for `area`, entering it at `waypoint` (empty: its start point). The
    /// switch happens on the next frame, in [`Play::switch_area`]. Scripts reach this through
    /// `DoAreaTransition`, and the window calls it directly for an in-session transition.
    pub fn transition_to(&mut self, area: &str, waypoint: &str) {
        self.script_target = None;
        // The camp once the archdemon's fourth event is on (`mnp000pt_main_events` 16 ARCHDEMON_EVENT_FOUR, the step after
        // event III that sends a camp trip to `cam110ar_camp_arch3`) is the endgame camp, whose load event greys every pin
        // out: the last stop before the final battle. GUESSED (pass 752): no script of the install names the area or the
        // step, the flag name and the camp trip of event III are the evidence.
        let endgame = area.eq_ignore_ascii_case(CAMP_AREA)
            && self.world.debug_plot_flag("mnp000pt_main_events", 16) == Some(true);
        let (area, waypoint) = if endgame {
            (ENDGAME_CAMP, ENDGAME_CAMP_ENTRANCE)
        } else {
            (area, waypoint)
        };
        self.log(format_args!("transition to area {area}"));
        let already_loading = self.loading;
        self.pending_switch = Some((area.to_string(), waypoint.to_string()));
        self.switch_hold = LOADING_HOLD_FRAMES;
        self.loading = true;
        // Scripts can request the same transition twice before the next frame. Keep one
        // loading movie: opening two leaves the first covering the destination scene.
        if self.trail.is_none() && !already_loading {
            self.open_loading();
        }
    }

    /// Show the loading screen for the transition: its tip is the row of the sheet the script set with
    /// `SetLoadHint(row, sheet)` (the row's text, empty when the sheet has none). It is closed when the area is built.
    pub(super) fn open_loading(&mut self) {
        let hint = self.world.ui().load_hint;
        let strref =
            hint.and_then(|(hint, table)| loading::hint_strref(&mut self.world, table, hint));
        self.log(format_args!(
            "loading hint (row, sheet) {hint:?} -> strref {strref:?}"
        ));
        // The Fade and the camp take their own load screen (GUESSED, `loading::screen_for`); a debug `loadhint` with no
        // switch under way is the town screen
        let movie = match &self.pending_switch {
            Some((area, _)) => loading::screen_for(&self.hud_area.resref, area),
            None => loading::MOVIE,
        };
        let Some(game) = self.game_screens() else {
            return;
        };
        // The tip's key tags (`<InventoryKey/>`) show the key the player has bound to the action (pass 627)
        let saved = crate::options_file::saved();
        let text = strref
            .and_then(|id| game.talk_text(id))
            .map(|text| {
                gui_options::replace_key_tags(
                    &text,
                    |label| gui_options::primary_input(label, &saved),
                    |id| game.talk_text(id),
                )
            })
            .unwrap_or_default();
        if let Err(e) = loading::open_as(
            game,
            movie,
            if movie == loading::MOVIE { &text } else { "" },
        ) {
            self.log(format_args!("loading screen not shown: {e:#}"));
        }
    }

    /// Enter the party camp as the world map's travel does (`sp_module_travel`): the area the party is in is stored
    /// as the pre-camp area (`WORLD_MAP_STORED_PRE_CAMP_AREA`), and the camp is entered at its entrance waypoint.
    pub(super) fn enter_camp(&mut self) {
        let here = self.hud_area.resref.clone();
        dragonage::script::funcs_object::set_module_string_local(
            &mut self.world,
            CAMP_STORED_AREA,
            &here,
        );
        self.log(format_args!(
            "camp: {here} stored as the pre-camp area, entering {CAMP_AREA}"
        ));
        // The camp's rest is the camp area's script: `cam000ar_all_camps` answers the area's POST_LOAD_EXIT (39) by
        // removing every injury effect of the party pool (0xB7C6 and 0xB85E; test `item_events_real`). It restores
        // no health and no pool, so the port does neither.
        self.transition_to(CAMP_AREA, CAMP_ENTRANCE);
    }

    /// Leave the party camp for the area it was entered from. The player's way out is the camp exit (`camp_exit` in
    /// `sp_module_travel`): the party picker is set to use and comes up, the companions the camp holds are taken back
    /// by it (with no change, the default selection), and the trip goes on from the world map when it closes. So the
    /// exit goes through `travel`, which waits for the picker. Nothing happens when no pre-camp area is stored.
    pub(super) fn leave_camp(&mut self) {
        let back =
            dragonage::script::funcs_object::module_string_local(&self.world, CAMP_STORED_AREA);
        if back.is_empty() {
            self.log(format_args!("camp: no pre-camp area is stored"));
            return;
        }
        self.log(format_args!(
            "camp: returning to {back} through the camp exit"
        ));
        self.world.set_party_picker_status(PICKER_IN_USE);
        self.travel(&back, "");
    }

    /// Whether the party is in a camp: the current area runs the camp script (`party::CAMP_SCRIPT`, its ARE ScriptResRefID; the
    /// camps cam100ar_camp_plains and cam104ar_camp_arch1 both do). ponytail: the other camp-like areas (Ostagar's
    /// camp, areas with a `wmt_camp_exit`) are not checked; add their scripts here if they show up.
    fn in_camp(&self) -> bool {
        self.world.in_camp()
    }

    /// An explicit trip requested by the camp controls or the play harness.
    pub(super) fn travel(&mut self, area: &str, waypoint: &str) {
        // Leaving a camp with the picker in use (the camp scripts set status 2): the party picker comes up first, and the
        // trip goes on when it closes (`resume_camp_trip`). The companions in camp come back through it.
        if self.in_camp() && self.world.ui().party_picker_status == PICKER_IN_USE {
            self.log(format_args!(
                "travel: leaving the camp for {area}: the party picker is in use"
            ));
            self.camp_trip = Some((area.to_string(), waypoint.to_string()));
            self.open_party_picker(PICKER_IN_USE);
            if self.party_picker.is_pending() {
                return;
            }
            self.camp_trip = None;
        }
        self.travel_now(area, waypoint, None);
    }

    /// What the picker's scene does when a candidate joins the selection or leaves it (pass 796, GUESSED from the names of
    /// the `partypicker` columns): the creature plays the row's `AddAnimation` (673 "Party Enter", then its loop) or
    /// `RemoveAnimation` (675 "Party Exit", then its loop) from its `pp_*.anb` blend tree, speaks the row's `AddSound` /
    /// `RemoveSound` (the `ss_types` ids 47 YES and 54 CUSS) and a joiner shows the row's `VFX`. When the picker closes the
    /// posed candidates go back to their own idle.
    pub(super) fn play_picker_changes(&mut self) {
        if !self.party_picker.is_shown() {
            for id in std::mem::take(&mut self.picker_posed) {
                self.acting.remove(&id);
            }
            return;
        }
        for (id, joined) in self.party_picker.take_changes() {
            let tag = self
                .world
                .object(id)
                .map(|o| o.tag.clone())
                .unwrap_or_default();
            let Some(row) = dragonage::screens_backend::party::picker_row(&mut self.world, &tag)
            else {
                continue;
            };
            let (animation, sound) = if joined {
                (row.add_animation, row.add_sound)
            } else {
                (row.remove_animation, row.remove_sound)
            };
            let mut posed = false;
            if let Some(actor) = self.tracked.iter().find(|actor| actor.object == id) {
                let mut trees = actor.trees.clone();
                if let Some(tree) = row.blend_tree.strip_suffix(".anb") {
                    trees.explore = Some(tree.to_ascii_lowercase());
                }
                let gesture = self.anim.dialogue_gesture(&trees, animation);
                if !gesture.clips.is_empty() || gesture.looping.is_some() {
                    let mut action = Acting::new(
                        self.elapsed,
                        gesture.clips.into_iter().map(|clip| (clip, 1.0)).collect(),
                    );
                    // the loop that follows the enter / exit clip holds while the picker shows
                    action.after = gesture.looping;
                    self.act(id, action);
                    posed = true;
                }
            }
            if posed && !self.picker_posed.contains(&id) {
                self.picker_posed.push(id);
            }
            if sound > 0 {
                self.world.queue_sound_set(id, sound, 1.0);
            }
            if joined && row.vfx > 0 {
                self.vfx.request(id, row.vfx, 0.0);
            }
            self.log(format_args!(
                "picker: {tag} {} (animation {animation} {}, sound {sound}, vfx {})",
                if joined { "joins" } else { "leaves" },
                if posed { "played" } else { "not played" },
                if joined { row.vfx } else { 0 }
            ));
        }
    }

    /// `play pick TAG [remove TAG]`: queue a change of the picker's selection. It is applied to the picker on display
    /// (`apply_picker_picks`), so a picker that opens later takes it.
    pub(super) fn queue_pick(&mut self, tag: &str, remove: Option<&str>) {
        self.log(format_args!(
            "picker: queued pick {tag} (remove {remove:?})"
        ));
        self.picker_picks
            .push((tag.to_string(), remove.map(str::to_string)));
    }

    /// Apply the queued picks to the picker on display: each one takes the tag to remove out first (its portrait's
    /// click), then puts the tag to pick in (a click on the candidate in the scene).
    fn apply_picker_picks(&mut self) {
        for (tag, remove) in std::mem::take(&mut self.picker_picks) {
            if let Some(remove) = remove {
                self.click_candidate(&remove, false);
            }
            self.click_candidate(&tag, true);
        }
    }

    /// A click on `object` in the 3D view while the party picker is on display: a candidate it lists joins the
    /// selection (`SelectPartyMemberUnderCursor`); any other object does nothing.
    pub(super) fn pick_candidate_in_scene(&mut self, object: ObjectId) {
        let Some(index) = self.party_picker.candidate_index(object) else {
            return;
        };
        let click = dragonage::guibackend::Message {
            name: "GameModeController.SelectPartyMemberUnderCursor".to_string(),
            args: vec![index.to_string()],
        };
        let lines = match self.game_screens.as_mut() {
            Some(game) => self.party_picker.handle(game, &mut self.world, &[click]),
            None => Vec::new(),
        };
        for line in lines {
            self.log(format_args!("{line}"));
        }
    }

    /// A click on the candidate the world holds with `tag` (the first one the picker lists), in the picker on display:
    /// in the scene to put it in (`select`), on its portrait to take it out.
    fn click_candidate(&mut self, tag: &str, select: bool) {
        let ids = self.world.objects_with_tag(tag);
        let message = if select {
            ids.iter()
                .find_map(|&id| self.party_picker.candidate_index(id))
                .map(|index| ("GameModeController.SelectPartyMemberUnderCursor", index))
        } else {
            ids.iter()
                .find_map(|&id| self.party_picker.slot_of(id))
                .map(|slot| ("GameModeController.UnselectPartyMember", slot))
        };
        let Some((name, index)) = message else {
            self.log(format_args!(
                "picker: no {} {tag}",
                if select {
                    "candidate tagged"
                } else {
                    "member in a slot tagged"
                }
            ));
            return;
        };
        let click = dragonage::guibackend::Message {
            name: name.to_string(),
            args: vec![index.to_string()],
        };
        let lines = match self.game_screens.as_mut() {
            Some(game) => self.party_picker.handle(game, &mut self.world, &[click]),
            None => Vec::new(),
        };
        for line in lines {
            self.log(format_args!("{line}"));
        }
    }

    /// With `play auto`, accept a party picker on display with its default selection (the harness's submit). A picker a
    /// script opened (the camp exit, `ShowPartyPickerGUI`) is accepted this way too, so the world map that the picker's
    /// close opens (`sp_module_ppicker_closed`) comes up.
    pub(super) fn accept_picker_for_auto(&mut self) {
        if !self.party_picker.is_shown() {
            return;
        }
        self.apply_picker_picks();
        if !self.auto_talk {
            return;
        }
        let accept = dragonage::guibackend::Message {
            name: "GameModeController.SubmitPartyChanges".to_string(),
            args: Vec::new(),
        };
        let lines = match self.game_screens.as_mut() {
            Some(game) => self.party_picker.handle(game, &mut self.world, &[accept]),
            None => Vec::new(),
        };
        for line in lines {
            self.log(format_args!("{line}"));
        }
    }

    /// Continue a trip that waited for the party picker at a camp, once the picker is closed (accepted or not). With
    /// `auto` on, the picker is accepted with its default selection as soon as it is on display.
    pub(super) fn resume_camp_trip(&mut self) {
        let Some((area, waypoint)) = self.camp_trip.clone() else {
            return;
        };
        self.accept_picker_for_auto();
        if self.party_picker.is_pending() {
            return;
        }
        self.camp_trip = None;
        self.log(format_args!(
            "travel: the picker is closed; the trip to {area} goes on"
        ));
        self.travel_now(&area, &waypoint, None);
    }

    /// A pin click lets the module choose the arrival and decide whether a trip starts.
    pub(super) fn travel_now(&mut self, area: &str, waypoint: &str, pins: Option<TripPins>) {
        if pins.is_none() {
            set_stored(&mut self.world, area, waypoint);
        }
        let Some(module) = self.world.module() else {
            if pins.is_none() {
                self.transition_to(area, waypoint);
            }
            return;
        };
        let before = self.world.script_log_total();
        let event = travel_event(&self.world, module, area, waypoint, pins.as_ref());
        self.world.take_travel_starts();
        self.world.dispatch(event);
        self.handle_requests();
        let start = self.world.take_travel_starts().pop();
        for line in self.world.script_log_since(before) {
            self.log(format_args!("travel script: {line}"));
        }
        if self.pending_switch.is_some() {
            self.close_travel_map();
            self.log(format_args!(
                "travel: the scripts entered {area} at BEGIN_TRAVEL (a plot transition)"
            ));
            return;
        }
        if pins.is_some() && start.is_none() {
            self.log(format_args!(
                "travel: the script did not start a trip to {area}"
            ));
            return;
        }
        // The empty strings in WorldMapStartTravelling mean the script's stored regular
        // destination. An encounter supplies an explicit area and waypoint instead.
        let stored = |name| dragonage::script::funcs_object::module_string_local(&self.world, name);
        let final_area = stored("WM_STORED_AREA");
        let final_wp = stored("WM_STORED_WP");
        let (regular_area, regular_wp) = if final_area.is_empty() {
            (area.to_string(), waypoint.to_string())
        } else {
            (final_area, final_wp)
        };
        let (enc_area, enc_wp, source) =
            start.unwrap_or((String::new(), String::new(), ObjectId::INVALID));
        let encounter = !enc_area.is_empty() && !enc_wp.is_empty();
        let path = if let Some(pins) = &pins {
            let state = &self.world.ui().world_map;
            let map = state.primary.as_ref();
            let target = map.and_then(|m| m.pins.get(pins.target_index));
            let player = state
                .player_area()
                .and_then(|area| state.pin_for_area(area));
            let source = dragonage::world_map::pin_index_of_handle(source)
                .and_then(|i| state.pin_at(i))
                .or(player);
            let points = source
                .zip(target)
                .and_then(|(a, b)| map?.route_between(&a.tag, &b.tag))
                .unwrap_or_default();
            let midpoint = player.zip(target).map(|(a, b)| {
                (
                    (f64::from(a.x) + f64::from(b.x)) * 0.5,
                    (f64::from(a.y) + f64::from(b.y)) * 0.5,
                )
            });
            worldmap::TravelPath::new(points, encounter, midpoint, &mut self.travel_rng)
        } else {
            worldmap::TravelPath::default()
        };
        if pins.is_some() {
            let state = self.world.world_map_mut();
            state.paths.insert(state.primary_tag().into(), path.clone());
        }
        let (dest, wp) = if encounter {
            self.log(format_args!("travel: an encounter in {enc_area} at {enc_wp:?}; the trip to {regular_area} resumes after it"));
            self.trip_resume = Some((regular_area, regular_wp, path.clone()));
            (enc_area, enc_wp)
        } else {
            (regular_area, regular_wp)
        };
        if pins.is_some() && self.show_travel_leg(&dest, &wp, path, encounter) {
            return;
        }
        if !self.finish_world_map_travel(&dest, &wp, encounter) && pins.is_none() {
            self.transition_to(&dest, &wp);
        }
    }

    fn show_travel_leg(
        &mut self,
        area: &str,
        waypoint: &str,
        path: worldmap::TravelPath,
        encounter: bool,
    ) -> bool {
        if std::env::var_os("DAO_TRAVEL_TRAIL").is_none_or(|v| v != "0") {
            if !self
                .game_screens
                .as_ref()
                .is_some_and(|g| g.shows(worldmap::SCREEN))
            {
                self.open_world_map();
            }
            if self.start_trail(area, waypoint, path, encounter) {
                return true;
            }
        }
        self.close_travel_map();
        false
    }

    pub(super) fn finish_world_map_travel(
        &mut self,
        area: &str,
        waypoint: &str,
        encounter: bool,
    ) -> bool {
        if encounter {
            self.log(format_args!(
                "travel: loading encounter {area} at {waypoint:?}"
            ));
            self.transition_to(area, waypoint);
            self.travelling = true;
            return true;
        }
        let Some(module) = self.world.module() else {
            return false;
        };
        let before = self.world.script_log_total();
        self.world
            .fire(module, EventType::WORLDMAP_PRE_TRANSITION, module);
        let lines: Vec<String> = self.world.script_log_since(before);
        for line in lines {
            self.log(format_args!("travel script: {line}"));
        }
        self.handle_requests();
        if self.pending_switch.is_some() {
            self.travelling = true;
            true
        } else {
            self.log(format_args!(
                "travel: the scripts did not enter {area} at {waypoint:?}"
            ));
            false
        }
    }

    /// HARNESS ONLY: `play travel-resolve`, once per frame while the op waits (see [`TravelStep`]). A player plays the
    /// random encounter a trip rolled: he fights it (autofight at [`ENCOUNTER_REACH`], which also drinks his poultices),
    /// and when no creature in the area is in combat (the hero included) he uses the encounter's exit. The exit resumes the
    /// trip (`resume_trip`), and the op is done. The first exit waits [`ENCOUNTER_FIRST_EXIT`] frames, so a cutscene at the
    /// encounter's start or hostiles that have not yet joined the fight are not taken for a won fight.
    pub(super) fn travel_resolve_step(&mut self, frame: u64) -> TravelStep {
        let mut state = match self.travel_resolve {
            Some(state) => state,
            None => {
                // The world map's trail plays first (pass 631) and the trip's encounter is entered when it ends: an
                // op that ran during the trail found no encounter and the trip's fight went unplayed (`urn_return`).
                if self.trail.is_some() {
                    return TravelStep::Wait;
                }
                if self.trip_resume.is_none() {
                    self.log(format_args!(
                        "travel-resolve: the trip has no encounter; the script goes on"
                    ));
                    return TravelStep::Done;
                }
                let was = self.autofight;
                let talk_was = self.auto_talk;
                self.autofight = Some(ENCOUNTER_REACH);
                self.auto_talk = true;
                let area = self.trip_resume.as_ref().map(|(a, _, _)| a.clone());
                self.log(format_args!(
                    "travel-resolve: the trip is in an encounter (the trip to {area:?}); autofight {ENCOUNTER_REACH}, auto talk, then its exit"
                ));
                TravelResolve {
                    started: frame,
                    exit_at: frame + ENCOUNTER_FIRST_EXIT,
                    exits: 0,
                    was,
                    talk_was,
                }
            }
        };
        if self.trip_resume.is_none() {
            self.log(format_args!(
                "travel-resolve: the encounter is over after {} frames; the trip has resumed",
                frame.saturating_sub(state.started)
            ));
            self.end_resolve(state);
            return TravelStep::Done;
        }
        if frame.saturating_sub(state.started) > TRAVEL_RESOLVE_LIMIT {
            self.log(format_args!(
                "travel-resolve: the encounter did not end in {TRAVEL_RESOLVE_LIMIT} frames; the script goes on"
            ));
            self.end_resolve(state);
            return TravelStep::Done;
        }
        if self.encounter_busy() || frame < state.exit_at {
            self.travel_resolve = Some(state);
            return TravelStep::Wait;
        }
        state.exits += 1;
        state.exit_at = frame + ENCOUNTER_EXIT_GAP;
        self.log(format_args!(
            "travel-resolve: no fight left; using the encounter's exit (try {})",
            state.exits
        ));
        self.travel_resolve = Some(state);
        TravelStep::Exit(ENCOUNTER_EXIT.to_string())
    }

    /// HARNESS ONLY: the encounter's end: the autofight reach and the auto-talk setting the hero had before it come back.
    fn end_resolve(&mut self, state: TravelResolve) {
        self.autofight = state.was;
        self.auto_talk = state.talk_was;
        self.travel_resolve = None;
    }

    /// HARNESS ONLY: whether the encounter is still busy: the hero or a living creature in the area is in combat (the exit
    /// is refused in combat), or a conversation is open (the walk to the exit waits for it).
    fn encounter_busy(&mut self) -> bool {
        if self.talk.is_some() || self.dialogue_shown() {
            return true;
        }
        let lead = self.lead();
        if self.world.is_in_combat(lead) {
            return true;
        }
        let ids: Vec<ObjectId> = self.tracked.iter().map(|t| t.object).collect();
        ids.into_iter()
            .any(|id| !self.world.is_dead(id) && self.world.is_in_combat(id))
    }

    /// The trip resumes after an encounter: the area it was going to, at its waypoint.
    pub(super) fn resume_trip(&mut self) {
        let resume = self.trip_resume.take().or_else(|| {
            let area =
                dragonage::script::funcs_object::module_string_local(&self.world, "WM_STORED_AREA");
            let wp =
                dragonage::script::funcs_object::module_string_local(&self.world, "WM_STORED_WP");
            let state = &self.world.ui().world_map;
            let path = state
                .paths
                .get(state.primary_tag())
                .cloned()
                .unwrap_or_default();
            (!area.is_empty()).then_some((area, wp, path))
        });
        if let Some((area, wp, path)) = resume {
            self.log(format_args!(
                "travel: the encounter is over, resuming the trip to {area}"
            ));
            if !self.show_travel_leg(&area, &wp, path, false) {
                self.finish_world_map_travel(&area, &wp, false);
            }
        } else {
            self.log(format_args!(
                "travel: no trip to resume after the encounter"
            ));
        }
    }

    /// The native encounter leg resumes the original route if its area cannot be loaded (0x700c48).
    fn skip_failed_encounter(&mut self) {
        if self.travelling && self.trip_resume.is_some() {
            self.travelling = false;
            self.trail = None;
            self.close_travel_map();
            self.resume_trip();
        }
    }

    /// Load the area a script asked for: its objects go into the world, and its scene is handed
    /// to the window on the next call.
    pub(super) fn switch_area(&mut self, name: &str, waypoint: &str) {
        let started = std::time::Instant::now();
        self.loading = false;
        if let Some(game) = self.game_screens.as_mut() {
            loading::close(game);
        }
        let Some(node) = self.campaign.area_node(name) else {
            println!("[play] no area {name} in this campaign");
            self.skip_failed_encounter();
            return;
        };
        let (are, environment) = (node.area.clone(), node.environment.clone());
        let area = match load_area(&self.rm, &are, &environment) {
            Ok(area) => area,
            Err(e) => {
                self.log(format_args!("loading area {are}: {e:#}"));
                self.skip_failed_encounter();
                return;
            }
        };
        // The party's followers stay in the world when the old area is left (enter_area keeps them with no area),
        // so they keep their object, tag and state, and join the new area with the party.
        self.log_party(&format!("before {are}"));
        if let Err(e) = self.world.enter_area(&area) {
            self.log(format_args!("entering area {are}: {e:#}"));
            return;
        }
        self.log_party(&format!("after the old area is left, {are}"));
        if let Some(audio) = self.audio.as_mut() {
            audio.enter_area(&are);
        }
        let hero = self.hero_model();
        let (followers, creatures) = self.party_creatures();
        let appearances = self.appearances_of(&followers);
        self.followers = followers;
        self.shown_appearances = appearances.clone();
        self.shown_worn = Some(self.worn_of_party());
        let built = match area_scene::build_instances_as(
            &self.rm,
            &area,
            hero.as_ref(),
            &creatures,
            &appearances,
            Some(&self.world),
        ) {
            Ok(built) => built,
            Err(e) => {
                self.log(format_args!("building area {are}: {e:#}"));
                return;
            }
        };
        self.hud_area = HudArea::new(&self.rm, &area);
        self.hud_feed = HudFeed::default();
        self.hud = crate::hud::build(
            &self.rm,
            &self.names,
            &mut self.world,
            &self.hud_area,
            &mut self.hud_feed,
        );
        if let Some(hud) = self.hud.as_mut() {
            hud.set_viewport_scale(self.size, self.hud_scale);
        }
        // The floaties were on the old HUD's layer
        self.floaties = Floaties::default();
        self.area = area;
        self.arrival = None;
        self.close_dialogue();
        self.talk = None;
        self.world.set_talk_running(false);
        self.pending_talks.clear();
        self.ambient_talks.clear();
        self.ambient_look.clear();
        self.dialogue_look.clear();
        // The scene's size and the time the switch took (the census reads these, see gaps/area-census.md)
        self.log(format_args!(
            "scene {are}: {} draws, {} textures, {} posed, switched in {:.0} ms",
            built.built.scene.draws.len(),
            built.built.scene.textures.len(),
            built.built.scene.poses.len(),
            started.elapsed().as_secs_f64() * 1000.0,
        ));
        self.adopt(built, Some(waypoint), false);
        self.world.gather_followers();
        self.log(format_args!("entered area {are}"));
        if let Some(trail) = self.trail.as_mut() {
            trail.loaded = true;
        }
        if std::mem::take(&mut self.travelling) {
            if let Some(module) = self.world.module() {
                self.world.fire(
                    module,
                    EventType::WORLDMAP_POST_TRANSITION,
                    ObjectId::INVALID,
                );
            }
        }
    }

    /// The appearance rows scripts gave the creatures the scene is built for (`SetAppearanceType`): the hero's, the
    /// `followers`' and the area creatures' (by their index in the area, as `track` finds their objects).
    pub(super) fn appearances_of(&self, followers: &[ObjectId]) -> Appearances {
        // By the creature's index in the area (its `are_index`), as `track` maps the instances
        let creatures: HashMap<usize, i32> = self
            .world
            .area_instances()
            .into_iter()
            .filter_map(|id| {
                let object = self.world.object(id)?;
                if object.object_type != dragonage::world::object_type::CREATURE {
                    return None;
                }
                Some((object.are_index?, self.world.appearance_override(id)?))
            })
            .collect();
        let decapitated = self
            .world
            .area_instances()
            .into_iter()
            .filter_map(|id| {
                let object = self.world.object(id)?;
                (object.decapitated
                    && object.object_type == dragonage::world::object_type::CREATURE)
                    .then_some(object.are_index?)
            })
            .collect();
        Appearances {
            decapitated,
            hero: self.world.appearance_override(self.hero),
            followers: followers
                .iter()
                .map(|&id| self.world.appearance_override(id))
                .collect(),
            creatures,
        }
    }

    /// Build the area's scene again with the models of the party's followers, when the party has
    /// changed since the scene was built (a script joined or dropped a companion) or a creature's
    /// appearance has (a shape change). The hero and the world stay where they are.
    pub(super) fn rebuild_party(&mut self) {
        let hero = self.hero_model();
        let (followers, creatures) = self.party_creatures();
        let appearances = self.appearances_of(&followers);
        let props = self.world.game().cutscene.as_ref()
            .into_iter().flat_map(|p| crate::cutscene_play::static_props(&p.cutscene));
        match area_scene::build_instances_with_props(
            &self.rm,
            &self.area,
            hero.as_ref(),
            &creatures,
            &appearances,
            Some(&self.world),
            props,
        ) {
            Ok(built) => {
                self.followers = followers;
                self.shown_appearances = appearances;
                self.shown_worn = Some(self.worn_of_party());
                self.adopt(built, None, true);
                // The models of the creatures made at run time are drawn with the followers' but are no party members
                let runtime = self.world.spawned_creatures_in_area();
                let party = self
                    .followers
                    .iter()
                    .filter(|id| !runtime.contains(id))
                    .count();
                self.log(format_args!(
                    "party models rebuilt: {party} followers, {} runtime creatures, appearances {:?}",
                    runtime.len(),
                    self.shown_appearances
                ));
            }
            Err(e) => {
                self.log(format_args!("cannot build the party's models: {e:#}"));
                // Do not retry every frame
                self.followers = followers;
                self.shown_appearances = appearances;
                self.shown_worn = Some(self.worn_of_party());
            }
        }
    }

    /// What the party's members wear, by slot and blueprint: the hero's and the followers'. A change of it (an equip, a
    /// switch of the weapon set) is one the scene's models show, so the party's models are built again (see `update`).
    pub(super) fn worn_of_party(&self) -> WornOfParty {
        std::iter::once(self.hero)
            .chain(self.followers.iter().copied())
            .map(|id| {
                let worn = self
                    .world
                    .equipment_of(id)
                    .into_iter()
                    .map(|item| (item.slot, item.template_resref))
                    .collect();
                (id, worn)
            })
            .collect()
    }

    /// The followers that need models of their own: the party's, but not the creatures the area
    /// placed (they have their instance already).
    pub(super) fn extra_followers(&self) -> Vec<ObjectId> {
        // Party members outside the area, then the creatures made at run time in it (a spawn, a summon)
        let mut ids: Vec<ObjectId> = self
            .world
            .followers()
            .into_iter()
            .filter(|&id| !self.world.in_area(id))
            .collect();
        ids.extend(self.world.spawned_creatures_in_area());
        ids
    }
}

/// The BEGIN_TRAVEL event the engine sends for a pin click, as `sp_module_travel` reads it (0x18C-0x27B) and the
/// engine builds it (`DAOrigins.exe` 0x7006f0): string 0 is the source pin's area, string 1 the target pin's area,
/// string 2 the target pin's own waypoint; integer 0 is the source pin's terrain (`terrain_types`, the pin's label
/// 0x5dc9), integer 1 the target pin's terrain, integer 2 the id of the pin's map (1 the wide open world, 5 the
/// Fade); object 0 is the source pin (0x7007ca).
fn travel_event(
    world: &dragonage::world::World,
    module: ObjectId,
    area: &str,
    waypoint: &str,
    pins: Option<&TripPins>,
) -> dragonage::events::Event {
    let (source, source_tag) = match pins {
        Some(pin) => (pin.source, pin.source_area.as_str()),
        None => {
            let area = world.current_area().unwrap_or(ObjectId::INVALID);
            (area, world.object(area).map_or("", |o| o.tag.as_str()))
        }
    };
    let [from_terrain, terrain, map_id] = trip_integers(pins, area);
    let mut event = dragonage::events::Event::new(EventType::BEGIN_TRAVEL, module, module);
    let text = |v: &str| nwscript::Variable::String(v.to_string());
    event.variables.set("event:s:0", text(source_tag));
    event.variables.set("event:s:1", text(area));
    event.variables.set("event:s:2", text(waypoint));
    event.set_int(0, from_terrain);
    event.set_int(1, terrain);
    event.set_int(2, map_id);
    event.set_object(0, source);
    event
}

/// The integers of the BEGIN_TRAVEL event: the source pin's terrain, the target pin's terrain and the pin's map id. A
/// pin click gives them (`TripPins`, the engine's own, `DAOrigins.exe` 0x7006f0). A trip without a click (a debug
/// call, the camp) keeps the inferred terrain (Denerim areas are 8, all others Plains, 4) on the wide open world (1).
fn trip_integers(pins: Option<&TripPins>, area: &str) -> [i32; 3] {
    match pins {
        Some(p) => [p.from_terrain, p.to_terrain, p.map_id],
        None => [0, if area.starts_with("den") { 8 } else { 4 }, 1],
    }
}

#[cfg(test)]
mod trip_tests {
    use super::*;

    #[test]
    fn a_pin_click_gives_the_pins_terrains_and_the_maps_id() {
        let fade = TripPins {
            source: ObjectId::INVALID,
            source_area: String::new(),
            target_index: 0,
            from_terrain: 0,
            to_terrain: 0,
            map_id: 5,
        };
        assert_eq!(trip_integers(Some(&fade), "cir300ar_fade"), [0, 0, 5]);
        let wide = TripPins {
            source: ObjectId::INVALID,
            source_area: String::new(),
            target_index: 0,
            from_terrain: 5,
            to_terrain: 2,
            map_id: 1,
        };
        assert_eq!(
            trip_integers(Some(&wide), "ntb100ar_dalish_camp"),
            [5, 2, 1]
        );
    }

    #[test]
    fn a_click_sends_the_source_pin_and_the_targets_own_empty_waypoint() {
        use std::sync::Arc;
        let resources = aurora::resman::ResMan::new(aurora::hash::HashAlgo::Fnv64);
        let world = dragonage::world::World::new(Arc::new(resources));
        let module = ObjectId(42);
        let pins = TripPins {
            source: dragonage::world_map::pin_handle(3),
            source_area: "cli400ar_city_gates".into(),
            from_terrain: 8,
            to_terrain: 8,
            map_id: 4,
            target_index: 0,
        };
        let event = travel_event(&world, module, "cli700ar_markets", "", Some(&pins));
        let field = |key| event.variables.get(key).unwrap();
        assert_eq!(event.event_type, EventType::BEGIN_TRAVEL);
        assert_eq!(event.recipient(), module);
        assert_eq!(field("event:o:0").as_object().unwrap(), pins.source);
        assert_eq!(field("event:s:0").as_str().unwrap(), "cli400ar_city_gates");
        assert_eq!(field("event:s:1").as_str().unwrap(), "cli700ar_markets");
        assert_eq!(field("event:s:2").as_str().unwrap(), "");
        assert_eq!(field("event:i:2").as_int().unwrap(), 4);
    }

    #[test]
    fn a_trip_without_a_click_keeps_the_inferred_terrain() {
        assert_eq!(trip_integers(None, "den200ar_market"), [0, 8, 1]);
        assert_eq!(trip_integers(None, "lot100ar_lothering"), [0, 4, 1]);
    }
}
