//! Tree geometry for a `.spt` model: a trunk and branches with the model's bark, and leaf clumps or frond cards
//! from its rectangles of the composite map.
//!
//! The `.spt` modeler document supplies the base size, branch placements and length ranges, and the image
//! rectangles used by `speedtreert.dll`. See `render::speedtree::SptLevel`. This generator approximates
//! the spline sampling, branch radii and sag, and the leaf and frond meshes. It builds one mesh per model
//! in local units (Z up, base at the origin). The caller applies the instance transforms and distance limits.

use glam::Vec3;
use render::speedtree::SptFile;

use crate::scene::Vertex;
use crate::trees::Kind;

/// Triangles and vertices of one draw. 16-bit indices, so a mesh stays under 65536 vertices.
#[derive(Debug, Clone, Default)]
pub struct Mesh {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u16>,
}

/// The bark (an opaque mesh with the bark texture) and the foliage (alpha-tested cards in the composite map).
#[derive(Debug, Clone, Default)]
pub struct TreeGeometry {
    pub bark: Mesh,
    pub foliage: Mesh,
}

impl TreeGeometry {
    pub fn is_empty(&self) -> bool {
        self.bark.vertices.is_empty() && self.foliage.vertices.is_empty()
    }
}

/// Fractions of the height. All GUESSED, from how the sprites of the oaks and conifers look.
const TRUNK_RADIUS: f32 = 0.03;
const BRANCH_LENGTH: f32 = 0.30;
const LEAF_CLUMP: f32 = 0.30;
const BRANCHES_MIN: f32 = 5.0;
const BRANCHES_MAX: f32 = 22.0;
const CONIFER_BRANCHES_MAX: f32 = 36.0;
/// A model without level data gets this many branches.
const BRANCHES_DEFAULT: f32 = 12.0;

struct Rng(u32);

impl Rng {
    /// xorshift32, in [0, 1).
    fn next(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x >> 8) as f32 / 16_777_216.0
    }
}

/// The texture rectangle `[u0, v0, u1, v1]` (v counted from the top) of a rectangle of the file (v from the bottom).
fn top_origin(rect: [f32; 4]) -> [f32; 4] {
    [rect[0], 1.0 - rect[3], rect[2], 1.0 - rect[1]]
}

/// Generate the geometry of `spt` for this `kind` and base size. `atlas` is the composite map's size in
/// texels (the cards' proportions come from their rectangles in it). `seed` initializes the generator.
/// Grass is three frond cards leaning out of the ground (pass 792, GUESSED); a model with no frond rectangle gets no
/// geometry. An empty geometry means: use the cards.
pub fn generate(
    spt: &SptFile,
    kind: Kind,
    height: f32,
    atlas: (u32, u32),
    seed: u32,
) -> TreeGeometry {
    let mut g = TreeGeometry::default();
    let mut rng = Rng(seed | 1);
    let leaf_rects: Vec<[f32; 4]> = if spt.leaves {
        spt.leaf_rects.iter().copied().map(top_origin).collect()
    } else {
        Vec::new()
    };
    // The frond rectangles are in the order of the `FR_*` names; a "dead" frond (bare twigs) is not used for the tree's
    // foliage (when the names and the rectangles do not match up, all are used)
    let names: Vec<String> = spt
        .textures
        .iter()
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| t.contains("fr_"))
        .collect();
    // Some files repeat a default rectangle after the named fronds; the named
    // prefix still identifies the dead twig even when the counts differ.
    let live = |i: usize| names.get(i).is_none_or(|name| !name.contains("dead"));
    let mut fronds: Vec<[f32; 4]> = Vec::new();
    if spt.fronds {
        for (i, r) in spt.frond_rects.iter().enumerate() {
            if live(i) {
                fronds.push(top_origin(*r));
            }
        }
    }
    let ground_frond_spans = if kind == Kind::Tree && !fronds.is_empty() {
        ground_frond_spans(spt)
    } else {
        None
    };
    if let Some((parent_span, frond_span)) = ground_frond_spans {
        ground_fronds(&mut g.foliage, fronds[0], parent_span, frond_span, atlas, &mut rng);
        return g;
    }
    match kind {
        Kind::Grass => grass(&mut g, &fronds, height, atlas, &mut rng),
        Kind::Bush => bush(&mut g, &leaf_rects, &fronds, height, atlas, &mut rng),
        Kind::Tree => tree(&mut g, spt, &leaf_rects, &fronds, height, atlas, &mut rng),
    }
    g
}

