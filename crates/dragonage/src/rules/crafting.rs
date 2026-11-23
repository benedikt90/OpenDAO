//! Crafting recipes: the `crafting_recipes` table (herbalism, poisons, traps, coatings, restoratives, elemental,
//! lures and grenades). A recipe takes up to four ingredients (item resrefs with counts) and makes `ItemCreated`.
//!
//! Read as data only. Which rows the crafting screen offers for a skill, the `Skill` ids (100061 to 100064 in
//! the install, not talk-table strings and not decoded), and how a craft is completed (CraftItem, the ingredient
//! removal, the creation) are not decoded (gaps/gui-screens.md G11, items-and-interaction.md item 18).

use aurora::gda::Table;

use crate::events::{Event, EventType};

/// One crafting recipe.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recipe {
    pub id: i32,
    pub label: String,
    /// `Type`: a row of `crafting_recipe_types` (0 unknown, 1 coatings, 2 traps, 3 restorative, 4 poisons,
    /// 5 elemental, 6 lures, 7 grenades).
    pub recipe_type: i32,
    /// `Skill`: the id the screen filters by (its table is not decoded).
    pub skill: i32,
    /// The ingredients that are set: (item resref, count).
    pub ingredients: Vec<(String, i32)>,
    /// `ItemCreated`: the item blueprint the recipe makes.
    pub item_created: String,
}

/// The recipes of a `crafting_recipes` table. A row with no `ItemCreated` (the table's row 0 and any empty row)
/// is not a recipe.
pub fn read_recipes(table: &Table) -> Vec<Recipe> {
    let mut recipes = Vec::new();
    for row in (0..table.row_count()).filter_map(|i| table.row(i)) {
        let item_created = resref(row.string("ItemCreated"));
        if item_created.is_empty() {
            continue;
        }
        let ingredients = (1..=4)
            .filter_map(|n| {
                let ingredient = format!("Ingredient{n}");
                let count = format!("Count{n}");
                let item = resref(row.string(ingredient.as_str()));
                (!item.is_empty()).then(|| (item, row.int(count.as_str())))
            })
            .collect();
        recipes.push(Recipe {
            id: row.int("ID"),
            label: row.string("Label").to_string(),
            recipe_type: row.int("Type"),
            skill: row.int("Skill"),
            ingredients,
            item_created,
        });
    }
    recipes
}

impl crate::world::World {
    /// The resrefs the recipes name: each product and each ingredient, in table order (with repeats).
    pub fn recipe_resrefs(&self) -> Vec<String> {
        self.rules
            .tables()
            .recipes
            .iter()
            .flat_map(|recipe| {
                std::iter::once(recipe.item_created.clone())
                    .chain(recipe.ingredients.iter().map(|(resref, _)| resref.clone()))
            })
            .collect()
    }

    /// The `(id, skill)` of the recipe a harness names, see [`find_spec`].
    pub fn recipe_for(&self, spec: &str) -> Option<(i32, i32)> {
        find_spec(&self.rules.tables().recipes, spec).map(|recipe| (recipe.id, recipe.skill))
    }

    /// Teach the party the recipe with table id `id` (a recipe item's `CraftingRecipeID`, a load's list 16227).
    pub fn learn_recipe(&mut self, id: i32) {
        // The native recipe register (0x7408b0) appends an ID only on its first acquisition.
        if !self.game.learned_recipes.contains(&id) {
            self.game.learned_recipes.push(id);
        }
    }

