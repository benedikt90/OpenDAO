//! The codex's data (the codex scene of `journal.gfx`, the same movie as the journal). The movie builds its codex
//! groups from `Journal.CodexGroups` (`ListAttributeName` of `ScrollingCodexList_mc`), and each group lists its
//! entries under `<group>.CodexList` (the group's `Entry_init` reads `m_sEntryData + ".CodexList"`). A codex entry
//! reads `.ResRef`, `.Locked`, `.Updated`, `.Name` and `.Index` (`CodexEntry.FinalizeInstance`, verified in the
//! movie's bytecode). The description is `.Descriptions.<i>` (`CodexEntry.UpdateDescription` counts them with
//! GetNumMembers, trims each, and joins the non-empty ones with a blank line; `<summary>` markup is cut to its text).
//!
//! The codex entries are the plot entries named `cod_*` (see [`crate::plot::is_codex`]); they are unlocked by the
//! plot flags, and a locked entry has no text. The group is the entry's parent plot.

use std::collections::BTreeMap;

use flash::avm::HostValue;

use crate::plot::CodexEntry;
use crate::world::World;

/// The list attribute of the codex groups.
pub const GROUPS: &str = "Journal.CodexGroups";
/// The message of a click on an unread codex entry (`CodexEntry`'s select handler, argument `m_sResRef`).
pub const MARK_READ: &str = "Journal.MarkCodexAsRead";
/// The message of the codex tab's "Mark All as Read" button (`MarkAll_mc`'s `OnButtonAction`).
pub const MARK_ALL_READ: &str = "Journal.MarkAllCodexAsRead";

/// Carry out a read message of the codex (see [`MARK_READ`], [`MARK_ALL_READ`]). Returns a line for the log; None for
/// any other message.
pub fn apply_read_message(world: &mut World, name: &str, args: &[String]) -> Option<String> {
    match name {
        MARK_READ => {
            let resref = args.first()?;
            Some(if world.mark_codex_read(resref) {
                format!("{resref} marked as read")
            } else {
                format!("{resref} was not unread")
            })
        }
        MARK_ALL_READ => Some(format!(
            "{} codex entries marked as read",
            world.mark_all_codex_read()
        )),
        _ => None,
    }
}

/// The most groups and entries a list is given. The members past the count are removed, as the journal's are.
const MAX_GROUPS: usize = 64;
pub const MAX_ENTRIES: usize = 128;

/// The attribute values of the codex for `entries`, in the order to set them. A `None` removes an attribute.
pub fn values(entries: &[CodexEntry]) -> Vec<(String, Option<HostValue>)> {
    // The groups are the plot types, in the order their first entry has; each is titled by its `plottypes` label.
    let mut groups: Vec<i64> = Vec::new();
    let mut members: BTreeMap<i64, Vec<&CodexEntry>> = BTreeMap::new();
    for entry in entries {
        if !groups.contains(&entry.group) {
            groups.push(entry.group);
        }
        members.entry(entry.group).or_default().push(entry);
    }
    let text = |s: &str| Some(HostValue::String(s.into()));
    let mut values = Vec::new();
    for (i, group) in groups.iter().take(MAX_GROUPS).enumerate() {
        let title = members[group][0].group_name.as_str();
        values.push((format!("{GROUPS}.{i}"), text(title)));
        values.push((format!("{GROUPS}.{i}.ResRef"), text(title)));
        values.push((format!("{GROUPS}.{i}.Name"), text(title)));
        values.push((
            format!("{GROUPS}.{i}.CodexGroup"),
            Some(HostValue::Number(i as f64)),
        ));
        let listed = members.get(group).map(Vec::as_slice).unwrap_or_default();
        values.extend(list(&format!("{GROUPS}.{i}.CodexList"), listed));
    }
    for i in groups.len().min(MAX_GROUPS)..MAX_GROUPS {
        for field in ["", ".ResRef", ".Name", ".CodexGroup"] {
            values.push((format!("{GROUPS}.{i}{field}"), None));
        }
        values.extend(list(&format!("{GROUPS}.{i}.CodexList"), &[]));
    }
    // The movie shows its "Mark All as Read" button when this is not 0 (the codex tab's `MarkAll_mc_init` compares
    // `GetValue("Journal.CodexUpdated")` with 0)
    let updated = entries.iter().filter(|entry| entry.updated).count();
    values.push((
        "Journal.CodexUpdated".to_string(),
        Some(HostValue::Number(updated as f64)),
    ));
    // The entry the tab opens on: the movie's group init selects the entry whose resref is `GUIJournal.LastSelectedCodex`
    // (and the group whose index is `LastSelectedCodexGroup`). Unset, nothing is selected, the description stays empty,
    // and its scrollbar binding goes round between the slider and the scrollbar until the frame's budget runs out (pass 579).
    let (resref, group) = match entries.iter().find(|entry| !entry.locked) {
        Some(entry) => (
            entry.resref.as_str(),
            groups.iter().position(|g| *g == entry.group).unwrap_or(0),
        ),
        None => ("", 0),
    };
    values.push(("GUIJournal.LastSelectedCodex".to_string(), text(resref)));
    values.push((
        "GUIJournal.LastSelectedCodexGroup".to_string(),
        Some(HostValue::Number(group as f64)),
    ));
    values
}

