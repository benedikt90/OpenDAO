//! Collision and navigation for Dragon Age: Origins areas.
//!
//! The C++ engine has no physics or pathfinding for Dragon Age, so the formats were worked out
//! from the install's data. Summary (details in the submodule docs):
//!
//! - `.phy` (PHY, GFF4): PhysX shape lists, one per MMH model. Boxes, spheres and capsules
//!   are decoded. Cooked PhysX triangle meshes (`mshs`, the blob starts with `NXS\x01MESH`) are
//!   not, so models with them fall back to their render triangles (MSH). See [`phy`].
//! - `.msh`/`.mmh`/`.rml`: the render model and room layouts, parsed by the `render` crate.
//!   Room transforms: `room = T(pos) R(orient)`, model in room `T(pos) R(orient) S(scale)`,
//!   node transforms inside the MMH hierarchy, then shape transforms. See [`Collision::for_area`].
//!   The environment layout (`<environment>.rml`) is part of the collision, as its rooms are.
//!   Water meshes (water material) are left out: water is not floor.
//! - ARL `NAVI` (per area, world space): a grid of 0.5 m cells, one byte per cell. Value 10
//!   is blocked, 1 and 9 are walkable (9 is next to an obstacle). The Sint16 heights are the
//!   ground: `h / 16` metres, the terrain of the area where no terrain tile has triangles
//!   (see [`terrain`]). The sector hierarchy is not used. See [`navi`].
//! - `.pwk` (placeable walk meshes, NAVI in pathfindingpatches.erf) and `.mop` (material
//!   objects, not pathfinding) are not used by [`NavMesh`]. `.wok` does not exist in Dragon Age.
//!
//! Dragon Age's navigation is a cell grid, not a triangle navmesh. [`NavMesh`] keeps the
//! name of the public API, and it is a grid A* with string pulling. The `z` of a path point
//! comes from the floor under it ([`Collision::floor_height`]), falling back to the start
//! point's height. Floors are the highest upward surface at or below the probe, so a surface
//! above the figure's head does not count.

mod diagnose;
mod navi;
mod phy;
mod terrain;

use crate::det::{HashMap, HashSet};
use aurora::resman::ResMan;
use aurora::{filetype, Result};
use render::model_dragonage::{
    area_room_layouts, msh_name, MaterialData, ModelData, ModelNode, RoomModel, RoomModels,
};

use crate::area::Area;
use nwscript::ObjectId;

pub use diagnose::Unreachable;
pub use navi::{NavGrid, CELL_BLOCKED, CELL_ENTER_LIMIT, CELL_NEAR_OBSTACLE, CELL_OPEN};
pub use phy::{group, Phy, PhyShape, ShapeKind};
pub use terrain::{Heightfield, SpatialGrid, NAVI_HEIGHT_UNIT};

use terrain::triangle_extent;

/// A point or direction in world space.
pub type Vec3 = [f32; 3];
/// A rotation quaternion, `[x, y, z, w]`.
pub type Quat = [f32; 4];

pub const IDENTITY_QUAT: Quat = [0.0, 0.0, 0.0, 1.0];
pub const Z_AXIS: Vec3 = [0.0, 0.0, 1.0];

/// Search radius, in cells, when a start or goal point is not on a walkable cell.
const SNAP_RADIUS: isize = 8;

fn v_add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn v_sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn v_scale(a: Vec3, s: f32) -> Vec3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn v_dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn v_cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn v_len(a: Vec3) -> f32 {
    v_dot(a, a).sqrt()
}

fn v_norm(a: Vec3) -> Vec3 {
    let len = v_len(a);
    if len > 0.0 {
        v_scale(a, 1.0 / len)
    } else {
        a
    }
}

/// Rotate `v` by the unit quaternion `q`.
fn quat_rotate(q: Quat, v: Vec3) -> Vec3 {
    let u = [q[0], q[1], q[2]];
    let t = v_scale(v_cross(u, v), 2.0);
    v_add(v_add(v, v_scale(t, q[3])), v_cross(u, t))
}

/// The product `a * b`: rotate by `b`, then by `a`.
fn quat_mul(a: Quat, b: Quat) -> Quat {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

fn quat_conjugate(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}

/// A rigid transform: rotate, then translate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub position: Vec3,
    pub rotation: Quat,
}

impl Transform {
    pub const IDENTITY: Transform = Transform {
        position: [0.0; 3],
        rotation: IDENTITY_QUAT,
    };

    /// Map a point from this transform's local space to its parent space.
    pub fn apply(&self, point: Vec3) -> Vec3 {
        v_add(quat_rotate(self.rotation, point), self.position)
    }

    /// The transform of `child`, given in this transform's space, in the parent space.
    pub fn compose(&self, child: &Transform) -> Transform {
        Transform {
            position: self.apply(child.position),
            rotation: quat_mul(self.rotation, child.rotation),
        }
    }
}

/// Transform of a shape in world space, with a uniform model scale applied to its position.
fn place(frame: &Transform, scale: f32, local: &Transform) -> Transform {
    Transform {
        position: frame.apply(v_scale(local.position, scale)),
        rotation: quat_mul(frame.rotation, local.rotation),
    }
}

/// A ray hit: distance along the (normalized) ray, the point and the surface normal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub distance: f32,
    pub point: Vec3,
    pub normal: Vec3,
}

/// A collision primitive in world space.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Primitive {
    Box {
        center: Vec3,
        rotation: Quat,
        half_extents: Vec3,
    },
    Sphere {
        center: Vec3,
        radius: f32,
    },
    /// A capsule between two segment ends, with a radius.
    Capsule {
        a: Vec3,
        b: Vec3,
        radius: f32,
    },
}

impl Primitive {
    /// Nearest hit along a normalized ray. Rays that start inside a shape do not hit it.
    fn ray(&self, origin: Vec3, dir: Vec3) -> Option<(f32, Vec3)> {
        match *self {
            Primitive::Box {
                center,
                rotation,
                half_extents,
            } => ray_box(origin, dir, center, rotation, half_extents),
            Primitive::Sphere { center, radius } => ray_sphere(origin, dir, center, radius),
            Primitive::Capsule { a, b, radius } => ray_capsule(origin, dir, a, b, radius),
        }
    }
}

fn ray_sphere(origin: Vec3, dir: Vec3, center: Vec3, radius: f32) -> Option<(f32, Vec3)> {
    let oc = v_sub(origin, center);
    let b = v_dot(oc, dir);
    let c = v_dot(oc, oc) - radius * radius;
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let t = -b - disc.sqrt();
    (t >= 0.0).then(|| (t, v_norm(v_sub(v_add(origin, v_scale(dir, t)), center))))
}

fn ray_box(
    origin: Vec3,
    dir: Vec3,
    center: Vec3,
    rotation: Quat,
    half: Vec3,
) -> Option<(f32, Vec3)> {
    // Work in the box's frame, where it is axis aligned.
    let inv = quat_conjugate(rotation);
    let o = quat_rotate(inv, v_sub(origin, center));
    let d = quat_rotate(inv, dir);

    let mut t_near = f32::NEG_INFINITY;
    let mut t_far = f32::INFINITY;
    let mut near_axis = 0;
    for (i, ((&oi, &di), &hi)) in o.iter().zip(&d).zip(&half).enumerate() {
        if di.abs() < 1e-9 {
            if oi.abs() > hi {
                return None;
            }
            continue;
        }
        let t1 = (-hi - oi) / di;
        let t2 = (hi - oi) / di;
        let (lo, far) = if t1 < t2 { (t1, t2) } else { (t2, t1) };
        if lo > t_near {
            t_near = lo;
            near_axis = i;
        }
        t_far = t_far.min(far);
    }
    if t_near > t_far || t_far < 0.0 || t_near < 0.0 {
        return None;
    }

    let mut n = [0.0; 3];
    n[near_axis] = if d[near_axis] > 0.0 { -1.0 } else { 1.0 };
    Some((t_near, quat_rotate(rotation, n)))
}

fn ray_capsule(origin: Vec3, dir: Vec3, a: Vec3, b: Vec3, radius: f32) -> Option<(f32, Vec3)> {
    let ab = v_sub(b, a);
    let len = v_len(ab);
    if len < 1e-6 {
        return ray_sphere(origin, dir, a, radius);
    }
    let axis = v_scale(ab, 1.0 / len);

    let mut best: Option<(f32, Vec3)> = None;
    let mut consider = |hit: Option<(f32, Vec3)>| {
        if let Some((t, n)) = hit {
            if best.is_none_or(|(bt, _)| t < bt) {
                best = Some((t, n));
            }
        }
    };

    // The side of the cylinder: the ray projected onto the plane across the axis.
    let oa = v_sub(origin, a);
    let d_perp = v_sub(dir, v_scale(axis, v_dot(dir, axis)));
    let o_perp = v_sub(oa, v_scale(axis, v_dot(oa, axis)));
    let qa = v_dot(d_perp, d_perp);
    let qb = 2.0 * v_dot(d_perp, o_perp);
    let qc = v_dot(o_perp, o_perp) - radius * radius;
    if qa > 1e-12 {
        let disc = qb * qb - 4.0 * qa * qc;
        if disc >= 0.0 {
            let sq = disc.sqrt();
            for t in [(-qb - sq) / (2.0 * qa), (-qb + sq) / (2.0 * qa)] {
                if t < 0.0 {
                    continue;
                }
                let p = v_add(origin, v_scale(dir, t));
                let s = v_dot(v_sub(p, a), axis);
                if (0.0..=len).contains(&s) {
                    let on_axis = v_add(a, v_scale(axis, s));
                    consider(Some((t, v_norm(v_sub(p, on_axis)))));
                    break;
                }
            }
        }
    }

    // The two hemispheres: a sphere hit counts only on its outer side.
    if let Some((t, n)) = ray_sphere(origin, dir, a, radius) {
        if v_dot(v_sub(v_add(origin, v_scale(dir, t)), a), axis) <= 0.0 {
            consider(Some((t, n)));
        }
    }
    if let Some((t, n)) = ray_sphere(origin, dir, b, radius) {
        if v_dot(v_sub(v_add(origin, v_scale(dir, t)), a), axis) >= len {
            consider(Some((t, n)));
        }
    }
    best
}

/// Möller-Trumbore. The normal faces the ray.
fn ray_triangle(origin: Vec3, dir: Vec3, tri: &[Vec3; 3]) -> Option<(f32, Vec3)> {
    const EPS: f32 = 1e-7;
    let e1 = v_sub(tri[1], tri[0]);
    let e2 = v_sub(tri[2], tri[0]);
    let p = v_cross(dir, e2);
    let det = v_dot(e1, p);
    if det.abs() < EPS {
        return None;
    }
    let inv = 1.0 / det;
    let s = v_sub(origin, tri[0]);
    let u = v_dot(s, p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = v_cross(s, e1);
    let v = v_dot(dir, q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = v_dot(e2, q) * inv;
    if t < 0.0 {
        return None;
    }
    let mut n = v_norm(v_cross(e1, e2));
    if v_dot(n, dir) > 0.0 {
        n = v_scale(n, -1.0);
    }
    Some((t, n))
}

impl Primitive {
    /// The extent in x and y, for the spatial index.
    fn extent(&self) -> [f32; 4] {
        let (lo, hi) = match *self {
            Primitive::Box {
                center,
                half_extents,
                ..
            } => {
                let r = v_len(half_extents);
                (v_sub(center, [r; 3]), v_add(center, [r; 3]))
            }
            Primitive::Sphere { center, radius } => {
                (v_sub(center, [radius; 3]), v_add(center, [radius; 3]))
            }
            Primitive::Capsule { a, b, radius } => (
                v_sub([a[0].min(b[0]), a[1].min(b[1]), 0.0], [radius; 3]),
                v_add([a[0].max(b[0]), a[1].max(b[1]), 0.0], [radius; 3]),
            ),
        };
        [lo[0], lo[1], hi[0], hi[1]]
    }
}

impl Primitive {
    /// The lowest and highest z of the shape.
    fn z_range(&self) -> (f32, f32) {
        match *self {
            Primitive::Box {
                center,
                rotation,
                half_extents,
            } => {
                let mut extent = 0.0;
                for (axis, half) in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
                    .into_iter()
                    .zip(half_extents)
                {
                    extent += quat_rotate(rotation, axis)[2].abs() * half;
                }
                (center[2] - extent, center[2] + extent)
            }
            Primitive::Sphere { center, radius } => (center[2] - radius, center[2] + radius),
            Primitive::Capsule { a, b, radius } => {
                (a[2].min(b[2]) - radius, a[2].max(b[2]) + radius)
            }
        }
    }

    /// The bounds of the shape in x and y: `[min_x, min_y, max_x, max_y]`.
    fn xy_bounds(&self) -> [f32; 4] {
        match *self {
            Primitive::Box {
                center,
                rotation,
                half_extents,
            } => {
                let (mut ex, mut ey) = (0.0, 0.0);
                for (axis, half) in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
                    .into_iter()
                    .zip(half_extents)
                {
                    let v = quat_rotate(rotation, axis);
                    ex += v[0].abs() * half;
                    ey += v[1].abs() * half;
                }
                [
                    center[0] - ex,
                    center[1] - ey,
                    center[0] + ex,
                    center[1] + ey,
                ]
            }
            Primitive::Sphere { center, radius } => [
                center[0] - radius,
                center[1] - radius,
                center[0] + radius,
                center[1] + radius,
            ],
            Primitive::Capsule { a, b, radius } => [
                a[0].min(b[0]) - radius,
                a[1].min(b[1]) - radius,
                a[0].max(b[0]) + radius,
                a[1].max(b[1]) + radius,
            ],
        }
    }

    /// The distance from the cell centre `p` over ground at height `ground`, by the footprint rule.
    fn footprint_distance(&self, p: Vec3, ground: f32, footprint: Footprint) -> f32 {
        match footprint {
            Footprint::Band => {
                self.band_distance(p[0], p[1], ground + STEP_UP, ground + WALL_HEIGHT)
            }
            _ => self.xy_distance(p),
        }
    }

    /// The distance in 3D from `p` to the shape, 0 inside it.
    fn distance3(&self, p: Vec3) -> f32 {
        match *self {
            Primitive::Box {
                center,
                rotation,
                half_extents,
            } => {
                let local = quat_rotate(quat_conjugate(rotation), v_sub(p, center));
                let d = [
                    (local[0].abs() - half_extents[0]).max(0.0),
                    (local[1].abs() - half_extents[1]).max(0.0),
                    (local[2].abs() - half_extents[2]).max(0.0),
                ];
                v_len(d)
            }
            Primitive::Sphere { center, radius } => (v_len(v_sub(p, center)) - radius).max(0.0),
            Primitive::Capsule { a, b, radius } => (seg_dist3(p, a, b) - radius).max(0.0),
        }
    }

    /// The distance in the xy plane from the point (`x`, `y`) to the shape cut by the band of heights
    /// `z_lo..=z_hi` that a walker's body passes through: the least 3D distance from the vertical
    /// segment of the band to the shape. 0 when the shape reaches into the band over the point. An
    /// upright or tilted box is the thin wall it is, not the square of its local X and Y that
    /// [`Primitive::xy_distance`] measures. The distance along the segment is convex, so a ternary
    /// search finds the least.
    fn band_distance(&self, x: f32, y: f32, z_lo: f32, z_hi: f32) -> f32 {
        let at = |z: f32| self.distance3([x, y, z]);
        let (mut lo, mut hi) = (z_lo, z_hi.max(z_lo));
        for _ in 0..24 {
            let third = (hi - lo) / 3.0;
            let (m1, m2) = (lo + third, hi - third);
            if at(m1) <= at(m2) {
                hi = m2;
            } else {
                lo = m1;
            }
        }
        at(lo).min(at(z_lo)).min(at(z_hi.max(z_lo)))
    }

    /// The distance in the xy plane from `p` to the shape, 0 inside it.
    fn xy_distance(&self, p: Vec3) -> f32 {
        match *self {
            Primitive::Box {
                center,
                rotation,
                half_extents,
            } => {
                let local = quat_rotate(quat_conjugate(rotation), v_sub(p, center));
                let dx = (local[0].abs() - half_extents[0]).max(0.0);
                let dy = (local[1].abs() - half_extents[1]).max(0.0);
                (dx * dx + dy * dy).sqrt()
            }
            Primitive::Sphere { center, radius } => {
                let d = seg_dist_xy(p, center, center);
                (d - radius).max(0.0)
            }
            Primitive::Capsule { a, b, radius } => (seg_dist_xy(p, a, b) - radius).max(0.0),
        }
    }
}

/// Bit of a [`SpatialGrid`] item that marks a primitive, the rest being its index. Triangles
/// are plain indices.
const PRIMITIVE_BIT: u32 = 1 << 31;
/// The most the NAVI ground may lie above a surface of the rooms for that surface to count as the
/// floor under it (metres). The ground is stored in steps of 1/16 m; 0.25 m covers 91% of the Anvil
/// cells where the ground is the highest thing and a surface lies below it (pass 227, survey
/// `anvil_floor_sources`).
const TERRAIN_SURFACE_GAP: f32 = 0.25;
/// The least normal height of a floor. Steeper surfaces are walls.
const FLOOR_NORMAL_Z: f32 = 0.5;
/// The most cells of solid a walker inside it may leave through (see `NavMesh::solid_component`).
/// A shape a walker stands in is a few metres across (a 6 by 6 m box is 144 cells of 0.5 m); a
/// wall run is longer. Guessed.
const ESCAPE_CELLS_MAX: usize = 400;
/// The most steps from a solid cell to the free cell a walker inside a bigger shape walks out to
/// (see `NavMesh::solid_component`): a walker at the edge of a boulder group's box is a few cells from
/// out, and a wall is thicker than this. Guessed.
const ESCAPE_STEPS_MAX: usize = 12;
/// The fewest free walkable cells a region has for a walker leaving a solid to count it as the way
/// out (see `NavMesh::open_ground`): a pocket between two panels is a few cells. Guessed.
const OPEN_GROUND_CELLS: usize = 64;
/// The material class of a water surface. Water is not floor, so its meshes are left out.
const WATER_MATERIAL: &str = "water.mat";

/// The collision geometry of an area, in world space.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Collision {
    primitives: Vec<Primitive>,
    triangles: Vec<[Vec3; 3]>,
    /// The sound material of each primitive and each triangle: the `ID` of
    /// `sound_movement_footsteps`, the surface a walk on it makes (see [`Collision::floor_material`]).
    primitive_materials: Vec<u32>,
    /// Half-open geometry ranges for each authored room, in RML load order.
    room_geometry: Vec<(i32, std::ops::Range<usize>, std::ops::Range<usize>)>,
    /// Authored upper bounds. Some indoor roofs are absent from the collision mesh.
    room_tops: Vec<(i32, f32)>,
    has_skydome: bool,
    triangle_materials: Vec<u32>,
    /// The collision-mask tags of each primitive and each triangle (see [`group`]). A short list
    /// means the rest are in every group: shapes made without a PHY (tests, the NAVI ground).
    primitive_groups: Vec<u32>,
    triangle_groups: Vec<u32>,
    /// The ground under the area, from its NAVI grid. Where a terrain tile has no triangles,
    /// this is the floor.
    terrain: Option<Heightfield>,
    /// The primitives (marked with [`PRIMITIVE_BIT`]) and triangles by their extent in x and y.
    index: SpatialGrid,
    /// Room models that have a PHY, and environment models that have one.
    pub phy_models: usize,
    /// Models whose PHY has cooked mesh shapes. Their render triangles are used instead.
    pub mesh_fallback_models: usize,
    /// Models of the environment layout (`<environment>.rml`) that are in the collision.
    pub environment_models: usize,
    /// Meshes with a water material, which are left out. Water is not floor, but the bed under
    /// it is (the terrain, or the other meshes of the model).
    pub water_meshes: usize,
    /// The boxes of placeables. A blocking one stops rays, as a wall does (see
    /// [`Collision::set_obstacle`]). Not in the spatial index: placeables are few.
    obstacles: Vec<Obstacle>,
}

/// The box of a placeable, in world space. A blocking box is a wall for rays.
#[derive(Debug, Clone, PartialEq)]
struct Obstacle {
    object: ObjectId,
    min: Vec3,
    max: Vec3,
    blocking: bool,
    /// The placeable's own collision (see [`placeable_shape`]). None: its box is its shape.
    shape: Option<PlaceableShape>,
}

/// The collision of one placeable, in world space: the primitives and triangles of its model's PHY
/// (or of its mesh, where the PHY has cooked meshes), placed by the placeable's position and
/// orientation. A placeable's footprint in the navmesh is these shapes, not their box.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlaceableShape {
    primitives: Vec<Primitive>,
    triangles: Vec<[Vec3; 3]>,
}

impl PlaceableShape {
    /// The nearest hit along a normalized ray, independent of whether this shape blocks movement.
    pub(crate) fn ray_distance(&self, origin: Vec3, direction: Vec3) -> Option<f32> {
        self.primitives
            .iter()
            .filter_map(|primitive| primitive.ray(origin, direction))
            .chain(self.triangles.iter().filter_map(|triangle| {
                ray_triangle(origin, direction, triangle)
            }))
            .map(|(distance, _)| distance)
            .min_by(f32::total_cmp)
    }

