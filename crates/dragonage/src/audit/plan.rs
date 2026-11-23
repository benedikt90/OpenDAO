//! Roles and run plans: what a script is for, and the contexts to run it in.

use std::collections::BTreeSet;

use super::scan::{Analysis, Index, Ref};

/// What a script is for, from who names it and, failing that, from its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Module,
    Area,
    Creature,
    Placeable,
    Trigger,
    Item,
    ConvCondition,
    ConvAction,
    Plot,
    Ability,
    Cutscene,
    /// The shared rules scripts (`rules_core`, `ability_core`, ...).
    Rules,
    Ai,
    WorldMap,
    /// Called by other scripts, run in the context of the caller's object.
    Helper,
    /// Test, debug and console scripts (`zz_*`, `test*`, `dbg_*`, ...).
    Debug,
    Other,
}

impl Role {
    pub fn label(self) -> &'static str {
        match self {
            Role::Module => "module",
            Role::Area => "area",
            Role::Creature => "creature",
            Role::Placeable => "placeable",
            Role::Trigger => "trigger",
            Role::Item => "item",
            Role::ConvCondition => "conversation condition",
            Role::ConvAction => "conversation action",
            Role::Plot => "plot",
            Role::Ability => "ability",
            Role::Cutscene => "cutscene",
            Role::Rules => "rules",
            Role::Ai => "ai",
            Role::WorldMap => "world map",
            Role::Helper => "helper",
            Role::Debug => "debug/console",
            Role::Other => "other",
        }
    }
}

/// The roles a script has, most specific first. Never empty.
pub fn roles_of(name: &str, refs: &[Ref]) -> Vec<Role> {
    let mut roles: BTreeSet<Role> = BTreeSet::new();
    for r in refs {
        match r {
            Ref::Utc { .. } => roles.insert(Role::Creature),
            Ref::Utp { .. } => roles.insert(Role::Placeable),
            Ref::Utt { .. } => roles.insert(Role::Trigger),
            Ref::Uti { .. } => roles.insert(Role::Item),
            Ref::Are { path, .. } => roles.insert(if path.starts_with("CreatureList") {
                Role::Creature
            } else if path.starts_with("PlaceableList") {
                Role::Placeable
            } else if path.starts_with("TriggerList") {
                Role::Trigger
            } else if path.starts_with("WaypointList") {
                Role::Other
            } else {
                Role::Area
            }),
            Ref::DlgCond { .. } => roles.insert(Role::ConvCondition),
            Ref::DlgAction { .. } | Ref::DlgEnd { .. } => roles.insert(Role::ConvAction),
            Ref::Plot { .. } => roles.insert(Role::Plot),
            Ref::Cutscene { .. } => roles.insert(Role::Cutscene),
            Ref::Table { table, .. } => roles.insert(if table.starts_with("abi") {
                Role::Ability
            } else {
                Role::Other
            }),
            Ref::Campaign => roles.insert(Role::Module),
            Ref::Script { .. } => false,
        };
    }
    roles.remove(&Role::Other);
    if let Some(r) = by_name(name) {
        roles.insert(r);
    }
    if roles.is_empty() && refs.iter().any(|r| matches!(r, Ref::Script { .. })) {
        roles.insert(Role::Helper);
    }
    if roles.is_empty() {
        roles.insert(Role::Other);
    }
    roles.into_iter().collect()
}

