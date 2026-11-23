//! The creature's own option lists of the Tactics screen's pickers: the abilities it can use in a tactic, its modes,
//! and the items of the party backpack an item command can use.
//!
//! The movie asks for them with `DAExternalCommands.ListTacticAbilities`, `ListTacticModalAbilities` and
//! `ListTacticItems` (fscommands). Their answers are arrays that the GUI backend builds from the values published
//! here, under [`crate::guibackend::tactic_option_name`]: one number per entry, and for an item the name and icon
//! the picker reads as `Objects.<item>.Name` and `Objects.<item>.Icon`. The backend combines the published options
//! with the selected target and condition when constructing the menus.

use flash::avm::HostValue;
use nwscript::ObjectId;

use super::inventory::item_name;
use crate::ai::Tactic;
use crate::guibackend::tactic_option_name;
use crate::world::World;

/// The `UseType` of an ability a tactic can use (the `UseType` column of `abi_base`, which is the command's
/// `UseType` in `commandtypes` for "Use Ability": 4).
pub const USE_ABILITY: i32 = 4;

/// The `UseType` of a mode (`abi_base` rows that the "Activate Mode" command turns on: 2, the `commandtypes` value for
/// "Activate Mode"). The native modal picker at 0x7aef50 also requires `ShowIntactics`.
pub const USE_MODE: i32 = 2;

/// The published option lists of creature `id`: its usable abilities, its modes, and the usable backpack items with
/// their names and icons.
pub fn options(world: &mut World, id: ObjectId) -> Vec<(String, HostValue)> {
    let mut out = Vec::new();
    let mut usable = Vec::new();
    let mut modes = Vec::new();
    let abilities = world.twoda("abi_base");
    if let Some(abilities) = abilities.as_deref() {
        for ability in world.creature_ability_list(id) {
            let Some(row) = abilities.find_row("ID", &ability.to_string()) else {
                continue;
            };
            if row.int("ShowIntactics") == 0 {
                continue;
            }
            match row.int("UseType") {
                USE_ABILITY => usable.push(ability),
                USE_MODE => modes.push(ability),
                _ => {}
            }
        }
    }
    push_list(&mut out, "Abilities", id.0, &usable);
    push_list(&mut out, "Modal", id.0, &modes);

    let mut items: [Vec<i32>; 3] = Default::default();
    for item in world.usable_items() {
        let Some(row) = world
            .usable_item_ability(item)
            .and_then(|ability| abilities.as_deref()?.find_row("ID", &ability.to_string()))
        else {
            continue;
        };
        if row.int("ShowIntactics") == 0 {
            continue;
        }
        for (index, list) in items.iter_mut().enumerate() {
            if row.int("TargetType") & (1 << index) != 0 {
                list.push(item.0 as i32);
            }
        }
        let name = item_name(world, item);
        let icon = world
            .creation
            .items
            .get(&item)
            .map(|info| info.icon.clone())
            .unwrap_or_default();
        out.push((
            format!("Objects.{}.Name", item.0),
            HostValue::String(name.into()),
        ));
        out.push((
            format!("Objects.{}.Icon", item.0),
            HostValue::String(icon.into()),
        ));
    }
    for (index, list) in items.iter().enumerate() {
        push_list(&mut out, "Items", 1 << index, list);
    }

    // Both native pickers expand the party pool at +0x244, including reserve followers.
    let hero = world.hero();
    if let Some(hero) = hero {
        out.push((HERO.to_owned(), HostValue::Number(f64::from(hero.0))));
    }
    let followers: Vec<ObjectId> = world
        .pool_roster()
        .into_iter()
        .filter(|&member| Some(member) != hero)
        .collect();
    out.push((
        format!("{FOLLOWERS}.Count"),
        HostValue::Number(followers.len() as f64),
    ));
    for (i, &member) in followers.iter().enumerate() {
        out.push((
            format!("{FOLLOWERS}.{i}"),
            HostValue::Number(f64::from(member.0)),
        ));
        let name = world.object_name_text(member);
        out.push((
            format!("Objects.{}.Name", member.0),
            HostValue::String(name.into()),
        ));
    }
    out
}

/// The published list of the party's followers (the hero left out), which the target picker expands the
/// per-follower target type into.
pub const FOLLOWERS: &str = "Tactics.Options.Followers";
pub const HERO: &str = "Tactics.Options.Hero";

/// Publish a list: `<name>.<i>` for each entry, in order.
fn push_list(out: &mut Vec<(String, HostValue)>, kind: &str, key: u32, list: &[i32]) {
    let name = tactic_option_name(kind, key);
    out.push((
        format!("{name}.Count"),
        HostValue::Number(list.len() as f64),
    ));
    for (i, value) in list.iter().enumerate() {
        out.push((format!("{name}.{i}"), HostValue::Number(f64::from(*value))));
    }
}

