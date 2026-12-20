# OpenDAO

OpenDAO is an open-source Rust engine for **Dragon Age: Origins**. The main Origins campaign is now mostly functional and playable, from character creation and the origin stories through exploration, dialogue, combat, and quest progression. It uses data from your installed copy of the game. The engine is still in development, with known gaps in some campaign branches, add-ins, effects, and save handling.

[Build and run](#build-and-run) · [Current showcase](showcase/README.md) · [Earlier Wine comparisons](showcase/wine.html#archive) · [Frame timings](showcase/performance/index.html)

## Screenshots

The current showcase includes matched captures for live reflections, depth-aware water, ground cover, materials, and mirrors. It also includes wind in motion, room acoustics you can listen to, and updated gameplay shots. [Visual gallery](showcase/README.md) · [Capture notes](showcase/current/README.md)

| Redcliffe lake | Dalish camp |
| --- | --- |
| [![The ship and its reflection at Redcliffe](showcase/current/harbor-on.jpg)](showcase/README.md#live-boat-reflections) | [![The party in the Dalish camp](showcase/current/dalish.jpg)](showcase/README.md#gameplay) |

## What OpenDAO adds

- **Dynamic lighting and shadows.** Selected local lights can cast soft shadows that follow the poses of the player and other characters. Contact shadows help ground nearby objects. Blending between lighting probes can smooth lighting transitions as characters move.
- **More expressive close-ups.** Skin scattering softens facial lighting during dialogue. More precise depth calculations reduce flicker on faces and necks. Dialogue cameras hide foreground foliage that would obscure the speaker. When a scene has no authored gaze, eligible speakers can look toward their conversation partner’s eyes. Optional effects add subtle shadows around the eyes and jaw, eye highlights, expression-driven wrinkle shading, and gradual focus changes in eligible shots.
- **Archery and equipment.** Arrows follow the archer’s hand during the draw and fly from the release point. Characters update their visible gear when scripts change equipment. Loading a save or revisiting an area restores ammunition for both weapon sets, including projectiles the game leaves out of saves.
- **Water and outdoor life.** Optional depth-aware shallows, wind-driven ripples, live reflections, ground cover, and habitat-based leaves and insects. Shared gusts move exposed vegetation, smoke, and mist.
- **Material shading.** Optional height-map relief, wet surfaces, fabric sheen, brushed metal, skin shading, and hair and beard shading use the game's shipped assets. Indoor reflection probes and physical mirrors can also be enhanced.
- **Room acoustics.** The engine uses the game’s authored reverb presets by default. An optional mode uses room size and surface material to adapt how sound reflects and decays.
- **A native desktop launcher.** Choose an installation, campaign, save slot, and graphics configuration. The **Engine options** tab explains rendering, advanced, diagnostic, and benchmark controls. Settings are saved locally.

## Build and run

You’ll need an installed copy of **Dragon Age: Origins**, a current stable Rust toolchain, and **Python 3 with Tkinter** for the launcher. Cargo downloads the locked dependencies on the first build. Linux builds may also need ALSA development headers. This release was tested on macOS with Metal. Windows and Linux have seen less validation.

From the release folder:

```sh
cargo build --release --locked -p opendao-launcher -p origins-engine
```

Run `./target/release/opendao-launcher` on macOS or Linux, or `.\target\release\opendao-launcher.exe` on Windows. Select your **Game folder** and click **Launch game**. Choose **Save settings** to keep your selections without starting the engine. If the engine exits with an error, the launcher shows its recent output so you can copy the details.

You can also run the engine directly without Python:

```sh
./target/release/origins-engine "/path/to/DragonAgeOrigins"
./target/release/origins-engine --help
```

Optional effects are enabled in the file passed to `--config`. Set a key to `1` to enable it. Press **Ctrl+F3** in-game to show the performance overlay. See [optional features and controls](FEATURES.md).

| Effect | Config key |
| --- | --- |
| Dynamic room acoustics | `AudioOptions.DynamicReverb` |
| Material reflections and mirrors | `VideoOptions.MaterialReflections` |
| Shared wind and procedural outdoor detail | `VideoOptions.AmbientWind`, `VideoOptions.AmbientDetail` |
| Depth-aware shallows and live water reflections | `VideoOptions.EnhancedWater`, `VideoOptions.LiveWaterReflections` |
| Terrain and authored material height maps | `VideoOptions.TerrainRelief`, `VideoOptions.MaterialRelief` |
| Wetness, cloth sheen, brushed metal, and skin shading | `VideoOptions.WeatherWetness`, `VideoOptions.ClothSheen`, `VideoOptions.BrushedMetal`, `VideoOptions.SkinShading` |
| Hair and beard shading | `VideoOptions.HairShading` |

## Performance

Soft local-light shadows were the largest measured enhancement cost in the Gnawed Noble Tavern and Eamon’s dialogue. On an Apple M1 Max at 2560 × 1440 with the showcase effects enabled, optimizing the shadow filter reduced frame time from **25.82 to 24.91 ms** in Eamon’s dialogue and from **17.59 to 17.24 ms** in the tavern. Each figure averages four run medians. Both builds used the same shadow samples and quality setting, and the sampled high-quality image states matched.

Separately, reusing parsed character appearances cut median CPU frame time from **41.70 to 19.46 ms** at Denerim City Gates and from **39.56 to 25.36 ms** at the Landsmeet in paired replays. The bundled results cover specific scenes and hardware. Wine and OpenDAO use different timing instrumentation. [Frame timings and methodology](showcase/performance/index.html)

## Compatibility and testing

OpenDAO loads retail saves. Keep a backup of any save you open in the engine. The source release contains no game data or saves.

To run the workspace tests on macOS or Linux:

```sh
RUST_MIN_STACK=33554432 cargo test --locked --workspace
```

The larger test-thread stack is needed for a Flash test on macOS. Some ignored integration tests require separately supplied game data or saves.

## Credits and license

OpenDAO is licensed under the **GNU GPL version 3 or later**. Third-party dependencies retain their own licenses. [License](LICENSE)

The Rust engine was developed with **xoreos** as a reference. **Dragon Age Save Editor**, by Aleksei Tovkachev and contributors, served as a reference for save-field names and identifiers. [xoreos](https://github.com/xoreos/xoreos) · [Upstream authors](UPSTREAM-AUTHORS) · [Dragon Age Save Editor](https://github.com/AlekseiTovkachev/dragon-age-save-editor)

Dragon Age and its assets belong to their respective owners. OpenDAO is an independent project and is not affiliated with, sponsored by, or endorsed by Electronic Arts or BioWare. The showcase screenshots are captures of the commercial game, included for comparison.
