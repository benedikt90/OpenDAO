//! The world map: its pins (the `*.map` resources, MAPO GFF4 files), the travel table (`target_wps_*.gda`), and
//! the pins' states the scripts set (`SetWorldMapLocationStatus`).
//!
//! The map file (read from `wide_open_world.map`): a list of pins, each with the pin's tag, the area it opens, its
//! name and tooltip (talk strings), its position on the map image, its icon (a row of `map_pin_images.gda`), a
//! state, a terrain, and the waypoint of its own area that a trip arrives at by default. The pin labels are read from
//! the engine's MAPO pin reader (round 97, see the label note below).
//!
//! The travel table (read from the scripts' `GetWorldMapTargetWaypoint` lookup in `sp_module_travel`, which loops
//! over the rows and reads the column the destination names): a row is the area the trip starts in
//! (`SourceLocation`, the full area name), a column is the area the trip goes to (its header is the area name, then
//! a description: `Lot100ar_Lothering`), and the cell is the waypoint tag the player arrives at in the destination.
//! An empty cell or `****` is no route. The row `default` is the fallback for a source with no row.

use crate::det::HashMap;
use std::collections::{BTreeMap, BTreeSet};

use aurora::gda::Table;
use aurora::gff4::Gff4;
use aurora::Result;
use nwscript::ObjectId;

/// The pin states (the `STATE_*` constants of the `MapPinIcon` movie class). A pin in `STATE_ACTIVE` is one a
/// trip can go to.
pub const STATE_NOT_ACTIVE: i32 = 1;
pub const STATE_ACTIVE: i32 = 2;
pub const STATE_GRAYED_OUT: i32 = 3;
pub const STATE_UNLOCKABLE: i32 = 4;
pub const STATE_COMPLETED: i32 = 5;
pub const STATE_DESTROYED: i32 = 6;

// GFF4 field labels of a MAPO file. The labels are the u32 ids the file's fields carry: the dump prints a label as the
// hex of its bytes (`0xc05d0000` is the id 0x5dc0). The pin labels are read from the engine's MAPO pin reader
// (`DAOrigins.exe` 0x7f6ce0): 0x5dc3 is the movie's `.State` (the pin object's `State` property at +0x88), 0x5dca its
// `.Type` (the `Type` property at +0x74, the row of `map_pin_images.gda`), and 0x5dc9 a plain int at +0x84 that the
// pin click sends in the BEGIN_TRAVEL event (the terrain, `terrain_types.gda`). Rounds 93 to 96 had them as type,
// icon and state.
const LABEL_NAME: u32 = 0x5dc0;
const LABEL_ID: u32 = 0x5dc1;
const LABEL_PINS: u32 = 0x5dc2;
const LABEL_PIN_STATE: u32 = 0x5dc3;
const LABEL_PIN_X: u32 = 0x5dc4;
const LABEL_PIN_Y: u32 = 0x5dc5;
const LABEL_PIN_NAME: u32 = 0x5dc6;
const LABEL_PIN_TAG: u32 = 0x5dc7;
const LABEL_PIN_AREA: u32 = 0x5dc8;
const LABEL_PIN_TERRAIN: u32 = 0x5dc9;
const LABEL_PIN_ICON: u32 = 0x5dca;
const LABEL_PARENT: u32 = 0x5dcc;
const LABEL_PIN_WAYPOINT: u32 = 0x5dcd;
const LABEL_PIN_TOOLTIP: u32 = 0x5dd4;
// The route list of a MAPO file (label 0x5dce, 31 routes in `wide_open_world.map`): the roads between two pins, each a
// polyline in the map's coordinates. Not read by the reader of pass 97; pass 655 found them (the trail follows them).
const LABEL_ROUTES: u32 = 0x5dce;
const LABEL_ROUTE_FROM: u32 = 0x5dcf;
const LABEL_ROUTE_TO: u32 = 0x5dd0;
const LABEL_ROUTE_POINTS: u32 = 0x5dd1;
const LABEL_ROUTE_X: u32 = 0x5dd2;
const LABEL_ROUTE_Y: u32 = 0x5dd3;

/// One pin of the world map.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Pin {
    /// The pin's index in the map (the `Locations` index the movie reads).
    pub index: usize,
    pub tag: String,
    /// The area the pin opens (its `AreaTag`).
    pub area: String,
    /// The waypoint of the pin's own area that a trip arrives at by default (the file's value).
    pub waypoint: String,
    /// The pin's name and tooltip: TLK string refs.
    pub name: u32,
    pub tooltip: u32,
    pub x: i32,
    pub y: i32,
    /// The pin's `Type` (the movie's `.Type`, label 0x5dca): the icon, a row of `map_pin_images.gda`.
    pub icon: i32,
    /// The pin's terrain (label 0x5dc9, `pin+0x84`): the BEGIN_TRAVEL event carries it as the trip's integer 0 (the
    /// pin the party is at) and 1 (the pin it goes to), and the module's travel script looks the terrain up.
    pub terrain: i32,
    /// The state the file gives (label 0x5dc3, the movie's `.State`). The scripts change it at run time (see
    /// [`WorldMapState`]).
    pub state: i32,
}

/// A road between two pins of a map: the tags of its ends and the polyline between them, from `from` to `to`, in the
/// map's coordinates (the points between the two pin positions, which are not part of it).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Route {
    pub from: String,
    pub to: String,
    pub points: Vec<(f64, f64)>,
}

/// A world map: its id and its pins. `name` is the file's name label, which the reader does not find in the
/// install's files (it reads empty); the resource name is the map's name.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WorldMapDef {
    pub name: String,
    pub id: i32,
    pub pins: Vec<Pin>,
    /// The roads between pins (`LABEL_ROUTES`).
    pub routes: Vec<Route>,
}

impl WorldMapDef {
    /// Native 0x7c60b0 assigns each road a cost equal to its number of authored points.
    /// 0x7c57e0 takes the first lowest-cost unsettled pin in map order. 0x7c7720 then
    /// emits only the authored dots, reversing a road when traversed backwards.
    pub fn route_between(&self, from: &str, to: &str) -> Option<Vec<(f64, f64)>> {
        let index = |tag: &str| {
            self.pins
                .iter()
                .position(|p| p.tag.eq_ignore_ascii_case(tag))
        };
        let (from, to) = (index(from)?, index(to)?);
        let mut edges = vec![Vec::new(); self.pins.len()];
        for road in &self.routes {
            if let (Some(a), Some(b)) = (index(&road.from), index(&road.to)) {
                edges[a].push((b, road, true));
                edges[b].push((a, road, false));
            }
        }
        let mut distance = vec![usize::MAX; self.pins.len()];
        let mut settled = vec![false; self.pins.len()];
        let mut previous = vec![None; self.pins.len()];
        distance[from] = 0;
        loop {
            let pin = (0..self.pins.len())
                .filter(|&i| !settled[i] && distance[i] != usize::MAX)
                .min_by_key(|&i| (distance[i], i))?;
            if pin == to {
                break;
            }
            settled[pin] = true;
            for &(next, road, forward) in &edges[pin] {
                let cost = distance[pin] + road.points.len();
                if cost < distance[next] {
                    distance[next] = cost;
                    previous[next] = Some((pin, road, forward));
                }
            }
        }
        let mut chain = Vec::new();
        let mut pin = to;
        while pin != from {
            let (parent, road, forward) = previous[pin]?;
            chain.push((road, forward));
            pin = parent;
        }
        let mut points = Vec::with_capacity(distance[to]);
        for (road, forward) in chain.into_iter().rev() {
            if forward {
                points.extend_from_slice(&road.points);
            } else {
                points.extend(road.points.iter().rev().copied());
            }
        }
        Some(points)
    }
}

/// Read a world map from the bytes of a `*.map` resource.
pub fn read_map(data: &[u8]) -> Result<WorldMapDef> {
    read_map_fields(&Gff4::parse(data.to_vec())?)
}

/// Read the map and append the locations and roads from installed MAPO extensions.
/// Native map construction reads the parent resource at 0x7c8f20. In the original
/// save, the Shale and Ostagar offer pins follow the base pins in mount order.
pub fn load_campaign_map(resources: &aurora::resman::ResMan, name: &str) -> Result<WorldMapDef> {
    let map_type = aurora::filetype::from_extension("map").expect("registered MAPO type");
    let mut map = read_map_fields(&Gff4::parse(resources.get(name, map_type)?)?)?;
    for overlay in resources.campaign_maps() {
        if overlay.eq_ignore_ascii_case(name) {
            continue;
        }
        // An unreadable optional extension cannot remove the underlying campaign map.
        let Ok(file) = resources.get(overlay, map_type).and_then(Gff4::parse) else {
            continue;
        };
        if file
            .top_level()
            .get_string(LABEL_PARENT)
            .ok()
            .flatten()
            .is_some_and(|parent| parent.eq_ignore_ascii_case(name))
        {
            let Ok(extension) = read_map_fields(&file) else {
                continue;
            };
            for mut pin in extension.pins {
                pin.index = map.pins.len();
                map.pins.push(pin);
            }
            map.routes.extend(extension.routes);
        }
    }
    Ok(map)
}

fn read_map_fields(gff: &Gff4) -> Result<WorldMapDef> {
    let top = gff.top_level();
    let mut map = WorldMapDef {
        name: top.get_string(LABEL_NAME)?.unwrap_or_default(),
        id: top.get_sint(LABEL_ID)?.unwrap_or(0) as i32,
        pins: Vec::new(),
        routes: Vec::new(),
    };
    for route in top
        .get_struct_list(LABEL_ROUTES)?
        .unwrap_or_default()
        .iter()
        .flatten()
    {
        let mut points = Vec::new();
        for point in route
            .get_struct_list(LABEL_ROUTE_POINTS)?
            .unwrap_or_default()
            .iter()
            .flatten()
        {
            let x = point.get_sint(LABEL_ROUTE_X)?.unwrap_or(0);
            let y = point.get_sint(LABEL_ROUTE_Y)?.unwrap_or(0);
            points.push((x as f64, y as f64));
        }
        map.routes.push(Route {
            from: route.get_string(LABEL_ROUTE_FROM)?.unwrap_or_default(),
            to: route.get_string(LABEL_ROUTE_TO)?.unwrap_or_default(),
            points,
        });
    }
    let pins = top.get_struct_list(LABEL_PINS)?.unwrap_or_default();
    for (index, pin) in pins.iter().enumerate() {
        let Some(pin) = pin else { continue };
        map.pins.push(Pin {
            index,
            tag: pin.get_string(LABEL_PIN_TAG)?.unwrap_or_default(),
            area: pin.get_string(LABEL_PIN_AREA)?.unwrap_or_default(),
            waypoint: pin.get_string(LABEL_PIN_WAYPOINT)?.unwrap_or_default(),
            name: pin.get_talk_string(LABEL_PIN_NAME)?.map_or(0, |(id, _)| id),
            tooltip: pin
                .get_talk_string(LABEL_PIN_TOOLTIP)?
                .map_or(0, |(id, _)| id),
            x: pin.get_sint(LABEL_PIN_X)?.unwrap_or(0) as i32,
            y: pin.get_sint(LABEL_PIN_Y)?.unwrap_or(0) as i32,
            icon: pin.get_sint(LABEL_PIN_ICON)?.unwrap_or(0) as i32,
            terrain: pin.get_sint(LABEL_PIN_TERRAIN)?.unwrap_or(0) as i32,
            state: pin.get_sint(LABEL_PIN_STATE)?.unwrap_or(0) as i32,
        });
    }
    Ok(map)
}

/// The travel table of one world map (a `target_wps_*.gda`).
#[derive(Debug, Clone)]
pub struct TravelTable {
    table: Table,
}

impl TravelTable {
    pub fn new(table: Table) -> TravelTable {
        TravelTable { table }
    }

    /// The waypoint tag the trip arrives at in `target` when it starts in `source` (area names, any case). None when
    /// there is no route: no column for the target, an empty or `****` cell, or no row for the source (the `default`
    /// row is then read).
    pub fn arrival(&self, source: &str, target: &str) -> Option<String> {
        let column = self.column_of(target)?;
        let row = self.row_of(source).or_else(|| self.row_of("default"))?;
        let cell = self.table.row(row)?.string(column).trim();
        (!cell.is_empty() && cell != "****").then(|| cell.to_string())
    }

