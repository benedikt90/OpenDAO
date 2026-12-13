//! Publish complete slot directories and recover interrupted replacements. The retail filenames stay
//! visible together. A single OS file lock serializes the port's publishers, readers and recovery.
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[cfg(not(unix))]
const LOCK: &str = ".origins_engine-save.lock";
const PREVIOUS: &str = ".origins_engine-save-previous-";
const STAGE: &str = ".origins_engine-save-stage-";

fn valid_name(name: &str) -> bool {
    !name.starts_with('.') && Path::new(name).file_name().is_some_and(|part| part == name)
}

#[cfg(unix)]
fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_: &Path) -> io::Result<()> {
    // Windows commits directory moves with MOVEFILE_WRITE_THROUGH below.
    Ok(())
}

#[cfg(not(windows))]
use fs::rename as move_dir;

#[cfg(windows)]
fn move_dir(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    let (from, to) = (wide(from), wide(to));
    // Both paths are NUL-terminated and remain alive for the duration of the call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn recover(saves: &Path) -> io::Result<()> {
    for entry in fs::read_dir(saves)? {
        let entry = entry?;
        let file = entry.file_name();
        let Some(file) = file.to_str() else {
            continue;
        };
        let previous = file.strip_prefix(PREVIOUS);
        let Some(name) = previous.or_else(|| file.strip_prefix(STAGE)) else {
            continue;
        };
        if !valid_name(name) || !entry.file_type()?.is_dir() {
            continue;
        }
        if previous.is_none() {
            // An abandoned stage may be a partial write, or the old generation after an
            // atomic exchange. The published directory entry is made durable before cleanup.
            sync_dir(saves)?;
            fs::remove_dir_all(entry.path())?;
            continue;
        }
        let slot = saves.join(name);
        if !slot.try_exists()? {
            move_dir(entry.path().as_path(), &slot)?;
            sync_dir(saves)?;
        } else {
            // The new name is durable before the last copy of the previous generation is removed.
            sync_dir(saves)?;
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

/// Lock the save root itself on Unix. This also protects the very first overwrite of a retail
/// slot, without creating a file in a read-only retail save library.
#[cfg(unix)]
fn open_lock(saves: &Path) -> io::Result<Option<File>> {
    match File::open(saves) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

#[cfg(not(unix))]
fn open_lock(saves: &Path) -> io::Result<Option<File>> {
    let path = saves.join(LOCK);
    match File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
    {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => match File::open(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            other => other.map(Some),
        },
        Err(e) => Err(e),
    }
}

pub(crate) fn read_guard(saves: &Path) -> io::Result<Option<File>> {
    let lock = open_lock(saves)?;
    if let Some(file) = &lock {
        file.lock()?;
        recover(saves)?;
    }
    Ok(lock)
}

pub(crate) fn write_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn copy_sidecars(from: &Path, to: &Path, root: bool) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if root && (name == "savegame.das" || name == "savegame.das.met") {
            continue;
        }
        let target = to.join(name);
        let ty = entry.file_type()?;
        if ty.is_dir() {
            fs::create_dir(&target)?;
            copy_sidecars(&entry.path(), &target, false)?;
            sync_dir(&target)?;
        } else if ty.is_file() {
            let mut dest = File::create(target)?;
            io::copy(&mut File::open(entry.path())?, &mut dest)?;
            dest.sync_all()?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported save sidecar {}", entry.path().display()),
            ));
        }
    }
    Ok(())
}

