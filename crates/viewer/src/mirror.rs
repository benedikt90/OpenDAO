//! Planar reflection geometry and the cropped reflected view.

use glam::{Mat4, Vec2, Vec3, Vec4};

use crate::scene::{Aabb, Draw};

/// One shared render path for the installed physical mirror panels. Some ship with the glass and
/// frame in one mesh and one MAO, so the diffuse atlas island identifies the panel.
pub(crate) struct Panel {
    pub(crate) indices: Vec<u16>,
    pub(crate) plane: Vec4,
    pub(crate) bounds: Aabb,
    pub(crate) tinted: bool,
}

impl Panel {
    pub(crate) fn from_draw(draw: &Draw) -> Option<Self> {
        use crate::scene::Surface;
        if draw.influences.is_some() || draw.surface != Surface::Opaque || draw.cutout {
            return None;
        }
        let material = draw.material.to_ascii_lowercase();
        let tinted = material == "plc_mirrormirror_01";
        let (uv_min, uv_max) = match material.as_str() {
            "plc_vanity02" | "prp_vanity02" => ([0.734, 0.240], [0.935, 0.640]),
            "prp_mirror01" => ([0.388, 0.391], [0.637, 0.741]),
            "prp_tarnishmirror_0" => ([0.740, 0.480], [0.920, 0.996]),
            // This material covers only the glass. Its separate shards share the front face in
            // the bind pose; their backs and bevels should keep the authored material.
            "plc_mirrormirror_01" => ([0.0, 0.0], [1.0, 1.0]),
            _ => return None,
        };
        let lo = Vec2::from_array(uv_min);
        let hi = Vec2::from_array(uv_max);
        let mut candidates = Vec::new();
        for tri in draw.indices.chunks_exact(3) {
            let vertices = [tri[0], tri[1], tri[2]].map(|i| draw.vertices[i as usize]);
            if !vertices.iter().all(|v| {
                let uv = Vec2::from_array(v.uv0);
                uv.cmpge(lo).all() && uv.cmple(hi).all()
            }) {
                continue;
            }
            let p = vertices.map(|v| Vec3::from(v.position));
            let cross = (p[1] - p[0]).cross(p[2] - p[0]);
            if let Some(n) = cross.try_normalize() {
                if tinted && n.y > -0.999 {
                    continue;
                }
                candidates.push((tri, p, n.extend(-n.dot(p[0])), cross.length_squared()));
            }
        }
        let &(_, _, plane, _) = candidates.iter().max_by(|a, b| a.3.total_cmp(&b.3))?;
        let mut bounds = Aabb::EMPTY;
        let mut indices = Vec::new();
        for (tri, positions, facing, _) in candidates {
            if facing.truncate().dot(plane.truncate()) < 0.999
                || positions
                    .iter()
                    .any(|p| plane.dot(p.extend(1.0)).abs() > 0.003)
            {
                continue;
            }
            indices.extend_from_slice(tri);
            for p in positions {
                bounds.include(p);
            }
        }
        let min_indices = if tinted { 3 } else { 6 };
        (indices.len() >= min_indices).then_some(Self {
            indices,
            plane,
            bounds,
            tinted,
        })
    }
}

pub(crate) struct View {
    pub(crate) view_proj: Mat4,
    pub(crate) size: (u32, u32),
    pub(crate) coverage: f32,
    pub(crate) opacity: f32,
}

pub(crate) const MAX_SIDE: u32 = 384;
pub(crate) const MAX_VIEWS: usize = 2;
pub(crate) const WATER_MAX_SIDE: u32 = 768;

/// Screen bounds of one reflective draw. Coplanar glass pieces can use the union of
/// their bounds to render one reflected view, even when split into individual meshes.
pub(crate) struct ProjectedPanel {
    plane: Vec4,
    rect: (Vec2, Vec2),
}

impl ProjectedPanel {
    pub(crate) fn new(vp: Mat4, transform: Mat4, local_plane: Vec4, bounds: Aabb) -> Option<Self> {
        let plane = transform.inverse().transpose() * local_plane;
        let len = plane.truncate().length();
        if !len.is_finite() || len <= 0.0 {
            return None;
        }
        let rect = projected_box(vp * transform, bounds)?;
        Some(Self { plane: plane / len, rect })
    }

