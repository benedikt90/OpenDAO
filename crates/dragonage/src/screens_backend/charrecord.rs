//! The character record (`characterrecord.gfx`, the C key) and what it shows of a creature: the
//! attributes and derived values, the race and class, the companions' approval, and whether the
//! creature can level up. The values are the tokens the movie reads (`GUI.SelectedChar.*`,
//! `Party.Approval.*`, `Party.Members`), named as the movie names them (verified in its constant
//! pool and bytecode: `CheckLevelUpButtonEnable`, `UpdateBaseStat`, `GetApprovalInfo`).
//!
//! The level-up screen reads the same creature tokens under `CharGenCreature` (see
//! `screens_backend::levelup`), so the creature part is shared here.

use flash::avm::HostValue;
use nwscript::ObjectId;

use crate::rules::effects::ActiveEffect;
use crate::rules::stats::{PROPERTY_CURRENT, PROPERTY_TOTAL};
use crate::rules::tables::{PropertyKind, CURRENT_CLASS};
use crate::world::World;

/// The token prefix the character record reads its subject from.
pub const SUBJECT: &str = "GUI.SelectedChar";

/// The attribute of `CharGenCreature` and `GUI.SelectedChar` that is the creature's class (property 27).
pub const CLASS_PROPERTY: i32 = CURRENT_CLASS;

/// The party pool (`Party.PoolMembers.<i>`): the members that are not in the party (`World::pool_members`), one
/// index entry each. The movies count them with GetNumMembers (the inventory's and the level-up's
/// `NumPartyPoolMembers`); none of them reads a field of an entry, so the entries are the count and nothing more.
pub const POOL: &str = "Party.PoolMembers";

/// The most effect entries a feed clears past the count it sets (an entry that is no longer there must not stay).
pub const MAX_EFFECT_ENTRIES: usize = 64;

fn number(value: f64) -> HostValue {
    HostValue::Number(value)
}

fn text(value: &str) -> HostValue {
    HostValue::String(value.into())
}

/// The party pool's values (see [`POOL`]): the entry's index number, and its `.ID` and `.Name` too, which the item upgrade
/// screen reads while `Party.InCamp` is set (`itemupgrade.gfx`, `Party.PoolMembers` stands for `Party.Members` in a camp).
pub fn pool_values(world: &mut World) -> Vec<(String, HostValue)> {
    let mut out = Vec::new();
    for (index, member) in world.pool_members().into_iter().enumerate() {
        let name = world.object_name_text(member);
        out.push((format!("{POOL}.{index}"), number(f64::from(member.0))));
        out.push((format!("{POOL}.{index}.ID"), number(f64::from(member.0))));
        out.push((format!("{POOL}.{index}.Name"), text(&name)));
    }
    out
}

/// The keys of the pool entries from `count` on, up to [`MAX_EFFECT_ENTRIES`] (for a feed to unset).
pub fn stale_pool_keys(count: usize) -> Vec<String> {
    (count..MAX_EFFECT_ENTRIES)
        .flat_map(|index| {
            let entry = format!("{POOL}.{index}");
            [format!("{entry}.ID"), format!("{entry}.Name"), entry]
        })
        .collect()
}

/// The keys of the effect entries of `prefix` from `count` on, every field of each (for a feed to unset).
pub fn stale_effect_keys(prefix: &str, count: usize) -> Vec<String> {
    let list = format!("{prefix}.EffectList");
    (count..MAX_EFFECT_ENTRIES)
        .flat_map(|index| {
            let token = format!("{list}.{index}");
            [
                format!("{token}.AbilityID"),
                format!("{token}.RemainingPercent"),
                format!("{token}.RemainingTime"),
                format!("{token}.IsConsideredHostile"),
                token,
            ]
        })
        .collect()
}

/// The number of effect entries creature `id` has (the effects with an ability, see [`effect_values`]).
pub fn effect_count(world: &World, id: ObjectId) -> usize {
    world.rules.creatures.get(&id).map_or(0, |c| {
        c.effects
            .active()
            .iter()
            .filter(|e| e.spec.ability_id > 0)
            .count()
    })
}

