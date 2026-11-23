//! `tools gui-messages [--md] [--scripts <dir>] [dir]`: every message a base-game GUI movie can
//! send to the engine, checked against the port's handlers.
//!
//! The sends are read out of each movie's disassembly (see `gfx_as`). The shared library every
//! movie carries wraps the engine in `ExternalCommands`, whose methods are `FSCommand:<name>`
//! calls; a movie sends a message with `ExternalCommands.SendMessage(name, args...)` or
//! `SendMessageArgs`, asks for a value with `ExternalCommands.<Method>` or
//! `ExternalInterface.call(name, ...)`, or calls `fscommand(name, arg)` itself. In the bytecode
//! the arguments are pushed last first, so the name is the string just before the argument count
//! of the Push that precedes the object (`Push "GUI.HideFullScreenGUI", int 1, "ExternalCommands"`).
//! A name built at run time (`"ToggleFullScreenGUIMessage " + screen`) is listed as dynamic with
//! the strings next to it.
//!
//! "Handled" is a string literal of that name in the port's engine code (`dragonage/src`,
//! `origins_engine/src`): the handlers match on the name, so a literal is where it is dispatched. A name
//! the table below lists is handled as a no-op on purpose; any other is unhandled. This is a
//! static check: it does not show that the handler works (the headless sweep does, see
//! `--scripts`), only that the name is not forgotten.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// How a movie asks the engine for something.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// `ExternalCommands.SendMessage` / `SendMessageArgs`: a message the engine dispatches.
    Message,
    /// `ExternalInterface.call(name, ...)`.
    Call,
    /// `ExternalCommands.<Method>` (an `FSCommand:<Method>`) or a direct `fscommand`.
    Command,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Message => "msg",
            Kind::Call => "call",
            Kind::Command => "cmd",
        }
    }
}

/// A send found in a movie: its kind, its name (`<dynamic>` when it is built at run time), and
/// for a dynamic one the string literals pushed in the lines before it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Send {
    pub kind: Kind,
    pub name: String,
    pub hint: String,
}

/// The wrappers `ExternalCommands` defines in the shared library: they are the fscommands, not
/// sends of a movie, so a method listed here is a command, not a message.
const SEND_METHODS: [&str; 2] = ["SendMessage", "SendMessageArgs"];

