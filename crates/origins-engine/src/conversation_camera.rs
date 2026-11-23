//! The camera of a conversation: an over-the-shoulder shot that keeps both speakers in sight.
//!
//! Candidate shots are tried in a fixed order ([`candidates`]). The first one whose eye sees both
//! speakers' heads, and stands in open space, is used ([`choose`]). Sight is tested with ray casts
//! against the area's collision (walls and ground) and against the boxes of the placeables, which
//! are not in the collision ([`AreaSight`], [`bounds`]). The camera keeps its shot for the talk,
//! and chooses again only when a speaker moves ([`MOVED`]). It moves to a new shot over a few
//! tenths of a second ([`approach`]).
//!
//! The lines of a `.dlg` carry their camera as an embedded cutscene (actors named "Primary
//! Camera" and "Secondary Camera", with `JumpToCamera` actions naming a stage camera). Pass 771:
//! the camera actor's own final place is the stage camera's place (all 12,805 line cuts whose stage
//! names the camera), and the stage's `actor1` and `actor2` are the hero and the NPC, so the authored
//! shot is the camera carried onto the speakers ([`authored_shot`]). The computed shots below are the
//! fallback for a talk none of whose lines carries a cut, and for the stage-less cases.

use dragonage::physics::Collision;
use glam::Vec3;
use viewer::camera::Camera;
use viewer::scene::{Aabb, Scene};

#[cfg(test)]
#[path = "focus_study.rs"]
mod focus_study;

/// Height of a speaker's head above its feet, in metres.
pub const HEAD_HEIGHT: f32 = 1.6;
/// Metres a speaker can move before the shot is chosen again.
pub const MOVED: f32 = 0.5;
/// Speakers this close (metres apart) are a conversation; farther apart, the check of a shot's
/// eye starts at the speaker it looks at.
const NEAR_SPEAKERS: f32 = 8.0;
/// A ray that ends this close to its target does not count as blocked, in metres.
const END_MARGIN: f32 = 0.15;
/// The eye must be this high above the floor under it, in metres.
const MIN_CLEARANCE: f32 = 0.3;
/// Distances of the camera from its look point, in metres. The first is the shot used before.
const DISTANCES: [f32; 3] = [2.6, 2.0, 3.4];
/// Eye elevations above the look point, in degrees. At 2.6 m, 5 degrees is the shot used before.
const ELEVATIONS: [f32; 2] = [5.0, 15.0];
/// Angles of the camera off the line between the speakers, in degrees. The first is the side the
/// shot used before was on.
const SIDES: [f32; 2] = [20.0, -20.0];
/// How fast the camera moves to a new shot, per second: about 95% of the way in 0.75 s.
const APPROACH_RATE: f32 = 4.0;
/// Two shots this close (in metres) are the same shot.
const SETTLED: f32 = 0.005;

/// A line cut's camera in its stage's space, with the stage places `actor1` (the hero) and `actor2` (the NPC) that
/// carry the stage onto the two speakers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Authored {
    pub position: Vec3,
    pub orientation: glam::Quat,
    pub actor1: Vec3,
    pub actor2: Vec3,
    pub fov_y: Option<f32>,
    /// A camera selected through an actor place stays anchored there without stretching the stage.
    pub stage_owner: Option<bool>,
}

/// The authored camera of a line cut in `stage` (`stage.places` named `actor1` and `actor2`). None when the stage lacks
/// either place.
pub fn authored(
    place: &dragonage::cutscene::AuthoredCamera,
    stage: &dragonage::cutscene::Stage,
    camera: &str,
) -> Option<Authored> {
    let at = |name: &str| {
        stage
            .places
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .map(|p| Vec3::from(p.position))
    };
    let selected = stage.camera(camera).or_else(|| {
        let p = stage.places.iter().find(|p| p.name.eq_ignore_ascii_case(camera))?;
        stage.camera(&p.tag)
    });
    Some(Authored {
        position: Vec3::from(selected.map_or(place.position, |c| c.position)),
        orientation: glam::Quat::from_array(selected.map_or(place.orientation, |c| c.orientation)).normalize(),
        actor1: at("actor1")?,
        actor2: at("actor2")?,
        fov_y: selected.map(|c| c.fov)
            .filter(|fov| fov.is_finite() && (1.0..179.0).contains(fov))
            .map(f32::to_radians),
        stage_owner: selected.and_then(|_| {
            if camera.eq_ignore_ascii_case("actor2") { Some(true) }
            else if camera.eq_ignore_ascii_case("actor1") { Some(false) }
            else { None }
        }),
    })
}

/// The smallest and largest factor the stage's distance between its two speakers is scaled by to meet the speakers' own.
/// GUESSED: the stages put the speakers 1 m (`acl_1p`) or 2 m (`2p_200_*`) apart, and the exe's placement of a line cut's
/// stage (the cut's own origin) is not decoded; the scale keeps the authored framing when the speakers stand nearer or
/// farther apart, and the limits keep a far-off speaker from pushing the camera across the map.
const STAGE_SCALE: (f32, f32) = (0.6, 2.5);

