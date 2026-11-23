//! The screens: the world's requests and the game's screens that they open.
//!
//! `handle_requests` takes the requests the world made (`open_request`) and opens the screen each
//! one asks for: the journal and the codex, the inventory and the store, the party picker, the
//! world map and its pins (`open_world_map`, `toggle_area_map`, `click_pin`, `click_pin_at`), the
//! death screen, a popup. `screens_frame` runs the open screens each frame, and `game_screens`,
//! `game_modal` and `game_paused` tell which of them are open.

use dragonage::game_state::Request;
use dragonage::hud_backend::party_slots;
use dragonage::screens_backend::portrait_text::{portrait_argument, PortraitMessage};
use dragonage::world_map;
use flash::avm::Value;
use nwscript::{ObjectId, Variable};
use viewer::camera::Camera;

use crate::hud::PORTRAITS;
use crate::screens::floaty::Pointing;
use crate::screens::inventory::view_for;
use crate::screens::{charrecord, levelup, worldmap, Floaties, GameScreens};
use dragonage::screens_backend::floaty::{
    damage_number_shown, floaty_message, in_floaty_range, status_message,
};
use dragonage::screens_backend::portrait_text::portrait_message;

use super::{Play, Trail, TripPins, TRAIL_SECONDS};

/// The tutorial text's key and mouse tags (`<ZoomInMouse/>`) name the inputs the player has bound, as the load tips do:
/// the tactical-view tutorial showed "()" while they were not replaced (pass 754).
fn with_input_names(game: &crate::screens::game::GameScreens, text: &str) -> String {
    let saved = crate::options_file::saved();
    dragonage::gui_options::replace_key_tags(
        text,
        |label| dragonage::gui_options::primary_input(label, &saved),
        |id| game.talk_text(id),
    )
}

impl Play {
    /// Carry out what the world's requests ask of the app: an area transition, a screen to open or a
    /// message to show. A request the port does not open is logged.
    pub(super) fn handle_requests(&mut self) {
        // A trip that waited for the party picker at a camp goes on once the picker is closed; a picker a script opened
        // is accepted under `auto` (the camp exit's)
        self.accept_picker_for_auto();
        self.resume_camp_trip();
        // The trips' `WorldMapStartTravelling` requests stay queued for `travel_now` (they name the destination)
        for request in self.world.take_requests_but_travel_starts() {
            if request.routine == "DoAreaTransition" {
                let area = match request.args.first() {
                    Some(Variable::String(area)) => area.clone(),
                    _ => continue,
                };
                let waypoint = match request.args.get(1) {
                    Some(Variable::String(tag)) => tag.clone(),
                    _ => String::new(),
                };
                self.transition_to(&area, &waypoint);
            } else if request.routine == "WorldMapCompleteRandomEncounter" {
                self.resume_trip();
            } else if !self.open_request(&request) {
                let text: Vec<String> = request
                    .args
                    .iter()
                    .filter_map(|a| match a {
                        Variable::String(s) if !s.is_empty() => Some(s.clone()),
                        _ => None,
                    })
                    .collect();
                if !text.is_empty() {
                    self.log(format_args!("{}: {}", request.routine, text.join(" | ")));
                }
            }
        }
    }

    /// Whether a floaty above `object` is in range of the camera (see [`in_floaty_range`]). An object that is not in
    /// the world is out of range (the engine's lookup of it fails, and no floaty is made). With no camera yet, it is in range.
    fn floaty_in_range(&self, object: ObjectId) -> bool {
        let Some(eye) = self.camera_eye else {
            return true;
        };
        let Some(target) = self.world.object(object) else {
            return false;
        };
        in_floaty_range([target.position[0], target.position[1]], [eye.x, eye.y])
    }

    /// Show a portrait text next to a party member's portrait (see [`portrait_message`]). False when the object is
    /// not a member the party bar shows, or the bar is not on display (the caller logs the text).
    fn show_portrait_message(&mut self, message: &PortraitMessage) -> bool {
        if !party_slots(&self.world).contains(&message.object) {
            return false;
        }
        let argument = portrait_argument(message);
        let result = match self.hud.as_mut() {
            Some(hud) => hud.call_object(
                PORTRAITS,
                "SharedLibrary.Portrait",
                "DisplayPortraitMessage",
                &[Value::String(argument.as_str().into())],
            ),
            None => return false,
        };
        match result {
            Ok(_) => true,
            Err(e) => {
                self.log(format_args!("portrait text not shown: {e:#}"));
                false
            }
        }
    }

