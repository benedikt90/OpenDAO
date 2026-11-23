//! A Dragon Age: Origins campaign: its CIF (GFF4 V0.1) and, for add-ins, its manifest.xml.
//!
//! Port of `src/engines/dragonage/campaign.cpp`. The RIM tree is read here together with the
//! static CIF fields, where C++ reads it at load time. Resource loading is left to the caller.

use crate::det::HashMap;
use std::path::{Path, PathBuf};

use aurora::error::format_err;
use aurora::gff4::{Gff4, Struct as Gff4Struct};
use aurora::locstring::{gendered_id, Gender, Language, LocString};
use aurora::{Error, Result};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

use crate::da2::GameVariant;

const CIF_TYPE: u32 = u32::from_be_bytes(*b"CIF ");
const CIF_VERSION: u32 = u32::from_be_bytes(*b"V0.1");
// CIF fields (GFF4 field IDs from src/aurora/gff4fields.h).
const CIF_ENTRY_AREA: u32 = 17101;
const CIF_ENTRY_POSITION: u32 = 17102;
const CIF_ENTRY_ORIENTATION: u32 = 17103;
const CIF_ENTRY_SCRIPT: u32 = 17104;
const CIF_ENTRY_CLIENT_SCRIPT: u32 = 17105;
const CIF_ENTRY_AREA_LIST: u32 = 17100;
const CIF_PACKAGES_LIST: u32 = 17124;

/// Display names and descriptions, in the order of [`NAME_LANGUAGES`]. Each run of nine IDs is
/// one field per language.
const CIF_DISPLAY_NAME_FIRST: u32 = 17106;
const CIF_DESCRIPTION_FIRST: u32 = 17115;
const NAME_LANGUAGES: [Language; 9] = [
    Language::English,
    Language::French,
    Language::German,
    Language::Polish,
    Language::Russian,
    Language::Italian,
    Language::Spanish,
    Language::Hungarian,
    Language::Czech,
];

// RIM tree fields.
const RIM_TREE_ROOT_NODE: u32 = 3290;
const RIM_TREE_RIM_LIST: u32 = 3291;
const RIM_TREE_CHILD_LIST: u32 = 3292;
const RIM_TREE_NODE_TAG: u32 = 3293;
const RIM_TREE_NODE_RESREF: u32 = 3294;

/// One node of the campaign's area tree (a `RIMTree` node in the CIF).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RimNode {
    pub tag: String,
    /// The ARE resref of the area this node defines. Empty for grouping nodes.
    pub area: String,
    /// The ARL resref: the first entry of the node's RIM list.
    pub environment: String,
    /// The area RIM: the second entry of the node's RIM list.
    pub rim: String,
    /// Dragon Age II only: the FXE RIM, the third entry of the node's RIM list. Empty in Origins.
    pub fxe: String,
    pub children: Vec<RimNode>,
}

impl RimNode {
    /// Offer CIFs can repeat the entire parent campaign. Keep the first binding for
    /// each area, while retaining new descendants of repeated groups or areas.
    pub(crate) fn new_areas(&self, seen: &mut std::collections::HashSet<String>) -> Option<Self> {
        let keep_area = !self.area.is_empty() && seen.insert(self.area.to_ascii_lowercase());
        let children: Vec<_> = self
            .children
            .iter()
            .filter_map(|node| node.new_areas(seen))
            .collect();
        if !keep_area && children.is_empty() {
            return None;
        }
        Some(Self {
            tag: self.tag.clone(),
            area: if keep_area {
                self.area.clone()
            } else {
                String::new()
            },
            environment: self.environment.clone(),
            rim: self.rim.clone(),
            fxe: self.fxe.clone(),
            children,
        })
    }

    fn find_area(&self, area: &str) -> Option<&Self> {
        if !self.area.is_empty() && self.area.eq_ignore_ascii_case(area) {
            Some(self)
        } else {
            self.children.iter().find_map(|child| child.find_area(area))
        }
    }
}

/// Native content queries compare the registered UID exactly, including its case.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct CampaignContent {
    pub available: bool,
    pub enabled: std::collections::BTreeSet<String>,
    /// Named package directories mounted for this campaign. Core is always available
    /// as base resources but the original never reports it through IsPackageLoaded.
    pub packages: std::collections::BTreeSet<String>,
}

