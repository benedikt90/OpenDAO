//! Dragon Age: Origins and Dragon Age II resource indexing.
//!
//! Port of `DragonAgeEngine::initResources` (src/engines/dragonage/dragonage.cpp) and
//! `Game::loadResources` (src/engines/dragonage/game.cpp). Dragon Age II follows
//! `DragonAge2Engine::initResources` and its `Game::loadResources` (src/engines/dragonage2).
//! Hash algorithm: FNV64.
//!
//! DAO campaigns use [`index_campaign_dir`] to layer their packages, add-in directories and
//! talk tables over the base install. DAO currently selects the high-quality texture packs.
//! See `src-rs/NOTES.md`, "Dragon Age II", for that game's differences.
//!
//! `erf::Archive` keeps only each archive's resource table in memory. Resource data is read from
//! the archive's file on demand.

use crate::det::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::erf;
use crate::error::{Error, Result};
use crate::filetype;
use crate::hash::HashAlgo;
use crate::resman::{ArchiveEntry, ArchiveSource, ResMan, ResourceReader};

/// RIMs that `initResources` indexes explicitly, relative to `packages/core`, with priorities.
const MANDATORY_RIMS: &[(&str, u32)] = &[
    ("data/designerscripts.rim", 450),
    ("data/globalvfx.rim", 451),
    ("data/chargen.rim", 452),
    ("data/chargen.gpu.rim", 453),
    ("data/global.rim", 454),
    ("data/abilities/spiritform.rim", 455),
    ("data/abilities/summonwolf.rim", 456),
    ("data/abilities/mouseform.rim", 457),
    ("data/abilities/summonspider.rim", 458),
    ("data/abilities/summonbear.rim", 459),
    ("data/abilities/spiderform.rim", 460),
    ("data/abilities/golemform.rim", 461),
    ("data/abilities/bearform.rim", 462),
    ("data/abilities/burningform.rim", 463),
];

/// Dragon Age II's core RIMs that `DragonAge2Engine::initResources` indexes explicitly, relative
/// to `packages/core`, with priorities 450 to 467. Unlike Dragon Age: Origins, the abilities
/// directory is not among them.
const DA2_MANDATORY_RIMS: &[(&str, u32)] = &[
    ("data/2da.rim", 450),
    ("data/chargen.gpu.rim", 451),
    ("data/chargen.rim", 452),
    ("data/designerresources.rim", 453),
    ("data/designerscripts.rim", 454),
    ("data/global-uncompressed.rim", 455),
    ("data/global.rim", 456),
    ("data/globalani-core.rim", 457),
    ("data/globalchargen-core.rim", 458),
    ("data/globalchargendds-core.gpu.rim", 459),
    ("data/globaldds-core.gpu.rim", 460),
    ("data/globalmao-core.rim", 461),
    ("data/globalvfx-core.rim", 462),
    ("data/materialobjects.rim", 463),
    ("data/pathfindingpatches.rim", 464),
    ("data/summonwardog.gpu.rim", 465),
    ("data/summonwardog.rim", 466),
    ("data/tints.rim", 467),
];

/// `Game::loadResources` ORs this into the priority of patch archives and override files.
const PATCH_PRIORITY: u32 = 0x4000_0000;
/// Directory depth meaning "recurse without limit" (C++ uses -1).
const UNLIMITED: u32 = u32::MAX;

/// Which game's directory layout an [`Install`] follows. The two differ in the loose directories
/// that are scanned, the archive extensions that `loadResourceDir` takes, and the sound and voice
/// archives that Dragon Age II indexes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    Origins,
    Dragon2,
}

impl Layout {
    /// The archive extensions `loadResourceDir` indexes. Dragon Age II also takes `.rimp` patches.
    fn resource_dir_exts(self) -> &'static [&'static str] {
        match self {
            Layout::Origins => &["erf"],
            Layout::Dragon2 => &["erf", "rimp"],
        }
    }

    /// The loose directories `Game::loadResources` scans, relative to the game directory, with
    /// their depth and priority offset, in the order the C++ indexes them.
    fn loose_dirs(self) -> &'static [(&'static str, u32, u32)] {
        match self {
            Layout::Origins => &[
                ("data", 0, 10),
                ("data/abilities", 0, 11),
                ("data/movies", 0, 12),
                ("data/talktables", 0, 13),
                ("data/cursors", 0, 14),
                ("textures", UNLIMITED, 15),
                ("audio", UNLIMITED, 16),
                ("env", UNLIMITED, 17),
                ("patch", 0, 18),
            ],
            Layout::Dragon2 => &[
                ("data", 0, 10),
                ("data/movies", 0, 11),
                ("data/talktables", 0, 12),
                ("data/cursors", 0, 13),
                ("textures", UNLIMITED, 14),
                ("audio", UNLIMITED, 15),
                ("env", UNLIMITED, 16),
                ("patch", 0, 17),
            ],
        }
    }
}

