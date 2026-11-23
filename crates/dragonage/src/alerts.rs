//! The party's alerts: the entries of the notification area (`notifications.gfx`, `NotificationArea`).
//!
//! The movie reads its entries from the `Party.Alerts` list: `Party.Alerts.<n>` for each entry, with `.Type` (an
//! `ALERT_*` constant of the movie; `ALERT_APPROVAL` is 8), `.New`, `.WasUber`, `.IntegerArg` (for an approval, the
//! change) and `.ObjectID.Name` (the companion's name). It builds the text itself (`LOC_APPROVAL_INCREASED` with the
//! name, then " (+N)"), and hides an entry after `ALERT_TIMEOUT_SECONDS` (5). The engine keeps the list in the party
//! (`CCParty`); the port keeps it here and feeds it to the HUD (`hud_backend`), and an entry leaves the list once its
//! time has run out.
//!
//! The approval alert is raised by `AdjustFollowerApproval` when its third argument is nonzero (the exe's handler
//! 0x6610d0 calls 0x6298f0 only then; `genpt_approval_follower` passes 1). The routine 0x6298f0 looks for a live
//! alert of type 8 for the same companion: if there is one, the change is added to its number, and a sum of 0 removes
//! it; otherwise a new entry is made. The scripts send no floaty or talk text for an approval change (their floaties
//! are XP only), so the notification area is where the change shows.
//!
//! The sound: the notification movie plays it (`notifications.gfx` ActionScript 17340 to 17388: the `ALERT_APPROVAL`
//! branch reads `.IntegerArg` and calls `ExternalCommands.PlayGUISound` with `ST_NOTIFICATION_APPROVAL_DECREASE` (109)
//! below 0, else `ST_NOTIFICATION_APPROVAL_INCREASE` (108)). The engine does not: 0x6610d0 (the handler), 0x6311a0,
//! 0x6316f0 and 0x6298f0 (the alert) hold no sound call and no 108 or 109 (pass 603). So the port queues no sound
//! here; a first version of it did, and played the sound twice (pass 603 headless run: one alert gave a `Click`
//! play from the movie and a second from the engine).
//!
//! The area banner is a second kind of entry, in the movie's `Party.UberAlerts` list (see [`UberAlert`]).

use std::time::Duration;

use nwscript::ObjectId;

use crate::world::World;

/// The alert type of an approval change (the movie's `ALERT_APPROVAL`).
pub const ALERT_APPROVAL: i32 = 8;

/// The alert type of a new quest (the movie's `ALERT_QUEST`, text `LOC_ALERT_NEW_QUEST`).
pub const ALERT_QUEST: i32 = 1;

/// The alert type of a new codex entry (the movie's `ALERT_CODEX`, text `LOC_ALERT_NEW_CODEX`).
pub const ALERT_CODEX: i32 = 2;

/// The alert type of a level-up (the movie's `ALERT_LEVEL_UP`). The types are the movie's `ALERT_*` values (its
/// constants, read from `notifications.gfx`); when the port raises each one is a guess, see the callers.
pub const ALERT_LEVEL_UP: i32 = 4;

/// The alert type of a specialization unlock (the movie's `ALERT_SPECIALIZATION`, text
/// `LOC_ALERT_SPECIALIZATION_UNLOCKED`). The value 11 is the movie's own constant (pass 604); the integer argument
/// is the class row (`ShowSpecUnlockedNotification`'s argument), which the movie's branch is not read for.
pub const ALERT_SPECIALIZATION: i32 = 11;

/// The seconds an alert stays in the list (the movie's `ALERT_TIMEOUT_SECONDS`).
pub const ALERT_TIMEOUT: Duration = Duration::from_secs(5);

/// The backstop of an uber banner: the uber movie sends `Party.HideUberAlert` when its own timeline ends (pass 679), so
/// its length is the movie's; this only drops a banner the movie never ended. Was [`ALERT_TIMEOUT`], which cut a longer
/// banner off (pass 730).
pub const UBER_BACKSTOP: Duration = Duration::from_secs(30);

/// One entry of the notification area.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartyAlert {
    /// The movie's `ALERT_*` type.
    pub kind: i32,
    /// The entry's number: for an approval, the change it made (negative for a decrease).
    pub integer_arg: i32,
    /// The object the entry is about (the companion).
    pub object: ObjectId,
    /// The game time the entry was raised.
    pub at: Duration,
    /// For a quest alert, the plot's resref (the movie's `.QuestResRef`, which a click opens); empty otherwise.
    pub quest: String,
    /// For a quest alert, whether the flag ends the plot (the movie's `.QuestCompleted`: its text is "completed"
    /// and it plays the completion sound).
    pub quest_completed: bool,
}

/// The movie's `ALERT_WORLD_MAP` (the uber alert type of an unlocked area).
pub const ALERT_WORLD_MAP: i32 = 10;

