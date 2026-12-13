//! The Options screen's settings, kept in the config file in use (`--config FILE`).
//!
//! The screen works on a copy: each change it makes is staged here, and nothing is written, or
//! takes effect, until the player presses OK. OK sends `ClientOptions.CommitOptions`, and then
//! the screen closes: [`commit`] writes the staged changes as `Name = value` lines, where `Name` is
//! the option's attribute as the screen sets it (`GameOptions.DifficultyLevel`,
//! `AudioOptions.MusicVolume`), and applies them. Cancel closes the screen without committing, and
//! [`discard`] drops the staged changes (see `GameCallbacks::hide_screen`). The next start reads
//! the lines back. The volume gains (`volume`, `volume_music`, ...) are other lines of the same
//! file and are left as they are. Without `--config` nothing is written, and the settings last for
//! the session only.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use dragonage::gui_options::{self, Input};
use winit::keyboard::KeyCode;

use crate::audio;
use crate::gui_manager::Requests;
use crate::keymap;

static FILE: Mutex<Option<PathBuf>> = Mutex::new(None);

const AMBIENT_DETAIL: &str = "VideoOptions.AmbientDetail";
const ENHANCED_WATER: &str = "VideoOptions.EnhancedWater";
const LIVE_WATER_REFLECTIONS: &str = "VideoOptions.LiveWaterReflections";
const TERRAIN_RELIEF: &str = "VideoOptions.TerrainRelief";
const MATERIAL_RELIEF: &str = "VideoOptions.MaterialRelief";
const WEATHER_WETNESS: &str = "VideoOptions.WeatherWetness";
const CLOTH_SHEEN: &str = "VideoOptions.ClothSheen";
const BRUSHED_METAL: &str = "VideoOptions.BrushedMetal";
const SKIN_SHADING: &str = "VideoOptions.SkinShading";
const HAIR_SHADING: &str = "VideoOptions.HairShading";
const AMBIENT_WIND: &str = "VideoOptions.AmbientWind";
const MATERIAL_REFLECTIONS: &str = "VideoOptions.MaterialReflections";

pub const DYNAMIC_REVERB: &str = "AudioOptions.DynamicReverb";

/// The primary keys the player rebound, by the binding's label (the ones the config file or the Controls tab set).
static BOUND: Mutex<Vec<(String, KeyCode)>> = Mutex::new(Vec::new());

/// The secondary keys the config file or the Controls tab set (`SecondaryMappedKey`), by the binding's label. The
/// secondary input is a second key for the same action: the play takes either (the install has no default secondary).
static BOUND_SECONDARY: Mutex<Vec<(String, KeyCode)>> = Mutex::new(Vec::new());

/// The numeric value of each option the screen or the config file set, by attribute name (`ControlOptions.MouseSensitivity`).
/// The plain switches and sliders the game reads live (mouse speed, damage numbers, gore ...) come from here with
/// [`value`]; an option nobody set is None and the reader uses the exe's default (registration `0x5e7dd0`).
static VALUES: Mutex<Vec<(String, f64)>> = Mutex::new(Vec::new());

/// The changes the screen made since it opened (or since the last commit or discard), in order.
static PENDING: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

fn lock_file() -> std::sync::MutexGuard<'static, Option<PathBuf>> {
    FILE.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_pending() -> std::sync::MutexGuard<'static, Vec<(String, String)>> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Name the config file the settings are written to (the `--config` path). None keeps them in memory.
pub fn set_file(path: Option<&Path>) {
    *lock_file() = path.map(Path::to_path_buf);
    for (name, value) in saved() {
        record(&name, &value);
    }
}

fn record(name: &str, value: &str) {
    let Ok(number) = value.trim().parse::<f64>() else {
        return;
    };
    let mut values = VALUES.lock().unwrap_or_else(|e| e.into_inner());
    match values.iter_mut().find(|(known, _)| known == name) {
        Some(entry) => entry.1 = number,
        None => values.push((name.to_string(), number)),
    }
}

/// The number an option was set to (by the Options screen's OK or the config file), if it was set.
pub fn value(name: &str) -> Option<f64> {
    let values = VALUES.lock().unwrap_or_else(|e| e.into_inner());
    values
        .iter()
        .find(|(known, _)| known == name)
        .map(|(_, v)| *v)
}

/// A switch option: on when set to a nonzero number, `default` when nobody set it.
pub fn flag(name: &str, default: bool) -> bool {
    value(name).map_or(default, |n| n.round() != 0.0)
}

