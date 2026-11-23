//! Dragon Age: Origins plots (`.plo`, GFF4 "PLTS" V1.0) and the plot flags they define.
//!
//! The field IDs are the `kGFF4Plot*` constants of `src/aurora/gff4fields.h`, which the install
//! confirms: the top-level struct holds a list of plot entries, each with a GUID, name, script
//! and a list of flags. A flag is a numbered bit of its plot. Conversations and scripts refer to
//! a flag by the plot's GUID (or resref) and the flag's ID.
//!
//! Not known: the meaning of the four `Flags1..4` words and of `Priority`, `EntryType` and
//! `AllowPausing`. They are kept as raw values.

use std::collections::BTreeSet;

use crate::det::HashMap;
use aurora::gff4::{FieldType, Gff4, Struct};
use aurora::Result;

/// The plot resref of an entry (a GFF4 template resref, label 3).
const TEMPLATE_RESREF: u32 = 3;
/// The list of plot entries in the top-level struct.
const PLOT_ENTRIES: u32 = 13016;
const PLOT_FLAG_LIST: u32 = 13000;
const PLOT_GUID: u32 = 13007;
const PLOT_NAME: u32 = 13008;
const PLOT_SCRIPT: u32 = 13009;
const PLOT_PRIORITY: u32 = 13010;
const PLOT_WORDS: [u32; 4] = [13011, 13012, 13013, 13014];
const PLOT_JOURNAL_IMAGE: u32 = 13015;
const PLOT_PARENT_PLOT: u32 = 13017;
const PLOT_PARENT_PLOT_GUID: u32 = 13025;
const PLOT_AREA_LOCATION_TAG: u32 = 13018;
const PLOT_ASSIST_LIST: u32 = 13019;
const PLOT_ASSIST_TAG: u32 = 13020;
const PLOT_ASSIST_ADVANCES: u32 = 13021;
const PLOT_ENTRY_TYPE: u32 = 13022;
const PLOT_ALLOW_PAUSING: u32 = 13023;
const PLOT_FLAG_OFFER_ID: u32 = 13024;

const FLAG_ID: u32 = 13001;
const FLAG_NAME: u32 = 13002;
const FLAG_REWARD: u32 = 13003;
const FLAG_JOURNAL: u32 = 13004;
const FLAG_ENDS_PLOT: u32 = 13005;
const FLAG_MULTI_REWARD: u32 = 13006;

/// Labels of a [`PlotCond`] struct, shared with conversations (`kGFF4ConversationPlot*`).
pub(crate) const COND_GUID: u32 = 12300;
pub(crate) const COND_FLAG: u32 = 12301;
pub(crate) const COND_TEST: u32 = 12302;
pub(crate) const COND_SCRIPT: u32 = 12303;
pub(crate) const COND_PARAM: u32 = 12304;

/// A localized string: the talk-table reference and the text stored with it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TalkText {
    pub strref: u32,
    pub text: String,
}

/// One flag of a plot. Its `id` is the bit index that conversations and scripts use.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlotFlag {
    pub id: i64,
    pub name: String,
    /// Reward ID, as `GetPlotFlagRewardId` returns it.
    pub reward: i64,
    /// Journal text for the flag. This is the flag's description.
    pub journal: TalkText,
    pub ends_plot: bool,
    pub multi_reward: i64,
    /// Area in which the flag's location is shown.
    pub area_location_tag: String,
    /// Party members or NPCs who advance the plot when the flag is set.
    pub assists: Vec<PlotAssist>,
    pub flag_offer_id: String,
}

/// A party member or NPC who advances a plot step.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlotAssist {
    pub tag: String,
    /// Raw value. Observed as 0 or 255.
    pub advances_plot: i64,
}

/// One plot, as stored in a `.plo` file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlotEntry {
    /// The plot's resref, the name of its `.plo` file.
    pub resref: String,
    pub guid: String,
    pub name: TalkText,
    pub script: String,
    pub priority: i64,
    pub words: [i64; 4],
    pub journal_image: String,
    /// Resref of the parent plot group, e.g. `mnp_plot_group`.
    pub parent_plot: String,
    pub parent_plot_guid: String,
    pub entry_type: i64,
    pub allow_pausing: bool,
    pub flags: Vec<PlotFlag>,
}

/// The contents of a `.plo` file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plot {
    pub entries: Vec<PlotEntry>,
}

/// A plot flag test (on a conversation line or the conversation's end) or a plot flag change
/// (on a line's action). A line can also run a script, named by `script` and passed `param`.
///
/// The flag is referenced by the plot's GUID and the flag's ID. `test` is a boolean: the engine
/// compares the flag with `test != 0` (verified `FUN_007f0d30` at 0x7f0db3 calls `FUN_007ef090`,
/// which returns `flag == (test != 0)`, and `FUN_007eedc0` at 0x7eedc0 hands `test != 0` to the
/// plot setter `FUN_0075f7e0`). The install uses only 255 and 0.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlotCond {
    /// GUID of the plot owning the flag. Empty when no flag is used.
    pub guid: String,
    /// The flag's ID, or -1 when no flag is used.
    pub flag: i64,
    pub test: i64,
    pub script: String,
    pub param: i64,
}

impl PlotCond {
    /// Reads a condition or action struct. `None` gives the empty value.
    pub(crate) fn from_struct(s: Option<Struct<'_>>) -> Result<PlotCond> {
        let Some(s) = s else {
            return Ok(PlotCond::default());
        };
        Ok(PlotCond {
            guid: text(&s, COND_GUID)?,
            flag: int(&s, COND_FLAG)?.unwrap_or(-1),
            test: int(&s, COND_TEST)?.unwrap_or(0),
            script: text(&s, COND_SCRIPT)?,
            param: int(&s, COND_PARAM)?.unwrap_or(0),
        })
    }

    /// The flag this cond uses, with the value it tests or sets. `None` when no flag is used.
    pub fn flag_use(&self) -> Option<(&str, i64, bool)> {
        (!self.guid.is_empty() && self.flag >= 0).then_some((
            self.guid.as_str(),
            self.flag,
            self.test != 0,
        ))
    }
}

impl Plot {
    /// Parse a `.plo` file.
    pub fn parse(data: &[u8]) -> Result<Plot> {
        let gff = Gff4::parse(data.to_vec())?;
        let top = gff.top_level();
        let entries = structs(&top, PLOT_ENTRIES)?
            .iter()
            .map(parse_entry)
            .collect::<Result<Vec<_>>>()?;
        Ok(Plot { entries })
    }
}

fn parse_entry(s: &Struct<'_>) -> Result<PlotEntry> {
    let mut words = [0; 4];
    for (word, label) in words.iter_mut().zip(PLOT_WORDS) {
        *word = int(s, label)?.unwrap_or(0);
    }
    let flags = structs(s, PLOT_FLAG_LIST)?
        .iter()
        .map(parse_flag)
        .collect::<Result<Vec<_>>>()?;
    Ok(PlotEntry {
        resref: text(s, TEMPLATE_RESREF)?,
        guid: text(s, PLOT_GUID)?,
        name: talk(s, PLOT_NAME)?,
        script: text(s, PLOT_SCRIPT)?,
        priority: int(s, PLOT_PRIORITY)?.unwrap_or(0),
        words,
        journal_image: text(s, PLOT_JOURNAL_IMAGE)?,
        parent_plot: text(s, PLOT_PARENT_PLOT)?,
        parent_plot_guid: text(s, PLOT_PARENT_PLOT_GUID)?,
        entry_type: int(s, PLOT_ENTRY_TYPE)?.unwrap_or(0),
        allow_pausing: int(s, PLOT_ALLOW_PAUSING)?.unwrap_or(0) != 0,
        flags,
    })
}

