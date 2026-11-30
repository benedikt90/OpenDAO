//! Bowstrings for the stock longbow and shortbow model families. The rigid weapon meshes provide
//! limb geometry but no string mesh or string bones. Fit both ends to the limb meshes and use the
//! posed nock, when present, to place the two halves in the ordinary depth-tested geometry pass.

use glam::{Mat4, Quat, Vec3};
use std::ops::Range;
use viewer::scene::{Draw, Scene, Surface, Texture, Vertex};
use viewer::window::Live;

const TEXTURE: &str = "<bowstring>";
const RADIUS: f32 = 0.002;
const SIDES: u16 = 8;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Bowstring {
    pub bow_draw: usize,
    pub draws: [usize; 2],
    tips: [Vec3; 2],
    pull_axis: Vec3,
}

impl Bowstring {
    pub fn add(scene: &mut Scene, model: &str, draws: Range<usize>, bind: Mat4) -> Option<Self> {
        let family = model.split('_').nth(1)?;
        if !family.eq_ignore_ascii_case("lbw") && !family.eq_ignore_ascii_case("sbw") {
            return None;
        }
        let bow_draw = draws
            .clone()
            .find(|&d| !scene.draws[d].vertices.is_empty())?;
        let inverse = bind.inverse();
        let vertices = draws
            .clone()
            .flat_map(|d| {
                let mesh = &scene.draws[d];
                let local = inverse * mesh.transform;
                mesh.vertices
                    .iter()
                    .map(move |v| local.transform_point3(Vec3::from(v.position)))
            })
            .collect::<Vec<_>>();
        let (tips, pull_axis) = limb_tips(&vertices)?;
        let diffuse = scene
            .textures
            .iter()
            .position(|t| t.name == TEXTURE)
            .unwrap_or_else(|| {
                scene.textures.push(Texture {
                    name: TEXTURE.into(),
                    width: 1,
                    height: 1,
                    rgba: vec![185, 155, 111, 255],
                    compressed: None,
                });
                scene.textures.len() - 1
            });
        let bow = &scene.draws[bow_draw];
        let strand = strand_mesh(bow, diffuse);
        let draws = tips.map(|tip| {
            let mut draw = strand.clone();
            draw.transform = bind * strand_transform(tip, (tips[0] + tips[1]) * 0.5);
            scene.draws.push(draw);
            scene.draws.len() - 1
        });
        Some(Self {
            bow_draw,
            draws,
            tips,
            pull_axis,
        })
    }

    pub fn place(&self, live: &Live<'_>, world: Option<Mat4>, nock: Option<Vec3>) {
        let midpoint = world.map(|world| {
            let nock = nock.map(|point| world.inverse().transform_point3(point));
            self.midpoint(nock)
        });
        for (i, draw) in self.draws.into_iter().enumerate() {
            live.set_hidden(draw, world.is_none());
            if let Some((world, midpoint)) = world.zip(midpoint) {
                live.set_transform(draw, world * strand_transform(self.tips[i], midpoint));
            }
        }
    }

    /// Whether this arrow is seated on this bow, in the pose that will be drawn.
    pub fn accepts_nock(&self, world: Mat4, nock: Vec3) -> bool {
        self.nocked(world.inverse().transform_point3(nock))
    }

    fn midpoint(&self, nock: Option<Vec3>) -> Vec3 {
        nock.filter(|&point| self.nocked(point))
            .unwrap_or((self.tips[0] + self.tips[1]) * 0.5)
    }

    fn nocked(&self, nock: Vec3) -> bool {
        let rest = (self.tips[0] + self.tips[1]) * 0.5;
        // A linked arrow can sit alongside the bow before being nocked. A point on the pull side
        // of the bow, near its plane and grip height, can pull the string toward the draw hand.
        let offset = nock - rest;
        let span = self.tips[0].distance(self.tips[1]);
        let pull = offset.dot(self.pull_axis);
        let side_offset = offset - self.pull_axis * pull;
        pull > 0.0
            && pull < 0.55 * span
            && side_offset.length_squared() < (0.17 * span).powi(2)
    }
}

/// The bow models' long axis is Z. Average each narrow end band to put the string inside the tip
/// geometry. The grip's centre separates the pull side from the riser, for either bow curvature.
fn limb_tips(vertices: &[Vec3]) -> Option<([Vec3; 2], Vec3)> {
    let min = vertices.iter().map(|v| v.z).reduce(f32::min)?;
    let max = vertices.iter().map(|v| v.z).reduce(f32::max)?;
    let span = max - min;
    if !span.is_finite() || span <= 0.0 {
        return None;
    }
    let centre = |height: f32, radius: f32| {
        let (sum, count) = vertices
            .iter()
            .filter(|v| (v.z - height).abs() <= radius)
            .fold((Vec3::ZERO, 0u32), |(sum, count), v| (sum + *v, count + 1));
        (count > 0).then(|| sum / count as f32)
    };
    let tips = [centre(min, span * 0.035)?, centre(max, span * 0.035)?];
    let mid = (min + max) * 0.5;
    let grip = centre(mid, span * 0.08)?;
    let axis = (tips[1] - tips[0]).try_normalize()?;
    let pull = ((tips[0] + tips[1]) * 0.5 - grip)
        .reject_from_normalized(axis)
        .try_normalize()?;
    Some((tips, pull))
}

