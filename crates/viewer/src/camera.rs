//! Z-up fly camera: view and projection matrices, and auto-framing of a bounding box.
//!
//! Aurora worlds are Z-up, so the camera uses +Z as up. The camera looks along
//! `forward()`, which is set by a yaw (around Z) and a pitch (above the horizon), in radians.

use glam::{Mat4, Quat, Vec3, Vec4};

use crate::scene::Aabb;

/// Vertical field of view.
pub const FOV_Y: f32 = std::f32::consts::FRAC_PI_4;
/// World up direction.
pub const UP: Vec3 = Vec3::Z;

/// Pitch limit, so the camera never flips over the pole.
pub const MAX_PITCH: f32 = 89.0 * std::f32::consts::PI / 180.0;

/// How the camera projects the scene.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Projection {
    Perspective,
    /// Parallel rays. `half_height` is the half of the visible height, in world units.
    Orthographic {
        half_height: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub eye: Vec3,
    /// Heading around +Z, in radians. Zero looks along +X.
    pub yaw: f32,
    /// Pitch of the view direction, in radians: positive looks up, negative looks down.
    pub pitch: f32,
    /// Roll around the view direction in radians.
    pub roll: f32,
    pub near: f32,
    pub far: f32,
    pub projection: Projection,
    /// Vertical field of view of a perspective view, in radians. [`FOV_Y`] unless a script sets it.
    pub fov_y: f32,
}

impl Camera {
    /// Unit vector the camera looks along.
    pub fn forward(&self) -> Vec3 {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        Vec3::new(cp * cy, cp * sy, sp)
    }

    /// Extend the far plane to contain the scene in the view direction. Some area layouts place
    /// landmarks beyond the default exploration range, such as Kinloch Hold across Lake Calenhad.
    pub fn include_scene_depth(&mut self, bounds: Aabb) {
        if !bounds.min.is_finite() || !bounds.max.is_finite() {
            return;
        }
        let forward = self.forward();
        let half_extent = (bounds.max - bounds.min) * 0.5;
        let depth = (bounds.center() - self.eye).dot(forward) + half_extent.dot(forward.abs());
        self.far = self.far.max(depth + 1.0);
    }

    /// A straight-down orthographic view of `centre`, with `extent` world units visible from top
    /// to bottom of the image. The image is X to the right and Y up, turned by `yaw_deg`.
    /// `radius` is the radius of the region to see, which sets the clip planes. Angles are in
    /// degrees.
    pub fn top_down(centre: Vec3, yaw_deg: f32, extent: f32, radius: f32) -> Camera {
        // The eye sits above the centre far enough that the whole sphere is in front of it.
        let height = radius * 2.0 + 1.0;
        Camera {
            eye: centre + Vec3::Z * height,
            yaw: yaw_deg.to_radians(),
            pitch: -std::f32::consts::FRAC_PI_2,
            roll: 0.0,
            near: 0.1,
            far: height * 2.0 + radius,
            projection: Projection::Orthographic {
                half_height: extent * 0.5,
            },
            fov_y: FOV_Y,
        }
    }

    /// The camera placed `dist` units from `target`, looking at it. The camera sits `pitch_deg`
    /// above the target's horizon: a positive pitch looks down on it, a negative one looks up
    /// from below. `radius` sizes the clip planes. Angles are in degrees.
    pub fn orbit(target: Vec3, yaw_deg: f32, pitch_deg: f32, dist: f32, radius: f32) -> Camera {
        let mut camera = Camera {
            eye: target,
            yaw: yaw_deg.to_radians(),
            // The view direction tilts down from the eye, so its pitch is the negated elevation.
            pitch: (-pitch_deg).to_radians().clamp(-MAX_PITCH, MAX_PITCH),
            roll: 0.0,
            near: (dist * 0.01).max(0.001),
            far: dist * 10.0 + radius * 2.0,
            projection: Projection::Perspective,
            fov_y: FOV_Y,
        };
        camera.eye = target - camera.forward() * dist;
        camera
    }

    /// The camera that frames `bounds` entirely in view, with a small margin.
    /// `dist_mult` scales the framing distance (1.0 frames the box with a 5% margin).
    pub fn frame(bounds: &Aabb, yaw_deg: f32, pitch_deg: f32, dist_mult: f32) -> Camera {
        Camera::frame_sphere(
            bounds.center(),
            bounds.radius(),
            yaw_deg,
            pitch_deg,
            dist_mult,
        )
    }

