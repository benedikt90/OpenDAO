//! The tactic lists and presets of the party: the Tactics screen's data. The evaluation of a list is the shipped
//! scripts' (`rules_core`, `AI_DetermineCombatRound`, through `GetTacticTargetType` and the other getters of
//! `ai.rs`); the port no longer has an evaluator of its own. The tactic lists come from the saves (`save_session`),
//! from `SetTacticEntry` and from the follower packages. Sources are in `gaps/tactics.md`.

use nwscript::ObjectId;

use crate::ai::Tactic;
use crate::world::World;

/// Whether `DAO_TACTICS_LOG` is set: each creature's tactic list, each entry tried and why it fits or not.
pub(crate) fn tactics_log_enabled() -> bool {
    static LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LOG.get_or_init(|| std::env::var_os("DAO_TACTICS_LOG").is_some())
}

/// The three custom tactics lists stored in field 16836 in the retail character records.
pub const CUSTOM_PRESET_SLOTS: usize = 3;
/// The `PRESET_TYPE_*` values of the tactics movie (its constants, read from the disassembly).
pub const PRESET_CUSTOM: i32 = 1;
pub const PRESET_PREDEFINED: i32 = 2;

/// The item commands of `commandtypes.gda` (the `ID` column): "Use Health Potion: Most Powerful" (15) and "Least
/// Powerful" (16). The entry's `SubCommand` is not read for them: the potion is the creature's own health potion.
pub const COMMAND_HEALTH_MOST: i32 = 15;
pub const COMMAND_HEALTH_LEAST: i32 = 16;

/// The "Use Item" command (`commandtypes.gda` row 7): the item the entry names (`Tactic::command_item`) is used.
pub const COMMAND_USE_ITEM: i32 = 7;

/// The blueprint prefix of the health potions (`gen_im_qck_health_101`, `_201`, `_301`, `_401`): the potion category the
/// item commands take. A guess from the blueprint names (the category column is not read).
pub const HEALTH_POTION_PREFIX: &str = "gen_im_qck_health_";

/// Whether tactic command `command` is an item command, and if so whether it takes the most powerful potion (None for
/// an ability use, a mode or a move).
pub fn potion_command(command: i32) -> Option<bool> {
    match command {
        COMMAND_HEALTH_MOST => Some(true),
        COMMAND_HEALTH_LEAST => Some(false),
        _ => None,
    }
}

/// The potion an item command takes from `candidates` (item id, its ability id): the highest ability id for the most
/// powerful, the lowest for the least powerful (the `_101` to `_401` potions' abilities are 200010 to 200013 in tier order).
/// None when there are no candidates.
pub fn pick_potion(candidates: &[(ObjectId, i32)], most: bool) -> Option<ObjectId> {
    let mut best: Option<(ObjectId, i32)> = None;
    for &(item, ability) in candidates {
        let better = match best {
            None => true,
            Some((_, b)) => (most && ability > b) || (!most && ability < b),
        };
        if better {
            best = Some((item, ability));
        }
    }
    best.map(|(item, _)| item)
}

impl World {
    /// The items of the party backpack an item command can use (the Tactics picker's ListTacticItems): the items with
    /// an item ability, the health potions among them.
    pub fn usable_items(&self) -> Vec<ObjectId> {
        self.party_pool()
            .into_iter()
            .filter(|&id| {
                self.rules.items.contains_key(&id) && self.usable_item_ability(id).is_some()
            })
            .collect()
    }

    pub fn custom_tactic_slots(&self, owner: ObjectId) -> usize {
        self.ai
            .presets
            .get(&owner)
            .map_or(CUSTOM_PRESET_SLOTS, |p| p.custom.len())
    }

    /// The tactic list of `owner`, in slot order (the Tactics screen shows it, the evaluator runs it).
    pub fn tactic_list(&self, owner: ObjectId) -> &[Tactic] {
        self.ai.tactics(owner)
    }

    /// The id of the preset `owner` last took (`COMMAND_GETTACTICPRESETID`), 0 for none.
    pub fn tactic_preset_id(&self, owner: ObjectId) -> i32 {
        self.ai.preset_id(owner)
    }

    /// Type, zero-based index and edit indicator published to the retail preset picker.
    pub fn tactic_preset_selection(&self, owner: ObjectId) -> (i32, usize, bool) {
        self.ai
            .presets
            .get(&owner)
            .map_or((0, 0, false), |p| (p.kind, p.index, p.modified))
    }

    /// The native creature has a tactics manager after it becomes a party record (0x7ad0d0).
    pub(crate) fn has_tactics_manager(&self, id: ObjectId) -> bool {
        self.hero() == Some(id) || self.game.party_records.contains(&id)
    }