/// The role a script's name implies, if it implies one.
pub fn by_name(name: &str) -> Option<Role> {
    let starts = |p: &str| name.starts_with(p);
    // `abc123xx_rest` style: area prefix, a kind code, an underscore.
    let kind = name.split('_').next().and_then(|head| {
        let digits = head.find(|c: char| c.is_ascii_digit())?;
        let tail = head[digits..].trim_start_matches(|c: char| c.is_ascii_digit());
        (!tail.is_empty() && tail.len() <= 3).then_some(tail.to_string())
    });
    match name {
        "module_core" => return Some(Role::Module),
        "area_core" => return Some(Role::Area),
        "creature_core" | "player_core" => return Some(Role::Creature),
        "placeable_core" => return Some(Role::Placeable),
        "trigger_core" => return Some(Role::Trigger),
        "rules_core" | "ability_core" | "aoe_core" | "merchant_core" | "plot_core"
        | "proving_core" | "combat_iteration" => return Some(Role::Rules),
        _ => {}
    }
    if starts("sp_module") {
        return Some(Role::Module);
    }
    if starts("zz_") || starts("dbg_") || starts("test") || starts("ts_") || starts("cheat") {
        return Some(Role::Debug);
    }
    if starts("wmt_") {
        return Some(Role::WorldMap);
    }
    if starts("ai_") || name == "ai" {
        return Some(Role::Ai);
    }
    if starts("spell")
        || starts("talent")
        || starts("monster_")
        || starts("trap_")
        || starts("skill_")
        || starts("gwb_")
        || starts("item_")
    {
        return Some(Role::Ability);
    }
    // Area-less plot scripts: `denpt_main`, `genpt_alistair_events`.
    let head = name.split('_').next().unwrap_or("");
    if head.len() == 5 && head.ends_with("pt") && head.bytes().all(|b| b.is_ascii_lowercase()) {
        return Some(Role::Plot);
    }
    match kind.as_deref() {
        Some("ar") => Some(Role::Area),
        Some("cr") | Some("fl") => Some(Role::Creature),
        Some("ip") | Some("lip") => Some(Role::Placeable),
        Some("tr") => Some(Role::Trigger),
        Some("pt") => Some(Role::Plot),
        Some("ev") => Some(Role::Module),
        _ => None,
    }
}

/// The event types a role's scripts are typically sent, always tried.
pub fn default_events(role: Role) -> &'static [i32] {
    match role {
        // MODULE_START, MODULE_LOAD, GAME_OBJECTS_LOADED, ENTER, EXIT, PARTY_MEMBER_ADDED,
        // PARTY_MEMBER_DROPPED, MODULE_PRE_SAVE
        Role::Module => &[19, 20, 37, 8, 9, 66, 67, 62],
        // ENTER, EXIT, HEARTBEAT2, AREALOAD pre/post/special
        Role::Area => &[8, 9, 81, 38, 39, 40],
        // SPAWN, DAMAGED, DEATH, PERCEPTION_APPEAR/DISAPPEAR, DIALOGUE, HEARTBEAT2, USE
        Role::Creature => &[3, 2, 4, 25, 26, 18, 81, 14],
        // SPAWN, USE, CLICK, DAMAGED, DEATH, INVENTORY_ADDED/REMOVED, LOCKED, UNLOCKED
        Role::Placeable => &[3, 14, 15, 2, 4, 6, 7, 22, 23],
        // ENTER, EXIT, CLICK, TRAP_TRIGGERED
        Role::Trigger => &[8, 9, 15, 16],
        // EQUIP, UNEQUIP, ITEM_ON_HIT, ITEM_ON_TEST_USABLE, INVENTORY_ADDED/REMOVED, USE
        Role::Item => &[11, 12, 65, 70, 6, 7, 14],
        Role::ConvCondition | Role::ConvAction => &[18],
        // SET_PLOT, GET_PLOT
        Role::Plot => &[27, 28],
        // pending, cast, impact (as ability_core hands them on)
        Role::Ability => &[1005, 1006, 1007],
        Role::Cutscene => &[0],
        Role::Rules => &[33, 34, 35, 36, 29, 31, 32],
        Role::Ai | Role::WorldMap | Role::Helper | Role::Debug | Role::Other => &[0],
    }
}

/// Whether `n` could be an event type that a script switches on.
fn plausible_event(n: i32) -> bool {
    (1..=110).contains(&n) || (1000..=1100).contains(&n) || (2000..=2100).contains(&n)
}

