//! The `--script-input` ops: the parser of the script text, and the ops that run on the play.
//!
//! The parser (`parse_script`) reads one op per line or per `;`, each with the frame it runs on.
//! The executor runs the ops that are due on each frame (`run_script`): the input the player would
//! give (clicks, keys), the debug ops that move the hero or change the world (`debug_op`,
//! `set_state`, `set_pin_state`), and the ops queued by the front end (`push_script`).

use anyhow::{anyhow, bail, Context, Result};
use dragonage::actions::{new_command, Body, CommandType, Goal};
use dragonage::world::object_type;
use winit::keyboard::KeyCode;

use crate::area_scene;
use crate::screens::{levelup, loading, worldmap};

use super::transition::TravelStep;
use super::{Play, Then, MAX_PITCH, MIN_PITCH};

/// One scripted input, applied on the frame it is scheduled for (see [`parse_script`]).
/// How many frames in a row `calm` wants no fight and an idle lead.
const CALM_FRAMES: u32 = 120;

/// HARNESS ONLY (`play take TAG`): whether a take is refused. A creature that is not dead cannot be looted (a player takes
/// from a body, and a living creature has none to give); a container that is not a creature (a body bag, a chest, a trap
/// door) is always taken from. Pass 427: the Taig's captain was looted alive by the scenario, which has no death check.
pub(super) fn take_refused(creature: bool, dead: bool) -> bool {
    creature && !dead
}

/// What an `until` hold waits for (see [`Op::Until`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Until {
    /// The current area is this resref.
    Area(String),
    /// Flag N of the plot with this resref or GUID is set.
    Plot(String, i32),
    /// The game mode is exploration: the exit from combat has run (no party member has perceived a live hostile for 3 s,
    /// `tick_game_mode`). This is the test an area exit applies (`placeable_core` USE refuses in combat mode), where `calm`
    /// only waits for creatures in combat and not for a hostile that is perceived and not fought (pass 705).
    Explore,
}

