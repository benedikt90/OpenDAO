//! Combat: the attacks and the hits that the combat animation plays out.
//!
//! `attack_hostile` starts an attack on a hostile creature, `animate_combat` plays each swing, cast
//! and hit (`act`, `fitted`, `say`), and `impact_sound` and `combat_log` report what a hit did.

use std::sync::Arc;
use std::time::Duration;

use dragonage::actions::{new_command, Body, CommandType, Goal};
use dragonage::quickbar::{TARGET_FRIENDLY, TARGET_HOSTILE, TARGET_SELF, USE_PASSIVE, USE_TOGGLE};
use dragonage::world::World;
use nwscript::ObjectId;
use render::anim_dragonage::AnimData;

use crate::anim_events;
use crate::area_scene::InstanceKind;
use crate::combat_anim::{self, Found};
use dragonage::animation::AnimEvent;

use super::{Acting, Play, Replaced};

/// How far (metres from the lead) the scripted attack chain looks for its next creature after a kill.
const CHAIN_REACH: f32 = 10.0;

/// HARNESS ONLY: how long an Attack may go without a new impact before autofight counts it as stale.
const AUTOFIGHT_STALL: Duration = Duration::from_secs(8);

/// HARNESS ONLY: the health share (of the maximum) below which autofight drinks a health poultice. A player drinks at
/// about half health, before the next blows take him under the line where a drink comes too late (pass 393: 45% to
/// dead between two drinks; pass 398: the second drink refused on its cooldown at 16 HP). See [`heal_due`].
const POULTICE_BELOW: f32 = 0.55;
/// HARNESS ONLY: below this share the hero drinks the strongest poultice he carries (above it, the weakest ready one;
/// see [`poultice_pick`]).
const STRONG_POULTICE_BELOW: f32 = 0.30;
/// HARNESS ONLY: the health share below which a follower drinks from the shared pool (pass 702). The hero drinks at
/// [`POULTICE_BELOW`] because he is the one the player keeps alive; a follower is healed when he is about to fall. At 55%
/// for every member (pass 677) the party spent 9 poultices in the Lothering fight that took 2 before, and the Circle and
/// Redcliffe scenes down the chain met an empty pool (the census regression of eight fights). See [`member_heal_due`].
const MEMBER_POULTICE_BELOW: f32 = 0.30;
/// HARNESS ONLY: the poultices a follower leaves in the shared pool for the hero (pass 702). The chains carry about 11
/// poultices from the Ostagar prelude (`play_saves` Slot_2) to the end of the Circle's Fade and Redcliffe's night, and
/// the hero alone (the harness before pass 677) drank 2 in Lothering, 0 to 1 in each Circle fight and 1 to 2 in the Fade
/// fights that follow. A follower drinks only while the party carries more than this, so a fight with a full pool (the
/// Ostagar tower's 11, a shop's stock) is still healed for the party and a scarce pool is the hero's. See [`member_may_drink`].
const HERO_POULTICE_RESERVE: i32 = 8;
/// HARNESS ONLY: a pool of more than this many poultices is rich enough for a follower to drink at the hero's share
/// ([`POULTICE_BELOW`]) too (pass 713). The endgame chain carries 238 (bought for the climax): at 30% the Alienage battle's
/// followers fell one by one and the hero was left alone (`end_alienage` and `end_palace` lost since pass 697), where a
/// player with that stock keeps the whole party healthy. The early chains carry 11 to 30 and keep the 30% rule.
/// See [`member_heal_due`].
const RICH_POULTICE_POOL: i32 = 60;
/// HARNESS ONLY: the health share below which a flanked hero falls back (see [`retreat_due`]).
const RETREAT_BELOW: f32 = 0.40;
/// HARNESS ONLY: a party member below this share of his maximum is worth a healing ability on him (see [`quick_usable`]).
const HEAL_CAST_BELOW: f32 = 0.60;
/// HARNESS ONLY: the caster-first rule of [`target_rank`] (a caster or an archer before the nearest foe). Off since pass
/// 412's first after census: with it on, origin_city_elf_estate and lothering_to_redcliffe lost a seed each (see the
/// Pass 412 entries). The code stays so the rule can be measured again.
const CASTER_FIRST: bool = true;
/// HARNESS ONLY: the leash rule of [`target_rank`] (a foe past [`LEASH`] last). Off with [`CASTER_FIRST`] in pass 412.
const LEASH_ON: bool = true;
/// HARNESS ONLY: a foe farther than this from the party's centre is one the party has not caught up with: autofight
/// picks it only when no nearer foe is in reach (see [`target_rank`]).
const LEASH: f32 = 12.0;

/// HARNESS ONLY: the hero's health share from which he walks back to a fight the followers have (see [`close_in_target`]).
const REGROUP_HEALTH: f32 = 0.6;
/// HARNESS ONLY: the poultices in the party pool, in `play item`'s form (a resref prefix).
const POULTICE: &str = "gen_im_qck_health_*";
/// HARNESS ONLY: how long after a poultice try (a drink, or a refusal) before the next try. The game refuses a drink
/// while the potion is on its 5 s cooldown, and a refusal costs nothing, so the stand-in clicks again soon after the
/// cooldown ends, as a player does. A 3 s gap missed the cooldown's end by almost 2 s in a fight (pass 356).
const POULTICE_GAP: Duration = Duration::from_millis(500);
/// HARNESS ONLY: how long after a drink the heal is still coming (its impact delay, about 1.3 s): a flanked hero does not
/// fall back meanwhile.
const POULTICE_HEAL_WINDOW: Duration = Duration::from_secs(3);
/// HARNESS ONLY: how long after one try before the hero tries an ability again. The game refuses a cooldown, so the
/// gap only keeps the attempts from repeating every frame.
const ABILITY_GAP: Duration = Duration::from_secs(1);
/// HARNESS ONLY: a hostile this close to the hero is in melee with him (it hits him, he can hit it).
const MELEE_REACH: f32 = 3.5;
/// HARNESS ONLY: how many hostiles in melee make the hero flanked (he then switches to the weakest, and falls back
/// when he is low).
const FLANK_COUNT: usize = 2;
/// HARNESS ONLY: how far a fall back walks toward the party, and how long autofight holds its orders for the walk.
const RETREAT_DISTANCE: f32 = 6.0;
const RETREAT_TIME: Duration = Duration::from_secs(4);
/// HARNESS ONLY: a party centre closer than this is no fall back: the party is already around the hero.
const RETREAT_MIN_GAP: f32 = 3.0;

/// HARNESS ONLY: a hostile autofight may choose: its id, its place, its health as a share of the maximum, whether it
/// fires at range or casts (`ranged`), and whether it is in melee with the party's weakest member (`threat`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Foe {
    pub(super) id: ObjectId,
    pub(super) at: (f32, f32),
    pub(super) fraction: f32,
    pub(super) ranged: bool,
    pub(super) threat: bool,
}

/// HARNESS ONLY: the party as autofight reads it: the centre of its living selected members, the place of the weakest
/// one (the lowest health share) and that share. The default (no members) turns the leash and the threat rule off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Company {
    pub(super) centre: Option<(f32, f32)>,
    pub(super) weakest: Option<(f32, f32)>,
    pub(super) weakest_fraction: f32,
}

impl Default for Company {
    fn default() -> Self {
        Company {
            centre: None,
            weakest: None,
            weakest_fraction: 1.0,
        }
    }
}

/// HARNESS ONLY: the distance between two places, in metres.
fn dist(a: (f32, f32), b: (f32, f32)) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// The index a target key moves to among `len` candidates from `current`: the first for a next key and the last for a
/// previous one when nothing is selected. The move wraps. None with no candidates.
pub(super) fn cycle_index(len: usize, current: Option<usize>, step: isize) -> Option<usize> {
    let n = isize::try_from(len).ok().filter(|&n| n > 0)?;
    Some(match current {
        Some(i) => (i as isize + step).rem_euclid(n) as usize,
        None if step > 0 => 0,
        None => len - 1,
    })
}

/// Whether the world point `point` is on the screen of `view` (clip space, in front of the camera).
fn in_view(view: &glam::Mat4, point: [f32; 3]) -> bool {
    let clip = *view * glam::Vec4::new(point[0], point[1], point[2], 1.0);
    clip.w > 0.0 && clip.x.abs() <= clip.w && clip.y.abs() <= clip.w
}

/// HARNESS ONLY: whether the hero's health share calls for a drink (or a fall back when no drink is ready).
pub(super) fn heal_due(fraction: f32) -> bool {
    fraction < POULTICE_BELOW
}

/// HARNESS ONLY: whether a follower's health share calls for a drink from the shared pool, with `carried` poultices in
/// the pool (see [`MEMBER_POULTICE_BELOW`], [`RICH_POULTICE_POOL`]).
pub(super) fn member_heal_due(fraction: f32, carried: i32) -> bool {
    fraction
        < if carried > RICH_POULTICE_POOL {
            POULTICE_BELOW
        } else {
            MEMBER_POULTICE_BELOW
        }
}

/// HARNESS ONLY: whether a follower may take a poultice when the party carries `carried` of them in all (stack sizes added; see [`HERO_POULTICE_RESERVE`]).
pub(super) fn member_may_drink(carried: i32) -> bool {
    carried > HERO_POULTICE_RESERVE
}

/// HARNESS ONLY: whether a poultice may be tried now: no try yet, or the last one (`last_try`) was at least
/// [`POULTICE_GAP`] ago.
pub(super) fn poultice_try_due(last_try: Option<Duration>, now: Duration) -> bool {
    last_try.is_none_or(|t| now.saturating_sub(t) >= POULTICE_GAP)
}

/// HARNESS ONLY: whether a drink is still in flight: the last one (`last_drink`) was less than [`POULTICE_HEAL_WINDOW`]
/// ago, so its heal is still coming. A second drink then is a waste: the potion's cooldown starts only when the drink
/// resolves, so the cooldown does not yet refuse it (pass 412: three drinks at 54% within one second).
pub(super) fn drink_in_flight(last_drink: Option<Duration>, now: Duration) -> bool {
    last_drink.is_some_and(|t| now.saturating_sub(t) < POULTICE_HEAL_WINDOW)
}

/// HARNESS ONLY: the hostiles in melee with the hero (within [`MELEE_REACH`]).
pub(super) fn adjacent_foes(foes: &[Foe], me: (f32, f32)) -> Vec<Foe> {
    foes.iter()
        .copied()
        .filter(|f| (f.at.0 - me.0).hypot(f.at.1 - me.1) <= MELEE_REACH)
        .collect()
}

/// HARNESS ONLY: the hostile a flanked hero switches to: the weakest of the ones in melee, when at least
/// [`FLANK_COUNT`] of them are. None when he is not flanked.
pub(super) fn flank_target(adjacent: &[Foe]) -> Option<ObjectId> {
    if adjacent.len() < FLANK_COUNT {
        return None;
    }
    adjacent
        .iter()
        .min_by(|a, b| a.fraction.total_cmp(&b.fraction))
        .map(|f| f.id)
}

/// HARNESS ONLY: whether the hero falls back: his health is low, at least [`FLANK_COUNT`] hostiles are in melee with
/// him, and no drink was just made (its heal is still coming).
pub(super) fn retreat_due(fraction: f32, adjacent: usize, drank_recently: bool) -> bool {
    fraction < RETREAT_BELOW && adjacent >= FLANK_COUNT && !drank_recently
}

/// HARNESS ONLY: the point a fall back walks to: [`RETREAT_DISTANCE`] metres from `me` toward the party's centre (never
/// past it), or None when the centre is too close for a walk to help.
pub(super) fn retreat_point(me: (f32, f32), centre: (f32, f32)) -> Option<[f32; 2]> {
    let (dx, dy) = (centre.0 - me.0, centre.1 - me.1);
    let d = dx.hypot(dy);
    if d < RETREAT_MIN_GAP {
        return None;
    }
    let step = RETREAT_DISTANCE.min(d);
    Some([me.0 + dx / d * step, me.1 + dy / d * step])
}

/// HARNESS ONLY: the order a foe is picked in (lower first, see [`autofight_target`]): a foe more than [`LEASH`] from the
/// party's centre last (the party does not run ahead into a new group), then a caster or an archer (it fires at range or
/// casts), then the foe in melee with the weakest member, then the rest.
pub(super) fn target_rank(f: &Foe, company: Company) -> u8 {
    if LEASH_ON && company.centre.is_some_and(|c| dist(f.at, c) > LEASH) {
        3
    } else if CASTER_FIRST && f.ranged {
        0
    } else if f.threat {
        1
    } else {
        2
    }
}

/// HARNESS ONLY: how close (metres from the hero) a foe is to count in the focus-fire order (see [`focus_order`]).
const FOCUS_NEAR: f32 = 6.0;

/// HARNESS ONLY: the order among foes of one rank that the hero does not hold yet: the party puts its blows on one foe at
/// a time, so among those within [`FOCUS_NEAR`] of the hero the one with the least health (a share of its maximum) goes
/// first (it dies soonest, which takes its blows off the party); a farther foe comes after them all, nearest first.
pub(super) fn focus_order(distance: f32, fraction: f32) -> f32 {
    if distance <= FOCUS_NEAR {
        fraction
    } else {
        2.0 + distance
    }
}

