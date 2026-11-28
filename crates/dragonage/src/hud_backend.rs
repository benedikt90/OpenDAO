//! The HUD's data: the party, its stats and names, the quickslots, and the minimap's area, as the
//! HUD movies (`Portraits`, `QuickBar`, `Minimap`) read them.
//!
//! The movies read the game through tokens. A token's value is an attribute of the GUI backend,
//! and a movie's observer is called when the value changes. [`HudFeed::update`] turns the world
//! into those values each frame; the window applies them to the HUD screens (`origins_engine::hud`).
//!
//! The token names are the ones the movies request (`ORIGINS_GUI_LOG` lists them). Where a value's
//! meaning is not verified, it is marked "guess" below and in NOTES.md ("HUD").

use std::collections::BTreeSet;
use std::rc::Rc;

use aurora::filetype;
use aurora::resman::ResMan;
use flash::avm::HostValue;
use nwscript::ObjectId;

use crate::area::Area;
use crate::death::GAME_MODE_COMBAT;
use crate::quickbar::QuickEntry;
use crate::rules::stats::PROPERTY_MAX;
use crate::rules::tables::{CURRENT_CLASS, EXPERIENCE, HEALTH, LEVEL, MANA_STAMINA};
use crate::world::World;

/// The party slots the Portraits movie has (`Party.Members.0` to `.3`).
pub const PARTY_SLOTS: usize = 4;
/// The `GameModeController.CurrentGameMode` the HUD is shown in: exploration. The value is 0 by the
/// order of the movies' `GM_*` constants (guess: `GM_DIALOG` is 4 as the conversation test shows).
const GAME_MODE_EXPLORE: f64 = 0.0;

/// The area the minimap shows: its name, its map texture and the world bounds the map covers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HudArea {
    pub resref: String,
    pub name: String,
    /// The minimap texture, `<environment>_mmap_ph`, if the install has it.
    pub map: Option<String>,
    /// The map's world bounds in x and y: (lower left, upper right). Metres.
    pub bounds: Option<([f32; 2], [f32; 2])>,
    /// The part of the map texture the map covers, as fractions of its width and height (the
    /// texture is a power of two with the map at its top left and the rest empty). Fed as
    /// `Area.MinimapWidth` and `.MinimapHeight`. Measured from the texture's alpha: the source
    /// of these two values in the engine is not found (the ARL has no field for them, the
    /// movie multiplies the image's size by them), so this is a guess that puts the area's
    /// bounds over the drawn map.
    pub map_used: (f32, f32),
    /// The size of the map texture in pixels, (0, 0) when there is none.
    pub map_size: (u32, u32),
    /// ARE `North`, fed as `Area.North`: the movie turns the map by 90 degrees per step.
    pub north: i32,
    /// The area's map notes: its waypoints with an enabled note, in the order of the ARE's list.
    pub map_notes: Vec<MapNote>,
}

/// An area waypoint with a map note. The movie uses the enabled state, the
/// waypoint type and (on the full map) the exploration visibility query.
#[derive(Debug, Clone, PartialEq)]
pub struct MapNote {
    /// The waypoint's world position (metres). The movie maps it onto the map with the area's bounds.
    pub position: [f32; 3],
    /// The note's text, empty when the install has none.
    pub text: String,
    /// The waypoint type, used as the row ID of M2DA 106 to look up the movie icon.
    pub icon: i64,
    /// The waypoint's tag: a script's `SetMapPinState` on the waypoint shows or hides the note (`areamap::visible_map_notes`).
    pub tag: String,
    /// The area file's `MapNoteEnabled`: whether the note shows when no script set the pin.
    pub enabled: bool,
}

/// The text of a localised string: its English text, else the talk table's text of its reference.
pub(crate) fn loc_text(rm: &ResMan, loc: &aurora::locstring::LocString) -> String {
    loc.get(
        aurora::locstring::Language::English as u32,
        aurora::locstring::Gender::Male,
    )
    .filter(|s| !s.is_empty())
    .map(str::to_string)
    .or_else(|| talk_text(rm, loc.str_ref))
    .unwrap_or_default()
}

/// The fractions of the texture `name` that its opaque pixels span from the top left, (1, 1) when
/// the texture cannot be read or is opaque throughout.
/// The string table's text of `strref`, when the reference is valid and the install's tables have it.
pub(crate) fn talk_text(rm: &ResMan, strref: u32) -> Option<String> {
    if strref == aurora::locstring::STRREF_INVALID {
        return None;
    }
    let table = crate::guibackend::load_talk_table(rm).ok()?;
    table.text(strref).filter(|s| !s.is_empty())
}

/// The minimap info of environment `environment` (`<environment>_mmi.gff`, type `MMI `): the part of the map texture the
/// map covers (`EnvMinimapTextureMapCoords`, 3137) and the map's world bounds (3138, 3139), lower left and upper right.
/// A map's texture coverage and its world bounds (lower left, upper right).
type MapInfo = ((f32, f32), [f32; 2], [f32; 2]);

pub(crate) fn map_info(rm: &ResMan, environment: &str) -> Option<MapInfo> {
    let data = filetype::from_extension("gff")
        .and_then(|ty| rm.get(&format!("{environment}_mmi"), ty).ok())?;
    let gff = aurora::gff4::Gff4::parse(data).ok()?;
    let top = gff.top_level();
    let coords = top.get_vector3(3137).ok()??;
    let lower = top.get_vector3(3138).ok()??;
    let upper = top.get_vector3(3139).ok()??;
    Some((
        (coords[0], coords[1]),
        [lower[0], lower[1]],
        [upper[0], upper[1]],
    ))
}

fn map_used_of(rm: &ResMan, name: &str) -> ((f32, f32), (u32, u32)) {
    let used = map_used_inner(rm, name);
    let size = filetype::from_extension("dds")
        .and_then(|ty| rm.get(name, ty).ok())
        .and_then(|data| render::dds::parse(&data).ok())
        .map_or((0, 0), |image| (image.width, image.height));
    (used, size)
}

