//! The horizontal look overlays during ambient dialogue.

use std::{cell::RefCell, sync::Arc};

use aurora::resman::ResMan;
use dragonage::{det::HashMap, world::World};
use glam::{Quat, Vec3};
use nwscript::ObjectId;
use render::anim_dragonage::{AnimData, Skeleton};

use crate::{area_scene::Sheets, combat_anim::Library};

#[derive(Clone, Copy)]
struct Controller {
    state: i32,
    min_yaw: f32,
    max_yaw: f32,
    limit: f32,
    min_speed: f32,
    max_speed: f32,
    slow_angle: f32,
    fast_angle: f32,
}

impl Controller {
    fn advance(self, current: f32, target: f32, dt: f32) -> f32 {
        let delta = target.clamp(-self.limit, self.limit) - current;
        let ramp =
            ((delta.abs() - self.slow_angle) / (self.fast_angle - self.slow_angle)).clamp(0.0, 1.0);
        let speed = self.min_speed + (self.max_speed - self.min_speed) * ramp;
        current + delta.signum() * delta.abs().min(speed * dt)
    }

    fn time(self, clip: &AnimData, yaw: f32) -> f32 {
        // 0x7f53c0 adds one source frame to the scaled time. Frame zero is the neutral pose.
        let first = (1.0f32 / 30.0).min(clip.duration);
        let fraction = ((yaw - self.min_yaw) / (self.max_yaw - self.min_yaw)).clamp(0.0, 1.0);
        first + (clip.duration - first) * fraction
    }
}

pub(super) struct AmbientLook {
    head: Option<Controller>,
    eyes: Option<Controller>,
    yaw: HashMap<ObjectId, [f32; 3]>,
    dialogue: bool,
    partners: HashMap<ObjectId, ObjectId>,
    strength: HashMap<ObjectId, f32>,
    swings: HashMap<(ObjectId, String), (u64, Quat)>,
    step_seconds: f32,
    eye_clips: RefCell<HashMap<String, Arc<AnimData>>>,
}

impl AmbientLook {
    pub(super) fn new(rm: &ResMan) -> Self {
        let table = Sheets::new(rm).named("look_at");
        let controller = |id| {
            let table = table.as_ref()?;
            let row = table.row(table.row_for_numeric_id(id)?)?;
            let c = Controller {
                state: row.int("LookCenterAnimation"),
                min_yaw: row.float("MinAnimationYaw"),
                max_yaw: row.float("MaxAnimationYaw"),
                limit: row.float("MaxAllowedYaw"),
                min_speed: row.float("MinSpeed"),
                max_speed: row.float("MaxSpeed"),
                slow_angle: row.float("SlowAngle"),
                fast_angle: row.float("FastAngle"),
            };
            (c.state > 0
                && c.min_yaw < c.max_yaw
                && c.limit > 0.0
                && c.min_speed > 0.0
                && c.max_speed >= c.min_speed
                && c.fast_angle > c.slow_angle)
                .then_some(c)
        };
        Self {
            head: controller(1),
            eyes: controller(0),
            yaw: HashMap::default(),
            dialogue: false,
            partners: HashMap::default(),
            strength: HashMap::default(),
            swings: HashMap::default(),
            step_seconds: 0.0,
            eye_clips: RefCell::new(HashMap::default()),
        }
    }

    /// A bounded head and eye controller for the optional foreground dialogue overlay.
    pub(super) fn dialogue(rm: &ResMan) -> Self {
        let mut look = Self::new(rm);
        look.dialogue = true;
        look
    }

    pub(super) fn active(&self, object: ObjectId) -> bool {
        self.yaw.contains_key(&object)
    }

    pub(super) fn partner(&self, object: ObjectId) -> Option<ObjectId> {
        self.partners.get(&object).copied()
    }

    pub(super) fn weight(&self, object: ObjectId) -> f32 {
        self.strength.get(&object).copied().unwrap_or(0.0)
    }

    pub(super) fn engaged(&self) -> bool {
        !self.partners.is_empty()
    }

    pub(super) fn participates(&self, object: ObjectId) -> bool {
        self.partners.contains_key(&object)
            || self.partners.values().any(|target| *target == object)
    }

    /// Limit gaze changes per frame in world coordinates. Every mesh of an actor shares
    /// the same swing for a named joint; none feeds its adjusted pose back into the solve.
    pub(super) fn smooth_swing(
        &mut self,
        object: ObjectId,
        joint: &str,
        parent: Quat,
        local: Quat,
        frame: u64,
        speed: f32,
    ) -> Quat {
        let target = (parent * local * parent.inverse()).normalize();
        let entry = self
            .swings
            .entry((object, joint.to_ascii_lowercase()))
            .or_insert((u64::MAX, Quat::IDENTITY));
        if entry.0 != frame {
            entry.1 = limit_swing(entry.1, target, speed.to_radians() * self.step_seconds);
            entry.0 = frame;
        }
        (parent.inverse() * entry.1 * parent).normalize()
    }

