//! The crafting screen (`crafting.gfx`, ShowCraftingGUI): what it reads from the game, and what it asks of the game.
//!
//! What the movie reads (verified in its ActionScript, `tools gfx-as crafting`): `GUICrafting.Skill` (a rank id; the
//! movie maps it to a tab with `BaseCraftingSkillOf`), `GUICrafting.Recipes` (the count), and for each recipe N
//! `GUICrafting.Recipes.N.{ID,Skill,Type,ProductName,ProductIcon,ProductDescription,ProductAbilityID,HaveAllIngredients}`
//! and its ingredients: the list token `GUICrafting.Recipes.N.Ingredients` (the members) and the rows
//! `...Ingredients.<i>.{Name,Icon,Need,Have}`. The movie files the recipes under their tabs itself, so every recipe is
//! sent. The selected character is `GUI.SelectedChar.{ID,Name}`. The movie asks `DAExternalCommands.HasAbility` for
//! each recipe's skill, answered from `Query.HasAbility.<owner>.<ability>` (the level-up's query, see `levelup`).
//!
//! What it sends: `GUICrafting.CraftItem` with the recipe's ID and the selected character (the order of the two
//! arguments is not decoded, so [`command`] takes the recipe as the argument that names a recipe in the table).

use std::collections::BTreeMap;

use flash::avm::HostValue;
use nwscript::ObjectId;

use super::inventory::{localized, text};
use crate::object;
use crate::rules::crafting::{self, CraftError, Group, Recipe};
use crate::world::World;

/// The movie of the screen.
pub const MOVIE: &str = "crafting";

/// What the screen is showing: the selected character, and the rank id the tab opens on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    /// The selected character (the crafter).
    pub owner: ObjectId,
    /// The rank id the screen was opened with (`GUICrafting.Skill`).
    pub skill: i32,
}

/// The screen's text and icons for one blueprint (a product or an ingredient), read from its UTI.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Blueprint {
    pub name: String,
    pub icon: String,
    pub description: String,
    pub ability: i32,
}

/// What the screen asked the game to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Make the recipe with table id `recipe` for the selected character.
    Craft { recipe: i32 },
}

/// The published answers of `AbilityExists`: `Query.AbilityExists.<ability>`, read by the backend's call.
pub const ABILITY_EXISTS: &str = "Query.AbilityExists";

/// The base rank id of each tab (the first id of its range in `crafting::group_of`).
pub fn base_skill(group: Group) -> i32 {
    match group {
        Group::Traps => 100041,
        Group::Herbalism => 100061,
        Group::Poisons => 100071,
        Group::Runes => 410000,
    }
}

/// The tabs in the order the screen opens on them.
pub const TABS: [Group; 4] = [Group::Traps, Group::Herbalism, Group::Poisons, Group::Runes];

/// The tab `owner` opens on, and the rank id it sends. `ability` is the int the script gave `ShowCraftingGUI`: the
/// exe copies it into the `ShowCraftingGUIMessage` (field +4, `FUN_00663ab0`) and hands it to the HUD window's state
/// object (`FUN_0060b300`, vtable slot 0x54), and `skill_crafting.ncs` passes the event's int 0, the id of the skill
/// ability that was used (100041, 100061 or 100071 in `abi_base`). So the screen opens on that ability's tab, with that
/// id as `GUICrafting.Skill`. Verified: the message path and the script's argument; not read: what slot 0x54 does with
/// it (taken to be the `Skill` member, the movie then maps the id with `BaseCraftingSkillOf`).
///
/// ponytail: an `ability` that is no crafting rank (the debug open passes 1) falls back to the port's old rule: the tab
/// the screen last showed (`last`, when the character has a rank in it), else the first tab the character has any rank
/// in (traps, herbalism, poisons, runes order), else the first tab with the base rank.
pub fn opening(world: &World, owner: ObjectId, ability: i32, last: Option<Group>) -> View {
    if crafting::group_of(ability).is_some() {
        return View {
            owner,
            skill: ability,
        };
    }
    let abilities = world
        .rules
        .creatures
        .get(&owner)
        .map(|c| c.abilities.clone())
        .unwrap_or_default();
    let rank_in = |group| {
        abilities
            .iter()
            .find(|&&a| crafting::group_of(a) == Some(group))
            .copied()
    };
    if let Some(rank) = last.and_then(rank_in) {
        return View { owner, skill: rank };
    }
    for group in TABS {
        if let Some(rank) = rank_in(group) {
            return View { owner, skill: rank };
        }
    }
    View {
        owner,
        skill: base_skill(TABS[0]),
    }
}