    /// The index of the row whose `SourceLocation` is `source`.
    fn row_of(&self, source: &str) -> Option<usize> {
        let column = self.table.column_index("SourceLocation")?;
        (0..self.table.row_count()).find(|&i| {
            self.table
                .row(i)
                .is_some_and(|r| r.string(column).eq_ignore_ascii_case(source))
        })
    }

    /// The index of the column for the area `target`: its header is the area name, then a description.
    fn column_of(&self, target: &str) -> Option<usize> {
        let target = target.to_ascii_lowercase();
        let prefix = format!("{target}_");
        self.table.headers().iter().position(|h| {
            let h = h.to_ascii_lowercase();
            h == target || h.starts_with(&prefix)
        })
    }
}

/// The Fade's world map (`fade_map.map`, the `worldmaps.gda` row "The Fade"): the map the Fade pedestal opens
/// (`OpenFadeMap`). Its pins are numbered from [`FADE_PIN_BASE`] in the scripts' pin indices, so a script's pin
/// state lands on the Fade map whichever map is open.
pub const FADE_MAP: &str = "fade_map";
pub const FADE_PIN_BASE: usize = 1000;
/// The Wide Open World's pins are numbered from this base in the scripts' pin indices while an alternate map (Denerim's
/// city map, the underground map) is the primary: the pins are not the primary's, but a quest taken in Denerim switches
/// one on (the Denerim board's civil war quest, `wml_lc_civil_war`), so a script's pin state lands on the wide map's
/// states whichever map is primary (pass 697).
pub const WIDE_PIN_BASE: usize = 2000;

/// The Wide Open World's map file and its travel table (the `worldmaps.gda` row 1).
pub const WIDE_OPEN_WORLD_MAP: &str = "wide_open_world";
pub const WIDE_OPEN_TRAVEL: &str = "target_wps_wow";
/// The underground map (`underground_map.map`, the `worldmaps.gda` row "Underground"): the primary map the Deep Roads'
/// areas set with `SetWorldMapPrimary`, named by the object `underground_map`. Its pins are the Deep Roads' trips
/// (`wml_und_*`, such as the Orzammar commons and the Anvil), and its travel table is `target_wps_underground`.
pub const UNDERGROUND_MAP: &str = "underground_map";
pub const UNDERGROUND_TRAVEL: &str = "target_wps_underground";
/// The underground map's image (the row's `Map` column, the name the movie loads it by).
pub const UNDERGROUND_IMAGE: &str = "underground";
/// The Denerim climax map (`denerim_climax.map`, the `worldmaps.gda` row "Denerim - Climax"): the primary map the city
/// gates' area script (`cli400ar`, event 39) sets with `SetWorldMapPrimary`, named by the object `denerim_climax`. Its
/// pins are the final battle's trips (`wml_cli_*`: the gates, the Alienage, the market, the palace district, Fort
/// Drakon), its travel table is `target_wps_climax_denerim` and its image the Denerim map's (`denerim`).
pub const CLIMAX_MAP: &str = "denerim_climax";
pub const CLIMAX_TRAVEL: &str = "target_wps_climax_denerim";
pub const CLIMAX_IMAGE: &str = "denerim";
/// The Denerim city map (`denerim.map`, the `worldmaps.gda` row 2 "Denerim"): the primary map from the moment the
/// party has been in a Denerim area. `denpt_map` (plot `9CC87B35...`, flag 17 `DEN_MAP__ACTIVATE_CITY_MAP`, set by
/// `sp_module_travel` when the world map closes in a `den*` area) names it with `GetObjectByTag("denerim")`, makes it
/// primary and the Wide Open World secondary; flag 18 undoes that. Its pins are the districts (`wml_den_market`,
/// `wml_den_alienage`, `wml_den_arl_estate`, ...), its travel table is `target_wps_denerim` and its image `denerim`.
/// The real saves made in Denerim (`SAVEGAME_WORLDMAP_PRIMARY`, label 16781) name it `denerim` (Slot_15 to 17 of the
/// sample saves).
pub const DENERIM_MAP: &str = "denerim";
pub const DENERIM_TRAVEL: &str = "target_wps_denerim";
pub const DENERIM_IMAGE: &str = "denerim";
/// The Awakening map (`gxa_world_map.map`, the `worldmaps_gxa` row 10 "Expansion Pack 1 Map", pass 796): the primary map the
/// expansion's module scripts set (`gxa_module_start` and `gxa_module_travel` call `SetWorldMapPrimary` on the object
/// `GetObjectByTag("gxa_world_map")`). Its pins are `wml_gxa_*` (Blackmarsh, Amaranthine, Vigil's Keep, the Wending Wood,
/// the Conspiracy farm ...), its travel table is `target_wps_gxa`, its random trips `enc_trips_gxa` (read by the
/// travel script by name) and its image `ep1_worldmap` (the row's `Map` column; the install has nine localised copies).
/// The file exists only in the Awakening mount, so an Origins game never loads it.
pub const AWAKENING_MAP: &str = "gxa_world_map";
pub const AWAKENING_TRAVEL: &str = "target_wps_gxa";
pub const AWAKENING_IMAGE: &str = "ep1_worldmap";

/// A map a script makes primary in place of the Wide Open World (`SetWorldMapPrimary`; the Fade's map is opened by
/// `OpenFadeMap` and is not one of these).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AltMap {
    Underground,
    Climax,
    Denerim,
    Awakening,
}

impl AltMap {
    /// The map a map tag (or a save's map name) names, if it is one of these.
    pub fn from_tag(tag: &str) -> Option<AltMap> {
        match tag {
            UNDERGROUND_MAP => Some(AltMap::Underground),
            CLIMAX_MAP => Some(AltMap::Climax),
            DENERIM_MAP => Some(AltMap::Denerim),
            AWAKENING_MAP => Some(AltMap::Awakening),
            _ => None,
        }
    }

    pub fn tag(self) -> &'static str {
        match self {
            AltMap::Underground => UNDERGROUND_MAP,
            AltMap::Climax => CLIMAX_MAP,
            AltMap::Denerim => DENERIM_MAP,
            AltMap::Awakening => AWAKENING_MAP,
        }
    }

    /// The map's travel table (its `worldmaps.gda` `TargetWPTable`).
    pub fn travel(self) -> &'static str {
        match self {
            AltMap::Underground => UNDERGROUND_TRAVEL,
            AltMap::Climax => CLIMAX_TRAVEL,
            AltMap::Denerim => DENERIM_TRAVEL,
            AltMap::Awakening => AWAKENING_TRAVEL,
        }
    }

    /// The map's image (the row's `Map` column).
    pub fn image(self) -> &'static str {
        match self {
            AltMap::Underground => UNDERGROUND_IMAGE,
            AltMap::Climax => CLIMAX_IMAGE,
            AltMap::Denerim => DENERIM_IMAGE,
            AltMap::Awakening => AWAKENING_IMAGE,
        }
    }
}

/// The first id of the map handles: the object a script holds for a world map, as `GetObjectByTag` gives it for the
/// map's tag (see [`map_handle`]). It lies below the pin handles.
const MAP_HANDLE_BASE: u32 = 0x7D00_0000;
/// The map tags a script names with `GetObjectByTag`, in handle order.
const MAP_TAGS: [&str; 6] = [
    WIDE_OPEN_WORLD_MAP,
    UNDERGROUND_MAP,
    CLIMAX_MAP,
    DENERIM_MAP,
    FADE_MAP,
    AWAKENING_MAP,
];

/// The handle a script holds for the world map with `tag`, when it is one of the maps the scripts name.
pub fn map_handle(tag: &str) -> Option<ObjectId> {
    let index = MAP_TAGS.iter().position(|t| *t == tag)?;
    Some(ObjectId(MAP_HANDLE_BASE + index as u32))
}

/// The map tag a [`map_handle`] stands for, if `id` is one.
pub fn map_tag_of_handle(id: ObjectId) -> Option<&'static str> {
    let index = usize::try_from(id.0.checked_sub(MAP_HANDLE_BASE)?).ok()?;
    MAP_TAGS.get(index).copied()
}

/// The native route is split once, then reused when the party leaves the encounter.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TravelPath {
    pub points: Vec<(f64, f64)>,
    pub before: usize,
}

impl TravelPath {
    /// 0x7c7ad8 moves a random prefix in the middle third of the authored dots to the
    /// encounter list. Without a road, 0x7c7b91 puts one marker halfway between the pins.
    pub fn new(
        mut points: Vec<(f64, f64)>,
        encounter: bool,
        midpoint: Option<(f64, f64)>,
        rng: &mut u32,
    ) -> Self {
        let before = if !encounter {
            0
        } else if points.is_empty() {
            points.extend(midpoint);
            points.len()
        } else {
            *rng = rng.wrapping_mul(214013).wrapping_add(2531011);
            let roll = ((*rng >> 16) & 0x7fff) as usize;
            let third = points.len() / 3;
            third + 1 + roll % (points.len() - 2 * third)
        };
        Self { points, before }
    }
}

/// Persistent pin fields used by the map movie and the native save writer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PinHistory {
    pub last_state: i32,
    pub activated: bool,
}

/// The world map as the scripts leave it: the primary map, the player's area, and the pin states the scripts set
/// (by pin index), over the file's states.
#[derive(Debug, Default, Clone)]
pub struct WorldMapState {
    /// The primary map (`SetWorldMapPrimary`, the map `OpenPrimaryWorldMap` shows).
    pub primary: Option<WorldMapDef>,
    /// The area the player is on the map (`SetWorldMapPlayerLocation`).
    pub player_locations: BTreeMap<String, String>,
    pub paths: BTreeMap<String, TravelPath>,
    pub last_pin: Option<u32>,
    /// A new selection is resolved against the final saved map, including pins from other packages.
    pub selected_pin: Option<(&'static str, String)>,
    /// Script-controlled GUIStatus passed to the shipped map movies (0 unavailable, 1 read-only, 2 usable).
    pub gui_status: i32,
    /// Map tag selected by the manager, including its initial empty selection.
    pub selected_primary: Option<String>,
    /// Maps registered at the start of a base campaign, in native registration order.
    pub initial_map_order: Vec<String>,
    /// Map definitions used to resolve script handles for maps other than the active one.
    pub other_maps: HashMap<AltMap, WorldMapDef>,
    /// The states the scripts set, by pin index (on the Wide Open World, or on the Fade when `primary_is_fade`).
    pub states: HashMap<usize, i32>,
    /// The map `primary` is when it is not the Wide Open World (`SetWorldMapPrimary` with `underground_map` or
    /// `denerim_climax`).
    pub primary_alt: Option<AltMap>,
    /// The tag of the secondary map the scripts named (`SetWorldMapSecondary`, 0x4591 of `denpt_map`): the map the movie's
    /// swap button (`WorldMapSwapMaps`) shows. `None` until a script names one (a loaded save does not keep it): the
    /// Wide Open World then.
    pub secondary: Option<&'static str>,
    /// The states the scripts set on the alternate maps, by map and pin index (kept apart from `states`, whose indices
    /// are the Wide Open World's).
    pub alt_states: HashMap<AltMap, HashMap<usize, i32>>,
    /// The states the save holds, by lower-case pin tag (a loaded save replaces the states the scripts set at load).
    pub saved: HashMap<String, i32>,
    /// The states the save holds for the alternate map that is primary, by lower-case pin tag. Kept apart from `saved`,
    /// which is the Wide Open World's: it is written back to the save's Wide Open World record.
    pub saved_alt: HashMap<String, i32>,
    /// The primary map's travel table (its `TargetWPTable`).
    pub travel: Option<TravelTable>,
    /// The Fade's map, read for the scripts (its pins are the indices from [`FADE_PIN_BASE`]).
    pub fade: Option<WorldMapDef>,
    /// The Wide Open World's map, read for the scripts while an alternate map is primary (its pins are the indices from
    /// [`WIDE_PIN_BASE`]; their states are the saved ones, by tag, which the wide map shows again once it is primary).
    pub wide: Option<WorldMapDef>,
    /// Whether `primary` is the Fade's map (`OpenFadeMap`): then the primary's pin indices are the Fade's.
    pub primary_is_fade: bool,
    /// The states the scripts set on the Fade map, by its pin index (the save does not hold them yet).
    pub fade_states: HashMap<usize, i32>,
    /// The Fade pins' states as the `fademap` movie last showed them (by pin index): its `.LastState`, which the
    /// movie compares with `.State` to animate a pin or a branch that unlocked since.
    pub fade_seen: Vec<i32>,
    /// The pins that turned ACTIVE with notify 0 since the map last opened, by lower-case pin tag (the new-pin marker,
    /// `RecentlyActivated`). Taken into `new_pins` when the map opens.
    pub recent: BTreeSet<String>,
    pub history: BTreeMap<String, PinHistory>,
    /// The pins the open map shows with the new-pin marker, by lower-case pin tag: `recent` as it was when the map
    /// opened. The movie reads the flag while its intro runs, so the marker is fed for the whole opening.
    pub new_pins: BTreeSet<String>,
}

/// What [`WorldMapState::save_extras`] gives the save writer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SaveExtras {
    pub gui_status: i32,
    pub selected_primary: Option<String>,
    pub initial_maps: Vec<(String, Vec<(String, i32)>)>,
    pub names: HashMap<String, u32>,
    pub object_ids: HashMap<String, ObjectId>,
    pub recent: BTreeSet<String>,
    pub history: BTreeMap<String, PinHistory>,
    pub player_locations: BTreeMap<String, String>,
    pub paths: BTreeMap<String, TravelPath>,
    pub last_pin: Option<u32>,
    pub secondary: Option<&'static str>,
    pub changed_map_pins: BTreeMap<String, Vec<(String, i32)>>,
}