/// A campaign or add-in, read from its CIF and manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct Campaign {
    /// Unique ID. The original campaign is `"Single Player"`.
    pub uid: String,
    /// The manifest's `name` attribute: a short tag, not a display name.
    pub tag: String,
    /// Display name in each language the CIF has.
    pub name: LocString,
    pub description: LocString,
    /// UID of the playable campaign this add-in extends. Empty for playable campaigns.
    pub extends_uid: String,
    pub enabled: bool,
    pub(crate) is_offer: bool,
    pub(crate) content: CampaignContent,
    pub bioware: bool,
    pub needs_auth: bool,
    pub priority: u32,
    pub state: u32,
    pub format: u32,
    /// `EntryArea`: the area the PC starts in.
    pub entry_area: String,
    /// `EntryAreaList`.
    pub entry_area_list: String,
    pub entry_script: String,
    pub entry_client_script: String,
    pub entry_position: [f32; 3],
    pub entry_orientation: [f32; 3],
    /// `PackagesList`: the packages under `packages/` that the campaign loads.
    pub packages: Vec<String>,
    /// Folder name under `Addins/`, empty for the original campaign.
    pub addin_base: String,
    pub cif_path: PathBuf,
    pub manifest_path: Option<PathBuf>,
    /// The area tree, or `None` if the CIF has no RIM tree.
    pub tree: Option<RimNode>,
}

impl Campaign {
    /// Read a campaign from its CIF, plus its manifest for add-ins.
    ///
    /// The original campaign is recognized by its file stem `singleplayer`. Any other CIF must
    /// come with a manifest. `addin_base` is the add-in's folder name, or empty.
    pub fn read(
        cif_path: &Path,
        manifest_path: Option<&Path>,
        addin_base: &str,
    ) -> Result<Campaign> {
        Campaign::read_for(cif_path, manifest_path, addin_base, GameVariant::Origins)
    }

    /// [`Campaign::read`] for the given game. Dragon Age II names its single-player campaign
    /// `campaign_base` and lists three RIMs per area node.
    pub fn read_for(
        cif_path: &Path,
        manifest_path: Option<&Path>,
        addin_base: &str,
        variant: GameVariant,
    ) -> Result<Campaign> {
        Self::read_registered(cif_path, manifest_path, addin_base, variant, None)
    }

    pub(crate) fn read_registered(
        cif_path: &Path,
        manifest_path: Option<&Path>,
        addin_base: &str,
        variant: GameVariant,
        registration: Option<(&ManifestItem, bool)>,
    ) -> Result<Campaign> {
        let is_singleplayer =
            cif_path.file_stem().and_then(|s| s.to_str()) == Some(variant.campaign_stem());

        let mut campaign = Campaign {
            uid: String::new(),
            tag: String::new(),
            name: LocString::new(),
            description: LocString::new(),
            extends_uid: String::new(),
            enabled: false,
            is_offer: false,
            content: CampaignContent::default(),
            bioware: false,
            needs_auth: false,
            priority: u32::MAX,
            state: u32::MAX,
            format: u32::MAX,
            entry_area: String::new(),
            entry_area_list: String::new(),
            entry_script: String::new(),
            entry_client_script: String::new(),
            entry_position: [0.0; 3],
            entry_orientation: [0.0; 3],
            packages: Vec::new(),
            addin_base: addin_base.to_string(),
            cif_path: cif_path.to_path_buf(),
            manifest_path: manifest_path.map(Path::to_path_buf),
            tree: None,
        };

        if is_singleplayer {
            if manifest_path.is_some() {
                return format_err("Original campaign with a manifest.xml");
            }
            campaign.uid = variant.campaign_uid().to_string();
            campaign.enabled = true;
            campaign.state = 2;
            campaign.format = 1;
        } else if manifest_path.is_none() && registration.is_none() {
            return format_err("DLC without a manifest.xml");
        }

        read_cif(cif_path, &mut campaign, variant)?;
        if let Some(manifest) = manifest_path {
            read_manifest(manifest, &mut campaign)?;
        } else if let Some((item, offer)) = registration {
            read_item(item, offer, &mut campaign)?;
        }

        if campaign.uid.is_empty() {
            return format_err("No UID");
        }
        if campaign.state != 2 || campaign.format != 1 {
            return format_err(format!(
                "Unsupported manifest format ({}.{})",
                campaign.format, campaign.state
            ));
        }
        if campaign.extends_uid.is_empty() && campaign.entry_area.is_empty() {
            return format_err("Playable campaign without an entry area");
        }
        // The Stone Prisoner (Shale) is bundled with the GOG install; its ERF password is known (`aurora::dao`), so it needs
        // no online authorization here (pass 781). Every other authorized add-in is still refused.
        if campaign.needs_auth && !campaign.uid.eq_ignore_ascii_case("DAO_PRC_CP_2") {
            return format_err("Campaign needs authorization, which is not supported");
        }

        campaign.content.packages.extend(
            campaign
                .packages
                .iter()
                .filter(|name| !name.eq_ignore_ascii_case("core"))
                .map(|name| name.to_ascii_lowercase()),
        );
        Ok(campaign)
    }

