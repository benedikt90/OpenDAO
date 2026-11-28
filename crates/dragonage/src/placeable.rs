//! Placeable instance record (fields of an ARE `PlaceableList` element, merged with the UTP
//! blueprint named by `TemplateResRef`).
//!
//! Port of `Placeable::load` and `Placeable::loadProperties` in `src/engines/dragonage/placeable.cpp`.
//! The blueprint is read first and the instance's fields override it where the instance has them,
//! as the C++ `getX(label, current)` calls do. A placeable with no blueprint keeps the instance's
//! fields alone.

use aurora::gff3::{Gff3, Struct};
use aurora::locstring::LocString;
use aurora::resman::ResMan;
use aurora::{filetype, Result};

use crate::object;
use crate::script::funcs_query::{field_int, PlaceableFields};

/// One item a placeable holds (its UTP `ItemList`): the item blueprint and how many.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StockItem {
    /// UTI blueprint resref (`TemplateResRef`).
    pub resref: String,
    /// `StackSize`, at least 1.
    pub stack: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Placeable {
    pub tag: String,
    /// UTP blueprint resref.
    pub template_resref: String,
    /// `LocName`.
    pub name: LocString,
    /// `LocPopupText`.
    pub popup_text: LocString,
    /// `Conversation`. Scripts start it with `BeginConversation("")`, which runs the object's own.
    pub conversation: String,
    /// `Active`. Inactive placeables are static.
    pub active: bool,
    /// `Useable`.
    pub usable: bool,
    /// The instance's `TeamId` (the rats' mouseholes are team 26). GetTeam searches by it.
    pub team_id: Option<i64>,
    /// `Appearance`, the row in the placeables worksheet.
    pub appearance: Option<u32>,
    pub position: [f32; 3],
    /// Quaternion `[x, y, z, w]`.
    pub orientation: [f32; 4],
    pub script: Option<String>,
    /// The blueprint's `ItemList`: what a container starts with. Empty for most placeables.
    pub item_list: Vec<StockItem>,
    /// `InitialState` of the area's instance: the placeable's state when the area loads (state 1
    /// is `Closed_Locked`, 0 `Closed_Unlocked`, 2 `Open` in `StateCnt_Door` and `StateCnt_Container`).
    /// None when the instance does not name one.
    pub initial_state: Option<i32>,
    /// The instance's own lock, trap and treasure fields (they win over the blueprint's).
    pub fields: PlaceableFields,
}

/// The state of a locked door or container (`Closed_Locked` in `StateCnt_Door` and
/// `StateCnt_Container`, verified on the install's tables).
pub const LOCKED_STATE: i32 = 1;

/// `placeable_interactions` IDs (the actions a creature can take on a placeable, from the table's
/// `Label` column: Open 1, Unlock 3, Use 5, Disarm 7, Flip Cover 8, Loot 11, Trigger Trap 12).
pub mod action {
    pub const OPEN: i32 = 1;
    pub const UNLOCK: i32 = 3;
    pub const USE: i32 = 5;
    pub const EXAMINE: i32 = 6;
    pub const DISARM: i32 = 7;
    pub const FLIP_COVER: i32 = 8;
    pub const LOOT: i32 = 11;
    pub const TRIGGER_TRAP: i32 = 12;
}

/// The action a USE on a placeable of base type `base` (`placeable_basetypes`: 1 Door, 2 Chest,
/// 3 Bag, 4 Lever, 5 Art, 6 FlipCover, 7 Trap, 8 Cage) is made of. Verified only as far as the
/// table's labels go: the engine's choice (which needs the lock and trap state) is not read, so
/// this is the plain pairing of kind and action. Containers loot, doors open, traps go off.
/// A locked door or container is unlocked first (Unlock, the lock check and roll) and then used.
pub fn use_action(base: i32, locked: bool) -> i32 {
    match base {
        1..=3 if locked => action::UNLOCK,
        1 => action::OPEN,
        2 | 3 => action::LOOT,
        6 => action::FLIP_COVER,
        7 => action::TRIGGER_TRAP,
        _ => action::USE,
    }
}

impl crate::world::World {
    /// A click on placeable `placeable` by `clicker`: PLACEABLE_ONCLICK (78) with the clicker as creator, as the
    /// exe's `Placeable::click` sends it. The exe's player script forwards it to the placeable, which runs its own
    /// script, so the placeable is the recipient here. Returns true when the script queued a command for the clicker
    /// (a golem's CommandUseAbility on a door), so the caller does not start the walk-and-use.
    pub fn click_placeable(
        &mut self,
        clicker: nwscript::ObjectId,
        placeable: nwscript::ObjectId,
    ) -> bool {
        let before = self.command_queue(clicker).len();
        // CLICK (15) to the placeable first (pass 751; the cores' case only logs). GUESSED: the exe's sender is not read.
        self.dispatch(crate::events::Event::new(
            crate::events::EventType::CLICK,
            clicker,
            placeable,
        ));
        self.dispatch(crate::events::Event::new(
            crate::events::EventType::PLACEABLE_ONCLICK,
            clicker,
            placeable,
        ));
        self.command_queue(clicker).len() > before
    }
}

impl crate::world::World {
    /// The action a creature's USE on placeable `id` is for, 0 when `id` is not a placeable (see
    /// [`World::begin_placeable_use`], which stores it).
    pub fn placeable_use_action(&mut self, id: nwscript::ObjectId) -> i32 {
        let is_placeable = self
            .object(id)
            .is_some_and(|o| o.object_type & crate::world::object_type::PLACEABLE != 0);
        if !is_placeable {
            return 0;
        }
        let base = crate::script::funcs_audit::placeable_base_type(self, id).unwrap_or(0);
        let state = crate::script::funcs_query::placeable_state_of(self, id);
        // The state table's action for the current state (a door's Open or Close, a chest's Loot or
        // Unlock); the base-type table only when the state offers none.
        let table_action = crate::script::funcs_query::placeable_controller(self, id)
            .and_then(|controller| {
                let rm = self.resources.clone();
                crate::placeable_state::StateTable::load(&rm, &controller)?.action(state)
            });
        // A trap offers Disarm once a party member has found it, and Trigger Trap until then (see `trap`).
        let trap_action = (base == crate::trap::TRAP_BASE_TYPE).then(|| {
            if self.trap_detected(id) && !self.trap_disarmed(id) {
                action::DISARM
            } else {
                action::TRIGGER_TRAP
            }
        });
        table_action
            .or(trap_action)
            .unwrap_or_else(|| use_action(base, state == LOCKED_STATE))
    }

    /// Whether a usable placeable offers an examination in addition to its primary action.
    pub fn has_secondary_examination(&mut self, id: nwscript::ObjectId) -> bool {
        self.object(id).is_some_and(|o| o.usable)
            && !crate::script::funcs_query::placeable_popup_text(self, id).is_empty()
            && self.placeable_use_action(id) != action::EXAMINE
    }