    /// The axis-aligned box that holds the shape, in world space (lower and upper corner). None for an empty shape.
    /// The play view takes a placeable's box from its draws; this is the box of its collision, for a world with no
    /// scene.
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        let mut points: Vec<Vec3> = self.triangles.iter().flatten().copied().collect();
        for primitive in &self.primitives {
            match *primitive {
                Primitive::Box {
                    center,
                    rotation,
                    half_extents,
                } => {
                    for corner in 0..8 {
                        let signed = |i: usize| {
                            half_extents[i] * if corner >> i & 1 == 1 { 1.0 } else { -1.0 }
                        };
                        let local = [signed(0), signed(1), signed(2)];
                        points.push(v_add(center, quat_rotate(rotation, local)));
                    }
                }
                Primitive::Sphere { center, radius } => {
                    points.push(v_sub(center, [radius; 3]));
                    points.push(v_add(center, [radius; 3]));
                }
                Primitive::Capsule { a, b, radius } => {
                    points.push(v_sub(a, [radius; 3]));
                    points.push(v_add(a, [radius; 3]));
                    points.push(v_sub(b, [radius; 3]));
                    points.push(v_add(b, [radius; 3]));
                }
            }
        }
        let first = *points.first()?;
        Some(points.iter().fold((first, first), |(lo, hi), p| {
            (
                [lo[0].min(p[0]), lo[1].min(p[1]), lo[2].min(p[2])],
                [hi[0].max(p[0]), hi[1].max(p[1]), hi[2].max(p[2])],
            )
        }))
    }
}

/// The collision of the placeable model `resref` at `position` and `orientation` (world space), from
/// its PHY the way a room model's is read. None when the model has no PHY: the caller keeps the box
/// of the placeable's draws, as before.
pub fn placeable_shape(
    rm: &ResMan,
    resref: &str,
    position: Vec3,
    orientation: [f32; 4],
) -> Option<PlaceableShape> {
    let model = RoomModel {
        resref: resref.to_owned(),
        scale: 1.0,
        position,
        orientation,
        lightmaps: Default::default(),
    };
    let mut collision = Collision::default();
    collision
        .add_model(rm, &Transform::IDENTITY, &model, &mut HashMap::default())
        .ok()?;
    (collision.phy_models > 0).then_some(PlaceableShape {
        primitives: collision.primitives,
        triangles: collision.triangles,
    })
}

impl Collision {
    /// Collision made of the given triangles alone, for tests.
    #[cfg(test)]
    pub(crate) fn from_triangles(triangles: Vec<[Vec3; 3]>) -> Collision {
        Collision {
            triangles,
            ..Collision::default()
        }
        .indexed()
    }

    /// Collision made of triangles with their sound materials, for tests.
    #[cfg(test)]
    pub(crate) fn from_triangles_with_materials(triangles: Vec<([Vec3; 3], u32)>) -> Collision {
        let (triangles, triangle_materials) = triangles.into_iter().unzip();
        Collision {
            triangles,
            triangle_materials,
            ..Collision::default()
        }
        .indexed()
    }

    /// Collision made of triangles with their group tags (see [`group`]), for tests.
    #[cfg(test)]
    pub(crate) fn from_triangles_with_groups(triangles: Vec<([Vec3; 3], u32)>) -> Collision {
        let (triangles, triangle_groups) = triangles.into_iter().unzip();
        Collision {
            triangles,
            triangle_groups,
            ..Collision::default()
        }
        .indexed()
    }

    /// Build the spatial index. Call once the shapes are final.
    fn indexed(mut self) -> Collision {
        let mut extents = Vec::with_capacity(self.primitives.len() + self.triangles.len());
        for (i, p) in self.primitives.iter().enumerate() {
            extents.push((PRIMITIVE_BIT | i as u32, p.extent()));
        }
        for (i, tri) in self.triangles.iter().enumerate() {
            extents.push((i as u32, triangle_extent(tri)));
        }
        self.index = SpatialGrid::build(&extents);
        self
    }

    /// Number of analytic shapes (boxes, spheres and capsules).
    pub fn primitive_count(&self) -> usize {
        self.primitives.len()
    }

    /// Number of fallback triangles.
    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    /// Whether there is any collision: shapes, triangles or terrain.
    pub fn has_geometry(&self) -> bool {
        !self.primitives.is_empty() || !self.triangles.is_empty() || self.terrain.is_some()
    }

    /// The ground of the area, if it has one.
    pub fn terrain(&self) -> Option<&Heightfield> {
        self.terrain.as_ref()
    }

    /// Set the ground from the heights of the area's NAVI grid, in [`NAVI_HEIGHT_UNIT`]. A grid
    /// without heights leaves the ground as it was.
    pub fn set_terrain(&mut self, grid: &NavGrid) {
        if grid.heights.len() != grid.columns * grid.rows {
            return;
        }
        let heights = grid
            .heights
            .iter()
            .map(|&h| f32::from(h) * NAVI_HEIGHT_UNIT)
            .collect();
        self.terrain = Heightfield::new(
            [grid.origin[0], grid.origin[1]],
            grid.cell_size,
            grid.columns,
            grid.rows,
            heights,
        );
    }

    /// Set the box of placeable `object` (world space, `min` and `max` corners). A blocking box
    /// stops rays, so a closed door or a chest blocks sight; an open door's box does not block.
    /// A box is replaced by the next call for its object.
    pub fn set_obstacle(&mut self, object: ObjectId, min: Vec3, max: Vec3, blocking: bool) {
        self.set_obstacle_shape(object, min, max, blocking, None);
    }

    /// Set placeable `object`'s obstacle: its own shape when it has one (rays hit the shape), else its
    /// box. `min` and `max` are the box of its draws, which the box is when there is no shape.
    pub fn set_obstacle_shape(
        &mut self,
        object: ObjectId,
        min: Vec3,
        max: Vec3,
        blocking: bool,
        shape: Option<PlaceableShape>,
    ) {
        match self.obstacles.iter_mut().find(|o| o.object == object) {
            Some(o) => {
                *o = Obstacle {
                    object,
                    min,
                    max,
                    blocking,
                    shape,
                }
            }
            None => self.obstacles.push(Obstacle {
                object,
                min,
                max,
                blocking,
                shape,
            }),
        }
    }

    /// The nearest surface hit by a ray, of the shapes, the triangles, the ground and the blocking
    /// placeable boxes. `dir` need not be normalized. `None` if the ray misses everything or `dir`
    /// is zero.
    pub fn ray_cast(&self, origin: Vec3, dir: Vec3) -> Option<Hit> {
        self.ray_cast_groups(origin, dir, group::ALL)
    }

    /// [`Collision::ray_cast`] restricted to the shapes whose group tags share a bit with `mask`
    /// (see [`group`]): the exe's query with a flag word (pass 270). The blocking placeable boxes
    /// count when the mask has [`group::PLACEABLES`]. The ground counts always: its group is not
    /// decoded.
    pub fn ray_cast_groups(&self, origin: Vec3, dir: Vec3, mask: u32) -> Option<Hit> {
        let len = v_len(dir);
        if len < 1e-12 {
            return None;
        }
        let d = v_scale(dir, 1.0 / len);

        let mut best: Option<(f32, Vec3)> = None;
        let mut consider = |hit: Option<(f32, Vec3)>| {
            if let Some((t, n)) = hit {
                if best.is_none_or(|(bt, _)| t < bt) {
                    best = Some((t, n));
                }
            }
        };
        self.index.along(origin, d, f32::INFINITY, |item| {
            if self.groups_of(item) & mask != 0 {
                consider(self.hit_item(item, origin, d));
            }
        });
        let obstacles = if mask & group::PLACEABLES != 0 {
            &self.obstacles[..]
        } else {
            &[]
        };
        for o in obstacles.iter().filter(|o| o.blocking) {
            if let Some(shape) = &o.shape {
                for prim in &shape.primitives {
                    consider(prim.ray(origin, d));
                }
                for tri in &shape.triangles {
                    consider(ray_triangle(origin, d, tri));
                }
                continue;
            }
            let half = v_scale(v_sub(o.max, o.min), 0.5);
            let center = v_add(o.min, half);
            consider(
                Primitive::Box {
                    center,
                    rotation: IDENTITY_QUAT,
                    half_extents: half,
                }
                .ray(origin, d),
            );
        }
        if let Some(terrain) = &self.terrain {
            consider(terrain.ray(origin, d));
        }

        best.map(|(distance, normal)| Hit {
            distance,
            point: v_add(origin, v_scale(d, distance)),
            normal,
        })
    }

    /// The nearest architectural surface along a unit ray, with its sound material ID.
    /// Use the area geometry here: actors and movable props are too small to define a room.
    pub fn acoustic_surface(&self, origin: Vec3, direction: Vec3, range: f32) -> Option<(f32, u32)> {
        let mut closest = range;
        let mut material = 0;
        self.index.along(origin, direction, range, |item| {
            if self.groups_of(item) & group::STATICGEOMETRY == 0 {
                return;
            }
            if let Some((distance, _)) = self
                .hit_item(item, origin, direction)
                .filter(|(distance, _)| (0.08..closest).contains(distance))
            {
                closest = distance;
                material = self.material_of(item);
            }
        });
        if direction[2] < 0.0 {
            if let Some((distance, _)) = self
                .terrain
                .as_ref()
                .and_then(|terrain| terrain.ray(origin, direction))
                .filter(|(distance, _)| *distance >= 0.08 && *distance + TERRAIN_SURFACE_GAP < closest)
            {
                return Some((distance, 0));
            }
        }
        (closest < range).then_some((closest, material))
    }

    /// Check for meaningful cover at an outdoor ambient source. A roof should cover at
    /// least two neighboring rays; this ignores thin projections and freestanding walls.
    pub fn shelters_from_wind(&self, point: Vec3) -> bool {
        let mut covered = 0;
        for [x, y] in [[0.0, 0.0], [0.55, 0.35], [-0.55, -0.35]] {
            let origin = [point[0] + x, point[1] + y, point[2] + 0.15];
            if self.acoustic_surface(origin, [0.0, 0.0, 1.0], 32.0).is_some() {
                covered += 1;
            }
        }
        covered >= 2
    }

    /// The ARL upper bound of the indoor room under the point, where a roof could be present.
    pub fn acoustic_room_top(&self, point: Vec3, indoor_zone: bool) -> Option<f32> {
        if self.room_tops.is_empty() || (self.has_skydome && !indoor_zone) {
            return None;
        }
        let room = self.room_below(point)?;
        self.room_tops
            .iter()
            .find_map(|&(id, z)| (id == room && z.is_finite() && z > point[2]).then_some(z))
    }

    /// The height of the floor under `(x, y)` for a probe that starts at `start`: the highest
    /// surface at or below `start` whose normal is up. Water is not floor, its meshes are not in
    /// the collision. None if there is no floor below `start`.
    pub fn floor_height(&self, x: f32, y: f32, start: f32) -> Option<f32> {
        self.floor_surface(x, y, start).map(|(z, _)| z)
    }

    /// The sound material of the floor under `(x, y)`: the material of the surface
    /// [`Collision::floor_height`] finds, the footstep surface of a walk on it (the `ID` of
    /// `sound_movement_footsteps`). 0 where the floor is the ground of the NAVI grid, which has no
    /// material. None if there is no floor below `start`.
    pub fn floor_material(&self, x: f32, y: f32, start: f32) -> Option<u32> {
        self.floor_surface(x, y, start)
            .map(|(_, material)| material)
    }

    /// The sound materials a walker can stand on in this area: those of every primitive and of the triangles that face
    /// up (the same `FLOOR_NORMAL_Z` test as [`Collision::floor_height`]), and 0 for the NAVI ground when the area has
    /// one. The audio sweep (pass 700) asks each of them for a footstep.
    pub fn floor_materials(&self) -> std::collections::BTreeSet<u32> {
        let mut out: std::collections::BTreeSet<u32> =
            self.primitive_materials.iter().copied().collect();
        for (t, &material) in self.triangles.iter().zip(&self.triangle_materials) {
            let (a, b) = (v_sub(t[1], t[0]), v_sub(t[2], t[0]));
            let n = [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ];
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if len > 1e-9 && (n[2] / len).abs() > FLOOR_NORMAL_Z {
                out.insert(material);
            }
        }
        if self.terrain.is_some() {
            out.insert(0);
        }
        out
    }

    /// The height and the sound material of the floor under `(x, y)` (see [`Collision::floor_height`]).
    fn floor_surface(&self, x: f32, y: f32, start: f32) -> Option<(f32, u32)> {
        self.floor_source(x, y, start)
            .map(|(z, material, ..)| (z, material))
    }

    /// [`Collision::floor_surface`] with the kind of surface the height comes from: `primitive`,
    /// `triangle`, `terrain` (the NAVI ground, with no surface near) or `terrain over primitive`
    /// and `terrain over triangle`, and the index of the primitive or triangle. For diagnostics.
    ///
    /// The NAVI ground is a quantised copy of the rooms' floors (steps of 1/16 m, one value per
    /// cell), so it often lies a few centimetres above the real surface it stands for. Where it
    /// wins the height, but a surface of the rooms lies at most [`TERRAIN_SURFACE_GAP`] below it,
    /// the floor is that surface: its sound material is the footstep surface. (Before pass 227 the
    /// ground won outright and 5,000 of the Anvil's 61,000 walkable cells, and the party's path,
    /// read as material 0.)
    pub fn floor_source(
        &self,
        x: f32,
        y: f32,
        start: f32,
    ) -> Option<(f32, u32, &'static str, usize)> {
        // Nonwalkable collision shapes still block movement and sight, but cannot support
        // a character. Some rocks use capsules that extend above their visible surface.
        let best = self.geometry_floor(x, y, start, |item| {
            let groups = self.groups_of(item);
            groups == group::ALL || groups & group::NONWALKABLE == 0
        });
        if let Some(h) = self.terrain.as_ref().and_then(|t| t.height_at(x, y)) {
            if h <= start && best.is_none_or(|(b, ..)| h > b) {
                return Some(match best {
                    Some((z, material, kind, index)) if h - z <= TERRAIN_SURFACE_GAP => (
                        h,
                        material,
                        if kind == "primitive" {
                            "terrain over primitive"
                        } else {
                            "terrain over triangle"
                        },
                        index,
                    ),
                    _ => (h, 0, "terrain", 0),
                });
            }
        }
        best
    }

    /// Find the authored surface at a placement point. The stock snap (0x7da4f0, 0x7d8eb0)
    /// queries walkable static geometry and placeables, independent of NAVI heights.
    pub fn snap_floor_height(&self, point: Vec3) -> Option<f32> {
        let probe = |height| {
            self.geometry_floor(point[0], point[1], point[2] + height, |item| {
                let groups = self.groups_of(item);
                groups & group::SIGHT != 0 && groups & group::NONWALKABLE == 0
            })
            .map(|(z, ..)| z)
        };
        probe(2.0).or_else(|| probe(SNAP_FAR_PROBE))
    }

