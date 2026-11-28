//! Projectiles the scripts fire: `FireProjectile` (193), `FireHomingProjectile` (370) and
//! `SetProjectileImpactEvent` (371).
//!
//! The engine (handler 0x661c70, ROUTINES.md 193) makes a projectile object (factory 0x679670: type row +0x4a4, start
//! +0x4d0, end +0x4e0, homing target +0x4c0, launcher +0x4c4) and the physics step flies it; the event the script set
//! (0x661e50, stored at +0x4f4) is signalled when it lands. For script-fired projectiles, this uses a straight
//! flight at the `PRJ_base` row's speed (`TopSpeed`, else `InitialSpeed`, else 30 m/s; the ballistic arc of the
//! ballista and catapult rows is not modelled), a hit when the projectile is within [`HIT_RADIUS`] of its aim point
//! (the homing target's position, or the end point), and the impact event delivered to the event's creator (the
//! script that fired it), else to the launcher, and it runs the script that set it (`den360cr_caladrius`,
//! `orz530cr_spider_queen`, `placeable_core` and the spell scripts all handle their own 50006 to 50009 and 90210 events;
//! a drain life, death magic or chain lightning cast has its effect only in that branch). An ability's built-in projectile
//! carries the cast outcome (`0x6b72a2`) and dispatches ABILITY_CAST_IMPACT when it lands (`0x7e89f0` → `0x7e71c0`).
//! It uses the table's initial speed, acceleration and speed bounds (`0x7e9170`). The window draws the row's model
//! on the projectile object (`take_projectile_requests`).

use std::time::Duration;

use nwscript::ObjectId;

use crate::abilities::AbilityUse;
use crate::det::HashMap;
use crate::events::{Event, EventType};
use crate::world::{object_type, Object, World};

/// How near the aim point counts as a hit (metres).
const HIT_RADIUS: f32 = 0.3;
/// Straight ability projectile's endpoint tolerance (0x7e95a3, float at 0xb23a4c).
const CAST_HIT_RADIUS: f32 = 0.01;
/// A projectile that has not landed after this many seconds is dropped (the engine's `ImpactTimeout` column is per row).
const MAX_FLIGHT_SECONDS: f32 = 10.0;
/// The speed when the row names none.
const DEFAULT_SPEED: f32 = 30.0;
/// A homing projectile aims at the target's chest, not its feet (GUESSED).
const AIM_HEIGHT: f32 = 1.0;

struct Projectile {
    to: [f32; 3],
    homing: ObjectId,
    launcher: ObjectId,
    speed: f32,
    age: f32,
    /// The event, and the script that set it: the event runs that script again on the landing (the spell scripts
    /// handle their own 90210 branch).
    event: Option<(Event, String)>,
    cast: Option<ProjectileCast>,
}

struct ProjectileCast {
    usage: AbilityUse,
    impact: Event,
    launched: Duration,
    min_speed: f32,
    max_speed: f32,
    acceleration: f32,
}

/// A projectile model the window should fly on the projectile object `object` for `length` seconds.
pub struct ProjectileRequest {
    pub object: ObjectId,
    pub model: String,
    pub length: f32,
}

#[derive(Default)]
pub(crate) struct State {
    flying: HashMap<ObjectId, Projectile>,
    requests: Vec<ProjectileRequest>,
    /// Projectile IDs and world positions at the actual landing, for their visual cessation.
    landings: Vec<(ObjectId, [f32; 3])>,
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).powi(2))
        .sum::<f32>()
        .sqrt()
}

impl World {
    /// Fire projectile row `row` from `from` to `to`, or after `homing` when that is an object. Returns the projectile
    /// object.
    pub(crate) fn fire_projectile(
        &mut self,
        row: i32,
        from: [f32; 3],
        to: [f32; 3],
        homing: ObjectId,
        launcher: ObjectId,
    ) -> ObjectId {
        let area = self
            .object(launcher)
            .and_then(|o| o.area)
            .or(self.current_area);
        let speed = self.projectile_speed(row);
        let mut object = Object::new(object_type::PROJECTILE, "projectile");
        object.area = area;
        object.position = from;
        object.active = true;
        let id = self.insert(object);
        let aim = self.projectile_aim(to, homing);
        let length = (distance(from, aim) / speed).clamp(0.05, MAX_FLIGHT_SECONDS);
        if let Some(model) = self.projectile_model(row) {
            self.projectiles.requests.push(ProjectileRequest {
                object: id,
                model,
                length,
            });
        }
        self.projectiles.flying.insert(
            id,
            Projectile {
                to,
                homing,
                launcher,
                speed,
                age: 0.0,
                event: None,
                cast: None,
            },
        );
        id
    }