/// The codex opened from the "Codex updated" alert (`GUI.GoToCodex <resref>`, sent by a click on the alert in
/// `notifications.gfx`: it passes `Party.Alerts.<n>.QuestResRef`): [`values`] with the notification values the journal
/// movie's first scene is chosen from set to the entry (verified in `journal.gfx`: `Journal.AlertSelectCodex` is
/// `GUIJournal.NotificationCodex`, and `initialScene` takes `SCENE_CODEX` when it is non-empty; the group init selects the
/// group whose `m_nCodexGroup` is `GUIJournal.NotificationCodexGroup`, the entry whose `m_sResRef` is `AlertSelectCodex`,
/// and clears `GUIJournal.NotificationSelectedCodex`). A resref no entry has opens as [`values`] does.
pub fn values_at_entry(entries: &[CodexEntry], resref: &str) -> Vec<(String, Option<HostValue>)> {
    let mut values = values(entries);
    let Some(entry) = entries.iter().find(|entry| entry.resref == resref) else {
        return values;
    };
    let mut groups: Vec<i64> = Vec::new();
    for entry in entries {
        if !groups.contains(&entry.group) {
            groups.push(entry.group);
        }
    }
    let group = groups.iter().position(|g| *g == entry.group).unwrap_or(0);
    let text = |s: &str| Some(HostValue::String(s.into()));
    values.push(("GUIJournal.NotificationCodex".to_string(), text(resref)));
    values.push((
        "GUIJournal.NotificationCodexGroup".to_string(),
        Some(HostValue::Number(group as f64)),
    ));
    values.push(("GUIJournal.NotificationSelectedCodex".to_string(), text("")));
    values.push(("GUIJournal.LastSelectedCodex".to_string(), text(resref)));
    values.push((
        "GUIJournal.LastSelectedCodexGroup".to_string(),
        Some(HostValue::Number(group as f64)),
    ));
    values
}