/// The effects on creature `id`, as the movies' effect bar reads them (`<prefix>.EffectList`): one index entry per
/// effect with an ability (an effect with none has no icon, so it is left out), and its `.AbilityID`,
/// `.RemainingPercent` (the share of a temporary effect's time left, 0 to 100; 100 for a permanent one),
/// `.RemainingTime` (seconds left; 0 for a permanent one) and `.IsConsideredHostile` (1 when its creator is hostile
/// to the creature). The list token is the abilities, comma separated, so the movie's observer sees a change.
/// Guessed: the hostile test (the exe's writer of the flag is not decoded; the creator's hostility stands in for it)
/// and the percent's unit (the movie's cooldown token takes a percent).
pub fn effect_values(world: &mut World, id: ObjectId, prefix: &str) -> Vec<(String, HostValue)> {
    let active: Vec<ActiveEffect> = world
        .rules
        .creatures
        .get(&id)
        .map(|c| c.effects.active().to_vec())
        .unwrap_or_default();
    let list = format!("{prefix}.EffectList");
    let mut out = Vec::new();
    let mut abilities = Vec::new();
    for effect in active.iter().filter(|e| e.spec.ability_id > 0) {
        let index = abilities.len();
        let (percent, time) = if effect.remaining.is_finite() {
            let share = if effect.spec.seconds > 0.0 {
                effect.remaining / f64::from(effect.spec.seconds)
            } else {
                1.0
            };
            ((share * 100.0).clamp(0.0, 100.0), effect.remaining.max(0.0))
        } else {
            (100.0, 0.0)
        };
        let creator = effect.spec.creator;
        let hostile =
            creator != id && world.object(creator).is_some() && world.is_hostile_to(creator, id);
        let token = format!("{list}.{index}");
        let ability = f64::from(effect.spec.ability_id);
        out.push((token.clone(), number(ability)));
        out.push((format!("{token}.AbilityID"), number(ability)));
        out.push((format!("{token}.RemainingPercent"), number(percent)));
        out.push((format!("{token}.RemainingTime"), number(time)));
        out.push((
            format!("{token}.IsConsideredHostile"),
            number(f64::from(i32::from(hostile))),
        ));
        abilities.push(effect.spec.ability_id.to_string());
    }
    out.push((list, text(&abilities.join(","))));
    out
}

/// The tokens of creature `id` under `prefix` (`GUI.SelectedChar` or `CharGenCreature`): its ID, name,
/// race and class, its properties (`Attributes.<property>.Base|Modifier|Total|Current`), the
/// auto-level flag and whether it can level up. Empty for a creature the world does not have. The subject
/// (`GUI.SelectedChar`) also has its effect list ([`effect_values`]).
pub fn creature_values(world: &mut World, id: ObjectId, prefix: &str) -> Vec<(String, HostValue)> {
    if world.object(id).is_none() {
        return Vec::new();
    }
    let name = world.object_name_text(id);
    let mut out = Vec::new();
    out.push((format!("{prefix}.ID"), number(f64::from(id.0))));
    out.push((format!("{prefix}.Name"), text(&name)));
    if prefix == SUBJECT {
        // The movie reads the subject's id from the plain name as well (its `oidSelectedChar`)
        out.push((prefix.to_string(), number(f64::from(id.0))));
    }

    // The equipped items, by slot: the item object and its base item (`Equipment.<slot>.ID|BaseItemID`)
    if let Some(creature) = world.rules.creatures.get(&id) {
        for (&slot, &item) in &creature.inventory.equipped {
            let base = world.rules.items.get(&item).map_or(0, |i| i.base_item);
            out.push((
                format!("{prefix}.Equipment.{slot}.ID"),
                number(f64::from(item.0)),
            ));
            out.push((
                format!("{prefix}.Equipment.{slot}.BaseItemID"),
                number(f64::from(base)),
            ));
        }
    }

    let race = world.rules.creatures.get(&id).map_or(0, |c| c.race);
    out.push((format!("{prefix}.Stats.Race"), number(f64::from(race))));
    let class = world
        .rules
        .creatures
        .get(&id)
        .and_then(|c| c.bases.get(&CLASS_PROPERTY))
        .and_then(|&class| world.rules.tables().class(class as i32))
        .cloned();
    if let Some(class) = &class {
        out.push((format!("{prefix}.Stats.ClassName"), text(&class.label)));
    }
    out.push((
        format!("{prefix}.Stats.ClassHasMana"),
        HostValue::Boolean(class.as_ref().is_some_and(|c| c.uses_mana)),
    ));
    let auto = world.game().int(id, "AutoLevelUp");
    out.push((
        format!("{prefix}.Stats.AutoLevelUp"),
        number(f64::from(auto)),
    ));

    // Every property the table defines, as the movie asks for them by number
    let mut properties: Vec<(i32, PropertyKind)> = world
        .rules
        .tables()
        .properties
        .values()
        .filter(|p| p.kind != PropertyKind::Other)
        .map(|p| (p.id, p.kind))
        .collect();
    properties.sort_by_key(|&(id, _)| id);
    for (property, _) in properties {
        let base = world.rules.base(id, property);
        // `+ 0.0` turns a negative zero into zero, which the movie shows as "-0"
        let modifier = world.rules.modifier(id, property) + 0.0;
        let total = world.creature_property(id, property, PROPERTY_TOTAL);
        let current = world.creature_property(id, property, PROPERTY_CURRENT);
        let token = format!("{prefix}.Attributes.{property}");
        out.push((format!("{token}.Base"), number(f64::from(base))));
        out.push((format!("{token}.Modifier"), number(f64::from(modifier))));
        out.push((format!("{token}.Total"), number(f64::from(total))));
        out.push((format!("{token}.Current"), number(f64::from(current))));
    }
    if prefix == SUBJECT {
        out.extend(effect_values(world, id, prefix));
    }
    out
}

