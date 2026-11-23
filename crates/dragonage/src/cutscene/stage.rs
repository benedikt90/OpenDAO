//! Dragon Age: Origins cutscene stages (`.stg`, GFF4): the named places and cameras a cutscene's
//! stage actions refer to by name.
//!
//! The field IDs are the `kGFF4Cutscene*` constants of `src/aurora/gff4fields.h`, where the stage
//! fields are not named. Labels 1, 4 and 5 are the generic name, position and orientation fields
//! (as in the `.cut` actors). The rest are named by their observed contents only.

use aurora::gff4::Gff4;
use aurora::Result;

use crate::plot::{structs, text};

/// Top-level list of places (actor and object placements).
const PLACES: u32 = 11000;
/// Top-level list of cameras.
const CAMERAS: u32 = 11001;
const NAME: u32 = 1;
const POSITION: u32 = 4;
const ORIENTATION: u32 = 5;
/// A string of the place, unidentified. Observed values: `camera1`, `camf_all`.
const PLACE_TAG: u32 = 11004;
/// Field of view of a camera, in degrees.
const CAMERA_FOV: u32 = 11003;
/// Strings of a camera, unidentified. Observed values: `player`, `owner`, `soldier_1`.
const CAMERA_TARGET: u32 = 11006;
const CAMERA_OWNER: u32 = 11007;
const CAMERA_ACTOR_TAG: u32 = 11008;
/// Unidentified mode value of a camera. Observed as 0, 1 or 2.
const CAMERA_MODE: u32 = 11009;

/// A named placement of a place or actor.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StagePlace {
    pub name: String,
    /// Unidentified string (label 11004).
    pub tag: String,
    pub position: [f32; 3],
    pub orientation: [f32; 4],
}

/// A named camera.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StageCamera {
    pub name: String,
    /// Field of view in degrees.
    pub fov: f32,
    pub position: [f32; 3],
    pub orientation: [f32; 4],
    /// Unidentified strings (labels 11006 to 11008) and mode (label 11009).
    pub target: String,
    pub owner: String,
    pub actor_tag: String,
    pub mode: i64,
}

/// A cutscene stage, from a `.stg` file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stage {
    pub places: Vec<StagePlace>,
    pub cameras: Vec<StageCamera>,
}

impl Stage {
    /// Parse a `.stg` file.
    pub fn parse(data: &[u8]) -> Result<Stage> {
        let gff = Gff4::parse(data.to_vec())?;
        let top = gff.top_level();

        let places = structs(&top, PLACES)?
            .iter()
            .map(|s| {
                Ok(StagePlace {
                    name: text(s, NAME)?,
                    tag: text(s, PLACE_TAG)?,
                    position: s.get_vector3(POSITION)?.unwrap_or_default(),
                    orientation: s.get_vector4(ORIENTATION)?.unwrap_or([0.0, 0.0, 0.0, 1.0]),
                })
            })
            .collect::<Result<Vec<_>>>()?;

        let cameras = structs(&top, CAMERAS)?
            .iter()
            .map(|s| {
                Ok(StageCamera {
                    name: text(s, NAME)?,
                    fov: s.get_f32(CAMERA_FOV)?.unwrap_or(0.0),
                    position: s.get_vector3(POSITION)?.unwrap_or_default(),
                    orientation: s.get_vector4(ORIENTATION)?.unwrap_or([0.0, 0.0, 0.0, 1.0]),
                    target: text(s, CAMERA_TARGET)?,
                    owner: text(s, CAMERA_OWNER)?,
                    actor_tag: text(s, CAMERA_ACTOR_TAG)?,
                    mode: s.get_sint(CAMERA_MODE)?.unwrap_or(0),
                })
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(Stage { places, cameras })
    }

    /// The camera called `name`, if the stage has one.
    pub fn camera(&self, name: &str) -> Option<&StageCamera> {
        self.cameras
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }
}
