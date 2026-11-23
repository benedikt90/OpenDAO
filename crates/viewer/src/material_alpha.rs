//! Resolve a material semantic through the installed MAT and STA resources. Cache by
//! resource name within one scene loader so overrides follow the active resource index.
use crate::scene::{AlphaMode, Surface};
use aurora::resman::ResMan;
use quick_xml::{
    events::{BytesStart, Event},
    Reader,
};
use std::collections::HashMap;

const XML: u16 = 20003;

#[derive(Default)]
pub(crate) struct MaterialStates {
    classes: HashMap<String, HashMap<String, String>>,
    states: HashMap<String, Option<(Surface, bool)>>,
}

impl MaterialStates {
    pub fn resolve(&mut self, rm: &ResMan, class: &str, semantic: &str) -> Option<(Surface, bool)> {
        let classes = self
            .classes
            .entry(class.to_ascii_lowercase())
            .or_insert_with_key(|name| {
                rm.get(name, XML)
                    .ok()
                    .map(|b| semantic_states(&b))
                    .unwrap_or_default()
            });
        let semantic = if semantic.is_empty() {
            "default"
        } else {
            semantic
        };
        let state = classes.get(&semantic.to_ascii_lowercase())?;
        *self
            .states
            .entry(state.clone())
            .or_insert_with_key(|name| alpha_state(&rm.get(name, XML).ok()?))
    }
}

fn attr(tag: &BytesStart<'_>, key: &[u8]) -> Option<String> {
    let value = tag
        .attributes()
        .flatten()
        .find(|a| a.key.as_ref().eq_ignore_ascii_case(key))?;
    Some(std::str::from_utf8(&value.value).ok()?.to_ascii_lowercase())
}