/// The authored shot carried onto the speakers' feet `hero` and `npc`: the stage is turned about Z so that its
/// `actor1` to `actor2` line lies along the speakers', scaled by their distance ratio ([`STAGE_SCALE`]) and moved so
/// `actor1` stands on the hero (heights are kept). The camera looks along its +Y; the look point is the head of the speaker the camera
/// points at most nearly, along that line (at least 1 m), so the depth of field's focus falls on a speaker.
pub fn authored_shot(a: &Authored, hero: Vec3, npc: Vec3) -> Shot {
    let (sd, wd) = ((a.actor2 - a.actor1).truncate(), (npc - hero).truncate());
    let (yaw, scale) = if sd.length() < 1e-3 || wd.length() < 1e-3 {
        (0.0, 1.0)
    } else {
        (
            wd.y.atan2(wd.x) - sd.y.atan2(sd.x),
            (wd.length() / sd.length()).clamp(STAGE_SCALE.0, STAGE_SCALE.1),
        )
    };
    let turn = glam::Quat::from_rotation_z(yaw);
    let (origin, anchor, scale) = match a.stage_owner {
        Some(true) => (npc, a.actor2, 1.0),
        Some(false) => (hero, a.actor1, 1.0),
        None => (hero, a.actor1, scale),
    };
    let d = a.position - anchor;
    let planar = turn * Vec3::new(d.x, d.y, 0.0) * scale;
    let eye = Vec3::new(origin.x + planar.x, origin.y + planar.y, origin.z + d.z);
    let forward = turn * (a.orientation * Vec3::Y);
    // The speaker the camera points at most nearly is the one it frames
    let reach = [hero, npc]
        .iter()
        .map(|feet| *feet + Vec3::Z * HEAD_HEIGHT - eye)
        .max_by(|a, b| {
            let cos = |v: &Vec3| forward.dot(v.normalize_or_zero());
            cos(a).total_cmp(&cos(b))
        })
        .map_or(1.0, |to_head| forward.dot(to_head).max(1.0));
    Shot {
        eye,
        look: eye + forward * reach,
    }
}

/// Where a shot's camera stands and what it looks at, in world metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shot {
    pub eye: Vec3,
    pub look: Vec3,
}

/// Stage camera FOV is converted by the viewport aspect: in the retail 16:9 Eamon
/// shot, the stage's 40 degrees produces a 22.5 degree vertical projection.
pub fn stage_vertical_fov(fov: f32, size: (u32, u32)) -> f32 {
    fov * size.1.max(1) as f32 / size.0.max(1) as f32
}

/// Place actor1 at the authored distance from actor2, preserving their current bearing.
pub fn staged_actor1(a: &Authored, hero: Vec3, npc: Vec3) -> Option<Vec3> {
    let delta = (hero - npc).truncate();
    let distance = (a.actor1 - a.actor2).truncate().length();
    if delta.length() < 1e-3 || distance < 1e-3 {
        return None;
    }
    let p = npc.truncate() + delta.normalize() * distance;
    Some(Vec3::new(p.x, p.y, npc.z + a.actor1.z - a.actor2.z))
}

/// The shot of a talk, and the speakers' head points it was chosen for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChosenShot {
    pub shot: Shot,
    pub heads: [Vec3; 2],
}

/// A gentle focus pull for automatically framed conversations. Explicit cuts reset it, and
/// authored depth-of-field tracks bypass it entirely.
#[derive(Debug, Default)]
pub struct FocusPull {
    focus: Option<f32>,
}

impl FocusPull {
    pub fn reset(&mut self) {
        self.focus = None;
    }

    pub fn update(&mut self, target: f32, dt: f32) -> f32 {
        let target = target.max(0.1);
        let focus = self.focus.map_or(target, |previous| {
            previous + (target - previous) * (1.0 - (-dt.max(0.0) / 0.55).exp())
        });
        self.focus = Some(focus);
        focus
    }

    pub fn current(&self) -> Option<f32> {
        self.focus
    }
}

/// The depth of field of a conversation line: the `da_dof` its embedded cut gives its camera (focus distance, focal
/// radius, near fade, far fade, max blur; `dragonage::cutscene::LineShot::dof`), with the focus put on the look point.
/// The authored focus belongs to the authored camera, which is not reproduced (the shot here is computed), while the
/// radius and the fades are the cut's own.
pub fn dof(shot: Shot, authored: [f32; 5], size: (u32, u32)) -> viewer::dof::DofParams {
    let [_, focal_radius, near_fade, far_fade, max_blur] = authored;
    viewer::dof::DofParams {
        focus: shot.eye.distance(shot.look).max(0.1),
        focal_radius,
        near_fade,
        far_fade,
        max_blur,
        size,
    }
}

