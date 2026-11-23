//! Multi-2DA routines: GetM2DAInt, GetM2DAFloat, GetM2DAString, GetM2DAResource, GetM2DARows and
//! GetM2DAColumns and GetHashedM2DAInt. The C++ never implemented them.
//!
//! Verified against the handlers (0x6544f0 GetM2DAInt, 0x6547c0 Float, 0x653ef0 String, 0x654150
//! Resource, 0x6549d0 Rows, 0x654ae0 Columns, 0x654700 Hashed, 0x6543b0 RowIdFromRowIndex).
//! Parameter 0 is an M2DA id: the id selects a row of `m2da_base` (by its ID, 0x4df580), whose
//! `Worksheet` column names a GDA prefix. The sheet is all the GDAs with that prefix, merged.
//! Parameter 1 is the column name (trimmed of spaces and tabs, ASCII-lowercased and hashed with
//! CRC-32 over its UTF-16 bytes: the engine finds the column by that hash), parameter 2 the
//! row ID (the value in the sheet's first column, `ID`; NOT a position: the engine keeps the
//! rows sorted by ID, see [`engine_rows`]), and parameter 3 a sheet name used only when the id
//! is -1. A missing sheet, row or column leaves the handler's initial value: 0 / 0.0 / "" and
//! -1 for GetM2DARowIdFromRowIndex.
//!
//! The registry uses the mounted GDA names, or the explicit resource index provided to the world.

use crate::det::HashMap;
use std::rc::Rc;

use aurora::filetype;
use aurora::gda::Table;
use aurora::resman::ResMan;
use nwscript::{Error, FunctionContext, Variable};

use super::host::{DaHost, WorldRoutineFn};
use crate::world::World;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("GetM2DAInt", get_m2da_int),
    ("GetM2DAFloat", get_m2da_float),
    ("GetM2DAString", get_m2da_string),
    ("GetM2DAResource", get_m2da_resource),
    ("GetM2DARows", get_m2da_rows),
    ("GetM2DAColumns", get_m2da_columns),
    ("GetM2DARowIdFromRowIndex", get_m2da_row_id_from_row_index),
    ("GetHashedM2DAInt", get_hashed_m2da_int),
];

/// Register every routine in this module with `host`, by name.
pub fn register(host: &mut DaHost<'_>) {
    for &(name, routine) in ROUTINES {
        assert!(
            host.register_world_by_name(name, routine),
            "{name} is not in the DA:O table"
        );
    }
}

fn gda_type() -> u16 {
    filetype::from_extension("gda").expect("known file type")
}

/// The merged GDA tables, the way `TwoDARegistry::getMGDA` builds them: every GDA whose name
/// starts with a prefix, merged into one table. Each prefix is merged once and cached.
#[derive(Default)]
pub struct TwoDaRegistry {
    /// Lowercase names of the GDA resources in the install.
    names: std::sync::Arc<[String]>,
    /// Merged tables by lowercase prefix. None is a prefix with no loadable sheet.
    cache: HashMap<String, Option<Rc<Table>>>,
    /// A numbered sheet always resolves through the same m2da_ row until the resource index changes.
    by_id: HashMap<i32, Rc<Table>>,
}

impl TwoDaRegistry {
    pub fn for_mount(rm: &ResMan) -> Self {
        Self {
            names: rm.gda_names(),
            ..Self::default()
        }
    }

    /// A registry over the GDAs among `names`, the install's resource names with their types.
    pub fn for_names(names: &[(String, u16)]) -> TwoDaRegistry {
        let gda = gda_type();
        let mut registry = TwoDaRegistry::default();
        registry.set_names(
            names
                .iter()
                .filter(|(_, ty)| *ty == gda)
                .map(|(name, _)| name.to_ascii_lowercase())
                .collect(),
        );
        registry
    }

    fn set_names(&mut self, names: Vec<String>) {
        self.names = names.into();
        self.cache.clear();
        self.by_id.clear();
    }

