//! Sounds that come with animation: the footsteps of a walking creature and the impact of a weapon
//! that hits one. Also the animations of placeables (a door opening, see [`PlaceableSet`]).
//!
//! The rows and columns come from the install's tables. Footsteps are `sound_movement_footsteps`:
//! a surface (row) by creature size (column), each cell an FEV event path such as
//! `glo_fly_fs/humanoid/large/dirt`. Weapon impacts are `sound_weapon_hits`: a weapon (row) by the
//! surface or the target (column), each cell an FEV event path such as
//! `glo_fly_wep/weapon_impacts/sword/impact_materials/dirt`. The requests are queued on the world
//! ([`dragonage::world::World::push_sound_request`]) and played by [`crate::audio`] like the
//! scripts' own.
//!
//! The walk surface is the sound material of the floor under the feet: MMH field 6330 on the root
//! node of each model (`kGFF4MMHNodeSoundMaterial`), carried by the collision's floor (see
//! [`dragonage::physics::Collision::floor_material`]). Its value is the `ID` of
//! `sound_movement_footsteps`, so a footstep picks that row. Hits are not decoded per surface: every
//! hit uses the `Unknown` surface and the flesh column.
//! The weapon of a creature is read from its weapon style tree (see [`weapon_row`]), so a sword
//! and an axe hit alike, and so does every one-handed style.

use aurora::filetype;
use aurora::gda::{Row, Table};
use aurora::resman::ResMan;
use dragonage::det::HashMap;
use dragonage::game_state::SoundRequest;
use dragonage::placeable_state::StateTable;
use nwscript::ObjectId;
use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use crate::area_scene::Sheets;
use crate::creature_model::{self, CreatureTrees};

/// Worksheet index of the placeables (`placeable_types`), in `m2da_base` (see `area_scene`).
const WORKSHEET_PLACEABLES: u32 = 93;

/// The surface row every footstep and hit uses until the mesh's sound material is decoded.
const DEFAULT_SURFACE: &str = "Unknown";
/// The footstep column of a humanoid, and of other creatures, for a creature whose appearance row names none
/// (`apr_base` `Sound_Footstep_Type`, see [`dragonage::rules::tables::CreatureSounds`]).
pub const HUMANOID_STEPS: &str = "Humanoid_Large";
pub const CREATURE_STEPS: &str = "Creature_Large";
/// The column of a weapon hit on a creature's flesh.
const FLESH: &str = "Flesh";

/// The footstep and impact tables, read once.
#[derive(Default)]
pub struct Sounds {
    footsteps: Option<Table>,
    hits: Option<Table>,
    /// The attacker of each creature that was swung at, so the hit can name its weapon.
    attackers: Vec<(ObjectId, ObjectId)>,
}

/// The one cell of `sound_weapon_hits` whose event the install's bank lacks (see [`Sounds::hit`]).
const AXE_ON_STONE: &str = "glo_fly_wep/weapon_impacts/axe/impact_armor/stone_arm";

impl Sounds {
    pub fn soft_ground(&self, id: u32) -> bool {
        self.footsteps
            .as_ref()
            .and_then(|t| t.find_row("ID", &id.to_string()))
            .is_some_and(|row| {
                let label = row.string("Label").to_ascii_lowercase();
                [
                    "sand", "mud", "dirt", "snow", "grass", "soil", "earth", "gravel",
                ]
                .iter()
                .any(|s| label.contains(s))
            })
    }
    pub fn new(rm: &ResMan) -> Sounds {
        Sounds {
            footsteps: load(rm, "sound_movement_footsteps"),
            hits: load(rm, "sound_weapon_hits"),
            attackers: Vec::new(),
        }
    }