    /// Set the action a creature's USE on placeable `id` is for, before its USE event runs, so
    /// that the script's `GetPlaceableAction` reads it. Not a placeable: nothing.
    pub(crate) fn begin_placeable_use(&mut self, id: nwscript::ObjectId) {
        self.begin_requested_placeable_use(id, None);
    }

    pub(crate) fn begin_requested_placeable_use(
        &mut self,
        id: nwscript::ObjectId,
        requested: Option<i32>,
    ) {
        if self
            .object(id)
            .is_some_and(|o| o.object_type & crate::world::object_type::PLACEABLE != 0)
        {
            let action = requested.unwrap_or_else(|| self.placeable_use_action(id));
            self.game
                .set_int(id, crate::script::funcs_query::PLACEABLE_ACTION, action);
        }
    }

    /// The cursor the pointer shows over placeable `id` (a `.cur` name without the extension): the `CursorID` of the
    /// action a USE on it is for in `placeable_interactions`, or its `Disabledcursorid` when `can_do` is false and the
    /// row has one (Unlock without a key: `disabled_unlock`). None when the table or the row is missing.
    pub fn placeable_cursor(&mut self, id: nwscript::ObjectId, can_do: bool) -> Option<String> {
        let action = self.placeable_use_action(id);
        let rm = self.resources.clone();
        let table = self.script.twodas.merged(&rm, "placeable_interactions")?;
        let name = interaction_cursor(&table, action, can_do)?;
        // GUESSED (pass 733): a door (base type 1) shows `door.cur` for its Open and Close; no row of the table names it
        // (the exe's choice of `door` is unread), and the chest `open` stays for a container.
        let is_door = crate::script::funcs_audit::placeable_base_type(self, id) == Some(1);
        Some(door_cursor(is_door, name))
    }
}

/// The cursor a door shows in place of the table's `open` or `close` (see [`World::placeable_cursor`]).
fn door_cursor(is_door: bool, name: String) -> String {
    if is_door && (name == "open" || name == "close") {
        "door".to_owned()
    } else {
        name
    }
}

/// The cursor of `placeable_interactions` row `action`: `CursorID`, or `Disabledcursorid` when `can_do` is false and the
/// row has one. The exe's table is the only place the cursor names of a placeable's actions are (the install's rows:
/// Open `open`, Close `close`, Unlock `unlock` / `disabled_unlock`, Use `use`, Examine `examine`, Disarm `disarm`,
/// Flip Cover `flip_cover`, Dialog `dialog`, Loot `chest`, Trigger Trap `trigger_trap`, Topple `topple`).
pub fn interaction_cursor(table: &aurora::gda::Table, action: i32, can_do: bool) -> Option<String> {
    let row = table.find_row("ID", &action.to_string())?;
    if !can_do && !row.is_empty("Disabledcursorid") {
        return Some(row.string("Disabledcursorid").to_owned());
    }
    (!row.is_empty("CursorID")).then(|| row.string("CursorID").to_owned())
}

/// The projectile type a placeable's shot carries into its ATTACK_IMPACT (integer 0). 58 is the bolt's `BaseItem`
/// (`gen_im_ballista_bolt_big2`); the impact script takes its 50-point damage branch for 54 and 58 and its 7-point
/// one for 51. ponytail: the type is the bolt's base item, not the exe's `GetProjectileFromItem` (not decoded).
pub const BOLT_PROJECTILE_TYPE: i32 = 58;

/// The half-width, in degrees, of the window a launcher's shot can hit: the ballista script fires only when
/// `GetAngleBetweenObjects` is 168 to 192, centred on 180. A launcher no script turned takes the nearest hostile creature in that window.
/// ponytail: the exe's flight and its target choice are not decoded.
pub const SHOT_WINDOW: f32 = 12.0;

impl crate::world::World {
    /// The shot of launcher placeable `id` after its USE action changed its state (a ballista's bolt), by `shooter`,
    /// the USE's creator. The bolt runs on the line from the placeable to its aimed target (the creature the script
    /// last turned it to, `SetFacingObject`; see [`World::aimed_target`]), and hits the aimed target and every hostile
    /// creature whose body that line crosses (see [`World::bolt_hits`]). The impact is ATTACK_IMPACT (29) at the
    /// placeable, with the shooter as object 0, the hit creatures as objects 1 onward and the projectile type as
    /// integer 2; the placeable's script applies the damage (`placeable_core`, `Placeable_HandleImpact`).
    /// The shooter is the USE's creator, not a local the script sets: the ballista's script stores it on
    /// `genip_ballista_big` (`SetLocalObject` with the event creator), and the roof has no such placeable, so that
    /// store is a no-op there (the trace shows `SetLocalObject` on OBJECT_INVALID).
    /// ponytail: the exe's projectile is not decoded. The shot is instant (no flight time, no ammo taken), the line is
    /// the segment from the placeable to the aimed target (the script's window tests that target, and its
    /// `SetFacingObject` with flag 0 turns the placeable's back to it, so the facing ray is not the line), and each
    /// body is its `PerSpace` radius (`body_radius`). Open: whether the exe's bolt stops at the first body on the line
    /// or passes through it.
    /// Returns true when a shot was fired.
    pub(crate) fn placeable_shot(
        &mut self,
        id: nwscript::ObjectId,
        shooter: nwscript::ObjectId,
    ) -> bool {
        if !self.is_launcher(id) || !self.contains(shooter) {
            return false;
        }
        let Some(aimed) = self.aimed_target(id, shooter) else {
            return false;
        };
        let hits = self.bolt_hits(id, shooter, aimed);
        let mut event =
            crate::events::Event::new(crate::events::EventType::ATTACK_IMPACT, shooter, id);
        // As a creature's ATTACK_IMPACT: object 0 is the attacker, and the hit list is objects 1 onward
        // (`Placeable_HandleImpact` walks it from index 1 and stops at the first invalid one).
        event.set_object(0, shooter);
        for (index, &target) in hits.iter().enumerate() {
            event.set_object(index as i32 + 1, target);
        }
        // The impact's switch reads integer 2 (the trace compares it with 51, 54 and 58; integer 0 is only logged).
        event.set_int(2, BOLT_PROJECTILE_TYPE);
        self.dispatch(event);
        true
    }

    /// Whether placeable `id` carries ammunition: its blueprint's `ItemList` is not empty (a ballista holds its bolt).
    fn is_launcher(&self, id: nwscript::ObjectId) -> bool {
        let Some(resref) = self.object(id).map(|o| o.resref.clone()) else {
            return false;
        };
        self.blueprint(&resref, "utp", b"UTP ").is_some_and(|gff| {
            gff.top()
                .list("ItemList")
                .is_ok_and(|items| items.iter().next().is_some())
        })
    }