    /// The table for `prefix`, merged from its GDAs. None if no GDA matches or one fails to load.
    pub fn merged(&mut self, rm: &ResMan, prefix: &str) -> Option<Rc<Table>> {
        let key = prefix.to_ascii_lowercase();
        if key.is_empty() {
            return None;
        }
        if let Some(table) = self.cache.get(&key) {
            return table.clone();
        }
        let table = self.load(rm, &key).map(Rc::new);
        self.cache.insert(key, table.clone());
        table
    }

    /// The merged table for `prefix` without `&mut`: the cached merge when there is one, else the install's merge,
    /// which is not cached here (`merged` fills the cache). The save writer reads `abi_base` this way.
    pub fn merged_read(&self, rm: &ResMan, prefix: &str) -> Option<Rc<Table>> {
        let key = prefix.to_ascii_lowercase();
        if key.is_empty() {
            return None;
        }
        match self.cache.get(&key) {
            Some(table) => table.clone(),
            None => self.load(rm, &key).map(Rc::new),
        }
    }

    /// Test seam: `prefix` is merged to `table` as if the install had it.
    #[cfg(test)]
    pub(crate) fn preset(&mut self, prefix: &str, table: Table) {
        self.by_id.clear();
        self.cache
            .insert(prefix.to_ascii_lowercase(), Some(Rc::new(table)));
    }

    /// The merge for `prefix`. The port names a sheet by its base file (`abi_base`, `cla_data`, `bitm_base`, `apr_base`),
    /// but the exe's worksheet is the stem (`ABI_`, `CLA_`, ... in `m2da_base`), which Awakening's `abi_gxa`, `cla_gxa`,
    /// `bitm_gxa`, `apr_gxa` add rows to (the specialisation classes 20000 to 20005, the rune abilities, 410000). So the
    /// stem is merged first; when its files do not merge (`packages_` has `packages_types` too), the file's own prefix is
    /// (pass 797).
    fn load(&self, rm: &ResMan, prefix: &str) -> Option<Table> {
        let stem = prefix
            .strip_suffix("_base")
            .or_else(|| prefix.strip_suffix("_data"))
            .map(|stem| format!("{stem}_"));
        stem.and_then(|stem| self.load_prefix(rm, &stem))
            .or_else(|| self.load_prefix(rm, prefix))
    }

    fn load_prefix(&self, rm: &ResMan, prefix: &str) -> Option<Table> {
        let gda = gda_type();
        let mut tables = self
            .names
            .iter()
            .filter(|name| name.starts_with(prefix))
            .filter_map(|name| rm.priority(name, gda).map(|priority| (name, priority)))
            .map(|(name, priority)| {
                let data = rm.get(name, gda).ok()?;
                Some((priority, Table::from_gda(&data).ok()?))
            })
            .collect::<Option<Vec<_>>>()?;
        // Keep the installed order of additive worksheets. For overlaps, the
        // first row of an ID wins, and the higher-priority table supplies it.
        if tables.windows(2).any(|pair| pair[0].0 != pair[1].0) {
            let mut row_priorities = HashMap::default();
            let overlaps = tables.iter().any(|(priority, table)| {
                table.numeric_ids().iter().any(|&(id, _)| {
                    row_priorities
                        .insert(id, *priority)
                        .is_some_and(|previous| previous != *priority)
                })
            });
            if overlaps {
                tables.sort_by_key(|(priority, _)| std::cmp::Reverse(*priority));
            }
        }
        Table::merge(tables.into_iter().map(|(_, table)| table).collect()).ok()
    }
}

impl World {
    /// Give the table, plot and area-list lookups the mounted resource names.
    pub fn set_resource_names(&mut self, names: &[(String, u16)]) {
        self.script.twodas = TwoDaRegistry::for_names(names);
        self.script.plots.set_plot_names(names);
        self.area_lists.set_names(names);
    }
}

/// The sheet for an M2DA id, or for `fallback` when the id is -1. The GUI reads the same sheets
/// through this, without a world.
pub fn sheet_in(
    registry: &mut TwoDaRegistry,
    rm: &ResMan,
    id: i32,
    fallback: &str,
) -> Option<Rc<Table>> {
    if id == -1 {
        return registry.merged(rm, fallback);
    }
    if let Some(cached) = registry.by_id.get(&id) {
        return Some(Rc::clone(cached));
    }
    let m2da = registry.merged(rm, "m2da_")?;
    let row = m2da.find_row("ID", &id.to_string())?;
    let sheet = registry.merged(rm, row.string("Worksheet"))?;
    // Scripts can supply arbitrary numeric IDs. Only retain IDs the install actually resolves.
    registry.by_id.insert(id, Rc::clone(&sheet));
    Some(sheet)
}

