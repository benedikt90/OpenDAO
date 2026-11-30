//! Turns an area into a renderable scene: rooms, placeables, creatures, waypoints and the skydome.
//!
//! Follows the C++ model choice:
//! - a placeable's model is the `ModelName` of its row in the placeables worksheet
//!   (`placeable_types`), found by the instance's `Appearance` (`src/engines/dragonage/placeable.cpp`);
//! - a creature's models and its idle are assembled in [`crate::creature_model`].
//!   The row’s `ModelScale*` scales animation displacements.

use dragonage::det::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use aurora::filetype;
use aurora::gda::Table;
use aurora::gff3::Gff3;
use aurora::resman::ResMan;
use dragonage::area::Area;
use dragonage::creature::Creature;
use dragonage::placeable::Placeable;
#[cfg(test)]
use dragonage::rules::items::slot::RANGED_AMMO;
use dragonage::script::funcs_m2da::{sheet_in, TwoDaRegistry};
use dragonage::world::World;
use glam::{Mat4, Vec3};
use render::anim_dragonage::AnimData;
use viewer::assets::{self, BuiltScene, SceneBuilder};
use viewer::scene::node_local;

use crate::creature_model::{self, CreatureModels, Tinted, WeaponPlacement};

/// Type ids of the blueprint files (`UTP `, `UTC `), as GFF3 file types.
const UTP_TYPE: u32 = u32::from_be_bytes(*b"UTP ");
const UTC_TYPE: u32 = u32::from_be_bytes(*b"UTC ");

/// Worksheet index of the placeables (`Placeables`), in `m2da_base`.
/// Half the edge of a waypoint marker, in metres.
const WAYPOINT_HALF_SIZE: f32 = 0.15;
/// The blueprint the hero is built from.
const HERO_BLUEPRINT: &str = "default_player";

/// Worksheets read on demand, by name or by the index of `m2da_base`.
pub struct Sheets<'a> {
    rm: &'a ResMan,
    worksheets: TwoDaRegistry,
    tables: HashMap<String, Option<Rc<Table>>>,
}

impl<'a> Sheets<'a> {
    pub fn new(rm: &'a ResMan) -> Self {
        Sheets {
            rm,
            worksheets: TwoDaRegistry::for_mount(rm),
            tables: HashMap::default(),
        }
    }

    /// The GDA resource `name`, read once.
    pub fn named(&mut self, name: &str) -> Option<Rc<Table>> {
        let rm = self.rm;
        self.tables
            .entry(name.to_ascii_lowercase())
            .or_insert_with(|| load_gda(rm, name).map(Rc::new))
            .clone()
    }

    /// The worksheet with index `id` (C++ `getMGDA`). `m2da_base` names it; a name ending in `_`
    /// is a table of the form `<name>base`, as in `anim_base` for `ANIM_`.
    pub fn by_id(&mut self, id: u32) -> Option<Rc<Table>> {
        if let Some(merged) = sheet_in(&mut self.worksheets, self.rm, id as i32, "") {
            return Some(merged);
        }
        // Unnamed archives can still supply the base worksheet through its resource hash.
        let worksheet = {
            let index = self.named("m2da_base")?;
            index
                .find_row("ID", &id.to_string())?
                .string("Worksheet")
                .to_owned()
        };
        let lower = worksheet.to_ascii_lowercase();
        let name = if lower.ends_with('_') {
            format!("{lower}base")
        } else {
            lower
        };
        self.named(&name)
    }
}

fn load_gda(rm: &ResMan, name: &str) -> Option<Table> {
    let gda = filetype::from_extension("gda")?;
    let bytes = rm.get(name, gda).ok()?;
    Table::from_gda(&bytes).ok()
}

/// The `Appearance` of a placeable's blueprint (UTP). The instance may override it, as in C++.
pub fn blueprint_placeable_appearance(rm: &ResMan, resref: &str) -> Option<u32> {
    placeable_appearance(&load_placeable_blueprint(rm, resref)?)
}

fn load_placeable_blueprint(rm: &ResMan, resref: &str) -> Option<Gff3> {
    let utp = filetype::from_extension("utp")?;
    let data = rm.get(resref, utp).ok()?;
    Gff3::parse_expecting(&data, UTP_TYPE).ok()
}

fn placeable_appearance(gff: &Gff3) -> Option<u32> {
    Placeable::from_gff3(&gff.top(), None).ok()?.appearance
}

/// The `AnimationState` of a placeable's blueprint (UTP): its state at the start, such as 2 for
/// an open door. 0 (the closed state) if the blueprint does not parse or has no such field, as
/// `GetPlaceableState` reads it.
pub fn blueprint_placeable_state(rm: &ResMan, resref: &str) -> i32 {
    load_placeable_blueprint(rm, resref)
        .as_ref()
        .map_or(0, placeable_state)
}

