//! Default values of local variables.
//!
//! The install lists the local variables of each object kind in `var_creature.gda`,
//! `var_placeable.gda`, `var_area.gda` and the like: name, type and a default. A variable a script
//! reads before anything set it has that default, not zero: the ambient library reads
//! `AMBIENT_MOVE_COUNT` (default -1, "no path read yet"), `AMBIENT_MOVE_PREFIX` (`ap_<tag>`) and
//! `AMBIENT_ANIM_FREQ` (-1.0), and treats 0 as "the path has no points", so no creature ever
//! walked. Verified from the scripts (`creature_core` 0x157FA) and the tables. The engine's
//! lookup (default on read, or filled in at creation) is not checked; filling at creation gives
//! the same reads.

use crate::det::HashMap;
use std::rc::Rc;

use aurora::filetype;
use aurora::gda::Table;
use aurora::resman::ResMan;
use nwscript::Variable;

use crate::world::object_type;

/// The table of an object kind, if it has one.
fn table_name(object_type: u32) -> Option<&'static str> {
    Some(match object_type {
        object_type::CREATURE => "var_creature",
        object_type::PLACEABLE => "var_placeable",
        object_type::AREA => "var_area",
        object_type::MODULE => "var_module",
        object_type::ITEM => "var_item",
        _ => return None,
    })
}

/// The defaults of every object kind, read when first needed.
#[derive(Default)]
pub struct VarDefaults {
    by_table: HashMap<&'static str, Rc<Vec<(String, Variable)>>>,
}

impl VarDefaults {
    /// The (name, default) pairs of the kind of object, empty when the kind has no table.
    pub fn of(&mut self, rm: &ResMan, object_type: u32) -> Rc<Vec<(String, Variable)>> {
        let Some(name) = table_name(object_type) else {
            return Rc::default();
        };
        self.by_table
            .entry(name)
            .or_insert_with(|| Rc::new(read_table(rm, name)))
            .clone()
    }
}

fn read_table(rm: &ResMan, name: &str) -> Vec<(String, Variable)> {
    let table = filetype::from_extension("gda")
        .and_then(|ty| rm.get(name, ty).ok())
        .and_then(|data| Table::from_gda(&data).ok());
    let Some(table) = table else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for r in 0..table.row_count() {
        let Some(row) = table.row(r) else { continue };
        let label = row.string("Label");
        if label.is_empty() {
            continue;
        }
        let value = match row.string("Type") {
            "int" => Variable::Int(row.float("Default") as i32),
            "float" => Variable::Float(row.float("Default")),
            "string" => {
                let text = row.string("Default");
                Variable::String(if text == "****" {
                    String::new()
                } else {
                    text.to_owned()
                })
            }
            // Objects, locations and the rest have no default worth storing.
            _ => continue,
        };
        out.push((label.to_owned(), value));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use aurora::dao::index_dao;

    use super::*;

    /// Real data: the ambient defaults of a creature.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn creature_defaults_on_real_data() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).expect("index the install");
        let mut defaults = VarDefaults::default();
        let creature = defaults.of(&rm, object_type::CREATURE);
        let find = |name: &str| creature.iter().find(|(n, _)| n == name).map(|(_, v)| v);
        assert!(matches!(
            find("AMBIENT_MOVE_COUNT"),
            Some(Variable::Int(-1))
        ));
        assert!(
            matches!(find("AMBIENT_MOVE_PREFIX"), Some(Variable::String(s)) if s == "ap_<tag>")
        );
        assert!(matches!(find("AMBIENT_ANIM_FREQ"), Some(Variable::Float(f)) if *f == -1.0));
        assert!(
            matches!(find("AI_CUSTOM_AI_VAR_STRING"), Some(Variable::String(s)) if s == "none")
        );
    }
}