    fn geometry_floor(
        &self,
        x: f32,
        y: f32,
        start: f32,
        accepts: impl Fn(u32) -> bool,
    ) -> Option<(f32, u32, &'static str, usize)> {
        let origin = [x, y, start];
        let mut best: Option<(f32, u32, &'static str, usize)> = None;
        for &item in self.index.at(x, y) {
            if !accepts(item) {
                continue;
            }
            let Some((t, n)) = self.hit_item(item, origin, [0.0, 0.0, -1.0]) else {
                continue;
            };
            if n[2] > FLOOR_NORMAL_Z {
                let z = start - t;
                if best.is_none_or(|(b, ..)| z > b) {
                    let (kind, index) = if item & PRIMITIVE_BIT != 0 {
                        ("primitive", (item & !PRIMITIVE_BIT) as usize)
                    } else {
                        ("triangle", item as usize)
                    };
                    best = Some((z, self.material_of(item), kind, index));
                }
            }
        }
        best
    }

    /// 0x5d1e00 casts down from two metres above the supplied sample point, accepts
    /// static geometry with a room ID and skips hits flagged as placeables.
    pub fn room_below(&self, point: Vec3) -> Option<i32> {
        let origin = [point[0], point[1], point[2] + 2.0];
        let mut closest = f32::INFINITY;
        let mut result = None;
        for &item in self.index.at(point[0], point[1]) {
            if self.groups_of(item) & group::STATICGEOMETRY == 0 {
                continue;
            }
            let Some((distance, _)) = self.hit_item(item, origin, [0.0, 0.0, -1.0]) else {
                continue;
            };
            if distance >= closest {
                continue;
            }
            let id = self
                .room_geometry
                .iter()
                .find_map(|(room, primitives, triangles)| {
                    let belongs = if item & PRIMITIVE_BIT != 0 {
                        primitives.contains(&((item & !PRIMITIVE_BIT) as usize))
                    } else {
                        triangles.contains(&(item as usize))
                    };
                    belongs.then_some(*room)
                });
            if let Some(id) = id {
                closest = distance;
                result = Some(id);
            }
        }
        result
    }

    /// The hit of a ray on one item of the spatial index.
    fn hit_item(&self, item: u32, origin: Vec3, dir: Vec3) -> Option<(f32, Vec3)> {
        if item & PRIMITIVE_BIT != 0 {
            self.primitives[(item & !PRIMITIVE_BIT) as usize].ray(origin, dir)
        } else {
            ray_triangle(origin, dir, &self.triangles[item as usize])
        }
    }

    /// The group tags of an item of the spatial index (every group if the list is short).
    fn groups_of(&self, item: u32) -> u32 {
        let (list, index) = if item & PRIMITIVE_BIT != 0 {
            (&self.primitive_groups, (item & !PRIMITIVE_BIT) as usize)
        } else {
            (&self.triangle_groups, item as usize)
        };
        list.get(index).copied().unwrap_or(group::ALL)
    }

    /// The sound material of an item of the spatial index (0 if the material list is short).
    fn material_of(&self, item: u32) -> u32 {
        if item & PRIMITIVE_BIT != 0 {
            self.primitive_materials
                .get((item & !PRIMITIVE_BIT) as usize)
                .copied()
                .unwrap_or(0)
        } else {
            self.triangle_materials
                .get(item as usize)
                .copied()
                .unwrap_or(0)
        }
    }

    /// Collision geometry of an area: the environment layout (`<environment>.rml`), then the
    /// layouts of its rooms. Use the same primary layouts as the scene: loading a distant terrain
    /// mesh along with the near one places a second walk surface over the ground.
    ///
    /// Models without a PHY are visual only and are skipped. Water meshes are left out. The
    /// ground is not set here, see [`Collision::set_terrain`].
    pub fn for_area(rm: &ResMan, area: &Area) -> Result<Collision> {
        let mut collision = Collision {
            has_skydome: !area.skydome.is_empty(),
            ..Collision::default()
        };
        let mut water = HashMap::default();
        let rooms = area.rooms.iter().filter(|room| !room.file.is_empty());
        let (environment, layouts) = area_room_layouts(
            rm,
            &area.environment,
            rooms.clone().map(|room| room.file.as_str()),
        );
        collision.add_layouts(rm, environment, &mut water, true)?;
        for (room, layout) in rooms.zip(layouts) {
            let start = (collision.primitives.len(), collision.triangles.len());
            collision.add_layouts(rm, layout, &mut water, false)?;
            if let Ok(id) = i32::try_from(room.id) {
                collision.room_geometry.push((
                    id,
                    start.0..collision.primitives.len(),
                    start.1..collision.triangles.len(),
                ));
                if let Some(top) = room.upper_right {
                    collision.room_tops.push((id, top[2]));
                }
            }
        }
        Ok(collision.indexed())
    }

    /// Add the models of the room’s primary layouts that are not already loaded.
    fn add_layouts(
        &mut self,
        rm: &ResMan,
        layouts: Vec<String>,
        water: &mut HashMap<String, bool>,
        environment: bool,
    ) -> Result<()> {
        for layout in layouts {
            let Ok(bytes) = rm.get(&layout, ftype("rml")) else {
                continue;
            };
            let rml = RoomModels::parse(&bytes)?;
            let frame = Transform {
                position: rml.position,
                rotation: rml.orientation,
            };
            for model in &rml.models {
                self.add_model(rm, &frame, model, water)?;
                if environment {
                    self.environment_models += 1;
                }
            }
        }
        Ok(())
    }

    /// Whether the material `name` (a MAO, with or without its extension) is a water surface.
    /// Cached by name in `cache`.
    fn is_water(rm: &ResMan, name: &str, cache: &mut HashMap<String, bool>) -> bool {
        if let Some(&water) = cache.get(name) {
            return water;
        }
        let stem = match name.rsplit_once('.') {
            Some((stem, ext)) if ext.eq_ignore_ascii_case("mao") => stem,
            _ => name,
        };
        let water = rm
            .get(stem, ftype("mao"))
            .ok()
            .and_then(|bytes| MaterialData::parse(&bytes).ok())
            .is_some_and(|data| data.material.eq_ignore_ascii_case(WATER_MATERIAL));
        cache.insert(name.to_owned(), water);
        water
    }

    fn add_model(
        &mut self,
        rm: &ResMan,
        room: &Transform,
        model: &RoomModel,
        water: &mut HashMap<String, bool>,
    ) -> Result<()> {
        let Ok(phy_data) = rm.get(&model.resref, ftype("phy")) else {
            return Ok(());
        };
        let phy = Phy::parse(&phy_data)?;
        self.phy_models += 1;

        let mmh = rm.get(&model.resref, ftype("mmh"))?;
        let needs_mesh = phy.mesh_shape_count() > 0;
        let msh = if needs_mesh {
            let name = msh_name(&mmh)?;
            let stem = name.strip_suffix(".msh").unwrap_or(&name);
            Some(rm.get(stem, ftype("msh"))?)
        } else {
            None
        };
        let data = ModelData::parse(&mmh, msh.as_deref())?;

        // Model placement: room * T(pos) * R(orient), with the model scale applied to its points.
        let frame = room.compose(&Transform {
            position: model.position,
            rotation: model.orientation,
        });
        let scale = if model.scale > 0.0 { model.scale } else { 1.0 };

        let mut nodes = Vec::new();
        let mut mesh_nodes = Vec::new();
        collect_nodes(
            &data.roots,
            &Transform::IDENTITY,
            0,
            &mut nodes,
            &mut mesh_nodes,
            0,
        );

        for shape in &phy.shapes {
            let (node, material) = nodes
                .iter()
                .find(|(name, _, _)| *name == shape.node)
                .map_or((Transform::IDENTITY, 0), |(_, t, m)| (*t, *m));
            let local = node.compose(&shape.local);
            let world = place(&frame, scale, &local);
            match shape.kind {
                ShapeKind::Box { half_extents } => self.primitives.push(Primitive::Box {
                    center: world.position,
                    rotation: world.rotation,
                    half_extents: v_scale(half_extents, scale),
                }),
                ShapeKind::Sphere { radius } => self.primitives.push(Primitive::Sphere {
                    center: world.position,
                    radius: radius * scale,
                }),
                ShapeKind::Capsule { radius, height } => {
                    // The capsule is along its local X axis, see the phy module docs.
                    let axis = quat_rotate(world.rotation, [1.0, 0.0, 0.0]);
                    let half = v_scale(axis, height * 0.5 * scale);
                    self.primitives.push(Primitive::Capsule {
                        a: v_sub(world.position, half),
                        b: v_add(world.position, half),
                        radius: radius * scale,
                    });
                }
                ShapeKind::Mesh => {}
            }
            self.primitive_materials
                .resize(self.primitives.len(), material);
            self.primitive_groups
                .resize(self.primitives.len(), shape.groups);
        }
        // The render triangles stand in for the cooked mesh shapes: they carry the tags of the
        // PHY's mesh shapes (the union, when there are several).
        let mesh_groups = phy
            .shapes
            .iter()
            .filter(|s| s.kind == ShapeKind::Mesh)
            .fold(0, |acc, s| acc | s.groups);

        if needs_mesh {
            self.mesh_fallback_models += 1;
            for (node_transform, mesh_index, material) in &mesh_nodes {
                let Some(mesh) = data.meshes.get(*mesh_index) else {
                    continue;
                };
                if Self::is_water(rm, &mesh.material_name, water) {
                    self.water_meshes += 1;
                    continue;
                }
                let to_world = |p: Vec3| frame.apply(v_scale(node_transform.apply(p), scale));
                for tri in mesh.indices.as_chunks::<3>().0 {
                    let mut points = [[0.0; 3]; 3];
                    let mut valid = true;
                    for (k, &index) in tri.iter().enumerate() {
                        match mesh.vertices.positions.get(index as usize) {
                            Some(p) => points[k] = to_world(*p),
                            None => valid = false,
                        }
                    }
                    if valid {
                        self.triangles.push(points);
                    }
                }
                self.triangle_materials
                    .resize(self.triangles.len(), *material);
                self.triangle_groups
                    .resize(self.triangles.len(), mesh_groups);
            }
        }
        Ok(())
    }
}

/// Flatten an MMH hierarchy into node transforms by name, and the meshes with their transforms.
/// Each node carries its sound material (MMH field 6330): its own, else its parent's (`material`
/// is the parent's, 0 at the roots).
fn collect_nodes(
    nodes: &[ModelNode],
    parent: &Transform,
    material: u32,
    names: &mut Vec<(String, Transform, u32)>,
    meshes: &mut Vec<(Transform, usize, u32)>,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    for node in nodes {
        let local = Transform {
            position: node.position,
            rotation: node.rotation,
        };
        let world = parent.compose(&local);
        let material = if node.sound_material != 0 {
            node.sound_material
        } else {
            material
        };
        names.push((node.name.clone(), world, material));
        if let Some(index) = node.mesh {
            meshes.push((world, index, material));
        }
        collect_nodes(&node.children, &world, material, names, meshes, depth + 1);
    }
}

/// How far a walker can step up a ledge or a stair, in metres (unverified). A rise of more is a wall.
pub const STEP_UP: f32 = 0.5;

/// The far probe of the engine's snap to the walkmesh (`FUN_007d8eb0` at 0x00b23304, pass 77): when no floor
/// is found a step above a point, the floor is looked for from this far above it, and the highest is taken.
pub const SNAP_FAR_PROBE: f32 = 100_000.0;
/// The planner's step between two neighbouring cells, in metres: the heights differ by less than this, up or down
/// (the exe's edge test `0xa455c0`, with the height difference of `0xa49320` in 1/16 m).
pub const EDGE_STEP: f32 = 0.5;
/// How far a walker can drop from one cell to the next, in metres (the port's own rule before pass 299, unused now).
pub const STEP_DOWN: f32 = 1.0;
/// A wall within this distance of a cell's centre makes the cell solid, in metres (unverified).
const WALL_RADIUS: f32 = 0.3;
/// A shape must rise this far above the ground to block a walk, in metres (unverified).
const WALL_HEIGHT: f32 = 1.0;
/// Cells a route search may expand before it settles for the closest cell it reached.
const MAX_EXPANSIONS: usize = 60_000;
/// The thinnest placeable box that blocks a walk, in metres (unverified). Thinner boxes (posts,
/// rails, bars) do not: in the Cousland courtyard the thin ones closed the courtyard together.
pub const PLACEABLE_MIN_DEPTH: f32 = 0.8;

/// How a primitive (a box, a sphere or a capsule of a PHY) makes cells solid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Footprint {
    /// The distance in the xy plane, measuring a box in its local X and Y only (the first port's
    /// rule, kept for the survey: an upright panel comes out as a square).
    Plan,
    /// The least 3D distance from the walker's band of heights above the cell (see
    /// [`Primitive::band_distance`]): an upright panel is a thin wall.
    Band,
    /// Primitives make no walls.
    Off,
}

/// Which static shapes of an area are walls for the planner. The survey of `gaps/world-flow.md`
/// compares these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WallPolicy {
    /// Steep triangles (the cooked meshes of PHYs, or render triangles) are walls.
    pub triangles: bool,
    pub primitives: Footprint,
    /// A primitive's cell is a wall only where the NAVI grid agrees there is an obstacle: not on a
    /// cell of plain open floor (value 1, no obstacle within the agent clearance). See NOTES.md,
    /// 'Planner walls: verified vs guessed'.
    pub navi_confirms_primitives: bool,
    /// The same for the cells of steep triangles.
    pub navi_confirms_triangles: bool,
}

impl WallPolicy {
    /// The policy the port uses (pass 299): none. The exe's planner and walker read the NAVI grid and nothing
    /// else for static geometry (`0xa455c0`: a cell is entered when its value is below 8; the file's 9 and 10 are
    /// the baked walls). Only run-time stamps (placeable footprints) change cells, and those are the placeables
    /// of [`NavMesh::set_placeable`].
    pub const DEFAULT: WallPolicy = WallPolicy {
        triangles: false,
        primitives: Footprint::Off,
        navi_confirms_primitives: false,
        navi_confirms_triangles: false,
    };

    /// The port's policy before pass 299, kept for the surveys and for the tests of the wall machinery
    /// (placeable shapes use it): steep triangles and the PHY primitives are walls, a primitive only where the
    /// NAVI is not plain open floor.
    pub const LEGACY: WallPolicy = WallPolicy {
        triangles: true,
        primitives: Footprint::Band,
        navi_confirms_primitives: true,
        navi_confirms_triangles: false,
    };
}

impl Default for WallPolicy {
    fn default() -> WallPolicy {
        WallPolicy::DEFAULT
    }
}

/// A route over the navmesh: world points from the start, and whether the goal is among them.
/// When it is not, the route ends at the walkable point nearest to the goal.
#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    pub points: Vec<Vec3>,
    pub reached: bool,
}

/// A navigation mesh: the NAVI grid of an area, the collision for floors and walls, and the cells
/// a walker may not enter (solid) or the planner keeps clear of (keep-out).
#[derive(Debug, Clone, PartialEq)]
pub struct NavMesh {
    grid: NavGrid,
    collision: Collision,
    /// Cells a wall, a steep surface or a blocking placeable box passes through. Walkers do not
    /// enter them. It is `walls` or `cover`, cell by cell.
    solid: Vec<bool>,
    /// The cells a wall or a steep surface passes through (the static part of `solid`).
    walls: Vec<bool>,
    /// How many blocking placeable boxes cover each cell (a closed door, a chest).
    cover: Vec<u16>,
    /// How many of those boxes are doors. The planner routes through a cell that only doors
    /// cover (`cover == door_cover`): the walker stops at the door and uses it (see `door_at`).
    door_cover: Vec<u16>,
    /// Each placeable's box cells while it blocks walks (empty if it does not).
    placeables: HashMap<ObjectId, Vec<usize>>,
    /// The doors among `placeables`, in the order they were set.
    doors: Vec<ObjectId>,
    /// The cells next to a solid cell. The planner may pass them (the engine's NAVI marks such
    /// cells walkable, value 9), but a route costs more there, so it keeps off walls where it can.
    near_solid: Vec<bool>,
}

impl NavMesh {
    /// The navigation of an area: the NAVI grid of its ARL and the collision of its rooms.
    pub fn build(rm: &ResMan, area: &Area) -> Result<NavMesh> {
        NavMesh::build_with(rm, area, WallPolicy::DEFAULT)
    }

    /// [`NavMesh::build`] with a wall policy (for the survey and experiments).
    pub fn build_with(rm: &ResMan, area: &Area, policy: WallPolicy) -> Result<NavMesh> {
        let arl = rm.get(&area.environment, ftype("arl"))?;
        let Some(grid) = NavGrid::from_arl(&arl)? else {
            return aurora::error::format_err(format!(
                "ARL \"{}\" has no navigation grid",
                area.environment
            ));
        };
        let mut collision = Collision::for_area(rm, area)?;
        collision.set_terrain(&grid);
        Ok(NavMesh::with_policy(grid, collision, policy))
    }

    /// A navmesh from parts, for tests and synthetic areas.
    pub fn from_parts(grid: NavGrid, collision: Collision) -> NavMesh {
        NavMesh::new(grid, collision)
    }

    fn new(grid: NavGrid, collision: Collision) -> NavMesh {
        NavMesh::with_policy(grid, collision, WallPolicy::DEFAULT)
    }

    fn with_policy(grid: NavGrid, collision: Collision, policy: WallPolicy) -> NavMesh {
        let walls = solid_cells(&grid, &collision, policy);
        let near_solid = dilate(&walls, grid.columns, grid.rows);
        NavMesh {
            cover: vec![0; walls.len()],
            door_cover: vec![0; walls.len()],
            solid: walls.clone(),
            walls,
            placeables: HashMap::default(),
            doors: Vec::new(),
            near_solid,
            grid,
            collision,
        }
    }

    /// Set the box of placeable `object` in the area (world space, `min` and `max` corners), and
    /// whether it blocks. A blocking box stops rays (see [`Collision::set_obstacle`]), and when it
    /// is at least [`PLACEABLE_MIN_DEPTH`] thick, or a door (a thin door still closes a doorway),
    /// its cells are solid, so a route goes round it. A closed door blocks its doorway; an open
    /// door (not blocking) does not. The cells come back when the box stops blocking, as walls
    /// keep theirs.
    ///
    /// A door that `openable` (usable and not locked) is routed through: its cells are not walls
    /// for the planner, and the walker uses the door when it reaches them (see [`NavMesh::door_at`]).
    /// Any other blocking box is a wall for the planner too.
    pub fn set_placeable(
        &mut self,
        object: ObjectId,
        min: Vec3,
        max: Vec3,
        blocking: bool,
        door: bool,
        openable: bool,
    ) {
        self.set_placeable_shape(object, min, max, blocking, door, openable, None);
    }

    /// [`NavMesh::set_placeable`] for a placeable with its own collision: when `shape` is given, its
    /// cells are the shape's footprint (see [`placeable_shape`]), and rays hit the shape. Without one
    /// the box is used. `min` and `max` (the box of the draws) decide whether the placeable is thick
    /// enough to block the planner.
    #[allow(clippy::too_many_arguments)]
    pub fn set_placeable_shape(
        &mut self,
        object: ObjectId,
        min: Vec3,
        max: Vec3,
        blocking: bool,
        door: bool,
        openable: bool,
        shape: Option<PlaceableShape>,
    ) {
        let thick = (max[0] - min[0]).min(max[1] - min[1]) >= PLACEABLE_MIN_DEPTH;
        let cells = if blocking && (thick || door) {
            match &shape {
                Some(s) => shape_cells_of(&self.grid, &s.primitives, &s.triangles, Footprint::Band),
                None => box_cells(&self.grid, min, max),
            }
        } else {
            Vec::new()
        };
        if blocking && std::env::var_os("DAO_ROUTE_LOG").is_some() {
            // The footprint the placeable had before (its box) and now (its shape), in cells.
            eprintln!(
                "[footprint] {object:?} shaped {} cells {} box {}",
                shape.is_some(),
                cells.len(),
                box_cells(&self.grid, min, max).len()
            );
        }
        self.collision
            .set_obstacle_shape(object, min, max, blocking, shape);
        let old = self.placeables.get(&object).cloned().unwrap_or_default();
        let routed = door && openable && !cells.is_empty();
        let was_routed = self.doors.contains(&object);
        if old == cells && was_routed == routed {
            return;
        }
        for &i in &old {
            self.cover[i] -= 1;
            if was_routed {
                self.door_cover[i] -= 1;
            }
        }
        for &i in &cells {
            self.cover[i] += 1;
            if routed {
                self.door_cover[i] += 1;
            }
        }
        for &i in old.iter().chain(&cells) {
            self.solid[i] = self.walls[i] || self.cover[i] > 0;
        }
        self.near_solid = dilate(&self.solid, self.grid.columns, self.grid.rows);
        self.doors.retain(|&d| d != object);
        if routed {
            self.doors.push(object);
        }
        if cells.is_empty() {
            self.placeables.remove(&object);
        } else {
            self.placeables.insert(object, cells);
        }
    }

    /// Debug (`DAO_ROUTE_LOG`): the cells a straight line from `from` to `to` crosses, one line each, with what
    /// makes each one solid: the NAVI value (10 = blocked, 9 = obstacle margin), the primitives and steep triangles
    /// that mark it before the NAVI check (indices into the area's PHY lists), and the placeable cover.
    pub fn describe_line(&self, from: Vec3, to: Vec3) -> String {
        let g = &self.grid;
        let len = ((to[0] - from[0]).powi(2) + (to[1] - from[1]).powi(2)).sqrt();
        let steps = ((len / (g.cell_size * 0.5)).ceil() as usize).max(1);
        let mut out = String::new();
        let mut last = None;
        for k in 0..=steps {
            let t = k as f32 / steps as f32;
            let p = [
                from[0] + (to[0] - from[0]) * t,
                from[1] + (to[1] - from[1]) * t,
                from[2],
            ];
            let Some((c, r)) = g.cell_at(p) else {
                continue;
            };
            if last == Some((c, r)) {
                continue;
            }
            last = Some((c, r));
            let i = r * g.columns + c;
            let ground = if g.heights.len() == g.columns * g.rows {
                f32::from(g.heights[i]) * NAVI_HEIGHT_UNIT
            } else {
                from[2]
            };
            let centre = g.cell_center(c, r);
            let mut prims = Vec::new();
            for (n, prim) in self.collision.primitives.iter().enumerate() {
                let (zlo, zhi) = prim.z_range();
                if zlo > ground + STEP_UP || zhi < ground + WALL_HEIGHT {
                    continue;
                }
                if prim.footprint_distance(centre, ground, Footprint::Band) <= WALL_RADIUS {
                    prims.push(n);
                }
            }
            let mut tris = 0;
            for tri in &self.collision.triangles {
                let normal = v_cross(v_sub(tri[1], tri[0]), v_sub(tri[2], tri[0]));
                let len = v_len(normal);
                if len < 1e-9 || (normal[2] / len).abs() >= FLOOR_NORMAL_Z {
                    continue;
                }
                let zlo = tri[0][2].min(tri[1][2]).min(tri[2][2]);
                let zhi = tri[0][2].max(tri[1][2]).max(tri[2][2]);
                if zlo > ground + STEP_UP || zhi < ground + WALL_HEIGHT {
                    continue;
                }
                if tri_dist_xy(centre, tri) <= WALL_RADIUS {
                    tris += 1;
                }
            }
            let navi = g.cells[i];
            out.push_str(&format!(
                "({c},{r}) at {:.1},{:.1} navi {navi} walk {} solid {} wall {} cover {} prims {prims:?} steep {tris}\n",
                centre[0],
                centre[1],
                g.is_walkable_cell(c, r),
                self.solid[i],
                self.walls[i],
                self.cover[i],
            ));
        }
        out
    }

    /// Debug (`DAO_ROUTE_LOG`): what the planner sees around a route that did not reach `goal`,
    /// one line: the cells of the start, the goal and the route's end, and within 3 m of the end
    /// the solid, wall and door cells counted, and the doors listed.
    pub fn describe_route_failure(&self, start: Vec3, goal: Vec3, end: Vec3) -> String {
        let region = self.describe_region(goal, 16);
        let g = &self.grid;
        let cell = |p: Vec3| g.cell_at(p);
        let state = |c: Option<(usize, usize)>| match c {
            None => "off-grid".to_owned(),
            Some((c, r)) => {
                let i = r * g.columns + c;
                format!(
                    "({c},{r}) walk {} solid {} wall {} cover {} door {:?}",
                    g.is_walkable_cell(c, r),
                    self.solid[i],
                    self.walls[i],
                    self.cover[i],
                    self.door_at((c, r)).map(|d| format!("{d:?}"))
                )
            }
        };
        let mut solid = 0;
        let mut doors = Vec::new();
        if let Some((ec, er)) = cell(end) {
            let reach = (3.0 / g.cell_size).ceil() as isize;
            for dr in -reach..=reach {
                for dc in -reach..=reach {
                    let (c, r) = (ec as isize + dc, er as isize + dr);
                    if c < 0 || r < 0 || c >= g.columns as isize || r >= g.rows as isize {
                        continue;
                    }
                    let (c, r) = (c as usize, r as usize);
                    let i = r * g.columns + c;
                    if self.solid[i] {
                        solid += 1;
                    }
                    if let Some(d) = self.door_at((c, r)) {
                        if !doors.contains(&d) {
                            doors.push(d);
                        }
                    }
                }
            }
        }
        let start_index = cell(start).map(|(c, r)| r * g.columns + c);
        let covers: Vec<ObjectId> = self
            .placeables
            .iter()
            .filter(|(_, cells)| start_index.is_some_and(|i| cells.contains(&i)))
            .map(|(id, _)| *id)
            .collect();
        format!(
            "route end {:.1},{:.1} | start {} | goal {} | end {} | solid cells within 3 m {solid} | doors {doors:?} | placeables over the start {covers:?}\n{region}",
            end[0],
            end[1],
            state(cell(start)),
            state(cell(goal)),
            state(cell(end)),
        )
    }

