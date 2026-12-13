//! The HUD: the quickslots and abilities of the hero, the messages the HUD shows, and the screens
//! it opens.
//!
//! `hud_messages` and `hud_select` take the HUD's messages and selections, `use_quickslot` and
//! `use_ability` run a quickslot or an ability of the selected member, and `open_character_record`
//! and `open_level_up` open the character screens from it. `hud_active` tells whether the HUD is on
//! the screen.

use dragonage::quickbar::{QuickEntry, Refusal};
use dragonage::screens_backend::floaty::{FloatyMessage, COLOUR_WHITE};
use flash::avm::HostValue;
use nwscript::ObjectId;
use winit::keyboard::KeyCode;

use crate::screens::{abilities, charrecord, levelup};

use super::Play;

/// The quickbar's movie, the drop target of the drags that start in the book screens.
pub(super) const QUICKBAR: &str = "quickbar";

impl Play {
    /// Whether the HUD takes the pointer: it is shown, and no conversation or cutscene covers it.
    pub(super) fn hud_active(&self) -> bool {
        self.hud.is_some()
            && self.hud_shown
            && self.talk.is_none()
            && self.cutscene.is_none()
            && !self.dialogue_open()
    }

    /// A quickslot key (`ActivateQuickslot<n>`): the engine runs the quickbar movie's `Quickbar.ActivateQuickslot(n)`
    /// (the exe's `InvokeCallbackMessage`, strings at `0xb11680`), which pushes the slot's button: the slot flashes
    /// pressed, a disabled slot plays its refusal sound, and the movie sends the same `PerformAbility` a click does.
    /// Without a quickbar movie the key uses the slot directly. The slot number is 1-based (headless, Slot_7: key 3 used the
    /// third slot's ability, 13000; keys 1, 2 and 4 did nothing, probably slots greyed for want of mana, which the movie refuses).
    pub(super) fn press_quickslot(&mut self, slot: usize) {
        let vm = self.hud.as_mut().and_then(|hud| hud.vm_of(QUICKBAR));
        let pressed = vm.is_some_and(|vm| {
            vm.call_global(
                "Quickbar.ActivateQuickslot",
                &[flash::avm::Value::Number((slot + 1) as f64)],
            )
            .is_ok()
        });
        if !pressed {
            self.use_quickslot(slot);
        }
    }

    /// Use the ability in quickslot `slot` (0-based) of the member the player leads: the number
    /// keys, and the clicks on the quickbar, which the movie reports as `PerformAbility`.
    pub(super) fn use_quickslot(&mut self, slot: usize) {
        let lead = self.lead();
        let bar = self.world.quickbar_entries(lead);
        match bar.get(slot).cloned().flatten() {
            Some(QuickEntry::Ability(a)) => self.use_ability(a.ability),
            // An item (a potion) is used as the inventory uses one (`World::use_item`), on the leader
            Some(QuickEntry::Item(_)) => match self
                .world
                .with_queue_modifier(self.append_order(), |w| w.use_quick_item(lead, slot as i32))
            {
                Ok(target) => {
                    self.accepted_ability_order();
                    self.log(format_args!(
                        "quickslot {}: item used by {lead:?} on {target:?}",
                        slot + 1
                    ));
                }

                Err(why) => self.log(format_args!("quickslot {} not used: {why}", slot + 1)),
            },
            None => self.log(format_args!("quickslot {} is empty", slot + 1)),
        }
    }

    /// Switch the weapon set of the member the player leads: the quickbar's toggle and the SwapWeaponSets key (`/`). The
    /// leader's worn weapons come off and the other set's go on (`World::switch_weapon_set`); the models follow.
    pub(super) fn swap_weapon_sets(&mut self) {
        let lead = self.lead();
        if self.world.switch_weapon_set(lead, -1) {
            let set = self.world.active_weapon_set_of(lead);
            self.log(format_args!("{lead:?} uses weapon set {set}"));
        } else {
            self.log(format_args!("{lead:?} has no weapon sets"));
        }
    }

