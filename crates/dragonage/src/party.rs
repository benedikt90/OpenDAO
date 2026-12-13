//! The player's party: the hero and the followers the scripts joined to it, who is selected, and
//! the follow update (a port of the engine-native one).
//!
//! Membership is the engine's follower state: the install's `addparty` script hires a companion
//! with `SetFollowerState(creature, state)` (and `SetGroupId` to the hero's group, then
//! `SetFollowPartyLeader(creature, 1)`), and the party is the hero plus the creatures in the
//! active states (1 and 7 both join through `0x63b9a0` and `0x637560`). The party holds at most
//! [`MAX_PARTY`] members. The follow behaviour is engine-native (the scripts only ask for it with
//! `SetFollowPartyLeader` and read `GetFollowerWouldBeLocation`) and is ported from the party update
//! `0x630f60` / `0x760dc0` / `0x760980` (see NOTES.md, "Party combat AI"): every 0.5 s a member that the follow test
//! picks goes to its formation place. A member in combat is not moved: the shipped scripts' combat round
//! (`rules_core`, run because `IsControlled` is false for it) orders it.

use nwscript::ObjectId;

use crate::actions::{new_command, Body, CommandType, Goal};
use crate::events::EventType;
use crate::script::funcs_group::group_of;
use crate::spawn::Placement;
use crate::world::{object_type, World};

/// The `FollowerState` of a member of the active party.
pub const FOLLOWER_ACTIVE: i32 = 1;
/// LOCKEDACTIVE, used by the campaign for companions required by the current quest.
pub const FOLLOWER_LOCKED_ACTIVE: i32 = 7;
/// Numeric name previously exposed by the formation update.
pub const FOLLOWER_STATE_7: i32 = FOLLOWER_LOCKED_ACTIVE;

/// The two follower states that enter the party's active vector at 0x637560.
pub(crate) fn active_follower_state(state: i32) -> bool {
    matches!(state, FOLLOWER_ACTIVE | FOLLOWER_LOCKED_ACTIVE)
}
/// The `FollowerState` of a companion the party left in camp (the camp scripts set it, GEN_*_IN_CAMP). It is not in
/// the party until the party picker takes it back (see `screens_backend::party::submit`).
pub const FOLLOWER_IN_CAMP: i32 = 2;

/// The radius of the exe's arrival placement search (`0x6c73c0` passes `0x41a00000`, 20.0, to `0x73e370`).
const ARRIVAL_SEARCH_RADIUS: f32 = 20.0;
/// The least distance in metres between two members placed on arrival (GUESSED: two body radii of 0.6).
const ARRIVAL_SPACING: f32 = 1.2;
/// The event script a companion gets when it is hired: `addparty`'s `SetEventScript(member, "player_core.ncs")`.
/// Its events (PERCEPTION_DISAPPEAR and the rest) go to `player_core`, as the hero's do. The save holds no script
/// name for a companion (none of the engine's creature records has one), so a restore sets this again.
pub const HIRED_SCRIPT: &str = "player_core";
/// The plot that holds every companion's camp flags (GUID 25BC6F5E…, `plt_gen00pt_party`). Its script keeps a companion's
/// IN_CAMP and IN_PARTY flags exclusive: setting one clears the other (the case 14 and case 15 handlers, `ncs-dis` of
/// `gen00pt_party`: 0xB40B clears 15, 0xAFB5 clears 14, both with notify 0).
pub const PARTY_PLOT: &str = "gen00pt_party";
/// The `(IN_CAMP, IN_PARTY)` flags of a companion on [`PARTY_PLOT`], by its tag (the plot's `GEN_*_IN_CAMP` and
/// `GEN_*_IN_PARTY`, read from the plot file's names). None for any other creature.
pub fn companion_camp_flags(tag: &str) -> Option<(i64, i64)> {
    Some(match tag {
        "gen00fl_alistair" => (14, 15),
        "gen00fl_dog" => (17, 16),
        "gen00fl_leliana" => (19, 18),
        "gen00fl_loghain" => (20, 21),
        "gen00fl_morrigan" => (22, 23),
        "gen00fl_oghren" => (24, 25),
        "gen00fl_shale" => (27, 26),
        "gen00fl_sten" => (28, 29),
        "gen00fl_wynne" => (30, 31),
        "gen00fl_zevran" => (33, 32),
        _ => return None,
    })
}
/// The script of a party camp area (its ARE `ScriptResRefID`). The camps cam100ar_camp_plains and cam104ar_camp_arch1
/// both run it, and it activates the companions and places them at their `wp_camp_*` waypoints.
pub const CAMP_SCRIPT: &str = "cam000ar_all_camps";
/// Members of the party, the hero included.
pub const MAX_PARTY: usize = 4;
// The follow update always runs: `0x760dc0` passes bRun 1 to both of its walks (`0x69ef30` argument 2, the walk
// command's int slot 1 as in the script handler `0x66f430`) and has no distance rule. (Pass 777; the port's older 4 m
// "run" distance was a guess, and the catch-up speed factor `0x760460` writes at +0xb0c has no reader in the exe.)
/// The party update period (`0x630f60` adds the frame time and acts when it passes the float at `0xb05774`, 0.5 s).
pub const PARTY_UPDATE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);
/// The follow test's slack (the float at `0xc0d230`, 2.0 m): a member within its radius, its formation place's
/// distance and this of the leader does not move. `0x760980` adds a further 2.0 m (the double at `0xae7108`) when the
/// MEMBER's field `+0xb20` (the movement state `IsMoving` tests, `0x666550`) is 0 or 4: a standing member waits for
/// [`FOLLOW_STARTED_EXTRA`] more before it sets off, a moving one follows on at the plain margin (pass 777; state 4 is
/// unknown, so a member with no walk of its own counts as state 0).
pub const FOLLOW_MARGIN: f32 = 2.0;
/// The extra margin of a member that stands still (see [`FOLLOW_MARGIN`]).
pub const FOLLOW_STARTED_EXTRA: f32 = 2.0;
/// A member moves only when its formation place is farther than this from it (the float at `0xaddc94`, 1.0 m).
pub const FOLLOW_MOVE_THRESHOLD: f32 = 1.0;
/// The engine's formation offsets (`0xc0d240`, 11 places of 16 bytes: side, ahead, 0, 0). Slot `i` is the member whose
/// index in the party list is `i + 1`.
pub const FORMATION: [[f32; 2]; 11] = [
    [-1.5, -1.0],
    [1.5, -1.0],
    [0.0, -2.5],
    [-1.5, -4.0],
    [1.5, -4.0],
    [-3.0, -2.0],
    [3.0, -2.0],
    [-1.0, -3.0],
    [1.0, -3.0],
    [-3.5, -1.0],
    [3.5, -1.0],
];

impl World {
    /// The party's followers in the order they joined: creatures in the active follower state
    /// (not the hero), at most [`MAX_PARTY`] - 1.
    pub(crate) fn active_followers(&self) -> Vec<ObjectId> {
        let hero = self.hero();
        // Only an object a script gave a FollowerState can be a follower. The ones found are put
        // in creation order, as the searches list them.
        let mut found: Vec<(u64, ObjectId)> = self
            .game
            .follower_states
            .iter()
            .filter_map(|&id| {
                let o = self.object(id)?;
                (Some(id) != hero
                    && o.object_type & object_type::CREATURE != 0
                    && active_follower_state(self.game.int(id, "FollowerState")))
                .then_some((o.creation_seq(), id))
            })
            .collect();
        found.sort_unstable_by_key(|&(seq, _)| seq);
        // The summons are members beyond the companions' places: the cap counts the companions only
        let (summons, companions): (Vec<ObjectId>, Vec<ObjectId>) = found
            .into_iter()
            .map(|(_, id)| id)
            .partition(|&id| self.is_summon(id));
        companions
            .into_iter()
            .take(MAX_PARTY - 1)
            .chain(summons)
            .collect()
    }

    /// Whether `id` is a summoned creature of the party (see [`World::add_summon`]).
    pub fn is_summon(&self, id: ObjectId) -> bool {
        self.summoners.contains_key(&id)
    }

    /// The summoner of the summoned creature `id`, if it is one.
    pub fn summoner_of(&self, id: ObjectId) -> Option<ObjectId> {
        self.summoners.get(&id).copied()
    }

    /// The party: the hero first, then the followers, at most [`MAX_PARTY`].
    pub fn party(&self) -> Vec<ObjectId> {
        self.party_members()
    }

    /// Approval entries are owned by the party manager, independently of the active party.
    /// Imported entries keep their saved ID, including followers that have not been instantiated.
    fn approval_index(&self, id: ObjectId) -> Option<usize> {
        self.approvals.iter().position(|entry| {
            self.saved_ids
                .get(&entry.id)
                .copied()
                .unwrap_or(ObjectId(entry.id))
                == id
        })
    }

    pub fn follower_approval(&self, id: ObjectId) -> i32 {
        self.approval_index(id)
            .map_or(0, |index| self.approvals[index].approval)
    }

    pub(crate) fn approval_description(&self, id: ObjectId) -> Option<u32> {
        self.approvals.get(self.approval_index(id)?)?.description
    }

    pub(crate) fn set_approval_description(&mut self, id: ObjectId, description: u32) {
        if let Some(index) = self.approval_index(id) {
            self.approvals[index].description = Some(description);
        }
    }

    /// Native 0x635960 appends an entry on enable and erases the entire entry on disable.
    pub(crate) fn enable_follower_approval(&mut self, id: ObjectId, enabled: bool) {
        match (self.approval_index(id), enabled) {
            (Some(index), false) => {
                self.approvals.remove(index);
            }
            (None, true) => self.approvals.push(crate::save_session::SavedApproval {
                id: id.0,
                approval: 0,
                description: None,
            }),
            _ => {}
        }
    }

    pub(crate) fn adjust_approval(&mut self, id: ObjectId, delta: i32) -> bool {
        let Some(index) = self.approval_index(id) else {
            return false;
        };
        let value = &mut self.approvals[index].approval;
        *value = value.wrapping_add(delta).clamp(-100, 100);
        true
    }

    /// Set a follower's approval for the player harness, creating an entry if needed.
    pub fn set_follower_approval(&mut self, id: ObjectId, approval: i32) {
        self.enable_follower_approval(id, true);
        let index = self.approval_index(id).expect("enabled approval");
        self.approvals[index].approval = approval;
    }

    /// A click on a party member other than the hero (a companion in camp): its DIALOGUE event (18) goes to it with
    /// the clicker as creator, as `Creature::click` sends it. The member's EventScript handles it: `creature_core` in
    /// its blueprint (the player_core branch for a joined member is not decoded). `creature_core` checks `DISABLE_FOLLOWER_DIALOG`, the party leader, and the module's
    /// `PARTY_OVERRIDE_DIALOG`, then calls `BeginConversation`, which takes the member's `DialogResRef` when no
    /// override is set). The request waits in the conversation queue for the UI.
    pub fn click_follower(&mut self, clicker: ObjectId, follower: ObjectId) {
        self.dispatch(crate::events::Event::new(
            crate::events::EventType::DIALOGUE,
            clicker,
            follower,
        ));
    }

    /// The label of the `approval_ranges` band `approval` falls in (`Invalid`, `Hostile`, ...), "" without the table.
    pub fn approval_band_label(&self, approval: i32) -> String {
        self.rules
            .tables()
            .approval_band(approval)
            .map(|band| band.label.clone())
            .unwrap_or_default()
    }

