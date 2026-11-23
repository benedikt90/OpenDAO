//! The screenshots gallery (`guiscreenshots.gfx`, pass 641). The movie counts the members of
//! `GUIScreenshots.Screenshots` (`ExternalCommands.GetNumMembers`) and loads each one's picture by the name its
//! value holds (`MovieUtils.LoadImageWithMaxSize`, which asks `img://<name>`). The port's screenshots are PNG
//! files in the folder `DAO_SCREENSHOTS` (`Front::take_screenshot`), so a member's name is `FILE:<path>`, the
//! prefix the image source reads from disk (the save screen's `screen.dds` goes the same way).
//!
//! The movie keeps each picture's check box in `GUIScreenshots.Selected.<i>` (it sets the value with
//! `ExternalCommands.SetValue`). Its three buttons send `GUIScreenshots.SelectNoneAllScreenshots` (Select None / All),
//! `GUIScreenshots.DeleteScreenshots` (after its confirmation box) and `GUIScreenshots.UploadScreenshots`
//! (online; out of scope, nothing is done). Close sends `GameModeController.HideGUIScreen`, which every screen
//! shares. What the exe does on the two messages is not traced: Delete removes the files that are checked, and
//! Select None / All checks every picture, or clears them when all are checked already (the label says "none /
//! all"; GUESSED).

use std::path::{Path, PathBuf};

use flash::avm::HostValue;

use crate::guibackend::GuiBackend;

/// The list the movie counts.
pub const LIST: &str = "GUIScreenshots.Screenshots";
const SELECTED: &str = "GUIScreenshots.Selected";
const PREFIX: &str = "FILE:";
/// The most pictures the gallery lists.
pub const MAX_MEMBERS: usize = 200;

/// The folder the gallery lists and a screenshot is written to: `DAO_SCREENSHOTS`, else the exe's own place,
/// `Documents/BioWare/Dragon Age/Screenshots/User` under the home folder (the key `SCREENSHOTS_USER`; the exact path
/// under the documents is GUESSED), so a player who sets nothing still gets files. None without a home folder.
pub fn folder() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("DAO_SCREENSHOTS") {
        return Some(PathBuf::from(dir));
    }
    let home = std::env::var_os("HOME")?;
    Some(default_folder_in(Path::new(&home)))
}

/// The default screenshots folder under the home folder `home`.
fn default_folder_in(home: &Path) -> PathBuf {
    home.join("Documents/BioWare/Dragon Age/Screenshots/User")
}

/// The picture files of `folder` (`.png`, `.dds`, `.jpg`), oldest name first.
pub fn files(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "dds" | "jpg"))
        })
        .collect();
    files.sort_by(|a, b| {
        // Screenshot_2 before Screenshot_10: by length, then by name
        let (a, b) = (a.to_string_lossy(), b.to_string_lossy());
        a.len().cmp(&b.len()).then_with(|| a.cmp(&b))
    });
    files.truncate(MAX_MEMBERS);
    files
}

/// The attributes the movie reads for member `index`.
pub fn member_attributes(index: usize) -> [String; 4] {
    [
        format!("{LIST}.{index}"),
        format!("{SELECTED}.{index}"),
        format!("GUIScreenshots.Online.{index}"),
        format!("GUIScreenshots.Descriptions.{index}"),
    ]
}

/// The description box of a picture (`GUIScreenshots.Descriptions.<i>`): its file name and the date it was taken
/// (the file's time, UTC), e.g. `Screenshot_12 (2026-11-09 04:21)`. GUESSED: the movie's box is a text line under the
/// picture and the install says nothing of what the original wrote there; the port has no area or hero to name.
pub fn description_of(path: &Path) -> String {
    let name = path
        .file_stem()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let taken = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| super::saveload::format_utc(d.as_secs() as i64));
    match taken {
        Some(date) => format!("{name} ({date})"),
        None => name,
    }
}

/// The values of a gallery of `files`: each picture's name, unchecked, not online, no description.
pub fn values(files: &[PathBuf]) -> Vec<(String, HostValue)> {
    let mut values = Vec::new();
    for (index, path) in files.iter().enumerate() {
        let [name, selected, online, description] = member_attributes(index);
        values.push((
            name,
            HostValue::String(format!("{PREFIX}{}", path.display()).into()),
        ));
        values.push((selected, HostValue::Number(0.0)));
        values.push((online, HostValue::Number(0.0)));
        values.push((description, HostValue::String(description_of(path).into())));
    }
    values
}

