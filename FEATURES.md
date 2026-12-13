# Optional features and controls

Pass a file to `--config`. Each switch below defaults to off. Use `Key = 1` in the file or prefix the environment suffix with `ORIGINS_` and set it to 1. A value of 0 in the environment overrides the file for comparisons. Force Low Settings disables the optional video switches.

## Motion and controls

| Config key | Environment suffix | Scope |
| --- | --- | --- |
| VideoOptions.FootIK | FOOT_IK | Ground and align compatible hip, knee and ankle chains within 18 m. Steep edges, unsupported rigs and authored conversations retain authored animation. |
| VideoOptions.FootLock | FOOT_LOCK | Anchor low feet briefly during distance-driven strides. |
| VideoOptions.Inertialization | INERTIALIZATION | Ease nearby pose changes with outgoing velocity over 140 ms. |
| GameOptions.AimPreview | AIM_PREVIEW | Project area and cone edges on terrain. Orange indicates blocked or distant aim. Crosses indicate potential hostiles (red), others (green) and obstructed targets (grey). Script-specific immunity and effects still resolve at cast time. |
| GameOptions.CommandQueue | COMMAND_QUEUE | Show orders by party slot. Hold Ctrl to append movement, attacks or abilities. Backspace cancels the last pending order or an approach. Committed actions and script locks still apply. |

Use GameOptions.QueueModifier = 1 for Alt or 2 for Shift. Ctrl+F3 toggles timing during play, leaving F3 for party selection. GameOptions.InterfaceScale (0.65–2) and GameOptions.SubtitleScale (0.75–2) default to 1. GameOptions.SubtitleBackground sets opacity in percent. GameOptions.HighContrast = 1 strengthens backdrop and aim marks. GameOptions.CameraShake = 0 disables screen shake, 1 keeps full strength.

GameOptions.QuickSaveHistory = 5 keeps five prior quicksaves under `.opendao-history` (0–20, default 0). Ctrl+Quick Load (normally Ctrl+F9) loads the newest backup. Normal Quick Load still uses the current slot. New saves include companion names with the story summary.

Run `ORIGINS_RIG_AUDIT=1 origins-engine "$DAO_PATH" --area lot100ar_lothering --play --skip-videos --screenshot check.png` to sample the area's loaded scene animations before rendering. Reports unmatched clips, extreme transforms and discontinuities. This checks the loaded palettes, not every scripted combination. No screenshot is written in audit mode.
