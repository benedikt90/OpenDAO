//! The party picker's data (`partypicker.gfx`, the `ShowPartyPickerGUI` routine): the candidates it lists,
//! the members the player selects, and what submitting the selection does to the party.
//!
//! The movie's protocol, verified in its bytecode (`gfx-as partypicker`): `Party.PartyPickerGUIStatus` (the
//! `PP_GUI_STATUS_*` values: 0 no use, 1 read only, 2 use; only use takes clicks), `PartyPicker.LockedPartyMembers.<i>`
//! (the object ids the player cannot take out: the movie compares them with a portrait's `.ID`), and a portrait per
//! candidate `PartyPicker.SelectedPartyMember.<i>` with `.ID` and `.Portrait`. A click sends
//! `GameModeController.UnselectPartyMember <i>` (the portrait's index, 0 based: `SetCreatureToken(0..3)`),
//! Remove All sends `GameModeController.ClearPartyPicker`, Accept sends `GameModeController.SubmitPartyChanges`.
//!
//! What the movie shows (pass 404, from `FUN_0076c170` of DAOrigins.exe, 0x76c170, and the movie's bytecode):
//! `PartyPicker.SelectedPartyMember.<i>` is the i-th SELECTED member, not the i-th candidate. The exe rebuilds the
//! token array from the picker's entries (`0x34` bytes each: creature id, model, state, ..., slot at +0x24): each entry
//! whose state is 1 or 7 (or whose flag at +0x10 is set) takes the next slot while the count is below 4, and the token
//! array holds the creature ids by slot. The four portraits are therefore the party being made. A click on a portrait
//! sends `UnselectPartyMember <slot>` (take that member out); members are put in by a click on their 3D model in the
//! picker's scene (`GameModePartyPicker`, `SelectPartyMemberUnderCursorMessage`), which the movie does not show. The
//! scene lists the creatures of `party_picker.gda` (tag, blend tree `pp_<name>.anb`, add and remove animations), so
//! the candidates are the whole roster, not four slots.
//!
//! `PartyPicker.SelectedPartyMember.<i>.PortraitProperties.PortraitTint` is the `PortraitTint` column of
//! `portraits.gda` for the creature's tag (Alistair 17, Morrigan 16, ..., default 1): a frame number of the portrait's
//! background clip, 1 to 20, read when the portrait's picture loads. It does not tell selected from unselected.
//!
//! Port: the candidates are the hero, the party's followers, the companions in camp, the hired companions the party does
//! not count yet, then the pool. The slots are the selected members in the order they were selected (the hero first). A
//! click on a candidate's creature in the 3D view puts it in ([`Picker::select`], at most [`MAX_PARTY`]). Locked
//! members are the hero, state-7 companions and members marked by `SetFollowerLocked`.

use flash::avm::HostValue;
use nwscript::ObjectId;

use crate::events::EventType;
use crate::party::{
    active_follower_state, companion_camp_flags, FOLLOWER_IN_CAMP, FOLLOWER_LOCKED_ACTIVE,
    MAX_PARTY, PARTY_PLOT,
};
use crate::script::funcs_object::set_active;
use crate::world::{object_type, World};

/// `PP_GUI_STATUS_NO_USE`: the picker is shown and takes no clicks.
pub const STATUS_NO_USE: i32 = 0;
/// `PP_GUI_STATUS_READ_ONLY`: the picker is shown and takes no clicks.
pub const STATUS_READ_ONLY: i32 = 1;
/// `PP_GUI_STATUS_USE`: the picker takes clicks and Accept submits the selection.
pub const STATUS_USE: i32 = 2;
/// The portraits (slots) the movie has: `SetCreatureToken(0..3)`.
pub const PORTRAIT_SLOTS: usize = 4;
/// The locked-member tokens the picker is fed.
pub const MAX_LOCKED: usize = 16;

/// The picker for one showing: the candidates, what is selected, what is locked. It is made when the picker
/// opens and submitted (or dropped) when it closes.
#[derive(Debug, Clone, PartialEq)]
pub struct Picker {
    /// The `Party.PartyPickerGUIStatus` value the picker shows with.
    pub status: i32,
    /// The candidates in the order the picker lists them: the hero, the party's followers, the companions in camp,
    /// the hired companions the party does not count yet, then the pool.
    pub candidates: Vec<ObjectId>,
    /// The members selected for the party, in candidate order (the hero first).
    pub selected: Vec<ObjectId>,
    /// The members that stay in the party whatever the player does.
    pub locked: Vec<ObjectId>,
}

/// At 0x76c4ea either state 7 or the separate lock flag adds the member to the locked tokens.
fn is_locked(world: &World, id: ObjectId) -> bool {
    Some(id) == world.hero()
        || world.follower_state(id) == FOLLOWER_LOCKED_ACTIVE
        || world.game.int(id, "FollowerLocked") != 0
}

