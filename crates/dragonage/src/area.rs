//! Dragon Age: Origins area data: the ARL environment and the ARE instance lists.
//!
//! Port of the data-loading part of `src/engines/dragonage/area.cpp`. Rooms are only listed
//! here (id, name, RML file, bounds). Their models are loaded by the room code, not here.
//! Area RIMs are not indexed here either: the caller's resource manager must already hold the
//! ARE, as `dao::index_dao` does for the single player campaign.

use aurora::error::format_err;
use aurora::gff3::{Gff3, Struct as Gff3Struct};
use aurora::gff4::{Gff4, Struct as Gff4Struct};
use aurora::locstring::LocString;
use aurora::resman::ResMan;
use aurora::{filetype, Result};

use crate::creature::Creature;
use crate::object;
use crate::placeable::{self, Placeable};
use crate::trigger::TriggerInstance;
use crate::waypoint::Waypoint;

const ARL_VERSION: u32 = u32::from_be_bytes(*b"V4.0");
const ARL_TYPE: u32 = u32::from_be_bytes(*b"ARL ");
const ARE_TYPE: u32 = u32::from_be_bytes(*b"ARE ");
/// Label of the room structs in an ARL room list.
const ROOM_LABEL: u32 = u32::from_be_bytes(*b"ROOM");

// ARL fields (GFF4 field IDs from src/aurora/gff4fields.h).
const ENV_AREA_ID: u32 = 3011;
const ENV_AREA_NAME: u32 = 3012;
const ENV_AREA_ROOM_LIST: u32 = 3016;
const ENV_AREA_SKYDOME_MODEL: u32 = 3025;
const ENV_AREA_CHUNK_IS_CHUNK: u32 = 3122;
const ENV_AREA_LAYOUT_NAME: u32 = 3127;
const ENV_AREA_START_POINT_NAME: u32 = 3128;
/// `EnvMinimapLowerLeftPoint` and `EnvMinimapUpperRightPoint`: the world bounds of the minimap
/// image (the ids are the `kGFF4Env*` values of `src/aurora/gff4fields.h`).
const ENV_MINIMAP_LOWER_LEFT: u32 = 3138;
const ENV_MINIMAP_UPPER_RIGHT: u32 = 3139;

const ENV_ROOM_ID: u32 = 3031;
const ENV_ROOM_NAME: u32 = 3032;
const ENV_ROOM_FILE: u32 = 3033;
const ENV_ROOM_LOWER_LEFT: u32 = 3140;
const ENV_ROOM_UPPER_RIGHT: u32 = 3141;

/// A loaded area: its ARE instance lists and the ARL environment it uses.
#[derive(Debug, Clone, PartialEq)]
pub struct Area {
    /// ARE resref.
    pub resref: String,
    /// ARL resref, the environment the area was loaded with.
    pub environment: String,
    /// `EnvAreaID` of the environment, -1 if absent.
    pub environment_id: i64,
    /// `EnvAreaName` of the environment.
    pub environment_name: String,
    /// `EnvAreaSkydomeModel`.
    pub skydome: String,
    /// `EnvAreaStartPointName`.
    pub start_point: String,
    /// `EnvAreaLayoutName`, the layout RIM base name.
    pub layout: String,
    /// `EnvAreaChunkIsChunk`. The room list describes terrain tiles in a chunked environment.
    pub chunked: bool,
    pub rooms: Vec<AreaRoom>,
    /// The minimap's world bounds, lower left and upper right, from the ARL. None if absent.
    pub minimap: Option<([f32; 3], [f32; 3])>,

    /// ARE `Tag`.
    pub tag: String,
    /// ARE `Name`.
    pub name: LocString,
    /// ARE script resref, if any.
    pub script: Option<String>,
    /// The ARE's per-event scripts. See [`AreaScripts`].
    pub event_scripts: AreaScripts,
    /// ARE `North`: the quarter turns of the minimap (0 to 3, 32 of the 238 areas have 1 to 3; the minimap movie turns the map
    /// by 90 degrees per step when it reads it as `Area.North`).
    pub north: i32,
    /// ARE `NoRest` (the area reader 0x682a70 stores it at area+0x66c; its consumers in the exe are not found, pass 734).
    pub no_rest: bool,
    pub waypoints: Vec<Waypoint>,
    pub placeables: Vec<Placeable>,
    pub creatures: Vec<Creature>,
    /// The ARE `TriggerList`. See [`crate::trigger`].
    pub triggers: Vec<TriggerInstance>,
    /// The ARE `StageList` (1,039 entries in the 238 areas; the area loader's read is at `0x682f5b`): the places a
    /// conversation's stage layout (`.stg`, the line's `stage_name`) can be put.
    pub stages: Vec<StageInstance>,
}