/// The picture files the backend's list names, in order.
fn listed(backend: &GuiBackend) -> Vec<PathBuf> {
    (0..MAX_MEMBERS)
        .map_while(|index| match backend.value(&format!("{LIST}.{index}")) {
            HostValue::String(name) => Some(PathBuf::from(
                name.strip_prefix(PREFIX).unwrap_or(&name).to_string(),
            )),
            _ => None,
        })
        .collect()
}

fn checked(backend: &GuiBackend, index: usize) -> bool {
    matches!(backend.value(&format!("{SELECTED}.{index}")), HostValue::Number(n) if n != 0.0)
}

/// `GUIScreenshots.SelectNoneAllScreenshots`: check every picture, or clear the check boxes when all are checked.
pub fn select_none_all(backend: &mut GuiBackend) {
    let count = listed(backend).len();
    let all = count > 0 && (0..count).all(|index| checked(backend, index));
    for index in 0..count {
        backend.set_value(
            &format!("{SELECTED}.{index}"),
            HostValue::Number(f64::from(!all)),
        );
    }
}

/// `GUIScreenshots.DeleteScreenshots`: remove the files that are checked, and list the rest (unchecked) in their
/// place. Returns the files removed.
pub fn delete_selected(backend: &mut GuiBackend) -> Vec<PathBuf> {
    let files = listed(backend);
    let mut removed = Vec::new();
    let mut kept = Vec::new();
    for (index, path) in files.iter().enumerate() {
        if checked(backend, index) && std::fs::remove_file(path).is_ok() {
            removed.push(path.clone());
        } else {
            kept.push(path.clone());
        }
    }
    for index in kept.len()..files.len() {
        for name in member_attributes(index) {
            backend.remove_value(&name);
        }
    }
    for (name, value) in values(&kept) {
        backend.set_value(&name, value);
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_folder_is_the_documents_screenshots_user() {
        assert_eq!(
            default_folder_in(Path::new("/home/p")),
            PathBuf::from("/home/p/Documents/BioWare/Dragon Age/Screenshots/User")
        );
    }

    fn gallery(tag: &str, count: usize) -> (PathBuf, Vec<PathBuf>) {
        let dir = std::env::temp_dir().join(format!("origins_engine-shots-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut made = Vec::new();
        for n in 1..=count {
            let path = dir.join(format!("Screenshot_{n}.png"));
            std::fs::write(&path, b"not a picture").unwrap();
            made.push(path);
        }
        (dir, made)
    }

    fn backend_with(files: &[PathBuf]) -> GuiBackend {
        let mut backend = GuiBackend::new(Box::new(crate::guibackend::NoGameCallbacks));
        for (name, value) in values(files) {
            backend.set_value(&name, value);
        }
        backend
    }

    #[test]
    fn the_folders_pictures_are_listed_in_numeric_order() {
        let (dir, made) = gallery("order", 11);
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        assert_eq!(files(&dir), made, "Screenshot_2 comes before Screenshot_10");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_picture_is_named_by_its_file_for_the_image_source() {
        let (dir, made) = gallery("name", 1);
        let values = values(&made);
        assert_eq!(
            values[0],
            (
                format!("{LIST}.0"),
                HostValue::String(format!("FILE:{}", made[0].display()).into())
            )
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_picture_is_described_by_its_file_name_and_date() {
        let (dir, made) = gallery("describe", 1);
        let text = description_of(&made[0]);
        let stem = made[0].file_stem().unwrap().to_string_lossy().into_owned();
        assert!(text.starts_with(&format!("{stem} (20")), "{text}");
        assert!(text.ends_with(')'));
        let values = values(&made);
        assert_eq!(
            values[3],
            (
                "GUIScreenshots.Descriptions.0".to_string(),
                HostValue::String(text.into())
            )
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_removes_the_checked_pictures_and_closes_the_list_up() {
        let (dir, made) = gallery("delete", 3);
        let mut backend = backend_with(&made);
        backend.set_value(&format!("{SELECTED}.1"), HostValue::Number(1.0));
        let removed = delete_selected(&mut backend);
        assert_eq!(removed, vec![made[1].clone()]);
        assert!(!made[1].exists() && made[0].exists() && made[2].exists());
        assert_eq!(listed(&backend), vec![made[0].clone(), made[2].clone()]);
        assert_eq!(backend.value(&format!("{LIST}.2")), HostValue::Null);
        assert!(!checked(&backend, 0) && !checked(&backend, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn select_none_all_checks_everything_then_clears() {
        let (dir, made) = gallery("select", 2);
        let mut backend = backend_with(&made);
        select_none_all(&mut backend);
        assert!(checked(&backend, 0) && checked(&backend, 1));
        select_none_all(&mut backend);
        assert!(!checked(&backend, 0) && !checked(&backend, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