    /// The recipes the party knows, for the save's list 16227: the ones the crafting screen lists
    /// ([`World::known_recipes`]: learned, or a recipe item held now).
    pub fn known_recipe_ids(&self) -> Vec<i32> {
        let mut ids = self.game.learned_recipes.clone();
        // Older Rust saves may contain a physical recipe item without an entry in the register.
        for item in self.party_pool() {
            if let Some(id) = self.creation.items.get(&item).map(|info| info.recipe) {
                if id > 0 && !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        ids
    }

    /// The recipes of crafting type `kind` (a `crafting_recipe_types` row), in table order.
    pub fn recipes_of(&self, kind: i32) -> Vec<&Recipe> {
        self.rules
            .tables()
            .recipes
            .iter()
            .filter(|recipe| recipe.recipe_type == kind)
            .collect()
    }
}

/// The crafting tabs the screen shows. The names are the movie's `Skill` strings (`crafting.gfx`, `BaseCraftingSkillOf`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Traps,
    Herbalism,
    Poisons,
    Runes,
}

/// The group of a recipe's `Skill` id, as the crafting movie maps it: 100041 to 100044 are traps, 100061 to 100064
/// herbalism, 100071 to 100074 poisons and 410000 to 410003 runes (`tools gfx-as crafting`, the chain in
/// `BaseCraftingSkillOf`). None for any other id: the movie logs a warning and shows nothing for it.
pub fn group_of(skill: i32) -> Option<Group> {
    match skill {
        100041..=100044 => Some(Group::Traps),
        100061..=100064 => Some(Group::Herbalism),
        100071..=100074 => Some(Group::Poisons),
        410000..=410003 => Some(Group::Runes),
        _ => None,
    }
}

/// The recipes the screen lists for `group`, in table order. The movie filters by the group of the recipe's
/// `Skill` (`LoadRecipes` files each recipe under `BaseCraftingSkillOf(Skill)`, then `Type`).
pub fn of_group(recipes: &[Recipe], group: Group) -> Vec<&Recipe> {
    recipes
        .iter()
        .filter(|recipe| group_of(recipe.skill) == Some(group))
        .collect()
}

/// The recipe with table id `id` (the `ID` column, which the screen sends back with a craft).
pub fn find(recipes: &[Recipe], id: i32) -> Option<&Recipe> {
    recipes.iter().find(|recipe| recipe.id == id)
}

/// The recipe a harness names (`play craft`): the table id when `spec` is a number that is one, else the first recipe whose
/// product blueprint is `spec`.
pub fn find_spec<'a>(recipes: &'a [Recipe], spec: &str) -> Option<&'a Recipe> {
    spec.parse::<i32>()
        .ok()
        .and_then(|id| find(recipes, id))
        .or_else(|| {
            recipes
                .iter()
                .find(|recipe| recipe.item_created.eq_ignore_ascii_case(spec))
        })
}

/// Why a craft did not happen. Nothing changes when a craft is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CraftError {
    /// The party holds `have` of `resref`, and the recipe needs `need`.
    Missing {
        resref: String,
        need: i32,
        have: i32,
    },
}

/// The party's items with `resref` and their stack sizes, in pool order (the backpack first, then the members).
fn units_of(world: &crate::world::World, resref: &str) -> Vec<(nwscript::ObjectId, i32)> {
    world
        .party_pool()
        .into_iter()
        .filter(|&item| {
            world
                .rules
                .items
                .get(&item)
                .is_some_and(|record| record.resref.eq_ignore_ascii_case(resref))
        })
        .map(|item| {
            let stack = world.creation.items.get(&item).map_or(1, |info| info.stack);
            (item, stack)
        })
        .collect()
}

/// How many of `resref` the party holds, in stack units (what the screen shows as an ingredient's `Have`).
pub fn held(world: &crate::world::World, resref: &str) -> i32 {
    units_of(world, resref).iter().map(|(_, stack)| stack).sum()
}