/// One element of an ARE `StageList`: a placed stage (`TemplateResRef` such as `stage_arl200_perth`).
#[derive(Debug, Clone, PartialEq)]
pub struct StageInstance {
    pub tag: String,
    pub template_resref: String,
    pub position: [f32; 3],
    /// Quaternion `[x, y, z, w]`.
    pub orientation: [f32; 4],
    pub active: bool,
}

impl StageInstance {
    fn from_gff3(gff: &aurora::gff3::Struct<'_>) -> Result<StageInstance> {
        Ok(StageInstance {
            tag: gff.get_string("Tag")?.unwrap_or_default(),
            template_resref: gff.get_string("TemplateResRef")?.unwrap_or_default(),
            position: object::position(gff)?,
            orientation: object::orientation(gff)?,
            active: gff.get_sint_or("Active", 1)? != 0,
        })
    }
}

/// The per-event script resrefs an ARE carries: `OnEnter`, `OnExit`, `OnHeartbeat` and
/// `OnUserDefined`. The area loader reads exactly these four, plus `ScriptResRefID`, in
/// `FUN_00682a70` (DAOrigins.exe 0x682a70, field names at 0xb0dbe8..0xb0dc08). Which event type
/// fires each one is not verified; see `world::area_event_scripts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AreaScripts {
    pub on_enter: Option<String>,
    pub on_exit: Option<String>,
    pub on_heartbeat: Option<String>,
    pub on_user_defined: Option<String>,
}

/// A room record from the ARL room list.
#[derive(Debug, Clone, PartialEq)]
pub struct AreaRoom {
    /// `EnvRoomID`, -1 if absent.
    pub id: i64,
    /// `EnvRoomName`.
    pub name: String,
    /// `EnvRoomFile`: the room's RML base name.
    pub file: String,
    /// `EnvRoomLowerLeftPoint`.
    pub lower_left: Option<[f32; 3]>,
    /// `EnvRoomUpperRightPoint`.
    pub upper_right: Option<[f32; 3]>,
}

/// Load the area `resref` in the environment `environment` (an ARL resref).
///
/// `rm` must already index both resources, as `dao::index_dao` and `dao::index_addin` do.
/// Fails if either resource is missing or unparsable. Errors name the offending resource.
pub fn load_area(rm: &ResMan, resref: &str, environment: &str) -> Result<Area> {
    let mut area = load_environment(rm, environment)?;
    area.resref = resref.to_string();
    load_are(rm, resref, &mut area)?;
    Ok(area)
}

/// Read an ARL environment file. Instance fields are left empty.
pub fn load_environment(rm: &ResMan, environment: &str) -> Result<Area> {
    let data = rm
        .get(environment, file_type("arl"))
        .map_err(|e| with_context(e, &format!("ARL \"{environment}\"")))?;
    let gff = Gff4::parse_with_type(data, ARL_TYPE)?;
    if gff.type_version() != ARL_VERSION {
        return format_err(format!("ARL \"{environment}\": unsupported version"));
    }

    let top = gff.top_level();
    let rooms = match top.get_struct_list(ENV_AREA_ROOM_LIST)? {
        Some(list) => list
            .into_iter()
            .flatten()
            .filter(|room| room.label() == ROOM_LABEL)
            .map(|room| read_room(&room))
            .collect::<Result<Vec<_>>>()?,
        None => Vec::new(),
    };

    Ok(Area {
        resref: String::new(),
        environment: environment.to_string(),
        environment_id: top.get_sint(ENV_AREA_ID)?.unwrap_or(-1),
        environment_name: top.get_string(ENV_AREA_NAME)?.unwrap_or_default(),
        skydome: top.get_string(ENV_AREA_SKYDOME_MODEL)?.unwrap_or_default(),
        start_point: top
            .get_string(ENV_AREA_START_POINT_NAME)?
            .unwrap_or_default(),
        layout: top.get_string(ENV_AREA_LAYOUT_NAME)?.unwrap_or_default(),
        chunked: top.get_bool(ENV_AREA_CHUNK_IS_CHUNK)?.unwrap_or(false),
        rooms,
        minimap: top
            .get_vector3(ENV_MINIMAP_LOWER_LEFT)?
            .zip(top.get_vector3(ENV_MINIMAP_UPPER_RIGHT)?),
        tag: String::new(),
        name: LocString::new(),
        script: None,
        event_scripts: AreaScripts::default(),
        north: 0,
        no_rest: false,
        waypoints: Vec::new(),
        stages: Vec::new(),
        placeables: Vec::new(),
        creatures: Vec::new(),
        triggers: Vec::new(),
    })
}