/// How one game's install directory is laid out, and which core RIMs it indexes explicitly.
struct Install {
    layout: Layout,
    /// Core RIMs indexed explicitly at these priorities, relative to `packages/core`.
    mandatory: &'static [(&'static str, u32)],
    /// The single-player campaign directory, relative to the install root.
    campaign: &'static str,
    /// Speech language. Its waveform banks and facial animations share `audio/vo/<language>`.
    language: &'static str,
}

static ORIGINS: Install = Install {
    layout: Layout::Origins,
    mandatory: MANDATORY_RIMS,
    campaign: "modules/single player",
    language: "en-us",
};

static DRAGON2: Install = Install {
    layout: Layout::Dragon2,
    mandatory: DA2_MANDATORY_RIMS,
    campaign: "modules/campaign_base",
    language: "en-us",
};

/// Index every resource of a Dragon Age: Origins install, returning the resource manager.
///
/// `game_dir` is the install root, containing `packages/` and `modules/`. Optional directories
/// and their contents may be absent. The core RIMs in [`MANDATORY_RIMS`] must exist.
pub fn index_dao(game_dir: &Path) -> Result<ResMan> {
    let mut rm = ResMan::new(HashAlgo::Fnv64);
    index_install(&mut rm, game_dir, &ORIGINS, true)?;
    Ok(rm)
}

/// [`index_dao`], also returning the sorted, unique `(name, type_id)` of every named resource
/// and loose file that was indexed. The name is lowercase, without extension.
pub fn index_dao_with_names(game_dir: &Path) -> Result<(ResMan, Vec<(String, u16)>)> {
    index_dao_campaign_with_names(game_dir, true)
}

/// The expansion and stand-alone plot managers enumerate core and their own packages.
/// Other shared resources still use the game's normal search order.
pub fn index_dao_campaign_with_names(
    game_dir: &Path,
    base_campaign: bool,
) -> Result<(ResMan, Vec<(String, u16)>)> {
    let mut rm = ResMan::new(HashAlgo::Fnv64);
    let names = index_install(&mut rm, game_dir, &ORIGINS, base_campaign)?;
    Ok((rm, names))
}

/// Index every resource of a Dragon Age II install, returning the resource manager.
///
/// `game_dir` is the install root, containing `packages/` and `modules/campaign_base`. The core
/// RIMs in [`DA2_MANDATORY_RIMS`] must exist. A Dragon Age: Origins install is an error.
pub fn index_da2(game_dir: &Path) -> Result<ResMan> {
    let mut rm = ResMan::new(HashAlgo::Fnv64);
    index_install(&mut rm, game_dir, &DRAGON2, true)?;
    Ok(rm)
}

/// [`index_da2`], also returning the sorted, unique `(name, type_id)` of every named resource
/// and loose file that was indexed, as [`index_dao_with_names`] does.
pub fn index_da2_with_names(game_dir: &Path) -> Result<(ResMan, Vec<(String, u16)>)> {
    let mut rm = ResMan::new(HashAlgo::Fnv64);
    let names = index_install(&mut rm, game_dir, &DRAGON2, true)?;
    Ok((rm, names))
}

/// The ERF password of `Addins/dao_prc_cp_2` (The Stone Prisoner: Shale's dialogues, plots, creatures and area), found in pass 781:
/// the MD5 digest in its 35 ERF headers (4787a728...00fc) is that of the decimal text. The exe takes the cipher state through a
/// virtual call (0x4f1df0, a 0x1058-byte memcpy) and the source of that state was not traced; the other add-ins' digests are
/// not listed here (pass 781 found their numbers too, left out: only Shale's was asked for).
const ADDIN_ERF_PASSWORDS: &[&[u8]] = &[b"50994487"];

/// Index a campaign addin's `core` and `module` directories into `rm`, as
/// `Campaign::loadResources` does. `addin_dir` is e.g. `<install>/Addins/<name>`.
pub fn index_addin(rm: &mut ResMan, addin_dir: &Path) -> Result<()> {
    index_addin_with_names(rm, addin_dir).map(|_| ())
}

/// The add-in's core and module, above the base game and its packages.
pub fn index_addin_with_names(rm: &mut ResMan, addin_dir: &Path) -> Result<Vec<(String, u16)>> {
    let mut names = index_campaign_dir(rm, &addin_dir.join("core"), 10_000)?;
    names.extend(index_campaign_dir(rm, &addin_dir.join("module"), 10_500)?);
    names.sort_unstable();
    names.dedup();
    Ok(names)
}

/// Index a package for the resource inspection tools.
pub fn index_package_with_names(
    rm: &mut ResMan,
    game_dir: &Path,
    name: &str,
) -> Result<Vec<(String, u16)>> {
    index_campaign_dir(rm, &game_dir.join("packages").join(name), 9_000)
}

