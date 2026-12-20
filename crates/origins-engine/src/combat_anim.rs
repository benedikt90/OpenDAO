//! The animation states of combat, looked up in the install's animation trees.
//!
//! Dragon Age animates a creature from a tree of states (`.anb`, GFF4): a state names an ani. A
//! humanoid has the exploration tree (`humanoid.anb`: `pause` is its idle, `hvyDam`, `die` and
//! `dieloop` are there too), the combat tree of its appearance (`combat_humanoid.anb`: the
//! unarmed attacks `attk_v1..6`, `miss_v1..4`, the spell states `ua_*`, the talents), and the tree
//! of its weapon style on top of those (`ow`, `ws`, `tw`, `dw`, `bow`, `cbow`, `staff`), which
//! has the armed `attk_v*`, `evade_v*`, `die*`, `enter`/`exit` (draw and sheathe) and the ready
//! stance `pause`. A state is looked up in the weapon tree first, then the combat tree, then the
//! exploration tree and its overlay.
//!
//! Verified from the data: the state names above and the ani each maps to (dumps of the trees),
//! `anim_combat.gda` and `anim_base.gda` (ids to state names; `abi_base` `ConjureAnim` and
//! `CastAnim` hold those ids). Inferred: which tree a style uses (see
//! [`crate::creature_model::weapon_tree`]), the variant choice, the animation speed, the heavy
//! hit threshold and the draw and sheathe moments.

use dragonage::det::HashMap;
use std::sync::Arc;

use aurora::filetype;
use aurora::gff4::Gff4;
use aurora::resman::ResMan;
use dragonage::animation::AnimEvent;
use nwscript::ObjectId;
use render::anim_dragonage::AnimData;
use viewer::assets;

use crate::area_scene::Sheets;
use crate::creature_model::{anb_states, CreatureTrees};

/// A clip of one state, with the state it came from.
#[derive(Clone)]
pub struct Found {
    pub clip: Arc<AnimData>,
    /// The ani file the clip was read from (`mh_c.sw_atk_v4.ani`).
    pub ani: String,
    pub state: String,
    pub tree: String,
}

/// The `.evt` event list of a clip (`kGFF4AnimationEventList`), its entries' time
/// (`kGFF4AnimationEventTime`, seconds) and id (`kGFF4AnimationEventID`).
const EVT_LIST: u32 = 4020;
const EVT_TIME: u32 = 4016;
const EVT_ID: u32 = 4017;
/// The event id of a weapon's strike in the attack clips (`mh_c.sw_atk_v1..7.evt`): one event per
/// swing, at 0.7 to 1.2 s, where the other events are footfalls, scuffs and weapon sounds. Inferred
/// from the data (one per clip, mid swing), not from the engine.
const STRIKE_EVENT: i64 = 1;
/// Event on the fire state of bow, crossbow and staff attacks.
const RELEASE_EVENT: i64 = 10;
/// The draw hand takes the projectile during the aim clip.
const PICKUP_EVENT: i64 = 9;
/// The fastest a swing's clip is played when its strike comes after the swing's time.
const MAX_STRIKE_SPEED: f32 = 2.5;

/// The attack variants a swing picks from, by the attacker's wield (see [`wield_of`]). The
/// `nosynccombatanims` rows name them: a one-handed swing is `attk_v1..3` (`WeaponWield` 1, with
/// `miss_v1..2`), a dual-wield swing `attk_v4..6` (`WeaponWield` 2, with `miss_v3..4`). Each set
/// names three different clips in the one-handed and dual-wield trees, so the sets are the
/// variants the game plays. No row names a two-handed swing, so it keeps all six. Inferred from
/// the table's column; the engine's choice between the rows is not decoded.
pub fn attack_variants(wield: Option<i32>) -> &'static [u32] {
    match wield {
        Some(1) => &[1, 2, 3],
        Some(2) => &[4, 5, 6],
        _ => &[1, 2, 3, 4, 5, 6],
    }
}

/// The miss variants by wield (see [`attack_variants`]): `miss_v1..2` one-handed, `miss_v3..4`
/// dual, all four otherwise.
pub fn miss_variants(wield: Option<i32>) -> &'static [u32] {
    match wield {
        Some(1) => &[1, 2],
        Some(2) => &[3, 4],
        _ => &[1, 2, 3, 4],
    }
}