    /// The party's followers (not the hero), in the order they joined.
    pub fn followers(&self) -> Vec<ObjectId> {
        self.party_members()
            .into_iter()
            .filter(|&id| Some(id) != self.hero())
            .collect()
    }

    /// The members the player has selected (the HUD's portraits, F1 to F4). Without a valid
    /// selection it is the hero.
    pub fn selected_members(&self) -> Vec<ObjectId> {
        let party = self.party_members();
        let chosen: Vec<ObjectId> = self
            .abilities
            .selected
            .iter()
            .copied()
            .filter(|id| party.contains(id) && !self.is_dead(*id))
            .collect();
        if chosen.is_empty() {
            party.into_iter().take(1).collect()
        } else {
            chosen
        }
    }

    /// Select `members` (those that are in the party).
    pub fn select_members(&mut self, members: &[ObjectId]) {
        let party = self.party_members();
        self.abilities.selected = members
            .iter()
            .copied()
            .filter(|id| party.contains(id))
            .collect();
    }

    /// A selection the player made (a portrait, F1 to F4, the select-all key): as [`World::select_members`], and the
    /// first member the selection newly holds hears ON_SELECT (89). `player_core` handles it (`ncs-dis`, the case at
    /// the `GetEventType` switch): it plays the member's select bark with `PlaySoundSet` (the `ss_types` rows
    /// "EXPLORE SELECT NEUTRAL/FRIENDLY/HATE/LOVE" by the follower's approval). Pass 749. GUESSED: the original's
    /// sender (the engine's select code) was not traced; one bark per selection, to the first newly selected member.
    pub fn player_select(&mut self, members: &[ObjectId]) {
        let before = self.selected_members();
        self.select_members(members);
        let fresh = self
            .selected_members()
            .into_iter()
            .find(|member| !before.contains(member));
        if let Some(member) = fresh {
            self.fire(member, EventType::ON_SELECT, member);
            if Some(member) != self.hero() {
                self.training_event(EventType::TRAINING_FOLLOWER_SELECTED);
            }
        }
    }

    /// The Survival skill level `who` holds, 0 for none (the abilities 100051 to 100054 of `abi_base`: Survival, Improved,
    /// Expert and Master Survival).
    pub fn survival_rank(&mut self, who: ObjectId) -> usize {
        (0..4)
            .rev()
            .find(|k| self.knows_ability(who, 100_051 + k))
            .map_or(0, |k| k as usize + 1)
    }

    /// The highest Survival rank among conscious party members (party field +0x414).
    pub(crate) fn party_survival_rank(&mut self) -> usize {
        self.party_members()
            .into_iter()
            .filter_map(|member| {
                if self.is_down(member) {
                    None
                } else {
                    Some(self.survival_rank(member))
                }
            })
            .max()
            .unwrap_or(0)
    }

    /// Mark a perceived creature, or one the party detects through Survival. The party's best
    /// rank, highest level and ability 4050 are independent aggregates (0x631f30).
    pub fn minimap_reveals(&mut self, leader: ObjectId, target: ObjectId) -> Option<bool> {
        let hostile = self.is_hostile_to(leader, target);
        let party = self.party_members();
        if party.iter().any(|&member| self.perceives(member, target)) {
            return Some(hostile);
        }
        if self.game.int_or(target, "CanBeTracked", 1) == 0 || self.is_down(target) {
            return None;
        }
        let mut rank = 0;
        let mut highest = 0;
        let mut senses_darkspawn = false;
        for member in party {
            if !self.is_down(member) {
                rank = rank.max(self.survival_rank(member));
                highest = highest.max(self.rules.level_of(self.rules.creatures.get(&member)));
                senses_darkspawn |= self.knows_ability(member, 4050);
            }
        }
        if rank == 0 && !senses_darkspawn {
            return None;
        }
        // Ability 4050 alone uses rank one's range, with the species override at 0x6b87f0.
        let level = self.rules.tables.survival.get(rank.max(1) - 1)?.clone();
        let (here, there) = (self.object(leader)?.position, self.object(target)?.position);
        let max = self
            .twoda("ranges")
            .and_then(|t| t.find_row("ID", "16").map(|r| r.float("PrimaryRange")))
            .unwrap_or(71.0);
        let radius = max * level.range / 100.0;
        let distance_squared = here
            .iter()
            .zip(there)
            .map(|(a, b)| (a - b).powi(2))
            .sum::<f32>();
        if distance_squared > radius * radius {
            return None;
        }
        let species_override = senses_darkspawn && self.creature_race_of(target) == Some(7);
        let theirs = self.rules.level_of(self.rules.creatures.get(&target));
        if !species_override && (rank == 0 || theirs > highest.saturating_add(level.detect_level)) {
            return None;
        }
        // A concealed hostile outside sight skips the tracking list at 0x6b890d. The special
        // notice inside sight is separate from a normal appearance and never seeds threat.
        if hostile && self.is_stealthy(target) {
            let mut eye = here;
            let mut other = there;
            eye[2] += crate::ai::EYE_HEIGHT;
            other[2] += crate::ai::EYE_HEIGHT;
            if rank == 0
                || !level.stealth
                || !self.line_clear(eye, other)
                || distance_squared > self.perception_range(leader).powi(2)
            {
                return None;
            }
        }
        Some(rank != 0 && hostile && level.hostility)
    }

    /// Select every member of the party.
    pub fn select_all_members(&mut self) {
        self.abilities.selected = self.party_members();
    }

    /// The leader the followers follow and the camera follows: the selected member when one is
    /// selected, else the hero (guess: the game makes the controlled member the leader).
    pub fn party_leader(&self) -> Option<ObjectId> {
        match self.selected_members().as_slice() {
            [one] => Some(*one),
            _ => self.hero(),
        }
    }

    /// The `FollowerState` the scripts read (`GetFollowerState`): the stored state, else 1 for a party member no script
    /// gave one (the hero, whom the app puts in the party without a recruiting script; gaps/progression-and-quests.md G1).
    /// The follow test reads the same value: without it a hero whose leader is a companion fails the state check, and
    /// a leader that sees him keeps him standing (gaps/playthrough-blockers.md pass 632, item 2).
    pub fn follower_state(&self, id: ObjectId) -> i32 {
        self.game
            .int_set(id, "FollowerState")
            .unwrap_or_else(|| self.party_members().contains(&id) as i32)
    }

    /// ToggleHoldParty's hold: each follower stops following the leader (`FollowPartyLeader` 0, which the follow
    /// skips). Returns each follower's value from before, for [`World::release_party`]. ponytail: the follow flag
    /// stands in for the engine's hold state, which is not decoded; a script that sets the flag during a hold is
    /// overruled when the hold ends.
    pub fn hold_party(&mut self) -> Vec<(ObjectId, i32)> {
        let leader = self.party_leader();
        let before: Vec<(ObjectId, i32)> = self
            .party_members()
            .into_iter()
            .filter(|&id| Some(id) != leader)
            .map(|id| (id, self.game.int_or(id, "FollowPartyLeader", 1)))
            .collect();
        for &(id, _) in &before {
            self.game.set_int(id, "FollowPartyLeader", 0);
        }
        self.party_held = before.iter().map(|&(id, _)| id).collect();
        before
    }

    /// The end of a hold: each follower gets its `FollowPartyLeader` back (see [`World::hold_party`]), and none is held.
    pub fn release_party(&mut self, before: &[(ObjectId, i32)]) {
        for &(id, follow) in before {
            self.game.set_int(id, "FollowPartyLeader", follow);
        }
        self.party_held.clear();
    }

    /// Whether `id` is a follower the player holds (see [`World::hold_party`]). A held follower does not walk to a target
    /// in a fight whose command respects the hold (see `actions`).
    pub fn is_held(&self, id: ObjectId) -> bool {
        self.party_held.contains(&id)
    }

    /// Exercise the shipped first-recruit handler in isolated mounted companion tests.
    /// In play the party scripts send this event themselves, including its three integer parameters.
    #[cfg(test)]
    pub(crate) fn scale_new_follower(&mut self, id: ObjectId) {
        use crate::events::{Event, EventType};
        let Some(hero) = self.hero() else { return };
        // The installed tests exercise XP scaling for a companion already admitted to the party.
        // player_core's RewardXP returns immediately for an actor with follower state 0.
        self.game.set_int(id, "FollowerState", FOLLOWER_IN_CAMP);
        let mut event = Event::new(EventType(1028), hero, id);
        for (index, value) in [1, 0, 0].into_iter().enumerate() {
            event.set_int(index as i32, value);
        }
        self.run_script("player_core", &event.into_value());
    }

    /// The talent points of a plot companion's level, spent from the `InitialTalentID` column of its autolevel table before
    /// event 56 spends what is left (pass 795, GUESSED). The table of each plot companion (`al<name>`, M2DA 256..264:
    /// `sys_chargen` 0x4944 maps the tag to it) has a `TalentID` and an `InitialTalentID` column; the script's spending
    /// loop (`AL_SpendTalentSpellPoints`, 0x634A) reads the Initial column only when its flag is set, which the shipped
    /// script does for the creation's quick start (event 59 with MODE 0 and quick start 1, branch 0x12AE, `AL(1, 1)`), and
    /// event 56 (a level-up) passes 0. The 21 real saves show the Initial column at every level: Sten's, Leliana's,
    /// Zevran's, Loghain's, Oghren's and Wynne's talents are that column's rows in order (Sten at level 19: 14, 3028, 3024,
    /// 28, 3025, 718, 808, 19, 3041 ...), a row that needs an ability the companion lacks waits for it; Morrigan's first nine
    /// are rows 1 to 9 (13001 ... 11007) and Alistair's first six rows 1 to 6 (617 ... 23), after which the player's own
    /// choices show (Alistair's shield talents 704, 37, 12, 36; Morrigan's Heal and Walking Bomb). So each level's points go
    /// to the first rows of the column the companion does not own and meets the prerequisites of (`IsAbilityAvailable`'s test),
    /// in table order; what the column cannot use is left to event 56 (its `TalentID` column). Not read from the engine:
    /// which code sends the quick start for a companion, why the saved order differs a little in the tail (Sten's 17 and 3
    /// come after 3031), and whether the retail levels also ran the attribute weights (`AttWeight`): the saves' attributes
    /// differ from the port's (Morrigan Magic 31 against 26 at level 10).
    pub(crate) fn spend_initial_points(&mut self, id: ObjectId) {
        use crate::chargen::POOL_TALENTS;
        let tag = self
            .object(id)
            .map(|o| o.tag.to_ascii_lowercase())
            .unwrap_or_default();
        let Some(name) = tag.strip_prefix("gen00fl_") else {
            return;
        };
        let Some(table) = self.twoda(&format!("al{name}")) else {
            return;
        };
        for (pool, column) in [(POOL_TALENTS, "InitialTalentID")] {
            let mut left = self.rules.base(id, pool) as i32;
            let rows: Vec<i32> = (0..table.row_count())
                .filter_map(|r| table.row(r))
                .filter(|row| row.int("ID") >= 1)
                .map(|row| row.int(column))
                .take_while(|&ability| ability > 0)
                .collect();
            for ability in rows {
                if left <= 0 {
                    break;
                }
                if !self.creature_ability_list(id).contains(&ability)
                    && self.ability_prerequisites_met(id, ability)
                {
                    self.grant_ability(id, ability);
                    left -= 1;
                }
            }
            self.rules.set_base(id, pool, left.max(0) as f32);
        }
    }

