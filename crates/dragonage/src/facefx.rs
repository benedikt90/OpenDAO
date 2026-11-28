//! FaceFX facial animation: the object graph of `.fxe` (one line's animation) and `.fxa` (one
//! actor: bones, face graph, phoneme map), and an evaluator from curve values to bone poses.
//!
//! Layout (read off the serialization code of `DAOrigins.exe`, see `src-rs/NOTES.md`, "FaceFX"):
//! after the header and class table comes a name table (`u32` count, then strings), then the
//! objects. A class's version is read from the class table, so objects carry no version of their
//! own. A `FxName` is a `u32` index into the name table, -1 for none. All numbers are
//! little-endian; a "string" is a `u32` length and its bytes.
//!
//! `.fxe`: `FxAnimSet` { name, name, `FxAnimGroup` { name, u32, array of `FxAnim` } }.
//! `.fxa`: `FxActor` { u32, name, master bones, compiled face graph, phoneme map, name list }.

use aurora::{Error, Result};

use crate::vfx::FaceFxFile;

/// One key of an animation curve: a cubic Hermite control point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnimKey {
    pub time: f32,
    pub value: f32,
    pub slope_in: f32,
    pub slope_out: f32,
}

/// One curve of an animation: the value of the face graph node `name` over time.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimCurve {
    pub name: String,
    /// The `FxAnimCurve` field at +0x1c, 0 in every file of the install.
    pub flags: u32,
    pub keys: Vec<AnimKey>,
}

impl AnimCurve {
    /// The curve at `t`: held before the first and after the last key, cubic Hermite between
    /// keys (the slopes are per second). The Hermite form is the usual FaceFX one and is not
    /// checked against the binary's evaluation.
    pub fn value_at(&self, t: f32) -> f32 {
        let Some(first) = self.keys.first() else {
            return 0.0;
        };
        if t <= first.time {
            return first.value;
        }
        let last = self.keys[self.keys.len() - 1];
        if t >= last.time {
            return last.value;
        }
        let i = self.keys.partition_point(|k| k.time <= t) - 1;
        let (a, b) = (self.keys[i], self.keys[i + 1]);
        let dt = b.time - a.time;
        if dt <= 0.0 {
            return b.value;
        }
        let s = (t - a.time) / dt;
        let (s2, s3) = (s * s, s * s * s);
        let m0 = a.slope_out * dt;
        let m1 = b.slope_in * dt;
        (2.0 * s3 - 3.0 * s2 + 1.0) * a.value
            + (s3 - 2.0 * s2 + s) * m0
            + (-2.0 * s3 + 3.0 * s2) * b.value
            + (s3 - s2) * m1
    }
}

/// One animation (`FxAnim`): the curves of a voice line.
#[derive(Debug, Clone, PartialEq)]
pub struct Anim {
    pub name: String,
    pub curves: Vec<AnimCurve>,
    /// The two floats after the keys (0.16 and 0.22 in `100014_f`); read as blend in and out
    /// times, which is a guess from their size.
    pub blend_in: f32,
    pub blend_out: f32,
    /// `FxAnimBoneWeight` list: bone name and weight. Empty in the install.
    pub bone_weights: Vec<(String, f32)>,
    /// The two strings after the bone weights (empty in the install).
    pub strings: [String; 2],
    /// The trailing `u32` of version 3 and later, -1 in the install.
    pub tail: u32,
}

impl Anim {
    /// The last key time of any curve.
    pub fn duration(&self) -> f32 {
        self.curves
            .iter()
            .filter_map(|c| c.keys.last())
            .map(|k| k.time)
            .fold(0.0, f32::max)
    }

    /// The curve called `name`.
    pub fn curve(&self, name: &str) -> Option<&AnimCurve> {
        self.curves.iter().find(|c| c.name == name)
    }
}

/// The contents of an `.fxe`.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimSet {
    /// Name of the set, the file's resref.
    pub name: String,
    /// The `FxName` after the set's name; equals the set's name in the install.
    pub second_name: String,
    /// Name of the `FxAnimGroup`: the actor this animation is for (`humanmale`, a `.fxa`).
    pub group: String,
    /// The `u32` after the group's name, 0 in the install.
    pub group_flags: u32,
    pub anims: Vec<Anim>,
}

/// A bone with a pose: translation, rotation (x, y, z, w quaternion as stored: w first, see
/// [`BonePose::rot`]) and scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BonePose {
    pub pos: [f32; 3],
    /// Stored as four floats `[w, x, y, z]`: the reference rotation of `default_brow_left` is
    /// `[0.707, -0.707, 0, 0]`. The order is inferred from the poses with a single non-zero axis.
    pub rot: [f32; 4],
    pub scale: [f32; 3],
}

/// The pose a face graph node gives a bone when it is at 1.
#[derive(Debug, Clone, PartialEq)]
pub struct NodePose {
    /// Index into [`FaceGraph::nodes`].
    pub node: u32,
    pub name: String,
    pub pose: BonePose,
}

/// A bone of the actor's master bone list.
#[derive(Debug, Clone, PartialEq)]
pub struct FaceBone {
    /// Name such as `default_jawBone`: the bone of the head model is the part after `default_`.
    pub name: String,
    pub reference: BonePose,
    /// The four floats after the reference pose (the inverse of its rotation).
    pub inverse_rot: [f32; 4],
    pub flags: u32,
    pub weight: f32,
    pub poses: Vec<NodePose>,
}