#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
fn exchange(stage: &Path, slot: &Path) -> io::Result<bool> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    use rustix::io::Errno;
    match renameat_with(CWD, stage, CWD, slot, RenameFlags::EXCHANGE) {
        Ok(()) => Ok(true),
        Err(Errno::NOSYS | Errno::INVAL | Errno::OPNOTSUPP) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
fn exchange(_: &Path, _: &Path) -> io::Result<bool> {
    Ok(false)
}

/// Filesystems without a directory exchange use two durable renames. If execution stops between
/// them, recovery restores the previous folder before listing, loading or retrying the save.
fn replace_with_backup(saves: &Path, slot: &Path, stage: &Path, previous: &Path) -> io::Result<()> {
    move_dir(slot, previous)?;
    if let Err(e) = sync_dir(saves).and_then(|()| move_dir(stage, slot)) {
        move_dir(previous, slot)?;
        sync_dir(saves)?;
        return Err(e);
    }
    sync_dir(saves)?;
    // Once the new directory entry is durable, cleanup can safely wait until the next operation.
    let _ = fs::remove_dir_all(previous);
    Ok(())
}

// Retain complete, independently loadable generations while holding the publisher lock.
// Never replace a numbered retail slot or follow links while collecting backups.
fn archive(saves: &Path, slot: &Path, count: usize) -> io::Result<()> {
    if count == 0 {
        return Ok(());
    }
    let root = saves.join(".opendao-history");
    if !root.try_exists()? {
        fs::create_dir(&root)?;
    }
    if !fs::symlink_metadata(&root)?.is_dir() {
        return Err(io::Error::other("invalid history directory"));
    }
    let mut old = Vec::new();
    for item in fs::read_dir(&root)? {
        let item = item?;
        if item.file_type()?.is_dir() {
            if let Some(i) = item
                .file_name()
                .to_str()
                .and_then(|s| s.strip_prefix("QuickSave_"))
                .and_then(|s| s.parse::<u64>().ok())
            {
                old.push(i);
            }
        }
    }
    old.sort_unstable();
    let next = old.last().copied().unwrap_or_default().saturating_add(1);
    let stage = saves.join(format!("{STAGE}archive"));
    fs::create_dir(&stage)?;
    copy_sidecars(slot, &stage, false)?;
    sync_dir(&stage)?;
    move_dir(&stage, &root.join(format!("QuickSave_{next}")))?;
    sync_dir(&root)?;
    for &index in old.iter().take((old.len() + 1).saturating_sub(count)) {
        fs::remove_dir_all(root.join(format!("QuickSave_{index}")))?;
    }
    Ok(())
}

pub(crate) fn publish(
    saves: &Path,
    name: &str,
    prepare: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    if !valid_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid save slot name",
        ));
    }
    fs::create_dir_all(saves)?;
    let _guard = read_guard(saves)?.ok_or_else(|| {
        io::Error::new(io::ErrorKind::PermissionDenied, "cannot lock save folder")
    })?;
    let slot = saves.join(name);
    let stage = saves.join(format!("{STAGE}{name}"));
    fs::create_dir(&stage)?;
    let exists = slot.try_exists()?;
    let prepared = (|| {
        if exists {
            if !fs::symlink_metadata(&slot)?.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "save slot is not a directory",
                ));
            }
            copy_sidecars(&slot, &stage, true)?;
        }
        prepare(&stage)?;
        if exists && name == crate::save_snapshot::QUICK_SAVE {
            archive(saves, &slot, crate::save_snapshot::history_count())?;
        }
        sync_dir(&stage)?;
        sync_dir(saves)
    })();
    if let Err(e) = prepared {
        let _ = fs::remove_dir_all(&stage);
        return Err(e);
    }
    if !exists {
        move_dir(&stage, &slot)?;
        sync_dir(saves)?;
    } else if exchange(&stage, &slot)? {
        sync_dir(saves)?;
        let _ = fs::remove_dir_all(&stage);
    } else {
        replace_with_backup(
            saves,
            &slot,
            &stage,
            &saves.join(format!("{PREVIOUS}{name}")),
        )?;
    }
    Ok(slot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("origins_engine-slot-{name}-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    const MEMBERS: [&str; 4] = ["savegame.das", "savegame.das.met", "screen.dds", "Hero.jpg"];

    fn write_generation(dir: &Path, data: &[u8]) -> io::Result<()> {
        for file in MEMBERS {
            write_file(&dir.join(file), data)?;
        }
        Ok(())
    }

    #[test]
    fn rotation_keeps_complete_previous_generations() {
        let root = test_root("rotation");
        let slot = root.join("QuickSave_1");
        fs::create_dir_all(&slot).unwrap();
        for value in 1..=3u8 {
            write_generation(&slot, &[value]).unwrap();
            archive(&root, &slot, 2).unwrap();
        }
        let history = root.join(".opendao-history");
        assert!(!history.join("QuickSave_1").exists());
        for i in [2, 3] {
            for file in MEMBERS {
                assert_eq!(
                    fs::read(history.join(format!("QuickSave_{i}")).join(file)).unwrap(),
                    [i]
                );
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_slot_publishes_never_mix_generations() {
        let saves = test_root("concurrent");
        let slot = publish(&saves, "QuickSave_1", |stage| {
            write_generation(stage, b"original")
        })
        .unwrap();
        std::thread::scope(|scope| {
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
            for bytes in [b"first".as_slice(), b"second"] {
                let barrier = barrier.clone();
                let saves = &saves;
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..4 {
                        publish(saves, "QuickSave_1", |stage| write_generation(stage, bytes))
                            .unwrap();
                    }
                });
            }
            barrier.wait();
            for _ in 0..16 {
                let _lock = read_guard(&saves).unwrap();
                let state = fs::read(slot.join(MEMBERS[0])).unwrap();
                for file in &MEMBERS[1..] {
                    assert_eq!(fs::read(slot.join(file)).unwrap(), state);
                }
            }
        });
        fs::remove_dir_all(saves).unwrap();
    }

    #[test]
    fn interrupted_directory_renames_restore_the_correct_generation() {
        let saves = test_root("backup");
        let name = "QuickSave_1";
        let slot = publish(&saves, name, |stage| write_generation(stage, b"previous")).unwrap();
        let previous = saves.join(format!("{PREVIOUS}{name}"));
        let stage = saves.join(format!("{STAGE}{name}"));
        // The second rename fails. The previous generation must already be back when we return.
        assert!(replace_with_backup(&saves, &slot, &stage, &previous).is_err());
        assert_eq!(fs::read(slot.join(MEMBERS[0])).unwrap(), b"previous");
        // A process exits immediately after moving the old slot to its backup.
        fs::create_dir(&stage).unwrap();
        write_generation(&stage, b"uncommitted").unwrap();
        move_dir(&slot, &previous).unwrap();
        assert_eq!(
            crate::save_snapshot::read_slot(&slot.join(MEMBERS[0]))
                .unwrap()
                .0,
            b"previous"
        );
        assert!(!previous.exists() && !stage.exists());
        // If it instead exited after installing the next generation, listing keeps that generation.
        move_dir(&slot, &previous).unwrap();
        fs::create_dir(&slot).unwrap();
        write_generation(&slot, b"committed").unwrap();
        assert_eq!(crate::das::list_saves(&saves).unwrap().len(), 1);
        assert!(!previous.exists());
        for file in MEMBERS {
            assert_eq!(fs::read(slot.join(file)).unwrap(), b"committed");
        }
        fs::remove_dir_all(saves).unwrap();
    }

    #[test]
    #[ignore = "needs two retail save folders (DAO_SAVES or the sample saves)"]
    fn a_retail_slot_survives_failure_after_each_staged_file_and_can_be_retried() {
        let library = std::env::var_os("DAO_SAVES")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap())
                    .join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
            });
        let root = test_root("retail");
        let saves = root.join("Hero/Saves");
        let name = "QuickSave_1";
        let slot = saves.join(name);
        fs::create_dir_all(slot.join("Extras")).unwrap();
        let old = library.join("Slot_5");
        let next = library.join("Slot_8");
        let old_files = MEMBERS.map(|f| fs::read(old.join(f)).unwrap());
        let next_files = MEMBERS.map(|f| fs::read(next.join(f)).unwrap());
        for (file, bytes) in MEMBERS.iter().zip(&old_files) {
            fs::write(slot.join(file), bytes).unwrap();
        }
        fs::write(slot.join("Extras/journal.txt"), b"retained").unwrap();
        for (fail_at, failed) in MEMBERS.iter().enumerate() {
            let result = publish(&saves, name, |stage| {
                for (index, (file, bytes)) in MEMBERS.iter().zip(&next_files).enumerate() {
                    write_file(&stage.join(file), bytes)?;
                    if index == fail_at {
                        return Err(io::Error::other("injected storage failure"));
                    }
                }
                Ok(())
            });
            assert!(result.is_err());
            for (file, expected) in MEMBERS.iter().zip(&old_files) {
                assert_eq!(
                    fs::read(slot.join(file)).unwrap(),
                    *expected,
                    "failure after {}",
                    failed
                );
            }
            assert_eq!(
                fs::read(slot.join("Extras/journal.txt")).unwrap(),
                b"retained"
            );
        }
        let tree = crate::das::parse(&next_files[0]).unwrap();
        let met = crate::das::parse_met(&next_files[1]).unwrap();
        // A non-directory donor makes the normal writer fail while preparing the portrait,
        // after it has successfully written all three other new files.
        assert!(crate::save_snapshot::write_save_with_portrait(
            &saves,
            name,
            &tree,
            &met,
            Some(&next_files[2]),
            Some(&next.join("screen.dds")),
            || None
        )
        .is_err());
        for (file, expected) in MEMBERS.iter().zip(&old_files) {
            assert_eq!(fs::read(slot.join(file)).unwrap(), *expected);
        }
        crate::save_snapshot::write_save_with_portrait(
            &saves,
            name,
            &tree,
            &met,
            Some(&next_files[2]),
            Some(&next),
            || panic!("use the donor portrait"),
        )
        .unwrap();
        let (bytes, time) = crate::save_snapshot::read_slot(&slot.join(MEMBERS[0])).unwrap();
        assert_eq!(
            crate::das::facts(&crate::das::parse(&bytes).unwrap()).unwrap(),
            crate::das::facts(&tree).unwrap()
        );
        assert_eq!(
            time,
            crate::save_snapshot::played_seconds_of(&next.join(MEMBERS[0]))
        );
        assert_eq!(fs::read(slot.join(MEMBERS[2])).unwrap(), next_files[2]);
        assert_eq!(fs::read(slot.join(MEMBERS[3])).unwrap(), next_files[3]);
        assert_eq!(fs::read(root.join("Hero/Hero.jpg")).unwrap(), next_files[3]);
        assert_eq!(
            fs::read(slot.join("Extras/journal.txt")).unwrap(),
            b"retained"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
