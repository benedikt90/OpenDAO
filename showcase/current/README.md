# Current OpenDAO showcase

[Open the visual gallery](../index.html) · [Earlier 2K Wine comparisons](../wine.html#archive) · [Frame timings](../performance/index.html)

| Case | What to look for |
| --- | --- |
| [Depth-aware shallows](../index.html#shallows) | Redcliffe’s lakebed fades with depth, with wind-driven ripples across the surface. [Off](shallows-off.jpg) · [On](shallows-on.jpg) |
| [Live water reflections](../index.html#harbor) | The large vessel and the distant ship reflect in the same lake. [Off](harbor-off.jpg) · [On](harbor-on.jpg) |
| [Ground cover](../index.html#ground-cover) | Look along the edge of the road at Lothering for grass and ferns. [Off](ground-cover-off.jpg) · [On](ground-cover-on.jpg) |
| [Shared wind](../index.html#wind) | Watch the same Dalish camp canopy with ambient wind [off](wind-off.mp4) and [on](wind-on.mp4). Gusts also affect exposed loose leaves, smoke, and mist. |
| [Cobblestone relief](../index.html#relief) | Look at the edges and joints of the stone. [Off](relief-off.jpg) · [On](relief-on.jpg) |
| [Weather wetness](../index.html#wetness) | A controlled rain diagnostic shows how wet stone darkens and reflects light. [Dry](wetness-off.jpg) · [Wet](wetness-on.jpg) |
| [The Eluvian](../index.html#mirror) | Look for the reflected arch inside the glass. [Off](mirror-off.jpg) · [On](mirror-on.jpg) |
| [Skin shading](../index.html#skin) | Inspect the face at full size for differences in highlights and scattered light. [Off](skin-off.jpg) · [On](skin-on.jpg) |
| [Cloth sheen](../index.html#cloth) and [brushed metal](../index.html#metal) | Earlier controlled material studies show a fabric highlight at a grazing angle and the direction-dependent highlight on a sword blade. |
| [Room acoustics](../index.html#acoustics) | Listen to matched footsteps in the Dust Town home and the Circle Tower with the authored presets and the optional room geometry and surface response. |
| [Gameplay and frame stats](../index.html#gameplay) | Updated captures from the [Gnawed Noble Tavern](tavern.jpg), [Dalish camp](dalish.jpg), and [Eamon’s dialogue](eamon.jpg). Press **F3** in-game for the [performance overlay](stats.jpg). |

## Capture notes

The 1920 × 1080 screenshots and motion source frames were rendered on macOS with Metal from the installed GOG game data. OpenDAO executable SHA-256 was `5b5ffc1cdc1908488b1c8f904cce145687eea823a7a9be0be85ea5b891a6a80a`. Still images are JPEG exports at capture resolution. The wind videos are 1280 × 720 exports of matched fixed-camera frame sequences over 2.7 seconds of simulation. The cloth and sword panels are 512 × 512 controlled studies from the earlier shader validation build. These cases document specific features and scenes.

Each matched pair shares a camera and base options. Only the listed feature changes, with both relief switches toggled in the cobblestone pair. The wetness pair uses forced rain as a diagnostic. During play, authored precipitation and static shelter drive that response. Ground cover is a still image. Loose leaves and insects also depend on habitat and exposure, and active weather and lighting can change when they appear.

The audio clips come from the current engine’s offline game mixer with the same input per room and music disabled. Each pair uses a common gain and the same trim. The first clip uses the area’s authored reverb preset. The second clip enables `AudioOptions.DynamicReverb`, which adds reflection timing, decay, and surface response from the local space. The earlier controlled audio benchmark measured about 38–56 µs per room probe and about 8 ns per stereo sample frame of added mixer work while alternating measured room responses on the test Mac. These timings are for the probe and mixer in isolation.

[Media checksums](SHA256SUMS)
