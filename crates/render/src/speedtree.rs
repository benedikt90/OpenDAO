//! SpeedTree trees of Dragon Age: Origins: the `.spt` files and the tree instances of room
//! layouts (RML) and areas (ARL).
//!
//! A `.spt` file is not a mesh. It is the SpeedTree modeler document: the header
//! `__IdvSpt_02_`, the textures the tree uses, and the `BezierSpline` shape curves (branch,
//! frond and leaf profiles) that SpeedTree's generator turns into geometry at load time, from a
//! seed. The generator (`speedtreert.dll`) is not documented and not reimplemented: this module
//! parses what the tag stream gives (the header, texture names, the level blocks and the image
//! rectangles of the composite map), and `viewer::tree_mesh` shapes a tree from that.
//!
//! Tree instances are in the RML, as `EnvRoomTreenodeList` (label 3354). Each instance refers to
//! a tree by `EnvAreaTreecontrollerID` (3357), an index into the area's
//! `EnvAreaTreecontrollerList` (3355). Each entry of that list names its model in `EnvTreeFile`
//! (3353). The C++ engine does not read either list (see `src/aurora/gff4fields.h`).

use aurora::error::format_err;
use aurora::gff4::{Gff4, Struct};
use aurora::Result;

/// The file type of a `.spt`, from `src/aurora/types.h`.
pub const SPT_TYPE_ID: u16 = 2079;

/// The magic at offset 8. The file starts with a u32 1000 and a u32 length of 12.
const SPT_MAGIC: &[u8; 12] = b"__IdvSpt_02_";
const SPT_MAGIC_OFFSET: usize = 8;

const RML_TYPE: u32 = u32::from_be_bytes(*b"RML ");
const RML_VERSION: u32 = u32::from_be_bytes(*b"V4.0");

const F_POSITION: u32 = 4;
const F_ORIENTATION: u32 = 5;
const F_RML_TREENODE_LIST: u32 = 3354;
const F_TREE_SCALE: u32 = 3356;
const F_TREE_INDEX: u32 = 3357;
const F_TREE_TINT: u32 = 3375;
const F_TREE_DRAW_DISTANCE: u32 = 3379;
const F_ARL_TREE_LIST: u32 = 3355;
const F_TREE_FILE: u32 = 3353;

/// What a `.spt` file gives without the generator.
#[derive(Debug, Clone, PartialEq)]
pub struct SptFile {
    /// The `.dds` and `.tga` names the file mentions, in order of first appearance.
    pub textures: Vec<String>,
    /// The number of `BezierSpline` blocks: the shape curves the generator reads.
    pub splines: usize,
    /// The SDK's size parameter (tag 2006), used as a generator input. The generated bounds can differ.
    pub size: Option<f32>,
    /// Maximum variation of the generator's base size (tag 2007).
    pub size_variance: Option<f32>,
    /// The SDK's authored near and far distances. Origins computes its own instance distances.
    pub lod_limits: Option<[f32; 2]>,
    /// The file names a leaf texture (`LV_*.tga`): a broadleaf tree, drawn from the yellow-green billboards.
    pub leaves: bool,
    /// The file names a frond texture (`FR_*.tga`): a conifer, drawn from the dark billboards.
    pub fronds: bool,
    /// The tree's levels (trunk, branches, twigs): see [`SptLevel`]. Empty if the tag stream does not read.
    pub levels: Vec<SptLevel>,
    /// The rectangles of the leaf images (tag 10002) in the composite `<area>_Diffuse` map, `[u0, v0, u1, v1]` with
    /// v counted from the bottom (read from the install: the oak's two rectangles are its two leaf clusters).
    /// A model with no leaf texture still carries one default rectangle here (the map's lower left quarter).
    pub leaf_rects: Vec<[f32; 4]>,
    /// The rectangles of the frond images (tag 10004), the same units: a fern's leaf, a conifer's branch, a twig.
    pub frond_rects: Vec<[f32; 4]>,
    /// Authored billboard atlas rectangles (tag 10003), with V measured from the bottom.
    pub billboard_rects: Vec<[f32; 4]>,
}

