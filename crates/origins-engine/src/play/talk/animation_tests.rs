#[test]
#[ignore = "needs DAO_PATH, Origins assets and a graphics adapter"]
fn redcliffe_bark_animates_the_speaker_and_reverts_at_the_line_boundary() {
    let (mut play, scene) = crate::frontend::tests::area_for_test("arl100ar_redcliffe_village");
    let (audio, _rx) = crate::audio::AppAudio::offline(
        play.rm.clone(),
        std::sync::Arc::new(play.names.clone()),
        Default::default(),
    );
    play.set_audio(audio);
    let dlg = play.world.conversation("arl100cr_doomsayer").unwrap();
    let npc = play
        .tracked
        .iter()
        .find(|t| {
            play.world
                .object(t.object)
                .is_some_and(|o| o.resref.eq_ignore_ascii_case("arl100cr_doomsayer"))
        })
        .expect("the Redcliffe Doomsayer")
        .object;
    // Native checks the resolved speaker against the party leader before creating an ambient
    // manager entry. Include vertical separation and the inclusive 35 m boundary.
    let bank = "arl100cr_gravedigger";
    // Its owner's last root is unconditional. Use an actual Redcliffe speaker as the owner.
    let local = npc;
    let leader = play.world.party_leader().unwrap();
    let area = play.world.current_area().unwrap();
    assert_eq!(
        play.world.object(leader).unwrap().area,
        None,
        "the travelling leader is persistent"
    );
    let speaker_area = play.world.object(local).unwrap().area;
    play.world.object_mut(local).unwrap().position = [10.0, 20.0, 1.0];
    let place = |play: &mut super::Play, offset: [f32; 3]| {
        play.world.object_mut(leader).unwrap().position =
            [10.0 + offset[0], 20.0 + offset[1], 1.0 + offset[2]];
    };
    place(&mut play, [0.0, 0.0, 35.1]);
    play.start_talk(local, bank, [local, leader], false);
    assert!(play.ambient_talks.is_empty());
    assert!(!play.audio.as_mut().unwrap().bark_playing(local));
    place(&mut play, [0.0, 0.0, 35.0]);
    play.world.object_mut(local).unwrap().area = Some(nwscript::ObjectId(area.0 + 1));
    assert!(!super::in_bark_range(&play.world, local));
    play.world.object_mut(local).unwrap().area = speaker_area;
    assert!(super::in_bark_range(&play.world, local));
    play.start_talk(local, bank, [local, leader], false);
    assert_eq!(
        play.ambient_talks.len(),
        1,
        "the actual DLG starts at the inclusive boundary"
    );
    play.ambient_talks.clear();
    play.audio.as_mut().unwrap().stop_bark(local);
    let line = 2;
    assert_eq!(dlg.nodes[line].animation, Some(822));
    assert!(dlg.nodes[line].revert_anim);
    let (speaker, minimum) = play.ambient_say(&dlg, npc, line);
    assert_eq!(minimum, 2.0);
    assert_eq!(speaker, npc);
    let ti = play.tracked.iter().position(|t| t.object == npc).unwrap();
    let p = play.tracked[ti].poses[0];
    let pose = &scene.poses[p].animation;
    let clip = play.acting[&npc].after.as_ref().expect("angry talk loops");
    assert_eq!(
        clip.name,
        viewer::assets::load_anim(&play.rm, "mh.dg_tk_ang")
            .unwrap()
            .name
    );
    let at = play.elapsed + 0.52;
    play.elapsed = at;
    let gesture = play.layer_job(ti, pose, at, false, None).palette();
    let line_face = play
        .world
        .speaking_lines()
        .iter()
        .find(|l| l.object == npc)
        .unwrap()
        .anims
        .clone();
    let actor = play.face.actor_for(&play.world, &line_face.group).unwrap();
    let deltas = actor.pose_at(&line_face.anims[0], 0.52);
    let poses = play.tracked[ti].poses.clone();
    let mut expressive_parts = 0;
    for p in poses {
        let anim = &scene.poses[p].animation;
        let body = play.layer_job(ti, anim, at, false, None).palette();
        let both = play
            .speaking_gesture_job(ti, anim, at, &actor, &deltas)
            .palette();
        if both == body {
            continue;
        }
        let mut face = vec![render::anim_dragonage::MAT4_IDENTITY; anim.skeleton.bone_count()];
        play.face
            .palette_into(anim, &actor, &deltas, at, &mut Vec::new(), &mut face);
        assert_ne!(
            face, both,
            "the speaking head also follows the body gesture"
        );
        expressive_parts += 1;
    }
    assert!(
        expressive_parts > 0,
        "retail facial bones change during the gesture"
    );
    play.ambient_talks.push(super::AmbientTalk {
        conv: dlg.clone(),
        resref: String::new(),
        npc,
        parties: [play.hero, npc],
        line,
        left: minimum,
        speaker,
    });
    play.audio.as_mut().unwrap().advance_line_voice(2.01);
    play.ambient_frame(2.01);
    assert!(
        play.acting.contains_key(&npc),
        "the voiced line continues beyond the minimum"
    );
    play.audio.as_mut().unwrap().advance_line_voice(3.40);
    play.ambient_frame(3.40);
    assert!(
        play.acting.contains_key(&npc),
        "still speaking after 5.41 seconds"
    );
    play.audio.as_mut().unwrap().advance_line_voice(0.03);
    play.ambient_frame(0.03);
    assert!(
        !play.acting.contains_key(&npc),
        "the line has no children and requests pause"
    );
    assert_ne!(
        gesture,
        play.layer_job(ti, pose, at, false, None).palette(),
        "the game's authored gesture changes this speaker's rendered bones"
    );

    // The native seven-second fallback still applies to a line with no playable sample.
    let mut silent = (*dlg).clone();
    silent.nodes[line].no_vo_ingame = true;
    assert_eq!(play.ambient_say(&silent, npc, line).1, 7.0);

    // A second real line requests a one-shot. Its right-point clip releases to the idle by itself.
    assert_eq!(dlg.nodes[12].animation, Some(810));
    play.ambient_say(&dlg, npc, 12);
    let action = &play.acting[&npc];
    assert!(action.after.is_none());
    assert!(action.at(at + 0.5).is_some());
    assert!(action.at(at + 12.0).is_none());
}