    /// The creature a shot of `id` aims at: the object the script last turned `id` to (SetFacingObject), when it is a
    /// creature hostile to `shooter`. Without one (a launcher no script turned), the nearest hostile in the window.
    fn aimed_target(
        &mut self,
        id: nwscript::ObjectId,
        shooter: nwscript::ObjectId,
    ) -> Option<nwscript::ObjectId> {
        let aim = self.object(id).and_then(|o| o.overrides.facing_target);
        if let Some(aim) = aim.filter(|&a| a != shooter && a != id && self.is_creature(a)) {
            if self.is_hostile_to(shooter, aim) {
                return Some(aim);
            }
        }
        self.shot_target(id, shooter)
    }

    /// The creatures a bolt from `id` to `aimed` hits: `aimed` first, then every other creature hostile to `shooter`
    /// whose body (its `PerSpace` radius, `body_radius`) the segment from `id` to `aimed` crosses, nearest `id` first.
    fn bolt_hits(
        &mut self,
        id: nwscript::ObjectId,
        shooter: nwscript::ObjectId,
        aimed: nwscript::ObjectId,
    ) -> Vec<nwscript::ObjectId> {
        let (Some(origin), Some(end)) = (
            self.object(id).map(|o| o.position),
            self.object(aimed).map(|o| o.position),
        ) else {
            return Vec::new();
        };
        let mut others: Vec<(f32, nwscript::ObjectId)> = Vec::new();
        for candidate in self.objects_in_order() {
            if candidate == shooter
                || candidate == id
                || candidate == aimed
                || !self.is_creature(candidate)
            {
                continue;
            }
            if !self.is_hostile_to(shooter, candidate) {
                continue;
            }
            let Some(at) = self.object(candidate).map(|o| o.position) else {
                continue;
            };
            let radius = self.body_radius(candidate);
            if segment_distance(at, origin, end) <= radius {
                others.push((planar_distance(at, origin), candidate));
            }
        }
        others.sort_by(|a, b| a.0.total_cmp(&b.0));
        std::iter::once(aimed)
            .chain(others.into_iter().map(|(_, c)| c))
            .collect()
    }

    /// Whether `id` is a creature.
    fn is_creature(&self, id: nwscript::ObjectId) -> bool {
        self.object(id)
            .is_some_and(|o| o.object_type & crate::world::object_type::CREATURE != 0)
    }

    /// The nearest creature, other than `shooter` and `id`, that `shooter` is hostile to and that lies in the
    /// placeable's firing window (the exe's angle from `id` to it within 180 plus or minus [`SHOT_WINDOW`]). It is the
    /// aim of a launcher no script turned (see [`World::aimed_target`]).
    fn shot_target(
        &mut self,
        id: nwscript::ObjectId,
        shooter: nwscript::ObjectId,
    ) -> Option<nwscript::ObjectId> {
        let origin = self.object(id)?.position;
        let candidates: Vec<nwscript::ObjectId> = self
            .objects_in_order()
            .into_iter()
            .filter(|&c| {
                c != shooter
                    && c != id
                    && self
                        .object(c)
                        .is_some_and(|o| o.object_type & crate::world::object_type::CREATURE != 0)
            })
            .collect();
        let mut best: Option<(f32, nwscript::ObjectId)> = None;
        for candidate in candidates {
            let Some(angle) = crate::script::funcs_ai::angle_between(self, id, candidate) else {
                continue;
            };
            if (angle - 180.0).abs() > SHOT_WINDOW || !self.is_hostile_to(shooter, candidate) {
                continue;
            }
            let Some(at) = self.object(candidate).map(|o| o.position) else {
                continue;
            };
            let d = (at[0] - origin[0]).powi(2) + (at[1] - origin[1]).powi(2);
            if best.is_none_or(|(known, _)| d < known) {
                best = Some((d, candidate));
            }
        }
        best.map(|(_, target)| target)
    }
}

/// The distance between `at` and `from` in the plane (x and y).
fn planar_distance(at: [f32; 3], from: [f32; 3]) -> f32 {
    ((at[0] - from[0]).powi(2) + (at[1] - from[1]).powi(2)).sqrt()
}

