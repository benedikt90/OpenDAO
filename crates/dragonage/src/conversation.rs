//! Dragon Age: Origins conversations (`.dlg`, GFF4 "CONV" V0.1) and a runner that plays one.
//!
//! The field IDs are the `kGFF4Conversation*` constants of `src/aurora/gff4fields.h`. A
//! conversation is a flat list of lines. Each line names its speaker (`PLAYER` for the player's
//! replies), its text, and its children: the lines that can follow it. A line has a condition
//! (a plot flag test and a script) and an action (a plot flag change and a script). The
//! conversation starts at one of its roots, and the end of the conversation has an action too.
//!
//! The `Cut` struct of a line carries its camera shots and stage placements.
//!
//! A line's `Active` list is a list of (object tag, value): the engine activates or deactivates
//! the object with that tag when the line starts (1 activate, 3 deactivate) or ends (2 activate,
//! 4 deactivate), by the object's virtual `SetActive` (vtable +0x140, verified `FUN_007f0620`).
//! The runner reports these through [`ScriptCallbacks::set_active`].

use aurora::gff4::{Gff4, Struct};
use aurora::Result;
use thiserror::Error;

use crate::cutscene::{stage_resref, Action as CutAction, Actor, Cutscene, LineShot, CUT_RUN_TIME};
use crate::plot::{int, structs, sub, talk, text, PlotCond, PlotFlags, TalkText};

/// Whether `DAO_TALK_LOG` is set: each line a conversation enters, each condition it tests, and each plot
/// flag its actions write are printed to stderr as `[conv] ...`, with the node index. Read once.
pub fn talk_log_enabled() -> bool {
    static LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LOG.get_or_init(|| std::env::var_os("DAO_TALK_LOG").is_some())
}

const STARTING_LIST: u32 = 12000;
const LINE_LIST: u32 = 12002;
const END: u32 = 12003;
const VO_BANK: u32 = 12004;

const LINE_STAGE_NAME: u32 = 12100;
const LINE_STAGE_AT_LOCATION: u32 = 12104;
const LINE_TEXT: u32 = 12201;
const LINE_SPEAKER: u32 = 12202;
const LINE_LISTENER: u32 = 12203;
const LINE_GAME_LANGUAGE: u32 = 12204;
const LINE_ICON: u32 = 12205;
const LINE_VISIBILITY: u32 = 12206;
const LINE_AMBIENT: u32 = 12207;
const LINE_COND: u32 = 12208;
const LINE_ACTION: u32 = 12209;
const LINE_CUT_RESREF: u32 = 12210;
const LINE_CUT: u32 = 12211;
const LINE_ANIMATION: u32 = 12213;
const LINE_SKIP: u32 = 12214;
const LINE_FAST_PATH: u32 = 12215;
const LINE_NO_VO_INGAME: u32 = 12216;
const LINE_REVERT_ANIM: u32 = 12217;
const LINE_SLIDE_SHOW_TEXTURE: u32 = 12218;
const LINE_CHILDREN: u32 = 12400;
const LINE_ACTIVE: u32 = 12500;
const ACTIVE_KEY: u32 = 12102;
const ACTIVE_VALUE: u32 = 12103;

/// Struct label of a player reply line. NPC lines are `NTRY`.
const LABEL_RPLY: u32 = u32::from_be_bytes(*b"RPLY");

/// The speaker name of the player's replies.
pub const PLAYER: &str = "PLAYER";

/// Actor placements at the start of a line on a stage placed in the area.
#[derive(Debug, Clone, PartialEq)]
pub struct LineStage {
    pub name: String,
    pub actors: Vec<Actor>,
}

/// A tag a line needs to be active, from a line's `Active` list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActiveTag {
    pub key: String,
    pub value: i64,
}

/// One line of a conversation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Line {
    /// Whether the line is a player reply (struct label `RPLY`) rather than an NPC line
    /// (`NTRY`). Verified 0x7f11f0 and 0x7f1100: the engine picks a line's children by this label.
    pub is_reply: bool,
    /// Resref of the speaking creature, or `PLAYER`.
    pub speaker: String,
    pub listener: String,
    pub text: TalkText,
    /// Stage the line belongs to. Empty for the default stage.
    pub stage_name: String,
    pub stage_at_location: i64,
    pub game_language: i64,
    pub icon: i64,
    /// 0 always offered, 1 offered once per conversation, 2 offered once per game (keyed by the
    /// text strref). Verified 0x7f05b0 (mode 1 list at conv+0x60), 0x7f0c80 (mode 2 list).
    pub visibility: i64,
    pub ambient: i64,
    pub cond: PlotCond,
    pub action: PlotCond,
    /// Resref of the voice-over or cutscene that plays with the line.
    pub cut_resref: String,
    /// Whether the line has an embedded cutscene.
    pub has_cut: bool,
    /// The shot of the line's embedded cutscene (`CUT `, not a named resource): the stage camera and depth of field
    /// of its active camera at its start. None when the line has no embedded cutscene.
    pub shot: Option<LineShot>,
    /// The shots after the first, when the cut switches cameras while the line plays (`Cutscene::line_shots`): the
    /// seconds into the line each begins at, in time order.
    pub later_shots: Vec<(f32, LineShot)>,
    /// Initial stage jumps from an unnamed embedded cut, played with the dialogue line.
    pub placed_stage: Option<LineStage>,
    /// The run time in seconds of the line's embedded cutscene (0 when it has none). The exe's update (`0x68ddd0`)
    /// answers a lone empty reply when this cut is over (`0x7cd290`), see `Play::advance_line_shots`.
    pub cut_seconds: f32,
    /// Row of anim_base requested on the speaker. Shipped files store the absent ID as UInt32 0xffffffff.
    pub animation: Option<i32>,
    pub skip: bool,
    pub fast_path: bool,
    pub no_vo_ingame: bool,
    pub revert_anim: bool,
    pub slide_show_texture: String,
    /// The line's string reference is not 0 but its string in the talk tables is empty (about 3,000 lines of
    /// Alistair's dialogue, the hub lines of the romance among them). The exe tests the resolved string's length
    /// (0x7f1a40: the text of a reply or NPC line is read, and a zero length is blank), not the reference, so such a
    /// line is blank like one with no reference. Set by [`Conversation::mark_blank`]; false when not resolved.
    pub blank_in_table: bool,
    /// Indexes into [`Conversation::nodes`] of the lines that can follow this one.
    pub children: Vec<usize>,
    pub active: Vec<ActiveTag>,
}

/// A conversation, from a `.dlg` file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Conversation {
    /// The lines. A line's `children` and `roots` index this list.
    pub nodes: Vec<Line>,
    /// The lines the conversation can start at, in order.
    pub roots: Vec<usize>,
    /// Voice-over bank the conversation's audio is in.
    pub vo_bank: String,
    /// Action run when the conversation ends.
    pub end: PlotCond,
}

impl Conversation {
    /// Mark the lines whose string reference resolves to an empty string (`is_empty_in_table` answers for a
    /// reference), so [`ConversationRunner`] treats them as blank: a reply is not offered, an NPC line with no
    /// cutscene is passed through.
    pub fn mark_blank(&mut self, mut is_empty_in_table: impl FnMut(u32) -> bool) {
        for line in &mut self.nodes {
            line.blank_in_table = line.text.text.is_empty()
                && line.text.strref != 0
                && is_empty_in_table(line.text.strref);
        }
    }

