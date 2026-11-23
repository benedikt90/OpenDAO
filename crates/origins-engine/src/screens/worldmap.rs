//! The world map (`worldmap.gfx`, `OpenPrimaryWorldMap`) over the world. Its pins, the player's place on the map and
//! the pins' states come from `dragonage::world_map`; this module opens the movie, feeds it, and reads the click
//! that starts a trip (`GameModeController.AreaTransition`). The trip itself is the play view's (see `Play::travel`).
//!
//! The movie reads its map through `WorldMap.PrimaryMap` (the token base of `GetCurrentMap()`): the pins are
//! `WorldMap.PrimaryMap.Locations.<i>` with `.AreaTag`, `.Tag`, `.State`, `.Type`, `.Name`, `.Tooltip`,
//! `.WorldPositionX/Y`, `.Icon`, `.RecentlyActivated` and `.IsInParty` (the movie's own names, read from its
//! constant pool). The movie counts the pins as consecutive members, so the pins past the map's are removed.

use anyhow::Result;
use dragonage::world_map::WorldMapState;
use flash::avm::HostValue;

use super::game::GameScreens;

/// The screen's name for `gui_manager::screen_movie`.
pub const SCREEN: &str = "worldmap";

/// The pins the movie is fed (a map's pins past this count are not shown).
pub const MAX_PINS: usize = 64;

pub use dragonage::world_map::TravelPath;

/// The token of the primary map's type (its id). The movie's observer on it builds the map (see [`open`]).
const PRIMARY_TYPE: &str = "WorldMap.PrimaryMap.Type";

/// The map image's name (`worldmap.dds`, the `Map` column of the same worldmaps.gda row).
const PRIMARY_IMAGE: &str = "worldmap";

/// The Fade's map (`fade_map.map`) with its travel table and image: the worldmaps.gda row "The Fade" (`TargetWPTable`
/// `target_wps_fade`, `Map` `fade_temp`). Read into `state` by [`load_fade`].
const FADE_TRAVEL: &str = "target_wps_fade";
const FADE_IMAGE: &str = "fade_temp";

/// The Fade's map movie (`fademap.gfx`): `OpenFadeMap` shows it in place of the world map's movie.
pub const FADE_SCREEN: &str = "fademap";

/// Load the primary map and its travel table into `state`, unless the map is loaded already. The primary is the
/// Wide Open World, or the underground or climax map when a script made it primary (`primary_alt`); the state keeps
/// what the scripts set before the window opens it.
pub fn load_primary(rm: &aurora::resman::ResMan, state: &mut WorldMapState) -> Result<()> {
    dragonage::world_map::awakening_default(state, rm);
    if state.primary.is_some() && state.travel.is_some() {
        return Ok(());
    }
    let (name, travel) = match state.primary_alt {
        Some(alt) => (alt.tag(), alt.travel()),
        None => (
            dragonage::world_map::WIDE_OPEN_WORLD_MAP,
            dragonage::world_map::WIDE_OPEN_TRAVEL,
        ),
    };
    let gda_type = aurora::filetype::from_extension("gda")
        .ok_or_else(|| anyhow::anyhow!("the GDA file type is unknown"))?;
    let map = dragonage::world_map::load_campaign_map(rm, name)?;
    let table = aurora::gda::Table::from_gda(&rm.get(travel, gda_type)?)?;
    state.primary = Some(map);
    state.travel = Some(dragonage::world_map::TravelTable::new(table));
    state.primary_is_fade = false;
    Ok(())
}

