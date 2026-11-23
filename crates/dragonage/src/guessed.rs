//! Story writers the install's scripts do not contain (pass 752, all GUESSED). A flag or a door that no script of the
//! 1,872 and no dialogue writes is never reached by a player in the port, though the game's own areas, hubs and quests
//! hang on it (`gaps/checklist.md`, "World"). Each rule below names the story step that plausibly raises it, from the
//! plot's own flag names; none is read from the exe. The pins have the same kind of table in [`crate::world_map`].
//! (Before adding a flag here, look for its writer in the area's triggers: `gen00tr_talk` triggers carry
//! `TRIG_TALK_SET_PLOT` / `TRIG_TALK_SET_FLAG` in their template's variables, e.g. `bhm300tr_duncan_dropped_off` sets
//! `bhm000pt_main` 14, which no script writes.)

use crate::world::World;

/// (area, plot, flag raised when the party enters the area): flags named for arriving somewhere that nothing writes.
/// `cir000pt_main` 1 ENTERED_TOWER and `urn200pt_temple` 0 PC_AT_TEMPLE_ENTRANCE.
const AREA_WRITERS: &[(&str, &str, i32)] = &[
    ("cir200ar_tower_level_1", "cir000pt_main", 1),
    ("urn200ar_ruined_temple", "urn200pt_temple", 0),
];

/// (plot, flag that must be set, flag that must be clear or -1, tag of a placeable the template makes `Useable 0` that no
/// script makes usable). Wilhelm's cottage door: `arl100pt_activate_shale` 12 PLAYER_KNOWS_ABOUT_WILHELMS_HOUSE (and 2,
/// Murdock told the story of Wilhelm) is what sends the player to the house, whose `arl160it_circle_letter` the plot
/// reads back (`arlev_item_acquired`). The Anvil's four apparatus controls: the install's only `SetObjectInteractive(1)`
/// on them is in the spirit's damage handler (`orz540cr_spirit` 0x1318, after a team-72 hit within 5 m, flag 14 clear),
/// which needs the heads' beam, a puzzle step the port does not play (pass 571); the control's own USE (event 14) counts
/// `CREATURE_COUNTER_2` up on `orz540ip_apparatus` and signals 50009 (flag 14) at 4, so the controls are usable from the
/// spirit cut (`orz540pt_anvil_ot_void` 16, set by the cut) until the puzzle's flag 14 is set, and the apparatus' own
/// loop that clears them (50006) is ignored for that time ([`World::guessed_keeps_usable`]).
const OPENERS: &[(&str, i32, i32, &str)] = &[
    ("arl100pt_activate_shale", 12, -1, "arl100ip_door_wilhelm"),
    ("arl100pt_activate_shale", 2, -1, "arl100ip_door_wilhelm"),
    (
        "orz540pt_anvil_ot_void",
        16,
        14,
        "orz540ip_apparatus_control",
    ),
];

impl World {
    /// A flag of plot `resref` was newly set: open what [`OPENERS`] ties to it.
    pub(crate) fn run_guessed_writers(&mut self, resref: &str, flag: i32) {
        if OPENERS.iter().any(|&(plot, f, clear, _)| {
            plot.eq_ignore_ascii_case(resref) && (f == flag || clear == flag)
        }) {
            self.open_guessed_doors();
        }
    }

    /// The party entered `area`: raise [`AREA_WRITERS`]' flags for it and open the placeables whose plot step has been
    /// taken (the object exists only while its area is loaded).
    pub fn run_guessed_area_entry(&mut self, area: &str) {
        for &(a, plot, flag) in AREA_WRITERS {
            if a.eq_ignore_ascii_case(area) {
                self.set_party_plot_flag_quiet(plot, i64::from(flag), true);
            }
        }
        self.open_guessed_doors();
    }

    /// Whether an [`OPENERS`] rule holds for a placeable tagged `tag`: its flag is set and its closing flag is not.
    fn guessed_rule_holds(&mut self, tag: &str) -> bool {
        for &(plot, flag, clear, t) in OPENERS {
            if !t.eq_ignore_ascii_case(tag) || self.debug_plot_flag(plot, flag) != Some(true) {
                continue;
            }
            if clear < 0 || self.debug_plot_flag(plot, clear) != Some(true) {
                return true;
            }
        }
        false
    }

