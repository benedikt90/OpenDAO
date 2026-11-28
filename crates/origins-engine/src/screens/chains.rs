//! The ability chains of the creation and level-up screens: the Skills, Talents and Spells lists the movies
//! read as `CharGenCreature.Stats.<list>.<n>`, one entry per ability with its `AbilityTemplate.*` fields and
//! the answers of `GetAbilityAttributes` (the engine's `FindAbilityChains` gives the same lists).
//!
//! The creation screen (`newgame`) and the level-up screen both publish these values. The lists follow the
//! creature's class (its talents by the class's GUI type) and the abilities it already has.

use std::collections::{HashMap, HashSet};

use aurora::gda::{Row, Table};
use dragonage::chargen;
use dragonage::world::World;
use flash::avm::HostValue;
use nwscript::ObjectId;

/// One list of the chains: its name in the movie (`SkillChains`, `TalentChains`, `SpellChains`), the ability
/// ids in order, and the values that publish them (the list's entries and their fields).
pub struct ChainList {
    pub list: &'static str,
    pub ids: Vec<i32>,
    pub values: Vec<(String, HostValue)>,
}

/// The movie appends a rank only when its prerequisite is the previous icon in the same
/// category (AbilityChainContainer.GoesAtEndOfLastChain in chargen.gfx). The executable walks
/// each chain before the next root (0x62e008); the ability table itself is in ID order.
fn ordered_chain_rows(abilities: &Table, ids: Vec<i32>) -> Vec<(i32, Row<'_>)> {
    let mut rows = HashMap::new();
    let mut members = Vec::new();
    for id in ids {
        let Some(row) = abilities
            .row_for_numeric_id(id)
            .and_then(|i| abilities.row(i))
        else {
            continue;
        };
        if row.string("Label").starts_with("INVALID") || rows.contains_key(&id) {
            continue;
        }
        rows.insert(id, row);
        members.push(id);
    }

    let mut children = HashMap::<i32, Vec<i32>>::new();
    let mut roots = Vec::new();
    for &id in &members {
        let row = rows[&id];
        let parent = row.int("PrereqAbility");
        if parent > 0
            && rows
                .get(&parent)
                .is_some_and(|p| p.int("GUIType") == row.int("GUIType"))
        {
            children.entry(parent).or_default().push(id);
        } else {
            roots.push(id);
        }
    }

    let mut result = Vec::with_capacity(members.len());
    let mut visited = HashSet::new();
    let mut stack = Vec::new();
    // A malformed cyclic prerequisite in an add-in still displays each member once.
    for root in roots.into_iter().chain(members) {
        stack.push(root);
        while let Some(id) = stack.pop() {
            if visited.insert(id) {
                result.push((id, rows[&id]));
                if let Some(next) = children.get(&id) {
                    stack.extend(next.iter().rev().copied());
                }
            }
        }
    }
    result
}