/// Ground-frond models can have a tree ID like the others. A root stub with
/// longer runners and much smaller secondary fronds describes ground growth;
/// giving it a conifer trunk and texturing its runners with the twig enlarges
/// the visible stem well beyond the size of the authored frond.
fn ground_frond_spans(spt: &SptFile) -> Option<(f32, f32)> {
    if !spt.fronds || spt.leaves {
        return None;
    }
    let scale = |level: usize| {
        let [a, b] = spt.levels.get(level)?.length_scale?;
        Some((a + b) * 0.5)
    };
    let (root, runner, frond) = (scale(0)?, scale(1)?, scale(2)?);
    let size = spt.size?;
    (root <= 0.025 && runner >= root * 4.0 && frond > 0.0 && runner >= frond * 2.0)
        .then_some((size * runner, size * frond))
}

fn ground_fronds(
    mesh: &mut Mesh,
    rect: [f32; 4],
    runner: f32,
    frond: f32,
    atlas: (u32, u32),
    rng: &mut Rng,
) {
    let aspect = rect_aspect(rect, atlas);
    let radius = (runner * 0.35).min(frond * 1.4);
    for i in 0..8 {
        let azimuth = (i as f32 + rng.next() * 0.5) * std::f32::consts::TAU / 8.0;
        let radial = Vec3::new(azimuth.cos(), azimuth.sin(), 0.0);
        let base = radial * (rng.next() * radius);
        let direction = (radial + Vec3::Z * (0.2 + 0.45 * rng.next())).normalize();
        let length = frond * (0.8 + 0.4 * rng.next());
        // Draw the stem from more than one view angle without erecting a trunk.
        for roll in [0.0, 1.0] {
            drooping_frond(mesh, base, direction, length, length * aspect, length * 0.10, roll, rect);
        }
    }
}

/// A random one of `rects`.
fn pick(rects: &[[f32; 4]], rng: &mut Rng) -> [f32; 4] {
    rects[(rng.next() * rects.len() as f32) as usize % rects.len()]
}

/// A bush: fronds leaning out of the ground (a fern), or clumps of leaves.
fn bush(
    g: &mut TreeGeometry,
    leaves: &[[f32; 4]],
    fronds: &[[f32; 4]],
    height: f32,
    atlas: (u32, u32),
    rng: &mut Rng,
) {
    if !fronds.is_empty() {
        let rect = fronds[0];
        let aspect = rect_aspect(rect, atlas);
        let n = 8;
        for i in 0..n {
            let az = (i as f32 + rng.next() * 0.5) / n as f32 * std::f32::consts::TAU;
            let lean = 0.35 + 0.5 * rng.next();
            let dir = Vec3::new(az.cos() * lean, az.sin() * lean, 1.0 - 0.5 * lean).normalize();
            let len = height * (0.8 + 0.4 * rng.next());
            frond_card(
                &mut g.foliage,
                Vec3::ZERO,
                dir,
                len,
                len * aspect,
                0.0,
                rect,
            );
        }
    } else if !leaves.is_empty() {
        let size = height * 0.9;
        for i in 0..4 {
            let az = i as f32 * std::f32::consts::FRAC_PI_2 + rng.next();
            let at = Vec3::new(az.cos(), az.sin(), 0.0) * height * 0.25 + Vec3::Z * size * 0.4;
            let rect = pick(leaves, rng);
            clump(
                &mut g.foliage,
                at,
                size,
                rect,
                Vec3::new(0.0, 0.0, size * 0.3),
                rng,
            );
        }
    }
}