    /// The camera that frames the sphere of `radius` about `centre` entirely in view.
    pub fn frame_sphere(
        centre: Vec3,
        radius: f32,
        yaw_deg: f32,
        pitch_deg: f32,
        dist_mult: f32,
    ) -> Camera {
        let radius = radius.max(0.01);
        let dist = radius / (FOV_Y * 0.5).sin() * 1.05 * dist_mult;
        Camera::orbit(centre, yaw_deg, pitch_deg, dist, radius)
    }

    /// Right-handed view matrix. A top-down view has no world up to look along, so its up is
    /// the horizontal direction it is turned to.
    pub fn view(&self) -> Mat4 {
        match self.projection {
            Projection::Perspective => {
                let forward = self.forward();
                // The yaw defines the horizontal right vector even at a vertical pitch.
                let (sy, cy) = self.yaw.sin_cos();
                let upright = Vec3::new(sy, -cy, 0.0).cross(forward);
                let up = Quat::from_axis_angle(forward, self.roll) * upright;
                Mat4::look_to_rh(self.eye, forward, up)
            }
            Projection::Orthographic { .. } => {
                let (sy, cy) = self.yaw.sin_cos();
                Mat4::look_to_rh(self.eye, self.forward(), Vec3::new(-sy, cy, 0.0))
            }
        }
    }

    /// Combined view and projection for a viewport with the given width/height ratio.
    /// Depth maps to [0, 1], as wgpu expects.
    pub fn view_proj(&self, aspect: f32) -> Mat4 {
        let projection = match self.projection {
            Projection::Perspective => {
                Mat4::perspective_rh(self.fov_y, aspect, self.near, self.far)
            }
            Projection::Orthographic { half_height } => {
                let half_width = half_height * aspect;
                Mat4::orthographic_rh(
                    -half_width,
                    half_width,
                    -half_height,
                    half_height,
                    self.near,
                    self.far,
                )
            }
        };
        projection * self.view()
    }
}

/// The six planes of a view volume, each as `(normal, d)` with unit normals: a point `p` is on the
/// inside of a plane when `normal . p + d >= 0`.
#[derive(Debug, Clone, Copy)]
pub struct Frustum {
    planes: [Vec4; 6],
}

impl Frustum {
    /// The frustum of a combined view and projection matrix, with depth in [0, 1] as wgpu uses.
    pub fn new(view_proj: Mat4) -> Frustum {
        let rows = view_proj.transpose();
        let (r0, r1, r2, r3) = (rows.x_axis, rows.y_axis, rows.z_axis, rows.w_axis);
        let raw = [r3 + r0, r3 - r0, r3 + r1, r3 - r1, r2, r3 - r2];
        Frustum {
            planes: raw.map(|p| {
                let len = p.truncate().length();
                if len > 0.0 {
                    p / len
                } else {
                    p
                }
            }),
        }
    }

    /// Whether the sphere of `radius` about `centre` is at least partly inside.
    pub fn intersects_sphere(&self, centre: Vec3, radius: f32) -> bool {
        self.planes
            .iter()
            .all(|p| p.truncate().dot(centre) + p.w >= -radius)
    }

    /// Conservatively test the part of a point light's shadow cone inside its range.
    /// Each plane sees the maximum of the cone's near and far circular sections. The
    /// enlarged sections enclose the tangent cone of the caster sphere.
    pub fn intersects_shadow_cone(&self, light: Vec3, centre: Vec3, radius: f32, range: f32) -> bool {
        let offset = centre - light;
        let distance = offset.length();
        if distance <= radius || !distance.is_finite() { return true; }
        if distance - radius > range { return false; }
        let direction = offset / distance;
        let scale = radius / (distance - radius);
        let near_radius = distance * scale;
        let far_radius = range * scale;
        let far = light + direction * range;
        self.planes.iter().all(|p| {
            let n = p.truncate();
            (n.dot(centre) + p.w + near_radius).max(n.dot(far) + p.w + far_radius) >= 0.0
        })
    }

