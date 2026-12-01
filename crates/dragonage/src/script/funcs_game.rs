//! Game-system routines: party and follower state, plots and the journal, conversations and the
//! string table, cutscenes, the UI and media requests, sounds, achievements, stores, money, item
//! state and item properties, event data, and the small pure helpers (random, units, angles).
//!
//! Each routine records what the script set in [`GameState`](crate::game_state::GameState), or
//! pushes a [`Request`](crate::game_state::Request) for the app when the engine side (UI, audio,
//! movies, online services) is not ported. Defaults are the type's zero unless noted. The C++
//! left these unimplemented, so the defaults and the argument meanings are inferred from the
//! names and the real call sites. Unverified against the engine (see NOTES.md).

use std::cell::RefCell;

use nwscript::{new_array, Error, FunctionContext, ObjectId, Variable};

use super::funcs_object::object_param;
use super::host::{DaHost, WorldRoutineFn};
use crate::events::{event_cell, Event};
use crate::game_state::{Atmosphere, Request, SoundRequest, GLOBAL};
use crate::rules::effects::MODIFY_PROPERTY;
use crate::rules::items::ItemProperty;
use crate::world::{object_type, World};
use crate::world_map::pin_index_of_handle;

/// NWScript name to routine, for every routine in this module that has its own body. The
/// recorded routines are in [`RECORDED`].
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    // Party and followers.
    ("GetFollowerSubState", get_follower_sub_state),
    ("SetFollowerSubState", set_follower_sub_state),
    ("IsFollowerLocked", is_follower_locked),
    ("SetFollowerLocked", set_follower_locked),
    ("SetFollowPartyLeader", set_follow_party_leader),
    ("GetFollowPartyLeader", get_follow_party_leader),
    ("SetPartyLeader", set_party_leader),
    ("AdjustFollowerApproval", adjust_follower_approval),
    ("GetFollowerApproval", get_follower_approval),
    ("SetFollowerApprovalEnabled", set_follower_approval_enabled),
    (
        "SetFollowerApprovalDescription",
        set_follower_approval_description,
    ),
    ("AddNonPartyFollower", add_non_party_follower),
    ("RemoveNonPartyFollower", remove_non_party_follower),
    ("GetAutoLevelFollowers", get_auto_level_followers),
    ("GetAutoLevelUp", get_auto_level_up),
    ("SetAutoLevelUp", set_auto_level_up),
    ("SetFollowerState", set_follower_state),
    ("IsPartyAIEnabled", is_party_ai_enabled),
    ("GetPartyPickerGUIStatus", get_party_picker_gui_status),
    ("SetCanChangeEquipment", set_can_change_equipment),
    ("SetPrimaryControlled", set_primary_controlled),
    ("GetMainControlled", get_main_controlled),
    ("SetControllable", set_controllable),
    ("IsControlled", is_controlled),
    // Plots and the journal.
    ("SetPlotActionsEnabled", set_plot_actions_enabled),
    ("SetPlotActionState", set_plot_action_state),
    ("SetPlotActionCount", set_plot_action_count),
    ("GetPlotActionCount", get_plot_action_count),
    ("SetPlotActionCooldown", set_plot_action_cooldown),
    ("GetPlotFlagRewardId", get_plot_flag_reward_id),
    ("GetPlotSummary", get_plot_summary),
    // IsPlot and SetPlot are in funcs_query, which reads the blueprint `Plot` field.
    ("SetStoryPlot", set_story_plot),
    ("RemoveQuest", remove_quest),
    ("CloseQuestGroup", close_quest_group),
    ("LogStoryEvent", log_story_event),
    ("GetGamePlotAssist", get_game_plot_assist),
    ("ShowAllCodexEntries", show_all_codex_entries),
    (
        "SetGameCompletionPercentage",
        set_game_completion_percentage,
    ),
    // Strings and conversations.
    ("GetStringByStringId", get_string_by_string_id),
    ("GetTlkTableString", get_string_by_string_id),
    ("GetPCSpeaker", get_pc_speaker),
    // Cutscenes.
    ("PlayCutscene", play_cutscene),
    // Sounds and music.
    ("PlaySound", play_sound),
    ("StopSound", stop_sound),
    ("PlaySoundObject", play_sound_object),
    ("StopSoundObject", stop_sound_object),
    ("StopMusic", stop_music),
    ("SetMusicIntensity", set_music_intensity),
    ("ActivateSoundByTag", activate_sound_by_tag),
    ("SetMusicVolumeStateByTag", set_music_volume_state_by_tag),
    // Achievements and online statistics.
    ("UnlockAchievement", unlock_achievement),
    ("UnlockAchievementByID", unlock_achievement_by_id),
    (
        "IncrementAchievementCountByID",
        increment_achievement_count_by_id,
    ),
    ("GetAchievementCountByID", get_achievement_count_by_id),
    ("GetHasAchievement", get_has_achievement),
    (
        "ShowSpecUnlockedNotification",
        show_spec_unlocked_notification,
    ),
    ("GetOnlineStatistic", get_online_statistic),
    ("UpdateOnlineStatistic", update_online_statistic),
    // Game state: mode, time, pause, atmosphere, difficulty, cheats, settings.
    ("SetGameMode", set_game_mode),
    ("GetGameDifficulty", get_game_difficulty),
    ("GetTime", get_time),
    ("GetPlayTime", get_play_time),
    ("ToggleGamePause", toggle_game_pause),
    ("GetAutoPauseCombatStatus", get_auto_pause_combat_status),
    ("SetAtmosphere", set_atmosphere),
    ("SetAtmosphereRGB", set_atmosphere_rgb),
    ("ResetAtmosphere", reset_atmosphere),
    ("SetCheatUsedFlag", set_cheat_used_flag),
    ("SetZoomLevel", set_zoom_level),
    ("GetGraphicsDetailLevel", get_graphics_detail_level),
    ("GetShowSpecialMoveFloaties", get_show_special_move_floaties),
    ("GetDebugHelpersEnabled", get_debug_helpers_enabled),
    ("GetPlatform", get_platform),
    ("IsPRC", is_prc),
    ("GetPRCEnabled", get_prc_enabled),
    ("IsPRCAvailable", is_prc_available),
    ("BuyDownload", buy_download),
    ("DoAreaTransition", do_area_transition),
    ("LinkAreaMiniMaps", link_area_mini_maps),
    ("OpenPrimaryWorldMap", open_primary_world_map),
    ("ClosePrimaryWorldMap", close_primary_world_map),
    ("SetWorldMapLocationStatus", set_world_map_location_status),
    ("SetWorldMapPlayerLocation", set_world_map_player_location),
    ("SetMapPatchState", set_map_patch_state),
    ("GetMapPatchState", get_map_patch_state),
    ("DEBUG_PrintToScreen", debug_print_to_screen),
    ("DEBUG_ConsoleCommand", debug_console_command),
    ("DebugSpawnScriptDebugger", debug_spawn_script_debugger),
    // Stores, money and inventory sizes.
    ("GetStoreMoney", get_store_money),
    ("SetStoreMoney", set_store_money),
    ("GetStoreMaxBuyPrice", get_store_max_buy_price),
    ("SetStoreMaxBuyPrice", set_store_max_buy_price),
    ("GetStoreMarkUp", get_store_mark_up),
    ("SetStoreMarkUp", set_store_mark_up),
    ("GetStoreMarkDown", get_store_mark_down),
    ("SetStoreMarkDown", set_store_mark_down),
    ("GetCreatureMoney", get_creature_money),
    ("SetCreatureMoney", set_creature_money),
    ("AddCreatureMoney", add_creature_money),
    ("GetMaxInventorySize", get_max_inventory_size),
    ("SetMaxInventorySize", set_max_inventory_size),
    ("MoveAllItems", move_all_items),
    // Creature flags.
    ("SetCreatureGender", set_creature_gender),
    ("SetCanLevelUp", set_can_level_up),
    ("GetCanLevelUp", get_can_level_up),
    ("SetStealthEnabled", set_stealth_enabled),
    ("GetStealthEnabled", get_stealth_enabled),
    ("GetCreatureCanBeTracked", get_creature_can_be_tracked),
    ("SetReactionOverride", set_reaction_override),
    ("ResetReaction", reset_reaction),
    ("ShowAsAllyOnMap", show_as_ally_on_map),
    ("SetCreatureCanBeTracked", set_creature_can_be_tracked),
    ("GetBackgroundDefaultsIndex", get_background_defaults_index),
    ("SetObjectAlwaysVisible", set_object_always_visible),
    // Quickslots.
    ("SetQuickslot", set_quickslot),
    ("GetQuickslot", get_quickslot),
    ("SetQuickslotBar", set_quickslot_bar),
    ("LockQuickslotBar", lock_quickslot_bar),
    // Items: flags, stacks, state and visual effects.
    ("IsItemDroppable", is_item_droppable),
    ("SetItemDroppable", set_item_droppable),
    ("IsItemIrremovable", is_item_irremovable),
    ("SetItemIrremovable", set_item_irremovable),
    ("IsItemIndestructible", is_item_indestructible),
    ("SetItemIndestructible", set_item_indestructible),
    ("IsItemStealable", is_item_stealable),
    ("GetItemDamaged", get_item_damaged),
    ("SetItemDamaged", set_item_damaged),
    ("GetItemUnique", get_item_unique),
    ("GetItemHeraldry", get_item_heraldry),
    ("SetItemHeraldry", set_item_heraldry),
    ("GetItemMaterialType", get_item_material_type),
    ("SetItemMaterialType", set_item_material_type),
    ("GetItemMaterialProgression", get_item_material_progression),
    ("GetItemAbilityId", get_item_ability_id),
    ("SetItemAbilityId", set_item_ability_id),
    ("GetItemSubItems", get_item_sub_items),
    ("GetItemVisualEffectsIDs", get_item_visual_effects_ids),
    ("AddItemVisualEffect", add_item_visual_effect),
    ("RemoveItemVisualEffect", remove_item_visual_effect),
    ("RemoveAllItemVisualEffects", remove_all_item_visual_effects),
    ("AddItemProperty", add_item_property),
    ("RemoveItemProperty", remove_item_property),
    ("GetItemStat", get_item_stat),
    // Event data.
    ("GetEventInteger", get_event_integer),
    ("SetEventInteger", set_event_integer),
    ("GetEventFloat", get_event_float),
    ("SetEventFloat", set_event_float),
    ("SetEventObject", set_event_object),
    ("GetEventString", get_event_string),
    ("SetEventString", set_event_string),
    ("GetEventResource", get_event_resource),
    ("SetEventResource", set_event_resource),
];

/// Register every routine in this module with `host`, by name.
pub fn register(host: &mut DaHost<'_>) {
    for &(name, routine) in ROUTINES.iter().chain(RECORDED) {
        assert!(
            host.register_world_by_name(name, routine),
            "{name} is not in the DA:O table"
        );
    }
}

/// Append the routine's name and arguments to the requests the app drains.
fn record(world: &mut World, routine: &'static str, ctx: &FunctionContext<'_>) {
    // SaveGamePostCampaign(): the coronation script's request for the save the player continues from after the ending
    if routine == "SaveGamePostCampaign" {
        world.script.state.post_campaign_due = true;
    }
    // TakeScreenshot() and Screenshot(): the same shot the Print Screen key takes (pass 751)
    if routine == "TakeScreenshot" || routine == "Screenshot" {
        world.script.state.screenshot_due = true;
    }
    // BeginTrainingStep(step, event, default): the engine now waits for `event` to move the tutorial on
    if routine == "BeginTrainingStep" {
        if let [Variable::Int(step), Variable::Int(event), ..] = ctx.params.as_slice() {
            world.script.state.training_wait = Some((*step, *event));
        }
        return;
    }
    world.game.requests.push(Request {
        routine,
        args: ctx.params.clone(),
    });
}

/// Defines routines that only record their arguments as a [`Request`], and [`RECORDED`].
macro_rules! recorded {
    ($($func:ident => $name:literal),* $(,)?) => {
        /// Routines that only record their arguments for the app.
        const RECORDED: &[(&str, WorldRoutineFn)] = &[$(($name, $func)),*];

        $(
            fn $func(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
                record(world, $name, ctx);
                Ok(())
            }
        )*
    };
}

recorded! {
    show_tutorial => "ShowTutorial",
    // RequestTarget (0x664840) opens the targeting mode in the UI; Probe (0x64e8b0) is a debug profiling probe.
    request_target => "RequestTarget",
    probe => "Probe",
    show_popup => "ShowPopup",
    show_start_menu => "ShowStartMenu",
    set_death_hint => "SetDeathHint",
    show_death_screen => "ShowDeathScreen",
    display_floaty_message => "DisplayFloatyMessage",
    display_status_message => "DisplayStatusMessage",
    display_portrait_message => "DisplayPortraitMessage",
    show_floaty_icon => "ShowFloatyIcon",
    show_crafting_gui => "ShowCraftingGUI",
    show_chanters_gui => "ShowChantersGUI",
    show_general_scoreboard_gui => "ShowGeneralScoreboardGUI",
    show_championship_scoreboard_gui => "ShowChampionshipScoreboardGUI",
    show_tournament_scoreboard_gui => "ShowTournamentScoreboardGUI",
    add_general_scoreboard_entry => "AddGeneralScoreboardEntry",
    set_championship_scoreboard_entry => "SetChampionshipScoreboardEntry",
    set_tournament_scoreboard_entry => "SetTournamentScoreboardEntry",
    open_inventory => "OpenInventory",
    open_item_upgrade_gui => "OpenItemUpgradeGUI",
    open_fade_map => "OpenFadeMap",
    open_store => "OpenStore",
    highlight_gui_element => "HighlightGuiElement",
    show_party_picker_gui => "ShowPartyPickerGUI",
    set_party_picker_stage => "SetPartyPickerStage",
    open_journal_prc_tab => "OpenJournalPRCTab",
    begin_training_step => "BeginTrainingStep",
    play_movie => "PlayMovie",
    begin_slideshow => "BeginSlideshow",
    take_screenshot => "TakeScreenshot",
    screenshot => "Screenshot",
    set_load_image => "SetLoadImage",
    send_online_telemetry => "SendOnlineTelemetry",
    send_online_screen_shot => "SendOnlineScreenShot",
    debug_send_raw_input_event => "DEBUG_SendRawInputEvent",
    debug_set_cursor_position => "DEBUG_SetCursorPosition",
    start_char_gen => "StartCharGen",
    save_game_post_campaign => "SaveGamePostCampaign",
    set_world_map_location_loc_name => "SetWorldMapLocationLocName",
    world_map_start_travelling => "WorldMapStartTravelling",
    world_map_complete_random_encounter => "WorldMapCompleteRandomEncounter",
}

/// A getter for an int that each object keeps under `$key`, or `$default` if it was never set.
macro_rules! object_int_get {
    ($get:ident, $key:literal, $default:expr) => {
        fn $get(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
            if let Some(id) = object_param(world, ctx, 0) {
                ctx.ret = Variable::Int(world.game.int_or(id, $key, $default));
            }
            Ok(())
        }
    };
}

/// A setter for an int that the object at parameter 0 keeps under `$key`.
macro_rules! object_int_set {
    ($set:ident, $key:literal) => {
        fn $set(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
            let value = ctx.params[1].as_int()?;
            if let Some(id) = object_param(world, ctx, 0) {
                world.game.set_int(id, $key, value);
            }
            Ok(())
        }
    };
}

/// A getter like [`object_int_get`] for routines whose engine handler only answers for one kind of object
/// (`$mask`, an `object_type` mask): any other object, and an invalid one, answers `$missing` (the handler's
/// initial value). The dispatcher 0x668a20 looks the object up as a creature, an item or a placeable first.
macro_rules! typed_int_get {
    ($get:ident, $key:literal, $default:expr, $mask:expr, $missing:expr) => {
        fn $get(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
            let value = match object_param(world, ctx, 0) {
                Some(id) if world.object(id).is_some_and(|o| o.object_type & $mask != 0) => {
                    world.game.int_or(id, $key, $default)
                }
                _ => $missing,
            };
            ctx.ret = Variable::Int(value);
            Ok(())
        }
    };
}

/// A setter like [`object_int_set`] that does nothing for an object of the wrong kind (dispatcher 0x66be50).
macro_rules! typed_int_set {
    ($set:ident, $key:literal, $mask:expr) => {
        fn $set(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
            let value = ctx.params[1].as_int()?;
            if let Some(id) = object_param(world, ctx, 0) {
                if world.object(id).is_some_and(|o| o.object_type & $mask != 0) {
                    world.game.set_int(id, $key, value);
                }
            }
            Ok(())
        }
    };
}

/// A store getter: -1 for an object that does not exist, else the stored int (0 until set).
macro_rules! store_get {
    ($get:ident, $key:literal) => {
        fn $get(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
            let value = object_param(world, ctx, 0).map_or(-1, |id| world.game.int(id, $key));
            ctx.ret = Variable::Int(value);
            Ok(())
        }
    };
}

/// Whether `id` has an entry in the party's follower map (party+0x2ac): SetFollowerState makes it when the creature
/// joins (1, 7) or is kept (2, 3, 5), and a dismissal (0) takes it away. The state (+0, 0x632810) and the sub-state
/// (+4, 0x6328e0) and lock byte (+8, 0x6329b0) belong to that entry.
fn has_follower_entry(world: &World, id: ObjectId) -> bool {
    world.game.follower_states.contains(&id) && world.game.int(id, "FollowerState") != 0
}

/// `GetFollowerSubState(creature)` (0x65e9e0 -> 0x6328e0): the +4 field of the creature's follower entry, 0 when it
/// has none (or the object is invalid).
fn get_follower_sub_state(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = object_param(world, ctx, 0)
        .filter(|&id| has_follower_entry(world, id))
        .map_or(0, |id| world.game.int(id, "FollowerSubState"));
    ctx.ret = Variable::Int(value);
    Ok(())
}

