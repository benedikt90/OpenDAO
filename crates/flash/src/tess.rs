//! Shape tessellation: parsed GFx shapes and glyphs into triangles. A port of
//! `src/graphics/aurora/flash/tessellator.cpp`, without a third-party library.
//!
//! Fills: every edge has a fill style on its left and on its right. An edge whose two sides have
//! different fills is a boundary of both of them, so it is collected per fill style. Per fill, the
//! boundaries are split at all intersections (planarization), and the plane is cut into vertical
//! slabs at every vertex x. Within a slab, the boundaries crossing it are sorted by height, and the
//! even-odd rule pairs them into inside intervals, each a trapezoid of two triangles. No closed
//! loops are needed, so holes, touching rings and self-intersections need no special cases.
//!
//! Lines: every polyline of a line style is expanded into a quad per segment, plus a join at each
//! interior vertex and a cap at each open end.
//!
//! Units: vertices are in twips, in shape space. The caller applies the placement transform.
//! Texture coordinates: gradient fills get coordinates in the gradient square, -1..1 on both axes
//! (so a linear gradient runs along x, and a radial one has its radius at length 1). Bitmap fills
//! get pixel coordinates of the bitmap, to be divided by its size. Solid fills get (0, 0).

use std::collections::{BTreeMap, HashMap};
use std::ops::{Add, Mul, Neg, Sub};
use std::rc::Rc;

use crate::gfx::{
    BitmapFill, Character, FillStyle, Glyph, Gradient, LineStyle, Matrix, Movie, Shape,
    ShapeRecord, CAP_ROUND, CAP_SQUARE, JOIN_MITER, JOIN_ROUND,
};

/// The default maximum distance, in twips, a flattened curve may deviate from the curve.
pub const DEFAULT_CURVE_TOLERANCE: f64 = 0.25;

/// Points closer than this (in twips) are the same point.
const POINT_EPSILON: f64 = 1e-6;
/// Lines are never thinner than one pixel (20 twips). Width 0 is a hairline.
const MIN_STROKE_WIDTH: f64 = 20.0;
/// Gradient matrices map the square -16384..16384 (twips) into shape space.
const GRADIENT_HALF_SIZE: f64 = 16384.0;
/// The color of glyph outlines. Their real color is the text color, which the renderer applies.
const GLYPH_COLOR: [u8; 4] = [255, 255, 255, 255];

/// What a batch is painted with.
#[derive(Debug, Clone, PartialEq)]
pub enum FillKind {
    Solid([u8; 4]),
    LinearGradient(Gradient),
    RadialGradient(Gradient),
    FocalRadialGradient(Gradient),
    Bitmap(BitmapFill),
}

/// The triangles drawn with one style. Fill batches have `is_line == false`; `style` is then a
/// 1-based fill style index. Line batches have `is_line == true`, and `style` is a 1-based line
/// style index.
#[derive(Debug, Clone, PartialEq)]
pub struct Batch {
    pub style: u32,
    pub is_line: bool,
    pub fill: FillKind,
    /// Vertices in twips, shape space.
    pub vertices: Vec<[f32; 2]>,
    /// One per vertex, see the module documentation.
    pub uvs: Vec<[f32; 2]>,
    /// A triangle list: each group of three indices is one triangle.
    pub indices: Vec<u32>,
}

/// The triangles of a shape, grouped by the style they are drawn with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TessellatedShape {
    pub batches: Vec<Batch>,
}

/// Tessellate a shape with [`DEFAULT_CURVE_TOLERANCE`]. Fills use the even-odd rule, whatever the
/// winding rule flag says.
pub fn tessellate(shape: &Shape) -> TessellatedShape {
    tessellate_with_tolerance(shape, DEFAULT_CURVE_TOLERANCE)
}

/// Tessellate a shape. `curve_tolerance` is the maximum deviation of a flattened curve, in twips.
pub fn tessellate_with_tolerance(shape: &Shape, curve_tolerance: f64) -> TessellatedShape {
    build(
        &shape.shape_records,
        0,
        curve_tolerance,
        Some(&shape.fill_styles),
        Some(&shape.line_styles),
    )
}

/// Tessellate a font glyph. Glyphs have no style arrays. Their outline is filled with fill style 1
/// unless the first style change selects a fill, and it has no lines.
pub fn tessellate_glyph(glyph: &Glyph) -> TessellatedShape {
    tessellate_glyph_with_tolerance(glyph, DEFAULT_CURVE_TOLERANCE)
}