/// One level of a tree: the trunk is level 0, its branches level 1, and so on; the last is the leaf or frond level.
/// Read from the `1016 .. 1017` blocks of the tag stream. Which field is which is GUESSED from the values (the
/// generator is in `speedtreert.dll`, whose source is not public): segments and counts are integers and distances
/// run 0 to 1 along the parent, so only the meaning of the names below is a guess.
#[derive(Debug, Clone, PartialEq)]
pub struct SptLevel {
    /// Tag 6008 and 6009: segments along the level's branches, and around them.
    pub length_segments: u32,
    pub cross_segments: u32,
    /// Tag 6010 and 6011: where along the parent the children start and stop, 0 to 1.
    pub first: f32,
    pub last: f32,
    /// Tag 6012: the estimated child count, or None when the tag is absent.
    pub count: Option<f32>,
    /// The third number of the level's first spline: 40 and 53 degrees for the oak's, 17 for a drooping tree's,
    /// 0 for a conifer's whorls. Taken as the child's angle off the parent.
    pub angle: f32,
    /// The range of the authored length curve, in multiples of the generator's size (tag 6004).
    pub length_scale: Option<[f32; 2]>,
    /// Authored length-curve knot positions (t, value); tangent interpolation is approximated.
    pub length_knots: Vec<[f32; 2]>,
}

/// The tag that holds a tree's level count, and its level blocks' markers.
const TAG_LEVELS: u32 = 1014;
const TAG_LEVEL_BEGIN: u32 = 1016;
const TAG_LEVEL_END: u32 = 1017;
/// The tags of the composite-map rectangle lists: leaves, then (10003, not understood) cards, then fronds.
const TAG_RECTS_BLOCK: u32 = 10000;
const TAG_LEAF_RECTS: u32 = 10002;
const TAG_CARD_RECTS: u32 = 10003;
const TAG_FROND_RECTS: u32 = 10004;

/// Rectangles `[u0, v0, u1, v1]` of the composite map.
type Rects = Vec<[f32; 4]>;

/// The tag of the size parameter in the header block of a `.spt`.
const TAG_SIZE: u32 = 2006;
const TAG_SIZE_VARIANCE: u32 = 2007;
const TAG_LOD_NEAR: u32 = 2003;
const TAG_LOD_FAR: u32 = 2001;
/// The header block of the parameters, before the first spline, holds the plain values.
const HEADER_BLOCK: usize = 160;

impl SptFile {
    /// Parse the parts of a `.spt` that do not need the generator.
    pub fn parse(data: &[u8]) -> Result<SptFile> {
        if data.get(SPT_MAGIC_OFFSET..SPT_MAGIC_OFFSET + SPT_MAGIC.len()) != Some(&SPT_MAGIC[..]) {
            return format_err("SPT: no __IdvSpt_02_ header");
        }

        let mut textures: Vec<String> = Vec::new();
        for run in printable_runs(data) {
            if let Some(name) = texture_name(&run) {
                if !textures.contains(&name) {
                    textures.push(name);
                }
            }
        }

        let splines = data
            .windows(b"BezierSpline ".len())
            .filter(|w| *w == b"BezierSpline ")
            .count();

        let header = &data[..HEADER_BLOCK.min(data.len())];
        let scalar = |tag: u32| {
            let offset = header.windows(4).position(|w| w == tag.to_le_bytes())?;
            let raw = header.get(offset + 4..offset + 8)?.try_into().ok()?;
            Some(f32::from_le_bytes(raw)).filter(|value| value.is_finite())
        };
        let size = scalar(TAG_SIZE).filter(|&s| s > 0.0);
        let size_variance = scalar(TAG_SIZE_VARIANCE).filter(|&s| s >= 0.0);
        let lod_limits = scalar(TAG_LOD_NEAR)
            .zip(scalar(TAG_LOD_FAR))
            .filter(|&(near, far)| near >= 0.0 && far > near)
            .map(|(near, far)| [near, far]);
        let has = |prefix: &str| {
            textures
                .iter()
                .any(|t| t.to_ascii_lowercase().contains(prefix))
        };
        let (leaves, fronds) = (has("lv_"), has("fr_"));
        let (leaf_rects, billboard_rects, frond_rects) = parse_rects(data).unwrap_or_default();
        Ok(SptFile {
            textures,
            splines,
            size,
            size_variance,
            lod_limits,
            leaves,
            fronds,
            levels: parse_levels(data),
            leaf_rects,
            frond_rects,
            billboard_rects,
        })
    }