/// The engine and Options screen settings in a config text.
pub fn parse(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            let key = key.trim();
            let engine_setting = matches!(
                key,
                DYNAMIC_REVERB
                    | MATERIAL_REFLECTIONS
                    | AMBIENT_WIND
                    | AMBIENT_DETAIL
                    | ENHANCED_WATER
                    | LIVE_WATER_REFLECTIONS
                    | TERRAIN_RELIEF
                    | MATERIAL_RELIEF
                    | WEATHER_WETNESS
                    | CLOTH_SHEEN
                    | BRUSHED_METAL
                    | SKIN_SHADING
                    | HAIR_SHADING
            );
            (engine_setting || gui_options::is_option(key)
                || viewer::features::ALL.iter().any(|v| v.0==key)
                || matches!(key, "GameOptions.QuickSaveHistory" | "GameOptions.QueueModifier"
                | "GameOptions.InterfaceScale" | "GameOptions.SubtitleScale"
                | "GameOptions.SubtitleBackground" | "GameOptions.CameraShake" | "GameOptions.HighContrast"))
                .then(|| (key.to_string(), value.trim().to_string()))
        })
        .collect()
}

/// The text with `name = value` set: its line is replaced, or the line is added at the end. The other
/// lines are kept.
pub fn with_option(text: &str, name: &str, value: &str) -> String {
    let line = format!("{name} = {value}");
    let mut found = false;
    let mut lines: Vec<String> = text
        .lines()
        .map(|old| {
            if old
                .split_once('=')
                .is_some_and(|(key, _)| key.trim() == name)
            {
                found = true;
                line.clone()
            } else {
                old.to_string()
            }
        })
        .collect();
    if !found {
        lines.push(line);
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// Stage a setting the screen changed. It is not written, and does not take effect, until
/// [`commit`]. A second change to the same setting replaces the first.
pub fn stage(name: &str, value: &str) {
    if !gui_options::is_option(name) {
        return;
    }
    let mut pending = lock_pending();
    match pending.iter_mut().find(|(staged, _)| staged == name) {
        Some(entry) => entry.1 = value.to_string(),
        None => pending.push((name.to_string(), value.to_string())),
    }
}

/// Drop the staged changes: the screen was closed without OK (Cancel, or the Revert choice).
pub fn discard() {
    lock_pending().clear();
}

/// Commit the staged changes (OK): each one is applied to the game's requests and the audio, and
/// written to the config file in use (once, with the other lines kept). With no config file the
/// changes are applied for the session only.
pub fn commit(requests: &mut Requests) -> std::io::Result<()> {
    let staged = std::mem::take(&mut *lock_pending());
    for (name, value) in &staged {
        apply_request(requests, name, value);
        audio::set_audio_option(name, value);
        if name == "GameOptions.DifficultyLevel" {
            requests.live_difficulty = requests.difficulty;
        } else if name == "GameOptions.ShowSpecialMoveFloaties" {
            requests.live_special_move_floaties = requests.special_move_floaties;
        } else if name == "VideoOptions.GraphicsDetailLevel" {
            requests.live_graphics_detail =
                value.parse::<f64>().ok().map(|level| level.round() as i32);
        }
    }
    let Some(path) = lock_file().clone() else {
        return Ok(());
    };
    if staged.is_empty() {
        return Ok(());
    }
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    for (name, value) in &staged {
        text = with_option(&text, name, value);
    }
    std::fs::write(path, text)
}

/// The settings the config file holds, as the screen sets them.
pub fn saved() -> Vec<(String, String)> {
    let Some(path) = lock_file().clone() else {
        return Vec::new();
    };
    std::fs::read_to_string(path).map_or_else(|_| Vec::new(), |text| parse(&text))
}

/// The requests the screens read, with the saved subtitle choice and difficulty. The difficulty is
/// the default of the next new game (the Quick Play dialog's choice overrides it).
pub fn startup_requests() -> Requests {
    let mut requests = Requests::default();
    for (name, value) in saved() {
        apply_request(&mut requests, &name, &value);
        audio::set_audio_option(&name, &value);
    }
    requests
}

/// The subtitle level the config file holds (0 none, 1 dialogue only, 2 dialogue and ambient), 0 when it has none. The
/// play view reads it until the Options screen's own request exists: the screens of a running game start from the
/// default requests, so a saved choice reached no cutscene or bark before the player opened Options (pass 53).
pub fn saved_subtitles() -> i32 {
    let mut requests = Requests::default();
    for (name, value) in saved() {
        if name == "GameOptions.SubtitlesLevel" {
            apply_request(&mut requests, &name, &value);
        }
    }
    requests.subtitles
}

/// The difficulty the Options screen holds, if the config file has one.
pub fn saved_difficulty() -> Option<i32> {
    saved()
        .iter()
        .find(|(name, _)| name == "GameOptions.DifficultyLevel")
        .and_then(|(_, value)| value.parse::<f64>().ok())
        .map(|n| n.round() as i32)
}

/// The graphics detail level: the exe's fresh-profile default is 3 (registration `0x5e7dd0`; a retail install's saved ini
/// holds 1 and wins). `ForceLowSettings` forces the lowest level, 1 (GUESSED: the exe's reader of the switch is at
/// `0x5e18d5` and its effect was read as "low settings", not decoded further).
pub fn saved_graphics_detail() -> i32 {
    if force_low_settings() {
        return 1;
    }
    saved()
        .iter()
        .find(|(name, _)| name == "VideoOptions.GraphicsDetailLevel")
        .and_then(|(_, value)| value.parse::<f64>().ok())
        .map_or(3, |n| n.round() as i32)
}

/// Give the renderer the video options that are read once when it is made: the sun's shadows (`EnableShadows`, exe
/// default 1) and the texture filtering (`AnisotropicFilteringLevel` 0 and `UseTrilinearFiltering` 0 by default, so a
/// fresh profile filters bilinearly and without anisotropy, as the exe does). `ForceLowSettings` also turns the shadows off.
pub fn apply_render_options() {
    viewer::features::configure(force_low_settings(), |key| flag(key, false));
    dragonage::save_snapshot::set_quick_history(
        value("GameOptions.QuickSaveHistory")
            .unwrap_or(0.)
            .clamp(0., 20.) as usize,
    );
    viewer::wind::set_enabled(flag(AMBIENT_WIND, false));
    viewer::outdoors::set_enabled(
        flag(AMBIENT_DETAIL, false) && !force_low_settings(),
        flag(ENHANCED_WATER, false) && !force_low_settings(),
    );
    viewer::gpu::set_material_reflections(
        flag(MATERIAL_REFLECTIONS, false) && !force_low_settings(),
    );
    viewer::gpu::set_live_water_reflections(
        flag(LIVE_WATER_REFLECTIONS, false) && !force_low_settings(),
    );
    viewer::terrain::set_relief_enabled(flag(TERRAIN_RELIEF, false) && !force_low_settings());
    viewer::assets::set_material_relief_enabled(flag(MATERIAL_RELIEF, false) && !force_low_settings());
    viewer::wetness::set_enabled(flag(WEATHER_WETNESS, false) && !force_low_settings());
    viewer::cloth::set_enabled(flag(CLOTH_SHEEN, false) && !force_low_settings());
    viewer::metal::set_enabled(flag(BRUSHED_METAL, false) && !force_low_settings());
    viewer::assets::set_skin_shading_enabled(flag(SKIN_SHADING, false) && !force_low_settings());
    viewer::gpu::set_hair_shading_enabled(flag(HAIR_SHADING, false) && !force_low_settings());
    viewer::shadow::set_enabled(flag("VideoOptions.EnableShadows", true) && !force_low_settings());
    viewer::gpu::set_texture_filtering(
        value("VideoOptions.AnisotropicFilteringLevel").map_or(0, |n| n.round().max(0.0) as u32),
        flag("VideoOptions.UseTrilinearFiltering", false),
    );
}

/// The aspect the 3D view is projected with for a window of `size`: its own width over height, or a fixed 4:3 with
/// `VideoOptions.DisableAspectRatioCorrection` on (exe default 0; the view is then stretched to the window, with no
/// widescreen correction). GUESSED: what the exe's switch corrects is not decoded; this is the reading that fits its name.
pub fn view_aspect(size: (u32, u32)) -> f32 {
    if flag("VideoOptions.DisableAspectRatioCorrection", false) {
        4.0 / 3.0
    } else {
        size.0 as f32 / size.1.max(1) as f32
    }
}

/// The video mode a `VideoOptions.RefreshRate` (Hz; exe default 60, ini key) asks for: among the monitor's `modes`
/// (size, millihertz) the one of the monitor's current `size` whose rate is nearest `asked`. None when the monitor lists
/// none of that size (the caller then keeps the borderless mode).
pub fn pick_refresh_mode(
    modes: &[((u32, u32), u32)],
    size: (u32, u32),
    asked: f64,
) -> Option<usize> {
    let wanted = asked * 1000.0;
    modes
        .iter()
        .enumerate()
        .filter(|(_, (mode_size, _))| *mode_size == size)
        .min_by(|(_, (_, a)), (_, (_, b))| {
            (f64::from(*a) - wanted)
                .abs()
                .total_cmp(&(f64::from(*b) - wanted).abs())
        })
        .map(|(i, _)| i)
}

/// `Movies.DisableIntroMovies` (the ini's `[Movies]` key, exe default 0): the logo and title movies are skipped.
pub fn intro_movies_disabled() -> bool {
    flag("Movies.DisableIntroMovies", false)
}

/// `VideoOptions.ForceLowSettings` (exe default 0).
pub fn force_low_settings() -> bool {
    flag("VideoOptions.ForceLowSettings", false)
}

/// The frame buffer effects switch (`VideoOptions.EnableFrameBufferEffects`, exe default 1): off under `ForceLowSettings`.
pub fn frame_buffer_effects() -> bool {
    flag("VideoOptions.EnableFrameBufferEffects", true) && !force_low_settings()
}

/// The multisample count the config file's anti-aliasing choice asks for, if it has one (see `Requests::antialias`).
pub fn saved_antialias() -> Option<u32> {
    let mut requests = Requests::default();
    for (name, value) in saved() {
        if name == "AntialiasIndex" {
            apply_request(&mut requests, &name, &value);
        }
    }
    requests.antialias
}

/// Whether the config file's `VideoOptions.UseVSync` is on: off when it has none (the original's ini default, off).
pub fn saved_vsync() -> bool {
    let mut requests = Requests::default();
    for (name, value) in saved() {
        if name == "VideoOptions.UseVSync" {
            apply_request(&mut requests, &name, &value);
        }
    }
    requests.vsync.unwrap_or(false)
}

/// The surface's present mode for the vsync choice.
pub fn present_mode(vsync: bool) -> wgpu::PresentMode {
    if vsync {
        wgpu::PresentMode::AutoVsync
    } else {
        wgpu::PresentMode::AutoNoVsync
    }
}

/// The window key of the key binding `label` (a row of the Controls tab): the key the player rebound it to, else
/// `default`. The play reads its keys through this, so a rebound key works in the game.
pub fn bound_key(label: &str, default: KeyCode) -> KeyCode {
    let bound = BOUND.lock().unwrap_or_else(|e| e.into_inner());
    bound
        .iter()
        .find(|(name, _)| name == label)
        .map_or(default, |(_, key)| *key)
}

/// Whether the window key `code` is the key of the binding `label`: its primary key (the rebound one, else `default`)
/// or its secondary key.
pub fn is_bound(code: KeyCode, label: &str, default: KeyCode) -> bool {
    code == bound_key(label, default)
        || BOUND_SECONDARY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|(name, key)| name == label && *key == code)
}

/// Whether `code` is a key the player chose for `label` (its rebound primary or its secondary), with no default: for
/// a binding whose default key is already read another way (the Shift of `SelectPartyMemberNInclusive`).
pub fn is_rebound(code: KeyCode, label: &str) -> bool {
    let primary = BOUND.lock().unwrap_or_else(|e| e.into_inner());
    primary
        .iter()
        .any(|(name, key)| name == label && *key == code)
        || BOUND_SECONDARY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|(name, key)| name == label && *key == code)
}

