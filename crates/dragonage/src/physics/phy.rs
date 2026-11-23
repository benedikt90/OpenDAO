//! `.phy` collision scenes (PhysX / Novodex shapes, stored as GFF4 `PHY ` V0.1).
//!
//! One PHY belongs to one MMH model, under the same resref (`fca_balcony01_0.phy` pairs with
//! `fca_balcony01_0.mmh`). Findings from the 13853 PHY files of the Dragon Age: Origins install:
//!
//! - Top level `mdlh` (name `6000`, children `6999`). Children are generic lists of `node`
//!   structs (name `6000`, flag `6330`, children `6999`) and `cobj` structs (collision objects,
//!   children `6999`).
//! - A `cobj` holds `shap` structs. A `shap` has the shape's rotation (`6060`, quaternion
//!   x, y, z, w), its position (`6061`, Vector4 with w = 1) and the shape itself, a generic
//!   at `6998` whose entry 0 is one of:
//!   - `boxs`: `6071` half extents (Vector3).
//!   - `sphs`: `6072` radius.
//!   - `caps`: `6072` radius, `6073` height. Height is the length of the cylindrical part.
//!   - `mshs`: a PhysX cooked triangle mesh. `6074`/`6075`/`6076` are u32, u32, f32 and
//!     `6077` is a byte blob of up to 435 KB. The blob starts with `NXS\x01MESH`, the
//!     NxCooking stream header. Its vertex layout is not decoded yet, so these shapes are
//!     counted and skipped.
//! - Counts over the whole install: 27931 shapes, of which 20037 are capsules, 3666 boxes,
//!   214 spheres and 4014 cooked meshes. A `shap` has no other shape kinds.
//!
//! Interpretation (checked against the data, not against the PhysX SDK):
//! - Capsules are aligned with their local X axis. Upright capsules in the data carry a
//!   90 degree rotation about Y in the samples checked, which only makes sense for an
//!   X-aligned capsule.
//! - Node transforms are not stored in PHY. The `node` names match the MMH node names, so the
//!   caller composes the transform of the MMH node with the same name.
//! - The hierarchy is nodes (`node`, and `mshh` for the mesh holders, as in
//!   `lak100d_water_12`) with `cobj` children. Any struct with a generic child list is walked,
//!   so a holder node's shapes are not lost. Before this, the `mshh` shapes were skipped, which
//!   left the water mesh out of the PHY and its mesh shape unseen.
//!
//! The file type table in the C++ source calls PHY "Novodex collision info", and the install
//! ships `nxcooking.dll` and `nxcharacter.dll`. So this is PhysX/Novodex data, not Havok.
//! Decoding the cooked mesh blobs is out of scope for this module.

use aurora::error::format_err;
use aurora::gff4::{FieldType, Gff4, Struct};
use aurora::Result;

use crate::physics::{Transform, Vec3, IDENTITY_QUAT};

const fn tag(id: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*id)
}

const PHY_TYPE: u32 = tag(b"PHY ");
const PHY_VERSION: u32 = tag(b"V0.1");

const LABEL_COBJ: u32 = tag(b"cobj");
const LABEL_SHAP: u32 = tag(b"shap");
const LABEL_BOXS: u32 = tag(b"boxs");
const LABEL_SPHS: u32 = tag(b"sphs");
const LABEL_CAPS: u32 = tag(b"caps");
const LABEL_MSHS: u32 = tag(b"mshs");

const F_NAME: u32 = 6000;
const F_CHILDREN: u32 = 6999;
const F_SHAPE_ROTATION: u32 = 6060;
const F_SHAPE_POSITION: u32 = 6061;
const F_SHAPE_BODY: u32 = 6998;
const F_BOX_HALF_EXTENTS: u32 = 6071;
const F_RADIUS: u32 = 6072;
const F_CAPSULE_HEIGHT: u32 = 6073;
// The shape's collision-mask tags: one boolean field per group (pass 270). The editor's property
// table (`FUN_005a4ad0` writes them) names each by its `GROUP_MASK_*` string; the bit values are
// those of `FUN_005ad630`, which turns a mask word back into the tags.
const F_GROUP_ALL: u32 = 6063;
const F_GROUP_ITEMS: u32 = 6065;
const F_GROUP_CREATURES: u32 = 6066;
const F_GROUP_PLACEABLES: u32 = 6067;
const F_GROUP_TRIGGERS: u32 = 6068;
const F_GROUP_STATICGEOMETRY: u32 = 6069;
const F_GROUP_NONWALKABLE: u32 = 6070;
const F_GROUP_WATER: u32 = 6277;
const F_GROUP_TERRAIN_WALL: u32 = 6295;
const F_GROUP_WALKABLE: u32 = 6305;