/// Mount a DAO package or one half of an add-in at its campaign priority.
pub fn index_campaign_dir(
    rm: &mut ResMan,
    dir: &Path,
    priority: u32,
) -> Result<Vec<(String, u16)>> {
    let mut ix = Indexer::new(rm, &ORIGINS);
    ix.index_game_dir(dir, priority)?;
    let names = ix.into_names();
    rm.register_campaign_resources(&names);
    Ok(names)
}

fn index_install(
    rm: &mut ResMan,
    game_dir: &Path,
    install: &'static Install,
    include_campaign_plots: bool,
) -> Result<Vec<(String, u16)>> {
    check_install(game_dir, install)?;
    rm.set_root(game_dir);

    let core = game_dir.join("packages/core");
    let mut ix = Indexer::new(rm, install);

    // Loose scans must not read these: they are indexed explicitly below at higher priority.
    for (rel, _) in install.mandatory {
        ix.claimed.insert(core.join(rel));
    }

    ix.index_game_dir(&core, 0)?;
    for (rel, priority) in install.mandatory {
        ix.open_archive(&core.join(rel), *priority)?;
    }
    let core_end = ix.names.len();
    ix.index_game_dir(&game_dir.join(install.campaign), 500)?;
    if !include_campaign_plots {
        let plot_type = filetype::from_extension("plo").expect("DAO plot type");
        let mut campaign_names = ix.names.split_off(core_end);
        campaign_names.retain(|(_, ty)| *ty != plot_type);
        ix.names.extend(campaign_names);
    }

    Ok(ix.into_names())
}

/// Dragon Age II needs its campaign directory. A Dragon Age: Origins install is named in the
/// error, since the two are easy to mix up. Dragon Age: Origins itself accepts any directory.
fn check_install(game_dir: &Path, install: &Install) -> Result<()> {
    if install.layout == Layout::Origins || game_dir.join(install.campaign).is_dir() {
        return Ok(());
    }

    let dir = game_dir.display();
    if game_dir.join("modules/single player").is_dir() {
        return Err(Error::Format(format!(
            "{dir} is a Dragon Age: Origins install (modules/single player), not Dragon Age II"
        )));
    }
    Err(Error::NotFound(format!(
        "{dir}: no {} directory, so not a Dragon Age II install",
        install.campaign
    )))
}

/// Adapter from the ERF reader's resource table to the resource manager's archive trait.
/// Names are kept only when the archive stores them, and unknown types are skipped.
impl ArchiveSource for erf::Archive {
    fn entries(&self) -> Vec<ArchiveEntry> {
        self.resources()
            .iter()
            .filter(|r| r.type_id != erf::FILE_TYPE_NONE)
            .map(|r| ArchiveEntry {
                name: (!r.name.is_empty()).then(|| r.name.clone()),
                type_id: r.type_id,
                hash: r.name_hash,
                index: r.index,
            })
            .collect()
    }

    fn read(&self, index: usize) -> Result<Vec<u8>> {
        erf::Archive::read(self, index)
    }

    fn size(&self, index: usize) -> Result<u64> {
        let size = erf::Archive::resource_size(self, index)
            .ok_or_else(|| Error::NotFound(format!("archive resource index {index}")))?;
        Ok(u64::from(size))
    }
}

/// A loose file in a game directory, read on demand.
struct LooseFile {
    name: String,
    type_id: u16,
    path: PathBuf,
}

struct LooseFiles(Vec<LooseFile>);

impl ArchiveSource for LooseFiles {
    fn entries(&self) -> Vec<ArchiveEntry> {
        self.0
            .iter()
            .enumerate()
            .map(|(index, f)| ArchiveEntry {
                name: Some(f.name.clone()),
                type_id: f.type_id,
                hash: None,
                index,
            })
            .collect()
    }

    fn read(&self, index: usize) -> Result<Vec<u8>> {
        let file = self
            .0
            .get(index)
            .ok_or_else(|| Error::NotFound(format!("loose file index {index}")))?;
        Ok(std::fs::read(&file.path)?)
    }

    fn open(&self, index: usize) -> Result<Box<dyn ResourceReader>> {
        let file = self
            .0
            .get(index)
            .ok_or_else(|| Error::NotFound(format!("loose file index {index}")))?;
        Ok(Box::new(std::fs::File::open(&file.path)?))
    }

    fn supports_partial_reads(&self, index: usize) -> bool {
        index < self.0.len()
    }

    fn size(&self, index: usize) -> Result<u64> {
        let file = self
            .0
            .get(index)
            .ok_or_else(|| Error::NotFound(format!("loose file index {index}")))?;
        Ok(std::fs::metadata(&file.path)?.len())
    }
}

struct Indexer<'a> {
    rm: &'a mut ResMan,
    names: Vec<(String, u16)>,
    /// Archive paths indexed by an explicit call, which loose scans skip.
    claimed: HashSet<PathBuf>,
    install: &'static Install,
}