/// The state names of one swing: the variant `set[v]` first, then the rest of the set in order,
/// then every other variant of `prefix` up to `count` (a fallback when the tree has none of the
/// set).
pub fn variant_states(prefix: &str, set: &[u32], v: usize, count: u32) -> Vec<String> {
    let n = set.len();
    let mut states: Vec<String> = (0..n)
        .map(|i| format!("{prefix}{}", set[(v + i) % n]))
        .collect();
    states.extend((1..=count).map(|k| format!("{prefix}{k}")));
    states
}

/// How a swing's clip plays so that its strike event is when the blow lands (audit-combat 2: the exe resolves the blow
/// on the strike event, not at the end of the swing's time `duration`). Returns the clip's speed and the seconds after
/// the swing's start at which the blow lands. A strike inside the swing plays at the clip's own speed and lands at the
/// strike; a strike after the swing's time is played faster (capped), so it lands at the end.
pub fn strike_schedule(duration: f32, strike: f32) -> (f32, f32) {
    if duration <= 0.0 || strike <= 0.0 {
        return (1.0, duration.max(0.0));
    }
    if strike <= duration {
        (1.0, strike)
    } else {
        ((strike / duration).min(MAX_STRIKE_SPEED), duration)
    }
}

/// The strike time of an attack clip: the time of its first strike event, from the clip's `.evt`
/// file. None if the clip has no such event.
pub fn strike_time(rm: &ResMan, ani: &str) -> Option<f32> {
    event_time(rm, ani, STRIKE_EVENT)
}

fn event_time(rm: &ResMan, ani: &str, event: i64) -> Option<f32> {
    let evt = filetype::from_extension("evt")?;
    let name = ani.strip_suffix(".ani").unwrap_or(ani);
    let bytes = rm.get(name, evt).ok()?;
    let gff = Gff4::parse(bytes).ok()?;
    let entries = gff.top_level().get_struct_list(EVT_LIST).ok()??;
    entries
        .into_iter()
        .flatten()
        .filter(|e| e.get_sint(EVT_ID).ok().flatten() == Some(event))
        .filter_map(|e| e.get_f32(EVT_TIME).ok().flatten())
        .reduce(f32::min)
}

/// Contact events in a locomotion clip. Humanoid walk and run EVT files use event 14
/// at each foot plant; absent files leave the caller's distance fallback in place.
pub fn foot_contacts(rm: &ResMan, ani: &str) -> Vec<f32> {
    let Some(evt) = filetype::from_extension("evt") else { return Vec::new() };
    let name = ani.strip_suffix(".ani").unwrap_or(ani);
    let Ok(bytes) = rm.get(name, evt) else { return Vec::new() };
    let Ok(gff) = Gff4::parse(bytes) else { return Vec::new() };
    let Ok(Some(entries)) = gff.top_level().get_struct_list(EVT_LIST) else { return Vec::new() };
    entries.into_iter().flatten()
        .filter(|e| e.get_sint(EVT_ID).ok().flatten() == Some(14))
        .filter_map(|e| e.get_f32(EVT_TIME).ok().flatten())
        .filter(|t| t.is_finite() && *t >= 0.0)
        .collect()
}

/// Authored continuation of a creature animation (anim_base.gda).
struct AnimationRow {
    transition: i32,
    replacement: i32,
    loops: bool,
}

/// Clips up to the next idle, with an optional final looping pose.
#[derive(Default)]
pub struct DialogueGesture {
    pub clips: Vec<Arc<AnimData>>,
    pub looping: Option<Arc<AnimData>>,
}

pub struct Shot {
    pub segments: Vec<(Arc<AnimData>, f32)>,
    pub pickup: f32,
    pub release: f32,
}

