//! Dragon Age: Origins skeletal animation (`.ani`), skeletons from MMH bone nodes, and skin
//! palettes. CPU side only.
//!
//! The C++ engine (`src/graphics/aurora/model_dragonage.cpp`) does not read `.ani` files or use
//! bone data for skinning. This module is new work, derived from the installed game data.
//!
//! # ANI file format (GFF4, type `ANI `, version `V0.1`)
//!
//! Field labels are the numeric IDs used by aurora's GFF4 reader. The hex dump of
//! `aurora`'s `gff4-dump` tool prints them byte-swapped, so the dump key `0xa50f0000`
//! is label `4005`.
//!
//! | Label | Where        | Meaning                                                        |
//! |-------|--------------|----------------------------------------------------------------|
//! | 4005  | top          | list of track structs                                          |
//! | 4006  | top          | animation name (string, e.g. `bow.aim.ani`)                    |
//! | 4009  | top          | duration in seconds (f32)                                      |
//! | 4000  | track        | track name: `<bone>_rotation` or `<bone>_translation` (string) |
//! | 4001  | track        | channel kind, see below                                        |
//! | 4004  | track        | generic; entry 0 is a struct whose list (4004) holds the keys  |
//! | 4035  | key          | time, u16 normalised over the duration: `t = raw / 65535 * D`  |
//! | 4036  | key, rot     | packed quaternion, see below                                   |
//! | 4036-4038 | key, trans | f32 x, y, z                                               |
//!
//! Channel kinds seen in the install (4522 files, 296k tracks):
//! - 2: rotation, u32 smallest-three. 4: rotation, u64 smallest-three (more precision).
//! - 6: translation, three f32.
//! - 3: a 16-bit rotation that is not decoded (see Unknowns).
//! - 8 and 10 (float keys) and some kind-6 tracks are particle or effect channels
//!   (`birthrate`, `color`, `worldaxisacceleration`). Their names do not end in
//!   `_rotation` or `_translation`, so they are skipped.
//!
//! Smallest-three quaternions, in both widths: bits 0-1 hold the index of the largest component
//! (0 = x, 1 = y, 2 = z, 3 = w), which is rebuilt as `+sqrt(1 - sum of squares)`. The other
//! three components are unsigned fields, high to low, in index order, each decoded as
//! `(u / (2^w - 1) * 2 - 1) / sqrt(2)`:
//! - kind 2: three 10-bit fields at bits 31-22, 21-12, 11-2.
//! - kind 4: three fields at bits 63-43 (21 bits), 42-22 (21 bits), 21-2 (20 bits).
//!
//! These were chosen from a search over bit layouts and field widths. The chosen layout is valid
//! for every key (sum of squares at most 0.75) and gives the highest continuity between
//! consecutive keys. A reversed field order is also fully valid but less continuous. Decoded
//! values are never exactly zero, because the midpoint is not representable: the 10-bit
//! components differ from zero by up to 0.0007. Consecutive quaternions are made to lie in the
//! same hemisphere, so slerp takes the short way.
//!
//! Track names can be matched to MMH nodes case-insensitively: `upperlip_right_rotation` is node
//! `upperLip_right`. Effect files can repeat a bone name; the first channel wins and the others
//! go to [`AnimData::skipped`].
//!
//! # MMH bone nodes (see `model_dragonage.rs` for the other MMH fields)
//!
//! - Each MMH node is a GFF4 struct with label `node`. Its children are in the generic list
//!   with label 6999. The `trsl` child holds the local translation (6047, a vec4 with w ignored)
//!   and the `rota` child the local rotation (6048, quaternion).
//! - Field 6254 (signed int) is the skin bone index. `-1` means the node is not a bone. In the
//!   hm_arm MMH, the bones are indices `0..104`, and 6256 is 104.
//! - The MSH blend indices address these bone indices. The real-data test checks that every
//!   weighted influence of `hm_arm` is an integer below the bone count.
//! - The MMH hierarchy has a root above the bones (`GOB`, `GOD`, `Root`). These are not bones,
//!   but they transform the bones below them.
//!
//! # Unknowns
//!
//! - Kind 3 rotations (about 1% of rotation tracks in a sample of 400 files): the 16-bit
//!   value does not fit a smallest-three layout (best fit 88% valid). It looks like a single
//!   angle, since the rest value is 0x8001, but this is not verified. Those tracks are skipped
//!   and listed in [`AnimData::skipped`]. The REA search for `_rotation` in `DAOrigins.exe`
//!   found one string and no xrefs, so the reader was not located.
//! - ANI fields 4012 and 4013 are not interpreted. Some animations have very long
//!   durations (one file reports 36000 s), which was not checked.
//! - MMH fields 6235, 6275, 6306 and 6330 are not interpreted. 6256 matched the bone count in
//!   `hm_arm`.
//! - The skeleton bind pose is taken from `trsl` and `rota` only, with unit scale.
//! - Names are matched as strings. No hash of bone names is used.

use std::collections::HashMap;
use std::sync::OnceLock;

use aurora::error::format_err;
use aurora::gff4::{FieldType, Gff4, Struct};
use aurora::{Error, Result};

/// A format error, for use in `ok_or_else` closures.
fn bad(msg: impl Into<String>) -> Error {
    Error::Format(msg.into())
}

/// A 3D vector.
pub type Vec3 = [f32; 3];
/// A quaternion as (x, y, z, w).
pub type Quat = [f32; 4];
/// A column-major 4x4 matrix, as used for skinning (`m[column * 4 + row]`).
pub type Mat4 = [f32; 16];

const fn tag(id: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*id)
}

const ANI_TYPE: u32 = tag(b"ANI ");
const ANI_VERSION: u32 = tag(b"V0.1");

const LABEL_NODE: u32 = tag(b"node");
/// A crust hook (`CrustHookN`, field 6235 is its body part). It hangs from a bone with no transform
/// of its own, and the crust's emitters follow it, so it is a skeleton node like a plain node.
const LABEL_CRST: u32 = tag(b"crst");
const LABEL_TRSL: u32 = tag(b"trsl");
const LABEL_ROTA: u32 = tag(b"rota");

const F_ANI_TRACKS: u32 = 4005;
const F_ANI_NAME: u32 = 4006;
const F_ANI_DURATION: u32 = 4009;
const F_ANI_ADDITIVE: u32 = 4011;
const F_ANI_IGNORE_SCALE: u32 = 4040;
const F_TRACK_NAME: u32 = 4000;
const F_TRACK_KIND: u32 = 4001;
const F_TRACK_KEYS: u32 = 4004;
const F_KEY_LIST: u32 = 4004;
const F_KEY_TIME: u32 = 4035;
const F_KEY_VALUE: u32 = 4036;

const F_MMH_NAME: u32 = 6000;
const F_MMH_TRANSLATION: u32 = 6047;
const F_MMH_ROTATION: u32 = 6048;
const F_MMH_CHILDREN: u32 = 6999;
const F_MMH_BONE: u32 = 6254;
const F_MMH_CRUST_PART: u32 = 6235;

/// Node depth limit, as in `model_dragonage.rs`.
const MAX_NODE_DEPTH: usize = 64;

const IDENTITY_QUATERNION: Quat = [0.0, 0.0, 0.0, 1.0];
const UNIT_SCALE: Vec3 = [1.0, 1.0, 1.0];
pub const MAT4_IDENTITY: Mat4 = [
    1.0, 0.0, 0.0, 0.0, //
    0.0, 1.0, 0.0, 0.0, //
    0.0, 0.0, 1.0, 0.0, //
    0.0, 0.0, 0.0, 1.0,
];

/// A decomposed transform: translation, rotation and scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

impl Default for Transform {
    fn default() -> Self {
        Transform {
            translation: [0.0; 3],
            rotation: IDENTITY_QUATERNION,
            scale: UNIT_SCALE,
        }
    }
}

/// The channels of one track at one time. A channel the track does not animate is `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Channels {
    pub position: Option<Vec3>,
    pub rotation: Option<Quat>,
    pub scale: Option<Vec3>,
}

/// The keys of one bone. Key times are in seconds, in increasing order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Track {
    /// Bone name, without the channel suffix (`_rotation` or `_translation`).
    pub bone: String,
    pub positions: Vec<(f32, Vec3)>,
    pub rotations: Vec<(f32, Quat)>,
    pub scales: Vec<(f32, Vec3)>,
}

/// A parsed `.ani` animation.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimData {
    /// ANI field 4011 marks keys that are offsets from the current pose.
    pub additive: bool,
    /// ANI field 4040 bypasses the appearance multiplier on sampled translation keys.
    pub ignore_scale: bool,
    pub name: String,
    /// Length in seconds.
    pub duration: f32,
    /// One track per bone, in file order of their first channel.
    pub tracks: Vec<Track>,
    /// Names of the tracks that were not decoded: particle and effect channels, kind 3
    /// rotations, and a second channel for a bone that already has one (effect files repeat
    /// names).
    pub skipped: Vec<String>,
    /// The tracks by lower-case bone name, built on the first lookup (see [`AnimData::track`]).
    pub index: TrackIndex,
}

/// The lookup table of an animation's tracks (see [`AnimData::track`]). It is derived from the
/// tracks, so any two are equal.
#[derive(Debug, Default, Clone)]
pub struct TrackIndex(OnceLock<HashMap<String, usize>>);

impl PartialEq for TrackIndex {
    fn eq(&self, _other: &TrackIndex) -> bool {
        true
    }
}

/// A skeleton node, with its bind (rest) pose relative to its parent.
#[derive(Debug, Clone, PartialEq)]
pub struct SkeletonNode {
    pub name: String,
    /// Index of the parent node. Parents always come before their children.
    pub parent: Option<usize>,
    /// Skin bone index (MMH field 6254), if this node is a bone.
    pub bone: Option<usize>,
    /// The body part (a `crusts.gda` row) of a crust hook node (MMH field 6235); `None` for any other node.
    pub crust_part: Option<u32>,
    pub bind: Transform,
}

/// The bone hierarchy of a model, built from its MMH nodes.
#[derive(Debug, Clone, PartialEq)]
pub struct Skeleton {
    /// Appearance multiplier on translation keys, independent of bind-pose dimensions.
    pub animation_scale: Vec3,
    /// All nodes, in depth-first order. Bones are a subset.
    pub nodes: Vec<SkeletonNode>,
    /// The node of each skin bone, indexed by bone index.
    pub bone_nodes: Vec<usize>,
    /// The inverse of each bone's bind-pose world matrix, indexed by bone index.
    pub inverse_bind: Vec<Mat4>,
}

fn check_version(actual: u32, expected: u32, what: &str) -> Result<()> {
    if actual == expected {
        Ok(())
    } else {
        format_err(format!("{what}: unsupported version {actual:#010x}"))
    }
}

fn gstr(s: &Struct<'_>, label: u32) -> Result<String> {
    Ok(s.get_string(label)?
        .unwrap_or_default()
        .trim_end_matches('\0')
        .to_owned())
}

/// Split a track name into its bone name and channel, or `None` for a track that is not a bone
/// channel.
fn split_channel(name: &str) -> Option<(&str, Channel)> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with("_rotation") {
        Some((&name[..name.len() - "_rotation".len()], Channel::Rotation))
    } else if lower.ends_with("_translation") {
        Some((
            &name[..name.len() - "_translation".len()],
            Channel::Translation,
        ))
    } else {
        None
    }
}

/// Field layout of a 32-bit packed rotation (channel kind 2): (shift, width) of the three
/// components, from the high end down. The index of the largest component is in bits 0-1.
const PACKED_ROTATION_32: [(u32, u32); 3] = [(22, 10), (12, 10), (2, 10)];
/// Field layout of a 64-bit packed rotation (channel kind 4).
const PACKED_ROTATION_64: [(u32, u32); 3] = [(43, 21), (22, 21), (2, 20)];

/// Decode a smallest-three quaternion, with the field layout given (see the module
/// documentation). Bits 0-1 hold the index of the largest component.
pub fn decode_smallest3(raw: u64, fields: &[(u32, u32); 3]) -> Quat {
    let largest = (raw & 3) as usize;
    let mut comps = [0.0f32; 3];
    for (k, &(shift, width)) in fields.iter().enumerate() {
        let max = ((1u64 << width) - 1) as f64;
        let u = ((raw >> shift) & ((1u64 << width) - 1)) as f64;
        comps[k] = ((u / max * 2.0 - 1.0) * std::f64::consts::FRAC_1_SQRT_2) as f32;
    }
    let sum_squares: f32 = comps.iter().map(|c| c * c).sum();
    let largest_value = (1.0 - sum_squares).max(0.0).sqrt();

    let mut q = [0.0f32; 4];
    let mut next = 0;
    for (i, slot) in q.iter_mut().enumerate() {
        if i == largest {
            *slot = largest_value;
        } else {
            *slot = comps[next];
            next += 1;
        }
    }
    q
}

/// Encode a unit quaternion in the smallest-three layout. Used by the tests, and it is the
/// inverse of [`decode_smallest3`] up to the quantisation step.
#[cfg(test)]
fn encode_smallest3(q: Quat, fields: &[(u32, u32); 3]) -> u64 {
    let largest = (0..4)
        .max_by(|&a, &b| q[a].abs().total_cmp(&q[b].abs()))
        .unwrap_or(3);
    let sign = if q[largest] < 0.0 { -1.0 } else { 1.0 };
    let mut raw = largest as u64;
    let mut next = 0;
    for (i, c) in q.iter().enumerate() {
        if i == largest {
            continue;
        }
        let (shift, width) = fields[next];
        next += 1;
        let max = ((1u64 << width) - 1) as f32;
        let v = sign * c / std::f32::consts::FRAC_1_SQRT_2;
        let u = ((v + 1.0) * 0.5 * max).round().clamp(0.0, max) as u64;
        raw |= u << shift;
    }
    raw
}

fn dot4(a: Quat, b: Quat) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

fn normalize4(q: Quat) -> Quat {
    let len = dot4(q, q).sqrt();
    if len > 0.0 {
        [q[0] / len, q[1] / len, q[2] / len, q[3] / len]
    } else {
        IDENTITY_QUATERNION
    }
}

/// Spherical interpolation along the shorter arc, falling back to a normalised lerp when the
/// quaternions are nearly equal.
pub fn quat_slerp(a: Quat, b: Quat, t: f32) -> Quat {
    let mut b = b;
    let mut cos = dot4(a, b);
    if cos < 0.0 {
        b = [-b[0], -b[1], -b[2], -b[3]];
        cos = -cos;
    }
    if cos > 0.9995 {
        let lerp = [
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
            a[3] + (b[3] - a[3]) * t,
        ];
        return normalize4(lerp);
    }
    let theta = cos.clamp(-1.0, 1.0).acos();
    let sin = theta.sin();
    let wa = ((1.0 - t) * theta).sin() / sin;
    let wb = (t * theta).sin() / sin;
    normalize4([
        a[0] * wa + b[0] * wb,
        a[1] * wa + b[1] * wb,
        a[2] * wa + b[2] * wb,
        a[3] * wa + b[3] * wb,
    ])
}

/// Sample a sorted key list at time `t`. Times before the first key or after the last hold the
/// end value.
fn sample_keys<T: Copy>(keys: &[(f32, T)], t: f32, lerp: impl Fn(T, T, f32) -> T) -> Option<T> {
    let (first_time, first) = *keys.first()?;
    let (last_time, last) = *keys.last()?;
    if t <= first_time {
        return Some(first);
    }
    if t >= last_time {
        return Some(last);
    }
    let i = keys.partition_point(|k| k.0 <= t);
    let (t0, v0) = keys[i - 1];
    let (t1, v1) = keys[i];
    let f = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
    Some(lerp(v0, v1, f))
}

fn add3(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn mul3(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2]]
}