    pub(super) fn clear(&mut self) {
        self.yaw.clear();
        self.partners.clear();
        self.strength.clear();
        self.swings.clear();
    }

    /// Relinquish an actor immediately when an authored headtrack takes over.
    pub(super) fn clear_actor(&mut self, object: ObjectId) {
        self.yaw.remove(&object);
        self.partners.remove(&object);
        self.strength.remove(&object);
        self.swings.retain(|(actor, _), _| *actor != object);
    }

    pub(super) fn advance(
        &mut self,
        world: &World,
        pairs: impl Iterator<Item = (ObjectId, ObjectId)>,
        dt: f32,
    ) {
        self.advance_targets(
            world,
            pairs.flat_map(|(speaker, listener)| [(speaker, listener), (listener, speaker)]),
            dt,
        );
    }

    /// Update only the named actors, leaving the speaker's authored facial performance alone.
    pub(super) fn advance_targets(
        &mut self,
        world: &World,
        pairs: impl Iterator<Item = (ObjectId, ObjectId)>,
        dt: f32,
    ) {
        self.advance_targets_with_heights(world, pairs, &HashMap::default(), dt);
    }

    /// Inferred dialogue gaze targets the other actor's approximate eye height. Heights come
    /// from their appearance; the bounded pitch is only an optional visual approximation.
    pub(super) fn advance_targets_with_heights(
        &mut self,
        world: &World,
        pairs: impl Iterator<Item = (ObjectId, ObjectId)>,
        heights: &HashMap<ObjectId, f32>,
        dt: f32,
    ) {
        self.step_seconds = dt.clamp(0.0, 0.1);
        let mut targets = HashMap::default();
        for (actor, target) in pairs {
            if let Some(yaw) = yaw_to(world, actor, target, self.dialogue) {
                let pitch = if !self.dialogue {
                    0.0
                } else {
                    world
                        .object(actor)
                        .zip(world.object(target))
                        .map_or(0.0, |(a, b)| {
                            let delta = Vec3::from_array(b.position) - Vec3::from_array(a.position);
                            let eye = |id| heights.get(&id).copied().unwrap_or(1.7) * 0.9;
                            eye_pitch(delta, eye(actor), eye(target))
                        })
                };
                targets.insert(actor, (yaw, pitch));
                if self
                    .partners
                    .insert(actor, target)
                    .is_some_and(|old| old != target)
                {
                    self.strength.insert(actor, 0.0);
                }
                let strength = self.strength.entry(actor).or_insert(0.0);
                *strength = (*strength + 4.0 * dt).min(1.0);
                self.yaw.entry(actor).or_insert([0.0; 3]);
            }
        }
        self.strength.retain(|object, value| {
            if !targets.contains_key(object) {
                *value = (*value - 4.0 * dt).max(0.0);
            }
            *value > 0.0
        });
        self.swings
            .retain(|(actor, _), _| self.strength.contains_key(actor));
        self.partners.retain(|actor, target| {
            self.strength.contains_key(actor)
                && world.object(*target).is_some()
                && !world.is_dead(*target)
        });
        self.yaw.retain(|object, [head, eyes, pitch]| {
            if world.object(*object).is_none() || world.is_dead(*object) {
                return false;
            }
            let (target, pitch_target) = targets.get(object).copied().unwrap_or_default();
            *head = self.head.map_or(0.0, |c| c.advance(*head, target, dt));
            *eyes = self
                .eyes
                .map_or(0.0, |c| c.advance(*eyes, target - *head, dt));
            let delta = pitch_target - *pitch;
            *pitch += delta.clamp(-45.0 * dt, 45.0 * dt);
            self.strength.contains_key(object)
                || targets.contains_key(object)
                || *head != 0.0
                || *eyes != 0.0
                || pitch.abs() > 0.01
        });
    }