impl std::fmt::Display for Until {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Until::Area(resref) => write!(f, "area {resref}"),
            Until::Plot(plot, flag) => write!(f, "plot {plot} {flag}"),
            Until::Explore => write!(f, "explore"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// A click at window pixel (x, y).
    Click(f64, f64),
    /// The cursor moves to window pixel (x, y), without a click.
    Hover(f64, f64),
    /// A key goes down (true) or up (false).
    Key(KeyCode, bool),
    /// Start the conversation `resref` with the hero, as a debug check of the dialogue screen.
    /// A blueprint's creature speaks the conversation (`.dlg`) of this resref.
    Talk(String, String, bool),
    /// Answer the conversation with the reply whose string ref is this, at the next menu that offers it. Unlike `key`,
    /// which is dropped when no menu is open, the reply waits for its menu (see `Play::pending_replies`).
    Reply(u32),
    /// Debug: walk the hero to world (x, y), put it there at once, or attack the creature with
    /// this tag (what a click on it does).
    Walk(f32, f32),
    Place(f32, f32),
    /// The creature with this tag, the nearest one within the reach in metres when given (`attack TAG [R]`).
    Attack(String, Option<f32>),
    /// Debug: do what a click on the object with this tag does (walk to a creature and talk, use it).
    Use(String),
    /// Debug: set the state of the placeable with this tag, as its script's SetPlaceableState
    /// would (the change plays its animation), without running a script. With an x,y, the placeable
    /// of that tag nearest to it (two placeables can share a tag, such as the Burning Tower's golem doors).
    SetState(String, i32, Option<(f64, f64)>),
    /// Debug: the creature with this tag walks to world (x, y), as its own script would order it.
    Send(String, f32, f32),
    /// Debug: `BeginSlideshow(RESREF)`, as the plot would call it (see `begin_slideshow`).
    Slideshow(String),
    /// Debug: start the cutscene `RESREF` for the hero, as a script's `LoadCutscene` does.
    Cutscene(String),
    /// Debug: join the creature of this blueprint to the party (as `addparty` would).
    Party(String),
    /// Debug: take every item out of the nearest container (or body bag) with this tag into the party
    /// backpack, as the inventory screen's Take All does (`take TAG`).
    TakeAll(String),
    /// Equip the hero's backpack item with this resref, as the inventory screen's equip does (the
    /// first slot it fits). A player action, not a bridge: it is what the screen's drag sends.
    Equip(String),
    /// Take the hero's worn item of this resref off (its worn visual ends).
    Unequip(String),
    /// The hero's tactic list, as the Tactics screen leaves it: (target type, condition, command, command parameter)
    /// per entry, all enabled (`play tactics T:C:K:P,...`). The entries are the player's choice, not a bridge.
    Tactics(Vec<(i32, i32, i32, i32)>),
    /// Debug: open the Tactics screen on the lead (`play tactics open`), as the screen's key does.
    OpenTactics,
    /// HARNESS ONLY (`play gui open Inventory`): open a screen of the navbar by its name, as its button does.
    GuiOpen(String),
    /// Debug: call a global function of an open screen's movie (`gui call characterrecord CharacterRecord.FlipScene`).
    GuiCall(String, String),
    /// HARNESS ONLY (`play gui send [movie] Name arg ...`): a screen's movie (the top one without `movie:`) sends this
    /// message to the engine: (movie, name, arguments).
    GuiSend(Option<String>, String, Vec<String>),
    /// HARNESS ONLY (`play gui close`): close the top screen.
    GuiClose,
    /// Debug: open the crafting screen for the hero, as ShowCraftingGUI does (`play crafting`).
    OpenCrafting,
    /// Debug: teach the party the recipe with this `crafting_recipes` id, as a recipe item does (`recipe 20018`).
    LearnRecipe(i32),
    /// Debug: open the chanters' board with this `jobboards` ID, as ShowChantersGUI does (`play chanters open 13`).
    OpenChanters(i32),
    /// Debug: open the item upgrade screen, as OpenItemUpgradeGUI does (`play itemupgrade open`).
    OpenItemUpgrade,
    /// Debug: use one item of the party backpack with this blueprint (`item RESREF`): its ability runs on the leader.
    UseItem(String),
    /// HARNESS ONLY: open the item examine page on the party's item of this resref (the inventory radial's Inspect).
    Examine(String),
    /// Debug: kill the nearest creature with this tag, as the hero's attack would (`kill TAG`).
    Kill(String),
    /// Debug: the hero hurts the object with this tag by an amount, as a hit does (`hurt TAG AMOUNT`). An immortal
    /// creature keeps one health (the damage path's floor), so a large amount takes it to the surrender's threshold.
    Hurt(String),
    /// Debug: empty the mana or stamina pool of the object with this tag (the hero for ""), `drain TAG`: the quickslots grey out.
    Drain(String),
    /// Debug: the pointer rests on the object with this tag (`hovertag TAG`; no tag clears it): the world tooltip shows.
    HoverTag(String),
    /// Debug: bring the party back up, as the death screen's resume does (`revive`).
    Revive,
    /// Debug: resume from the death screen: bring the party back up and close the screen (`resume`).
    Resume,
    /// HARNESS ONLY, not a game action: `travel-resolve` plays the random encounter that a trip rolled, as a player does.
    /// When the trip is in an encounter area, the fight is autofight (`play autofight 25`, its poultices included) and the
    /// encounter's exit is used once no hostile is in combat, which resumes the trip. The queue waits until the trip is
    /// resumed (see `Play::travel_resolve_step`). When the trip went to its destination it does nothing.
    TravelResolve,
    /// HARNESS ONLY: `calm [FRAMES]` holds the script (one frame at a time, at most FRAMES, default 6000) until the
    /// lead is out of combat and no hostile creature of the area is in combat, so the next order (an exit `use`) is
    /// not given in the middle of a fight that `autofight` would answer by dropping it.
    Calm(u32),
    /// HARNESS ONLY: `until area RESREF MAXFRAMES` and `until plot RESREF|GUID FLAG MAXFRAMES` hold the script (one frame at a
    /// time, at most MAXFRAMES) until the current area is that resref, or until that plot flag is set as the scripts read it.
    /// The last number is the frames held so far (see [`until_step`]); the hold logs when it is met or times out.
    Until(Until, u32, u32),
    /// HARNESS ONLY: `pathcensus N [SEED]` plans walks from the hero to N random walkable points of the area and logs
    /// how many the planner reaches and the walker follows, and why the others fail (`World::path_census`).
    PathCensus(usize, u64),
    /// Debug: buy (`true`) or sell an item of the store blueprint `store` (`buy STORE ITEM`, `sell STORE ITEM`).
    Trade(String, String, bool),
    /// Debug: `PlaySoundObject` (`true`) or `StopSoundObject` on the area's sound object with this tag
    /// (`soundobject TAG [stop]`), without a script.
    SoundObject(String, bool),
    /// Debug: SetGroupHostility between groups `a` and `b` (`hostile 1 2 [0]`; 0 makes them neutral).
    Hostile(i32, i32, bool),
    /// Debug: set the game's difficulty (`difficulty 0..3`: Casual, Normal, Hard, Nightmare), as the Options screen's OK does.
    Difficulty(i32),
    /// Debug: the party's hold, as the H key and the portraits' hold button set it (`hold`, `hold off`).
    Hold(bool),
    /// Debug: create a creature of blueprint `resref` at (x, y), with a tag when given (`spawn RESREF X,Y [TAG]`; `@DX,DY` is an offset from the hero).
    Spawn(String, f32, f32, String, bool),
    /// Debug: SetObjectActive on the object with this tag (`activate TAG [0]`).
    Activate(String, bool),
    /// Select the party member of slot N (1 to 4; a second number 1 adds it, as Shift+F does), or
    /// the whole party (`selectall`).
    Select(usize, bool),
    SelectAll,
    /// Activate the quickslot N (1 to 10: the number keys 1 to 9 and 0).
    Quick(usize),
    /// Put ability `.1` in quickslot `.0` (1 to 10) of the leader, as the player's drag from the spells
    /// screen does (`quickset SLOT:ABILITY`).
    QuickSet(usize, i32),
    /// Use ability `.0` as the leader, as a quickslot does (`ability ID [TAG]`): the object with tag `.1` is the
    /// target when given, else the target the ability's type suggests. The player's choice, not a bridge.
    Ability(i32, Option<String>),
    /// Use ability `.0` as the leader on the ground at `.1` (x, y; the leader's height), as a click on the floor does
    /// for a ground-targeted ability (`ability ID x,y`).
    AbilityAt(i32, [f32; 2]),
    /// Debug: give the hero an item of blueprint `resref`, in the party backpack (`give RESREF`).
    Give(String),
    /// Debug: the hero acquires an item of blueprint `resref` as a pickup or a purchase does, so its acquire events run
    /// (`acquire RESREF`; `give` makes none). A specialization manual unlocks its specialization this way.
    Acquire(String),
    /// Grant the lead an ability (what AddAbility does), for the harness's casts (pass 275).
    Learn(i32),
    /// Take an ability from the lead (`unlearn ID`), so a skill-gated reply can be seen closed.
    Unlearn(i32),
    /// Make the blueprint (resref) for the hero and gift it to the party member with this tag.
    Gift(String, String),
    /// Debug: log the approval of the companion with this tag (`approval TAG`), with its band. A party member, a
    /// camp companion or a pool member.
    Approval(String),
    /// `preset TAG [N]`: log the tactic rows, the preset id and the predefined presets of the companion tagged TAG; with N,
    /// first load the Nth predefined preset the Tactics screen offers it (`load_preset`).
    Preset(String, Option<usize>),
    /// Debug: give the hero an item of blueprint `resref` and wear it (`wear RESREF`).
    Wear(String),
    /// Debug: make the store of the UTM `resref` and open its screen (`store RESREF`).
    Store(String),
    /// Debug: press Select on a conversation line that has no replies (the release of a click on
    /// it does the same); does nothing on a line with replies.
    Continue,
    /// Debug: set every journal flag of the plot whose `.plo` is this resref (`flag RESREF`), so its quest is
    /// in the journal (see `dragonage::world::World::debug_set_journal_flags`).
    PlotFlags(String),
    /// Debug: set flag N of the plot `resref` and notify its script, as a SetPartyPlotFlag with
    /// notify does, so a beat that a run skipped can be pre-set (`plot RESREF N`).
    PlotBit(String, i32),
    /// Debug: clear flag N of the plot `resref` (`plotclear RESREF N`), no script told.
    PlotClear(String, i32),
    /// Debug: forget that the once-only line with text strref N was said (`unhear N`).
    Unhear(u32),
    /// Debug: make the hero's gender N (1 male, 2 female; `gender N`), as a save's `SAVEGAME_APPEARANCE_GENDER` holds it, so
    /// the scripts' `GetCreatureGender` answers it (every real save's hero is female; the male-only branches need a flip).
    Gender(u32),
    /// Debug: set the module's int local (`modint NAME N`), e.g. `ALISTAIR_FRIEND_TRACK 0` for the first-meeting talks.
    ModuleInt(String, i32),
    /// Debug: set the int local `NAME` of every object tagged `TAG` (`setlocal TAG NAME N`), as the puzzle's heads' counters
    /// are put back to 0 when a save holds the puzzle solved.
    ObjectInt(String, String, i32),
    /// Debug: open the death screen (`death`), as a party wipe does.
    Death,
    /// Debug: open the codex (`codex now`): the journal with its codex tab fed. `codex RESREF` opens it on that entry, as
    /// a click on the "Codex updated" alert does.
    Codex(Option<String>),
    /// Debug: start the `screenshake` row N as a critical hit does (`shake 2`), for a window run to see the camera move.
    Shake(i32),
    /// Debug: transition to the area with this resref, as a door's DoAreaTransition does (`area RESREF`).
    Area(String),
    /// Debug: set the load hint as `SetLoadHint(row, sheet)` does and open the loading screen with its tip, without a
    /// transition (the screen stays up; `loadhint ROW SHEET`, the sheet 206 when omitted).
    LoadHint(i32, i32),
    /// Debug: push the exe's other two load screens alone, as `loadhint` pushes `load_town` (`loadscreen light` is `load_light`,
    /// `fade` is `load_fade`; `loadhint off` ends them). Nothing in the port pushes them in a real transition (pass 719).
    LoadScreen(&'static str),
    /// Debug: end the loading screen `loadhint` put up (`loadhint off`).
    LoadHintOff,
    /// Debug: make a new creature of this blueprint a pool member, not in the party (`pool RESREF`).
    Pool(String),
    /// Debug: open the party picker with this status (`picker STATUS`; 2 is use).
    Picker(i32),
    /// Debug: set the party picker's status as a script would, without opening it (`pickerstatus STATUS`). The navbar's
    /// party button follows it.
    PickerStatus(i32),
    /// Debug: select the candidate with this tag in the party picker, and unselect the one with the second tag first when
    /// there is one (`pick TAG [remove TAG]`). Applied when the picker is on display, before an auto Accept.
    Pick(String, Option<String>),
    /// Debug: open the primary world map over the world (`worldmap`, as OpenPrimaryWorldMap does).
    WorldMap,
    /// Debug: open the Fade's map over the world (`fademap`, as OpenFadeMap does).
    FadeMap,
    /// Debug: click the world map's pin with this tag (`pin TAG`): a trip when the pin is active.
    Pin(String),
    /// Debug: set the state of the world map's pin with this tag (`pinstate TAG STATE`), as a script's
    /// SetWorldMapLocationStatus does.
    PinState(String, i32),
    /// Debug: show the script's dialog box with this talk-table string and kind (`popup STRREF [KIND]`, kind 3 (OK) by
    /// default, as a ShowPopup call does).
    Popup(i32, i32),
    /// Debug: begin this training step (`training STEP`: `SetTrainingMode(STEP)`, which runs `genev_tutorial`'s step).
    Training(i32),
    /// Debug: the tutorial event with this id happened (`trainevent 1065`, see `World::training_event`).
    TrainEvent(i32),
    /// Debug: enter the party camp (`camp enter`) or go back to the area it was entered from (`camp leave`).
    Camp(bool),
    /// Debug: play the `vfx_base` row N on the hero, as ApplyEffectVisualEffect would.
    /// A visual on the hero, and how many seconds it lasts (0: the row's own).
    Vfx(i32, f32),
    /// Harness: turn the follow camera (`camera front|behind|DEGREES [PITCH [DISTANCE]]`). `front` looks at the
    /// hero's face, `behind` goes back to the default; a number is the absolute yaw in degrees.
    Camera(String, Option<f32>, Option<f32>),
    /// Render from a recorded eye and projection while the normal battle simulation runs.
    ReferenceCamera(viewer::camera::Camera),
    /// Debug: set the level-up flag of the party's lead (`canlevelup`, as a level gain does), or open
    /// the level-up screen for it (`levelup`).
    CanLevelUp,
    LevelUp,
    /// Debug: the level-up screen's Finish for the lead (`levelup finish`): its level rises by one and the points of
    /// the new level are granted (see [`dragonage::world::World::finish_level_up`]).
    FinishLevelUp,
    /// Give the lead its total experience (the level and the level-up flag follow it).
    Xp(f32),
    /// Debug: pick specialization `ability` for the lead, as the level-up screen does (`spec ID`, the starting ability
    /// of the `cla_data` row). The script decides it, with the specialization point and the unlock.
    Specialization(i32),
    /// Debug: log the specializations the level-up screen lists for the creature with this tag (the lead when empty):
    /// for each `cla_data` row of a specialization its starting ability, the achievement that unlocks it, whether that is
    /// unlocked, and whether the creature has it and meets its prerequisites (`levelup::queries`, what the screen asks).
    Specs(String),
    /// Debug: spend a skill or talent point on `ability` for the lead, as the level-up screen's purchase does
    /// (`skill ID`; the creation script's event 51, branch 0). The script decides it, with the pool and the unlock.
    Skill(i32),
    /// Debug: craft a recipe as the crafting screen does (`craft RECIPE [CRAFTER]`): `RECIPE` is a table id or the
    /// product's blueprint resref, the crafter the lead unless a tag is given. The screen's rules apply: the crafter
    /// must hold the recipe's skill and the party the ingredients.
    Craft(String, Option<String>),
    /// Debug: unlock the achievement with this name, as UnlockAchievement does (`achievement NAME`). A level-up's
    /// specialization needs its `SPC_*` name unlocked. `achievement id N` unlocks the id (`AchievementId`).
    Achievement(String),
    AchievementId(i32),
    /// Debug: set the plot-action state the army control shows (`plotaction set|enable|state|count A [B]`, or `use A`).
    PlotAction(String, i32, i32),
    /// Debug: play the cutscenes of a talk's lines (`linecuts on`) or hold them back (`linecuts off`). A scripted run starts
    /// with them off (see `World::set_line_cuts`).
    LineCuts(bool),
    /// Debug: log the unlocked achievement names (`achievements`), to see what a script unlocked.
    Achievements,
    /// Debug: conversations are answered by the first reply, and a line with no replies is
    /// continued, a second apart, until the talk ends (`auto`; `auto off` turns it off). A playthrough runs with it on.
    /// It is set, not toggled: it survives a `load`, so a script that turns it on again after a load keeps it on.
    Auto(bool),
    /// HARNESS ONLY, not a game action: `autofight R` stands in for the player's clicks. While the hero is idle in
    /// combat, he orders an attack on the nearest living hostile within R metres that is in combat (see
    /// [`super::combat`]'s `auto_fight`). `autofight off` (None) turns it off. Set, not toggled.
    Autofight(Option<f32>),
}

/// Parse a script of inputs: `click x,y`, `hover x,y`, `key K:N` (hold K for N frames, K being
/// W, A, S, D, SHIFT or a digit 1 to 9, which chooses that reply of a conversation), `talk RESREF`
/// and `wait N`, separated by `;`. Each op runs at the frame the ops before
/// it reach: `key` and `wait` take their frames, and clicks and hovers take none. Returns the
/// frame of each op.
pub fn parse_script(text: &str) -> Result<Vec<(u64, Op)>> {
    let mut ops = Vec::new();
    let mut frame: u64 = 0;
    for part in text.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        if part == "continue" {
            ops.push((frame, Op::Continue));
            continue;
        }
        if part == "revive" {
            ops.push((frame, Op::Revive));
            continue;
        }
        if part == "calm" || part.starts_with("calm ") {
            let frames = part
                .strip_prefix("calm")
                .map(str::trim)
                .filter(|w| !w.is_empty())
                .map(|w| {
                    w.parse()
                        .with_context(|| format!("calm wants a frame count, got {w:?}"))
                })
                .transpose()?
                .unwrap_or(6000);
            ops.push((frame, Op::Calm(frames)));
            continue;
        }
        if part == "travel-resolve" {
            ops.push((frame, Op::TravelResolve));
            continue;
        }
        if part == "resume" {
            ops.push((frame, Op::Resume));
            continue;
        }
        if part == "hold" || part == "hold off" {
            ops.push((frame, Op::Hold(part == "hold")));
            continue;
        }
        if part == "auto" || part == "auto off" {
            ops.push((frame, Op::Auto(part == "auto")));
            continue;
        }
        // Escape: skips a cutscene (the intro of a new game), or ends a conversation
        if part == "escape" {
            ops.push((frame, Op::Key(KeyCode::Escape, true)));
            ops.push((frame, Op::Key(KeyCode::Escape, false)));
            continue;
        }
        let (verb, arg) = part
            .split_once(char::is_whitespace)
            .map(|(v, a)| (v, a.trim()))
            .ok_or_else(|| anyhow!("script op {part:?} has no argument"))?;
        match verb {
            "click" | "hover" => {
                let (x, y) = parse_pair(arg)?;
                let op = if verb == "click" {
                    Op::Click(x, y)
                } else {
                    Op::Hover(x, y)
                };
                ops.push((frame, op));
            }
            "key" => {
                let (name, n) = arg
                    .split_once(':')
                    .ok_or_else(|| anyhow!("key wants K:N, got {arg:?}"))?;
                let code = match name.trim().to_ascii_uppercase().as_str() {
                    "W" => KeyCode::KeyW,
                    "A" => KeyCode::KeyA,
                    "S" => KeyCode::KeyS,
                    "D" => KeyCode::KeyD,
                    "SHIFT" => KeyCode::ShiftLeft,
                    "J" => KeyCode::KeyJ,
                    "M" => KeyCode::KeyM,
                    "I" => KeyCode::KeyI,
                    "ESCAPE" => KeyCode::Escape,
                    "F11" => KeyCode::F11,
                    "ENTER" => KeyCode::Enter,
                    "1" => KeyCode::Digit1,
                    "2" => KeyCode::Digit2,
                    "3" => KeyCode::Digit3,
                    "4" => KeyCode::Digit4,
                    "5" => KeyCode::Digit5,
                    "6" => KeyCode::Digit6,
                    "7" => KeyCode::Digit7,
                    "8" => KeyCode::Digit8,
                    "9" => KeyCode::Digit9,
                    "C" => KeyCode::KeyC,
                    "K" => KeyCode::KeyK,
                    "P" => KeyCode::KeyP,
                    // SwapWeaponSets (the slash key)
                    "SLASH" | "/" => KeyCode::Slash,
                    // ToggleRunWalk (the keypad slash), the camera's arrows and zoom (PageUp, PageDown)
                    "NUMPADSLASH" => KeyCode::NumpadDivide,
                    "UP" => KeyCode::ArrowUp,
                    "DOWN" => KeyCode::ArrowDown,
                    "LEFT" => KeyCode::ArrowLeft,
                    "RIGHT" => KeyCode::ArrowRight,
                    "PAGEUP" => KeyCode::PageUp,
                    "PAGEDOWN" => KeyCode::PageDown,
                    // HighlightObjects (`KeyBindings.ini`: Keyboard::Button_Tab)
                    "TAB" => KeyCode::Tab,
                    "SPACE" => KeyCode::Space,
                    // The target keys (`cycle_target`): the port's own, the install binds none
                    "[" => KeyCode::BracketLeft,
                    "]" => KeyCode::BracketRight,
                    other => {
                        bail!(
                            "no scripted key {other:?} (W, A, S, D, C, I, J, K, P, SLASH, NUMPADSLASH, UP, DOWN, LEFT, RIGHT, PAGEUP, PAGEDOWN, TAB, SPACE, [, ], ESCAPE, SHIFT or 1-9)"
                        )
                    }
                };
                let n: u64 = n
                    .trim()
                    .parse()
                    .with_context(|| format!("bad frame count in {part:?}"))?;
                ops.push((frame, Op::Key(code, true)));
                ops.push((frame + n, Op::Key(code, false)));
                frame += n;
            }
            // `talk BLUEPRINT=CONVERSATION` when the conversation's name is not the blueprint's.
            "talk" => {
                let (blueprint, conversation) = arg.split_once('=').unwrap_or((arg, arg));
                ops.push((
                    frame,
                    Op::Talk(blueprint.to_string(), conversation.to_string(), false),
                ));
            }
            // `talkwalk BLUEPRINT[=CONVERSATION]`: the click's way (pass 741): the hero walks into talking range first.
            "talkwalk" => {
                let (blueprint, conversation) = arg.split_once('=').unwrap_or((arg, arg));
                ops.push((
                    frame,
                    Op::Talk(blueprint.to_string(), conversation.to_string(), true),
                ));
            }
            "reply" => {
                let strref: u32 = arg
                    .trim()
                    .parse()
                    .with_context(|| format!("reply wants a string ref, got {arg:?}"))?;
                ops.push((frame, Op::Reply(strref)));
            }
            "walk" | "place" => {
                let (x, y) = parse_pair(arg)?;
                let (x, y) = (x as f32, y as f32);
                ops.push((
                    frame,
                    if verb == "walk" {
                        Op::Walk(x, y)
                    } else {
                        Op::Place(x, y)
                    },
                ));
            }
            "attack" => {
                // `attack TAG R` takes only a creature within R metres of the hero (no reach: any distance)
                let (tag, reach) = match arg.rsplit_once(char::is_whitespace) {
                    Some((tag, r)) if r.trim().parse::<f32>().is_ok() => {
                        (tag.trim(), r.trim().parse::<f32>().ok())
                    }
                    _ => (arg, None),
                };
                ops.push((frame, Op::Attack(tag.to_string(), reach)));
            }
            // HARNESS ONLY (see `Op::Autofight`): `autofight R` or `autofight off`
            "autofight" => {
                let reach = if arg == "off" {
                    None
                } else {
                    Some(
                        arg.parse::<f32>()
                            .map_err(|_| anyhow!("autofight wants R metres or off, got {arg:?}"))?,
                    )
                };
                ops.push((frame, Op::Autofight(reach)));
            }
            "use" => ops.push((frame, Op::Use(arg.to_string()))),
            "state" => {
                let mut parts = arg.split_whitespace();
                let tag = parts.next().unwrap_or_default().to_string();
                let state: i32 = parts
                    .next()
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(|| anyhow!("state wants TAG N [X,Y], got {arg:?}"))?;
                let at = parts.next().map(parse_pair).transpose()?;
                ops.push((frame, Op::SetState(tag, state, at)));
            }
            "party" => ops.push((frame, Op::Party(arg.to_string()))),
            "take" => ops.push((frame, Op::TakeAll(arg.to_string()))),
            "equip" => ops.push((frame, Op::Equip(arg.to_string()))),
            "unequip" => ops.push((frame, Op::Unequip(arg.to_string()))),
            "item" => ops.push((frame, Op::UseItem(arg.to_string()))),
            "examine" => ops.push((frame, Op::Examine(arg.to_string()))),
            "kill" => ops.push((frame, Op::Kill(arg.to_string()))),
            "hurt" => ops.push((frame, Op::Hurt(arg.to_string()))),
            "hovertag" => ops.push((frame, Op::HoverTag(arg.to_string()))),
            "drain" => ops.push((frame, Op::Drain(arg.to_string()))),
            "buy" | "sell" => {
                let mut words = arg.split_whitespace();
                let store = words
                    .next()
                    .ok_or_else(|| anyhow!("{verb} wants a store and an item, got {arg:?}"))?;
                let item = words
                    .next()
                    .ok_or_else(|| anyhow!("{verb} wants a store and an item, got {arg:?}"))?;
                ops.push((
                    frame,
                    Op::Trade(store.to_string(), item.to_string(), verb == "buy"),
                ));
            }
            "soundobject" => {
                let (tag, stop) = match arg.rsplit_once(char::is_whitespace) {
                    Some((tag, "stop")) => (tag.trim(), true),
                    _ => (arg, false),
                };
                ops.push((frame, Op::SoundObject(tag.to_string(), !stop)));
            }
            "hostile" => {
                let words: Vec<&str> = arg.split_whitespace().collect();
                let group = |w: Option<&&str>| -> Result<i32> {
                    w.and_then(|w| w.parse().ok())
                        .ok_or_else(|| anyhow!("hostile wants two groups, got {arg:?}"))
                };
                let (a, b) = (group(words.first())?, group(words.get(1))?);
                let on = words.get(2).is_none_or(|w| *w != "0");
                ops.push((frame, Op::Hostile(a, b, on)));
            }
            "difficulty" => {
                let level: i32 = arg
                    .parse()
                    .ok()
                    .filter(|n| (0..=3).contains(n))
                    .ok_or_else(|| anyhow!("difficulty wants 0 to 3, got {arg:?}"))?;
                ops.push((frame, Op::Difficulty(level)));
            }
            "spawn" => {
                let mut words = arg.split_whitespace();
                let resref = words
                    .next()
                    .ok_or_else(|| anyhow!("spawn wants a blueprint, got {arg:?}"))?;
                // `@dx,dy` is an offset from the hero (a window scene needs no world coordinates)
                let place = words.next().unwrap_or("");
                let relative = place.starts_with('@');
                let (x, y) = parse_pair(place.trim_start_matches('@'))?;
                let tag = words.next().unwrap_or("");
                ops.push((
                    frame,
                    Op::Spawn(
                        resref.to_string(),
                        x as f32,
                        y as f32,
                        tag.to_string(),
                        relative,
                    ),
                ));
            }
            "activate" => {
                let mut words = arg.split_whitespace();
                let tag = words
                    .next()
                    .ok_or_else(|| anyhow!("activate wants a tag, got {arg:?}"))?;
                let on = words.next() != Some("0");
                ops.push((frame, Op::Activate(tag.to_string(), on)));
            }
            "give" => ops.push((frame, Op::Give(arg.to_string()))),
            "acquire" => ops.push((frame, Op::Acquire(arg.to_string()))),
            "learn" => {
                let ability: i32 = arg
                    .trim()
                    .parse()
                    .with_context(|| format!("learn wants an ability id, got {arg:?}"))?;
                ops.push((frame, Op::Learn(ability)));
            }
            "unlearn" => {
                let ability: i32 = arg
                    .trim()
                    .parse()
                    .with_context(|| format!("unlearn wants an ability id, got {arg:?}"))?;
                ops.push((frame, Op::Unlearn(ability)));
            }
            "spec" => {
                let ability: i32 = arg
                    .trim()
                    .parse()
                    .with_context(|| format!("spec wants an ability id, got {arg:?}"))?;
                ops.push((frame, Op::Specialization(ability)));
            }
            "specs" => ops.push((frame, Op::Specs(arg.to_string()))),
            "skill" => {
                let ability: i32 = arg
                    .trim()
                    .parse()
                    .with_context(|| format!("skill wants an ability id, got {arg:?}"))?;
                ops.push((frame, Op::Skill(ability)));
            }
            "craft" => {
                let mut words = arg.split_whitespace();
                let recipe = words.next().ok_or_else(|| {
                    anyhow!("craft wants a recipe id or product resref, got {arg:?}")
                })?;
                ops.push((
                    frame,
                    Op::Craft(recipe.to_string(), words.next().map(str::to_string)),
                ));
            }
            "wear" => ops.push((frame, Op::Wear(arg.to_string()))),
            "gift" => {
                let mut parts = arg.split_whitespace();
                let resref = parts.next().ok_or_else(|| {
                    anyhow!("gift wants a resref and a companion tag, got {arg:?}")
                })?;
                let tag = parts.next().ok_or_else(|| {
                    anyhow!("gift wants a companion tag after the resref, got {arg:?}")
                })?;
                ops.push((frame, Op::Gift(resref.to_string(), tag.to_string())));
            }
            "approval" => ops.push((frame, Op::Approval(arg.to_string()))),
            "preset" => {
                let mut words = arg.split_whitespace();
                let tag = words
                    .next()
                    .ok_or_else(|| anyhow!("preset wants a companion tag, got {arg:?}"))?;
                let index = words
                    .next()
                    .map(|n| {
                        n.parse()
                            .with_context(|| format!("preset wants an index, got {n:?}"))
                    })
                    .transpose()?;
                ops.push((frame, Op::Preset(tag.to_string(), index)));
            }
            "store" => ops.push((frame, Op::Store(arg.to_string()))),
            "crafting" if arg == "open" => ops.push((frame, Op::OpenCrafting)),
            "recipe" => {
                let id = arg
                    .parse()
                    .with_context(|| format!("recipe wants a recipe id, got {arg:?}"))?;
                ops.push((frame, Op::LearnRecipe(id)));
            }
            "itemupgrade" if arg == "open" => ops.push((frame, Op::OpenItemUpgrade)),
            "chanters" => {
                let mut words = arg.split_whitespace();
                let board: i32 = match (words.next(), words.next()) {
                    (Some("open"), Some(board)) => board
                        .parse()
                        .with_context(|| format!("chanters wants a board ID, got {arg:?}"))?,
                    _ => bail!("chanters wants `open BOARD`, got {arg:?}"),
                };
                ops.push((frame, Op::OpenChanters(board)));
            }
            "selectall" => ops.push((frame, Op::SelectAll)),
            "select" => {
                let mut parts = arg.split_whitespace();
                let slot: usize = parts
                    .next()
                    .and_then(|n| n.parse().ok())
                    .filter(|n| (1..=4).contains(n))
                    .ok_or_else(|| anyhow!("select wants a slot 1 to 4, got {arg:?}"))?;
                ops.push((frame, Op::Select(slot, parts.next() == Some("add"))));
            }
            "canlevelup" => ops.push((frame, Op::CanLevelUp)),
            "levelup" if arg == "finish" => ops.push((frame, Op::FinishLevelUp)),
            "levelup" => ops.push((frame, Op::LevelUp)),
            "plotaction" => {
                let mut words = arg.split_whitespace();
                let what = words.next().unwrap_or("").to_string();
                let mut number = |name: &str| -> Result<i32> {
                    words
                        .next()
                        .unwrap_or("0")
                        .parse()
                        .with_context(|| format!("plotaction {what} wants {name} as a number"))
                };
                let a = number("A")?;
                let b = number("B")?;
                ops.push((frame, Op::PlotAction(what, a, b)));
            }
            "linecuts" => ops.push((frame, Op::LineCuts(arg != "off"))),
            "achievements" => ops.push((frame, Op::Achievements)),
            "achievement" => match arg.strip_prefix("id ") {
                Some(id) => {
                    let id: i32 = id
                        .trim()
                        .parse()
                        .with_context(|| format!("achievement id wants a number, got {id:?}"))?;
                    ops.push((frame, Op::AchievementId(id)));
                }
                None => ops.push((frame, Op::Achievement(arg.to_string()))),
            },
            "xp" => ops.push((
                frame,
                Op::Xp(
                    arg.parse()
                        .with_context(|| format!("xp wants a total, got {arg:?}"))?,
                ),
            )),
            "quick" => {
                let n: usize = arg
                    .parse()
                    .ok()
                    .filter(|n| (1..=10).contains(n))
                    .ok_or_else(|| anyhow!("quick wants a slot 1 to 10, got {arg:?}"))?;
                ops.push((frame, Op::Quick(n)));
            }
            "quickset" => {
                let (slot, ability) = arg
                    .split_once(':')
                    .ok_or_else(|| anyhow!("quickset wants SLOT:ABILITY, got {arg:?}"))?;
                let n: usize = slot
                    .parse()
                    .ok()
                    .filter(|n| (1..=10).contains(n))
                    .ok_or_else(|| anyhow!("quickset wants a slot 1 to 10, got {slot:?}"))?;
                let ability: i32 = ability
                    .parse()
                    .with_context(|| format!("quickset wants an ability id, got {ability:?}"))?;
                ops.push((frame, Op::QuickSet(n, ability)));
            }
            "ability" => {
                let (id, tag) = match arg.split_once(char::is_whitespace) {
                    Some((id, tag)) => (id, Some(tag.trim().to_string()).filter(|t| !t.is_empty())),
                    None => (arg, None),
                };
                let ability: i32 = id
                    .parse()
                    .with_context(|| format!("ability wants an ability id, got {id:?}"))?;
                match tag.as_deref().and_then(|t| parse_pair(t).ok()) {
                    Some((x, y)) => ops.push((frame, Op::AbilityAt(ability, [x as f32, y as f32]))),
                    None => ops.push((frame, Op::Ability(ability, tag))),
                }
            }
            "tactics" if arg == "open" => ops.push((frame, Op::OpenTactics)),
            "gui" => {
                let (verb, rest) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
                let rest = rest.trim();
                match verb {
                    "open" if !rest.is_empty() => ops.push((frame, Op::GuiOpen(rest.to_string()))),
                    "send" if !rest.is_empty() => {
                        let mut words = rest.split_whitespace().map(str::to_string).peekable();
                        // `play gui send journal: Name args` names the screen; a HUD movie (quickbar:) too
                        let movie = words
                            .next_if(|w| w.ends_with(':'))
                            .map(|w| w.trim_end_matches(':').to_string());
                        let name = words.next().unwrap_or_default();
                        ops.push((frame, Op::GuiSend(movie, name, words.collect())));
                    }
                    "close" => ops.push((frame, Op::GuiClose)),
                    "call" => {
                        let (movie, function) = rest
                            .split_once(char::is_whitespace)
                            .with_context(|| format!("gui call wants MOVIE FUNCTION, got {rest:?}"))?;
                        ops.push((frame, Op::GuiCall(movie.into(), function.trim().into())));
                    }
                    _ => bail!(
                        "gui wants open NAME, send NAME [ARGS], call MOVIE FUNCTION or close, got {arg:?}"
                    ),
                }
            }
            "tactics" => {
                let mut entries = Vec::new();
                for entry in arg.split(',').map(str::trim).filter(|e| !e.is_empty()) {
                    let fields: Vec<i32> = entry
                        .split(':')
                        .map(|f| {
                            f.trim().parse().with_context(|| {
                                format!("tactics wants T:C:K:P numbers, got {entry:?}")
                            })
                        })
                        .collect::<Result<_>>()?;
                    let [target, condition, command, param] = fields[..] else {
                        bail!("tactics wants T:C:K:P per entry, got {entry:?}");
                    };
                    entries.push((target, condition, command, param));
                }
                ops.push((frame, Op::Tactics(entries)));
            }
            "vfx" => {
                let (id, seconds) = arg.split_once(char::is_whitespace).unwrap_or((arg, "0"));
                let id: i32 = id
                    .parse()
                    .with_context(|| format!("vfx wants a vfx_base id, got {arg:?}"))?;
                let seconds: f32 = seconds
                    .trim()
                    .parse()
                    .with_context(|| format!("vfx wants ID [SECONDS], got {arg:?}"))?;
                ops.push((frame, Op::Vfx(id, seconds)));
            }
            "reference-camera" => {
                let values = arg
                    .split_whitespace()
                    .map(str::parse::<f32>)
                    .collect::<Result<Vec<_>, _>>()?;
                let [x, y, z, yaw, pitch, fov, near, far] = values[..] else {
                    return Err(anyhow!(
                        "reference-camera wants X Y Z YAW PITCH FOV NEAR FAR"
                    ));
                };
                if !values.iter().all(|v| v.is_finite())
                    || !(0.0 < fov && fov < 180.0)
                    || pitch.abs() >= 90.0
                    || near <= 0.0
                    || far <= near
                {
                    return Err(anyhow!("invalid reference-camera pose or projection"));
                }
                ops.push((
                    frame,
                    Op::ReferenceCamera(viewer::camera::Camera {
                        eye: glam::Vec3::new(x, y, z),
                        yaw: yaw.to_radians(),
                        pitch: pitch.to_radians(),
                        roll: 0.0,
                        near,
                        far,
                        projection: viewer::camera::Projection::Perspective,
                        fov_y: fov.to_radians(),
                    }),
                ));
            }
            "camera" => {
                let mut words = arg.split_whitespace();
                let mode = words.next().unwrap_or("front").to_string();
                let mut number = |what: &str| -> Result<Option<f32>> {
                    words
                        .next()
                        .map(|w| {
                            w.parse()
                                .with_context(|| format!("camera {what} wants a number, got {w:?}"))
                        })
                        .transpose()
                };
                let pitch = number("pitch")?;
                let distance = number("distance")?;
                ops.push((frame, Op::Camera(mode, pitch, distance)));
            }
            "send" => {
                let (tag, point) = arg
                    .split_once(char::is_whitespace)
                    .ok_or_else(|| anyhow!("send wants TAG x,y, got {arg:?}"))?;
                let (x, y) = parse_pair(point.trim())?;
                ops.push((frame, Op::Send(tag.to_string(), x as f32, y as f32)));
            }
            "slideshow" => ops.push((frame, Op::Slideshow(arg.to_string()))),
            "cutscene" => ops.push((frame, Op::Cutscene(arg.to_string()))),
            "wait" => {
                frame += arg
                    .parse::<u64>()
                    .with_context(|| format!("wait wants frames, got {arg:?}"))?;
            }
            "flag" => ops.push((frame, Op::PlotFlags(arg.to_string()))),
            "plot" => {
                let (resref, bit) = arg
                    .split_once(char::is_whitespace)
                    .ok_or_else(|| anyhow!("plot wants RESREF N, got {arg:?}"))?;
                let bit: i32 = bit
                    .trim()
                    .parse()
                    .with_context(|| format!("plot wants a flag number, got {bit:?}"))?;
                ops.push((frame, Op::PlotBit(resref.to_string(), bit)));
            }
            "plotclear" => {
                let (resref, bit) = arg
                    .split_once(char::is_whitespace)
                    .ok_or_else(|| anyhow!("plotclear wants RESREF N, got {arg:?}"))?;
                let bit: i32 = bit
                    .trim()
                    .parse()
                    .with_context(|| format!("plotclear wants a flag number, got {bit:?}"))?;
                ops.push((frame, Op::PlotClear(resref.to_string(), bit)));
            }
            "unhear" => {
                let strref: u32 = arg
                    .trim()
                    .parse()
                    .with_context(|| format!("unhear wants a string ref, got {arg:?}"))?;
                ops.push((frame, Op::Unhear(strref)));
            }
            "gender" => {
                let gender: u32 = arg
                    .trim()
                    .parse()
                    .with_context(|| format!("gender wants 1 (male) or 2 (female), got {arg:?}"))?;
                ops.push((frame, Op::Gender(gender)));
            }
            "modint" => {
                let (name, value) = arg
                    .split_once(char::is_whitespace)
                    .ok_or_else(|| anyhow!("modint wants NAME N, got {arg:?}"))?;
                let value: i32 = value
                    .trim()
                    .parse()
                    .with_context(|| format!("modint wants a number, got {value:?}"))?;
                ops.push((frame, Op::ModuleInt(name.to_string(), value)));
            }
            "setlocal" => {
                let usage = || anyhow!("setlocal wants TAG NAME N, got {arg:?}");
                let mut words = arg.split_whitespace();
                let (tag, name, value) = (
                    words.next().ok_or_else(usage)?,
                    words.next().ok_or_else(usage)?,
                    words.next().ok_or_else(usage)?,
                );
                let value: i32 = value
                    .parse()
                    .with_context(|| format!("setlocal wants a number, got {value:?}"))?;
                ops.push((
                    frame,
                    Op::ObjectInt(tag.to_string(), name.to_string(), value),
                ));
            }
            "death" => ops.push((frame, Op::Death)),
            "shake" => {
                let row: i32 = arg.parse().with_context(|| {
                    format!("shake wants a `screenshake` row (2 is the critical hit), got {arg:?}")
                })?;
                ops.push((frame, Op::Shake(row)));
            }
            "codex" => ops.push((
                frame,
                Op::Codex((arg != "now" && !arg.is_empty()).then(|| arg.to_string())),
            )),
            "area" => ops.push((frame, Op::Area(arg.to_string()))),
            "loadhint" if arg == "off" => ops.push((frame, Op::LoadHintOff)),
            "loadscreen" => ops.push((
                frame,
                Op::LoadScreen(match arg.trim() {
                    "light" => "lightloading",
                    "fade" => "fadetoblackloading",
                    _ => return Err(anyhow!("loadscreen wants light or fade, got {arg:?}")),
                }),
            )),
            "loadhint" => {
                let mut words = arg.split_whitespace().map(str::parse::<i32>);
                let row = words
                    .next()
                    .and_then(Result::ok)
                    .ok_or_else(|| anyhow!("loadhint wants ROW [SHEET], got {arg:?}"))?;
                let sheet = words.next().and_then(Result::ok).unwrap_or(206);
                ops.push((frame, Op::LoadHint(row, sheet)));
            }
            "pathcensus" => {
                let mut words = arg.split_whitespace();
                let goals = words
                    .next()
                    .and_then(|w| w.parse().ok())
                    .ok_or_else(|| anyhow!("pathcensus wants N [SEED], got {arg:?}"))?;
                let seed = words.next().and_then(|w| w.parse().ok()).unwrap_or(1);
                ops.push((frame, Op::PathCensus(goals, seed)));
            }
            "pool" => ops.push((frame, Op::Pool(arg.to_string()))),
            "worldmap" => ops.push((frame, Op::WorldMap)),
            "fademap" => ops.push((frame, Op::FadeMap)),
            "pin" => ops.push((frame, Op::Pin(arg.to_string()))),
            "pinstate" => {
                let (tag, state) = arg
                    .split_once(char::is_whitespace)
                    .ok_or_else(|| anyhow!("pinstate wants TAG STATE, got {arg:?}"))?;
                let state: i32 = state
                    .trim()
                    .parse()
                    .with_context(|| format!("pinstate wants a state, got {state:?}"))?;
                ops.push((frame, Op::PinState(tag.to_string(), state)));
            }
            "picker" => {
                let status: i32 = arg
                    .parse()
                    .with_context(|| format!("picker wants a status (0, 1 or 2), got {arg:?}"))?;
                ops.push((frame, Op::Picker(status)));
            }
            "pickerstatus" => {
                let status: i32 = arg.parse().with_context(|| {
                    format!("pickerstatus wants a status (0, 1 or 2), got {arg:?}")
                })?;
                ops.push((frame, Op::PickerStatus(status)));
            }
            "pick" => {
                let mut parts = arg.split_whitespace();
                let tag = parts
                    .next()
                    .ok_or_else(|| anyhow!("pick wants a tag, got {arg:?}"))?;
                let remove = match parts.next() {
                    None => None,
                    Some("remove") => Some(
                        parts
                            .next()
                            .ok_or_else(|| anyhow!("pick remove wants a tag, got {arg:?}"))?
                            .to_string(),
                    ),
                    Some(other) => {
                        bail!("pick wants a tag and an optional remove TAG, got {other:?}")
                    }
                };
                ops.push((frame, Op::Pick(tag.to_string(), remove)));
            }
            "camp" => match arg {
                "enter" => ops.push((frame, Op::Camp(true))),
                "leave" => ops.push((frame, Op::Camp(false))),
                other => bail!("camp wants enter or leave, got {other:?}"),
            },
            "popup" => {
                let (text, kind) = arg.split_once(' ').unwrap_or((arg, "3"));
                let text: i32 = text
                    .parse()
                    .with_context(|| format!("popup wants a string reference, got {arg:?}"))?;
                let kind: i32 = kind.trim().parse().unwrap_or(3);
                ops.push((frame, Op::Popup(text, kind)));
            }
            "training" => {
                let step: i32 = arg
                    .parse()
                    .with_context(|| format!("training wants a step number, got {arg:?}"))?;
                ops.push((frame, Op::Training(step)));
            }
            "trainevent" => {
                let event: i32 = arg
                    .parse()
                    .with_context(|| format!("trainevent wants an event id, got {arg:?}"))?;
                ops.push((frame, Op::TrainEvent(event)));
            }
            "until" => {
                let (until, max) = parse_until(arg)?;
                ops.push((frame, Op::Until(until, max, 0)));
            }
            other => bail!("unknown script op {other:?}"),
        }
    }
    Ok(ops)
}

pub(super) fn parse_pair(text: &str) -> Result<(f64, f64)> {
    let (x, y) = text
        .split_once(',')
        .ok_or_else(|| anyhow!("wants x,y, got {text:?}"))?;
    Ok((x.trim().parse()?, y.trim().parse()?))
}

/// The condition and the frame cap of `until area RESREF MAXFRAMES` or `until plot RESREF|GUID FLAG MAXFRAMES`.
fn parse_until(arg: &str) -> Result<(Until, u32)> {
    let cap = |w: &str| -> Result<u32> {
        w.parse()
            .with_context(|| format!("until wants a frame cap, got {w:?}"))
    };
    match arg.split_whitespace().collect::<Vec<_>>().as_slice() {
        ["area", resref, max] => Ok((Until::Area(resref.to_string()), cap(max)?)),
        ["explore", max] => Ok((Until::Explore, cap(max)?)),
        ["plot", plot, flag, max] => {
            let flag: i32 = flag
                .parse()
                .with_context(|| format!("until plot wants a flag number, got {flag:?}"))?;
            Ok((Until::Plot(plot.to_string(), flag), cap(max)?))
        }
        _ => bail!(
            "until wants `area RESREF MAXFRAMES`, `plot RESREF|GUID FLAG MAXFRAMES` or `explore MAXFRAMES`, got {arg:?}"
        ),
    }
}

/// What an `until` hold does on a frame: `met` is whether its condition holds now (None when the plot is not in the
/// install, which no frame can change), and `waited` is the frames it has held so far, at most `max`.
#[derive(Debug, PartialEq)]
pub(super) enum UntilStep {
    Met,
    Hold,
    TimedOut,
    Unknown,
}

pub(super) fn until_step(met: Option<bool>, waited: u32, max: u32) -> UntilStep {
    match met {
        None => UntilStep::Unknown,
        Some(true) => UntilStep::Met,
        Some(false) if waited < max => UntilStep::Hold,
        Some(false) => UntilStep::TimedOut,
    }
}

/// The id nearest to `me` among `points` (id, x, y); the first one wins a tie.
pub(super) fn nearest_point(
    points: impl IntoIterator<Item = (nwscript::ObjectId, f32, f32)>,
    me: (f32, f32),
) -> Option<nwscript::ObjectId> {
    let mut best: Option<(f32, nwscript::ObjectId)> = None;
    for (id, x, y) in points {
        let d = (x - me.0).hypot(y - me.1);
        if best.is_none_or(|(b, _)| d < b) {
            best = Some((d, id));
        }
    }
    best.map(|(_, id)| id)
}

/// The nearest of `points` within `reach` metres of `me` (any distance when `reach` is None).
pub(super) fn nearest_in_reach(
    points: impl IntoIterator<Item = (nwscript::ObjectId, f32, f32)>,
    me: (f32, f32),
    reach: Option<f32>,
) -> Option<nwscript::ObjectId> {
    nearest_point(
        points
            .into_iter()
            .filter(|&(_, x, y)| reach.is_none_or(|r| (x - me.0).hypot(y - me.1) <= r)),
        me,
    )
}

impl Play {
    /// The debug ops `walk`, `place` and `attack` of the scripted input.
    /// Debug: set the state of the placeable tagged `tag` to `state`, from 0 (its blueprint's
    /// state is not read here), as `SetPlaceableState` does, so the change plays its animation.
    /// The `gift` op (a debug aid): make the blueprint `resref` for the hero, then send the message the inventory
    /// sends for a gift, `GameModeController.GiftItem` with the companion and the item, through the inventory's own
    /// command path. The companion is the party member tagged `tag`. The scripts make the approval change when the
    /// gift's signals are dispatched (on the next tick), so the approval is read by `approval TAG` after it.
    pub(super) fn gift(&mut self, resref: &str, tag: &str) {
        let Some(item) = self.world.give_hero_item(resref) else {
            self.log(format_args!("cannot give {resref}"));
            return;
        };
        let Some(companion) = self.companion_tagged(tag) else {
            self.log(format_args!("gift: no party member tagged {tag}"));
            return;
        };
        let Some(owner) = self.world.hero() else {
            return;
        };
        let args = [companion.0.to_string(), item.0.to_string()];
        let Some(command) = dragonage::screens_backend::inventory::command(
            &self.world,
            "GameModeController.GiftItem",
            &args,
        ) else {
            self.log(format_args!("gift: the message was not understood"));
            return;
        };
        let view = dragonage::screens_backend::inventory::View {
            owner,
            container: None,
        };
        let line = dragonage::screens_backend::inventory::apply(&mut self.world, view, command);
        self.log(format_args!("gift {resref} to {tag}: {line}"));
    }