    /// Parse a `.dlg` file. Fails if a root or child index is out of range.
    pub fn parse(data: &[u8]) -> Result<Conversation> {
        let gff = Gff4::parse(data.to_vec())?;
        let top = gff.top_level();

        let mut nodes = Vec::new();
        if let Some(list) = top.get_generic(LINE_LIST)? {
            // The generic's entries are labelled by index. A null entry has no field.
            let count = list
                .fields()?
                .iter()
                .map(|f| f.label as usize + 1)
                .max()
                .unwrap_or(0);
            for index in 0..count {
                let line = match sub(&list, index as u32)? {
                    Some(s) => parse_line(&s)?,
                    None => Line::default(),
                };
                nodes.push(line);
            }
        }

        let roots: Vec<usize> = top
            .get_uint_list(STARTING_LIST)?
            .unwrap_or_default()
            .into_iter()
            .map(|v| v as usize)
            .collect();
        check_indexes(&roots, nodes.len(), "starting line")?;
        for line in &nodes {
            check_indexes(&line.children, nodes.len(), "child line")?;
        }

        Ok(Conversation {
            nodes,
            roots,
            vo_bank: text(&top, VO_BANK)?,
            end: PlotCond::from_struct(sub(&top, END)?)?,
        })
    }
}

fn check_indexes(indexes: &[usize], len: usize, what: &str) -> Result<()> {
    match indexes.iter().find(|&&i| i >= len) {
        Some(bad) => aurora::error::format_err(format!(
            "CONV: {what} index {bad} out of range ({len} lines)"
        )),
        None => Ok(()),
    }
}

