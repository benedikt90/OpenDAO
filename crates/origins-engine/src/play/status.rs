//! The status line of the play, for the scripted runs: one line on the game's state (the hero, the
//! conversation, the creatures off their post or in combat, and the creature tagged by the script).

use dragonage::actions::Body;
use glam::Vec3;

use crate::area_scene::InstanceKind;

use super::Play;

impl Play {
    /// Whether a cutscene plays. A save holds no cutscene (none of the real saves has a cutscene field), so a save
    /// written now loads without it, and the cutscene's end script (the Redcliffe night's `gen00cs_cutscene_end`
    /// sets the plot flag that starts the siege, pass 536) never runs.
    pub fn cutscene_playing(&self) -> bool {
        self.cutscene.is_some()
    }

    /// Whether a cinematic is active or is about to take control of the scene.
    pub fn cinematic_active(&self) -> bool {
        self.cutscene.is_some() || self.world.game().cutscene.is_some()
    }

    /// Keep menus usable while the cinematic owns the world.
    pub fn cinematic_input_blocked(&self) -> bool {
        (self.cinematic_active() || self.movie_handoff.is_some()) && !self.game_modal()
    }

    /// Dialogue and cinematics own the pointer; only their UI receives it.
    pub(super) fn world_pointer_blocked(&self) -> bool {
        self.cinematic_active() || self.movie_handoff.is_some() || self.dialogue_open()
    }

    /// World hover and selection presentation yield to both cinematics and modal screens.
    pub(super) fn world_hover_blocked(&self) -> bool {
        self.world_pointer_blocked() || self.game_modal()
    }