/// A grass tuft: the model's first live frond rectangle as three blades 120 degrees apart, leaning out. The `.spt` of a
/// grass model names its blade image (`FR_f_grshort2`, ...) in the area's composite map and carries no branch level, so
/// this is what its frond level draws; the lean and the blade length are GUESSED.
fn grass(g: &mut TreeGeometry, fronds: &[[f32; 4]], height: f32, atlas: (u32, u32), rng: &mut Rng) {
    let Some(&rect) = fronds.first() else {
        return;
    };
    let aspect = rect_aspect(rect, atlas);
    let turn = rng.next() * std::f32::consts::TAU;
    for i in 0..3 {
        let az = turn + i as f32 * std::f32::consts::TAU / 3.0;
        let lean = 0.15 + 0.3 * rng.next();
        let dir = Vec3::new(az.cos() * lean, az.sin() * lean, 1.0).normalize();
        let len = height * (0.8 + 0.4 * rng.next());
        frond_card(
            &mut g.foliage,
            Vec3::ZERO,
            dir,
            len,
            len * aspect,
            0.0,
            rect,
        );
    }
}

fn rect_aspect(rect: [f32; 4], atlas: (u32, u32)) -> f32 {
    let w = (rect[2] - rect[0]) * atlas.0 as f32;
    let h = (rect[3] - rect[1]) * atlas.1 as f32;
    if h > 0.0 {
        (w / h).clamp(0.05, 4.0)
    } else {
        0.5
    }
}

/// Linear interpolation of authored curve knots. SpeedTree's tangent interpolation is not yet decoded.
fn curve_value(knots: &[[f32; 2]], t: f32) -> Option<f32> {
    let first = *knots.first()?;
    if t <= first[0] {
        return Some(first[1].clamp(0.0, 1.0));
    }
    for pair in knots.windows(2) {
        let [a, b] = [pair[0], pair[1]];
        if b[0] > a[0] && t <= b[0] {
            let u = (t - a[0]) / (b[0] - a[0]);
            return Some((a[1] + (b[1] - a[1]) * u).clamp(0.0, 1.0));
        }
    }
    Some(knots.last()?[1].clamp(0.0, 1.0))
}