/// HARNESS ONLY (`play autofight R`): the target the stand-in for the player's clicks orders, or None. The hero takes an
/// order when he may order (`may_order`: no command left, a stale Attack, see [`attack_is_stale`], or a scripted walk
/// that a fight interrupts). The target is the living hostile in combat within `reach` metres with the lowest
/// [`target_rank`]: a caster or an archer first, then the one hitting the weakest member, then the rest; among equals the
/// one he is attacking (`keep`), then the nearest. So he keeps one target until it dies, unless a caster or archer comes
/// into reach.
///
/// A flanked hero (see [`flank_target`]) switches to the weakest hostile in melee. He may do so mid-attack only when
/// his current target (`head`, the target of his Attack, if any) is not one of those in melee.
pub(super) fn autofight_target(
    may_order: bool,
    reach: f32,
    me: (f32, f32),
    foes: &[Foe],
    keep: Option<ObjectId>,
    head: Option<ObjectId>,
    company: Company,
) -> Option<ObjectId> {
    let adjacent = adjacent_foes(foes, me);
    if let Some(weakest) = flank_target(&adjacent) {
        let head_adjacent = head.is_some_and(|h| adjacent.iter().any(|f| f.id == h));
        if head != Some(weakest) && (may_order || (head.is_some() && !head_adjacent)) {
            return Some(weakest);
        }
    }
    if !may_order {
        return None;
    }
    foes.iter()
        .copied()
        .filter(|f| dist(f.at, me) <= reach)
        .min_by(|a, b| {
            let key = |f: &Foe| {
                let d = dist(f.at, me);
                (
                    target_rank(f, company),
                    keep != Some(f.id),
                    focus_order(d, f.fraction),
                )
            };
            let (ka, kb) = (key(a), key(b));
            ka.0.cmp(&kb.0)
                .then(ka.1.cmp(&kb.1))
                .then(ka.2.total_cmp(&kb.2))
        })
        .map(|f| f.id)
}

/// HARNESS ONLY: the tier of a poultice from its resref: the number after its last `_` (`gen_im_qck_health_301` is 301;
/// the install's four are 101, 201, 301 and 401, the least to the most powerful, see `gaps/tactics.md`). 0 when none.
pub(super) fn poultice_tier(resref: &str) -> u32 {
    resref
        .rsplit('_')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// HARNESS ONLY: a poultice in the party pool, for [`poultice_pick`]: its item, its tier, and whether its ability is on
/// its cooldown (the game refuses a drink until it ends).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Poultice {
    pub(super) item: ObjectId,
    pub(super) tier: u32,
    pub(super) cooling: bool,
}

/// HARNESS ONLY: the poultice a drink uses: below [`STRONG_POULTICE_BELOW`] the strongest, else the weakest, among the
/// ready ones. A cooling poultice is not drunk while another is ready (each ability has its own cooldown, so the other
/// strength is ready; pass 398's second drink was refused on its cooldown at 16 HP). When all are cooling the pick is
/// made among all of them: the refusal costs nothing and the try comes again (`POULTICE_GAP`).
pub(super) fn poultice_pick(candidates: &[Poultice], fraction: f32) -> Option<Poultice> {
    let ready: Vec<Poultice> = candidates.iter().copied().filter(|p| !p.cooling).collect();
    let pool = if ready.is_empty() {
        candidates.to_vec()
    } else {
        ready
    };
    if fraction < STRONG_POULTICE_BELOW {
        pool.into_iter().max_by_key(|p| p.tier)
    } else {
        pool.into_iter().min_by_key(|p| p.tier)
    }
}

/// HARNESS ONLY: what a quickslot ability is aimed at: a foe (the one he attacks), a party member (the most hurt one),
/// or himself (a sustained mode, or a self ability).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Aim {
    Hostile,
    Friendly,
    Own,
}

/// HARNESS ONLY: the aim of an ability from its `TargetType` and `UseType` (see `dragonage::quickbar`): a sustained mode
/// is the hero's own; a hostile one is aimed at a foe; a friendly one (a heal, with or without self) at a party member;
/// anything else at himself.
pub(super) fn aim_of(target_type: i32, use_type: i32) -> Aim {
    if use_type == USE_TOGGLE {
        Aim::Own
    } else if target_type & TARGET_HOSTILE != 0 && target_type & TARGET_SELF == 0 {
        Aim::Hostile
    } else if target_type & TARGET_FRIENDLY != 0 {
        Aim::Friendly
    } else {
        Aim::Own
    }
}

/// HARNESS ONLY: the first id of the crafting skills (the quickbar of a save holds them: POISON_MAKING, 100071, is a self
/// ability that the game takes every second in a fight, which a player does not press). Autofight leaves these alone;
/// the combat talents and spells are below it.
pub(super) const CRAFTING_SKILL_FROM: i32 = 100_000;

/// HARNESS ONLY: ignore crafting skills and passive entries retained in older port saves.
/// Passive traits cannot be activated, even when an invalid legacy quickslot names them.
pub(super) fn is_combat_ability(ability: i32, use_type: i32) -> bool {
    ability > 0 && ability < CRAFTING_SKILL_FROM && use_type != USE_PASSIVE
}

/// HARNESS ONLY: a quickslot ability as autofight sees it: its aim, whether it is on its cooldown, and whether it is a
/// sustained mode that is on already.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Quick {
    pub(super) ability: i32,
    pub(super) aim: Aim,
    pub(super) cooling: bool,
    pub(super) mode_on: bool,
    /// The mana or stamina the ability costs (the `Cost` column of `abi_base`; the cast pays that times the worn items'
    /// cost modifier, so this is the least it takes).
    pub(super) cost: f32,
}

/// HARNESS ONLY: whether the hero may use a quickslot ability now, as a player clicks the ready ones: not on its
/// cooldown; not a sustained mode that is on (a click would switch it off, so a mode is switched on once); a healing
/// ability only while a party member is below [`HEAL_CAST_BELOW`] (`most_hurt` is his health share); and not one the hero's
/// mana or stamina (`pool`, the current value) cannot pay, which the game shows greyed out and the ability scripts refuse
/// (`SetCommandResult` -1). Pass 705: before, such a try came every [`ABILITY_HOLD`] and each counted as no progress, so after
/// [`ABILITY_TRIES`] of them autofight gave up the foe it was fighting for [`UNREACHABLE_SKIP`] while the hero was out of stamina.
pub(super) fn quick_usable(q: &Quick, most_hurt: f32, pool: f32) -> bool {
    !q.cooling
        && !q.mode_on
        && q.cost <= pool
        && (q.aim != Aim::Friendly || most_hurt < HEAL_CAST_BELOW)
}

/// HARNESS ONLY: what a tactic row's condition is asked about (see [`tactic_condition_holds`]): the row's subject (its target:
/// the hero for a Self row, the party target for an Enemy row, the most hurt member for an Ally row), and the hero's own
/// situation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TacticScene {
    /// The subject's health share, and its mana or stamina share.
    pub(super) fraction: f32,
    pub(super) pool: f32,
    /// Whether the subject fires at range or casts.
    pub(super) ranged: bool,
    /// How many hostiles stand in melee reach of the subject.
    pub(super) surrounded: usize,
    /// Whether a melee hostile / a ranged or casting hostile is on the hero (the nearest the harness can say of "being
    /// attacked by").
    pub(super) melee_on_hero: bool,
    pub(super) ranged_on_hero: bool,
}

/// HARNESS ONLY: whether the `tacticsconditions` row (its base and parameter) holds for `scene`. The shipped scripts evaluate
/// the rows for the companions (`rules_core`, case 25); they never run for the selected hero, so this is the harness's
/// reading of the bases that need nothing the harness cannot see: 16 Any, 6 Nearest Visible, 2 and 33 HP level, 14 and 34
/// mana or stamina level (a negative parameter is "below -p percent", a positive one "at least p percent"), 31 Surrounded,
/// 22 being attacked by a type of attack (bit 1 melee, 2 ranged, 4 magic) and 36 the target's attack type (the same bits).
/// Any other base is false (a row the harness cannot read is not used).
pub(super) fn tactic_condition_holds(base: i32, param: i32, scene: &TacticScene) -> bool {
    let level = |share: f32| {
        let percent = share * 100.0;
        if param < 0 {
            percent < -param as f32
        } else {
            percent >= param as f32
        }
    };
    match base {
        16 | 6 => true,
        2 | 33 => level(scene.fraction),
        14 | 34 => level(scene.pool),
        31 => scene.surrounded >= param.max(1) as usize,
        22 => (param & 1 != 0 && scene.melee_on_hero) || (param & 6 != 0 && scene.ranged_on_hero),
        36 => (param & 2 != 0 && scene.ranged) || (param & 5 != 0 && !scene.ranged),
        _ => false,
    }
}

/// HARNESS ONLY: whether autofight may order the hero now. A click orders the hero at any time (it clears the queue), so
/// the order may replace a walk, a script's idle wait (`CommandWait`, which `rules_core` queues while the hero has no
/// target) or an empty queue, or a stale Attack.
pub(super) fn autofight_may_order(head: Option<&Body>, queue_empty: bool, stale: bool) -> bool {
    matches!(head, Some(Body::Walk { .. } | Body::Wait { .. })) || queue_empty || stale
}

/// HARNESS ONLY: whether a creature may be autofight's target: alive and hostile to the hero. Not required to be in
/// combat: a click attacks any hostile in view, and a hostile that has not yet noticed the party is one.
pub(super) fn autofight_candidate(dead: bool, hostile: bool) -> bool {
    !dead && hostile
}

/// HARNESS ONLY: whether a creature keeps `calm` waiting: a living hostile in combat that takes part in the fight. A
/// static creature (Active 0) neither perceives nor is perceived (`update_perception`), so nothing makes it end its
/// combat state or makes the party engage it: the hurlock `hurlock_mace_shield` of the Broodmother's chamber, hit by
/// the autofight and left at 2 health, held `calm` for its whole wait (pass 568).
pub(super) fn holds_calm(
    dead: bool,
    static_creature: bool,
    hostile: bool,
    in_combat: bool,
) -> bool {
    !dead && !static_creature && hostile && in_combat
}

/// HARNESS ONLY: how long autofight leaves a hostile alone after an Attack on it ended with no route to it.
const UNREACHABLE_SKIP: Duration = Duration::from_secs(60);

/// HARNESS ONLY: the target of an Attack that failed without reaching it, if `previous` (the body, whether the command is
/// done, its result) is one and the target still lives. Such a hostile cannot be walked to (a ledge, another floor, a
/// wall), and a click on it would do nothing again; autofight must turn to another target or to the walk in hand.
/// A failed approach ends with a negative result (-9, the walk failed; -3, the attack was refused): the engine's
/// `last_attack_failed` reads it so. 0 is not a finish of an Attack, and -8 is a down attacker (the hero), not a target
/// he cannot reach. Pass 427: the test was for 0, so no failed approach was ever dropped and the same target was ordered
/// again each time (the Taig's captain group, pass 424 seed 2).
pub(super) fn failed_attack_target(
    body: &Body,
    done: bool,
    result: i32,
    target_alive: bool,
) -> Option<ObjectId> {
    match body {
        Body::Attack { target } if done && result < 0 && result != -8 && target_alive => {
            Some(*target)
        }
        _ => None,
    }
}

/// HARNESS ONLY: an ability autofight tried on a target that made no progress: its command ended without a cast, so
/// `tries` counts those and `held_until` is when autofight may try it again (see [`ability_held`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Unready {
    pub(super) ability: i32,
    pub(super) target: ObjectId,
    pub(super) tries: u32,
    pub(super) held_until: Duration,
}

/// HARNESS ONLY: how long autofight holds an ability it tried on a target that did not cast, before it tries it again.
/// Pass 427: before, the try came again a second later (`ABILITY_GAP`) whatever the result. The ability's walk to its
/// reach failed (result 0) on a target it could not reach, so each try pre-empted the Attack behind it and it never ended.
const ABILITY_HOLD: Duration = Duration::from_secs(3);
/// HARNESS ONLY: how many tries that made no progress on one target before autofight gives the target up
/// (see [`UNREACHABLE_SKIP`]).
const ABILITY_TRIES: u32 = 3;

/// HARNESS ONLY: whether an ability's command ended with a cast. The ability step finishes with 1 when the ability fires;
/// 0 (its walk to the reach failed, or nothing began) and the negative refusals are no progress.
pub(super) fn ability_cast(result: i32) -> bool {
    result == 1
}

/// HARNESS ONLY: where the hero and the target stood when an ability try was made: the target's health share and the
/// distance between them. See [`ability_progress`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Measure {
    pub(super) fraction: f32,
    pub(super) gap: f32,
}

/// HARNESS ONLY: whether a try of an ability made progress on its target: it cast, and the target lost health or the hero
/// closed in on it meanwhile. A cast that changes neither is no progress: ability 617 was cast each second on a target
/// the hero never reached, and it kept the Attack from starting (pass 427, the Taig).
pub(super) fn ability_progress(cast: bool, before: Measure, now: Measure) -> bool {
    cast && (now.fraction < before.fraction || now.gap < before.gap - 0.5)
}

/// HARNESS ONLY: the outcome of an ability autofight queued, as its command stands: its result once it is done; still
/// running (None) while it is queued; and no progress (0) when it is neither done nor queued, which means a new order
/// cleared it before it ended (an Attack clears the queue).
pub(super) fn ability_try_outcome(done: bool, queued: bool, result: i32) -> Option<i32> {
    if done {
        Some(result)
    } else if queued {
        None
    } else {
        Some(0)
    }
}

/// HARNESS ONLY: whether autofight holds `ability` on `target` at `now` (a try made no progress and the hold is not over).
pub(super) fn ability_held(
    unready: &[Unready],
    ability: i32,
    target: ObjectId,
    now: Duration,
) -> bool {
    unready
        .iter()
        .any(|u| u.ability == ability && u.target == target && u.held_until > now)
}

/// HARNESS ONLY: count a try of `ability` on `target` that made no progress, and hold it until `ABILITY_HOLD` later.
/// Returns true when this is the `ABILITY_TRIES`th such try: the target is then given up, and its entries leave the list.
pub(super) fn record_unready(
    unready: &mut Vec<Unready>,
    ability: i32,
    target: ObjectId,
    now: Duration,
) -> bool {
    let held_until = now + ABILITY_HOLD;
    let tries = match unready
        .iter_mut()
        .find(|u| u.ability == ability && u.target == target)
    {
        Some(u) => {
            u.tries += 1;
            u.held_until = held_until;
            u.tries
        }
        None => {
            unready.push(Unready {
                ability,
                target,
                tries: 1,
                held_until,
            });
            1
        }
    };
    if tries >= ABILITY_TRIES {
        unready.retain(|u| u.target != target);
        true
    } else {
        false
    }
}

