//! Unit tests for the tessellator, ported from `tests/graphics/flash_tessellator.cpp`.

use super::*;
use crate::gfx::{Rect, StyleChange, CAP_NONE, JOIN_BEVEL};

fn style_change(
    move_to: Option<(i32, i32)>,
    fill0: Option<u32>,
    fill1: Option<u32>,
    line: Option<u32>,
) -> ShapeRecord {
    ShapeRecord::StyleChange(StyleChange {
        move_to,
        fill_style0: fill0,
        fill_style1: fill1,
        line_style: line,
        new_styles: false,
    })
}

fn move_to(x: i32, y: i32) -> ShapeRecord {
    style_change(Some((x, y)), None, None, None)
}

fn fills(fill0: u32, fill1: u32) -> ShapeRecord {
    style_change(None, Some(fill0), Some(fill1), None)
}

fn lines(line: u32) -> ShapeRecord {
    style_change(None, None, None, Some(line))
}

/// A straight edge, by its delta from the pen.
fn line_by(dx: i32, dy: i32) -> ShapeRecord {
    ShapeRecord::StraightEdge { dx, dy }
}

/// A quadratic edge: control and anchor are relative to the pen, then the anchor to the control.
fn curve_by(control_dx: i32, control_dy: i32, anchor_dx: i32, anchor_dy: i32) -> ShapeRecord {
    ShapeRecord::CurvedEdge {
        control_dx,
        control_dy,
        anchor_dx,
        anchor_dy,
    }
}

/// A rectangle with the given fills on its left and right side, starting at (x, y).
fn rectangle(x: i32, y: i32, w: i32, h: i32, fill0: u32, fill1: u32) -> Vec<ShapeRecord> {
    vec![
        fills(fill0, fill1),
        move_to(x, y),
        line_by(w, 0),
        line_by(0, h),
        line_by(-w, 0),
        line_by(0, -h),
    ]
}

/// One edge with absolute end points and the fills on its left and right side.
struct EdgeSpec {
    from: (i32, i32),
    to: (i32, i32),
    fill0: u32,
    fill1: u32,
}

fn edge(from: (i32, i32), to: (i32, i32), fill0: u32, fill1: u32) -> EdgeSpec {
    EdgeSpec {
        from,
        to,
        fill0,
        fill1,
    }
}

/// Edges with their own fills. Each shared boundary is listed once.
fn edges(list: &[EdgeSpec]) -> Vec<ShapeRecord> {
    let mut records = Vec::new();
    for e in list {
        records.push(fills(e.fill0, e.fill1));
        records.push(move_to(e.from.0, e.from.1));
        records.push(line_by(e.to.0 - e.from.0, e.to.1 - e.from.1));
    }
    records
}

/// A closed path through absolute points.
fn polygon(points: &[(i32, i32)], fill0: u32, fill1: u32) -> Vec<ShapeRecord> {
    let mut records = vec![fills(fill0, fill1), move_to(points[0].0, points[0].1)];
    for i in 1..=points.len() {
        let from = points[i - 1];
        let to = points[i % points.len()];
        records.push(line_by(to.0 - from.0, to.1 - from.1));
    }
    records
}

fn default_line() -> LineStyle {
    LineStyle {
        width: 0,
        color: [0, 0, 255, 255],
        fill: None,
        start_cap: CAP_ROUND,
        end_cap: CAP_ROUND,
        join: JOIN_ROUND,
        miter_limit: 3.0,
        no_close: false,
    }
}

/// A shape with the given records, solid red fills and default line styles.
fn make_shape(records: Vec<ShapeRecord>, fill_count: usize, line_count: usize) -> Shape {
    Shape {
        bounds: Rect::default(),
        uses_fill_winding_rule: false,
        fill_styles: vec![FillStyle::Solid([255, 0, 0, 255]); fill_count],
        line_styles: vec![default_line(); line_count],
        shape_records: records,
    }
}

fn triangle_area(batch: &Batch, i: usize) -> f64 {
    let v = |k: usize| {
        let p = batch.vertices[batch.indices[k] as usize];
        P::new(f64::from(p[0]), f64::from(p[1]))
    };
    let (a, b, c) = (v(i), v(i + 1), v(i + 2));
    ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)).abs() / 2.0
}

