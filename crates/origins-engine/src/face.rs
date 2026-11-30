//! Facial animation of a speaking creature: the FaceFX bone poses of a line's animation
//! (`dragonage::facefx`), laid over the body clip of a posed head model.
//!
//! A creature's head models carry the whole skeleton, face bones included (`jawBone`,
//! `LipCorner_left`, `eye_Left`, `brow_left` ...). The `.fxa` names the same bones with a
//! `default_` prefix. [`FaceDriver::palette_into`] samples a model's body clip as
//! `Animation::palette_into` does, but adds the facial animation's deltas to the local transform of
//! those bones, so their children and the skinned vertices follow.
//!
//! What `play.rs` needs to call to speak a line:
//! - where it calls `World::queue_line_voice(npc, &conv, line)`, also
//!   `World::start_line_face(npc, &conv, line)` (both start at the world's current time);
//! - each frame, for a tracked object's poses, ask `World::speaking_line(object)`; if there is a
//!   line, take its [`dragonage::facefx::Actor`] from [`FaceDriver::actor_for`] (by
//!   `line.anims.group`), compute the deltas with `Actor::pose_at` at
//!   `line.time_at(world.now())`, and call [`FaceDriver::palette_into`] in place of
//!   `pose.animation.palette_into` for every pose of that object (the head, hair and eye models
//!   all carry face bones). Poses of a speaking object must not be shared through the `sampled`
//!   cache with other objects.

use dragonage::det::HashMap;
use std::sync::Arc;

use dragonage::facefx::{Actor, BoneDelta};
use dragonage::world::World;
use render::anim_dragonage::{
    skin_palette_planned_with, AnimData, Mat4 as Bone, Skeleton, SkinPlan, Track, Transform,
};
use viewer::scene::Animation;

/// Face bones' deltas in the model's frame, by skeleton node index.
pub(crate) type NodeDeltas = HashMap<usize, ([f32; 3], [f32; 4], [f32; 3])>;

/// The `.fxa` actors loaded so far and the skin plans of the models that were posed.
#[derive(Default)]
pub struct FaceDriver {
    actors: HashMap<String, Option<Arc<Actor>>>,
    plans: HashMap<usize, SkinPlan>,
}

/// The lid bones of a head skeleton, which a blink moves (lower case).
const LID_BONES: [&str; 4] = [
    "eyeblink_left",
    "eyeblink_right",
    "lowlid_left",
    "lowlid_right",
];

/// The FaceFX actor (`.fxa`) of a head, by its model prefix (`HM`, race and gender letters).
pub fn actor_of_prefix(prefix: &str) -> Option<&'static str> {
    Some(match prefix.to_ascii_uppercase().as_str() {
        "HM" => "humanmale",
        "HF" => "humanfemale",
        "EM" => "elfmale",
        "EF" => "elffemale",
        "DM" => "dwarfmale",
        "DF" => "dwarffemale",
        "QM" => "qunarimale",
        _ => return None,
    })
}

/// How long the `Blink` curve of the install's dialogue lines takes to rise from 0 to 1, and to fall
/// back: 0.1 s each (3000 of the `.fxe` lines: one key at 0, one at 1, one at 0, 0.1 s apart, zero
/// slopes, so the curve is the smoothstep; the blink is above half for 0.10 s). Pass 293.
const BLINK_HALF_SECONDS: f32 = 0.1;
/// Keys on each side of a blink's peak: the smoothstep sampled at quarters.
const BLINK_KEYS_PER_SIDE: usize = 4;

/// The times of the blinks of a timing track, and the first and last time of each: runs of keys
/// that are off their rest, with the time of the largest turn.
fn blink_peaks(keys: &[(f32, [f32; 4])]) -> Vec<f32> {
    let angle = |q: [f32; 4]| 2.0 * q[3].abs().clamp(0.0, 1.0).acos();
    let top = keys.iter().map(|&(_, q)| angle(q)).fold(0.0, f32::max);
    let mut peaks = Vec::new();
    let mut run: Option<(f32, f32)> = None;
    for &(time, q) in keys {
        let a = angle(q);
        if a > 0.02 * top {
            match &mut run {
                Some((_, best)) if a <= *best => {}
                Some((at, best)) => {
                    *at = time;
                    *best = a;
                }
                None => run = Some((time, a)),
            }
        } else if let Some((at, _)) = run.take() {
            peaks.push(at);
        }
    }
    if let Some((at, _)) = run {
        peaks.push(at);
    }
    peaks
}