    /// Debug (`DAO_ROUTE_LOG`): the grid around `center`, `half` cells each way, one row per line with
    /// the north row first. `.` a walkable free cell, `#` a solid one, `x` a cell the walker cannot stand
    /// on, `?` off the grid; the centre is `@`. The height of the centre cell follows, in grid units.
    pub fn describe_region(&self, center: Vec3, half: isize) -> String {
        let g = &self.grid;
        let Some((cc, cr)) = g.cell_at(center) else {
            return "region: the centre is off the grid".to_owned();
        };
        let mut out = String::new();
        for r in (cr as isize - half..=cr as isize + half).rev() {
            for c in cc as isize - half..=cc as isize + half {
                let ch = if c < 0 || r < 0 || c as usize >= g.columns || r as usize >= g.rows {
                    '?'
                } else {
                    let (c, r) = (c as usize, r as usize);
                    if (c, r) == (cc, cr) {
                        '@'
                    } else if self.solid[r * g.columns + c] {
                        // W: the walls of the area's collision (the walkable cell is near a wall); P: a placeable's cover
                        if self.walls[r * g.columns + c] {
                            'W'
                        } else {
                            'P'
                        }
                    } else if g.is_walkable_cell(c, r) {
                        '.'
                    } else {
                        'x'
                    }
                };
                out.push(ch);
            }
            out.push('\n');
        }
        // The heights of the same cells in metres (NAVI units), '-' where the walker cannot stand.
        for r in (cr as isize - half..=cr as isize + half).rev() {
            for c in cc as isize - half..=cc as isize + half {
                let text = if c < 0 || r < 0 || c as usize >= g.columns || r as usize >= g.rows {
                    "   ?".to_owned()
                } else {
                    let (c, r) = (c as usize, r as usize);
                    if g.is_walkable_cell(c, r) && !self.solid[r * g.columns + c] {
                        g.heights
                            .get(r * g.columns + c)
                            .map_or("   ?".to_owned(), |h| {
                                format!("{:4.1}", f32::from(*h) * NAVI_HEIGHT_UNIT)
                            })
                    } else {
                        "   -".to_owned()
                    }
                };
                out.push_str(&text);
            }
            out.push('\n');
        }
        let height = g
            .heights
            .get(cr * g.columns + cc)
            .map_or(String::from("none"), |h| h.to_string());
        // Debug: the non-floor triangles whose footprint covers the centre cell, with their z range and normal.
        let (cx, cy) = (center[0], center[1]);
        let mut culprits = Vec::new();
        for tri in &self.collision.triangles {
            let (a, b, c) = (tri[0], tri[1], tri[2]);
            let xmin = a[0].min(b[0]).min(c[0]);
            let xmax = a[0].max(b[0]).max(c[0]);
            let ymin = a[1].min(b[1]).min(c[1]);
            let ymax = a[1].max(b[1]).max(c[1]);
            if cx < xmin || cx > xmax || cy < ymin || cy > ymax {
                continue;
            }
            let normal = v_cross(v_sub(b, a), v_sub(c, a));
            let len = v_len(normal).max(1e-9);
            let nz = (normal[2] / len).abs();
            if nz >= FLOOR_NORMAL_Z {
                continue;
            }
            culprits.push(format!(
                "tri z {:.1}..{:.1} nz {:.2} xy {:.1}..{:.1},{:.1}..{:.1}",
                a[2].min(b[2]).min(c[2]),
                a[2].max(b[2]).max(c[2]),
                nz,
                xmin,
                xmax,
                ymin,
                ymax
            ));
        }
        for prim in &self.collision.primitives {
            let b = prim.xy_bounds();
            if cx < b[0] || cx > b[2] || cy < b[1] || cy > b[3] {
                continue;
            }
            let (zlo, zhi) = prim.z_range();
            culprits.push(format!(
                "prim {prim:?} z {zlo:.1}..{zhi:.1} xy {:.1}..{:.1},{:.1}..{:.1}",
                b[0], b[2], b[1], b[3]
            ));
        }
        out.push_str(&format!(
            "\ncentre culprits {}: {:?}",
            culprits.len(),
            culprits.iter().take(12).collect::<Vec<_>>()
        ));
        out.push_str(&format!(
            "\nregion centre cell ({cc},{cr}) height {height}, cell size {}, origin {:?}; walls {} of {} cells, solid {}, walkable {}",
            g.cell_size,
            g.origin,
            self.walls.iter().filter(|w| **w).count(),
            self.walls.len(),
            self.solid.iter().filter(|w| **w).count(),
            (0..g.rows)
                .flat_map(|r| (0..g.columns).map(move |c| (c, r)))
                .filter(|&(c, r)| g.is_walkable_cell(c, r))
                .count()
        ));
        out
    }

    /// The door whose closed box covers `cell`, if one does. The planner routes through such a
    /// cell, and a walker that reaches it opens the door (see `World::walk`).
    pub fn door_at(&self, cell: (usize, usize)) -> Option<ObjectId> {
        let i = cell.1 * self.grid.columns + cell.0;
        self.doors.iter().copied().find(|d| {
            self.placeables
                .get(d)
                .is_some_and(|cells| cells.contains(&i))
        })
    }

    pub fn grid(&self) -> &NavGrid {
        &self.grid
    }

    pub fn collision(&self) -> &Collision {
        &self.collision
    }

    /// Whether a point lies on a walkable cell that is not solid. The height is not checked.
    pub fn is_walkable(&self, point: Vec3) -> bool {
        self.grid
            .cell_at(point)
            .is_some_and(|(c, r)| self.walker_ok(c, r))
    }

    /// Whether `point` lies on a grid cell the planner may not enter (NAVI 9 or 10): a walker can spawn or be
    /// left there (2 percent of the saved positions), and steps onto any grid cell on its way to open floor.
    pub fn on_blocked_cell(&self, point: Vec3) -> bool {
        self.grid
            .cell_at(point)
            .is_some_and(|(c, r)| !self.grid.is_walkable_cell(c, r))
    }

    /// Whether `point` lies on a grid cell at all.
    pub fn on_grid(&self, point: Vec3) -> bool {
        self.grid.cell_at(point).is_some()
    }

    /// Whether `point` lies on a solid cell: a walker there is inside a shape (a walker can spawn
    /// or be left inside one, by a cutscene), and may step out through solid cells (`find_route`).
    pub fn inside_solid(&self, point: Vec3) -> bool {
        self.grid
            .cell_at(point)
            .is_some_and(|(c, r)| self.solid[r * self.grid.columns + c])
    }

