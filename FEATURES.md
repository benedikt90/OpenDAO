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

## Environment and sound

| Config key | Environment suffix | Scope |
| --- | --- | --- |
| VideoOptions.PlantTransmission | PLANT_TRANSMISSION | Backlight green authored plants with directional shadow visibility. Uses the existing wind classification. |
| VideoOptions.BrushPlants | BRUSH_PLANTS | Bend low authored plants and ground cover near the active party. |
| VideoOptions.StepRipples | STEP_RIPPLES | Perturb water normals with up to eight recent expanding rings. |
| VideoOptions.Footprints | FOOTPRINTS | Up to 64 temporary marks on soft or damp ground, fading within six seconds. |
| AudioOptions.RoomSound | ROOM_SOUND | Follow room connections. A closed door costs more than a short open detour. |
| AudioOptions.Occlusion | OCCLUSION | Attenuate and low-pass obstructed 3D voices and effects. |
| AudioOptions.StepFoley | STEP_FOLEY | Add cached synthesized water and equipment textures to the material sounds. |

Contact effects share animation contacts, the ground material, placed water and the existing rain, shelter and drying data. Enable WeatherWetness for dampness and AmbientWind for authored foliage. Spatial paths refresh every 75 ms for up to 128 emitters. Missing room geometry leaves room gain unchanged. UI and music bypass spatial filtering.

## Rendering

| Config key | Environment suffix | Scope |
| --- | --- | --- |
| VideoOptions.GTAO | GTAO | Estimate ambient occlusion from four depth slices with three steps per side. Reuses the existing contact pass. |
| VideoOptions.SunShafts | SUN_SHAFTS | Integrate sun visibility along the view ray through outdoor fog. Needs directional shadows and fog. |
| VideoOptions.HDRTone | HDR_TONE | Keep highlights in a floating-point scene target through depth of field and bloom. Roll off bright peaks before the display curve. Output remains SDR. |
| VideoOptions.MultiscaleBloom | MULTISCALE_BLOOM | Add quarter- and eighth-resolution glow to the existing half-resolution blur in areas with bloom. |
| VideoOptions.HeightBlend | HEIGHT_BLEND | Weight painted terrain overlaps by the measured relief channel within 30 m. Requires TerrainRelief and authored height data. |
| VideoOptions.SurfaceAge | SURFACE_AGE | Vary deposits in recesses of lightmapped terrain and relief materials using slope, weather and baked lighting. |
| VideoOptions.SoftParticles | SOFT_PARTICLES | Fade translucent particles over the final 18 cm before a depth intersection. Markers and receiver stains retain hard contact. |

For a controlled rendering comparison, keep the game installation, save, area, fixed timestep, camera, resolution and sample count identical. Set the desired override to 0 for a second run. Frame capture includes CPU readback, so it measures a different workload from windowed play.

## Validation and cost

Release build on Metal, 2560 × 1440, one sample per pixel, 90 frames per run with readback. These are offscreen frame times in milliseconds, including startup effects within the measured frames. They do not predict windowed FPS.

| Scene | Motion and controls | Plus environment and sound | Plus rendering |
| --- | ---: | ---: | ---: |
| Denerim tavern, movement to the bar | 19.16 | 19.44 | 22.68 |
| Denerim tavern, fixed camera | 24.04 | 24.37 | 24.26 |
| Lothering, fixed camera | 59.34 | 60.46 | 70.37 |
| Redcliffe, fixed camera | 33.63 | 44.08 | 33.84 |

Repeat runs showed considerable variation. In reverse order, Lothering took 59.82 ms with the rendering options and 55.66 ms with those options off in the same build. Redcliffe took 32.83 ms with environment and sound versus 33.00 ms without them on a repeat. Avoid attributing sub-millisecond differences to a single feature.

In a separate instrumented Redcliffe run, GTAO took 3.02–3.40 ms of GPU time. To reclaim time on a slower GPU, try `ORIGINS_GTAO=0` first. Disabling all seven rendering options produced a byte-identical Redcliffe capture to the prior build. In the tavern, motion adjustments averaged 0.06 ms of CPU time and sound path updates averaged 0.01 ms per frame. Neither test stresses a large number of simultaneous emitters.

Use the following command for the fixed camera, replacing the area with `arl100ar_redcliffe_village` or `den220ar_noble_tavern` as needed. For the tavern movement run, use a single Escape to skip the introduction. A second Escape opens the pause menu. Omit the extent and pitch and add `--play --script-input 'wait 10;escape;wait 10;key W:60'`.

```sh
DAO_SCRIPT_SEED=1 ORIGINS_FIXED_DT_MS=17 target/release/origins-engine "$DAO_PATH" \
  --config "$QUALITY_CFG" --area lot100ar_lothering --skip-videos \
  --size 2560x1440 --profile --frames 90 --screenshot view.png --extent 14 --pitch 18
```

The isolated GPU test exercises the enabled stack, particle intersections and transparent portraits at 1× and 4× MSAA. Run it separately because it changes process-wide startup flags.

```sh
cargo test --release --locked -p viewer --lib quality_stack -- --ignored --nocapture
```
