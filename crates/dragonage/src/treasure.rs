//! Monsters' loot: the items a creature that dies is given by the shipped treasure script.
//!
//! `creature_core`'s DYING branch hands the event to `sys_treasure` (HandleEvent) when the killer, the event's object
//! 0, is valid and a follower (its helper 0x1E77 is `IsFollower`), and the dying creature's combatant type is not 1
//! (code 0x438 to 0x4E1 of the disassembly). The port's kill sends DYING with the killer as object 0
//! ([`World::kill_creature`]), so a creature the party kills gets its loot from its own script, before DEATH, and
//! `SpawnBodyBag` (DEATH) moves it into the bag. A creature killed otherwise (by an ally, by a script) gets none:
//! Ostagar's ten ridge soldiers, killed by `pre100pt_light_beacon`, lie without a bag in the original's Slot_3.
//! `sys_treasure`'s own branch generates once per object (`TS_TREASURE_GENERATED`).

use crate::world::World;
use nwscript::ObjectId;

impl World {
    /// The money a dead creature carries (what `sys_treasure` added with AddCreatureMoney) goes into its
    /// body bag as a stack of copper, so it is looted with the bag. Nothing when it has none. Verified in the exe
    /// (`0x6b9620`, the bag filler): it makes `gen_im_copper.uti` with the creature's money as the stack and takes that
    /// amount off the creature's money (`0x7ca020`). The party's take converts the pile back into gold
    /// ([`World::take_into_backpack`]).
    pub(crate) fn move_money_to_bag(&mut self, creature: ObjectId, bag: ObjectId) {
        let money = self.game.int_or(creature, "Money", 0);
        if money <= 0 {
            return;
        }
        self.game.set_int(creature, "Money", 0);
        self.create_item(bag, "gen_im_copper", "", money);
    }
}