    /// Join the creature `object` to the party as the install's `addparty` does: the active
    /// follower state, the hero's group, and following the leader.
    pub fn join_party(&mut self, object: ObjectId) {
        if let Some(hero) = self.hero() {
            let group = group_of(self, hero);
            self.script.state.cache_group(object, group);
        }
        // addparty's SetEventScript: a hired companion's events go to player_core, which selects its injury on AFTER_DEATH
        // (creature_core, the blueprint's script, selects none).
        if Some(object) != self.hero() {
            if let Some(o) = self.object_mut(object) {
                o.script = Some(HIRED_SCRIPT.to_string());
            }
        }
        self.remember_in_pool(object);
        self.apply_package_switch(object);
        self.game.set_int(object, "FollowerState", FOLLOWER_ACTIVE);
        self.game.set_int(object, "FollowPartyLeader", 1);
        // A companion with no tactic list of its own (a save gives one) takes its starting preset (see
        // `World::default_preset`). The package's `FollowerBehavior` is not applied: the shipped combat AI reads the
        // creature's AI_BEHAVIOR (property 18, `tables::AI_BEHAVIOR`), `player_core` 0x1131A sets that from it only when it is
        // 0 or more, and all nine packages of the install have -1 (the DEFAULT row). The spawn's SetNumTactics only sizes the
        // list with disabled entries, so a list counts as its own only when one of its entries is enabled.
        self.assign_default_preset(object);
        self.load_follower_tactics(object);
    }

    /// Put `id` in the party pool (see [`World::party_pool`]): once, and never the hero.
    pub(crate) fn remember_in_pool(&mut self, id: ObjectId) {
        if Some(id) != self.hero() && !self.party_pool.contains(&id) {
            self.party_pool.push(id);
        }
    }

    /// Take `id` out of the party pool (the exe's dismissal, `SetFollowerState` 0): the picker no longer lists it.
    pub(crate) fn forget_from_pool(&mut self, id: ObjectId) {
        self.party_pool.retain(|&p| p != id);
    }

    /// The pool members that exist and are not in the party, in the order they joined the pool. The party
    /// picker lists them after the party, and `GetPartyPoolList` answers them.
    pub fn pool_members(&self) -> Vec<ObjectId> {
        let party = self.party_members();
        self.party_pool
            .iter()
            .copied()
            .filter(|&id| self.contains(id) && !party.contains(&id))
            .collect()
    }

    /// What `GetPartyPoolList` answers: the exe's pool vector (party+0x244, ROUTINES.md 395). The hero comes first, then
    /// every companion the party knows: the active party, the companions in camp and the rest of the pool, each once. The
    /// save's list (`pool_members`, the party picker's) leaves out the hero and the active members; the exe's writer
    /// skips the leader and writes the party members too (gaps/playthrough-blockers.md pass 168).
    pub fn pool_roster(&self) -> Vec<ObjectId> {
        let mut roster: Vec<ObjectId> = Vec::new();
        let hero = self.hero().into_iter();
        let camp = self.in_camp_followers();
        for id in hero
            .chain(self.party_members())
            .chain(camp)
            .chain(self.party_pool.iter().copied())
        {
            if self.contains(id) && !roster.contains(&id) {
                roster.push(id);
            }
        }
        roster
    }

    /// Make a new creature of blueprint `resref` a pool member, not in the party and not in the area (the
    /// debug op `play pool`). It joins the party when the party picker takes it.
    pub fn add_to_pool(&mut self, resref: &str) -> Result<ObjectId, String> {
        let hero = self.hero().ok_or("no hero")?;
        let (position, orientation, area) = self
            .object(hero)
            .map(|o| (o.position, o.orientation, o.area))
            .ok_or("no hero")?;
        let at = Placement {
            area,
            position: [position[0] + 1.0, position[1] + 1.0, position[2]],
            orientation,
        };
        let id = self.spawn(object_type::CREATURE, resref, "", at)?;
        if let Some(object) = self.object_mut(id) {
            object.area = None;
        }
        self.remember_in_pool(id);
        Ok(id)
    }

    /// Put the party member `id` beside the hero, for a follower that is not in the area (one the party
    /// picker added). Members the area placed keep their place: they walk to the formation themselves.
    pub(crate) fn place_beside_hero(&mut self, id: ObjectId, index: usize) {
        if self.in_area(id) {
            return;
        }
        let Some(hero) = self
            .hero()
            .and_then(|h| self.object(h))
            .map(|o| (o.position, o.orientation))
        else {
            return;
        };
        let angle = 2.4 + index as f32 * 1.3;
        if let Some(o) = self.object_mut(id) {
            o.position = [
                hero.0[0] + angle.cos() * 1.8,
                hero.0[1] + angle.sin() * 1.8,
                hero.0[2],
            ];
            o.orientation = hero.1;
        }
    }

    /// Make the creature of blueprint `resref` a member of the party, next to the hero. Returns
    /// its object (the party is full: an error).
    pub fn add_follower(&mut self, resref: &str) -> Result<ObjectId, String> {
        let companions = self
            .party_members()
            .into_iter()
            .filter(|&id| !self.is_summon(id))
            .count();
        if companions >= MAX_PARTY {
            return Err("the party is full".to_owned());
        }
        self.new_follower(resref)
    }

    /// Make the summoned creature `resref`, made by `summoner`, a member of the party beside the hero. It is a follower
    /// like a companion, but it does not count toward [`MAX_PARTY`] (a save holds it as an active member, Slot_18 has
    /// three companions and two summons). Its summoner is the one it is linked to (`summoner_of`).
    pub fn add_summon(&mut self, resref: &str, summoner: ObjectId) -> Result<ObjectId, String> {
        let id = self.new_follower(resref)?;
        self.summoners.insert(id, summoner);
        Ok(id)
    }

    /// Make the creature `id` a summon of `summoner`: a follower with no cap, on the spot its ability's script placed
    /// it (the `CreateObject` of an ability script, see `funcs_items`). The summon is in the party until it dies
    /// ([`World::leave_summon`]).
    pub(crate) fn join_summon(&mut self, id: ObjectId, summoner: ObjectId) {
        self.summoners.insert(id, summoner);
        self.join_party(id);
    }

    /// A summon that dies leaves the party and the summoners: its follower state goes to not active, so it is no
    /// member, and the death goes on as for any creature. Nothing for a creature that is not a summon.
    pub(crate) fn leave_summon(&mut self, id: ObjectId) {
        if self.summoners.remove(&id).is_some() {
            self.game.set_int(id, "FollowerState", 0);
        }
    }

    /// The creature of blueprint `resref` joined to the party beside the hero, with no cap (see [`World::add_follower`]).
    fn new_follower(&mut self, resref: &str) -> Result<ObjectId, String> {
        let hero = self.hero().ok_or("no hero")?;
        let (position, orientation, area) = self
            .object(hero)
            .map(|o| (o.position, o.orientation, o.area))
            .ok_or("no hero")?;
        let at = Placement {
            area,
            position: [position[0] + 1.0, position[1] + 1.0, position[2]],
            orientation,
        };
        let id = self.spawn(object_type::CREATURE, resref, "", at)?;
        // Like the hero, a follower belongs to no area, so it stays when the party changes area
        if let Some(object) = self.object_mut(id) {
            object.area = None;
        }
        self.join_party(id);
        Ok(id)
    }

    /// Make the creature of blueprint `resref` a companion left in camp: no area, not in the party, with the
    /// follower state FOLLOWER_IN_CAMP (a save restores one so). A script hires it back with its own routine.
    pub fn add_in_camp_follower(&mut self, resref: &str) -> Result<ObjectId, String> {
        let hero = self.hero().ok_or("no hero")?;
        let (position, orientation, area) = self
            .object(hero)
            .map(|o| (o.position, o.orientation, o.area))
            .ok_or("no hero")?;
        let at = Placement {
            area,
            position: [position[0] + 1.0, position[1] + 1.0, position[2]],
            orientation,
        };
        let id = self.spawn(object_type::CREATURE, resref, "", at)?;
        if let Some(object) = self.object_mut(id) {
            object.area = None;
        }
        self.remember_in_pool(id);
        self.game.set_int(id, "FollowerState", FOLLOWER_IN_CAMP);
        // A save made in a camp restores the companion into it (its saved position is set by the caller)
        self.join_camp_area(id);
        Ok(id)
    }

    /// Whether the current area is a party camp (it runs [`CAMP_SCRIPT`]).
    pub fn in_camp(&self) -> bool {
        self.current_area()
            .and_then(|area| self.object(area))
            .and_then(|object| object.script.as_deref())
            == Some(CAMP_SCRIPT)
    }

    /// A companion the camp activates (`SetObjectActive` with 1) joins the camp area when it has none: the activation
    /// puts it in the area, and the camp script then places it with `SetPosition` at its `wp_camp_*` waypoint. Only a
    /// pool member (a companion the party knows) with no area, and only in a camp; anywhere else nothing changes.
    pub(crate) fn join_camp_area(&mut self, id: ObjectId) {
        if self.in_camp() {
            self.attach_pool_member_to_area(id);
        }
    }

    /// An area script can activate a pooled companion as a local actor without adding them to the travelling party.
    /// Redcliffe's upstairs script does this before placing Loghain or Alistair and Morrigan at their waypoints.
    pub(crate) fn stage_pool_member(&mut self, id: ObjectId, caller: ObjectId) {
        if self.current_area() == Some(caller)
            && self.party_pool.contains(&id)
            && !self.party_members().contains(&id)
        {
            self.attach_pool_member_to_area(id);
        }
    }

    fn attach_pool_member_to_area(&mut self, id: ObjectId) {
        if Some(id) == self.hero() || !self.party_pool.contains(&id) {
            return;
        }
        let Some(area) = self.current_area() else {
            return;
        };
        if let Some(object) = self.object_mut(id) {
            if object.object_type & object_type::CREATURE != 0 && object.area.is_none() {
                object.area = Some(area);
            }
        }
    }

    /// A companion the party left in camp that is active but has no area, in a camp, is put into the camp area. A save
    /// holds a pool member with no area, and `SetObjectActive 1` (which `join_camp_area` answers) is not run again on a
    /// load, so a camp companion a script had placed (Loghain at his waypoint, Slot_19) loaded unseen. Pass 734, GUESSED:
    /// whether the exe puts an active camp member back is not known; this does what the activation would have done.
    pub(crate) fn settle_camp_companions(&mut self) {
        if !self.in_camp() {
            return;
        }
        for id in self.in_camp_followers() {
            if self
                .object(id)
                .is_some_and(|o| o.active && o.area.is_none())
            {
                self.join_camp_area(id);
            }
        }
    }