    /// The area tree nodes that define an area, in tree order (parents before children).
    pub fn areas(&self) -> Vec<&RimNode> {
        fn walk<'a>(node: &'a RimNode, out: &mut Vec<&'a RimNode>) {
            if !node.area.is_empty() {
                out.push(node);
            }
            for child in &node.children {
                walk(child, out);
            }
        }

        let mut out = Vec::new();
        if let Some(root) = &self.tree {
            walk(root, &mut out);
        }
        out
    }

    /// The tree node that defines `area`. If several nodes define it, the first one in tree
    /// order is returned, as the C++ area map keeps the first insertion.
    pub fn area_node(&self, area: &str) -> Option<&RimNode> {
        self.tree.as_ref()?.find_area(area)
    }

    /// Whether this is an add-in that extends another campaign.
    pub fn is_addin(&self) -> bool {
        !self.extends_uid.is_empty()
    }
}

fn read_cif(path: &Path, campaign: &mut Campaign, variant: GameVariant) -> Result<()> {
    let data = std::fs::read(path)?;
    let gff = Gff4::parse_with_type(data, CIF_TYPE)?;
    if gff.type_version() != CIF_VERSION {
        return format_err(format!(
            "unsupported CIF version {}",
            tag_string(gff.type_version())
        ));
    }

    let top = gff.top_level();
    campaign.name = localized(&top, CIF_DISPLAY_NAME_FIRST)?;
    campaign.description = localized(&top, CIF_DESCRIPTION_FIRST)?;

    campaign.entry_area = top.get_string(CIF_ENTRY_AREA)?.unwrap_or_default();
    campaign.entry_area_list = top.get_string(CIF_ENTRY_AREA_LIST)?.unwrap_or_default();
    campaign.entry_script = top.get_string(CIF_ENTRY_SCRIPT)?.unwrap_or_default();
    campaign.entry_client_script = top.get_string(CIF_ENTRY_CLIENT_SCRIPT)?.unwrap_or_default();
    campaign.entry_position = top.get_vector3(CIF_ENTRY_POSITION)?.unwrap_or_default();
    campaign.entry_orientation = top.get_vector3(CIF_ENTRY_ORIENTATION)?.unwrap_or_default();
    campaign.packages = top.get_string_list(CIF_PACKAGES_LIST)?.unwrap_or_default();

    campaign.tree = match top.get_struct(RIM_TREE_ROOT_NODE)? {
        Some(root) => Some(read_node(&root, variant)?),
        None => None,
    };
    Ok(())
}

/// Read one RIM tree node and its children.
fn read_node(node: &Gff4Struct<'_>, variant: GameVariant) -> Result<RimNode> {
    let mut out = RimNode {
        tag: node.get_string(RIM_TREE_NODE_TAG)?.unwrap_or_default(),
        area: node.get_string(RIM_TREE_NODE_RESREF)?.unwrap_or_default(),
        ..RimNode::default()
    };

    let rims = node.get_string_list(RIM_TREE_RIM_LIST)?.unwrap_or_default();
    if !rims.is_empty() {
        let expected = variant.rim_list_len();
        if rims.len() != expected {
            return format_err(format!(
                "RIMList of node \"{}\" (\"{}\") with length != {expected} ({})",
                out.tag,
                out.area,
                rims.len()
            ));
        }
        out.environment = rims[0].clone();
        out.rim = rims[1].clone();
        if let Some(fxe) = rims.get(2) {
            out.fxe = fxe.clone();
        }
    }

    if let Some(children) = node.get_struct_list(RIM_TREE_CHILD_LIST)? {
        for child in children.iter().flatten() {
            out.children.push(read_node(child, variant)?);
        }
    }
    Ok(out)
}