/// The text and icons of the blueprints of `resrefs` (each once), for the screen to read. Read when the screen opens:
/// the UTI is parsed, so it is not done every frame.
pub fn blueprints(world: &mut World, resrefs: &[String]) -> BTreeMap<String, Blueprint> {
    let mut out = BTreeMap::new();
    for resref in resrefs {
        let key = resref.to_ascii_lowercase();
        if out.contains_key(&key) {
            continue;
        }
        let mut blueprint = Blueprint::default();
        if let Some(gff) = world.blueprint(resref, "uti", b"UTI ") {
            let top = gff.top();
            let name = object::locstring(&top, "LocalizedName");
            blueprint.name = localized(world, &name);
            let description = object::locstring(&top, "Description");
            blueprint.description = localized(world, &description);
            blueprint.icon = top.get_string("Icon").ok().flatten().unwrap_or_default();
            blueprint.ability = top.get_sint("AbilityID").ok().flatten().unwrap_or(0) as i32;
        }
        out.insert(key, blueprint);
    }
    out
}

/// The token the movie reads its tab from (`GUICrafting.Skill`). The movie writes it itself when a tab is clicked
/// (`CraftingTypeButton.OnButtonAction`), and its observer switches the tab on each change, so the game feeds it
/// once, as the screen's start value ([`start_values`]), and never again.
pub const SKILL_TOKEN: &str = "GUICrafting.Skill";

/// The start value of [`SKILL_TOKEN`] for `view`: the tab the screen opens on.
pub fn start_values(view: View) -> Vec<(String, HostValue)> {
    vec![(SKILL_TOKEN.into(), number(view.skill))]
}