fn map_used_inner(rm: &ResMan, name: &str) -> (f32, f32) {
    let Some(data) = filetype::from_extension("dds").and_then(|ty| rm.get(name, ty).ok()) else {
        return (1.0, 1.0);
    };
    let Ok(image) = render::dds::parse(&data) else {
        return (1.0, 1.0);
    };
    // A small mip is enough: the border is many pixels wide
    let level = image.mip_count.saturating_sub(1).min(3);
    let Some(mip) = image.mipmap(0, level) else {
        return (1.0, 1.0);
    };
    let (w, h) = (mip.width as usize, mip.height as usize);
    let rgba = image.to_rgba8(level);
    let (mut right, mut bottom) = (0usize, 0usize);
    for y in 0..h {
        for x in 0..w {
            if rgba[(y * w + x) * 4 + 3] > 16 {
                right = right.max(x + 1);
                bottom = bottom.max(y + 1);
            }
        }
    }
    if right == 0 || bottom == 0 {
        return (1.0, 1.0);
    }
    (right as f32 / w as f32, bottom as f32 / h as f32)
}

impl HudArea {
    /// The HUD's view of `area`, with the install's minimap texture for its environment.
    pub fn new(rm: &ResMan, area: &Area) -> HudArea {
        let map_name = format!("{}_mmap_ph", area.environment);
        let map = filetype::from_extension("dds")
            .filter(|dds| rm.get(&map_name, *dds).is_ok())
            .map(|_| map_name);
        // The area's name: its English text, else the string table's text of its name reference (a save's
        // areas can carry only the reference), else the environment's name
        let english = area
            .name
            .get(
                aurora::locstring::Language::English as u32,
                aurora::locstring::Gender::Male,
            )
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let name = english
            .or_else(|| talk_text(rm, area.name.str_ref))
            .unwrap_or_else(|| area.environment_name.clone());
        let (mut map_used, map_size) = map
            .as_deref()
            .map_or(((1.0, 1.0), (0, 0)), |name| map_used_of(rm, name));
        // The map's own bounds and the part of its texture the map covers: the environment's `_mmi` file (all 145 maps
        // have one). Its bounds differ from the ARL's (Slot_7's lair: x -314..-77 against the ARL's -294..-67, so the
        // party sat in a wall of the map, south and west of where it stands).
        let mut bounds = area
            .minimap
            .map(|(lower, upper)| ([lower[0], lower[1]], [upper[0], upper[1]]));
        if let Some((coords, lower, upper)) =
            map.as_ref().and_then(|_| map_info(rm, &area.environment))
        {
            map_used = coords;
            bounds = Some((lower, upper));
        }
        HudArea {
            resref: area.resref.clone(),
            name,
            map,
            map_used,
            map_size,
            bounds,
            north: area.north,
            map_notes: area
                .waypoints
                .iter()
                .filter(|w| w.has_map_note)
                .map(|w| MapNote {
                    tag: w.tag.clone(),
                    enabled: w.map_note_enabled,
                    position: w.position,
                    text: loc_text(rm, &w.map_note),
                    icon: w.map_note_type,
                })
                .collect(),
        }
    }
}

/// The HUD values from one frame to the next. Values that stop being set are reported so the
/// window can unset them.
#[derive(Debug, Default)]
pub struct HudFeed {
    /// The play camera's heading as a facing angle (degrees anticlockwise from north), which the minimap's view cone
    /// shows; None for no camera (the cone takes the controlled character's facing).
    pub view_heading: Option<f32>,
    /// The minimap's normalized scale as the movie last reported it (`Area.OnMinimapScaleChanged`), None before the first
    /// report. The creature batch lists the creatures the disc shows by it (`minimap_feed::visible_radius`).
    pub minimap_scale: Option<f64>,
    shown: BTreeSet<String>,
    /// Whether the first frame has been fed (see the empty portrait slots).
    primed: bool,
    /// The plot-action set the army control was last fed, to tell the frame it changes in.
    army_set: i32,
    army_activation: u64,
}

/// The tokens to set this frame, and the ones to unset (set last frame, not this one).
#[derive(Debug, Default, PartialEq)]
pub struct HudValues {
    pub set: Vec<(String, HostValue)>,
    pub unset: Vec<String>,
}

fn number(value: f64) -> HostValue {
    HostValue::Number(value)
}

fn text(value: &str) -> HostValue {
    HostValue::String(Rc::from(value))
}

/// The party members the HUD shows, in slot order.
pub fn party_slots(world: &World) -> Vec<ObjectId> {
    // A summon has no portrait in the party's slots: the HUD shows it in the summon tokens
    world
        .party_members()
        .into_iter()
        .filter(|&id| !world.is_summon(id))
        .take(PARTY_SLOTS)
        .collect()
}