/// The sheet for an M2DA id, or for `fallback` when the id is -1.
fn sheet(world: &mut World, id: i32, fallback: &str) -> Option<Rc<Table>> {
    let rm = world.resources.clone();
    sheet_in(&mut world.script.twodas, &rm, id, fallback)
}

/// Label in parentheses before a marked reply (0x68cd80). Sheet 202 is toolset_dlgicons.
pub fn dialogue_icon_label(world: &mut World, icon: i32) -> String {
    let Some(table) = sheet(world, 202, "") else {
        return "???".to_owned();
    };
    let row = row_by_id(&table, icon).and_then(|i| table.row(i));
    let strref = row.map_or(0, |r| r.int("StrRef"));
    if strref != 0 {
        return world.string_table_text(strref).unwrap_or_default();
    }
    format!("?{}", row.map_or("", |r| r.string("Name")))
}

/// The engine keys a sheet's rows by the ID in the first column (every sheet of the install
/// has `ID` there): the row vector of the m2da object (vtable 0xaf15ec) is filled by a sorted
/// insert (0x4ec94d) that drops a row whose ID is already present, and the id lookup (slot 0x1c,
/// 0x4ec130) is a binary search over it. So the engine's rows are the unique IDs in ascending
/// order, the first row of the file winning a duplicate. Returns the file index of each.
pub fn engine_rows(table: &Table) -> Vec<usize> {
    table.numeric_ids().iter().map(|entry| entry.1).collect()
}

/// The file index of the row whose ID (first column) is `id`, as slot 0x28 resolves it.
fn row_by_id(table: &Table, id: i32) -> Option<usize> {
    table.row_for_numeric_id(id)
}

/// The column of `table` whose header hash is `hash`. Headers the table could not name stay
/// `[hash]` (decimal), which carries the hash itself.
fn column_by_hash(table: &Table, hash: u32) -> Option<usize> {
    table.headers().iter().position(|h| {
        match h
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .and_then(|n| n.parse::<u32>().ok())
        {
            Some(n) => n == hash,
            None => column_hash(h) == hash,
        }
    })
}

/// How the handlers turn a script's column name into the hash they pass to the m2da object
/// (0x4c3310 trims spaces and tabs, 0x4c3970 lowercases ASCII letters, 0x4c1150 is the CRC-32
/// of the UTF-16 bytes).
fn name_hash(name: &str) -> u32 {
    column_hash(name.trim_matches(|c| c == ' ' || c == '\t'))
}

/// What the ability routines (0x669ab0) read from the Abilities sheet (M2DA 1) for an ability id: its
/// `AbilityType` (column hash 0xe1a8f4ea). `NoSheet` when the install's tables are not loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbilityLookup {
    NoSheet,
    Missing,
    Type(i32),
}

/// The `AbilityType` of ability `ability`, for the HasAbility, AddAbility and RemoveAbility routines.
pub fn ability_lookup(world: &mut World, ability: i32) -> AbilityLookup {
    let Some(table) = sheet(world, 1, "") else {
        return AbilityLookup::NoSheet;
    };
    let value = row_by_id(&table, ability).zip(column_by_hash(&table, 0xe1a8_f4ea));
    match value {
        Some((row, column)) => AbilityLookup::Type(table.row(row).map_or(0, |r| r.int(column))),
        None => AbilityLookup::Missing,
    }
}

/// `FUN_00719990(ability, type)`, the term the availability routine (0x71bef0) takes of an ability: with a
/// `type` of 0 it is the `AbilityType` of the ability's row in the abilities sheet (0 when there is no row or
/// no sheet), otherwise `type` itself. The routine then tests the result for talents (1), whose resource is
/// the ability's `GUIType` row in `guitypes` (its `CombatTraining` flag; the rank check that follows takes an
/// argument of the caller that is not decoded yet, so `IsAbilityAvailable` does not apply it).
pub fn ability_type_term(world: &mut World, ability: i32, given: i32) -> i32 {
    if given != 0 {
        return given;
    }
    match ability_lookup(world, ability) {
        AbilityLookup::Type(kind) => kind,
        AbilityLookup::NoSheet | AbilityLookup::Missing => 0,
    }
}

