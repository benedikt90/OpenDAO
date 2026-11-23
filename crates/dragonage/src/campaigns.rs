//! Discovery of the campaigns and add-ins installed with Dragon Age: Origins.
//!
//! Port of `src/engines/dragonage/campaigns.cpp` (`findCampaigns`, `addCampaign` and
//! `readCampaign`). Lookups are case-insensitive, as in the C++ file helpers. Campaigns that
//! fail to read are collected in `failures` rather than aborting discovery.

use std::path::{Path, PathBuf};

use aurora::Error;

use crate::campaign::{Campaign, ManifestItem};
use crate::da2::GameVariant;

/// The campaigns found in an install, split as the C++ `Campaigns` class splits them.
#[derive(Debug, Default)]
pub struct Campaigns {
    /// Playable campaigns: the original campaign, and add-ins that do not extend another.
    pub playable: Vec<Campaign>,
    /// Add-ins that extend a playable campaign.
    pub addins: Vec<Campaign>,
    /// Campaigns that could not be read, with the path that was attempted.
    pub failures: Vec<CampaignFailure>,
}

#[derive(Debug)]
pub struct CampaignFailure {
    pub path: PathBuf,
    pub error: Error,
}

impl Campaigns {
    /// Find the campaigns under `game_dir`: `modules/single player/singleplayer.cif`, and each
    /// `addins/<name>/module/*.cif` with its `addins/<name>/manifest.xml`.
    ///
    /// Disabled campaigns are dropped without a failure, as in C++.
    pub fn discover(game_dir: &Path) -> Campaigns {
        Campaigns::discover_for(game_dir, GameVariant::Origins)
    }

    /// [`Campaigns::discover`] for the given game. Dragon Age II's single-player campaign is
    /// `modules/campaign_base/campaign_base.cif`. Its add-ins are not read yet, so none are found.
    pub fn discover_for(game_dir: &Path, variant: GameVariant) -> Campaigns {
        let settings = (variant == GameVariant::Origins)
            .then(|| original_settings(game_dir))
            .flatten();
        Self::discover_with_settings(game_dir, variant, settings.as_deref())
    }

    fn discover_with_settings(
        game_dir: &Path,
        variant: GameVariant,
        settings: Option<&Path>,
    ) -> Campaigns {
        let mut found = Campaigns::default();
        found.add_singleplayer(game_dir, variant);
        if variant == GameVariant::Origins {
            let registry = |file, root: &[u8], item: &[u8]| {
                settings
                    .and_then(|dir| find_entry(dir, file))
                    .and_then(|path| crate::campaign::registered_items(&path, root, item).ok())
            };
            let addins = registry("AddIns.xml", b"AddInsList", b"AddInItem");
            let offers = registry("Offers.xml", b"OfferList", b"OfferItem");
            found.add_extensions(game_dir, "addins", addins.as_deref());
            found.add_extensions(game_dir, "offers", offers.as_deref());
            found.addins.sort_by_key(|extension| extension.priority);
            for campaign in &mut found.playable {
                campaign.content.available = addins.as_ref().is_some_and(|list| !list.is_empty())
                    || offers.as_ref().is_some_and(|list| !list.is_empty())
                    || (addins.is_none() && !found.addins.is_empty());
                if let Some(items) = &addins {
                    for entry in items {
                        if entry
                            .get("extendedmoduleuid")
                            .is_some_and(|uid| uid.eq_ignore_ascii_case(&campaign.uid))
                            && entry.get("enabled").is_some_and(|s| s == "1")
                            && entry.get("state").is_some_and(|s| s == "2")
                        {
                            if let Some(uid) = entry.get("uid") {
                                campaign.content.enabled.insert(uid.clone());
                            }
                        }
                    }
                }
                // The scripts of an expansion ask for its own UID (Awakening: `DAO_PRC_EP_1`, 301 call sites).
                // The Origins probe says 0 there (it is no extension of "Single Player"); with the expansion
                // mounted as the played campaign the install has it, so the answer is 1 (pass 797; GUESSED:
                // the exe's list in the Awakening scope was not probed).
                if campaign.enabled && !campaign.uid.eq_ignore_ascii_case("Single Player") {
                    campaign.content.enabled.insert(campaign.uid.clone());
                }
                let mut areas = campaign
                    .areas()
                    .iter()
                    .map(|node| node.area.to_ascii_lowercase())
                    .collect();
                for extension in &found.addins {
                    if extension.extends_uid.eq_ignore_ascii_case(&campaign.uid) {
                        campaign
                            .content
                            .packages
                            .extend(extension.content.packages.iter().cloned());
                        if addins.is_none() && !extension.is_offer {
                            campaign.content.enabled.insert(extension.uid.clone());
                        }
                        if let Some(tree) = extension
                            .tree
                            .as_ref()
                            .and_then(|root| root.new_areas(&mut areas))
                        {
                            campaign
                                .tree
                                .get_or_insert_with(Default::default)
                                .children
                                .push(tree);
                        }
                    }
                }
            }
        }
        found
    }

