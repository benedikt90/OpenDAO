//! Launcher settings. This file is independent of the engine's own options file.
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const RETIRED_SHADOW_LOG: &str = "ORIGINS_INTERIOR_SHADOW_LOG";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LauncherConfig {
    pub game_dir: String,
    pub engine_path: String,
    pub campaign: String,
    pub config_file: String,
    pub saves_dir: String,
    pub area: String,
    pub fly: bool,
    pub no_hud: bool,
    pub load: String,
    pub skip_videos: bool,
    pub extra_args: String,
    pub features: std::collections::BTreeMap<String, String>,
}

/// Location of launcher preferences, separate from the engine's `--config` file.
pub fn default_config_path() -> Result<PathBuf, String> {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base =
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"));
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    base.map(|p| p.join("OpenDAO/launcher.conf"))
        .ok_or_else(|| "Could not determine where to save launcher settings".into())
}

impl LauncherConfig {
    /// A missing file is a first run. A damaged or newer file is an error, never a default.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("Cannot read settings {}: {e}", path.display())),
        };
        Self::decode(&text).map_err(|e| format!("Invalid settings {}: {e}", path.display()))
    }

    fn decode(text: &str) -> Result<Self, String> {
        let mut lines = text.lines();
        let version = match lines.next() {
            Some("OpenDAO launcher 1") => 1,
            Some("OpenDAO launcher 2") => 2,
            Some("OpenDAO launcher 3") => 3,
            _ => return Err("unrecognized format or version".into()),
        };
        let mut fields = std::collections::HashMap::new();
        let mut features = std::collections::BTreeMap::new();
        for line in lines {
            let (key, value) = line.split_once('=').ok_or("malformed setting")?;
            if let Some(name) = key.strip_prefix("feature.") {
                if version != 3 || features.contains_key(name) {
                    return Err(format!("unknown or duplicate setting: {key}"));
                }
                let value = unhex(value)?;
                if name == RETIRED_SHADOW_LOG {
                    if !matches!(value.as_str(), "0" | "1") {
                        return Err(format!("invalid legacy feature override: {name}"));
                    }
                } else {
                    validate_feature(name, &value)?;
                }
                if value.is_empty() {
                    return Err(format!("empty feature override: {name}"));
                }
                features.insert(name.to_string(), value);
                continue;
            }
            if (version == 1
                && ["config_file", "saves_dir", "area", "fly", "no_hud"].contains(&key))
                || ![
                    "game_dir",
                    "engine_path",
                    "campaign",
                    "load",
                    "skip_videos",
                    "extra_args",
                    "config_file",
                    "saves_dir",
                    "area",
                    "fly",
                    "no_hud",
                ]
                .contains(&key)
                || fields.insert(key, value).is_some()
            {
                return Err(format!("unknown or duplicate setting: {key}"));
            }
        }
        // Older launchers could save this diagnostic even after it stopped affecting the engine.
        features.remove(RETIRED_SHADOW_LOG);
        let get = |key| -> Result<String, String> {
            let value = fields
                .get(key)
                .ok_or_else(|| format!("missing setting: {key}"))?;
            unhex(value)
        };
        let skip_videos = match get("skip_videos")?.as_str() {
            "true" => true,
            "false" => false,
            _ => return Err("invalid skip_videos value".into()),
        };
        let new_field = |key| -> Result<String, String> {
            if version == 1 {
                Ok(String::new())
            } else {
                get(key)
            }
        };
        let new_bool = |key| -> Result<bool, String> {
            if version == 1 {
                return Ok(false);
            }
            match get(key)?.as_str() {
                "true" => Ok(true),
                "false" => Ok(false),
                _ => Err(format!("invalid {key} value")),
            }
        };
        Ok(Self {
            config_file: new_field("config_file")?,
            saves_dir: new_field("saves_dir")?,
            area: new_field("area")?,
            fly: new_bool("fly")?,
            no_hud: new_bool("no_hud")?,
            game_dir: get("game_dir")?,
            engine_path: get("engine_path")?,
            campaign: get("campaign")?,
            load: get("load")?,
            skip_videos,
            extra_args: get("extra_args")?,
            features,
        })
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        // Do not replace a file the launcher cannot understand (including a future version).
        if path.exists() {
            Self::load(path)?;
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)
            .map_err(|e| format!("Cannot create settings folder {}: {e}", parent.display()))?;
        self.validate_features()?;
        let mut contents = format!("OpenDAO launcher 3\ngame_dir={}\nengine_path={}\ncampaign={}\nload={}\nskip_videos={}\nextra_args={}\nconfig_file={}\nsaves_dir={}\narea={}\nfly={}\nno_hud={}\n",
            hex(&self.game_dir), hex(&self.engine_path), hex(&self.campaign), hex(&self.load), hex(if self.skip_videos {"true"} else {"false"}), hex(&self.extra_args), hex(&self.config_file), hex(&self.saves_dir), hex(&self.area), hex(if self.fly {"true"} else {"false"}), hex(if self.no_hud {"true"} else {"false"}));
        for (name, value) in &self.features {
            if !value.is_empty() {
                contents.push_str(&format!("feature.{name}={}\n", hex(value)));
            }
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let temp = parent.join(format!(
            ".launcher-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let result = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)?;
            file.write_all(contents.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result.map_err(|e| format!("Cannot save settings {}: {e}", path.display()))
    }

    pub fn validate_features(&self) -> Result<(), String> {
        for (name, value) in &self.features {
            validate_feature(name, value)?;
        }
        Ok(())
    }

    fn apply_features(&self, command: &mut Command) -> Result<(), String> {
        self.validate_features()?;
        for (name, value) in &self.features {
            if value.is_empty() {
                continue;
            }
            let feature = crate::features::FEATURES
                .iter()
                .find(|f| f.name == name)
                .unwrap();
            if (matches!(feature.kind, crate::features::Kind::Presence)
                || name == "ORIGINS_MEM_LOG")
                && value == "0"
            {
                command.env_remove(name);
            } else {
                command.env(name, value);
            }
        }
        Ok(())
    }

    /// Construct a literal argument vector. No shell is involved in launching.
    pub fn args(&self) -> Result<Vec<OsString>, String> {
        if !self.area.is_empty() && !self.load.is_empty() {
            return Err("Choose either an area or a save slot, not both".into());
        }
        if !self.area.is_empty() && self.fly {
            return Err(
                "Fly camera is available for menu or save starts, not an area start".into(),
            );
        }
        if self.area.is_empty() && self.no_hud {
            return Err("Hidden HUD requires an area start".into());
        }
        let mut args = Vec::new();
        if !self.game_dir.is_empty() {
            args.push(self.game_dir.clone().into());
        }
        if !self.campaign.is_empty() {
            args.extend(["--campaign".into(), self.campaign.clone().into()]);
        }
        if !self.load.is_empty() {
            args.extend(["--load".into(), self.load.clone().into()]);
        }
        if !self.config_file.is_empty() {
            args.extend(["--config".into(), self.config_file.clone().into()]);
        }
        if !self.area.is_empty() {
            args.extend(["--area".into(), self.area.clone().into(), "--play".into()]);
        }
        if self.fly {
            args.push("--fly".into());
        }
        if self.no_hud {
            args.push("--no-hud".into());
        }
        if self.skip_videos {
            args.push("--skip-videos".into());
        }
        args.extend(
            split_args(&self.extra_args)?
                .into_iter()
                .map(OsString::from),
        );
        Ok(args)
    }

    pub fn launch(&self, stdout: Stdio, stderr: Stdio) -> Result<Child, String> {
        let game = if self.game_dir.is_empty() {
            std::env::var_os("DAO_PATH").map(PathBuf::from)
        } else {
            Some(PathBuf::from(&self.game_dir))
        };
        let game = game
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or("Choose a game folder or set DAO_PATH")?;
        if !game.is_dir() {
            return Err(format!(
                "Game folder does not exist or is not a directory: {}",
                game.display()
            ));
        }
        if !self.config_file.is_empty() && !Path::new(&self.config_file).is_file() {
            return Err(format!(
                "Engine configuration file not found: {}",
                self.config_file
            ));
        }
        if !self.saves_dir.is_empty() && !Path::new(&self.saves_dir).is_dir() {
            return Err(format!(
                "Save folder does not exist or is not a directory: {}",
                self.saves_dir
            ));
        }
        let engine = if self.engine_path.is_empty() {
            std::env::current_exe()
                .map_err(|e| format!("Cannot locate launcher: {e}"))?
                .with_file_name(format!("origins-engine{}", std::env::consts::EXE_SUFFIX))
        } else {
            PathBuf::from(&self.engine_path)
        };
        if !engine.is_file() {
            return Err(format!("Engine executable not found: {}", engine.display()));
        }
        let mut command = Command::new(&engine);
        command.args(self.args()?);
        self.apply_features(&mut command)?;
        command.stdout(stdout).stderr(stderr);
        if !self.saves_dir.is_empty() {
            command.env("DAO_SAVES", &self.saves_dir);
        }
        command
            .spawn()
            .map_err(|e| format!("Cannot start {}: {e}", engine.display()))
    }
}

fn validate_feature(name: &str, value: &str) -> Result<(), String> {
    use crate::features::Kind;
    let feature = crate::features::FEATURES
        .iter()
        .find(|f| f.name == name)
        .ok_or_else(|| format!("unknown feature: {name}"))?;
    let valid = value.is_empty()
        || match feature.kind {
            Kind::ExactOne | Kind::DefaultOn | Kind::Presence => value == "0" || value == "1",
            Kind::Choices(choices) => choices.iter().any(|(v, _)| *v == value),
            Kind::Number | Kind::Text | Kind::Path => !value.contains('\0'),
        };
    if valid {
        Ok(())
    } else {
        Err(format!("invalid value for feature: {name}"))
    }
}

fn hex(s: &str) -> String {
    s.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
}
fn unhex(s: &str) -> Result<String, String> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return Err("invalid encoded value".into());
    }
    let bytes = s
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let h = (pair[0] as char)
                .to_digit(16)
                .ok_or("invalid encoded value")?;
            let l = (pair[1] as char)
                .to_digit(16)
                .ok_or("invalid encoded value")?;
            Ok((h * 16 + l) as u8)
        })
        .collect::<Result<Vec<_>, &str>>()?;
    String::from_utf8(bytes).map_err(|_| "invalid UTF-8 in setting".into())
}