/// The trees and clips read so far.
pub struct Library {
    rm: Arc<ResMan>,
    trees: HashMap<String, Option<HashMap<String, String>>>,
    clips: HashMap<String, Option<Arc<AnimData>>>,
    /// The strike time of each attack clip, by ani name (see [`strike_time`]).
    strikes: HashMap<String, Option<f32>>,
    releases: HashMap<String, Option<f32>>,
    pickups: HashMap<String, Option<f32>>,
    /// `AnimName` of each row of `anim_base` by id (lower case).
    names: HashMap<i32, String>,
    rows: HashMap<i32, AnimationRow>,
    /// How many swings each creature has made, which picks the variant.
    swings: HashMap<ObjectId, u32>,
    /// The deathblow rows of `syncdeathanimations` for humanoid victims: the weapon wield type,
    /// the attacker's `CastAnim` and the victim's `React` (anim_base ids).
    deathblows: Vec<(i32, i32, i32)>,
}

impl Library {
    pub fn new(rm: Arc<ResMan>) -> Library {
        let mut sheets = Sheets::new(&rm);
        let mut names = HashMap::default();
        let mut rows = HashMap::default();
        for sheet in ["anim_base", "anim_combat"] {
            let Some(table) = sheets.named(sheet) else {
                continue;
            };
            for row in (0..table.row_count()).filter_map(|i| table.row(i)) {
                let name = row.string("AnimName");
                if !name.is_empty() && name != "****" {
                    let id = row.int("ID");
                    names.insert(id, name.to_ascii_lowercase());
                    rows.insert(
                        id,
                        AnimationRow {
                            transition: row.int("TransitionTo"),
                            replacement: row.int("Replacement"),
                            loops: row.int("Type") & 1 != 0,
                        },
                    );
                }
            }
        }
        let mut deathblows = Vec::new();
        if let Some(table) = sheets.named("syncdeathanimations") {
            for row in (0..table.row_count()).filter_map(|i| table.row(i)) {
                // The humanoid rows: a humanoid victim (Appearance 0), not a piercing death
                if row.int("Appearance") == 0 && row.int("PiercingType") == 0 {
                    deathblows.push((
                        row.int("WeaponWield"),
                        row.int("CastAnim"),
                        row.int("React"),
                    ));
                }
            }
        }
        drop(sheets);
        Library {
            rm,
            trees: HashMap::default(),
            clips: HashMap::default(),
            strikes: HashMap::default(),
            releases: HashMap::default(),
            pickups: HashMap::default(),
            names,
            rows,
            swings: HashMap::default(),
            deathblows,
        }
    }

    /// A spoken line sets a creature state directly (0x6aa7e0). A missing state uses its
    /// Replacement (0x69b53f); a one-shot advances through TransitionTo, while a looping state
    /// continues until another state is set. State 1 returns control to the creature's idle.
    pub fn dialogue_gesture(&mut self, trees: &CreatureTrees, mut id: i32) -> DialogueGesture {
        let mut gesture = DialogueGesture::default();
        let mut seen = Vec::new();
        while id > 1 && !seen.contains(&id) {
            seen.push(id);
            let Some(row) = self.rows.get(&id) else { break };
            let (next, loops, replacement) = (row.transition, row.loops, row.replacement);
            let Some(state) = self.names.get(&id).cloned() else {
                break;
            };
            let Some(found) = self.find_body(trees, &[&state]) else {
                id = replacement;
                continue;
            };
            if loops {
                gesture.looping = Some(found.clip);
                break;
            }
            gesture.clips.push(found.clip);
            id = next;
        }
        gesture
    }

    /// The strike time of the clip `found` (see [`strike_time`]), read once per ani.
    pub fn strike(&mut self, found: &Found) -> Option<f32> {
        if !self.strikes.contains_key(&found.ani) {
            let at = strike_time(&self.rm, &found.ani);
            self.strikes.insert(found.ani.clone(), at);
        }
        self.strikes.get(&found.ani).copied().flatten()
    }

    /// The state name of the animation id `id` (a row of `anim_base`, such as the
    /// `ConjureAnim` of an ability).
    pub fn state_of_id(&self, id: i32) -> Option<&str> {
        self.names.get(&id).map(String::as_str)
    }

    /// The authored body clip for an explicit animation row.
    pub fn find_body_state(&mut self, trees: &CreatureTrees, id: i32) -> Option<Found> {
        let state = self.state_of_id(id)?.to_owned();
        self.find_body(trees, &[&state])
    }