fn tree(
    g: &mut TreeGeometry,
    spt: &SptFile,
    leaves: &[[f32; 4]],
    fronds: &[[f32; 4]],
    height: f32,
    atlas: (u32, u32),
    rng: &mut Rng,
) {
    let conifer = spt.conifer() && !fronds.is_empty();
    let trunk = spt.levels.first();
    let h = trunk
        .and_then(|level| level.length_scale)
        .map_or(height, |[min, max]| {
            height * ((min + max) * 0.5).clamp(0.1, 4.0)
        });
    let branch = spt.levels.get(1);
    let branch_length = branch.and_then(|level| level.length_scale);
    let (first, last) = trunk
        .map(|l| (l.first.clamp(0.0, 0.95), l.last.clamp(0.0, 1.0)))
        .filter(|(f, l)| l > f)
        .unwrap_or((0.15, 0.8));
    let count = trunk.and_then(|l| l.count).map_or(BRANCHES_DEFAULT, |count| {
        if count <= 0.0 {
            return 0.0;
        }
        // The count is distributed along the occupied fraction of the trunk.
        // Cap it to keep the approximation within the mesh budget.
        let density = if conifer { 2.0 } else { 0.25 };
        (count * (last - first) * density).clamp(
            BRANCHES_MIN,
            if conifer {
                CONIFER_BRANCHES_MAX
            } else {
                BRANCHES_MAX
            },
        )
    });
    let n = count.round() as usize;
    let angle = spt
        .levels
        .get(1)
        .map(|l| l.angle)
        .filter(|a| *a > 5.0 && *a < 85.0)
        .unwrap_or(75.0)
        .to_radians();
    let angle = if conifer { angle.max(1.2) } else { angle };

    // The trunk: a tapering tube with a flare at the foot.
    let r0 = h * TRUNK_RADIUS;
    let rings = trunk.map_or(4, |l| (l.length_segments / 4).clamp(3, 7)) as usize;
    let radius_at = |z: f32| {
        let t = (z / h).clamp(0.0, 1.0);
        r0 * (1.0 - 0.85 * t.powf(0.7)) * (1.0 + 0.5 * (1.0 - z / (0.08 * h)).max(0.0))
    };
    let pts: Vec<Vec3> = (0..=rings)
        .map(|i| Vec3::Z * h * i as f32 / rings as f32)
        .collect();
    let radii: Vec<f32> = pts.iter().map(|p| radius_at(p.z)).collect();
    tube(&mut g.bark, &pts, &radii, 8);

    let crown = Vec3::new(0.0, 0.0, h * 0.6);
    let leaf_size = if conifer {
        spt.levels
            .get(2)
            .and_then(|level| level.length_scale)
            .map_or(h * LEAF_CLUMP, |range| height * range[1] * 2.0)
            .clamp(h * 0.005, h * 0.15)
    } else {
        h * LEAF_CLUMP
    };
    for i in 0..n {
        let u = (i as f32 + 0.5) / n as f32;
        let t = first + (last - first) * u;
        let az = i as f32 * 2.399_963 + rng.next() * 0.5;
        let a = angle + (rng.next() - 0.5) * 0.3;
        let dir = Vec3::new(az.cos() * a.sin(), az.sin() * a.sin(), a.cos());
        let base = Vec3::Z * t * h;
        // A cone for a conifer, fullest in the middle for a broadleaf tree.
        let fallback = h
            * BRANCH_LENGTH
            * if conifer {
                1.05 - 0.9 * u
            } else {
                0.6 + 0.4 * (std::f32::consts::PI * (0.2 + 0.8 * u)).sin()
            };
        let len = branch_length.map_or(fallback, |[min, max]| {
            // Sample the range along the trunk; spline tangents and random variation are approximated.
            let fraction = if conifer {
                branch
                    .and_then(|level| curve_value(&level.length_knots, t))
                    .unwrap_or(1.0 - u)
            } else {
                t
            };
            height * (min + (max - min) * fraction).clamp(0.0, 4.0)
        });
        let droop = if conifer { 0.8 } else { 0.1 } * len;
        let at = |s: f32| base + dir * (s * len) - Vec3::Z * (s * s * droop);
        let b_pts = [at(0.0), at(0.5), at(1.0)];
        let rb = radius_at(base.z) * 0.45;
        tube(&mut g.bark, &b_pts, &[rb, rb * 0.6, rb * 0.2], 4);

        if conifer {
            let rect = pick(fronds, rng);
            let aspect = rect_aspect(rect, atlas);
            let flen = len * 1.15;
            drooping_frond(
                &mut g.foliage,
                base,
                dir,
                flen,
                flen * aspect,
                0.8 * flen,
                0.0,
                rect,
            );
            drooping_frond(
                &mut g.foliage,
                base,
                dir,
                flen,
                flen * aspect,
                0.8 * flen,
                1.0,
                rect,
            );
        }
        if !leaves.is_empty() {
            for (s, scale) in [(1.0, 1.0), (0.6, 0.7)] {
                let rect = pick(leaves, rng);
                let size = leaf_size * scale * (0.8 + 0.4 * rng.next());
                clump(&mut g.foliage, at(s), size, rect, crown, rng);
            }
        }
    }
    // The crown's top.
    if !leaves.is_empty() {
        let rect = pick(leaves, rng);
        clump(
            &mut g.foliage,
            Vec3::Z * h * 0.85,
            leaf_size * 1.4,
            rect,
            crown,
            rng,
        );
    } else if conifer {
        // A conifer's tip: a frond straight up.
        let rect = fronds[0];
        let aspect = rect_aspect(rect, atlas);
        let len = h * 0.2;
        frond_card(
            &mut g.foliage,
            Vec3::Z * h * 0.85,
            Vec3::Z,
            len,
            len * aspect,
            0.0,
            rect,
        );
        frond_card(
            &mut g.foliage,
            Vec3::Z * h * 0.85,
            Vec3::Z,
            len,
            len * aspect,
            1.0,
            rect,
        );
    }
}

