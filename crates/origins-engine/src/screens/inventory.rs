//! The inventory screen over the world (`inventory.gfx`): opened by the `I` key and by the scripts'
//! OpenInventory, fed from the world each frame, and its requests carried out in the world.
//!
//! The data and the requests are `dragonage::screens_backend::inventory`; this is the screen's life in the
//! play view. The movie reads some values as it starts (the container panel shows when `GUIInventory.ShowContainer`
//! is not 0, so a null value shows it), so the values are set as the defaults of the screen before it opens, and
//! then on the screen each frame (the ones that go away are unset). The messages the movie sent go back to the
//! world the frame after they were made.

use std::collections::BTreeSet;

use anyhow::Result;
use dragonage::guibackend::Message;
use dragonage::screens_backend::inventory::{self as backend, Category, View, MOVIE};
use dragonage::world::World;
use nwscript::ObjectId;

use super::game::GameScreens;

/// The inventory screen as the play view keeps it: what it shows, and the values it has set.
#[derive(Default)]
pub struct Inventory {
    view: Option<View>,
    /// The values set on the screen while it is open.
    keys: BTreeSet<String>,
    /// The values set as the defaults of the screen (kept after it closes, so a later opening removes stale ones).
    defaults: BTreeSet<String>,
    /// The category tab the backpack list shows (`GUIInventory.SetItemListFilter`).
    category: Category,
}

impl Inventory {
    /// Open the screen for `view` over the others, with its values. A container is stocked on its first
    /// opening (its UTP `ItemList`).
    pub fn open(&mut self, game: &mut GameScreens, world: &mut World, view: View) -> Result<()> {
        if let Some(container) = view.container {
            world.open_container(container);
        }
        // The tabs open on All
        self.category = Category::All;
        let values = backend::values_in(world, view, self.category);
        let keys: BTreeSet<String> = values.iter().map(|(key, _)| key.clone()).collect();
        for stale in self.defaults.difference(&keys) {
            game.remove_default(stale);
        }
        for (key, value) in &values {
            game.set_default(key, value.clone());
        }
        self.defaults = keys.clone();
        game.open(MOVIE)?;
        self.view = Some(view);
        self.keys = keys;
        self.feed(game, world);
        Ok(())
    }

    /// Set the screen's values from the world, unset the ones it no longer has, and forget the view once the
    /// screen has gone. Called before the screens run for a frame.
    pub fn feed(&mut self, game: &mut GameScreens, world: &mut World) {
        let Some(view) = self.view else {
            return;
        };
        if !game.has_screen(MOVIE) {
            self.view = None;
            self.keys.clear();
            return;
        }
        let values = backend::values_in(world, view, self.category);
        let keys: BTreeSet<String> = values.iter().map(|(key, _)| key.clone()).collect();
        for stale in self.keys.difference(&keys) {
            game.remove_value(stale);
        }
        for (key, value) in values {
            game.set_value(&key, value);
        }
        self.keys = keys;
        show_paperdoll(game, world, view.owner, MOVIE, PAPERDOLL);
    }

    /// Whether the screen is open. While it is, the character arrows of its paper doll are its own.
    pub fn is_open(&self) -> bool {
        self.view.is_some()
    }

    /// Carry out the messages the screens sent that the inventory handles. Returns a line for each, for the log.
    pub fn handle(&mut self, world: &mut World, messages: &[Message]) -> Vec<String> {
        let Some(mut view) = self.view else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        for message in messages {
            // The paper doll's arrows (`charSelect` in the movie) step through the party; the paper doll and the
            // equipment show the member they land on, and a gift goes to that member (`GUI.SelectedChar.ID`).
            if message.name == "GUI.SelectNextCharacterMessage"
                || message.name == "GUI.SelectPreviousCharacterMessage"
            {
                let forward = message.name == "GUI.SelectNextCharacterMessage";
                let party = world.party();
                if let Some(owner) = step_owner(&party, view.owner, forward) {
                    view.owner = owner;
                    self.view = Some(view);
                    lines.push(format!("the paper doll shows {}", owner.0));
                }
                continue;
            }
            if message.name == "GUIInventory.SetBackpackSort" {
                if let Some(sort) = message.args.first().and_then(|a| a.trim().parse().ok()) {
                    world.set_backpack_sort(sort);
                    lines.push(format!("the backpack sorts by {sort}"));
                }
                continue;
            }
            if message.name == "GUIInventory.SetItemListFilter" {
                let tab = message
                    .args
                    .first()
                    .and_then(|a| a.trim().parse::<i64>().ok());
                if let Some(category) = tab.and_then(Category::from_number) {
                    self.category = category;
                    lines.push(format!("the backpack lists {category:?}"));
                }
                continue;
            }
            if let Some(command) = backend::command(world, &message.name, &message.args) {
                lines.push(backend::apply(world, view, command));
            }
        }
        lines
    }
}

