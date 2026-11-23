//! The heroic accomplishments the character record's back page lists (`characterrecord.gfx` `UpdateHeroicStats`).
//!
//! Verified from the install: the page walks `heroicstats.gda` (per character, rows 1 to 8 are listed: kills, damage dealt,
//! friendly fire, best hit, damage share, hit rate, most powerful foe slain, injuries) and `heroicpartystats.gda` (party
//! rows 1 to 3 and 4 to 13 kills by kind, 15 to 20, 22, 23 time played, 31 items crafted), reads each row's total as
//! `GUI.SelectedChar.HeroicStats.<row>.Total` / `HeroicPartyStats.<row>.Total` and sorts the lines by `SortOrder`. A real
//! save holds the two lists on the hero's stats record (labels 16351 and 16352: entries of `(16353 index, 16300 value)`,
//! the sample hero: 349 kills, 55747 damage).
//!
//! The port counts what its combat already decides: damage dealt by a party member to a creature outside the party, the
//! best hit, the kills a party member's blow ends, the party's kills by kind (GUESSED: the `race_base` row picks the kind,
//! see [`kill_row`]) and the time played. Not counted yet: friendly fire, the hit rate, injuries, stealing, areas explored,
//! items crafted (rows shown as 0), and the exe's own counting rules were not read.

use std::collections::HashMap;

use nwscript::ObjectId;

use crate::world::World;

/// Rows of a creature's list (`heroicstats.gda` ids 1001 to 1011) and of the party's (`heroicpartystats.gda` 2001 to 2031).
pub const HERO_ROWS: usize = 12;
pub const PARTY_ROWS: usize = 32;

/// `heroicstats.gda` rows.
pub const KILLS: usize = 1;
pub const DAMAGE: usize = 2;
pub const FRIENDLY_FIRE: usize = 3;
pub const BEST_HIT: usize = 4;
/// The strref of the name of the most powerful foe slain, and its rating (row 9 `most_powerful_rating`).
pub const POWERFUL_FOE: usize = 7;
pub const POWERFUL_RATING: usize = 9;

/// `heroicpartystats.gda` rows.
pub const PARTY_KILLS: usize = 1;
pub const PARTY_DAMAGE: usize = 2;
pub const PARTY_POWERFUL_FOE: usize = 3;
pub const PARTY_POWERFUL_RATING: usize = 29;
pub const PARTY_TIME: usize = 23;

/// The counters: one list per creature, and the party's.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Heroic {
    pub per: HashMap<ObjectId, [f32; HERO_ROWS]>,
    pub party: [f32; PARTY_ROWS],
    /// The world clock (seconds) at which `party[PARTY_TIME]` was last true: a load sets both.
    pub time_mark: f32,
}

/// The `heroicpartystats.gda` row a kill of a creature of `race` (`race_base.gda` id) and `rank` counts under, besides the total
/// (GUESSED mapping: 4 demons, 5 fantastical, 6 constructs, 7 humanoids, 8 darkspawn, 9 bosses, 10 dragonkin, 12 vermin,
/// 13 animals; a boss is a creature of rank 4 or 5, see `stats_floaty`).
fn kill_rows(race: i32, rank: i32) -> Vec<usize> {
    let mut rows = Vec::new();
    if rank >= 4 {
        rows.push(9);
    }
    rows.extend(match race {
        1..=4 => Some(7),
        5 => Some(13),
        6 => Some(5),
        7 => Some(8),
        8 => Some(10),
        9 => Some(6),
        11 => Some(4),
        _ => None,
    });
    rows
}

impl World {
    /// Whether `who` is one the party's counters credit: a party member or a summon of one.
    fn counts_for_party(&self, who: ObjectId) -> bool {
        self.party_members().contains(&who)
    }

    /// Count `amount` of damage `creator` dealt to `target` (called when health fell).
    pub(crate) fn heroic_damage(&mut self, creator: ObjectId, target: ObjectId, amount: f32) {
        if amount <= 0.0 || !self.counts_for_party(creator) {
            return;
        }
        let friendly = self.party_members().contains(&target);
        let mine = self.game.heroic.per.entry(creator).or_default();
        if friendly {
            mine[FRIENDLY_FIRE] += amount;
            return;
        }
        mine[DAMAGE] += amount;
        mine[BEST_HIT] = mine[BEST_HIT].max(amount);
        self.game.heroic.party[PARTY_DAMAGE] += amount;
    }