/// The hired companions (creatures in the active state or the locked-active one, the hero not), in the order they
/// were made. Unlike `party()` this is not capped at [`MAX_PARTY`] members, so a companion the party does not count is
/// still a candidate.
fn hired_followers(world: &World) -> Vec<ObjectId> {
    let hero = world.hero();
    let mut found: Vec<(u64, ObjectId)> = world
        .game
        .follower_states
        .iter()
        .filter_map(|&id| {
            let o = world.object(id)?;
            let state = world.game.int(id, "FollowerState");
            (Some(id) != hero
                && o.object_type & object_type::CREATURE != 0
                && active_follower_state(state))
            .then_some((o.creation_seq(), id))
        })
        .collect();
    found.sort_unstable_by_key(|&(seq, _)| seq);
    found.into_iter().map(|(_, id)| id).collect()
}

/// A pool companion a plot sent away (the crisis leave: `camp_crisis_wynne` clears `GEN_WYNNE_RECRUITED` and sets her
/// inactive, calling no `SetFollowerState`): inactive, not left in camp, neither IN_CAMP nor IN_PARTY set on
/// gen00pt_party. The picker does not list her. Pass 734, GUESSED: the original's picker builder (0x76c170) was
/// read to skip never-placed and sent-away members only, and whether it lists a crisis leaver is not known.
fn left_for_good(world: &World, id: ObjectId) -> bool {
    let Some((in_camp, in_party)) = companion_camp_flags(&tag_of(world, id)) else {
        return false;
    };
    let plots = &world.script.plots;
    let (Some(camp), Some(party)) = (
        plots.cached_flag(PARTY_PLOT, in_camp),
        plots.cached_flag(PARTY_PLOT, in_party),
    ) else {
        return false;
    };
    world.game.int(id, "FollowerState") != FOLLOWER_IN_CAMP
        && world.object(id).is_some_and(|o| !o.active)
        && !camp
        && !party
}

impl Picker {
    /// The picker for the party as it is now, with the pool after it. The companions the party left in camp are
    /// the last active party: they are selected too, so that submitting the picker takes them back. A hired
    /// companion beyond the four portrait slots remains available as a candidate.
    pub fn new(world: &World, status: i32) -> Picker {
        let hero = world.hero();
        let mut candidates: Vec<ObjectId> = hero.into_iter().collect();
        let party = companions_of_party(world);
        let camp = world.in_camp_followers();
        let hired = hired_followers(world);
        for id in party
            .iter()
            .copied()
            .chain(camp.iter().copied())
            .chain(hired)
            .chain(
                world
                    .pool_members()
                    .into_iter()
                    .filter(|&id| !left_for_good(world, id)),
            )
        {
            if !candidates.contains(&id) && !world.is_summon(id) {
                candidates.push(id);
            }
        }
        let selected: Vec<ObjectId> = candidates
            .iter()
            .copied()
            .filter(|id| {
                is_locked(world, *id)
                    || party.contains(id)
                    || camp.contains(id)
                    || active_follower_state(world.game.int(*id, "FollowerState"))
            })
            .take(MAX_PARTY)
            .collect();
        let locked: Vec<ObjectId> = candidates
            .iter()
            .copied()
            .filter(|&id| is_locked(world, id))
            .collect();
        Picker {
            status,
            candidates,
            selected,
            locked,
        }
    }

    /// Whether the player can change the selection.
    pub fn in_use(&self) -> bool {
        self.status == STATUS_USE
    }

    /// The members the movie's portraits show, slot by slot: the selected members in the order they were selected, at
    /// most [`PORTRAIT_SLOTS`] (`FUN_0076c170`: an entry takes a slot while the count is below 4).
    pub fn slots(&self) -> &[ObjectId] {
        &self.selected[..self.selected.len().min(PORTRAIT_SLOTS)]
    }

    /// A click on portrait `slot` (`UnselectPartyMember <slot>`): the member in that slot leaves the selection. A
    /// locked member, an empty slot, or any click when the picker is not in use does nothing. Returns whether the
    /// selection changed.
    pub fn unselect_slot(&mut self, slot: usize) -> bool {
        let Some(&id) = self.slots().get(slot) else {
            return false;
        };
        if !self.in_use() || self.locked.contains(&id) {
            return false;
        }
        self.selected.retain(|&m| m != id);
        true
    }

