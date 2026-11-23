//! The minimap's creature batch. The minimap movie draws the camera icon and the creature icons
//! from three arrays on `SharedLibrary.SharedMap` that the engine fills each frame:
//! `BatchCreatureIDs`, `BatchCreaturePositionsOrientations` (x, y, heading per creature, in the
//! map's own pixels) and `BatchCreatureFlags` (`CreatureMapIcon.FLAG_*`). Entry 0 is the camera
//! (the hero): `SharedMap.UpdateCreatureIcons` moves `CameraIcon` to its position and
//! `MiniMap.UpdateMinimap` slides the map so that the icon is at the disc's centre; the other
//! entries are the creature icons. Verified from the movie's code. Which creatures the engine
//! lists and the position units are guesses: the party and the hostile creatures near the
//! controlled character, positions as `WorldToNormalizedMapCoordinate` times the map's
//! `OriginalWidth`/`OriginalHeight`. The heading is a facing angle from north, anticlockwise (the
//! movie sets `_rotation` to minus it): the camera's for entry 0, which the movie draws as the view
//! cone (Slot_7: the original's cone points south, the way its camera looks), and each creature's own
//! for the others. Before, entry 0 was the hero with its `GetFacing` angle, whose 0 is south (the
//! mirror of `dragonage::facing`), so the cone pointed the opposite way.

use dragonage::hud_backend::{party_slots, HudArea};
use dragonage::screens_backend::areamap;
use dragonage::world::{object_type, World};
use flash::avm::{HostValue, Value};
use nwscript::ObjectId;

use crate::gui_manager::GuiManager;

const FLAG_HOSTILE: u32 = 1;
const FLAG_IN_PARTY: u32 = 2;
const FLAG_PLAYER: u32 = 8;
const FLAG_WITHIN_RADIUS: u32 = 16;

/// Hostile creatures this close to the hero (metres) get an icon.
const SHOW_RADIUS: f32 = 30.0;

/// The minimap's zoom: `GUIMain.MinimapDistance` (metres), the token whose observer calls
/// `MiniMap.SetMinimapDistance`. The movie sets the map's scale from it: one metre of the map is
/// `171 / (2 * distance)` movie pixels (the disc's 171 pixels), and the scale never drops below the map
/// filling the disc's diameter. The movie's observer only runs when the token changes, so the value is
/// set each frame like the rest. The value is a first estimate by eye against the original's minimap (Slot_2,
/// pass 462): 20 m is too close and blurred, 40 m shows crisp features a little wider than the original's. It is
/// not read from the engine: the token's string is bound in `FUN_00733320` of `DAOrigins.exe` (the observer's
/// setup), and the value the game writes to it is not found yet.
pub const MINIMAP_DISTANCE: f64 = 40.0;

/// The token the minimap movie observes for its zoom.
pub const MINIMAP_DISTANCE_TOKEN: &str = "GUIMain.MinimapDistance";

/// The map's scale in percent for a map `width` metres wide, `original_width` movie pixels across, and a
/// zoom of `distance`, as `MiniMap.SetMinimapDistance` computes it (with its `SetScaleNormalized` clamp:
/// the map is at least the disc's diameter, 342 pixels, across). The port does not compute the scale (the
/// movie does); this is the check of the movie's result in the tests.
#[cfg(test)]
fn minimap_scale_percent(width: f64, original_width: f64, distance: f64) -> f64 {
    let normalized = (width / original_width) * 171.0 / (2.0 * distance);
    let normalized = if original_width * normalized < 342.0 {
        342.0 / original_width
    } else {
        normalized
    };
    normalized * 100.0
}

/// The radius in metres the minimap's disc shows at the normalized `scale` the movie reports
/// (`Area.OnMinimapScaleChanged`), for a map `width_metres` across that is `original_width` movie pixels wide. The inverse
/// of `MiniMap.SetMinimapDistance`: one metre is `scale * original_width / width_metres` movie pixels, and the disc is 171
/// pixels across, so at the default zoom ([`MINIMAP_DISTANCE`]) the radius is that distance. The clamp of a small map makes
/// it smaller than the zoom asks. Which creatures the engine lists for the map is not read from the exe: this is the disc's
/// own extent, the nearest rule the movie gives (GUESSED).
fn visible_radius(scale: f64, width_metres: f64, original_width: f64) -> f64 {
    85.5 * width_metres / (scale * original_width)
}