/// Make `recipe`: the party must hold every ingredient, counted in stack units. The counts are then taken from the
/// stacks in pool order, and one `ItemCreated` goes into the party backpack. The product is returned. Nothing changes
/// unless every ingredient is there. `owner` is the crafting creature (the item-acquired event names it; the product's
/// owner is the backpack, as a store purchase's is). Which holder the game counts is not decoded.
pub fn craft(
    world: &mut crate::world::World,
    owner: nwscript::ObjectId,
    recipe: &Recipe,
) -> Result<nwscript::ObjectId, CraftError> {
    // A resref that two ingredient slots name needs both counts together.
    for (resref, _) in &recipe.ingredients {
        let need: i32 = recipe
            .ingredients
            .iter()
            .filter(|(other, _)| other.eq_ignore_ascii_case(resref))
            .map(|(_, count)| count)
            .sum();
        let have: i32 = units_of(world, resref).iter().map(|(_, stack)| stack).sum();
        if have < need {
            return Err(CraftError::Missing {
                resref: resref.clone(),
                need,
                have,
            });
        }
    }
    for (resref, count) in &recipe.ingredients {
        let mut left = *count;
        for (item, stack) in units_of(world, resref) {
            if left <= 0 {
                break;
            }
            let take = stack.min(left);
            left -= take;
            if take == stack {
                world.destroy(item);
            } else if let Some(info) = world.creation.items.get_mut(&item) {
                info.stack = stack - take;
            }
        }
    }
    let product = world.new_item(
        &recipe.item_created,
        "",
        1,
        crate::spawn::Placement::default(),
    );
    world.take_into_backpack(product, owner);
    // CRAFT_ITEM (102) to the module, with the crafter as creator and the product as object 0 (the one `module_core`
    // reads). The exe's sender (0x726495) is not traced to this function (todo-inventory.md 3.1): the fields are a guess.
    if let Some(module) = world.module() {
        let mut event = Event::new(EventType::CRAFT_ITEM, owner, module);
        event.set_object(0, product);
        world.signal_event(event, None);
    }
    Ok(product)
}

/// A blueprint resref from a table cell: the table writes some with their `.uti` extension.
fn resref(cell: &str) -> String {
    cell.strip_suffix(".uti").unwrap_or(cell).to_string()
}

#[cfg(test)]
mod tests {
    use crate::rules::tables::Tables;

    /// The install's recipes: "Lesser Health Poultice" is elfroot and a flask, and makes `gen_im_qck_health_101`
    /// (the table's own rows, read in items-and-interaction.md 1.2).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_has_the_crafting_recipes() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let tables = Tables::load(&rm);
        let recipes = &tables.recipes;
        assert!(recipes.len() >= 70, "{} recipes", recipes.len());
        let poultice = recipes
            .iter()
            .find(|r| r.item_created == "gen_im_qck_health_101")
            .expect("the health poultice recipe");
        assert!(poultice
            .ingredients
            .contains(&("gen_im_cft_reg_elfroot".to_string(), 1)));
        assert!(poultice
            .ingredients
            .contains(&("gen_im_cft_reg_flask".to_string(), 1)));
    }

    /// Every recipe of the install that makes an item has a skill the movie maps to a tab, so the screen lists it.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn every_install_recipe_has_a_tab() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let tables = Tables::load(&rm);
        let unlisted: Vec<(i32, i32)> = tables
            .recipes
            .iter()
            .filter(|r| super::group_of(r.skill).is_none())
            .map(|r| (r.id, r.skill))
            .collect();
        assert!(
            unlisted.is_empty(),
            "recipes with no tab (id, skill): {unlisted:?}"
        );
    }
}

#[cfg(test)]
mod craft_tests {
    use super::*;
    use crate::world::{object_type, test_world, Object};

    fn recipe(id: i32, skill: i32, ingredients: &[(&str, i32)], made: &str) -> Recipe {
        Recipe {
            id,
            label: format!("recipe {id}"),
            recipe_type: 4,
            skill,
            ingredients: ingredients
                .iter()
                .map(|(r, n)| (r.to_string(), *n))
                .collect(),
            item_created: made.to_string(),
        }
    }

    #[test]
    fn each_skill_range_is_one_tab_and_the_rest_are_none() {
        assert_eq!(group_of(100041), Some(Group::Traps));
        assert_eq!(group_of(100044), Some(Group::Traps));
        assert_eq!(group_of(100061), Some(Group::Herbalism));
        assert_eq!(group_of(100064), Some(Group::Herbalism));
        assert_eq!(group_of(100071), Some(Group::Poisons));
        assert_eq!(group_of(410003), Some(Group::Runes));
        for skill in [0, 100040, 100045, 100060, 100065, 100100, 410004] {
            assert_eq!(group_of(skill), None, "skill {skill}");
        }
    }

