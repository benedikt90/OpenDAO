//! A camp round trip with no party picker change keeps the party (pass 433). The save's companions go to the camp
//! when the party enters it (their follower state is 2), and the camp exit's party picker takes them back with its
//! default selection. `play camp leave` skipped that picker, so the companions stayed in the camp and the party was
//! the hero and the summon. Needs a Dragon Age: Origins install in `DAO_PATH` and a save folder in `DAO_CAMP_SAVES`
//! (a `Saves` folder with `Slot_7`: the Lair of the Werewolves, with Morrigan, Alistair and Sten in the party). Skipped
//! without them.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_origins-engine");

fn install() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("DAO_PATH")?);
    dir.join("packages/core").is_dir().then_some(dir)
}

#[test]
fn a_camp_round_trip_with_no_picker_change_keeps_the_companions() {
    let Some(install) = install() else {
        eprintln!("DAO_PATH is not set, nothing to test");
        return;
    };
    let Some(saves) = std::env::var_os("DAO_CAMP_SAVES") else {
        eprintln!("DAO_CAMP_SAVES is not set, nothing to test");
        return;
    };
    let script = Path::new(env!("CARGO_TARGET_TMPDIR")).join("camp_round_trip.txt");
    std::fs::write(
        &script,
        "load Slot_7\nplay auto\nframes 60\nplay camp enter\nframes 1500\nplay camp leave\nframes 1500\nstatus\n",
    )
    .expect("writing the script");
    let output = Command::new(BIN)
        .arg(&install)
        .env("DAO_SAVES", &saves)
        .args(["--skip-videos", "--menu-script"])
        .arg(format!("@{}", script.display()))
        .output()
        .expect("running origins_engine");
    let out = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let last = out
        .lines()
        .rfind(|line| line.starts_with("status:"))
        .expect("a status line after the trip");
    assert!(
        last.contains("area ntb340ar_lair_of_werewolves"),
        "the trip returns to the pre-camp area: {last}"
    );
    for companion in ["gen00fl_morrigan", "gen00fl_alistair", "gen00fl_sten"] {
        assert!(
            last.contains(companion),
            "{companion} is in the party after the round trip: {last}"
        );
    }
}