/// Make the Fade's map the primary map (`OpenFadeMap`), with its travel table, unless it is the primary already.
pub fn load_fade(rm: &aurora::resman::ResMan, state: &mut WorldMapState) -> Result<()> {
    if state.primary_is_fade && state.primary.is_some() && state.travel.is_some() {
        return Ok(());
    }
    let gda_type = aurora::filetype::from_extension("gda")
        .ok_or_else(|| anyhow::anyhow!("the GDA file type is unknown"))?;
    let map = dragonage::world_map::load_campaign_map(rm, dragonage::world_map::FADE_MAP)?;
    let table = aurora::gda::Table::from_gda(&rm.get(FADE_TRAVEL, gda_type)?)?;
    state.fold_wide_open_states();
    if let Some(previous) = state.primary.take() {
        if let Some(alt) = state.primary_alt {
            state.other_maps.insert(alt, previous);
        } else {
            state.wide = Some(previous);
        }
    }
    state.fade = Some(map.clone());
    state.primary = Some(map);
    state.travel = Some(dragonage::world_map::TravelTable::new(table));
    state.primary_is_fade = true;
    state.primary_alt = None;
    Ok(())
}

/// The attributes of the map, and of each pin up to [`MAX_PINS`]. `text` gives the TLK text of a string ref (the
/// pins' names and tooltips; empty when it has none). A `None` removes the attribute. `trail` is the path of a trip
/// in progress (its points' x and y, empty for none): the travel status is START while it has points.
pub fn values(
    state: &WorldMapState,
    text_of: &dyn Fn(u32) -> Option<String>,
    trail: Option<(&TravelPath, bool)>,
) -> Vec<(String, Option<HostValue>)> {
    let number = |v: f64| Some(HostValue::Number(v));
    let text = |s: &str| Some(HostValue::String(s.into()));
    let Some(map) = state.primary.as_ref() else {
        return Vec::new();
    };
    let mut values = vec![
        (
            "WorldMap.GUIStatus".to_string(),
            number(f64::from(state.gui_status)),
        ),
        (PRIMARY_TYPE.to_string(), number(f64::from(map.id))),
        (
            "WorldMap.LastClickedPinIndex".into(),
            number(f64::from(state.last_pin.unwrap_or(0))),
        ),
        // The movie loads the map image by this name (`UpdateWorldMap`: `GetCurrentMap().ResourceName`), which is the
        // worldmaps.gda row's `Map` column, not the map file's name.
        (
            "WorldMap.PrimaryMap.ResourceName".to_string(),
            text(if state.primary_is_fade {
                FADE_IMAGE
            } else {
                state.primary_alt.map_or(PRIMARY_IMAGE, |alt| alt.image())
            }),
        ),
        (
            "WorldMap.PrimaryMap.PlayerLocation.AreaTag".to_string(),
            text(state.player_area().unwrap_or("")),
        ),
    ];
    for i in 0..MAX_PINS {
        let base = format!("WorldMap.PrimaryMap.Locations.{i}");
        let Some(pin) = map.pins.get(i) else {
            // The movie counts the pins by the consecutive `Locations.<i>` values (GetNumMembers), so the first
            // missing index ends the list
            for field in [
                "",
                ".AreaTag",
                ".Tag",
                ".State",
                ".Type",
                ".Name",
                ".Tooltip",
                ".WorldPositionX",
                ".WorldPositionY",
                ".X",
                ".Y",
                ".Icon",
                ".RecentlyActivated",
                ".IsInParty",
            ] {
                values.push((format!("{base}{field}"), None));
            }
            continue;
        };
        let name = text_of(pin.name).unwrap_or_default();
        let tooltip = text_of(pin.tooltip).unwrap_or_default();
        values.push((base.clone(), number(f64::from(pin.index as u32))));
        values.push((format!("{base}.AreaTag"), text(&pin.area)));
        values.push((format!("{base}.Tag"), text(&pin.tag)));
        values.push((
            format!("{base}.State"),
            number(f64::from(state.state_of(i).unwrap_or(pin.state))),
        ));
        // The movie's `.Type` picks the pin image (`TABLE_MAP_PIN_IMAGES`): the pin's label 0x5dca
        values.push((format!("{base}.Type"), number(f64::from(pin.icon))));
        values.push((format!("{base}.Name"), text(&name)));
        values.push((format!("{base}.Tooltip"), text(&tooltip)));
        values.push((format!("{base}.WorldPositionX"), number(f64::from(pin.x))));
        values.push((format!("{base}.WorldPositionY"), number(f64::from(pin.y))));
        // The pin icon places itself from `.X` and `.Y` (its `_x` and `_y`), the map position of the pin.
        values.push((format!("{base}.X"), number(f64::from(pin.x))));
        values.push((format!("{base}.Y"), number(f64::from(pin.y))));
        values.push((format!("{base}.Icon"), number(f64::from(pin.icon))));
        // The new-pin marker: the movie shows it when it builds its pins (`UpdateWorldMap`, through `ShowNewPin`)
        // (a number: the movie tests `ToNumber(GetValue(...)) == 1`)
        let new = state.new_pins.contains(&pin.tag.to_ascii_lowercase());
        values.push((
            format!("{base}.RecentlyActivated"),
            number(if new { 1.0 } else { 0.0 }),
        ));
        values.push((format!("{base}.IsInParty"), Some(HostValue::Boolean(false))));
    }
    // The last Before point is the encounter icon. The movie draws it and the previous
    // dots immediately on resumption, then animates the remaining After points.
    let path = trail
        .map(|(path, _)| path)
        .or_else(|| state.paths.get(state.primary_tag()));
    let (before, after) = path.map_or((&[][..], &[][..]), |path| path.points.split_at(path.before));
    for (part, points) in [("Before", before), ("After", after)] {
        let base = format!("WorldMap.PrimaryMap.TravelPath{part}RandomEncounter");
        for (i, &(x, y)) in points.iter().enumerate() {
            values.push((format!("{base}.{i}"), number(i as f64)));
            values.push((format!("{base}.{i}.X"), number(x)));
            values.push((format!("{base}.{i}.Y"), number(y)));
        }
        // GetNumMembers stops at the first missing index.
        for field in ["", ".X", ".Y"] {
            values.push((format!("{base}.{}{field}", points.len()), None));
        }
    }
    let status = match trail {
        None => 0.0,
        Some((_, true)) => 1.0,
        Some((_, false)) => 2.0,
    };
    values.push(("WorldMap.GUITravelStatus".to_string(), number(status)));
    values
}