impl<'a> Indexer<'a> {
    fn new(rm: &'a mut ResMan, install: &'static Install) -> Self {
        Indexer {
            rm,
            names: Vec::new(),
            claimed: HashSet::default(),
            install,
        }
    }

    fn into_names(mut self) -> Vec<(String, u16)> {
        self.names.sort_unstable();
        self.names.dedup();
        self.names
    }

    fn add_archive(&mut self, source: Arc<dyn ArchiveSource>, priority: u32) {
        self.rm.index_archive(source, priority, |name, type_id| {
            self.names.push((name, type_id));
        });
    }

    fn open_archive(&mut self, path: &Path, priority: u32) -> Result<()> {
        let mut opened = erf::Archive::open_path(path);
        // An add-in's ERFs are Blowfish-encrypted (V2.2 flags 0x21) with one password per add-in, checked against the
        // header's MD5 digest, so a wrong entry here is refused, never misread.
        if opened.is_err() {
            for password in ADDIN_ERF_PASSWORDS {
                if let Ok(archive) = erf::Archive::open_path_with_password(path, password) {
                    opened = Ok(archive);
                    break;
                }
            }
        }
        let archive = opened.map_err(|e| {
            let msg = format!("{}: {e}", path.display());
            match e {
                Error::Io(_) => Error::NotFound(msg),
                _ => Error::Format(msg),
            }
        })?;
        self.add_archive(Arc::new(archive), priority);
        Ok(())
    }

    /// Index the ERFs of `paths` at consecutive priorities, as `loadResourceDir` does.
    fn open_archives(&mut self, paths: &[PathBuf], mut priority: u32) -> Result<()> {
        for path in paths {
            self.open_archive(path, priority)?;
            priority += 1;
        }
        Ok(())
    }

    /// `Game::loadResources`: index one install or addin directory at `priority`.
    fn index_game_dir(&mut self, dir: &Path, priority: u32) -> Result<()> {
        let layout = self.install.layout;
        let data = dir.join("data");
        let abilities = data.join("abilities");
        let patch = dir.join("patch");

        // The archives below are indexed explicitly at higher priority, so claim them first.
        let exts = layout.resource_dir_exts();
        let data_erfs = archive_files(&data, exts)?;
        let ability_erfs = archive_files(&abilities, exts)?;
        let patch_erfs = archive_files(&patch, exts)?;
        // `loadTexturePack` with the high quality: the ERFs of `textures/high` at priority + 300,
        // above the data archives. The medium pack is not chosen (the loose scan of `textures`
        // still opens it, at its own low priority, as the game does).
        let texture_erfs = match layout {
            Layout::Origins => archive_files(&dir.join("textures/high"), exts)?,
            Layout::Dragon2 => Vec::new(),
        };
        // Dragon Age II indexes its sound archives at one priority, and the voice archives of
        // its language at the next. Origins has neither.
        let (sound_erfs, vo_erfs) = match layout {
            Layout::Origins => (Vec::new(), Vec::new()),
            Layout::Dragon2 => {
                let vo = dir.join("audio/vo").join(self.install.language).join("vo");
                (
                    archive_files(&dir.join("audio/sound"), &["erf", "rim", "rimp"])?,
                    archive_files(&vo, &["erf", "rim", "rimp"])?,
                )
            }
        };
        self.claimed.extend(
            data_erfs
                .iter()
                .chain(&ability_erfs)
                .chain(&patch_erfs)
                .chain(&texture_erfs)
                .chain(&sound_erfs)
                .chain(&vo_erfs)
                .cloned(),
        );

        for &(rel, depth, offset) in layout.loose_dirs() {
            self.index_loose(&dir.join(rel), depth, priority + offset)?;
        }

        self.open_archives(&data_erfs, priority + 100)?;
        self.open_archives(&ability_erfs, priority + 200)?;
        self.open_archives(&texture_erfs, priority + 300)?;
        for path in &sound_erfs {
            self.open_archive(path, priority + 300)?;
        }
        for path in &vo_erfs {
            self.open_archive(path, priority + 301)?;
        }
        self.open_archives(&patch_erfs, PATCH_PRIORITY | priority)?;

        self.index_loose(
            &dir.join("override"),
            UNLIMITED,
            PATCH_PRIORITY | (priority + 499),
        )
    }

    /// `indexOptionalDirectory` with no glob. Archives found here are indexed too, since the
    /// game does the same and they may be the only copy of their resources.
    fn index_loose(&mut self, dir: &Path, depth: u32, priority: u32) -> Result<()> {
        let mut files = Vec::new();
        collect_files(dir, depth, &mut files)?;

        let mut loose = Vec::new();
        let localized_voice = self.install.layout == Layout::Origins && dir.ends_with("audio");
        for path in files {
            // These packs reuse resrefs across languages. Keep the voice bank and FaceFX archive
            // on the same locale so directory order cannot pair one recording with another's curves.
            if localized_voice
                && path
                    .strip_prefix(dir)
                    .ok()
                    .and_then(voice_locale)
                    .is_some_and(|locale| !locale.eq_ignore_ascii_case(self.install.language))
            {
                continue;
            }
            let Some(type_id) = path
                .extension()
                .and_then(|e| e.to_str())
                .and_then(filetype::from_extension)
            else {
                continue;
            };
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };

            if is_archive(type_id) {
                if !self.claimed.contains(&path) {
                    self.open_archive(&path, priority)?;
                }
                continue;
            }

            loose.push(LooseFile {
                name: stem.to_lowercase(),
                type_id,
                path,
            });
        }