    /// A click on the candidate `id` in the picker's scene (`SelectPartyMemberUnderCursor`): the member joins the
    /// selection while the party has room. Nothing for a member already selected, for a creature that is not a
    /// candidate, for a full party, or when the picker is not in use. Returns whether the selection changed.
    /// A click on an EMPTY portrait: the next candidate the selection does not hold (in the picker's order: the hero,
    /// the followers, the companions in camp, the pool) takes the slot. The port's way to pick a pool member where the
    /// scene's 3D models cannot be clicked (the world map, a party-change trigger: the pool is in the camp scene
    /// only); the original has no such click, so GUESSED. Returns the member put in.
    pub fn fill_empty_slot(&mut self, slot: usize) -> Option<ObjectId> {
        if slot < self.selected.len() {
            return None;
        }
        let next = self
            .candidates
            .iter()
            .copied()
            .find(|c| !self.selected.contains(c))?;
        self.select(next).then_some(next)
    }

    pub fn select(&mut self, id: ObjectId) -> bool {
        if !self.in_use()
            || !self.candidates.contains(&id)
            || self.selected.contains(&id)
            || self.selected.len() >= MAX_PARTY
        {
            return false;
        }
        self.selected.push(id);
        true
    }

    /// The index of candidate `id` in [`Picker::candidates`].
    pub fn index_of(&self, id: ObjectId) -> Option<usize> {
        self.candidates.iter().position(|&c| c == id)
    }

    /// Remove All (`ClearPartyPicker`): every member not locked is unselected. Returns whether anything changed.
    pub fn clear(&mut self) -> bool {
        if !self.in_use() {
            return false;
        }
        let before = self.selected.len();
        let locked = self.locked.clone();
        self.selected.retain(|id| locked.contains(id));
        self.selected.len() != before
    }

    /// The members the selection adds to the party and the members it drops from it, in candidate order.
    /// The hero is never added or dropped.
    pub fn changes(&self, world: &World) -> (Vec<ObjectId>, Vec<ObjectId>) {
        let hero = world.hero();
        let party = companions_of_party(world);
        let added = self
            .selected
            .iter()
            .copied()
            .filter(|id| Some(*id) != hero && !party.contains(id))
            .collect();
        let dropped = party
            .iter()
            .copied()
            .filter(|id| Some(*id) != hero && !self.selected.contains(id))
            .collect();
        (added, dropped)
    }
}

/// One row of `partypicker.gda` (M2DA 113) or `gxapartypicker.gda` (M2DA 158): what the picker's scene does with a
/// candidate's creature (pass 796). The columns are `Tag`, `BlendTree` (`pp_<name>.anb`), `AddAnimation` and
/// `RemoveAnimation` (rows of `anim_base`: 673 "Party Enter" -> 674 loop, 675 "Party Exit" -> 676 loop), `AddSound` and
/// `RemoveSound` (the `ss_types` ids 47 YES and 54 CUSS), `Stature` and `VFX` (a `visualeffects` row: 3042 Morrigan, 3043
/// Wynne and Velanna). GUESSED: that the add pair plays when the candidate is put in the selection and the remove pair when
/// it is taken out (the columns' names; the exe's reader of the M2DA was not traced); the VFX with the add pair.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PickerRow {
    pub blend_tree: String,
    pub add_animation: i32,
    pub remove_animation: i32,
    pub add_sound: i32,
    pub remove_sound: i32,
    pub vfx: i32,
}

/// The picker row of the creature tagged `tag`: the Origins sheet's row, else Awakening's, else the sheet's `Default` row
/// (animations 800 "Arms Crossed Enter" and 801 "Arms Crossed Exit"). None when the install has no sheet.
pub fn picker_row(world: &mut World, tag: &str) -> Option<PickerRow> {
    let rm = world.resources.clone();
    let mut default = None;
    for sheet in ["partypicker", "gxapartypicker"] {
        let Some(table) = world.script.twodas.merged(&rm, sheet) else {
            continue;
        };
        let read = |row: aurora::gda::Row<'_>| PickerRow {
            blend_tree: if row.is_empty("BlendTree") || row.string("BlendTree") == "****" {
                String::new()
            } else {
                row.string("BlendTree").to_owned()
            },
            add_animation: row.int("AddAnimation"),
            remove_animation: row.int("RemoveAnimation"),
            add_sound: row.int("AddSound"),
            remove_sound: row.int("RemoveSound"),
            vfx: row.int("VFX"),
        };
        if let Some(row) = table.find_row("Tag", tag) {
            return Some(read(row));
        }
        if default.is_none() {
            default = table.find_row("Label", "Default").map(read);
        }
    }
    default
}

/// The members who joined and who left between two selections of the picker, as `(joined, left)`.
pub fn selection_diff(before: &[ObjectId], after: &[ObjectId]) -> (Vec<ObjectId>, Vec<ObjectId>) {
    let joined = after.iter().filter(|id| !before.contains(id)).copied();
    let left = before.iter().filter(|id| !after.contains(id)).copied();
    (joined.collect(), left.collect())
}