    /// Log the tactic rows of the companion tagged `tag` (enabled count, the preset id) and the predefined presets the Tactics
    /// screen offers it; with `index`, load that predefined preset first (the screen's pick, `World::load_preset`).
    pub(super) fn preset(&mut self, tag: &str, index: Option<usize>) {
        let Some(companion) = self.companion_tagged(tag) else {
            self.log(format_args!("preset: no companion tagged {tag}"));
            return;
        };
        let offered = self.world.predefined_presets(companion);
        let loaded = index.map(|i| {
            self.world
                .load_preset(companion, i, dragonage::tactics::PRESET_PREDEFINED)
        });
        let list = self.world.tactic_list(companion);
        let enabled = list.iter().filter(|t| t.enabled).count();
        let line = format!(
            "preset {tag}: {enabled} of {} rows enabled, preset id {}, offered {offered:?}{}",
            list.len(),
            self.world.tactic_preset_id(companion),
            loaded.map_or(String::new(), |ok| format!(
                ", load {} -> {ok}",
                index.unwrap_or(0)
            ))
        );
        self.log(format_args!("{line}"));
    }

    /// The party member tagged `tag`, if there is one.
    fn party_member_tagged(&self, tag: &str) -> Option<nwscript::ObjectId> {
        self.world
            .party()
            .into_iter()
            .find(|&id| self.world.object(id).is_some_and(|o| o.tag == tag))
    }