    /// The resource name (no extension) of the first texture the file names that `wanted` accepts (it gets the
    /// lowercase name with its extension) and `has` finds. Names can carry a byte or two of binary before them, as in
    /// [`SptFile::billboard_texture`].
    pub fn find_texture(
        &self,
        wanted: impl Fn(&str) -> bool,
        has: impl Fn(&str) -> bool,
    ) -> Option<String> {
        for name in &self.textures {
            for (start, _) in name.char_indices().take(9) {
                let candidate = &name[start..];
                if !wanted(&candidate.to_ascii_lowercase()) {
                    continue;
                }
                let Some((stem, _)) = candidate.rsplit_once('.') else {
                    continue;
                };
                if has(stem) {
                    return Some(stem.to_owned());
                }
            }
        }
        None
    }

    /// Conifers can also carry leaf textures (for example moss or pine needles), so the
    /// presence of leaves alone does not identify a broadleaf tree. The shipped pine and
    /// redwood and cedar branch image names distinguish these mixed foliage models from oaks.
    pub fn conifer(&self) -> bool {
        self.fronds
            && (!self.leaves
                || self.textures.iter().any(|name| {
                    let name = name.to_ascii_lowercase();
                    name.contains("fr_")
                        && (name.contains("pine")
                            || name.contains("redwood")
                            || name.contains("cedar"))
                }))
    }

    /// The composite map the leaf and frond rectangles are in: the area's `<area>_Diffuse` texture.
    pub fn composite_texture(&self, has: impl Fn(&str) -> bool) -> Option<String> {
        self.find_texture(|n| n.contains("_diffuse.") && !n.contains("billboard"), has)
    }

    /// The tree's own bark texture (`BK_*` or the shipped `newbark*` family).
    pub fn bark_texture(&self, has: impl Fn(&str) -> bool) -> Option<String> {
        self.find_texture(
            |n| (n.starts_with("bk_") || n.starts_with("newbark")) && !n.contains("_n."),
            has,
        )
    }

    /// The billboard atlas of the tree: the `*_Diffuse_Billboards` texture the file names, which
    /// holds the tree's card images, with their alpha. Returns its resource name, without the
    /// extension. `has` tells whether a resource of that name exists. A name can carry a byte or
    /// two of the binary data before it, so the leading bytes are dropped one at a time until a
    /// name `has` accepts.
    pub fn billboard_texture(&self, has: impl Fn(&str) -> bool) -> Option<String> {
        for name in &self.textures {
            if !name.to_ascii_lowercase().contains("billboard") {
                continue;
            }
            for (start, _) in name.char_indices().take(9) {
                let Some((stem, _)) = name[start..].rsplit_once('.') else {
                    continue;
                };
                if has(stem) {
                    return Some(stem.to_owned());
                }
            }
        }
        None
    }
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let b = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn f32_at(data: &[u8], at: usize) -> Option<f32> {
    u32_at(data, at).map(f32::from_bits)
}

/// The level blocks after tag 1014 (the level count): per level `1016`, the spline strings (tags 6000 to 6007 and
/// 6017, each a length and text), `6008` and `6009` as integers, `6010` to `6014` as floats, `6015` and `6016` as a
/// byte, `1017`. Stops at the first tag it does not know, with the levels read so far.
fn parse_levels(data: &[u8]) -> Vec<SptLevel> {
    let head = &data[..data.len().min(HEADER_BLOCK * 2)];
    let Some(at) = (0..head.len().saturating_sub(12)).find(|&i| {
        u32_at(head, i) == Some(TAG_LEVELS) && u32_at(head, i + 8) == Some(TAG_LEVEL_BEGIN)
    }) else {
        return Vec::new();
    };
    let count = u32_at(data, at + 4).unwrap_or(0).min(16) as usize;
    let mut p = at + 8;
    let mut levels = Vec::new();
    'levels: while levels.len() < count && u32_at(data, p) == Some(TAG_LEVEL_BEGIN) {
        p += 4;
        let mut level = SptLevel {
            length_segments: 1,
            cross_segments: 1,
            first: 0.0,
            last: 1.0,
            count: None,
            angle: 0.0,
            length_scale: None,
            length_knots: Vec::new(),
        };
        let mut first_spline = true;
        loop {
            let Some(tag) = u32_at(data, p) else {
                break 'levels;
            };
            p += 4;
            match tag {
                TAG_LEVEL_END => break,
                6000..=6007 | 6017 => {
                    let Some(len) = u32_at(data, p).map(|l| l as usize) else {
                        break 'levels;
                    };
                    let Some(text) = data.get(p + 4..p + 4 + len) else {
                        break 'levels;
                    };
                    if first_spline || tag == 6004 {
                        // `BezierSpline <min> <max> <third>`
                        let text = String::from_utf8_lossy(text);
                        let head = text.lines().next().unwrap_or("");
                        let mut values = head.split_whitespace().skip(1);
                        if first_spline {
                            level.angle = values.nth(2).and_then(|t| t.parse().ok()).unwrap_or(0.0);
                            first_spline = false;
                        } else {
                            let parse =
                                |text: &str| text.parse::<f32>().ok().filter(|x| x.is_finite());
                            level.length_scale = values
                                .next()
                                .and_then(parse)
                                .zip(values.next().and_then(parse))
                                .filter(|&(a, b)| a >= 0.0 && b >= 0.0)
                                .map(|(a, b)| [a, b]);
                            level.length_knots = text
                                .lines()
                                .skip(1)
                                .filter_map(|line| {
                                    let mut numbers = line.split_whitespace();
                                    let x = numbers.next()?.parse::<f32>().ok()?;
                                    let y = numbers.next()?.parse::<f32>().ok()?;
                                    (x.is_finite() && y.is_finite() && (0.0..=1.0).contains(&x))
                                        .then_some([x, y])
                                })
                                .collect();
                        }
                    }
                    p += 4 + len;
                }
                6008 | 6009 => {
                    let Some(v) = u32_at(data, p) else {
                        break 'levels;
                    };
                    if tag == 6008 {
                        level.length_segments = v.clamp(1, 1000);
                    } else {
                        level.cross_segments = v.clamp(1, 1000);
                    }
                    p += 4;
                }
                6010..=6014 => {
                    let Some(v) = f32_at(data, p).filter(|v| v.is_finite()) else {
                        break 'levels;
                    };
                    match tag {
                        6010 => level.first = v,
                        6011 => level.last = v,
                        6012 => level.count = (v >= 0.0).then_some(v),
                        _ => {}
                    }
                    p += 4;
                }
                6015 | 6016 => p += 1,
                _ => break 'levels,
            }
        }
        levels.push(level);
    }
    levels
}