/// What submitting a selection did: the members that joined and the members that left.
#[derive(Debug, Default, PartialEq)]
pub struct Submitted {
    pub added: Vec<ObjectId>,
    pub dropped: Vec<ObjectId>,
}

/// Submit the picker's selection. The party becomes the selected members (the hero first). A member that joins
/// is joined as `AddToParty` does and placed beside the hero if it is not in the area. A member that leaves keeps
/// its place in the pool and its `FollowerState` becomes 0. Then the party events fire: PARTYMEMBER_ADDED on each
/// joined member and PARTYMEMBER_DROPPED on each dropped one (the creator is the hero), and PARTYPICKER_CLOSED on
/// the module. Returns what changed. A picker that is not in use changes nothing.
pub fn submit(world: &mut World, picker: &Picker) -> Submitted {
    if !picker.in_use() {
        return Submitted::default();
    }
    let (added, dropped) = picker.changes(world);
    let hero = world.hero();
    let mut members: Vec<ObjectId> = hero.into_iter().collect();
    members.extend(
        picker
            .selected
            .iter()
            .copied()
            .filter(|id| Some(*id) != hero),
    );
    // A summon is in the party beside the companions and is not the picker's to take out: it stays
    members.extend(world.party().into_iter().filter(|&id| world.is_summon(id)));
    for (index, &id) in added.iter().enumerate() {
        world.join_party(id);
        world.place_beside_hero(id, index);
        // A companion that joins from camp takes its IN_PARTY flag and loses IN_CAMP on gen00pt_party. The exe's hire branch
        // (gen00pt_party's SetFollowerRecruited) sets IN_PARTY with notify 0, and the picker's join runs no plot branch, so
        // the flags are written here (the plot's case 15 would clear IN_CAMP, which this does too). Pass 605 (not traced to
        // the picker's own exe code: the pair is read from the script).
        if let Some((in_camp, in_party)) = companion_camp_flags(&tag_of(world, id)) {
            world.set_party_plot_flag_quiet(PARTY_PLOT, in_party, true);
            world.set_party_plot_flag_quiet(PARTY_PLOT, in_camp, false);
        }
        // A companion the plot sent out (gen00pt_party's camp send, SetObjectActive 0) is still inactive. Its IN_PARTY branch
        // activates a joiner (Wynne's join does, SetObjectActive 1), but the picker's join does not run that branch. Left
        // inactive, the companion is in the party and never runs its AI: GetObjectActive is the first test of its tactics
        // and of the default attack (DAO_TRACE=rules_core: Morrigan and Alistair idle in combat, queue 0).
        set_active(world, id, true);
    }
    for &id in &dropped {
        world.game.set_int(id, "FollowerState", 0);
        // A companion the picker leaves behind is in camp: IN_CAMP set, IN_PARTY cleared on gen00pt_party, the exclusive pair
        // the plot's cases 14 and 15 keep. Without it a later camp or plot test still read the dropped one as in the party
        // (passes 697, 715). Pass 734: GUESSED that the picker's own exe code writes the pair (the plot's script does).
        if let Some((in_camp, in_party)) = companion_camp_flags(&tag_of(world, id)) {
            world.set_party_plot_flag_quiet(PARTY_PLOT, in_party, false);
            world.set_party_plot_flag_quiet(PARTY_PLOT, in_camp, true);
        }
    }
    world.set_party(members);
    let creator = hero.unwrap_or(ObjectId::INVALID);
    for &id in &added {
        world.fire(id, EventType::PARTY_MEMBER_ADDED, creator);
    }
    for &id in &dropped {
        world.fire(id, EventType::PARTY_MEMBER_DROPPED, creator);
    }
    closed(world);
    Submitted { added, dropped }
}

/// The picker closed: PARTYPICKER_CLOSED fires on the module (after an Accept, or when the screen is closed
/// another way, which drops the selection). The module's script opens the world map from a camp.
pub fn closed(world: &mut World) {
    if let Some(module) = world.module() {
        world.fire(module, EventType::PARTY_PICKER_CLOSED, ObjectId::INVALID);
    }
}

/// The tag of creature `id` ("" when it is not in the world).
fn tag_of(world: &World, id: ObjectId) -> String {
    world.object(id).map(|o| o.tag.clone()).unwrap_or_default()
}

/// The portrait background frame the movie shows behind creature `id` (`PortraitProperties.PortraitTint`): the
/// `PortraitTint` of the creature's `portraits.gda` row.
pub fn portrait_tint(world: &World, id: ObjectId) -> f64 {
    f64::from(world.rules.tables().portrait_tint(&tag_of(world, id)))
}