impl FaceBone {
    /// FaceFX namespaces model bones with either `default_` or `Default_`.
    pub fn model_name(&self) -> &str {
        self.name
            .split_once('_')
            .filter(|(namespace, _)| namespace.eq_ignore_ascii_case("default"))
            .map_or(&self.name, |(_, name)| name)
    }
}

/// One link into a node: `source` drives the node through function `func`.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    /// Index of the source node.
    pub source: u32,
    /// Link function: 0 null, 1 linear (`slope`, `offset`), 2 quadratic, 3 cubic, 4 square root,
    /// 5 negate, 6 inverse, 7 one-clamp, 8 constant, 9 corrective, 10 clamped linear. This is
    /// the order of the class names in the binary; verified only for the parameter counts.
    pub func: u32,
    pub params: Vec<f32>,
}

/// A user property of a node.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeProperty {
    pub name: String,
    pub kind: u32,
    pub int: u32,
    pub float: f32,
    pub strings: Vec<String>,
}

/// A node of the face graph.
#[derive(Debug, Clone, PartialEq)]
pub struct FaceNode {
    /// 0 generic or combiner, 4 bone-pose target, 8 morph target (material parameter).
    pub kind: u32,
    pub name: String,
    /// `min`, `1/min`, `max`, `1/max`; the value is held to `min..=max`.
    pub range: [f32; 4],
    pub flags: u32,
    pub links: Vec<Link>,
    pub properties: Vec<NodeProperty>,
}

/// The face graph (`FxCompiledFaceGraph`): nodes and a name lookup.
#[derive(Debug, Clone, PartialEq)]
pub struct FaceGraph {
    pub nodes: Vec<FaceNode>,
}

impl FaceGraph {
    pub fn find(&self, name: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.name == name)
    }
}

/// One row of the phoneme map: phoneme `phoneme` raises node `node` by `weight`.
#[derive(Debug, Clone, PartialEq)]
pub struct PhonemeTarget {
    pub phoneme: u32,
    pub node: String,
    pub weight: f32,
}

/// The contents of an `.fxa`.
#[derive(Debug, Clone, PartialEq)]
pub struct Actor {
    pub name: String,
    pub bones: Vec<FaceBone>,
    pub graph: FaceGraph,
    /// The three `u32`s before the phoneme map: (248, 0, 0) in `human`; meaning unknown.
    pub unknown: [u32; 3],
    pub phonemes: Vec<PhonemeTarget>,
    /// The nodes the phoneme map drives (the trailing name list).
    pub phoneme_nodes: Vec<String>,
}

/// A decoded FaceFX file.
#[derive(Debug, Clone, PartialEq)]
pub enum FaceFx {
    Anims(AnimSet),
    Actor(Box<Actor>),
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    names: Vec<String>,
}

fn err(msg: impl Into<String>) -> Error {
    Error::Format(format!("FaceFX: {}", msg.into()))
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8]> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.data.len())
            .ok_or_else(|| err("unexpected end of data"))?;
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }

    fn floats<const N: usize>(&mut self) -> Result<[f32; N]> {
        let mut out = [0.0; N];
        for v in &mut out {
            *v = self.f32()?;
        }
        Ok(out)
    }

    /// A count that must fit in what is left (each element is at least `min_size` bytes).
    fn count(&mut self, min_size: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        if n.checked_mul(min_size)
            .is_none_or(|b| b > self.data.len() - self.pos)
        {
            return Err(err(format!("count {n} exceeds the data")));
        }
        Ok(n)
    }

    fn string(&mut self) -> Result<String> {
        let n = self.count(1)?;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }

    /// A `FxName`: an index into the name table, -1 for none.
    fn name(&mut self) -> Result<String> {
        let i = self.u32()?;
        if i == u32::MAX {
            return Ok(String::new());
        }
        self.names
            .get(i as usize)
            .cloned()
            .ok_or_else(|| err(format!("name index {i} out of range")))
    }

    fn pose(&mut self) -> Result<(String, BonePose)> {
        let name = self.name()?;
        let pos = self.floats::<3>()?;
        let rot = self.floats::<4>()?;
        let scale = self.floats::<3>()?;
        Ok((name, BonePose { pos, rot, scale }))
    }
}

/// Decode a whole `.fxe` or `.fxa`. Fails if bytes are left over.
pub fn parse(data: &[u8]) -> Result<FaceFx> {
    let (file, body) = FaceFxFile::parse_with_len(data)?;
    let mut r = Reader {
        data,
        pos: body,
        names: Vec::new(),
    };
    let n = r.count(4)?;
    for _ in 0..n {
        let s = r.string()?;
        r.names.push(s);
    }
    let has = |c: &str| file.classes.iter().any(|k| k.name == c);
    let out = if has("FxActor") {
        FaceFx::Actor(Box::new(parse_actor(&mut r)?))
    } else if has("FxAnimSet") {
        FaceFx::Anims(parse_anim_set(&mut r)?)
    } else {
        return Err(err("neither FxActor nor FxAnimSet"));
    };
    if r.pos != data.len() {
        return Err(err(format!("{} bytes left over", data.len() - r.pos)));
    }
    Ok(out)
}

fn parse_anim_set(r: &mut Reader<'_>) -> Result<AnimSet> {
    let name = r.name()?;
    let second_name = r.name()?;
    let group = r.name()?;
    let group_flags = r.u32()?;
    let n = r.count(8)?;
    let mut anims = Vec::with_capacity(n);
    for _ in 0..n {
        anims.push(parse_anim(r)?);
    }
    Ok(AnimSet {
        name,
        second_name,
        group,
        group_flags,
        anims,
    })
}