/// The quickslot tokens of `leader` (`GUI.SelectedChar.Stats.QuickSlots.<n>.*`): what the quickbar movie and the
/// abilities books' embedded quickbar (`m_sPlayerToken` is `GUI.SelectedChar` in both) read to show each slot.
pub fn quickslot_values(world: &mut World, leader: ObjectId) -> Vec<(String, HostValue)> {
    let mut set: Vec<(String, HostValue)> = Vec::new();
    let bar = world.quickbar_entries(leader);
    for (slot, entry) in bar.iter().enumerate() {
        let base = format!("GUI.SelectedChar.Stats.QuickSlots.{slot}");
        let Some(entry) = entry else {
            // An empty slot reads as no ability (id 0, not active), so the movie does not ask for it
            set.push((base.clone(), number(0.0)));
            set.push((format!("{base}.AbilityID"), number(0.0)));
            set.push((format!("{base}.OwnedByQuickbar"), HostValue::Boolean(false)));
            set.push((format!("{base}.CooldownPercentage"), number(0.0)));
            set.push((
                format!("{base}.PendingActivation"),
                HostValue::Boolean(false),
            ));
            set.push((format!("{base}.Status"), number(0.0)));
            continue;
        };
        // The slot's own token is its ability id (the movie reads `ToNumber(GetValue(token))`
        // and shows the icon for a non-zero id); the ability's state tokens hang off it
        // An item slot (pass 448) shows its ability's state and the item's picture, template and carried stack; an
        // ability slot has none of those
        let (a, item) = match entry {
            QuickEntry::Ability(a) => (a, None),
            QuickEntry::Item(item) => (&item.ability, Some(item)),
        };
        set.push((base.clone(), number(f64::from(a.ability))));
        set.push((format!("{base}.OwnedByQuickbar"), HostValue::Boolean(true)));
        set.push((format!("{base}.AbilityID"), number(f64::from(a.ability))));
        set.push((
            format!("{base}.ItemTag"),
            text(item.map_or("", |i| i.resref.as_str())),
        ));
        // An ability has no stack: the icon's count text (`UpdateStackSize`) reads "" and not the
        // authored "??" it keeps until a value reaches it. An item shows the stack the party carries (0 when none).
        let stack = match item {
            Some(i) => number(f64::from(i.count)),
            None => text(""),
        };
        set.push((format!("{base}.SourceItem.StackSize"), stack));
        // The tooltip of an item's slot names the item: `.SourceItem` is the carried item's id (the movie tests it against
        // INVALID_OBJECT_ID), `.SourceItemName` its name and `.SourceItemTag` its tag, the template (GUESSED, the exe's
        // writer is unread)
        if let Some(item) = item {
            let source = world.carried_item_of(&item.resref);
            let name = source.map_or(String::new(), |id| {
                crate::screens_backend::inventory::item_name(world, id)
            });
            set.push((
                format!("{base}.SourceItem"),
                number(source.map_or(f64::from(0x7F00_0000_u32), |id| f64::from(id.0))),
            ));
            set.push((format!("{base}.SourceItemName"), text(&name)));
            set.push((format!("{base}.SourceItemTag"), text(&item.resref)));
        }
        // The picture of the slot (guess: the movie reads `.ItemIcon` of the slot's token
        // for an ability as for an item; the `Icon` column names the atlas image)
        set.push((
            format!("{base}.ItemIcon"),
            text(item.map_or(a.icon.as_str(), |i| i.icon.as_str())),
        ));
        set.push((
            format!("{base}.RefTemplate"),
            text(item.map_or("", |i| i.resref.as_str())),
        ));
        let percent = if a.cooldown > 0.0 {
            f64::from((a.left / a.cooldown).clamp(0.0, 1.0)) * 100.0
        } else {
            0.0
        };
        set.push((format!("{base}.CooldownPercentage"), number(percent)));
        // `PendingHighlight_mc` lights while the slot's ability waits for its target (the exe writes the flag at 0x75a809)
        set.push((
            format!("{base}.PendingActivation"),
            HostValue::Boolean(world.ui().pending_ability == Some(a.ability)),
        ));
        set.push((format!("{base}.Status"), number(f64::from(a.active as i32))));
        // The grey and the prerequisite marks, with the reasons the tooltip adds (`.Error` / `.Warning` are talk-table ids)
        set.push((
            format!("{base}.IsWarning"),
            HostValue::Boolean(a.warning.is_some()),
        ));
        set.push((
            format!("{base}.IsError"),
            HostValue::Boolean(a.error.is_some()),
        ));
        set.push((
            format!("{base}.Error"),
            number(f64::from(a.error.unwrap_or(0))),
        ));
        set.push((
            format!("{base}.Warning"),
            number(f64::from(a.warning.unwrap_or(0))),
        ));
        let template = format!("{base}.AbilityTemplate");
        set.push((format!("{template}.ID"), number(f64::from(a.ability))));
        set.push((
            format!("{template}.NameStrRef"),
            number(f64::from(a.name_ref)),
        ));
        set.push((format!("{template}.UseType"), number(f64::from(a.use_type))));
        set.push((
            format!("{template}.Cooldown"),
            number(f64::from(a.cooldown)),
        ));
        // What the slot's tooltip is made of (`QuickBarAbilityIcon.UpdateTooltip` reads these; an unset
        // template string made the tooltip read "undefined")
        for (field, value) in [
            ("AbilityType", f64::from(a.ability_type)),
            ("TooltipStrRef", f64::from(a.tooltip_ref)),
            ("DescStrRef", f64::from(a.desc_ref)),
            ("Cost", f64::from(a.cost)),
            ("CostUpkeep", f64::from(a.upkeep)),
            ("Conditions", 0.0),
            ("ConditionMode", 0.0),
        ] {
            set.push((format!("{template}.{field}"), number(value)));
        }
    }
    set
}

/// What `tooltips.gfx` shows for the object under the pointer (`GameModeExplore.PendingTargetID`): a creature's name,
/// rank and bars (`UpdateCreatureTarget`), or a placeable's name and its two action lines (`UpdatePlaceableTarget`).
#[derive(Debug, Clone, PartialEq)]
pub enum HoverTip {
    Creature {
        name: String,
        /// "Boss" / "Elite Boss" (the movie compares these two strings), else empty.
        rank: &'static str,
        has_mana: bool,
        health: f32,
        health_total: f32,
        mana: f32,
        mana_total: f32,
        hostile: bool,
        in_party: bool,
        dead: bool,
    },
    Placeable {
        name: String,
        primary: String,
        secondary: String,
    },
}

/// The tooltip of the object `id` the pointer rests on, None for what has none (an item, a waypoint, the hero's own
/// party is shown like any creature). The rank text is the exe's `rank` of the creature (4 boss, 5 elite boss, see
/// `stats_floaty`). A placeable's actions come from its current state and popup text.
pub fn hover_tip(world: &mut World, id: ObjectId) -> Option<HoverTip> {
    let kind = world.object(id)?.object_type;
    let rm = world.resources.clone();
    if kind == crate::world::object_type::CREATURE {
        let rank = match world.creature_rank(id) {
            5 => "Elite Boss",
            4 => "Boss",
            _ => "",
        };
        let player = world.party_members().first().copied()?;
        let class = world
            .rules
            .creatures
            .get(&id)
            .and_then(|c| c.bases.get(&CURRENT_CLASS))
            .and_then(|&class| world.rules.tables().class(class as i32))
            .cloned();
        return Some(HoverTip::Creature {
            name: world.object_name_text(id),
            rank,
            has_mana: class.is_some_and(|c| c.uses_mana),
            health: world.creature_property(id, HEALTH, 0),
            health_total: world.creature_property(id, HEALTH, PROPERTY_MAX),
            mana: world.creature_property(id, MANA_STAMINA, 0),
            mana_total: world.creature_property(id, MANA_STAMINA, PROPERTY_MAX),
            hostile: id != player && world.is_hostile_to(player, id),
            in_party: world.party_members().contains(&id),
            dead: world.is_dead(id),
        });
    }
    if kind == crate::world::object_type::PLACEABLE {
        let action = world.placeable_use_action(id);
        let can_use = world.object(id).is_some_and(|object| object.usable) || world.found_trap(id);
        let has_examine = world.has_secondary_examination(id);
        let table = world.twoda("placeable_interactions");
        let label = |action: i32| -> String {
            let Some(row) = table.as_ref().and_then(|table| table.find_row("ID", &action.to_string())) else {
                return String::new();
            };
            talk_text(&rm, row.int("StrRef") as u32).unwrap_or_default()
        };
        return Some(HoverTip::Placeable {
            name: world.object_name_text(id),
            primary: if can_use { label(action) } else { String::new() },
            secondary: if has_examine { label(crate::placeable::action::EXAMINE) } else { String::new() },
        });
    }
    None
}