/// `conversation_dof_values.gda` (pass 736) has 7 rows, keys 1 to 6 and 8, over `conversation_dof_parameters.gda`'s
/// FocalRadius, WeightBlur, ArtifactBlur, NearFade, FarFade, MaxBlur and RenderBlurRadius: (20, 13, 0.15, 1.3, 5, 50, 1, 0)
/// for key 1, narrowing to (1, 1, 1, 1.3, 1, 1, 1, 0) for key 5 and (0.5, 1, 1, 1.3, 1, 1, 1, 0) for key 6; key 8 is
/// (-1, 8, 0.5, 1.3, 1, 20, 1, 0). `camera_selection.gda` names two shots, Close Up (0.95) and Wide (0.05). Which row the
/// exe picks per shot is unread (its update `0x68ddd0` sets `focus` from the camera-to-target distance each frame in a live
/// conversation and calls `0x8e9eb7`), so only the default below is taken from them.
/// The depth of field of a live conversation whose lines carry no authored `da_dof` (GUESSED, from row 4 above: a
/// sharp radius of 2 m, fades of 1.3 m and 2 m, full blur). The exe sets the focus each frame in such a talk.
pub const DEFAULT_TALK_DOF: [f32; 5] = [0.0, 2.0, 1.3, 2.0, 1.0];

impl Shot {
    /// The camera of this shot: an orbit about its look point, as [`Camera::orbit`] takes it.
    pub fn camera(self, far_radius: f32) -> Camera {
        let back = self.look - self.eye;
        let dist = back.length().max(1e-3);
        let yaw = back.y.atan2(back.x).to_degrees();
        let elevation = (-back.z / dist).clamp(-1.0, 1.0).asin().to_degrees();
        Camera::orbit(self.look, yaw, elevation, dist, far_radius)
    }
}

/// Whom a named stage camera looks at (see [`style`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Look {
    /// The computed default: the NPC first, then the hero.
    #[default]
    Default,
    /// `actor1`, the hero (the stage place the cut's PLAYER jumps to).
    Hero,
    /// `actor2`, the NPC (the stage place the cut's OWNER jumps to).
    Npc,
    /// A wide or group shot: both speakers, looking at the point between them.
    Both,
}

/// What a line cut's stage camera name asks of the computed shot. The stage cameras are not in the install (no `.stg`
/// defines the embedded cuts' names), so the meaning is read from the names, which follow a convention: `actor1` and
/// `actor2` are the two speakers (pass 647: PLAYER and OWNER jump to the stage places of those names), `cam_actor2_cu`
/// a close-up on one, `cam_actor2_wide`, `cam_wide`, `cam_all` and `*_group` a shot of both, `_inverse` and `_reverse`
/// the opposite side. A name outside that vocabulary (`cam2_1_2`, a character's own name) keeps the default shot.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Style {
    pub look: Look,
    /// The camera stands on the other side.
    pub flip: bool,
    /// The camera is closer (a close-up) or farther (a wide shot) than the default, as a factor of its distance.
    pub distance: f32,
}

/// The [`Style`] a stage camera `name` asks for.
pub fn style(name: &str) -> Style {
    let lower = name.to_ascii_lowercase();
    let words: Vec<&str> = lower.split('_').collect();
    let has = |w: &str| words.contains(&w);
    // A word with a number after it names the same thing (`alt_player1`, `pc2`)
    let has_numbered = |w: &str| {
        words.iter().any(|word| {
            word.strip_prefix(w)
                .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
        })
    };
    // Pass 732: a name that is three numbers (`1_2_1`, `2_1_3`, `cam2_1_2`: about 330 digit-only kinds and 1,556 `cam2_1_2`)
    // frames the speaker its last number names, 1 the hero and 2 the NPC (GUESSED from the convention of `actor1` and `actor2`
    // and of an over-the-shoulder shot; the first two numbers, the take and the speaker the camera stands behind, are not
    // read, since the default shot already stands behind the other speaker). A 3 or more keeps the default.
    let digits = |w: &str| !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit());
    let numbered_triple = words.len() == 3
        && digits(words[1])
        && digits(words[2])
        && (digits(words[0]) || words[0].strip_prefix("cam").is_some_and(digits));
    let look = if numbered_triple && words[2] == "1" {
        Look::Hero
    } else if numbered_triple && words[2] == "2" {
        Look::Npc
    } else if has("wide") || has("all") || has("group") || has("both") {
        Look::Both
    } else if has_numbered("actor1") || has_numbered("player") || has_numbered("pc") {
        Look::Hero
    } else if has_numbered("actor2") || has_numbered("owner") || has_numbered("npc") {
        Look::Npc
    } else {
        Look::Default
    };
    let distance = if look == Look::Both {
        WIDE
    } else if has("cu") || has("closeup") || has("close") {
        CLOSE
    } else {
        1.0
    };
    Style {
        look,
        flip: has("inverse") || has("reverse"),
        distance,
    }
}

/// The distance factor of a wide shot, and of a close-up.
const WIDE: f32 = 1.6;
const CLOSE: f32 = 0.75;

/// The candidate shots for two speakers' head points, in the order they are tried. For each
/// look point (the NPC's head, then the hero's), the camera is on the other speaker's side: over
/// the shoulder of the one who is not looked at. Then come the sides, the distances and the
/// elevations, so the first candidate is the shot used before this module.
#[cfg(test)]
pub fn candidates(hero: Vec3, npc: Vec3) -> Vec<Shot> {
    candidates_styled(Style::default(), hero, npc)
}

