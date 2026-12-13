# Current OpenDAO showcase

[Open the showcase](../README.md) · [Earlier 2K Wine comparisons](../wine.html#archive) · [Frame timings](../performance/index.html)

| Case | What to look for |
| --- | --- |
| [Depth-aware shallows](../README.md#depth-aware-shallows) | Redcliffe’s lakebed fades with depth, with wind-driven ripples across the surface. [Off](shallows-off.jpg) · [On](shallows-on.jpg) |
| [Live water reflections](../README.md#live-boat-reflections) | The large vessel and the distant ship reflect in the same lake. [Off](harbor-off.jpg) · [On](harbor-on.jpg) |
| [Ground cover](../README.md#ground-cover-beside-the-road) | Look along Lothering’s road edges or compare a close-up of grass and ferns with wind disabled. [Meadow off](meadow-cover-off.jpg) · [Meadow on](meadow-cover-on.jpg) |
| [Shared wind](../README.md#wind-at-ground-level) | Matched crops show [procedural grass in Lothering](wind-grass.mp4) and [an authored herb in Redcliffe](wind-authored.mp4). Wind is off on the left and on at the right. |
| [Cobblestone relief](../README.md#relief-on-lothering-cobblestones) | Look at the edges and joints of the stone. [Off](relief-off.jpg) · [On](relief-on.jpg) |
| [Weather wetness](../README.md#wet-stone-under-a-light) | A controlled rain diagnostic shows how wet stone darkens and reflects light. [Dry](wetness-off.jpg) · [Wet](wetness-on.jpg) |
| [The Eluvian](../README.md#eluvian-reflection) | Look for the reflected arch inside the glass. [Off](mirror-off.jpg) · [On](mirror-on.jpg) |
| [Skin shading](../README.md#character-skin-in-close-up) | Inspect the face at full size for differences in highlights and scattered light. [Off](skin-off.jpg) · [On](skin-on.jpg) |
| [Cloth sheen](../README.md#cloth-sheen) and [brushed metal](../README.md#brushed-metal) | Watch the same light sweep over a shipped [carpet](cloth-motion.mp4) and [sword blade](metal-motion.mp4). |
| [Hair and beards](../README.md#hair-and-beard-close-ups) | Match reflections along Eamon’s swept-back hair and moustache with [the option off](hair-beard-off.jpg) and [on](hair-beard-on.jpg). |
| [Room acoustics](../README.md#room-acoustics) | Listen to matched footsteps in the Dust Town home and the Circle Tower with the authored presets and the optional room geometry and surface response. |
| [Gameplay and frame stats](../README.md#gameplay) | Updated captures from the [Gnawed Noble Tavern](tavern.jpg), [Dalish camp](dalish.jpg), and [Eamon’s dialogue](eamon.jpg). Press **Ctrl+F3** in-game for the [performance overlay](stats.jpg). |

## New feature comparisons

[Five matched pairs](../README.md#new-feature-comparisons) from the Phase C Metal release build, captured at 1× MSAA with a 17 ms simulation step. Each lossless WebP matches its source PNG pixel for pixel. All switches in the high-quality profile are enabled in the right-hand image. The left-hand image disables only the listed switches.

| Scene | Dimensions | Disabled in the left frame |
| --- | --- | --- |
| [Fireball preview](../index.html#aim) | 1440 × 810 | AimPreview |
| [Stopping pose](../index.html#stride) | 1440 × 810 | FootIK, FootLock, Inertialization |
| [Grass contact](../index.html#brush) | 1280 × 720 | BrushPlants |
| [Terrain](../index.html#soil) | 1280 × 720 | HeightBlend, SurfaceAge |
| [Redcliffe](../index.html#redcliffe) | 2560 × 1440 | GTAO, SunShafts, HDRTone, MultiscaleBloom, HeightBlend, SurfaceAge, SoftParticles |

The Dalish camp views use the same local save and scripted inputs. The two boot-level views use a fixed close camera. Redcliffe uses the 90-frame fixed camera from the [measurement notes](../../FEATURES.md#validation-and-cost). Toggle Off and On in the browser gallery to inspect details at the same position.

## Earlier capture notes

The 1920 × 1080 screenshots and motion source frames were rendered on macOS with Metal from the installed GOG game data. OpenDAO executable SHA-256 was `5b5ffc1cdc1908488b1c8f904cce145687eea823a7a9be0be85ea5b891a6a80a`. The updated skin, hair, and close-up vegetation captures use executable SHA-256 `397acf349516d8dbf2577096a9b040ac8f4d3d08afb9c8cab1c3a6fcdcd3d6cb`. The skin and hair panels are crops of matched 1920 × 1080 frames. The close wind clips place the same crop and simulation frames side by side. Cloth and metal use shipped models under a controlled moving light, with matching stills cropped from 1024 × 1024 renders.

Each matched pair shares a camera and base options. Only the listed feature changes, with both relief switches toggled in the cobblestone pair. The wetness pair uses forced rain as a diagnostic. During play, authored precipitation and static shelter drive that response. Ground cover is a still image. Loose leaves and insects also depend on habitat and exposure, and active weather and lighting can change when they appear.

The audio clips come from the current engine’s offline game mixer with the same input per room and music disabled. Each pair uses a common gain and the same trim. The first clip uses the area’s authored reverb preset. The second clip enables `AudioOptions.DynamicReverb`, which adds reflection timing, decay, and surface response from the local space. The earlier controlled audio benchmark measured about 38–56 µs per room probe and about 8 ns per stereo sample frame of added mixer work while alternating measured room responses on the test Mac. These timings are for the probe and mixer in isolation.

[Media checksums](SHA256SUMS)