/// HARNESS ONLY: the close-in order: when the hero is idle (`idle`: no command, or the idle `Wait` that `rules_core`
/// queues), no foe is in reach, and either autofight has given a target up or the game mode is combat (`why`), it walks
/// at (and attacks) the nearest foe within [`LEASH`] of the party's centre or of any party member (the followers). So a dropped target
/// does not leave the hero standing where the scripted walk stopped, and a pack that the followers fight 30 m behind him
/// (a far hostile that a member perceives keeps the combat mode on, so an exit or the Ostagar door refuses) is fought
/// with them, as a player walks back to the fight. When none is in leash, the nearest foe in `held` (a hostile a party
/// member perceives, so it holds the combat mode on) is walked up to: the party sees to 35 m (`ranges.gda` class 1) and a
/// genlock archer only to 30, so an archer at 33 m never notices the party and the mode never drops (pass 657: the last
/// hostile of the Ostagar raid, the door refused). None otherwise.
pub(super) fn close_in_target(
    idle: bool,
    why: bool,
    foes: &[Foe],
    me: (f32, f32),
    centre: Option<(f32, f32)>,
    members: &[(f32, f32)],
    held: &[ObjectId],
) -> Option<ObjectId> {
    let centre = centre?;
    if !idle || !why {
        return None;
    }
    let nearest = |keep: &dyn Fn(&Foe) -> bool| {
        foes.iter()
            .copied()
            .filter(|f| keep(f))
            .min_by(|a, b| dist(a.at, me).total_cmp(&dist(b.at, me)))
            .map(|f| f.id)
    };
    nearest(&|f| dist(f.at, centre) <= LEASH || members.iter().any(|&m| dist(f.at, m) <= LEASH))
        .or_else(|| nearest(&|f| held.contains(&f.id)))
}

/// HARNESS ONLY: whether an Attack is stale, so autofight may order again. It is when its target is gone (dead, down or
/// no longer hostile), or when it has made no impact for [`AUTOFIGHT_STALL`]. A down owner's queue does not run
/// (`run_queue`), so such an Attack would otherwise hold the hero for good.
pub(super) fn attack_is_stale(target_gone: bool, since_impact: Duration) -> bool {
    target_gone || since_impact >= AUTOFIGHT_STALL
}

/// HARNESS ONLY: the live hostiles that the hero or a follower perceives (they hold the combat mode on).
fn company_perceived_hostiles(world: &mut World, lead: ObjectId) -> Vec<ObjectId> {
    let mut held = world.perceived_hostiles(lead);
    for id in world.followers() {
        held.extend(world.perceived_hostiles(id));
    }
    held
}

impl Play {
    /// HARNESS ONLY: the `autofight` op's per-frame step (see [`autofight_target`]). The hero does not fight on his
    /// own in the port (the controlled character attacks only on an order), so this plays the player: it drinks a
    /// poultice below [`POULTICE_BELOW`], falls back toward the party when he is low and flanked with no drink coming,
    /// orders the attack a click would (interrupting a scripted walk, and switching to the weakest hostile in melee when
    /// flanked), and tries one of his hostile abilities on the target after each order (the game refuses a cooldown).
    pub(super) fn auto_fight(&mut self) {
        let Some(reach) = self.autofight else {
            return;
        };
        // A conversation takes the player's clicks: no order is clicked while the talk runs (its replies are the player's).
        if self.talk.is_some() {
            return;
        }
        let lead = self.lead();
        if self.world.is_down(lead) {
            return;
        }
        let now = self.world.now();
        if self.drink_poultice(lead) {
            return;
        }
        self.drink_for_member(lead);
        let Some(me) = self.world.object(lead).map(|o| o.position) else {
            return;
        };
        self.note_failed_attack(lead);
        self.note_ability_result(lead);
        self.autofight_skip.retain(|&(_, until)| until > now);
        let company = self.company();
        let foes = self.autofight_foes(lead, company);
        let me = (me[0], me[1]);
        let fraction = self.health_fraction(lead);
        let adjacent = adjacent_foes(&foes, me).len();
        let drank_recently = self
            .autofight_drunk_at
            .is_some_and(|t| now.saturating_sub(t) < POULTICE_HEAL_WINDOW);
        // A fall back already under way (its walk is the head command) is not ordered again each frame.
        let retreating = self.autofight_retreat_until.is_some_and(|t| now < t)
            && matches!(
                self.world
                    .current_command(lead)
                    .map(|c| c.borrow().body.clone()),
                Some(Body::Walk { .. })
            );
        if !retreating && retreat_due(fraction, adjacent, drank_recently) {
            if let Some(point) = self.retreat_point_for(lead, me) {
                self.log(format_args!(
                    "autofight: {lead:?} falls back at {fraction:.2} health with {adjacent} in melee"
                ));
                self.world.clear_commands(lead, true);
                let walk = new_command(
                    CommandType::MoveToLocation,
                    Body::Walk {
                        goals: vec![Goal::Point([point[0], point[1], 0.0])],
                        fast: true,
                        straight: false,
                    },
                );
                self.world.add_command(lead, &walk, true, false, None);
                self.autofight_retreat_until = Some(now + RETREAT_TIME);
                self.autofight_last = None;
                return;
            }
        }
        let head = self
            .world
            .current_command(lead)
            .map(|c| c.borrow().body.clone());
        // A fall back holds the hero's orders until its walk ends (or the time runs out).
        if self.autofight_retreat_until.is_some_and(|t| now < t)
            && matches!(head, Some(Body::Walk { .. }))
        {
            return;
        }
        self.autofight_retreat_until = None;
        let head_attack = match head {
            Some(Body::Attack { target }) => Some(target),
            _ => None,
        };
        let may_order = autofight_may_order(
            head.as_ref(),
            self.world.command_queue(lead).is_empty(),
            self.stale_attack(lead),
        );
        let keep = self.autofight_last;
        let weakest_fraction = company.weakest_fraction;
        match autofight_target(may_order, reach, me, &foes, keep, head_attack, company) {
            Some(target) => {
                self.attack_hostile(target);
                // The new order starts its own watch
                self.autofight_watch = None;
                self.autofight_last = Some(target);
                // An ability the game takes goes in front of the attack (a refused cooldown changes nothing).
                self.try_ability(lead, target, weakest_fraction);
            }
            None => match head_attack {
                Some(target) => self.try_ability(lead, target, weakest_fraction),
                None => {
                    // A given-up target waits for an empty queue (a scripted walk is not interrupted); the combat mode
                    // also takes the idle `Wait` of `rules_core` and a `Use` that waits on a door (pass 654: the exit refused while the pack fought on).
                    // Only while he is healthy: a player does not walk a hurt hero into a pack (pass 654: at Ostagar it
                    // killed him at 0.3 health).
                    let in_combat = self.world.in_combat_mode() && fraction >= REGROUP_HEALTH;
                    let idle = self.world.command_queue(lead).is_empty()
                        || (in_combat
                            && matches!(head, Some(Body::Wait { .. } | Body::Use { .. })));
                    let why = !self.autofight_skip.is_empty() || in_combat;
                    let members = self.follower_places();
                    let held: Vec<ObjectId> = if in_combat && idle {
                        company_perceived_hostiles(&mut self.world, lead)
                    } else {
                        Vec::new()
                    };
                    if let Some(target) =
                        close_in_target(idle, why, &foes, me, company.centre, &members, &held)
                    {
                        self.log(format_args!(
                            "autofight: no foe in reach of {lead:?}; closing in on {target:?}"
                        ));
                        self.attack_hostile(target);
                        self.autofight_watch = None;
                        self.autofight_last = Some(target);
                        self.try_ability(lead, target, weakest_fraction);
                    }
                }
            },
        }
    }

    /// HARNESS ONLY: the result of the ability autofight queued last, once its command has ended. A try with progress
    /// clears its tries (see [`ability_progress`]); one that made no progress is held (see [`ability_held`]), and the
    /// target is given up after [`ABILITY_TRIES`] of them (see [`give_up`]). A command still running is looked at again
    /// on the next try.
    fn note_ability_result(&mut self, lead: ObjectId) {
        let Some((handle, ability, target, before)) = self.autofight_try.clone() else {
            return;
        };
        let (done, result) = {
            let cmd = handle.borrow();
            (cmd.status == dragonage::actions::Status::Done, cmd.result)
        };
        let queued = self
            .world
            .command_queue(lead)
            .iter()
            .any(|c| std::rc::Rc::ptr_eq(c, &handle));
        let Some(result) = ability_try_outcome(done, queued, result) else {
            return;
        };
        self.autofight_try = None;
        let now = self.world.now();
        let after = self.measure(lead, target);
        // A self ability (its target is the hero) has no reach to lose, so its cast is the progress. A refusal (-1, no mana
        // or stamina) is not: counted as progress, the hero retried it each second and never swung (pass 496, cir_tower).
        let progress = if target == lead {
            ability_cast(result)
        } else {
            ability_progress(ability_cast(result), before, after)
        };
        if progress {
            self.autofight_unready
                .retain(|u| !(u.ability == ability && u.target == target));
            self.log(format_args!(
                "autofight: ability {ability} on {target:?} cast (result {result}), progress: health {:.2} to {:.2}, gap {:.1} to {:.1}",
                before.fraction, after.fraction, before.gap, after.gap
            ));
            return;
        }
        if record_unready(&mut self.autofight_unready, ability, target, now) {
            let why = format!(
                "{} ability tries with no progress (result {result})",
                ABILITY_TRIES
            );
            self.give_up(lead, target, &why);
        } else {
            self.log(format_args!(
                "autofight: ability {ability} on {target:?} made no progress (result {result}), held for {:.0} s",
                ABILITY_HOLD.as_secs_f32()
            ));
        }
    }

    /// HARNESS ONLY: drop a target autofight cannot get anywhere with: it is skipped for [`UNREACHABLE_SKIP`], and the
    /// hero's Attack on it is cleared, so the next order picks another target (or closes in, see [`close_in_target`]).
    fn give_up(&mut self, lead: ObjectId, target: ObjectId, why: &str) {
        let until = self.world.now() + UNREACHABLE_SKIP;
        self.autofight_skip.push((target, until));
        let on_target = self
            .world
            .current_command(lead)
            .is_some_and(|c| matches!(c.borrow().body, Body::Attack { target: t } if t == target));
        if on_target {
            self.world.clear_commands(lead, true);
            self.autofight_last = None;
            self.autofight_watch = None;
        }
        self.log(format_args!(
            "autofight: gave up {target:?} after {why}, leaving it for {:.0} s",
            UNREACHABLE_SKIP.as_secs_f32()
        ));
    }

    /// HARNESS ONLY: where the living party members other than the lead stand (the followers a regrouping hero joins).
    fn follower_places(&self) -> Vec<(f32, f32)> {
        let lead = self.lead();
        self.world
            .followers()
            .into_iter()
            .filter(|&id| id != lead && !self.world.is_dead(id) && !self.world.is_down(id))
            .filter_map(|id| {
                self.world
                    .object(id)
                    .map(|o| (o.position[0], o.position[1]))
            })
            .collect()
    }

    /// HARNESS ONLY: the standing party member with the lowest health share.
    fn most_hurt_standing(&mut self) -> Option<ObjectId> {
        let standing: Vec<ObjectId> = self
            .party_ids()
            .into_iter()
            .filter(|&m| !self.world.is_down(m))
            .collect();
        let mut best: Option<(f32, ObjectId)> = None;
        for m in standing {
            let f = self.health_fraction(m);
            if best.is_none_or(|(b, _)| f < b) {
                best = Some((f, m));
            }
        }
        best.map(|(_, m)| m)
    }

    /// HARNESS ONLY: the lead and the followers.
    fn party_ids(&self) -> Vec<ObjectId> {
        let mut ids = vec![self.lead()];
        ids.extend(self.world.followers());
        ids.dedup();
        ids
    }

    /// HARNESS ONLY: the party as autofight reads it (see [`Company`]): the living selected members.
    fn company(&mut self) -> Company {
        let mut sum = (0.0_f32, 0.0_f32);
        let mut n = 0.0_f32;
        let mut weakest: Option<(f32, (f32, f32))> = None;
        // The whole party, as a player sees it on the portraits (`selected_members` is the lead alone in the harness).
        for id in self.party_ids() {
            if self.world.is_dead(id) || self.world.is_down(id) {
                continue;
            }
            let Some(p) = self.world.object(id).map(|o| o.position) else {
                continue;
            };
            let at = (p[0], p[1]);
            sum.0 += at.0;
            sum.1 += at.1;
            n += 1.0;
            let fraction = self.health_fraction(id);
            if weakest.is_none_or(|(b, _)| fraction < b) {
                weakest = Some((fraction, at));
            }
        }
        match weakest {
            None => Company::default(),
            Some((fraction, at)) => Company {
                centre: Some((sum.0 / n, sum.1 / n)),
                weakest: Some(at),
                weakest_fraction: fraction,
            },
        }
    }