    /// The playable campaign with this UID.
    pub fn campaign(&self, uid: &str) -> Option<&Campaign> {
        self.playable
            .iter()
            .find(|c| c.uid.eq_ignore_ascii_case(uid))
    }

    /// The add-in with this UID.
    pub fn addin(&self, uid: &str) -> Option<&Campaign> {
        self.addins.iter().find(|c| c.uid.eq_ignore_ascii_case(uid))
    }

    /// Build an isolated resource index for one playable campaign. Its declared packages precede
    /// the add-in core and module. Enabled extensions of that campaign follow in manifest order.
    pub fn mount(
        &self,
        game_dir: &Path,
        campaign: &Campaign,
    ) -> aurora::Result<(aurora::resman::ResMan, Vec<(String, u16)>)> {
        use aurora::dao::{index_campaign_dir, index_dao_campaign_with_names};

        let (mut rm, mut names) =
            index_dao_campaign_with_names(game_dir, campaign.addin_base.is_empty())?;
        let extensions = self
            .addins
            .iter()
            .filter(|c| c.extends_uid.eq_ignore_ascii_case(&campaign.uid));
        let active: Vec<_> = std::iter::once(campaign).chain(extensions).collect();
        let mut packages = Vec::new();
        for module in &active {
            for name in &module.packages {
                if name.eq_ignore_ascii_case("core")
                    || packages
                        .iter()
                        .any(|p: &String| p.eq_ignore_ascii_case(name))
                {
                    continue;
                }
                let dir = find_entry(&game_dir.join("packages"), name)
                    .filter(|p| p.is_dir())
                    .ok_or_else(|| {
                        Error::NotFound(format!("campaign {} package {name}", module.uid))
                    })?;
                names.extend(index_campaign_dir(
                    &mut rm,
                    &dir,
                    1_000 + 500 * packages.len() as u32,
                )?);
                packages.push(name.clone());
            }
        }
        let mut offer_maps = std::collections::BTreeSet::new();
        let map_type = aurora::filetype::from_extension("map").expect("registered MAPO type");
        for (i, module) in active
            .iter()
            .filter(|c| !c.addin_base.is_empty())
            .enumerate()
        {
            let dir = module
                .cif_path
                .parent()
                .and_then(Path::parent)
                .ok_or_else(|| Error::NotFound(format!("add-in {} directory", module.uid)))?;
            let priority = 10_000 + 1_000 * i as u32;
            for (sub, offset) in [("core", 0), ("module", 500)] {
                if let Some(path) = find_path(dir, sub) {
                    let mounted = index_campaign_dir(&mut rm, &path, priority + offset)?;
                    for (name, _) in mounted.iter().filter(|(_, ty)| *ty == map_type) {
                        if module.is_offer {
                            offer_maps.insert(name.clone());
                        } else {
                            offer_maps.remove(name);
                        }
                    }
                    names.extend(mounted);
                }
            }
        }
        rm.register_offer_maps_last(&offer_maps);
        names.sort_unstable();
        names.dedup();
        Ok((rm, names))
    }

