//! Drives a whole conversation through the `--play` window's scripted input, offscreen. The lines
//! print to stdout as they are shown. Needs a Dragon Age: Origins install in `DAO_PATH` and is
//! skipped without one.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_origins-engine");

fn install() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("DAO_PATH")?);
    dir.join("packages/core").is_dir().then_some(dir)
}

/// Enter after the village was abandoned and Connor defeated in the hall.
/// The area script activates the merchant. Walk up to him and skip his opening
/// delivery, since replies intentionally ignore input while he is speaking.
const MEET_MERCHANT: &str = "wait 10;escape;wait 10;plot arl100pt_siege_prep 12;\
    plot arl100pt_enter_castle 22;wait 5;area arl100ar_redcliffe_village;wait 100;\
    place 274,291;use arl100cr_despmerch;wait 150;escape;wait 10";

/// Run the encounter through normal player input and return its conversation log.
fn play(install: &Path, script: &str, name: &str, frames: &str) -> String {
    let shot = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.png"));
    let output = Command::new(BIN)
        .arg(install)
        .env("ORIGINS_FIXED_DT_MS", "17")
        .env("DAO_SCRIPT_SEED", "1")
        .args([
            "--play",
            "--skip-videos",
            "--area",
            "den220ar_noble_tavern",
            "--size",
            "1024x768",
            "--script-input",
            &format!("{MEET_MERCHANT};{script}"),
        ])
        .args(["--screenshot", shot.to_str().unwrap(), "--frames", frames])
        .output()
        .expect("running origins_engine");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn a_conversation_runs_to_its_end_by_clicks() {
    let Some(install) = install() else {
        eprintln!("DAO_PATH is not set, nothing to test");
        return;
    };
    // The first answer leads to three deliveries, each with a continue button.
    let mut script = String::from("click 200,687");
    for _ in 0..3 {
        script.push_str(";wait 18;escape;wait 12;click 512,400");
    }
    let out = play(&install, &script, "conversation-clicks", "400");
    assert!(
        out.contains("[talk] You: I'm not trying to rob you."),
        "{out}"
    );
    assert!(
        // The label is the merchant's tag now (it was the hero's name, the hero having talked alone)
        out.contains("I had my own shop in Lothering"),
        "{out}"
    );
    assert!(out.contains("(the conversation ends)"), "{out}");
}

#[test]
fn a_number_key_chooses_the_reply_of_its_number() {
    let Some(install) = install() else {
        eprintln!("DAO_PATH is not set, nothing to test");
        return;
    };
    let out = play(&install, "key 2:1;wait 60", "conversation-key", "365");
    assert!(
        out.contains("[talk] You: You were robbed? By who?"),
        "{out}"
    );
    assert!(!out.contains("(the conversation ends)"), "{out}");
}