/// The blink of a head as an additive clip of its lid bones. The times are the blinks of `timing`
/// (the install's idle clip `mh_o.eyelids`: six in twenty seconds, 0.3 a second, as the install's
/// dialogue lines blink on average); the shape of each is the dialogue's `Blink` curve (rises to 1 in
/// 0.1 s and falls in 0.1 s, so a blink takes 0.2 s: the clip's own took 0.1 s, a flicker); the
/// amplitude is the actor's `Blink` node at 1 (the face graph's pose for the lids: 43 degrees of the
/// upper lid and 13 of the lower on the dwarf woman, where the clip's own is 41 and 10). The lid
/// bones take the actor's deltas at the curve's value. `None` if the actor has no `Blink` node or
/// `timing` no upper lid track.
pub fn facefx_blink_clip(actor: &Actor, timing: &AnimData) -> Option<AnimData> {
    let blink = actor.node_index("Blink")?;
    let upper = timing.track("eyeBlink_Left")?;
    let peaks = blink_peaks(&upper.rotations);
    if peaks.is_empty() {
        return None;
    }
    // The bones of the actor that are lids, by their skeleton name
    let lids: Vec<(usize, &str)> = actor
        .bones
        .iter()
        .enumerate()
        .filter_map(|(i, b)| {
            let name = b.model_name();
            LID_BONES
                .iter()
                .find(|l| l.eq_ignore_ascii_case(name))
                .map(|l| (i, *l))
        })
        .collect();
    // Harness: `ORIGINS_BLINK_HALF=SECONDS` sets the rise (and the fall) of a blink, to see the old 0.05 s one
    let half = std::env::var("ORIGINS_BLINK_HALF")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(BLINK_HALF_SECONDS);
    // The curve: (time, value) at rest, then for each blink the smoothstep up and down
    let mut curve: Vec<(f32, f32)> = vec![(0.0, 0.0)];
    for &peak in &peaks {
        for k in -(BLINK_KEYS_PER_SIDE as i32)..=(BLINK_KEYS_PER_SIDE as i32) {
            let time = peak + half * k as f32 / BLINK_KEYS_PER_SIDE as f32;
            let s = 1.0 - k.unsigned_abs() as f32 / BLINK_KEYS_PER_SIDE as f32;
            let value = s * s * (3.0 - 2.0 * s);
            if time > curve.last().map_or(0.0, |c| c.0) + 1e-4 {
                curve.push((time, value));
            }
        }
    }
    let end = timing.duration.max(curve.last().map_or(0.0, |c| c.0));
    curve.push((end, 0.0));
    let mut tracks: Vec<Track> = lids
        .iter()
        .map(|&(_, name)| Track {
            bone: name.to_owned(),
            positions: Vec::new(),
            rotations: Vec::new(),
            scales: Vec::new(),
        })
        .collect();
    for &(time, fraction) in &curve {
        let values = actor.evaluate(&[(blink, fraction)]);
        let deltas = actor.bone_deltas(&values);
        for (track, &(bone, _)) in tracks.iter_mut().zip(&lids) {
            let (translation, rotation, _) = deltas.iter().find(|d| d.bone == bone).map_or(
                ([0.0; 3], [0.0, 0.0, 0.0, 1.0], [0.0; 3]),
                BoneDelta::to_model,
            );
            track.rotations.push((time, rotation));
            track.positions.push((time, translation));
        }
    }
    Some(AnimData {
        additive: true,
        ignore_scale: false,
        name: format!("{}.blink", actor.name),
        duration: end,
        tracks,
        skipped: Vec::new(),
        index: Default::default(),
    })
}

/// The blink clip of every head actor the install has (see [`actor_of_prefix`]), by actor name.
pub fn blink_clips(world: &World, timing: &AnimData) -> HashMap<String, Arc<AnimData>> {
    let mut out = HashMap::default();
    for name in [
        "humanmale",
        "humanfemale",
        "elfmale",
        "elffemale",
        "dwarfmale",
        "dwarffemale",
        "qunarimale",
    ] {
        let clip = world
            .load_face_actor(name)
            .and_then(|actor| facefx_blink_clip(&actor, timing));
        if let Some(clip) = clip {
            out.insert(name.to_owned(), Arc::new(clip));
        }
    }
    out
}

/// `a * b` for quaternions in (x, y, z, w) order.
fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let ([ax, ay, az, aw], [bx, by, bz, bw]) = (a, b);
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