impl WorldMapState {
    /// A retail New Game owns these map objects before any script selects a primary map.
    pub(crate) fn register_base_maps(&mut self, resources: &aurora::resman::ResMan) {
        if !load_primary_for_scripts(self, resources) {
            return;
        }
        let map_type = aurora::filetype::from_extension("map").expect("registered MAPO type");
        self.initial_map_order.clear();
        if resources.has("exodus_test_map", map_type) {
            self.initial_map_order.push(String::new());
        }
        for tag in [
            CLIMAX_MAP,
            WIDE_OPEN_WORLD_MAP,
            DENERIM_MAP,
            FADE_MAP,
            UNDERGROUND_MAP,
        ] {
            if self.definition(tag).is_some() {
                self.initial_map_order.push(tag.into());
            }
        }
        self.selected_primary = Some(String::new());
    }

    pub fn primary_tag(&self) -> &'static str {
        if self.primary_is_fade {
            FADE_MAP
        } else {
            self.primary_alt.map_or(WIDE_OPEN_WORLD_MAP, AltMap::tag)
        }
    }

    pub fn select_travel_pin(&mut self, index: usize) {
        if let Some(pin) = self.primary.as_ref().and_then(|map| map.pins.get(index)) {
            self.selected_pin = Some((self.primary_tag(), pin.tag.clone()));
            self.last_pin = Some(index as u32);
        }
    }

    pub fn player_area(&self) -> Option<&str> {
        self.player_locations
            .get(self.primary_tag())
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }

    /// Native 0x700a90 refreshes the primary and secondary markers using the current area.
    /// A camp or interior without a matching pin leaves the last location on that map intact.
    pub(crate) fn entered_area(&mut self, area: &str, resources: &aurora::resman::ResMan) {
        let primary = self
            .selected_primary
            .as_deref()
            .unwrap_or(self.primary_tag())
            .to_owned();
        for tag in [Some(primary.as_str()), self.secondary]
            .into_iter()
            .flatten()
        {
            if tag.is_empty() {
                continue;
            }
            if self.definition(tag).is_none() && self.secondary == Some(tag) {
                load_primary_for_scripts(self, resources);
            }
            if let Some(pin) = self.definition(tag).and_then(|map| {
                map.pins
                    .iter()
                    .find(|pin| pin.area.eq_ignore_ascii_case(area))
            }) {
                self.player_locations.insert(tag.into(), pin.area.clone());
            }
        }
    }

    pub fn set_primary_player_area(&mut self, area: String) {
        self.player_locations
            .insert(self.primary_tag().into(), area);
    }

    /// Native 0x7c68e0 accepts a location only when its map contains that pin.
    pub(crate) fn set_player_pin(&mut self, map: ObjectId, pin: ObjectId) {
        let (Some(tag), Some(index)) = (map_tag_of_handle(map), pin_index_of_handle(pin)) else {
            return;
        };
        let Some((owner, _)) = self.pin_address(index) else {
            return;
        };
        if owner == tag {
            if let Some(pin) = self.pin_at(index) {
                self.player_locations.insert(tag.into(), pin.area.clone());
            }
        }
    }

    // UI indices are local to the displayed map. Script handles retain their map even after a swap.
    fn pin_address(&self, index: usize) -> Option<(&'static str, usize)> {
        let tag = match index / FADE_PIN_BASE {
            0 => self.primary_tag(),
            1 => FADE_MAP,
            2 => WIDE_OPEN_WORLD_MAP,
            3 => UNDERGROUND_MAP,
            4 => CLIMAX_MAP,
            5 => DENERIM_MAP,
            6 => AWAKENING_MAP,
            _ => return None,
        };
        Some((tag, index % FADE_PIN_BASE))
    }

    fn definition(&self, tag: &str) -> Option<&WorldMapDef> {
        if tag == self.primary_tag() && self.primary.is_some() {
            return self.primary.as_ref();
        }
        match tag {
            FADE_MAP => self.fade.as_ref(),
            WIDE_OPEN_WORLD_MAP => self.wide.as_ref(),
            _ => self.other_maps.get(&AltMap::from_tag(tag)?),
        }
    }

    pub fn pin_at(&self, index: usize) -> Option<&Pin> {
        let (tag, local) = self.pin_address(index)?;
        self.definition(tag)?.pins.get(local)
    }

    /// The native movie click looks up its source area on the currently displayed map (0x700d11).
    pub fn travel_source(&self, area: &str) -> Option<(ObjectId, &Pin)> {
        let pin = self.pin_for_area(area)?;
        let index = Self::script_index(self.primary_tag(), pin.index)?;
        Some((pin_handle(index), pin))
    }

    fn script_index(tag: &str, local: usize) -> Option<usize> {
        let block = match tag {
            FADE_MAP => 1,
            WIDE_OPEN_WORLD_MAP => 2,
            UNDERGROUND_MAP => 3,
            CLIMAX_MAP => 4,
            DENERIM_MAP => 5,
            AWAKENING_MAP => 6,
            _ => return None,
        };
        (local < FADE_PIN_BASE).then_some(block * FADE_PIN_BASE + local)
    }

    pub(crate) fn script_pin(&self, pin_tag: &str) -> Option<ObjectId> {
        MAP_TAGS.iter().find_map(|tag| {
            let map = self.definition(tag)?;
            let local = map
                .pins
                .iter()
                .position(|pin| pin.tag.eq_ignore_ascii_case(pin_tag))?;
            Self::script_index(tag, local).map(pin_handle)
        })
    }

    /// Whether `area` is one of the Fade's areas: the Fade map's pins open them, and the Fade's areas are the
    /// module's `cir3xx` areas (the Raw Fade, the islands, the companions' dreams).
    pub fn is_fade_area(&self, area: &str) -> bool {
        let area = area.to_ascii_lowercase();
        area.starts_with("cir3")
            || self
                .fade
                .as_ref()
                .is_some_and(|m| m.pins.iter().any(|p| p.area.eq_ignore_ascii_case(&area)))
    }

    /// The state of pin `index`: the script's state, else the file's.
    pub fn state_of(&self, index: usize) -> Option<i32> {
        let (tag, local) = self.pin_address(index)?;
        let pin = self.pin_at(index)?;
        let (script, saved) = match tag {
            FADE_MAP => (Some(&self.fade_states), &self.saved_alt),
            WIDE_OPEN_WORLD_MAP => (Some(&self.states), &self.saved),
            _ => (
                self.alt_states.get(&AltMap::from_tag(tag)?),
                &self.saved_alt,
            ),
        };
        Some(
            script
                .and_then(|states| states.get(&local))
                .copied()
                .or_else(|| saved.get(&pin.tag.to_ascii_lowercase()).copied())
                .unwrap_or(pin.state),
        )
    }

    /// Put the states a save holds (by pin tag) in place of the states set at load: the script states of this
    /// session (`states` and `alt_states`) are dropped, so the save's states show, and the file's states stay
    /// for the other pins. `saved_alt` is the save's pin states of the alternate map that is primary, if one is.
    pub fn restore_saved_states(&mut self, saved: &[(String, i32)], saved_alt: &[(String, i32)]) {
        let by_tag = |pins: &[(String, i32)]| {
            pins.iter()
                .map(|(tag, state)| (tag.to_ascii_lowercase(), *state))
                .collect()
        };
        self.states.clear();
        self.alt_states.clear();
        self.fade_states.clear();
        self.saved = by_tag(saved);
        self.saved_alt = by_tag(saved_alt);
    }

    /// Wide Open World states in map order. The last selected pin is an index into
    /// this sequence. A loaded save keeps any additional pins during the record merge.
    pub fn wide_open_pin_states(&self) -> Vec<(String, i32)> {
        if let Some(map) = self
            .primary
            .as_ref()
            .filter(|_| !self.primary_is_fade && self.primary_alt.is_none())
        {
            return map
                .pins
                .iter()
                .enumerate()
                .filter_map(|(index, pin)| Some((pin.tag.clone(), self.state_of(index)?)))
                .collect();
        }
        // An inactive map may have only the states restored by tag. The snapshot
        // merges these back onto the original ordered records.
        let mut saved: Vec<_> = self
            .saved
            .iter()
            .map(|(tag, state)| (tag.clone(), *state))
            .collect();
        saved.sort_unstable();
        saved
    }

    /// What a save's map record holds besides the pin states: each pin's name (a talk-table reference, by pin tag, over the
    /// primary and the Wide Open World's pins), the tags of the pins newly activated (the new-pin marker), and where the
    /// player is: the area, and the position of the primary map's pin for it (the record's travel point).
    pub fn save_extras(&self) -> SaveExtras {
        let mut extras = SaveExtras {
            gui_status: self.gui_status,
            ..SaveExtras::default()
        };
        extras.selected_primary.clone_from(&self.selected_primary);
        for tag in &self.initial_map_order {
            let pins = self
                .definition(tag)
                .map(|map| {
                    map.pins
                        .iter()
                        .enumerate()
                        .map(|(local, pin)| {
                            let state = Self::script_index(tag, local)
                                .and_then(|i| self.state_of(i))
                                .unwrap_or(pin.state);
                            (pin.tag.clone(), state)
                        })
                        .collect()
                })
                .unwrap_or_default();
            extras.initial_maps.push((tag.clone(), pins));
        }
        if self.initial_map_order.iter().any(String::is_empty) {
            extras.object_ids.insert(
                String::new(),
                ObjectId(MAP_HANDLE_BASE + MAP_TAGS.len() as u32),
            );
        }
        for tag in MAP_TAGS {
            let Some(map) = self.definition(tag) else {
                continue;
            };
            extras
                .object_ids
                .insert(tag.to_owned(), map_handle(tag).unwrap());
            for (local, pin) in map.pins.iter().enumerate() {
                extras.names.insert(pin.tag.clone(), pin.name);
                if let Some(index) = Self::script_index(tag, local) {
                    extras.object_ids.insert(pin.tag.clone(), pin_handle(index));
                }
            }
        }
        // Only changed pins are overlaid on a map that is not being displayed.
        for (tag, changes) in self
            .alt_states
            .iter()
            .map(|(alt, states)| (alt.tag(), states))
            .chain(std::iter::once((FADE_MAP, &self.fade_states)))
        {
            if tag != FADE_MAP && tag == self.primary_tag() {
                continue;
            }
            let Some(map) = self.definition(tag) else {
                continue;
            };
            let mut pins: Vec<_> = changes
                .iter()
                .filter_map(|(&index, &state)| Some((map.pins.get(index)?.tag.clone(), state)))
                .collect();
            pins.sort();
            if !pins.is_empty() {
                extras.changed_map_pins.insert(tag.into(), pins);
            }
        }
        extras.secondary = self.secondary;
        extras.history.clone_from(&self.history);
        extras.recent.clone_from(&self.recent);
        extras.player_locations.clone_from(&self.player_locations);
        extras.paths.clone_from(&self.paths);
        extras.last_pin = self.last_pin;
        extras
    }

    /// The alternate primary map's name and its pins' states by tag, as the save's map record holds them. None while the
    /// Wide Open World (or the Fade) is primary.
    pub fn alt_pin_states(&self) -> Option<(&'static str, Vec<(String, i32)>)> {
        let alt = self.primary_alt?;
        let map = self.primary.as_ref()?;
        let pins = map
            .pins
            .iter()
            .enumerate()
            .filter_map(|(index, pin)| Some((pin.tag.clone(), self.state_of(index)?)))
            .collect();
        Some((alt.tag(), pins))
    }

    /// Fold the Wide Open World's states into the saved ones, before the primary map is replaced by another (the
    /// underground map, the Fade): the replaced map's pins are not loaded then, so the states go by tag. Does nothing
    /// while the Wide Open World is not the primary.
    pub fn fold_wide_open_states(&mut self) {
        if self.primary_is_fade || self.primary_alt.is_some() {
            return;
        }
        let Some(map) = self.primary.as_ref() else {
            return;
        };
        let folded: Vec<(String, i32)> = map
            .pins
            .iter()
            .enumerate()
            .filter_map(|(index, pin)| Some((pin.tag.to_ascii_lowercase(), self.state_of(index)?)))
            .collect();
        self.saved.extend(folded);
        self.states.clear();
    }

    /// Set the state of pin `index` (`SetWorldMapLocationStatus`). The scripts set states before the map is loaded
    /// (the play view loads the primary map), so a state is kept whatever the map; it is refused only when the loaded
    /// map has no such pin.
    pub fn set_state(&mut self, index: usize, state: i32) -> bool {
        let Some((tag, local)) = self.pin_address(index) else {
            return false;
        };
        if self
            .definition(tag)
            .is_some_and(|map| local >= map.pins.len())
        {
            return false;
        }
        match tag {
            FADE_MAP => {
                self.fade_states.insert(local, state);
            }
            WIDE_OPEN_WORLD_MAP if self.primary_tag() != tag => {
                let Some(pin) = self.pin_at(index) else {
                    return false;
                };
                self.saved.insert(pin.tag.to_ascii_lowercase(), state);
            }
            WIDE_OPEN_WORLD_MAP => {
                self.states.insert(local, state);
            }
            _ => {
                let Some(alt) = AltMap::from_tag(tag) else {
                    return false;
                };
                self.alt_states.entry(alt).or_default().insert(local, state);
            }
        }
        true
    }

    /// At 0x66da00 the old state is saved on a change. Only the first transition
    /// to active can raise the new-location highlight, even if the player later revisits it.
    pub fn set_state_notified(&mut self, index: usize, state: i32, notify: i32) -> bool {
        let previous = self.state_of(index);
        if !self.set_state(index, state) {
            return false;
        }
        if let Some(previous) = previous.filter(|&was| was != state) {
            let tag = self
                .pin_at(index)
                .expect("pin with previous state")
                .tag
                .to_ascii_lowercase();
            let history = self.history.entry(tag.clone()).or_default();
            history.last_state = previous;
            if state == STATE_ACTIVE && !history.activated {
                history.activated = true;
                if notify == 0 {
                    self.recent.insert(tag);
                }
            }
        }
        true
    }

    /// The area a trip starts from: the area of the world-map pin the party is at, which is `current` (the pin the
    /// scripts store in `WORLD_MAP_CURRENT_LOCATION` when the party leaves a location, `sp_module_travel`). A camp is off
    /// the map, so a party in camp starts from the pin it camped from. Without a pin there, the player's area.
    pub fn origin_area(&self, current: Option<ObjectId>) -> Option<String> {
        let at = current
            .and_then(pin_index_of_handle)
            .and_then(|index| self.pin_at(index))
            .map(|p| p.area.clone());
        at.or_else(|| self.player_area().map(str::to_owned))
    }

    /// The waypoint a trip from `origin_area(current)` arrives at in `area` (see [`TravelTable::arrival`]). None without
    /// a travel table, an origin, or a route.
    pub fn arrival(&self, area: &str, current: Option<ObjectId>) -> Option<String> {
        let from = self.origin_area(current)?;
        self.travel.as_ref()?.arrival(&from, area)
    }

    /// The pin of the primary map that opens `area`, if any.
    pub fn pin_for_area(&self, area: &str) -> Option<&Pin> {
        self.primary
            .as_ref()?
            .pins
            .iter()
            .find(|p| p.area.eq_ignore_ascii_case(area))
    }

    /// The index of the pin with `tag` (case-insensitive): the primary map's pin, else the Fade map's (its index from
    /// [`FADE_PIN_BASE`]), if there is one.
    pub fn pin_index_by_tag(&self, tag: &str) -> Option<usize> {
        let find = |map: &WorldMapDef| {
            map.pins
                .iter()
                .position(|p| p.tag.eq_ignore_ascii_case(tag))
        };
        if let Some(index) = self.primary.as_ref().and_then(find) {
            return Some(index);
        }
        if self.primary_is_fade {
            return None;
        }
        if let Some(j) = self.fade.as_ref().and_then(find) {
            return Some(FADE_PIN_BASE + j);
        }
        // an alternate map is primary: the Wide Open World's pins are named too
        if self.primary_alt.is_some() {
            return self.wide.as_ref().and_then(find).map(|j| WIDE_PIN_BASE + j);
        }
        None
    }
}