    /// The dispatcher of the UI requests: the routine's screen or message is shown through the GUI
    /// (the floaty layer of the HUD for `DisplayFloatyMessage` and `DisplayStatusMessage`). True when the
    /// request was shown; false when the port does not show it (the caller logs it).
    pub(super) fn open_request(&mut self, request: &Request) -> bool {
        match request.routine {
            "RequestTarget" => {
                let [Variable::Int(mask), Variable::Float(radius), Variable::Float(_), Variable::Int(event), Variable::Object(recipient), Variable::String(script)] =
                    request.args.as_slice()
                else {
                    return false;
                };
                if !self.world.contains(*recipient) || *mask == 0 {
                    return false;
                }
                self.targeting = None;
                self.script_target = Some(super::input::ScriptTarget {
                    mask: *mask,
                    radius: *radius,
                    event: dragonage::events::EventType(*event),
                    recipient: *recipient,
                    script: script.clone(),
                });
                self.log(format_args!(
                    "script targeting: event {event}, mask {mask}, radius {radius}"
                ));
                true
            }
            "DisplayFloatyMessage" => {
                let Some(message) = floaty_message(&request.args) else {
                    return false;
                };
                // The engine drops a floaty whose object is out of range of the camera, at the call: nothing is shown and
                // nothing is logged for it (it is not a failure)
                if !self.floaty_in_range(message.object) {
                    return true;
                }
                // The Gameplay options for the damage numbers (exe defaults 1 and 1; see `damage_number_shown`)
                let over_party = party_slots(&self.world).contains(&message.object);
                if !damage_number_shown(
                    message.style,
                    over_party,
                    crate::options_file::flag("GameOptions.ShowPartyDamageNumbers", true),
                    crate::options_file::flag("GameOptions.ShowHostileDamageNumbers", true),
                ) {
                    return true;
                }
                let Some(hud) = self.hud.as_mut() else {
                    return false;
                };
                if let Err(e) = self.floaties.message(hud, &message) {
                    self.log(format_args!("floaty text not shown: {e:#}"));
                }
                true
            }
            "DisplayPortraitMessage" => {
                let Some(message) = portrait_message(&request.args) else {
                    return false;
                };
                self.show_portrait_message(&message)
            }
            "DisplayStatusMessage" => {
                let (Some(message), Some(hud)) = (status_message(&request.args), self.hud.as_mut())
                else {
                    return false;
                };
                if let Err(e) = self.floaties.status(hud, &message) {
                    self.log(format_args!("status text not shown: {e:#}"));
                }
                true
            }
            "ShowDeathScreen" => {
                // The routine's int is not read yet (ROUTINES 771, question Q10); a nonzero value is taken
                // as the captured text, which is a guess.
                let captured = matches!(request.args.first(), Some(Variable::Int(n)) if *n != 0);
                self.open_death(captured);
                true
            }
            "OpenInventory" => {
                self.open_inventory(&request.args);
                true
            }
            "ShowCraftingGUI" => {
                // The routine's int is the skill ability that was used; 0 opens nothing (`FUN_00663ab0`)
                let kind = match request.args.first() {
                    Some(Variable::Int(kind)) => *kind,
                    _ => -1,
                };
                self.show_crafting(kind);
                true
            }
            "OpenItemUpgradeGUI" => {
                self.show_itemupgrade();
                true
            }
            "ShowChantersGUI" => {
                // The board's int names the board (its `jobboards` ID, 13 for Redcliffe), see `dragonage::chanters`
                let board = match request.args.first() {
                    Some(Variable::Int(board)) => *board,
                    _ => -1,
                };
                self.show_chanters(board);
                true
            }
            "BeginSlideshow" => {
                let Some(Variable::String(resref)) = request.args.first() else {
                    return false;
                };
                // The hero stands in for the speaker. It waits in the talk queue like a conversation.
                self.begin_slideshow(resref);
                true
            }
            "ShowStartMenu" => {
                // The plot `epipt_main` calls it with 1 for its credits jump (flag 18, after the slides) and 0 for
                // its main-menu jump (flag 19): the argument's meaning is read from those flag names, the exe's
                // handler (0x66a5a0) is not decoded
                let credits = matches!(request.args.first(), Some(Variable::Int(n)) if *n != 0);
                if credits {
                    self.open_plain_screen("credits");
                }
                self.log(format_args!("start menu (credits first: {credits})"));
                self.start_menu = Some(credits);
                true
            }
            "OpenStore" => {
                if let Some(Variable::Object(store)) = request.args.first() {
                    self.show_store(*store);
                }
                true
            }
            "OpenPrimaryWorldMap" => {
                self.open_world_map();
                true
            }
            "OpenFadeMap" => {
                self.open_fade_map();
                true
            }
            "ClosePrimaryWorldMap" => {
                if let Some(game) = self.game_screens.as_mut() {
                    game.close_top(worldmap::SCREEN);
                    game.close_top(worldmap::FADE_SCREEN);
                }
                true
            }
            "ShowPartyPickerGUI" => {
                let status = self.world.ui().party_picker_status;
                self.open_party_picker(status);
                true
            }
            "ShowPopup" => {
                match dragonage::screens_backend::popup::from_args(&request.args) {
                    Some(popup) => {
                        self.show_popup(popup.text, popup.kind, Some(popup.owner));
                    }
                    None => self.log(format_args!("popup: the call names no text")),
                }
                true
            }
            "BeginTrainingStep" => {
                if let Some(Variable::Int(step)) = request.args.first() {
                    self.begin_training_step(*step);
                }
                true
            }
            _ => false,
        }
    }

    /// Show the tutorial of training step `step` (`BeginTrainingStep(step, event, default)`, called by `genev_tutorial` for
    /// the Ostagar tutorials): a dialog box with the step's title and text from `trainingsteps.gda`, once per session
    /// and only while the Show tutorials option is on. GUESSED: the original draws the step in the popup layer's
    /// `TrainingTutorial_mc` (read from `Tutorials.TrainingStep`, which no host feeds yet) as a bubble that does not block
    /// the game; the port shows the same text as a box with one OK.
    pub(super) fn begin_training_step(&mut self, step: i32) {
        let on = crate::options_file::saved()
            .iter()
            .find(|(name, _)| name == "GameOptions.ShowTutorials")
            .is_none_or(|(_, value)| value.trim() != "0");
        let Some((title, text)) = dragonage::screens_backend::popup::training_step(step) else {
            self.log(format_args!("training step {step}: not in trainingsteps"));
            return;
        };
        if !on || !self.training_seen.insert(step) {
            return;
        }
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        let line = match (game.talk_text(title), game.talk_text(text)) {
            (Some(title), Some(text)) => format!("{title}\n\n{text}"),
            (None, Some(text)) | (Some(text), None) => text,
            (None, None) => return,
        };
        let line = with_input_names(game, &line);
        match crate::screens::popup::open(game, &line, 3, None) {
            Ok(()) => self.log(format_args!("training step {step} shown")),
            Err(e) => self.log(format_args!("training step {step} not shown: {e:#}")),
        }
    }