/// The token prefix of the tactic rows the movie reads and writes (`<LIST>.<n>.<Field>`).
pub const LIST: &str = "GUI.SelectedChar.Tactics.TacticsList";

/// The `tacticstargettypes` row of the Follower target (the movie's `TARGET_FOLLOWER`): the row names one follower.
const TARGET_FOLLOWER: i32 = 6;

/// The tactic list the rows on the screen hold now: each row's fields as the movie has them (`value` reads a token of
/// the screen), and the entry's own value where the movie has not set a field. `Enabled` is a boolean or a number.
pub fn list_from_rows(current: &[Tactic], value: &dyn Fn(&str) -> HostValue) -> Vec<Tactic> {
    current
        .iter()
        .enumerate()
        .map(|(n, tactic)| {
            let field = |name: &str, now: i32| match value(&format!("{LIST}.{n}.{name}")) {
                HostValue::Number(v) => v as i32,
                _ => now,
            };
            let enabled = match value(&format!("{LIST}.{n}.Enabled")) {
                HostValue::Boolean(b) => b,
                HostValue::Number(v) => v != 0.0,
                _ => tactic.enabled,
            };
            let target_type = field("Target", tactic.target_type);
            // The Follower row's picked follower is the entry's target object (`TargetID`, `PickedTargetID` in the movie);
            // a row of another type published its type there, which is not an object
            let target_object = if target_type == TARGET_FOLLOWER {
                field("TargetID", tactic.target_object).max(0)
            } else {
                0
            };
            Tactic {
                enabled,
                target_object,
                target_type,
                condition: field("Condition", tactic.condition),
                condition_object: field("ConditionID", tactic.condition_object).max(0),
                command: field("Command", tactic.command),
                command_param: field("CommandParam", tactic.command_param),
                command_item: field("CommandItem", tactic.command_item),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::det::HashMap;

    fn reader(tokens: HashMap<String, HostValue>) -> impl Fn(&str) -> HostValue {
        move |name: &str| tokens.get(name).cloned().unwrap_or(HostValue::Null)
    }

    #[test]
    fn the_rows_the_movie_wrote_replace_the_entry_and_unset_fields_keep_it() {
        let current = vec![Tactic {
            enabled: true,
            target_type: 2,
            condition: 74,
            command: 4,
            command_param: 10,
            command_item: 0,
            ..Default::default()
        }];
        let mut tokens: HashMap<String, HostValue> = HashMap::default();
        tokens.insert(format!("{LIST}.0.Enabled"), HostValue::Boolean(false));
        tokens.insert(format!("{LIST}.0.Target"), HostValue::Number(4.0));
        tokens.insert(format!("{LIST}.0.Condition"), HostValue::Number(149.0));
        tokens.insert(format!("{LIST}.0.ConditionID"), HostValue::Number(172.0));
        tokens.insert(format!("{LIST}.0.CommandParam"), HostValue::Number(3044.0));
        let rows = list_from_rows(&current, &reader(tokens));
        assert_eq!(
            rows,
            vec![Tactic {
                enabled: false,
                target_type: 4,
                condition: 149,
                condition_object: 172,
                command: 4,
                command_param: 3044,
                command_item: 0,
                ..Default::default()
            }]
        );
    }

    #[test]
    fn a_follower_row_keeps_the_picked_follower_as_its_target_object() {
        let current = vec![
            Tactic {
                target_type: 6,
                ..Tactic::default()
            };
            2
        ];
        let mut tokens: HashMap<String, HostValue> = HashMap::default();
        tokens.insert(format!("{LIST}.0.TargetID"), HostValue::Number(4_000_321.0));
        // the movie's none (-1) and a non-follower row's type are not objects
        tokens.insert(format!("{LIST}.1.TargetID"), HostValue::Number(-1.0));
        let rows = list_from_rows(&current, &reader(tokens));
        assert_eq!((rows[0].target_type, rows[0].target_object), (6, 4_000_321));
        assert_eq!(rows[1].target_object, 0);
        let mut tokens: HashMap<String, HostValue> = HashMap::default();
        tokens.insert(format!("{LIST}.0.Target"), HostValue::Number(3.0));
        tokens.insert(format!("{LIST}.0.TargetID"), HostValue::Number(3.0));
        let rows = list_from_rows(&current, &reader(tokens));
        assert_eq!((rows[0].target_type, rows[0].target_object), (3, 0));
    }

    #[test]
    fn an_item_row_keeps_its_item() {
        let current = vec![Tactic {
            enabled: true,
            command: 7,
            ..Tactic::default()
        }];
        let mut tokens: HashMap<String, HostValue> = HashMap::default();
        tokens.insert(
            format!("{LIST}.0.CommandItem"),
            HostValue::Number(4_000_123.0),
        );
        let rows = list_from_rows(&current, &reader(tokens));
        assert_eq!((rows[0].command, rows[0].command_item), (7, 4_000_123));
    }
}
