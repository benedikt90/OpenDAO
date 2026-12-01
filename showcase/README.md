# OpenDAO showcase

The [current gallery](index.html) shows fresh gameplay captures, material and outdoor comparisons, wind in motion, and examples of room acoustics. [Capture notes and cases](current/README.md)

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