        if !loose.is_empty() {
            self.add_archive(Arc::new(LooseFiles(loose)), priority);
        }
        Ok(())
    }
}

/// The locale under `audio/vo/<language>-<region>`. Audio outside those packs is shared.
fn voice_locale(audio_path: &Path) -> Option<&str> {
    let mut parts = audio_path.iter();
    if !parts.next()?.to_str()?.eq_ignore_ascii_case("vo") {
        return None;
    }
    let locale = parts.next()?.to_str()?;
    let (language, region) = locale.split_once('-')?;
    [language, region]
        .into_iter()
        .all(|part| part.len() == 2 && part.bytes().all(|letter| letter.is_ascii_alphabetic()))
        .then_some(locale)
}

fn is_archive(type_id: u16) -> bool {
    filetype::from_extension("erf") == Some(type_id)
        || filetype::from_extension("rim") == Some(type_id)
}

/// The files in `dir` and, down to `depth` levels, its subdirectories. Missing directories are
/// empty. Each directory is listed in directory-iterator order, subdirectories where they occur.
fn collect_files(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }

    // Unsorted: `FileList::addDirectory` keeps the order the directory iterator returns, and the
    // last file of equal priority wins a lookup, so the order decides which copy is used.
    let entries = std::fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<PathBuf>>>()?;

    for path in entries {
        if path.is_dir() {
            if depth > 0 {
                collect_files(&path, depth - 1, out)?;
            }
        } else {
            out.push(path);
        }
    }
    Ok(())
}

/// The `.erf` files directly in `dir`, sorted case-insensitively: what Origins' `loadResourceDir`
/// indexes. `index_game_dir` uses [`archive_files`] with the layout's extensions.
#[cfg(test)]
fn erf_files(dir: &Path) -> Result<Vec<PathBuf>> {
    archive_files(dir, &["erf"])
}