/// Every window key of the binding `label`: its primary key (the rebound one, else `default`) and its secondary key.
pub fn bound_keys(label: &str, default: KeyCode) -> Vec<KeyCode> {
    let mut keys = vec![bound_key(label, default)];
    keys.extend(
        BOUND_SECONDARY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(name, _)| name == label)
            .map(|(_, key)| *key),
    );
    keys
}

/// The keys that pan the camera, as (up, down, right, left): the keys of `PanCameraUp`, `PanCameraDown`,
/// `PanCameraRight` and `PanCameraLeft` (the arrow keys unless rebound), each with its secondary.
pub fn pan_keys() -> [Vec<KeyCode>; 4] {
    [
        bound_keys("PanCameraUp", KeyCode::ArrowUp),
        bound_keys("PanCameraDown", KeyCode::ArrowDown),
        bound_keys("PanCameraRight", KeyCode::ArrowRight),
        bound_keys("PanCameraLeft", KeyCode::ArrowLeft),
    ]
}

/// The keys that steer the hero, as (forward, backward, right, left): `RunCharacterForward` (W), `RunCharacterBackward`
/// (S), `RunCharacterRight` (E) and `RunCharacterLeft` (Q). In the original A and D (`MoveCameraLeft`/`Right`) move the
/// camera; the port keeps them as a steer to the side too (its habit since pass 4), so the sides also take those keys.
pub fn steer_keys() -> [Vec<KeyCode>; 4] {
    let side = |run: &str, run_key, camera: &str, camera_key| {
        let mut keys = bound_keys(run, run_key);
        keys.extend(bound_keys(camera, camera_key));
        keys
    };
    [
        bound_keys("RunCharacterForward", KeyCode::KeyW),
        bound_keys("RunCharacterBackward", KeyCode::KeyS),
        side(
            "RunCharacterRight",
            KeyCode::KeyE,
            "MoveCameraRight",
            KeyCode::KeyD,
        ),
        side(
            "RunCharacterLeft",
            KeyCode::KeyQ,
            "MoveCameraLeft",
            KeyCode::KeyA,
        ),
    ]
}