/// Inputs for the persistent authored neutral expression at the end of a line.
/// Speech, gesture, gaze and blink channels intentionally remain transient.
pub(crate) fn terminal_expression_inputs(
    actor: &Actor,
    anim: &dragonage::facefx::Anim,
) -> Vec<(usize, f32)> {
    anim.curves
        .iter()
        .filter(|c| c.name.to_ascii_lowercase().starts_with("e_neutral_"))
        .filter_map(|c| Some((actor.node_index(&c.name)?, c.value_at(anim.duration()))))
        .filter(|(_, value)| value.abs() > 1e-5)
        .collect()
}

impl FaceDriver {
    /// The actor for an animation set's group name (`humanmale`), loaded once. `None` if the
    /// install has no such `.fxa`.
    pub fn actor_for(&mut self, world: &World, group: &str) -> Option<Arc<Actor>> {
        self.actors
            .entry(group.to_ascii_lowercase())
            .or_insert_with(|| world.load_face_actor(group).map(Arc::new))
            .clone()
    }
}

/// The deltas as local-space changes of the skeleton's nodes. A master bone `default_jawBone`
/// is the skeleton node `jawBone`; bones the skeleton lacks are left out.
pub(crate) fn node_deltas(actor: &Actor, skeleton: &Skeleton, deltas: &[BoneDelta]) -> NodeDeltas {
    let mut out = NodeDeltas::default();
    // Face animation takes its transforms from the source rig. A voiced
    // creature can share a human recording without sharing its face rig:
    // generic Head and Neck names alone cannot identify compatible pivots.
    let source_has_head_base = actor
        .bones
        .iter()
        .any(|bone| bone.model_name().eq_ignore_ascii_case("headBase"));
    let has_head_base = skeleton
        .nodes
        .iter()
        .any(|node| node.name.eq_ignore_ascii_case("headBase"));
    if source_has_head_base && !has_head_base {
        return out;
    }
    for d in deltas {
        let name = actor.bones[d.bone].model_name();
        let Some(node) = skeleton
            .nodes
            .iter()
            .position(|n| n.name.eq_ignore_ascii_case(name))
        else {
            continue;
        };
        out.insert(node, d.to_model());
    }
    out
}

pub(crate) fn apply_delta(node_deltas: &NodeDeltas, node: usize, local: Transform) -> Transform {
    match node_deltas.get(&node) {
        None => local,
        Some(&(dt, dq, ds)) => Transform {
            translation: [
                local.translation[0] + dt[0],
                local.translation[1] + dt[1],
                local.translation[2] + dt[2],
            ],
            rotation: qmul(local.rotation, dq),
            scale: [
                local.scale[0] + ds[0],
                local.scale[1] + ds[1],
                local.scale[2] + ds[2],
            ],
        },
    }
}

impl FaceDriver {
    /// The skin palette of `animation` at body time `t` with the face deltas applied. Like
    /// [`Animation::palette_into`] otherwise: the clip loops, `world` is scratch space, `out` has
    /// one matrix per skin bone.
    pub fn palette_into(
        &mut self,
        animation: &Animation,
        actor: &Actor,
        deltas: &[BoneDelta],
        t: f32,
        world: &mut Vec<Bone>,
        out: &mut [Bone],
    ) {
        let t = if animation.clip.duration > 0.0 {
            t.rem_euclid(animation.clip.duration)
        } else {
            0.0
        };
        // Keyed by the animation's address, which another animation can take once this one is freed.
        let plan = self
            .plans
            .entry(animation as *const Animation as usize)
            .or_insert_with(|| SkinPlan::new(&animation.skeleton, &animation.clip));
        if !plan.fits(&animation.skeleton, &animation.clip) {
            *plan = SkinPlan::new(&animation.skeleton, &animation.clip);
        }
        face_palette_into(
            &animation.skeleton,
            plan,
            &animation.clip,
            actor,
            deltas,
            t,
            world,
            out,
        );
    }
}

