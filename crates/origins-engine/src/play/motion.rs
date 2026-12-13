//! Presentation-only adjustments. Work after palette sharing, before any upload. Never feed
//! corrected transforms back into the simulation, authored scenes, or shared clip cache.
use super::Play;
use dragonage::{det::HashMap, physics::Collision};
use glam::{Mat4, Quat, Vec3};
use render::anim_dragonage::{Mat4 as Bone, Skeleton};
use viewer::{features::*, profile, scene::Scene};

#[derive(Default)]
pub(super) struct Motion {
    history: HashMap<usize, History>,
}
#[derive(Default)]
struct History {
    time: f32,
    key: (u32, bool, bool),
    prev: Vec<Bone>,
    joints: Vec<Joint>,
    from: Vec<Bone>,
    target: Vec<Bone>,
    age: f32,
    rig: Option<[Leg; 2]>,
    anchors: [Option<Vec3>; 2],
    offset: f32,
}
// Skin matrices act on bind-space vertices. Their translation columns are not joint
// positions. Blend each joint about its own pivot in the nearest skinned parent's
// frame, then apply the already blended parent, including for out-of-order bone IDs.
struct Joint {
    index: usize,
    parent: Option<usize>,
    pivot: Vec3,
    velocity: Vec3,
    outgoing: Vec3,
}
fn joints(s: &Skeleton) -> Vec<Joint> {
    let mut ancestors = vec![None; s.nodes.len()];
    let mut joints = Vec::with_capacity(s.bone_count());
    for (node, n) in s.nodes.iter().enumerate() {
        let parent = n.parent.and_then(|p| ancestors[p]);
        ancestors[node] = parent;
        let Some(index) = n.bone else { continue };
        if s.bone_nodes.get(index) != Some(&node) {
            continue;
        }
        let pivot = Mat4::from_cols_array(&s.inverse_bind[index])
            .inverse()
            .w_axis
            .truncate();
        if !pivot.is_finite() {
            continue;
        }
        ancestors[node] = Some(index);
        joints.push(Joint {
            index,
            parent,
            pivot,
            velocity: Vec3::ZERO,
            outgoing: Vec3::ZERO,
        });
    }
    joints
}

fn transition_pose(
    joints: &[Joint],
    from: &[Bone],
    target: &[Bone],
    out: &mut [Bone],
    age: f32,
    weight: f32,
) {
    for j in joints {
        let i = j.index;
        let local = |palette: &[Bone]| {
            let m = Mat4::from_cols_array(&palette[i]);
            match j.parent {
                Some(p) => Mat4::from_cols_array(&palette[p]).inverse() * m,
                None => m,
            }
        };
        let a = local(from);
        let b = local(target);
        if !(a.determinant() > 0.001 && b.determinant() > 0.001) {
            continue;
        }
        let (sa, qa, _) = a.to_scale_rotation_translation();
        let (sb, qb, _) = b.to_scale_rotation_translation();
        let pivot = b
            .transform_point3(j.pivot)
            .lerp(a.transform_point3(j.pivot) + j.outgoing * age, weight);
        let mut m = Mat4::from_scale_rotation_translation(
            sb.lerp(sa, weight),
            qb.normalize().slerp(qa.normalize(), weight),
            Vec3::ZERO,
        );
        m.w_axis = (pivot - m.transform_vector3(j.pivot)).extend(1.);
        if let Some(p) = j.parent {
            m = Mat4::from_cols_array(&out[p]) * m;
        }
        if m.is_finite() {
            out[i] = m.to_cols_array();
        }
    }
}

