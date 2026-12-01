//! Dragon Age: Origins models and materials, CPU side only.
//!
//! Port of the parsing parts of `src/graphics/aurora/model_dragonage.cpp` and
//! of the room model list in `src/engines/dragonage/room.cpp`:
//!
//! - MMH: the model hierarchy (GFF4), a tree of nodes with transforms.
//! - MSH: mesh chunks (GFF4 headers with raw index and vertex buffers).
//! - MAO: material objects, in GFF4 or XML form.
//! - RML: the room layout (GFF4), with the room's models and lightmap atlases.
//!
//! Nothing here touches the GPU. The results are plain vectors and strings.
//!
//! Differences from the C++:
//! - Bone weights, bone indices and tangents are decoded, although the C++ skips them.
//!   Bone indices are stored as `f32`, like every other decoded value. They are local to the
//!   mesh: [`MeshData::bones`] (MMH field 6255) maps them to skin bones, and [`ModelNode::bone`]
//!   (field 6254) gives each node's skin bone.
//! - Vertex colors keep their decoded alpha. The C++ overwrites it with 255 as a shader workaround.
//! - Only the first two texture coordinate sets are kept, but all are decoded.
//! - Validation of mesh chunks happens when the MSH is parsed, not only for the chunks a
//!   model references.
//! - A missing RML orientation defaults to identity. The C++ uses an all-zero quaternion,
//!   which produces no rotation either.
//! - XML material objects are read with case-insensitive names and a leading UTF-8 byte order
//!   mark is skipped. The C++ XML parser lowercases names; it rejects the BOM.
//! - The C++ attaches the room's lightmap atlas to a mesh only if its MAO has an
//!   `mml_tLightmap` texture. That needs the MAO, so the caller does the check, using the
//!   [`Lightmaps`] entry for [`MeshData::id`] and [`MaterialData::textures`].
//!
//! Known quirks kept from the C++:
//! - The 10-10-10-2 formats use 14-bit masks, so their fields overlap. No Dragon Age
//!   model uses these formats in the core game data.
//! - Index format 1 (probably 32-bit indices) is rejected, as the C++ does. Three meshes in
//!   the game data use it, so the models containing them do not load.
//! - aurora's GFF4 reader keeps the NUL terminator of counted strings. [`MaterialData`] and
//!   the other names here are trimmed of it, which the aurora reader itself should do.

use std::collections::BTreeMap;

use aurora::error::format_err;
use aurora::gff4::{FieldType, Gff4, Struct};
use aurora::{Error, Result};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

const fn tag(id: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*id)
}

fn tag_string(id: u32) -> String {
    String::from_utf8_lossy(&id.to_be_bytes()).into_owned()
}

// File types and versions
const MMH_TYPE: u32 = tag(b"MMH ");
const MMH_VERSION: u32 = tag(b"V0.1");
const MSH_TYPE: u32 = tag(b"MESH");
const MSH_VERSIONS: [u32; 2] = [tag(b"V0.1"), tag(b"V1.0")];
const MAO_TYPE: u32 = tag(b"MAO ");
const RML_TYPE: u32 = tag(b"RML ");
const RML_VERSION: u32 = tag(b"V4.0");

// Struct labels
const LABEL_NODE: u32 = tag(b"node");
const LABEL_MSHH: u32 = tag(b"mshh");
const LABEL_CRST: u32 = tag(b"crst");
/// A weapon trail node (`wtrl`, `Cylinder13` of every melee weapon): a transform node that names the trail's material
/// (`weapontrail_streaks`) and two floats (see [`WeaponTrail`]). It has no mesh; the engine builds the ribbon at run time.
const LABEL_WTRL: u32 = tag(b"wtrl");
/// Point light nodes (`nplt`), particle emitter nodes (`nemt`) and emitter groups (`emtg`). They
/// are transform nodes like `node`, with their light or emitter fields (see [`PointLight`]).
const LABEL_NPLT: u32 = tag(b"nplt");
const LABEL_NEMT: u32 = tag(b"nemt");
const LABEL_EMTG: u32 = tag(b"emtg");
/// Sorted emitter groups (`nemg`): transform nodes whose material is `sortedemitter`, holding the
/// emitters of a blood spray (`fxa_blood_imp_p`). The walk dropped them, and their emitters with
/// them, until pass 231.
const LABEL_NEMG: u32 = tag(b"nemg");
/// A light probe node (`nlpr`, "NewLightProbe") with its reflection map (`nrfl`, the cube
/// `<layout>_probe_<id>.dds`) and irradiance (`nirr`, the `.mtx` name and its three matrices).
const LABEL_NLPR: u32 = tag(b"nlpr");
const LABEL_NRFL: u32 = tag(b"nrfl");
const LABEL_NIRR: u32 = tag(b"nirr");
const LABEL_TRSL: u32 = tag(b"trsl");
const LABEL_ROTA: u32 = tag(b"rota");
const LABEL_CHNK: u32 = tag(b"chnk");
const LABEL_DECL: u32 = tag(b"decl");
const LABEL_MDL: u32 = tag(b"MDL ");
const LABEL_FLOT: u32 = tag(b"flot");
const LABEL_FLT4: u32 = tag(b"flt4");
const LABEL_TEX: u32 = tag(b"tex ");

// Field labels
const F_NAME: u32 = 2;
const F_POSITION: u32 = 4;
const F_ORIENTATION: u32 = 5;
const F_MMH_NAME: u32 = 6000;
const F_MMH_MATERIAL_OBJECT: u32 = 6001;
const F_MMH_ID: u32 = 6004;
const F_MMH_MSH_NAME: u32 = 6005;
const F_MMH_MESH_GROUP_NAME: u32 = 6006;
const F_MMH_TRANSLATION: u32 = 6047;
const F_MMH_ROTATION: u32 = 6048;
const F_MMH_CHILDREN: u32 = 6999;
/// The cube map name of a probe's reflection map, the name of its irradiance file, and the red,
/// green and blue irradiance matrices (16 floats each).
const F_MMH_PROBE_CUBE: u32 = 3104;
const F_MMH_PROBE_IRRADIANCE_FILE: u32 = 6253;
const F_MMH_PROBE_SH: [u32; 3] = [6336, 6337, 6338];
const F_MMH_POINT_LIGHT_COLOR: u32 = 6007;
const F_MMH_POINT_LIGHT_RADIUS: u32 = 6008;
const F_MMH_LIGHT_AFFECT_DOMAIN: u32 = 6296;
const F_MMH_LIGHT_INTENSITY_VARIATION: u32 = 6249;
const F_MMH_LIGHT_INTENSITY_PERIOD: u32 = 6250;
const F_MMH_LIGHT_INTENSITY_PERIOD_DELTA: u32 = 6251;
const F_MMH_LIGHT_OWNER_COLOR: u32 = 6340;
const F_MMH_LIGHT_GROUP_ID: u32 = 6004;
const F_MMH_LIGHT_RESTRICTED: u32 = 6339;
const F_MMH_LIGHT_PRIORITY: u32 = 6345;
const F_MMH_POINT_LIGHT_STATIC: u32 = 6009;
const F_MMH_EMIT_BIRTH_RATE: u32 = 6011;
const F_MMH_EMIT_BIRTH_RATE_RANGE: u32 = 6012;
const F_MMH_EMIT_LIFE: u32 = 6013;
const F_MMH_EMIT_LIFE_RANGE: u32 = 6014;
const F_MMH_EMIT_SCALE_RANGE: u32 = 6015;
const F_MMH_EMIT_INITIAL_SPEED: u32 = 6016;
const F_MMH_EMIT_INITIAL_SPEED_RANGE: u32 = 6017;
const F_MMH_EMIT_ACCELERATION: u32 = 6018;
const F_MMH_EMIT_ROTATION_SPEED: u32 = 6019;
const F_MMH_EMIT_ROTATION_SPEED_RANGE: u32 = 6020;
const F_MMH_EMIT_ROTATIONAL_ACCELERATION: u32 = 6021;
const F_MMH_EMIT_MOVEMENT_RATE: u32 = 6022;
const F_MMH_EMIT_SPAWN_SPREAD_X: u32 = 6023;
const F_MMH_EMIT_SPAWN_SPREAD_Y: u32 = 6024;
const F_MMH_EMIT_MOVEMENT_SPREAD_X: u32 = 6025;
const F_MMH_EMIT_MOVEMENT_SPREAD_Y: u32 = 6026;
const F_MMH_EMIT_GRAVITY_MULTIPLIER: u32 = 6031;
const F_MMH_EMIT_ORIENTATION: u32 = 6037;
const F_MMH_EMIT_INHERITANCE: u32 = 6038;
const F_MMH_EMIT_COLOR_MULTIPLIER: u32 = 6279;
const F_MMH_EMIT_LOD: u32 = 6323;
/// The emitter's mode byte (blueprint `+0x174`, read by `FUN_00592c60` from field `0x185a`): 1 is a burst emitter.
const F_MMH_EMIT_MODE: u32 = 6234;
const F_MMH_EMIT_SPLAT_WIDTH: u32 = 6310;
const F_MMH_EMIT_SPLAT_HEIGHT: u32 = 6311;
const F_MMH_REMOTE_DECAL_NAME: u32 = 6327;
const F_MMH_REMOTE_FRESNEL_FALLOFF: u32 = 6328;
const F_MMH_REMOTE_INVERT_FRESNEL: u32 = 6329;
const F_MMH_REMOTE_ALPHA: u32 = 6331;
const F_MMH_REMOTE_TINT: u32 = 6332;
const F_MMH_EMIT_SCALE_X_MULTIPLIER: u32 = 6280;
const F_MMH_EMIT_SCALE_Y_MULTIPLIER: u32 = 6281;
const F_MMH_EMIT_WORLD_ACCELERATION: u32 = 6294;
const F_MMH_EMIT_OBJECT_SPACE_ACCELERATION: u32 = 6298;
const F_MMH_EMIT_INITIAL_ROTATION: u32 = 6299;
const F_MMH_EMIT_INITIAL_ROTATION_RANGE: u32 = 6300;
const F_MMH_FLIPBOOK_FPS: u32 = 6180;
const F_MMH_FLIPBOOK_ROWS: u32 = 6181;
const F_MMH_FLIPBOOK_COLUMNS: u32 = 6182;
const F_MMH_FLIPBOOK_RANDOM_START: u32 = 6183;
const F_MMH_FLIPBOOK_TYPE: u32 = 6189;
const F_MMH_AGE_MAP_COUNT: u32 = 6039;
const F_MMH_AGE_MAP_PERCENT: u32 = 6040;
const F_MMH_AGE_MAP_SCALE_X: u32 = 6041;
const F_MMH_AGE_MAP_SCALE_Y: u32 = 6042;
const F_MMH_AGE_MAP_COLOR: u32 = 6043;
const F_MMH_BONE: u32 = 6254;
/// The body part of a crust hook node (`NodeCrustHierarchy`, read into the node at +0x130 by `FUN_00591460`): a row of
/// `crusts.gda`. The engine binds a crust's hook to the node of the target with the same body part, not by name.
const F_MMH_CRUST_PART: u32 = 6235;
const F_MMH_BONE_TABLE: u32 = 6255;
/// The segment length (6292, `WeaponTrailSegmentLength`) and the duration (6293, `WeaponTrailDuration`) of a `wtrl` node.
const F_MMH_TRAIL_SEGMENT_LENGTH: u32 = 6292;
/// Emitter option flags and fields the port reads since pass 770: `ParticlesFollowPath` (6032), `LinkParticlesTogether`
/// (6033), `IsPhysicsEmitter` (6239), `IsPhysicsObjectSpawnEmitter` (6243), the bounciness (6282) and the mesh particle's
/// model (6284).
const F_MMH_EMIT_FOLLOW_PATH: u32 = 6032;
const F_MMH_EMIT_LINK: u32 = 6033;
const F_MMH_EMIT_UV_DISTRIBUTION_SIZE: u32 = 6308;
const F_MMH_EMIT_IS_PHYSICS: u32 = 6239;
const F_MMH_EMIT_PHYSICS_SPAWN: u32 = 6243;
const F_MMH_EMIT_BOUNCINESS: u32 = 6282;
const F_MMH_EMIT_MESH_MODEL: u32 = 6284;
const F_MMH_TRAIL_DURATION: u32 = 6293;
/// The shadow flags of a mesh node (`mshh`), read by the engine's `FUN_0059e5f0` (see [`ShadowFlags`]).
const F_MMH_CAST_RUNTIME_SHADOW: u32 = 6176;
const F_MMH_CAST_BAKED_SHADOW: u32 = 6177;
const F_MMH_RECEIVE_BAKED_SHADOW: u32 = 6301;
const F_MMH_RECEIVE_RUNTIME_SHADOW: u32 = 6304;
/// The sound material of a node (`kGFF4MMHNodeSoundMaterial`), an ID of `sound_movement_footsteps`.
const F_MMH_SOUND_MATERIAL: u32 = 6330;
const F_MESH_CHUNK_VERTEX_SIZE: u32 = 8000;
const F_MESH_CHUNK_VERTEX_COUNT: u32 = 8001;
const F_MESH_CHUNK_INDEX_COUNT: u32 = 8002;
const F_MESH_CHUNK_PRIMITIVE_TYPE: u32 = 8003;
const F_MESH_CHUNK_INDEX_FORMAT: u32 = 8004;
const F_MESH_CHUNK_BASE_VERTEX_INDEX: u32 = 8005;
const F_MESH_CHUNK_VERTEX_OFFSET: u32 = 8006;
const F_MESH_CHUNK_MIN_INDEX: u32 = 8007;
const F_MESH_CHUNK_START_INDEX: u32 = 8009;
const F_MESH_CHUNKS: u32 = 8021;
const F_MESH_VERTEX_DATA: u32 = 8022;
const F_MESH_INDEX_DATA: u32 = 8023;
const F_MESH_CHUNK_VERTEX_DECLARATOR: u32 = 8025;
const F_MESH_DECL_STREAM: u32 = 8026;
const F_MESH_DECL_OFFSET: u32 = 8027;
const F_MESH_DECL_DATATYPE: u32 = 8028;
const F_MESH_DECL_USAGE: u32 = 8029;
const F_MESH_DECL_METHOD: u32 = 8031;
const F_MMH_MATERIAL_LIBRARY: u32 = 6002;
const F_MAO_FLOAT_NAME: u32 = 33002;
const F_MAO_FLOAT_VALUE: u32 = 33003;
const F_MAO_VECTOR_NAME: u32 = 33004;
const F_MAO_VECTOR_VALUE: u32 = 33005;
const F_MAO_TEXTURE_NAME: u32 = 33010;
const F_MAO_TEXTURE_RESOURCE: u32 = 33011;
const F_MAO_MATERIAL: u32 = 33012;
const F_MAO_DEFAULT_SEMANTIC: u32 = 33013;
const F_MAO_FLOATS: u32 = 33016;
const F_MAO_VECTORS: u32 = 33017;
const F_MAO_TEXTURES: u32 = 33020;
const F_RML_ROOM_MODEL_LIST: u32 = 3050;
const F_RML_MODEL_SCALE: u32 = 3059;
const F_RML_MODEL_FILE: u32 = 3063;
const F_RML_LIGHTMAP_PART_ID: u32 = 3235;
const F_RML_LIGHTMAP_ATLAS: u32 = 3323;
const F_RML_LIGHTMAP_OFFSET_SCALE: u32 = 3324;
const F_RML_LIGHTMAP_ATLAS_LIST: u32 = 3326;