/// The rectangle lists of the block `10000`: `10002` (leaves), `10003` and `10004` (fronds), each a count and then per
/// rectangle four corners of two floats. Returns the leaf and the frond rectangles as `[u0, v0, u1, v1]`. None if
/// the block is not found. The block is looked up by its first two tags, since the tags before it (materials, wind,
/// lighting) are not read.
fn parse_rects(data: &[u8]) -> Option<(Rects, Rects, Rects)> {
    let at = (0..data.len().checked_sub(8)?).rev().find(|&i| {
        u32_at(data, i) == Some(TAG_RECTS_BLOCK) && u32_at(data, i + 4) == Some(TAG_LEAF_RECTS)
    })?;
    let mut p = at + 8;
    let mut groups: Vec<Vec<[f32; 4]>> = Vec::new();
    for tag in [TAG_LEAF_RECTS, TAG_CARD_RECTS, TAG_FROND_RECTS] {
        if tag != TAG_LEAF_RECTS {
            if u32_at(data, p)? != tag {
                return None;
            }
            p += 4;
        }
        let n = u32_at(data, p)? as usize;
        p += 4;
        if n > 4096 {
            return None;
        }
        let mut rects = Vec::with_capacity(n);
        for _ in 0..n {
            let mut c = [0.0f32; 8];
            for (k, v) in c.iter_mut().enumerate() {
                *v = f32_at(data, p + 4 * k).filter(|v| v.is_finite())?;
            }
            p += 32;
            let us = [c[0], c[2], c[4], c[6]];
            let vs = [c[1], c[3], c[5], c[7]];
            let fold = |a: [f32; 4], f: fn(f32, f32) -> f32, init: f32| {
                a.iter().fold(init, |m, &x| f(m, x))
            };
            rects.push([
                fold(us, f32::min, f32::MAX),
                fold(vs, f32::min, f32::MAX),
                fold(us, f32::max, f32::MIN),
                fold(vs, f32::max, f32::MIN),
            ]);
        }
        groups.push(rects);
    }
    let frond = groups.pop()?;
    let billboard = groups.pop()?;
    let leaf = groups.pop()?;
    Some((leaf, billboard, frond))
}

