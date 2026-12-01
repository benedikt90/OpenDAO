//! The camera: the follow of the hero, the picking of the object under the cursor, and the
//! highlight.
//!
//! `follow` orbits the camera round the hero, `pick` finds the object under a window pixel
//! (`floor_at` the ground point under it, `ray_through` the ray of the pixel), and
//! `update_highlight` marks the object under the cursor and the cycled target.

use glam::Vec3;
use viewer::camera::Camera;
use viewer::picking::Picker;
use viewer::window::Live;

use crate::area_scene::InstanceKind;

use super::{camera_extras, Play, FAR_RADIUS, MAX_DISTANCE, MIN_DISTANCE};

/// The tactical framing starts below raw zoom 0.5 on the controller’s −1..1 range.
/// The orbit radius runs from 20 m to 3 m over that same range (0x76eab0, 0x6c2360).
fn tactical_blend(distance: f32) -> f32 {
    let zoom = (MAX_DISTANCE - distance) / (MAX_DISTANCE - MIN_DISTANCE);
    (1.0 - zoom / 0.75).clamp(0.0, 1.0)
}

/// How far short of a wall the camera stops, in metres.
const CAMERA_MARGIN: f32 = 0.4;
/// The nearest the camera comes to the hero's head, in metres.
const CAMERA_NEAREST: f32 = 1.5;
/// How much of the wanted distance the camera regains per second once the wall is out of the way.
const CAMERA_RELEASE: f32 = 1.5;
/// The share of the wanted distance a start heading must keep clear to be taken over the heading behind the hero.
const START_CLEAR: f32 = 0.8;

/// The heading for `clear_start_yaw`: `behind` when `clearance` (the share of the distance a heading keeps) reaches
/// `START_CLEAR` there, else the nearest heading to it (alternating sides, 30 degrees steps) that does, else the clearest.
fn pick_start_yaw(behind: f32, clearance: impl Fn(f32) -> f32) -> f32 {
    let mut best = (behind, clearance(behind));
    for step in 1..=6 {
        if best.1 >= START_CLEAR {
            break;
        }
        for sign in [1.0, -1.0] {
            let yaw = behind + sign * 30.0 * step as f32;
            let c = clearance(yaw);
            if c > best.1 {
                best = (yaw, c);
            }
            if c >= START_CLEAR {
                return yaw;
            }
        }
    }
    best.0
}

/// The ray through window pixel `at`: its origin on the near plane and its unit direction.
pub(super) fn ray_through(camera: &Camera, size: (u32, u32), at: (f64, f64)) -> (Vec3, Vec3) {
    let aspect = crate::options_file::view_aspect(size);
    let inverse = camera.view_proj(aspect).inverse();
    let x = at.0 as f32 / size.0.max(1) as f32 * 2.0 - 1.0;
    let y = 1.0 - at.1 as f32 / size.1.max(1) as f32 * 2.0;
    let near = inverse.project_point3(Vec3::new(x, y, 0.0));
    let far = inverse.project_point3(Vec3::new(x, y, 1.0));
    (near, (far - near).normalize_or_zero())
}

/// First positive ray intersection with a sphere.
fn ray_sphere(origin: Vec3, direction: Vec3, center: Vec3, radius: f32) -> Option<f32> {
    let offset = origin - center;
    let b = offset.dot(direction);
    let discriminant = b * b - (offset.length_squared() - radius * radius);
    if discriminant < 0.0 {
        return None;
    }
    let root = discriminant.sqrt();
    let near = -b - root;
    let far = -b + root;
    if near >= 0.0 {
        Some(near)
    } else if far >= 0.0 {
        Some(far)
    } else {
        None
    }
}

/// A particle target is pickable only when its center is in front of collision cover.
fn particle_in_view(depth: f32, obstruction: f32) -> bool {
    depth > 0.0 && depth <= obstruction + 0.05
}