/// Declaration usage code meaning "this declaration is not used".
const USAGE_UNUSED: u32 = 0xFFFF_FFFF;
/// Maximum depth of the node hierarchy, guarding against cyclic input.
const MAX_NODE_DEPTH: usize = 64;

const IDENTITY_QUATERNION: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

// .--- Public types

/// Placement of one mesh within a room's lightmap atlas.
#[derive(Debug, Clone, PartialEq)]
pub struct Lightmap {
    /// The lightmap atlas texture.
    pub texture: String,
    /// UV offset (x, y) within the atlas.
    pub offset: [f32; 2],
    /// UV scale (x, y) within the atlas.
    pub scale: [f32; 2],
}

/// Lightmaps of a room's models, keyed by the mesh ID (the `ID` field of a mesh node).
pub type Lightmaps = BTreeMap<String, Lightmap>;

/// Axis-aligned bounding box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

/// What a vertex element holds, from the declaration's usage code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VertexUsage {
    Position,
    BlendWeight,
    BlendIndices,
    Normal,
    PointSize,
    TexCoord,
    Tangent,
    Binormal,
    TessFactor,
    PositionT,
    Color,
    Fog,
    Depth,
    Sample,
    /// Any other usage code. These elements are never read.
    Other(u32),
}

impl VertexUsage {
    fn from_code(code: u32) -> VertexUsage {
        use VertexUsage::*;
        match code {
            0 => Position,
            1 => BlendWeight,
            2 => BlendIndices,
            3 => Normal,
            4 => PointSize,
            5 => TexCoord,
            6 => Tangent,
            7 => Binormal,
            8 => TessFactor,
            9 => PositionT,
            10 => Color,
            11 => Fog,
            12 => Depth,
            13 => Sample,
            other => Other(other),
        }
    }
}

/// The storage format of a vertex element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VertexFormat {
    Float32x1,
    Float32x2,
    Float32x3,
    Float32x4,
    /// Four bytes, each divided by 255.
    Color,
    Uint8x4,
    Sint16x2,
    Sint16x4,
    Uint8x4N,
    Sint16x2N,
    Sint16x4N,
    Uint16x2N,
    Uint16x4N,
    /// Three 10-bit fields and a 2-bit field, read as stored.
    Packed1010102,
    /// As `Packed1010102`, normalized.
    Packed1010102N,
    Float16x2,
    Float16x4,
    /// Any other format code. Reading such an element is an error.
    Other(u32),
}

impl VertexFormat {
    fn from_code(code: u32) -> VertexFormat {
        use VertexFormat::*;
        match code {
            0 => Float32x1,
            1 => Float32x2,
            2 => Float32x3,
            3 => Float32x4,
            4 => Color,
            5 => Uint8x4,
            6 => Sint16x2,
            7 => Sint16x4,
            8 => Uint8x4N,
            9 => Sint16x2N,
            10 => Sint16x4N,
            11 => Uint16x2N,
            12 => Uint16x4N,
            13 => Packed1010102,
            14 => Packed1010102N,
            15 => Float16x2,
            16 => Float16x4,
            other => Other(other),
        }
    }
}

/// One element of a mesh chunk's vertex declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VertexElement {
    pub usage: VertexUsage,
    pub format: VertexFormat,
    /// Byte offset of the element within a vertex.
    pub offset: i32,
}

/// Decoded vertex attributes of one mesh. Each list is empty or has one entry per vertex.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Vertices {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    /// Tangents, with the fourth component as stored.
    pub tangents: Vec<[f32; 4]>,
    /// Binormals (the mesh's own, as the shader reads them), with the fourth component as stored.
    pub binormals: Vec<[f32; 4]>,
    /// First texture coordinate set.
    pub uv0: Vec<[f32; 2]>,
    /// Second texture coordinate set. Remapped into the lightmap atlas if one was given.
    pub uv1: Vec<[f32; 2]>,
    pub colors: Vec<[f32; 4]>,
    /// Storage format of the colour stream, when present.
    pub color_format: Option<VertexFormat>,
    pub bone_weights: Vec<[f32; 4]>,
    /// Bone indices, as decoded values (integers stored as `f32`).
    pub bone_indices: Vec<[f32; 4]>,
}

/// Byte layout of the vertices of a mesh chunk within the vertex data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VertexLayout {
    /// Byte offset of the first vertex.
    pub offset: usize,
    /// Bytes per vertex.
    pub stride: usize,
    pub count: usize,
}

/// A mesh chunk of an MSH file: its layout and vertex declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshChunk {
    pub name: String,
    /// Used declaration elements, in declaration order.
    pub elements: Vec<VertexElement>,
    pub vertex_count: u32,
    pub vertex_size: u32,
    pub vertex_offset: u32,
    pub index_count: u32,
    pub start_index: u32,
}

/// A parsed MSH file. Its index and vertex buffers are kept as raw bytes.
#[derive(Debug, Clone)]
pub struct MshFile {
    pub name: String,
    pub chunks: Vec<MeshChunk>,
    big_endian: bool,
    index_data: Vec<u8>,
    vertex_data: Vec<u8>,
}

/// The four shadow flags of a mesh node (MMH fields 6176, 6177, 6301 and 6304). The engine reads them
/// per mesh in `FUN_0059e5f0`. Every mesh node of the install holds all four.
///
/// Armour `hm_arm_hvya_0.mmh` casts a runtime shadow and receives neither; `plc_ferelden_torch_0.mmh` has all
/// four set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShadowFlags {
    /// `CastRuntimeShadow`: the mesh is drawn into the sun's shadow maps.
    pub cast_runtime: bool,
    /// `CastBakedShadow`: the mesh casts into the baked shadows.
    pub cast_baked: bool,
    /// `ReceiveRuntimeShadow`: the mesh samples the sun's shadow maps.
    pub receive_runtime: bool,
    /// `ReceiveBakedShadow`: the mesh takes the baked shadows.
    pub receive_baked: bool,
}

/// A mesh referenced by a model node.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshData {
    /// The mesh ID from the MMH node. This is the key into [`Lightmaps`].
    pub id: String,
    /// The mesh group name, which names the MSH chunk.
    pub group_name: String,
    /// The MAO resource name, to be loaded with [`MaterialData::parse`].
    pub material_name: String,
    /// The shadow flags of the mesh node (see [`ShadowFlags`]).
    pub shadow: ShadowFlags,
    pub vertices: Vertices,
    /// Triangle list indices into `vertices`.
    pub indices: Vec<u16>,
    /// The bone table of the mesh (MMH field 6255, on the mesh node). The bone indices in
    /// `vertices` are local: local index `i` names skin bone `bones[i]`, which selects the
    /// skeleton's palette entry (MMH field 6254). Empty if the mesh has no table, in which case
    /// the indices are skin bone indices.
    pub bones: Vec<u32>,
    /// Bounds of the positions. `None` if there are no positions.
    pub bounds: Option<Bounds>,
}

/// The kind of an MMH node, from its struct label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    /// A plain node (`node`), or a point light (`nplt`), emitter (`nemt`) or emitter group
    /// (`emtg`) node, which are transforms with their light or emitter in [`ModelNode`].
    Node,
    /// A node with a mesh (`mshh`).
    Mesh,
    /// A crest node (`crst`), which has no mesh of its own here.
    Crest,
}

/// A light probe of an area (`NodeLightProbe`): the cube map of the scene around it, which the
/// character shaders' `smpCubemap0` reflects, and the order-2 irradiance the ambient of a dynamic
/// object comes from (the same numbers as the `.mtx` file named in `irradiance`).
#[derive(Debug, Clone, PartialEq)]
pub struct LightProbe {
    /// The cube map resource (`brc999d_probe_8o.dds`).
    pub cube: String,
    /// The irradiance file (`brc999d_probe_8o.mtx`).
    pub irradiance: String,
    /// The red, green and blue 4x4 matrices of the irradiance, row-major as the file lists them.
    pub sh: [[f32; 16]; 3],
}

/// A point light of a model node (`NodePointLight*`, fields 6007 to 6009). The light sits at the
/// node's origin.
#[derive(Debug, Clone, PartialEq)]
pub struct PointLight {
    /// Colour, RGB, as stored.
    pub color: [f32; 3],
    /// Radius in metres, where the light falls to nothing.
    pub radius: f32,
    /// The light's `NodePointLightIsStatic` flag.
    pub is_static: bool,
    /// `NodeLightAffectDomain` (6296): which draws the light lights (values not decoded; see
    /// NOTES, "Lighting model").
    pub affect_domain: i32,
    /// The alpha of the stored colour (6007).
    pub color_alpha: f32,
    /// The flicker: the intensity varies by this fraction (6249) over a period of this many seconds
    /// (6250), the period varying by the delta (6251). Zero for a steady light.
    pub intensity_variation: f32,
    pub intensity_period: f32,
    pub intensity_period_delta: f32,
    /// Field 6340 (blueprint `+0x15f`, the light's `+0x196`): the light's colour is multiplied by its owner's
    /// user colour (`FUN_0053cd90`), which for an effect is the `Tint` of its row.
    pub owner_colour: bool,
    /// Field 6004 (blueprint `+0x154`, the light's `+0x190`), -1 when absent: the id a per-object light list names.
    pub group_id: i64,
    /// Field 6339 (blueprint `+0x15e`, the light's `+0x195`): the light only counts for an object whose list names its id.
    pub restricted: bool,
    /// Field 6345 (blueprint `+0x15d`, the light's `+0x197`): the ranking's priority byte.
    pub priority: u8,
}

/// One key of an emitter's age map (fields 6040 to 6043): the particle's size and colour when it
/// has lived `percent` of its life. `percent` is 0 to 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AgeKey {
    pub percent: f32,
    /// Width and height of the particle quad, in metres.
    pub scale: [f32; 2],
    /// RGBA. The alpha is the particle's opacity.
    pub color: [f32; 4],
}

