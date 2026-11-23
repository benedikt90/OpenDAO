//! Runs the `origins_engine --sweep` command. The install tests need a Dragon Age: Origins install in
//! `DAO_PATH` and are skipped without one.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_origins-engine");

fn origins_engine(args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .output()
        .expect("running origins_engine")
}

fn install() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("DAO_PATH")?);
    dir.join("packages/core").is_dir().then_some(dir)
}

fn out_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn sweep_without_an_install_fails_cleanly() {
    let missing = Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-such-install");
    let output = origins_engine(&[
        missing.to_str().unwrap(),
        "--sweep",
        "--out",
        out_dir("unused").to_str().unwrap(),
    ]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("error:"), "{stderr}");
    assert!(!out_dir("unused").join("report.json").exists());
}

#[test]
fn sweep_rejects_options_it_does_not_use() {
    let output = origins_engine(&["x", "--sweep", "--area", "arl100ar_redcliffe_village"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--sweep cannot be combined"));
}

#[test]
fn sweep_one_area_writes_the_report() {
    let Some(game) = install() else {
        eprintln!("DAO_PATH is not set to an install: skipping");
        return;
    };
    let out = out_dir("one-area");
    let output = origins_engine(&[
        game.to_str().unwrap(),
        "--sweep",
        "--out",
        out.to_str().unwrap(),
        "--jobs",
        "1",
        "--size",
        "64x48",
        "--only",
        "arl170ar_general_store",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json = std::fs::read_to_string(out.join("report.json")).expect("report.json");
    assert!(json.contains("\"total\":1,"), "{json}");
    assert!(json.contains("\"ok\":1,"), "{json}");
    assert!(
        json.contains("\"name\":\"arl170ar_general_store\""),
        "{json}"
    );
    assert!(json.contains("\"status\":\"ok\""), "{json}");
    assert!(out.join("areas/arl170ar_general_store.png").is_file());
    assert!(out.join("contact-01.png").is_file());
    let md = std::fs::read_to_string(out.join("report.md")).expect("report.md");
    assert!(md.contains("## Every area"), "{md}");
}

#[test]
fn sweep_reports_a_timeout_and_keeps_going() {
    let Some(game) = install() else {
        eprintln!("DAO_PATH is not set to an install: skipping");
        return;
    };
    let out = out_dir("timeout");
    let output = origins_engine(&[
        game.to_str().unwrap(),
        "--sweep",
        "--out",
        out.to_str().unwrap(),
        "--jobs",
        "1",
        "--timeout",
        "0",
        "--only",
        "arl170ar_general_store,arl100ar_redcliffe_village",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json = std::fs::read_to_string(out.join("report.json")).expect("report.json");
    assert!(json.contains("\"timeout\":2,"), "{json}");
}