/// Make an alternate map the primary map (`SetWorldMapPrimary` with the object `underground_map` or `denerim_climax`),
/// read into `state` here, so the scripts can name its pins before the window opens it. `None` is the Wide Open World,
/// which comes back only from an alternate map: a `SetWorldMapPrimary` of it while another map is primary keeps that
/// map. Returns whether the primary is now the asked map.
pub fn set_primary_map_for_scripts(
    state: &mut WorldMapState,
    resources: &aurora::resman::ResMan,
    alt: Option<AltMap>,
) -> bool {
    if alt.is_none() && state.primary_alt.is_none() {
        return false;
    }
    if alt == state.primary_alt
        && !state.primary_is_fade
        && state.primary.is_some()
        && state.travel.is_some()
    {
        return true;
    }
    let (name, travel) = match alt {
        Some(alt) => (alt.tag(), alt.travel()),
        None => (WIDE_OPEN_WORLD_MAP, WIDE_OPEN_TRAVEL),
    };
    let loaded = (|| {
        let gda_type = aurora::filetype::from_extension("gda")?;
        let map = load_campaign_map(resources, name).ok()?;
        let table = Table::from_gda(&resources.get(travel, gda_type).ok()?).ok()?;
        Some((map, table))
    })();
    let Some((map, table)) = loaded else {
        return false;
    };
    state.fold_wide_open_states();
    if let Some(previous) = state.primary.take() {
        if state.primary_is_fade {
            state.fade = Some(previous);
        } else if let Some(alt) = state.primary_alt {
            state.other_maps.insert(alt, previous);
        } else {
            state.wide = Some(previous);
        }
    }
    state.primary = Some(map);
    state.travel = Some(TravelTable::new(table));
    state.primary_is_fade = false;
    state.primary_alt = alt;
    state.selected_primary = Some(name.into());
    true
}

/// The swap button of the world map (`WorldMap.WorldMapSwapMaps`, enabled while `SECONDARY_MAP` is set): the secondary
/// map becomes the primary and the map that was primary becomes the secondary. The movie's `ToggleMapButton_mc` only
/// sends the message, so the exchange is the game's; that the exe exchanges them (and does not just show the other)
/// is read from the button's name and the scripts' `SetWorldMapSecondary`, not traced in the exe. Returns whether the
/// maps were exchanged (not when no secondary was named, or the Fade's map is primary).
pub fn swap_maps(state: &mut WorldMapState, resources: &aurora::resman::ResMan) -> bool {
    let Some(secondary) = state.secondary else {
        return false;
    };
    if state.primary_is_fade {
        return false;
    }
    let was = state.primary_alt.map_or(WIDE_OPEN_WORLD_MAP, AltMap::tag);
    if !set_primary_map_for_scripts(state, resources, AltMap::from_tag(secondary))
        || secondary == was
    {
        return false;
    }
    state.secondary = MAP_TAGS.iter().copied().find(|t| *t == was);
    true
}

/// In the Awakening campaign (its `gxa_module` script is mounted only then) the primary map is the expansion's own until a
/// script says otherwise: `gxa_module_start` makes it primary, but the port has not run that script for every world that
/// reaches the map (a save without the primary's name, a start at an area, pass 796, GUESSED default). Does nothing once a
/// script named a map, in the Fade, or without the map file.
pub fn awakening_default(state: &mut WorldMapState, resources: &aurora::resman::ResMan) {
    if state.primary_alt.is_some()
        || state.primary_is_fade
        || state.selected_primary.is_some()
        || !aurora::filetype::from_extension("ncs").is_some_and(|t| resources.has("gxa_module", t))
    {
        return;
    }
    set_primary_map_for_scripts(state, resources, Some(AltMap::Awakening));
}

/// Read the primary map (`wide_open_world`) from the install when no map is loaded yet, for the scripts: a script names a
/// pin before the window first opens the map, and its state must still land on that pin. Returns whether a map is loaded.
pub fn load_primary_for_scripts(
    state: &mut WorldMapState,
    resources: &aurora::resman::ResMan,
) -> bool {
    let read = |name: &str| load_campaign_map(resources, name).ok();
    awakening_default(state, resources);
    if state.primary.is_none() {
        state.primary = read("wide_open_world");
    }
    // The Fade's pins are named by the scripts before the Fade map opens (its pedestal sets them)
    if state.fade.is_none() {
        state.fade = read(FADE_MAP);
    }
    // The Wide Open World's pins are named while an alternate map is primary (see [`WIDE_PIN_BASE`])
    if (state.primary_alt.is_some() || state.primary_is_fade) && state.wide.is_none() {
        state.wide = read(WIDE_OPEN_WORLD_MAP);
    }
    for alt in [
        AltMap::Underground,
        AltMap::Climax,
        AltMap::Denerim,
        AltMap::Awakening,
    ] {
        if state.primary_alt != Some(alt) && !state.other_maps.contains_key(&alt) {
            if let Some(map) = read(alt.tag()) {
                state.other_maps.insert(alt, map);
            }
        }
    }
    state.primary.is_some()
}

/// The first id of the pin handles: the object a script holds for a world-map pin (see [`pin_handle`]). It lies above
/// the object ids the world allocates and below [`ObjectId::INVALID`].
const PIN_HANDLE_BASE: u32 = 0x7E00_0000;

/// The object a script holds for pin `index` of the primary map, as `GetObjectByTag` gives it for the pin's tag. Pins
/// are not objects in the port; the handle carries the index, so the pin's state can be set through the object
/// argument that `SetWorldMapLocationStatus` takes. Unverified: whether the engine's lookup returns a pin object.
pub fn pin_handle(index: usize) -> ObjectId {
    ObjectId(PIN_HANDLE_BASE + index as u32)
}

/// The pin index a [`pin_handle`] stands for, if `id` is one.
pub fn pin_index_of_handle(id: ObjectId) -> Option<usize> {
    let index = id.0.checked_sub(PIN_HANDLE_BASE)?;
    (index < ObjectId::INVALID.0 - PIN_HANDLE_BASE).then_some(index as usize)
}

