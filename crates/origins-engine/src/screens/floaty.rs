//! The floaty text: the messages the scripts show over the objects (`DisplayFloatyMessage`, the combat's
//! "Miss!" and damage numbers) and the status line, drawn by the floaty layer (`floatylayer.gfx`) of the
//! HUD.
//!
//! The movie is driven as the game drives it: `CreateFloaty(id, symbol)` makes a floaty, then
//! `SetFloatyPosition(id, x, y, ...)` places it in stage pixels, and `DisplayFloatyMessage(id, text, style,
//! colour, duration)` gives the text. The message symbol is the movie's `FLOATY_SYMBOL_MESSAGE`; the movie
//! does not define it, so the game sets it here (1) before the first floaty. A floaty is placed each frame
//! at its object's head, projected through the camera; the stage is the one the HUD movie has.

use anyhow::Result;
use std::collections::HashMap;

use dragonage::screens_backend::floaty::{FloatyMessage, StatusMessage};
use dragonage::screens_backend::stats_floaty::{plate_shown, shown_flags, StatsFloaty};
use dragonage::world::World;
use flash::avm::Value;
use glam::{Mat4, Vec3, Vec4};
use nwscript::ObjectId;
use viewer::camera::Camera;

use crate::conversation_camera::HEAD_HEIGHT;
use crate::gui_manager::GuiManager;

/// The movie of the floaty layer, on the HUD.
pub const LAYER: &str = "floatylayer";

/// The floaty layer's symbols: the constant the movie reads, its value, and the movie class the value makes
/// (the names the movie's init gives `FloatySymbolNames`, which the movie builds before the game sets the
/// constants, so the port sets both here). The message symbol is the one the port uses.
const SYMBOLS: [(&str, f64, &str); 6] = [
    ("FLOATY_SYMBOL_STATS", 0.0, "FloatyStats"),
    ("FLOATY_SYMBOL_MESSAGE", 1.0, "FloatyMessage"),
    ("FLOATY_SYMBOL_ICON", 2.0, "FloatyIcon"),
    ("FLOATY_SYMBOL_ACTION_BAR", 3.0, "FloatyActionBar"),
    ("FLOATY_SYMBOL_OFFSCREEN", 4.0, "FloatyOffscreenIndicator"),
    ("FLOATY_SYMBOL_DEBUG", 5.0, "DebugWorldSpaceTextFloaty"),
];

/// The message symbol: the value of `FLOATY_SYMBOL_MESSAGE` in [`SYMBOLS`].
const FLOATY_SYMBOL_MESSAGE: f64 = 1.0;

fn update_stats_meter(hud: &mut GuiManager, id: u32, stats: &StatsFloaty) -> Result<()> {
    hud.call_object(
        LAYER,
        "FloatyLayer",
        "UpdateFloatyStats",
        &[
            number(f64::from(id)),
            number(f64::from(stats.flags)),
            Value::String(stats.name.as_str().into()),
            number(f64::from(stats.current)),
            number(f64::from(stats.total)),
            number(f64::from(stats.rank)),
        ],
    )?;

    let (current, total) = (stats.current, stats.total);
    if total > 0 && current > 0 {
        // The reverse meter starts at frame 1. Its movie computes round(remaining * frames)
        // and gotoAndStop(0) leaves the previous fill on screen. Clamp that endpoint only.
        let remaining = 1.0 - f64::from(current.min(total)) / f64::from(total);
        for bar in ["HealthBar_mc", "HealthBarBoss_mc"] {
            let progress =
                format!("FloatyLayer.m_mapFloaties.{id}.{bar}.m_ProgressMC.m_ControlledMovie");
            let frames = hud.vm_of(LAYER).and_then(|vm| {
                vm.get_variable(&format!("{progress}._totalframes")).ok()
            });
            if matches!(frames, Some(Value::Number(n)) if n > 0.0 && (remaining * n).round() == 0.0) {
                hud.call_object(LAYER, &progress, "gotoAndStop", &[number(1.0)])?;
            }
        }
    }

    Ok(())
}

/// Stage pixels between two floaties of one object: the older ones rise as newer ones come (guess).
const STACK: f64 = 22.0;

