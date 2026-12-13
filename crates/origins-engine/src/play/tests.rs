//! Tests of the script ops and the camp travel.

use glam::Vec3;
use winit::keyboard::KeyCode;

use super::ops::{nearest_in_reach, nearest_point, parse_script, until_step, Op, Until, UntilStep};
use super::{Loco, BLEND_SECONDS};
use nwscript::ObjectId;

#[test]
fn movement_presentation_blends_fixed_steps_and_snaps_at_script_placements() {
    use super::MovementSample;
    let sample = |x| MovementSample {
        position: [x, 0.0, 0.0],
        orientation: glam::Quat::IDENTITY.to_array(),
    };
    let loco = Loco { step: Some((sample(1.0), sample(1.2))), ..Default::default() };
    assert_eq!(loco.present(sample(1.2), 0.0).position, sample(1.0).position);
    assert_eq!(loco.present(sample(1.2), 0.5).position, sample(1.1).position);
    assert_eq!(loco.present(sample(1.2), 1.0).position, sample(1.2).position);
    assert_eq!(loco.present(sample(1.4), 0.5).position, sample(1.4).position);
    assert_eq!(sample(0.0).between(sample(3.0), 0.5).position, sample(3.0).position);
}

#[test]
#[ignore = "needs DAO_PATH and a GPU adapter"]
fn a_scene_change_discards_the_previous_draw_indices() {
    let (mut play, before) = crate::frontend::tests::area_for_test("bdn200ar_ruined_taig");
    let old_draw = before.draws.len() - 1;
    play.hover_shown = Some(0);
    play.target_shown = Some(play.hero);
    play.hover_draws.push(old_draw);
    play.target_draws.push(old_draw);
    play.shimmer_draws.push(old_draw);
    play.aim_draw = Some(old_draw);

    play.switch_area("bdn300ar_orzammar_prison", "bdn300wp_prison_pc");

    let after = play.pending_scene.as_ref().expect("the prison scene");
    assert!(old_draw >= after.draws.len());
    assert!(play.hover_shown.is_none() && play.target_shown.is_none());
    assert!(play.hover_draws.is_empty());
    assert!(play.target_draws.is_empty());
    assert!(play.shimmer_draws.is_empty());
    assert!(play.aim_draw.is_none_or(|draw| draw < after.draws.len()));
}

#[test]
#[ignore = "needs DAO_PATH and a GPU adapter"]
fn shift_updates_the_active_steering_order_and_release_preserves_a_new_order() {
    use dragonage::abilities::AbilityUse;
    use dragonage::actions::{new_command, Body, CommandType};

    use std::rc::Rc;

    let (mut play, _) = crate::frontend::tests::area_for_test("bhm600ar_fade_harrowing");
    play.cutscene = None;
    play.world.end_cutscene();
    let hero = play.lead();
    play.world.clear_commands(hero, true);
    play.run_default = false;
    play.keys.insert(KeyCode::KeyW);
    play.steer();
    let walking = play.world.current_command(hero).expect("a steering order");
    assert!(matches!(walking.borrow().body, Body::Walk { fast: false, .. }));

    play.keys.insert(KeyCode::ShiftLeft);
    play.steer();
    let running = play.world.current_command(hero).unwrap();
    assert!(Rc::ptr_eq(&walking, &running));
    assert!(matches!(running.borrow().body, Body::Walk { fast: true, .. }));

    play.keys.remove(&KeyCode::ShiftLeft);
    play.steer();
    assert!(matches!(running.borrow().body, Body::Walk { fast: false, .. }));

    let spell = new_command(
        CommandType::UseAbility,
        Body::Ability(AbilityUse {
            ability: 200254,
            target: hero,
            location: None,
        }),
    );
    play.world.add_command(hero, &spell, true, true, None);
    play.keys.remove(&KeyCode::KeyW);
    play.steer();
    assert!(Rc::ptr_eq(&spell, &play.world.current_command(hero).unwrap()));
}

#[test]
#[ignore = "needs DAO_PATH and a GPU adapter"]
fn paused_steering_does_not_issue_orders_and_the_menu_owns_the_cursor() {
    use viewer::camera::Camera;

    let (mut play, _) = crate::frontend::tests::area_for_test("bhm600ar_fade_harrowing");
    play.cutscene = None;
    play.world.end_cutscene();
    let hero = play.lead();
    play.world.clear_commands(hero, true);
    let camera = Camera::orbit(Vec3::ZERO, 0.0, 20.0, 3.0, 100.0);

    play.key(KeyCode::Space, true);
    play.key(KeyCode::Space, false);
    assert!(play.user_paused());
    play.key(KeyCode::KeyW, true);
    play.steer();
    assert!(play.world.current_command(hero).is_none());

    play.key(KeyCode::Space, true);
    play.key(KeyCode::Space, false);
    assert!(!play.user_paused());
    play.steer();
    assert!(play.world.current_command(hero).is_some());
    play.key(KeyCode::KeyW, false);
    play.steer();

    play.cursor = Some((100.0, 100.0));
    play.script_target = Some(super::input::ScriptTarget {
        mask: 1,
        radius: 1.0,
        event: dragonage::events::EventType(1),
        recipient: hero,
        script: String::new(),
    });
    play.game_screens().unwrap().escape();
    assert!(play.world_hover_blocked());
    assert_eq!(play.pointer_name(&camera, (1024, 768)), "standard");
}