/// Open the map over the world with its values as the movie's defaults (it reads them while it starts), then drop
/// the defaults: the per-frame feed takes over (see [`feed`]). The new-pin markers of this opening are the pins that
/// turned ACTIVE since the last one (`recent`, moved into `new_pins`): the marker is shown once, not on each opening.
pub fn open(game: &mut GameScreens, state: &mut WorldMapState) -> Result<()> {
    state.new_pins = std::mem::take(&mut state.recent);
    let values = values(state, &|id| game.talk_text(id), None);
    for (name, value) in &values {
        match value {
            Some(value) => game.set_default(name, value.clone()),
            None => game.remove_default(name),
        }
    }
    // The defaults stay: the movie reads its map again while its intro scene runs, after the push returns (the area
    // map keeps its defaults the same way). The per-frame feed sets the live values.
    let result = game.open(SCREEN);
    // The movie builds its map image and its pins in `UpdateWorldMap`. Its observer on the map type did not run it
    // for the values the screen started with (the type did not change), so the port calls it here, as the area map
    // calls `Map.UpdateMap` each frame.
    if result.is_ok() {
        if let Some(vm) = game.screens_mut().vm_of(SCREEN) {
            if let Err(e) = vm.call_global("WorldMap.UpdateWorldMap", &[]) {
                eprintln!("error: the world map's UpdateWorldMap: {e:?}");
            }
        }
    }
    result
}

