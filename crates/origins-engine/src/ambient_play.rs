//! The animations creatures play for `CommandPlayAnimation` (the ambient idles of villagers and
//! guards: twitches, pointing, talking, leaning), posed over the creature's models.
//!
//! The world resolves an animation id to an ani of the humanoid tree
//! ([`dragonage::anim_lookup`]); this loads the clips and checks them against a model's skeleton.

use dragonage::det::HashMap;
use std::sync::Arc;

use aurora::resman::ResMan;
use dragonage::world::World;
use nwscript::ObjectId;
use render::anim_dragonage::{AnimData, Skeleton};
use viewer::assets;
use viewer::scene::Animation;

/// Seconds an animation takes to take over from the idle.
const BLEND_SECONDS: f32 = 0.25;

/// A clip playing on a creature: the clip, the time into it, and how far it has taken over from
/// the idle (0 to 1).
pub struct Playing {
    pub clip: Arc<AnimData>,
    pub time: f32,
    pub weight: f32,
    /// Spawn, death and seated activities own their motion relative to the idle.
    pub presentation_root: bool,
}

/// The clips loaded so far, by ani name, and whether they fit a skeleton.
#[derive(Default)]
pub struct AmbientAnims {
    clips: HashMap<String, Option<Arc<AnimData>>>,
    /// Whether each clip fits each animation's skeleton (see [`AmbientAnims::fits`]), by the
    /// addresses of the clip and the animation. The entry holds the animation, so its address is
    /// not reused while the entry lives. Cleared when the area changes (see [`AmbientAnims::clear`]).
    fits: HashMap<(usize, usize), (Arc<Animation>, bool)>,
}

impl AmbientAnims {
    /// The animation `object` is playing through a command, if it is one the model can show.
    /// `animation` is the pose of the creature's model: a clip made for another skeleton (the
    /// animals' trees are not mapped) is not shown.
    pub fn playing(
        &mut self,
        world: &mut World,
        rm: &ResMan,
        object: ObjectId,
        animation: &Arc<Animation>,
    ) -> Option<Playing> {
        let (id, elapsed, remaining) = world.playing_animation_window(object)?;
        let (entry, local) =
            activity_at(id, elapsed, |state| world.animation_entry_of(object, state))?;
        let ani = entry.ani?;
        // Looked up without a copy of the name: this runs for every creature's model every frame
        if !self.clips.contains_key(&ani) {
            let loaded = assets::load_anim(rm, &ani).ok().map(Arc::new);
            self.clips.insert(ani.clone(), loaded);
        }
        let clip = self.clips.get(&ani)?.clone()?;
        if clip.duration <= 0.0 || !self.fits(&clip, animation) {
            return None;
        }
        let time = if entry.looping {
            local.rem_euclid(clip.duration)
        } else {
            local.min(clip.duration)
        };
        // Short commands still reach full weight at their midpoint. Longer commands fade
        // out before the scripts can replace the head of the queue.
        let fade = BLEND_SECONDS
            .min((elapsed + remaining) * 0.5)
            .max(f32::EPSILON);
        let blend = (elapsed.min(remaining) / fade).clamp(0.0, 1.0);
        Some(Playing {
            time,
            weight: blend * blend * (3.0 - 2.0 * blend),
            presentation_root: grounded_activity(&clip),
            clip,
        })
    }

    /// Whether `clip` fits the skeleton of `animation`, from the cache when it was asked before.
    /// The clips are kept for the life of the value (never removed), so the clip's address is a
    /// stable key.
    fn fits(&mut self, clip: &Arc<AnimData>, animation: &Arc<Animation>) -> bool {
        let key = (Arc::as_ptr(clip) as usize, Arc::as_ptr(animation) as usize);
        self.fits
            .entry(key)
            .or_insert_with(|| (Arc::clone(animation), fits(clip, &animation.skeleton)))
            .1
    }

    /// Forget the fit results of the area being left. The clips stay loaded.
    pub fn clear(&mut self) {
        self.fits.clear();
    }

    /// The number of cached fit results.
    #[cfg(test)]
    pub fn cached_fits(&self) -> usize {
        self.fits.len()
    }
}

fn activity_at(
    id: i32,
    elapsed: f32,
    mut lookup: impl FnMut(i32) -> Option<dragonage::anim_lookup::AnimEntry>,
) -> Option<(dragonage::anim_lookup::AnimEntry, f32)> {
    // The script can request an entry animation for the duration of a
    // whole activity. Follow its authored transitions on the same clock,
    // keeping the fade at the edges of the command, not between states.
    let mut entry = lookup(id)?;
    let mut local = elapsed;
    let mut seen = [id; 5];
    for i in 1..seen.len() {
        let next = entry.transition;
        if entry.looping
            || entry.duration <= 0.
            || local < entry.duration
            || next <= 1
            || seen[..i].contains(&next)
        {
            break;
        }
        let Some(follow) = lookup(next).filter(|e| e.ani.is_some() && e.duration > 0.) else {
            break;
        };
        local -= entry.duration;
        entry = follow;
        seen[i] = next;
    }
    Some((entry, local))
}