fn scale3(a: Vec3, s: f32) -> Vec3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn lerp3(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

impl Track {
    /// The channels of this bone at time `t` (seconds). Channels without keys are `None`.
    pub fn sample(&self, t: f32) -> Channels {
        Channels {
            position: sample_keys(&self.positions, t, lerp3),
            rotation: sample_keys(&self.rotations, t, quat_slerp),
            scale: sample_keys(&self.scales, t, lerp3),
        }
    }
}

impl AnimData {
    // DAOrigins.exe 0x8149d0 selects this per layer before 0x811a60 samples XYZ translations.
    fn translation_scale(&self, skeleton: &Skeleton) -> Vec3 {
        if self.ignore_scale {
            [1.0; 3]
        } else {
            skeleton.animation_scale
        }
    }

    /// The track of a bone, matched case-insensitively.
    pub fn track(&self, bone: &str) -> Option<&Track> {
        self.track_index(bone).map(|i| &self.tracks[i])
    }

    fn track_index(&self, bone: &str) -> Option<usize> {
        // The first track of each name, as a search of the tracks would find it. The tracks are
        // not changed after the first lookup. A search per node and sample cost most of a frame
        // of a crowd.
        let index = self.index.0.get_or_init(|| {
            let mut map = HashMap::with_capacity(self.tracks.len());
            for (i, track) in self.tracks.iter().enumerate() {
                map.entry(track.bone.to_ascii_lowercase()).or_insert(i);
            }
            map
        });
        // The name is lowered into a stack buffer: a bone name is short, and a lookup made for each node
        // of each layer of each pose every frame was an allocation apiece. Lowering ASCII bytes keeps
        // the UTF-8, so the buffer is always a str; a longer name takes the allocating path.
        const LOWER_MAX: usize = 64;
        if bone.len() <= LOWER_MAX {
            let mut buf = [0u8; LOWER_MAX];
            let key = &mut buf[..bone.len()];
            key.copy_from_slice(bone.as_bytes());
            key.make_ascii_lowercase();
            let key = std::str::from_utf8(key).ok()?;
            return index.get(key).copied();
        }
        index.get(bone.to_ascii_lowercase().as_str()).copied()
    }

    /// The channels of a bone at time `t`. `None` if the animation has no track for the bone.
    pub fn sample_channels(&self, bone: &str, t: f32) -> Option<Channels> {
        self.track(bone).map(|track| track.sample(t))
    }

    /// The transform of a bone at time `t`. Missing channels are identity. A bone without a
    /// track is identity.
    pub fn sample(&self, bone: &str, t: f32) -> Transform {
        let defaults = Transform::default();
        match self.sample_channels(bone, t) {
            None => defaults,
            Some(c) => Transform {
                translation: c.position.unwrap_or(defaults.translation),
                rotation: c.rotation.unwrap_or(defaults.rotation),
                scale: c.scale.unwrap_or(defaults.scale),
            },
        }
    }

    /// Parse an `.ani` resource.
    pub fn parse(data: &[u8]) -> Result<AnimData> {
        let gff = Gff4::parse_with_type(data, ANI_TYPE)?;
        check_version(gff.type_version(), ANI_VERSION, "ANI")?;
        let top = gff.top_level();

        let name = gstr(&top, F_ANI_NAME)?;
        let duration = top
            .get_f32(F_ANI_DURATION)?
            .ok_or_else(|| bad("ANI: no duration"))?;
        if !duration.is_finite() || duration <= 0.0 {
            return format_err(format!("ANI: invalid duration {duration}"));
        }

        let mut tracks: Vec<Track> = Vec::new();
        let mut by_bone: HashMap<String, usize> = HashMap::new();
        let mut skipped = Vec::new();
        let entries = top.get_struct_list(F_ANI_TRACKS)?.unwrap_or_default();
        for entry in entries.into_iter().flatten() {
            let track_name = gstr(&entry, F_TRACK_NAME)?;
            let kind = entry
                .get_uint(F_TRACK_KIND)?
                .ok_or_else(|| bad(format!("ANI: track {track_name:?} has no kind")))?;
            let Some((bone, channel)) = split_channel(&track_name) else {
                // Particle and effect channels (birth rate, colour, ...) are not bones.
                skipped.push(track_name);
                continue;
            };
            let encoding = match (channel, kind) {
                (Channel::Rotation, 2) => Encoding::Packed32,
                (Channel::Rotation, 4) => Encoding::Packed64,
                (Channel::Translation, 6) => Encoding::Float3,
                // Kind 3 is a 16-bit rotation whose encoding is not known yet.
                (Channel::Rotation, 3) => {
                    skipped.push(track_name);
                    continue;
                }
                _ => {
                    return format_err(format!(
                        "ANI: track {track_name:?} has unsupported kind {kind}"
                    ))
                }
            };

            let index = *by_bone.entry(bone.to_ascii_lowercase()).or_insert_with(|| {
                tracks.push(Track {
                    bone: bone.to_owned(),
                    ..Track::default()
                });
                tracks.len() - 1
            });
            let track = &mut tracks[index];
            let keys = key_structs(&entry)?;

            match encoding {
                Encoding::Packed32 | Encoding::Packed64 => {
                    let fields = match encoding {
                        Encoding::Packed32 => &PACKED_ROTATION_32,
                        _ => &PACKED_ROTATION_64,
                    };
                    // Effect files can repeat a name. The first channel wins.
                    if !track.rotations.is_empty() {
                        skipped.push(track_name);
                        continue;
                    }
                    for key in &keys {
                        let time = key_time(key, duration)?;
                        let raw = key
                            .get_uint(F_KEY_VALUE)?
                            .ok_or_else(|| bad("ANI: rotation key without value"))?;
                        track.rotations.push((time, decode_smallest3(raw, fields)));
                    }
                    make_hemisphere_continuous(&mut track.rotations);
                    check_sorted(&track.rotations, &track_name)?;
                }
                Encoding::Float3 => {
                    if !track.positions.is_empty() {
                        skipped.push(track_name);
                        continue;
                    }
                    for key in &keys {
                        let time = key_time(key, duration)?;
                        let x = key_f32(key, F_KEY_VALUE)?;
                        let y = key_f32(key, F_KEY_VALUE + 1)?;
                        let z = key_f32(key, F_KEY_VALUE + 2)?;
                        track.positions.push((time, [x, y, z]));
                    }
                    check_sorted(&track.positions, &track_name)?;
                }
            }
        }

        Ok(AnimData {
            additive: top.get_bool(F_ANI_ADDITIVE)?.unwrap_or(false),
            ignore_scale: top.get_bool(F_ANI_IGNORE_SCALE)?.unwrap_or(false),
            name,
            duration,
            tracks,
            skipped,
            index: TrackIndex::default(),
        })
    }
}

/// The value encoding of a channel, from its kind.
#[derive(Clone, Copy)]
enum Encoding {
    /// Kind 2: smallest-three, 32 bits.
    Packed32,
    /// Kind 4: smallest-three, 64 bits.
    Packed64,
    /// Kind 6: three f32 values.
    Float3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Channel {
    Rotation,
    Translation,
}

/// The key structs of a track. They are in a generic holder (label 4004), entry 0, list 4004.
fn key_structs<'a>(track: &Struct<'a>) -> Result<Vec<Struct<'a>>> {
    let Some(holder) = track.get_generic(F_TRACK_KEYS)? else {
        return Ok(Vec::new());
    };
    let Some(list) = holder.get_struct(0)? else {
        return Ok(Vec::new());
    };
    Ok(list
        .get_struct_list(F_KEY_LIST)?
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .collect())
}

fn key_time(key: &Struct<'_>, duration: f32) -> Result<f32> {
    let raw = key
        .get_uint(F_KEY_TIME)?
        .ok_or_else(|| bad("ANI: key without time"))?;
    if raw > 65535 {
        return format_err(format!("ANI: key time {raw} out of range"));
    }
    Ok(raw as f32 / 65535.0 * duration)
}

fn key_f32(key: &Struct<'_>, label: u32) -> Result<f32> {
    key.get_f32(label)?
        .ok_or_else(|| bad(format!("ANI: key without value {label}")))
}

/// Flip each quaternion so it lies in the same hemisphere as its predecessor.
fn make_hemisphere_continuous(keys: &mut [(f32, Quat)]) {
    for i in 1..keys.len() {
        let prev = keys[i - 1].1;
        if dot4(prev, keys[i].1) < 0.0 {
            let q = keys[i].1;
            keys[i].1 = [-q[0], -q[1], -q[2], -q[3]];
        }
    }
}

fn check_sorted<T>(keys: &[(f32, T)], track_name: &str) -> Result<()> {
    if keys.windows(2).all(|w| w[0].0 <= w[1].0) {
        Ok(())
    } else {
        format_err(format!("ANI: key times of {track_name:?} are not sorted"))
    }
}

// Matrices. Column-major, `m[col * 4 + row]`, column vectors.

/// Matrix product `a * b`.
pub fn mat4_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        let bc = &b[col * 4..col * 4 + 4];
        for row in 0..4 {
            out[col * 4 + row] =
                a[row] * bc[0] + a[4 + row] * bc[1] + a[8 + row] * bc[2] + a[12 + row] * bc[3];
        }
    }
    out
}

/// The matrix of a transform: `T * R * S`.
pub fn transform_matrix(t: &Transform) -> Mat4 {
    let [x, y, z, w] = normalize4(t.rotation);
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz) = (x * y, x * z, y * z);
    let (wx, wy, wz) = (w * x, w * y, w * z);
    let r = [
        [1.0 - 2.0 * (yy + zz), 2.0 * (xy + wz), 2.0 * (xz - wy)],
        [2.0 * (xy - wz), 1.0 - 2.0 * (xx + zz), 2.0 * (yz + wx)],
        [2.0 * (xz + wy), 2.0 * (yz - wx), 1.0 - 2.0 * (xx + yy)],
    ];
    let [sx, sy, sz] = t.scale;
    let [tx, ty, tz] = t.translation;
    [
        r[0][0] * sx,
        r[0][1] * sx,
        r[0][2] * sx,
        0.0, //
        r[1][0] * sy,
        r[1][1] * sy,
        r[1][2] * sy,
        0.0, //
        r[2][0] * sz,
        r[2][1] * sz,
        r[2][2] * sz,
        0.0, //
        tx,
        ty,
        tz,
        1.0,
    ]
}

/// The inverse of a 4x4 matrix, or `None` if it is singular.
pub fn mat4_inverse(m: &Mat4) -> Option<Mat4> {
    // Gauss-Jordan elimination on [m | I], in f64 for the small matrices here.
    let mut a = [[0.0f64; 8]; 4];
    for (r, row) in a.iter_mut().enumerate() {
        for c in 0..4 {
            row[c] = f64::from(m[c * 4 + r]);
        }
        row[4 + r] = 1.0;
    }
    for col in 0..4 {
        let pivot = (col..4).max_by(|&i, &j| a[i][col].abs().total_cmp(&a[j][col].abs()))?;
        if a[pivot][col].abs() < 1e-12 {
            return None;
        }
        a.swap(col, pivot);
        let p = a[col][col];
        for v in a[col].iter_mut() {
            *v /= p;
        }
        let pivot_row = a[col];
        for (r, row) in a.iter_mut().enumerate() {
            if r != col {
                let f = row[col];
                for (v, pv) in row.iter_mut().zip(pivot_row.iter()) {
                    *v -= f * pv;
                }
            }
        }
    }
    let mut out = [0.0f32; 16];
    for r in 0..4 {
        for c in 0..4 {
            out[c * 4 + r] = a[r][4 + c] as f32;
        }
    }
    Some(out)
}

// Skeleton

impl Skeleton {
    /// Build the skeleton from MMH data. Bones are the nodes with a skin bone index (field
    /// 6254). Each node's bind pose is its local `trsl` and `rota`, composed down the tree.
    pub fn from_mmh(data: &[u8]) -> Result<Skeleton> {
        Self::from_hierarchy(&crate::model_dragonage::Mmh::parse(data)?)
    }

    /// Build the bind skeleton from an already decoded model hierarchy.
    pub fn from_hierarchy(mmh: &crate::model_dragonage::Mmh) -> Result<Skeleton> {
        let top = mmh.top_level();

        let mut nodes = Vec::new();
        for child in child_structs(&top)? {
            if is_skeleton_node(&child)? {
                read_node(&child, None, 0, &mut nodes)?;
            }
        }

        // The bones are numbered from 0 to the highest number a node has. Each number is held by one node.
        let bone_count = nodes
            .iter()
            .filter_map(|n| n.bone)
            .map(|b| b + 1)
            .max()
            .unwrap_or(0);
        let mut slots = vec![None; bone_count];
        for (i, node) in nodes.iter().enumerate() {
            if let Some(b) = node.bone {
                match slots.get_mut(b) {
                    Some(slot @ None) => *slot = Some(i),
                    _ => {
                        return format_err(format!(
                            "MMH: bone index {b} of {:?} is duplicated",
                            node.name
                        ))
                    }
                }
            }
        }
        let bone_nodes = bone_node_slots(&mut nodes, slots);

        // Parents come first, so one forward pass gives the bind world matrices.
        let mut world: Vec<Mat4> = Vec::with_capacity(nodes.len());
        for node in &nodes {
            let local = transform_matrix(&node.bind);
            let m = match node.parent {
                Some(p) => mat4_mul(&world[p], &local),
                None => local,
            };
            world.push(m);
        }

        let inverse_bind = bone_nodes
            .iter()
            .map(|&n| {
                mat4_inverse(&world[n])
                    .ok_or_else(|| bad(format!("MMH: singular bind pose for {:?}", nodes[n].name)))
            })
            .collect::<Result<_>>()?;

        Ok(Skeleton {
            animation_scale: [1.0; 3],
            nodes,
            bone_nodes,
            inverse_bind,
        })
    }

    /// The skeleton with the bind translation of the named nodes moved by an offset in the node's
    /// parent frame (a head morph's bone moves, matched case-insensitively), and the inverse bind
    /// matrices rebuilt from the moved bind pose. A mesh that was reshaped to the moved bones skins
    /// to itself in the bind pose; with the old inverse binds it would be moved a second time.
    pub fn with_bind_offsets(&self, offsets: &[(String, Vec3)]) -> Skeleton {
        let mut nodes = self.nodes.clone();
        for node in &mut nodes {
            if let Some((_, offset)) = offsets
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&node.name))
            {
                node.bind.translation = add3(node.bind.translation, *offset);
            }
        }
        let mut world: Vec<Mat4> = Vec::with_capacity(nodes.len());
        for node in &nodes {
            let local = transform_matrix(&node.bind);
            world.push(match node.parent {
                Some(p) => mat4_mul(&world[p], &local),
                None => local,
            });
        }
        let inverse_bind = self
            .bone_nodes
            .iter()
            .zip(&self.inverse_bind)
            .map(|(&n, old)| mat4_inverse(&world[n]).unwrap_or(*old))
            .collect();
        Skeleton {
            animation_scale: self.animation_scale,
            nodes,
            bone_nodes: self.bone_nodes.clone(),
            inverse_bind,
        }
    }

    /// The number of skin bones.
    pub fn bone_count(&self) -> usize {
        self.bone_nodes.len()
    }
}

/// Whether a struct of an MMH is a skeleton node: a plain node, or a crust hook. A `crst` with a
/// skin bone is not one (it would add a bone the palette does not have), as before.
fn is_skeleton_node(child: &Struct<'_>) -> Result<bool> {
    Ok(match child.label() {
        LABEL_NODE => true,
        LABEL_CRST => matches!(child.get_sint(F_MMH_BONE)?, None | Some(-1)),
        _ => false,
    })
}

fn read_node(
    gff: &Struct<'_>,
    parent: Option<usize>,
    depth: usize,
    nodes: &mut Vec<SkeletonNode>,
) -> Result<()> {
    if depth > MAX_NODE_DEPTH {
        return format_err("MMH: node hierarchy too deep");
    }
    let name = gstr(gff, F_MMH_NAME)?;
    let bone = match gff.get_sint(F_MMH_BONE)? {
        None | Some(-1) => None,
        Some(v) if v >= 0 => Some(v as usize),
        Some(v) => return format_err(format!("MMH: bone index {v} of {name:?} is invalid")),
    };
    let bind = read_transform(gff)?;
    let index = nodes.len();
    let crust_part = match gff.label() {
        LABEL_CRST => gff.get_sint(F_MMH_CRUST_PART)?.map(|part| part as u32),
        _ => None,
    };
    nodes.push(SkeletonNode {
        name,
        parent,
        bone,
        crust_part,
        bind,
    });
    for child in child_structs(gff)? {
        if is_skeleton_node(&child)? {
            read_node(&child, Some(index), depth + 1, nodes)?;
        }
    }
    Ok(())
}

fn read_transform(gff: &Struct<'_>) -> Result<Transform> {
    let mut transform = Transform::default();
    for child in child_structs(gff)? {
        match child.label() {
            LABEL_TRSL => {
                if let Some(v) = child.get_vector4(F_MMH_TRANSLATION)? {
                    transform.translation = [v[0], v[1], v[2]];
                }
            }
            LABEL_ROTA => {
                if let Some(q) = child.get_vector4(F_MMH_ROTATION)? {
                    transform.rotation = normalize4(q);
                }
            }
            _ => {}
        }
    }
    Ok(transform)
}

/// The struct children of a node, from its generic children field (label 6999).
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

