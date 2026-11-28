//! Visual effects the world asks the window to show: the visuals of an ability's row, and the
//! `ApplyEffectVisualEffect` requests of the scripts.
//!
//! The rules hold no visuals. An ability names its `vfx_base` rows in `abi_base`: `ConjureVFX`
//! (played when the cast starts) and `VFX_Impact0` and `VFX_Impact1` (played at the impact). A
//! script names one with `ApplyEffectVisualEffect(source, target, vfx, ..., duration, flags)`,
//! which queues a [`VisualRequest`] here for the window to take. Which row each cell means is from
//! the sheet's header and the scripts' use; the window decides how the rows play (see
//! `origins_engine::vfx_play`).

use nwscript::ObjectId;

use crate::vfx::{parse_visual_effects, VisualEffect};
use crate::world::World;

/// The `vfx_base` ids of an ability's visuals. 0 is none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AbilityVisuals {
    /// `ConjureVFX`: played on the caster when the cast starts.
    pub conjure: i32,
    /// `VFX_Impact0` and `VFX_Impact1`: played on the target at the impact.
    pub impact: [i32; 2],
    /// `Projectile`: the `PRJ_base` row the ability fires (0 for none). Its model is
    /// [`World::ability_projectile_model`].
    pub projectile: i32,
}

/// `ApplyEffectVisualEffect` of a script: play `vfx` (a `vfx_base` id) on `target`, for
/// `duration` seconds (0 for the row's own length).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VisualRequest {
    pub target: ObjectId,
    pub vfx: i32,
    pub duration: f32,
    /// Engine duration type supplied by ApplyEffectVisualEffect, or 0 for other requests.
    pub duration_type: i32,
    /// Whether the visual is a worn item's (started by [`World::push_worn_visual`]): a stop of that item ends it.
    pub worn: bool,
}

/// A worn item's visual starting on, or ending on, `target`: the item came to be worn (its visual `vfx` starts) or
/// stopped being worn (it ends). Taken by the window with [`World::take_worn_visual_changes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WornVisualChange {
    pub target: ObjectId,
    pub vfx: i32,
    pub start: bool,
}

impl World {
    /// The visuals of `ability`'s `abi_base` row.
    pub fn ability_visuals(&mut self, ability: i32) -> AbilityVisuals {
        AbilityVisuals {
            conjure: self.ability_row(ability, "ConjureVFX") as i32,
            impact: [
                self.ability_row(ability, "VFX_Impact0") as i32,
                self.ability_row(ability, "VFX_Impact1") as i32,
            ],
            projectile: self.ability_row(ability, "Projectile") as i32,
        }
    }

    /// The model `ability`'s projectile flies: the `ModelName` of its `Projectile` row in the projectile table
    /// (`prj_base.gda`, the `PRJ_` sheet). None for no projectile, or a row with no model.
    pub fn ability_projectile_model(&mut self, ability: i32) -> Option<String> {
        let projectile = self.ability_row(ability, "Projectile") as i32;
        self.projectile_model(projectile)
    }

    /// The `ModelName` of `PRJ_base` row `projectile`; None for 0 or a row with no model.
    pub(crate) fn projectile_model(&mut self, projectile: i32) -> Option<String> {
        if projectile == 0 {
            return None;
        }
        let rm = self.resources.clone();
        let table = self.script.twodas.merged(&rm, "PRJ_")?;
        let row = table.find_row("ID", &projectile.to_string())?;
        let model = row.string("ModelName");
        (!model.is_empty() && model != "****").then(|| model.to_owned())
    }