    /// The companion tagged `tag` in the party, in camp or in the pool (the `approval` op's search).
    fn companion_tagged(&self, tag: &str) -> Option<nwscript::ObjectId> {
        self.party_member_tagged(tag).or_else(|| {
            self.world
                .in_camp_followers()
                .into_iter()
                .chain(self.world.pool_members())
                .find(|&id| self.world.object(id).is_some_and(|o| o.tag == tag))
        })
    }

    /// Debug: log the approval of the companion tagged `tag` and its band (the `approval` op): a party member, a
    /// camp companion or a pool member.
    pub(super) fn approval(&mut self, arg: &str) {
        // `approval TAG N` first sets the stored approval (a debug helper: the band abilities the scripts grant on a
        // change are not touched; to run them set a flag of the companion's `plt_genpt_app_*` plot, flags 0 to 5 are
        // +1 +2 +4 +7 +12 +20 and 6 to 11 are -1 -3 -5 -10 -15 -20), then reports it as `approval TAG` does
        let (tag, set) = match arg.split_once(char::is_whitespace) {
            Some((tag, n)) => (tag, n.trim().parse::<i32>().ok()),
            None => (arg, None),
        };
        if let (Some(value), Some(companion)) = (set, self.companion_tagged(tag)) {
            // the change shows in the notification area as `AdjustFollowerApproval`'s notify argument does (pass 696:
            // the window run of the debug op showed no entry; the scripts' own change, `play plot genpt_app_*`, did)
            self.world.set_follower_approval_noted(companion, value);
        }
        let Some(companion) = self.companion_tagged(tag) else {
            self.log(format_args!("approval: no companion tagged {tag}"));
            return;
        };
        let value = self.world.follower_approval(companion);
        let band = self.world.approval_band_label(value);
        // The notification area's entries (the alerts still listed): the last one's change, as the movie shows it.
        let alerts = self.world.party_alerts();
        let shown = match alerts.last() {
            Some(alert) => format!("{} alert(s), last {:+}", alerts.len(), alert.integer_arg),
            None => "no alert".to_string(),
        };
        // The band bonuses are the `follower_bonuses` abilities, 90200 to 90229: the scripts add one when the approval
        // climbs into a band and remove it when it falls out (`Approval_AddFollowerBonusAbility`)
        let bonuses: Vec<i32> = (90200..90230)
            .filter(|&ability| self.world.knows_ability(companion, ability))
            .collect();
        self.log(format_args!(
            "approval {tag}: {value} ({band}); {shown}; bonus abilities {bonuses:?}"
        ));
    }

