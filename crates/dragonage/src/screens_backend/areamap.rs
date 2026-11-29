//! The area map's data (`map.gfx`, opened with M). The movie reads the area's name and resref, its map
//! texture (`Area.Minimap`, the same `<environment>_mmap_ph` the minimap shows), the world bounds of the map
//! (`Area.MinimapLeft`, `.MinimapBottom`, `.MinimapRight`, `.MinimapTop`: WorldBoundsMin is (Left, Bottom) and
//! WorldBoundsMax (Right, Top), as in the minimap) and the part of the texture the map covers
//! (`Area.MinimapWidth`/`.MinimapHeight`, see `HudArea::map_used`). Its creatures come from the
//! `SharedLibrary.SharedMap` batch, which `origins_engine::minimap_feed` fills.
//!
//! The map and minimap use a shared marker list. Only the full map filters
//! its markers by the current area's exploration (`SharedMap.ApplyMask`).

use crate::hud_backend::HudArea;
use crate::world::World;
use flash::avm::HostValue;
use nwscript::ObjectId;

/// The list of the plot givers the map pins (`Journal.PlotGivers.<i>`).
pub const PLOT_GIVERS: &str = "Journal.PlotGivers";
/// The marker index limit used by the feed when removing stale attributes.
pub const MAX_PINS: usize = 64;

/// `Area.Name`: the area's name.
pub const NAME: &str = "Area.Name";
/// `Area.ResRef`: the area's resref.
pub const RESREF: &str = "Area.ResRef";
/// `Area.Minimap`: the map texture's name, when the install has one.
pub const MINIMAP: &str = "Area.Minimap";

/// The creatures within this many metres of the leader get tooltip tokens on the area map.
const TIP_RADIUS: f32 = 100.0;

/// What the area map's creature dots read for their tooltip (`CreatureMapIcon`, `map.gfx`): per creature
/// `Objects.<id>.IsInParty`, `.Name`, `.Attributes.15.Total` (the level) and `.Rank`, the party's `Party.SurvivalSkill`
/// (the party’s highest Survival rank, 0 to 4), and where the camera looks (`GameModeExplore.CameraPivotPositionX` / `Y`, the
/// world position the large map centres on: the leader's, the camera follows it). `.Stats.RaceName` is not fed (the
/// race's name text is not located yet). The movie's use of `SurvivalSkill` is GUESSED from its token name.
pub fn creature_tip_values(world: &mut World, leader: ObjectId) -> Vec<(String, HostValue)> {
    let number = |v: f64| HostValue::Number(v);
    let here = world.object(leader).map_or([0.0; 3], |o| o.position);
    let party = world.party_members();
    let mut out = vec![
        (
            "Party.SurvivalSkill".to_string(),
            number(world.party_survival_rank() as f64),
        ),
        (
            "GameModeExplore.CameraPivotPositionX".to_string(),
            number(f64::from(here[0])),
        ),
        (
            "GameModeExplore.CameraPivotPositionY".to_string(),
            number(f64::from(here[1])),
        ),
    ];
    for id in world.area_instances() {
        let near = world.object(id).is_some_and(|o| {
            o.object_type & crate::world::object_type::CREATURE != 0
                && (o.position[0] - here[0]).hypot(o.position[1] - here[1]) < TIP_RADIUS
        });
        if !near {
            continue;
        }
        let base = format!("Objects.{}", id.0);
        out.push((
            format!("{base}.IsInParty"),
            HostValue::Boolean(party.contains(&id)),
        ));
        out.push((
            format!("{base}.Name"),
            HostValue::String(world.object_name_text(id).into()),
        ));
        out.push((
            format!("{base}.Attributes.15.Total"),
            number(f64::from(world.creature_property(
                id,
                crate::rules::tables::LEVEL,
                0,
            ))),
        ));
        out.push((
            format!("{base}.Rank"),
            number(f64::from(world.creature_rank(id))),
        ));
    }
    out
}