/// The strings of a Push line (`Push  "a", int 1, r2, double 0`) as items, quotes kept on strings.
fn push_items(line: &str) -> Vec<String> {
    let Some(rest) = line.split_once("Push").map(|(_, r)| r.trim()) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut in_string = false;
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if in_string => {
                cur.push(c);
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            '"' => {
                in_string = !in_string;
                cur.push(c);
            }
            ',' if !in_string => {
                items.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        items.push(cur.trim().to_string());
    }
    items
}

fn unquote(item: &str) -> Option<&str> {
    item.strip_prefix('"')?.strip_suffix('"')
}

/// The text of an instruction line without its offset (`000a33  SetMember` -> `SetMember`).
fn op(line: &str) -> &str {
    let t = line.trim_start();
    t.split_once(char::is_whitespace)
        .map(|(_, r)| r.trim())
        .unwrap_or("")
}

/// Whether the call whose argument Push is `lines[push]` is a library wrapper's body, not a call a movie makes: the shared
/// library defines `DAExternalCommands.GetGender = function(a) { ExternalInterface.call("GetGender", a) }`, so the
/// call's name is the one `Push r1, "<name>"` gave the function a few lines up (a handler such as `OnButtonAction`
/// that sends a message does not carry the message's name). A movie that calls the wrapper is found at its own call site.
fn is_wrapper_definition(lines: &[&str], push: usize, name: &str) -> bool {
    let quoted = format!("\"{name}\"");
    (push.saturating_sub(6)..push).any(|j| {
        let items = push_items(lines[j]);
        items.len() == 2 && items[0] == "r1" && items[1] == quoted && !lines[j].contains("int ")
    })
}

/// The sends of one movie's disassembly.
pub fn sends_in(text: &str) -> BTreeSet<Send> {
    let lines: Vec<&str> = text.lines().collect();
    let mut found = BTreeSet::new();
    for (i, line) in lines.iter().enumerate() {
        let o = op(line);
        if o != "CallMethod" && o != "CallFunction" {
            continue;
        }
        let prev = |n: usize| i.checked_sub(n).map(|j| op(lines[j])).unwrap_or("");
        // The literals pushed in the 14 lines before, for a name built at run time
        let hint = || {
            let mut words: Vec<String> = Vec::new();
            for line in &lines[i.saturating_sub(14)..i] {
                for item in push_items(line) {
                    if let Some(s) = unquote(&item) {
                        if !s.is_empty() && !words.contains(&s.to_string()) {
                            words.push(s.to_string());
                        }
                    }
                }
            }
            words.join(" | ")
        };
        // `"Conversation.SelectResponse " + index` leaves a name with a trailing space: the engine splits
        // the text at spaces, so the name is the trimmed literal
        let name_before_count = |push_line: &str| -> Option<String> {
            let items = push_items(push_line);
            let count = items.iter().rposition(|it| it.starts_with("int "))?;
            let name = items.get(count.checked_sub(1)?)?;
            unquote(name).map(|n| n.trim().to_string())
        };
        if o == "CallFunction" {
            // fscommand("name", arg): Push arg, "name", int 2, "fscommand"
            if i >= 2
                && prev(1) == "GetVariable"
                && lines[i - 2].contains("\"fscommand\"")
                && lines[i - 2].contains("int ")
            {
                let name = name_before_count(lines[i - 2]).unwrap_or_else(|| "<dynamic>".into());
                found.insert(Send {
                    kind: Kind::Command,
                    hint: if name == "<dynamic>" {
                        hint()
                    } else {
                        String::new()
                    },
                    name,
                });
            }
            continue;
        }
        // ExternalCommands.<Method>(args): Push ..., int N, "ExternalCommands" / GetVariable / Push "<Method>" / CallMethod
        if i >= 3
            && op(lines[i - 2]) == "GetVariable"
            && (lines[i - 3].contains("\"ExternalCommands\"")
                || lines[i - 3].contains("\"DAExternalCommands\""))
        {
            let Some(method) = push_items(lines[i - 1])
                .first()
                .and_then(|m| unquote(m).map(str::to_string))
            else {
                continue;
            };
            if SEND_METHODS.contains(&method.as_str()) {
                let name = name_before_count(lines[i - 3]).unwrap_or_else(|| "<dynamic>".into());
                found.insert(Send {
                    kind: Kind::Message,
                    hint: if name == "<dynamic>" {
                        hint()
                    } else {
                        String::new()
                    },
                    name,
                });
            } else {
                found.insert(Send {
                    kind: Kind::Command,
                    name: method,
                    hint: String::new(),
                });
            }
            continue;
        }
        // ExternalInterface.call(name, ...): Push ..., int N, "flash" / GetVariable / Push "external" / GetMember
        // / Push "ExternalInterface" / GetMember / Push "call" / CallMethod
        if i >= 7
            && prev(1).contains("\"call\"")
            && prev(3).contains("\"ExternalInterface\"")
            && lines[i - 7].contains("\"flash\"")
        {
            let name = name_before_count(lines[i - 7]).unwrap_or_else(|| "<dynamic>".into());
            if is_wrapper_definition(&lines, i - 7, &name) {
                continue;
            }
            found.insert(Send {
                kind: Kind::Call,
                hint: if name == "<dynamic>" {
                    hint()
                } else {
                    String::new()
                },
                name,
            });
        }
    }
    found
}

/// Messages and commands the port takes and does nothing with, on purpose, with the reason. A
/// name here is "handled as a no-op" in the table; keep a reason that names the exe or the
/// scope decision (online, sound, tooling).
const NOOPS: &[(&str, &str)] = &[
    (
        "SendTelemetryInfo",
        "telemetry: nothing to send (guibackend answers undefined)",
    ),
    (
        "FilterKeyboardInput",
        "text-field key filter: the port edits text itself",
    ),
    // Online features are out of scope (accounts, profile, content store)
    ("OnlineFeatures.ReConnect", "online: out of scope"),
    ("GUILogin.SetForwardingId", "online: out of scope"),
    (
        "PRCGUIShared.BuyDownload",
        "online content store: out of scope",
    ),
    (
        "PRCGUIShared.RefreshBalanceAndEntitlements",
        "online content store: out of scope",
    ),
    (
        "PRCGUIShared.RetryDownloadOrInstall",
        "online content store: out of scope",
    ),
    ("GUI.GoToOnlineProfile", "online: out of scope"),
    ("GUI.GoToStore", "online content store: out of scope"),
    (
        "GUI.GoToJournalPRCTab",
        "online content store: out of scope",
    ),
    ("GUI.RunConsoleCommand", "developer console box"),
    // Pass 681: movie housekeeping the port has no counterpart of (each read in the movie that sends it)
    (
        "AdvanceFrame",
        "the movie asks the host for one frame before a long call; the port's loop never blocks the draw",
    ),
    (
        "HideGuiScene",
        "hides the 3D scene behind the conversation, loading and save screens; the port draws none behind them",
    ),
    (
        "StopMovie",
        "load_town's FinishIntro stops the loading video; the port plays none (videos are skipped)",
    ),
    (
        "GetGender",
        "a wrapper of the shared library (DAExternalCommands.GetGender); no movie calls it",
    ),
    (
        "Container.InventoryClosedMessage",
        "the container view is forgotten when the screen closes (Inventory::feed); the exe's handler is not traced",
    ),
    (
        "WorldMap.WorldMapPreTransition",
        "sent as the trip's animation starts; the port starts the trip at AreaTransition; the exe's handler is not traced",
    ),
    (
        "GUIBookback.ShowBookFrontMessage",
        "the book front is the 3D book behind the pages; the port draws none",
    ),
    (
        "GUIBookback.HideBookFrontMessage",
        "the book front is the 3D book behind the pages; the port draws none",
    ),
    (
        "GUIFadeToBlackLoading.FadeComplete",
        "the port opens load_town for every transition, never the fade-to-black variant (the exe's choice of the two is not traced)",
    ),
    (
        "GUICharGen.CharGenStart",
        "the creator makes its hero at the race selection; the create-mode start event first leaves the same hero (test the_create_mode_start_event_before_the_selections_changes_nothing), after the selections it would undo the race bonuses",
    ),
    (
        "GUICharGen.CharGenResetCreature",
        "every creation starts from a new world and hero (NewGame::new)",
    ),
    (
        "GUICharGen.CharGenStartAppearanceScene",
        "the port shows its own paperdoll from the choices (newgame show_paperdoll)",
    ),
    (
        "Paperdoll.UpdatePortrait",
        "the portrait is rendered by the port's portrait module",
    ),
    (
        "Paperdoll.CharGenAssignAbility",
        "the port's creator applies the ability itself (GUICharGen.CharGenAssignAbility); this copy only moves the paperdoll creature",
    ),
    (
        "Paperdoll.CharGenAssignAttribute",
        "the port's creator applies the attribute itself (GUICharGen.CharGenAssignAttribute); this copy only moves the paperdoll creature",
    ),
    (
        "GUICharGen.Reset",
        "sent when the first page is left for the import scene; the port's creation starts from the choices it already has",
    ),
    (
        "GUICharGen.UpdateHeroAppearance",
        "hero import is off: sent by the import scene when a hero is picked",
    ),
    (
        "Paperdoll.LoadSeededCharacters",
        "hero import is off: the import scene's preview list",
    ),
    (
        "Paperdoll.UpdatePaperDollFromSeededCharacter",
        "hero import is off: the import scene's preview",
    ),
    (
        "SaveLoad.RefreshHeroes",
        "hero import is off: the saved-hero list is not read",
    ),
    (
        "SaveLoad.SelectHero",
        "hero import is off: the saved-hero list is not read",
    ),
    (
        "SaveLoad.DeleteHero",
        "hero import is off: the saved-hero list is not read",
    ),
    (
        "GUICharGen.CharGenUploadInfo",
        "online (uploads the character to the player profile): out of scope",
    ),
    (
        "GUICharGen.CharGenSaveInfo",
        "the review page's Save button writes the character as an importable hero; with import off nothing reads it",
    ),
    (
        "Tutorials.ConsumeTutorial",
        "the movie's tutorial list is fed by nothing (Tutorials.Enabled is 0, gui_manager; ShowTutorial has no caller in the install), so no page is up to dismiss; the Ostagar tutorials are BeginTrainingStep boxes (pass 731)",
    ),
    (
        "GameModePregame.RefreshCreditEntries",
        "the credits list is read once, as the movie starts (set_credits)",
    ),
    // The port does the work another way
    (
        "GUI.StopDragging",
        "the release ends the drag (GuiManager::stop_drag); the Escape abort is not checked",
    ),
    (
        "GameModeController.FindAbilityChains",
        "the chains are fed when the screen opens (screens::chains)",
    ),
    (
        "GUI.SelectedChar.Tactics.RefreshTacticsData",
        "the screen's list is fed every frame (screens::tactics::feed)",
    ),
];

fn is_noop(name: &str) -> Option<&'static str> {
    NOOPS.iter().find(|(n, _)| *n == name).map(|(_, why)| *why)
}