    /// Use `ability` as the leader (`CommandUseAbility` through the scripts), on the target the
    /// hero is attacking or the one the ability's target type suggests.
    pub(super) fn use_ability(&mut self, ability: i32) {
        // Prefer the current attack or explicit target selection when both are still valid.
        let lead = self.lead();
        let wants_enemy = self.world.ability_wants_enemy(ability);
        let clicked = [self.attacking, self.selected]
            .into_iter()
            .flatten()
            .find(|&t| {
                wants_enemy && self.world.creature_can_be_targeted(t)
                    && self.world.is_hostile_to(lead, t)
            });
        self.use_ability_on(ability, clicked);
    }

    /// Use `ability` as the leader on `clicked` (the target the player chose), or on what the ability's target type
    /// suggests when none is given. The GUI's quickbar and `play ability` both come here.
    pub(super) fn use_ability_on(&mut self, ability: i32, clicked: Option<ObjectId>) {
        // A new ability replaces the one that waited for a target: a click must not cast the old one
        self.targeting = None;
        self.script_target = None;
        let lead = self.lead();
        match self.world.with_queue_modifier(self.append_order(), |w| {
            w.use_ability_command(lead, ability, clicked)
        }) {
            Ok(target) => {
                self.accepted_ability_order();
                self.log(format_args!("{lead:?} uses ability {ability} on {target:?}"));
            }
            // No target in reach: the cursor takes one, as the game's targeting does
            Err(Refusal::NeedsTarget) => {
                self.targeting = Some(ability);
                self.log(format_args!("ability {ability}: choose a target"));
            }
            Err(why) => {
                self.log(format_args!("ability {ability} not used: {why:?}"));
                self.show_refusal(lead, why);
            }
        }
    }

    /// Stop the old explicit attack order from reissuing itself after the ability resolves.
    fn accepted_ability_order(&mut self) {
        self.attacking = None;
        self.attack_prefix = None;
        if !self.append_order() {
            self.arrival = None;
        }
        self.auto_goal = None;
        self.auto_doors.clear();
        self.steer_heading = None;
    }

    /// Show a refused use as a floaty over `object`, with the game's text for it (see
    /// `World::refusal_text`). Nothing is shown when the install has no text for the refusal.
    fn show_refusal(&mut self, object: ObjectId, why: Refusal) {
        let Some(text) = self.world.refusal_text(why) else {
            return;
        };
        let Some(hud) = self.hud.as_mut() else {
            return;
        };
        let message = FloatyMessage {
            object,
            text,
            style: 0,
            colour: COLOUR_WHITE,
            duration: 0.0,
        };
        if let Err(e) = self.floaties.message(hud, &message) {
            self.log(format_args!("refusal text not shown: {e:#}"));
        }
    }

    /// Use `ability` as the leader on the ground at `point` (a click on the floor while the ability waits for a
    /// target, and `play ability ID x,y`). The point is the walk's goal and the place the ability's scripts read.
    pub(super) fn use_ability_at(&mut self, ability: i32, point: [f32; 3]) {
        self.targeting = None;
        self.script_target = None;
        let lead = self.lead();
        match self.world.with_queue_modifier(self.append_order(), |w| {
            w.use_ability_at(lead, ability, point)
        }) {
            Ok(()) => {
                self.accepted_ability_order();
                self.log(format_args!(
                    "{lead:?} uses ability {ability} at {:.1}, {:.1}",
                    point[0], point[1]
                ));
            }
            Err(why) => {
                self.log(format_args!("ability {ability} not used: {why:?}"));
                self.show_refusal(lead, why);
            }
        }
    }

    /// Confirm the same object or ground target that the ability cursor previews.
    /// An invalid click keeps targeting active.
    pub(super) fn target_click(
        &mut self,
        ability: i32,
        index: Option<usize>,
        floor: Option<[f32; 3]>,
    ) {
        let lead = self.lead();
        let mask = self.world.ability_target_types(ability);
        match self.target_choice(lead, mask, index, floor) {
            Some((ObjectId::INVALID, point)) => self.use_ability_at(ability, point),
            Some((object, _)) => self.use_ability_on(ability, Some(object)),
            None => {}
        }
    }

    /// Cancel an ability or script waiting for a target (right click, Escape).
    pub(super) fn cancel_targeting(&mut self) -> bool {
        let ability = self.targeting.take();
        let script = self.script_target.take();
        if ability.is_some() || script.is_some() {
            self.log(format_args!("targeting cancelled"));
            true
        } else {
            false
        }
    }