    /// The model a basic ranged attack by `attacker` flies, and its speed in metres a second: the `Projectile` row of the
    /// slot-2 ammunition's base item (`0x6b6f60`), or of the base item the main-hand weapon's `Ammo` names when slot 2 is
    /// empty (a staff wears no bolt item; GUESSED: the exe shoots nothing with a bow and no ammunition item, the port
    /// still shoots and flies the arrow). None for a melee attacker. Pass 739.
    pub fn attack_projectile(&mut self, attacker: ObjectId) -> Option<(String, f32)> {
        self.ranged_reach(attacker)?;
        let weapon_ammo = self.rules.weapon_base(attacker, 1)?.ammo;
        let base = match self.ammunition_of(attacker) {
            Some((item, _)) => self.rules.items.get(&item)?.base_item,
            None => weapon_ammo,
        };
        let row = self.rules.tables.base_item(base)?.projectile;
        let model = self.projectile_model(row)?;
        let rm = self.resources.clone();
        let table = self.script.twodas.merged(&rm, "PRJ_")?;
        let speed = table.find_row("ID", &row.to_string())?.float("TopSpeed");
        Some((model, if speed > 1.0 { speed } else { 30.0 }))
    }

    /// The `vfx_base` table, as the window reads it: every row, in table order.
    pub fn visual_effects(&self) -> Vec<VisualEffect> {
        let Some(gda) = aurora::filetype::from_extension("gda") else {
            return Vec::new();
        };
        match self.resources.get("vfx_base", gda) {
            Ok(bytes) => parse_visual_effects(&bytes).unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    /// Whether the cast whose scripts are running already plays `vfx` on `target`: its conjure on the caster, or one of
    /// its impacts on the target (the cast path starts them, see `vfx_play`). A script's copy would play it twice.
    pub(crate) fn cast_plays_visual(&mut self, target: ObjectId, vfx: i32) -> bool {
        let Some(cast) = self.casting else {
            return false;
        };
        let visuals = self.ability_visuals(cast.ability);
        (visuals.conjure == vfx && target == cast.caster)
            || (visuals.impact.contains(&vfx) && target == cast.target)
    }

    /// Queue a visual the scripts applied: `vfx` on `target` for `duration` seconds. A visual the running cast plays
    /// on its own is not queued (see [`World::cast_plays_visual`]).
    pub(crate) fn push_visual_request(&mut self, target: ObjectId, vfx: i32, duration: f32) {
        self.push_visual_request_typed(target, vfx, duration, 0);
    }

    pub(crate) fn push_visual_request_typed(
        &mut self,
        target: ObjectId,
        vfx: i32,
        duration: f32,
        duration_type: i32,
    ) {
        if vfx == 0 || self.cast_plays_visual(target, vfx) {
            return;
        }
        // DAO_VFX_LOG: the script that asks for each visual (the census of the scripts' visuals)
        if std::env::var_os("DAO_VFX_LOG").is_some() {
            let script = self.script_stack.last().map_or("", String::as_str);
            eprintln!(
                "[vfx] script {script} applies visual {vfx} to {target:?} for {duration:.2}s"
            );
        }
        // The queue is for the window; a world that nobody takes from stays bounded
        if self.visuals.len() < 4096 {
            self.visuals.push(VisualRequest {
                target,
                vfx,
                duration,
                duration_type,
                worn: false,
            });
        }
    }

    /// The `VFX` column of `ability_effects.gda` (pass 772, GUESSED: the exe's reader of the table is unread; no script
    /// reads it): when an effect lands that matches a row with a visual, the visual plays on the target. A row matches by
    /// its `Effect` type and, for a property effect (1012), its `Effect_Int1` property; the rows whose `Resistance` is set
    /// are the stat debuffs (visual 1104), so those need a negative amount, the others a non-negative one. Heal
    /// (1010 and the regeneration rows) 1021, daze 1027.
    pub(crate) fn ability_effect_visual(
        &mut self,
        target: ObjectId,
        kind: i32,
        property: Option<i32>,
        amount: f32,
        seconds: f32,
    ) {
        // A property effect with no duration is a worn item's (or a stat the script holds), not an ability's
        if kind == crate::rules::effects::MODIFY_PROPERTY && seconds <= 0.0 {
            return;
        }
        let Some(table) = self.twoda("ability_effects") else {
            return;
        };
        let found = (0..table.row_count())
            .filter_map(|i| table.row(i))
            .find(|r| {
                r.int("VFX") != 0
                    && r.int("Effect") == kind
                    && (kind != crate::rules::effects::MODIFY_PROPERTY
                        || Some(r.int("Effect_Int1")) == property)
                    && (kind != crate::rules::effects::MODIFY_PROPERTY
                        || (r.int("Resistance") != 0) == (amount < 0.0))
            });
        if let Some(row) = found {
            self.push_visual_request(target, row.int("VFX"), seconds.max(0.0));
        }
    }

    /// Take the visual requests queued since the last call, oldest first.
    pub fn take_visual_requests(&mut self) -> Vec<VisualRequest> {
        std::mem::take(&mut self.visuals)
    }

    /// Queue a permanent visual a restored save keeps running (`save_effects::restore_visuals`), on `target`, for
    /// `duration` seconds. Kept apart from the scripts' queue: the window takes it with [`World::take_restored_visuals`].
    pub(crate) fn push_restored_visual(&mut self, target: ObjectId, vfx: i32, duration: f32) {
        self.restored_visuals.push(VisualRequest {
            target,
            vfx,
            duration,
            duration_type: 0,
            worn: false,
        });
    }

    /// Queue the permanent visual of a worn item, as a restored save or an equip starts it (see [`WornVisualChange`]).
    pub(crate) fn push_worn_visual(&mut self, target: ObjectId, vfx: i32, duration: f32) {
        self.restored_visuals.push(VisualRequest {
            target,
            vfx,
            duration,
            duration_type: 0,
            worn: true,
        });
    }

    /// Record that a worn item's visual `vfx` starts (`start`) or ends on `target`.
    pub(crate) fn push_worn_visual_change(&mut self, target: ObjectId, vfx: i32, start: bool) {
        if self.worn_visual_changes.len() < 4096 {
            self.worn_visual_changes
                .push(WornVisualChange { target, vfx, start });
        }
    }

    /// Take the worn items' visual changes queued since the last call, oldest first. A window ends the visuals
    /// of the stops (its worn effects of that creature and row) before it starts the new ones.
    pub fn take_worn_visual_changes(&mut self) -> Vec<WornVisualChange> {
        std::mem::take(&mut self.worn_visual_changes)
    }

    /// Take the visuals a restored save starts, oldest first.
    pub fn take_restored_visuals(&mut self) -> Vec<VisualRequest> {
        std::mem::take(&mut self.restored_visuals)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_taken_once_in_order() {
        let mut queue: Vec<VisualRequest> = Vec::new();
        let a = VisualRequest {
            target: ObjectId(1),
            vfx: 90201,
            duration: 0.0,
            duration_type: 0,
            worn: false,
        };
        let b = VisualRequest {
            target: ObjectId(2),
            vfx: 90202,
            duration: 1.5,
            duration_type: 0,
            worn: false,
        };
        queue.push(a);
        queue.push(b);
        let taken = std::mem::take(&mut queue);
        assert_eq!(taken, vec![a, b]);
        assert!(queue.is_empty());
    }

    /// The fireball's conjure is `vfx_base` row 90202: a type `D` row whose model is
    /// `fxa_fire_conj_c`, the model the abilities' ConjureVFX column names. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn fireball_conjure_row_is_the_fire_model() {
        let dir = std::env::var("DAO_PATH").expect("DAO_PATH");
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let gda = aurora::filetype::from_extension("gda").unwrap();
        let rows = crate::vfx::parse_visual_effects(&rm.get("vfx_base", gda).unwrap()).unwrap();
        let row = crate::vfx::find_effect(&rows, 90202).expect("the fireball conjure");
        assert_eq!(row.kind, "D");
        assert_eq!(
            row.model_names.first().map(String::as_str),
            Some("fxa_fire_conj_c")
        );
    }

    #[test]
    fn no_visuals_is_the_default() {
        assert_eq!(AbilityVisuals::default().conjure, 0);
        assert_eq!(AbilityVisuals::default().impact, [0, 0]);
    }
}