fn strand_transform(start: Vec3, end: Vec3) -> Mat4 {
    let delta = end - start;
    Mat4::from_scale_rotation_translation(
        Vec3::new(RADIUS, RADIUS, delta.length()),
        Quat::from_rotation_arc(Vec3::Z, delta.normalize()),
        start,
    )
}

fn strand_mesh(bow: &Draw, diffuse: usize) -> Draw {
    let mut vertices = Vec::with_capacity(SIDES as usize * 2);
    let mut indices = Vec::with_capacity(SIDES as usize * 6);
    for side in 0..SIDES {
        let angle = std::f32::consts::TAU * f32::from(side) / f32::from(SIDES);
        let (y, x) = angle.sin_cos();
        for z in [0.0, 1.0] {
            vertices.push(Vertex {
                position: [x, y, z],
                normal: [x, y, 0.0],
                ..Vertex::default()
            });
        }
        let start = side * 2;
        let next = ((side + 1) % SIDES) * 2;
        indices.extend_from_slice(&[start, next, start + 1, next, next + 1, start + 1]);
    }
    Draw {
        transform: Mat4::IDENTITY,
        vertices,
        indices,
        diffuse,
        lightmap: None,
        normal: None,
        specular: None,
        relief: None,
        emissive: None,
        material: TEXTURE.into(),
        influences: None,
        cutout: false,
        fade: false,
        surface: Surface::Opaque,
        cast_shadow: false,
        ..bow.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_string_uses_the_limbs_and_only_follows_the_arrow_on_the_pull_side() {
        let vertices = [
            Vec3::new(0.0, -0.1, -0.8),
            Vec3::new(0.0, -0.1, 0.8),
            Vec3::ZERO,
        ];
        let (tips, pull_axis) = limb_tips(&vertices).unwrap();
        let string = Bowstring {
            bow_draw: 0,
            draws: [1, 2],
            tips,
            pull_axis,
        };
        let rest = Vec3::new(0.0, -0.1, 0.0);
        let nock = Vec3::new(0.0, -0.6, 0.0);
        assert_eq!(string.midpoint(None), rest);
        assert_eq!(string.midpoint(Some(nock)), nock);
        assert_eq!(string.midpoint(Some(Vec3::new(0.0, 0.6, 0.0))), rest);
        assert_eq!(string.midpoint(Some(Vec3::new(0.3, -0.6, 0.0))), rest);
        for tip in tips {
            let strand = strand_transform(tip, nock);
            assert!(strand.transform_point3(Vec3::ZERO).abs_diff_eq(tip, 1e-5));
            assert!(strand.transform_point3(Vec3::Z).abs_diff_eq(nock, 1e-5));
        }
    }

    #[test]
    fn the_nock_tolerance_scales_with_the_limb_span() {
        for span in [1.345, 1.705] {
            let string = Bowstring {
                bow_draw: 0,
                draws: [1, 2],
                tips: [Vec3::NEG_Z * span * 0.5, Vec3::Z * span * 0.5],
                pull_axis: Vec3::NEG_Y,
            };
            let nock = Vec3::new(-0.114, -0.617, 0.185);
            assert_eq!(string.midpoint(Some(nock)), nock);
            assert_eq!(string.midpoint(Some(nock + Vec3::X * -0.20)), Vec3::ZERO);
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn stock_longbows_and_shortbows_supply_their_own_string_endpoints() {
        let game = std::env::var_os("DAO_PATH").expect("set DAO_PATH");
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&game)).unwrap();
        for model in [
            "w_lbw_lb01a_0",
            "w_lbw_lb02a_0",
            "w_lbw_dslba_0",
            "w_sbw_sb01a_0",
            "w_sbw_sb02a_0",
            "w_sbw_dssba_0",
        ] {
            let mut scene = viewer::assets::load_model_scene(&rm, model).unwrap();
            let meshes = scene.draws.len();
            let string = Bowstring::add(&mut scene, model, 0..meshes, Mat4::IDENTITY).unwrap();
            assert!(string.tips[0].distance(string.tips[1]) > 1.0, "{model}");
            assert_eq!(string.draws, [meshes, meshes + 1], "{model}");
            for draw in string.draws {
                assert_eq!(scene.draws[draw].surface, Surface::Opaque, "{model}");
            }
        }
    }
}