/// What opens a pin the install's scripts never set (pass 733, GUESSED: the writers were searched in every
/// `SetWorldMapLocationStatus` caller and not found; the quest step that makes the pin reachable stands in).
enum Opener {
    /// The plot flag (plot resref, flag) is set.
    Plot(&'static str, i32),
    /// The party stands in this area when the map opens.
    Area(&'static str),
}

/// (what opens it, the pin tag). The Redcliffe docks and Circle tower pins: Isolde's "The Circle tower is not far from
/// here" sets `arl200pt_remove_demon` 11 (CIRCLE_IS_AN_OPTION), the step that sends the hero there (the pins read 4,
/// unlockable, in the castle saves). The Weisshaupt pedestal's map is the only way out of the dream, so the Raw Fade pin
/// opens with the area. The palace district's real writer is `cli700ar`'s load event (a chain that skips the market
/// never runs it), so the attack plot's start (`clipt_main` 0) opens it; the Fort Drakon pin opens from the palace.
const GUESSED_OPENERS: &[(Opener, &str)] = &[
    (Opener::Plot("arl200pt_remove_demon", 11), "wml_wow_docks"),
    (Opener::Plot("arl200pt_remove_demon", 11), "wml_wow_tower"),
    // The Brecilian forest pin: no script sets it (the exit placeables' `PLC_AT_WORLD_MAP_ACTIVE_n` locals are empty, and
    // `sp_module_travel`'s transition branch only forwards them); the original's Slot_6 has it active after the arrival talks.
    // Mithra's and Zathrian's talk send the party to find the heart (`ntb000pt_main` 3, PC_TOLD_TO_FIND_HEART).
    (Opener::Plot("ntb000pt_main", 3), "wml_wow_forest"),
    (Opener::Area("cir350ar_fade_weisshaupt"), "wml_fad_raw_fade"),
    (Opener::Plot("clipt_main", 0), "wml_cli_palace_district"),
    (
        Opener::Area("cli800ar_palace_district"),
        "wml_cli_fort_drakon",
    ),
    // The rogue box's two pins (`den974ar_rogue_k`, `den975ar_rogue_d`): no script sets them (the box plot has no
    // script); the bartender's "BOX_OPEN_BOARD" step (`lite_rogue_box` 3) is what hands the player the box.
    (Opener::Plot("lite_rogue_box", 3), "wml_den_rogue_k"),
    (Opener::Plot("lite_rogue_box", 3), "wml_den_rogue_d"),
];

impl crate::world::World {
    /// Open the pins [`GUESSED_OPENERS`] names whose opener holds, when the map opens in `area`. A pin opens only from
    /// the states a story step lifts (0 unset, 1 not active, 3 grayed out, 4 unlockable), never from completed or
    /// destroyed. Returns the tags opened.
    pub fn open_guessed_pins(&mut self, area: &str) -> Vec<&'static str> {
        let mut opened = Vec::new();
        for (opener, tag) in GUESSED_OPENERS {
            let holds = match opener {
                Opener::Plot(plot, flag) => self.debug_plot_flag(plot, *flag) == Some(true),
                Opener::Area(a) => a.eq_ignore_ascii_case(area),
            };
            if !holds {
                continue;
            }
            let map = self.world_map_mut();
            let Some(index) = map.pin_index_by_tag(tag) else {
                continue;
            };
            if matches!(map.state_of(index), Some(0 | 1 | 3 | 4))
                && map.set_state_notified(index, STATE_ACTIVE, 0)
            {
                opened.push(*tag);
            }
        }
        opened
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A travel table from ASCII 2DA text: each row is its number, then its cells under the named columns.
    fn table(headers: &[&str], rows: &[&[&str]]) -> Table {
        let mut text = String::from("2DA V2.0\n\n");
        text.push_str(&format!("   ID {}\n", headers.join(" ")));
        for (i, row) in rows.iter().enumerate() {
            text.push_str(&format!("{i} {}\n", row.join(" ")));
        }
        Table::parse(text.as_bytes()).expect("a 2DA")
    }

    fn pin(index: usize, area: &str, state: i32) -> Pin {
        Pin {
            index,
            area: area.to_string(),
            state,
            ..Pin::default()
        }
    }

    /// A route is the cell of the source's row and the target's column. An empty cell, a missing column and a source
    /// with no row (the `default` row answers it) are the cases.
    #[test]
    fn arrival_is_the_cell_of_the_source_row_and_the_target_column() {
        let t = TravelTable::new(table(
            &[
                "SourceLocation",
                "Lot100ar_Lothering",
                "Arl100ar_Redcliffe_Village",
            ],
            &[
                &["0", "lot100ar_lothering", "wmw_lot_north", "wmw_red_west"],
                &["1", "pre200ar_korcari_wilds", "wmw_lot_south", "****"],
                &["2", "default", "wmw_default", "wmw_default"],
            ],
        ));
        assert_eq!(
            t.arrival("lot100ar_lothering", "arl100ar_redcliffe_village")
                .as_deref(),
            Some("wmw_red_west")
        );
        assert_eq!(
            t.arrival("Pre200ar_Korcari_Wilds", "lot100ar_lothering")
                .as_deref(),
            Some("wmw_lot_south")
        );
        assert_eq!(
            t.arrival("pre200ar_korcari_wilds", "arl100ar_redcliffe_village"),
            None
        );
        assert_eq!(
            t.arrival("ntb100ar_dalish_camp", "lot100ar_lothering")
                .as_deref(),
            Some("wmw_default")
        );
        assert_eq!(t.arrival("lot100ar_lothering", "den200ar_market"), None);
    }

    /// The roads of a map join pins: a trip follows them, a chain of roads when the pins are not neighbours, and the
    /// way back is the road reversed (pass 655).
    #[test]
    fn a_trip_follows_the_roads_between_pins() {
        let pin = |index, tag: &str, x, y| Pin {
            index,
            tag: tag.into(),
            x,
            y,
            ..Pin::default()
        };
        let road = |from: &str, to: &str, points: &[(f64, f64)]| Route {
            from: from.into(),
            to: to.into(),
            points: points.to_vec(),
        };
        let map = WorldMapDef {
            name: String::new(),
            id: 1,
            pins: vec![
                pin(0, "a", 0, 0),
                pin(1, "b", 40, 0),
                pin(2, "c", 80, 40),
                pin(3, "far", 500, 500),
            ],
            routes: vec![
                road("a", "b", &[(20.0, 10.0)]),
                road("b", "c", &[(60.0, 0.0), (80.0, 20.0)]),
                road("a", "c", &[(0.0, 400.0)]),
            ],
        };
        assert_eq!(map.route_between("A", "b"), Some(vec![(20.0, 10.0)]));
        // Although spatially longer, a-c has one authored dot versus three via b.
        assert_eq!(map.route_between("a", "c"), Some(vec![(0.0, 400.0)]));
        // A road walked backwards comes out reversed
        assert_eq!(
            map.route_between("c", "b"),
            Some(vec![(80.0, 20.0), (60.0, 0.0)])
        );
        assert_eq!(map.route_between("a", "far"), None);
        assert_eq!(map.route_between("a", "nowhere"), None);
    }

    #[test]
    fn encounter_split_uses_the_middle_third_and_the_empty_road_midpoint() {
        let mut rng = 1;
        let regular = TravelPath::new(vec![(0.0, 1.0)], false, None, &mut rng);
        assert_eq!(regular.before, 0);
        assert_eq!(rng, 1);
        let points = (0..10).map(|i| (i as f64, 0.0)).collect();
        let encounter = TravelPath::new(points, true, None, &mut rng);
        assert_eq!(encounter.before, 5); // first MSVCRT rand() is 41; 3 + 1 + 41 % 4.
        assert_eq!(encounter.points[encounter.before - 1], (4.0, 0.0));
        let midpoint = TravelPath::new(Vec::new(), true, Some((1.5, 3.0)), &mut rng);
        assert_eq!(midpoint.before, 1);
        assert_eq!(midpoint.points, [(1.5, 3.0)]);
    }

    #[test]
    #[ignore = "requires DAO_PATH and DAO_SAVES pointing to the 21 original campaign saves"]
    fn original_saved_trails_match_the_authored_roads() {
        let install = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("set DAO_PATH"));
        let saves = std::path::PathBuf::from(std::env::var_os("DAO_SAVES").expect("set DAO_SAVES"));
        let (resources, _) = aurora::dao::index_dao_with_names(&install).unwrap();
        let mut supported = BTreeMap::new();
        for tag in MAP_TAGS {
            // `gxa_world_map` is in the Awakening mount only
            let Ok(map) = load_campaign_map(&resources, tag) else {
                assert_eq!(tag, AWAKENING_MAP, "{tag} must load");
                continue;
            };
            let mut possible = Vec::new();
            for a in &map.pins {
                for b in &map.pins {
                    if let Some(path) = map.route_between(&a.tag, &b.tag) {
                        if !path.is_empty() {
                            possible.push(path);
                        }
                    }
                }
            }
            supported.insert(tag, possible);
        }
        let (mut records, mut paths, mut legs, mut dots) = (0, 0, 0, 0);
        for i in 1..=21 {
            let bytes = std::fs::read(saves.join(format!("Slot_{i}/savegame.das"))).unwrap();
            let tree = crate::das::parse(&bytes).unwrap();
            let restore = crate::save_session::restore_from_tree(&tree).unwrap();
            for (tag, path) in restore.world_map_paths {
                records += 1;
                if path.points.is_empty() {
                    continue;
                }
                paths += 1;
                if path.before > 0 {
                    legs += 1;
                    let third = path.points.len() / 3;
                    assert!(
                        (third + 1..=path.points.len() - third).contains(&path.before),
                        "Slot_{i} {tag}: encounter prefix {} of {}",
                        path.before,
                        path.points.len()
                    );
                }
                dots += path.points.len();
                assert!(
                    supported
                        .get(tag.as_str())
                        .is_some_and(|roads| roads.contains(&path.points)),
                    "Slot_{i} {tag} {} before, {} points: {:?}",
                    path.before,
                    path.points.len(),
                    path.points
                );
            }
        }
        eprintln!("saved travel: {records} maps, {paths} nonempty paths, {legs} encounter prefixes, {dots} points");
        assert_eq!((records, paths, legs, dots), (105, 55, 6, 1303));
    }

    /// The install's Wide Open World has 31 roads, and the way from Lothering to the Dalish camp is the road the file
    /// names (`wml_wow_lothering` to `wml_wow_dalish`, 8 points). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_has_roads_between_its_pins() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let map_type = aurora::filetype::from_extension("map").expect("the map type");
        let map = read_map(&rm.get("wide_open_world", map_type).unwrap()).unwrap();
        assert_eq!(map.routes.len(), 31);
        let road = map
            .route_between("wml_wow_lothering", "wml_wow_dalish")
            .expect("a road");
        assert_eq!(road.len(), 8, "the road's 8 points between the two pins");
        // Every road's ends are pins of the map
        for route in &map.routes {
            for tag in [&route.from, &route.to] {
                assert!(
                    map.pins.iter().any(|p| p.tag.eq_ignore_ascii_case(tag)),
                    "{tag} is no pin"
                );
            }
        }
    }