    /// The solid cells a walker that starts at `from` (a solid cell) walks through to the nearest free
    /// cell, as a mask: the breadth-first layers of solid cells out from `from`, up to the layer that
    /// touches a free walkable cell. Empty when there is no free cell within [`ESCAPE_STEPS_MAX`]
    /// steps (a wall, not a shape the walker is in). The shape can be any size: only the way out
    /// is taken, so a walker at the edge of a big box leaves at once.
    fn solid_component(&self, from: (usize, usize)) -> Vec<bool> {
        let (cols, rows) = (self.grid.columns, self.grid.rows);
        if let Some(mask) = self.connected_solid(from) {
            return mask;
        }
        let mut mask = vec![false; cols * rows];
        mask[from.1 * cols + from.0] = true;
        let mut frontier = vec![from];
        for _ in 0..ESCAPE_STEPS_MAX {
            let mut next = Vec::new();
            for &(c, r) in &frontier {
                for dr in -1isize..=1 {
                    for dc in -1isize..=1 {
                        let (nc, nr) = (c as isize + dc, r as isize + dr);
                        if nc < 0 || nr < 0 || nc as usize >= cols || nr as usize >= rows {
                            continue;
                        }
                        let (nc, nr) = (nc as usize, nr as usize);
                        let i = nr * cols + nc;
                        if !self.solid[i] {
                            // A free cell is a way out from a straight step only: a diagonal one
                            // cuts the corner of two solid cells, which the planner does not do.
                            if (dc == 0 || dr == 0)
                                && self.grid.is_walkable_cell(nc, nr)
                                && self.open_ground((nc, nr))
                            {
                                // The way out: the solid walked through so far is the mask.
                                return mask;
                            }
                        } else if !mask[i] {
                            mask[i] = true;
                            next.push((nc, nr));
                        }
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        vec![false; cols * rows]
    }

    /// Whether the free walkable cell `from` is open ground: at least [`OPEN_GROUND_CELLS`] free
    /// walkable cells are connected to it (8-neighbours). A pocket between two shapes is not a way out.
    fn open_ground(&self, from: (usize, usize)) -> bool {
        let (cols, rows) = (self.grid.columns, self.grid.rows);
        let mut seen: HashSet<(usize, usize)> = [from].into_iter().collect();
        let mut stack = vec![from];
        while let Some((c, r)) = stack.pop() {
            if seen.len() >= OPEN_GROUND_CELLS {
                return true;
            }
            for dr in -1isize..=1 {
                for dc in -1isize..=1 {
                    let (nc, nr) = (c as isize + dc, r as isize + dr);
                    if nc < 0 || nr < 0 || nc as usize >= cols || nr as usize >= rows {
                        continue;
                    }
                    let cell = (nc as usize, nr as usize);
                    if self.walker_ok(cell.0, cell.1) && seen.insert(cell) {
                        stack.push(cell);
                    }
                }
            }
        }
        seen.len() >= OPEN_GROUND_CELLS
    }

    /// The solid cells connected to `from` (8-neighbours), as a mask, when there are at most
    /// [`ESCAPE_CELLS_MAX`] of them. None for a bigger solid.
    fn connected_solid(&self, from: (usize, usize)) -> Option<Vec<bool>> {
        let (cols, rows) = (self.grid.columns, self.grid.rows);
        let mut mask = vec![false; cols * rows];
        let mut stack = vec![from];
        mask[from.1 * cols + from.0] = true;
        let mut count = 0;
        while let Some((c, r)) = stack.pop() {
            count += 1;
            if count > ESCAPE_CELLS_MAX {
                return None;
            }
            for dr in -1isize..=1 {
                for dc in -1isize..=1 {
                    let (nc, nr) = (c as isize + dc, r as isize + dr);
                    if nc < 0 || nr < 0 || nc as usize >= cols || nr as usize >= rows {
                        continue;
                    }
                    let (nc, nr) = (nc as usize, nr as usize);
                    let i = nr * cols + nc;
                    if self.solid[i] && !mask[i] {
                        mask[i] = true;
                        stack.push((nc, nr));
                    }
                }
            }
        }
        Some(mask)
    }

    /// Whether `point` lies on a walkable grid cell, solid or not (the cells a walker that is inside a
    /// shape may step through on its way out).
    pub fn on_walkable_cell(&self, point: Vec3) -> bool {
        self.grid
            .cell_at(point)
            .is_some_and(|(c, r)| self.grid.is_walkable_cell(c, r))
    }

    /// Whether a walker may stand on cell (`c`, `r`): walkable on the grid and not solid.
    fn walker_ok(&self, c: usize, r: usize) -> bool {
        self.grid.is_walkable_cell(c, r) && !self.solid[r * self.grid.columns + c]
    }

    /// Whether the planner may route through cell (`c`, `r`): the cells a walker may enter, and
    /// the cells that only closed doors cover (the walker opens the door on the way).
    fn planner_ok(&self, c: usize, r: usize) -> bool {
        let i = r * self.grid.columns + c;
        self.grid.is_walkable_cell(c, r) && !self.walls[i] && self.cover[i] == self.door_cover[i]
    }

    /// Whether a walker can step from cell `a` to the neighbouring cell `b`, by the heights of the grid.
    fn step_ok(&self, a: (usize, usize), b: (usize, usize)) -> bool {
        let n = self.grid.columns * self.grid.rows;
        if self.grid.heights.len() != n {
            return true;
        }
        let ha = f32::from(self.grid.heights[a.1 * self.grid.columns + a.0]);
        let hb = f32::from(self.grid.heights[b.1 * self.grid.columns + b.0]);
        let dh = (hb - ha) * NAVI_HEIGHT_UNIT;
        // The exe's edge test (0xa455c0, 0xa49320): the absolute height difference is below half a metre, up or down.
        dh.abs() < EDGE_STEP
    }

    /// A route from `start` to `goal`, around solid cells and the cells of `avoid` (cells that
    /// blocked a walk). Points in between are corners after string pulling. `None` if `start` is not
    /// near a walkable cell. When the goal cannot be reached, the route ends at the closest cell
    /// that can, with `reached` false.
    pub fn find_route(&self, start: Vec3, goal: Vec3, avoid: &[(usize, usize)]) -> Option<Route> {
        self.find_route_around(start, goal, avoid, &[])
    }

    /// [`NavMesh::find_route`] with the creatures of `crowd` standing on the grid. Each stamps the cells of its
    /// footprint ([`NavMesh::stamped_cells`]); a route pays [`CROWD_COST`] for every stamped cell it enters, so it goes
    /// round a creature when a detour is cheaper than that and through it otherwise. A stamped cell is never a wall.
    pub fn find_route_around(
        &self,
        start: Vec3,
        goal: Vec3,
        avoid: &[(usize, usize)],
        crowd: &[CreatureFootprint],
    ) -> Option<Route> {
        // The cell the walker stands in is the start even if a wall passes through it (the walker
        // is already there); otherwise the nearest cell a route can begin from.
        let from = match self.grid.cell_at(start) {
            Some((c, r)) if self.grid.is_walkable_cell(c, r) && !avoid.contains(&(c, r)) => (c, r),
            _ => self.nearest_clear(start, avoid)?,
        };
        let mut to = self.goal_cell(goal);
        let mut goal_ok = self
            .grid
            .cell_at(goal)
            .is_some_and(|(c, r)| self.walker_ok(c, r) && !avoid.contains(&(c, r)));
        // A goal nobody can stand on (a NAVI 9 or 10 cell, a wall, a door's footprint) is moved to the nearest cell
        // the planner may enter first, as the exe's point search does (0x73e370 with the navmesh query 0x73de70),
        // and the route goes there. Without it the search floods the whole area for a goal it cannot enter and
        // settles for the cell nearest by line, which can be a room away (pass 299, the pantry door).
        let snapped = if goal_ok {
            None
        } else {
            self.nearest_by_distance(goal, avoid, |c, r| self.planner_ok(c, r))
        };
        if let Some(cell) = snapped {
            to = cell;
            goal_ok = true;
        }
        let escape = self.inside_solid(start).then(|| self.solid_component(from));
        let (stamped, bodies) = self.stamped_cells(crowd);
        let mut pass = Passage {
            goal: to,
            goal_ok,
            avoid,
            escape: escape.as_deref(),
            stamped: &stamped,
        };
        let (mut cells, mut reached) = self.astar(from, &pass);
        // The snapped goal may sit in a pocket the walker cannot enter (the nearest standable cell to the Branka journal of
        // Ortan Thaig is one: `play use` from the spawn ended 30 m short while a walk to the cell beside it ran, pass 741).
        // Then the route ends at the reachable cell nearest the object instead.
        if !reached && snapped.is_some() {
            if let Some(cell) = self.nearest_reachable(from, goal, avoid) {
                if cell != to {
                    let retry = Passage {
                        goal: cell,
                        goal_ok: true,
                        ..pass
                    };
                    let (c2, r2) = self.astar(from, &retry);
                    if r2 {
                        (cells, reached) = (c2, r2);
                        pass = retry;
                    }
                }
            }
        }
        if !reached && !stamped.is_empty() {
            // The search gave out (the cost of the crowd can make it wander over the whole area before it
            // goes through): plan again without the crowd, which is only a preference.
            let none = std::collections::HashSet::new();
            let bare = Passage {
                stamped: &none,
                ..pass
            };
            let (bare_cells, bare_reached) = self.astar(from, &bare);
            if bare_reached {
                (cells, reached) = (bare_cells, bare_reached);
            }
        }

        let mut points = Vec::with_capacity(cells.len() + 2);
        points.push(start);
        points.extend(cells.iter().map(|&(c, r)| self.grid.cell_center(c, r)));
        if reached && snapped.is_none() {
            points.push(goal);
        }
        // The route ends beside a goal nobody can stand on: it did not reach the goal itself.
        if snapped.is_some() {
            reached = false;
        }
        // A direct approach can pass through the outer cost ring of a nearby actor.
        // Keep the detour when the straight segment actually crosses an occupied body.
        // The two original Redcliffe patrol traces take a straight first leg past a child.
        let bodies_only = Passage {
            stamped: &bodies,
            ..pass
        };
        let pulled = if reached
            && !stamped.is_empty()
            && !self.line_clear(start, goal, &pass)
            && self.line_clear(start, goal, &bodies_only)
        {
            vec![start, goal]
        } else {
            self.string_pull(&points, &pass)
        };
        let points = pulled
            .iter()
            .enumerate()
            .map(|(i, &p)| {
                if i == 0 {
                    start
                } else {
                    [p[0], p[1], self.floor_z(p, start[2])]
                }
            })
            .collect();
        Some(Route { points, reached })
    }

    /// A path from `start` to `goal` over walkable cells, as world points. `None` if the goal is
    /// unreachable or either end is not near a walkable cell. See [`NavMesh::find_route`].
    pub fn find_path(&self, start: Vec3, goal: Vec3) -> Option<Vec<Vec3>> {
        self.find_route(start, goal, &[])
            .filter(|route| route.reached)
            .map(|route| route.points)
    }

    /// 8-connected A* over the planner's cells. Diagonal moves cost 14 and straight moves 10, and
    /// may not cut the corner of a blocked cell. Returns the cells of the route and whether it
    /// reached the goal; without a route to the goal, the cells end at the closest one reached.
    fn astar(&self, from: (usize, usize), pass: &Passage) -> (Vec<(usize, usize)>, bool) {
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;

        const STRAIGHT: u32 = 10;
        const DIAGONAL: u32 = 14;
        // Extra cost of a cell next to a wall, so routes keep off walls where the way is open.
        const NEAR_WALL: u32 = 4;
        // Extra cost of a door cell (unverified): about six metres of detour.
        const DOOR_COST: u32 = 60;
        const NEIGHBORS: [(isize, isize); 8] = [
            (1, 0),
            (-1, 0),
            (0, 1),
            (0, -1),
            (1, 1),
            (1, -1),
            (-1, 1),
            (-1, -1),
        ];

        let grid = &self.grid;
        let cols = grid.columns;
        let to = pass.goal;
        let index = |c: usize, r: usize| r * cols + c;
        let heuristic = |c: usize, r: usize| {
            let dx = c.abs_diff(to.0) as u32;
            let dy = r.abs_diff(to.1) as u32;
            STRAIGHT * dx.max(dy) + (DIAGONAL - STRAIGHT) * dx.min(dy)
        };

        let start = index(from.0, from.1);
        let goal = index(to.0, to.1);
        let mut visited = RouteSearch::new(grid.columns * grid.rows);
        let mut open = BinaryHeap::new();
        visited.record(start, 0, start);
        open.push(Reverse((heuristic(from.0, from.1), start)));
        // The expanded cell nearest the goal (by heuristic, then by cost), for when there is no route.
        let mut best = (heuristic(from.0, from.1), 0, start);
        let mut expanded = 0;

        let route_to = |mut node: usize, visited: &RouteSearch| {
            let mut path = vec![(node % cols, node / cols)];
            while node != start {
                node = visited.parent(node);
                path.push((node % cols, node / cols));
            }
            path.reverse();
            path
        };

        while let Some(Reverse((f, current))) = open.pop() {
            if current == goal {
                return (route_to(current, &visited), true);
            }
            let (c, r) = (current % cols, current / cols);
            let g = visited.cost(current);
            if f != g + heuristic(c, r) {
                continue;
            }
            expanded += 1;
            if (heuristic(c, r), g) < (best.0, best.1) {
                best = (heuristic(c, r), g, current);
            }
            if expanded >= MAX_EXPANSIONS {
                break;
            }

            for (dc, dr) in NEIGHBORS {
                let (nc, nr) = (c as isize + dc, r as isize + dr);
                if nc < 0 || nr < 0 || nc as usize >= cols || nr as usize >= grid.rows {
                    continue;
                }
                let (nc, nr) = (nc as usize, nr as usize);
                if !pass.allows(self, (nc, nr)) || !self.step_ok((c, r), (nc, nr)) {
                    continue;
                }
                let diagonal = dc != 0 && dr != 0;
                // A diagonal needs both side cells to pass the edge test from this cell (0xa461a0): free, and a
                // floor step the walker can take.
                if diagonal
                    && (!self.walker_ok(c, nr)
                        || !self.walker_ok(nc, r)
                        || !self.step_ok((c, r), (c, nr))
                        || !self.step_ok((c, r), (nc, r)))
                {
                    continue;
                }
                let mut step = if diagonal { DIAGONAL } else { STRAIGHT };
                if self.near_solid[index(nc, nr)] {
                    step += NEAR_WALL;
                }
                // A door on the way is used by the walker (and may be locked): a route goes round it
                // when the way round is not much longer.
                if self.door_cover[index(nc, nr)] > 0 {
                    step += DOOR_COST;
                }
                // A cell under a creature costs a detour of 2 sectors (exe 0xa456e0, see `CROWD_COST`).
                if pass.stamped.contains(&index(nc, nr)) {
                    step += CROWD_COST;
                }
                let next_g = g + step;
                let next = index(nc, nr);
                if next_g < visited.cost(next) {
                    visited.record(next, next_g, current);
                    open.push(Reverse((next_g + heuristic(nc, nr), next)));
                }
            }
        }
        (route_to(best.2, &visited), false)
    }

    /// Greedy string pulling: from each point, jump to the furthest later point that can be
    /// seen over the planner's cells.
    fn string_pull(&self, points: &[Vec3], pass: &Passage) -> Vec<Vec3> {
        let mut out = vec![points[0]];
        let mut a = 0;
        while a + 1 < points.len() {
            let mut b = a + 1;
            while b + 1 < points.len() && self.line_clear(points[a], points[b + 1], pass) {
                b += 1;
            }
            out.push(points[b]);
            a = b;
        }
        out
    }

    /// Whether the segment from `a` to `b` stays on cells the planner may use, with steps that
    /// a walker can take. Every cell the segment touches is checked (a grid traversal, not samples: a line that
    /// clips the corner of a solid cell by a hair is refused, as the walker would be blocked there). A line through
    /// the exact corner between four cells needs the two side cells too. The cell of `a` is not checked.
    fn line_clear(&self, a: Vec3, b: Vec3, pass: &Passage) -> bool {
        let g = &self.grid;
        let (u0, v0) = (
            (a[0] - g.origin[0]) / g.cell_size,
            (a[1] - g.origin[1]) / g.cell_size,
        );
        let (u1, v1) = (
            (b[0] - g.origin[0]) / g.cell_size,
            (b[1] - g.origin[1]) / g.cell_size,
        );
        let (du, dv) = (u1 - u0, v1 - v0);
        let (mut cu, mut cv) = (u0.floor() as isize, v0.floor() as isize);
        let (eu, ev) = (u1.floor() as isize, v1.floor() as isize);
        let (su, sv) = (
            if du > 0.0 { 1isize } else { -1 },
            if dv > 0.0 { 1isize } else { -1 },
        );
        let t_delta = |d: f32| {
            if d.abs() < 1e-9 {
                f32::INFINITY
            } else {
                1.0 / d.abs()
            }
        };
        let (tdu, tdv) = (t_delta(du), t_delta(dv));
        let first = |c: isize, s: isize, p0: f32, d: f32| {
            if d.abs() < 1e-9 {
                f32::INFINITY
            } else {
                (if s > 0 { c as f32 + 1.0 } else { c as f32 } - p0) / d
            }
        };
        let (mut tu, mut tv) = (first(cu, su, u0, du), first(cv, sv, v0, dv));
        let cell_of = |c: isize, r: isize| -> Option<(usize, usize)> {
            (c >= 0 && r >= 0 && (c as usize) < g.columns && (r as usize) < g.rows)
                .then_some((c as usize, r as usize))
        };
        let Some(mut prev) = cell_of(cu, cv) else {
            return false;
        };
        let mut guard = 0;
        while (cu, cv) != (eu, ev) {
            guard += 1;
            if guard > 100_000 {
                return false;
            }
            let (nu, nv, side) = if (tu - tv).abs() < 1e-6 {
                // Through a corner: the two cells beside it count as touched.
                (cu + su, cv + sv, true)
            } else if tu < tv {
                (cu + su, cv, false)
            } else {
                (cu, cv + sv, false)
            };
            if side {
                for side_cell in [cell_of(cu + su, cv), cell_of(cu, cv + sv)] {
                    let Some(side_cell) = side_cell else {
                        return false;
                    };
                    if !pass.allows(self, side_cell) || !self.step_ok(prev, side_cell) {
                        return false;
                    }
                }
                tu += tdu;
                tv += tdv;
            } else if tu < tv {
                tu += tdu;
            } else {
                tv += tdv;
            }
            let Some(cell) = cell_of(nu, nv) else {
                return false;
            };
            // A shortcut may not cut across the cells under a creature: that is the detour the route paid for.
            if !pass.allows(self, cell)
                || !self.step_ok(prev, cell)
                || pass.stamped.contains(&(cell.1 * g.columns + cell.0))
            {
                return false;
            }
            prev = cell;
            (cu, cv) = (nu, nv);
        }
        true
    }

    /// Height of the floor under `point` for a probe from just above `reference_z`: the highest
    /// upward facing surface at or below that. `reference_z` itself if there is none.
    fn floor_z(&self, point: Vec3, reference_z: f32) -> f32 {
        self.collision
            .floor_height(point[0], point[1], reference_z + 1.0)
            .or_else(|| {
                self.collision
                    .floor_height(point[0], point[1], reference_z + SNAP_FAR_PROBE)
            })
            .unwrap_or(reference_z)
    }

    /// The center of the walkable cell nearest to `point` (within `SNAP_RADIUS` cells), at the grid's base height.
    pub fn nearest_walkable_point(&self, point: Vec3) -> Option<Vec3> {
        let (column, row) = self.nearest_cell(point, &[], |c, r| self.walker_ok(c, r))?;
        Some(self.grid.cell_center(column, row))
    }

    /// The cell a goal point lies in, clamped to the grid.
    fn goal_cell(&self, point: Vec3) -> (usize, usize) {
        let g = &self.grid;
        let u = ((point[0] - g.origin[0]) / g.cell_size).floor();
        let v = ((point[1] - g.origin[1]) / g.cell_size).floor();
        (
            u.clamp(0.0, (g.columns - 1) as f32) as usize,
            v.clamp(0.0, (g.rows - 1) as f32) as usize,
        )
    }

    /// The nearest cell a route can start from: a planner cell, else a walker's cell.
    fn nearest_clear(&self, point: Vec3, avoid: &[(usize, usize)]) -> Option<(usize, usize)> {
        self.nearest_cell(point, avoid, |c, r| self.planner_ok(c, r))
            .or_else(|| self.nearest_cell(point, avoid, |c, r| self.walker_ok(c, r)))
    }

    /// Where a route to `goal` really ends when nobody can stand on it (see [`NavMesh::find_route`]): the centre of the
    /// nearest cell the planner may enter. None when the goal can be stood on, or no such cell is near.
    pub fn snapped_goal(&self, goal: Vec3) -> Option<Vec3> {
        if self
            .grid
            .cell_at(goal)
            .is_some_and(|(c, r)| self.walker_ok(c, r))
        {
            return None;
        }
        let (c, r) = self.nearest_by_distance(goal, &[], |c, r| self.planner_ok(c, r))?;
        let centre = self.grid.cell_center(c, r);
        Some([centre[0], centre[1], goal[2]])
    }

    /// The cell the walker can reach from `from` (the planner's cells, by steps it can take) whose centre is nearest to
    /// `point` (planar), within twice `SNAP_RADIUS` cells of it.
    fn nearest_reachable(
        &self,
        from: (usize, usize),
        point: Vec3,
        avoid: &[(usize, usize)],
    ) -> Option<(usize, usize)> {
        let seen = self.flood(
            from,
            |c, r| self.planner_ok(c, r) && !avoid.contains(&(c, r)),
            true,
        );
        let g = &self.grid;
        let reach = (2 * SNAP_RADIUS) as f32 * g.cell_size;
        let mut best: Option<(f32, (usize, usize))> = None;
        for (i, _) in seen.iter().enumerate().filter(|(_, &s)| s) {
            let cell = (i % g.columns, i / g.columns);
            let centre = g.cell_center(cell.0, cell.1);
            let d = ((centre[0] - point[0]).powi(2) + (centre[1] - point[1]).powi(2)).sqrt();
            if d <= reach && best.is_none_or(|(b, _)| d < b) {
                best = Some((d, cell));
            }
        }
        best.map(|(_, cell)| cell)
    }

    /// The cell passing `ok` whose centre is nearest to `point` (planar), within `SNAP_RADIUS` cells.
    fn nearest_by_distance(
        &self,
        point: Vec3,
        avoid: &[(usize, usize)],
        ok: impl Fn(usize, usize) -> bool,
    ) -> Option<(usize, usize)> {
        let g = &self.grid;
        let u = ((point[0] - g.origin[0]) / g.cell_size).floor() as isize;
        let v = ((point[1] - g.origin[1]) / g.cell_size).floor() as isize;
        let mut best: Option<(f32, (usize, usize))> = None;
        for dr in -SNAP_RADIUS..=SNAP_RADIUS {
            for dc in -SNAP_RADIUS..=SNAP_RADIUS {
                let (c, r) = (u + dc, v + dr);
                if c < 0 || r < 0 || c as usize >= g.columns || r as usize >= g.rows {
                    continue;
                }
                let cell = (c as usize, r as usize);
                if avoid.contains(&cell) || !ok(cell.0, cell.1) {
                    continue;
                }
                let centre = g.cell_center(cell.0, cell.1);
                let d = (centre[0] - point[0]).powi(2) + (centre[1] - point[1]).powi(2);
                if best.is_none_or(|(b, _)| d < b) {
                    best = Some((d, cell));
                }
            }
        }
        best.map(|(_, cell)| cell)
    }

    /// The nearest cell to a point that passes `ok`, searching up to `SNAP_RADIUS` cells away.
    fn nearest_cell(
        &self,
        point: Vec3,
        avoid: &[(usize, usize)],
        ok: impl Fn(usize, usize) -> bool,
    ) -> Option<(usize, usize)> {
        let g = &self.grid;
        let u = ((point[0] - g.origin[0]) / g.cell_size).floor() as isize;
        let v = ((point[1] - g.origin[1]) / g.cell_size).floor() as isize;
        for ring in 0..=SNAP_RADIUS {
            for dr in -ring..=ring {
                for dc in -ring..=ring {
                    if dc.abs().max(dr.abs()) != ring {
                        continue;
                    }
                    let (c, r) = (u + dc, v + dr);
                    if c < 0 || r < 0 {
                        continue;
                    }
                    let cell = (c as usize, r as usize);
                    if !avoid.contains(&cell) && ok(cell.0, cell.1) {
                        return Some(cell);
                    }
                }
            }
        }
        None
    }
}

/// Extra route cost of a cell under a creature: the exe's step cost adds `2 * 16` cells (twice the abstraction sector
/// size, `0xa49cb0`) for a cell whose NAVI value a creature stamped (`0xa456e0`), so ten per cell step.
pub const CROWD_COST: u32 = 2 * 16 * 10;

/// A creature standing on the grid, as the exe stamps it into the NAVI cells (`0xa469c0`, called from `0xa62a00`
/// when a creature is put down, and undone before it moves). The core is the disc of `radius` (the exe's physics
/// capsule is `max(0.1, 0.6 * PerSpace)`, `0x6a2a40`); the margin is the ring beyond it that makes cells cost
/// more too: 1 m for a creature at rest, 0.5 m for one in combat. A ghost (`SetCreatureIsGhost`) stamps nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CreatureFootprint {
    pub center: Vec3,
    pub radius: f32,
    pub margin: f32,
}

impl CreatureFootprint {
    /// The footprint of a creature of appearance column `per_space` at `center`; `in_combat` narrows the margin.
    pub fn of_creature(center: Vec3, per_space: f32, in_combat: bool) -> CreatureFootprint {
        CreatureFootprint {
            center,
            radius: (per_space * 0.6).max(0.1),
            margin: if in_combat { 0.5 } else { 1.0 },
        }
    }
}

impl NavMesh {
    /// The indices of the walkable cells under `crowd`, by the exe's rule (`0xa469c0`): every cell whose centre lies
    /// within `radius + margin` of a creature. (The core, the cells inside the disc or within half a cell of it,
    /// lies inside that reach, and the exe makes the core and the margin ring cost alike when a route is planned.)
    fn stamped_cells(
        &self,
        crowd: &[CreatureFootprint],
    ) -> (
        std::collections::HashSet<usize>,
        std::collections::HashSet<usize>,
    ) {
        let mut cells = std::collections::HashSet::new();
        let mut bodies = std::collections::HashSet::new();
        let g = &self.grid;
        for f in crowd {
            let reach = f.radius + f.margin;
            // 0xa46b65 compares squared distance minus squared capsule radius
            // with half the squared cell size. The occupied centre cell is unconditional.
            let core_squared = f.radius * f.radius + 0.5 * g.cell_size * g.cell_size;
            let centre_cell = g.cell_at(f.center);
            let lo = |v: f32, o: f32, n: usize| {
                (((v - reach - o) / g.cell_size).floor().max(0.0) as usize).min(n)
            };
            let hi = |v: f32, o: f32, n: usize| {
                (((v + reach - o) / g.cell_size).ceil().max(0.0) as usize).min(n)
            };
            let (c0, c1) = (
                lo(f.center[0], g.origin[0], g.columns),
                hi(f.center[0], g.origin[0], g.columns),
            );
            let (r0, r1) = (
                lo(f.center[1], g.origin[1], g.rows),
                hi(f.center[1], g.origin[1], g.rows),
            );
            for r in r0..r1 {
                for c in c0..c1 {
                    let p = g.cell_center(c, r);
                    let d2 = (p[0] - f.center[0]).powi(2) + (p[1] - f.center[1]).powi(2);
                    if d2 <= reach * reach && g.is_walkable_cell(c, r) {
                        let cell = r * g.columns + c;
                        cells.insert(cell);
                        if d2 <= core_squared || Some((c, r)) == centre_cell {
                            bodies.insert(cell);
                        }
                    }
                }
            }
        }
        (cells, bodies)
    }
}

// An actor usually walks across a small part of the area. Allocate costs and parents
// together for visited spans so short paths need not initialize two area-sized grids.
const SEARCH_PAGE: usize = 128;

struct RoutePage {
    costs: [u32; SEARCH_PAGE],
    parents: [usize; SEARCH_PAGE],
}

struct RouteSearch {
    pages: Vec<Option<Box<RoutePage>>>,
}

impl RouteSearch {
    fn new(cells: usize) -> Self {
        let pages = std::iter::repeat_with(|| None)
            .take(cells.div_ceil(SEARCH_PAGE))
            .collect();
        Self { pages }
    }

    fn cost(&self, cell: usize) -> u32 {
        self.pages[cell / SEARCH_PAGE]
            .as_ref()
            .map_or(u32::MAX, |page| page.costs[cell % SEARCH_PAGE])
    }

    fn parent(&self, cell: usize) -> usize {
        self.pages[cell / SEARCH_PAGE]
            .as_ref()
            .expect("visited route cell")
            .parents[cell % SEARCH_PAGE]
    }

    fn record(&mut self, cell: usize, cost: u32, parent: usize) {
        let page = self.pages[cell / SEARCH_PAGE].get_or_insert_with(|| {
            Box::new(RoutePage {
                costs: [u32::MAX; SEARCH_PAGE],
                parents: [0; SEARCH_PAGE],
            })
        });
        page.costs[cell % SEARCH_PAGE] = cost;
        page.parents[cell % SEARCH_PAGE] = parent;
    }
}

/// The goal of a route and what it may pass through. The goal itself is entered only when `goal_ok`.
struct Passage<'a> {
    goal: (usize, usize),
    goal_ok: bool,
    avoid: &'a [(usize, usize)],
    /// The walker starts inside a solid: the solid cells connected to it (see
    /// `NavMesh::solid_component`), which the planner may leave through. Other solid cells stay walls.
    escape: Option<&'a [bool]>,
    /// Indices of the cells under creatures (see [`NavMesh::stamped_cells`]); they cost more, they do not block.
    stamped: &'a std::collections::HashSet<usize>,
}

impl Passage<'_> {
    /// Whether the planner may enter cell `cell`.
    fn allows(&self, nav: &NavMesh, cell: (usize, usize)) -> bool {
        if cell == self.goal {
            return self.goal_ok;
        }
        if self.avoid.contains(&cell) {
            return false;
        }
        match self.escape {
            Some(mask) => {
                let i = cell.1 * nav.grid.columns + cell.0;
                nav.grid.is_walkable_cell(cell.0, cell.1) && (!nav.solid[i] || mask[i])
            }
            None => nav.planner_ok(cell.0, cell.1),
        }
    }
}

fn solid_cells(grid: &NavGrid, collision: &Collision, policy: WallPolicy) -> Vec<bool> {
    let mut solid = vec![false; grid.columns * grid.rows];
    let open = |i: usize| grid.cells[i] == CELL_OPEN;
    if policy.triangles {
        for i in shape_cells_of(grid, &[], &collision.triangles, Footprint::Off) {
            solid[i] = !(policy.navi_confirms_triangles && open(i));
        }
    }
    for i in shape_cells_of(grid, &collision.primitives, &[], policy.primitives) {
        solid[i] |= !(policy.navi_confirms_primitives && open(i));
    }
    solid
}

/// The cells a set of shapes covers, at the height a walker stands in: each non-floor triangle and each
/// primitive, as [`shape_cells`] marks them. Sorted, without repeats.
fn shape_cells_of(
    grid: &NavGrid,
    primitives: &[Primitive],
    triangles: &[[Vec3; 3]],
    footprint: Footprint,
) -> Vec<usize> {
    shape_cells_within(grid, primitives, triangles, footprint, WALL_RADIUS)
}

/// [`shape_cells_of`] with the distance a cell centre may be from a shape, in metres: 0 for the
/// cells whose centre is inside the shape.
fn shape_cells_within(
    grid: &NavGrid,
    primitives: &[Primitive],
    triangles: &[[Vec3; 3]],
    footprint: Footprint,
    radius: f32,
) -> Vec<usize> {
    let mut cells = Vec::new();
    for tri in triangles {
        let (a, b, c) = (tri[0], tri[1], tri[2]);
        let normal = v_cross(v_sub(b, a), v_sub(c, a));
        let len = v_len(normal);
        if len < 1e-9 || (normal[2] / len).abs() >= FLOOR_NORMAL_Z {
            continue;
        }
        let bounds = [
            a[0].min(b[0]).min(c[0]),
            a[1].min(b[1]).min(c[1]),
            a[0].max(b[0]).max(c[0]),
            a[1].max(b[1]).max(c[1]),
        ];
        let zlo = a[2].min(b[2]).min(c[2]);
        let zhi = a[2].max(b[2]).max(c[2]);
        shape_cells(
            grid,
            bounds,
            zlo,
            zhi,
            &|p, _| tri_dist_xy(p, tri),
            radius,
            &mut |i| cells.push(i),
        );
    }
    for prim in primitives {
        if footprint == Footprint::Off {
            break;
        }
        let (zlo, zhi) = prim.z_range();
        shape_cells(
            grid,
            prim.xy_bounds(),
            zlo,
            zhi,
            &|p, ground| prim.footprint_distance(p, ground, footprint),
            radius,
            &mut |i| cells.push(i),
        );
    }
    cells.sort_unstable();
    cells.dedup();
    cells
}

/// The cells a placeable box passes through, as [`solid_cells`] marks them for a wall.
fn box_cells(grid: &NavGrid, min: Vec3, max: Vec3) -> Vec<usize> {
    let prim = Primitive::Box {
        center: v_scale(v_add(min, max), 0.5),
        rotation: IDENTITY_QUAT,
        half_extents: v_scale(v_sub(max, min), 0.5),
    };
    let (zlo, zhi) = prim.z_range();
    let mut cells = Vec::new();
    shape_cells(
        grid,
        prim.xy_bounds(),
        zlo,
        zhi,
        &|p, ground| prim.footprint_distance(p, ground, Footprint::Band),
        WALL_RADIUS,
        &mut |i| cells.push(i),
    );
    cells
}

/// The cells a shape with xy bounds `bounds` (`[min x, min y, max x, max y]`) and height range
/// `zlo..=zhi` makes solid, as `hit` gets their indices. A shape is solid in a cell when it
/// starts within a step of the cell's ground and rises at least `WALL_HEIGHT` above it: a kerb or
/// a dock is not solid. The ground is the NAVI height where the grid has one, else `zlo`.
fn shape_cells(
    grid: &NavGrid,
    bounds: [f32; 4],
    zlo: f32,
    zhi: f32,
    dist: &dyn Fn(Vec3, f32) -> f32,
    radius: f32,
    hit: &mut dyn FnMut(usize),
) {
    let n = grid.columns * grid.rows;
    let heights = (grid.heights.len() == n).then_some(grid.heights.as_slice());
    let (c0, r0, c1, r1) = cell_range(grid, bounds);
    for r in r0..=r1 {
        for c in c0..=c1 {
            let i = r * grid.columns + c;
            let ground = heights.map_or(zlo, |h| f32::from(h[i]) * NAVI_HEIGHT_UNIT);
            // A shape that starts above a step floats over the cell; one that stays under
            // WALL_HEIGHT is a kerb or a dock, which a walker stands on.
            if zlo > ground + STEP_UP || zhi < ground + WALL_HEIGHT {
                continue;
            }
            if dist(grid.cell_center(c, r), ground) <= radius {
                hit(i);
            }
        }
    }
}

/// The cells of a grid whose centres may be within `WALL_RADIUS` of an xy box, clamped to the grid.
fn cell_range(grid: &NavGrid, bounds: [f32; 4]) -> (usize, usize, usize, usize) {
    let cs = grid.cell_size;
    let to_col = |x: f32| ((x - grid.origin[0]) / cs - 0.5).floor();
    let to_row = |y: f32| ((y - grid.origin[1]) / cs - 0.5).floor();
    let clamp = |v: f32, max: usize| v.clamp(0.0, (max - 1) as f32) as usize;
    let pad = WALL_RADIUS / cs + 1.0;
    let c0 = clamp(to_col(bounds[0]) - pad, grid.columns);
    let r0 = clamp(to_row(bounds[1]) - pad, grid.rows);
    let c1 = clamp(to_col(bounds[2]) + pad, grid.columns);
    let r1 = clamp(to_row(bounds[3]) + pad, grid.rows);
    (c0, r0, c1, r1)
}

/// The solid cells and the cells next to them, as a mask.
fn dilate(solid: &[bool], columns: usize, rows: usize) -> Vec<bool> {
    let mut out = vec![false; solid.len()];
    for r in 0..rows {
        for c in 0..columns {
            if !solid[r * columns + c] {
                continue;
            }
            for dr in -1isize..=1 {
                for dc in -1isize..=1 {
                    let (nc, nr) = (c as isize + dc, r as isize + dr);
                    if nc >= 0 && nr >= 0 && (nc as usize) < columns && (nr as usize) < rows {
                        out[nr as usize * columns + nc as usize] = true;
                    }
                }
            }
        }
    }
    out
}

/// Distance in the xy plane from `p` to the segment `a`-`b`.
fn seg_dist_xy(p: Vec3, a: Vec3, b: Vec3) -> f32 {
    let (abx, aby) = (b[0] - a[0], b[1] - a[1]);
    let len2 = abx * abx + aby * aby;
    let t = if len2 > 1e-12 {
        (((p[0] - a[0]) * abx + (p[1] - a[1]) * aby) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (cx, cy) = (a[0] + abx * t, a[1] + aby * t);
    ((p[0] - cx) * (p[0] - cx) + (p[1] - cy) * (p[1] - cy)).sqrt()
}

/// Distance in 3D from `p` to the segment `a`-`b`.
fn seg_dist3(p: Vec3, a: Vec3, b: Vec3) -> f32 {
    let ab = v_sub(b, a);
    let len2 = v_dot(ab, ab);
    let t = if len2 > 1e-12 {
        (v_dot(v_sub(p, a), ab) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    v_len(v_sub(p, v_add(a, v_scale(ab, t))))
}

/// Distance in the xy plane from `p` to a triangle (0 inside it).
fn tri_dist_xy(p: Vec3, tri: &[Vec3; 3]) -> f32 {
    let edge = |a: Vec3, b: Vec3| (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
    let signs = [
        edge(tri[0], tri[1]),
        edge(tri[1], tri[2]),
        edge(tri[2], tri[0]),
    ];
    // Inside when all three edge signs agree. A wall seen from above is a line, whose edges
    // all give zero off the line: that is not inside.
    let same_side = signs.iter().all(|&s| s >= 0.0) || signs.iter().all(|&s| s <= 0.0);
    let inside = same_side && signs.iter().any(|&s| s != 0.0);
    if inside {
        return 0.0;
    }
    (0..3)
        .map(|i| seg_dist_xy(p, tri[i], tri[(i + 1) % 3]))
        .fold(f32::MAX, f32::min)
}

fn ftype(ext: &str) -> u16 {
    filetype::from_extension(ext).expect("known file type")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        v_len(v_sub(a, b)) < 1e-4
    }

    #[test]
    fn quaternion_rotation() {
        // 90 degrees about Z maps X to Y.
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let q = [0.0, 0.0, s, s];
        assert!(close(quat_rotate(q, [1.0, 0.0, 0.0]), [0.0, 1.0, 0.0]));
        // Composition: rotate 90 about Z, then 90 about X, applied to X gives Z.
        let qx = [s, 0.0, 0.0, s];
        let composed = quat_mul(qx, q);
        assert!(close(
            quat_rotate(composed, [1.0, 0.0, 0.0]),
            [0.0, 0.0, 1.0]
        ));
    }

    #[test]
    fn transform_compose_matches_apply() {
        let parent = Transform {
            position: [1.0, 2.0, 3.0],
            rotation: [
                0.0,
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
                std::f32::consts::FRAC_1_SQRT_2,
            ],
        };
        let child = Transform {
            position: [0.5, 0.0, 0.0],
            rotation: [
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
            ],
        };
        let p = [0.3, -0.7, 1.1];
        assert!(close(
            parent.compose(&child).apply(p),
            parent.apply(child.apply(p))
        ));
    }

    #[test]
    fn ray_hits_box_sphere_capsule_and_triangle() {
        let down = [0.0, 0.0, -1.0];
        let up = [0.0, 0.0, 1.0];

        let hit = ray_box(
            [0.0, 0.0, 5.0],
            down,
            [0.0; 3],
            IDENTITY_QUAT,
            [1.0, 1.0, 1.0],
        );
        let (t, n) = hit.expect("box hit");
        assert!((t - 4.0).abs() < 1e-5);
        assert!(close(n, [0.0, 0.0, 1.0]));
        assert!(ray_box([3.0, 0.0, 5.0], down, [0.0; 3], IDENTITY_QUAT, [1.0; 3]).is_none());
        assert!(ray_box([0.0, 0.0, 5.0], up, [0.0; 3], IDENTITY_QUAT, [1.0; 3]).is_none());

        let (t, n) = ray_sphere([0.0, 0.0, 5.0], down, [0.0; 3], 2.0).expect("sphere hit");
        assert!((t - 3.0).abs() < 1e-5);
        assert!(close(n, [0.0, 0.0, 1.0]));

        // Capsule along X, from x = -1 to x = 1, radius 0.5, seen from above.
        let a = [-1.0, 0.0, 0.0];
        let b = [1.0, 0.0, 0.0];
        let (t, n) = ray_capsule([0.0, 0.0, 5.0], down, a, b, 0.5).expect("capsule side hit");
        assert!((t - 4.5).abs() < 1e-5);
        assert!(close(n, [0.0, 0.0, 1.0]));
        // Beyond the end, at x = 1.3, the ray is 0.3 from the end sphere's center. It hits the
        // sphere at z = sqrt(0.25 - 0.09) = 0.4, and the cylinder side is out of range.
        let (t, _) = ray_capsule([1.3, 0.0, 5.0], down, a, b, 0.5).expect("cap hit");
        assert!((t - 4.6).abs() < 1e-4);
        assert!(ray_capsule([3.0, 0.0, 5.0], down, a, b, 0.5).is_none());

        let tri = [[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]];
        let (t, n) = ray_triangle([0.0, 0.0, 2.0], down, &tri).expect("triangle hit");
        assert!((t - 2.0).abs() < 1e-5);
        assert!(close(n, [0.0, 0.0, 1.0]), "normal faces the ray");
    }

    #[test]
    fn collision_ray_cast_picks_nearest() {
        let collision = Collision {
            primitives: vec![
                Primitive::Sphere {
                    center: [0.0, 0.0, 0.0],
                    radius: 1.0,
                },
                Primitive::Box {
                    center: [0.0, 0.0, 4.0],
                    rotation: IDENTITY_QUAT,
                    half_extents: [1.0; 3],
                },
            ],
            ..Collision::default()
        }
        .indexed();
        let hit = collision
            .ray_cast([0.0, 0.0, 10.0], [0.0, 0.0, -2.0])
            .expect("hit");
        assert!((hit.distance - 5.0).abs() < 1e-5, "box top at z = 5");
        assert!(collision.ray_cast([0.0, 0.0, 10.0], [0.0; 3]).is_none());
    }

    /// A unit square at height `z`, as two triangles.
    fn square(z: f32) -> Vec<[Vec3; 3]> {
        vec![
            [[0.0, 0.0, z], [1.0, 0.0, z], [1.0, 1.0, z]],
            [[0.0, 0.0, z], [1.0, 1.0, z], [0.0, 1.0, z]],
        ]
    }

    #[test]
    fn waypoint_placement_uses_walkable_authored_geometry() {
        let mut collision = Collision::from_triangles_with_groups(
            square(0.25)
                .into_iter()
                .map(|triangle| (triangle, group::STATICGEOMETRY))
                .chain(
                    square(0.75)
                        .into_iter()
                        .map(|triangle| (triangle, group::STATICGEOMETRY | group::NONWALKABLE)),
                )
                .collect(),
        );
        let mut grid = NavGrid::from_cells(2, 2, 1.0, [0.0; 3], vec![1; 4]);
        grid.heights = vec![8; 4];
        collision.set_terrain(&grid);
        assert_eq!(collision.floor_height(0.5, 0.5, 0.5), Some(0.5));
        // A probe above the nonwalkable shape must still choose the NAVI floor below it.
        assert_eq!(collision.floor_height(0.5, 0.5, 1.0), Some(0.5));
        assert_eq!(collision.snap_floor_height([0.5, 0.5, 0.0]), Some(0.25));
        assert_eq!(collision.snap_floor_height([0.5, 0.5, -5.0]), Some(0.25));
        assert_eq!(collision.snap_floor_height([1.1, 1.1, 0.0]), None);
    }

    /// The NAVI ground is a quantised copy of the floors: it lies a little above the real surface,
    /// and would win the height. The surface within `TERRAIN_SURFACE_GAP` below it gives the
    /// material (a carpet 0.1 m under the ground is a carpet), the height stays the ground's; a
    /// surface further below is not the floor (the ground is, with no material).
    #[test]
    fn a_surface_just_under_the_navi_ground_gives_the_floor_its_material() {
        let ground = |collision: &mut Collision| {
            let mut grid = NavGrid::from_cells(2, 2, 1.0, [0.0; 3], vec![1, 1, 1, 1]);
            grid.heights = vec![8, 8, 8, 8]; // 0.5 m
            collision.set_terrain(&grid);
        };
        let mut near = Collision::from_triangles_with_materials(
            square(0.4).into_iter().map(|t| (t, 15)).collect(),
        );
        ground(&mut near);
        assert_eq!(near.floor_height(0.5, 0.5, 3.0), Some(0.5));
        assert_eq!(near.floor_material(0.5, 0.5, 3.0), Some(15));
        let mut far = Collision::from_triangles_with_materials(
            square(0.1).into_iter().map(|t| (t, 15)).collect(),
        );
        ground(&mut far);
        assert_eq!(far.floor_height(0.5, 0.5, 3.0), Some(0.5));
        assert_eq!(far.floor_material(0.5, 0.5, 3.0), Some(0));
        // A surface above the ground wins outright, as before.
        let mut above = Collision::from_triangles_with_materials(
            square(0.7).into_iter().map(|t| (t, 5)).collect(),
        );
        ground(&mut above);
        assert!(above
            .floor_height(0.5, 0.5, 3.0)
            .is_some_and(|z| (z - 0.7).abs() < 1e-5));
        assert_eq!(above.floor_material(0.5, 0.5, 3.0), Some(5));
    }

    #[test]
    fn wind_shelter_is_local_and_ignores_a_narrow_overhang() {
        let roof = |width: f32| {
            let a = [-width, -width, 3.0];
            let b = [width, -width, 3.0];
            let c = [width, width, 3.0];
            let d = [-width, width, 3.0];
            Collision::from_triangles_with_groups(vec![
                ([a, b, c], group::STATICGEOMETRY),
                ([a, c, d], group::STATICGEOMETRY),
            ])
        };
        assert!(roof(2.0).shelters_from_wind([0.0, 0.0, 0.0]));
        assert!(!roof(2.0).shelters_from_wind([3.0, 0.0, 0.0]));
        assert!(!roof(2.0).shelters_from_wind([0.0, 0.0, 3.5]));
        assert!(!roof(0.1).shelters_from_wind([0.0, 0.0, 0.0]));
    }

    /// The floor's material is the material of the surface the height comes from: a stone floor at
    /// 2 m over a carpet at 0 m, and the ground (no material) under the probe, which is 0.
    #[test]
    fn floor_material_is_the_material_of_the_floor_under_the_probe() {
        let mut triangles: Vec<([Vec3; 3], u32)> =
            square(0.0).into_iter().map(|t| (t, 15)).collect();
        triangles.extend(square(2.0).into_iter().map(|t| (t, 5)));
        let collision = Collision::from_triangles_with_materials(triangles);
        assert_eq!(collision.floor_material(0.5, 0.5, 2.5), Some(5));
        assert_eq!(collision.floor_material(0.5, 0.5, 1.0), Some(15));
        assert_eq!(collision.floor_material(0.5, 0.5, -1.0), None);
        assert_eq!(collision.floor_material(5.0, 5.0, 1.0), None);
    }

    /// The materials a walker can stand on: the floors', not a wall's (pass 700, for the audio sweep).
    #[test]
    fn floor_materials_are_those_of_the_upward_surfaces() {
        let mut triangles: Vec<([Vec3; 3], u32)> =
            square(0.0).into_iter().map(|t| (t, 15)).collect();
        triangles.extend(square(2.0).into_iter().map(|t| (t, 5)));
        triangles.push(([[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]], 9));
        let collision = Collision::from_triangles_with_materials(triangles);
        assert_eq!(
            collision.floor_materials().into_iter().collect::<Vec<_>>(),
            vec![5, 15]
        );
    }

    #[test]
    fn floor_is_the_highest_surface_at_or_below_the_probe() {
        // Floors at 0 and 2, and a ceiling-like floor above both at 4 that the probe never meets.
        let mut triangles = square(0.0);
        triangles.extend(square(2.0));
        triangles.extend(square(4.0));
        let collision = Collision::from_triangles(triangles);
        assert_eq!(collision.floor_height(0.5, 0.5, 2.5), Some(2.0));
        assert_eq!(collision.floor_height(0.5, 0.5, 1.0), Some(0.0));
        assert_eq!(collision.floor_height(0.5, 0.5, -1.0), None);
        // Off the squares there is no floor.
        assert_eq!(collision.floor_height(5.0, 5.0, 10.0), None);
    }

    #[test]
    fn steep_surfaces_are_not_floor() {
        // A wall: a vertical triangle in the plane y = 0.5. A vertical probe grazes it, not a floor.
        let wall = [[0.0, 0.5, 0.0], [1.0, 0.5, 0.0], [1.0, 0.5, 3.0]];
        let collision = Collision::from_triangles(vec![wall]);
        assert_eq!(collision.floor_height(0.5, 0.5, 2.0), None);
    }

    #[test]
    fn ground_is_floor_where_no_triangle_is() {
        // Ground at 0.5 m over a 2 by 2 m field, and a floor of triangles at 2 m over its east half.
        let mut collision = Collision::from_triangles(
            square(2.0)
                .into_iter()
                .map(|t| t.map(|p| [p[0] + 1.0, p[1], p[2]]))
                .collect(),
        );
        let mut grid = NavGrid::from_cells(2, 2, 1.0, [0.0; 3], vec![1, 1, 1, 1]);
        grid.heights = vec![8, 8, 8, 8];
        collision.set_terrain(&grid);
        // 8 units of NAVI height is 0.5 m. The triangles over x in [1, 2] are higher.
        assert_eq!(collision.floor_height(0.5, 0.5, 3.0), Some(0.5));
        assert_eq!(collision.floor_height(1.5, 0.5, 3.0), Some(2.0));
        assert!(collision
            .floor_height(1.5, 0.5, 1.0)
            .is_some_and(|z| (z - 0.5).abs() < 1e-6));
        assert_eq!(collision.floor_height(5.0, 0.5, 3.0), None);
    }

    #[test]
    fn a_route_point_under_the_floor_is_put_on_it() {
        // The route's points take the floor under them. A point 12.5 m under the floor finds it from the far
        // probe (the engine's snap, pass 77); a point with no floor at all keeps the reference height.
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0, 0.0, 0.0], vec![1u8; 100]);
        let floor = Collision::from_triangles(vec![
            [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]],
            [[10.0, 0.0, 0.0], [10.0, 10.0, 0.0], [0.0, 10.0, 0.0]],
        ]);
        let nav = NavMesh::from_parts(grid, floor);
        assert_eq!(nav.floor_z([2.5, 2.5, -12.5], -12.5), 0.0);
        let bare = NavMesh::from_parts(
            NavGrid::from_cells(10, 10, 1.0, [0.0, 0.0, 0.0], vec![1u8; 100]),
            Collision::default(),
        );
        assert_eq!(bare.floor_z([2.5, 2.5, -12.5], -12.5), -12.5);
    }

    fn open_map(cols: usize, rows: usize, wall: &[(usize, usize)]) -> NavMesh {
        let mut cells = vec![CELL_OPEN; cols * rows];
        for &(c, r) in wall {
            cells[r * cols + c] = CELL_BLOCKED;
        }
        let grid = NavGrid::from_cells(cols, rows, 1.0, [0.0; 3], cells);
        NavMesh::from_parts(grid, Collision::default())
    }

    /// Seeded: a walker that stands inside a solid box (one it spawned in, or a cutscene left it in)
    /// has a route out of it, and a walker outside keeps out of the box.
    #[test]
    fn a_walker_inside_a_solid_walks_out_of_it() {
        let mut nav = open_map(12, 12, &[]);
        nav.set_placeable(
            ObjectId(7),
            [3.0, 3.0, 0.0],
            [9.0, 9.0, 4.0],
            true,
            false,
            false,
        );
        let inside = [6.0, 6.0, 0.0];
        assert!(nav.inside_solid(inside));
        assert!(!nav.inside_solid([0.5, 0.5, 0.0]));
        let out = nav
            .find_route(inside, [0.5, 0.5, 0.0], &[])
            .expect("a route out of the box");
        assert!(out.reached, "the walker leaves the box");
        let round = nav
            .find_route([0.5, 0.5, 0.0], [11.5, 11.5, 0.0], &[])
            .expect("a route round the box");
        assert!(round.reached);
        assert!(
            round
                .points
                .iter()
                .all(|p| !(p[0] > 4.0 && p[0] < 8.0 && p[1] > 4.0 && p[1] < 8.0)),
            "the route from outside keeps off the box: {:?}",
            round.points
        );
    }

    /// A grid of `cols` by `rows` cells of 1 m, every cell of NAVI value `value`.
    fn uniform_grid(cols: usize, rows: usize, value: u8) -> NavGrid {
        NavGrid::from_cells(cols, rows, 1.0, [0.0; 3], vec![value; cols * rows])
    }

    /// An upright panel as the PHYs hold them: local X vertical (5 m), local Y along the wall (4 m),
    /// local Z across it (0.4 m), at x = 5.
    fn upright_panel() -> Collision {
        let s = std::f32::consts::FRAC_1_SQRT_2;
        Collision {
            primitives: vec![Primitive::Box {
                center: [5.0, 6.0, 2.5],
                rotation: [0.0, s, 0.0, s],
                half_extents: [2.5, 2.0, 0.2],
            }],
            ..Collision::default()
        }
        .indexed()
    }

    /// Seeded: an upright box is the thin wall it is in plan, not a square of its local X and Y: cells
    /// along the panel are walls, cells 2 m across it are free.
    #[test]
    fn an_upright_box_is_a_thin_wall_in_plan() {
        let policy = WallPolicy {
            navi_confirms_primitives: false,
            ..WallPolicy::LEGACY
        };
        let nav = NavMesh::with_policy(
            uniform_grid(12, 12, CELL_NEAR_OBSTACLE),
            upright_panel(),
            policy,
        );
        assert!(nav.inside_solid([5.2, 6.0, 0.0]), "the panel is a wall");
        assert!(nav.inside_solid([5.2, 7.5, 0.0]), "along the panel");
        assert!(
            !nav.inside_solid([5.2, 9.5, 0.0]),
            "past the end of the panel"
        );
        assert!(!nav.inside_solid([3.5, 6.0, 0.0]), "2 m across the panel");
        assert!(!nav.inside_solid([7.5, 6.0, 0.0]), "2 m across the panel");
    }

    /// Pass 299 (exe 0xa455c0): the planner reads the NAVI grid and nothing else for static geometry. A PHY
    /// primitive over open floor (value 1) makes no wall, and a cell the NAVI marks 9 (next to an obstacle)
    /// or 10 is not entered, whatever the collision says.
    #[test]
    fn static_collision_makes_no_wall_and_navi_nine_is_not_entered() {
        let nav = NavMesh::from_parts(uniform_grid(12, 12, CELL_OPEN), upright_panel());
        assert!(!nav.inside_solid([5.2, 6.0, 0.0]), "no wall from a shape");
        assert!(nav.is_walkable([5.2, 6.0, 0.0]), "plain open floor");
        let nav = NavMesh::from_parts(uniform_grid(12, 12, CELL_NEAR_OBSTACLE), upright_panel());
        assert!(
            !nav.is_walkable([5.2, 6.0, 0.0]),
            "a NAVI 9 cell is an obstacle to the exe's planner"
        );
        assert!(!nav.inside_solid([5.2, 6.0, 0.0]), "the grid, not a shape");
    }

    /// Pass 299: a route crosses only cells below 8: a wall of NAVI 9 cells with a gap is gone round.
    #[test]
    fn a_route_goes_round_a_line_of_navi_nine() {
        let mut cells = vec![CELL_OPEN; 144];
        for r in 3..12 {
            cells[r * 12 + 4] = CELL_NEAR_OBSTACLE;
        }
        let nav = NavMesh::from_parts(
            NavGrid::from_cells(12, 12, 1.0, [0.0; 3], cells),
            Collision::default(),
        );
        let route = nav
            .find_route([0.5, 6.5, 0.0], [11.5, 6.5, 0.0], &[])
            .expect("route");
        assert!(route.reached, "the gap at y < 3 is open: {route:?}");
        assert!(
            route.points.iter().any(|p| p[1] < 3.0),
            "the route passes through the gap: {route:?}"
        );
    }

    /// Pass 299: a goal on a cell the planner may not enter (NAVI 9) is moved to the nearest cell it may, and the
    /// route goes there (the exe's point search, 0x73e370), the long way round a wall if need be; the route is
    /// not `reached` (nobody stands on the goal itself). Without the move the search never meets its goal and
    /// runs to its expansion limit before it settles for the nearest cell it saw.
    #[test]
    fn a_goal_on_a_navi_nine_cell_is_planned_to_the_cell_beside_it() {
        let (cols, rows) = (400usize, 400usize);
        let mut cells = vec![CELL_OPEN; cols * rows];
        for r in 0..250 {
            cells[r * cols + 200] = CELL_NEAR_OBSTACLE;
        }
        cells[200 * cols + 350] = CELL_NEAR_OBSTACLE;
        let nav = NavMesh::from_parts(
            NavGrid::from_cells(cols, rows, 1.0, [0.0; 3], cells),
            Collision::default(),
        );
        let route = nav
            .find_route([10.5, 200.5, 0.0], [350.5, 200.5, 0.0], &[])
            .expect("route");
        let end = route.points.last().copied().expect("an end");
        let range = ((end[0] - 350.5).powi(2) + (end[1] - 200.5).powi(2)).sqrt();
        assert!(range <= 1.5, "the route ends beside the goal, at {end:?}");
        assert!(
            !route.reached,
            "it did not reach a cell nobody can stand on"
        );
    }

    /// Pass 741: the cell nearest to a goal nobody can stand on may be a pocket the walker cannot enter (the cell beside the
    /// Branka journal); the route then ends at the reachable cell nearest the goal, within a few metres of it.
    #[test]
    fn a_snapped_goal_in_a_closed_pocket_falls_back_to_the_nearest_reachable_cell() {
        let (cols, rows) = (40usize, 40usize);
        let mut cells = vec![CELL_OPEN; cols * rows];
        cells[20 * cols + 20] = CELL_NEAR_OBSTACLE;
        for (c, r) in [
            (19, 19),
            (19, 20),
            (19, 21),
            (20, 19),
            (20, 21),
            (21, 19),
            (21, 21),
            (22, 19),
            (22, 20),
            (22, 21),
        ] {
            cells[r * cols + c] = CELL_BLOCKED;
        }
        let nav = NavMesh::from_parts(
            NavGrid::from_cells(cols, rows, 1.0, [0.0; 3], cells),
            Collision::default(),
        );
        let goal = [20.5, 20.5, 0.0];
        let cell = nav.nearest_reachable((5, 20), goal, &[]).expect("a cell");
        assert_ne!(cell, (21, 20), "not the pocket");
        assert!(
            cell.0.abs_diff(20) + cell.1.abs_diff(20) <= 3,
            "outside the ring: {cell:?}"
        );
        let route = nav.find_route([5.5, 20.5, 0.0], goal, &[]).expect("route");
        let end = route.points.last().copied().expect("an end");
        let range = ((end[0] - goal[0]).powi(2) + (end[1] - goal[1]).powi(2)).sqrt();
        assert!(range <= 3.5, "the route ends near the goal, at {end:?}");
    }

    /// Pass 299 (exe 0xa455c0, 0xa49320): a step between neighbouring cells needs a height difference below
    /// half a metre, up or down; a drop is limited like a rise.
    #[test]
    fn a_floor_step_of_half_a_metre_or_more_is_not_taken_up_or_down() {
        let mut grid = NavGrid::from_cells(3, 1, 1.0, [0.0; 3], vec![CELL_OPEN; 3]);
        grid.heights = vec![0, 7, 15];
        let nav = NavMesh::from_parts(grid, Collision::default());
        assert!(nav.step_ok((0, 0), (1, 0)), "7/16 m up is taken");
        assert!(nav.step_ok((1, 0), (0, 0)), "7/16 m down is taken");
        assert!(!nav.step_ok((1, 0), (2, 0)), "8/16 m up is not");
        assert!(!nav.step_ok((2, 0), (1, 0)), "8/16 m down is not");
    }

    /// Seeded: a walker inside a solid leaves it by the way out to open ground, not by a one-cell
    /// pocket between two shapes that leads nowhere.
    #[test]
    fn a_walker_does_not_leave_a_solid_into_a_pocket() {
        let mut nav = open_map(20, 20, &[]);
        // Two boxes with a one-cell gap at x 9 to 10, closed at both ends by two more.
        for (k, (min, max)) in [
            ([4.0, 4.0], [9.0, 15.0]),
            ([10.0, 4.0], [15.0, 15.0]),
            ([9.0, 4.0], [10.0, 9.0]),
            ([9.0, 10.0], [10.0, 15.0]),
        ]
        .into_iter()
        .enumerate()
        {
            nav.set_placeable(
                ObjectId(k as u32 + 1),
                [min[0], min[1], 0.0],
                [max[0], max[1], 4.0],
                true,
                false,
                false,
            );
        }
        let start = [8.5, 9.5, 0.0];
        assert!(nav.inside_solid(start));
        assert!(!nav.inside_solid([9.5, 9.5, 0.0]), "the pocket is free");
        let route = nav
            .find_route(start, [1.5, 9.5, 0.0], &[])
            .expect("a route out of the box");
        assert!(
            route.reached,
            "the walker leaves by the open side: {:?}",
            route.points
        );
    }

    /// Seeded: a walker at the edge of a big solid (a boulder group's box, 30 m across: more cells than
    /// a wall run's escape allows) leaves it at once, by the way out it is next to.
    #[test]
    fn a_walker_at_the_edge_of_a_big_solid_leaves_it() {
        let mut nav = open_map(40, 40, &[]);
        nav.set_placeable(
            ObjectId(7),
            [3.0, 3.0, 0.0],
            [33.0, 33.0, 4.0],
            true,
            false,
            false,
        );
        let start = [32.5, 32.5, 0.0];
        assert!(nav.inside_solid(start));
        let route = nav
            .find_route(start, [38.5, 38.5, 0.0], &[])
            .expect("a route out of the big solid");
        assert!(
            route.reached,
            "the walker leaves the box: {:?}",
            route.points
        );
    }

    /// Seeded: a placeable's own shape is its footprint, not its box: a shape in the middle of a
    /// box leaves the corners of the box free for walkers, and a ray that misses the shape passes.
    #[test]
    fn a_placeable_shape_is_its_footprint_not_its_box() {
        let mut nav = open_map(40, 40, &[]);
        let shape = PlaceableShape {
            primitives: vec![Primitive::Box {
                center: [18.0, 18.0, 2.0],
                rotation: IDENTITY_QUAT,
                half_extents: [2.0, 2.0, 2.0],
            }],
            triangles: Vec::new(),
        };
        nav.set_placeable_shape(
            ObjectId(9),
            [3.0, 3.0, 0.0],
            [33.0, 33.0, 4.0],
            true,
            false,
            false,
            Some(shape),
        );
        assert!(nav.inside_solid([18.0, 18.0, 0.0]), "the shape is solid");
        assert!(
            !nav.inside_solid([5.0, 5.0, 0.0]),
            "the box's corner is free"
        );
        let route = nav
            .find_route([5.0, 5.0, 0.0], [30.0, 30.0, 0.0], &[])
            .expect("a route past the box");
        assert!(route.reached, "the walker goes round the shape");
        let collision = nav.collision();
        assert!(
            collision
                .ray_cast([6.0, 0.0, 1.0], [0.0, 1.0, 0.0])
                .is_none(),
            "a ray beside the shape misses it"
        );
        assert!(
            collision
                .ray_cast([18.0, 0.0, 1.0], [0.0, 1.0, 0.0])
                .is_some(),
            "a ray into the shape hits it"
        );
    }

    /// Seeded: a walker that leaves a solid does not leave through another solid beside it (a
    /// separate shape, with a gap between them). The gap is open, so the route may use it.
    #[test]
    fn a_walker_leaving_a_solid_does_not_cross_another() {
        let mut nav = open_map(14, 12, &[]);
        nav.set_placeable(
            ObjectId(7),
            [3.0, 3.0, 0.0],
            [6.0, 9.0, 4.0],
            true,
            false,
            false,
        );
        nav.set_placeable(
            ObjectId(8),
            [7.0, 3.0, 0.0],
            [11.0, 9.0, 4.0],
            true,
            false,
            false,
        );
        let start = [4.5, 6.0, 0.0];
        assert!(nav.inside_solid(start));
        assert!(
            nav.inside_solid([8.5, 6.0, 0.0]),
            "the second shape is solid"
        );
        let route = nav
            .find_route(start, [12.5, 6.0, 0.0], &[])
            .expect("a route beyond the second shape");
        assert!(route.reached, "the walker gets past both");
        assert!(
            route
                .points
                .iter()
                .all(|p| !(p[0] > 7.2 && p[0] < 10.8 && p[1] > 3.2 && p[1] < 8.8)),
            "the route does not cross the second shape: {:?}",
            route.points
        );
    }

    #[test]
    fn closed_placeable_blocks_its_cells_and_rays_until_it_opens() {
        // A door across column 4 of a 10 by 10 grid of unit cells, from y 0 to 10 and 2 high.
        let mut nav = open_map(10, 10, &[]);
        let door = ObjectId(9);
        let (min, max) = ([4.0, 0.0, 0.0], [5.0, 10.0, 2.0]);
        let across = ([0.5, 5.5, 0.0], [8.5, 5.5, 0.0]);
        assert!(nav.find_path(across.0, across.1).is_some());

        nav.set_placeable(door, min, max, true, true, false);
        assert!(
            nav.find_path(across.0, across.1).is_none(),
            "the closed door spans every row"
        );
        let hit = nav
            .collision()
            .ray_cast([0.5, 5.5, 1.0], [1.0, 0.0, 0.0])
            .expect("the closed door stops the ray");
        assert!((hit.distance - 3.5).abs() < 1e-4, "{hit:?}");

        // Open: its cells are walkable again and rays pass through it
        nav.set_placeable(door, min, max, false, true, false);
        assert!(nav.find_path(across.0, across.1).is_some());
        assert!(nav
            .collision()
            .ray_cast([0.5, 5.5, 1.0], [1.0, 0.0, 0.0])
            .is_none());
    }

    #[test]
    fn the_planner_routes_through_an_openable_door_and_not_a_locked_one() {
        // A wall across column 5 of a 10 by 10 grid, with a door in its rows 3 to 6.
        let mut cells = vec![CELL_OPEN; 100];
        for row in 0..10 {
            if !(3..7).contains(&row) {
                cells[row * 10 + 5] = CELL_BLOCKED;
            }
        }
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0; 3], cells);
        let mut nav = NavMesh::from_parts(grid, Collision::default());
        let door = ObjectId(9);
        let (min, max) = ([5.0, 3.0, 0.0], [6.0, 7.0, 2.0]);
        let start = [1.5, 4.5, 0.0];
        let goal = [8.5, 4.5, 0.0];

        nav.set_placeable(door, min, max, true, true, true);
        assert!(
            !nav.is_walkable([5.5, 4.5, 0.0]),
            "a closed door is not walked into"
        );
        assert_eq!(nav.door_at((5, 4)), Some(door));
        let route = nav.find_route(start, goal, &[]).expect("a route");
        assert!(route.reached, "the route goes through the door");

        // A locked door (not openable) is a wall for the planner.
        nav.set_placeable(door, min, max, true, true, false);
        assert_eq!(nav.door_at((5, 4)), None);
        assert!(!nav.find_route(start, goal, &[]).expect("a route").reached);
    }