/// Feed the open map every frame: the player's place and the pins' states change while it is open (a trip ends,
/// a script sets a state), and the trail of the trip in progress (see [`values`]).
pub fn feed(game: &mut GameScreens, state: &WorldMapState, trail: Option<(&TravelPath, bool)>) {
    let values = values(state, &|id| game.talk_text(id), trail);
    for (name, value) in values {
        match value {
            Some(value) => game.set_value(&name, value),
            None => game.remove_value(&name),
        }
    }
}

/// The tokens `fademap.gfx` reads, from its constant pool: each pin `WorldMap.FadeMap.Locations.<i>` with `.Name`, `.State`,
/// `.LastState` and `.AreaTag`, and the player's area as `WorldMap.FadeMap.PlayerLocation.AreaTag` and
/// `WorldMap.PrimaryMap.PlayerLocation.AreaTag` (the movie reads both). The pins are the primary map's, which is the
/// Fade's while it is shown. `.LastState` is the state of the previous opening (`fade_seen`), so a pin or a branch that
/// unlocked since animates; on the first opening it is the state itself. GUESSED: the original's `LastState` is not read.
pub fn fade_values(
    state: &WorldMapState,
    text_of: &dyn Fn(u32) -> Option<String>,
) -> Vec<(String, Option<HostValue>)> {
    let number = |v: i32| Some(HostValue::Number(f64::from(v)));
    let text = |s: &str| Some(HostValue::String(s.into()));
    let Some(map) = state.primary.as_ref() else {
        return Vec::new();
    };
    let player = state.player_area().unwrap_or("");
    let mut values = vec![
        ("WorldMap.GUIStatus".to_string(), number(state.gui_status)),
        (
            "WorldMap.FadeMap.PlayerLocation.AreaTag".to_string(),
            text(player),
        ),
        (
            "WorldMap.PrimaryMap.PlayerLocation.AreaTag".to_string(),
            text(player),
        ),
    ];
    for i in 0..MAX_PINS {
        let base = format!("WorldMap.FadeMap.Locations.{i}");
        let Some(pin) = map.pins.get(i) else {
            for field in ["", ".Name", ".State", ".LastState", ".AreaTag"] {
                values.push((format!("{base}{field}"), None));
            }
            continue;
        };
        let now = state.state_of(i).unwrap_or(pin.state);
        values.push((base.clone(), number(i as i32)));
        values.push((
            format!("{base}.Name"),
            text(&text_of(pin.name).unwrap_or_default()),
        ));
        values.push((format!("{base}.State"), number(now)));
        values.push((
            format!("{base}.LastState"),
            number(state.fade_seen.get(i).copied().unwrap_or(now)),
        ));
        values.push((format!("{base}.AreaTag"), text(&pin.area)));
    }
    values
}

/// Open the Fade's map (`fademap.gfx`) over the world with its values as the movie's defaults. The pins' states are
/// remembered as the next opening's `.LastState`.
pub fn open_fade(game: &mut GameScreens, state: &mut WorldMapState) -> Result<()> {
    let values = fade_values(state, &|id| game.talk_text(id));
    for (name, value) in &values {
        match value {
            Some(value) => game.set_default(name, value.clone()),
            None => game.remove_default(name),
        }
    }
    let result = game.open(FADE_SCREEN);
    if let Some(map) = state.primary.as_ref() {
        state.fade_seen = (0..map.pins.len())
            .map(|i| state.state_of(i).unwrap_or(map.pins[i].state))
            .collect();
    }
    result
}