/// Every string literal in the engine's Rust sources, with the files (relative to `root`) that hold it.
fn literals(root: &Path) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut stack = vec![
        root.join("crates/dragonage/src"),
        root.join("crates/origins-engine/src"),
    ];
    while let Some(dir) = stack.pop() {
        for entry in
            std::fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))?
        {
            let path = entry?.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path)?;
                let rel = path
                    .strip_prefix(root.join("crates"))
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                for lit in string_literals(&text) {
                    map.entry(lit).or_default().insert(rel.clone());
                }
            }
        }
    }
    Ok(map)
}

/// The contents of the plain string literals in Rust source (escapes left as written; raw
/// strings and char literals are not needed for message names).
fn string_literals(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let b = src.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'\'' => {
                // a char literal ('"' must not open a string) or a lifetime
                if b.get(i + 2) == Some(&b'\'') {
                    i += 3;
                } else if b.get(i + 1) == Some(&b'\\') && b.get(i + 3) == Some(&b'\'') {
                    i += 4;
                } else {
                    i += 1;
                }
            }
            b'"' => {
                let start = i + 1;
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                out.push(src[start..i.min(b.len())].to_string());
                i += 1;
            }
            _ => i += 1,
        }
    }
    out
}

/// The status of a send in the port.
#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    Handled(Vec<String>),
    NoOp(&'static str),
    Unhandled,
    /// A name built at run time: the dotted literals next to it that no handler knows (empty: all known, or none dotted).
    Dynamic(Vec<String>),
}