fn read_room(room: &Gff4Struct<'_>) -> Result<AreaRoom> {
    Ok(AreaRoom {
        id: room.get_sint(ENV_ROOM_ID)?.unwrap_or(-1),
        name: room.get_string(ENV_ROOM_NAME)?.unwrap_or_default(),
        file: room.get_string(ENV_ROOM_FILE)?.unwrap_or_default(),
        lower_left: room.get_vector3(ENV_ROOM_LOWER_LEFT)?,
        upper_right: room.get_vector3(ENV_ROOM_UPPER_RIGHT)?,
    })
}

/// Read an ARE file into `area`, filling its tag, name, script and instance lists.
fn load_are(rm: &ResMan, resref: &str, area: &mut Area) -> Result<()> {
    let data = rm
        .get(resref, file_type("are"))
        .map_err(|e| with_context(e, &format!("ARE \"{resref}\"")))?;
    let gff = Gff3::parse_expecting(&data, ARE_TYPE)?;
    let top = gff.top();

    area.tag = top.get_string("Tag")?.unwrap_or_default();
    area.name = object::locstring(&top, "Name");
    area.script = object::script(&top)?;
    area.north = top.get_sint_or("North", 0)? as i32;
    area.no_rest = top.get_bool("NoRest")?.unwrap_or(false);
    area.event_scripts = AreaScripts {
        on_enter: object::named_script(&top, "OnEnter")?,
        on_exit: object::named_script(&top, "OnExit")?,
        on_heartbeat: object::named_script(&top, "OnHeartbeat")?,
        on_user_defined: object::named_script(&top, "OnUserDefined")?,
    };

    area.waypoints = read_waypoints(&top)?;
    if top.has_field("StageList") {
        area.stages = instances(&top, "StageList", StageInstance::from_gff3)?;
    }
    if top.has_field("PlaceableList") {
        area.placeables = top
            .list("PlaceableList")?
            .iter()
            .map(|instance| {
                let template = instance.get_string("TemplateResRef")?.unwrap_or_default();
                match placeable::read_blueprint(rm, &template) {
                    Some(blueprint) => Placeable::from_gff3(&instance, Some(&blueprint.top())),
                    None => Placeable::from_gff3(&instance, None),
                }
            })
            .collect::<Result<Vec<_>>>()?;
    }
    if top.has_field("CreatureList") {
        area.creatures = instances(&top, "CreatureList", Creature::from_gff3)?;
    }
    if top.has_field("TriggerList") {
        area.triggers = instances(&top, "TriggerList", TriggerInstance::from_gff3)?;
    }
    Ok(())
}

/// Read authored spawn and map waypoints without loading rooms or other objects.
pub(crate) fn authored_waypoints(rm: &ResMan, area: &str) -> Result<Vec<Waypoint>> {
    let data = rm.get(area, file_type("are"))?;
    read_waypoints(&Gff3::parse_expecting(&data, ARE_TYPE)?.top())
}

fn read_waypoints(top: &Gff3Struct<'_>) -> Result<Vec<Waypoint>> {
    if top.has_field("WaypointList") {
        instances(top, "WaypointList", Waypoint::from_gff3)
    } else {
        Ok(Vec::new())
    }
}

fn instances<T>(
    top: &Gff3Struct<'_>,
    label: &str,
    read: impl Fn(&Gff3Struct<'_>) -> Result<T>,
) -> Result<Vec<T>> {
    top.list(label)?.iter().map(|s| read(&s)).collect()
}

fn file_type(ext: &str) -> u16 {
    filetype::from_extension(ext).expect("known file type")
}

/// Prefix an error with the resource it came from. Missing resources keep their error kind.
fn with_context(err: aurora::Error, what: &str) -> aurora::Error {
    match err {
        aurora::Error::NotFound(msg) => aurora::Error::NotFound(format!("{what}: {msg}")),
        other => aurora::Error::Format(format!("{what}: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pass 769: an ARE `StageList` entry is read with its template, tag, place and `Active`.
    #[test]
    fn a_stage_list_entry_is_read() {
        let mut w = aurora::gff3::Gff3Writer::new(
            u32::from_be_bytes(*b"ARE "),
            u32::from_be_bytes(*b"V3.2"),
        );
        let e = w.top().add_list("StageList").add_struct(14);
        e.add_resref("TemplateResRef", "stage_arl200_perth");
        e.add_exostring("Tag", "stage_arl200_perth");
        e.add_double("XPosition", 99.5);
        e.add_double("WOrientation", 1.0);
        let gff = Gff3::parse(&w.to_bytes()).expect("parse");
        let stages = instances(&gff.top(), "StageList", StageInstance::from_gff3).expect("stages");
        assert_eq!(stages.len(), 1);
        assert_eq!(stages[0].template_resref, "stage_arl200_perth");
        assert_eq!(stages[0].position, [99.5, 0.0, 0.0]);
        assert_eq!(stages[0].orientation[3], 1.0);
        assert!(stages[0].active, "Active defaults to on");
    }
}