/// [`candidates`] for a line cut's camera [`Style`]: the look point it asks for comes first (the rest follow as
/// fallbacks for a view that is blocked), on the side it asks for, at its distance.
pub fn candidates_styled(style: Style, hero: Vec3, npc: Vec3) -> Vec<Shot> {
    let mut shots = Vec::with_capacity(3 * SIDES.len() * DISTANCES.len() * ELEVATIONS.len());
    let middle = (hero + npc) / 2.0;
    // A wide shot stands to the side of the line between the speakers, looking across it at the middle
    let across = {
        let line = horizontal_unit(npc - hero);
        middle + Vec3::new(-line.y, line.x, 0.0)
    };
    let pairs: Vec<(Vec3, Vec3)> = match style.look {
        Look::Default | Look::Npc => vec![(npc, hero), (hero, npc)],
        Look::Hero => vec![(hero, npc), (npc, hero)],
        Look::Both => vec![(middle, across), (npc, hero), (hero, npc)],
    };
    let factor = if style.distance > 0.0 {
        style.distance
    } else {
        1.0
    };
    let mut sides = SIDES;
    if style.flip {
        sides.reverse();
    }
    for (look, other) in pairs {
        let away = horizontal_unit(other - look);
        for side in sides {
            let (sin, cos) = side.to_radians().sin_cos();
            let dir = Vec3::new(
                away.x * cos - away.y * sin,
                away.x * sin + away.y * cos,
                0.0,
            );
            for dist in DISTANCES {
                for elevation in ELEVATIONS {
                    let (sin, cos) = elevation.to_radians().sin_cos();
                    let dist = dist * factor;
                    let eye = look + dir * (dist * cos) + Vec3::Z * (dist * sin);
                    shots.push(Shot { eye, look });
                }
            }
        }
    }
    shots
}

/// The horizontal direction of `v`, or +X when there is none.
fn horizontal_unit(v: Vec3) -> Vec3 {
    let flat = Vec3::new(v.x, v.y, 0.0).normalize_or_zero();
    if flat == Vec3::ZERO {
        Vec3::X
    } else {
        flat
    }
}

/// What the camera's sight is tested against.
pub trait Sight {
    /// Whether a wall or the ground stands between two points, the ends not counted.
    fn wall_between(&self, from: Vec3, to: Vec3) -> bool;
    /// Whether a placeable stands between two points, the ends not counted.
    fn prop_between(&self, from: Vec3, to: Vec3) -> bool;
    /// The height of the floor under `(x, y)` at or below `z`, if there is one.
    fn floor_below(&self, x: f32, y: f32, z: f32) -> Option<f32>;
}

/// The cost of the tests a shot fails, zero when it passes them all. A speaker whose head the eye
/// cannot see costs one, or two when it is the speaker the shot looks at, so that a shot which
/// shows the speaker is kept over one that shows only the other. An eye under the floor, or inside
/// a wall (the midpoint of the speakers must see the eye), costs two.
pub fn failures(sight: &impl Sight, shot: Shot, heads: [Vec3; 2]) -> u32 {
    let mut cost = 0;
    for head in heads {
        if sight.wall_between(shot.eye, head) || sight.prop_between(shot.eye, head) {
            cost += if head.distance(shot.look) < 1e-3 {
                2
            } else {
                1
            };
        }
    }
    let eye = shot.eye;
    let on_floor = sight
        .floor_below(eye.x, eye.y, eye.z)
        .is_some_and(|floor| eye.z - floor >= MIN_CLEARANCE);
    // The ray starts at the speakers' midpoint, which is open space when they stand close. Far
    // apart, the midpoint can be behind a hill that neither speaker is behind, so the ray starts at
    // the speaker the shot looks at instead.
    let from = if heads[0].distance(heads[1]) <= NEAR_SPEAKERS {
        (heads[0] + heads[1]) * 0.5
    } else {
        shot.look
    };
    if !on_floor || sight.wall_between(from, eye) {
        cost += 2;
    }
    cost
}

/// The index of the first candidate with no failed test. If none has, the one with the lowest cost
/// (the first of those). `shots` must not be empty.
pub fn choose(sight: &impl Sight, shots: &[Shot], heads: [Vec3; 2]) -> usize {
    let mut best = (u32::MAX, 0);
    for (index, &shot) in shots.iter().enumerate() {
        let failed = failures(sight, shot, heads);
        if failed == 0 {
            return index;
        }
        if failed < best.0 {
            best = (failed, index);
        }
    }
    best.1
}

/// The area's collision and the boxes of its placeables, as the sight of a conversation.
pub struct AreaSight<'a> {
    pub collision: &'a Collision,
    pub props: &'a [Aabb],
}