    fn add_singleplayer(&mut self, game_dir: &Path, variant: GameVariant) {
        let campaign_dir = variant.campaign_dir();
        let Some(dir) = find_path(game_dir, campaign_dir) else {
            let path = game_dir.join(campaign_dir);
            self.fail(path, Error::NotFound("single player directory".into()));
            return;
        };
        let cif_name = format!("{}.cif", variant.campaign_stem());
        match find_file_recursive(&dir, &cif_name) {
            Some(cif) => self.add_for(cif, None, "", variant),
            None => self.fail(dir, Error::NotFound(cif_name)),
        }
    }

    fn add_for(
        &mut self,
        cif: PathBuf,
        manifest: Option<PathBuf>,
        addin_base: &str,
        variant: GameVariant,
    ) {
        let result = Campaign::read_for(&cif, manifest.as_deref(), addin_base, variant);
        self.add_result(cif, result);
    }

    fn add_result(&mut self, cif: PathBuf, result: aurora::Result<Campaign>) {
        match result {
            Ok(campaign) if !campaign.enabled => {}
            Ok(campaign) if campaign.is_addin() => self.addins.push(campaign),
            Ok(campaign) => self.playable.push(campaign),
            Err(error) => self.fail(cif, error),
        }
    }

    fn add_extensions(&mut self, game_dir: &Path, folder: &str, registry: Option<&[ManifestItem]>) {
        let Some(addins) = find_path(game_dir, folder) else {
            return;
        };

        for dir in sorted_entries(&addins).into_iter().filter(|p| p.is_dir()) {
            let addin_base = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            // A directory without a module CIF is not a campaign. C++ skips it silently.
            let Some(cif) = find_path(&dir, "module").and_then(|module| find_cif(&module)) else {
                continue;
            };
            let manifest = find_entry(&dir, "manifest.xml").filter(|p| p.is_file());
            let registered = registry.and_then(|items| {
                items.iter().find(|item| {
                    item.get("uid")
                        .is_some_and(|uid| uid.eq_ignore_ascii_case(&addin_base))
                })
            });
            if registered.is_some_and(|item| {
                item.get("enabled").is_some_and(|value| value == "0")
                    || item.get("state").is_some_and(|value| value != "2")
            }) {
                continue;
            }
            let result = Campaign::read_registered(
                &cif,
                manifest.as_deref(),
                &addin_base,
                GameVariant::Origins,
                registered.map(|item| (item, folder == "offers")),
            )
            .and_then(|campaign| {
                if manifest.is_none() {
                    // The combined profile registry omits archive authorization metadata.
                    // Check the module in isolation so an unreadable extension cannot
                    // prevent startup of its entire parent campaign.
                    let mut probe = aurora::resman::ResMan::new(aurora::hash::HashAlgo::Fnv64);
                    aurora::dao::index_addin(&mut probe, &dir)?;
                }
                Ok(campaign)
            });
            self.add_result(cif, result);
        }
    }

    fn fail(&mut self, path: PathBuf, error: Error) {
        self.failures.push(CampaignFailure { path, error });
    }
}

/// Find the original profile in the selected Wine/Proton installation or the native user's Documents.
pub(crate) fn original_settings(game_dir: &Path) -> Option<PathBuf> {
    const SETTINGS: &str = "Documents/BioWare/Dragon Age/Settings";
    if let Some(dir) = std::env::var_os("DAO_SETTINGS") {
        return Some(PathBuf::from(dir));
    }
    if let Ok(real) = game_dir.canonicalize() {
        if let Some(drive) = real
            .ancestors()
            .find(|p| p.file_name().is_some_and(|n| n == "drive_c"))
        {
            let users = drive.join("users");
            let user = std::env::var_os("USER").map(|name| users.join(name));
            return user
                .into_iter()
                .chain([users.join("steamuser")])
                .map(|home| home.join(SETTINGS))
                .find(|path| path.is_dir());
        }
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|home| PathBuf::from(home).join(SETTINGS))
        .filter(|dir| dir.is_dir())
}