    /// Resolve an authored line's speaker or listener without changing script tag lookup.
    /// Duplicate placements can include an inactive story variant or a previous area's
    /// actor. Keep the named participant when possible, then prefer a live local actor.
    /// Preserve newest-first ties and single offstage voices for scripted scenes.
    pub fn line_speaker(&self, speaker_tag: &str, npc: ObjectId) -> ObjectId {
        if speaker_tag.is_empty() || speaker_tag.eq_ignore_ascii_case(crate::conversation::PLAYER) {
            return npc;
        }
        let candidates = self.objects_with_tag(speaker_tag);
        let mut party = None;
        candidates
            .iter()
            .copied()
            .filter(|&id| {
                self.object(id)
                    .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
            })
            .max_by_key(|&id| {
                if candidates.len() == 1 {
                    return (false, false, false);
                }
                let present = self.creature_can_be_targeted(id) && !self.is_dead(id);
                let local = self.in_area(id)
                    || party.get_or_insert_with(|| self.party_members()).contains(&id);
                (present, present && id == npc, local)
            })
            .unwrap_or(npc)
    }

    /// Whether `id` is a companion of the party that a camp keeps when the camp is left: a party member, or one the
    /// camp left (FollowerState [`FOLLOWER_IN_CAMP`]). The hero is not.
    pub(crate) fn is_camp_companion(&self, id: ObjectId) -> bool {
        Some(id) != self.hero()
            && self
                .object(id)
                .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
            && (self.party_members().contains(&id)
                || self.game.int(id, "FollowerState") == FOLLOWER_IN_CAMP)
    }

    /// Whether `id` is an object of the area being played (a creature the area placed), as against
    /// one the party carries between areas.
    /// The companions the party left in camp (FollowerState [`FOLLOWER_IN_CAMP`]), in the order they joined.
    pub fn in_camp_followers(&self) -> Vec<ObjectId> {
        let hero = self.hero();
        let mut found: Vec<(u64, ObjectId)> = self
            .game
            .follower_states
            .iter()
            .filter_map(|&id| {
                let o = self.object(id)?;
                (Some(id) != hero
                    && o.object_type & object_type::CREATURE != 0
                    && self.game.int(id, "FollowerState") == FOLLOWER_IN_CAMP)
                    .then_some((o.creation_seq(), id))
            })
            .collect();
        found.sort_unstable_by_key(|&(seq, _)| seq);
        found.into_iter().map(|(_, id)| id).collect()
    }

    pub fn in_area(&self, id: ObjectId) -> bool {
        self.object(id)
            .is_some_and(|o| o.area.is_some() && o.area == self.current_area())
    }

    /// Put the followers beside the leader (after an area change). Every member but the leader goes, the hero too
    /// when a companion leads (`followers` leaves the hero out, so he was left where the old area had him).
    ///
    /// Pass 798, GUESSED: each follower takes its ring slot round the leader (1.8 m, the angle by party order) unless
    /// that point is off the navmesh's walkable cells or within [`ARRIVAL_SPACING`] of someone already placed; then the
    /// nearest ring, out to [`ARRIVAL_SEARCH_RADIUS`], that has a free walkable point. The exe's arrival (`0x6c73c0`)
    /// runs a placement search of radius 20.0 (`0x73e370`) for the members whose component answers true at vcall
    /// +0x6c, then places them (vcall +0xf8); which members those are and the search's cost function were not read,
    /// so every member gets the search here.
    pub fn gather_followers(&mut self) {
        let Some(leader) = self.party_leader() else {
            return;
        };
        let Some((lead, orientation)) = self.object(leader).map(|o| (o.position, o.orientation))
        else {
            return;
        };
        let others: Vec<ObjectId> = self
            .party_members()
            .into_iter()
            .filter(|&id| id != leader)
            .collect();
        let mut taken = vec![lead];
        for (i, id) in others.into_iter().enumerate() {
            let spot = self.arrival_spot(lead, 2.4 + i as f32 * 1.3, &taken);
            taken.push(spot);
            if let Some(o) = self.object_mut(id) {
                o.position = spot;
                o.orientation = orientation;
            }
        }
    }

    /// The first point of the rings round `lead` (from 1.8 m out to [`ARRIVAL_SEARCH_RADIUS`], twelve points a ring, the
    /// first at `angle`) that is walkable and at least [`ARRIVAL_SPACING`] from every point in `taken`. The slot itself
    /// (1.8 m at `angle`) when nothing qualifies, or when the area has no navmesh and nobody stands there.
    fn arrival_spot(&mut self, lead: [f32; 3], angle: f32, taken: &[[f32; 3]]) -> [f32; 3] {
        let at = |radius: f32, step: usize| {
            let a = angle + step as f32 * std::f32::consts::TAU / 12.0;
            [
                lead[0] + a.cos() * radius,
                lead[1] + a.sin() * radius,
                lead[2],
            ]
        };
        let mut radius = 1.8;
        while radius <= ARRIVAL_SEARCH_RADIUS {
            for step in 0..12 {
                let point = at(radius, step);
                let clear = taken.iter().all(|t| {
                    ((t[0] - point[0]).powi(2) + (t[1] - point[1]).powi(2)).sqrt()
                        >= ARRIVAL_SPACING
                });
                if clear && self.point_is_walkable(point) != Some(false) {
                    return point;
                }
            }
            radius += 0.8;
        }
        at(1.8, 0)
    }

    /// The formation place `slot` (0 to 10) of the leader: the engine's offset table (`0xc0d240`, 16 bytes a slot)
    /// turned by the leader's facing. `x` is to the leader's side, `y` ahead (negative is behind).
    pub fn formation_place(&self, leader: ObjectId, slot: usize) -> Option<[f32; 3]> {
        let lead = self.object(leader)?.position;
        let forward = crate::facing::forward(self.object(leader)?.orientation);
        let [x, y] = FORMATION[slot.min(FORMATION.len() - 1)];
        // 0x7605b0 rotates the formation offsets from local +X and +Y. Facing is
        // local +Y, so the +X basis is (forward.y, -forward.x).
        let [fx, fy, _] = forward;
        Some([
            lead[0] + x * fy + y * fx,
            lead[1] - x * fx + y * fy,
            lead[2],
        ])
    }

    /// The formation slot of `id` for `leader` (`0x631d90`): its index in the party list minus one; the member at
    /// index 0 takes the place the leader left (the leader's index minus one). None for a creature outside the list.
    pub fn formation_slot_of(&self, leader: ObjectId, id: ObjectId) -> Option<usize> {
        let party = self.party_members();
        let leader_at = party.iter().position(|&m| m == leader)?;
        let at = party.iter().position(|&m| m == id)?;
        if at == 0 {
            leader_at.checked_sub(1)
        } else {
            Some(at - 1)
        }
    }

    /// The place of the follower `id` in the formation of `leader`.
    pub fn formation_slot(&self, leader: ObjectId, id: ObjectId) -> Option<[f32; 3]> {
        let slot = self.formation_slot_of(leader, id)?;
        self.formation_place(leader, slot)
    }

    /// What the engine's follow test (`0x760980`) reads of `member` following `leader`.
    fn follow_facts(
        &mut self,
        leader: ObjectId,
        member: ObjectId,
        slot: usize,
    ) -> Option<FollowFacts> {
        let lead = self.object(leader)?.position;
        let here = self.object(member)?.position;
        let distance = ((here[0] - lead[0]).powi(2)
            + (here[1] - lead[1]).powi(2)
            + (here[2] - lead[2]).powi(2))
        .sqrt();
        let [fx, fy] = FORMATION[slot.min(FORMATION.len() - 1)];
        let radius = self.body_radius(member);
        let member_command = match self.current_command(member) {
            None => MemberCommand::None,
            Some(head) => {
                let cmd = head.borrow();
                match cmd.body {
                    Body::Walk { .. } if cmd.ty == CommandType::MoveToLocation => {
                        MemberCommand::Moving {
                            ordered: cmd.player_issued,
                        }
                    }
                    Body::Animate { .. } => MemberCommand::Animation,
                    _ => MemberCommand::Other,
                }
            }
        };
        let leader_death_blow = self
            .current_command(leader)
            .is_some_and(|head| head.borrow().ty == CommandType::DeathBlow);
        let member_state = self.follower_state(member);
        // A creature with no area of its own is one the party carries (a save's hero and companions): it is in the area
        // being played. A member a script created in the area (the Taig's scouts, `CreateObject` then `AddToParty`) has
        // the area set, so the two must be compared as the area they are in, not as stored.
        let current = self.current_area();
        let same_area =
            self.object(member)?.area.or(current) == self.object(leader)?.area.or(current);
        let perceives = self.ai.perceived_by(leader).contains(&member);
        Some(FollowFacts {
            distance,
            margin: radius
                + fx.hypot(fy)
                + FOLLOW_MARGIN
                + if matches!(member_command, MemberCommand::Moving { .. }) {
                    0.0
                } else {
                    FOLLOW_STARTED_EXTRA
                },
            member_command,
            leader_death_blow,
            same_area,
            member_state_ok: active_follower_state(member_state)
                || self.game.int(member, "NonPartyFollower") == 1,
            member_down: self.is_down(member),
            member_in_combat: self.is_in_combat(member),
            leader_in_combat: self.is_in_combat(leader),
            leader_perceives_member: perceives,
        })
    }

    /// The live, active creatures of the current area that follow the party leader without being in the party (the
    /// membership registered by `AddNonPartyFollower`), at most as many as the
    /// formation has places for.
    pub(crate) fn non_party_followers(&self, party: &[ObjectId]) -> Vec<ObjectId> {
        let room = FORMATION
            .len()
            .saturating_sub(party.len().saturating_sub(1));
        self.objects_in_order()
            .into_iter()
            .filter(|&id| {
                !party.contains(&id)
                    && self.game.int(id, "NonPartyFollower") == 1
                    && self.object(id).is_some_and(|o| {
                        o.object_type & object_type::CREATURE != 0
                            && o.active
                            && o.area.is_some()
                            && o.area == self.current_area()
                    })
                    && !self.is_down(id)
            })
            .take(room)
            .collect()
    }

    /// The non-party followers of the area with their tags and places, for the scripted runs' status (pass 738).
    pub fn non_party_follower_status(&self) -> Vec<String> {
        self.non_party_followers(&self.party())
            .into_iter()
            .filter_map(|id| {
                let o = self.object(id)?;
                Some(format!(
                    "{} {:.1},{:.1}",
                    o.tag, o.position[0], o.position[1]
                ))
            })
            .collect()
    }