/// `play attack TAG` on a tag several creatures share (the thugs): the nearest living one to the hero is the target. The
/// caller drops the dead and the non-hostile first; the pick takes the nearest of what is left.
#[test]
fn the_nearest_of_several_creatures_with_one_tag_is_the_attack_target() {
    let (near, mid, far) = (ObjectId(10), ObjectId(11), ObjectId(12));
    let me = (100.0, -100.0);
    // Listed far first, as the tracked list holds them: the first in the list is not the nearest
    let points = [
        (far, 150.0, -100.0),
        (mid, 110.0, -100.0),
        (near, 101.0, -99.0),
    ];
    assert_eq!(nearest_point(points, me), Some(near));
    assert_eq!(nearest_point(points[..2].iter().copied(), me), Some(mid));
    assert_eq!(nearest_point(std::iter::empty(), me), None);
    // A tie keeps the first of the equal distances
    let tie = [(far, 103.0, -100.0), (mid, 97.0, -100.0)];
    assert_eq!(nearest_point(tie, me), Some(far));
}

/// The scripted attack chain after a kill takes the next hostile only within reach: with a near one (4 m) and a far
/// one (60 m), the near one is the next target while it lives, and once it dies the far one is not chased (the chain
/// ends), so the hero is not walked across the map under the fire of the ones he left (round 98).
#[test]
fn after_a_kill_the_chain_takes_only_a_hostile_in_reach() {
    let (near, far) = (ObjectId(20), ObjectId(21));
    let me = (0.0, 0.0);
    let reach = Some(10.0);
    let living = [(near, 4.0, 0.0), (far, 60.0, 0.0)];
    assert_eq!(nearest_in_reach(living, me, reach), Some(near));
    // The near one dies: only the far one is left, and it is out of reach
    assert_eq!(nearest_in_reach([(far, 60.0, 0.0)], me, reach), None);
    // Without a reach (the first order's pick) the far one is still the target
    assert_eq!(nearest_in_reach([(far, 60.0, 0.0)], me, None), Some(far));
    // A creature exactly at the reach counts
    assert_eq!(nearest_in_reach([(near, 10.0, 0.0)], me, reach), Some(near));
}

/// `play attack TAG R` takes a reach after the tag: only a creature within R metres of the hero is the target (the
/// order the probe of round 99 needed, after a far one was picked by the plain `attack TAG`).
#[test]
fn an_attack_order_takes_an_optional_reach_after_its_tag() {
    let ops =
        parse_script("attack cir320cr_hurlock_2 15; attack hurlock_emissary_def").expect("parses");
    assert_eq!(
        ops[0].1,
        Op::Attack("cir320cr_hurlock_2".into(), Some(15.0))
    );
    assert_eq!(ops[1].1, Op::Attack("hurlock_emissary_def".into(), None));
}

/// `play state TAG N [X,Y]` takes a position after the state: two placeables can share a tag (the Burning Tower's
/// two golem doors, tag `cir000ip_fade_golem_door`), and the position names the one to set (round 111).
#[test]
fn a_state_order_takes_an_optional_position_after_the_state() {
    let ops = parse_script(
        "state cir000ip_fade_golem_door 2 24.8,160.75; state cir000ip_fade_golem_door 2",
    )
    .expect("parses");
    assert_eq!(
        ops[0].1,
        Op::SetState("cir000ip_fade_golem_door".into(), 2, Some((24.8, 160.75)))
    );
    assert_eq!(
        ops[1].1,
        Op::SetState("cir000ip_fade_golem_door".into(), 2, None)
    );
}

/// `play ability ID [TAG]`: the ability id parses, the tag (the target) is optional, and a bad id is an error.
#[test]
fn an_ability_order_takes_an_id_and_an_optional_target_tag() {
    let ops =
        parse_script("ability 100075 cir330cr_mage_teacher_2; ability 100076").expect("parses");
    assert_eq!(
        ops[0].1,
        Op::Ability(100075, Some("cir330cr_mage_teacher_2".into()))
    );
    assert_eq!(ops[1].1, Op::Ability(100076, None));
    assert!(parse_script("ability spirit").is_err());
}

/// HARNESS ONLY `play gui open NAME`, `gui send [movie:] NAME ARGS` and `gui close`: the message names the screen it goes to
/// when it has a `movie:` word, and a bare `gui` is an error.
#[test]
fn the_gui_ops_open_a_screen_and_send_it_a_message() {
    let ops = parse_script(
        "gui open Journal; gui send journal: Journal.SetActiveQuest den200pt_mia; gui send GUI.GoToQuest a 1; gui close",
    )
    .expect("parses");
    assert_eq!(ops[0].1, Op::GuiOpen("Journal".into()));
    assert_eq!(
        ops[1].1,
        Op::GuiSend(
            Some("journal".into()),
            "Journal.SetActiveQuest".into(),
            vec!["den200pt_mia".into()]
        )
    );
    assert_eq!(
        ops[2].1,
        Op::GuiSend(None, "GUI.GoToQuest".into(), vec!["a".into(), "1".into()])
    );
    assert_eq!(ops[3].1, Op::GuiClose);
    assert!(parse_script("gui").is_err());
}

/// `play unlearn ID` takes an ability id (a skill rank, to see a skill-gated reply close); a bad id is an error.
#[test]
fn an_unlearn_takes_an_ability_id() {
    let ops = parse_script("unlearn 100013").expect("parses");
    assert_eq!(ops[0].1, Op::Unlearn(100013));
    assert!(parse_script("unlearn persuade").is_err());
}

/// `play skill ID` spends a skill point on an ability id; `play craft RECIPE [CRAFTER]` takes a recipe (a table id or a
/// product resref) and optionally a crafter's tag. A missing or bad argument is an error.
#[test]
fn a_skill_takes_an_id_and_a_craft_a_recipe() {
    let ops = parse_script("skill 100061; craft gen_im_qck_health_101; craft 7 alistair")
        .expect("parses");
    assert_eq!(ops[0].1, Op::Skill(100061));
    assert_eq!(
        ops[1].1,
        Op::Craft("gen_im_qck_health_101".to_string(), None)
    );
    assert_eq!(
        ops[2].1,
        Op::Craft("7".to_string(), Some("alistair".to_string()))
    );
    assert!(parse_script("skill herbalism").is_err());
    assert!(parse_script("craft").is_err());
}

