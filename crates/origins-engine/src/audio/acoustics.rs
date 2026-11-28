//! Derive a listener's room response from the same static surfaces and material IDs used by the game.

use dragonage::physics::Collision;
use media::reverb::{ReverbParams, RoomReflection, ROOM_REFLECTIONS};

const RANGE: f32 = 24.0;
const SPEED_OF_SOUND: f32 = 343.0;
const PROBE_INTERVAL: f32 = 0.32;
const DIAGONAL: f32 = std::f32::consts::FRAC_1_SQRT_2;
// The first six directions form opposite pairs. The diagonals check whether the sides are enclosed.
const DIRECTIONS: [[f32; 3]; 10] = [
    [1.0, 0.0, 0.0],
    [-1.0, 0.0, 0.0],
    [0.0, 1.0, 0.0],
    [0.0, -1.0, 0.0],
    [0.0, 0.0, 1.0],
    [0.0, 0.0, -1.0],
    [DIAGONAL, DIAGONAL, 0.0],
    [-DIAGONAL, DIAGONAL, 0.0],
    [DIAGONAL, -DIAGONAL, 0.0],
    [-DIAGONAL, -DIAGONAL, 0.0],
];

type SurfaceHit = (f32, u32);

/// Approximate absorption at mid and high frequencies. Material IDs from sound_movement_footsteps.
fn absorption(material: u32) -> [f32; 2] {
    match material {
        1 | 12 => [0.14, 0.20],         // Solid and hollow wood
        2 | 6 | 9 | 14 => [0.23, 0.43], // Sand, dirt, mud, gravel
        3 | 4 | 11 => [0.38, 0.62],     // Leaves, grass, snow
        5 | 10 => [0.07, 0.10],         // Stone and ice
        7 | 8 => [0.04, 0.07],          // Water
        15 => [0.36, 0.66],             // Carpet
        _ => [0.15, 0.23],
    }
}

/// A localized architectural preset is evidence of an indoor room on mixed indoor/outdoor maps.
pub(super) fn indoor_preset(name: &str) -> bool {
    name.split_ascii_whitespace().any(|word| {
        [
            "room",
            "chamber",
            "hall",
            "auditorium",
            "corridor",
            "bathroom",
            "cave",
        ]
        .iter()
        .any(|class| word.eq_ignore_ascii_case(class))
    })
}

#[derive(Default)]
pub(super) struct RoomProbe {
    until_next: f32,
    last_position: Option<[f32; 3]>,
    indoor_zone: bool,
    room: Option<Room>,
}

impl RoomProbe {
    pub(super) fn update(
        &mut self,
        collision: &Collision,
        at: [f32; 3],
        dt: f32,
        indoor_zone: bool,
    ) {
        self.until_next -= dt;
        if indoor_zone == self.indoor_zone
            && (self.until_next > 0.0
                || self.last_position.is_some_and(|last| {
                    last.iter()
                        .zip(at)
                        .map(|(a, b)| (a - b).powi(2))
                        .sum::<f32>()
                        < 0.45_f32.powi(2)
                }))
        {
            return;
        }
        self.until_next = PROBE_INTERVAL;
        self.last_position = Some(at);
        self.indoor_zone = indoor_zone;
        let ear = [at[0], at[1], at[2] + 1.3];
        let hits = DIRECTIONS.map(|direction| collision.acoustic_surface(ear, direction, RANGE));
        let ceiling = if hits[4].is_none() {
            collision
                .acoustic_room_top(ear, indoor_zone)
                .map(|top| top - ear[2])
        } else {
            None
        };
        self.room = Room::from_hits(hits, ceiling);
        super::audio_log(|| {
            format!(
                "acoustic probe at {at:?}: {hits:?}, room top {ceiling:?}, response {:?}",
                self.room
                    .as_ref()
                    .map(|room| (room.extents, room.decay, room.enclosure))
            )
        });
    }

    pub(super) fn response(&self, preset: Option<ReverbParams>) -> Option<ReverbParams> {
        self.room
            .as_ref()
            .map_or(preset, |room| Some(room.response(preset)))
    }
}

struct Room {
    extents: [f32; 3],
    decay: f32,
    hf_ratio: f32,
    enclosure: f32,
    reflections: [RoomReflection; ROOM_REFLECTIONS],
}