    /// HARNESS ONLY: the living hostiles autofight may pick (not down, not skipped, hostile to the lead), with their
    /// places, health shares, ranges and threat to the weakest member.
    fn autofight_foes(&mut self, lead: ObjectId, company: Company) -> Vec<Foe> {
        let ids: Vec<ObjectId> = self.tracked.iter().map(|t| t.object).collect();
        let now = self.world.now();
        let mut foes = Vec::new();
        for id in ids {
            if !autofight_candidate(self.world.is_dead(id), self.world.is_hostile_to(lead, id)) {
                continue;
            }
            if self
                .autofight_skip
                .iter()
                .any(|&(s, until)| s == id && until > now)
            {
                continue;
            }
            if let Some(p) = self.world.object(id).map(|o| o.position) {
                let at = (p[0], p[1]);
                let fraction = self.health_fraction(id);
                foes.push(Foe {
                    id,
                    at,
                    fraction,
                    ranged: self.world.fires_at_range(id),
                    threat: company.weakest.is_some_and(|w| dist(at, w) <= MELEE_REACH),
                });
            }
        }
        foes
    }

    /// HARNESS ONLY: where the hero and `target` stand now (see [`Measure`]).
    fn measure(&mut self, lead: ObjectId, target: ObjectId) -> Measure {
        let fraction = self.health_fraction(target);
        let gap = match (self.world.object(lead), self.world.object(target)) {
            (Some(a), Some(b)) => {
                (a.position[0] - b.position[0]).hypot(a.position[1] - b.position[1])
            }
            _ => f32::MAX,
        };
        Measure { fraction, gap }
    }

    /// HARNESS ONLY: a creature's health as a share of its maximum.
    fn health_fraction(&mut self, id: ObjectId) -> f32 {
        let health = self
            .world
            .creature_property_read(id, dragonage::rules::tables::HEALTH, 3);
        let max = self
            .world
            .creature_property_read(id, dragonage::rules::tables::HEALTH, 1)
            .max(1.0);
        health / max
    }

    /// HARNESS ONLY: where a fall back goes: toward the centre of the party members other than the lead (living,
    /// selected), see [`retreat_point`]. None when there are none, or they are too close to help.
    fn retreat_point_for(&mut self, lead: ObjectId, me: (f32, f32)) -> Option<[f32; 2]> {
        let mut sum = (0.0_f32, 0.0_f32);
        let mut n = 0.0_f32;
        for id in self.party_ids() {
            if id == lead || self.world.is_dead(id) || self.world.is_down(id) {
                continue;
            }
            if let Some(p) = self.world.object(id).map(|o| o.position) {
                sum.0 += p[0];
                sum.1 += p[1];
                n += 1.0;
            }
        }
        if n == 0.0 {
            return None;
        }
        retreat_point(me, (sum.0 / n, sum.1 / n))
    }

    /// HARNESS ONLY: when the hero's last command was an Attack that failed (no route to the target), put the target on
    /// the skip list for [`UNREACHABLE_SKIP`]. Each failed command is handled once.
    fn note_failed_attack(&mut self, lead: ObjectId) {
        let Some(handle) = self.world.previous_command(lead) else {
            return;
        };
        let address = std::rc::Rc::as_ptr(&handle) as usize;
        if address == self.autofight_failed_seen {
            return;
        }
        let (body, done, result) = {
            let cmd = handle.borrow();
            (
                cmd.body.clone(),
                cmd.status == dragonage::actions::Status::Done,
                cmd.result,
            )
        };
        let alive = |w: &World, t: ObjectId| !w.is_dead(t) && !w.is_down(t);
        let target = match &body {
            Body::Attack { target } => *target,
            _ => ObjectId(0),
        };
        let failed = failed_attack_target(&body, done, result, alive(&self.world, target));
        self.autofight_failed_seen = address;
        if let Some(target) = failed {
            let until = self.world.now() + UNREACHABLE_SKIP;
            self.autofight_skip.push((target, until));
            self.log(format_args!(
                "autofight: no route to {target:?}, leaving it for a while"
            ));
        }
    }

    /// HARNESS ONLY: drink a health poultice from the party pool when the hero is below [`POULTICE_BELOW`] of his maximum
    /// health, at most once per [`POULTICE_GAP`] (which poultice: see [`poultice_pick`]). True when a drink was ordered,
    /// so the order waits for it to end.
    fn drink_poultice(&mut self, lead: ObjectId) -> bool {
        let now = self.world.now();
        if !poultice_try_due(self.autofight_drink_at, now)
            || drink_in_flight(self.autofight_drunk_at, now)
        {
            return false;
        }
        let fraction = self.health_fraction(lead);
        if !heal_due(fraction) {
            return false;
        }
        let candidates: Vec<Poultice> = self
            .world
            .debug_backpack_items(POULTICE)
            .into_iter()
            .map(|(item, resref, ability)| Poultice {
                item,
                tier: poultice_tier(&resref),
                cooling: self.world.ability_cooling(lead, ability),
            })
            .collect();
        let Some(pick) = poultice_pick(&candidates, fraction) else {
            return false;
        };
        self.autofight_drink_at = Some(now);
        match self.world.use_item(lead, pick.item) {
            Ok(_) => {
                self.autofight_drunk_at = Some(now);
                let fraction = self.health_fraction(lead);
                self.log(format_args!(
                    "autofight: {lead:?} drinks a poultice (tier {}) at {fraction:.2} health, {} left",
                    pick.tier,
                    self.poultices_carried()
                ));
                true
            }
            Err(e) => {
                self.log(format_args!(
                    "autofight: poultice {:?} (tier {}) not used: {e}, poultice retry {:.1} s",
                    pick.item,
                    pick.tier,
                    POULTICE_GAP.as_secs_f32()
                ));
                false
            }
        }
    }

    /// HARNESS ONLY: the poultices in the party pool, the stack sizes added.
    pub(super) fn poultices_carried(&self) -> i32 {
        self.world
            .debug_backpack_items(POULTICE)
            .iter()
            .map(|(item, ..)| self.world.item_stack_of(*item).unwrap_or(1))
            .sum()
    }

    /// HARNESS ONLY: a player drinks for the party, not only for the hero he controls: the standing member (not the
    /// lead) with the lowest health share below [`MEMBER_POULTICE_BELOW`] drinks a poultice from the pool, by the same pick as the
    /// hero ([`poultice_pick`]). Each member has his own cooldown, so a cooling poultice is skipped and nothing is
    /// retried; a drink in flight (see [`POULTICE_HEAL_WINDOW`]) holds that member's next one.
    fn drink_for_member(&mut self, lead: ObjectId) {
        let now = self.world.now();
        self.autofight_member_drunk
            .retain(|&(_, t)| now.saturating_sub(t) < POULTICE_HEAL_WINDOW);
        let carried = self.poultices_carried();
        let mut weakest: Option<(f32, ObjectId)> = None;
        for id in self.party_ids() {
            if id == lead || self.world.is_down(id) {
                continue;
            }
            if self.autofight_member_drunk.iter().any(|&(m, _)| m == id) {
                continue;
            }
            let fraction = self.health_fraction(id);
            if member_heal_due(fraction, carried) && weakest.is_none_or(|(b, _)| fraction < b) {
                weakest = Some((fraction, id));
            }
        }
        let Some((fraction, who)) = weakest else {
            return;
        };
        let pool = self.world.debug_backpack_items(POULTICE);
        if !member_may_drink(carried) {
            return;
        }
        let candidates: Vec<Poultice> = pool
            .into_iter()
            .map(|(item, resref, ability)| Poultice {
                item,
                tier: poultice_tier(&resref),
                cooling: self.world.ability_cooling(who, ability),
            })
            .filter(|p| !p.cooling)
            .collect();
        let Some(pick) = poultice_pick(&candidates, fraction) else {
            return;
        };
        if self.world.use_item(who, pick.item).is_ok() {
            self.autofight_member_drunk.push((who, now));
            self.log(format_args!(
                "autofight: {who:?} drinks a poultice (tier {}) at {fraction:.2} health, for the party, {} left",
                pick.tier,
                self.poultices_carried()
            ));
        }
    }

    /// HARNESS ONLY: the hero's own tactic rows, read as the Tactics screen shows them: each enabled row (in order) whose
    /// command is an ability use (4) or a mode (5), whose condition holds for its target (see [`tactic_condition_holds`]),
    /// and whose ability is ready (off its cooldown, a mode not on already). A Self row aims at the hero, an Enemy row
    /// (3, and Most Hated 7) at `target`, an Ally row (2) at the most hurt member. Empty when none fits.
    fn tactic_choices(
        &mut self,
        lead: ObjectId,
        target: ObjectId,
        bar: &[dragonage::quickbar::QuickAbility],
        lead_pool: f32,
    ) -> Vec<(Quick, Option<ObjectId>)> {
        let rows: Vec<_> = self
            .world
            .tactic_list(lead)
            .iter()
            .filter(|t| t.enabled && matches!(t.command, 4 | 5) && t.command_param > 0)
            .map(|t| (t.target_type, t.condition, t.command, t.command_param))
            .collect();
        if rows.is_empty() {
            return Vec::new();
        }
        let table = self.world.twoda("tacticsconditions");
        let me = self.world.object(lead).map(|o| o.position);
        let foes: Vec<(ObjectId, (f32, f32), bool)> = self
            .autofight_foes(lead, Company::default())
            .into_iter()
            .map(|f| (f.id, f.at, f.ranged))
            .collect();
        let within = |of: (f32, f32), reach: f32| {
            foes.iter()
                .filter(|(_, at, _)| dist(*at, of) <= reach)
                .count()
        };
        let me = me.map(|p| (p[0], p[1])).unwrap_or_default();
        let melee_on_hero = foes
            .iter()
            .any(|(_, at, r)| !r && dist(*at, me) <= MELEE_REACH);
        let ranged_on_hero = foes.iter().any(|(_, at, r)| *r && dist(*at, me) <= LEASH);
        let mut out = Vec::new();
        for (target_type, condition, command, ability) in rows {
            let subject = match target_type {
                1 => Some(lead),
                3 | 7 => Some(target),
                2 => self.most_hurt_standing(),
                _ => None,
            };
            let Some(subject) = subject else { continue };
            let Some(row) = table.as_ref().and_then(|t| {
                (0..t.row_count())
                    .filter_map(|r| t.row(r))
                    .find(|r| r.int("ID") == condition)
            }) else {
                continue;
            };
            let at = self
                .world
                .object(subject)
                .map(|o| (o.position[0], o.position[1]))
                .unwrap_or_default();
            let pool = {
                let now = self.world.creature_property_read(
                    subject,
                    dragonage::rules::tables::MANA_STAMINA,
                    3,
                );
                let max = self
                    .world
                    .creature_property_read(subject, dragonage::rules::tables::MANA_STAMINA, 1)
                    .max(1.0);
                now / max
            };
            let scene = TacticScene {
                fraction: self.health_fraction(subject),
                pool,
                ranged: foes.iter().any(|(id, _, r)| *id == subject && *r),
                surrounded: within(at, MELEE_REACH),
                melee_on_hero,
                ranged_on_hero,
            };
            if !tactic_condition_holds(
                row.int("ConditionBase"),
                row.int("ConditionParameter"),
                &scene,
            ) {
                continue;
            }
            let entry = bar.iter().find(|q| q.ability == ability);
            let q = Quick {
                ability,
                aim: if subject == lead {
                    Aim::Own
                } else if target_type == 2 {
                    Aim::Friendly
                } else {
                    Aim::Hostile
                },
                cooling: self.world.ability_cooling(lead, ability),
                mode_on: command == 5 && entry.is_some_and(|q| q.active),
                cost: entry.map_or(0.0, |q| q.cost),
            };
            if !q.cooling && !q.mode_on && q.cost <= lead_pool {
                out.push((q, Some(subject)));
            }
        }
        out
    }

    /// HARNESS ONLY: the hero's quickbar, in slot order as a player's number keys go: the first ability that
    /// [`quick_usable`] allows and the game takes is used, on its aim (see [`aim_of`]), at most once per [`ABILITY_GAP`].
    /// `most_hurt` is the health share of the weakest member (for a heal). A sustained mode goes on once; a cooldown is
    /// skipped without a try.
    fn try_ability(&mut self, lead: ObjectId, target: ObjectId, most_hurt: f32) {
        // The try before this one is resolved first: a new order may have cleared it (see `note_ability_result`).
        self.note_ability_result(lead);
        let now = self.world.now();
        if self
            .autofight_cast_at
            .is_some_and(|t| now.saturating_sub(t) < ABILITY_GAP)
        {
            return;
        }
        self.autofight_cast_at = Some(now);
        let bar: Vec<_> = self.world.quickbar(lead).into_iter().flatten().collect();
        let pool =
            self.world
                .creature_property_read(lead, dragonage::rules::tables::MANA_STAMINA, 3);
        let tactics = self.tactic_choices(lead, target, &bar, pool);
        let choices: Vec<(Quick, Option<ObjectId>)> = if tactics.is_empty() {
            // No tactic row of the hero's fits (or he has none): the quickbar in slot order, as a player's number keys go.
            bar.iter()
                .filter(|q| is_combat_ability(q.ability, q.use_type))
                .map(|q| Quick {
                    ability: q.ability,
                    aim: aim_of(q.target_type, q.use_type),
                    cooling: q.left > 0.0,
                    mode_on: q.active,
                    cost: q.cost,
                })
                .filter(|q| quick_usable(q, most_hurt, pool))
                .map(|q| {
                    let clicked = match q.aim {
                        Aim::Hostile => Some(target),
                        Aim::Own => Some(lead),
                        Aim::Friendly => None,
                    };
                    (q, clicked)
                })
                .collect()
        } else {
            tactics
        };
        for (q, clicked) in choices {
            // An ability that made no progress on this target is held for a while (see `ability_held`).
            if clicked.is_some_and(|t| ability_held(&self.autofight_unready, q.ability, t, now)) {
                continue;
            }
            let before = self.measure(lead, target);
            if let Ok(on) = self.world.use_ability_command(lead, q.ability, clicked) {
                self.log(format_args!(
                    "autofight: {lead:?} uses ability {} on {on:?}",
                    q.ability
                ));
                // The command queued in front of the hero is the one whose result says whether it cast. One that ended
                // at once (done in the same frame) is no longer queued: it is the previous command the hero finished
                // (pass 427: the loop's tries were never counted, as they ended before this lookup).
                let ability_of = |c: &dragonage::actions::Handle| matches!(c.borrow().body, Body::Ability(ref u) if u.ability == q.ability);
                self.autofight_try = self
                    .world
                    .command_queue(lead)
                    .into_iter()
                    .find(ability_of)
                    .or_else(|| self.world.previous_command(lead).filter(ability_of))
                    .map(|handle| (handle, q.ability, on, before));
                if self.autofight_try.is_none() {
                    self.log(format_args!(
                        "autofight: ability {} on {on:?} is not tracked (not queued, not the last finished)",
                        q.ability
                    ));
                }
                return;
            }
        }
    }