    /// The party update (`0x630f60`, every [`PARTY_UPDATE_INTERVAL`] of game time, called from the leader's own
    /// update): while the game is in explore or combat mode (the view state `0x640060` is 0 or 1) and the party has
    /// more than the leader, each member the follow test (`0x760980`, [`should_follow`]) picks and that is more than
    /// [`FOLLOW_MOVE_THRESHOLD`] from its formation place (`0x760dc0`) is sent there: a MoveToLocation when the leader
    /// perceives it, a JumpToLocation when it does not. A member does not follow in combat; the scripts' combat
    /// round (`rules_core`) runs it instead.
    pub(crate) fn tick_followers(&mut self) {
        let Some(leader) = self.party_leader() else {
            return;
        };
        let Some(lead) = self.object(leader).map(|o| o.position) else {
            return;
        };
        // DAO_FOLLOW_LOG: each follower's distance from the leader, every 30 game ticks (the lag measurement).
        static FOLLOW_CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if std::env::var_os("DAO_FOLLOW_LOG").is_some()
            && FOLLOW_CALLS
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                .is_multiple_of(30)
        {
            for id in self.followers() {
                if let Some(here) = self.object(id).map(|o| o.position) {
                    let d = (here[0] - lead[0]).hypot(here[1] - lead[1]);
                    eprintln!(
                        "[follow] t {:.1} {id:?} dist {d:.2} at {:.1},{:.1} game_mode {} leader_down {}",
                        self.now().as_secs_f32(),
                        here[0],
                        here[1],
                        self.script.state.game_mode,
                        self.is_down(leader)
                    );
                }
            }
        }
        // 0x630f60 / 0x760dc0: the explore and combat views only, and only a party of more than the leader.
        if !matches!(self.script.state.game_mode, 0 | 1) || self.is_down(leader) {
            return;
        }
        let party = self.party_members();
        // The creatures added by AddNonPartyFollower walk in the formation places after the
        // party's. Pass 734, GUESSED: the exe's follow of a non-party follower was not read; they take the same follow test.
        let outsiders = self.non_party_followers(&party);
        if party.len() < 2 && outsiders.is_empty() {
            return;
        }
        let mut entries: Vec<(ObjectId, Option<usize>)> =
            party.iter().map(|&id| (id, None)).collect();
        entries.extend(
            outsiders
                .iter()
                .enumerate()
                .map(|(k, &id)| (id, Some(party.len().saturating_sub(1) + k))),
        );
        for (id, fixed) in entries {
            if id == leader
                || !self.contains(id)
                || self.game.int_or(id, "FollowPartyLeader", 1) == 0
            {
                continue;
            }
            let Some(slot) = fixed.or_else(|| self.formation_slot_of(leader, id)) else {
                continue;
            };
            if slot >= FORMATION.len() {
                continue;
            }
            let Some(facts) = self.follow_facts(leader, id, slot) else {
                continue;
            };
            if !should_follow(&facts) {
                continue;
            }
            let Some(here) = self.object(id).map(|o| o.position) else {
                continue;
            };
            let Some(place) = self.formation_place(leader, slot) else {
                continue;
            };
            let off = ((place[0] - here[0]).powi(2)
                + (place[1] - here[1]).powi(2)
                + (place[2] - here[2]).powi(2))
            .sqrt();
            if off <= FOLLOW_MOVE_THRESHOLD {
                self.ai.follow_retry.remove(&id);
                continue;
            }
            if !facts.leader_perceives_member {
                // Out of the leader's sight the member is put at its place (`0x73d080`, command 10).
                let jump = new_command(
                    CommandType::JumpToLocation,
                    Body::Jump {
                        goal: Goal::Point(place),
                    },
                );
                self.add_command(id, &jump, false, false, None);
                continue;
            }
            // A walk to the place that ended still out of reach was given before (`issued`): the place is blocked
            // (inside an obstacle, or cut off). The next walk goes to the leader's own cell, which is walkable, and
            // the walks wait FOLLOW_RETRY, so a blocked place does not start a walk every update.
            let now = self.now();
            let retry = self.ai.follow_retry.get(&id).copied().unwrap_or_default();
            if now < retry.next {
                continue;
            }
            // 0x760dc0: a head command that is a walk (`0x73c600` is 20) is not replaced; its goal parameters are
            // rewritten to the new place (0x761042 to 0x761097), so a walker follows its place while it moves (pass
            // 280's gap). The other branch (`0x69ef30`) queues a new walk, and runs when the walk has ended.
            if let MemberCommand::Moving { .. } = facts.member_command {
                self.retarget_walk(id, place, true);
                continue;
            }
            let stuck = retry.issued;
            let goal = if stuck { lead } else { place };
            let walk = new_command(
                CommandType::MoveToLocation,
                Body::Walk {
                    goals: vec![Goal::Point(goal)],
                    fast: true,
                    straight: false,
                },
            );
            self.add_command(id, &walk, false, false, None);
            self.ai.follow_retry.insert(
                id,
                crate::ai::FollowRetry {
                    issued: true,
                    next: if stuck {
                        now + crate::ai::FOLLOW_RETRY
                    } else {
                        now
                    },
                },
            );
        }
    }
}

/// What the follow test reads of the member and the leader (`0x760980`).
#[derive(Clone, Debug)]
pub(crate) struct FollowFacts {
    /// The distance between the two creatures.
    pub distance: f32,
    /// The distance inside which the member stays put: its radius, its formation place's distance from the leader and
    /// [`FOLLOW_MARGIN`].
    pub margin: f32,
    pub member_command: MemberCommand,
    /// The leader's current command is a death blow (type 38).
    pub leader_death_blow: bool,
    pub same_area: bool,
    /// The member's `FollowerState` is the party's (1) or 7.
    pub member_state_ok: bool,
    pub member_down: bool,
    pub member_in_combat: bool,
    pub leader_in_combat: bool,
    /// The member is in the leader's perceived set (`0x760940`, the set at creature +0xc18).
    pub leader_perceives_member: bool,
}

/// The member's running command, as far as the follow test tells them apart (`0x73c600`, the type byte).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemberCommand {
    None,
    /// MoveToLocation (type 20). The test lets one go on when its order is not a player's.
    Moving {
        ordered: bool,
    },
    /// PlayAnimation (type 14).
    Animation,
    Other,
}