    /// Show the script's dialog box with the talk-table string `text` (ShowPopup, or the debug `popup`). The box is
    /// not shown when the string is not in the talk table.
    pub(super) fn show_popup(&mut self, text: i32, kind: i32, owner: Option<ObjectId>) {
        if self.game_screens().is_none() {
            return;
        }
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        let line = u32::try_from(text).ok().and_then(|id| game.talk_text(id));
        let Some(line) = line else {
            self.log(format_args!(
                "popup: string {text} is not in the talk table"
            ));
            return;
        };
        let line = with_input_names(game, &line);
        match crate::screens::popup::open(game, &line, kind, owner) {
            Ok(()) => self.log(format_args!("popup {text} shown: {line}")),
            Err(e) => self.log(format_args!("popup not shown: {e:#}")),
        }
    }

    /// Open the party picker for the party as it is now, with `status` (`PartyPicker` movie: 0 no use, 1 read only,
    /// 2 use). The picker's selection is applied when it is accepted (see `screens::party`).
    pub(super) fn open_party_picker(&mut self, status: i32) {
        if self.game_screens().is_none() {
            return;
        }
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        let party = self.world.party().len();
        let pool = self.world.pool_members().len();
        match self.party_picker.open(game, &self.world, status) {
            Ok(()) => self.log(format_args!(
                "party picker (status {status}): {party} in the party, {pool} in the pool"
            )),
            Err(e) => self.log(format_args!("party picker not shown: {e:#}")),
        }
    }

    /// The area map (M): opened over the world, or closed when it is the top screen.
    pub(super) fn toggle_area_map(&mut self) {
        if self.game_screens().is_none() {
            return;
        }
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        if game.shows(crate::screens::areamap::MAP) {
            game.close_top(crate::screens::areamap::MAP);
            return;
        }
        match crate::screens::areamap::open(game, &self.world, &self.hud_area) {
            Ok(()) => self.log(format_args!(
                "area map: {} ({} map texture)",
                self.hud_area.name,
                self.hud_area.map.as_deref().unwrap_or("no")
            )),
            Err(e) => self.log(format_args!("area map not shown: {e:#}")),
        }
    }

    /// Open the primary world map over the world (OpenPrimaryWorldMap, or `play worldmap`). The map is read from the
    /// install on the first opening; the player is in the area the party is in.
    pub(super) fn open_world_map(&mut self) {
        let area = self.area.resref.clone();
        // The Fade's map is the primary map only in a Fade area: out of the Fade the wide world's map shows again
        {
            let map = self.world.world_map_mut();
            if map.primary_is_fade && !map.is_fade_area(&area) {
                map.primary = None;
                map.travel = None;
            }
        }
        if let Err(e) = worldmap::load_primary(&self.rm, self.world.world_map_mut()) {
            self.log(format_args!("world map not loaded: {e:#}"));
            return;
        }
        let map = self.world.world_map_mut();
        if map.player_area().is_none() && map.pin_for_area(&area).is_some() {
            map.set_primary_player_area(area.clone());
        }
        for tag in self.world.open_guessed_pins(&area) {
            self.log(format_args!("world map: pin {tag} opened (GUESSED opener)"));
        }
        if self.game_screens().is_none() {
            return;
        }
        // The followed quest's area, which the movie marks on its pins (`Journal.ActivePlot.AreaTag`, read in
        // `WorldMap.UpdateActiveQuest` when the game option PlotAssist is on)
        let active_area = self.world.active_plot_area_tag();
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        game.set_default(
            "Journal.ActivePlot.AreaTag",
            flash::avm::HostValue::String(active_area.into()),
        );
        let pins = self
            .world
            .ui()
            .world_map
            .primary
            .as_ref()
            .map_or(0, |m| m.pins.len());
        let fade = self.world.ui().world_map.primary_is_fade;
        let opened = if fade {
            worldmap::open_fade(game, self.world.world_map_mut())
        } else {
            worldmap::open(game, self.world.world_map_mut())
        };
        match opened {
            Ok(()) => {
                self.log(format_args!("world map: {pins} pins, the player in {area}"));
                // The states the movie is fed, by state number (1 not active, which the movie hides, to 6 destroyed)
                let map = &self.world.ui().world_map;
                if let Some(primary) = map.primary.as_ref() {
                    let mut counts = [0usize; 8];
                    for (i, pin) in primary.pins.iter().enumerate() {
                        let state = map.state_of(i).unwrap_or(pin.state);
                        counts[state.clamp(0, 7) as usize] += 1;
                    }
                    self.log(format_args!("world map pin states (0..7): {counts:?}"));
                    if std::env::var_os("DAO_MAP_LOG").is_some() {
                        for (i, pin) in primary.pins.iter().enumerate() {
                            let state = map.state_of(i).unwrap_or(pin.state);
                            self.log(format_args!(
                                "  pin {i} {} state {state} at ({}, {}) icon {}",
                                pin.tag, pin.x, pin.y, pin.icon
                            ));
                        }
                    }
                }
            }
            Err(e) => self.log(format_args!("world map not shown: {e:#}")),
        }
    }

    /// OpenFadeMap, the Fade pedestal's call: the Fade's map (`fade_map.map`) is the primary map, and it opens over the
    /// world. Its pins are the Fade's islands and the Raw Fade, which a click travels to.
    pub(super) fn open_fade_map(&mut self) {
        if let Err(e) = worldmap::load_fade(&self.rm, self.world.world_map_mut()) {
            self.log(format_args!("fade map not loaded: {e:#}"));
            return;
        }
        self.open_world_map();
    }

    /// A click on the world map's pin with index `index` (the movie's pin index, the `Locations` index). The index
    /// names the pin: several pins can open one area (the Fade's three companion pins all name `Fade_Follower`).
    pub(super) fn click_pin_at(&mut self, index: usize, source_area: Option<&str>) {
        if let Err(e) = worldmap::load_primary(&self.rm, self.world.world_map_mut()) {
            self.log(format_args!("map: not loaded for the pin: {e:#}"));
            return;
        }
        if self
            .world
            .ui()
            .world_map
            .primary
            .as_ref()
            .is_some_and(|m| index < m.pins.len())
        {
            self.click_pin_index(index, source_area);
        } else {
            self.log(format_args!("map: no pin with index {index}"));
        }
    }