fn parse_flag(s: &Struct<'_>) -> Result<PlotFlag> {
    let assists = structs(s, PLOT_ASSIST_LIST)?
        .iter()
        .map(|a| {
            Ok(PlotAssist {
                tag: text(a, PLOT_ASSIST_TAG)?,
                advances_plot: int(a, PLOT_ASSIST_ADVANCES)?.unwrap_or(0),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(PlotFlag {
        id: int(s, FLAG_ID)?.unwrap_or(0),
        name: text(s, FLAG_NAME)?,
        reward: int(s, FLAG_REWARD)?.unwrap_or(0),
        journal: talk(s, FLAG_JOURNAL)?,
        ends_plot: int(s, FLAG_ENDS_PLOT)?.unwrap_or(0) != 0,
        multi_reward: int(s, FLAG_MULTI_REWARD)?.unwrap_or(0),
        area_location_tag: text(s, PLOT_AREA_LOCATION_TAG)?,
        assists,
        flag_offer_id: text(s, PLOT_FLAG_OFFER_ID)?,
    })
}

/// The flags of every plot in every `.plo` file, plus the resref-to-GUID map that scripts use
/// (`GetPlotGUID`). Campaign start applies the authored flag words.
#[derive(Debug, Clone, Default)]
pub struct PlotFlags {
    /// Lowercase plot resref to plot GUID.
    guid_by_resref: HashMap<String, String>,
    /// Set flag IDs per plot GUID.
    set: HashMap<String, BTreeSet<i64>>,
    /// The journal step selected by a flag event, or by a loaded journal row.
    journal_steps: HashMap<String, i64>,
    /// Plots with nonzero initial words. Their zero records must survive a save after a flag clears.
    initialized_plots: BTreeSet<String>,
    /// Talk-string references of the `Visibility` 2 lines (say once ever) already said. The
    /// engine keeps this list on a game-wide object (+0x2f0 of what `FUN_005d57c0` returns,
    /// verified 0x7f0c80 reads it and 0x7f1700 appends to it), keyed by the line's text strref. In the order
    /// they were said: a save keeps the list as the party's `SAVEGAME_PARTY_SEEN_LINES` (16503).
    heard_lines: Vec<u32>,
    /// Lines of the running conversation that `Visibility` 1 (say once per conversation) hides
    /// from now on (the conversation object's list at +0x60: read 0x7f05b0, appended 0x7f1640).
    shown_lines: BTreeSet<usize>,
    /// The value the last [`PlotFlags::set`] replaced, with its plot GUID and flag: the setter `0x75f7e0` reads the stored
    /// bit before it sends SET_PLOT and gives the script the old value at event integer 3 ([`PlotFlags::take_old`]).
    last_old: Option<(String, i64, bool)>,
}

impl PlotFlags {
    pub(crate) fn start_campaign(&mut self, plots: &[Plot]) {
        self.set.clear();
        self.journal_steps.clear();
        self.last_old = None;
        self.initialized_plots.clear();
        for entry in plots.iter().flat_map(|plot| &plot.entries) {
            if entry.guid.is_empty() || entry.words == [0; 4] {
                continue;
            }
            self.initialized_plots.insert(entry.guid.clone());
            let bits = self.set.entry(entry.guid.clone()).or_default();
            for (index, &word) in entry.words.iter().enumerate() {
                let mut remaining = word as u32;
                while remaining != 0 {
                    bits.insert(index as i64 * 32 + i64::from(remaining.trailing_zeros()));
                    remaining &= remaining - 1;
                }
            }
        }
    }

    pub(crate) fn initialized_plots(&self) -> impl Iterator<Item = &String> {
        self.initialized_plots.iter()
    }

    /// Each original save record replaces all four authored words, including an explicitly clear plot.
    pub(crate) fn replace_initial_words(&mut self, guid: &str) {
        if self.initialized_plots.contains(guid) {
            self.set.remove(guid);
        }
    }

    /// Record the GUIDs of a plot file's entries, so that resref-based lookups work.
    pub fn register(&mut self, plot: &Plot) {
        for entry in &plot.entries {
            if !entry.resref.is_empty() && !entry.guid.is_empty() {
                self.guid_by_resref
                    .insert(entry.resref.to_ascii_lowercase(), entry.guid.clone());
            }
        }
    }

    /// The GUID of a registered plot resref (`GetPlotGUID`).
    pub fn guid(&self, resref: &str) -> Option<&str> {
        self.guid_by_resref
            .get(&resref.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// The set flags as (plot resref, flag), sorted; a plot whose resref is not registered is
    /// named by its GUID. For the scripted runs' status lines.
    pub fn set_flags(&self) -> Vec<(String, i64)> {
        let mut out: Vec<(String, i64)> = self
            .set
            .iter()
            .flat_map(|(guid, bits)| {
                let resref = self
                    .guid_by_resref
                    .iter()
                    .find(|(_, g)| *g == guid)
                    .map_or_else(|| guid.clone(), |(r, _)| r.clone());
                bits.iter().map(move |&bit| (resref.clone(), bit))
            })
            .collect();
        out.sort();
        out
    }

    /// The set flags as (plot GUID, flag), sorted: the key the store holds them under, which is what a save must
    /// write (a save written by resref would not be read back by the scripts, which look the plot up by GUID).
    pub fn set_flags_by_guid(&self) -> Vec<(String, i64)> {
        let mut out: Vec<(String, i64)> = self
            .set
            .iter()
            .flat_map(|(guid, bits)| bits.iter().map(move |&bit| (guid.clone(), bit)))
            .collect();
        out.sort();
        out
    }

    /// Whether flag `bit` of the plot with GUID `guid` is set.
    pub fn get(&self, guid: &str, bit: i64) -> bool {
        self.set.get(guid).is_some_and(|bits| bits.contains(&bit))
    }

    pub(crate) fn select_journal_step(&mut self, guid: &str, bit: i64) {
        self.journal_steps.insert(guid.to_owned(), bit);
    }

    pub(crate) fn restore_journal_steps(
        &mut self,
        plots: &[Plot],
        descriptions: &HashMap<&str, u32>,
    ) {
        self.journal_steps.clear();
        for entry in plots.iter().flat_map(|plot| &plot.entries) {
            let Some(&description) = descriptions.get(entry.resref.as_str()) else {
                continue;
            };
            if let Some(flag) = entry
                .flags
                .iter()
                .find(|flag| flag.journal.strref == description && self.get(&entry.guid, flag.id))
            {
                self.select_journal_step(&entry.guid, flag.id);
            }
        }
    }

    /// Set or clear flag `bit` of the plot with GUID `guid`.
    pub fn set(&mut self, guid: &str, bit: i64, value: bool) {
        self.last_old = Some((guid.to_owned(), bit, self.get(guid, bit)));
        if value {
            self.set.entry(guid.to_owned()).or_default().insert(bit);
        } else if let Some(bits) = self.set.get_mut(guid) {
            bits.remove(&bit);
        }
    }

    /// The value that the last [`PlotFlags::set`] of this flag replaced (once: the record is spent). None when the last
    /// set was of another flag.
    pub fn take_old(&mut self, guid: &str, bit: i64) -> Option<bool> {
        match self.last_old.take() {
            Some((g, b, old)) if g == guid && b == bit => Some(old),
            _ => None,
        }
    }

    /// Whether a `Visibility` 2 line with this text strref was said before.
    pub fn is_heard(&self, strref: u32) -> bool {
        self.heard_lines.contains(&strref)
    }

    /// Remember a `Visibility` 2 line as said.
    pub fn mark_heard(&mut self, strref: u32) {
        if !self.heard_lines.contains(&strref) {
            self.heard_lines.push(strref);
        }
    }

    /// Forget a `Visibility` 2 line (a debug op puts a run back before a once-only talk a save has already played).
    pub fn forget_heard(&mut self, strref: u32) {
        self.heard_lines.retain(|&s| s != strref);
    }

    /// The `Visibility` 2 lines said so far, in the order they were said.
    pub fn heard_lines(&self) -> &[u32] {
        &self.heard_lines
    }

    /// Whether a `Visibility` 1 line of the running conversation was said.
    pub fn is_shown(&self, line: usize) -> bool {
        self.shown_lines.contains(&line)
    }

    /// Remember a `Visibility` 1 line as said in the running conversation.
    pub fn mark_shown(&mut self, line: usize) {
        self.shown_lines.insert(line);
    }

    /// Forget the per-conversation list (a conversation starts or ends).
    pub fn clear_shown(&mut self) {
        self.shown_lines.clear();
    }

    /// Flag `bit` of the plot with resref `resref`. `None` if the resref is not registered.
    pub fn get_by_resref(&self, resref: &str, bit: i64) -> Option<bool> {
        self.guid(resref).map(|guid| self.get(guid, bit))
    }

    /// Set flag `bit` of the plot with resref `resref`. Returns `false` if the resref is not
    /// registered, and then nothing changes.
    pub fn set_by_resref(&mut self, resref: &str, bit: i64, value: bool) -> bool {
        let Some(guid) = self.guid(resref).map(str::to_owned) else {
            return false;
        };
        self.set(&guid, bit, value);
        true
    }
}

/// A quest of the journal (`journal.gfx`): a plot that one of its flags has put in the journal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JournalQuest {
    /// The plot's resref (its `.plo` name).
    pub resref: String,
    pub guid: String,
    /// The plot's title. The `.plo` stores the title's talk-table reference only, so this is empty until
    /// [`JournalQuest::resolve`] has the talk table.
    pub name: String,
    /// The journal text of the latest journal flag set: the quest's current step (empty until resolved).
    pub description: String,
    /// The talk-table references of the title and of the current step.
    pub name_strref: u32,
    pub description_strref: u32,
    /// The area the shown step's flag points at (`PlotFlag::area_location_tag`): the journal entry's area tag (16512).
    pub area_tag: String,
    /// The references of the earlier journal flags set, latest first: the step shown when the current step's
    /// talk-table entry is empty (the install has 68,630 null entries in singleplayer_en-us, pass 267).
    pub earlier_strrefs: Vec<u32>,
    /// The resref of the plot group the quest belongs to (the `parent_plot` of its entry; empty for none).
    pub parent: String,
    /// The title of that plot group: the group's own `.plo` entry (its talk reference, and its English text if the
    /// file has one). Empty for none. [`JournalQuest::resolve`] fills it from the talk table.
    pub group_name: String,
    pub group_name_strref: u32,
    /// Persistent expansion flags and sort priority for this quest's enclosing group.
    pub group_state: Option<crate::game_state::JournalGroup>,
    /// Whether a flag that ends the plot is set.
    pub completed: bool,
    /// The journal tab the documented save lists place this quest in, when it has a row.
    pub archived: Option<bool>,
    pub priority: i64,
    /// News the player has not looked at: a journal flag was set since the journal was last opened
    /// (`World::journal_quests` fills it from the unread set; the movie's `.Updated` highlight).
    pub updated: bool,
    /// The quest Make Active chose (`World::journal_quests` fills it; the movie's `ActiveStar_mc`).
    pub active: bool,
}

impl JournalQuest {
    /// Fill the title and the current step from the talk table (`talk` gives a string reference's text).
    /// A title that is missing falls back to the resref.
    pub fn resolve(&mut self, talk: impl Fn(u32) -> Option<String>) {
        if self.name.is_empty() {
            self.name = talk(self.name_strref).unwrap_or_default();
        }
        if self.name.is_empty() {
            self.name = self.resref.clone();
        }
        if self.description.is_empty() {
            // ponytail: the latest step with text, a reading of the screen (the engine's journal code is not traced)
            self.description = std::iter::once(self.description_strref)
                .chain(self.earlier_strrefs.iter().copied())
                .filter_map(&talk)
                .find(|text| !text.is_empty())
                .unwrap_or_default();
        }
        // A group with no entry of its own has no title (the screen then shows its resref)
        if self.group_name.is_empty() && self.group_name_strref != u32::MAX {
            self.group_name = talk(self.group_name_strref).unwrap_or_default();
        }
    }
}

/// The quests of the journal, from the plots and the flags that are set. A plot is in the journal
/// once one of its flags with journal text is set; it is completed once a flag that ends the plot
/// is set. The rule is the port's reading of the flag fields (`FLAG_JOURNAL` text and `FLAG_ENDS_PLOT`),
/// not a read of the engine's journal code, which is not traced (see NOTES "Journal").
pub fn journal_quests(plots: &[Plot], flags: &PlotFlags) -> Vec<JournalQuest> {
    journal_quests_with_text(plots, flags, |_| true)
}

/// Use the installed talk tables when available. A plot flag can have a valid reference
/// whose localized text is explicitly empty, as in the Circle origin's betrayal.
pub(crate) fn journal_quests_with_text(
    plots: &[Plot],
    flags: &PlotFlags,
    readable: impl Fn(u32) -> bool,
) -> Vec<JournalQuest> {
    let entries: Vec<&PlotEntry> = plots.iter().flat_map(|plot| &plot.entries).collect();
    let mut quests = Vec::new();
    for entry in entries.iter().copied() {
        if is_codex(&entry.resref) {
            continue;
        }
        let mut set: Vec<&PlotFlag> = entry
            .flags
            .iter()
            .filter(|f| {
                has_talk(&f.journal)
                    && flags.get(&entry.guid, f.id)
                    && (!f.journal.text.is_empty() || readable(f.journal.strref))
            })
            .collect();
        // Both a completion and the selected step can have smaller IDs than earlier updates.
        let selected = flags.journal_steps.get(&entry.guid);
        set.sort_by_key(|f| std::cmp::Reverse((f.ends_plot, selected == Some(&f.id), f.id)));
        let Some(&shown) = set.first() else {
            continue;
        };
        let completed = entry
            .flags
            .iter()
            .any(|f| f.ends_plot && flags.get(&entry.guid, f.id));
        let parent = group_of(&entries, entry);
        // A plot with no parent (no quest group, no parent quest) is bookkeeping (`*_talked_to`, `*_ambient`, ...), not a
        // quest: the original's journal lists hold none of them (pass 667: 0 of ~150 such plots with flags set in each
        // of eight real saves are in `SavegameJournalActiveList` or `CompleteList`).
        if parent.is_empty() {
            continue;
        }
        // The group's title: the entry of the group's own plot, named by the group's resref
        let group = entries
            .iter()
            .find(|e| !parent.is_empty() && e.resref == parent);
        quests.push(JournalQuest {
            resref: entry.resref.clone(),
            guid: entry.guid.clone(),
            name: entry.name.text.clone(),
            description: shown.journal.text.clone(),
            name_strref: entry.name.strref,
            description_strref: shown.journal.strref,
            area_tag: entry
                .flags
                .iter()
                .filter(|f| !f.area_location_tag.is_empty() && flags.get(&entry.guid, f.id))
                .max_by_key(|f| f.id)
                .map(|f| f.area_location_tag.clone())
                .unwrap_or_default(),
            earlier_strrefs: set[1..].iter().map(|f| f.journal.strref).collect(),
            group_name: group.map(|g| g.name.text.clone()).unwrap_or_default(),
            group_name_strref: group.map_or(u32::MAX, |g| g.name.strref),
            group_state: None,
            parent,
            completed,
            archived: None,
            priority: entry.priority,
            updated: false,
            active: false,
        });
    }
    quests
}

/// A quest's saved progress at load, to detect changes without rewriting unrelated inherited journal rows.
#[derive(Debug, Default)]
pub(crate) struct JournalStep {
    pub completed: bool,
    pub description_strref: u32,
    pub area_tag: String,
}

/// The entries started, advanced or completed since load.
pub(crate) fn journal_changes<'a>(
    at_load: &std::collections::BTreeMap<String, JournalStep>,
    now: &'a [JournalQuest],
) -> Vec<&'a JournalQuest> {
    now.iter()
        .filter(|q| match at_load.get(&q.resref) {
            None => true,
            Some(previous) => {
                !previous.completed
                    && (q.completed
                        || q.description_strref != previous.description_strref
                        || q.area_tag != previous.area_tag)
            }
        })
        .collect()
}

/// The group a plot or codex entry belongs to: its parent plot, named by resref, or found by the parent's GUID when
/// only that is set. Empty for none.
fn group_of(entries: &[&PlotEntry], entry: &PlotEntry) -> String {
    if !entry.parent_plot.is_empty() {
        return entry.parent_plot.clone();
    }
    entries
        .iter()
        .find(|parent| !entry.parent_plot_guid.is_empty() && parent.guid == entry.parent_plot_guid)
        .map(|parent| parent.resref.clone())
        .unwrap_or_default()
}

/// A codex entry (the lore the codex screen lists): a `cod_*` plot entry (see [`is_codex`]). Its text is the
/// journal text of the latest of its flags that is set, so it is unlocked by the plot flags, as a quest's step is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexEntry {
    /// The entry's resref (the template resref of its plot entry).
    pub resref: String,
    pub guid: String,
    /// The title. Empty until [`CodexEntry::resolve`] has the talk table; then the resref when the talk table has none.
    pub name: String,
    pub name_strref: u32,
    /// The text of the latest flag set, empty when none is set or the talk table has no text for it.
    pub text: String,
    pub text_strref: u32,
    /// The codex group the entry is listed under: its plot type (`entry_type`, the `plottypes` row, "Codex - Items"
    /// and so on). The codex plots carry no parent group, so this is the only group the entry has.
    pub group: i64,
    /// The group's title: the talk reference of the type's `GUILabel` and its text once [`CodexEntry::resolve`] has
    /// the talk table. Empty for a type with no label.
    pub group_name: String,
    pub group_name_strref: u32,
    /// Whether no flag with journal text is set yet.
    pub locked: bool,
    /// Unlocked or changed since the journal was last opened (see [`JournalQuest::updated`]).
    pub updated: bool,
}

impl CodexEntry {
    /// Fill the title and the text from the talk table, as [`JournalQuest::resolve`] does. An entry whose text is
    /// not in the install keeps an empty text: the screen shows the title alone.
    pub fn resolve(&mut self, talk: impl Fn(u32) -> Option<String>) {
        if self.name.is_empty() {
            self.name = talk(self.name_strref).unwrap_or_default();
        }
        if self.name.is_empty() {
            self.name = self.resref.clone();
        }
        if self.text.is_empty() && !self.locked {
            self.text = talk(self.text_strref).unwrap_or_default();
        }
        if self.group_name.is_empty() && self.group_name_strref != 0 {
            self.group_name = talk(self.group_name_strref).unwrap_or_default();
        }
    }
}

/// The codex entries of the plots, with their unlock state. The list is in plot order; the codex screen groups
/// them by [`CodexEntry::group`]. `label` is the `plottypes` `GUILabel` of a plot type (0 for none).
pub fn codex_entries(
    plots: &[Plot],
    flags: &PlotFlags,
    label: impl Fn(i64) -> u32,
) -> Vec<CodexEntry> {
    let entries: Vec<&PlotEntry> = plots.iter().flat_map(|plot| &plot.entries).collect();
    let mut codex = Vec::new();
    for entry in entries.iter().copied() {
        if !is_codex(&entry.resref) {
            continue;
        }
        let shown = entry
            .flags
            .iter()
            .filter(|f| has_talk(&f.journal) && flags.get(&entry.guid, f.id))
            .max_by_key(|f| f.id);
        codex.push(CodexEntry {
            resref: entry.resref.clone(),
            guid: entry.guid.clone(),
            name: entry.name.text.clone(),
            name_strref: entry.name.strref,
            text: shown.map(|f| f.journal.text.clone()).unwrap_or_default(),
            text_strref: shown.map_or(0, |f| f.journal.strref),
            group: entry.entry_type,
            group_name: String::new(),
            group_name_strref: label(entry.entry_type),
            locked: shown.is_none(),
            updated: false,
        });
    }
    codex
}

/// Whether a plot is a codex entry rather than a quest. The install's codex entries are plots named `cod_*`
/// with the same journal fields as the quests (their step is the codex text); the codex screen lists them, not
/// the journal. A naming rule, verified only by the install's plot names (see NOTES "Journal").
pub fn is_codex(resref: &str) -> bool {
    resref
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cod_"))
}

/// Whether a flag has journal text: a talk-table reference (the install's plots store only the reference)
/// or text stored with it.
fn has_talk(talk: &TalkText) -> bool {
    talk.strref != 0 || !talk.text.is_empty()
}

/// The text of a string field, or empty when absent.
pub(crate) fn text(s: &Struct<'_>, label: u32) -> Result<String> {
    Ok(s.get_string(label)?.unwrap_or_default())
}

/// The value of an integer field, or `None` when absent.
pub(crate) fn int(s: &Struct<'_>, label: u32) -> Result<Option<i64>> {
    s.get_sint(label)
}

/// A talk string field, or the empty value when absent.
pub(crate) fn talk(s: &Struct<'_>, label: u32) -> Result<TalkText> {
    Ok(s.get_talk_string(label)?
        .map(|(strref, text)| TalkText { strref, text })
        .unwrap_or_default())
}

/// A struct-valued field, whether it is typed as a struct or as a generic. `None` if absent or
/// null.
pub(crate) fn sub<'a>(s: &Struct<'a>, label: u32) -> Result<Option<Struct<'a>>> {
    match s.field(label)? {
        Some(field) if field.kind == FieldType::Generic => s.get_generic(label),
        Some(_) => s.get_struct(label),
        None => Ok(None),
    }
}

