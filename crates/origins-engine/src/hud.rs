//! The HUD over the 3D view: the Portraits, QuickBar and Minimap movies, fed from the world each
//! frame. The values come from `dragonage::hud_backend`; this applies them to the screens.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use aurora::resman::ResMan;
use dragonage::hud_backend::{HudArea, HudFeed};
use dragonage::screens_backend::tooltips::{SOURCES as TOOLTIP_SOURCES, VALUES as TOOLTIP_VALUES};
use dragonage::world::World;
use flash::avm::HostValue;
use nwscript::ObjectId;

use crate::gui_manager::{GuiManager, Requests};
use crate::screens::floaty::LAYER as FLOATY_LAYER;

/// The HUD movies, drawn over the 3D view (toggled with H), by their movie names: the navbar (the row of
/// buttons across the top that open the menus) comes after the minimap, the notification area (the party's
/// alerts, such as an approval change) and the floaty layer draw over the minimap, and the tooltip movie is
/// drawn last, over the other HUD elements.
pub const HUD_SCREENS: [&str; 8] = [
    "portraits",
    "quickbar",
    "minimap",
    ARMYCONTROL,
    NAVBAR,
    NOTIFICATIONS,
    FLOATY_LAYER,
    TOOLTIPS,
];

/// The party bar's movie (`portraits.gfx`): the member portraits, and the text a `DisplayPortraitMessage` shows next to one.
pub const PORTRAITS: &str = "portraits";

/// The navbar's movie (`navbar.gfx`): the top bar of buttons, each opening a menu (Inventory, Journal, Map,
/// Tactics, the character record and so on). Its buttons send `GUI.ToggleFullScreenGUI <screen>`.
const NAVBAR: &str = "navbar";

/// The army control's movie (`armycontrol.gfx`): the plot-action buttons of the climax's army and of the Fade's shapes, shown while
/// `SetPlotActionSet` has chosen a set. Its `ArmyControl.UsePlotAction` is carried out by the play view (`hud_messages`).
pub const ARMYCONTROL: &str = "armycontrol";

/// The notification area's movie (`notifications.gfx`): the party's alerts, fed by `dragonage::alerts`.
const NOTIFICATIONS: &str = "notifications";

/// The tooltip movie, which shows the HUD's tooltips (see `dragonage::screens_backend::tooltips`).
const TOOLTIPS: &str = "tooltips";

/// The quickbar's movie: the drop target of a drag a screen holds, whose `GUI.Dragging` is set while one is on
/// (`GuiManager::set_drag_on`, from `play::hud`'s `sync_drag`).
const QUICKBAR: &str = "quickbar";

/// The HUD for the world's current area, with its movies started. The values are fed before the
/// movies start, as the game has them set before it opens its screens: the minimap reads its map
/// texture once, when it starts.
pub fn build(
    rm: &Arc<ResMan>,
    names: &[(String, u16)],
    world: &mut World,
    area: &HudArea,
    state: &mut HudFeed,
) -> Option<GuiManager> {
    let mut hud = GuiManager::new(
        Arc::clone(rm),
        names,
        Rc::new(RefCell::new(Requests::default())),
    )
    .ok()?;
    hud.share_pointer_between_movies();
    // The values are defaults of the screens opened next (`set_value` reaches only the screens already on
    // display, and none is yet): a movie reads some of them as it starts, the quickbar's icons the party
    // (`MemberInActiveParty`) to enable themselves. They are dropped once the movies are up, and `feed` keeps
    // the values from then on.
    let values = state.update(world, area);
    let names: Vec<String> = values.set.iter().map(|(name, _)| name.clone()).collect();
    for (name, value) in values.set {
        hud.set_default(&name, value);
    }
    for screen in HUD_SCREENS {
        if let Err(e) = hud.push(screen) {
            eprintln!("error: {e:#}");
        }
    }
    for name in names {
        hud.remove_default(&name);
    }
    Some(hud)
}

