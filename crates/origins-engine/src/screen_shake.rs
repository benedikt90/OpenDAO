//! The screen shake of a critical hit (`screenshake` row 2, presentation 8): the camera's eye moves across and up
//! and down by an offset that decays over the row's rumble duration.
//!
//! The engine's wave is not decoded. Its frequency column (340 Hz) is far above the frame rate, so a sine at it would
//! alias into noise: the eye follows a damped sine at a visible rate instead, across at [`ACROSS_HZ`] and up at
//! [`UP_HZ`] a quarter turn and a different rate apart, inside the row's amplitude, decaying linearly (GUESSED). The
//! table's `Frequency` and `Rumble` columns beyond the duration are not used. A guess at the look, not a copy of
//! the engine's.

use std::collections::HashMap;
use std::f32::consts::TAU;

use aurora::filetype;
use aurora::resman::ResMan;
use glam::Vec3;
use viewer::camera::Camera;

/// The rates of the shake's sine across and up, in Hz (GUESSED: slow enough to read at 30 to 60 frames a second).
const ACROSS_HZ: f32 = 16.0;
const UP_HZ: f32 = 21.0;

/// The amplitude (metres across and up) and the duration (seconds) of a `screenshake` row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShakeRow {
    pub amplitude: [f32; 2],
    pub duration: f32,
}

/// The rows of the `screenshake` table, by `ID`.
pub fn rows_of(table: &aurora::gda::Table) -> HashMap<i32, ShakeRow> {
    let mut rows = HashMap::new();
    for index in 0..table.row_count() {
        let Some(row) = table.row(index) else {
            continue;
        };
        let shake = ShakeRow {
            amplitude: [row.float("Amplitude_X"), row.float("Amplitude_Y")],
            duration: row.float("Rumble_Duration"),
        };
        rows.insert(row.int("ID"), shake);
    }
    rows
}

/// The shake playing, if any, and the rows of the table (read on first use).
#[derive(Default)]
pub struct ScreenShake {
    rows: Option<HashMap<i32, ShakeRow>>,
    /// The shake playing: its row and how long it has run.
    playing: Option<(ShakeRow, f32)>,
}

impl ScreenShake {
    /// Start the shakes of `started` (`screenshake` rows, from the world this frame; a later one replaces the
    /// playing shake), then return this frame's offset across and up, in metres, after `dt` seconds.
    pub fn frame(&mut self, rm: &ResMan, started: &[i32], dt: f32) -> [f32; 2] {
        let rows = self.rows.get_or_insert_with(|| load_rows(rm));
        for id in started {
            if let Some(row) = rows.get(id) {
                self.playing = Some((*row, 0.0));
            }
        }
        self.step(dt)
    }

    /// Advance the shake by `dt` seconds and return its offset: zero when none plays, else the row's amplitude
    /// times a fresh random value in -1..1 per axis, scaled down as the shake runs out.
    pub fn step(&mut self, dt: f32) -> [f32; 2] {
        let Some((row, age)) = self.playing.as_mut() else {
            return [0.0; 2];
        };
        *age += dt;
        if *age >= row.duration {
            self.playing = None;
            return [0.0; 2];
        }
        let envelope = 1.0 - *age / row.duration;
        let t = *age;
        [
            row.amplitude[0] * envelope * (TAU * ACROSS_HZ * t).sin(),
            row.amplitude[1] * envelope * (TAU * UP_HZ * t).cos(),
        ]
    }
}

/// Move `camera`'s eye by `offset`: across (its right, with up along +Z) and up. The view direction is unchanged.
pub fn apply(camera: &mut Camera, offset: [f32; 2]) {
    let right = camera.forward().cross(Vec3::Z).normalize_or_zero();
    camera.eye += (right * offset[0] + Vec3::Z * offset[1])
        * crate::options_file::value("GameOptions.CameraShake")
            .unwrap_or(1.)
            .clamp(0., 1.) as f32;
}

/// The `screenshake` table from the install. Empty when it is missing or unreadable.
fn load_rows(rm: &ResMan) -> HashMap<i32, ShakeRow> {
    filetype::from_extension("gda")
        .and_then(|ty| rm.get("screenshake", ty).ok())
        .and_then(|data| aurora::gda::Table::from_gda(&data).ok())
        .map(|table| rows_of(&table))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CRITICAL: ShakeRow = ShakeRow {
        amplitude: [0.01, 0.002],
        duration: 1.0,
    };

    /// Start `row` from its beginning, as `frame` does for a row a critical hit started.
    fn start(shake: &mut ScreenShake, row: ShakeRow) {
        shake.playing = Some((row, 0.0));
    }

    #[test]
    fn nothing_shakes_before_a_start_or_after_the_duration() {
        let mut shake = ScreenShake::default();
        assert_eq!(shake.step(0.1), [0.0; 2], "no shake yet");
        start(&mut shake, CRITICAL);
        assert_eq!(shake.step(1.5), [0.0; 2], "past the duration");
        assert_eq!(shake.step(0.1), [0.0; 2], "and it stays over");
    }

    #[test]
    fn a_shake_stays_within_its_amplitude_and_fades_out() {
        let mut shake = ScreenShake::default();
        start(&mut shake, CRITICAL);
        let early = shake.step(0.05);
        assert!(early[0].abs() <= CRITICAL.amplitude[0], "across: {early:?}");
        assert!(early[1].abs() <= CRITICAL.amplitude[1], "up: {early:?}");
        assert!(early != [0.0; 2], "the shake moves the eye at once");
        let late = shake.step(0.9);
        assert!(
            late[0].abs() <= CRITICAL.amplitude[0] * 0.1 + 1e-6,
            "the last tenth of the duration is a tenth of the amplitude: {late:?}"
        );
    }

    #[test]
    fn a_later_start_replaces_the_playing_shake() {
        let mut shake = ScreenShake::default();
        start(&mut shake, CRITICAL);
        shake.step(0.9);
        start(&mut shake, CRITICAL);
        // The old shake would have ended by now (0.9 + 0.5 is past its one second), so the new one is what moves the eye.
        assert_ne!(shake.step(0.5), [0.0; 2], "the restart is still shaking");
    }

    #[test]
    fn the_critical_hit_row_of_the_table_parses() {
        // Each 2DA row starts with its index, then the cells.
        let text = b"2DA V2.0\n\nID Label Amplitude_X Amplitude_Y Rumble_Duration\n2 2 \"Critical Hit\" 0.01 0.002 1.0\n";
        let table = aurora::gda::Table::parse(text).expect("a 2DA table");
        assert_eq!(rows_of(&table).get(&2), Some(&CRITICAL));
    }

    #[test]
    fn the_offset_is_across_the_view_and_up() {
        let mut camera = Camera {
            eye: Vec3::ZERO,
            yaw: 0.0,
            pitch: 0.0,
            ..Camera::orbit(Vec3::ZERO, 0.0, 0.0, 10.0, 100.0)
        };
        apply(&mut camera, [0.5, 0.25]);
        // Looking along +X, the right of the view is -Y, and up is +Z.
        assert!(
            (camera.eye - Vec3::new(0.0, -0.5, 0.25)).length() < 1e-5,
            "{:?}",
            camera.eye
        );
    }
}