/// The skin palette of `clip` on `skeleton` at `t` (not wrapped), with the face `deltas` of `actor` added
/// to the local transforms of the nodes they name. `plan` is the sampling plan of the two, which the caller
/// keeps (see [`skin_palette_planned_with`]). Used by the speakers and by the cutscenes' face tracks.
#[allow(clippy::too_many_arguments)]
pub fn face_palette_into(
    skeleton: &Skeleton,
    plan: &SkinPlan,
    clip: &AnimData,
    actor: &Actor,
    deltas: &[BoneDelta],
    t: f32,
    world: &mut Vec<Bone>,
    out: &mut [Bone],
) {
    let node_deltas = node_deltas(actor, skeleton, deltas);
    skin_palette_planned_with(
        skeleton,
        plan,
        clip,
        t,
        |node, local| apply_delta(&node_deltas, node, local),
        world,
        out,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quaternion_product_matches_a_known_rotation() {
        // Two quarter turns about z make a half turn: (0, 0, 1, 0).
        let q = [0.0, 0.0, 0.70710677, 0.70710677];
        let r = qmul(q, q);
        assert!((r[2] - 1.0).abs() < 1e-5 && r[3].abs() < 1e-5);
        assert_eq!(qmul([0.0, 0.0, 0.0, 1.0], q), q);
    }

    /// An actor with one lid bone whose `Blink` pose turns it `degrees` further than its reference (a
    /// quarter turn about the FaceFX x axis).
    fn lid_actor(degrees: f32) -> Actor {
        use dragonage::facefx::{BonePose, FaceBone, FaceGraph, FaceNode, NodePose};
        let turn = |deg: f32| {
            let half = deg.to_radians() * 0.5;
            [half.cos(), -half.sin(), 0.0, 0.0]
        };
        let pose = |rot| BonePose {
            pos: [0.0; 3],
            rot,
            scale: [1.0; 3],
        };
        let node = |name: &str| FaceNode {
            kind: 0,
            name: name.into(),
            range: [0.0, 1.0, 1.0, 1.0],
            flags: 0,
            links: Vec::new(),
            properties: Vec::new(),
        };
        Actor {
            name: "test".into(),
            bones: vec![FaceBone {
                name: "default_eyeBlink_Left".into(),
                reference: pose(turn(90.0)),
                inverse_rot: [0.0; 4],
                flags: 0,
                weight: 1.0,
                poses: vec![NodePose {
                    node: 0,
                    name: "default_eyeBlink_Left".into(),
                    pose: pose(turn(90.0 + degrees)),
                }],
            }],
            graph: FaceGraph {
                nodes: vec![node("Blink")],
            },
            unknown: [0; 3],
            phonemes: Vec::new(),
            phoneme_nodes: Vec::new(),
        }
    }

    #[test]
    fn held_expression_keeps_only_nonzero_neutral_final_keys() {
        use dragonage::facefx::{Anim, AnimCurve, AnimKey};
        let mut actor = lid_actor(45.0);
        let mut neutral = actor.graph.nodes[0].clone();
        neutral.name = "E_Neutral_Squint".into();
        actor.graph.nodes.push(neutral);
        let curve = |name: &str, value| AnimCurve {
            name: name.into(),
            flags: 0,
            keys: vec![AnimKey {
                time: 1.0,
                value,
                slope_in: 0.0,
                slope_out: 0.0,
            }],
        };
        let anim = Anim {
            name: "test".into(),
            curves: vec![curve("Blink", 1.0), curve("E_Neutral_Squint", 0.25)],
            blend_in: 0.0,
            blend_out: 0.0,
            bone_weights: vec![],
            strings: [String::new(), String::new()],
            tail: 0,
        };
        assert_eq!(terminal_expression_inputs(&actor, &anim), vec![(1, 0.25)]);
    }

    /// The angle of a quaternion in (x, y, z, w) order, in degrees.
    fn angle(q: [f32; 4]) -> f32 {
        2.0 * q[3].abs().clamp(0.0, 1.0).acos().to_degrees()
    }

    /// A timing clip whose upper left lid is at rest, turns 40 degrees at 0.1 s and rests again.
    fn timing() -> AnimData {
        let turn = |deg: f32| {
            let half = deg.to_radians() * 0.5;
            [half.sin(), 0.0, 0.0, half.cos()]
        };
        AnimData {
            additive: false,
            ignore_scale: false,
            name: "timing".into(),
            duration: 1.0,
            tracks: vec![Track {
                bone: "eyeBlink_Left".into(),
                positions: Vec::new(),
                rotations: vec![
                    (0.0, turn(0.0)),
                    (0.1, turn(40.0)),
                    (0.2, turn(20.0)),
                    (0.3, turn(0.0)),
                ],
                scales: Vec::new(),
            }],
            skipped: Vec::new(),
            index: Default::default(),
        }
    }

    /// The upper left lid's turn of a blink clip at `t`, in degrees.
    fn upper_turn(clip: &AnimData, t: f32) -> f32 {
        let q = clip
            .track("eyeblink_left")
            .expect("the upper lid")
            .sample(t)
            .rotation
            .expect("a rotation");
        angle(q)
    }

    #[test]
    fn a_blink_at_its_peak_turns_the_upper_lid_by_the_full_face_pose() {
        // The timing clip's lid turns only 40 degrees. The face graph's Blink pose is 60: the peak
        // of the blink must reach it, or the lid stays half open.
        let clip = facefx_blink_clip(&lid_actor(60.0), &timing()).expect("a blink clip");
        assert!(
            upper_turn(&clip, 0.0) < 0.1,
            "rest {}",
            upper_turn(&clip, 0.0)
        );
        assert!(
            (upper_turn(&clip, 0.1) - 60.0).abs() < 0.2,
            "peak {}",
            upper_turn(&clip, 0.1)
        );
        assert!(upper_turn(&clip, 0.5) < 0.1);
        // The turn is about the same side as the clip's (positive x in the model's frame)
        let q = clip
            .track("eyeblink_left")
            .unwrap()
            .sample(0.1)
            .rotation
            .unwrap();
        assert!(q[0] > 0.0);
    }

    /// Pass 293: the install's dialogue lines blink with a `Blink` curve that rises 0 to 1 in 0.1 s and
    /// falls in 0.1 s (3000 `.fxe` lines). The timing clip's own blink took 0.1 s in all (a flicker): the
    /// clip made from it must take the dialogue's 0.2 s, centred on the same peak.
    #[test]
    fn a_blink_takes_the_dialogue_curves_two_tenths_of_a_second() {
        let clip = facefx_blink_clip(&lid_actor(60.0), &timing()).expect("a blink clip");
        let open_at = |t: f32| upper_turn(&clip, t) > 1.0;
        // Closing begins 0.1 s before the peak and ends 0.1 s after it
        assert!(!open_at(0.1 - 0.105) && open_at(0.1 - 0.09));
        assert!(open_at(0.1 + 0.09) && !open_at(0.1 + 0.105));
        // The peak is the whole pose; the quarter points follow the smoothstep (0.156, 0.5, 0.844)
        let full = upper_turn(&clip, 0.1);
        assert!((upper_turn(&clip, 0.05) / full - 0.5).abs() < 0.03);
        assert!((upper_turn(&clip, 0.075) / full - 0.844).abs() < 0.03);
    }

    #[test]
    fn blinks_are_found_where_the_timing_clip_blinks() {
        let q = |deg: f32| {
            let half = deg.to_radians() * 0.5;
            [half.sin(), 0.0, 0.0, half.cos()]
        };
        let keys = [
            (0.0, q(0.0)),
            (1.0, q(10.0)),
            (1.03, q(40.0)),
            (1.06, q(30.0)),
            (1.1, q(0.0)),
            (5.0, q(0.0)),
            (6.0, q(40.0)),
            (6.03, q(10.0)),
            (6.1, q(0.0)),
        ];
        assert_eq!(blink_peaks(&keys), vec![1.03, 6.0]);
    }

    #[test]
    fn a_head_without_a_blink_node_gets_no_clip() {
        let mut actor = lid_actor(60.0);
        actor.graph.nodes[0].name = "Wink".into();
        assert!(facefx_blink_clip(&actor, &timing()).is_none());
    }

    #[test]
    fn actors_are_named_by_the_model_prefix() {
        assert_eq!(actor_of_prefix("HM"), Some("humanmale"));
        assert_eq!(actor_of_prefix("df"), Some("dwarffemale"));
        assert_eq!(actor_of_prefix("QM"), Some("qunarimale"));
        assert_eq!(actor_of_prefix("CN"), None);
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dalish_child_speech_poses_its_authored_jaw() {
        let dir = std::env::var("DAO_PATH").expect("DAO_PATH");
        let rm = Arc::new(aurora::dao::index_dao(std::path::Path::new(&dir)).unwrap());
        let world = World::new(Arc::clone(&rm));
        let set = world.line_face_set(52058).expect("the Dalish child's line");
        assert!(set.group.eq_ignore_ascii_case("child"));
        let actor = world.load_face_actor(&set.group).unwrap();
        let (_, skeleton) = viewer::assets::load_model_with_skeleton(&rm, "kn_uhm_basa_0").unwrap();
        let skeleton = skeleton.expect("the child's head rig");
        let jaw = skeleton
            .nodes
            .iter()
            .position(|node| node.name.eq_ignore_ascii_case("jawbone"))
            .expect("jaw bone");
        let anim = &set.anims[0];
        let moved = (0..=(60.0 * anim.duration()).ceil() as usize).any(|frame| {
            let deltas = actor.pose_at(anim, frame as f32 / 60.0);
            node_deltas(&actor, &skeleton, &deltas).contains_key(&jaw)
        });
        assert!(moved, "the FaceFX Default_jawBone drives the model's jaw");
    }

    /// DUMP (pass 288): the lid bones' poses under the Blink nodes of an actor.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dump_blink_poses() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let fxa = aurora::filetype::from_extension("fxa").unwrap();
        for name in std::env::var("DUMP_ACTORS")
            .unwrap_or("humanmale".into())
            .split(',')
        {
            let Ok(bytes) = rm.get(name, fxa) else {
                println!("ACTOR {name}: missing");
                continue;
            };
            let dragonage::facefx::FaceFx::Actor(actor) = dragonage::facefx::parse(&bytes).unwrap()
            else {
                continue;
            };
            println!(
                "ACTOR {name}: {} bones, {} nodes",
                actor.bones.len(),
                actor.graph.nodes.len()
            );
            for (i, n) in actor.graph.nodes.iter().enumerate() {
                let l = n.name.to_lowercase();
                if l.contains("blink") || l.contains("lid") {
                    let links: Vec<_> = n
                        .links
                        .iter()
                        .map(|l| (l.source, l.func, l.params.clone()))
                        .collect();
                    println!(
                        "  node {i} {} kind {} range {:?} links {links:?}",
                        n.name, n.kind, n.range
                    );
                }
            }
            for i in [30usize, 80, 100, 101, 105, 106, 108, 109, 113] {
                if let Some(n) = actor.graph.nodes.get(i) {
                    let links: Vec<_> = n
                        .links
                        .iter()
                        .map(|l| (l.source, l.func, l.params.clone()))
                        .collect();
                    println!("  [{i}] {} kind {} links {links:?}", n.name, n.kind);
                }
            }
            // The nodes that are not bone poses or combiners: what they are called and what drives them
            let mut kinds: std::collections::BTreeMap<u32, usize> = Default::default();
            for n in &actor.graph.nodes {
                *kinds.entry(n.kind).or_default() += 1;
            }
            println!("  node kinds {kinds:?}");
            for (i, n) in actor.graph.nodes.iter().enumerate() {
                if n.kind != 0 && n.kind != 4 {
                    let links: Vec<_> = n.links.iter().map(|l| (l.source, l.func)).collect();
                    println!(
                        "  kind {} node {i} {} links {links:?} props {:?}",
                        n.kind,
                        n.name,
                        n.properties
                            .iter()
                            .map(|p| (&p.name, &p.strings))
                            .collect::<Vec<_>>()
                    );
                }
            }
            if let Some(blink) = actor.node_index("Blink") {
                for value in [0.5, 1.0] {
                    let values = actor.evaluate(&[(blink, value)]);
                    let nonzero: Vec<_> = values
                        .iter()
                        .enumerate()
                        .filter(|(_, v)| **v > 1e-4)
                        .map(|(i, v)| (i, actor.graph.nodes[i].name.clone(), *v))
                        .collect();
                    println!("  Blink={value}: nodes {nonzero:?}");
                    for d in actor.bone_deltas(&values) {
                        let name = &actor.bones[d.bone].name;
                        let angle = 2.0 * d.rotation[0].clamp(-1.0, 1.0).acos().to_degrees();
                        println!(
                            "    delta {name} angle {angle:.1} rot {:?} t {:?} scale {:?}",
                            d.rotation, d.translation, d.scale
                        );
                    }
                }
            }
            for b in &actor.bones {
                let l = b.name.to_lowercase();
                if l.contains("lid") || l.contains("blink") {
                    println!(
                        "  bone {} flags {} weight {} inv_rot {:?} ref pos {:?} rot {:?}",
                        b.name, b.flags, b.weight, b.inverse_rot, b.reference.pos, b.reference.rot
                    );
                    for p in &b.poses {
                        let (r, q) = (b.reference.rot, p.pose.rot);
                        let dot = (r[0] * q[0] + r[1] * q[1] + r[2] * q[2] + r[3] * q[3])
                            .abs()
                            .min(1.0);
                        let angle = 2.0 * dot.acos().to_degrees();
                        println!(
                            "    pose {} (node {}) pos {:?} rot {:?} rel_angle {angle:.1}",
                            p.name, p.node, p.pose.pos, p.pose.rot
                        );
                    }
                }
            }
        }
    }
}