fn vertex(position: Vec3, normal: Vec3, uv: [f32; 2]) -> Vertex {
    Vertex {
        position: position.to_array(),
        normal: normal.normalize_or_zero().to_array(),
        uv0: uv,
        tangent: [0.0; 4],
        ..Vertex::default()
    }
}

/// A quad with corners bottom-left, bottom-right, top-right, top-left, drawn on both sides.
fn quad(mesh: &mut Mesh, corners: [Vec3; 4], normals: [Vec3; 4], uv: [f32; 4]) {
    let [u0, v0, u1, v1] = uv;
    let uvs = [[u0, v1], [u1, v1], [u1, v0], [u0, v0]];
    let start = mesh.vertices.len() as u16;
    for k in 0..4 {
        mesh.vertices.push(vertex(corners[k], normals[k], uvs[k]));
    }
    for order in [[0, 1, 2, 0, 2, 3], [0, 2, 1, 0, 3, 2]] {
        mesh.indices.extend(order.iter().map(|&i| start + i));
    }
}

/// A frond: a card along `axis` from `base`, `length` long and `width` wide, its image's foot at the base. `roll` 0 lies
/// in the horizontal (the plane of the axis and the horizontal across it), 1 stands upright across that.
fn frond_card(
    mesh: &mut Mesh,
    base: Vec3,
    axis: Vec3,
    length: f32,
    width: f32,
    roll: f32,
    uv: [f32; 4],
) {
    let axis = axis.normalize_or_zero();
    let mut side = axis.cross(Vec3::Z);
    if side.length_squared() < 1e-4 {
        side = Vec3::X;
    }
    let side = side.normalize();
    let up = side.cross(axis).normalize();
    let across = if roll < 0.5 { side } else { up };
    let half = across * (width / 2.0);
    let tip = base + axis * length;
    let normal = (Vec3::Z + axis * 0.3).normalize();
    quad(
        mesh,
        [base - half, base + half, tip + half, tip - half],
        [normal; 4],
        uv,
    );
}

/// Follow the branch's gravity curve with two segments; the authored image
/// runs continuously from its stem at the base to its tip.
fn drooping_frond(
    mesh: &mut Mesh,
    base: Vec3,
    axis: Vec3,
    length: f32,
    width: f32,
    sag: f32,
    roll: f32,
    uv: [f32; 4],
) {
    let axis = axis.normalize_or_zero();
    let side = axis.cross(Vec3::Z).normalize_or_zero();
    let side = if side.length_squared() < 1e-4 {
        Vec3::X
    } else {
        side
    };
    let point = |t: f32| base + axis * (length * t) - Vec3::Z * (sag * t * t);
    let across = |t: f32| {
        let tangent = (axis * length - Vec3::Z * (2.0 * sag * t)).normalize_or_zero();
        if roll < 0.5 {
            side
        } else {
            side.cross(tangent).normalize_or_zero()
        }
    };
    for part in 0..2 {
        let a = part as f32 * 0.5;
        let b = a + 0.5;
        let lo = point(a);
        let hi = point(b);
        let wa = across(a) * (width * 0.5);
        let wb = across(b) * (width * 0.5);
        let normal = (Vec3::Z + axis * 0.3).normalize();
        let v_a = uv[3] + (uv[1] - uv[3]) * a;
        let v_b = uv[3] + (uv[1] - uv[3]) * b;
        quad(
            mesh,
            [lo - wa, lo + wa, hi + wb, hi - wb],
            [normal; 4],
            [uv[0], v_b, uv[2], v_a],
        );
    }
}

/// A leaf clump at `at`: three cards, two upright across each other at a random turn and a horizontal one, each
/// `size` wide. The normals point away from `crown`, so the clump shades as part of a round crown.
fn clump(mesh: &mut Mesh, at: Vec3, size: f32, uv: [f32; 4], crown: Vec3, rng: &mut Rng) {
    let yaw = rng.next() * std::f32::consts::PI;
    let (s, c) = yaw.sin_cos();
    let ex = Vec3::new(c, s, 0.0) * (size / 2.0);
    let ey = Vec3::new(-s, c, 0.0) * (size / 2.0);
    let ez = Vec3::Z * (size / 2.0);
    let sets = [
        [-ex - ez, ex - ez, ex + ez, -ex + ez],
        [-ey - ez, ey - ez, ey + ez, -ey + ez],
        [-ex - ey, ex - ey, ex + ey, -ex + ey],
    ];
    for corners in sets {
        let corners = corners.map(|p| p + at);
        let normals = corners.map(|p| (p - crown) + Vec3::Z * size * 0.5);
        quad(mesh, corners, normals, uv);
    }
}