    /// A click on the world map's pin, found by its area or its tag (`play pin TAG`).
    pub(super) fn click_pin(&mut self, key: &str) {
        // The travel table is read with the map: a trip started before the window opened the map needs it too
        if let Err(e) = worldmap::load_primary(&self.rm, self.world.world_map_mut()) {
            self.log(format_args!("map: not loaded for the pin: {e:#}"));
            return;
        }
        let find = |state: &world_map::WorldMapState| {
            state.primary.as_ref().and_then(|m| {
                m.pins
                    .iter()
                    .find(|p| p.area.eq_ignore_ascii_case(key) || p.tag.eq_ignore_ascii_case(key))
                    .map(|p| p.index)
            })
        };
        let mut found = find(&self.world.ui().world_map);
        // The pin is on the other map: the one the area scripts made the secondary (`SetWorldMapSecondary`: `denpt_map` 0x4591
        // and the Anvil's event 38 name the Wide Open World while a city or Deep Roads map is primary; a loaded save does not
        // keep it, the Wide Open World then). The movie's swap button shows it (`WorldMapSwapMaps`), so a click on its pin
        // swaps the maps first. The primary map is brought back when the pin is on neither.
        let alt = self.world.ui().world_map.primary_alt;
        let other = self
            .world
            .ui()
            .world_map
            .secondary
            .and_then(world_map::AltMap::from_tag);
        if found.is_none() && other != alt {
            let state = self.world.world_map_mut();
            world_map::set_primary_map_for_scripts(state, &self.rm, other);
            found = find(state);
            if found.is_none() {
                world_map::set_primary_map_for_scripts(state, &self.rm, alt);
            } else {
                self.log(format_args!("map: {key} is on the secondary map: swapped"));
            }
        }
        match found {
            Some(index) => self.click_pin_index(index, None),
            None => self.log(format_args!("map: no pin for {key}")),
        }
    }

    /// Dispatch the active pin as the native movie handler does (0x700ca0). The shipped travel script
    /// resolves arrival tables and decides whether this click starts a trip, enters an area, or stays here.
    fn click_pin_index(&mut self, index: usize, source_area: Option<&str>) {
        if self.trail.is_some() {
            return;
        }
        let state = &self.world.ui().world_map;
        let Some(map) = state.primary.as_ref() else {
            return;
        };
        let pin = &map.pins[index];
        let pin_state = state.state_of(index).unwrap_or(0);
        if pin_state != world_map::STATE_ACTIVE {
            self.log(format_args!(
                "map: pin {} ({}) is not active (state {pin_state})",
                pin.tag, pin.area
            ));
            return;
        }
        // A harness click supplies the same PlayerLocation.AreaTag value that the movie receives.
        let source = state.travel_source(source_area.or_else(|| state.player_area()).unwrap_or(""));
        let from = source.map(|(_, pin)| pin);
        let pins = TripPins {
            source: source.map_or(ObjectId::INVALID, |(id, _)| id),
            source_area: from.map_or_else(String::new, |p| p.area.clone()),
            from_terrain: from.map_or(0, |p| p.terrain),
            to_terrain: pin.terrain,
            map_id: map.id,
            target_index: index,
        };
        let (area, waypoint) = (pin.area.clone(), pin.waypoint.clone());
        self.log(format_args!(
            "map: pin {} from {:?} to {area}, pin waypoint {waypoint:?}",
            pin.tag, pins.source_area
        ));
        self.world.world_map_mut().select_travel_pin(index);
        self.travel_now(&area, &waypoint, Some(pins));
    }

    pub(super) fn close_travel_map(&mut self) {
        if let Some(game) = self.game_screens.as_mut() {
            game.close_top(worldmap::SCREEN);
            game.close_top(worldmap::FADE_SCREEN);
        }
    }

    /// Start the trail of a trip (see `Trail`): the open map is fed the path and the native travel status, and it stays
    /// open until the path has ended. False when no map is open, and then the trip goes on at once.
    pub(super) fn start_trail(
        &mut self,
        area: &str,
        waypoint: &str,
        path: worldmap::TravelPath,
        encounter: bool,
    ) -> bool {
        if !self
            .game_screens
            .as_ref()
            .is_some_and(|g| g.shows(worldmap::SCREEN))
        {
            return false;
        }
        self.log(format_args!(
            "map: the trail to {area} starts (status {}, {} points before, {} after)",
            if encounter { 1 } else { 2 },
            path.before,
            path.points.len() - path.before
        ));
        self.trail = Some(Trail {
            area: area.to_string(),
            waypoint: waypoint.to_string(),
            path,
            encounter,
            requested: false,
            loaded: false,
            travelling: false,
            notified: false,
            seconds: 0.0,
        });
        true
    }

    /// The movie sends this as AnimatePathStart begins. Status 1 loads the encounter itself;
    /// status 2 sends event 92 to the module (DAOrigins.exe 0x700b90). The movie can send twice.
    fn trail_pre_transition(&mut self) {
        let Some(trail) = self.trail.as_mut() else {
            return;
        };
        if trail.requested {
            return;
        }
        trail.requested = true;
        let (area, waypoint, encounter) =
            (trail.area.clone(), trail.waypoint.clone(), trail.encounter);
        self.finish_world_map_travel(&area, &waypoint, encounter);
    }

