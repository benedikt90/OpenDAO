//! The runtime of a Flash (GFx) movie: timelines, the display list, events and the bridge to the AVM.
//!
//! A port of `src/aurora/flashmovie.cpp`, reshaped around the VM in [`crate::avm`]. The VM never
//! sees the display list. Every display node, including text fields, has a [`ClipId`], and the
//! VM asks for its properties and methods through [`MovieHost`], which [`Player`] implements.
//!
//! Script code never runs while the display list is borrowed. Frame actions, event handlers and
//! constructors are queued as work and run by [`Player`] between display-list operations, so
//! scripts can freely call back into the host.
//!
//! Differences from the C++:
//! - Mouse and key events are sent to the player, which queues the handlers. The C++ calls them
//!   immediately, so their relative order can differ slightly.
//! - `onClipEvent` handlers run for load, enterFrame, the mouse and key events, press, release,
//!   rollOver, rollOut and keyPress. unload, initialize and data are not run.
//! - `callFrame()` runs the frame's actions as one block. It joins the DoAction blocks of the frame.
//! - Text fields hold their text on the host, and `text` / `htmlText` read and write it. A field
//!   with a variable name shows the variable's value, which is read after each frame.
//! - DoInitAction blocks all run when the movie starts, before frame 1's actions, constructors and `load`
//!   events but after its placements have defined their names, with the root as `this`.
//!   The C++ runs them as the file is read, which is how the packages of a GUI define their
//!   classes even when the sprites are never placed on the stage.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::rc::Rc;

use crate::avm::{
    self, Bytecode, ClipId, ClipProperty, FrameCall, HostValue, MovieHost, Value, Vm,
};
use crate::gfx::{self, Character, Control, EditText, Frame, Movie, PlaceObject};
use crate::tess::{self, TessCache, TessellatedShape};

/// Stage and shape units: twips. Twenty of them make a pixel.
const TWIPS: f64 = 20.0;
/// Flash numbers the depths of the objects a timeline places from -16384: a SWF depth `d` is the
/// depth `d - 16384` to scripts (`getDepth`, `swapDepths`, `getInstanceAtDepth`), and the depths
/// of clips made by script (`attachMovie`, `createEmptyMovieClip`, `duplicateMovieClip`) are the
/// numbers the script gives. Children are kept under that script-visible number, so a timeline
/// child and a script-made child never collide and the scripts can tell them apart: the UI's
/// `MovieUtils.RemoveAllChildren` removes only the children whose `getDepth()` is not negative,
/// the ones script made, and kept the timeline's. With raw SWF depths `MapImage_mc` of the
/// minimap, placed on the timeline, counted as script-made and was removed.
const TIMELINE_DEPTH_OFFSET: i32 = 16384;

/// The depth a timeline's placement at SWF depth `depth` has.
fn timeline_depth(depth: u16) -> i32 {
    i32::from(depth) - TIMELINE_DEPTH_OFFSET
}
/// Font glyph outlines are in units of this many per em (DefineFont3). A glyph is drawn at
/// `size / 1024` twips per unit, where `size` is the text height in pixels.
const GLYPH_EM: f64 = 20480.0;

/// The pixels of padding a text field keeps on each side of its text.
pub const TEXT_GUTTER: f64 = 2.0;

/// A line of text is this many times its font size high.
pub const LINE_HEIGHT: f64 = 1.2;

/// The advance of a character, in glyph units. None if the font has no glyph for it (such characters are skipped
/// when a line is drawn, so they take no room either).
pub fn advance_of(glyphs: &HashMap<u16, Option<f32>>, c: char) -> Option<f32> {
    let code = u16::try_from(u32::from(c)).ok()?;
    glyphs.get(&code).map(|advance| advance.unwrap_or(0.0))
}

/// The lines of a paragraph when its field wraps words: each line is as long as `room` allows (`units` is the
/// size of a glyph unit in the same measure as `room`), broken at a space. A space stays at the end of its line, so
/// the glyphs of the lines, taken in order, are the paragraph's own. A word longer than the line stays whole.
pub fn wrap_words(
    paragraph: &str,
    glyphs: &HashMap<u16, Option<f32>>,
    units: f32,
    room: f32,
) -> Vec<String> {
    let width = |s: &str| s.chars().filter_map(|c| advance_of(glyphs, c)).sum::<f32>() * units;
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0.0f32;
    for word in paragraph.split_inclusive(' ') {
        let shown = width(word.trim_end_matches(' '));
        if used > 0.0 && used + shown > room {
            lines.push(std::mem::take(&mut line));
            used = 0.0;
        }
        line.push_str(word);
        used += width(word);
    }
    lines.push(line);
    lines
}
/// Clip event flags (SWF CLIPEVENTFLAGS) that the player runs handlers for.
const CLIP_EVENT_LOAD: u32 = 1 << 7;
const CLIP_EVENT_ENTER_FRAME: u32 = 1 << 6;
const CLIP_EVENT_KEY_PRESS: u32 = 1 << 17;
/// Nested sprites deeper than this are not instantiated, which guards against cycles.
const MAX_NESTING: u32 = 64;
/// Queued work run in one pump. A runaway script loop stops here.
const MAX_QUEUED_WORK: usize = 100_000;

/// The most script errors a movie keeps (the first ones; the rest are counted, see `Movie::errors`).
const MAX_ERRORS: usize = 256;

/// The most display-list nodes a movie makes in all (removed ones are not reused, so this bounds the table).
/// A clip attached past it is not placed (it has an id, but no node, so it draws nothing).
const MAX_NODES: usize = 200_000;
/// Handlers that make a clip a mouse target.
const MOUSE_HANDLERS: [&str; 3] = ["onPress", "onRelease", "onRollOver"];

/// The value of Mouse.LEFT, which the left button's events carry.
const LEFT_BUTTON: f64 = 1.0;
/// Scaleform's double click: the button's number plus 4 (the GUI's elements test `Mouse.LEFT + 4`).
const DOUBLE_CLICK_OFFSET: f64 = 4.0;
/// The time between two presses of a double click, and how far apart they may be (Windows' defaults).
const DOUBLE_CLICK_MS: u32 = 500;
const DOUBLE_CLICK_PIXELS: f64 = 4.0;

/// A 2x3 affine transform: `x' = a*x + c*y + tx`, `y' = b*x + d*y + ty`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub tx: f32,
    pub ty: f32,
}

impl Affine {
    /// Map a point.
    pub fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.tx,
            self.b * x + self.d * y + self.ty,
        )
    }
}

/// A color transform: `out = in * mul + add`, per channel in R, G, B, A order. Multipliers are 1.0
/// for identity, offsets are in 0..1 units (0 for identity).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorTransform {
    pub mul: [f32; 4],
    pub add: [f32; 4],
}

impl Default for ColorTransform {
    fn default() -> Self {
        ColorTransform {
            mul: [1.0; 4],
            add: [0.0; 4],
        }
    }
}

/// Text of an edit text field, as it is shown.
#[derive(Debug, Clone, PartialEq)]
pub struct TextContent {
    pub text: String,
    /// The font character id, if the field names one.
    pub font: Option<u16>,
    /// The name of that font (`Font.name`), if it has one.
    pub font_name: Option<String>,
    /// Font size in pixels.
    pub size: f32,
    /// Text color, RGBA.
    pub color: [u8; 4],
    /// Scaleform shadow copies in text-field pixels, and their RGBA colour.
    pub shadow_offsets: Rc<[[f32; 2]]>,
    pub shadow_color: [u8; 4],
    /// The colour of each character of `text` that an HTML `<font color>` tag sets (None: the field's `color`); empty
    /// when none does.
    pub colours: Vec<Option<[u8; 4]>>,
    /// The image character each [`IMAGE_PLACEHOLDER`] of `text` shows (an `<img src>` tag of the HTML, by the movie's
    /// export of that name; None when the movie exports no such name) and the tag's `vspace` in pixels.
    pub images: Vec<Option<(u16, f32)>>,
    /// Field size in pixels.
    pub width: f32,
    pub height: f32,
    /// Paragraph alignment: 0 left, 1 right, 2 center (justify is drawn left).
    pub align: u8,
    /// Whether a line wider than the field breaks at a space (the field's word wrap).
    pub word_wrap: bool,
    /// The number of the field's top visible line, from 1 (the field's `scroll`, kept within its `maxscroll`). The lines
    /// above it are not drawn.
    pub scroll: u32,
}

impl TextContent {
    /// Twips per glyph unit. A glyph outline in glyph units is scaled by this to get twips in the
    /// text's own space, which the draw item's transform maps to pixels.
    pub fn twips_per_glyph_unit(&self) -> f64 {
        f64::from(self.size) * TWIPS / GLYPH_EM
    }
}

/// What a draw item shows.
#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    /// A shape or glyph: tessellate the character with [`crate::tess`].
    Shape(u16),
    Text(TextContent),
    /// An external (texture) image character.
    Bitmap(u16),
    /// An image the host loaded into a clip with `loadMovie("img://...")`: drawn at its size in
    /// pixels, in the clip's own space.
    Image(LoadedImage),
}

/// An image loaded into a clip by name (`loadMovie("img://name.dds?Width=64&Height=64")`). The name
/// is for the host's image source. The size is in pixels: the URL's, or else the image's own.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedImage {
    pub name: String,
    pub width: f64,
    pub height: f64,
}

/// One thing to draw. See [`Player::draw_list`].
#[derive(Debug, Clone, PartialEq)]
pub struct DrawItem {
    /// The clip or text field the item belongs to.
    pub clip: ClipId,
    /// Maps the content's coordinates to stage pixels. Shape coordinates are in twips, so a
    /// shape vertex goes through this transform as it is.
    pub transform: Affine,
    pub color: ColorTransform,
    pub blend: u8,
    /// The depth of the object in its parent, as `getDepth` reports it: a timeline's SWF depth
    /// minus 16384, or the depth a script gave a clip it made.
    pub depth: i32,
    /// The applicable timeline and `setMask` masks, outermost first. Each mask is a union of
    /// its shapes in stage coordinates. The item draws only in the intersection of the masks.
    pub masks: Vec<Rc<[DrawItem]>>,
    /// Set for a shape inside a scaled sprite that has a scaling grid: `transform` is then the sprite's
    /// translation only and [`Player::tessellate`] returns the warped mesh (see [`Grid9`]).
    pub grid: Option<Grid9>,
    pub content: Content,
}

/// The nine-slice placement of a shape (`DefineScalingGrid`): the sprite's middle stretches by `scale`, its
/// corners and edges keep their size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid9 {
    /// Maps the shape's twips to the scaled sprite's own space: a, b, c, d, tx, ty.
    pub to_local: [f32; 6],
    /// The grid in that space, in twips: x0, y0, x1, y1.
    pub rect: [f32; 4],
    /// The sprite's scale, x and y.
    pub scale: [f32; 2],
}

impl DrawItem {
    /// Stage pixels per unit of the content: per twip for a shape, per glyph unit for text. A
    /// tessellation tolerance in pixels is divided by this to get one in content units.
    pub fn pixels_per_unit(&self) -> f64 {
        let t = &self.transform;
        // The transform maps twips to pixels, so its scale is pixels per twip
        let scale = f64::from(t.a * t.d - t.b * t.c).abs().sqrt();
        match &self.content {
            Content::Text(text) => scale * text.twips_per_glyph_unit(),
            _ => scale,
        }
    }
}

/// Host callbacks for the things the movie cannot do itself. Every method has a default.
pub trait ExternalHandler {
    /// `fscommand(command, argument)`, or a `FSCommand:` GetURL action.
    fn fscommand(&mut self, _command: &str, _argument: &str) -> HostValue {
        HostValue::Undefined
    }

    /// `flash.external.ExternalInterface.call(name, args...)`.
    fn external_call(&mut self, _name: &str, _args: &[HostValue]) -> HostValue {
        HostValue::Null
    }

    /// Arrays to store under `_root` after an `external_call` (see [`MovieHost::take_root_arrays`]).
    fn take_root_arrays(&mut self) -> Vec<(String, Vec<HostValue>)> {
        Vec::new()
    }

    /// `trace()` output.
    fn trace(&mut self, _message: &str) {}

    /// Calls to run after each frame. See [`MovieHost::frame_calls`].
    fn frame_calls(&mut self) -> Vec<FrameCall> {
        Vec::new()
    }

    /// The size in pixels of the image `name`, for `loadMovie("img://...")`. None if there is no
    /// such image: the clip then shows nothing.
    fn image_size(&mut self, _name: &str) -> Option<(u32, u32)> {
        None
    }
}

/// An [`ExternalHandler`] that ignores everything.
#[derive(Debug, Default)]
pub struct NoExternal;

impl ExternalHandler for NoExternal {}

/// The nine-slice meshes by shape id and placement bits (see [`Player::tessellate`]).
type GridMeshes = HashMap<(u16, Vec<u32>), Rc<TessellatedShape>>;

/// A movie instance: its display list, timelines and the AVM it runs in.
pub struct Player {
    movie: Rc<Movie>,
    stage: Rc<RefCell<Stage>>,
    vm: Vm,
    accumulated: f64,
    errors: Vec<String>,
    /// Script errors past [`MAX_ERRORS`], not kept.
    errors_dropped: u64,
    /// Whether the display list's full error was reported (once per movie).
    nodes_reported: bool,
    actions_run: usize,
    tess: RefCell<TessCache>,
    /// The nine-slice meshes of shapes, by shape, tolerance bucket and placement (cleared when it grows).
    grid_meshes: RefCell<GridMeshes>,
    /// Device pixels per stage pixel of the target the movie is drawn into (see [`Player::set_device_scale`]).
    device_scale: Cell<f64>,
}

impl Player {
    /// Start a movie. Frame 1 of the root timeline is placed, and its actions and the movie's
    /// DoInitAction blocks have run when this returns.
    pub fn new(movie: Movie, external: Box<dyn ExternalHandler>) -> Player {
        Player::named("movie", movie, external)
    }

    /// Start a movie called `name` (the AS call trace's file and line prefix, see `Vm::trace_from_env`).
    pub fn named(name: &str, movie: Movie, external: Box<dyn ExternalHandler>) -> Player {
        let movie = Rc::new(movie);
        let stage = Rc::new(RefCell::new(Stage::new(Rc::clone(&movie))));
        let mut vm = Vm::new(Host {
            stage: Rc::clone(&stage),
            external,
        });

        vm.trace_from_env(name);
        let (width, height) = movie_pixels(&movie);
        vm.set_stage_size(width, height);
        vm.start_timer();

        stage.borrow_mut().start_root();
        let mut player = Player {
            movie,
            stage,
            vm,
            accumulated: 0.0,
            errors: Vec::new(),
            errors_dropped: 0,
            nodes_reported: false,
            actions_run: 0,
            tess: RefCell::new(TessCache::default()),
            grid_meshes: RefCell::new(HashMap::new()),
            device_scale: Cell::new(1.0),
        };
        player.pump();
        player
    }

    /// How many bytecode blocks and event handlers have run since the player started.
    pub fn actions_run(&self) -> usize {
        self.actions_run
    }

    /// The parsed movie.
    pub fn movie(&self) -> &Movie {
        &self.movie
    }

    /// The parsed movie, shared with the player. A renderer that keeps what it built for a movie keeps this handle, so
    /// the movie's address is not reused while the entry is kept.
    pub fn movie_handle(&self) -> Rc<Movie> {
        Rc::clone(&self.movie)
    }

    /// The ActionScript VM, for example to call a movie's functions.
    pub fn vm(&mut self) -> &mut Vm {
        &mut self.vm
    }

    /// The method calls the movie made that found no method (see [`Vm::missing_methods`]).
    pub fn missing_methods(&self) -> &[String] {
        self.vm.missing_methods()
    }

    /// Errors from running ActionScript, collected since the player started. Errors don't stop
    /// the movie.
    pub fn errors_dropped(&self) -> u64 {
        self.errors_dropped
    }

    pub fn errors(&self) -> &[String] {
        &self.errors
    }

    /// The root timeline.
    pub fn clips(&self) -> Vec<ClipId> {
        self.stage.borrow().tree_clips()
    }

    /// The root timeline.
    pub fn root(&self) -> ClipId {
        ClipId::ROOT
    }

    /// The stage size in pixels.
    pub fn stage_size(&self) -> (u32, u32) {
        movie_pixels(&self.movie)
    }

    /// The part of the stage the host shows, centred on the authored stage.
    pub fn visible_stage_size(&self) -> (u32, u32) {
        self.vm.stage_size()
    }

    /// Frames per second. Movies that declare none run at 30.
    pub fn frame_rate(&self) -> f32 {
        if self.movie.frame_rate > 0.0 {
            self.movie.frame_rate
        } else {
            30.0
        }
    }

    /// The background color, RGB.
    pub fn background_color(&self) -> [u8; 3] {
        self.movie.background_color
    }