    /// The footstep of creature `source`, in the column `column` of `sound_movement_footsteps` (the appearance's
    /// `Sound_Footstep_Type`, or [`HUMANOID_STEPS`] and [`CREATURE_STEPS`]), on a floor of sound material `material`
    /// (the `ID` of `sound_movement_footsteps`, see [`dragonage::physics::Collision::floor_material`]).
    /// A material with no row (13 in the install) plays the `Unknown` row.
    pub fn footstep(&self, source: ObjectId, column: &str, material: u32) -> Option<SoundRequest> {
        let table = self.footsteps.as_ref()?;
        let row = table
            .find_row("ID", &material.to_string())
            .or_else(|| table.find_row("Label", DEFAULT_SURFACE))?;
        cell(&row, column, source)
    }

    /// Note that `attacker` swung at `target`, so that the hit on `target` names its weapon.
    pub fn swing(&mut self, attacker: ObjectId, target: ObjectId) {
        match self.attackers.iter_mut().find(|(t, _)| *t == target) {
            Some(entry) => entry.1 = attacker,
            None => {
                if self.attackers.len() >= 64 {
                    self.attackers.remove(0);
                }
                self.attackers.push((target, attacker));
            }
        }
    }

    /// The attacker of the last swing at `target`, if one was noted.
    pub fn attacker_of(&self, target: ObjectId) -> Option<ObjectId> {
        self.attackers
            .iter()
            .find(|(t, _)| *t == target)
            .map(|(_, a)| *a)
    }

    /// The impact of a weapon of style `weapon` (a row label of `sound_weapon_hits`, see
    /// [`weapon_row`]) that lands on `target`, played at the target. `column` is what the blow lands on (the target's
    /// `Sound_Default_Armor` label, [`dragonage::rules::tables::CreatureSounds::armor`]); a cell it leaves empty falls
    /// back to the flesh column, then the `Unknown` one.
    pub fn hit(&self, weapon: &str, column: &str, target: ObjectId) -> Option<SoundRequest> {
        let table = self.hits.as_ref()?;
        let row = table.find_row("Label", weapon)?;
        // The bank holds no `axe/impact_armor/stone_arm` event (the Stone_Golem column of the Axe row; the FEV has it for the
        // sword, the blunt weapon, the dagger and the large claws): the sword's plays instead (pass 737, GUESSED)
        if row.string(column) == AXE_ON_STONE {
            return cell(&table.find_row("Label", "Sword")?, column, target);
        }
        cell(&row, column, target)
            .or_else(|| cell(&row, FLESH, target))
            .or_else(|| cell(&row, DEFAULT_SURFACE, target))
    }
}

/// The row of `sound_weapon_hits` a creature's weapon style plays, from its animation tree: the
/// one-handed and two-handed sword trees (`ow`, `ws`, `tw`) play the sword, the dual wield (`dw`)
/// the dagger, the bows (`bow`, `cbow`) the arrow, the staff its staff. A creature with no weapon
/// style is bare-handed. (Inferred from the trees, see [`crate::creature_model::weapon_tree`].)
pub fn weapon_row(trees: &CreatureTrees) -> &'static str {
    match trees.weapon.as_deref() {
        Some("ow" | "ws" | "tw") => "Sword",
        Some("dw") => "Dagger",
        Some("bow" | "cbow") => "Arrow",
        Some("staff") => "Staff",
        _ => "BareHands",
    }
}

/// The `sound_weapon_hits` row of a blow: the weapon's, or with no weapon in hand the attacker's `Sound_Unarmed` label
/// (`BareHands` for a person, `Claws` for a wolf, `Rock` for an ogre, `Golem-Barehands`; the exe's event builder,
/// `0x5b8c60` case 4, takes the row from the item material, and the table's labels are the materials' labels).
/// `unarmed` empty (no appearance row) keeps the bare-handed row. `weapons_disabled` is the attacker's appearance
/// `Disabled_Weapon_Sounds`: the animals, golems and monsters blow with their own row even when a weapon is in hand
/// (pass 700, the column's meaning inferred from its name and the rows that carry it).
pub fn blow_row<'a>(weapon: &'a str, unarmed: &'a str, weapons_disabled: bool) -> &'a str {
    if (weapon == "BareHands" || weapons_disabled) && !unarmed.is_empty() {
        unarmed
    } else {
        weapon
    }
}