    fn advance_trail(&mut self, dt: f32) {
        let Some(trail) = self.trail.as_mut() else {
            return;
        };
        let shown = self
            .game_screens
            .as_ref()
            .is_some_and(|g| g.shows(worldmap::SCREEN));
        trail.seconds += dt;
        if !shown || trail.seconds >= TRAIL_SECONDS {
            let seconds = trail.seconds;
            self.log(format_args!(
                "map: travel movie {} at {seconds:.1}s",
                if shown { "timed out" } else { "closed" }
            ));
            self.trail_pre_transition();
            self.trail = None;
            self.close_travel_map();
            return;
        }
        let mut ask = |name| {
            self.game_screens
                .as_mut()
                .and_then(|g| g.screens_mut().vm_of(worldmap::SCREEN))
                .and_then(|vm| vm.call_global(name, &[]).ok())
                .is_some_and(|v| v.to_boolean())
        };
        let travelling = ask("WorldMap.GetTravelling");
        let animating = ask("WorldMap.GetAnimating");
        trail.travelling |= travelling;
        if travelling && !animating && trail.loaded && !trail.notified {
            trail.notified = true;
            ask("WorldMap.AreaLoadedNotify");
        }
        if trail.travelling && !travelling && trail.notified {
            self.log(format_args!(
                "map: travel movie finished after area-load notification"
            ));
            self.trail = None;
            self.close_travel_map();
        }
    }

    /// Open the journal (J) over the world, with the quests of the plots that are set.
    pub(super) fn open_journal(&mut self) {
        self.show_journal(false, None, None);
    }

    /// A quest alert's click (`GUI.GoToQuest <resref> <completed>`): the journal opens on that quest.
    pub(super) fn open_journal_at_quest(&mut self, args: &[String]) {
        let Some(resref) = args.first() else {
            self.log(format_args!("GoToQuest without a quest"));
            return;
        };
        let completed = args
            .get(1)
            .is_some_and(|a| a.trim() == "1" || a.trim().eq_ignore_ascii_case("true"));
        self.show_journal(false, Some((resref.clone(), completed)), None);
    }

    /// Open the codex: the journal, with its codex tab fed (see `screens::codex` for why it is not the codex scene).
    /// With `entry` (the alert's `GUI.GoToCodex <resref>`) it opens on that entry (`codex::values_at_entry`).
    pub(super) fn open_codex(&mut self, entry: Option<String>) {
        self.show_journal(true, None, entry);
    }

    /// Open the journal over the world with the quests of the plots that are set, and the codex entries. With `codex`
    /// the log says what the codex lists.
    pub(super) fn show_journal(
        &mut self,
        codex: bool,
        at_quest: Option<(String, bool)>,
        at_entry: Option<String>,
    ) {
        let mut quests = self.world.journal_quests();
        let mut entries = self.world.codex_entries();
        if !codex {
            let listed: Vec<String> = quests
                .iter()
                .take(16)
                .map(|q| {
                    format!(
                        "{} ({}{})",
                        q.resref,
                        q.parent,
                        if q.completed { ", done" } else { "" }
                    )
                })
                .collect();
            self.log(format_args!(
                "journal: {} quests: {}",
                quests.len(),
                listed.join(", ")
            ));
        }
        let history = dragonage::screens_backend::journal::conversation_values(
            &self.world.ui().conversations,
        );
        let result = match self.game_screens() {
            Some(game) => {
                game.journal_history = history;
                for quest in &mut quests {
                    quest.resolve(|id| game.talk_text(id));
                }
                for entry in &mut entries {
                    entry.resolve(|id| game.talk_text(id));
                }
                if let Some(resref) = at_entry.as_deref().filter(|_| codex) {
                    crate::screens::codex::open_at_entry(game, &quests, &entries, resref)
                } else if codex {
                    crate::screens::codex::open(game, &quests, &entries)
                } else if let Some((resref, completed)) = &at_quest {
                    crate::screens::journal::open_at_quest(
                        game, &quests, &entries, resref, *completed,
                    )
                } else {
                    crate::screens::journal::open(game, &quests, &entries)
                }
            }
            None => return,
        };
        if result.is_ok() {
            // The news was handed to the movie; the next opening shows it as read
            self.world.mark_journal_read();
        }
        match result {
            Ok(()) if codex => {
                let unlocked = entries.iter().filter(|e| !e.locked).count();
                let first = crate::screens::codex::first_unlocked(&entries)
                    .map_or("none".to_string(), |e| e.resref.clone());
                // Where the unlocked entries sit in their groups' lists (`<group>.<index>`), the first few
                let mut seen: std::collections::HashMap<i64, usize> = Default::default();
                let mut places = Vec::new();
                for entry in &entries {
                    let index = seen.entry(entry.group).or_default();
                    if !entry.locked && places.len() < 6 {
                        places.push(format!("{}.{index} {}", entry.group, entry.resref));
                    }
                    *index += 1;
                }
                self.log(format_args!(
                    "codex: {} entries, {unlocked} unlocked, first {first} (the codex tab of the journal); unlocked at {}",
                    entries.len(),
                    places.join(", ")
                ));
            }
            Ok(()) => {}
            Err(e) => self.log(format_args!("journal not shown: {e:#}")),
        }
    }

    /// Open the death screen (`captured` selects its captured text).
    pub(super) fn open_death(&mut self, captured: bool) {
        let result = match self.game_screens() {
            Some(game) => crate::screens::death::open(game, captured),
            None => return,
        };
        if let Err(e) = result {
            self.log(format_args!("death screen not shown: {e:#}"));
        }
    }

    /// OpenInventory: the inventory screen for the owner the request names (the party leader when none is),
    /// looting the container it names. The arguments are (owner, container, mode); see `screens::inventory`.
    pub(super) fn open_inventory(&mut self, args: &[Variable]) {
        let object = |at: usize| match args.get(at) {
            Some(Variable::Object(id)) => *id,
            _ => ObjectId::INVALID,
        };
        // The shipped scripts pass (object 0, the placeable, mode): the first object is not always the owner (a body
        // bag's use passes the bag first and the hero second, so Take All looted the hero's worn gear). The owner is
        // the creature among the two, and the container the other object.
        let is_creature = |world: &dragonage::world::World, id: ObjectId| {
            world
                .object(id)
                .is_some_and(|o| o.object_type & dragonage::world::object_type::CREATURE != 0)
        };
        let (first, second) = (object(0), object(1));
        let (owner, container) =
            if is_creature(&self.world, second) && !is_creature(&self.world, first) {
                (second, first)
            } else {
                (first, second)
            };
        self.show_inventory(owner, container);
    }