    /// For the development log: one line per object whose path of instance names contains the
    /// name `under`, with its kind, visibility, alpha and position.
    pub fn dump_clips(&self, under: &str) -> Vec<String> {
        let stage = self.stage.borrow();
        let mut out = Vec::new();
        for (index, node) in stage.nodes.iter().enumerate() {
            let Some(node) = node else { continue };
            let mut path = Vec::new();
            let mut current = Some(ClipId(index as u32));
            while let Some(id) = current {
                let Some(n) = stage.node(id) else { break };
                path.push(
                    n.name
                        .clone()
                        .unwrap_or_else(|| format!("#{}", n.character)),
                );
                current = n.parent;
            }
            path.reverse();
            if under == "*" || path.iter().any(|segment| segment == under) {
                let frame = match &node.kind {
                    Kind::Clip(t) => format!(
                        " frame {}/{} playing {}",
                        t.current,
                        stage.frame_count(ClipId(index as u32)),
                        t.playing
                    ),
                    _ => String::new(),
                };
                let kind = match &node.kind {
                    Kind::Clip(_) => "clip",
                    Kind::Shape => "shape",
                    Kind::Bitmap => "bitmap",
                    Kind::Text(state) => {
                        let b = state.bounds;
                        out.push(format!(
                            "{} text {:?} box {:.0},{:.0} {:.0}x{:.0} size {} color {:?} font {:?} wrap {} auto {}",
                            path.join("."),
                            state.text,
                            b[0] / TWIPS,
                            b[1] / TWIPS,
                            (b[2] - b[0]) / TWIPS,
                            (b[3] - b[1]) / TWIPS,
                            state.size,
                            state.color,
                            state.font,
                            state.word_wrap,
                            state.auto_size,
                        ));
                        continue;
                    }
                };
                let image = node.image.as_ref().map_or(String::new(), |i| {
                    format!(" image {} {}x{}", i.name, i.width, i.height)
                });
                let bounds = stage
                    .world_bounds(ClipId(index as u32))
                    .map_or(String::new(), |b| {
                        format!(
                            " bounds {:.0},{:.0} {:.0},{:.0}",
                            b[0] / TWIPS,
                            b[1] / TWIPS,
                            b[2] / TWIPS,
                            b[3] / TWIPS
                        )
                    });
                // The frame goes last: the line starts "<path> <kind> visible <flag>", which the probes match
                out.push(format!(
                    "{} {kind} visible {} alpha {} at {:.0},{:.0} scale {:.3},{:.3}{image}{bounds} depth {}{frame}",
                    path.join("."),
                    node.visible,
                    node.alpha,
                    node.matrix.tx / TWIPS,
                    node.matrix.ty / TWIPS,
                    node.matrix.a,
                    node.matrix.d,
                    node.depth
                ));
            }
        }
        out
    }

    /// The display list, back to front, as draw items. Invisible objects, and everything in them,
    /// are left out.
    pub fn draw_list(&self) -> Vec<DrawItem> {
        let mut out = Vec::new();
        let stage = self.stage.borrow();
        let masks = stage.mask_clips();
        stage.draw(
            ClipId::ROOT,
            Mat::IDENTITY,
            &Inherit::default(),
            &masks,
            &mut out,
        );
        out
    }

    /// The device pixels per stage pixel of the target the movie is drawn into, now. Curves are
    /// flattened to [`tess::CURVE_TOLERANCE_PX`] device pixels, so a movie drawn on a target twice
    /// the stage's size (a Retina backing store) is flattened at its own scale, not the stage's.
    pub fn set_device_scale(&self, scale: f64) {
        self.device_scale.set(scale);
    }

    /// The first occurrence of each glyph's advance, shared with the stage's text measurement.
    pub fn glyph_advances(&self, font_id: u16) -> Option<Rc<HashMap<u16, Option<f32>>>> {
        self.stage.borrow().glyph_advances(font_id)
    }

    /// The triangles of a draw item, in the item's content units (see [`DrawItem::pixels_per_unit`]).
    /// A shape gives one mesh. Text gives one mesh per character that has a glyph, in text order,
    /// without pen layout. Meshes are cached per character and tolerance, and the tolerance is
    /// [`tess::CURVE_TOLERANCE_PX`] on screen, so a shape that is drawn small is flattened coarsely.
    pub fn tessellate(&self, item: &DrawItem) -> Vec<Rc<TessellatedShape>> {
        let pixels_per_unit = item.pixels_per_unit().max(1e-9) * self.device_scale.get().max(1e-9);
        let tolerance = (tess::CURVE_TOLERANCE_PX / pixels_per_unit).clamp(1e-3, 1e7);
        let mut cache = self.tess.borrow_mut();
        match &item.content {
            Content::Shape(id) => match &item.grid {
                Some(grid) => self.grid_shape(&mut cache, *id, grid, tolerance),
                None => cache
                    .shape(&self.movie, *id, tolerance)
                    .into_iter()
                    .collect(),
            },
            Content::Text(text) => {
                let Some(font) = text.font else {
                    return Vec::new();
                };
                text.text
                    .chars()
                    .filter_map(|c| u16::try_from(u32::from(c)).ok())
                    .filter_map(|code| cache.glyph(&self.movie, font, code, tolerance))
                    .collect()
            }
            Content::Bitmap(_) | Content::Image(_) => Vec::new(),
        }
    }

    /// The mesh of a shape in a nine-slice sprite: the shape's triangles warped by the grid (see
    /// [`tess::nine_slice`]). The stretched middle is drawn up to `scale` times larger than the unscaled shape
    /// the tolerance is for, so the curves are flattened that much finer.
    fn grid_shape(
        &self,
        cache: &mut TessCache,
        id: u16,
        grid: &Grid9,
        tolerance: f64,
    ) -> Vec<Rc<TessellatedShape>> {
        let stretch = f64::from(grid.scale[0].max(grid.scale[1])).max(1.0);
        let tolerance = tolerance / stretch;
        let key: Vec<u32> = grid
            .to_local
            .iter()
            .chain(&grid.rect)
            .chain(&grid.scale)
            .map(|v| v.to_bits())
            .chain([
                tolerance.to_bits() as u32,
                (tolerance.to_bits() >> 32) as u32,
            ])
            .collect();
        let mut meshes = self.grid_meshes.borrow_mut();
        if let Some(mesh) = meshes.get(&(id, key.clone())) {
            return vec![Rc::clone(mesh)];
        }
        let Some(base) = cache.shape(&self.movie, id, tolerance) else {
            return Vec::new();
        };
        if meshes.len() > 64 {
            meshes.clear();
        }
        let mesh = Rc::new(tess::nine_slice(
            &base,
            grid.to_local,
            grid.rect,
            grid.scale,
        ));
        meshes.insert((id, key), Rc::clone(&mesh));
        vec![mesh]
    }

    /// The text of a text field, as it is shown.
    pub fn text(&self, clip: ClipId) -> Option<String> {
        match &self.stage.borrow().node(clip)?.kind {
            Kind::Text(state) => Some(state.text.clone()),
            _ => None,
        }
    }

    /// The nodes with this instance name, in no particular order.
    pub fn find_by_name(&self, name: &str) -> Vec<ClipId> {
        let stage = self.stage.borrow();
        stage
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| {
                node.as_ref()
                    .is_some_and(|n| n.name.as_deref() == Some(name))
            })
            .map(|(i, _)| ClipId(i as u32))
            .collect()
    }

    /// Set a display-list property of a named clip, as the movie host does for ActionScript.
    pub fn set_clip_property(
        &mut self,
        clip: ClipId,
        property: crate::avm::ClipProperty,
        value: crate::avm::HostValue,
    ) {
        self.stage.borrow_mut().set_prop(clip, property, &value);
    }

    /// The nodes placed from character `character` (the id the movie's timeline gives it), in no particular order.
    pub fn find_by_character(&self, character: u16) -> Vec<ClipId> {
        let stage = self.stage.borrow();
        stage
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.as_ref().is_some_and(|n| n.character == character))
            .map(|(i, _)| ClipId(i as u32))
            .collect()
    }

    /// Make the clip show the image `name` at `width` x `height` pixels, in place of its content, as a `loadMovie`
    /// of an image URL does. The host uses it for a view it draws itself (the paper doll's 3D figure).
    pub fn set_clip_image(&mut self, clip: ClipId, name: &str, width: f64, height: f64) {
        if let Some(node) = self.stage.borrow_mut().node_mut(clip) {
            node.image = Some(LoadedImage {
                name: name.to_string(),
                width,
                height,
            });
        }
    }

    /// Show the image `name`, `width` x `height` pixels, centred on the mouse and following it, over everything the
    /// movie draws: the picture of an item or ability the player drags (the movies hand such a drag to the game,
    /// `GUI.StartDragging`, which draws the picture itself). A second call replaces the first.
    pub fn show_drag_icon(&mut self, name: &str, width: f64, height: f64) {
        self.hide_drag_icon();
        let mut stage = self.stage.borrow_mut();
        // The root's depth range tops out at 2^30 in Flash; the movies' own impostors sit far below it
        let Some(id) = stage.create_empty(ClipId::ROOT, "_dragIcon", 1 << 20) else {
            return;
        };
        if let Some(node) = stage.node_mut(id) {
            node.image = Some(LoadedImage {
                name: name.to_string(),
                width,
                height,
            });
        }
        stage.drag_icon = Some((id, -width * TWIPS / 2.0, -height * TWIPS / 2.0));
        stage.follow_mouse();
    }

    /// Take the picture [`Player::show_drag_icon`] showed away.
    pub fn hide_drag_icon(&mut self) {
        let mut stage = self.stage.borrow_mut();
        if let Some((id, _, _)) = stage.drag_icon.take() {
            stage.remove_clip(id);
        }
    }

    /// The bounds of a node on the stage, in pixels: `[x0, y0, x1, y1]`.
    pub fn stage_bounds(&self, clip: ClipId) -> Option<[f64; 4]> {
        let bounds = self.stage.borrow().world_bounds(clip)?;
        Some(bounds.map(|v| v / TWIPS))
    }

    /// Advance one frame: the timeline of every clip moves on, and the queued actions run.
    pub fn advance_frame(&mut self) {
        self.vm.begin_frame();
        // What the host's calls into the movie queued since the last pump (the game's token observers
        // attach the save list's rows, for one) runs before any timeline moves: a row's `stop()` must
        // hold it on its first frame, not after the frame took it to its second (pass 203)
        self.pump();
        self.stage.borrow_mut().advance(ClipId::ROOT);
        self.pump();
        self.run_frame_calls();
        self.sync_text();
        if !self.nodes_reported && self.stage.borrow().nodes.len() >= MAX_NODES {
            self.nodes_reported = true;
            self.push_error(
                "too many display-list clips; the clips past the limit are not placed".to_string(),
            );
        }
    }

    /// Run the calls the host queued for this frame. A function that is not there (yet) is not an
    /// error: the host may push to an observer the movie has since dropped.
    fn run_frame_calls(&mut self) {
        let calls = self.vm.host_mut().frame_calls();
        for call in calls {
            let args: Vec<Value> = call
                .args
                .into_iter()
                .map(|arg| self.vm.from_host(arg))
                .collect();
            match self.vm.call_global(&call.name, &args) {
                Err(avm::Error::NotFound(_)) | Ok(_) => {}
                Err(error) => self.push_error(error.to_string()),
            }
            self.pump();
        }
    }

    /// Advance the movie by this many milliseconds, running the frames that are due, and the
    /// setInterval() functions.
    pub fn update(&mut self, milliseconds: u32) {
        {
            let mut stage = self.stage.borrow_mut();
            stage.clock = stage.clock.wrapping_add(milliseconds);
        }

        // Never run more than a few frames to catch up
        let frame_time = 1000.0 / f64::from(self.frame_rate());
        self.accumulated = (self.accumulated + f64::from(milliseconds)).min(frame_time * 5.0);
        while self.accumulated >= frame_time {
            self.accumulated -= frame_time;
            self.advance_frame();
        }

        self.vm.update_intervals();
        self.pump();
        // Between host updates no script runs, so the objects the scripts left unreachable can go.
        // Without this every object the movies made (HUD, menus) stayed in the heap for ever: the
        // castle fight grew the VM's heap by about 50 MB a second.
        self.vm.collect_garbage();
    }

    /// Whether a clip with a mouse handler (a button) is under the stage point `(x, y)`, in
    /// pixels: a press there is the movie's, not the 3D view's behind it.
    pub fn is_over_button(&mut self, x: f64, y: f64) -> bool {
        self.hit_test(x, y).is_some()
    }

    /// The path of the clip a mouse event at stage point `(x, y)` goes to, for the log: instance names (or the
    /// character ids of unnamed clips) from the root down. None when no clip takes the event.
    pub fn hit_path(&mut self, x: f64, y: f64) -> Option<String> {
        let clip = self.hit_test(x, y)?;
        let stage = self.stage.borrow();
        let mut names = Vec::new();
        let mut current = Some(clip);
        while let Some(id) = current {
            let node = stage.node(id)?;
            names.push(
                node.name
                    .clone()
                    .unwrap_or_else(|| format!("#{}", node.character)),
            );
            current = node.parent;
        }
        names.reverse();
        Some(names.join("."))
    }

    /// The mouse moved. Coordinates are in stage pixels.
    pub fn mouse_move(&mut self, x: f64, y: f64) {
        self.stage.borrow_mut().mouse = (x, y);
        self.stage.borrow_mut().follow_mouse();
        let pressed = self.stage.borrow().pressed;
        let target = pressed.or_else(|| self.hit_test(x, y));
        self.update_rollover(target);
        self.set_mouse_target(target);
        self.broadcast("Mouse", "onMouseMove");
        self.queue_all("onMouseMove");
        self.pump();
    }

    /// A covered movie loses the pointer and any held button. Do not dispatch a click to it.
    pub fn cancel_pointer(&mut self) {
        {
            let mut stage = self.stage.borrow_mut();
            stage.mouse = (-1.0e6, -1.0e6);
            stage.pressed = None;
            stage.pressed_other = None;
        }
        self.update_rollover(None);
        self.set_mouse_target(None);
        self.pump();
    }

    /// The left mouse button went down. Coordinates are in stage pixels.
    pub fn mouse_down(&mut self, x: f64, y: f64) {
        self.stage.borrow_mut().mouse = (x, y);
        let target = self.hit_test(x, y);
        self.update_rollover(target);
        self.set_mouse_target(target);
        // The listeners get the button first: Mouse.LEFT
        let result = self
            .vm
            .broadcast("Mouse", "onMouseDown", &[Value::Number(LEFT_BUTTON)]);
        self.record(result);
        self.queue_all("onMouseDown");
        let double = self.stage.borrow_mut().left_press_is_double(x, y);
        if double && std::env::var_os("ORIGINS_GUI_LOG").is_some() {
            eprintln!(
                "flash: double press at ({x:.1}, {y:.1}), over a button {}",
                target.is_some()
            );
        }
        // A press on an input text field gives it the keyboard focus, as the Flash player does (the character
        // creation's name boxes never call `Selection.setFocus`: the movie relies on the click); a press anywhere else
        // takes the focus off a text field (its `onKillFocus` runs: the name boxes commit the name there)
        let fields = self
            .stage
            .borrow()
            .find_text_at(ClipId::ROOT, x * TWIPS, y * TWIPS);
        let mut focused = false;
        for (field, declared) in fields {
            let object = self.vm.clip_object(field);
            let input = match self.vm.get_member(object, "type") {
                Ok(Value::String(t)) => &*t == "input",
                _ => declared,
            };
            if input {
                let result = self.vm.set_focus(Some(object));
                self.record(result);
                focused = true;
                break;
            }
        }
        if !focused {
            let in_text = self
                .vm
                .focus()
                .and_then(|o| self.vm.clip_of(o))
                .is_some_and(|clip| {
                    self.stage
                        .borrow()
                        .node(clip)
                        .is_some_and(|n| matches!(n.kind, Kind::Text(_)))
                });
            if in_text {
                let result = self.vm.set_focus(None);
                self.record(result);
            }
        }
        if let Some(clip) = target {
            let mut stage = self.stage.borrow_mut();
            stage.pressed = Some(clip);
            // A double click's press carries the button plus 4, and no other press carries an argument
            let work = if double {
                Work::ButtonEvent(clip, "onPress", LEFT_BUTTON + DOUBLE_CLICK_OFFSET)
            } else {
                Work::Event(clip, "onPress")
            };
            stage.work.push_back(work);
        }
        self.pump();
    }

    /// The left mouse button went up. Coordinates are in stage pixels.
    pub fn mouse_up(&mut self, x: f64, y: f64) {
        self.stage.borrow_mut().mouse = (x, y);
        let pressed = self.stage.borrow_mut().pressed.take();
        let target = self.hit_test(x, y);
        self.set_mouse_target(target);
        let result = self
            .vm
            .broadcast("Mouse", "onMouseUp", &[Value::Number(LEFT_BUTTON)]);
        self.record(result);
        self.queue_all("onMouseUp");
        if let Some(clip) = pressed {
            let event = if self.hit_test(x, y) == Some(clip) {
                "onRelease"
            } else {
                "onReleaseOutside"
            };
            self.stage
                .borrow_mut()
                .work
                .push_back(Work::Event(clip, event));
        }
        self.update_rollover(target);
        self.pump();
    }

    /// The right (2) or middle (3) button went down. The clip under the pointer gets `onPress(button)` and the
    /// listeners `onMouseDown(button)`, as Scaleform sends them: the GUI's buttons read the argument to tell the
    /// secondary action (a right click) from the primary. True when a clip with a mouse handler took it.
    pub fn mouse_down_button(&mut self, x: f64, y: f64, button: u32) -> bool {
        let button = f64::from(button);
        self.stage.borrow_mut().mouse = (x, y);
        let target = self.hit_test(x, y);
        self.update_rollover(target);
        self.set_mouse_target(target);
        let result = self
            .vm
            .broadcast("Mouse", "onMouseDown", &[Value::Number(button)]);
        self.record(result);
        if let Some(clip) = target {
            let mut stage = self.stage.borrow_mut();
            stage.pressed_other = Some((clip, button));
            stage
                .work
                .push_back(Work::ButtonEvent(clip, "onPress", button));
        }
        self.pump();
        target.is_some()
    }

    /// The right or middle button went up: the clip it went down on gets `onRelease(button)` when the pointer is
    /// still on it, else `onReleaseOutside(button)`.
    pub fn mouse_up_button(&mut self, x: f64, y: f64, button: u32) {
        self.stage.borrow_mut().mouse = (x, y);
        let pressed = self.stage.borrow_mut().pressed_other.take();
        let target = self.hit_test(x, y);
        if std::env::var_os("ORIGINS_GUI_LOG").is_some() {
            let stage = self.stage.borrow();
            let described = target.map_or_else(
                || "none".to_string(),
                |clip| {
                    format!(
                        "{} bounds {:?}",
                        stage.path_of(clip),
                        stage
                            .world_bounds(clip)
                            .map(|b| b.map(|v| (v / TWIPS).round()))
                    )
                },
            );
            eprintln!("flash: button {button} up at ({x:.1}, {y:.1}), target {described}");
        }
        self.set_mouse_target(target);
        let result = self
            .vm
            .broadcast("Mouse", "onMouseUp", &[Value::Number(f64::from(button))]);
        self.record(result);
        if let Some((clip, pressed_button)) = pressed {
            let event = if target == Some(clip) {
                "onRelease"
            } else {
                "onReleaseOutside"
            };
            self.stage
                .borrow_mut()
                .work
                .push_back(Work::ButtonEvent(clip, event, pressed_button));
        }
        self.pump();
    }

    /// The mouse wheel turned by `delta` notches.
    pub fn mouse_wheel(&mut self, x: f64, y: f64, delta: i32) {
        self.stage.borrow_mut().mouse = (x, y);
        let result = self
            .vm
            .broadcast("Mouse", "onMouseWheel", &[Value::Number(f64::from(delta))]);
        self.record(result);
        self.pump();
    }

    /// A key went down. Codes are Flash key codes.
    pub fn key_down(&mut self, key_code: u32, ascii: u32) {
        self.vm.set_key_down(key_code, true);
        self.vm.set_last_key(key_code, ascii);
        self.broadcast("Key", "onKeyDown");
        self.queue_all("onKeyDown");
        {
            let mut stage = self.stage.borrow_mut();
            for (clip, code) in stage.key_press_actions(key_code) {
                stage.work.push_back(Work::Code(clip, code));
            }
        }
        self.pump();
    }

    /// Type text into the text field that has the keyboard focus (`Selection.setFocus`): the characters
    /// are appended up to the field's `maxChars`, then the field's `onChanged(field)` runs. A backspace
    /// (`\u{8}`) removes the last character. Returns whether a field took the text. `restrict` is not
    /// applied (the game's `^ /t` is a filter the host's `FilterKeyboardInput` serves).
    pub fn type_text(&mut self, text: &str) -> bool {
        let Some(object) = self.vm.focus() else {
            return false;
        };
        let Some(clip) = self.vm.clip_of(object) else {
            return false;
        };
        if !self
            .stage
            .borrow()
            .node(clip)
            .is_some_and(|n| matches!(n.kind, Kind::Text(_)))
        {
            return false;
        }
        let max = match self.vm.get_member(object, "maxChars") {
            Ok(Value::Number(n)) if n > 0.0 => n as usize,
            _ => usize::MAX,
        };
        let mut current = self.text(clip).unwrap_or_default();
        for c in text.chars() {
            if c == '\u{8}' {
                current.pop();
            } else if !c.is_control() && current.chars().count() < max {
                current.push(c);
            }
        }
        self.stage.borrow_mut().set_text(clip, &current);
        let result = self
            .vm
            .call_handler(object, "onChanged", &[Value::Object(object)]);
        self.record(result);
        self.pump();
        true
    }

    /// A key went up. Codes are Flash key codes.
    pub fn key_up(&mut self, key_code: u32, ascii: u32) {
        self.vm.set_key_down(key_code, false);
        self.vm.set_last_key(key_code, ascii);
        self.broadcast("Key", "onKeyUp");
        self.queue_all("onKeyUp");
        self.pump();
    }

    // -----------------------------------------------------------------------------------------
    // Running queued work
    // -----------------------------------------------------------------------------------------

    /// Run queued work until none is left.
    fn pump(&mut self) {
        let mut steps = 0usize;
        loop {
            let next = self.stage.borrow_mut().work.pop_front();
            let Some(work) = next else { break };
            steps += 1;
            if steps > MAX_QUEUED_WORK {
                self.errors
                    .push("too many queued actions, the rest are dropped".to_string());
                self.stage.borrow_mut().work.clear();
                break;
            }
            self.run_work(work);
        }
    }

    fn run_work(&mut self, work: Work) {
        match work {
            Work::Code(clip, code) => {
                if self.alive(clip) {
                    self.actions_run += 1;
                    let object = self.vm.clip_object(clip);
                    let result = self.vm.run_on(&Bytecode::new(code), object);
                    self.record(result);
                }
            }
            Work::Event(clip, name) => {
                if self.alive(clip) {
                    self.run_clip_events(clip, name);
                    self.call_handler(clip, name);
                }
            }
            Work::ButtonEvent(clip, name, button) => {
                if self.alive(clip) {
                    let object = self.vm.clip_object(clip);
                    let result = self.vm.call_handler(object, name, &[Value::Number(button)]);
                    self.record(result);
                }
            }
            Work::Unload(clip) => self.call_handler(clip, "onUnload"),
            Work::Construct(clip, class) => {
                if self.alive(clip) {
                    self.construct(clip, &class);
                }
            }
            Work::Define(parent, name, child) => {
                if self.alive(parent) {
                    let parent = self.vm.clip_object(parent);
                    let child = self.vm.clip_object(child);
                    self.vm
                        .define_member(parent, &name, Value::Object(child), 0);
                }
            }
            Work::Undefine(parent, name, child) => {
                let parent = self.vm.clip_object(parent);
                let child = self.vm.clip_object(child);
                if let Ok(Value::Object(current)) = self.vm.get_member(parent, &name) {
                    if current == child {
                        self.vm.delete_member(parent, &name);
                    }
                }
            }
        }
    }

    /// Call an event handler of a clip, if it has one. Missing handlers are not errors.
    fn call_handler(&mut self, clip: ClipId, name: &str) {
        let object = self.vm.clip_object(clip);
        if self.vm.has_member(object, name) {
            self.actions_run += 1;
        }
        let result = self.vm.call_handler(object, name, &[]);
        self.record(result);
    }

    /// Run the onClipEvent handlers of a clip for an event, named like its method ("onEnterFrame").
    fn run_clip_events(&mut self, clip: ClipId, name: &str) {
        let Some(flag) = clip_event_flag(name) else {
            return;
        };
        let codes = self.stage.borrow().clip_event_actions(clip, flag);
        for code in codes {
            self.actions_run += 1;
            let object = self.vm.clip_object(clip);
            let result = self.vm.run_on(&Bytecode::new(code), object);
            self.record(result);
        }
    }

    /// Run the class constructor of a linked clip, with the clip as `this`.
    fn construct(&mut self, clip: ClipId, class: &str) {
        let Some(constructor) = self.vm.registered_class(class) else {
            return;
        };
        let object = self.vm.clip_object(clip);
        let prototype = match self.vm.get_member(constructor, "prototype") {
            Ok(Value::Object(p)) => Some(p),
            _ => None,
        };
        if let Some(prototype) = prototype {
            self.vm.set_prototype(object, Some(prototype));
        }
        let result = self
            .vm
            .call_function(constructor, Value::Object(object), &[], prototype);
        self.record(result);
    }

    fn broadcast(&mut self, object: &str, event: &str) {
        let result = self.vm.broadcast(object, event, &[]);
        self.record(result);
    }

    /// Queue an event on every clip of the display list, the root first.
    fn queue_all(&mut self, event: &'static str) {
        let mut stage = self.stage.borrow_mut();
        for clip in stage.tree_clips() {
            stage.work.push_back(Work::Event(clip, event));
        }
    }

    fn alive(&self, clip: ClipId) -> bool {
        self.stage.borrow().alive(clip)
    }

    /// Keep a script error, up to [`MAX_ERRORS`]. A movie that fails every frame is not kept without bound.
    fn push_error(&mut self, error: String) {
        if self.errors.len() < MAX_ERRORS {
            self.errors.push(error);
        } else {
            self.errors_dropped += 1;
        }
    }

    fn record<T>(&mut self, result: Result<T, avm::Error>) {
        if let Err(error) = result {
            self.push_error(error.to_string());
        }
    }

    /// Show the text of fields bound to a variable.
    fn sync_text(&mut self) {
        let bindings = self.stage.borrow().text_bindings();
        for (clip, variable) in bindings {
            let Ok(value) = self.vm.get_variable(&variable) else {
                continue;
            };
            if value.is_undefined() {
                continue;
            }
            if let Ok(text) = self.vm.to_string(&value) {
                self.stage.borrow_mut().set_text(clip, &text);
            }
        }
    }

    /// The topmost clip under a stage point (in pixels) that has a mouse handler.
    fn hit_test(&mut self, x: f64, y: f64) -> Option<ClipId> {
        let clips = self.stage.borrow().tree_clips();
        let mut handled = HashSet::new();
        for clip in clips {
            let object = self.vm.clip_object(clip);
            if MOUSE_HANDLERS
                .iter()
                .any(|&name| self.vm.has_member(object, name))
            {
                handled.insert(clip);
            }
        }
        let stage = self.stage.borrow();
        stage.find_mouse_target(ClipId::ROOT, x * TWIPS, y * TWIPS, &handled, &self.tess)
    }

    /// Tell the VM which clip is under the mouse, for Mouse.getTopMostEntity().
    fn set_mouse_target(&mut self, target: Option<ClipId>) {
        let object = target.map(|clip| self.vm.clip_object(clip));
        self.vm.set_mouse_target(object);
    }

    /// Roll over and out, when the mouse target changes.
    fn update_rollover(&mut self, target: Option<ClipId>) {
        let mut stage = self.stage.borrow_mut();
        let old = stage.hover;
        if old == target {
            return;
        }
        stage.hover = target;
        if let Some(old) = old {
            stage.work.push_back(Work::Event(old, "onRollOut"));
        }
        if let Some(target) = target {
            stage.work.push_back(Work::Event(target, "onRollOver"));
        }
    }
}