/// The request that plays a cell's event at `source`, None for an empty cell (`****`).
fn cell(row: &aurora::gda::Row<'_>, column: &str, source: ObjectId) -> Option<SoundRequest> {
    let sound = row.string(column);
    (!sound.is_empty()).then(|| SoundRequest::Play {
        source,
        sound: sound.to_owned(),
    })
}

/// The footstep surface of a creature after one more floor query (question 60, `DAOrigins.exe`). The creature keeps a
/// surface byte (`creature+0xb6c`; its low nibble is the `ID` row of `sound_movement_footsteps`, `0x6a0590`, read by the
/// footstep event builder `0x6aaaa0`). The per-frame move update `0x6aa4d0` stores what the physics query
/// (`0xa46870`) finds under the feet only when the query hits, so a floor with no collision shape keeps the last
/// surface; the placement routine `0x6b5ef0` stores the query's byte unconditionally (0 on a miss), and the byte is 0 from
/// the creature's construction (`0x6b4143`), the `Unknown` row. A hit with no material is a 0 and is stored.
pub fn sticky_surface(last: u32, found: Option<u32>) -> u32 {
    found.map_or(last, |material| material & 0xf)
}

/// Seconds between two footstep sounds of one gait (`0x6b6290` case 0xd, pass 656: the animation event handler plays
/// a walk's footstep only when the tick count is more than 0x230 ms past the creature's last walk footstep that played
/// (`+0x940`), a run's against its own stamp (`+0x944`); the stamp is written only when the sound was made). Stride
/// events are faster than that at a run, so the exe drops every other one.
pub const FOOTSTEP_INTERVAL: f32 = 0.56;

/// Whether a footstep at play time `now` sounds, given the time of the last one of the gait that did (None: none yet).
pub fn footstep_due(last: Option<f32>, now: f32) -> bool {
    last.is_none_or(|last| now - last > FOOTSTEP_INTERVAL)
}

/// Footsteps in the distance travelled: one per half stride (each foot takes a stride's half), as
/// `count` in `[before, after)`. Returns how many footsteps fall in the move.
pub fn footfalls(before: f32, after: f32, stride: f32) -> u32 {
    if stride <= 0.0 || after <= before {
        return 0;
    }
    let half = stride / 2.0;
    ((after / half).floor() - (before / half).floor()).max(0.0) as u32
}

/// Count authored contacts crossed by an unwrapped animation clock, including loop boundaries.
pub fn clip_contacts(before: f32, after: f32, duration: f32, contacts: &[f32]) -> u32 {
    if duration <= 0.0 || after <= before {
        return 0;
    }
    contacts.iter().filter(|&&t| t >= 0.0 && t < duration).map(|&t| {
        (((after - t) / duration).floor() - ((before - t) / duration).floor()).max(0.0) as u32
    }).sum()
}