/// A particle emitter of a model node (`NodeEmit*`, fields 6011 to 6046), with the material of its
/// particles (fields 6001 and 6002). Its particles are billboards that the material draws.
#[derive(Debug, Clone, PartialEq)]
pub struct Emitter {
    /// The material object (MAO) of the particles, such as `Flare01`.
    pub material: String,
    /// The material library the material is listed in, such as `fx_miscmatlib.mal`.
    pub material_library: String,
    /// Particles born per second.
    pub birth_rate: f32,
    pub birth_rate_range: f32,
    /// Seconds a particle lives.
    pub life: f32,
    pub life_range: f32,
    /// Per-particle size randomisation: a particle's size is its age map's times
    /// `1 + signed_random * scale_range` (`FUN_00584e10`, `FUN_005607c0`).
    pub scale_range: f32,
    /// Metres per second along the emitter's +Z axis.
    pub initial_speed: f32,
    pub initial_speed_range: f32,
    /// A rate (per second) on the particle's velocity: each step `v += v * acceleration * dt`
    /// (`FUN_0057bf30`). It is not an acceleration along the axis: a particle born with speed 0
    /// stays at 0. Negative values slow a particle down.
    pub acceleration: f32,
    /// Revolutions per second a particle turns about its view axis (the engine multiplies by 2 pi
    /// each step, `FUN_0057c7b0`).
    pub rotation_speed: f32,
    pub rotation_speed_range: f32,
    /// Revolutions per second squared (field 6021).
    pub rotational_acceleration: f32,
    /// Half-angles in degrees: the born direction is the emitter's +Z turned about its X axis by
    /// `signed_random * x` and about its Y axis by `signed_random * y`.
    pub spawn_spread: [f32; 2],
    /// Half-angles in degrees of a random turn of a live particle's velocity about the emitter's X
    /// and Y axes, applied at `movement_rate` events per second per particle.
    pub movement_spread: [f32; 2],
    /// Field 6022, `InvEmitterMovementSpreadUpdateDelay`: the events per second of the movement
    /// spread (0: never).
    pub movement_rate: f32,
    /// Multiplier on gravity for the particles (-9.8 m/s^2 in Z).
    pub gravity_multiplier: f32,
    /// The `<emitter>_targetattraction` and `_targetradius` controllers of a phase's `.ani` (286 and 34 of them; the
    /// models carry neither): the acceleration towards the effect's target in m/s^2, and the radius around the target
    /// inside which a particle is gone. Set by the controllers only (0: none).
    pub target_attraction: f32,
    pub target_radius: f32,
    /// Acceleration in m/s^2 added to every particle's velocity (field 6294): in the world's axes,
    /// or in the emitter's when `object_space_acceleration` is set (field 6298).
    pub world_acceleration: [f32; 3],
    pub object_space_acceleration: bool,
    /// Initial angle of a particle about its view axis, and its random range, in radians
    /// (fields 6299 and 6300).
    pub initial_rotation: f32,
    pub initial_rotation_range: f32,
    /// Multiplies the age map's colour (field 6279; the stun crust's alpha is 10) and its scale
    /// (fields 6280 and 6281; the fire crust's flame is 2.5).
    pub color_multiplier: [f32; 4],
    pub scale_multiplier: [f32; 2],
    /// How the quad is oriented (field 6037): 0 faces the camera, 3 is stretched along the
    /// velocity (the stun crust's stars).
    pub orientation: i32,
    /// Field 6038: 0 particles stay where the world has them; 1 and 2 are carried along when the
    /// emitter moves (the crust's fire follows its bone).
    pub inheritance: i32,
    /// The size and colour over the particle's life, sorted by `percent`. Empty if none is stored.
    pub age_map: Vec<AgeKey>,
    /// The flipbook (contact sheet) of the particle texture: the sheet's rows and columns
    /// (1 each for a plain texture), the frames per second, whether a particle starts at a
    /// random frame, and the flipbook type (`MMHEmitterFlipbookType`, not decoded).
    pub flipbook_rows: u32,
    pub flipbook_columns: u32,
    pub flipbook_fps: f32,
    pub flipbook_random_start: bool,
    pub flipbook_type: i32,
    /// Field 6323 (`NodeEmitLod`): the distance class of the emitter. The engine fades the emitter
    /// out when the camera is farther than 2000 m (class 0), 80 m (1) or 30 m (2) from it
    /// (`FUN_00467380`, the table at 0xbf22cc); see [`lod_distance`].
    pub lod: u32,
    /// Field 6234 is 1: a burst emitter. It births no particles per second: when its effect starts it births
    /// `birth_rate + signed_random * birth_rate_range` particles at once, and no more (`FUN_0053ec80`, mode 1:
    /// the count is that sum, once, when `FUN_00549800` has armed it).
    pub burst: bool,
    /// Fields 6310 and 6311 (`NodeEmitSplatParamsWidth` and `Height`): the size in metres of the decal a
    /// splat emitter (its material's semantic is `ContactSheetBlendSplat`) lays on the ground, 0 when the
    /// node has none. The three blood pools read 7, 3 and 1.5 (`fxa_bl_pool_l_p`, `_m_p`, `_s_p`).
    pub splat: [f32; 2],
    /// The colour of the splat's own two-key map (a child of the splat struct, shaped like an age map): the
    /// blood pools' dark red `(0.4, 0, 0, 1)`. White when the node has none.
    pub splat_colour: [f32; 4],
    /// `LinkParticlesTogether` (6033): draw a strip through the live particles and the emitter.
    pub link_particles: bool,
    /// `UVDistributionSize` (6308): number of links per texture repeat. Zero maps it to the whole strip.
    pub linked_uv_distribution: u32,
    /// `ParticlesFollowPath` (6032, 25 emitters): the particles ride the emitter's own path (its animation); the port
    /// carries them with the emitter as `inheritance` does (GUESSED).
    pub follow_path: bool,
    /// `IsPhysicsEmitter` (6239, 61 emitters): the particles fall under gravity and bounce on the ground, with the
    /// bounciness of field 6282 (0 when the node gives none).
    pub physics: bool,
    pub bounciness: f32,
    /// `IsPhysicsObjectSpawnEmitter` (6243, 185 emitters, `Big_Stone` of `fxa_ice_ex_imp_c`): the emitter throws solid
    /// pieces (shards, rocks). This does not make the emitter's own billboards physics particles.
    pub physics_spawn: bool,
    /// `NodeEmitMeshParticleModelName` (6284, 20 emitters): the model each particle is, drawn in place of a quad
    /// (`fx_m_sphere`). Empty for a quad emitter.
    pub mesh_model: String,
}

/// The distance in metres beyond which an emitter of distance class `lod` (field 6323) fades out:
/// the engine's table at 0xbf22cc read by `FUN_00467380` (2000, 80, 30; any other class takes the
/// last). The fade runs at one unit a second (`FUN_0053f070`).
pub fn lod_distance(lod: u32) -> f32 {
    const TABLE: [f32; 3] = [2000.0, 80.0, 30.0];
    TABLE[(lod as usize).min(TABLE.len() - 1)]
}

/// The remote material of a model (root fields 6327 to 6332): a decal the engine blends into the
/// target creature's own materials while the effect plays (`mml_tRMPDecal` of `character.mat`,
/// `ch1.psh`). See `NOTES.md`, "Pass 240".
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteMaterial {
    /// The decal texture (field 6327), such as `ice_shard_body`.
    pub decal: String,
    /// The fresnel falloff (field 6328).
    pub falloff: f32,
    /// Field 6329: the decal is strongest where the surface faces the camera (1) or at its edges (0).
    pub invert: bool,
    /// The opacity the effect starts with (field 6331); the phases' `gob_remotematerialalpha`
    /// controller then drives it.
    pub alpha: f32,
    /// The decal's tint (field 6332, rgba).
    pub tint: [f32; 4],
}

/// The weapon trail of a `wtrl` node. The install's 53 melee weapons and 2 arrows carry one; no geometry is stored.
/// The segment length is 0.14 to 0.33 on an axe and 0.8 to 0.95 on a sword, so it reads as the ribbon's extent along
/// the weapon (the cutting edge it drags); the duration is 0.5 on every weapon (how long a sample of the swing stays).
#[derive(Debug, Clone, PartialEq)]
pub struct WeaponTrail {
    /// The material (`weapontrail_streaks`): `Weapontrail.mat`, pass 0 the streak texture blended on the vertex
    /// colour, pass 1 a distortion.
    pub material: String,
    pub segment_length: f32,
    pub duration: f32,
}

/// A node of the model hierarchy.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelNode {
    pub name: String,
    pub kind: NodeKind,
    /// Local translation.
    pub position: [f32; 3],
    /// Local rotation as a quaternion (x, y, z, w).
    pub rotation: [f32; 4],
    /// Skin bone index (MMH field 6254), or `None` if the node is not a bone. Vertex bone
    /// indices select rows of the skin palette; see `anim_dragonage::skin_palette`.
    pub bone: Option<u32>,
    /// The body part (a `crusts.gda` row) of a crust hook node (MMH field 6235), `None` for any other node. A crust's
    /// hook is bound to the hook of the creature (or of the weapon it comes from) with the same body part.
    pub crust_part: Option<u32>,
    /// Index into [`ModelData::meshes`], if this node has a mesh.
    pub mesh: Option<usize>,
    /// The point light of the node, if it has one (fields 6007 to 6009).
    pub light: Option<PointLight>,
    /// The particle emitter of the node, if it has one (fields 6011 to 6046).
    pub emitter: Option<Emitter>,
    /// The light probe of the node, if it is one (a `NewLightProbe` node of an area's `_ll` model).
    pub probe: Option<LightProbe>,
    /// The weapon trail of the node, if it is a `wtrl` node.
    pub trail: Option<WeaponTrail>,
    /// The sound material of the node (field 6330), the surface a walk on its meshes makes: the
    /// `ID` of `sound_movement_footsteps`. 0 when the node has none, which takes the parent's
    /// (only root nodes carry one in the install; the value applies to their whole subtree).
    pub sound_material: u32,
    pub children: Vec<ModelNode>,
}

/// A parsed MMH model, with the meshes of its MSH.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelData {
    pub name: String,
    /// Name of the MSH file as stored in the MMH. It may include an extension.
    pub msh_name: String,
    /// Root nodes of the hierarchy.
    pub roots: Vec<ModelNode>,
    /// All meshes, in the order they appear in the hierarchy.
    pub meshes: Vec<MeshData>,
    /// The remote material of the model (an effect's body decal), if it names one.
    pub remote_material: Option<RemoteMaterial>,
}

/// A material object (MAO), in either GFF4 or XML form.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MaterialData {
    /// The material (shader) type, such as `Face.mat`.
    pub material: String,
    pub default_semantic: String,
    pub floats: BTreeMap<String, f32>,
    pub vectors: BTreeMap<String, [f32; 4]>,
    /// Vector arrays, such as the water constants `mat_vPSHWaterParams` (XML `Vector4fArray`).
    pub vector_arrays: BTreeMap<String, Vec<[f32; 4]>>,
    /// Texture slots, such as `mml_tDiffuse`, mapped to resource names.
    pub textures: BTreeMap<String, String>,
}

/// One model placed in a room.
#[derive(Debug, Clone, PartialEq)]
pub struct RoomModel {
    /// The model resource name (MMH, without extension).
    pub resref: String,
    pub scale: f32,
    /// Position relative to the room.
    pub position: [f32; 3],
    /// Rotation relative to the room, as a quaternion (x, y, z, w).
    pub orientation: [f32; 4],
    pub lightmaps: Lightmaps,
}

/// A parsed RML room layout: the room's transform and the models in it.
#[derive(Debug, Clone, PartialEq)]
pub struct RoomModels {
    pub position: [f32; 3],
    /// Room rotation as a quaternion (x, y, z, w).
    pub orientation: [f32; 4],
    pub models: Vec<RoomModel>,
}

// '--- Helpers

fn check_version(actual: u32, allowed: &[u32], what: &str) -> Result<()> {
    if allowed.contains(&actual) {
        Ok(())
    } else {
        Err(Error::Unsupported(format!(
            "{what} version {}",
            tag_string(actual)
        )))
    }
}

/// A string field. aurora's GFF4 reader keeps the NUL terminator of counted strings, so it is
/// trimmed here.
fn gstr(s: &Struct<'_>, label: u32) -> Result<String> {
    Ok(s.get_string(label)?
        .unwrap_or_default()
        .trim_end_matches('\0')
        .to_owned())
}

fn uint(s: &Struct<'_>, label: u32) -> Result<u64> {
    Ok(s.get_uint(label)?.unwrap_or(0))
}

fn uint32(s: &Struct<'_>, label: u32) -> Result<u32> {
    let value = uint(s, label)?;
    u32::try_from(value).map_err(|_| Error::Format(format!("GFF4: field {label} out of range")))
}

/// The struct children of a node, from its generic children field.
fn child_structs<'a>(node: &Struct<'a>) -> Result<Vec<Struct<'a>>> {
    let Some(children) = node.get_generic(F_MMH_CHILDREN)? else {
        return Ok(Vec::new());
    };
    let mut structs = Vec::new();
    for field in children.fields()? {
        if field.kind == FieldType::Struct && !field.is_list {
            if let Some(child) = children.get_struct(field.label)? {
                structs.push(child);
            }
        }
    }
    Ok(structs)
}

fn node_kind(label: u32) -> Option<NodeKind> {
    match label {
        LABEL_NODE | LABEL_NPLT | LABEL_NEMT | LABEL_EMTG | LABEL_NEMG | LABEL_NLPR
        | LABEL_WTRL => Some(NodeKind::Node),
        LABEL_MSHH => Some(NodeKind::Mesh),
        LABEL_CRST => Some(NodeKind::Crest),
        _ => None,
    }
}

fn bounds_of(points: &[[f32; 3]]) -> Option<Bounds> {
    let first = *points.first()?;
    let mut bounds = Bounds {
        min: first,
        max: first,
    };
    for point in &points[1..] {
        for ((lo, hi), value) in bounds.min.iter_mut().zip(bounds.max.iter_mut()).zip(point) {
            *lo = (*lo).min(*value);
            *hi = (*hi).max(*value);
        }
    }
    Some(bounds)
}

fn head3(v: [f32; 4]) -> [f32; 3] {
    [v[0], v[1], v[2]]
}

fn head2(v: [f32; 4]) -> [f32; 2] {
    [v[0], v[1]]
}

fn vec3_or_zero(v: Option<[f32; 3]>) -> [f32; 3] {
    v.unwrap_or([0.0; 3])
}

fn quat_or_identity(v: Option<[f32; 4]>) -> [f32; 4] {
    v.unwrap_or(IDENTITY_QUATERNION)
}

// '--- Vertex decoding

/// Whether `format` can be read as `count` components. These are the cases the C++ supports.
fn supports(format: VertexFormat, count: usize) -> bool {
    use VertexFormat::*;
    match format {
        Float32x1 | Other(_) => false,
        Float32x2 | Sint16x2 | Sint16x2N | Uint16x2N | Float16x2 => count == 2,
        Color | Packed1010102 | Packed1010102N => count == 3 || count == 4,
        _ => (2..=4).contains(&count),
    }
}

/// Number of components a format stores per element, for the per-component formats.
fn stored_components(format: VertexFormat) -> usize {
    use VertexFormat::*;
    match format {
        Float32x2 | Sint16x2 | Sint16x2N | Uint16x2N | Float16x2 => 2,
        Float32x3 => 3,
        Float32x4 | Color | Uint8x4 | Sint16x4 | Uint8x4N | Sint16x4N | Uint16x4N | Float16x4 => 4,
        _ => 0,
    }
}

fn bytes_at<const N: usize>(data: &[u8], at: usize) -> Result<[u8; N]> {
    data.get(at..at.saturating_add(N))
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| Error::Format("MSH: vertex data out of range".into()))
}

fn u8_at(data: &[u8], at: usize) -> Result<u8> {
    Ok(bytes_at::<1>(data, at)?[0])
}

fn u16_at(data: &[u8], at: usize, big_endian: bool) -> Result<u16> {
    let bytes = bytes_at::<2>(data, at)?;
    Ok(if big_endian {
        u16::from_be_bytes(bytes)
    } else {
        u16::from_le_bytes(bytes)
    })
}

fn u32_at(data: &[u8], at: usize, big_endian: bool) -> Result<u32> {
    let bytes = bytes_at::<4>(data, at)?;
    Ok(if big_endian {
        u32::from_be_bytes(bytes)
    } else {
        u32::from_le_bytes(bytes)
    })
}

fn f32_at(data: &[u8], at: usize, big_endian: bool) -> Result<f32> {
    Ok(f32::from_bits(u32_at(data, at, big_endian)?))
}

/// Convert an IEEE 754 half-precision float to `f32`.
fn half_to_f32(half: u16) -> f32 {
    let sign = if half & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((half >> 10) & 0x1F);
    let mantissa = f32::from(half & 0x3FF);
    sign * match exponent {
        0 => mantissa * 2f32.powi(-24),
        0x1F if mantissa == 0.0 => f32::INFINITY,
        0x1F => f32::NAN,
        _ => (1.0 + mantissa / 1024.0) * 2f32.powi(exponent - 15),
    }
}