/// `SetFollowerSubState(creature, value)` (0x65ea50 -> 0x632880): writes the +4 field of the creature's follower
/// entry; a creature with no entry keeps nothing.
fn set_follower_sub_state(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = int_param(ctx, 1)?;
    if let Some(id) = object_param(world, ctx, 0).filter(|&id| has_follower_entry(world, id)) {
        world.game.set_int(id, "FollowerSubState", value);
    }
    Ok(())
}
/// The script-visible lock is the byte at follower entry +8, independent of its state.
fn is_follower_locked(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = object_param(world, ctx, 0)
        .filter(|&id| has_follower_entry(world, id))
        .map_or(0, |id| world.game.int(id, "FollowerLocked"));
    ctx.ret = Variable::Int(value);
    Ok(())
}

/// 0x65eb40 converts the input to a bool; 0x632950 only writes an existing entry.
fn set_follower_locked(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let locked = int_param(ctx, 1)? != 0;
    if let Some(id) = object_param(world, ctx, 0).filter(|&id| has_follower_entry(world, id)) {
        world.game.set_int(id, "FollowerLocked", i32::from(locked));
    }
    Ok(())
}

fn get_follow_party_leader(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(
        object_param(world, ctx, 0)
            .filter(|&id| has_follower_entry(world, id))
            .map_or(1, |id| world.game.int_or(id, "FollowPartyLeader", 1)),
    );
    Ok(())
}

/// SetFollowPartyLeader (handler 0x65ec30) takes the object and an int, and stores `int != 0` as a byte
/// flag in an existing follower-map entry (helper 0x632a20).
fn set_follow_party_leader(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let flag = i32::from(ctx.params[1].as_int()? != 0);
    if let Some(id) = object_param(world, ctx, 0).filter(|&id| has_follower_entry(world, id)) {
        world.game.set_int(id, "FollowPartyLeader", flag);
    }
    Ok(())
}
object_int_get!(get_auto_level_up, "AutoLevelUp", 0);
/// Handler 0x66b900: the creature lookup (0x5d58c0) gates the store, and the store (0x719b10) does nothing unless the
/// creature has the stats record at +0x1b4 (made when it enters the active party, see `GameState::party_records`).
/// `UT_HireFollower` calls this with 2 before the join, so a first hire keeps 0.
fn set_auto_level_up(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        let creature = world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::CREATURE != 0);
        if creature && world.has_tactics_manager(id) {
            world.game.set_int(id, "AutoLevelUp", value);
        }
    }
    Ok(())
}

/// `IsControlled(obj)` (handler 0x660c90): membership of the object in the party's selected set (party manager +0x184,
/// the vector `0x6316d0` searches; the selection calls `0x6355a0`/`0x639e50` fill it). It is not the flag
/// `SetControllable` stores (creature +0x7f9). A creature outside the party is never controlled, so the AI scripts
/// (`rules_core` case 25, `AI_DetermineCombatRound`) run for it and for every party member the player did not select.
fn is_controlled(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let Some(id) = object_param(world, ctx, 0) {
        ctx.ret = Variable::Int(i32::from(world.selected_members().contains(&id)));
    }
    Ok(())
}

/// SetControllable (handler 0x660ff0) acts only on a creature (0x5d58c0 answers for object type 6) and
/// stores `int != 0` as a flag (`setne`).
fn set_controllable(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let flag = i32::from(ctx.params[1].as_int()? != 0);
    if let Some(id) = object_param(world, ctx, 0) {
        if world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
        {
            world.game.set_int(id, "Controllable", flag);
        }
    }
    Ok(())
}
fn get_follower_approval(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.follower_approval(ctx.params[0].as_object()?));
    Ok(())
}
typed_int_get!(get_stealth_enabled, "Stealth", 0, object_type::CREATURE, 0);
typed_int_set!(set_stealth_enabled, "Stealth", object_type::CREATURE);
// SetReactionOverride (0x65bb70) sets data+0x3b8 = 1 and data+0x3bc = the value; ResetReaction (0x65bbe0) clears
// both. The hostility rule reads them as "ReactionOverrideOn" and "ReactionOverride" (`ai::World::reaction_override`).
// ShowAsAllyOnMap (0x6665c0) forwards to the creature's map-marker component, which the port does not draw yet.
fn set_reaction_override(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        world.game.set_int(id, "ReactionOverrideOn", 1);
        world.game.set_int(id, "ReactionOverride", value);
    }
    Ok(())
}
object_int_set!(show_as_ally_on_map, "ShowAsAlly");

fn reset_reaction(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let Some(id) = object_param(world, ctx, 0) {
        world.game.set_int(id, "ReactionOverrideOn", 0);
        world.game.set_int(id, "ReactionOverride", 0);
    }
    Ok(())
}

// Handlers 0x668a20 (case 765, reads creature+0xb94) and 0x66be50 (case 764). Survival tracking consults this flag.
typed_int_get!(
    get_creature_can_be_tracked,
    "CanBeTracked",
    1,
    object_type::CREATURE,
    0
);
typed_int_set!(
    set_creature_can_be_tracked,
    "CanBeTracked",
    object_type::CREATURE
);
typed_int_get!(get_can_level_up, "CanLevelUp", 1, object_type::CREATURE, 0);
/// `SetCanLevelUp(creature, flag)`. A companion that auto-levels (`SetAutoLevelUp`) and becomes due is levelled
/// at once (`World::autolevel_companion`). The hero's level-up waits for its screen.
fn set_can_level_up(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        if world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
        {
            world.game.set_int(id, "CanLevelUp", value);
            // An auto-leveled companion is levelled when it is due (the check is the port's, not the script's
            // word: the reward code may write a stale 1 after the level rose), so its flag stays clear.
            if world.hero() != Some(id) && world.game.int(id, "AutoLevelUp") != 0 {
                if value != 0 {
                    world.autolevel_companion(id);
                }
                world.game.set_int(id, "CanLevelUp", 0);
            }
        }
    }
    Ok(())
}
// The store getters (0x65a980, 0x65a9f0, 0x65ab50) start at -1 when there is no object to ask.
object_int_set!(set_store_money, "StoreMoney");
// An unset store has no limit (-1), as every record of a real save holds.
fn get_store_money(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(object_param(world, ctx, 0).map_or(-1, |id| world.store_gold(id)));
    Ok(())
}
object_int_set!(set_store_max_buy_price, "StoreMaxBuyPrice");
fn get_store_max_buy_price(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(object_param(world, ctx, 0).map_or(-1, |id| world.store_max_buy(id)));
    Ok(())
}
object_int_set!(set_store_mark_up, "StoreMarkUp");
store_get!(get_store_mark_up, "StoreMarkUp");
object_int_set!(set_store_mark_down, "StoreMarkDown");
store_get!(get_store_mark_down, "StoreMarkDown");
// Handler 0x66a980 answers only for a creature (0x5d58c0); any other object, and an invalid one, gives 0.
typed_int_get!(get_creature_money, "Money", 0, object_type::CREATURE, 0);
// Handlers 0x66c2a0 and 0x66c500 start at -1 and only a creature answers.
typed_int_get!(
    get_max_inventory_size,
    "MaxInventory",
    0,
    object_type::CREATURE,
    -1
);
/// 0x66c500 -> 0x71be90 combines race with properties 27 and 37 from the live creature.
fn get_background_defaults_index(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let index = object_param(world, ctx, 0)
        .filter(|&id| world.ensure_creature(id))
        .map_or(-1, |id| {
            let race = world.rules.creatures[&id].race;
            let class = world.rules.base(id, crate::rules::tables::CURRENT_CLASS) as i32;
            let background = world.rules.base(id, crate::rules::tables::BACKGROUND) as i32;
            race.wrapping_mul(1000)
                .wrapping_add(class.wrapping_mul(100))
                .wrapping_add(background)
        });
    ctx.ret = Variable::Int(index);
    Ok(())
}
typed_int_get!(is_item_droppable, "ItemDroppable", 1, object_type::ITEM, 0);
typed_int_set!(set_item_droppable, "ItemDroppable", object_type::ITEM);
object_int_get!(is_item_irremovable, "ItemIrremovable", 0);
/// Handler 0x6654b0: the flag is `value != 0` and is kept only on an item (lookup 0x5d5870); any other object
/// is ignored.
fn set_item_irremovable(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let flag = int_param(ctx, 1)? != 0;
    if let Some(id) = object_param(world, ctx, 0) {
        if world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::ITEM != 0)
        {
            world.game.set_int(id, "ItemIrremovable", flag as i32);
        }
    }
    Ok(())
}
// IsItemIndestructible (handler 0x66bde0) answers the flag of an item (object type 7) and 0 for anything else.
typed_int_get!(
    is_item_indestructible,
    "ItemIndestructible",
    0,
    object_type::ITEM,
    0
);
/// Handler 0x665510: the flag is `value != 0` and is kept only on an item (lookup 0x5d5870), as SetItemIrremovable.
fn set_item_indestructible(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let flag = int_param(ctx, 1)? != 0;
    if let Some(id) = object_param(world, ctx, 0) {
        if world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::ITEM != 0)
        {
            world.game.set_int(id, "ItemIndestructible", flag as i32);
        }
    }
    Ok(())
}
typed_int_get!(get_item_damaged, "ItemDamaged", 0, object_type::ITEM, 0);
typed_int_set!(set_item_damaged, "ItemDamaged", object_type::ITEM);
// The material handlers 0x669f20 and 0x669f90 look the object up as an item (0x5d5870): other objects give 0 and the
// setter stores nothing. The heraldry getter (0x65d770) has the same item kind (kind-verified by a test). The values
// the engine keeps (item+0x4fc for the material, read through 0x53cc40) are not compared.
typed_int_get!(get_item_heraldry, "ItemHeraldry", 0, object_type::ITEM, 0);
object_int_set!(set_item_heraldry, "ItemHeraldry");
/// GetItemMaterialType: the item's `Material` (blueprint field, or what SetItemMaterialType wrote). It is the
/// `materialtypes` row that GetItemStat scales the item's stats by, so it is the rules record's field.
fn get_item_material_type(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = object_param(world, ctx, 0)
        .filter(|&id| {
            world
                .object(id)
                .is_some_and(|o| o.object_type & object_type::ITEM != 0)
        })
        .and_then(|id| world.rules.items.get(&id))
        .map_or(0, |record| record.material);
    ctx.ret = Variable::Int(value);
    Ok(())
}

fn set_item_material_type(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        if world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::ITEM != 0)
        {
            world.rules.items.entry(id).or_default().material = value;
        }
    }
    Ok(())
}
typed_int_get!(get_item_ability_id, "ItemAbility", 0, object_type::ITEM, 0);
typed_int_set!(set_item_ability_id, "ItemAbility", object_type::ITEM);
object_int_get!(get_map_patch_state, "MapPatch", 0);
/// `SetMapPatchState(object, state)`: stores the state as the object's `MapPatch` int, the value `GetMapPatchState`
/// reads. ponytail: the exe's handler (world-flow 8, not located) and how the world map draws a patch are not traced,
/// so the state is kept and not shown on the map.
fn set_map_patch_state(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let state = int_param(ctx, 1)?;
    if let Some(id) = object_param(world, ctx, 0) {
        world.game.set_int(id, "MapPatch", state);
    }
    Ok(())
}
typed_int_get!(is_item_stealable, "ItemStealable", 1, object_type::ITEM, 0);
typed_int_get!(get_item_unique, "ItemUnique", 0, object_type::ITEM, 0);
object_int_get!(get_item_material_progression, "ItemMaterialProgression", 0);
/// `SetFollowerState(creature, state)` (0x65e6e0, then the state machine 0x63b9a0 and the setter 0x63a020). Only a
/// creature (0x5d58c0) gets a state. The machine has a case for 0 (dismiss), 1 and 7 (join the party; 7 is the
/// locked member) and 2, 3 and 5 (leave the active party, kept as a follower): any other value does nothing. The
/// removal at 0x6377e0 protects the last active member and succeeds immediately for an already inactive creature.
/// Dismissal then removes that creature from the pool at 0x63b8b0, even when only the hero is active.
/// The port stores the value as the follower state the party code reads; the engine's join/leave work (formation,
/// UI refresh) is derived from it.
fn set_follower_state(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let state = int_param(ctx, 1)?;
    let Some(id) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    if !world
        .object(id)
        .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
    {
        return Ok(());
    }
    match state {
        1 | 7 => {}
        0 => {
            let party = world.party_members();
            if Some(id) == world.hero()
                || (party.len() < 2 && party.contains(&id))
                || !world.pool_roster().contains(&id)
            {
                return Ok(());
            }
            // Party members without an explicit area are treated as being in the current area.
            // A present creature stays there when a script dismisses it. Follow-up script lookups
            // and combat still need to see it after it loses party membership.
            if let Some(area) = world.current_area().filter(|_| party.contains(&id)) {
                if let Some(object) = world
                    .object_mut(id)
                    .filter(|o| o.active && o.area.is_none())
                {
                    object.area = Some(area);
                }
            }
        }
        2 | 3 | 5 if world.party_members().len() >= 2 => {}
        _ => return Ok(()),
    }
    // The shipped WR_SetFollowerState signals player_core event 1028 before calling this setter
    // (addparty 0xA7B..0xAAD and 0x12F7). The queued event initializes a first recruit.
    // Setting FOLLOWER_SCALED here would make the event skip that entire branch.
    world.game.set_int(id, "FollowerState", state);
    if state != 0 {
        world.remember_in_pool(id);
    }
    if state == crate::party::FOLLOWER_IN_CAMP && !world.in_camp() {
        super::funcs_object::set_active(world, id, false);
    } else if crate::party::active_follower_state(state) {
        super::funcs_object::set_active(world, id, true);
    }
    // Case 0 goes on to the dismissal 0x63b8b0 (pass 642): it erases the member from the pool vector (party+0x244, which
    // the picker's builder 0x76c170 walks), and refuses when that vector holds fewer than two entries or the creature
    // is the player (its `+0x7d4` byte, the test 0x63a020 uses to give the player its own join).
    if state == 0 {
        world.forget_from_pool(id);
    }
    Ok(())
}
object_int_set!(set_creature_gender, "Gender");
fn set_follower_approval_enabled(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    world.enable_follower_approval(ctx.params[0].as_object()?, int_param(ctx, 1)? != 0);
    Ok(())
}

fn set_follower_approval_description(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    world.set_approval_description(ctx.params[0].as_object()?, int_param(ctx, 1)? as u32);
    Ok(())
}
object_int_set!(set_can_change_equipment, "CanChangeEquipment");
/// SetObjectAlwaysVisible (handler 0x661c00) stores `int != 0` as a byte flag on the object's data
/// component (helper 0x5d5be0), so the value is 0 or 1 and nothing is stored for an object without one.
fn set_object_always_visible(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let flag = i32::from(ctx.params[1].as_int()? != 0);
    if let Some(id) = object_param(world, ctx, 0) {
        world.game.set_int(id, "AlwaysVisible", flag);
    }
    Ok(())
}
object_int_set!(set_quickslot_bar, "QuickslotBar");
/// Handler 0x66be50, case 329: the engine passes `0 < value` (a bool) to the quickslot manager, so any
/// positive value locks the bar and everything else unlocks it.
fn lock_quickslot_bar(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let locked = int_param(ctx, 1)? > 0;
    if let Some(id) = object_param(world, ctx, 0) {
        world.game.set_int(id, "QuickslotBarLocked", locked as i32);
    }
    Ok(())
}

/// The object at parameter `n`, or OBJECT_INVALID if there is none.
pub(crate) fn object_or_invalid(world: &World, ctx: &FunctionContext<'_>, n: usize) -> ObjectId {
    object_param(world, ctx, n).unwrap_or(ObjectId::INVALID)
}

fn int_param(ctx: &FunctionContext<'_>, n: usize) -> Result<i32, Error> {
    ctx.params[n].as_int()
}

fn float_param(ctx: &FunctionContext<'_>, n: usize) -> Result<f32, Error> {
    ctx.params[n].as_float()
}

fn str_param(ctx: &FunctionContext<'_>, n: usize) -> Result<String, Error> {
    Ok(ctx.params[n].as_str()?.to_string())
}

/// The object array result of a routine that returns a list of objects.
fn object_array(ids: Vec<ObjectId>) -> Variable {
    let array = new_array();
    array
        .borrow_mut()
        .extend(ids.into_iter().map(Variable::Object));
    Variable::Array(array)
}

// Party and followers.

/// `SetPartyLeader(object)` (handler 0x661320): the object is stored as the leader only when it is a
/// creature (0x636180 looks it up with 0x5d58c0, which needs the creature kind). Any other object, or
/// an invalid one, leaves the leader as it was. The party order is not changed.
fn set_party_leader(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let Some(leader) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    let is_creature = world
        .object(leader)
        .is_some_and(|o| o.object_type & crate::world::object_type::CREATURE != 0);
    if is_creature {
        world.script.party_leader = Some(leader);
        // The exe's 0x636180 runs the UI update when the leader changes, which makes the leader the controlled
        // member; the port reads the controlled member (the selection) for the follow leader and the lead.
        if world.party_members().contains(&leader) {
            world.select_members(&[leader]);
        }
    }
    Ok(())
}

/// Native 0x6311a0 adjusts only a registered approval entry. The optional flag requests
/// a notification for the raw delta, independently of how much of it survives clamping.
fn adjust_follower_approval(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let delta = int_param(ctx, 1)?;
    let flag = if ctx.params.len() > 2 {
        int_param(ctx, 2)?
    } else {
        0
    };
    let id = ctx.params[0].as_object()?;
    let before = world.follower_approval(id);
    let changed = world.adjust_approval(id, delta);
    if flag != 0 && world.pool_roster().contains(&id) {
        world.raise_approval_alert(id, delta);
    }
    if changed && std::env::var_os("DAO_APPROVAL_LOG").is_some() {
        let total = world.follower_approval(id);
        eprintln!("[approval] {id:?} delta {delta} ({before} -> {total})");
    }
    Ok(())
}