/// The bits of a collision query's group word and of a shape's group tags (pass 270). The level's
/// physics object (`this+0xcc`, vtable `+0x10`, flags as its fourth argument) takes the shapes whose
/// tags share a bit with the word. Bits `0x10` and `0x1000` appear in the projectile query
/// (`0x2011124`) and are not named: the editor also has `EFFECTS` and `WAYPOINTS` tags whose bits
/// `FUN_005ad630` does not show.
pub mod group {
    pub const ITEMS: u32 = 0x1;
    pub const CREATURES: u32 = 0x2;
    pub const PLACEABLES: u32 = 0x4;
    pub const TRIGGERS: u32 = 0x8;
    pub const STATICGEOMETRY: u32 = 0x20;
    pub const WATER: u32 = 0x100;
    pub const TERRAIN_WALL: u32 = 0x1_0000;
    pub const NONWALKABLE: u32 = 0x100_0000;
    pub const WALKABLE: u32 = 0x200_0000;
    pub const ALL: u32 = 0xFFFF_FFFF;
    /// The perception line test (`0x67c530`, flags `0x24`): static geometry and placeables.
    pub const SIGHT: u32 = STATICGEOMETRY | PLACEABLES;
}

/// The shape of one collision object, in its own frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ShapeKind {
    /// Half extents along the local axes.
    Box {
        half_extents: Vec3,
    },
    Sphere {
        radius: f32,
    },
    /// A capsule along its local X axis. `height` is the length of the cylindrical part.
    Capsule {
        radius: f32,
        height: f32,
    },
    /// A cooked PhysX triangle mesh. Not decoded, see the module docs.
    Mesh,
}

/// A collision shape of a PHY.
#[derive(Debug, Clone, PartialEq)]
pub struct PhyShape {
    /// Name of the node the shape belongs to. Matches an MMH node name.
    pub node: String,
    /// Shape transform, relative to the node.
    pub local: Transform,
    pub kind: ShapeKind,
    /// The shape's collision-mask tags (see [`group`]). [`group::ALL`] when the file has none.
    pub groups: u32,
}

/// A parsed PHY collision scene.
#[derive(Debug, Clone, PartialEq)]
pub struct Phy {
    /// The model name stored in the file, the same as the MMH resref.
    pub name: String,
    /// All shapes, in file order.
    pub shapes: Vec<PhyShape>,
}

impl Phy {
    /// Parse a PHY resource.
    pub fn parse(data: &[u8]) -> Result<Phy> {
        let gff = Gff4::parse_with_type(data, PHY_TYPE)?;
        if gff.type_version() != PHY_VERSION {
            return format_err("PHY: unsupported version");
        }

        let top = gff.top_level();
        let name = top.get_string(F_NAME)?.unwrap_or_default();
        let mut shapes = Vec::new();
        read_children(&top, "", &mut shapes, 0)?;
        Ok(Phy { name, shapes })
    }

    /// Number of cooked mesh shapes, which are not decoded.
    pub fn mesh_shape_count(&self) -> usize {
        self.shapes
            .iter()
            .filter(|s| s.kind == ShapeKind::Mesh)
            .count()
    }
}

/// Maximum nesting of nodes, guarding against cyclic input.
const MAX_DEPTH: usize = 64;

fn read_children(
    parent: &Struct<'_>,
    node: &str,
    shapes: &mut Vec<PhyShape>,
    depth: usize,
) -> Result<()> {
    if depth > MAX_DEPTH {
        return format_err("PHY: node hierarchy too deep");
    }
    for child in generic_children(parent)? {
        match child.label() {
            LABEL_COBJ => {
                for shap in generic_children(&child)? {
                    if shap.label() == LABEL_SHAP {
                        read_shape(&shap, node, shapes)?;
                    }
                }
            }
            // A node: a bone (`node`), or a holder of the collision objects of a mesh (`mshh`,
            // as in the water of Redcliffe). Any of them can hold more nodes and objects.
            _ => {
                let name = child.get_string(F_NAME)?.unwrap_or_default();
                read_children(&child, &name, shapes, depth + 1)?;
            }
        }
    }
    Ok(())
}

/// The struct entries of a generic list field `6999`. Null entries are skipped.
fn generic_children<'a>(parent: &Struct<'a>) -> Result<Vec<Struct<'a>>> {
    let Some(list) = parent.get_generic(F_CHILDREN)? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for field in list.fields()? {
        if field.kind == FieldType::Struct {
            if let Some(child) = list.get_struct(field.label)? {
                out.push(child);
            }
        }
    }
    Ok(out)
}