/// The stage size of a movie, in pixels.
fn movie_pixels(movie: &Movie) -> (u32, u32) {
    let pixels = |twips: i32| (f64::from(twips.max(0)) / TWIPS) as u32;
    (
        pixels(movie.frame_size.width),
        pixels(movie.frame_size.height),
    )
}

// ---------------------------------------------------------------------------------------------
// The host: what the VM sees of the display list
// ---------------------------------------------------------------------------------------------

struct Host {
    stage: Rc<RefCell<Stage>>,
    external: Box<dyn ExternalHandler>,
}

impl MovieHost for Host {
    fn clip_get(&mut self, clip: ClipId, prop: ClipProperty) -> HostValue {
        self.stage.borrow().get_prop(clip, prop)
    }

    fn clip_set(&mut self, clip: ClipId, prop: ClipProperty, value: HostValue) {
        self.stage.borrow_mut().set_prop(clip, prop, &value);
    }

    fn clip_parent(&mut self, clip: ClipId) -> Option<ClipId> {
        self.stage.borrow().node(clip)?.parent
    }

    fn clip_goto_frame(&mut self, clip: ClipId, frame: u32, play: bool) {
        self.stage.borrow_mut().goto_frame(clip, frame, play);
    }

    fn clip_goto_label(&mut self, clip: ClipId, label: &str, play: bool) -> bool {
        self.stage.borrow_mut().goto_label(clip, label, play)
    }

    fn clip_play(&mut self, clip: ClipId) {
        self.stage.borrow_mut().set_playing(clip, true);
    }

    fn clip_stop(&mut self, clip: ClipId) {
        self.stage.borrow_mut().set_playing(clip, false);
    }

    fn clip_next_frame(&mut self, clip: ClipId) {
        let mut stage = self.stage.borrow_mut();
        if let Some(current) = stage.current_frame(clip) {
            stage.goto_frame(clip, current + 1, false);
        }
    }

    fn clip_prev_frame(&mut self, clip: ClipId) {
        let mut stage = self.stage.borrow_mut();
        if let Some(current) = stage.current_frame(clip) {
            stage.goto_frame(clip, current.saturating_sub(1), false);
        }
    }

    fn clip_frame_actions(&mut self, clip: ClipId, frame: &HostValue) -> Option<Rc<[u8]>> {
        self.stage.borrow().frame_actions(clip, frame)
    }

    fn clip_duplicate(&mut self, clip: ClipId, name: &str, depth: i32) -> Option<ClipId> {
        self.stage.borrow_mut().duplicate(clip, name, depth)
    }

    fn clip_remove(&mut self, clip: ClipId) {
        self.stage.borrow_mut().remove_clip(clip);
    }

    fn clip_attach_movie(
        &mut self,
        clip: ClipId,
        linkage: &str,
        name: &str,
        depth: i32,
    ) -> Option<ClipId> {
        self.stage
            .borrow_mut()
            .attach_movie(clip, linkage, name, depth)
    }

    fn take_defines(&mut self) -> Vec<(ClipId, String, ClipId)> {
        let mut stage = self.stage.borrow_mut();
        let mut defines = Vec::new();
        let mut rest = VecDeque::new();
        for work in std::mem::take(&mut stage.work) {
            match work {
                Work::Define(parent, name, child) => defines.push((parent, name, child)),
                other => rest.push_back(other),
            }
        }
        stage.work = rest;
        defines
    }

    fn take_constructs(&mut self) -> Vec<(ClipId, String)> {
        let mut stage = self.stage.borrow_mut();
        let mut constructs = Vec::new();
        let mut rest = VecDeque::new();
        for work in std::mem::take(&mut stage.work) {
            match work {
                Work::Construct(clip, class) => constructs.push((clip, class)),
                other => rest.push_back(other),
            }
        }
        stage.work = rest;
        constructs
    }

    fn clip_create_empty(&mut self, clip: ClipId, name: &str, depth: i32) -> Option<ClipId> {
        self.stage.borrow_mut().create_empty(clip, name, depth)
    }

    fn clip_create_text_field(
        &mut self,
        clip: ClipId,
        name: &str,
        depth: i32,
        bounds: [f64; 4],
    ) -> Option<ClipId> {
        self.stage
            .borrow_mut()
            .create_text_field(clip, name, depth, bounds)
    }

    fn clip_bounds(&mut self, clip: ClipId, target: Option<ClipId>) -> Option<[f64; 4]> {
        self.stage.borrow().bounds_in(clip, target)
    }

    fn clip_is_text(&mut self, clip: ClipId) -> bool {
        matches!(
            self.stage.borrow().node(clip).map(|n| &n.kind),
            Some(Kind::Text(_))
        )
    }

    fn clip_point(&mut self, clip: ClipId, x: f64, y: f64, to_global: bool) -> Option<(f64, f64)> {
        self.stage.borrow().point_convert(clip, x, y, to_global)
    }

    fn clip_method(&mut self, clip: ClipId, method: &str, args: &[HostValue]) -> Option<HostValue> {
        if method == "loadMovie" || method == "unloadMovie" {
            let url = match args.first() {
                Some(HostValue::String(url)) if method == "loadMovie" => url.to_string(),
                _ => String::new(),
            };
            let image = parse_image_url(&url).and_then(|(name, width, height)| {
                let (w, h) = match (width, height) {
                    (Some(w), Some(h)) => (w, h),
                    _ => {
                        let (w, h) = self.external.image_size(&name)?;
                        (
                            width.unwrap_or(f64::from(w)),
                            height.unwrap_or(f64::from(h)),
                        )
                    }
                };
                Some(LoadedImage {
                    name,
                    width: w,
                    height: h,
                })
            });
            if let Some(node) = self.stage.borrow_mut().node_mut(clip) {
                node.image = image;
            }
            return Some(HostValue::Undefined);
        }
        self.stage.borrow_mut().method(clip, method, args)
    }

    fn fscommand(&mut self, command: &str, argument: &str) -> HostValue {
        self.external.fscommand(command, argument)
    }

    fn external_call(&mut self, name: &str, args: &[HostValue]) -> HostValue {
        self.external.external_call(name, args)
    }

    fn take_root_arrays(&mut self) -> Vec<(String, Vec<HostValue>)> {
        self.external.take_root_arrays()
    }

    fn trace(&mut self, message: &str) {
        self.external.trace(message);
    }

    fn frame_calls(&mut self) -> Vec<FrameCall> {
        self.external.frame_calls()
    }

    fn time_ms(&mut self) -> u32 {
        self.stage.borrow().clock
    }
}

// ---------------------------------------------------------------------------------------------
// The display list
// ---------------------------------------------------------------------------------------------