/// The minimap's creature batch, fed to the HUD's `Minimap` screen, and its markers.
pub fn feed(
    hud: &mut GuiManager,
    world: &mut World,
    area: &HudArea,
    view_heading: Option<f32>,
    scale: Option<f64>,
) {
    hud.set_value(MINIMAP_DISTANCE_TOKEN, HostValue::Number(MINIMAP_DISTANCE));
    feed_markers(hud, world, area);
    feed_screen(hud, "Minimap", world, area, view_heading, scale);
    // The movie places its camera icon (the hero) and centres its map on the icon only in `MiniMap.UpdateMinimap`,
    // which runs when the texture or the zoom changes. Nothing else calls it, so the batch was fed and never read:
    // the icon stayed where the first frame put it. The batch is new each frame, so the update runs each frame too
    // (the area map does the same with `UpdateMap`). The movie's own instance is `MiniMap.Instance`.
    // The screen's name is its movie's (`minimap`, see `hud::HUD_SCREENS`): `call_object` matches it exactly.
    let _ = hud.call_object("minimap", "MiniMap.Instance", "UpdateMinimap", &[]);
}

/// The plot givers and the map notes: the movie's marker tokens (`Journal.PlotGivers`, `MapNoteList.MapNotes`). The
/// tokens carry world positions, and the movie maps them with the area's bounds (`WorldToNormalizedMapCoordinateX|Y`,
/// the same bounds as its background), so the markers sit where the background puts the world.
pub(crate) fn feed_markers(hud: &mut GuiManager, world: &mut World, area: &HudArea) {
    let givers = areamap::plot_givers(world).len();
    for key in areamap::stale_plot_giver_keys(givers) {
        hud.remove_value(&key);
    }
    for (name, value) in areamap::plot_giver_values(world) {
        hud.set_value(&name, value);
    }
    let notes = areamap::visible_map_notes(world, area);
    for key in areamap::stale_map_note_keys(notes.len()) {
        hud.remove_value(&key);
    }
    for (name, value) in areamap::map_note_values(world, &notes) {
        hud.set_value(&name, value);
    }
    for key in areamap::stale_plot_destination_keys(areamap::plot_destination_count(world)) {
        hud.remove_value(&key);
    }
    for (name, value) in areamap::plot_destination_values(world) {
        hud.set_value(&name, value);
    }
}