    /// The built-in ability projectile carries the result record copied at launch (0x6b72a2).
    pub(crate) fn set_projectile_cast(
        &mut self,
        id: ObjectId,
        row: i32,
        usage: AbilityUse,
        impact: Event,
    ) {
        let rm = self.resources.clone();
        let speeds = self.script.twodas.merged(&rm, "PRJ_").and_then(|table| {
            let r = table.find_row("ID", &row.to_string())?;
            Some([
                r.float("InitialSpeed"),
                r.float("MinSpeed"),
                r.float("TopSpeed"),
                r.float("Acceleration"),
            ])
        });
        let launched = self.now();
        if let Some(projectile) = self.projectiles.flying.get_mut(&id) {
            let [initial, min, max, acceleration] = speeds.unwrap_or([0.0; 4]);
            let min_speed = min.max(0.0);
            let max_speed = if max > 0.0 { max } else { projectile.speed }.max(min_speed);
            if initial > 0.0 {
                projectile.speed = initial.clamp(min_speed, max_speed);
            }
            projectile.cast = Some(ProjectileCast {
                usage,
                impact,
                launched,
                min_speed,
                max_speed,
                acceleration,
            });
            if let Some(request) = self
                .projectiles
                .requests
                .last_mut()
                .filter(|r| r.object == id)
            {
                // The view drops this model when its moving object is gone. Keep it alive
                // through the real flight, including acceleration and a moving target.
                request.length = MAX_FLIGHT_SECONDS;
            }
        }
    }

    /// `SetProjectileImpactEvent`: the event to signal when the projectile lands. Nothing for a projectile that has
    /// landed already.
    pub(crate) fn set_projectile_impact_event(
        &mut self,
        id: ObjectId,
        event: Event,
        script: String,
    ) {
        if let Some(projectile) = self.projectiles.flying.get_mut(&id) {
            projectile.event = Some((event, script));
        }
    }

    /// The projectile models to fly now (the window drains this each frame).
    pub fn take_projectile_requests(&mut self) -> Vec<ProjectileRequest> {
        std::mem::take(&mut self.projectiles.requests)
    }

    /// Take projectile landings once, so the view can play the authored impact at that position.
    pub fn take_projectile_landings(&mut self) -> Vec<(ObjectId, [f32; 3])> {
        std::mem::take(&mut self.projectiles.landings)
    }

    /// Whether `id` is a projectile still in the air.
    pub fn projectile_in_flight(&self, id: ObjectId) -> bool {
        self.projectiles.flying.contains_key(&id)
    }

    fn projectile_aim(&self, to: [f32; 3], homing: ObjectId) -> [f32; 3] {
        match self.object(homing) {
            Some(o) => [o.position[0], o.position[1], o.position[2] + AIM_HEIGHT],
            None => to,
        }
    }

    fn projectile_speed(&mut self, row: i32) -> f32 {
        let rm = self.resources.clone();
        let Some(table) = self.script.twodas.merged(&rm, "PRJ_") else {
            return DEFAULT_SPEED;
        };
        let Some(r) = table.find_row("ID", &row.to_string()) else {
            return DEFAULT_SPEED;
        };
        [r.float("TopSpeed"), r.float("InitialSpeed")]
            .into_iter()
            .find(|&s| s > 1.0)
            .unwrap_or(DEFAULT_SPEED)
    }