/// A tube along `pts` with a radius at each, `sides` around, the bark's u once around and its v by length.
fn tube(mesh: &mut Mesh, pts: &[Vec3], radii: &[f32], sides: usize) {
    if pts.len() < 2 {
        return;
    }
    let axis = (pts[pts.len() - 1] - pts[0]).normalize_or_zero();
    let reference = if axis.z.abs() < 0.9 { Vec3::Z } else { Vec3::X };
    let e1 = axis.cross(reference).normalize_or_zero();
    let e2 = axis.cross(e1).normalize_or_zero();
    let circumference = std::f32::consts::TAU * radii[0].max(1e-3);
    let start = mesh.vertices.len();
    let mut along = 0.0;
    for (i, (&p, &r)) in pts.iter().zip(radii).enumerate() {
        if i > 0 {
            along += (p - pts[i - 1]).length();
        }
        for k in 0..=sides {
            let a = std::f32::consts::TAU * k as f32 / sides as f32;
            let n = e1 * a.cos() + e2 * a.sin();
            mesh.vertices.push(vertex(
                p + n * r,
                n,
                [k as f32 / sides as f32, along / circumference * 0.5],
            ));
        }
    }
    let row = sides + 1;
    for i in 0..pts.len() - 1 {
        for k in 0..sides {
            let a = (start + i * row + k) as u16;
            let b = a + 1;
            let c = a + row as u16;
            let d = c + 1;
            for order in [[a, b, d, a, d, c], [a, d, b, a, c, d]] {
                mesh.indices.extend(order);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use render::speedtree::SptLevel;

    fn level(first: f32, last: f32, count: f32, angle: f32) -> SptLevel {
        SptLevel {
            length_segments: 25,
            cross_segments: 20,
            first,
            last,
            count: Some(count),
            angle,
            length_scale: None,
            length_knots: Vec::new(),
        }
    }

    fn model(leaves: bool, fronds: bool) -> SptFile {
        SptFile {
            textures: Vec::new(),
            splines: 0,
            size: Some(35.0),
            size_variance: None,
            lod_limits: None,
            leaves,
            fronds,
            levels: vec![level(0.05, 0.57, 150.0, 40.0), level(0.0, 1.0, 15.0, 53.0)],
            leaf_rects: vec![[0.5, 0.0, 1.0, 0.25], [0.5, 0.25, 1.0, 0.5]],
            frond_rects: vec![[0.0, 0.0, 0.5, 0.5]],
            billboard_rects: vec![],
        }
    }

    fn check(m: &Mesh, height: f32) {
        assert!(m.vertices.len() < 65_536);
        assert!(m.indices.iter().all(|&i| (i as usize) < m.vertices.len()));
        assert_eq!(m.indices.len() % 3, 0);
        for v in &m.vertices {
            assert!(v.position.iter().all(|c| c.is_finite()));
            assert!(v.position[2] > -0.5 * height && v.position[2] < 1.5 * height);
        }
    }

    #[test]
    fn explicit_zero_branch_count_keeps_only_the_trunk() {
        let mut spt = model(false, false);
        spt.levels[0].count = Some(0.0);
        let no_branches = generate(&spt, Kind::Tree, 25.0, (1024, 1024), 1);
        assert!(no_branches.foliage.vertices.is_empty());
        assert!(!no_branches.bark.vertices.is_empty());
        let trunk_vertices = no_branches.bark.vertices.len();

        spt.levels[0].count = None;
        let missing = generate(&spt, Kind::Tree, 25.0, (1024, 1024), 1);
        assert!(missing.bark.vertices.len() > trunk_vertices);
        spt.levels[0].count = Some(10.0);
        let positive = generate(&spt, Kind::Tree, 25.0, (1024, 1024), 1);
        assert!(positive.bark.vertices.len() > trunk_vertices);
    }

    #[test]
    fn a_broadleaf_tree_has_bark_and_leaf_cards_inside_its_atlas() {
        let g = generate(&model(true, false), Kind::Tree, 35.0, (1024, 2048), 7);
        assert!(!g.bark.vertices.is_empty() && !g.foliage.vertices.is_empty());
        check(&g.bark, 35.0);
        check(&g.foliage, 35.0);
        // The leaf cards sample the two leaf rectangles only (v from the top: 0.5 to 1.0 and 0.75 to 1.0)
        assert!(g
            .foliage
            .vertices
            .iter()
            .all(|v| (0.5..=1.0).contains(&v.uv0[0]) && (0.5..=1.0).contains(&v.uv0[1])));
        // The trunk reaches the top and the crown spreads wider than the trunk
        let top = g
            .bark
            .vertices
            .iter()
            .map(|v| v.position[2])
            .fold(0.0, f32::max);
        assert!((top - 35.0).abs() < 0.1);
        let reach = g
            .foliage
            .vertices
            .iter()
            .map(|v| v.position[0].hypot(v.position[1]))
            .fold(0.0, f32::max);
        assert!(reach > 5.0);
    }

    #[test]
    fn mixed_pine_uses_both_frond_and_needle_rectangles() {
        let mut spt = model(true, true);
        spt.textures = vec!["LV_m_pine1.tga".into(), "FR_m_pine1.tga".into()];
        spt.leaf_rects = vec![[0.5, 0.0, 1.0, 0.5]];
        spt.frond_rects = vec![[0.0, 0.0, 0.5, 0.5]];
        spt.levels = vec![
            level(0.3, 0.9, 24.0, 0.0),
            level(0.0, 1.0, 0.0, 0.0),
            level(0.0, 1.0, 0.0, 0.0),
        ];
        spt.levels[2].length_scale = Some([0.004, 0.04]);
        let g = generate(&spt, Kind::Tree, 50.0, (1024, 1024), 1);
        assert!(g.foliage.vertices.iter().any(|v| v.uv0[0] == 0.0));
        assert!(g.foliage.vertices.iter().any(|v| v.uv0[0] == 1.0));
        assert!(g.bark.vertices.len() + g.foliage.vertices.len() < 3000);
    }

    #[test]
    fn drooping_frond_preserves_the_full_texture_and_bends_down() {
        let mut mesh = Mesh::default();
        drooping_frond(
            &mut mesh,
            Vec3::ZERO,
            Vec3::X,
            10.0,
            2.0,
            8.0,
            0.0,
            [0.2, 0.1, 0.7, 0.9],
        );
        assert_eq!(mesh.vertices.len(), 8);
        assert!((mesh.vertices[6].position[2] + 8.0).abs() < 1e-5);
        assert!((mesh.vertices[0].uv0[1] - 0.9).abs() < 1e-5);
        assert!((mesh.vertices[6].uv0[1] - 0.1).abs() < 1e-5);
    }

    #[test]
    fn shipped_length_knots_control_the_taper() {
        let knots = [[0.0, 0.606195], [1.0, 0.000782381]];
        assert!((curve_value(&knots, 0.5).unwrap() - 0.3034887).abs() < 1e-5);
        assert_eq!(curve_value(&[], 0.5), None);
    }

    #[test]
    fn a_conifer_has_frond_cards_starting_at_its_branches() {
        let mut spt = model(false, true);
        spt.levels = vec![level(0.48, 0.96, 120.0, 0.0), level(0.0, 0.06, 0.0, 0.0)];
        let g = generate(&spt, Kind::Tree, 50.0, (1024, 2048), 3);
        check(&g.bark, 50.0);
        check(&g.foliage, 50.0);
        // The card bases remain at the authored branch positions even though
        // their tips may hang below the first branch. Two rolls, two segments.
        let branch_vertices = &g.foliage.vertices[..g.foliage.vertices.len() - 8];
        for branch in branch_vertices.chunks_exact(16) {
            let base_z = (branch[0].position[2] + branch[1].position[2]) * 0.5;
            assert!(base_z >= 50.0 * 0.48, "branch base at {base_z}");
        }
        // The frond rectangle is 0 to 0.5 across and the lower half of the map, v from the top 0.5 to 1.0
        assert!(g
            .foliage
            .vertices
            .iter()
            .all(|v| v.uv0[0] <= 0.5 && v.uv0[1] >= 0.5));
    }

    #[test]
    fn repeated_frond_rectangle_does_not_enable_the_named_dead_twig() {
        let mut spt = model(false, true);
        spt.textures = vec!["FR_f_Redwood.tga".into(), "FR_f_dead.tga".into()];
        spt.frond_rects = vec![[0.0, 0.0, 0.5, 0.5], [0.5, 0.0, 1.0, 0.5], [0.0, 0.0, 0.5, 0.5]];
        let g = generate(&spt, Kind::Tree, 35.0, (1024, 2048), 7);
        assert!(!g.foliage.vertices.is_empty());
        assert!(g.foliage.vertices.iter().all(|v| v.uv0[0] <= 0.5));
    }

    #[test]
    fn a_tree_named_ground_frond_uses_secondary_branch_length() {
        let mut spt = model(false, true);
        spt.size = Some(20.0);
        spt.levels.push(level(0.0, 1.0, 10.0, 10.0));
        spt.levels[0].length_scale = Some([0.01, 0.01]);
        spt.levels[1].length_scale = Some([0.45, 0.45]);
        spt.levels[2].length_scale = Some([0.09, 0.11]);
        let plant = generate(&spt, Kind::Tree, 20.0, (128, 2048), 1);
        assert!(plant.bark.vertices.is_empty());
        assert!(!plant.foliage.vertices.is_empty());
        for triangle in plant.foliage.indices.chunks_exact(3) {
            let point = |i: usize| Vec3::from(plant.foliage.vertices[triangle[i] as usize].position);
            assert!(point(0).distance(point(1)) < 1.4);
            assert!(point(1).distance(point(2)) < 1.4);
            assert!(point(2).distance(point(0)) < 1.4);
        }
        assert!(plant.foliage.vertices.iter().all(|v| v.position[2] < 1.5));
    }

    #[test]
    fn a_fern_is_fronds_from_the_ground_and_grass_is_blades_of_a_frond_rectangle() {
        let mut spt = model(false, true);
        spt.frond_rects = vec![[0.273, 0.5, 0.523, 1.0]];
        let g = generate(&spt, Kind::Bush, 8.0, (1024, 2048), 1);
        assert!(g.bark.vertices.is_empty() && g.foliage.vertices.len() == 32);
        assert!(g.foliage.vertices.iter().all(|v| v.position[2] > -0.01));
        // Grass: three blades of the same rectangle, from the ground; none without a frond rectangle
        let grass = generate(&spt, Kind::Grass, 1.8, (1024, 2048), 1);
        assert!(grass.bark.vertices.is_empty() && grass.foliage.vertices.len() == 12);
        assert!(grass.foliage.vertices.iter().all(|v| v.position[2] > -0.01));
        spt.frond_rects.clear();
        assert!(generate(&spt, Kind::Grass, 1.8, (1024, 2048), 1).is_empty());
    }

    #[test]
    fn a_model_without_images_is_bare_branches() {
        let g = generate(&model(false, false), Kind::Tree, 35.0, (1024, 2048), 5);
        assert!(g.foliage.vertices.is_empty() && !g.bark.vertices.is_empty());
    }

    #[test]
    fn the_vertex_budget_of_a_tree_stays_small() {
        // The forests have thousands of instances: a tree must stay in the hundreds of vertices
        let g = generate(&model(true, false), Kind::Tree, 35.0, (1024, 2048), 9);
        assert!(g.bark.vertices.len() + g.foliage.vertices.len() < 1500);
    }
}