/// The entries of one group's list: one member per entry, then removals up to [`MAX_ENTRIES`].
fn list(name: &str, entries: &[&CodexEntry]) -> Vec<(String, Option<HostValue>)> {
    let text = |s: &str| Some(HostValue::String(s.into()));
    let mut values = Vec::new();
    for (i, entry) in entries.iter().take(MAX_ENTRIES).enumerate() {
        values.push((format!("{name}.{i}"), text(&entry.resref)));
        values.push((format!("{name}.{i}.ResRef"), text(&entry.resref)));
        values.push((format!("{name}.{i}.Name"), text(&entry.name)));
        values.push((format!("{name}.{i}.Descriptions.0"), text(&entry.text)));
        values.push((format!("{name}.{i}.Descriptions.1"), None));
        values.push((
            format!("{name}.{i}.Locked"),
            Some(HostValue::Boolean(entry.locked)),
        ));
        values.push((
            format!("{name}.{i}.Updated"),
            Some(HostValue::Boolean(entry.updated)),
        ));
        values.push((
            format!("{name}.{i}.Index"),
            Some(HostValue::Number(i as f64)),
        ));
    }
    for i in entries.len().min(MAX_ENTRIES)..MAX_ENTRIES {
        for field in [
            "",
            ".ResRef",
            ".Name",
            ".Descriptions.0",
            ".Descriptions.1",
            ".Locked",
            ".Updated",
            ".Index",
        ] {
            values.push((format!("{name}.{i}{field}"), None));
        }
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An entry of plot type `group`, titled "Codex - Group <group>" (a stand-in for the `plottypes` label).
    fn entry(resref: &str, group: i64, locked: bool, text: &str) -> CodexEntry {
        CodexEntry {
            resref: resref.into(),
            name: format!("{resref} title"),
            text: text.into(),
            group,
            group_name: format!("Codex - Group {group}"),
            locked,
            ..Default::default()
        }
    }

    fn get(values: &[(String, Option<HostValue>)], key: &str) -> Option<HostValue> {
        values
            .iter()
            .find(|(name, _)| name == key)
            .and_then(|(_, value)| value.clone())
    }

    /// The "Codex updated" alert's click opens the journal on the new entry: the notification values name it and its
    /// group's index (the later value of a name wins, as `open_with` sets them in order).
    #[test]
    fn an_alert_opens_the_codex_on_its_entry() {
        let entries = [
            entry("cod_a", 7, false, "lore a"),
            entry("cod_c", 4, false, "lore c"),
        ];
        let last = |values: &[(String, Option<HostValue>)], key: &str| {
            values
                .iter()
                .rev()
                .find(|(name, _)| name == key)
                .and_then(|(_, value)| value.clone())
        };
        let at = values_at_entry(&entries, "cod_c");
        assert_eq!(
            last(&at, "GUIJournal.NotificationCodex"),
            Some(HostValue::String("cod_c".into()))
        );
        assert_eq!(
            last(&at, "GUIJournal.NotificationCodexGroup"),
            Some(HostValue::Number(1.0))
        );
        assert_eq!(
            last(&at, "GUIJournal.LastSelectedCodex"),
            Some(HostValue::String("cod_c".into()))
        );
        let none = values_at_entry(&entries, "cod_missing");
        assert!(last(&none, "GUIJournal.NotificationCodex").is_none());
    }

    #[test]
    fn entries_are_listed_under_their_group_and_locks_are_flags() {
        let entries = [
            entry("cod_a", 7, false, "lore a"),
            entry("cod_b", 7, true, ""),
            entry("cod_c", 4, false, "lore c"),
        ];
        let values = values(&entries);
        assert_eq!(
            get(&values, "Journal.CodexGroups.0.Name"),
            Some(HostValue::String("Codex - Group 7".into()))
        );
        assert_eq!(
            get(&values, "Journal.CodexGroups.0.CodexList.1.ResRef"),
            Some(HostValue::String("cod_b".into()))
        );
        assert_eq!(
            get(&values, "Journal.CodexGroups.0.CodexList.1.Locked"),
            Some(HostValue::Boolean(true))
        );
        assert_eq!(
            get(&values, "Journal.CodexGroups.1.CodexList.0.Descriptions.0"),
            Some(HostValue::String("lore c".into()))
        );
        assert!(values.contains(&("Journal.CodexGroups.1.CodexList.1".to_string(), None)));
        assert!(values.contains(&("Journal.CodexGroups.2".to_string(), None)));
    }

    /// The codex opens on its first unlocked entry: the movie selects `GUIJournal.LastSelectedCodex` (by resref) in
    /// the group `LastSelectedCodexGroup` names. With no unlocked entry the resref is empty.
    #[test]
    fn the_codex_opens_on_its_first_unlocked_entry() {
        let entries = [
            entry("cod_a", 7, true, ""),
            entry("cod_b", 4, false, "lore b"),
        ];
        let opened = values(&entries);
        assert_eq!(
            get(&opened, "GUIJournal.LastSelectedCodex"),
            Some(HostValue::String("cod_b".into()))
        );
        assert_eq!(
            get(&opened, "GUIJournal.LastSelectedCodexGroup"),
            Some(HostValue::Number(1.0))
        );
        let none = values(&entries[..1]);
        assert_eq!(
            get(&none, "GUIJournal.LastSelectedCodex"),
            Some(HostValue::String("".into()))
        );
    }

    /// Pass 662: an unlocked entry with news is `.Updated`, and `Journal.CodexUpdated` counts them (the movie shows its
    /// "Mark All as Read" button when that is not 0).
    #[test]
    fn updated_entries_are_flagged_and_counted() {
        let mut news = entry("cod_news", 3, false, "fresh");
        news.updated = true;
        let old = entry("cod_old", 3, false, "read");
        let values = values(&[news, old]);
        assert_eq!(
            get(&values, "Journal.CodexUpdated"),
            Some(HostValue::Number(1.0))
        );
        assert_eq!(
            get(&values, "Journal.CodexGroups.0.CodexList.0.Updated"),
            Some(HostValue::Boolean(true))
        );
        assert_eq!(
            get(&values, "Journal.CodexGroups.0.CodexList.1.Updated"),
            Some(HostValue::Boolean(false))
        );
    }

    /// Pass 676: the opening marks the quests read but not the codex; the movie's two messages mark the codex, one entry
    /// (`Journal.MarkCodexAsRead <resref>`) or all (`Journal.MarkAllCodexAsRead`).
    #[test]
    fn the_codex_read_messages_mark_entries_read() {
        let mut world = crate::world::test_world();
        for resref in ["cod_a", "cod_b", "qst_quest"] {
            world.game.unread_plots.insert(resref.into());
        }
        world.mark_journal_read();
        assert!(!world.game.unread_plots.contains("qst_quest"));
        assert_eq!(
            world.game.unread_plots.len(),
            2,
            "the codex entries stay unread"
        );
        let line = apply_read_message(&mut world, MARK_READ, &["cod_a".into()]);
        assert_eq!(line.as_deref(), Some("cod_a marked as read"));
        assert_eq!(world.game.unread_plots.len(), 1);
        let line = apply_read_message(&mut world, MARK_READ, &["cod_a".into()]);
        assert_eq!(line.as_deref(), Some("cod_a was not unread"));
        let line = apply_read_message(&mut world, MARK_ALL_READ, &[]);
        assert_eq!(line.as_deref(), Some("1 codex entries marked as read"));
        assert!(world.game.unread_plots.is_empty());
        assert_eq!(apply_read_message(&mut world, "Journal.Other", &[]), None);
    }

    #[test]
    fn an_empty_codex_removes_its_members() {
        let values = values(&[]);
        assert!(values.contains(&("Journal.CodexGroups.0".to_string(), None)));
        assert_eq!(
            get(&values, "Journal.CodexUpdated"),
            Some(HostValue::Number(0.0))
        );
    }
}