/// The area of all triangles of a fill style. Fill triangles never overlap.
fn fill_area(result: &TessellatedShape, style: u32) -> f64 {
    result
        .batches
        .iter()
        .filter(|b| !b.is_line && b.style == style)
        .flat_map(|b| {
            (0..b.indices.len())
                .step_by(3)
                .map(move |i| triangle_area(b, i))
        })
        .sum()
}

/// The area of all triangles of all line batches. Stroke triangles can overlap.
fn line_area(result: &TessellatedShape) -> f64 {
    result
        .batches
        .iter()
        .filter(|b| b.is_line)
        .flat_map(|b| {
            (0..b.indices.len())
                .step_by(3)
                .map(move |i| triangle_area(b, i))
        })
        .sum()
}

/// Every index is a complete triangle, referencing an existing vertex.
fn expect_valid_indices(result: &TessellatedShape) {
    for batch in &result.batches {
        assert_eq!(batch.indices.len() % 3, 0);
        assert_eq!(batch.uvs.len(), batch.vertices.len());
        for &index in &batch.indices {
            assert!((index as usize) < batch.vertices.len());
        }
    }
}

/// The area enclosed by a closed polyline.
fn shoelace(points: &[P]) -> f64 {
    let mut area = 0.0;
    for i in 0..points.len() {
        let a = points[i];
        let b = points[(i + 1) % points.len()];
        area += a.x * b.y - b.x * a.y;
    }
    area.abs() / 2.0
}

fn assert_near(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "expected {expected}, got {actual} (tolerance {tolerance})"
    );
}

#[test]
fn rectangle_area() {
    let result = tessellate(&make_shape(rectangle(0, 0, 100, 100, 0, 1), 1, 0));
    assert_eq!(result.batches.len(), 1);
    assert_eq!(result.batches[0].style, 1);
    assert!(!result.batches[0].is_line);
    assert_near(fill_area(&result, 1), 10000.0, 1e-3);
    expect_valid_indices(&result);
}

#[test]
fn rectangle_with_hole() {
    // The hole's edges have the fill outside the hole on their right side, and none inside
    let mut records = rectangle(0, 0, 100, 100, 0, 1);
    records.extend(rectangle(30, 30, 40, 40, 1, 0));
    let result = tessellate(&make_shape(records, 1, 0));
    assert_near(fill_area(&result, 1), 10000.0 - 1600.0, 1e-3);
    expect_valid_indices(&result);
}

#[test]
fn adjacent_same_fill_merges() {
    // The shared edge has the same fill on both sides, so it is interior and the squares merge
    let records = edges(&[
        edge((0, 0), (100, 0), 1, 0),
        edge((100, 0), (100, 100), 1, 1),
        edge((100, 100), (0, 100), 1, 0),
        edge((0, 100), (0, 0), 1, 0),
        edge((100, 0), (200, 0), 1, 0),
        edge((200, 0), (200, 100), 1, 0),
        edge((200, 100), (100, 100), 1, 0),
    ]);
    let result = tessellate(&make_shape(records, 1, 0));
    assert_near(fill_area(&result, 1), 20000.0, 1e-3);
    expect_valid_indices(&result);
}

#[test]
fn adjacent_different_fills() {
    // The shared edge is filled with style 1 on the left and style 2 on the right
    let records = edges(&[
        edge((0, 0), (100, 0), 1, 0),
        edge((100, 0), (100, 100), 1, 2),
        edge((100, 100), (0, 100), 1, 0),
        edge((0, 100), (0, 0), 1, 0),
        edge((100, 0), (200, 0), 2, 0),
        edge((200, 0), (200, 100), 2, 0),
        edge((200, 100), (100, 100), 2, 0),
    ]);
    let result = tessellate(&make_shape(records, 2, 0));
    assert_eq!(result.batches.len(), 2);
    assert_near(fill_area(&result, 1), 10000.0, 1e-3);
    assert_near(fill_area(&result, 2), 10000.0, 1e-3);
    expect_valid_indices(&result);
}