    /// HARNESS ONLY: whether the head command of the hero is a stale Attack (see [`attack_is_stale`]). The watch keeps
    /// the target, the hero's impact count and the time that count last changed.
    fn stale_attack(&mut self, lead: ObjectId) -> bool {
        let head = self
            .world
            .current_command(lead)
            .and_then(|c| match c.borrow().body {
                Body::Attack { target } => Some(target),
                _ => None,
            });
        let Some(target) = head else {
            self.autofight_watch = None;
            return false;
        };
        let now = self.world.now();
        let (swings, _) = self.world.impacts_of(lead);
        let watch = match self.autofight_watch {
            Some((t, n, since)) if t == target && n == swings => (t, n, since),
            _ => (target, swings, now),
        };
        self.autofight_watch = Some(watch);
        let gone = self.world.is_down(target) || !self.world.is_hostile_to(lead, target);
        attack_is_stale(gone, now.saturating_sub(watch.2))
    }

    /// A click on a hostile creature: the hero attacks it. The hero walks into range and swings
    /// through the scripts (`Body::Attack`). Returns false when the creature is not hostile.
    pub(super) fn attack_hostile(&mut self, target: ObjectId) -> bool {
        let lead = self.lead();
        if !self.world.creature_can_be_targeted(target) || !self.world.is_hostile_to(lead, target) {
            return false;
        }
        self.log(format_args!("attacking {target:?}"));
        self.world
            .player_command_added(lead, CommandType::Attack as i32);
        for member in self.world.selected_members() {
            let attack = new_command(CommandType::Attack, Body::Attack { target });
            if !self.append_order() {
                self.world.clear_commands(member, true);
            }
            self.world.add_command(member, &attack, true, false, None);
        }
        if !self.append_order() {
            self.arrival = None;
        }
        self.attacking = Some(target);
        true
    }

    /// Select the next (`step` 1) or the previous (-1) hostile creature in view as the target, nearest first. The exe's
    /// SelectNext/PreviousHostileTarget messages; the user's KeyBindings.ini binds neither, so the keys (`[` and `]`) are
    /// the port's own. The selection is the target of the next ability while the hero is not attacking (`use_ability`).
    pub(super) fn cycle_target(&mut self, step: isize) {
        let lead = self.lead();
        let Some(origin) = self.world.object(lead).map(|o| o.position) else {
            return;
        };
        let creatures: Vec<ObjectId> = self
            .tracked
            .iter()
            .filter(|t| matches!(t.kind, InstanceKind::Creature(_)))
            .map(|t| t.object)
            .collect();
        let mut candidates: Vec<(f32, ObjectId)> = Vec::new();
        for object in creatures {
            if !self.world.creature_can_be_targeted(object) || !self.world.is_hostile_to(lead, object) {
                continue;
            }
            let Some(p) = self.world.object(object).map(|o| o.position) else {
                continue;
            };
            // On screen and not behind a wall or a closed door (pass 739, GUESSED: the exe's in-view rule is not decoded)
            if in_view(&self.target_view, p) && self.world.line_of_sight(lead, object) {
                candidates.push(((p[0] - origin[0]).hypot(p[1] - origin[1]), object));
            }
        }
        candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        let current = candidates
            .iter()
            .position(|(_, id)| Some(*id) == self.selected);
        let Some(index) = cycle_index(candidates.len(), current, step) else {
            self.selected = None;
            self.log(format_args!("no hostile creature in view to target"));
            return;
        };
        let object = candidates[index].1;
        self.selected = Some(object);
        self.log(format_args!("target {object:?}"));
    }

    /// Print the hero and every creature in combat or dead (`DAO_COMBAT_LOG`): position, state.
    pub(super) fn combat_log(&mut self) {
        let at = |w: &World, id| w.object(id).map(|o| o.position).unwrap_or_default();
        let hero = at(&self.world, self.hero);
        println!(
            "[combat] t={:.1} hero {:.1},{:.1} queue {}: {}",
            self.world.now().as_secs_f32(),
            hero[0],
            hero[1],
            self.world.command_queue(self.hero).len(),
            self.world.combat_report()
        );
        let (swings, damage) = self.world.impacts_of(self.hero);
        println!(
            "[combat]   hero swings {swings}, damage dealt {damage:.1}, health {:.0}/{:.0}, dead {}, combat state {}",
            self.world
                .creature_property_read(self.hero, dragonage::rules::tables::HEALTH, 3),
            self.world
                .creature_property_read(self.hero, dragonage::rules::tables::HEALTH, 1),
            self.world.is_dead(self.hero),
            self.world.is_in_combat(self.hero) as u8
        );
        // Pass 330: the numbers the combat rolls read, for the hero and the followers (the total, then the base in
        // brackets): Dexterity (a stun's -1000 must not stick in the base), Attack, Defense and Armor.
        for id in std::iter::once(self.hero).chain(self.world.followers()) {
            use dragonage::rules::tables::{ARMOR, ATTACK, DEFENSE, DEXTERITY, STRENGTH};
            let read = |w: &World, prop, sub| w.creature_property_read(id, prop, sub);
            println!(
                "[stats] {id:?} str {:.0} dex {:.0} [{:.0}] attack {:.1} defense {:.1} armor {:.2}",
                read(&self.world, STRENGTH, 1),
                read(&self.world, DEXTERITY, 1),
                read(&self.world, DEXTERITY, 2),
                read(&self.world, ATTACK, 1),
                read(&self.world, DEFENSE, 1),
                read(&self.world, ARMOR, 1),
            );
        }
        // Which hostile creatures each party member perceives (they hold the game mode in combat, pass 657).
        for id in std::iter::once(self.hero).chain(self.world.followers()) {
            let seen = self.world.perceived_hostiles(id);
            let detail: Vec<String> = seen
                .iter()
                .filter_map(|&o| {
                    let (me, them) = (self.world.object(id)?, self.world.object(o)?);
                    let d = (me.position[0] - them.position[0])
                        .hypot(me.position[1] - them.position[1]);
                    Some(format!(
                        "{o:?} {:.1} m active {} static {} sees back {}",
                        d,
                        them.active,
                        them.static_creature,
                        self.world.perceives(o, id)
                    ))
                })
                .collect();
            println!("[combat]   {id:?} perceives hostile {detail:?}");
        }
        for id in self.world.followers() {
            let p = at(&self.world, id);
            println!(
                "[combat]   follower {id:?} {:.1},{:.1} dead={} combat={} queue={} health {:.0} head {:?}",
                p[0],
                p[1],
                self.world.is_dead(id),
                self.world.is_in_combat(id),
                self.world.command_queue(id).len(),
                self.world
                    .creature_property_read(id, dragonage::rules::tables::HEALTH, 3),
                self.world
                    .current_command(id)
                    .map(|c| format!("{:?}", c.borrow().body))
            );
        }
        // Every creature of the area that is not drawn (the spawned undead are not in `tracked`), so the first line
        // that differs between two runs names the first creature whose state differs.
        for id in self.world.area_instances() {
            let Some(o) = self.world.object(id) else {
                continue;
            };
            if o.object_type & dragonage::world::object_type::CREATURE == 0
                || self.tracked.iter().any(|t| t.object == id)
            {
                continue;
            }
            let p = o.position;
            println!(
                "[combat]   untracked {id:?} {:.3},{:.3},{:.3} dead={} combat={} queue={}",
                p[0],
                p[1],
                p[2],
                self.world.is_dead(id),
                self.world.is_in_combat(id),
                self.world.command_queue(id).len()
            );
        }
        for t in &self.tracked {
            if !matches!(t.kind, InstanceKind::Creature(_)) {
                continue;
            }
            let (id, p) = (t.object, at(&self.world, t.object));
            let dead = self.world.is_dead(id);
            let queue = self.world.command_queue(id).len();
            // Every tracked creature, with its hostility to the hero, combat state and command head: a creature
            // that does not engage (Branka, Slot_12) is then visible without a distance filter.
            let head = self
                .world
                .current_command(id)
                .map(|c| format!("{:?}", c.borrow().body));
            println!(
                "[combat]   {id:?} {:.1},{:.1} dead={dead} queue={queue} hostile={} combat={} head {head:?}",
                p[0],
                p[1],
                self.world.is_hostile_to(self.hero, id),
                self.world.is_in_combat(id),
            );
        }
    }

    /// Pass 399 (`DAO_ROSTER_LOG`): one line per creature of the area, the followers and the spawned ones, with its
    /// blueprint resref and tag, so the census can map an object id to its side (hero, companion, knight, militia,
    /// undead). Reads only the object's own fields, the hostility and the command head (no creature is loaded).
    pub(super) fn roster_log(&mut self) {
        let mut seen = std::collections::HashSet::new();
        let mut ids = Vec::new();
        for id in self
            .world
            .area_instances()
            .into_iter()
            .chain(self.world.spawned_creatures_in_area())
            .chain(self.world.followers())
        {
            if seen.insert(id) {
                ids.push(id);
            }
        }
        for id in ids {
            let Some(o) = self.world.object(id) else {
                continue;
            };
            if o.object_type & dragonage::world::object_type::CREATURE == 0 {
                continue;
            }
            let (resref, tag, p) = (o.resref.clone(), o.tag.clone(), o.position);
            let (active, statue) = (o.active, o.static_creature);
            let hostile = self.world.is_hostile_to(self.hero, id);
            let head = self
                .world
                .current_command(id)
                .map(|c| format!("{:?}", c.borrow().body));
            println!(
                "[roster] t={:.1} {id:?} {resref} tag {tag} {:.1},{:.1} dead={} active={active} static={statue} combat={} hostile={hostile} queue={} head {head:?}",
                self.world.now().as_secs_f32(),
                p[0],
                p[1],
                self.world.is_dead(id),
                self.world.is_in_combat(id),
                self.world.command_queue(id).len(),
            );
        }
    }

    /// Keep the selected members swinging at the clicked hostile until it dies.
    pub(super) fn keep_attacking(&mut self) {
        let Some(target) = self.attacking else { return };
        let lead = self.lead();
        // The order ends with the target; the party's own fighting back goes on from there (or the scripted
        // order's next creature)
        if !self.world.creature_can_be_targeted(target)
            || !self.world.is_hostile_to(lead, target)
        {
            self.attacking = None;
            if let Some(prefix) = self.attack_prefix.clone() {
                // The chain takes only the next creature in reach: a far one would walk the hero across the map,
                // under the fire of the ones he left (round 98). Nothing in reach ends the chain.
                match self.nearest_hostile_tagged(&prefix, true, Some(CHAIN_REACH)) {
                    Some(next) => {
                        self.attack_hostile(next);
                    }
                    None => self.attack_prefix = None,
                }
            }
            return;
        }
        // An order whose approach failed (no route to the target) ends here: ordering it again would only repeat the
        // same walk, and the walk's door and replan counts start over each time.
        for member in self.world.selected_members() {
            if self.world.command_queue(member).is_empty()
                && self.world.last_attack_failed(member, target)
            {
                self.attacking = None;
                self.attack_prefix = None;
                return;
            }
        }
        for member in self.world.selected_members() {
            if self.world.command_queue(member).is_empty() {
                let attack = new_command(CommandType::Attack, Body::Attack { target });
                self.world.add_command(member, &attack, true, false, None);
            }
        }
    }

    /// Start `acting` for `who`, unless it has just died: a death plays on and holds.
    pub(super) fn act(&mut self, who: ObjectId, mut acting: Acting) {
        let now = self.elapsed;
        if let Some(old) = self.acting.get(&who) {
            if old.hold {
                return;
            }
            if old.saved_loop && !acting.dying {
                if let Some(object) = self.world.object_mut(who) {
                    object.looping_animation = None;
                }
            }
            // The state it replaces fades out from the pose it has now
            acting.from = old.at(now).map(|(clip, time, weight)| Replaced {
                clip,
                time,
                weight,
                since: now,
                dialogue: old.dialogue,
            });
        }
        self.acting.insert(who, acting);
    }

    /// The clip of `found` as a state that fits `seconds` (a clip longer than the time it has is
    /// sped up; guess: the engine scales a swing to its scripted duration).
    pub(super) fn fitted(found: &Found, seconds: f32) -> (Arc<AnimData>, f32) {
        let speed = if seconds > 0.0 && found.clip.duration > seconds {
            (found.clip.duration / seconds).min(2.5)
        } else {
            1.0
        };
        (Arc::clone(&found.clip), speed)
    }