/// One entry of the uber list (`Party.UberAlerts`): the banner the uber movie shows, with a header from its type and
/// the text the script gave (`ShowAreaUnlockedNotification`'s name). The movie plays the banner's fanfare itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UberAlert {
    /// The movie's `ALERT_*` type.
    pub kind: i32,
    /// The sub-header text (the movie's `.CustomText`).
    pub custom_text: String,
    /// The icon (the movie's `.CustomIcon`), empty for none.
    pub custom_icon: String,
    /// The game time the banner was raised.
    pub at: Duration,
}

/// The alerts raised so far that are still in the list.
#[derive(Debug, Default)]
pub struct AlertState {
    alerts: Vec<PartyAlert>,
    uber: Vec<UberAlert>,
}

impl AlertState {
    /// Drop the alerts whose time has run out at game time `now`.
    fn expire(&mut self, now: Duration) {
        self.alerts
            .retain(|alert| now.saturating_sub(alert.at) < ALERT_TIMEOUT);
        self.uber
            .retain(|alert| now.saturating_sub(alert.at) < UBER_BACKSTOP);
    }
}

impl World {
    /// Raise an alert at the current game time.
    pub fn push_party_alert(&mut self, kind: i32, integer_arg: i32, object: ObjectId) {
        let at = self.clock.now();
        self.alerts.alerts.push(PartyAlert {
            kind,
            integer_arg,
            object,
            at,
            quest: String::new(),
            quest_completed: false,
        });
    }

    /// Raise a codex alert for the entry (plot) `entry`: the movie's click on it sends `GUI.GoToCodex` with the alert's
    /// `QuestResRef`, which is how the journal opens on the new entry.
    pub fn push_codex_alert(&mut self, entry: &str, object: ObjectId) {
        self.push_party_alert(ALERT_CODEX, 0, object);
        if let Some(alert) = self.alerts.alerts.last_mut() {
            alert.quest = entry.to_string();
        }
    }

    /// Raise a quest alert for the plot `quest` at the current game time (`ALERT_QUEST`). `completed` is set when the
    /// flag that raised it ends the plot. The object is the hero, as the other flag events send it.
    pub fn push_quest_alert(&mut self, quest: &str, completed: bool, object: ObjectId) {
        let at = self.clock.now();
        self.alerts.alerts.push(PartyAlert {
            kind: ALERT_QUEST,
            integer_arg: 0,
            object,
            at,
            quest: quest.to_string(),
            quest_completed: completed,
        });
    }

    /// The alerts still in the list at the current game time, oldest first.
    pub fn party_alerts(&mut self) -> Vec<PartyAlert> {
        let now = self.clock.now();
        self.alerts.expire(now);
        self.alerts.alerts.clone()
    }

    /// Raise an uber banner at the current game time (the movie's `Party.UberAlerts` entry).
    pub fn push_uber_alert(&mut self, kind: i32, custom_text: &str, custom_icon: &str) {
        let at = self.clock.now();
        self.alerts.uber.push(UberAlert {
            kind,
            custom_text: custom_text.to_string(),
            custom_icon: custom_icon.to_string(),
            at,
        });
    }

    /// The uber banners still listed at the current game time, oldest first.
    pub fn uber_alerts(&mut self) -> Vec<UberAlert> {
        let now = self.clock.now();
        self.alerts.expire(now);
        self.alerts.uber.clone()
    }

    /// `Party.HideAlert <type>`: the notification area's element of that type was clicked or ended, and the movie asks
    /// the game to drop the entries of the type (`notifications.gfx`, `Alert.Hide` sends the element's `Type`; the
    /// exe's handler is `CCParty`'s `HideAlertMessage` handler, whose body was not read, so the whole type goes: the
    /// movie keeps one element per type). Returns how many entries went.
    pub fn hide_party_alerts(&mut self, kind: i32) -> usize {
        let before = self.alerts.alerts.len();
        self.alerts.alerts.retain(|alert| alert.kind != kind);
        before - self.alerts.alerts.len()
    }

    /// `Party.HideUberAlert`: the uber banner on display has played out (the movie's `UberNotificationArea` sends it
    /// with no argument when its banner's timeline ends, so the banner's length is the movie's own), and the game drops
    /// the oldest entry. Returns whether one went.
    pub fn hide_uber_alert(&mut self) -> bool {
        if self.alerts.uber.is_empty() {
            return false;
        }
        self.alerts.uber.remove(0);
        true
    }