    pub(crate) fn merge(&mut self, panel: &Self) -> bool {
        // Shards of a pane use the same plane. The tolerance absorbs float round-off
        // from converting their individual draw transforms to world space.
        if !self.plane.abs_diff_eq(panel.plane, 0.00005) {
            return false;
        }
        self.rect.0 = self.rect.0.min(panel.rect.0);
        self.rect.1 = self.rect.1.max(panel.rect.1);
        true
    }

    pub(crate) fn view(&self, vp: Mat4, eye: Vec3, size: (u32, u32)) -> Option<View> {
        View::cropped(vp, eye, self.plane, self.rect, size, MAX_SIDE)
    }
}

impl View {
    pub(crate) fn water(vp: Mat4, eye: Vec3, bounds: Aabb, size: (u32, u32)) -> Option<Self> {
        let plane = Vec3::Z.extend(-bounds.center().z);
        let rect = projected_water(vp, bounds)?;
        Self::cropped(vp, eye, plane, rect, size, WATER_MAX_SIDE)
    }

    fn cropped(
        vp: Mat4,
        eye: Vec3,
        plane: Vec4,
        rect: (Vec2, Vec2),
        size: (u32, u32),
        max_side: u32,
    ) -> Option<Self> {
        let plane = plane / plane.truncate().length();
        let distance = plane.dot(eye.extend(1.0));
        if !distance.is_finite() || distance <= 0.03 {
            return None;
        }

        let (lo, hi) = rect;
        let resolution = Vec2::new(size.0 as f32, size.1 as f32);
        let span = (hi.min(Vec2::ONE) - lo.max(-Vec2::ONE)) * resolution * 0.5;
        if span.min_element() < 8.0 {
            return None;
        }
        let lo = (lo - 8.0 / resolution).max(-Vec2::ONE);
        let hi = (hi + 8.0 / resolution).min(Vec2::ONE);
        let extent = hi - lo;
        let centre = (hi + lo) * 0.5;
        let pixels = extent * resolution * 0.5;
        let target = pixels * 0.5_f32.min(max_side as f32 / pixels.max_element());

        // Reflect the eye and the basis through the plane. Reverse clip X to preserve face
        // winding, and crop the frustum before rendering to its smaller target.
        let n = plane.truncate();
        let reflection = Mat4::from_cols(
            (Vec3::X - 2.0 * n.x * n).extend(0.0),
            (Vec3::Y - 2.0 * n.y * n).extend(0.0),
            (Vec3::Z - 2.0 * n.z * n).extend(0.0),
            (-2.0 * plane.w * n).extend(1.0),
        );
        let crop = Mat4::from_scale(Vec3::new(-2.0 / extent.x, 2.0 / extent.y, 1.0))
            * Mat4::from_translation((-centre).extend(0.0));
        let reflected = crop * vp * reflection;
        let view_proj = clip_at_plane(reflected, plane - Vec4::W * 0.008)?;
        let fade = ((span.min_element() - 8.0) / 16.0).clamp(0.0, 1.0);
        Some(Self {
            view_proj,
            size: (target.x.ceil() as u32, target.y.ceil() as u32),
            coverage: span.x * span.y,
            opacity: fade * ((distance - 0.03) / 0.20).clamp(0.0, 1.0),
        })
    }
}

fn projected_box(to_clip: Mat4, bounds: Aabb) -> Option<(Vec2, Vec2)> {
    let mut lo = Vec2::ONE;
    let mut hi = -Vec2::ONE;
    let mut in_front = false;
    let mut behind = false;
    for x in [bounds.min.x, bounds.max.x] {
        for y in [bounds.min.y, bounds.max.y] {
            for z in [bounds.min.z, bounds.max.z] {
                let clip = to_clip * Vec4::new(x, y, z, 1.0);
                if clip.w <= 0.001 {
                    behind = true;
                    continue;
                }
                in_front = true;
                let xy = clip.truncate().truncate() / clip.w;
                lo = lo.min(xy);
                hi = hi.max(xy);
            }
        }
    }
    in_front.then_some(if behind {
        (-Vec2::ONE, Vec2::ONE)
    } else {
        (lo, hi)
    })
}