/// What a party member's portrait says of its commands (`portraits.gfx` `UpdateCurrentCommand`: `.CurrentAction` and
/// `.PendingAction` are the text, `.CurrentActionIcon` and `.PendingActionIcon` the picture; the movie shows them in
/// combat only): the queue's first and second command whose `commands.gda` row has `DisplayInGUI` set (Attack, Move To
/// Point, Use Ability, Use Item, Switch Weapon Sets, Fly), the row's `StrRef` as the text and its `Icon` as the picture.
/// GUESSED: a Use Ability shows the ability's own name and icon (the row's text is "Using ability", its icon `****`);
/// the exe's writer was not read. An empty pair for no command.
fn command_display(world: &mut World, id: ObjectId) -> [(String, String); 2] {
    let rm = world.resources.clone();
    let Some(table) = world.script.twodas.merged(&rm, "commands") else {
        return Default::default();
    };
    let mut shown = Vec::new();
    for command in world.command_queue(id) {
        let (ty, ability) = {
            let c = command.borrow();
            let ability = match &c.body {
                crate::actions::Body::Ability(usage) => Some(usage.ability),
                _ => None,
            };
            (c.ty as i32, ability)
        };
        let Some(row) = table.find_row("ID", &ty.to_string()) else {
            continue;
        };
        if row.int("DisplayInGUI") == 0 {
            continue;
        }
        let (text, icon) = match ability {
            Some(a) => (
                talk_text(&rm, world.ability_row(a, "NameStrRef") as u32).unwrap_or_default(),
                world.ability_text(a, "Icon"),
            ),
            None => {
                let icon = row.string("Icon");
                (
                    talk_text(&rm, row.int("StrRef") as u32).unwrap_or_default(),
                    if icon == "****" {
                        String::new()
                    } else {
                        icon.to_owned()
                    },
                )
            }
        };
        shown.push((text, icon));
        if shown.len() == 2 {
            break;
        }
    }
    let mut shown = shown.into_iter();
    [
        shown.next().unwrap_or_default(),
        shown.next().unwrap_or_default(),
    ]
}

/// Whether a creature is poisoned, for the portrait's alert (`.Poisoned`): one of its active effects came from an ability
/// whose `abi_base` Label names poison (the poison coatings and the Poison talents). GUESSED: effects.gda has no poison
/// type, and the exe's writer of the token was not read.
pub(crate) fn is_poisoned(world: &mut World, id: ObjectId) -> bool {
    let abilities: Vec<i32> = world.rules.creatures.get(&id).map_or_else(Vec::new, |c| {
        c.effects
            .active()
            .iter()
            .map(|e| e.spec.ability_id)
            .filter(|&a| a != 0)
            .collect()
    });
    abilities.into_iter().any(|a| {
        world
            .ability_label(a)
            .to_ascii_lowercase()
            .contains("poison")
    })
}

/// The tokens of one creature under `base` (a party slot's `Party.Members.<n>` or a summon's `Party.Summons.<n>`, which
/// the movie reads alike through `SetCreatureToken`).
fn push_creature(
    set: &mut Vec<(String, HostValue)>,
    world: &mut World,
    base: &str,
    id: ObjectId,
    selected: &[ObjectId],
) {
    let token = |suffix: &str| format!("{base}{suffix}");
    let name = if world.object(id).is_some() {
        world.object_name_text(id)
    } else {
        String::new()
    };
    let class = world
        .rules
        .creatures
        .get(&id)
        .and_then(|c| c.bases.get(&CURRENT_CLASS))
        .and_then(|&class| world.rules.tables().class(class as i32))
        .cloned();
    let uses_mana = class.as_ref().is_some_and(|c| c.uses_mana);
    let health = world.creature_property(id, HEALTH, 0);
    let health_total = world.creature_property(id, HEALTH, PROPERTY_MAX);
    let mana = world.creature_property(id, MANA_STAMINA, 0);
    let mana_total = world.creature_property(id, MANA_STAMINA, PROPERTY_MAX);
    let level = world.creature_property(id, LEVEL, 0);

    set.push((token(""), number(f64::from(id.0))));
    set.push((token(".ID"), number(f64::from(id.0))));
    set.push((token(".Name"), text(&name)));
    let [(current, current_icon), (pending, pending_icon)] = command_display(world, id);
    set.push((token(".CurrentAction"), text(&current)));
    set.push((token(".CurrentActionIcon"), text(&current_icon)));
    set.push((token(".PendingAction"), text(&pending)));
    set.push((token(".PendingActionIcon"), text(&pending_icon)));
    // The portrait's alert icons (`AlertPoison_mc`, `AlertParalyze_mc`): paralysis is the effect type 8; no poison effect
    // type exists in effects.gda, so a poison is an effect of an ability whose `abi_base` Label names poison (GUESSED:
    // the exe's writer was not read; see `is_poisoned`)
    set.push((
        token(".Paralyzed"),
        HostValue::Boolean(
            world
                .rules
                .creatures
                .get(&id)
                .is_some_and(|c| c.effects.has_kind(8)),
        ),
    ));
    let poisoned = is_poisoned(world, id);
    set.push((token(".Poisoned"), HostValue::Boolean(poisoned)));
    // The portrait's background frame (`portraits.gda` `PortraitTint`; the movie observes this token and sends
    // it to `gotoAndStop`, `gfx-as portraits`)
    if !world.is_summon(id) {
        set.push((
            token(".PortraitProperties.PortraitTint"),
            number(crate::screens_backend::party::portrait_tint(world, id)),
        ));
    }
    set.push((token(".Attributes.7.Current"), number(f64::from(health))));
    set.push((
        token(".Attributes.7.Total"),
        number(f64::from(health_total)),
    ));
    set.push((token(".Attributes.8.Current"), number(f64::from(mana))));
    set.push((token(".Attributes.8.Total"), number(f64::from(mana_total))));
    // The reserve the sustained abilities hold (negative): the bar is current / (total - reserve), and a second
    // bar shows the reserve (`portraits.gfx` `UpdateManaStaminaBar`)
    set.push((
        token(".AbilityUpkeepCost"),
        number(f64::from(world.ability_upkeep_cost(id))),
    ));
    set.push((token(".Attributes.15.Total"), number(f64::from(level))));
    set.push((token(".Stats.ClassHasMana"), HostValue::Boolean(uses_mana)));
    // The portrait's level-up mark (`LevelUpIndicator_mc`, portraits.gfx): shown while the creature's
    // CanLevelUp flag is set
    let pending = world.game().int(id, "CanLevelUp") != 0;
    set.push((
        token(".PortraitLevelUp"),
        number(f64::from(u8::from(pending))),
    ));
    if let Some(class) = &class {
        set.push((token(".Stats.ClassName"), text(&class.label)));
    }
    set.push((
        token(".UserSelected"),
        HostValue::Boolean(selected.contains(&id)),
    ));
    // Portrait pictures: the Portraits movie loads `.Portrait` as an image name, and "?"
    // (its own "no picture" value) unloads it. The head renders are not made yet (NOTES.md).
    set.push((token(".Portrait"), text("?")));
}