/// 0x6342e0 adds a creature once, unless it is already a non-party follower or in the party pool.
fn add_non_party_follower(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let added = match super::funcs_combat::creature_param(world, ctx, 0) {
        Some(id)
            if world.game.int(id, "NonPartyFollower") == 0
                && !world.pool_roster().contains(&id) =>
        {
            world.game.set_int(id, "NonPartyFollower", 1);
            1
        }
        _ => 0,
    };
    ctx.ret = Variable::Int(added);
    Ok(())
}

fn remove_non_party_follower(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    if let Some(id) = object_param(world, ctx, 0) {
        world.game.set_int(id, "NonPartyFollower", 0);
    }
    Ok(())
}

fn get_auto_level_followers(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.game.int(GLOBAL, "AutoLevelFollowers"));
    Ok(())
}

/// `IsPartyAIEnabled(creature)` (0x66ac60 -> 0x7ad0d0): the enabled byte of the creature's tactics manager (creature
/// +0xc00), which a creature gets when it joins the party; 0 for a creature without one and for any other object.
/// The Tactics screen's switch (`World::tactics_enabled`) is that byte.
fn is_party_ai_enabled(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let enabled = object_param(world, ctx, 0).is_some_and(|id| {
        let creature = world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::CREATURE != 0);
        creature
            && (world.hero() == Some(id) || world.game.party_records.contains(&id))
            && world.tactics_enabled(id)
    });
    ctx.ret = Variable::Int(i32::from(enabled));
    Ok(())
}

/// `GetPartyPickerGUIStatus()`: the status SetPartyPickerGUIStatus stored (0 no use, 1 read only, 2 use). It was read
/// from the boolean that only records a nonzero status, so a status of 2 read back as 1 (the camp exit's close script
/// then took its read-only branch and never opened the world map).
fn get_party_picker_gui_status(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.ui().party_picker_status);
    Ok(())
}

/// `SetPrimaryControlled(object)` (0x661050): with a party, marks a creature controllable (0x6a5f40(1) stores the byte
/// +0x7f9 that SetControllable writes) and, if that creature is controllable and not in the state its vcall +0x1d0
/// reports (the port: dead), selects it alone (0x6368f0), which is what makes it the main controlled character
/// ([`get_main_controlled`]). An object that is not a creature, or not in the party, changes nothing but the flag.
fn set_primary_controlled(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let Some(id) = object_param(world, ctx, 0) {
        let creature = world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::CREATURE != 0);
        if creature {
            world.game.set_int(id, "Controllable", 1);
            if !world.is_dead(id) {
                world.select_members(&[id]);
            }
        }
    }
    Ok(())
}

/// `GetMainControlled()` (0x660ae0): the id the party recomputes from its selection (0x637220 sets the Player's +0x5c
/// to the first selected character, and keeps the old value when the selection is empty); -1 (invalid) while no
/// party exists. The port's [`World::selected_members`] is the selection, falling back to the first member of the
/// party, so this is the hero until the player or `SetPrimaryControlled` selects someone else. The engine has no hero
/// fallback of its own.
fn get_main_controlled(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Object(
        world
            .selected_members()
            .first()
            .copied()
            .unwrap_or(ObjectId::INVALID),
    );
    Ok(())
}

// Plots and the journal.

/// Handler 0x665930: the engine passes `value != 0` (a bool) to the plot manager (vcall on +0x494).
fn set_plot_actions_enabled(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let on = int_param(ctx, 0)? != 0;
    world.game.set_int(GLOBAL, "PlotActionsEnabled", on as i32);
    Ok(())
}

/// The native routine changes a registered entry, regardless of the selected set.
fn set_plot_action_state(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let action = int_param(ctx, 0)?;
    let state = int_param(ctx, 1)?;
    world.set_plot_action_state(action.into(), state);
    Ok(())
}

fn set_plot_action_count(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    world.set_plot_action_count(int_param(ctx, 0)?, int_param(ctx, 1)?);
    Ok(())
}

/// 0x665b20 starts a timer on a registered action. The active slot update at 0x6fc7b0
/// publishes the remaining fraction and delivers the configured event at completion.
fn set_plot_action_cooldown(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let action = int_param(ctx, 0)?;
    let seconds = float_param(ctx, 1)?;
    if seconds.is_finite() && seconds >= 0.0 {
        world.set_plot_action_timer(
            action,
            crate::screens_backend::armycontrol::Cooldown {
                total: seconds,
                remaining: seconds,
                event: crate::events::EventType(int_param(ctx, 2)?),
                caller: ctx.caller,
                target: ctx.params[3].as_object()?,
                script: str_param(ctx, 4)?,
            },
        );
    }
    Ok(())
}

/// 0x665ab0 → 0x6fd080 returns Health. An unknown ID returns zero, and a registered entry starts at −1.
fn get_plot_action_count(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.plot_action_count(int_param(ctx, 0)?));
    Ok(())
}

/// The `rewards` row of a plot flag (`GetPlotFlagRewardId(plot, flag)`). See `funcs_plot::flag_reward`.
fn get_plot_flag_reward_id(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let plot = str_param(ctx, 0)?;
    let flag = int_param(ctx, 1)?;
    ctx.ret = Variable::Int(super::funcs_plot::flag_reward(world, &plot, flag));
    Ok(())
}

/// A plot's summary text. The plot's text is not read (unverified), so this is empty.
fn get_plot_summary(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    str_param(ctx, 0)?;
    int_param(ctx, 1)?;
    ctx.ret = Variable::String(String::new());
    Ok(())
}

fn set_story_plot(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    world.game.journal.story_plot = Some(str_param(ctx, 0)?);
    Ok(())
}

fn remove_quest(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let quest = str_param(ctx, 0)?;
    world.game.journal.removed_quests.push(quest);
    Ok(())
}

fn close_quest_group(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let group = str_param(ctx, 0)?;
    world.close_journal_quests(&group);
    Ok(())
}

/// Handler 0x666da0 records only an event above 0 (`jle` skips 0 and negative ids) in the journal.
fn log_story_event(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let event = int_param(ctx, 0)?;
    if event > 0 {
        world.game.journal.story_events.push(event);
    }
    Ok(())
}

/// The gameplay PlotAssist option ([0xc32938]+0xa8, 0x666b10).
fn get_game_plot_assist(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.plot_assist());
    Ok(())
}

fn show_all_codex_entries(world: &mut World, _ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    world.game.set_int(GLOBAL, "CodexAllShown", 1);
    world.show_all_codex_entries();
    Ok(())
}

fn set_game_completion_percentage(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let percent = float_param(ctx, 0)?;
    world
        .game
        .set(GLOBAL, "CompletionPercent", Variable::Float(percent));
    Ok(())
}

// Strings and conversations.

/// A string from the dialogue table, or an empty string if it is not there.
fn get_string_by_string_id(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let strref = int_param(ctx, 0)?;
    let text = world.string_table_text(strref).unwrap_or_default();
    ctx.ret = Variable::String(text);
    Ok(())
}

/// The PC speaker of a conversation. The hero, until a script sets another (unverified).
fn get_pc_speaker(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Object(world.hero().unwrap_or(ObjectId::INVALID));
    Ok(())
}

// Cutscenes.

/// Start the cutscene the last LoadCutscene named. Nothing plays if it is not loaded or does not
/// parse. The app advances it with [`World::advance_cutscene`].
fn play_cutscene(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let object = object_or_invalid(world, ctx, 0);
    if let Some(name) = world.ui().cutscenes.last().cloned() {
        start_cutscene(world, &name, object);
    }
    Ok(())
}

/// Start the cutscene resref `name` (a `.cut`) for `object`, as the engine's cutscene player does
/// when `LoadCutscene` is called (REA: 0x66d230 starts the player, see ROUTINES.md 647). Nothing
/// starts if the install has no such cutscene or it does not parse.
pub(crate) fn start_cutscene(world: &mut World, name: &str, object: ObjectId) {
    world.start_cutscene_resref(name, object);
}

// Sounds and music.

fn play_sound(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let source = object_or_invalid(world, ctx, 0);
    let sound = str_param(ctx, 1)?;
    world.game.sounds.push(SoundRequest::Play { source, sound });
    Ok(())
}

fn stop_sound(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let sound = str_param(ctx, 0)?;
    world.game.sounds.push(SoundRequest::Stop { sound });
    Ok(())
}

/// `PlaySoundObject` (handler 0x65bd40, pass 599/600). The object's sound component starts its sound whether or not it
/// is `Active` (0x7c20f0 sets the playing byte and does not read the Active byte). The objects with such a
/// component are the area's `SoundList` entries (`CCSoundObject`, vtable 0xb2208c, loaded by 0x7c21c0 from `Tag`,
/// `Active`, `Sound`, `Volume`, ...). Any other object has no sound component the handler uses, so it does nothing
/// (unverified for a placeable).
fn play_sound_object(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let Some(tag) = sound_object_tag(world, ctx) {
        world.game.sounds.push(SoundRequest::PlayObject { tag });
    }
    Ok(())
}

/// `StopSoundObject` (handler 0x65bd90): 0x7c1ff0 clears the playing byte and stops the sound.
fn stop_sound_object(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let Some(tag) = sound_object_tag(world, ctx) {
        world.game.sounds.push(SoundRequest::StopObject { tag });
    }
    Ok(())
}

/// The tag of the sound object the first argument holds, if it is one.
fn sound_object_tag(world: &World, ctx: &FunctionContext<'_>) -> Option<String> {
    let id = ctx.params.first()?.as_object().ok()?;
    world.sound_object_tag(id).map(str::to_string)
}

fn stop_music(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let music = str_param(ctx, 0)?;
    world.game.sounds.push(SoundRequest::StopMusic { music });
    Ok(())
}

fn set_music_intensity(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let level = int_param(ctx, 0)?;
    world
        .game
        .sounds
        .push(SoundRequest::MusicIntensity { level });
    Ok(())
}

fn activate_sound_by_tag(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let tag = str_param(ctx, 0)?;
    let active = int_param(ctx, 1)? != 0;
    world.sound_states.insert(tag.to_ascii_lowercase(), active);
    world
        .game
        .sounds
        .push(SoundRequest::ActivateByTag { tag, active });
    Ok(())
}

fn set_music_volume_state_by_tag(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let tag = str_param(ctx, 0)?;
    let state = int_param(ctx, 1)?;
    world
        .game
        .sounds
        .push(SoundRequest::MusicVolumeState { tag, state });
    Ok(())
}

// Achievements and online statistics.

fn unlock_achievement(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let name = str_param(ctx, 0)?;
    world.unlock_achievement(&name);
    Ok(())
}

fn unlock_achievement_by_id(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let id = int_param(ctx, 0)?;
    world.unlock_achievement_by_id(id);
    Ok(())
}

/// Adds `amount` to an achievement's count; answers 1 when this call reached its target and unlocked it, else 0
/// (0x47eb30; see [`World::increment_achievement_count_by_id`]).
fn increment_achievement_count_by_id(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let id = int_param(ctx, 0)?;
    let amount = int_param(ctx, 1)?;
    ctx.ret = Variable::Int(world.increment_achievement_count_by_id(id, amount));
    Ok(())
}

fn get_achievement_count_by_id(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let id = int_param(ctx, 0)?;
    ctx.ret = Variable::Int(
        world
            .game
            .achievements
            .counts
            .get(&id)
            .copied()
            .unwrap_or(0),
    );
    Ok(())
}

fn get_has_achievement(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let name = str_param(ctx, 0)?;
    ctx.ret = Variable::Int(world.game.achievements.named.contains(&name) as i32);
    Ok(())
}

/// `ShowSpecUnlockedNotification(class)`: the notification of a specialization unlock. The banner is the notification
/// movie's `UberAlert` of type `ALERT_SPECIALIZATION` (pass 745, read from `notifications.gfx`: its entry reads
/// `.CustomIcon` and `.CustomText`, with the header `LOC_ALERT_SPECIALIZATION_UNLOCKED`; the notification area's own
/// `Alert` element has no branch for type 11, so the party alert of passes 609 to 696 drew nothing). The class row's
/// name and icon (`cla_data` `NameStrRef`, `Icon`) fill them (GUESSED: the exe's call is not traced).
/// The scripts call it right after `UnlockAchievement("SPC_*")`.
fn show_spec_unlocked_notification(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let class = int_param(ctx, 0)?;
    let (name_ref, icon) = world
        .twoda("cla_data")
        .and_then(|t| {
            // The class id is the row's ID (Awakening's start at 20000, past its row index)
            let row = t.find_row("ID", &class.to_string())?;
            Some((row.int("NameStrRef"), row.string("Icon").to_string()))
        })
        .unwrap_or_default();
    let name = world.string_table_text(name_ref).unwrap_or_default();
    world.push_uber_alert(crate::alerts::ALERT_SPECIALIZATION, &name, &icon);
    Ok(())
}

fn get_online_statistic(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let name = str_param(ctx, 0)?;
    let index = int_param(ctx, 1)?;
    ctx.ret = Variable::Float(
        world
            .game
            .online_stats
            .get(&(name, index))
            .copied()
            .unwrap_or(0.0),
    );
    Ok(())
}

/// Stores the value (the fourth argument) under the statistic name and index.
fn update_online_statistic(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let name = str_param(ctx, 0)?;
    let index = int_param(ctx, 1)?;
    let value = float_param(ctx, 3)?;
    world.game.online_stats.insert((name, index), value);
    Ok(())
}

// Game state.

fn set_game_mode(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let mode = int_param(ctx, 0)?;
    world.change_game_mode(mode);
    Ok(())
}

/// `GetGameDifficulty()` (0x654cb0): the `DifficultyLevel` client option, 1 (Normal) before anything sets it
/// ([`World::difficulty`]).
fn get_game_difficulty(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.difficulty());
    Ok(())
}

/// `GetTime()` (0x653c50): the seconds of the engine's `EC::WorldTimer` accumulator, a real-time clock that starts
/// from the session (the calendar in the save, `SavegameWorldTimerDay`/`Time`, is a separate field). The float goes
/// through 0x8e34f0, which rounds to the nearest second while `DAT_00c4dac4` is 0 (its truncating branch is not taken).
fn get_time(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.now().as_secs_f64().round() as i32);
    Ok(())
}

/// 0x666b40 returns -1 without a party. 0x69d340 advances the party's saved counter
/// by the difference between successive rounded readings of the client clock.
fn get_play_time(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.hero().map_or(-1, |_| world.played_seconds() as i32));
    Ok(())
}

/// `ToggleGamePause(1)`: a script asks the game paused. Only `module_core` calls it (pass 656: the one caller of
/// routine 188 in the install's 1872 scripts, after the AutoPauseCombat check); the front end takes the request
/// ([`World::take_pause_request`]) and pauses as Space does.
fn toggle_game_pause(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    world.game.paused = int_param(ctx, 0)? != 0;
    Ok(())
}

impl World {
    /// The Options screen's AutoPauseCombat (the exe's option byte, `GetAutoPauseCombatStatus` 0x65e520 reads it).
    pub fn set_auto_pause_combat(&mut self, on: bool) {
        self.game.set_int(GLOBAL, "AutoPauseCombat", i32::from(on));
    }

    pub fn set_plot_assist(&mut self, level: i32) {
        self.game.set_int(GLOBAL, "PlotAssist", level);
    }

    pub fn plot_assist(&self) -> i32 {
        self.game.int_set(GLOBAL, "PlotAssist").unwrap_or(1)
    }

    /// Whether a script asked the game paused since the last call (`ToggleGamePause(1)`); the request is taken.
    pub fn take_pause_request(&mut self) -> bool {
        std::mem::take(&mut self.game.paused)
    }
}

fn get_auto_pause_combat_status(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.game.int(GLOBAL, "AutoPauseCombat"));
    Ok(())
}

/// Keep a `SetAtmosphere` call: it replaces the earlier call on the same field.
fn set_atmosphere_field(world: &mut World, call: Atmosphere) {
    world.game.atmosphere.retain(|c| !c.same_field(&call));
    world.game.atmosphere.push(call);
}

fn set_atmosphere(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let kind = int_param(ctx, 0)?;
    let amount = float_param(ctx, 1)?;
    set_atmosphere_field(world, Atmosphere::Value { kind, amount });
    Ok(())
}

fn set_atmosphere_rgb(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let kind = int_param(ctx, 0)?;
    let rgb = [
        float_param(ctx, 1)?,
        float_param(ctx, 2)?,
        float_param(ctx, 3)?,
    ];
    set_atmosphere_field(world, Atmosphere::Rgb { kind, rgb });
    Ok(())
}

fn reset_atmosphere(world: &mut World, _ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    world.game.atmosphere.clear();
    Ok(())
}

fn set_cheat_used_flag(world: &mut World, _ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if world.module().is_some() {
        world.game.set_int(GLOBAL, "CheatUsed", 1);
    }
    Ok(())
}

/// Handler 0x666790 clamps the zoom to [0, 1] (`fldz`/`fld1` compares) before it passes the value to the view.
fn set_zoom_level(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let zoom = float_param(ctx, 0)?.clamp(0.0, 1.0);
    world.game.set(GLOBAL, "ZoomLevel", Variable::Float(zoom));
    Ok(())
}

/// Native 0x654ce0 reads the same graphics detail option used by area population.
fn get_graphics_detail_level(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.game.int_or(GLOBAL, "GraphicsDetail", 1));
    Ok(())
}

/// Native 0x666340 reads the current special-move display preference.
fn get_show_special_move_floaties(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.ret = Variable::Int(i32::from(world.special_move_floaties()));
    Ok(())
}

fn get_debug_helpers_enabled(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.ret = Variable::Int(0);
    Ok(())
}