    /// Count the kill of `target` by `creator`: the kill itself, the party's by kind, and the most powerful foe (its rating
    /// is `rank * 1000 + level`, GUESSED: the exe's rating was not read).
    pub(crate) fn heroic_kill(&mut self, creator: ObjectId, target: ObjectId) {
        if !self.counts_for_party(creator) || self.party_members().contains(&target) {
            return;
        }
        let rank = self.creature_rank(target);
        let race = self.rules.creatures.get(&target).map_or(0, |c| c.race);
        let level = self.creature_property(target, crate::rules::tables::LEVEL, 0);
        let rating = rank as f32 * 1000.0 + level;
        let name = self
            .object(target)
            .map_or(0.0, |o| o.loc_name.str_ref as f32);
        let heroic = &mut self.game.heroic;
        let mine = heroic.per.entry(creator).or_default();
        mine[KILLS] += 1.0;
        if rating >= mine[POWERFUL_RATING] {
            mine[POWERFUL_RATING] = rating;
            mine[POWERFUL_FOE] = name;
        }
        heroic.party[PARTY_KILLS] += 1.0;
        for row in kill_rows(race, rank) {
            heroic.party[row] += 1.0;
        }
        if rating >= heroic.party[PARTY_POWERFUL_RATING] {
            heroic.party[PARTY_POWERFUL_RATING] = rating;
            heroic.party[PARTY_POWERFUL_FOE] = name;
        }
    }

    /// Put a loaded creature's lists back (the save's 16351 and 16352 entries as (row, total)): the creature's own, and the
    /// party's, which every record that has one repeats (the clock's base is the save's time played).
    pub(crate) fn restore_heroic(
        &mut self,
        who: ObjectId,
        own: &[(usize, f32)],
        party: &[(usize, f32)],
    ) {
        let now = self.now().as_secs_f32();
        let heroic = &mut self.game.heroic;
        if !own.is_empty() {
            let mine = heroic.per.entry(who).or_default();
            for &(row, value) in own {
                if let Some(slot) = mine.get_mut(row) {
                    *slot = value;
                }
            }
        }
        for &(row, value) in party {
            if let Some(slot) = heroic.party.get_mut(row) {
                *slot = value;
            }
        }
        if !party.is_empty() {
            heroic.time_mark = now;
        }
    }

    /// The total of row `row` of `who`'s heroic list (`HeroicStats.<row>.Total`). Row 5 is the share of the party's damage,
    /// in percent.
    pub fn heroic_stat(&self, who: ObjectId, row: usize) -> f32 {
        let heroic = &self.game.heroic;
        let mine = heroic.per.get(&who).copied().unwrap_or_default();
        match row {
            5 if heroic.party[PARTY_DAMAGE] > 0.0 => {
                mine[DAMAGE] / heroic.party[PARTY_DAMAGE] * 100.0
            }
            5 => 0.0,
            _ => mine.get(row).copied().unwrap_or(0.0),
        }
    }

    /// The total of row `row` of the party's list (`HeroicPartyStats.<row>.Total`); the time played counts the clock.
    pub fn heroic_party_stat(&self, row: usize) -> f32 {
        let heroic = &self.game.heroic;
        let value = heroic.party.get(row).copied().unwrap_or(0.0);
        if row == PARTY_TIME {
            value + (self.now().as_secs_f32() - heroic.time_mark).max(0.0)
        } else {
            value
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::world::{object_type, test_world, Object};

    /// A party member's blows count as damage and a kill; a hit on a party member is friendly fire; the share is of the party's.
    #[test]
    fn the_party_counts_its_damage_and_kills() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.join_party(hero);
        let foe = world.insert(Object::new(object_type::CREATURE, "hurlock"));
        world.heroic_damage(hero, foe, 30.0);
        world.heroic_damage(hero, foe, 50.0);
        world.heroic_kill(hero, foe);
        assert_eq!(world.heroic_stat(hero, super::DAMAGE), 80.0);
        assert_eq!(world.heroic_stat(hero, super::BEST_HIT), 50.0);
        assert_eq!(world.heroic_stat(hero, super::KILLS), 1.0);
        assert_eq!(world.heroic_stat(hero, 5), 100.0);
        assert_eq!(world.heroic_party_stat(super::PARTY_KILLS), 1.0);
        world.heroic_damage(hero, hero, 10.0);
        assert_eq!(world.heroic_stat(hero, super::FRIENDLY_FIRE), 10.0);
        // A creature that is no party member counts for nobody
        world.heroic_damage(foe, hero, 99.0);
        assert_eq!(world.heroic_stat(foe, super::DAMAGE), 0.0);
        // A loaded save's lists replace the counters
        world.restore_heroic(hero, &[(1, 349.0)], &[(1, 820.0), (23, 100.0)]);
        assert_eq!(world.heroic_stat(hero, super::KILLS), 349.0);
        assert_eq!(world.heroic_party_stat(super::PARTY_KILLS), 820.0);
        assert!(world.heroic_party_stat(super::PARTY_TIME) >= 100.0);
    }
}