fn placeable_state(gff: &Gff3) -> i32 {
    let top = gff.top();
    match top.get_sint("AnimationState") {
        Ok(Some(v)) => v as i32,
        _ => top.get_uint("AnimationState").ok().flatten().unwrap_or(0) as i32,
    }
}

/// A blueprint may supply just the idle state when an instance already has an appearance.
struct PlaceableBlueprint {
    file: Option<Gff3>,
    appearance: Option<Option<u32>>,
}

impl PlaceableBlueprint {
    fn load(rm: &ResMan, resref: &str) -> Self {
        Self {
            file: load_placeable_blueprint(rm, resref),
            appearance: None,
        }
    }

    fn appearance(&mut self) -> Option<u32> {
        *self
            .appearance
            .get_or_insert_with(|| self.file.as_ref().and_then(placeable_appearance))
    }

    fn state(&self) -> i32 {
        self.file.as_ref().map_or(0, placeable_state)
    }
}

/// A creature's blueprint (UTC), read as a creature. Only its appearance is used here.
pub fn blueprint_creature(rm: &ResMan, resref: &str) -> Option<Creature> {
    let utc = filetype::from_extension("utc")?;
    let data = rm.get(resref, utc).ok()?;
    let gff = Gff3::parse_expecting(&data, UTC_TYPE).ok()?;
    Creature::from_gff3(&gff.top()).ok()
}

/// The dialogue of a creature's blueprint (its `DialogResRef`), if it has one. The instance's own
/// `DialogResRef` is usually empty, so this is where a creature's conversation comes from.
pub fn blueprint_conversation(rm: &ResMan, resref: &str) -> Option<String> {
    let utc = filetype::from_extension("utc")?;
    let data = rm.get(resref, utc).ok()?;
    let gff = Gff3::parse_expecting(&data, UTC_TYPE).ok()?;
    gff.top()
        .get_string("DialogResRef")
        .ok()
        .flatten()
        .filter(|s| !s.is_empty())
}

/// What an instance of the area is: an index into the area's list of its kind, or the hero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceKind {
    Waypoint(usize),
    Placeable(usize),
    Creature(usize),
    Hero,
    /// A member of the party other than the hero: an index of the followers given to
    /// [`build_instances`].
    Follower(usize),
}

/// An instance of the area as placed in its scene.
#[derive(Debug, Clone, PartialEq)]
pub struct Instance {
    pub kind: InstanceKind,
    /// The draws of the instance's models in the scene. Empty if none of them loaded.
    pub draws: Vec<usize>,
    /// The poses of its skinned models, as indices of `Scene::poses`.
    pub poses: Vec<usize>,
    /// The transform its models were placed with: its position and orientation.
    pub placement: Mat4,
    /// The draws of its weapons in the hand, and of the copies that hang sheathed on the back or
    /// hip. Both are among `draws`; a creature shows one set.
    pub wielded: Vec<usize>,
    pub sheathed: Vec<usize>,
    /// The hand slot of each weapon draw (both copies), for the decal of a weapon's own crust.
    pub weapon_slots: Vec<(usize, u32)>,
    /// The crust hooks of its weapons' models (see [`creature_model::WeaponHooks`]), with their hosts' poses.
    pub weapon_hooks: Vec<creature_model::WeaponHooks>,
    /// The creature’s appearance height, used by the exploration camera.
    pub height: Option<f32>,
    /// The animation trees of a creature.
    pub trees: creature_model::CreatureTrees,
}

/// An area's scene, and the instances placed in it.
pub struct AreaScene {
    pub built: BuiltScene,
    pub instances: Vec<Instance>,
    /// The draws of the models of each room, by its `EnvRoomID` (the rooms the fog of war fades).
    pub room_draws: Vec<(i32, Vec<usize>)>,
    /// Cutscene actor index and the draws of its static model in model space.
    pub cutscene_props: Vec<CutsceneProp>,
}

pub(crate) struct CutsceneProp {
    pub actor: usize,
    pub draws: Vec<(usize, Mat4)>,
    pub bowstring: Option<crate::bowstring::Bowstring>,
}

/// The blueprint of the player's hero, which the game starts with (`default_player.utc`).
pub fn hero_blueprint(rm: &ResMan) -> Option<Creature> {
    blueprint_creature(rm, HERO_BLUEPRINT)
}

/// The scene of `area`, without its instances (see [`build_instances`]).
pub fn build_area(rm: &ResMan, area: &Area) -> Result<BuiltScene> {
    build_instances(rm, area, None, &[]).map(|scene| scene.built)
}

/// The appearance rows scripts gave creatures (`SetAppearanceType`, which a shape change calls), by the instance
/// they are built for: they replace the creature's own appearance in its model. The play view builds the scene again
/// when they change (`Play::rebuild_party`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Appearances {
    pub hero: Option<i32>,
    /// By the index in the followers handed to [`build_instances`].
    pub followers: Vec<Option<i32>>,
    /// By the index in the area's creature list.
    pub creatures: HashMap<usize, i32>,
    /// The area creatures (by index) whose appearance has the decapitation flag: they are built without a head.
    pub decapitated: std::collections::HashSet<usize>,
}