fn parse_anim(r: &mut Reader<'_>) -> Result<Anim> {
    let name = r.name()?;
    let n = r.count(8)?;
    let mut curves = Vec::with_capacity(n);
    for _ in 0..n {
        let cname = r.name()?;
        let flags = r.u32()?;
        curves.push(AnimCurve {
            name: cname,
            flags,
            keys: Vec::new(),
        });
    }
    // Version 6: all keys in one block, then the key count of each curve.
    let total = r.count(16)?;
    let mut raw = Vec::with_capacity(total);
    for _ in 0..total {
        let [time, value, slope_in, slope_out] = r.floats::<4>()?;
        raw.push(AnimKey {
            time,
            value,
            slope_in,
            slope_out,
        });
    }
    let m = r.count(4)?;
    if m != n {
        return Err(err(format!("{m} key counts for {n} curves")));
    }
    let mut at = 0usize;
    for c in &mut curves {
        let k = r.u32()? as usize;
        let end = at
            .checked_add(k)
            .filter(|&e| e <= raw.len())
            .ok_or_else(|| err("key counts exceed the keys"))?;
        c.keys = raw[at..end].to_vec();
        at = end;
    }
    if at != raw.len() {
        return Err(err("key counts do not cover the keys"));
    }
    let blend_in = r.f32()?;
    let blend_out = r.f32()?;
    let nb = r.count(8)?;
    let mut bone_weights = Vec::with_capacity(nb);
    for _ in 0..nb {
        let bn = r.name()?;
        bone_weights.push((bn, r.f32()?));
    }
    let strings = [r.string()?, r.string()?];
    let tail = r.u32()?;
    Ok(Anim {
        name,
        curves,
        blend_in,
        blend_out,
        bone_weights,
        strings,
        tail,
    })
}

fn parse_actor(r: &mut Reader<'_>) -> Result<Actor> {
    let _lead = r.u32()?;
    let name = r.name()?;
    let nb = r.count(60)?;
    let mut bones = Vec::with_capacity(nb);
    for _ in 0..nb {
        let (bname, reference) = r.pose()?;
        let inverse_rot = r.floats::<4>()?;
        let flags = r.u32()?;
        let weight = r.f32()?;
        let np = r.count(4 + 48)?;
        let mut poses = Vec::with_capacity(np);
        for _ in 0..np {
            let node = r.u32()?;
            let (pname, pose) = r.pose()?;
            poses.push(NodePose {
                node,
                name: pname,
                pose,
            });
        }
        bones.push(FaceBone {
            name: bname,
            reference,
            inverse_rot,
            flags,
            weight,
            poses,
        });
    }

    let nn = r.count(4 * 7)?;
    let mut nodes = Vec::with_capacity(nn);
    for _ in 0..nn {
        let kind = r.u32()?;
        let nname = r.name()?;
        let range = r.floats::<4>()?;
        let flags = r.u32()?;
        let nl = r.count(12)?;
        let mut links = Vec::with_capacity(nl);
        for _ in 0..nl {
            let source = r.u32()?;
            let func = r.u32()?;
            let np = r.count(4)?;
            let mut params = Vec::with_capacity(np);
            for _ in 0..np {
                params.push(r.f32()?);
            }
            links.push(Link {
                source,
                func,
                params,
            });
        }
        let nprops = r.count(20)?;
        let mut properties = Vec::with_capacity(nprops);
        for _ in 0..nprops {
            let pname = r.name()?;
            let kind = r.u32()?;
            let int = r.u32()?;
            let float = r.f32()?;
            let ns = r.count(4)?;
            let mut strings = Vec::with_capacity(ns);
            for _ in 0..ns {
                strings.push(r.string()?);
            }
            properties.push(NodeProperty {
                name: pname,
                kind,
                int,
                float,
                strings,
            });
        }
        nodes.push(FaceNode {
            kind,
            name: nname,
            range,
            flags,
            links,
            properties,
        });
    }
    for b in &bones {
        for p in &b.poses {
            if p.node as usize >= nodes.len() {
                return Err(err(format!(
                    "bone pose for node {} of {}",
                    p.node,
                    nodes.len()
                )));
            }
        }
    }
    for n in &nodes {
        for l in &n.links {
            if l.source as usize >= nodes.len() {
                return Err(err(format!(
                    "link from node {} of {}",
                    l.source,
                    nodes.len()
                )));
            }
        }
    }

    // The name lookup of the graph: buckets of (name, node index). It repeats the nodes' names.
    let nbuckets = r.count(8)?;
    let mut lookup = 0usize;
    for _ in 0..nbuckets {
        let _bucket = r.u32()?;
        let ne = r.count(8)?;
        for _ in 0..ne {
            let s = r.string()?;
            let i = r.u32()? as usize;
            if nodes.get(i).map(|n| n.name.as_str()) != Some(s.as_str()) {
                return Err(err(format!("lookup entry {s} does not name node {i}")));
            }
            lookup += 1;
        }
    }
    if lookup != nodes.len() {
        return Err(err(format!(
            "lookup has {lookup} entries for {} nodes",
            nodes.len()
        )));
    }

    let unknown = [r.u32()?, r.u32()?, r.u32()?];
    let np = r.count(12)?;
    let mut phonemes = Vec::with_capacity(np);
    for _ in 0..np {
        let phoneme = r.u32()?;
        let node = r.name()?;
        let weight = r.f32()?;
        phonemes.push(PhonemeTarget {
            phoneme,
            node,
            weight,
        });
    }
    let nl = r.count(4)?;
    let mut phoneme_nodes = Vec::with_capacity(nl);
    for _ in 0..nl {
        phoneme_nodes.push(r.name()?);
    }
    Ok(Actor {
        name,
        bones,
        graph: FaceGraph { nodes },
        unknown,
        phonemes,
        phoneme_nodes,
    })
}

