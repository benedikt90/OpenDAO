//! The area map (M): the movie `map.gfx` over the world, with the current area's map texture and bounds, and the
//! creatures and the hero of the minimap's batch (`minimap_feed::feed_screen`). Escape or M closes it. Its data
//! is `dragonage::screens_backend::areamap`.

use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::Result;
use dragonage::hud_backend::HudArea;
use dragonage::screens_backend::areamap;
use dragonage::world::World;

use super::game::GameScreens;
use crate::minimap_feed;

/// The area map's screen: its movie's name (`map`, the movie is `map.gfx`). The screen is registered under the
/// movie's name, so the batch feed and the calls on the movie must use it too (they were "Map": never fed).
pub const MAP: &str = "map";

/// Frames between two dumps of the map's clips (`ORIGINS_MAP_DUMP=<path under the root>`, a development aid).
const DUMP_EVERY: u32 = 120;

/// Open the area map for `area`. The movie reads its values while it starts (`MapImage_mc_init` reads `Area.Minimap`),
/// so they are the defaults of the screen being pushed, not the values of the screens already on display.
pub fn open(game: &mut GameScreens, world: &World, area: &HudArea) -> Result<()> {
    for (name, value) in areamap::values(area) {
        match value {
            Some(value) => game.set_default(&name, value),
            None => game.remove_default(&name),
        }
    }
    use flash::avm::HostValue::Number;
    game.set_default(
        "Player.MapZoom",
        Number(f64::from(world.area_map_view.zoom)),
    );
    game.set_default(
        "Player.LegendVisible",
        Number(f64::from(world.area_map_view.legend)),
    );
    if let Some(leader) = world.party_leader().and_then(|id| world.object(id)) {
        game.set_default(
            "GameModeExplore.CameraPivotPositionX",
            Number(f64::from(leader.position[0])),
        );
        game.set_default(
            "GameModeExplore.CameraPivotPositionY",
            Number(f64::from(leader.position[1])),
        );
    }
    game.open(MAP)
}

/// Feed the creatures and the hero to the area map (each frame it is open).
pub fn feed(game: &mut GameScreens, world: &mut World, area: &HudArea) {
    static FRAMES: AtomicU32 = AtomicU32::new(0);
    if let Some(under) = std::env::var_os("ORIGINS_MAP_DUMP") {
        let frame = FRAMES.fetch_add(1, Ordering::Relaxed);
        if frame.is_multiple_of(DUMP_EVERY) {
            for line in game.dump_screen("map", &under.to_string_lossy()) {
                eprintln!("map clip [{frame}] {line}");
            }
        }
    }
    // The movie writes these player fields on close. Read the live controls
    // while open as the screen and its VM may already be gone on the next tick.
    use flash::avm::Value;
    if let Some(vm) = game.screens_mut().vm_of(MAP) {
        if matches!(vm.get_variable("Map.cm_SharedMap.OriginalWidth"), Ok(Value::Number(n)) if n > 0.0)
        {
            if let Ok(Value::Number(zoom)) = vm.get_variable("Map.cm_zoomLevelNorm") {
                world.area_map_view.zoom = zoom as f32;
            }
            if let Ok(Value::Boolean(visible)) = vm.get_variable("Map.cm_legendVisible") {
                world.area_map_view.legend = visible;
            }
        }
    }
    minimap_feed::feed_markers(game.screens_mut(), world, area);
    if let Some(leader) = world.party_leader() {
        for (name, value) in areamap::creature_tip_values(world, leader) {
            game.set_value(&name, value);
        }
    }
    minimap_feed::feed_screen(game.screens_mut(), MAP, world, area, None, None);
    // The movie places its creature icons in `UpdateMap` (from the batch), which runs only when the image
    // loads and on zoom and pan: the batch comes later, so the update is run each frame. `UpdateMap` is a method of
    // the SharedMap class (prototype), and the movie calls it on its instance `Map.cm_SharedMap`, made by the Map
    // constructor (`cm_SharedMap = new SharedLibrary.SharedMap()`). It was called on `Map`, which has no such
    // method: the call answered Undefined and no icon was placed (logged as `missing method Map.UpdateMap`).
    let _ = game
        .screens_mut()
        .call_object(MAP, "Map.cm_SharedMap", "UpdateMap", &[]);
}