/// The creature drawn with appearance row `row`: its `Appearance_Type` and `Appearance` both name it, and the model
/// is the row's (`creature_model::creature_models`).
fn with_appearance(creature: Creature, row: Option<i32>) -> Creature {
    let Some(row) = row.filter(|&row| row > 0) else {
        return creature;
    };
    let mut creature = creature;
    creature.appearance = Some(row as u32);
    if let Some(data) = creature.appearance_data.as_mut() {
        data.appearance_type = Some(i64::from(row));
    }
    creature
}

/// Build the scene of `area`: its environment layout, rooms, placeables, creatures and waypoints,
/// and the skydome if it has one. With a `hero`, the hero's models are placed too, at the origin
/// until the caller moves them. The skydome is a background draw, listed in
/// [`BuiltScene::backgrounds`].
pub fn build_instances(
    rm: &ResMan,
    area: &Area,
    hero: Option<&Creature>,
    followers: &[Creature],
) -> Result<AreaScene> {
    build_instances_as(rm, area, hero, followers, &Appearances::default(), None)
}

/// [`build_instances`] with the appearances and worn equipment of a running area.
pub fn build_instances_as(
    rm: &ResMan,
    area: &Area,
    hero: Option<&Creature>,
    followers: &[Creature],
    appearances: &Appearances,
    world: Option<&World>,
) -> Result<AreaScene> {
    build_instances_with_props(rm, area, hero, followers, appearances, world, [])
}

