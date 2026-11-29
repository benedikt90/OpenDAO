//! Native OpenDAO desktop launcher. The embedded Tk interface talks to this executable over pipes.
mod features;
mod model;
use model::{default_config_path, LauncherConfig};
use std::io::{self, BufRead, Read, Write};
use std::process::{Command, ExitCode, Stdio};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if std::env::args()
                .nth(1)
                .unwrap_or_default()
                .starts_with("--ui-")
            {
                let _ = writeln!(io::stdout(), "{e}");
            } else {
                eprintln!("{e}");
            }
            ExitCode::FAILURE
        }
    }
}
fn run() -> Result<(), String> {
    let action = std::env::args().nth(1).unwrap_or_default();
    if action == "--ui-features" {
        return write_features();
    }
    let path = default_config_path()?;
    match action.as_str() {
        "--ui-load" => {
            write_config(&LauncherConfig::load(&path)?)?;
            Ok(())
        }
        "--ui-save" => {
            let c = read_config()?;
            c.args()?;
            c.save(&path)?;
            println!("Settings saved.");
            Ok(())
        }
        "--ui-launch" => {
            let c = read_config()?;
            // Validate arguments before saving. A launch error explicitly reports that the settings were saved.
            c.args()?;
            c.save(&path)?;
            let (output, writer) = io::pipe().map_err(|e| e.to_string())?;
            let stderr = writer.try_clone().map_err(|e| e.to_string())?;
            let mut child = c
                .launch(Stdio::from(writer), Stdio::from(stderr))
                .map_err(|e| format!("Settings saved, but the player could not start: {e}"))?;
            println!("Player started. Settings saved.");
            io::stdout().flush().map_err(|e| e.to_string())?;
            let diagnostics = player_diagnostics(output, io::stderr().lock());
            let result = child.wait().map_err(|e| e.to_string())?;
            if result.success() {
                let _ = writeln!(io::stdout(), "Player exited successfully.");
            } else {
                let detail =
                    diagnostics.unwrap_or_else(|e| format!("Could not read player output: {e}"));
                let summary = format!("Player exited with {result}.");
                return Err(if detail.is_empty() {
                    summary
                } else {
                    format!("{summary}\n{detail}")
                });
            }
            Ok(())
        }
        "" => launch_ui(),
        _ => Err("This launcher takes no command-line arguments.".into()),
    }
}

/// Keep the most recent player output for the launcher's error window while streaming it to the terminal.
fn player_diagnostics(mut output: impl Read, mut mirror: impl Write) -> io::Result<String> {
    const LIMIT: usize = 4096;
    let mut recent = Vec::with_capacity(2 * LIMIT);
    let mut buffer = [0; LIMIT];
    loop {
        let count = match output.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let bytes = &buffer[..count];
        let _ = mirror.write_all(bytes);
        recent.extend_from_slice(bytes);
        recent.drain(..recent.len().saturating_sub(LIMIT));
    }
    Ok(String::from_utf8_lossy(&recent).trim().to_owned())
}