/// Decode one element of `format` at byte `at`, as `count` components.
/// Missing components are zero, except the w of a `Float32x3` read as four components, which is 1.
fn decode_element(
    format: VertexFormat,
    count: usize,
    data: &[u8],
    at: usize,
    big_endian: bool,
) -> Result<[f32; 4]> {
    if !supports(format, count) {
        return Err(Error::Unsupported(format!(
            "MSH: vertex format {format:?} with {count} components"
        )));
    }

    let mut out = [0.0f32; 4];
    match format {
        VertexFormat::Packed1010102 | VertexFormat::Packed1010102N => {
            let word = u32_at(data, at, big_endian)?;
            let normalized = format == VertexFormat::Packed1010102N;
            let scale = if normalized { 511.0 } else { 1.0 };
            out[0] = ((word >> 22) & 0x3FFF) as f32 / scale;
            out[1] = ((word >> 12) & 0x3FFF) as f32 / scale;
            out[2] = ((word >> 2) & 0x3FFF) as f32 / scale;
            if count == 4 {
                let w_scale = if normalized { 4.0 } else { 1.0 };
                out[3] = (word & 0x2) as f32 / w_scale;
            }
        }
        _ => {
            for (i, slot) in out
                .iter_mut()
                .enumerate()
                .take(count.min(stored_components(format)))
            {
                *slot = match format {
                    VertexFormat::Float32x2 | VertexFormat::Float32x3 | VertexFormat::Float32x4 => {
                        f32_at(data, at + 4 * i, big_endian)?
                    }
                    VertexFormat::Color => f32::from(u8_at(data, at + i)?) / 255.0,
                    VertexFormat::Uint8x4 => f32::from(u8_at(data, at + i)?),
                    VertexFormat::Sint16x2 | VertexFormat::Sint16x4 => {
                        f32::from(u16_at(data, at + 2 * i, big_endian)? as i16)
                    }
                    VertexFormat::Uint8x4N => f32::from(u8_at(data, at + i)?) / 255.0,
                    VertexFormat::Sint16x2N | VertexFormat::Sint16x4N => {
                        f32::from(u16_at(data, at + 2 * i, big_endian)? as i16) / 32767.0
                    }
                    VertexFormat::Uint16x2N | VertexFormat::Uint16x4N => {
                        f32::from(u16_at(data, at + 2 * i, big_endian)?) / 65535.0
                    }
                    VertexFormat::Float16x2 | VertexFormat::Float16x4 => {
                        half_to_f32(u16_at(data, at + 2 * i, big_endian)?)
                    }
                    _ => unreachable!("supports() rejects formats without components"),
                };
            }
            if format == VertexFormat::Float32x3 && count == 4 {
                out[3] = 1.0;
            }
        }
    }
    Ok(out)
}

/// Decode the vertices of a chunk from the vertex data.
///
/// `lightmap` remaps the second texture coordinate set into the atlas as `uv * scale + offset`.
/// Texture coordinate sets beyond the second are decoded but discarded.
pub fn decode_vertices(
    elements: &[VertexElement],
    data: &[u8],
    big_endian: bool,
    layout: VertexLayout,
    lightmap: Option<&Lightmap>,
) -> Result<Vertices> {
    let mut vertices = Vertices::default();

    for index in 0..layout.count {
        let base = index
            .checked_mul(layout.stride)
            .and_then(|offset| offset.checked_add(layout.offset))
            .ok_or_else(|| Error::Format("MSH: vertex offset overflow".into()))?;

        let mut texcoord = 0;
        for element in elements {
            let at = usize::try_from(base as i64 + i64::from(element.offset))
                .map_err(|_| Error::Format("MSH: vertex element before start of data".into()))?;
            let format = element.format;

            match element.usage {
                VertexUsage::Position => {
                    vertices
                        .positions
                        .push(head3(decode_element(format, 3, data, at, big_endian)?));
                }
                VertexUsage::Normal => {
                    vertices
                        .normals
                        .push(head3(decode_element(format, 3, data, at, big_endian)?));
                }
                VertexUsage::Tangent => {
                    vertices
                        .tangents
                        .push(decode_element(format, 4, data, at, big_endian)?);
                }
                VertexUsage::Binormal => {
                    vertices
                        .binormals
                        .push(decode_element(format, 4, data, at, big_endian)?);
                }
                VertexUsage::BlendWeight => {
                    vertices
                        .bone_weights
                        .push(decode_element(format, 4, data, at, big_endian)?);
                }
                VertexUsage::BlendIndices => {
                    vertices
                        .bone_indices
                        .push(decode_element(format, 4, data, at, big_endian)?);
                }
                VertexUsage::Color => {
                    vertices.color_format = Some(format);
                    vertices
                        .colors
                        .push(decode_element(format, 4, data, at, big_endian)?);
                }
                VertexUsage::TexCoord => {
                    let mut uv = head2(decode_element(format, 2, data, at, big_endian)?);
                    if texcoord == 1 {
                        if let Some(lm) = lightmap {
                            uv = [
                                uv[0] * lm.scale[0] + lm.offset[0],
                                uv[1] * lm.scale[1] + lm.offset[1],
                            ];
                        }
                    }
                    match texcoord {
                        0 => vertices.uv0.push(uv),
                        1 => vertices.uv1.push(uv),
                        _ => {}
                    }
                    texcoord += 1;
                }
                _ => {}
            }
        }
    }

    // A mesh with one texture coordinate set (the terrain: `terrain1.vsh` passes only the mask
    // coordinates, and `terrain1.psh` reads the lightmap at `uv0 * scale + offset`) is lit at the
    // remapped first set.
    if let Some(lm) = lightmap {
        if vertices.uv1.is_empty() && !vertices.uv0.is_empty() {
            vertices.uv1 = vertices
                .uv0
                .iter()
                .map(|uv| {
                    [
                        uv[0] * lm.scale[0] + lm.offset[0],
                        uv[1] * lm.scale[1] + lm.offset[1],
                    ]
                })
                .collect();
        }
    }

    Ok(vertices)
}

// '--- MSH

fn read_elements(chunk: &Struct<'_>) -> Result<Vec<VertexElement>> {
    let mut elements = Vec::new();

    for decl in chunk
        .get_struct_list(F_MESH_CHUNK_VERTEX_DECLARATOR)?
        .unwrap_or_default()
        .into_iter()
        .flatten()
    {
        if decl.label() != LABEL_DECL {
            continue;
        }

        let stream = decl.get_sint(F_MESH_DECL_STREAM)?.unwrap_or(0);
        if stream == -1 {
            continue;
        }
        if stream != 0 {
            return Err(Error::Unsupported(format!(
                "MSH: chunk stream index {stream}"
            )));
        }

        // The C++ checks the stream index again where it means the usage index. Not replicated.
        let method = uint(&decl, F_MESH_DECL_METHOD)?;
        if method != 0 {
            return Err(Error::Unsupported(format!("MSH: chunk method {method}")));
        }

        let usage = decl
            .get_uint(F_MESH_DECL_USAGE)?
            .map_or(USAGE_UNUSED, |code| code as u32);
        if usage == USAGE_UNUSED {
            continue;
        }

        let offset = decl.get_sint(F_MESH_DECL_OFFSET)?.unwrap_or(0);
        let offset = i32::try_from(offset)
            .map_err(|_| Error::Format(format!("MSH: declaration offset {offset} out of range")))?;
        let format = decl
            .get_uint(F_MESH_DECL_DATATYPE)?
            .map_or(0, |code| code as u32);

        elements.push(VertexElement {
            usage: VertexUsage::from_code(usage),
            format: VertexFormat::from_code(format),
            offset,
        });
    }

    Ok(elements)
}

impl MeshChunk {
    fn parse(chunk: &Struct<'_>) -> Result<MeshChunk> {
        let checks = [
            (F_MESH_CHUNK_PRIMITIVE_TYPE, "unsupported primitive type"),
            (F_MESH_CHUNK_INDEX_FORMAT, "invalid index format"),
            (
                F_MESH_CHUNK_BASE_VERTEX_INDEX,
                "unsupported base vertex index",
            ),
            (F_MESH_CHUNK_MIN_INDEX, "unsupported min index"),
        ];
        for (label, message) in checks {
            let value = uint(chunk, label)?;
            if value != 0 {
                return Err(Error::Unsupported(format!("MSH: {message} {value}")));
            }
        }

        Ok(MeshChunk {
            name: gstr(chunk, F_NAME)?,
            elements: read_elements(chunk)?,
            vertex_count: uint32(chunk, F_MESH_CHUNK_VERTEX_COUNT)?,
            vertex_size: uint32(chunk, F_MESH_CHUNK_VERTEX_SIZE)?,
            vertex_offset: uint32(chunk, F_MESH_CHUNK_VERTEX_OFFSET)?,
            index_count: uint32(chunk, F_MESH_CHUNK_INDEX_COUNT)?,
            start_index: uint32(chunk, F_MESH_CHUNK_START_INDEX)?,
        })
    }
}

impl MshFile {
    /// Parse an MSH file.
    pub fn parse(data: &[u8]) -> Result<MshFile> {
        let gff = Gff4::parse_with_type(data, MSH_TYPE)?;
        check_version(gff.type_version(), &MSH_VERSIONS, "MSH")?;

        let top = gff.top_level();
        let mut chunks = Vec::new();
        for chunk in top
            .get_struct_list(F_MESH_CHUNKS)?
            .unwrap_or_default()
            .into_iter()
            .flatten()
        {
            if chunk.label() == LABEL_CHNK {
                chunks.push(MeshChunk::parse(&chunk)?);
            }
        }

        Ok(MshFile {
            name: gstr(&top, F_NAME)?,
            chunks,
            big_endian: gff.is_big_endian(),
            index_data: top
                .get_data(F_MESH_INDEX_DATA)?
                .unwrap_or_default()
                .to_vec(),
            vertex_data: top
                .get_data(F_MESH_VERTEX_DATA)?
                .unwrap_or_default()
                .to_vec(),
        })
    }

    /// Find a chunk by name, ignoring ASCII case.
    pub fn chunk(&self, name: &str) -> Option<&MeshChunk> {
        self.chunks
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }

    fn read_indices(&self, chunk: &MeshChunk) -> Result<Vec<u16>> {
        if self.index_data.is_empty() {
            return format_err("Mesh has mesh declaration but no index data");
        }
        let begin = chunk.start_index as usize * 2;
        let end = begin + chunk.index_count as usize * 2;
        let bytes = self
            .index_data
            .get(begin..end)
            .ok_or_else(|| Error::Format("MSH: index data out of range".into()))?;
        (0..bytes.len() / 2)
            .map(|i| u16_at(bytes, i * 2, self.big_endian))
            .collect()
    }

    fn read_vertices(&self, chunk: &MeshChunk, lightmap: Option<&Lightmap>) -> Result<Vertices> {
        if self.vertex_data.is_empty() {
            return format_err("Mesh has mesh declaration but no vertex data");
        }
        let layout = VertexLayout {
            offset: chunk.vertex_offset as usize,
            stride: chunk.vertex_size as usize,
            count: chunk.vertex_count as usize,
        };
        decode_vertices(
            &chunk.elements,
            &self.vertex_data,
            self.big_endian,
            layout,
            lightmap,
        )
    }
}

// '--- MMH

struct ModelBuilder<'a> {
    msh: Option<&'a MshFile>,
    lightmaps: &'a Lightmaps,
    meshes: Vec<MeshData>,
}

impl ModelBuilder<'_> {
    fn read_node(&mut self, gff: &Struct<'_>, kind: NodeKind, depth: usize) -> Result<ModelNode> {
        if depth > MAX_NODE_DEPTH {
            return format_err("MMH: node hierarchy too deep");
        }

        let (position, rotation) = read_transform(gff)?;
        let bone = read_bone(gff)?;
        let mesh = if kind == NodeKind::Mesh {
            self.read_mesh(gff)?
        } else {
            None
        };
        let light = read_light(gff)?;
        let emitter = read_emitter(gff)?;
        let probe = read_probe(gff)?;
        let trail = if gff.label() == LABEL_WTRL {
            Some(WeaponTrail {
                material: gstr(gff, F_MMH_MATERIAL_OBJECT)?,
                segment_length: gff.get_f32(F_MMH_TRAIL_SEGMENT_LENGTH)?.unwrap_or(0.0),
                duration: gff.get_f32(F_MMH_TRAIL_DURATION)?.unwrap_or(0.0),
            })
        } else {
            None
        };
        let sound_material = uint32(gff, F_MMH_SOUND_MATERIAL)?;

        let mut children = Vec::new();
        for child in child_structs(gff)? {
            if let Some(child_kind) = node_kind(child.label()) {
                children.push(self.read_node(&child, child_kind, depth + 1)?);
            }
        }

        Ok(ModelNode {
            name: gstr(gff, F_MMH_NAME)?,
            kind,
            position,
            rotation,
            bone,
            crust_part: if kind == NodeKind::Crest {
                gff.get_sint(F_MMH_CRUST_PART)?.map(|part| part as u32)
            } else {
                None
            },
            mesh,
            light,
            emitter,
            probe,
            trail,
            sound_material,
            children,
        })
    }

    /// Read the mesh of a mesh node. `None` if there is no MSH, no such chunk, or no declaration.
    fn read_mesh(&mut self, gff: &Struct<'_>) -> Result<Option<usize>> {
        let Some(msh) = self.msh else {
            return Ok(None);
        };

        let group_name = gstr(gff, F_MMH_MESH_GROUP_NAME)?;
        let material_name = gstr(gff, F_MMH_MATERIAL_OBJECT)?;
        if group_name.is_empty() || material_name.is_empty() {
            return Ok(None);
        }

        let Some(chunk) = msh.chunk(&group_name) else {
            return Ok(None);
        };
        if chunk.elements.is_empty() {
            return Ok(None);
        }

        let id = gstr(gff, F_MMH_ID)?;
        let lightmap = self.lightmaps.get(&id);
        let vertices = msh.read_vertices(chunk, lightmap)?;
        let indices = msh.read_indices(chunk)?;

        let bounds = bounds_of(&vertices.positions);
        let bones = read_bone_table(gff)?;
        let shadow = read_shadow(gff)?;
        self.meshes.push(MeshData {
            id,
            group_name,
            material_name,
            shadow,
            vertices,
            indices,
            bones,
            bounds,
        });
        Ok(Some(self.meshes.len() - 1))
    }
}