    /// Open the inventory screen for `owner` (the party leader when invalid), looting `container` when it is valid.
    pub(super) fn show_inventory(&mut self, owner: ObjectId, container: ObjectId) {
        if self.game_screens().is_none() {
            return;
        }
        let Some(view) = view_for(&self.world, owner, container) else {
            self.log(format_args!("inventory: no creature to show"));
            return;
        };
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        if let Err(e) = self.inventory.open(game, &mut self.world, view) {
            self.log(format_args!("inventory not shown: {e:#}"));
        }
    }

    /// Open the item examine screen (`itemexamine.gfx`) for the item token the inventory's radial menu named: the
    /// message is `(token, left or right side, ...)`; the movie reads `GUIItemExamine.ItemToken` and `RightSide`.
    fn show_item_examine(&mut self, args: &[String]) {
        let Some(token) = args.first() else {
            return;
        };
        let right = args
            .get(1)
            .and_then(|a| a.parse::<f64>().ok())
            .unwrap_or(0.0);
        let check = args
            .get(2)
            .and_then(|a| a.parse::<f64>().ok())
            .unwrap_or(0.0);
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        // The screen reads the item's fields (`<token>.Name`, `.Description`, ...) once, while it starts. The open
        // inventory's feed sets them on every screen, but only from the next frame on, so the page showed its
        // "Lorem ipsum" placeholders. They are set here as the screen's start values.
        let item = dragonage::screens_backend::inventory::entry_of_token(token).and_then(|entry| {
            [
                dragonage::screens_backend::inventory::MOVIE,
                dragonage::screens_backend::store::MOVIE,
            ]
            .iter()
            .find_map(|movie| match game.screen_value(movie, entry) {
                flash::avm::HostValue::Number(n) => Some(nwscript::ObjectId(n as u32)),
                _ => None,
            })
        });
        self.open_examine(token, right, check, item);
    }

    /// Open the item examine screen on `token` for `item` (`right` the side, `check` the requirement check flag). HARNESS
    /// (`play examine`) and the inventory's radial both come here.
    pub(super) fn open_examine(
        &mut self,
        token: &str,
        right: f64,
        check: f64,
        item: Option<ObjectId>,
    ) {
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        let item_values = item
            .map(|item| {
                dragonage::screens_backend::inventory::examine_values(&mut self.world, token, item)
            })
            .unwrap_or_default();
        let mut values = vec![
            (
                "GUIItemExamine.CheckRequirements".to_string(),
                flash::avm::HostValue::Number(check),
            ),
            (
                "GUIItemExamine.ItemToken".to_string(),
                flash::avm::HostValue::String(token.into()),
            ),
            (
                "GUIItemExamine.RightSide".to_string(),
                flash::avm::HostValue::Number(right),
            ),
        ];
        values.extend(item_values);
        if let Err(e) = game.open_with("itemexamine", &values) {
            self.log(format_args!("item examine not shown: {e:#}"));
        }
    }

    /// Open the store screen for the store object `store` (OpenStore). Logged, and nothing opens, if the object is
    /// not a store the port made (see `World::open_store`).
    pub(super) fn show_store(&mut self, store: ObjectId) {
        if self.world.store_def(store).is_none() {
            self.log(format_args!("store: object {} is not a store", store.0));
            return;
        }
        if self.game_screens().is_none() {
            return;
        }
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        let view = dragonage::screens_backend::store::View { store };
        if let Err(e) = self.shop.open(game, &mut self.world, view) {
            self.log(format_args!("store not shown: {e:#}"));
        }
    }

    /// Open the crafting screen for the party's selected character (ShowCraftingGUI). The exe opens it only for a
    /// nonzero argument (`FUN_00663ab0` tests it, see gaps/playthrough-blockers.md Pass 268), so 0 opens nothing.
    pub(super) fn show_crafting(&mut self, kind: i32) {
        if kind == 0 {
            self.log(format_args!("crafting: ShowCraftingGUI(0) opens nothing"));
            return;
        }
        let Some(owner) = self.world.hero() else {
            self.log(format_args!("crafting not shown: no hero"));
            return;
        };
        if self.game_screens().is_none() {
            return;
        }
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        match self.crafting.open(game, &mut self.world, owner, kind) {
            Ok(()) => {
                let skill = self.crafting.skill().unwrap_or_default();
                let tab =
                    crate::screens::crafting::tab_name(dragonage::rules::crafting::group_of(skill));
                self.log(format_args!(
                    "crafting: opened on the {tab} tab (rank {skill}, ShowCraftingGUI({kind}))"
                ));
            }
            Err(e) => self.log(format_args!("crafting not shown: {e:#}")),
        }
    }

    /// Open the item upgrade screen over the world (OpenItemUpgradeGUI, 0x65ac40). The movie lists the party's worn
    /// items and the backpack's with rune slots, and the runes the backpack carries (see
    /// `dragonage::screens_backend::itemupgrade`).
    pub(super) fn show_itemupgrade(&mut self) {
        if self.game_screens().is_none() {
            return;
        }
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        match self.itemupgrade.open(game, &mut self.world) {
            Ok(()) => self.log(format_args!("itemupgrade: opened (OpenItemUpgradeGUI)")),
            Err(e) => self.log(format_args!("itemupgrade not shown: {e:#}")),
        }
    }