/// The attributes of the area map for `area`. A map texture the install does not have is unset (None),
/// so the movie shows no image rather than the last area's.
pub fn values(area: &HudArea) -> Vec<(String, Option<HostValue>)> {
    let number = |n: f64| Some(HostValue::Number(n));
    let text = |s: &str| Some(HostValue::String(s.into()));
    let mut set = vec![
        (NAME.to_string(), text(&area.name)),
        (RESREF.to_string(), text(&area.resref)),
        (MINIMAP.to_string(), area.map.as_deref().and_then(text)),
        ("Area.North".to_string(), number(f64::from(area.north))),
        (
            "Area.MinimapWidth".to_string(),
            number(f64::from(area.map_used.0)),
        ),
        (
            "Area.MinimapHeight".to_string(),
            number(f64::from(area.map_used.1)),
        ),
    ];
    match area.bounds {
        Some((lower, upper)) => {
            set.push(("Area.MinimapLeft".to_string(), number(f64::from(lower[0]))));
            set.push((
                "Area.MinimapBottom".to_string(),
                number(f64::from(lower[1])),
            ));
            set.push(("Area.MinimapRight".to_string(), number(f64::from(upper[0]))));
            set.push(("Area.MinimapTop".to_string(), number(f64::from(upper[1]))));
        }
        None => {
            for name in [
                "Area.MinimapLeft",
                "Area.MinimapBottom",
                "Area.MinimapRight",
                "Area.MinimapTop",
            ] {
                set.push((name.to_string(), None));
            }
        }
    }
    set
}

/// The plot givers the map shows: the objects a script set as a giver (SetPlotGiver) that are in the area, in ID order.
pub fn plot_givers(world: &World) -> Vec<ObjectId> {
    let in_area = world.area_instances();
    world
        .script
        .plots
        .plot_givers()
        .into_iter()
        .filter(|id| in_area.contains(id) && world.object(*id).is_some())
        .take(MAX_PINS)
        .collect()
}

fn map_note_visible(world: &World, position: [f32; 3]) -> bool {
    world
        .exploration_map()
        .is_none_or(|map| map.reveals(position))
}

/// The plot-giver values of the map (`Journal.PlotGivers`): one index entry per giver, and its `.Name`,
/// `.WorldPositionX|Y` (the world position, which the movie maps onto the map with the area's bounds) and
/// `.MapNoteVisible` (within reach of an explored cell). The list token is the ids, so the movie's observer sees a change.
pub fn plot_giver_values(world: &mut World, givers: &[ObjectId]) -> Vec<(String, HostValue)> {
    let mut out = Vec::new();
    let mut ids = Vec::new();
    for (index, &giver) in givers.iter().enumerate() {
        let Some(position) = world.object(giver).map(|o| o.position) else {
            continue;
        };
        let visible = map_note_visible(world, position);
        let name = world.object_name_text(giver);
        let token = format!("{PLOT_GIVERS}.{index}");
        out.push((token.clone(), HostValue::Number(f64::from(giver.0))));
        out.push((
            format!("{token}.Name"),
            HostValue::String(name.as_str().into()),
        ));
        out.push((
            format!("{token}.WorldPositionX"),
            HostValue::Number(f64::from(position[0])),
        ));
        out.push((
            format!("{token}.WorldPositionY"),
            HostValue::Number(f64::from(position[1])),
        ));
        out.push((
            format!("{token}.MapNoteVisible"),
            HostValue::Number(f64::from(visible)),
        ));
        ids.push(format!("{}:{visible}", giver.0));
    }
    out.push((
        PLOT_GIVERS.to_string(),
        HostValue::String(ids.join(",").into()),
    ));
    out
}

/// The list of the quest destinations the minimap and the map draw (`Journal.PlotDestinations.<i>`).
pub const PLOT_DESTINATIONS: &str = "Journal.PlotDestinations";