/// `play setlocal TAG NAME N` sets an int local on the objects with that tag (pass 785).
#[test]
fn a_setlocal_takes_a_tag_a_name_and_a_number() {
    let ops =
        parse_script("setlocal orz540cr_spirit_app_head_1 CREATURE_COUNTER_2 0").expect("parses");
    assert_eq!(
        ops[0].1,
        Op::ObjectInt(
            "orz540cr_spirit_app_head_1".into(),
            "CREATURE_COUNTER_2".into(),
            0
        )
    );
    assert!(parse_script("setlocal a b").is_err());
    assert!(parse_script("setlocal a b c").is_err());
}

/// `play modint NAME N` sets a module int local.
#[test]
fn a_modint_takes_a_name_and_a_number() {
    let ops = parse_script("modint ALISTAIR_FRIEND_TRACK 0").expect("parses");
    assert_eq!(ops[0].1, Op::ModuleInt("ALISTAIR_FRIEND_TRACK".into(), 0));
    assert!(parse_script("modint ALISTAIR_FRIEND_TRACK").is_err());
    assert!(parse_script("modint X one").is_err());
}

/// `play unhear N` forgets a once-only line by its text strref.
#[test]
fn an_unhear_takes_a_string_ref() {
    let ops = parse_script("unhear 142444").expect("parses");
    assert_eq!(ops[0].1, Op::Unhear(142444));
    assert!(parse_script("unhear line").is_err());
}

/// `play gender N` flips the hero's gender.
#[test]
fn a_gender_takes_one_number() {
    let ops = parse_script("gender 1").expect("parses");
    assert_eq!(ops[0].1, Op::Gender(1));
    assert!(parse_script("gender male").is_err());
}

/// `play shake ROW` starts a `screenshake` row, the way a critical hit starts row 2.
#[test]
fn a_shake_takes_a_screenshake_row() {
    let ops = parse_script("shake 2").expect("parses");
    assert_eq!(ops[0].1, Op::Shake(2));
    assert!(parse_script("shake").is_err());
    assert!(parse_script("shake hard").is_err());
}

/// `play plotclear RESREF N` clears a plot flag.
#[test]
fn a_plotclear_takes_a_plot_and_a_flag() {
    let ops = parse_script("plotclear genpt_app_alistair 21").expect("parses");
    assert_eq!(ops[0].1, Op::PlotClear("genpt_app_alistair".into(), 21));
    assert!(parse_script("plotclear genpt_app_alistair").is_err());
}

/// `play ability ID x,y`: a ground cast at the point (x, y), not a creature tagged `x,y`; a tag is still a tag.
#[test]
fn an_ability_order_with_a_point_is_a_ground_cast() {
    let ops = parse_script("ability 10601 3.5,-2; ability 10601 cir330cr_mage_teacher_2")
        .expect("parses");
    assert_eq!(ops[0].1, Op::AbilityAt(10601, [3.5, -2.0]));
    assert_eq!(
        ops[1].1,
        Op::Ability(10601, Some("cir330cr_mage_teacher_2".into()))
    );
}

/// A creature walking 2.5 m a second in world steps of 1/30 s, drawn at 60 Hz (so every other frame
/// moves it), reads as moving on every frame, and its blend reaches the walk and stays there.
#[test]
fn a_walker_reads_as_moving_when_the_world_steps_slower_than_the_frames() {
    let (dt, step_metres) = (1.0 / 60.0, 2.5 / 30.0);
    let mut loco = Loco::default();
    let mut blend = 0.0f32;
    let mut now = 0.0f32;
    for frame in 0..120u32 {
        now += dt;
        // The world has stepped once per two frames by this one
        let steps = frame.div_ceil(2) as f32;
        let (_, moving) = loco.observe(Vec3::new(steps * step_metres, 0.0, 0.0), now);
        let target = if moving { 1.0 } else { 0.0 };
        blend += (target - blend).clamp(-dt / BLEND_SECONDS, dt / BLEND_SECONDS);
        if frame >= 2 {
            assert!(moving, "frame {frame} reads as standing");
        }
        if frame >= 30 {
            assert!(blend > 0.99, "frame {frame} blend {blend}");
        }
    }
    // The last world step (the 60th) is at frame 119
    assert!(
        (loco.travelled - 60.0 * step_metres).abs() < 1e-3,
        "{}",
        loco.travelled
    );
    // Standing still from the last move, the creature stops reading as moving after the grace
    let (last_move, at_stop) = (now, loco.last.unwrap());
    for _ in 0..30 {
        now += dt;
        let (moved, moving) = loco.observe(at_stop, now);
        assert_eq!(moved, 0.0);
        let since = now - last_move;
        if since > 0.1 + 1e-3 {
            assert!(!moving, "still {since} s after the last move");
        } else if since < 0.1 - 1e-3 {
            assert!(moving, "moving {since} s after the last move");
        }
    }
}

#[test]
fn script_ops_take_frames_as_written() {
    let ops = parse_script("wait 10; click 400,30; key W:30; hover 1,2").unwrap();
    assert_eq!(
        ops,
        vec![
            (10, Op::Click(400.0, 30.0)),
            (10, Op::Key(KeyCode::KeyW, true)),
            (40, Op::Key(KeyCode::KeyW, false)),
            (40, Op::Hover(1.0, 2.0)),
        ]
    );
    assert_eq!(
        parse_script("key 2:1").unwrap(),
        vec![
            (0, Op::Key(KeyCode::Digit2, true)),
            (1, Op::Key(KeyCode::Digit2, false))
        ]
    );
    assert!(parse_script("jump 3").is_err());
    assert!(parse_script("key Q:3").is_err());
    assert!(parse_script("click 3").is_err());
}