/// The party slot (0 to 3) a window key selects: the keys of `SelectPartyMember1..4` (F1 to F4 unless rebound).
pub fn party_slot(code: KeyCode) -> Option<usize> {
    const DEFAULTS: [KeyCode; 4] = [KeyCode::F1, KeyCode::F2, KeyCode::F3, KeyCode::F4];
    (0..4).find(|&slot| {
        is_bound(
            code,
            &format!("SelectPartyMember{}", slot + 1),
            DEFAULTS[slot],
        )
    })
}

/// The quickbar slot (0 to 9) a window key uses: the keys of `ActivateQuickslot1..10` (the digits 1 to 9 and 0 unless
/// rebound; the tenth is the 0 key).
pub fn quickslot(code: KeyCode) -> Option<usize> {
    const DEFAULTS: [KeyCode; 10] = [
        KeyCode::Digit1,
        KeyCode::Digit2,
        KeyCode::Digit3,
        KeyCode::Digit4,
        KeyCode::Digit5,
        KeyCode::Digit6,
        KeyCode::Digit7,
        KeyCode::Digit8,
        KeyCode::Digit9,
        KeyCode::Digit0,
    ];
    (0..10).find(|&slot| {
        is_bound(
            code,
            &format!("ActivateQuickslot{}", slot + 1),
            DEFAULTS[slot],
        )
    })
}