/// The node of each skin bone, by bone number (`slots`). A number no node holds (the skeletons of the
/// chicken and the goat skip 4 and 8) is a bone at the bind pose: a placeholder node, with no name and
/// no parent, is appended to `nodes` for it, so no track moves it and its skin stays where it is bound.
fn bone_node_slots(nodes: &mut Vec<SkeletonNode>, slots: Vec<Option<usize>>) -> Vec<usize> {
    slots
        .into_iter()
        .enumerate()
        .map(|(bone, node)| {
            node.unwrap_or_else(|| {
                nodes.push(SkeletonNode {
                    name: String::new(),
                    parent: None,
                    bone: Some(bone),
                    crust_part: None,
                    bind: Transform::default(),
                });
                nodes.len() - 1
            })
        })
        .collect()
}

/// Which nodes are root motion: a node that is not a bone, but has a bone among its descendants.
/// Parents come before children, so one backward pass marks every ancestor of a bone.
fn root_motion_nodes(skeleton: &Skeleton) -> Vec<bool> {
    let mut above_bone = vec![false; skeleton.nodes.len()];
    for (i, node) in skeleton.nodes.iter().enumerate().rev() {
        if node.bone.is_some() {
            above_bone[i] = true;
        }
        if above_bone[i] {
            if let Some(parent) = node.parent {
                above_bone[parent] = true;
            }
        }
    }
    skeleton
        .nodes
        .iter()
        .zip(above_bone)
        .map(|(node, ancestor)| ancestor && node.bone.is_none())
        .collect()
}

/// How a node is posed by a clip's track (pass 303).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
    /// A bone, or a node outside the skin chain: key plus bind for the translation, the key for the rotation.
    Bone,
    /// A non-bone node above bones that is not on the way to the root (`SpineControl`, `ChestControl`,
    /// `HeadBase`): the rotation key is absolute (it is within a degree of the bind in the install's
    /// idles); the translation stays at the bind.
    Controller,
    /// The nodes from the top of the skeleton down to `Root` (`GOB`, `GOD`, `Root`): see [`travel_local`].
    Travel,
}

fn is_travel_root(s: &Skeleton, i: usize) -> bool {
    s.nodes[i].bone.is_none()
        || s.nodes[i].parent.is_some_and(|p| s.nodes[p].name.eq_ignore_ascii_case("GOD"))
}

/// The [`Motion`] of each node. The root-motion nodes (see [`root_motion_nodes`]) that are `Root` or one
/// of its ancestors travel; the other root-motion nodes are controllers. A skeleton with no `Root`
/// node travels all of its root-motion nodes.
fn node_motion(skeleton: &Skeleton) -> Vec<Motion> {
    let mut root_motion = root_motion_nodes(skeleton);
    let root = skeleton
        .nodes
        .iter()
        .position(|n| n.name.eq_ignore_ascii_case("root"));
    // Some creature rigs skin directly to Root under GOD. The track is still
    // authored in the travel frame. Treating it as a joint applies the exporter's
    // half-turn and absolute origin a second time (reversing e.g. deer and spiders).
    let travel_chain = root.is_some_and(|i| is_travel_root(skeleton, i));
    let mut travel = vec![root.is_none(); skeleton.nodes.len()];
    let mut at = root;
    while let Some(i) = at {
        root_motion[i] |= travel_chain;
        travel[i] = true;
        at = skeleton.nodes[i].parent;
    }
    root_motion
        .iter()
        .zip(travel)
        .map(|(&rm, tr)| match (rm, tr) {
            (false, _) => Motion::Bone,
            (true, true) => Motion::Travel,
            (true, false) => Motion::Controller,
        })
        .collect()
}

/// How far a clip's root may leave its first key and still be standing in place: a clip that moves the
/// root farther (a lunge, a dive, a turn) is the creature travelling, which the entity does, not the pose.
const STAY_PUT_METRES: f32 = 0.35;
/// The same for the rotation, as the cosine of half the angle (25 degrees).
const STAY_PUT_COS_HALF: f32 = 0.976;

/// Whether the keys of a root track stay within a small distance and turn of the first key.
fn root_stays_put(track: &Track) -> bool {
    if let Some(&(_, first)) = track.positions.first() {
        let far = track.positions.iter().any(|&(_, p)| {
            let d = [p[0] - first[0], p[1] - first[1], p[2] - first[2]];
            d[0] * d[0] + d[1] * d[1] + d[2] * d[2] > STAY_PUT_METRES * STAY_PUT_METRES
        });
        if far {
            return false;
        }
    }
    if let Some(&(_, first)) = track.rotations.first() {
        if track
            .rotations
            .iter()
            .any(|&(_, q)| dot4(q, first).abs() < STAY_PUT_COS_HALF)
        {
            return false;
        }
    }
    true
}

/// The local transform of a travelling node (`GOB`, `GOD`, `Root`) from its track at `t`, or None
/// when the clip moves the root away (see [`STAY_PUT_METRES`]): `bind * rest^-1 * now`, where `rest`
/// is the track's first key. The track is in the animation's own frame (the standing creature's
/// `Root` key is the bind turned by the `GOD` key, and the translation is not an offset from the bind
/// for every creature: the dog's is 0.74 m from it), so only the change from the first key is taken, put
/// on the bind. The clip's authored sway of the root then carries the body over feet that stay where
/// they are: with it the idle of `hm_uhm_basa_0` moves a foot 0 cm instead of 4.7 cm, and the great
/// bear's paws 0.4 cm instead of 20 cm. A pose at the first key is the bind.
fn travel_local(node: &SkeletonNode, track: &Track, t: f32, scale: Vec3) -> Option<Transform> {
    if !root_stays_put(track) {
        return None;
    }
    Some(travel_local_unchecked(node, track, t, scale))
}

fn travel_local_unchecked(node: &SkeletonNode, track: &Track, t: f32, scale: Vec3) -> Transform {
    let key = track.sample(t);
    let first = |keys_p: Option<Vec3>, keys_r: Option<Quat>| Transform {
        translation: mul3(keys_p.unwrap_or([0.0; 3]), scale),
        rotation: keys_r.unwrap_or(IDENTITY_QUATERNION),
        scale: [1.0; 3],
    };
    let rest = first(
        track.positions.first().map(|k| k.1),
        track.rotations.first().map(|k| k.1),
    );
    let now = first(key.position, key.rotation);
    let mut local = compose(node.bind, compose(invert(rest), now));
    local.scale = node.bind.scale;
    local
}

/// Recover the in-place motion of a gait that the generic travel check would discard.
/// The controller advances the entity. The pose keeps the root's cyclic sway and height
/// after removing the net translation and turn across the clip.
pub fn locomotion_root_pose(
    skeleton: &Skeleton,
    clip: &AnimData,
    time: f32,
    weight: f32,
) -> Option<RootPose> {
    let node = skeleton.nodes.iter().position(|node| node.name.eq_ignore_ascii_case("root"))?;
    let track = clip.track("root")?;
    if !is_travel_root(skeleton, node) || root_stays_put(track) || clip.duration <= 0.0 {
        return None;
    }
    let scale = clip.translation_scale(skeleton);
    let transform = |time| {
        let key = track.sample(time);
        Transform {
            translation: mul3(key.position.unwrap_or([0.0; 3]), scale),
            rotation: key.rotation.unwrap_or(IDENTITY_QUATERNION),
            scale: [1.0; 3],
        }
    };
    let first = transform(0.0);
    let last = transform(clip.duration);
    let phase = (time / clip.duration).clamp(0.0, 1.0);
    let reference = Transform {
        translation: lerp3(first.translation, last.translation, phase),
        rotation: quat_slerp(first.rotation, last.rotation, phase),
        ..first
    };
    let bind = skeleton.nodes[node].bind;
    let mut local = compose(bind, compose(invert(reference), transform(time)));
    local.scale = bind.scale;
    Some(RootPose { node, local, weight })
}

/// An authored cutscene clip can move its root without a separate movement spline. Unlike game
/// locomotion, that motion belongs in the scene pose, relative to the track's start offset.
pub fn cutscene_root_pose(
    skeleton: &Skeleton,
    clip: &AnimData,
    t: f32,
    start: f32,
    weight: f32,
) -> Option<RootPose> {
    let node = skeleton
        .nodes
        .iter()
        .position(|n| n.name.eq_ignore_ascii_case("root"))?;
    let track = clip.track("root")?;
    if root_stays_put(track) {
        return None;
    }
    let scale = clip.translation_scale(skeleton);
    let transform = |key: Channels| Transform {
        translation: mul3(key.position.unwrap_or([0.0; 3]), scale),
        rotation: key.rotation.unwrap_or(IDENTITY_QUATERNION),
        scale: [1.0; 3],
    };
    let bind = skeleton.nodes[node].bind;
    let mut local = compose(
        bind,
        compose(
            invert(transform(track.sample(start))),
            transform(track.sample(t)),
        ),
    );
    local.scale = bind.scale;
    Some(RootPose {
        node,
        local,
        weight,
    })
}

/// A controller node's local transform: the track's rotation, and the bind moved by how far the
/// translation key has gone from the track's first key (the nug's `SpineControl` key is 0.4 m from
/// its bind and constant, so a key is not taken as an offset; the great bear's keys swing the spine
/// by 2 to 4 cm over its feet).
fn controller_local(node: &SkeletonNode, track: &Track, t: f32, scale: Vec3) -> Transform {
    let key = track.sample(t);
    let mut translation = node.bind.translation;
    if let (Some(p), Some(&(_, p0))) = (key.position, track.positions.first()) {
        translation = add3(translation, mul3(add3(p, scale3(p0, -1.0)), scale));
    }
    let mut rotation = node.bind.rotation;
    if let (Some(q), Some(&(_, q0))) = (key.rotation, track.rotations.first()) {
        rotation = quat_mul(node.bind.rotation, quat_mul(quat_conj(q0), q));
    }
    Transform {
        translation,
        rotation,
        ..node.bind
    }
}

/// Per-bone skin matrices at time `t`, indexed by skin bone index. Each is
/// `world_anim(bone) * inverse_bind(bone)`, so a vertex is skinned by `sum(w_i * M_i * v)`.
///
/// Nodes without a track keep their bind pose, and the tree is composed from the animated local
/// transforms. Track names are matched to node names case-insensitively.
///
/// Root motion is not applied. A non-bone node above the skin bones (in the body animations,
/// `GOD` and `Root`) holds the whole character in the animation's own frame. Its track would
/// displace every bone, so it keeps its bind pose. The entity transform places the model in the
/// world instead. Other non-bone nodes, such as props and eye targets, are not in the skin chain
/// and are not applied either.
pub fn skin_palette(skeleton: &Skeleton, anim: &AnimData, t: f32) -> Vec<Mat4> {
    skin_palette_blend(skeleton, (anim, t), None, 0.0)
}

/// Per-bone skin matrices for a blend of two animations: each bone's local transform is the
/// translation and scale lerped, and the rotation slerped, between `from` and `to` by `weight`
/// (0 is `from` alone, 1 is `to` alone). With no `to`, or a zero weight, this is [`skin_palette`].
pub fn skin_palette_blend(
    skeleton: &Skeleton,
    from: (&AnimData, f32),
    to: Option<(&AnimData, f32)>,
    weight: f32,
) -> Vec<Mat4> {
    let motion = node_motion(skeleton);
    let to = to.filter(|_| weight > 0.0);
    let mut world: Vec<Mat4> = Vec::with_capacity(skeleton.nodes.len());
    for (i, node) in skeleton.nodes.iter().enumerate() {
        let a = animated_local(skeleton, node, from.0, from.1, motion[i]);
        let local = match to {
            None => a,
            Some((anim, t)) => {
                let b = animated_local(skeleton, node, anim, t, motion[i]);
                let w = weight.min(1.0);
                Transform {
                    translation: lerp3(a.translation, b.translation, w),
                    rotation: quat_slerp(a.rotation, b.rotation, w),
                    scale: lerp3(a.scale, b.scale, w),
                }
            }
        };
        let local = transform_matrix(&local);
        let m = match node.parent {
            Some(p) => mat4_mul(&world[p], &local),
            None => local,
        };
        world.push(m);
    }
    skeleton
        .bone_nodes
        .iter()
        .zip(&skeleton.inverse_bind)
        .map(|(&n, inv)| mat4_mul(&world[n], inv))
        .collect()
}

/// Per-bone skin matrices for animations stacked on each other. The first layer sets every node
/// (a node it has no track for keeps its bind pose); each later layer `(clip, t, weight)` then
/// moves the nodes it has a track for from what the layers below gave towards its own pose, by
/// `weight`, and leaves the other nodes alone. A body clip over an idle, a walk over an idle, and
/// an overlay clip that animates only some bones all work this way.
pub fn skin_palette_layers(skeleton: &Skeleton, layers: &[(&AnimData, f32, f32)]) -> Vec<Mat4> {
    skin_palette_layers_posed(skeleton, layers, None)
}

/// [`skin_palette_layers`] with a root-motion node posed by `root`, blended over the layers by its weight.
/// The root is the one node the layers leave alone (see [`root_motion_nodes`]).
pub fn skin_palette_layers_posed(
    skeleton: &Skeleton,
    layers: &[(&AnimData, f32, f32)],
    root: Option<&RootPose>,
) -> Vec<Mat4> {
    skin_palette_layers_additive(skeleton, layers, layers.len(), root)
}

/// [`skin_palette_layers_posed`] where the layers from index `additive_from` on are additive
/// overlays: their keys are offsets from the pose below, not poses. An additive layer rests at
/// the identity rotation and a zero translation (the eyelid blink `mh_o.eyelids` has exactly that
/// for 80 percent of its length, where the lid bones' own bind pose is a quarter turn and a place
/// 4 cm from the head's origin), so it is applied as `rotation = rotation * delta` and
/// `translation += delta`, each at its `weight`. Taking it as a pose, as the other layers are,
/// pulls the lid bones to the head's origin and a quarter turn off at rest, and the lids then
/// cover the eyes.
pub fn skin_palette_layers_additive(
    skeleton: &Skeleton,
    layers: &[(&AnimData, f32, f32)],
    additive_from: usize,
    root: Option<&RootPose>,
) -> Vec<Mat4> {
    let motion = node_motion(skeleton);
    // Each node's track in each layer, looked up once: a lookup hashes the bone name, and the blend
    // used to look it up twice per node and layer, every frame, for every posed creature.
    let found: Vec<Vec<Option<&Track>>> = layers
        .iter()
        .map(|&(clip, _, _)| {
            skeleton
                .nodes
                .iter()
                .map(|node| clip.track(&node.name))
                .collect()
        })
        .collect();
    skin_palette_from_tracks(skeleton, &motion, layers, &found, additive_from, root)
}

/// [`skin_palette_layers_additive`] with the tracks already found: `found[layer][node]` is the track
/// of each node in each layer (`None`: the layer has none), and `motion` is [`node_motion`].
/// The layers are sampled exactly as [`skin_palette_layers_additive`] samples them.
pub fn skin_palette_from_tracks(
    skeleton: &Skeleton,
    motion: &[Motion],
    layers: &[(&AnimData, f32, f32)],
    found: &[Vec<Option<&Track>>],
    additive_from: usize,
    root: Option<&RootPose>,
) -> Vec<Mat4> {
    skin_palette_from_tracks_with(
        skeleton,
        motion,
        layers,
        |layer, node| found[layer][node],
        additive_from,
        None,
        root,
        |_, local| local,
        &mut Vec::new(),
    )
}