/// The most floaties on screen at once: the oldest is removed first.
const MAX: usize = 48;

/// The seconds a floaty stays when its script gave no duration (guess).
const DEFAULT_SECONDS: f32 = 2.0;

/// The seconds a floaty stays after its duration, for the movie to fade it out.
const FADE: f32 = 0.5;

/// A floaty on screen.
struct Live {
    id: u32,
    object: ObjectId,
    age: f32,
    life: f32,
}

/// The floaty symbol of a stats floaty (`FLOATY_SYMBOL_STATS`, the first of [`SYMBOLS`]).
const FLOATY_SYMBOL_STATS: f64 = 0.0;

/// Metres the engine adds to a creature's height for its stats floaty (`0xae7d70`, the double 0.1).
const STATS_RAISE: f32 = 0.1;

/// A creature's stats floaty on screen: the movie's id, and what it was last told (the engine pushes a creature's
/// entry to the stats batch only when one of its values changed, `0x764e40`).
struct StatsLive {
    id: u32,
    last: Option<StatsFloaty>,
    shown: bool,
    /// The frames since the clip was made. The movie's clip hides its name and bar when it first runs (its
    /// `FinalizeInstance`), so the values are sent from the [`STATS_SETTLE`]th frame on, not the frame of the making.
    frames: u8,
}

/// The frames a new stats floaty waits before its first update (see [`StatsLive::frames`]).
const STATS_SETTLE: u8 = 2;

/// The floaties of the area being played, and the movie's symbol set-up.
#[derive(Default)]
pub struct Floaties {
    live: Vec<Live>,
    /// The stats floaties (names and health bars), by creature.
    stats: HashMap<ObjectId, StatsLive>,
    next: u32,
    /// The entries last logged (`ORIGINS_FLOATY_LOG`).
    logged: Vec<StatsFloaty>,
    /// Whether the movie has its message symbol and stage size (see [`Floaties::ensure`]).
    ready: bool,
}

/// What the player points at and holds, for the name plates: the creature under the cursor, and whether every plate
/// is up (the HighlightObjects key, Tab, is held).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pointing {
    pub hovered: Option<ObjectId>,
    pub highlighting: bool,
}

fn number(n: f64) -> Value {
    Value::Number(n)
}

/// The point on screen (window pixels) of the world point `point`, or None when it is behind the camera.
pub(crate) fn project(view: &Mat4, size: (u32, u32), point: Vec3) -> Option<(f64, f64)> {
    let clip = *view * Vec4::new(point.x, point.y, point.z, 1.0);
    if clip.w <= 0.0 {
        return None;
    }
    let x = f64::from(clip.x / clip.w);
    let y = f64::from(clip.y / clip.w);
    Some((
        (x * 0.5 + 0.5) * f64::from(size.0),
        (0.5 - y * 0.5) * f64::from(size.1),
    ))
}

impl Floaties {
    /// Set the movie's message symbol and stage size, once for the HUD on display. The stage size is
    /// the design size the movie places its floaties with, so positions are stage pixels.
    fn ensure(&mut self, hud: &mut GuiManager) -> Result<()> {
        if self.ready {
            return Ok(());
        }
        let stage = hud
            .stage_of(LAYER)
            .ok_or_else(|| anyhow::anyhow!("the floaty layer is not on the HUD"))?;
        let vm = hud
            .vm_of(LAYER)
            .ok_or_else(|| anyhow::anyhow!("the floaty layer is not on the HUD"))?;
        let Value::Object(layer) = vm
            .get_variable("FloatyLayer")
            .map_err(|e| anyhow::anyhow!("FloatyLayer: {e}"))?
        else {
            anyhow::bail!("FloatyLayer is not an object");
        };
        let set =
            |vm: &mut flash::avm::Vm, target: flash::avm::ObjectId, name: &str, value: Value| {
                vm.set_member(target, name, value)
                    .map_err(|e| anyhow::anyhow!("{name}: {e}"))
            };
        let Value::Object(names) = vm
            .get_member(layer, "FloatySymbolNames")
            .map_err(|e| anyhow::anyhow!("FloatySymbolNames: {e}"))?
        else {
            anyhow::bail!("FloatySymbolNames is not an array");
        };
        for (constant, symbol, class) in SYMBOLS {
            set(vm, layer, constant, number(symbol))?;
            set(vm, names, &format!("{symbol}"), Value::String(class.into()))?;
        }
        set(vm, layer, "OriginalStageWidth", number(f64::from(stage.0)))?;
        set(vm, layer, "OriginalStageHeight", number(f64::from(stage.1)))?;
        // The movie's placement reads the stage size through a register that is not the layer, so the
        // size is also a global and a root variable (as the popup layer's is, see `GuiManager`)
        vm.set_global("OriginalStageWidth", number(f64::from(stage.0)))
            .map_err(|e| anyhow::anyhow!("OriginalStageWidth: {e}"))?;
        vm.set_global("OriginalStageHeight", number(f64::from(stage.1)))
            .map_err(|e| anyhow::anyhow!("OriginalStageHeight: {e}"))?;
        vm.set_variable("OriginalStageWidth", number(f64::from(stage.0)))
            .map_err(|e| anyhow::anyhow!("OriginalStageWidth: {e}"))?;
        vm.set_variable("OriginalStageHeight", number(f64::from(stage.1)))
            .map_err(|e| anyhow::anyhow!("OriginalStageHeight: {e}"))?;
        self.ready = true;
        Ok(())
    }