/// A minimum screen-space target for an otherwise microscopic particle actor.
fn particle_pick_radius(radius: f32, depth: f32, camera: &Camera, viewport_height: u32) -> f32 {
    let per_pixel = match camera.projection {
        viewer::camera::Projection::Perspective => {
            2.0 * depth.max(0.0) * (camera.fov_y * 0.5).tan() / viewport_height.max(1) as f32
        }
        viewer::camera::Projection::Orthographic { half_height } => {
            2.0 * half_height / viewport_height.max(1) as f32
        }
    };
    radius.max(14.0 * per_pixel).clamp(0.15, 2.5)
}

/// The share of the wanted camera distance `length` the camera may keep when the ray hits a surface at `hit`: it stops
/// `CAMERA_MARGIN` short of the surface but not nearer than `CAMERA_NEAREST`, and is never pushed past the wanted place. A
/// `play camera` distance below `CAMERA_NEAREST` (the wheel stops at `MIN_DISTANCE`, a script does not) made the bounds cross
/// and `f32::clamp` panic (min 1.07, max 1.0, pass 683: the head close-up of `newgame_head_closeup.steps`).
fn camera_clearance_allowed(hit: f32, length: f32) -> f32 {
    ((hit - CAMERA_MARGIN) / length)
        .max(CAMERA_NEAREST / length)
        .min(1.0)
}

impl Play {
    /// The point on the floor under window pixel `at`. The floor is the collision the ray meets,
    /// with a floor's normal up. An area with no collision geometry has its floor at the height
    /// of the hero's feet, so the ray is cut at that plane.
    pub(super) fn floor_at(
        &mut self,
        camera: &Camera,
        size: (u32, u32),
        at: (f64, f64),
    ) -> Option<[f32; 3]> {
        let (origin, direction) = ray_through(camera, size, at);
        let geometry = match self.world.area_collision() {
            Some(collision) if collision.has_geometry() => {
                Some(collision.ray_cast(origin.to_array(), direction.to_array()))
            }
            _ => None,
        };
        match geometry {
            Some(Some(hit)) => return (hit.normal[2] > 0.5).then_some(hit.point),
            Some(None) => return None,
            None => {}
        }
        let feet = self.world.object(self.lead())?.position[2];
        if direction.z >= -1e-4 {
            return None;
        }
        let t = (feet - origin.z) / direction.z;
        (t > 0.0).then(|| (origin + direction * t).to_array())
    }

    /// The view the picks draw: the camera's, at the window's aspect, and the window's size.
    fn pick_view(&self, camera: &Camera) -> (glam::Mat4, (u32, u32)) {
        let aspect = crate::options_file::view_aspect(self.size);
        (camera.view_proj(aspect), self.size)
    }

    /// The picker, made on the first pick.
    fn picker(&mut self, live: &Live<'_>) -> &mut Picker {
        self.picker
            .get_or_insert_with(|| Picker::new(live.gpu, live.renderer))
    }