/// The destinations of the followed quest that are in the area: the creatures whose tag a step of the quest still to be
/// reached names as an assist (`PlotFlag::assists`, "party members or NPCs who advance the plot when the flag is set").
/// DA:O has no `SetPlotDestination` (the routine is Dragon Age II's); that the exe's destination list is these NPCs is
/// GUESSED (pass 738). The plot's assists are read once per followed quest.
pub fn plot_destinations(world: &World) -> Vec<ObjectId> {
    let active = world.active_plot();
    if active.is_empty() {
        return Vec::new();
    }
    let mut cache = world.plot_assists.borrow_mut();
    if cache.as_ref().is_none_or(|(plot, _)| plot != active) {
        let steps = aurora::filetype::from_extension("plo")
            .and_then(|ty| world.resources.get(active, ty).ok())
            .and_then(|data| crate::plot::Plot::parse(&data).ok())
            .map(|plot| {
                plot.entries
                    .iter()
                    .flat_map(|entry| {
                        entry.flags.iter().filter_map(|flag| {
                            let tags: Vec<String> = flag
                                .assists
                                .iter()
                                .filter(|a| a.advances_plot != 0)
                                .map(|a| a.tag.clone())
                                .collect();
                            (!tags.is_empty()).then(|| (entry.guid.clone(), flag.id, tags))
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        *cache = Some((active.to_string(), steps));
    }
    let flags = world.script.plots.flags();
    let in_area = world.area_instances();
    let mut found: Vec<ObjectId> = Vec::new();
    for (guid, flag, tags) in cache.iter().flat_map(|(_, steps)| steps) {
        if flags.get(guid, *flag) {
            continue;
        }
        for &id in tags.iter().flat_map(|tag| world.objects_with_tag(tag)) {
            if in_area.contains(&id) && !found.contains(&id) && world.object(id).is_some() {
                found.push(id);
            }
        }
    }
    found.truncate(MAX_PINS);
    found
}

/// The quest-destination values of the map (`Journal.PlotDestinations`): per entry the object's `.Object.Name`,
/// `.Object.WorldPositionX|Y`, `.Object.MapNoteVisible`, the `.Tooltip` (the plot's resref: the quest's title is not
/// looked up) and `.ActiveQuest` (1: every destination is the followed quest's), which the movie draws with the
/// active icon (`SetActivePlotDestinationIcon`). The marker of the followed quest is GUESSED to be this
/// token's `ActiveQuest` (pass 738).
pub fn plot_destination_values(
    world: &mut World,
    destinations: &[ObjectId],
) -> Vec<(String, HostValue)> {
    let plot = world.active_plot().to_string();
    let mut out = Vec::new();
    let mut ids = Vec::new();
    for (index, &id) in destinations.iter().enumerate() {
        let Some(position) = world.object(id).map(|o| o.position) else {
            continue;
        };
        let visible = world.plot_assist() > 1 || map_note_visible(world, position);
        let name = world.object_name_text(id);
        let token = format!("{PLOT_DESTINATIONS}.{index}");
        // Every destination here is the followed quest's
        let is_active = true;
        out.push((token.clone(), HostValue::Number(f64::from(id.0))));
        out.push((
            format!("{token}.Object.Name"),
            HostValue::String(name.as_str().into()),
        ));
        out.push((
            format!("{token}.Object.WorldPositionX"),
            HostValue::Number(f64::from(position[0])),
        ));
        out.push((
            format!("{token}.Object.WorldPositionY"),
            HostValue::Number(f64::from(position[1])),
        ));
        out.push((
            format!("{token}.Object.MapNoteVisible"),
            HostValue::Number(f64::from(visible)),
        ));
        out.push((
            format!("{token}.Tooltip"),
            HostValue::String(plot.as_str().into()),
        ));
        out.push((
            format!("{token}.ActiveQuest"),
            HostValue::Number(f64::from(u8::from(is_active))),
        ));
        ids.push(format!("{}:{}:{visible}", id.0, u8::from(is_active)));
    }
    out.push((
        PLOT_DESTINATIONS.to_string(),
        HostValue::String(ids.join(",").into()),
    ));
    out
}

/// The notes of `area` the map shows: a waypoint a script set the pin of (`SetMapPinState`) shows its note when the state is
/// nonzero, any other when its area file enables it. GUESSED: that the pin state is the note's enabled flag (`MapNoteEnabled`,
/// the save's 16711); the exe's `SetMapPinState` handler 0x65ed90 -> 0x7c4930 writes a pin field, not traced to the note.
pub fn visible_map_notes<'a>(
    world: &World,
    area: &'a HudArea,
) -> Vec<&'a crate::hud_backend::MapNote> {
    area.map_notes
        .iter()
        .filter(|note| {
            let pin = world
                .objects_with_tag(&note.tag)
                .iter()
                .find_map(|&id| world.map_pin_state(id));
            pin.map_or(note.enabled, |state| state != 0)
        })
        .collect()
}

/// The list of the map notes the minimap and the map show (`MapNoteList.MapNotes.<i>`).
pub const MAP_NOTES: &str = "MapNoteList.MapNotes";

/// The map-note values of `area` (`MapNoteList.MapNotes`): one index entry per note, and its `.MapNote` (the
/// text), `.Icon` (the movie export in the waypoint-types sheet), `.WorldPositionX|Y` (the world position, which the movie maps onto the map with
/// the area's bounds, as it does for the plot givers) and `.MapNoteVisible` (within reach of an explored cell).
pub fn map_note_values(
    world: &mut World,
    notes: &[&crate::hud_backend::MapNote],
) -> Vec<(String, HostValue)> {
    let mut out = Vec::new();
    let mut ids = Vec::new();
    // 0x7c4674 reads the Icon column (0xbcddb871) of M2DA 106 with the waypoint type as row ID.
    let types =
        crate::script::funcs_m2da::sheet_in(&mut world.script.twodas, &world.resources, 106, "");
    for (index, note) in notes.iter().take(MAX_PINS).enumerate() {
        let token = format!("{MAP_NOTES}.{index}");
        out.push((token.clone(), HostValue::Number(index as f64)));
        out.push((
            format!("{token}.MapNote"),
            HostValue::String(note.text.as_str().into()),
        ));
        let icon = types
            .as_ref()
            .and_then(|table| {
                let row = table.row_for_numeric_id(i32::try_from(note.icon).ok()?)?;
                Some(table.row(row)?.string("Icon"))
            })
            .unwrap_or_default();
        out.push((format!("{token}.Icon"), HostValue::String(icon.into())));
        out.push((
            format!("{token}.WorldPositionX"),
            HostValue::Number(f64::from(note.position[0])),
        ));
        out.push((
            format!("{token}.WorldPositionY"),
            HostValue::Number(f64::from(note.position[1])),
        ));
        let visible = map_note_visible(world, note.position);
        out.push((
            format!("{token}.MapNoteVisible"),
            HostValue::Number(f64::from(visible)),
        ));
        ids.push(format!("{index}:{visible}"));
    }
    out.push((
        MAP_NOTES.to_string(),
        HostValue::String(ids.join(",").into()),
    ));
    out
}

/// Whether a marker attribute belongs to an entry the current feed no longer supplies.
pub fn stale_marker_key(name: &str, givers: usize, notes: usize, destinations: usize) -> bool {
    let lists: [(&str, usize, &[&str]); 3] = [
        (
            PLOT_GIVERS,
            givers,
            &["Name", "WorldPositionX", "WorldPositionY", "MapNoteVisible"],
        ),
        (
            MAP_NOTES,
            notes,
            &[
                "MapNote",
                "Icon",
                "WorldPositionX",
                "WorldPositionY",
                "MapNoteVisible",
            ],
        ),
        (
            PLOT_DESTINATIONS,
            destinations,
            &[
                "Object.Name",
                "Object.WorldPositionX",
                "Object.WorldPositionY",
                "Object.MapNoteVisible",
                "Tooltip",
                "ActiveQuest",
            ],
        ),
    ];
    let Some((entry, count, fields)) = lists.into_iter().find_map(|(list, count, fields)| {
        let entry = name.strip_prefix(list)?.strip_prefix('.')?;
        Some((entry, count, fields))
    }) else {
        return false;
    };
    let (index, field) = entry
        .split_once('.')
        .map_or((entry, None), |(index, field)| (index, Some(field)));
    // The feed's attributes use canonical decimal indices in the range it manages.
    if (index.len() > 1 && index.starts_with('0'))
        || !index.bytes().all(|byte| byte.is_ascii_digit())
    {
        return false;
    }
    index.parse::<usize>().is_ok_and(|index| {
        (count..MAX_PINS).contains(&index) && field.is_none_or(|field| fields.contains(&field))
    })
}

/// The world map closed (`WorldMap.WorldMapClosed <by travel>`, which the movie sends from its close): the module gets
/// WORLD_MAP_CLOSED (75). `module_core` handles it (offset 0x1B85 calls the function at 0x7FE5), reading the area's and
/// the module's `*_WORLD_MAP_ENABLED` locals again and passing them to `WM_SetWorldMapGuiStatus`, so the map's enabled state follows
/// what the scripts set while it was open. The event takes no arguments (the script reads none). Nothing sent it before
/// pass 681 (`gaps/todo-inventory.md` listed it as handled and never delivered).
pub fn map_closed(world: &mut World) {
    if let Some(module) = world.module() {
        world.fire(
            module,
            crate::events::EventType::WORLD_MAP_CLOSED,
            ObjectId::INVALID,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A creature near the leader gets the tooltip tokens the creature dots read, one far away does not, and the
    /// camera pivot is the leader's position.
    #[test]
    fn the_creature_dots_get_their_tooltip_tokens() {
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let area = world.insert(Object::new(object_type::AREA, "cam100ar_camp_plains"));
        world.current_area = Some(area);
        let hero = world.create_fake_pc();
        world.join_party(hero);
        world.object_mut(hero).unwrap().position = [10.0, 20.0, 0.0];
        let mut creature = |tag: &str, x: f32| {
            let mut o = Object::new(object_type::CREATURE, tag);
            o.area = Some(area);
            o.position = [x, 20.0, 0.0];
            world.insert(o)
        };
        let near = creature("hurlock", 15.0);
        let far = creature("ogre", 500.0);
        let values = creature_tip_values(&mut world, hero);
        let get = |name: &str| {
            values
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(
            get(&format!("Objects.{}.IsInParty", near.0)),
            Some(HostValue::Boolean(false))
        );
        assert!(get(&format!("Objects.{}.Rank", near.0)).is_some());
        assert_eq!(get(&format!("Objects.{}.Rank", far.0)), None);
        assert_eq!(
            get("GameModeExplore.CameraPivotPositionX"),
            Some(HostValue::Number(10.0))
        );
    }

    fn area(map: Option<&str>, bounds: Option<([f32; 2], [f32; 2])>) -> HudArea {
        HudArea {
            resref: "cam100ar_camp_plains".into(),
            name: "Camp Plains".into(),
            map: map.map(str::to_string),
            bounds,
            map_used: (0.5, 0.25),
            map_size: (512, 512),
            north: 0,
            map_notes: Vec::new(),
        }
    }

    fn value(set: &[(String, Option<HostValue>)], name: &str) -> Option<HostValue> {
        set.iter()
            .find(|(n, _)| n == name)
            .and_then(|(_, v)| v.clone())
    }

    #[test]
    fn the_map_takes_the_area_bounds_and_texture() {
        let set = values(&area(
            Some("ext_mmap_ph"),
            Some(([10.0, 20.0], [110.0, 220.0])),
        ));
        assert_eq!(
            value(&set, MINIMAP),
            Some(HostValue::String("ext_mmap_ph".into()))
        );
        assert_eq!(
            value(&set, "Area.MinimapLeft"),
            Some(HostValue::Number(10.0))
        );
        assert_eq!(
            value(&set, "Area.MinimapBottom"),
            Some(HostValue::Number(20.0))
        );
        assert_eq!(
            value(&set, "Area.MinimapRight"),
            Some(HostValue::Number(110.0))
        );
        assert_eq!(
            value(&set, "Area.MinimapTop"),
            Some(HostValue::Number(220.0))
        );
        assert_eq!(
            value(&set, "Area.MinimapWidth"),
            Some(HostValue::Number(0.5))
        );
    }

    #[test]
    fn marker_refresh_clears_stale_attributes_already_on_a_screen() {
        use crate::guibackend::{GuiBackend, NoGameCallbacks};

        let current = [
            "Journal.PlotGivers.0.Name",
            "MapNoteList.MapNotes.1.Icon",
            "Journal.PlotDestinations.0.Object.Name",
        ];
        let stale = [
            "Journal.PlotGivers.1",
            "Journal.PlotGivers.1.Name",
            "MapNoteList.MapNotes.2.Icon",
            "Journal.PlotDestinations.63.Object.WorldPositionY",
            "Journal.PlotDestinations.63.Tooltip",
        ];
        let unmanaged = [
            "Journal.PlotGivers",
            "Journal.PlotGivers.1.Icon",
            "Journal.PlotGivers.01",
            "MapNoteList.MapNotes.+2.Icon",
            "Journal.PlotDestinations.64.Object.Name",
            "Journal.PlotDestinations.63.",
        ];
        let mut screen = GuiBackend::new(Box::new(NoGameCallbacks));
        let present = HostValue::Number(1.0);
        for name in current.into_iter().chain(stale).chain(unmanaged) {
            screen.set_value(name, present.clone());
        }
        let before = screen.notify_value("Journal.PlotGivers.1");
        screen.remove_values_matching(|name| stale_marker_key(name, 1, 2, 1));
        for name in current.into_iter().chain(unmanaged) {
            assert_eq!(screen.value(name), present, "{name}");
        }
        for name in stale {
            assert_eq!(screen.value(name), HostValue::Null, "{name}");
        }
        assert_ne!(screen.notify_value("Journal.PlotGivers.1"), before);

        // A larger list may reuse an erased slot. Moving to an empty area removes it again.
        screen.set_value(stale[0], present.clone());
        screen.remove_values_matching(|name| stale_marker_key(name, 2, 2, 1));
        assert_eq!(screen.value(stale[0]), present);
        screen.remove_values_matching(|name| stale_marker_key(name, 0, 0, 0));
        assert_eq!(screen.value(stale[0]), HostValue::Null);
        for name in current {
            assert_eq!(screen.value(name), HostValue::Null, "{name}");
        }
    }

    #[test]
    fn the_map_counts_the_plot_givers_of_its_area_through_the_backend() {
        use crate::guibackend::{GuiBackend, NoGameCallbacks};
        use crate::world::{object_type, test_world, Object};

        let mut world = test_world();
        let area = world.insert(Object::new(object_type::AREA, "cam100ar_camp_plains"));
        world.current_area = Some(area);
        let mut giver = Object::new(object_type::CREATURE, "gen00fl_alistair");
        giver.area = Some(area);
        giver.position = [12.0, 34.0, 0.0];
        let giver = world.insert(giver);
        // A giver in another area is not a pin on this map
        let elsewhere = world.insert(Object::new(object_type::CREATURE, "gen00fl_wynne"));
        world.script.plots.set_giver(giver, true);
        world.script.plots.set_giver(elsewhere, true);

        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        let givers = plot_givers(&world);
        for (key, value) in plot_giver_values(&mut world, &givers) {
            backend.set_value(&key, value);
        }
        assert_eq!(
            backend.command("GetNumMembers", PLOT_GIVERS),
            HostValue::Number(1.0)
        );
        assert_eq!(
            backend.value("Journal.PlotGivers.0"),
            HostValue::Number(f64::from(giver.0))
        );
        assert_eq!(
            backend.value("Journal.PlotGivers.0.WorldPositionX"),
            HostValue::Number(12.0)
        );
        assert_eq!(
            backend.value("Journal.PlotGivers.0.WorldPositionY"),
            HostValue::Number(34.0)
        );
        assert_eq!(
            backend.value("Journal.PlotGivers.0.MapNoteVisible"),
            HostValue::Number(1.0)
        );
    }

    #[test]
    fn a_missing_texture_and_bounds_are_unset_not_kept() {
        let set = values(&area(None, None));
        assert_eq!(value(&set, MINIMAP), None);
        assert_eq!(value(&set, "Area.MinimapTop"), None);
        assert_eq!(
            value(&set, NAME),
            Some(HostValue::String("Camp Plains".into()))
        );
    }

    #[test]
    fn closing_the_world_map_fires_the_modules_map_closed_event() {
        let mut world = crate::world::test_world();
        map_closed(&mut world);
        assert!(world.dispatched.is_empty(), "no module, no event");
        let module = world.ensure_module();
        map_closed(&mut world);
        assert_eq!(
            world.dispatched,
            [(module, crate::events::EventType::WORLD_MAP_CLOSED)]
        );
    }
}