/// The values the screen reads for `view`: every recipe of the table, its product and ingredients, and the selected
/// character's name and ability answers. Not [`SKILL_TOKEN`]: the game feeds that as a start value, since the feed
/// runs every frame and would undo a tab the movie has just chosen.
pub fn values(
    world: &mut World,
    view: View,
    blueprints: &BTreeMap<String, Blueprint>,
) -> Vec<(String, HostValue)> {
    // The name the other screens show (`object_name_text`), not the object's tag: the header read "[PC: Fakoo McFakeston]"
    // (the hero's tag) over a hero the party bar calls Александра (pass 653)
    let name = world.object_name_text(view.owner);
    let runes = base_skill(Group::Runes);
    let runes_exist = world.ability_exists(runes);
    // Only the recipes the party has learned (a recipe item taken, `World::known_recipes`) are listed, as the original's
    // screen lists the party's recipes (audit-items row 39).
    let known = world.known_recipes();
    let recipes: Vec<&Recipe> = world
        .rules
        .tables()
        .recipes
        .iter()
        .filter(|recipe| known.contains(&recipe.id))
        .collect();
    let abilities = world
        .rules
        .creatures
        .get(&view.owner)
        .map(|c| c.abilities.clone())
        .unwrap_or_default();
    let mut out = vec![
        ("GUI.SelectedChar.ID".into(), number(view.owner.0)),
        ("GUI.SelectedChar.Name".into(), text(&name)),
    ];
    // The movie asks `AbilityExists(ABI_RUNE_CRAFTING)` and hides the Runes tab (moving the others over) when it is false
    // (verified in `crafting.gfx`, `CraftingIcons_mc_init`); the base game's `abi_*` sheet has no row 410000
    out.push((
        format!("{ABILITY_EXISTS}.{runes}"),
        HostValue::Boolean(runes_exist),
    ));
    for (n, recipe) in recipes.iter().enumerate() {
        let prefix = format!("GUICrafting.Recipes.{n}");
        // The movie counts the recipes with GetNumMembers("GUICrafting.Recipes"), which counts the consecutive
        // `<list>.<i>` values (see `GuiBackend::list_length`): each recipe is its own index entry.
        out.push((prefix.clone(), number(n as u32)));
        let product = blueprints
            .get(&recipe.item_created.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default();
        out.push((format!("{prefix}.ID"), number(recipe.id)));
        out.push((format!("{prefix}.Skill"), number(recipe.skill)));
        out.push((format!("{prefix}.Type"), number(recipe.recipe_type)));
        out.push((format!("{prefix}.ProductName"), text(&product.name)));
        out.push((format!("{prefix}.ProductIcon"), text(&product.icon)));
        out.push((
            format!("{prefix}.ProductDescription"),
            text(&product.description),
        ));
        out.push((
            format!("{prefix}.ProductAbilityID"),
            number(product.ability),
        ));
        let mut all = true;
        for (i, (resref, need)) in recipe.ingredients.iter().enumerate() {
            let have = crafting::held(world, resref);
            all &= have >= *need;
            let part = blueprints
                .get(&resref.to_ascii_lowercase())
                .cloned()
                .unwrap_or_default();
            let row = format!("{prefix}.Ingredients.{i}");
            out.push((row.clone(), number(i as u32)));
            out.push((format!("{row}.Name"), text(&part.name)));
            out.push((format!("{row}.Icon"), text(&part.icon)));
            out.push((format!("{row}.Need"), number(*need)));
            out.push((format!("{row}.Have"), number(have)));
        }
        // No value for `{prefix}.Ingredients` (the list token): it is a structure, so the game tells the rows' list
        // when a member changes (`GuiBackend::notify_value`). A constant here would never tell it.
        out.push((
            format!("{prefix}.HaveAllIngredients"),
            number(i32::from(all)),
        ));
        out.push((
            format!("Query.HasAbility.{}.{}", view.owner.0, recipe.skill),
            HostValue::Boolean(abilities.contains(&recipe.skill)),
        ));
    }
    // Each tab's sticky asks for the base id (`CraftingIcons_mc_init`, `nAbilityID`) and is disabled without it, so the
    // answer is given for every base, not only for the skills of the table's recipes (the runes have none in the install,
    // so their tab could never be enabled).
    for group in TABS {
        let base = base_skill(group);
        out.push((
            format!("Query.HasAbility.{}.{base}", view.owner.0),
            HostValue::Boolean(abilities.contains(&base)),
        ));
    }
    out
}

/// The command a message of the crafting screen asks for, for the selected character `owner`. None for a message it
/// does not handle, or one that names no recipe of the table.
pub fn command(world: &World, name: &str, args: &[String], owner: ObjectId) -> Option<Command> {
    if name != "GUICrafting.CraftItem" {
        return None;
    }
    let recipes = &world.rules.tables().recipes;
    let known = world.known_recipes();
    let recipe = args
        .iter()
        .filter_map(|arg| arg.trim().parse::<i64>().ok())
        .filter(|&n| n != i64::from(owner.0))
        .find(|&n| {
            recipes
                .iter()
                .any(|r| i64::from(r.id) == n && known.contains(&r.id))
        })?;
    Some(Command::Craft {
        recipe: recipe as i32,
    })
}

/// Carry out `command` for `view`. Returns a line for the log.
pub fn apply(world: &mut World, view: View, command: Command) -> String {
    match command {
        Command::Craft { recipe } => {
            let Some(recipe) = find_recipe(world, recipe) else {
                return format!("craft {recipe}: no such recipe");
            };
            let has = world
                .rules
                .creatures
                .get(&view.owner)
                .is_some_and(|c| c.abilities.contains(&recipe.skill));
            if !has {
                return format!(
                    "craft {}: the character does not have skill {}",
                    recipe.id, recipe.skill
                );
            }
            match crafting::craft(world, view.owner, &recipe) {
                Ok(product) => format!(
                    "made {} ({}) from recipe {}",
                    product.0, recipe.item_created, recipe.id
                ),
                Err(CraftError::Missing { resref, need, have }) => {
                    format!("craft {}: {resref} {have} of {need}", recipe.id)
                }
            }
        }
    }
}

/// The recipe with table id `id`, as a copy (a craft takes the world mutably).
fn find_recipe(world: &World, id: i32) -> Option<Recipe> {
    crafting::find(&world.rules.tables().recipes, id).cloned()
}

fn number<T: Into<f64>>(n: T) -> HostValue {
    HostValue::Number(n.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::{object_type, test_world, Object};

    /// A hero who has the herbalism rank 100062 (not the base) gets the herbalism tab, sends that rank, and sees a
    /// herbalism recipe as makeable (the query) only when the ingredients are held.
    #[test]
    fn the_tab_is_the_first_one_the_character_has_a_rank_in() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.rules.creatures.entry(hero).or_default().abilities = vec![4023, 100062, 100071];
        assert_eq!(
            opening(&world, hero, 1, None),
            View {
                owner: hero,
                skill: 100062
            }
        );
        world.rules.creatures.entry(hero).or_default().abilities = vec![4023];
        assert_eq!(
            opening(&world, hero, 1, None).skill,
            base_skill(Group::Traps)
        );
    }

    /// The ability the script names decides the tab, whatever ranks the character has (the exe passes the int on).
    #[test]
    fn the_ability_the_script_names_opens_its_tab() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.rules.creatures.entry(hero).or_default().abilities = vec![100041];
        assert_eq!(
            opening(&world, hero, 100071, Some(Group::Traps)).skill,
            100071
        );
        assert_eq!(opening(&world, hero, 100061, None).skill, 100061);
    }

    /// The tab the screen last showed opens first, when the character has a rank in it; otherwise the first tab does.
    #[test]
    fn the_last_tab_used_opens_first_when_the_character_has_its_skill() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.rules.creatures.entry(hero).or_default().abilities = vec![100062, 100071];
        assert_eq!(opening(&world, hero, 1, Some(Group::Poisons)).skill, 100071);
        assert_eq!(opening(&world, hero, 1, Some(Group::Runes)).skill, 100062);
    }

    /// A herbalist (the rank 100061) with a recipe of two elfroot in the party backpack.
    fn herbalist() -> (World, ObjectId, i32) {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.rules.creatures.entry(hero).or_default().abilities = vec![100061];
        world.rules.tables.recipes.push(Recipe {
            id: 7,
            label: "poultice".into(),
            recipe_type: 3,
            skill: 100061,
            ingredients: vec![("gen_im_cft_reg_elfroot".into(), 2)],
            item_created: "gen_im_qck_health_101".into(),
        });
        world.learn_recipe(7);
        (world, hero, 7)
    }

    /// Pass 767: a recipe is listed and craftable only once learned, and taking its recipe item into the party's
    /// items learns it (the item's `CraftingRecipeID`).
    #[test]
    fn a_recipe_item_teaches_its_recipe_and_only_learned_recipes_are_listed() {
        let (mut world, hero, id) = herbalist();
        world.game.learned_recipes.clear();
        let recipe = id.to_string();
        let ask = |world: &World| {
            command(
                world,
                "GUICrafting.CraftItem",
                std::slice::from_ref(&recipe),
                hero,
            )
        };
        assert_eq!(ask(&world), None, "not learned yet");
        let listed = |world: &mut World| {
            let blueprints = BTreeMap::new();
            let view = View {
                owner: hero,
                skill: 100061,
            };
            let values = values(world, view, &blueprints);
            values.iter().any(|(key, _)| key == "GUICrafting.Recipes.0")
        };
        assert!(!listed(&mut world));
        let scroll = world.new_item("rcp", "", 1, crate::spawn::Placement::default());
        world.rules.items.get_mut(&scroll).unwrap().base_item = 108;
        world.creation.items.get_mut(&scroll).expect("info").recipe = id;
        assert!(world.take_into_backpack(scroll, hero));
        assert_eq!(ask(&world), Some(Command::Craft { recipe: id }));
        assert!(listed(&mut world));
        assert!(!world.contains(scroll), "learning consumes the scroll");
        assert!(world.known_recipes().contains(&id));
    }

    #[test]
    fn a_craft_message_names_the_recipe_and_not_the_crafter() {
        let (world, hero, id) = herbalist();
        let recipe = id.to_string();
        let crafter = hero.0.to_string();
        assert_eq!(
            command(
                &world,
                "GUICrafting.CraftItem",
                &[crafter.clone(), recipe.clone()],
                hero
            ),
            Some(Command::Craft { recipe: id })
        );
        assert_eq!(
            command(&world, "GUICrafting.CraftItem", &[recipe, crafter], hero),
            Some(Command::Craft { recipe: id }),
            "the order of the two arguments is not decoded"
        );
        assert_eq!(command(&world, "GUICrafting.Other", &[], hero), None);
        assert_eq!(
            command(&world, "GUICrafting.CraftItem", &["99".into()], hero),
            None
        );
    }

    /// The craft message makes the product from the held ingredients; a short party is refused with the count.
    #[test]
    fn a_craft_takes_the_ingredients_and_says_what_it_did() {
        let (mut world, hero, id) = herbalist();
        let view = View {
            owner: hero,
            skill: 100061,
        };
        let elf = world
            .create_item(hero, "gen_im_cft_reg_elfroot", "", 1)
            .unwrap();
        assert_eq!(
            apply(&mut world, view, Command::Craft { recipe: id }),
            "craft 7: gen_im_cft_reg_elfroot 1 of 2"
        );
        assert!(world.contains(elf), "a refused craft takes nothing");
        let more = world
            .create_item(hero, "gen_im_cft_reg_elfroot", "", 1)
            .unwrap();
        world.take_into_backpack(elf, hero);
        world.take_into_backpack(more, hero);
        let line = apply(&mut world, view, Command::Craft { recipe: id });
        assert!(line.starts_with("made "), "{line}");
        assert!(!world.contains(elf) && !world.contains(more));
    }

    /// The shape the movie needs, through the GUI backend the movie talks to: `GetNumMembers` of the recipe list and of
    /// the ingredient list counts what the screen sets (a list of n rows is n index entries, see `inventory::list`).
    #[test]
    fn the_movie_counts_the_recipes_and_their_ingredients_through_the_backend() {
        use crate::guibackend::{GuiBackend, NoGameCallbacks};
        let (mut world, hero, _) = herbalist();
        let view = View {
            owner: hero,
            skill: 100061,
        };
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        for (key, value) in values(&mut world, view, &BTreeMap::new()) {
            backend.set_value(&key, value);
        }
        assert_eq!(
            backend.command("GetNumMembers", "GUICrafting.Recipes"),
            HostValue::Number(1.0)
        );
        assert_eq!(
            backend.command("GetNumMembers", "GUICrafting.Recipes.0.Ingredients"),
            HostValue::Number(1.0)
        );
        assert_eq!(
            backend.value("GUICrafting.Recipes.0.Ingredients.0.Need"),
            HostValue::Number(2.0)
        );
    }

    /// After a craft the values the screen feeds again show the counts the craft left: the movie's refresh reads them
    /// (the rows' Have and the Create Item enable, HaveAllIngredients), so they must be the new ones.
    #[test]
    fn the_values_after_a_craft_show_the_counts_it_left() {
        let (mut world, hero, id) = herbalist();
        let view = View {
            owner: hero,
            skill: 100061,
        };
        for _ in 0..2 {
            let elf = world
                .create_item(hero, "gen_im_cft_reg_elfroot", "", 1)
                .unwrap();
            world.take_into_backpack(elf, hero);
        }
        let get = |values: &[(String, HostValue)], key: &str| {
            values
                .iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        let before = values(&mut world, view, &BTreeMap::new());
        assert_eq!(
            get(&before, "GUICrafting.Recipes.0.Ingredients.0.Have"),
            Some(HostValue::Number(2.0))
        );
        assert_eq!(
            get(&before, "GUICrafting.Recipes.0.HaveAllIngredients"),
            Some(HostValue::Number(1.0))
        );
        let line = apply(&mut world, view, Command::Craft { recipe: id });
        assert!(line.starts_with("made "), "{line}");
        let after = values(&mut world, view, &BTreeMap::new());
        assert_eq!(
            get(&after, "GUICrafting.Recipes.0.Ingredients.0.Have"),
            Some(HostValue::Number(0.0))
        );
        assert_eq!(
            get(&after, "GUICrafting.Recipes.0.HaveAllIngredients"),
            Some(HostValue::Number(0.0))
        );
    }

    /// The rows' list (the movie's `IngredientsList`) observes the token `GUICrafting.Recipes.N.Ingredients` and
    /// regenerates its rows when the game delivers a change to it (`gui_manager::deliver_tokens`). The token is a
    /// structure, so it changes when a count under it does. A craft that takes an ingredient must change it, or the
    /// rows keep the counts from before the craft (window, pass 319: one craft behind).
    #[test]
    fn a_craft_changes_the_ingredient_list_token_so_the_rows_refresh() {
        use crate::guibackend::{GuiBackend, NoGameCallbacks};
        let (mut world, hero, id) = herbalist();
        let view = View {
            owner: hero,
            skill: 100061,
        };
        for _ in 0..2 {
            let elf = world
                .create_item(hero, "gen_im_cft_reg_elfroot", "", 1)
                .unwrap();
            world.take_into_backpack(elf, hero);
        }
        let token = "GUICrafting.Recipes.0.Ingredients";
        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        for (key, value) in values(&mut world, view, &BTreeMap::new()) {
            backend.set_value(&key, value);
        }
        let before = backend.notify_value(token);
        let line = apply(&mut world, view, Command::Craft { recipe: id });
        assert!(line.starts_with("made "), "{line}");
        for (key, value) in values(&mut world, view, &BTreeMap::new()) {
            backend.set_value(&key, value);
        }
        assert_ne!(before, backend.notify_value(token));
    }

    /// The values the movie reads: the recipe's ids, the ingredient rows, and the query for the rank.
    #[test]
    fn the_values_list_the_recipe_its_ingredients_and_the_rank_query() {
        let (mut world, hero, _) = herbalist();
        let view = View {
            owner: hero,
            skill: 100061,
        };
        let values = values(&mut world, view, &BTreeMap::new());
        let get = |key: &str| {
            values
                .iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        // The movie's count is GetNumMembers("GUICrafting.Recipes"): one index entry per recipe, and no more
        assert_eq!(get("GUICrafting.Recipes.0"), Some(HostValue::Number(0.0)));
        assert_eq!(get("GUICrafting.Recipes.1"), None);
        assert_eq!(
            get("GUICrafting.Recipes.0.Ingredients.0"),
            Some(HostValue::Number(0.0))
        );
        assert_eq!(get("GUICrafting.Recipes.0.Ingredients.1"), None);
        assert_eq!(
            get("GUICrafting.Recipes.0.Skill"),
            Some(HostValue::Number(100061.0))
        );
        assert_eq!(
            get("GUICrafting.Recipes.0.Ingredients.0.Need"),
            Some(HostValue::Number(2.0))
        );
        assert_eq!(
            get("GUICrafting.Recipes.0.HaveAllIngredients"),
            Some(HostValue::Number(0.0))
        );
        let query = format!("Query.HasAbility.{}.100061", hero.0);
        assert_eq!(get(&query), Some(HostValue::Boolean(true)));
    }

    /// The header names the crafter as the other screens do (`object_name_text`); it read the tag before ("PC: Fakoo
    /// McFakeston" over a hero the party bar calls by its name).
    #[test]
    fn the_header_names_the_crafter_by_its_name_and_not_its_tag() {
        let (mut world, hero, _) = herbalist();
        let object = world.object_mut(hero).unwrap();
        object.tag = "PC: Fakoo McFakeston".into();
        object.name = "Maric".into();
        let view = View {
            owner: hero,
            skill: 100061,
        };
        let name = values(&mut world, view, &BTreeMap::new())
            .into_iter()
            .find(|(k, _)| k == "GUI.SelectedChar.Name")
            .map(|(_, v)| v);
        assert_eq!(name, Some(HostValue::String("Maric".into())));
    }

    /// Each tab's sticky asks `HasAbility` for its base id, and is disabled unless it is answered true. The runes have no
    /// recipe in the install, so no recipe publishes an answer for 410000: the base id must be answered on its own.
    #[test]
    fn a_tab_is_enabled_by_its_base_id_even_with_no_recipe_of_that_skill() {
        let (mut world, hero, _) = herbalist();
        let view = View {
            owner: hero,
            skill: 100061,
        };
        let answer = |world: &mut World, key: &str| {
            values(world, view, &BTreeMap::new())
                .into_iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v)
        };
        let runes = format!("Query.HasAbility.{}.410000", hero.0);
        assert_eq!(answer(&mut world, &runes), Some(HostValue::Boolean(false)));
        world.rules.creatures.entry(hero).or_default().abilities = vec![100061, 410000];
        assert_eq!(answer(&mut world, &runes), Some(HostValue::Boolean(true)));
    }

    /// The tab token is the movie's own: the game feeds it once, as the start value, and the per-frame values leave
    /// it out. A feed of it every frame undid the tab a click had chosen (the poisons click set 100071, the next
    /// frame's feed set 100041 again, and the movie's observer never saw the change), so the tabs did not switch.
    #[test]
    fn the_tab_token_is_a_start_value_and_not_fed_every_frame() {
        let (mut world, hero, _) = herbalist();
        let view = View {
            owner: hero,
            skill: 100061,
        };
        let fed = values(&mut world, view, &BTreeMap::new());
        assert!(
            fed.iter().all(|(key, _)| key != SKILL_TOKEN),
            "the per-frame values must not carry {SKILL_TOKEN}"
        );
        assert_eq!(
            start_values(view),
            vec![(SKILL_TOKEN.to_string(), HostValue::Number(100061.0))]
        );
    }
}