    /// A particle body can look metres away from the origin of its proxy mesh.
    /// Pick the rendered appearance effect with the same static cover as the sight query.
    fn pick_particle_actor(&mut self, camera: &Camera, at: (f64, f64)) -> Option<usize> {
        let lead = self.lead();
        let (origin, direction) = ray_through(camera, self.size, at);
        let mut obstruction = None;
        self.tracked
            .iter()
            .enumerate()
            .filter_map(|(i, actor)| {
                if !matches!(actor.kind, InstanceKind::Creature(_))
                    || !actor.appearance_crust
                    || !actor.tiny_proxy
                    || self.world.is_down(actor.object)
                    || !self.world.creature_can_be_targeted(actor.object)
                {
                    return None;
                }
                let hit = self.vfx.appearance_particles(actor.object)
                    .filter_map(|(center, radius)| {
                        let depth = (center - origin).dot(direction);
                        let radius = particle_pick_radius(radius, depth, camera, self.size.1);
                        // Most particles miss the cursor. Cast the cover ray only after the
                        // first candidate hit and reuse it for every later candidate.
                        let hit = ray_sphere(origin, direction, center, radius)?;
                        let wall = *obstruction.get_or_insert_with(|| {
                            self.world.area_collision()
                                .and_then(|c| c.ray_cast_groups(
                                    origin.to_array(),
                                    direction.to_array(),
                                    dragonage::physics::group::SIGHT,
                                ))
                                .map_or(f32::INFINITY, |h| h.distance)
                        });
                        particle_in_view(depth, wall).then_some(hit)
                    })
                    .min_by(f32::total_cmp)?;
                if !self.world.is_hostile_to(lead, actor.object)
                    && !self.world.object(actor.object).is_some_and(|object| {
                        crate::area_scene::blueprint_creature(&self.rm, &object.resref)
                            .is_some_and(|creature| creature.is_selectable)
                    })
                {
                    return None;
                }
                Some((i, hit))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
            .map(|(i, _)| i)
    }

    /// Examinable markers may have a PHY box and no draw, for example a codex entry set
    /// inside a static bookshelf. Take the nearest selectable shape before the first wall.
    fn pick_unrendered_placeable(&mut self, camera: &Camera, at: (f64, f64)) -> Option<usize> {
        let (origin, direction) = ray_through(camera, self.size, at);
        let origin = origin.to_array();
        let direction = direction.to_array();
        let (index, distance) = self
            .tracked
            .iter()
            .enumerate()
            .filter(|(_, tracked)| {
                tracked.draws.is_empty() && matches!(tracked.kind, InstanceKind::Placeable(_))
            })
            .filter_map(|(index, tracked)| {
                let distance = self.world.placeable_interaction_hit(tracked.object, origin, direction)?;
                Some((index, distance))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))?;
        let covered = self
            .world
            .area_collision()
            .and_then(|collision| collision.ray_cast(origin, direction))
            .is_some_and(|hit| hit.distance + 0.05 < distance);
        (!covered).then_some(index)
    }

    /// The object under window pixel `at`: an index of `tracked`, or None for background.
    /// Waits for the GPU, which a click needs now (the hover uses `hover_submit` and `hover_poll`).
    pub(super) fn pick(
        &mut self,
        live: &Live<'_>,
        camera: &Camera,
        at: (f64, f64),
    ) -> Option<usize> {
        if at.0 < 0.0 || at.1 < 0.0 {
            return None;
        }
        let (view_proj, size) = self.pick_view(camera);
        let id = self
            .picker(live)
            .pick(
                live.gpu,
                live.renderer,
                live.scene,
                view_proj,
                size,
                (at.0 as u32, at.1 as u32),
            )
            .unwrap_or_else(|e| {
                eprintln!("error: {e:#}");
                0
            });
        self.object_of(id)
            .or_else(|| self.pick_particle_actor(camera, at))
            .or_else(|| self.pick_unrendered_placeable(camera, at))
    }

    /// Start the hover's pick of window pixel `at`, which `hover_poll` takes once the GPU has
    /// finished it. False when none was started: a pick is in flight. A pixel outside the window
    /// has no object, so the hover is cleared for it.
    pub(super) fn hover_submit(
        &mut self,
        live: &Live<'_>,
        camera: &Camera,
        at: (f64, f64),
    ) -> bool {
        let outside = at.0 < 0.0
            || at.1 < 0.0
            || at.0 >= f64::from(self.size.0)
            || at.1 >= f64::from(self.size.1);
        if outside {
            self.hover = None;
            return false;
        }
        let (view_proj, size) = self.pick_view(camera);
        let pixel = (at.0 as u32, at.1 as u32);
        let fallback = self
            .pick_particle_actor(camera, at)
            .or_else(|| self.pick_unrendered_placeable(camera, at));
        match self
            .picker(live)
            .submit(live.gpu, live.renderer, live.scene, view_proj, size, pixel)
        {
            Ok(started) => {
                if started {
                    self.hover_fallback = fallback;
                }
                started
            }
            Err(e) => {
                eprintln!("error: {e:#}");
                false
            }
        }
    }

    /// Set the hovered object from the hover's pick, if the GPU has finished it. Never waits.
    pub(super) fn hover_poll(&mut self, live: &Live<'_>) {
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        match picker.poll(live.gpu) {
            Ok(Some(id)) => {
                let fallback = self
                    .hover_fallback
                    .take()
                    .and_then(|i| self.object_of(i as u32 + 1));
                self.hover = self.object_of(id).or(fallback);
            }
            Ok(None) => {}
            Err(e) => eprintln!("error: {e:#}"),
        }
    }

    /// Drop the hover's pick in flight, so its id is not used: the cursor left the window, or the
    /// area changed and the objects are not the ones it was picked from.
    pub(super) fn hover_forget(&mut self) {
        self.hover_fallback = None;
        if let Some(picker) = self.picker.as_mut() {
            picker.forget();
        }
    }

    /// Translate a pick only while the object still accepts that kind of interaction.
    pub(super) fn object_of(&self, id: u32) -> Option<usize> {
        let index = (id as usize).checked_sub(1)?;
        let tracked = self.tracked.get(index)?;
        let id = tracked.object;
        let available = match tracked.kind {
            InstanceKind::Creature(_) | InstanceKind::Follower(_) | InstanceKind::Hero => {
                self.world.creature_can_be_targeted(id)
                    && (!self.world.is_dead(id)
                        || self.targeting.is_some() || self.script_target.is_some()
                        || self.world.is_lootable(id))
            }
            _ => self.world.object(id).is_some_and(|object| object.active),
        };
        available.then_some(index)
    }

    /// The camera for the hero: a third-person orbit, looking at the hero from above. In a
    /// conversation it moves to the conversation's shot (see [`conversation_camera`]).
    pub(super) fn follow(&mut self, camera: &mut Camera, dt: f32) {
        if let Some(recorded) = self.reference_camera {
            *camera = recorded;
            return;
        }
        if self.free_camera && self.cutscene.is_none() {
            return;
        }
        let lead = self.lead();
        let Some(hero) = self.world.object(lead) else {
            return;
        };
        let extras = camera_extras();
        let hero = super::MovementSample::of(hero);
        let hero = self.tracked.iter().find(|tracked| tracked.object == lead)
            .map_or(hero, |tracked| tracked.loco.present(hero, self.movement_fraction()));
        let hero_position = hero.position;
        let tactical = tactical_blend(self.distance);
        let height = extras.height.unwrap_or_else(|| {
            let close = self
                .tracked
                .iter()
                .find(|t| t.object == lead)
                .and_then(|t| t.height)
                .unwrap_or(1.8);
            close + (1.8 - close) * tactical
        });
        let target = Vec3::from(hero_position) + Vec3::Z * height + self.pan;
        let pitch = self.pitch + (45.0 - self.pitch) * tactical;
        if std::mem::take(&mut self.behind_pending) {
            let forward = dragonage::facing::forward(hero.orientation);
            let behind = forward[1].atan2(forward[0]).to_degrees() + extras.yaw_offset;
            self.yaw = self.clear_start_yaw(target, behind, pitch);
        }
        *camera = Camera::orbit(target, self.yaw, pitch, self.distance, FAR_RADIUS);
        // 0x76f120 sets the lens to 60 degrees in the close view and 42.5 in tactical view.
        camera.fov_y = extras.fov.unwrap_or(60.0 - 17.5 * tactical).to_radians();
        // The original exploration renderer uses these planes in its projection matrix.
        camera.near = 0.15;
        camera.far = 4000.0;
        self.pull_in(camera, target, dt);
        if std::env::var_os("ORIGINS_CAM_LOG").is_some() {
            eprintln!(
                "camera: hero {:?} target {target:?} eye {:?} yaw {:.1} pitch {:.1} distance {:.2} clearance {:.2} fov {:.1} near {:.3} far {:.1}",
                hero_position, camera.eye, self.yaw, pitch, self.distance, self.camera_clearance, camera.fov_y.to_degrees(), camera.near, camera.far
            );
        }
        if let Some(cutscene) = self.cutscene.as_ref()
            .or_else(|| self.talk.as_ref()?.held_cut.as_ref())
        {
            cutscene.camera(camera, self.size);
        } else {
            self.converse(camera, target, dt);
        }
    }

    /// Pass 756: the start heading. Behind the hero when that view is clear of the geometry; else the nearest heading to it
    /// (alternating sides, 30 degrees steps) whose ray from the hero's head reaches `START_CLEAR` of the distance, else the
    /// clearest of the twelve. The City Elf hero wakes on the lower bunk and the view behind her was the upper bunk's
    /// underside at 1.5 m (pass 754). GUESSED: the original's start rule is not traced.
    fn clear_start_yaw(&mut self, target: Vec3, behind: f32, pitch: f32) -> f32 {
        let Some(collision) = self.world.area_collision().filter(|c| c.has_geometry()) else {
            return behind;
        };
        let clearance = |yaw: f32| {
            let eye = Camera::orbit(target, yaw, pitch, self.distance, FAR_RADIUS).eye;
            let wanted = eye - target;
            let length = wanted.length();
            collision
                .ray_cast(target.to_array(), (wanted / length).to_array())
                .map_or(1.0, |h| camera_clearance_allowed(h.distance, length))
        };
        pick_start_yaw(behind, clearance)
    }

    /// Keep the follow camera out of the walls: a ray from the hero's head to the camera's wanted
    /// place (against the area's collision shapes, triangles, ground and the blocking placeables)
    /// stops the camera `CAMERA_MARGIN` short of the first surface. The camera comes in at once
    /// and goes out again at `CAMERA_RELEASE` of the distance per second, so it does not jump
    /// between frames. The engine's camera rules are not in the install (no follow-camera table
    /// was found), so the margin, the nearest distance and the release speed are guesses.
    fn pull_in(&mut self, camera: &mut Camera, target: Vec3, dt: f32) {
        let wanted = camera.eye - target;
        let length = wanted.length();
        if length < 1e-3 || std::env::var_os("ORIGINS_CAM_COLLIDE").is_some_and(|v| v == "0") {
            return;
        }
        let direction = wanted / length;
        let hit = match self.world.area_collision() {
            Some(collision) if collision.has_geometry() => {
                collision.ray_cast(target.to_array(), direction.to_array())
            }
            _ => None,
        };
        let allowed = hit.map_or(1.0, |h| camera_clearance_allowed(h.distance, length));
        self.camera_clearance = if allowed < self.camera_clearance {
            allowed
        } else {
            (self.camera_clearance + dt * CAMERA_RELEASE).min(allowed)
        };
        camera.eye = target + wanted * self.camera_clearance;
    }

    /// Update the shared highlight tint for hover, target cycling and loot shimmer.
    /// Clear the previous union before applying the new one, since one draw can belong to several sources.
    pub(super) fn update_highlight(&mut self, live: &Live<'_>) {
        let blocked = self.world_hover_blocked();
        let shimmer = !blocked && shimmer_lit(
            self.world.now().as_secs_f32(),
            crate::options_file::flag("GameOptions.LootShimmer", true),
        );
        // Keep the controlled creature selectable for self-targeting without lighting it up on ordinary hover.
        let hover = self.hover.filter(|&index| {
            !blocked && self.object_of(index as u32 + 1).is_some() && (self.targeting.is_some()
                || self.tracked.get(index).is_none_or(|tracked| tracked.object != self.lead()))
        });
        let selected = self.selected.filter(|&id| {
            !blocked && self.world.creature_can_be_targeted(id) && !self.world.is_dead(id)
        });
        if self.hover_shown == hover
            && self.target_shown == selected
            && shimmer == !self.shimmer_draws.is_empty()
        {
            return;
        }

        for &draw in self.hover_draws.iter().chain(&self.target_draws).chain(&self.shimmer_draws) {
            live.renderer.set_highlight(live.gpu, live.scene, draw, false);
        }
        self.hover_draws.clear();
        self.target_draws.clear();
        self.shimmer_draws.clear();
        if let Some(tracked) = hover.and_then(|index| self.tracked.get(index)) {
            self.hover_draws.extend(tracked.draws.iter().map(|&(draw, _)| draw));
        }
        if let Some(tracked) = selected.and_then(|id| self.tracked.iter().find(|t| t.object == id)) {
            self.target_draws.extend(tracked.draws.iter().map(|&(draw, _)| draw));
        }
        if shimmer {
            for tracked in &self.tracked {
                if self.world.is_lootable(tracked.object) {
                    self.shimmer_draws.extend(tracked.draws.iter().map(|&(draw, _)| draw));
                }
            }
        }
        for &draw in self.hover_draws.iter().chain(&self.target_draws).chain(&self.shimmer_draws) {
            live.renderer.set_highlight(live.gpu, live.scene, draw, true);
        }
        self.hover_shown = hover;
        self.target_shown = selected;
    }

    /// Fade each room's fog of war towards its target: 0 where a party member is, 0.7 in a room viewed before, 1 in one
    /// never seen (the targets of the exe's room renderer `0x5d2150`, blended over 0.7 s). A room is set
    /// without a fade the first time (a load), and none is touched while the party has no current room.
    pub(super) fn update_room_fog(&mut self, live: &Live<'_>, dt: f32) {
        if self.room_draws.is_empty() {
            return;
        }
        let (current, viewed) = self.world.area_rooms();
        // Until the room query has found a room the party stands in, nothing is fogged (and nothing is set yet)
        if current.is_empty() {
            return;
        }
        let (current, viewed) = (current.to_vec(), viewed.to_vec());
        for (id, draws) in &self.room_draws {
            let target = room_fog_target(&current, &viewed, *id);
            let now = match self.room_fog.get(id) {
                Some(&now) => step_towards(now, target, dt / ROOM_FOG_FADE_SECONDS),
                None => target,
            };
            if self.room_fog.insert(*id, now) != Some(now) {
                for &draw in draws {
                    live.renderer.set_room_fog(live.gpu, live.scene, draw, now);
                }
            }
        }
    }
}

/// Seconds between two loot shimmer pulses, and how long one lasts (GUESSED).
const SHIMMER_PERIOD: f32 = 3.0;
const SHIMMER_ON: f32 = 0.5;

/// Whether the loot shimmer's pulse is on at game time `seconds` (always off with the option off).
fn shimmer_lit(seconds: f32, enabled: bool) -> bool {
    enabled && seconds % SHIMMER_PERIOD < SHIMMER_ON
}

#[cfg(test)]
mod tests {
    /// Pass 796: the loot shimmer pulses for half a second of every three, and never with the option off.
    #[test]
    fn the_loot_shimmer_pulses_and_the_option_switches_it_off() {
        assert!(super::shimmer_lit(0.2, true));
        assert!(!super::shimmer_lit(1.0, true));
        assert!(super::shimmer_lit(3.1, true));
        assert!(!super::shimmer_lit(0.2, false));
    }

    use super::{camera_clearance_allowed, pick_start_yaw, tactical_blend};

    #[test]
    fn particle_actor_does_not_pick_through_cover_even_when_its_sphere_protrudes() {
        assert!(super::particle_in_view(5.0, 6.0));
        assert!(!super::particle_in_view(5.0, 4.5));
    }

    #[test]
    fn particle_actor_pick_radius_scales_with_view_distance() {
        let camera = viewer::camera::Camera::orbit(glam::Vec3::ZERO, 0.0, 0.0, 10.0, 1.0);
        let near = super::particle_pick_radius(0.1, 5.0, &camera, 640);
        let far = super::particle_pick_radius(0.1, 50.0, &camera, 640);
        let pixel_at_far = 2.0 * 50.0 * (camera.fov_y * 0.5).tan() / 640.0;
        assert!(far > near);
        assert!(far >= 14.0 * pixel_at_far);
        assert!(far <= 2.5);
    }

    #[test]
    fn particle_actor_pick_volume_intersects_only_forward_hits() {
        use glam::Vec3;
        let hit = super::ray_sphere(Vec3::ZERO, Vec3::X, Vec3::new(4.0, 0.0, 0.0), 1.0);
        assert_eq!(hit, Some(3.0));
        assert_eq!(
            super::ray_sphere(Vec3::ZERO, Vec3::X, Vec3::new(4.0, 2.0, 0.0), 1.0),
            None
        );
        assert_eq!(
            super::ray_sphere(Vec3::ZERO, Vec3::X, Vec3::new(-4.0, 0.0, 0.0), 1.0),
            None
        );
    }

    #[test]
    fn the_exploration_camera_blends_below_half_raw_zoom() {
        for (radius, expected) in [(3.0, 0.0), (7.25, 0.0), (13.625, 0.5), (20.0, 1.0)] {
            assert_eq!(tactical_blend(radius), expected, "{radius} m");
        }
    }

    #[test]
    fn a_blocked_start_view_turns_to_the_nearest_clear_heading() {
        // clear behind: kept
        assert_eq!(pick_start_yaw(10.0, |_| 1.0), 10.0);
        // blocked within 60 degrees of behind: the first clear heading, the left one before the right at an equal step
        let clear = |yaw: f32| if (yaw - 10.0).abs() > 59.0 { 1.0 } else { 0.2 };
        assert_eq!(pick_start_yaw(10.0, clear), 70.0);
        // blocked everywhere: the clearest (here the one at -90)
        assert_eq!(
            pick_start_yaw(0.0, |y| 0.5 - (y + 90.0).abs() / 1000.0),
            -90.0
        );
    }

    #[test]
    fn a_wall_pulls_the_camera_in_but_not_past_the_nearest_distance() {
        // 10 m wanted, a wall at 6 m: stops 0.4 m short of it
        assert!((camera_clearance_allowed(6.0, 10.0) - 0.56).abs() < 1e-6);
        // a wall at 0.5 m: the camera stays 1.5 m out
        assert!((camera_clearance_allowed(0.5, 10.0) - 0.15).abs() < 1e-6);
        // no wall in the way of the wanted place
        assert_eq!(camera_clearance_allowed(30.0, 10.0), 1.0);
    }

    #[test]
    fn a_wanted_distance_below_the_nearest_keeps_the_whole_distance() {
        // `play camera front 15 1.4`: the bounds crossed (1.5 / 1.4 > 1) and `clamp` panicked
        assert_eq!(camera_clearance_allowed(5.0, 1.4), 1.0);
        assert_eq!(camera_clearance_allowed(0.2, 1.4), 1.0);
    }
}

/// The seconds a room's fog takes to fade between its states (the exe's blend time, `gaps/saves.md`).
const ROOM_FOG_FADE_SECONDS: f32 = 0.7;

/// The fog a room tends to: 0 in a current room, 0.7 in a viewed one, 1 in an unseen one.
fn room_fog_target(current: &[i32], viewed: &[i32], room: i32) -> f32 {
    if current.contains(&room) {
        0.0
    } else if viewed.contains(&room) {
        0.7
    } else {
        1.0
    }
}

fn step_towards(now: f32, target: f32, step: f32) -> f32 {
    if (target - now).abs() <= step {
        target
    } else {
        now + step.copysign(target - now)
    }
}

#[cfg(test)]
mod room_fog_tests {
    use super::*;

    #[test]
    fn rooms_tend_to_zero_point_seven_and_one() {
        assert_eq!(room_fog_target(&[1], &[1, 2], 1), 0.0);
        assert_eq!(room_fog_target(&[1], &[1, 2], 2), 0.7);
        assert_eq!(room_fog_target(&[1], &[1, 2], 3), 1.0);
    }

    #[test]
    fn the_fade_takes_seven_tenths_of_a_second_for_the_full_range() {
        let mut fog = 0.0;
        for _ in 0..6 {
            fog = step_towards(fog, 1.0, 0.1 / ROOM_FOG_FADE_SECONDS);
        }
        assert!(fog < 1.0);
        fog = step_towards(fog, 1.0, 0.1 / ROOM_FOG_FADE_SECONDS);
        assert_eq!(fog, 1.0);
    }
}