    /// Animate the combat moments the world queued: swings, hits, blocks, deaths and casts.
    pub(super) fn animate_combat(&mut self) {
        let now = self.elapsed;
        for event in self.world.take_anim_events() {
            self.vfx.event(&event);
            let who = combat_anim::target_of(&event);
            // Restored effects and expiring disables can arrive after a death. Neither a held
            // combat pose nor a recovery animation may replace the corpse's death loop.
            if self.world.is_dead(who)
                && matches!(event, AnimEvent::Disabled { .. } | AnimEvent::Recovered { .. } | AnimEvent::Knockback { .. })
            {
                continue;
            }
            let Some(ti) = self.tracked.iter().position(|t| t.object == who) else {
                continue;
            };
            if self.tracked[ti].poses.is_empty() {
                continue;
            }
            let trees = self.tracked[ti].trees.clone();
            match event {
                AnimEvent::Attack {
                    target,
                    duration,
                    miss,
                    ..
                } => {
                    self.sounds.swing(who, target);
                    let projectile = self.world.attack_projectile(who);
                    let flight = projectile.as_ref().map_or(0., |(_, speed)| {
                        let distance = match (self.world.object(who), self.world.object(target)) {
                            (Some(a), Some(t)) => {
                                (t.position[0] - a.position[0]).hypot(t.position[1] - a.position[1])
                            }
                            _ => 10.0,
                        };
                        distance / speed.max(1.0)
                    });
                    if let Some(shot) = self.anim.ranged_attack(&trees, duration, flight) {
                        // Scripted practice need not enter combat. The attack owns
                        // the hand attachment through release, including a pending swap.
                        self.tracked[ti].swap = None;
                        self.tracked[ti].drawn = true;
                        if let Some((model, _)) = projectile {
                            let length = flight.max(0.05).min(duration - shot.release);
                            self.world
                                .set_swing_blow(who, duration, shot.release + length);
                            let arrow = (trees.weapon.as_deref() == Some("bow"))
                                .then(|| crate::vfx_play::Arrow::new(now, shot.pickup, shot.release));
                            self.vfx.shot(model, who, target, shot.release, length, arrow);
                        }
                        let mut acting = Acting::new(now, shot.segments);
                        acting.weapon_swing = true;
                        if trees.weapon.as_deref() == Some("bow") {
                            acting.bow_string_release = Some(shot.release);
                        }
                        self.act(who, acting);
                        continue;
                    }
                    self.draw_weapons(ti, true);
                    // The blow lands on the clip's strike event (audit-combat 2): the clip starts at once, at its own speed
                    // (faster when the strike is later than the swing's time), and the rules are told when the strike falls
                    let found = self.anim.attack(who, &trees, miss);
                    let strike = found.as_ref().and_then(|f| self.anim.strike(f));
                    let (speed, lands) =
                        combat_anim::strike_schedule(duration, strike.unwrap_or(0.0));
                    if strike.is_some() {
                        self.world.set_swing_blow(who, duration, lands);
                    }
                    // A modded projectile with no fire state still uses the swing timing.
                    if let Some((model, _)) = projectile {
                        let length = flight.clamp(0.05, lands.max(0.05));
                        self.vfx.shot(model, who, target, (lands - length).max(0.), length, None);
                    }
                    if let Some(found) = found {
                        self.say(who, &found);
                        let speed = if strike.is_some() {
                            speed
                        } else {
                            Play::fitted(&found, duration).1
                        };
                        if std::env::var_os("DAO_ANIM_LOG").is_some() {
                            self.log(format_args!(
                                "t={now:.2} swing of {who:?}: the strike at {:.2}s of the clip, the hit at {lands:.2}s of {duration:.2}s, speed {speed:.2}",
                                strike.unwrap_or(0.0)
                            ));
                        }
                        let segment = (Arc::clone(&found.clip), speed);
                        let mut acting = Acting::new(now, vec![segment]);
                        acting.weapon_swing = true;
                        if trees.weapon.as_deref() == Some("bow") {
                            acting.bow_string_release = strike.map(|time| time / speed);
                        }
                        self.act(who, acting);
                    }
                }
                AnimEvent::Hurt { heavy, .. } => {
                    self.impact_sound(who);
                    if let Some(found) = self.anim.hurt(&trees, heavy) {
                        self.say(who, &found);
                        self.act(who, Acting::new(now, vec![(found.clip, 1.0)]));
                    }
                }
                AnimEvent::Evade { .. } => {
                    if let Some(found) = self.anim.evade(who, &trees) {
                        self.say(who, &found);
                        self.act(who, Acting::new(now, vec![(found.clip, 1.0)]));
                    }
                }
                AnimEvent::DeathBlow {
                    attacker,
                    animation,
                    ..
                } => {
                    // The attacker's cast and the victim's reaction and final corpse pose.
                    let attacker_trees = self
                        .tracked
                        .iter()
                        .find(|t| t.object == attacker)
                        .map(|t| t.trees.clone());
                    let (cast, react, looping) = if let Some(animation) = animation {
                        (
                            attacker_trees
                                .and_then(|at| self.anim.find_body_state(&at, animation.cast)),
                            self.anim.find_body_state(&trees, animation.reaction),
                            self.anim.find_body_state(&trees, animation.looping as i32),
                        )
                    } else {
                        let (cast, react) = attacker_trees
                            .and_then(|at| self.anim.deathblow(attacker, &at, &trees))
                            .unwrap_or_default();
                        (cast, react, None)
                    };
                    if let Some(cast) = cast {
                        self.say(attacker, &cast);
                        self.act(
                            attacker,
                            Acting::new(now, vec![(Arc::clone(&cast.clip), 1.0)]),
                        );
                    }
                    match react {
                        Some(react) => {
                            self.say(who, &react);
                            let mut acting = Acting::new(now, vec![(react.clip, 1.0)]);
                            acting.after = looping.map(|found| found.clip);
                            acting.hold = true;
                            acting.dying = animation.is_some();
                            self.acting.insert(who, acting);
                        }
                        None => {
                            if let Some((die, looped)) = self.anim.death(who, &trees) {
                                self.say(who, &die);
                                let mut acting = Acting::new(now, vec![(die.clip, 1.0)]);
                                acting.after = looped.map(|l| l.clip);
                                acting.hold = true;
                                acting.dying = true;
                                self.acting.insert(who, acting);
                            }
                        }
                    }
                    self.log(format_args!("{who:?} dies to a deathblow of {attacker:?}"));
                }
                AnimEvent::Disabled {
                    kind, animation, ..
                } => {
                    if kind == dragonage::rules::effects::SIMULATE_DEATH {
                        let die = self.anim.find_body_state(&trees, animation)
                            .or_else(|| self.anim.find_body(&trees, &["die"]));
                        if let Some(die) = die {
                            let rest = self.anim.in_tree(&die.tree, "dieloop").map(|found| found.clip);
                            self.acting.insert(who, super::anim::dead_on_load_acting(now, die.clip, rest));
                        }
                        continue;
                    }
                    if let Some((first, looped)) = self.anim.disabled(
                        &trees,
                        kind,
                        animation,
                        self.world.effect_pose_animation(kind),
                    ) {
                        self.say(who, &first);
                        let mut acting = Acting::new(now, vec![(first.clip, 1.0)]);
                        acting.hold = looped.is_none();
                        acting.after = looped.map(|l| l.clip);
                        self.acting.insert(who, acting);
                    }
                    self.log(format_args!("{who:?} is held by effect {kind}"));
                }
                AnimEvent::Knockback { .. } => {
                    if let Some(found) = self.anim.knockback(&trees) {
                        self.say(who, &found);
                        self.act(who, Acting::new(now, vec![(found.clip, 1.0)]));
                    }
                    self.log(format_args!("{who:?} is thrown back"));
                }
                AnimEvent::Recovered { kind, .. } => {
                    if kind == dragonage::rules::effects::SIMULATE_DEATH {
                        // The world drives and times the dying pose's get-up clip independently.
                        self.acting.remove(&who);
                        continue;
                    }
                    match self.anim.recovered(&trees, kind) {
                        Some(up) => {
                            self.say(who, &up);
                            self.act(who, Acting::new(now, vec![(up.clip, 1.0)]));
                        }
                        None => {
                            self.acting.remove(&who);
                        }
                    }
                    self.log(format_args!("{who:?} is free of effect {kind}"));
                }
                AnimEvent::Death { .. } => {
                    if let Some((die, looped)) = self.anim.death(who, &trees) {
                        self.say(who, &die);
                        let mut acting = Acting::new(now, vec![(die.clip, 1.0)]);
                        acting.after = looped.map(|l| l.clip);
                        acting.hold = true;
                        acting.dying = true;
                        self.acting.insert(who, acting);
                    }
                    self.log(format_args!("{who:?} dies"));
                }
                AnimEvent::CastImpact { .. } => {}
                AnimEvent::Cast {
                    conjure,
                    cast,
                    conjure_time,
                    ..
                } => {
                    self.draw_weapons(ti, true);
                    let mut segments = Vec::new();
                    if let Some(found) = self.anim.cast_clip(&trees, conjure) {
                        self.say(who, &found);
                        if found.clip.duration > 0.0 && conjure_time > 0.0 {
                            let speed = found.clip.duration / conjure_time;
                            segments.push((found.clip, speed));
                        }
                    }
                    for found in self.anim.cast_sequence(&trees, cast) {
                        self.say(who, &found);
                        segments.push((found.clip, 1.0));
                    }
                    if !segments.is_empty() {
                        self.act(who, Acting::new(now, segments));
                    }
                }
            }
        }
        // Stances: a creature in combat stands ready with its weapons out, and sheathes them when
        // the fight is over
        for ti in 0..self.tracked.len() {
            let tracked = &self.tracked[ti];
            if tracked.poses.is_empty()
                || matches!(
                    tracked.kind,
                    InstanceKind::Waypoint(_) | InstanceKind::Placeable(_)
                )
            {
                continue;
            }
            let object = tracked.object;
            let fighting = self.world.is_in_combat(object)
                && !self.world.is_dead(object)
                && !self.world.is_dialogue_participant(object);
            if fighting != tracked.ready_on {
                // The stance clip stays while it blends out (see `Play::update_stance`)
                if fighting {
                    let trees = tracked.trees.clone();
                    self.tracked[ti].ready = self.anim.ready_stance(&trees).map(|f| f.clip);
                }
                self.tracked[ti].ready_on = fighting;
            }
            // Timed cutscene tracks own the draw state directly. They use the authored body tracks
            // rather than queuing a second draw animation through the combat state machine.
            if self.world.cutscene_weapons(object).is_some() {
                continue;
            }
            let attacking = self
                .acting
                .get(&object)
                .is_some_and(|a| a.weapon_swing && !a.over(now));
            let drawn = fighting
                || attacking
                || (self.world.weapons_unsheathed(object) && !self.world.is_dead(object));
            self.draw_weapons(ti, drawn);
            if let Some((at, state)) = self.tracked[ti].swap {
                if now >= at {
                    self.tracked[ti].drawn = state;
                    self.tracked[ti].swap = None;
                }
            }
        }
        self.acting.retain(|_, a| !a.over(now));
    }

    /// The impact of the last swing at `victim`, played at the victim with the weapon of its
    /// attacker (the attacker's tree names the weapon style).
    pub(super) fn impact_sound(&mut self, victim: ObjectId) {
        let Some(attacker) = self.sounds.attacker_of(victim) else {
            return;
        };
        let trees = self
            .tracked
            .iter()
            .find(|t| t.object == attacker)
            .map(|t| t.trees.clone())
            .unwrap_or_default();
        // The row is the weapon's, or the attacker's `Sound_Unarmed` with none in hand; the column is what the blow
        // lands on, the victim's `Sound_Default_Armor`, or its worn chest's material column
        let style = anim_events::weapon_row(&trees);
        // An axe or a mace in the hand of a sword-tree wielder plays its own class's row (GUESSED, see
        // `Rules::weapon_sound_class`)
        let style = match (style, self.world.weapon_sound_class(attacker)) {
            ("Sword", Some(class)) => class,
            _ => style,
        };
        let weapon = anim_events::blow_row(
            style,
            self.world
                .creature_sounds(attacker)
                .map_or("", |s| s.unarmed.as_str()),
            self.world
                .creature_sounds(attacker)
                .is_some_and(|s| s.weapon_sounds_disabled),
        );
        // A worn chest piece asks for its own material's column (GUESSED, `Rules::chest_sound_column`) unless the
        // appearance's `Disabled_Armor_Sounds` is set (the skeletons, golems, animals: their default column plays)
        let victim_sounds = self.world.creature_sounds(victim);
        let column = victim_sounds
            .filter(|s| !s.armor_sounds_disabled)
            .and_then(|_| self.world.chest_sound_column(victim))
            .unwrap_or_else(|| victim_sounds.map_or("", |s| s.armor.as_str()));
        if let Some(hit) = self.sounds.hit(weapon, column, victim) {
            if std::env::var_os("DAO_ANIM_LOG").is_some() {
                self.log(format_args!(
                    "t={:.1} impact on {victim:?} from {attacker:?} ({weapon}): {hit:?}",
                    self.elapsed
                ));
            }
            self.world.push_sound_request(hit);
        }
    }

    /// Log the state a creature plays (`DAO_ANIM_LOG`).
    pub(super) fn say(&self, who: ObjectId, found: &Found) {
        if std::env::var_os("DAO_ANIM_LOG").is_some() {
            let tag = self
                .world
                .object(who)
                .map(|o| o.tag.clone())
                .unwrap_or_default();
            self.log(format_args!(
                "t={:.1} {tag} {who:?}: {} / {} ({} {:.2}s)",
                self.elapsed, found.tree, found.state, found.clip.name, found.clip.duration
            ));
        }
    }
}

#[cfg(test)]
mod autofight_tests {
    use super::*;

    #[test]
    fn autofight_orders_over_a_script_wait_as_a_click_does() {
        let wait = Body::Wait { seconds: 1.0 };
        let attack = Body::Attack {
            target: ObjectId(7),
        };
        // A queued idle wait: a click replaces it, so autofight may order.
        assert!(autofight_may_order(Some(&wait), false, false));
        // A fresh Attack is not replaced by autofight; an empty queue or a stale Attack is.
        assert!(!autofight_may_order(Some(&attack), false, false));
        assert!(autofight_may_order(Some(&attack), false, true));
        assert!(autofight_may_order(None, true, false));
    }