/// The creature batch fed to the screen `screen` (the minimap, or the area map: `map.gfx` reads the same
/// `SharedLibrary.SharedMap` arrays and the same bounds, see `screens::areamap`). Entry 0 is the controlled character
/// with the heading `view_heading` (its own facing when None).
pub fn feed_screen(
    hud: &mut GuiManager,
    screen: &str,
    world: &mut World,
    area: &HudArea,
    view_heading: Option<f32>,
    scale: Option<f64>,
) {
    let (Some(hero), Some((lower, upper))) = (world.party_leader(), area.bounds) else {
        return;
    };
    // The size of the map in the movie's pixels: the texture's, times the part the map covers
    // (the movie's own `OriginalWidth`)
    if area.map_size.0 == 0 {
        return;
    }
    let width = f64::from(area.map_size.0) * f64::from(area.map_used.0);
    let height = f64::from(area.map_size.1) * f64::from(area.map_used.1);
    let to_map = |p: [f32; 3]| {
        let nx = f64::from((p[0] - lower[0]) / (upper[0] - lower[0]));
        let ny = 1.0 - f64::from((p[1] - lower[1]) / (upper[1] - lower[1]));
        (nx * width, ny * height)
    };

    // The hostile creatures the disc shows: its radius once the movie has reported its scale
    let radius = scale.map_or(SHOW_RADIUS, |s| {
        visible_radius(s, f64::from(upper[0] - lower[0]), width) as f32
    });
    let party = party_slots(world);
    let hero_at = world.object(hero).map_or([0.0; 3], |o| o.position);
    let mut entries: Vec<(f64, [f32; 3], f32, u32)> = Vec::new();
    let mut push = |world: &mut World, id: ObjectId, flags: u32, heading: Option<f32>| {
        if let Some(o) = world.object(id) {
            let heading =
                heading.unwrap_or_else(|| dragonage::facing::script_angle_of(o.orientation, false));
            entries.push((f64::from(id.0), o.position, heading, flags));
        }
    };
    push(
        world,
        hero,
        FLAG_PLAYER | FLAG_IN_PARTY | FLAG_WITHIN_RADIUS,
        view_heading,
    );
    for &member in party.iter().filter(|&&m| m != hero) {
        push(world, member, FLAG_IN_PARTY | FLAG_WITHIN_RADIUS, None);
    }
    for id in world.area_instances() {
        let near = world.object(id).is_some_and(|o| {
            o.object_type & object_type::CREATURE != 0
                && (o.position[0] - hero_at[0]).hypot(o.position[1] - hero_at[1]) < radius
        });
        if !near || id == hero || party.contains(&id) || world.is_dead(id) {
            continue;
        }
        // The party sees it, or its Survival skill detects it (`World::minimap_reveals`, pass 749): a creature
        // that is neither is not on the disc, as in the original, where the dots are the perceived creatures
        match world.minimap_reveals(hero, id) {
            Some(true) => push(world, id, FLAG_HOSTILE | FLAG_WITHIN_RADIUS, None),
            Some(false) => push(world, id, FLAG_WITHIN_RADIUS, None),
            None => {}
        }
    }

    let Some(vm) = hud.vm_of(screen) else {
        return;
    };
    let mut ids = Vec::new();
    let mut positions = Vec::new();
    let mut flags = Vec::new();
    for (id, position, heading, flag) in entries {
        let (x, y) = to_map(position);
        ids.push(Value::Number(id));
        positions.extend([
            Value::Number(x),
            Value::Number(y),
            Value::Number(f64::from(heading)),
        ]);
        flags.push(Value::Number(f64::from(flag)));
    }
    let Ok(Value::Object(map)) = vm.get_variable("SharedLibrary.SharedMap") else {
        return;
    };
    for (name, values) in [
        ("BatchCreatureIDs", ids),
        ("BatchCreaturePositionsOrientations", positions),
        ("BatchCreatureFlags", flags),
    ] {
        let array = vm.new_array(values);
        let _ = vm.set_member(map, name, Value::Object(array));
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use dragonage::hud_backend::{HudArea, HudFeed, MapNote};
    use dragonage::world::World;
    use flash::avm::Value;

    use super::{minimap_scale_percent, visible_radius, MINIMAP_DISTANCE};
    use crate::gui_manager::GuiManager;
    use crate::hud;

    /// The radius the disc shows is the zoom's distance when the map is large enough, and less on a small map, whose scale
    /// the movie clamps (pass 681).
    #[test]
    fn the_scale_the_movie_reports_gives_the_radius_the_disc_shows() {
        let (width, original) = (500.0, 400.0);
        let scale = minimap_scale_percent(width, original, MINIMAP_DISTANCE) / 100.0;
        assert!((visible_radius(scale, width, original) - MINIMAP_DISTANCE).abs() < 1e-9);
        // a 100 m map is clamped to the disc's diameter: the whole map is 100 m across, so the radius is a quarter of it, 25 m
        let small = minimap_scale_percent(100.0, 400.0, MINIMAP_DISTANCE) / 100.0;
        assert!((visible_radius(small, 100.0, 400.0) - 100.0 * 85.5 / 342.0).abs() < 1e-9);
    }

    /// The camera icon's `_x` in the minimap movie.
    fn icon_x(hud: &mut GuiManager) -> f64 {
        let vm = hud.vm_of("minimap").expect("the minimap is on display");
        match vm.get_variable("MiniMap.Instance.m_SharedMap.CameraIcon._x") {
            Ok(Value::Number(x)) => x,
            other => panic!("the camera icon's _x is not a number: {other:?}"),
        }
    }

    /// Pass 359: the minimap's camera icon (the hero's dot) stayed where the first frame put it while the hero
    /// walked. The movie moves the icon and slides the map only in `MiniMap.UpdateMinimap`, which the port never
    /// called after the HUD was built. The batch was fed each frame, but nothing read it.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_camera_icon_follows_the_hero_as_it_walks() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(Path::new(&dir)).unwrap();
        let rm = Arc::new(rm);
        let mut world = World::new(Arc::clone(&rm));
        let hero = world.create_fake_pc();
        // The hero is set without the module's scripts (a save load does the same)
        world.enter_module_from_save(hero);
        let area = HudArea {
            map: Some("ost000t_mmap_ph".into()),
            bounds: Some(([0.0, 0.0], [100.0, 100.0])),
            map_used: (1.0, 1.0),
            map_size: (2048, 2048),
            ..HudArea::default()
        };
        let mut state = HudFeed::default();
        world.object_mut(hero).unwrap().position = [50.0, 50.0, 0.0];
        let mut hud = hud::build(&rm, &names, &mut world, &area, &mut state).expect("the HUD");
        for _ in 0..3 {
            hud.update(17);
            hud::feed(&mut hud, &mut world, &area, &mut state);
        }
        // The middle of the map: the texture's 2048 pixels, halved.
        let centre = icon_x(&mut hud);
        assert!(
            (centre - 1024.0).abs() < 1.0,
            "at the centre the icon is at {centre}"
        );

        // The hero walks to (20, 80): a fifth of the way across (y is flipped, so 0.2 of the height).
        world.object_mut(hero).unwrap().position = [20.0, 80.0, 0.0];
        for _ in 0..3 {
            hud.update(17);
            hud::feed(&mut hud, &mut world, &area, &mut state);
        }
        let walked = icon_x(&mut hud);
        assert!(
            (walked - 409.6).abs() < 1.0,
            "after the walk the icon is at {walked}, not 409.6"
        );
    }

    /// The view cone is the camera's heading, not the hero's facing: Slot_7's original points it south, where its
    /// camera looks, and the port's pointed it north (the hero's `GetFacing` angle, whose 0 is south). A heading of
    /// 180 (south) turns the icon by 180.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_view_cone_turns_with_the_camera_heading() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(Path::new(&dir)).unwrap();
        let rm = Arc::new(rm);
        let mut world = World::new(Arc::clone(&rm));
        let hero = world.create_fake_pc();
        world.enter_module_from_save(hero);
        let area = HudArea {
            map: Some("ost000t_mmap_ph".into()),
            bounds: Some(([0.0, 0.0], [100.0, 100.0])),
            map_used: (1.0, 1.0),
            map_size: (2048, 2048),
            ..HudArea::default()
        };
        let mut state = HudFeed::default();
        world.object_mut(hero).unwrap().position = [50.0, 50.0, 0.0];
        let mut hud = hud::build(&rm, &names, &mut world, &area, &mut state).expect("the HUD");
        let rotation = |hud: &mut GuiManager| {
            let vm = hud.vm_of("minimap").expect("the minimap is on display");
            match vm.get_variable("MiniMap.Instance.m_SharedMap.CameraIcon._rotation") {
                Ok(Value::Number(r)) => r,
                other => panic!("the camera icon's _rotation is not a number: {other:?}"),
            }
        };
        for (heading, want) in [(0.0, 0.0), (180.0, 180.0), (90.0, -90.0)] {
            state.view_heading = Some(heading);
            for _ in 0..3 {
                hud.update(17);
                hud::feed(&mut hud, &mut world, &area, &mut state);
            }
            let got = rotation(&mut hud);
            let off = (got - want).rem_euclid(360.0);
            assert!(
                off < 0.5 || off > 359.5,
                "heading {heading}: the icon is turned {got}, not {want}"
            );
        }
    }

    /// The `_x` of entry `index` of the movie's marker array `array` (`MapNoteIcons` or `PlotGiverIcons`).
    fn marker_x(hud: &mut GuiManager, array: &str, index: usize) -> f64 {
        let vm = hud.vm_of("minimap").expect("the minimap is on display");
        let name = format!("MiniMap.Instance.m_SharedMap.{array}.{index}._x");
        match vm.get_variable(&name) {
            Ok(Value::Number(x)) => x,
            other => panic!("{name} is not a number: {other:?}"),
        }
    }

    /// Pass 461: a map note (a waypoint with an enabled note) is drawn on the minimap at its world position, as
    /// the movie maps it with the area's bounds. Before this pass the port fed the creatures only, so the
    /// movie's `MapNoteIcons` stayed empty and no marker was drawn.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_map_note_is_drawn_where_its_world_position_is() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(Path::new(&dir)).unwrap();
        let rm = Arc::new(rm);
        let mut world = World::new(Arc::clone(&rm));
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.enter_module_from_save(hero);
        let area = HudArea {
            map: Some("ost000t_mmap_ph".into()),
            bounds: Some(([0.0, 0.0], [100.0, 100.0])),
            map_used: (1.0, 1.0),
            map_size: (2048, 2048),
            map_notes: vec![MapNote {
                // A fifth of the way across (x), and 0.2 of the height from the top (y is flipped)
                position: [20.0, 80.0, 0.0],
                text: String::new(),
                icon: 3, // Merchant, ico_mm_store in waypointtypes
                tag: String::new(),
                enabled: true,
            }],
            ..HudArea::default()
        };
        world.object_mut(hero).unwrap().position = [50.0, 50.0, 0.0];
        let mut state = HudFeed::default();
        let mut hud = hud::build(&rm, &names, &mut world, &area, &mut state).expect("the HUD");
        for _ in 0..3 {
            hud.update(17);
            hud::feed(&mut hud, &mut world, &area, &mut state);
        }
        let vm = hud.vm_of("minimap").unwrap();
        let icon = vm
            .get_variable("MiniMap.Instance.m_SharedMap.MapNoteIcons.0.m_mcMapNoteImage")
            .unwrap();
        assert!(
            icon.is_object(),
            "the merchant marker must attach the shipped movie symbol: {icon:?}"
        );
        let marker = marker_x(&mut hud, "MapNoteIcons", 0);
        assert!(
            (marker - 409.6).abs() < 1.0,
            "the map note is at {marker}, not 409.6"
        );
    }

    /// Pass 462: the minimap's zoom is the movie's scale from `GUIMain.MinimapDistance`. Before this pass the port
    /// never set the token, so the movie kept its initial scale (100 percent, the texture at its own size), and the
    /// original's close-in map was not drawn. The movie's own scale must be the one `minimap_scale_percent` gives
    /// for the area's width and its `OriginalWidth`.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_minimap_zoom_is_the_movie_scale_of_the_distance() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(Path::new(&dir)).unwrap();
        let rm = Arc::new(rm);
        let mut world = World::new(Arc::clone(&rm));
        let hero = world.create_fake_pc();
        world.enter_module_from_save(hero);
        let area = HudArea {
            map: Some("ost000t_mmap_ph".into()),
            bounds: Some(([0.0, 0.0], [400.0, 400.0])),
            map_used: (1.0, 1.0),
            map_size: (2048, 2048),
            ..HudArea::default()
        };
        world.object_mut(hero).unwrap().position = [200.0, 200.0, 0.0];
        let mut state = HudFeed::default();
        let mut hud = hud::build(&rm, &names, &mut world, &area, &mut state).expect("the HUD");
        for _ in 0..3 {
            hud.update(17);
            hud::feed(&mut hud, &mut world, &area, &mut state);
        }
        let vm = hud.vm_of("minimap").expect("the minimap is on display");
        let mut read = |name: &str| match vm.get_variable(name) {
            Ok(Value::Number(n)) => n,
            other => panic!("{name} is not a number: {other:?}"),
        };
        let original_width = read("MiniMap.Instance.m_SharedMap.OriginalWidth");
        let scale = read("MiniMap.Instance.m_SharedMap.Scale");
        let want = minimap_scale_percent(400.0, original_width, MINIMAP_DISTANCE);
        assert!(
            (scale - want).abs() < 1e-3,
            "the map's scale is {scale} percent, not {want} (the zoom of {MINIMAP_DISTANCE} m)"
        );
    }

    /// Pass 462: the scale is the map's width in pixels per metre, the disc's 171 pixels over twice the distance,
    /// and never less than the disc's diameter (342 pixels) across the map. 400 m over 2048 pixels at 40 m is
    /// 41.75 percent; a 100 m zoom out (distance 100) is 16.7 percent (the clamp: 342 pixels over 2048).
    #[test]
    fn the_minimap_scale_is_pixels_per_metre_and_fills_the_disc() {
        let close = minimap_scale_percent(400.0, 2048.0, 40.0);
        assert!((close - 41.748).abs() < 1e-3, "close is {close}");
        let far = minimap_scale_percent(400.0, 2048.0, 100.0);
        assert!((far - 16.699).abs() < 1e-3, "far is {far}");
    }
}