#[test]
fn auto_is_set_not_toggled() {
    // A script turns auto on again after a load; auto survives the load, so a toggle would turn it off
    assert_eq!(
        parse_script("auto; auto; auto off").unwrap(),
        vec![
            (0, Op::Auto(true)),
            (0, Op::Auto(true)),
            (0, Op::Auto(false))
        ]
    );
}

/// The hostiles of the candidate list as autofight sees them: full health, so a flank picks by the order given.
fn as_foes(candidates: &[(ObjectId, f32, f32)]) -> Vec<super::combat::Foe> {
    candidates
        .iter()
        .map(|&(id, x, y)| super::combat::Foe {
            id,
            at: (x, y),
            fraction: 1.0,
            ranged: false,
            threat: false,
        })
        .collect()
}

/// `play autofight R` (HARNESS ONLY, not a game action): the reach parses, `off` turns it off, and a bad reach is an
/// error. The pick takes only an idle hero's nearest hostile in combat within reach.
#[test]
fn autofight_is_a_harness_op_with_a_reach_and_a_pick() {
    assert_eq!(
        parse_script("autofight 15; autofight off").unwrap(),
        vec![(0, Op::Autofight(Some(15.0))), (0, Op::Autofight(None))]
    );
    assert!(parse_script("autofight far").is_err());

    let near = ObjectId(10);
    let far = ObjectId(11);
    let out = ObjectId(12);
    let candidates = vec![(far, 9.0, 0.0), (near, 3.0, 0.0), (out, 40.0, 0.0)];
    // A busy hero takes no order
    assert_eq!(
        super::combat::autofight_target(
            false,
            15.0,
            (0.0, 0.0),
            &as_foes(&candidates),
            None,
            None,
            Default::default()
        ),
        None
    );
    // An idle hero takes the nearest within reach, not the out-of-reach one
    assert_eq!(
        super::combat::autofight_target(
            true,
            15.0,
            (0.0, 0.0),
            &as_foes(&candidates),
            None,
            None,
            Default::default()
        ),
        Some(near)
    );
    assert_eq!(
        super::combat::autofight_target(
            true,
            2.0,
            (0.0, 0.0),
            &as_foes(&candidates),
            None,
            None,
            Default::default()
        ),
        None
    );
    // The target he is attacking is kept while it is in reach, even when a nearer one is there
    assert_eq!(
        super::combat::autofight_target(
            true,
            15.0,
            (0.0, 0.0),
            &as_foes(&candidates),
            Some(far),
            None,
            Default::default()
        ),
        Some(far)
    );
    // A kept target out of reach (or gone) gives way to the nearest in reach
    assert_eq!(
        super::combat::autofight_target(
            true,
            15.0,
            (0.0, 0.0),
            &as_foes(&candidates),
            Some(out),
            None,
            Default::default()
        ),
        Some(near)
    );
    assert_eq!(
        super::combat::autofight_target(
            true,
            15.0,
            (0.0, 0.0),
            &as_foes(&candidates),
            Some(ObjectId(99)),
            None,
            Default::default()
        ),
        Some(near)
    );
}

/// HARNESS ONLY: the walk interruption is the `may_order` of a scripted walk (see `auto_fight`): the same pick, so a
/// walking hero attacks the hostile in reach and leaves the far one, while a busy hero's attack is not pre-empted.
#[test]
fn a_walking_hero_takes_an_order_for_a_hostile_in_reach() {
    let near = ObjectId(10);
    let far = ObjectId(11);
    let candidates = vec![(near, 4.0, 0.0), (far, 30.0, 0.0)];
    assert_eq!(
        super::combat::autofight_target(
            true,
            8.0,
            (0.0, 0.0),
            &as_foes(&candidates),
            None,
            None,
            Default::default()
        ),
        Some(near)
    );
    assert_eq!(
        super::combat::autofight_target(
            true,
            2.0,
            (0.0, 0.0),
            &as_foes(&candidates),
            None,
            None,
            Default::default()
        ),
        None
    );
}

/// HARNESS ONLY: an Attack is stale when its target is gone, or when it has made no impact for the stall time; a
/// fresh one (a walk under way, a target still in play) is not, so autofight does not reissue it every frame.
#[test]
fn a_stale_attack_counts_as_idle_for_autofight() {
    use super::combat::attack_is_stale;
    use std::time::Duration;

    assert!(attack_is_stale(true, Duration::ZERO), "a gone target");
    assert!(
        !attack_is_stale(false, Duration::from_secs(1)),
        "a fresh attack"
    );
    assert!(!attack_is_stale(false, Duration::from_millis(7_900)));
    assert!(
        attack_is_stale(false, Duration::from_secs(8)),
        "no impact for the stall time"
    );
}

/// The camp ops: `camp enter` and `camp leave`, and nothing else.
#[test]
fn camp_ops_enter_and_leave_the_camp() {
    assert_eq!(
        parse_script("camp enter; wait 5; camp leave").unwrap(),
        vec![(0, Op::Camp(true)), (5, Op::Camp(false))]
    );
    assert!(parse_script("camp").is_err());
    assert!(parse_script("camp outside").is_err());
}

