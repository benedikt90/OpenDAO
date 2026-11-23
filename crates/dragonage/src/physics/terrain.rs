//! Terrain heights and the spatial index of the collision geometry.
//!
//! [`Heightfield`] is the ground of an area: the height of each cell of its NAVI grid (see
//! [`super::navi`]). Where a terrain tile has no triangles (holes, lake beds), this is the only
//! floor. The unit is 1/16 m ([`NAVI_HEIGHT_UNIT`]). Against the vertices of the terrain tiles of
//! Redcliffe (`lak100d_22_0`, `lak100d_18_0`), `z = h / 16` agrees to a median of 5 to 13 cm. The
//! grid's base height (`3090`, z of its corner) is not added: the tiles fit without it.
//!
//! [`SpatialGrid`] buckets the collision shapes by their x and y extent, so a ray or a floor
//! query visits only the cells it crosses. Shapes are referred to by index.

use super::{v_add, v_norm, v_scale, Vec3};

/// Metres per NAVI height unit. See the module docs.
pub const NAVI_HEIGHT_UNIT: f32 = 1.0 / 16.0;

/// Edge length of a spatial grid cell, in metres.
const CELL: f32 = 8.0;
/// Steps of the ray march over a heightfield, per cell of its grid.
const MARCH_STEPS_PER_CELL: f32 = 4.0;
/// Bisection steps that refine a heightfield crossing.
const REFINE_STEPS: usize = 16;

/// Ground heights on a horizontal grid of cells, metres. Heights are at cell centres.
#[derive(Debug, Clone, PartialEq)]
pub struct Heightfield {
    /// The corner of cell (0, 0) in x and y.
    origin: [f32; 2],
    cell: f32,
    columns: usize,
    rows: usize,
    /// One height per cell, row-major.
    heights: Vec<f32>,
}

impl Heightfield {
    /// A heightfield, or None if `heights` does not hold one value per cell.
    pub fn new(
        origin: [f32; 2],
        cell: f32,
        columns: usize,
        rows: usize,
        heights: Vec<f32>,
    ) -> Option<Heightfield> {
        (cell > 0.0 && columns > 0 && rows > 0 && heights.len() == columns * rows).then_some(
            Heightfield {
                origin,
                cell,
                columns,
                rows,
                heights,
            },
        )
    }

    /// The extent in x and y: `[min_x, min_y, max_x, max_y]`.
    pub fn bounds(&self) -> [f32; 4] {
        [
            self.origin[0],
            self.origin[1],
            self.origin[0] + self.columns as f32 * self.cell,
            self.origin[1] + self.rows as f32 * self.cell,
        ]
    }

    /// The height at `(x, y)`, interpolated between the four nearest cell centres. None off the
    /// grid. The outer half cell on each side counts as the grid's edge, held flat.
    pub fn height_at(&self, x: f32, y: f32) -> Option<f32> {
        let u = (x - self.origin[0]) / self.cell - 0.5;
        let v = (y - self.origin[1]) / self.cell - 0.5;
        let (max_u, max_v) = ((self.columns - 1) as f32, (self.rows - 1) as f32);
        if u < -0.5 || v < -0.5 || u > max_u + 0.5 || v > max_v + 0.5 {
            return None;
        }
        let (u, v) = (u.clamp(0.0, max_u), v.clamp(0.0, max_v));
        let c0 = (u.floor() as usize).min(self.columns - 1);
        let r0 = (v.floor() as usize).min(self.rows - 1);
        let c1 = (c0 + 1).min(self.columns - 1);
        let r1 = (r0 + 1).min(self.rows - 1);
        let (fu, fv) = (u - c0 as f32, v - r0 as f32);
        let at = |c: usize, r: usize| self.heights[r * self.columns + c];
        let top = at(c0, r0) + (at(c1, r0) - at(c0, r0)) * fu;
        let bottom = at(c0, r1) + (at(c1, r1) - at(c0, r1)) * fu;
        Some(top + (bottom - top) * fv)
    }

    /// The unit normal of the ground at `(x, y)`, from the slope of the grid.
    fn normal_at(&self, x: f32, y: f32) -> Vec3 {
        let h = self.cell * 0.5;
        let dx = self.height_at(x + h, y).unwrap_or(0.0) - self.height_at(x - h, y).unwrap_or(0.0);
        let dy = self.height_at(x, y + h).unwrap_or(0.0) - self.height_at(x, y - h).unwrap_or(0.0);
        v_norm([-dx / (2.0 * h), -dy / (2.0 * h), 1.0])
    }