    fn clip_named(&mut self, ani: &str) -> Option<Arc<AnimData>> {
        let rm = &self.rm;
        self.clips
            .entry(ani.to_ascii_lowercase())
            .or_insert_with(|| assets::load_anim(rm, ani).ok().map(Arc::new))
            .clone()
    }

    /// The clip of `state` in `tree`, if the tree has the state and its ani loads.
    pub fn in_tree(&mut self, tree: &str, state: &str) -> Option<Found> {
        let key = tree.to_ascii_lowercase();
        if !self.trees.contains_key(&key) {
            let states = anb_states(&self.rm, &key);
            self.trees.insert(key.clone(), states);
        }
        let ani = self
            .trees
            .get(&key)?
            .as_ref()?
            .get(&state.to_ascii_lowercase())?;
        let ani = ani.clone();
        let clip = self.clip_named(&ani)?;
        Some(Found {
            clip,
            ani,
            state: state.to_owned(),
            tree: key,
        })
    }

    /// The first of `states` found in the creature's trees, looked up tree by tree in their order.
    pub fn find(&mut self, trees: &CreatureTrees, states: &[&str]) -> Option<Found> {
        for tree in trees.lookup_order() {
            for state in states {
                if let Some(found) = self.in_tree(tree, state) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// The first of `states` found in the creature's body trees (its `ModelTree` and `CombatModelTree`), then its
    /// weapon style and overlay. A death is the body's: a dragon's `die` is in its own tree, while a weapon tree's
    /// `die` is a humanoid's (its skeleton does not fit the dragon).
    pub fn find_body(&mut self, trees: &CreatureTrees, states: &[&str]) -> Option<Found> {
        for tree in [&trees.explore, &trees.combat, &trees.weapon, &trees.overlay]
            .into_iter()
            .flatten()
        {
            for state in states {
                if let Some(found) = self.in_tree(tree, state) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// The same, in only the weapon tree and the combat tree (the states that are not an
    /// exploration pose).
    pub fn find_combat(&mut self, trees: &CreatureTrees, states: &[&str]) -> Option<Found> {
        for tree in [&trees.weapon, &trees.combat].into_iter().flatten() {
            for state in states {
                if let Some(found) = self.in_tree(tree, state) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// The ready stance: the `pause` of the weapon tree, else of the combat tree.
    pub fn ready_stance(&mut self, trees: &CreatureTrees) -> Option<Found> {
        self.find_combat(trees, &["pause"])
    }

    /// The next variant number (0-based) for `who`, cycling through `count`.
    fn variant(&mut self, who: ObjectId, count: u32) -> u32 {
        let n = self.swings.entry(who).or_insert(0);
        let v = *n % count;
        *n += 1;
        v
    }

    /// The deathblow of `attacker` on a humanoid victim: the attacker's `CastAnim` and the victim's
    /// `React` clips. The row is the one of `syncdeathanimations` for the attacker's weapon wield
    /// (see [`wield_of`]), its variant picked by the attacker's swings. None if the weapon has no
    /// deathblow row (the victim then dies as usual).
    pub fn deathblow(
        &mut self,
        attacker: ObjectId,
        attacker_trees: &CreatureTrees,
        victim_trees: &CreatureTrees,
    ) -> Option<(Option<Found>, Option<Found>)> {
        let wield = wield_of(attacker_trees)?;
        let rows: Vec<(i32, i32)> = self
            .deathblows
            .iter()
            .filter(|row| row.0 == wield)
            .map(|row| (row.1, row.2))
            .collect();
        if rows.is_empty() {
            return None;
        }
        let (cast, react) = rows[self.variant(attacker, rows.len() as u32) as usize];
        let cast = self
            .state_of_id(cast)
            .map(str::to_owned)
            .and_then(|state| self.find(attacker_trees, &[state.as_str()]));
        let react = self
            .state_of_id(react)
            .map(str::to_owned)
            .and_then(|state| self.find(victim_trees, &[state.as_str()]));
        Some((cast, react))
    }

    /// The states for a swing, the variant `v` first and then the others in order, from `prefix`
    /// (`attk_v` or `miss_v`) with `count` variants.
    fn variants(prefix: &str, v: u32, count: u32) -> Vec<String> {
        (0..count)
            .map(|i| format!("{prefix}{}", (v + i) % count + 1))
            .collect()
    }

    /// A ranged tree authors aim and fire separately. A miss uses the same
    /// release as a hit. Never ask the unarmed fallback for a ranged swing.
    pub fn ranged_attack(
        &mut self,
        trees: &CreatureTrees,
        duration: f32,
        flight: f32,
    ) -> Option<Shot> {
        let tree = trees.weapon.as_deref()?;
        let fire = self.in_tree(tree, "fire")?;
        let aim = self.in_tree(tree, "aim")
            .filter(|a| a.clip.duration.is_finite() && a.clip.duration > 0.);
        let withdraw = self.in_tree(tree, "withdraw");
        if !fire.clip.duration.is_finite() || fire.clip.duration <= 0. {
            return None;
        }
        let marker = *self
            .releases
            .entry(fire.ani.clone())
            .or_insert_with(|| event_time(&self.rm, &fire.ani, RELEASE_EVENT));
        let aim_time = aim.as_ref().map_or(0., |a| a.clip.duration);
        let pickup = aim.as_ref().and_then(|clip| {
            *self.pickups.entry(clip.ani.clone())
                .or_insert_with(|| event_time(&self.rm, &clip.ani, PICKUP_EVENT))
        }).unwrap_or(0.).clamp(0., aim_time);
        let release = aim_time + marker.unwrap_or(0.).clamp(0., fire.clip.duration);
        let total =
            aim_time + fire.clip.duration + withdraw.as_ref().map_or(0., |a| a.clip.duration);
        if !total.is_finite() || total <= 0. || duration <= 0. {
            return None;
        }
        // Fit the clips to the command. Reserve flight time inside its budget,
        // so a long shot never shortens the command or launches before the pose.
        let speed = (total / duration)
            .max(release / (duration - flight.min(duration * 0.45)))
            .max(0.05);
        let segments = aim
            .into_iter()
            .chain([fire])
            .chain(withdraw)
            .map(|f| (f.clip, speed))
            .collect();
        Some(Shot {
            segments,
            pickup: pickup / speed,
            release: release / speed,
        })
    }

    /// The clip for a swing by `who`: the next variant of its wield's set (see
    /// [`attack_variants`]; `miss_v` for a miss), in turn.
    pub fn attack(&mut self, who: ObjectId, trees: &CreatureTrees, miss: bool) -> Option<Found> {
        let wield = wield_of(trees);
        let (prefix, set, count) = if miss {
            ("miss_v", miss_variants(wield), 4)
        } else {
            ("attk_v", attack_variants(wield), 6)
        };
        let v = self.variant(who, set.len() as u32) as usize;
        let states = variant_states(prefix, set, v, count);
        let refs: Vec<&str> = states.iter().map(String::as_str).collect();
        self.find_combat(trees, &refs)
    }

    /// The reaction to a hit: the heavy one is `hvyDam`; the light one the overlay's `bdmg`.
    pub fn hurt(&mut self, trees: &CreatureTrees, heavy: bool) -> Option<Found> {
        if heavy {
            return self.find(trees, &["hvyDam", "bdmg"]);
        }
        self.find(trees, &["bdmg", "hvyDam"])
    }

    /// The pose an effect of type `kind` (effects.gda `Animation` is `animation`, an `anim_base` row) holds a creature in: the clip it
    /// falls or flinches into and the clip it loops in after. A knockdown is the charge talent's reaction, loop and
    /// get-up states (`talent_chargereaction`, `talent_charge_react_loop`; the install has no generic knockdown, see
    /// gaps/combat-presentation.md 6.4), a stun or daze the explore tree's `dazed`, sleep its `sleep`, paralysis and
    /// petrification the combat tree's `root`. Which state the exe picks per effect is not read: the table is a guess
    /// from the state names and the `anim_base` rows `dazed`, `knockback`, `sleep`.
    pub fn disabled(
        &mut self,
        trees: &CreatureTrees,
        kind: i32,
        animation: i32,
        default_animation: i32,
    ) -> Option<(Found, Option<Found>)> {
        match kind {
            1014 if animation == default_animation => {
                let fall = self.find(trees, &["talent_chargereaction", "knockback"])?;
                let rest = self.find(trees, &["talent_charge_react_loop"]);
                Some((fall, rest))
            }
            // effects.gda gives stun (1027) and sleep (1033) `Animation` 271, the `anim_base` row `dazed`; daze (1020) has
            // `Animation` 0 (the port also shows `dazed`, a guess), so does paralysis and petrify (they show `root`, which is
            // effects.gda's ROOT 1003 pose, 286: a guess too).
            1020 | 1027 if animation == default_animation => {
                self.find(trees, &["dazed"]).map(|f| (f.clone(), Some(f)))
            }
            1033 if animation == default_animation => self
                .find(trees, &["dazed", "sleep", "ambsleep"])
                .map(|f| (f.clone(), Some(f))),
            // Every other held type (root 286, fear 287, slip 284, draining 285, cone-casting 258, grabbed 2012, overwhelmed
            // 2055, singing 2067 ...) holds its own `Animation` row when the tree has that state; else the `root` pose.
            _ => {
                let own = self
                    .state_of_id(animation)
                    .map(str::to_owned)
                    .and_then(|state| self.find(trees, &[&state]));
                own.or_else(|| self.find(trees, &["root"]))
                    .map(|f| (f.clone(), Some(f)))
            }
        }
    }

    /// The one-shot of an instant knockback (effect 1057): `anim_base` row 273, the state `knockback`.
    pub fn knockback(&mut self, trees: &CreatureTrees) -> Option<Found> {
        self.find(trees, &["knockback"])
    }

    /// The clip a creature gets up with when the effect of type `kind` ends (only a knockdown has one).
    pub fn recovered(&mut self, trees: &CreatureTrees, kind: i32) -> Option<Found> {
        match kind {
            1014 => self.find(trees, &["talent_charge_react_getup"]),
            _ => None,
        }
    }

    /// The reaction to a miss: the block of the weapon style, or the evade.
    pub fn evade(&mut self, who: ObjectId, trees: &CreatureTrees) -> Option<Found> {
        let v = self.variant(who, 2);
        let states = Library::variants("evade_v", v, 2);
        let refs: Vec<&str> = states.iter().map(String::as_str).collect();
        self.find_combat(trees, &refs)
    }

    /// The death and the pose it ends in: `die`, `die_v2`, `die_v3` and the loop of the same
    /// variant (`dieloop`, `dieLoop_v2`, `dieLoop_v3`).
    pub fn death(
        &mut self,
        who: ObjectId,
        trees: &CreatureTrees,
    ) -> Option<(Found, Option<Found>)> {
        let v = self.variant(who, 3);
        let (die, lp) = match v {
            0 => ("die", "dieloop"),
            1 => ("die_v2", "dieloop_v2"),
            _ => ("die_v3", "dieloop_v3"),
        };
        for (die, lp) in [(die, lp), ("die", "dieloop")] {
            if let Some(found) = self.find_body(trees, &[die]) {
                let looped = self.in_tree(&found.tree, lp);
                return Some((found, looped));
            }
        }
        None
    }

    /// The conjure or cast state by its `anim_base` ID, with the weapon tree first.
    pub fn cast_clip(&mut self, trees: &CreatureTrees, id: i32) -> Option<Found> {
        if id == 0 {
            return None;
        }
        let state = self.state_of_id(id)?.to_owned();
        self.find_combat(trees, &[&state])
    }

    /// Play the cast and its authored recovery states until control returns to idle.
    /// 0x6957a0 follows up to five timed states and ends at a looping state.
    pub fn cast_sequence(&mut self, trees: &CreatureTrees, mut id: i32) -> Vec<Found> {
        let mut clips = Vec::new();
        for _ in 0..5 {
            let Some(row) = self.rows.get(&id) else {
                break;
            };
            if row.loops && !clips.is_empty() {
                break;
            }
            let next = row.transition;
            let Some(found) = self.cast_clip(trees, id) else {
                break;
            };
            clips.push(found);
            if next <= 1 {
                break;
            }
            id = next;
        }
        clips
    }

    /// The draw and the sheathe: `enter` and `exit` of the weapon tree.
    pub fn draw(&mut self, trees: &CreatureTrees, drawing: bool) -> Option<Found> {
        let weapon = trees.weapon.as_ref()?;
        self.in_tree(weapon, if drawing { "enter" } else { "exit" })
    }
}

/// What a combat moment does to one creature's animation.
pub fn target_of(event: &AnimEvent) -> ObjectId {
    match *event {
        AnimEvent::Attack { who, .. }
        | AnimEvent::Hurt { who, .. }
        | AnimEvent::Evade { who }
        | AnimEvent::Death { who }
        | AnimEvent::Disabled { who, .. }
        | AnimEvent::Knockback { who }
        | AnimEvent::Recovered { who, .. }
        | AnimEvent::DeathBlow { who, .. }
        | AnimEvent::Cast { who, .. }
        | AnimEvent::CastImpact { who, .. } => who,
    }
}

/// The weapon wield type of a creature's style, as `syncdeathanimations` names it (1 one-handed,
/// 2 dual wield, 3 two-handed). None for a style with no weapon wield (bows, staves, bare hands).
fn wield_of(trees: &CreatureTrees) -> Option<i32> {
    match trees.weapon.as_deref() {
        Some("ow" | "ws") => Some(1),
        Some("dw") => Some(2),
        Some("tw") => Some(3),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn saved_dragon_and_dalish_ambient_loops_resolve_in_their_body_trees() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let mut lib = Library::new(Arc::clone(&rm));
        for (template, id) in [("pre210cr_dragon", 340), ("ntb100cr_elf_female_02", 844)] {
            let creature = crate::area_scene::blueprint_creature(&rm, template).expect(template);
            let mut sheets = Sheets::new(&rm);
            let model = crate::creature_model::creature_models(&rm, &mut sheets, &creature, false)
                .expect("creature appearance");
            let state = lib.state_of_id(id).expect("animation row").to_owned();
            let found = lib.find_body_state(&model.trees, id).unwrap_or_else(|| panic!("{template}: {id} {state}, trees {:?}", model.trees));
            assert!(found.clip.track("root").is_some());
            if template == "pre210cr_dragon" {
                assert_eq!(found.ani, "c_highdrag.die_lp.ani");
                assert!(found.clip.track("hipcontrol").is_some());
            }
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn authored_heal_and_lifeward_casts_play_their_own_recoveries() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut lib = Library::new(Arc::new(rm));
        let mut trees = CreatureTrees {
            combat: Some("combat_humanoid".into()),
            ..CreatureTrees::default()
        };
        for (weapon, row, expected) in [
            (
                None,
                246,
                ["mh_c.ua_spl_d_cst.ani", "mh_c.ua_spl_d_end.ani"],
            ),
            (
                None,
                247,
                ["mh_c.ua_spl_a_cst.ani", "mh_c.ua_spl_a_end.ani"],
            ),
            (
                Some("staff"),
                247,
                ["mh_c.stf_spl_a_cst.ani", "mh_c.stf_spl_a_end.ani"],
            ),
        ] {
            trees.weapon = weapon.map(str::to_owned);
            let clips: Vec<_> = lib
                .cast_sequence(&trees, row)
                .into_iter()
                .map(|found| found.ani)
                .collect();
            assert_eq!(clips, expected);
        }
    }

    #[test]
    fn a_strike_inside_the_swing_lands_the_blow_there() {
        // A strike at 0.9 s of a swing of 2.5 s: the clip plays at its own speed and the blow lands at 0.9 s
        let (speed, lands) = strike_schedule(2.5, 0.9);
        assert!(
            speed == 1.0 && (lands - 0.9).abs() < 1e-6,
            "{speed} {lands}"
        );
    }

    #[test]
    fn a_strike_after_the_swing_is_played_faster() {
        let (speed, lands) = strike_schedule(1.0, 1.5);
        assert_eq!(lands, 1.0);
        assert!((speed - 1.5).abs() < 1e-6, "{speed}");
        let (capped, _) = strike_schedule(0.5, 3.0);
        assert_eq!(capped, MAX_STRIKE_SPEED);
    }

    #[test]
    fn no_strike_or_no_swing_time_plays_as_it_is() {
        assert_eq!(strike_schedule(2.0, 0.0), (1.0, 2.0));
        assert_eq!(strike_schedule(0.0, 0.9), (1.0, 0.0));
    }

    #[test]
    fn a_swing_picks_its_wields_variants_in_turn() {
        assert_eq!(attack_variants(Some(1)), &[1, 2, 3]);
        assert_eq!(attack_variants(Some(2)), &[4, 5, 6]);
        assert_eq!(attack_variants(Some(3)), &[1, 2, 3, 4, 5, 6]);
        assert_eq!(miss_variants(Some(2)), &[3, 4]);
        // The set's turn: the state of the variant first, the rest of the set, then the others
        assert_eq!(
            variant_states("attk_v", attack_variants(Some(2)), 1, 6),
            [
                "attk_v5", "attk_v6", "attk_v4", "attk_v1", "attk_v2", "attk_v3", "attk_v4",
                "attk_v5", "attk_v6"
            ]
        );
        // Each variant of the six is reached through the cycle of a creature's swings
        let mut seen = std::collections::BTreeSet::new();
        for n in 0..6 {
            seen.insert(variant_states("attk_v", attack_variants(None), n, 6)[0].clone());
        }
        assert_eq!(seen.len(), 6);
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn each_wields_set_names_different_clips_in_its_tree_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut lib = Library::new(Arc::new(rm));
        // One-handed (ow, ws) and dual wield (dw): the set's clips are all different, so no swing
        // repeats a clip. Two-handed (tw) has three clips for its six states.
        for (tree, wield) in [("ow", 1), ("ws", 1), ("dw", 2)] {
            let set = attack_variants(Some(wield));
            let anis: std::collections::BTreeSet<String> = set
                .iter()
                .map(|n| {
                    lib.in_tree(tree, &format!("attk_v{n}"))
                        .unwrap_or_else(|| panic!("{tree} has attk_v{n}"))
                        .ani
                })
                .collect();
            assert_eq!(anis.len(), set.len(), "{tree}: {anis:?}");
        }
        let all: std::collections::BTreeSet<String> = (1..=6)
            .map(|n| {
                lib.in_tree("tw", &format!("attk_v{n}"))
                    .expect("tw has attk_v")
                    .ani
            })
            .collect();
        assert_eq!(all.len(), 3, "tw: {all:?}");
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_attack_clips_strike_in_the_middle_of_the_swing_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        // The census of the install's evt files: one strike per clip, at 0.7 to 1.2 s
        for ani in [
            "mh_c.sw_atk_v1.ani",
            "mh_c.sw_atk_v4.ani",
            "mh_c.sw_atk_v7.ani",
        ] {
            let at = strike_time(&rm, ani).unwrap_or_else(|| panic!("{ani} has a strike"));
            assert!((0.6..1.3).contains(&at), "{ani} strikes at {at}");
        }
    }

    #[test]
    #[ignore = "requires DAO_PATH"]
    fn installed_shots_play_the_weapon_sequence_and_release_inside_fire() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&game).unwrap();
        let mut lib = Library::new(Arc::new(rm));
        for tree in ["bow", "cbow", "staff", "ow", "ws", "dw", "tw"] {
            let trees = CreatureTrees {
                weapon: Some(tree.into()),
                ..Default::default()
            };
            let shot = lib.ranged_attack(&trees, 1.5, 0.25);
            if !matches!(tree, "bow" | "cbow" | "staff") {
                assert!(shot.is_none());
                continue;
            }
            let shot = shot.expect(tree);
            let fire = lib.in_tree(tree, "fire").unwrap();
            let mut time = 0.;
            let mut fired = false;
            for (clip, speed) in &shot.segments {
                let end = time + clip.duration / speed;
                if clip.name == fire.clip.name {
                    assert!((time..=end).contains(&shot.release), "{tree}");
                    fired = true;
                }
                time = end;
            }
            assert!(fired && time <= 1.501 && shot.release <= 1.251);
            if tree != "staff" {
                assert!(shot.pickup > 0. && shot.pickup < shot.release);
                assert!(shot.segments[0].0.name.contains("_aim"));
                assert!(shot.segments.last().unwrap().0.name.contains("_wdrw"));
            }
        }
    }
}