/// Apply a final node-local adjustment after blending the body layers, before parent transforms.
fn skin_palette_from_tracks_with<'a>(
    skeleton: &Skeleton,
    motion: &[Motion],
    layers: &[(&AnimData, f32, f32)],
    track_at: impl Fn(usize, usize) -> Option<&'a Track>,
    additive_from: usize,
    cutscene_body_from: Option<usize>,
    root: Option<&RootPose>,
    tweak: impl Fn(usize, Transform) -> Transform,
    world: &mut Vec<Mat4>,
) -> Vec<Mat4> {
    let fallback_end = cutscene_body_from.unwrap_or(additive_from);
    // Combat reactions can be authored as offsets even though the caller supplies them
    // in the ordinary pose list. Keep them over the resolved pose like explicit overlays.
    let authored_additive = layers.iter().take(fallback_end).skip(1).any(|(clip, _, _)| clip.additive);
    let first_overlay = if authored_additive { 1 } else { additive_from.max(1) };
    world.clear();
    world.reserve(skeleton.nodes.len());
    for (i, node) in skeleton.nodes.iter().enumerate() {
        let mut local = match layers.first() {
            Some(&(clip, t, _)) => animated_from(
                node,
                track_at(0, i),
                motion[i],
                t,
                clip.translation_scale(skeleton),
            ),
            None => node.bind,
        };
        for (layer, &(clip, t, weight)) in layers.iter().enumerate().take(fallback_end).skip(1) {
            if clip.additive {
                continue;
            }
            let Some(track) = track_at(layer, i) else {
                continue;
            };
            if weight <= 0.0 || (motion[i] == Motion::Travel && !root_stays_put(track)) {
                continue;
            }
            let b = animated_from(
                node,
                Some(track),
                motion[i],
                t,
                clip.translation_scale(skeleton),
            );
            let w = weight.min(1.0);
            local = Transform {
                translation: lerp3(local.translation, b.translation, w),
                rotation: quat_slerp(local.rotation, b.rotation, w),
                scale: lerp3(local.scale, b.scale, w),
            };
        }
        if let Some(body_from) = cutscene_body_from {
            let body = body_from..additive_from;
            local = cutscene_body_channels(
                node,
                motion[i],
                local,
                layers[body.clone()].iter().enumerate().filter_map(
                    |(offset, &(clip, t, weight))| {
                        Some((
                            track_at(body.start + offset, i)?,
                            t,
                            weight,
                            clip.translation_scale(skeleton),
                        ))
                    },
                ),
            );
        }
        if motion[i] == Motion::Bone {
            for (layer, &(clip, t, weight)) in layers.iter().enumerate().skip(first_overlay) {
                if layer < additive_from && (layer >= fallback_end || !clip.additive) {
                    continue;
                }
                let Some(track) = track_at(layer, i) else {
                    continue;
                };
                if weight <= 0.0 {
                    continue;
                }
                let w = weight.min(1.0);
                let delta = track.sample(t);
                if let Some(p) = delta.position {
                    local.translation = add3(
                        local.translation,
                        scale3(mul3(p, clip.translation_scale(skeleton)), w),
                    );
                }
                if let Some(q) = delta.rotation {
                    let turn = quat_slerp(IDENTITY_QUATERNION, q, w);
                    local.rotation = if cutscene_body_from.is_some() {
                        quat_mul(turn, local.rotation)
                    } else {
                        quat_mul(local.rotation, turn)
                    };
                }
            }
        }
        if let Some(rp) = root.filter(|rp| rp.node == i && rp.weight > 0.0) {
            let w = rp.weight.min(1.0);
            local = Transform {
                translation: lerp3(local.translation, rp.local.translation, w),
                rotation: quat_slerp(local.rotation, rp.local.rotation, w),
                scale: lerp3(local.scale, rp.local.scale, w),
            };
        }
        let local = transform_matrix(&tweak(i, local));
        let m = match node.parent {
            Some(p) => mat4_mul(&world[p], &local),
            None => local,
        };
        world.push(m);
    }
    skeleton
        .bone_nodes
        .iter()
        .zip(&skeleton.inverse_bind)
        .map(|(&n, inv)| mat4_mul(&world[n], inv))
        .collect()
}

/// Retail accumulates each keyed channel separately. An unkeyed channel leaves the
/// other clips' weights alone. Only the remaining weight comes from the base pose.
fn cutscene_body_channels<'a>(
    node: &SkeletonNode,
    motion: Motion,
    base: Transform,
    tracks: impl Iterator<Item = (&'a Track, f32, f32, Vec3)>,
) -> Transform {
    fn blend_key<T: Copy>(
        result: &mut T,
        total: &mut f32,
        key: Option<T>,
        weight: f32,
        blend: impl Fn(T, T, f32) -> T,
    ) {
        if let Some(key) = key {
            *total += weight;
            *result = blend(*result, key, weight / *total);
        }
    }

    let mut result = base;
    let [mut position_weight, mut rotation_weight, mut scale_weight] = [0.0; 3];
    for (track, t, weight, scale) in tracks {
        if weight <= 0.0 || (motion == Motion::Travel && !root_stays_put(track)) {
            continue;
        }
        let local = animated_from(node, Some(track), motion, t, scale);
        let position = motion != Motion::Controller && !track.positions.is_empty();
        blend_key(
            &mut result.translation,
            &mut position_weight,
            position.then_some(local.translation),
            weight,
            lerp3,
        );
        blend_key(
            &mut result.rotation,
            &mut rotation_weight,
            (!track.rotations.is_empty()).then_some(local.rotation),
            weight,
            quat_slerp,
        );
        blend_key(
            &mut result.scale,
            &mut scale_weight,
            (!track.scales.is_empty()).then_some(local.scale),
            weight,
            lerp3,
        );
    }
    Transform {
        translation: lerp3(
            result.translation,
            base.translation,
            (1.0 - position_weight).max(0.0),
        ),
        rotation: quat_slerp(
            result.rotation,
            base.rotation,
            (1.0 - rotation_weight).max(0.0),
        ),
        scale: lerp3(result.scale, base.scale, (1.0 - scale_weight).max(0.0)),
    }
}

/// [`skin_palette_layers_additive`] with a [`SkinPlan`] for each layer, `plans[layer]` built from
/// `skeleton` and that layer's clip. The track of each node is the plan's index, so no name is looked
/// up per call. The palette is the one [`skin_palette_layers_additive`] gives for the same layers.
pub fn skin_palette_layers_planned(
    skeleton: &Skeleton,
    plans: &[&SkinPlan],
    layers: &[(&AnimData, f32, f32)],
    additive_from: usize,
    root: Option<&RootPose>,
) -> Vec<Mat4> {
    skin_palette_layers_planned_with(skeleton, plans, layers, additive_from, root, |_, local| {
        local
    })
}

/// Apply a final node-local adjustment after blending the body layers, before parent transforms.
pub fn skin_palette_layers_planned_with(
    skeleton: &Skeleton,
    plans: &[&SkinPlan],
    layers: &[(&AnimData, f32, f32)],
    additive_from: usize,
    root: Option<&RootPose>,
    tweak: impl Fn(usize, Transform) -> Transform,
) -> Vec<Mat4> {
    skin_palette_layers_in(skeleton, plans, layers, additive_from, root, tweak, &mut Vec::new())
}

/// Sample the same layers with a reusable buffer for the skeleton's world transforms.
pub fn skin_palette_layers_in(
    skeleton: &Skeleton,
    plans: &[&SkinPlan],
    layers: &[(&AnimData, f32, f32)],
    additive_from: usize,
    root: Option<&RootPose>,
    tweak: impl Fn(usize, Transform) -> Transform,
    world: &mut Vec<Mat4>,
) -> Vec<Mat4> {
    let track_at = planned_layer_tracks(skeleton, plans, layers);
    let motion = plans.first().map_or(&[][..], |plan| plan.motion());
    skin_palette_from_tracks_with(skeleton, motion, layers, track_at, additive_from, None, root, tweak, world)
}

/// Poses a CUT blend tree. The layers below `body_from` are the fallback pose.
/// From `body_from` to `additive_from`, absolute clips share the keyed channels by
/// their authored weights (DAOrigins.exe 0x544510 and 0x545020); offsets follow.
pub fn skin_palette_cutscene_planned_with(
    skeleton: &Skeleton,
    plans: &[&SkinPlan],
    layers: &[(&AnimData, f32, f32)],
    body_from: usize,
    additive_from: usize,
    root: Option<&RootPose>,
    tweak: impl Fn(usize, Transform) -> Transform,
) -> Vec<Mat4> {
    let track_at = planned_layer_tracks(skeleton, plans, layers);
    let motion = plans.first().map_or(&[][..], |plan| plan.motion());
    skin_palette_from_tracks_with(
        skeleton,
        motion,
        layers,
        track_at,
        additive_from,
        Some(body_from),
        root,
        tweak,
        &mut Vec::new(),
    )
}

fn planned_layer_tracks<'a, 'b>(
    skeleton: &Skeleton,
    plans: &'b [&SkinPlan],
    layers: &'b [(&'a AnimData, f32, f32)],
) -> impl Fn(usize, usize) -> Option<&'a Track> + use<'a, 'b> {
    assert_eq!(plans.len(), layers.len(), "one skin plan per layer");
    for (&(clip, _, _), plan) in layers.iter().zip(plans) {
        assert!(
            plan.fits(skeleton, clip),
            "skin plan was built for another skeleton or clip"
        );
    }
    move |layer, node| plans[layer].track_of_node()[node].map(|track| &layers[layer].0.tracks[track])
}

/// A root-motion node posed by a clip (see [`death_root_pose`]): the node's index in the skeleton,
/// its local transform, and the weight it is blended in with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RootPose {
    pub node: usize,
    pub local: Transform,
    pub weight: f32,
}