pub(crate) fn build_instances_with_props<'a>(
    rm: &ResMan,
    area: &Area,
    hero: Option<&Creature>,
    followers: &[Creature],
    appearances: &Appearances,
    world: Option<&World>,
    props: impl IntoIterator<Item = (usize, &'a str)>,
) -> Result<AreaScene> {
    let mut builder = SceneBuilder::new(rm);
    builder.environment(&area.environment);
    let mut sheets = Sheets::new(rm);
    let mut warnings = Vec::new();

    // The environment's own layout (`<environment>.rml`) holds the scenery of the whole area: the
    // water, the terrain-wide mountains and cliffs, and the distant castle. The ARL does not list it.
    // `room(environment)` also resolves `<environment>_0`. Some ARLs list that
    // exact layout as a room, in which case the room loop loads it with its own
    // handle. Do not load the same resource twice through the environment path.
    let near_layout = format!("{}_0", area.environment);
    let separately_listed = area.rooms.iter().any(|room| room.file.eq_ignore_ascii_case(&near_layout));
    match builder.room_excluding_layout(&area.environment, separately_listed.then_some(near_layout.as_str())) {
        Ok(_) => {}
        Err(e) => warnings.push(format!("environment {}: {e:#}", area.environment)),
    }

    let mut room_handles = Vec::new();
    for room in &area.rooms {
        if room.file.is_empty() {
            continue;
        }
        let first = builder.placement_count();
        let result = builder.room(&room.file);
        // A chunked environment lists its open terrain tiles here. They share the area's
        // lighting across tile boundaries, so only the authored room layouts use room fog.
        if let Some(id) = i32::try_from(room.id).ok().filter(|_| !area.chunked) {
            room_handles.push((id, first..builder.placement_count()));
        }
        match result {
            Ok(0) => warnings.push(format!("room {}: no layout", room.file)),
            Ok(_) => {}
            Err(e) => warnings.push(format!("room {}: {e:#}", room.file)),
        }
    }

    if !area.skydome.is_empty() {
        builder.background(&area.skydome, Mat4::IDENTITY);
    }

    // The models of each instance, as placement handles, until the scene is built.
    let mut pending: Vec<Pending> = Vec::new();

    let mut clips = Clips::default();
    let placeable_sets = crate::anim_events::PlaceableSets::default();
    let mut placeable_blueprints = HashMap::default();
    for (index, placeable) in area.placeables.iter().enumerate() {
        let transform = node_local(placeable.position, placeable.orientation);
        let resref = placeable.template_resref.as_str();
        let appearance = placeable.appearance.or_else(|| {
            placeable_blueprints
                .entry(resref)
                .or_insert_with(|| PlaceableBlueprint::load(rm, resref))
                .appearance()
        });
        match appearance.and_then(|id| placeable_sets.model(rm, id)) {
            Some(model) => {
                // A placeable with states (a door) is posed by the idle of its state, so its
                // nodes can move when the state changes (see `Play::animate_placeables`).
                let idle = appearance
                    .and_then(|a| placeable_sets.get(rm, a))
                    .and_then(|set| {
                        let state = placeable_blueprints
                            .entry(resref)
                            .or_insert_with(|| PlaceableBlueprint::load(rm, resref))
                            .state();
                        set.idle_ani(state)
                    })
                    .and_then(|ani| clips.get(rm, &ani, &mut warnings));
                let handle = builder.ambient_model(model, transform, idle);
                pending.push(Pending {
                    kind: InstanceKind::Placeable(index),
                    handles: vec![handle],
                    placement: transform,
                    weapons: Vec::new(),
                    weapon_hooks: Vec::new(),
                    height: None,
                    trees: Default::default(),
                });
            }
            None => warnings.push(format!("placeable {}: no model", placeable.tag)),
        }
    }
    drop(placeable_blueprints);

    let mut tinted = Tinted::default();
    let mut weapons = Vec::new();
    let mut creature_blueprints = HashMap::default();
    let placed_creatures: HashMap<_, _> = world
        .into_iter()
        .flat_map(World::area_instances)
        .filter_map(|id| Some((world?.object(id)?.are_index?, id)))
        .collect();
    for (index, creature) in area.creatures.iter().enumerate() {
        let mut creature = with_appearance(
            resolved_creature(rm, creature, &mut creature_blueprints),
            appearances.creatures.get(&index).copied(),
        );
        if let Some(world) = world {
            if let Some(&owner) = placed_creatures.get(&index) {
                creature.equipped = world.equipment_of(owner);
            }
        }
        if let Some(added) = add_creature(
            &mut builder,
            &mut sheets,
            &mut clips,
            &mut tinted,
            &mut weapons,
            &creature,
            appearances.decapitated.contains(&index),
            &mut warnings,
        ) {
            pending.push(added.pending(InstanceKind::Creature(index)));
        }
    }
    let at_origin = |c: Creature| Creature {
        position: [0.0; 3],
        orientation: [0.0, 0.0, 0.0, 1.0],
        ..c
    };
    let party = hero
        .map(|hero| {
            let mut creature = at_origin(hero.clone());
            if let Some(world) = world {
                if let Some(owner) = world.hero() {
                    // An empty live inventory also overrides the saved equipment.
                    creature.equipped = world.equipment_of(owner);
                }
            }
            (InstanceKind::Hero, with_appearance(creature, appearances.hero))
        })
        .into_iter()
        .chain(followers.iter().enumerate().map(|(i, c)| {
            let row = appearances.followers.get(i).copied().flatten();
            // Callers resolve the follower's blueprint and equipment before building the scene.
            (InstanceKind::Follower(i), with_appearance(at_origin(c.clone()), row))
        }));
    for (kind, member) in party {
        if let Some(added) = add_creature(
            &mut builder,
            &mut sheets,
            &mut clips,
            &mut tinted,
            &mut weapons,
            &member,
            false,
            &mut warnings,
        ) {
            pending.push(added.pending(kind));
        }
    }
    drop(creature_blueprints);

    for waypoint in &area.waypoints {
        builder.marker(Vec3::from(waypoint.position), WAYPOINT_HALF_SIZE);
    }
    // One more marker, a unit box at the origin: the area preview while an ability is aimed (`Play::aim_preview` scales
    // it to a slab and moves it under the pointer). It is the instance after the waypoints, with no object.
    builder.marker(Vec3::ZERO, 1.0);

    let props: Vec<_> = props.into_iter().map(|(actor, model)| {
        (actor, model, builder.model(model, Mat4::IDENTITY, None))
    }).collect();
    let mut built = build_environment(builder, rm, area, world)?;
    built.scene.colour_curve = viewer::assets::area_colour_curve(rm, &area.resref);
    built.warnings.splice(0..0, warnings);
    for (handles, tints, shape) in &tinted.heads {
        for &handle in handles {
            let draws = built.placed[handle].draws.clone();
            creature_model::apply_head_tints(&mut built.scene, draws, tints, rm);
            if let Some(shape) = shape {
                creature_model::apply_head_shape(&mut built.scene, &built.placed[handle], shape);
            }
        }
    }
    let mut cache = creature_model::ArmourCache::default();
    for (handle, tint) in &tinted.armour {
        let draws = built.placed[*handle].draws.clone();
        creature_model::apply_armour_tint(&mut built.scene, draws, tint, &mut cache, rm);
    }
    creature_model::tint_weapons(&mut built.scene, &built.placed, &weapons, &mut cache, rm);
    let bowstrings: HashMap<_, _> = weapons.iter().filter_map(|weapon| {
        let draws = built.placed[weapon.handle].draws.clone();
        let bind = weapon.placement * weapon.point.bind;
        let string = crate::bowstring::Bowstring::add(&mut built.scene, &weapon.model, draws, bind)?;
        Some((weapon.handle, string))
    }).collect();
    creature_model::pin_weapons(&mut built.scene, &built.placed, &weapons);

    let mut instances: Vec<Instance> = Vec::new();
    for index in 0..=area.waypoints.len() {
        let draws = built.markers.get(index).copied().into_iter().collect();
        instances.push(Instance {
            kind: InstanceKind::Waypoint(index),
            draws,
            poses: Vec::new(),
            placement: Mat4::IDENTITY,
            wielded: Vec::new(),
            sheathed: Vec::new(),
            weapon_slots: Vec::new(),
            weapon_hooks: Vec::new(),
            height: None,
            trees: Default::default(),
        });
    }
    for item in pending {
        let placed = item.handles.iter().map(|&h| &built.placed[h]);
        let draws = placed.clone().flat_map(|p| p.draws.clone()).collect();
        let poses = placed.filter_map(|p| p.pose).collect();
        let draws_of = |sheathed: bool| -> Vec<usize> {
            item.weapons
                .iter()
                .filter(|(_, s, slot)| *slot != dragonage::rules::items::slot::RANGED_AMMO && *s == sheathed)
                .flat_map(|&(h, _, _)| built.placed[h].draws.clone())
                .collect()
        };
        instances.push(Instance {
            kind: item.kind,
            draws,
            poses,
            placement: item.placement,
            wielded: draws_of(false),
            sheathed: draws_of(true),
            weapon_slots: item
                .weapons
                .iter()
                .flat_map(|&(h, _, slot)| built.placed[h].draws.clone().map(move |d| (d, slot)))
                .collect(),
            weapon_hooks: item
                .weapon_hooks
                .into_iter()
                .zip(&item.weapons)
                .map(|(mut hooks, &(handle, _, _))| {
                    hooks.pose = built.placed[hooks.host].pose;
                    hooks.bowstring = bowstrings.get(&handle).cloned();
                    hooks
                })
                .collect(),
            height: item.height,
            trees: item.trees,
        });
    }
    // The draws of each room's models, for the room fog of war (`Play::update_room_fog`)
    let room_draws = room_handles
        .into_iter()
        .map(|(id, handles)| {
            let draws = handles
                .flat_map(|h| built.placed[h].draws.clone())
                .collect();
            (id, draws)
        })
        .collect();
    let cutscene_props = props.into_iter().map(|(actor, model, handle)| {
        let range = built.placed[handle].draws.clone();
        let draws = range.clone()
            .map(|draw| (draw, built.scene.draws[draw].transform))
            .collect();
        let bowstring = crate::bowstring::Bowstring::add(&mut built.scene, model, range, Mat4::IDENTITY);
        CutsceneProp { actor, draws, bowstring }
    }).collect();
    Ok(AreaScene {
        built,
        instances,
        room_draws,
        cutscene_props,
    })
}