/// Set the HUD's token values from the world, unset the ones it no longer has, and deliver the
/// token callbacks the HUD movies observe.
pub fn feed(hud: &mut GuiManager, world: &mut World, area: &HudArea, state: &mut HudFeed) {
    let values = viewer::profile::time("hud state", || state.update(world, area));
    viewer::profile::time("hud values", || {
        for name in &values.unset {
            hud.remove_value(name);
        }
        for (name, value) in values.set {
            hud.set_value(&name, value);
        }
    });
    // The head renders of the party: their pictures are named by the portrait tokens
    viewer::profile::time("hud portraits", || crate::portrait::feed_party(hud, world));
    viewer::profile::time("hud minimap", || {
        crate::minimap_feed::feed(hud, world, area, state.view_heading, state.minimap_scale)
    });
    viewer::profile::time("hud tooltips", || copy_tooltips(hud));
    viewer::profile::time("hud tokens", || hud.deliver_tokens());
    state.delivered();
}

/// The tooltip of the object under the pointer (`GameModeExplore.PendingTargetID`, the movie `tooltips`): the token names the
/// movie observes, and for a creature the `CachedGameData.Creatures[id]` entry its interval reads (`UpdateCreatureTooltip`).
/// `hovered` is None while a screen covers the world or a drag runs. The movie's key text for the two actions
/// (`InputMappings.Mappings.PerformPrimaryAction.PrimaryMappedKey`) is the mouse buttons (GUESSED: the port has no binding
/// row for them).
pub fn feed_world_tooltip(hud: &mut GuiManager, world: &mut World, hovered: Option<ObjectId>) {
    use dragonage::hud_backend::{hover_tip, HoverTip};
    use flash::avm::Value;
    const NONE: f64 = 4_294_967_295.0;
    let tip = hovered.and_then(|id| hover_tip(world, id).map(|t| (id, t)));
    let string = |s: &str| HostValue::String(Rc::from(s));
    let target = tip.as_ref().map_or(NONE, |(id, _)| f64::from(id.0));
    let creature = matches!(tip, Some((_, HoverTip::Creature { .. })));
    let (name, primary, secondary) = match &tip {
        Some((
            _,
            HoverTip::Placeable {
                name,
                primary,
                secondary,
            },
        )) => (name.as_str(), primary.as_str(), secondary.as_str()),
        _ => ("", "", ""),
    };
    for (token, value) in [
        (
            "InputMappings.Mappings.PerformPrimaryAction.PrimaryMappedKey",
            string("Left-click"),
        ),
        (
            "InputMappings.Mappings.PerformSecondaryAction.PrimaryMappedKey",
            string("Right-click"),
        ),
        (
            "GameModeExplore.PendingTargetID.IsCreature",
            HostValue::Boolean(creature),
        ),
        (
            "GameModeExplore.PendingTargetID.IsPlaceable",
            HostValue::Boolean(tip.is_some() && !creature),
        ),
        (
            "GameModeExplore.PendingTargetID.PlaceableName",
            string(name),
        ),
        (
            "GameModeExplore.PendingTargetID.PrimaryAction",
            string(primary),
        ),
        (
            "GameModeExplore.PendingTargetID.SecondaryAction",
            string(secondary),
        ),
    ] {
        hud.set_value_of(TOOLTIPS, token, value);
    }
    if let Some((
        id,
        HoverTip::Creature {
            name,
            rank,
            has_mana,
            health,
            health_total,
            mana,
            mana_total,
            hostile,
            in_party,
            dead,
        },
    )) = &tip
    {
        if let Some(vm) = hud.vm_of(TOOLTIPS) {
            let written = (|| -> Result<(), flash::avm::Error> {
                let creatures = vm.get_variable("CachedGameData.Creatures")?.as_object();
                let (Some(creatures), Value::Object(entry)) =
                    (creatures, vm.create_object("Object", &[])?)
                else {
                    return Ok(());
                };
                for (key, value) in [
                    ("Name", Value::String(Rc::from(name.as_str()))),
                    ("Rank", Value::String(Rc::from(*rank))),
                    ("HasMana", Value::Boolean(*has_mana)),
                    ("CurrentHealth", Value::Number(f64::from(*health))),
                    ("TotalHealth", Value::Number(f64::from(*health_total))),
                    ("CurrentManaStamina", Value::Number(f64::from(*mana))),
                    ("TotalManaStamina", Value::Number(f64::from(*mana_total))),
                    ("IsHostile", Value::Boolean(*hostile)),
                    ("IsInParty", Value::Boolean(*in_party)),
                    ("IsDead", Value::Boolean(*dead)),
                ] {
                    vm.set_member(entry, key, value)?;
                }
                vm.set_member(creatures, &id.0.to_string(), Value::Object(entry))
            })();
            if let Err(e) = written {
                eprintln!("error: tooltip creature entry: {e}");
            }
        }
    }
    hud.set_value_of(
        TOOLTIPS,
        "GameModeExplore.PendingTargetID",
        HostValue::Number(target),
    );
}

