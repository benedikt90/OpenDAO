//! Dragon Age character morphs: head morph files (`.mor`) and the morph configuration
//! (`chargenmorphcfg.xml`).
//!
//! A `.mor` is a GFF4 file of type `MORP`. It lists the head's model parts, its tint textures and
//! a list of nodes. A node with a vertex stream (`MeshStreamVertexCount` > 0) is a morph target:
//! its vertices are absolute positions, one per base vertex. A node without one is a bone-style
//! target that carries only a translation. The C++ engine reads only the part list
//! (`Creature::loadModelsHeadMorph`) and never applies the targets.
//!
//! [`HeadMorph::apply`] blends the vertex targets linearly. Whether this matches the engine's
//! runtime blend is unverified, because the C++ does not blend morphs.

use std::collections::BTreeMap;

use aurora::gff4::{FieldType, Gff4};
use aurora::gff4_write::{self, Record, Value};
use aurora::{Error, Result};
use quick_xml::events::Event;
use quick_xml::Reader;

/// GFF4 file type of a head morph.
pub const MORPH_FILE_TYPE: u32 = u32::from_be_bytes(*b"MORP");

// Labels from src/aurora/gff4fields.h.
const LABEL_NAME: u32 = 2;
const LABEL_POSITION: u32 = 4;
const LABEL_MESH_VERTEX_COUNT: u32 = 8013;
const LABEL_MESH_VERTEX_DATA: u32 = 8024;
const LABEL_MORPH_PARTS: u32 = 23000;
const LABEL_MORPH_TINT_FILE_NAMES: u32 = 23001;
const LABEL_MORPH_NODES: u32 = 23002;
/// A node's texture overrides (`NAME`, `LABEL_TEXTURE_RESREF`) and material parameters (`NAME`,
/// `LABEL_PARAMETER_VALUES`).
const LABEL_NODE_TEXTURES: u32 = 23004;
const LABEL_TEXTURE_RESREF: u32 = 23003;
const LABEL_NODE_PARAMETERS: u32 = 23005;
const LABEL_PARAMETER_VALUES: u32 = 17;

/// One node of a head morph.
#[derive(Debug, Clone, PartialEq)]
pub struct MorphTarget {
    pub name: String,
    /// Translation stored on the node. Zero for mesh-morph nodes.
    pub translation: [f32; 3],
    /// The vertex count the file declares. Always equal to `vertices.len()`, checked at parse time.
    pub declared_vertex_count: u32,
    /// Absolute vertex positions. The fourth float of each vertex in the file is dropped.
    pub vertices: Vec<[f32; 3]>,
    /// The material's textures the head overrides on this node: the parameter name
    /// (`mml_tDiffuse`) and the texture's resref. A companion's `FaceM1` names its own face texture
    /// (Loghain's is `uh_hed_quna_0d`, Wynne's the old face), and `EyesM1` its own eye (`pn_eye_mora_0d`).
    pub textures: Vec<(String, String)>,
    /// The material's vector parameters the head sets on this node, by name: the tint colours
    /// (`mml_vTintMaskColours`, ten colours in the shader's order), the tattoo and age weights.
    pub parameters: Vec<(String, Vec<[f32; 4]>)>,
}