/// Determine outdoor exposure from the authored sky and the same static geometry used by
/// movement and acoustic probes. Preview scenes use the same lookup as live areas.
pub(crate) fn build_environment(
    builder: SceneBuilder<'_>,
    rm: &ResMan,
    area: &Area,
    world: Option<&World>,
) -> Result<BuiltScene> {
    use viewer::outdoors;
    use viewer::wind::{self, Wind};

    let detail = outdoors::detail_enabled();
    let water = outdoors::water_enabled();
    let outside = !area.skydome.is_empty();
    let wet = outside && viewer::wetness::enabled();
    if !wind::enabled() && !detail && !water && !wet {
        return builder.build();
    }
    if !outside && !water {
        return builder.build_with_wind(Some(Wind::CALM), &mut |_| true);
    }
    let existing = world.and_then(World::loaded_area_collision);
    let fallback = if existing.is_none() && (wind::enabled() || detail || water) {
        use dragonage::physics::{Collision, NavGrid};
        Collision::for_area(rm, area).ok().map(|mut collision| {
            if water {
                if let Some(grid) = aurora::filetype::from_extension("arl")
                    .and_then(|ty| rm.get(&area.environment, ty).ok())
                    .and_then(|raw| NavGrid::from_arl(&raw).ok().flatten())
                {
                    collision.set_terrain(&grid);
                }
            }
            collision
        })
    } else {
        None
    };
    let collision = existing.or(fallback.as_ref());
    let outdoor_wind = if outside { Wind::for_area(&area.environment) } else { Wind::CALM };
    let air = if detail { outdoor_wind.with_traveling_gusts() } else { outdoor_wind };
    let mut sheltered = |p: Vec3| !outside || collision.is_some_and(|c| c.shelters_from_wind(p.to_array()));
    let foliage_wind = (wind::enabled() || detail).then_some(air);
    let mut built = builder.build_with_wind(foliage_wind, &mut sheltered)?;
    let mut exposed = |p| !sheltered(p);
    let mut bed_at = |p: Vec3| {
        collision?.floor_height(p.x, p.y, p.z + 0.04)
    };
    let extent = area.minimap.map(|(min, max)| ([min[0], min[1]], [max[0], max[1]]))
        .filter(|(min, max)| min.iter().zip(max).all(|(a, b)| a.is_finite() && b.is_finite() && *a < *b));
    if wet {
        viewer::profile::time("rain shelter bake", || viewer::wetness::prepare(&mut built.scene, extent));
    }
    if water {
        let mut water_exposure = HashMap::default();
        viewer::profile::time("water depth bake", || {
            outdoors::prepare_water(&mut built.scene, air, extent, &mut bed_at, &mut |p| {
                // Cache the roof test in world space. Water depth is sampled more finely.
                let key = (p / 2.0).floor().as_ivec3();
                *water_exposure.entry(key).or_insert_with(|| exposed(p))
            });
        });
    }
    if outside && detail {
        let mut clear_floor = |p: Vec3| {
            // A raised stone or building surface can cover the underlying terrain geometry.
            collision.and_then(|c| {
                let origin = (p + Vec3::Z * 0.32).to_array();
                c.acoustic_surface(origin, [0.0, 0.0, -1.0], 0.50)
            }).is_none_or(|(distance, _)| distance > 0.18)
        };
        viewer::profile::time("ambient detail bake", || {
            let habitats = outdoors::prepare_cover(&mut built.scene, extent, &mut exposed, &mut clear_floor);
            outdoors::prepare_insects(&mut built.scene, habitats, &mut bed_at, &mut exposed);
        });
    }
    Ok(built)
}