/// Seated activities include a vertical transition, often larger than a
/// stationary idle's allowed drift. Preserve the authored root from entry to
/// recovery. Walking into a chair is navigation, not a stationary activity.
pub(super) fn grounded_activity(clip: &AnimData) -> bool {
    let Some((_, action)) = clip.name.split_once('.') else {
        return false;
    };
    let starts = |prefix: &str| {
        action
            .get(..prefix.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
    };
    starts("wi_squat_") || starts("wi_kneel_") || (starts("wi_sit_") && !starts("wi_sit_walk_"))
}

/// Whether most of the clip's tracks name nodes of the skeleton.
fn fits(clip: &AnimData, skeleton: &Skeleton) -> bool {
    if clip.tracks.is_empty() {
        return false;
    }
    let found = clip
        .tracks
        .iter()
        .filter(|t| {
            skeleton
                .nodes
                .iter()
                .any(|n| n.name.eq_ignore_ascii_case(&t.bone))
        })
        .count();
    found * 5 >= clip.tracks.len() * 4
}

#[cfg(test)]
mod tests {
    use super::*;
    use render::anim_dragonage::{SkeletonNode, Track, TrackIndex, Transform, MAT4_IDENTITY};

    fn animation(names: &[&str]) -> Arc<Animation> {
        let nodes = names
            .iter()
            .enumerate()
            .map(|(i, name)| SkeletonNode {
                name: name.to_string(),
                parent: i.checked_sub(1).map(|_| 0),
                bone: Some(i),
                crust_part: None,
                bind: Transform::default(),
            })
            .collect();
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes,
            bone_nodes: (0..names.len()).collect(),
            inverse_bind: vec![MAT4_IDENTITY; names.len()],
        };
        let clip = AnimData {
            additive: false,
            ignore_scale: false,
            name: "idle".into(),
            duration: 1.0,
            tracks: Vec::new(),
            skipped: Vec::new(),
            index: TrackIndex::default(),
        };
        Arc::new(Animation::new(skeleton, clip))
    }

    fn clip(bones: &[&str]) -> Arc<AnimData> {
        Arc::new(AnimData {
            additive: false,
            ignore_scale: false,
            name: "ambient".into(),
            duration: 2.0,
            tracks: bones
                .iter()
                .map(|bone| Track {
                    bone: bone.to_string(),
                    positions: Vec::new(),
                    rotations: vec![(0.0, [0.0, 0.0, 0.0, 1.0])],
                    scales: Vec::new(),
                })
                .collect(),
            skipped: Vec::new(),
            index: TrackIndex::default(),
        })
    }

    #[test]
    fn cached_fit_is_the_check_and_is_cleared_with_the_area() {
        let head = animation(&["pelvis", "spine", "head", "arm_l", "arm_r"]);
        let other = animation(&["root", "tail"]);
        let fitting = clip(&["spine", "head", "arm_l", "arm_r"]);
        let stray = clip(&["tail", "wing"]);
        let small = clip(&["root", "tail"]);
        let mut ambient = AmbientAnims::default();
        for _ in 0..3 {
            assert_eq!(
                ambient.fits(&fitting, &head),
                fits(&fitting, &head.skeleton)
            );
            assert!(ambient.fits(&fitting, &head));
            assert!(!ambient.fits(&stray, &head));
            assert!(!ambient.fits(&fitting, &other));
            assert!(!ambient.fits(&stray, &other), "half the tracks is not most");
            assert!(ambient.fits(&small, &other));
            assert!(!ambient.fits(&small, &head));
        }
        // One entry per (clip, animation) pair, however many times it is asked
        assert_eq!(ambient.cached_fits(), 6);
        ambient.clear();
        assert_eq!(ambient.cached_fits(), 0);
        assert!(ambient.fits(&fitting, &head));
        assert_eq!(ambient.cached_fits(), 1);
    }

    #[test]
    #[ignore = "requires DAO_PATH"]
    fn installed_squat_transitions_into_a_grounded_loop() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let mut lookup = dragonage::anim_lookup::AnimLookup::default();
        let (start, _) = activity_at(976, 0., |id| lookup.entry(&rm, id)).unwrap();
        let (rest, local) =
            activity_at(976, start.duration + 0.4, |id| lookup.entry(&rm, id)).unwrap();
        assert!(rest.looping && (local - 0.4).abs() < 1e-5);
        assert_eq!(rest.state.to_ascii_lowercase(), "wi_squat_lp");
        for entry in [start, rest] {
            let clip = assets::load_anim(&rm, &entry.ani.unwrap()).unwrap();
            assert!(grounded_activity(&clip));
        }
    }
}