impl MorphTarget {
    /// The first parameter called `name` (case-insensitive).
    pub fn parameter(&self, name: &str) -> Option<&[[f32; 4]]> {
        self.parameters
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_slice())
    }

    /// Whether this is a bone-style node that moves its bone: no vertex stream, no material, and a
    /// translation. The translation is an offset of the bone's bind translation, in its parent's frame
    /// (pass 293: the offsets of `eye_Left` and the eye mesh's vertex shift agree in the head's frame).
    pub fn moves_a_bone(&self) -> bool {
        self.vertices.is_empty()
            && self.textures.is_empty()
            && self.parameters.is_empty()
            && self.translation != [0.0; 3]
    }

    /// The texture resref set for the parameter `name` (case-insensitive).
    pub fn texture(&self, name: &str) -> Option<&str> {
        self.textures
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// A parsed `.mor` head morph.
#[derive(Debug, Clone, PartialEq)]
pub struct HeadMorph {
    pub name: String,
    /// Model part resrefs, indexed as `Creature::loadModelsHeadMorph` indexes them.
    pub parts: Vec<String>,
    pub tint_files: Vec<String>,
    pub nodes: Vec<MorphTarget>,
}

impl HeadMorph {
    /// The nodes that change how the head looks: those that set a texture or a material parameter
    /// (the face, eyes, hair, beard and lashes), carry a vertex stream (`FaceM1`, `EyesM1`) or move
    /// a bone (see [`MorphTarget::moves_a_bone`]). The rest are at their defaults.
    pub fn styled_nodes(&self) -> Vec<MorphTarget> {
        self.nodes
            .iter()
            .filter(|n| {
                !n.textures.is_empty()
                    || !n.parameters.is_empty()
                    || !n.vertices.is_empty()
                    || n.moves_a_bone()
            })
            .cloned()
            .collect()
    }

    /// Parse a `.mor` file.
    pub fn parse(data: &[u8]) -> Result<HeadMorph> {
        let gff = Gff4::parse_with_type(data.to_vec(), MORPH_FILE_TYPE)?;
        let top = gff.top_level();

        let name = top.get_string(LABEL_NAME)?.unwrap_or_default();
        let parts = top.get_string_list(LABEL_MORPH_PARTS)?.unwrap_or_default();
        let tint_files = top
            .get_string_list(LABEL_MORPH_TINT_FILE_NAMES)?
            .unwrap_or_default();

        let mut nodes = Vec::new();
        for node in top.get_struct_list(LABEL_MORPH_NODES)?.unwrap_or_default() {
            let node = node.ok_or_else(|| Error::Format("MOR: null node".into()))?;
            let name = node.get_string(LABEL_NAME)?.unwrap_or_default();
            let translation = node.get_vector3(LABEL_POSITION)?.unwrap_or([0.0; 3]);
            let declared = node.get_uint(LABEL_MESH_VERTEX_COUNT)?.unwrap_or(0);
            let flat = node
                .get_f32_list(LABEL_MESH_VERTEX_DATA)?
                .unwrap_or_default();
            if flat.len() % 4 != 0 {
                return Err(Error::Format(format!(
                    "MOR: node {name}: vertex data length {} is not a multiple of 4",
                    flat.len()
                )));
            }
            let vertices: Vec<[f32; 3]> = flat
                .as_chunks::<4>()
                .0
                .iter()
                .map(|v| [v[0], v[1], v[2]])
                .collect();
            if vertices.len() as u64 != declared {
                return Err(Error::Format(format!(
                    "MOR: node {name}: declares {declared} vertices, has {}",
                    vertices.len()
                )));
            }
            let mut textures = Vec::new();
            for texture in node
                .get_struct_list(LABEL_NODE_TEXTURES)?
                .unwrap_or_default()
            {
                let Some(texture) = texture else { continue };
                let key = texture.get_string(LABEL_NAME)?.unwrap_or_default();
                let resref = texture
                    .get_string(LABEL_TEXTURE_RESREF)?
                    .unwrap_or_default();
                if !key.is_empty() && !resref.is_empty() {
                    textures.push((key, resref));
                }
            }
            let mut parameters = Vec::new();
            for parameter in node
                .get_struct_list(LABEL_NODE_PARAMETERS)?
                .unwrap_or_default()
            {
                let Some(parameter) = parameter else { continue };
                let key = parameter.get_string(LABEL_NAME)?.unwrap_or_default();
                let values = parameter
                    .get_vector_matrix_list(LABEL_PARAMETER_VALUES)?
                    .unwrap_or_default();
                let values: Vec<[f32; 4]> = values
                    .iter()
                    .filter(|v| v.len() >= 4)
                    .map(|v| [v[0], v[1], v[2], v[3]])
                    .collect();
                if !key.is_empty() {
                    parameters.push((key, values));
                }
            }
            nodes.push(MorphTarget {
                name,
                translation,
                declared_vertex_count: declared as u32,
                vertices,
                textures,
                parameters,
            });
        }

        Ok(HeadMorph {
            name,
            parts,
            tint_files,
            nodes,
        })
    }

    /// Blend the vertex targets onto `base`. `weights[i]` applies to `nodes[i]`. Targets without
    /// vertices, targets whose vertex count differs from `base`, and any extra weights are ignored.
    pub fn apply(&self, base: &[[f32; 3]], weights: &[f32]) -> Vec<[f32; 3]> {
        let targets: Vec<(&[[f32; 3]], f32)> = self
            .nodes
            .iter()
            .zip(weights)
            .map(|(node, &w)| (node.vertices.as_slice(), w))
            .collect();
        blend(base, &targets)
    }
}

/// Encode the live face in the layout of the original character creator's embedded MORP.
pub fn write_head(
    parts: &[String],
    tint_files: &[String],
    nodes: &[MorphTarget],
) -> Result<Vec<u8>> {
    fn strings(values: &[String]) -> Value {
        Value::List(
            FieldType::String,
            values.iter().cloned().map(Value::String).collect(),
        )
    }

    fn named(name: &str) -> Record {
        let mut r = Record::new();
        r.set(LABEL_NAME, Value::String(name.to_owned()));
        r
    }

    let mut saved_nodes = Vec::with_capacity(nodes.len());
    for node in nodes {
        let mut r = named(&node.name);
        r.set(LABEL_POSITION, Value::Vector3f(node.translation));
        r.set(
            LABEL_MESH_VERTEX_COUNT,
            Value::Uint32(node.vertices.len() as u32),
        );
        let positions = node
            .vertices
            .iter()
            .flat_map(|&[x, y, z]| [x, y, z, 1.0].map(Value::Float32))
            .collect();
        r.set(
            LABEL_MESH_VERTEX_DATA,
            Value::List(FieldType::Float32, positions),
        );
        let textures = node
            .textures
            .iter()
            .map(|(name, resref)| {
                let mut texture = named(name);
                texture.set(LABEL_TEXTURE_RESREF, Value::String(resref.clone()));
                Value::Struct(texture)
            })
            .collect();
        r.set(
            LABEL_NODE_TEXTURES,
            Value::List(FieldType::Struct, textures),
        );
        let parameters = node
            .parameters
            .iter()
            .map(|(name, values)| {
                let mut parameter = named(name);
                parameter.set(
                    LABEL_PARAMETER_VALUES,
                    Value::List(
                        FieldType::Vector4f,
                        values.iter().copied().map(Value::Vector4f).collect(),
                    ),
                );
                Value::Struct(parameter)
            })
            .collect();
        r.set(
            LABEL_NODE_PARAMETERS,
            Value::List(FieldType::Struct, parameters),
        );
        saved_nodes.push(Value::Struct(r));
    }
    let mut root = named("Head_Morph");
    root.set(LABEL_MORPH_PARTS, strings(parts));
    root.set(LABEL_MORPH_TINT_FILE_NAMES, strings(tint_files));
    root.set(
        LABEL_MORPH_NODES,
        Value::List(FieldType::Struct, saved_nodes),
    );
    // Only the 320-byte field definitions from an original Human Noble save are embedded.
    static SCHEMA: std::sync::OnceLock<gff4_write::Schema> = std::sync::OnceLock::new();
    let schema = SCHEMA.get_or_init(|| {
        gff4_write::Schema::parse(include_bytes!("mor_schema.bin"))
            .expect("original MORP field definitions")
    });
    gff4_write::write_with_schema(&root, schema, *b"MORP", *b"V0.1")
}

/// Linear blend: `out[i] = base[i] + sum(w * (target[i] - base[i]))`. Targets with zero weight or
/// a vertex count different from `base` are skipped.
pub fn blend(base: &[[f32; 3]], targets: &[(&[[f32; 3]], f32)]) -> Vec<[f32; 3]> {
    let mut out = base.to_vec();
    for &(target, weight) in targets {
        if weight == 0.0 || target.len() != base.len() {
            continue;
        }
        for (o, (b, t)) in out.iter_mut().zip(base.iter().zip(target)) {
            for k in 0..3 {
                o[k] += weight * (t[k] - b[k]);
            }
        }
    }
    out
}

/// `chargenmorphcfg.xml`: the resources offered per race and gender, and the colour and tattoo
/// lists.
///
/// `sections` maps each top-level element to its contents. A section with per-race children
/// (`heads`, `hairs`, `beards`) maps each race to its resource names. A section with resources
/// directly inside (`hair_colors`, ...) maps the empty key `""` to those names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MorphConfig {
    pub sections: BTreeMap<String, BTreeMap<String, Vec<String>>>,
}