/// The float in the column whose header hashes to `hash`, in the row whose ID is `row`.
fn float_by_hash(table: &Table, hash: u32, row: i32) -> Option<f32> {
    let column = column_by_hash(table, hash)?;
    let row = row_by_id(table, row)?;
    table.row(row).map(|r| r.float(column))
}

/// The `CombatRating` (column hash 0xa2ce7725) of base item `base` in the base items sheet (M2DA 6),
/// as GetItemAttackRating reads it (0x65e230). None when the sheet or the row is missing.
pub fn item_combat_rating(world: &mut World, base: i32) -> Option<f32> {
    let table = sheet(world, 6, "")?;
    float_by_hash(&table, 0xa2ce_7725, base)
}

/// The integer in the column whose header hashes to `column`, in the row whose ID is `row`, of M2DA sheet `id`: what the
/// engine reads with its own table calls (the `GetM2DAInt` lookup, without a script). None when the sheet, the row or
/// the column is missing.
pub fn m2da_int_by_hash(world: &mut World, id: i32, column: u32, row: i32) -> Option<i32> {
    let table = sheet(world, id, "")?;
    let column = column_by_hash(&table, column)?;
    let row = row_by_id(&table, row)?;
    table.row(row).map(|r| r.int(column))
}

/// The sheet and file row for this call's parameters 0, 2 and 3 (`fallback` is parameter 3), and
/// the table. The row argument is a row ID (slot 0x28 of the m2da object, 0x4ebe20).
fn cell_source(
    world: &mut World,
    ctx: &FunctionContext<'_>,
) -> Result<Option<(Rc<Table>, usize)>, Error> {
    let id = ctx.params[0].as_int()?;
    let row = ctx.params[2].as_int()?;
    let fallback = ctx.params[3].as_str()?;
    let Some(table) = sheet(world, id, fallback) else {
        return Ok(None);
    };
    Ok(row_by_id(&table, row).map(|index| (table, index)))
}

/// The cell at (row ID, column named by parameter 1), through `read`.
fn read_cell<T>(
    world: &mut World,
    ctx: &FunctionContext<'_>,
    read: impl Fn(&Table, usize, usize) -> T,
) -> Result<Option<T>, Error> {
    let hash = name_hash(ctx.params[1].as_str()?);
    Ok(cell_source(world, ctx)?.and_then(|(table, row)| {
        column_by_hash(&table, hash).map(|column| read(&table, row, column))
    }))
}

fn get_m2da_int(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = read_cell(world, ctx, |t, row, col| {
        t.row(row).map_or(0, |r| r.int(col))
    })?;
    ctx.ret = Variable::Int(value.unwrap_or(0));
    Ok(())
}

fn get_m2da_float(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = read_cell(world, ctx, |t, row, col| {
        t.row(row).map_or(0.0, |r| r.float(col))
    })?;
    ctx.ret = Variable::Float(value.unwrap_or(0.0));
    Ok(())
}

fn get_m2da_string(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = read_cell(world, ctx, |t, row, col| {
        t.row(row)
            .map(|r| r.string(col).to_string())
            .unwrap_or_default()
    })?;
    if std::env::var_os("DAO_PLOT_LOG").is_some()
        && ctx.params[1].as_str().ok() == Some("ArmyDeathCountVar")
    {
        eprintln!(
            "[army] ArmyDeathCountVar table {:?} row {:?} -> {:?}",
            ctx.params[0], ctx.params[2], value
        );
    }
    ctx.ret = Variable::String(value.unwrap_or_default());
    Ok(())
}

/// Resources are stored as their names: the handler (0x654150) reads the cell through the same
/// string slot (0x20) as GetM2DAString and only pushes it with a different push helper.
fn get_m2da_resource(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    get_m2da_string(world, ctx)
}