/// The product of two quaternions (`b` first, then `a`).
pub fn quat_mul(a: Quat, b: Quat) -> Quat {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

fn quat_conj(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}

/// `v` turned by the unit quaternion `q`.
fn quat_rotate(q: Quat, v: Vec3) -> Vec3 {
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let t = [
        2.0 * (y * v[2] - z * v[1]),
        2.0 * (z * v[0] - x * v[2]),
        2.0 * (x * v[1] - y * v[0]),
    ];
    [
        v[0] + w * t[0] + (y * t[2] - z * t[1]),
        v[1] + w * t[1] + (z * t[0] - x * t[2]),
        v[2] + w * t[2] + (x * t[1] - y * t[0]),
    ]
}

/// A transform composed as `a` after `b`: `a * b` (`b` is applied first, in `a`'s parent frame).
fn compose(a: Transform, b: Transform) -> Transform {
    let t = quat_rotate(a.rotation, b.translation);
    Transform {
        translation: [
            a.translation[0] + t[0],
            a.translation[1] + t[1],
            a.translation[2] + t[2],
        ],
        rotation: quat_mul(a.rotation, b.rotation),
        scale: [1.0; 3],
    }
}

/// The inverse of a rigid transform (scale is ignored).
fn invert(a: Transform) -> Transform {
    let inv_rot = quat_conj(a.rotation);
    let t = quat_rotate(inv_rot, a.translation);
    Transform {
        translation: [-t[0], -t[1], -t[2]],
        rotation: inv_rot,
        scale: [1.0; 3],
    }
}

/// Restore the absolute root of an in-place cutscene clip. Its starting offset can place a
/// seated actor relative to another actor or a prop, including a horizontal displacement.
pub fn cutscene_stationary_root_pose(
    skeleton: &Skeleton,
    idle: &AnimData,
    clip: &AnimData,
    t: f32,
    weight: f32,
) -> Option<RootPose> {
    if root_stays_put(clip.track("root")?) {
        death_root_pose(skeleton, idle, clip, t, weight)
    } else {
        None
    }
}

/// Restore an ambient clip's authored stationary root relative to its standing reference.
/// Travelling roots remain owned by movement and must never be applied to the pose.
pub fn stationary_root_pose(
    skeleton: &Skeleton,
    idle: &AnimData,
    clip: &AnimData,
    t: f32,
    weight: f32,
) -> Option<RootPose> {
    let root = clip.track("root")?;
    if clip.additive || !root_stays_put(root) {
        return None;
    }
    let pose = death_root_pose(skeleton, idle, clip, t, weight)?;
    // Classify from the first key so the decision cannot flicker as a loop moves.
    let first = death_root_pose(skeleton, idle, clip, 0.0, weight)?;
    let bind = skeleton.nodes[pose.node].bind;
    // Reject scene offsets, large turns and ordinary standing variations. The verified sit
    // is a small, primarily vertical displacement; these bounds intentionally limit this
    // reconstruction to similar lowered stationary poses.
    let mut parent_rotation = IDENTITY_QUATERNION;
    let mut parent = skeleton.nodes[pose.node].parent;
    while let Some(i) = parent {
        parent_rotation = quat_mul(skeleton.nodes[i].bind.rotation, parent_rotation);
        parent = skeleton.nodes[i].parent;
    }
    let delta = quat_rotate(
        parent_rotation,
        [
            first.local.translation[0] - bind.translation[0],
            first.local.translation[1] - bind.translation[1],
            first.local.translation[2] - bind.translation[2],
        ],
    );
    let dot = first
        .local
        .rotation
        .iter()
        .zip(bind.rotation)
        .map(|(a, b)| a * b)
        .sum::<f32>()
        .abs();
    (delta.iter().all(|v| v.is_finite())
        && delta[0].hypot(delta[1]) <= 0.15
        && (-0.75..=-0.05).contains(&delta[2])
        && dot >= 0.9238795)
        .then_some(pose)
}

/// The lying pose of a death, for the root-motion node `root` (the node named `root`, which the
/// clips animate and the layers leave alone). The root track of `death` at `t` is taken relative to
/// the root of `idle` at its start: the standing creature's root, which is the bind pose in the
/// port. The change `X = rest^-1 * now` is placed on the bind, `local = bind * X`, so the idle
/// (`now == rest`) is the bind exactly. Returns None when the skeleton has no `root` node or a clip
/// has no root track.
pub fn death_root_pose(
    skeleton: &Skeleton,
    idle: &AnimData,
    death: &AnimData,
    t: f32,
    weight: f32,
) -> Option<RootPose> {
    let node = skeleton
        .nodes
        .iter()
        .position(|n| n.name.eq_ignore_ascii_case("root"))?;
    let bind = skeleton.nodes[node].bind;
    let rest = idle.track("root")?.sample(0.0);
    let now = death.track("root")?.sample(t);
    let rest = Transform {
        translation: rest
            .position
            .map(|p| mul3(p, idle.translation_scale(skeleton)))
            .unwrap_or(bind.translation),
        rotation: rest.rotation.unwrap_or(bind.rotation),
        scale: [1.0; 3],
    };
    let now = Transform {
        translation: now
            .position
            .map(|p| mul3(p, death.translation_scale(skeleton)))
            .unwrap_or(rest.translation),
        rotation: now.rotation.unwrap_or(rest.rotation),
        scale: [1.0; 3],
    };
    Some(RootPose {
        node,
        local: compose(bind, compose(invert(rest), now)),
        weight,
    })
}

/// What sampling one skeleton with one clip needs, looked up once instead of per node and frame:
/// the track that drives each node, and which nodes are root motion. Build it with
/// [`SkinPlan::new`] and sample with [`skin_palette_planned`].
#[derive(Debug, Clone, PartialEq)]
pub struct SkinPlan {
    /// Index into `AnimData::tracks` of the track of each skeleton node, if it has one.
    track_of_node: Vec<Option<usize>>,
    /// How each node is posed (see [`Motion`]).
    motion: Vec<Motion>,
    /// The track count of the clip the plan was built for.
    clip_tracks: usize,
    rig_compatible: bool,
    plain: Option<Box<PlainPose>>,
}

/// Only the nodes that lead to a skin bone, in parent-first order. A constant
/// local transform still follows its parent. Tweaks and layers use the full rig.
#[derive(Debug, Clone, PartialEq)]
struct PlainPose {
    nodes: Vec<(usize, Option<usize>)>,
    constants: Vec<Mat4>,
}

impl SkinPlan {
    /// The plan for sampling `skeleton` with `clip`.
    pub fn new(skeleton: &Skeleton, clip: &AnimData) -> SkinPlan {
        let track_of_node: Vec<_> = skeleton
            .nodes
            .iter()
            .map(|node| clip.track_index(&node.name))
            .collect();
        let matched_bones = skeleton
            .nodes
            .iter()
            .zip(&track_of_node)
            .filter(|(node, track)| node.bone.is_some() && track.is_some())
            .count();
        // A broad animation must match more than the few identically named joints shared by
        // unrelated rigs. A small pose can legitimately key only eyes, hands or a single joint.
        let required = skeleton.bone_count().min(clip.tracks.len()).div_ceil(3);
        // Some scene clips key just a rig's top-level controller and have no joint channels.
        let root_only = clip.tracks.len() == 1
            && clip.tracks[0].bone.eq_ignore_ascii_case("root")
            && track_of_node.contains(&Some(0));
        SkinPlan {
            track_of_node,
            motion: node_motion(skeleton),
            clip_tracks: clip.tracks.len(),
            plain: None,
            rig_compatible: (required > 0 && matched_bones >= required) || root_only,
        }
    }

    /// Prepare the fixed rig and clip of a looping animation. Short-lived plans
    /// for facial and layered animation need neither these matrices nor this work.
    pub fn for_playback(skeleton: &Skeleton, clip: &AnimData) -> Self {
        let mut plan = Self::new(skeleton, clip);
        let mut needed = vec![false; skeleton.nodes.len()];
        for &node in &skeleton.bone_nodes {
            needed[node] = true;
        }
        for i in (0..needed.len()).rev() {
            if needed[i] {
                if let Some(parent) = skeleton.nodes[i].parent {
                    needed[parent] = true;
                }
            }
        }
        let scale = clip.translation_scale(skeleton);
        let mut constants = Vec::new();
        let mut nodes = Vec::with_capacity(skeleton.bone_count());
        for (i, node) in skeleton.nodes.iter().enumerate() {
            if !needed[i] {
                continue;
            }
            let track = plan.track_of_node[i].map(|k| &clip.tracks[k]);
            let fixed = track.is_none_or(|t| {
                (t.positions.len() <= 1 && t.rotations.len() <= 1 && t.scales.len() <= 1)
                    || (plan.motion[i] == Motion::Travel && !root_stays_put(t))
            });
            let constant = fixed.then(|| {
                let local = animated_from(node, track, plan.motion[i], 0.0, scale);
                constants.push(transform_matrix(&local));
                constants.len() - 1
            });
            nodes.push((i, constant));
        }
        plan.plain = Some(Box::new(PlainPose { nodes, constants }));
        plan
    }

    /// Whether an externally supplied scene clip matches this rig well enough to pose it.
    pub fn rig_compatible(&self) -> bool {
        self.rig_compatible
    }

    /// The track of each skeleton node, as an index into the clip's tracks (`None`: no track).
    pub fn track_of_node(&self) -> &[Option<usize>] {
        &self.track_of_node
    }

    /// How each skeleton node takes its track (see [`node_motion`]).
    pub fn motion(&self) -> &[Motion] {
        &self.motion
    }

    /// Whether this plan was built for a skeleton with `skeleton`'s node count and a clip with `clip`'s track count.
    /// A plan cached by an object's address can outlive that object, and the address can then belong to another clip.
    pub fn fits(&self, skeleton: &Skeleton, clip: &AnimData) -> bool {
        self.track_of_node.len() == skeleton.nodes.len() && self.clip_tracks == clip.tracks.len()
    }
}

/// The skin matrices of [`skin_palette`] at time `t`, written into `out`, which holds one matrix
/// per skin bone. `plan` must be built from the same `skeleton` and `clip`. `world` is scratch
/// space that the caller keeps between calls, so a call does not allocate once it has grown.
pub fn skin_palette_planned(
    skeleton: &Skeleton,
    plan: &SkinPlan,
    clip: &AnimData,
    t: f32,
    world: &mut Vec<Mat4>,
    out: &mut [Mat4],
) {
    let Some(plain) = &plan.plain else {
        return skin_palette_planned_with(skeleton, plan, clip, t, |_, local| local, world, out);
    };
    assert!(plan.fits(skeleton, clip));
    let scale = clip.translation_scale(skeleton);
    world.resize(skeleton.nodes.len(), MAT4_IDENTITY);
    for &(i, constant) in &plain.nodes {
        let node = &skeleton.nodes[i];
        let local = match constant {
            Some(index) => plain.constants[index],
            None => {
                let track = plan.track_of_node[i].map(|k| &clip.tracks[k]);
                transform_matrix(&animated_from(node, track, plan.motion[i], t, scale))
            }
        };
        world[i] = match node.parent {
            Some(p) => mat4_mul(&world[p], &local),
            None => local,
        };
    }
    write_skin_matrices(skeleton, world, out);
}

/// [`skin_palette_planned`] with a change to the local transform of each node: `tweak` gets the
/// node's index in `skeleton.nodes` and its animated local transform, and returns the one to use.
/// The facial animation uses it to move the face bones on top of the body's clip.
#[allow(clippy::too_many_arguments)]
pub fn skin_palette_planned_with(
    skeleton: &Skeleton,
    plan: &SkinPlan,
    clip: &AnimData,
    t: f32,
    mut tweak: impl FnMut(usize, Transform) -> Transform,
    world: &mut Vec<Mat4>,
    out: &mut [Mat4],
) {
    assert!(
        plan.fits(skeleton, clip),
        "skin plan was built for another skeleton or clip"
    );
    let scale = clip.translation_scale(skeleton);
    world.clear();
    for (i, node) in skeleton.nodes.iter().enumerate() {
        let track = plan.track_of_node[i].map(|k| &clip.tracks[k]);
        let local = tweak(i, animated_from(node, track, plan.motion[i], t, scale));
        let m = match node.parent {
            Some(p) => mat4_mul(&world[p], &transform_matrix(&local)),
            None => transform_matrix(&local),
        };
        world.push(m);
    }
    write_skin_matrices(skeleton, world, out);
}

fn write_skin_matrices(skeleton: &Skeleton, world: &[Mat4], out: &mut [Mat4]) {
    for (slot, (&n, inv)) in out
        .iter_mut()
        .zip(skeleton.bone_nodes.iter().zip(&skeleton.inverse_bind))
    {
        *slot = mat4_mul(&world[n], inv);
    }
}

/// The local translation of a node whose track has the translation `key` (`None`: the track has no
/// translation channel). A key is an offset from the node's bind translation, not a place: the
/// install's body clips key the knee, the elbow and the fingers at about 1e-6 and `mh_m.p` keys
/// `eyeBlink_Left` at 0 (2 mm at its blink) where the bones are 0.05 to 0.47 m from their parent, so
/// taking the key as the place drags each of them to its parent's origin (the lid bone is then
/// 5 cm from where the lid is, and a blink turns the lid about the wrong point). Pass 297.
fn local_translation(node: &SkeletonNode, key: Option<Vec3>) -> Vec3 {
    match key {
        Some(p) => add3(node.bind.translation, p),
        None => node.bind.translation,
    }
}

/// [`animated_local`] with the node's track already found (`None` when the clip has none for it).
fn animated_from(
    node: &SkeletonNode,
    track: Option<&Track>,
    motion: Motion,
    t: f32,
    scale: Vec3,
) -> Transform {
    let animated = match (track, motion) {
        (Some(track), Motion::Travel) => {
            return travel_local(node, track, t, scale).unwrap_or(node.bind);
        }
        (Some(track), Motion::Controller) => return controller_local(node, track, t, scale),
        (Some(track), Motion::Bone) => track.sample(t),
        (None, _) => Channels::default(),
    };
    Transform {
        translation: local_translation(node, animated.position.map(|p| mul3(p, scale))),
        rotation: animated.rotation.unwrap_or(node.bind.rotation),
        scale: animated.scale.unwrap_or(node.bind.scale),
    }
}

/// The local transform of a skeleton node at time `t` of `anim`: its animated channels, or its
/// bind pose for a channel the track does not animate. Root motion keeps the bind pose.
fn animated_local(
    skeleton: &Skeleton,
    node: &SkeletonNode,
    anim: &AnimData,
    t: f32,
    motion: Motion,
) -> Transform {
    animated_from(
        node,
        anim.track(&node.name),
        motion,
        t,
        anim.translation_scale(skeleton),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bone number that no node holds gets a placeholder node at the bind pose, and the bones that
    /// are held keep their nodes (the chicken's skeleton has bones 0 to 3, 5 to 7 and 9 to 16).
    #[test]
    fn a_bone_number_no_node_holds_gets_a_bind_pose_placeholder() {
        let bone = |b: usize| SkeletonNode {
            name: format!("bone{b}"),
            parent: None,
            bone: Some(b),
            crust_part: None,
            bind: Transform {
                translation: [b as f32, 0.0, 0.0],
                ..Transform::default()
            },
        };
        let mut nodes = vec![bone(0), bone(1), bone(3)];
        let bone_nodes = bone_node_slots(&mut nodes, vec![Some(0), Some(1), None, Some(2)]);
        assert_eq!(bone_nodes, vec![0, 1, 3, 2]);
        assert_eq!(nodes.len(), 4);
        let placeholder = &nodes[3];
        assert_eq!(placeholder.bone, Some(2));
        assert!(placeholder.name.is_empty());
        assert_eq!(placeholder.bind, Transform::default());
        assert!(placeholder.parent.is_none());
    }

    fn approx(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    fn approx_quat(a: Quat, b: Quat, eps: f32) -> bool {
        a.iter().zip(b.iter()).all(|(x, y)| approx(*x, *y, eps))
    }

    fn approx_mat(a: &Mat4, b: &Mat4, eps: f32) -> bool {
        a.iter().zip(b.iter()).all(|(x, y)| approx(*x, *y, eps))
    }

    fn quat_about_z(angle: f32) -> Quat {
        let (s, c) = (angle * 0.5).sin_cos();
        [0.0, 0.0, s, c]
    }

    #[test]
    fn smallest3_roundtrip() {
        let samples = [
            [0.0, 0.0, 0.0, 1.0],
            [0.1, -0.2, 0.3, 0.9],
            [0.5, 0.5, 0.5, 0.5],
            [-0.7, 0.1, 0.0, 0.7],
        ];
        for fields in [&PACKED_ROTATION_32, &PACKED_ROTATION_64] {
            for q in samples {
                let len = dot4(q, q).sqrt();
                let q = [q[0] / len, q[1] / len, q[2] / len, q[3] / len];
                let decoded = decode_smallest3(encode_smallest3(q, fields), fields);
                // The sign of the reconstructed largest component is always positive.
                let sign = if q[argmax_abs(q)] < 0.0 { -1.0 } else { 1.0 };
                let expect = [q[0] * sign, q[1] * sign, q[2] * sign, q[3] * sign];
                assert!(approx_quat(decoded, expect, 2e-3), "{q:?} -> {decoded:?}");
                assert!(approx(dot4(decoded, decoded), 1.0, 1e-5));
            }
        }
    }

    fn argmax_abs(q: Quat) -> usize {
        (0..4)
            .max_by(|&a, &b| q[a].abs().total_cmp(&q[b].abs()))
            .unwrap()
    }

    #[test]
    fn slerp_endpoints_and_midpoint() {
        let a = IDENTITY_QUATERNION;
        let b = quat_about_z(std::f32::consts::FRAC_PI_2);
        assert!(approx_quat(quat_slerp(a, b, 0.0), a, 1e-6));
        assert!(approx_quat(quat_slerp(a, b, 1.0), b, 1e-6));
        let mid = quat_slerp(a, b, 0.5);
        assert!(approx_quat(
            mid,
            quat_about_z(std::f32::consts::FRAC_PI_4),
            1e-5
        ));
    }

    #[test]
    fn slerp_takes_the_short_way() {
        let a = IDENTITY_QUATERNION;
        // The same rotation as `a`, but with the opposite sign.
        let b = [0.0, 0.0, 0.0, -1.0];
        assert!(approx_quat(
            quat_slerp(a, b, 0.5),
            IDENTITY_QUATERNION,
            1e-5
        ));
    }

    #[test]
    fn keys_hold_at_ends_and_lerp_between() {
        let track = Track {
            bone: "b".into(),
            positions: vec![(1.0, [0.0, 0.0, 0.0]), (3.0, [2.0, 4.0, -2.0])],
            ..Track::default()
        };
        let before = track.sample(0.0);
        assert_eq!(before.position, Some([0.0, 0.0, 0.0]));
        let after = track.sample(9.0);
        assert_eq!(after.position, Some([2.0, 4.0, -2.0]));
        let mid = track.sample(2.0);
        assert_eq!(mid.position, Some([1.0, 2.0, -1.0]));
        assert_eq!(mid.rotation, None);
    }

    #[test]
    fn anim_sample_defaults_and_case_insensitive_lookup() {
        let anim = AnimData {
            additive: false,
            ignore_scale: false,
            name: "a".into(),
            duration: 2.0,
            skipped: Vec::new(),
            index: TrackIndex::default(),
            tracks: vec![Track {
                bone: "UpperLip".into(),
                scales: vec![(0.0, [2.0, 2.0, 2.0])],
                ..Track::default()
            }],
        };
        let t = anim.sample("upperlip", 1.0);
        assert_eq!(t.scale, [2.0, 2.0, 2.0]);
        assert_eq!(t.translation, [0.0; 3]);
        assert_eq!(t.rotation, IDENTITY_QUATERNION);
        assert_eq!(anim.sample("missing", 1.0), Transform::default());
    }

    #[test]
    fn track_lookup_handles_long_duplicate_and_non_ascii_names() {
        let long = "Bone_".repeat(20);
        let anim = AnimData {
            additive: false,
            ignore_scale: false,
            name: "a".into(),
            duration: 1.0,
            skipped: Vec::new(),
            index: TrackIndex::default(),
            tracks: vec![
                Track {
                    bone: long.clone(),
                    ..Track::default()
                },
                Track {
                    bone: "Dup".into(),
                    ..Track::default()
                },
                Track {
                    bone: "dup".into(),
                    ..Track::default()
                },
            ],
        };
        // A name past the stack buffer takes the allocating path, and matches in either case
        assert!(std::ptr::eq(anim.track(&long).unwrap(), &anim.tracks[0]));
        assert!(std::ptr::eq(
            anim.track(&long.to_ascii_uppercase()).unwrap(),
            &anim.tracks[0]
        ));
        // Of two tracks with one name, the first is found
        assert!(std::ptr::eq(anim.track("DUP").unwrap(), &anim.tracks[1]));
        assert!(anim.track("caf\u{e9}").is_none());
        assert!(anim.track("").is_none());
    }

    #[test]
    fn cutscene_weights_reserve_missing_components_for_the_base_pose() {
        let node = SkeletonNode {
            name: "wrist".into(),
            parent: None,
            bone: Some(0),
            crust_part: None,
            bind: Transform::default(),
        };
        let angle = 1.2_f32;
        let rotation = Track {
            rotations: vec![(0.0, [0.0, 0.0, (angle / 2.0).sin(), (angle / 2.0).cos()])],
            ..Track::default()
        };
        let shift = Track {
            positions: vec![(0.0, [2.0, 0.0, 0.0])],
            ..Track::default()
        };
        let base = Transform {
            translation: [6.0, 0.0, 0.0],
            ..Transform::default()
        };
        let blended = cutscene_body_channels(
            &node,
            Motion::Bone,
            base,
            [
                (&rotation, 0.0, 0.5, UNIT_SCALE),
                (&shift, 0.0, 0.5, UNIT_SCALE),
            ]
            .into_iter(),
        );
        assert_eq!(blended.translation, [4.0, 0.0, 0.0]);
        assert!((blended.rotation[2] - (angle / 4.0).sin()).abs() < 1e-6);
    }

    #[test]
    fn layers_palette_matches_the_per_layer_lookup() {
        // The blend as it was: each node's track looked up again for every layer
        fn reference(skeleton: &Skeleton, layers: &[(&AnimData, f32, f32)]) -> Vec<Mat4> {
            let motion = node_motion(skeleton);
            let mut world: Vec<Mat4> = Vec::new();
            for (i, node) in skeleton.nodes.iter().enumerate() {
                let mut local = match layers.first() {
                    Some(&(clip, t, _)) => animated_local(skeleton, node, clip, t, motion[i]),
                    None => node.bind,
                };
                for &(clip, t, weight) in layers.iter().skip(1) {
                    if weight <= 0.0 || clip.track(&node.name).is_none() {
                        continue;
                    }
                    if motion[i] == Motion::Travel
                        && !clip.track(&node.name).is_some_and(root_stays_put)
                    {
                        continue;
                    }
                    let b = animated_local(skeleton, node, clip, t, motion[i]);
                    let w = weight.min(1.0);
                    local = Transform {
                        translation: lerp3(local.translation, b.translation, w),
                        rotation: quat_slerp(local.rotation, b.rotation, w),
                        scale: lerp3(local.scale, b.scale, w),
                    };
                }
                let local = transform_matrix(&local);
                let m = match node.parent {
                    Some(p) => mat4_mul(&world[p], &local),
                    None => local,
                };
                world.push(m);
            }
            skeleton
                .bone_nodes
                .iter()
                .zip(&skeleton.inverse_bind)
                .map(|(&n, inv)| mat4_mul(&world[n], inv))
                .collect()
        }
        let node = |name: &str, parent: Option<usize>, bone: Option<usize>| SkeletonNode {
            name: name.into(),
            parent,
            bone,
            crust_part: None,
            bind: Transform::default(),
        };
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes: vec![
                node("root", None, None),
                node("a", Some(0), Some(0)),
                node("b", Some(1), Some(1)),
                node("c", Some(0), None),
            ],
            bone_nodes: vec![1, 2],
            inverse_bind: vec![
                [
                    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0
                ];
                2
            ],
        };
        let clip1 = AnimData {
            additive: false,
            ignore_scale: false,
            name: "one".into(),
            duration: 3.0,
            skipped: Vec::new(),
            index: TrackIndex::default(),
            tracks: vec![
                Track {
                    bone: "A".into(),
                    positions: vec![(0.0, [1.0, 0.0, 0.0]), (2.0, [3.0, 0.5, 0.0])],
                    ..Track::default()
                },
                Track {
                    bone: "b".into(),
                    scales: vec![(0.0, [2.0; 3]), (3.0, [1.0; 3])],
                    ..Track::default()
                },
                Track {
                    bone: "root".into(),
                    positions: vec![(0.0, [9.0, 9.0, 9.0])],
                    ..Track::default()
                },
            ],
        };
        let clip2 = AnimData {
            additive: false,
            ignore_scale: false,
            name: "two".into(),
            duration: 1.0,
            skipped: Vec::new(),
            index: TrackIndex::default(),
            tracks: vec![
                Track {
                    bone: "B".into(),
                    positions: vec![(0.0, [0.0, 1.0, 0.0])],
                    ..Track::default()
                },
                Track {
                    bone: "C".into(),
                    scales: vec![(0.0, [5.0; 3])],
                    ..Track::default()
                },
            ],
        };
        let layers = [
            (&clip1, 0.7, 1.0),
            (&clip2, 1.3, 0.6),
            (&clip1, 0.4, 0.0),
            (&clip2, 0.9, 2.0),
        ];
        assert_eq!(
            skin_palette_layers(&skeleton, &layers),
            reference(&skeleton, &layers)
        );
        assert_eq!(
            skin_palette_layers(&skeleton, &layers[..1]),
            reference(&skeleton, &layers[..1])
        );
        assert_eq!(
            skin_palette_layers(&skeleton, &[]),
            reference(&skeleton, &[])
        );
    }

    #[test]
    fn transform_matrix_matches_hand_built_trs() {
        let t = Transform {
            translation: [1.0, 2.0, 3.0],
            rotation: quat_about_z(std::f32::consts::FRAC_PI_2),
            scale: [2.0, 2.0, 2.0],
        };
        let m = transform_matrix(&t);
        // Column 0 is the rotated x axis times 2: (0, 2, 0).
        assert!(approx(m[0], 0.0, 1e-6) && approx(m[1], 2.0, 1e-5) && approx(m[2], 0.0, 1e-6));
        // Translation is the last column.
        assert_eq!(&m[12..15], &[1.0, 2.0, 3.0]);
        assert_eq!(m[15], 1.0);
    }

    #[test]
    fn inverse_roundtrips_to_identity() {
        let t = Transform {
            translation: [0.3, -1.0, 4.0],
            rotation: quat_about_z(0.7),
            scale: [1.5, 1.5, 1.5],
        };
        let m = transform_matrix(&t);
        let inv = mat4_inverse(&m).expect("invertible");
        assert!(approx_mat(&mat4_mul(&m, &inv), &MAT4_IDENTITY, 1e-4));
        assert!(mat4_inverse(&[0.0; 16]).is_none());
    }

    /// Pass 293: a head morph moves the face bones and reshapes the mesh to the moved bones. The
    /// inverse binds must follow the bones, or the mesh is moved a second time at rest and a lid turns
    /// about its old pivot. A point on the arm (bone 1, at (1, 0, 0)) is moved with it to (1, 0.5, 0): at
    /// rest the moved skeleton leaves it where the morph put it, and a quarter turn takes it about the
    /// moved pivot.
    #[test]
    fn a_skeleton_with_moved_bones_turns_the_mesh_about_the_moved_pivot() {
        let node = |name: &str, parent: Option<usize>, bone: usize, x: f32| SkeletonNode {
            name: name.into(),
            parent,
            bone: Some(bone),
            crust_part: None,
            bind: Transform {
                translation: [x, 0.0, 0.0],
                ..Transform::default()
            },
        };
        let nodes = vec![node("root", None, 0, 0.0), node("Arm", Some(0), 1, 1.0)];
        let inverse = |nodes: &[SkeletonNode]| -> Vec<Mat4> {
            nodes
                .iter()
                .map(|n| mat4_inverse(&transform_matrix(&n.bind)).unwrap())
                .collect()
        };
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            inverse_bind: inverse(&nodes),
            nodes,
            bone_nodes: vec![0, 1],
        };
        let moved = skeleton.with_bind_offsets(&[("arm".to_string(), [0.0, 0.5, 0.0])]);
        // The arm's bind moved, the root's did not
        assert_eq!(moved.nodes[1].bind.translation, [1.0, 0.5, 0.0]);
        assert_eq!(moved.nodes[0].bind.translation, [0.0; 3]);
        // The inverse bind is the inverse of the moved bind
        assert!(approx_mat(
            &mat4_mul(
                &transform_matrix(&moved.nodes[1].bind),
                &moved.inverse_bind[1]
            ),
            &MAT4_IDENTITY,
            1e-5
        ));
        // At rest nothing moves a vertex: a mesh already at the moved place stays there
        let rest = AnimData {
            additive: false,
            ignore_scale: false,
            name: "rest".into(),
            duration: 1.0,
            tracks: Vec::new(),
            skipped: Vec::new(),
            index: TrackIndex::default(),
        };
        let palette = skin_palette(&moved, &rest, 0.0);
        assert!(approx_mat(&palette[1], &MAT4_IDENTITY, 1e-5));
        // A quarter turn about z of the arm (a track on its own node): the point 1 unit along x from
        // the moved pivot (1, 0.5, 0) goes to the pivot plus (0, 1, 0)
        let bend = AnimData {
            additive: false,
            ignore_scale: false,
            name: "bend".into(),
            duration: 1.0,
            tracks: vec![Track {
                bone: "Arm".into(),
                positions: vec![(0.0, [0.0, 0.0, 0.0])],
                rotations: vec![(0.0, quat_about_z(std::f32::consts::FRAC_PI_2))],
                scales: Vec::new(),
            }],
            skipped: Vec::new(),
            index: TrackIndex::default(),
        };
        let at = |palette: &Mat4, p: [f32; 3]| -> [f32; 3] {
            std::array::from_fn(|r| {
                palette[r] * p[0] + palette[4 + r] * p[1] + palette[8 + r] * p[2] + palette[12 + r]
            })
        };
        let turned = skin_palette(&moved, &bend, 0.0);
        let p = at(&turned[1], [2.0, 0.5, 0.0]);
        assert!(
            approx(p[0], 1.0, 1e-5) && approx(p[1], 1.5, 1e-5),
            "turned about the moved pivot: {p:?}"
        );
        // With the old inverse binds the same turn is about the old pivot (1, 0, 0): the point lands
        // 0.5 off to the side, which is what a head with only its vertices applied did
        let mut old = moved.clone();
        old.inverse_bind = skeleton.inverse_bind.clone();
        let wrong = skin_palette(&old, &bend, 0.0);
        let q = at(&wrong[1], [2.0, 0.5, 0.0]);
        assert!(
            (q[0] - 1.0).abs() > 0.4 || (q[1] - 1.5).abs() > 0.4,
            "old binds: {q:?}"
        );
    }

    /// A head and a lid bone 0.08 up its y axis, and a clip that keys the lid bone with a translation of
    /// zero and its bind rotation, as the install's idle `mh_m.p` does. A translation key is an offset from the
    /// bind: at rest the lid bone stays where it is, and a vertex does not move. (Taken as a place the key drags
    /// the lid bone to the head's origin, 8 cm away.)
    fn lid_skeleton() -> Skeleton {
        let node = |name: &str, parent: Option<usize>, bone: usize, t: Vec3| SkeletonNode {
            name: name.into(),
            parent,
            bone: Some(bone),
            crust_part: None,
            bind: Transform {
                translation: t,
                ..Transform::default()
            },
        };
        let nodes = vec![
            node("Head", None, 0, [0.0; 3]),
            node("eyeBlink_Left", Some(0), 1, [0.03, 0.08, 0.0]),
        ];
        let inverse_bind = vec![
            mat4_inverse(&transform_matrix(&nodes[0].bind)).unwrap(),
            mat4_inverse(&mat4_mul(
                &transform_matrix(&nodes[0].bind),
                &transform_matrix(&nodes[1].bind),
            ))
            .unwrap(),
        ];
        Skeleton {
            animation_scale: [1.0; 3],
            inverse_bind,
            nodes,
            bone_nodes: vec![0, 1],
        }
    }

    fn lid_idle() -> AnimData {
        AnimData {
            additive: false,
            ignore_scale: false,
            name: "idle".into(),
            duration: 1.0,
            tracks: vec![Track {
                bone: "eyeBlink_Left".into(),
                positions: vec![(0.0, [0.0; 3]), (1.0, [0.0; 3])],
                rotations: vec![(0.0, IDENTITY_QUATERNION), (1.0, IDENTITY_QUATERNION)],
                scales: Vec::new(),
            }],
            skipped: Vec::new(),
            index: TrackIndex::default(),
        }
    }

    #[test]
    fn an_authored_additive_reaction_preserves_the_base_pose() {
        let skeleton = lid_skeleton();
        let mut stance = lid_idle();
        stance.tracks[0].rotations = vec![(0.0, [0.0, 0.0, 0.70710677, 0.70710677])];
        let mut reaction = lid_idle();
        reaction.additive = true;
        let idle = skin_palette(&skeleton, &stance, 0.0);
        let sample = |clip: &AnimData| {
            skin_palette_layers_additive(
                &skeleton,
                &[(&stance, 0.0, 1.0), (clip, 0.0, 1.0)],
                2,
                None,
            )
        };
        assert_eq!(sample(&reaction), idle);
        reaction.tracks[0].positions = vec![(0.0, [0.0, 0.05, 0.0])];
        let hit = sample(&reaction);
        assert_eq!(&hit[1][..12], &idle[1][..12]);
        assert!((hit[1][13] - idle[1][13] - 0.05).abs() < 1e-5);
    }

    #[test]
    fn appearance_scale_changes_only_animation_translation_and_can_be_ignored_per_clip() {
        let mut skeleton = lid_skeleton();
        skeleton.animation_scale = [0.5, 0.75, 1.5];
        let idle = lid_idle();
        let mut movement = lid_idle();
        movement.tracks[0].positions = vec![(0.0, [0.4, 0.8, 0.2])];
        for (ignore, expected) in [(false, [0.2, 0.6, 0.3]), (true, [0.4, 0.8, 0.2])] {
            movement.ignore_scale = ignore;
            let plan = SkinPlan::new(&skeleton, &movement);
            let mut planned = vec![[0.0; 16]; 2];
            skin_palette_planned(
                &skeleton,
                &plan,
                &movement,
                0.0,
                &mut Vec::new(),
                &mut planned,
            );
            for palette in [
                planned,
                skin_palette(&skeleton, &movement, 0.0),
                skin_palette_layers_additive(
                    &skeleton,
                    &[(&idle, 0.0, 1.0), (&movement, 0.0, 1.0)],
                    1,
                    None,
                ),
                skin_palette_layers_additive(
                    &skeleton,
                    &[(&idle, 0.0, 1.0), (&movement, 0.0, 1.0)],
                    2,
                    None,
                ),
            ] {
                for axis in 0..3 {
                    assert!(approx(palette[1][12 + axis], expected[axis], 1e-5));
                    assert!(approx(palette[1][5 * axis], 1.0, 1e-5));
                }
            }
        }
    }

    #[test]
    fn a_translation_key_is_an_offset_from_the_bind() {
        let skeleton = lid_skeleton();
        let palette = skin_palette(&skeleton, &lid_idle(), 0.5);
        assert!(
            approx_mat(&palette[1], &MAT4_IDENTITY, 1e-5),
            "a key of zero leaves the lid bone where it is: {:?}",
            &palette[1][12..15]
        );
        // A key of 2 mm moves the bone 2 mm from its bind
        let mut clip = lid_idle();
        clip.tracks[0].positions = vec![(0.0, [0.0, -0.002, 0.0])];
        let palette = skin_palette(&skeleton, &clip, 0.0);
        assert!(
            approx(palette[1][13], -0.002, 1e-6),
            "{:?}",
            &palette[1][12..15]
        );
    }

    /// A vertex on the upper lid's edge, 15 mm in front of the lid's pivot (the eye centre) and 3 mm above it,
    /// hangs 70 percent on the lid bone and 30 on the head. Under the idle that keys the lid at zero it stays
    /// where it is; at the peak of a blink (the lid bone turned 43 degrees, the sign that takes the edge down) it
    /// lies below the eye's centre line, so the lid covers the eye.
    #[test]
    fn a_lid_edge_vertex_at_the_blink_peak_covers_the_eye() {
        let skeleton = lid_skeleton();
        let idle = lid_idle();
        let angle = -43.0f32.to_radians();
        let (s, c) = (angle * 0.5).sin_cos();
        let blink = AnimData {
            additive: false,
            ignore_scale: false,
            name: "blink".into(),
            duration: 1.0,
            tracks: vec![Track {
                bone: "eyeBlink_Left".into(),
                positions: vec![(0.0, [0.0; 3]), (1.0, [0.0; 3])],
                rotations: vec![(0.0, IDENTITY_QUATERNION), (0.5, [s, 0.0, 0.0, c])],
                scales: Vec::new(),
            }],
            skipped: Vec::new(),
            index: TrackIndex::default(),
        };
        let pivot = [0.03, 0.08, 0.0];
        let vertex = [pivot[0], pivot[1] + 0.015, pivot[2] + 0.003];
        let skin = |palette: &[Mat4]| -> [f32; 3] {
            let at = |m: &Mat4| -> [f32; 3] {
                std::array::from_fn(|r| {
                    m[r] * vertex[0] + m[4 + r] * vertex[1] + m[8 + r] * vertex[2] + m[12 + r]
                })
            };
            let (lid, head) = (at(&palette[1]), at(&palette[0]));
            std::array::from_fn(|a| 0.7 * lid[a] + 0.3 * head[a])
        };
        let rest = skin(&skin_palette_layers_additive(
            &skeleton,
            &[(&idle, 0.5, 1.0)],
            1,
            None,
        ));
        assert!(
            (0..3).all(|a| approx(rest[a], vertex[a], 1e-5)),
            "at rest the vertex stays: {rest:?}"
        );
        let peak = skin(&skin_palette_layers_additive(
            &skeleton,
            &[(&idle, 0.5, 1.0), (&blink, 0.5, 1.0)],
            1,
            None,
        ));
        assert!(
            peak[2] < pivot[2],
            "the lid edge is below the eye's centre line at the peak: {peak:?}"
        );
        // and it stays outside the eyeball (13.5 mm), so the lid is in front of the eye, not inside it
        let from_pivot = ((peak[1] - pivot[1]).powi(2) + (peak[2] - pivot[2]).powi(2)).sqrt();
        assert!(from_pivot > 0.0135, "{from_pivot}");
    }

    /// A two-bone chain: root at the origin, child 1 unit up the x axis. The skin palette of
    /// the rest pose is the identity. A rotated child gives the expected palette.
    #[test]
    fn skin_palette_rest_is_identity_and_rotation_is_applied() {
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes: vec![
                SkeletonNode {
                    name: "root".into(),
                    parent: None,
                    bone: Some(0),
                    crust_part: None,
                    bind: Transform::default(),
                },
                SkeletonNode {
                    name: "arm".into(),
                    parent: Some(0),
                    bone: Some(1),
                    crust_part: None,
                    bind: Transform {
                        translation: [1.0, 0.0, 0.0],
                        ..Transform::default()
                    },
                },
            ],
            bone_nodes: vec![0, 1],
            inverse_bind: vec![
                mat4_inverse(&transform_matrix(&Transform::default())).unwrap(),
                mat4_inverse(&transform_matrix(&Transform {
                    translation: [1.0, 0.0, 0.0],
                    ..Transform::default()
                }))
                .unwrap(),
            ],
        };

        let rest = AnimData {
            additive: false,
            ignore_scale: false,
            name: "rest".into(),
            duration: 1.0,
            tracks: Vec::new(),
            skipped: Vec::new(),
            index: TrackIndex::default(),
        };
        let palette = skin_palette(&skeleton, &rest, 0.0);
        assert_eq!(palette.len(), 2);
        assert!(approx_mat(&palette[0], &MAT4_IDENTITY, 1e-5));
        assert!(approx_mat(&palette[1], &MAT4_IDENTITY, 1e-5));

        // Rotate the arm 90 degrees about z at the bone's pivot. A point on the arm, at
        // (2, 0, 0), should move to (1, 1, 0) in model space.
        let bend = AnimData {
            additive: false,
            ignore_scale: false,
            name: "bend".into(),
            duration: 1.0,
            skipped: Vec::new(),
            index: TrackIndex::default(),
            tracks: vec![Track {
                bone: "arm".into(),
                rotations: vec![(0.0, quat_about_z(std::f32::consts::FRAC_PI_2))],
                ..Track::default()
            }],
        };
        let palette = skin_palette(&skeleton, &bend, 0.0);
        // Bone 1 is relative to its pivot at (1, 0, 0). Apply to a point with the offset: the
        // matrix maps (2, 0, 0) to (1, 1, 0).
        let p = [2.0f32, 0.0, 0.0, 1.0];
        let m = &palette[1];
        let out: Vec<f32> = (0..3)
            .map(|r| (0..4).map(|c| m[c * 4 + r] * p[c]).sum())
            .collect();
        assert!(approx(out[0], 1.0, 1e-5), "{out:?}");
        assert!(approx(out[1], 1.0, 1e-5), "{out:?}");
        assert!(approx(out[2], 0.0, 1e-5), "{out:?}");
    }

    /// The planned sampler gives the same matrices as [`skin_palette`], and reuses its scratch.
    #[test]
    fn planned_palette_matches_skin_palette() {
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes: vec![
                SkeletonNode {
                    name: "root".into(),
                    parent: None,
                    bone: Some(0),
                    crust_part: None,
                    bind: Transform::default(),
                },
                SkeletonNode {
                    name: "ARM".into(),
                    parent: Some(0),
                    bone: Some(1),
                    crust_part: None,
                    bind: Transform {
                        translation: [1.0, 0.0, 0.0],
                        ..Transform::default()
                    },
                },
            ],
            bone_nodes: vec![0, 1],
            inverse_bind: vec![
                mat4_inverse(&transform_matrix(&Transform::default())).unwrap(),
                mat4_inverse(&transform_matrix(&Transform {
                    translation: [1.0, 0.0, 0.0],
                    ..Transform::default()
                }))
                .unwrap(),
            ],
        };
        let clip = AnimData {
            additive: false,
            ignore_scale: false,
            name: "bend".into(),
            duration: 1.0,
            skipped: Vec::new(),
            index: TrackIndex::default(),
            tracks: vec![Track {
                bone: "arm".into(),
                rotations: vec![
                    (0.0, quat_about_z(0.0)),
                    (1.0, quat_about_z(std::f32::consts::FRAC_PI_2)),
                ],
                ..Track::default()
            }],
        };
        let plan = SkinPlan::new(&skeleton, &clip);
        let playback = SkinPlan::for_playback(&skeleton, &clip);
        let mut world = Vec::new();
        let mut out = vec![MAT4_IDENTITY; 2];
        for t in [0.0, 0.3, 0.9] {
            skin_palette_planned(&skeleton, &plan, &clip, t, &mut world, &mut out);
            let full = out.clone();
            skin_palette_planned(&skeleton, &playback, &clip, t, &mut world, &mut out);
            assert_eq!(full, out);
            let expected = skin_palette(&skeleton, &clip, t);
            for (a, b) in out.iter().zip(&expected) {
                assert!(approx_mat(a, b, 1e-6), "t={t}: {a:?} != {b:?}");
            }
        }
    }

    /// A track on a non-bone node above the bones is root motion, and is not applied. A track on
    /// a bone is.
    #[test]
    fn root_motion_above_bones_is_not_applied() {
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes: vec![
                SkeletonNode {
                    name: "GOD".into(),
                    parent: None,
                    bone: None,
                    crust_part: None,
                    bind: Transform::default(),
                },
                SkeletonNode {
                    name: "bone".into(),
                    parent: Some(0),
                    bone: Some(0),
                    crust_part: None,
                    bind: Transform {
                        translation: [1.0, 0.0, 0.0],
                        ..Transform::default()
                    },
                },
            ],
            bone_nodes: vec![1],
            inverse_bind: vec![mat4_inverse(&transform_matrix(&Transform {
                translation: [1.0, 0.0, 0.0],
                ..Transform::default()
            }))
            .unwrap()],
        };
        let spin = |bone: &str| AnimData {
            additive: false,
            ignore_scale: false,
            name: "spin".into(),
            duration: 1.0,
            skipped: Vec::new(),
            index: TrackIndex::default(),
            tracks: vec![Track {
                bone: bone.into(),
                rotations: vec![(0.0, quat_about_z(std::f32::consts::FRAC_PI_2))],
                ..Track::default()
            }],
        };

        let root = skin_palette(&skeleton, &spin("GOD"), 0.0);
        assert!(approx_mat(&root[0], &MAT4_IDENTITY, 1e-5), "{root:?}");

        let bent = skin_palette(&skeleton, &spin("bone"), 0.0);
        assert!(!approx_mat(&bent[0], &MAT4_IDENTITY, 1e-3));
    }

    /// `GOD` (turned half a circle, as in the install), `Root` (1 m up), a controller `Ctl` under
    /// it with a bone `Spine` out along x, and a bone `Hip` also under `Root`.
    fn root_chain() -> Skeleton {
        let node = |name: &str, parent: Option<usize>, bone: Option<usize>, t: Vec3, r: Quat| {
            SkeletonNode {
                name: name.into(),
                parent,
                bone,
                crust_part: None,
                bind: Transform {
                    translation: t,
                    rotation: r,
                    scale: [1.0; 3],
                },
            }
        };
        let nodes = vec![
            node(
                "GOD",
                None,
                None,
                [0.0; 3],
                quat_about_z(std::f32::consts::PI),
            ),
            node("Root", Some(0), None, [0.0, 0.0, 1.0], quat_about_z(0.3)),
            node("Ctl", Some(1), None, [0.0, 0.5, 0.0], IDENTITY_QUATERNION),
            node(
                "Spine",
                Some(2),
                Some(0),
                [1.0, 0.0, 0.0],
                IDENTITY_QUATERNION,
            ),
            node(
                "Hip",
                Some(1),
                Some(1),
                [0.0, -0.5, 0.0],
                IDENTITY_QUATERNION,
            ),
        ];
        let mut world: Vec<Mat4> = Vec::new();
        for n in &nodes {
            let local = transform_matrix(&n.bind);
            world.push(match n.parent {
                Some(p) => mat4_mul(&world[p], &local),
                None => local,
            });
        }
        let bone_nodes = vec![3, 4];
        let inverse_bind = bone_nodes
            .iter()
            .map(|&n| mat4_inverse(&world[n]).unwrap())
            .collect();
        Skeleton {
            animation_scale: [1.0; 3],
            nodes,
            bone_nodes,
            inverse_bind,
        }
    }

    fn clip_of(tracks: Vec<Track>) -> AnimData {
        AnimData {
            additive: false,
            ignore_scale: false,
            name: "c".into(),
            duration: 1.0,
            skipped: Vec::new(),
            index: TrackIndex::default(),
            tracks,
        }
    }

    /// The root of a clip is taken by its change from the first key, put on the bind (pass 303): at
    /// the first key the pose is the bind, whatever frame the keys are in, and a later key moves the
    /// whole body by the change.
    #[test]
    fn the_root_track_moves_the_body_by_its_change_from_the_first_key() {
        let skeleton = root_chain();
        // Keys in the animation's own frame: a rotation and a place that are not the bind's
        let root = |dz: f32, turn: f32| Track {
            bone: "Root".into(),
            positions: vec![(0.0, [3.0, -4.0, 5.0]), (1.0, [3.0, -4.0, 5.0 + dz])],
            rotations: vec![(0.0, quat_about_z(1.0)), (1.0, quat_about_z(1.0 + turn))],
            ..Track::default()
        };
        let clip = clip_of(vec![root(0.2, 0.0)]);
        let at_rest = skin_palette(&skeleton, &clip, 0.0);
        for m in &at_rest {
            assert!(approx_mat(m, &MAT4_IDENTITY, 1e-5), "{m:?}");
        }
        // A rise of 0.2 in the key's frame is a rise in the body's frame (the Root's own frame)
        let later = skin_palette(&skeleton, &clip, 1.0);
        let up = |m: &Mat4| [m[12], m[13], m[14]];
        let d = up(&later[0]);
        assert!(
            (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() > 0.19
                && (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() < 0.21,
            "{d:?}"
        );
        // Every bone moves the same way: the body is carried as one
        assert!(approx_mat(&later[0], &later[1], 1e-5));
    }

    /// A clip that moves its root far (a lunge or a turn) is the creature travelling, which the
    /// entity does: the root stays at the bind.
    #[test]
    fn a_root_that_travels_is_left_at_the_bind() {
        let skeleton = root_chain();
        let lunge = Track {
            bone: "Root".into(),
            positions: vec![(0.0, [0.0; 3]), (1.0, [0.0, 3.0, 0.0])],
            ..Track::default()
        };
        let turn = Track {
            bone: "Root".into(),
            rotations: vec![
                (0.0, IDENTITY_QUATERNION),
                (1.0, quat_about_z(std::f32::consts::PI)),
            ],
            ..Track::default()
        };
        for track in [lunge, turn] {
            let pal = skin_palette(&skeleton, &clip_of(vec![track]), 1.0);
            for m in &pal {
                assert!(approx_mat(m, &MAT4_IDENTITY, 1e-5), "{m:?}");
            }
        }
    }

    /// A controller node's rotation and translation keys are changes from its first key too: a
    /// controller whose keys are far from its bind (the nug's) stands at the bind, and one that
    /// swings moves the bones below it, not the other bones.
    #[test]
    fn a_controller_swings_the_bones_below_it() {
        let skeleton = root_chain();
        let ctl = Track {
            bone: "Ctl".into(),
            positions: vec![(0.0, [0.4, 0.0, -0.1]), (1.0, [0.4, 0.0, -0.1])],
            rotations: vec![(0.0, quat_about_z(0.7)), (1.0, quat_about_z(0.7 + 0.2))],
            ..Track::default()
        };
        let clip = clip_of(vec![ctl]);
        let rest = skin_palette(&skeleton, &clip, 0.0);
        for m in &rest {
            assert!(approx_mat(m, &MAT4_IDENTITY, 1e-5), "{m:?}");
        }
        let swung = skin_palette(&skeleton, &clip, 1.0);
        assert!(!approx_mat(&swung[0], &MAT4_IDENTITY, 1e-3));
        assert!(approx_mat(&swung[1], &MAT4_IDENTITY, 1e-5));
    }

    /// A root at (0, -0.5, 1.2) turned a quarter about z, with one bone 1 m out along its x.
    fn rooted_skeleton() -> Skeleton {
        let root = Transform {
            translation: [0.0, -0.5, 1.2],
            rotation: quat_about_z(std::f32::consts::FRAC_PI_2),
            scale: [1.0; 3],
        };
        let bone = Transform {
            translation: [1.0, 0.0, 0.0],
            ..Transform::default()
        };
        let bone_world = mat4_mul(&transform_matrix(&root), &transform_matrix(&bone));
        Skeleton {
            animation_scale: [1.0; 3],
            nodes: vec![
                SkeletonNode {
                    name: "root".into(),
                    parent: None,
                    bone: None,
                    crust_part: None,
                    bind: root,
                },
                SkeletonNode {
                    name: "bone".into(),
                    parent: Some(0),
                    bone: Some(0),
                    crust_part: None,
                    bind: bone,
                },
            ],
            bone_nodes: vec![1],
            inverse_bind: vec![mat4_inverse(&bone_world).unwrap()],
        }
    }

    #[test]
    fn playback_keeps_animated_ancestors_and_tweaks_visit_unused_nodes() {
        let mut skeleton = rooted_skeleton();
        skeleton.nodes.push(SkeletonNode {
            name: "helper".into(),
            parent: Some(0),
            bone: None,
            crust_part: None,
            bind: Transform::default(),
        });
        let mut world = Vec::new();
        let mut out = [MAT4_IDENTITY];
        // Small sways follow the controller, large translations stay in place.
        for distance in [0.2, 2.0] {
            let clip = root_clip(
                1.0,
                &[
                    (0.0, [0.0; 3], IDENTITY_QUATERNION),
                    (1.0, [distance, 0.0, 0.0], IDENTITY_QUATERNION),
                ],
            );
            let plan = SkinPlan::for_playback(&skeleton, &clip);
            assert_eq!(plan.plain.as_ref().unwrap().nodes.len(), 2);
            for t in [0.0, 0.5, 1.0] {
                skin_palette_planned(&skeleton, &plan, &clip, t, &mut world, &mut out);
                let mut visited = Vec::new();
                let mut full = [MAT4_IDENTITY];
                skin_palette_planned_with(
                    &skeleton,
                    &plan,
                    &clip,
                    t,
                    |i, local| {
                        visited.push(i);
                        local
                    },
                    &mut world,
                    &mut full,
                );
                assert_eq!(visited, [0, 1, 2]);
                assert_eq!(full, out);
            }
        }
    }

    /// A clip with a root track of `keys` (time, position, rotation) and nothing else.
    fn root_clip(duration: f32, keys: &[(f32, Vec3, Quat)]) -> AnimData {
        AnimData {
            additive: false,
            ignore_scale: false,
            name: "root".into(),
            duration,
            skipped: Vec::new(),
            index: TrackIndex::default(),
            tracks: vec![Track {
                bone: "root".into(),
                positions: keys.iter().map(|&(t, p, _)| (t, p)).collect(),
                rotations: keys.iter().map(|&(t, _, q)| (t, q)).collect(),
                ..Track::default()
            }],
        }
    }

    #[test]
    fn stationary_lowered_roots_do_not_apply_travel_or_scene_offsets() {
        let sk = rooted_skeleton();
        let idle = root_clip(1.0, &[(0.0, [0.0; 3], IDENTITY_QUATERNION)]);
        let seated = root_clip(1.0, &[(0.0, [0.0, 0.0, -0.45], IDENTITY_QUATERNION)]);
        assert!(stationary_root_pose(&sk, &idle, &seated, 0.0, 1.0).is_some());
        assert!(stationary_root_pose(&sk, &idle, &idle, 0.0, 1.0).is_none());
        let walking = root_clip(
            1.0,
            &[
                (0.0, [0.0, 0.0, -0.45], IDENTITY_QUATERNION),
                (1.0, [1.0, 0.0, -0.45], IDENTITY_QUATERNION),
            ],
        );
        assert!(stationary_root_pose(&sk, &idle, &walking, 0.5, 1.0).is_none());
        let turning = root_clip(
            1.0,
            &[
                (0.0, [0.0, 0.0, -0.45], IDENTITY_QUATERNION),
                (1.0, [0.0, 0.0, -0.45], quat_about_z(1.0)),
            ],
        );
        assert!(stationary_root_pose(&sk, &idle, &turning, 0.5, 1.0).is_none());
        let scene = root_clip(1.0, &[(0.0, [2.0, 0.0, -0.45], IDENTITY_QUATERNION)]);
        assert!(stationary_root_pose(&sk, &idle, &scene, 0.0, 1.0).is_none());
    }

    #[test]
    fn cutscene_root_uses_its_authored_start_offset_as_reference() {
        let skeleton = rooted_skeleton();
        let clip = root_clip(
            2.0,
            &[
                (0.0, [0.0, 0.0, 0.0], IDENTITY_QUATERNION),
                (1.0, [1.0, 0.0, 0.0], IDENTITY_QUATERNION),
                (2.0, [2.0, 0.0, 0.0], IDENTITY_QUATERNION),
            ],
        );
        let node = skeleton
            .nodes
            .iter()
            .position(|n| n.name.eq_ignore_ascii_case("root"))
            .unwrap();
        let start = cutscene_root_pose(&skeleton, &clip, 1.0, 1.0, 1.0).unwrap();
        assert_eq!(start.local, skeleton.nodes[node].bind);
        let moved = cutscene_root_pose(&skeleton, &clip, 2.0, 1.0, 1.0).unwrap();
        let a = moved.local.translation;
        let b = start.local.translation;
        let distance =
            ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        assert!((distance - 1.0).abs() < 1e-5);
    }

    #[test]
    fn gait_keeps_cyclic_hip_motion_as_the_entity_travels() {
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes: vec![SkeletonNode {
                name: "root".to_string(),
                parent: None,
                bone: None,
                crust_part: None,
                bind: Transform::default(),
            }],
            bone_nodes: Vec::new(),
            inverse_bind: Vec::new(),
        };
        let clip = AnimData {
            name: "gait".to_string(),
            duration: 1.0,
            tracks: vec![Track {
                bone: "root".to_string(),
                positions: vec![
                    (0.0, [0.0, 0.0, 0.0]),
                    (0.5, [0.04, 0.75, 0.08]),
                    (1.0, [0.0, 1.5, 0.0]),
                ],
                rotations: vec![
                    (0.0, IDENTITY_QUATERNION),
                    (0.5, quat_about_z(0.6)),
                    (1.0, IDENTITY_QUATERNION),
                ],
                ..Track::default()
            }],
            skipped: Vec::new(),
            index: TrackIndex::default(),
            additive: false,
            ignore_scale: false,
        };
        let middle = locomotion_root_pose(&skeleton, &clip, 0.5, 1.0).unwrap();
        assert_eq!(middle.local.translation, [0.04, 0.0, 0.08]);
        assert!(approx_quat(middle.local.rotation, quat_about_z(0.6), 1e-5));
        for t in [0.0, 1.0] {
            let pose = locomotion_root_pose(&skeleton, &clip, t, 1.0).unwrap();
            assert_eq!(pose.local, Transform::default());
        }
    }

    #[test]
    fn a_death_root_at_the_standing_pose_is_the_bind() {
        let skeleton = rooted_skeleton();
        let rest = ([0.03, -3.05, -0.14], quat_about_z(0.4));
        let idle = root_clip(2.0, &[(0.0, rest.0, rest.1)]);
        let die = root_clip(
            1.0,
            &[
                (0.0, rest.0, rest.1),
                (1.0, [2.0, -2.0, -2.5], quat_about_z(1.1)),
            ],
        );
        let at_rest = death_root_pose(&skeleton, &idle, &die, 0.0, 1.0).unwrap();
        assert_eq!(at_rest.node, 0);
        assert!(approx_mat(
            &transform_matrix(&at_rest.local),
            &transform_matrix(&skeleton.nodes[0].bind),
            1e-5
        ));
        let lying = death_root_pose(&skeleton, &idle, &die, 1.0, 1.0).unwrap();
        assert!(!approx_mat(
            &transform_matrix(&lying.local),
            &transform_matrix(&skeleton.nodes[0].bind),
            1e-3
        ));
    }


    #[test]
    fn a_death_root_is_the_change_from_rest_placed_on_the_bind() {
        // local = bind * rest^-1 * now, as matrices (the quaternion algebra must agree with them)
        let skeleton = rooted_skeleton();
        let idle = root_clip(2.0, &[(0.0, [0.03, -3.05, -0.14], quat_about_z(0.4))]);
        let die = root_clip(
            1.0,
            &[
                (0.0, [0.03, -3.05, -0.14], quat_about_z(0.4)),
                (1.0, [2.68, -2.03, -2.86], quat_about_z(-0.9)),
            ],
        );
        let pose = death_root_pose(&skeleton, &idle, &die, 1.0, 0.5).unwrap();
        assert_eq!(pose.weight, 0.5);
        let bind = transform_matrix(&skeleton.nodes[0].bind);
        let rest = transform_matrix(&Transform {
            translation: [0.03, -3.05, -0.14],
            rotation: quat_about_z(0.4),
            scale: [1.0; 3],
        });
        let now = transform_matrix(&Transform {
            translation: [2.68, -2.03, -2.86],
            rotation: quat_about_z(-0.9),
            scale: [1.0; 3],
        });
        let expected = mat4_mul(&bind, &mat4_mul(&mat4_inverse(&rest).unwrap(), &now));
        assert!(approx_mat(&transform_matrix(&pose.local), &expected, 1e-4));
    }

    #[test]
    fn layers_posed_moves_the_bones_of_the_root_and_none_is_unchanged() {
        let skeleton = rooted_skeleton();
        let idle = root_clip(1.0, &[(0.0, [0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0])]);
        let die = root_clip(1.0, &[(0.0, [0.0, 0.0, -1.5], [0.0, 0.0, 0.0, 1.0])]);
        let layers = [(&idle, 0.0, 1.0)];
        assert_eq!(
            skin_palette_layers_posed(&skeleton, &layers, None),
            skin_palette_layers(&skeleton, &layers)
        );
        let pose = death_root_pose(&skeleton, &idle, &die, 0.0, 1.0).unwrap();
        let posed = skin_palette_layers_posed(&skeleton, &layers, Some(&pose));
        // The bone's palette is root_now * root_bind^-1 for a bone that has no track of its own
        let bind = transform_matrix(&skeleton.nodes[0].bind);
        let moved = mat4_mul(
            &transform_matrix(&pose.local),
            &mat4_inverse(&bind).unwrap(),
        );
        assert!(approx_mat(&posed[0], &moved, 1e-4));
        assert!(!approx_mat(
            &posed[0],
            &skin_palette_layers(&skeleton, &layers)[0],
            1e-3
        ));
    }

    #[test]
    fn channel_suffixes() {
        assert_eq!(
            split_channel("Bow_Rotation"),
            Some(("Bow", Channel::Rotation))
        );
        assert_eq!(
            split_channel("bow_translation"),
            Some(("bow", Channel::Translation))
        );
        assert_eq!(split_channel("newemitter_birthrate"), None);
    }

    #[test]
    #[ignore = "needs the Dragon Age: Origins install; set DAO_PATH"]
    fn installed_chair_loop_restores_root_but_enter_and_idle_do_not() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let ani = aurora::filetype::from_extension("ani").unwrap();
        let mmh = aurora::filetype::from_extension("mmh").unwrap();
        let sk = Skeleton::from_mmh(&rm.get("em_arm_nuda_0", mmh).unwrap()).unwrap();
        let clip = |name| AnimData::parse(&rm.get(name, ani).unwrap()).unwrap();
        let idle = clip("mh_m.p");
        let sit = clip("mh.wi_sit_lp");
        let enter = clip("mh.wi_sit_en");
        let root = stationary_root_pose(&sk, &idle, &sit, 1.0, 1.0).expect("chair loop root");
        let delta = root.local.translation[2] - sk.nodes[root.node].bind.translation[2];
        assert!((delta + 0.4516).abs() < 0.01, "{delta}");
        assert!(stationary_root_pose(&sk, &idle, &idle, 0.0, 1.0).is_none());
        assert!(stationary_root_pose(&sk, &idle, &enter, 1.0, 1.0).is_none());
    }

    #[test]
    #[ignore = "needs the Dragon Age: Origins install; set DAO_PATH"]
    fn installed_cutscene_clips_can_bypass_appearance_scaling() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let ani = aurora::filetype::from_extension("ani").unwrap();
        for (name, ignore) in [
            ("mh_m.p", false),
            ("cs_dwrfgrd.smash", true),
            ("cs_dwrfplyr.smash2", true),
        ] {
            let clip = AnimData::parse(&rm.get(name, ani).unwrap()).unwrap();
            assert_eq!(clip.ignore_scale, ignore, "{name}");
        }
    }

    /// Real-data check over every `.ani` in the install. Set `DAO_PATH` to the game directory.
    /// Prints counts and fails if any file does not parse or a decoded rotation is not a valid
    /// smallest-three quaternion.
    #[test]
    #[ignore = "needs the Dragon Age: Origins install; set DAO_PATH"]
    fn installed_animations() {
        use aurora::dao::index_dao_with_names;
        use aurora::filetype;

        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let (rm, names) = index_dao_with_names(&dir).expect("indexing the install");
        let ani = filetype::from_extension("ani").unwrap();
        let mmh = filetype::from_extension("mmh").unwrap();

        // A complete human skeleton, to match track names against.
        let skeleton_bytes = rm.get("hm_arm_dwpa_0", mmh).expect("hm_arm_dwpa_0.mmh");
        let skeleton = Skeleton::from_mmh(&skeleton_bytes).expect("skeleton");
        eprintln!(
            "skeleton hm_arm_dwpa_0: {} nodes, {} bones",
            skeleton.nodes.len(),
            skeleton.bone_count()
        );

        let mut total = 0usize;
        let mut failures: Vec<String> = Vec::new();
        let mut keys = 0usize;
        let mut tracks = 0usize;
        let mut bad_quats = 0usize;
        let mut skipped_total = 0usize;
        let mut skipped_kind3 = 0usize;
        let (mut min_d, mut max_d) = (f32::MAX, 0.0f32);
        let (mut matched, mut unmatched) = (0usize, 0usize);
        let mut unmatched_names: std::collections::BTreeMap<String, usize> = Default::default();
        let mut kinds: std::collections::BTreeMap<String, usize> = Default::default();

        for (name, _) in names.iter().filter(|(_, t)| *t == ani) {
            total += 1;
            let data = match rm.get(name, ani) {
                Ok(d) => d,
                Err(e) => {
                    failures.push(format!("{name}: read: {e}"));
                    continue;
                }
            };
            let anim = match AnimData::parse(&data) {
                Ok(a) => a,
                Err(e) => {
                    failures.push(format!("{name}: {e}"));
                    continue;
                }
            };
            min_d = min_d.min(anim.duration);
            max_d = max_d.max(anim.duration);
            skipped_total += anim.skipped.len();
            skipped_kind3 += anim
                .skipped
                .iter()
                .filter(|n| n.to_ascii_lowercase().ends_with("_rotation"))
                .count();
            for track in &anim.tracks {
                tracks += 1;
                keys += track.positions.len() + track.rotations.len() + track.scales.len();
                for (_, q) in &track.rotations {
                    let largest = q.iter().fold(0.0f32, |m, c| m.max(c.abs()));
                    let len = dot4(*q, *q).sqrt();
                    if largest < 0.5 - 1e-3 || (len - 1.0).abs() > 1e-4 {
                        bad_quats += 1;
                    }
                }
                let kind = match (track.rotations.is_empty(), track.positions.is_empty()) {
                    (false, true) => "rotation",
                    (true, false) => "translation",
                    (false, false) => "both",
                    (true, true) => "none",
                };
                *kinds.entry(kind.to_owned()).or_default() += 1;
                if skeleton
                    .nodes
                    .iter()
                    .any(|n| n.name.eq_ignore_ascii_case(&track.bone))
                {
                    matched += 1;
                } else {
                    unmatched += 1;
                    *unmatched_names.entry(track.bone.clone()).or_default() += 1;
                }
            }
        }

        eprintln!("ANI files: {total}, failed: {}", failures.len());
        eprintln!(
            "skipped tracks: {skipped_total} ({skipped_kind3} named *_rotation: kind 3 or repeated)"
        );
        eprintln!("tracks: {tracks}, keys: {keys}, track kinds: {kinds:?}");
        eprintln!("durations: min {min_d:.3}s max {max_d:.3}s");
        eprintln!("rotation keys outside smallest-three validity or not unit: {bad_quats}");
        eprintln!(
            "bone names matching the hm_arm skeleton: {matched}, unmatched: {unmatched} ({} distinct)",
            unmatched_names.len()
        );
        let mut top: Vec<_> = unmatched_names.iter().collect();
        top.sort_by(|a, b| b.1.cmp(a.1));
        for (n, c) in top.iter().take(20) {
            eprintln!("  unmatched {n}: {c}");
        }
        for f in failures.iter().take(20) {
            eprintln!("  FAIL {f}");
        }

        // The MSH blend indices of the same model must address the skin bones.
        let msh_bytes = rm
            .get("hm_arm_dwp_0", filetype::from_extension("msh").unwrap())
            .expect("hm_arm_dwp_0.msh");
        let model = crate::model_dragonage::ModelData::parse(&skeleton_bytes, Some(&msh_bytes))
            .expect("hm_arm model");
        let mut weighted = 0usize;
        let mut out_of_range = 0usize;
        for mesh in &model.meshes {
            for (w, b) in mesh
                .vertices
                .bone_weights
                .iter()
                .zip(&mesh.vertices.bone_indices)
            {
                for k in 0..4 {
                    if w[k] > 0.0 {
                        weighted += 1;
                        let index = b[k];
                        if index.fract() != 0.0
                            || index < 0.0
                            || index as usize >= skeleton.bone_count()
                        {
                            out_of_range += 1;
                        }
                    }
                }
            }
        }
        eprintln!(
            "hm_arm: {weighted} weighted influences, {out_of_range} outside 0..{}",
            skeleton.bone_count()
        );
        assert!(weighted > 0);
        assert_eq!(out_of_range, 0);

        // A human animation against the human skeleton: each bone track should find its node.
        let idle_bytes = rm.get("cs_player.idle", ani).expect("cs_player.idle.ani");
        let idle = AnimData::parse(&idle_bytes).expect("parse cs_player.idle");
        let missing: Vec<&str> = idle
            .tracks
            .iter()
            .filter(|t| {
                !skeleton
                    .nodes
                    .iter()
                    .any(|n| n.name.eq_ignore_ascii_case(&t.bone))
            })
            .map(|t| t.bone.as_str())
            .collect();
        eprintln!(
            "cs_player.idle: {} bone tracks, {} skipped, {} without a skeleton node {:?}",
            idle.tracks.len(),
            idle.skipped.len(),
            missing.len(),
            missing.iter().take(10).collect::<Vec<_>>()
        );

        // The rest pose must give identity palettes, which checks the bind-pose math.
        let empty = AnimData {
            additive: false,
            ignore_scale: false,
            name: "empty".into(),
            duration: 1.0,
            tracks: Vec::new(),
            skipped: Vec::new(),
            index: TrackIndex::default(),
        };
        for m in skin_palette(&skeleton, &empty, 0.0) {
            assert!(
                approx_mat(&m, &MAT4_IDENTITY, 1e-3),
                "rest palette is not identity: {m:?}"
            );
        }

        // Animated palettes are finite, with unit rotation columns (no scale in the MMH).
        for m in skin_palette(&skeleton, &idle, idle.duration * 0.5) {
            assert!(m.iter().all(|v| v.is_finite()));
            for c in 0..3 {
                let len = (m[c * 4] * m[c * 4]
                    + m[c * 4 + 1] * m[c * 4 + 1]
                    + m[c * 4 + 2] * m[c * 4 + 2])
                    .sqrt();
                assert!((len - 1.0).abs() < 1e-3, "column {c} has length {len}");
            }
        }

        assert!(
            failures.is_empty(),
            "{} animations failed to parse",
            failures.len()
        );
        assert_eq!(bad_quats, 0);
        assert!(min_d > 0.0);
        assert!(matched > 0);
        assert!(
            missing.is_empty(),
            "idle bones without a skeleton node: {missing:?}"
        );
    }

    /// A blend at weight zero is the first animation alone, and one at weight one is the second.
    #[test]
    fn blend_endpoints_are_the_two_animations() {
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes: vec![SkeletonNode {
                name: "bone".into(),
                parent: None,
                bone: Some(0),
                crust_part: None,
                bind: Transform::default(),
            }],
            bone_nodes: vec![0],
            inverse_bind: vec![mat4_inverse(&transform_matrix(&Transform::default())).unwrap()],
        };
        let turn = |angle: f32| AnimData {
            additive: false,
            ignore_scale: false,
            name: "turn".into(),
            duration: 1.0,
            skipped: Vec::new(),
            index: TrackIndex::default(),
            tracks: vec![Track {
                bone: "bone".into(),
                rotations: vec![(0.0, quat_about_z(angle))],
                ..Track::default()
            }],
        };
        let (a, b) = (turn(0.0), turn(std::f32::consts::FRAC_PI_2));
        let from = skin_palette(&skeleton, &a, 0.0);
        let to = skin_palette(&skeleton, &b, 0.0);
        let at_zero = skin_palette_blend(&skeleton, (&a, 0.0), Some((&b, 0.0)), 0.0);
        let at_one = skin_palette_blend(&skeleton, (&a, 0.0), Some((&b, 0.0)), 1.0);
        for (x, y) in at_zero.iter().zip(&from) {
            assert!(approx_mat(x, y, 1e-5));
        }
        for (x, y) in at_one.iter().zip(&to) {
            assert!(approx_mat(x, y, 1e-5));
        }
        let half = skin_palette_blend(&skeleton, (&a, 0.0), Some((&b, 0.0)), 0.5);
        assert!(!approx_mat(&half[0], &from[0], 1e-3) && !approx_mat(&half[0], &to[0], 1e-3));
    }

    /// A plan built for one clip does not fit another clip with a different track count, so the cache that is keyed by
    /// an address (a freed clip's address can be reused) rebuilds it instead of indexing past the tracks.
    #[test]
    fn a_skin_plan_fits_only_the_clip_it_was_built_for() {
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes: vec![SkeletonNode {
                name: "bone".into(),
                parent: None,
                bone: Some(0),
                crust_part: None,
                bind: Transform::default(),
            }],
            bone_nodes: vec![0],
            inverse_bind: vec![MAT4_IDENTITY],
        };
        let clip = |tracks: usize| AnimData {
            additive: false,
            ignore_scale: false,
            name: "clip".into(),
            duration: 1.0,
            tracks: (0..tracks)
                .map(|_| Track {
                    bone: "bone".into(),
                    ..Track::default()
                })
                .collect(),
            skipped: Vec::new(),
            index: TrackIndex::default(),
        };
        let plan = SkinPlan::new(&skeleton, &clip(112));
        assert!(plan.fits(&skeleton, &clip(112)));
        assert!(!plan.fits(&skeleton, &clip(80)));
    }
}