/// Work queued for the player, run between display-list operations.
enum Work {
    /// Run bytecode with a clip as `this`.
    Code(ClipId, Rc<[u8]>),
    /// Call an event handler, if the clip is still on the display list.
    Event(ClipId, &'static str),
    /// Call a mouse handler with the button's number (Scaleform's `onPress(button)` of the right and middle buttons).
    ButtonEvent(ClipId, &'static str, f64),
    /// Call onUnload on a clip that was just removed.
    Unload(ClipId),
    /// Run the registered class constructor of a clip.
    Construct(ClipId, String),
    /// Name a child on its parent, as an ActionScript property (parent, name, child).
    Define(ClipId, String, ClipId),
    /// Remove the name again (parent, name, child).
    Undefine(ClipId, String, ClipId),
}

/// The 2x3 matrix of a display node, in f64. Translation is in twips.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Mat {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}

impl Mat {
    const IDENTITY: Mat = Mat {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    fn translate(x: f64, y: f64) -> Mat {
        Mat {
            tx: x,
            ty: y,
            ..Mat::IDENTITY
        }
    }

    fn from_gfx(m: &gfx::Matrix) -> Mat {
        Mat {
            a: f64::from(m.a),
            b: f64::from(m.b),
            c: f64::from(m.c),
            d: f64::from(m.d),
            tx: f64::from(m.tx),
            ty: f64::from(m.ty),
        }
    }

    /// `self` after `inner`: a point goes through `inner` first.
    fn compose(self, inner: Mat) -> Mat {
        Mat {
            a: self.a * inner.a + self.c * inner.b,
            b: self.b * inner.a + self.d * inner.b,
            c: self.a * inner.c + self.c * inner.d,
            d: self.b * inner.c + self.d * inner.d,
            tx: self.a * inner.tx + self.c * inner.ty + self.tx,
            ty: self.b * inner.tx + self.d * inner.ty + self.ty,
        }
    }

    fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.tx,
            self.b * x + self.d * y + self.ty,
        )
    }

    fn invert(self) -> Option<Mat> {
        let det = self.a * self.d - self.b * self.c;
        if det.abs() < 1e-12 {
            return None;
        }
        let a = self.d / det;
        let b = -self.b / det;
        let c = -self.c / det;
        let d = self.a / det;
        Some(Mat {
            a,
            b,
            c,
            d,
            tx: -(a * self.tx + c * self.ty),
            ty: -(b * self.tx + d * self.ty),
        })
    }

    fn scale_x(self) -> f64 {
        self.a.hypot(self.b)
    }

    fn scale_y(self) -> f64 {
        self.c.hypot(self.d)
    }

    fn rotation_radians(self) -> f64 {
        self.b.atan2(self.a)
    }

    /// The matrix as a draw transform: twips in, pixels out.
    fn to_affine(self) -> Affine {
        Affine {
            a: (self.a / TWIPS) as f32,
            b: (self.b / TWIPS) as f32,
            c: (self.c / TWIPS) as f32,
            d: (self.d / TWIPS) as f32,
            tx: (self.tx / TWIPS) as f32,
            ty: (self.ty / TWIPS) as f32,
        }
    }
}

/// A rectangle as `[x0, y0, x1, y1]`.
type Bounds = [f64; 4];

fn union(a: Option<Bounds>, b: Option<Bounds>) -> Option<Bounds> {
    match (a, b) {
        (Some(a), Some(b)) => Some([
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ]),
        (a, None) => a,
        (None, b) => b,
    }
}

/// The bounds of a rectangle after transforming it.
fn transform_bounds(m: Mat, b: Bounds) -> Bounds {
    let corners = [
        m.apply(b[0], b[1]),
        m.apply(b[2], b[1]),
        m.apply(b[0], b[3]),
        m.apply(b[2], b[3]),
    ];
    let mut out = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for (x, y) in corners {
        out[0] = out[0].min(x);
        out[1] = out[1].min(y);
        out[2] = out[2].max(x);
        out[3] = out[3].max(y);
    }
    out
}

fn contains(b: Bounds, x: f64, y: f64) -> bool {
    (b[0]..=b[2]).contains(&x) && (b[1]..=b[3]).contains(&y)
}

/// Whether the point (`x`, `y`) is inside or on the triangle `a`, `b`, `c` (the same side of all three edges).
fn point_in_triangle(a: [f32; 2], b: [f32; 2], c: [f32; 2], x: f64, y: f64) -> bool {
    let side = |p: [f32; 2], q: [f32; 2]| {
        (f64::from(q[0]) - f64::from(p[0])) * (y - f64::from(p[1]))
            - (f64::from(q[1]) - f64::from(p[1])) * (x - f64::from(p[0]))
    };
    let (d1, d2, d3) = (side(a, b), side(b, c), side(c, a));
    let negative = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let positive = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(negative && positive)
}

/// Color transform of `inner`, then `outer`.
fn combine(outer: &ColorTransform, inner: &ColorTransform) -> ColorTransform {
    ColorTransform {
        mul: std::array::from_fn(|i| outer.mul[i] * inner.mul[i]),
        add: std::array::from_fn(|i| outer.mul[i] * inner.add[i] + outer.add[i]),
    }
}

fn color_from_gfx(c: &gfx::ColorTransform) -> ColorTransform {
    let mut out = ColorTransform::default();
    if c.has_mul {
        out.mul = std::array::from_fn(|i| c.mul[i] as f32 / 256.0);
    }
    if c.has_add {
        out.add = std::array::from_fn(|i| c.add[i] as f32 / 255.0);
    }
    out
}

/// Where a timeline's frames come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Root,
    Sprite(u16),
    /// A clip made by createEmptyMovieClip(): it has no frames.
    Empty,
}

#[derive(Debug, Clone)]
struct Timeline {
    source: Source,
    current: u32,
    playing: bool,
}

#[derive(Debug, Clone)]
struct TextState {
    /// The text as shown: markup stripped.
    text: String,
    /// The HTML last given to the field, if it was given as HTML.
    html: Option<String>,
    /// The variable whose value the field shows, if it has one.
    variable: Option<String>,
    font: Option<u16>,
    size: f32,
    color: [u8; 4],
    shadow_style: Option<Rc<str>>,
    shadow_offsets: Rc<[[f32; 2]]>,
    shadow_color: u32,
    /// Local bounds, in twips.
    bounds: Bounds,
    /// Paragraph alignment, as [`TextContent::align`].
    align: u8,
    /// Whether a line too wide for the field breaks at a space, as [`TextContent::word_wrap`].
    word_wrap: bool,
    /// The field's `autoSize` as the movie set it: "none", "left", "right" or "center".
    auto_size: String,
    /// The field's `scroll`: the number of its top visible line, from 1.
    scroll: u32,
    /// The colour of each character under the HTML's `<font color>` tags (see [`markup_colours`]); empty for none.
    colours: Vec<Option<[u8; 4]>>,
    /// Whether the movie's field is an input field (the EditText's ReadOnly flag is clear): its `type` until a script
    /// sets it.
    input: bool,
}

impl TextState {
    fn from_edit(e: &EditText) -> TextState {
        let initial = e.initial_text.clone().unwrap_or_default();
        let b = e.bounds;
        let (text, html) = if e.html {
            (strip_markup(&initial), Some(initial))
        } else {
            (initial, None)
        };
        let colours = html.as_deref().map(markup_colours).unwrap_or_default();
        TextState {
            text,
            html,
            variable: (!e.variable_name.is_empty()).then(|| e.variable_name.clone()),
            font: e.font_id,
            size: e.font_height.map_or(12.0, |h| f32::from(h) / TWIPS as f32),
            color: e.text_color.unwrap_or([0, 0, 0, 255]),
            shadow_style: None,
            shadow_offsets: Rc::from([]),
            shadow_color: 0,
            bounds: [
                f64::from(b.x),
                f64::from(b.y),
                f64::from(b.x + b.width),
                f64::from(b.y + b.height),
            ],
            // The layout's alignment: 0 left, 1 right, 2 center, 3 justify (drawn left)
            align: match e.layout.map(|l| l.alignment) {
                Some(1) => 1,
                Some(2) => 2,
                _ => 0,
            },
            word_wrap: e.word_wrap,
            auto_size: if e.autosize { "left" } else { "none" }.to_string(),
            scroll: 1,
            colours,
            input: !e.read_only,
        }
    }
}

// Scaleform's shadowStyle uses s{x,y}{x,y}… for a sequence of offsets.
fn shadow_offsets(style: &str) -> Rc<[[f32; 2]]> {
    let Some(offsets) = style.trim().strip_prefix('s') else {
        return Rc::from([]);
    };
    offsets
        .split('}')
        .filter_map(|offset| {
            let (x, y) = offset.trim().strip_prefix('{')?.split_once(',')?;
            let x = x.trim().parse::<f32>().ok()?;
            let y = y.trim().parse::<f32>().ok()?;
            (x.is_finite() && y.is_finite()).then_some([x, y])
        })
        .collect()
}

/// Escape the characters that HTML markup uses.
fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The clip event flag of an onClipEvent handler's method name ("onEnterFrame").
fn clip_event_flag(name: &str) -> Option<u32> {
    Some(match name {
        "onKeyUp" => 1 << 0,
        "onKeyDown" => 1 << 1,
        "onMouseUp" => 1 << 2,
        "onMouseDown" => 1 << 3,
        "onMouseMove" => 1 << 4,
        "onUnload" => 1 << 5,
        "onEnterFrame" => CLIP_EVENT_ENTER_FRAME,
        "onLoad" => CLIP_EVENT_LOAD,
        "onDragOver" => 1 << 8,
        "onRollOut" => 1 << 9,
        "onRollOver" => 1 << 10,
        "onReleaseOutside" => 1 << 11,
        "onRelease" => 1 << 12,
        "onPress" => 1 << 13,
        _ => return None,
    })
}

/// Alternating text and tags. A less-than sign followed by a space is literal text,
/// as in the tactics movie's health conditions.
fn markup_parts(mut rest: &str) -> impl Iterator<Item = (&str, Option<&str>)> {
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        for (start, _) in rest.match_indices('<') {
            let tail = &rest[start + 1..];
            let name = tail.strip_prefix('/').unwrap_or(tail);
            if !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '!') {
                continue;
            }
            if let Some((tag, after)) = tail.split_once('>') {
                let shown = &rest[..start];
                rest = after;
                return Some((shown, Some(tag)));
            }
        }
        Some((std::mem::take(&mut rest), None))
    })
}

/// Remove HTML tags, and decode the common entities.
fn strip_markup(html: &str) -> String {
    let mut text = String::new();
    for (shown, tag) in markup_parts(html) {
        text.push_str(shown);
        // An inline image takes one place in the text (see [`markup_images`]).
        if tag.is_some_and(is_img_tag) {
            text.push(IMAGE_PLACEHOLDER);
        }
    }
    decode_entities(&text)
}

/// The character [`strip_markup`] leaves where an `<img>` tag was: the field draws the image there.
pub const IMAGE_PLACEHOLDER: char = '\u{FFFC}';

fn is_img_tag(tag: &str) -> bool {
    let tag = tag.trim_start();
    tag.len() >= 4
        && tag.is_char_boundary(3)
        && tag[..3].eq_ignore_ascii_case("img")
        && tag[3..].starts_with(|c: char| c.is_whitespace() || c == '/')
}

/// The `src` and `vspace` of each `<img src='name' vspace='-10' .../>` tag of `html`, in order: the name of an asset the
/// movie exports (the money strings of `ItemUtils.FormatMoneyString` carry `ico_gold`, `ico_silver` and `ico_copper`,
/// all `align='baseline' vspace='-10'`) and the margin under the image in pixels. One per [`IMAGE_PLACEHOLDER`] of
/// [`strip_markup`]'s text; an empty name when the tag has no `src`, a margin of 0 when it has no `vspace`.
fn markup_images(html: &str) -> Vec<(String, f32)> {
    // The value of `key=` in a tag (the lower-cased copy has the same byte offsets; the value keeps its own case)
    fn attribute<'a>(tag: &'a str, key: &str) -> &'a str {
        tag.to_ascii_lowercase().find(key).map_or("", |at| {
            tag[at + key.len()..]
                .trim_start_matches(['\'', '"'])
                .split(['\'', '"', ' ', '/'])
                .next()
                .unwrap_or("")
        })
    }
    markup_parts(html)
        .filter_map(|(_, tag)| tag.filter(|tag| is_img_tag(tag)))
        .map(|tag| {
            let vspace = attribute(tag, "vspace=").parse().unwrap_or(0.0);
            (attribute(tag, "src=").to_string(), vspace)
        })
        .collect()
}