/// The events to run `analysis`'s script with in `role`: the role's usual ones that the script
/// can see (all of them when it does not switch on the event type), plus the ones it compares
/// the event type with.
pub fn events_for(role: Role, analysis: &Analysis, max: usize) -> Vec<i32> {
    let mut out: Vec<i32> = Vec::new();
    if !analysis.uses_event_type {
        // A script that never asks for the event type runs once, with the role's first event.
        return vec![default_events(role)[0]];
    }
    for &e in default_events(role) {
        out.push(e);
    }
    for &n in &analysis.compared {
        if plausible_event(n) && !out.contains(&n) {
            out.push(n);
        }
    }
    out.truncate(max);
    out
}

/// One thing to run: a script in one representative context.
#[derive(Clone, Debug)]
pub struct Plan {
    pub role: Role,
    pub kind: PlanKind,
    /// Human description of the context.
    pub label: String,
}

/// The context to build.
#[derive(Clone, Debug)]
pub enum PlanKind {
    Module,
    Area,
    /// A creature made from the blueprint, or a stock creature if none.
    Creature(Option<String>),
    Placeable(Option<String>),
    Trigger(Option<String>),
    Item(Option<String>),
    /// A conversation line: the dialog, the line, the condition/action parameter, and whether
    /// the script is the line's action (otherwise condition) or the end action (`line` is `None`).
    Line {
        dlg: String,
        line: Option<usize>,
        param: i64,
        action: bool,
    },
    Plot(String),
    /// Ability ids (`abi_base` `ID`) whose `SpellScript` is the script.
    Ability(Vec<i32>),
    Cutscene(String),
    /// The script runs as the hero with no event.
    Hero,
}

/// Pick up to `n` items spread over `items` (first, last, and between).
pub fn spread<T: Clone>(items: &[T], n: usize) -> Vec<T> {
    if items.len() <= n || n == 0 {
        return items.to_vec();
    }
    (0..n)
        .map(|i| items[i * (items.len() - 1) / (n - 1).max(1)].clone())
        .collect()
}