/// An instance whose models are placed, until the scene is built.
struct Pending {
    kind: InstanceKind,
    handles: Vec<usize>,
    placement: Mat4,
    /// The handles of its weapons, whether each hangs sheathed, and its hand slot.
    weapons: Vec<(usize, bool, u32)>,
    weapon_hooks: Vec<creature_model::WeaponHooks>,
    height: Option<f32>,
    trees: creature_model::CreatureTrees,
}

/// What [`add_creature`] placed.
struct Added {
    handles: Vec<usize>,
    placement: Mat4,
    weapons: Vec<(usize, bool, u32)>,
    weapon_hooks: Vec<creature_model::WeaponHooks>,
    height: Option<f32>,
    trees: creature_model::CreatureTrees,
}

impl Added {
    fn pending(self, kind: InstanceKind) -> Pending {
        Pending {
            kind,
            handles: self.handles,
            placement: self.placement,
            weapons: self.weapons,
            weapon_hooks: self.weapon_hooks,
            height: self.height,
            trees: self.trees,
        }
    }
}

/// The creature with its blueprint's appearance, equipment and head morph, where the instance has
/// none. The instance's values override the blueprint's, field by field in C++; here a whole
/// appearance, equip list or head morph is taken from whichever has one.
fn resolved_creature<'a>(
    rm: &ResMan,
    creature: &'a Creature,
    blueprints: &mut HashMap<&'a str, Option<Creature>>,
) -> Creature {
    let blueprint = blueprints
        .entry(creature.template_resref.as_str())
        .or_insert_with_key(|resref| blueprint_creature(rm, resref))
        .as_ref();
    let mut creature = creature.clone();
    if let Some(blueprint) = blueprint {
        creature.appearance = creature.appearance.or(blueprint.appearance);
        if creature.equipped.is_empty() {
            creature.equipped.clone_from(&blueprint.equipped);
        }
        if creature.appearance_data.is_none() {
            creature.appearance_data.clone_from(&blueprint.appearance_data);
        } else if let (Some(data), Some(blueprint_data)) =
            (creature.appearance_data.as_mut(), blueprint.appearance_data.as_ref())
        {
            if data.head_morph.is_empty() {
                data.head_morph.clone_from(&blueprint_data.head_morph);
            }
        }
    }
    creature
}

#[cfg(test)]
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn area_archers_draw_the_quiver_of_their_generated_ammunition() {
    let install = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
    let campaigns = dragonage::campaigns::Campaigns::discover(&install);
    let campaign = campaigns.campaign(dragonage::chargen::MODULE_ORIGINS).unwrap();
    let (rm, names) = campaigns.mount(&install, campaign).unwrap();
    let rm = Arc::new(rm);
    let mut world = World::new(rm.clone());
    world.set_resource_names(&names);
    world.load_module(campaign).unwrap();
    let pc = world.create_fake_pc();
    world.enter_module(pc);
    let node = campaign.area_node("bed100ar_forest_clearing").unwrap();
    let area = dragonage::area::load_area(&rm, &node.area, &node.environment).unwrap();
    world.enter_area(&area).unwrap();
    let tamlen = world.objects_with_tag("bed100cr_tamlen")[0];
    let index = world.object(tamlen).unwrap().are_index.unwrap();

    let worn = world.equipment_of(tamlen);
    assert!(worn.iter().any(|item| item.slot == RANGED_AMMO && item.template_resref == "gen_im_arrow"));

    let built = build_instances_as(&rm, &area, None, &[], &Appearances::default(), Some(&world))
        .expect("Dalish scene built using the running world's equipment");
    let model = built
        .instances
        .iter()
        .find(|instance| matches!(instance.kind, InstanceKind::Creature(i) if i == index))
        .expect("Tamlen's rendered creature");
    assert!(model.weapon_slots.iter().any(|&(_, slot)| slot == RANGED_AMMO));
}

