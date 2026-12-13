//! Animation ids to animation files, for the commands that play an animation.
//!
//! `CommandPlayAnimation(id, ...)` names a row of `anim_base.gda`. Its `AnimName` is a state name
//! of the humanoid animation tree (`humanoid.anb`, a GFF4 whose states each name an ani): verified
//! for the ambient idles of the shipped scripts, for example 640 "Idle Twitch v1" is the state
//! `pausetwitch_v1`. Creatures of other trees (animals) have their own trees; they are not mapped
//! here, so their animations have the default length and show no pose.

use crate::det::HashMap;
use aurora::filetype;
use aurora::gda::Table;
use aurora::gff4::Gff4;
use aurora::resman::ResMan;
use render::anim_dragonage::AnimData;

/// The animation tree of the humanoid bodies.
pub const HUMANOID_TREE: &str = "humanoid";
/// Labels of an ANB animation tree: its states, a state's name and its ani.
const ANB_STATES: u32 = 4021;
const ANB_STATE_NAME: u32 = 4024;
const ANB_STATE_ANI: u32 = 4025;
const EVT_TIME: u32 = 4016;
const EVT_ID: u32 = 4017;
const EVT_LIST: u32 = 4020;
const ABILITY_IMPACT_EVENT: i64 = 7;
const ABILITY_RELEASE_EVENT: i64 = 9;

struct AnimationRow {
    state: String,
    transition: i32,
    looping: bool,
}

#[derive(Default)]
struct CastEvents {
    release: Option<f32>,
    impact: Option<f32>,
    uses_actor_transition: bool,
}

/// What a row of `anim_base.gda` plays on a humanoid.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimEntry {
    /// The row's `AnimName`, the state of the animation tree.
    pub state: String,
    /// The ani of that state in the humanoid tree, if the tree has it.
    pub ani: Option<String>,
    /// Length of the ani in seconds, 0 when it could not be read.
    pub duration: f32,
    /// Next state after a one-shot, when the command is still active.
    pub transition: i32,
    /// Whether the authored state repeats when the command outlasts its clip.
    pub looping: bool,
}

/// `anim_base.gda` and the humanoid tree's states, read once, and the entries looked up so far.
#[derive(Default)]
pub struct AnimLookup {
    rows: Option<HashMap<i32, AnimationRow>>,
    states: Option<HashMap<String, String>>,
    entries: HashMap<i32, Option<AnimEntry>>,
    /// The entries of creatures with an ambient override tree, by id and tree.
    overridden: HashMap<(i32, String), Option<AnimEntry>>,
    override_states: HashMap<String, HashMap<String, String>>,
    /// The states of the special poses' trees ([`POSE_TREES`]), merged, for a state the humanoid tree lacks.
    pose_states: Option<HashMap<String, String>>,
    cast_events: HashMap<String, Option<CastEvents>>,
}

/// The trees that hold the ambient poses the humanoid tree lacks: the guard's stand (`ambguardstand`), the library's
/// browse and reach (`ambbrowse`, `wi_intermid_*`) and the cheers and jigs (`am_cheer*`, `jig2_*`) are in these only
/// (pass 700's sweep). Their use for a humanoid that asks for the pose is a guess: the exe's choice of tree is not found.
/// (`combat_humanoid` first, so the pose trees win a state both hold: the later tree overrides in the merge.)
pub const POSE_TREES: [&str; 5] = ["combat_humanoid", "guard", "library", "lbry", "dying"];

impl AnimLookup {
    /// The entry for animation id `id`, or None for an id the table does not have.
    pub fn entry(&mut self, rm: &ResMan, id: i32) -> Option<AnimEntry> {
        if let Some(entry) = self.entries.get(&id) {
            return entry.clone();
        }
        let rows = self.rows.get_or_insert_with(|| anim_rows(rm));
        let states = self
            .states
            .get_or_insert_with(|| tree_states(rm, HUMANOID_TREE));
        let entry = rows.get(&id).map(|row| {
            let state = &row.state;
            let ani = state_ani(|s| states.get(s).cloned(), state).or_else(|| {
                let poses = self.pose_states.get_or_insert_with(|| {
                    POSE_TREES
                        .iter()
                        .flat_map(|tree| tree_states(rm, tree))
                        .collect()
                });
                poses.get(&state.to_ascii_lowercase()).cloned()
            });
            let duration = ani
                .as_deref()
                .and_then(|ani| load_ani(rm, ani))
                .map_or(0.0, |clip| clip.duration);
            AnimEntry {
                state: state.clone(),
                ani,
                duration,
                transition: row.transition,
                looping: row.looping,
            }
        });
        self.entries.insert(id, entry.clone());
        entry
    }
}