    /// Show a floaty message above its object. The floaty is placed on the next [`Floaties::place`].
    pub fn message(&mut self, hud: &mut GuiManager, message: &FloatyMessage) -> Result<()> {
        self.ensure(hud)?;
        self.next += 1;
        let id = self.next;
        let life = if message.duration > 0.0 {
            message.duration
        } else {
            DEFAULT_SECONDS
        };
        hud.call_object(
            LAYER,
            "FloatyLayer",
            "CreateFloaty",
            &[number(f64::from(id)), number(FLOATY_SYMBOL_MESSAGE)],
        )?;
        hud.call_object(
            LAYER,
            "FloatyLayer",
            "DisplayFloatyMessage",
            &[
                number(f64::from(id)),
                Value::String(message.text.as_str().into()),
                number(f64::from(message.style)),
                number(f64::from(message.colour)),
                number(f64::from(message.duration)),
            ],
        )?;
        hud.call_object(LAYER, "FloatyLayer", "ShowFloaty", &[number(f64::from(id))])?;
        self.live.push(Live {
            id,
            object: message.object,
            age: 0.0,
            life,
        });
        while self.live.len() > MAX {
            let oldest = self.live.remove(0);
            let _ = self.destroy(hud, oldest.id);
        }
        Ok(())
    }

    /// Show a status message on the status line (`FloatyLayer.DisplayStatusMessage`).
    pub fn status(&mut self, hud: &mut GuiManager, message: &StatusMessage) -> Result<()> {
        self.ensure(hud)?;
        hud.call_object(
            LAYER,
            "FloatyLayer",
            "DisplayStatusMessage",
            &[
                Value::String(message.text.as_str().into()),
                number(f64::from(message.colour)),
            ],
        )?;
        Ok(())
    }

    fn destroy(&mut self, hud: &mut GuiManager, id: u32) -> Result<()> {
        hud.call_object(
            LAYER,
            "FloatyLayer",
            "DestroyFloaty",
            &[number(f64::from(id))],
        )?;
        Ok(())
    }