/// The non-null elements of a struct list, or none when absent.
pub(crate) fn structs<'a>(s: &Struct<'a>, label: u32) -> Result<Vec<Struct<'a>>> {
    Ok(s.get_struct_list(label)?
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .collect())
}

/// Real-data test support: the resources of the install named by `DAO_PATH`.
#[cfg(test)]
pub(crate) mod install {
    use std::path::PathBuf;

    use aurora::dao::index_dao_with_names;
    use aurora::filetype;

    /// Calls `f(name, data)` for every resource of type `ext`. Returns the number of resources,
    /// or `None` when `DAO_PATH` is unset.
    pub(crate) fn each_resource(
        ext: &str,
        mut f: impl FnMut(&str, aurora::Result<Vec<u8>>),
    ) -> Option<usize> {
        let dir = PathBuf::from(std::env::var_os("DAO_PATH")?);
        let (rm, names) = index_dao_with_names(&dir).expect("indexing the install");
        let ty = filetype::from_extension(ext).expect("known file type");
        let mut count = 0;
        for (name, _) in names.iter().filter(|(_, t)| *t == ty) {
            count += 1;
            f(name, rm.get(name, ty));
        }
        Some(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The value a set replaced is kept for the SET_PLOT event, once, for the flag it was (the setter `0x75f7e0` reads the
    /// stored bit before it sends the event).
    #[test]
    fn a_set_remembers_the_value_it_replaced() {
        let mut flags = PlotFlags::default();
        flags.set("G", 3, true);
        assert_eq!(
            flags.take_old("G", 3),
            Some(false),
            "a first set replaces clear"
        );
        assert_eq!(flags.take_old("G", 3), None, "spent");
        flags.set("G", 3, true);
        assert_eq!(
            flags.take_old("G", 3),
            Some(true),
            "a repeat set replaces set"
        );
        flags.set("G", 3, false);
        flags.set("G", 4, true);
        assert_eq!(
            flags.take_old("G", 3),
            None,
            "the record is of the last set only"
        );
    }

    /// A once-only line (`Visibility` 2) that was said is hidden until the debug op forgets it.
    #[test]
    fn a_heard_line_can_be_forgotten() {
        let mut flags = PlotFlags::default();
        flags.mark_heard(142444);
        flags.mark_heard(97083);
        flags.forget_heard(142444);
        assert!(!flags.is_heard(142444));
        assert!(flags.is_heard(97083), "the others stay heard");
    }

    /// The save writes the store by GUID: a plot whose resref is known is still listed under its GUID, not its name
    /// (the name listing is for the status line only).
    #[test]
    fn the_save_listing_keys_a_plot_by_its_guid_and_the_status_by_its_name() {
        let mut flags = PlotFlags::default();
        flags.guid_by_resref.insert(
            "bdn200pt_expedition".to_string(),
            "5D1927905D414013BF5D67D637C62541".to_string(),
        );
        flags.set("5D1927905D414013BF5D67D637C62541", 1, true);
        assert_eq!(
            flags.set_flags_by_guid(),
            vec![("5D1927905D414013BF5D67D637C62541".to_string(), 1)]
        );
        assert_eq!(
            flags.set_flags(),
            vec![("bdn200pt_expedition".to_string(), 1)]
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn parse_every_plo_in_install() {
        let (mut files, mut entries, mut flags, mut ends_plot) = (0, 0, 0, 0);
        let mut failures = Vec::new();
        let mut guids = crate::det::HashMap::default();
        let mut assists = 0;
        let total = install::each_resource("plo", |name, data| {
            match data.and_then(|d| Plot::parse(&d)) {
                Ok(plot) => {
                    files += 1;
                    for entry in &plot.entries {
                        entries += 1;
                        flags += entry.flags.len();
                        ends_plot += entry.flags.iter().filter(|f| f.ends_plot).count();
                        assists += entry.flags.iter().map(|f| f.assists.len()).sum::<usize>();
                        *guids.entry(entry.guid.clone()).or_insert(0) += 1;
                    }
                }
                Err(e) => failures.push(format!("{name}: {e}")),
            }
        });
        let Some(total) = total else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let dup_guids = guids.values().filter(|&&n| n > 1).count();
        println!(
            "PLO: {total} resources, {files} parsed, {} failed; {entries} plot entries, \
             {flags} flags ({ends_plot} ending a plot), {assists} assists, {dup_guids} duplicate GUIDs",
            failures.len()
        );
        for f in failures.iter().take(20) {
            println!("  failure: {f}");
        }
        assert!(failures.is_empty());
        assert!(entries > 0);
    }

    #[test]
    fn flag_store_is_per_guid_and_bit() {
        let mut flags = PlotFlags::default();
        assert!(!flags.get("G1", 3));
        flags.set("G1", 3, true);
        assert!(flags.get("G1", 3));
        assert!(!flags.get("G1", 4));
        assert!(!flags.get("G2", 3));
        flags.set("G1", 3, false);
        assert!(!flags.get("G1", 3));
    }

    #[test]
    fn resref_lookups_use_registered_guid() {
        let plot = Plot {
            entries: vec![PlotEntry {
                resref: "Arl_Test".into(),
                guid: "ABC".into(),
                ..Default::default()
            }],
        };
        let mut flags = PlotFlags::default();
        assert_eq!(flags.get_by_resref("arl_test", 1), None);
        assert!(!flags.set_by_resref("arl_test", 1, true));
        flags.register(&plot);
        assert_eq!(flags.guid("ARL_TEST"), Some("ABC"));
        assert!(flags.set_by_resref("arl_test", 1, true));
        assert_eq!(flags.get_by_resref("Arl_Test", 1), Some(true));
        assert!(flags.get("ABC", 1));
    }

    #[test]
    fn flag_use_needs_guid_and_nonnegative_flag() {
        let mut cond = PlotCond {
            guid: "G".into(),
            flag: -1,
            test: 255,
            ..Default::default()
        };
        assert_eq!(cond.flag_use(), None);
        cond.flag = 2;
        assert_eq!(cond.flag_use(), Some(("G", 2, true)));
        cond.test = 0;
        assert_eq!(cond.flag_use(), Some(("G", 2, false)));
        cond.guid.clear();
        assert_eq!(cond.flag_use(), None);
    }

    fn journal_flag(id: i64, text: &str, ends_plot: bool) -> PlotFlag {
        PlotFlag {
            id,
            journal: TalkText {
                strref: 0,
                text: text.into(),
            },
            ends_plot,
            ..Default::default()
        }
    }

    #[test]
    fn a_blank_localized_step_keeps_the_previous_journal_reference() {
        let step = |id, strref| PlotFlag {
            id,
            journal: TalkText {
                strref,
                text: String::new(),
            },
            ..Default::default()
        };
        let plots = [Plot {
            entries: vec![PlotEntry {
                resref: "bhm000pt_tranquility".into(),
                guid: "CIRCLE".into(),
                parent_plot: "mage_plot_group".into(),
                flags: vec![step(12, 38978), step(14, 39055)],
                ..Default::default()
            }],
        }];
        let mut flags = PlotFlags::default();
        flags.set("CIRCLE", 14, true);
        let readable = |id| id != 39055;
        assert!(journal_quests_with_text(&plots, &flags, readable).is_empty());
        flags.set("CIRCLE", 12, true);
        flags.select_journal_step("CIRCLE", 12);
        let quests = journal_quests_with_text(&plots, &flags, readable);
        assert_eq!(quests[0].description_strref, 38978);
        assert!(flags.get("CIRCLE", 14));
    }

    #[test]
    fn journal_lists_plots_with_a_journal_flag_set_and_marks_the_ended_ones() {
        let quest = |resref: &str, guid: &str, flags: Vec<PlotFlag>| PlotEntry {
            resref: resref.into(),
            guid: guid.into(),
            parent_plot: "plt_group".into(),
            name: TalkText {
                strref: 1,
                text: format!("{resref} title"),
            },
            flags,
            ..Default::default()
        };
        let plots = vec![Plot {
            entries: vec![
                quest(
                    "plt_a",
                    "GA",
                    vec![
                        journal_flag(1, "first step", false),
                        journal_flag(2, "second step", false),
                    ],
                ),
                quest(
                    "plt_b",
                    "GB",
                    vec![
                        journal_flag(1, "done", true),
                        journal_flag(2, "earlier update", false),
                    ],
                ),
                // No flag set: not in the journal
                quest("plt_c", "GC", vec![journal_flag(1, "never", false)]),
            ],
        }];
        let mut flags = PlotFlags::default();
        flags.register(&plots[0]);
        flags.set("GA", 1, true);
        flags.set("GA", 2, true);
        flags.set("GB", 1, true);
        flags.set("GB", 2, true);
        let quests = journal_quests(&plots, &flags);
        assert_eq!(quests.len(), 2);
        assert_eq!(quests[0].resref, "plt_a");
        assert_eq!(quests[0].name, "plt_a title");
        assert_eq!(quests[0].description, "second step", "the latest step wins");
        assert!(!quests[0].completed);
        assert!(quests[1].completed);
        assert_eq!(quests[1].description, "done");
        flags.select_journal_step("GA", 1);
        assert_eq!(journal_quests(&plots, &flags)[0].description, "first step");
    }

    #[test]
    fn codex_entries_are_not_quests() {
        assert!(is_codex("cod_aow_hint3_ph"));
        assert!(is_codex("COD_x"));
        assert!(!is_codex("plt_tut_journal"));
        assert!(!is_codex("co"));
        let plots = vec![Plot {
            entries: vec![PlotEntry {
                resref: "cod_entry".into(),
                guid: "GC".into(),
                flags: vec![journal_flag(0, "lore", false)],
                ..Default::default()
            }],
        }];
        let mut flags = PlotFlags::default();
        flags.set("GC", 0, true);
        assert!(journal_quests(&plots, &flags).is_empty());
    }

    #[test]
    fn codex_entries_unlock_by_their_flags_and_are_grouped_by_plot_type() {
        let entry = |resref: &str, guid: &str, plot_type: i64, flags: Vec<PlotFlag>| PlotEntry {
            resref: resref.into(),
            guid: guid.into(),
            entry_type: plot_type,
            flags,
            ..Default::default()
        };
        let plots = vec![Plot {
            entries: vec![
                entry(
                    "cod_lore",
                    "GL",
                    7,
                    vec![
                        journal_flag(1, "first lore", false),
                        journal_flag(2, "more lore", false),
                    ],
                ),
                entry(
                    "cod_locked",
                    "GK",
                    7,
                    vec![journal_flag(1, "hidden", false)],
                ),
                // A quest is not a codex entry
                entry("plt_quest", "GQ", 1, vec![journal_flag(1, "a step", false)]),
            ],
        }];
        let mut flags = PlotFlags::default();
        flags.set("GL", 1, true);
        flags.set("GL", 2, true);
        flags.set("GQ", 1, true);
        // The `plottypes` label of "Codex - Characters" is 296636; type 1 ("Plot") has none
        let label = |t: i64| if t == 7 { 296636 } else { 0 };
        let codex = codex_entries(&plots, &flags, label);
        assert_eq!(codex.len(), 2);
        assert_eq!(codex[0].resref, "cod_lore");
        assert_eq!(
            codex[0].text, "more lore",
            "the latest flag set is the text"
        );
        assert_eq!(codex[0].group, 7);
        assert_eq!(codex[0].group_name_strref, 296636);
        assert!(!codex[0].locked);
        assert!(codex[1].locked && codex[1].text.is_empty());
        // Without a talk table, the title is the resref and an unlocked text stays empty
        let mut lore = codex[0].clone();
        lore.resolve(|_| None);
        assert_eq!(lore.name, "cod_lore");
        assert_eq!(
            lore.group_name, "",
            "a group title with no talk text stays empty"
        );
        assert_eq!(lore.text, "more lore", "text already known is kept");
        let talk = |strref: u32| (strref == 296636).then(|| "Codex - Characters".to_string());
        lore.resolve(talk);
        assert_eq!(lore.group_name, "Codex - Characters");
        let mut silent = CodexEntry {
            resref: "cod_silent".into(),
            locked: false,
            text_strref: 9,
            ..Default::default()
        };
        silent.resolve(|_| None);
        assert_eq!(silent.name, "cod_silent");
        assert!(
            silent.text.is_empty(),
            "a strref with no text is shown as empty"
        );
    }

    /// Plot XP is paid at half: the plot script (`sys_rewards_h:RewardDistibuteByPlotFlag`, 0x10CC in `bdnpt_main`,
    /// pass 647) multiplies the `rewards` row's XP by 0.5 and `RewardXPParty` mode 2 pays that to each member whole
    /// (no split). The real saves agree: in each of these slots (hero XP from the saves' PLAYERCHAR, the same pairs
    /// as `the_install_levels_match_the_real_saves`) the `rewards` XP of the set flags would exceed what the hero
    /// holds if it were paid whole, and half of it leaves room for the kills. Needs DAO_PATH and the sample saves.
    #[test]
    #[ignore = "needs DAO_PATH and the real saves"]
    fn the_real_saves_hold_half_of_the_plot_reward_xp() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let saves = std::env::var_os("DAO_SAVES")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(std::env::var_os("HOME").expect("HOME"))
                    .join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
            });
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut registry = crate::script::funcs_m2da::TwoDaRegistry::for_names(&names);
        let rewards = registry.merged(&rm, "rewards").expect("rewards");
        // (plot GUID, flag) -> the reward row's XP.
        let mut xp_of: HashMap<(String, i64), i64> = HashMap::default();
        let ty = aurora::filetype::from_extension("plo").unwrap();
        for (name, _) in names.iter().filter(|(_, t)| *t == ty) {
            let plot = Plot::parse(&rm.get(name, ty).unwrap()).unwrap();
            for entry in &plot.entries {
                for flag in entry.flags.iter().filter(|f| f.reward > 0) {
                    if let Some(row) = rewards.find_row("ID", &flag.reward.to_string()) {
                        xp_of.insert((entry.guid.clone(), flag.id), i64::from(row.int("XP")));
                    }
                }
            }
        }
        let mut compared = 0;
        for (slot, hero_xp) in [
            (2, 12172_i64),
            (3, 15172),
            (5, 40049),
            (6, 68395),
            (7, 51359),
        ] {
            let bytes = std::fs::read(saves.join(format!("Slot_{slot}")).join("savegame.das"));
            let Ok(bytes) = bytes else {
                eprintln!("no Slot_{slot}, skipped");
                continue;
            };
            let restore =
                crate::save_session::restore_from_tree(&crate::das::parse(&bytes).unwrap())
                    .unwrap();
            let whole: i64 = restore
                .plots
                .iter()
                .flat_map(|(guid, bits)| bits.iter().map(move |b| (guid.clone(), *b)))
                .filter_map(|key| xp_of.get(&key))
                .sum();
            eprintln!(
                "Slot_{slot}: set flags' reward XP {whole}, half {}, hero XP {hero_xp}",
                whole / 2
            );
            assert!(
                whole / 2 < hero_xp,
                "Slot_{slot}: half the plot XP fits in the hero's XP"
            );
            compared += 1;
            if slot == 2 {
                // 12950 > 12172, and the hero's XP also holds the kills: paid whole it could not have fit.
                assert!(
                    whole > hero_xp,
                    "Slot_2: the whole plot XP exceeds the hero's"
                );
            }
        }
        assert!(compared >= 2, "two saves compared");
    }

    /// Pass 667 (saves): the journal the port derives from the plot flags (`journal_quests`) against the lists the
    /// original wrote into the same saves (`SavegameJournalActiveList` and `CompleteList`, by resref). Prints the
    /// numbers. Asserts what the eight slots agree on: the lists hold no plot without a parent (`journal_quests` skips
    /// them) and nothing the port does not derive but a codex entry. Not equal: the port derives 30 to 40 quests with a
    /// parent that the lists do not hold (`genpt_alistair_main`, chanter-board quests not accepted, ...), so the lists
    /// are not written from the derivation yet.
    #[test]
    #[ignore = "needs DAO_PATH and the real saves"]
    fn the_real_saves_journal_lists_against_the_derived_journal() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let saves = std::path::PathBuf::from(std::env::var_os("HOME").expect("HOME"))
            .join(".cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves");
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let ty = aurora::filetype::from_extension("plo").unwrap();
        let plots: Vec<Plot> = names
            .iter()
            .filter(|(_, t)| *t == ty)
            .filter_map(|(name, _)| Plot::parse(&rm.get(name, ty).unwrap()).ok())
            .collect();
        for slot in [1, 2, 3, 5, 7, 10, 12, 14] {
            let Ok(bytes) = std::fs::read(saves.join(format!("Slot_{slot}")).join("savegame.das"))
            else {
                continue;
            };
            let tree = crate::das::parse(&bytes).unwrap();
            let restore = crate::save_session::restore_from_tree(&tree).unwrap();
            let mut flags = PlotFlags::default();
            for (guid, bits) in &restore.plots {
                for b in bits {
                    flags.set(guid, *b, true);
                }
            }
            let derived = journal_quests(&plots, &flags);
            use aurora::gff4_write::Value;
            let campaign = match tree.get(16000) {
                Some(Value::Struct(c)) => c,
                _ => panic!("no campaign"),
            };
            let journal = match campaign.get(16504) {
                Some(Value::Struct(j)) => j,
                _ => panic!("no journal"),
            };
            let list = |label: u32| -> Vec<(String, i64, String, String)> {
                let Some(Value::List(_, items)) = journal.get(label) else {
                    return Vec::new();
                };
                items
                    .iter()
                    .filter_map(|v| match v {
                        Value::Struct(r) => {
                            let s = |l| match r.get(l) {
                                Some(Value::String(s)) => s.clone(),
                                _ => String::new(),
                            };
                            let done = match r.get(16523) {
                                Some(Value::Uint8(d)) => i64::from(*d),
                                _ => -1,
                            };
                            Some((s(16510), done, s(16509), s(16524)))
                        }
                        _ => None,
                    })
                    .collect()
            };
            let (active, complete, orphan) = (list(16505), list(16506), list(16522));
            // The area tag (16512) against the shown step flag's area (`area_location_tag`), over the quests in both
            let areas: std::collections::BTreeMap<String, String> = [16505, 16506]
                .into_iter()
                .filter_map(|label| match journal.get(label) {
                    Some(Value::List(_, items)) => Some(items),
                    _ => None,
                })
                .flatten()
                .filter_map(|v| match v {
                    Value::Struct(r) => match (r.get(16510), r.get(16512)) {
                        (Some(Value::String(a)), Some(Value::String(b))) => {
                            Some((a.clone(), b.clone()))
                        }
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            let (mut same_area, mut other_area) = (0, Vec::new());
            for q in &derived {
                if let Some(saved_area) = areas.get(&q.resref) {
                    if *saved_area == q.area_tag {
                        same_area += 1;
                    } else {
                        other_area.push(format!(
                            "{}: saved {saved_area:?} derived {:?}",
                            q.resref, q.area_tag
                        ));
                    }
                }
            }
            eprintln!(
                "  area tag equal {same_area}, different {} {:?}",
                other_area.len(),
                &other_area[..other_area.len().min(5)]
            );
            let saved: BTreeSet<&str> = active
                .iter()
                .chain(&complete)
                .map(|e| e.0.as_str())
                .collect();
            let derived_set: BTreeSet<&str> = derived.iter().map(|q| q.resref.as_str()).collect();
            let only_saved: Vec<_> = saved.difference(&derived_set).collect();
            let only_derived: Vec<_> = derived_set.difference(&saved).collect();
            eprintln!(
                "Slot_{slot}: saved active {} complete {} orphan {}; derived {} (completed {}); only in save {}, only derived {}",
                active.len(),
                complete.len(),
                orphan.len(),
                derived.len(),
                derived.iter().filter(|q| q.completed).count(),
                only_saved.len(),
                only_derived.len()
            );
            assert!(
                only_saved.iter().all(|r| is_codex(r)),
                "Slot_{slot}: every quest the save lists is derived (codex entries aside): {only_saved:?}"
            );
            let parentless_in_save = derived
                .iter()
                .filter(|q| q.parent.is_empty() && saved.contains(q.resref.as_str()))
                .count();
            let parented_missing: Vec<&str> = derived
                .iter()
                .filter(|q| !q.parent.is_empty() && !saved.contains(q.resref.as_str()))
                .map(|q| q.resref.as_str())
                .collect();
            eprintln!(
                "  with a parent but not in the lists: {} {:?}",
                parented_missing.len(),
                &parented_missing[..parented_missing.len().min(14)]
            );
            assert_eq!(
                parentless_in_save, 0,
                "Slot_{slot}: the lists hold no plot without a parent"
            );
            let wrong_done = derived
                .iter()
                .filter(|q| {
                    active.iter().any(|e| e.0 == q.resref) && q.completed
                        || complete.iter().any(|e| e.0 == q.resref && e.1 == 1) && !q.completed
                })
                .map(|q| q.resref.as_str())
                .collect::<Vec<_>>();
            eprintln!(
                "  completion disagrees: {} {:?}",
                wrong_done.len(),
                &wrong_done[..wrong_done.len().min(8)]
            );
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_has_codex_entries() {
        let mut plots = Vec::new();
        let Some(_) = install::each_resource("plo", |_, data| {
            if let Ok(plot) = data.and_then(|d| Plot::parse(&d)) {
                plots.push(plot);
            }
        }) else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let mut flags = PlotFlags::default();
        for plot in &plots {
            flags.register(plot);
        }
        let codex = codex_entries(&plots, &flags, |_| 0);
        println!(
            "codex entries: {} (all locked on a fresh install)",
            codex.len()
        );
        assert!(
            codex.len() > 50,
            "the install has a codex of some hundreds of entries"
        );
        assert!(
            codex.iter().all(|c| c.locked),
            "no flag is set on a fresh install"
        );
        // The size of each type's list: the screen lists up to `MAX_ENTRIES` of one, so none may be cut
        let mut sizes = std::collections::BTreeMap::<i64, usize>::new();
        for entry in &codex {
            *sizes.entry(entry.group).or_default() += 1;
        }
        println!("codex entries per plot type: {sizes:?}");
        for entry in codex.iter().filter(|c| c.group == 1) {
            println!(
                "type 1: {} (name strref {})",
                entry.resref, entry.name_strref
            );
        }
        let biggest = sizes.values().copied().max().unwrap_or(0);
        assert!(
            biggest <= crate::screens_backend::codex::MAX_ENTRIES,
            "a type has {biggest} entries, the codex list is cut"
        );
    }

    #[test]
    fn journal_falls_back_to_the_resref_without_a_title() {
        let plots = vec![Plot {
            entries: vec![PlotEntry {
                resref: "plt_untitled".into(),
                guid: "GU".into(),
                parent_plot: "plt_group".into(),
                flags: vec![journal_flag(0, "step", false)],
                ..Default::default()
            }],
        }];
        let mut flags = PlotFlags::default();
        flags.set("GU", 0, true);
        let mut quests = journal_quests(&plots, &flags);
        quests[0].resolve(|_| None);
        assert_eq!(quests[0].name, "plt_untitled");
    }

    #[test]
    fn journal_text_is_resolved_from_the_talk_table_by_reference() {
        let plots = vec![Plot {
            entries: vec![PlotEntry {
                resref: "plt_talk".into(),
                guid: "GT".into(),
                parent_plot: "plt_group".into(),
                name: TalkText {
                    strref: 7,
                    text: String::new(),
                },
                flags: vec![PlotFlag {
                    id: 0,
                    journal: TalkText {
                        strref: 9,
                        text: String::new(),
                    },
                    ..Default::default()
                }],
                ..Default::default()
            }],
        }];
        let mut flags = PlotFlags::default();
        flags.set("GT", 0, true);
        let mut quests = journal_quests(&plots, &flags);
        let table = |id: u32| match id {
            7 => Some("The Title".to_string()),
            9 => Some("The step".to_string()),
            _ => None,
        };
        quests[0].resolve(table);
        assert_eq!(quests[0].name, "The Title");
        assert_eq!(quests[0].description, "The step");
    }

    /// A step whose talk-table entry is null (Urn's KOLGRIM_KILLED, 62652) shows the latest earlier step with text.
    #[test]
    fn a_step_with_no_text_shows_the_latest_earlier_step() {
        let flag = |id, strref| PlotFlag {
            id,
            journal: TalkText {
                strref,
                text: String::new(),
            },
            ..Default::default()
        };
        let plots = vec![Plot {
            entries: vec![PlotEntry {
                resref: "plt_urn".into(),
                guid: "GU".into(),
                parent_plot: "plt_group".into(),
                flags: vec![flag(0, 1), flag(1, 2), flag(5, 3)],
                ..Default::default()
            }],
        }];
        let mut flags = PlotFlags::default();
        for id in [0, 1, 5] {
            flags.set("GU", id, true);
        }
        let mut quests = journal_quests(&plots, &flags);
        quests[0].resolve(|strref| Some(["", "first", "second", ""][strref as usize].to_string()));
        assert_eq!(quests[0].description, "second");
    }

    /// The install's Urn plot (`plt_urn200pt_cult`): its `KOLGRIM_KILLED` step (strref 62652) has no text, and with
    /// `KOLGRIM_OFFER_TO_TAINT_ASHES_ACCEPTED` (62649) set before it the journal shows that earlier step's text (needs DAO_PATH).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_urns_blank_step_falls_back_to_the_earlier_step_on_the_install() {
        let mut plots = Vec::new();
        let Some(_) = install::each_resource("plo", |name, data| {
            if name.ends_with("urn200pt_cult") {
                plots.push(Plot::parse(&data.expect("the Urn plot")).expect("the Urn plot parses"));
            }
        }) else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let entry = plots
            .iter()
            .flat_map(|plot| &plot.entries)
            .find(|e| e.resref == "urn200pt_cult")
            .expect("the Urn entry");
        let mut flags = PlotFlags::default();
        flags.set(&entry.guid, 3, true);
        flags.set(&entry.guid, 5, true);
        let mut quests = journal_quests(&plots, &flags);
        let quest = quests
            .iter_mut()
            .find(|q| q.resref == "urn200pt_cult")
            .expect("the Urn quest");
        assert_eq!(
            quest.description_strref, 62652,
            "the latest flag is KOLGRIM_KILLED"
        );
        assert_eq!(
            quest.earlier_strrefs,
            vec![62649],
            "KOLGRIM_OFFER_TO_TAINT_ASHES_ACCEPTED is the earlier step"
        );
        // The install's talk table has no text at 62652 (checked with `tools tlk`), and 62649 has text
        quest.resolve(|strref| match strref {
            62649 => Some("the earlier step".to_string()),
            _ => Some(String::new()),
        });
        assert_eq!(quest.description, "the earlier step");
    }

    /// How many journal flags of the install's quests have text through the layered talk table. The blank step text is
    /// the install's data (pass 646): the V0.2 tables have no duplicate row that carries the text, and most flag rows
    /// (6290 of 8461) are empty strings, while 287 of the 356 titled plots have some step text.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_journal_flags_with_blank_text() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            return;
        };
        let (rm, names) =
            aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).expect("index");
        let table = crate::guibackend::load_talk_table(&rm).expect("talk");
        let ty = aurora::filetype::from_extension("plo").unwrap();
        let (mut total, mut blank, mut missing) = (0, 0, 0);

        let mut samples = Vec::new();
        for (name, _) in names.iter().filter(|(_, t)| *t == ty) {
            let Ok(plot) = Plot::parse(&rm.get(name, ty).unwrap()) else {
                continue;
            };
            for entry in plot.entries.iter().filter(|e| !is_codex(&e.resref)) {
                for flag in &entry.flags {
                    if flag.journal.strref == 0 {
                        continue;
                    }
                    total += 1;
                    match table.text(flag.journal.strref) {
                        Some(t) if !t.is_empty() => {}
                        Some(_) => {
                            blank += 1;
                            if samples.len() < 12 {
                                samples.push(format!(
                                    "{} {} strref {}",
                                    entry.resref, flag.id, flag.journal.strref
                                ));
                            }
                        }
                        None => {
                            missing += 1;
                            if missing % 100 == 1 {
                                println!(
                                    "no entry: {} {} strref {}",
                                    entry.resref, flag.id, flag.journal.strref
                                );
                            }
                        }
                    }
                }
            }
        }
        // The quests: plots with a title in the talk table, and how many of them have any flag with text
        let (mut quests, mut with_text, mut none) = (0, 0, Vec::new());
        for (name, _) in names.iter().filter(|(_, t)| *t == ty) {
            let Ok(plot) = Plot::parse(&rm.get(name, ty).unwrap()) else {
                continue;
            };
            for entry in plot.entries.iter().filter(|e| !is_codex(&e.resref)) {
                let titled = table.text(entry.name.strref).is_some_and(|t| !t.is_empty());
                if !titled {
                    continue;
                }
                quests += 1;
                let any = entry.flags.iter().any(|f| {
                    f.journal.strref != 0
                        && table.text(f.journal.strref).is_some_and(|t| !t.is_empty())
                });
                if any {
                    with_text += 1;
                } else if none.len() < 15 {
                    none.push(entry.resref.clone());
                }
            }
        }
        println!("titled plots: {quests}, with some step text: {with_text}; without any: {none:?}");
        println!("journal flags with a strref: {total}, blank in the table: {blank}, no entry: {missing}");
        println!("{samples:#?}");
        assert!(
            with_text * 100 >= quests * 75,
            "most titled plots have a step with text: {with_text} of {quests}"
        );
    }

    /// The plot GUIDs of the install's `.plo` files, against the 898 GUIDs of a real save's plot
    /// store (`DAO_SAVES`/Slot_2). Prints the raw forms and the match count.
    #[test]
    #[ignore = "needs DAO_PATH and a real save (DAO_SAVES)"]
    fn save_plot_guids_match_the_plo_guids() {
        use aurora::gff4_write::Value;
        let mut plo: crate::det::HashMap<String, String> = Default::default();
        install::each_resource("plo", |name, data| {
            if let Ok(plot) = data.and_then(|d| Plot::parse(&d)) {
                for entry in &plot.entries {
                    plo.insert(entry.guid.clone(), name.to_string());
                }
            }
        });
        let saves = std::env::var("DAO_SAVES").unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_default();
            format!("{home}/.cache/origins_engine-helpers/sample_saves/dao/Characters/Hero/Saves")
        });
        let bytes = std::fs::read(format!("{saves}/Slot_2/savegame.das")).expect("Slot_2");
        let root = crate::das::parse(&bytes).unwrap();
        let Some(Value::Struct(party)) = root.get(16003) else {
            panic!()
        };
        let Some(Value::Struct(manager)) = party.get(16400) else {
            panic!()
        };
        let Some(Value::List(_, plots)) = manager.get(16401) else {
            panic!()
        };
        let mut matched = 0;
        let mut unmatched = Vec::new();
        for item in plots {
            let Value::Struct(p) = item else { continue };
            let Some(Value::String(guid)) = p.get(16402) else {
                continue;
            };
            if plo.contains_key(guid) {
                matched += 1;
            } else {
                unmatched.push(guid.clone());
            }
        }
        println!(
            "PLO files with a GUID: {}; save plots: {}; matched exactly: {matched}",
            plo.len(),
            plots.len()
        );
        println!(
            "sample .plo GUIDs: {:?}",
            plo.iter().take(3).collect::<Vec<_>>()
        );
        println!(
            "sample unmatched save GUIDs: {:?}",
            unmatched.iter().take(3).collect::<Vec<_>>()
        );
        // Named plots with flags set in the save (the plot file names), for a sanity check
        for item in plots {
            let Value::Struct(p) = item else { continue };
            let Some(Value::String(guid)) = p.get(16402) else {
                continue;
            };
            let mut bits = Vec::new();
            for (word, label) in [16403u32, 16404, 16405, 16406].into_iter().enumerate() {
                let v = match p.get(label) {
                    Some(Value::Uint32(v)) => *v,
                    _ => 0,
                };
                for bit in 0..32 {
                    if v >> bit & 1 != 0 {
                        bits.push(word * 32 + bit);
                    }
                }
            }
            if !bits.is_empty() {
                println!(
                    "SETPLOT {} {:?} {bits:?}",
                    plo.get(guid).map_or("?", |s| s.as_str()),
                    guid
                );
            }
        }
    }
}