    /// Whether the box from `min` to `max` is at least partly inside.
    pub fn intersects_aabb(&self, min: Vec3, max: Vec3) -> bool {
        self.planes.iter().all(|p| {
            // The corner of the box furthest along the plane's normal.
            let far = Vec3::new(
                if p.x >= 0.0 { max.x } else { min.x },
                if p.y >= 0.0 { max.y } else { min.y },
                if p.z >= 0.0 { max.z } else { min.z },
            );
            p.truncate().dot(far) + p.w >= 0.0
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frustum_keeps_what_the_camera_sees() {
        let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 10.0, 1.0);
        let frustum = Frustum::new(camera.view_proj(1.0));
        let eye = camera.eye;
        let forward = camera.forward();
        // A sphere on the view axis is in, one behind the camera is out.
        assert!(frustum.intersects_sphere(eye + forward * 5.0, 0.5));
        assert!(!frustum.intersects_sphere(eye - forward * 5.0, 0.5));
        // A box far off to the side is out, and one that straddles the axis is in.
        let side = eye + forward * 5.0 + forward.cross(UP).normalize() * 500.0;
        assert!(!frustum.intersects_aabb(side - Vec3::splat(1.0), side + Vec3::splat(1.0)));
        let on_axis = eye + forward * 5.0;
        assert!(frustum.intersects_aabb(on_axis - Vec3::splat(1.0), on_axis + Vec3::splat(1.0)));
    }

    #[test]
    fn the_far_plane_keeps_distant_authored_geometry_in_view() {
        let mut camera = Camera::orbit(Vec3::ZERO, 180.0, 0.0, 3.0, 300.0);
        let landmark = Aabb {
            min: Vec3::new(-745.0, -4.0, -4.0),
            max: Vec3::new(-725.0, 4.0, 4.0),
        };
        assert!(!Frustum::new(camera.view_proj(1.0)).intersects_aabb(landmark.min, landmark.max));
        let near = camera.near;
        camera.include_scene_depth(Aabb::EMPTY);
        assert_eq!(camera.far, 630.0);
        camera.include_scene_depth(landmark);
        assert!(Frustum::new(camera.view_proj(1.0)).intersects_aabb(landmark.min, landmark.max));
        assert_eq!(camera.near, near);
    }

    fn assert_close(a: Vec3, b: Vec3) {
        assert!((a - b).length() < 1e-4, "{a:?} != {b:?}");
    }

    #[test]
    fn forward_is_unit_length_and_follows_angles() {
        for (yaw, pitch) in [(0.0, 0.0), (90.0, 0.0), (-135.0, 30.0), (45.0, -60.0)] {
            let c = Camera::orbit(Vec3::ZERO, yaw, pitch, 1.0, 1.0);
            assert!((c.forward().length() - 1.0).abs() < 1e-5);
        }
        let east = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 1.0, 1.0).forward();
        assert_close(east, Vec3::X);
        let north = Camera::orbit(Vec3::ZERO, 90.0, 0.0, 1.0, 1.0).forward();
        assert_close(north, Vec3::Y);
        // Pitch is clamped just short of the pole. A camera above the target looks down.
        let down = Camera::orbit(Vec3::ZERO, 0.0, 90.0, 1.0, 1.0).forward();
        assert!(down.z < -0.9998 && down.x > 0.0, "{down:?}");
    }

    #[test]
    fn positive_pitch_puts_the_eye_above_the_target() {
        let c = Camera::orbit(Vec3::ZERO, 0.0, 30.0, 10.0, 1.0);
        assert!((c.eye.z - 5.0).abs() < 1e-4, "{:?}", c.eye);
        let below = Camera::orbit(Vec3::ZERO, 0.0, -30.0, 10.0, 1.0);
        assert!(below.eye.z < 0.0);
    }

    #[test]
    fn orbit_places_eye_at_distance_looking_at_target() {
        let target = Vec3::new(3.0, -2.0, 5.0);
        let c = Camera::orbit(target, 33.0, 20.0, 7.5, 1.0);
        assert!(((c.eye - target).length() - 7.5).abs() < 1e-4);
        // The target is straight ahead: view space (0, 0, -dist).
        assert_close(c.view().transform_point3(target), Vec3::new(0.0, 0.0, -7.5));
    }

    #[test]
    fn pitch_is_clamped() {
        let c = Camera::orbit(Vec3::ZERO, 0.0, 120.0, 1.0, 1.0);
        assert!((c.pitch + MAX_PITCH).abs() < 1e-6);
    }

    #[test]
    fn target_projects_to_screen_centre() {
        let target = Vec3::new(1.0, 2.0, 3.0);
        let c = Camera::orbit(target, 10.0, -15.0, 4.0, 1.0);
        let clip = c.view_proj(4.0 / 3.0) * target.extend(1.0);
        let ndc = clip.truncate() / clip.w;
        assert!(ndc.x.abs() < 1e-5 && ndc.y.abs() < 1e-5, "{ndc:?}");
        assert!(ndc.z > 0.0 && ndc.z < 1.0);
    }

    #[test]
    fn framed_box_is_fully_visible() {
        let bounds = Aabb {
            min: Vec3::new(-4.0, -1.0, 0.0),
            max: Vec3::new(6.0, 2.0, 9.0),
        };
        for (yaw, pitch) in [(0.0, 0.0), (120.0, 35.0), (-70.0, -20.0)] {
            let c = Camera::frame(&bounds, yaw, pitch, 1.0);
            let vp = c.view_proj(16.0 / 9.0);
            for i in 0..8u32 {
                let corner = Vec3::new(
                    if i & 1 == 0 {
                        bounds.min.x
                    } else {
                        bounds.max.x
                    },
                    if i & 2 == 0 {
                        bounds.min.y
                    } else {
                        bounds.max.y
                    },
                    if i & 4 == 0 {
                        bounds.min.z
                    } else {
                        bounds.max.z
                    },
                );
                let clip: Vec4 = vp * corner.extend(1.0);
                assert!(clip.w > 0.0, "corner behind the camera");
                let ndc = clip.truncate() / clip.w;
                assert!(
                    ndc.x.abs() <= 1.0 && ndc.y.abs() <= 1.0,
                    "corner {corner:?} at {ndc:?}"
                );
                assert!((0.0..=1.0).contains(&ndc.z));
            }
        }
    }

    #[test]
    fn top_down_is_orthographic_with_x_right_and_y_up() {
        let centre = Vec3::new(10.0, -4.0, 2.0);
        let c = Camera::top_down(centre, 0.0, 100.0, 60.0);
        let vp = c.view_proj(1.0);
        // The image is 100 metres high and square: a point 50 m to the right (+X) is on the edge.
        let ndc = |p: Vec3| {
            let clip: Vec4 = vp * p.extend(1.0);
            clip.truncate() / clip.w
        };
        assert_close(ndc(centre), Vec3::new(0.0, 0.0, ndc(centre).z));
        let right = ndc(centre + Vec3::X * 49.0);
        assert!(
            (right.x - 0.98).abs() < 1e-3 && right.y.abs() < 1e-4,
            "{right:?}"
        );
        let up = ndc(centre + Vec3::Y * 49.0);
        assert!((up.y - 0.98).abs() < 1e-3 && up.x.abs() < 1e-4, "{up:?}");
        // Orthographic: a point far above has the same screen position as one at the centre.
        let above = ndc(centre + Vec3::Z * 30.0 + Vec3::X * 10.0);
        assert!((above.x - ndc(centre + Vec3::X * 10.0).x).abs() < 1e-5);
        // A turned view rotates the image: at 90 degrees, +Y is to the right.
        let turned = Camera::top_down(centre, 90.0, 100.0, 60.0).view_proj(1.0);
        let clip: Vec4 = turned * (centre + Vec3::Y * 49.0).extend(1.0);
        assert!((clip.x / clip.w - 0.98).abs() < 1e-3, "{clip:?}");
    }

    #[test]
    fn dist_multiplier_scales_distance() {
        let bounds = Aabb {
            min: Vec3::splat(-1.0),
            max: Vec3::splat(1.0),
        };
        let near = Camera::frame(&bounds, 0.0, 0.0, 1.0);
        let far = Camera::frame(&bounds, 0.0, 0.0, 2.0);
        let d1 = (near.eye - bounds.center()).length();
        let d2 = (far.eye - bounds.center()).length();
        assert!((d2 / d1 - 2.0).abs() < 1e-4);
    }
}