    /// Whether the tactics of `owner` run: the Tactics screen's Enabled switch (on for every creature by default).
    pub fn tactics_enabled(&self, owner: ObjectId) -> bool {
        self.ai.presets.get(&owner).is_none_or(|p| p.enabled)
    }

    /// Switch the tactics of `owner` on or off (the Tactics screen's Enabled token).
    pub fn set_tactics_enabled(&mut self, owner: ObjectId, on: bool) {
        self.ai.presets.entry(owner).or_default().enabled = on;
    }

    /// Give `owner` the AI behaviour `index` (an `aibehaviors` ID: the Tactics screen's SetBehaviour). The behaviour is
    /// the creature's property 18, `AI_BEHAVIOR`: the shipped combat AI scripts read it with `GetCreatureProperty` and
    /// take the flags (ChaseEnemy, AttackBack, PreferRange...) from that row by column name (`bdc210cr_beraht` 0x5F8A
    /// and 0x6037; the same property is what `player_core` 0x1131A sets from a package's `FollowerBehavior`). False for
    /// a row the table does not have.
    pub fn set_behaviour(&mut self, owner: ObjectId, index: i32) -> bool {
        let Some(table) = self.twoda("aibehaviors") else {
            return false;
        };
        if table.find_row("ID", &index.to_string()).is_none() {
            return false;
        }
        self.rules
            .set_base(owner, crate::rules::tables::AI_BEHAVIOR, index as f32);
        true
    }

    /// The predefined presets the Tactics screen offers `owner`: the `tacticsuserpresets` IDs valid for its class
    /// (`ValidForClass1..3`), in ID order. The screen's `PresetIdList.<n>` is this list.
    pub fn predefined_presets(&mut self, owner: ObjectId) -> Vec<i32> {
        if let Some(saved) = self
            .ai
            .presets
            .get(&owner)
            .and_then(|p| p.available.as_ref())
        {
            return saved.clone();
        }
        let class = self.rules.base(owner, crate::rules::tables::CURRENT_CLASS) as i32;
        if class == 0 {
            return Vec::new();
        }
        let Some(table) = self.twoda("tacticsuserpresets") else {
            return Vec::new();
        };
        (0..table.row_count())
            .filter_map(|r| table.row(r))
            .filter(|row| {
                row.int("ID") > 0
                    && ["ValidForClass1", "ValidForClass2", "ValidForClass3"]
                        .iter()
                        .any(|&column| row.int(column) == class)
            })
            .map(|row| row.int("ID"))
            .collect()
    }

    /// The entries of predefined preset `preset` (a `tacticsuserpresets` ID): its role table, named by the row's
    /// `TacticsTable` (an M2DA id: 2001 is `TankTacticsPreset`, see `m2da_base`). One enabled entry per row
    /// (TargetType, Condition, Command, SubCommand). None when the preset or its table is missing.
    pub fn preset_tactics(&mut self, preset: i32) -> Option<Vec<Tactic>> {
        let presets = self.twoda("tacticsuserpresets")?;
        let row = presets.find_row("ID", &preset.to_string())?;
        let role = row.int("TacticsTable");
        let rm = self.resources.clone();
        let sheet = crate::script::funcs_m2da::sheet_in(&mut self.script.twodas, &rm, role, "")?;
        Some(
            (0..sheet.row_count())
                .filter_map(|r| sheet.row(r))
                .map(|row| Tactic {
                    enabled: true,
                    target_type: row.int("TargetType"),
                    condition: row.int("Condition"),
                    command: row.int("Command"),
                    command_param: row.int("SubCommand"),
                    command_item: 0,
                    ..Default::default()
                })
                .collect(),
        )
    }

    /// Store the list of `owner` in custom slot `slot` (the Tactics screen's SavePreset). False for a slot the screen does not have.
    pub fn save_preset(&mut self, owner: ObjectId, slot: usize) -> bool {
        let list = self.tactic_list(owner).to_vec();
        let preset = self.ai.presets.entry(owner).or_default();
        let Some(dest) = preset.custom.get_mut(slot) else {
            return false;
        };
        *dest = list;
        preset.kind = PRESET_CUSTOM;
        preset.index = slot;
        preset.modified = false;
        true
    }