fn decode_entities(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

/// The colour each character of [`strip_markup`]'s text has under the `<font color='#rrggbb'>` tags of `html`: None
/// for a character the field's own colour draws. Empty when no tag sets a colour (the item examine lines: the unmet
/// requirement `#cc0000`, the bonuses `#55ff22`).
fn markup_colours(html: &str) -> Vec<Option<[u8; 4]>> {
    let mut out = Vec::new();
    let mut stack: Vec<Option<[u8; 4]>> = Vec::new();
    for (text, tag) in markup_parts(html) {
        let colour = stack.last().copied().flatten();
        out.extend(std::iter::repeat_n(
            colour,
            decode_entities(text).chars().count(),
        ));
        let Some(tag) = tag else { continue };
        let lower = tag.to_ascii_lowercase();
        if is_img_tag(tag) {
            out.push(colour);
        } else if lower.starts_with("font") {
            let set = lower.split_once("color=").and_then(|(_, value)| {
                let value = value
                    .trim_start_matches(['\'', '"'])
                    .trim_start_matches('#');
                let hex: String = value.chars().take_while(char::is_ascii_hexdigit).collect();
                let c = u32::from_str_radix(&hex, 16).ok()?;
                Some([(c >> 16) as u8, (c >> 8) as u8, c as u8, 255])
            });
            stack.push(set.or(colour));
        } else if lower.starts_with("/font") {
            stack.pop();
        }
    }
    if out.iter().all(Option::is_none) {
        out.clear();
    }
    out
}

#[derive(Debug)]
enum Kind {
    /// A movie clip, the root, or a sprite instance.
    Clip(Timeline),
    Shape,
    Bitmap,
    Text(TextState),
}

/// One onClipEvent handler of a placed clip.
#[derive(Debug)]
struct ClipEvent {
    flags: u32,
    /// The key of a key press event.
    key: u8,
    code: Rc<[u8]>,
}

#[derive(Debug)]
struct Node {
    kind: Kind,
    /// The character this node instantiates (0 for the root and empty clips).
    character: u16,
    parent: Option<ClipId>,
    name: Option<String>,
    /// The name Flash gives a clip the timeline placed without one (`instance<N>`): the parent holds the clip under it, so
    /// a `for in` over the parent visits it. `_name` stays empty.
    auto_name: Option<String>,
    depth: i32,
    matrix: Mat,
    color: ColorTransform,
    /// _alpha, 0..100.
    alpha: f64,
    visible: bool,
    clip_depth: u16,
    /// The clip set as this node's mask with `setMask`.
    mask: Option<ClipId>,
    /// The image `loadMovie` put in this clip. It replaces the clip's own content.
    image: Option<LoadedImage>,
    blend: u8,
    /// Placed by the timeline (and not by a script). Only these are removed when a rewind drops them.
    from_timeline: bool,
    children: BTreeMap<i32, ClipId>,
    clip_actions: Vec<ClipEvent>,
}

impl Node {
    fn new(kind: Kind, character: u16) -> Node {
        Node {
            kind,
            character,
            parent: None,
            name: None,
            auto_name: None,
            depth: 0,
            matrix: Mat::IDENTITY,
            color: ColorTransform::default(),
            alpha: 100.0,
            visible: true,
            clip_depth: 0,
            mask: None,
            image: None,
            blend: 0,
            from_timeline: false,
            children: BTreeMap::new(),
            clip_actions: Vec::new(),
        }
    }

    fn is_clip(&self) -> bool {
        matches!(self.kind, Kind::Clip(_))
    }
}

/// Apply the properties of a PlaceObject to a node.
fn apply_props(node: &mut Node, p: &PlaceObject) {
    if let Some(m) = &p.matrix {
        node.matrix = Mat::from_gfx(m);
    }
    if let Some(c) = &p.color_transform {
        node.color = color_from_gfx(c);
    }
    if let Some(clip_depth) = p.clip_depth {
        node.clip_depth = clip_depth;
    }
    if let Some(visible) = p.visible {
        node.visible = visible;
    }
    if let Some(blend) = p.blend_mode {
        node.blend = blend;
    }
}

/// The frames of a timeline.
fn frames_of(movie: &Movie, source: Source) -> &[Frame] {
    match source {
        Source::Root => &movie.timeline,
        Source::Sprite(id) => match movie.characters.get(&id) {
            Some(Character::Sprite(sprite)) => &sprite.frames,
            _ => &[],
        },
        Source::Empty => &[],
    }
}

/// The frame with this label (case-insensitive).
fn find_label(frames: &[Frame], label: &str) -> Option<u32> {
    frames
        .iter()
        .position(|f| f.labels.iter().any(|l| l.eq_ignore_ascii_case(label)))
        .map(|i| i as u32)
}

/// DoInitAction blocks, in file order: the root timeline's first, then those of its sprites by
/// sprite id. The order matters, because a block can use the classes an earlier one defines.
fn collect_init_blocks(movie: &Movie) -> Vec<Rc<[u8]>> {
    let mut blocks: Vec<Rc<[u8]>> = Vec::new();
    let mut add = |frames: &[Frame]| {
        for frame in frames {
            for init in &frame.init_actions {
                blocks.push(Rc::from(init.actions.as_slice()));
            }
        }
    };
    add(&movie.timeline);
    let mut sprites: Vec<(&u16, &Character)> = movie.characters.iter().collect();
    sprites.sort_by_key(|(id, _)| **id);
    for (_, character) in sprites {
        if let Character::Sprite(sprite) = character {
            add(&sprite.frames);
        }
    }
    blocks
}

/// The display list and the timelines. Shared between the host and the player.
/// The advance of each glyph code of a font (None: the glyph has none).
type GlyphAdvances = HashMap<u16, Option<f32>>;

struct Stage {
    movie: Rc<Movie>,
    /// Nodes by ClipId. Removed nodes leave a hole, and their ids are never reused.
    nodes: Vec<Option<Node>>,
    /// Linkage names by character id.
    export_names: HashMap<u16, String>,
    init_blocks: Vec<Rc<[u8]>>,
    work: VecDeque<Work>,
    /// Milliseconds, for getTimer() and the intervals.
    clock: u32,
    /// The mouse in stage pixels.
    mouse: (f64, f64),
    hover: Option<ClipId>,
    pressed: Option<ClipId>,
    /// The clip a right or middle press went to, with the button's number.
    pressed_other: Option<(ClipId, f64)>,
    /// The clip `startDrag` set following the mouse, and its offset from the mouse in its parent's coordinates, in twips.
    dragged: Option<(ClipId, f64, f64)>,
    /// The picture the host holds at the mouse while a drag the movie handed to the game runs (see
    /// [`Player::show_drag_icon`]), with its offset from the mouse in twips.
    drag_icon: Option<(ClipId, f64, f64)>,
    /// How many clips the timeline placed without a name so far (see `Node::auto_name`).
    auto_names: u32,
    /// The last left press that was not the second of a double click: its clock time and place.
    last_left_press: Option<(u32, f64, f64)>,
    nesting: u32,
    /// The onLoad events of the clips started while a clip's frame 1 is placed, in order. See
    /// [`Stage::start_clip`].
    load_frames: Vec<Vec<ClipId>>,
    /// The advance of each glyph code of a font, by font id, built when a field of that font first measures its
    /// text (the movie's fonts do not change, and a field measures each time its text or width is read).
    glyph_advances: RefCell<HashMap<u16, Rc<GlyphAdvances>>>,
}

impl Stage {
    fn new(movie: Rc<Movie>) -> Stage {
        let export_names = movie
            .exports
            .iter()
            .map(|(name, &id)| (id, name.clone()))
            .collect();
        let init_blocks = collect_init_blocks(&movie);
        let root = Node::new(
            Kind::Clip(Timeline {
                source: Source::Root,
                current: 0,
                playing: false,
            }),
            0,
        );
        Stage {
            movie,
            nodes: vec![Some(root)],
            export_names,
            init_blocks,
            work: VecDeque::new(),
            clock: 0,
            mouse: (0.0, 0.0),
            hover: None,
            pressed: None,
            pressed_other: None,
            dragged: None,
            drag_icon: None,
            auto_names: 0,
            last_left_press: None,
            nesting: 0,
            load_frames: Vec::new(),
            glyph_advances: RefCell::default(),
        }
    }

    /// Move the clips `startDrag` and the host's drag icon hold to where the mouse is, keeping their offsets.
    fn follow_mouse(&mut self) {
        for held in [self.dragged, self.drag_icon].into_iter().flatten() {
            let (id, dx, dy) = held;
            let Some(parent) = self.node(id).and_then(|n| n.parent) else {
                continue;
            };
            let (mx, my) = self.mouse_local(parent);
            if let Some(node) = self.node_mut(id) {
                node.matrix.tx = mx + dx;
                node.matrix.ty = my + dy;
            }
        }
    }

    /// Whether a left press at `(x, y)` is the second press of a double click: within [`DOUBLE_CLICK_MS`] of the
    /// last press and [`DOUBLE_CLICK_PIXELS`] from it. A double click ends the pair, so a third press is a single one.
    fn left_press_is_double(&mut self, x: f64, y: f64) -> bool {
        let now = self.clock;
        let double = self.last_left_press.is_some_and(|(time, px, py)| {
            now.wrapping_sub(time) < DOUBLE_CLICK_MS
                && (x - px).abs() <= DOUBLE_CLICK_PIXELS
                && (y - py).abs() <= DOUBLE_CLICK_PIXELS
        });
        self.last_left_press = if double { None } else { Some((now, x, y)) };
        double
    }

    fn start_root(&mut self) {
        let opened = self.open_batch();
        let actions = self.place_initial(ClipId::ROOT);
        self.close_batch(opened);
        // The init blocks run in file order, with the root as `this`, after the frame's placements have
        // defined their names and before anything else of the frame (class constructors, `load` events,
        // frame actions): a movie's tag order puts its DoInitActions after the PlaceObjects of frame 1
        // (`itemupgrade.gfx`: three placements, then the init action of `ItemUpgrade`, which reads
        // `_root.ScrollingDescription_mc`), and the player instantiates a placed clip without running its
        // class until the frame's init actions have run.
        let (defines, rest): (VecDeque<Work>, VecDeque<Work>) = std::mem::take(&mut self.work)
            .into_iter()
            .partition(|work| matches!(work, Work::Define(..)));
        self.work = defines;
        for block in self.init_blocks.clone() {
            self.work.push_back(Work::Code(ClipId::ROOT, block));
        }
        self.work.extend(rest);
        self.queue_code(ClipId::ROOT, actions);
    }

    // -----------------------------------------------------------------------------------------
    // Node access
    // -----------------------------------------------------------------------------------------

    fn node(&self, id: ClipId) -> Option<&Node> {
        self.nodes.get(id.0 as usize)?.as_ref()
    }

    fn node_mut(&mut self, id: ClipId) -> Option<&mut Node> {
        self.nodes.get_mut(id.0 as usize)?.as_mut()
    }

    fn alive(&self, id: ClipId) -> bool {
        self.node(id).is_some()
    }

    fn timeline(&self, id: ClipId) -> Option<&Timeline> {
        match &self.node(id)?.kind {
            Kind::Clip(timeline) => Some(timeline),
            _ => None,
        }
    }

    fn timeline_mut(&mut self, id: ClipId) -> Option<&mut Timeline> {
        match &mut self.node_mut(id)?.kind {
            Kind::Clip(timeline) => Some(timeline),
            _ => None,
        }
    }

    fn current_frame(&self, id: ClipId) -> Option<u32> {
        self.timeline(id).map(|t| t.current)
    }

    /// The number of frames that play, and the number the movie declares.
    fn frame_totals(&self, id: ClipId) -> Option<(usize, u32)> {
        let source = self.timeline(id)?.source;
        let declared = match source {
            Source::Root => u32::from(self.movie.frame_count),
            Source::Sprite(sprite) => match self.movie.characters.get(&sprite) {
                Some(Character::Sprite(s)) => u32::from(s.frame_count),
                _ => 0,
            },
            Source::Empty => 1,
        };
        Some((frames_of(&self.movie, source).len(), declared))
    }

    fn frame_count(&self, id: ClipId) -> u32 {
        self.frame_totals(id).map_or(0, |(n, _)| n as u32)
    }

    /// The dotted path of a clip from the root, for the development log (`#<character>` for an unnamed clip).
    fn path_of(&self, id: ClipId) -> String {
        let mut names = Vec::new();
        let mut current = Some(id);
        while let Some(node) = current.and_then(|c| self.node(c)) {
            names.push(
                node.name
                    .clone()
                    .unwrap_or_else(|| format!("#{}", node.character)),
            );
            current = node.parent;
        }
        names.reverse();
        names.join(".")
    }

    /// All clips on the display list, the root first.
    fn tree_clips(&self) -> Vec<ClipId> {
        let mut out = Vec::new();
        let mut stack = vec![ClipId::ROOT];
        while let Some(id) = stack.pop() {
            let Some(node) = self.node(id) else { continue };
            if !node.is_clip() {
                continue;
            }
            out.push(id);
            stack.extend(node.children.values().rev().copied());
        }
        out
    }

    /// A node and everything in it.
    fn subtree(&self, id: ClipId) -> Vec<ClipId> {
        let mut out = Vec::new();
        let mut stack = vec![id];
        while let Some(current) = stack.pop() {
            if let Some(node) = self.node(current) {
                out.push(current);
                stack.extend(node.children.values().copied());
            }
        }
        out
    }

    /// The text fields that show a variable.
    fn text_bindings(&self) -> Vec<(ClipId, String)> {
        self.nodes
            .iter()
            .enumerate()
            .filter_map(|(i, node)| match node.as_ref()?.kind {
                Kind::Text(TextState {
                    variable: Some(ref variable),
                    ..
                }) => Some((ClipId(i as u32), variable.clone())),
                _ => None,
            })
            .collect()
    }

    fn set_text(&mut self, id: ClipId, text: &str) {
        if let Some(Node {
            kind: Kind::Text(state),
            ..
        }) = self.node_mut(id)
        {
            if state.text != text {
                state.text = text.to_string();
                state.html = None;
                state.colours.clear();
            }
        }
    }

    /// Assign the `text` or `htmlText` property of a text field. HTML is stripped for display.
    fn set_text_property(&mut self, id: ClipId, html: bool, value: &str) {
        if let Some(Node {
            kind: Kind::Text(state),
            ..
        }) = self.node_mut(id)
        {
            if html {
                state.text = strip_markup(value);
                state.html = Some(value.to_string());
                state.colours = markup_colours(value);
            } else {
                state.text = value.to_string();
                state.html = None;
                state.colours.clear();
            }
        }
    }

    fn queue_code(&mut self, id: ClipId, actions: Vec<Rc<[u8]>>) {
        for action in actions {
            self.work.push_back(Work::Code(id, action));
        }
    }

    // -----------------------------------------------------------------------------------------
    // Children
    // -----------------------------------------------------------------------------------------

    fn child_at(&self, parent: ClipId, depth: i32) -> Option<ClipId> {
        self.node(parent)?.children.get(&depth).copied()
    }

    /// Put a node at a depth of a parent, replacing what is there. Returns its id.
    fn add_child(
        &mut self,
        parent: ClipId,
        depth: i32,
        mut node: Node,
        name: Option<String>,
    ) -> ClipId {
        self.remove_child(parent, depth);
        node.parent = Some(parent);
        node.depth = depth;
        node.name.clone_from(&name);
        if name.is_none() && node.is_clip() {
            self.auto_names += 1;
            node.auto_name = Some(format!("instance{}", self.auto_names));
        }
        let defined = name.or_else(|| node.auto_name.clone());

        let id = ClipId(self.nodes.len() as u32);
        if self.nodes.len() >= MAX_NODES {
            self.nodes.push(None);
            return id;
        }
        self.nodes.push(Some(node));
        if let Some(parent_node) = self.node_mut(parent) {
            parent_node.children.insert(depth, id);
        }
        if let Some(name) = defined {
            self.work.push_back(Work::Define(parent, name, id));
        }
        id
    }

    /// Remove the child at a depth, with everything in it.
    fn remove_child(&mut self, parent: ClipId, depth: i32) -> Option<ClipId> {
        let child = self.node_mut(parent)?.children.remove(&depth)?;
        let subtree = self.subtree(child);
        let (name, is_clip) = {
            let node = self.node(child)?;
            (
                node.name.clone().or_else(|| node.auto_name.clone()),
                node.is_clip(),
            )
        };

        if let Some(name) = name {
            self.work.push_back(Work::Undefine(parent, name, child));
        }
        if is_clip {
            self.work.push_back(Work::Unload(child));
        }
        if self.hover.is_some_and(|h| subtree.contains(&h)) {
            self.hover = None;
        }
        if self.pressed.is_some_and(|p| subtree.contains(&p)) {
            self.pressed = None;
        }
        for id in subtree {
            self.nodes[id.0 as usize] = None;
        }
        Some(child)
    }

    /// A node for a character, if it can be placed.
    fn make_node(&self, character: u16) -> Option<Node> {
        let kind = match self.movie.characters.get(&character)? {
            Character::Sprite(_) => Kind::Clip(Timeline {
                source: Source::Sprite(character),
                current: 0,
                playing: false,
            }),
            Character::Shape(_) => Kind::Shape,
            Character::ExternalImage(_) => Kind::Bitmap,
            Character::EditText(e) => Kind::Text(TextState::from_edit(e)),
            Character::Font(_) => return None,
        };
        Some(Node::new(kind, character))
    }

    /// Open the load batch of a frame's placements, unless one is open (a nested clip's first frame
    /// belongs to the batch of the frame that placed it). Returns whether this call opened it.
    fn open_batch(&mut self) -> bool {
        if self.load_frames.is_empty() {
            self.load_frames.push(Vec::new());
            true
        } else {
            false
        }
    }

    /// Close the batch `open_batch` opened: the onLoad events of every clip the frame placed are queued
    /// now, after all of the frame's placements (and the names they define).
    fn close_batch(&mut self, opened: bool) {
        if !opened {
            return;
        }
        for load in self.load_frames.pop().unwrap_or_default() {
            self.work.push_back(Work::Event(load, "onLoad"));
        }
    }

    /// Set up a new sprite instance: its class constructor, first frame and onLoad.
    ///
    /// Ordering rules (tests: `tests/order.rs`; the harness `scripts/gui_order_harness.sh` checks them
    /// on every screen of the install):
    /// 1. The placements of a whole frame, with the names they define, are made before any `load`
    ///    event of that frame runs (`open_batch` / `close_batch` around a frame's placements). A
    ///    sibling placed later in the frame is then there when an earlier one initialises.
    /// 2. A clip's onLoad runs before the onLoad of the clips it places (pre-order, depth order): a
    ///    parent's init can then register init functions on its children (`AddInitFunction`), which
    ///    the children's own init runs.
    /// 3. A clip's frame actions run before the frame's onLoad events, nested clips' first.
    fn start_clip(&mut self, clip: ClipId, class: Option<String>) {
        if let Some(class) = class {
            self.work.push_back(Work::Construct(clip, class));
        }
        self.load_frames.push(Vec::new());
        let actions = self.place_initial(clip);
        let nested = self.load_frames.pop().unwrap_or_default();
        self.queue_code(clip, actions);

        let mut loads = vec![clip];
        loads.extend(nested);
        match self.load_frames.last_mut() {
            Some(frame) => frame.extend(loads),
            None => {
                for load in loads {
                    self.work.push_back(Work::Event(load, "onLoad"));
                }
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Timelines
    // -----------------------------------------------------------------------------------------

    /// Place frame 1 of a clip, without running its actions. Returns those actions.
    fn place_initial(&mut self, clip: ClipId) -> Vec<Rc<[u8]>> {
        if self.nesting >= MAX_NESTING {
            return Vec::new();
        }
        let total = self.frame_count(clip);
        if let Some(timeline) = self.timeline_mut(clip) {
            timeline.current = 0;
            timeline.playing = total > 1;
        }

        self.nesting += 1;
        let actions = self.execute_frame(clip, 0, &mut BTreeSet::new());
        self.nesting -= 1;
        actions
    }

    /// Run the controls of one frame: placements and removals now, and the actions returned.
    /// `seen` collects the depths the frame places, for rewinds.
    fn execute_frame(
        &mut self,
        clip: ClipId,
        frame: u32,
        seen: &mut BTreeSet<i32>,
    ) -> Vec<Rc<[u8]>> {
        let movie = Rc::clone(&self.movie);
        let Some(source) = self.timeline(clip).map(|t| t.source) else {
            return Vec::new();
        };
        let Some(frame) = frames_of(&movie, source).get(frame as usize) else {
            return Vec::new();
        };

        let mut actions = Vec::new();
        for control in &frame.controls {
            match control {
                Control::PlaceObject(p) => self.place(clip, p, seen),
                Control::RemoveObject(r) => {
                    self.remove_child(clip, timeline_depth(r.depth));
                }
                Control::DoAction(d) => actions.push(Rc::from(d.actions.as_slice())),
            }
        }
        actions
    }

    /// Port of Clip::placeObject: place, move or update the object at the placement's depth.
    fn place(&mut self, parent: ClipId, p: &PlaceObject, seen: &mut BTreeSet<i32>) {
        let depth = timeline_depth(p.depth);

        if let Some(old) = self.child_at(parent, depth) {
            let Some(old_node) = self.node(old) else {
                return;
            };
            let (old_character, old_from_timeline) = (old_node.character, old_node.from_timeline);

            // Changing what is already there
            if p.has_move && p.character_id.is_none_or(|c| c == old_character) {
                if let Some(node) = self.node_mut(old) {
                    apply_props(node, p);
                    node.from_timeline = true;
                }
                return;
            }

            // A rewind replays the placements; the instances that stay are kept
            if !p.has_move && old_from_timeline && p.character_id == Some(old_character) {
                if let Some(node) = self.node_mut(old) {
                    apply_props(node, p);
                }
                seen.insert(depth);
                return;
            }
        }

        let Some(character) = p.character_id else {
            return;
        };
        let Some(mut node) = self.make_node(character) else {
            return;
        };
        node.clip_actions = p
            .clip_actions
            .iter()
            .map(|a| ClipEvent {
                flags: a.event_flags,
                key: a.key_code,
                code: Rc::from(a.actions.as_slice()),
            })
            .collect();

        // A replacement keeps the transformation and colors of what it replaces
        if p.has_move {
            if let Some(old_node) = self.child_at(parent, depth).and_then(|old| self.node(old)) {
                node.matrix = old_node.matrix;
                node.color = old_node.color;
            }
        }
        apply_props(&mut node, p);
        node.from_timeline = true;

        let is_clip = node.is_clip();
        let class = p
            .class_name
            .clone()
            .or_else(|| self.export_names.get(&character).cloned());
        let child = self.add_child(parent, depth, node, p.name.clone());
        seen.insert(depth);
        if is_clip {
            self.start_clip(child, class);
        }
    }

    /// Show a frame of a clip. Going forward runs its placements and actions. Going back replays
    /// the placements from the start, keeping the instances that stay.
    fn enter_frame(&mut self, clip: ClipId, target: u32) {
        let Some(current) = self.current_frame(clip) else {
            return;
        };
        if target == current {
            return;
        }
        if let Some(timeline) = self.timeline_mut(clip) {
            timeline.current = target;
        }

        if target == current + 1 {
            let opened = self.open_batch();
            let actions = self.execute_frame(clip, target, &mut BTreeSet::new());
            self.close_batch(opened);
            self.queue_code(clip, actions);
            return;
        }

        let opened = self.open_batch();
        let mut seen = BTreeSet::new();
        for frame in 0..=target {
            // The actions of the replayed frames don't run
            let _ = self.execute_frame(clip, frame, &mut seen);
        }

        // What the timeline doesn't place at this frame is gone
        let stale: Vec<i32> = match self.node(clip) {
            Some(node) => node
                .children
                .iter()
                .filter_map(|(&depth, &child)| {
                    let child = self.node(child)?;
                    (child.from_timeline && !seen.contains(&depth)).then_some(depth)
                })
                .collect(),
            None => Vec::new(),
        };
        for depth in stale {
            self.remove_child(clip, depth);
        }

        let actions = self.execute_frame(clip, target, &mut BTreeSet::new());
        self.close_batch(opened);
        self.queue_code(clip, actions);
    }

    fn goto_frame(&mut self, clip: ClipId, frame: u32, play: bool) {
        let total = self.frame_count(clip);
        if total == 0 {
            return;
        }
        if let Some(timeline) = self.timeline_mut(clip) {
            timeline.playing = play;
        }
        self.enter_frame(clip, frame.min(total - 1));
    }

    fn goto_label(&mut self, clip: ClipId, label: &str, play: bool) -> bool {
        let movie = Rc::clone(&self.movie);
        let Some(source) = self.timeline(clip).map(|t| t.source) else {
            return false;
        };
        let Some(frame) = find_label(frames_of(&movie, source), label) else {
            return false;
        };
        self.goto_frame(clip, frame, play);
        true
    }

    fn set_playing(&mut self, clip: ClipId, playing: bool) {
        if let Some(timeline) = self.timeline_mut(clip) {
            timeline.playing = playing;
        }
    }

    /// The actions of a frame for callFrame(). The frame is a number (1-based) or a label.
    fn frame_actions(&self, clip: ClipId, frame: &HostValue) -> Option<Rc<[u8]>> {
        let timeline = self.timeline(clip)?;
        let frames = frames_of(&self.movie, timeline.source);
        let current = timeline.current as usize;
        let index = match frame {
            HostValue::Number(n) if *n >= 1.0 => *n as usize - 1,
            HostValue::String(s) => match s.trim().parse::<f64>() {
                Ok(n) if n >= 1.0 => n as usize - 1,
                Ok(_) => current,
                Err(_) => find_label(frames, s)? as usize,
            },
            _ => current,
        };

        // Each block ends with its END action, which is dropped when the blocks are joined
        let mut code = Vec::new();
        for control in &frames.get(index)?.controls {
            if let Control::DoAction(d) = control {
                let body: &[u8] = match d.actions.split_last() {
                    Some((&0, rest)) => rest,
                    _ => &d.actions,
                };
                code.extend_from_slice(body);
            }
        }
        if code.is_empty() {
            return None;
        }
        code.push(0);
        Some(Rc::from(code))
    }

    /// Advance a clip by one frame, then the clips in it, then send onEnterFrame.
    fn advance(&mut self, clip: ClipId) {
        // Children placed by this frame must run their first-frame actions before they can
        // advance. Snapshot the existing children before entering the parent's next frame.
        let children: Vec<ClipId> = match self.node(clip) {
            Some(node) => node.children.values().copied().collect(),
            None => Vec::new(),
        };
        if let Some((playing, current)) = self.timeline(clip).map(|t| (t.playing, t.current)) {
            let total = self.frame_count(clip);
            if playing && total > 1 {
                let next = if current + 1 < total { current + 1 } else { 0 };
                self.enter_frame(clip, next);
            }
        }

        for child in children {
            if self.node(child).is_some_and(Node::is_clip) {
                self.advance(child);
            }
        }
        self.work.push_back(Work::Event(clip, "onEnterFrame"));
    }

    // -----------------------------------------------------------------------------------------
    // Duplicates, attached and empty clips, text fields
    // -----------------------------------------------------------------------------------------

    fn duplicate(&mut self, clip: ClipId, name: &str, depth: i32) -> Option<ClipId> {
        let source = self.node(clip)?;
        let parent = source.parent?;
        let Kind::Clip(timeline) = &source.kind else {
            return None;
        };
        let mut copy = Node::new(
            Kind::Clip(Timeline {
                source: timeline.source,
                current: 0,
                playing: false,
            }),
            source.character,
        );
        copy.matrix = source.matrix;
        copy.color = source.color;
        copy.alpha = source.alpha;
        copy.visible = source.visible;
        copy.clip_depth = source.clip_depth;
        copy.blend = source.blend;

        let id = self.add_child(parent, depth, copy, Some(name.to_string()));
        // Like the C++, the copy's first frame runs without its actions
        let _ = self.place_initial(id);
        Some(id)
    }

    fn remove_clip(&mut self, clip: ClipId) {
        let Some(node) = self.node(clip) else {
            return;
        };
        let (Some(parent), depth) = (node.parent, node.depth) else {
            return;
        };
        if self.child_at(parent, depth) == Some(clip) {
            self.remove_child(parent, depth);
        }
    }

    fn attach_movie(
        &mut self,
        parent: ClipId,
        linkage: &str,
        name: &str,
        depth: i32,
    ) -> Option<ClipId> {
        // A symbol the movie imports (ImportAssets2) attaches by its name too
        let character = *self
            .movie
            .exports
            .get(linkage)
            .or_else(|| self.movie.imports.get(linkage))?;
        let node = self.make_node(character)?;
        let is_clip = node.is_clip();
        let child = self.add_child(parent, depth, node, Some(name.to_string()));
        if is_clip {
            self.start_clip(child, Some(linkage.to_string()));
        }
        Some(child)
    }

    fn create_empty(&mut self, parent: ClipId, name: &str, depth: i32) -> Option<ClipId> {
        let node = Node::new(
            Kind::Clip(Timeline {
                source: Source::Empty,
                current: 0,
                playing: false,
            }),
            0,
        );
        Some(self.add_child(parent, depth, node, Some(name.to_string())))
    }

    fn create_text_field(
        &mut self,
        parent: ClipId,
        name: &str,
        depth: i32,
        bounds: [f64; 4],
    ) -> Option<ClipId> {
        let [x, y, width, height] = bounds;
        let mut node = Node::new(
            Kind::Text(TextState {
                text: String::new(),
                html: None,
                variable: None,
                font: None,
                size: 12.0,
                color: [0, 0, 0, 255],
                shadow_style: None,
                shadow_offsets: Rc::from([]),
                shadow_color: 0,
                bounds: [0.0, 0.0, width * TWIPS, height * TWIPS],
                align: 0,
                word_wrap: false,
                auto_size: "none".to_string(),
                scroll: 1,
                colours: Vec::new(),
                input: false,
            }),
            0,
        );
        node.matrix = Mat::translate(x * TWIPS, y * TWIPS);
        Some(self.add_child(parent, depth, node, Some(name.to_string())))
    }

    /// The onClipEvent code of a clip for an event flag.
    fn clip_event_actions(&self, clip: ClipId, flag: u32) -> Vec<Rc<[u8]>> {
        match self.node(clip) {
            Some(node) => node
                .clip_actions
                .iter()
                .filter(|a| a.flags & flag != 0)
                .map(|a| Rc::clone(&a.code))
                .collect(),
            None => Vec::new(),
        }
    }

    /// The onClipEvent(keyPress) code for a key, with the clips that have it.
    fn key_press_actions(&self, key: u32) -> Vec<(ClipId, Rc<[u8]>)> {
        let mut out = Vec::new();
        for (i, node) in self.nodes.iter().enumerate() {
            let Some(node) = node else { continue };
            for action in &node.clip_actions {
                if action.flags & CLIP_EVENT_KEY_PRESS != 0 && u32::from(action.key) == key {
                    out.push((ClipId(i as u32), Rc::clone(&action.code)));
                }
            }
        }
        out
    }

    /// The bounds of a clip in the coordinate space of `target`, or of the stage without one, in
    /// pixels. None if the clip has no content.
    fn bounds_in(&self, id: ClipId, target: Option<ClipId>) -> Option<[f64; 4]> {
        let local = self.local_bounds(id)?;
        let mut matrix = self.to_global(id);
        if let Some(target) = target {
            matrix = self.to_global(target).invert()?.compose(matrix);
        }
        Some(transform_bounds(matrix, local).map(|v| v / TWIPS))
    }

    /// localToGlobal (`to_global`) or globalToLocal of a point in pixels.
    fn point_convert(&self, id: ClipId, x: f64, y: f64, to_global: bool) -> Option<(f64, f64)> {
        let matrix = self.to_global(id);
        let (x, y) = (x * TWIPS, y * TWIPS);
        let (ox, oy) = if to_global {
            matrix.apply(x, y)
        } else {
            matrix.invert()?.apply(x, y)
        };
        Some((ox / TWIPS, oy / TWIPS))
    }

    // -----------------------------------------------------------------------------------------
    // Geometry
    // -----------------------------------------------------------------------------------------

    /// The bounds of a node in its own coordinates, in twips.
    /// The width of a text field's text in pixels: the font's glyph advances at the field's size.
    fn text_width(&self, state: &TextState) -> f64 {
        let Some(Character::Font(font)) = state.font.and_then(|id| self.movie.characters.get(&id))
        else {
            return 0.0;
        };
        let advances: HashMap<u16, f64> = font
            .glyphs
            .iter()
            .filter_map(|g| g.advance.map(|a| (g.code, f64::from(a))))
            .collect();
        // The widest line: a field that does not wrap is as wide as its longest paragraph
        let units: f64 = state
            .text
            .split(['\n', '\r'])
            .map(|line| {
                line.chars()
                    .map(|c| {
                        u16::try_from(u32::from(c))
                            .ok()
                            .and_then(|code| advances.get(&code).copied())
                            .unwrap_or(0.0)
                    })
                    .sum::<f64>()
            })
            .fold(0.0, f64::max);
        units * f64::from(state.size) / GLYPH_EM
    }

    fn glyph_advances(&self, font_id: u16) -> Option<Rc<GlyphAdvances>> {
        let Some(Character::Font(font)) = self.movie.characters.get(&font_id) else {
            return None;
        };
        Some(Rc::clone(
            self.glyph_advances.borrow_mut().entry(font_id).or_insert_with(|| {
                let mut advances = HashMap::with_capacity(font.glyphs.len());
                for glyph in &font.glyphs {
                    advances.entry(glyph.code).or_insert(glyph.advance.map(f32::from));
                }
                Rc::new(advances)
            }),
        ))
    }

    /// The number of lines of a field's text: the paragraphs broken at spaces to the field's width, as the renderer
    /// breaks them. None if the field has no font to measure with.
    fn wrapped_lines(&self, state: &TextState) -> Option<usize> {
        let glyphs = self.glyph_advances(state.font?)?;
        let units = f64::from(state.size) / GLYPH_EM;
        let room = (state.bounds[2] - state.bounds[0]) / TWIPS - 2.0 * TEXT_GUTTER;
        Some(
            state
                .text
                .split(['\n', '\r'])
                .map(|paragraph| wrap_words(paragraph, &glyphs, units as f32, room as f32).len())
                .sum(),
        )
    }

    /// The height in pixels of a word-wrapping field's text: its lines at 1.2 times the size, and the 2 pixel gutter
    /// above and below.
    fn wrapped_height(&self, state: &TextState) -> f64 {
        let Some(lines) = self.wrapped_lines(state) else {
            return (state.bounds[3] - state.bounds[1]) / TWIPS;
        };
        lines as f64 * f64::from(state.size) * LINE_HEIGHT + 2.0 * TEXT_GUTTER
    }

    /// A field's `maxscroll` and the number of lines it shows at once. Flash: the lines the text has, less the
    /// lines that fit, plus one (at least 1). A field that does not wrap has its paragraphs for lines.
    fn scroll_range(&self, state: &TextState) -> (u32, u32) {
        let lines = match self.wrapped_lines(state) {
            Some(lines) if state.word_wrap => lines,
            _ => state.text.split(['\n', '\r']).count(),
        } as u32;
        let height = (state.bounds[3] - state.bounds[1]) / TWIPS - 2.0 * TEXT_GUTTER;
        let visible = ((height / (f64::from(state.size) * LINE_HEIGHT)) as u32).max(1);
        ((lines + 1).saturating_sub(visible).max(1), visible)
    }

    fn local_bounds(&self, id: ClipId) -> Option<Bounds> {
        let node = self.node(id)?;
        match &node.kind {
            Kind::Shape => match self.movie.characters.get(&node.character)? {
                Character::Shape(shape) => {
                    let b = shape.bounds;
                    Some([
                        f64::from(b.x),
                        f64::from(b.y),
                        f64::from(b.x + b.width),
                        f64::from(b.y + b.height),
                    ])
                }
                _ => None,
            },
            Kind::Bitmap => match self.movie.characters.get(&node.character)? {
                Character::ExternalImage(image) => Some([
                    0.0,
                    0.0,
                    f64::from(image.width) * TWIPS,
                    f64::from(image.height) * TWIPS,
                ]),
                _ => None,
            },
            Kind::Text(state) => {
                let mut bounds = state.bounds;
                // An auto-sized field's extent is its text's (the box grows to it), as an element's bounds include it
                if state.auto_size != "none" {
                    if state.word_wrap {
                        // A wrapping field keeps its width and grows down to its lines
                        bounds[3] = bounds[1] + self.wrapped_height(state) * TWIPS;
                    } else {
                        bounds[2] = bounds[0] + self.text_width(state) * TWIPS;
                        // and it grows down to its paragraphs (the fixed tooltip's body under its header)
                        let lines = state.text.split(['\n', '\r']).count() as f64;
                        let height =
                            lines * f64::from(state.size) * LINE_HEIGHT + 2.0 * TEXT_GUTTER;
                        bounds[3] = bounds[1] + height.max((bounds[3] - bounds[1]) / TWIPS) * TWIPS;
                    }
                }
                Some(bounds)
            }
            Kind::Clip(_) => {
                if let Some(image) = &node.image {
                    return Some([0.0, 0.0, image.width * TWIPS, image.height * TWIPS]);
                }
                let mut bounds = None;
                for &child in node.children.values() {
                    let Some(child_node) = self.node(child) else {
                        continue;
                    };
                    if !child_node.visible && !child_node.is_clip() {
                        continue;
                    }
                    if let Some(b) = self.local_bounds(child) {
                        bounds = union(bounds, Some(transform_bounds(child_node.matrix, b)));
                    }
                }
                bounds
            }
        }
    }

    /// The matrix from a node's coordinates to the stage.
    fn to_global(&self, id: ClipId) -> Mat {
        let mut matrix = Mat::IDENTITY;
        let mut current = Some(id);
        while let Some(node) = current.and_then(|c| self.node(c)) {
            matrix = node.matrix.compose(matrix);
            current = node.parent;
        }
        matrix
    }

    /// The bounds of a node on the stage, in twips.
    fn world_bounds(&self, id: ClipId) -> Option<Bounds> {
        Some(transform_bounds(self.to_global(id), self.local_bounds(id)?))
    }

    /// The mouse, in a node's coordinates and twips.
    fn mouse_local(&self, id: ClipId) -> (f64, f64) {
        let (x, y) = (self.mouse.0 * TWIPS, self.mouse.1 * TWIPS);
        match self.to_global(id).invert() {
            Some(inverse) => inverse.apply(x, y),
            None => (0.0, 0.0),
        }
    }

    /// The topmost clip under a point (in the coordinates of `parent`, in twips) with a handler.
    fn find_mouse_target(
        &self,
        parent: ClipId,
        x: f64,
        y: f64,
        handled: &HashSet<ClipId>,
        tess: &RefCell<TessCache>,
    ) -> Option<ClipId> {
        let node = self.node(parent)?;
        for &child in node.children.values().rev() {
            let Some(child_node) = self.node(child) else {
                continue;
            };
            // Alpha does not hide a clip from the mouse: the menus' hit areas are transparent
            if !child_node.visible {
                continue;
            }
            let Some(inverse) = child_node.matrix.invert() else {
                continue;
            };
            let (lx, ly) = inverse.apply(x, y);
            if !child_node.is_clip() {
                continue;
            }
            if let Some(hit) = self.find_mouse_target(child, lx, ly, handled, tess) {
                return Some(hit);
            }
            // A clip with handlers is hit on its shapes' fills, inside its bounds. The bounds alone are a box
            // around the shapes: the radial's Inspect hit area is a shape whose box covers the Gift wedge beside it
            // (pass 340), so a release on the wedge ran Inspect.
            if handled.contains(&child)
                && self
                    .local_bounds(child)
                    .is_some_and(|b| contains(b, lx, ly))
                && self.outline_contains(child, lx, ly, tess)
            {
                return Some(child);
            }
        }
        None
    }

    /// The topmost visible text node under a stage point (in the coordinates of `parent`, in twips) that is a candidate
    /// for the keyboard: any text node in its bounds. The caller decides by the field's `type` whether it takes input.
    fn find_text_at(&self, parent: ClipId, x: f64, y: f64) -> Vec<(ClipId, bool)> {
        let mut out = Vec::new();
        let Some(node) = self.node(parent) else {
            return out;
        };
        for &child in node.children.values().rev() {
            let Some(child_node) = self.node(child) else {
                continue;
            };
            let Some(inverse) = child_node.matrix.invert().filter(|_| child_node.visible) else {
                continue;
            };
            let (lx, ly) = inverse.apply(x, y);
            if child_node.is_clip() {
                out.extend(self.find_text_at(child, lx, ly));
            } else if let Kind::Text(state) = &child_node.kind {
                if self
                    .local_bounds(child)
                    .is_some_and(|b| contains(b, lx, ly))
                {
                    out.push((child, state.input));
                }
            }
        }
        out
    }

    // -----------------------------------------------------------------------------------------
    // Properties
    // -----------------------------------------------------------------------------------------

    /// Whether a point (in the coordinates of clip `id`, in twips) is on a fill of the clip: one of its visible shapes'
    /// triangles, the clips in it included. A shape with no triangles (a line only) is not hit. Text and bitmaps are hit
    /// in their bounds, which are their outline.
    fn outline_contains(&self, id: ClipId, x: f64, y: f64, tess: &RefCell<TessCache>) -> bool {
        let Some(node) = self.node(id) else {
            return false;
        };
        match &node.kind {
            Kind::Shape => {
                let mesh = tess.borrow_mut().shape(
                    &self.movie,
                    node.character,
                    tess::DEFAULT_CURVE_TOLERANCE,
                );
                mesh.is_some_and(|mesh| {
                    mesh.batches
                        .iter()
                        .filter(|batch| !batch.is_line)
                        .any(|batch| {
                            batch.indices.as_chunks::<3>().0.iter().any(|tri| {
                                let corner = |i: u32| batch.vertices[i as usize];
                                point_in_triangle(
                                    corner(tri[0]),
                                    corner(tri[1]),
                                    corner(tri[2]),
                                    x,
                                    y,
                                )
                            })
                        })
                })
            }
            Kind::Clip(_) if node.image.is_none() => node.children.values().any(|&child| {
                let Some(child_node) = self.node(child) else {
                    return false;
                };
                if !child_node.visible {
                    return false;
                }
                let Some(inverse) = child_node.matrix.invert() else {
                    return false;
                };
                let (lx, ly) = inverse.apply(x, y);
                self.outline_contains(child, lx, ly, tess)
            }),
            _ => self.local_bounds(id).is_some_and(|b| contains(b, x, y)),
        }
    }

    fn get_prop(&self, id: ClipId, prop: ClipProperty) -> HostValue {
        let Some(node) = self.node(id) else {
            return HostValue::Undefined;
        };
        let m = node.matrix;
        let string = |s: &str| HostValue::String(Rc::from(s));
        match prop {
            ClipProperty::AutoSize => match &node.kind {
                Kind::Text(state) => string(&state.auto_size),
                _ => HostValue::Undefined,
            },
            ClipProperty::WordWrap => match &node.kind {
                Kind::Text(state) => HostValue::Boolean(state.word_wrap),
                _ => HostValue::Undefined,
            },
            ClipProperty::Scroll | ClipProperty::MaxScroll | ClipProperty::BottomScroll => {
                let Kind::Text(state) = &node.kind else {
                    return HostValue::Undefined;
                };
                let (max, visible) = self.scroll_range(state);
                let top = state.scroll.clamp(1, max);
                HostValue::Number(f64::from(match prop {
                    ClipProperty::Scroll => top,
                    ClipProperty::MaxScroll => max,
                    _ => top + visible - 1,
                }))
            }
            ClipProperty::X => HostValue::Number(m.tx / TWIPS),
            ClipProperty::Y => HostValue::Number(m.ty / TWIPS),
            ClipProperty::XScale => HostValue::Number(m.scale_x() * 100.0),
            ClipProperty::YScale => HostValue::Number(m.scale_y() * 100.0),
            ClipProperty::Rotation => HostValue::Number(m.rotation_radians().to_degrees()),
            ClipProperty::Alpha => HostValue::Number(node.alpha),
            ClipProperty::Visible => HostValue::Boolean(node.visible),
            ClipProperty::Width | ClipProperty::Height => {
                // The size of the bounds, scaled but not moved
                let scaled = Mat {
                    tx: 0.0,
                    ty: 0.0,
                    ..m
                };
                let size = self
                    .local_bounds(id)
                    .map(|b| transform_bounds(scaled, b))
                    .map_or(0.0, |b| {
                        if prop == ClipProperty::Width {
                            b[2] - b[0]
                        } else {
                            b[3] - b[1]
                        }
                    });
                HostValue::Number(size / TWIPS)
            }
            ClipProperty::Name => string(node.name.as_deref().unwrap_or("")),
            ClipProperty::Text | ClipProperty::HtmlText => match &node.kind {
                Kind::Text(state) if prop == ClipProperty::Text => string(&state.text),
                Kind::Text(state) => match &state.html {
                    Some(html) => string(html),
                    None => string(&escape_markup(&state.text)),
                },
                _ => HostValue::Undefined,
            },
            ClipProperty::TextLength => match &node.kind {
                Kind::Text(state) => HostValue::Number(state.text.chars().count() as f64),
                _ => HostValue::Undefined,
            },
            ClipProperty::ShadowStyle => match &node.kind {
                Kind::Text(state) => state
                    .shadow_style
                    .clone()
                    .map_or(HostValue::Null, HostValue::String),
                _ => HostValue::Undefined,
            },
            ClipProperty::ShadowColor => match &node.kind {
                Kind::Text(state) => HostValue::Number(f64::from(state.shadow_color)),
                _ => HostValue::Undefined,
            },
            ClipProperty::TextColor => match &node.kind {
                Kind::Text(state) => {
                    let [r, g, b, _] = state.color;
                    HostValue::Number(f64::from(
                        (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b),
                    ))
                }
                _ => HostValue::Undefined,
            },
            ClipProperty::CurrentFrame => match self.current_frame(id) {
                Some(current) => HostValue::Number(f64::from(current + 1)),
                None => HostValue::Undefined,
            },
            ClipProperty::TotalFrames | ClipProperty::FramesLoaded => match self.frame_totals(id) {
                Some((frames, declared)) => HostValue::Number(frames.max(declared as usize) as f64),
                None => HostValue::Undefined,
            },
            ClipProperty::DropTarget | ClipProperty::Url => string(""),
            ClipProperty::HighQuality => HostValue::Number(1.0),
            ClipProperty::Quality => string("HIGH"),
            ClipProperty::FocusRect => HostValue::Boolean(false),
            ClipProperty::SoundBufTime => HostValue::Number(5.0),
            ClipProperty::XMouse => HostValue::Number(self.mouse_local(id).0 / TWIPS),
            ClipProperty::YMouse => HostValue::Number(self.mouse_local(id).1 / TWIPS),
        }
    }

    fn set_prop(&mut self, id: ClipId, prop: ClipProperty, value: &HostValue) {
        match prop {
            ClipProperty::Name => {
                if let HostValue::String(name) = value {
                    if let Some(node) = self.node_mut(id) {
                        node.name = Some(name.to_string());
                    }
                }
            }
            ClipProperty::Visible => {
                if let Some(node) = self.node_mut(id) {
                    node.visible = truthy(value);
                }
            }
            ClipProperty::AutoSize => {
                if let (HostValue::String(s), Some(node)) = (value, self.node_mut(id)) {
                    if let Kind::Text(state) = &mut node.kind {
                        state.auto_size = s.to_string();
                    }
                }
            }
            ClipProperty::WordWrap => {
                if let Some(node) = self.node_mut(id) {
                    if let Kind::Text(state) = &mut node.kind {
                        state.word_wrap = truthy(value);
                    }
                }
            }
            ClipProperty::Scroll => {
                if let (Some(n), Some(node)) = (number(value), self.node_mut(id)) {
                    if let Kind::Text(state) = &mut node.kind {
                        state.scroll = n.max(1.0) as u32;
                    }
                }
            }
            ClipProperty::ShadowStyle => {
                if let Some(Node {
                    kind: Kind::Text(state),
                    ..
                }) = self.node_mut(id)
                {
                    state.shadow_style = match value {
                        HostValue::String(style) => Some(Rc::clone(style)),
                        _ => None,
                    };
                    state.shadow_offsets = state
                        .shadow_style
                        .as_deref()
                        .map_or_else(|| Rc::from([]), shadow_offsets);
                }
            }
            ClipProperty::ShadowColor => {
                if let Some(Node {
                    kind: Kind::Text(state),
                    ..
                }) = self.node_mut(id)
                {
                    state.shadow_color = number(value).unwrap_or_default() as u32 & 0xff_ffff;
                }
            }
            ClipProperty::TextColor => {
                if let (Some(n), Some(node)) = (number(value), self.node_mut(id)) {
                    if let Kind::Text(state) = &mut node.kind {
                        let c = n as u32;
                        state.color = [(c >> 16) as u8, (c >> 8) as u8, c as u8, 255];
                    }
                }
            }
            ClipProperty::Text | ClipProperty::HtmlText => {
                let text = match value {
                    HostValue::String(s) => s.to_string(),
                    HostValue::Number(n) => avm::number_to_string(*n, 10),
                    HostValue::Boolean(b) => b.to_string(),
                    _ => return,
                };
                self.set_text_property(id, prop == ClipProperty::HtmlText, &text);
            }
            ClipProperty::Alpha => {
                if let (Some(n), Some(node)) = (number(value), self.node_mut(id)) {
                    node.alpha = n;
                }
            }
            ClipProperty::X | ClipProperty::Y => {
                if let (Some(n), Some(node)) = (number(value), self.node_mut(id)) {
                    if prop == ClipProperty::X {
                        node.matrix.tx = n * TWIPS;
                    } else {
                        node.matrix.ty = n * TWIPS;
                    }
                }
            }
            ClipProperty::XScale | ClipProperty::YScale => {
                let Some(n) = number(value) else { return };
                let Some(node) = self.node_mut(id) else {
                    return;
                };
                let m = node.matrix;
                let (rotation_sin, rotation_cos) = m.rotation_radians().sin_cos();
                let mut sx = m.scale_x();
                let mut sy = m.scale_y();
                if prop == ClipProperty::XScale {
                    sx = n / 100.0;
                } else {
                    sy = n / 100.0;
                }
                // A mirrored matrix stays mirrored
                let sign = if m.a * m.d - m.b * m.c < 0.0 {
                    -1.0
                } else {
                    1.0
                };
                node.matrix.a = rotation_cos * sx;
                node.matrix.b = rotation_sin * sx;
                node.matrix.c = -rotation_sin * sy * sign;
                node.matrix.d = rotation_cos * sy * sign;
            }
            ClipProperty::Rotation => {
                let Some(n) = number(value) else { return };
                let Some(node) = self.node_mut(id) else {
                    return;
                };
                let m = node.matrix;
                let (sin, cos) = n.to_radians().sin_cos();
                let (sx, sy) = (m.scale_x(), m.scale_y());
                node.matrix.a = cos * sx;
                node.matrix.b = sin * sx;
                node.matrix.c = -sin * sy;
                node.matrix.d = cos * sy;
            }
            ClipProperty::Width | ClipProperty::Height => {
                let Some(n) = number(value) else { return };
                let Some(bounds) = self.local_bounds(id) else {
                    return;
                };
                let width = prop == ClipProperty::Width;
                // A text field's `_width` and `_height` size its box, and the text is not scaled with it: scaling the
                // glyphs squeezed every tooltip the movies set to a width (pass 224)
                if let Some(Node {
                    kind: Kind::Text(state),
                    ..
                }) = self.node_mut(id)
                {
                    if width {
                        state.bounds[2] = state.bounds[0] + n * TWIPS;
                    } else {
                        state.bounds[3] = state.bounds[1] + n * TWIPS;
                    }
                    return;
                }
                let current = if width {
                    bounds[2] - bounds[0]
                } else {
                    bounds[3] - bounds[1]
                };
                if current <= 0.0 {
                    return;
                }
                let wanted = n * TWIPS / current;
                let Some(node) = self.node_mut(id) else {
                    return;
                };
                // A clip scaled to nothing (a viewport set to width 0 at its init) has no direction left to scale:
                // its axis scale is set to the wanted one, or it could never grow again.
                if width {
                    let sx = node.matrix.scale_x();
                    if sx == 0.0 {
                        node.matrix.a = wanted;
                    } else {
                        let f = wanted / sx;
                        node.matrix.a *= f;
                        node.matrix.b *= f;
                    }
                } else {
                    let sy = node.matrix.scale_y();
                    if sy == 0.0 {
                        node.matrix.d = wanted;
                    } else {
                        let f = wanted / sy;
                        node.matrix.c *= f;
                        node.matrix.d *= f;
                    }
                }
            }
            // Read-only, or not supported
            _ => {}
        }
    }

    /// Other MovieClip methods that need the display list. None if this is not one of them.
    fn method(&mut self, id: ClipId, method: &str, args: &[HostValue]) -> Option<HostValue> {
        let arg_number = |i: usize| args.get(i).and_then(number);
        match method {
            "hitTest" => {
                if let (Some(x), Some(y)) = (arg_number(0), arg_number(1)) {
                    let Some(inverse) = self.to_global(id).invert() else {
                        return Some(HostValue::Boolean(false));
                    };
                    let (lx, ly) = inverse.apply(x * TWIPS, y * TWIPS);
                    let hit = self.local_bounds(id).is_some_and(|b| contains(b, lx, ly));
                    return Some(HostValue::Boolean(hit));
                }
                let Some(HostValue::Clip(other)) = args.first() else {
                    return Some(HostValue::Boolean(false));
                };
                let overlap = match (self.world_bounds(id), self.world_bounds(*other)) {
                    (Some(a), Some(b)) => {
                        a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
                    }
                    _ => false,
                };
                Some(HostValue::Boolean(overlap))
            }
            "getDepth" => Some(HostValue::Number(f64::from(self.node(id)?.depth))),
            "getNextHighestDepth" => {
                let next = self
                    .node(id)?
                    .children
                    .keys()
                    .next_back()
                    .map_or(0, |d| (d + 1).max(0));
                Some(HostValue::Number(f64::from(next)))
            }
            "getInstanceAtDepth" => {
                let depth = arg_number(0)? as i32;
                let child = self.child_at(id, depth)?;
                Some(match self.node(child)?.is_clip() {
                    true => HostValue::Clip(child),
                    false => HostValue::Undefined,
                })
            }
            "swapDepths" => {
                let mine = self.node(id)?;
                let (parent, depth) = (mine.parent?, mine.depth);
                let other = match args.first() {
                    Some(HostValue::Clip(other)) => self.node(*other)?.depth,
                    _ => arg_number(0)? as i32,
                };

                let parent_node = self.node_mut(parent)?;
                parent_node.children.remove(&depth);
                let theirs = parent_node.children.remove(&other);
                parent_node.children.insert(other, id);
                if let Some(theirs) = theirs {
                    parent_node.children.insert(depth, theirs);
                }
                if let Some(node) = self.node_mut(id) {
                    node.depth = other;
                }
                if let Some(theirs) = theirs.and_then(|t| self.node_mut(t)) {
                    theirs.depth = depth;
                }
                Some(HostValue::Undefined)
            }
            "getBytesLoaded" | "getBytesTotal" => Some(HostValue::Number(100.0)),
            "getSWFVersion" => Some(HostValue::Number(8.0)),
            // Drawing is not supported, so these do nothing
            "setMask" => {
                let mask = match args.first() {
                    Some(HostValue::Clip(mask)) => Some(*mask),
                    _ => None,
                };
                self.node_mut(id)?.mask = mask;
                Some(HostValue::Undefined)
            }
            "startDrag" => {
                // startDrag(lock, left, top, right, bottom): the bounds are not applied (the movies' drags have none).
                // With lock the clip's origin is held at the mouse, else it keeps its offset from it.
                let parent = self.node(id)?.parent?;
                let (mx, my) = self.mouse_local(parent);
                let node = self.node(id)?;
                let (x, y) = (node.matrix.tx, node.matrix.ty);
                let lock = args.first().is_some_and(truthy);
                self.dragged = Some(if lock {
                    (id, 0.0, 0.0)
                } else {
                    (id, x - mx, y - my)
                });
                Some(HostValue::Undefined)
            }
            "stopDrag" => {
                self.dragged = None;
                Some(HostValue::Undefined)
            }
            "loadMovie" | "unloadMovie" | "getURL" | "attachBitmap" | "clear" | "beginFill"
            | "beginGradientFill" | "beginBitmapFill" | "lineStyle" | "lineGradientStyle"
            | "moveTo" | "lineTo" | "curveTo" | "endFill" => Some(HostValue::Undefined),
            _ => None,
        }
    }

    // -----------------------------------------------------------------------------------------
    // Drawing
    // -----------------------------------------------------------------------------------------

    /// The clips that are the mask of some clip. They are drawn only as masks, never as content.
    fn mask_clips(&self) -> HashSet<ClipId> {
        self.nodes
            .iter()
            .flatten()
            .filter_map(|node| node.mask)
            .collect()
    }

    /// The items of a mask clip, with their stage transforms (the mask's own matrix included).
    /// None if the clip is gone, or if the masks nest too deeply (a cycle of masks).
    fn mask_items(
        &self,
        mask: ClipId,
        skip: &HashSet<ClipId>,
        nesting: u32,
    ) -> Option<Rc<[DrawItem]>> {
        if nesting > MAX_NESTING {
            return None;
        }
        self.node(mask)?;
        let inherit = Inherit {
            nesting,
            ..Inherit::default()
        };
        let mut out = Vec::new();
        self.draw(mask, self.to_global(mask), &inherit, skip, &mut out);
        Some(out.into())
    }

    /// Add the items of `parent`'s children to `out`, back to front. A child with no blend mode of
    /// its own takes the blend mode of its parent, as the parent's content is blended as a group.
    /// Clips in `skip` (the masks of other clips) are left out.
    ///
    /// A child with a clip depth is a mask: its shapes are not drawn, and they mask the siblings
    /// above it, up to its clip depth (the same depth space as its parent's children). Each
    /// child also inherits the masks of its ancestors, including masks set by `setMask`.
    fn draw(
        &self,
        parent: ClipId,
        world: Mat,
        inherit: &Inherit,
        skip: &HashSet<ClipId>,
        out: &mut Vec<DrawItem>,
    ) {
        let Some(node) = self.node(parent) else {
            return;
        };
        // A loaded image replaces the clip's content
        if let Some(image) = &node.image {
            out.push(DrawItem {
                clip: parent,
                transform: world.to_affine(),
                color: inherit.color,
                blend: inherit.blend,
                depth: node.depth,
                masks: inherit.masks.clone(),
                grid: None,
                content: Content::Image(image.clone()),
            });
            return;
        }
        // Timeline masks can overlap at the same depth as well as in nested clips.
        let mut active: Vec<(i32, Rc<[DrawItem]>)> = Vec::new();
        for &child_id in node.children.values() {
            if skip.contains(&child_id) {
                continue;
            }
            let Some(child) = self.node(child_id) else {
                continue;
            };
            if !child.visible {
                continue;
            }
            active.retain(|(until, _)| child.depth <= *until);

            let child_world = world.compose(child.matrix);
            if child.clip_depth != 0 {
                let mask_inherit = Inherit {
                    nesting: inherit.nesting + 1,
                    ..Inherit::default()
                };
                let mut shapes = Vec::new();
                self.draw_node(
                    child_id,
                    child,
                    child_world,
                    &mask_inherit,
                    skip,
                    &mut shapes,
                );
                active.push((timeline_depth(child.clip_depth), shapes.into()));
                continue;
            }

            let mut child_inherit = inherit.clone();
            child_inherit.color = combine(&inherit.color, &child.color);
            child_inherit.color.mul[3] *= (child.alpha / 100.0) as f32;
            child_inherit.blend = if child.blend != 0 {
                child.blend
            } else {
                inherit.blend
            };
            if let Some(grid) = child_inherit.grid.as_mut() {
                grid.local = grid.local.compose(child.matrix);
            }
            child_inherit
                .masks
                .extend(active.iter().map(|(_, shapes)| Rc::clone(shapes)));
            if let Some(shapes) = child
                .mask
                .and_then(|mask| self.mask_items(mask, skip, inherit.nesting + 1))
            {
                child_inherit.masks.push(shapes);
            }
            self.draw_node(child_id, child, child_world, &child_inherit, skip, out);
        }
    }

    /// A clip that has a scaling grid and is scaled (without turning) starts a nine-slice: the world matrix
    /// its children are drawn from (its parent's world and its translation) and the grid context. None
    /// for any other clip, and inside a nine-slice already.
    fn enter_grid(
        &self,
        id: ClipId,
        node: &Node,
        world: Mat,
        inherit: &Inherit,
    ) -> Option<(Mat, GridCtx)> {
        let grid = self.movie.scaling_grids.get(&node.character)?;
        // Harness: `ORIGINS_NO_GRID=1` draws every scaled sprite whole, as before pass 650 (the "before" of the nine-slice audit)
        static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *OFF.get_or_init(|| std::env::var_os("ORIGINS_NO_GRID").is_some()) {
            return None;
        }
        let m = node.matrix;
        let scaled = (m.a - 1.0).abs() > 1e-6 || (m.d - 1.0).abs() > 1e-6;
        if inherit.grid.is_some() || !scaled || m.b != 0.0 || m.c != 0.0 || m.a <= 0.0 || m.d <= 0.0
        {
            return None;
        }
        let natural = self.local_bounds(id)?;
        let (x, y) = (f64::from(grid.x), f64::from(grid.y));
        let (w, h) = (f64::from(grid.width), f64::from(grid.height));
        let (nw, nh) = (natural[2] - natural[0], natural[3] - natural[1]);
        // Flash: the whole is its natural size times the scale, the grid's middle takes what the unscaled
        // edges leave. Nothing left for the middle (a sprite scaled below its edges) scales as a whole.
        let middle = [(nw * m.a - (nw - w)) / w, (nh * m.d - (nh - h)) / h];
        if w <= 0.0 || h <= 0.0 || middle[0] <= 0.0 || middle[1] <= 0.0 {
            return None;
        }
        // The natural bounds' corner stays where the scale puts it
        let inner = world
            .compose(Mat {
                a: 1.0 / m.a,
                d: 1.0 / m.d,
                ..Mat::IDENTITY
            })
            .compose(Mat::translate(
                natural[0] * (m.a - 1.0),
                natural[1] * (m.d - 1.0),
            ));
        let ctx = GridCtx {
            origin: inner,
            local: Mat::IDENTITY,
            rect: [x, y, x + w, y + h],
            scale: [m.a, m.d],
            middle,
        };
        Some((inner, ctx))
    }

    /// Add one child to `out`: the items of a clip's children, or the item of a shape, bitmap or
    /// text field. `world` is the child's own matrix applied to its parent's.
    fn draw_node(
        &self,
        id: ClipId,
        node: &Node,
        world: Mat,
        inherit: &Inherit,
        skip: &HashSet<ClipId>,
        out: &mut Vec<DrawItem>,
    ) {
        let item = |transform: Mat, content: Content| DrawItem {
            clip: id,
            transform: transform.to_affine(),
            color: inherit.color,
            blend: inherit.blend,
            depth: node.depth,
            masks: inherit.masks.clone(),
            grid: None,
            content,
        };
        // Inside a nine-slice sprite `world` is the sprite's translation only: what is not a shape is placed
        // as if the sprite had no grid (its own scale back in)
        let plain = inherit.grid.as_ref().map_or(world, |g| g.plain());
        match &node.kind {
            Kind::Clip(_) => match self.enter_grid(id, node, world, inherit) {
                Some((inner, grid)) => {
                    let inherit = Inherit {
                        grid: Some(grid),
                        ..inherit.clone()
                    };
                    self.draw(id, inner, &inherit, skip, out)
                }
                None => self.draw(id, world, inherit, skip, out),
            },
            Kind::Shape => match &inherit.grid {
                Some(grid) => out.push(DrawItem {
                    grid: Some(grid.warp()),
                    ..item(grid.origin, Content::Shape(node.character))
                }),
                None => out.push(item(world, Content::Shape(node.character))),
            },
            Kind::Bitmap => out.push(item(plain, Content::Bitmap(node.character))),
            Kind::Text(state) => {
                // The field's box starts at its bounds' corner
                let origin = plain.compose(Mat::translate(state.bounds[0], state.bounds[1]));
                let content = Content::Text(TextContent {
                    text: state.text.clone(),
                    font: state.font,
                    font_name: state
                        .font
                        .and_then(|font| match self.movie.characters.get(&font) {
                            Some(Character::Font(f)) => Some(f.name.clone()),
                            _ => None,
                        }),
                    size: state.size,
                    color: state.color,
                    shadow_offsets: Rc::clone(&state.shadow_offsets),
                    shadow_color: [
                        (state.shadow_color >> 16) as u8,
                        (state.shadow_color >> 8) as u8,
                        state.shadow_color as u8,
                        state.color[3],
                    ],
                    colours: state.colours.clone(),
                    images: state
                        .html
                        .as_deref()
                        .map(markup_images)
                        .unwrap_or_default()
                        .iter()
                        .map(|(name, vspace)| Some((self.movie.export_id(name)?, *vspace)))
                        .collect(),
                    width: ((state.bounds[2] - state.bounds[0]) / TWIPS) as f32,
                    height: ((state.bounds[3] - state.bounds[1]) / TWIPS) as f32,
                    align: state.align,
                    word_wrap: state.word_wrap,
                    scroll: state.scroll.clamp(1, self.scroll_range(state).0),
                });
                out.push(item(origin, content));
            }
        }
    }
}

/// What a clip passes down to the items under it when it is drawn.
#[derive(Clone, Default)]
struct Inherit {
    /// The colour transform and blend mode of the clips above, including their own.
    color: ColorTransform,
    blend: u8,
    /// All masks in effect (see [`DrawItem::masks`]).
    masks: Vec<Rc<[DrawItem]>>,
    /// How many masks are being built around this one (guards against cycles).
    nesting: u32,
    /// The nine-slice sprite being drawn, if any.
    grid: Option<GridCtx>,
}

/// A sprite with a scaling grid that is drawn scaled: what its shapes need to be warped.
#[derive(Clone)]
struct GridCtx {
    /// The sprite's own matrix without its scale (its parent's world and its translation).
    origin: Mat,
    /// The matrix of the object being drawn, in the sprite's space.
    local: Mat,
    /// The grid, in twips: x0, y0, x1, y1.
    rect: [f64; 4],
    /// The sprite's own scale.
    scale: [f64; 2],
    /// The factor the grid's middle stretches by, so that the whole sprite is its natural size times `scale`
    /// while the parts outside the grid keep theirs.
    middle: [f64; 2],
}

impl GridCtx {
    /// What the shape's draw item carries.
    fn warp(&self) -> Grid9 {
        let m = self.local;
        Grid9 {
            to_local: [m.a, m.b, m.c, m.d, m.tx, m.ty].map(|v| v as f32),
            rect: self.rect.map(|v| v as f32),
            scale: self.middle.map(|v| v as f32),
        }
    }

    /// The object's world matrix as it would be without the grid.
    fn plain(&self) -> Mat {
        let scale = Mat {
            a: self.scale[0],
            d: self.scale[1],
            ..Mat::IDENTITY
        };
        self.origin.compose(scale).compose(self.local)
    }
}

/// The parts of an `img://name.dds?Width=64&Height=64` URL: the image name, and the size the URL asks
/// for, if any. None if the URL is not an image URL.
fn parse_image_url(url: &str) -> Option<(String, Option<f64>, Option<f64>)> {
    let rest = url.strip_prefix("img://")?;
    let (name, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut width = None;
    let mut height = None;
    for pair in query.split('&') {
        match pair.split_once('=') {
            Some(("Width", v)) => width = v.parse().ok(),
            Some(("Height", v)) => height = v.parse().ok(),
            _ => {}
        }
    }
    Some((name.to_string(), width, height))
}

/// A number from a host value. NaN is not a number here.
fn number(value: &HostValue) -> Option<f64> {
    match value {
        HostValue::Number(n) if !n.is_nan() => Some(*n),
        _ => None,
    }
}

fn truthy(value: &HostValue) -> bool {
    match value {
        HostValue::Boolean(b) => *b,
        HostValue::Number(n) => *n != 0.0 && !n.is_nan(),
        HostValue::String(s) => !s.is_empty(),
        HostValue::Clip(_) | HostValue::Object(_) => true,
        HostValue::Undefined | HostValue::Null => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `<font color>` tags colour the characters between them, nested tags return to the outer colour, entities
    /// count as one character, and a text with no colour tag has no runs.
    #[test]
    fn markup_colours_follow_the_stripped_text() {
        let red = Some([0xcc, 0, 0, 255]);
        let green = Some([0x55, 0xff, 0x22, 255]);
        let html = "Ab\n<font color='#cc0000'>S&amp;<font color=\"#55ff22\">g</font>t</font>!";
        let text = strip_markup(html);
        assert_eq!(text, "Ab\nS&gt!");
        assert_eq!(
            markup_colours(html),
            vec![None, None, None, red, red, green, red, None]
        );
        assert!(markup_colours("<b>plain</b> &lt;text&gt;").is_empty());
    }

    #[test]
    fn comparisons_survive_html_text_and_keep_their_colour() {
        let html = "Self: <font color='#cc0000'>Health < 50%</font>";
        let text = "Self: Health < 50%";
        assert_eq!(strip_markup(html), text);
        assert_eq!(strip_markup("Health < 25%"), "Health < 25%");
        assert_eq!(
            markup_colours(html),
            [vec![None; 6], vec![Some([0xcc, 0, 0, 255]); text.len() - 6]].concat()
        );
    }

    /// `ItemUtils.FormatMoneyString` writes "7 <img gold> 6 <img silver> 47 <img copper>": each tag is one place in the
    /// stripped text (and one colour), and its `src` is the export the field draws there.
    #[test]
    fn an_img_tag_is_one_place_in_the_text() {
        let html =
            "7<img src='ico_gold' align='baseline' vspace='-10'/> 6<IMG SRC=\"Ico_Silver\"/>\
                    <font color='#cc0000'>47<img src='ico_copper' align='baseline'/></font>";
        assert_eq!(
            strip_markup(html),
            "7\u{FFFC} 6\u{FFFC}47\u{FFFC}",
            "a placeholder where each image stands"
        );
        assert_eq!(
            markup_images(html),
            [
                ("ico_gold".to_string(), -10.0),
                ("Ico_Silver".to_string(), 0.0),
                ("ico_copper".to_string(), 0.0)
            ]
        );
        let red = Some([0xcc, 0, 0, 255]);
        assert_eq!(
            markup_colours(html),
            vec![None, None, None, None, None, red, red, red]
        );
        // `<i>`, `<b>` and `<image>` are not images
        assert_eq!(strip_markup("<i>a</i><b>b</b>"), "ab");
        assert!(markup_images("<image src='x'/><b>").is_empty());
    }

    #[test]
    fn image_urls_carry_a_name_and_a_size() {
        assert_eq!(
            parse_image_url("img://cg_ico_race_male_human.dds?Width=56&Height=56"),
            Some((
                "cg_ico_race_male_human.dds".to_string(),
                Some(56.0),
                Some(56.0)
            ))
        );
        assert_eq!(
            parse_image_url("img://portrait_06.dds?Async=1"),
            Some(("portrait_06.dds".to_string(), None, None))
        );
        assert_eq!(parse_image_url("somewhere.swf"), None);
    }

    #[test]
    fn compose_applies_the_inner_matrix_first() {
        let scale = Mat {
            a: 2.0,
            d: 2.0,
            ..Mat::IDENTITY
        };
        let move_right = Mat::translate(10.0, 0.0);
        // Scale, then move: (1, 1) -> (2, 2) -> (12, 2)
        assert_eq!(move_right.compose(scale).apply(1.0, 1.0), (12.0, 2.0));
        // Move, then scale: (1, 1) -> (11, 1) -> (22, 2)
        assert_eq!(scale.compose(move_right).apply(1.0, 1.0), (22.0, 2.0));
    }

    /// Pass 340: a point is hit on a shape's triangles, not in its bounding box. The radial's Inspect button's shape has
    /// bounds that cover the Gift wedge beside it, and its triangles do not.
    #[test]
    fn a_point_is_hit_on_a_triangle_and_not_in_the_box_around_it() {
        let (a, b, c) = ([0.0, 0.0], [100.0, 0.0], [0.0, 100.0]);
        assert!(point_in_triangle(a, b, c, 10.0, 10.0), "inside");
        assert!(point_in_triangle(a, b, c, 50.0, 0.0), "on an edge");
        assert!(
            !point_in_triangle(a, b, c, 90.0, 90.0),
            "in the box, outside the triangle"
        );
        assert!(!point_in_triangle(a, b, c, -5.0, 10.0), "outside");
    }

    #[test]
    fn invert_undoes_the_matrix() {
        let m = Mat {
            a: 0.5,
            b: 0.25,
            c: -1.0,
            d: 2.0,
            tx: 30.0,
            ty: -7.0,
        };
        let inverse = m.invert().expect("invertible");
        let (x, y) = m.apply(3.0, 4.0);
        let (ox, oy) = inverse.apply(x, y);
        assert!((ox - 3.0).abs() < 1e-9 && (oy - 4.0).abs() < 1e-9);
    }

    #[test]
    fn combine_applies_the_inner_color_first() {
        let inner = ColorTransform {
            mul: [0.5; 4],
            add: [0.1; 4],
        };
        let outer = ColorTransform {
            mul: [2.0; 4],
            add: [0.0; 4],
        };
        // in * 0.5 + 0.1, then * 2
        let out = combine(&outer, &inner);
        assert_eq!(out.mul, [1.0; 4]);
        assert!((out.add[0] - 0.2).abs() < 1e-6);
    }
}