impl Sight for AreaSight<'_> {
    fn wall_between(&self, from: Vec3, to: Vec3) -> bool {
        let delta = to - from;
        let len = delta.length();
        if len < 1e-4 {
            return false;
        }
        self.collision
            .ray_cast(from.to_array(), delta.to_array())
            .is_some_and(|hit| hit.distance < len - END_MARGIN)
    }

    fn prop_between(&self, from: Vec3, to: Vec3) -> bool {
        self.props
            .iter()
            .any(|box_| segment_hits_box(from, to, box_))
    }

    fn floor_below(&self, x: f32, y: f32, z: f32) -> Option<f32> {
        self.collision.floor_height(x, y, z)
    }
}

/// Whether the segment from `from` to `to` passes through the box, the ends not counted.
fn segment_hits_box(from: Vec3, to: Vec3, box_: &Aabb) -> bool {
    let delta = to - from;
    let len = delta.length();
    if len < 1e-4 {
        return false;
    }
    let (mut enter, mut exit) = (0.0f32, 1.0f32);
    for axis in 0..3 {
        let (origin, step) = (from[axis], delta[axis]);
        let (lo, hi) = (box_.min[axis], box_.max[axis]);
        if step.abs() < 1e-9 {
            if origin < lo || origin > hi {
                return false;
            }
        } else {
            let (t0, t1) = ((lo - origin) / step, (hi - origin) / step);
            enter = enter.max(t0.min(t1));
            exit = exit.min(t0.max(t1));
            if enter > exit {
                return false;
            }
        }
    }
    let margin = END_MARGIN / len;
    exit > margin && enter < 1.0 - margin
}

/// The bounds in world space of the given draws of a scene, or None when they have no vertices.
pub fn bounds(scene: &Scene, draws: impl IntoIterator<Item = usize>) -> Option<Aabb> {
    let mut aabb = Aabb::EMPTY;
    let mut any = false;
    for index in draws {
        // A draw's box is the box of its placed vertices, so the union is the box of them all
        if let Some(draw) = scene.draw_bounds(index) {
            aabb.include(draw.min);
            aabb.include(draw.max);
            any = true;
        }
    }
    any.then_some(aabb)
}

/// The shot a camera moves to from `from`, `dt` seconds on.
pub fn approach(from: Shot, goal: Shot, dt: f32) -> Shot {
    let k = 1.0 - (-APPROACH_RATE * dt.max(0.0)).exp();
    Shot {
        eye: from.eye.lerp(goal.eye, k),
        look: from.look.lerp(goal.look, k),
    }
}

/// Whether two shots are the same shot, to the precision a camera can show.
pub fn settled(a: Shot, b: Shot) -> bool {
    a.eye.distance(b.eye) < SETTLED && a.look.distance(b.look) < SETTLED
}

#[cfg(test)]
mod tests {
    #[test]
    fn focus_pull_smooths_and_resets_on_cuts() {
        let mut pull = super::FocusPull::default();
        assert_eq!(pull.update(2.0, 0.1), 2.0);
        let halfway = pull.update(6.0, 0.55);
        assert!(halfway > 2.0 && halfway < 6.0);
        assert_eq!(pull.update(8.0, 0.0), halfway);
        pull.reset();
        assert_eq!(pull.update(6.0, 0.1), 6.0);
    }
    use super::*;

    const FAR: f32 = 300.0;

    /// A sight of boxes: walls block sight and props block sight, the floor is flat at `floor`.
    struct Boxes {
        walls: Vec<Aabb>,
        props: Vec<Aabb>,
        floor: f32,
    }

    impl Sight for Boxes {
        fn wall_between(&self, from: Vec3, to: Vec3) -> bool {
            self.walls.iter().any(|b| segment_hits_box(from, to, b))
        }

        fn prop_between(&self, from: Vec3, to: Vec3) -> bool {
            self.props.iter().any(|b| segment_hits_box(from, to, b))
        }

        fn floor_below(&self, _x: f32, _y: f32, z: f32) -> Option<f32> {
            (z >= self.floor).then_some(self.floor)
        }
    }

    fn open() -> Boxes {
        Boxes {
            walls: Vec::new(),
            props: Vec::new(),
            floor: 0.0,
        }
    }

    fn block(min: [f32; 3], max: [f32; 3]) -> Aabb {
        Aabb {
            min: Vec3::from(min),
            max: Vec3::from(max),
        }
    }

    /// Hero at the origin, NPC 6 m along +X. Their heads are at 1.6 m, and those are the heads
    /// the shots are made for.
    fn speakers() -> ([Vec3; 2], Vec<Shot>) {
        let heads = [
            Vec3::new(0.0, 0.0, HEAD_HEIGHT),
            Vec3::new(6.0, 0.0, HEAD_HEIGHT),
        ];
        (heads, candidates(heads[0], heads[1]))
    }