    /// The first point where the ray `origin + t * dir` comes down onto the ground, for `t >= 0`,
    /// with the normal of the ground there. `dir` must be normalized. A ray that starts below the
    /// ground does not hit it, as with the primitives.
    pub fn ray(&self, origin: Vec3, dir: Vec3) -> Option<(f32, Vec3)> {
        let surface = |t: f32| -> f32 {
            let (x, y) = (origin[0] + dir[0] * t, origin[1] + dir[1] * t);
            match self.height_at(x, y) {
                Some(h) => origin[2] + dir[2] * t - h,
                None => f32::INFINITY,
            }
        };

        let dxy = (dir[0] * dir[0] + dir[1] * dir[1]).sqrt();
        if dxy < 1e-9 {
            // A vertical ray: one lookup.
            if dir[2] >= 0.0 {
                return None;
            }
            let h = self.height_at(origin[0], origin[1])?;
            let t = (origin[2] - h) / -dir[2];
            if t < 0.0 {
                return None;
            }
            let p = v_add(origin, v_scale(dir, t));
            return Some((t, self.normal_at(p[0], p[1])));
        }

        let (t0, t1) = self.clip(origin, dir)?;
        if surface(t0) <= 0.0 {
            return None;
        }
        let step = self.cell / MARCH_STEPS_PER_CELL / dxy;
        let mut t = t0;
        while t < t1 {
            let next = (t + step).min(t1);
            if surface(next) <= 0.0 {
                // The crossing is between `t` (above) and `next` (below). Bisect it.
                let (mut above, mut below) = (t, next);
                for _ in 0..REFINE_STEPS {
                    let mid = 0.5 * (above + below);
                    if surface(mid) > 0.0 {
                        above = mid;
                    } else {
                        below = mid;
                    }
                }
                let p = v_add(origin, v_scale(dir, below));
                return Some((below, self.normal_at(p[0], p[1])));
            }
            t = next;
        }
        None
    }

    /// The range of `t >= 0` for which the ray's x and y lie in the grid's extent.
    fn clip(&self, origin: Vec3, dir: Vec3) -> Option<(f32, f32)> {
        let b = self.bounds();
        let (mut lo, mut hi) = (0.0f32, f32::INFINITY);
        for axis in 0..2 {
            let (min, max) = (b[axis], b[axis + 2]);
            if dir[axis].abs() < 1e-12 {
                if origin[axis] < min || origin[axis] > max {
                    return None;
                }
                continue;
            }
            let a = (min - origin[axis]) / dir[axis];
            let c = (max - origin[axis]) / dir[axis];
            lo = lo.max(a.min(c));
            hi = hi.min(a.max(c));
        }
        (lo <= hi).then_some((lo, hi))
    }
}

/// A uniform grid over the x and y extent of shapes. Each cell lists the shapes whose extent
/// overlaps it, by index.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpatialGrid {
    origin: [f32; 2],
    columns: usize,
    rows: usize,
    /// `starts[i]..starts[i + 1]` is the range of `items` for cell `i`, row-major.
    starts: Vec<u32>,
    items: Vec<u32>,
}

impl SpatialGrid {
    /// Index the shapes given by `(index, [min_x, min_y, max_x, max_y])`.
    pub fn build(extents: &[(u32, [f32; 4])]) -> SpatialGrid {
        let Some(first) = extents.first() else {
            return SpatialGrid::default();
        };
        let mut bounds = first.1;
        for (_, e) in extents {
            bounds[0] = bounds[0].min(e[0]);
            bounds[1] = bounds[1].min(e[1]);
            bounds[2] = bounds[2].max(e[2]);
            bounds[3] = bounds[3].max(e[3]);
        }
        let origin = [bounds[0], bounds[1]];
        let columns = (((bounds[2] - origin[0]) / CELL).floor() as usize + 1).max(1);
        let rows = (((bounds[3] - origin[1]) / CELL).floor() as usize + 1).max(1);
        let mut grid = SpatialGrid {
            origin,
            columns,
            rows,
            starts: vec![0; columns * rows + 1],
            items: Vec::new(),
        };
        // Count per cell, then fill: two passes over the same cell ranges.
        let range = |e: &[f32; 4]| {
            let c0 = (((e[0] - origin[0]) / CELL).floor().max(0.0) as usize).min(columns - 1);
            let c1 = (((e[2] - origin[0]) / CELL).floor().max(0.0) as usize).min(columns - 1);
            let r0 = (((e[1] - origin[1]) / CELL).floor().max(0.0) as usize).min(rows - 1);
            let r1 = (((e[3] - origin[1]) / CELL).floor().max(0.0) as usize).min(rows - 1);
            (c0, c1, r0, r1)
        };
        for (_, e) in extents {
            let (c0, c1, r0, r1) = range(e);
            for r in r0..=r1 {
                for c in c0..=c1 {
                    grid.starts[r * columns + c + 1] += 1;
                }
            }
        }
        for i in 0..columns * rows {
            grid.starts[i + 1] += grid.starts[i];
        }
        let mut fill = grid.starts.clone();
        grid.items = vec![0; grid.starts[columns * rows] as usize];
        for (index, e) in extents {
            let (c0, c1, r0, r1) = range(e);
            for r in r0..=r1 {
                for c in c0..=c1 {
                    let slot = &mut fill[r * columns + c];
                    grid.items[*slot as usize] = *index;
                    *slot += 1;
                }
            }
        }
        grid
    }