struct Leg {
    joints: [usize; 3],
    parts: Vec<(usize, usize)>,
    bind: [Vec3; 3],
}
fn leg(s: &Skeleton, side: &str) -> Option<Leg> {
    let bone = |part: &str| {
        let name = format!("{side}{part}");
        s.nodes
            .iter()
            .find(|n| n.name.eq_ignore_ascii_case(&name))?
            .bone
    };
    let joints = [bone("Hip")?, bone("Knee")?, bone("Ankle")?];
    if joints
        .iter()
        .any(|&i| i >= s.inverse_bind.len() || i >= s.bone_nodes.len())
    {
        return None;
    }
    let bind = joints.map(|i| {
        Mat4::from_cols_array(&s.inverse_bind[i])
            .inverse()
            .w_axis
            .truncate()
    });
    if !bind.iter().all(|p| p.is_finite()) {
        return None;
    }
    let mut parts = vec![];
    for (i, &node) in s.bone_nodes.iter().enumerate() {
        let mut at = Some(node);
        while let Some(n) = at {
            if let Some(k) = joints.iter().position(|&j| s.bone_nodes[j] == n) {
                parts.push((i, k));
                break;
            }
            at = s.nodes[n].parent;
        }
    }
    Some(Leg {
        joints,
        parts,
        bind,
    })
}