/// Nine consecutive GFF4 string fields, one per language in [`NAME_LANGUAGES`]. Empty strings
/// are not stored.
fn localized(top: &Gff4Struct<'_>, first: u32) -> Result<LocString> {
    let mut out = LocString::new();
    for (i, language) in NAME_LANGUAGES.iter().enumerate() {
        if let Some(text) = top.get_string(first + i as u32)?.filter(|s| !s.is_empty()) {
            out.strings
                .push((gendered_id(*language as u32, Gender::Male), text));
        }
    }
    Ok(out)
}

/// Read the `AddInItem` of an add-in manifest into `campaign`.
fn read_manifest(path: &Path, campaign: &mut Campaign) -> Result<()> {
    let bytes = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&bytes);
    let manifest = parse_manifest(text.trim_start_matches('\u{feff}'))?;

    let offer = manifest.root_type == "Offer";
    if manifest.root_name != "manifest" || !(offer || manifest.root_type == "AddIn") {
        return format_err(format!(
            "Unsupported campaign manifest: \"{}\", \"{}\"",
            manifest.root_name, manifest.root_type
        ));
    }
    if !manifest.has_list {
        return format_err("Campaign manifest has no item list");
    }
    let item = match manifest.items.as_slice() {
        [] => return format_err("Campaign manifest has no item"),
        [item] => item,
        _ => return format_err("Campaign manifest has more than one item"),
    };

    read_item(item, offer, campaign)
}

pub(crate) type ManifestItem = HashMap<String, String>;

fn read_item(item: &ManifestItem, offer: bool, campaign: &mut Campaign) -> Result<()> {
    campaign.uid = attr_or(item, "uid", "");
    campaign.tag = attr_or(item, "name", "");
    campaign.extends_uid = attr_or(item, "extendedmoduleuid", "");

    if offer && campaign.extends_uid.is_empty() {
        return format_err("Offer without an extended campaign");
    }
    // Shipped OfferItem manifests omit Enabled and State. Their CIF extends the
    // named campaign and their maps and area bindings appear in original saves.
    campaign.is_offer = offer;
    campaign.enabled = parse_bool(&attr_or(item, "enabled", if offer { "1" } else { "0" }));
    campaign.bioware = parse_bool(&attr_or(item, "bioware", "0"));
    campaign.needs_auth = parse_bool(&attr_or(item, "requiresauthorization", "0"));
    campaign.priority = parse_u32(&attr_or(item, "priority", "0xFFFFFFFF"))?;
    campaign.state = parse_u32(&attr_or(
        item,
        "state",
        if offer { "2" } else { "0xFFFFFFFF" },
    ))?;
    campaign.format = parse_u32(&attr_or(item, "format", "0xFFFFFFFF"))?;
    Ok(())
}

fn attr_or(item: &HashMap<String, String>, name: &str, default: &str) -> String {
    item.get(name)
        .cloned()
        .unwrap_or_else(|| default.to_string())
}

/// Parse a manifest value as C++ `parseString` does for booleans: only the listed truthy words
/// are true, and anything else is false.
fn parse_bool(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "true" | "yes" | "y" | "on" | "1"
    )
}

/// Parse an unsigned 32-bit value with C `strtoul` base 0: `0x` is hex, a leading `0` is octal,
/// otherwise decimal.
fn parse_u32(value: &str) -> Result<u32> {
    let v = value.trim();
    let parsed = if let Some(hex) = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16)
    } else if v.len() > 1 && v.starts_with('0') {
        u32::from_str_radix(&v[1..], 8)
    } else {
        v.parse::<u32>()
    };
    parsed.map_err(|_| Error::Format(format!("can't convert \"{value}\" to an integer")))
}

/// The parts of a manifest that [`read_manifest`] checks.
struct Manifest {
    root_name: String,
    root_type: String,
    /// Whether the root has an `addinslist` child.
    has_list: bool,
    /// The attributes of each `addinitem` in the first `addinslist`.
    items: Vec<HashMap<String, String>>,
}