/// A dotted literal that reads as a message name (`Store.BuyItem`, not `GUI.DragData` alone is not told apart: the
/// check is only that a handler knows it).
fn looks_like_message(lit: &str) -> bool {
    let lit = lit.trim();
    lit.contains('.')
        && lit.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && lit
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
}

/// Library methods that are another command or call under a new name (read from the wrappers in the shared library:
/// `ExternalCommands.GetBool = function(a) { return ExternalInterface.call("GetNumber", a) }`).
const ALIASES: &[(&str, &str)] = &[("GetBool", "GetNumber")];

pub fn status(send: &Send, lits: &BTreeMap<String, BTreeSet<String>>) -> Status {
    let aliased = ALIASES
        .iter()
        .find(|(from, _)| *from == send.name)
        .map(|(_, to)| *to);
    if let Some(to) = aliased {
        return match lits.get(to) {
            Some(files) => Status::Handled(files.iter().cloned().collect()),
            None => Status::Unhandled,
        };
    }
    if send.name == "<dynamic>" {
        let unknown = send
            .hint
            .split(" | ")
            .map(str::trim)
            .filter(|h| looks_like_message(h) && !lits.contains_key(*h))
            .map(str::to_string)
            .collect();
        return Status::Dynamic(unknown);
    }
    if let Some(why) = is_noop(&send.name) {
        return Status::NoOp(why);
    }
    // A send whose text carries its argument (`"Conversation.SelectResponse 0"`) is the name before the space
    let name = lits
        .get(&send.name)
        .map_or_else(|| send.name.split(' ').next().unwrap_or(""), |_| &send.name);
    match lits.get(name) {
        Some(files) => Status::Handled(files.iter().cloned().collect()),
        None => Status::Unhandled,
    }
}

/// The movies of the base game's GUI, with the ones that are not (fonts, online, DLC, promo,
/// developer tools) left out.
pub fn is_screen(gfx: &str) -> bool {
    let n = gfx.trim_end_matches(".gfx");
    !(n.starts_with("fonts_")
        || matches!(
            n,
            "fonttest"
                | "gfxfontlib"
                | "debug"
                | "debugoptions"
                | "login"
                | "loginconnected"
                | "loginconnecting"
                | "loginnewaccount"
                | "loginviewtos"
                | "prccontentmanager"
                | "purchaseconfirm"
                | "purchasingcontent"
                | "contentinstalling"
                | "guicommunityfeatures"
                | "guiachievementunlocked"
        ))
}