    pub(super) fn set_state(&mut self, tag: &str, state: i32, at: Option<(f64, f64)>) {
        let candidates: Vec<nwscript::ObjectId> = self
            .tracked
            .iter()
            .map(|t| t.object)
            .filter(|&id| {
                self.world
                    .object(id)
                    .is_some_and(|o| o.tag.eq_ignore_ascii_case(tag))
            })
            .collect();
        // The first with the tag, or the one nearest to the given point
        let found = match at {
            None => candidates.first().copied(),
            Some((x, y)) => candidates.iter().copied().min_by(|&a, &b| {
                let dist = |id: nwscript::ObjectId| {
                    self.world.object(id).map_or(f64::MAX, |o| {
                        (f64::from(o.position[0]) - x).hypot(f64::from(o.position[1]) - y)
                    })
                };
                dist(a).total_cmp(&dist(b))
            }),
        };
        let Some(id) = found else {
            self.log(format_args!("scripted state: no object tagged {tag}"));
            return;
        };
        let from = self
            .world
            .object(id)
            .and_then(|o| o.overrides.placeable_state)
            .unwrap_or(0);
        if let Some(object) = self.world.object_mut(id) {
            object.overrides.placeable_state = Some(state);
        }
        self.world.note_placeable_change(id, from, state);
    }

    /// Whether no fight is going on: the lead is idle (no order queued) and not in combat, and no living hostile creature is.
    fn is_calm(&mut self) -> bool {
        let lead = self.lead();
        if self.world.is_in_combat(lead) || !self.world.command_queue(lead).is_empty() {
            return false;
        }
        let ids: Vec<_> = self.tracked.iter().map(|t| t.object).collect();
        !ids.into_iter().any(|id| {
            id != lead
                && super::combat::holds_calm(
                    self.world.is_dead(id),
                    self.world.object(id).is_some_and(|o| o.static_creature),
                    self.world.is_hostile_to(lead, id),
                    self.world.is_in_combat(id),
                )
        })
    }

    /// Whether the condition of an `until` hold is met now: the area is the resref, or the plot flag is set as the scripts
    /// read it. None when the plot is not in the install (see [`UntilStep`]).
    fn until_met(&mut self, until: &Until) -> Option<bool> {
        match until {
            Until::Area(resref) => Some(self.area.resref.eq_ignore_ascii_case(resref)),
            Until::Plot(plot, flag) => self.world.debug_plot_flag(plot, *flag),
            Until::Explore => Some(!self.world.in_combat_mode()),
        }
    }

    /// `pathcensus`: see [`Op::PathCensus`]. One line per failed goal and a summary line.
    fn path_census(&mut self, goals: usize, seed: u64) {
        use dragonage::actions::CensusOutcome;
        let Some(start) = self.world.object(self.hero).map(|o| o.position) else {
            return;
        };
        let rows = self.world.path_census(start, goals, seed);
        let (mut ok, mut no_route, mut blocked, mut door) = (0, 0, 0, 0);
        let mut reasons: std::collections::BTreeMap<String, usize> = Default::default();
        for row in &rows {
            match &row.outcome {
                CensusOutcome::Ok => ok += 1,
                CensusOutcome::ThroughDoor => door += 1,
                CensusOutcome::NoRoute(why) => {
                    no_route += 1;
                    *reasons.entry(why.clone()).or_default() += 1;
                    self.log(format_args!(
                        "census: no route to ({:.1},{:.1}): {why}",
                        row.goal[0], row.goal[1]
                    ));
                }
                CensusOutcome::WalkerBlocked(cell, detail) => {
                    blocked += 1;
                    self.log(format_args!(
                        "census: walker blocked on the route to ({:.1},{:.1}) at cell {cell:?}: {detail}",
                        row.goal[0], row.goal[1]
                    ));
                }
            }
        }
        self.log(format_args!(
            "census: start ({:.1},{:.1}) goals {} ok {ok} door {door} no_route {no_route} walker_blocked {blocked}",
            start[0],
            start[1],
            rows.len()
        ));
        for (why, count) in reasons {
            self.log(format_args!("census: reason x{count}: {why}"));
        }
    }

    pub(super) fn debug_op(&mut self, op: &Op) {
        let z = self
            .world
            .object(self.hero)
            .map(|o| o.position[2])
            .unwrap_or_default();
        match op {
            Op::Walk(x, y) => self.walk_to([*x, *y, z]),
            Op::Place(x, y) => {
                // Stand on the floor there: keeping the old z put the hero (and the camera behind) under the East
                // Brecilian hills, a view from below the terrain (pass 790). The probe starts 40 m above the old z
                // and falls back to it where there is no floor.
                let z = self
                    .world
                    .area_collision()
                    .and_then(|c| c.floor_height(*x, *y, z + 40.0))
                    .unwrap_or(z);
                if let Some(o) = self.world.object_mut(self.hero) {
                    o.position = [*x, *y, z];
                }
            }
            Op::Send(tag, x, y) => {
                let found = self
                    .tracked
                    .iter()
                    .find(|t| {
                        self.world
                            .object(t.object)
                            .is_some_and(|o| o.tag.eq_ignore_ascii_case(tag))
                    })
                    .map(|t| t.object);
                if let Some(id) = found {
                    let z = self.world.object(id).map_or(0.0, |o| o.position[2]);
                    let handle = new_command(
                        CommandType::MoveToLocation,
                        Body::Walk {
                            goals: vec![Goal::Point([*x, *y, z])],
                            fast: false,
                            straight: false,
                        },
                    );
                    self.world.clear_commands(id, true);
                    self.world.add_command(id, &handle, true, false, None);
                }
            }
            Op::Use(tag) => {
                if self.world.in_combat_mode() {
                    self.log(format_args!(
                        "use {tag}: the game mode is combat, an exit refuses it (placeable_core: Cannot do this while in combat)"
                    ));
                }
                // Several objects can share a tag (the doors of a room): the nearest to the hero
                let hero = self
                    .world
                    .object(self.hero)
                    .map(|o| o.position)
                    .unwrap_or_default();
                let found = self
                    .tracked
                    .iter()
                    .enumerate()
                    .filter_map(|(index, t)| {
                        let o = self.world.object(t.object)?;
                        if !o.tag.eq_ignore_ascii_case(tag) || self.object_of(index as u32 + 1).is_none() {
                            return None;
                        }
                        let d = (o.position[0] - hero[0]).hypot(o.position[1] - hero[1]);
                        Some((d, index))
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, index)| index);
                match found {
                    Some(index) => self.interact(index),
                    None => {
                        // Objects the scene does not draw (an area exit with no model) are not
                        // tracked: a usable placeable is used, and a trigger is walked onto. The
                        // nearest one with this tag is taken (an area can hold a copy of a trigger
                        // at the origin, see the blockers doc).
                        let nearest = self
                            .world
                            .objects_with_tag(tag)
                            .iter()
                            .filter_map(|&id| {
                                let o = self.world.object(id)?;
                                // Never turn an unavailable actor into a walk to its coordinates.
                                (o.active && o.object_type & object_type::CREATURE == 0)
                                    .then_some((id, o.position))
                            })
                            .min_by(|a, b| {
                                let d = |p: &[f32; 3]| (p[0] - hero[0]).hypot(p[1] - hero[1]);
                                d(&a.1).total_cmp(&d(&b.1))
                            });
                        match nearest {
                            Some((id, point)) => {
                                // A trap a party member has found is used (disarmed) though its UTP is not `Useable`:
                                // the player clicks it (pass 722, the tripwire of the castle's main floor)
                                let usable_placeable = self.world.object(id).is_some_and(|o| {
                                    o.usable
                                        && o.object_type & dragonage::world::object_type::PLACEABLE
                                            != 0
                                }) || self.world.found_trap(id);
                                if usable_placeable {
                                    self.use_object(id, Then::Nothing);
                                } else {
                                    self.walk_to(point);
                                }
                            }
                            None => self.log(format_args!("scripted use: no available object tagged {tag}")),
                        }
                    }
                }
            }
            Op::Attack(tag, reach) => {
                // The nearest living hostile creature with this tag (several share one, the thugs); else the world's
                // spawned creature with it; else the nearest living hostile whose tag starts with it (the Prelude's
                // rats are `bhn100cr_rat_giant_N`). With a reach, only a creature within it counts.
                // A spawned creature has no drawn model, so it is not tracked: the world's tag finds it
                let hero = self
                    .world
                    .object(self.hero)
                    .map(|o| o.position)
                    .unwrap_or_default();
                let spawned = self
                    .world
                    .nearest_living_creature_with_tag(tag, hero, *reach);
                let target = self
                    .nearest_hostile_tagged(tag, false, *reach)
                    .or(spawned)
                    .or_else(|| self.nearest_hostile_tagged(tag, true, *reach));
                match target {
                    Some(target) => {
                        let ok = self.attack_hostile(target);
                        self.attack_prefix = Some(tag.to_string());
                        self.log(format_args!("scripted attack on {tag}: hostile {ok}"));
                    }
                    None => match reach {
                        Some(r) => self.log(format_args!(
                            "scripted attack: no living creature tagged {tag} within {r} m ({} objects carry the tag, hero at {:.1},{:.1})",
                            self.world.objects_with_tag(tag).len(),
                            hero[0],
                            hero[1]
                        )),
                        None => self.log(format_args!("scripted attack: no creature tagged {tag}")),
                    },
                }
            }
            _ => {}
        }
    }

