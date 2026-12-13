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
    velocity: Vec<Vec3>,
    from: Vec<Bone>,
    outgoing: Vec<Vec3>,
    age: f32,
    rig: Option<[Leg; 2]>,
    anchors: [Option<Vec3>; 2],
    offset: f32,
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
            self.velocity = vec![Vec3::ZERO; out.len()];
            self.from.clear();
            self.anchors = [None; 2];
            self.offset = 0.;
            self.rig = leg(s, "Left").zip(leg(s, "Right")).map(|(l, r)| [l, r]);
        } else if INERTIALIZATION.on() {
            if self.key != key {
                self.from.clone_from(&self.prev);
                self.outgoing.clone_from(&self.velocity);
                self.age = 0.;
            }
            self.age += dt;
            let t = (self.age / 0.14).min(1.);
            let weight = 1. - t * t * (3. - 2. * t);
            for (i, b) in out.iter_mut().enumerate() {
                let p = Mat4::from_cols_array(&self.prev[i]).w_axis.truncate();
                if weight > 0. && !self.from.is_empty() {
                    let m = Mat4::from_cols_array(b);
                    let start = Mat4::from_cols_array(&self.from[i]);
                    if m.determinant() > 0.001 && start.determinant() > 0.001 {
                        let (scale, rot, pos) = m.to_scale_rotation_translation();
                        let (_, q, v) = start.to_scale_rotation_translation();
                        let target = v + self.outgoing[i] * self.age;
                        *b = Mat4::from_scale_rotation_translation(
                            scale,
                            rot.normalize().slerp(q.normalize(), weight),
                            pos.lerp(target, weight),
                        )
                        .to_cols_array();
                    }
                }
                if dt > 1e-5 {
                    self.velocity[i] = ((Mat4::from_cols_array(b).w_axis.truncate() - p) / dt)
                        .clamp_length_max(2.);
                }
                self.prev[i] = *b;
            }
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
}