/// The follow test `0x760980(member, leader, slot)`, verified in DAOrigins.exe:
/// - false when the member is already within [`FollowFacts::margin`] of the leader, or the leader's command is a
///   death blow;
/// - in the leader's area, a member that is a party follower in state 1 or 7, alive, and not in combat follows when it
///   has no command, is moving on an order that is not the player's, or is playing an animation; any other command
///   does not;
/// - then, whatever that gave and in any area, a member follows when neither it nor the leader is in combat, the
///   leader is alive, and the leader does not perceive it.
pub(crate) fn should_follow(f: &FollowFacts) -> bool {
    if f.distance < f.margin || f.leader_death_blow {
        return false;
    }
    if f.same_area && f.member_state_ok && !f.member_down && !f.member_in_combat {
        match f.member_command {
            MemberCommand::None | MemberCommand::Animation => return true,
            MemberCommand::Moving { ordered: false } => return true,
            MemberCommand::Moving { ordered: true } | MemberCommand::Other => {}
        }
    }
    // The tail of 0x760980, reached from every path that did not return true.
    !f.leader_in_combat && !f.member_in_combat && !f.member_down && !f.leader_perceives_member
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::{test_world, Object};

    /// A hold stops the followers following and leaves the leader alone; its release gives each follower the value it
    /// had, a follower a script had already stopped included.
    #[test]
    fn a_hold_stops_the_followers_and_its_release_restores_them() {
        let (mut world, hero, a, b) = party_of_three();
        world.game.set_int(b, "FollowPartyLeader", 0);
        let follow = |w: &World, id| w.game.int_or(id, "FollowPartyLeader", 1);
        let before = world.hold_party();
        assert_eq!((follow(&world, a), follow(&world, b)), (0, 0));
        assert!(before.iter().all(|&(id, _)| id != hero));
        // The held set is the followers the hold stopped: the leader is not held, and the release clears it.
        assert_eq!(
            (world.is_held(a), world.is_held(b), world.is_held(hero)),
            (true, true, false)
        );
        world.release_party(&before);
        assert_eq!((follow(&world, a), follow(&world, b)), (1, 0));
        assert!(!world.is_held(a) && !world.is_held(b));
    }

    #[test]
    fn a_summon_is_a_member_and_does_not_take_a_companions_place() {
        // Four companions join (the cap is three) and a summon of the hero's: the summon is in the party, the fourth
        // companion is not, and the summon is not counted as one of the three.
        let (mut world, hero, a, b) = party_of_three();
        let c = world.insert(Object::new(object_type::CREATURE, "c"));
        world.join_party(c);
        let d = world.insert(Object::new(object_type::CREATURE, "d"));
        world.join_party(d);
        let bear = world.insert(Object::new(object_type::CREATURE, "bear_black"));
        world.join_party(bear);
        world.summoners.insert(bear, hero);
        assert!(world.is_summon(bear));
        assert!(!world.is_summon(c));
        assert_eq!(world.summoner_of(bear), Some(hero));
        assert_eq!(world.party(), vec![hero, a, b, c, bear]);
        assert!(!world.party().contains(&d));
        // The summon comes last in the party's list, so it takes no formation place of a companion
        assert_eq!(world.followers().last(), Some(&bear));
    }

    #[test]
    fn a_cast_summon_joins_uncapped_and_leaves_when_it_dies() {
        // Three companions fill the cap. A creature an ability makes (join_summon) is a member with no place of its
        // own, and when it dies it is no member, and it is no summon any more.
        let (mut world, hero, a, b) = party_of_three();
        let c = world.insert(Object::new(object_type::CREATURE, "c"));
        world.join_party(c);
        let bear = world.insert(Object::new(object_type::CREATURE, "bear_black"));
        world.join_summon(bear, hero);
        assert!(world.is_summon(bear));
        assert_eq!(world.summoner_of(bear), Some(hero));
        assert!(world.party().contains(&bear));
        assert_eq!(world.party(), vec![hero, a, b, c, bear]);
        world.leave_summon(bear);
        assert!(!world.is_summon(bear));
        assert!(!world.party().contains(&bear));
        // A creature that is not a summon is left alone
        world.leave_summon(c);
        assert!(world.party().contains(&c));
    }

    #[test]
    fn a_follower_that_joins_after_the_party_list_is_set_is_a_member() {
        // AddToParty and RemoveFromParty write the party list. A follower that a script joins afterwards (addparty)
        // must still be a member, not only the ones the list named.
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.set_party(vec![hero]);
        let companion = world.insert(Object::new(object_type::CREATURE, "companion"));
        world.join_party(companion);
        assert!(world.party().contains(&companion));
    }

    /// Make an area object of `resref` the current area, with `script` as its area script.
    fn make_current_area(world: &mut World, resref: &str, script: &str) -> ObjectId {
        let mut area = Object::new(object_type::AREA, resref);
        area.resref = resref.into();
        area.script = Some(script.into());
        let id = world.insert(area);
        world.current_area = Some(id);
        id
    }

    #[test]
    fn a_camp_activates_the_companion_it_left_into_the_camp_area() {
        // The camp activates each companion (SetObjectActive 1) and then places it at its waypoint (SetPosition). A companion
        // with no area joins the camp area when it is activated there; the same call anywhere else does nothing.
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let camp = make_current_area(&mut world, "cam100ar_camp_plains", CAMP_SCRIPT);
        let companion = world.insert(Object::new(object_type::CREATURE, "gen00fl_alistair"));
        world.remember_in_pool(companion);
        world
            .game
            .set_int(companion, "FollowerState", FOLLOWER_IN_CAMP);
        world.join_camp_area(companion);
        assert_eq!(world.object(companion).and_then(|o| o.area), Some(camp));
        assert!(world.area_instances().contains(&companion));

        let other = make_current_area(&mut world, "cir100ar_docks", "cir100ar_docks");
        let stray = world.insert(Object::new(object_type::CREATURE, "gen00fl_wynne"));
        world.remember_in_pool(stray);
        world.join_camp_area(stray);
        assert_eq!(
            world.object(stray).and_then(|o| o.area),
            None,
            "outside a camp nothing changes ({other:?})"
        );
    }

    #[test]
    fn the_pool_roster_holds_the_hero_and_every_companion_the_party_knows() {
        // GetPartyPoolList answers the exe's pool vector (party+0x244): the hero (the save's list leaves him out
        // by the leader's skip), the active companions, the companions in camp and the rest of the pool. The
        // camp's injury cure runs over it, so the hero and each companion are in it once.
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let in_party = world.insert(Object::new(object_type::CREATURE, "gen00fl_morrigan"));
        world.join_party(in_party);
        let in_camp = world.insert(Object::new(object_type::CREATURE, "gen00fl_wynne"));
        world.remember_in_pool(in_camp);
        world
            .game
            .set_int(in_camp, "FollowerState", FOLLOWER_IN_CAMP);
        let left = world.insert(Object::new(object_type::CREATURE, "gen00fl_leliana"));
        world.remember_in_pool(left);

        let roster = world.pool_roster();
        assert_eq!(
            roster.first(),
            Some(&hero),
            "the hero comes first: {roster:?}"
        );
        for id in [in_party, in_camp, left] {
            assert!(roster.contains(&id), "{id:?} is in the roster: {roster:?}");
        }
        assert_eq!(roster.len(), 4, "each member once: {roster:?}");
        // The party picker's list is still the members that are not in the party.
        assert_eq!(world.pool_members(), vec![in_camp, left]);
    }

    #[test]
    fn joining_the_party_gives_the_companion_the_hire_script() {
        // addparty sets the hired companion's event script to player_core (SetEventScript), so its AFTER_DEATH
        // selects an injury on getting up (player_core, sys_injury). A companion the port joins without that
        // script kept its blueprint's creature_core, and got no injury.
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let ally = world.insert(Object::new(object_type::CREATURE, "gen00fl_alistair"));
        world.object_mut(ally).expect("ally").script = Some("creature_core".to_string());
        world.join_party(ally);
        assert_eq!(
            world.object(ally).and_then(|o| o.script.as_deref()),
            Some(HIRED_SCRIPT)
        );
    }

    #[test]
    fn an_active_camp_companion_with_no_area_is_put_into_the_camp_on_the_next_tick() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let camp = make_current_area(&mut world, "cam100ar_camp_plains", CAMP_SCRIPT);
        let loghain = world.insert(Object::new(object_type::CREATURE, "gen00fl_loghain"));
        world.remember_in_pool(loghain);
        world
            .game
            .set_int(loghain, "FollowerState", FOLLOWER_IN_CAMP);
        world.object_mut(loghain).expect("loghain").active = true;
        assert_eq!(world.object(loghain).and_then(|o| o.area), None);
        world.settle_camp_companions();
        assert_eq!(world.object(loghain).and_then(|o| o.area), Some(camp));
    }

    #[test]
    fn leaving_the_camp_keeps_its_companions_in_the_world_without_an_area() {
        // The party picker takes the companions back after the camp: they must still exist, with no area, after the
        // camp's objects are removed. A creature the camp did not place is removed as before.
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let camp = make_current_area(&mut world, "cam100ar_camp_plains", CAMP_SCRIPT);
        let in_party = world.insert(Object::new(object_type::CREATURE, "gen00fl_morrigan"));
        world.join_party(in_party);
        let in_camp = world.insert(Object::new(object_type::CREATURE, "gen00fl_wynne"));
        world.remember_in_pool(in_camp);
        world
            .game
            .set_int(in_camp, "FollowerState", FOLLOWER_IN_CAMP);
        for id in [in_party, in_camp] {
            world.join_camp_area(id);
        }
        let camp_npc = world.insert(Object::new(object_type::CREATURE, "camp_bodahn"));
        world.object_mut(camp_npc).expect("npc").area = Some(camp);

        world.leave_area();
        assert!(world.contains(in_party) && world.contains(in_camp));
        assert_eq!(world.object(in_party).and_then(|o| o.area), None);
        assert_eq!(world.object(in_camp).and_then(|o| o.area), None);
        assert!(
            !world.contains(camp_npc),
            "the camp's own creature is removed"
        );
        assert!(world.party().contains(&in_party));
    }

    #[test]
    fn duplicate_line_tags_follow_the_live_participant_and_area() {
        let mut world = test_world();
        let area = world.insert(Object::new(object_type::AREA, "here"));
        let previous = world.insert(Object::new(object_type::AREA, "there"));
        world.current_area = Some(area);
        let mut speaker = Object::new(object_type::CREATURE, "villager");
        speaker.area = Some(area);
        let original = world.insert(speaker);
        let mut variant = Object::new(object_type::CREATURE, "villager");
        variant.area = Some(area);
        let copy = world.insert(variant);
        assert_eq!(world.line_speaker("villager", original), original);
        assert_eq!(world.line_speaker("villager", ObjectId::INVALID), copy);
        world.debug_set_object_active(copy, false);
        assert_eq!(world.line_speaker("villager", ObjectId::INVALID), original);
        world.debug_set_object_active(copy, true);
        world.object_mut(copy).unwrap().area = Some(previous);
        assert_eq!(world.line_speaker("villager", ObjectId::INVALID), original);
        world.object_mut(copy).unwrap().area = Some(area);
        world.set_cutscene_hidden(copy, true);
        assert_eq!(world.line_speaker("villager", copy), original);
    }

    #[test]
    fn a_line_is_spoken_by_the_companion_its_speaker_tag_names() {
        // party_camp.dlg's NPC lines carry the tag of the companion that says them (gen00fl_alistair). The camp passes the
        // party leader (the hero) as the conversation's NPC, so the line must be the companion's, not the hero's.
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let mut companion = Object::new(object_type::CREATURE, "gen00fl_alistair");
        companion.resref = "gen00fl_alistair".into();
        let companion = world.insert(companion);
        assert_eq!(world.line_speaker("gen00fl_alistair", hero), companion);
        assert_eq!(world.line_speaker("PLAYER", hero), hero);
        assert_eq!(world.line_speaker("", hero), hero);
        assert_eq!(
            world.line_speaker("gen00fl_wynne", hero),
            hero,
            "no creature has the tag: the conversation's NPC speaks"
        );
    }

    #[test]
    fn an_arrival_gathers_the_hero_beside_a_companion_who_leads() {
        // The Zevran trip (pass 629): Morrigan led the party out of the docks. The arrival put only the hero at the
        // `start` waypoint, and the followers gathered round Morrigan's old cell; the formation then took the hero
        // there too, 60 m from the waypoint. The leader is the one placed; the hero is gathered beside her.
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let companion = world.insert(Object::new(object_type::CREATURE, "gen00fl_morrigan"));
        world.join_party(companion);
        world.set_party(vec![hero, companion]);
        world.select_members(&[companion]);
        world.object_mut(hero).expect("the hero").position = [50.0, 50.0, 0.0];
        world.object_mut(companion).expect("the leader").position = [359.6, 402.6, 5.1];
        world.gather_followers();
        let lead = world.object(companion).expect("the leader").position;
        let at = world.object(hero).expect("the hero").position;
        assert_eq!(
            lead,
            [359.6, 402.6, 5.1],
            "the leader stays at the waypoint"
        );
        let d = ((at[0] - lead[0]).powi(2) + (at[1] - lead[1]).powi(2)).sqrt();
        assert!(
            (d - 1.8).abs() < 1e-3,
            "the hero stands beside the leader: {d} m"
        );
    }

    #[test]
    fn the_selected_member_leads_and_a_poultice_is_drunk_by_it() {
        // `play item` (and a click on a backpack item) uses the party leader as the user: the one selected
        // member, else the hero. A poultice is self-targeted, so the selected companion is the one that drinks.
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let companion = world.insert(Object::new(object_type::CREATURE, "companion"));
        world.join_party(companion);
        world.set_party(vec![hero, companion]);
        assert_eq!(
            world.party_leader(),
            Some(hero),
            "no selection: the hero leads"
        );
        world.select_members(&[companion]);
        assert_eq!(world.party_leader(), Some(companion));
        world.select_members(&[hero, companion]);
        assert_eq!(
            world.party_leader(),
            Some(hero),
            "two selected: the hero leads"
        );
    }

    #[test]
    fn a_player_selection_sends_on_select_to_the_member_newly_selected() {
        // Pass 749: `player_core` answers ON_SELECT (89) with the select bark; a re-selected member is not sent it again
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let companion = world.insert(Object::new(object_type::CREATURE, "companion"));
        world.join_party(companion);
        world.set_party(vec![hero, companion]);
        world.dispatched.clear();
        world.player_select(&[companion]);
        assert_eq!(world.dispatched, vec![(companion, EventType::ON_SELECT)]);
        world.dispatched.clear();
        world.player_select(&[companion]);
        assert!(world.dispatched.is_empty(), "{:?}", world.dispatched);
        world.player_select(&[hero, companion]);
        assert_eq!(world.dispatched, vec![(hero, EventType::ON_SELECT)]);
    }

    #[test]
    fn the_survival_skill_shows_creatures_the_party_does_not_see_on_the_minimap() {
        // Pass 749: without the skill an unperceived creature is hidden; Survival (level 1) shows it within the range
        use crate::rules::tables::SurvivalLevel;
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let beast = world.insert(Object::new(object_type::CREATURE, "beast"));
        world.object_mut(hero).expect("hero").position = [0.0, 0.0, 0.0];
        world.object_mut(beast).expect("beast").position = [30.0, 0.0, 0.0];
        world.rules.tables.survival = vec![SurvivalLevel {
            range: 60.0,
            detect_level: 0,
            hostility: false,
            stealth: false,
        }];
        assert_eq!(
            world.minimap_reveals(hero, beast),
            None,
            "no skill, not seen"
        );
        world.grant_ability(hero, 100_051);
        assert_eq!(world.survival_rank(hero), 1);
        assert!(
            world.minimap_reveals(hero, beast).is_some(),
            "the skill shows it"
        );
        let ally = world.create_fake_pc();
        world.join_party(ally);
        world.grant_ability(ally, 100_051);
        world
            .rules
            .set_base(ally, crate::rules::tables::LEVEL, 10.0);
        world
            .rules
            .set_base(beast, crate::rules::tables::LEVEL, 9.0);
        world.object_mut(beast).unwrap().position = [40.0, 0.0, 0.0];
        assert_eq!(world.minimap_reveals(hero, beast), Some(false));
        for _ in 0..50 {
            world.tick(0.05);
        }
        assert!(
            !world.perceives(hero, beast),
            "tracking does not extend sight"
        );
        world.game.set_int(beast, "CanBeTracked", 0);
        assert_eq!(world.minimap_reveals(hero, beast), None);
        world.game.set_int(beast, "CanBeTracked", 1);
        world
            .rules
            .set_base(beast, crate::rules::tables::LEVEL, 20.0);
        assert_eq!(world.minimap_reveals(hero, beast), None);
        world.set_creature_race(beast, 7);
        world.grant_ability(ally, 4050);
        assert_eq!(world.minimap_reveals(hero, beast), Some(false));
        world.object_mut(beast).expect("beast").position = [90.0, 0.0, 0.0];
        assert_eq!(world.minimap_reveals(hero, beast), None, "beyond the range");
    }

    #[test]
    fn an_engine_message_floats_the_text_of_its_ui_messages_row() {
        // Pass 749: row 4 "Miss!" floats over the object with the row's colour; a disabled or unknown row shows nothing
        use crate::rules::tables::UiMessage;
        let mut world = test_world();
        let hero = world.create_fake_pc();
        let row = |text: &str, disabled| UiMessage {
            text: text.to_string(),
            colour: 0xFF_0000,
            disabled,
            duration: 0.0,
        };
        world
            .rules
            .tables
            .ui_messages
            .insert(4, row("Miss!", false));
        world
            .rules
            .tables
            .ui_messages
            .insert(2, row("Deathblow!", true));
        for id in [4, 2, 99] {
            world.ui_message(hero, id);
        }
        let shown: Vec<_> = world
            .take_requests()
            .into_iter()
            .filter(|r| r.routine == "DisplayFloatyMessage")
            .map(|r| (r.args[1].clone(), r.args[3].clone()))
            .collect();
        assert_eq!(
            shown,
            [(
                nwscript::Variable::String("Miss!".to_string()),
                nwscript::Variable::Int(0xFF_0000)
            )]
        );
    }

    #[test]
    fn a_creature_type_in_effect_immunities_is_immune_to_the_effects_it_names() {
        // Pass 749: the Archdemon's row (appearance 82) holds stun (1027) at 2; an unlisted type and effect are not immune
        let mut world = test_world();
        let beast = world.insert(Object::new(object_type::CREATURE, "beast"));
        let other = world.insert(Object::new(object_type::CREATURE, "other"));
        world.creation.appearance.insert(beast, 82);
        world.creation.appearance.insert(other, 1);
        world.rules.tables.effect_immunities.insert(
            82,
            [(1027, 2), (1003, 0)]
                .into_iter()
                .filter(|e| e.1 > 0)
                .collect(),
        );
        assert!(world.effect_immune(beast, 1027));
        assert!(!world.effect_immune(beast, 1003));
        assert!(!world.effect_immune(other, 1027));
    }

    #[test]
    fn a_listed_follower_the_picker_dropped_is_out_of_the_party() {
        // The party picker drops a member by setting its FollowerState to 0; the list still names it
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let companion = world.insert(Object::new(object_type::CREATURE, "companion"));
        world.join_party(companion);
        world.set_party(vec![hero, companion]);
        assert_eq!(world.party(), vec![hero, companion]);
        world.game.set_int(companion, "FollowerState", 0);
        assert_eq!(world.party(), vec![hero]);
    }

    fn facts() -> FollowFacts {
        FollowFacts {
            distance: 10.0,
            margin: 4.0,
            member_command: MemberCommand::None,
            leader_death_blow: false,
            same_area: true,
            member_state_ok: true,
            member_down: false,
            member_in_combat: false,
            leader_in_combat: false,
            leader_perceives_member: true,
        }
    }

    #[test]
    fn an_idle_member_far_from_the_leader_follows() {
        assert!(should_follow(&facts()));
    }

    #[test]
    fn a_member_inside_its_margin_stays_put() {
        // 0x760980 returns false first when the distance is under radius + formation distance + slack
        let f = FollowFacts {
            distance: 3.9,
            ..facts()
        };
        assert!(!should_follow(&f));
        // even when the leader cannot see it
        let f = FollowFacts {
            distance: 3.9,
            leader_perceives_member: false,
            ..facts()
        };
        assert!(!should_follow(&f));
    }

    #[test]
    fn a_member_in_combat_does_not_follow() {
        let f = FollowFacts {
            member_in_combat: true,
            ..facts()
        };
        assert!(!should_follow(&f));
        // a leader in combat does not stop an idle member that is out of combat
        let f = FollowFacts {
            leader_in_combat: true,
            ..facts()
        };
        assert!(should_follow(&f));
    }

    #[test]
    fn a_busy_member_follows_only_when_the_leader_cannot_see_it() {
        let busy = FollowFacts {
            member_command: MemberCommand::Other,
            ..facts()
        };
        assert!(
            !should_follow(&busy),
            "a command other than a move or an animation holds it"
        );
        let unseen = FollowFacts {
            leader_perceives_member: false,
            ..busy.clone()
        };
        assert!(
            should_follow(&unseen),
            "the tail of 0x760980: neither in combat and not in the leader's set"
        );
        let unseen_in_combat = FollowFacts {
            leader_in_combat: true,
            ..unseen
        };
        assert!(!should_follow(&unseen_in_combat));
    }

    #[test]
    fn a_move_the_player_ordered_is_not_interrupted_but_an_animation_and_a_script_move_are() {
        let ordered = FollowFacts {
            member_command: MemberCommand::Moving { ordered: true },
            ..facts()
        };
        assert!(!should_follow(&ordered));
        let scripted = FollowFacts {
            member_command: MemberCommand::Moving { ordered: false },
            ..facts()
        };
        assert!(should_follow(&scripted));
        let animation = FollowFacts {
            member_command: MemberCommand::Animation,
            ..facts()
        };
        assert!(should_follow(&animation));
    }

    #[test]
    fn nobody_follows_a_leader_in_a_death_blow_or_across_areas_or_out_of_the_party_state() {
        let blow = FollowFacts {
            leader_death_blow: true,
            ..facts()
        };
        assert!(!should_follow(&blow));
        // another area: the in-area rules are skipped, only the unseen tail can still apply
        let elsewhere = FollowFacts {
            same_area: false,
            leader_perceives_member: true,
            ..facts()
        };
        assert!(!should_follow(&elsewhere));
        let camp = FollowFacts {
            member_state_ok: false,
            ..facts()
        };
        assert!(!should_follow(&camp));
    }

    /// A hero and two companions in a row, the hero facing +Y, in a world with no area.
    /// The Taig's scouts are created in the area by a script and join the party with the area set, while the hero a save
    /// restores has none. Stored areas differing made `same_area` false, so a scout 15 m from the hero stood still out
    /// of combat (the follow test's first branch needs the same area; the tail needs the leader not to perceive it).
    #[test]
    fn a_member_created_in_the_area_is_in_the_leaders_area() {
        let (mut world, hero, a, b) = party_of_three();
        let area = make_current_area(&mut world, "bdn200ar_ruined_taig", "bdn200ar_ruined_taig");
        let elsewhere = make_current_area(&mut world, "cam100ar_camp_plains", CAMP_SCRIPT);
        world.current_area = Some(area);
        assert_eq!(world.object(hero).unwrap().area, None);
        world.object_mut(a).unwrap().area = Some(area);
        world.object_mut(b).unwrap().area = Some(elsewhere);
        let same = |w: &mut World, id| w.follow_facts(hero, id, 0).unwrap().same_area;
        assert!(same(&mut world, a));
        assert!(!same(&mut world, b));
    }

    /// A standing member waits 2 m more than the plain margin; a member whose walk is under way does not (`0x760980`,
    /// the double `0xae7108`); the follow walk always runs (`0x760dc0`, bRun 1).
    #[test]
    fn a_standing_member_has_the_extra_margin_and_the_follow_walk_runs() {
        let (mut world, hero, a, _) = party_of_three();
        let standing = world.follow_facts(hero, a, 0).unwrap().margin;
        let walk = new_command(
            CommandType::MoveToLocation,
            Body::Walk {
                goals: vec![Goal::Point([50.0, 0.0, 0.0])],
                fast: true,
                straight: false,
            },
        );
        world.add_command(a, &walk, false, false, None);
        let moving = world.follow_facts(hero, a, 0).unwrap().margin;
        assert!((standing - moving - FOLLOW_STARTED_EXTRA).abs() < 1e-5);
        // A member 10 m away with no walk is sent running
        let (mut world, hero, a, _) = party_of_three();
        world.object_mut(a).unwrap().position = [0.0, 10.0, 0.0];
        world.ai.set_perceived_for_tests(hero, &[a]);
        world.tick_followers();
        let head = world.current_command(a).expect("a walk was queued");
        assert!(matches!(head.borrow().body, Body::Walk { fast: true, .. }));
    }

    fn party_of_three() -> (World, ObjectId, ObjectId, ObjectId) {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let a = world.create_fake_pc();
        let b = world.create_fake_pc();
        for id in [hero, a, b] {
            assert!(world.ensure_creature(id));
        }
        world.object_mut(hero).unwrap().position = [0.0, 0.0, 0.0];
        world.set_party(vec![hero, a, b]);
        for id in [a, b] {
            world.game.set_int(id, "FollowerState", FOLLOWER_ACTIVE);
        }
        (world, hero, a, b)
    }

    /// A click on a companion sends it its DIALOGUE event with the hero as creator (`Creature::click`). The companion
    /// is the recipient: its script, not the hero, answers it. Before this, the port sent nothing on a click on a
    /// companion, so the camp conversation never started (the user report, 2026-10-16).
    #[test]
    fn a_click_on_a_companion_sends_it_its_dialogue_event_with_the_hero_as_creator() {
        use crate::events::EventType;
        let (mut world, hero, a, b) = party_of_three();
        world.dispatched.clear();
        world.click_follower(hero, a);
        assert_eq!(world.dispatched, vec![(a, EventType::DIALOGUE)]);
        assert!(!world.dispatched.contains(&(b, EventType::DIALOGUE)));
    }

    #[test]
    fn a_members_slot_is_its_place_in_the_party_list_less_one() {
        let (world, hero, a, b) = party_of_three();
        assert_eq!(world.formation_slot_of(hero, a), Some(0));
        assert_eq!(world.formation_slot_of(hero, b), Some(1));
        // the hero is index 0: with a companion leading, the hero takes the slot the leader left (index 1 less 1)
        assert_eq!(world.formation_slot_of(a, hero), Some(0));
        assert_eq!(world.formation_slot_of(hero, ObjectId(999_999)), None);
    }

    #[test]
    fn the_formation_places_are_the_engines_table_turned_by_the_leaders_facing() {
        let (mut world, hero, _, _) = party_of_three();
        // the default orientation faces +Y: slot 2 is 2.5 m straight behind, slot 0 is 1.5 m to one side and 1 m behind
        let behind = world.formation_place(hero, 2).unwrap();
        assert!(
            behind[0].abs() < 1e-4 && (behind[1] + 2.5).abs() < 1e-4,
            "{behind:?}"
        );
        let first = world.formation_place(hero, 0).unwrap();
        assert!(
            (first[0] + 1.5).abs() < 1e-4 && (first[1] + 1.0).abs() < 1e-4,
            "{first:?}"
        );
        let second = world.formation_place(hero, 1).unwrap();
        assert!(
            (second[0] + first[0]).abs() < 1e-4,
            "slots 0 and 1 are mirrored"
        );
        // slots past the table repeat the last place
        assert_eq!(
            world.formation_place(hero, 40),
            world.formation_place(hero, 10)
        );

        // The original Dalish F5 records Merrill walking to this first slot.
        let warden = world.object_mut(hero).unwrap();
        warden.position = [-19.70377, 28.548328, 0.10482979];
        warden.orientation = [0.0, 0.0, -0.6888543, 0.7248998];
        let first = world.formation_place(hero, 0).unwrap();
        assert!((first[0] + 20.77891).abs() < 1e-4, "{first:?}");
        assert!((first[1] - 29.99542).abs() < 1e-4, "{first:?}");
    }

    fn walks_and_jumps(world: &World, id: ObjectId) -> (usize, usize) {
        let queue = world.command_queue(id);
        let walks = queue
            .iter()
            .filter(|c| matches!(c.borrow().body, Body::Walk { .. }))
            .count();
        let jumps = queue
            .iter()
            .filter(|c| matches!(c.borrow().body, Body::Jump { .. }))
            .count();
        (walks, jumps)
    }

    #[test]
    fn a_far_member_the_leader_sees_walks_to_its_place_and_one_it_does_not_see_is_put_there() {
        let (mut world, hero, a, b) = party_of_three();
        world.object_mut(a).unwrap().position = [0.0, -20.0, 0.0];
        world.object_mut(b).unwrap().position = [0.0, -30.0, 0.0];
        world.ai.set_perceived_for_tests(hero, &[a]);
        world.tick_followers();
        assert_eq!(walks_and_jumps(&world, a), (1, 0), "seen: a walk");
        assert_eq!(
            walks_and_jumps(&world, b),
            (0, 1),
            "not seen: a jump to the place"
        );
    }

    /// When a companion leads (the selected member), the hero is a member too: he has no stored `FollowerState`, which
    /// the scripts read as 1 for a party member (`follower_state`), so he follows the leader like any other follower.
    /// Before, the state check failed for him and the leader's sight of him (`leader_perceives_member`) kept him standing.
    #[test]
    fn the_hero_follows_a_companion_leader() {
        let (mut world, hero, a, b) = party_of_three();
        world.select_members(&[a]);
        world.object_mut(a).unwrap().position = [0.0, -20.0, 0.0];
        world.object_mut(b).unwrap().position = [0.0, -22.0, 0.0];
        assert_eq!(world.party_leader(), Some(a));
        assert_eq!(world.game.int_set(hero, "FollowerState"), None);
        assert_eq!(
            world.follower_state(hero),
            1,
            "a party member with no stored state reads 1"
        );
        world.ai.set_perceived_for_tests(a, &[hero]);
        world.tick_followers();
        assert_eq!(
            walks_and_jumps(&world, hero),
            (1, 0),
            "the hero walks to his place behind the leader"
        );
    }

    /// The Human noble's mother and Mabari (pass 734, GUESSED): a creature outside the party that a script told to follow the
    /// leader walks to a formation place after the party's, though the party is the hero alone.
    #[test]
    fn a_non_party_follower_walks_to_a_place_behind_the_hero() {
        let mut world = test_world();
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let mother = world.create_fake_pc();
        for id in [hero, mother] {
            assert!(world.ensure_creature(id));
            world.object_mut(id).unwrap().area = Some(area);
            world.object_mut(id).unwrap().active = true;
        }
        world.object_mut(hero).unwrap().position = [0.0, 0.0, 0.0];
        world.object_mut(mother).unwrap().position = [0.0, -20.0, 0.0];
        world.set_party(vec![hero]);
        world.tick_followers();
        assert_eq!(
            walks_and_jumps(&world, mother),
            (0, 0),
            "not told to follow"
        );
        world.game.set_int(mother, "NonPartyFollower", 1);
        world.ai.set_perceived_for_tests(hero, &[mother]);
        world.tick_followers();
        assert_eq!(walks_and_jumps(&world, mother), (1, 0), "told: she walks");
    }

    #[test]
    fn a_member_in_combat_is_left_to_the_scripts() {
        let (mut world, hero, a, _) = party_of_three();
        world.object_mut(a).unwrap().position = [0.0, -20.0, 0.0];
        world.ai.set_perceived_for_tests(hero, &[a]);
        world.rules.creatures.get_mut(&a).unwrap().combat_state = 1;
        world.tick_followers();
        assert_eq!(walks_and_jumps(&world, a), (0, 0));
    }

    #[test]
    fn the_first_follow_update_waits_for_the_native_interval() {
        let (mut world, hero, a, _) = party_of_three();
        world.object_mut(a).unwrap().position = [0.0, -20.0, 0.0];
        world.ai.set_perceived_for_tests(hero, &[a]);
        world.tick(0.0);
        assert_eq!(walks_and_jumps(&world, a), (0, 0));
        world.tick(0.5);
        assert_eq!(walks_and_jumps(&world, a), (0, 0));
        world.tick(0.001);
        assert_eq!(walks_and_jumps(&world, a), (1, 0));
    }

    #[test]
    fn nobody_follows_while_the_game_is_in_a_mode_other_than_explore_and_combat() {
        let (mut world, hero, a, _) = party_of_three();
        world.object_mut(a).unwrap().position = [0.0, -20.0, 0.0];
        world.ai.set_perceived_for_tests(hero, &[a]);
        world.script.state.game_mode = 5;
        world.tick_followers();
        assert_eq!(walks_and_jumps(&world, a), (0, 0));
    }

    /// `0x760dc0`, the branch where the member's head command is a walk (`0x73c600` is 20): the command is not replaced,
    /// its goal parameters are rewritten to the new place (0x761042 to 0x761097). So a walking follower stays ONE walk
    /// and heads for the place the leader's move has made, and the route it had is dropped. (The port first read the
    /// branch as "leave it alone" and kept the first goal, the pass 280 gap.)
    #[test]
    fn a_walking_follower_is_retargeted_to_its_new_place_not_asked_again() {
        let (mut world, hero, a, _) = party_of_three();
        world.object_mut(a).unwrap().position = [0.0, -20.0, 0.0];
        world.ai.set_perceived_for_tests(hero, &[a]);
        world.tick_followers();
        let walk = world.current_command(a).expect("a walk");
        let goal_of = |h: &crate::actions::Handle| match &h.borrow().body {
            Body::Walk { goals, .. } => goals.clone(),
            other => panic!("not a walk: {other:?}"),
        };
        let first = goal_of(&walk);
        world.object_mut(hero).unwrap().position = [0.0, 8.0, 0.0];
        world.tick_followers();
        assert_eq!(walks_and_jumps(&world, a), (1, 0), "one walk, not two");
        let now = world.current_command(a).expect("the walk");
        assert!(std::rc::Rc::ptr_eq(&walk, &now), "the same command");
        let place = world.formation_place(hero, 0).unwrap();
        assert_ne!(first, goal_of(&now), "the goal moved");
        assert_eq!(goal_of(&now), vec![Goal::Point(place)]);
    }

    #[test]
    fn a_member_near_its_place_does_not_move() {
        let (mut world, hero, a, _) = party_of_three();
        // 4.5 m behind the leader: beyond the margin (radius 0.35 + the slot's 1.8 + 2 = 4.15 m) yet a metre from its place
        // is not the case here, so put it ON its place with the leader 10 m away
        world.object_mut(hero).unwrap().position = [0.0, 10.0, 0.0];
        let place = world.formation_place(hero, 0).unwrap();
        world.object_mut(a).unwrap().position = place;
        world.ai.set_perceived_for_tests(hero, &[a]);
        world.tick_followers();
        assert_eq!(walks_and_jumps(&world, a), (0, 0));
    }

    /// Pass 798 (GUESSED rule): a follower whose ring slot is off the walkable cells, or on someone placed before it, takes
    /// the nearest free walkable point out to 20 m instead.
    #[test]
    fn an_arrival_moves_a_follower_off_an_unwalkable_slot_and_off_another_member() {
        use crate::physics::{Collision, NavGrid, NavMesh};
        let mut world = test_world();
        // A 40 m square of open ground whose left 18 m is blocked (cell value 10): the leader stands at x 18.6, so the first ring slots fall in it.
        let (columns, rows) = (40, 40);
        let mut cells = vec![1u8; columns * rows];
        for r in 0..rows {
            for c in 0..18 {
                cells[r * columns + c] = 10;
            }
        }
        let grid = NavGrid::from_cells(columns, rows, 1.0, [0.0; 3], cells);
        world.set_navmesh(NavMesh::from_parts(grid, Collision::default()));
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let (a, b) = (
            world.insert(Object::new(object_type::CREATURE, "a")),
            world.insert(Object::new(object_type::CREATURE, "b")),
        );
        for id in [a, b] {
            world.join_party(id);
        }
        world.set_party(vec![hero, a, b]);
        world.select_members(&[hero]);
        world.object_mut(hero).expect("hero").position = [18.6, 20.5, 0.0];
        assert_eq!(
            world.point_is_walkable([18.6 + 2.4f32.cos() * 1.8, 20.5 + 2.4f32.sin() * 1.8, 0.0]),
            Some(false),
            "the first slot is in the blocked ground"
        );
        world.gather_followers();
        let mut spots = vec![world.object(hero).expect("hero").position];
        for id in [a, b] {
            let p = world.object(id).expect("member").position;
            assert_eq!(world.point_is_walkable(p), Some(true), "{id:?} at {p:?}");
            for q in &spots {
                let d = ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2)).sqrt();
                assert!(d >= 1.2, "{id:?} stands {d} m from another member");
            }
            spots.push(p);
        }
    }
}

