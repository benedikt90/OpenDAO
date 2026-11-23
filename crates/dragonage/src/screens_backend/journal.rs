//! The journal screen's data (`journal.gfx`, the J key): the quests from the plots, the current ones and
//! the completed ones. The movie builds its plot tree from these lists (`QuestList.PlotList` and
//! `QuestList.PlotMap`), and it names each list by its attribute: `Journal.PlotList` for the current
//! quests and `Journal.CompletedPlots` for the finished ones (verified in the movie's bytecode, where
//! `ListAttributeName` is set to these names). A list member `<name>.<i>` exists for each quest, and
//! `<name>.<i>.Name` and `<name>.<i>.Description` hold its title and its current step.
//!
//! The member layout (the resref and the `.GUID`) is the port's choice; the movie's own use of the
//! resref is checked in the window, not in the bytecode (see NOTES "Journal").

use flash::avm::HostValue;

use crate::plot::JournalQuest;

/// The list attribute of the current quests.
pub const CURRENT: &str = "Journal.PlotList";
/// The list attribute of the completed quests.
pub const COMPLETED: &str = "Journal.CompletedPlots";
/// The list attribute of the plot groups (`QuestGroup.FinalizeInstance` reads `<name>.<i>.ResRef`).
pub const GROUPS: &str = "Journal.PlotGroups";
/// The most members a list is given. The members past the quests' count are removed, since the movie
/// counts consecutive members.
const MAX_MEMBERS: usize = 256;

/// The list attribute of the conversation history (`ScrollingConversationList_mc`).
pub const CONVERSATIONS: &str = "Journal.Conversations";

/// The conversation history's values: `Journal.Conversations.<i>` for each conversation, newest first (GUESSED), with
/// `.ConversationLines.<j>.Speaker` and `.Line` (talk-table ids) and `.Player` (1 when the player said it, which the
/// movie shows as an update-coloured line without a speaker name). A conversation with no kept line is left out.
pub fn conversation_values(
    conversations: &[Vec<crate::script::funcs_misc::ConversationLine>],
) -> Vec<(String, Option<HostValue>)> {
    let number = |v: f64| Some(HostValue::Number(v));
    let mut out = Vec::new();
    for (i, lines) in conversations
        .iter()
        .rev()
        .filter(|lines| !lines.is_empty())
        .enumerate()
    {
        let base = format!("{CONVERSATIONS}.{i}");
        out.push((base.clone(), number(i as f64)));
        for (j, line) in lines.iter().enumerate() {
            let at = format!("{base}.ConversationLines.{j}");
            out.push((at.clone(), number(j as f64)));
            out.push((format!("{at}.Speaker"), number(f64::from(line.speaker))));
            out.push((format!("{at}.Line"), number(f64::from(line.line))));
            out.push((
                format!("{at}.Player"),
                number(f64::from(u8::from(line.player))),
            ));
        }
    }
    out
}

/// The attribute values of the journal for `quests`, in the order to set them. A `None` value removes an
/// attribute (the members that a shorter list no longer has).
///
/// The movie's constructor reads the `GUIJournal.Notification*` values through `ToNumber(GetValue(...))`
/// and picks its first scene from them (`initialScene`). An unset value reads as NaN here, which made the
/// PRC tab open (`AlertOpenPRCTab` is true for any value but 0), so they are set to 0: no alert, no PRC tab.
pub fn values(quests: &[JournalQuest]) -> Vec<(String, Option<HostValue>)> {
    let (completed, current): (Vec<&JournalQuest>, Vec<&JournalQuest>) = quests
        .iter()
        .partition(|quest| quest.archived.unwrap_or(quest.completed));
    let mut values = vec![
        (
            "GUIJournal.NotificationOpenPRCTab".to_string(),
            Some(HostValue::Number(0.0)),
        ),
        (
            "GUIJournal.NotificationQuestIsCompleted".to_string(),
            Some(HostValue::Number(0.0)),
        ),
    ];
    // The quest entries show their star when their resref is `Journal.ActivePlot.ResRef` (`QuestEntry`, with the
    // movie's PlotAssist on); "" when no quest was made active
    let active = quests
        .iter()
        .find(|quest| quest.active)
        .map_or("", |quest| quest.resref.as_str());
    values.push((
        "Journal.ActivePlot.ResRef".to_string(),
        Some(HostValue::String(active.into())),
    ));
    values.extend(list(CURRENT, &current));
    values.extend(list(COMPLETED, &completed));
    values.extend(groups(&[&current, &completed]));
    values
}