    /// Age the floaties by `dt` seconds, remove the expired ones, and place the rest at their objects'
    /// heads on screen this frame. A floaty whose object is gone or behind the camera is not moved.
    pub fn place(
        &mut self,
        hud: &mut GuiManager,
        world: &World,
        camera: &Camera,
        size: (u32, u32),
        dt: f32,
    ) {
        if self.live.is_empty() || !self.ready {
            return;
        }
        for live in &mut self.live {
            live.age += dt;
        }
        let (expired, live): (Vec<Live>, Vec<Live>) = std::mem::take(&mut self.live)
            .into_iter()
            .partition(|l| l.age >= l.life + FADE);
        self.live = live;
        for gone in expired {
            let _ = self.destroy(hud, gone.id);
        }
        let Some(fit) = hud.fit_of(LAYER, size) else {
            return;
        };
        let aspect = crate::options_file::view_aspect(size);
        let view = camera.view_proj(aspect);
        for index in 0..self.live.len() {
            let (id, target) = (self.live[index].id, self.live[index].object);
            let Some(object) = world.object(target) else {
                continue;
            };
            let [x, y, z] = object.position;
            let head = Vec3::new(x, y, z + HEAD_HEIGHT);
            let Some(at) = project(&view, size, head) else {
                continue;
            };
            // SetFloatyPosition adds (OriginalStageSize - Stage.size) / 2 itself.
            // Pass viewport-relative coordinates, without applying that offset twice.
            let (sx, sy) = (at.0 / f64::from(fit.scale), at.1 / f64::from(fit.scale));
            // The floaties of the object that came after this one are at its head, so this one rises above them
            let newer = self.live[index + 1..]
                .iter()
                .filter(|l| l.object == target)
                .count();
            let offset = newer as f64 * STACK;
            let r = hud.call_object(
                LAYER,
                "FloatyLayer",
                "SetFloatyPosition",
                &[
                    number(f64::from(id)),
                    number(sx),
                    number(sy),
                    number(0.0),
                    number(1.0),
                    number(1.0),
                    number(offset),
                ],
            );
            if let Err(e) = r {
                eprintln!("error: floaty {id} not placed: {e:#}");
            }
        }
    }

    /// Feed the stats floaties for this frame (names and health bars over the creatures; see
    /// [`dragonage::screens_backend::stats_floaty`] for the rule). `enabled` is false while a conversation, a cutscene or a
    /// GUI screen has the game (the engine shows them only in the game modes 0, 1 and 12): all of them are hidden then.
    /// A creature's plate (name and bar) is up while it is pointed at or every plate is up (`pointing`); without one a
    /// hostile keeps only its bar. A floaty is shown while its point is on screen; its values are sent to the movie
    /// only when they changed.
    pub fn stats(
        &mut self,
        hud: &mut GuiManager,
        world: &mut World,
        camera: &Camera,
        size: (u32, u32),
        enabled: bool,
        pointing: Pointing,
        actor_height: &dyn Fn(ObjectId) -> Option<f32>,
    ) {
        if hud.stage_of(LAYER).is_none() || self.ensure(hud).is_err() {
            return;
        }
        let entries = if enabled {
            world.stats_floaties()
        } else {
            Vec::new()
        };
        if std::env::var_os("ORIGINS_FLOATY_LOG").is_some() && self.logged != entries {
            for e in &entries {
                if !self.logged.contains(e) {
                    let (resref, strref) = world.object(e.object).map_or((String::new(), 0), |o| {
                        (o.resref.clone(), o.loc_name.str_ref)
                    });
                    eprintln!(
                        "stats floaty {:?} {resref} (name string {strref}) {:?} flags {} health {}/{} rank {}",
                        e.object, e.name, e.flags, e.current, e.total, e.rank
                    );
                }
            }
            self.logged = entries.clone();
        }
        // The creatures that lost their floaty
        let gone: Vec<ObjectId> = self
            .stats
            .keys()
            .copied()
            .filter(|id| !entries.iter().any(|e| e.object == *id))
            .collect();
        for object in gone {
            if let Some(live) = self.stats.remove(&object) {
                let _ = self.destroy(hud, live.id);
            }
        }
        let Some(fit) = hud.fit_of(LAYER, size) else {
            return;
        };
        let aspect = crate::options_file::view_aspect(size);
        let view = camera.view_proj(aspect);
        for mut entry in entries {
            // The plate (name and bar) is up for the creature pointed at, or for all while Tab is held; without one a
            // creature is drawn only when `shown_flags` keeps something of it
            let drawn = shown_flags(
                entry.flags,
                plate_shown(
                    pointing.hovered == Some(entry.object),
                    pointing.highlighting,
                ),
            );
            if let Some(flags) = drawn {
                entry.flags = flags;
            }
            // Use the model's authored height for both its plate and the camera visibility ray.
            // A tracked model is required, matching the engine's floaty creation rule.
            let anchor = actor_height(entry.object).and_then(|height| {
                world
                    .object(entry.object)
                    .map(|o| Vec3::from(o.position) + Vec3::Z * height.max(0.1))
            });
            let at = anchor.and_then(|p| project(&view, size, p + Vec3::Z * STATS_RAISE));
            let on_screen = at.is_some_and(|(x, y)| {
                x >= 0.0 && y >= 0.0 && x <= f64::from(size.0) && y <= f64::from(size.1)
            });
            let unobstructed = if drawn.is_some() && on_screen {
                anchor.is_some_and(|p| {
                    let ray = p - camera.eye;
                    let length = ray.length();
                    world
                        .area_collision()
                        .and_then(|c| {
                            c.ray_cast_groups(
                                camera.eye.to_array(),
                                ray.to_array(),
                                dragonage::physics::group::SIGHT,
                            )
                        })
                        .is_none_or(|hit| hit.distance + 0.1 >= length)
                })
            } else {
                false
            };
            let visible = drawn.is_some() && on_screen && unobstructed;
            if !self.stats.contains_key(&entry.object) {
                self.next += 1;
                let id = self.next;
                let made = hud.call_object(
                    LAYER,
                    "FloatyLayer",
                    "CreateFloaty",
                    &[number(f64::from(id)), number(FLOATY_SYMBOL_STATS)],
                );
                if let Err(e) = made {
                    eprintln!("error: stats floaty not made: {e:#}");
                    return;
                }
                self.stats.insert(
                    entry.object,
                    StatsLive {
                        id,
                        last: None,
                        shown: false,
                        frames: 0,
                    },
                );
            }
            let Some(live) = self.stats.get_mut(&entry.object) else {
                continue;
            };
            let id = live.id;
            if live.frames < STATS_SETTLE {
                live.frames += 1;
                continue;
            }
            if live.last.as_ref() != Some(&entry) {
                let r = update_stats_meter(hud, id, &entry);
                if let Err(e) = r {
                    eprintln!("error: stats floaty {id} not updated: {e:#}");
                }
                live.last = Some(entry.clone());
            }
            if let (true, Some(at)) = (visible, at) {
                let (sx, sy) = (at.0 / f64::from(fit.scale), at.1 / f64::from(fit.scale));
                let r = hud.call_object(
                    LAYER,
                    "FloatyLayer",
                    "SetFloatyPosition",
                    &[
                        number(f64::from(id)),
                        number(sx),
                        number(sy),
                        number(0.0),
                        number(1.0),
                        number(1.0),
                        number(0.0),
                    ],
                );
                if let Err(e) = r {
                    eprintln!("error: stats floaty {id} not placed: {e:#}");
                }
            }
            if visible != live.shown {
                let method = if visible { "ShowFloaty" } else { "HideFloaty" };
                let _ = hud.call_object(LAYER, "FloatyLayer", method, &[number(f64::from(id))]);
                live.shown = visible;
            }
        }
    }