    /// Rule (pass 427): an Attack whose approach failed (no route: result -9, refused: -3) on a living target is
    /// dropped. Result 0 is not a finish of an Attack, so it does not count (the rule was tested with 0 before, and no
    /// failed approach was ever dropped).
    #[test]
    fn autofight_drops_a_target_whose_attack_failed_with_no_route() {
        let attack = Body::Attack {
            target: ObjectId(7),
        };
        // A finished Attack whose walk failed (-9), or that was refused (-3), on a living target: skip the target.
        assert_eq!(
            failed_attack_target(&attack, true, -9, true),
            Some(ObjectId(7))
        );
        assert_eq!(
            failed_attack_target(&attack, true, -3, true),
            Some(ObjectId(7))
        );
        // A won fight (result 1), a down hero (-8, not the target's fault), a dead target, a command still running, and
        // other commands are not.
        assert_eq!(failed_attack_target(&attack, true, 1, true), None);
        assert_eq!(failed_attack_target(&attack, true, -8, true), None);
        assert_eq!(failed_attack_target(&attack, true, -9, false), None);
        assert_eq!(failed_attack_target(&attack, false, -9, true), None);
        let wait = Body::Wait { seconds: 1.0 };
        assert_eq!(failed_attack_target(&wait, true, -9, true), None);
    }

    /// Rule (pass 427): a cast is progress on its target only when the target lost health or the hero closed in on it.
    /// A cast that changes neither (the Taig's loop: ability 617 each second, the target never reached) is no progress.
    #[test]
    fn a_cast_that_changes_nothing_on_its_target_is_no_progress() {
        let at = |fraction, gap| Measure { fraction, gap };
        let before = at(1.0, 20.0);
        assert!(
            ability_progress(true, before, at(0.8, 20.0)),
            "the target lost health"
        );
        assert!(
            ability_progress(true, before, at(1.0, 10.0)),
            "the hero closed in"
        );
        assert!(
            !ability_progress(true, before, at(1.0, 20.0)),
            "cast, nothing changed"
        );
        assert!(
            !ability_progress(true, before, at(1.0, 19.8)),
            "a step is not closing in"
        );
        assert!(
            !ability_progress(false, before, at(0.8, 10.0)),
            "a refused try is not a cast"
        );
    }

    /// Rule (pass 427): a try is resolved once its command is done, or when a new order has cleared it (neither done nor
    /// queued: no progress). A queued one is still running and waits.
    #[test]
    fn a_cleared_ability_try_is_no_progress() {
        assert_eq!(ability_try_outcome(false, true, 0), None, "still queued");
        assert_eq!(ability_try_outcome(true, false, 1), Some(1), "cast");
        assert_eq!(ability_try_outcome(true, false, 0), Some(0), "walk failed");
        assert_eq!(
            ability_try_outcome(false, false, 0),
            Some(0),
            "cleared by a new order"
        );
    }

    /// Rule (pass 427): an ability that ends without a cast (result 0: its walk to the reach failed; or a refusal) is
    /// not tried again at once. It is held for `ABILITY_HOLD` and tried after it; a cast (1) is the only progress.
    #[test]
    fn a_refused_ability_is_not_reissued_at_once() {
        assert!(ability_cast(1));
        assert!(!ability_cast(0), "no route for the walk to the reach");
        assert!(!ability_cast(-3), "refused");
        let target = ObjectId(67108961);
        let mut unready = Vec::new();
        let now = Duration::from_secs(10);
        assert!(!record_unready(&mut unready, 617, target, now));
        assert!(
            ability_held(&unready, 617, target, now + Duration::from_secs(1)),
            "not re-issued a second later"
        );
        assert!(
            !ability_held(&unready, 617, target, now + Duration::from_secs(4)),
            "tried again once the hold is over"
        );
        assert!(
            !ability_held(&unready, 617, ObjectId(7), now),
            "the hold is for this target"
        );
        assert!(
            !ability_held(&unready, 618, target, now),
            "the hold is for this ability"
        );
    }

    /// Rule (pass 427): a target that made no progress for `ABILITY_TRIES` tries is given up (the third try says so),
    /// and its entries leave the list, so autofight turns to another target.
    #[test]
    fn an_unreachable_target_is_given_up_after_its_tries() {
        let target = ObjectId(67108961);
        let mut unready = Vec::new();
        let mut now = Duration::from_secs(10);
        assert!(!record_unready(&mut unready, 617, target, now));
        now += ABILITY_HOLD;
        assert!(!record_unready(&mut unready, 617, target, now));
        now += ABILITY_HOLD;
        assert!(
            record_unready(&mut unready, 617, target, now),
            "the third try gives the target up"
        );
        assert!(unready.is_empty(), "its entries leave the list");
        // Another target starts its own count.
        assert!(!record_unready(&mut unready, 617, ObjectId(7), now));
    }

    /// Rule (pass 427): when the hero is idle, a target was given up and no foe is in reach, he closes in on the
    /// nearest foe within the leash of the party's centre; otherwise no order (a walk in hand is not interrupted).
    #[test]
    fn autofight_closes_in_on_the_nearest_foe_after_a_give_up() {
        let foes = [
            Foe {
                id: ObjectId(1),
                at: (11.0, 0.0),
                fraction: 1.0,
                ranged: false,
                threat: false,
            },
            Foe {
                id: ObjectId(2),
                at: (8.0, 0.0),
                fraction: 1.0,
                ranged: false,
                threat: false,
            },
            Foe {
                id: ObjectId(3),
                at: (200.0, 0.0),
                fraction: 1.0,
                ranged: false,
                threat: false,
            },
        ];
        let me = (0.0, 0.0);
        let centre = Some((0.0, 0.0));
        assert_eq!(
            close_in_target(true, true, &foes, me, centre, &[], &[]),
            Some(ObjectId(2)),
            "the nearest foe within the leash"
        );
        assert_eq!(
            close_in_target(false, true, &foes, me, centre, &[], &[]),
            None,
            "a walk in hand is not interrupted"
        );
        assert_eq!(
            close_in_target(true, false, &foes, me, centre, &[], &[]),
            None,
            "no target was given up"
        );
        assert_eq!(
            close_in_target(true, true, &foes, me, None, &[], &[]),
            None,
            "no party to lead the leash from"
        );
        // The pack the followers fight is 100 m from the centre but 2 m from a follower: the hero joins it.
        let far = [Foe {
            id: ObjectId(9),
            at: (100.0, 0.0),
            fraction: 1.0,
            ranged: false,
            threat: false,
        }];
        assert_eq!(
            close_in_target(true, true, &far, me, centre, &[], &[]),
            None
        );
        assert_eq!(
            close_in_target(true, true, &far, me, centre, &[(98.0, 0.0)], &[]),
            Some(ObjectId(9)),
            "within the leash of a follower"
        );
        // Nothing in leash, but a party member perceives the far one (it holds the combat mode on): walk up to it.
        assert_eq!(
            close_in_target(true, true, &far, me, centre, &[], &[ObjectId(9)]),
            Some(ObjectId(9)),
            "a perceived hostile that holds the mode"
        );
        assert_eq!(
            close_in_target(true, true, &far, me, centre, &[], &[ObjectId(5)]),
            None,
            "a hostile nobody perceives is left"
        );
    }

    #[test]
    fn autofight_targets_any_living_hostile_not_only_one_in_combat() {
        assert!(autofight_candidate(false, true));
        assert!(!autofight_candidate(true, true), "the dead are not targets");
        assert!(
            !autofight_candidate(false, false),
            "friends are not targets"
        );
    }

    /// Rule (pass 568): a static hostile left in combat does not hold `calm` (the Broodmother's chamber hurlock); a living
    /// active hostile in combat does.
    #[test]
    fn a_static_hostile_in_combat_does_not_hold_calm() {
        assert!(holds_calm(false, false, true, true));
        assert!(
            !holds_calm(false, true, true, true),
            "static: no part in the fight"
        );
        assert!(!holds_calm(true, false, true, true), "dead");
        assert!(!holds_calm(false, false, false, true), "not hostile");
        assert!(!holds_calm(false, false, true, false), "not in combat");
    }

    fn foe(id: u32, x: f32, y: f32, fraction: f32) -> Foe {
        Foe {
            id: ObjectId(id),
            at: (x, y),
            fraction,
            ranged: false,
            threat: false,
        }
    }

    /// Rule (pass 412): a drink below 55% of the maximum health, not at 55% or above (was 40%, which left the hero one
    /// blow from a poultice's cooldown in the fights of passes 393 and 398).
    #[test]
    fn autofight_drinks_below_fifty_five_percent() {
        assert!(heal_due(0.54));
        assert!(!heal_due(0.55));
        assert!(!heal_due(1.0));
    }

    /// Rule (pass 702): a follower drinks from the shared pool below 30% of his maximum, not at 30% or above, while the
    /// hero still drinks below 55% (pass 677's 55% for everyone drained the pool of the Lothering fight, 9 drinks for 2).
    #[test]
    fn a_follower_drinks_only_when_about_to_fall() {
        assert!(member_heal_due(0.29, 11));
        assert!(!member_heal_due(0.30, 11));
        assert!(!member_heal_due(0.54, 60));
        assert!(heal_due(0.54));
    }

    /// Rule (pass 713): a pool of more than 60 poultices (the endgame chain's 238) lets a follower drink at the hero's 55%.
    #[test]
    fn a_follower_drinks_early_from_a_rich_pool() {
        assert!(member_heal_due(0.54, 61));
        assert!(member_heal_due(0.50, 238));
        assert!(!member_heal_due(0.55, 238));
    }

    /// Rule (pass 702): a follower leaves the hero the last eight poultices of the pool.
    #[test]
    fn a_follower_leaves_the_hero_eight_poultices() {
        assert!(!member_may_drink(0));
        assert!(!member_may_drink(8));
        assert!(member_may_drink(9));
    }

    /// Rule (pass 412): the poultice is the strongest one when the hero is below 30%, else the weakest; a cooling one is
    /// passed over while another is ready, and when all cool the pick is made among all (a refused drink costs nothing).
    #[test]
    fn autofight_drinks_the_strongest_poultice_when_low_and_not_a_cooling_one() {
        let p = |id, tier, cooling| Poultice {
            item: ObjectId(id),
            tier,
            cooling,
        };
        let stock = [p(1, 101, false), p(2, 301, false), p(3, 401, true)];
        assert_eq!(
            poultice_pick(&stock, 0.20).map(|c| c.item),
            Some(ObjectId(2)),
            "below 30%: the strongest ready one, the 401 is cooling"
        );
        assert_eq!(
            poultice_pick(&stock, 0.45).map(|c| c.item),
            Some(ObjectId(1)),
            "above 30%: the weakest ready one"
        );
        let all_cooling = [p(1, 101, true), p(2, 401, true)];
        assert_eq!(
            poultice_pick(&all_cooling, 0.20).map(|c| c.item),
            Some(ObjectId(2)),
            "all cooling: the strongest is tried again (the refusal costs nothing)"
        );
        assert_eq!(poultice_pick(&[], 0.20), None);
        assert_eq!(poultice_tier("gen_im_qck_health_301"), 301);
        assert_eq!(poultice_tier("gen_im_qck_health_101"), 101);
        assert_eq!(poultice_tier("junk"), 0);
    }

    fn scene() -> TacticScene {
        TacticScene {
            fraction: 1.0,
            pool: 1.0,
            ranged: false,
            surrounded: 0,
            melee_on_hero: false,
            ranged_on_hero: false,
        }
    }

    /// Rule (pass 672): the hero's tactic rows are read by their base and parameter, as the `tacticsconditions` table gives
    /// them: Any is always true, a level parameter is "below -p percent" when negative and "at least p percent" when not,
    /// Surrounded counts the hostiles in melee, being attacked reads the type bits, and a base the harness cannot see is false.
    #[test]
    fn a_tactic_condition_reads_its_base_and_parameter() {
        let calm = scene();
        assert!(tactic_condition_holds(16, 0, &calm));
        assert!(
            tactic_condition_holds(2, 50, &calm),
            "HP at least 50 percent"
        );
        assert!(
            !tactic_condition_holds(2, -50, &calm),
            "HP below 50 percent"
        );
        let hurt = TacticScene {
            fraction: 0.4,
            ..calm
        };
        assert!(tactic_condition_holds(33, -50, &hurt));
        let dry = TacticScene { pool: 0.1, ..calm };
        assert!(tactic_condition_holds(34, -25, &dry));
        assert!(!tactic_condition_holds(31, 3, &calm));
        let pack = TacticScene {
            surrounded: 3,
            ..calm
        };
        assert!(tactic_condition_holds(31, 3, &pack));
        assert!(!tactic_condition_holds(31, 4, &pack));
        let melee = TacticScene {
            melee_on_hero: true,
            ..calm
        };
        assert!(tactic_condition_holds(22, 1, &melee));
        assert!(
            !tactic_condition_holds(22, 2, &melee),
            "ranged bit, no archer"
        );
        let archer = TacticScene {
            ranged: true,
            ..calm
        };
        assert!(tactic_condition_holds(36, 2, &archer));
        assert!(tactic_condition_holds(36, 5, &calm), "melee or magic");
        assert!(
            !tactic_condition_holds(12, 1, &calm),
            "a buff test is not read"
        );
    }

    /// Rule (pass 672): among foes of one rank the party puts its blows on the one with the least health within
    /// [`FOCUS_NEAR`] of the hero, and a farther foe comes after all of them.
    #[test]
    fn autofight_focuses_the_weakest_foe_near_the_hero() {
        let me = (0.0, 0.0);
        let foes = [
            foe(1, 1.0, 0.0, 0.9),
            foe(2, 4.0, 0.0, 0.3),
            foe(3, 20.0, 0.0, 0.05),
        ];
        assert_eq!(
            autofight_target(true, 30.0, me, &foes, None, None, Company::default()),
            Some(foes[1].id),
            "the wounded foe in reach, not the nearest and not the far one"
        );
        let far = [foe(3, 20.0, 0.0, 0.05), foe(4, 10.0, 0.0, 1.0)];
        assert_eq!(
            autofight_target(true, 30.0, me, &far, None, None, Company::default()),
            Some(far[1].id),
            "with none near, the nearest"
        );
    }