    /// Stop a cutscene's movie before an underlying screen can consume Escape.
    pub fn skip_cinematic_movie(&mut self) -> bool {
        let Some(cutscene) = self.cutscene.as_mut().filter(|cutscene| cutscene.movie_playing()) else {
            return self.movie_handoff.is_some();
        };
        self.movie_handoff = cutscene.stop_movie_with_picture();
        cutscene.stop_started_sounds(&mut self.world);
        // The movie holds the cutscene clock. Advance the enclosing cutscene as the same
        // Escape does, so a movie-only intro does not leave its scene waiting in silence.
        if self.cutscene.as_mut().is_some_and(|cutscene| cutscene.skip_to_marker(&mut self.world)) {
            return true;
        }
        if let Some(cutscene) = self.cutscene.take() {
            cutscene.skip(&mut self.world);
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn cinematic_movie_playing(&self) -> bool {
        self.cutscene.as_ref().is_some_and(|cutscene| cutscene.movie_playing())
    }

    pub fn player_saving_enabled(&self) -> bool {
        self.world.player_saving_enabled()
    }

    #[cfg(test)]
    pub fn visible_reply_strrefs(&self) -> Vec<u32> {
        self.talk.as_ref().filter(|_| self.dialogue_shown() && !self.dialogue_line_in_progress())
            .map(|talk| talk.replies.iter().map(|&i| talk.conv.nodes[i].text.strref).collect())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn holds_dialogue_shot(&self) -> bool {
        self.talk.as_ref().and_then(|talk| talk.held_cut.as_ref())
            .is_some_and(|cut| cut.has_camera())
    }

    #[cfg(test)]
    pub fn current_cutscene(&self) -> Option<&dragonage::game_state::CutscenePlayback> {
        self.world.game().cutscene.as_ref()
    }

    /// The world's clock, which stands still while the game is paused (the tests read it).
    #[cfg(test)]
    pub fn world_time(&self) -> std::time::Duration {
        self.world.now()
    }

    /// Open the world map and start a trail on it (`true`), or drop the trail and leave the map open (`false`): a
    /// test's stand-in for a pin click, whose trip would load an area.
    #[cfg(test)]
    pub fn test_trail(&mut self, on: bool) -> bool {
        if on {
            self.open_world_map();
            self.start_trail(
                "test",
                "test",
                crate::screens::worldmap::TravelPath {
                    points: vec![(0.0, 0.0), (30.0, 0.0)],
                    before: 0,
                },
                false,
            )
        } else {
            self.trail.take().is_some()
        }
    }

    /// The value of the ActionScript variable `path` of the HUD movie `movie` (`quickbar`, `portraits`), for the
    /// development log and the tests. "no screen" without a HUD or when the movie is not on it.
    #[cfg(test)]
    pub fn hud_value(&mut self, movie: &str, path: &str) -> String {
        self.hud.as_mut().map_or_else(
            || "no screen".to_string(),
            |hud| hud.eval_screen(movie, path),
        )
    }

    /// The party, and the members selected in it (for the tests of the selection).
    #[cfg(test)]
    pub fn party_and_selection(&self) -> (Vec<nwscript::ObjectId>, Vec<nwscript::ObjectId>) {
        (self.world.party(), self.world.selected_members())
    }

    /// The texts the top game screen draws (for the tests of the screens).
    #[cfg(test)]
    pub fn screen_texts(&self) -> Vec<String> {
        self.game_screens
            .as_ref()
            .map(|g| g.top_texts())
            .unwrap_or_default()
    }

    /// A value of a HUD movie (for the tests).
    #[cfg(test)]
    pub fn hud_host_value(&self, movie: &str, name: &str) -> flash::avm::HostValue {
        self.hud
            .as_ref()
            .map_or(flash::avm::HostValue::Null, |hud| hud.value_of(movie, name))
    }

    /// Set a value of a HUD movie, as its script's `SetValue` does (a test's stand-in for a rollover).
    #[cfg(test)]
    pub fn set_hud_value(&mut self, movie: &str, name: &str, value: flash::avm::HostValue) {
        if let Some(hud) = self.hud.as_mut() {
            hud.set_value_of(movie, name, value);
        }
    }

    /// A creature's weapon set in use, its worn items and the other set's weapons, each as slot:template (the status
    /// lines show them: a switch of the set changes which are worn).
    fn weapon_sets_of(&self, id: nwscript::ObjectId) -> (i32, Vec<String>, Vec<String>) {
        let worn = self
            .world
            .equipment_of(id)
            .into_iter()
            .map(|e| format!("{}:{}", e.slot, e.template_resref))
            .collect();
        let other = self
            .world
            .other_set_of(id)
            .into_iter()
            .map(|(slot, item)| {
                let resref = self
                    .world
                    .object(item)
                    .map(|o| o.resref.clone())
                    .unwrap_or_default();
                format!("{slot}:{resref}")
            })
            .collect();
        (self.world.active_weapon_set_of(id), worn, other)
    }

    /// One line on the game's state, for scripted runs: the hero, the conversation, the creatures
    /// that are off their post or in combat, and the creature tagged `tag`.
    pub fn status(&mut self, tag: &str) -> String {
        let at = |id| {
            self.world
                .object(id)
                .map(|o| o.position)
                .unwrap_or_default()
        };
        let hero = at(self.hero);
        let mut text = format!(
            "area {} hero {:.1},{:.1},{:.1} health {:.0}/{:.0} talk {} dialogue {} cutscene {} hud {} map {:?} bounds {:?} speaking {} difficulty {} errors {} level {:.0} xp {:.0} combat mode {}",
            self.area.resref,
            hero[0],
            hero[1],
            hero[2],
            self.world
                .creature_property(self.hero, dragonage::rules::tables::HEALTH, 3),
            self.world
                .creature_property(self.hero, dragonage::rules::tables::HEALTH, 1),
            self.talk.is_some(),
            self.dialogue_open(),
            self.cutscene.is_some(),
            self.hud.is_some() && self.hud_shown,
            self.hud_area.map,
            self.hud_area.bounds,
            self.world.speaking_lines().len(),
            self.world.difficulty(),
            self.world.stats().errors.len(),
            self.world
                .creature_property(self.hero, dragonage::rules::tables::LEVEL, 3),
            self.world
                .creature_property(self.hero, dragonage::rules::tables::EXPERIENCE, 3),
            self.world.in_combat_mode(),
        );
        // The hero's abilities and its four point pools (attribute, skill, talent, specialization)
        let abilities = self.world.creature_ability_list(self.hero);
        let pool = |world: &mut dragonage::world::World, property: i32| {
            world.creature_property(self.hero, property, 1)
        };
        let pools = [
            dragonage::chargen::POOL_ATTRIBUTES,
            dragonage::chargen::POOL_SKILLS,
            dragonage::chargen::POOL_TALENTS,
            dragonage::chargen::POOL_SPECIALIZATION,
        ]
        .map(|p| pool(&mut self.world, p));
        text.push_str(&format!(
            " abilities {abilities:?} pools {:.0}/{:.0}/{:.0}/{:.0} poultices {}",
            pools[0],
            pools[1],
            pools[2],
            pools[3],
            self.poultices_carried()
        ));
        // The hero's appearance row (SetAppearanceType; a shape change's), its effects as (type, ability) and the
        // modal abilities that are on among them
        let effects = self.world.effect_summary(self.hero);
        let modal: Vec<i32> = effects
            .iter()
            .map(|&(_, ability)| ability)
            .filter(|&ability| ability != 0 && self.world.is_modal_ability(self.hero, ability))
            .collect();
        text.push_str(&format!(
            " appearance {:?} effects {effects:?} modal {modal:?}",
            self.world.appearance_override(self.hero)
        ));
        // The party's tags and positions, to aim a `play send` at a member
        let members: Vec<String> = self
            .world
            .party()
            .into_iter()
            .filter_map(|member| {
                let o = self.world.object(member)?;
                Some(format!(
                    "{} {:.1},{:.1}",
                    o.tag, o.position[0], o.position[1]
                ))
            })
            .collect();
        text.push_str(&format!(" members [{}]", members.join(", ")));
        text.push_str(&format!(
            " followers [{}]",
            self.world.non_party_follower_status().join(", ")
        ));
        // The live location zones (persistent AOEs): one line each, for the save round-trip checks
        for line in self.world.aoe_status() {
            text.push_str(&format!("\n  {line}"));
        }
        // The event queue's length (signalled and delayed), for the save round-trip checks (Pass 467)
        text.push_str(&format!("\n  queue {}", self.world.pending_events()));
        for member in self.world.party() {
            text.push_str(&format!(
                " [{member:?} {}]",
                self.world.debug_inventory(member)
            ));
        }
        // The movie is looked up in the HUD's screens, then in the screens the play view opened (the tactics
        // screen, the level-up): "no screen" from the HUD means the latter.
        if let Some(spec) = std::env::var_os("ORIGINS_HUD_VAR") {
            // movie:path[,movie:path]: the movie's variable, for the development log
            for item in spec.to_string_lossy().split(',') {
                if let Some((movie, path)) = item.split_once(':') {
                    let mut value = self.hud.as_mut().map_or_else(
                        || "no screen".to_string(),
                        |hud| hud.eval_screen(movie, path),
                    );
                    if value == "no screen" {
                        if let Some(game) = self.game_screens.as_mut() {
                            value = game.eval_screen(movie, path);
                        }
                    }
                    text.push_str(&format!("\n  eval {movie} {path} = {value}"));
                }
            }
        }
        if let Some(spec) = std::env::var_os("ORIGINS_HUD_DUMP") {
            if let Some((movie, under)) = spec.to_string_lossy().split_once(':') {
                let mut lines = self
                    .hud
                    .as_ref()
                    .map_or_else(Vec::new, |hud| hud.dump_screen(movie, under));
                if lines.is_empty() {
                    if let Some(game) = self.game_screens.as_ref() {
                        lines = game.dump_screen(movie, under);
                    }
                }
                for line in lines {
                    text.push_str(&format!("\n  clip {line}"));
                }
            }
        }
        if let (Some(hud), Some(under)) = (self.hud.as_ref(), std::env::var_os("ORIGINS_GUI_DUMP")) {
            for line in hud.dump_top(&under.to_string_lossy()) {
                text.push_str(&format!("\n  clip {line}"));
            }
        }
        // Script health and plot flags: VM errors, unimplemented routines, and the flags the scripts
        // and the conversations set (both use the world's plot store)
        let stats = self.world.stats();
        let script_flags = self.world.script_plot_flags();
        text.push_str(&format!(
            "\n  world scripts {} vm_errors {} unimplemented {} calls {} script_plot_flags {}",
            stats.scripts.len(),
            stats.errors.len(),
            stats.unimplemented.len(),
            stats.unimplemented.values().sum::<u64>(),
            script_flags.len(),
        ));
        for error in stats.errors.iter().rev().take(3) {
            text.push_str(&format!(
                "\n  vm_error {}",
                error.chars().take(200).collect::<String>()
            ));
        }
        let mut ranked: Vec<(&String, &u64)> = stats.unimplemented.iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        for (name, count) in ranked.iter().take(5) {
            text.push_str(&format!("\n  unimplemented {name} x{count}"));
        }
        if !script_flags.is_empty() {
            text.push_str(&format!(
                "\n  plots {:?}",
                script_flags.iter().collect::<Vec<_>>()
            ));
        }
        // Machine-readable snapshot of positive flags in the stored plot table. Do not use
        // script_plot_flags here: that view is a human/debug projection, not the persisted store.
        let stored_flags = self.world.plot_flags().set_flags_by_guid();
        let valid_guids = stored_flags
            .iter()
            .all(|(guid, _)| guid.len() == 32 && guid.bytes().all(|b| b.is_ascii_hexdigit()));
        if valid_guids {
            text.push_str(&format!("\n  stored_plot_flags_v1 {}", stored_flags.len()));
            for (guid, flag) in stored_flags {
                text.push_str(&format!(" {guid}:{flag}"));
            }
        } else {
            // Preserve evidence of an invalid stored key instead of silently dropping it.
            text.push_str("\n  stored_plot_flags_v1 unavailable");
        }
        let lead = self.lead();
        let selected = self.world.selected_members();
        for member in self.world.party() {
            let Some((tag, position)) = self
                .world
                .object(member)
                .map(|o| (o.tag.clone(), o.position))
            else {
                continue;
            };
            let drawn = self.tracked.iter().find(|t| t.object == member);
            let head = self
                .world
                .current_command(member)
                .map(|c| format!("{:?} {:?}", c.borrow().status, c.borrow().body));
            text.push_str(&format!("\n  head {head:?}"));
            if let Some(cmd) = self.world.current_command(member) {
                if let Body::Attack { target } = cmd.borrow().body {
                    let tag = self
                        .world
                        .object(target)
                        .map(|o| o.tag.clone())
                        .unwrap_or_default();
                    text.push_str(&format!("\n  attacking {target:?} {tag}"));
                }
            }
            let sets = self.weapon_sets_of(member);
            text.push_str(&format!(
                "\n  party {} {:.1},{:.1} health {:.0} mana {:.0}/{:.0} lead {} selected {} drawn {:?} combat {} queue {} acting {} draws {} poses {} at {:?} set {} worn {:?} other {:?}",
                tag,
                position[0],
                position[1],
                self.world
                    .creature_property(member, dragonage::rules::tables::HEALTH, 3),
                self.world.creature_property(member, dragonage::rules::tables::MANA_STAMINA, 3),
                self.world.creature_property(member, dragonage::rules::tables::MANA_STAMINA, 1),
                member == lead,
                selected.contains(&member),
                drawn.map(|t| (t.drawn, t.ready.is_some())),
                self.world.is_in_combat(member),
                self.world.command_queue(member).len(),
                self.acting.contains_key(&member),
                drawn.map_or(0, |t| t.draws.len()),
                drawn.map_or(0, |t| t.poses.len()),
                drawn.and_then(|t| t.last.map(|m| m.transform_point3(Vec3::ZERO))),
                sets.0,
                sets.1,
                sets.2,
            ));
        }
        // The creatures the scripts made (the army's undead): each live or dead one, with its position,
        // combat flag, queue and head command. They are not in the tracked list, so the loop below misses them.
        for id in self.world.spawned_creatures_in_area() {
            let Some(o) = self.world.object(id) else {
                continue;
            };
            let head = self
                .world
                .current_command(id)
                .map(|c| format!("{:?}", c.borrow().body));
            text.push_str(&format!(
                "\n  spawned {id:?} {} {:.1},{:.1},{:.1} dead {} combat {} queue {} head {head:?}",
                o.resref,
                o.position[0],
                o.position[1],
                o.position[2],
                self.world.is_dead(id),
                self.world.is_in_combat(id),
                self.world.command_queue(id).len(),
            ));
        }
        // `status TAG` also names a creature by its tag, whether or not it is tracked or near the hero: each object
        // with the tag (up to 10), its area, hostility to the hero, combat state, health, dead flag and the head of its
        // command queue. A fight's far side (Branka, 185 m from the trigger) is read through this row.
        if !tag.is_empty() && !tag.starts_with("near ") {
            for id in self
                .world
                .objects_with_tag(tag)
                .to_vec()
                .into_iter()
                .take(10)
            {
                let Some(o) = self.world.object(id) else {
                    continue;
                };
                if o.object_type & dragonage::world::object_type::CREATURE == 0 {
                    continue;
                }
                let (area, position) = (o.area, o.position);
                let hostile = self.world.is_hostile_to(self.hero, id);
                let health = self
                    .world
                    .creature_property(id, dragonage::rules::tables::HEALTH, 3);
                let max = self
                    .world
                    .creature_property(id, dragonage::rules::tables::HEALTH, 1);
                let head = self.world.current_command(id).map(|c| {
                    let cmd = c.borrow();
                    let target = match cmd.body {
                        Body::Attack { target } => self
                            .world
                            .object(target)
                            .map(|o| format!(" ({})", o.tag))
                            .unwrap_or_default(),
                        _ => String::new(),
                    };
                    format!("{:?} {:?}{target}", cmd.status, cmd.body)
                });
                // The mana or stamina pool, current and maximum (pass 722: a mode takes a share of the maximum while it lasts)
                let pool =
                    self.world
                        .creature_property(id, dragonage::rules::tables::MANA_STAMINA, 3);
                let pool_max =
                    self.world
                        .creature_property(id, dragonage::rules::tables::MANA_STAMINA, 1);
                // The creature's ability ids (the port's list): a follower's casts are read from here, as the hero's
                let abilities = self.world.creature_ability_list(id);
                // The worn items (slot:template), so a save's round trip can be checked for any named member
                let (set, worn, other) = self.weapon_sets_of(id);
                text.push_str(&format!(
                    "\n  named {tag} {id:?} area {area:?} {:.1},{:.1} health {health:.0}/{max:.0} pool {pool:.0}/{pool_max:.0} hostile {hostile} dead {} combat {} queue {} head {head:?} abilities {abilities:?} set {set} worn {worn:?} other {other:?} effects {:?}",
                    position[0],
                    position[1],
                    self.world.is_dead(id),
                    self.world.is_in_combat(id),
                    self.world.command_queue(id).len(),
                    self.world.effect_summary(id),
                ));
            }
        }
        // `status near R`: every tracked creature within R metres of the hero, with its health and hostility
        let near = tag
            .strip_prefix("near ")
            .and_then(|r| r.trim().parse::<f32>().ok());
        for t in &self.tracked {
            if !matches!(t.kind, InstanceKind::Creature(_)) {
                continue;
            }
            let Some(o) = self.world.object(t.object) else {
                continue;
            };
            let queue = self.world.command_queue(t.object).len();
            let within =
                near.is_some_and(|r| (o.position[0] - hero[0]).hypot(o.position[1] - hero[1]) <= r);
            if within {
                let (name, position) = (o.tag.clone(), o.position);
                let hostile = self.world.is_hostile_to(self.hero, t.object);
                let health =
                    self.world
                        .creature_property(t.object, dragonage::rules::tables::HEALTH, 3);
                let max =
                    self.world
                        .creature_property(t.object, dragonage::rules::tables::HEALTH, 1);
                let (dead, combat) = (
                    self.world.is_dead(t.object),
                    self.world.is_in_combat(t.object),
                );
                text.push_str(&format!(
                    "\n  near {name} {:.1},{:.1} {:?} health {health:.0}/{max:.0} hostile {hostile} dead {dead} combat {combat} queue {queue}",
                    position[0], position[1], t.object,
                ));
            } else if queue > 0 || self.world.is_dead(t.object) || o.tag.eq_ignore_ascii_case(tag) {
                text.push_str(&format!(
                    "\n  {} {:.1},{:.1} queue {queue} dead {}",
                    o.tag,
                    o.position[0],
                    o.position[1],
                    self.world.is_dead(t.object)
                ));
            }
        }
        // The exits (triggers, walked onto to leave the area) and the usable placeables, so a
        // playthrough can find its next objective
        use dragonage::world::object_type;
        let instances: Vec<&dragonage::world::Object> = self
            .world
            .area_instances()
            .into_iter()
            .filter_map(|id| self.world.object(id))
            .filter(|o| !o.tag.is_empty())
            .collect();
        for o in instances
            .iter()
            .filter(|o| o.object_type & object_type::TRIGGER != 0)
            .take(40)
        {
            let state = if o.active { "" } else { " inactive" };
            text.push_str(&format!(
                "\n  trigger {} {:.1},{:.1}{state}",
                o.tag, o.position[0], o.position[1]
            ));
        }
        // The nearest usable placeables to the hero (a body bag or a container is near its fight)
        let mut usable: Vec<&&dragonage::world::Object> = instances
            .iter()
            .filter(|o| o.object_type & object_type::PLACEABLE != 0 && o.usable)
            .collect();
        let dist = |o: &dragonage::world::Object| {
            (o.position[0] - hero[0]).powi(2) + (o.position[1] - hero[1]).powi(2)
        };
        usable.sort_by(|a, b| dist(a).total_cmp(&dist(b)));
        for o in usable.into_iter().take(20) {
            text.push_str(&format!(
                "\n  usable {} {:.1},{:.1}",
                o.tag, o.position[0], o.position[1]
            ));
        }
        text
    }
}