/// The number of rows the engine holds: unique IDs (0x6549d0, vtable +0x14).
fn get_m2da_rows(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let id = ctx.params[0].as_int()?;
    let fallback = ctx.params[1].as_str()?;
    let rows = sheet(world, id, fallback).map_or(0, |t| t.numeric_ids().len() as i32);
    ctx.ret = Variable::Int(rows);
    Ok(())
}

/// `GetM2DARowIdFromRowIndex(id, index, sheet)` (0x6543b0): the ID of the row at `index` of the
/// engine's ID-sorted rows (slot 0x48 reads the `ID` column, hash 0x66fbc936, by row index). The
/// result starts at -1 and stays there for a missing sheet or an index outside the rows.
fn get_m2da_row_id_from_row_index(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let id = ctx.params[0].as_int()?;
    let index = ctx.params[1].as_int()?;
    let fallback = ctx.params[2].as_str()?;
    let value = usize::try_from(index).ok().and_then(|index| {
        let table = sheet(world, id, fallback)?;
        table.numeric_ids().get(index).map(|entry| entry.0)
    });
    ctx.ret = Variable::Int(value.unwrap_or(-1));
    Ok(())
}

/// `GetM2DAColumns(id)` (0x654ae0, vtable +0x10): the number of columns, 0 without a sheet.
fn get_m2da_columns(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let id = ctx.params[0].as_int()?;
    let columns = sheet(world, id, "").map_or(0, |t| t.column_count() as i32);
    ctx.ret = Variable::Int(columns);
    Ok(())
}