    #[test]
    fn the_tab_lists_its_recipes_in_table_order() {
        let table = [
            recipe(1, 100061, &[], "a"),
            recipe(2, 100071, &[], "b"),
            recipe(3, 100062, &[], "c"),
            recipe(4, 0, &[], "d"),
        ];
        let herbs: Vec<i32> = of_group(&table, Group::Herbalism)
            .iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(herbs, [1, 3]);
        assert_eq!(find(&table, 2).map(|r| r.item_created.as_str()), Some("b"));
        assert!(find(&table, 9).is_none());
    }

    /// Two elfroot stacks are not needed: one stack of 3 gives 2 and keeps 1, the mushroom stack is used up,
    /// and the product is in the backpack.
    #[test]
    fn a_recipe_is_found_by_its_id_or_its_product() {
        let recipe = |id, product: &str| super::Recipe {
            id,
            item_created: product.to_string(),
            ..Default::default()
        };
        let recipes = vec![
            recipe(3, "gen_im_qck_health_101"),
            recipe(9, "gen_im_qck_health_201"),
        ];
        assert_eq!(super::find_spec(&recipes, "9").map(|r| r.id), Some(9));
        assert_eq!(
            super::find_spec(&recipes, "GEN_IM_QCK_HEALTH_101").map(|r| r.id),
            Some(3)
        );
        assert!(super::find_spec(&recipes, "17").is_none());
    }

    #[test]
    fn craft_takes_the_ingredients_and_adds_the_product() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let elf = world
            .create_item(hero, "gen_im_cft_reg_elfroot", "", 3)
            .unwrap();
        let mushroom = world
            .create_item(hero, "gen_im_cft_reg_mushroom", "", 1)
            .unwrap();
        let made = recipe(
            1,
            100061,
            &[
                ("gen_im_cft_reg_elfroot", 2),
                ("gen_im_cft_reg_mushroom", 1),
            ],
            "gen_im_qck_dogfood_101",
        );
        let product = craft(&mut world, hero, &made).expect("the party has the ingredients");
        assert_eq!(
            world.creation.items[&elf].stack, 1,
            "two of three elfroot used"
        );
        assert!(world.contains(elf));
        assert!(!world.contains(mushroom), "the mushroom stack is used up");
        assert!(world.in_backpack(product));
        assert_eq!(world.rules.items[&product].resref, "gen_im_qck_dogfood_101");
    }

    /// A short party is refused and nothing is taken: the count is by units, and the recipe's two elfroot slots
    /// name the same item, so they need 4 together.
    #[test]
    fn a_craft_sends_craft_item_to_the_module() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let module = world.ensure_module();
        world
            .create_item(hero, "gen_im_cft_reg_mushroom", "", 1)
            .unwrap();
        let made = recipe(
            1,
            100061,
            &[("gen_im_cft_reg_mushroom", 1)],
            "gen_im_qck_dogfood_101",
        );
        craft(&mut world, hero, &made).expect("the party has the ingredient");
        world.tick(0.0);
        assert!(
            world.dispatched.contains(&(module, EventType::CRAFT_ITEM)),
            "{:?}",
            world.dispatched
        );
    }

    #[test]
    fn craft_refuses_a_short_party_and_takes_nothing() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let elf = world
            .create_item(hero, "gen_im_cft_reg_elfroot", "", 3)
            .unwrap();
        let split = recipe(
            2,
            100061,
            &[("gen_im_cft_reg_elfroot", 2), ("gen_im_cft_reg_elfroot", 2)],
            "gen_im_qck_dogfood_101",
        );
        assert_eq!(
            craft(&mut world, hero, &split),
            Err(CraftError::Missing {
                resref: "gen_im_cft_reg_elfroot".into(),
                need: 4,
                have: 3,
            })
        );
        assert_eq!(
            world.creation.items[&elf].stack, 3,
            "a refused craft takes nothing"
        );
    }
}