#[test]
fn circle_from_curves() {
    // Four quadratic arcs, with controls at the corners of the enclosing square
    let r = 1000;
    let records = vec![
        fills(0, 1),
        move_to(r, 0),
        curve_by(0, r, -r, 0),
        curve_by(-r, 0, 0, -r),
        curve_by(0, -r, r, 0),
        curve_by(r, 0, 0, r),
    ];

    // Reference area, from densely sampled arcs with the same control points
    let d = f64::from(r);
    let corners = [
        [P::new(d, 0.0), P::new(d, d), P::new(0.0, d)],
        [P::new(0.0, d), P::new(-d, d), P::new(-d, 0.0)],
        [P::new(-d, 0.0), P::new(-d, -d), P::new(0.0, -d)],
        [P::new(0.0, -d), P::new(d, -d), P::new(d, 0.0)],
    ];
    let mut sampled = Vec::new();
    for arc in &corners {
        for i in 0..4000 {
            let t = f64::from(i) / 4000.0;
            let u = 1.0 - t;
            sampled.push(arc[0] * (u * u) + arc[1] * (2.0 * u * t) + arc[2] * (t * t));
        }
    }

    let result = tessellate(&make_shape(records, 1, 0));
    let expected = shoelace(&sampled);
    assert_near(fill_area(&result, 1), expected, expected * 0.005);
    expect_valid_indices(&result);
}

#[test]
fn l_shape() {
    let points = [(0, 0), (100, 0), (100, 50), (50, 50), (50, 100), (0, 100)];
    let result = tessellate(&make_shape(polygon(&points, 0, 1), 1, 0));
    assert_near(fill_area(&result, 1), 7500.0, 1e-3);
    expect_valid_indices(&result);
}

#[test]
fn bowtie_is_even_odd() {
    // Self-intersecting: both lobes are filled, and the crossing point is not a hole
    let points = [(0, 0), (100, 100), (100, 0), (0, 100)];
    let result = tessellate(&make_shape(polygon(&points, 0, 1), 1, 0));
    assert_near(fill_area(&result, 1), 5000.0, 1e-3);
    expect_valid_indices(&result);
}

#[test]
fn collinear_and_duplicate_points() {
    // Extra vertices on the edges, and repeated vertices, don't change the area
    let points = [
        (0, 0),
        (50, 0),
        (50, 0),
        (100, 0),
        (100, 50),
        (100, 100),
        (50, 100),
        (0, 100),
        (0, 100),
    ];
    let result = tessellate(&make_shape(polygon(&points, 0, 1), 1, 0));
    assert_near(fill_area(&result, 1), 10000.0, 1e-3);
    expect_valid_indices(&result);
}

#[test]
fn zero_area_is_empty() {
    // Goes out and back again, and never encloses anything
    let records = vec![
        fills(0, 1),
        move_to(0, 0),
        line_by(100, 0),
        line_by(-100, 0),
    ];
    let result = tessellate(&make_shape(records, 1, 0));
    assert_near(fill_area(&result, 1), 0.0, 1e-6);
    expect_valid_indices(&result);
}

#[test]
fn empty_shape() {
    let result = tessellate(&make_shape(Vec::new(), 1, 1));
    assert!(result.batches.is_empty());
}

#[test]
fn huge_coordinates() {
    // Near the limits of SWF coordinates
    let size = 1 << 27;
    let origin = -(1 << 26);
    let result = tessellate(&make_shape(
        rectangle(origin, origin, size, size, 0, 1),
        1,
        0,
    ));
    let expected = f64::from(size) * f64::from(size);
    assert_near(fill_area(&result, 1), expected, expected * 1e-5);
    expect_valid_indices(&result);
}

/// A small deterministic generator (xorshift), so the random test always sees the same shapes.
struct Rng(u64);

impl Rng {
    /// A value in lo..=hi.
    fn range(&mut self, lo: i32, hi: i32) -> i32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        lo + (self.0 % (hi - lo + 1) as u64) as i32
    }
}