/// The plans for `name`.
pub fn plans_for(name: &str, index: &Index, max_contexts: usize) -> Vec<Plan> {
    let refs: &[Ref] = index.refs.get(name).map_or(&[], Vec::as_slice);
    let roles = roles_of(name, refs);
    let mut plans = Vec::new();

    for &role in &roles {
        match role {
            Role::Module => plans.push(Plan {
                role,
                kind: PlanKind::Module,
                label: "module".into(),
            }),
            Role::Area => plans.push(Plan {
                role,
                kind: PlanKind::Area,
                label: "area".into(),
            }),
            Role::Creature => {
                let bps: Vec<String> = refs
                    .iter()
                    .filter_map(|r| match r {
                        Ref::Utc { resref, .. } => Some(resref.clone()),
                        _ => None,
                    })
                    .collect();
                if bps.is_empty() {
                    plans.push(Plan {
                        role,
                        kind: PlanKind::Creature(None),
                        label: "creature (stock)".into(),
                    });
                }
                for bp in spread(&bps, max_contexts) {
                    plans.push(Plan {
                        role,
                        label: format!("utc {bp}"),
                        kind: PlanKind::Creature(Some(bp)),
                    });
                }
            }
            Role::Placeable => {
                let bps: Vec<String> = refs
                    .iter()
                    .filter_map(|r| match r {
                        Ref::Utp { resref, .. } => Some(resref.clone()),
                        _ => None,
                    })
                    .collect();
                if bps.is_empty() {
                    plans.push(Plan {
                        role,
                        kind: PlanKind::Placeable(None),
                        label: "placeable (stock)".into(),
                    });
                }
                for bp in spread(&bps, max_contexts) {
                    plans.push(Plan {
                        role,
                        label: format!("utp {bp}"),
                        kind: PlanKind::Placeable(Some(bp)),
                    });
                }
            }
            Role::Trigger => {
                let bps: Vec<String> = refs
                    .iter()
                    .filter_map(|r| match r {
                        Ref::Utt { resref, .. } => Some(resref.clone()),
                        _ => None,
                    })
                    .collect();
                if bps.is_empty() {
                    plans.push(Plan {
                        role,
                        kind: PlanKind::Trigger(None),
                        label: "trigger (stock)".into(),
                    });
                }
                for bp in spread(&bps, max_contexts) {
                    plans.push(Plan {
                        role,
                        label: format!("utt {bp}"),
                        kind: PlanKind::Trigger(Some(bp)),
                    });
                }
            }
            Role::Item => {
                let bps: Vec<String> = refs
                    .iter()
                    .filter_map(|r| match r {
                        Ref::Uti { resref, .. } => Some(resref.clone()),
                        _ => None,
                    })
                    .collect();
                if bps.is_empty() {
                    plans.push(Plan {
                        role,
                        kind: PlanKind::Item(None),
                        label: "item (stock)".into(),
                    });
                }
                for bp in spread(&bps, max_contexts) {
                    plans.push(Plan {
                        role,
                        label: format!("uti {bp}"),
                        kind: PlanKind::Item(Some(bp)),
                    });
                }
            }
            Role::ConvCondition | Role::ConvAction => {
                let mut lines: Vec<(String, Option<usize>, i64, bool)> = Vec::new();
                for r in refs {
                    match r {
                        Ref::DlgCond { dlg, line, param } if role == Role::ConvCondition => {
                            lines.push((dlg.clone(), Some(*line), *param, false))
                        }
                        Ref::DlgAction { dlg, line, param } if role == Role::ConvAction => {
                            lines.push((dlg.clone(), Some(*line), *param, true))
                        }
                        Ref::DlgEnd { dlg } if role == Role::ConvAction => {
                            lines.push((dlg.clone(), None, 0, true))
                        }
                        _ => {}
                    }
                }
                for (dlg, line, param, action) in spread(&lines, max_contexts + 2) {
                    plans.push(Plan {
                        role,
                        label: match line {
                            Some(l) => format!("dlg {dlg} line {l}"),
                            None => format!("dlg {dlg} end"),
                        },
                        kind: PlanKind::Line {
                            dlg,
                            line,
                            param,
                            action,
                        },
                    });
                }
            }
            Role::Plot => {
                let plos: Vec<String> = refs
                    .iter()
                    .filter_map(|r| match r {
                        Ref::Plot { plo } => Some(plo.clone()),
                        _ => None,
                    })
                    .collect();
                if plos.is_empty() {
                    plans.push(Plan {
                        role,
                        kind: PlanKind::Hero,
                        label: "plot (no plo names it)".into(),
                    });
                }
                for plo in spread(&plos, max_contexts) {
                    plans.push(Plan {
                        role,
                        label: format!("plo {plo}"),
                        kind: PlanKind::Plot(plo),
                    });
                }
            }
            Role::Ability => {
                let ids: Vec<i32> = refs
                    .iter()
                    .filter_map(|r| match r {
                        Ref::Table { table, id, .. } if table.starts_with("abi") => Some(*id),
                        _ => None,
                    })
                    .collect();
                plans.push(Plan {
                    role,
                    label: format!("abilities x{}", ids.len()),
                    kind: PlanKind::Ability(ids),
                });
            }
            Role::Cutscene => {
                let cuts: Vec<String> = refs
                    .iter()
                    .filter_map(|r| match r {
                        Ref::Cutscene { cut } => Some(cut.clone()),
                        _ => None,
                    })
                    .collect();
                for cut in spread(&cuts, max_contexts) {
                    plans.push(Plan {
                        role,
                        label: format!("cut {cut}"),
                        kind: PlanKind::Cutscene(cut),
                    });
                }
            }
            Role::Rules | Role::Ai => plans.push(Plan {
                role,
                kind: PlanKind::Creature(None),
                label: "creature (stock)".into(),
            }),
            Role::WorldMap => plans.push(Plan {
                role,
                kind: PlanKind::Trigger(None),
                label: "trigger (stock)".into(),
            }),
            Role::Helper | Role::Debug | Role::Other => plans.push(Plan {
                role,
                kind: PlanKind::Hero,
                label: "hero".into(),
            }),
        }
    }
    plans
}