/// The platform id. Handler 0x651ab0 pushes the constant 1 for every install.
fn get_platform(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(1);
    Ok(())
}

/// Native IsPRC (0x652260) consumes the arguments and returns zero.
fn is_prc(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    str_param(ctx, 0)?;
    int_param(ctx, 1)?;
    ctx.ret = Variable::Int(0);
    Ok(())
}

fn get_prc_enabled(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let name = ctx.params[0].as_str()?;
    ctx.ret = Variable::Int(i32::from(world.campaign_content.enabled.contains(name)));
    Ok(())
}

fn is_prc_available(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(i32::from(world.campaign_content.available));
    Ok(())
}

/// Downloads are not ported: none is bought.
fn buy_download(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    str_param(ctx, 0)?;
    ctx.ret = Variable::Int(0);
    Ok(())
}

/// 0x65f5f0 returns the result of the module's destination lookup (0x600a40).
/// An unknown area never enqueues the transition. A valid destination queues request 9.
fn do_area_transition(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let area = str_param(ctx, 0)?;
    let accepted = world.campaign_areas.contains(&area.to_ascii_lowercase());
    if accepted {
        record(world, "DoAreaTransition", ctx);
    }
    ctx.ret = Variable::Int(i32::from(accepted));
    Ok(())
}

/// 0x65f7c0 registers the two strings. The append routine (0x602af0) returns 1, including on duplicates.
fn link_area_mini_maps(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    record(world, "LinkAreaMiniMaps", ctx);
    let (a, b) = (str_param(ctx, 0)?, str_param(ctx, 1)?);
    let fresh = !a.is_empty() && !b.is_empty() && !world.game.minimap_linked(&a, &b);
    if fresh {
        world
            .game
            .minimap_links
            .push((a.to_ascii_lowercase(), b.to_ascii_lowercase()));
    }
    ctx.ret = Variable::Int(1);
    Ok(())
}

fn open_primary_world_map(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    world.game.map_open = true;
    record(world, "OpenPrimaryWorldMap", ctx);
    Ok(())
}

fn close_primary_world_map(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    world.game.map_open = false;
    record(world, "ClosePrimaryWorldMap", ctx);
    Ok(())
}

fn set_world_map_player_location(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    world
        .world_map_mut()
        .set_player_pin(ctx.params[0].as_object()?, ctx.params[1].as_object()?);
    Ok(())
}

/// SetWorldMapLocationStatus(object pin, int status, int = 0): the pin's state becomes `status`. The pin is the object
/// the script got from `GetObjectByTag(pin tag)` (a [`pin_handle`]), or an object whose tag names a pin. The status
/// is the second int, not a pin index: the calls in `pre100pt_generic` (`(pin, 2, 0)`, Lothering ACTIVE) and in
/// `mnp000pt_main_events` (`(pin, 6, 0)`) and the wrapper WR_SetWorldMapLocationStatus, which logs `Location:
/// GetTag(pin)` and `Status:` from the second int, were read from the disassembly. The third int is the notify flag:
/// 0 marks an ACTIVE pin as new on the map (`set_state_notified`). A pin the map does not have is not set.
fn set_world_map_location_status(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    // The raw object: a pin handle is not an object of the world, so object_param would drop it.
    let pin = ctx.params.first().and_then(|v| v.as_object().ok());
    let status = int_param(ctx, 1)?;
    let notify = ctx.params.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0);
    let index = pin.and_then(|id| match pin_index_of_handle(id) {
        Some(index) => Some(index),
        None => {
            let tag = world.object(id).map(|o| o.tag.clone())?;
            world.script.ui.world_map.pin_index_by_tag(&tag)
        }
    });
    let known = index.is_some_and(|index| {
        world
            .script
            .ui
            .world_map
            .set_state_notified(index, status, notify)
    });
    if !known {
        world.script.push_log(format!(
            "[world map] SetWorldMapLocationStatus {pin:?} {status}: no such pin"
        ));
    }
    record(world, "SetWorldMapLocationStatus", ctx);
    Ok(())
}

/// Prints the text to the script log, as PrintString does.
fn debug_print_to_screen(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = str_param(ctx, 0)?;
    world.script.push_log(format!("[screen] {text}"));
    Ok(())
}

/// Console commands are not run. The text is logged and the result is empty.
fn debug_console_command(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = str_param(ctx, 0)?;
    world.script.push_log(format!("[console] {text}"));
    ctx.ret = Variable::String(String::new());
    Ok(())
}

fn debug_spawn_script_debugger(
    _world: &mut World,
    _ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    Ok(())
}

// Stores, money and inventory sizes.

/// Creature money is stored under the creature. The amount is first; the creature is second.
/// Handler 0x66aa00: the creature lookup (0x5d58c0) comes first, so only a creature keeps the amount.
fn set_creature_money(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let amount = int_param(ctx, 0)?;
    if let Some(id) = object_param(world, ctx, 1) {
        if world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
        {
            world.game.set_int(id, "Money", amount);
        }
    }
    Ok(())
}

/// `AddCreatureMoney(amount, creature, partyFlag = 1)` (0x66ab30): the creature lookup (0x5d58c0) gates the whole call, so
/// only a creature gains the amount (added to its money component, no clamp). The third argument only drives the HUD:
/// when it and the amount are nonzero and the creature is in the party (0x631830), the party's money-gained message
/// (0x629690) runs; no script-visible state changes with it.
fn add_creature_money(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let amount = int_param(ctx, 0)?;
    if let Some(id) = object_param(world, ctx, 1) {
        if world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
        {
            let total = world.game.int(id, "Money").saturating_add(amount);
            world.game.set_int(id, "Money", total);
        }
    }
    Ok(())
}

/// Sets the inventory size of the creature in parameter 1. The size is the first argument.
/// Handler 0x66c340: the size is clamped to 1..=125; OBJECT_INVALID means the party leader (0x5d5ca0 reads the
/// party state's leader, the port's `party_leader` approximates it); only a creature takes the size.
fn set_max_inventory_size(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let size = int_param(ctx, 0)?.clamp(1, 125);
    let requested = ctx.params[1].as_object()?;
    let target = if requested == ObjectId::INVALID {
        world.party_leader()
    } else {
        object_param(world, ctx, 1)
    };
    if let Some(id) = target.filter(|&id| {
        world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
    }) {
        world.game.set_int(id, "MaxInventory", size);
    }
    Ok(())
}

/// Move carried items between holders. The stock placeable script uses this for automatic
/// harvesting, passing the container first and the creature that used it second.
fn move_all_items(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let (Some(from), Some(to)) = (object_param(world, ctx, 0), object_param(world, ctx, 1)) else {
        return Ok(());
    };
    if from == to {
        return Ok(());
    }
    world.stock_on_first_use(from);
    let from_container = world.rules.containers.contains_key(&from);
    let loot_to_party = from_container && world.party_members().contains(&to);
    let carried = world.inventory_of(from).map(|inventory| inventory.carried.clone()).unwrap_or_default();
    for item in carried {
        if world.owner_of(item) != Some(from) {
            continue;
        }
        if loot_to_party {
            if !world.take_loot_if_room(item, to) {
                break;
            }
        } else {
            world.move_item_to(item, to);
        }
    }
    Ok(())
}

// Creature flags.

// Quickslots.

/// Handler 0x66b690 looks the object up as a creature (0x5d58c0) and stores nothing for any other object.
fn set_quickslot(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let slot = int_param(ctx, 1)?;
    let kind = int_param(ctx, 2)?;
    if let Some(id) = object_param(world, ctx, 0) {
        if world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
        {
            let tag = ctx
                .params
                .get(3)
                .map(Variable::as_str)
                .transpose()?
                .unwrap_or("");
            world.place_tagged_quickslot(id, slot, kind, tag);
        }
    }
    Ok(())
}

fn get_quickslot(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let slot = int_param(ctx, 1)?;
    let kind = object_param(world, ctx, 0)
        .and_then(|id| world.game.quickslots.get(&(id, slot)).copied())
        .unwrap_or(0);
    ctx.ret = Variable::Int(kind);
    Ok(())
}

// Items: flags, stacks, visuals and properties.

/// Items have no sub-items in the rules layer, so the array is empty.
fn get_item_sub_items(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = object_array(Vec::new());
    Ok(())
}

fn get_item_visual_effects_ids(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let effects = object_param(world, ctx, 0)
        .and_then(|item| world.game.item_visuals.get(&item).cloned())
        .unwrap_or_default();
    let array = new_array();
    array
        .borrow_mut()
        .extend(effects.into_iter().map(Variable::Int));
    ctx.ret = Variable::Array(array);
    Ok(())
}

fn add_item_visual_effect(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let effect = int_param(ctx, 1)?;
    if let Some(item) = object_param(world, ctx, 0) {
        world
            .game
            .item_visuals
            .entry(item)
            .or_default()
            .push(effect);
    }
    Ok(())
}

fn remove_item_visual_effect(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let effect = int_param(ctx, 1)?;
    if let Some(item) = object_param(world, ctx, 0) {
        if let Some(list) = world.game.item_visuals.get_mut(&item) {
            list.retain(|&e| e != effect);
        }
    }
    Ok(())
}

fn remove_all_item_visual_effects(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    if let Some(item) = object_param(world, ctx, 0) {
        world.game.item_visuals.remove(&item);
    }
    Ok(())
}

/// Adds a property to an item: the property id is the second argument and the amount the third.
/// It is stored as a MODIFY_PROPERTY bonus, the form the rules layer reads. Handler 0x665290 only acts
/// when the item exists and both the property id and the amount are above zero (its checks are `0 < id`
/// and `0 < amount`). Not ported: the handler adds it only when the item's owner (item+0x4a8) is a creature
/// and helper 0x756800 accepts the pair.
fn add_item_property(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let property = int_param(ctx, 1)?;
    let amount = int_param(ctx, 2)?;
    if property <= 0 || amount <= 0 {
        return Ok(());
    }
    if let Some(item) = object_param(world, ctx, 0) {
        if let Some(record) = world.rules.items.get_mut(&item) {
            record.properties.push(ItemProperty {
                effect: MODIFY_PROPERTY,
                int0: property,
                float0: amount as f32,
                ..Default::default()
            });
        }
    }
    Ok(())
}

fn remove_item_property(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let property = int_param(ctx, 1)?;
    if let Some(item) = object_param(world, ctx, 0) {
        if let Some(record) = world.rules.items.get_mut(&item) {
            record
                .properties
                .retain(|p| !(p.effect == MODIFY_PROPERTY && p.int0 == property));
        }
    }
    Ok(())
}

/// `GetItemStat(item, stat)`: the `itemstats` value of the item's base item for `stat` (the ids of
/// `itemstatdefines`: 1 Armor, 2 Damage, 3 Defense, 4 Attack, 5 CritChanceModifier, 6
/// ArmorPenetration, 7 AbilityCostModifier, 8 MissileDeflection, 9 OptimumRange, 10 Spellpower, 11
/// RngdPenalty, 12 AttributeMod), 0 for no item. Verified: handler 0x665670 calls 0x753ce0, which
/// reads table 110 (`itemstats`) by the stat's column and multiplies by the `materialrules` (table
/// 159) cell the item's material gives: the item's `Material` (item+0x508) is a `materialtypes`
/// (table 89) row, whose `Material` column (hash 0x56bce3d9, read by 0x753c90) is the
/// `materialrules` row, and the column is the stat's `itemstatdefines` `Label` (0x7530a0). A
/// stat with no such column (Attack, Defense, RngdPenalty, AttributeMod) keeps the factor 1.
fn get_item_stat(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let stat = int_param(ctx, 1)?;
    let value = object_param(world, ctx, 0)
        .and_then(|item| world.rules.items.get(&item))
        .map_or(0.0, |record| {
            world
                .rules
                .tables()
                .item_stat_value(record.base_item, record.material, stat)
        });
    ctx.ret = Variable::Float(value);
    Ok(())
}

// Event data. The values live in the event's variables, under a key per kind and index.

fn event_key(kind: char, index: i32) -> String {
    format!("event:{kind}:{index}")
}

/// GetEventInteger: a null event gives -1, an index the event does not hold gives 0 (handler 0x650740, which
/// starts at -1 and asks the event only when it has one; the lookup 0xa5a220 returns 0 for a missing index).
fn get_event_integer(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let key = event_key('i', int_param(ctx, 1)?);
    let value =
        event_cell(&ctx.params[0]).map_or(-1, |cell| match cell.borrow().variables.get(&key) {
            Some(Variable::Int(v)) => *v,
            _ => 0,
        });
    ctx.ret = Variable::Int(value);
    Ok(())
}

fn set_event_integer(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let key = event_key('i', int_param(ctx, 1)?);
    let value = int_param(ctx, 2)?;
    if let Some(cell) = event_cell(&ctx.params[0]) {
        cell.borrow_mut().variables.set(key, Variable::Int(value));
    }
    ctx.ret = ctx.params[0].clone();
    Ok(())
}

fn get_event_float(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let key = event_key('f', int_param(ctx, 1)?);
    let value = event_cell(&ctx.params[0])
        .and_then(|cell| match cell.borrow().variables.get(&key) {
            Some(Variable::Float(v)) => Some(*v),
            _ => None,
        })
        .unwrap_or(0.0);
    ctx.ret = Variable::Float(value);
    Ok(())
}

fn set_event_float(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let key = event_key('f', int_param(ctx, 1)?);
    let value = float_param(ctx, 2)?;
    if let Some(cell) = event_cell(&ctx.params[0]) {
        cell.borrow_mut().variables.set(key, Variable::Float(value));
    }
    ctx.ret = ctx.params[0].clone();
    Ok(())
}

fn set_event_object(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let key = event_key('o', int_param(ctx, 1)?);
    let value = ctx.params[2].as_object()?;
    if let Some(cell) = event_cell(&ctx.params[0]) {
        cell.borrow_mut()
            .variables
            .set(key, Variable::Object(value));
    }
    ctx.ret = ctx.params[0].clone();
    Ok(())
}

fn get_event_string(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let key = event_key('s', int_param(ctx, 1)?);
    let value = event_string(&ctx.params[0], &key);
    ctx.ret = Variable::String(value);
    Ok(())
}

fn set_event_string(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let key = event_key('s', int_param(ctx, 1)?);
    let value = str_param(ctx, 2)?;
    if let Some(cell) = event_cell(&ctx.params[0]) {
        cell.borrow_mut()
            .variables
            .set(key, Variable::String(value));
    }
    ctx.ret = ctx.params[0].clone();
    Ok(())
}

/// `GetEventResource(event, index)` (0x659090): the event's resource list is its own vector (+0x48); a non-empty name
/// goes through the resource-name check 0x4c55f0 and is answered as the empty string when it fails: 1 to 32
/// characters of letters, digits, `_ - ( )` and space, with a dot at index 1 or later and at most three characters
/// after the last dot (a name with no dot fails).
fn get_event_resource(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let key = event_key('r', int_param(ctx, 1)?);
    let mut value = event_string(&ctx.params[0], &key);
    if !value.is_empty() && !is_resource_name(&value) {
        value.clear();
    }
    ctx.ret = Variable::String(value);
    Ok(())
}

/// The engine's resource-name check (0x4c55f0 with its second argument 0).
fn is_resource_name(name: &str) -> bool {
    let chars: Vec<char> = name.chars().collect();
    if chars.is_empty() || chars.len() > 32 {
        return false;
    }
    let mut last_dot: Option<usize> = None;
    for (i, &c) in chars.iter().enumerate() {
        if c == '.' {
            last_dot = Some(i);
        } else if !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '(' | ')' | ' ')) {
            return false;
        }
    }
    last_dot.is_some_and(|dot| dot > 0 && chars.len() - dot < 5)
}

fn set_event_resource(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let key = event_key('r', int_param(ctx, 1)?);
    let value = str_param(ctx, 2)?;
    if let Some(cell) = event_cell(&ctx.params[0]) {
        cell.borrow_mut()
            .variables
            .set(key, Variable::String(value));
    }
    ctx.ret = ctx.params[0].clone();
    Ok(())
}