fn semantic_states(bytes: &[u8]) -> HashMap<String, String> {
    let mut reader = Reader::from_reader(bytes);
    let mut states = HashMap::new();
    let mut name = None;
    let mut passes = Vec::new();
    let mut finished_technique = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(t)) if t.name().as_ref().eq_ignore_ascii_case(b"Semantic") => {
                name = attr(&t, b"Name");
                passes.clear();
                finished_technique = false;
            }
            Ok(Event::Start(t) | Event::Empty(t))
                if !finished_technique
                    && name.is_some()
                    && t.name().as_ref().eq_ignore_ascii_case(b"Pass") =>
            {
                passes.push(attr(&t, b"State"));
            }
            Ok(Event::End(t)) if t.name().as_ref().eq_ignore_ascii_case(b"Technique") => {
                finished_technique = !passes.is_empty();
            }
            Ok(Event::End(t)) if t.name().as_ref().eq_ignore_ascii_case(b"Semantic") => {
                // Inspect the preferred technique. A true multipass material
                // needs its specialized implementation rather than just its depth pass.
                if let Some(key) = name.take() {
                    if let Some(Some(first)) = passes.first() {
                        if passes.iter().all(|p| p.as_ref() == Some(first)) {
                            states.insert(key, first.clone());
                        }
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    states
}

fn alpha_state(bytes: &[u8]) -> Option<(Surface, bool)> {
    let mut reader = Reader::from_reader(bytes);
    let mut values = HashMap::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(t) | Event::Empty(t))
                if t.name().as_ref().eq_ignore_ascii_case(b"DeviceState") =>
            {
                values.insert(attr(&t, b"State")?, attr(&t, b"Value")?);
            }
            Ok(Event::Eof) => break,
            Err(_) => return None,
            _ => {}
        }
    }
    let value = |key: &str| values.get(key).map(String::as_str);
    let mode = match value("ds_alphablendenable")? {
        "false" => AlphaMode::Mask,
        "true" => match (value("ds_srcblend"), value("ds_destblend")) {
            (Some("blend_srcalpha"), Some("blend_invsrcalpha"))
                if value("ds_zwriteenable") == Some("true") =>
            {
                AlphaMode::DepthBlend
            }
            (Some("blend_srcalpha"), Some("blend_invsrcalpha")) => AlphaMode::Blend,
            (Some("blend_srcalpha"), Some("blend_one")) => AlphaMode::Add,
            _ => return None,
        },
        _ => return None,
    };
    let test = value("ds_alphatestenable") == Some("true");
    if mode == AlphaMode::Mask && !test {
        return Some((Surface::Opaque, false));
    }
    let reference = value("ds_alpharef").unwrap_or("0").parse().ok()?;
    let strict = match value("ds_alphafunc") {
        None | Some("cmp_greater") => true,
        Some("cmp_greaterequal") => false,
        _ if !test => false,
        _ => return None,
    };
    Some((
        Surface::AuthoredAlpha {
            mode,
            reference,
            strict,
            two_sided: value("ds_cullmode") == Some("cull_none"),
            glass: false,
        },
        test,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires DAO_PATH"]
    fn surface_family_census() {
        use render::model_dragonage::MaterialData;
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, names) = aurora::dao::index_dao_with_names(&game).unwrap();
        let mut states = MaterialStates::default();
        for (name, ty) in names.into_iter().collect::<std::collections::BTreeSet<_>>() {
            if ty != crate::assets::MAO {
                continue;
            }
            let n = name.to_ascii_lowercase();
            let Ok(bytes) = rm.get(&name, ty) else {
                continue;
            };
            let Ok(data) = MaterialData::parse(&bytes) else {
                continue;
            };
            let state = states.resolve(&rm, &data.material, &data.default_semantic);
            if ![
                "glass", "bottle", "window", "flask", "vial", "lens", "stained",
            ]
            .iter()
            .any(|w| n.contains(w))
                && !(data.material.eq_ignore_ascii_case("prop.mat")
                    && matches!(
                        state,
                        Some((
                            Surface::AuthoredAlpha {
                                mode: AlphaMode::Blend | AlphaMode::DepthBlend,
                                ..
                            },
                            _
                        ))
                    ))
            {
                continue;
            }
            println!(
                "{name}: class={} semantic={} state={state:?} textures={:?} floats={:?}",
                data.material, data.default_semantic, data.textures, data.floats
            );
        }
    }

    #[test]
    fn a_material_semantic_may_be_opaque_blended_or_multipass() {
        let classes = semantic_states(br#"<Material><Semantic Name="Default"><Pass State="Glass.sta"/></Semantic>
            <Semantic Name="Mask"><Pass State="Leaves.sta"/><Pass State="Leaves.sta"/></Semantic>
            <Semantic Name="Hair"><Pass State="Depth.sta"/><Pass State="Fringe.sta"/></Semantic></Material>"#);
        assert_eq!(classes["default"], "glass.sta");
        assert_eq!(classes["mask"], "leaves.sta");
        assert!(!classes.contains_key("hair"));
    }

    #[test]
    #[ignore = "requires DAO_PATH"]
    fn installed_hair_passes_match_the_rendered_core_and_fringe() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&game).unwrap();
        let material = String::from_utf8(rm.get("hairalpha.mat", XML).unwrap()).unwrap();
        for i in 1..=4 {
            assert!(material.contains(&format!("State = \"HairAlphaPass{i}.sta\"")));
        }
        let states = |i| {
            let bytes = rm.get(&format!("hairalphapass{i}.sta"), XML).unwrap();
            let mut reader = Reader::from_reader(bytes.as_slice());
            let mut out = HashMap::new();
            loop {
                match reader.read_event() {
                    Ok(Event::Start(t) | Event::Empty(t))
                        if t.name().as_ref().eq_ignore_ascii_case(b"DeviceState") =>
                    {
                        out.insert(attr(&t, b"State").unwrap(), attr(&t, b"Value").unwrap());
                    }
                    Ok(Event::Eof) => break,
                    Err(err) => panic!("{err}"),
                    _ => {}
                }
            }
            out
        };
        let p = [states(1), states(2), states(3), states(4)];
        let check = |i: usize, name: &str, value: &str| {
            assert_eq!(
                p[i].get(name).map(String::as_str),
                Some(value),
                "pass {} {name}",
                i + 1
            )
        };
        for (name, value) in [
            ("ds_alpharef", "255"),
            ("ds_alphafunc", "cmp_greaterequal"),
            ("ds_colorwritemask", "0"),
            ("ds_zwriteenable", "true"),
        ] {
            check(0, name, value);
        }
        for (name, value) in [
            ("ds_zfunc", "cmp_equal"),
            ("ds_zwriteenable", "false"),
            ("ds_cullmode", "cull_none"),
        ] {
            check(1, name, value);
        }
        for i in [2, 3] {
            for (name, value) in [
                ("ds_alphablendenable", "true"),
                ("ds_srcblend", "blend_srcalpha"),
                ("ds_destblend", "blend_invsrcalpha"),
                ("ds_zfunc", "cmp_less"),
            ] {
                check(i, name, value);
            }
        }
        check(2, "ds_cullmode", "cull_ccw");
        check(2, "ds_zwriteenable", "false");
        check(3, "ds_cullmode", "cull_cw");
        check(3, "ds_zwriteenable", "true");
    }

    #[test]
    #[ignore = "requires DAO_PATH"]
    fn installed_material_opacity_census() {
        use render::model_dragonage::MaterialData;
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, names) = aurora::dao::index_dao_with_names(&game).unwrap();
        let mut states = MaterialStates::default();
        let lash = states.resolve(&rm, "Eye.mat", "Eyelash").unwrap();
        assert_eq!(
            lash,
            (
                Surface::AuthoredAlpha {
                    mode: AlphaMode::DepthBlend,
                    reference: 20,
                    strict: true,
                    two_sided: true,
                    glass: false,
                },
                true
            )
        );
        assert_eq!(
            states.resolve(&rm, "Prop.mat", "Default"),
            Some((Surface::Opaque, false))
        );
        assert!(matches!(
            states.resolve(&rm, "Canopy.mat", "MultiplyTintL3"),
            Some((
                Surface::AuthoredAlpha {
                    mode: AlphaMode::DepthBlend,
                    reference: 128,
                    strict: false,
                    two_sided: true,
                    glass: false,
                },
                true
            ))
        ));
        assert!(matches!(
            states.resolve(&rm, "Character.mat", "AlphaNoTint"),
            Some((
                Surface::AuthoredAlpha {
                    mode: AlphaMode::DepthBlend,
                    ..
                },
                true
            ))
        ));
        let mut hair_opacity = std::collections::BTreeMap::new();
        let mut formerly_opaque = std::collections::BTreeMap::new();
        let mut counts = std::collections::BTreeMap::new();
        let mut unresolved = std::collections::BTreeMap::new();
        for (name, ty) in names.into_iter().collect::<std::collections::BTreeSet<_>>() {
            if ty != crate::assets::MAO {
                continue;
            }
            let Ok(bytes) = rm.get(&name, ty) else {
                *counts.entry("unreadable").or_insert(0usize) += 1;
                continue;
            };
            let Ok(data) = MaterialData::parse(&bytes) else {
                *counts.entry("parse failure").or_insert(0) += 1;
                continue;
            };
            if data.material.eq_ignore_ascii_case("HairAlpha.mat")
                && data.default_semantic.eq_ignore_ascii_case("Default")
            {
                hair_opacity.insert(
                    name.clone(),
                    (
                        data.floats.get("mml_fOpacityMultiplier").copied(),
                        data.vectors.get("mml_vHairParameters").copied(),
                        data.textures.get("mml_tPackedTexture").cloned(),
                        data.textures.get("mml_tTintNoise").cloned(),
                    ),
                );
            }
            let resolved = states.resolve(&rm, &data.material, &data.default_semantic);
            if matches!(resolved, Some((Surface::AuthoredAlpha { .. }, _)))
                && crate::assets::blend_of(&data.default_semantic) == (Surface::Opaque, false)
                && !data.material.eq_ignore_ascii_case("HairAlpha.mat")
            {
                *formerly_opaque
                    .entry((data.material.clone(), data.default_semantic.clone()))
                    .or_insert(0usize) += 1;
            }
            let category = match resolved {
                Some((Surface::Opaque, _)) => "opaque",
                Some((
                    Surface::AuthoredAlpha {
                        mode: AlphaMode::DepthBlend,
                        ..
                    },
                    _,
                )) => "depth blend",
                Some((
                    Surface::AuthoredAlpha {
                        mode: AlphaMode::Mask,
                        ..
                    },
                    _,
                )) => "cutout",
                Some((
                    Surface::AuthoredAlpha {
                        mode: AlphaMode::Add,
                        ..
                    },
                    _,
                )) => "additive",
                Some(_) => "blend",
                None => {
                    *unresolved
                        .entry((data.material, data.default_semantic))
                        .or_insert(0usize) += 1;
                    "fallback"
                }
            };
            *counts.entry(category).or_insert(0) += 1;
        }
        println!("Hair material inputs {hair_opacity:?}");
        println!("Previously classified as solid {formerly_opaque:?}");
        println!("Material states {counts:?}; fallback by class and semantic {unresolved:?}");
    }
}