impl AnimLookup {
    /// [`AnimLookup::entry`] for a creature whose appearance names an `AmbientOverride` tree (`apr_base`, pass 700):
    /// the state's ani is the override tree's when it has the state, else the humanoid's. `None` for the tree is the
    /// plain humanoid entry. (Read from the data: the install's override trees hold the `pausetwitch_*` and `resttwitch_*`
    /// states of genlocks and hurlocks; that the exe prefers them for these creatures is inferred from the column name.)
    pub fn entry_in(&mut self, rm: &ResMan, id: i32, tree: Option<&str>) -> Option<AnimEntry> {
        let Some(tree) = tree else {
            return self.entry(rm, id);
        };
        let key = (id, tree.to_owned());
        if let Some(entry) = self.overridden.get(&key) {
            return entry.clone();
        }
        let mut entry = self.entry(rm, id);
        let states = self
            .override_states
            .entry(tree.to_owned())
            .or_insert_with(|| tree_states(rm, tree));
        if let Some(e) = entry.as_mut() {
            if let Some(ani) = state_ani(|s| states.get(s).cloned(), &e.state) {
                e.duration = load_ani(rm, &ani).map_or(0.0, |clip| clip.duration);
                e.ani = Some(ani);
            }
        }
        self.overridden.insert(key, entry.clone());
        entry
    }

    /// The first authored resolution marker, and the action duration when the ordinary
    /// animation chain supplies it. Native 0x6957a0 follows TransitionTo for at most five
    /// clips, stopping before the looping idle. 0x7a44c2 subtracts the blend allowance
    /// (integer 20 percent at 0x695015) before writing the play-animation subaction timer.
    pub(crate) fn cast_times(
        &mut self,
        rm: &ResMan,
        id: i32,
        tree: Option<&str>,
        projectile: bool,
    ) -> Option<(f32, Option<f32>)> {
        let ani = self.entry_in(rm, id, tree)?.ani?;
        let events = self
            .cast_events
            .entry(ani)
            .or_insert_with_key(|ani| read_cast_events(rm, ani))
            .as_ref()?;
        let marker = if projectile {
            events.release
        } else {
            events
                .impact
                .into_iter()
                .chain(events.release)
                .reduce(f32::min)
        }?;
        // Event 31 or 32 uses a different native duration branch with an actor-dependent transition.
        let duration = if events.uses_actor_transition {
            None
        } else {
            self.cast_chain_duration(rm, id, tree)
        };
        Some((marker, duration))
    }

    fn cast_chain_duration(&mut self, rm: &ResMan, mut id: i32, tree: Option<&str>) -> Option<f32> {
        let mut milliseconds = 0u32;
        for _ in 0..5 {
            let clip = self.entry_in(rm, id, tree)?;
            if clip.looping {
                break;
            }
            if !clip.duration.is_finite() || clip.duration <= 0.0 {
                return None;
            }
            milliseconds = milliseconds.checked_add((clip.duration * 1_000.0).round() as u32)?;
            if clip.transition <= 0 || clip.transition == id {
                break;
            }
            id = clip.transition;
        }
        (milliseconds != 0).then(|| (milliseconds - milliseconds / 5) as f32 / 1_000.0)
    }
}

fn read_cast_events(rm: &ResMan, ani: &str) -> Option<CastEvents> {
    let evt = filetype::from_extension("evt")?;
    let name = ani.strip_suffix(".ani").unwrap_or(ani);
    let gff = Gff4::parse(rm.get(name, evt).ok()?).ok()?;
    let mut times = CastEvents::default();
    for event in gff
        .top_level()
        .get_struct_list(EVT_LIST)
        .ok()??
        .into_iter()
        .flatten()
    {
        let slot = match event.get_sint(EVT_ID).ok().flatten() {
            Some(ABILITY_IMPACT_EVENT) => &mut times.impact,
            Some(ABILITY_RELEASE_EVENT) => &mut times.release,
            Some(31 | 32) => {
                times.uses_actor_transition = true;
                continue;
            }
            _ => continue,
        };
        if let Some(time) = event.get_f32(EVT_TIME).ok().flatten() {
            if time.is_finite() && time >= 0.0 {
                *slot = Some(slot.map_or(time, |previous| previous.min(time)));
            }
        }
    }
    Some(times)
}