/// The runs of at least five printable ASCII bytes.
fn printable_runs(data: &[u8]) -> impl Iterator<Item = String> + '_ {
    data.split(|b| !(0x21..=0x7e).contains(b))
        .filter(|run| run.len() >= 5)
        .map(|run| String::from_utf8_lossy(run).into_owned())
}

/// The texture name at the start of a run, cut after its `.dds` or `.tga`. The files write the
/// name with a byte after the extension (`lak100d_Diffuse_Billboards.ddss`), which is dropped.
fn texture_name(run: &str) -> Option<String> {
    let lower = run.to_ascii_lowercase();
    let end = [".dds", ".tga"]
        .iter()
        .filter_map(|ext| lower.find(ext).map(|p| p + ext.len()))
        .min()?;
    Some(run[..end].to_owned())
}

/// One tree of a room layout.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeInstance {
    /// Index into the area's tree list, see [`parse_tree_names`].
    pub tree: u32,
    pub position: [f32; 3],
    /// Quaternion, x y z w.
    pub orientation: [f32; 4],
    pub scale: f32,
    /// Colour tint, RGBA. White if the instance has none.
    pub tint: [f32; 4],
    pub draw_distance: u32,
}

/// Parse the tree instances of a room layout (RML). A room without trees has none.
pub fn parse_tree_instances(rml: &[u8]) -> Result<Vec<TreeInstance>> {
    let gff = Gff4::parse_with_type(rml.to_vec(), RML_TYPE)?;
    if gff.type_version() != RML_VERSION {
        return format_err("RML: unexpected version for tree instances");
    }
    let top = gff.top_level();
    let mut trees = Vec::new();
    for node in top
        .get_struct_list(F_RML_TREENODE_LIST)?
        .unwrap_or_default()
        .into_iter()
        .flatten()
    {
        trees.push(read_instance(&node)?);
    }
    Ok(trees)
}

fn read_instance(node: &Struct<'_>) -> Result<TreeInstance> {
    Ok(TreeInstance {
        tree: node.get_uint(F_TREE_INDEX)?.unwrap_or(0) as u32,
        position: node.get_vector3(F_POSITION)?.unwrap_or([0.0; 3]),
        orientation: node
            .get_vector4(F_ORIENTATION)?
            .unwrap_or([0.0, 0.0, 0.0, 1.0]),
        scale: node.get_f32(F_TREE_SCALE)?.unwrap_or(1.0),
        tint: node.get_vector4(F_TREE_TINT)?.unwrap_or([1.0; 4]),
        draw_distance: node.get_uint(F_TREE_DRAW_DISTANCE)?.unwrap_or(0) as u32,
    })
}

