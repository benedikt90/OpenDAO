//! The tooltip channel: the attributes that the HUD movies write when the pointer rests on one of their
//! elements, and that `tooltips.gfx` reads (`ExternalInterface.call("GetValue", ...)`).
//!
//! The HUD movies (`portraits`, `quickbar`) set `GUI.TooltipText` and the `GUITooltips.*` attributes in
//! their own backend. Nothing else connects the two movies in the game's own GUI system, so the window
//! copies these names from the HUD screens to the tooltip movie each frame (`origins_engine::hud`). The names
//! are the ones the movies use (verified in their constant pools). The meaning of `TooltipType`,
//! `TooltipAnchor` and `TooltipCompare0/1` is not decoded: the values are passed on as the HUD sets them.

/// The attributes the tooltip movie reads, copied from the HUD screens.
pub const VALUES: [&str; 13] = [
    "GUI.TooltipText",
    "GUITooltips.TooltipText",
    "GUITooltips.TooltipType",
    "GUITooltips.TooltipAnchor",
    "GUITooltips.TooltipCompare0",
    "GUITooltips.TooltipCompare1",
    "GUITooltips.HostX",
    "GUITooltips.HostY",
    "GUITooltips.HostWidth",
    "GUITooltips.HostHeight",
    "GUITooltips.HostAnchor",
    "GUITooltips.MinTooltipWidth",
    "GUITooltips.MaxTooltipWidth",
];

/// The HUD movies that set tooltip attributes, in the order they are read.
pub const SOURCES: [&str; 3] = ["portraits", "quickbar", "minimap"];