    pub(super) fn layers(
        &self,
        library: &mut Library,
        tree: Option<&str>,
        object: ObjectId,
        skeleton: &Skeleton,
    ) -> [Option<(Arc<AnimData>, f32)>; 2] {
        let yaw = self.yaw.get(&object).copied().unwrap_or_default();
        [(self.head, yaw[0], false), (self.eyes, yaw[1], true)].map(|(controller, yaw, is_eye)| {
            let controller = controller.filter(|_| {
                yaw != 0.0
                    || (self.dialogue && self.yaw.get(&object).is_some_and(|v| v[2].abs() >= 0.5))
            })?;
            let state = library.state_of_id(controller.state)?.to_owned();
            let clip = library.in_tree(tree?, &state)?.clip;
            let clip = if self.dialogue {
                let mut cache = self.eye_clips.borrow_mut();
                let pitch = self.yaw.get(&object).map_or(0, |v| {
                    (v[2] * if is_eye { 0.65 } else { 0.35 }).round() as i32
                });
                let key = format!("{}:{}:{:p}:{pitch}:{is_eye}", clip.name, object.0, skeleton);
                Arc::clone(cache.entry(key).or_insert_with(|| {
                    let mut eyes = (*clip).clone();
                    eyes.tracks.retain(|t| {
                        if is_eye {
                            t.bone.eq_ignore_ascii_case("eye_Left")
                                || t.bone.eq_ignore_ascii_case("eye_Right")
                        } else {
                            t.bone.eq_ignore_ascii_case("head")
                                || t.bone.eq_ignore_ascii_case("neck")
                        }
                    });
                    // Convert the model's horizontal pitch axis into each eye parent's bind
                    // frame. Applying a bounded swing around that axis avoids rotation about
                    // the viewing axis; facial and authored eye channels still win later.
                    for track in &mut eyes.tracks {
                        if let Some(node) = skeleton
                            .nodes
                            .iter()
                            .find(|n| n.name.eq_ignore_ascii_case(&track.bone))
                        {
                            let mut parent = node.parent;
                            let mut rotation = Quat::IDENTITY;
                            while let Some(i) = parent {
                                let n = &skeleton.nodes[i];
                                rotation = Quat::from_array(n.bind.rotation) * rotation;
                                parent = n.parent;
                            }
                            let axis = rotation.inverse() * Vec3::X;
                            let swing = Quat::from_axis_angle(
                                axis.normalize_or_zero(),
                                (pitch as f32).to_radians(),
                            );
                            for (_, q) in &mut track.rotations {
                                *q = (swing * Quat::from_array(*q)).normalize().to_array();
                            }
                        }
                    }
                    eyes.index = Default::default();
                    Arc::new(eyes)
                }))
            } else {
                clip
            };
            let t = controller.time(&clip, yaw);
            Some((clip, t))
        })
    }
}

fn yaw_to(world: &World, actor: ObjectId, target: ObjectId, dialogue: bool) -> Option<f32> {
    let to = world.object(target)?;
    let from = world.object(actor)?;
    if world.is_dead(target)
        || from.area.or(world.current_area()) != to.area.or(world.current_area())
    {
        return None;
    }
    let offset = Vec3::from_array(to.position) - Vec3::from_array(from.position);
    let local = Quat::from_array(from.orientation).inverse() * offset;
    // 0x6cad80 rejects targets behind the actor. Model forward is +Y.
    (dialogue || local.y > 0.0).then(|| (-local.x).atan2(local.y).to_degrees())
}

/// Pitch in model space from one eye height to the other, bounded to avoid extreme eye rotation.
fn eye_pitch(offset: Vec3, from_eye: f32, to_eye: f32) -> f32 {
    (offset.z + to_eye - from_eye)
        .atan2(offset.truncate().length())
        .to_degrees()
        .clamp(-12.0, 12.0)
}

#[cfg(test)]
mod pitch_tests {
    use super::*;
    #[test]
    fn eye_height_pitch_is_signed_and_bounded() {
        assert_eq!(eye_pitch(Vec3::Y, 1.6, 1.6), 0.0);
        assert_eq!(eye_pitch(Vec3::Y, 1.6, 0.8), -12.0);
        assert_eq!(eye_pitch(Vec3::Y, 0.8, 1.6), 12.0);
        let q = Quat::from_axis_angle(Vec3::X, eye_pitch(Vec3::Y, 1.6, 0.8).to_radians());
        assert!((q.length() - 1.0).abs() < 1e-6);
        assert!((q * Vec3::Y).z < 0.0);
        assert!((q * Vec3::Y).x.abs() < 1e-6);
    }
}

fn limit_swing(current: Quat, target: Quat, max_angle: f32) -> Quat {
    let angle = current.angle_between(target);
    if angle <= 1e-6 {
        target
    } else {
        current
            .slerp(target, (max_angle / angle).clamp(0.0, 1.0))
            .normalize()
    }
}

/// A posed eye in world coordinates. The optical axis comes from bind-frame geometry;
/// the parent rotation converts a no-roll world swing into a local bone rotation.
#[derive(Clone, Copy, Debug)]
pub(super) struct PosedEye {
    pub position: Vec3,
    pub forward: Vec3,
    pub neutral_forward: Vec3,
    pub up: Vec3,
    pub parent_rotation: Quat,
}