    /// The nearest living creature hostile to the lead whose tag starts with `prefix` (case ignored).
    pub(super) fn nearest_hostile_tagged(
        &mut self,
        tag: &str,
        prefix: bool,
        reach: Option<f32>,
    ) -> Option<nwscript::ObjectId> {
        let lead = self.lead();
        let me = self.world.object(lead)?.position;
        let tag = tag.to_ascii_lowercase();
        let candidates: Vec<_> = self
            .tracked
            .iter()
            .map(|t| t.object)
            .filter(|&id| {
                self.world.object(id).is_some_and(|o| {
                    let own = o.tag.to_ascii_lowercase();
                    if prefix {
                        own.starts_with(&tag)
                    } else {
                        own == tag
                    }
                })
            })
            .collect();
        let mut living = Vec::new();
        for id in candidates {
            if self.world.is_dead(id) || !self.world.is_hostile_to(lead, id) {
                continue;
            }
            if let Some(p) = self.world.object(id).map(|o| o.position) {
                living.push((id, p[0], p[1]));
            }
        }
        nearest_in_reach(living, (me[0], me[1]), reach)
    }

    /// Set the state of the world map's pin tagged `tag` (the debug op `pinstate`). The map is loaded first, since the
    /// pins are the map's.
    pub(super) fn set_pin_state(&mut self, tag: &str, state: i32) {
        if let Err(e) = worldmap::load_primary(&self.rm, self.world.world_map_mut()) {
            self.log(format_args!("world map not loaded: {e:#}"));
            return;
        }
        let index = self
            .world
            .ui()
            .world_map
            .primary
            .as_ref()
            .and_then(|m| m.pins.iter().find(|p| p.tag.eq_ignore_ascii_case(tag)))
            .map(|p| p.index);
        match index {
            Some(index) => {
                // The debug op is the script's call with its default notify (0)
                self.world
                    .world_map_mut()
                    .set_state_notified(index, state, 0);
                self.log(format_args!("map: pin {tag} is state {state}"));
            }
            None => self.log(format_args!("map: no pin tagged {tag}")),
        }
    }