    /// Make the list of `owner` the preset at `index` of `kind` (the Tactics screen's LoadPreset): a custom slot, or
    /// the predefined preset at that position of [`World::predefined_presets`], which becomes the creature's preset
    /// id. False for an empty slot, a position the screen does not offer, or an unknown kind.
    pub fn load_preset(&mut self, owner: ObjectId, index: usize, kind: i32) -> bool {
        let list = match kind {
            PRESET_CUSTOM => match self
                .ai
                .presets
                .get(&owner)
                .and_then(|s| s.custom.get(index))
            {
                Some(list) if !list.is_empty() => list.clone(),
                _ => return false,
            },
            PRESET_PREDEFINED => {
                let Some(&id) = self.predefined_presets(owner).get(index) else {
                    return false;
                };
                let Some(list) = self.preset_tactics(id) else {
                    return false;
                };
                self.register_class_presets(owner);
                self.ai.set_preset(owner, id);
                list
            }
            _ => return false,
        };
        if kind == PRESET_CUSTOM {
            let preset = self.ai.presets.entry(owner).or_default();
            preset.kind = PRESET_CUSTOM;
            preset.index = index;
            preset.modified = false;
        }
        // The screen's rows are the creature's tactic count (SetNumTactics, sized by the level and Combat Tactics), not the
        // preset's. The predefined presets are loaded by the event 83 handler of `player_core` (0x16A63 -> 0x16ACA,
        // trace "Chargen_LoadPresetsTable"): for each row of the preset's table, in order, while the row index is under
        // the table's rows and the slot is within `GetNumTactics`, a row whose command's `UseType` (`commandtypes`) is
        // not 0 needs `HasAbility(creature, SubCommand)` and is skipped, without taking a slot, when the creature lacks
        // it; each other row is `SetTacticEntry`'d into the next slot, enabled. The slots past the last loaded row are
        // not touched. A custom slot is the list the screen saved, whole.
        // The tutorial's tactics step waits for the player's pick of a preset (pass 749)
        self.training_event(crate::events::EventType::TRAINING_TACTIC_PRESET_SELECTED);
        let count = self.tactic_list(owner).len();
        let list = match kind {
            PRESET_PREDEFINED if count > 0 => self.fill_tactic_slots(owner, list),
            _ if count == 0 => list,
            _ => (0..count)
                .map(|i| list.get(i).cloned().unwrap_or_default())
                .collect(),
        };
        self.ai.set_tactics(owner, list);
        true
    }

    /// The creature's list with `rows` loaded into its slots as `player_core` does it (the preset loader 0x16A63 and the
    /// follower table 0xBE3 share the loop): the rows in order while a slot is free, a row whose command needs an ability
    /// the creature lacks skipped without taking a slot, the slots past the last loaded row untouched.
    fn fill_tactic_slots(&mut self, owner: ObjectId, rows: Vec<Tactic>) -> Vec<Tactic> {
        let mut merged = self.tactic_list(owner).to_vec();
        let mut loaded = 0;
        for row in rows {
            if loaded == merged.len() {
                break;
            }
            if self.preset_row_usable(owner, &row) {
                merged[loaded] = row;
                loaded += 1;
            }
        }
        merged
    }

    /// Whether the creature may take preset row `row`: its command's `UseType` in `commandtypes` is 0, or the creature has
    /// the ability the row names as `SubCommand` (`HasAbility`), as the preset loader of `player_core` tests it.
    fn preset_row_usable(&mut self, owner: ObjectId, row: &Tactic) -> bool {
        let use_type = self.twoda("commandtypes").map_or(0, |table| {
            table
                .find_row("ID", &row.command.to_string())
                .map_or(0, |r| r.int("UseType"))
        });
        use_type == 0 || self.knows_ability(owner, row.command_param)
    }

    /// Replace the whole tactic list of `owner` with `list` (the Tactics screen's entries, as the player leaves them).
    pub fn set_tactic_list(&mut self, owner: ObjectId, list: Vec<Tactic>) {
        if tactics_log_enabled() {
            eprintln!("[tactics] {owner:?} list set by the Tactics screen: {list:?}");
        }
        if self.ai.tactics(owner) != list.as_slice() {
            self.ai.presets.entry(owner).or_default().modified = true;
        }
        self.ai.set_tactics(owner, list);
    }
}

impl World {
    fn register_class_presets(&mut self, owner: ObjectId) {
        if self
            .ai
            .presets
            .get(&owner)
            .is_some_and(|p| p.available.is_some())
        {
            return;
        }
        for id in self.predefined_presets(owner) {
            self.ai.add_preset(owner, id);
        }
    }