/// The chains of a creature (read by the movie under `prefix`: `CharGenCreature` or `GUI.SelectedChar`) of class `class` that has the abilities `owned`
/// (`humanoid`: its appearance fights with `combat_humanoid`, which the weapon-style talent trees need). `talk` gives the text of a
/// string reference (the ability's name, read as a string by the tooltip). A `learner` is the creature
/// spending points in character creation or level-up. Empty when the install has no ability table.
pub fn ability_chains(
    world: &mut World,
    prefix: &str,
    class: i32,
    owned: &[i32],
    humanoid: bool,
    learner: Option<ObjectId>,
    talk: impl Fn(u32) -> Option<String>,
) -> Vec<ChainList> {
    let Some(abilities) = world.twoda("abi_base") else {
        return Vec::new();
    };
    // The class's GUI type: the `guitypes` row whose Ability is the class's StartingAbility1
    let class_gui = match (class, world.twoda("cla_data"), world.twoda("guitypes")) {
        (0, _, _) => None,
        (class, Some(classes), Some(guitypes)) => classes
            .find_row("ID", &class.to_string())
            .and_then(|row| chargen::class_gui_type(&guitypes, row.int("StartingAbility1"))),
        _ => None,
    };
    // The class's own starting abilities count as held: the creation lists the tree before the hero is granted them
    let mut held = owned.to_vec();
    held.extend(world.class_starting_abilities(class as u32));
    let talents = world.twoda("guitypes").map_or_else(Vec::new, |guitypes| {
        chargen::talent_chain_members(&abilities, &guitypes, &held, humanoid)
    });
    let spells = class_gui.map_or_else(Vec::new, |gui| {
        chargen::spell_chain_members(&abilities, gui)
    });
    let skills = chargen::chain_members(&abilities, chargen::ABILITY_SKILL, chargen::GUI_SKILL);
    let learning = learner.map(|id| (id, world.ability_learning_level(id)));
    [
        ("SkillChains", skills),
        ("TalentChains", talents),
        ("SpellChains", spells),
    ]
    .into_iter()
    .map(|(list, ids)| {
        let rows = ordered_chain_rows(&abilities, ids);
        let mut ids = Vec::with_capacity(rows.len());
        let mut values = Vec::new();
        for (i, (id, row)) in rows.into_iter().enumerate() {
            ids.push(id);
            let base = format!("{prefix}.Stats.{list}.{i}");
            // A row is a structure with an ID member. BookAbilityIcon observes the row
            // itself, then rereads .DisplayState when a purchase changes a member.
            values.push((base.clone(), HostValue::Undefined));
            let fields = [
                ("ID", f64::from(id)),
                (
                    "AbilityTemplate.AbilityType",
                    f64::from(row.int("AbilityType")),
                ),
                (
                    "AbilityTemplate.NameStrRef",
                    f64::from(row.int("NameStrRef")),
                ),
                (
                    "AbilityTemplate.DescStrRef",
                    f64::from(row.int("DescStrRef")),
                ),
                (
                    "AbilityTemplate.TooltipStrRef",
                    f64::from(row.int("ToolTipStrRef")),
                ),
                (
                    "AbilityTemplate.PrereqLevel",
                    f64::from(row.int("PrereqLevel")),
                ),
                (
                    "AbilityTemplate.PrereqAttributeID",
                    f64::from(row.int("PrereqAttribute")),
                ),
                (
                    "AbilityTemplate.PrereqAttributeValue",
                    f64::from(row.int("PrereqAttValue")),
                ),
                ("AbilityTemplate.Cost", f64::from(row.float("Cost"))),
                (
                    "AbilityTemplate.CostUpkeep",
                    f64::from(row.float("CostUpkeep")),
                ),
                ("AbilityTemplate.Conditions", 0.0),
                ("AbilityTemplate.ConditionMode", 0.0),
                ("AbilityTemplate.Cooldown", f64::from(row.float("Cooldown"))),
                ("AbilityTemplate.Speed", 0.0),
                ("AbilityTemplate.Rank", 0.0),
                ("AbilityTemplate.RequiresCombatTraining", 0.0),
            ];
            for (field, value) in fields {
                values.push((format!("{base}.{field}"), HostValue::Number(value)));
            }
            // What the engine's GetAbilityAttributes answers for the token: the use type, icon, GUI type,
            // prerequisite ability and the display state (1 have, 2 available, 3 locked by prerequisites)
            let prereq = row.int("PrereqAbility");
            let state = if owned.contains(&id) {
                1.0
            } else {
                let available = match learning {
                    Some((learner, level)) => {
                        world.ability_row_prerequisites_met(learner, row, owned, level)
                    }
                    None => prereq <= 0 || owned.contains(&prereq),
                };
                if available { 2.0 } else { 3.0 }
            };
            for (field, value) in [
                ("UseType", f64::from(row.int("UseType"))),
                ("GUIType", f64::from(row.int("GUIType"))),
                ("PrereqAbility", f64::from(prereq.max(0))),
                ("DisplayState", state),
            ] {
                values.push((format!("{base}.{field}"), HostValue::Number(value)));
            }
            values.push((
                format!("{base}.Icon"),
                HostValue::String(row.string("Icon").into()),
            ));
            // The name the tooltip reads as a string (`GetString`), from the talk table
            let name = talk(row.int("NameStrRef") as u32).unwrap_or_default();
            values.push((
                format!("{base}.AbilityTemplate.Name"),
                HostValue::String(name.into()),
            ));
        }
        ChainList { list, ids, values }
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warrior_talents_form_two_rows_even_when_ranks_are_interleaved() {
        let table = Table::parse(b"2DA V2.0\n\n ID GUIType PrereqAbility Label\n0 0 0 0 INVALID_TALENT\n1 14 101 4022 Powerful\n2 17 101 808 Bravery\n3 19 101 4022 Precise\n4 20 101 3016 Perfect\n5 808 101 14 Threaten\n6 3016 101 3041 Disengage\n7 3021 101 17 DeathBlow\n8 3041 101 19 Taunt\n9 100 9 14 OtherTree\n").unwrap();
        let ids = vec![0, 14, 17, 19, 20, 808, 3016, 3021, 3041, 100];
        let sorted: Vec<_> = ordered_chain_rows(&table, ids)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(sorted, [14, 808, 17, 3021, 19, 3041, 3016, 20, 100]);
    }
}