/// The light probe of an `nlpr` node: the cube name of its `nrfl` child and the irradiance of its
/// `nirr` child. None for any other node, or a probe without both.
fn read_probe(gff: &Struct<'_>) -> Result<Option<LightProbe>> {
    if gff.label() != LABEL_NLPR {
        return Ok(None);
    }
    let mut cube = String::new();
    let mut irradiance = String::new();
    let mut sh = None;
    for child in child_structs(gff)? {
        match child.label() {
            LABEL_NRFL => cube = gstr(&child, F_MMH_PROBE_CUBE)?,
            LABEL_NIRR => {
                irradiance = gstr(&child, F_MMH_PROBE_IRRADIANCE_FILE)?;
                let mut matrices = [[0.0f32; 16]; 3];
                let mut complete = true;
                for (matrix, label) in matrices.iter_mut().zip(F_MMH_PROBE_SH) {
                    match child.get_vector_matrix(label)? {
                        Some(values) if values.len() == 16 => matrix.copy_from_slice(&values),
                        _ => complete = false,
                    }
                }
                sh = complete.then_some(matrices);
            }
            _ => {}
        }
    }
    Ok(match sh {
        Some(sh) if !cube.is_empty() => Some(LightProbe {
            cube,
            irradiance,
            sh,
        }),
        _ => None,
    })
}

/// The point light of a node, if it has a colour field (6007).
fn read_light(gff: &Struct<'_>) -> Result<Option<PointLight>> {
    let Some(color) = gff.get_vector4(F_MMH_POINT_LIGHT_COLOR)? else {
        return Ok(None);
    };
    Ok(Some(PointLight {
        color: head3(color),
        radius: gff.get_f32(F_MMH_POINT_LIGHT_RADIUS)?.unwrap_or(0.0),
        is_static: gff.get_sint(F_MMH_POINT_LIGHT_STATIC)?.unwrap_or(0) != 0,
        affect_domain: gff.get_sint(F_MMH_LIGHT_AFFECT_DOMAIN)?.unwrap_or(-1) as i32,
        color_alpha: color[3],
        intensity_variation: gff.get_f32(F_MMH_LIGHT_INTENSITY_VARIATION)?.unwrap_or(0.0),
        intensity_period: gff.get_f32(F_MMH_LIGHT_INTENSITY_PERIOD)?.unwrap_or(0.0),
        intensity_period_delta: gff
            .get_f32(F_MMH_LIGHT_INTENSITY_PERIOD_DELTA)?
            .unwrap_or(0.0),
        owner_colour: gff.get_sint(F_MMH_LIGHT_OWNER_COLOR)?.unwrap_or(0) != 0,
        group_id: gff.get_sint(F_MMH_LIGHT_GROUP_ID)?.unwrap_or(-1),
        restricted: gff.get_sint(F_MMH_LIGHT_RESTRICTED)?.unwrap_or(0) != 0,
        priority: gff.get_sint(F_MMH_LIGHT_PRIORITY)?.unwrap_or(0) as u8,
    }))
}

/// The particle emitter of a node, if it has a birth rate (6011).
fn read_emitter(gff: &Struct<'_>) -> Result<Option<Emitter>> {
    let Some(birth_rate) = gff.get_f32(F_MMH_EMIT_BIRTH_RATE)? else {
        return Ok(None);
    };
    let float = |label: u32| -> Result<f32> { Ok(gff.get_f32(label)?.unwrap_or(0.0)) };
    // The age map is a child struct that holds its count (6039), and whose children are the keys.
    let mut age_map = Vec::new();
    for map in child_structs(gff)? {
        if map.get_sint(F_MMH_AGE_MAP_COUNT)?.is_none() {
            continue;
        }
        for key in child_structs(&map)? {
            let Some(percent) = key.get_f32(F_MMH_AGE_MAP_PERCENT)? else {
                continue;
            };
            age_map.push(AgeKey {
                percent,
                scale: [
                    key.get_f32(F_MMH_AGE_MAP_SCALE_X)?.unwrap_or(0.0),
                    key.get_f32(F_MMH_AGE_MAP_SCALE_Y)?.unwrap_or(0.0),
                ],
                color: key
                    .get_vector4(F_MMH_AGE_MAP_COLOR)?
                    .unwrap_or([1.0, 1.0, 1.0, 1.0]),
            });
        }
    }
    age_map.sort_by(|a, b| a.percent.total_cmp(&b.percent));
    // The splat's size sits in a child struct of the node (the third, `NodeEmitSplatParams*`)
    let (mut splat, mut splat_colour) = ([0.0; 2], [1.0; 4]);
    for child in child_structs(gff)? {
        if let Some(width) = child.get_f32(F_MMH_EMIT_SPLAT_WIDTH)? {
            splat = [
                width,
                child.get_f32(F_MMH_EMIT_SPLAT_HEIGHT)?.unwrap_or(width),
            ];
            for map in child_structs(&child)? {
                for key in child_structs(&map)? {
                    if let Some(colour) = key.get_vector4(F_MMH_AGE_MAP_COLOR)? {
                        splat_colour = colour;
                    }
                }
            }
        }
    }
    Ok(Some(Emitter {
        material: gstr(gff, F_MMH_MATERIAL_OBJECT)?,
        material_library: gstr(gff, F_MMH_MATERIAL_LIBRARY)?,
        birth_rate,
        birth_rate_range: float(F_MMH_EMIT_BIRTH_RATE_RANGE)?,
        life: float(F_MMH_EMIT_LIFE)?,
        life_range: float(F_MMH_EMIT_LIFE_RANGE)?,
        scale_range: float(F_MMH_EMIT_SCALE_RANGE)?,
        initial_speed: float(F_MMH_EMIT_INITIAL_SPEED)?,
        initial_speed_range: float(F_MMH_EMIT_INITIAL_SPEED_RANGE)?,
        acceleration: float(F_MMH_EMIT_ACCELERATION)?,
        rotation_speed: float(F_MMH_EMIT_ROTATION_SPEED)?,
        rotation_speed_range: float(F_MMH_EMIT_ROTATION_SPEED_RANGE)?,
        rotational_acceleration: float(F_MMH_EMIT_ROTATIONAL_ACCELERATION)?,
        spawn_spread: [
            float(F_MMH_EMIT_SPAWN_SPREAD_X)?,
            float(F_MMH_EMIT_SPAWN_SPREAD_Y)?,
        ],
        movement_spread: [
            float(F_MMH_EMIT_MOVEMENT_SPREAD_X)?,
            float(F_MMH_EMIT_MOVEMENT_SPREAD_Y)?,
        ],
        movement_rate: float(F_MMH_EMIT_MOVEMENT_RATE)?,
        gravity_multiplier: float(F_MMH_EMIT_GRAVITY_MULTIPLIER)?,
        target_attraction: 0.0,
        target_radius: 0.0,
        world_acceleration: gff
            .get_vector3(F_MMH_EMIT_WORLD_ACCELERATION)?
            .unwrap_or([0.0; 3]),
        object_space_acceleration: gff
            .get_bool(F_MMH_EMIT_OBJECT_SPACE_ACCELERATION)?
            .unwrap_or(false),
        initial_rotation: float(F_MMH_EMIT_INITIAL_ROTATION)?,
        initial_rotation_range: float(F_MMH_EMIT_INITIAL_ROTATION_RANGE)?,
        color_multiplier: gff
            .get_vector4(F_MMH_EMIT_COLOR_MULTIPLIER)?
            .unwrap_or([1.0; 4]),
        scale_multiplier: [
            gff.get_f32(F_MMH_EMIT_SCALE_X_MULTIPLIER)?.unwrap_or(1.0),
            gff.get_f32(F_MMH_EMIT_SCALE_Y_MULTIPLIER)?.unwrap_or(1.0),
        ],
        orientation: gff.get_sint(F_MMH_EMIT_ORIENTATION)?.unwrap_or(0) as i32,
        inheritance: gff.get_sint(F_MMH_EMIT_INHERITANCE)?.unwrap_or(0) as i32,
        age_map,
        flipbook_rows: gff.get_sint(F_MMH_FLIPBOOK_ROWS)?.unwrap_or(1).max(1) as u32,
        flipbook_columns: gff.get_sint(F_MMH_FLIPBOOK_COLUMNS)?.unwrap_or(1).max(1) as u32,
        flipbook_fps: float(F_MMH_FLIPBOOK_FPS)?,
        flipbook_random_start: gff.get_bool(F_MMH_FLIPBOOK_RANDOM_START)?.unwrap_or(false),
        flipbook_type: gff.get_sint(F_MMH_FLIPBOOK_TYPE)?.unwrap_or(0) as i32,
        lod: gff.get_sint(F_MMH_EMIT_LOD)?.unwrap_or(0).max(0) as u32,
        burst: gff.get_sint(F_MMH_EMIT_MODE)?.unwrap_or(0) == 1,
        splat,
        splat_colour,
        link_particles: gff.get_bool(F_MMH_EMIT_LINK)?.unwrap_or(false),
        linked_uv_distribution: gff
            .get_sint(F_MMH_EMIT_UV_DISTRIBUTION_SIZE)?
            .unwrap_or(1)
            .max(0) as u32,
        follow_path: gff.get_bool(F_MMH_EMIT_FOLLOW_PATH)?.unwrap_or(false),
        physics: gff.get_bool(F_MMH_EMIT_IS_PHYSICS)?.unwrap_or(false),
        bounciness: float(F_MMH_EMIT_BOUNCINESS)?,
        physics_spawn: gff.get_bool(F_MMH_EMIT_PHYSICS_SPAWN)?.unwrap_or(false),
        mesh_model: gstr(gff, F_MMH_EMIT_MESH_MODEL)?,
    }))
}

/// The skin bone index of a node. -1 (or any negative value) means no bone.
fn read_bone(gff: &Struct<'_>) -> Result<Option<u32>> {
    Ok(gff
        .get_sint(F_MMH_BONE)?
        .and_then(|v| u32::try_from(v).ok()))
}

/// The bone table of a mesh node: skin bone index per local bone index. An entry that is not a
/// valid index is `u32::MAX`, which no palette has room for.
fn read_bone_table(gff: &Struct<'_>) -> Result<Vec<u32>> {
    let table = gff.get_sint_list(F_MMH_BONE_TABLE)?.unwrap_or_default();
    Ok(table
        .into_iter()
        .map(|v| u32::try_from(v).unwrap_or(u32::MAX))
        .collect())
}

/// The shadow flags of a mesh node. A flag that is absent reads as 0 (the census finds all four on every mesh).
fn read_shadow(gff: &Struct<'_>) -> Result<ShadowFlags> {
    Ok(ShadowFlags {
        cast_runtime: uint(gff, F_MMH_CAST_RUNTIME_SHADOW)? != 0,
        cast_baked: uint(gff, F_MMH_CAST_BAKED_SHADOW)? != 0,
        receive_runtime: uint(gff, F_MMH_RECEIVE_RUNTIME_SHADOW)? != 0,
        receive_baked: uint(gff, F_MMH_RECEIVE_BAKED_SHADOW)? != 0,
    })
}

fn read_transform(gff: &Struct<'_>) -> Result<([f32; 3], [f32; 4])> {
    let mut position = [0.0; 3];
    let mut rotation = IDENTITY_QUATERNION;

    for child in child_structs(gff)? {
        match child.label() {
            LABEL_TRSL => {
                let t = quat_or_identity(child.get_vector4(F_MMH_TRANSLATION)?);
                position = head3(t);
            }
            LABEL_ROTA => rotation = quat_or_identity(child.get_vector4(F_MMH_ROTATION)?),
            _ => {}
        }
    }

    Ok((position, rotation))
}

/// A validated model hierarchy, shared by mesh and skeleton readers.
pub struct Mmh(Gff4);

impl Mmh {
    pub fn parse(data: impl Into<Vec<u8>>) -> Result<Self> {
        let gff = Gff4::parse_with_type(data, MMH_TYPE)?;
        check_version(gff.type_version(), &[MMH_VERSION], "MMH")?;
        Ok(Self(gff))
    }

    pub(crate) fn top_level(&self) -> Struct<'_> {
        self.0.top_level()
    }

    pub fn msh_name(&self) -> Result<String> {
        gstr(&self.top_level(), F_MMH_MSH_NAME)
    }
}

impl ModelData {
    /// Parse a model from its MMH data and, if available, its MSH data.
    ///
    /// Without an MSH the hierarchy is still returned, but without meshes.
    pub fn parse(mmh: &[u8], msh: Option<&[u8]>) -> Result<ModelData> {
        Self::parse_with_lightmaps(mmh, msh, &Lightmaps::new())
    }

    /// Parse a model, remapping the lightmap UVs of the meshes that have an entry in `lightmaps`.
    pub fn parse_with_lightmaps(
        mmh: &[u8],
        msh: Option<&[u8]>,
        lightmaps: &Lightmaps,
    ) -> Result<ModelData> {
        Self::from_mmh(&Mmh::parse(mmh)?, msh, lightmaps)
    }

    /// Parse the meshes and drawable hierarchy using an already decoded MMH.
    pub fn from_mmh(mmh: &Mmh, msh: Option<&[u8]>, lightmaps: &Lightmaps) -> Result<Self> {
        let msh = msh.map(MshFile::parse).transpose()?;
        let top = mmh.top_level();

        let mut builder = ModelBuilder {
            msh: msh.as_ref(),
            lightmaps,
            meshes: Vec::new(),
        };

        let mut roots = Vec::new();
        for child in child_structs(&top)? {
            if node_kind(child.label()) == Some(NodeKind::Node) {
                roots.push(builder.read_node(&child, NodeKind::Node, 0)?);
            }
        }

        Ok(ModelData {
            name: gstr(&top, F_MMH_NAME)?,
            msh_name: gstr(&top, F_MMH_MSH_NAME)?,
            roots,
            meshes: builder.meshes,
            remote_material: read_remote_material(&top)?,
        })
    }
}