    #[test]
    fn the_first_candidate_is_the_shot_used_before() {
        let (heads, shots) = speakers();
        assert_eq!(shots.len(), 24);
        let first = shots[0];
        // Over the hero's shoulder at the NPC's head, 2.6 m back at 5 degrees, on the hero's side.
        assert!(first.look.distance(heads[1]) < 1e-5);
        assert!((first.look.distance(first.eye) - 2.6).abs() < 1e-4);
        let elevation = (first.eye.z - first.look.z).atan2(2.6 * 5f32.to_radians().cos());
        assert!((elevation.to_degrees() - 5.0).abs() < 0.01);
        assert!(first.eye.x > 3.0 && first.eye.x < 6.0);
        // Its side: 20 degrees off the line between the speakers, toward -Y.
        assert!((first.eye.y + 2.6 * 20f32.to_radians().sin()).abs() < 0.05);
    }

    #[test]
    fn the_camera_of_a_shot_looks_at_its_look_point() {
        let shot = Shot {
            eye: Vec3::new(1.0, -2.0, 1.8),
            look: Vec3::new(4.0, 3.0, 1.6),
        };
        let camera = shot.camera(FAR);
        assert!(camera.eye.distance(shot.eye) < 1e-4);
        let to_look = (shot.look - shot.eye).normalize();
        assert!(camera.forward().distance(to_look) < 1e-4);
    }

    #[test]
    fn open_space_takes_the_first_candidate() {
        let (heads, shots) = speakers();
        assert_eq!(choose(&open(), &shots, heads), 0);
    }

    #[test]
    fn a_wall_on_the_first_side_moves_the_camera_to_the_other_side() {
        let (heads, shots) = speakers();
        // A wall across the first camera's sight to the NPC, which the other side does not cross.
        let sight = Boxes {
            walls: vec![block([4.5, -0.7, 0.0], [5.0, -0.3, 3.0])],
            props: Vec::new(),
            floor: 0.0,
        };
        assert!(failures(&sight, shots[0], heads) > 0);
        let index = choose(&sight, &shots, heads);
        // Same look point and distance, the other side: index 6 (side -20, 2.6 m, 5 degrees).
        assert_eq!(index, 6);
        assert_eq!(failures(&sight, shots[index], heads), 0);
    }

    #[test]
    fn a_crate_on_the_line_of_sight_is_an_occluder() {
        let (heads, shots) = speakers();
        // A placeable box between the first camera and the NPC: the walls are not involved.
        let sight = Boxes {
            walls: Vec::new(),
            props: vec![block([4.4, -0.8, 0.0], [5.1, -0.2, 2.0])],
            floor: 0.0,
        };
        assert!(failures(&sight, shots[0], heads) > 0);
        let index = choose(&sight, &shots, heads);
        assert_ne!(index, 0);
        assert_eq!(failures(&sight, shots[index], heads), 0);
    }

    #[test]
    fn with_no_clear_candidate_the_one_with_fewest_failures_is_taken() {
        let (heads, shots) = speakers();
        // A wall across the whole room between the speakers, so no shot sees both.
        let sight = Boxes {
            walls: vec![block([2.0, -20.0, 0.0], [4.0, 20.0, 3.0])],
            props: Vec::new(),
            floor: 0.0,
        };
        let index = choose(&sight, &shots, heads);
        let fewest = shots
            .iter()
            .map(|&s| failures(&sight, s, heads))
            .min()
            .expect("candidates");
        assert_eq!(failures(&sight, shots[index], heads), fewest);
        assert!(shots[..index]
            .iter()
            .all(|&s| failures(&sight, s, heads) > fewest));
    }

    #[test]
    fn with_no_clear_candidate_the_shot_that_shows_the_speaker_is_kept() {
        let (heads, shots) = speakers();
        // The hero is hidden from every shot by a box around the hero's head. A crate hides the
        // NPC from the first shot. The shots that look at the NPC keep it in view, with one failure.
        let sight = Boxes {
            walls: vec![block([-0.5, -0.5, 1.0], [0.5, 0.5, 2.5])],
            props: vec![block([4.4, -0.8, 0.0], [5.1, -0.2, 2.0])],
            floor: 0.0,
        };
        assert!(failures(&sight, shots[0], heads) > 1);
        let index = choose(&sight, &shots, heads);
        assert_eq!(shots[index].look, heads[1]);
        assert_eq!(failures(&sight, shots[index], heads), 1);
    }

    #[test]
    fn far_speakers_are_not_checked_at_their_midpoint() {
        let heads = [
            Vec3::new(0.0, 0.0, HEAD_HEIGHT),
            Vec3::new(40.0, 0.0, HEAD_HEIGHT),
        ];
        let shots = candidates(heads[0], heads[1]);
        // A wall across the midpoint, which no sight to the NPC crosses. The hero is behind it.
        let sight = Boxes {
            walls: vec![block([18.0, -10.0, 0.0], [22.0, 10.0, 3.0])],
            props: Vec::new(),
            floor: 0.0,
        };
        assert_eq!(failures(&sight, shots[0], heads), 1);
    }

    #[test]
    fn an_eye_inside_a_wall_or_under_the_floor_fails() {
        let (heads, shots) = speakers();
        let first = shots[0];
        let inside = Boxes {
            walls: vec![block(
                [first.eye.x - 0.5, first.eye.y - 0.5, first.eye.z - 0.5],
                [first.eye.x + 0.5, first.eye.y + 0.5, first.eye.z + 0.5],
            )],
            props: Vec::new(),
            floor: 0.0,
        };
        assert!(failures(&inside, first, heads) >= 1);
        let under = Boxes {
            walls: Vec::new(),
            props: Vec::new(),
            floor: first.eye.z + 0.1,
        };
        assert!(failures(&under, first, heads) >= 1);
    }