    /// What the HUD movies sent since the last frame.
    /// Keep the quickbar's drop targets told about the drag a book screen holds (the abilities book and the inventory
    /// hand their drags to the game, and the quickbar under the book is where an ability or a potion goes): they light up
    /// while it runs and stop when it ends. Pass 593.
    pub(super) fn sync_drag(&mut self) {
        let (Some(game), Some(hud)) = (self.game_screens.as_ref(), self.hud.as_mut()) else {
            return;
        };
        // An ability a drop displaced is carried by the quickbar until the next release (see `drop_on_quickbar`)
        self.bar_holds = hud.holds_internal_drag(QUICKBAR);
        if game.is_dragging() {
            let values = game.drag_values();
            if !self.hud_drag {
                // The picture of the drag goes in the quickbar's movie: it is drawn after the book, so the picture
                // is over it, and the quickbar knows the mouse (see `cursor_moved`)
                let image = values.iter().find_map(|(name, value)| match value {
                    HostValue::String(image) if name == "GUI.DragData.DragImage" => Some(image),
                    _ => None,
                });
                if let Some(at) = self.cursor {
                    hud.pointer_on(QUICKBAR, at, self.size, None);
                }
                hud.set_drag_icon(QUICKBAR, image.map(|i| &**i));
            }
            hud.set_drag_on(QUICKBAR, true, values);
            self.hud_drag = true;
        } else if std::mem::take(&mut self.hud_drag) {
            hud.set_drag_on(QUICKBAR, false, Vec::new());
            hud.set_drag_icon(QUICKBAR, None);
        }
    }

    /// The left button went up over a drag a book screen holds: when the quickbar has a slot under the pointer that takes
    /// it (`StopExternalDrag` of the quickbar's movie answers `AcceptExternalDrop`, which sends `SetQuickslot`), the drag
    /// ends with the drop's callback, and the source movie's own drop is not asked.
    pub(super) fn drop_on_quickbar(&mut self, at: (f64, f64)) {
        let size = self.size;
        let (Some(game), Some(hud)) = (self.game_screens.as_mut(), self.hud.as_mut()) else {
            return;
        };
        if !game.is_dragging() {
            return;
        }
        hud.pointer_on(QUICKBAR, at, size, None);
        let callbacks = hud.drop_external(QUICKBAR, game.drag_values());
        let valid = callbacks
            .into_iter()
            .find(|(_, function)| function.ends_with("OnValidDropExternal"));
        if let Some((movie, function)) = valid {
            game.end_drag(false);
            game.run_drag_callback(&movie, &function);
            self.log(format_args!("quickbar: took the drop of {movie}"));
        }
    }

    /// The player put something on a quickslot: the quickbar movie's `SetQuickslot` (`<GUI.SelectedChar>.SetQuickslot`
    /// with the member's id, the slot, the ability, the item's tag and its template; the abilities book's own quickbar
    /// and the HUD's send it after a drop). An ability or an item with an ability fills the slot; ability 0 empties it
    /// (a drag of a slot off the bar). Pass 593.
    pub(super) fn set_quickslot(&mut self, args: &[String]) {
        let number = |i: usize| args.get(i).and_then(|a| a.parse::<f64>().ok());
        let (Some(who), Some(slot), Some(ability)) = (number(0), number(1), number(2)) else {
            return;
        };
        let (who, slot, ability) = (ObjectId(who as u32), slot as i32, ability as i32);
        // The quickbar names the HUD's leader; while the abilities book is open the drop is for the member it shows
        let who = match self.game_screens.as_ref() {
            Some(game) if game.shows("abilities") => game.subject().unwrap_or(who),
            _ => who,
        };
        let item = args
            .get(4)
            .filter(|t| !t.is_empty())
            .or_else(|| args.get(3).filter(|t| !t.is_empty()));
        match item {
            Some(tag) if ability != 0 => {
                if !self.world.set_quick_item_by_tag(who, slot, ability, tag) {
                    self.log(format_args!("quickslot: no {tag} carried"));
                }
            }
            _ => self.world.set_quickslot(who, slot, ability),
        }
        self.log(format_args!(
            "quickslot: {who:?} slot {slot} = ability {ability} item {item:?}"
        ));
    }