/// The animations of one kind of placeable: its state table (`StateController` of
/// `placeable_types`, such as `StateCnt_Door`), its animation tree (`BlendTree`, such as
/// `PRB_door.anb`) and the names of `anim_placeables`.
///
/// A state's animation is an `AnimName` of `anim_placeables` (`door_open`). The tree names the ani
/// file of each state (`door_open` is `ip_door.open.ani`), so a change plays the transition's ani,
/// then the idle's ani of the new state.
/// Whether a state's label lets the way through a door: `Open`, a second open state such as `Open_2` (the
/// Howe door's state 4 in `StateCnt_Door` is `Open_2`, set by the scene's script), or a broken door, `Dead`
/// or `Dead_2` (the Fade golem door's bash sets 3 or 5, `cir000ip_fade_golem_door` on 50006). Guessed from
/// the labels; the exe's walkability of such a state is not read.
pub fn is_open_label(label: &str) -> bool {
    let lower = label.to_ascii_lowercase();
    ["open", "dead"].iter().any(|base| {
        lower == *base
            || lower
                .strip_prefix(base)
                .and_then(|rest| rest.strip_prefix('_'))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

pub struct PlaceableSet {
    states: StateTable,
    /// Whether the kind is a door (`StateCnt_Door`).
    door: bool,
    /// The tree's states that have an ani, by lower-case state name.
    anis: HashMap<String, String>,
    names: Rc<Table>,
}

impl PlaceableSet {
    /// Whether the kind is a door (`StateCnt_Door`).
    pub fn is_door(&self) -> bool {
        self.door
    }

    /// Whether the placeable is a door in state `state` that is open (its state's label is an open
    /// label, see [`is_open_label`]). An open door lets walking and sight through, see
    /// `Play::set_placeable_boxes`.
    pub fn is_open_door(&self, state: i32) -> bool {
        self.door
            && self
                .states
                .label(state)
                .is_some_and(|label| is_open_label(&label))
    }

    /// The ani of the transition of a change from state `from` to state `to`, if the kind has one.
    pub fn transition_ani(&self, from: i32, to: i32) -> Option<String> {
        self.ani(self.states.animation(from, to)?)
    }

    /// The ani of the idle of state `state`: the pose the placeable holds in that state.
    pub fn idle_ani(&self, state: i32) -> Option<String> {
        self.ani(self.states.idle(state)?)
    }

    /// The ani of the `anim_placeables` row `id`, through its `AnimName`.
    fn ani(&self, id: i32) -> Option<String> {
        let row = self.names.find_row("ID", &id.to_string())?;
        let name = row.string("AnimName").to_ascii_lowercase();
        self.anis.get(&name).cloned()
    }
}

/// Animation resources shared by placeables from the same immutable game mount.
#[derive(Default)]
pub struct PlaceableSets {
    appearances: OnceCell<Option<Rc<Table>>>,
    names: OnceCell<Option<Rc<Table>>>,
    sets: RefCell<HashMap<u32, Option<Rc<PlaceableSet>>>>,
}

impl PlaceableSets {
    fn row(&self, rm: &ResMan, appearance: u32) -> Option<Row<'_>> {
        let table = self
            .appearances
            .get_or_init(|| Sheets::new(rm).by_id(WORKSHEET_PLACEABLES))
            .as_ref()?;
        table.row(table.row_for_numeric_id(i32::try_from(appearance).ok()?)?)
    }

    pub fn model(&self, rm: &ResMan, appearance: u32) -> Option<&str> {
        let name = self.row(rm, appearance)?.string("ModelName");
        (!name.is_empty()).then_some(name)
    }

    pub fn get(&self, rm: &ResMan, appearance: u32) -> Option<Rc<PlaceableSet>> {
        let mut sets = self.sets.borrow_mut();
        sets.entry(appearance)
            .or_insert_with(|| self.load_set(rm, appearance).map(Rc::new))
            .clone()
    }

    fn load_set(&self, rm: &ResMan, appearance: u32) -> Option<PlaceableSet> {
        let row = self.row(rm, appearance)?;
        let controller = row.string("StateController");
        let tree = row.string("BlendTree");
        if controller.is_empty() || tree.is_empty() {
            return None;
        }
        Some(PlaceableSet {
            states: StateTable::load(rm, controller)?,
            door: controller.eq_ignore_ascii_case("StateCnt_Door"),
            anis: creature_model::anb_states(rm, tree)?,
            names: self
                .names
                .get_or_init(|| load(rm, "anim_placeables").map(Rc::new))
                .clone()?,
        })
    }
}

#[cfg(test)]
pub fn placeable_set(rm: &ResMan, appearance: u32) -> Option<Rc<PlaceableSet>> {
    PlaceableSets::default().get(rm, appearance)
}

fn load(rm: &ResMan, name: &str) -> Option<Table> {
    let ty = filetype::from_extension("gda")?;
    let data = rm.get(name, ty).ok()?;
    Table::from_gda(&data).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real data: a large door's state changes play its transition ani, then the idle ani of the
    /// new state. A placeable with no animation tree (an area transition) has no set.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn door_anis_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let door = placeable_set(&rm, 7).expect("the large door has a set");
        assert_eq!(
            door.transition_ani(0, 2).as_deref(),
            Some("ip_door.closetoopen.ani")
        );
        assert_eq!(door.idle_ani(2).as_deref(), Some("ip_door.open.ani"));
        assert_eq!(
            door.transition_ani(2, 0).as_deref(),
            Some("ip_door.opentoclose.ani")
        );
        assert_eq!(door.idle_ani(0).as_deref(), Some("ip_door.closed.ani"));
        assert!(placeable_set(&rm, 216).is_none());
    }

    /// Real data: the Fade's golem door (appearance 93) is a door; the golem's bash (`cir000ip_fade_golem_door`
    /// on 50006) puts it in state 3 or 5, which must not block the way.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_golem_doors_bashed_states_are_open() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let door = placeable_set(&rm, 93).expect("the golem door has a set");
        assert!(
            door.is_open_door(3) && door.is_open_door(5),
            "Dead and Dead_2"
        );
        assert!(!door.is_open_door(1), "Closed_Locked");
    }

    #[test]
    #[ignore = "compares cached placeable models and animation states against installed campaign data"]
    fn placed_models_and_door_animations_survive_cache_reuse() {
        use crate::area_scene::blueprint_placeable_appearance;
        use dragonage::{area::load_area, campaigns::Campaigns};
        use std::{path::PathBuf, time::Instant};

        let path = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let campaigns = Campaigns::discover(&path);
        let campaign = campaigns.campaign("Single Player").unwrap();
        let (rm, _) = campaigns.mount(&path, campaign).unwrap();
        for area in [
            "bhn100ar_castle_cousland",
            "den360ar_slaver_compound",
            "bhm700ar_tower_basement",
            "shl100ar_honnleath",
        ] {
            let node = campaign.area_node(area).unwrap();
            let area_data = load_area(&rm, &node.area, &node.environment).unwrap();
            let appearances: Vec<_> = area_data
                .placeables
                .iter()
                .filter_map(|p| {
                    p.appearance
                        .or_else(|| blueprint_placeable_appearance(&rm, &p.template_resref))
                })
                .collect();
            assert!(!appearances.is_empty());
            let mut expected = None;
            for (i, cached) in [false, true, true, false, false, true, true, false]
                .into_iter()
                .enumerate()
            {
                let sets = PlaceableSets::default();
                let start = Instant::now();
                let mut results = Vec::new();
                for &id in &appearances {
                    let (model, set) = if cached {
                        (sets.model(&rm, id).map(str::to_owned), sets.get(&rm, id))
                    } else {
                        // Old loading path: one merged worksheet per model lookup and a fresh
                        // worksheet, state controller, tree and name table per animation lookup.
                        let model = Sheets::new(&rm)
                            .by_id(WORKSHEET_PLACEABLES)
                            .and_then(|t| {
                                t.find_row("ID", &id.to_string())
                                    .map(|r| r.string("ModelName").to_owned())
                            })
                            .filter(|name| !name.is_empty());
                        (
                            model,
                            PlaceableSets::default().load_set(&rm, id).map(Rc::new),
                        )
                    };
                    results.push((
                        model,
                        set.map(|s| {
                            (
                                s.is_door(),
                                s.idle_ani(0),
                                s.transition_ani(0, 1),
                                s.is_open_door(0),
                                s.is_open_door(1),
                            )
                        }),
                    ));
                }
                let micros = start.elapsed().as_micros();
                assert_eq!(expected.get_or_insert_with(|| results.clone()), &results);
                println!(
                    "placeable-sets {area} {i} {cached} {} {micros}",
                    appearances.len()
                );
            }
        }
    }

    #[test]
    fn footfalls_per_half_stride() {
        // Walking 1.4 m (one stride) is two footsteps, however it is split
        assert_eq!(footfalls(0.0, 1.4, 1.4), 2);
        assert_eq!(footfalls(0.5, 1.2, 1.4), 1);
        // 0.7 m is a half stride: a step at 0.7 m is the first of the move
        assert_eq!(footfalls(0.6, 0.7, 1.4), 1);
        assert_eq!(footfalls(0.6, 0.65, 1.4), 0);
        assert_eq!(footfalls(1.0, 1.0, 1.4), 0);
        assert_eq!(footfalls(0.0, 1.0, 0.0), 0);
    }

    #[test]
    fn weapon_rows_follow_the_style() {
        let trees = |weapon: Option<&str>| CreatureTrees {
            weapon: weapon.map(str::to_owned),
            ..CreatureTrees::default()
        };
        assert_eq!(weapon_row(&trees(Some("ow"))), "Sword");
        assert_eq!(weapon_row(&trees(Some("dw"))), "Dagger");
        assert_eq!(weapon_row(&trees(Some("cbow"))), "Arrow");
        assert_eq!(weapon_row(&trees(None)), "BareHands");
    }

    #[test]
    fn a_creature_with_no_weapon_hits_with_its_appearances_unarmed_row() {
        assert_eq!(blow_row("Sword", "Claws", false), "Sword");
        assert_eq!(blow_row("BareHands", "Claws", false), "Claws");
        assert_eq!(blow_row("BareHands", "", false), "BareHands");
        // A creature whose appearance disables weapon sounds blows with its own row whatever it wields
        assert_eq!(blow_row("Sword", "Rock", true), "Rock");
        assert_eq!(blow_row("Sword", "", true), "Sword");
    }

    #[test]
    fn swings_are_remembered_per_target() {
        let mut sounds = Sounds::default();
        let (a, b, c) = (ObjectId(1), ObjectId(2), ObjectId(3));
        sounds.swing(a, c);
        sounds.swing(b, c);
        assert_eq!(sounds.attacker_of(c), Some(b));
        assert_eq!(sounds.attacker_of(a), None);
    }

    /// Real data: a footstep takes the row of the floor's material (the table's `ID`): stone, carpet
    /// and wood name their own events; material 13 has no row and plays the `Unknown` one.
    #[test]
    fn a_floor_with_no_material_keeps_the_last_surface() {
        // A creature starts on row 0 (Unknown), takes the floor it finds, keeps it over a miss and takes a 0 hit.
        let mut surface = 0;
        for (found, expected) in [
            (None, 0),
            (Some(5), 5),
            (None, 5),
            (Some(0), 0),
            (Some(0x1f), 0xf),
        ] {
            surface = super::sticky_surface(surface, found);
            assert_eq!(surface, expected);
        }
    }

    #[test]
    fn a_gait_sounds_one_footstep_per_560_ms() {
        // A run's strides come every 0.35 s: the exe plays the first, drops the next, plays the third.
        let mut last = None;
        let mut played = Vec::new();
        for k in 0..6 {
            let now = k as f32 * 0.35;
            if super::footstep_due(last, now) {
                last = Some(now);
                played.push(k);
            }
        }
        assert_eq!(played, [0, 2, 4]);
        // The exe's compare is strict: exactly 0x230 ms later does not sound.
        assert!(!super::footstep_due(
            Some(1.0),
            1.0 + super::FOOTSTEP_INTERVAL
        ));
    }

    #[test]
    fn contacts_follow_the_animation_clock_across_loops() {
        let contacts = [0.30, 0.90];
        assert_eq!(super::clip_contacts(0.0, 0.29, 1.16667, &contacts), 0);
        assert_eq!(super::clip_contacts(0.29, 0.31, 1.16667, &contacts), 1);
        assert_eq!(super::clip_contacts(0.31, 1.47, 1.16667, &contacts), 2);
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn footstep_follows_the_floor_material() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = index_dao_with_names(&game).expect("index the install");
        let sounds = Sounds::new(&rm);
        let source = ObjectId(7);
        let sound_of = |material: u32| match sounds.footstep(source, HUMANOID_STEPS, material) {
            Some(SoundRequest::Play { sound, .. }) => sound,
            _ => panic!("no footstep for material {material}"),
        };
        assert_eq!(sound_of(5), "glo_fly_fs/humanoid/large/stone");
        assert_eq!(sound_of(15), "glo_fly_fs/humanoid/large/carpet");
        assert_eq!(sound_of(12), "glo_fly_fs/humanoid/large/wood");
        assert_eq!(sound_of(13), "glo_fly_fs/humanoid/large/dirt");
        // Creatures of other sizes take their own column
        let Some(SoundRequest::Play { sound, .. }) = sounds.footstep(source, CREATURE_STEPS, 5)
        else {
            panic!("no creature footstep");
        };
        assert_eq!(sound, "glo_fly_fs/creature/large/stone");
    }

    /// Real data: the footstep and hit events the tables name resolve to FEV events of the
    /// install, so the audio plays them.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn footsteps_and_hits_resolve_on_real_data() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        use crate::audio::SoundIndex;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let index = SoundIndex::build(&rm, &names);
        let sounds = Sounds::new(&rm);
        let source = ObjectId(7);

        let step = sounds
            .footstep(source, HUMANOID_STEPS, 0)
            .expect("a humanoid footstep");
        let SoundRequest::Play { sound, .. } = step else {
            panic!("a footstep is a Play request");
        };
        assert_eq!(sound, "glo_fly_fs/humanoid/large/dirt");
        assert!(index.resolve(&sound).is_some(), "{sound} does not resolve");

        // Every material with a row has a footstep event that resolves, except water (7 Puddle, 8
        // Water): `glo_fly_fs` has no water event, so the table's water cells name nothing in the
        // install and play nothing. 13 has no row.
        for material in [0, 1, 2, 3, 4, 5, 6, 9, 10, 11, 12, 14, 15] {
            let Some(SoundRequest::Play { sound, .. }) =
                sounds.footstep(source, HUMANOID_STEPS, material)
            else {
                panic!("no footstep for material {material}");
            };
            assert!(index.resolve(&sound).is_some(), "{sound} does not resolve");
        }

        // Pass 666: every `Sound_Footstep_Type` and `Sound_Default_Armor` / `Sound_Unarmed` the appearance table names is
        // a column or row of these tables, and plays an event that resolves
        for column in [
            "Humanoid_Small",
            "Creature_Small",
            "Creature_Giant",
            "Spider",
            "Stone_golem",
            "Sylvan",
        ] {
            let Some(SoundRequest::Play { sound, .. }) = sounds.footstep(source, column, 5) else {
                panic!("no footstep in column {column}");
            };
            eprintln!("{column}: {sound}");
            assert!(index.resolve(&sound).is_some(), "{sound} does not resolve");
        }
        for (weapon, column) in [
            ("Sword", "Armor-cloth"),
            ("Sword", "Fur"),
            ("Claws", "Flesh"),
            ("Rock", "Armor-chain"),
            ("Golem-Barehands", "Stone_Golem"),
        ] {
            let Some(SoundRequest::Play { sound, .. }) = sounds.hit(weapon, column, source) else {
                panic!("no impact for {weapon} on {column}");
            };
            eprintln!("{weapon} on {column}: {sound}");
            assert!(index.resolve(&sound).is_some(), "{sound} does not resolve");
        }

        // The staff has no impact sounds in the table (its row is empty), so it plays none
        assert!(sounds.hit("Staff", FLESH, source).is_none());
        for weapon in ["Sword", "Dagger", "Arrow", "BareHands"] {
            let Some(SoundRequest::Play { source: at, sound }) = sounds.hit(weapon, FLESH, source)
            else {
                panic!("no impact for {weapon}");
            };
            assert_eq!(at, source);
            eprintln!("{weapon}: {sound}");
            assert!(index.resolve(&sound).is_some(), "{sound} does not resolve");
        }
    }
}
