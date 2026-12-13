# OpenDAO showcase

In-game screenshots and matched comparisons. Open a screenshot for the full-size capture or a clip preview to watch it.

[OpenDAO README](../README.md) · [Interactive gallery](index.html) · [Capture notes](current/README.md) · [Frame timings and methodology](performance/README.md)

[New feature comparisons](#new-feature-comparisons) · [Water](#water) · [Outdoor detail](#outdoor-detail) · [Materials](#materials) · [Room acoustics](#room-acoustics) · [Gameplay](#gameplay) · [Earlier Wine comparison](#earlier-renderer-comparison)

## New feature comparisons

Each pair uses the same camera, frame and base settings. Open the [interactive gallery](index.html#aim) to switch between views in place. The [feature guide](../FEATURES.md) lists the controls and measured frame times.

### Aiming across uneven ground

The old flat marker cuts through the slope. The new outline follows the ground around the mound. Only AimPreview changes. Fireball was assigned to the first slot for this capture.

| Off | On |
| --- | --- |
| [![Aiming across uneven ground, options off](current/aim-off.webp)](current/aim-off.webp) | [![Aiming across uneven ground, options on](current/aim-on.webp)](current/aim-on.webp) |

### Stopping mid-stride

Compare the leading foot and the position of the arms just after movement input ends. FootIK, FootLock and Inertialization change together. A still shows the pose at one instant. Judging the smoothness requires motion.

| Off | On |
| --- | --- |
| [![Stopping mid-stride, options off](current/stride-off.webp)](current/stride-off.webp) | [![Stopping mid-stride, options on](current/stride-on.webp)](current/stride-on.webp) |

### Grass underfoot

Look at the tuft in front of the left boot. The blades bend away from the character with BrushPlants enabled. The wind and the character pose are identical in both frames.

| Off | On |
| --- | --- |
| [![Grass underfoot, options off](current/brush-off.webp)](current/brush-off.webp) | [![Grass underfoot, options on](current/brush-on.webp)](current/brush-on.webp) |

### Terrain at boot level

Watch the moss and exposed earth between the boots. HeightBlend and SurfaceAge change how their edges meet. This is a subtle shading change. The ground geometry stays the same.

| Off | On |
| --- | --- |
| [![Terrain at boot level, options off](current/soil-off.webp)](current/soil-off.webp) | [![Terrain at boot level, options on](current/soil-on.webp)](current/soil-on.webp) |

### Redcliffe in the haze

Compare the haze over the buildings, the shadows under the timber platforms and the brightest water near the wheel. All seven Phase C rendering switches change together. The wide view shows the combined lighting effect. Use the boot-level pair for terrain.

| Off | On |
| --- | --- |
| [![Redcliffe in the haze, options off](current/redcliffe-off.webp)](current/redcliffe-off.webp) | [![Redcliffe in the haze, options on](current/redcliffe-on.webp)](current/redcliffe-on.webp) |

## Water

### Depth-aware shallows

Redcliffe’s lakebed shows through near the bank, then fades into deeper water. Wind-driven ripples cross the surface. Only `EnhancedWater` changes in this pair.

| Enhanced water off | Enhanced water on |
| --- | --- |
| [![Redcliffe shallows with enhanced water off](current/shallows-off.jpg)](current/shallows-off.jpg) | [![Redcliffe shallows with enhanced water on](current/shallows-on.jpg)](current/shallows-on.jpg) |

### Live boat reflections

The ship in the background and the nearby hull appear in the water. Enhanced water is on in both views. Only `LiveWaterReflections` changes.

| Live reflections off | Live reflections on |
| --- | --- |
| [![Redcliffe harbor with live reflections off](current/harbor-off.jpg)](current/harbor-off.jpg) | [![Redcliffe harbor with live boat reflections on](current/harbor-on.jpg)](current/harbor-on.jpg) |

## Outdoor detail

### Ground cover beside the road

Lothering gains grass and ferns along the road edges while the travel route stays clear. Placement considers terrain, slope, and shelter. Wind is off in both meadow close-ups.

| Scene | Ambient detail off | Ambient detail on |
| --- | --- | --- |
| Lothering road | [![Roadside without procedural ground cover](current/ground-cover-off.jpg)](current/ground-cover-off.jpg) | [![Roadside with procedural grass and ferns](current/ground-cover-on.jpg)](current/ground-cover-on.jpg) |
| Meadow close-up | [![Meadow without procedural ground cover](current/meadow-cover-off.jpg)](current/meadow-cover-off.jpg) | [![Meadow with grass and ferns](current/meadow-cover-on.jpg)](current/meadow-cover-on.jpg) |

### Wind at ground level

The motion clips show `AmbientWind` off on the left and on at the right. Sheltered plants stay still. The legacy SpeedTree sway is available with shared wind off.

| Procedural grass in Lothering | Authored plant in Redcliffe |
| --- | --- |
| [![Matched grass close-ups in Lothering](current/wind-grass.jpg)](current/wind-grass.mp4) | [![Matched flower and leaf close-ups in Redcliffe](current/wind-authored.jpg)](current/wind-authored.mp4) |
| `AmbientDetail` is on. Watch the blade tips as the gust passes. | `AmbientDetail` is off. Watch the light leaves and flower heads. |
| [Open grass clip (MP4)](current/wind-grass.mp4) | [Open authored plant clip (MP4)](current/wind-authored.mp4) |

### Dalish camp canopy

These earlier replays use `AmbientDetail` off. Shared wind also moves exposed falling leaves, smoke, and mist.

| Ambient wind off | Ambient wind on |
| --- | --- |
| [![Dalish camp canopy with ambient wind off](current/wind-off.jpg)](current/wind-off.mp4) | [![Dalish camp canopy with ambient wind on](current/wind-on.jpg)](current/wind-on.mp4) |
| [Open wind-off clip (MP4)](current/wind-off.mp4) | [Open wind-on clip (MP4)](current/wind-on.mp4) |

## Materials

### Relief on Lothering cobblestones

Look across the joints at a shallow angle. `TerrainRelief` adds apparent depth to the road surface. `MaterialRelief` supports other eligible opaque materials with authored height maps. Both flags change in this pair.

| Relief off | Relief on |
| --- | --- |
| [![Lothering cobblestones with relief off](current/relief-off.jpg)](current/relief-off.jpg) | [![Lothering cobblestones with relief on](current/relief-on.jpg)](current/relief-on.jpg) |

### Wet stone under a light

A forced-rain diagnostic isolates wetness on the same road. During play, the engine uses authored rain and checks shelter before wetting surfaces.

| Dry reference | Forced-rain diagnostic |
| --- | --- |
| [![Dry cobblestone road](current/wetness-off.jpg)](current/wetness-off.jpg) | [![Cobblestone road under forced rain](current/wetness-on.jpg)](current/wetness-on.jpg) |

### Eluvian reflection

A fixed view in the Dalish ruins shows the far arch reflected in the glass. Only `MaterialReflections` changes. The same option also adjusts material highlights and the projection of indoor reflection probes.

| Material reflections off | Material reflections on |
| --- | --- |
| [![Eluvian with material reflections off](current/mirror-off.jpg)](current/mirror-off.jpg) | [![Eluvian reflecting the far arch](current/mirror-on.jpg)](current/mirror-on.jpg) |

### Character skin in close-up

`SkinShading` softens direct light and adds fine surface detail while keeping the character’s shadow response in step with clothing. Compare the cheek and forehead with shadows enabled in both views.

| Skin shading off | Skin shading on |
| --- | --- |
| [![Character face with skin shading off](current/skin-off.jpg)](current/skin-off.jpg) | [![Character face with skin shading on](current/skin-on.jpg)](current/skin-on.jpg) |

### Cloth sheen

The sheen gently brightens the fibers at a low viewing angle. Compare the red ring and the far half of the carpet.

| Cloth sheen off | Cloth sheen on |
| --- | --- |
| [![Carpet with cloth sheen off](current/cloth-off.png)](current/cloth-off.png) | [![Carpet with cloth sheen on](current/cloth-on.png)](current/cloth-on.png) |

[![Cloth sheen off on the left and on at the right under a moving light](current/cloth-motion.jpg)](current/cloth-motion.mp4)

[Open the matched moving-light clip (MP4)](current/cloth-motion.mp4)

### Brushed metal

The highlight changes shape along the length of the sword as the light moves. Compare the bright strip on the blade. The leather grip keeps its original response.

| Brushed metal off | Brushed metal on |
| --- | --- |
| [![Sword with brushed metal off](current/metal-off.png)](current/metal-off.png) | [![Sword with brushed metal on](current/metal-on.png)](current/metal-on.png) |

[![Brushed metal off on the left and on at the right under a moving light](current/metal-motion.jpg)](current/metal-motion.mp4)

[Open the matched moving-light clip (MP4)](current/metal-motion.mp4)

### Hair and beard close-ups

`HairShading` follows the strand direction in the original textures. In Eamon’s close-up, the bright patch across the moustache softens and highlights spread along the hair and beard.

| Scene | Hair shading off | Hair shading on |
| --- | --- | --- |
| Eamon | [![Eamon’s hair and beard with hair shading off](current/hair-beard-off.jpg)](current/hair-beard-off.jpg) | [![Eamon’s hair and beard with hair shading on](current/hair-beard-on.jpg)](current/hair-beard-on.jpg) |
| Copper hair in Redcliffe | [![Copper hair with hair shading off](current/hair-copper-off.jpg)](current/hair-copper-off.jpg) | [![Copper hair with hair shading on](current/hair-copper-on.jpg)](current/hair-copper-on.jpg) |

## Room acoustics

The same footsteps play with the game’s authored preset and with dynamic room acoustics. The optional mode uses room dimensions and nearby surface materials to change early reflections and decay. Music is disabled in these clips.

| Room | Authored room preset | Dynamic room acoustics |
| --- | --- | --- |
| Dust Town home | [Open authored preset (MP3)](current/home-off.mp3) | [Open dynamic acoustics (MP3)](current/home-on.mp3) |
| Circle Tower | [Open authored preset (MP3)](current/tower-off.mp3) | [Open dynamic acoustics (MP3)](current/tower-on.mp3) |

## Gameplay

| Gnawed Noble Tavern | Dalish camp |
| --- | --- |
| [![Gnawed Noble Tavern](current/tavern.jpg)](current/tavern.jpg) | [![Dalish camp](current/dalish.jpg)](current/dalish.jpg) |
| Updated interior lighting and posed character shadows. | Updated outdoor lighting, foliage, and ground cover. |

| Eamon’s dialogue | Performance overlay |
| --- | --- |
| [![Eamon’s dialogue](current/eamon.jpg)](current/eamon.jpg) | [![In-game performance overlay](current/stats.jpg)](current/stats.jpg) |
| Authored conversation camera and replies. | Press **Ctrl+F3** to show frame rate, frame time, CPU frame time, and draw counts. |

## Earlier renderer comparison

Open [the archived 2K gallery](wine.html#archive) in a browser. Eight scenes compare the original game running through Wine with the Rust renderer's enhancements off and on. Each image was captured at 2560 × 1440; click it for full resolution. The gallery also provides an off/on toggle. A separately captured `rust-on-repeat.png` is included for each scene as a repeat control. [Image checksums](SHA256SUMS) cover all 32 images.

These captures document an earlier working revision. This package contains source code and does not distribute an executable. The Rust captures used executable SHA-256 `0cd2d8d13e1ccbef668c011c71eb71c4035ccf60e8e4377db0515886e1f3b969`. The original was GOG `DAOrigins.exe` through Wine on Apple M1 Max. The original Wine run retained the highest texture and detail options, 16× anisotropy, trilinear filtering, shadows, frame-buffer effects and requested 4× antialiasing; the actual original multisample state was not independently measured. The Rust runs requested 8× MSAA and used 4×, with 16× anisotropy and shared graphics settings. Off/on changes multiple optional enhancements together; it is not a single-effect test.

For each Rust pair the replay, seed, input, base settings and camera were fixed. Four environment views use world cameras measured in the original and replayed in Rust. Dialogue uses each engine's conversation camera. The warehouse uses the ordinary door, replies and walk, with a rotated player-follow camera. The engines run independently, so actor poses, effects and animation are not synchronized. The images do not establish visual or gameplay parity.

- **Gnawed Noble Tavern:** an intervened, port-generated save and matched world camera.
- **Orzammar palace:** a retail save and matched world camera; brightness, color and character shadow differ.
- **Dalish camp:** a retail save and close world framing; poses and tree geometry differ.
- **Flemeth's hut:** a retail save after combat; the dragon is grounded in both views, while the surrounding scene differs.
- **Eamon dialogue:** ordinary interaction; camera framing, poses and interface scaling differ.
- **Loghain dialogue:** ordinary follower interaction; framing and interface scaling differ.
- **Caladrius confrontation:** normal door and dialogue path followed by combat; Caladrius is active but not clearly identifiable in the frame. Camera, AI and combat timing differ.
- **Staged dock encounter:** an intervened save with a grafted enemy. The camera was measured after the original frame; combat and spell phases differ.

The on/repeat mean absolute RGB differences were 0.000 for tavern, palace, Dalish and docks; 0.012 for Flemeth; and 0.015 for each dialogue and the Caladrius scene. This tests repeatability of these captures, not correctness or general determinism. [Frame timing results](performance/index.html) describe selected configurations and their measurement limitations.