fn parse_line(s: &Struct<'_>) -> Result<Line> {
    let children = s
        .get_uint_list(LINE_CHILDREN)?
        .unwrap_or_default()
        .into_iter()
        .map(|v| v as usize)
        .collect();
    let active = structs(s, LINE_ACTIVE)?
        .iter()
        .map(|a| {
            Ok(ActiveTag {
                key: text(a, ACTIVE_KEY)?,
                value: int(a, ACTIVE_VALUE)?.unwrap_or(0),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let cut = sub(s, LINE_CUT)?;
    let has_cut = match &cut {
        Some(cut) => !cut.fields()?.is_empty(),
        None => false,
    };
    // The cut's name is on its first entry (label 0), not on the line.
    let cut_resref = match &cut {
        Some(cut) => match sub(cut, 0)? {
            Some(entry) => text(&entry, LINE_CUT_RESREF)?,
            None => String::new(),
        },
        None => String::new(),
    };
    // An embedded cut has a run time (a cut that only names a resource has none, see `embedded_cutscenes`)
    let stage_name = text(s, LINE_STAGE_NAME)?;
    let stage_at_location = int(s, LINE_STAGE_AT_LOCATION)?.unwrap_or(0);
    let mut cut_seconds = 0.0;
    let mut placed_stage = None;
    let mut shots = match &cut {
        Some(cut) => match sub(cut, 0)? {
            Some(entry) if entry.field(CUT_RUN_TIME)?.is_some() => {
                let cut = Cutscene::from_struct(&entry)?;
                cut_seconds = cut.duration;
                let mut shots = cut.line_shots();
                if shots.is_empty() {
                    shots.push((0.0, cut.line_shot()));
                }
                if stage_at_location == 0 && cut_resref.is_empty() {
                    let name = if stage_name.is_empty() {
                        &cut.stage
                    } else {
                        &stage_name
                    };
                    if !name.is_empty() {
                        let actors: Vec<_> = cut
                            .actors
                            .into_iter()
                            .map(|mut actor| {
                                actor.tracks.retain(|track| {
                                    (track.start <= 0.0
                                        && track.stop > 0.0
                                        && matches!(
                                            track.action,
                                            CutAction::JumpToPlace { .. }
                                                | CutAction::Other { raw: 38, .. }
                                        )) || matches!(track.action, CutAction::Headtrack { .. })
                                });
                                actor
                            })
                            .collect();
                        if actors
                            .iter()
                            .flat_map(|actor| &actor.tracks)
                            .any(|track| matches!(track.action, CutAction::JumpToPlace { .. }))
                        {
                            placed_stage = Some(LineStage {
                                name: stage_resref(name),
                                actors,
                            });
                        }
                    }
                }
                Some(shots)
            }
            _ => None,
        },
        None => None,
    }
    .map(Vec::into_iter);
    let shot = shots.as_mut().and_then(Iterator::next).map(|(_, s)| s);
    let later_shots = shots.map(Iterator::collect).unwrap_or_default();
    Ok(Line {
        is_reply: s.label() == LABEL_RPLY,
        speaker: text(s, LINE_SPEAKER)?,
        listener: text(s, LINE_LISTENER)?,
        text: talk(s, LINE_TEXT)?,
        stage_name,
        stage_at_location,
        game_language: int(s, LINE_GAME_LANGUAGE)?.unwrap_or(0),
        icon: int(s, LINE_ICON)?.unwrap_or(0),
        visibility: int(s, LINE_VISIBILITY)?.unwrap_or(0),
        ambient: int(s, LINE_AMBIENT)?.unwrap_or(0),
        cond: PlotCond::from_struct(sub(s, LINE_COND)?)?,
        action: PlotCond::from_struct(sub(s, LINE_ACTION)?)?,
        cut_resref,
        has_cut,
        shot,
        later_shots,
        placed_stage,
        cut_seconds,
        animation: int(s, LINE_ANIMATION)?
            .map(|id| id as i32)
            .filter(|&id| id != -1),
        skip: int(s, LINE_SKIP)?.unwrap_or(0) != 0,
        fast_path: int(s, LINE_FAST_PATH)?.unwrap_or(0) != 0,
        no_vo_ingame: int(s, LINE_NO_VO_INGAME)?.unwrap_or(0) != 0,
        revert_anim: int(s, LINE_REVERT_ANIM)?.unwrap_or(0) != 0,
        slide_show_texture: text(s, LINE_SLIDE_SHOW_TEXTURE)?,
        blank_in_table: false,
        children,
        active,
    })
}

/// Script callbacks for [`ConversationRunner`]. The runner holds no game state, so the caller
/// decides what a script means.
pub trait ScriptCallbacks {
    /// Evaluate a line's condition script. The engine runs the script, and the line passes when
    /// the script ran and returned an int that is not zero (verified 0x7f0420: `FUN_00a31e70`
    /// status 1, then the return value `FUN_00a2d1b0`, of type 3, is compared with 0).
    fn condition(&mut self, script: &str, param: i64) -> bool;
    /// Run a line's action script. Called when the line is said or chosen. The return value is
    /// ignored (verified 0x7eedc0: only the run status is used).
    fn action(&mut self, script: &str, param: i64);
    /// Activate or deactivate the object with this tag: what the engine does for a line's
    /// `Active` list (see [`ActiveTag`]). The default does nothing.
    fn set_active(&mut self, _tag: &str, _active: bool) {}
    /// The game's plot flags: the store the scripts read and set (`GetPartyPlotFlag`,
    /// `SetPartyPlotFlag`). A line's flag test and flag action use it, so both see one state.
    fn plot_flags(&mut self) -> &mut PlotFlags;
    /// The value of a plot flag as the game reads it: a derived flag (index 256 and up of a plot with a
    /// script) is what its script returns. The default reads the stored bit.
    fn plot_flag(&mut self, guid: &str, flag: i64) -> bool {
        self.plot_flags().get(guid, flag)
    }
    /// A line's flag action set a flag: the plot's script is told (SET_PLOT), as for a script's
    /// `SetPartyPlotFlag` with notify. The default does nothing.
    fn plot_set(&mut self, _guid: &str, _flag: i64, _value: bool) {}
    /// An NPC line with an embedded cutscene is entered: the cutscene named by the line's `Cut` (its
    /// [`Line::cut_resref`]) starts, and the talk waits for it (the engine's dialogue starts the cut when
    /// the line is shown). Called after the line's action. The default does nothing.
    fn line_cutscene(&mut self, _line: &Line) {}
}

/// Errors from [`ConversationRunner::choose`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RunError {
    #[error("the conversation has not started or has ended")]
    NotRunning,
    #[error("line {0} is not offered here")]
    NotAvailable(usize),
}

/// The engine stops following lines after this many in a row (verified 0x7f0d6b: `cmp
/// [conv+0x90], 0x3e8` is part of every condition test).
const SKIP_LIMIT: u32 = 1000;

/// Plays a conversation: starts it at a root, offers the replies whose conditions pass, and
/// applies the actions of the lines taken. Plot flags are changed in `flags`, and scripts go
/// through `callbacks`. The runner does not depend on the world.
///
/// Flow (read from `CConversation`: enter `FUN_007f1ef0`, replies `FUN_007f1a40`, advance
/// `FUN_007f1910`):
/// * the conversation starts at the first `NTRY` (NPC) root whose condition passes (0x7f14d0);
/// * after an NPC line the replies are its `RPLY` children whose condition passes. A reply with
///   no text is not shown; when no reply with text is left, the first empty one is the only
///   option (the "continue" button);
/// * after a reply is chosen its action runs, then the conversation goes on to the first `NTRY`
///   child that passes (0x7f1100). With none, the conversation is over;
/// * an NPC line that is `Skip`, or has no text and no cutscene, is passed through: its action
///   runs and the conversation goes on at once, by the first empty reply, else the first
///   passing `NTRY` child.
///
/// Typical use: `start`, then loop over `replies` and `choose`, and call `end` when `replies` is
/// empty.
pub struct ConversationRunner<'a, C: ScriptCallbacks> {
    conv: &'a Conversation,
    callbacks: &'a mut C,
    current: Option<usize>,
    ended: bool,
    /// Lines entered by the last `start` or `choose`, in order (silent lines included).
    spoken: Vec<usize>,
    /// Silent lines passed in a row; at [`SKIP_LIMIT`] nothing passes.
    skipped: u32,
}

impl<'a, C: ScriptCallbacks> ConversationRunner<'a, C> {
    /// A runner for `conv`. Its flags are the callbacks' [`ScriptCallbacks::plot_flags`], the same
    /// store the scripts read.
    pub fn new(conv: &'a Conversation, callbacks: &'a mut C) -> Self {
        ConversationRunner {
            conv,
            callbacks,
            current: None,
            ended: false,
            spoken: Vec::new(),
            skipped: 0,
        }
    }

    /// A runner that carries on from `line`, the current line an earlier runner left. Nothing
    /// runs; the line's action already did when it was entered. The once-per-conversation list
    /// lives in the plot flags, so it carries over.
    pub fn resume(conv: &'a Conversation, callbacks: &'a mut C, line: usize) -> Self {
        ConversationRunner {
            current: Some(line),
            ..ConversationRunner::new(conv, callbacks)
        }
    }

    /// Start at the first NPC root whose condition passes. Its action runs, and its index is
    /// returned (silent lines are passed through: [`current`](Self::current) is where the
    /// conversation stands). `None` if no root is available, or the conversation has already
    /// started.
    pub fn start(&mut self) -> Option<usize> {
        self.start_preferring(&[])
    }

    /// As [`start`](Self::start), trying the roots `first` (in that order) before the conversation's own order. The exe's
    /// second start mode (`0x7f2210`, with the dialog object's line id at `+0x40` set: it starts at the root with that
    /// id) is not ported; this is its stand-in for the callers that know which roots the original starts at.
    pub fn start_preferring(&mut self, first: &[usize]) -> Option<usize> {
        if self.current.is_some() || self.ended {
            return None;
        }
        self.callbacks.plot_flags().clear_shown();
        self.spoken.clear();
        let conv = self.conv;
        let root = first
            .iter()
            .chain(&conv.roots)
            .copied()
            .find(|&r| r < conv.nodes.len() && !conv.nodes[r].is_reply && self.available(r))?;
        self.enter(root);
        self.settle();
        Some(root)
    }

    /// The current line, if the conversation is running.
    pub fn current(&self) -> Option<usize> {
        self.current
    }

    /// The lines the last `start` or `choose` entered, in order. The first is the line chosen
    /// (or the root); the rest were reached by passing on.
    pub fn spoken(&self) -> &[usize] {
        &self.spoken
    }

    /// Whether [`end`](Self::end) has run.
    pub fn is_ended(&self) -> bool {
        self.ended
    }

    /// What the player can pick now. After an NPC line these are its replies with text; when
    /// there are none, the first reply without text (the "continue" option) if one passes. After
    /// a reply, this is the first NPC line that passes (`choose` goes on to it by itself).
    pub fn replies(&mut self) -> Vec<usize> {
        let Some(current) = self.current else {
            return Vec::new();
        };
        let conv = self.conv;
        let line = &conv.nodes[current];
        if line.is_reply {
            return self.first_npc_child(current).into_iter().collect();
        }
        let (mut shown, mut first_empty) = (Vec::new(), None);
        for &child in &line.children {
            if !conv.nodes[child].is_reply || !self.available(child) {
                continue;
            }
            if is_blank(&conv.nodes[child]) {
                first_empty.get_or_insert(child);
            } else {
                shown.push(child);
            }
        }
        if shown.is_empty() {
            shown.extend(first_empty);
        } else if let Some(first) = shown.iter().position(|&i| conv.nodes[i].fast_path) {
            // The menu builder at 0x690b70 promotes the first eligible FastPath reply.
            // Conditions have already run in child order. Other replies keep their relative order.
            shown[..=first].rotate_right(1);
        }
        shown
    }

    /// Take one of the [`replies`](Self::replies): the line it names is entered, and its action
    /// runs. When it is a reply, the conversation goes on at once to the first NPC line that
    /// passes (`current` is that line, and [`spoken`](Self::spoken) lists both). Silent NPC
    /// lines are passed through.
    pub fn choose(&mut self, index: usize) -> std::result::Result<(), RunError> {
        if self.current.is_none() || self.ended {
            return Err(RunError::NotRunning);
        }
        if !self.replies().contains(&index) {
            return Err(RunError::NotAvailable(index));
        }
        self.spoken.clear();
        self.leave();
        self.enter(index);
        if self.conv.nodes[index].is_reply {
            if let Some(next) = self.first_npc_child(index) {
                self.leave();
                self.enter(next);
                self.settle();
            }
        } else {
            self.settle();
        }
        Ok(())
    }

    /// End the conversation and run the end action. Does nothing after the first call.
    pub fn end(&mut self) {
        if self.ended {
            return;
        }
        self.ended = true;
        self.leave();
        self.current = None;
        self.callbacks.plot_flags().clear_shown();
        let conv = self.conv;
        self.apply(&conv.end);
    }

    /// The first NPC child of `line` whose condition passes (0x7f1100).
    fn first_npc_child(&mut self, line: usize) -> Option<usize> {
        let conv = self.conv;
        conv.nodes[line]
            .children
            .iter()
            .copied()
            .find(|&c| !conv.nodes[c].is_reply && self.available(c))
    }

    /// Whether an NPC line is passed through: `Skip`, or no text and no cutscene (0x7f1a40).
    fn is_silent(&self, index: usize) -> bool {
        let line = &self.conv.nodes[index];
        !line.is_reply
            && (line.skip || (is_blank(line) && !line.has_cut && line.cut_resref.is_empty()))
    }

    /// Pass through silent NPC lines: by the first empty reply when there is one, else by the
    /// first NPC child.
    fn settle(&mut self) {
        while let Some(current) = self.current {
            if !self.is_silent(current) || self.skipped >= SKIP_LIMIT {
                break;
            }
            self.skipped += 1;
            let conv = self.conv;
            let empty_reply =
                conv.nodes[current].children.iter().copied().find(|&c| {
                    conv.nodes[c].is_reply && is_blank(&conv.nodes[c]) && self.available(c)
                });
            self.leave();
            let next = match empty_reply {
                Some(reply) => {
                    self.enter(reply);
                    self.leave();
                    self.first_npc_child(reply)
                }
                None => self.first_npc_child(current),
            };
            match next {
                Some(next) => self.enter(next),
                None => break,
            }
        }
        self.skipped = 0;
    }

    /// Enter a line: the start entries of its `Active` list, its `Visibility` record and its
    /// action (0x7f1ef0, 0x7f1700, 0x7f1640, 0x7f0560).
    fn enter(&mut self, index: usize) {
        self.current = Some(index);
        self.spoken.push(index);
        let conv = self.conv;
        let line = &conv.nodes[index];
        if talk_log_enabled() {
            let text = if line.text.text.is_empty() {
                format!("strref {}", line.text.strref)
            } else {
                format!("{:?}", line.text.text)
            };
            eprintln!(
                "[conv] enter node {index:#x} {} {text} children {:?} action {}:{:?}={}",
                if line.is_reply { "reply" } else { "npc" },
                line.children,
                line.action.guid,
                line.action.flag,
                line.action.test,
            );
        }
        for tag in &line.active {
            match tag.value {
                1 => self.callbacks.set_active(&tag.key, true),
                3 => self.callbacks.set_active(&tag.key, false),
                _ => {}
            }
        }
        match line.visibility {
            1 => self.callbacks.plot_flags().mark_shown(index),
            2 => self.callbacks.plot_flags().mark_heard(line.text.strref),
            _ => {}
        }
        self.apply(&line.action);
        if !line.is_reply && !line.cut_resref.is_empty() {
            self.callbacks.line_cutscene(line);
        }
    }

    /// Leave the current line: the end entries of its `Active` list (0x7f0620 mode 1).
    fn leave(&mut self) {
        let Some(current) = self.current else {
            return;
        };
        let conv = self.conv;
        for tag in &conv.nodes[current].active {
            match tag.value {
                2 => self.callbacks.set_active(&tag.key, true),
                4 => self.callbacks.set_active(&tag.key, false),
                _ => {}
            }
        }
    }

    /// Whether line `index` passes its condition (0x7f0d30). The script runs first, always; the
    /// line passes when the script passes (an empty script does), the flag has the tested value
    /// (no flag passes), a `Visibility` 1 line was not said in this conversation, and a
    /// `Visibility` 2 line was not said before in the game.
    fn available(&mut self, index: usize) -> bool {
        let conv = self.conv;
        let line = &conv.nodes[index];
        let cond = &line.cond;
        let script_ok =
            cond.script.is_empty() || self.callbacks.condition(&cond.script, cond.param);
        let flag_ok = match cond.flag_use() {
            Some((guid, flag, want)) => self.callbacks.plot_flag(guid, flag) == want,
            None => true,
        };
        let hidden = match line.visibility {
            1 => self.callbacks.plot_flags().is_shown(index),
            2 => self.callbacks.plot_flags().is_heard(line.text.strref),
            _ => false,
        };
        let pass = script_ok && flag_ok && !hidden;
        if talk_log_enabled() {
            eprintln!(
                "[conv] test node {index:#x} {} cond {}:{:?} script {:?} -> {}",
                if line.is_reply { "reply" } else { "npc" },
                cond.guid,
                cond.flag_use().map(|(_, f, w)| (f, w)),
                cond.script,
                if pass { "pass" } else { "fail" }
            );
        }
        pass
    }

    /// Run an action: the script, then the flag change (0x7eedc0).
    fn apply(&mut self, op: &PlotCond) {
        if !op.script.is_empty() {
            self.callbacks.action(&op.script, op.param);
        }
        if let Some((guid, flag, value)) = op.flag_use() {
            self.callbacks.plot_flags().set(guid, flag, value);
            if talk_log_enabled() {
                eprintln!(
                    "[conv] action set {guid} bit {flag} -> {value} (read back {} before the plot script)",
                    self.callbacks.plot_flags().get(guid, flag)
                );
            }
            self.callbacks.plot_set(guid, flag, value);
            if talk_log_enabled() {
                eprintln!(
                    "[conv] action set {guid} bit {flag}: after the plot script {}",
                    self.callbacks.plot_flags().get(guid, flag)
                );
            }
        }
    }
}

/// Whether a line has no text at all: no text of its own, and no string reference or one whose string is empty
/// ([`Line::blank_in_table`]).
fn is_blank(line: &Line) -> bool {
    line.text.text.is_empty() && (line.text.strref == 0 || line.blank_in_table)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records script calls. Conditions named in `deny` return false.
    #[derive(Default)]
    struct Recorder {
        deny: Vec<String>,
        conditions: Vec<(String, i64)>,
        actions: Vec<(String, i64)>,
        cuts: Vec<String>,
        flags: PlotFlags,
    }

    impl ScriptCallbacks for Recorder {
        fn condition(&mut self, script: &str, param: i64) -> bool {
            self.conditions.push((script.to_owned(), param));
            !self.deny.iter().any(|d| d == script)
        }

        fn action(&mut self, script: &str, param: i64) {
            self.actions.push((script.to_owned(), param));
        }

        fn line_cutscene(&mut self, line: &Line) {
            self.cuts.push(line.cut_resref.clone());
        }

        fn plot_flags(&mut self) -> &mut PlotFlags {
            &mut self.flags
        }
    }

    fn line(speaker: &str, text: &str, children: &[usize]) -> Line {
        Line {
            is_reply: speaker == PLAYER,
            speaker: speaker.into(),
            text: TalkText {
                strref: 0,
                text: text.into(),
            },
            skip: false,
            children: children.to_vec(),
            ..Default::default()
        }
    }

    fn flag(guid: &str, flag: i64, test: i64) -> PlotCond {
        PlotCond {
            guid: guid.into(),
            flag,
            test,
            ..Default::default()
        }
    }

    /// Alistair says hello. The player may ask about the plot (needs flag 3 set), or refuse,
    /// which sets flag 4. Asking gets a reply that runs a script. The end sets flag 5.
    fn sample() -> Conversation {
        let mut nodes = vec![
            line("alistair", "Hello.", &[1, 2]),
            line(PLAYER, "Tell me more.", &[3]),
            line(PLAYER, "No thanks.", &[]),
            line("alistair", "Gladly.", &[]),
        ];
        nodes[1].cond = flag("G", 3, 255);
        nodes[2].action = flag("G", 4, 255);
        nodes[3].action = PlotCond {
            script: "give_item".into(),
            param: 7,
            flag: -1,
            ..Default::default()
        };
        Conversation {
            nodes,
            roots: vec![0],
            vo_bank: String::new(),
            end: flag("G", 5, 255),
        }
    }

    #[test]
    fn start_runs_root_and_offers_only_passing_replies() {
        let conv = sample();
        let mut cb = Recorder::default();
        let mut run = ConversationRunner::new(&conv, &mut cb);
        assert_eq!(run.replies(), Vec::<usize>::new());
        assert_eq!(run.start(), Some(0));
        assert_eq!(run.current(), Some(0));
        assert_eq!(run.replies(), vec![2]);
        assert_eq!(run.start(), None);
    }

    /// `start_preferring` takes a named root first when it passes, and falls back to the conversation's own order when
    /// it does not (or when the index is not a root's line).
    #[test]
    fn start_preferring_tries_the_named_roots_first() {
        let mut conv = sample();
        conv.nodes.push(line("alistair", "Another start.", &[]));
        conv.nodes[4].cond = flag("G", 7, 255);
        conv.roots = vec![0, 4];
        let mut cb = Recorder::default();
        assert_eq!(
            ConversationRunner::new(&conv, &mut cb).start_preferring(&[4]),
            Some(0),
            "its condition fails: the own order"
        );
        let mut cb = Recorder::default();
        cb.flags.set("G", 7, true);
        assert_eq!(
            ConversationRunner::new(&conv, &mut cb).start_preferring(&[4]),
            Some(4)
        );
        let mut cb = Recorder::default();
        assert_eq!(
            ConversationRunner::new(&conv, &mut cb).start_preferring(&[99, 1]),
            Some(0),
            "a line out of range and a reply are skipped"
        );
    }

    #[test]
    fn plot_flag_condition_unlocks_reply() {
        let conv = sample();
        let mut cb = Recorder::default();
        cb.flags.set("G", 3, true);
        let mut run = ConversationRunner::new(&conv, &mut cb);
        run.start();
        assert_eq!(run.replies(), vec![1, 2]);
    }

    #[test]
    fn clear_flag_test_requires_flag_clear() {
        let mut conv = sample();
        conv.nodes[1].cond = flag("G", 3, 0);
        let mut cb = Recorder::default();
        {
            let mut run = ConversationRunner::new(&conv, &mut cb);
            run.start();
            assert_eq!(run.replies(), vec![1, 2]);
        }
        cb.flags.set("G", 3, true);
        let mut run = ConversationRunner::new(&conv, &mut cb);
        run.start();
        assert_eq!(run.replies(), vec![2]);
    }

    /// The Human Noble mother's downstairs line ends in an empty reply (the "continue") whose action sets
    /// the plot bit that the bedroom door tests. Choosing that continue must run the action and leave
    /// nothing else to offer.
    #[test]
    fn an_empty_reply_that_continues_runs_its_flag_action() {
        let mut conv = Conversation {
            nodes: vec![
                line("mother", "You can go to the kitchen.", &[1]),
                line(PLAYER, "", &[]),
            ],
            roots: vec![0],
            vo_bank: String::new(),
            end: PlotCond::default(),
        };
        conv.nodes[1].action = flag("M", 2, 255);
        let mut cb = Recorder::default();
        {
            let mut run = ConversationRunner::new(&conv, &mut cb);
            run.start();
            assert_eq!(run.replies(), vec![1]);
            run.choose(1).unwrap();
            assert!(run.replies().is_empty());
        }
        assert!(cb.flags.get("M", 2));
    }

    /// Teagan's line at the mill: an NPC line whose only reply is empty, then the NPC's next line. The empty reply is
    /// the one reply offered, taking it goes on to that line, which has no reply (the talk is over).
    #[test]
    fn a_lone_empty_reply_is_the_offered_reply_and_taking_it_goes_on() {
        let conv = Conversation {
            nodes: vec![
                line("teagan", "Isolde, can you excuse us?", &[1]),
                line(PLAYER, "", &[2]),
                line("isolde", "Of course.", &[]),
            ],
            roots: vec![0],
            vo_bank: String::new(),
            end: PlotCond::default(),
        };
        let mut cb = Recorder::default();
        let mut run = ConversationRunner::new(&conv, &mut cb);
        run.start();
        assert_eq!(run.replies(), vec![1]);
        run.choose(1).unwrap();
        assert!(run.replies().is_empty());
    }

    /// Alistair's romance hub (`alistair_main` 683 -> 2328): lines that have a string reference whose string is
    /// empty in the talk table. The exe takes the resolved string, so the root NPC line is passed through (no text,
    /// no cutscene), and a reply with an empty string is not offered next to one with text. Before, only a
    /// reference of 0 counted as blank: the talk opened on an empty line and an empty menu button.
    #[test]
    fn a_line_whose_string_is_empty_in_the_table_is_blank() {
        let with_ref = |speaker: &str, strref: u32, children: &[usize]| {
            let mut l = line(speaker, "", children);
            l.text.strref = strref;
            l
        };
        let conv = Conversation {
            nodes: vec![
                with_ref("alistair", 95627, &[1]),
                with_ref(PLAYER, 96588, &[2]),
                with_ref("alistair", 95800, &[3, 4]),
                with_ref(PLAYER, 96596, &[]),
                with_ref(PLAYER, 192918, &[]),
            ],
            roots: vec![0],
            vo_bank: String::new(),
            end: PlotCond::default(),
        };
        let empty = |strref: u32| matches!(strref, 95627 | 96588 | 96596);
        let mut unresolved = conv.clone();
        let mut cb = Recorder::default();
        {
            let mut run = ConversationRunner::new(&unresolved, &mut cb);
            run.start();
            assert_eq!(run.current(), Some(0), "nothing is blank without the table");
        }
        unresolved.mark_blank(empty);
        let mut cb = Recorder::default();
        let mut run = ConversationRunner::new(&unresolved, &mut cb);
        run.start();
        assert_eq!(run.current(), Some(2));
        assert_eq!(run.replies(), vec![4]);
    }

    /// An NPC line with no reply at all offers nothing: the runner has no choice to make, and the talk ends there
    /// (the screen's continue button passes the line on).
    #[test]
    fn an_npc_line_without_replies_offers_nothing() {
        let conv = Conversation {
            nodes: vec![line("guard", "Move along.", &[])],
            roots: vec![0],
            vo_bank: String::new(),
            end: PlotCond::default(),
        };
        let mut cb = Recorder::default();
        let mut run = ConversationRunner::new(&conv, &mut cb);
        run.start();
        assert!(run.replies().is_empty());
    }

    #[test]
    fn choose_applies_action_and_end_sets_flag() {
        let conv = sample();
        let mut cb = Recorder::default();
        {
            let mut run = ConversationRunner::new(&conv, &mut cb);
            run.start();
            assert_eq!(run.choose(1), Err(RunError::NotAvailable(1)));
            run.choose(2).unwrap();
            assert_eq!(run.current(), Some(2));
            assert!(run.replies().is_empty());
            run.end();
            assert!(run.is_ended());
            run.end();
        }
        assert!(cb.flags.get("G", 4));
        assert!(cb.flags.get("G", 5));
        assert!(cb.actions.is_empty());
    }

    #[test]
    fn choose_before_start_fails() {
        let conv = sample();
        let mut cb = Recorder::default();
        let mut run = ConversationRunner::new(&conv, &mut cb);
        assert_eq!(run.choose(2), Err(RunError::NotRunning));
    }

    #[test]
    fn script_action_runs_with_parameter() {
        let mut conv = sample();
        // Reply 3 gives the item; it follows the NPC line like replies 1 and 2.
        conv.nodes[3] = line(PLAYER, "Take this.", &[]);
        conv.nodes[3].action = PlotCond {
            script: "give_item".into(),
            param: 7,
            flag: -1,
            ..Default::default()
        };
        conv.nodes[0].children = vec![1, 2, 3];
        let mut cb = Recorder::default();
        cb.flags.set("G", 3, true);
        {
            let mut run = ConversationRunner::new(&conv, &mut cb);
            run.start();
            run.choose(3).unwrap();
        }
        assert_eq!(cb.actions, vec![("give_item".to_owned(), 7)]);
    }

    #[test]
    fn choosing_a_reply_goes_on_to_the_first_passing_npc_line() {
        // 0 NPC; 1 reply -> NPC 2 (needs flag 8, fails), NPC 3, NPC 4.
        let mut nodes = vec![
            line("a", "Hi.", &[1]),
            line(PLAYER, "Hello.", &[2, 3, 4]),
            line("a", "Never.", &[]),
            line("a", "Welcome.", &[]),
            line("a", "Unused.", &[]),
        ];
        nodes[2].cond = flag("G", 8, 255);
        let conv = Conversation {
            nodes,
            roots: vec![0],
            ..Default::default()
        };
        let mut cb = Recorder::default();
        let mut run = ConversationRunner::new(&conv, &mut cb);
        run.start();
        assert_eq!(run.replies(), vec![1]);
        run.choose(1).unwrap();
        assert_eq!(run.current(), Some(3));
        assert_eq!(run.spoken(), &[1, 3]);
        assert!(run.replies().is_empty());
    }

    #[test]
    fn only_the_first_visible_fast_path_reply_moves_to_the_front() {
        let mut nodes = vec![
            line("a", "Hi.", &[1, 2, 3, 4, 5]),
            line(PLAYER, "Unavailable.", &[]),
            line(PLAYER, "First ordinary reply.", &[]),
            line(PLAYER, "First visible shortcut.", &[6]),
            line(PLAYER, "Second shortcut.", &[]),
            line(PLAYER, "Last ordinary reply.", &[]),
            line("a", "You chose the shortcut.", &[]),
        ];
        nodes[1].cond = flag("G", 8, 255);
        for i in [1, 3, 4] {
            nodes[i].fast_path = true;
        }
        let conv = Conversation {
            nodes,
            roots: vec![0],
            ..Default::default()
        };
        let mut cb = Recorder::default();
        let mut run = ConversationRunner::new(&conv, &mut cb);
        run.start();
        let offered = run.replies();
        assert_eq!(offered, [3, 2, 4, 5]);
        run.choose(offered[0]).unwrap();
        assert_eq!(run.current(), Some(6));
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_camp_menu_promotes_its_fast_path_and_resolves_its_skill_labels() {
        let dir = std::env::var_os("DAO_PATH").expect("set DAO_PATH");
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut world = crate::world::World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let conv = world.conversation("party_camp").unwrap();
        assert_eq!(conv.nodes[4].children, [461, 463, 466, 526]);
        let mut cb = Recorder::default();
        let mut run = ConversationRunner::resume(&conv, &mut cb, 4);
        assert_eq!(run.replies(), [526, 461, 463, 466]);
        for (icon, expected) in [(3, "Persuade"), (8, "Intimidate")] {
            assert_eq!(
                crate::script::funcs_m2da::dialogue_icon_label(&mut world, icon),
                expected
            );
        }
    }

    #[test]
    fn empty_replies_are_hidden_unless_alone() {
        let mut nodes = vec![
            line("a", "Hi.", &[1, 2]),
            line(PLAYER, "", &[]),
            line(PLAYER, "Text.", &[]),
        ];
        nodes[1].text = TalkText::default();
        let mut conv = Conversation {
            nodes,
            roots: vec![0],
            ..Default::default()
        };
        let mut cb = Recorder::default();
        {
            let mut run = ConversationRunner::new(&conv, &mut cb);
            run.start();
            assert_eq!(run.replies(), vec![2]);
        }
        conv.nodes[0].children = vec![1];
        let mut run = ConversationRunner::new(&conv, &mut cb);
        run.start();
        assert_eq!(run.replies(), vec![1]);
    }

    #[test]
    fn silent_npc_lines_are_passed_through() {
        // 0 NPC with no text -> its action runs, then NPC 1 is entered.
        let mut nodes = vec![line("a", "", &[1]), line("a", "Real line.", &[])];
        nodes[0].action = PlotCond {
            script: "setup".into(),
            flag: -1,
            ..Default::default()
        };
        let conv = Conversation {
            nodes,
            roots: vec![0],
            ..Default::default()
        };
        let mut cb = Recorder::default();
        let mut run = ConversationRunner::new(&conv, &mut cb);
        run.start();
        assert_eq!(run.current(), Some(1));
        assert_eq!(run.spoken(), &[0, 1]);
        assert_eq!(cb.actions.len(), 1);
    }

    #[test]
    fn visibility_hides_said_lines() {
        // Reply 1 is once per conversation, reply 2 once per game.
        let mut nodes = vec![
            line("a", "Hi.", &[1, 2]),
            line(PLAYER, "Ask.", &[3]),
            line(PLAYER, "Learn.", &[3]),
            line("a", "Back.", &[1, 2]),
        ];
        nodes[1].visibility = 1;
        nodes[2].visibility = 2;
        nodes[2].text.strref = 77;
        let conv = Conversation {
            nodes,
            roots: vec![0],
            ..Default::default()
        };
        let mut cb = Recorder::default();
        {
            let mut run = ConversationRunner::new(&conv, &mut cb);
            run.start();
            assert_eq!(run.replies(), vec![1, 2]);
            run.choose(1).unwrap();
            assert_eq!(run.replies(), vec![2]);
            run.choose(2).unwrap();
            assert!(run.replies().is_empty());
            run.end();
        }
        assert!(cb.flags.is_heard(77));
        // A new conversation: the once-per-conversation line is back, the once-per-game one is not.
        let mut run = ConversationRunner::new(&conv, &mut cb);
        run.start();
        assert_eq!(run.replies(), vec![1]);
    }

    #[test]
    fn condition_script_and_flag_are_both_evaluated() {
        let mut conv = sample();
        conv.nodes[1].cond = PlotCond {
            guid: "G".into(),
            flag: 3,
            test: 255,
            script: "check".into(),
            param: 2,
        };
        let mut cb = Recorder::default();
        {
            let mut run = ConversationRunner::new(&conv, &mut cb);
            run.start();
            assert_eq!(run.replies(), vec![2]);
        }
        // The flag fails, yet the script ran: the engine does not short-circuit.
        assert_eq!(cb.conditions, vec![("check".to_owned(), 2)]);
    }

    #[test]
    fn a_derived_flag_test_asks_the_callback_not_the_stored_bit() {
        // A line tests flag 257 of a plot: the stored bit is never set, but the callback (the
        // plot's script, for a derived flag) answers it. The line is available when it answers true.
        #[derive(Default)]
        struct Derived {
            derived: bool,
            flags: PlotFlags,
        }
        impl ScriptCallbacks for Derived {
            fn condition(&mut self, _: &str, _: i64) -> bool {
                true
            }
            fn action(&mut self, _: &str, _: i64) {}
            fn plot_flags(&mut self) -> &mut PlotFlags {
                &mut self.flags
            }
            fn plot_flag(&mut self, _: &str, flag: i64) -> bool {
                if flag >= 256 {
                    self.derived
                } else {
                    self.flags.get("D388", flag)
                }
            }
        }
        let mut conv = sample();
        conv.nodes[2].cond = PlotCond {
            guid: "D388".into(),
            flag: 257,
            test: 255,
            ..Default::default()
        };
        let mut cb = Derived::default();
        {
            let mut run = ConversationRunner::new(&conv, &mut cb);
            run.start();
            assert!(!run.replies().contains(&2), "the stored bit is 0");
        }
        cb.derived = true;
        let mut run = ConversationRunner::new(&conv, &mut cb);
        run.start();
        assert!(run.replies().contains(&2), "the derived flag is true");
    }

    #[test]
    fn active_list_switches_objects_at_line_start_and_end() {
        #[derive(Default)]
        struct Switches(Vec<(String, bool)>, PlotFlags);
        impl ScriptCallbacks for Switches {
            fn condition(&mut self, _: &str, _: i64) -> bool {
                true
            }
            fn action(&mut self, _: &str, _: i64) {}
            fn plot_flags(&mut self) -> &mut PlotFlags {
                &mut self.1
            }
            fn set_active(&mut self, tag: &str, active: bool) {
                self.0.push((tag.to_owned(), active));
            }
        }
        let mut nodes = vec![line("a", "Hi.", &[1]), line(PLAYER, "Bye.", &[])];
        let tag = |key: &str, value| ActiveTag {
            key: key.into(),
            value,
        };
        nodes[0].active = vec![
            tag("lamp", 1),
            tag("door", 3),
            tag("gate", 2),
            tag("trap", 4),
        ];
        let conv = Conversation {
            nodes,
            roots: vec![0],
            ..Default::default()
        };
        let mut cb = Switches::default();
        let mut run = ConversationRunner::new(&conv, &mut cb);
        run.start();
        run.choose(1).unwrap();
        assert_eq!(
            cb.0,
            vec![
                ("lamp".to_owned(), true),
                ("door".to_owned(), false),
                ("gate".to_owned(), true),
                ("trap".to_owned(), false),
            ]
        );
    }

    #[test]
    fn condition_script_hides_reply() {
        let mut conv = sample();
        conv.nodes[2].cond = PlotCond {
            script: "can_refuse".into(),
            param: 1,
            flag: -1,
            ..Default::default()
        };
        let mut cb = Recorder {
            deny: vec!["can_refuse".into()],
            ..Default::default()
        };
        {
            let mut run = ConversationRunner::new(&conv, &mut cb);
            run.start();
            assert!(run.replies().is_empty());
        }
        assert_eq!(cb.conditions, vec![("can_refuse".to_owned(), 1)]);
    }

    #[test]
    fn failing_root_is_skipped() {
        let mut conv = sample();
        conv.nodes.push(line("alistair", "Other opening.", &[]));
        conv.nodes[4].cond = flag("G", 9, 255);
        conv.roots = vec![4, 0];
        let mut cb = Recorder::default();
        let mut run = ConversationRunner::new(&conv, &mut cb);
        assert_eq!(run.start(), Some(0));
    }

    /// The Assembly's crowning of Harrowmont (`orz340_steward`, line 48, speaker `orz330cr_harrowmont`) carries the
    /// embedded cutscene `orz340cs_king_is_crowned`. The dump puts the name in the line's `Cut` list, entry 0
    /// (`0xb3` then `0xb2` in the GFF4 labels), not on the line itself.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_embedded_line_cut_names_its_cutscene() {
        use aurora::dao::index_dao_with_names;
        use aurora::filetype;
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, _) =
            index_dao_with_names(std::path::Path::new(&dir)).expect("indexing the install");
        let ty = filetype::from_extension("dlg").expect("known file type");
        let data = rm.get("orz340_steward", ty).expect("orz340_steward.dlg");
        let conv = Conversation::parse(&data).expect("parsing orz340_steward.dlg");
        let line = &conv.nodes[48];
        assert!(line.has_cut, "line 48 has an embedded cut");
        assert_eq!(line.cut_resref, "orz340cs_king_is_crowned");
    }

    /// The guard's lines (`epi_guard`) carry embedded cuts: line 0 jumps to the stage camera `cam_wide` with a
    /// `da_dof` of focus 7.18 m, radius 4.06 m (pass 591). A reply has no cut, so no shot.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_embedded_line_cut_gives_its_shot() {
        use aurora::dao::index_dao_with_names;
        use aurora::filetype;
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, _) =
            index_dao_with_names(std::path::Path::new(&dir)).expect("indexing the install");
        let ty = filetype::from_extension("dlg").expect("known file type");
        let data = rm.get("epi_guard", ty).expect("epi_guard.dlg");
        let conv = Conversation::parse(&data).expect("parsing epi_guard.dlg");
        let shot = conv.nodes[0].shot.as_ref().expect("line 0 has a cut");
        assert_eq!(shot.camera, "cam_wide");
        let [focus, radius, ..] = shot.dof.expect("a depth of field");
        assert!((focus - 7.18).abs() < 0.01 && (radius - 4.06).abs() < 0.01);
        assert!(conv.nodes[6].shot.is_none());
    }

    /// An NPC line that carries a cutscene asks for it when it is entered, and a reply does not: the cut is the
    /// line's own (`FUN_007f0960` builds the cut of the line the dialogue shows, from the line's `Cut` list). A plain
    /// NPC line with the same text asks for nothing.
    #[test]
    fn a_line_with_a_cut_asks_for_its_cutscene_when_it_is_entered() {
        let mut cut_line = line("orz330cr_harrowmont", "", &[1]);
        cut_line.cut_resref = "orz340cs_king_is_crowned".into();
        cut_line.has_cut = true;
        let mut conv = Conversation {
            nodes: vec![
                cut_line,
                line(PLAYER, "I agree.", &[2]),
                line("orz330cr_harrowmont", "Thank you.", &[]),
            ],
            roots: vec![0],
            ..Default::default()
        };
        conv.nodes[1].cut_resref = "not_a_cut_on_a_reply".into();
        let mut cb = Recorder::default();
        {
            let mut run = ConversationRunner::new(&conv, &mut cb);
            assert_eq!(run.start(), Some(0));
            assert_eq!(
                run.current(),
                Some(0),
                "the cut line is shown, not passed through"
            );
            assert_eq!(run.replies(), vec![1]);
            run.choose(1).expect("the reply is offered");
            assert_eq!(run.current(), Some(2));
        }
        assert_eq!(cb.cuts, vec!["orz340cs_king_is_crowned".to_owned()]);
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn parse_every_dlg_in_install() {
        use crate::plot::install::each_resource;

        let (mut files, mut lines, mut roots, mut players, mut conds, mut cuts) =
            (0, 0, 0, 0, 0, 0);
        let mut labels = [0usize; 2];
        let mut named_cuts = 0;
        let mut failures = Vec::new();
        let mut sample = None;
        let total = each_resource("dlg", |name, data| {
            match data.and_then(|d| Conversation::parse(&d)) {
                Ok(conv) => {
                    files += 1;
                    lines += conv.nodes.len();
                    roots += conv.roots.len();
                    players += conv.nodes.iter().filter(|l| l.speaker == PLAYER).count();
                    labels[0] += conv.nodes.iter().filter(|l| l.is_reply).count();
                    labels[1] += conv
                        .nodes
                        .iter()
                        .filter(|l| l.is_reply != (l.speaker == PLAYER))
                        .count();
                    conds += conv
                        .nodes
                        .iter()
                        .filter(|l| l.cond.flag_use().is_some() || !l.cond.script.is_empty())
                        .count();
                    cuts += conv.nodes.iter().filter(|l| l.has_cut).count();
                    named_cuts += conv
                        .nodes
                        .iter()
                        .filter(|l| !l.cut_resref.is_empty())
                        .count();
                    if name == "arl100_sunset_cutscene" {
                        sample = Some(conv);
                    }
                }
                Err(e) => failures.push(format!("{name}: {e}")),
            }
        });
        let Some(total) = total else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        println!(
            "RPLY lines {}, label/speaker disagreements {}",
            labels[0], labels[1]
        );
        println!(
            "DLG: {total} resources, {files} parsed, {} failed; {lines} lines ({players} player \
             replies, {conds} with a condition, {cuts} with a cutscene, {named_cuts} naming a cut \
             resref), {roots} roots",
            failures.len()
        );
        for f in failures.iter().take(20) {
            println!("  failure: {f}");
        }
        if let Some(conv) = sample {
            println!("sample arl100_sunset_cutscene, first 10 lines:");
            for (i, line) in conv.nodes.iter().take(10).enumerate() {
                println!(
                    "  [{i}] {} -> {:?} (strref {}) children {:?}",
                    line.speaker, line.text.text, line.text.strref, line.children
                );
            }
        }
        assert!(failures.is_empty());
        assert!(lines > 0);
    }

    /// Runs the start of every conversation of the install with all scripts passing and no plot
    /// flag set, and walks the first offered reply to the end.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn every_dlg_starts_and_walks() {
        use crate::plot::install::each_resource;

        struct Yes(PlotFlags);
        impl ScriptCallbacks for Yes {
            fn condition(&mut self, _: &str, _: i64) -> bool {
                true
            }
            fn action(&mut self, _: &str, _: i64) {}
            fn plot_flags(&mut self) -> &mut PlotFlags {
                &mut self.0
            }
        }
        let (mut started, mut no_start, mut reply_roots, mut npc_children_of_npc) = (0, 0, 0, 0);
        let (mut walked, mut longest, mut mixed_children) = (0, 0, 0);
        let total = each_resource("dlg", |_, data| {
            let conv = Conversation::parse(&data.unwrap()).unwrap();
            reply_roots += conv
                .roots
                .iter()
                .filter(|&&r| conv.nodes[r].is_reply)
                .count();
            for n in conv.nodes.iter().filter(|n| !n.is_reply) {
                let npc = n
                    .children
                    .iter()
                    .filter(|&&c| !conv.nodes[c].is_reply)
                    .count();
                npc_children_of_npc += npc;
                mixed_children += usize::from(npc > 0 && npc < n.children.len());
            }
            let mut cb = Yes(PlotFlags::default());
            let mut run = ConversationRunner::new(&conv, &mut cb);
            if run.start().is_none() {
                no_start += 1;
                return;
            }
            started += 1;
            let mut steps = 0;
            while let Some(&first) = run.replies().first() {
                run.choose(first).unwrap();
                steps += 1;
                if steps > 5000 {
                    break;
                }
            }
            walked += 1;
            longest = longest.max(steps);
            run.end();
        });
        let Some(total) = total else {
            return;
        };
        println!(
            "{total} DLGs: {started} start ({no_start} have no passing NPC root with no flags set), \
             {walked} walked to an end (longest {longest} steps); roots that are replies \
             {reply_roots}; NPC children of NPC lines {npc_children_of_npc} \
             ({mixed_children} lines mix both kinds)"
        );
        assert_eq!(total, 1483);
    }

    #[test]
    fn out_of_range_index_is_rejected() {
        assert!(check_indexes(&[0, 3], 3, "x").is_err());
        assert!(check_indexes(&[0, 2], 3, "x").is_ok());
    }

    /// Prints the graph of a conversation from the install (`DAO_CONV`, default `morrigan_main`): each node's index,
    /// speaker, whether it is a reply, its text string ref and text, its action (plot, flag, value), and its children.
    /// Run with `DAO_PATH` set and `--nocapture`, for the hut's reply path to the node that sets PRELUDE_DONE.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn print_the_install_conversation_graph() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to print");
            return;
        };
        let name = std::env::var("DAO_CONV").unwrap_or_else(|_| "morrigan_main".to_string());
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let dlg = aurora::filetype::from_extension("dlg").unwrap();
        let conv = Conversation::parse(&rm.get(&name, dlg).unwrap()).unwrap();
        println!(
            "conversation {name}: {} nodes, roots {:?}",
            conv.nodes.len(),
            conv.roots
        );
        for (i, line) in conv.nodes.iter().enumerate() {
            println!(
                "node {i} {} speaker={:?} text={} {:?} cond=(guid {}, flag {}, test {}, script {:?}) action=(guid {}, flag {}, test {}, script {:?}) children={:?} visibility {}",
                if line.is_reply { "reply" } else { "npc" },
                line.speaker,
                line.text.strref,
                line.text.text,
                line.cond.guid,
                line.cond.flag,
                line.cond.test,
                line.cond.script,
                line.action.guid,
                line.action.flag,
                line.action.test,
                line.action.script,
                line.children,
                line.visibility,
            );
        }
    }
}