    /// Apply the scripted inputs due on this frame. A click on the conversation screen is a press
    /// here and a release on the next frame, as the window gets them.
    pub(super) fn run_script(&mut self, frame: u64) {
        if let Some(at) = self.dialogue_release.take() {
            if self.dialogue_shown() {
                self.dialogue_button(at, false);
            }
        }
        while self.script.front().is_some_and(|&(at, _)| at <= frame) {
            let (at, op) = self.script.pop_front().expect("checked above");
            if dragonage::conversation::talk_log_enabled() {
                println!("[script-op] frame {frame} (due {at}): {op:?}");
            }
            match op {
                Op::Click(x, y) if self.dialogue_shown() => {
                    self.dialogue_button((x, y), true);
                    self.dialogue_release = Some((x, y));
                }
                Op::Click(x, y) if self.game_modal() => {
                    let size = self.size;
                    if let Some(game) = self.game_screens.as_mut() {
                        game.press((x, y), size);
                    }
                }
                Op::Click(x, y) => {
                    self.cursor = Some((x, y));
                    self.clicks.push(super::input::WorldClick::Replay((x, y)));
                }
                Op::Hover(x, y) if self.game_modal() => {
                    let size = self.size;
                    if let Some(game) = self.game_screens.as_mut() {
                        game.move_to((x, y), size);
                    }
                }
                // The window's pointer move: it also reaches the HUD (its rollovers)
                Op::Hover(x, y) => self.cursor_moved(x, y),
                Op::Walk(..) | Op::Place(..) | Op::Attack(..) | Op::Use(_) | Op::Send(..) => {
                    self.debug_op(&op)
                }
                Op::Slideshow(resref) => self.begin_slideshow(&resref),
                Op::Cutscene(resref) => {
                    let started = self.world.start_cutscene_resref(&resref, self.hero);
                    self.log(format_args!("cutscene {resref}: started {started}"));
                }
                Op::SetState(tag, state, at) => self.set_state(&tag, state, at),
                Op::Party(resref) => match self.world.add_follower(&resref) {
                    Ok(id) => self.log(format_args!("{resref} joins the party as {id:?}")),
                    Err(e) => self.log(format_args!("cannot add {resref}: {e}")),
                },
                Op::Kill(tag) if tag == "hostiles" => {
                    // Debug: every living creature hostile to the hero, killed in order.
                    let hero = self.hero;
                    let mut killed = 0;
                    for id in self.world.area_instances() {
                        let creature = self.world.object(id).is_some_and(|o| {
                            o.object_type & dragonage::world::object_type::CREATURE != 0
                        });
                        if creature
                            && !self.world.is_dead(id)
                            && self.world.is_hostile_to(hero, id)
                            && self.world.kill_creature(id, hero)
                        {
                            killed += 1;
                        }
                    }
                    self.log(format_args!("kill hostiles: {killed} dying"));
                }
                Op::Hurt(spec) => {
                    let hero = self.hero;
                    let (tag, amount) = spec.rsplit_once(' ').unwrap_or((spec.as_str(), ""));
                    match (amount.parse::<f32>(), self.tagged_or_hero(tag)) {
                        (Ok(amount), Some(target)) => {
                            let dying = self.world.damage_creature(target, amount, hero);
                            self.log(format_args!(
                                "hurt {tag} by {amount}: dying {dying}; dead {}",
                                self.world.is_dead(target)
                            ));
                        }
                        (Err(_), _) => {
                            self.log(format_args!("hurt: wants TAG AMOUNT, got {spec:?}"))
                        }
                        (_, None) => self.log(format_args!("hurt: no object tagged {tag}")),
                    }
                }
                Op::HoverTag(tag) => {
                    self.hover_pinned = tag
                        .parse::<u32>()
                        .ok()
                        .map(nwscript::ObjectId)
                        .or_else(|| {
                            // "placeable": the first placeable of the area
                            (tag == "placeable")
                                .then(|| {
                                    self.world.area_instances().into_iter().find(|&id| {
                                        self.world.object(id).is_some_and(|o| {
                                            o.object_type
                                                == dragonage::world::object_type::PLACEABLE
                                        })
                                    })
                                })
                                .flatten()
                        })
                        .or_else(|| self.world.object_with_tag_in_play(&tag));
                    let tip = self
                        .hover_pinned
                        .and_then(|id| dragonage::hud_backend::hover_tip(&mut self.world, id));
                    self.log(format_args!(
                        "hover {tag}: {:?} tip {tip:?}",
                        self.hover_pinned
                    ));
                }
                Op::Drain(tag) => match self.tagged_or_hero(&tag) {
                    Some(target) => {
                        self.world.drain_pool(target);
                        self.log(format_args!("drain {tag}: pool emptied"));
                    }
                    None => self.log(format_args!("drain: no object tagged {tag}")),
                },
                Op::Kill(tag) => {
                    let hero = self.hero;
                    match self.tagged_or_hero(&tag) {
                        Some(target) => {
                            let dying = self.world.kill_creature(target, hero);
                            self.log(format_args!(
                                "kill {tag}: {dying}; dead {}",
                                self.world.is_dead(target)
                            ));
                        }
                        None => self.log(format_args!("kill: no object tagged {tag}")),
                    }
                }
                Op::Trade(store, item, buy) => match self.world.debug_trade(&store, &item, buy) {
                    Ok(line) => self.log(format_args!(
                        "{} {item} at {store}: {line}",
                        if buy { "buy" } else { "sell" }
                    )),
                    Err(e) => self.log(format_args!("trade {item} at {store}: {e}")),
                },
                Op::Calm(left) => {
                    // Calm for CALM_FRAMES in a row: a fight that has not started yet (the party just arrived) is
                    // not a calm one
                    self.calm_frames = if self.is_calm() {
                        self.calm_frames + 1
                    } else {
                        0
                    };
                    if left > 0 && self.calm_frames < CALM_FRAMES {
                        self.script.push_front((at, Op::Calm(left - 1)));
                        break;
                    }
                    if self.calm_frames < CALM_FRAMES {
                        // The steps queued behind the wait all run in this frame (pass 694: a `play calm` that timed
                        // out sent a walk and the attacks after it off at once)
                        self.log(format_args!(
                            "calm: timed out, the party is still in a fight; the steps after it run now"
                        ));
                    }
                    self.calm_frames = 0;
                }
                Op::Until(until, max, waited) => {
                    match until_step(self.until_met(&until), waited, max) {
                        UntilStep::Met => {
                            self.log(format_args!("until {until} met at frame {frame}"));
                        }
                        UntilStep::Hold => {
                            self.script
                                .push_front((at, Op::Until(until, max, waited + 1)));
                            break;
                        }
                        UntilStep::TimedOut => {
                            self.log(format_args!("until {until} timed out after {max} frames"));
                        }
                        UntilStep::Unknown => {
                            self.log(format_args!("until {until}: no plot of that name"));
                        }
                    }
                }
                Op::TravelResolve => match self.travel_resolve_step(frame) {
                    TravelStep::Done => {}
                    TravelStep::Wait => {
                        // The rest of the script waits here until the encounter is over
                        self.script.push_front((at, Op::TravelResolve));
                        break;
                    }
                    TravelStep::Exit(tag) => {
                        self.script.push_front((at, Op::TravelResolve));
                        self.script.push_front((frame, Op::Use(tag)));
                        break;
                    }
                },
                Op::Revive => {
                    let n = self.world.resurrect_party();
                    self.log(format_args!("revive: {n} brought back"));
                }
                Op::Resume => {
                    let n = self.world.resurrect_party();
                    if let Some(game) = self.game_screens.as_mut() {
                        game.close_top(crate::screens::death::DEATH);
                    }
                    self.log(format_args!("resume: {n} brought back"));
                }
                Op::Examine(resref) => match self.world.debug_backpack_item(&resref) {
                    Some((item, _)) => {
                        // The page opens over the inventory, as the radial's Inspect opens it
                        self.show_inventory(
                            nwscript::ObjectId::INVALID,
                            nwscript::ObjectId::INVALID,
                        );
                        let token = "GUIInventory.PartyBackpackView.0.Item";
                        self.open_examine(token, false, true, item);
                        self.log(format_args!("examine {resref}: opened"));
                    }
                    None => self.log(format_args!("examine {resref}: none in the party's items")),
                },
                Op::UseItem(resref) => {
                    let user = self.lead();
                    match self.world.debug_backpack_item(&resref) {
                        Some((item, stack)) => match self.world.use_item(user, item) {
                            Ok(target) => self.log(format_args!(
                                "item {resref}: used by {user:?} on {target:?} (stack {stack} -> {})",
                                stack - 1
                            )),
                            Err(e) => self.log(format_args!("item {resref} not used: {e}")),
                        },
                        None => self.log(format_args!("item {resref}: none in the backpack")),
                    }
                }
                Op::Equip(resref) => {
                    // The party pool, as the inventory screen lists it: the backpack and each member's carried items
                    // (a script's CreateItemOnObject on the hero puts the item in the hero's carried list)
                    let item = self.world.party_pool().into_iter().find(|&id| {
                        self.world
                            .object(id)
                            .is_some_and(|o| o.resref.eq_ignore_ascii_case(&resref))
                    });
                    let owner = nwscript::ObjectId::INVALID;
                    match (
                        item,
                        crate::screens::inventory::view_for(&self.world, owner, owner),
                    ) {
                        (Some(item), Some(view)) => {
                            let line = dragonage::screens_backend::inventory::apply(
                                &mut self.world,
                                view,
                                dragonage::screens_backend::inventory::Command::Equip {
                                    item,
                                    slot: None,
                                },
                            );
                            self.log(format_args!("equip {resref}: {line}"));
                        }
                        _ => self.log(format_args!("equip {resref}: not in the hero's backpack")),
                    }
                }
                Op::Unequip(resref) => {
                    let owner = nwscript::ObjectId::INVALID;
                    let worn = crate::screens::inventory::view_for(&self.world, owner, owner).map(
                        |view| {
                            let item = dragonage::screens_backend::inventory::worn(
                                &self.world,
                                view.owner,
                            )
                            .values()
                            .copied()
                            .find(|&id| {
                                self.world
                                    .object(id)
                                    .is_some_and(|o| o.resref.eq_ignore_ascii_case(&resref))
                            });
                            (view, item)
                        },
                    );
                    match worn {
                        Some((view, Some(item))) => {
                            let line = dragonage::screens_backend::inventory::apply(
                                &mut self.world,
                                view,
                                dragonage::screens_backend::inventory::Command::Unequip { item },
                            );
                            self.log(format_args!("unequip {resref}: {line}"));
                        }
                        _ => self.log(format_args!("unequip {resref}: not worn by the hero")),
                    }
                }
                Op::TakeAll(tag) => {
                    // A corpse's loot is its body bag (SpawnBodyBag takes the droppable items there); the worn gear that
                    // is not droppable stays on the body, out of reach, as in the game.
                    let container = self
                        .world
                        .object_with_tag_in_play(&tag)
                        .map(|c| self.world.body_bag_of(c).unwrap_or(c));
                    match container {
                        Some(container)
                            if take_refused(
                                self.world
                                    .object(container)
                                    .is_some_and(|o| o.object_type & object_type::CREATURE != 0),
                                self.world.is_dead(container),
                            ) =>
                        {
                            self.log(format_args!(
                                "take {tag}: refused, the creature is not dead (a living creature is not looted)"
                            ));
                        }
                        Some(container) => {
                            let owner = nwscript::ObjectId::INVALID;
                            match crate::screens::inventory::view_for(&self.world, owner, container)
                            {
                                Some(view) => {
                                    let line = dragonage::screens_backend::inventory::apply(
                                        &mut self.world,
                                        view,
                                        dragonage::screens_backend::inventory::Command::TakeAll,
                                    );
                                    self.log(format_args!("take {tag}: {line}"));
                                }
                                None => self.log(format_args!("take {tag}: no owner to take for")),
                            }
                        }
                        None => self.log(format_args!("take: no object tagged {tag}")),
                    }
                }
                Op::SoundObject(tag, play) => self.world.debug_sound_object(&tag, play),
                Op::Hostile(a, b, on) => {
                    self.world.debug_set_group_hostility(a, b, on);
                    self.log(format_args!(
                        "groups {a} and {b} are {}",
                        if on { "hostile" } else { "neutral" }
                    ));
                }
                Op::Hold(hold) => self.set_hold(hold),
                Op::Difficulty(level) => {
                    self.world.set_difficulty(level);
                    self.log(format_args!("difficulty {level}"));
                }
                Op::Spawn(resref, x, y, tag, relative) => {
                    let (x, y) = match self.world.object(self.hero).map(|o| o.position) {
                        Some(at) if relative => (at[0] + x, at[1] + y),
                        _ => (x, y),
                    };
                    match self.world.debug_spawn_creature(&resref, &tag, x, y) {
                        Ok(id) => {
                            let group = self.world.debug_group_of(id);
                            self.log(format_args!(
                                "spawned {resref} as {id:?} in group {group} at {x},{y}"
                            ));
                        }
                        Err(e) => self.log(format_args!("cannot spawn {resref}: {e}")),
                    }
                }
                Op::Activate(tag, on) => {
                    let ids: Vec<_> = self.world.objects_with_tag(&tag).to_vec();
                    if ids.is_empty() {
                        self.log(format_args!("activate: no object tagged {tag}"));
                    }
                    for id in ids {
                        self.world.debug_set_object_active(id, on);
                    }
                }
                Op::Select(slot, add) => self.select_slot(slot - 1, add),
                Op::SelectAll => self.toggle_select_all(),
                Op::Quick(n) => self.use_quickslot(n - 1),
                Op::QuickSet(n, ability) => {
                    let lead = self.lead();
                    self.world.set_quickslot(lead, n as i32 - 1, ability);
                    self.log(format_args!("quickslot {n} is ability {ability}"));
                }
                Op::Ability(ability, tag) => {
                    // The op names no caster: it casts as the lead, so only an ability the lead has is cast. The
                    // game's quickbar offers a character's own abilities, so a spell it lacks is not a play path
                    // (pass 144). The quickbar itself (`use_ability_on` from the GUI) is not checked here.
                    let lead = self.lead();
                    if !self.world.knows_ability(lead, ability) {
                        self.log(format_args!(
                            "ability {ability} not used: {lead:?} does not have it"
                        ));
                    } else {
                        match tag {
                            None => self.use_ability_on(ability, None),
                            Some(tag) => match self.world.object_with_tag_in_play(&tag) {
                                Some(target) => self.use_ability_on(ability, Some(target)),
                                None => self
                                    .log(format_args!("ability {ability}: no object tagged {tag}")),
                            },
                        }
                    }
                }
                Op::AbilityAt(ability, [x, y]) => {
                    // The same caster rule as `ability`. The height is the leader's: the harness has no ground height
                    let lead = self.lead();
                    if !self.world.knows_ability(lead, ability) {
                        self.log(format_args!(
                            "ability {ability} not used: {lead:?} does not have it"
                        ));
                    } else {
                        let z = self
                            .world
                            .object(lead)
                            .map(|o| o.position[2])
                            .unwrap_or_default();
                        self.use_ability_at(ability, [x, y, z]);
                    }
                }
                Op::OpenCrafting => self.show_crafting(1),
                Op::OpenChanters(board) => self.show_chanters(board),
                Op::OpenItemUpgrade => self.show_itemupgrade(),
                Op::OpenTactics => self.open_tactics(),
                Op::GuiOpen(name) => self.toggle_full_screen(&name),
                Op::GuiSend(movie, name, args) => {
                    let mut to = self
                        .game_screens()
                        .and_then(|g| g.send_to(movie.as_deref(), &name, &args));
                    if to.is_none() {
                        if let (Some(hud), Some(movie)) = (self.hud.as_mut(), movie.as_deref()) {
                            to = hud.send_to(Some(movie), &name, &args);
                        }
                    }
                    self.log(format_args!("gui send {name} {args:?}: to {to:?}"));
                }
                Op::GuiClose => self.close_bar_screen(),
                Op::GuiCall(movie, function) => {
                    if let Some(game) = self.game_screens.as_mut() {
                        game.call_screen(&movie, &function);
                    }
                }
                Op::Tactics(entries) => {
                    let list: Vec<dragonage::ai::Tactic> = entries
                        .iter()
                        .map(|&(target_type, condition, command, command_param)| {
                            dragonage::ai::Tactic {
                                enabled: true,
                                target_type,
                                condition,
                                command,
                                command_param,
                                command_item: 0,
                                ..Default::default()
                            }
                        })
                        .collect();
                    let lead = self.lead();
                    let count = list.len();
                    self.world.set_tactic_list(lead, list);
                    self.log(format_args!("{lead:?} has {count} tactics"));
                }
                Op::Vfx(id, seconds) => self.vfx.request(self.hero, id, seconds),
                Op::ReferenceCamera(view) => self.reference_camera = Some(view),
                Op::Camera(mode, pitch, distance) => {
                    self.reference_camera = None;
                    let facing = self
                        .world
                        .object(self.lead())
                        .map(|o| {
                            let f = dragonage::facing::forward(o.orientation);
                            f[1].atan2(f[0]).to_degrees()
                        })
                        .unwrap_or(0.0);
                    self.yaw = match mode.as_str() {
                        "front" => facing + 180.0,
                        "behind" => facing,
                        degrees => degrees.parse().unwrap_or(self.yaw),
                    };
                    if let Some(pitch) = pitch {
                        self.pitch = pitch.clamp(MIN_PITCH, MAX_PITCH);
                    }
                    if let Some(distance) = distance {
                        self.distance = distance;
                    }
                    self.behind_pending = false;
                    self.log(format_args!(
                        "camera yaw {:.0} pitch {:.0} distance {:.1}",
                        self.yaw, self.pitch, self.distance
                    ));
                }
                Op::CanLevelUp => {
                    let lead = self.lead();
                    levelup::set_pending(&mut self.world, lead, true);
                    self.log(format_args!("{lead:?} can level up"));
                }
                Op::Xp(xp) => {
                    let lead = self.lead();
                    self.world.set_experience(lead, xp);
                    let level = self.world.creature_property(lead, 15, 1);
                    let pending =
                        dragonage::screens_backend::levelup::is_pending(&mut self.world, lead);
                    self.log(format_args!(
                        "{lead:?} has {xp} xp: level {level}, can level up {pending}"
                    ));
                }
                Op::LevelUp => {
                    let lead = self.lead();
                    self.open_level_up(lead);
                }
                Op::FinishLevelUp => {
                    let lead = self.lead();
                    dragonage::screens_backend::levelup::finish(&mut self.world, lead);
                    let level = self.world.creature_property(lead, 15, 1);
                    self.log(format_args!(
                        "{lead:?} finishes its level-up: level {level}"
                    ));
                }
                Op::Achievement(name) => {
                    self.world.unlock_achievement(&name);
                    self.log(format_args!("achievement {name} unlocked"));
                }
                Op::PlotAction(what, a, b) => {
                    use dragonage::screens_backend::armycontrol as army;
                    let line = if what == "use" {
                        army::apply(&mut self.world, a)
                    } else if army::debug(&mut self.world, &what, a, b) {
                        format!("{what} {a} {b}")
                    } else {
                        format!("plotaction: unknown {what}")
                    };
                    self.log(format_args!("plotaction: {line}"));
                }
                Op::LineCuts(on) => {
                    self.world.set_line_cuts(on);
                    self.log(format_args!("line cuts {}", if on { "on" } else { "off" }));
                }
                Op::Achievements => {
                    let names: Vec<&String> = self.world.game().achievements.named.iter().collect();
                    self.log(format_args!("achievements unlocked: {names:?}"));
                    // The notification area's kinds (the specialization unlock's ALERT_SPECIALIZATION, pass 606).
                    let kinds: Vec<(i32, i32)> = self
                        .world
                        .party_alerts()
                        .iter()
                        .map(|alert| (alert.kind, alert.integer_arg))
                        .collect();
                    self.log(format_args!("alerts (kind, integer): {kinds:?}"));
                }
                Op::AchievementId(id) => {
                    self.world.unlock_achievement_by_id(id);
                    self.log(format_args!("achievement id {id} unlocked"));
                }
                Op::Auto(on) => {
                    self.auto_talk = on;
                    self.log(format_args!("auto talk {}", self.auto_talk));
                }
                Op::Autofight(reach) => {
                    self.autofight = reach;
                    self.log(format_args!("harness autofight {:?}", self.autofight));
                }
                Op::Learn(ability) => {
                    let lead = self.lead();
                    self.world.grant_ability(lead, ability);
                    self.log(format_args!("{lead:?} learns ability {ability}"));
                }
                Op::Unlearn(ability) => {
                    let lead = self.lead();
                    self.world.revoke_ability(lead, ability);
                    self.log(format_args!("{lead:?} unlearns ability {ability}"));
                }
                Op::Specialization(ability) => {
                    let lead = self.lead();
                    let pool = dragonage::chargen::POOL_SPECIALIZATION;
                    let before = self.world.creature_property(lead, pool, 1);
                    let taken = dragonage::screens_backend::levelup::assign_ability(
                        &mut self.world,
                        lead,
                        ability,
                        true,
                    );
                    let has = self.world.creature_ability_list(lead).contains(&ability);
                    let after = self.world.creature_property(lead, pool, 1);
                    let level = self.world.creature_property(lead, 15, 1);
                    self.log(format_args!(
                        "{lead:?} specialization {ability} at level {level}: the script took it {taken}, the ability is held {has}, points {before} to {after}"
                    ));
                }
                Op::Specs(tag) => {
                    let who = if tag == "list" {
                        self.lead()
                    } else {
                        self.tagged_or_hero(&tag).unwrap_or_else(|| self.lead())
                    };
                    let queries =
                        dragonage::screens_backend::levelup::queries(&mut self.world, who);
                    let mut lines = Vec::new();
                    for (key, value) in &queries {
                        if let Some(name) = key.strip_prefix("Query.HasAchievement.") {
                            lines.push(format!("{name} unlocked {value:?}"));
                        }
                    }
                    let held: Vec<&str> = queries
                        .iter()
                        .filter_map(|(k, v)| {
                            let rest = k.strip_prefix("Query.HasAbility.")?;
                            matches!(v, flash::avm::HostValue::Boolean(true)).then_some(rest)
                        })
                        .collect();
                    let met: Vec<&str> = queries
                        .iter()
                        .filter_map(|(k, v)| {
                            let rest = k.strip_prefix("Query.HasAbilityPreRequisites.")?;
                            matches!(v, flash::avm::HostValue::Boolean(true)).then_some(rest)
                        })
                        .collect();
                    self.log(format_args!(
                        "{who:?} specializations: {lines:?}; held {held:?}; prerequisites met {met:?}"
                    ));
                }
                Op::Skill(ability) => {
                    let lead = self.lead();
                    let pool = dragonage::chargen::POOL_SKILLS;
                    let before = self.world.creature_property(lead, pool, 1);
                    let taken = dragonage::screens_backend::levelup::assign_ability(
                        &mut self.world,
                        lead,
                        ability,
                        false,
                    );
                    let has = self.world.creature_ability_list(lead).contains(&ability);
                    let after = self.world.creature_property(lead, pool, 1);
                    self.log(format_args!(
                        "{lead:?} skill {ability}: the script took it {taken}, the ability is held {has}, points {before} to {after}"
                    ));
                }
                Op::Craft(recipe, crafter) => {
                    use dragonage::screens_backend::crafting;
                    let owner = match &crafter {
                        Some(tag) => self.tagged_or_hero(tag),
                        None => Some(self.lead()),
                    };
                    let found = self.world.recipe_for(&recipe);
                    match (owner, found) {
                        (Some(owner), Some((id, skill))) => {
                            let line = crafting::apply(
                                &mut self.world,
                                crafting::View { owner, skill },
                                crafting::Command::Craft { recipe: id },
                            );
                            self.log(format_args!("craft {recipe}: {line}"));
                        }
                        (None, _) => self.log(format_args!("craft {recipe}: no such crafter")),
                        (_, None) => self.log(format_args!("craft {recipe}: no such recipe")),
                    }
                }
                Op::LearnRecipe(id) => {
                    self.world.learn_recipe(id);
                    self.log(format_args!("recipe {id}: learned"));
                }
                Op::Give(resref) => match self.world.give_hero_item(&resref) {
                    Some(id) => self.log(format_args!("{resref} is in the backpack as {id:?}")),
                    None => self.log(format_args!("cannot give {resref}")),
                },
                Op::Acquire(resref) => match self.world.acquire_hero_item(&resref) {
                    Some(id) => self.log(format_args!("{resref} is acquired as {id:?}")),
                    None => self.log(format_args!("cannot acquire {resref}")),
                },
                Op::Gift(resref, tag) => self.gift(&resref, &tag),
                Op::Approval(tag) => self.approval(&tag),
                Op::Preset(tag, index) => self.preset(&tag, index),
                Op::Wear(resref) => match self.world.wear_hero_item(&resref) {
                    Some(id) => self.log(format_args!("{resref} is worn as {id:?}")),
                    None => self.log(format_args!("cannot wear {resref}")),
                },
                Op::Store(resref) => match self.world.reopen_store(&resref) {
                    Some(store) => self.show_store(store),
                    None => self.log(format_args!("cannot open the store {resref}")),
                },
                Op::Continue => {
                    if self.dialogue_shown() && self.dialogue.as_ref().is_some_and(|d| d.continues)
                    {
                        self.dialogue_select();
                    }
                }
                Op::Reply(strref) => {
                    if dragonage::conversation::talk_log_enabled() {
                        println!(
                            "[queue] queued {strref} (a talk is {})",
                            if self.talk.is_some() {
                                "open"
                            } else {
                                "closed"
                            }
                        );
                    }
                    self.pending_replies
                        .push_back(super::talk::PendingReply { strref });
                }
                Op::Talk(blueprint, conversation, walk) => {
                    self.talk_to(&blueprint, &conversation, walk)
                }
                Op::Death => self.open_death(false),
                Op::Codex(entry) => self.open_codex(entry),
                Op::Shake(row) => self.world.push_screen_shake(row),
                Op::Area(area) => self.transition_to(&area, ""),
                Op::LoadHint(row, sheet) => {
                    self.world.set_load_hint(row, sheet);
                    // pushed alone, as a transition does: the HUD is not drawn while `loading` is set
                    self.loading = true;
                    self.open_loading();
                }
                Op::LoadScreen(name) => {
                    self.loading = true;
                    if let Some(game) = self.game_screens.as_mut() {
                        if let Err(e) = game.open(name) {
                            self.log(format_args!("loadscreen {name}: {e}"));
                        }
                    }
                }
                Op::LoadHintOff => {
                    self.loading = false;
                    if let Some(game) = self.game_screens.as_mut() {
                        loading::close(game);
                        game.close_top("lightloading");
                        game.close_top("fadetoblackloading");
                    }
                }
                Op::PathCensus(goals, seed) => self.path_census(goals, seed),
                Op::Pool(resref) => match self.world.add_to_pool(&resref) {
                    Ok(id) => {
                        let level = self.world.creature_property(id, 15, 1);
                        let abilities = self.world.creature_ability_list(id);
                        self.log(format_args!(
                            "pool: {resref} is object {}, level {level}, abilities {abilities:?}",
                            id.0
                        ));
                    }
                    Err(e) => self.log(format_args!("pool: {resref}: {e}")),
                },
                Op::Picker(status) => self.open_party_picker(status),
                Op::PickerStatus(status) => {
                    self.world.set_party_picker_status(status);
                    self.log(format_args!("party picker status {status}"));
                }
                Op::Pick(tag, remove) => self.queue_pick(&tag, remove.as_deref()),
                Op::WorldMap => self.open_world_map(),
                Op::FadeMap => self.open_fade_map(),
                Op::Pin(tag) => self.click_pin(&tag),
                Op::PinState(tag, state) => self.set_pin_state(&tag, state),
                Op::Popup(text, kind) => self.show_popup(text, kind, None),
                Op::Training(step) => {
                    self.world.begin_training(step);
                    self.log(format_args!("training mode {step}"));
                }
                Op::TrainEvent(event) => self
                    .world
                    .training_event(dragonage::events::EventType(event)),
                Op::Camp(true) => self.enter_camp(),
                Op::Camp(false) => self.leave_camp(),
                Op::PlotFlags(resref) => {
                    let set = self.world.debug_set_journal_flags(&resref);
                    self.log(format_args!("flag {resref}: {set} journal flag(s) set"));
                }
                Op::PlotBit(resref, bit) => {
                    let known = self.world.debug_set_plot_flag(&resref, bit);
                    self.log(format_args!(
                        "plot {resref} {bit}: {}",
                        if known { "set" } else { "unknown plot" }
                    ));
                }
                Op::PlotClear(resref, bit) => {
                    let known = self.world.debug_clear_plot_flag(&resref, bit);
                    self.log(format_args!(
                        "plotclear {resref} {bit}: {}",
                        if known { "cleared" } else { "unknown plot" }
                    ));
                }
                Op::Unhear(strref) => {
                    self.world.plot_flags_mut().forget_heard(strref);
                    self.log(format_args!("unhear {strref}"));
                }
                Op::Gender(gender) => {
                    self.world.hero_look.gender = Some(gender);
                    self.log(format_args!("gender {gender}"));
                }
                Op::ObjectInt(tag, name, value) => {
                    let count = dragonage::script::funcs_object::set_object_int_local(
                        &mut self.world,
                        &tag,
                        &name,
                        value,
                    );
                    self.log(format_args!(
                        "setlocal {tag} {name} = {value}: {count} object(s)"
                    ));
                }
                Op::ModuleInt(name, value) => {
                    dragonage::script::funcs_object::set_module_int_local(
                        &mut self.world,
                        &name,
                        value,
                    );
                    self.log(format_args!("modint {name} = {value}"));
                }
                Op::Key(code, down) => {
                    self.key(code, down);
                }
            }
        }
    }