/// Tessellate a font glyph with a given curve tolerance, in glyph units.
pub fn tessellate_glyph_with_tolerance(glyph: &Glyph, curve_tolerance: f64) -> TessellatedShape {
    let selects_fill = glyph.shape_records.iter().any(|r| match r {
        ShapeRecord::StyleChange(sc) => sc.fill_style0.is_some() || sc.fill_style1.is_some(),
        _ => false,
    });
    build(
        &glyph.shape_records,
        if selects_fill { 0 } else { 1 },
        curve_tolerance,
        None,
        None,
    )
}

/// The on-screen tolerance of flattened curves, in stage pixels. A shape is tessellated with this
/// divided by its scale on screen, so a small shape is flattened more coarsely than a large one.
pub const CURVE_TOLERANCE_PX: f64 = 0.25;

/// Tolerances are quantized to this many steps per octave (a factor of 2), so that similar
/// tolerances share one cached tessellation.
const TOLERANCE_STEPS_PER_OCTAVE: f64 = 8.0;
/// The bucket of a tolerance of 1.0. Buckets below zero are clamped to the smallest one.
const TOLERANCE_BUCKET_ONE: i32 = 1024;

/// The cache bucket of a curve tolerance.
fn tolerance_bucket(tolerance: f64) -> u32 {
    let steps = (tolerance.max(1e-9).log2() * TOLERANCE_STEPS_PER_OCTAVE).round() as i32;
    (steps + TOLERANCE_BUCKET_ONE).clamp(0, 4 * TOLERANCE_BUCKET_ONE) as u32
}

/// The tolerance a bucket stands for. Every tessellation of a bucket uses this value, so cached
/// results are the same no matter which tolerance asked first.
fn bucket_tolerance(bucket: u32) -> f64 {
    let steps = bucket as i32 - TOLERANCE_BUCKET_ONE;
    (f64::from(steps) / TOLERANCE_STEPS_PER_OCTAVE).exp2()
}

/// Cache of tessellated shapes and glyphs, keyed by character and quantized curve tolerance.
/// Tessellating is the costly part of drawing a movie, and a movie draws the same shapes and
/// glyphs every frame.
#[derive(Default)]
pub struct TessCache {
    shapes: HashMap<(u16, u32), Rc<TessellatedShape>>,
    /// By font id, character code and tolerance bucket. None caches a code the font lacks.
    glyphs: HashMap<(u16, u16, u32), Option<Rc<TessellatedShape>>>,
    /// Glyph index by character code, per font.
    glyph_index: HashMap<u16, HashMap<u16, usize>>,
}

impl TessCache {
    /// The tessellation of a shape character, with a curve tolerance in twips. None if the
    /// character is not a shape.
    pub fn shape(
        &mut self,
        movie: &Movie,
        id: u16,
        tolerance: f64,
    ) -> Option<Rc<TessellatedShape>> {
        let bucket = tolerance_bucket(tolerance);
        if let Some(mesh) = self.shapes.get(&(id, bucket)) {
            return Some(Rc::clone(mesh));
        }
        let Some(Character::Shape(shape)) = movie.characters.get(&id) else {
            return None;
        };
        let mesh = Rc::new(tessellate_with_tolerance(shape, bucket_tolerance(bucket)));
        self.shapes.insert((id, bucket), Rc::clone(&mesh));
        Some(mesh)
    }

    /// The tessellation of a glyph of a font, with a curve tolerance in glyph units. None if the
    /// font has no glyph for the code, or the character is not a font.
    pub fn glyph(
        &mut self,
        movie: &Movie,
        font: u16,
        code: u16,
        tolerance: f64,
    ) -> Option<Rc<TessellatedShape>> {
        let bucket = tolerance_bucket(tolerance);
        if let Some(mesh) = self.glyphs.get(&(font, code, bucket)) {
            return mesh.clone();
        }
        let Some(Character::Font(f)) = movie.characters.get(&font) else {
            return None;
        };
        let index = self.glyph_index.entry(font).or_insert_with(|| {
            let mut index = HashMap::new();
            for (i, glyph) in f.glyphs.iter().enumerate() {
                index.entry(glyph.code).or_insert(i);
            }
            index
        });
        let mesh = index.get(&code).map(|&i| {
            Rc::new(tessellate_glyph_with_tolerance(
                &f.glyphs[i],
                bucket_tolerance(bucket),
            ))
        });
        self.glyphs.insert((font, code, bucket), mesh.clone());
        mesh
    }