impl HudFeed {
    /// The values for the world as it is now. The party is the world's party (the hero when no
    /// party is set), and the quickslots and the minimap are the hero's and the area's.
    pub fn update(&mut self, world: &mut World, area: &HudArea) -> HudValues {
        let mut set: Vec<(String, HostValue)> = Vec::new();
        let hero = world.hero();
        let party = party_slots(world);
        let selected = world.selected_members();

        for slot in 0..PARTY_SLOTS {
            let token = |suffix: &str| format!("Party.Members.{slot}{suffix}");
            set.push((
                format!("PORTRAITS_PMEMBER_{slot}_VISIBILITY"),
                HostValue::Boolean(slot < party.len()),
            ));
            let Some(&id) = party.get(slot) else {
                // A portrait is hidden while its creature token is unset (the movie's
                // `GetValue(token) == null`), and it starts shown and reacts only to a change: so the
                // token is set (0) until the first delivery, and unset after it (see `HudFeed::delivered`)
                if !self.primed {
                    set.push((token(""), number(0.0)));
                }
                continue;
            };
            push_creature(
                &mut set,
                world,
                &format!("Party.Members.{slot}"),
                id,
                &selected,
            );
        }
        // The summon portraits: a summon shows beside its summoner's portrait (`Party.Summons.<summoner's slot>`). An
        // empty one is 0 until the first delivery and then null (set, not unset: a read of an unset token is logged as
        // unanswered), which hides the portrait (the same as an empty party slot above)
        let summons: Vec<ObjectId> = world
            .party_members()
            .into_iter()
            .filter(|&id| world.is_summon(id))
            .collect();
        for slot in 0..PARTY_SLOTS {
            let base = format!("Party.Summons.{slot}");
            let summon = party.get(slot).and_then(|&owner| {
                summons
                    .iter()
                    .copied()
                    .find(|&s| world.summoner_of(s) == Some(owner))
            });
            match summon {
                Some(summon) => push_creature(&mut set, world, &base, summon, &selected),
                None if self.primed => set.push((base, HostValue::Null)),
                None => set.push((base, number(0.0))),
            }
        }
        set.push((
            "Party.SelectableMemberCount".into(),
            number(party.len() as f64),
        ));
        set.push(("Party.SelectedCount".into(), number(selected.len() as f64)));
        set.push((
            "Party.Hero.ID".into(),
            number(f64::from(hero.map_or(0, |h| h.0))),
        ));
        set.push((
            "Party.QuickbarLocked".into(),
            HostValue::Boolean(world.ui().quickbar_locked),
        ));

        // The quickslots of the member the player leads: the ability in each slot (the id the
        // QuickBar's slot reads from `.AbilityID`), its owner flag, and the state of the ability
        let leader = world.party_leader().or(hero);
        if let Some(leader) = leader {
            set.push(("GUI.SelectedChar.ID".into(), number(f64::from(leader.0))));
            // The weapon set toggle of the quickbar: the leader's set in use, and whether a creature can switch it
            set.push((
                "GUI.SelectedChar.ActiveWeaponSet".into(),
                number(f64::from(world.active_weapon_set_of(leader))),
            ));
            // The toggle is enabled only when both are 1 (`UpdateWeaponSetToggleButton`, `gfx-as quickbar`); a script's
            // SetCanChangeEquipment(0) takes the equipment away, else a creature can change it
            set.push((
                "GUI.SelectedChar.CanChangeEquipment".into(),
                HostValue::Boolean(world.game().int_or(leader, "CanChangeEquipment", 1) != 0),
            ));
            set.push((
                "GUI.SelectedChar.CanSwitchWeaponSets".into(),
                HostValue::Boolean(world.rules.creatures.contains_key(&leader)),
            ));
            // The name the quickbar's PlayerName shows (its authored text is a font sample until a name arrives)
            let leader_name = if world.object(leader).is_some() {
                world.object_name_text(leader)
            } else {
                String::new()
            };
            set.push(("GUI.SelectedChar.Name".into(), text(&leader_name)));
            // The effect bar: one icon per ability among the leader's effects, in effect order (the exe skips an
            // ability it has listed, 0x6b9470). An effect of no ability has no icon. RemainingPercent drives the icon's
            // pie, RemainingTime (ms) its tooltip; a lasting effect has neither
            let mut listed = BTreeSet::new();
            let effects: Vec<(i32, ObjectId, f32, f32)> = world
                .rules
                .creatures
                .get(&leader)
                .map(|c| {
                    c.effects
                        .active()
                        .iter()
                        .map(|e| {
                            (
                                e.spec.ability_id,
                                e.spec.creator,
                                e.remaining as f32,
                                e.spec.seconds,
                            )
                        })
                        .filter(|&(ability, ..)| ability != 0 && listed.insert(ability))
                        .collect()
                })
                .unwrap_or_default();
            for (i, &(ability, creator, remaining, seconds)) in effects.iter().enumerate() {
                let base = format!("GUI.SelectedChar.EffectList.{i}");
                let hostile = world.hostility(leader, creator) == Some(crate::ai::HOSTILE);
                // The list's length is the count of its numbered tokens (`GetNumMembers`); a token set last frame and
                // not this one is unset, which shortens the list
                set.push((base.clone(), number(f64::from(ability))));
                set.push((format!("{base}.AbilityID"), number(f64::from(ability))));
                set.push((
                    format!("{base}.IsConsideredHostile"),
                    number(f64::from(u8::from(hostile))),
                ));
                let timed = remaining.is_finite() && seconds > 0.0;
                set.push((
                    format!("{base}.RemainingPercent"),
                    number(if timed {
                        f64::from((remaining / seconds).clamp(0.0, 1.0)) * 100.0
                    } else {
                        0.0
                    }),
                ));
                set.push((
                    format!("{base}.RemainingTime"),
                    number(if timed {
                        f64::from(remaining * 1000.0)
                    } else {
                        0.0
                    }),
                ));
            }
            // The XP bar: the level and the experience, which the quickbar places between the level's and the next
            // level's `exptable` rows (`CreatureUtils.GetExperienceInfo`, `gfx-as quickbar`)
            for property in [LEVEL, EXPERIENCE] {
                set.push((
                    format!("GUI.SelectedChar.Attributes.{property}.Total"),
                    number(f64::from(world.creature_property(leader, property, 0))),
                ));
            }
            set.push((
                "GUI.SelectedChar.Stats.QuickbarLocked".into(),
                HostValue::Boolean(false),
            ));
            set.extend(quickslot_values(world, leader));
        }
        for slot in 0..PARTY_SLOTS {
            set.push((
                format!("Party.MemberSelected.{slot}"),
                HostValue::Boolean(party.get(slot).is_some_and(|id| selected.contains(id))),
            ));
        }

        // The minimap: the area's name and map, the map's world bounds (WorldBoundsMin is
        // (Left, Bottom) and WorldBoundsMax is (Right, Top) in the movie's code), and the hero.
        set.push(("Area.Name".into(), text(&area.name)));
        set.push(("Area.ResRef".into(), text(&area.resref)));
        set.push(("GUI.MinimapOpen".into(), HostValue::Boolean(true)));
        set.push(("MINIMAP_GAME_MODE".into(), number(GAME_MODE_EXPLORE)));
        // The mode a fight is in (the navbar's party button is greyed in one: its `GetCombatState` compares this with
        // GM_COMBAT, which the movies' constants make 1, the script's combat mode). Other modes read as exploration.
        let mode = if world.script.state.game_mode == GAME_MODE_COMBAT {
            f64::from(GAME_MODE_COMBAT)
        } else {
            GAME_MODE_EXPLORE
        };
        set.push(("GameModeController.CurrentGameMode".into(), number(mode)));
        // The party picker's status (`Party.PartyPickerGUIStatus`: 0 no use, 1 read only, 2 use), which the navbar's
        // party button is enabled by when it is not 0 (`SetPartyPickerGUIStatus` sets it; nothing else does).
        set.push((
            "Party.PartyPickerGUIStatus".into(),
            number(f64::from(world.ui().party_picker_status)),
        ));
        if let Some(map) = &area.map {
            set.push(("MINIMAP_IMAGE".into(), text(map)));
            set.push(("Area.Minimap".into(), text(map)));
        }
        if let Some((lower, upper)) = area.bounds {
            set.push(("Area.MinimapLeft".into(), number(f64::from(lower[0]))));
            set.push(("Area.MinimapBottom".into(), number(f64::from(lower[1]))));
            set.push(("Area.MinimapRight".into(), number(f64::from(upper[0]))));
            set.push(("Area.MinimapTop".into(), number(f64::from(upper[1]))));
        }
        // The part of the texture the map covers (see `HudArea::map_used`), and the area's `North` turn.
        set.push((
            "Area.MinimapWidth".into(),
            number(f64::from(area.map_used.0)),
        ));
        set.push((
            "Area.MinimapHeight".into(),
            number(f64::from(area.map_used.1)),
        ));
        set.push(("Area.North".into(), number(f64::from(area.north))));
        if let Some(hero) = hero {
            if let Some(object) = world.object(hero) {
                let [x, y, _] = object.position;
                set.push(("MAP_CAMERA_POSITION_X".into(), number(f64::from(x))));
                set.push(("MAP_CAMERA_POSITION_Y".into(), number(f64::from(y))));
            }
            // Heading in degrees: the GetFacing angle (the engine convention; the movie's origin is a guess).
            let facing = world.facing_of(hero).unwrap_or(0.0);
            set.push(("MAP_CAMERA_ORIENTATION".into(), number(f64::from(facing))));
        }

        // The notification area's entries (`Party.Alerts`, see `crate::alerts`): the list's count, which is the
        // token the movie observes, and each entry's fields. An entry that has run its time is unset (the diff below).
        let alerts = world.party_alerts();
        if !alerts.is_empty() {
            set.push(("Party.Alerts".into(), number(alerts.len() as f64)));
        }
        for (index, alert) in alerts.iter().enumerate() {
            let token = format!("Party.Alerts.{index}");
            let name = world.object_name_text(alert.object);
            set.push((token.clone(), number(index as f64)));
            set.push((format!("{token}.Type"), number(f64::from(alert.kind))));
            set.push((format!("{token}.New"), number(1.0)));
            set.push((format!("{token}.WasUber"), number(0.0)));
            set.push((
                format!("{token}.IntegerArg"),
                number(f64::from(alert.integer_arg)),
            ));
            set.push((
                format!("{token}.ObjectID"),
                number(f64::from(alert.object.0)),
            ));
            set.push((format!("{token}.ObjectID.Name"), text(&name)));
            // A quest alert's plot and whether it completed: the movie's quest branch reads both (its text, its sound,
            // and a click's `GUI.GoToQuest`). Not fed, the quest alert showed nothing (pass 604).
            set.push((format!("{token}.QuestResRef"), text(&alert.quest)));
            set.push((
                format!("{token}.QuestCompleted"),
                number(f64::from(u8::from(alert.quest_completed))),
            ));
        }

        // The uber banners (`Party.UberAlerts`, the uber movie's UberNotificationArea): the count, which the movie
        // observes, then each entry's fields. `New` is 1 while the banner is listed; the movie clears it itself, and it
        // reads the list again only when the count changes.
        let uber = world.uber_alerts();
        if !uber.is_empty() {
            set.push(("Party.UberAlerts".into(), number(uber.len() as f64)));
        }
        for (index, alert) in uber.iter().enumerate() {
            let token = format!("Party.UberAlerts.{index}");
            set.push((format!("{token}.New"), number(1.0)));
            set.push((format!("{token}.Type"), number(f64::from(alert.kind))));
            set.push((format!("{token}.CustomText"), text(&alert.custom_text)));
            set.push((format!("{token}.CustomIcon"), text(&alert.custom_icon)));
        }

        // The approval of each companion, for the portraits' approval bar (`CreatureUtils.GetApprovalInfo` reads the
        // `Party.Approval.<n>` tokens the character record also reads).
        let approvals = crate::screens_backend::charrecord::approval_values_for_movies(world);
        set.extend(approvals);

        // The army control's buttons (`armycontrol.gfx`, a HUD movie that shows the plot-action set `SetPlotActionSet`
        // chose). The movie plays its intro for the frame the set changes in, which it reads from `NewActionSet`
        // (and writes 0 back): so that token is set for that one frame.
        set.extend(crate::screens_backend::armycontrol::values(world));
        let army_set = crate::screens_backend::armycontrol::action_set(world);
        let activation = crate::screens_backend::armycontrol::activation(world);
        if army_set != self.army_set || activation != self.army_activation {
            self.army_set = army_set;
            self.army_activation = activation;
            set.push((
                crate::screens_backend::armycontrol::NEW_SET.into(),
                HostValue::Boolean(army_set != 0),
            ));
        }

        let now: BTreeSet<String> = set.iter().map(|(name, _)| name.clone()).collect();
        let unset = self.shown.difference(&now).cloned().collect();
        self.shown = now;
        HudValues { set, unset }
    }