fn read_shape(shap: &Struct<'_>, node: &str, shapes: &mut Vec<PhyShape>) -> Result<()> {
    let Some(body) = shap.get_generic(F_SHAPE_BODY)? else {
        return Ok(());
    };
    let Some(shape) = body.get_struct(0)? else {
        return Ok(());
    };

    let position = shap
        .get_vector4(F_SHAPE_POSITION)?
        .map_or([0.0; 3], |v| [v[0], v[1], v[2]]);
    let rotation = shap.get_vector4(F_SHAPE_ROTATION)?.unwrap_or(IDENTITY_QUAT);
    let kind = match shape.label() {
        LABEL_BOXS => ShapeKind::Box {
            half_extents: shape.get_vector3(F_BOX_HALF_EXTENTS)?.unwrap_or([0.0; 3]),
        },
        LABEL_SPHS => ShapeKind::Sphere {
            radius: shape.get_f32(F_RADIUS)?.unwrap_or(0.0),
        },
        LABEL_CAPS => ShapeKind::Capsule {
            radius: shape.get_f32(F_RADIUS)?.unwrap_or(0.0),
            height: shape.get_f32(F_CAPSULE_HEIGHT)?.unwrap_or(0.0),
        },
        LABEL_MSHS => ShapeKind::Mesh,
        _ => return Ok(()),
    };
    shapes.push(PhyShape {
        node: node.to_string(),
        local: Transform { position, rotation },
        kind,
        groups: read_groups(shap)?,
    });
    Ok(())
}

/// The shape's group tags as a query word. A shape with no tag field at all is in every group.
fn read_groups(shap: &Struct<'_>) -> Result<u32> {
    let tags = [
        (F_GROUP_ITEMS, group::ITEMS),
        (F_GROUP_CREATURES, group::CREATURES),
        (F_GROUP_PLACEABLES, group::PLACEABLES),
        (F_GROUP_TRIGGERS, group::TRIGGERS),
        (F_GROUP_STATICGEOMETRY, group::STATICGEOMETRY),
        (F_GROUP_WATER, group::WATER),
        (F_GROUP_TERRAIN_WALL, group::TERRAIN_WALL),
        (F_GROUP_NONWALKABLE, group::NONWALKABLE),
        (F_GROUP_WALKABLE, group::WALKABLE),
    ];
    let mut any = false;
    let mut word = 0;
    if let Some(all) = shap.get_bool(F_GROUP_ALL)? {
        any = true;
        if all {
            word = group::ALL;
        }
    }
    for (field, bit) in tags {
        if let Some(on) = shap.get_bool(field)? {
            any = true;
            if on {
                word |= bit;
            }
        }
    }
    Ok(if any { word } else { group::ALL })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_other_types() {
        let mut data = vec![0u8; 64];
        data[..8].copy_from_slice(b"GFF V4.0");
        assert!(Phy::parse(&data).is_err());
    }

    /// Real data (pass 270): the group tags of every shape of every PHY in the install, by tag word,
    /// and how many shapes the sight mask (static geometry or placeable) leaves out.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn group_tags_across_the_install() {
        use std::collections::BTreeMap;
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let phy_type = aurora::filetype::from_extension("phy").expect("phy type");
        let mut words: BTreeMap<(u32, &'static str), usize> = BTreeMap::new();
        let (mut total, mut sight_blind) = (0usize, 0usize);
        for (name, ty) in names.iter().filter(|(_, ty)| *ty == phy_type) {
            let Ok(bytes) = rm.get(name, *ty) else {
                continue;
            };
            let Ok(phy) = Phy::parse(&bytes) else {
                continue;
            };
            for shape in &phy.shapes {
                let kind = match shape.kind {
                    ShapeKind::Box { .. } => "box",
                    ShapeKind::Sphere { .. } => "sphere",
                    ShapeKind::Capsule { .. } => "capsule",
                    ShapeKind::Mesh => "mesh",
                };
                *words.entry((shape.groups, kind)).or_default() += 1;
                total += 1;
                if shape.groups & group::SIGHT == 0 {
                    sight_blind += 1;
                }
            }
        }
        let mut rows: Vec<_> = words.into_iter().collect();
        rows.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        for ((word, kind), n) in rows.iter().take(25) {
            eprintln!("[phy-groups] {word:#010x} {kind:7} {n}");
        }
        eprintln!("[phy-groups] {total} shapes, {sight_blind} without static or placeable tag");
        assert!(total > 20_000);
    }
}