/// Walk `rel` (components separated by `/`) below `base`, matching each name
/// case-insensitively. Returns the path if every component exists.
fn find_path(base: &Path, rel: &str) -> Option<PathBuf> {
    rel.split('/').try_fold(base.to_path_buf(), |dir, name| {
        find_entry(&dir, name).filter(|p| p.is_dir())
    })
}

/// The entry of `dir` named `name`. An exact match wins over a case-insensitive one.
pub(crate) fn find_entry(dir: &Path, name: &str) -> Option<PathBuf> {
    let entries = sorted_entries(dir);
    entries
        .iter()
        .find(|p| file_name(p) == name)
        .or_else(|| {
            entries
                .iter()
                .find(|p| file_name(p).eq_ignore_ascii_case(name))
        })
        .cloned()
}

/// The first file named `name` in `dir` or, if none, in the first subdirectory that has one.
/// Subdirectories are searched in sorted order.
fn find_file_recursive(dir: &Path, name: &str) -> Option<PathBuf> {
    let entries = sorted_entries(dir);
    if let Some(file) = entries
        .iter()
        .find(|p| p.is_file() && file_name(p).eq_ignore_ascii_case(name))
    {
        return Some(file.clone());
    }
    entries
        .iter()
        .filter(|p| p.is_dir())
        .find_map(|sub| find_file_recursive(sub, name))
}