    /// The predefined preset a companion starts with. GUESSED from the 21 real saves: the lists of Alistair, Sten, Leliana,
    /// Wynne and Morrigan hold exactly the rows of presets 1 (Tank), 2 (Damage Dealer), 3 (Archer), 4 (Healer) and 5
    /// (Nuker), in the preset's order, at every level (the loader leaves out the rows whose ability the companion lacks
    /// and takes no slot for them); no script or table names the choice (the blueprints have no field for it, only
    /// `sys_chargen` 0x1455 sets one, by class, for a created hero). Any other creature takes the first preset valid for
    /// its class (the Tactics screen's first entry). 0 when there is none.
    pub(crate) fn default_preset(&mut self, id: ObjectId) -> i32 {
        let name = self
            .object(id)
            .map(|o| {
                if o.resref.is_empty() {
                    o.tag.clone()
                } else {
                    o.resref.clone()
                }
            })
            .unwrap_or_default()
            .to_ascii_lowercase();
        match name.as_str() {
            "gen00fl_alistair" => 1,
            "gen00fl_sten" => 2,
            "gen00fl_leliana" => 3,
            "gen00fl_wynne" => 4,
            "gen00fl_morrigan" => 5,
            // Pass 795: the lists of the saved Loghain (Slot_18, 20), Oghren (Slot_11, 12) and Zevran (Slot_18, 20) hold
            // exactly the rows of presets 1, 2 and 2 in order (the abilities they lack left out): the pass 791 note that
            // they have no saved list was wrong. Shale and the dog have none: GUESSED by role (Shale a stone tank, the
            // dog the one preset valid for its class, 9 War Dog).
            "gen00fl_loghain" | "gen00fl_shale" => 1,
            "gen00fl_oghren" | "gen00fl_zevran" => 2,
            "gen00fl_dog" => 9,
            _ => self.predefined_presets(id).first().copied().unwrap_or(0),
        }
    }

    /// Give a companion its starting preset before it is levelled (see [`World::default_preset`]): `sys_chargen`'s
    /// level-up event 59 (`size_tactics_for_level`, 0x1468) sizes the list and then loads the creature's preset
    /// (`GetTacticPresetID` > 0, 0x729E), so each level-up of a companion reloads its list, as the saves show. A creature
    /// with an enabled row of its own (a save's list) keeps it and its preset.
    pub(crate) fn assign_default_preset(&mut self, id: ObjectId) {
        if self.ai.tactics(id).iter().any(Tactic::configured) || self.ai.preset_id(id) != 0 {
            return;
        }
        let preset = self.default_preset(id);
        if preset > 0 {
            self.register_class_presets(id);
            self.ai.add_preset(id, preset);
            self.ai.set_preset(id, preset);
        }
    }