    #[test]
    fn path_in_open_grid_is_a_straight_line() {
        let nav = open_map(10, 10, &[]);
        let path = nav
            .find_path([0.5, 0.5, 0.0], [8.5, 0.5, 0.0])
            .expect("path");
        assert_eq!(
            path.len(),
            2,
            "string pulling leaves start and goal: {path:?}"
        );
        assert!(close(path[0], [0.5, 0.5, 0.0]));
        assert!(close(path[1], [8.5, 0.5, 0.0]));
    }

    #[test]
    fn a_direct_patrol_can_cross_a_margin_but_detours_around_the_body() {
        let nav = open_map(10, 10, &[]);
        let start = [0.5, 4.5, 0.0];
        let goal = [9.5, 4.5, 0.0];
        let mut actor = CreatureFootprint::of_creature([4.5, 5.5, 0.0], 0.6, false);
        let route = nav.find_route_around(start, goal, &[], &[actor]).unwrap();
        assert_eq!(route.points, [start, goal]);
        actor.center[1] = 4.5;
        let detour = nav.find_route_around(start, goal, &[], &[actor]).unwrap();
        assert!(detour.reached);
        assert!(detour.points.len() > 2);
    }

    #[test]
    fn path_goes_around_a_wall() {
        // A wall at column 4 with a gap at row 0. Start and goal are on opposite sides at row 5.
        let wall: Vec<(usize, usize)> = (1..10).map(|r| (4, r)).collect();
        let nav = open_map(10, 10, &wall);
        let path = nav
            .find_path([0.5, 5.5, 0.0], [9.5, 5.5, 0.0])
            .expect("path");
        assert!(path.len() >= 3, "must bend around the wall: {path:?}");
        for p in &path {
            assert!(
                nav.is_walkable(*p) || close(*p, [0.5, 5.5, 0.0]) || close(*p, [9.5, 5.5, 0.0])
            );
        }
        assert!(
            path.iter().any(|p| p[1] < 1.5),
            "goes through the gap at row 0: {path:?}"
        );
        assert_eq!(path.last().copied(), Some([9.5, 5.5, 0.0]));
    }