    pub(super) fn hud_messages(&mut self) {
        let Some(hud) = self.hud.as_mut() else {
            return;
        };
        let mut messages = Vec::new();
        for movie in crate::hud::HUD_SCREENS {
            messages.extend(hud.take_messages(movie));
        }
        for message in messages {
            match message.name.as_str() {
                name if name.ends_with(".SetQuickslot") => self.set_quickslot(&message.args),
                "GameModeController.PerformAbility" => {
                    if let Some(id) = message.args.first().and_then(|a| a.parse::<f64>().ok()) {
                        self.use_ability(id as i32);
                    }
                }
                "Party.ToggleFullPartySelectMessage" => self.toggle_select_all(),
                // The quickbar's weapon set toggle, which the movie sends when its button is pressed
                // (`SwitchWeaponSet` is the effect bar's button of the same toggle: the exe has both as `CCCreature` handlers,
                // `SwitchWeaponSetMessage` and `SwitchWeaponSetNowMessage`; the first one's body was not read, so it switches
                // at once here as the second does)
                "GUI.SelectedChar.SwitchWeaponSetNow" | "GUI.SelectedChar.SwitchWeaponSet" => {
                    self.swap_weapon_sets()
                }
                "GUI.GoToCodex" => {
                    self.open_codex(message.args.first().cloned().filter(|a| !a.is_empty()))
                }
                // The minimap's zoom changed (`MiniMap.SetMinimapDistance` sends the normalized scale it set)
                "Area.OnMinimapScaleChanged" => {
                    self.hud_feed.minimap_scale =
                        message.args.first().and_then(|a| a.parse::<f64>().ok());
                    self.log(format_args!(
                        "minimap: scale {:?}",
                        self.hud_feed.minimap_scale
                    ));
                }
                "GUI.GoToItem" => self.go_to_item(&message.args),
                "GUI.GoToGuiWithFollowerMessage" => self.go_to_gui_with_follower(&message.args),
                // The notification area (`notifications.gfx`): a click on a quest entry opens the journal on the quest,
                // and the element then hides its type; the uber banner says when its timeline has ended
                "GUI.GoToQuest" => self.open_journal_at_quest(&message.args),
                "Party.HideAlert" => match message.args.first().and_then(|a| a.parse::<f64>().ok())
                {
                    Some(kind) => {
                        let hidden = self.world.hide_party_alerts(kind as i32);
                        self.log(format_args!(
                            "alerts: type {kind} hidden ({hidden} entries)"
                        ));
                    }
                    None => self.log(format_args!("HideAlert without a type")),
                },
                "Party.HideUberAlert" => {
                    let hidden = self.world.hide_uber_alert();
                    self.log(format_args!("alerts: uber banner hidden: {hidden}"));
                }
                // The army control's buttons (`armycontrol.gfx`): the area's script hears the action
                "ArmyControl.UsePlotAction" => {
                    if let Some(slot) = dragonage::screens_backend::armycontrol::command(
                        &message.name,
                        &message.args,
                    ) {
                        let line = dragonage::screens_backend::armycontrol::apply_slot(
                            &mut self.world,
                            slot,
                        );
                        self.log(format_args!("armycontrol: {line}"));
                    }
                }
                dragonage::screens_backend::armycontrol::ACKNOWLEDGE => {
                    if let Some(action) = message.args.first().and_then(|arg| arg.parse().ok()) {
                        dragonage::screens_backend::armycontrol::acknowledge(
                            &mut self.world,
                            action,
                        );
                    }
                }
                // The navbar's buttons (`navbar.gfx`): the screen they name opens, or closes when it is open
                "GUI.ToggleFullScreenGUI" => match message.args.first() {
                    Some(screen) => self.toggle_full_screen(screen),
                    None => self.log(format_args!("ToggleFullScreenGUI without a screen")),
                },
                // The bar's right click on a button (`OnSecondaryButtonAction`): the full-screen GUI closes
                "GUI.HideFullScreenGUI" => {
                    if self.bar_screen_open().is_some() {
                        self.close_bar_screen();
                    }
                }
                // The navbar's party button (enabled while the picker status is not 0, and not in a fight): the picker
                // opens with the status the scripts set, as `ShowPartyPickerGUI` opens it
                "GameModeController.ShowPartyPicker" => {
                    let status = self.world.ui().party_picker_status;
                    self.open_party_picker(status);
                }
                // The portrait's level-up button: the creature the movie names
                "GUI.GoToLevelUp" => match message.args.first().and_then(|a| a.parse::<f64>().ok())
                {
                    Some(id) => self.open_level_up(ObjectId(id as u32)),
                    None => self.log(format_args!("level-up without a creature")),
                },
                // The floaty layer sends its stage size when it lays out, which the port knows
                "GUI.UpdateFloatyLayerStageSize" => {}
                "GUI.SelectCharacter" | "Party.SelectMember" | "Party.SelectPartyMember" => {
                    self.hud_select(&message.args)
                }
                _ => self.log(format_args!(
                    "HUD message {} {:?}",
                    message.name, message.args
                )),
            }
        }
    }