    #[test]
    fn a_segment_hits_a_box_between_its_ends_only() {
        let b = block([1.0, -1.0, -1.0], [2.0, 1.0, 1.0]);
        let origin = Vec3::ZERO;
        assert!(segment_hits_box(origin, Vec3::new(3.0, 0.0, 0.0), &b));
        assert!(!segment_hits_box(origin, Vec3::new(0.9, 0.0, 0.0), &b));
        assert!(!segment_hits_box(origin, Vec3::new(3.0, 5.0, 0.0), &b));
        // Starting inside the box is blocked.
        assert!(segment_hits_box(
            Vec3::new(1.5, 0.0, 0.0),
            Vec3::new(5.0, 0.0, 0.0),
            &b
        ));
    }

    #[test]
    fn approach_moves_toward_the_goal_and_settles() {
        let from = Shot {
            eye: Vec3::ZERO,
            look: Vec3::X,
        };
        let goal = Shot {
            eye: Vec3::new(0.0, 4.0, 0.0),
            look: Vec3::new(1.0, 4.0, 0.0),
        };
        assert_eq!(approach(from, goal, 0.0), from);
        let half = approach(from, goal, 0.1);
        assert!(half.eye.y > 0.0 && half.eye.y < 4.0);
        let mut shot = from;
        for _ in 0..600 {
            shot = approach(shot, goal, 1.0 / 60.0);
        }
        assert!(settled(shot, goal));
    }

    #[test]
    fn a_line_cuts_depth_of_field_focuses_on_the_shots_look_point() {
        let shot = Shot {
            eye: Vec3::new(0.0, -3.0, 1.6),
            look: Vec3::new(0.0, 1.0, 1.6),
        };
        // The authored focus (3.95 m) is dropped for the shot's own distance (4 m); the rest is the cut's
        let d = dof(shot, [3.95, 2.98, 1.0, 9.9, 0.8], (640, 480));
        assert_eq!(d.focus, 4.0);
        assert_eq!(
            (d.focal_radius, d.near_fade, d.far_fade, d.max_blur, d.size),
            (2.98, 1.0, 9.9, 0.8, (640, 480))
        );
    }

    /// A talk whose lines carry no `da_dof` still gets the table-derived default, focused on the shot's look point.
    #[test]
    fn a_talk_with_no_authored_depth_of_field_takes_the_default() {
        let shot = Shot {
            eye: Vec3::new(0.0, -2.6, 1.6),
            look: Vec3::new(0.0, 0.0, 1.6),
        };
        let d = dof(shot, DEFAULT_TALK_DOF, (640, 480));
        assert!((d.focus - 2.6).abs() < 1e-5);
        assert_eq!((d.focal_radius, d.far_fade, d.max_blur), (2.0, 2.0, 1.0));
    }

    /// A named stage camera steers the shot: `actor1` looks at the hero, `actor2` at the NPC, a wide camera at the point
    /// between them from farther off, `_inverse` stands on the other side, and a name outside the vocabulary changes
    /// nothing.
    /// Pass 732: a stage camera named by three numbers frames the speaker its last number names (1 the hero, 2 the NPC).
    #[test]
    fn a_camera_of_three_numbers_frames_the_speaker_its_last_number_names() {
        assert_eq!(style("1_2_1").look, Look::Hero);
        assert_eq!(style("2_1_2").look, Look::Npc);
        assert_eq!(style("cam2_1_2").look, Look::Npc);
        assert_eq!(style("cam1_2_1").look, Look::Hero);
        assert_eq!(style("2_1_3").look, Look::Default);
        assert_eq!(style("cam_2_1").look, Look::Default);
    }