/// The tooltip channel: the tooltip attributes the HUD movies set are copied to the tooltip movie, the
/// first HUD movie that has each one. An attribute no HUD movie sets is unset on the tooltip movie.
/// A drag holds them back until it ends (the screens' channel does the same, `GameScreens::update_tooltips`):
/// the row under the pointer is the drag's, not a tooltip to read.
fn copy_tooltips(hud: &mut GuiManager) {
    let dragging =
        matches!(hud.value_of(QUICKBAR, "GUI.Dragging"), HostValue::Number(on) if on != 0.0);
    // The world tooltip of a placeable writes `GUI.TooltipText` into the tooltip movie itself (`UpdatePlaceableTarget`'s
    // `SetValueUnicode`): it stays while the pointer rests on the object (`feed_world_tooltip`)
    let world_tip = matches!(
        hud.value_of(TOOLTIPS, "GameModeExplore.PendingTargetID"),
        HostValue::Number(id) if id != 4_294_967_295.0
    );
    for name in TOOLTIP_VALUES {
        if world_tip && name == "GUI.TooltipText" {
            continue;
        }
        let value = TOOLTIP_SOURCES
            .iter()
            .map(|movie| hud.value_of(movie, name))
            .find(|value| !matches!(value, HostValue::Null))
            .filter(|_| !dragging);
        match value {
            Some(value) => hud.set_value_of(TOOLTIPS, name, value),
            None => hud.remove_value_of(TOOLTIPS, name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The navbar is one of the HUD's movies: the original shows its button row in exploration (the user's report,
    /// 2026-10-18), and the port never started it.
    #[test]
    fn the_navbar_is_a_hud_movie() {
        assert!(HUD_SCREENS.contains(&"navbar"));
        assert_eq!(NAVBAR, "navbar");
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_minimap_stays_clickable_at_the_window_edge_after_a_resize() {
        let dir = std::env::var_os("DAO_PATH").unwrap();
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let requests = Rc::new(RefCell::new(Requests::default()));
        let mut hud = GuiManager::new(Arc::new(rm), &names, requests.clone()).unwrap();
        hud.set_default("GUI.MinimapOpen", HostValue::Boolean(true));
        hud.set_default("Area.Minimap", HostValue::String("ost000t_mmap_ph".into()));
        hud.push("minimap").unwrap();
        for _ in 0..30 {
            hud.update(17);
        }
        for (size, visible, scale) in [
            ((1024, 768), (1024, 768), 1.0),
            ((1024, 665), (1183, 768), 665.0 / 768.0),
            ((1920, 1080), (1920, 1080), 1.0),
            ((3024, 1964), (1663, 1080), 3024.0 / 1663.0),
            ((800, 900), (1024, 1152), 800.0 / 1024.0),
        ] {
            hud.set_viewport(size);
            hud.update(17);
            let vm = hud.vm_of("minimap").unwrap();
            assert_eq!(vm.stage_size(), visible);
            for (name, expected) in [
                ("width", visible.0 as f64),
                ("x", (1024.0 - visible.0 as f64) / 2.0),
            ] {
                assert!(vm
                    .get_variable(&format!("SceneManager.sm_rSafeZone.{name}"))
                    .unwrap()
                    .strict_equals(&flash::avm::Value::Number(expected)));
            }
            let at = (f64::from(size.0) - 75.0 * scale, 85.0 * scale);
            requests.borrow_mut().push.clear();
            hud.pointer(at, size, None);
            // MinimapHitArea_mc opens the map on a double click.
            for _ in 0..2 {
                assert!(hud.pointer(at, size, Some(true)), "{size:?} at {at:?}");
                hud.pointer(at, size, Some(false));
                hud.update(17);
            }
            assert!(
                requests
                    .borrow()
                    .push
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case("map")),
                "{size:?} at {at:?}"
            );
        }
    }

    /// The select-all toggle of the party bar (`portraits.gfx`, `SelectAllToggle_mc`) is a ToggleButton: a left release
    /// toggles its state and calls `OnButtonAction` when it becomes selected, `OnSecondaryButtonAction` when it becomes
    /// unselected, and both send `Party.ToggleFullPartySelectMessage` (the "secondary action" is the unselect, not the right
    /// button). The ToggleButton has no `onRightReleaseHitArea`, and neither has a member's portrait (a PushButton whose
    /// action is the level-up and the targeted player): a right click on either does nothing in the movie, and the exe
    /// has no other route (its only select-all strings are the message handlers of `CCParty` and `GameModeExplore`, which the
    /// key `=` and the toggle reach). So the right-click select-all of passes 229 and 241 does not exist (pass 655). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_select_all_toggle_answers_the_left_button_only() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let requests = std::rc::Rc::new(std::cell::RefCell::new(Requests::default()));
        let mut hud = GuiManager::new(std::sync::Arc::new(rm), &names, requests).unwrap();
        hud.push(PORTRAITS).unwrap();
        for (i, id) in [7.0, 8.0, 9.0].into_iter().enumerate() {
            hud.set_value(&format!("Party.Members.{i}.ID"), HostValue::Number(id));
        }
        hud.set_value("Party.SelectableMemberCount", HostValue::Number(3.0));
        hud.set_value("Party.SelectedCount", HostValue::Number(1.0));
        for _ in 0..10 {
            hud.update(17);
        }
        hud.take_messages(PORTRAITS);
        let size = (1920, 1080);
        let selects = |hud: &mut GuiManager| {
            for _ in 0..3 {
                hud.update(17);
            }
            hud.take_messages(PORTRAITS)
                .iter()
                .any(|m| m.name == "Party.ToggleFullPartySelectMessage")
        };
        // Right button over the whole left half of the stage: no point sends the message
        for y in (0..size.1).step_by(8) {
            for x in (0..size.0 / 2).step_by(8) {
                let at = (f64::from(x), f64::from(y));
                if hud.pointer_button(at, size, 2, true) {
                    hud.pointer_button(at, size, 2, false);
                    assert!(
                        !selects(&mut hud),
                        "a right click at {at:?} selected the party"
                    );
                }
            }
        }
        // The left button finds the toggle, and clicking it again (the unselect) sends the message again
        let mut found = None;
        'scan: for y in (0..size.1).step_by(8) {
            for x in (0..size.0 / 2).step_by(8) {
                let at = (f64::from(x), f64::from(y));
                if hud.pointer(at, size, Some(true)) {
                    hud.pointer(at, size, Some(false));
                    if selects(&mut hud) {
                        found = Some(at);
                        break 'scan;
                    }
                }
            }
        }
        let at = found.expect("a left click sends the select-all message");
        hud.pointer(at, size, Some(true));
        hud.pointer(at, size, Some(false));
        assert!(
            selects(&mut hud),
            "the second click (OnSecondaryButtonAction) sends it too"
        );
    }

    /// The party bar's `DisplayPortraitMessage` takes "<id> <colour> <text>": the movie finds the member's portrait by
    /// its id (the `Party.Members.N.ID` token) and plays the text of that portrait (needs DAO_PATH).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_portrait_message_plays_the_members_text() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let requests = std::rc::Rc::new(std::cell::RefCell::new(Requests::default()));
        let mut hud = GuiManager::new(std::sync::Arc::new(rm), &names, requests).unwrap();
        hud.push(PORTRAITS).unwrap();
        for _ in 0..3 {
            hud.update(17);
        }
        hud.set_value("Party.Members.0.ID", HostValue::Number(7.0));
        for _ in 0..3 {
            hud.update(17);
        }
        let argument = "7 16711680 Level up";
        let sent = hud.call_object(
            PORTRAITS,
            "SharedLibrary.Portrait",
            "DisplayPortraitMessage",
            &[flash::avm::Value::String(argument.into())],
        );
        assert!(sent.is_ok(), "the portrait message is not taken: {sent:?}");
        for _ in 0..3 {
            hud.update(17);
        }
        let vm = hud.vm_of(PORTRAITS).unwrap();
        assert!(matches!(
            vm.get_variable(
                "Portraits.cm_mcPortraits.Portrait1_mc.Picture_mc.PortraitTextContainer_mc._currentframe"
            ),
            Ok(flash::avm::Value::Number(frame)) if frame >= 1.0
        ));
    }
}