/// The values of the journal opened from a quest alert (`GUI.GoToQuest <resref> <completed>`, sent by a click on the
/// notification area's quest entry): the same as [`values`] with the notification values the movie's first scene is
/// chosen from set to the quest (verified in `journal.gfx`, `Journal.StartScene`: `AlertSelectQuest` from
/// `GUIJournal.NotificationQuest`, `AlertSelectQuestGroup` from `.NotificationQuestGroup`, `AlertSelectQuestIsCompleted`
/// from `.NotificationQuestIsCompleted`, which picks the completed list when it is non-zero). The group is the
/// quest's parent plot. A resref no quest has opens the journal as [`values`] does.
pub fn values_at_quest(
    quests: &[JournalQuest],
    resref: &str,
    completed: bool,
) -> Vec<(String, Option<HostValue>)> {
    let mut values = values(quests);
    let Some(quest) = quests.iter().find(|quest| quest.resref == resref) else {
        return values;
    };
    let text = |s: &str| Some(HostValue::String(s.into()));
    for (name, value) in &mut values {
        if name == "GUIJournal.NotificationQuestIsCompleted" {
            *value = Some(HostValue::Number(f64::from(
                quest.archived.unwrap_or(completed),
            )));
        }
    }
    values.push(("GUIJournal.NotificationQuest".to_string(), text(resref)));
    values.push((
        "GUIJournal.NotificationQuestGroup".to_string(),
        text(&quest.parent),
    ));
    values
}

/// The plot groups the quests belong to (`Journal.PlotGroups.<i>`: the group's resref, its name, and whether
/// it is expanded in each list). A quest without a group is listed under the empty group. The movie builds its
/// tree of groups from these (`QuestGroup.FinalizeInstance` reads `.ResRef`, `.Name` and the expansion flags).
fn groups(lists: &[&Vec<&JournalQuest>]) -> Vec<(String, Option<HostValue>)> {
    // The groups the quests are listed under, as each list places them (see `placement`)
    let mut parents: Vec<&str> = Vec::new();
    for list in lists {
        for quest in list.iter() {
            let group = placement(quest, list).1;
            if !parents.contains(&group) {
                parents.push(group);
            }
        }
    }
    let mut values = Vec::new();
    for (i, parent) in parents.iter().enumerate() {
        let text = |s: &str| Some(HostValue::String(s.into()));
        let group = lists
            .iter()
            .flat_map(|list| list.iter())
            .filter_map(|q| q.group_state.as_ref())
            .find(|g| g.resref == *parent);
        // The member itself counts for GetNumMembers (consecutive `<name>.<i>`); without it the
        // movie finds no group and builds no quest rows
        values.push((format!("{GROUPS}.{i}"), text(parent)));
        values.push((format!("{GROUPS}.{i}.ResRef"), text(parent)));
        // `GetPlotGroupPriority` sorts the groups on it (`sortOn("Priority")`)
        values.push((
            format!("{GROUPS}.{i}.Priority"),
            Some(HostValue::Number(
                group.map_or(i as f64, |g| f64::from(g.priority)),
            )),
        ));
        values.push((
            format!("{GROUPS}.{i}.Name"),
            text(&group_title(lists, parent)),
        ));
        values.push((
            format!("{GROUPS}.{i}.ExpandedInCurrentQuests"),
            Some(HostValue::Number(f64::from(u8::from(
                group.is_none_or(|g| g.expanded_current),
            )))),
        ));
        values.push((
            format!("{GROUPS}.{i}.ExpandedInCompletedQuests"),
            Some(HostValue::Number(f64::from(u8::from(
                group.is_none_or(|g| g.expanded_completed),
            )))),
        ));
    }
    for i in parents.len()..MAX_MEMBERS {
        for field in [
            "",
            ".ResRef",
            ".Name",
            ".ExpandedInCurrentQuests",
            ".ExpandedInCompletedQuests",
            ".Priority",
        ] {
            values.push((format!("{GROUPS}.{i}{field}"), None));
        }
    }
    values
}