    /// A portrait click: the member whose object id the movie sent is selected.
    pub(super) fn hud_select(&mut self, args: &[String]) {
        let Some(id) = args.first().and_then(|a| a.parse::<f64>().ok()) else {
            return;
        };
        self.select_member(ObjectId(id as u32));
    }

    /// Select party member `member` (with Shift, add it to the selection), if it is in the party.
    pub(super) fn select_member(&mut self, member: ObjectId) {
        let party = self.world.party();
        if let Some(slot) = party.iter().position(|&m| m == member) {
            let shift =
                self.keys.contains(&KeyCode::ShiftLeft) || self.keys.contains(&KeyCode::ShiftRight);
            self.select_slot(slot, shift);
        }
    }

    /// The release of a press on a portrait selects the member the pointer is on. The portraits movie has no
    /// action of its own on the press (its `OnButtonAction` is empty, so only the click sound plays); its rollover
    /// sets `GameModeExplore.GUITargetedPlayer` to the member's object id, and 0 when the pointer leaves. Pass 229:
    /// before this, a portrait click did nothing, and the party kept its selection.
    pub fn select_hovered_member(&mut self) {
        let hovered = self
            .hud
            .as_ref()
            .map(|hud| hud.value_of("portraits", "GameModeExplore.GUITargetedPlayer"));
        if let Some(HostValue::Number(id)) = hovered {
            if id > 0.0 {
                self.select_member(ObjectId(id as u32));
            }
        }
    }

    /// Open the character record of the member the player leads (the C key).
    pub(super) fn open_character_record(&mut self) {
        let subject = self.lead();
        self.game_screens();
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        let result = charrecord::open(game, &mut self.world, subject);
        if let Err(e) = result {
            self.log(format_args!("character record not shown: {e:#}"));
        }
    }

    /// Open the abilities screen (K: the skills page, P: spells and talents) for the member the player leads.
    pub(super) fn open_abilities(&mut self, page: f64) {
        let subject = self.lead();
        self.game_screens();
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        if let Err(e) = abilities::open(game, &mut self.world, subject, page) {
            self.log(format_args!("abilities not shown: {e:#}"));
        }
    }

    /// The abilities screen's character arrows: show the next or the previous party member's abilities.
    pub(super) fn step_abilities_subject(&mut self, forward: bool) {
        let party = self.world.party();
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        let Some(current) = party.iter().position(|&m| Some(m) == game.subject()) else {
            return;
        };
        let next = if forward {
            (current + 1) % party.len()
        } else {
            (current + party.len() - 1) % party.len()
        };
        let page = match game.screen_value("abilities", "GUI.AbilityScene") {
            HostValue::Number(n) => n,
            _ => abilities::SKILLS,
        };
        abilities::switch_to(game, &mut self.world, party[next], page);
    }

    /// Open the level-up screen for creature `id` (the portrait's button, the record's button).
    pub(super) fn open_level_up(&mut self, id: ObjectId) {
        self.game_screens();
        let Some(game) = self.game_screens.as_mut() else {
            return;
        };
        let result = levelup::open(game, &mut self.world, id);
        if let Err(e) = result {
            self.log(format_args!("level-up not shown: {e:#}"));
        }
    }
}