    /// The number of cached tessellations.
    pub fn len(&self) -> usize {
        self.shapes.len() + self.glyphs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A vertex of the nine-slice warp: its position and its texture coordinates.
#[derive(Clone, Copy)]
struct SliceVertex {
    p: [f64; 2],
    uv: [f64; 2],
}

/// Cut triangles along the line `p[axis] == cut`: a triangle that has points strictly on both sides becomes
/// three, one of them on its own side of the line.
fn split_at(triangles: Vec<[SliceVertex; 3]>, axis: usize, cut: f64) -> Vec<[SliceVertex; 3]> {
    let mut out = Vec::with_capacity(triangles.len());
    for tri in triangles {
        let d = tri.map(|v| v.p[axis] - cut);
        let crosses = d.iter().any(|&x| x > POINT_EPSILON) && d.iter().any(|&x| x < -POINT_EPSILON);
        if !crosses {
            out.push(tri);
            continue;
        }
        // The vertex that is alone on its side (zero counts as the not-positive side), then the other two
        let side = d.map(|x| x > 0.0);
        let lone = (0..3)
            .find(|&i| side[i] != side[(i + 1) % 3] && side[i] != side[(i + 2) % 3])
            .unwrap_or(0);
        let (o, p, q) = (tri[lone], tri[(lone + 1) % 3], tri[(lone + 2) % 3]);
        let (dop, doq) = (d[lone] - d[(lone + 1) % 3], d[lone] - d[(lone + 2) % 3]);
        let lerp = |to: SliceVertex, t: f64| SliceVertex {
            p: [
                o.p[0] + (to.p[0] - o.p[0]) * t,
                o.p[1] + (to.p[1] - o.p[1]) * t,
            ],
            uv: [
                o.uv[0] + (to.uv[0] - o.uv[0]) * t,
                o.uv[1] + (to.uv[1] - o.uv[1]) * t,
            ],
        };
        let m1 = lerp(p, d[lone] / dop);
        let m2 = lerp(q, d[lone] / doq);
        out.extend([[o, m1, m2], [m1, p, q], [m1, q, m2]]);
    }
    out
}

/// The nine-slice warp (`DefineScalingGrid`): a coordinate inside the grid `lo..hi` stretches by `scale`, the
/// parts outside it keep their size and move with the edges.
fn slice_axis(x: f64, lo: f64, hi: f64, scale: f64) -> f64 {
    if x <= lo {
        x
    } else if x <= hi {
        lo + (x - lo) * scale
    } else {
        lo + (hi - lo) * scale + (x - hi)
    }
}

/// A shape drawn inside a sprite that is scaled and has a scaling grid: Flash stretches only the grid's
/// middle, so the corners and edges (the soft border of a tooltip box, a panel's frame) keep their size. `to_local`
/// maps the shape's twips to the sprite's own space (a, b, c, d, tx, ty), `grid` is the grid in that space
/// (x0, y0, x1, y1) and `scale` the sprite's scale. Triangles are cut along the grid's lines, then each vertex is
/// warped, so the result is in the sprite's space after the scale, to be drawn with the sprite's translation only.
pub fn nine_slice(
    shape: &TessellatedShape,
    to_local: [f32; 6],
    grid: [f32; 4],
    scale: [f32; 2],
) -> TessellatedShape {
    let [a, b, c, d, tx, ty] = to_local.map(f64::from);
    let grid = grid.map(f64::from);
    let scale = scale.map(f64::from);
    let batches = shape
        .batches
        .iter()
        .map(|batch| {
            let mut triangles: Vec<[SliceVertex; 3]> = batch
                .indices
                .as_chunks::<3>()
                .0
                .iter()
                .map(|tri| {
                    std::array::from_fn(|k| {
                        let i = tri[k] as usize;
                        let [x, y] = batch.vertices[i].map(f64::from);
                        SliceVertex {
                            p: [a * x + c * y + tx, b * x + d * y + ty],
                            uv: batch.uvs[i].map(f64::from),
                        }
                    })
                })
                .collect();
            for (axis, cuts) in [(0, [grid[0], grid[2]]), (1, [grid[1], grid[3]])] {
                for cut in cuts {
                    triangles = split_at(triangles, axis, cut);
                }
            }
            let mut out = Batch {
                vertices: Vec::with_capacity(triangles.len() * 3),
                uvs: Vec::with_capacity(triangles.len() * 3),
                indices: Vec::with_capacity(triangles.len() * 3),
                ..batch.clone()
            };
            for v in triangles.iter().flatten() {
                out.indices.push(out.vertices.len() as u32);
                out.vertices.push([
                    slice_axis(v.p[0], grid[0], grid[2], scale[0]) as f32,
                    slice_axis(v.p[1], grid[1], grid[3], scale[1]) as f32,
                ]);
                out.uvs.push(v.uv.map(|x| x as f32));
            }
            out
        })
        .collect();
    TessellatedShape { batches }
}

// ---------------------------------------------------------------------------------------------
// Geometry helpers
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
struct P {
    x: f64,
    y: f64,
}

impl P {
    const fn new(x: f64, y: f64) -> P {
        P { x, y }
    }

    fn dot(self, o: P) -> f64 {
        self.x * o.x + self.y * o.y
    }

    fn cross(self, o: P) -> f64 {
        self.x * o.y - self.y * o.x
    }

    fn len(self) -> f64 {
        self.dot(self).sqrt()
    }

    fn normalized(self) -> P {
        self * (1.0 / self.len())
    }

    /// The left normal of a direction.
    fn normal(self) -> P {
        P::new(-self.y, self.x)
    }
}

impl Add for P {
    type Output = P;
    fn add(self, o: P) -> P {
        P::new(self.x + o.x, self.y + o.y)
    }
}

impl Sub for P {
    type Output = P;
    fn sub(self, o: P) -> P {
        P::new(self.x - o.x, self.y - o.y)
    }
}

impl Mul<f64> for P {
    type Output = P;
    fn mul(self, k: f64) -> P {
        P::new(self.x * k, self.y * k)
    }
}

impl Mul<P> for f64 {
    type Output = P;
    fn mul(self, p: P) -> P {
        p * self
    }
}

impl Neg for P {
    type Output = P;
    fn neg(self) -> P {
        P::new(-self.x, -self.y)
    }
}

/// A boundary segment, stored left to right when planarized.
#[derive(Debug, Clone, Copy)]
struct Seg {
    a: P,
    b: P,
}

impl Seg {
    fn min_x(&self) -> f64 {
        self.a.x.min(self.b.x)
    }
    fn max_x(&self) -> f64 {
        self.a.x.max(self.b.x)
    }
    fn min_y(&self) -> f64 {
        self.a.y.min(self.b.y)
    }
    fn max_y(&self) -> f64 {
        self.a.y.max(self.b.y)
    }
}

/// The height of a non-vertical segment at x.
fn height_at(s: &Seg, x: f64) -> f64 {
    s.a.y + (x - s.a.x) * (s.b.y - s.a.y) / (s.b.x - s.a.x)
}

/// The position along `s` of point `p`, if `p` lies on `s` away from its ends.
fn point_on_segment(p: P, s: &Seg) -> Option<f64> {
    let r = s.b - s.a;
    let length2 = r.dot(r);
    if length2 <= 0.0 {
        return None;
    }
    let t = (p - s.a).dot(r) / length2;
    if t <= 1e-9 || t >= 1.0 - 1e-9 {
        return None;
    }
    ((p - (s.a + r * t)).len() <= POINT_EPSILON).then_some(t)
}

/// An affine map, used to invert gradient and bitmap matrices for texture coordinates.
#[derive(Debug, Clone, Copy)]
struct Affine {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}

impl Affine {
    fn from_matrix(m: &Matrix) -> Affine {
        Affine {
            a: f64::from(m.a),
            b: f64::from(m.b),
            c: f64::from(m.c),
            d: f64::from(m.d),
            tx: f64::from(m.tx),
            ty: f64::from(m.ty),
        }
    }

    fn inverse(&self) -> Option<Affine> {
        let det = self.a * self.d - self.b * self.c;
        if det.abs() < 1e-12 {
            return None;
        }
        let (a, b, c, d) = (self.d / det, -self.b / det, -self.c / det, self.a / det);
        Some(Affine {
            a,
            b,
            c,
            d,
            tx: -(a * self.tx + c * self.ty),
            ty: -(b * self.tx + d * self.ty),
        })
    }

    fn apply(&self, p: P) -> P {
        P::new(
            self.a * p.x + self.c * p.y + self.tx,
            self.b * p.x + self.d * p.y + self.ty,
        )
    }
}

// ---------------------------------------------------------------------------------------------
// Output buffers
// ---------------------------------------------------------------------------------------------

/// A batch under construction, in f64 until it is finished.
#[derive(Default)]
struct RawBatch {
    points: Vec<P>,
    indices: Vec<u32>,
}

impl RawBatch {
    fn next_index(&self) -> u32 {
        self.points.len() as u32
    }

    fn triangle(&mut self, a: P, b: P, c: P) {
        let base = self.next_index();
        self.points.extend([a, b, c]);
        self.indices.extend([base, base + 1, base + 2]);
    }

    /// A quad with its corners in ring order.
    fn quad(&mut self, a: P, b: P, c: P, d: P) {
        let base = self.next_index();
        self.points.extend([a, b, c, d]);
        self.indices
            .extend([base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    /// A circular sector around `center`.
    fn fan(&mut self, center: P, start: f64, sweep: f64, radius: f64) {
        let steps = ((sweep.abs() / (std::f64::consts::PI / 8.0)).ceil() as u32).max(1);
        let base = self.next_index();
        self.points.push(center);
        for k in 0..=steps {
            let angle = start + sweep * f64::from(k) / f64::from(steps);
            self.points
                .push(center + P::new(angle.cos(), angle.sin()) * radius);
        }
        for k in 0..steps {
            self.indices.extend([base, base + 1 + k, base + 2 + k]);
        }
    }
}

fn finish(raw: RawBatch, style: u32, is_line: bool, fill: FillKind) -> Batch {
    let inverse = match &fill {
        FillKind::LinearGradient(g)
        | FillKind::RadialGradient(g)
        | FillKind::FocalRadialGradient(g) => Affine::from_matrix(&g.matrix).inverse(),
        FillKind::Bitmap(b) => Affine::from_matrix(&b.matrix).inverse(),
        FillKind::Solid(_) => None,
    };
    let is_gradient = matches!(
        fill,
        FillKind::LinearGradient(_)
            | FillKind::RadialGradient(_)
            | FillKind::FocalRadialGradient(_)
    );

    let uvs = raw
        .points
        .iter()
        .map(|&p| match inverse {
            Some(inv) => {
                let uv = inv.apply(p);
                if is_gradient {
                    [
                        (uv.x / GRADIENT_HALF_SIZE) as f32,
                        (uv.y / GRADIENT_HALF_SIZE) as f32,
                    ]
                } else {
                    [uv.x as f32, uv.y as f32]
                }
            }
            None => [0.0, 0.0],
        })
        .collect();
    let vertices = raw
        .points
        .iter()
        .map(|p| [p.x as f32, p.y as f32])
        .collect();

    Batch {
        style,
        is_line,
        fill,
        vertices,
        uvs,
        indices: raw.indices,
    }
}

fn fill_kind(style: &FillStyle) -> FillKind {
    match style {
        FillStyle::Solid(color) => FillKind::Solid(*color),
        FillStyle::LinearGradient(g) => FillKind::LinearGradient(g.clone()),
        FillStyle::RadialGradient(g) => FillKind::RadialGradient(g.clone()),
        FillStyle::FocalRadialGradient(g) => FillKind::FocalRadialGradient(g.clone()),
        FillStyle::Bitmap(b) => FillKind::Bitmap(b.clone()),
    }
}

// ---------------------------------------------------------------------------------------------
// Edge collection
// ---------------------------------------------------------------------------------------------

struct Polyline {
    line: u32,
    points: Vec<P>,
}

#[derive(Default)]
struct Collector {
    /// Boundary segments of each fill style, by 1-based index.
    fill_edges: BTreeMap<u32, Vec<Seg>>,
    /// The stroked paths of all line styles.
    strokes: Vec<Polyline>,
}

/// Flatten a quadratic Bezier curve, appending its points after p0 up to and including p1.
fn flatten_quadratic(p0: P, c: P, p1: P, tolerance: f64, out: &mut Vec<P>) {
    // The second derivative is constant, which bounds the error of n chords
    let d = p0 - c * 2.0 + p1;
    let steps = (d.len() / (4.0 * tolerance))
        .sqrt()
        .ceil()
        .clamp(1.0, 256.0) as u32;
    for i in 1..=steps {
        if i == steps {
            out.push(p1);
        } else {
            let t = f64::from(i) / f64::from(steps);
            let u = 1.0 - t;
            out.push(p0 * (u * u) + c * (2.0 * u * t) + p1 * (t * t));
        }
    }
}

fn add_fill_edge(collector: &mut Collector, p: P, q: P, fill0: u32, fill1: u32) {
    // The same fill on both sides (or none) is not a boundary
    if fill0 == fill1 {
        return;
    }
    for fill in [fill0, fill1] {
        if fill != 0 {
            collector
                .fill_edges
                .entry(fill)
                .or_default()
                .push(Seg { a: p, b: q });
        }
    }
}

fn add_stroke(collector: &mut Collector, line: u32, p: P, q: P) {
    if line == 0 || p == q {
        return;
    }
    if let Some(last) = collector.strokes.last_mut() {
        if last.line == line && last.points.last() == Some(&p) {
            last.points.push(q);
            return;
        }
    }
    collector.strokes.push(Polyline {
        line,
        points: vec![p, q],
    });
}

/// Walk the records of a shape, collecting its edges.
fn walk(records: &[ShapeRecord], initial_fill1: u32, tolerance: f64, collector: &mut Collector) {
    let mut pen = P::new(0.0, 0.0);
    let (mut fill0, mut fill1, mut line) = (0u32, initial_fill1, 0u32);
    let mut path: Vec<P> = Vec::new();

    for record in records {
        if let ShapeRecord::StyleChange(sc) = record {
            if let Some((x, y)) = sc.move_to {
                pen = P::new(f64::from(x), f64::from(y));
            }
            if let Some(f) = sc.fill_style0 {
                fill0 = f;
            }
            if let Some(f) = sc.fill_style1 {
                fill1 = f;
            }
            if let Some(l) = sc.line_style {
                line = l;
            }
            continue;
        }

        path.clear();
        path.push(pen);
        match *record {
            ShapeRecord::StraightEdge { dx, dy } => {
                path.push(pen + P::new(f64::from(dx), f64::from(dy)));
            }
            ShapeRecord::CurvedEdge {
                control_dx,
                control_dy,
                anchor_dx,
                anchor_dy,
            } => {
                // The control point is relative to the pen, the anchor to the control point
                let control = pen + P::new(f64::from(control_dx), f64::from(control_dy));
                let anchor = control + P::new(f64::from(anchor_dx), f64::from(anchor_dy));
                flatten_quadratic(pen, control, anchor, tolerance, &mut path);
            }
            ShapeRecord::StyleChange(_) => continue,
        }

        for pair in path.windows(2) {
            add_fill_edge(collector, pair[0], pair[1], fill0, fill1);
            add_stroke(collector, line, pair[0], pair[1]);
        }
        pen = *path.last().expect("path has at least the pen");
    }
}

// ---------------------------------------------------------------------------------------------
// Fills
// ---------------------------------------------------------------------------------------------

/// Split all segments at their mutual intersections and at the vertices lying on them.
fn planarize(input: &[Seg]) -> Vec<Seg> {
    let count = input.len();
    let mut splits: Vec<Vec<f64>> = vec![Vec::new(); count];

    for i in 0..count {
        let s = input[i];
        for j in (i + 1)..count {
            let t = input[j];
            if s.max_x() < t.min_x() - POINT_EPSILON
                || t.max_x() < s.min_x() - POINT_EPSILON
                || s.max_y() < t.min_y() - POINT_EPSILON
                || t.max_y() < s.min_y() - POINT_EPSILON
            {
                continue;
            }

            let r = s.b - s.a;
            let q = t.b - t.a;
            let denom = r.cross(q);
            if denom.abs() > 1e-12 * r.len() * q.len() {
                let qp = t.a - s.a;
                let u = qp.cross(q) / denom;
                let v = qp.cross(r) / denom;
                if u > 1e-9 && u < 1.0 - 1e-9 && v > 1e-9 && v < 1.0 - 1e-9 {
                    splits[i].push(u);
                    splits[j].push(v);
                }
            }

            // Vertices lying on the other segment: T-junctions and collinear overlaps
            if let Some(u) = point_on_segment(t.a, &s) {
                splits[i].push(u);
            }
            if let Some(u) = point_on_segment(t.b, &s) {
                splits[i].push(u);
            }
            if let Some(u) = point_on_segment(s.a, &t) {
                splits[j].push(u);
            }
            if let Some(u) = point_on_segment(s.b, &t) {
                splits[j].push(u);
            }
        }
    }

    let mut result = Vec::new();
    for (i, s) in input.iter().enumerate() {
        let r = s.b - s.a;
        let mut ts = std::mem::take(&mut splits[i]);
        ts.sort_by(f64::total_cmp);

        let mut previous = s.a;
        for k in 0..=ts.len() {
            let next = if k < ts.len() { s.a + r * ts[k] } else { s.b };
            if (next - previous).len() > POINT_EPSILON {
                // Store left to right, which the slab sweep depends on
                if next.x < previous.x {
                    result.push(Seg {
                        a: next,
                        b: previous,
                    });
                } else {
                    result.push(Seg {
                        a: previous,
                        b: next,
                    });
                }
                previous = next;
            }
        }
    }
    result
}

/// Triangulate the even-odd region bounded by planarized segments.
fn triangulate_even_odd(segments: &[Seg], raw: &mut RawBatch) {
    // Vertical segments bound no slab's interior, but their x positions delimit the slabs
    let mut xs: Vec<f64> = segments.iter().flat_map(|s| [s.a.x, s.b.x]).collect();
    xs.sort_by(f64::total_cmp);
    xs.dedup();

    let edges: Vec<&Seg> = segments.iter().filter(|s| s.a.x < s.b.x).collect();
    let mut active: Vec<(f64, &Seg)> = Vec::new();

    for window in xs.windows(2) {
        let (xa, xb) = (window[0], window[1]);
        let xm = 0.5 * (xa + xb);

        // Inside a slab no two boundaries cross, so ordering them at the middle orders them everywhere
        active.clear();
        for e in &edges {
            if e.a.x <= xa && e.b.x >= xb {
                active.push((height_at(e, xm), e));
            }
        }
        active.sort_by(|l, r| l.0.total_cmp(&r.0));

        // Pair up the boundaries: inside is between the first and second, third and fourth, ...
        for j in (0..active.len().saturating_sub(1)).step_by(2) {
            let (lower, upper) = (active[j].1, active[j + 1].1);
            let p0 = P::new(xa, height_at(lower, xa));
            let p1 = P::new(xb, height_at(lower, xb));
            let p2 = P::new(xb, height_at(upper, xb));
            let p3 = P::new(xa, height_at(upper, xa));
            if p3.y - p0.y <= 0.0 && p2.y - p1.y <= 0.0 {
                continue;
            }
            raw.quad(p0, p1, p2, p3);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Lines
// ---------------------------------------------------------------------------------------------

/// A cap at the end `p` of a line. `outward` is the unit direction away from the line.
fn emit_cap(raw: &mut RawBatch, p: P, outward: P, h: f64, cap: u8) {
    match cap {
        CAP_ROUND => {
            // A half disc from one side of the line to the other, through the outward direction
            let n = outward.normal();
            raw.fan(p, n.y.atan2(n.x), -std::f64::consts::PI, h);
        }
        CAP_SQUARE => {
            let side = outward.normal() * h;
            let ext = outward * h;
            raw.quad(p + side, p + side + ext, p - side + ext, p - side);
        }
        // CAP_NONE: nothing to add
        _ => {}
    }
}

/// A join at `p` between the unit directions `input` and `output`.
fn emit_join(raw: &mut RawBatch, p: P, input: P, output: P, h: f64, style: &LineStyle) {
    let c = input.cross(output);
    let d = input.dot(output);
    if c.abs() <= 1e-9 {
        // A straight continuation needs no join. A full reversal only shows a round join.
        if d < 0.0 && style.join == JOIN_ROUND {
            emit_cap(raw, p, input, h, CAP_ROUND);
        }
        return;
    }

    // The gap of a join is on the outer side of the turn
    let s = if c > 0.0 { -1.0 } else { 1.0 };
    let a = p + input.normal() * (s * h);
    let b = p + output.normal() * (s * h);

    match style.join {
        JOIN_ROUND => {
            let angle_a = (a.y - p.y).atan2(a.x - p.x);
            let mut sweep = (b.y - p.y).atan2(b.x - p.x) - angle_a;
            // The shorter arc, which is the one on the outer side
            while sweep > std::f64::consts::PI {
                sweep -= 2.0 * std::f64::consts::PI;
            }
            while sweep <= -std::f64::consts::PI {
                sweep += 2.0 * std::f64::consts::PI;
            }
            raw.fan(p, angle_a, sweep, h);
        }
        JOIN_MITER => {
            // The miter tip is on the bisector, at h / cos(half the turn) from p
            let m = p + (input.normal() + output.normal()) * (s * h / (1.0 + d));
            if (m - p).len() <= f64::from(style.miter_limit) * h {
                raw.quad(p, a, m, b);
            } else {
                raw.triangle(p, a, b);
            }
        }
        // JOIN_BEVEL, and anything unknown
        _ => raw.triangle(p, a, b),
    }
}

/// Expand a polyline into the stroke triangles of one line style.
fn emit_stroke(raw: &mut RawBatch, input: &[P], style: &LineStyle) {
    // Repeated points have no direction
    let mut pts: Vec<P> = Vec::new();
    for &p in input {
        if pts
            .last()
            .is_none_or(|&last| (p - last).len() > POINT_EPSILON)
        {
            pts.push(p);
        }
    }
    let closed =
        pts.len() > 2 && (pts[0] - pts[pts.len() - 1]).len() <= POINT_EPSILON && !style.no_close;
    if closed {
        pts.pop();
    }
    if pts.len() < 2 {
        return;
    }

    let n = pts.len();
    let segment_count = if closed { n } else { n - 1 };
    let h = f64::from(style.width).max(MIN_STROKE_WIDTH) / 2.0;
    let dirs: Vec<P> = (0..segment_count)
        .map(|i| (pts[(i + 1) % n] - pts[i]).normalized())
        .collect();

    for i in 0..segment_count {
        let p = pts[i];
        let q = pts[(i + 1) % n];
        let side = dirs[i].normal() * h;
        raw.quad(p + side, q + side, q - side, p - side);
    }

    if closed {
        for i in 0..n {
            emit_join(raw, pts[i], dirs[(i + n - 1) % n], dirs[i], h, style);
        }
    } else {
        for i in 1..(n - 1) {
            emit_join(raw, pts[i], dirs[i - 1], dirs[i], h, style);
        }
        emit_cap(raw, pts[0], -dirs[0], h, style.start_cap);
        emit_cap(raw, pts[n - 1], dirs[n - 2], h, style.end_cap);
    }
}

// ---------------------------------------------------------------------------------------------
// Assembly
// ---------------------------------------------------------------------------------------------

fn build(
    records: &[ShapeRecord],
    initial_fill1: u32,
    curve_tolerance: f64,
    fill_styles: Option<&[FillStyle]>,
    line_styles: Option<&[LineStyle]>,
) -> TessellatedShape {
    let tolerance = curve_tolerance.max(1e-3);
    let mut collector = Collector::default();
    walk(records, initial_fill1, tolerance, &mut collector);

    let mut batches = Vec::new();

    for (&fill, segments) in &collector.fill_edges {
        // Without style arrays (glyphs) any fill index is accepted
        let kind = match fill_styles {
            Some(list) => match list.get(fill as usize - 1) {
                Some(style) => fill_kind(style),
                None => continue,
            },
            None => FillKind::Solid(GLYPH_COLOR),
        };
        let mut raw = RawBatch::default();
        triangulate_even_odd(&planarize(segments), &mut raw);
        if !raw.indices.is_empty() {
            batches.push(finish(raw, fill, false, kind));
        }
    }

    if let Some(lines) = line_styles {
        let mut raws: BTreeMap<u32, RawBatch> = BTreeMap::new();
        for polyline in &collector.strokes {
            let Some(style) = (polyline.line as usize)
                .checked_sub(1)
                .and_then(|i| lines.get(i))
            else {
                continue;
            };
            let raw = raws.entry(polyline.line).or_default();
            emit_stroke(raw, &polyline.points, style);
        }
        for (line, raw) in raws {
            if raw.indices.is_empty() {
                continue;
            }
            let style = &lines[line as usize - 1];
            let kind = match &style.fill {
                Some(fill) => fill_kind(fill),
                None => FillKind::Solid(style.color),
            };
            batches.push(finish(raw, line, true, kind));
        }
    }

    TessellatedShape { batches }
}

#[cfg(test)]
mod tests;