/// The title of plot group `group`: the group's own plot title (`JournalQuest::group_name`, carried by the quests
/// listed under it), else its resref. The movie shows it as the group's heading.
fn group_title(lists: &[&Vec<&JournalQuest>], group: &str) -> String {
    lists
        .iter()
        .flat_map(|list| list.iter())
        .find(|quest| quest.parent == group && !quest.group_name.is_empty())
        .map_or_else(|| group.to_string(), |quest| quest.group_name.clone())
}

/// The fields of a list member, as the movie reads them with `GetValue`: `.ResRef` (QuestEntry's
/// `sEntryResRef`), `.Name`, `.Description`, `.Completed` (QuestEntry's `IsCompleted`), `.ParentPlot` and
/// `.PlotGroup` (QuestGroup's `BuildQuestList` places a quest under the group named by one of them),
/// and `.GUID`. The member itself holds the resref too.
const MEMBER_FIELDS: [&str; 9] = [
    ".Updated",
    ".OfferId",
    "",
    ".ResRef",
    ".Name",
    ".Description",
    ".Completed",
    ".ParentPlot",
    ".PlotGroup",
];

/// Where the journal lists `quest` among the quests of its list: the parent quest it hangs under (empty for a
/// top-level quest), and the group the whole chain is listed under. A plot's parent is a quest when that plot is
/// in the list too; otherwise it is only a group (`orz_plot_group`) and names the group.
fn placement<'a>(quest: &'a JournalQuest, list: &[&'a JournalQuest]) -> (&'a str, &'a str) {
    let find = |resref: &str| list.iter().find(|q| q.resref == resref).copied();
    let Some(parent) = find(&quest.parent) else {
        return ("", &quest.parent);
    };
    // The group of the top of the chain (bounded: a plot chain is short, and a loop must not hang)
    let mut top = parent;
    for _ in 0..16 {
        match find(&top.parent) {
            Some(up) if up.resref != top.resref => top = up,
            _ => break,
        }
    }
    (&parent.resref, &top.parent)
}

/// The members of the list `name`: one per quest, then removals up to [`MAX_MEMBERS`].
fn list(name: &str, quests: &[&JournalQuest]) -> Vec<(String, Option<HostValue>)> {
    let mut values = Vec::new();
    for (i, quest) in quests.iter().enumerate() {
        let text = |s: &str| Some(HostValue::String(s.into()));
        values.push((format!("{name}.{i}"), text(&quest.resref)));
        values.push((format!("{name}.{i}.ResRef"), text(&quest.resref)));
        values.push((format!("{name}.{i}.Name"), text(&quest.name)));
        values.push((format!("{name}.{i}.Description"), text(&quest.description)));
        values.push((
            format!("{name}.{i}.Completed"),
            Some(HostValue::Boolean(quest.completed)),
        ));
        // `.ParentPlot` is the quest this one is a sub-quest of (the movie's `PlotMap`: a quest with a parent
        // hangs under it and is not listed on its own), `.PlotGroup` the group a top-level quest is listed under
        let (parent_quest, group) = placement(quest, quests);
        values.push((format!("{name}.{i}.ParentPlot"), text(parent_quest)));
        values.push((format!("{name}.{i}.PlotGroup"), text(group)));
        values.push((format!("{name}.{i}.GUID"), text(&quest.guid)));
        // `.OfferId`: the content-store offer of a downloadable quest. The movie shows its "DA Wallet Balance / Buy
        // Content" panel under a completed quest unless the value is "" (`Journal.UpdateCompletedQuestPRCButtons`); an
        // unfed value is `undefined`, which is not "", so every completed quest showed the online store (pass 710).
        values.push((format!("{name}.{i}.OfferId"), text("")));
        // `.Updated`: the quest has news the player has not read (the highlight of a row)
        values.push((
            format!("{name}.{i}.Updated"),
            Some(HostValue::Boolean(quest.updated)),
        ));
    }
    for i in quests.len()..MAX_MEMBERS {
        for field in MEMBER_FIELDS.iter().chain(&[".GUID"]) {
            values.push((format!("{name}.{i}{field}"), None));
        }
    }
    values
}