    /// The first recruit's tactics (the end of `player_core` event 1028's branch): the level-ups already loaded the preset
    /// into the slots they sized; a companion that did not level (already at the hero's level) is sized and loaded now.
    pub(crate) fn load_follower_tactics(&mut self, id: ObjectId) {
        if self.ai.preset_id(id) == 0 || self.ai.tactics(id).iter().any(Tactic::configured) {
            return;
        }
        self.size_tactics_for_level(id);
        if tactics_log_enabled() {
            eprintln!(
                "[tactics] {id:?} takes preset {}: {:?}",
                self.ai.preset_id(id),
                self.ai.tactics(id)
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hero and an enemy beside it (in the test world, or in `world`).
    fn duel() -> (World, ObjectId, ObjectId) {
        duel_in(crate::world::test_world())
    }

    fn duel_in(mut world: World) -> (World, ObjectId, ObjectId) {
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let enemy = world.create_fake_pc();
        for id in [hero, enemy] {
            assert!(world.ensure_creature(id));
        }
        (world, hero, enemy)
    }

    fn tactic(enabled: bool, target_type: i32, condition: i32, ability: i32) -> Tactic {
        Tactic {
            enabled,
            target_type,
            condition,
            command: 4,
            command_param: ability,
            command_item: 0,
            ..Default::default()
        }
    }

    /// SavePreset stores the creature's list in a custom slot, and LoadPreset (kind custom) makes it the list again.
    /// An empty slot, a slot the screen does not have and an unknown kind change nothing.
    #[test]
    fn a_custom_preset_saves_the_list_and_loads_it_back() {
        let (mut world, hero, _) = duel();
        let saved = vec![tactic(true, 3, 74, 9), tactic(true, 1, 74, 5)];
        world.set_tactic_list(hero, saved.clone());
        assert!(world.save_preset(hero, 2));
        assert!(!world.save_preset(hero, CUSTOM_PRESET_SLOTS));
        world.set_tactic_list(hero, Vec::new());
        assert!(!world.load_preset(hero, 0, PRESET_CUSTOM));
        assert!(world.load_preset(hero, 2, PRESET_CUSTOM));
        assert_eq!(world.tactic_list(hero), saved.as_slice());
        assert!(!world.load_preset(hero, 2, 9));
    }

    /// A preset keeps the creature's row count: a longer preset is cut to it, and a shorter one leaves disabled rows at
    /// the end (the Tactics screen showed the Archer's 13 rows for a hero with 3).
    #[test]
    fn a_preset_keeps_the_creatures_row_count() {
        let (mut world, hero, _) = duel();
        let three = vec![
            tactic(true, 3, 74, 9),
            tactic(true, 1, 74, 5),
            tactic(true, 1, 74, 6),
        ];
        world.set_tactic_list(hero, three.clone());
        world.save_preset(hero, 0);
        world.set_tactic_list(hero, vec![Tactic::default(); 2]);
        assert!(world.load_preset(hero, 0, PRESET_CUSTOM));
        assert_eq!(world.tactic_list(hero), &three[..2]);
        world.set_tactic_list(hero, vec![Tactic::default(); 5]);
        assert!(world.load_preset(hero, 0, PRESET_CUSTOM));
        assert_eq!(world.tactic_list(hero).len(), 5);
        assert_eq!(&world.tactic_list(hero)[..3], three.as_slice());
        assert!(!world.tactic_list(hero)[3].enabled);
    }

    /// The predefined presets of a class are the `tacticsuserpresets` rows valid for it; a predefined preset loads its
    /// role table (Tank is `TankTacticsPreset`, M2DA 2001) and becomes the creature's preset id. SetBehaviour sets the
    /// creature's AI_BEHAVIOR property (18), which the combat AI scripts read, and an unknown row is refused.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_presets_and_the_behaviour_come_from_the_install_tables() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut installed = World::new(std::sync::Arc::new(rm));
        installed.set_resource_names(&names);
        let (mut world, hero, _) = duel_in(installed);
        let class = crate::rules::tables::CURRENT_CLASS;
        world.rules.set_base(hero, class, 1.0);
        assert_eq!(world.predefined_presets(hero), vec![1, 2, 3]);
        world.rules.set_base(hero, class, 2.0);
        assert_eq!(world.predefined_presets(hero), vec![4, 5, 6, 7, 8]);
        world.rules.set_base(hero, class, 1.0);
        assert!(world.load_preset(hero, 0, PRESET_PREDEFINED));
        assert_eq!(world.ai.preset_id(hero), 1);
        assert!(!world.tactic_list(hero).is_empty());
        assert!(world.set_behaviour(hero, 2));
        assert_eq!(
            world.rules.base(hero, crate::rules::tables::AI_BEHAVIOR),
            2.0
        );
        assert!(!world.set_behaviour(hero, 99));
        world.ai.presets.get_mut(&hero).unwrap().available = Some(Vec::new());
        assert!(world.predefined_presets(hero).is_empty());
        assert!(!world.load_preset(hero, 0, PRESET_PREDEFINED));
        assert_eq!(
            world.rules.base(hero, crate::rules::tables::AI_BEHAVIOR),
            2.0,
            "a refused row leaves the behaviour"
        );
    }

    /// A companion keeps the enabled list it already has when it joins (a save's list, or the one a script set).
    #[test]
    fn a_companion_keeps_its_own_enabled_tactics_when_it_joins() {
        let mut world = crate::world::test_world();
        let id = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "companion",
        ));
        world.ai.set_tactics(id, vec![tactic(true, 1, 74, 5)]);
        world.join_party(id);
        assert_eq!(world.ai.tactics(id), &[tactic(true, 1, 74, 5)]);
    }