/// The hash a GDA column is keyed by in the script routines: the CRC-32 of the header's
/// UTF-16LE text with ASCII letters lowercased (0x4c3970, 0x4c1150 over 0x4ca9a0, the table at
/// 0xaf07e0; `Common::hashStringCRC32` in the C++). `CombatRating` gives 0xa2ce7725, the value
/// the install's scripts pass.
pub fn column_hash(name: &str) -> u32 {
    let mut crc = !0u32;
    for unit in name.to_ascii_lowercase().encode_utf16() {
        for byte in unit.to_le_bytes() {
            crc ^= byte as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
    }
    !crc
}

/// The integer in the column whose header hashes to `hash`, in the row whose ID is `id`. None
/// when no header hashes so or no row has the ID.
fn int_by_hash(table: &Table, hash: u32, id: i32) -> Option<i32> {
    let column = column_by_hash(table, hash)?;
    let row = row_by_id(table, id)?;
    table.row(row).map(|r| r.int(column))
}

/// `GetHashedM2DAInt(id, column hash, row ID)` (0x654700): GetM2DAInt with the column given by
/// its hash, through the same slot (0x28), so the third argument is a row ID. The id -1 has no
/// resource name to fall back on and answers 0 (the handler skips the lookup).
fn get_hashed_m2da_int(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let id = ctx.params[0].as_int()?;
    let hash = ctx.params[1].as_int()? as u32;
    let row = ctx.params[2].as_int()?;
    let value = if id == -1 {
        None
    } else {
        sheet(world, id, "").and_then(|table| int_by_hash(&table, hash, row))
    };
    ctx.ret = Variable::Int(value.unwrap_or(0));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::host::testing::invoke;

    #[test]
    fn numbered_sheet_cache_follows_resource_changes_and_named_fallbacks() {
        use crate::rules::tables::testing::table;

        let mut world = crate::world::test_world();
        let reg = &mut world.script.twodas;
        let rm = &world.resources;
        reg.preset("m2da_", table("ID Worksheet\n202 icons\n"));
        reg.preset("icons", table("ID Name\n1 first\n"));
        reg.preset("other", table("ID Name\n2 other\n"));
        let first = sheet_in(reg, rm, 202, "").unwrap();
        assert!(Rc::ptr_eq(
            &first,
            &sheet_in(reg, rm, 202, "other").unwrap()
        ));
        assert!(Rc::ptr_eq(&first, &sheet_in(reg, rm, -1, "icons").unwrap()));
        assert!(!Rc::ptr_eq(
            &first,
            &sheet_in(reg, rm, -1, "other").unwrap()
        ));
        assert!(sheet_in(reg, rm, 123456, "icons").is_none());
        assert_eq!(reg.by_id.len(), 1);
        reg.preset("icons", table("ID Name\n3 replacement\n"));
        assert!(!Rc::ptr_eq(&first, &sheet_in(reg, rm, 202, "").unwrap()));
        world.set_resource_names(&[]);
        assert!(sheet(&mut world, 202, "").is_none());
    }

    #[test]
    fn m2da_routines_default_when_no_sheet_is_loaded() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        let args = |id: i32| {
            vec![
                Variable::Int(id),
                Variable::String("x".into()),
                Variable::Int(0),
            ]
        };
        assert_eq!(invoke(&mut h, "GetM2DAInt", args(1)), Variable::Int(0));
        assert_eq!(
            invoke(&mut h, "GetM2DAFloat", args(1)),
            Variable::Float(0.0)
        );
        assert_eq!(
            invoke(&mut h, "GetM2DAString", args(1)),
            Variable::String(String::new())
        );
        assert_eq!(
            invoke(&mut h, "GetM2DARows", vec![Variable::Int(1)]),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(&mut h, "GetM2DAColumns", vec![Variable::Int(1)]),
            Variable::Int(0)
        );
        // The row id routine starts at -1 (0x6543b0) and keeps it without a sheet.
        assert_eq!(
            invoke(
                &mut h,
                "GetM2DARowIdFromRowIndex",
                vec![Variable::Int(1), Variable::Int(0)]
            ),
            Variable::Int(-1)
        );
    }

    /// Real data: M2DA ids resolve to their worksheets. Worksheet 1 is Abilities (ABI_) and 180 is
    /// The army row the night's undead belong to (their team, 101) names the death counter the army script reads.
    /// Run with DAO_PATH set (the install's M2DA 216).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_army_templates_resolve_with_their_extension() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = crate::world::World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        // The army's ResourceName is the file name (`arl101cr_undead.utc`), as the resource constants of the scripts are
        let with_ext = world.blueprint("arl101cr_undead.utc", "utc", b"UTC ");
        let without = world.blueprint("arl101cr_undead", "utc", b"UTC ");
        eprintln!(
            "blueprint with .utc: {} ; without: {}",
            with_ext.is_some(),
            without.is_some()
        );
        assert!(without.is_some(), "the blueprint itself exists");
        assert!(
            with_ext.is_some(),
            "a template name with its extension must resolve"
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_night_army_row_names_its_death_counter() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = crate::world::World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let mut h = DaHost::dao(&mut world);
        let read = |h: &mut DaHost<'_>, column: &str, row: i32| {
            invoke(
                h,
                "GetM2DAString",
                vec![
                    Variable::Int(216),
                    Variable::String(column.into()),
                    Variable::Int(row),
                    Variable::String(String::new()),
                ],
            )
        };
        assert_eq!(
            read(&mut h, "ArmyDeathCountVar", 101),
            Variable::String("AREA_COUNTER_3".into()),
            "team 101 (the night's first wave) counts its deaths in AREA_COUNTER_3"
        );
        assert_eq!(
            read(&mut h, "ArmyDeathCountVar", 104),
            Variable::String("AREA_COUNTER_12".into()),
        );
    }

    /// Pass 608: the `difficulty` columns the shipped scripts read by name through `GetM2DAFloat(211, column,
    /// GetGameDifficulty(), "")` are served from the install's table. None of them is read by the exe (neither the
    /// name nor the hash of any `difficulty` column is in `DAOrigins.exe`: pass 656 searched the 11 hashes as
    /// immediates); `EnemyFlankBonus`, `AIabilityUseMod`, `AutoScale` and `FriendlyFire` are read by nothing at all (a
    /// pass 656 scan of all 1872 scripts' disassembly for the column names). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_difficulty_columns_the_scripts_read_are_served() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = crate::world::World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let mut h = DaHost::dao(&mut world);
        // Casual, Normal, Hardcore, Nightmare, from `tools gda-table difficulty`.
        let table: [(&str, [f32; 4]); 14] = [
            ("SRMod", [-10.0, 1.5, 2.5, 5.0]),
            ("SRModPlayer", [10.0, 0.0, 0.0, 0.0]),
            ("DRMod", [-10.0, 0.0, 5.0, 5.0]),
            ("DRModPlayer", [25.0, 0.0, 0.0, -5.0]),
            ("ReactiveLimit", [20.0, 12.0, 8.0, 0.0]),
            ("ReactiveChance", [1.0, 0.75, 0.5, 0.25]),
            ("TrapDmgScale", [0.5, 1.0, 1.25, 1.5]),
            ("EnemyFlankBonus", [0.0, 0.0, 0.0, 0.0]),
            // Pass 656: `rules_core` reads these four through the same call (0x1810E, 0x18717, 0x19A7B, 0x1A32C): the
            // difficulty's bonus on the player's attack and defense and damage, and the damage scale's threshold.
            ("AttackBonus", [20.0, 5.0, 0.0, 0.0]),
            ("DefenseBonus", [20.0, 5.0, 0.0, 0.0]),
            ("DamageBonus", [7.0, 1.0, 0.0, 0.0]),
            ("DmgScalingThresh", [2.0, 7.0, 9.0, 16.0]),
            // `ability_core` 0x707F (the heal's multiplier). `AIabilityUseMod` and `FriendlyFire` have no reader.
            ("HealingModifier", [1.75, 1.0, 0.85, 0.85]),
            ("FriendlyFire", [1.0, 1.0, 1.0, 1.0]),
        ];
        for (column, values) in table {
            for (difficulty, want) in values.iter().enumerate() {
                let got = invoke(
                    &mut h,
                    "GetM2DAFloat",
                    vec![
                        Variable::Int(211),
                        Variable::String(column.into()),
                        Variable::Int(difficulty as i32),
                        Variable::String(String::new()),
                    ],
                );
                assert_eq!(got, Variable::Float(*want), "{column} at {difficulty}");
            }
        }
    }

    /// UI Messages (ui_messages), as the m2da_base rows say.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn m2da_ids_resolve_to_merged_sheets() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = crate::world::World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        // DAO_M2DA_IDS=216,... dumps the named ids' rows (the army table of the siege is 216)
        let ids: Vec<i32> = std::env::var("DAO_M2DA_IDS")
            .ok()
            .map(|v| v.split(',').filter_map(|s| s.trim().parse().ok()).collect())
            .unwrap_or_else(|| vec![1, 180]);
        for id in ids {
            let table = sheet(&mut world, id, "").expect("sheet");
            if std::env::var_os("DAO_M2DA_IDS").is_some() {
                for i in 0..table.row_count() {
                    let row = table.row(i).expect("row");
                    let cells: Vec<String> = (0..table.column_count())
                        .map(|c| format!("{}={}", table.headers()[c], row.string(c)))
                        .collect();
                    eprintln!("m2da {id} row {i}: {}", cells.join(" | "));
                }
            }
            eprintln!(
                "m2da {id}: {} rows, {} columns, headers {:?}",
                table.row_count(),
                table.column_count(),
                &table.headers()[..table.headers().len().min(12)]
            );
            assert!(table.row_count() > 0, "sheet {id} has no rows");
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH with Awakening"]
    fn awakening_uses_its_mounted_quick_play_rows() {
        use crate::{campaigns::Campaigns, chargen::MODULE_AWAKENING};
        use std::path::PathBuf;

        let game = PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let campaigns = Campaigns::discover(&game);
        for (uid, first_talent) in [("Single Player", 617), (MODULE_AWAKENING, 3024)] {
            let campaign = campaigns.campaign(uid).unwrap();
            let (rm, names) = campaigns.mount(&game, campaign).unwrap();
            let mut registry = TwoDaRegistry::for_names(&names);
            let table = sheet_in(&mut registry, &rm, 1002, "").unwrap();
            assert_eq!(
                table
                    .row(row_by_id(&table, 1).unwrap())
                    .unwrap()
                    .int("InitialTalentID"),
                first_talent
            );
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn every_worksheet_is_keyed_by_its_first_column_id() {
        use std::path::PathBuf;

        use aurora::dao::index_dao_with_names;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = crate::world::World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let rm = world.resources.clone();
        let m2da = world.script.twodas.merged(&rm, "m2da_").expect("m2da");
        let mut sheets = 0;
        for r in 0..m2da.row_count() {
            let prefix = m2da.row(r).unwrap().string("Worksheet").to_string();
            let Some(t) = world.script.twodas.merged(&rm, &prefix) else {
                continue;
            };
            sheets += 1;
            assert_eq!(t.headers()[0], "ID", "{prefix}");
            let ids: Vec<i32> = engine_rows(&t)
                .iter()
                .map(|&i| t.row(i).unwrap().int(0usize))
                .collect();
            assert!(ids.windows(2).all(|w| w[0] < w[1]), "{prefix}");
        }
        assert!(sheets > 300, "{sheets} sheets");
    }

    #[test]
    fn engine_rows_are_sorted_by_id_and_drop_duplicates() {
        let table = crate::rules::tables::testing::table("ID V\n5 a\n2 b\n9 c\n2 d\n0 e\n");
        // IDs 5 2 9 2 0 -> 0 2 5 9; the first of the two 2s (file row 1) is kept.
        assert_eq!(engine_rows(&table), vec![4, 1, 0, 2]);
        assert_eq!(row_by_id(&table, 2), Some(1));
        assert_eq!(row_by_id(&table, 7), None);
    }

    #[test]
    fn column_names_are_trimmed_and_matched_by_hash() {
        let table = crate::rules::tables::testing::table("ID CombatRating\n0 5\n1 9\n");
        assert_eq!(name_hash("  CombatRating\t"), 0xa2ce_7725);
        assert_eq!(column_by_hash(&table, name_hash("COMBATRATING")), Some(1));
        assert_eq!(column_by_hash(&table, name_hash("Nope")), None);
        // A header the table could not name keeps its hash in brackets and still matches.
        let unnamed = crate::rules::tables::testing::table("ID [2721246771]\n0 5\n");
        assert_eq!(column_by_hash(&unnamed, 2_721_246_771), Some(1));
    }

    #[test]
    fn a_negative_row_is_not_a_cell() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        let args = vec![
            Variable::Int(1),
            Variable::String("x".into()),
            Variable::Int(-1),
        ];
        assert_eq!(invoke(&mut h, "GetM2DAInt", args), Variable::Int(0));
    }

    #[test]
    fn column_hash_is_the_crc32_of_the_lowercase_name() {
        assert_eq!(column_hash("CombatRating"), 0xa2ce_7725);
        assert_eq!(column_hash("combatrating"), 0xa2ce_7725);
        assert_eq!(column_hash("BaseDamage"), 0x3f1a_84f6);
    }

    #[test]
    fn hashed_routine_reads_the_column_by_its_header_hash() {
        let table = crate::rules::tables::testing::table(
            "2DA V2.0\n\n  ID CombatRating BaseDamage\n0 5 7\n1 9 11\n",
        );
        // The row argument is the row ID.
        assert_eq!(int_by_hash(&table, column_hash("BaseDamage"), 1), Some(11));
        assert_eq!(int_by_hash(&table, column_hash("CombatRating"), 0), Some(5));
        assert_eq!(int_by_hash(&table, column_hash("Missing"), 0), None);
        assert_eq!(int_by_hash(&table, column_hash("BaseDamage"), 5), None);
    }

    #[test]
    fn floats_are_read_by_header_hash_and_row_id() {
        let table = crate::rules::tables::testing::table("ID CombatRating\n3 1.5\n8 2.25\n");
        assert_eq!(float_by_hash(&table, 0xa2ce_7725, 8), Some(2.25));
        assert_eq!(
            float_by_hash(&table, 0xa2ce_7725, 1),
            None,
            "row 1 is an ID, not a position"
        );
        assert_eq!(float_by_hash(&table, 1, 3), None);
    }

    #[test]
    fn hashed_routine_defaults_when_no_sheet_is_loaded() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        let args = vec![
            Variable::Int(1),
            Variable::Int(column_hash("CombatRating") as i32),
            Variable::Int(0),
        ];
        assert_eq!(invoke(&mut h, "GetHashedM2DAInt", args), Variable::Int(0));
    }
}