#[cfg(test)]
mod tests {
    /// A recorded conversation is fed newest first with its lines; the player's carry `.Player` 1.
    #[test]
    fn the_conversation_history_lists_the_lines_newest_first() {
        use crate::script::funcs_misc::ConversationLine;
        let line = |speaker, line, player| ConversationLine {
            speaker,
            line,
            player,
        };
        let old = vec![line(5, 100, false)];
        let new = vec![line(6, 200, false), line(0, 201, true)];
        let values = super::conversation_values(&[old, new, Vec::new()]);
        let get = |name: &str| {
            values
                .iter()
                .find(|(n, _)| n == name)
                .and_then(|(_, v)| v.clone())
        };
        assert_eq!(
            get("Journal.Conversations.0.ConversationLines.1.Player"),
            Some(HostValue::Number(1.0))
        );
        assert_eq!(
            get("Journal.Conversations.1.ConversationLines.0.Line"),
            Some(HostValue::Number(100.0))
        );
        assert_eq!(
            get("Journal.Conversations.2"),
            None,
            "the empty record is left out"
        );
    }

    use super::*;

    fn quest(resref: &str, completed: bool) -> JournalQuest {
        JournalQuest {
            resref: resref.into(),
            guid: format!("G-{resref}"),
            name: format!("{resref} title"),
            description: "step".into(),
            completed,
            ..Default::default()
        }
    }

    /// A click on a quest alert opens the journal on that quest: the notification values name it, its group and
    /// whether it is in the completed list; an unknown resref changes nothing.
    #[test]
    fn a_quest_alert_names_the_quest_the_journal_opens_on() {
        let quests = [
            JournalQuest {
                parent: "orz_plot_group".into(),
                ..quest("orz_main", true)
            },
            quest("loose", false),
        ];
        let get = |values: &[(String, Option<HostValue>)], key: &str| {
            values
                .iter()
                .find(|(name, _)| name == key)
                .and_then(|(_, v)| v.clone())
        };
        let at = values_at_quest(&quests, "orz_main", true);
        assert_eq!(
            get(&at, "GUIJournal.NotificationQuest"),
            Some(HostValue::String("orz_main".into()))
        );
        assert_eq!(
            get(&at, "GUIJournal.NotificationQuestGroup"),
            Some(HostValue::String("orz_plot_group".into()))
        );
        assert_eq!(
            get(&at, "GUIJournal.NotificationQuestIsCompleted"),
            Some(HostValue::Number(1.0))
        );
        // The quest Make Active chose is the movie's `Journal.ActivePlot.ResRef`
        let mut chosen = quests.clone();
        chosen[1].active = true;
        assert_eq!(
            get(&values(&chosen), "Journal.ActivePlot.ResRef"),
            Some(HostValue::String("loose".into()))
        );
        assert_eq!(
            get(&values(&quests), "Journal.ActivePlot.ResRef"),
            Some(HostValue::String("".into()))
        );
        let none = values_at_quest(&quests, "nobody", true);
        assert_eq!(get(&none, "GUIJournal.NotificationQuest"), None);
        assert_eq!(
            get(&none, "GUIJournal.NotificationQuestIsCompleted"),
            Some(HostValue::Number(0.0))
        );
    }

    /// A base-game quest has no content-store offer: `.OfferId` is "" (not unset), or the movie draws the "DA Wallet
    /// Balance / Buy Content" panel under every completed quest.
    #[test]
    fn a_quest_has_an_empty_offer_id() {
        let quests = [quest("orz_main", true)];
        let offer = values(&quests)
            .into_iter()
            .find(|(name, _)| *name == format!("{COMPLETED}.0.OfferId"));
        assert_eq!(
            offer.and_then(|(_, v)| v),
            Some(HostValue::String("".into()))
        );
    }