#[test]
#[ignore = "needs DAO_PATH and a GPU adapter"]
fn voiced_dialogue_reveals_its_replies_on_completion_or_escape() {
    use flash::avm::HostValue;
    use std::sync::Arc;

    let (mut play, _) = crate::frontend::tests::area_for_test("arl100ar_redcliffe_village");
    play.world.end_cutscene();
    play.world.take_conversations();
    play.world.take_sound_requests();
    let (audio, _commands) = crate::audio::AppAudio::offline(
        play.rm.clone(),
        Arc::new(play.names.clone()),
        crate::audio::BusGains::default(),
    );
    play.audio = Some(audio);
    let npc = play.world.object_with_tag_in_play("arl100cr_despmerch").unwrap();
    play.start_talk(npc, "arl100cr_despmerch", [play.hero, npc], false);
    let line = play.talk.as_ref().unwrap().line;
    for skip in [false, true] {
        assert!(play.dialogue_line_in_progress(), "the merchant's current line has voice");
        let held = play.talk.as_ref().unwrap().held_expression.as_ref().unwrap();
        let speaker = held.object;
        assert!(play.world.speaking_line(speaker).is_some());
        let requests = play.world.take_sound_requests();
        let audio = play.audio.as_mut().unwrap();
        audio.apply(requests, &play.world);
        assert!(audio.line_voice_playing());
        play.dialogue_frame(0.017);
        let screens = &play.dialogue.as_ref().unwrap().screens;
        assert_eq!(screens.top_value("Conversation.ResponsesReady"), HostValue::Boolean(false));
        assert_eq!(screens.top_value("Conversation.Responses.0.Text"), HostValue::Null);
        assert!(play.visible_reply_strrefs().is_empty());
        play.key(KeyCode::Digit1, true);
        play.key(KeyCode::Digit1, false);
        play.dialogue_button((0.0, 0.0), true);
        play.dialogue_button((0.0, 0.0), false);
        play.response_from_screen(0);
        assert!(play.choices.is_empty());
        assert_eq!(play.talk.as_ref().unwrap().line, line);

        if skip {
            assert!(play.key(KeyCode::Escape, true));
        } else {
            play.audio.as_mut().unwrap().advance_line_voice(300.0);
            play.line_voice_finished();
        }
        assert!(!play.audio.as_ref().unwrap().line_voice_playing());
        assert!(play.world.speaking_line(speaker).is_none());
        assert!(!play.visible_reply_strrefs().is_empty());
        assert_eq!(play.talk.as_ref().unwrap().line, line);
        let screens = &mut play.dialogue.as_mut().unwrap().screens;
        assert_eq!(screens.top_value("Conversation.ResponsesReady"), HostValue::Boolean(true));
        assert!(matches!(
            screens.top_value("Conversation.Responses.0.Text"),
            HostValue::String(text) if !text.is_empty()
        ));
        let player = screens.top().unwrap();
        let response_drawn = player.draw_list().iter().any(|item| {
            let flash::movie::Content::Text(text) = &item.content else {
                return false;
            };
            let opacity = f32::from(text.color[3]) / 255.0 * item.color.mul[3] + item.color.add[3];
            text.text.contains("trying to rob you")
                && opacity > 0.5
                && (0.0..player.stage_size().1 as f32).contains(&item.transform.ty)
        });
        assert!(response_drawn, "stage {:?} drawn text {:?} clip {:?}",
            player.stage_size(),
            player.draw_list().iter().filter_map(|item| {
                let flash::movie::Content::Text(text) = &item.content else { return None };
                Some((text.text.clone(), item.transform.ty, text.color, item.color))
            }).collect::<Vec<_>>(),
            screens.dump_top("ButtonContainer_mc"),
        );
        let player = screens.top().unwrap();
        assert!(
            player.draw_list().iter().any(|item| item.transform.ty >= 0.0
                && player.text(item.clip).is_some_and(|text| text.contains("trying to steal"))),
            "{:?}",
            screens.dump_top("MainTextContainer_mc")
        );
        if !skip {
            play.say_current();
        }
    }
}

#[test]
#[ignore = "needs DAO_PATH and a GPU adapter"]
fn a_script_autosave_serializes_a_just_dispatched_ambient_line() {
    use aurora::gff4_write::Value;
    use dragonage::script::host::DaHost;
    use nwscript::{FunctionContext, Host, Variable, VariableContainer};

    let (mut play, _) = crate::frontend::tests::area_for_test("arl100ar_redcliffe_village");
    play.world.end_cutscene();
    play.world.take_conversations();
    play.pending_talks.clear();
    play.take_autosave();
    let hero = play.hero;
    let actor = play
        .world
        .object_with_tag_in_play("arl100cr_doomsayer")
        .expect("the area has its Doomsayer");
    let hero_pos = play.world.object(hero).unwrap().position;
    play.world.object_mut(actor).unwrap().position = hero_pos;
    let resref = "arl100cr_gravedigger";
    for (routine, params) in [
        (
            440, // BeginConversation
            vec![
                Variable::Object(hero),
                Variable::Object(actor),
                Variable::String(resref.to_string()),
            ],
        ),
        (513, Vec::new()), // DoAutoSave
    ] {
        let mut env = VariableContainer::default();
        let mut ctx = FunctionContext {
            params_specified: params.len(),
            params,
            ret: Variable::Void,
            caller: hero,
            triggerer: hero,
            env: &mut env,
        };
        DaHost::dao(&mut play.world).call(routine, &mut ctx).unwrap();
    }
    assert!(!play.take_autosave(), "the script request has not reached the UI");
    let request = play.world.take_conversations().pop().expect("queued talk");
    play.pending_talks.push(
        request.listener,
        request.resref,
        [request.speaker, request.listener],
        false,
    );
    assert!(!play.take_autosave(), "the talk is waiting in the UI queue");
    let (npc, resref, parties, slideshow) = play.pending_talks.next_if_free(false).unwrap();
    play.start_talk(npc, &resref, parties, slideshow);
    assert_eq!(play.ambient_talks.len(), 1);
    assert!(play.take_autosave(), "a running bark can be saved");
    assert!(!play.take_autosave(), "the request is consumed exactly once");

    let (root, _) = play.save_tree().unwrap();
    let Some(Value::Struct(campaign)) = root.get(16000) else {
        panic!("save is missing its campaign");
    };
    let Some(Value::List(_, rows)) = campaign.get(16530) else {
        panic!("save is missing its ambient dialogue list");
    };
    assert!(rows.iter().any(|row| {
        matches!(row, Value::Struct(dialogue) if dialogue.get(16533) ==
            Some(&Value::String(format!("{resref}.dlg"))))
    }));
}