// Evaluation

/// What one master bone does at an instant: the sum of its node poses, weighted by the node
/// values. Translation and scale are added to the reference pose, the rotation is applied after
/// it. All in the FaceFX frame and units, see [`BoneDelta::to_model`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoneDelta {
    /// Index into [`Actor::bones`].
    pub bone: usize,
    /// Added to the reference translation, in centimetres, FaceFX axes.
    pub translation: [f32; 3],
    /// Rotation relative to the reference rotation, `[w, x, y, z]`: `inverse(reference) * pose`
    /// blended by the node weights.
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

impl BoneDelta {
    /// The delta in the axes and units of the MMH head model: metres, with the FaceFX y and z
    /// swapped. Checked against the reference poses of the `default_*` bones, which equal the
    /// bind poses of the MMH face bones under this mapping (`default_jawBone` (0, -1.278, -2.142)
    /// is (0, -0.0214, -0.0128) in the MMH; `default_brow_left`'s rotation `[0.707, -0.707, 0, 0]`
    /// is the MMH quaternion (x, y, z, w) = (0.707, 0, 0, 0.707)).
    pub fn to_model(&self) -> ([f32; 3], [f32; 4], [f32; 3]) {
        let t = self.translation;
        let [w, x, y, z] = self.rotation;
        let s = self.scale;
        (
            [t[0] * 0.01, t[2] * 0.01, t[1] * 0.01],
            [-x, -z, -y, w],
            [s[0], s[2], s[1]],
        )
    }
}

fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let ([aw, ax, ay, az], [bw, bx, by, bz]) = (a, b);
    [
        aw * bw - ax * bx - ay * by - az * bz,
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
    ]
}

fn qconj(q: [f32; 4]) -> [f32; 4] {
    [q[0], -q[1], -q[2], -q[3]]
}

fn qnormalize(q: [f32; 4]) -> [f32; 4] {
    let n = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    if n < 1e-9 {
        [1.0, 0.0, 0.0, 0.0]
    } else {
        q.map(|v| v / n)
    }
}