/// A large lake often extends behind the eye. Clip its horizontal extent in homogeneous
/// coordinates to keep the capture below the horizon without dropping foreground water.
fn projected_water(vp: Mat4, bounds: Aabb) -> Option<(Vec2, Vec2)> {
    let z = bounds.center().z;
    let mut polygon = [
        (bounds.min.x, bounds.min.y),
        (bounds.max.x, bounds.min.y),
        (bounds.max.x, bounds.max.y),
        (bounds.min.x, bounds.max.y),
    ]
    .map(|(x, y)| vp * Vec4::new(x, y, z, 1.0))
    .to_vec();
    let mut clipped = Vec::with_capacity(10);
    for plane in [
        Vec4::Z,
        Vec4::W - Vec4::Z,
        Vec4::W + Vec4::X,
        Vec4::W - Vec4::X,
        Vec4::W + Vec4::Y,
        Vec4::W - Vec4::Y,
    ] {
        let mut from = *polygon.last()?;
        let mut a = plane.dot(from);
        for &to in &polygon {
            let b = plane.dot(to);
            if (a >= 0.0) != (b >= 0.0) {
                clipped.push(from.lerp(to, a / (a - b)));
            }
            if b >= 0.0 {
                clipped.push(to);
            }
            from = to;
            a = b;
        }
        std::mem::swap(&mut polygon, &mut clipped);
        clipped.clear();
    }
    let mut lo = Vec2::ONE;
    let mut hi = -Vec2::ONE;
    for p in polygon.into_iter().filter(|p| p.w > 0.001) {
        let ndc = p.truncate().truncate() / p.w;
        lo = lo.min(ndc);
        hi = hi.max(ndc);
    }
    (lo.cmplt(hi).all()).then_some((lo, hi))
}

/// Replace the near plane, preserving the far corner in the positive half-space. The wgpu
/// near plane is Z=0, so its world plane is the third row of the view-projection matrix.
fn clip_at_plane(matrix: Mat4, plane: Vec4) -> Option<Mat4> {
    let inverse = matrix.inverse();
    let clip_plane = inverse.transpose() * plane;
    let corner = Vec4::new(clip_plane.x.signum(), clip_plane.y.signum(), 1.0, 1.0);
    let scale = clip_plane.dot(corner);
    if !scale.is_finite() || scale <= 1e-5 {
        return None;
    }
    let mut transposed = matrix.transpose();
    transposed.z_axis = plane / scale;
    Some(transposed.transpose())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn retail_mirror_atlases_select_the_glass_without_the_frame() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("set DAO_PATH"));
        let rm = aurora::dao::index_dao(&game).unwrap();
        for (name, tris) in [
            ("plc_vanity02_0", 4),
            ("prp_vanity02_0", 4),
            ("prp_mirror01_0", 2),
            ("prp_tarnishmirror_0", 46),
        ] {
            let scene = crate::assets::load_model_scene(&rm, name).unwrap();
            let (draw, panel) = scene
                .draws
                .iter()
                .find_map(|d| Some((d, Panel::from_draw(d)?)))
                .unwrap_or_else(|| panic!("missing mirror panel in {name}"));
            assert_eq!(panel.indices.len(), 3 * tris, "{name}");
            assert!(
                draw.indices.len() > panel.indices.len(),
                "{name} has a frame"
            );
        }
        let scene = crate::assets::load_model_scene(&rm, "plc_fademirror01_0").unwrap();
        assert!(scene.draws.iter().all(|d| Panel::from_draw(d).is_none()));

        let scene = crate::assets::load_model_scene(&rm, "plc_darkmirror_01_0").unwrap();
        let mut panes = scene.draws.iter().filter_map(|draw| {
            let panel = Panel::from_draw(draw)?;
            assert!(panel.tinted);
            assert!(panel.plane.truncate().abs_diff_eq(-Vec3::Y, 1e-4));
            let projected = ProjectedPanel::new(
                Mat4::IDENTITY,
                draw.transform,
                panel.plane,
                panel.bounds,
            )
            .unwrap();
            Some(projected)
        });
        let mut pane = panes.next().expect("intact mirror glass");
        assert_eq!(panes.filter(|shard| pane.merge(shard)).count(), 28);
        assert!(pane.rect.1.x - pane.rect.0.x > 1.2);
    }
}