#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn room_fog_targets_rooms_but_not_terrain_chunks() {
    let install = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
    let campaigns = dragonage::campaigns::Campaigns::discover(&install);
    let campaign = campaigns.campaign(dragonage::chargen::MODULE_ORIGINS).unwrap();
    let (rm, _) = campaigns.mount(&install, campaign).unwrap();
    for (name, chunked) in [
        ("bed100ar_forest_clearing", true),
        ("bhm100ar_tower_level_1", false),
    ] {
        let node = campaign.area_node(name).unwrap();
        let area = dragonage::area::load_area(&rm, &node.area, &node.environment).unwrap();
        assert_eq!(area.chunked, chunked, "{name}");
        assert!(area.rooms.len() > 1, "{name}");
        let scene = build_instances(&rm, &area, None, &[]).unwrap();
        assert_eq!(scene.room_draws.is_empty(), chunked, "{name}");
        assert!(!scene.built.scene.draws.is_empty(), "{name}");
    }
}

/// The animations creatures are posed with, read once per name. A name that does not load is
/// reported once and then left out.
#[derive(Default)]
struct Clips {
    loaded: HashMap<String, Option<Arc<AnimData>>>,
}

impl Clips {
    fn get(
        &mut self,
        rm: &ResMan,
        name: &str,
        warnings: &mut Vec<String>,
    ) -> Option<Arc<AnimData>> {
        self.loaded
            .entry(name.to_owned())
            .or_insert_with(|| match assets::load_anim(rm, name) {
                Ok(clip) => Some(Arc::new(clip)),
                Err(e) => {
                    warnings.push(format!("animation {name}: {e:#}"));
                    None
                }
            })
            .clone()
    }
}

/// Whether the pose census is on (`ORIGINS_POSE_CENSUS`, pass 302): each creature the area builds
/// prints its idle, its clip and how many of its skeleton's bones the clip moves, and the play
/// layer prints each creature's poses at the frame the variable gives (see [`pose_census_frame`]).
pub fn pose_census_on() -> bool {
    std::env::var_os("ORIGINS_POSE_CENSUS").is_some()
}

