//! Script-visible values from the selected installation's DragonAge.ini.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::det::HashMap;

#[derive(Default)]
pub(crate) struct GameIni {
    path: Option<PathBuf>,
    stamp: Option<(SystemTime, u64)>,
    sections: HashMap<String, HashMap<String, String>>,
}

impl GameIni {
    pub(crate) fn from_install(root: Option<&Path>) -> Self {
        let path = root
            .and_then(crate::campaigns::original_settings)
            .map(|settings| {
                crate::campaigns::find_entry(&settings, "DragonAge.ini")
                    .unwrap_or_else(|| settings.join("DragonAge.ini"))
            });
        let mut ini = Self {
            path,
            ..Default::default()
        };
        ini.refresh();
        ini
    }

    pub(crate) fn refresh(&mut self) {
        let Some(path) = &self.path else { return };
        let stamp = std::fs::metadata(path)
            .ok()
            .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
        if self.stamp != stamp {
            self.sections = std::fs::read(path)
                .map(|bytes| Self::parse(&bytes).sections)
                .unwrap_or_default();
            self.stamp = stamp;
        }
    }

    fn parse(bytes: &[u8]) -> Self {
        use encoding_rs::{Encoding, WINDOWS_1252};
        let text = if let Some((encoding, bom)) = Encoding::for_bom(bytes) {
            encoding.decode_without_bom_handling(&bytes[bom..]).0
        } else {
            WINDOWS_1252.decode_without_bom_handling(bytes).0
        };
        let mut ini = Self::default();
        let mut current = None;
        for line in text.lines().map(str::trim) {
            if line.starts_with(';') || line.is_empty() {
                continue;
            }
            if let Some(section) = line.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
                // Online settings are private to the engine.
                current = (!section.eq_ignore_ascii_case("OnlineOptions")).then(|| {
                    ini.sections
                        .entry(section.to_ascii_lowercase())
                        .or_default()
                });
            } else if let (Some(section), Some((key, value))) =
                (current.as_deref_mut(), line.split_once('='))
            {
                let value = value.trim();
                let unquote = |quote| value.strip_prefix(quote)?.strip_suffix(quote);
                let value = unquote('"').or_else(|| unquote('\'')).unwrap_or(value);
                section
                    .entry(key.trim().to_ascii_lowercase())
                    .or_insert_with(|| value.to_owned());
            }
        }
        ini
    }

    pub(crate) fn special_move_floaties(&self) -> bool {
        self.read("GameOptions", "ShowSpecialMoveFloaties") != "0"
    }

    pub(crate) fn read(&self, section: &str, key: &str) -> &str {
        if section == "OnlineOptions" {
            return "Access Denied";
        }
        self.sections
            .get(&section.to_ascii_lowercase())
            .and_then(|s| s.get(&key.to_ascii_lowercase()))
            .map(String::as_str)
            .filter(|&value| value != "(UNASSIGNED)")
            .unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::GameIni;

    /// Strings recorded by handler 809 in the original Slot 2 pre-save script,
    /// including the Win32 profile lookup's case, quoting and first-key semantics.
    #[test]
    fn original_script_queries() {
        use crate::script::host::{testing::invoke, DaHost};
        use nwscript::Variable;
        let mut world = crate::world::test_world();
        world.game_ini = GameIni::parse(b"[DebugOptions]\r\nSkipCharGen=47\r\nE3Mode=ModeExample\r\n[RustComparison]\r\nQuoted=\"inside quotes\"\r\nSentinel=(UNASSIGNED)\r\nLiteral=(unassigned)\r\nDuplicate=First\r\nDuplicate=Second\r\n[GameOptions]\r\nShowSpecialMoveFloaties=0\r\n");
        for (section, key, answer) in [
            ("DebugOptions", "SkipCharGen", "47"),
            ("debugoptions", "e3mode", "ModeExample"),
            ("RustComparison", "Quoted", "inside quotes"),
            ("RustComparison", "Sentinel", ""),
            ("RustComparison", "Literal", "(unassigned)"),
            ("RustComparison", "Duplicate", "First"),
            ("RustComparison", "Missing", ""),
            ("OnlineOptions", "RustComparison", "Access Denied"),
            ("onlineoptions", "RustComparison", ""),
            ("GameOptions", "ShowSpecialMoveFloaties", "0"),
            ("SkipCharGen", "DebugOptions", ""),
        ] {
            let mut host = DaHost::dao(&mut world);
            let result = invoke(
                &mut host,
                "ReadIniEntry",
                vec![
                    Variable::String(section.into()),
                    Variable::String(key.into()),
                ],
            );
            assert_eq!(result, Variable::String(answer.into()));
        }
        let query = |world: &mut crate::world::World| {
            invoke(
                &mut DaHost::dao(world),
                "GetShowSpecialMoveFloaties",
                vec![],
            )
        };
        assert_eq!(query(&mut world), Variable::Int(0));
        world.set_special_move_floaties(true);
        assert_eq!(query(&mut world), Variable::Int(1));
    }
}
