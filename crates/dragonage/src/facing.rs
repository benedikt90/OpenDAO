//! The one conversion between an object's orientation and the angles the rest of the port uses.
//!
//! An object's orientation is the quaternion `[x, y, z, w]` of its area record, or of a turn, a
//! walk or a script. The model is drawn with it, and a creature's front is +Y in its model space,
//! so the engine's facing vector is the quaternion applied to +Y ([`forward`]). Verified in
//! DAOrigins.exe (NOTES.md, "Deep verification: queries and objects"):
//!
//! - the script angle of a vector is `atan2(-x, y)` in degrees, unwrapped to -180..180
//!   ([`script_angle`]); `GetFacing` and `Location` negate y first (the mirror, flag 1, the
//!   default), which turns `(x, y)` into `(x, -y)` before the same `atan2`;
//! - `SetFacing(a)` with flag 1 stores `(-sin a, -cos a)` ([`script_direction`]); flag 0 stores
//!   `(-sin a, cos a)`;
//! - a yaw of `t` radians about Z (the quaternion `[0, 0, sin t/2, cos t/2]`) faces
//!   `(-sin t, cos t)`, so its flag-0 angle is `t` and its flag-1 angle is `180 - t`.
//!
//! Every site that turns an object, reads its facing, or places a model from a facing goes through
//! these functions. The port's own angles are never a counter-clockwise yaw from +X.

use crate::script::funcs_math::{DEG_TO_RAD, RAD_TO_DEG};

/// An orientation quaternion `[x, y, z, w]`.
pub type Quat = [f32; 4];
/// A direction or position in metres.
pub type Vec3 = [f32; 3];

/// The engine's forward vector of an orientation: the +Y axis rotated by `q` (`FUN_004cbd30`).
pub fn forward(q: Quat) -> Vec3 {
    let [x, y, z, w] = q;
    [
        2.0 * (x * y - w * z),
        1.0 - 2.0 * (z * z + x * x),
        2.0 * (x * w + z * y),
    ]
}

/// The orientation that faces along the horizontal part of `v`: a pure yaw about Z whose
/// [`forward`] points that way. The vertical part is dropped. A zero vector gives the identity.
pub fn orientation_of_direction(v: Vec3) -> Quat {
    let yaw = f64::from(-v[0]).atan2(f64::from(v[1]));
    [0.0, 0.0, (yaw / 2.0).sin() as f32, (yaw / 2.0).cos() as f32]
}

/// The script angle in degrees of the direction `v` (`FUN_004ee570`): `atan2(-x, y)`, with y
/// negated first when `mirror_y` (the default of `GetFacing`). Unwrapped, -180..180.
pub fn script_angle(v: Vec3, mirror_y: bool) -> f32 {
    let y = if mirror_y { -v[1] } else { v[1] };
    (f64::from(-v[0]).atan2(f64::from(y)) * RAD_TO_DEG) as f32
}

/// The direction for script angle `degrees` (`FUN_004eae30`, the vector `SetFacing` and
/// `Location` store): `(-sin a, cos a, 0)`, with y negated when `mirror_y`.
pub fn script_direction(degrees: f32, mirror_y: bool) -> Vec3 {
    let radians = f64::from((-f64::from(degrees) * DEG_TO_RAD) as f32);
    let (sin, cos) = radians.sin_cos();
    let y = cos as f32;
    [sin as f32, if mirror_y { -y } else { y }, 0.0]
}

/// The script angle of an orientation: [`script_angle`] of its [`forward`].
pub fn script_angle_of(q: Quat, mirror_y: bool) -> f32 {
    script_angle(forward(q), mirror_y)
}

/// The orientation of a script angle, as `SetFacing(a, flag)` stores it.
pub fn orientation_of_script_angle(degrees: f32, mirror_y: bool) -> Quat {
    orientation_of_direction(script_direction(degrees, mirror_y))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether two angles in degrees are the same direction.
    fn same_angle(a: f32, b: f32) -> bool {
        let d = (a - b).rem_euclid(360.0);
        d < 1e-2 || d > 360.0 - 1e-2
    }

    fn yaw(t: f32) -> Quat {
        let half = t.to_radians() / 2.0;
        [0.0, 0.0, half.sin(), half.cos()]
    }

    #[test]
    fn script_angle_round_trips_through_the_direction() {
        for step in -11..=12 {
            let a = step as f32 * 15.0;
            for mirror in [true, false] {
                let back = script_angle(script_direction(a, mirror), mirror);
                assert!(same_angle(back, a), "a {a} mirror {mirror} -> {back}");
            }
        }
    }

    #[test]
    fn orientation_round_trips_through_the_script_angle() {
        for step in -11..=12 {
            let a = step as f32 * 15.0;
            for mirror in [true, false] {
                let q = orientation_of_script_angle(a, mirror);
                let back = script_angle_of(q, mirror);
                assert!(same_angle(back, a), "a {a} mirror {mirror} -> {back}");
            }
        }
    }

    #[test]
    fn identity_faces_plus_y_which_is_minus_180_with_the_mirror() {
        let id = [0.0, 0.0, 0.0, 1.0];
        assert_eq!(forward(id), [0.0, 1.0, 0.0]);
        assert!(same_angle(script_angle_of(id, true), -180.0));
        assert!(same_angle(script_angle_of(id, false), 0.0));
    }

    #[test]
    fn a_quaternion_yaw_t_reads_180_minus_t_with_the_default_flag() {
        for t in [-150.0_f32, -90.0, -20.0, 0.0, 35.0, 90.0, 170.0] {
            let q = yaw(t);
            assert!(same_angle(script_angle_of(q, true), 180.0 - t), "t {t}");
            assert!(same_angle(script_angle_of(q, false), t), "t {t}");
        }
    }

    #[test]
    fn a_yaw_of_90_degrees_faces_minus_x() {
        // Forward of yaw t is (-sin t, cos t): yaw 90 faces -X, yaw -90 faces +X.
        let f = forward(yaw(90.0));
        assert!(f[0].abs() > 0.99 && f[0] < 0.0 && f[1].abs() < 1e-5);
    }

    #[test]
    fn orientation_of_direction_faces_along_the_direction() {
        for v in [
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [-0.6, 0.8, 0.0],
            [0.3, -0.4, 0.9],
        ] {
            let f = forward(orientation_of_direction(v));
            let n = (v[0] * v[0] + v[1] * v[1]).sqrt();
            assert!((f[0] - v[0] / n).abs() < 1e-5, "{v:?} -> {f:?}");
            assert!((f[1] - v[1] / n).abs() < 1e-5, "{v:?} -> {f:?}");
            assert!(f[2].abs() < 1e-6);
        }
    }

    #[test]
    fn facing_plus_x_reads_minus_90_with_either_flag() {
        // The yaw is -90 (forward (1, 0, 0)), so the flag-0 angle is -90 and the flag-1 angle
        // 180 - (-90) = 270, the same direction.
        let q = orientation_of_direction([1.0, 0.0, 0.0]);
        assert!(same_angle(script_angle_of(q, true), -90.0));
        assert!(same_angle(script_angle_of(q, false), -90.0));
    }
}