    /// The install's Wide Open World: its pins are read, Lothering's pin opens its area, and the travel table gives
    /// the route from Lothering to Redcliffe's village (the row and column named in the table).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_has_the_wide_open_world() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let map_type = aurora::filetype::from_extension("map").unwrap();
        let map = read_map(&rm.get("wide_open_world", map_type).unwrap()).unwrap();
        assert_eq!(map.name, "wide_open_world");
        assert_eq!(map.id, 1);
        assert!(map.pins.len() >= 40, "{} pins", map.pins.len());
        let lothering = map
            .pins
            .iter()
            .find(|p| p.area == "lot100ar_lothering")
            .expect("Lothering's pin");
        assert_eq!(lothering.tag, "wml_wow_lothering");
        let gda = aurora::filetype::from_extension("gda").unwrap();
        let table = aurora::gda::Table::from_gda(&rm.get("target_wps_wow", gda).unwrap()).unwrap();
        let travel = TravelTable::new(table);
        assert_eq!(
            travel
                .arrival("lot100ar_lothering", "arl100ar_redcliffe_village")
                .as_deref(),
            Some("wmw_red_west")
        );
    }

    /// Pass 741: the forest pin the guessed opener lifts is a pin of the install's wide map, it names the forest's area, and
    /// the plot the opener reads is a plot of the install with that flag (3, PC_TOLD_TO_FIND_HEART).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_forest_pins_guessed_opener_names_a_real_pin_and_a_real_flag() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let map_type = aurora::filetype::from_extension("map").unwrap();
        let map = read_map(&rm.get("wide_open_world", map_type).unwrap()).unwrap();
        let pin = map
            .pins
            .iter()
            .find(|p| p.tag == "wml_wow_forest")
            .expect("the forest pin");
        assert_eq!(pin.area, "ntb200ar_brecilian_forestnw");
        assert!(GUESSED_OPENERS
            .iter()
            .any(|(o, tag)| *tag == "wml_wow_forest"
                && matches!(o, Opener::Plot("ntb000pt_main", 3))));
        let plo = aurora::filetype::from_extension("plo").unwrap();
        assert!(rm.get("plt_ntb000pt_main", plo).is_ok());
    }

    /// The pin labels are the engine's (the MAPO pin reader, `DAOrigins.exe` 0x7f6ce0): 0x5dc3 is the movie's `.State`,
    /// 0x5dca its `.Type` (the pin image) and 0x5dc9 the terrain the BEGIN_TRAVEL event carries.
    #[test]
    fn a_pins_labels_are_the_engines() {
        use aurora::gff4_write::{self, Record, Value};
        let pin = |tag: &str, area: &str, waypoint: &str, state: i32, terrain: i32, icon: i32| {
            let mut r = Record::new();
            r.set(LABEL_PIN_STATE, Value::Uint8(state as u8));
            r.set(LABEL_PIN_X, Value::Sint32(10));
            r.set(LABEL_PIN_Y, Value::Sint32(20));
            r.set(LABEL_PIN_TAG, Value::String(tag.to_string()));
            r.set(LABEL_PIN_AREA, Value::String(area.to_string()));
            r.set(LABEL_PIN_TERRAIN, Value::Uint8(terrain as u8));
            r.set(LABEL_PIN_ICON, Value::Uint8(icon as u8));
            r.set(LABEL_PIN_WAYPOINT, Value::String(waypoint.to_string()));
            Value::Struct(r)
        };
        let mut top = Record::new();
        top.set(LABEL_ID, Value::Sint32(5));
        top.set(
            LABEL_PINS,
            Value::List(
                aurora::gff4::FieldType::Struct,
                vec![
                    pin("wml_a", "cir300ar_fade", "wp_a", STATE_ACTIVE, 0, 4),
                    pin("wml_b", "Fade_Follower", "2", STATE_GRAYED_OUT, 3, 0),
                ],
            ),
        );
        let bytes = gff4_write::write(&top, *b"MAPO", *b"V1.0").unwrap();
        let map = read_map(&bytes).unwrap();
        assert_eq!(map.id, 5);
        assert_eq!(map.pins.len(), 2);
        assert_eq!(
            (map.pins[0].state, map.pins[0].terrain, map.pins[0].icon),
            (STATE_ACTIVE, 0, 4)
        );
        assert_eq!(map.pins[0].waypoint, "wp_a");
        assert_eq!(
            (map.pins[1].state, map.pins[1].terrain, map.pins[1].icon),
            (STATE_GRAYED_OUT, 3, 0)
        );
        assert_eq!(map.pins[1].area, "Fade_Follower");
        assert_eq!(map.pins[1].waypoint, "2");
    }

    /// A pin that turns ACTIVE with notify 0 is marked new; with notify 1, or when it was ACTIVE already, it is not.
    #[test]
    fn a_pin_that_turns_active_with_notify_zero_is_marked_new() {
        let tagged = |index: usize, tag: &str, state: i32| Pin {
            tag: tag.into(),
            ..pin(index, "a", state)
        };
        let mut state = WorldMapState {
            primary: Some(WorldMapDef {
                name: "wide_open_world".into(),
                routes: Vec::new(),
                id: 1,
                pins: vec![
                    tagged(0, "WML_Wow_Lothering", STATE_NOT_ACTIVE),
                    tagged(1, "wml_wow_redcliffe", STATE_NOT_ACTIVE),
                    tagged(2, "wml_wow_camp", STATE_ACTIVE),
                ],
            }),
            ..WorldMapState::default()
        };
        assert!(state.set_state_notified(0, STATE_ACTIVE, 0));
        assert!(
            state.set_state_notified(1, STATE_ACTIVE, 1),
            "notify 1 is a set with no marker"
        );
        assert!(
            state.set_state_notified(2, STATE_ACTIVE, 0),
            "already ACTIVE"
        );
        assert_eq!(state.state_of(0), Some(STATE_ACTIVE));
        assert_eq!(
            state.recent.iter().collect::<Vec<_>>(),
            vec!["wml_wow_lothering"]
        );
        assert!(!state.set_state_notified(9, STATE_ACTIVE, 0), "no such pin");
    }

    /// The file's states hold until a script sets one; a set on a pin the map does not have is refused.
    #[test]
    fn states_are_the_scripts_over_the_file() {
        let mut state = WorldMapState {
            primary: Some(WorldMapDef {
                name: "wide_open_world".into(),
                routes: Vec::new(),
                id: 1,
                pins: vec![
                    pin(0, "lot100ar_lothering", STATE_COMPLETED),
                    pin(1, "arl100ar_redcliffe_village", STATE_NOT_ACTIVE),
                ],
            }),
            ..WorldMapState::default()
        };
        assert_eq!(state.state_of(1), Some(STATE_NOT_ACTIVE));
        assert!(state.set_state(1, STATE_ACTIVE));
        assert_eq!(state.state_of(1), Some(STATE_ACTIVE));
        assert!(!state.set_state(7, STATE_ACTIVE));
        assert_eq!(
            state
                .pin_for_area("ARL100AR_REDCLIFFE_VILLAGE")
                .map(|p| p.index),
            Some(1)
        );
    }

    /// A guessed opener lifts an unlockable pin when the party is in its area, and leaves a completed pin alone.
    #[test]
    fn a_guessed_area_opener_lifts_an_unlockable_pin_only() {
        let mut world = crate::world::test_world();
        let def = |state| WorldMapDef {
            name: "wide_open_world".into(),
            routes: Vec::new(),
            id: 1,
            pins: vec![Pin {
                tag: "wml_cli_fort_drakon".into(),
                ..pin(0, "cli900ar_fort_exterior", state)
            }],
        };
        world.world_map_mut().primary = Some(def(STATE_UNLOCKABLE));
        assert!(world.open_guessed_pins("cli100ar_somewhere").is_empty());
        assert_eq!(
            world.open_guessed_pins("cli800ar_palace_district"),
            vec!["wml_cli_fort_drakon"]
        );
        assert_eq!(world.world_map_mut().state_of(0), Some(STATE_ACTIVE));
        world.world_map_mut().primary = Some(def(STATE_COMPLETED));
        assert!(world
            .open_guessed_pins("cli800ar_palace_district")
            .is_empty());
    }

    /// A pin handle names its pin's index, and only handles of the map's pins are found by tag.
    #[test]
    fn a_trip_starts_from_the_pin_the_party_is_at_not_from_the_camp() {
        let state = WorldMapState {
            primary: Some(WorldMapDef {
                name: "wide_open_world".into(),
                routes: Vec::new(),
                id: 1,
                pins: vec![Pin {
                    tag: "wml_wow_lothering".into(),
                    ..pin(0, "lot100ar_lothering", STATE_ACTIVE)
                }],
            }),
            player_locations: [(WIDE_OPEN_WORLD_MAP.into(), "cam104ar_camp_arch1".into())].into(),
            ..WorldMapState::default()
        };
        // The party camped from Lothering: the trip starts there, the camp is off the map
        assert_eq!(
            state.origin_area(Some(pin_handle(0))).as_deref(),
            Some("lot100ar_lothering")
        );
        // No stored location (or one that is not a pin): the player's area
        assert_eq!(
            state.origin_area(None).as_deref(),
            Some("cam104ar_camp_arch1")
        );
        assert_eq!(
            state.origin_area(Some(ObjectId(42))).as_deref(),
            Some("cam104ar_camp_arch1")
        );
    }

    #[test]
    fn travel_source_is_the_displayed_maps_first_matching_pin() {
        let state = WorldMapState {
            primary: Some(WorldMapDef {
                name: DENERIM_MAP.into(),
                id: 2,
                routes: Vec::new(),
                pins: vec![
                    pin(0, "den200ar_market", STATE_ACTIVE),
                    pin(1, "den200ar_market", STATE_ACTIVE),
                ],
            }),
            primary_alt: Some(AltMap::Denerim),
            ..WorldMapState::default()
        };
        let (source, pin) = state.travel_source("DEN200AR_MARKET").unwrap();
        assert_eq!(pin.index, 0);
        assert_eq!(source, pin_handle(5 * FADE_PIN_BASE));
        assert_eq!(
            state.pin_at(pin_index_of_handle(source).unwrap()),
            Some(pin)
        );
        assert!(state.travel_source("den360ar_slaver_compound").is_none());
    }

    /// A quest taken in Denerim switches a Wide Open World pin on (the Denerim board's civil war quest, whose script names
    /// `wml_lc_civil_war` while the city map is primary): the tag finds the wide map's pin, the state lands on the
    /// saved states by tag, and the city map's own indices are untouched (pass 697).
    #[test]
    fn a_wide_map_pin_is_named_and_set_while_the_city_map_is_primary() {
        let city = WorldMapDef {
            name: "denerim".into(),
            routes: Vec::new(),
            id: 8,
            pins: vec![Pin {
                tag: "wml_den_market".into(),
                ..pin(0, "den200ar_market", STATE_ACTIVE)
            }],
        };
        let wide = WorldMapDef {
            name: "wide_open_world".into(),
            routes: Vec::new(),
            id: 1,
            pins: vec![Pin {
                tag: "wml_lc_civil_war".into(),
                ..pin(0, "ran260ar_forest_civil_war_1", STATE_NOT_ACTIVE)
            }],
        };
        let mut state = WorldMapState {
            primary: Some(city),
            primary_alt: Some(AltMap::Denerim),
            wide: Some(wide),
            ..WorldMapState::default()
        };
        assert_eq!(state.pin_index_by_tag("wml_den_market"), Some(0));
        let index = state.pin_index_by_tag("WML_LC_CIVIL_WAR");
        assert_eq!(index, Some(WIDE_PIN_BASE));
        let index = index.unwrap();
        assert_eq!(state.state_of(index), Some(STATE_NOT_ACTIVE));
        assert!(state.set_state_notified(index, STATE_ACTIVE, 0));
        assert_eq!(state.state_of(index), Some(STATE_ACTIVE));
        assert!(state.recent.contains("wml_lc_civil_war"));
        assert_eq!(
            state.wide_open_pin_states(),
            vec![("wml_lc_civil_war".to_string(), STATE_ACTIVE)],
            "the save writes the wide map's states by tag"
        );
        assert_eq!(state.state_of(0), Some(STATE_ACTIVE), "the city's pin");
        assert!(!state.set_state(WIDE_PIN_BASE + 5, STATE_ACTIVE));
        // with the wide map primary again there is no second lookup path: its own pins are the primary's
        state.primary_alt = None;
        state.primary = state.wide.take();
        assert_eq!(state.pin_index_by_tag("wml_lc_civil_war"), Some(0));
    }

    #[test]
    fn a_pin_handle_names_its_pin() {
        let state = WorldMapState {
            primary: Some(WorldMapDef {
                name: "wide_open_world".into(),
                routes: Vec::new(),
                id: 1,
                pins: vec![
                    Pin {
                        tag: "wml_wow_lothering".into(),
                        ..pin(0, "lot100ar_lothering", STATE_GRAYED_OUT)
                    },
                    Pin {
                        tag: "wml_wow_redcliffe".into(),
                        ..pin(1, "arl100ar_redcliffe_village", STATE_NOT_ACTIVE)
                    },
                ],
            }),
            ..WorldMapState::default()
        };
        assert_eq!(pin_index_of_handle(pin_handle(1)), Some(1));
        assert_eq!(pin_index_of_handle(ObjectId(42)), None);
        assert_eq!(pin_index_of_handle(ObjectId::INVALID), None);
        assert_eq!(state.pin_index_by_tag("WML_WOW_REDCLIFFE"), Some(1));
        assert_eq!(state.pin_index_by_tag("wml_wow_lothering"), Some(0));
        assert_eq!(state.pin_index_by_tag("wml_wow_nowhere"), None);
    }

    /// The Fade's pins are numbered from [`FADE_PIN_BASE`] while the wide map is the primary: a script's tag finds
    /// them, its state lands on the Fade map, and the wide map's states stay as they were.
    #[test]
    fn the_fade_map_pins_are_numbered_from_its_base() {
        let mut state = WorldMapState {
            primary: Some(WorldMapDef {
                name: "wide_open_world".into(),
                routes: Vec::new(),
                id: 1,
                pins: vec![Pin {
                    tag: "wml_wow_lothering".into(),
                    ..pin(0, "lot100ar_lothering", STATE_ACTIVE)
                }],
            }),
            fade: Some(WorldMapDef {
                name: "fade_map".into(),
                routes: Vec::new(),
                id: 5,
                pins: vec![
                    Pin {
                        tag: "wml_fad_raw_fade".into(),
                        ..pin(0, "cir300ar_fade", STATE_NOT_ACTIVE)
                    },
                    Pin {
                        tag: "wml_fad_sloth".into(),
                        ..pin(1, "cir360ar_sloth_demon", STATE_NOT_ACTIVE)
                    },
                ],
            }),
            ..WorldMapState::default()
        };
        assert_eq!(
            state.pin_index_by_tag("WML_FAD_SLOTH"),
            Some(FADE_PIN_BASE + 1)
        );
        assert_eq!(state.pin_index_by_tag("wml_wow_lothering"), Some(0));
        assert!(state.set_state(FADE_PIN_BASE + 1, STATE_ACTIVE));
        assert_eq!(state.state_of(FADE_PIN_BASE + 1), Some(STATE_ACTIVE));
        assert_eq!(state.state_of(FADE_PIN_BASE), Some(STATE_NOT_ACTIVE));
        assert!(!state.set_state(FADE_PIN_BASE + 7, STATE_ACTIVE));
        assert!(
            state.states.is_empty(),
            "the wide map's states are kept apart"
        );
        // A trip from a Fade pin starts in the pin's area
        assert_eq!(
            state
                .origin_area(Some(pin_handle(FADE_PIN_BASE)))
                .as_deref(),
            Some("cir300ar_fade")
        );
    }

    /// While the Fade's map is the primary, its pins take the plain indices (the movie's), and the Fade's areas are
    /// the `cir3xx` ones.
    #[test]
    fn the_fade_map_as_primary_keeps_its_states_apart() {
        let fade = WorldMapDef {
            name: "fade_map".into(),
            routes: Vec::new(),
            id: 5,
            pins: vec![
                Pin {
                    tag: "wml_fad_weisshaupt".into(),
                    ..pin(0, "cir350ar_fade_weisshaupt", STATE_ACTIVE)
                },
                Pin {
                    tag: "wml_fad_raw_fade".into(),
                    ..pin(1, "cir300ar_fade", STATE_NOT_ACTIVE)
                },
            ],
        };
        let mut state = WorldMapState {
            primary: Some(fade.clone()),
            fade: Some(fade),
            primary_is_fade: true,
            ..WorldMapState::default()
        };
        assert!(state.set_state(1, STATE_ACTIVE));
        assert_eq!(state.fade_states.get(&1), Some(&STATE_ACTIVE));
        assert!(state.states.is_empty());
        assert_eq!(state.state_of(1), Some(STATE_ACTIVE));
        assert_eq!(state.pin_index_by_tag("wml_fad_raw_fade"), Some(1));
        assert!(state.is_fade_area("cir350ar_fade_weisshaupt"));
        assert!(state.is_fade_area("cir361ar_alistair"));
        assert!(!state.is_fade_area("lot100ar_lothering"));
    }

    /// The underground map as primary (the Deep Roads' `SetWorldMapPrimary`): its pin states are kept apart from the
    /// Wide Open World's, a map handle names the map, and the Orzammar commons pin is found by its tag.
    #[test]
    fn the_underground_map_as_primary_keeps_its_states_apart() {
        let handle = map_handle(UNDERGROUND_MAP).expect("the underground map's handle");
        assert_eq!(map_tag_of_handle(handle), Some(UNDERGROUND_MAP));
        assert_eq!(map_tag_of_handle(ObjectId(42)), None);
        assert_eq!(map_handle("underground"), None);
        let underground = WorldMapDef {
            name: UNDERGROUND_MAP.into(),
            routes: Vec::new(),
            id: 3,
            pins: vec![Pin {
                tag: "wml_und_orzammar_commons".into(),
                ..pin(0, "orz200ar_commons", STATE_GRAYED_OUT)
            }],
        };
        // The Wide Open World's pin 0 was set not active by a script; the underground's pin 0 has the same index
        let mut state = WorldMapState {
            primary: Some(underground),
            primary_alt: Some(AltMap::Underground),
            ..WorldMapState::default()
        };
        state.states.insert(0, STATE_NOT_ACTIVE);
        assert_eq!(state.state_of(0), Some(STATE_GRAYED_OUT));
        assert!(state.set_state(0, STATE_ACTIVE));
        assert_eq!(
            state.alt_states[&AltMap::Underground].get(&0),
            Some(&STATE_ACTIVE)
        );
        assert_eq!(state.states.get(&0), Some(&STATE_NOT_ACTIVE));
        assert_eq!(state.state_of(0), Some(STATE_ACTIVE));
        assert_eq!(state.pin_index_by_tag("wml_und_orzammar_commons"), Some(0));
    }

    /// The install's underground map: the Orzammar commons and the Anvil are pins of it (the Anvil's trip returns to
    /// Orzammar), and its travel table is there.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_has_the_underground_map() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let map_type = aurora::filetype::from_extension("map").unwrap();
        let map = read_map(&rm.get(UNDERGROUND_MAP, map_type).unwrap()).unwrap();
        assert_eq!(map.name, UNDERGROUND_MAP);
        let area_of = |tag: &str| {
            map.pins
                .iter()
                .find(|p| p.tag == tag)
                .map(|p| p.area.as_str())
        };
        assert_eq!(
            area_of("wml_und_orzammar_commons"),
            Some("orz200ar_commons")
        );
        assert_eq!(
            area_of("wml_und_anvil_of_the_void"),
            Some("orz540ar_anvil_of_the_void")
        );
        let gda_type = aurora::filetype::from_extension("gda").unwrap();
        let table = aurora::gda::Table::from_gda(&rm.get(UNDERGROUND_TRAVEL, gda_type).unwrap());
        assert!(table.is_ok(), "the underground travel table reads");
    }

    /// The install's Fade map: its pins are read, and the Weisshaupt pin opens the Fade's first area.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_has_the_fade_map() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let map_type = aurora::filetype::from_extension("map").unwrap();
        let map = read_map(&rm.get(FADE_MAP, map_type).unwrap()).unwrap();
        assert_eq!(map.name, "fade_map");
        assert_eq!(map.id, 5);
        let raw = map
            .pins
            .iter()
            .find(|p| p.tag == "wml_fad_raw_fade")
            .expect("the Raw Fade's pin");
        assert_eq!(raw.area, "cir300ar_fade");
        assert!(map
            .pins
            .iter()
            .any(|p| p.area == "cir350ar_fade_weisshaupt"));
        // The movie's `.State` is label 0x5dc3 (the engine's pin reader, 0x7f6ce0): Weisshaupt and the Raw Fade
        // start ACTIVE, the islands, the companions and the Sloth demon GRAYED_OUT
        assert_eq!(raw.state, STATE_ACTIVE);
        assert_eq!(raw.waypoint, "cir300wp_main_fade_entrance");
        assert_eq!(raw.icon, 4);
        let state_of = |tag: &str| map.pins.iter().find(|p| p.tag == tag).map(|p| p.state);
        assert_eq!(state_of("wml_fad_weisshaupt"), Some(STATE_ACTIVE));
        assert_eq!(state_of("wml_fad_burning"), Some(STATE_GRAYED_OUT));
        assert_eq!(state_of("wml_fad_sloth"), Some(STATE_GRAYED_OUT));
        // The three companion pins open one area and tell them apart by the waypoint, "1" to "3"
        let comps: Vec<_> = map
            .pins
            .iter()
            .filter(|p| p.area == "Fade_Follower")
            .map(|p| p.waypoint.as_str())
            .collect();
        assert_eq!(comps, ["1", "2", "3"]);
        // The wide open world: the camp is ACTIVE from the start, the Docks pin's icon is row 15 and its terrain 4
        let wide = read_map(&rm.get("wide_open_world", map_type).unwrap()).unwrap();
        let pin = |tag: &str| wide.pins.iter().find(|p| p.tag == tag).unwrap();
        assert_eq!(pin("wml_wow_camp").state, STATE_ACTIVE);
        assert_eq!(pin("wml_wow_docks").icon, 15);
        assert_eq!(pin("wml_wow_docks").terrain, 4);
    }

    /// The Wide Open World's states stay in the save while another map is primary: `fold_wide_open_states` moves the
    /// script's states into the saved ones before the map is replaced, so `wide_open_pin_states` still has them
    /// (gaps/playthrough-blockers.md, pass 176).
    #[test]
    fn the_wide_open_states_stay_in_the_save_while_the_underground_map_is_primary() {
        let wow = |tag: &str, state: i32| Pin {
            tag: tag.into(),
            state,
            ..Pin::default()
        };
        let mut state = WorldMapState {
            primary: Some(WorldMapDef {
                name: WIDE_OPEN_WORLD_MAP.into(),
                routes: Vec::new(),
                id: 0,
                pins: vec![
                    wow("wml_wow_lothering", STATE_COMPLETED),
                    wow("wml_wow_redcliffe", STATE_GRAYED_OUT),
                ],
            }),
            ..WorldMapState::default()
        };
        assert!(state.set_state(1, STATE_ACTIVE));
        assert_eq!(
            state.wide_open_pin_states(),
            vec![
                ("wml_wow_lothering".to_string(), STATE_COMPLETED),
                ("wml_wow_redcliffe".to_string(), STATE_ACTIVE),
            ],
            "the Wide Open World's states with it primary"
        );

        // SetWorldMapPrimary of the underground map: the Wide Open World's pins are no longer loaded
        state.fold_wide_open_states();
        state.primary = Some(WorldMapDef {
            name: UNDERGROUND_MAP.into(),
            routes: Vec::new(),
            id: 1,
            pins: vec![wow("wml_und_orzammar_common", STATE_ACTIVE)],
        });
        state.primary_alt = Some(AltMap::Underground);
        assert_eq!(
            state.wide_open_pin_states(),
            vec![
                ("wml_wow_lothering".to_string(), STATE_COMPLETED),
                ("wml_wow_redcliffe".to_string(), STATE_ACTIVE),
            ],
            "the states the save holds while the underground map is primary"
        );
    }

    /// The Denerim climax map as primary (the city gates' `SetWorldMapPrimary`): a map handle names it, its pin states
    /// are kept apart from the underground map's and the Wide Open World's, and the save's pin states for it show
    /// (the gate's trip to the palace district is a pin of this map, not of the Wide Open World).
    #[test]
    fn the_climax_map_as_primary_takes_the_saves_states_and_keeps_its_own_apart() {
        let handle = map_handle(CLIMAX_MAP).expect("the climax map's handle");
        assert_eq!(map_tag_of_handle(handle), Some(CLIMAX_MAP));
        assert_eq!(AltMap::from_tag(CLIMAX_MAP), Some(AltMap::Climax));
        assert_eq!(AltMap::from_tag(WIDE_OPEN_WORLD_MAP), None);
        let climax = WorldMapDef {
            name: CLIMAX_MAP.into(),
            routes: Vec::new(),
            id: 4,
            pins: vec![Pin {
                tag: "wml_cli_palace_district".into(),
                ..pin(0, "cli800ar_palace_district", STATE_GRAYED_OUT)
            }],
        };
        let mut state = WorldMapState {
            primary: Some(climax),
            primary_alt: Some(AltMap::Climax),
            ..WorldMapState::default()
        };
        // An underground state at the same index does not show on the climax map
        state
            .alt_states
            .entry(AltMap::Underground)
            .or_default()
            .insert(0, STATE_DESTROYED);
        assert_eq!(state.state_of(0), Some(STATE_GRAYED_OUT));
        // The save's state for the pin (by tag, in any case) replaces the file's; the Wide Open World's saved states do not
        state.restore_saved_states(
            &[("wml_cli_palace_district".to_string(), STATE_NOT_ACTIVE)],
            &[("WML_CLI_Palace_District".to_string(), STATE_ACTIVE)],
        );
        assert_eq!(state.state_of(0), Some(STATE_ACTIVE));
        assert_eq!(
            state.wide_open_pin_states(),
            vec![("wml_cli_palace_district".to_string(), STATE_NOT_ACTIVE)],
            "the Wide Open World's saved states are written back as they were"
        );
        assert!(state.set_state(0, STATE_COMPLETED));
        assert_eq!(state.state_of(0), Some(STATE_COMPLETED));
        assert_eq!(
            state.alt_states[&AltMap::Climax].get(&0),
            Some(&STATE_COMPLETED)
        );
    }

    /// The install's climax map: the palace district is a pin of it (the gate's trip goes there), its travel table is
    /// there, and `set_primary_map_for_scripts` makes it primary and back.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_has_the_climax_map() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut state = WorldMapState::default();
        assert!(
            !set_primary_map_for_scripts(&mut state, &rm, None),
            "the Wide Open World keeps nothing to come back from"
        );
        assert!(set_primary_map_for_scripts(
            &mut state,
            &rm,
            Some(AltMap::Climax)
        ));
        assert_eq!(
            state.primary.as_ref().map(|m| m.name.as_str()),
            Some(CLIMAX_MAP)
        );
        assert_eq!(state.primary_alt, Some(AltMap::Climax));
        let index = state
            .pin_index_by_tag("wml_cli_palace_district")
            .expect("the palace district pin");
        assert_eq!(
            state.pin_at(index).map(|p| p.area.as_str()),
            Some("cli800ar_palace_district")
        );
        assert!(state.travel.is_some(), "the climax travel table reads");
        assert!(set_primary_map_for_scripts(&mut state, &rm, None));
        assert_eq!(state.primary_alt, None);
    }

    /// Pass 796: the Awakening map (`gxa_world_map`, `worldmaps_gxa` row 10) is an alternate map a script can make primary
    /// (`SetWorldMapPrimary(GetObjectByTag("gxa_world_map"))` in `gxa_module_start`), with its own travel table and image,
    /// its own handle and its own block of script pin indices.
    #[test]
    fn the_awakening_map_is_an_alternate_map() {
        assert_eq!(AltMap::from_tag("gxa_world_map"), Some(AltMap::Awakening));
        assert_eq!(AltMap::Awakening.tag(), "gxa_world_map");
        assert_eq!(AltMap::Awakening.travel(), "target_wps_gxa");
        assert_eq!(AltMap::Awakening.image(), "ep1_worldmap");
        let handle = map_handle(AWAKENING_MAP).expect("a handle for gxa_world_map");
        assert_eq!(map_tag_of_handle(handle), Some(AWAKENING_MAP));
        // Fade, Wide Open World and the others keep their handles
        assert_eq!(map_handle(FADE_MAP), Some(ObjectId(0x7D00_0004)));
        assert_eq!(WorldMapState::script_index(AWAKENING_MAP, 3), Some(6003));
    }

    /// `denpt_map` names the city map with `GetObjectByTag("denerim")` and passes the handle to `SetWorldMapPrimary`; before
    /// pass 672 the tag gave INVALID, so the party in Denerim kept the Wide Open World and the district pins
    /// (`wml_den_alienage`, ...) of the market's exits did not exist (`den200ip_northwest_exit` opened a map without them).
    /// The saves made in Denerim name the map `denerim` too.
    #[test]
    fn the_denerim_city_map_is_a_map_the_scripts_name() {
        let handle = map_handle(DENERIM_MAP).expect("a handle for the tag `denerim`");
        assert_eq!(map_tag_of_handle(handle), Some(DENERIM_MAP));
        assert_eq!(AltMap::from_tag("denerim"), Some(AltMap::Denerim));
        assert_eq!(AltMap::Denerim.tag(), "denerim");
        assert_eq!(AltMap::Denerim.travel(), "target_wps_denerim");
        // The other maps' handles stay where they were
        assert_eq!(map_handle(WIDE_OPEN_WORLD_MAP), Some(ObjectId(0x7D00_0000)));
        assert_eq!(map_handle(UNDERGROUND_MAP), Some(ObjectId(0x7D00_0001)));
        assert_eq!(map_handle(CLIMAX_MAP), Some(ObjectId(0x7D00_0002)));
    }

    /// The swap button exchanges the two maps (pass 681): with the city map primary and the Wide Open World secondary, one
    /// press shows the wide map and makes the city the secondary, and a second press undoes it. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_swap_button_exchanges_the_primary_and_the_secondary_map() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            return;
        };
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut state = WorldMapState::default();
        assert!(!swap_maps(&mut state, &rm), "no secondary named");
        assert!(set_primary_map_for_scripts(
            &mut state,
            &rm,
            Some(AltMap::Denerim)
        ));
        state.secondary = Some(WIDE_OPEN_WORLD_MAP);
        assert!(swap_maps(&mut state, &rm));
        assert_eq!(state.primary_alt, None);
        assert_eq!(state.secondary, Some(DENERIM_MAP));
        assert!(swap_maps(&mut state, &rm));
        assert_eq!(state.primary_alt, Some(AltMap::Denerim));
        assert_eq!(state.secondary, Some(WIDE_OPEN_WORLD_MAP));
    }

    /// The install's Denerim map: the Alienage and the market are pins of it, and the travel table takes a trip from the
    /// market to the Alienage. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_has_the_denerim_city_map() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut state = WorldMapState::default();
        assert!(set_primary_map_for_scripts(
            &mut state,
            &rm,
            Some(AltMap::Denerim)
        ));
        assert_eq!(state.primary_alt, Some(AltMap::Denerim));
        let index = state
            .pin_index_by_tag("wml_den_alienage")
            .expect("the Alienage pin");
        let area = state.pin_at(index).map(|p| p.area.clone()).unwrap();
        assert_eq!(area, "den300ar_elven_alienage");
        assert!(state.pin_index_by_tag("wml_den_market").is_some());
        let travel = state.travel.as_ref().expect("the Denerim travel table");
        assert!(
            travel.arrival("den200ar_market", &area).is_some(),
            "a trip from the market to the Alienage has a waypoint"
        );
        // The Wide Open World is the secondary map (`denpt_map` 0x4591): a pin click on it swaps the maps, and the city
        // map's own states stay apart while the wide map shows
        state.set_state(index, STATE_ACTIVE);
        assert!(set_primary_map_for_scripts(&mut state, &rm, None));
        assert_eq!(state.primary_alt, None);
        assert!(state.pin_index_by_tag("wml_wow_redcliffe").is_some());
        assert!(set_primary_map_for_scripts(
            &mut state,
            &rm,
            Some(AltMap::Denerim)
        ));
        assert_eq!(state.state_of(index), Some(STATE_ACTIVE));
    }

    /// Pass 685, the trips of every map on the install: each pin's area is an area of the campaign, the pin's own default
    /// waypoint is in it, and every arrival the map's travel table gives for a pin's area (from any other pin's area) is a
    /// waypoint of that area that lies on its navigation grid (within 2 m of a walkable cell), so `Play::place_hero` finds it
    /// (a tag it does not find puts the party at the start point). Fails list the pin, the table and the cell.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn every_pin_of_every_map_arrives_in_its_area_at_a_waypoint_on_its_grid() {
        use std::collections::HashMap;

        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let (rm, _) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let found = crate::campaigns::Campaigns::discover(&dir);
        let campaign = found.campaign("Single Player").expect("single player");
        let map_type = aurora::filetype::from_extension("map").unwrap();
        let gda = aurora::filetype::from_extension("gda").unwrap();
        let maps = [
            (WIDE_OPEN_WORLD_MAP, WIDE_OPEN_TRAVEL),
            (UNDERGROUND_MAP, UNDERGROUND_TRAVEL),
            (CLIMAX_MAP, CLIMAX_TRAVEL),
            (DENERIM_MAP, DENERIM_TRAVEL),
        ];
        // The area's waypoints and whether each lies near a walkable cell, read once per area.
        let mut areas: HashMap<String, Option<Vec<(String, bool)>>> = HashMap::new();
        let mut waypoints_of = |name: &str| -> Option<Vec<(String, bool)>> {
            areas
                .entry(name.to_string())
                .or_insert_with(|| {
                    let node = campaign.area_node(name)?;
                    let area = crate::area::load_area(&rm, &node.area, &node.environment).ok()?;
                    let nav = crate::physics::NavMesh::build(&rm, &area).ok();
                    Some(
                        area.waypoints
                            .iter()
                            .map(|w| {
                                let near = nav.as_ref().is_some_and(|n| {
                                    n.nearest_walkable_point(w.position).is_some_and(|p| {
                                        (p[0] - w.position[0]).hypot(p[1] - w.position[1]) <= 2.0
                                    })
                                });
                                (w.tag.clone(), near)
                            })
                            .collect(),
                    )
                })
                .clone()
        };
        let (mut pins, mut cells) = (0, 0);
        let mut fails: Vec<String> = Vec::new();
        for (map_name, travel_name) in maps {
            let map = read_map(&rm.get(map_name, map_type).unwrap()).unwrap();
            let travel = TravelTable::new(
                aurora::gda::Table::from_gda(&rm.get(travel_name, gda).unwrap()).unwrap(),
            );
            // `no_such_area` is the crossroads pins' placeholder (a random encounter's stop, not a place)
            for pin in map
                .pins
                .iter()
                .filter(|p| !p.area.is_empty() && p.area != "no_such_area")
            {
                pins += 1;
                let Some(waypoints) = waypoints_of(&pin.area) else {
                    fails.push(format!(
                        "{map_name}/{}: area {} is not loadable",
                        pin.tag, pin.area
                    ));
                    continue;
                };
                let check = |tag: &str, what: &str, fails: &mut Vec<String>| match waypoints
                    .iter()
                    .find(|(t, _)| t == tag)
                {
                    None => {
                        // Where the tag is a waypoint instead, if anywhere
                        let elsewhere: Vec<String> = campaign
                            .areas()
                            .iter()
                            .filter_map(|n| {
                                crate::area::load_area(&rm, &n.area, &n.environment).ok()
                            })
                            .filter(|a| a.waypoints.iter().any(|w| w.tag == tag))
                            .map(|a| a.resref)
                            .collect();
                        fails.push(format!(
                            "{map_name}/{}: {what} {tag:?} is not a waypoint of {} (it is one of {elsewhere:?})",
                            pin.tag, pin.area
                        ))
                    }
                    Some((_, false)) => fails.push(format!(
                        "{map_name}/{}: {what} {tag:?} of {} is more than 2 m from a walkable cell",
                        pin.tag, pin.area
                    )),
                    Some(_) => {}
                };
                if !pin.waypoint.is_empty() {
                    check(&pin.waypoint, "the pin's waypoint", &mut fails);
                }
                for source in map
                    .pins
                    .iter()
                    .filter(|p| !p.area.is_empty() && p.area != pin.area)
                {
                    if let Some(tag) = travel.arrival(&source.area, &pin.area) {
                        cells += 1;
                        check(
                            &tag,
                            &format!("the arrival from {}", source.area),
                            &mut fails,
                        );
                    }
                }
            }
        }
        fails.sort();
        fails.dedup();
        // The install's own slip, kept as found: `target_wps_denerim` sends a trip from `den971ar_franderel_estate_2` to
        // the Franderel estate to `wmw_lc_end_assassin`, a waypoint of `den964ar_end_assassin`. The port finds no waypoint
        // of that tag in the target area and puts the party at the start point (`place_hero`); the exe's fallback is not read.
        let slips = fails.len();
        fails.retain(|f| !f.contains("wmw_lc_end_assassin"));
        eprintln!(
            "WORLDMAP {} known slip(s) of the install left out",
            slips - fails.len()
        );
        eprintln!(
            "WORLDMAP {pins} pins, {cells} travel table cells, {} fails",
            fails.len()
        );
        for f in &fails {
            eprintln!("WORLDMAP fail {f}");
        }
        assert!(pins > 40 && cells > 500, "{pins} pins, {cells} cells");
        assert!(
            fails.is_empty(),
            "{} fails, see WORLDMAP lines",
            fails.len()
        );
    }
}