    /// The shapes whose extent overlaps the cell of `(x, y)`. Empty off the grid.
    pub fn at(&self, x: f32, y: f32) -> &[u32] {
        let c = ((x - self.origin[0]) / CELL).floor();
        let r = ((y - self.origin[1]) / CELL).floor();
        if c < 0.0 || r < 0.0 || c as usize >= self.columns || r as usize >= self.rows {
            return &[];
        }
        self.cell(c as usize, r as usize)
    }

    fn cell(&self, c: usize, r: usize) -> &[u32] {
        let i = r * self.columns + c;
        &self.items[self.starts[i] as usize..self.starts[i + 1] as usize]
    }

    /// Visit the shapes in the cells that the ray `origin + t * dir`, for `0 <= t <= t_max`,
    /// crosses in x and y, in order along the ray. The cells are walked with the Amanatides and
    /// Woo traversal. A shape in several cells is visited once per cell.
    pub fn along(&self, origin: Vec3, dir: Vec3, t_max: f32, mut visit: impl FnMut(u32)) {
        if self.items.is_empty() {
            return;
        }
        let w = self.columns as f32 * CELL;
        let h = self.rows as f32 * CELL;
        let bounds = [
            self.origin[0],
            self.origin[1],
            self.origin[0] + w,
            self.origin[1] + h,
        ];
        // Clip the ray to the grid's extent in x and y.
        let (mut t0, mut t1) = (0.0f32, t_max);
        for axis in 0..2 {
            let (min, max) = (bounds[axis], bounds[axis + 2]);
            if dir[axis].abs() < 1e-12 {
                if origin[axis] < min || origin[axis] > max {
                    return;
                }
                continue;
            }
            let a = (min - origin[axis]) / dir[axis];
            let b = (max - origin[axis]) / dir[axis];
            t0 = t0.max(a.min(b));
            t1 = t1.min(a.max(b));
        }
        if t0 > t1 {
            return;
        }

        let start = [origin[0] + dir[0] * t0, origin[1] + dir[1] * t0];
        let mut c = (((start[0] - self.origin[0]) / CELL).floor().max(0.0) as usize)
            .min(self.columns - 1) as isize;
        let mut r = (((start[1] - self.origin[1]) / CELL).floor().max(0.0) as usize)
            .min(self.rows - 1) as isize;
        let step_c: isize = if dir[0] >= 0.0 { 1 } else { -1 };
        let step_r: isize = if dir[1] >= 0.0 { 1 } else { -1 };
        let delta_c = if dir[0].abs() < 1e-12 {
            f32::INFINITY
        } else {
            CELL / dir[0].abs()
        };
        let delta_r = if dir[1].abs() < 1e-12 {
            f32::INFINITY
        } else {
            CELL / dir[1].abs()
        };
        let edge = |cell: isize, step: isize, origin_axis: f32, grid_origin: f32| {
            let boundary = grid_origin + (cell + if step > 0 { 1 } else { 0 }) as f32 * CELL;
            boundary - origin_axis
        };
        let mut next_c = if dir[0].abs() < 1e-12 {
            f32::INFINITY
        } else {
            t0 + edge(c, step_c, start[0], self.origin[0]) / dir[0]
        };
        let mut next_r = if dir[1].abs() < 1e-12 {
            f32::INFINITY
        } else {
            t0 + edge(r, step_r, start[1], self.origin[1]) / dir[1]
        };

        loop {
            for &item in self.cell(c as usize, r as usize) {
                visit(item);
            }
            if next_c == f32::INFINITY && next_r == f32::INFINITY {
                // A vertical ray: its one cell is all.
                break;
            }
            if next_c < next_r {
                if next_c > t1 {
                    break;
                }
                c += step_c;
                next_c += delta_c;
            } else {
                if next_r > t1 {
                    break;
                }
                r += step_r;
                next_r += delta_r;
            }
            if c < 0 || r < 0 || c as usize >= self.columns || r as usize >= self.rows {
                break;
            }
        }
    }
}