pub fn cli(args: &[String]) -> Result<()> {
    let mut md = false;
    let mut root: Option<PathBuf> = None;
    let mut game: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--md" => md = true,
            "--src" => root = it.next().map(PathBuf::from),
            other => game = Some(other.to_string()),
        }
    }
    let root = root.unwrap_or_else(|| PathBuf::from("."));
    let game_dir = crate::game_dir(game.as_ref())?;
    let table = table(&game_dir, &root)?;
    print!("{}", if md { table.markdown() } else { table.plain() });
    Ok(())
}

/// One movie's row.
pub struct Row {
    pub movie: String,
    pub sends: Vec<(Send, Status)>,
}

pub struct Table {
    pub rows: Vec<Row>,
}

pub fn table(game_dir: &Path, root: &Path) -> Result<Table> {
    let lits = literals(root)?;
    let (_rm, resources) = crate::index_dao_with_names(game_dir)?;
    let gfx = aurora::filetype::from_extension("gfx");
    let mut names: Vec<String> = resources
        .iter()
        .filter(|(n, t)| Some(*t) == gfx && is_screen(&format!("{n}.gfx")))
        .map(|(n, _)| n.clone())
        .collect();
    names.sort();
    names.dedup();
    let mut rows = Vec::new();
    for name in names {
        let text = crate::gfx_as::gfx_as_text(&name, game_dir)?;
        let sends = sends_in(&text)
            .into_iter()
            .map(|s| {
                let st = status(&s, &lits);
                (s, st)
            })
            .collect();
        rows.push(Row { movie: name, sends });
    }
    Ok(Table { rows })
}

impl Row {
    /// (handled, no-op, dynamic, unhandled).
    fn counts(&self) -> (usize, usize, usize, usize) {
        let mut c = (0, 0, 0, 0);
        for (_, st) in &self.sends {
            match st {
                Status::Handled(_) => c.0 += 1,
                Status::NoOp(_) => c.1 += 1,
                Status::Dynamic(_) => c.2 += 1,
                Status::Unhandled => c.3 += 1,
            }
        }
        c
    }

    /// The unhandled names: the sends no handler knows and the dotted candidates of dynamic ones no handler knows.
    fn unhandled_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for (s, st) in &self.sends {
            match st {
                Status::Unhandled => names.push(s.name.clone()),
                Status::Dynamic(u) => names.extend(u.iter().map(|n| format!("{n} (dynamic)"))),
                _ => {}
            }
        }
        names.sort();
        names.dedup();
        names
    }
}

impl Table {
    /// Per movie: messages, handled, unhandled by name.
    pub fn plain(&self) -> String {
        let mut out = String::new();
        for row in &self.rows {
            let (h, n, d, u) = row.counts();
            let _ = writeln!(
                out,
                "{}: {} sends, {h} handled, {n} no-op, {d} dynamic, {u} unhandled",
                row.movie,
                row.sends.len(),
            );
            for (s, st) in &row.sends {
                let tag = match st {
                    Status::Handled(files) => format!("handled ({})", files.join(", ")),
                    Status::NoOp(why) => format!("no-op ({why})"),
                    Status::Unhandled => "UNHANDLED".to_string(),
                    Status::Dynamic(u) if u.is_empty() => "dynamic (candidates known)".to_string(),
                    Status::Dynamic(u) => format!("dynamic, UNKNOWN candidates {}", u.join(", ")),
                };
                let hint = if s.hint.is_empty() {
                    String::new()
                } else {
                    format!("  [near: {}]", s.hint)
                };
                let _ = writeln!(out, "  {:4} {}  -> {tag}{hint}", s.kind.label(), s.name);
            }
        }
        out
    }