    /// Whether a script's `SetObjectInteractive(object, 0)` on a placeable must be ignored: an [`OPENERS`] rule holds
    /// for its tag (the apparatus' loop clears the controls the spirit cut has just made usable).
    pub fn guessed_keeps_usable(&mut self, id: nwscript::ObjectId) -> bool {
        let Some(tag) = self.object(id).map(|o| o.tag.clone()) else {
            return false;
        };
        self.guessed_rule_holds(&tag)
    }

    /// Make the placeables of [`OPENERS`] usable whose rule holds, and the controls whose closing flag is set unusable.
    pub fn open_guessed_doors(&mut self) {
        let mut tags: Vec<&str> = OPENERS.iter().map(|r| r.3).collect();
        tags.dedup();
        for tag in tags {
            let usable = self.guessed_rule_holds(tag);
            for id in self.objects_with_tag(tag).to_vec() {
                if let Some(object) = self.object_mut(id) {
                    if usable {
                        object.usable = true;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::plot::{Plot, PlotEntry};
    use crate::world::{object_type, Object};

    fn plot(resref: &str, guid: &str) -> PlotEntry {
        PlotEntry {
            resref: resref.into(),
            guid: guid.into(),
            ..Default::default()
        }
    }

    /// Wilhelm's door stays shut until the plot says the player knows the house, and a door that loads later is
    /// opened on the area's entry.
    #[test]
    fn wilhelms_door_opens_with_the_story_step_and_on_the_area_entry() {
        let mut world = crate::world::test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.ensure_module();
        world.script.plots.register(&Plot {
            entries: vec![plot("arl100pt_activate_shale", "SHALE")],
        });
        let door = world.insert(Object::new(object_type::PLACEABLE, "arl100ip_door_wilhelm"));
        world.object_mut(door).unwrap().usable = false;
        world.debug_set_plot_flag("arl100pt_activate_shale", 3);
        assert!(!world.object(door).unwrap().usable, "an unrelated step");
        world.debug_set_plot_flag("arl100pt_activate_shale", 12);
        assert!(world.object(door).unwrap().usable);
        // A door of a later load: shut again by the template, opened by the entry
        world.object_mut(door).unwrap().usable = false;
        world.run_guessed_area_entry("arl100ar_redcliffe_village");
        assert!(world.object(door).unwrap().usable);
    }

    /// Entering the Circle tower's first floor raises ENTERED_TOWER, another area does not.
    #[test]
    fn entering_the_tower_raises_entered_tower() {
        let mut world = crate::world::test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.ensure_module();
        world.script.plots.register(&Plot {
            entries: vec![plot("cir000pt_main", "CIR")],
        });
        world.run_guessed_area_entry("cir100ar_docks");
        assert_eq!(world.debug_plot_flag("cir000pt_main", 1), Some(false));
        world.run_guessed_area_entry("cir200ar_tower_level_1");
        assert_eq!(world.debug_plot_flag("cir000pt_main", 1), Some(true));
    }

    /// The Anvil's controls are usable from the spirit cut to the puzzle's end, and the apparatus' own clearing loop
    /// (`SetObjectInteractive(control, 0)`, event 50006) does not shut them meanwhile.
    #[test]
    fn the_apparatus_controls_stay_usable_from_the_spirit_cut_to_the_puzzles_end() {
        use crate::script::host::testing::invoke;
        use crate::script::host::DaHost;
        use nwscript::Variable;
        let mut world = crate::world::test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.ensure_module();
        world.script.plots.register(&Plot {
            entries: vec![plot("orz540pt_anvil_ot_void", "VOID")],
        });
        let control = world.insert(Object::new(
            object_type::PLACEABLE,
            "orz540ip_apparatus_control",
        ));
        world.object_mut(control).unwrap().usable = false;
        let set = |world: &mut crate::world::World, value: i32| {
            let mut h = DaHost::dao(world);
            invoke(
                &mut h,
                "SetObjectInteractive",
                vec![Variable::Object(control), Variable::Int(value)],
            );
        };
        // Before the cut the template's Useable 0 stands
        assert!(!world.object(control).unwrap().usable);
        world.debug_set_plot_flag("orz540pt_anvil_ot_void", 16);
        assert!(world.object(control).unwrap().usable);
        set(&mut world, 0);
        assert!(world.object(control).unwrap().usable, "the loop is ignored");
        // The puzzle's end (flag 14): the script's clearing works again
        world.debug_set_plot_flag("orz540pt_anvil_ot_void", 14);
        set(&mut world, 0);
        assert!(!world.object(control).unwrap().usable);
    }
}