/// The string under `key` in the event, or empty.
fn event_string(value: &Variable, key: &str) -> String {
    let event: Option<&RefCell<Event>> = event_cell(value);
    event
        .and_then(|cell| match cell.borrow().variables.get(key) {
            Some(Variable::String(v)) => Some(v.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

// Pure helpers.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::host::testing::invoke;
    use crate::world::test_world;

    fn s(text: &str) -> Variable {
        Variable::String(text.into())
    }

    /// Pass 774: `LinkAreaMiniMaps` links two areas' minimaps, in either order.
    #[test]
    fn linked_minimaps_are_remembered() {
        let mut world = test_world();
        let mut h = DaHost::dao(&mut world);
        invoke(
            &mut h,
            "LinkAreaMiniMaps",
            vec![s("cir200ar"), s("cir300ar")],
        );
        assert!(world.game.minimap_linked("CIR300AR", "cir200ar"));
        assert!(!world.game.minimap_linked("cir200ar", "cir400ar"));
    }

    #[test]
    fn only_registered_areas_enqueue_a_transition() {
        let mut world = test_world();
        world.campaign_areas.insert("lot100ar_lothering".into());
        let mut h = DaHost::dao(&mut world);
        for area in ["none", "None", "", "unknown_area"] {
            assert_eq!(
                invoke(&mut h, "DoAreaTransition", vec![s(area), s("none")]),
                Variable::Int(0)
            );
        }
        assert_eq!(
            invoke(
                &mut h,
                "DoAreaTransition",
                vec![s("lot100ar_lothering"), s("start")],
            ),
            Variable::Int(1)
        );
        let requests = world.take_requests();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert_eq!(requests[0].args[0], s("lot100ar_lothering"));
    }

    /// Pass 769: `SetAtmosphere` calls accumulate by field (a later call on the same field replaces the earlier), and
    /// `ResetAtmosphere` drops them.
    #[test]
    fn atmosphere_calls_accumulate_by_field_and_reset_clears_them() {
        let mut world = test_world();
        let mut h = DaHost::dao(&mut world);
        invoke(
            &mut h,
            "SetAtmosphere",
            vec![Variable::Int(24), Variable::Float(0.1)],
        );
        invoke(
            &mut h,
            "SetAtmosphere",
            vec![Variable::Int(3), Variable::Float(2.0)],
        );
        invoke(
            &mut h,
            "SetAtmosphere",
            vec![Variable::Int(24), Variable::Float(0.3)],
        );
        invoke(
            &mut h,
            "SetAtmosphereRGB",
            vec![
                Variable::Int(23),
                Variable::Float(0.1),
                Variable::Float(0.2),
                Variable::Float(0.3),
            ],
        );
        assert_eq!(
            world.game.atmosphere,
            vec![
                Atmosphere::Value {
                    kind: 3,
                    amount: 2.0
                },
                Atmosphere::Value {
                    kind: 24,
                    amount: 0.3
                },
                Atmosphere::Rgb {
                    kind: 23,
                    rgb: [0.1, 0.2, 0.3]
                },
            ]
        );
        let mut h = DaHost::dao(&mut world);
        invoke(&mut h, "ResetAtmosphere", vec![]);
        assert!(world.game.atmosphere.is_empty());
    }

    /// GetTime rounds the clock to the nearest second (0x653c50 -> 0x8e34f0 takes the rounding branch): 1.6 s is 2.
    #[test]
    fn get_time_rounds_the_clock_to_the_nearest_second() {
        let mut world = test_world();
        world.advance_time(1.6);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(invoke(&mut h, "GetTime", vec![]), Variable::Int(2));
    }

    #[test]
    fn the_party_play_clock_advances_during_pause_independently_of_the_world_timer() {
        let mut w = test_world();
        assert_eq!(
            invoke(&mut DaHost::dao(&mut w), "GetPlayTime", vec![]),
            Variable::Int(-1)
        );
        let hero = w.create_fake_pc();
        w.set_hero_for_tests(hero);
        w.play_clock = crate::events::GameClock::from_seconds(41774);
        w.tick(0.8);
        w.advance_play_time(24.0);
        w.advance_time(21600.0);
        let mut h = DaHost::dao(&mut w);
        assert_eq!(invoke(&mut h, "GetPlayTime", vec![]), Variable::Int(41799));
        assert_eq!(invoke(&mut h, "GetTime", vec![]), Variable::Int(21601));
    }

    #[test]
    fn the_party_picker_status_reads_back_what_was_set() {
        // The camp exit sets 2 (use) and the picker's close script reads it: 2 must read back as 2, not as 1
        let mut world = test_world();
        let mut h = DaHost::dao(&mut world);
        for status in [0, 1, 2] {
            invoke(
                &mut h,
                "SetPartyPickerGUIStatus",
                vec![Variable::Int(status)],
            );
            assert_eq!(
                invoke(&mut h, "GetPartyPickerGUIStatus", vec![]),
                Variable::Int(status)
            );
        }
    }

    /// 0x654cb0 reads the `DifficultyLevel` client option, whose constructor stores 1: a world nothing set the
    /// difficulty on answers Normal, not Casual (0).
    #[test]
    fn the_game_difficulty_is_normal_until_something_sets_it() {
        let mut world = test_world();
        let ask = |world: &mut World| {
            let mut h = DaHost::dao(world);
            invoke(&mut h, "GetGameDifficulty", vec![])
        };
        assert_eq!(ask(&mut world), Variable::Int(1));
        world.set_difficulty(0);
        assert_eq!(ask(&mut world), Variable::Int(0));
        world.set_difficulty(3);
        assert_eq!(ask(&mut world), Variable::Int(3));
    }

    /// 0x660ae0 answers the first selected character (the Player's +0x5c, recomputed from the selection by 0x637220),
    /// not the hero: after the player selects a companion alone, scripts that compare with GetMainControlled see it.
    /// SetPrimaryControlled (0x661050) selects its argument alone through 0x6368f0.
    #[test]
    fn the_main_controlled_character_is_the_first_selected_one() {
        let mut world = test_world();
        let ask = |world: &mut World| {
            let mut h = DaHost::dao(world);
            invoke(&mut h, "GetMainControlled", vec![])
        };
        assert_eq!(
            ask(&mut world),
            Variable::Object(ObjectId::INVALID),
            "no party yet"
        );
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let companion = world.create_fake_pc();
        world.set_party(vec![hero, companion]);
        assert_eq!(ask(&mut world), Variable::Object(hero), "the hero alone");
        world.select_members(&[companion]);
        assert_eq!(ask(&mut world), Variable::Object(companion));
        world.select_all_members();
        assert_eq!(
            ask(&mut world),
            Variable::Object(hero),
            "the first of the selection"
        );
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetPrimaryControlled",
                vec![Variable::Object(companion)],
            );
        }
        assert_eq!(ask(&mut world), Variable::Object(companion));
        assert_eq!(world.selected_members(), vec![companion]);
    }

    #[test]
    fn the_pure_helpers_convert_units_and_angles() {
        let mut world = test_world();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "HexStringToInt", vec![s("0x1F")]),
            Variable::Int(31)
        );
        assert_eq!(
            invoke(&mut h, "HexStringToInt", vec![s("zz")]),
            Variable::Int(0)
        );
        let Variable::Float(feet) = invoke(&mut h, "FeetToMeters", vec![Variable::Float(10.0)])
        else {
            panic!("FeetToMeters returns a float");
        };
        assert!((feet - 3.048).abs() < 1e-5);
        let Variable::Vector(v) = invoke(&mut h, "AngleToVector", vec![Variable::Float(90.0)])
        else {
            panic!("AngleToVector returns a vector");
        };
        // Handler 0x64f260: (-sin a, cos a, 0).
        // (the engine's degree constant is not exactly pi/180, so cos(90) is about 1e-6)
        assert!((v[0] + 1.0).abs() < 1e-5 && v[1].abs() < 1e-5);
        let Variable::Float(angle) = invoke(
            &mut h,
            "VectorToAngle",
            vec![Variable::Vector([0.0, -1.0, 0.0])],
        ) else {
            panic!("VectorToAngle returns a float");
        };
        // Handler 0x64f310: atan2(-x, y) in degrees, not wrapped to [0, 360).
        assert!((angle + 180.0).abs() < 1e-3);
        let Variable::Float(r) = invoke(&mut h, "RandomFloat", vec![]) else {
            panic!("RandomFloat returns a float");
        };
        assert!((0.0..=1.0).contains(&r));
    }

    #[test]
    fn controllable_indestructible_and_always_visible_follow_the_handlers() {
        // SetControllable (0x660ff0) acts on creatures only; IsItemIndestructible (0x66bde0) answers items only;
        // SetObjectAlwaysVisible (0x661c00) and SetControllable store `int != 0`.
        use crate::world::{object_type, Object};

        let mut world = test_world();
        let creature = world.insert(Object::new(object_type::CREATURE, "guard"));
        let item = world.insert(Object::new(object_type::ITEM, "ring"));
        let placeable = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetControllable",
                vec![Variable::Object(creature), Variable::Int(0)],
            );
            invoke(
                &mut h,
                "SetControllable",
                vec![Variable::Object(placeable), Variable::Int(0)],
            );
            assert_eq!(
                invoke(&mut h, "IsControlled", vec![Variable::Object(creature)]),
                Variable::Int(0)
            );
            invoke(
                &mut h,
                "SetItemIndestructible",
                vec![Variable::Object(creature), Variable::Int(1)],
            );
            invoke(
                &mut h,
                "SetItemIndestructible",
                vec![Variable::Object(item), Variable::Int(1)],
            );
            assert_eq!(
                invoke(
                    &mut h,
                    "IsItemIndestructible",
                    vec![Variable::Object(creature)]
                ),
                Variable::Int(0)
            );
            assert_eq!(
                invoke(&mut h, "IsItemIndestructible", vec![Variable::Object(item)]),
                Variable::Int(1)
            );
            invoke(
                &mut h,
                "SetObjectAlwaysVisible",
                vec![Variable::Object(placeable), Variable::Int(9)],
            );
            assert_eq!(invoke(&mut h, "GetPlatform", vec![]), Variable::Int(1));
        }
        assert_eq!(world.game.int(placeable, "AlwaysVisible"), 1);
    }

    #[test]
    fn is_controlled_is_membership_of_the_selected_set() {
        // Handler 0x660c90 searches the party manager's selected vector (+0x184), not the SetControllable flag: the hero
        // alone is selected at the start, so a companion is not controlled and the AI scripts run for it.
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let companion = world.create_fake_pc();
        let enemy = world.create_fake_pc();
        world.set_party(vec![hero, companion]);
        let ask = |world: &mut World, who: ObjectId| {
            let mut h = DaHost::dao(world);
            invoke(&mut h, "IsControlled", vec![Variable::Object(who)])
        };
        assert_eq!(ask(&mut world, hero), Variable::Int(1));
        assert_eq!(ask(&mut world, companion), Variable::Int(0));
        assert_eq!(ask(&mut world, enemy), Variable::Int(0));
        world.select_all_members();
        assert_eq!(ask(&mut world, companion), Variable::Int(1));
        assert_eq!(ask(&mut world, enemy), Variable::Int(0));
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetControllable",
                vec![Variable::Object(enemy), Variable::Int(1)],
            );
        }
        assert_eq!(
            ask(&mut world, enemy),
            Variable::Int(0),
            "the flag is not the selection"
        );
    }

    #[test]
    fn add_item_property_needs_a_positive_property_and_amount() {
        // Handler 0x665290 returns before any change unless the property id and the amount are both > 0.
        use crate::world::{object_type, Object};

        let mut world = test_world();
        let item = world.insert(Object::new(object_type::ITEM, "ring"));
        world
            .rules
            .items
            .insert(item, crate::rules::items::Item::default());
        {
            let mut h = DaHost::dao(&mut world);
            for (property, amount) in [(0, 3), (-1, 3), (2, 0), (2, -4)] {
                invoke(
                    &mut h,
                    "AddItemProperty",
                    vec![
                        Variable::Object(item),
                        Variable::Int(property),
                        Variable::Int(amount),
                    ],
                );
            }
        }
        assert!(world.rules.items[&item].properties.is_empty());
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "AddItemProperty",
                vec![Variable::Object(item), Variable::Int(2), Variable::Int(3)],
            );
        }
        assert_eq!(world.rules.items[&item].properties.len(), 1);
    }

    #[test]
    fn a_companion_with_approval_disabled_is_not_adjusted() {
        use crate::world::{object_type, Object};
        let mut world = test_world();
        let _hero = world.create_fake_pc();
        let companion = world.insert(Object::new(object_type::CREATURE, "alistair"));
        world.join_party(companion);
        world.set_follower_approval(companion, 10);
        let adjust = |world: &mut World, delta| {
            let mut h = DaHost::dao(world);
            invoke(
                &mut h,
                "AdjustFollowerApproval",
                vec![Variable::Object(companion), Variable::Int(delta)],
            );
        };
        adjust(&mut world, 5);
        assert_eq!(world.follower_approval(companion), 15);
        world.enable_follower_approval(companion, false);
        adjust(&mut world, 5);
        assert_eq!(world.follower_approval(companion), 0);
        world.enable_follower_approval(companion, true);
        adjust(&mut world, 5);
        assert_eq!(world.follower_approval(companion), 5);
    }

    #[test]
    fn adjust_follower_approval_adds_to_the_stored_approval() {
        // Handler 0x6610d0 adds the delta to the approval of a party member (0x6311a0 walks the party vector).
        use crate::world::{object_type, Object};

        let mut world = test_world();
        let _hero = world.create_fake_pc();
        let companion = world.insert(Object::new(object_type::CREATURE, "alistair"));
        world.join_party(companion);
        world.enable_follower_approval(companion, true);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(
                &mut h,
                "GetFollowerApproval",
                vec![Variable::Object(companion)]
            ),
            Variable::Int(0)
        );
        invoke(
            &mut h,
            "AdjustFollowerApproval",
            vec![Variable::Object(companion), Variable::Int(5)],
        );
        invoke(
            &mut h,
            "AdjustFollowerApproval",
            vec![Variable::Object(companion), Variable::Int(-2)],
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetFollowerApproval",
                vec![Variable::Object(companion)]
            ),
            Variable::Int(3)
        );
    }

    #[test]
    fn adjust_follower_approval_clamps_to_the_approval_range() {
        // Handler 0x6311a0: a sum below -99 is stored as -100, a sum of 100 or more as 100.
        use crate::world::{object_type, Object};

        let mut world = test_world();
        let _hero = world.create_fake_pc();
        let companion = world.insert(Object::new(object_type::CREATURE, "alistair"));
        world.join_party(companion);
        world.set_follower_approval(companion, 98);
        let mut h = DaHost::dao(&mut world);
        let approval = |h: &mut DaHost<'_>| {
            invoke(h, "GetFollowerApproval", vec![Variable::Object(companion)])
        };
        invoke(
            &mut h,
            "AdjustFollowerApproval",
            vec![Variable::Object(companion), Variable::Int(5)],
        );
        assert_eq!(approval(&mut h), Variable::Int(100));
        invoke(
            &mut h,
            "AdjustFollowerApproval",
            vec![Variable::Object(companion), Variable::Int(-200)],
        );
        assert_eq!(approval(&mut h), Variable::Int(-100));
        invoke(
            &mut h,
            "AdjustFollowerApproval",
            vec![Variable::Object(companion), Variable::Int(-1)],
        );
        assert_eq!(approval(&mut h), Variable::Int(-100));
        invoke(
            &mut h,
            "AdjustFollowerApproval",
            vec![Variable::Object(companion), Variable::Int(99)],
        );
        assert_eq!(approval(&mut h), Variable::Int(-1));
    }

    #[test]
    fn adjust_follower_approval_ignores_an_object_outside_the_party() {
        // Handler 0x6311a0 changes only the party-vector entry whose id is the object; the others keep their value.
        use crate::world::{object_type, Object};

        let mut world = test_world();
        let _hero = world.create_fake_pc();
        let stranger = world.insert(Object::new(object_type::CREATURE, "stranger"));
        let mut h = DaHost::dao(&mut world);
        invoke(
            &mut h,
            "AdjustFollowerApproval",
            vec![Variable::Object(stranger), Variable::Int(5)],
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetFollowerApproval",
                vec![Variable::Object(stranger)]
            ),
            Variable::Int(0)
        );
    }

    #[test]
    fn adjust_follower_approval_raises_an_alert_only_with_its_third_argument() {
        // Handler 0x6610d0 applies the change (0x6311a0) and then, only when the third argument is nonzero, calls
        // 0x6298f0 with the object and the raw delta. genpt_approval_follower passes 1; the two-argument form
        // (flag 0) changes the value and shows nothing. A non-member's change raises nothing.
        use crate::alerts::ALERT_APPROVAL;
        use crate::world::{object_type, Object};

        let mut world = test_world();
        let _hero = world.create_fake_pc();
        let companion = world.insert(Object::new(object_type::CREATURE, "alistair"));
        let stranger = world.insert(Object::new(object_type::CREATURE, "stranger"));
        world.join_party(companion);
        world.set_follower_approval(companion, 50);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "AdjustFollowerApproval",
                vec![Variable::Object(companion), Variable::Int(3)],
            );
            invoke(
                &mut h,
                "AdjustFollowerApproval",
                vec![
                    Variable::Object(companion),
                    Variable::Int(-2),
                    Variable::Int(1),
                ],
            );
            invoke(
                &mut h,
                "AdjustFollowerApproval",
                vec![
                    Variable::Object(stranger),
                    Variable::Int(5),
                    Variable::Int(1),
                ],
            );
        }
        assert_eq!(world.follower_approval(companion), 51);
        let alerts: Vec<_> = world
            .party_alerts()
            .iter()
            .map(|a| (a.kind, a.integer_arg, a.object))
            .collect();
        assert_eq!(alerts, vec![(ALERT_APPROVAL, -2, companion)]);
    }

    #[test]
    fn adjust_follower_approval_shows_the_raw_delta_even_when_the_clamp_cancels_it() {
        // 0x6298f0 takes the delta the script passed, not the change the clamp left (see the test above).
        use crate::alerts::ALERT_APPROVAL;
        use crate::world::{object_type, Object};

        let mut world = test_world();
        let _hero = world.create_fake_pc();
        let companion = world.insert(Object::new(object_type::CREATURE, "alistair"));
        world.join_party(companion);
        world.set_follower_approval(companion, 100);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "AdjustFollowerApproval",
                vec![
                    Variable::Object(companion),
                    Variable::Int(5),
                    Variable::Int(1),
                ],
            );
        }
        assert_eq!(world.follower_approval(companion), 100);
        let alerts: Vec<_> = world
            .party_alerts()
            .iter()
            .map(|a| (a.kind, a.integer_arg))
            .collect();
        assert_eq!(alerts, vec![(ALERT_APPROVAL, 5)]);
    }

    #[test]
    fn adjust_follower_approval_queues_no_sound() {
        // The notification movie plays sound_gui 108 and 109 for the alert (`alerts` header); the engine plays none.
        use crate::game_state::SoundRequest;
        use crate::world::{object_type, Object};

        let mut world = test_world();
        let _hero = world.create_fake_pc();
        let companion = world.insert(Object::new(object_type::CREATURE, "alistair"));
        world.join_party(companion);
        world.set_follower_approval(companion, 50);
        {
            let mut h = DaHost::dao(&mut world);
            for delta in [4, -9] {
                invoke(
                    &mut h,
                    "AdjustFollowerApproval",
                    vec![
                        Variable::Object(companion),
                        Variable::Int(delta),
                        Variable::Int(1),
                    ],
                );
            }
        }
        assert_eq!(world.party_alerts().len(), 1, "the alert is raised");
        assert_eq!(world.take_sound_requests(), Vec::<SoundRequest>::new());
    }

    /// Pass 662 sweep: which areas' `SoundList` hold the tags the scripts play (`PlaySoundObject` / `StopSoundObject`
    /// callers' tags the earlier passes did not find: `charge_cutscene`, the `genlock` emitters, `item_kolgrims_horn`),
    /// and how the entries' `Volume`, `Pitch`, `FadeIn`, `FadeOut` and `Active` fields are spread over the whole install.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_sound_lists_hold_the_tags_the_scripts_play() {
        use aurora::gff3::Gff3;
        use std::collections::BTreeMap;
        let mut hits = BTreeMap::<String, Vec<String>>::new();
        let (mut entries, mut pitched, mut faded) = (0, 0, 0);
        let mut pitches = BTreeMap::<String, usize>::new();
        let Some(areas) = crate::plot::install::each_resource("are", |name, data| {
            let Ok(gff) = data.map_err(|_| ()).and_then(|d| {
                Gff3::parse_expecting(&d, u32::from_be_bytes(*b"ARE ")).map_err(|_| ())
            }) else {
                return;
            };
            let top = gff.top();
            let Ok(list) = top.list("SoundList") else {
                return;
            };
            for entry in list.iter() {
                entries += 1;
                let real = |label: &str, neutral: f64| {
                    entry
                        .get_double(label)
                        .ok()
                        .flatten()
                        .is_some_and(|v| (v - neutral).abs() > 1e-6)
                };
                pitched += usize::from(real("Pitch", 1.0));
                let pitch = entry.get_double("Pitch").ok().flatten().unwrap_or(f64::NAN);
                *pitches.entry(format!("{pitch:.2}")).or_default() += 1;
                faded += usize::from(real("FadeIn", 0.0) || real("FadeOut", 0.0));
                let tag = entry.get_string("Tag").ok().flatten().unwrap_or_default();
                let lower = tag.to_ascii_lowercase();
                if lower.contains("charge_cutscene")
                    || lower.contains("genlock")
                    || lower.contains("kolgrim")
                    || lower.starts_with("emitter_")
                {
                    hits.entry(lower).or_default().push(name.to_string());
                }
            }
        }) else {
            eprintln!("DAO_PATH is not set, nothing to test");
            return;
        };
        println!(
            "{areas} areas, {entries} sound entries, {pitched} with a Pitch, {faded} with a fade"
        );
        println!("Pitch values: {pitches:?}");
        for (tag, areas) in &hits {
            println!("tag {tag}: {areas:?}");
        }
    }

    #[test]
    fn sound_objects_are_the_areas_soundlist_entries_by_tag() {
        // GetObjectByTag finds a SoundList entry's handle when no object has the tag; PlaySoundObject and
        // StopSoundObject on it queue the tag, and on any other object queue nothing.
        use crate::game_state::SoundRequest;

        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.sound_tags = vec!["amb_a".to_string(), "statue_destroy".to_string()];
        {
            let mut h = DaHost::dao(&mut world);
            let handle = invoke(
                &mut h,
                "GetObjectByTag",
                vec![Variable::String("statue_destroy".into()), Variable::Int(0)],
            );
            assert_ne!(handle, Variable::Object(ObjectId::INVALID));
            let second = invoke(
                &mut h,
                "GetObjectByTag",
                vec![Variable::String("statue_destroy".into()), Variable::Int(1)],
            );
            assert_eq!(
                second,
                Variable::Object(ObjectId::INVALID),
                "only the first"
            );
            invoke(&mut h, "PlaySoundObject", vec![Variable::Object(hero)]);
            invoke(&mut h, "PlaySoundObject", vec![handle.clone()]);
            invoke(&mut h, "StopSoundObject", vec![handle]);
        }
        assert_eq!(
            world.take_sound_requests(),
            vec![
                SoundRequest::PlayObject {
                    tag: "statue_destroy".into()
                },
                SoundRequest::StopObject {
                    tag: "statue_destroy".into()
                },
            ]
        );
    }

    #[test]
    fn set_follow_party_leader_stores_a_boolean_flag() {
        // Handler 0x65ec30 stores `int != 0` in a byte (helper 0x632a20), so the getter answers 0 or 1.
        let mut world = test_world();
        let pc = world.create_fake_pc();
        world.join_party(pc);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "GetFollowPartyLeader", vec![Variable::Object(pc)]),
            Variable::Int(1)
        );
        invoke(
            &mut h,
            "SetFollowPartyLeader",
            vec![Variable::Object(pc), Variable::Int(0)],
        );
        assert_eq!(
            invoke(&mut h, "GetFollowPartyLeader", vec![Variable::Object(pc)]),
            Variable::Int(0)
        );
        invoke(
            &mut h,
            "SetFollowPartyLeader",
            vec![Variable::Object(pc), Variable::Int(5)],
        );
        assert_eq!(
            invoke(&mut h, "GetFollowPartyLeader", vec![Variable::Object(pc)]),
            Variable::Int(1)
        );
    }

    #[test]
    fn non_party_followers_are_registered_once_independently_of_follow_settings() {
        let mut world = test_world();
        let outsider = world.create_fake_pc();
        let member = world.create_fake_pc();
        world.join_party(member);
        let item = world.insert(crate::world::Object::new(object_type::ITEM, "item"));
        let mut h = DaHost::dao(&mut world);
        let o = Variable::Object(outsider);
        invoke(
            &mut h,
            "SetFollowPartyLeader",
            vec![o.clone(), Variable::Int(0)],
        );
        assert_eq!(
            invoke(&mut h, "GetFollowPartyLeader", vec![o.clone()]),
            Variable::Int(1)
        );
        for (id, added) in [(item, 0), (member, 0), (outsider, 1), (outsider, 0)] {
            assert_eq!(
                invoke(&mut h, "AddNonPartyFollower", vec![Variable::Object(id)]),
                Variable::Int(added)
            );
        }
        invoke(&mut h, "RemoveNonPartyFollower", vec![o.clone()]);
        assert_eq!(
            invoke(&mut h, "AddNonPartyFollower", vec![o.clone()]),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(&mut h, "GetCreatureCanBeTracked", vec![o.clone()]),
            Variable::Int(1)
        );
        invoke(
            &mut h,
            "SetCreatureCanBeTracked",
            vec![o.clone(), Variable::Int(0)],
        );
        assert_eq!(
            invoke(&mut h, "GetCreatureCanBeTracked", vec![o]),
            Variable::Int(0)
        );
    }

    #[test]
    fn lock_quickslot_bar_stores_a_bool_of_the_second_argument() {
        // Handler 0x66be50, case 329: the engine passes `0 < value`.
        let mut world = test_world();
        let pc = world.create_fake_pc();
        for (value, stored) in [(5, 1), (1, 1), (0, 0), (-3, 0)] {
            {
                let mut h = DaHost::dao(&mut world);
                invoke(
                    &mut h,
                    "LockQuickslotBar",
                    vec![Variable::Object(pc), Variable::Int(value)],
                );
            }
            assert_eq!(world.game.int(pc, "QuickslotBarLocked"), stored);
        }
    }

    #[test]
    fn set_item_irremovable_keeps_a_bool_on_items_only() {
        // Handler 0x6654b0: `value != 0`, kept on an item (lookup 0x5d5870) and ignored for other objects.
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let item = world.insert(crate::world::Object::new(object_type::ITEM, "item"));
        for (value, stored) in [(7, 1), (0, 0)] {
            {
                let mut h = DaHost::dao(&mut world);
                invoke(
                    &mut h,
                    "SetItemIrremovable",
                    vec![Variable::Object(item), Variable::Int(value)],
                );
                invoke(
                    &mut h,
                    "SetItemIrremovable",
                    vec![Variable::Object(pc), Variable::Int(1)],
                );
            }
            assert_eq!(world.game.int(item, "ItemIrremovable"), stored);
            assert_eq!(world.game.int(pc, "ItemIrremovable"), 0);
        }
    }

    #[test]
    fn set_item_indestructible_keeps_a_bool_on_items_only() {
        // Handler 0x665510: as SetItemIrremovable, the flag is `value != 0` and only items keep it.
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let item = world.insert(crate::world::Object::new(object_type::ITEM, "item"));
        for (value, stored) in [(-2, 1), (0, 0)] {
            {
                let mut h = DaHost::dao(&mut world);
                invoke(
                    &mut h,
                    "SetItemIndestructible",
                    vec![Variable::Object(item), Variable::Int(value)],
                );
                invoke(
                    &mut h,
                    "SetItemIndestructible",
                    vec![Variable::Object(pc), Variable::Int(1)],
                );
            }
            assert_eq!(world.game.int(item, "ItemIndestructible"), stored);
            assert_eq!(world.game.int(pc, "ItemIndestructible"), 0);
        }
    }

    #[test]
    fn set_creature_money_keeps_the_amount_on_creatures_only() {
        // Handler 0x66aa00: the amount is the first argument; the creature lookup 0x5d58c0 gates the store.
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let item = world.insert(crate::world::Object::new(object_type::ITEM, "item"));
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetCreatureMoney",
                vec![Variable::Int(250), Variable::Object(pc)],
            );
            invoke(
                &mut h,
                "SetCreatureMoney",
                vec![Variable::Int(9), Variable::Object(item)],
            );
        }
        assert_eq!(world.game.int(pc, "Money"), 250);
        assert_eq!(world.game.int(item, "Money"), 0);
    }

    #[test]
    fn add_creature_money_adds_to_creatures_only() {
        // Handler 0x66ab30: the creature lookup (0x5d58c0) gates the whole call, like SetCreatureMoney.
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let item = world.insert(crate::world::Object::new(object_type::ITEM, "item"));
        {
            let mut h = DaHost::dao(&mut world);
            for (amount, who) in [(100, pc), (50, pc), (-30, pc), (9, item)] {
                invoke(
                    &mut h,
                    "AddCreatureMoney",
                    vec![Variable::Int(amount), Variable::Object(who)],
                );
            }
        }
        assert_eq!(world.game.int(pc, "Money"), 120);
        assert_eq!(world.game.int(item, "Money"), 0);
    }

    #[test]
    fn set_auto_level_up_is_kept_on_creatures_only() {
        // Handler 0x66b900: the creature lookup (0x5d58c0) gates the store.
        let mut world = test_world();
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        let item = world.insert(crate::world::Object::new(object_type::ITEM, "item"));
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetAutoLevelUp",
                vec![Variable::Object(pc), Variable::Int(1)],
            );
            invoke(
                &mut h,
                "SetAutoLevelUp",
                vec![Variable::Object(item), Variable::Int(1)],
            );
        }
        assert_eq!(world.game.int(pc, "AutoLevelUp"), 1);
        assert_eq!(world.game.int(item, "AutoLevelUp"), 0);
    }

    fn auto_level_up(world: &mut World, who: ObjectId) -> i32 {
        let mut h = DaHost::dao(world);
        invoke(&mut h, "GetAutoLevelUp", vec![Variable::Object(who)])
            .as_int()
            .unwrap()
    }

    fn set_auto_level_up_to(world: &mut World, who: ObjectId, value: i32) {
        let mut h = DaHost::dao(world);
        invoke(
            &mut h,
            "SetAutoLevelUp",
            vec![Variable::Object(who), Variable::Int(value)],
        );
    }

    /// The value lives in a record at the stats component's +0x1b4 (0x71a1f0 reads it, 0x719b10 writes it, both do
    /// nothing without the record). The only creator, 0x71ccd0, is called when a creature enters the active party
    /// (0x63a020), which first sets the value to the party default unless it is 2. UT_HireFollower calls
    /// SetAutoLevelUp(2) before the join, so a first hire is dropped and every real save holds 0 for its companions.
    #[test]
    fn auto_level_up_set_before_the_creature_joins_the_party_is_dropped() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        let friend = world.create_fake_pc();
        world.enter_module(hero);
        set_auto_level_up_to(&mut world, friend, 2);
        assert_eq!(auto_level_up(&mut world, friend), 0, "no record yet");
        set_follower_state_to(&mut world, friend, 1);
        assert_eq!(
            auto_level_up(&mut world, friend),
            0,
            "the join made the record with the default"
        );
        set_auto_level_up_to(&mut world, friend, 1);
        assert_eq!(
            auto_level_up(&mut world, friend),
            1,
            "now there is a record"
        );
        set_auto_level_up_to(&mut world, hero, 1);
        assert_eq!(auto_level_up(&mut world, hero), 1, "the hero has one");
    }

    /// Entering the active list again resets the value to the party default (0), unless it is 2.
    #[test]
    fn rejoining_the_active_party_resets_auto_level_up_unless_it_is_two() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        let friend = world.create_fake_pc();
        world.enter_module(hero);
        set_follower_state_to(&mut world, friend, 1);
        set_auto_level_up_to(&mut world, friend, 1);
        set_follower_state_to(&mut world, friend, 2);
        assert_eq!(auto_level_up(&mut world, friend), 1, "camp keeps it");
        set_follower_state_to(&mut world, friend, 1);
        assert_eq!(auto_level_up(&mut world, friend), 0, "a join resets it");
        set_auto_level_up_to(&mut world, friend, 2);
        set_follower_state_to(&mut world, friend, 2);
        set_follower_state_to(&mut world, friend, 1);
        assert_eq!(auto_level_up(&mut world, friend), 2, "2 is kept");
    }

    /// 0x659090 reads the event's resource list (a separate vector at event +0x48) and returns the stored name only
    /// when the resource-name check 0x4c55f0 passes: 1 to 32 characters of letters, digits, `_ - ( )` and space, and a
    /// dot at index 1 or later with at most three characters after it. Anything else is returned as the empty
    /// string. A missing index is empty too.
    #[test]
    fn get_event_resource_blanks_a_name_the_resource_check_refuses() {
        use crate::events::{Event, EventType};
        let mut world = test_world();
        let event = Variable::EngineType(Some(
            Event::new(EventType::USE, ObjectId::INVALID, ObjectId::INVALID).into_value(),
        ));
        let put_and_get = |world: &mut World, name: &str| {
            let mut h = DaHost::dao(world);
            invoke(
                &mut h,
                "SetEventResource",
                vec![
                    event.clone(),
                    Variable::Int(0),
                    Variable::String(name.to_string()),
                ],
            );
            invoke(
                &mut h,
                "GetEventResource",
                vec![event.clone(), Variable::Int(0)],
            )
        };
        let s = |v: &str| Variable::String(v.to_string());
        assert_eq!(put_and_get(&mut world, "wolf_pack.utc"), s("wolf_pack.utc"));
        assert_eq!(put_and_get(&mut world, "no_extension"), s(""), "no dot");
        assert_eq!(
            put_and_get(&mut world, "long.extension"),
            s(""),
            "extension over three characters"
        );
        assert_eq!(put_and_get(&mut world, ".utc"), s(""), "dot first");
        assert_eq!(put_and_get(&mut world, "bad/name.utc"), s(""), "slash");
        assert_eq!(
            put_and_get(&mut world, &format!("{}.utc", "a".repeat(30))),
            s(""),
            "over 32 characters"
        );
    }

    /// 0x66ac60 -> 0x7ad0d0: the creature's tactics manager (creature +0xc00, made when it joins the party, 0x6a9030
    /// from 0x63a020) and its enabled byte (+0x68, saved as `TacticsEnabled`, 1 in every party record of the real
    /// saves); a creature with no manager, and anything that is not a creature, answers 0. The Tactics screen's
    /// switch writes the byte. The port answered 1 for every object and never looked at the switch.
    #[test]
    fn is_party_ai_enabled_follows_the_tactics_switch_of_party_members_only() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        let friend = world.create_fake_pc();
        let stranger = world.create_fake_pc();
        world.enter_module(hero);
        set_follower_state_to(&mut world, friend, 1);
        let enabled = |world: &mut World, who: ObjectId| {
            let mut h = DaHost::dao(world);
            invoke(&mut h, "IsPartyAIEnabled", vec![Variable::Object(who)])
        };
        assert_eq!(enabled(&mut world, hero), Variable::Int(1));
        assert_eq!(enabled(&mut world, friend), Variable::Int(1));
        assert_eq!(
            enabled(&mut world, stranger),
            Variable::Int(0),
            "no manager"
        );
        assert_eq!(enabled(&mut world, ObjectId::INVALID), Variable::Int(0));
        world.set_tactics_enabled(friend, false);
        assert_eq!(enabled(&mut world, friend), Variable::Int(0));
    }

    #[test]
    fn set_plot_actions_enabled_stores_a_bool() {
        // Handler 0x665930: `value != 0` is passed on to the plot manager.
        let mut world = test_world();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetPlotActionsEnabled", vec![Variable::Int(-4)]);
        }
        assert_eq!(world.game.int(GLOBAL, "PlotActionsEnabled"), 1);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetPlotActionsEnabled", vec![Variable::Int(0)]);
        }
        assert_eq!(world.game.int(GLOBAL, "PlotActionsEnabled"), 0);
    }

    /// Pass 796: a cooldown runs the button's pie down from 1 to 0 over its seconds.
    #[test]
    fn a_plot_action_cooldown_runs_only_while_its_slot_is_active() {
        let mut world = test_world();
        world.script.twodas.preset(
            "plotactiondefines",
            crate::rules::tables::testing::table("ID Label ActionSet\n20001 Siege 10\n"),
        );
        world.initialize_plot_actions();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.set_plot_action_state(20001, 1);
        world.select_plot_action_set(10);
        assert_eq!(world.plot_action_cooldown(20001), 0.0);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetPlotActionCooldown",
                vec![
                    Variable::Int(20001),
                    Variable::Float(5.0),
                    Variable::Int(0),
                    Variable::Object(ObjectId::INVALID),
                    Variable::String(String::new()),
                ],
            );
        }
        assert_eq!(world.plot_action_cooldown(20001), 1.0);
        world.tick(2.0);
        assert!((world.plot_action_cooldown(20001) - 0.6).abs() < 1e-6);
        world.select_plot_action_set(0);
        world.tick(10.0);
        assert!((world.plot_action_cooldown(20001) - 0.6).abs() < 1e-6);
        world.select_plot_action_set(10);
        world.tick(3.0);
        assert_eq!(world.plot_action_cooldown(20001), 0.0);
    }

    #[test]
    fn a_plot_action_count_nobody_set_reads_minus_one() {
        // `cli400pt_city_gates` 0x5468: `count == -1` takes the action's MaxCount; a set count reads back as given.
        let mut world = test_world();
        world.script.twodas.preset(
            "plotactiondefines",
            crate::rules::tables::testing::table("ID Label ActionSet\n3 Dwarves 1\n"),
        );
        world.initialize_plot_actions();
        let mut h = DaHost::dao(&mut world);
        let count = |h: &mut _, id| invoke(h, "GetPlotActionCount", vec![Variable::Int(id)]);
        assert_eq!(count(&mut h, 3), Variable::Int(-1));
        assert_eq!(count(&mut h, 9), Variable::Int(0));
        invoke(
            &mut h,
            "SetPlotActionCount",
            vec![Variable::Int(9), Variable::Int(20)],
        );
        assert_eq!(count(&mut h, 9), Variable::Int(0));
        invoke(
            &mut h,
            "SetPlotActionCount",
            vec![Variable::Int(3), Variable::Int(50)],
        );
        assert_eq!(count(&mut h, 3), Variable::Int(50));
    }

    #[test]
    fn max_inventory_size_is_clamped_and_defaults_to_the_party_leader() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetMaxInventorySize",
                vec![Variable::Int(500), Variable::Object(pc)],
            );
        }
        assert_eq!(world.game.int(pc, "MaxInventory"), 125);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetMaxInventorySize",
                vec![Variable::Int(0), Variable::Object(pc)],
            );
        }
        assert_eq!(world.game.int(pc, "MaxInventory"), 1);
        world.enter_module(pc);
        let leader = world.party_leader().expect("the hero leads the party");
        assert_eq!(leader, pc);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetMaxInventorySize",
                vec![Variable::Int(40), Variable::Object(ObjectId::INVALID)],
            );
        }
        assert_eq!(world.game.int(leader, "MaxInventory"), 40);
    }

    #[test]
    fn sounds_are_queued_in_order_and_drained() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "PlaySound", vec![Variable::Object(pc), s("sfx_a")]);
            invoke(&mut h, "StopSound", vec![s("sfx_a")]);
            invoke(&mut h, "SetMusicIntensity", vec![Variable::Int(2)]);
        }
        assert_eq!(
            world.take_sound_requests(),
            vec![
                SoundRequest::Play {
                    source: pc,
                    sound: "sfx_a".into()
                },
                SoundRequest::Stop {
                    sound: "sfx_a".into()
                },
                SoundRequest::MusicIntensity { level: 2 },
            ]
        );
        assert!(world.take_sound_requests().is_empty());
    }

    #[test]
    fn ui_routines_record_their_arguments_for_the_app() {
        let mut world = test_world();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "ShowTutorial", vec![Variable::Int(4)]);
            invoke(
                &mut h,
                "DisplayStatusMessage",
                vec![s("hello"), Variable::Int(7)],
            );
        }
        let requests = world.take_requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].routine, "ShowTutorial");
        assert_eq!(requests[0].args, vec![Variable::Int(4)]);
        assert_eq!(requests[1].routine, "DisplayStatusMessage");
    }

    #[test]
    fn achievements_count_and_remember_unlocks() {
        let mut world = achievement_world();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "UnlockAchievement", vec![s("first")]);
            assert_eq!(
                invoke(&mut h, "GetHasAchievement", vec![s("first")]),
                Variable::Int(1)
            );
            assert_eq!(
                invoke(&mut h, "GetHasAchievement", vec![s("other")]),
                Variable::Int(0)
            );
            assert_eq!(
                invoke(
                    &mut h,
                    "IncrementAchievementCountByID",
                    vec![Variable::Int(1), Variable::Int(2)]
                ),
                Variable::Int(0)
            );
            assert_eq!(
                invoke(
                    &mut h,
                    "IncrementAchievementCountByID",
                    vec![Variable::Int(1)]
                ),
                Variable::Int(1)
            );
            assert_eq!(
                invoke(&mut h, "GetAchievementCountByID", vec![Variable::Int(1)]),
                Variable::Int(3)
            );
        }
        assert!(world.game().achievements.named.contains("first"));
    }

    /// A specialization unlock's notification is an `ALERT_SPECIALIZATION` uber banner with the class row's icon
    /// (pass 745); the hero is not needed.
    #[test]
    fn show_spec_unlocked_notification_raises_the_uber_banner_with_the_class_icon() {
        let mut world = achievement_world();
        world.script.twodas.preset(
            "cla_data",
            crate::rules::tables::testing::table(
                "ID NameStrRef Icon\n0 0 none\n1 5 classico_warrior",
            ),
        );
        let mut h = DaHost::dao(&mut world);
        invoke(
            &mut h,
            "ShowSpecUnlockedNotification",
            vec![Variable::Int(1)],
        );
        drop(h);
        let banners = world.uber_alerts();
        assert_eq!(banners.len(), 1);
        assert_eq!(banners[0].kind, crate::alerts::ALERT_SPECIALIZATION);
        assert_eq!(banners[0].custom_icon, "classico_warrior");
        assert!(world.party_alerts().is_empty());
    }

    /// The engine's achievement store, as `InitializeOfflineAchievements` (0x486b80) builds it from the table: ids 0
    /// (target 1), 1 (target 3), 2 (a row with a negative `UnlockedAt`, which the loader leaves blank).
    fn achievement_world() -> World {
        let mut world = test_world();
        world.script.twodas.preset(
            "achievements",
            crate::rules::tables::testing::table(
                "ID AchievementID UnlockedAt\n0 ACH_A 1\n1 ACH_B 3\n2 ACH_OFF -1",
            ),
        );
        world
    }

    fn has_id(h: &mut DaHost<'_>, id: i32) -> Variable {
        invoke(h, "GetHasAchievementByID", vec![Variable::Int(id)])
    }

    /// 0x47a5c0 answers 0 for an id outside the store, and 0x47dac0 does nothing for it: unlocking id 7 of a
    /// three-record store leaves it locked, and so does a negative id.
    #[test]
    fn an_achievement_id_outside_the_table_is_never_unlocked() {
        let mut world = achievement_world();
        let mut h = DaHost::dao(&mut world);
        invoke(&mut h, "UnlockAchievementByID", vec![Variable::Int(7)]);
        invoke(&mut h, "UnlockAchievementByID", vec![Variable::Int(-1)]);
        assert_eq!(has_id(&mut h, 7), Variable::Int(0));
        assert_eq!(has_id(&mut h, -1), Variable::Int(0));
        assert_eq!(
            invoke(
                &mut h,
                "IncrementAchievementCountByID",
                vec![Variable::Int(7), Variable::Int(5)]
            ),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(&mut h, "GetAchievementCountByID", vec![Variable::Int(7)]),
            Variable::Int(0)
        );
    }

    #[test]
    fn unlocking_an_achievement_id_in_the_table_sticks() {
        let mut world = achievement_world();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(has_id(&mut h, 0), Variable::Int(0));
        invoke(&mut h, "UnlockAchievementByID", vec![Variable::Int(0)]);
        assert_eq!(has_id(&mut h, 0), Variable::Int(1));
        invoke(&mut h, "UnlockAchievementByID", vec![Variable::Int(0)]);
        assert_eq!(has_id(&mut h, 0), Variable::Int(1));
        assert_eq!(has_id(&mut h, 1), Variable::Int(0));
    }

    /// 0x47eb30: the count rises by the amount, is clamped at the target (`UnlockedAt`), and the call that reaches
    /// it unlocks the record and returns 1; later calls return 0 and keep the count at the target.
    #[test]
    fn counting_an_achievement_unlocks_it_at_the_target_and_returns_one_once() {
        let mut world = achievement_world();
        let mut h = DaHost::dao(&mut world);
        let bump = |h: &mut DaHost<'_>, amount: i32| {
            invoke(
                h,
                "IncrementAchievementCountByID",
                vec![Variable::Int(1), Variable::Int(amount)],
            )
        };
        assert_eq!(bump(&mut h, 1), Variable::Int(0));
        assert_eq!(has_id(&mut h, 1), Variable::Int(0));
        assert_eq!(bump(&mut h, 1), Variable::Int(0));
        assert_eq!(bump(&mut h, 4), Variable::Int(1));
        assert_eq!(has_id(&mut h, 1), Variable::Int(1));
        assert_eq!(
            invoke(&mut h, "GetAchievementCountByID", vec![Variable::Int(1)]),
            Variable::Int(3)
        );
        assert_eq!(bump(&mut h, 1), Variable::Int(0));
        assert_eq!(
            invoke(&mut h, "GetAchievementCountByID", vec![Variable::Int(1)]),
            Variable::Int(3)
        );
    }

    /// An achievement the script unlocked by id is not unlocked again by the count reaching its target: the call
    /// that reaches the target returns 0 (the flag at +0x10c was already set).
    #[test]
    fn reaching_the_target_of_an_unlocked_achievement_returns_zero() {
        let mut world = achievement_world();
        let mut h = DaHost::dao(&mut world);
        invoke(&mut h, "UnlockAchievementByID", vec![Variable::Int(0)]);
        assert_eq!(
            invoke(
                &mut h,
                "IncrementAchievementCountByID",
                vec![Variable::Int(0), Variable::Int(1)]
            ),
            Variable::Int(0)
        );
    }

    /// A row with a negative `UnlockedAt` is a blank record: it has no name, so 0x47dac0 never unlocks it, but the
    /// count (clamped at -1) is "at its target", so 0x47eb30 still returns 1 while the flag stays clear.
    #[test]
    fn a_blank_achievement_record_cannot_be_unlocked() {
        let mut world = achievement_world();
        let mut h = DaHost::dao(&mut world);
        invoke(&mut h, "UnlockAchievementByID", vec![Variable::Int(2)]);
        assert_eq!(has_id(&mut h, 2), Variable::Int(0));
        assert_eq!(
            invoke(
                &mut h,
                "IncrementAchievementCountByID",
                vec![Variable::Int(2), Variable::Int(1)]
            ),
            Variable::Int(1)
        );
        assert_eq!(has_id(&mut h, 2), Variable::Int(0));
    }

    /// 0x47d7c0 matches the name against a record and sets that record's flag, which `GetHasAchievementByID` reads;
    /// a name no record carries does nothing to the id store.
    #[test]
    fn unlocking_by_name_unlocks_the_record_with_that_name() {
        let mut world = achievement_world();
        let mut h = DaHost::dao(&mut world);
        invoke(&mut h, "UnlockAchievement", vec![s("ACH_B")]);
        invoke(&mut h, "UnlockAchievement", vec![s("ACH_NOPE")]);
        assert_eq!(has_id(&mut h, 1), Variable::Int(1));
        assert_eq!(has_id(&mut h, 0), Variable::Int(0));
        assert_eq!(has_id(&mut h, 3), Variable::Int(0));
    }

    /// The shipped table (`achievements.gda`, 200 rows with consecutive ids): the store has 200 records, row 34
    /// needs 15 counts, rows 24 and 199 are blank records.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_shipped_achievement_table_loads() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let mut h = DaHost::dao(&mut world);
        for id in [7, 199, 200] {
            invoke(&mut h, "UnlockAchievementByID", vec![Variable::Int(id)]);
        }
        // SPC_CHAMPION; row 199 is a blank record (UnlockedAt -1); 200 is past the end
        assert_eq!(has_id(&mut h, 7), Variable::Int(1));
        assert_eq!(has_id(&mut h, 199), Variable::Int(0));
        assert_eq!(has_id(&mut h, 200), Variable::Int(0));
        let mut reached = Vec::new();
        for _ in 0..15 {
            reached.push(invoke(
                &mut h,
                "IncrementAchievementCountByID",
                vec![Variable::Int(34), Variable::Int(1)],
            ));
        }
        assert_eq!(reached[13], Variable::Int(0));
        assert_eq!(reached[14], Variable::Int(1));
        invoke(
            &mut h,
            "UnlockAchievement",
            vec![s("ACH_ADVANCE_LAST_OF_YOUR_LINE")],
        );
        assert_eq!(has_id(&mut h, 0), Variable::Int(1));
        invoke(&mut h, "UnlockAchievementByID", vec![Variable::Int(24)]);
        assert_eq!(has_id(&mut h, 24), Variable::Int(0));
    }

    fn follower_state(world: &mut World, creature: ObjectId) -> Variable {
        let mut h = DaHost::dao(world);
        invoke(&mut h, "GetFollowerState", vec![Variable::Object(creature)])
    }

    fn set_follower_state_to(world: &mut World, creature: ObjectId, state: i32) {
        let mut h = DaHost::dao(world);
        invoke(
            &mut h,
            "SetFollowerState",
            vec![Variable::Object(creature), Variable::Int(state)],
        );
    }

    /// 0x63b9a0, the state machine behind 0x65e6e0, acts on 0, 1, 2, 3, 5 and 7 only; any other value stores nothing.
    #[test]
    fn set_follower_state_ignores_values_the_state_machine_has_no_case_for() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        let friend = world.create_fake_pc();
        world.enter_module(hero);
        set_follower_state_to(&mut world, friend, 1);
        for ignored in [4, 6, 8, -1, 100] {
            set_follower_state_to(&mut world, friend, ignored);
            assert_eq!(follower_state(&mut world, friend), Variable::Int(1));
        }
        set_follower_state_to(&mut world, friend, 7);
        assert_eq!(follower_state(&mut world, friend), Variable::Int(7));
    }

    #[test]
    fn locked_active_members_join_once_and_keep_their_separate_script_lock() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        let friend = world.create_fake_pc();
        world.enter_module(hero);
        let set_lock = |world: &mut World, flag| {
            invoke(
                &mut DaHost::dao(world),
                "SetFollowerLocked",
                vec![Variable::Object(friend), Variable::Int(flag)],
            );
        };
        let get_lock = |world: &mut World| {
            invoke(
                &mut DaHost::dao(world),
                "IsFollowerLocked",
                vec![Variable::Object(friend)],
            )
        };
        set_lock(&mut world, 9);
        set_follower_state_to(&mut world, friend, 7);
        assert_eq!(world.party(), [hero, friend]);
        assert_eq!(get_lock(&mut world), Variable::Int(0));
        set_auto_level_up_to(&mut world, friend, 1);
        assert_eq!(auto_level_up(&mut world, friend), 1);
        set_lock(&mut world, -2);
        assert_eq!(get_lock(&mut world), Variable::Int(1));
        invoke(
            &mut DaHost::dao(&mut world),
            "SetFollowerSubState",
            vec![Variable::Object(friend), Variable::Int(-13)],
        );
        let saved =
            crate::save_session::member(&world.character_record(friend, false), "companion")
                .unwrap();
        assert_eq!(saved.follower_state, Some(7));
        assert_eq!(saved.follower_substate, -13);
        assert!(saved.follower_locked && saved.follow_party_leader);
        world.set_party(vec![hero, friend]);
        set_follower_state_to(&mut world, friend, 1);
        set_follower_state_to(&mut world, friend, 7);
        assert_eq!(world.party(), [hero, friend]);
        assert_eq!(get_lock(&mut world), Variable::Int(1));
        set_follower_state_to(&mut world, friend, 0);
        assert_eq!(world.party(), [hero]);
        set_follower_state_to(&mut world, friend, 7);
        assert_eq!(get_lock(&mut world), Variable::Int(0));
    }

    /// 0x6377e0 (called for 0, 2, 3 and 5) refuses while the party list holds fewer than two members, and then the
    /// state is not stored. Joining (1, 7) has no such gate.
    #[test]
    fn set_follower_state_cannot_move_the_last_member_out_of_the_party() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        let friend = world.create_fake_pc();
        world.enter_module(hero);
        // Only the hero is in the party: sending the friend to camp (2) does nothing.
        set_follower_state_to(&mut world, friend, 2);
        assert_eq!(follower_state(&mut world, friend), Variable::Int(0));
        set_follower_state_to(&mut world, friend, 1);
        assert_eq!(follower_state(&mut world, friend), Variable::Int(1));
        // Two members: now the friend can go to camp.
        set_follower_state_to(&mut world, friend, 2);
        assert_eq!(follower_state(&mut world, friend), Variable::Int(2));
    }

    /// 0x63b9a0 case 0 ends in the dismissal 0x63b8b0, which erases the member from the pool vector (party+0x244): the
    /// picker lists it no more. Going to camp (2, 3, 5) keeps it in the pool. The dismissal refuses for the player.
    #[test]
    fn dismissing_a_follower_takes_it_out_of_the_picker_pool() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        let friend = world.create_fake_pc();
        let other = world.create_fake_pc();
        world.enter_module(hero);
        world.join_party(friend);
        world.join_party(other);
        world.set_party(vec![hero, friend, other]);
        set_follower_state_to(&mut world, friend, 2);
        assert!(world.party_pool.contains(&friend), "camp keeps the pool");
        set_follower_state_to(&mut world, friend, 0);
        assert!(!world.party_pool.contains(&friend));
        assert_eq!(world.pool_members(), Vec::<ObjectId>::new());
        assert!(world.party_pool.contains(&other));
        set_follower_state_to(&mut world, hero, 0);
        assert_eq!(world.hero(), Some(hero));
    }

    #[test]
    fn a_sole_active_hero_can_dismiss_an_inactive_pool_member() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        let friend = world.create_fake_pc();
        world.enter_module(hero);
        world.join_party(friend);
        set_follower_state_to(&mut world, friend, 2);
        assert_eq!(world.party_members(), vec![hero]);
        assert_eq!(world.pool_members(), vec![friend]);

        set_follower_state_to(&mut world, friend, 0);

        assert_eq!(world.party_members(), vec![hero]);
        assert!(world.pool_members().is_empty());
        assert_eq!(follower_state(&mut world, friend), Variable::Int(0));
    }

    #[test]
    fn scripted_dismissal_leaves_a_present_follower_in_the_area() {
        use crate::world::Object;

        let mut world = test_world();
        let hero = world.create_fake_pc();
        let witness = world.insert(Object::new(object_type::CREATURE, "witness"));
        let follower = world.insert(Object::new(object_type::CREATURE, "follower"));
        let parked = world.insert(Object::new(object_type::CREATURE, "parked"));
        let hidden = world.insert(Object::new(object_type::CREATURE, "hidden"));
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.enter_module(hero);
        world.current_area = Some(area);
        world.object_mut(witness).unwrap().area = Some(area);
        for id in [follower, parked, hidden] {
            world.join_party(id);
        }
        world.object_mut(hidden).unwrap().active = false;
        set_follower_state_to(&mut world, parked, crate::party::FOLLOWER_IN_CAMP);

        set_follower_state_to(&mut world, follower, 0);
        set_follower_state_to(&mut world, parked, 0);
        set_follower_state_to(&mut world, hidden, 0);

        assert_eq!(world.party(), [hero]);
        assert_eq!(world.object(follower).unwrap().area, Some(area));
        assert_eq!(world.object(parked).unwrap().area, None);
        assert_eq!(world.object(hidden).unwrap().area, None);
        let found = invoke(
            &mut DaHost::dao(&mut world),
            "GetNearestObjectByTag",
            vec![
                Variable::Object(witness),
                s("follower"),
                Variable::Int(object_type::CREATURE as i32),
                Variable::Int(1),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Int(0),
            ],
        );
        let Variable::Array(found) = found else {
            panic!("the nearest object search must return an array");
        };
        assert_eq!(*found.borrow(), [Variable::Object(follower)]);
    }

    /// SetFollowerSubState (0x65ea50 -> 0x632880) and GetFollowerSubState (0x65e9e0 -> 0x6328e0) read and write the +4
    /// field of the entry the follower map (party+0x2ac) keeps for the creature, the same entry SetFollowerState
    /// makes (+0 is the state, 0x632810). A creature with no entry answers 0 and keeps nothing.
    #[test]
    fn the_follower_sub_state_lives_in_the_followers_entry() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        let friend = world.create_fake_pc();
        world.enter_module(hero);
        let sub_state = |world: &mut World, who: ObjectId| {
            let mut h = DaHost::dao(world);
            invoke(&mut h, "GetFollowerSubState", vec![Variable::Object(who)])
        };
        let set_sub_state = |world: &mut World, who: ObjectId, value: i32| {
            let mut h = DaHost::dao(world);
            invoke(
                &mut h,
                "SetFollowerSubState",
                vec![Variable::Object(who), Variable::Int(value)],
            );
        };
        // No entry yet: the write is dropped.
        set_sub_state(&mut world, friend, 5);
        assert_eq!(sub_state(&mut world, friend), Variable::Int(0));
        // The entry SetFollowerState makes takes it, beside the state.
        set_follower_state_to(&mut world, friend, 1);
        set_sub_state(&mut world, friend, 5);
        assert_eq!(sub_state(&mut world, friend), Variable::Int(5));
        assert_eq!(follower_state(&mut world, friend), Variable::Int(1));
        // The invalid object answers 0 (the lookup finds no entry).
        assert_eq!(sub_state(&mut world, ObjectId::INVALID), Variable::Int(0));
    }

    /// 0x63a020 needs a creature (0x5d58c0) before it stores anything.
    #[test]
    fn set_follower_state_stores_only_for_creatures() {
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let item = world.create_item(hero, "sword", "t", 1).unwrap();
        set_follower_state_to(&mut world, item, 1);
        assert_eq!(follower_state(&mut world, item), Variable::Int(0));
    }

    #[test]
    fn set_party_leader_is_kept_apart_from_the_party_order() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let friend = world.create_fake_pc();
        world.enter_module(pc);
        world.set_party(vec![pc, friend]);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetPartyLeader", vec![Variable::Object(friend)]);
            assert_eq!(
                invoke(&mut h, "GetPartyLeader", vec![]),
                Variable::Object(friend)
            );
        }
        assert_eq!(world.party_members(), vec![pc, friend]);
    }

    #[test]
    fn set_party_leader_makes_the_creature_the_controlled_member() {
        // The exe's SetPartyLeader (0x636180) changes the party's leader and, when it differs from the
        // member at the head of the party's selection, runs the UI update that makes it the one controlled.
        // The port's follow leader and the HUD's lead read the selection, so the new leader is selected too.
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let friend = world.create_fake_pc();
        world.enter_module(pc);
        world.set_party(vec![pc, friend]);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetPartyLeader", vec![Variable::Object(friend)]);
        }
        assert_eq!(world.party_leader(), Some(friend));
        assert_eq!(world.selected_members(), vec![friend]);
    }

    #[test]
    fn get_party_leader_falls_back_to_the_hero_and_set_ignores_non_creatures() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        let item = world.create_item(pc, "sword", "t", 1).unwrap();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "GetPartyLeader", vec![]),
            Variable::Object(pc)
        );
        invoke(&mut h, "SetPartyLeader", vec![Variable::Object(item)]);
        assert_eq!(
            invoke(&mut h, "GetPartyLeader", vec![]),
            Variable::Object(pc)
        );
    }

    #[test]
    fn object_flags_default_and_keep_what_was_set() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let item = world.create_item(pc, "sword", "t", 1).unwrap();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "IsItemDroppable", vec![Variable::Object(item)]),
            Variable::Int(1)
        );
        invoke(
            &mut h,
            "SetItemDroppable",
            vec![Variable::Object(item), Variable::Int(0)],
        );
        assert_eq!(
            invoke(&mut h, "IsItemDroppable", vec![Variable::Object(item)]),
            Variable::Int(0)
        );
        invoke(
            &mut h,
            "AddCreatureMoney",
            vec![Variable::Int(5), Variable::Object(pc), Variable::Int(1)],
        );
        invoke(
            &mut h,
            "AddCreatureMoney",
            vec![Variable::Int(7), Variable::Object(pc), Variable::Int(1)],
        );
        assert_eq!(
            invoke(&mut h, "GetCreatureMoney", vec![Variable::Object(pc)]),
            Variable::Int(12)
        );
    }

    #[test]
    fn item_stats_come_from_the_base_item_row() {
        use crate::rules::tables::testing::table;
        use crate::rules::tables::Tables;
        use crate::world::{object_type, Object};

        let mut world = test_world();
        world.rules.tables = Tables::from_source(|name| match name {
            "itemstats" => Some(table(
                "2DA V2.0\n\n  ID Label Attack Damage Armor CritChanceModifier AttributeMod\n \
                 2 Longsword 1.5 7 0 2 0.85\n",
            )),
            _ => None,
        });
        let sword = world.insert(Object::new(object_type::ITEM, "sword"));
        world.rules.items.insert(
            sword,
            crate::rules::items::Item {
                base_item: 2,
                ..Default::default()
            },
        );
        let bare = world.insert(Object::new(object_type::ITEM, "bare"));
        world
            .rules
            .items
            .insert(bare, crate::rules::items::Item::default());
        let mut h = DaHost::dao(&mut world);
        let stat = |h: &mut DaHost<'_>, item, stat| {
            invoke(
                h,
                "GetItemStat",
                vec![Variable::Object(item), Variable::Int(stat)],
            )
        };
        assert_eq!(stat(&mut h, sword, 2), Variable::Float(7.0));
        assert_eq!(stat(&mut h, sword, 4), Variable::Float(1.5));
        assert_eq!(stat(&mut h, sword, 5), Variable::Float(2.0));
        assert_eq!(stat(&mut h, sword, 12), Variable::Float(0.85));
        // A stat with no column, an unknown stat, and an item with no stats row give 0.
        assert_eq!(stat(&mut h, sword, 1), Variable::Float(0.0));
        assert_eq!(stat(&mut h, sword, 99), Variable::Float(0.0));
        assert_eq!(stat(&mut h, bare, 2), Variable::Float(0.0));
        // Item properties a script adds change creature properties, not the item's own stats.
        invoke(
            &mut h,
            "AddItemProperty",
            vec![Variable::Object(sword), Variable::Int(1), Variable::Int(3)],
        );
        assert_eq!(stat(&mut h, sword, 2), Variable::Float(7.0));
    }

    /// GetItemStat times the material's `materialrules` cell, and Get/SetItemMaterialType are the field it reads
    /// (pass 170: the hero's Dragonthorn longbow had 6 damage where the game has 9.6).
    #[test]
    fn item_stats_follow_the_items_material() {
        use crate::rules::tables::testing::table;
        use crate::rules::tables::Tables;

        let mut world = test_world();
        world.rules.tables = Tables::from_source(|name| match name {
            "itemstats" => Some(table(
                "2DA V2.0\n\n  ID Label Attack Damage Armor\n 20 Longbow 1.5 6 0\n",
            )),
            "itemstatdefines" => Some(table("2DA V2.0\n\n  ID Label\n 2 Damage\n")),
            "materialtypes" => Some(table("2DA V2.0\n\n  ID Label Material\n 39 Bow 14\n")),
            "materialrules" => Some(table(
                "2DA V2.0\n\n  ID Label Damage\n 14 Dragonthorn 1.6\n",
            )),
            _ => None,
        });
        let pc = world.create_fake_pc();
        let bow = world.create_item(pc, "bow", "t", 1).unwrap();
        world.rules.items.get_mut(&bow).unwrap().base_item = 20;
        let mut h = DaHost::dao(&mut world);
        let stat = |h: &mut DaHost<'_>, stat| {
            invoke(
                h,
                "GetItemStat",
                vec![Variable::Object(bow), Variable::Int(stat)],
            )
        };
        // No material: the base value.
        assert_eq!(stat(&mut h, 2), Variable::Float(6.0));
        invoke(
            &mut h,
            "SetItemMaterialType",
            vec![Variable::Object(bow), Variable::Int(39)],
        );
        assert_eq!(
            invoke(&mut h, "GetItemMaterialType", vec![Variable::Object(bow)]),
            Variable::Int(39)
        );
        assert_eq!(stat(&mut h, 2), Variable::Float(6.0 * 1.6));
    }

    #[test]
    fn tlk_text_reads_through_the_string_table() {
        let mut world = test_world();
        // No dialog.tlk in the test resources: the lookup gives an empty string.
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "GetStringByStringId", vec![Variable::Int(3)]),
            Variable::String(String::new())
        );
    }

    /// The handlers that look their object up as one kind (creature 0x5d58c0, item 0x5d5870) store and answer only
    /// for that kind, and the log routine keeps only event ids above 0 (handlers 0x66b690, 0x66a980, 0x669f20,
    /// 0x669f90, 0x65d770, 0x666da0). Also covers the zoom clamp (0x666790) and the handler-less map patch setter.
    #[test]
    fn kind_filters_and_clamps_match_the_handlers() {
        use crate::world::{object_type, Object};
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let item = world.create_item(pc, "sword", "t", 1).unwrap();
        let placeable = world.insert(Object::new(object_type::PLACEABLE, "plc"));
        let mut h = DaHost::dao(&mut world);

        // Quickslots: only a creature keeps one.
        invoke(
            &mut h,
            "SetQuickslot",
            vec![Variable::Object(item), Variable::Int(1), Variable::Int(2)],
        );
        invoke(
            &mut h,
            "SetQuickslot",
            vec![Variable::Object(pc), Variable::Int(1), Variable::Int(2)],
        );
        let quick = |h: &mut DaHost<'_>, o| {
            invoke(
                h,
                "GetQuickslot",
                vec![Variable::Object(o), Variable::Int(1)],
            )
        };
        assert_eq!(quick(&mut h, item), Variable::Int(0));
        assert_eq!(quick(&mut h, pc), Variable::Int(2));

        // Creature money: 0 for an item or a placeable, the amount for a creature.
        invoke(
            &mut h,
            "SetCreatureMoney",
            vec![Variable::Int(7), Variable::Object(item)],
        );
        invoke(
            &mut h,
            "SetCreatureMoney",
            vec![Variable::Int(9), Variable::Object(pc)],
        );
        let money =
            |h: &mut DaHost<'_>, o| invoke(h, "GetCreatureMoney", vec![Variable::Object(o)]);
        assert_eq!(money(&mut h, item), Variable::Int(0));
        assert_eq!(money(&mut h, placeable), Variable::Int(0));
        assert_eq!(money(&mut h, pc), Variable::Int(9));

        // Item material and heraldry: items only.
        invoke(
            &mut h,
            "SetItemMaterialType",
            vec![Variable::Object(item), Variable::Int(4)],
        );
        invoke(
            &mut h,
            "SetItemMaterialType",
            vec![Variable::Object(pc), Variable::Int(5)],
        );
        invoke(
            &mut h,
            "SetItemHeraldry",
            vec![Variable::Object(item), Variable::Int(6)],
        );
        invoke(
            &mut h,
            "SetItemHeraldry",
            vec![Variable::Object(pc), Variable::Int(7)],
        );
        let material =
            |h: &mut DaHost<'_>, o| invoke(h, "GetItemMaterialType", vec![Variable::Object(o)]);
        let heraldry =
            |h: &mut DaHost<'_>, o| invoke(h, "GetItemHeraldry", vec![Variable::Object(o)]);
        assert_eq!(material(&mut h, item), Variable::Int(4));
        assert_eq!(material(&mut h, pc), Variable::Int(0));
        assert_eq!(heraldry(&mut h, item), Variable::Int(6));
        assert_eq!(heraldry(&mut h, pc), Variable::Int(0));

        // LogStoryEvent records 4 and skips 0 and a negative id.
        for event in [0, -3, 4] {
            invoke(&mut h, "LogStoryEvent", vec![Variable::Int(event)]);
        }

        // SetMapPatchState stores the state that GetMapPatchState reads back.
        invoke(
            &mut h,
            "SetMapPatchState",
            vec![Variable::Object(pc), Variable::Int(3)],
        );
        assert_eq!(
            invoke(&mut h, "GetMapPatchState", vec![Variable::Object(pc)]),
            Variable::Int(3)
        );
        assert_eq!(world.game.journal.story_events, vec![4]);
    }

    /// The pin a script names by tag takes the status its second int gives (`pre100pt_generic` calls
    /// `SetWorldMapLocationStatus(pin, 2, 0)` for Lothering): the status is not a pin index.
    #[test]
    fn the_pin_named_by_tag_takes_the_second_int_as_its_status() {
        use crate::world_map::{Pin, WorldMapDef, STATE_GRAYED_OUT};
        let mut world = test_world();
        world.script.ui.world_map.primary = Some(WorldMapDef {
            name: "wide_open_world".into(),
            routes: Vec::new(),
            id: 1,
            pins: vec![
                Pin {
                    index: 0,
                    tag: "wml_wow_lothering".into(),
                    area: "lot100ar_lothering".into(),
                    state: STATE_GRAYED_OUT,
                    ..Pin::default()
                },
                Pin {
                    index: 1,
                    tag: "wml_wow_docks".into(),
                    area: "cir100ar_docks".into(),
                    state: STATE_GRAYED_OUT,
                    ..Pin::default()
                },
            ],
        });
        let pin = {
            let mut h = DaHost::dao(&mut world);
            let pin = invoke(
                &mut h,
                "GetObjectByTag",
                vec![s("wml_wow_lothering"), Variable::Int(0)],
            );
            invoke(
                &mut h,
                "SetWorldMapLocationStatus",
                vec![pin.clone(), Variable::Int(2), Variable::Int(0)],
            );
            let wide = Variable::Object(crate::world_map::map_handle("wide_open_world").unwrap());
            let fade = Variable::Object(crate::world_map::map_handle("fade_map").unwrap());
            invoke(&mut h, "SetWorldMapPlayerLocation", vec![wide, pin.clone()]);
            invoke(&mut h, "SetWorldMapPlayerLocation", vec![fade, pin.clone()]);
            pin
        };
        assert_eq!(
            world.script.ui.world_map.player_area(),
            Some("lot100ar_lothering")
        );
        assert!(!world
            .script
            .ui
            .world_map
            .player_locations
            .contains_key("fade_map"));
        assert_eq!(
            world.ui().world_map.history["wml_wow_lothering"].last_state,
            STATE_GRAYED_OUT
        );
        assert!(world.ui().world_map.history["wml_wow_lothering"].activated);
        // Rediscovering a previously activated pin does not raise a second new-location marker.
        let state = world.world_map_mut();
        state.recent.clear();
        state.set_state_notified(0, STATE_GRAYED_OUT, 0);
        state.set_state_notified(0, 2, 0);
        assert!(state.recent.is_empty());
        assert!(matches!(pin, Variable::Object(id) if id != ObjectId::INVALID));
        assert_eq!(world.script.ui.world_map.state_of(0), Some(2));
        assert_eq!(
            world.script.ui.world_map.state_of(1),
            Some(STATE_GRAYED_OUT)
        );
    }

    /// The zoom is clamped to [0, 1] (handler 0x666790).
    #[test]
    fn zoom_is_clamped_to_the_unit_range() {
        let mut world = test_world();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetZoomLevel", vec![Variable::Float(1.5)]);
        }
        assert_eq!(
            world.game.value(GLOBAL, "ZoomLevel"),
            Some(&Variable::Float(1.0))
        );
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "SetZoomLevel", vec![Variable::Float(-0.5)]);
        }
        assert_eq!(
            world.game.value(GLOBAL, "ZoomLevel"),
            Some(&Variable::Float(0.0))
        );
    }
}