/// Seeded: a conversation begun while a talk runs waits for it, and the waiting ones start in
/// order (the Prelude's cook talk came while Gilmore's ran, and was dropped before).
#[test]
fn a_conversation_that_comes_during_a_talk_waits_for_it() {
    use super::frame::TalkQueue;
    use nwscript::ObjectId;

    let mut queue = TalkQueue::default();
    queue.push(
        ObjectId(179),
        "bhn100cr_gilmore".to_string(),
        [ObjectId(1), ObjectId(179)],
        false,
    );
    queue.push(
        ObjectId(114),
        "bhn100cr_cook".to_string(),
        [ObjectId(1), ObjectId(114)],
        false,
    );
    assert_eq!(
        queue.next_if_free(true),
        None,
        "nothing starts over a running talk"
    );
    assert_eq!(
        queue.next_if_free(false),
        Some((
            ObjectId(179),
            "bhn100cr_gilmore".to_string(),
            [ObjectId(1), ObjectId(179)],
            false
        )),
        "the first request starts when the talk is free"
    );
    assert_eq!(
        queue.next_if_free(true),
        None,
        "the second waits for the first"
    );
    assert_eq!(
        queue.next_if_free(false),
        Some((
            ObjectId(114),
            "bhn100cr_cook".to_string(),
            [ObjectId(1), ObjectId(114)],
            false
        ))
    );
    assert_eq!(queue.next_if_free(false), None);
    // A BeginSlideshow waits in the same line, and it is told apart by its flag
    queue.push(
        ObjectId(1),
        "cutscene_slideshow.dlg".to_string(),
        [ObjectId(1), ObjectId(1)],
        true,
    );
    assert_eq!(
        queue.next_if_free(false).map(|r| r.3),
        Some(true),
        "a slideshow starts as a slideshow"
    );
    queue.push(
        ObjectId(5),
        "x".to_string(),
        [ObjectId(1), ObjectId(5)],
        false,
    );
    queue.clear();
    assert_eq!(queue.next_if_free(false), None, "an area change drops them");
}

/// Seeded: a door lets the way through in `Open` or `Open_<n>` (the scene's `Open_2`) and when broken, `Dead` or
/// `Dead_<n>` (the golem's bash), and in no other state.
#[test]
fn the_open_labels_of_a_door_are_open() {
    use crate::anim_events::is_open_label;
    assert!(is_open_label("Open"));
    assert!(is_open_label("open"));
    assert!(is_open_label("Open_2"));
    assert!(!is_open_label("Closed_Locked"));
    assert!(is_open_label("Dead_2"));
    assert!(is_open_label("Dead"));
    assert!(!is_open_label("Deadbolt"));
    assert!(!is_open_label("Open_"));
    assert!(!is_open_label("Opened"));
}

/// Real data: the Howe door (`bhn200ip_dr_lg_pt_02`, appearance 7) is open in state 2 and in state 4
/// (`Open_2`), which the scene's script sets, and closed in 1 (locked).
#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn the_howe_door_is_open_in_its_open_2_state_on_real_data() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("DAO_PATH"));
    let rm = aurora::dao::index_dao(&game).expect("index");
    let set = crate::anim_events::placeable_set(&rm, 7).expect("the door's animation set");
    assert!(set.is_door());
    assert!(set.is_open_door(2), "Open");
    assert!(set.is_open_door(4), "Open_2");
    assert!(!set.is_open_door(1), "Closed_Locked");
}

#[test]
fn plot_op_sets_a_flag_of_a_named_plot() {
    assert_eq!(
        parse_script("plot bhn100pt_dairren 5").unwrap(),
        vec![(0, Op::PlotBit("bhn100pt_dairren".into(), 5))]
    );
    assert!(parse_script("plot bhn100pt_dairren").is_err());
    assert!(parse_script("plot bhn100pt_dairren five").is_err());
}

/// Real data (diagnostic): the root motion of the walk and run clips, to compare their speed with
/// the appearance row's `Anim_WalkSpeed` and `Anim_RunSpeed`. Prints the root bone's travel.
/// The combat stance blends over the idle in `BLEND_SECONDS` when a fight starts, and out again when it ends, a
/// step at a time, so the idle is not swapped for the stance in one frame (pass 213).
#[test]
fn the_combat_stance_blends_in_and_out_over_the_blend_time() {
    use super::anim::approach;
    let step = 0.05 / BLEND_SECONDS;
    // One 50 ms frame moves a quarter of the way; four frames reach the stance
    assert!((approach(0.0, 1.0, step) - 0.25).abs() < 1e-5);
    let mut weight = 0.0;
    for _ in 0..4 {
        weight = approach(weight, 1.0, step);
    }
    assert!((weight - 1.0).abs() < 1e-5, "{weight}");
    // And out again, never below zero
    for _ in 0..10 {
        weight = approach(weight, 0.0, step);
    }
    assert_eq!(weight, 0.0);
}