impl Room {
    fn from_hits(
        hits: [Option<SurfaceHit>; DIRECTIONS.len()],
        room_top: Option<f32>,
    ) -> Option<Self> {
        let horizontal = hits[..4].iter().chain(&hits[6..]).flatten().count();
        let floor = hits[5]?;
        // A roof or an authored indoor room, together with lateral enclosure, distinguishes a
        // room from outdoor walls and the collision around the edges of outdoor maps.
        if horizontal < 5 || (hits[4].is_none() && (horizontal < 6 || room_top.is_none())) {
            return None;
        }
        let enclosure = horizontal as f32 / 8.0;
        let distance = |hit: Option<SurfaceHit>| hit.map_or(RANGE, |(distance, _)| distance);
        let width = (distance(hits[0]) + distance(hits[1])).max(1.0);
        let depth = (distance(hits[2]) + distance(hits[3])).max(1.0);
        // The authored bound can include an entire tower. Use it as a ceiling on the estimate,
        // and use a reflection from above only when there is a surface hit there.
        let roof = hits[4].unwrap_or_else(|| {
            let inferred_height = ((width * depth).sqrt() * 0.45).clamp(2.2, 16.0);
            let above_ear = (inferred_height - floor.0).max(0.8);
            (room_top.unwrap_or(above_ear).min(above_ear), 0)
        });
        let extents = [width, depth, (roof.0 + floor.0).max(1.0)];
        let surfaces = [
            [hits[0], hits[1]],
            [hits[2], hits[3]],
            [Some(roof), Some(floor)],
        ];
        let mut losses = [0.0; 2];
        for (extent, pair) in extents.into_iter().zip(surfaces) {
            for surface in pair {
                let loss = surface.map_or([0.85; 2], |(_, material)| absorption(material));
                for (total, coefficient) in losses.iter_mut().zip(loss) {
                    // Collision material IDs do not include furnishings or other diffuse losses.
                    *total += (coefficient + 0.07) / extent;
                }
            }
        }
        // Sabine's volume / equivalent absorption area for opposing pairs of surfaces.
        let decay = (0.161 / losses[0]).clamp(0.20, 3.2);
        let hf_ratio = (losses[0] / losses[1]).clamp(0.35, 1.0);
        let reflections = std::array::from_fn(|i| {
            let Some((distance, material)) = hits[i] else {
                return RoomReflection::default();
            };
            let reflected = (1.0 - absorption(material)[0]).sqrt();
            let gain = reflected * (1.0 - distance / RANGE) / (1.0 + 0.35 * distance);
            // Opposing surfaces have complementary stereo weights to keep the room diffuse
            // while the listener's view changes.
            let gains = if i % 2 == 0 { [1.0, 0.65] } else { [0.65, 1.0] };
            RoomReflection {
                delay: 2.0 * distance / SPEED_OF_SOUND,
                gain: gains.map(|weight| weight * gain),
            }
        });
        Some(Self {
            extents,
            decay,
            hf_ratio,
            enclosure,
            reflections,
        })
    }

    fn response(&self, preset: Option<ReverbParams>) -> ReverbParams {
        let mut params = preset.unwrap_or_else(|| ReverbParams::from_eax(1.0, 0.75, -1700, 0));
        // Keep a little of the sound designer's preset, with observed geometry supplying most
        // of the decay. The authored diffuse level still sets the room's overall scale.
        params.decay_time = (0.30 * params.decay_time.min(4.0) + 0.70 * self.decay)
            * (0.75 + 0.25 * self.enclosure);
        params.decay_hf_ratio =
            (0.25 * params.decay_hf_ratio + 0.75 * self.hf_ratio).clamp(0.35, 1.0);
        params.wet *= 0.35 + 0.35 * self.enclosure;
        params.room_hf =
            (params.room_hf as f32 * 0.4 - (1.0 - self.hf_ratio) * 1300.0).round() as i32;
        let early = (0.065 + params.reflection_gain * 0.25).min(0.14) * self.enclosure;
        params.with_room_reflections(self.reflections.map(|mut tap| {
            tap.gain = tap.gain.map(|gain| early * gain);
            tap
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_changes_reflection_time_and_material_changes_decay() {
        let small = Room::from_hits([Some((2.0, 5)); DIRECTIONS.len()], None).unwrap();
        let large_stone = Room::from_hits([Some((6.0, 5)); DIRECTIONS.len()], None).unwrap();
        let large_carpeted = Room::from_hits([Some((6.0, 15)); DIRECTIONS.len()], None).unwrap();
        assert!((large_stone.reflections[0].delay - small.reflections[0].delay * 3.0).abs() < 1e-6);
        assert!(large_stone.decay > small.decay * 2.5);
        assert!(large_carpeted.decay < large_stone.decay * 0.5);
        assert!(large_carpeted.hf_ratio < large_stone.hf_ratio);
        assert!(large_carpeted.reflections[0].gain[0] < large_stone.reflections[0].gain[0]);
    }

    #[test]
    fn open_air_and_isolated_overhangs_keep_the_authored_response() {
        let wall = Some((2.0, 5));
        let floor = Some((1.3, 4));
        let mut hits = [wall; DIRECTIONS.len()];
        hits[4] = None;
        assert!(Room::from_hits(hits, None).is_none());
        let bounded_room = Room::from_hits(hits, Some(4.0)).unwrap();
        assert_eq!(bounded_room.reflections[4].gain, [0.0; 2]);
        assert!(bounded_room.extents[2] < 6.0);
        let mut hits = [None; DIRECTIONS.len()];
        hits[4] = wall;
        hits[5] = floor;
        assert!(Room::from_hits(hits, None).is_none());
        assert!(indoor_preset("DA custom large chamber"));
        assert!(indoor_preset("Concert Hall"));
        assert!(!indoor_preset("Psychotic"));
        assert!(!indoor_preset("Mountains"));
        let preset = ReverbParams::from_eax(2.0, 0.7, -850, 0);
        assert_eq!(RoomProbe::default().response(Some(preset)), Some(preset));
        assert_eq!(RoomProbe::default().response(None), None);
    }
}