    /// Open the chanters' board `board` over the world (ShowChantersGUI). The movie lists the board's plots that are
    /// posted or accepted (see `dragonage::chanters`).
    pub(super) fn show_chanters(&mut self, board: i32) {
        if self.game_screens().is_none() {
            return;
        }
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        match self.chanters.open(game, &mut self.world, board) {
            Ok(rows) => self.log(format_args!(
                "chanters: board {board} opened with {rows} plots (ShowChantersGUI({board}))"
            )),
            Err(e) => self.log(format_args!("chanters not shown: {e:#}")),
        }
    }

    /// The GUI screens over the world, made the first time one is opened. None when they cannot be made.
    pub(super) fn game_screens(&mut self) -> Option<&mut GameScreens> {
        if self.game_screens.is_none() {
            match GameScreens::new(self.rm.clone(), &self.names) {
                Ok(screens) => self.game_screens = Some(screens),
                Err(e) => {
                    self.log(format_args!("no GUI screens: {e:#}"));
                    return None;
                }
            }
        }
        let screens = self.game_screens.as_mut()?;
        screens.saving_enabled = self.world.player_saving_enabled();
        Some(screens)
    }

    /// Whether a GUI screen over the world takes the input.
    pub(super) fn game_modal(&self) -> bool {
        self.game_screens.as_ref().is_some_and(GameScreens::modal)
    }

    /// Whether the world is paused: the in-game menu or the death screen is open, or the player paused the game
    /// with Space.
    pub(super) fn game_paused(&self) -> bool {
        self.user_paused || self.game_screens.as_ref().is_some_and(GameScreens::paused)
    }

    /// Whether the player paused the game with Space (the tests ask).
    #[cfg(test)]
    pub fn user_paused(&self) -> bool {
        self.user_paused
    }