    /// `acl_1p`'s `cam2_1_2` (actor2 at the origin, actor1 1 m along +Y; the camera behind actor1 looking along -Y), carried
    /// onto a hero 2 m south of the NPC: the camera stands behind the hero, farther back for the larger gap, looking
    /// along the line to the NPC.
    #[test]
    fn an_authored_camera_is_carried_onto_the_speakers() {
        let place = dragonage::cutscene::AuthoredCamera {
            position: [-0.82, 1.745, 1.63052],
            orientation: [-0.003863409, 0.012506463, -0.955368, 0.29512835],
            stage: "acl_1p".into(),
        };
        let stage = dragonage::cutscene::Stage {
            places: vec![
                dragonage::cutscene::StagePlace {
                    name: "actor2".into(),
                    ..Default::default()
                },
                dragonage::cutscene::StagePlace {
                    name: "actor1".into(),
                    position: [0.0, 1.0, 0.0],
                    ..Default::default()
                },
            ],
            cameras: vec![dragonage::cutscene::StageCamera {
                name: "cam2_1_2".into(),
                fov: 35.0,
                position: place.position,
                orientation: place.orientation,
                ..Default::default()
            }],
        };
        let a = authored(&place, &stage, "CAM2_1_2").expect("both places");
        assert_eq!(a.fov_y, Some(35.0_f32.to_radians()));
        assert_eq!(authored(&place, &stage, "missing").unwrap().fov_y, None);
        let (hero, npc) = (Vec3::new(10.0, 8.0, 0.5), Vec3::new(10.0, 10.0, 0.5));
        let shot = authored_shot(&a, hero, npc);
        assert!(shot.eye.y < hero.y, "behind the hero: {:?}", shot.eye);
        assert!(
            (shot.eye.z - (0.5 + 1.63052)).abs() < 1e-4,
            "height above the hero's feet"
        );
        let forward = (shot.look - shot.eye).normalize();
        assert!(forward.y > 0.7, "looks toward the NPC: {forward:?}");
        // The NPC is the speaker in front: the look point is out toward it, not at the hero
        assert!(shot.look.y > hero.y + 1.0);
        // A stage place missing: no authored shot
        let none = dragonage::cutscene::Stage::default();
        assert!(authored(&place, &none, "cam2_1_2").is_none());
    }

    #[test]
    fn close_camera_uses_owner_position_without_stretching_when_speakers_are_apart() {
        let place = dragonage::cutscene::AuthoredCamera {
            position: [0.0, 1.5, 1.6], orientation: [0.0, 0.0, 0.0, 1.0], stage: "test".into(),
        };
        let stage = dragonage::cutscene::Stage {
            places: vec![
                dragonage::cutscene::StagePlace { name: "actor1".into(), position: [0.0, 1.0, 0.0], ..Default::default() },
                dragonage::cutscene::StagePlace { name: "actor2".into(), tag: "close".into(), ..Default::default() },
            ],
            cameras: vec![dragonage::cutscene::StageCamera {
                name: "close".into(), owner: "actor2".into(), mode: 1, fov: 32.0,
                position: [0.0, 0.8, 1.7], orientation: [0.0, 0.0, 0.0, 1.0], ..Default::default()
            }],
        };
        let a = authored(&place, &stage, "actor2").unwrap();
        assert_eq!(a.fov_y, Some(32.0_f32.to_radians()));
        let npc = Vec3::new(0.0, 0.0, 0.0);
        let first = authored_shot(&a, Vec3::new(0.0, 1.0, 0.0), npc);
        let second = authored_shot(&a, Vec3::new(0.0, 3.0, 0.0), npc);
        assert!(first.eye.abs_diff_eq(second.eye, 1e-5));
        assert!((first.eye.y - 0.8).abs() < 1e-5);
        assert!(staged_actor1(&a, Vec3::new(0.0, 3.0, 0.0), npc).unwrap().abs_diff_eq(Vec3::Y, 1e-5));
    }

    #[test]
    fn stage_projection_uses_the_viewport_aspect() {
        let fov = stage_vertical_fov(40.0_f32.to_radians(), (2560, 1440));
        assert!((fov.to_degrees() - 22.5).abs() < 1e-5);
        assert!((stage_vertical_fov(40.0_f32.to_radians(), (1024, 768)).to_degrees() - 30.0).abs() < 1e-5);
    }

    #[test]
    fn a_stage_cameras_name_chooses_the_shot() {
        let (hero, npc) = (Vec3::new(0.0, 0.0, 1.6), Vec3::new(3.0, 0.0, 1.6));
        let first = |name: &str| candidates_styled(style(name), hero, npc)[0];
        assert_eq!(first("actor1").look, hero);
        assert_eq!(first("actor2").look, npc);
        assert_eq!(first("cam2_1_2"), candidates(hero, npc)[0], "unknown name");
        // The install's `alt_player1` (5 line cuts) and `anora1`-like numbered names: a number after a known word keeps it
        assert_eq!(first("alt_player1").look, hero);
        assert_eq!(first("cam_pc2").look, hero);
        assert_eq!(
            first("anora1").look,
            npc,
            "a speaker's name is not read: the default shot looks at the NPC"
        );
        assert_eq!(
            candidates_styled(style(""), hero, npc),
            candidates(hero, npc)
        );
        let wide = first("cam_wide");
        assert!((wide.look - Vec3::new(1.5, 0.0, 1.6)).length() < 1e-4);
        assert!(wide.eye.distance(wide.look) > first("actor2").eye.distance(npc) * 1.5);
        // A wide shot stands off to the side of the line between the speakers, not along it
        assert!(
            (wide.eye.x - 1.5).abs() < wide.eye.y.abs(),
            "eye {:?}",
            wide.eye
        );
        let close = first("cam_actor2_cu");
        assert_eq!(close.look, npc);
        assert!(close.eye.distance(npc) < first("actor2").eye.distance(npc));
        // The opposite side: the eye's offset from the speaker line changes sign
        let (side, inverse) = (first("actor2"), first("actor2_inverse"));
        assert!(side.eye.y * inverse.eye.y < 0.0, "{side:?} {inverse:?}");
    }
}