/// Pass 676: the exe's party order is by the creature's `CharType` byte (+0x7d4), and its reader (`0x6c06f0`) reads
/// `CharType` and `WeaponsDrawn` from a creature's data by name. Where the install's data carries them.
#[cfg(test)]
mod chartype_tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use aurora::dao::index_dao_with_names;
    use aurora::filetype;
    use aurora::gff3::Gff3;

    /// Which creature blueprints (UTC) and area creature instances (ARE `CreatureList`) name a `CharType` or a
    /// `WeaponsDrawn` field, and with which values. Printed: the counts per field, per kind and per value, and the
    /// blueprints that carry a `CharType`. The asserts are that both fields are found at all (an earlier pass had read
    /// the UTC dumps of three companions and found neither). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_creature_data_carrying_chartype_and_weaponsdrawn() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let (utc, are) = (
            filetype::from_extension("utc").expect("utc"),
            filetype::from_extension("are").expect("are"),
        );
        let (mut blueprints, mut instances) = (0, 0);
        let mut counts: BTreeMap<(String, &str, i64), usize> = BTreeMap::new();
        let mut chartype_blueprints = Vec::new();
        for (name, ty) in &names {
            if *ty != utc && *ty != are {
                continue;
            }
            let Ok(data) = rm.get(name, *ty) else {
                continue;
            };
            let Ok(gff) = Gff3::parse(&data) else {
                continue;
            };
            let top = gff.top();
            let mut check = |s: &aurora::gff3::Struct<'_>, kind: &str| {
                for label in ["CharType", "WeaponsDrawn"] {
                    if s.has_field(label) {
                        let value = crate::script::funcs_query::field_int(s, label).unwrap_or(-1);
                        *counts
                            .entry((
                                label.to_string(),
                                if kind == "utc" { "utc" } else { "are" },
                                i64::from(value),
                            ))
                            .or_default() += 1;
                        if kind == "utc" && label == "CharType" {
                            chartype_blueprints.push(format!("{name}={value}"));
                        }
                    }
                }
            };
            if *ty == utc {
                blueprints += 1;
                check(&top, "utc");
            } else if let Ok(list) = top.list("CreatureList") {
                for item in list.iter() {
                    instances += 1;
                    check(&item, "are");
                }
            }
        }
        eprintln!("CHARTYPE scanned {blueprints} creature blueprints and {instances} area creature instances");
        for ((label, kind, value), n) in &counts {
            eprintln!("CHARTYPE {label} in {kind} = {value}: {n}");
        }
        eprintln!("CHARTYPE blueprints with a CharType: {chartype_blueprints:?}");
        assert!(blueprints > 1000 && instances > 1000);
        assert!(!counts.is_empty());
    }
}