    /// The table for the pass section: movie, sends, handled, no-op, dynamic, unhandled (by name).
    pub fn markdown(&self) -> String {
        let mut out = String::from(
            "| movie | sends | handled | no-op | dynamic | unhandled (by name) |\n|---|---|---|---|---|---|\n",
        );
        for row in &self.rows {
            let (h, n, d, _) = row.counts();
            let un: Vec<String> = row
                .unhandled_names()
                .iter()
                .map(|n| format!("`{n}`"))
                .collect();
            let _ = writeln!(
                out,
                "| {} | {} | {h} | {n} | {d} | {} |",
                row.movie,
                row.sends.len(),
                un.join(", ")
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
        000000  Push  "GUI.HideFullScreenGUI", int 1, "ExternalCommands"
        00000c  GetVariable
        00000d  Push  "SendMessage"
        000012  CallMethod
        000020  Push  r3, "Store.BuyItem", int 2, "ExternalCommands"
        00002c  GetVariable
        00002d  Push  "SendMessageArgs"
        000032  CallMethod
        000040  Push  "GUI.Dyn", "ToggleFullScreenGUIMessage ", r2, int 1, "ExternalCommands"
        000040  GetVariable
        000041  Push  "SendMessage"
        000042  CallMethod
        000050  Push  int 1, "ExternalCommands"
        000051  GetVariable
        000052  Push  "GetNumMembers"
        000053  CallMethod
        000060  Push  int 0, "GetValue", int 2, "flash"
        000061  GetVariable
        000062  Push  "external"
        000063  GetMember
        000064  Push  "ExternalInterface"
        000065  GetMember
        000066  Push  "call"
        000067  CallMethod
    "#;

    #[test]
    fn sends_are_read_from_the_calls_argument_pushes() {
        let sends = sends_in(SAMPLE);
        let has = |k: Kind, n: &str| sends.iter().any(|s| s.kind == k && s.name == n);
        assert!(has(Kind::Message, "GUI.HideFullScreenGUI"));
        assert!(has(Kind::Message, "Store.BuyItem"));
        assert!(has(Kind::Command, "GetNumMembers"));
        assert!(has(Kind::Call, "GetValue"));
    }

    #[test]
    fn a_name_built_at_run_time_is_dynamic_with_nearby_strings() {
        // `Push "GUI.Dyn", "ToggleFullScreenGUIMessage ", r2, int 1`: the item before the count is a register
        let sends = sends_in(SAMPLE);
        let dynamic = sends
            .iter()
            .find(|s| s.kind == Kind::Message && s.name == "<dynamic>")
            .expect("a dynamic message");
        assert!(dynamic.hint.contains("GUI.Dyn"));
        // a dotted literal no handler knows is listed, a known one is not
        let known: BTreeMap<String, BTreeSet<String>> =
            ["GUI.Dyn", "GUI.HideFullScreenGUI", "Store.BuyItem"]
                .map(|n| (n.to_string(), BTreeSet::new()))
                .into();
        assert_eq!(status(dynamic, &known), Status::Dynamic(vec![]));
        let mut fewer = known.clone();
        fewer.remove("GUI.Dyn");
        assert_eq!(
            status(dynamic, &fewer),
            Status::Dynamic(vec!["GUI.Dyn".to_string()])
        );
    }

    #[test]
    fn string_literals_skip_comments_and_char_quotes() {
        let lits = string_literals("let a = \"x.y\"; // \"no\"\nlet c = '\"'; let b = \"z\\\"q\";");
        assert_eq!(lits, vec!["x.y".to_string(), "z\\\"q".to_string()]);
    }

    #[test]
    fn a_literal_in_the_port_is_handled_a_missing_one_is_not() {
        let mut lits = BTreeMap::new();
        lits.insert(
            "Store.BuyItem".to_string(),
            BTreeSet::from(["a.rs".to_string()]),
        );
        let s = |n: &str| Send {
            kind: Kind::Message,
            name: n.into(),
            hint: String::new(),
        };
        assert!(matches!(
            status(&s("Store.BuyItem"), &lits),
            Status::Handled(_)
        ));
        assert_eq!(status(&s("Nope"), &lits), Status::Unhandled);
        // a name that carries its argument is looked up by the name before the space (pass 681)
        assert!(matches!(
            status(&s("Store.BuyItem 3"), &lits),
            Status::Handled(_)
        ));
        assert_eq!(status(&s("Nope 3"), &lits), Status::Unhandled);
        assert!(matches!(
            status(&s("SendTelemetryInfo"), &lits),
            Status::NoOp(_)
        ));
    }

    /// The install's whole GUI against the port's handlers (ignored: needs `DAO_PATH`).
    #[test]
    #[ignore]
    fn every_base_game_gui_send_has_a_known_status_real() {
        let game = std::env::var("DAO_PATH").expect("DAO_PATH");
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let table = table(Path::new(&game), &root).unwrap();
        assert!(table.rows.len() > 30, "{} movies", table.rows.len());
        let total: usize = table.rows.iter().map(|r| r.sends.len()).sum();
        assert!(total > 100, "{total} sends");
        eprintln!("{}", table.plain());
    }
}
