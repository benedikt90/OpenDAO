//! Resource manager: priority-stacked lookup of game resources across loose files and archives.
//!
//! Port of src/aurora/resman.cpp. Differences: no global singleton, and the iterator-based
//! ChangeID undo is replaced by `LayerId`s (`unload` drops everything one `add_*` call added).

use crate::det::HashMap;
use std::collections::BTreeSet;
use std::io::{Cursor, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::error::{Error, Result};
use crate::filetype;
use crate::hash::HashAlgo;

/// One entry an archive exposes to the resource manager.
pub struct ArchiveEntry {
    /// Lowercase name without extension, if the archive stores names.
    pub name: Option<String>,
    pub type_id: u16,
    /// Precomputed hash of `name.ext`, for hash-only archives (must use the ResMan's algorithm).
    pub hash: Option<u64>,
    pub index: usize,
}

/// Anything the resource manager can pull resources out of.
pub trait ArchiveSource: Send + Sync {
    fn entries(&self) -> Vec<ArchiveEntry>;
    fn read(&self, index: usize) -> Result<Vec<u8>>;
    /// Open an entry for seeking. By default, extract the entire entry with the existing reader.
    fn open(&self, index: usize) -> Result<Box<dyn ResourceReader>> {
        Ok(Box::new(Cursor::new(self.read(index)?)))
    }
    /// Whether opening an entry avoids reading its entire payload.
    fn supports_partial_reads(&self, _index: usize) -> bool {
        false
    }
    /// Size of an entry's data. Archives that record sizes override this to avoid reading.
    fn size(&self, index: usize) -> Result<u64> {
        Ok(self.read(index)?.len() as u64)
    }
}

/// The winning resource as a seekable stream.
pub trait ResourceReader: Read + Seek {}
impl<T: Read + Seek> ResourceReader for T {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LayerId(u32);

enum Source {
    File(PathBuf),
    Archive(Arc<dyn ArchiveSource>, usize),
    /// Hides lower-priority resources with the same name.
    Blacklist,
}

struct Entry {
    priority: u32,
    layer: LayerId,
    source: Source,
}

pub struct ResMan {
    algo: HashAlgo,
    entries: HashMap<u64, Vec<Entry>>, // each Vec sorted by priority, last wins
    next_layer: u32,
    campaign_talk_tables: Vec<String>,
    campaign_maps: Vec<String>,
    gda_names: BTreeSet<String>,
    sorted_gda_names: OnceLock<Arc<[String]>>,
    /// Decoded DAO string tables for these mounts, shared by the world and its GUI movies.
    decoded_talk_tables: Mutex<HashMap<u64, Arc<crate::tlk::GffTalkTable>>>,
    /// The install's folder, when the install was indexed from one (`dao::index_install`). Loose files the archives
    /// do not hold, such as the cursors, are read from it.
    root: Option<PathBuf>,
}

impl ResMan {
    pub fn new(algo: HashAlgo) -> Self {
        ResMan {
            algo,
            entries: HashMap::default(),
            next_layer: 0,
            campaign_talk_tables: Vec::new(),
            campaign_maps: Vec::new(),
            gda_names: BTreeSet::new(),
            sorted_gda_names: OnceLock::new(),
            decoded_talk_tables: Mutex::default(),
            root: None,
        }
    }

    /// Talk tables supplied by the mounted DAO packages and add-ins, highest priority first.
    pub fn campaign_talk_tables(&self) -> impl Iterator<Item = &str> {
        self.campaign_talk_tables.iter().rev().map(String::as_str)
    }

    /// Named map resources from campaign packages and extensions in mount order.
    pub fn campaign_maps(&self) -> &[String] {
        &self.campaign_maps
    }

    /// Original world maps append add-in locations before offer locations. The
    /// underlying resource priority still decides which map file is read.
    pub fn register_offer_maps_last(&mut self, offer_maps: &BTreeSet<String>) {
        self.campaign_maps
            .sort_by_key(|name| offer_maps.contains(name));
    }

    /// Known DAO worksheet names. A registry resolves each name against the current mount
    /// priorities, so unloading a layer or hiding a worksheet still takes effect.
    pub fn gda_names(&self) -> Arc<[String]> {
        Arc::clone(
            self.sorted_gda_names
                .get_or_init(|| self.gda_names.iter().cloned().collect()),
        )
    }

    fn remember_gda(&mut self, name: &str) {
        if self.gda_names.insert(name.to_ascii_lowercase()) {
            self.sorted_gda_names.take();
        }
    }

    pub(crate) fn register_campaign_resources(&mut self, names: &[(String, u16)]) {
        let Some(tlk) = filetype::from_extension("tlk") else {
            return;
        };
        let map = filetype::from_extension("map");
        for (name, ty) in names {
            if Some(*ty) == map {
                self.campaign_maps.retain(|other| other != name);
                self.campaign_maps.push(name.clone());
            }
            if *ty == tlk {
                self.campaign_talk_tables.retain(|other| other != name);
                self.campaign_talk_tables.push(name.clone());
            }
        }
    }

    /// The install's folder, if the install was indexed from one.
    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub(crate) fn set_root(&mut self, dir: &Path) {
        self.root = Some(dir.to_path_buf());
    }

    fn key(&self, name: &str, type_id: u16) -> u64 {
        let full = format!("{}{}", name.to_lowercase(), filetype::extension(type_id));
        self.algo.hash(&full)
    }

    /// Every new mount can replace a table through an override or a hash-only archive.
    fn clear_talk_tables(&mut self) {
        self.decoded_talk_tables
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    fn layer(&mut self) -> LayerId {
        self.clear_talk_tables();
        self.next_layer += 1;
        LayerId(self.next_layer)
    }

    fn insert(&mut self, key: u64, e: Entry) {
        let v = self.entries.entry(key).or_default();
        // stable: after every entry of equal or lower priority, so later additions win ties
        let pos = v.partition_point(|x| x.priority <= e.priority);
        v.insert(pos, e);
    }

    /// Index every entry of an archive.
    pub fn add_archive(&mut self, archive: Arc<dyn ArchiveSource>, priority: u32) -> LayerId {
        self.index_archive(archive, priority, |_, _| {})
    }

    /// Register resources and expose their stored names during the same archive traversal.
    pub(crate) fn index_archive(
        &mut self,
        archive: Arc<dyn ArchiveSource>,
        priority: u32,
        mut on_name: impl FnMut(String, u16),
    ) -> LayerId {
        let layer = self.layer();
        let gda = filetype::from_extension("gda");
        for e in archive.entries() {
            let key = match (e.hash, &e.name) {
                (Some(h), _) => h,
                (None, Some(n)) => self.key(n, e.type_id),
                (None, None) => continue,
            };
            let entry = Entry {
                priority,
                layer,
                source: Source::Archive(archive.clone(), e.index),
            };
            if let Some(name) = e.name {
                if Some(e.type_id) == gda {
                    self.remember_gda(&name);
                }
                on_name(name, e.type_id);
            }
            self.insert(key, entry);
        }
        layer
    }

    /// Index the loose files of a directory, recursing `depth` levels (0 = just this directory).
    /// Case is ignored; files with unknown extensions are skipped.
    pub fn add_dir(&mut self, dir: &Path, depth: u32, priority: u32) -> Result<LayerId> {
        let layer = self.layer();
        self.scan(dir, depth, priority, layer)?;
        Ok(layer)
    }

    fn scan(&mut self, dir: &Path, depth: u32, priority: u32, layer: LayerId) -> Result<()> {
        let gda = filetype::from_extension("gda");
        for ent in std::fs::read_dir(dir)? {
            let ent = ent?;
            let path = ent.path();
            if path.is_dir() {
                if depth > 0 {
                    self.scan(&path, depth - 1, priority, layer)?;
                }
                continue;
            }
            let (Some(stem), Some(ext)) = (path.file_stem(), path.extension()) else {
                continue;
            };
            let Some(type_id) = filetype::from_extension(&ext.to_string_lossy()) else {
                continue;
            };
            if Some(type_id) == gda {
                self.remember_gda(&stem.to_string_lossy());
            }
            let key = self.key(&stem.to_string_lossy(), type_id);
            self.insert(
                key,
                Entry {
                    priority,
                    layer,
                    source: Source::File(path),
                },
            );
        }
        Ok(())
    }

    /// Hide a resource from everything below `priority`.
    pub fn blacklist(&mut self, name: &str, type_id: u16, priority: u32) -> LayerId {
        let layer = self.layer();
        let key = self.key(name, type_id);
        self.insert(
            key,
            Entry {
                priority,
                layer,
                source: Source::Blacklist,
            },
        );
        layer
    }

    /// Remove everything a previous call added.
    pub fn unload(&mut self, layer: LayerId) {
        self.clear_talk_tables();
        self.entries.retain(|_, v| {
            v.retain(|e| e.layer != layer);
            !v.is_empty()
        });
    }

    fn find(&self, name: &str, type_id: u16) -> Option<&Entry> {
        let e = self.entries.get(&self.key(name, type_id))?.last()?;
        (!matches!(e.source, Source::Blacklist)).then_some(e)
    }

    /// Decode a GFF talk table once for this resource index. Clones share the immutable strings.
    pub fn gff_talk_table(&self, name: &str) -> Result<Arc<crate::tlk::GffTalkTable>> {
        let ty = filetype::from_extension("tlk").expect("TLK is a registered resource type");
        let key = self.key(name, ty);
        let mut tables = self
            .decoded_talk_tables
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(table) = tables.get(&key) {
            return Ok(Arc::clone(table));
        }
        let table = Arc::new(crate::tlk::GffTalkTable::parse(self.get(name, ty)?)?);
        tables.insert(key, Arc::clone(&table));
        Ok(table)
    }

    pub fn has(&self, name: &str, type_id: u16) -> bool {
        self.find(name, type_id).is_some()
    }

    /// Priority of the mounted resource that a lookup would select.
    pub fn priority(&self, name: &str, type_id: u16) -> Option<u32> {
        self.find(name, type_id).map(|entry| entry.priority)
    }

    /// First type in `types` that exists for `name`.
    pub fn find_type(&self, name: &str, types: &[u16]) -> Option<u16> {
        types.iter().copied().find(|&t| self.has(name, t))
    }

    pub fn get(&self, name: &str, type_id: u16) -> Result<Vec<u8>> {
        let e = self
            .find(name, type_id)
            .ok_or_else(|| Error::NotFound(format!("{}{}", name, filetype::extension(type_id))))?;
        match &e.source {
            Source::File(p) => Ok(std::fs::read(p)?),
            Source::Archive(a, i) => a.read(*i),
            Source::Blacklist => unreachable!(),
        }
    }

    /// Open the same winning resource as `get`, allowing a loose file to be read in parts.
    /// Archives fall back to their existing whole-entry extraction, including decompression.
    pub fn open(&self, name: &str, type_id: u16) -> Result<Box<dyn ResourceReader>> {
        let e = self
            .find(name, type_id)
            .ok_or_else(|| Error::NotFound(format!("{}{}", name, filetype::extension(type_id))))?;
        match &e.source {
            Source::File(path) => Ok(Box::new(std::fs::File::open(path)?)),
            Source::Archive(archive, index) => archive.open(*index),
            Source::Blacklist => unreachable!(),
        }
    }

    /// Whether the winning resource can be read piecemeal without extracting the whole entry.
    pub fn supports_partial_reads(&self, name: &str, type_id: u16) -> bool {
        match self.find(name, type_id).map(|entry| &entry.source) {
            Some(Source::File(_)) => true,
            Some(Source::Archive(archive, index)) => archive.supports_partial_reads(*index),
            _ => false,
        }
    }

    /// Read the first existing resource out of `types`.
    pub fn get_any(&self, name: &str, types: &[u16]) -> Result<(u16, Vec<u8>)> {
        let t = self
            .find_type(name, types)
            .ok_or_else(|| Error::NotFound(name.to_string()))?;
        Ok((t, self.get(name, t)?))
    }

    /// All indexed (type, key-hash) pairs; mostly for tools and debugging.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn types_of(&self, name: &str, types: &[u16]) -> Vec<u16> {
        types
            .iter()
            .copied()
            .filter(|&t| self.has(name, t))
            .collect()
    }

    /// Every key that resolves to a resource (not hidden by a blacklist), sorted, with the size
    /// of its effective entry. For comparing the index against another implementation.
    pub fn effective_sizes(&self) -> Result<Vec<(u64, u64)>> {
        let mut out = Vec::new();
        for (&key, v) in &self.entries {
            if let Some(e) = v.last().filter(|e| !matches!(e.source, Source::Blacklist)) {
                let size = match &e.source {
                    Source::File(p) => std::fs::metadata(p)?.len(),
                    Source::Archive(a, i) => a.size(*i)?,
                    Source::Blacklist => unreachable!(),
                };
                out.push((key, size));
            }
        }
        out.sort_unstable();
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mock(Vec<(&'static str, u16, &'static [u8])>);

    impl ArchiveSource for Mock {
        fn entries(&self) -> Vec<ArchiveEntry> {
            self.0
                .iter()
                .enumerate()
                .map(|(i, (n, t, _))| ArchiveEntry {
                    name: Some(n.to_string()),
                    type_id: *t,
                    hash: None,
                    index: i,
                })
                .collect()
        }
        fn read(&self, i: usize) -> Result<Vec<u8>> {
            Ok(self.0[i].2.to_vec())
        }
    }

    const TGA: u16 = 3;

    #[test]
    fn priority_blacklist_unload() {
        let mut r = ResMan::new(HashAlgo::Fnv64);
        let lo = r.add_archive(Arc::new(Mock(vec![("Foo", TGA, b"lo")])), 10);
        let hi = r.add_archive(Arc::new(Mock(vec![("foo", TGA, b"hi")])), 20);
        assert_eq!(r.get("FOO", TGA).unwrap(), b"hi");
        r.unload(hi);
        assert_eq!(r.get("foo", TGA).unwrap(), b"lo");
        let bl = r.blacklist("foo", TGA, 30);
        assert!(!r.has("foo", TGA));
        r.unload(bl);
        assert!(r.has("foo", TGA));
        r.unload(lo);
        assert!(r.is_empty());
        assert!(matches!(r.get("foo", TGA), Err(Error::NotFound(_))));
    }

    #[test]
    fn open_respects_loose_and_archived_overrides_and_blacklists() {
        let dir =
            std::env::temp_dir().join(format!("origins-resource-open-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("foo.tga"), b"loose").unwrap();

        let mut resources = ResMan::new(HashAlgo::Fnv64);
        resources.add_archive(Arc::new(Mock(vec![("foo", TGA, b"base")])), 10);
        resources.add_dir(&dir, 0, 20).unwrap();
        let archive = resources.add_archive(Arc::new(Mock(vec![("foo", TGA, b"archive")])), 30);
        let read_tail = |resources: &ResMan| {
            let mut reader = resources.open("FOO", TGA).unwrap();
            reader.seek(std::io::SeekFrom::Start(2)).unwrap();
            let mut suffix = String::new();
            reader.read_to_string(&mut suffix).unwrap();
            suffix
        };
        assert_eq!(read_tail(&resources), "chive");
        resources.unload(archive);
        assert_eq!(read_tail(&resources), "ose");
        resources.blacklist("foo", TGA, 40);
        assert!(matches!(
            resources.open("foo", TGA),
            Err(Error::NotFound(_))
        ));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn later_wins_ties_and_hash_only() {
        let mut r = ResMan::new(HashAlgo::Fnv64);
        r.add_archive(Arc::new(Mock(vec![("a", TGA, b"1")])), 5);
        r.add_archive(Arc::new(Mock(vec![("a", TGA, b"2")])), 5);
        assert_eq!(r.get("a", TGA).unwrap(), b"2");
        assert_eq!(r.get_any("a", &[1, TGA]).unwrap().0, TGA);
    }
}