    #[test]
    fn unreachable_goal_has_no_path() {
        let wall: Vec<(usize, usize)> = (0..10).map(|r| (4, r)).collect();
        let nav = open_map(10, 10, &wall);
        assert!(nav.find_path([0.5, 0.5, 0.0], [9.5, 0.5, 0.0]).is_none());
    }

    #[test]
    fn blocked_points_snap_to_nearby_cells() {
        let nav = open_map(10, 10, &[(2, 2)]);
        assert!(!nav.is_walkable([2.5, 2.5, 0.0]));
        let path = nav
            .find_path([2.5, 2.5, 0.0], [8.5, 8.5, 0.0])
            .expect("path");
        assert_eq!(path.first().copied(), Some([2.5, 2.5, 0.0]));
    }

    /// Pass 254: a route must not clip the corner of a solid cell. The string-pulled lines were checked at
    /// 0.125 m, so a line cutting a corner by less than that passed, and the walker (which checks the cell it
    /// steps into) was blocked there (the census: bhm100ar_tower_level_1, 7 of 10 walks). Scattered blocked
    /// cells, many start/goal pairs: every route point sampled at 0.01 m stands on a cell the walker may enter.
    #[test]
    fn a_route_does_not_clip_the_corner_of_a_solid_cell() {
        let n = 24;
        let mut cells = vec![CELL_OPEN; n * n];
        let mut state = 12345u32;
        for c in cells.iter_mut() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            if (state >> 24) % 100 < 18 {
                *c = CELL_BLOCKED;
            }
        }
        let grid = NavGrid::from_cells(n, n, 1.0, [0.0; 3], cells);
        let nav = NavMesh::from_parts(grid, Collision::default());
        let mut clipped = 0;
        let mut routes = 0;
        for sx in (0..n).step_by(3) {
            for sy in (0..n).step_by(4) {
                for gx in (1..n).step_by(5) {
                    for gy in (1..n).step_by(7) {
                        let s = [sx as f32 + 0.5, sy as f32 + 0.5, 0.0];
                        let g = [gx as f32 + 0.37, gy as f32 + 0.61, 0.0];
                        if !nav.is_walkable(s) || !nav.is_walkable(g) {
                            continue;
                        }
                        let Some(route) = nav.find_route(s, g, &[]) else {
                            continue;
                        };
                        if !route.reached {
                            continue;
                        }
                        routes += 1;
                        'route: for w in route.points.windows(2) {
                            let len =
                                ((w[1][0] - w[0][0]).powi(2) + (w[1][1] - w[0][1]).powi(2)).sqrt();
                            let steps = (len / 0.01).ceil() as usize + 1;
                            for k in 0..=steps {
                                let t = k as f32 / steps as f32;
                                let p = [
                                    w[0][0] + (w[1][0] - w[0][0]) * t,
                                    w[0][1] + (w[1][1] - w[0][1]) * t,
                                    0.0,
                                ];
                                if !nav.is_walkable(p) {
                                    clipped += 1;
                                    break 'route;
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(routes > 100, "enough routes were tried: {routes}");
        assert_eq!(clipped, 0, "{clipped} of {routes} routes clip a solid cell");
    }

    #[test]
    fn a_placeable_box_blocks_like_a_wall() {
        let grid = NavGrid::from_cells(12, 12, 1.0, [0.0; 3], vec![CELL_OPEN; 144]);
        let mut nav = NavMesh::from_parts(grid, Collision::default());
        nav.set_placeable(
            ObjectId(1),
            [4.0, 3.0, 0.0],
            [5.0, 12.0, 3.0],
            true,
            false,
            false,
        );
        assert!(!nav.is_walkable([4.5, 6.5, 0.0]), "inside the box");
        let route = nav
            .find_route([0.5, 6.5, 0.0], [11.5, 6.5, 0.0], &[])
            .expect("route");
        assert!(route.reached, "round the box: {route:?}");
    }

    #[test]
    fn a_ledge_lower_than_a_step_is_not_solid() {
        // A low ledge (0.3 m) is not solid: it is a step.
        let a = [4.5, 3.0, 0.0];
        let b = [4.5, 12.0, 0.0];
        let c = [4.5, 12.0, 0.3];
        let d = [4.5, 3.0, 0.3];
        let ledge = Collision::from_triangles(vec![[a, b, c], [a, c, d]]);
        let grid = NavGrid::from_cells(12, 12, 1.0, [0.0; 3], vec![CELL_OPEN; 144]);
        let nav = NavMesh::from_parts(grid, ledge);
        assert!(nav.is_walkable([4.5, 6.5, 0.0]));
    }

    #[test]
    fn a_rise_higher_than_a_step_is_not_on_the_route() {
        // The ground rises 2 m between columns 4 and 5 (NAVI heights are in 1/16 m).
        let cols = 10;
        let mut grid = NavGrid::from_cells(cols, 1, 1.0, [0.0; 3], vec![CELL_OPEN; cols]);
        grid.heights = (0..cols).map(|c| if c < 5 { 0 } else { 32 }).collect();
        let nav = NavMesh::from_parts(grid, Collision::default());
        assert!(nav.find_path([0.5, 0.5, 0.0], [9.5, 0.5, 0.0]).is_none());

        // A ramp of a quarter metre a cell is a walk.
        let mut grid = NavGrid::from_cells(cols, 1, 1.0, [0.0; 3], vec![CELL_OPEN; cols]);
        grid.heights = (0..cols).map(|c| (c * 4) as i16).collect();
        let nav = NavMesh::from_parts(grid, Collision::default());
        assert!(nav.find_path([0.5, 0.5, 0.0], [9.5, 0.5, 0.0]).is_some());
    }

    #[test]
    fn an_unreachable_goal_routes_to_the_nearest_reachable_point() {
        let wall: Vec<(usize, usize)> = (0..10).map(|r| (4, r)).collect();
        let nav = open_map(10, 10, &wall);
        let route = nav
            .find_route([0.5, 0.5, 0.0], [9.5, 0.5, 0.0], &[])
            .expect("route");
        assert!(!route.reached);
        let end = route.points.last().copied().expect("end");
        assert!(end[0] < 4.0, "stops on the start side of the wall: {end:?}");
    }

    #[test]
    fn avoided_cells_are_not_routed_through() {
        // Two ways round a block at row 5: rows 4 and 6 are both open, so avoiding one leaves the other.
        let nav = open_map(10, 10, &[(5, 5)]);
        let route = nav
            .find_route([0.5, 5.5, 0.0], [9.5, 5.5, 0.0], &[(5, 4), (5, 6)])
            .expect("route");
        assert!(route.reached);
        assert!(route
            .points
            .iter()
            .all(|p| !(close_cell(p, (5, 4)) || close_cell(p, (5, 6)))));
    }

    fn close_cell(p: &Vec3, cell: (usize, usize)) -> bool {
        p[0].floor() as usize == cell.0 && p[1].floor() as usize == cell.1
    }
}

#[cfg(test)]
mod real_data {
    use std::path::PathBuf;

    use aurora::dao::index_dao;
    use aurora::filetype;
    use render::model_dragonage::{msh_name, ModelData, RoomModels};

    use super::*;
    use crate::area::load_area;
    use crate::campaigns::Campaigns;

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn navmesh_for_arena_and_five_areas() {
        let game =
            PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH to the install root"));
        let rm = index_dao(&game).expect("index the install");
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");

        // The arena first, then the first areas with a navigation grid, one per environment.
        let mut nodes = campaign.areas();
        nodes.sort_by_key(|n| n.environment != "arena2");

        let mut seen = std::collections::BTreeSet::new();
        let mut checked = 0;
        let mut routed = 0;
        for node in nodes {
            if checked == 6 {
                break;
            }
            if !seen.insert(node.environment.clone()) {
                continue;
            }
            let Ok(area) = load_area(&rm, &node.area, &node.environment) else {
                continue;
            };
            let Ok(nav) = NavMesh::build(&rm, &area) else {
                continue;
            };
            checked += 1;

            let grid = nav.grid();
            let walkable = grid.walkable_count();
            assert!(walkable > 0, "{}: no walkable cells", node.environment);

            // The grid must overlap the rooms it belongs to.
            let [gx0, gy0, gx1, gy1] = grid.bounds_xy();
            let overlaps =
                area.rooms
                    .iter()
                    .any(|room| match (room.lower_left, room.upper_right) {
                        (Some(lo), Some(hi)) => {
                            lo[0] < gx1 && hi[0] > gx0 && lo[1] < gy1 && hi[1] > gy0
                        }
                        _ => false,
                    });
            assert!(
                overlaps,
                "{}: navigation grid is outside the rooms",
                node.environment
            );

            let collision = nav.collision();
            assert!(
                collision.primitive_count() + collision.triangle_count() > 0,
                "{}: no collision geometry",
                node.environment
            );
            let start = area
                .waypoints
                .iter()
                .find(|w| w.tag.eq_ignore_ascii_case(&area.start_point))
                .or(area.waypoints.first())
                .map(|w| w.position);
            let mut path_len = None;
            if let Some(start) = start {
                for goal in area
                    .waypoints
                    .iter()
                    .map(|w| w.position)
                    .filter(|p| *p != start)
                    .take(40)
                {
                    if let Some(path) = nav.find_path(start, goal) {
                        path_len = Some(path.len());
                        break;
                    }
                }
            }
            if path_len.is_some() {
                routed += 1;
            }
            eprintln!(
                "{:<12} rooms {:>2} phy {:>3} fallback {:>2} prims {:>6} tris {:>7} grid {:>4}x{:<4} walkable {:>7} waypoints {:>3} start {:?} walkable_start {:?} path {:?}",
                node.environment,
                area.rooms.len(),
                collision.phy_models,
                collision.mesh_fallback_models,
                collision.primitive_count(),
                collision.triangle_count(),
                grid.columns,
                grid.rows,
                walkable,
                area.waypoints.len(),
                start,
                start.map(|s| nav.is_walkable(s)),
                path_len,
            );
            let floor =
                start.and_then(|s| collision.ray_cast([s[0], s[1], s[2] + 2.0], [0.0, 0.0, -1.0]));
            eprintln!(
                "    floor under start: {:?}",
                floor.map(|h| (h.point[2], h.normal[2]))
            );
        }

        assert_eq!(checked, 6, "six areas with navigation grids");
        assert!(
            routed >= 3,
            "paths from the start point in at least 3 areas, got {routed}"
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dalish_camp_uses_the_near_terrain_for_its_walk_surface() {
        let game = PathBuf::from(std::env::var_os("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).unwrap();
        let campaigns = Campaigns::discover(&game);
        let node = campaigns
            .campaign("Single Player")
            .unwrap()
            .area_node("bed200ar_dalish_camp")
            .unwrap();
        let area = load_area(&rm, &node.area, &node.environment).unwrap();
        let nav = NavMesh::build(&rm, &area).unwrap();
        for tag in ["bed200cr_maren", "bed200cr_ilen", "bed200cr_merrill"] {
            let actor = area.creatures.iter().find(|actor| actor.tag == tag).unwrap();
            let [x, y, z] = actor.position;
            // Their authored placements lie on the near triangles. The distant
            // layout formerly supplied a false floor more than 0.5 m above them.
            let floor = nav.collision().floor_height(x, y, z + 1.0).unwrap();
            assert!((floor - z).abs() < 0.08, "{tag}: floor {floor}, feet {z}");
        }
    }

    /// The Redcliffe village, with its lake: the environment layout is in the collision, its water
    /// is left out, and the ground under the lake comes from the NAVI heights.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn redcliffe_lake_ground_and_water() {
        let game =
            PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH to the install root"));
        let rm = index_dao(&game).expect("index the install");
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .areas()
            .into_iter()
            .find(|n| n.area == "arl100ar_redcliffe_village")
            .expect("redcliffe village");
        let area = load_area(&rm, &node.area, &node.environment).expect("load the village");
        let nav = NavMesh::build(&rm, &area).expect("navmesh");
        let collision = nav.collision();

        // The environment layout has 14 models; the water plane (`lak100d_water_12`) is the one
        // with a water material, and the others are in the collision.
        assert_eq!(collision.water_meshes, 1, "one water mesh, left out");
        assert!(
            collision.environment_models >= 10,
            "environment models: {}",
            collision.environment_models
        );

        // The cutscene figures at (282.5, 202.4) had no floor before. NAVI height 9 is 9/16 m.
        let shallow = collision
            .floor_height(282.5, 202.4, 3.0)
            .expect("ground under the figures");
        assert!(
            (shallow - 9.0 * NAVI_HEIGHT_UNIT).abs() < 0.2,
            "shallow bed at {shallow}"
        );
        // Deep water under the lake: the bed is at NAVI height -174, -10.9 m.
        let deep = collision
            .floor_height(330.0, 200.0, 3.0)
            .expect("bed of the lake");
        assert!(
            (deep + 174.0 * NAVI_HEIGHT_UNIT).abs() < 0.3,
            "deep bed at {deep}"
        );

        // The NAVI heights agree with the vertices of a terrain tile (`lak100d_22_0` in room
        // `lak100d_5_2_0`): the median height difference is a few centimetres.
        let rml = RoomModels::parse(
            &rm.get("lak100d_5_2_0", filetype::from_extension("rml").unwrap())
                .expect("room layout"),
        )
        .expect("parse the room");
        let placed = rml
            .models
            .iter()
            .find(|m| m.resref == "lak100d_22_0")
            .expect("terrain tile");
        let mmh = rm
            .get("lak100d_22_0", filetype::from_extension("mmh").unwrap())
            .expect("tile mmh");
        let msh_ref = msh_name(&mmh).expect("msh name");
        let msh = rm
            .get(
                msh_ref.strip_suffix(".msh").unwrap_or(&msh_ref),
                filetype::from_extension("msh").unwrap(),
            )
            .expect("tile msh");
        let tile = ModelData::parse(&mmh, Some(&msh)).expect("tile");
        let ground = collision.terrain().expect("terrain from the NAVI grid");
        let mut diffs: Vec<f32> = Vec::new();
        for mesh in &tile.meshes {
            for p in &mesh.vertices.positions {
                let x = rml.position[0] + placed.position[0] + p[0];
                let y = rml.position[1] + placed.position[1] + p[1];
                let z = rml.position[2] + placed.position[2] + p[2];
                if let Some(h) = ground.height_at(x, y) {
                    diffs.push((z - h).abs());
                }
            }
        }
        assert!(
            diffs.len() > 1000,
            "tile vertices on the grid: {}",
            diffs.len()
        );
        diffs.sort_by(|a, b| a.total_cmp(b));
        let median = diffs[diffs.len() / 2];
        assert!(median < 0.2, "median |tile z - NAVI height| {median} m");
    }

    /// The Zevran ambush area (pass 629, pass 51): the `start` waypoint is on the NAVI grid and a route from it reaches
    /// the survivor's talk trigger and the ambush trigger. Before the arrival fix the hero was walked off to a cell
    /// the grid does not have (128, 192), 60 m from the waypoint, and every walk failed.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn zevran_ambush_start_routes_to_its_triggers() {
        let game =
            PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH to the install root"));
        let rm = index_dao(&game).expect("index the install");
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .areas()
            .into_iter()
            .find(|n| n.area == "ran401ar_highway_zevran1")
            .expect("the Zevran ambush area");
        let area = load_area(&rm, &node.area, &node.environment).expect("load the ambush area");
        let start = area
            .waypoints
            .iter()
            .find(|w| w.tag == "start")
            .expect("the start waypoint")
            .position;
        let nav = NavMesh::build(&rm, &area).expect("navmesh");
        assert!(
            nav.on_walkable_cell(start),
            "the start waypoint {start:?} is on a walkable cell"
        );
        for (name, goal) in [
            ("survivor talk", [365.62, 397.77, 5.58]),
            ("ambush", [409.18, 385.43, 7.63]),
        ] {
            let route = nav.find_route(start, goal, &[]).expect("a route");
            assert!(
                route.reached,
                "a route from the start reaches the {name} trigger"
            );
        }
    }

    /// Diagnostic (pass 634, the after-siege castle): a flood fill with the planner's own rules (`planner_ok`, `step_ok`)
    /// from the upper floor cell where the hero arrives, (78, 84), to the treasury door's approach on the ground, (130, 94).
    /// Prints the size of the upper component and the edges that stop it: a step of [`EDGE_STEP`] or more, or a cell the
    /// planner may not enter. A fill that reaches the approach would make the planner the fault; one that does not says
    /// the grid has no link, and a stair would have to come from another source.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn after_siege_upper_floor_flood_fill() {
        let game =
            PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH to the install root"));
        let rm = index_dao(&game).expect("index the install");
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .areas()
            .into_iter()
            .find(|n| n.area == "bhn200ar_castle_after_siege")
            .expect("the after-siege castle");
        let area = load_area(&rm, &node.area, &node.environment).expect("load the castle");
        let nav = NavMesh::build(&rm, &area).expect("navmesh");
        let grid = nav.grid();
        let (cols, rows) = (grid.columns, grid.rows);
        let idx = |c: usize, r: usize| r * cols + c;
        let height = |c: usize, r: usize| f32::from(grid.heights[idx(c, r)]) * NAVI_HEIGHT_UNIT;
        let from = (78usize, 84usize);
        let to = (130usize, 94usize);
        let mut seen = vec![false; cols * rows];
        let mut stack = vec![from];
        seen[idx(from.0, from.1)] = true;
        let mut size = 0;
        let mut stopped_by_height = Vec::new();
        let mut stopped_by_cell = 0;
        while let Some((c, r)) = stack.pop() {
            size += 1;
            for (dc, dr) in [
                (1isize, 0isize),
                (-1, 0),
                (0, 1),
                (0, -1),
                (1, 1),
                (1, -1),
                (-1, 1),
                (-1, -1),
            ] {
                let (nc, nr) = (c as isize + dc, r as isize + dr);
                if nc < 0 || nr < 0 || nc >= cols as isize || nr >= rows as isize {
                    continue;
                }
                let next = (nc as usize, nr as usize);
                if seen[idx(next.0, next.1)] {
                    continue;
                }
                let diagonal = dc != 0 && dr != 0;
                if diagonal
                    && (!nav.walker_ok(c, next.1)
                        || !nav.walker_ok(next.0, r)
                        || !nav.step_ok((c, r), (c, next.1))
                        || !nav.step_ok((c, r), (next.0, r)))
                {
                    continue;
                }
                if !nav.planner_ok(next.0, next.1) {
                    stopped_by_cell += 1;
                } else if !nav.step_ok((c, r), next) {
                    stopped_by_height.push(((c, r), next, height(next.0, next.1) - height(c, r)));
                } else {
                    seen[idx(next.0, next.1)] = true;
                    stack.push(next);
                }
            }
        }
        println!(
            "upper component {size} cells; reaches the approach {to:?}: {}; cells the planner refuses at its edge: {stopped_by_cell}; steps over {EDGE_STEP} m: {}",
            seen[idx(to.0, to.1)],
            stopped_by_height.len()
        );
        // The same walk the hero's failed order asked for (the door's use, pass 634): the search itself.
        let route = nav.find_route([-91.9, -51.1, 12.0], [-65.687, -45.945, 0.036], &[]);
        println!(
            "find_route from the arrival to the door's approach: reached {:?}, {} points",
            route.as_ref().map(|r| r.reached),
            route.as_ref().map_or(0, |r| r.points.len())
        );
        for (a, b, dh) in stopped_by_height.iter().take(20) {
            println!(
                "  step {a:?} h {:.2} -> {b:?} h {:.2} (dh {dh:.2}, value {} -> {})",
                height(a.0, a.1),
                height(b.0, b.1),
                grid.cells[idx(a.0, a.1)],
                grid.cells[idx(b.0, b.1)]
            );
        }
    }

    /// Survey (diagnostic, pass 227): what is under the walkable cells of the Anvil of the Void:
    /// the kind of surface the floor query finds and its sound material.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn anvil_floor_sources() {
        use std::collections::BTreeMap;
        let game =
            PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH to the install root"));
        let rm = index_dao(&game).expect("index the install");
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .areas()
            .into_iter()
            .find(|n| n.area == "orz540ar_anvil_of_the_void")
            .expect("the anvil");
        let area = load_area(&rm, &node.area, &node.environment).expect("load the anvil");
        let nav = NavMesh::build(&rm, &area).expect("navmesh");
        let collision = nav.collision();
        let grid = nav.grid();
        let mut by_kind: BTreeMap<(&str, u32), usize> = BTreeMap::new();
        let mut none = 0;
        let mut gaps: BTreeMap<&str, usize> = BTreeMap::new();
        let mut samples: BTreeMap<(&str, u32), Vec<String>> = BTreeMap::new();
        for r in 0..grid.rows {
            for c in 0..grid.columns {
                if !grid.is_walkable_cell(c, r) {
                    continue;
                }
                let p = grid.cell_center(c, r);
                match collision.floor_source(p[0], p[1], 1000.0) {
                    None => none += 1,
                    Some((z, material, kind, index)) => {
                        if kind == "terrain" {
                            // The nearest real surface below the ground: how far under it is it?
                            let gap = collision
                                .floor_source(p[0], p[1], z - 0.001)
                                .map(|(below, material, ..)| (z - below, material));
                            let bucket = match gap {
                                None => "none",
                                Some((g, _)) if g < 0.1 => "<0.1",
                                Some((g, _)) if g < 0.25 => "<0.25",
                                Some((g, _)) if g < 0.5 => "<0.5",
                                Some((g, _)) if g < 1.0 => "<1",
                                Some((g, _)) if g < 3.0 => "<3",
                                Some(_) => ">=3",
                            };
                            *gaps.entry(bucket).or_default() += 1;
                        }
                        *by_kind.entry((kind, material)).or_default() += 1;
                        let list = samples.entry((kind, material)).or_default();
                        if list.len() < 4 {
                            list.push(format!("({:.1},{:.1},{z:.1}) item {index}", p[0], p[1]));
                        }
                    }
                }
            }
        }
        eprintln!("anvil walkable cells with no floor: {none}");
        eprintln!("terrain cells by the gap to the surface below the ground: {gaps:?}");
        for (key, n) in &by_kind {
            eprintln!("  {key:?}: {n} {:?}", samples[key]);
        }
        eprintln!(
            "collision: {} primitives, {} triangles, terrain {}",
            collision.primitive_materials.len(),
            collision.triangle_materials.len(),
            collision.terrain().is_some()
        );
    }

    /// Survey (diagnostic): the walkable cells of Orzammar's slums with no floor under them at all,
    /// and the ones where the NAVI ground is far from the highest floor. A walker that steps onto a
    /// cell with no floor keeps its height.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn slums_floor_survey() {
        let game =
            PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH to the install root"));
        let rm = index_dao(&game).expect("index the install");
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .areas()
            .into_iter()
            .find(|n| n.area == "bdc200ar_slums")
            .expect("slums");
        let area = load_area(&rm, &node.area, &node.environment).expect("load the slums");
        let nav = NavMesh::build(&rm, &area).expect("navmesh");
        let collision = nav.collision();
        let grid = nav.grid();
        let (mut walkable, mut nofloor, mut far, mut zmin, mut zmax) =
            (0, 0, 0, f32::MAX, f32::MIN);
        let mut samples = Vec::new();
        for r in 0..grid.rows {
            for c in 0..grid.columns {
                if !grid.is_walkable_cell(c, r) {
                    continue;
                }
                walkable += 1;
                let p = grid.cell_center(c, r);
                let ground = grid
                    .heights
                    .get(r * grid.columns + c)
                    .map(|&h| f32::from(h) * NAVI_HEIGHT_UNIT);
                let top = collision.floor_height(p[0], p[1], 1000.0);
                match top {
                    None => {
                        nofloor += 1;
                        if samples.len() < 12 {
                            samples.push(format!("({:.1},{:.1}) navi {:?}", p[0], p[1], ground));
                        }
                    }
                    Some(z) => {
                        zmin = zmin.min(z);
                        zmax = zmax.max(z);
                        if let Some(g) = ground {
                            if (z - g).abs() > 1.0 {
                                far += 1;
                            }
                        }
                    }
                }
            }
        }
        eprintln!(
            "slums: {} walkable cells, {nofloor} with no floor, {far} floor more than 1 m from NAVI; floors {zmin}..{zmax}",
            walkable
        );
        for s in &samples {
            eprintln!("  no floor at {s}");
        }
    }

    /// Real data: the castle after the siege. The hero is left at (-95.2, -60.5, 12.9) where a collision box of
    /// about 4.7 by 3.3 m (z 12 to 16) stood: before pass 299 every neighbour of his cell was a wall and no walk
    /// started (`order failed` at once). The route to the teyrn's room goes from there.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_after_siege_hero_walks_out_of_the_solid_he_is_left_in_on_real_data() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).expect("index the install");
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .area_node("bhn200ar_castle_after_siege")
            .expect("the after-siege area node");
        let area = load_area(&rm, &node.area, &node.environment).expect("the castle after siege");
        let nav = NavMesh::build(&rm, &area).expect("navmesh");
        let start = [-95.2f32, -60.5, 12.9];
        // Pass 299: the collision box is no wall for the planner (the exe reads the NAVI only); the hero stands on
        // whatever cell the NAVI gives there, and the route out still reaches the teyrn's room.
        eprintln!(
            "start: solid {} blocked cell {}",
            nav.inside_solid(start),
            nav.on_blocked_cell(start)
        );
        let route = nav
            .find_route(start, [-110.0, -82.0, 12.9], &[])
            .expect("a route from the solid");
        assert!(route.reached, "the route out reaches the teyrn's room");
    }

    /// Real data: the Ostagar camp at night. The hero (the camp after the charge, Slot_2) walks to
    /// the front of the tower entrance `pre100ip_to_tower` (678,249.7), and with the entrance's own
    /// box in place a walk to the entrance ends within use range of it. The area's PHY holds
    /// capsules of the tower model (`tve_elgtwr_05_0`, radius 20.6 m) that cover the whole
    /// approach; the NAVI grid marks plain open floor there, so they are not walls
    /// (`WallPolicy::navi_confirms_primitives`).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_hero_walks_to_the_ostagar_tower_entrance_on_real_data() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).expect("index the install");
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .area_node("pre100ar_kings_camp_night")
            .expect("the Ostagar camp node");
        let area = load_area(&rm, &node.area, &node.environment).expect("the Ostagar camp");
        let mut nav = NavMesh::build(&rm, &area).expect("navmesh");
        let hero = [581.0f32, 436.0, 0.7];
        let front = nav
            .find_route(hero, [677.0, 248.1, 16.0], &[])
            .expect("a route");
        assert!(front.reached, "the front of the entrance is reachable");
        // The entrance placeable's box (the OnUsed script's placeable, z 20.4 to 24.4).
        nav.set_placeable(
            ObjectId(1),
            [676.1, 248.8, 20.4],
            [680.1, 251.2, 24.4],
            true,
            false,
            false,
        );
        let entrance = [678.0f32, 249.7, 22.0];
        let route = nav.find_route(hero, entrance, &[]).expect("a route");
        let end = route.points.last().expect("an end");
        let range = ((end[0] - entrance[0]).powi(2) + (end[1] - entrance[1]).powi(2)).sqrt();
        assert!(
            range <= 2.0,
            "the walk to the entrance ends {range:.1} m from it, at {end:?}"
        );
    }

    /// Real data: the large doors of the castle after the siege as the area loader reads their
    /// instances (the InitialState the port applies at adoption). Printed, not asserted.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn print_castle_large_door_instances_on_real_data() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).expect("index the install");
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .area_node("bhn200ar_castle_after_siege")
            .expect("the after-siege area node");
        let area = load_area(&rm, &node.area, &node.environment).expect("the castle after siege");
        for (k, p) in area.placeables.iter().enumerate() {
            if p.template_resref == "bhn000ip_door_large_break" {
                eprintln!(
                    "[instance] {k} tag {} at {:?} initial_state {:?} usable {} pick_lock {:?} appearance {:?}",
                    p.tag, p.position, p.initial_state, p.usable, p.fields.pick_lock, p.appearance
                );
            }
        }
    }
}

#[cfg(test)]
mod survey;

#[cfg(test)]
mod survey2;

#[cfg(test)]
mod floor_survey;