/// Set the request an option feeds, if it feeds one (see `GameCallbacks::set_option`).
pub fn apply_request(requests: &mut Requests, name: &str, value: &str) {
    record(name, value);
    if let Some((binding, secondary)) = gui_options::key_option(name) {
        let list = if secondary { &BOUND_SECONDARY } else { &BOUND };
        let key = match gui_options::parse_key_input(value) {
            Some(Input::Key(code, _)) => keymap::key_code(code),
            _ => None,
        };
        let mut bound = list.lock().unwrap_or_else(|e| e.into_inner());
        // A secondary that is cleared (scan code 0, no key) is no key; a primary keeps its binding then
        if key.is_some() || secondary {
            bound.retain(|(label, _)| label != binding.label);
        }
        if let Some(key) = key {
            bound.push((binding.label.to_string(), key));
        }
    }
    if name == "GameOptions.DifficultyLevel" {
        requests.difficulty = value.trim().parse::<f64>().ok().map(|n| n.round() as i32);
    }
    if name == "GameOptions.ShowSpecialMoveFloaties" {
        requests.special_move_floaties = value.trim().parse::<f64>().ok().map(|n| n != 0.0);
    }
    if name == "GameOptions.SubtitlesLevel" {
        requests.subtitles = value.trim().parse::<f64>().map_or(0, |n| n.round() as i32);
    }
    if name == "GameOptions.AutoSave" {
        requests.autosave = value.trim().parse::<f64>().ok().map(|n| n.round() != 0.0);
    }
    if name == "GameOptions.PlotAssist" {
        requests.plot_assist = value.trim().parse::<f64>().ok().map(|n| n.round() as i32);
    }
    if name == "GameOptions.AutoPauseCombat" {
        requests.auto_pause_combat = value.trim().parse::<f64>().is_ok_and(|n| n.round() != 0.0);
    }
    if name == "VideoOptions.FullScreen" {
        requests.fullscreen = value.trim().parse::<f64>().is_ok_and(|n| n.round() != 0.0);
    }
    if name == "VideoOptions.UseVSync" {
        requests.vsync = value.trim().parse::<f64>().ok().map(|n| n.round() != 0.0);
    }
    if name == "VideoOptions.Gamma" {
        requests.gamma = value.trim().parse::<f64>().ok().map(|n| n as f32);
    }
    if name == "AntialiasIndex" {
        requests.antialias = value
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(|n| gui_options::antialias_samples(n.round() as usize));
    }
    if name == "ScreenResIndex" {
        requests.window_size = value
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(|n| gui_options::resolution_size(n.round() as usize));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::BusGains;
    use media::mixer::Bus;

    /// The autosave option feeds the request the front end reads; unset it is None (the option's default, on).
    #[test]
    fn the_autosave_option_feeds_the_request() {
        let mut requests = Requests::default();
        assert_eq!(requests.autosave, None);
        apply_request(&mut requests, "GameOptions.AutoSave", "0");
        assert_eq!(requests.autosave, Some(false));
        apply_request(&mut requests, "GameOptions.AutoSave", "1");
        assert_eq!(requests.autosave, Some(true));
    }

    /// The anti-aliasing choice feeds the multisample count: Off is 1, then 2, 4 and 8; an index past the list is nothing.
    #[test]
    fn the_antialias_option_feeds_the_sample_count() {
        let mut requests = Requests::default();
        assert_eq!(requests.antialias, None);
        for (index, samples) in [("0", 1), ("1", 2), ("2", 4), ("3", 8)] {
            apply_request(&mut requests, "AntialiasIndex", index);
            assert_eq!(requests.antialias, Some(samples), "index {index}");
        }
        apply_request(&mut requests, "AntialiasIndex", "9");
        assert_eq!(requests.antialias, None);
    }

    /// The pause, fullscreen and resolution options feed the requests the play view and the window read.
    #[test]
    fn the_video_and_pause_options_feed_their_requests() {
        let mut requests = Requests::default();
        apply_request(&mut requests, "GameOptions.AutoPauseCombat", "1");
        apply_request(&mut requests, "VideoOptions.FullScreen", "1");
        apply_request(&mut requests, "ScreenResIndex", "9");
        assert!(requests.auto_pause_combat && requests.fullscreen);
        assert_eq!(requests.window_size, Some((1920, 1080)));
        apply_request(&mut requests, "GameOptions.AutoPauseCombat", "0");
        apply_request(&mut requests, "VideoOptions.FullScreen", "0");
        assert!(!requests.auto_pause_combat && !requests.fullscreen);
        assert_eq!(
            requests.gamma, None,
            "unset until the Options screen stores it"
        );
        apply_request(&mut requests, "VideoOptions.Gamma", "0.75");
        assert_eq!(requests.gamma, Some(0.75));
        // The exe's fresh-profile default is on; the saved choice and ForceLowSettings override it
        apply_request(&mut requests, "VideoOptions.EnableFrameBufferEffects", "0");
        assert!(!frame_buffer_effects());
        apply_request(&mut requests, "VideoOptions.EnableFrameBufferEffects", "1");
        assert!(frame_buffer_effects());
        apply_request(&mut requests, "VideoOptions.ForceLowSettings", "1");
        assert!(!frame_buffer_effects() && saved_graphics_detail() == 1);
        apply_request(&mut requests, "VideoOptions.ForceLowSettings", "0");
        assert!(frame_buffer_effects());
    }

    /// Pass 796: a RefreshRate picks the monitor's mode of the current size nearest the asked rate.
    #[test]
    fn the_refresh_rate_picks_the_nearest_mode_of_the_size() {
        let modes = [
            ((1920, 1080), 60000),
            ((1920, 1080), 120000),
            ((1280, 720), 144000),
        ];
        assert_eq!(pick_refresh_mode(&modes, (1920, 1080), 60.0), Some(0));
        assert_eq!(pick_refresh_mode(&modes, (1920, 1080), 144.0), Some(1));
        assert_eq!(pick_refresh_mode(&modes, (1024, 768), 60.0), None);
    }

    /// The tests that set the config file share the module's file and the staged changes, so they run one
    /// at a time.
    /// The party and steering keys read the secondary binding too, and the steer takes Q and E (`RunCharacterLeft` and
    /// `Right`) with the A and D of `MoveCameraLeft` and `Right`, where it read W, A, S, D only.
    #[test]
    fn the_party_and_steer_keys_read_the_secondary_binding() {
        let mut requests = Requests::default();
        assert_eq!(party_slot(KeyCode::F9), None);
        apply_request(
            &mut requests,
            "InputMappings.Mappings.SelectPartyMember3.SecondaryMappedKey",
            "67",
        );
        assert_eq!(party_slot(KeyCode::F9), Some(2), "the secondary key");
        assert_eq!(party_slot(KeyCode::F3), Some(2), "the primary key");
        let [forward, back, right, left] = steer_keys();
        assert_eq!(forward, vec![KeyCode::KeyW]);
        assert_eq!(back, vec![KeyCode::KeyS]);
        assert_eq!(right, vec![KeyCode::KeyE, KeyCode::KeyD]);
        assert_eq!(left, vec![KeyCode::KeyQ, KeyCode::KeyA]);
    }

    /// The vsync option feeds the request; unset it is off, as the original's ini has it.
    #[test]
    fn the_vsync_option_feeds_the_request() {
        let mut requests = Requests::default();
        assert_eq!(requests.vsync, None);
        apply_request(&mut requests, "VideoOptions.UseVSync", "1");
        assert_eq!(requests.vsync, Some(true));
        apply_request(&mut requests, "VideoOptions.UseVSync", "0");
        assert_eq!(requests.vsync, Some(false));
        assert_eq!(present_mode(false), wgpu::PresentMode::AutoNoVsync);
    }

    /// A key the Controls tab rebound is the key the play reads for its label, and the default is kept for the others.
    #[test]
    fn a_rebound_key_is_the_key_the_play_reads() {
        let mut requests = Requests::default();
        assert_eq!(bound_key("ToggleJournal", KeyCode::KeyJ), KeyCode::KeyJ);
        apply_request(
            &mut requests,
            "InputMappings.Mappings.ToggleJournal.PrimaryMappedKey",
            "64",
        );
        assert_eq!(bound_key("ToggleJournal", KeyCode::KeyJ), KeyCode::F6);
        assert_eq!(bound_key("ToggleInventory", KeyCode::KeyI), KeyCode::KeyI);
    }

    /// The secondary input of a binding is a second key for the action: the play takes it as it takes the primary.
    #[test]
    fn a_secondary_key_is_taken_beside_the_primary() {
        let mut requests = Requests::default();
        assert!(is_bound(KeyCode::KeyK, "ToggleSkills", KeyCode::KeyK));
        assert!(!is_bound(KeyCode::F7, "ToggleSkills", KeyCode::KeyK));
        // scan code 0x41 (65) is F7
        apply_request(
            &mut requests,
            "InputMappings.Mappings.ToggleSkills.SecondaryMappedKey",
            "65",
        );
        assert!(is_bound(KeyCode::F7, "ToggleSkills", KeyCode::KeyK));
        assert!(
            is_bound(KeyCode::KeyK, "ToggleSkills", KeyCode::KeyK),
            "the primary still works"
        );
        apply_request(
            &mut requests,
            "InputMappings.Mappings.ToggleSkills.SecondaryMappedKey",
            "0",
        );
        assert!(
            !is_bound(KeyCode::F7, "ToggleSkills", KeyCode::KeyK),
            "a cleared secondary is no key"
        );
    }

    /// The quick save, highlight, zoom and inclusive-select bindings the play read as fixed keys: a rebound key counts,
    /// the default stays until then, and `is_rebound` sees only a key the player chose.
    #[test]
    fn the_remaining_keys_follow_the_bindings() {
        let mut requests = Requests::default();
        assert!(is_bound(KeyCode::F5, "QuickSave", KeyCode::F5));
        assert!(!is_rebound(KeyCode::F5, "QuickSave"));
        // scan code 0x40 (64) is F6
        apply_request(
            &mut requests,
            "InputMappings.Mappings.QuickSave.PrimaryMappedKey",
            "64",
        );
        assert!(is_bound(KeyCode::F6, "QuickSave", KeyCode::F5));
        assert!(!is_bound(KeyCode::F5, "QuickSave", KeyCode::F5));
        assert_eq!(bound_keys("HighlightObjects", KeyCode::Tab), [KeyCode::Tab]);
        // scan code 0x42 (66) is F8
        apply_request(
            &mut requests,
            "InputMappings.Mappings.SelectPartyMember2Inclusive.PrimaryMappedKey",
            "66",
        );
        assert!(is_rebound(KeyCode::F8, "SelectPartyMember2Inclusive"));
        assert!(!is_rebound(KeyCode::F2, "SelectPartyMember2Inclusive"));
    }

    /// The camera's pan keys go through the bindings too: the arrows until the Controls tab rebinds one of them.
    #[test]
    fn the_camera_pan_keys_follow_the_bindings() {
        assert_eq!(pan_keys()[3], vec![KeyCode::ArrowLeft]);
        let mut requests = Requests::default();
        // scan code 0x43 (67) is F9
        apply_request(
            &mut requests,
            "InputMappings.Mappings.PanCameraLeft.PrimaryMappedKey",
            "67",
        );
        assert_eq!(
            pan_keys(),
            [
                vec![KeyCode::ArrowUp],
                vec![KeyCode::ArrowDown],
                vec![KeyCode::ArrowRight],
                vec![KeyCode::F9]
            ]
        );
    }

    /// The party-select and quickslot keys go through the same bindings: F2 selects the second member and 2 uses the
    /// second slot until the Controls tab rebinds them, and then the new key does and the old one does not.
    #[test]
    fn the_party_and_quickslot_keys_follow_the_bindings() {
        assert_eq!(party_slot(KeyCode::F2), Some(1));
        assert_eq!(quickslot(KeyCode::Digit0), Some(9));
        assert_eq!(quickslot(KeyCode::Digit3), Some(2));
        let mut requests = Requests::default();
        // scan codes 0x41 and 0x42 are F7 and F8; the config's number is the scan code (F6 is 64)
        apply_request(
            &mut requests,
            "InputMappings.Mappings.SelectPartyMember2.PrimaryMappedKey",
            "65",
        );
        apply_request(
            &mut requests,
            "InputMappings.Mappings.ActivateQuickslot3.PrimaryMappedKey",
            "66",
        );
        assert_eq!(party_slot(KeyCode::F7), Some(1));
        assert_eq!(
            party_slot(KeyCode::F2),
            None,
            "the old key no longer selects"
        );
        assert_eq!(quickslot(KeyCode::F8), Some(2));
        assert_eq!(
            quickslot(KeyCode::Digit3),
            None,
            "the old key no longer uses the slot"
        );
        assert_eq!(
            quickslot(KeyCode::Digit4),
            Some(3),
            "the others keep their keys"
        );
    }

    static FILE_TESTS: Mutex<()> = Mutex::new(());

    fn temp_config(tag: &str, text: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("origins_engine-options-{tag}-{}.cfg", std::process::id()));
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn a_changed_option_is_written_and_read_back() {
        let config = concat!(
            "volume_music = 0.5\n",
            "GameOptions.DifficultyLevel = 1\n",
            "AudioOptions.DynamicReverb = 1\n",
            "VideoOptions.MaterialReflections = 1\n",
            "VideoOptions.AmbientWind = 1\n",
            "VideoOptions.AmbientDetail = 1\n",
            "VideoOptions.EnhancedWater = 1\n",
            "VideoOptions.LiveWaterReflections = 1\n",
            "VideoOptions.TerrainRelief = 1\n",
            "VideoOptions.MaterialRelief = 1\n",
            "VideoOptions.WeatherWetness = 1\n",
            "VideoOptions.ClothSheen = 1\n",
            "VideoOptions.BrushedMetal = 1\n",
            "VideoOptions.SkinShading = 1\n",
            "VideoOptions.HairShading = 1\n",
        );
        let text = with_option(config, "GameOptions.DifficultyLevel", "2");
        let text = with_option(&text, "AudioOptions.MusicVolume", "4");
        // The new value is read back, the old line is replaced and not duplicated
        assert_eq!(
            parse(&text),
            vec![
                ("GameOptions.DifficultyLevel".to_string(), "2".to_string()),
                (DYNAMIC_REVERB.to_string(), "1".to_string()),
                (MATERIAL_REFLECTIONS.to_string(), "1".to_string()),
                (AMBIENT_WIND.to_string(), "1".to_string()),
                (AMBIENT_DETAIL.to_string(), "1".to_string()),
                (ENHANCED_WATER.to_string(), "1".to_string()),
                (LIVE_WATER_REFLECTIONS.to_string(), "1".to_string()),
                (TERRAIN_RELIEF.to_string(), "1".to_string()),
                (MATERIAL_RELIEF.to_string(), "1".to_string()),
                (WEATHER_WETNESS.to_string(), "1".to_string()),
                (CLOTH_SHEEN.to_string(), "1".to_string()),
                (BRUSHED_METAL.to_string(), "1".to_string()),
                (SKIN_SHADING.to_string(), "1".to_string()),
                (HAIR_SHADING.to_string(), "1".to_string()),
                ("AudioOptions.MusicVolume".to_string(), "4".to_string()),
            ]
        );
        assert_eq!(text.matches("DifficultyLevel").count(), 1);
        // The volume gain the port reads at start-up is still there
        assert_eq!(BusGains::parse(&text).get(Bus::Music), 0.5);
    }

    #[test]
    fn a_change_is_not_written_before_ok() {
        let _lock = FILE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let path = temp_config("pending", "volume_sfx = 0.25\n");
        set_file(Some(&path));
        stage("AudioOptions.MusicVolume", "4");
        let before = std::fs::read_to_string(&path).unwrap();
        set_file(None);
        discard();
        let _ = std::fs::remove_file(&path);
        assert!(
            !before.contains("MusicVolume"),
            "the change was written before OK: {before}"
        );
    }

    #[test]
    fn the_saved_subtitle_level_is_read_from_the_config_file() {
        let _lock = FILE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let path = temp_config(
            "saved_subtitles",
            "volume_sfx = 0\nGameOptions.SubtitlesLevel = 2\n",
        );
        set_file(Some(&path));
        let level = saved_subtitles();
        set_file(None);
        let _ = std::fs::remove_file(&path);
        assert_eq!(level, 2);
        assert_eq!(saved_subtitles(), 0, "no config file: none");
    }

    #[test]
    fn a_cancelled_change_is_dropped_and_not_written() {
        let _lock = FILE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let path = temp_config("cancel", "volume_sfx = 0.25\n");
        set_file(Some(&path));
        stage("GameOptions.DifficultyLevel", "3");
        stage("GameOptions.SubtitlesLevel", "2");
        // Cancel: the screen closes without OK
        discard();
        let mut requests = Requests::default();
        commit(&mut requests).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        set_file(None);
        let _ = std::fs::remove_file(&path);
        assert_eq!(text, "volume_sfx = 0.25\n");
        assert_eq!(requests.difficulty, None);
        assert_eq!(requests.subtitles, 0);
    }

    #[test]
    fn a_committed_change_is_written_once_and_applied() {
        let _lock = FILE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let path = temp_config("commit", "volume_sfx = 0.25\n");
        set_file(Some(&path));
        stage("GameOptions.SubtitlesLevel", "2");
        stage("GameOptions.DifficultyLevel", "3");
        // A second change to the same setting replaces the first
        stage("GameOptions.DifficultyLevel", "2");
        let mut requests = Requests::default();
        commit(&mut requests).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        set_file(None);
        let _ = std::fs::remove_file(&path);
        assert!(text.contains("volume_sfx = 0.25"));
        assert!(text.contains("GameOptions.SubtitlesLevel = 2"));
        assert!(text.contains("GameOptions.DifficultyLevel = 2"));
        assert_eq!(text.matches("DifficultyLevel").count(), 1);
        assert_eq!(requests.difficulty, Some(2));
        assert_eq!(requests.subtitles, 2);
        // The running game takes the committed difficulty at once
        assert_eq!(requests.live_difficulty, Some(2));
    }

    #[test]
    fn a_commit_without_a_difficulty_leaves_the_running_game_alone() {
        let _lock = FILE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let path = temp_config("live", "volume_sfx = 0.25\n");
        set_file(Some(&path));
        stage("GameOptions.SubtitlesLevel", "1");
        let mut requests = Requests::default();
        commit(&mut requests).unwrap();
        set_file(None);
        let _ = std::fs::remove_file(&path);
        assert_eq!(requests.live_difficulty, None);
        assert_eq!(requests.subtitles, 1);
    }

    #[test]
    fn options_are_written_to_the_config_file_and_read_back_at_start() {
        let _lock = FILE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let path = temp_config("start", "volume_sfx = 0.25\n");
        set_file(Some(&path));
        stage("GameOptions.SubtitlesLevel", "2");
        stage("GameOptions.DifficultyLevel", "3");
        commit(&mut Requests::default()).unwrap();
        let requests = startup_requests();
        set_file(None);
        assert_eq!(requests.difficulty, Some(3));
        assert_eq!(requests.subtitles, 2);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("volume_sfx = 0.25"));
        assert!(text.contains("GameOptions.SubtitlesLevel = 2"));
        let _ = std::fs::remove_file(&path);
    }
}