    /// Rule (pass 412): a caster or an archer (it fires at range or casts) is picked before a nearer melee foe.
    #[test]
    fn autofight_picks_a_caster_or_archer_before_the_nearest() {
        let me = (0.0, 0.0);
        let melee = foe(1, 2.0, 0.0, 0.9);
        let archer = Foe {
            ranged: true,
            ..foe(2, 10.0, 0.0, 0.9)
        };
        let foes = [melee, archer];
        // With CASTER_FIRST off (pass 412, after census) the nearest foe is picked, as before the rule.
        let pick = if CASTER_FIRST { 2 } else { 1 };
        assert_eq!(
            autofight_target(true, 30.0, me, &foes, None, None, Company::default()),
            Some(ObjectId(pick))
        );
        // A kept melee target loses to a caster in reach (CASTER_FIRST); with the rule off it is kept.
        let kept = if CASTER_FIRST { 2 } else { 1 };
        assert_eq!(
            autofight_target(
                true,
                30.0,
                me,
                &foes,
                Some(ObjectId(1)),
                None,
                Company::default()
            ),
            Some(ObjectId(kept))
        );
    }

    /// Rule (pass 412): the foe in melee with the weakest party member is picked before the nearest other one.
    #[test]
    fn autofight_picks_the_attacker_of_the_weakest_member_before_the_nearest() {
        let me = (0.0, 0.0);
        let near = foe(1, 2.0, 0.0, 0.9);
        let hitting_weak = Foe {
            threat: true,
            ..foe(2, 9.0, 0.0, 0.9)
        };
        let company = Company {
            centre: Some((0.0, 0.0)),
            weakest: Some((9.5, 0.0)),
            weakest_fraction: 0.2,
        };
        let foes = [near, hitting_weak];
        assert_eq!(
            autofight_target(true, 30.0, me, &foes, None, None, company),
            Some(ObjectId(2))
        );
        // Without a weakest member (no party to threaten) nobody is a threat: the nearest is picked.
        let no_threat = [near, foe(2, 9.0, 0.0, 0.9)];
        assert_eq!(
            autofight_target(true, 30.0, me, &no_threat, None, None, Company::default()),
            Some(ObjectId(1)),
            "without a weakest member the nearest is picked"
        );
    }

    /// Rule (pass 412): a foe more than [`LEASH`] from the party's centre is picked only when no foe nearer the party is
    /// in reach: the hero does not run ahead into a new group.
    #[test]
    fn autofight_does_not_run_ahead_of_the_party() {
        let me = (0.0, 0.0);
        let company = Company {
            centre: Some((0.0, 0.0)),
            weakest: Some((0.0, 0.0)),
            weakest_fraction: 1.0,
        };
        let far_archer = Foe {
            ranged: true,
            ..foe(1, 20.0, 0.0, 0.9)
        };
        let near_melee = foe(2, 8.0, 0.0, 0.9);
        assert_eq!(
            autofight_target(
                true,
                30.0,
                me,
                &[far_archer, near_melee],
                None,
                None,
                company
            ),
            Some(ObjectId(2)),
            "the foe near the party first, though the archer 20 m off is a caster"
        );
        assert_eq!(
            autofight_target(true, 30.0, me, &[far_archer], None, None, company),
            Some(ObjectId(1)),
            "with nothing nearer in reach the far one is picked"
        );
        let far_rank = if LEASH_ON {
            3
        } else if CASTER_FIRST {
            0
        } else {
            2
        };
        assert_eq!(target_rank(&far_archer, company), far_rank);
        assert_eq!(target_rank(&near_melee, company), 2);
    }

    /// Rule: flanked means two or more hostiles in melee, and the weakest of those is the one to hit.
    #[test]
    fn autofight_switches_to_the_weakest_of_the_hostiles_in_melee() {
        let one = [foe(1, 1.0, 0.0, 0.2)];
        assert_eq!(flank_target(&one), None, "one in melee is not a flank");
        let two = [foe(1, 1.0, 0.0, 0.9), foe(2, 0.0, 1.0, 0.3)];
        assert_eq!(flank_target(&two), Some(ObjectId(2)));
        // Melee is measured from the hero: a hostile 5 m away is not one of the two.
        let foes = [
            foe(1, 1.0, 0.0, 0.9),
            foe(2, 0.0, 1.0, 0.3),
            foe(3, 5.0, 0.0, 0.1),
        ];
        assert_eq!(adjacent_foes(&foes, (0.0, 0.0)).len(), 2);
    }

    /// Rule: a flanked hero switches target, even mid-attack, when his Attack is on a hostile out of melee; he keeps an
    /// Attack on one already in melee.
    #[test]
    fn autofight_flanked_switches_target_mid_attack_only_from_a_distant_one() {
        let me = (0.0, 0.0);
        let foes = [
            foe(1, 1.0, 0.0, 0.9),
            foe(2, 0.0, 1.0, 0.3),
            foe(3, 9.0, 0.0, 0.8),
        ];
        // Mid-attack on the distant hostile 3: switch to the weakest in melee (2).
        assert_eq!(
            autofight_target(
                false,
                30.0,
                me,
                &foes,
                None,
                Some(ObjectId(3)),
                Company::default()
            ),
            Some(ObjectId(2))
        );
        // Mid-attack on hostile 1 (in melee, not the weakest): keep it, no order.
        assert_eq!(
            autofight_target(
                false,
                30.0,
                me,
                &foes,
                None,
                Some(ObjectId(1)),
                Company::default()
            ),
            None
        );
        // Already on the weakest: nothing to order.
        assert_eq!(
            autofight_target(
                false,
                30.0,
                me,
                &foes,
                None,
                Some(ObjectId(2)),
                Company::default()
            ),
            None
        );
        // Not flanked (only one in melee): no switch mid-attack.
        let single = [foe(1, 1.0, 0.0, 0.9), foe(3, 9.0, 0.0, 0.8)];
        assert_eq!(
            autofight_target(
                false,
                30.0,
                me,
                &single,
                None,
                Some(ObjectId(3)),
                Company::default()
            ),
            None
        );
    }

    /// Rule: with no order due and no flank, the nearest hostile in reach, kept while it lives in reach.
    #[test]
    fn autofight_unflanked_takes_the_nearest_in_reach_and_keeps_it() {
        let me = (0.0, 0.0);
        let foes = [foe(1, 8.0, 0.0, 0.5), foe(2, 20.0, 0.0, 0.5)];
        assert_eq!(
            autofight_target(true, 30.0, me, &foes, None, None, Company::default()),
            Some(ObjectId(1))
        );
        assert_eq!(
            autofight_target(
                true,
                30.0,
                me,
                &foes,
                Some(ObjectId(2)),
                None,
                Company::default()
            ),
            Some(ObjectId(2)),
            "a kept target in reach is not dropped for a nearer one"
        );
        assert_eq!(
            autofight_target(false, 30.0, me, &foes, None, None, Company::default()),
            None
        );
    }

    /// Rule: a fall back when low, flanked by two or more, and no drink just made; the walk goes toward the party,
    /// six metres at most and never past its centre.
    #[test]
    fn autofight_falls_back_when_low_and_flanked_with_no_drink_coming() {
        assert!(retreat_due(0.30, 2, false));
        assert!(!retreat_due(0.30, 1, false), "one in melee is no flank");
        assert!(!retreat_due(0.50, 3, false), "healthy: no fall back");
        assert!(
            !retreat_due(0.30, 2, true),
            "a drink's heal is still coming"
        );

        assert_eq!(
            retreat_point((0.0, 0.0), (10.0, 0.0)),
            Some([6.0, 0.0]),
            "six metres toward a centre 10 m away"
        );
        let near = retreat_point((0.0, 0.0), (4.0, 3.0)).expect("a centre 5 m away");
        assert!(
            (near[0] - 4.0).abs() < 1e-4 && (near[1] - 3.0).abs() < 1e-4,
            "a centre 5 m away: the walk stops at the centre, not past it, got {near:?}"
        );
        assert_eq!(
            retreat_point((0.0, 0.0), (1.0, 1.0)),
            None,
            "the party is already here"
        );
    }

    /// Rule (pass 356): a drink starts the potion's 5 s cooldown, and the game refuses a drink until it ends. The next
    /// try must come within half a second of the cooldown's end, as a click on the ready potion would; the 3 s gap of
    /// pass 273 tried at 6 s and the hero died in the wait.
    #[test]
    fn a_refused_poultice_is_tried_again_as_its_cooldown_ends() {
        let cooldown_ends = Duration::from_secs(5);
        let mut last_try = Some(Duration::ZERO);
        let mut now = Duration::ZERO;
        let mut ready_try = None;
        while ready_try.is_none() && now < Duration::from_secs(10) {
            now += Duration::from_millis(100);
            if poultice_try_due(last_try, now) {
                last_try = Some(now);
                if now >= cooldown_ends {
                    ready_try = Some(now);
                }
            }
        }
        let ready_try = ready_try.expect("the potion is tried again");
        assert!(
            ready_try <= cooldown_ends + Duration::from_millis(500),
            "tried at {ready_try:?}, the cooldown ends at {cooldown_ends:?}"
        );
    }

    /// Rule (pass 412): a second drink waits for the first heal (about 1.3 s, see `POULTICE_HEAL_WINDOW`): the potion's
    /// cooldown starts only when a drink resolves, so a drink made a moment before is not yet a reason to refuse one.
    #[test]
    fn autofight_does_not_drink_again_while_the_first_heal_is_coming() {
        let drunk = Duration::from_secs(10);
        assert!(drink_in_flight(Some(drunk), Duration::from_millis(10_500)));
        assert!(!drink_in_flight(Some(drunk), Duration::from_secs(14)));
        assert!(!drink_in_flight(None, drunk));
    }

    /// Rule (pass 412): what an ability is aimed at, from its target and use types: a sustained mode is the hero's own,
    /// a hostile one goes to the foe he attacks, a friendly one (a heal, self or not) to the most hurt member.
    #[test]
    fn autofight_aims_each_quickslot_ability_by_its_target_type() {
        assert_eq!(aim_of(TARGET_SELF, USE_TOGGLE), Aim::Own);
        assert_eq!(aim_of(TARGET_HOSTILE, 4), Aim::Hostile);
        assert_eq!(aim_of(TARGET_HOSTILE | TARGET_SELF, 4), Aim::Own);
        assert_eq!(aim_of(TARGET_FRIENDLY | TARGET_SELF, 4), Aim::Friendly);
        assert_eq!(aim_of(TARGET_SELF, 4), Aim::Own);
        assert!(
            is_combat_ability(3044, 4),
            "an activated talent remains usable"
        );
        assert!(
            is_combat_ability(2002, USE_TOGGLE),
            "a sustained self-cast remains usable"
        );
        assert!(
            !is_combat_ability(3080, USE_PASSIVE),
            "Dwarven Resistance is passive"
        );
        assert!(
            !is_combat_ability(100071, 4),
            "POISON_MAKING, a crafting skill, is not used"
        );
    }

    /// Rule (pass 412): a quickslot ability is used when it is ready: not on its cooldown, a sustained mode not already
    /// on, and a heal only while a party member is below 60%.
    #[test]
    fn autofight_uses_a_ready_quickslot_ability_and_switches_a_mode_on_once() {
        let q = |aim, cooling, mode_on| Quick {
            ability: 9,
            aim,
            cooling,
            mode_on,
            cost: 0.0,
        };
        assert!(quick_usable(&q(Aim::Hostile, false, false), 1.0, 100.0));
        assert!(
            !quick_usable(&q(Aim::Hostile, true, false), 1.0, 100.0),
            "on cooldown: not tried"
        );
        assert!(
            quick_usable(&q(Aim::Own, false, false), 1.0, 100.0),
            "a mode that is off is switched on"
        );
        assert!(
            !quick_usable(&q(Aim::Own, false, true), 1.0, 100.0),
            "a mode that is on stays on"
        );
        assert!(
            !quick_usable(&q(Aim::Friendly, false, false), 0.9, 100.0),
            "nobody hurt: no heal"
        );
        assert!(
            quick_usable(&q(Aim::Friendly, false, false), 0.5, 100.0),
            "a member hurt: the heal goes"
        );
    }

    /// Pass 705: an ability the hero's pool cannot pay is not tried (the quickbar greys it out and the ability scripts refuse it
    /// with `SetCommandResult` -1); one it can pay, down to the last point, is.
    #[test]
    fn autofight_skips_an_ability_the_pool_cannot_pay() {
        let q = |cost| Quick {
            ability: 603,
            aim: Aim::Hostile,
            cooling: false,
            mode_on: false,
            cost,
        };
        assert!(!quick_usable(&q(30.0), 1.0, 12.0), "12 left, 30 asked");
        assert!(quick_usable(&q(30.0), 1.0, 30.0), "exactly enough");
        assert!(
            quick_usable(&q(0.0), 1.0, 0.0),
            "a free ability with an empty pool"
        );
    }
}

#[cfg(test)]
mod target_tests {
    use super::*;

    /// A next key moves to the next candidate and wraps; the first key picks the first candidate (a previous key the last).
    #[test]
    fn target_keys_cycle_and_wrap() {
        assert_eq!(cycle_index(3, None, 1), Some(0));
        assert_eq!(cycle_index(3, None, -1), Some(2));
        assert_eq!(cycle_index(3, Some(0), 1), Some(1));
        assert_eq!(cycle_index(3, Some(2), 1), Some(0));
        assert_eq!(cycle_index(3, Some(0), -1), Some(2));
        assert_eq!(cycle_index(0, None, 1), None);
    }
}