/// The rotation `q` scaled to fraction `t` of its angle (`slerp(identity, q, t)`), `q` as
/// `[w, x, y, z]`; the short way round.
fn qscale(q: [f32; 4], t: f32) -> [f32; 4] {
    let q = if q[0] < 0.0 { q.map(|v| -v) } else { q };
    let s = (q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if s < 1e-7 {
        return [1.0, 0.0, 0.0, 0.0];
    }
    let angle = 2.0 * s.atan2(q[0]);
    let half = angle * t * 0.5;
    let k = half.sin() / s;
    [half.cos(), q[1] * k, q[2] * k, q[3] * k]
}

impl Link {
    /// The link's output for source value `x`. [`Link::func`] 9 (corrective) is not a sum term,
    /// see [`Actor::evaluate`].
    fn apply(&self, x: f32) -> f32 {
        let p = |i: usize| self.params.get(i).copied().unwrap_or(0.0);
        match self.func {
            1 => p(0) * x + p(1),
            2 => x * x,
            3 => x * x * x,
            4 => x.max(0.0).sqrt(),
            5 => -x,
            6 => 1.0 - x,
            7 => x.min(1.0),
            8 => p(0),
            10 => (p(0) * x + p(1)).clamp(0.0, 1.0),
            _ => x,
        }
    }
}

impl Actor {
    /// The index of the node called `name`, ignoring case.
    pub fn node_index(&self, name: &str) -> Option<usize> {
        self.graph
            .nodes
            .iter()
            .position(|n| n.name.eq_ignore_ascii_case(name))
    }

    /// Node values for the given inputs, `(node index, value)`, usually the curves of an animation
    /// at one time ([`Anim::inputs`]). Nodes are in dependency order (checked for every install
    /// file), so one pass is enough. A node's value is its input plus the outputs of its links
    /// from other nodes, then held to its range; a corrective link scales it down by its source
    /// (`value * (1 - parameter * source)`), which is a guess at what the binary does.
    pub fn evaluate(&self, inputs: &[(usize, f32)]) -> Vec<f32> {
        let nodes = &self.graph.nodes;
        let mut values = vec![0.0f32; nodes.len()];
        for &(i, v) in inputs {
            if let Some(slot) = values.get_mut(i) {
                *slot += v;
            }
        }
        for (i, node) in nodes.iter().enumerate() {
            let mut v = values[i];
            for link in node.links.iter().filter(|l| l.func != 9) {
                let src = link.source as usize;
                if src < i {
                    v += link.apply(values[src]);
                }
            }
            for link in node.links.iter().filter(|l| l.func == 9) {
                let src = link.source as usize;
                if src < i {
                    let k = link.params.first().copied().unwrap_or(0.0);
                    v *= (1.0 - k * values[src]).clamp(0.0, 1.0);
                }
            }
            if node.range[0] <= node.range[2] {
                v = v.clamp(node.range[0], node.range[2]);
            }
            values[i] = v;
        }
        values
    }

    /// What each bone with a non-zero node does at `values` ([`Actor::evaluate`]).
    pub fn bone_deltas(&self, values: &[f32]) -> Vec<BoneDelta> {
        let mut out = Vec::new();
        for (bi, bone) in self.bones.iter().enumerate() {
            let mut d = BoneDelta {
                bone: bi,
                translation: [0.0; 3],
                rotation: [1.0, 0.0, 0.0, 0.0],
                scale: [0.0; 3],
            };
            let inv_ref = qconj(qnormalize(bone.reference.rot));
            let mut any = false;
            for p in &bone.poses {
                let w = values.get(p.node as usize).copied().unwrap_or(0.0);
                if w.abs() < 1e-5 {
                    continue;
                }
                any = true;
                for k in 0..3 {
                    d.translation[k] += w * p.pose.pos[k];
                    d.scale[k] += w * p.pose.scale[k];
                }
                let rel = qmul(inv_ref, qnormalize(p.pose.rot));
                d.rotation = qnormalize(qmul(d.rotation, qscale(rel, w)));
            }
            if any {
                out.push(d);
            }
        }
        out
    }

    /// The bone deltas of `anim` at `t` seconds.
    pub fn pose_at(&self, anim: &Anim, t: f32) -> Vec<BoneDelta> {
        let values = self.evaluate(&anim.inputs(self, t));
        self.bone_deltas(&values)
    }

    /// The node values for the phoneme `phoneme`: the phoneme map's row, as `(node index, weight)`.
    pub fn phoneme_inputs(&self, phoneme: u32) -> Vec<(usize, f32)> {
        self.phonemes
            .iter()
            .filter(|p| p.phoneme == phoneme)
            .filter_map(|p| Some((self.node_index(&p.node)?, p.weight)))
            .collect()
    }
}

impl Anim {
    /// The curves at `t` as inputs of `actor`'s nodes. Curves with no node of that name are
    /// left out.
    pub fn inputs(&self, actor: &Actor, t: f32) -> Vec<(usize, f32)> {
        self.curves
            .iter()
            .filter_map(|c| Some((actor.node_index(&c.name)?, c.value_at(t))))
            .collect()
    }
}

// Which file a line uses

/// The resrefs of the `.fxe` that can belong to the voice line of talk string `str_ref`, the male
/// one first: the voice sample is named the same way (`371802_m`, `371802_f`).
pub fn line_resrefs(str_ref: u32) -> [String; 2] {
    ["_m", "_f"].map(|suffix| format!("{str_ref}{suffix}"))
}

/// Canonical `.fxa` resref. Some shipped line sets spell the human male rig `humamale`,
/// including the Redcliffe ending's face track. They still use the human male graph's curves.
pub fn actor_resref(group: &str) -> String {
    if group.eq_ignore_ascii_case("humamale") {
        "humanmale".to_owned()
    } else {
        group.to_ascii_lowercase()
    }
}

/// A line being spoken: its animation and when it started, in world time.
#[derive(Debug, Clone)]
pub struct SpeakingLine {
    /// The speaker.
    pub object: nwscript::ObjectId,
    pub str_ref: u32,
    pub anims: std::sync::Arc<AnimSet>,
    /// World time the line started.
    pub started: std::time::Duration,
}

impl SpeakingLine {
    /// Seconds into the line at world time `now`.
    pub fn time_at(&self, now: std::time::Duration) -> f32 {
        now.saturating_sub(self.started).as_secs_f32()
    }

    /// The animation, if the set has one.
    pub fn anim(&self) -> Option<&Anim> {
        self.anims.anims.first()
    }

    /// Whether the animation is over at world time `now`.
    pub fn finished(&self, now: std::time::Duration) -> bool {
        self.anim()
            .is_none_or(|a| self.time_at(now) > a.duration() + a.blend_out)
    }
}

/// The lines being spoken, one per speaker.
#[derive(Debug, Default)]
pub struct SpeakingLines {
    lines: Vec<SpeakingLine>,
}

impl SpeakingLines {
    pub fn all(&self) -> &[SpeakingLine] {
        &self.lines
    }
}

impl crate::world::World {
    /// Start the facial animation of conversation line `line` of `conv`, spoken by `source`: call
    /// it where [`crate::world::World::queue_line_voice`] is called, so the face and the voice
    /// start together. Replaces the speaker's earlier line. Does nothing for a player's line or a
    /// line with no `.fxe` of its voice-over name. Returns whether an animation started.
    pub fn start_line_face(
        &mut self,
        source: nwscript::ObjectId,
        conv: &crate::conversation::Conversation,
        line: usize,
    ) -> bool {
        let Some((_, str_ref)) = crate::script::funcs_sound::line_voice(conv, line) else {
            return false;
        };
        self.start_face(source, str_ref)
    }

    /// Start the facial animation of voice line `str_ref` for `source`.
    pub fn start_face(&mut self, source: nwscript::ObjectId, str_ref: u32) -> bool {
        // The dialogue and a statement in its cutscene can both start the same line. The voice
        // ignores the duplicate. Keep its original facial clock and follow the same decision.
        if self
            .speaking_line(source)
            .is_some_and(|line| line.str_ref == str_ref)
        {
            return true;
        }
        // Replacing a line also stops the previous pose when the new line has no FaceFX.
        self.speaking.lines.retain(|line| line.object != source);
        let Some(set) = self.line_face_set(str_ref) else {
            return false;
        };
        let started = self.now();
        self.speaking.lines.push(SpeakingLine {
            object: source,
            str_ref,
            anims: std::sync::Arc::new(set),
            started,
        });
        true
    }

    /// The facial animation set (`.fxe`) of voice line `str_ref`, if the install has one for it.
    pub fn line_face_set(&self, str_ref: u32) -> Option<AnimSet> {
        let ty = aurora::filetype::from_extension("fxe")?;
        let mut names = line_resrefs(str_ref);
        // Dialogue audio looks up the variant for the player, even when the speaker is an NPC.
        let female = self.hero().and_then(|id| self.creature_gender(id))
            == Some(crate::chargen::GENDER_FEMALE as i32);
        if female {
            names.swap(0, 1);
        }
        names.into_iter().find_map(|name| {
            let data = self.resources.get(&name, ty).ok()?;
            match parse(&data).ok()? {
                FaceFx::Anims(set) => Some(set),
                FaceFx::Actor(_) => None,
            }
        })
    }

    /// Stop this face when its conversation moves on, even if its curves are still playing.
    pub fn stop_line_face(&mut self, line: &SpeakingLine) {
        self.speaking.lines.retain(|playing| {
            playing.object != line.object || !std::sync::Arc::ptr_eq(&playing.anims, &line.anims)
        });
    }

    /// The line `object` is speaking now, if its animation is not over. Finished lines are dropped.
    pub fn speaking_line(&mut self, object: nwscript::ObjectId) -> Option<&SpeakingLine> {
        let now = self.now();
        self.speaking.lines.retain(|l| !l.finished(now));
        self.speaking.lines.iter().find(|l| l.object == object)
    }

    /// Every line being spoken now.
    pub fn speaking_lines(&mut self) -> &[SpeakingLine] {
        let now = self.now();
        self.speaking.lines.retain(|l| !l.finished(now));
        &self.speaking.lines
    }

    /// The `.fxa` actor for a line's animation set, by the set's group name.
    pub fn load_face_actor(&self, group: &str) -> Option<Actor> {
        let ty = aurora::filetype::from_extension("fxa")?;
        let data = self.resources.get(&actor_resref(group), ty).ok()?;
        match parse(&data).ok()? {
            FaceFx::Actor(a) => Some(*a),
            FaceFx::Anims(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn curve(keys: &[(f32, f32, f32, f32)]) -> AnimCurve {
        AnimCurve {
            name: "x".into(),
            flags: 0,
            keys: keys
                .iter()
                .map(|&(time, value, slope_in, slope_out)| AnimKey {
                    time,
                    value,
                    slope_in,
                    slope_out,
                })
                .collect(),
        }
    }

    #[test]
    fn curve_holds_outside_and_interpolates_inside() {
        let c = curve(&[(1.0, 2.0, 0.0, 0.0), (3.0, 4.0, 0.0, 0.0)]);
        assert_eq!(c.value_at(0.0), 2.0);
        assert_eq!(c.value_at(5.0), 4.0);
        assert!((c.value_at(2.0) - 3.0).abs() < 1e-6);
        assert!(c.value_at(1.5) < 3.0 && c.value_at(1.5) > 2.0);
        assert_eq!(curve(&[]).value_at(1.0), 0.0);
    }

    #[test]
    fn curve_follows_slopes() {
        // A slope of 1 per second on both ends is a straight line.
        let c = curve(&[(0.0, 0.0, 1.0, 1.0), (2.0, 2.0, 1.0, 1.0)]);
        assert!((c.value_at(0.5) - 0.5).abs() < 1e-5);
        assert!((c.value_at(1.5) - 1.5).abs() < 1e-5);
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse(b"FACE").is_err());
        assert!(parse(&[]).is_err());
    }

    fn pose(pos: [f32; 3], rot: [f32; 4]) -> BonePose {
        BonePose {
            pos,
            rot,
            scale: [0.0; 3],
        }
    }

    /// A graph of three nodes: `a` (input), `b` = 2 * a + 0.5 (clamped to 0..1), `c` (a bone pose
    /// node) = negated `b`, and one bone that `c` and `a` pose.
    fn tiny_actor() -> Actor {
        let node = |name: &str, links: Vec<Link>| FaceNode {
            kind: 4,
            name: name.into(),
            range: [-10.0, 1.0, 10.0, 0.1],
            flags: 0,
            links,
            properties: Vec::new(),
        };
        let mut b = node(
            "b",
            vec![Link {
                source: 0,
                func: 1,
                params: vec![2.0, 0.5],
            }],
        );
        b.range = [0.0, 1.0, 1.0, 1.0];
        let c = node(
            "c",
            vec![Link {
                source: 1,
                func: 5,
                params: vec![],
            }],
        );
        let half_turn_x = [0.0, 1.0, 0.0, 0.0];
        Actor {
            name: "tiny".into(),
            bones: vec![FaceBone {
                name: "default_jawBone".into(),
                reference: pose([0.0; 3], [1.0, 0.0, 0.0, 0.0]),
                inverse_rot: [1.0, 0.0, 0.0, 0.0],
                flags: 0,
                weight: 1.0,
                poses: vec![
                    NodePose {
                        node: 0,
                        name: "default_jawBone".into(),
                        pose: pose([0.0, 0.0, -1.0], [1.0, 0.0, 0.0, 0.0]),
                    },
                    NodePose {
                        node: 2,
                        name: "default_jawBone".into(),
                        pose: pose([0.0; 3], half_turn_x),
                    },
                ],
            }],
            graph: FaceGraph {
                nodes: vec![node("a", vec![]), b, c],
            },
            unknown: [0; 3],
            phonemes: vec![PhonemeTarget {
                phoneme: 3,
                node: "A".into(),
                weight: 0.25,
            }],
            phoneme_nodes: Vec::new(),
        }
    }

    #[test]
    fn nodes_follow_their_links_and_ranges() {
        let actor = tiny_actor();
        assert_eq!(actor.node_index("B"), Some(1));
        let v = actor.evaluate(&[(0, 0.2)]);
        assert!((v[0] - 0.2).abs() < 1e-6);
        assert!((v[1] - 0.9).abs() < 1e-6, "2 * 0.2 + 0.5");
        assert!((v[2] + 0.9).abs() < 1e-6, "negated");
        // b is held to its range of 0..1.
        assert_eq!(actor.evaluate(&[(0, 5.0)])[1], 1.0);
        assert_eq!(actor.phoneme_inputs(3), vec![(0, 0.25)]);
        assert!(actor.phoneme_inputs(4).is_empty());
    }

    #[test]
    fn corrective_links_scale_a_node_down() {
        let mut actor = tiny_actor();
        actor.graph.nodes[1].links = vec![Link {
            source: 0,
            func: 9,
            params: vec![0.5],
        }];
        let v = actor.evaluate(&[(0, 1.0), (1, 0.8)]);
        // The node's own input of 0.8 is reduced by 1 - 0.5 * 1.
        assert!((v[1] - 0.4).abs() < 1e-6);
    }

    #[test]
    fn bone_deltas_add_translation_and_blend_rotation() {
        let actor = tiny_actor();
        // Node a = 0.5 moves the bone half of (0, 0, -1) and node c = 1 would turn it half-way
        // round at weight 0.5; here c is -b, clamped to -10..10, so set c directly.
        let values = [0.5, 0.0, 0.5];
        let deltas = actor.bone_deltas(&values);
        assert_eq!(deltas.len(), 1);
        let d = deltas[0];
        assert_eq!(d.bone, 0);
        assert!((d.translation[2] + 0.5).abs() < 1e-6);
        // Half of a half turn about x is a quarter turn: w = x = sqrt(1/2).
        assert!(
            (d.rotation[0] - 0.5f32.sqrt()).abs() < 1e-5
                && (d.rotation[1] - 0.5f32.sqrt()).abs() < 1e-5
        );
        assert!(actor.bone_deltas(&[0.0, 0.0, 0.0]).is_empty());
    }

    #[test]
    fn deltas_map_into_the_model_frame() {
        let d = BoneDelta {
            bone: 0,
            translation: [1.0, 2.0, 3.0],
            rotation: [0.5, 0.1, 0.2, 0.3],
            scale: [4.0, 5.0, 6.0],
        };
        let (t, q, s) = d.to_model();
        assert_eq!(t, [0.01, 0.03, 0.02]);
        assert_eq!(q, [-0.1, -0.3, -0.2, 0.5]);
        assert_eq!(s, [4.0, 6.0, 5.0]);
    }

    #[test]
    fn line_resrefs_are_the_voice_sample_names() {
        assert_eq!(
            line_resrefs(100001),
            ["100001_m".to_string(), "100001_f".to_string()]
        );
        assert_eq!(actor_resref("humanFemale"), "humanfemale");
    }

    #[test]
    fn a_line_ends_after_its_last_key() {
        let curve = AnimCurve {
            name: "x".into(),
            flags: 0,
            keys: vec![AnimKey {
                time: 2.0,
                value: 1.0,
                slope_in: 0.0,
                slope_out: 0.0,
            }],
        };
        let anim = Anim {
            name: "l".into(),
            curves: vec![curve],
            blend_in: 0.0,
            blend_out: 0.5,
            bone_weights: vec![],
            strings: Default::default(),
            tail: 0,
        };
        let line = SpeakingLine {
            object: nwscript::ObjectId::INVALID,
            str_ref: 1,
            anims: std::sync::Arc::new(AnimSet {
                name: "l".into(),
                second_name: "l".into(),
                group: "g".into(),
                group_flags: 0,
                anims: vec![anim],
            }),
            started: std::time::Duration::from_secs(10),
        };
        assert!(!line.finished(std::time::Duration::from_secs(12)));
        assert!(line.finished(std::time::Duration::from_secs(13)));
        assert_eq!(line.time_at(std::time::Duration::from_secs(9)), 0.0);
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dalish_face_track_matches_the_installed_english_voice_assets() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let speech = dir.join("modules/single player/audio/vo/en-us");
        let archive = aurora::erf::Archive::open_path(
            &speech.join("facialanimations/modulefacialanimations.erf"),
        )
        .unwrap();
        let entry = archive
            .resources()
            .iter()
            .find(|entry| entry.name == "53190_m")
            .unwrap();
        let expected = archive.read(entry.index).unwrap();
        let rm = std::sync::Arc::new(aurora::dao::index_dao(&dir).unwrap());
        let fxe = aurora::filetype::from_extension("fxe").unwrap();
        let fsb = aurora::filetype::from_extension("fsb").unwrap();
        assert_eq!(rm.get("53190_m", fxe).unwrap(), expected);
        assert!(!rm.has("53190_f", fxe));
        assert_eq!(
            rm.get("bed100cr_duncan", fsb).unwrap(),
            std::fs::read(speech.join("vo/bed100cr_duncan.fsb")).unwrap(),
        );

        let mut world = crate::world::World::new(rm);
        let player = world.create_fake_pc();
        world.enter_module(player);
        world.hero_look.gender = Some(crate::chargen::GENDER_FEMALE);
        let set = world.line_face_set(53190).unwrap();
        assert_eq!(FaceFx::Anims(set), parse(&expected).unwrap());

        assert!(world.start_face(player, 53190));
        let initial = world.speaking_line(player).unwrap().clone();
        world.advance_time(0.5);
        assert!(world.start_face(player, 53190));
        assert_eq!(
            world.speaking_line(player).unwrap().started,
            initial.started
        );
        world.stop_line_face(&initial);
        assert!(world.speaking_line(player).is_none());
    }

    /// The conversation lines of the install: the share that have a facial animation named after
    /// their voice line, and that the animation's actor exists. Needs `DAO_PATH`.
    #[test]
    #[ignore]
    fn conversation_lines_find_their_face_animation() {
        let dir = std::env::var("DAO_PATH").expect("DAO_PATH");
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let dlg = aurora::filetype::from_extension("dlg").unwrap();
        let fxe = aurora::filetype::from_extension("fxe").unwrap();
        let fxa = aurora::filetype::from_extension("fxa").unwrap();
        let (mut lines, mut with_face, mut no_actor) = (0usize, 0usize, 0usize);
        let mut seen = crate::det::HashSet::default();
        for (name, ty) in names.iter().filter(|(_, ty)| *ty == dlg) {
            let Ok(data) = rm.get(name, *ty) else {
                continue;
            };
            let Ok(conv) = crate::conversation::Conversation::parse(&data) else {
                continue;
            };
            for node in &conv.nodes {
                if node
                    .speaker
                    .eq_ignore_ascii_case(crate::conversation::PLAYER)
                    || node.text.strref == u32::MAX
                    || !seen.insert(node.text.strref)
                {
                    continue;
                }
                lines += 1;
                let Some(data) = line_resrefs(node.text.strref)
                    .into_iter()
                    .find_map(|n| rm.get(&n, fxe).ok())
                else {
                    continue;
                };
                with_face += 1;
                if let Ok(FaceFx::Anims(set)) = parse(&data) {
                    if rm.get(&actor_resref(&set.group), fxa).is_err() {
                        no_actor += 1;
                    }
                }
            }
        }
        println!("distinct non-player lines {lines}, with a .fxe {with_face}, of which {no_actor} name an actor with no .fxa");
        assert!(with_face > 1000);
    }

    /// Every `.fxe` and `.fxa` of the install decodes with no byte left over. Needs `DAO_PATH`.
    #[test]
    #[ignore]
    fn all_facefx_files_decode() {
        let dir = std::env::var("DAO_PATH").expect("DAO_PATH");
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let (mut fxe, mut fxa, mut anims, mut curves, mut keys) = (0, 0, 0, 0, 0);
        let (mut nodes, mut bones, mut phon) = (0, 0, 0);
        let mut failed = Vec::new();
        let mut actors = crate::det::HashMap::<String, Actor>::default();
        let mut sets = Vec::new();
        let mut funcs = std::collections::BTreeMap::<(u32, usize), usize>::new();
        let mut groups = std::collections::BTreeMap::<String, usize>::new();
        let mut unknown = std::collections::BTreeMap::<[u32; 3], usize>::new();
        for (name, ty) in &names {
            let ext = aurora::filetype::extension(*ty);
            if ext != ".fxe" && ext != ".fxa" {
                continue;
            }
            let data = rm.get(name, *ty).unwrap();
            match parse(&data) {
                Ok(FaceFx::Anims(set)) => {
                    fxe += 1;
                    *groups.entry(set.group.clone()).or_default() += 1;
                    anims += set.anims.len();
                    for a in &set.anims {
                        curves += a.curves.len();
                        keys += a.curves.iter().map(|c| c.keys.len()).sum::<usize>();
                    }
                    if sets.len() < 4000 || name.starts_with("100001") {
                        sets.push(set);
                    }
                }
                Ok(FaceFx::Actor(a)) => {
                    fxa += 1;
                    for (i, n) in a.graph.nodes.iter().enumerate() {
                        for l in &n.links {
                            assert!(
                                (l.source as usize) < i,
                                "{name}: node {i} links from {}",
                                l.source
                            );
                            *funcs.entry((l.func, l.params.len())).or_default() += 1;
                        }
                    }
                    actors.insert(name.to_ascii_lowercase(), (*a).clone());
                    nodes += a.graph.nodes.len();
                    bones += a.bones.len();
                    phon += a.phonemes.len();
                    *unknown.entry(a.unknown).or_default() += 1;
                }
                Err(e) => failed.push(format!("{name}{ext}: {e}")),
            }
        }
        println!("facefx: {fxe} fxe ({anims} anims, {curves} curves, {keys} keys), {fxa} fxa ({bones} bones, {nodes} nodes, {phon} phoneme rows)");
        println!("actor groups: {groups:?}");
        println!("link functions (func, params): count: {funcs:?}");
        // How many curves of the sampled sets name a node of their actor.
        let (mut matched, mut total, mut no_actor) = (0usize, 0usize, 0usize);
        let mut unmatched = std::collections::BTreeMap::<String, usize>::new();
        for set in &sets {
            let Some(actor) = actors.get(&actor_resref(&set.group)) else {
                no_actor += 1;
                continue;
            };
            for a in &set.anims {
                for c in &a.curves {
                    total += 1;
                    if actor.node_index(&c.name).is_some() {
                        matched += 1;
                    } else {
                        *unmatched.entry(c.name.clone()).or_default() += 1;
                    }
                }
            }
        }
        println!("sampled {} sets ({no_actor} without actor): {matched} of {total} curves name a node; unmatched: {unmatched:?}", sets.len());
        println!("fxa unknown triples: {unknown:?}");
        for f in failed.iter().take(20) {
            println!("  FAIL {f}");
        }
        assert!(failed.is_empty(), "{} files failed", failed.len());
        assert_eq!(fxa, 14);
    }
}