/// The remote material of a model's root, when field 6327 names a decal texture.
fn read_remote_material(top: &Struct<'_>) -> Result<Option<RemoteMaterial>> {
    let decal = top.get_string(F_MMH_REMOTE_DECAL_NAME)?.unwrap_or_default();
    let decal = decal.trim_end_matches('\0').trim();
    if decal.is_empty() {
        return Ok(None);
    }
    Ok(Some(RemoteMaterial {
        decal: decal.to_string(),
        falloff: top.get_f32(F_MMH_REMOTE_FRESNEL_FALLOFF)?.unwrap_or(1.0),
        invert: top.get_bool(F_MMH_REMOTE_INVERT_FRESNEL)?.unwrap_or(false),
        alpha: top.get_f32(F_MMH_REMOTE_ALPHA)?.unwrap_or(0.0),
        tint: top.get_vector4(F_MMH_REMOTE_TINT)?.unwrap_or([1.0; 4]),
    }))
}

/// The name of the MSH file an MMH refers to, as stored (the extension is not removed).
pub fn msh_name(mmh: &[u8]) -> Result<String> {
    let gff = Gff4::parse_with_type(mmh, MMH_TYPE)?;
    let top = gff.top_level();
    gstr(&top, F_MMH_MSH_NAME)
}

// '--- MAO

impl MaterialData {
    /// Parse a material object. The format is detected from the first bytes: GFF4 or XML.
    pub fn parse(mao: &[u8]) -> Result<MaterialData> {
        // Some XML files start with a UTF-8 byte order mark, which the C++ rejects
        let xml = mao.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(mao);
        if mao.starts_with(b"GFF ") {
            parse_mao_gff(mao)
        } else if xml.starts_with(b"<?xm") {
            parse_mao_xml(xml)
        } else {
            format_err(format!(
                "invalid MAO type {:?}",
                String::from_utf8_lossy(&mao[..mao.len().min(4)])
            ))
        }
    }
}

impl MaterialData {
    /// The material `name` defined inline in a material library (`.mal`, XML: `<MaterialObject Name="..">` entries
    /// holding the same children a `.mao` does), or None if the library does not define it. 40 of the install's 85
    /// libraries define materials (`vfx_spell_exp.mal` holds `02_Explode`, which has no `.mao`); the rest only list
    /// names of `.mao` files.
    pub fn from_library(mal: &[u8], name: &str) -> Option<MaterialData> {
        let text = std::str::from_utf8(mal.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(mal)).ok()?;
        let lower = text.to_ascii_lowercase();
        let mut from = 0;
        while let Some(at) = lower[from..].find("<materialobject") {
            let start = from + at;
            let tag_end = start + lower[start..].find('>')?;
            let tag = &lower[start..=tag_end];
            from = tag_end;
            let wanted = format!("name=\"{}\"", name.to_ascii_lowercase());
            if !tag.contains(&wanted) {
                continue;
            }
            let end = if tag.ends_with("/>") {
                tag_end + 1
            } else {
                tag_end + lower[tag_end..].find("</materialobject>")? + "</materialobject>".len()
            };
            let xml = format!("<?xml version=\"1.0\"?>{}", &text[start..end]);
            return MaterialData::parse(xml.as_bytes()).ok();
        }
        None
    }
}

fn parse_mao_gff(data: &[u8]) -> Result<MaterialData> {
    let gff = Gff4::parse_with_type(data, MAO_TYPE)?;
    let top = gff.top_level();

    let mut mao = MaterialData {
        material: gstr(&top, F_MAO_MATERIAL)?,
        default_semantic: gstr(&top, F_MAO_DEFAULT_SEMANTIC)?,
        ..MaterialData::default()
    };

    for float in top
        .get_struct_list(F_MAO_FLOATS)?
        .unwrap_or_default()
        .into_iter()
        .flatten()
    {
        if float.label() != LABEL_FLOT {
            continue;
        }
        let name = gstr(&float, F_MAO_FLOAT_NAME)?;
        let value = float.get_f64(F_MAO_FLOAT_VALUE)?.unwrap_or(0.0) as f32;
        mao.floats.insert(name, value);
    }

    for vector in top
        .get_struct_list(F_MAO_VECTORS)?
        .unwrap_or_default()
        .into_iter()
        .flatten()
    {
        if vector.label() != LABEL_FLT4 {
            continue;
        }
        let name = gstr(&vector, F_MAO_VECTOR_NAME)?;
        let value = quat_or_identity(vector.get_vector4(F_MAO_VECTOR_VALUE)?);
        mao.vectors.insert(name, value);
    }

    for texture in top
        .get_struct_list(F_MAO_TEXTURES)?
        .unwrap_or_default()
        .into_iter()
        .flatten()
    {
        if texture.label() != LABEL_TEX {
            continue;
        }
        let name = gstr(&texture, F_MAO_TEXTURE_NAME)?;
        let resource = gstr(&texture, F_MAO_TEXTURE_RESOURCE)?;
        mao.textures.insert(name, resource);
    }

    Ok(mao)
}

fn xml_error(error: impl std::fmt::Display) -> Error {
    Error::Format(format!("MAO XML: {error}"))
}

/// The value of an attribute, or an empty string if it is absent. Names are compared without
/// case, like the C++ XML parser, which lowercases them.
fn xml_attr(element: &BytesStart<'_>, key: &[u8]) -> Result<String> {
    for attribute in element.attributes() {
        let attribute = attribute.map_err(xml_error)?;
        if attribute.key.as_ref().eq_ignore_ascii_case(key) {
            return Ok(attribute.unescape_value().map_err(xml_error)?.into_owned());
        }
    }
    Ok(String::new())
}

/// Parse up to `N` whitespace-separated floats, leaving the rest zero, like `sscanf("%f")`.
fn parse_floats<const N: usize>(text: &str) -> [f32; N] {
    let mut out = [0.0; N];
    for (slot, token) in out.iter_mut().zip(text.split_whitespace()) {
        match token.parse() {
            Ok(value) => *slot = value,
            Err(_) => break,
        }
    }
    out
}

fn xml_element(
    mao: &mut MaterialData,
    element: &BytesStart<'_>,
    depth: usize,
    root_found: &mut bool,
) -> Result<()> {
    // Element names are lowercased, as the C++ XML parser does
    let name = element.name();
    let name = name.as_ref().to_ascii_lowercase();
    let name = name.as_slice();

    match depth {
        0 => {
            if name != b"materialobject" {
                return format_err(format!(
                    "Invalid XML MAO root element (\"{}\")",
                    String::from_utf8_lossy(name)
                ));
            }
            *root_found = true;
        }
        1 => match name {
            b"material" => mao.material = xml_attr(element, b"name")?,
            b"defaultsemantic" => mao.default_semantic = xml_attr(element, b"name")?,
            b"float" => {
                let value = parse_floats::<1>(&xml_attr(element, b"value")?)[0];
                mao.floats.insert(xml_attr(element, b"name")?, value);
            }
            b"vector4f" => {
                let value = parse_floats::<4>(&xml_attr(element, b"value")?);
                mao.vectors.insert(xml_attr(element, b"name")?, value);
            }
            // A 4x4 matrix is kept as four vectors, its rows as the XML lists them, with the
            // arrays: the terrain's `mml_mUVScaleValues` is read from it.
            b"vector4farray" | b"matrix4x4f" => {
                let values: Vec<f32> = xml_attr(element, b"value")?
                    .split_whitespace()
                    .map_while(|token| token.parse().ok())
                    .collect();
                let vectors = values.as_chunks::<4>().0.to_vec();
                mao.vector_arrays
                    .insert(xml_attr(element, b"name")?, vectors);
            }
            b"texture" => {
                let resource = xml_attr(element, b"resname")?;
                mao.textures.insert(xml_attr(element, b"name")?, resource);
            }
            _ => {}
        },
        _ => {}
    }

    Ok(())
}

fn parse_mao_xml(data: &[u8]) -> Result<MaterialData> {
    let text = std::str::from_utf8(data).map_err(xml_error)?;
    let mut reader = Reader::from_str(text);

    let mut mao = MaterialData::default();
    let mut depth = 0usize;
    let mut root_found = false;

    loop {
        match reader.read_event().map_err(xml_error)? {
            Event::Start(element) => {
                xml_element(&mut mao, &element, depth, &mut root_found)?;
                depth += 1;
            }
            Event::Empty(element) => xml_element(&mut mao, &element, depth, &mut root_found)?,
            Event::End(_) => depth = depth.saturating_sub(1),
            Event::Eof => break,
            _ => {}
        }
    }

    if !root_found {
        return format_err("MAO XML: no root element");
    }
    Ok(mao)
}

// '--- RML

fn read_lightmap_atlas(model: &Struct<'_>) -> Result<Lightmaps> {
    let mut lightmaps = Lightmaps::new();

    for part in model
        .get_struct_list(F_RML_LIGHTMAP_ATLAS_LIST)?
        .unwrap_or_default()
        .into_iter()
        .flatten()
    {
        let key = gstr(&part, F_RML_LIGHTMAP_PART_ID)?;
        let offset_scale = part
            .get_vector4(F_RML_LIGHTMAP_OFFSET_SCALE)?
            .unwrap_or([0.0, 0.0, 1.0, 1.0]);
        let lightmap = Lightmap {
            texture: gstr(&part, F_RML_LIGHTMAP_ATLAS)?,
            offset: [offset_scale[0], offset_scale[1]],
            scale: [offset_scale[2], offset_scale[3]],
        };
        lightmaps.insert(key, lightmap);
    }

    Ok(lightmaps)
}

/// Layouts to load together for a room. The base layout adds scenery to the near
/// layout; the distant layout replaces them only when neither is available.
pub fn room_layouts(rm: &aurora::resman::ResMan, room: &str) -> Vec<String> {
    const RML: u16 = 25016;
    let mut layouts: Vec<_> = [room.to_owned(), format!("{room}_0")]
        .into_iter()
        .filter(|name| rm.has(name, RML))
        .collect();
    if layouts.is_empty() {
        let low = format!("{room}_1");
        if rm.has(&low, RML) {
            layouts.push(low);
        }
    }
    layouts
}

/// Resolve the environment and its named rooms once. A layout listed under a room belongs to
/// that room so visibility and collision bookkeeping associate it with the right room ID.
pub fn area_room_layouts<'a>(
    rm: &aurora::resman::ResMan,
    environment: &str,
    rooms: impl IntoIterator<Item = &'a str>,
) -> (Vec<String>, Vec<Vec<String>>) {
    let rooms: Vec<_> = rooms.into_iter().map(|room| room_layouts(rm, room)).collect();
    let mut environment = room_layouts(rm, environment);
    environment.retain(|layout| {
        !rooms.iter().flatten().any(|listed| listed.eq_ignore_ascii_case(layout))
    });
    (environment, rooms)
}

impl RoomModels {
    /// Parse a room layout (RML).
    pub fn parse(rml: &[u8]) -> Result<RoomModels> {
        let gff = Gff4::parse_with_type(rml, RML_TYPE)?;
        check_version(gff.type_version(), &[RML_VERSION], "RML")?;

        let top = gff.top_level();
        let mut models = Vec::new();

        for model in top
            .get_struct_list(F_RML_ROOM_MODEL_LIST)?
            .unwrap_or_default()
            .into_iter()
            .flatten()
        {
            if model.label() != LABEL_MDL {
                continue;
            }
            models.push(RoomModel {
                resref: gstr(&model, F_RML_MODEL_FILE)?,
                scale: model.get_f32(F_RML_MODEL_SCALE)?.unwrap_or(0.0),
                position: vec3_or_zero(model.get_vector3(F_POSITION)?),
                orientation: quat_or_identity(model.get_vector4(F_ORIENTATION)?),
                lightmaps: read_lightmap_atlas(&model)?,
            });
        }

        Ok(RoomModels {
            position: vec3_or_zero(top.get_vector3(F_POSITION)?),
            orientation: quat_or_identity(top.get_vector4(F_ORIENTATION)?),
            models,
        })
    }
}

// .--- Tests

#[cfg(test)]
mod tests {

    /// The `.mal` that defines `02_Explode` inline (`vfx_spell_exp.mal`): the entry is found by its name (any case) and
    /// reads as a material; a name the library only lists (an empty entry) or does not hold gives its own result.
    #[test]
    fn a_material_library_entry_reads_as_a_material() {
        let mal = br#"<?xml version="1.0"?><MaterialLibrary ID="x">
	<MaterialObject Name="exp">
		<Material Name="VFX_CS_Blend_TEMP.mat"></Material>
		<Texture Name="mml_tDiffuse" ResName="a.dds"></Texture>
	</MaterialObject>
	<MaterialObject Name="02_Explode">
		<Material Name="VFX_CS_Blend_TEMP.mat"></Material>
		<Texture Name="mml_tDiffuse" ResName="fx_Explosion02_Flip.dds"></Texture>
		<Vector4f Name="mml_vContactSheetParams" value="8 8 64 0"></Vector4f>
	</MaterialObject>
	<MaterialObject Name="Listed"/>
</MaterialLibrary>"#;
        let explode = MaterialData::from_library(mal, "02_explode").expect("the inline entry");
        assert_eq!(explode.textures["mml_tDiffuse"], "fx_Explosion02_Flip.dds");
        assert_eq!(
            explode.vectors["mml_vContactSheetParams"],
            [8.0, 8.0, 64.0, 0.0]
        );
        let exp = MaterialData::from_library(mal, "exp").expect("the first entry");
        assert_eq!(exp.textures["mml_tDiffuse"], "a.dds");
        assert!(MaterialData::from_library(mal, "Listed").is_some_and(|m| m.textures.is_empty()));
        assert!(MaterialData::from_library(mal, "missing").is_none());
    }
    use super::*;