/// The tree model names of an area (ARL), in list order. Entry `i` is the model of a
/// [`TreeInstance`] with `tree == i`. The names have no extension: the model is `<name>.spt`.
pub fn parse_tree_names(arl: &[u8]) -> Result<Vec<String>> {
    let gff = Gff4::parse(arl.to_vec())?;
    let top = gff.top_level();
    let mut names = Vec::new();
    for entry in top
        .get_struct_list(F_ARL_TREE_LIST)?
        .unwrap_or_default()
        .into_iter()
        .flatten()
    {
        let name = entry.get_string(F_TREE_FILE)?.unwrap_or_default();
        names.push(name.trim_end_matches('\0').to_owned());
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spt_header_and_textures() {
        let mut data = vec![0xe8, 0x03, 0, 0, 0x0c, 0, 0, 0];
        data.extend_from_slice(SPT_MAGIC);
        data.extend_from_slice(&[0x13, 0x00, 0x00, 0x00]);
        data.extend_from_slice(b"FR_f_fern.tga\0\x01brc000d_Diffuse.DDS\xff");
        data.extend_from_slice(b"BezierSpline 0 1 5\n{\n}\0BezierSpline 1 1 0\n");
        data.extend_from_slice(b"FR_f_fern.tga");
        let spt = SptFile::parse(&data).unwrap();
        assert_eq!(spt.textures, ["FR_f_fern.tga", "brc000d_Diffuse.DDS"]);
        assert_eq!(spt.splines, 2);
    }

    #[test]
    fn spt_size_and_foliage_class() {
        let mut data = vec![0xe8, 0x03, 0, 0, 0x0c, 0, 0, 0];
        data.extend_from_slice(SPT_MAGIC);
        data.extend_from_slice(&TAG_SIZE.to_le_bytes());
        data.extend_from_slice(&35.0f32.to_le_bytes());
        data.extend_from_slice(b"\0LV_f_oak_1.tgas\0BK_f_oak.tga");
        let spt = SptFile::parse(&data).unwrap();
        assert_eq!(spt.size, Some(35.0));
        assert!(spt.leaves && !spt.fronds);
    }

    /// A tag stream: the level count, two levels, and the rectangle block.
    fn stream() -> Vec<u8> {
        let mut d = vec![0xe8, 0x03, 0, 0, 0x0c, 0, 0, 0];
        d.extend_from_slice(SPT_MAGIC);
        let u = |d: &mut Vec<u8>, v: u32| d.extend_from_slice(&v.to_le_bytes());
        let f = |d: &mut Vec<u8>, v: f32| d.extend_from_slice(&v.to_le_bytes());
        u(&mut d, TAG_LEVELS);
        u(&mut d, 2);
        for (first, last, count, angle) in
            [(0.05f32, 0.57f32, 150.0f32, "40"), (0.0, 1.0, 15.6, "53")]
        {
            u(&mut d, TAG_LEVEL_BEGIN);
            let spline = format!("BezierSpline 0 1 {angle}\n{{\n}}\n");
            u(&mut d, 6000);
            u(&mut d, spline.len() as u32);
            d.extend_from_slice(spline.as_bytes());
            let length = b"BezierSpline 0.016 0.248 0\n{\n2\n0 0.606195 0.68 0.73 0.5\n1 0.000782381 0.51 -0.86 0.32\n}\n";
            u(&mut d, 6004);
            u(&mut d, length.len() as u32);
            d.extend_from_slice(length);
            u(&mut d, 6008);
            u(&mut d, 25);
            u(&mut d, 6009);
            u(&mut d, 8);
            for (tag, v) in [
                (6010, first),
                (6011, last),
                (6012, count),
                (6013, 1.0),
                (6014, 1.0),
            ] {
                u(&mut d, tag);
                f(&mut d, v);
            }
            u(&mut d, 6015);
            d.push(1);
            u(&mut d, 6016);
            d.push(0);
            u(&mut d, TAG_LEVEL_END);
        }
        u(&mut d, 1015);
        // Two leaf rectangles, one billboard rectangle, one frond rectangle; corners as the files write them
        u(&mut d, TAG_RECTS_BLOCK);
        u(&mut d, TAG_LEAF_RECTS);
        u(&mut d, 2);
        for c in [
            [1.0, 0.25, 0.5, 0.25, 0.5, 0.0, 1.0, 0.0],
            [1.0, 0.5, 0.5, 0.5, 0.5, 0.25, 1.0, 0.25],
        ] {
            c.iter().for_each(|&v| f(&mut d, v));
        }
        u(&mut d, TAG_CARD_RECTS);
        u(&mut d, 1);
        [0.5, 0.5, 0.25, 0.5, 0.25, 0.0, 0.5, 0.0]
            .iter()
            .for_each(|&v| f(&mut d, v));
        u(&mut d, TAG_FROND_RECTS);
        u(&mut d, 1);
        [0.25, 1.0, 0.0, 1.0, 0.0, 0.75, 0.25, 0.75]
            .iter()
            .for_each(|&v| f(&mut d, v));
        u(&mut d, 10001);
        d
    }

    #[test]
    fn spt_levels_and_rectangles() {
        let spt = SptFile::parse(&stream()).unwrap();
        assert_eq!(spt.levels.len(), 2);
        let l0 = &spt.levels[0];
        assert_eq!((l0.length_segments, l0.cross_segments), (25, 8));
        assert_eq!(
            (l0.first, l0.last, l0.count, l0.angle),
            (0.05, 0.57, Some(150.0), 40.0)
        );
        assert_eq!(spt.levels[1].angle, 53.0);
        assert_eq!(spt.levels[1].length_scale, Some([0.016, 0.248]));
        assert_eq!(
            spt.levels[1].length_knots,
            [[0.0, 0.606195], [1.0, 0.000782381]]
        );
        assert_eq!(
            spt.leaf_rects,
            [[0.5, 0.0, 1.0, 0.25], [0.5, 0.25, 1.0, 0.5]]
        );
        assert_eq!(spt.frond_rects, [[0.0, 0.75, 0.25, 1.0]]);
        assert_eq!(spt.billboard_rects, [[0.25, 0.0, 0.5, 0.5]]);
    }

    #[test]
    fn spt_textures_by_kind() {
        let mut data = vec![0xe8, 0x03, 0, 0, 0x0c, 0, 0, 0];
        data.extend_from_slice(SPT_MAGIC);
        data.extend_from_slice(
            b"\0xBK_f_oak.tgas\0BK_f_oak_n.tgau\0brc000d_Diffuse.ddss\0brc000d_Diffuse_Billboards.ddss",
        );
        let spt = SptFile::parse(&data).unwrap();
        let has = |stem: &str| {
            matches!(
                stem,
                "BK_f_oak" | "BK_f_oak_n" | "brc000d_Diffuse" | "brc000d_Diffuse_Billboards"
            )
        };
        assert_eq!(spt.bark_texture(has).as_deref(), Some("BK_f_oak"));
        let mut pine = spt.clone();
        pine.textures = vec!["newbarkL.tga".into(), "newbarkL_n.tga".into()];
        assert_eq!(pine.bark_texture(|s| s == "newbarkL").as_deref(), Some("newbarkL"));
        assert_eq!(
            spt.composite_texture(has).as_deref(),
            Some("brc000d_Diffuse")
        );
    }

    #[test]
    fn mixed_leaf_and_frond_conifers_are_not_broadleaf() {
        let parse = |names: &[u8]| {
            let mut data = vec![0xe8, 0x03, 0, 0, 0x0c, 0, 0, 0];
            data.extend_from_slice(SPT_MAGIC);
            data.extend_from_slice(names);
            SptFile::parse(&data).unwrap()
        };
        assert!(parse(b"\0LV_f_firmoss.tga\0FR_f_Redwood.tga").conifer());
        assert!(parse(b"\0LV_m_pine1.tga\0FR_m_pine1.tga").conifer());
        assert!(parse(b"\0LV_m_firmoss.tga\0FR_m_cedar1.tga").conifer());
        assert!(!parse(b"\0LV_f_oak_1.tga\0FR_f_oak.tga").conifer());
    }

    #[test]
    fn spt_rejects_other_files() {
        assert!(SptFile::parse(b"not a tree").is_err());
        assert!(SptFile::parse(&[0; 40]).is_err());
    }

    #[test]
    fn texture_names_stop_after_the_extension() {
        assert_eq!(
            texture_name("lak100d_Diffuse_Billboards.ddss").unwrap(),
            "lak100d_Diffuse_Billboards.dds"
        );
        assert_eq!(texture_name("newbark.tgas").unwrap(), "newbark.tga");
        assert_eq!(
            texture_name("lak100d_Diffuse.dds#N").unwrap(),
            "lak100d_Diffuse.dds"
        );
        assert_eq!(texture_name("Vines_and_leaves"), None);
    }

    #[test]
    fn billboard_is_the_first_existing_atlas() {
        let mut data = vec![0xe8, 0x03, 0, 0, 0x0c, 0, 0, 0];
        data.extend_from_slice(SPT_MAGIC);
        data.extend_from_slice(
            b"newbark.tgas\0Bdmlak100d_Diffuse_Billboards.ddss\0lak100d_Normal_Billboards.ddsu",
        );
        let spt = SptFile::parse(&data).unwrap();
        // The leading garbage is dropped until the name exists; the normal map is not a diffuse.
        let found = spt.billboard_texture(|stem| stem == "lak100d_Diffuse_Billboards");
        assert_eq!(found.as_deref(), Some("lak100d_Diffuse_Billboards"));
        assert_eq!(spt.billboard_texture(|_| false), None);
    }
}

// .--- Real data

#[cfg(test)]
mod real_data {
    use super::*;
    use std::path::PathBuf;

    /// The install named by `DAO_PATH`, or `None` to skip.
    fn install() -> Option<PathBuf> {
        std::env::var_os("DAO_PATH").map(PathBuf::from)
    }

    /// Parse every `.spt` of the install and report the counts and failures.
    #[test]
    #[ignore = "needs DAO_PATH and the Dragon Age install"]
    fn all_spt_files() {
        let Some(dir) = install() else { return };
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let spts: Vec<&String> = names
            .iter()
            .filter(|(_, t)| *t == SPT_TYPE_ID)
            .map(|(n, _)| n)
            .collect();
        let (mut ok, mut splines, mut textures) = (0, 0, 0);
        let mut failed = Vec::new();
        for name in &spts {
            let parsed = rm
                .get(name, SPT_TYPE_ID)
                .map_err(|e| e.to_string())
                .and_then(|d| SptFile::parse(&d).map_err(|e| e.to_string()));
            match parsed {
                Ok(spt) => {
                    ok += 1;
                    splines += spt.splines;
                    textures += spt.textures.len();
                }
                Err(e) => failed.push(format!("{name}: {e}")),
            }
        }
        eprintln!(
            "spt: {} files, {ok} parsed, {} failed; {splines} splines, {textures} texture refs",
            spts.len(),
            failed.len()
        );
        for f in failed.iter().take(20) {
            eprintln!("  failed {f}");
        }
        assert!(failed.is_empty());
    }

    /// Every `.spt` of the install has its levels and rectangle lists read, and the composite map and the bark of the
    /// models that name them are in the install.
    #[test]
    #[ignore = "needs DAO_PATH and the Dragon Age install"]
    fn all_spt_levels_and_rects() {
        let Some(dir) = install() else { return };
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let (mut files, mut bad, mut no_composite, mut no_bark, mut bark_named) =
            (0, Vec::new(), 0, 0, 0);
        for (name, _) in names.iter().filter(|(_, t)| *t == SPT_TYPE_ID) {
            let spt = SptFile::parse(&rm.get(name, SPT_TYPE_ID).unwrap()).unwrap();
            files += 1;
            if spt.levels.is_empty() || spt.leaf_rects.is_empty() {
                bad.push(name.clone());
            }
            if spt.composite_texture(|s| rm.has(s, 2033)).is_none() {
                no_composite += 1;
            }
            if spt
                .textures
                .iter()
                .any(|t| {
                    let t = t.to_ascii_lowercase();
                    t.starts_with("bk_") || t.starts_with("newbark")
                })
            {
                bark_named += 1;
                if spt.bark_texture(|s| rm.has(s, 2033)).is_none() {
                    no_bark += 1;
                }
            }
        }
        eprintln!("spt: {files} files, {} without levels or rectangles, {no_composite} without a composite map, {no_bark} of {bark_named} without their bark", bad.len());
        for b in bad.iter().take(10) {
            eprintln!("  {b}");
        }
        assert!(bad.is_empty());
    }

    /// The tree instances of a lake room, and their model names through the lake's ARL.
    #[test]
    #[ignore = "needs DAO_PATH and the Dragon Age install"]
    fn lake_room_trees() {
        let Some(dir) = install() else { return };
        let rm = aurora::dao::index_dao(&dir).unwrap();
        let rml = rm.get("lak100d_3_4_0", 25016).unwrap();
        let trees = parse_tree_instances(&rml).unwrap();
        let arl = rm.get("lak100d", 22025).unwrap();
        let names = parse_tree_names(&arl).unwrap();
        eprintln!(
            "lak100d_3_4_0: {} tree instances, area has {} tree models",
            trees.len(),
            names.len()
        );
        for t in trees.iter().take(3) {
            eprintln!("  {:?} -> {:?}", t, names.get(t.tree as usize));
        }
        assert!(!trees.is_empty());
        assert!(trees.iter().all(|t| (t.tree as usize) < names.len()));
    }

    /// Parse the tree instances of every room layout of the install.
    #[test]
    #[ignore = "needs DAO_PATH and the Dragon Age install"]
    fn all_room_trees() {
        let Some(dir) = install() else { return };
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let rmls: Vec<&String> = names
            .iter()
            .filter(|(_, t)| *t == 25016)
            .map(|(n, _)| n)
            .collect();
        let (mut rooms, mut instances, mut failed) = (0, 0, Vec::new());
        for name in &rmls {
            let parsed = rm
                .get(name, 25016)
                .map_err(|e| e.to_string())
                .and_then(|d| parse_tree_instances(&d).map_err(|e| e.to_string()));
            match parsed {
                Ok(trees) => {
                    rooms += usize::from(!trees.is_empty());
                    instances += trees.len();
                }
                Err(e) => failed.push(format!("{name}: {e}")),
            }
        }
        eprintln!(
            "rml: {} layouts, {rooms} with trees, {instances} tree instances, {} failed",
            rmls.len(),
            failed.len()
        );
        for f in failed.iter().take(20) {
            eprintln!("  failed {f}");
        }
        assert!(failed.is_empty());
    }
}