    /// `SetNumTactics` (creature_core, at the spawn) sizes the list with unconfigured entries. Those are not the
    /// creature's own tactics, so joining the party loads the starting preset over them (here none: no install, the
    /// list stays as sized).
    #[test]
    fn a_list_sized_by_the_spawn_is_not_the_creatures_own() {
        let mut world = crate::world::test_world();
        let id = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "companion",
        ));
        world.ai.set_tactic_count(id, 4);
        world.join_party(id);
        assert!(
            world.ai.tactics(id).iter().all(|t| !t.configured()),
            "without a preset table the slots have no command"
        );
    }

    /// Pass 791: a first recruit takes its starting preset (Tank for Alistair) through the level-up event's loader, as
    /// the real saves hold it: Alistair recruited at hero level 5 arrives at level 6 with
    /// the 4 rows Slot_103 has (808, 13, 617, 1; pass 795: 808 Threaten comes with his start). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_first_recruit_takes_its_starting_preset() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        assert!(world.ensure_creature(hero));
        world.rules.set_base(hero, crate::rules::tables::LEVEL, 5.0);
        let ally = world
            .spawn(
                crate::world::object_type::CREATURE,
                "gen00fl_alistair",
                "",
                crate::ai_sweep::place(0.0),
            )
            .expect("alistair");
        assert!(world.ensure_creature(ally));
        world.scale_new_follower(ally);
        let rows: Vec<_> = world
            .ai
            .tactics(ally)
            .iter()
            .map(|t| (t.target_type, t.condition, t.command, t.command_param))
            .collect();
        println!("alistair rows {rows:?}");
        // Slot_103's list is 808, 13, 617, 1; the port's Alistair also takes Taunt (3041, a row of his table's first
        // column that his prerequisites meet at level 6, which the saved one, leveled by the player, did not), and the
        // four slots drop the last row.
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows[0],
            (1, 74, 5, 808),
            "Threaten first, as in every saved list"
        );
        for row in [(1, 102, 5, 13), (3, 8, 4, 617)] {
            assert!(rows.contains(&row), "{row:?}");
        }
        // The talents of the real level 5/6 Alistair (Slot_2, Slot_3): the six first rows of his table's start column
        // and Threaten.
        let mut have = world.creature_ability_list(ally);
        have.sort_unstable();
        for talent in [617, 3074, 13, 1, 14, 23, 808] {
            assert!(have.contains(&talent), "talent {talent}");
        }
    }

    /// Pass 795: a recruited Sten holds the first rows of his table's `InitialTalentID` column, as the saved Sten
    /// does (Slot_16, level 19: 14, 3028, 3024, 28, 3025, 718, 808 ...), plus the start pool of three and the humanoid trait
    /// (4002) the combat skills ask for. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_recruited_sten_takes_his_start_column_in_order() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        assert!(world.ensure_creature(hero));
        world
            .rules
            .set_base(hero, crate::rules::tables::LEVEL, 11.0);
        let ally = world
            .spawn(
                crate::world::object_type::CREATURE,
                "gen00fl_sten",
                "",
                crate::ai_sweep::place(0.0),
            )
            .expect("sten");
        assert!(world.ensure_creature(ally));
        world.scale_new_follower(ally);
        let have = world.creature_ability_list(ally);
        // as a set: a row that needs another waits until it is taken (28 after 3025), so the order inside a level moves
        for talent in [14, 3028, 3024, 28, 3025, 718, 808] {
            assert!(have.contains(&talent), "{talent} in {have:?}");
        }
        assert!(have.contains(&4002), "the humanoid trait");
    }

    /// Pass 795: the starting preset of every plot companion (the saved lists of Loghain, Oghren and Zevran hold presets
    /// 1, 2 and 2; Shale and the dog are guesses).
    #[test]
    fn each_plot_companion_has_a_starting_preset() {
        let mut world = crate::world::test_world();
        for (name, preset) in [
            ("alistair", 1),
            ("sten", 2),
            ("leliana", 3),
            ("wynne", 4),
            ("morrigan", 5),
            ("loghain", 1),
            ("oghren", 2),
            ("zevran", 2),
            ("shale", 1),
            ("dog", 9),
        ] {
            let mut object = crate::world::Object::new(
                crate::world::object_type::CREATURE,
                &format!("gen00fl_{name}"),
            );
            object.resref = format!("gen00fl_{name}");
            let id = world.insert(object);
            assert_eq!(world.default_preset(id), preset, "{name}");
        }
    }

    /// Exploration (pass 795): the rows of every predefined preset (unfiltered), to match the saved lists.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn print_preset_rows() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        for preset in 1..=9 {
            let rows: Vec<_> = world
                .preset_tactics(preset)
                .unwrap_or_default()
                .iter()
                .map(|t| (t.target_type, t.condition, t.command, t.command_param))
                .collect();
            println!("preset {preset}: {rows:?}");
        }
    }

    /// Exploration (pass 795): every saved companion's level and abilities in the saves of DAO_SAVES.
    #[test]
    #[ignore = "needs DAO_SAVES"]
    fn print_saved_companion_abilities() {
        let dir = std::path::PathBuf::from(std::env::var("DAO_SAVES").expect("DAO_SAVES"));
        let mut slots: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        slots.sort();
        for slot in slots {
            let Ok(bytes) = std::fs::read(slot.join("savegame.das")) else {
                continue;
            };
            let Ok(root) = crate::das::parse(&bytes) else {
                continue;
            };
            let Ok(r) = crate::save_session::restore_from_tree(&root) else {
                continue;
            };
            for m in std::iter::once(&r.hero).chain(r.companions.iter()) {
                let stat = |k| m.stats.iter().find(|s| s.0 == k).map_or(0.0, |s| s.1);
                println!(
                    "{} {} lvl {} abilities {:?}",
                    slot.file_name().unwrap().to_string_lossy(),
                    m.template,
                    stat(crate::rules::tables::LEVEL),
                    m.abilities
                );
            }
        }
    }

    /// Exploration (pass 795): each saved plot companion against a fresh recruit scaled to the same level (hero level
    /// one below it in 2..12, as `scale_follower_level` pays; the hero's own level beyond): the abilities and the six
    /// attributes the autolevel (event 56) left, so a difference shows where the port picks other talents or puts points
    /// elsewhere. Needs DAO_PATH and DAO_SAVES.
    #[test]
    #[ignore = "needs DAO_PATH and DAO_SAVES"]
    fn compare_recruits_with_saved_companions() {
        use crate::rules::tables;
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let dir = std::path::PathBuf::from(std::env::var("DAO_SAVES").expect("DAO_SAVES"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        assert!(world.ensure_creature(hero));
        let mut slots: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        slots.sort();
        let mut seen = std::collections::BTreeSet::new();
        for slot in slots {
            let Ok(bytes) = std::fs::read(slot.join("savegame.das")) else {
                continue;
            };
            let Ok(root) = crate::das::parse(&bytes) else {
                continue;
            };
            let Ok(r) = crate::save_session::restore_from_tree(&root) else {
                continue;
            };
            for m in &r.companions {
                let stat = |k| m.stats.iter().find(|s| s.0 == k).map_or(0.0, |s| s.1);
                let level = stat(tables::LEVEL) as i32;
                if !m.template.starts_with("gen00fl_") || !seen.insert((m.template.clone(), level))
                {
                    continue;
                }
                let hero_level = if (3..=13).contains(&level) {
                    level - 1
                } else {
                    level
                };
                world.rules.set_base(hero, tables::LEVEL, hero_level as f32);
                let Ok(ally) = world.spawn(
                    crate::world::object_type::CREATURE,
                    &m.template,
                    "",
                    crate::ai_sweep::place(0.0),
                ) else {
                    continue;
                };
                assert!(world.ensure_creature(ally));
                world.scale_new_follower(ally);
                let got_level = world.rules.base(ally, tables::LEVEL) as i32;
                let mut have = world.creature_ability_list(ally);
                println!(
                    "{} port order {have:?}\n  saved order {:?}",
                    m.template, m.abilities
                );
                have.sort_unstable();
                let mut saved = m.abilities.clone();
                saved.sort_unstable();
                let only_saved: Vec<_> = saved.iter().filter(|a| !have.contains(a)).collect();
                let only_port: Vec<_> = have.iter().filter(|a| !saved.contains(a)).collect();
                let attrs = |f: &dyn Fn(i32) -> f32| {
                    (tables::STRENGTH..=tables::CONSTITUTION)
                        .map(|a| f(a) as i32)
                        .collect::<Vec<_>>()
                };
                let port_attrs = attrs(&|a| world.rules.base(ally, a));
                let saved_attrs = attrs(&|a| stat(a));
                let talent = |a: &&i32| **a < 4000 || (10000..20000).contains(*a) || **a >= 200000;
                let diff = only_saved.iter().filter(|a| talent(a)).count()
                    + only_port.iter().filter(|a| talent(a)).count();
                println!("DIFF {} {diff}", m.template);
                println!(
                    "{} {}: level saved {level} port {got_level}; attrs saved {saved_attrs:?} port {port_attrs:?}; abilities {} saved {} port; only saved {only_saved:?}; only port {only_port:?}",
                    slot.file_name().unwrap().to_string_lossy(),
                    m.template,
                    saved.len(),
                    have.len()
                );
            }
        }
    }

    /// Exploration (pass 791): every saved companion's tactic rows in the saves of DAO_SAVES.
    #[test]
    #[ignore = "needs DAO_SAVES"]
    fn print_saved_companion_tactics() {
        let dir = std::path::PathBuf::from(std::env::var("DAO_SAVES").expect("DAO_SAVES"));
        let mut slots: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        slots.sort();
        for slot in slots {
            let Ok(bytes) = std::fs::read(slot.join("savegame.das")) else {
                continue;
            };
            let Ok(root) = crate::das::parse(&bytes) else {
                continue;
            };
            let Ok(r) = crate::save_session::restore_from_tree(&root) else {
                continue;
            };
            for m in std::iter::once(&r.hero).chain(r.companions.iter()) {
                let level = m
                    .stats
                    .iter()
                    .find(|s| s.0 == crate::rules::tables::LEVEL)
                    .map_or(0.0, |s| s.1);
                let on = m.tactics.iter().filter(|t| t.enabled).count();
                println!(
                    "{} {} lvl {level} rows {} enabled {on}: {:?}",
                    slot.file_name().unwrap().to_string_lossy(),
                    m.template,
                    m.tactics.len(),
                    m.tactics
                        .iter()
                        .map(|t| (
                            t.enabled as u8,
                            t.target_type,
                            t.condition,
                            t.command,
                            t.command_param
                        ))
                        .collect::<Vec<_>>()
                );
            }
        }
    }

    /// The predefined preset loader of `player_core` (event 83): a row whose command needs an ability the creature lacks
    /// is skipped without taking a slot, the loaded rows fill the slots in order, and the slots past them keep what they
    /// held. Alistair with six slots of a marker entry loads the first preset valid for his class. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_predefined_preset_skips_the_rows_the_creature_cannot_use_and_keeps_the_slots_past_them() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        world.ensure_module();
        let mut object = crate::world::Object::new(crate::world::object_type::CREATURE, "alistair");
        object.resref = "gen00fl_alistair".into();
        let id = world.insert(object);
        world.ensure_creature(id);
        let marker = Tactic {
            enabled: true,
            target_type: 99,
            condition: 99,
            command: 99,
            command_param: 99,
            command_item: 0,
            ..Default::default()
        };
        let presets = world.predefined_presets(id);
        println!("presets for the class: {presets:?}");
        let preset = *presets.first().expect("a preset valid for the class");
        let whole = world.preset_tactics(preset).expect("the preset's table");
        // Give him the ability of every other row that needs one, so some rows load and some are skipped.
        let needing: Vec<i32> = whole
            .iter()
            .filter(|row| row.command_param > 0 && !world.preset_row_usable(id, row))
            .map(|row| row.command_param)
            .collect();
        assert!(
            needing.len() >= 2,
            "the preset has rows that need abilities"
        );
        for &ability in needing.iter().step_by(2) {
            world.grant_ability(id, ability);
        }
        world.ai.set_tactics(id, vec![marker; 24]);
        assert!(world.load_preset(id, 0, PRESET_PREDEFINED));
        let usable: Vec<Tactic> = whole
            .iter()
            .filter(|row| world.preset_row_usable(id, row))
            .take(24)
            .copied()
            .collect();
        println!("preset rows {}, usable {}", whole.len(), usable.len());
        assert!(!usable.is_empty() && usable.len() < whole.len());
        let got = world.tactic_list(id).to_vec();
        assert_eq!(got.len(), 24, "the slot count is the creature's");
        assert_eq!(&got[..usable.len()], &usable[..]);
        assert!(got[usable.len()..].iter().all(|t| *t == marker));
    }
}