    /// Advance the projectiles by `dt`: fly each towards its aim point, and land it (signal its event, remove the
    /// object) once it is there or has flown too long.
    pub(crate) fn tick_projectiles(&mut self, dt: f32) {
        if self.projectiles.flying.is_empty() {
            return;
        }
        let ids: Vec<ObjectId> = self.projectiles.flying.keys().copied().collect();
        let now = self.now();
        for id in ids {
            let Some(p) = self.projectiles.flying.get_mut(&id) else {
                continue;
            };
            let reach = if let Some(cast) = &p.cast {
                // Actions run before projectiles. The creation tick's elapsed time belonged to
                // the cast, and cannot also move the newly launched projectile.
                if now == cast.launched {
                    continue;
                }
                p.speed = (p.speed + cast.acceleration * dt).clamp(cast.min_speed, cast.max_speed);
                p.speed * dt + CAST_HIT_RADIUS
            } else {
                (p.speed * dt).max(HIT_RADIUS)
            };
            p.age += dt;
            let (to, homing, speed, age) = (p.to, p.homing, p.speed, p.age);
            let Some(here) = self.object(id).map(|o| o.position) else {
                self.projectiles.flying.remove(&id);
                continue;
            };
            let aim = self.projectile_aim(to, homing);
            let left = distance(here, aim);
            let step = speed * dt;
            let landed = left <= reach || age >= MAX_FLIGHT_SECONDS;
            let position = if landed || left <= f32::EPSILON {
                aim
            } else {
                let k = step / left;
                [
                    here[0] + (aim[0] - here[0]) * k,
                    here[1] + (aim[1] - here[1]) * k,
                    here[2] + (aim[2] - here[2]) * k,
                ]
            };
            if let Some(o) = self.object_mut(id) {
                o.position = position;
            }
            if landed {
                self.land_projectile(id);
            }
        }
    }

    fn land_projectile(&mut self, id: ObjectId) {
        let Some(p) = self.projectiles.flying.remove(&id) else {
            return;
        };
        if let Some(position) = self.object(id).map(|o| o.position) {
            if self.projectiles.landings.len() < 4096 {
                self.projectiles.landings.push((id, position));
            }
        }
        if let Some((mut event, script)) = p.event {
            let to = if self.contains(event.creator) {
                event.creator
            } else {
                p.launcher
            };
            if self.contains(to) {
                if event.target == ObjectId::INVALID {
                    event.target = to;
                }
                event.receiver = to;
                self.signal_event(event, (!script.is_empty()).then_some(script));
            }
        } else if let Some(mut cast) = p.cast {
            if self.contains(p.launcher) {
                if let Some(position) = self.object(id).map(|o| o.position) {
                    cast.impact
                        .variables
                        .set("location:0", nwscript::Variable::Vector(position));
                }
                debug_assert_eq!(cast.impact.event_type, EventType::ABILITY_CAST_IMPACT);
                self.complete_ability_impact(p.launcher, &cast.usage, cast.impact);
            }
        }
        self.destroy_object(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EventType;
    use crate::world::test_world;

    #[test]
    fn a_projectile_flies_and_lands_with_its_event() {
        let mut world = test_world();
        let shooter = world.create_fake_pc();
        let target = world.create_fake_pc();
        world.object_mut(target).unwrap().position = [10.0, 0.0, 0.0];
        let id = world.fire_projectile(1, [0.0; 3], [0.0; 3], target, shooter);
        assert!(world.projectile_in_flight(id));
        let event = Event::new(EventType(50007), shooter, target);
        world.set_projectile_impact_event(id, event, String::new());
        world.tick_projectiles(0.1);
        let x = world.object(id).unwrap().position[0];
        assert!(x > 0.0 && x < 10.0, "in the air at {x}");
        for _ in 0..40 {
            world.tick_projectiles(0.1);
        }
        assert!(!world.projectile_in_flight(id));
        assert!(!world.contains(id), "the landed projectile is gone");
        assert_eq!(
            world.take_projectile_landings(),
            vec![(id, [10.0, 0.0, 1.0])]
        );
        assert!(world.take_projectile_landings().is_empty());
        let pending = world.queue.pop_signal().expect("the impact event");
        assert_eq!(pending.event.event_type, EventType(50007));
        assert_eq!(pending.event.recipient(), shooter);
        assert_eq!(pending.event.target, target);
    }
}