/// The ani of `state` in a tree's states, or of the nearest base state when the tree lacks it (pass 737, GUESSED; no exe
/// path was found for the 3,177 ambient states the creatures' trees lack, pass 700): the same state at variant 1
/// (`pausetwitch_v3` to `pausetwitch_v1`), then without the variant (`pausetwitch`), then without the twitch
/// (`pause`), then without an `amb` prefix (`ambguardstand` to `guardstand`), then the plain `pause` idle.
pub fn state_ani(get: impl Fn(&str) -> Option<String>, state: &str) -> Option<String> {
    let state = state.to_ascii_lowercase();
    let base = match state.rsplit_once("_v") {
        Some((base, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => state.as_str(),
    };
    let untwitched = base.strip_suffix("twitch").unwrap_or(base);
    let candidates = [
        state.clone(),
        format!("{base}_v1"),
        base.to_owned(),
        untwitched.to_owned(),
        untwitched
            .strip_prefix("amb")
            .unwrap_or(untwitched)
            .to_owned(),
        "pause".to_owned(),
    ];
    // A state that is not an idle (a swing, a death) keeps to itself: only the twitches, rests and `amb` poses fall back
    let idle = base.contains("twitch") || base.starts_with("amb") || base.starts_with("rest");
    let take = if idle { candidates.len() } else { 1 };
    candidates[..take].iter().find_map(|c| get(c))
}

fn load_ani(rm: &ResMan, name: &str) -> Option<AnimData> {
    let ty = filetype::from_extension("ani")?;
    let name = name.strip_suffix(".ani").unwrap_or(name);
    AnimData::parse(&rm.get(name, ty).ok()?).ok()
}

/// Seconds of the swing states (`attk_v1..6`, `miss_v1..4`) that animation tree `tree` has, by state name.
pub fn swing_seconds(rm: &ResMan, tree: &str) -> HashMap<String, f32> {
    tree_states(rm, &tree.trim_end_matches(".anb").to_ascii_lowercase())
        .into_iter()
        .filter(|(state, _)| state.starts_with("attk_v") || state.starts_with("miss_v"))
        .filter_map(|(state, ani)| Some((state, load_ani(rm, &ani)?.duration)))
        .collect()
}

/// Animation state and continuation of each installed row.
fn anim_rows(rm: &ResMan) -> HashMap<i32, AnimationRow> {
    let mut out = HashMap::default();
    let table = filetype::from_extension("gda")
        .and_then(|ty| rm.get("anim_base", ty).ok())
        .and_then(|data| Table::from_gda(&data).ok());
    if let Some(table) = table {
        for r in 0..table.row_count() {
            if let Some(row) = table.row(r) {
                let name = row.string("AnimName");
                if !name.is_empty() && name != "****" {
                    out.insert(
                        row.int("ID"),
                        AnimationRow {
                            state: name.to_owned(),
                            transition: row.int("TransitionTo"),
                            looping: row.int("Type") & 1 != 0,
                        },
                    );
                }
            }
        }
    }
    out
}

/// State name (lowercase) to ani of the animation tree `tree`.
pub fn tree_states(rm: &ResMan, tree: &str) -> HashMap<String, String> {
    let mut out = HashMap::default();
    let Some(ty) = filetype::from_extension("anb") else {
        return out;
    };
    let Ok(data) = rm.get(tree, ty) else {
        return out;
    };
    let Ok(gff) = Gff4::parse(data) else {
        return out;
    };
    let Ok(Some(states)) = gff.top_level().get_struct_list(ANB_STATES) else {
        return out;
    };
    for state in states.into_iter().flatten() {
        let name = state.get_string(ANB_STATE_NAME).ok().flatten();
        let ani = state.get_string(ANB_STATE_ANI).ok().flatten();
        if let (Some(name), Some(ani)) = (name, ani) {
            if !ani.is_empty() {
                out.insert(name.to_ascii_lowercase(), ani);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use aurora::dao::index_dao;

    use super::*;

    /// Pass 746: the conjure loop (`ua_aconjure_loop`) is a `combat_humanoid` state; that tree is the first of the pose
    /// trees, so the guard, library and dying trees override it for a state they share.
    #[test]
    fn the_combat_tree_is_the_first_pose_tree() {
        assert_eq!(POSE_TREES[0], "combat_humanoid");
        assert!(POSE_TREES.contains(&"library"));
    }

    /// Real data: the ambient idle animations resolve to humanoid anis with a length.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn ambient_animations_resolve_on_real_data() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).expect("index the install");
        let mut lookup = AnimLookup::default();
        for id in [1, 640, 643, 810, 817, 3016] {
            let entry = lookup.entry(&rm, id).expect("row");
            eprintln!("{id}: {entry:?}");
            assert!(entry.ani.is_some(), "animation {id} has no ani");
            assert!(entry.duration > 0.0, "animation {id} has no length");
        }
        assert!(lookup.entry(&rm, -5).is_none());
    }

    /// Real data (pass 700): a genlock's (appearance 50) and a hurlock's ambient twitch is its `AmbientOverride` tree's
    /// ani, not the humanoid's.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_ambient_override_tree_replaces_the_humanoid_ani() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).expect("index the install");
        let mut lookup = AnimLookup::default();
        let plain = lookup.entry(&rm, 640).expect("row");
        let over = lookup
            .entry_in(&rm, 640, Some("ambient_override_gnlk"))
            .expect("row");
        eprintln!("640: humanoid {plain:?}, genlock {over:?}");
        assert_eq!(over.state, plain.state);
        assert_ne!(over.ani, plain.ani, "the override tree has its own ani");
        assert!(over.duration > 0.0);
        assert_eq!(over.ani.as_deref(), Some("mh_m.mov_tw_v1_gnlk.ani"));
        // The tree holds the genlock's own pause too; a state it lacks stays the humanoid's
        let pause = lookup
            .entry_in(&rm, 1, Some("ambient_override_gnlk"))
            .expect("row");
        assert_eq!(pause.ani.as_deref(), Some("mh_m.p_gnlk.ani"));
        assert_eq!(
            lookup.entry_in(&rm, 1, None).expect("row").ani.as_deref(),
            Some("mh_m.p.ani")
        );
    }

    /// Real data: the attack lengths of every appearance's combat tree (a survey, printed with `--nocapture`).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn attack_lengths_of_every_combat_tree() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).expect("index the install");
        let ty = filetype::from_extension("gda").unwrap();
        let table = Table::from_gda(&rm.get("apr_base", ty).unwrap()).unwrap();
        for r in 0..table.row_count() {
            let Some(row) = table.row(r) else { continue };
            let tree = row.string("CombatModelTree");
            if tree.is_empty() || tree == "****" {
                continue;
            }
            let clips = swing_seconds(&rm, tree);
            let mut lengths: Vec<(&String, &f32)> = clips.iter().collect();
            lengths.sort_by(|a, b| a.0.cmp(b.0));
            if row.int("ID") == 26 {
                // The revenant: 2.63 and 2.97 s, so its swing is about 2.2 s, not the old guess of 1 s.
                assert!(
                    lengths
                        .iter()
                        .filter(|(state, _)| state.starts_with("attk_v"))
                        .all(|(_, &s)| (2.6..3.0).contains(&s)),
                    "{lengths:?}"
                );
            }
            eprintln!(
                "{} {} {tree}: {lengths:?}",
                row.int("ID"),
                row.string("Label")
            );
        }
    }
}

#[cfg(test)]
mod fallback_tests {
    use super::*;

    fn states(names: &[&str]) -> HashMap<String, String> {
        names
            .iter()
            .map(|n| (n.to_string(), format!("{n}.ani")))
            .collect()
    }

    #[test]
    fn a_missing_ambient_state_falls_back_to_the_nearest_base_state() {
        let tree = states(&["pausetwitch_v1", "pause", "guardstand"]);
        assert_eq!(
            state_ani(|s| tree.get(s).cloned(), "PauseTwitch_V1").as_deref(),
            Some("pausetwitch_v1.ani")
        );
        assert_eq!(
            state_ani(|s| tree.get(s).cloned(), "pausetwitch_v4").as_deref(),
            Some("pausetwitch_v1.ani")
        );
        assert_eq!(
            state_ani(|s| tree.get(s).cloned(), "resttwitch_v2").as_deref(),
            Some("pause.ani")
        );
        assert_eq!(
            state_ani(|s| tree.get(s).cloned(), "ambguardstand").as_deref(),
            Some("guardstand.ani")
        );
        let bare = states(&["pause", "attk_v1"]);
        assert_eq!(
            state_ani(|s| bare.get(s).cloned(), "pausetwitch_v2").as_deref(),
            Some("pause.ani")
        );
        // a swing the tree lacks is not an idle: no stand-in
        assert_eq!(state_ani(|s| bare.get(s).cloned(), "attk_v3"), None);
    }
}
