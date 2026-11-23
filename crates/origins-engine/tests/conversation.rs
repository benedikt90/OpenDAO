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

/// Run the play view of `area` with `script`, and return its stdout.
fn play(install: &Path, script: &str, name: &str, frames: &str) -> String {
    let shot = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.png"));
    let output = Command::new(BIN)
        .arg(install)
        .args([
            "--play",
            "--skip-videos",
            "--area",
            "arl100ar_redcliffe_village",
            "--script-input",
            script,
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
    // The module start of `--area` plays the intro cutscene (as a new game does), which takes the
    // clicks, so it is skipped first. Then the first reply by a click, then a click on the continue
    // of each line after it
    let mut script =
        String::from("wait 5;escape;wait 60;talk arl100cr_despmerch;wait 60;click 200,687");
    for _ in 0..23 {
        script.push_str(";wait 60;click 512,400");
    }
    let out = play(&install, &script, "conversation-clicks", "1600");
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
    // The intro cutscene of the module start (as in the test above) takes the talk and the number key, so it is
    // skipped first (pass 144: the test failed on the intro cutscene of c4de937b).
    let out = play(
        &install,
        "wait 5;escape;wait 60;talk arl100cr_despmerch;wait 60;key 2:1;wait 60",
        "conversation-key",
        "1000",
    );
    assert!(
        out.contains("[talk] You: You were robbed? By who?"),
        "{out}"
    );
    assert!(!out.contains("(the conversation ends)"), "{out}");
}
