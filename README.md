# OpenDAO

OpenDAO is an experimental, GPL-3.0-or-later Rust engine for Dragon Age: Origins. It reads an existing installation's game data; it does not include the game. The project implements parts of the campaign, menus, saves, rendering, audio, and scripting, but game behavior and visual fidelity remain incomplete. Keep backups of saves, especially before using them in either engine. Dragon Age II support is limited to installation inspection.

## Build and run

The engine executable and Cargo package retain the name `origins-engine`; existing commands, configuration, and save locations are unchanged by the OpenDAO name.

Install a current stable Rust toolchain, then build the launcher and engine from this directory:

```sh
cargo build --release --locked -p opendao-launcher -p origins-engine
./target/release/opendao-launcher
```

On Windows, run `target\release\opendao-launcher.exe`. The launcher opens a native window using Python 3 with Tkinter; both must be installed. Select the installed game folder and choose **Launch game**. The **Game** tab also offers a save folder and video skipping; **More options** contains campaign, save slot, area, camera, HUD, graphics and audio configuration, and additional arguments. Choose **Save settings** to retain selections without launching. The launcher looks for `origins-engine` beside itself; its player executable field can point elsewhere. If the game folder is blank, the engine can use `DAO_PATH`. Keep both executables together when copying a build to another location. The launcher and engine do not include game data.

Launcher settings are stored separately from the engine: `~/Library/Application Support/OpenDAO/launcher.conf` on macOS, `%APPDATA%/OpenDAO/launcher.conf` on Windows, and `$XDG_CONFIG_HOME/OpenDAO/launcher.conf` (or `~/.config/OpenDAO/launcher.conf`) on Linux. A malformed settings file is reported and left intact.

To run the engine directly instead:

```sh
cargo build --release --locked -p origins-engine
./target/release/origins-engine /path/to/DragonAgeOrigins
# or: DAO_PATH=/path/to/DragonAgeOrigins ./target/release/origins-engine
./target/release/origins-engine --help
```

Windows uses `target\release\origins-engine.exe`. The game directory must contain the installed resource files. A working graphics driver and audio device are needed for interactive play. Platform-specific build dependencies may be required (on Linux, ALSA development headers and libraries are typically needed). The player has been developed and exercised on macOS with Metal; other platforms and drivers are not equally validated. Cargo downloads its locked dependencies from crates.io on the first build; subsequent offline builds require those dependencies already in the local Cargo cache.

The program opens the start menu without additional options. `--skip-videos` skips introductory movies; `--area RESREF --screenshot out.png` renders an area offscreen. `--help` lists additional options. `DAO_SAVES` points to a folder containing `Slot_*` directories for `--load`. Runtime diagnostic and rendering environment variables use the `ORIGINS_` prefix.

### Launcher engine controls

The launcher's **Engine options** tab exposes engine environment overrides grouped by rendering,
advanced controls, and diagnostics. Each control starts at **Default**: the launcher leaves the
existing environment untouched, so the engine uses an inherited value if present, otherwise its
own default. Explicit settings apply only to the launched process. For controls that are enabled
by the mere presence of a variable, **Off** removes that variable from the launched process;
other switches send `0` or `1`. Numeric, text, and path controls accept the formats described in
the launcher. Some effects also depend on other controls or in-game graphics options.

The registry is maintained in `crates/launcher/src/features.rs`. Run
`python3 crates/launcher/scripts/audit_features.py` from this directory to check the engine's environment
literals against it. The audit explicitly excludes installation, save, settings, and screenshot
paths managed elsewhere, as well as literals used only by tests, resource identifiers, and
specialized offline harnesses; its exclusion list records their names. Benchmark-only controls require a player built with the `bench_skin` feature and an offscreen `--screenshot` run; stock builds ignore them. Standard operating-system environment variables are outside the engine feature registry.

## Migrating from the earlier Rust port

The executable and Cargo package are now named `origins-engine`. Rename any `XOREOS_` environment switches to `ORIGINS_` (the suffix is unchanged). Default saves now live under `origins_engine/Dragon Age`: on macOS in `~/Library/Application Support`, on Windows under `%APPDATA%`, and on other systems under `$XDG_DATA_HOME` or `~/.local/share`. To bring existing saves forward, close the old player, ensure any interrupted save operation has been recovered, back up its `xoreos/Dragon Age` directory, and copy its contents into `origins_engine/Dragon Age` under the same platform data root. Saves explicitly selected via `DAO_SAVES` do not need moving. This rename also changes internal transaction-file names, so resolve interrupted writes with the old player first.

## Showcase and limitations

The [comparison gallery](showcase/README.md) shows eight selected cases and explains how the images were made and where comparisons are approximate. Screenshots contain game visuals and are included for illustration; the game files themselves are not included. This is work in progress: scripts, progression, saves, effects and rendering have known gaps, and a successful scenario does not establish complete campaign compatibility.

To run the workspace tests, use a larger test-thread stack:

```sh
RUST_MIN_STACK=33554432 cargo test --locked --workspace
```

The Flash budget test hit the default stack limit on macOS. Some ignored tests require external inputs, including game installations or saves.

The `gaps` directory contains two small test fixtures required to compile tests. Some optional developer diagnostics and ignored integration tests refer to historical development evidence or privately supplied game installations and saves; those inputs are not included in this release.

## Credits and license

This Rust engine was developed with the [xoreos project](https://github.com/xoreos/xoreos) as a reference. Its upstream authors and contributors are credited in [UPSTREAM-AUTHORS](UPSTREAM-AUTHORS). [Dragon Age Save Editor](https://github.com/AlekseiTovkachev/dragon-age-save-editor), by Aleksei Tovkachev and contributors, was used as a development reference for save-field names and numbers, which were checked against real files; project notes record that its code and tables were not copied. Dragon Age and its assets belong to their respective owners. This project is unaffiliated with those owners.

The Rust workspace is licensed under the GNU GPL version 3 or later; see [LICENSE](LICENSE). The historical custom resource type ID 40000 is not mapped to its former extension in this release; raw numeric resource type access remains available. The embedded GFF schema tables describe file structure and do not contain save-game payloads. Third-party Rust dependencies retain their own licenses; Cargo downloads their source and license notices from crates.io.