/// The party's companions, the summons left out: a summon is in the party beside the companions and does not count
/// toward [`MAX_PARTY`] (see `World::active_followers`), so the picker's four places are the companions' (pass 433: a
/// summon took the last place of the camp exit's default selection, and the last companion was left in camp).
fn companions_of_party(world: &World) -> Vec<ObjectId> {
    world
        .party()
        .into_iter()
        .filter(|&id| !world.is_summon(id))
        .collect()
}

/// The attribute values of the picker for `picker`, as `(name, value)` pairs; a `None` removes the attribute (the
/// portraits past the selected members and the locked members). A portrait shows the selected member of its slot
/// (see the module note), with that member's own portrait background frame.
pub fn values(picker: &Picker, world: &World) -> Vec<(String, Option<HostValue>)> {
    let number = |v: f64| Some(HostValue::Number(v));
    let text = |s: &str| Some(HostValue::String(s.into()));
    let mut values = vec![
        (
            "Party.PartyPickerGUIStatus".to_string(),
            number(f64::from(picker.status)),
        ),
        ("PartyPicker.MouseOverName".to_string(), text("")),
        ("PartyPicker.MouseOverDescription".to_string(), text("")),
    ];
    for i in 0..PORTRAIT_SLOTS {
        let base = format!("PartyPicker.SelectedPartyMember.{i}");
        let Some(&id) = picker.slots().get(i) else {
            for field in ["", ".ID", ".Name", ".PortraitProperties.PortraitTint"] {
                values.push((format!("{base}{field}"), None));
            }
            continue;
        };
        let name = world
            .object(id)
            .map(|o| o.display_name().to_string())
            .unwrap_or_default();
        values.push((base.clone(), number(f64::from(id.0))));
        values.push((format!("{base}.ID"), number(f64::from(id.0))));
        values.push((format!("{base}.Name"), text(&name)));
        values.push((
            format!("{base}.PortraitProperties.PortraitTint"),
            number(portrait_tint(world, id)),
        ));
    }
    for j in 0..MAX_LOCKED {
        let name = format!("PartyPicker.LockedPartyMembers.{j}");
        values.push((
            name,
            picker.locked.get(j).and_then(|id| number(f64::from(id.0))),
        ));
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pass 796: the picker's rows give a candidate's join and leave animations, sounds and effect, and a tag no sheet
    /// names takes the `Default` row.
    #[test]
    fn a_candidate_has_a_picker_row_and_the_default_row_is_the_fallback() {
        let mut w = crate::world::test_world();
        let sheet = |text: &str| aurora::gda::Table::parse(text.as_bytes()).expect("a 2DA");
        w.script.twodas.preset(
            "partypicker",
            sheet(
                "2DA V2.0\n\n ID Label Tag BlendTree AddAnimation RemoveAnimation AddSound RemoveSound Stature VFX\n\
                 0 0 Morrigan gen00fl_morrigan pp_morrigan.anb 673 675 47 54 1 3042\n\
                 1 1 Default **** **** 800 801 47 54 1 0\n",
            ),
        );
        let morrigan = picker_row(&mut w, "gen00fl_morrigan").expect("a row");
        assert_eq!(
            (
                morrigan.add_animation,
                morrigan.remove_animation,
                morrigan.vfx
            ),
            (673, 675, 3042)
        );
        assert_eq!(morrigan.blend_tree, "pp_morrigan.anb");
        let other = picker_row(&mut w, "nobody").expect("the default row");
        assert_eq!((other.add_animation, other.remove_animation), (800, 801));
        assert!(other.blend_tree.is_empty());
        let (joined, left) =
            selection_diff(&[ObjectId(1), ObjectId(2)], &[ObjectId(2), ObjectId(3)]);
        assert_eq!((joined, left), (vec![ObjectId(3)], vec![ObjectId(1)]));
    }

    /// A picker over candidates 1..=`count`, with the candidates at `selected` and `locked` (indexes) chosen.
    fn picker(status: i32, count: u32, selected: &[usize], locked: &[usize]) -> Picker {
        let ids: Vec<ObjectId> = (1..=count).map(ObjectId).collect();
        Picker {
            status,
            selected: selected.iter().map(|&i| ids[i]).collect(),
            locked: locked.iter().map(|&i| ids[i]).collect(),
            candidates: ids,
        }
    }

    /// A click on a candidate in the scene selects it (any of the whole roster, not only four), the party holds at most
    /// MAX_PARTY members, and a click on a portrait takes the member of that slot out (pass 404).
    #[test]
    fn the_scene_selects_any_candidate_and_a_portrait_takes_its_member_out() {
        // Six candidates: the hero (locked) and five companions, so the roster is longer than the four portraits
        let mut p = picker(STATUS_USE, 6, &[0], &[0]);
        assert!(
            p.select(ObjectId(5)),
            "a candidate past the fourth is selectable"
        );
        assert_eq!(p.slots(), &[ObjectId(1), ObjectId(5)]);
        assert!(!p.select(ObjectId(5)), "a member already in stays in");
        assert!(
            !p.select(ObjectId(99)),
            "a creature that is not a candidate"
        );
        assert!(p.select(ObjectId(2)));
        assert!(p.select(ObjectId(6)));
        assert_eq!(p.selected.len(), MAX_PARTY);
        assert!(!p.select(ObjectId(3)), "the party is full");
        // Slot 1 holds the second selected member (candidate 5): its portrait's click takes it out, and the next
        // members move up a slot
        assert!(p.unselect_slot(1));
        assert_eq!(p.slots(), &[ObjectId(1), ObjectId(2), ObjectId(6)]);
        assert!(p.select(ObjectId(3)), "unselecting freed a place");
        assert_eq!(p.index_of(ObjectId(3)), Some(2));
    }

    /// A click on an empty portrait puts the next candidate in, and stops when the roster or the party is full.
    #[test]
    fn an_empty_portrait_takes_the_next_candidate() {
        let mut p = picker(STATUS_USE, 3, &[0], &[0]);
        assert_eq!(p.fill_empty_slot(0), None, "slot 0 holds the hero");
        assert_eq!(p.fill_empty_slot(1), Some(ObjectId(2)));
        assert_eq!(p.fill_empty_slot(2), Some(ObjectId(3)));
        assert_eq!(p.fill_empty_slot(3), None, "no candidate is left");
        let mut off = picker(STATUS_READ_ONLY, 3, &[0], &[0]);
        assert_eq!(
            off.fill_empty_slot(1),
            None,
            "a read-only picker takes no click"
        );
    }

    /// The locked hero stays, and a picker that is not in use takes no clicks.
    #[test]
    fn locked_members_and_unused_pickers_take_no_clicks() {
        let mut locked = picker(STATUS_USE, 3, &[0], &[0]);
        assert!(
            !locked.unselect_slot(0),
            "the locked hero cannot be unselected"
        );
        assert!(
            !locked.unselect_slot(3),
            "a click on an empty portrait does nothing"
        );
        for status in [STATUS_NO_USE, STATUS_READ_ONLY] {
            let mut p = picker(status, 3, &[0, 1], &[0]);
            assert!(!p.select(ObjectId(3)));
            assert!(!p.unselect_slot(1));
            assert!(!p.clear());
            assert_eq!(p.selected, vec![ObjectId(1), ObjectId(2)]);
        }
    }

    /// The movie's portraits are the selected members by slot, not the first candidates, and each carries its creature's
    /// `portraits.gda` background frame (1 to 20), never a colour: pass 404 (`FUN_0076c170`, `gfx-as partypicker`).
    #[test]
    fn the_portraits_are_the_selected_members_with_their_own_background_frame() {
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let make =
            |world: &mut World, tag: &str| world.insert(Object::new(object_type::CREATURE, tag));
        let alistair = make(&mut world, "gen00fl_alistair");
        let morrigan = make(&mut world, "gen00fl_morrigan");
        let wynne = make(&mut world, "gen00fl_wynne");
        let sten = make(&mut world, "gen00fl_sten");
        let leliana = make(&mut world, "gen00fl_leliana");
        world.rules.set_portrait_tints_for_tests(&[
            ("default", 1),
            ("gen00fl_alistair", 17),
            ("gen00fl_morrigan", 16),
            ("gen00fl_wynne", 15),
            ("gen00fl_sten", 11),
            ("gen00fl_leliana", 13),
        ]);
        // Five companions and the hero are candidates; only the hero and Leliana are selected
        let mut picker = Picker {
            status: STATUS_USE,
            candidates: vec![hero, alistair, morrigan, wynne, sten, leliana],
            selected: vec![hero],
            locked: vec![hero],
        };
        assert!(picker.select(leliana));
        let get = |picker: &Picker, name: &str| {
            values(picker, &world)
                .into_iter()
                .find(|(n, _)| n == name)
                .and_then(|(_, v)| v)
        };
        let number = |v: Option<HostValue>| match v {
            Some(HostValue::Number(n)) => Some(n),
            _ => None,
        };
        let id = |slot: usize| format!("PartyPicker.SelectedPartyMember.{slot}.ID");
        let tint = |slot: usize| {
            format!("PartyPicker.SelectedPartyMember.{slot}.PortraitProperties.PortraitTint")
        };
        assert_eq!(number(get(&picker, &id(0))), Some(f64::from(hero.0)));
        assert_eq!(
            number(get(&picker, &id(1))),
            Some(f64::from(leliana.0)),
            "slot 1 is the second selected member, not the second candidate"
        );
        assert_eq!(
            number(get(&picker, &tint(1))),
            Some(13.0),
            "Leliana's own frame"
        );
        assert_eq!(
            number(get(&picker, &tint(0))),
            Some(1.0),
            "the hero takes the default row"
        );
        assert!(
            get(&picker, &id(2)).is_none(),
            "an empty slot has no member"
        );
        // Alistair joins: the frame is his row's (17), and it does not depend on being selected
        assert!(picker.select(alistair));
        assert_eq!(number(get(&picker, &tint(2))), Some(17.0));
        assert_eq!(number(get(&picker, &id(2))), Some(f64::from(alistair.0)));
        // Taking Leliana out moves Alistair up to her slot
        assert!(picker.unselect_slot(1));
        assert_eq!(number(get(&picker, &id(1))), Some(f64::from(alistair.0)));
        assert_eq!(number(get(&picker, &tint(1))), Some(17.0));
        assert!(get(&picker, &id(2)).is_none());
    }

    /// Remove All unselects every member except the locked ones.
    #[test]
    fn remove_all_keeps_the_locked_members() {
        let mut p = picker(STATUS_USE, 4, &[0, 1, 2], &[0, 2]);
        assert!(p.clear());
        assert_eq!(p.selected, vec![ObjectId(1), ObjectId(3)]);
        assert!(!p.clear(), "nothing left to clear");
    }

    #[test]
    fn the_companions_left_in_camp_come_back_with_the_default_selection() {
        // The party left in camp: its companions are in FollowerState 2 and not in the party. The picker selects them by
        // default (the last active party), and submitting it puts them back in the party (state 1).
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let companion = world.insert(Object::new(object_type::CREATURE, "companion"));
        world.join_party(companion);
        world.game.set_int(companion, "FollowerState", 2);
        assert!(
            !world.party().contains(&companion),
            "in camp, it is not in the party"
        );
        let picker = Picker::new(&world, 2);
        assert!(
            picker.selected.contains(&companion),
            "the default selection takes it back"
        );
        let done = submit(&mut world, &picker);
        assert_eq!(done.added, vec![companion]);
        assert_eq!(world.game.int(companion, "FollowerState"), 1);
        assert_eq!(world.party(), vec![hero, companion]);
    }

    #[test]
    fn a_companion_the_plot_sent_out_is_active_again_when_it_joins() {
        // gen00pt_party's camp send: FollowerState 2 and SetObjectActive 0. The picker's join does not run the plot's
        // IN_PARTY branch, so the submit activates the companion itself (an inactive one never runs its AI).
        use crate::script::funcs_object::set_active;
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let companion = world.insert(Object::new(object_type::CREATURE, "companion"));
        world.join_party(companion);
        world.game.set_int(companion, "FollowerState", 2);
        set_active(&mut world, companion, false);
        let picker = Picker::new(&world, 2);
        assert!(picker.selected.contains(&companion));

        let done = submit(&mut world, &picker);
        assert_eq!(done.added, vec![companion]);
        assert!(world.object(companion).unwrap().active);
        assert!(!world.object(companion).unwrap().static_creature);
        assert_eq!(world.party(), vec![hero, companion]);
    }

    #[test]
    fn a_companion_that_joins_from_camp_has_its_in_party_flag_and_loses_in_camp() {
        // Alistair's pair on gen00pt_party (14 IN_CAMP, 15 IN_PARTY): the camp entry sets 14 and clears 15 (the plot's
        // script), and the picker's join must set 15 and clear 14. Before pass 605 the port left 14 set.
        use crate::plot::{Plot, PlotEntry};
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.script.plots.register(&Plot {
            entries: vec![PlotEntry {
                resref: "gen00pt_party".into(),
                guid: "PARTY".into(),
                ..Default::default()
            }],
        });
        world.plot_flags_mut().set("PARTY", 14, true);
        let alistair = world.insert(Object::new(object_type::CREATURE, "gen00fl_alistair"));
        world
            .game
            .set_int(alistair, "FollowerState", FOLLOWER_IN_CAMP);
        let picker = Picker::new(&world, 2);
        assert!(picker.selected.contains(&alistair));

        let done = submit(&mut world, &picker);
        assert_eq!(done.added, vec![alistair]);
        assert!(world.plot_flags().get("PARTY", 15));
        assert!(!world.plot_flags().get("PARTY", 14));
    }

    /// The crisis leave (pass 734, GUESSED): a pool companion a plot made inactive, with neither camp flag set, is not
    /// listed; the same companion with IN_CAMP set is.
    #[test]
    fn a_companion_a_plot_sent_away_for_good_is_not_in_the_picker() {
        use crate::plot::{Plot, PlotEntry};
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.script.plots.register(&Plot {
            entries: vec![PlotEntry {
                resref: "gen00pt_party".into(),
                guid: "PARTY".into(),
                ..Default::default()
            }],
        });
        let wynne = world.insert(Object::new(object_type::CREATURE, "gen00fl_wynne"));
        world.remember_in_pool(wynne);
        world.object_mut(wynne).unwrap().active = false;
        assert!(!Picker::new(&world, 2).candidates.contains(&wynne));
        world.plot_flags_mut().set("PARTY", 30, true);
        assert!(Picker::new(&world, 2).candidates.contains(&wynne));
    }

    /// A companion the picker drops is in camp: IN_CAMP set and IN_PARTY cleared on gen00pt_party (pass 734).
    #[test]
    fn a_companion_the_picker_drops_has_in_camp_set_and_in_party_cleared() {
        use crate::plot::{Plot, PlotEntry};
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.script.plots.register(&Plot {
            entries: vec![PlotEntry {
                resref: "gen00pt_party".into(),
                guid: "PARTY".into(),
                ..Default::default()
            }],
        });
        world.plot_flags_mut().set("PARTY", 15, true);
        let alistair = world.insert(Object::new(object_type::CREATURE, "gen00fl_alistair"));
        world.join_party(alistair);
        let mut picker = Picker::new(&world, 2);
        picker.selected.retain(|&id| id != alistair);
        let done = submit(&mut world, &picker);
        assert_eq!(done.dropped, vec![alistair]);
        assert!(world.plot_flags().get("PARTY", 14), "IN_CAMP");
        assert!(!world.plot_flags().get("PARTY", 15), "IN_PARTY");
    }

    /// Wynne's join (round 90): the three companions left in camp, then Wynne is activated and set to state 1 and 7
    /// in the same tick, without `join_party`. Her active slot precedes the companions still waiting in camp.
    #[test]
    fn a_locked_active_follower_stays_in_the_party_when_the_picker_submits() {
        use crate::party::FOLLOWER_ACTIVE;
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let mut camp = Vec::new();
        for name in ["alistair", "morrigan", "dog"] {
            let id = world.insert(Object::new(object_type::CREATURE, name));
            world.join_party(id);
            world.game.set_int(id, "FollowerState", FOLLOWER_IN_CAMP);
            camp.push(id);
        }
        let wynne = world.insert(Object::new(object_type::CREATURE, "wynne"));
        world.game.set_int(wynne, "FollowerState", FOLLOWER_ACTIVE);
        world
            .game
            .set_int(wynne, "FollowerState", FOLLOWER_LOCKED_ACTIVE);
        assert_eq!(world.party(), [hero, wynne]);

        let mut picker = Picker::new(&world, STATUS_USE);
        assert_eq!(picker.selected, [hero, wynne, camp[0], camp[1]]);
        assert!(!picker.unselect_slot(1), "Wynne is required for this quest");
        assert!(picker.candidates.contains(&camp[2]));
        let done = submit(&mut world, &picker);
        assert_eq!(done.added, [camp[0], camp[1]]);
        assert_eq!(world.follower_state(wynne), FOLLOWER_LOCKED_ACTIVE);
        assert_eq!(world.follower_state(camp[2]), FOLLOWER_IN_CAMP);
        assert!(world.party().contains(&wynne));
    }

    #[test]
    fn a_summon_takes_no_place_of_the_default_selection() {
        // Pass 433: the camp exit's default selection is the last active party, and the party is the hero and three
        // companions. A summon in the party (the hero's wolf) is counted by no cap, so it must not take one of the
        // four places: with it counted, the third companion was left in camp by a round trip with no change.
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let summon = world.insert(Object::new(object_type::CREATURE, "wolf"));
        world.join_party(summon);
        world.summoners.insert(summon, hero);
        let mut companions = Vec::new();
        for name in ["alistair", "morrigan", "sten"] {
            let id = world.insert(Object::new(object_type::CREATURE, name));
            world.join_party(id);
            world.game.set_int(id, "FollowerState", FOLLOWER_IN_CAMP);
            companions.push(id);
        }
        let picker = Picker::new(&world, STATUS_USE);
        assert_eq!(
            picker.selected,
            vec![hero, companions[0], companions[1], companions[2]],
            "the hero and the three companions are the default selection"
        );
        let done = submit(&mut world, &picker);
        assert_eq!(done.added, companions);
        assert!(done.dropped.is_empty());
        let party = world.party();
        assert_eq!(party.len(), 5, "the summon stays: {party:?}");
        assert!(party.contains(&summon) && party.contains(&hero));
        for id in companions {
            assert!(party.contains(&id), "{id:?} is back: {party:?}");
        }
    }
}