    /// A quest whose plot parent is a group (not a quest of the list) is top-level and listed under that group;
    /// one whose parent is a quest of the list hangs under it and is listed under the same group. The movie's
    /// `GetNumMembers("Journal.PlotGroups")` counts the bare `<name>.<i>` members, and sorts on `.Priority`.
    #[test]
    fn groups_are_counted_and_sub_quests_hang_under_their_parent() {
        let child = |resref: &str, parent: &str| JournalQuest {
            parent: parent.into(),
            ..quest(resref, false)
        };
        let quests = [
            child("orz_main", "orz_plot_group"),
            JournalQuest {
                completed: true,
                archived: Some(false),
                ..child("orz_side", "orz_main")
            },
            child("loose", ""),
        ];
        let values = values(&quests);
        let get = |key: &str| {
            values
                .iter()
                .find(|(name, _)| name == key)
                .and_then(|(_, value)| value.clone())
        };
        let text = |s: &str| Some(HostValue::String(s.into()));
        assert_eq!(get("Journal.PlotList.0.ParentPlot"), text(""));
        assert_eq!(get("Journal.PlotList.0.PlotGroup"), text("orz_plot_group"));
        assert_eq!(get("Journal.PlotList.1.ParentPlot"), text("orz_main"));
        assert_eq!(get("Journal.PlotList.1.PlotGroup"), text("orz_plot_group"));
        assert_eq!(
            get("Journal.PlotList.1.Completed"),
            Some(HostValue::Boolean(true))
        );
        assert_eq!(get("Journal.CompletedPlots.0"), None);
        assert_eq!(get("Journal.PlotList.2.PlotGroup"), text(""));
        // Two groups: the member itself, its resref and its priority; none past them
        assert_eq!(get("Journal.PlotGroups.0"), text("orz_plot_group"));
        assert_eq!(get("Journal.PlotGroups.1"), text(""));
        assert_eq!(
            get("Journal.PlotGroups.1.Priority"),
            Some(HostValue::Number(1.0))
        );
        assert!(values.contains(&("Journal.PlotGroups.2".to_string(), None)));
    }

    /// A group is named by its own plot's title, carried by the quests under it; without one, by its resref.
    #[test]
    fn a_group_is_named_by_its_plot_title() {
        let titled = JournalQuest {
            parent: "orz_plot_group".into(),
            group_name: "Orzammar".into(),
            ..quest("orz_main", false)
        };
        let untitled = JournalQuest {
            parent: "cli_plot_group".into(),
            ..quest("cli_main", false)
        };
        let values = values(&[titled, untitled]);
        let get = |key: &str| {
            values
                .iter()
                .find(|(name, _)| name == key)
                .and_then(|(_, value)| value.clone())
        };
        assert_eq!(
            get("Journal.PlotGroups.0.Name"),
            Some(HostValue::String("Orzammar".into()))
        );
        assert_eq!(
            get("Journal.PlotGroups.0.ResRef"),
            Some(HostValue::String("orz_plot_group".into()))
        );
        assert_eq!(
            get("Journal.PlotGroups.1.Name"),
            Some(HostValue::String("cli_plot_group".into()))
        );
    }

    #[test]
    fn current_and_completed_quests_are_separate_lists() {
        let quests = [
            quest("plt_a", false),
            quest("plt_b", true),
            quest("plt_c", false),
        ];
        let values = values(&quests);
        let get = |key: &str| {
            values
                .iter()
                .find(|(name, _)| name == key)
                .and_then(|(_, value)| value.clone())
        };
        assert_eq!(
            get("Journal.PlotList.0"),
            Some(HostValue::String("plt_a".into()))
        );
        assert_eq!(
            get("Journal.PlotList.1"),
            Some(HostValue::String("plt_c".into()))
        );
        assert_eq!(
            get("Journal.PlotList.1.Name"),
            Some(HostValue::String("plt_c title".into()))
        );
        assert_eq!(
            get("Journal.CompletedPlots.0"),
            Some(HostValue::String("plt_b".into()))
        );
        assert!(values.contains(&("Journal.CompletedPlots.1".to_string(), None)));
        assert_eq!(
            get("Journal.PlotList.0.ResRef"),
            Some(HostValue::String("plt_a".into()))
        );
        assert_eq!(
            get("Journal.PlotList.0.Completed"),
            Some(HostValue::Boolean(false))
        );
        assert_eq!(
            get("GUIJournal.NotificationOpenPRCTab"),
            Some(HostValue::Number(0.0))
        );
    }
}