/// The first `.cif` file directly in `dir`.
fn find_cif(dir: &Path) -> Option<PathBuf> {
    sorted_entries(dir)
        .into_iter()
        .find(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cif")))
}

/// The entries of `dir`, sorted case-insensitively by name. A missing directory is empty.
fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<PathBuf> = read.flatten().map(|e| e.path()).collect();
    entries.sort_by_cached_key(|p| file_name(p).to_lowercase());
    entries
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pass 781: the Stone Prisoner add-in (`dao_prc_cp_2`, Shale's quest) has Blowfish-encrypted ERFs; with its password the
    /// Single Player mount reads its dialogue, plot and scripts.
    #[test]
    #[ignore = "needs DAO_PATH with the Stone Prisoner add-in installed"]
    fn the_stone_prisoners_encrypted_archives_mount_in_the_origins_campaign() {
        let game = PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let campaigns = Campaigns::discover(&game);
        let origins = campaigns.campaign("Single Player").unwrap();
        let (rm, _) = campaigns.mount(&game, origins).unwrap();
        for (resource, ext) in [
            ("shale100_felix", "dlg"),
            ("shale_new", "dlg"),
            ("plt_shl100pt_main", "plo"),
            ("plt_shl000pt_main", "plo"),
            ("shl000pt_main", "ncs"),
        ] {
            let ty = aurora::filetype::from_extension(ext).unwrap();
            assert!(rm.has(resource, ty), "{resource}.{ext}");
        }
    }

    #[test]
    #[ignore = "needs the shipped Stone Prisoner and Return to Ostagar offers"]
    fn mounted_dlc_destinations_follow_original_world_map_order() {
        let game = install_dir();
        let campaigns = Campaigns::discover(&game);
        let (resources, _) = campaigns
            .mount(&game, campaigns.campaign("Single Player").unwrap())
            .unwrap();
        let maps = resources.campaign_maps();
        let index = |tag: &str| maps.iter().position(|m| m == tag).expect(tag);
        assert!(index("shl_honnleath_map") < index("shl_offer_map"));
        assert!(index("shl_offer_map") < index("kco_wide_open_world"));
    }

    #[test]
    #[ignore = "needs DAO_PATH with Awakening installed"]
    fn awakening_mount_runs_its_module_and_enters_its_entry_area() {
        use std::sync::Arc;
        let game = PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let campaigns = Campaigns::discover(&game);
        let origins = campaigns.campaign("Single Player").unwrap();
        let awakening = campaigns.campaign("DAO_PRC_EP_1").unwrap();
        let (base, _) = campaigns.mount(&game, origins).unwrap();
        let (mounted, names) = campaigns.mount(&game, awakening).unwrap();
        assert!(awakening.packages.iter().any(|p| p == "core_ep1"));
        // pass 797: the expansion's own scripts ask for its UID; the base campaign still answers 0 (probe).
        assert!(awakening.content.enabled.contains("DAO_PRC_EP_1"));
        assert!(!origins.content.enabled.contains("DAO_PRC_EP_1"));
        for (resource, ext) in [
            ("childer_p1", "utc"),
            ("gxa_module", "ncs"),
            ("gxa_default_start_area", "are"),
        ] {
            let ty = aurora::filetype::from_extension(ext).unwrap();
            assert!(!base.has(resource, ty), "base leaked {resource}.{ext}");
            assert!(mounted.has(resource, ty));
            assert!(names.binary_search(&(resource.to_string(), ty)).is_ok());
        }
        let tlk = aurora::filetype::from_extension("tlk").unwrap();
        let expansion_text =
            aurora::tlk::GffTalkTable::parse(mounted.get("dao_prc_ep_1_en-us", tlk).unwrap())
                .unwrap();
        let base_talk = crate::guibackend::load_talk_table(&base).unwrap();
        let (strref, text) = expansion_text
            .iter()
            .find(|(id, text)| !text.is_empty() && base_talk.text(*id).is_none())
            .unwrap();
        assert_eq!(
            crate::guibackend::load_talk_table(&mounted)
                .unwrap()
                .text(strref)
                .as_deref(),
            Some(text)
        );
        let rm = Arc::new(mounted);
        let mut world = crate::world::World::new(rm.clone());
        world.set_resource_names(&names);
        let module = world.load_module(awakening).unwrap();
        assert_eq!(world.object_name_text(module), "DAO_PRC_EP_1");
        assert!(world.package_loaded("CORE_EP1"));
        assert!(!world.package_loaded("Default Package"));
        assert!(!world.package_loaded("core"));
        assert_eq!(
            world.string_table_text(strref as i32).as_deref(),
            Some(text)
        );
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        assert!(world.stats().scripts.contains_key("gxa_module"));
        // pass 797: the rules read the add-in's `_gxa` sheets too: the rune recipes (`crafting_recipes_gxa`, types 20000 and
        // 20001, skill 410000) and the Awakening specialisation classes (`cla_gxa`) reach the tables
        assert_eq!(world.recipe_for("20018").map(|r| r.1), Some(410000));
        assert!(world.rules.tables().recipes.len() > 150);
        // the script-side sheets are named by their base file but merge the stem (`CLA_`, `ABI_`): the new classes 20000
        // to 20005 and the rune crafting ability 410000 are rows of them
        let classes = world.twoda("cla_data").unwrap();
        assert!(classes.find_row("ID", "20001").is_some());
        let abilities = world.twoda("abi_base").unwrap();
        assert!(abilities.find_row("ID", "410000").is_some());
        // pass 797: `gxa_module_start` makes the expansion's map primary (`GetObjectByTag("gxa_world_map")`); its 18
        // pins and its travel table load from the add-in
        {
            use crate::world_map::{set_primary_map_for_scripts, AltMap, AWAKENING_MAP};
            assert!(crate::world_map::map_handle(AWAKENING_MAP).is_some());
            let map = world.world_map_mut();
            assert!(set_primary_map_for_scripts(
                map,
                &rm,
                Some(AltMap::Awakening)
            ));
            assert_eq!(map.primary.as_ref().unwrap().pins.len(), 18);
            assert_eq!(map.primary_tag(), AWAKENING_MAP);
        }
        let node = awakening.area_node(&awakening.entry_area).unwrap();
        let area = crate::area::load_area(&rm, &node.area, &node.environment).unwrap();
        let id = world.enter_area(&area).unwrap();
        assert_eq!(world.current_area(), Some(id));
        // Native F5 initializes these campaign flags even for a Rust save with only four plot bits.
        let default_ids: Vec<_> = include_str!("../../../gaps/native-awakening-quest-defaults.tsv")
            .lines()
            .filter_map(|line| {
                let mut row = line.split('\t');
                let (guid, bit) = (row.next()?, row.next()?.parse::<i64>().ok()?);
                (row.nth(1) == Some("1")).then_some((guid, bit))
            })
            .collect();
        assert_eq!(default_ids.len(), 12);
        assert!(default_ids
            .iter()
            .all(|&(guid, bit)| world.plot_flags().get(guid, bit)));
        // The shipped gxa_prcscr exits before setting its three promotion bits
        // unless core_ep1 is mounted. The original shows all three at Vigil's Keep.
        world.resume_area_list();
        let promotion_plot = "8C54D6E02E9140089BE2EEFD9359F91C";
        for bit in [0, 1, 4] {
            assert!(world.plot_flags().get(promotion_plot, bit));
        }
        let cleared = default_ids[0];
        world.plot_flags_mut().set(cleared.0, cleared.1, false);
        let bytes = crate::das::write(
            &world
                .snapshot(crate::save_snapshot::Clock { seconds: 0 })
                .unwrap(),
        )
        .unwrap();
        let restore =
            crate::save_session::restore_from_tree(&crate::das::parse(&bytes).unwrap()).unwrap();
        assert!(restore
            .campaign_resource
            .eq_ignore_ascii_case(&awakening.uid));
        assert_eq!(restore.area, awakening.entry_area);
        let mut loaded = crate::world::World::new(rm);
        loaded.set_resource_names(&names);
        loaded.load_module(awakening).unwrap();
        loaded.restore_plots_and_variables(&restore);
        for &pair in &default_ids {
            assert_eq!(loaded.plot_flags().get(pair.0, pair.1), pair != cleared);
        }
        for bit in [0, 1, 4] {
            assert!(loaded.plot_flags().get(promotion_plot, bit));
        }
        assert_eq!(loaded.plot_flags().initialized_plots().count(), 12);
    }

    #[test]
    #[ignore = "needs DAO_PATH with the GOG Ultimate Edition offline registry"]
    fn shipped_script_content_queries_match_all_original_profile_cases() {
        use crate::script::host::{testing::invoke, DaHost};
        use nwscript::Variable;
        let game = install_dir();
        let campaigns = Campaigns::discover(&game);
        let campaign = campaigns.campaign("Single Player").unwrap();
        let (resources, names) = campaigns.mount(&game, campaign).unwrap();
        let mut world = crate::world::World::new(std::sync::Arc::new(resources));
        world.set_resource_names(&names);
        world.load_module(campaign).unwrap();
        let mut host = DaHost::dao(&mut world);
        for line in include_str!("../../../gaps/content-pack-checks.tsv")
            .lines()
            .filter(|l| !l.starts_with('#'))
        {
            let mut cells = line.split('\t');
            let id = cells.next().unwrap();
            let uid = cells.next().unwrap();
            let expected: i32 = cells.next().unwrap().parse().unwrap();
            let (name, args) = match id {
                "828" => ("GetPRCEnabled", vec![Variable::String(uid.to_owned())]),
                "836" => ("IsPRCAvailable", vec![]),
                _ => panic!("unexpected routine {id}"),
            };
            assert_eq!(
                invoke(&mut host, name, args),
                Variable::Int(expected),
                "{name}({uid})"
            );
        }
    }

    #[test]
    #[ignore = "needs the GOG install, profession packs, and registered A Tale of Orzammar"]
    fn registered_content_mounts_in_its_campaign_and_respects_the_profile_switch() {
        let game = install_dir();
        let settings = original_settings(&game).unwrap();
        let installed =
            Campaigns::discover_with_settings(&game, GameVariant::Origins, Some(&settings));
        let base = installed.campaign("Single Player").unwrap();
        let (rm, _) = installed.mount(&game, base).unwrap();
        let item = aurora::filetype::from_extension("uti").unwrap();
        assert!(rm.has("prm000im_edge_", item));
        let unique: std::collections::BTreeSet<_> = base
            .areas()
            .iter()
            .map(|node| node.area.to_lowercase())
            .collect();
        assert_eq!(unique.len(), base.areas().len());
        let tale = installed.campaign("PC_GAMER_TALE").unwrap();
        let (mounted, names) = installed.mount(&game, tale).unwrap();
        let mut world = crate::world::World::new(std::sync::Arc::new(mounted));
        world.set_resource_names(&names);
        world.load_module(tale).unwrap();
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let node = tale.area_node(&tale.entry_area).unwrap();
        let area =
            crate::area::load_area(world.resources(), &node.area, &node.environment).unwrap();
        world.enter_area(&area).unwrap();
        let saved = world
            .snapshot(crate::save_snapshot::Clock { seconds: 0 })
            .unwrap();
        let restored = crate::save_session::restore_from_tree(
            &crate::das::parse(&crate::das::write(&saved).unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(restored.area, tale.entry_area);
        assert!(restored.campaign_resource.eq_ignore_ascii_case(&tale.uid));

        // Preserve every profile record and toggle just these two registrations.
        let scratch =
            std::env::temp_dir().join(format!("dao-content-disabled-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        let mut registry = crate::campaign::registered_items(
            &find_entry(&settings, "AddIns.xml").unwrap(),
            b"AddInsList",
            b"AddInItem",
        )
        .unwrap();
        let mut xml = String::from("<AddInsList>");
        for entry in &mut registry {
            let uid = &entry["uid"];
            let enabled = if uid == "DAO_PRC_PROMO_1" || uid == "DAO_PRC_PROMO_EDG" {
                "0"
            } else {
                &entry["enabled"]
            };
            xml.push_str(&format!(
                r#"<AddInItem UID="{}" ExtendedModuleUID="{}" Enabled="{}" State="2" Format="1"/>"#,
                uid, entry["extendedmoduleuid"], enabled
            ));
        }
        xml.push_str("</AddInsList>");
        std::fs::write(scratch.join("AddIns.xml"), xml).unwrap();
        let disabled =
            Campaigns::discover_with_settings(&game, GameVariant::Origins, Some(&scratch));
        let campaign = disabled.campaign("Single Player").unwrap();
        assert!(!campaign.content.enabled.contains("DAO_PRC_PROMO_1"));
        assert!(campaign.content.enabled.contains("DAO_PRC_CP_2"));
        assert!(campaign.content.available);
        assert!(disabled.addin("DAO_PRC_PROMO_EDG").is_none());
        assert!(!disabled
            .mount(&game, campaign)
            .unwrap()
            .0
            .has("prm000im_edge_", item));
        std::fs::remove_dir_all(scratch).unwrap();
    }

    #[test]
    fn missing_install_has_failure_and_no_campaigns() {
        let found = Campaigns::discover(Path::new("/nonexistent/dao/install"));
        assert!(found.playable.is_empty());
        assert!(found.addins.is_empty());
        assert_eq!(found.failures.len(), 1);
    }

    #[test]
    fn find_path_ignores_case() {
        let dir = std::env::temp_dir().join(format!("dragonage-campaigns-{}", std::process::id()));
        let nested = dir.join("Modules").join("Single Player");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("SinglePlayer.cif"), b"").unwrap();

        assert_eq!(
            find_path(&dir, "modules/single player"),
            Some(nested.clone())
        );
        assert_eq!(
            find_file_recursive(&nested, "singleplayer.cif"),
            Some(nested.join("SinglePlayer.cif"))
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn install_dir() -> PathBuf {
        PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH to the install root"))
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn discovers_campaigns_in_install() {
        let found = Campaigns::discover(&install_dir());
        eprintln!(
            "playable campaigns: {}, add-ins: {}, failures: {}",
            found.playable.len(),
            found.addins.len(),
            found.failures.len()
        );
        for c in &found.playable {
            eprintln!("  playable \"{}\" ({} areas)", c.uid, c.areas().len());
        }
        for f in &found.failures {
            eprintln!("  FAIL {}: {}", f.path.display(), f.error);
        }
        let sp = found
            .campaign("Single Player")
            .expect("single player campaign");
        eprintln!(
            "  name: {:?}, entry area: {}, entry pos: {:?}, packages: {:?}",
            sp.name.get(0, aurora::locstring::Gender::Male),
            sp.entry_area,
            sp.entry_position,
            sp.packages
        );
        let root = sp.tree.as_ref().expect("RIM tree");
        eprintln!(
            "  tree root: \"{}\" with {} children",
            root.tag,
            root.children.len()
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn singleplayer_areas_all_load() {
        use std::collections::BTreeSet;

        use aurora::filetype;

        use crate::area::load_area;

        let game = install_dir();
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");

        let (rm, names) = found.mount(&game, campaign).unwrap();
        let nodes = campaign.areas();
        let (mut rooms, mut creatures, mut placeables, mut waypoints) = (0, 0, 0, 0);
        let mut failures = Vec::new();
        for node in &nodes {
            match load_area(&rm, &node.area, &node.environment) {
                Ok(area) => {
                    rooms += area.rooms.len();
                    creatures += area.creatures.len();
                    placeables += area.placeables.len();
                    waypoints += area.waypoints.len();
                }
                Err(e) => failures.push(format!("{} (ARL {}): {e}", node.area, node.environment)),
            }
        }

        let are = filetype::from_extension("are").unwrap();
        let indexed: BTreeSet<&str> = names
            .iter()
            .filter(|(_, t)| *t == are)
            .map(|(n, _)| n.as_str())
            .collect();
        let in_tree: BTreeSet<String> = nodes.iter().map(|n| n.area.to_lowercase()).collect();
        let only_indexed = indexed.iter().filter(|n| !in_tree.contains(**n)).count();
        let only_tree = in_tree
            .iter()
            .filter(|n| !indexed.contains(n.as_str()))
            .count();

        eprintln!("single player areas in tree: {}", nodes.len());
        eprintln!("  ARE resources indexed: {}", indexed.len());
        eprintln!(
            "  ARE indexed but not in tree: {only_indexed}, in tree but not indexed: {only_tree}"
        );
        eprintln!("  rooms: {rooms}, creatures: {creatures}, placeables: {placeables}, waypoints: {waypoints}");
        eprintln!("  failures: {}", failures.len());

        let all_creatures = || {
            nodes
                .iter()
                .filter_map(|n| load_area(&rm, &n.area, &n.environment).ok())
        };
        let with_appearance = all_creatures()
            .flat_map(|a| a.creatures)
            .filter(|c| c.appearance_data.is_some())
            .count();
        let with_equipment = all_creatures()
            .flat_map(|a| a.creatures)
            .filter(|c| !c.equipped.is_empty())
            .count();
        let with_script = all_creatures()
            .flat_map(|a| a.creatures)
            .filter(|c| c.script.is_some())
            .count();
        eprintln!(
            "  creatures with Appearance Data: {with_appearance}, with equipment: {with_equipment}, with script: {with_script}"
        );

        if let Some(area) = campaign
            .area_node("default_start_area")
            .and_then(|n| load_area(&rm, &n.area, &n.environment).ok())
        {
            eprintln!(
                "  default_start_area: env \"{}\" ({}), {} rooms, skydome \"{}\", start \"{}\"",
                area.environment,
                area.environment_name,
                area.rooms.len(),
                area.skydome,
                area.start_point
            );
            if let Some(c) = area.creatures.first() {
                eprintln!(
                    "  first creature: tag \"{}\" template \"{}\" at {:?}",
                    c.tag, c.template_resref, c.position
                );
            }
            if let Some(p) = area.placeables.first() {
                eprintln!(
                    "  first placeable: tag \"{}\" template \"{}\" at {:?}",
                    p.tag, p.template_resref, p.position
                );
            }
            if let Some(w) = area.waypoints.first() {
                eprintln!("  first waypoint: tag \"{}\" at {:?}", w.tag, w.position);
            }
        }
        for f in failures.iter().take(30) {
            eprintln!("  FAIL {f}");
        }
        assert!(
            failures.is_empty(),
            "{} areas failed to load",
            failures.len()
        );
    }
}