// Preserve the current knee plane and both link lengths. Clamp unreachable steps.
fn solve(hip: Vec3, knee: Vec3, ankle: Vec3, goal: Vec3) -> Option<(Vec3, Vec3)> {
    let a = hip.distance(knee);
    let b = knee.distance(ankle);
    if !(0.06..1.2).contains(&a) || !(0.06..1.2).contains(&b) {
        return None;
    }
    let axis = (goal - hip).try_normalize()?;
    let bend = (knee - hip)
        .reject_from_normalized((ankle - hip).try_normalize()?)
        .reject_from_normalized(axis)
        .try_normalize()?;
    let d = hip.distance(goal).clamp((a - b).abs() + 1e-5, a + b - 1e-5);
    let x = (a * a - b * b + d * d) / (2. * d);
    Some((
        hip + axis * x + bend * (a * a - x * x).max(0.).sqrt(),
        hip + axis * d,
    ))
}
fn align(a: Vec3, b: Vec3, u: Vec3, v: Vec3) -> Mat4 {
    Mat4::from_translation(u)
        * Mat4::from_quat(Quat::from_rotation_arc(
            (b - a).normalize(),
            (v - u).normalize(),
        ))
        * Mat4::from_translation(-a)
}
impl History {
    fn sample(&mut self, s: &Skeleton, out: &mut [Bone], time: f32, key: (u32, bool, bool)) {
        let dt = time - self.time;
        if self.prev.len() != out.len() || dt > 0.12 || dt < 0. {
            self.prev = out.to_vec();
            self.joints = if INERTIALIZATION.on() {
                joints(s)
            } else {
                Vec::new()
            };
            self.from.clear();
            self.anchors = [None; 2];
            self.offset = 0.;
            self.rig = leg(s, "Left").zip(leg(s, "Right")).map(|(l, r)| [l, r]);
        } else if INERTIALIZATION.on() {
            if self.key != key {
                self.from.clone_from(&self.prev);
                for j in &mut self.joints {
                    j.outgoing = j.velocity;
                }
                self.age = 0.;
            }
            self.age += dt;
            let t = (self.age / 0.14).min(1.);
            let weight = 1. - t * t * (3. - 2. * t);
            if weight > 0. && !self.from.is_empty() {
                self.target.clear();
                self.target.extend_from_slice(out);
                transition_pose(
                    &self.joints,
                    &self.from,
                    &self.target,
                    out,
                    self.age,
                    weight,
                );
            }
            // Only independent roots carry linear momentum. Children inherit it
            // from their parent, otherwise short finger links grow on every stop.
            if dt > 1e-5 {
                for j in self.joints.iter_mut().filter(|j| j.parent.is_none()) {
                    let pos = |bone: &Bone| Mat4::from_cols_array(bone).transform_point3(j.pivot);
                    j.velocity =
                        ((pos(&out[j.index]) - pos(&self.prev[j.index])) / dt).clamp_length_max(2.);
                }
            }
            self.prev.copy_from_slice(out);
        }
        self.time = time;
        self.key = key;
    }
    fn plant(&mut self, model: Mat4, out: &mut [Bone], collision: &Collision, dt: f32) {
        let Some(legs) = &self.rig else { return };
        let z = model.w_axis.z;
        let inv = model.inverse();
        if !inv.is_finite() {
            return;
        }
        let mut targets = [None; 2];
        let mut drop = 0f32;
        for (k, l) in legs.iter().enumerate() {
            let [hip, knee, ankle] = std::array::from_fn(|j| {
                (model * Mat4::from_cols_array(&out[l.joints[j]])).transform_point3(l.bind[j])
            });
            let sole = (l.bind[2].z * model.z_axis.length()).clamp(0.035, 0.16);
            let lift = ankle.z - z - sole;
            let lock = &mut self.anchors[k];
            if lift > 0.075 {
                *lock = None;
            }
            if FOOT_LOCK.on() && lift < 0.035 && dt > 0. {
                lock.get_or_insert(ankle);
            }
            let anchor = lock.unwrap_or(ankle);
            // Fade the anchor as the leg begins to swing instead of snapping the foot
            // back or repeatedly anchoring during a sliding stride.
            let slip = anchor.distance(ankle);
            let weight =
                ((0.15 - slip) / 0.085).clamp(0., 1.) * ((0.075 - lift) / 0.04).clamp(0., 1.);
            let mut goal = ankle + (anchor - ankle).clamp_length_max(0.065) * weight;
            let mut normal = Vec3::Z;
            if FOOT_IK.on() {
                let floor = |p: Vec3| {
                    collision
                        .floor_height(p.x, p.y, z + 0.27)
                        .filter(|h| (h - z).abs() < 0.24)
                };
                if let Some(h) = floor(goal) {
                    let w = (1. - lift.max(0.) / 0.14).clamp(0., 1.);
                    goal.z = ankle.z + (h - z) * w;
                    drop = drop.min((h - z) * w);
                    if let (Some(x), Some(y)) =
                        (floor(goal + Vec3::X * 0.09), floor(goal + Vec3::Y * 0.09))
                    {
                        normal = Vec3::new(h - x, h - y, 0.09).normalize();
                        if normal.z < 0.88 {
                            normal = Vec3::Z
                        }
                        normal = Vec3::Z.lerp(normal, w).normalize();
                    }
                }
            }
            targets[k] = Some((hip, knee, ankle, goal, normal));
        }
        self.offset += (drop.max(-0.08) - self.offset) * (1. - (-24. * dt.max(0.)).exp());
        let shift = Vec3::Z * self.offset;
        let lower = inv * Mat4::from_translation(shift) * model;
        if shift.length_squared() > 1e-10 {
            for b in out.iter_mut() {
                *b = (lower * Mat4::from_cols_array(b)).to_cols_array();
            }
        }
        for (l, target) in legs.iter().zip(targets) {
            let Some((h, k, a, g, n)) = target else {
                continue;
            };
            let (h, k, a) = (h + shift, k + shift, a + shift);
            let Some((j, f)) = solve(h, k, a, g) else {
                continue;
            };
            let transforms = [
                align(h, k, h, j),
                align(k, a, j, f),
                Mat4::from_translation(f)
                    * Mat4::from_quat(Quat::from_rotation_arc(Vec3::Z, n))
                    * Mat4::from_translation(-a),
            ]
            .map(|m| inv * m * model);
            for &(i, part) in &l.parts {
                out[i] = (transforms[part] * Mat4::from_cols_array(&out[i])).to_cols_array();
            }
        }
    }
}
impl Play {
    pub(super) fn motion_pass(
        &mut self,
        scene: &Scene,
        eye: Vec3,
        time: f32,
        frame: u64,
        driven: &dragonage::det::HashSet<usize>,
    ) {
        if !(FOOT_LOCK.on() || FOOT_IK.on() || INERTIALIZATION.on()) {
            return;
        }
        if self.cutscene.is_some() || self.talk.is_some() {
            self.motion.history.clear();
            return;
        }
        for t in &self.tracked {
            let Some(model) = t.last else { continue };
            if t.poses.is_empty()
                || model.w_axis.truncate().distance_squared(eye) > 18. * 18.
                || self.world.is_dead(t.object)
            {
                continue;
            }
            let Some(collision) = self.world.area_collision() else {
                return;
            };
            let act = self.acting.get(&t.object);
            let key = (
                act.map_or(0, |a| a.start.to_bits()),
                t.loco.running && t.loco.blend > 0.1,
                t.ready_on,
            );
            for &p in &t.poses {
                if driven.contains(&p) || self.posed_at.get(p) != Some(&Some(frame)) {
                    continue;
                }
                let pose = &scene.poses[p];
                let s = &pose.animation.skeleton;
                let out = &mut self.mirror[pose.base..pose.base + s.bone_count()];
                let hist = self.motion.history.entry(p).or_default();
                let dt = (time - hist.time).clamp(0., 0.08);
                hist.sample(s, out, time, key);
                if act.is_none() && (FOOT_LOCK.on() || FOOT_IK.on()) && hist.rig.is_some() {
                    profile::count("grounded palettes", 1);
                    hist.plant(model, out, collision, dt);
                } else {
                    hist.anchors = [None; 2];
                    hist.offset = 0.;
                }
            }
        }
        self.motion.history.retain(|_, h| time - h.time < 0.5);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn leg_lengths_preserved_on_slopes() {
        let h = Vec3::Z;
        let k = Vec3::new(0.15, 0., 0.5);
        let a = Vec3::ZERO;
        for i in -10..=10 {
            let g = Vec3::new(0.04, 0., i as f32 * 0.02);
            let (j, f) = solve(h, k, a, g).unwrap();
            assert!((j.distance(h) - k.distance(h)).abs() < 0.0001);
            assert!((j.distance(f) - k.distance(a)).abs() < 0.0001);
            if i >= 0 {
                assert!(f.distance(g) < 0.0001);
            }
        }
    }

    #[test]
    fn stopping_preserves_finger_pivots_through_parent_rotation() {
        let wrist = Vec3::new(0.52, 0.04, 1.3);
        let finger = wrist + Vec3::X * 0.07;
        let joint = |index, parent, pivot| Joint {
            index,
            parent,
            pivot,
            velocity: Vec3::ZERO,
            outgoing: Vec3::ZERO,
        };
        // Parent index follows the child in the palette.
        let chain = [joint(1, None, wrist), joint(0, Some(1), finger)];
        let rotate = |p: Vec3, r| Mat4::from_translation(p) * r * Mat4::from_translation(-p);
        let arm = rotate(wrist, Mat4::from_rotation_y(2.2));
        let hand = arm * rotate(finger, Mat4::from_rotation_x(1.6));
        let from = [hand.to_cols_array(), arm.to_cols_array()];
        let target = [Mat4::IDENTITY.to_cols_array(); 2];
        for step in 0..=16 {
            let mut out = target;
            transition_pose(&chain, &from, &target, &mut out, 0.07, step as f32 / 16.);
            let parent = Mat4::from_cols_array(&out[1]);
            let tip = Mat4::from_cols_array(&out[0]).transform_point3(finger);
            assert!(parent.transform_point3(wrist).distance(wrist) < 1e-5);
            assert!(parent.transform_point3(finger).distance(tip) < 1e-5);
        }
    }

    #[test]
    #[ignore = "requires DAO_PATH"]
    fn installed_forward_gaits_keep_the_head_ahead_of_the_pelvis() {
        use aurora::filetype::from_extension;
        use render::anim_dragonage::{locomotion_root_pose, skin_palette_layers_posed, AnimData};
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let read = |name: &str, ext| rm.get(name, from_extension(ext).unwrap()).unwrap();
        let table = aurora::gda::Table::from_gda(&read("apr_base", "gda")).unwrap();
        let mut tested = 0;
        let mut quadrupeds = 0;
        for row in (0..table.row_count()).filter_map(|i| table.row(i)) {
            let model = row.string("ModelName");
            let tree = row.string("MovementTree").to_lowercase();
            if model.is_empty() || tree.is_empty() || tree == "****" {
                continue; // Modular bodies do not have a single appearance skeleton.
            }
            let s = Skeleton::from_mmh(&read(&format!("{model}_0"), "mmh")).unwrap();
            let bone = |name: &str| {
                s.nodes
                    .iter()
                    .find(|n| n.name.eq_ignore_ascii_case(name))?
                    .bone
            };
            let head = bone("head01")
                .or_else(|| bone("head"))
                .or_else(|| bone("neck01"));
            let hips = bone("pelvis").or_else(|| bone("tail"));
            let bind = |b: usize| {
                Mat4::from_cols_array(&s.inverse_bind[b])
                    .inverse()
                    .w_axis
                    .truncate()
            };
            let states = dragonage::anim_lookup::tree_states(&rm, tree.trim_end_matches(".anb"));
            for state in ["walkf", "runf"] {
                let Some(file) = states.get(state) else {
                    continue;
                };
                let clip = AnimData::parse(&read(file.trim_end_matches(".ani"), "ani")).unwrap();
                tested += 1;
                for phase in 0..=8 {
                    let t = clip.duration * phase as f32 / 8.;
                    let root = locomotion_root_pose(&s, &clip, t, 1.);
                    let pose = skin_palette_layers_posed(&s, &[(&clip, t, 1.)], root.as_ref());
                    assert!(
                        pose.iter().flatten().all(|v| v.is_finite()),
                        "{model} {file}"
                    );
                    if let (Some(h), Some(p)) = (head, hips) {
                        // Upright bipeds have no reliable forward baseline here.
                        if bind(h).y - bind(p).y > 0.4 {
                            let y = |b: usize| {
                                Mat4::from_cols_array(&pose[b]).transform_point3(bind(b)).y
                            };
                            assert!(y(h) > y(p), "{model} {file} phase {phase} faces backwards");
                            quadrupeds += 1;
                        }
                    }
                }
            }
        }
        eprintln!("{tested} movement clips, {quadrupeds} directional samples");
        assert!(tested > 100 && quadrupeds > 90);
    }

    #[test]
    #[ignore = "requires DAO_PATH"]
    fn installed_modular_bodies_keep_joints_attached_when_stopping() {
        use aurora::filetype::from_extension;
        use render::anim_dragonage::{skin_palette, AnimData};
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let mmh = from_extension("mmh").unwrap();
        let ani = from_extension("ani").unwrap();
        let clip = |file: &str| {
            AnimData::parse(&rm.get(file.trim_end_matches(".ani"), ani).unwrap()).unwrap()
        };
        let run = |tree| clip(&dragonage::anim_lookup::tree_states(&rm, tree)["runf"]);
        let runs = [run("movement"), run("movement_fem")];
        let idle = clip("mh_m.p");
        let mut models = 0;
        for (name, typ) in names {
            if typ != mmh
                || !name.ends_with("_0")
                || !matches!(name.get(2..7), Some("_arm_" | "_glv_"))
            {
                continue;
            }
            let s = Skeleton::from_mmh(&rm.get(&name, mmh).unwrap()).unwrap();
            let chain = joints(&s);
            let run = &runs[usize::from(name.as_bytes()[1] == b'f')];
            let target = skin_palette(&s, &idle, 0.);
            for phase in 0..8 {
                let from = skin_palette(&s, run, run.duration * phase as f32 / 8.);
                let mut out = target.clone();
                transition_pose(&chain, &from, &target, &mut out, 0.07, 0.5);
                for j in &chain {
                    let Some(parent) = j.parent else { continue };
                    // A pivot in its parent's frame may only travel between
                    // the two authored positions, even under a large rotation.
                    let pivot = |palette: &[Bone]| {
                        let parent = Mat4::from_cols_array(&palette[parent]);
                        let bone = Mat4::from_cols_array(&palette[j.index]);
                        (parent.inverse() * bone).transform_point3(j.pivot)
                    };
                    let expected = pivot(&from).lerp(pivot(&target), 0.5);
                    assert!(
                        expected.distance(pivot(&out)) < 0.0001,
                        "{name} joint {}",
                        j.index
                    );
                }
            }
            models += 1;
        }
        eprintln!("Checked {models} armour and glove models");
        assert!(models > 200);
    }
}
