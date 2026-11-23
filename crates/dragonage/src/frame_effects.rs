//! The frame buffer effects the scripts set: `FB_SetEffectResource(effect, parameter, value)` (803) and
//! `FB_SetEffectEnabled(effect, enabled)` (804).
//!
//! The engine (0x651880, 0x6519b0) edits a named entry of its frame buffer effect table (`da_bloom`, `da_HSVMatrix`:
//! the colour grading and the glow the area lists carry); the second string names one parameter of the entry, and the
//! float is stored when that parameter is a float (type 3). The port keeps the values here and the window applies
//! them over the area's own (`play/anim.rs`: bloom through `Renderer::set_bloom_override`, the colour matrix through
//! `set_colour_matrix`). Callers: `pre100ar_kings_camp_night` and `pre100ip_lightning_point` (the night grade of the
//! King's Camp and the lightning flash), the debug scripts `zz_army` and `zz_debug_circle`.
//! GUESSED: the entries are forgotten when the area changes (the engine's table is per area).

use std::collections::BTreeMap;

use crate::det::HashMap;
use crate::world::World;

/// One effect's script-set state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameEffect {
    /// `FB_SetEffectEnabled`: None until a script sets it (the area's own list decides).
    pub enabled: Option<bool>,
    /// `FB_SetEffectResource`: parameter (lower case) to value.
    pub params: BTreeMap<String, f32>,
}

impl FrameEffect {
    /// The value of `parameter` (any case), if a script set it.
    pub fn value(&self, parameter: &str) -> Option<f32> {
        self.params.get(&parameter.to_ascii_lowercase()).copied()
    }
}

#[derive(Default)]
pub(crate) struct State {
    effects: HashMap<String, FrameEffect>,
}

impl World {
    pub(crate) fn set_frame_effect_value(&mut self, effect: &str, parameter: &str, value: f32) {
        self.frame_effects
            .effects
            .entry(effect.to_ascii_lowercase())
            .or_default()
            .params
            .insert(parameter.to_ascii_lowercase(), value);
    }

    pub(crate) fn set_frame_effect_enabled(&mut self, effect: &str, enabled: bool) {
        self.frame_effects
            .effects
            .entry(effect.to_ascii_lowercase())
            .or_default()
            .enabled = Some(enabled);
    }

    /// What the scripts set on the frame buffer effect `effect` (any case); None when they set nothing.
    pub fn frame_effect(&self, effect: &str) -> Option<&FrameEffect> {
        self.frame_effects.effects.get(&effect.to_ascii_lowercase())
    }

    /// An area change drops what the old area's scripts set.
    pub(crate) fn clear_frame_effects(&mut self) {
        self.frame_effects.effects.clear();
    }
}

#[cfg(test)]
mod tests {
    use crate::world::test_world;

    #[test]
    fn script_set_values_are_kept_by_effect_and_parameter() {
        let mut world = test_world();
        world.set_frame_effect_value("da_HSVMatrix", "Saturation", 0.4);
        world.set_frame_effect_enabled("DA_HSVMATRIX", true);
        let fx = world.frame_effect("da_hsvmatrix").expect("set");
        assert_eq!(fx.value("saturation"), Some(0.4));
        assert_eq!(fx.enabled, Some(true));
        assert!(world.frame_effect("da_bloom").is_none());
        world.clear_frame_effects();
        assert!(world.frame_effect("da_hsvmatrix").is_none());
    }
}