    /// Run the GUI screens for a frame, and show the floaties (the pause state, and their positions).
    pub(super) fn screens_frame(&mut self, dt: f32, camera: &Camera) {
        self.advance_trail(dt);
        let size = self.size;
        // An Options screen's OK changes the difficulty of the game that runs (the combat rules read the
        // world's `Difficulty` on each attack), not only the next new game
        if let Some(difficulty) = self
            .game_screens
            .as_mut()
            .and_then(|g| g.take_live_difficulty())
        {
            self.world.set_difficulty(difficulty);
            self.log(format_args!(
                "difficulty {difficulty} (set in the Options screen)"
            ));
        }
        // The Gameplay gore switch (committed in the Options screen) reaches the running world at once
        self.world
            .set_show_gore(crate::options_file::flag("GameOptions.ShowGore", true));
        if let Some(level) = self
            .game_screens
            .as_mut()
            .and_then(|g| g.take_live_graphics_detail())
        {
            self.world.set_graphics_detail(level);
        }
        if let Some(show) = self
            .game_screens
            .as_mut()
            .and_then(|g| g.take_live_special_move_floaties())
        {
            self.world.set_special_move_floaties(show);
        }
        // The death screen opens once for a wipe of the party (every member dead); it is shown again only
        // after a member is alive again
        let wiped = self.world.party_wiped();
        if wiped && !self.death_shown {
            self.death_shown = true;
            let enemies: Vec<String> = self
                .world
                .combat_enemies()
                .into_iter()
                .map(|id| {
                    let resref = self
                        .world
                        .object(id)
                        .map(|o| o.resref.clone())
                        .unwrap_or_default();
                    format!("{id:?} {resref}")
                })
                .collect();
            let party: Vec<String> = self
                .world
                .party()
                .into_iter()
                .map(|id| {
                    format!(
                        "{id:?} dead {} dying {}",
                        self.world.is_dead(id),
                        self.world.is_dying(id)
                    )
                })
                .collect();
            self.log(format_args!(
                "the party is dead: the death screen (party {party:?}; enemies in combat {enemies:?})"
            ));
            self.open_death(false);
        } else if !wiped {
            self.death_shown = false;
        }
        let paused = self.game_paused();
        if let Some(game) = self.game_screens.as_mut() {
            // The save screen's name prompt starts with the area's name
            game.set_area_name(&self.hud_area.name);
            self.inventory.feed(game, &mut self.world);
            self.shop.feed(game, &mut self.world);
            self.crafting.feed(game, &mut self.world);
            self.chanters.feed(game, &self.world);
            self.itemupgrade.feed(game, &mut self.world);
        }
        // The creatures the open screens show are fed before they run this frame
        if let Some(game) = self.game_screens.as_mut() {
            charrecord::feed(game, &mut self.world);
            levelup::feed(game, &mut self.world);
            crate::screens::tactics::feed(game, &mut self.world);
            crate::screens::journal::read_group_expansion(game, &mut self.world);
            self.party_picker.feed(game, &mut self.world);
            if game.shows(worldmap::SCREEN) {
                let trail = self.trail.as_ref().map(|t| (&t.path, t.encounter));
                worldmap::feed(game, &self.world.ui().world_map, trail);
            }
            if game.shows(worldmap::FADE_SCREEN) {
                worldmap::feed_fade(game, &self.world.ui().world_map);
            }
            if game.shows(crate::screens::areamap::MAP) {
                crate::screens::areamap::feed(game, &mut self.world, &self.hud_area);
            }
        }
        self.play_picker_changes();
        let messages = match self.game_screens.as_mut() {
            Some(game) => game.update((dt * 1000.0) as u32, size),
            None => Vec::new(),
        };
        let answer = self
            .game_screens
            .as_mut()
            .and_then(GameScreens::take_popup_answer);
        if let (Some(answer), Some(module)) = (answer, self.world.module()) {
            self.log(format_args!(
                "popup answered: kind {}, button {}",
                answer.kind, answer.button
            ));
            let controlled = self
                .world
                .selected_members()
                .first()
                .copied()
                .unwrap_or(ObjectId::INVALID);
            let event = dragonage::screens_backend::popup::result_event(module, controlled, answer);
            self.world.signal_event(event, None);
        }
        if self
            .game_screens
            .as_mut()
            .is_some_and(GameScreens::take_resurrect)
        {
            let brought_back = self.world.resurrect_party();
            self.log(format_args!(
                "the party resumes: {brought_back} brought back"
            ));
        }
        for line in self.inventory.handle(&mut self.world, &messages) {
            self.log(format_args!("inventory: {line}"));
        }
        for line in self
            .shop
            .handle(self.game_screens.as_mut(), &mut self.world, &messages)
        {
            self.log(format_args!("store: {line}"));
        }
        for line in self
            .crafting
            .handle(self.game_screens.as_mut(), &mut self.world, &messages)
        {
            self.log(format_args!("crafting: {line}"));
        }
        for line in self.itemupgrade.handle(&mut self.world, &messages) {
            self.log(format_args!("itemupgrade: {line}"));
        }
        for line in self
            .chanters
            .handle(self.game_screens.as_mut(), &mut self.world, &messages)
        {
            self.log(format_args!("chanters: {line}"));
        }
        for message in &messages {
            if let Some(line) = dragonage::screens_backend::codex::apply_read_message(
                &mut self.world,
                &message.name,
                &message.args,
            ) {
                self.log(format_args!("codex: {line}"));
            }
        }
        let picked = match self.game_screens.as_mut() {
            Some(game) => self.party_picker.handle(game, &mut self.world, &messages),
            None => Vec::new(),
        };
        for line in picked {
            self.log(format_args!("{line}"));
        }
        for message in messages {
            self.log(format_args!(
                "screen message {} {:?}",
                message.name, message.args
            ));
            match message.name.as_str() {
                "GUI.GoToLevelUp" => match message.args.first().and_then(|a| a.parse::<f64>().ok())
                {
                    Some(id) => self.open_level_up(ObjectId(id as u32)),
                    None => self.log(format_args!("level-up without a creature")),
                },
                // The journal's Make Active button (`Journal.SetActiveQuest <resref>`)
                "Journal.SetActiveQuest" => match message.args.first() {
                    Some(resref) => {
                        self.world.set_active_plot(resref);
                        self.log(format_args!("journal: {resref} is the active quest"));
                    }
                    None => self.log(format_args!("SetActiveQuest without a quest")),
                },
                // The world map's area map button (`GUI.SetFullScreenGUI Map`) and its swap button
                "GUI.SetFullScreenGUI" => match message.args.first() {
                    Some(screen) => self.set_full_screen(screen),
                    None => self.log(format_args!("SetFullScreenGUI without a screen")),
                },
                // The world map's close: the module hears WORLD_MAP_CLOSED (the argument says whether a trip closed it)
                "WorldMap.WorldMapPreTransition" => self.trail_pre_transition(),
                "WorldMap.WorldMapClosed" => {
                    dragonage::screens_backend::areamap::map_closed(&mut self.world);
                }
                "WorldMap.WorldMapSwapMaps" => {
                    let swapped =
                        dragonage::world_map::swap_maps(self.world.world_map_mut(), &self.rm);
                    self.log(format_args!("world map: maps swapped: {swapped}"));
                }
                // A drop on a quickslot of the abilities book's or the inventory's quickbar
                name if name.ends_with(".SetQuickslot") => self.set_quickslot(&message.args),
                // The item radial's Inspect: the examine screen over the inventory, reading the item's token
                "GUIItemExamine.ShowItemExamine" => self.show_item_examine(&message.args),
                // The arrows of the abilities book; the inventory's paper doll takes its own (handled above)
                "GUI.SelectNextCharacterMessage" if !self.inventory.is_open() => {
                    self.step_abilities_subject(true)
                }
                "GUI.SelectPreviousCharacterMessage" if !self.inventory.is_open() => {
                    self.step_abilities_subject(false)
                }
                // A click on a pin of the world map. The movie's PinClicked sends the player's area and the pin's index
                // in the map (verified: `["lot100ar_lothering", "2"]` for the Dalish pin, index 2); the index names the pin.
                "GameModeController.AreaTransition" => {
                    match message.args.get(1).and_then(|a| a.parse::<usize>().ok()) {
                        Some(index) => {
                            self.click_pin_at(index, message.args.first().map(String::as_str))
                        }
                        None => self.log(format_args!("map: a click with no pin index")),
                    }
                }
                _ => {
                    if let Some(game) = self.game_screens.as_mut() {
                        levelup::answer(game, &mut self.world, &message);
                        crate::screens::tactics::answer(game, &mut self.world, &message);
                    }
                }
            }
        }
        let highlighting = self.highlight_held();
        self.world.set_pending_ability(self.targeting);
        let Some(hud) = self.hud.as_mut() else {
            return;
        };
        // The PAUSED title is for the paused world: a screen over the menu is not drawn opaque everywhere, and the
        // title showed faintly through its header (Options, Load; pass 212)
        let covered = self
            .game_screens
            .as_ref()
            .is_some_and(GameScreens::covers_pause_title);
        Floaties::pause(hud, paused && !covered, self.user_paused && !covered);
        // A paused world does not age its floaties
        let dt = if paused { 0.0 } else { dt };
        self.floaties.place(hud, &self.world, camera, size, dt);
        // The names and health bars: in the game modes the engine shows them in (not in a conversation, a cutscene
        // or over a GUI screen)
        let stats_on = self.talk.is_none()
            && self.world.game().cutscene.is_none()
            && !self.game_screens.as_ref().is_some_and(GameScreens::modal);
        // The plates are up for the creature under the cursor, and for all while the HighlightObjects key (Tab) is held
        let pointing = Pointing {
            hovered: self
                .hover
                .and_then(|i| self.tracked.get(i))
                .map(|t| t.object),
            highlighting,
        };
        self.floaties
            .stats(hud, &mut self.world, camera, size, stats_on, pointing);
    }
}