#[cfg(test)]
#[test]
fn launcher_diagnostics_keeps_only_the_tail_and_mirrors_all_output() {
    let mut output = vec![b'a'; 6000];
    output.extend(b"\nUnable to open the selected save.\n");
    let mut mirror = Vec::new();
    let diagnostics = player_diagnostics(output.as_slice(), &mut mirror).unwrap();
    assert_eq!(mirror, output);
    assert_eq!(diagnostics.len(), 4095);
    assert!(diagnostics.ends_with("Unable to open the selected save."));
}
fn launch_ui() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // Probe the interpreter without opening a window; Homebrew Python may not include Tk.
    #[cfg(target_os = "macos")]
    let candidates: &[(&str, &[&str])] = &[
        ("/usr/local/bin/python3", &[]),
        ("/usr/bin/python3", &[]),
        ("python3", &[]),
    ];
    #[cfg(target_os = "windows")]
    let candidates: &[(&str, &[&str])] = &[("py", &["-3"]), ("python", &[])];
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let candidates: &[(&str, &[&str])] = &[("python3", &[])];
    for (program, prefix) in candidates {
        let ok = Command::new(program)
            .args(*prefix)
            .args(["-c", "import tkinter"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            let status = Command::new(program)
                .args(*prefix)
                .arg("-c")
                .arg(include_str!("launcher.py"))
                .arg(&exe)
                .status()
                .map_err(|e| format!("Could not start launcher window: {e}"))?;
            return if status.success() {
                Ok(())
            } else {
                Err(format!("Launcher window exited with {status}"))
            };
        }
    }
    Err("OpenDAO requires Python 3 with tkinter to display its launcher window. Install Python with Tk support and try again.".into())
}
fn read_config() -> Result<LauncherConfig, String> {
    let lines: Vec<String> = io::stdin()
        .lock()
        .lines()
        .take(12 + features::FEATURES.len())
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    if lines.len() != 11 + features::FEATURES.len() {
        return Err("Incomplete launcher settings".into());
    }
    let vals = lines
        .iter()
        .map(|s| decode(s))
        .collect::<Result<Vec<_>, _>>()?;
    let features = features::FEATURES
        .iter()
        .zip(&vals[11..])
        .filter(|(_, value)| !value.is_empty())
        .map(|(feature, value)| (feature.name.to_string(), value.clone()))
        .collect();
    let config = LauncherConfig {
        game_dir: vals[0].clone(),
        engine_path: vals[1].clone(),
        campaign: vals[2].clone(),
        load: vals[3].clone(),
        skip_videos: vals[4] == "1",
        extra_args: vals[5].clone(),
        config_file: vals[6].clone(),
        saves_dir: vals[7].clone(),
        area: vals[8].clone(),
        fly: vals[9] == "1",
        no_hud: vals[10] == "1",
        features,
    };
    config.validate_features()?;
    Ok(config)
}
fn write_config(c: &LauncherConfig) -> Result<(), String> {
    let fields: [&str; 11] = [
        &c.game_dir,
        &c.engine_path,
        &c.campaign,
        &c.load,
        if c.skip_videos { "1" } else { "0" },
        &c.extra_args,
        &c.config_file,
        &c.saves_dir,
        &c.area,
        if c.fly { "1" } else { "0" },
        if c.no_hud { "1" } else { "0" },
    ];
    for s in fields {
        println!(
            "{}",
            s.as_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
    }
    for feature in features::FEATURES {
        let value = c
            .features
            .get(feature.name)
            .map(String::as_str)
            .unwrap_or("");
        println!(
            "{}",
            value
                .as_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
    }
    Ok(())
}
fn json_string(s: &str) -> String {
    let mut result = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            c if c <= '\u{1f}' => result.push_str(&format!("\\u{:04x}", c as u32)),
            c => result.push(c),
        }
    }
    result.push('"');
    result
}
fn write_features() -> Result<(), String> {
    use features::Kind;
    let mut rows = Vec::new();
    for f in features::FEATURES {
        let (kind, choices): (&str, Vec<(&str, &str)>) = match f.kind {
            Kind::ExactOne | Kind::DefaultOn | Kind::Presence => {
                ("boolean", vec![("", "Default"), ("1", "On"), ("0", "Off")])
            }
            Kind::Choices(options) => (
                "choices",
                std::iter::once(("", "Default"))
                    .chain(options.iter().copied())
                    .collect(),
            ),
            Kind::Text => ("text", vec![]),
            Kind::Number => ("number", vec![]),
            Kind::Path => ("path", vec![]),
        };
        let choices = choices
            .iter()
            .map(|(v, l)| {
                format!(
                    "{{\"value\":{},\"label\":{}}}",
                    json_string(v),
                    json_string(l)
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        rows.push(format!("{{\"name\":{},\"section\":{},\"label\":{},\"description\":{},\"kind\":{},\"choices\":[{}]}}", json_string(f.name), json_string(f.section), json_string(f.label), json_string(f.description), json_string(kind), choices));
    }
    println!("[{}]", rows.join(","));
    Ok(())
}
fn decode(s: &str) -> Result<String, String> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return Err("Invalid launcher settings".into());
    }
    let bytes = s
        .as_bytes()
        .chunks_exact(2)
        .map(|p| {
            u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16)
                .map_err(|_| "Invalid launcher settings".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    String::from_utf8(bytes).map_err(|_| "Invalid launcher settings".into())
}