    fn le_f32(values: &[f32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn half_precision_values() {
        assert_eq!(half_to_f32(0x3C00), 1.0);
        assert_eq!(half_to_f32(0xC000), -2.0);
        assert_eq!(half_to_f32(0x0400), 2f32.powi(-14));
        assert_eq!(half_to_f32(0x0001), 2f32.powi(-24));
        assert_eq!(half_to_f32(0x7C00), f32::INFINITY);
        assert_eq!(half_to_f32(0xFC00), f32::NEG_INFINITY);
        assert!(half_to_f32(0x7E00).is_nan());
        assert_eq!(half_to_f32(0x0000), 0.0);
    }

    #[test]
    fn normalized_and_float_formats() {
        let data = [255u8, 0, 128, 64];
        let d = decode_element(VertexFormat::Uint8x4N, 4, &data, 0, false).unwrap();
        assert_eq!(d, [1.0, 0.0, 128.0 / 255.0, 64.0 / 255.0]);

        let data = [255u8, 0, 128, 64];
        let d = decode_element(VertexFormat::Color, 3, &data, 0, false).unwrap();
        assert_eq!(&d[..3], &[1.0, 0.0, 128.0 / 255.0]);
        assert_eq!(d[3], 0.0, "components beyond the count are not read");

        // Signed normalized: -32767 maps to -1.0, and 32767 to 1.0
        let data = [0x01u8, 0x80, 0xFF, 0x7F];
        let d = decode_element(VertexFormat::Sint16x2N, 2, &data, 0, false).unwrap();
        assert_eq!(d, [-1.0, 1.0, 0.0, 0.0]);

        // Big-endian unnormalized signed 16-bit
        let data = [0xFF, 0xFE, 0x00, 0x01];
        let d = decode_element(VertexFormat::Sint16x2, 2, &data, 0, true).unwrap();
        assert_eq!(d[0], -2.0);

        // Float32x3 read as four components gets w = 1
        let data = le_f32(&[1.0, 2.0, 3.0]);
        let d = decode_element(VertexFormat::Float32x3, 4, &data, 0, false).unwrap();
        assert_eq!(d, [1.0, 2.0, 3.0, 1.0]);
        let d = decode_element(VertexFormat::Float32x3, 3, &data, 0, false).unwrap();
        assert_eq!(d, [1.0, 2.0, 3.0, 0.0]);

        let data = [0x00, 0x3C, 0x00, 0xC0];
        let d = decode_element(VertexFormat::Float16x2, 2, &data, 0, false).unwrap();
        assert_eq!(d, [1.0, -2.0, 0.0, 0.0]);
    }

    #[test]
    fn packed_1010102_formats() {
        // Bit extraction as in the C++: 14-bit masks at shifts 22, 12 and 2, so the
        // fields overlap (the second one picks up bits 22..25 of the first). Pinned here
        // to match the C++ exactly. See the module notes.
        let word = (1u32 << 22) | (2u32 << 12) | (3u32 << 2) | 2;
        let data = word.to_le_bytes();
        let d = decode_element(VertexFormat::Packed1010102, 4, &data, 0, false).unwrap();
        assert_eq!(d, [1.0, 1026.0, 2051.0, 2.0]);

        let word = (511u32 << 22) | (255u32 << 12) | 2;
        let data = word.to_le_bytes();
        let d = decode_element(VertexFormat::Packed1010102N, 4, &data, 0, false).unwrap();
        assert_eq!(d[0], 1.0);
        assert_eq!(d[3], 0.5);
    }

    #[test]
    fn unsupported_format_and_count_pairs() {
        let data = [0u8; 16];
        assert!(decode_element(VertexFormat::Float32x1, 1, &data, 0, false).is_err());
        assert!(decode_element(VertexFormat::Float32x2, 3, &data, 0, false).is_err());
        assert!(decode_element(VertexFormat::Color, 2, &data, 0, false).is_err());
        assert!(decode_element(VertexFormat::Other(99), 4, &data, 0, false).is_err());
        assert!(decode_element(VertexFormat::Float32x4, 4, &data, 13, false).is_err());
    }

    #[test]
    fn decodes_vertices_with_lightmap_remap() {
        // Position (float32x3) at 0, normal (sint16x4n) at 12, uv0 (uint16x2n) at 20,
        // uv1 (float32x2) at 24, with a vertex stride of 32 bytes and 4 bytes of header.
        let elements = [
            VertexElement {
                usage: VertexUsage::Position,
                format: VertexFormat::Float32x3,
                offset: 0,
            },
            VertexElement {
                usage: VertexUsage::Normal,
                format: VertexFormat::Sint16x4N,
                offset: 12,
            },
            VertexElement {
                usage: VertexUsage::TexCoord,
                format: VertexFormat::Uint16x2N,
                offset: 20,
            },
            VertexElement {
                usage: VertexUsage::TexCoord,
                format: VertexFormat::Float32x2,
                offset: 24,
            },
        ];

        let mut vertex = Vec::new();
        vertex.extend(le_f32(&[1.0, 2.0, 3.0]));
        vertex.extend([0xFF, 0x7F, 0x01, 0x80, 0x00, 0x00, 0x00, 0x00]); // normal (1, -1, 0, 0)
        vertex.extend([0xFF, 0xFF, 0x00, 0x00]); // uv0 (1, 0)
        vertex.extend(le_f32(&[0.5, 0.25]));
        vertex.resize(32, 0);

        let mut data = vec![0xAA; 4];
        data.extend_from_slice(&vertex);
        data.extend_from_slice(&vertex);

        let layout = VertexLayout {
            offset: 4,
            stride: 32,
            count: 2,
        };
        let lightmap = Lightmap {
            texture: "atlas".into(),
            offset: [0.5, 0.25],
            scale: [0.5, 0.5],
        };

        let v = decode_vertices(&elements, &data, false, layout, Some(&lightmap)).unwrap();
        assert_eq!(v.positions, vec![[1.0, 2.0, 3.0], [1.0, 2.0, 3.0]]);
        assert_eq!(v.normals, vec![[1.0, -1.0, 0.0], [1.0, -1.0, 0.0]]);
        assert_eq!(v.uv0, vec![[1.0, 0.0], [1.0, 0.0]]);
        // uv1 = uv * scale + offset
        assert_eq!(v.uv1, vec![[0.75, 0.375], [0.75, 0.375]]);

        let v = decode_vertices(&elements, &data, false, layout, None).unwrap();
        assert_eq!(v.uv1, vec![[0.5, 0.25], [0.5, 0.25]]);
    }

    #[test]
    fn decodes_big_endian_and_extra_attributes() {
        let elements = [
            VertexElement {
                usage: VertexUsage::Position,
                format: VertexFormat::Float32x4,
                offset: 0,
            },
            VertexElement {
                usage: VertexUsage::BlendIndices,
                format: VertexFormat::Uint8x4,
                offset: 16,
            },
            VertexElement {
                usage: VertexUsage::BlendWeight,
                format: VertexFormat::Uint8x4N,
                offset: 20,
            },
            VertexElement {
                usage: VertexUsage::Tangent,
                format: VertexFormat::Float32x3,
                offset: 24,
            },
            VertexElement {
                usage: VertexUsage::Color,
                format: VertexFormat::Color,
                offset: 36,
            },
            VertexElement {
                usage: VertexUsage::Fog,
                format: VertexFormat::Other(77),
                offset: 40,
            },
        ];

        let mut data = Vec::new();
        for v in [1.0f32, 2.0, 3.0, 0.0] {
            data.extend_from_slice(&v.to_be_bytes());
        }
        data.extend([1, 2, 3, 4]);
        data.extend([255, 0, 0, 255]);
        for v in [0.0f32, 1.0, 0.0] {
            data.extend_from_slice(&v.to_be_bytes());
        }
        data.extend([0, 255, 0, 255]);
        data.resize(44, 0);

        let layout = VertexLayout {
            offset: 0,
            stride: 44,
            count: 1,
        };
        let v = decode_vertices(&elements, &data, true, layout, None).unwrap();
        assert_eq!(v.positions, vec![[1.0, 2.0, 3.0]]);
        assert_eq!(v.bone_indices, vec![[1.0, 2.0, 3.0, 4.0]]);
        assert_eq!(v.bone_weights, vec![[1.0, 0.0, 0.0, 1.0]]);
        assert_eq!(v.tangents, vec![[0.0, 1.0, 0.0, 1.0]]);
        assert_eq!(v.colors, vec![[0.0, 1.0, 0.0, 1.0]]);
        assert!(v.normals.is_empty() && v.uv0.is_empty() && v.uv1.is_empty());
    }

    #[test]
    fn rejects_out_of_range_vertex_access() {
        let elements = [VertexElement {
            usage: VertexUsage::Position,
            format: VertexFormat::Float32x3,
            offset: 0,
        }];
        let data = le_f32(&[1.0, 2.0, 3.0]);

        let short = VertexLayout {
            offset: 4,
            stride: 12,
            count: 1,
        };
        assert!(decode_vertices(&elements, &data, false, short, None).is_err());

        let negative = [VertexElement {
            offset: -4,
            ..elements[0]
        }];
        let layout = VertexLayout {
            offset: 0,
            stride: 12,
            count: 1,
        };
        assert!(decode_vertices(&negative, &data, false, layout, None).is_err());
    }

    #[test]
    fn bounds_of_points() {
        assert_eq!(bounds_of(&[]), None);
        let b = bounds_of(&[[1.0, -2.0, 3.0], [-1.0, 5.0, 0.0]]).unwrap();
        assert_eq!(b.min, [-1.0, -2.0, 0.0]);
        assert_eq!(b.max, [1.0, 5.0, 3.0]);
    }

    #[test]
    fn a_mesh_node_reads_its_shadow_flags_onto_its_mesh() {
        use aurora::gff4_write::{write, Record, Value};

        // One triangle, in a hand-built MSH chunk named `grp`
        let msh = MshFile {
            name: "m".into(),
            chunks: vec![MeshChunk {
                name: "grp".into(),
                elements: vec![VertexElement {
                    usage: VertexUsage::Position,
                    format: VertexFormat::Float32x3,
                    offset: 0,
                }],
                vertex_count: 3,
                vertex_size: 12,
                vertex_offset: 0,
                index_count: 3,
                start_index: 0,
            }],
            big_endian: false,
            index_data: [0u16, 1, 2].iter().flat_map(|i| i.to_le_bytes()).collect(),
            vertex_data: le_f32(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        };
        // A mesh node that casts a runtime shadow and receives none, as the armour `hm_arm_hvya_0` does
        let mut node = Record::new();
        node.set(F_MMH_MESH_GROUP_NAME, Value::String("grp".into()));
        node.set(F_MMH_MATERIAL_OBJECT, Value::String("mat".into()));
        node.set(F_MMH_CAST_RUNTIME_SHADOW, Value::Uint8(1));
        node.set(F_MMH_CAST_BAKED_SHADOW, Value::Uint8(0));
        node.set(F_MMH_RECEIVE_RUNTIME_SHADOW, Value::Uint8(0));
        node.set(F_MMH_RECEIVE_BAKED_SHADOW, Value::Uint8(0));
        let bytes = write(&node, *b"MMH ", *b"V0.1").unwrap();
        let gff = Gff4::parse_with_type(bytes, MMH_TYPE).unwrap();

        let lightmaps = Lightmaps::new();
        let mut builder = ModelBuilder {
            msh: Some(&msh),
            lightmaps: &lightmaps,
            meshes: Vec::new(),
        };
        let parsed = builder
            .read_node(&gff.top_level(), NodeKind::Mesh, 0)
            .unwrap();
        assert_eq!(parsed.mesh, Some(0));
        assert_eq!(
            builder.meshes[0].shadow,
            ShadowFlags {
                cast_runtime: true,
                cast_baked: false,
                receive_runtime: false,
                receive_baked: false,
            }
        );
    }

    #[test]
    fn xml_material_object() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
            <materialobject>
                <material name="Face.mat"/>
                <defaultsemantic name="ArmourSkinTint"></defaultsemantic>
                <float name="Shininess" value="0.75"/>
                <float name="Broken" value="nope"/>
                <vector4f name="Tint" value="1 0.5 0.25 1"/>
                <vector4f name="Short" value="2 3"/>
                <vector4farray name="Waves" value="0 0.05 0.1 0 1 1 50 2"/>
                <texture name="mml_tDiffuse" resname="face_d"/>
                <texture name="mml_tLightmap" resname="LM.dds"/>
                <unknown name="ignored"/>
            </materialobject>"#;

        let mao = MaterialData::parse(xml.as_bytes()).unwrap();
        assert_eq!(mao.material, "Face.mat");
        assert_eq!(mao.default_semantic, "ArmourSkinTint");
        assert_eq!(mao.floats.get("Shininess"), Some(&0.75));
        assert_eq!(mao.floats.get("Broken"), Some(&0.0));
        assert_eq!(mao.vectors.get("Tint"), Some(&[1.0, 0.5, 0.25, 1.0]));
        assert_eq!(mao.vectors.get("Short"), Some(&[2.0, 3.0, 0.0, 0.0]));
        assert_eq!(
            mao.vector_arrays.get("Waves"),
            Some(&vec![[0.0, 0.05, 0.1, 0.0], [1.0, 1.0, 50.0, 2.0]])
        );
        assert_eq!(
            mao.textures.get("mml_tDiffuse").map(String::as_str),
            Some("face_d")
        );
        assert_eq!(
            mao.textures.get("mml_tLightmap").map(String::as_str),
            Some("LM.dds")
        );
        assert_eq!(mao.textures.len(), 2);
    }

    #[test]
    fn xml_material_object_empty_root() {
        let mao = MaterialData::parse(b"<?xml version=\"1.0\"?><materialobject/>").unwrap();
        assert_eq!(mao, MaterialData::default());
    }

    #[test]
    fn xml_names_are_case_insensitive() {
        // The game data has roots such as "MaterialObject" and attributes such as "Name"
        let xml = "\u{feff}<?xml version=\"1.0\"?><MaterialObject><Material NAME=\"Eye.mat\"/>\
                   <Texture Name=\"mml_tDiffuse\" ResName=\"eye_d\"/></MaterialObject>";
        let mao = MaterialData::parse(xml.as_bytes()).unwrap();
        assert_eq!(mao.material, "Eye.mat");
        assert_eq!(
            mao.textures.get("mml_tDiffuse").map(String::as_str),
            Some("eye_d")
        );
    }

    #[test]
    fn rejects_bad_material_objects() {
        assert!(MaterialData::parse(b"<?xml version=\"1.0\"?><other/>").is_err());
        assert!(MaterialData::parse(
            b"<?xml version=\"1.0\"?><materialobject><texture></materialobject>"
        )
        .is_err());
        assert!(MaterialData::parse(b"BOGUS").is_err());
        assert!(MaterialData::parse(b"").is_err());
        // A truncated GFF4 header is rejected by the GFF4 reader
        assert!(MaterialData::parse(b"GFF V4.0MMH ").is_err());
    }

    #[test]
    fn rejects_bad_model_headers() {
        assert!(ModelData::parse(b"", None).is_err());
        assert!(MshFile::parse(b"GFF ").is_err());
        assert!(RoomModels::parse(b"").is_err());
        assert!(msh_name(b"").is_err());
    }

    /// Dragon Age: Origins game data, from the `DAO_PATH` environment variable.
    /// Parses every MMH, MSH, MAO and RML in the archives under `packages/core/data`
    /// and reports the failures.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn real_data_parses() {
        use aurora::erf::Archive;
        use aurora::filetype::from_extension;
        use std::fs;
        use std::path::{Path, PathBuf};

        let Some(root) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH not set, skipping");
            return;
        };
        let data_dir = PathBuf::from(root).join("packages");

        // Texture, audio and locale archives hold no models, materials or layouts
        fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let skip = ["textures", "audio", "locale"];
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_ascii_lowercase());
                    if !name.is_some_and(|n| skip.contains(&n.as_str())) {
                        collect(&path, out);
                    }
                    continue;
                }
                let ext = path
                    .extension()
                    .map(|e| e.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                if ext == "erf" || ext == "rim" {
                    out.push(path);
                }
            }
        }

        let mut archives = Vec::new();
        collect(&data_dir, &mut archives);
        archives.sort();

        let type_mmh = from_extension("mmh").unwrap();
        let type_msh = from_extension("msh").unwrap();
        let type_mao = from_extension("mao").unwrap();
        let type_rml = from_extension("rml").unwrap();

        // Resource name -> bytes. Duplicate names keep the first archive's copy.
        let mut mmh: Vec<(String, Vec<u8>)> = Vec::new();
        let mut msh: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut mao: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut rml: Vec<(String, Vec<u8>)> = Vec::new();
        let mut failures: Vec<String> = Vec::new();
        let mut archive_failures = 0;

        for path in &archives {
            let archive = match fs::read(path).map_err(Error::from).and_then(Archive::open) {
                Ok(archive) => archive,
                Err(e) => {
                    archive_failures += 1;
                    failures.push(format!("archive {}: {e}", path.display()));
                    continue;
                }
            };
            for entry in archive.resources() {
                let wanted = [type_mmh, type_msh, type_mao, type_rml];
                if !wanted.contains(&entry.type_id) {
                    continue;
                }
                let bytes = match archive.read(entry.index) {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        failures.push(format!("read {}: {e}", entry.name));
                        continue;
                    }
                };
                let name = entry.name.clone();
                if entry.type_id == type_mmh {
                    mmh.push((name, bytes));
                } else if entry.type_id == type_rml {
                    rml.push((name, bytes));
                } else if entry.type_id == type_msh {
                    msh.entry(name).or_insert(bytes);
                } else {
                    mao.entry(name).or_insert(bytes);
                }
            }
        }

        // Vertex formats in use, and how many normals of each format are close to unit length
        let mut format_use: BTreeMap<String, usize> = BTreeMap::new();
        let mut normal_check: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        let mut zero_normals = 0usize;
        let mut msh_failures = 0;
        for (name, bytes) in &msh {
            match MshFile::parse(bytes) {
                Ok(file) => {
                    for chunk in &file.chunks {
                        for element in &chunk.elements {
                            *format_use
                                .entry(format!("{:?}/{:?}", element.usage, element.format))
                                .or_default() += 1;
                        }
                        let normal_format = chunk
                            .elements
                            .iter()
                            .find(|e| e.usage == VertexUsage::Normal)
                            .map(|e| format!("{:?}", e.format));
                        if let (Some(format), Ok(vertices)) =
                            (normal_format, file.read_vertices(chunk, None))
                        {
                            let entry = normal_check.entry(format).or_default();
                            for n in &vertices.normals {
                                entry.0 += 1;
                                let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                                if len < 0.01 {
                                    zero_normals += 1;
                                } else if (len - 1.0).abs() > 0.1 {
                                    entry.1 += 1;
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    msh_failures += 1;
                    failures.push(format!("msh {name}: {e}"));
                }
            }
        }
        eprintln!("element usage/format: {format_use:?}");
        eprintln!("normal format -> (normals, not unit length): {normal_check:?}, near zero: {zero_normals}");

        let mut xml_mmh = 0;
        let mut models_ok = 0;
        let mut meshes = 0;
        let mut meshes_without_msh = 0;
        let mut missing_materials = 0;
        let mut index_violations = 0;
        for (name, bytes) in &mmh {
            if bytes.starts_with(b"<?xm") {
                xml_mmh += 1;
            }
            let msh_ref = match msh_name(bytes) {
                Ok(n) => n,
                Err(e) => {
                    failures.push(format!("mmh {name}: {e}"));
                    continue;
                }
            };
            let stem = Path::new(&msh_ref)
                .file_stem()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let msh_bytes = msh.get(&stem).map(Vec::as_slice);
            if msh_bytes.is_none() && !stem.is_empty() {
                meshes_without_msh += 1;
            }
            match ModelData::parse(bytes, msh_bytes) {
                Ok(model) => {
                    models_ok += 1;
                    meshes += model.meshes.len();
                    for mesh in &model.meshes {
                        let key = Path::new(&mesh.material_name)
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_ascii_lowercase())
                            .unwrap_or_default();
                        if !mao.contains_key(&key) {
                            missing_materials += 1;
                        }
                        // Every index must address a vertex
                        let count = mesh.vertices.positions.len();
                        if mesh.indices.iter().any(|&i| usize::from(i) >= count) {
                            index_violations += 1;
                        }
                    }
                }
                Err(e) => failures.push(format!("mmh {name}: {e}")),
            }
        }

        let mut xml_mao = 0;
        let mut mao_ok = 0;
        for (name, bytes) in &mao {
            if bytes.starts_with(b"<?xm") {
                xml_mao += 1;
            }
            match MaterialData::parse(bytes) {
                Ok(_) => mao_ok += 1,
                Err(e) => failures.push(format!("mao {name}: {e}")),
            }
        }

        let mut rml_ok = 0;
        for (name, bytes) in &rml {
            match RoomModels::parse(bytes) {
                Ok(_) => rml_ok += 1,
                Err(e) => failures.push(format!("rml {name}: {e}")),
            }
        }

        eprintln!(
            "archives: {} total, {} failed to open",
            archives.len(),
            archive_failures
        );
        eprintln!("MSH: {} total, {} failed", msh.len(), msh_failures);
        eprintln!(
            "MMH: {} total, {} failed ({} XML, {} with MSH not found, {} meshes, {} mesh materials not found, {} meshes with out-of-range indices)",
            mmh.len(),
            mmh.len() - models_ok,
            xml_mmh,
            meshes_without_msh,
            meshes,
            missing_materials,
            index_violations
        );
        eprintln!(
            "MAO: {} total, {} failed ({} XML)",
            mao.len(),
            mao.len() - mao_ok,
            xml_mao
        );
        eprintln!("RML: {} total, {} failed", rml.len(), rml.len() - rml_ok);
        for failure in &failures {
            eprintln!("FAIL {failure}");
        }
        // Index format 1 is rejected on purpose, as the C++ does. Any other failure is a bug.
        let unexpected: Vec<&String> = failures
            .iter()
            .filter(|f| !f.contains("invalid index format 1"))
            .collect();
        assert!(
            unexpected.is_empty(),
            "unexpected failures: {unexpected:#?}"
        );
    }
}

#[cfg(test)]
mod light_emitter_tests {
    use super::*;

    /// The nodes of a hierarchy, depth first.
    fn all_nodes(roots: &[ModelNode]) -> Vec<&ModelNode> {
        let mut out = Vec::new();
        let mut stack: Vec<&ModelNode> = roots.iter().collect();
        while let Some(node) = stack.pop() {
            out.push(node);
            stack.extend(node.children.iter());
        }
        out
    }

    /// Pass 231: the blood spray's emitters hang from a sorted emitter group (`nemg`), which the
    /// walk did not read, so `fxa_blood_imp_p` drew nothing. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_blood_spray_emitters_hang_from_a_sorted_group_on_real_data() {
        let Some(root) = std::env::var_os("DAO_PATH") else {
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&root)).unwrap();
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let blood = ModelData::parse(&rm.get("fxa_blood_imp_p", mmh).unwrap(), None).unwrap();
        let mut emitters: Vec<String> = all_nodes(&blood.roots)
            .into_iter()
            .filter(|n| n.emitter.is_some())
            .map(|n| n.name.clone())
            .collect();
        emitters.sort();
        assert_eq!(emitters, ["Blood_sh", "FXA_Blood_cl", "FXA_Blood_dot"]);

        // Census for the notes: the MMH files whose struct table names the group
        let (mut with_group, mut with_group_emitters) = (0, 0);
        for (name, ty) in &names {
            if *ty != mmh {
                continue;
            }
            let Ok(bytes) = rm.get(name, mmh) else {
                continue;
            };
            if bytes.windows(4).any(|w| w == b"nemg") {
                with_group += 1;
                if let Ok(model) = ModelData::parse(&bytes, None) {
                    if all_nodes(&model.roots).iter().any(|n| n.emitter.is_some()) {
                        with_group_emitters += 1;
                    }
                }
            }
        }
        eprintln!(
            "MMH with a sorted emitter group: {with_group}, with emitters: {with_group_emitters}"
        );
    }

    /// The `NewLightProbe` nodes of an area's `_ll` model are read: the cube map each names and its
    /// irradiance matrices (the same numbers as its `.mtx`). Fails before pass 296, which read no
    /// probe node. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_light_probes_of_an_area_model_are_read_on_real_data() {
        let Some(root) = std::env::var_os("DAO_PATH") else {
            return;
        };
        let (rm, _names) = aurora::dao::index_dao_with_names(std::path::Path::new(&root)).unwrap();
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let model = ModelData::parse(&rm.get("brc999d_ll", mmh).unwrap(), None).unwrap();
        let nodes = all_nodes(&model.roots);
        let mut probes: Vec<&LightProbe> = nodes.iter().filter_map(|n| n.probe.as_ref()).collect();
        // 8o sorts after 73
        probes.sort_by(|a, b| b.cube.cmp(&a.cube));
        assert_eq!(probes.len(), 2);
        assert_eq!(probes[0].cube, "brc999d_probe_8o.dds");
        assert_eq!(probes[1].cube, "brc999d_probe_73.dds");
        assert_eq!(probes[0].irradiance, "brc999d_probe_8o.mtx");
        // the red matrix of probe 8o: its first and last numbers
        assert!((probes[0].sh[0][0] - 0.0020454).abs() < 1e-6);
        assert!((probes[0].sh[0][15] - 0.07527253).abs() < 1e-6);
        // the probe node sits at the point the model says, and other nodes carry none
        let at = nodes
            .iter()
            .find(|n| n.probe.as_ref().is_some_and(|p| p.cube.ends_with("8o.dds")))
            .unwrap()
            .position;
        assert!((at[1] - 24.395218).abs() < 1e-4);
        assert!(nodes.iter().any(|n| n.probe.is_none()));
    }

    /// The point lights and emitters of the install's models. Needs DAO_PATH. `base_light` holds
    /// two point lights of radius 50; `fxa_fire_conj_c` has the emitter `FlareHand_8_11`.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn lights_and_emitters_of_install_models() {
        let Some(root) = std::env::var_os("DAO_PATH") else {
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&root)).unwrap();
        let mmh = aurora::filetype::from_extension("mmh").unwrap();

        let base = ModelData::parse(&rm.get("base_light", mmh).unwrap(), None).unwrap();
        let lights: Vec<&PointLight> = all_nodes(&base.roots)
            .iter()
            .filter_map(|n| n.light.as_ref())
            .collect();
        assert_eq!(lights.len(), 2);
        assert!(lights.iter().all(|l| l.radius == 50.0 && l.is_static));
        assert!((lights[0].color[1] - 0.968628).abs() < 1e-5);

        let fire = ModelData::parse(&rm.get("fxa_fire_conj_c", mmh).unwrap(), None).unwrap();
        let flare = all_nodes(&fire.roots)
            .into_iter()
            .find(|n| n.name == "FlareHand_8_11")
            .and_then(|n| n.emitter.clone())
            .expect("the flare emitter");
        assert_eq!(flare.material, "Flare01");
        assert_eq!(flare.material_library, "fx_miscmatlib.mal");
        assert_eq!(flare.birth_rate, 10.0);
        assert_eq!(flare.life, 1.0);
        // The flare has no age map; another emitter of the same model does, sorted by life.
        let with_ages: Vec<&Emitter> = all_nodes(&fire.roots)
            .into_iter()
            .filter_map(|n| n.emitter.as_ref())
            .filter(|e| !e.age_map.is_empty())
            .collect();
        assert!(!with_ages.is_empty());
        assert!(with_ages
            .iter()
            .all(|e| e.age_map.windows(2).all(|w| w[0].percent <= w[1].percent)));

        // A census of the install's models, for the notes: how many carry lights and emitters.
        let (mut models, mut with_lights, mut with_emitters) = (0, 0, 0);
        for (name, ty) in &names {
            if *ty != mmh {
                continue;
            }
            let Ok(bytes) = rm.get(name, mmh) else {
                continue;
            };
            let Ok(model) = ModelData::parse(&bytes, None) else {
                continue;
            };
            models += 1;
            let nodes = all_nodes(&model.roots);
            with_lights += usize::from(nodes.iter().any(|n| n.light.is_some()));
            with_emitters += usize::from(nodes.iter().any(|n| n.emitter.is_some()));
        }
        eprintln!(
            "mmh: {models} parsed, {with_lights} with point lights, {with_emitters} with emitters"
        );
    }

    /// Real data: the sound material (field 6330) is on the root nodes of a model, and it is the
    /// footstep table's `ID`. A carpet is 15 (`Carpet`), a hollow floor 12, a terrain tile 0.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn sound_materials_of_install_models() {
        let Some(root) = std::env::var_os("DAO_PATH") else {
            return;
        };
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&root)).unwrap();
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let root_material = |name: &str| {
            let model = ModelData::parse(&rm.get(name, mmh).unwrap(), None).unwrap();
            model
                .roots
                .iter()
                .map(|n| n.sound_material)
                .collect::<Vec<_>>()
        };
        assert!(root_material("prp_carpet1_0").contains(&15));
        assert!(root_material("fhi_floorwood_0").contains(&12));
        assert!(root_material("prp_icicle01_0").contains(&10));
        assert!(root_material("lak100d_22_0").iter().all(|&m| m == 0));
    }
}