#[test]
#[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
fn walk_clip_root_motion_on_real_data() {
    let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
    let rm = aurora::dao::index_dao(&game).expect("index the install");
    for name in [
        "mh_m.mov_wf",
        "mh_m.mov_rf",
        "fh_m.mov_wf",
        "fh_m.mov_rf_fem",
    ] {
        let clip = viewer::assets::load_anim(&rm, name).expect("clip");
        let names: Vec<&str> = clip.tracks.iter().map(|t| t.bone.as_str()).collect();
        eprintln!("{name}: duration {:.3} tracks {:?}", clip.duration, names);
        for root in ["GOD", "Root", "root", "Bip01", "Pelvis", "Hip"] {
            if let Some(track) = clip.track(root) {
                let first = track.positions.first().map(|p| p.1);
                let last = track.positions.last().map(|p| p.1);
                eprintln!(
                    "  {root}: positions {} first {first:?} last {last:?}",
                    track.positions.len()
                );
            }
        }
    }
}

/// `ORIGINS_CAM=behind,pitch,distance,height,yaw_offset,fov` (a harness option for matching a reference screenshot):
/// the numbers after the pitch and distance are the extras; the defaults leave the follow camera as it is.
#[test]
fn the_camera_extras_follow_the_distance() {
    use super::{camera_extras_of, CameraExtras};
    let plain = CameraExtras {
        height: None,
        yaw_offset: 0.0,
        fov: None,
    };
    assert_eq!(camera_extras_of(""), plain);
    assert_eq!(camera_extras_of("behind,18,6.5"), plain);
    assert_eq!(
        camera_extras_of("behind,18,6.5,1.7,-10,60"),
        CameraExtras {
            height: Some(1.7),
            yaw_offset: -10.0,
            fov: Some(60.0)
        }
    );
    // With an explicit heading the extras start one number later
    assert_eq!(camera_extras_of("35,18,6.5,1.5").height, Some(1.5));
}

/// A loaded save's open door (state 2) is posed open at once; a placeable in its blueprint's state, or with no state of the
/// world's own, is left as built (pass 242).
#[test]
fn a_creature_dead_on_load_holds_its_death_loop_not_its_idle() {
    use super::anim::dead_on_load_acting;
    use render::anim_dragonage::{AnimData, TrackIndex};
    use std::sync::Arc;
    let clip = |name: &str, duration: f32| {
        Arc::new(AnimData {
            additive: false,
            ignore_scale: false,
            name: name.into(),
            duration,
            skipped: Vec::new(),
            index: TrackIndex::default(),
            tracks: Vec::new(),
        })
    };
    // With a loop: the die is over, and the pose is the loop's (time 0 of it), as after a death in play.
    let acting = dead_on_load_acting(10.0, clip("die", 1.5), Some(clip("dieloop", 2.0)));
    let (posed, time, _) = acting.at(10.0).expect("the death is held");
    assert_eq!(posed.name, "dieloop");
    assert_eq!(time, 0.0);
    // Without a loop: the die's last frame is held, not the first.
    let acting = dead_on_load_acting(10.0, clip("die", 1.5), None);
    let (posed, time, _) = acting.at(60.0).expect("the death is held");
    assert_eq!(posed.name, "die");
    assert_eq!(time, 1.5);
}

#[test]
fn a_placeable_in_another_state_than_built_is_posed_in_it() {
    use super::anim::state_to_pose;
    assert_eq!(state_to_pose(0, Some(2)), Some(2));
    assert_eq!(state_to_pose(2, Some(0)), Some(0));
    assert_eq!(state_to_pose(2, Some(2)), None);
    assert_eq!(state_to_pose(0, None), None);
}

/// `play calm [FRAMES]` and `play pathcensus N [SEED]` (HARNESS ONLY) parse; calm defaults to 6000 frames.
#[test]
fn calm_and_pathcensus_are_harness_ops() {
    assert_eq!(
        parse_script("calm; calm 300; pathcensus 10 7; pathcensus 5").unwrap(),
        vec![
            (0, Op::Calm(6000)),
            (0, Op::Calm(300)),
            (0, Op::PathCensus(10, 7)),
            (0, Op::PathCensus(5, 1)),
        ]
    );
    assert!(parse_script("calm soon").is_err());
}

/// `play until area RESREF MAXFRAMES` and `play until plot RESREF|GUID FLAG MAXFRAMES` (HARNESS ONLY) parse, with no frames
/// held yet. A missing cap or flag, and an unknown kind, are errors.
#[test]
fn until_holds_for_an_area_or_a_plot_flag() {
    assert_eq!(
        parse_script(
            "until area arl100ar_redcliffe_village 90000; until plot arl100pt_siege_prep 25 90000"
        )
        .unwrap(),
        vec![
            (
                0,
                Op::Until(Until::Area("arl100ar_redcliffe_village".into()), 90000, 0)
            ),
            (
                0,
                Op::Until(Until::Plot("arl100pt_siege_prep".into(), 25), 90000, 0)
            ),
        ]
    );
    assert!(parse_script("until plot 0123456789ABCDEF0123456789ABCDEF 3 600").is_ok());
    assert!(parse_script("until area arl100ar_redcliffe_village").is_err());
    assert!(parse_script("until plot arl100pt_siege_prep 25").is_err());
    assert!(parse_script("until plot arl100pt_siege_prep five 600").is_err());
    assert!(parse_script("until hour 3 600").is_err());
    assert!(parse_script("until").is_err());
    // Pass 705: `until explore MAXFRAMES` holds until the game mode leaves combat (the area exits' own test).
    assert_eq!(
        parse_script("until explore 4000").unwrap(),
        vec![(0, Op::Until(Until::Explore, 4000, 0))]
    );
    assert!(parse_script("until explore").is_err());
}