fn parse_manifest(xml: &str) -> Result<Manifest> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut path: Vec<String> = Vec::new();
    let mut manifest = Manifest {
        root_name: String::new(),
        root_type: String::new(),
        has_list: false,
        items: Vec::new(),
    };
    let mut lists_seen = 0usize;

    loop {
        let (element, is_start) = match reader.read_event().map_err(xml_error)? {
            Event::Start(e) => (e, true),
            Event::Empty(e) => (e, false),
            Event::End(_) => {
                path.pop();
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        // Element names are compared lowercase, as C++ parses manifests with makeLower.
        let name = String::from_utf8_lossy(element.name().as_ref()).to_ascii_lowercase();

        let (list, item) = if manifest.root_type == "Offer" {
            ("offerlist", "offeritem")
        } else {
            ("addinslist", "addinitem")
        };
        if path.is_empty() {
            manifest.root_name = name.clone();
            manifest.root_type = attributes(&element)?.remove("type").unwrap_or_default();
        } else if path.len() == 1 && path[0] == "manifest" && name == list {
            lists_seen += 1;
            manifest.has_list = true;
        } else if path.len() == 2
            && path[0] == "manifest"
            && path[1] == list
            && name == item
            && lists_seen == 1
        {
            manifest.items.push(attributes(&element)?);
        }

        if is_start {
            path.push(name);
        }
    }
    Ok(manifest)
}

/// The original profile may register an installed pack with no per-package manifest.
pub(crate) fn registered_items(path: &Path, root: &[u8], item: &[u8]) -> Result<Vec<ManifestItem>> {
    let xml = std::fs::read_to_string(path)?;
    let mut reader = Reader::from_str(xml.trim_start_matches('\u{feff}'));
    let mut depth = 0;
    let mut out = Vec::new();
    loop {
        let (element, start) = match reader.read_event().map_err(xml_error)? {
            Event::Start(e) => (e, true),
            Event::Empty(e) => (e, false),
            Event::End(_) => {
                depth -= 1;
                continue;
            }
            Event::Eof => return Ok(out),
            _ => continue,
        };
        if depth == 0 && !element.name().as_ref().eq_ignore_ascii_case(root) {
            return format_err("Wrong content registry root");
        }
        if depth == 1 && element.name().as_ref().eq_ignore_ascii_case(item) {
            out.push(attributes(&element)?);
        }
        if start {
            depth += 1;
        }
    }
}

/// Lowercase attribute names and keep the first occurrence, as the original manifest reader does.
fn attributes(element: &BytesStart<'_>) -> Result<HashMap<String, String>> {
    let mut map = HashMap::default();
    for attr in element.attributes() {
        let attr = attr.map_err(xml_error)?;
        let key = String::from_utf8_lossy(attr.key.as_ref()).to_ascii_lowercase();
        let value = attr.unescape_value().map_err(xml_error)?.into_owned();
        map.entry(key).or_insert(value);
    }
    Ok(map)
}

fn xml_error(err: impl std::fmt::Display) -> Error {
    Error::Format(format!("manifest XML: {err}"))
}

fn tag_string(id: u32) -> String {
    String::from_utf8_lossy(&id.to_be_bytes()).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_manifest_item() {
        let xml = r#"<?xml version="1.0"?>
<manifest type="AddIn">
  <addinslist>
    <addinitem uid="dao_x" name="X" extendedmoduleuid="Single Player" enabled="1"
               priority="0x10" state="2" format="1"/>
  </addinslist>
</manifest>"#;
        let m = parse_manifest(xml).unwrap();
        assert_eq!(m.root_name, "manifest");
        assert_eq!(m.root_type, "AddIn");
        assert!(m.has_list);
        assert_eq!(m.items.len(), 1);
        assert_eq!(m.items[0]["uid"], "dao_x");
        assert_eq!(m.items[0]["extendedmoduleuid"], "Single Player");
    }

    #[test]
    fn manifest_counts_items() {
        let xml = r#"<manifest type="AddIn"><addinslist>
            <addinitem uid="a"/><addinitem uid="b"/></addinslist></manifest>"#;
        let m = parse_manifest(xml).unwrap();
        assert_eq!(m.items.len(), 2);
    }

    #[test]
    fn integers_and_booleans_follow_cpp() {
        assert_eq!(parse_u32("0xFFFFFFFF").unwrap(), u32::MAX);
        assert_eq!(parse_u32("2").unwrap(), 2);
        assert_eq!(parse_u32("010").unwrap(), 8);
        assert!(parse_u32("nope").is_err());
        assert!(parse_bool("1"));
        assert!(parse_bool("Yes"));
        assert!(!parse_bool("0"));
        assert!(!parse_bool("maybe"));
    }
}