    /// The values of a frame have been delivered to the movies (see `hud::feed`). The movies register their
    /// observers on their first frame, so until this is called an empty slot's token stays set (to 0): the
    /// observer sees the value, and the next frame's unset is a change it hides on.
    pub fn delivered(&mut self) {
        self.primed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::ALERT_APPROVAL;
    use crate::world::{object_type, test_world, Object};

    /// A creature carrying an effect of an ability labelled for poison shows the portrait's poison alert (GUESSED rule).
    #[test]
    #[ignore = "needs DAO_PATH (the install)"]
    fn a_poison_effect_raises_the_portraits_poison_alert() {
        use crate::rules::effects::{DurationType, EffectSpec};
        let dir = std::env::var_os("DAO_PATH").expect("set DAO_PATH");
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut world = crate::world::World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        world.ensure_module();
        let table = world.twoda("abi_base").expect("abi_base");
        let poison = (0..table.row_count())
            .filter_map(|i| table.row(i))
            .find(|r| r.string("Label").to_ascii_lowercase().contains("poison"))
            .map(|r| r.int("ID"))
            .expect("an ability named for poison");
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.ensure_creature(hero);
        assert!(!is_poisoned(&mut world, hero));
        let mut spec = EffectSpec::new(1017, DurationType::Temporary, 10.0, hero);
        spec.ability_id = poison;
        world.apply_effect(hero, spec);
        assert!(is_poisoned(&mut world, hero));
    }

    /// An item's quickslot carries the tag of its template as `.SourceItemTag` and the invalid id as `.SourceItem` while
    /// the party carries none of it.
    #[test]
    fn an_item_slot_names_its_source_item() {
        let mut world = test_world();
        let who = world.create_fake_pc();
        world.script.twodas.preset(
            "abi_",
            crate::rules::tables::testing::table("ID UseType\n200010 2"),
        );
        world.set_quick_item(who, 3, 200010, "gen_im_qck_health_101");
        let set = quickslot_values(&mut world, who);
        let get = |k: &str| {
            set.iter()
                .find(|(n, _)| n.ends_with(k))
                .map(|(_, v)| v.clone())
        };
        assert_eq!(
            get("QuickSlots.3.SourceItemTag"),
            Some(text("gen_im_qck_health_101"))
        );
        assert_eq!(
            get("QuickSlots.3.SourceItem"),
            Some(number(f64::from(0x7F00_0000_u32)))
        );
    }

    /// Pass 769: the ARE's `North` is fed as `Area.North` (the minimap movie turns the map by 90 degrees a step).
    #[test]
    fn the_areas_north_turn_is_fed_to_the_minimap() {
        let mut world = test_world();
        let area = HudArea {
            north: 3,
            ..HudArea::default()
        };
        let values = HudFeed::default().update(&mut world, &area).set;
        let north = values
            .iter()
            .find(|(n, _)| n == "Area.North")
            .map(|(_, v)| v.clone());
        assert_eq!(north, Some(number(3.0)));
    }

    /// The world tooltip names a creature (its rank and bars) and a placeable (its two lines), and nothing for a waypoint.
    #[test]
    fn the_hover_tip_tells_a_creature_from_a_placeable() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.join_party(hero);
        let foe = world.insert(Object::new(object_type::CREATURE, "hurlock"));
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        let spot = world.insert(Object::new(object_type::WAYPOINT, "wp"));
        assert!(matches!(
            hover_tip(&mut world, foe),
            Some(HoverTip::Creature { dead: false, .. })
        ));
        assert!(matches!(
            hover_tip(&mut world, chest),
            Some(HoverTip::Placeable { .. })
        ));
        assert_eq!(hover_tip(&mut world, spot), None);
    }