/// The planar distance from `at` to the segment from `from` to `to`.
fn segment_distance(at: [f32; 3], from: [f32; 3], to: [f32; 3]) -> f32 {
    let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
    let length_sq = dx * dx + dy * dy;
    let t = if length_sq > 0.0 {
        (((at[0] - from[0]) * dx + (at[1] - from[1]) * dy) / length_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    planar_distance(at, [from[0] + t * dx, from[1] + t * dy, 0.0])
}

/// Read the placeable blueprint `resref` (UTP), or None if it is missing or unreadable.
pub fn read_blueprint(rm: &ResMan, resref: &str) -> Option<Gff3> {
    if resref.is_empty() {
        return None;
    }
    let ty = filetype::from_extension("utp")?;
    let data = rm.get(resref, ty).ok()?;
    Gff3::parse_expecting(&data, u32::from_be_bytes(*b"UTP ")).ok()
}

impl Placeable {
    /// Read one element of an ARE `PlaceableList`, merged over the top-level struct of its
    /// blueprint if there is one. The instance's own fields win where it has them.
    pub fn from_gff3(instance: &Struct<'_>, blueprint: Option<&Struct<'_>>) -> Result<Placeable> {
        // The struct a field is read from: the instance if it has the field, else the blueprint.
        let pick = |label: &str| match blueprint {
            Some(blueprint) if !instance.has_field(label) => blueprint,
            _ => instance,
        };
        // The stock is the blueprint's, or the struct itself when it is the blueprint (a UTP read
        // alone, as spawning does).
        let mut item_list = Vec::new();
        let stock_of = match blueprint {
            Some(blueprint) if blueprint.has_field("ItemList") => blueprint,
            _ => instance,
        };
        if stock_of.has_field("ItemList") {
            for item in stock_of.list("ItemList")?.iter() {
                let resref = item.get_string("TemplateResRef")?.unwrap_or_default();
                if !resref.is_empty() {
                    let stack = item.get_sint("StackSize")?.unwrap_or(1).max(1) as i32;
                    item_list.push(StockItem { resref, stack });
                }
            }
        }
        let script = match object::script(instance)? {
            Some(script) => Some(script),
            None => match blueprint {
                Some(blueprint) => object::script(blueprint)?,
                None => None,
            },
        };
        Ok(Placeable {
            team_id: instance.get_sint("TeamId")?,
            tag: pick("Tag").get_string("Tag")?.unwrap_or_default(),
            template_resref: instance.get_string("TemplateResRef")?.unwrap_or_default(),
            name: object::locstring(pick("LocName"), "LocName"),
            popup_text: object::locstring(pick("LocPopupText"), "LocPopupText"),
            conversation: pick("Conversation")
                .get_string("Conversation")?
                .unwrap_or_default(),
            active: pick("Active").get_bool("Active")?.unwrap_or(false),
            usable: pick("Useable").get_bool("Useable")?.unwrap_or(false),
            appearance: pick("Appearance").get_uint("Appearance")?.map(|v| v as u32),
            position: object::position(instance)?,
            orientation: object::orientation(instance)?,
            script,
            item_list,
            initial_state: instance.get_sint("InitialState")?.map(|v| v as i32),
            fields: PlaceableFields {
                pick_lock: field_int(instance, "PickLock"),
                key_required: field_int(instance, "KeyRequired"),
                auto_remove_key: field_int(instance, "AutoRemoveKey"),
                trap_detection: field_int(instance, "TrapDetection"),
                trap_disarm: field_int(instance, "TrapDisarm"),
                treasure_category: field_int(instance, "TreasureCategory"),
                rank: field_int(instance, "Rank"),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use aurora::gff3::Gff3Writer;

    use super::*;

    #[test]
    fn a_door_shows_the_door_cursor_for_open_and_close_only() {
        assert_eq!(door_cursor(true, "open".into()), "door");
        assert_eq!(door_cursor(true, "close".into()), "door");
        assert_eq!(
            door_cursor(true, "disabled_unlock".into()),
            "disabled_unlock"
        );
        assert_eq!(
            door_cursor(false, "open".into()),
            "open",
            "a container keeps open"
        );
    }

    fn gff(file_type: &[u8; 4], build: impl FnOnce(&mut aurora::gff3::StructBuilder)) -> Gff3 {
        let mut w = Gff3Writer::new(u32::from_be_bytes(*file_type), u32::from_be_bytes(*b"V3.2"));
        build(w.top());
        Gff3::parse(&w.to_bytes()).unwrap()
    }

    /// A door-like blueprint: a script, a conversation, a stack of gold and a sword.
    fn blueprint() -> Gff3 {
        gff(b"UTP ", |top| {
            top.add_exostring("Tag", "door_tag");
            top.add_exostring("EventScript", "door_script");
            top.add_exostring("Conversation", "door_talk");
            top.add_byte("Useable", 1);
            top.add_sint32("Appearance", 216);
            let items = top.add_list("ItemList");
            let gold = items.add_struct(0);
            gold.add_resref("TemplateResRef", "gen_im_copper");
            gold.add_sint32("StackSize", 269);
            let sword = items.add_struct(1);
            sword.add_resref("TemplateResRef", "gen_im_sword");
        })
    }

    #[test]
    fn the_instance_takes_the_blueprints_fields_it_does_not_name() {
        let bp = blueprint();
        let instance = gff(b"GIT ", |top| {
            top.add_exostring("Tag", "placed");
            top.add_resref("TemplateResRef", "door_blueprint");
        });
        let p = Placeable::from_gff3(&instance.top(), Some(&bp.top())).unwrap();
        assert_eq!(p.tag, "placed");
        assert_eq!(p.template_resref, "door_blueprint");
        assert_eq!(p.conversation, "door_talk");
        assert_eq!(p.script.as_deref(), Some("door_script"));
        assert!(p.usable, "Useable comes from the blueprint");
        assert_eq!(p.appearance, Some(216));
        assert_eq!(
            p.item_list,
            vec![
                StockItem {
                    resref: "gen_im_copper".into(),
                    stack: 269
                },
                StockItem {
                    resref: "gen_im_sword".into(),
                    stack: 1
                },
            ]
        );
    }

    #[test]
    fn the_instance_overrides_the_blueprint_where_it_has_a_field() {
        let bp = blueprint();
        let instance = gff(b"GIT ", |top| {
            top.add_exostring("Tag", "placed");
            top.add_byte("Useable", 0);
            top.add_exostring("Conversation", "placed_talk");
        });
        let p = Placeable::from_gff3(&instance.top(), Some(&bp.top())).unwrap();
        assert!(!p.usable);
        assert_eq!(p.conversation, "placed_talk");
        assert_eq!(p.script.as_deref(), Some("door_script"));
    }

    #[test]
    fn a_use_takes_the_action_its_kind_of_placeable_makes() {
        assert_eq!(use_action(1, false), action::OPEN, "door");
        assert_eq!(use_action(2, false), action::LOOT, "chest");
        assert_eq!(use_action(3, false), action::LOOT, "bag");
        assert_eq!(use_action(6, false), action::FLIP_COVER, "flip cover");
        assert_eq!(use_action(7, false), action::TRIGGER_TRAP, "trap");
        assert_eq!(use_action(4, false), action::USE, "lever uses");
        assert_eq!(use_action(0, false), action::USE, "unknown kind uses");
        assert_eq!(use_action(1, true), action::UNLOCK, "locked door");
        assert_eq!(use_action(2, true), action::UNLOCK, "locked chest");
        assert_eq!(use_action(4, true), action::USE, "a lever is not locked");
    }

    #[test]
    fn without_a_blueprint_the_instance_alone_is_read() {
        let instance = gff(b"GIT ", |top| {
            top.add_exostring("Tag", "lone");
            top.add_byte("Useable", 1);
        });
        let p = Placeable::from_gff3(&instance.top(), None).unwrap();
        assert!(p.usable);
        assert!(p.conversation.is_empty());
        assert!(p.script.is_none());
        assert!(p.item_list.is_empty());
    }
}

#[cfg(test)]
mod shot_tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use aurora::dao::index_dao_with_names;
    use nwscript::Variable;

    use crate::events::EventType;
    use crate::rules::tables::HEALTH;
    use crate::script::host::{testing::invoke, DaHost};
    use crate::spawn::Placement;
    use crate::world::{object_type, World};

    fn install_world() -> World {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        world
    }

    fn run(world: &mut World, name: &str, args: Vec<Variable>) -> Variable {
        let mut host = DaHost::dao(world);
        invoke(&mut host, name, args)
    }

    /// Real data: a ballista (`cli220ip_ballista_top`, StateCnt_TopBallista) in its Active state whose USE succeeds
    /// sends ATTACK_IMPACT at itself, and the hostile creature in its firing window loses health. The hostile beside
    /// it, outside the window, is not hit, and a failed result fires nothing. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_ballista_that_fires_hurts_the_hostile_in_its_window() {
        let mut world = install_world();
        let hero = world.create_fake_pc();
        // The damage formula reads the target's stats, so the targets are real creatures (a rat each).
        let at = |position: [f32; 3]| Placement {
            area: None,
            position,
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        // The ballista's script aims at the creature tagged cli220cr_archdemon (the roof's only target), so the rat
        // behind is tagged so.
        let behind = world
            .spawn(
                object_type::CREATURE,
                "rat_a",
                "cli220cr_archdemon",
                at([0.0, -20.0, 0.0]),
            )
            .expect("the rat blueprint is in the install");
        let beside = world
            .spawn(object_type::CREATURE, "rat_a", "", at([20.0, 0.0, 0.0]))
            .expect("the rat blueprint is in the install");
        for (creature, group) in [(hero, 0), (behind, 2), (beside, 2)] {
            run(
                &mut world,
                "SetGroupId",
                vec![Variable::Object(creature), Variable::Int(group)],
            );
        }
        run(
            &mut world,
            "SetGroupHostility",
            vec![Variable::Int(0), Variable::Int(2), Variable::Int(1)],
        );
        // The ballista faces +Y (the identity orientation). A creature straight behind it (-Y) is at 180
        // degrees, the window's centre; one 20 metres to its side (+X) is at 270, outside the window.
        let ballista = world
            .spawn(
                object_type::PLACEABLE,
                "cli220ip_ballista_top",
                "",
                at([0.0; 3]),
            )
            .expect("the ballista blueprint is in the install");
        world.set_placeable_state(ballista, 0);
        let before = world.rules.current(behind, HEALTH);
        let beside_before = world.rules.current(beside, HEALTH);
        assert!(before > 0.0, "the target has health to lose");

        // A failed result fires nothing (the direct call: no USE event is running).
        run(
            &mut world,
            "SetPlaceableActionResult",
            vec![
                Variable::Object(ballista),
                Variable::Int(crate::placeable::action::USE),
                Variable::Int(0),
                Variable::Int(0),
            ],
        );
        assert!(
            !world
                .dispatched
                .iter()
                .any(|&(to, ty)| to == ballista && ty == EventType::ATTACK_IMPACT),
            "a failed result fires nothing"
        );
        assert_eq!(world.rules.current(behind, HEALTH), before);

        // The real case: the hero's USE (event 14, creator = the hero) runs the ballista's script. Its script
        // stores the shooter on `genip_ballista_big`, which the roof does not have, so the ballista itself holds
        // no shooter local. The shot takes its shooter from the USE's creator.
        world.game.set_int(
            ballista,
            crate::script::funcs_query::PLACEABLE_ACTION,
            crate::placeable::action::USE,
        );
        world.dispatch(crate::events::Event::new(EventType::USE, hero, ballista));
        assert!(
            world
                .dispatched
                .iter()
                .any(|&(to, ty)| to == ballista && ty == EventType::ATTACK_IMPACT),
            "a successful USE sends ATTACK_IMPACT at the ballista"
        );
        let after = world.rules.current(behind, HEALTH);
        assert!(
            after < before,
            "the hostile in the window lost health: {before} -> {after}"
        );
        assert_eq!(
            world.rules.current(beside, HEALTH),
            beside_before,
            "the hostile outside the window is not hit"
        );
        assert_eq!(
            world
                .object(ballista)
                .and_then(|o| o.overrides.placeable_state),
            Some(1),
            "the state table moved the ballista to Inactive"
        );
    }

    /// Real data: the ballista's script turns the ballista to the creature tagged cli220cr_archdemon (SetFacingObject
    /// with flag 0, which the script runs itself), and its shot hits that creature and every hostile whose body crosses
    /// the line from the ballista to it. An army creature stands in front of the archdemon on that line, so the nearest
    /// hostile in the window is not the aimed one: the archdemon must still take the bolt, and so must the creature in
    /// the line. The creature beside the line is not hit. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_ballista_shot_hits_the_aimed_target_and_the_hostiles_on_its_line() {
        let mut world = install_world();
        let hero = world.create_fake_pc();
        let at = |position: [f32; 3]| Placement {
            area: None,
            position,
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let archdemon = world
            .spawn(
                object_type::CREATURE,
                "rat_a",
                "cli220cr_archdemon",
                at([0.0, -20.0, 0.0]),
            )
            .expect("the rat blueprint is in the install");
        let front = world
            .spawn(object_type::CREATURE, "rat_a", "", at([0.0, -10.0, 0.0]))
            .expect("the rat blueprint is in the install");
        let beside = world
            .spawn(object_type::CREATURE, "rat_a", "", at([20.0, 0.0, 0.0]))
            .expect("the rat blueprint is in the install");
        for (creature, group) in [(hero, 0), (archdemon, 2), (front, 2), (beside, 2)] {
            run(
                &mut world,
                "SetGroupId",
                vec![Variable::Object(creature), Variable::Int(group)],
            );
        }
        run(
            &mut world,
            "SetGroupHostility",
            vec![Variable::Int(0), Variable::Int(2), Variable::Int(1)],
        );
        let ballista = world
            .spawn(
                object_type::PLACEABLE,
                "cli220ip_ballista_top",
                "",
                at([0.0; 3]),
            )
            .expect("the ballista blueprint is in the install");
        world.set_placeable_state(ballista, 0);
        // The script's aim: SetFacingObject(self, archdemon, 0).
        run(
            &mut world,
            "SetFacingObject",
            vec![
                Variable::Object(ballista),
                Variable::Object(archdemon),
                Variable::Int(0),
            ],
        );
        let archdemon_before = world.rules.current(archdemon, HEALTH);
        let front_before = world.rules.current(front, HEALTH);
        let beside_before = world.rules.current(beside, HEALTH);

        world.game.set_int(
            ballista,
            crate::script::funcs_query::PLACEABLE_ACTION,
            crate::placeable::action::USE,
        );
        world.dispatch(crate::events::Event::new(EventType::USE, hero, ballista));
        assert!(
            world
                .dispatched
                .iter()
                .any(|&(to, ty)| to == ballista && ty == EventType::ATTACK_IMPACT),
            "a successful USE sends ATTACK_IMPACT at the ballista"
        );
        assert!(
            world.rules.current(archdemon, HEALTH) < archdemon_before,
            "the aimed target takes the bolt"
        );
        assert!(
            world.rules.current(front, HEALTH) < front_before,
            "the hostile on the line takes the bolt too"
        );
        assert_eq!(
            world.rules.current(beside, HEALTH),
            beside_before,
            "the hostile beside the line is not hit"
        );
    }
}

#[cfg(test)]
mod cursor_tests {
    use super::*;
    use crate::rules::tables::testing::table;

    /// The install's `placeable_interactions` rows that give a cursor, by action ID.
    fn interactions() -> aurora::gda::Table {
        table(
            "ID Label StrRef CursorID DisabledLabel DisabledStrRef Disabledcursorid\n\
             1 Open 336419 open **** 0 ****\n\
             3 Unlock 368643 unlock **** 380377 disabled_unlock\n\
             5 Use 368645 use **** 0 ****\n\
             7 Disarm 368647 disarm **** 0 ****\n\
             8 FlipCover 368648 flip_cover **** 0 ****\n\
             11 Loot 384389 chest **** 0 ****\n\
             12 TriggerTrap 368650 trigger_trap **** 0 ****\n",
        )
    }

    /// One test over the kinds a placeable's action gives (the exe's `CursorID` column; the creature kinds, attack and
    /// converse, are `Play::pointer_name`'s).
    #[test]
    fn a_placeables_action_picks_its_cursor_from_the_interaction_table() {
        let t = interactions();
        let cursor = |action, can_do| interaction_cursor(&t, action, can_do);
        assert_eq!(cursor(action::OPEN, true).as_deref(), Some("open"));
        assert_eq!(cursor(action::USE, true).as_deref(), Some("use"));
        assert_eq!(cursor(action::LOOT, true).as_deref(), Some("chest"));
        assert_eq!(cursor(action::DISARM, true).as_deref(), Some("disarm"));
        assert_eq!(
            cursor(action::FLIP_COVER, true).as_deref(),
            Some("flip_cover")
        );
        assert_eq!(
            cursor(action::TRIGGER_TRAP, true).as_deref(),
            Some("trigger_trap")
        );
        assert_eq!(cursor(action::UNLOCK, true).as_deref(), Some("unlock"));
        assert_eq!(
            cursor(action::UNLOCK, false).as_deref(),
            Some("disabled_unlock"),
            "no key: the disabled cursor"
        );
        assert_eq!(
            cursor(action::OPEN, false).as_deref(),
            Some("open"),
            "a row with no disabled cursor keeps its own"
        );
        assert_eq!(cursor(99, true), None, "no row, no cursor");
    }
}

/// The lock events. The exe builds no event of type 13 (FAIL_TO_OPEN), 22 (LOCKED) or 23 (UNLOCKED): a scan of
/// every caller of the event constructor `0x69bac0` (107 functions) finds no store of those types, and the
/// placeable state machine (`0x74fc10`, `0x74f9d0`) sends nothing. The install's `placeable_core` raises
/// UNLOCKED itself (0x5BDD: `Event(unlocked ? 23 : 1046)`, `SetEventObject(0, user)`, `SignalEvent`), so the
/// port needs no sender of its own: it runs that script.
#[cfg(test)]
mod lock_tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use aurora::dao::index_dao_with_names;

    use crate::events::{Event, EventType};
    use crate::spawn::Placement;
    use crate::world::{object_type, World};

    /// The failed-unlock event the script raises in place of UNLOCKED (`placeable_core` 0x5BE9).
    const UNLOCK_FAILED: EventType = EventType(1046);

    /// One USE of the keyed treasury door of the Cousland castle (`bhn200ip_door_treasury`: KeyRequired 1,
    /// KeyName `bhn200im_treasury_key`, PickLock 1), with or without its key in the hero's pack; the events the
    /// door received.
    fn use_the_door(with_key: bool) -> Vec<EventType> {
        use_door_with_key(with_key).0
    }

    /// [`use_the_door`], also whether the key object is still in the world afterwards.
    fn use_door_with_key(with_key: bool) -> (Vec<EventType>, bool) {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let door = world
            .spawn(
                object_type::PLACEABLE,
                "bhn200ip_door_treasury",
                "",
                Placement {
                    area: None,
                    position: [0.0; 3],
                    orientation: [0.0, 0.0, 0.0, 1.0],
                },
            )
            .expect("the door blueprint is in the install");
        let mut key = None;
        if with_key {
            let item = world
                .create_item(hero, "bhn200im_treasury_key", "", 1)
                .expect("the key blueprint is in the install");
            assert!(world.put_in_backpack(item));
            key = Some(item);
        }
        world.set_placeable_state(door, super::LOCKED_STATE);
        world.begin_placeable_use(door);
        world.dispatch(Event::new(EventType::USE, hero, door));
        for _ in 0..4 {
            world.tick(0.05);
        }
        let events = world
            .dispatched
            .iter()
            .filter(|&&(to, _)| to == door)
            .map(|&(_, ty)| ty)
            .collect();
        (events, key.is_some_and(|key| world.object(key).is_some()))
    }

    /// The install's keyed placeables whose `AutoRemoveKey` is set: (resref, key tag).
    fn auto_remove_doors() -> Vec<(String, String)> {
        use aurora::{filetype, gff3::Gff3};
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let ty = filetype::from_extension("utp").expect("utp");
        names
            .iter()
            .filter(|(_, t)| *t == ty)
            .filter_map(|(name, _)| {
                let data = rm.get(name, ty).ok()?;
                let gff = Gff3::parse(&data).ok()?;
                let top = gff.top();
                let flag = |label: &str| {
                    top.get_sint(label).ok().flatten().unwrap_or(0) != 0
                        || top.get_uint(label).ok().flatten().unwrap_or(0) != 0
                };
                if !(flag("KeyRequired") && flag("AutoRemoveKey")) {
                    return None;
                }
                let key = top.get_string("KeyName").ok().flatten().unwrap_or_default();
                Some((name.clone(), key))
            })
            .collect()
    }

    /// `AutoRemoveKey` 1 removes the key on a successful unlock. The rule is the script's, not a code path of the
    /// exe's event constructor: `placeable_core` reads `GetPlaceableAutoRemoveKey` (0x5720) and the key's
    /// `GetItemPossessedBy`, and calls `DestroyObject` on the key (0x587B). The treasury door's blueprint has it set
    /// (so do 23 others of the install, `auto_remove_doors`): with its key the key is gone after the use, without it
    /// nothing is removed.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_auto_remove_key_is_destroyed_by_the_unlock() {
        let doors = auto_remove_doors();
        assert!(
            doors.iter().any(|(d, _)| d == "bhn200ip_door_treasury"),
            "the treasury door has AutoRemoveKey set: {doors:?}"
        );
        assert!(doors.len() > 20, "{doors:?}");
        let (events, key_left) = use_door_with_key(true);
        assert!(events.contains(&EventType::UNLOCKED), "{events:?}");
        assert!(!key_left, "the key is destroyed after the unlock");
    }

    /// Real data: with the key the script raises UNLOCKED (23) and no failure; without it the failure event
    /// (1046) and no UNLOCKED. LOCKED (22) and FAIL_TO_OPEN (13) are raised by nobody. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_keyed_door_raises_unlocked_with_its_key_and_the_failure_event_without() {
        let keyed = use_the_door(true);
        assert!(
            keyed.contains(&EventType::UNLOCKED),
            "with the key: {keyed:?}"
        );
        assert!(!keyed.contains(&UNLOCK_FAILED), "with the key: {keyed:?}");
        let bare = use_the_door(false);
        assert!(bare.contains(&UNLOCK_FAILED), "without the key: {bare:?}");
        assert!(
            !bare.contains(&EventType::UNLOCKED),
            "without the key: {bare:?}"
        );
        for events in [&keyed, &bare] {
            assert!(!events.contains(&EventType::LOCKED));
            assert!(!events.contains(&EventType::FAIL_TO_OPEN));
        }
    }
}

/// The lock sweep (pass 676): every locked door and container of the base game's areas, opened through the engine's own
/// path. Each lock is spawned from its blueprint with the area instance's own fields (the `fields` and `InitialState`
/// the area loader gives the object), put in its locked state, and used by a hero in turn bare-handed, with its key in
/// the pack, and with ability 4020 at each rank at Cunning 10 and at rank 4 at Cunning 99. The script decides each
/// (`placeable_core`: the key's tag in the user's pack unlocks; else, with no `KeyRequired`, `HasAbility(4020)` and a score
/// of max(Cunning - 10, 0) plus 10 per held rank 100001 to 100004 that reaches `GetPlaceablePickLockLevel`).
#[cfg(test)]
mod lock_sweep {
    use std::collections::{BTreeMap, HashMap};
    use std::path::PathBuf;
    use std::sync::Arc;

    use aurora::dao::index_dao_with_names;
    use aurora::filetype;
    use aurora::gff3::Gff3;

    use crate::area::load_area;
    use crate::campaigns::Campaigns;
    use crate::events::{Event, EventType};
    use crate::script::funcs_query::field_int;
    use crate::spawn::Placement;
    use crate::world::{object_type, World};

    /// One lock's record.
    struct Lock {
        name: String,
        script: String,
        key_tag: String,
        key_item: Option<String>,
        key_required: bool,
        level: i32,
        /// What opened it: "open" (bare-handed), "key", "skill rank N", "skill beyond rank 4" or "" (nothing).
        by: String,
        errors: usize,
        /// The scripts of the install that call `SetPlaceableState` and hold the lock's
        /// tag as a string constant: the plot scripts that can open it (a tag built at run time is not found).
        openers: Vec<String>,
    }

    /// Item tag to the blueprint resref of the first item of the install that has it.
    fn item_tags(rm: &aurora::resman::ResMan, names: &[(String, u16)]) -> HashMap<String, String> {
        let uti = filetype::from_extension("uti").expect("uti");
        let mut map = HashMap::new();
        for (name, _) in names.iter().filter(|(_, t)| *t == uti) {
            let Ok(data) = rm.get(name, uti) else {
                continue;
            };
            let Ok(gff) = Gff3::parse(&data) else {
                continue;
            };
            let tag = gff
                .top()
                .get_string("Tag")
                .ok()
                .flatten()
                .unwrap_or_default();
            map.entry(tag).or_insert_with(|| name.clone());
        }
        map
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn every_locked_door_and_container_of_the_base_game_opens_by_its_rule() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let tags = item_tags(&rm, &names);
        let found = Campaigns::discover(&game);
        let campaign = found.campaign("Single Player").expect("single player");
        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);

        let state_setters = state_setters(&rm, &names);
        eprintln!(
            "LOCKS: {} scripts call SetPlaceableState, {} string constants",
            state_setters.len(),
            state_setters.iter().map(|(_, s)| s.len()).sum::<usize>()
        );
        let mut locks: Vec<Lock> = Vec::new();
        let (mut loaded, mut skipped) = (0, 0);
        for node in campaign.areas() {
            let Ok(area) = load_area(&rm, &node.area, &node.environment) else {
                skipped += 1;
                continue;
            };
            loaded += 1;
            for p in &area.placeables {
                let blueprint = super::read_blueprint(&rm, &p.template_resref);
                let top = blueprint.as_ref().map(|b| b.top());
                let blueprint_int = |label: &str| top.as_ref().and_then(|t| field_int(t, label));
                let state = p.initial_state.or_else(|| blueprint_int("InitialState"));
                if state != Some(super::LOCKED_STATE) {
                    continue;
                }
                let level = p.fields.pick_lock.or_else(|| blueprint_int("PickLock"));
                let key_required = p
                    .fields
                    .key_required
                    .or_else(|| blueprint_int("KeyRequired"))
                    .unwrap_or(0)
                    != 0;
                let key_tag = top
                    .as_ref()
                    .and_then(|t| t.get_string("KeyName").ok().flatten())
                    .unwrap_or_default();
                let door = world
                    .spawn(
                        object_type::PLACEABLE,
                        &p.template_resref,
                        &p.tag,
                        Placement {
                            area: None,
                            position: [0.0; 3],
                            orientation: [0.0, 0.0, 0.0, 1.0],
                        },
                    )
                    .expect("the blueprint is in the install");
                {
                    let o = world.object_mut(door).expect("the lock");
                    o.overrides.placeable_fields = p.fields.clone();
                    if p.script.is_some() {
                        o.script = p.script.clone();
                    }
                }
                let script = p.script.clone().unwrap_or_default();
                let key_item = tags.get(&key_tag).filter(|_| !key_tag.is_empty()).cloned();
                let mut lock = Lock {
                    name: format!("{}:{}:{}", node.area, p.tag, p.template_resref),
                    script: script.clone(),
                    key_tag: key_tag.clone(),
                    key_item: key_item.clone(),
                    key_required,
                    level: level.unwrap_or(0),
                    by: String::new(),
                    errors: 0,
                    openers: state_setters
                        .iter()
                        .filter(|(_, strings)| strings.contains(&p.tag.to_ascii_lowercase()))
                        .map(|(name, _)| name.clone())
                        .collect(),
                };
                let errors_before = world.stats().errors.len();
                // The trials, in order of effort: (label, key, skill rank, Cunning).
                let mut trials: Vec<(String, bool, i32, f32)> =
                    vec![("open".into(), false, 0, 10.0)];
                if key_item.is_some() {
                    trials.push(("key".into(), true, 0, 10.0));
                }
                for rank in 1..=4 {
                    trials.push((format!("skill rank {rank}"), false, rank, 10.0));
                }
                trials.push(("skill beyond rank 4".into(), false, 4, 99.0));
                for (label, with_key, rank, cunning) in trials {
                    for ability in [4020, 100_001, 100_002, 100_003, 100_004] {
                        world.revoke_ability(hero, ability);
                    }
                    if rank > 0 {
                        world.grant_ability(hero, 4020);
                        world.grant_ability(hero, 100_000 + rank);
                    }
                    world
                        .rules
                        .set_base(hero, crate::rules::tables::CUNNING, cunning);
                    let key = key_item.as_ref().filter(|_| with_key).map(|resref| {
                        let item = world.create_item(hero, resref, "", 1).expect("the key");
                        assert!(world.put_in_backpack(item));
                        item
                    });
                    world.dispatched.clear();
                    world.set_placeable_state(door, super::LOCKED_STATE);
                    world.begin_placeable_use(door);
                    world.dispatch(Event::new(EventType::USE, hero, door));
                    for _ in 0..4 {
                        world.tick(0.05);
                    }
                    let opened = world
                        .dispatched
                        .iter()
                        .any(|&(to, ty)| to == door && ty == EventType::UNLOCKED)
                        || world.object(door).and_then(|o| o.overrides.placeable_state)
                            != Some(super::LOCKED_STATE);
                    if let Some(key) = key {
                        world.destroy_object(key);
                    }
                    if opened {
                        lock.by = label;
                        break;
                    }
                }
                lock.errors = world.stats().errors.len() - errors_before;
                world.destroy_object(door);
                locks.push(lock);
            }
        }

        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        for lock in &locks {
            let kind = if lock.by.is_empty() {
                let why = if !lock.openers.is_empty() {
                    "a plot script sets its state"
                } else if lock.script != "placeable_core" {
                    "its own script gates it"
                } else {
                    "sealed, no script names its tag"
                };
                let key = if lock.key_required && lock.key_item.is_none() {
                    " (key required, key item not in the install)"
                } else {
                    ""
                };
                format!("nothing by the engine path: {why}{key}")
            } else {
                lock.by.clone()
            };
            *kinds.entry(kind).or_default() += 1;
        }
        eprintln!(
            "LOCKS: {} locks in {loaded} base areas ({skipped} area nodes not in the base install); VM errors in {} locks",
            locks.len(),
            locks.iter().filter(|l| l.errors > 0).count()
        );
        for (kind, n) in &kinds {
            eprintln!("LOCKS kind: {n:5} {kind}");
        }
        // Rank 4 gives 40, so a lock at level L needs Cunning L - 30 at rank 4 (the script's score is Cunning - 10 plus 10 per rank).
        let mut beyond: BTreeMap<i32, usize> = BTreeMap::new();
        for lock in locks.iter().filter(|l| l.by == "skill beyond rank 4") {
            *beyond.entry(lock.level).or_default() += 1;
        }
        eprintln!("LOCKS skill beyond rank 4, lock level: count {beyond:?}");
        let keyed = locks.iter().filter(|l| !l.key_tag.is_empty());
        eprintln!(
            "LOCKS keyed: {} name a key tag, {} of those have the item in the install, {} require the key (KeyRequired)",
            keyed.clone().count(),
            keyed.filter(|l| l.key_item.is_some()).count(),
            locks.iter().filter(|l| l.key_required).count()
        );
        for lock in locks.iter().filter(|l| l.by.is_empty()) {
            eprintln!(
                "LOCKS fail: {} script={} level={} key_tag={:?} key_item={:?} key_required={} openers={:?}",
                lock.name,
                lock.script,
                lock.level,
                lock.key_tag,
                lock.key_item,
                lock.key_required,
                lock.openers
            );
        }
        assert!(!locks.is_empty());
        assert!(
            locks.iter().all(|l| l.errors == 0),
            "VM errors: {:?}",
            world.stats().errors
        );
    }

    /// Keyed doors whose own script gates them, each opened with its key once one flag of its plot is set: Orzammar's Carta
    /// door `orz400ip_carta_door` (key `orz410im_carta_key`, plot `8D4C4D7E55E249D69D7A28C0DD7D4BAC`) and the Alienage's
    /// hospice door `den300ip_to_hospice_front` (key `den300im_hospice_key`, plot `F1B440D354384FA8B8CADE77C2550355`).
    /// On USE (event 14) the script talks to the door's guard and stops, and forwards the event to `placeable_core` (whose
    /// key check unlocks) only when its plot flag reads true. The sweep's bare hero meets the guard; with the flag, the key
    /// opens the door.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_gated_keyed_door_opens_with_its_key_once_the_gate_flag_is_set() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let mut opens = |door_resref: &str, key_resref: &str, plot: &str, flag: Option<i64>| {
            let door = world
                .spawn(
                    object_type::PLACEABLE,
                    door_resref,
                    "",
                    Placement {
                        area: None,
                        position: [0.0; 3],
                        orientation: [0.0, 0.0, 0.0, 1.0],
                    },
                )
                .expect("the door");
            world.object_mut(door).expect("door").script = Some(door_resref.into());
            let key = world.create_item(hero, key_resref, "", 1).expect("the key");
            assert!(world.put_in_backpack(key));
            if let Some(flag) = flag {
                world.plot_flags_mut().set(plot, flag, true);
            }
            world.dispatched.clear();
            world.set_placeable_state(door, super::LOCKED_STATE);
            world.begin_placeable_use(door);
            world.dispatch(Event::new(EventType::USE, hero, door));
            for _ in 0..4 {
                world.tick(0.05);
            }
            let opened = world
                .dispatched
                .iter()
                .any(|&(to, ty)| to == door && ty == EventType::UNLOCKED);
            if let Some(flag) = flag {
                world.plot_flags_mut().set(plot, flag, false);
            }
            world.destroy_object(key);
            world.destroy_object(door);
            opened
        };
        for (door, key, plot) in [
            (
                "orz400ip_carta_door",
                "orz410im_carta_key",
                "8D4C4D7E55E249D69D7A28C0DD7D4BAC",
            ),
            (
                "den300ip_to_hospice_front",
                "den300im_hospice_key",
                "F1B440D354384FA8B8CADE77C2550355",
            ),
        ] {
            assert!(
                !opens(door, key, plot, None),
                "{door}: the guard's script answers first"
            );
            let gates: Vec<i64> = (0..40)
                .filter(|&f| opens(door, key, plot, Some(f)))
                .collect();
            eprintln!("LOCKS gate: {door} opens with its key once one of the plot's flags {gates:?} is set");
            assert!(
                !gates.is_empty(),
                "{door}: no flag of its plot opens the gate"
            );
        }
        assert!(
            world.stats().errors.is_empty(),
            "{:?}",
            world.stats().errors
        );
    }

    /// The compiled scripts that call `SetPlaceableState` (the routine that sets a placeable's state outright), each with its lower-cased string constants.
    fn state_setters(
        rm: &aurora::resman::ResMan,
        names: &[(String, u16)],
    ) -> Vec<(String, std::collections::HashSet<String>)> {
        let ncs = filetype::from_extension("ncs").expect("ncs");
        let mut out = Vec::new();
        for (name, _) in names.iter().filter(|(_, t)| *t == ncs) {
            let Ok(bytes) = rm.get(name, ncs) else {
                continue;
            };
            let text = nwscript::disasm::disassemble(&bytes);
            // The disassembler prints the routine's number (`SetPlaceableState` is 287), not its name.
            if !text.contains("routine=287 ") {
                continue;
            }
            let strings = text
                .lines()
                .filter_map(|l| l.split_once("CONST         string       \""))
                .filter_map(|(_, rest)| rest.strip_suffix('"'))
                .map(str::to_ascii_lowercase)
                .collect();
            out.push((name.clone(), strings));
        }
        out
    }
}