impl MorphConfig {
    /// Parse `chargenmorphcfg.xml`. A leading byte order mark is accepted.
    pub fn parse(xml: &str) -> Result<MorphConfig> {
        let xml = xml.trim_start_matches('\u{feff}');
        let mut reader = Reader::from_str(xml);
        reader.config_mut().trim_text(true);

        let mut config = MorphConfig::default();
        let mut stack: Vec<String> = Vec::new();
        loop {
            let event = reader
                .read_event()
                .map_err(|e| Error::Format(format!("chargenmorphcfg.xml: {e}")))?;
            match event {
                Event::Start(e) => {
                    let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                    config.open(&stack, &name);
                    stack.push(name);
                }
                Event::Empty(e) => {
                    let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                    if name == "resource" {
                        if let Some(res) = resource_name(&e)? {
                            config.add_resource(&stack, res);
                        }
                    } else {
                        config.open(&stack, &name);
                    }
                }
                Event::End(_) => {
                    stack.pop();
                }
                Event::Eof => break,
                _ => {}
            }
        }
        Ok(config)
    }

    /// An element opens below the open elements in `stack`. `stack[0]` is the root.
    fn open(&mut self, stack: &[String], name: &str) {
        match stack {
            [_] => {
                self.sections.entry(name.to_string()).or_default();
            }
            [_, section] => {
                self.sections
                    .entry(section.clone())
                    .or_default()
                    .entry(name.to_string())
                    .or_default();
            }
            _ => {}
        }
    }