/// Aim at the other actor's eye midpoint, relative to the pose without procedural gaze.
pub(super) fn eye_swing(eye: PosedEye, target: Vec3) -> Option<Quat> {
    let forward = eye.forward.try_normalize()?;
    let to = (target - eye.position).try_normalize()?;
    let neutral = eye.neutral_forward.try_normalize()?;
    let right = neutral.cross(eye.up).try_normalize()?;
    let up = right.cross(neutral).try_normalize()?;
    let f = to.dot(neutral);
    if f <= 0.0 {
        return None;
    }
    let yaw = to
        .dot(right)
        .atan2(f)
        .clamp(-20f32.to_radians(), 20f32.to_radians());
    let pitch = to
        .dot(up)
        .atan2((f * f + to.dot(right).powi(2)).sqrt())
        .clamp(-10f32.to_radians(), 10f32.to_radians());
    let yawed = Quat::from_axis_angle(up, -yaw);
    let pitched = Quat::from_axis_angle(yawed * right, pitch);
    let aimed = pitched * yawed * neutral;
    let swing = Quat::from_rotation_arc(forward, aimed);
    Some((eye.parent_rotation.inverse() * swing * eye.parent_rotation).normalize())
}

#[cfg(test)]
mod posed_eye_tests {
    use super::*;
    #[test]
    fn swing_moves_resulting_optical_axis_toward_target_and_respects_limits() {
        let eye = PosedEye {
            position: Vec3::ZERO,
            forward: Vec3::Y,
            neutral_forward: Vec3::Y,
            up: Vec3::Z,
            parent_rotation: Quat::IDENTITY,
        };
        for target in [Vec3::new(0.1, 1.0, -0.1), Vec3::new(-0.1, 1.0, 0.1)] {
            let swing = eye_swing(eye, target).unwrap();
            let before = eye.forward.angle_between(target);
            let after = (swing * eye.forward).angle_between(target);
            assert!(after < before * 0.01, "before {before}, after {after}");
        }
        let target = Vec3::new(1.0, 1.0, 1.0);
        let result = eye_swing(eye, target).unwrap() * eye.forward;
        assert!(result.angle_between(eye.forward) <= 23f32.to_radians());
        assert!(eye_swing(eye, -Vec3::Y).is_none());
    }
    #[test]
    fn elevated_and_mirrored_parent_frames_converge_independently() {
        for parent in [Quat::from_rotation_z(0.7), Quat::from_rotation_y(-1.0)] {
            for x in [-0.03, 0.03] {
                let eye = PosedEye {
                    position: Vec3::new(x, 0.0, 1.0),
                    forward: Vec3::Y,
                    neutral_forward: Vec3::Y,
                    up: Vec3::Z,
                    parent_rotation: parent,
                };
                for target in [Vec3::new(0.0, 2.0, 1.2), Vec3::new(0.0, 2.0, 0.8)] {
                    let local = eye_swing(eye, target).unwrap();
                    let result = parent * local * parent.inverse() * eye.forward;
                    assert!(result.angle_between(target - eye.position) < 0.001);
                }
            }
        }
        let eye = PosedEye {
            position: Vec3::ZERO,
            forward: Vec3::Z,
            neutral_forward: Vec3::Z,
            up: Vec3::Z,
            parent_rotation: Quat::IDENTITY,
        };
        assert!(eye_swing(eye, Vec3::Z).is_none());
    }
    #[test]
    fn upward_gaze_is_limited_from_the_head_even_when_the_eyes_start_raised() {
        let head = Quat::from_rotation_y(0.6);
        let eye = PosedEye {
            position: Vec3::ZERO,
            forward: head * Quat::from_rotation_x(14f32.to_radians()) * Vec3::Y,
            neutral_forward: head * Vec3::Y,
            up: head * Vec3::Z,
            parent_rotation: head,
        };
        let local = eye_swing(eye, head * Vec3::new(0.0, 1.0, 1.0)).unwrap();
        let aimed = head * local * head.inverse() * eye.forward;
        assert!((aimed.angle_between(eye.neutral_forward).to_degrees() - 10.0).abs() < 0.01);
    }

    #[test]
    fn swing_speed_limit_tracks_a_moving_target_without_overshoot() {
        let target = Quat::from_rotation_z(30f32.to_radians());
        let first = limit_swing(Quat::IDENTITY, target, 6f32.to_radians());
        assert!((Quat::IDENTITY.angle_between(first).to_degrees() - 6.0).abs() < 0.01);
        let moved = Quat::from_rotation_z(-30f32.to_radians());
        let next = limit_swing(first, moved, 6f32.to_radians());
        assert!(first.angle_between(next).to_degrees() <= 6.01);
        assert!(next.angle_between(moved) < first.angle_between(moved));
        let final_pose = limit_swing(next, moved, 60f32.to_radians());
        assert!(final_pose.angle_between(moved) < 0.001);
    }
}