/// The values of the character record for `subject`: the creature's tokens (`GUI.SelectedChar`),
/// the party (for the approval list: each companion's id, approval and band name), and the level-up
/// availability of each member (`GUI.CanLevelUp.<id>`, read by `CanLevelUpFromCharacterSheet`).
/// `talk` gives the TLK text of a string reference, for the approval band's name.
pub fn values(
    world: &mut World,
    subject: ObjectId,
    talk: &dyn Fn(u32) -> Option<String>,
) -> Vec<(String, HostValue)> {
    let mut out = creature_values(world, subject, SUBJECT);
    out.push((
        "GUI.SelectedChar.InCombat".into(),
        // The movie compares it as a number (`ToNumber(GetValue(...)) == 0`)
        number(f64::from(i32::from(world.is_in_combat(subject)))),
    ));
    out.push((
        "GUI.SelectedChar.CanChangeEquipment".into(),
        HostValue::Boolean(true),
    ));
    out.extend(party_values(world, talk));
    out.extend(pool_values(world));
    out.extend(heroic_values(world, subject));
    out
}

/// The back page's totals (`UpdateHeroicStats`, see [`crate::heroic`]): `GUI.SelectedChar.HeroicStats.<row>.Total` and
/// `HeroicPartyStats.<row>.Total` by row of `heroicstats.gda` / `heroicpartystats.gda`, and the game completion the page
/// shows (`GUICharacterRecord.GameCompletionPercentage`, the value `SetGameCompletionPercentage` stored).
fn heroic_values(world: &mut World, subject: ObjectId) -> Vec<(String, HostValue)> {
    let mut out = Vec::new();
    for row in 1..crate::heroic::HERO_ROWS {
        out.push((
            format!("{SUBJECT}.HeroicStats.{row}.Total"),
            number(f64::from(world.heroic_stat(subject, row))),
        ));
    }
    for row in 1..crate::heroic::PARTY_ROWS {
        out.push((
            format!("{SUBJECT}.HeroicPartyStats.{row}.Total"),
            number(f64::from(world.heroic_party_stat(row))),
        ));
    }
    let percent = match world
        .game()
        .value(crate::game_state::GLOBAL, "CompletionPercent")
    {
        Some(nwscript::Variable::Float(f)) => *f,
        _ => 0.0,
    };
    out.push((
        "GUICharacterRecord.GameCompletionPercentage".into(),
        number(f64::from(percent)),
    ));
    out
}

/// The party part of the character record: the members, the hero, the companions' approval, and each
/// member's level-up availability. Companions only are in the approval list (the hero has none).
pub fn party_values(
    world: &mut World,
    talk: &dyn Fn(u32) -> Option<String>,
) -> Vec<(String, HostValue)> {
    let mut out = Vec::new();
    let members = world.party_members();
    let hero = world.hero();
    out.push((
        "Party.Hero.ID".into(),
        number(f64::from(hero.map_or(0, |h| h.0))),
    ));
    // Set in a camp: the movies then list the camp companions (`Party.PoolMembers`) as the party (GUESSED reading of the
    // movies' three uses; the exe's writer was not read)
    out.push(("Party.InCamp".into(), HostValue::Boolean(world.in_camp())));
    for (slot, &member) in members.iter().enumerate() {
        out.push((format!("Party.Members.{slot}"), number(f64::from(member.0))));
        out.push((
            format!("GUI.CanLevelUp.{}", member.0),
            HostValue::Boolean(world.game().int(member, "CanLevelUp") != 0),
        ));
    }
    out.extend(approval_values(world, talk));
    out
}

/// The companions' approval, as the movies read it: `Party.Approval` is the count, and `Party.Approval.<n>` the
/// companion's id, with `.ObjectID`, `.Approval` and `.Desc` (the band's name). The hero has none. The character
/// record and the HUD's portraits (`CreatureUtils.GetApprovalInfo`) read the same tokens.
pub fn approval_values(
    world: &mut World,
    talk: &dyn Fn(u32) -> Option<String>,
) -> Vec<(String, HostValue)> {
    let mut out = Vec::new();
    let hero = world.hero();
    let members = world.party_members();
    let mut companions = 0;
    for member in members {
        if Some(member) == hero {
            continue;
        }
        let approval = world.follower_approval(member);
        let band = world.rules.tables().approval_band(approval).cloned();
        let token = format!("Party.Approval.{companions}");
        out.push((token.clone(), number(f64::from(member.0))));
        out.push((format!("{token}.ObjectID"), number(f64::from(member.0))));
        out.push((format!("{token}.Approval"), number(f64::from(approval))));
        // The description the script stored (`SetFollowerApprovalDescription`) shows; a companion it never touched
        // shows the band of the approval.
        let desc = world
            .approval_description(member)
            .filter(|&strref| strref > 0)
            .and_then(talk)
            .or_else(|| band.map(|b| talk(b.text).unwrap_or(b.label)));
        if let Some(desc) = desc {
            out.push((format!("{token}.Desc"), text(&desc)));
        }
        companions += 1;
    }
    out
}