/// The frame the play layer prints its pose census at: the number `ORIGINS_POSE_CENSUS` gives,
/// if it gives one.
pub fn pose_census_frame() -> Option<u64> {
    std::env::var("ORIGINS_POSE_CENSUS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
}

/// One census line of a creature the area builds: its tree, its idle and whether that clip loads,
/// and each of its models' skeleton with the bones the clip moves (`matched/total`).
fn build_census(
    rm: &ResMan,
    creature: &Creature,
    names: &[String],
    trees: &creature_model::CreatureTrees,
    idle: Option<&str>,
    clip: Option<&AnimData>,
) -> String {
    let clip_state = match (idle, clip) {
        (None, _) => "no idle".to_owned(),
        (Some(name), Some(_)) => format!("idle {name} loaded"),
        (Some(name), None) => match assets::load_anim(rm, name) {
            Err(e) => format!("idle {name} FAILED {e:#}"),
            Ok(_) => format!("idle {name} not loaded"),
        },
    };
    let models: Vec<String> = names
        .iter()
        .map(|name| match (assets::load_skeleton(rm, name), clip) {
            (Ok(Some(skeleton)), Some(clip)) => {
                let matched = skeleton
                    .nodes
                    .iter()
                    .filter(|n| clip.track(&n.name).is_some())
                    .count();
                format!("{name} {matched}/{}", skeleton.nodes.len())
            }
            (Ok(Some(skeleton)), None) => format!("{name} no clip, {} nodes", skeleton.nodes.len()),
            (Ok(None), _) => format!("{name} no skeleton"),
            (Err(e), _) => format!("{name} skeleton error {e:#}"),
        })
        .collect();
    format!(
        "[census] build {} ({}) tree {:?} {clip_state} models [{}]",
        creature.tag,
        creature.template_resref,
        trees.explore,
        models.join(", ")
    )
}

/// Place the models of a creature at its position and orientation,
/// posed by its idle. Returns the placement handles and the placement, or None if the
/// creature has no appearance. The head's tints are pushed to `tinted`, to be applied once the
/// scene is built (see [`creature_model::apply_head_tints`]). The weapons are placed after the
/// models and pushed to `weapons`, to be pinned once the scene is built (see
/// [`creature_model::pin_weapons`]). A weapon's handle is one of the returned handles.
#[allow(clippy::too_many_arguments)]
fn add_creature(
    builder: &mut SceneBuilder<'_>,
    sheets: &mut Sheets<'_>,
    clips: &mut Clips,
    tinted: &mut Tinted,
    weapons: &mut Vec<WeaponPlacement>,
    creature: &Creature,
    decapitated: bool,
    warnings: &mut Vec<String>,
) -> Option<Added> {
    let rm = sheets.rm;
    let Some(CreatureModels {
        names,
        scale,
        idle,
        tints,
        armour,
        shape,
        weapons: held,
        height,
        trees,
    }) = creature_model::creature_models(rm, sheets, creature, decapitated)
    else {
        warnings.push(format!("creature {}: no appearance", creature.tag));
        return None;
    };
    let placement = node_local(creature.position, creature.orientation);
    if crate::vfx_play::log_on() {
        // The models a creature is built from, and the crust hooks each one's skeleton has
        let hooks: Vec<String> = names
            .iter()
            .map(|name| {
                let count = viewer::assets::load_skeleton(rm, name)
                    .ok()
                    .flatten()
                    .map_or(0, |s| {
                        s.nodes
                            .iter()
                            .filter(|n| n.name.to_ascii_lowercase().starts_with("crusthook"))
                            .count()
                    });
                format!("{name} ({count} crust hooks)")
            })
            .collect();
        println!(
            "[vfx] creature {} models: {}",
            creature.tag,
            hooks.join(", ")
        );
    }
    let clip = idle
        .as_deref()
        .and_then(|name| clips.get(rm, name, warnings));
    if pose_census_on() {
        println!(
            "{}",
            build_census(
                rm,
                creature,
                &names,
                &trees,
                idle.as_deref(),
                clip.as_deref()
            )
        );
    }
    let mut handles: Vec<usize> = names
        .iter()
        .map(|name| {
            builder.model_with_animation_scale(name, placement, clip.clone(), scale.to_array())
        })
        .collect();
    if !tints.is_empty() || shape.is_some() {
        tinted.heads.push((handles.clone(), tints, shape));
    }
    tinted.armour.extend(
        armour
            .into_iter()
            .map(|(index, tint)| (handles[index], tint)),
    );
    let placed =
        creature_model::place_weapons(rm, builder, &names, &handles, placement, &held, warnings);
    handles.extend(placed.iter().map(|weapon| weapon.handle));
    let weapon_handles = placed
        .iter()
        .map(|w| (w.handle, w.sheathed, w.slot))
        .collect();
    let weapon_hooks = placed
        .iter()
        .map(|w| creature_model::weapon_hooks(rm, w))
        .collect();
    weapons.extend(placed);
    Some(Added {
        handles,
        placement,
        weapons: weapon_handles,
        weapon_hooks,
        height: Some(height),
        trees,
    })
}

#[cfg(test)]
mod local_light_room_survey {
    #[test]
    #[ignore = "needs DAO_PATH"]
    fn campaign_environment_fallback_overlap_census() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let campaigns = dragonage::campaigns::Campaigns::discover(&game);
        let campaign = campaigns.campaign("Single Player").unwrap();
        let (rm, _) = campaigns.mount(&game, campaign).unwrap();
        let environments: std::collections::BTreeSet<_> = campaign.areas().iter()
            .map(|n| n.environment.to_ascii_lowercase()).filter(|s| !s.is_empty()).collect();
        let mut overlap = Vec::new();
        let mut fallback_only = Vec::new();
        let mut failed = 0;
        for name in &environments {
            let Ok(area) = dragonage::area::load_environment(&rm, name) else { failed += 1; continue };
            let near = format!("{name}_0");
            if !rm.has(&near, aurora::filetype::from_extension("rml").unwrap()) { continue }
            if area.rooms.iter().any(|r| r.file.eq_ignore_ascii_case(&near)) {
                overlap.push(name.clone());
            } else {
                fallback_only.push(name.clone());
            }
        }
        eprintln!("{} environments, {} overlap, {} fallback-only, {} unavailable", environments.len(), overlap.len(), fallback_only.len(), failed);
        eprintln!("overlap {overlap:?} fallback-only {fallback_only:?}");
        assert!(overlap.contains(&"den020d".to_string()));
    }

    #[test]
    #[ignore = "needs DAO_PATH"]
    fn tavern_environment_room_identities() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&game).unwrap();
        let area = dragonage::area::load_environment(&rm, "den020d").unwrap();
        eprintln!("environment {} rooms {:?}", area.environment,
            area.rooms.iter().map(|r| (&r.file, r.id)).collect::<Vec<_>>());
        let near = format!("{}_0", area.environment);
        assert!(area.rooms.iter().any(|r| r.file == near));
        let mut fallback = viewer::assets::SceneBuilder::new(&rm);
        fallback.room(&area.environment).unwrap();
        let fallback_count = fallback.placement_count();
        let mut explicit = viewer::assets::SceneBuilder::new(&rm);
        explicit.room_excluding_layout(&area.environment, Some(&near)).unwrap();
        let env_only = explicit.placement_count();
        explicit.room(&near).unwrap();
        assert_eq!(explicit.placement_count(), fallback_count);
        assert!(explicit.placement_count() > env_only);
        let mut without_exclusion = viewer::assets::SceneBuilder::new(&rm);
        without_exclusion.room_excluding_layout(&area.environment, None).unwrap();
        assert_eq!(without_exclusion.placement_count(), fallback_count);
        eprintln!("environment-only {env_only}, resolved once {fallback_count}");
    }
}