    /// Queue scripted inputs (see [`parse_script`]) to run from the next frame on.
    pub fn push_script(&mut self, ops: Vec<(u64, Op)>) {
        // The first script of a run turns the line cuts off (see `World::set_line_cuts`); `play linecuts on` turns them on
        if !self.world.line_cuts_chosen() {
            self.world.set_line_cuts(false);
        }
        let base = self.frame;
        self.script
            .extend(ops.into_iter().map(|(at, op)| (base + at, op)));
    }

    /// HARNESS ONLY: whether scripted input is still queued or a `travel-resolve` waits for an encounter to end (the `idle`
    /// step runs frames while this holds).
    pub fn is_busy(&self) -> bool {
        self.travel_resolve.is_some() || !self.script.is_empty()
    }
}

impl Play {
    /// A scripted talk (`talk BLUEPRINT[=CONVERSATION]`): the nearest creature of `blueprint` speaks to the hero (the hero
    /// alone when none is in the area), with `conversation` (the creature's DialogResRef when it is the blueprint's name).
    /// An open conversation takes the talk slot, so the talk waits in the talk queue, as the scripts' own conversations do.
    pub(super) fn talk_to(&mut self, blueprint: &str, conversation: &str, walk: bool) {
        let hero = self.hero;
        let found = self.nearest_creature_of(hero, blueprint);
        if walk && !found.is_some_and(|id| self.available_speaker(id)) {
            self.log(format_args!("talkwalk: no available speaker {blueprint}"));
            return;
        }
        if found.is_none() {
            // Not a fault by itself (a dialog can be played with the hero), but a typo in the resref used to be silent
            self.log(format_args!(
                "talk: no creature {blueprint} in the area, the hero speaks"
            ));
        }
        let npc = found.unwrap_or(hero);
        let dialog = if conversation == blueprint {
            found.and_then(|id| self.world.object(id))
                .map(|o| o.conversation.clone())
                .filter(|name| !name.is_empty())
                .or_else(|| area_scene::blueprint_conversation(&self.rm, blueprint))
                .unwrap_or_else(|| conversation.to_string())
        } else {
            conversation.to_string()
        };
        if walk && found.is_some() && self.talk.is_none() {
            self.walk_then_talk(npc, dialog);
            return;
        }
        if self.talk.is_some() || self.world.game().cutscene.is_some() {
            self.log(format_args!(
                "talk {blueprint}: a conversation is open or a cutscene plays, the talk waits"
            ));
            self.pending_talks.push(npc, dialog, [hero, npc], false);
            return;
        }
        self.start_talk(npc, &dialog, [hero, npc], false);
    }
}

#[cfg(test)]
mod difficulty_tests {
    use super::{parse_script, Op};

    /// `preset TAG [N]` (pass 714) takes a tag and an optional index, and refuses a bare `preset` and a bad index.
    #[test]
    fn a_recorded_camera_keeps_its_signed_pitch_and_perspective_planes() {
        let ops = parse_script("reference-camera 2 3 4 45 -5 60 0.15 4000").unwrap();
        let Op::ReferenceCamera(camera) = ops[0].1 else {
            panic!("expected a recorded camera");
        };
        assert_eq!(camera.eye, glam::Vec3::new(2.0, 3.0, 4.0));
        assert_eq!((camera.near, camera.far), (0.15, 4000.0));
        assert!((camera.forward().z - (-5.0f32).to_radians().sin()).abs() < 1e-6);
        assert!(parse_script("reference-camera 0 0 0 0 -90 60 0.15 4000").is_err());
        assert!(parse_script("reference-camera 0 0 0 0 0 60 0.15 0.01").is_err());
        assert!(parse_script("reference-camera 0 0 NaN 0 0 60 0.15 4000").is_err());
    }

    #[test]
    fn the_preset_op_takes_a_tag_and_an_optional_index() {
        let ops = parse_script("preset gen00fl_zevran;preset gen00fl_zevran 2").expect("parses");
        assert!(matches!(&ops[0].1, Op::Preset(tag, None) if tag == "gen00fl_zevran"));
        assert!(matches!(&ops[1].1, Op::Preset(_, Some(2))));
        assert!(parse_script("preset").is_err());
        assert!(parse_script("preset gen00fl_zevran x").is_err());
    }

    /// `specs TAG` (pass 721) names the creature whose specialization list is logged; a bare `specs` is refused like the
    /// other ops that need an argument (scripts write `specs list` for the lead).
    #[test]
    fn the_specs_op_takes_a_tag_or_list() {
        let ops = parse_script("specs gen00fl_alistair;specs list").expect("parses");
        assert!(matches!(&ops[0].1, Op::Specs(tag) if tag == "gen00fl_alistair"));
        assert!(matches!(&ops[1].1, Op::Specs(tag) if tag == "list"));
        assert!(parse_script("specs").is_err());
    }

    /// `talkwalk BLUEPRINT[=CONVERSATION]` (pass 741) is a `talk` whose hero walks into talking range first.
    #[test]
    fn the_talkwalk_op_is_a_talk_that_walks_first() {
        let ops = parse_script("talk a=b;talkwalk c").expect("parses");
        assert!(matches!(&ops[0].1, Op::Talk(x, y, false) if x == "a" && y == "b"));
        assert!(matches!(&ops[1].1, Op::Talk(x, y, true) if x == "c" && y == "c"));
    }

    /// `difficulty N` takes the four levels and refuses a fifth.
    #[test]
    fn the_difficulty_op_takes_zero_to_three() {
        let ops = parse_script("difficulty 2").expect("parses");
        assert!(ops.iter().any(|(_, op)| matches!(op, Op::Difficulty(2))));
        assert!(parse_script("difficulty 4").is_err());
        assert!(parse_script("difficulty hard").is_err());
        let hold = parse_script("hold;hold off").expect("parses");
        assert!(matches!(hold[0].1, Op::Hold(true)) && matches!(hold[1].1, Op::Hold(false)));
    }

    /// `loadscreen light|fade` names the exe's other two load screens (pass 719) and refuses anything else.
    #[test]
    fn the_loadscreen_op_names_the_light_and_the_fade_screen() {
        let ops = parse_script("loadscreen light;loadscreen fade").expect("parses");
        assert!(matches!(ops[0].1, Op::LoadScreen("lightloading")));
        assert!(matches!(ops[1].1, Op::LoadScreen("fadetoblackloading")));
        assert!(parse_script("loadscreen town").is_err());
    }
}

#[cfg(test)]
mod take_tests {
    use super::take_refused;

    /// Rule (pass 427): `play take` refuses a creature that is not dead, and takes from a dead creature and from a
    /// container that is not a creature (a body bag, a chest, a trap door).
    #[test]
    fn take_refuses_a_living_creature_only() {
        assert!(take_refused(true, false), "a living creature is refused");
        assert!(!take_refused(true, true), "a dead creature is looted");
        assert!(
            !take_refused(false, false),
            "a placeable is taken from whether or not it is dead"
        );
        assert!(!take_refused(false, true));
    }
}