/// [`approval_values`] for the movies that read the approval (the inventory's gift wedge, the HUD's portraits):
/// the band descriptions come from the string table.
pub fn approval_values_for_movies(world: &mut World) -> Vec<(String, HostValue)> {
    let mut refs: Vec<u32> = world
        .rules
        .tables()
        .approval_bands
        .iter()
        .map(|band| band.text)
        .collect();
    // The descriptions the scripts stored can be romance bands (`romance_ranges`), which the table above lacks
    let members = world.party_members();
    refs.extend(members.into_iter().filter_map(|member| {
        world
            .approval_description(member)
            .filter(|&strref| strref > 0)
    }));
    let mut bands: std::collections::BTreeMap<u32, String> = std::collections::BTreeMap::new();
    for strref in refs {
        if let Some(text) = world.string_table_text(strref as i32) {
            bands.insert(strref, text);
        }
    }
    approval_values(world, &|id| bands.get(&id).cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pool member's entry carries its id and name (the item upgrade screen reads them in a camp); `Party.InCamp` is false
    /// outside a camp.
    #[test]
    fn a_pool_entry_has_its_id_and_name_and_the_party_is_not_in_camp_outside_one() {
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let raider = world.insert(Object::new(object_type::CREATURE, "gen_raider"));
        world.remember_in_pool(raider);
        let values = pool_values(&mut world);
        let get = |k: &str| values.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(
            get("Party.PoolMembers.0.ID"),
            Some(number(f64::from(raider.0)))
        );
        assert!(get("Party.PoolMembers.0.Name").is_some());
        assert_eq!(stale_pool_keys(1).len(), 3 * (MAX_EFFECT_ENTRIES - 1));
        let party = party_values(&mut world, &|_: u32| None::<String>);
        assert!(party.contains(&("Party.InCamp".to_string(), HostValue::Boolean(false))));
    }

    #[test]
    fn the_movie_counts_the_effects_and_the_pool_through_the_backend() {
        use crate::guibackend::{GuiBackend, NoGameCallbacks};
        use crate::rules::effects::{DurationType, EffectSpec};
        use crate::world::{object_type, test_world, Object};

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        // A companion the party has left: in the pool, not in the party
        let raider = world.insert(Object::new(object_type::CREATURE, "gen_raider"));
        world.remember_in_pool(raider);
        // An effect of ability 1234 that the hero put on himself, 8 seconds long, with 6 seconds left
        let mut spec = EffectSpec::new(1004, DurationType::Temporary, 8.0, hero);
        spec.ability_id = 1234;
        let tables = &world.rules.tables;
        world
            .rules
            .creatures
            .entry(hero)
            .or_default()
            .effects
            .apply(spec, tables);
        world
            .rules
            .creatures
            .get_mut(&hero)
            .unwrap()
            .effects
            .tick(2.0);

        let mut backend = GuiBackend::new(Box::new(NoGameCallbacks));
        for (key, value) in values(&mut world, hero, &|_: u32| None::<String>) {
            backend.set_value(&key, value);
        }
        assert_eq!(
            backend.command("GetNumMembers", "GUI.SelectedChar.EffectList"),
            HostValue::Number(1.0)
        );
        let field = |name: &str| backend.value(&format!("GUI.SelectedChar.EffectList.0.{name}"));
        assert_eq!(field("AbilityID"), HostValue::Number(1234.0));
        assert_eq!(field("RemainingPercent"), HostValue::Number(75.0));
        assert_eq!(field("RemainingTime"), HostValue::Number(6.0));
        assert_eq!(field("IsConsideredHostile"), HostValue::Number(0.0));
        assert_eq!(
            backend.command("GetNumMembers", POOL),
            HostValue::Number(1.0)
        );
        assert_eq!(
            backend.value("Party.PoolMembers.0"),
            HostValue::Number(f64::from(raider.0))
        );
    }

    #[test]
    fn the_subject_prefix_is_the_movies_one() {
        assert_eq!(SUBJECT, "GUI.SelectedChar");
        assert_eq!(CLASS_PROPERTY, 27);
    }
}