/// The extent in x and y of a triangle.
pub fn triangle_extent(tri: &[Vec3; 3]) -> [f32; 4] {
    let mut e = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for p in tri {
        e[0] = e[0].min(p[0]);
        e[1] = e[1].min(p[1]);
        e[2] = e[2].max(p[0]);
        e[3] = e[3].max(p[1]);
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(z: f32, columns: usize, rows: usize, cell: f32) -> Heightfield {
        Heightfield::new([0.0; 2], cell, columns, rows, vec![z; columns * rows]).expect("grid")
    }

    #[test]
    fn height_is_bilinear_between_cell_centres() {
        // Two columns, one row: 0 at the first centre (0.5), 2 at the second (1.5).
        let field = Heightfield::new([0.0; 2], 1.0, 2, 1, vec![0.0, 2.0]).expect("grid");
        assert_eq!(field.height_at(0.5, 0.5), Some(0.0));
        assert_eq!(field.height_at(1.0, 0.5), Some(1.0));
        assert_eq!(field.height_at(1.5, 0.5), Some(2.0));
        // The outer half cell is held flat, and beyond it there is no ground.
        assert_eq!(field.height_at(0.1, 0.5), Some(0.0));
        assert_eq!(field.height_at(-0.6, 0.5), None);
        assert_eq!(field.height_at(2.6, 0.5), None);
    }

    #[test]
    fn vertical_ray_hits_ground_from_above_only() {
        let field = flat(3.0, 4, 4, 1.0);
        let (t, n) = field.ray([1.0, 1.0, 10.0], [0.0, 0.0, -1.0]).expect("hit");
        assert!((t - 7.0).abs() < 1e-4);
        assert!((n[2] - 1.0).abs() < 1e-6 && n[0].abs() < 1e-6);
        assert!(
            field.ray([1.0, 1.0, 1.0], [0.0, 0.0, -1.0]).is_none(),
            "starts below"
        );
        assert!(
            field.ray([1.0, 1.0, 10.0], [0.0, 0.0, 1.0]).is_none(),
            "upward ray"
        );
    }

    #[test]
    fn horizontal_ray_hits_a_slope_with_its_normal() {
        // Heights rise by 1 m per metre in x: ground at x = 1.0 is z = 1.0 with cells of 1 m.
        let heights: Vec<f32> = (0..16).map(|i| (i % 4) as f32).collect();
        let field = Heightfield::new([0.0; 2], 1.0, 4, 4, heights).expect("grid");
        // A ray at z = 2.5 along +x meets the ground where it rises above 2.5, between x = 2.5
        // and 3.5, i.e. around x = 3.0 where the grid is still interpolated.
        let (t, n) = field.ray([0.0, 2.0, 2.5], [1.0, 0.0, 0.0]).expect("hit");
        assert!(t > 2.0 && t < 3.5, "hit at {t}");
        assert!(
            n[2] < 1.0 && n[0] < 0.0,
            "normal of a rising slope faces back: {n:?}"
        );
    }

    #[test]
    fn grid_visits_the_cells_along_a_ray() {
        // Shapes in cells (0, 0) and (2, 0) of an 8 m grid, with one spanning both.
        let extents = [
            (7u32, [0.5, 0.5, 1.0, 1.0]),
            (9u32, [17.0, 0.5, 17.5, 1.0]),
            (3u32, [0.0, 0.0, 17.0, 0.5]),
        ];
        let grid = SpatialGrid::build(&extents);
        let mut seen = Vec::new();
        grid.along([0.0, 0.25, 0.0], [1.0, 0.0, 0.0], 100.0, |i| seen.push(i));
        assert!(
            seen.contains(&7) && seen.contains(&9) && seen.contains(&3),
            "{seen:?}"
        );
        let mut at = Vec::new();
        grid.along([0.7, 0.7, 5.0], [0.0, 0.0, -1.0], f32::INFINITY, |i| {
            at.push(i)
        });
        assert!(
            at.contains(&7) && !at.contains(&9),
            "a vertical ray stays in its cell: {at:?}"
        );
        assert_eq!(grid.at(0.7, 0.7).len(), at.len());
        assert!(grid.at(-5.0, 0.0).is_empty());
    }

    #[test]
    fn triangle_extent_in_xy() {
        let tri = [[0.0, 0.0, 5.0], [2.0, 0.0, -1.0], [0.0, 3.0, 0.0]];
        assert_eq!(triangle_extent(&tri), [0.0, 0.0, 2.0, 3.0]);
    }
}