    /// Set the layer's pause state, which the movie shows as its PAUSED border and text. `Client.UserPaused` (the exe writes
    /// it at 0x5dc9b2) is set first: the movie's observer of `Client.Paused` reads it to pick the intro, the outro or the
    /// first frame (`PauseBorder_mc` and `PauseIndicator_mc`, `gfx-as floatylayer`).
    pub fn pause(hud: &mut GuiManager, paused: bool, user_paused: bool) {
        hud.set_value_of(
            LAYER,
            "Client.UserPaused",
            flash::avm::HostValue::Number(if user_paused { 1.0 } else { 0.0 }),
        );
        hud.set_value_of(
            LAYER,
            "Client.Paused",
            flash::avm::HostValue::Number(if paused { 1.0 } else { 0.0 }),
        );
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use super::*;
    use crate::gui_manager::Requests;

    /// A floaty message makes the movie's clip, and shows it (`ShowFloaty`).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_floaty_message_is_made_and_shown() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let requests = Rc::new(RefCell::new(Requests::default()));
        let mut hud = GuiManager::new(Arc::new(rm), &names, requests).unwrap();
        hud.push(LAYER).unwrap();
        for _ in 0..3 {
            hud.update(17);
        }
        let mut floaties = Floaties::default();
        let message = FloatyMessage {
            object: ObjectId(1),
            text: "Miss!".to_string(),
            style: 1,
            colour: 0xFF_FFFF,
            duration: 1.0,
        };
        floaties.message(&mut hud, &message).unwrap();
        let status = StatusMessage {
            text: "You gained 10 experience".to_string(),
            colour: 0xFF_FFFF,
        };
        floaties.status(&mut hud, &status).unwrap();
        let vm = hud.vm_of(LAYER).unwrap();
        assert!(matches!(
            vm.get_variable("FloatyLayer.m_mapFloaties.1._visible"),
            Ok(Value::Boolean(true))
        ));
    }