#[test]
#[ignore = "needs DAO_PATH, Origins assets and a graphics adapter"]
fn retail_ambient_dialogue_turns_heads_toward_both_participants() {
    let (mut play, scene) = crate::frontend::tests::area_for_test("arl100ar_redcliffe_village");
    let npc = play
        .tracked
        .iter()
        .find(|t| {
            play.world
                .object(t.object)
                .is_some_and(|o| o.resref == "arl100cr_gravedigger")
        })
        .expect("the retail gravedigger is in Redcliffe")
        .object;
    let actors = [play.hero, npc];
    for (actor, pos, facing) in [
        (play.hero, [0.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        (npc, [2.0, 3.0, 0.0], [0.0, -1.0, 0.0]),
    ] {
        play.world.object_mut(actor).unwrap().position = pos;
        play.world.face_direction(actor, facing);
    }

    let now = play.elapsed + 0.4;
    let head_poses: Vec<_> = actors
        .map(|actor| {
            let ti = play.tracked.iter().position(|t| t.object == actor).unwrap();
            play.tracked[ti]
                .poses
                .iter()
                .find_map(|&pose| {
                    let anim = &scene.poses[pose].animation;
                    let head = anim
                        .skeleton
                        .nodes
                        .iter()
                        .find(|node| node.name.eq_ignore_ascii_case("head"))?
                        .bone?;
                    Some((ti, pose, head))
                })
                .expect("a model part weighted to the head bone")
        })
        .into_iter()
        .collect();
    let base: Vec<_> = head_poses
        .iter()
        .map(|&(ti, pose, _)| {
            play.layer_job(ti, &scene.poses[pose].animation, now, false, None)
                .palette()
        })
        .collect();
    let facing = actors.map(|actor| play.world.object(actor).unwrap().orientation);
    play.start_talk(npc, "arl100cr_gravedigger", actors, false);
    let talk = &play.ambient_talks[0];
    assert_eq!(talk.conv.nodes[talk.line].listener, "PLAYER");
    assert_eq!(
        talk.look_pair(&play.world, play.hero),
        Some((npc, play.hero))
    );
    play.ambient_frame(0.4);
    for (i, &(ti, pose, head)) in head_poses.iter().enumerate() {
        assert_eq!(play.world.object(actors[i]).unwrap().orientation, facing[i]);
        let looked = play
            .layer_job(ti, &scene.poses[pose].animation, now, false, None)
            .palette();
        assert_ne!(looked[head], base[i][head]);
        let turned = glam::Mat4::from_cols_array(&looked[head]);
        let neutral = glam::Mat4::from_cols_array(&base[i][head]);
        let forward = (turned * neutral.inverse()).transform_vector3(glam::Vec3::Y);
        assert!(
            forward.x > 0.05,
            "the look moved away from the participant: {forward:?}"
        );
    }

    play.ambient_frame(7.0);
    assert!(play.ambient_talks.is_empty());
    for actor in actors {
        assert!(!play.ambient_look.active(actor));
    }
}

#[test]
#[ignore = "needs DAO_PATH, Origins assets and a graphics adapter"]
fn foreground_listener_eye_contact_uses_retail_eye_bones() {
    let (mut play, scene) = crate::frontend::tests::area_for_test("arl100ar_redcliffe_village");
    let npc = play
        .tracked
        .iter()
        .find(|t| {
            play.world
                .object(t.object)
                .is_some_and(|o| o.resref == "arl100cr_gravedigger")
        })
        .unwrap()
        .object;
    let hero = play.hero;
    play.world.object_mut(hero).unwrap().position = [0.0, 0.0, 0.0];
    play.world.face_direction(hero, [0.0, 1.0, 0.0]);
    play.world.object_mut(npc).unwrap().position = [2.0, 3.0, 0.0];
    play.world.face_direction(npc, [-1.0, -1.0, 0.0]);
    play.start_talk(npc, "arl100cr_gravedigger", [hero, npc], false);
    let ambient = &play.ambient_talks[0];
    let conv = ambient.conv.clone();
    let line = ambient.line;
    assert_eq!(conv.nodes[line].listener, "PLAYER");
    play.ambient_talks.clear();
    play.talk = Some(super::super::Talk {
        conv,
        npc,
        partner: hero,
        line: Some(line),
        replies: Vec::new(),
        held_expression: None,
        revert_speaker: None,
        shot: None,
        slideshow: false,
        dof: None,
        camera: String::new(),
        shot_camera: String::new(),
        authored: None,
        fixed_shot: None,
        held_cut: None,
        cut_statements: Vec::new(),
        staged_partner: None,
        stage_headtracks: Vec::new(),
        stage_poses: Default::default(),
        later_shots: Vec::new(),
        line_clock: 0.0,
        line_in_progress: false,
        cut_end: None,
        focus_pull: crate::conversation_camera::FocusPull::default(),
        focus_pull_allowed: true,
    });
    let ti = play.tracked.iter().position(|t| t.object == hero).unwrap();
    let (pose, eye) = play.tracked[ti]
        .poses
        .iter()
        .find_map(|&p| {
            let anim = &scene.poses[p].animation;
            let eye = anim
                .skeleton
                .nodes
                .iter()
                .find(|n| n.name.eq_ignore_ascii_case("eye_Left"))?
                .bone?;
            Some((p, eye))
        })
        .expect("a skinned eye");
    let now = play.elapsed + 0.4;
    let base = play
        .layer_job(ti, &scene.poses[pose].animation, now, false, None)
        .palette();
    play.dialogue_eye_contact = true;
    play.ambient_frame(0.4);
    assert!(play.dialogue_look.active(hero));
    assert!(play.dialogue_look.active(npc));
    let anim = &scene.poses[pose].animation;
    let look = play.dialogue_look.layers(
        &mut play.anim,
        play.tracked[ti].trees.overlay.as_deref(),
        hero,
        &anim.skeleton,
    );
    assert!(look
        .iter()
        .flatten()
        .all(|(clip, _)| clip
            .tracks
            .iter()
            .all(|t| t.bone.eq_ignore_ascii_case("eye_Left")
                || t.bone.eq_ignore_ascii_case("eye_Right")
                || t.bone.eq_ignore_ascii_case("head")
                || t.bone.eq_ignore_ascii_case("neck"))));
    // The final solver uses the composed palette, after the layer job. Check that
    // the real eye's parent frame turns the rendered optical axis toward a target.
    let (_, posed) = super::super::anim::posed_eyes(&anim.skeleton, &base, glam::Mat4::IDENTITY)
        .into_iter()
        .find(|(node, _)| anim.skeleton.nodes[*node].bone == Some(eye))
        .expect("the installed eye has a posed optical axis");
    let right = posed.neutral_forward.cross(posed.up).normalize();
    let target = posed.position + posed.neutral_forward.normalize() * 2.0 + right * 0.3;
    let swing = super::super::talk_look::eye_swing(posed, target).unwrap();
    let looked = posed.parent_rotation * swing * posed.parent_rotation.inverse() * posed.forward;
    assert!(looked.angle_between(target - posed.position) < 0.001);
    // A held, explicitly directed eye in the idle wins over the optional layer.
    let mut clip = anim.clip.clone();
    let track = clip
        .tracks
        .iter_mut()
        .find(|t| t.bone.eq_ignore_ascii_case("eye_Left"))
        .unwrap();
    track.rotations = vec![(0.0, glam::Quat::from_rotation_z(0.3).to_array())];
    clip.index = Default::default();
    let directed = std::sync::Arc::new(viewer::scene::Animation::new(anim.skeleton.clone(), clip));
    let held = play.layer_job(ti, &directed, now, false, None).palette();
    play.dialogue_look.clear();
    assert_eq!(
        held,
        play.layer_job(ti, &directed, now, false, None).palette()
    );
    play.talk = None;
    play.ambient_frame(10.0);
    assert!(!play.dialogue_look.active(hero));
}

/// The installed Ultimate Edition includes overlapping base resources in the two campaign mounts.
#[test]
#[ignore = "needs DAO_PATH with Origins Ultimate Edition and Awakening"]
fn authored_gesture_census_of_the_two_campaign_mounts() {
    use crate::{combat_anim::Library, creature_model::CreatureTrees};
    use aurora::filetype;
    use dragonage::{campaigns::Campaigns, conversation::Conversation};
    use std::{
        collections::{BTreeMap, BTreeSet},
        path::PathBuf,
        sync::Arc,
    };
    let dir = PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
    let campaigns = Campaigns::discover(&dir);
    let trees = CreatureTrees {
        explore: Some("humanoid".into()),
        combat: Some("combat_humanoid".into()),
        ..Default::default()
    };
    let dlg = filetype::from_extension("dlg").unwrap();
    for (uid, expected) in [
        ("Single Player", (1483, 110666, 334, 123)),
        ("DAO_PRC_EP_1", (1709, 123121, 346, 123)),
    ] {
        let (rm, names) = campaigns
            .mount(&dir, campaigns.campaign(uid).unwrap())
            .unwrap();
        let rm = Arc::new(rm);
        let mut library = Library::new(rm.clone());
        let audio = crate::audio::SoundIndex::build(&rm, &names);
        let (mut ambient, mut candidates, mut voiced, mut female_voiced) = (0, 0, 0, 0);
        let (mut classified, mut female_classified) = (0, 0);
        let (mut soundset_placeholders, mut template_lines) = (0, 0);
        let (mut files, mut lines, mut authored, mut reverts, mut excluded) = (0, 0, 0, 0, 0);
        let mut resolutions = BTreeMap::new();
        let mut missing = BTreeSet::new();
        for (name, ty) in names.into_iter().filter(|(_, ty)| *ty == dlg) {
            let c = Conversation::parse(&rm.get(&name, ty).unwrap()).unwrap();
            files += 1;
            lines += c.nodes.len();
            for (i, line) in c.nodes.iter().enumerate() {
                if line.ambient != 0 && !line.is_reply {
                    ambient += 1;
                    if let Some((bank, str_ref)) = dragonage::script::funcs_sound::line_voice(&c, i)
                    {
                        candidates += 1;
                        if !audio.voice_waves_for(bank, str_ref, false).is_empty() {
                            voiced += 1;
                            classified +=
                                usize::from(audio.voice_event_known(bank, str_ref, false));
                        } else {
                            soundset_placeholders += usize::from(bank.starts_with("zz_ss"));
                            template_lines += usize::from(bank.starts_with("soundset_template"));
                        }
                        if !audio.voice_waves_for(bank, str_ref, true).is_empty() {
                            female_voiced += 1;
                            female_classified +=
                                usize::from(audio.voice_event_known(bank, str_ref, true));
                        }
                    }
                }
                let Some(id) = line.animation else {
                    continue;
                };
                if line.has_cut || !line.cut_resref.is_empty() {
                    excluded += 1;
                    continue;
                }
                assert!(line.ambient != 0 && !line.is_reply, "{name} line {i}");
                authored += 1;
                reverts += usize::from(line.revert_anim);
                let resolved = *resolutions.entry(id).or_insert_with(|| {
                    let g = library.dialogue_gesture(&trees, id);
                    !g.clips.is_empty() || g.looping.is_some()
                });
                if !resolved {
                    missing.insert((id, name.clone(), i));
                }
            }
        }
        println!("{uid}: {files} files, {lines} lines, {authored} cut-free gestures and {reverts} resets, {excluded} with cuts. Humanoid and combat_humanoid resolve {} / {authored} visible motions for {} authored IDs; idle replacements {missing:?}", authored - missing.len(), resolutions.len());
        println!("{uid} ambient NPC lines: {ambient}, voice candidates: {candidates}, resolved male/female player voice variants: {voiced}/{female_voiced}, with a named event or authored generic membership: {classified}/{female_classified}");
        println!("{uid} silent candidates: {soundset_placeholders} in zz_ss banks and {template_lines} in soundset_template banks");
        assert_eq!((files, lines, authored, reverts), expected);
        let (expected_ids, expected_visible, available) = if uid == "Single Player" {
            (57, 322, (21_387, 21_320, 7_959))
        } else {
            (59, 334, (23_292, 23_209, 9_372))
        };
        assert_eq!(resolutions.len(), expected_ids);
        assert_eq!(authored - missing.len(), expected_visible);
        assert!(missing
            .iter()
            .all(|(id, name, _)| *id == 658 && name == "ntb100cr_mithra"));
        assert_eq!((ambient, candidates, voiced), available);
        assert_eq!(voiced, female_voiced);
        assert_eq!((classified, female_classified), (voiced, female_voiced));
        assert_eq!(excluded, 4);
    }
}

/// Pass 784: a line's `Listener` turns to face the speaker (GUESSED rule); the hero and the speaker itself are left alone.
#[test]
#[ignore = "needs DAO_PATH, Origins assets and a graphics adapter"]
fn a_lines_listener_turns_to_the_speaker() {
    let (mut play, _scene) = crate::frontend::tests::area_for_test("arl100ar_redcliffe_village");
    let creatures: Vec<_> = play
        .tracked
        .iter()
        .filter(|t| matches!(t.kind, crate::area_scene::InstanceKind::Creature(_)))
        .map(|t| t.object)
        .take(2)
        .collect();
    let (speaker, listener) = (creatures[0], creatures[1]);
    play.world.object_mut(speaker).unwrap().position = [0.0, 0.0, 0.0];
    play.world.object_mut(listener).unwrap().position = [5.0, 0.0, 0.0];
    let tag = play.world.object(listener).unwrap().tag.clone();
    play.face_line_listener(speaker, &tag, speaker);
    let forward = dragonage::facing::orientation_of_direction([-1.0, 0.0, 0.0]);
    let got = play.world.object(listener).unwrap().orientation;
    let want = forward;
    assert!(
        got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-4),
        "{got:?} vs {want:?}"
    );
}

#[test]
#[ignore = "needs DAO_PATH, Origins assets and a graphics adapter"]
fn ending_dialogue_restores_the_staged_npc_without_undoing_later_moves() {
    let (mut play, _) = crate::frontend::tests::area_for_test("arl100ar_redcliffe_village");
    let npc = play
        .tracked
        .iter()
        .find(|t| {
            play.world
                .object(t.object)
                .is_some_and(|o| o.resref == "arl100cr_gravedigger")
        })
        .unwrap()
        .object;
    let hero = play.hero;
    let partner = play
        .tracked
        .iter()
        .map(|actor| actor.object)
        .find(|&id| {
            id != hero
                && id != npc
                && play
                    .world
                    .object(id)
                    .is_some_and(|o| o.object_type == super::object_type::CREATURE)
        })
        .expect("a second NPC");
    let hero_before = play.world.object(hero).unwrap().position;
    let orientation = play.world.object(hero).unwrap().orientation;
    // Exercise a free-standing stage. The merchant also has a placed stage that explicitly casts PLAYER.
    play.area.stages.clear();
    play.start_talk(npc, "arl100cr_despmerch", [npc, partner], false);
    assert_eq!(play.talk.as_ref().unwrap().partner, partner);
    assert_eq!(play.world.object(hero).unwrap().position, hero_before);
    assert_eq!(play.world.object(hero).unwrap().orientation, orientation);
    assert_eq!(
        super::look_pair(&play.world, hero, npc, [npc, partner], npc, ""),
        Some((npc, partner))
    );
    play.talk_shot().expect("a shot for the two NPCs");
    let subject = play.talk.as_ref().unwrap().shot.as_ref().unwrap().heads[0];
    let foot = glam::Vec3::from(play.world.object(partner).unwrap().position);
    assert_eq!(subject.truncate(), foot.truncate());
    play.end_talk();
    let conv = play.world.conversation("arl100cr_gravedigger").unwrap();
    let original = glam::Vec3::new(1.0, 2.0, 3.0);
    let staged = glam::Vec3::new(1.5, 2.0, 3.0);
    let make = || super::super::Talk {
        conv: conv.clone(),
        npc,
        partner,
        line: Some(0),
        replies: Vec::new(),
        held_expression: None,
        revert_speaker: None,
        shot: None,
        slideshow: false,
        dof: None,
        focus_pull: Default::default(),
        focus_pull_allowed: true,
        camera: String::new(),
        shot_camera: String::new(),
        authored: None,
        fixed_shot: None,
        held_cut: None,
        cut_statements: Vec::new(),
        staged_partner: Some((original, staged)),
        stage_headtracks: Vec::new(),
        stage_poses: Default::default(),
        later_shots: Vec::new(),
        line_clock: 0.0,
        line_in_progress: false,
        cut_end: None,
    };
    play.world.object_mut(partner).unwrap().position = staged.to_array();
    play.talk = Some(make());
    play.end_talk();
    assert_eq!(play.world.object(hero).unwrap().position, hero_before);
    assert_eq!(
        play.world.object(partner).unwrap().position,
        original.to_array()
    );
    let moved = glam::Vec3::new(7.0, 8.0, 3.0);
    play.world.object_mut(partner).unwrap().position = moved.to_array();
    play.talk = Some(make());
    play.end_talk();
    assert_eq!(play.world.object(hero).unwrap().position, hero_before);
    assert_eq!(
        play.world.object(partner).unwrap().position,
        moved.to_array()
    );
}