    /// The slot whose ability waits for a target is the pending one (`PendingHighlight_mc`); the others are not.
    #[test]
    fn the_slot_waiting_for_a_target_is_pending() {
        let mut world = test_world();
        let who = world.create_fake_pc();
        world.game.quickslots.insert((who, 0), 10204);
        world.game.quickslots.insert((who, 1), 9);
        world.set_pending_ability(Some(9));
        let values = quickslot_values(&mut world, who);
        let pending = |slot: usize| {
            let name = format!("GUI.SelectedChar.Stats.QuickSlots.{slot}.PendingActivation");
            values
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(pending(1), Some(HostValue::Boolean(true)));
        assert_eq!(pending(0), Some(HostValue::Boolean(false)));
    }

    /// The portrait's command pair skips a command whose row has no `DisplayInGUI` (a Wait) and names the icon of one that has.
    #[test]
    fn the_portrait_shows_the_displayed_commands_only() {
        use crate::actions::{new_command, Body, CommandType};
        let mut world = test_world();
        world.script.twodas.preset(
            "commands",
            crate::rules::tables::testing::table(
                "ID StrRef DisplayInGUI Icon\n1 0 1 ic_attack\n13 0 0 ****",
            ),
        );
        let who = world.insert(Object::new(object_type::CREATURE, "gen00fl_alistair"));
        let foe = world.insert(Object::new(object_type::CREATURE, "hurlock"));
        let wait = new_command(CommandType::Wait, Body::Wait { seconds: 5.0 });
        let attack = new_command(CommandType::Attack, Body::Attack { target: foe });
        world.add_command(who, &wait, false, false, None);
        world.add_command(who, &attack, false, false, None);
        let [current, pending] = command_display(&mut world, who);
        assert_eq!(current.1, "ic_attack");
        assert_eq!(pending, Default::default());
    }

    #[test]
    fn an_approval_alert_is_fed_to_the_notification_area() {
        // The movie reads the list as `Party.Alerts.<n>` with `.Type`, `.IntegerArg` and `.ObjectID.Name`.
        let mut world = test_world();
        let companion = world.insert(Object::new(object_type::CREATURE, "alistair"));
        world.push_party_alert(ALERT_APPROVAL, 3, companion);
        let values = HudFeed::default()
            .update(&mut world, &HudArea::default())
            .set;
        let get = |name: &str| {
            values
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("Party.Alerts"), Some(number(1.0)));
        assert_eq!(get("Party.Alerts.0.Type"), Some(number(8.0)));
        assert_eq!(get("Party.Alerts.0.IntegerArg"), Some(number(3.0)));
        assert_eq!(
            get("Party.Alerts.0.ObjectID"),
            Some(number(f64::from(companion.0)))
        );
        assert!(get("Party.Alerts.0.ObjectID.Name").is_some());
        assert_eq!(get("Party.Alerts.1.Type"), None);
    }

    #[test]
    fn an_area_banner_is_fed_to_the_uber_list() {
        // The uber movie reads `Party.UberAlerts` (the count) and `Party.UberAlerts.0.{New,Type,CustomText}`.
        let mut world = test_world();
        world.push_uber_alert(crate::alerts::ALERT_WORLD_MAP, "Lothering", "");
        let values = HudFeed::default()
            .update(&mut world, &HudArea::default())
            .set;
        let get = |name: &str| {
            values
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("Party.UberAlerts"), Some(number(1.0)));
        assert_eq!(get("Party.UberAlerts.0.New"), Some(number(1.0)));
        assert_eq!(get("Party.UberAlerts.0.Type"), Some(number(10.0)));
        assert_eq!(
            get("Party.UberAlerts.0.CustomText"),
            Some(text("Lothering"))
        );
        assert_eq!(get("Party.UberAlerts.1.Type"), None);
    }

    /// The minimap's bounds and texture coverage are the environment's `_mmi` file's, not the ARL's: Slot_7's lair
    /// (`brc203d`) has its map at x -314..-77 and y -62..211 over 0.69 by 0.80 of the texture, and the Lady of the
    /// Forest (-187.1, 11.2) then lands in the root chamber of the picture (texel 381, 600).
    #[test]
    #[ignore = "needs DAO_PATH (the install)"]
    fn the_minimap_takes_the_bounds_of_the_mmi_file() {
        let dir = std::env::var_os("DAO_PATH").expect("set DAO_PATH");
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let area = crate::area::load_environment(&rm, "brc203d").expect("the lair's ARL");
        let hud = HudArea::new(&rm, &area);
        let (lower, upper) = hud.bounds.expect("bounds");
        assert!((lower[0] + 314.04).abs() < 0.01 && (upper[1] - 211.42).abs() < 0.01);
        let lady = [-187.1f32, 11.2];
        let x =
            (lady[0] - lower[0]) / (upper[0] - lower[0]) * hud.map_used.0 * hud.map_size.0 as f32;
        let y = (1.0 - (lady[1] - lower[1]) / (upper[1] - lower[1]))
            * hud.map_used.1
            * hud.map_size.1 as f32;
        assert!(
            (x - 381.0).abs() < 3.0 && (y - 600.0).abs() < 3.0,
            "the Lady is at texel {x}, {y}"
        );
    }

    /// The navbar's party button is enabled by `Party.PartyPickerGUIStatus` (not 0) and greyed in a fight
    /// (`CurrentGameMode` is GM_COMBAT). Before this feed, the status was never sent, so the movie's comparison read NaN
    /// and the button stayed greyed.
    /// Morrigan's Death Syphon (10500) holds a status and an upkeep effect, and the bar shows its icon once; an effect
    /// of no ability (an item's) has none.
    #[test]
    fn the_effect_bar_lists_each_ability_of_the_leader_once() {
        use crate::rules::effects::{DurationType, EffectSpec, UPKEEP};
        let mut world = test_world();
        let leader = world.insert(Object::new(object_type::CREATURE, "morrigan"));
        world.set_hero_for_tests(leader);
        world.rules.set_base(leader, MANA_STAMINA, 210.0);
        for (kind, ability) in [(5, 10500), (UPKEEP, 10500), (1012, 0)] {
            let mut spec = EffectSpec::new(kind, DurationType::Permanent, 0.0, leader);
            spec.ability_id = ability;
            let effects = &mut world
                .rules
                .creatures
                .get_mut(&leader)
                .expect("the creature")
                .effects;
            effects.restore(spec, f32::INFINITY);
        }
        let values = HudFeed::default()
            .update(&mut world, &HudArea::default())
            .set;
        let list: Vec<_> = values
            .iter()
            .filter(|(n, _)| {
                n.starts_with("GUI.SelectedChar.EffectList.") && n.ends_with(".AbilityID")
            })
            .map(|(_, v)| v.clone())
            .collect();
        assert_eq!(list, vec![number(10500.0)]);
        assert!(values
            .iter()
            .any(|(n, _)| n == "GUI.SelectedChar.Attributes.19.Total"));
    }

    #[test]
    fn the_party_button_gets_the_picker_status_and_the_fight_mode() {
        let mut world = test_world();
        let get = |world: &mut World, name: &str| {
            HudFeed::default()
                .update(world, &HudArea::default())
                .set
                .into_iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v)
        };
        assert_eq!(
            get(&mut world, "Party.PartyPickerGUIStatus"),
            Some(number(0.0)),
            "no picker use until a script sets it"
        );
        world.set_party_picker_status(2);
        assert_eq!(
            get(&mut world, "Party.PartyPickerGUIStatus"),
            Some(number(2.0))
        );
        assert_eq!(
            get(&mut world, "GameModeController.CurrentGameMode"),
            Some(number(0.0)),
            "exploration"
        );
        world.script.state.game_mode = GAME_MODE_COMBAT;
        assert_eq!(
            get(&mut world, "GameModeController.CurrentGameMode"),
            Some(number(1.0)),
            "a fight is GM_COMBAT"
        );
        world.script.state.game_mode = 5;
        assert_eq!(
            get(&mut world, "GameModeController.CurrentGameMode"),
            Some(number(0.0)),
            "another script mode reads as exploration"
        );
    }
}