#[cfg(test)]
mod potion_command_tests {
    use super::*;

    /// The potion command ids are the `commandtypes.gda` rows 15 and 16; the other commands are not potions.
    #[test]
    fn the_health_potion_commands_are_15_and_16() {
        assert_eq!(potion_command(15), Some(true));
        assert_eq!(potion_command(16), Some(false));
        for command in [4, 5, 6, 7, 17, 18] {
            assert_eq!(potion_command(command), None, "command {command}");
        }
    }

    /// The most powerful potion is the highest ability id, the least powerful the lowest; no candidate gives none.
    #[test]
    fn the_potion_picker_takes_the_strongest_or_weakest() {
        let candidates = [
            (ObjectId(7), 200010),
            (ObjectId(9), 200013),
            (ObjectId(8), 200011),
        ];
        assert_eq!(pick_potion(&candidates, true), Some(ObjectId(9)));
        assert_eq!(pick_potion(&candidates, false), Some(ObjectId(7)));
        assert_eq!(pick_potion(&[], true), None);
    }

    /// A potion the hero carries (a script's CreateItemOnObject on the hero puts it in the hero's carried list, not
    /// the backpack) is the potion an item command drinks: the lookup reads the party pool, as the inventory does.
    #[test]
    fn a_potion_the_hero_carries_is_the_potion_command_item() {
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let potion = world
            .create_item(hero, "gen_im_qck_health_101", "potion_tag", 1)
            .unwrap();
        world.game.set_int(potion, "ItemAbility", 200010);
        assert!(!world.in_backpack(potion));
        assert_eq!(world.usable_items(), vec![potion]);
    }
}