/// The files directly in `dir` whose extension is one of `exts` (case-insensitive), sorted
/// case-insensitively by name. Missing directories are empty.
fn archive_files(dir: &Path, exts: &[&str]) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    collect_files(dir, 0, &mut files)?;
    files.retain(|p| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| exts.iter().any(|x| e.eq_ignore_ascii_case(x)))
    });
    files.sort_by_cached_key(|p| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    });
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_install_is_an_error() {
        assert!(index_dao(Path::new("/nonexistent/dao/install")).is_err());
    }

    /// `loadResourceDir` indexes the ERFs of a directory in case-insensitive name order, and each
    /// one's priority follows that order, so `erf_files` must sort.
    #[test]
    fn erf_files_are_sorted_case_insensitively() {
        let dir = std::env::temp_dir().join(format!("erf-order-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["b.erf", "A.erf", "c.txt", "a2.ERF"] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let names: Vec<String> = erf_files(&dir)
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names, ["A.erf", "a2.ERF", "b.erf"]);
    }

    fn install_dir() -> PathBuf {
        PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH to the install root"))
    }

    fn type_of(ext: &str) -> u16 {
        filetype::from_extension(ext).expect("known extension")
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn indexes_install() {
        let (rm, names) = index_dao_with_names(&install_dir()).unwrap();
        let count = |ext: &str| names.iter().filter(|(_, t)| *t == type_of(ext)).count();
        eprintln!("total unique named resources: {}", names.len());
        eprintln!("ResMan keys: {}", rm.len());
        for ext in ["gda", "mao", "mmh", "tlk", "dds", "rim", "erf"] {
            eprintln!("  .{ext}: {}", count(ext));
        }

        assert!(rm.has("2da_base", type_of("gda")), "2da_base.gda missing");
        assert!(
            rm.has("arena2_25_lc", type_of("mmh")),
            "arena2_25_lc.mmh missing"
        );
        assert!(
            rm.has("core_en-us", type_of("tlk")),
            "core_en-us.tlk missing"
        );
    }

    /// Every .gda and .mmh in the install is GFF4, and every .mao is XML.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn gff4_resources_parse() {
        use crate::gff4::Gff4;

        let (rm, names) = index_dao_with_names(&install_dir()).unwrap();
        let gff_types = [type_of("gda"), type_of("mmh")];
        let mut ok = 0usize;
        let mut failures = Vec::new();
        for (name, type_id) in names.iter().filter(|(_, t)| gff_types.contains(t)) {
            match rm.get(name, *type_id).and_then(Gff4::parse) {
                Ok(_) => ok += 1,
                Err(e) => failures.push(format!("{name}{}: {e}", filetype::extension(*type_id))),
            }
        }
        eprintln!("GFF4 (.gda, .mmh) parsed: {ok}, failed: {}", failures.len());
        for f in failures.iter().take(20) {
            eprintln!("  FAIL {f}");
        }

        let mao = type_of("mao");
        let (mut xml, mut not_xml) = (0usize, Vec::new());
        for (name, _) in names.iter().filter(|(_, t)| *t == mao) {
            let data = rm.get(name, mao).unwrap();
            let body = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&data);
            if body.trim_ascii_start().starts_with(b"<?xml") {
                xml += 1;
            } else {
                let head: Vec<u8> = data.iter().copied().take(24).collect();
                not_xml.push(format!("{name} ({} bytes, head {head:02x?})", data.len()));
            }
        }
        eprintln!(".mao XML: {xml}, not XML: {}", not_xml.len());

        assert!(
            failures.is_empty(),
            "{} GFF4 resources failed to parse",
            failures.len()
        );
        assert!(
            not_xml.is_empty(),
            "{} .mao files are not XML: {not_xml:?}",
            not_xml.len()
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn core_talk_table_parses() {
        use crate::gff4::Gff4;

        // DA:O talk tables are GFF4 files of type "TLK ", not the NWN-style TLK that tlk.rs reads.
        let path = install_dir().join("packages/core/data/talktables/core_en-us.tlk");
        let data = std::fs::read(&path).unwrap();
        let tlk_type = u32::from_be_bytes(*b"TLK ");
        let gff = Gff4::parse_with_type(data, tlk_type).unwrap();
        let fields = gff.top_level().fields().unwrap().len();
        eprintln!("core_en-us.tlk: GFF4 type TLK, {fields} top-level fields");
        assert!(fields > 0);
    }
}

/// Dragon Age II indexing against synthetic installs. Each archive is a V3.0 ERF built here, so
/// the tests need no game data.
#[cfg(test)]
mod da2_tests {
    use std::fs;

    use super::*;
    use crate::erf::fnv64;

    /// A plain V3.0 archive holding `entries`, each a name with its extension and its bytes.
    fn v30_archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut strings = Vec::new();
        let mut name_offsets = Vec::new();
        for (name, _) in entries {
            name_offsets.push(strings.len() as i32);
            strings.extend_from_slice(name.as_bytes());
            strings.push(0);
        }

        let mut out = Vec::new();
        out.extend_from_slice(b"E\0R\0F\0 \0V\x003\0.\x000\0"); // V3.0 magic, UTF-16LE
        out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // flags: no encryption, no compression
        out.extend_from_slice(&0u32.to_le_bytes()); // module id
        out.extend_from_slice(&[0u8; 16]); // password digest
        out.extend_from_slice(&strings); // the resource list follows, at 0x30 + string table size

        let mut data_offset = out.len() + 28 * entries.len();
        let (mut list, mut data) = (Vec::new(), Vec::new());
        for ((name, bytes), name_offset) in entries.iter().zip(name_offsets) {
            list.extend_from_slice(&name_offset.to_le_bytes());
            list.extend_from_slice(&fnv64(name).to_le_bytes());
            list.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // type hash: not a known type
            list.extend_from_slice(&(data_offset as u32).to_le_bytes());
            list.extend_from_slice(&(bytes.len() as u32).to_le_bytes()); // packed size
            list.extend_from_slice(&(bytes.len() as u32).to_le_bytes()); // unpacked size
            data.extend_from_slice(bytes);
            data_offset += bytes.len();
        }
        out.extend(list);
        out.extend(data);
        out
    }

    /// A scratch directory, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let dir =
                std::env::temp_dir().join(format!("aurora-da2-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        fn write(&self, rel: &str, bytes: &[u8]) {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }

        fn root(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn ty(ext: &str) -> u16 {
        filetype::from_extension(ext).expect("known extension")
    }

    /// A Dragon Age II install with every core RIM (the first holds `2da_base.gda`) and an
    /// empty campaign directory.
    fn da2_install(scratch: &Scratch) {
        for (i, (rel, _)) in DA2_MANDATORY_RIMS.iter().enumerate() {
            let entries: Vec<(&str, &[u8])> = if i == 0 {
                vec![("2da_base.gda", b"core-2da")]
            } else {
                vec![("core_filler.txt", b"x")]
            };
            scratch.write(&format!("packages/core/{rel}"), &v30_archive(&entries));
        }
        scratch.write("modules/campaign_base/readme.txt", b"");
    }

    /// A Dragon Age: Origins install with its 14 core RIMs.
    fn dao_install(scratch: &Scratch) {
        for (rel, _) in MANDATORY_RIMS {
            scratch.write(
                &format!("packages/core/{rel}"),
                &v30_archive(&[("core_filler.txt", b"x")]),
            );
        }
        scratch.write("modules/single player/readme.txt", b"");
    }

    #[test]
    fn campaign_packages_and_addin_module_override_lower_layers() {
        let scratch = Scratch::new("campaign-priorities");
        dao_install(&scratch);
        for (dir, value) in [
            ("packages/core", "base"),
            ("packages/one", "one"),
            ("packages/two", "two"),
            ("Addins/example/core", "core"),
            ("Addins/example/module", "module"),
        ] {
            scratch.write(&format!("{dir}/data/shared.utc"), value.as_bytes());
        }
        let (mut rm, _) = index_dao_with_names(scratch.root()).unwrap();
        assert_eq!(rm.get("shared", ty("utc")).unwrap(), b"base");
        for (dir, priority, expected) in [
            ("packages/one", 1000, "one"),
            ("packages/two", 1500, "two"),
            ("Addins/example/core", 10000, "core"),
            ("Addins/example/module", 10500, "module"),
        ] {
            index_campaign_dir(&mut rm, &scratch.root().join(dir), priority).unwrap();
            assert_eq!(rm.get("shared", ty("utc")).unwrap(), expected.as_bytes());
        }
    }

    #[test]
    fn da2_campaign_archive_overrides_core_archive() {
        let scratch = Scratch::new("order");
        da2_install(&scratch);
        scratch.write(
            "modules/campaign_base/data/camp.erf",
            &v30_archive(&[("2da_base.gda", b"campaign-2da")]),
        );
        scratch.write("packages/core/data/loose_core.gda", b"loose");

        let (rm, names) = index_da2_with_names(scratch.root()).unwrap();
        assert_eq!(rm.get("2da_base", ty("gda")).unwrap(), b"campaign-2da");
        assert!(
            rm.has("loose_core", ty("gda")),
            "loose core data is indexed"
        );
        assert!(names.contains(&("2da_base".to_string(), ty("gda"))));
        assert!(
            names.windows(2).all(|w| w[0] < w[1]),
            "names are sorted and unique"
        );
    }

    /// `loadTexturePack` takes `textures/high` at priority 300, above the data archives (100 up);
    /// the medium pack is not chosen over them (it is only in the loose scan, at 15).
    #[test]
    fn high_texture_pack_overrides_data_and_medium_packs() {
        let scratch = Scratch::new("texpack");
        dao_install(&scratch);
        scratch.write(
            "packages/core/data/a.erf",
            &v30_archive(&[("tex.dds", b"data")]),
        );
        scratch.write(
            "packages/core/textures/high/texturepack.erf",
            &v30_archive(&[("tex.dds", b"high"), ("high_only.dds", b"high")]),
        );
        scratch.write(
            "packages/core/textures/medium/texturepack.erf",
            &v30_archive(&[("tex.dds", b"medium"), ("medium_only.dds", b"medium")]),
        );

        let rm = index_dao(scratch.root()).unwrap();
        assert_eq!(rm.get("tex", ty("dds")).unwrap(), b"high");
        assert_eq!(rm.get("high_only", ty("dds")).unwrap(), b"high");
        assert_eq!(rm.get("medium_only", ty("dds")).unwrap(), b"medium");
    }

    #[test]
    fn da2_patch_archive_overrides_data_archive() {
        let scratch = Scratch::new("patch");
        da2_install(&scratch);
        scratch.write(
            "packages/core/data/a.erf",
            &v30_archive(&[("dup.gda", b"data")]),
        );
        scratch.write(
            "packages/core/patch/p.erf",
            &v30_archive(&[("dup.gda", b"patch")]),
        );

        let rm = index_da2(scratch.root()).unwrap();
        assert_eq!(rm.get("dup", ty("gda")).unwrap(), b"patch");
    }

    #[test]
    fn da2_indexes_rimp_archives_in_data() {
        let scratch = Scratch::new("rimp");
        da2_install(&scratch);
        scratch.write(
            "packages/core/data/extra.rimp",
            &v30_archive(&[("rimp_only.gda", b"r")]),
        );

        let rm = index_da2(scratch.root()).unwrap();
        assert!(rm.has("rimp_only", ty("gda")));
    }

    #[test]
    fn indexed_loose_audio_can_be_read_directly_from_its_file() {
        use std::io::{Read, Seek, SeekFrom};

        let scratch = Scratch::new("dao_seekable_audio");
        dao_install(&scratch);
        let bank = "packages/core/audio/sound/bank.fsb";
        scratch.write(bank, b"header first");
        let rm = index_dao(scratch.root()).unwrap();
        let mut resource = rm.open("bank", ty("fsb")).unwrap();

        // A file reader sees the new payload. A whole-entry copy taken at open would be stale.
        scratch.write(bank, b"header newer");
        resource.seek(SeekFrom::Start(7)).unwrap();
        let mut tail = Vec::new();
        resource.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, b"newer");
    }

    #[test]
    fn dao_uses_one_locale_for_voice_banks_and_facial_animations() {
        let scratch = Scratch::new("dao_speech_locale");
        dao_install(&scratch);
        let vo = "modules/single player/audio/vo";
        for (locale, data) in [
            ("en-us", b"english".as_slice()),
            ("fr-fr", b"french".as_slice()),
        ] {
            scratch.write(&format!("{vo}/{locale}/vo/dialogue.fsb"), data);
            scratch.write(&format!("{vo}/{locale}/vo/dialogue.fev"), data);
            scratch.write(
                &format!("{vo}/{locale}/facialanimations/dialogue.erf"),
                &v30_archive(&[("53190_m.fxe", data)]),
            );
        }
        scratch.write(
            &format!("{vo}/fr-fr/facialanimations/variants.erf"),
            &v30_archive(&[("53190_f.fxe", b"french")]),
        );
        scratch.write(
            "modules/single player/audio/sound/dialogue_sfx.fsb",
            b"shared",
        );
        scratch.write(
            "modules/single player/override/override_facial.fxe",
            b"override",
        );
        let rm = index_dao(scratch.root()).unwrap();
        assert_eq!(rm.get("dialogue", ty("fsb")).unwrap(), b"english");
        assert_eq!(rm.get("dialogue", ty("fev")).unwrap(), b"english");
        assert_eq!(rm.get("53190_m", ty("fxe")).unwrap(), b"english");
        assert!(!rm.has("53190_f", ty("fxe")));
        assert_eq!(rm.get("dialogue_sfx", ty("fsb")).unwrap(), b"shared");
        assert_eq!(rm.get("override_facial", ty("fxe")).unwrap(), b"override");
    }

    #[test]
    fn da2_indexes_sound_and_language_voice_archives() {
        let scratch = Scratch::new("audio");
        da2_install(&scratch);
        scratch.write(
            "modules/campaign_base/audio/sound/sfx.erf",
            &v30_archive(&[("sfx_one.wav", b"s")]),
        );
        scratch.write(
            "modules/campaign_base/audio/vo/en-us/vo/vo.erf",
            &v30_archive(&[("vo_line.wav", b"english")]),
        );
        // The loose audio scan opens every archive under audio/, French included, as C++ does.
        // The configured language's copy has the higher priority, so it wins.
        scratch.write(
            "modules/campaign_base/audio/vo/fr-fr/vo/vo.erf",
            &v30_archive(&[("vo_line.wav", b"french"), ("vo_french.wav", b"f")]),
        );

        let rm = index_da2(scratch.root()).unwrap();
        assert!(rm.has("sfx_one", ty("wav")));
        assert_eq!(rm.get("vo_line", ty("wav")).unwrap(), b"english");
        assert!(rm.has("vo_french", ty("wav")));
    }

    #[test]
    fn da2_does_not_scan_loose_abilities_but_origins_does() {
        let scratch = Scratch::new("abilities");
        da2_install(&scratch);
        scratch.write("packages/core/data/abilities/loose_ability.gda", b"x");
        let rm = index_da2(scratch.root()).unwrap();
        assert!(!rm.has("loose_ability", ty("gda")));

        let dao = Scratch::new("abilities-dao");
        dao_install(&dao);
        dao.write("packages/core/data/abilities/loose_ability.gda", b"x");
        dao.write(
            "packages/core/data/extra.rimp",
            &v30_archive(&[("rimp_only.gda", b"r")]),
        );
        dao.write(
            "packages/core/data/extra.erf",
            &v30_archive(&[("erf_only.gda", b"e")]),
        );
        let rm = index_dao(dao.root()).unwrap();
        assert!(
            rm.has("loose_ability", ty("gda")),
            "Origins scans the abilities directory"
        );
        assert!(rm.has("erf_only", ty("gda")));
        assert!(
            !rm.has("rimp_only", ty("gda")),
            "Origins does not take .rimp archives"
        );
    }

    #[test]
    fn origins_install_is_rejected_as_dragon_age_ii() {
        let scratch = Scratch::new("reject-dao");
        dao_install(&scratch);
        let err = index_da2(scratch.root()).err().expect("an error");
        assert!(
            matches!(&err, Error::Format(m) if m.contains("Dragon Age: Origins")),
            "{err}"
        );
    }

    #[test]
    fn directory_without_campaign_is_not_dragon_age_ii() {
        let scratch = Scratch::new("reject-empty");
        let err = index_da2(scratch.root()).err().expect("an error");
        assert!(
            matches!(&err, Error::NotFound(m) if m.contains("not a Dragon Age II install")),
            "{err}"
        );
    }

    #[test]
    fn missing_core_rim_is_an_error() {
        let scratch = Scratch::new("missing-rim");
        da2_install(&scratch);
        fs::remove_file(scratch.root().join("packages/core/data/tints.rim")).unwrap();
        assert!(index_da2(scratch.root()).is_err());
    }
}