/// The hold of `until` ends on the frame its condition is met (the last frame of the cap counts), is held while it is not
/// and frames remain, times out once the cap is held, and ends at once for a plot that is not in the install.
#[test]
fn an_until_hold_ends_when_met_or_at_its_cap() {
    assert_eq!(until_step(Some(true), 0, 600), UntilStep::Met);
    assert_eq!(until_step(Some(false), 599, 600), UntilStep::Hold);
    assert_eq!(until_step(Some(true), 600, 600), UntilStep::Met);
    assert_eq!(until_step(Some(false), 600, 600), UntilStep::TimedOut);
    assert_eq!(until_step(Some(false), 0, 0), UntilStep::TimedOut);
    assert_eq!(until_step(None, 0, 600), UntilStep::Unknown);
}

/// `play travel-resolve` (HARNESS ONLY, not a game action) is a bare op, with no argument, and the queue holds it at the
/// frame the ops before it reach.
#[test]
fn travel_resolve_is_a_bare_harness_op() {
    assert_eq!(
        parse_script("autofight 25; travel-resolve").unwrap(),
        vec![(0, Op::Autofight(Some(25.0))), (0, Op::TravelResolve)]
    );
}

/// The keys give one camera-relative unit direction: W+A is the 45 degree diagonal between the camera's forward and
/// left, and it turns with the camera. W and S together, or no key, give no walk.
#[test]
fn w_and_a_steer_one_camera_relative_diagonal() {
    use super::input::steer_direction;
    use std::f32::consts::FRAC_1_SQRT_2;
    let wa = |c: KeyCode| matches!(c, KeyCode::KeyW | KeyCode::KeyA);
    let d = steer_direction(0.0, wa).unwrap();
    assert!(
        (d - Vec3::new(FRAC_1_SQRT_2, FRAC_1_SQRT_2, 0.0)).length() < 1e-5,
        "{d:?}"
    );
    // The camera turned by 90 degrees faces +Y, its left is -X: W+A is (-1, 1)
    let d = steer_direction(90.0, wa).unwrap();
    assert!(
        (d - Vec3::new(-FRAC_1_SQRT_2, FRAC_1_SQRT_2, 0.0)).length() < 1e-5,
        "{d:?}"
    );
    assert!(steer_direction(0.0, |c| matches!(c, KeyCode::KeyW | KeyCode::KeyS)).is_none());
    assert!(steer_direction(0.0, |_| false).is_none());
    // Q and E (`RunCharacterLeft` and `Right`) steer to the sides as A and D do
    let q = steer_direction(0.0, |c| c == KeyCode::KeyQ).unwrap();
    let e = steer_direction(0.0, |c| c == KeyCode::KeyE).unwrap();
    assert!((q + e).length() < 1e-5 && (e - Vec3::new(0.0, -1.0, 0.0)).length() < 1e-5);
}

/// A key walk is kept while the held direction turns less than `STEER_TURN_DEGREES` (2 degrees), so the hero is not
/// ordered again at every frame. A bigger turn, or no walk under way, orders a new one.
#[test]
fn a_key_walk_is_kept_only_while_the_heading_holds() {
    use super::input::steer_keeps_its_walk;
    let east = Vec3::X;
    assert!(steer_keeps_its_walk(Some(east), east));
    // About 1.7 degrees off east
    assert!(steer_keeps_its_walk(
        Some(east),
        Vec3::new(1.0, 0.03, 0.0).normalize()
    ));
    // 45 degrees off east: a new walk
    assert!(!steer_keeps_its_walk(
        Some(east),
        Vec3::new(1.0, 1.0, 0.0).normalize()
    ));
    assert!(!steer_keeps_its_walk(None, east));
}

/// The loading screen is pushed alone: the HUD is not drawn over it (pass 696; it showed above and below the sheet).
#[test]
fn the_hud_is_not_drawn_over_the_loading_screen() {
    use super::hud_drawn;
    assert!(hud_drawn(true, false, false, false));
    assert!(!hud_drawn(true, false, false, true));
    assert!(!hud_drawn(true, true, false, false));
    assert!(!hud_drawn(true, false, true, false));
    assert!(!hud_drawn(false, false, false, false));
}

#[test]
#[ignore = "needs DAO_PATH and a GPU adapter"]
fn a_hidden_copy_cannot_steal_a_conversation_or_answer_after_deactivation() {
    use dragonage::actions::Status;

    // The Proving has two placements of Myaja with the same tag.
    let (mut play, _) = crate::frontend::tests::area_for_test("orz260ar_proving");
    play.world.end_cutscene();
    play.world.take_conversations();
    let tag = "orz260cr_myaja";
    let ids = play.world.objects_with_tag(tag).to_vec();
    assert_eq!(ids.len(), 2);
    let (near, far) = (ids[0], ids[1]);
    let pos = play.world.object(near).unwrap().position;
    play.world.object_mut(play.hero).unwrap().position = pos;
    play.world.debug_set_object_active(near, false);
    play.world.debug_set_object_active(far, true);
    assert_eq!(play.nearest_creature_of(play.hero, tag), Some(far));
    play.debug_op(&Op::Use(tag.to_owned()));
    let arrival = play.arrival.as_ref().expect("walk to the active speaker");
    assert!(matches!(&arrival.then, super::Then::Talk { npc, resref }
        if *npc == far && resref == "orz260_myaja"));
    {
        let mut cmd = arrival.handle.borrow_mut();
        cmd.status = Status::Done;
        cmd.result = 1;
    }
    play.world.debug_set_object_active(far, false);
    play.finish_arrival();
    assert!(play.talk.is_none());
    play.debug_op(&Op::Use(tag.to_owned()));
    assert!(play.arrival.is_none(), "do not walk to an inactive copy");
    play.talk_to(tag, tag, true);
    assert!(play.arrival.is_none() && play.talk.is_none());
}