    /// A stats floaty is made, told its name, health and flags, shown, and its name and bar appear in the movie.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_stats_floaty_shows_its_name_and_health_bar() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let requests = Rc::new(RefCell::new(Requests::default()));
        let mut hud = GuiManager::new(Arc::new(rm), &names, requests).unwrap();
        hud.push(LAYER).unwrap();
        for _ in 0..3 {
            hud.update(17);
        }
        let mut floaties = Floaties::default();
        floaties.ensure(&mut hud).unwrap();
        hud.call_object(
            LAYER,
            "FloatyLayer",
            "CreateFloaty",
            &[number(9.0), number(FLOATY_SYMBOL_STATS)],
        )
        .unwrap();
        for _ in 0..3 {
            hud.update(17);
        }
        let mut stats = StatsFloaty {
            object: ObjectId::INVALID,
            flags: 35,
            name: "Hurlock".into(),
            current: 40,
            total: 100,
            rank: 2,
        };
        update_stats_meter(&mut hud, 9, &stats).unwrap();
        let fill = "FloatyLayer.m_mapFloaties.9.HealthBar_mc._currentframe";
        let damaged = hud.vm_of(LAYER).unwrap().get_variable(fill).unwrap();
        assert!(matches!(damaged, Value::Number(n) if n > 1.0), "{damaged:?}");
        stats.current = 115;
        stats.total = 115;
        update_stats_meter(&mut hud, 9, &stats).unwrap();
        let full = hud.vm_of(LAYER).unwrap().get_variable(fill).unwrap();
        assert!(matches!(full, Value::Number(1.0)), "{full:?}");
        hud.call_object(
            LAYER,
            "FloatyLayer",
            "SetFloatyPosition",
            &[
                number(9.0),
                number(400.0),
                number(300.0),
                number(0.0),
                number(1.0),
                number(1.0),
                number(0.0),
            ],
        )
        .unwrap();
        hud.call_object(LAYER, "FloatyLayer", "ShowFloaty", &[number(9.0)])
            .unwrap();
        for _ in 0..3 {
            hud.update(17);
        }
        let vm = hud.vm_of(LAYER).unwrap();
        assert!(matches!(
            vm.get_variable("FloatyLayer.m_mapFloaties.9._visible"),
            Ok(Value::Boolean(true))
        ));
        for part in ["Name_mc", "HealthBar_mc"] {
            assert!(
                matches!(
                    vm.get_variable(&format!("FloatyLayer.m_mapFloaties.9.{part}._visible")),
                    Ok(Value::Boolean(true))
                ),
                "{part} is shown"
            );
        }
        // The movie itself offsets positions when the visible stage exceeds its design size.
        // A world point should land at the same device pixel after the drawing fit is applied.
        let size = (3024, 1964);
        hud.set_viewport_scale(size, 2.0);
        let fit = hud.fit_of(LAYER, size).unwrap();
        let pixel = (1500.0, 700.0);
        hud.call_object(
            LAYER,
            "FloatyLayer",
            "SetFloatyPosition",
            &[
                number(9.0),
                number(pixel.0 / f64::from(fit.scale)),
                number(pixel.1 / f64::from(fit.scale)),
                number(0.0), number(1.0), number(1.0), number(0.0),
            ],
        ).unwrap();
        let vm = hud.vm_of(LAYER).unwrap();
        let Value::Number(x) = vm.get_variable("FloatyLayer.m_mapFloaties.9._x").unwrap() else {
            panic!("floaty x is not a number");
        };
        let device_x = x * f64::from(fit.scale) + f64::from(fit.offset.0);
        assert!((device_x - pixel.0).abs() < 1.0, "floaty landed at {device_x}");
    }
}