    /// An approval change of `object` by `delta`, raised the way 0x6298f0 does: a live approval alert of the same
    /// companion takes the delta into its number (no second entry), and a sum of 0 removes it. A zero delta raises
    /// nothing. No sound is queued (the movie plays it, see the module header).
    pub fn raise_approval_alert(&mut self, object: ObjectId, delta: i32) {
        if delta == 0 {
            return;
        }
        let now = self.clock.now();
        self.alerts.expire(now);
        let existing = self
            .alerts
            .alerts
            .iter()
            .position(|a| a.kind == ALERT_APPROVAL && a.object == object);
        let total = match existing {
            Some(index) => self.alerts.alerts[index].integer_arg.saturating_add(delta),
            None => delta,
        };
        match existing {
            Some(index) if total == 0 => {
                self.alerts.alerts.remove(index);
            }
            Some(index) => self.alerts.alerts[index].integer_arg = total,
            None => self.push_party_alert(ALERT_APPROVAL, total, object),
        }
    }

    /// Set a companion's approval to `value` and raise the alert of the difference (a debug helper that stands for
    /// `AdjustFollowerApproval` with its notify argument set, without the band scripts; pass 696).
    pub fn set_follower_approval_noted(&mut self, object: ObjectId, value: i32) {
        let delta = value - self.follower_approval(object);
        self.set_follower_approval(object, value);
        self.raise_approval_alert(object, delta);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::test_world;

    #[test]
    fn an_alert_is_listed_for_its_time_and_then_drops() {
        let mut world = test_world();
        world.push_party_alert(ALERT_APPROVAL, 3, ObjectId(7));
        let listed = world.party_alerts();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].kind, ALERT_APPROVAL);
        assert_eq!(listed[0].integer_arg, 3);
        assert_eq!(listed[0].object, ObjectId(7));
        world.clock.advance(4.9);
        assert_eq!(world.party_alerts().len(), 1);
        world.clock.advance(0.2);
        assert!(world.party_alerts().is_empty());
    }

    #[test]
    fn an_uber_banner_outlasts_the_five_second_alert_time() {
        let mut world = test_world();
        world.push_uber_alert(ALERT_WORLD_MAP, "Lothering", "");
        world.clock.advance(10.0);
        assert_eq!(world.uber_alerts().len(), 1, "the movie ends its banner");
        world.clock.advance(21.0);
        assert!(
            world.uber_alerts().is_empty(),
            "the backstop drops one the movie never ended"
        );
    }

    /// A codex alert carries its entry's resref in `QuestResRef`, which the movie's click sends as `GUI.GoToCodex`'s argument.
    #[test]
    fn a_codex_alert_names_its_entry() {
        let mut world = test_world();
        world.push_codex_alert("cod_lore", ObjectId(7));
        let alerts = world.party_alerts();
        assert_eq!(
            (alerts[0].kind, alerts[0].quest.as_str()),
            (ALERT_CODEX, "cod_lore")
        );
    }

    #[test]
    fn the_movie_hides_an_alert_type_and_the_oldest_uber_banner() {
        let mut world = test_world();
        world.push_party_alert(ALERT_APPROVAL, 3, ObjectId(7));
        world.push_party_alert(ALERT_APPROVAL, -1, ObjectId(8));
        world.push_party_alert(ALERT_CODEX, 0, ObjectId(7));
        assert_eq!(world.hide_party_alerts(ALERT_APPROVAL), 2);
        assert_eq!(world.hide_party_alerts(ALERT_APPROVAL), 0);
        let listed = world.party_alerts();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].kind, ALERT_CODEX);
        world.push_uber_alert(ALERT_WORLD_MAP, "first", "");
        world.push_uber_alert(ALERT_WORLD_MAP, "second", "");
        assert!(world.hide_uber_alert());
        assert_eq!(world.uber_alerts()[0].custom_text, "second");
        assert!(world.hide_uber_alert());
        assert!(!world.hide_uber_alert());
    }

    #[test]
    fn a_second_approval_change_joins_the_live_entry_and_a_zero_sum_removes_it() {
        let mut world = test_world();
        let companion = ObjectId(7);
        let other = ObjectId(8);
        world.raise_approval_alert(companion, 4);
        world.clock.advance(1.0);
        world.raise_approval_alert(other, 2);
        world.raise_approval_alert(companion, -9);
        let listed = world.party_alerts();
        assert_eq!(listed.len(), 2, "the other companion keeps its own entry");
        assert_eq!((listed[0].object, listed[0].integer_arg), (companion, -5));
        assert_eq!((listed[1].object, listed[1].integer_arg), (other, 2));
        world.raise_approval_alert(companion, 5);
        let listed = world.party_alerts();
        assert_eq!(listed.len(), 1, "a sum of 0 removes the entry");
        assert_eq!(listed[0].object, other);
    }

    #[test]
    fn the_debug_approval_set_raises_the_difference() {
        let mut world = test_world();
        let companion = ObjectId(7);
        world.set_follower_approval_noted(companion, 30);
        assert_eq!(world.follower_approval(companion), 30);
        world.set_follower_approval_noted(companion, 10);
        let listed = world.party_alerts();
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].integer_arg, 10,
            "+30, then -20 joins the live entry"
        );
    }
}