    fn add_resource(&mut self, stack: &[String], res: String) {
        match stack {
            [_, section] => self
                .sections
                .entry(section.clone())
                .or_default()
                .entry(String::new())
                .or_default()
                .push(res),
            [_, section, race] => self
                .sections
                .entry(section.clone())
                .or_default()
                .entry(race.clone())
                .or_default()
                .push(res),
            _ => {}
        }
    }

    /// Total number of `<resource>` entries across all sections.
    pub fn resource_count(&self) -> usize {
        self.sections
            .values()
            .flat_map(|races| races.values())
            .map(Vec::len)
            .sum()
    }
}

fn resource_name(e: &quick_xml::events::BytesStart<'_>) -> Result<Option<String>> {
    for attr in e.attributes() {
        let attr = attr.map_err(|err| Error::Format(format!("chargenmorphcfg.xml: {err}")))?;
        if attr.key.as_ref() == b"name" {
            return Ok(Some(String::from_utf8_lossy(&attr.value).into_owned()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_head_parses_back_to_its_parts_and_tints() {
        let parts: Vec<String> = [
            "DF_UHM_BASa_0",
            "df_uem_basa_0",
            "df_har_ha2a_0",
            "",
            "",
            "df_ulm_basa_0",
        ]
        .map(String::from)
        .to_vec();
        let tints: Vec<String> = ["t1_skn_004", "t3_eye_hzl", "t3_har_dbr"]
            .map(String::from)
            .to_vec();
        let node = MorphTarget {
            name: "FaceM1".into(),
            translation: [0.0, 0.1, 0.0],
            declared_vertex_count: 1,
            vertices: vec![[0.125, 0.25, 1.5]],
            textures: vec![("mml_tDiffuse".into(), "uh_hed_bas_0d".into())],
            parameters: vec![("mml_vTintMaskColours".into(), vec![[0.2, 0.4, 0.6, 1.0]])],
        };
        let bytes = write_head(&parts, &tints, std::slice::from_ref(&node)).unwrap();
        assert!(bytes.starts_with(b"GFF V4.0PC  MORP"));
        let head = HeadMorph::parse(&bytes).unwrap();
        assert_eq!(head.parts, parts);
        assert_eq!(head.tint_files, tints);
        assert_eq!(head.nodes, [node]);
    }

    const EPS: f32 = 1e-6;

    fn assert_points(actual: &[[f32; 3]], expected: &[[f32; 3]]) {
        assert_eq!(actual.len(), expected.len());
        for (a, e) in actual.iter().zip(expected) {
            for k in 0..3 {
                assert!((a[k] - e[k]).abs() < EPS, "{a:?} != {e:?}");
            }
        }
    }

    fn node(vertices: Vec<[f32; 3]>) -> MorphTarget {
        MorphTarget {
            name: String::new(),
            translation: [0.0; 3],
            declared_vertex_count: vertices.len() as u32,
            vertices,
            textures: Vec::new(),
            parameters: Vec::new(),
        }
    }

    /// Pass 293: the nodes that shape the head are kept with the ones that style it: a vertex
    /// stream (`FaceM1`) and a bone move (`eyeBlink_Left`), but not a bone at its rest.
    #[test]
    fn a_morphs_shape_nodes_are_kept_with_its_styled_ones() {
        let mut face = node(vec![[0.0; 3]]);
        face.name = "FaceM1".into();
        let mut lid = node(Vec::new());
        lid.name = "eyeBlink_Left".into();
        lid.translation = [0.0, 0.001, 0.0];
        let mut rest = node(Vec::new());
        rest.name = "jawBone".into();
        let mut hair = node(Vec::new());
        hair.name = "HairM1".into();
        hair.parameters = vec![("mml_vTintMaskColours".into(), vec![[1.0; 4]])];
        let head = HeadMorph {
            name: String::new(),
            parts: Vec::new(),
            tint_files: Vec::new(),
            nodes: vec![face, lid, rest, hair],
        };
        let kept: Vec<String> = head.styled_nodes().into_iter().map(|n| n.name).collect();
        assert_eq!(kept, ["FaceM1", "eyeBlink_Left", "HairM1"]);
        assert!(head.nodes[1].moves_a_bone());
        assert!(!head.nodes[0].moves_a_bone() && !head.nodes[2].moves_a_bone());
        assert!(!head.nodes[3].moves_a_bone());
    }

    #[test]
    fn zero_weight_keeps_base() {
        let base = [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]];
        let target = [[9.0, 9.0, 9.0], [9.0, 9.0, 9.0]];
        assert_points(&blend(&base, &[(&target, 0.0)]), &base);
    }

    #[test]
    fn full_weight_gives_target() {
        let base = [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]];
        let target = [[2.0, 0.0, 0.0], [1.0, 5.0, 1.0]];
        assert_points(&blend(&base, &[(&target, 1.0)]), &target);
    }

    #[test]
    fn half_weight_gives_midpoint() {
        let base = [[0.0, 0.0, 0.0]];
        let target = [[2.0, -4.0, 6.0]];
        assert_points(&blend(&base, &[(&target, 0.5)]), &[[1.0, -2.0, 3.0]]);
    }

    #[test]
    fn targets_are_additive() {
        let base = [[0.0, 0.0, 0.0]];
        let a = [[1.0, 0.0, 0.0]];
        let b = [[0.0, 2.0, 0.0]];
        let out = blend(&base, &[(&a, 0.5), (&b, 0.25)]);
        assert_points(&out, &[[0.5, 0.5, 0.0]]);
    }

    #[test]
    fn mismatched_and_empty_targets_are_skipped() {
        let base = [[1.0, 1.0, 1.0], [2.0, 2.0, 2.0]];
        let short = [[9.0, 9.0, 9.0]];
        let empty: [[f32; 3]; 0] = [];
        let out = blend(&base, &[(&short, 1.0), (&empty, 1.0)]);
        assert_points(&out, &base);
    }

    #[test]
    fn head_morph_apply_uses_nodes_in_order() {
        let morph = HeadMorph {
            name: String::new(),
            parts: Vec::new(),
            tint_files: Vec::new(),
            nodes: vec![
                node(Vec::new()),
                node(vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]),
                node(vec![[5.0, 5.0, 5.0], [5.0, 5.0, 5.0]]),
            ],
        };
        let base = [[0.0; 3], [0.0; 3]];
        // The bone node is skipped, node 1 gets weight 1, node 2 gets none, and the extra weight
        // has no node.
        let out = morph.apply(&base, &[0.7, 1.0, 0.0, 3.0]);
        assert_points(&out, &[[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
    }

    #[test]
    fn config_parses_races_and_flat_lists() {
        let xml = "\u{feff}<?xml version=\"1.0\"?>\n<morph_config>\
            <heads><human_male><resource name=\"HM_A.mop\"/><resource name=\"HM_B.mop\"/></human_male>\
            <elf_female></elf_female></heads>\
            <hair_colors><resource name =\"t3_har_wht\"/></hair_colors>\
            <skins></skins></morph_config>";
        let config = MorphConfig::parse(xml).unwrap();
        assert_eq!(config.sections.len(), 3);
        assert_eq!(
            config.sections["heads"]["human_male"],
            ["HM_A.mop".to_string(), "HM_B.mop".to_string()]
        );
        assert!(config.sections["heads"]["elf_female"].is_empty());
        assert_eq!(
            config.sections["hair_colors"][""],
            ["t3_har_wht".to_string()]
        );
        assert!(config.sections["skins"].is_empty());
        assert_eq!(config.resource_count(), 3);
    }

    /// Every `.mor` in the install. Needs `DAO_PATH`.
    #[test]
    #[ignore]
    fn all_head_morphs_parse() {
        let dir = std::env::var("DAO_PATH").expect("DAO_PATH");
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let ty = aurora::filetype::from_extension("mor").unwrap();

        let (mut total, mut empty, mut ok) = (0usize, 0usize, 0usize);
        let mut failed = Vec::new();
        let (mut nodes, mut vertex_nodes, mut vertices) = (0usize, 0usize, 0usize);
        let mut part_counts: BTreeMap<usize, usize> = BTreeMap::new();
        for (name, t) in names.iter().filter(|(_, t)| *t == ty) {
            total += 1;
            let data = rm.get(name, *t).unwrap();
            if data.is_empty() {
                empty += 1;
                continue;
            }
            match HeadMorph::parse(&data) {
                Ok(morph) => {
                    ok += 1;
                    *part_counts.entry(morph.parts.len()).or_default() += 1;
                    nodes += morph.nodes.len();
                    for n in &morph.nodes {
                        if !n.vertices.is_empty() {
                            vertex_nodes += 1;
                            vertices += n.vertices.len();
                        }
                    }
                }
                Err(e) => failed.push(format!("{name}.mor: {e}")),
            }
        }
        println!(
            "mor: {total} resources, {empty} empty, {ok} parsed, {} failed",
            failed.len()
        );
        println!("nodes: {nodes} total, {vertex_nodes} with vertex data, {vertices} vertices");
        println!("part-list lengths: {part_counts:?}");
        for f in failed.iter().take(20) {
            println!("  FAIL {f}");
        }
        assert!(
            failed.is_empty(),
            "{} head morphs failed to parse",
            failed.len()
        );
    }

    /// `chargenmorphcfg.xml` in the install. Needs `DAO_PATH`.
    #[test]
    #[ignore]
    fn morph_config_parses() {
        let dir = std::env::var("DAO_PATH").expect("DAO_PATH");
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let ty = aurora::filetype::from_extension("xml").unwrap();
        let data = rm.get("chargenmorphcfg", ty).unwrap();
        let config = MorphConfig::parse(&String::from_utf8_lossy(&data)).unwrap();
        println!(
            "chargenmorphcfg: {} sections, {} resources",
            config.sections.len(),
            config.resource_count()
        );
        for (section, races) in &config.sections {
            let summary: Vec<String> = races
                .iter()
                .map(|(r, v)| format!("{r}={}", v.len()))
                .collect();
            println!("  {section}: {}", summary.join(" "));
        }
        assert!(config.resource_count() > 0);
    }
}