#[test]
fn random_shapes_are_valid() {
    // Arbitrary, self-intersecting and degenerate input must not panic or give bad indices
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for _ in 0..300 {
        let mut records = vec![move_to(rng.range(-1000, 1000), rng.range(-1000, 1000))];
        let count = rng.range(1, 12);
        for _ in 0..count {
            match rng.range(0, 9) {
                0 => records.push(fills(rng.range(0, 2) as u32, rng.range(0, 2) as u32)),
                1 => records.push(lines(1)),
                _ => {}
            }
            if rng.range(0, 9) < 3 {
                records.push(curve_by(
                    rng.range(-1000, 1000) / 4,
                    rng.range(-1000, 1000) / 4,
                    rng.range(-1000, 1000) / 4,
                    rng.range(-1000, 1000) / 4,
                ));
            } else {
                records.push(line_by(
                    rng.range(-1000, 1000) / 8,
                    rng.range(-1000, 1000) / 8,
                ));
            }
        }
        let mut shape = make_shape(records, 2, 1);
        shape.line_styles[0].width = rng.range(0, 255) as u16;
        expect_valid_indices(&tessellate(&shape));
    }
}

#[test]
fn line_hairline_is_one_pixel() {
    // A zero width line is a hairline, one pixel (20 twips) wide. Without caps it is exactly the
    // quad of the segment.
    let records = vec![lines(1), fills(0, 0), move_to(0, 0), line_by(100, 0)];
    let mut shape = make_shape(records, 0, 1);
    shape.line_styles[0].start_cap = CAP_NONE;
    shape.line_styles[0].end_cap = CAP_NONE;
    let result = tessellate(&shape);
    assert_eq!(result.batches.len(), 1);
    assert!(result.batches[0].is_line);
    assert_eq!(result.batches[0].style, 1);
    assert_near(line_area(&result), 100.0 * 20.0, 1e-3);
    expect_valid_indices(&result);
}

#[test]
fn line_caps() {
    let records = vec![lines(1), fills(0, 0), move_to(0, 0), line_by(100, 0)];

    let mut square = make_shape(records.clone(), 0, 1);
    square.line_styles[0].start_cap = CAP_SQUARE;
    square.line_styles[0].end_cap = CAP_SQUARE;
    // Two squares of 10 by 10 twips extend the stroke at each end
    assert_near(
        line_area(&tessellate(&square)),
        100.0 * 20.0 + 2.0 * 10.0 * 20.0,
        1e-3,
    );

    let mut none = make_shape(records.clone(), 0, 1);
    none.line_styles[0].start_cap = CAP_NONE;
    none.line_styles[0].end_cap = CAP_NONE;
    assert_near(line_area(&tessellate(&none)), 100.0 * 20.0, 1e-3);

    // Round caps are half discs of radius 10, approximated by fans: together a disc of area 100 * pi
    let round_caps = 100.0 * std::f64::consts::PI;
    let round = tessellate(&make_shape(records, 0, 1));
    assert_near(
        line_area(&round),
        100.0 * 20.0 + round_caps,
        round_caps * 0.05,
    );
}

#[test]
fn line_with_bevel_join() {
    // An L-shaped open path, with a bevel join at the corner
    let records = vec![
        lines(1),
        fills(0, 0),
        move_to(0, 0),
        line_by(100, 0),
        line_by(0, 100),
    ];
    let mut shape = make_shape(records, 0, 1);
    shape.line_styles[0].join = JOIN_BEVEL;
    shape.line_styles[0].start_cap = CAP_NONE;
    shape.line_styles[0].end_cap = CAP_NONE;
    let result = tessellate(&shape);
    // Two 100 by 20 rectangles, plus the bevel triangle of area 50
    assert_near(line_area(&result), 4050.0, 1e-3);
    expect_valid_indices(&result);
}

#[test]
fn line_fills_and_fills_are_separate() {
    // A filled rectangle with an outline is two batches, one per style kind
    let mut records = rectangle(0, 0, 100, 100, 0, 1);
    records.extend([fills(0, 0), lines(1), move_to(0, 0), line_by(100, 0)]);
    let result = tessellate(&make_shape(records, 1, 1));
    assert!(result.batches.iter().any(|b| b.is_line));
    assert!(result.batches.iter().any(|b| !b.is_line));
    expect_valid_indices(&result);
}