/// The character id of the paper doll clip of `inventory.gfx` (sprite 733, the one the movie places unnamed): the
/// window the figure is drawn in. The window is the clip's own bounds (a green placeholder the movie fills).
pub const PAPERDOLL: u16 = 733;

/// Draw `owner` in the paper doll window `character` of screen `movie` (see [`PAPERDOLL`]): its whole body, rendered
/// offscreen with the gear it wears, shown in the clip in place of the movie's placeholder fill. Each frame: the
/// picture follows the gear, and is shown once rendered.
pub(crate) fn show_paperdoll(
    game: &mut GameScreens,
    world: &World,
    owner: ObjectId,
    movie: &str,
    character: u16,
) {
    let Some(size) = game.clip_size(movie, character) else {
        return;
    };
    let Some(object) = world.object(owner) else {
        return;
    };
    let name = format!(
        "{}paperdoll_{}",
        crate::portrait::IMAGE_PREFIX,
        object.tag.to_ascii_lowercase()
    );
    let creature = (Some(owner) == world.hero())
        .then(crate::portrait::hero_creature)
        .flatten();
    crate::portrait::request_body(
        &name,
        creature,
        &object.resref,
        world.equipment_of(owner),
        size,
    );
    if crate::portrait::has_picture(&name) {
        game.show_image_in_clip(movie, character, &name, size);
    }
}

/// The view a request names: the owner (the party leader when the request names none, or none is set) and the
/// container it loots (none when invalid). None when the world has no creature to show.
pub fn view_for(world: &World, owner: ObjectId, container: ObjectId) -> Option<View> {
    let owner = if owner == ObjectId::INVALID {
        world.party_leader().or_else(|| world.hero())?
    } else {
        owner
    };
    let container =
        (container != ObjectId::INVALID && world.contains(container)).then_some(container);
    Some(View { owner, container })
}

/// The party member the paper doll's arrow lands on from `owner`: the next member of `party` (forward) or the
/// previous one, wrapping. `None` when the party is empty. An owner that is not in the party (the container's
/// looter, say) starts from the first member.
pub fn step_owner(party: &[ObjectId], owner: ObjectId, forward: bool) -> Option<ObjectId> {
    if party.is_empty() {
        return None;
    }
    let len = party.len();
    let next = match party.iter().position(|&member| member == owner) {
        Some(at) if forward => (at + 1) % len,
        Some(at) => (at + len - 1) % len,
        None => 0,
    };
    Some(party[next])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The arrows step through the party and wrap at both ends; an owner outside the party starts at the first
    /// member; an empty party has nobody to show.
    #[test]
    fn the_paper_doll_arrows_step_through_the_party() {
        let party = [ObjectId(1), ObjectId(2), ObjectId(3)];
        assert_eq!(step_owner(&party, ObjectId(1), true), Some(ObjectId(2)));
        assert_eq!(step_owner(&party, ObjectId(3), true), Some(ObjectId(1)));
        assert_eq!(step_owner(&party, ObjectId(1), false), Some(ObjectId(3)));
        assert_eq!(step_owner(&party, ObjectId(9), true), Some(ObjectId(1)));
        assert_eq!(step_owner(&[], ObjectId(1), true), None);
    }
}