/// Feed the open Fade map every frame: the pins' states (a script sets one while it is open) and the player's place.
pub fn feed_fade(game: &mut GameScreens, state: &WorldMapState) {
    for (name, value) in fade_values(state, &|id| game.talk_text(id)) {
        match value {
            Some(value) => game.set_value(&name, value),
            None => game.remove_value(&name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pins the movie reads are `WorldMap.PrimaryMap.Locations.<i>`, the pins past the map's count are removed,
    /// and a pin's state is the script's when a script set one.
    #[test]
    fn the_pins_are_fed_by_index_with_the_states_the_scripts_set() {
        use dragonage::world_map::{Pin, WorldMapDef, STATE_ACTIVE, STATE_NOT_ACTIVE};
        let mut state = WorldMapState {
            primary: Some(WorldMapDef {
                name: "wide_open_world".into(),
                routes: Vec::new(),
                id: 1,
                pins: vec![
                    Pin {
                        index: 0,
                        area: "lot100ar_lothering".into(),
                        tag: "wml_wow_lothering".into(),
                        state: STATE_NOT_ACTIVE,
                        ..Pin::default()
                    },
                    Pin {
                        index: 1,
                        area: "arl100ar_redcliffe_village".into(),
                        tag: "wml_wow_redcliffe".into(),
                        state: STATE_NOT_ACTIVE,
                        ..Pin::default()
                    },
                ],
            }),
            gui_status: 1,
            player_locations: [("wide_open_world".into(), "lot100ar_lothering".into())].into(),
            ..WorldMapState::default()
        };
        state.set_state(1, STATE_ACTIVE);
        let no_text = |_: u32| None;
        let values = values(&state, &no_text, None);
        let get = |name: &str| {
            values
                .iter()
                .find(|(n, _)| n == name)
                .and_then(|(_, v)| v.clone())
        };
        assert_eq!(
            get("WorldMap.PrimaryMap.Locations.1.AreaTag"),
            Some(HostValue::String("arl100ar_redcliffe_village".into()))
        );
        assert_eq!(
            get("WorldMap.PrimaryMap.Locations.1.State"),
            Some(HostValue::Number(f64::from(STATE_ACTIVE)))
        );
        assert_eq!(
            get("WorldMap.PrimaryMap.Locations.0.State"),
            Some(HostValue::Number(f64::from(STATE_NOT_ACTIVE)))
        );
        assert_eq!(get("WorldMap.GUIStatus"), Some(HostValue::Number(1.0)));
        assert_eq!(
            get("WorldMap.PrimaryMap.Locations.2.AreaTag"),
            None,
            "past the map's pins"
        );
        assert!(values
            .iter()
            .any(|(n, v)| n == "WorldMap.PrimaryMap.Locations.2.AreaTag" && v.is_none()));
    }

    /// The Fade's movie reads `WorldMap.FadeMap.Locations.<i>`; `.LastState` is the state of the previous opening.
    #[test]
    fn the_fade_map_is_fed_by_its_own_tokens() {
        use dragonage::world_map::{Pin, WorldMapDef, STATE_ACTIVE, STATE_GRAYED_OUT};
        let mut state = WorldMapState {
            primary: Some(WorldMapDef {
                name: "fade_map".into(),
                routes: Vec::new(),
                id: 3,
                pins: vec![Pin {
                    index: 0,
                    area: "cir310ar_fade_burning_tower".into(),
                    tag: "wml_fad_burning".into(),
                    state: STATE_GRAYED_OUT,
                    ..Pin::default()
                }],
            }),
            primary_is_fade: true,
            player_locations: [("fade_map".into(), "cir300ar_fade".into())].into(),
            fade_seen: vec![STATE_GRAYED_OUT],
            ..WorldMapState::default()
        };
        state.set_state(0, STATE_ACTIVE);
        let values = fade_values(&state, &|_| None);
        let get = |name: &str| {
            values
                .iter()
                .find(|(n, _)| n == name)
                .and_then(|(_, v)| v.clone())
        };
        assert_eq!(
            get("WorldMap.FadeMap.Locations.0.State"),
            Some(HostValue::Number(f64::from(STATE_ACTIVE)))
        );
        assert_eq!(
            get("WorldMap.FadeMap.Locations.0.LastState"),
            Some(HostValue::Number(f64::from(STATE_GRAYED_OUT)))
        );
        assert_eq!(
            get("WorldMap.FadeMap.PlayerLocation.AreaTag"),
            Some(HostValue::String("cir300ar_fade".into()))
        );
        assert_eq!(get("WorldMap.FadeMap.Locations.1.AreaTag"), None);
    }

    /// A pin that turned ACTIVE with notify 0 feeds `.RecentlyActivated` as 1 (the movie's new-pin marker), the other
    /// pins as 0.
    #[test]
    fn a_new_active_pin_feeds_the_new_pin_marker() {
        use dragonage::world_map::{Pin, WorldMapDef, STATE_NOT_ACTIVE};
        let mut state = WorldMapState {
            primary: Some(WorldMapDef {
                name: "wide_open_world".into(),
                routes: Vec::new(),
                id: 1,
                pins: vec![
                    Pin {
                        index: 0,
                        tag: "wml_wow_lothering".into(),
                        state: STATE_NOT_ACTIVE,
                        ..Pin::default()
                    },
                    Pin {
                        index: 1,
                        tag: "wml_wow_redcliffe".into(),
                        state: STATE_NOT_ACTIVE,
                        ..Pin::default()
                    },
                ],
            }),
            ..WorldMapState::default()
        };
        state.set_state_notified(1, dragonage::world_map::STATE_ACTIVE, 0);
        // The map's opening takes the new pins (see `open`)
        state.new_pins = std::mem::take(&mut state.recent);
        let values = values(&state, &|_| None, None);
        let flag = |i: usize| {
            values
                .iter()
                .find(|(n, _)| *n == format!("WorldMap.PrimaryMap.Locations.{i}.RecentlyActivated"))
                .and_then(|(_, v)| v.clone())
        };
        assert_eq!(flag(1), Some(HostValue::Number(1.0)));
        assert_eq!(flag(0), Some(HostValue::Number(0.0)));
    }

    /// The same two lists are visible with active encounter, resumed and idle travel states.
    #[test]
    fn a_trail_feeds_the_path_and_the_start_status() {
        use dragonage::world_map::WorldMapDef;
        let mut state = WorldMapState {
            primary: Some(WorldMapDef {
                name: "wide_open_world".into(),
                routes: Vec::new(),
                id: 1,
                pins: Vec::new(),
            }),
            ..WorldMapState::default()
        };
        let no_text = |_: u32| None;
        let get = |values: &[(String, Option<HostValue>)], name: &str| {
            values
                .iter()
                .find(|(n, _)| n == name)
                .and_then(|(_, v)| v.clone())
        };
        let path = TravelPath {
            points: vec![(10.0, 20.0), (30.0, 40.0), (56.0, 60.0)],
            before: 2,
        };
        let on = values(&state, &no_text, Some((&path, true)));
        assert_eq!(
            get(
                &on,
                "WorldMap.PrimaryMap.TravelPathBeforeRandomEncounter.1.Y"
            ),
            Some(HostValue::Number(40.0))
        );
        assert_eq!(
            get(
                &on,
                "WorldMap.PrimaryMap.TravelPathBeforeRandomEncounter.2.X"
            ),
            None
        );
        assert_eq!(
            get(&on, "WorldMap.GUITravelStatus"),
            Some(HostValue::Number(1.0))
        );
        let resumed = values(&state, &no_text, Some((&path, false)));
        assert_eq!(
            get(
                &resumed,
                "WorldMap.PrimaryMap.TravelPathAfterRandomEncounter.0.X"
            ),
            Some(HostValue::Number(56.0))
        );
        assert_eq!(
            get(&resumed, "WorldMap.GUITravelStatus"),
            Some(HostValue::Number(2.0))
        );
        state.paths.insert("wide_open_world".into(), path);
        let off = values(&state, &no_text, None);
        assert_eq!(
            get(
                &off,
                "WorldMap.PrimaryMap.TravelPathAfterRandomEncounter.0.X"
            ),
            Some(HostValue::Number(56.0))
        );
        assert_eq!(
            get(&off, "WorldMap.GUITravelStatus"),
            Some(HostValue::Number(0.0))
        );
    }
}