/// Quotes group arguments; backslashes are literal, including in Windows paths.
/// No shell expansion or command substitution is performed.
fn split_args(s: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut arg = String::new();
    let mut quote = None;
    let mut started = false;
    for c in s.chars() {
        match (quote, c) {
            (Some(q), c) if q == c => quote = None,
            (Some(_), _) => arg.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started {
                    args.push(std::mem::take(&mut arg));
                    started = false;
                }
            }
            (None, _) => {
                arg.push(c);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return Err("Additional arguments contain an unfinished quote".into());
    }
    if started {
        args.push(arg);
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip_and_preserve_invalid_file() {
        let dir = std::env::temp_dir().join(format!("opendao-model-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("settings");
        assert_eq!(
            LauncherConfig::load(&path).unwrap(),
            LauncherConfig::default()
        );
        let cfg = LauncherConfig {
            game_dir: "a path/é\n".into(),
            campaign: "a=b".into(),
            skip_videos: true,
            config_file: "graphics.ini".into(),
            saves_dir: "my saves".into(),
            area: "ost100".into(),
            fly: true,
            no_hud: true,
            extra_args: "--area 'a b'".into(),
            ..Default::default()
        };
        cfg.save(&path).unwrap();
        assert_eq!(LauncherConfig::load(&path).unwrap(), cfg);
        fs::write(&path, "bad settings").unwrap();
        assert!(cfg.save(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "bad settings");
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn feature_overrides_round_trip_and_inherit() {
        use crate::features::{Kind, FEATURES};
        let presence = FEATURES
            .iter()
            .find(|f| matches!(f.kind, Kind::Presence))
            .unwrap();
        let boolean = FEATURES
            .iter()
            .find(|f| matches!(f.kind, Kind::ExactOne | Kind::DefaultOn))
            .unwrap();
        let mut cfg = LauncherConfig::default();
        cfg.features.insert(presence.name.into(), "0".into());
        cfg.features.insert(boolean.name.into(), "0".into());
        let dir = std::env::temp_dir().join(format!("opendao-features-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("settings");
        cfg.save(&path).unwrap();
        assert_eq!(LauncherConfig::load(&path).unwrap(), cfg);
        let mut command = Command::new("engine");
        cfg.apply_features(&mut command).unwrap();
        let env: std::collections::HashMap<_, _> = command.get_envs().collect();
        assert_eq!(env.get(std::ffi::OsStr::new(presence.name)), Some(&None));
        assert_eq!(
            env.get(std::ffi::OsStr::new(boolean.name)),
            Some(&Some(std::ffi::OsStr::new("0")))
        );
        cfg.features.clear();
        cfg.save(&path).unwrap();
        assert!(LauncherConfig::load(&path).unwrap().features.is_empty());
        let mut command = Command::new("engine");
        cfg.apply_features(&mut command).unwrap();
        assert_eq!(command.get_envs().count(), 0);
        fs::write(&path, "OpenDAO launcher 3\nfeature.UNKNOWN=31\n").unwrap();
        assert!(cfg.save(&path).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn argv_is_literal_and_handles_quotes() {
        let cfg = LauncherConfig {
            game_dir: "game folder".into(),
            campaign: "my campaign".into(),
            load: "Slot_5".into(),
            skip_videos: true,
            extra_args: "--area 'a b' --config \"$(touch /tmp/nope)\" ''".into(),
            ..Default::default()
        };
        assert_eq!(
            cfg.args().unwrap(),
            vec![
                "game folder",
                "--campaign",
                "my campaign",
                "--load",
                "Slot_5",
                "--skip-videos",
                "--area",
                "a b",
                "--config",
                "$(touch /tmp/nope)",
                ""
            ]
            .into_iter()
            .map(OsString::from)
            .collect::<Vec<_>>()
        );
        assert!(split_args("'unclosed").is_err());
    }
    #[test]
    fn modes_and_windows_paths() {
        let mut cfg = LauncherConfig {
            config_file: "graphics.ini".into(),
            area: "ost100".into(),
            fly: false,
            no_hud: true,
            extra_args: r#"--config "C:\Program Files\Game\settings.ini""#.into(),
            ..Default::default()
        };
        assert_eq!(
            cfg.args().unwrap(),
            [
                "--config",
                "graphics.ini",
                "--area",
                "ost100",
                "--play",
                "--no-hud",
                "--config",
                r"C:\Program Files\Game\settings.ini"
            ]
            .iter()
            .map(OsString::from)
            .collect::<Vec<_>>()
        );
        cfg.fly = true;
        assert!(cfg.args().is_err());
        cfg.fly = false;
        cfg.load = "Slot_5".into();
        assert!(cfg.args().is_err());
        cfg.load.clear();
        cfg.area.clear();
        assert!(cfg.args().is_err());
        cfg.no_hud = false;
        cfg.fly = true;
        assert!(cfg.args().unwrap().contains(&OsString::from("--fly")));
        let old = "OpenDAO launcher 1\ngame_dir=\nengine_path=\ncampaign=\nload=\nskip_videos=66616c7365\nextra_args=\n";
        assert_eq!(
            LauncherConfig::decode(old).unwrap(),
            LauncherConfig::default()
        );
        let v2 = "OpenDAO launcher 2\ngame_dir=\nengine_path=\ncampaign=\nload=\nskip_videos=66616c7365\nextra_args=\nconfig_file=\nsaves_dir=\narea=\nfly=66616c7365\nno_hud=66616c7365\n";
        assert_eq!(
            LauncherConfig::decode(v2).unwrap(),
            LauncherConfig::default()
        );
        assert!(LauncherConfig::decode(&v2.replace("no_hud=66616c7365", "no_hud=31")).is_err());
        assert!(LauncherConfig::decode(&format!("{v2}feature.ORIGINS_BLOOM=31\n")).is_err());
        let v3 = v2.replacen("launcher 2", "launcher 3", 1);
        let legacy = format!("{v3}feature.{RETIRED_SHADOW_LOG}=31\n");
        assert_eq!(
            LauncherConfig::decode(&legacy).unwrap(),
            LauncherConfig::default()
        );
    }
    #[test]
    fn launch_rejects_missing_game_and_optional_paths() {
        let dir = std::env::temp_dir().join(format!("opendao-paths-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut cfg = LauncherConfig {
            game_dir: dir.to_string_lossy().into(),
            ..Default::default()
        };
        assert!(cfg
            .launch(Stdio::null(), Stdio::null())
            .unwrap_err()
            .contains("Game folder"));
        fs::create_dir_all(&dir).unwrap();
        cfg.config_file = dir.join("missing.ini").to_string_lossy().into();
        assert!(cfg
            .launch(Stdio::null(), Stdio::null())
            .unwrap_err()
            .contains("configuration file"));
        cfg.config_file.clear();
        cfg.saves_dir = dir.join("missing-saves").to_string_lossy().into();
        assert!(cfg
            .launch(Stdio::null(), Stdio::null())
            .unwrap_err()
            .contains("Save folder"));
        fs::remove_dir_all(dir).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn launches_child_with_literal_args() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("opendao-launch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("engine");
        let output = dir.join("args");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" \"$DAO_SAVES\" > '{}'\n",
                output.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = LauncherConfig {
            game_dir: dir.to_string_lossy().into(),
            engine_path: script.to_string_lossy().into(),
            saves_dir: dir.to_string_lossy().into(),
            extra_args: "--area 'literal value'".into(),
            ..Default::default()
        };
        assert!(cfg
            .launch(Stdio::null(), Stdio::null())
            .unwrap()
            .wait()
            .unwrap()
            .success());
        assert_eq!(
            fs::read_to_string(output).unwrap(),
            format!(
                "{}\n--area\nliteral value\n{}\n",
                dir.display(),
                dir.display()
            )
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
