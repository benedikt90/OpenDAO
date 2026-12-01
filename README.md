# OpenDAO

OpenDAO is an experimental open-source Rust engine for **Dragon Age: Origins**. It uses the game data from your existing installation and adds optional rendering enhancements, improved close-up lighting, and a desktop launcher. The enhancements work with the shipped assets without requiring texture packs or edits to game files.

[Build and run](#build-and-run) · [Full 2K gallery](showcase/index.html) · [Frame timings](showcase/performance/index.html)

## See the difference

Both sides use OpenDAO with the same camera and base graphics settings. The right-hand images enable the optional showcase effects together. Click any image to see the full 2560 × 1440 capture.

### Gnawed Noble Tavern

Look at the front of the bar, the floor around the Warden, and the green bottle on the counter. The enhanced view changes how nearby lights and shadows fall across the room and gives the bottle tinted transparency.

| Enhancements off | Enhancements on |
| --- | --- |
| [![Gnawed Noble Tavern with enhancements off](showcase/indoor-tavern/rust-off.png)](showcase/indoor-tavern/rust-off.png) | [![Gnawed Noble Tavern with enhancements on](showcase/indoor-tavern/rust-on.png)](showcase/indoor-tavern/rust-on.png) |

### Eamon’s dialogue

Look at the light across the speakers’ clothes and the stone arch behind them. The enhanced preset changes how the room and characters are lit. Dialogue gaze and skin scattering are active in both views.

| Enhancements off | Enhancements on |
| --- | --- |
| [![Eamon’s dialogue with enhancements off](showcase/dialogue-eamon/rust-off.png)](showcase/dialogue-eamon/rust-off.png) | [![Eamon’s dialogue with enhancements on](showcase/dialogue-eamon/rust-on.png)](showcase/dialogue-eamon/rust-on.png) |

The full gallery covers eight scenes across interiors, outdoors, dialogue, and combat. It includes the original game running through Wine at high settings alongside both Rust presets. The captures come from an earlier working revision, and the notes explain where camera framing, poses, and timing differ between engines. [Full gallery](showcase/index.html) · [Capture notes](showcase/README.md)

## What OpenDAO adds

- **Dynamic lighting and shadows.** Selected local lights can cast soft shadows that follow the poses of the player and other characters. Contact shadows help ground nearby objects. Blending between lighting probes can smooth lighting transitions as characters move.
- **More expressive close-ups.** Skin scattering softens facial lighting during dialogue. When a scene has no authored gaze, eligible speakers can look toward their conversation partner’s eyes. Optional effects add subtle shadows around the eyes and jaw, eye highlights, expression-driven wrinkle shading, and gradual focus changes in eligible shots.
- **More from the existing materials.** Backlit foliage can transmit sunlight, and coverage-preserving mipmaps help fine leaves retain their shape at a distance. Selected stone, wood, and floors can gain shallow relief inferred from existing textures. The relief changes the apparent depth of the surface while preserving its mesh and silhouette.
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

Audio defaults to the game's authored reverb presets. To add room geometry and material effects, put
`AudioOptions.DynamicReverb = 1` in the settings file passed to `--config`.

Set `VideoOptions.MaterialReflections = 1` in the same file to soften small specular highlights,
project indoor cube maps from their capture positions, and render reflections in physical mirrors.
The setting is optional and defaults to off. Mirrors use up to two cropped, reduced-resolution views
per frame.

Set `VideoOptions.AmbientWind = 1` for shared outdoor gusts in foliage, loose leaves, placed
smoke and ground mist. Exposed vegetation and ambient emitters follow the same gusts. The engine
uses the area's sky and static roof geometry to determine shelter. The setting defaults to off.

## Performance

Soft local-light shadows were the largest measured enhancement cost in the two scenes above. On an Apple M1 Max at 2560 × 1440 with the showcase effects enabled, optimizing the shadow filter reduced frame time from **25.82 to 24.91 ms** in Eamon’s dialogue and from **17.59 to 17.24 ms** in the tavern. Each figure averages four run medians. Both builds used the same shadow samples and quality setting, and the sampled high-quality image states matched.

Separately, reusing parsed character appearances cut median CPU frame time from **41.70 to 19.46 ms** at Denerim City Gates and from **39.56 to 25.36 ms** at the Landsmeet in paired replays. The bundled results cover specific scenes and hardware. Wine and OpenDAO use different timing instrumentation. [Frame timings and methodology](showcase/performance/index.html)

## Compatibility and testing

OpenDAO loads installed areas and retail saves and runs portions of the campaign, including menus, dialogue, combat, and scripted progression. Campaign branches, add-ins, combat effects, and save-state handling still have gaps. Keep a backup of any save you open in OpenDAO. The source release contains no game data or saves.

To run the workspace tests on macOS or Linux:

```sh
RUST_MIN_STACK=33554432 cargo test --locked --workspace
```

The larger test-thread stack is needed for a Flash test on macOS. Some ignored integration tests require separately supplied game data or saves.

## Credits and license

OpenDAO is licensed under the **GNU GPL version 3 or later**. Third-party dependencies retain their own licenses. [License](LICENSE)

The Rust engine was developed with **xoreos** as a reference. **Dragon Age Save Editor**, by Aleksei Tovkachev and contributors, served as a reference for save-field names and identifiers. [xoreos](https://github.com/xoreos/xoreos) · [Upstream authors](UPSTREAM-AUTHORS) · [Dragon Age Save Editor](https://github.com/AlekseiTovkachev/dragon-age-save-editor)

Dragon Age and its assets belong to their respective owners. OpenDAO is an independent project and is not affiliated with, sponsored by, or endorsed by Electronic Arts or BioWare. The showcase screenshots are captures of the commercial game, included for comparison.