#[test]
fn gradient_uvs_cover_the_square() {
    // A linear gradient whose square is the whole rectangle: uvs are in -1..1 on both axes
    let gradient = Gradient {
        matrix: Matrix {
            a: 200.0,
            b: 0.0,
            c: 0.0,
            d: 200.0,
            tx: 50.0,
            ty: 50.0,
        },
        spread_mode: 0,
        interpolation_mode: 0,
        focal_point: 0.0,
        records: Vec::new(),
    };
    let mut shape = make_shape(rectangle(0, 0, 100, 100, 0, 1), 0, 0);
    shape.fill_styles = vec![FillStyle::LinearGradient(gradient)];
    let result = tessellate(&shape);
    assert_eq!(result.batches.len(), 1);
    let batch = &result.batches[0];
    assert!(matches!(batch.fill, FillKind::LinearGradient(_)));
    for (v, uv) in batch.vertices.iter().zip(&batch.uvs) {
        let expected_x = (f64::from(v[0]) - 50.0) / 200.0 / GRADIENT_HALF_SIZE;
        let expected_y = (f64::from(v[1]) - 50.0) / 200.0 / GRADIENT_HALF_SIZE;
        assert_near(f64::from(uv[0]), expected_x, 1e-4);
        assert_near(f64::from(uv[1]), expected_y, 1e-4);
    }
}

#[test]
fn glyph_donut() {
    // Font glyphs have no style arrays, and their outline is filled with style 1
    let mut records = rectangle(0, 0, 100, 100, 0, 1);
    records.extend(rectangle(30, 30, 40, 40, 1, 0));
    let glyph = Glyph {
        code: u16::from(b'O'),
        advance: None,
        bounds: None,
        shape_records: records,
    };
    let result = tessellate_glyph(&glyph);
    assert_eq!(result.batches.len(), 1);
    assert_eq!(result.batches[0].style, 1);
    assert_near(fill_area(&result, 1), 10000.0 - 1600.0, 1e-3);
    expect_valid_indices(&result);
}

/// A nine-slice sprite keeps its corners at their size and stretches only the grid's middle: a 300-twip
/// square with the grid 100..200 drawn at scale 2 is 400 wide, its edges stay 100, the middle is 200.
#[test]
fn a_nine_slice_stretches_only_the_grid() {
    let square = TessellatedShape {
        batches: vec![Batch {
            style: 1,
            is_line: false,
            fill: FillKind::Solid([1, 2, 3, 255]),
            vertices: vec![[0.0, 0.0], [300.0, 0.0], [300.0, 300.0], [0.0, 300.0]],
            uvs: vec![[0.0, 0.0], [3.0, 0.0], [3.0, 3.0], [0.0, 3.0]],
            indices: vec![0, 1, 2, 0, 2, 3],
        }],
    };
    let out = nine_slice(
        &square,
        [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        [100.0, 100.0, 200.0, 200.0],
        [2.0, 2.0],
    );
    let batch = &out.batches[0];
    let xs: Vec<f32> = batch.vertices.iter().map(|v| v[0]).collect();
    assert_eq!(xs.iter().cloned().fold(f32::MIN, f32::max), 400.0);
    for edge in [0.0, 100.0, 300.0, 400.0] {
        assert!(xs.contains(&edge), "no vertex at x {edge}: {xs:?}");
    }
    // The area is kept: 100 + 200 + 100 by the same on y
    let area: f32 = batch
        .indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| {
            let [a, b, c] = [0, 1, 2].map(|k| batch.vertices[t[k] as usize]);
            ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs() / 2.0
        })
        .sum();
    assert!((area - 400.0 * 400.0).abs() < 1.0, "area {area}");
    // The texture coordinates follow the cut points
    assert!(batch.uvs.iter().any(|uv| (uv[0] - 1.0).abs() < 1e-5));
}
