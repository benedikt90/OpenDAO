//! Scaleform GFx movie parser (`.gfx`), a port of `src/aurora/gfxfile.cpp`.
//!
//! A GFx file is an SWF movie with Scaleform extensions. The container starts with one of four
//! magics: `CFX`/`CWS` (zlib-compressed body after the 8-byte header) or `GFX`/`FWS` (plain body).
//!
//! Differences from the C++ reader:
//! - Parsing is pure. `ImportAssets2` is resolved through a caller-supplied callback instead of
//!   the global resource manager, and `DoInitAction` is kept as bytecode instead of being run.
//! - Bytecode blobs are raw bytes including their terminating zero action. Interpreting them is
//!   the job of the AVM module.
//! - Timelines are `Vec<Frame>`. A frame holds the controls, labels and init actions that come
//!   before its `ShowFrame`. Controls after the last `ShowFrame` form a final frame.
//! - Messages the C++ logs as warnings are collected in `Movie::warnings`.
//! - Any of the four magics is accepted; the C++ accepts only `CFX` version 8.
//! - Strings are decoded as lossy UTF-8.
//!
//! Bit-packed structures (rectangles, matrices, color transforms, shape records, flag words)
//! start and end on a byte boundary, and unread bits of the last byte are discarded, as the C++
//! bit streams do. A tag body must be consumed exactly, except DefineFont3, whose length is
//! authoritative.

use std::collections::HashMap;
use std::io::Read;

use aurora::error::format_err;
use aurora::{Error, Result};
use flate2::read::ZlibDecoder;

// Tag types: SWF tags plus the Scaleform extensions.
const TAG_END: u16 = 0;
const TAG_SHOW_FRAME: u16 = 1;
const TAG_DEFINE_SHAPE: u16 = 2;
const TAG_PLACE_OBJECT: u16 = 4;
const TAG_REMOVE_OBJECT: u16 = 5;
const TAG_SET_BACKGROUND_COLOR: u16 = 9;
const TAG_DO_ACTION: u16 = 12;
const TAG_START_SOUND: u16 = 15;
const TAG_SOUND_STREAM_HEAD: u16 = 18;
const TAG_SOUND_STREAM_BLOCK: u16 = 19;
const TAG_DEFINE_SHAPE2: u16 = 22;
const TAG_PLACE_OBJECT2: u16 = 26;
const TAG_REMOVE_OBJECT2: u16 = 28;
const TAG_DEFINE_SHAPE3: u16 = 32;
const TAG_DEFINE_EDIT_TEXT: u16 = 37;
const TAG_DEFINE_SPRITE: u16 = 39;
const TAG_FRAME_LABEL: u16 = 43;
const TAG_SOUND_STREAM_HEAD2: u16 = 45;
const TAG_DEFINE_MORPH_SHAPE: u16 = 46;
const TAG_EXPORT_ASSETS: u16 = 56;
const TAG_DO_INIT_ACTION: u16 = 59;
const TAG_FILE_ATTRIBUTES: u16 = 69;
const TAG_PLACE_OBJECT3: u16 = 70;
const TAG_IMPORT_ASSETS2: u16 = 71;
const TAG_CSM_TEXT_SETTINGS: u16 = 74;
const TAG_DEFINE_FONT3: u16 = 75;
const TAG_METADATA: u16 = 77;
const TAG_DEFINE_SCALING_GRID: u16 = 78;
const TAG_DEFINE_SHAPE4: u16 = 83;
const TAG_GFX_EXPORTER_INFO: u16 = 1000;
const TAG_GFX_DEFINE_EXTERNAL_IMAGE: u16 = 1001;
const TAG_GFX_DEFINE_EXTERNAL_IMAGE2: u16 = 1009;

/// Clip event flag for the key press event, which carries an extra key code byte.
const CLIP_EVENT_KEY_PRESS: u32 = 1 << 17;

const ACTION_STOP: u8 = 0x07;
const ACTION_DEFINE_FUNCTION2: u8 = 0x8E;
const ACTION_DEFINE_FUNCTION: u8 = 0x9B;

/// Line cap styles (LINESTYLE2 only; LINESTYLE1 lines are round capped).
pub const CAP_ROUND: u8 = 0;
pub const CAP_NONE: u8 = 1;
pub const CAP_SQUARE: u8 = 2;
/// Line join styles (LINESTYLE2 only; LINESTYLE1 lines are round joined).
pub const JOIN_ROUND: u8 = 0;
pub const JOIN_BEVEL: u8 = 1;
pub const JOIN_MITER: u8 = 2;

/// Resolves an imported movie by its file stem and returns the raw GFX file bytes.
pub type Resolver<'a> = dyn FnMut(&str) -> Option<Vec<u8>> + 'a;

/// A parsed GFx movie: stage properties, the character dictionary and the root timeline.
#[derive(Debug, Clone, PartialEq)]
pub struct Movie {
    /// Stage rectangle, in twips.
    pub frame_size: Rect,
    /// Frames per second.
    pub frame_rate: f32,
    /// Frame count from the header. It can differ from `timeline.len()` in malformed files.
    pub frame_count: u16,
    pub background_color: [u8; 3],
    pub file_attributes: FileAttributes,
    pub exporter_info: Option<ExporterInfo>,
    /// Characters by id. Imported characters are copies of the imported movie's characters.
    pub characters: HashMap<u16, Character>,
    /// Exported name to character id.
    pub exports: HashMap<String, u16>,
    /// Imported name to the local character id it was assigned.
    pub imports: HashMap<String, u16>,
    pub timeline: Vec<Frame>,
    /// The nine-slice rectangles (`DefineScalingGrid`, in twips) by sprite id: a scaled sprite keeps its
    /// corners and edges at their size and stretches only the middle (`movie::Grid9`).
    pub scaling_grids: HashMap<u16, Rect>,
    /// Conditions the C++ reader reports as warnings, such as unknown tags.
    pub warnings: Vec<String>,
}

impl Movie {
    /// Parse a movie. Any `ImportAssets2` tag fails, because no resolver is given.
    pub fn parse(data: &[u8]) -> Result<Movie> {
        parse_movie(data, &mut |_: &str| None)
    }

    /// Give each font of this movie the glyphs of the same-named font in `fallback` that it lacks. The
    /// movies' own fonts have no Cyrillic: the Russian locale's font movie (`fonts_ru-ru`) has it, and a
    /// save's names and areas are written in the language the game was played in. A code the font already
    /// has keeps its own glyph; the fallback's glyphs are copies, so they draw the same outlines.
    pub fn add_fallback_glyphs(&mut self, fallback: &Movie) {
        let fallback_fonts: Vec<&Font> = fallback
            .characters
            .values()
            .filter_map(|c| match c {
                Character::Font(f) => Some(f),
                _ => None,
            })
            .collect();
        for character in self.characters.values_mut() {
            let Character::Font(font) = character else {
                continue;
            };
            // the same style, else the same family (a face with no outlines of its own is drawn with them)
            let Some(source) = fallback_fonts
                .iter()
                .find(|f| f.name == font.name && f.bold == font.bold && f.italic == font.italic)
                .or_else(|| fallback_fonts.iter().find(|f| f.name == font.name))
            else {
                continue;
            };
            let have: std::collections::HashSet<u16> = font.glyphs.iter().map(|g| g.code).collect();
            let missing: Vec<Glyph> = source
                .glyphs
                .iter()
                .filter(|g| !have.contains(&g.code))
                .cloned()
                .collect();
            font.glyphs.extend(missing);
        }
        self.fill_empty_fonts();
    }

    /// Give a font that has no outlines at all the glyphs of the font of its family (the same name) that has
    /// the most. The movies' bold `Dragon Text` (character 296 of `levelup`) is a style record with no
    /// glyphs of its own: a field set in it showed nothing, and the Scaleform font library draws it with the
    /// family's outlines (the regular face, so bold is not shown).
    pub fn fill_empty_fonts(&mut self) {
        let mut donors: HashMap<String, Vec<Glyph>> = HashMap::new();
        for character in self.characters.values() {
            if let Character::Font(font) = character {
                let best = donors.entry(font.name.clone()).or_default();
                if font.glyphs.len() > best.len() {
                    *best = font.glyphs.clone();
                }
            }
        }
        for character in self.characters.values_mut() {
            if let Character::Font(font) = character {
                if font.glyphs.is_empty() {
                    if let Some(glyphs) = donors.get(&font.name) {
                        font.glyphs = glyphs.clone();
                    }
                }
            }
        }
    }

    /// Parse a movie, resolving `ImportAssets2` imports through `resolve`.
    pub fn parse_with_resolver(data: &[u8], resolve: &mut Resolver) -> Result<Movie> {
        parse_movie(data, resolve)
    }

    /// Look up a character by id.
    pub fn character(&self, id: u16) -> Option<&Character> {
        self.characters.get(&id)
    }

    /// The character id of an exported asset.
    pub fn export_id(&self, name: &str) -> Option<u16> {
        self.exports.get(name).copied()
    }
}

/// Rectangle with the C++ `Common::Rect` layout: origin plus size, in twips for stage coordinates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// 2x3 affine transform. A point maps as `x' = a*x + c*y + tx`, `y' = b*x + d*y + ty`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    /// Translation, in twips.
    pub tx: f32,
    pub ty: f32,
}

impl Default for Matrix {
    fn default() -> Self {
        Matrix {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        }
    }
}

/// Color transform. Multipliers are 8.8 fixed point (256 = 1.0), offsets are -255..255.
/// Components are ordered R, G, B, A. Without alpha, the A terms keep their identity values.
#[derive(Debug, Clone, PartialEq)]
pub struct ColorTransform {
    pub has_mul: bool,
    pub has_add: bool,
    pub mul: [i32; 4],
    pub add: [i32; 4],
}

impl Default for ColorTransform {
    fn default() -> Self {
        ColorTransform {
            has_mul: false,
            has_add: false,
            mul: [256; 4],
            add: [0; 4],
        }
    }
}

/// Header flags of a movie (FileAttributes tag). Only reported as warnings by the C++ reader.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileAttributes {
    pub use_direct_blit: bool,
    pub use_gpu: bool,
    pub has_metadata: bool,
    pub actionscript3: bool,
    pub use_network: bool,
}

/// GFX exporter info tag.
#[derive(Debug, Clone, PartialEq)]
pub struct ExporterInfo {
    pub version: u16,
    pub bitmap_format: u16,
    pub swf_name: String,
    /// Unknown 4-byte records, kept as read.
    pub code_offsets: Vec<[u8; 4]>,
}

/// An element that can be placed on the stage.
#[derive(Debug, Clone, PartialEq)]
pub enum Character {
    Sprite(Sprite),
    Shape(Shape),
    EditText(EditText),
    Font(Font),
    ExternalImage(ExternalImage),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sprite {
    pub frame_count: u16,
    pub frames: Vec<Frame>,
}

/// One frame of a timeline. The controls run before the frame is shown.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Frame {
    pub labels: Vec<String>,
    /// DoInitAction blocks, which run once when the owning movie or sprite is loaded.
    pub init_actions: Vec<InitAction>,
    pub controls: Vec<Control>,
}

impl Frame {
    fn is_empty(&self) -> bool {
        self.labels.is_empty() && self.init_actions.is_empty() && self.controls.is_empty()
    }
}

/// A control tag in a frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    PlaceObject(PlaceObject),
    RemoveObject(RemoveObject),
    DoAction(DoAction),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlaceObject {
    /// The Move flag: this placement replaces the object at the same depth.
    pub has_move: bool,
    pub depth: u16,
    pub character_id: Option<u16>,
    pub name: Option<String>,
    /// Translation in twips.
    pub matrix: Option<Matrix>,
    pub color_transform: Option<ColorTransform>,
    pub ratio: Option<u16>,
    pub clip_depth: Option<u16>,
    pub class_name: Option<String>,
    pub blend_mode: Option<u8>,
    pub visible: Option<bool>,
    pub clip_actions: Vec<ClipAction>,
}

/// An onClipEvent handler of a placed object.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipAction {
    /// The clip event flags the handler responds to.
    pub event_flags: u32,
    /// The key code, meaningful only for the key press event.
    pub key_code: u8,
    /// Raw bytecode, including the terminating zero action.
    pub actions: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RemoveObject {
    pub depth: u16,
    /// Only set by RemoveObject, not RemoveObject2.
    pub character_id: Option<u16>,
}

/// A DoAction block of a timeline.
#[derive(Debug, Clone, PartialEq)]
pub struct DoAction {
    /// Raw bytecode, including the terminating zero action.
    pub actions: Vec<u8>,
    /// Whether the top-level code contains a stop() action.
    pub has_stop: bool,
}

/// A DoInitAction block, owned by the frame it appears in.
#[derive(Debug, Clone, PartialEq)]
pub struct InitAction {
    /// The sprite the bytecode initializes.
    pub sprite_id: u16,
    /// Raw bytecode, including the terminating zero action.
    pub actions: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Shape {
    pub bounds: Rect,
    /// DefineShape4 only: fill with the nonzero winding rule instead of even-odd.
    pub uses_fill_winding_rule: bool,
    pub fill_styles: Vec<FillStyle>,
    pub line_styles: Vec<LineStyle>,
    pub shape_records: Vec<ShapeRecord>,
}

/// Fill style. Fill style indices in shape records are 1-based (0 means "no fill").
#[derive(Debug, Clone, PartialEq)]
pub enum FillStyle {
    Solid([u8; 4]),
    LinearGradient(Gradient),
    RadialGradient(Gradient),
    FocalRadialGradient(Gradient),
    Bitmap(BitmapFill),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Gradient {
    /// Maps the gradient square (-16384..16384 twips) into shape space.
    pub matrix: Matrix,
    pub spread_mode: u8,
    pub interpolation_mode: u8,
    /// Focal point for focal radial gradients (-1..1), 0 otherwise.
    pub focal_point: f32,
    pub records: Vec<GradientRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GradientRecord {
    pub ratio: u8,
    pub color: [u8; 4],
}

#[derive(Debug, Clone, PartialEq)]
pub struct BitmapFill {
    pub bitmap_id: u16,
    /// Maps bitmap pixels into shape space (a scale of 20 maps a pixel to a stage pixel).
    pub matrix: Matrix,
    /// Tiled (true) or clipped at the bitmap edges (false).
    pub repeating: bool,
    pub smoothed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LineStyle {
    /// In twips.
    pub width: u16,
    pub color: [u8; 4],
    /// The line's fill if it is not a solid color (LINESTYLE2 only).
    pub fill: Option<FillStyle>,
    /// One of `CAP_*`.
    pub start_cap: u8,
    /// One of `CAP_*`.
    pub end_cap: u8,
    /// One of `JOIN_*`.
    pub join: u8,
    /// Miter limit factor, only meaningful for `JOIN_MITER`.
    pub miter_limit: f32,
    /// The path is not closed, even if it ends where it starts.
    pub no_close: bool,
}

/// One record of a shape or glyph outline. Coordinates are in twips.
#[derive(Debug, Clone, PartialEq)]
pub enum ShapeRecord {
    StyleChange(StyleChange),
    /// Delta to the end point.
    StraightEdge {
        dx: i32,
        dy: i32,
    },
    /// Deltas to the control point, then from the control point to the anchor (end) point.
    CurvedEdge {
        control_dx: i32,
        control_dy: i32,
        anchor_dx: i32,
        anchor_dy: i32,
    },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StyleChange {
    /// Absolute move-to position.
    pub move_to: Option<(i32, i32)>,
    /// Fill on the left side of the following edges. Indices are global to the shape.
    pub fill_style0: Option<u32>,
    /// Fill on the right side of the following edges. Indices are global to the shape.
    pub fill_style1: Option<u32>,
    /// Line style. Indices are global to the shape.
    pub line_style: Option<u32>,
    /// Styles were added by this record and appended to the shape's arrays.
    pub new_styles: bool,
}

/// A Scaleform GFx font. Glyphs are shapes in EM units; the glyph fill is fill style 1.
#[derive(Debug, Clone, PartialEq)]
pub struct Font {
    pub name: String,
    pub bold: bool,
    pub italic: bool,
    pub glyphs: Vec<Glyph>,
    pub kerning_codes: Vec<KerningCode>,
    pub ascent: Option<u16>,
    pub descent: Option<u16>,
    pub leading: Option<i16>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Glyph {
    pub code: u16,
    /// Present only if the font has a layout.
    pub advance: Option<i16>,
    /// Present only if the font has a layout.
    pub bounds: Option<Rect>,
    pub shape_records: Vec<ShapeRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KerningCode {
    pub code1: u16,
    pub code2: u16,
    pub adjustment: i16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditText {
    pub bounds: Rect,
    pub word_wrap: bool,
    pub multi_line: bool,
    pub password: bool,
    pub read_only: bool,
    pub autosize: bool,
    pub no_select: bool,
    pub html: bool,
    pub border: bool,
    pub use_outlines: bool,
    pub variable_name: String,
    pub font_class: Option<String>,
    pub font_id: Option<u16>,
    pub font_height: Option<u16>,
    pub text_color: Option<[u8; 4]>,
    pub max_length: Option<u16>,
    pub initial_text: Option<String>,
    pub layout: Option<EditTextLayout>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditTextLayout {
    /// 0 left, 1 right, 2 center, 3 justify.
    pub alignment: u8,
    pub left_margin: u16,
    pub right_margin: u16,
    pub indent: u16,
    pub leading: i16,
}

/// An image the GFx runtime loads from the GUI's texture files.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalImage {
    /// The file name, including the extension (for example ".dds").
    pub name: String,
    pub export_name: String,
    pub width: u16,
    pub height: u16,
    pub bitmap_format: u16,
}

// ---------------------------------------------------------------------------------------------
// Container and tag stream
// ---------------------------------------------------------------------------------------------

fn parse_movie(data: &[u8], resolve: &mut Resolver) -> Result<Movie> {
    let body = decode_body(data)?;
    let mut r = Reader::new(&body);

    let frame_size = r.rect()?;
    // The frame rate is an 8.8 fixed point value stored little endian: fraction, then integer.
    let fraction = r.u8()?;
    let integer = r.u8()?;
    let frame_rate = f32::from(integer) + f32::from(fraction) / 256.0;
    let frame_count = r.u16le()?;

    let mut movie = Movie {
        frame_size,
        frame_rate,
        frame_count,
        background_color: [0; 3],
        file_attributes: FileAttributes::default(),
        exporter_info: None,
        characters: HashMap::new(),
        exports: HashMap::new(),
        imports: HashMap::new(),
        timeline: Vec::new(),
        scaling_grids: HashMap::new(),
        warnings: Vec::new(),
    };
    movie.timeline = read_root(&mut r, &mut movie, resolve)?;
    movie.fill_empty_fonts();
    Ok(movie)
}

/// Strip the container: `CFX`/`CWS` bodies are zlib-compressed after the 8-byte header,
/// `GFX`/`FWS` bodies follow the header uncompressed.
fn decode_body(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < 8 {
        return format_err("GFX file is too short for a header");
    }

    match &data[..3] {
        b"CFX" | b"CWS" => {
            // The 4-byte uncompressed length is not reliable, so the output size is unknown.
            let mut body = Vec::new();
            ZlibDecoder::new(&data[8..]).read_to_end(&mut body)?;
            Ok(body)
        }
        b"GFX" | b"FWS" => Ok(data[8..].to_vec()),
        magic => format_err(format!("invalid GFX magic {magic:?}")),
    }
}

struct TagHeader {
    kind: u16,
    len: usize,
}

fn read_tag_header(r: &mut Reader) -> Result<TagHeader> {
    // 10-bit type and 6-bit length in one little endian word; length 63 means a 32-bit length follows.
    let word = r.u16le()?;
    let mut len = usize::from(word & 0x3f);
    if len == 0x3f {
        len = r.u32le()? as usize;
    }
    Ok(TagHeader {
        kind: word >> 6,
        len,
    })
}

/// Tags that may appear both on the root timeline and in sprites. Returns false for other tags.
fn read_timeline_tag(
    kind: u16,
    b: &mut Reader,
    timeline: &mut Vec<Frame>,
    current: &mut Frame,
) -> Result<bool> {
    match kind {
        TAG_END => {}
        TAG_SHOW_FRAME => timeline.push(std::mem::take(current)),
        TAG_PLACE_OBJECT => current
            .controls
            .push(Control::PlaceObject(read_place_object_v1(b)?)),
        TAG_PLACE_OBJECT2 => current
            .controls
            .push(Control::PlaceObject(read_place_object(b, 1)?)),
        TAG_PLACE_OBJECT3 => current
            .controls
            .push(Control::PlaceObject(read_place_object(b, 2)?)),
        TAG_REMOVE_OBJECT => {
            let character_id = Some(b.u16le()?);
            let depth = b.u16le()?;
            current.controls.push(Control::RemoveObject(RemoveObject {
                depth,
                character_id,
            }));
        }
        TAG_REMOVE_OBJECT2 => {
            let depth = b.u16le()?;
            current.controls.push(Control::RemoveObject(RemoveObject {
                depth,
                character_id: None,
            }));
        }
        TAG_DO_ACTION => {
            let (actions, has_stop) = read_actions(b)?;
            current
                .controls
                .push(Control::DoAction(DoAction { actions, has_stop }));
        }
        TAG_FRAME_LABEL => current.labels.push(b.cstring()?),
        TAG_DO_INIT_ACTION => current.init_actions.push(read_init_action(b)?),
        TAG_START_SOUND
        | TAG_SOUND_STREAM_HEAD
        | TAG_SOUND_STREAM_HEAD2
        | TAG_SOUND_STREAM_BLOCK => b.skip_rest(),
        _ => return Ok(false),
    }
    Ok(true)
}

/// Read the root tag stream, returning the root timeline. Characters, exports and imports are
/// recorded in `movie`.
fn read_root(r: &mut Reader, movie: &mut Movie, resolve: &mut Resolver) -> Result<Vec<Frame>> {
    let mut timeline = Vec::new();
    let mut current = Frame::default();

    loop {
        let tag = read_tag_header(r)?;
        let start = r.pos;

        if tag.kind == TAG_DEFINE_FONT3 {
            // The tag length is authoritative: the font parser may read past it, as in the C++
            // reader, so it reads from the stream position and the stream then jumps to the end.
            let mut rest = Reader::at(r.data, start);
            let (id, font) = read_define_font(&mut rest, movie)?;
            insert_character(movie, id, Character::Font(font));
            r.seek(start + tag.len)?;
            continue;
        }

        let mut t = r.sub(tag.len)?;
        if !read_timeline_tag(tag.kind, &mut t, &mut timeline, &mut current)? {
            match tag.kind {
                TAG_DEFINE_SHAPE => insert_shape(movie, read_define_shape(&mut t, 1)?),
                TAG_DEFINE_SHAPE2 => insert_shape(movie, read_define_shape(&mut t, 2)?),
                TAG_DEFINE_SHAPE3 => insert_shape(movie, read_define_shape(&mut t, 3)?),
                TAG_DEFINE_SHAPE4 => insert_shape(movie, read_define_shape(&mut t, 4)?),
                TAG_SET_BACKGROUND_COLOR => movie.background_color = t.rgb()?,
                TAG_DEFINE_EDIT_TEXT => {
                    let (id, edit_text) = read_define_edit_text(&mut t)?;
                    insert_character(movie, id, Character::EditText(edit_text));
                }
                TAG_DEFINE_SPRITE => {
                    let (id, sprite) = read_define_sprite(&mut t)?;
                    insert_character(movie, id, Character::Sprite(sprite));
                }
                TAG_EXPORT_ASSETS => read_export_assets(&mut t, movie)?,
                TAG_FILE_ATTRIBUTES => read_file_attributes(&mut t, movie)?,
                TAG_IMPORT_ASSETS2 => read_import_assets(&mut t, movie, resolve)?,
                TAG_GFX_EXPORTER_INFO => {
                    movie.exporter_info = Some(read_exporter_info(&mut t, movie)?)
                }
                // DefineScalingGrid: the nine-slice rectangle of a sprite (the tooltip boxes, panels)
                TAG_DEFINE_SCALING_GRID => {
                    let id = t.u16le()?;
                    let grid = t.rect()?;
                    movie.scaling_grids.insert(id, grid);
                    t.skip_rest();
                }
                TAG_GFX_DEFINE_EXTERNAL_IMAGE | TAG_GFX_DEFINE_EXTERNAL_IMAGE2 => {
                    let (id, image) = read_external_image(&mut t, tag.kind)?;
                    insert_character(movie, id, Character::ExternalImage(image));
                }
                // Known but unsupported: skipped silently, as in the C++ reader.
                TAG_DEFINE_MORPH_SHAPE | TAG_CSM_TEXT_SETTINGS | TAG_METADATA => {
                    t.skip_rest();
                }
                _ => {
                    movie
                        .warnings
                        .push(format!("unknown tag type {}", tag.kind));
                    t.skip_rest();
                }
            }
        }

        if !t.is_empty() {
            return format_err(format!(
                "invalid read of tag {} (length {}, unread {} bytes)",
                tag.kind,
                tag.len,
                t.remaining()
            ));
        }
        if tag.kind == TAG_END {
            break;
        }
    }

    if !current.is_empty() {
        timeline.push(current);
    }
    Ok(timeline)
}

/// Read the tags of a sprite up to its End tag.
fn read_sprite_timeline(t: &mut Reader) -> Result<Vec<Frame>> {
    let mut timeline = Vec::new();
    let mut current = Frame::default();

    loop {
        let tag = read_tag_header(t)?;
        let mut b = t.sub(tag.len)?;
        if !read_timeline_tag(tag.kind, &mut b, &mut timeline, &mut current)? {
            return format_err(format!("forbidden tag type {} in sprite", tag.kind));
        }
        if !b.is_empty() {
            return format_err(format!("invalid read of tag {} in sprite", tag.kind));
        }
        if tag.kind == TAG_END {
            break;
        }
    }

    if !current.is_empty() {
        timeline.push(current);
    }
    Ok(timeline)
}

/// Characters are inserted if their id is free, as `std::map::insert` does in the C++ reader.
fn insert_character(movie: &mut Movie, id: u16, character: Character) {
    movie.characters.entry(id).or_insert(character);
}

fn insert_shape(movie: &mut Movie, (id, shape): (u16, Shape)) {
    insert_character(movie, id, Character::Shape(shape));
}

fn read_define_shape(t: &mut Reader, version: u8) -> Result<(u16, Shape)> {
    let id = t.u16le()?;
    let bounds = t.rect()?;

    let mut uses_fill_winding_rule = false;
    if version == 4 {
        let _edge_bounds = t.rect()?;
        // Reserved UB[5], UsesFillWindingRule, UsesNonScalingStrokes, UsesScalingStrokes.
        let flags = t.u8()?;
        uses_fill_winding_rule = (flags & 0x04) != 0;
    }

    let mut styles = ShapeStyles::default();
    let shape_records = read_shape(t, version, Some(&mut styles))?;

    Ok((
        id,
        Shape {
            bounds,
            uses_fill_winding_rule,
            fill_styles: styles.fills,
            line_styles: styles.lines,
            shape_records,
        },
    ))
}

fn read_export_assets(t: &mut Reader, movie: &mut Movie) -> Result<()> {
    let count = t.u16le()?;
    for _ in 0..count {
        let id = t.u16le()?;
        let name = t.cstring()?;
        // Later exports of the same name overwrite earlier ones, as in the C++ reader.
        movie.exports.insert(name, id);
    }
    Ok(())
}

fn read_import_assets(t: &mut Reader, movie: &mut Movie, resolve: &mut Resolver) -> Result<()> {
    let url = t.cstring()?;
    let stem = file_stem(&url);
    let data =
        resolve(stem).ok_or_else(|| Error::NotFound(format!("imported movie \"{stem}\"")))?;
    let import = parse_movie(&data, resolve)?;

    let reserved1 = t.u8()?;
    if reserved1 != 1 {
        movie.warnings.push(format!(
            "ImportAssets2 reserved byte is {reserved1}, expected 1"
        ));
    }
    let reserved2 = t.u8()?;
    if reserved2 != 0 {
        movie.warnings.push(format!(
            "ImportAssets2 reserved byte is {reserved2}, expected 0"
        ));
    }

    let count = t.u16le()?;
    for _ in 0..count {
        let tag = t.u16le()?;
        let name = t.cstring()?;
        let export_id = import
            .export_id(&name)
            .ok_or_else(|| Error::NotFound(format!("export \"{name}\" in \"{stem}\"")))?;
        let character = import
            .character(export_id)
            .ok_or_else(|| Error::NotFound(format!("character {export_id} in \"{stem}\"")))?
            .clone();
        insert_character(movie, tag, character);
        if let Some(grid) = import.scaling_grids.get(&export_id) {
            movie.scaling_grids.insert(tag, *grid);
        }
        movie.imports.insert(name, tag);
    }
    Ok(())
}

/// The file stem of a path, as `std::filesystem::path::stem` computes it on POSIX.
fn file_stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    }
}

fn read_file_attributes(t: &mut Reader, movie: &mut Movie) -> Result<()> {
    t.align();
    t.skip_bits(1)?; // Reserved
    let use_direct_blit = t.flag()?;
    let use_gpu = t.flag()?;
    let has_metadata = t.flag()?;
    let actionscript3 = t.flag()?;
    t.skip_bits(2)?; // Reserved
    let use_network = t.flag()?;
    t.skip_bits(24)?; // Must be zero

    if use_direct_blit {
        movie.warnings.push("Direct Blit is not supported".into());
    }
    if use_gpu {
        movie.warnings.push("useGPU flag is ignored".into());
    }
    if has_metadata {
        movie
            .warnings
            .push("Metadata loading is not supported".into());
    }
    if actionscript3 {
        movie.warnings.push("ActionScript3 is not supported".into());
    }
    if use_network {
        movie.warnings.push("Network usage is not supported".into());
    }

    movie.file_attributes = FileAttributes {
        use_direct_blit,
        use_gpu,
        has_metadata,
        actionscript3,
        use_network,
    };
    Ok(())
}

fn read_init_action(t: &mut Reader) -> Result<InitAction> {
    let sprite_id = t.u16le()?;
    let (actions, _) = read_actions(t)?;
    Ok(InitAction { sprite_id, actions })
}

fn read_define_sprite(t: &mut Reader) -> Result<(u16, Sprite)> {
    let id = t.u16le()?;
    let frame_count = t.u16le()?;
    let frames = read_sprite_timeline(t)?;
    Ok((
        id,
        Sprite {
            frame_count,
            frames,
        },
    ))
}

fn read_exporter_info(t: &mut Reader, movie: &mut Movie) -> Result<ExporterInfo> {
    let version = t.u16le()?;
    if version > 0x010A {
        t.skip(4)?;
    }

    let bitmap_format = t.u16le()?;
    if bitmap_format != 14 {
        movie.warnings.push(format!(
            "GFX exporter info bitmap format is {bitmap_format}, expected 14"
        ));
    }
    let prefix_len = t.u8()?;
    if prefix_len != 0 {
        movie.warnings.push(format!(
            "GFX exporter info prefix length is {prefix_len}, expected 0"
        ));
    }

    let swf_name = t.pstring()?;

    let mut code_offsets = Vec::new();
    if !t.is_empty() {
        let count = t.u16le()?;
        for _ in 0..count {
            let b = t.take(4)?;
            code_offsets.push([b[0], b[1], b[2], b[3]]);
        }
    }

    Ok(ExporterInfo {
        version,
        bitmap_format,
        swf_name,
        code_offsets,
    })
}

fn read_external_image(t: &mut Reader, kind: u16) -> Result<(u16, ExternalImage)> {
    let version = if kind == TAG_GFX_DEFINE_EXTERNAL_IMAGE2 {
        1
    } else {
        0
    };

    let id = if version == 0 {
        u32::from(t.u16le()?)
    } else {
        t.u32le()?
    };
    let id = u16::try_from(id).map_err(|_| {
        Error::Unsupported(format!("external image id {id} does not fit in 16 bits"))
    })?;

    let bitmap_format = t.u16le()?;
    let width = t.u16le()?;
    let height = t.u16le()?;

    let mut export_name = String::new();
    if version == 1 {
        export_name = t.pstring()?;
    }
    let mut name = t.pstring()?;

    // Version 1 has both an export name and a file name. A trailing second name in
    // version 0 is the export name, with the first string as the file name.
    if !t.is_empty() {
        export_name = name;
        name = t.pstring()?;
    }

    Ok((
        id,
        ExternalImage {
            name,
            export_name,
            width,
            height,
            bitmap_format,
        },
    ))
}

fn read_define_font(r: &mut Reader, movie: &mut Movie) -> Result<(u16, Font)> {
    let id = r.u16le()?;

    r.align();
    let has_layout = r.flag()?;
    let shift_jis = r.flag()?;
    let has_small_text = r.flag()?;
    let ansi = r.flag()?;
    let wide_offsets = r.flag()?;
    let wide_codes = r.flag()?;
    let italic = r.flag()?;
    let bold = r.flag()?;

    if shift_jis {
        movie
            .warnings
            .push("GFXFile::readDefineFont() ShiftJIS Encoding not supported".into());
    }
    if has_small_text {
        movie
            .warnings
            .push("GFXFile::readDefineFont() Small Text not supported".into());
    }
    if ansi {
        movie
            .warnings
            .push("GFXFile::readDefineFont() ANSI Encoding not supported".into());
    }

    r.skip(1)?; // Language code
                // Font names are often stored with a terminating zero.
    let name = r.pstring()?.trim_end_matches('\0').to_string();

    let num_glyphs = usize::from(r.u16le()?);
    let start_offset_table = r.pos;

    let mut offset_table = Vec::with_capacity(num_glyphs);
    for _ in 0..num_glyphs {
        let offset = if wide_offsets {
            r.u32le()? as usize
        } else {
            usize::from(r.u16le()?)
        };
        offset_table.push(offset);
    }
    let code_table_offset = if wide_offsets {
        r.u32le()? as usize
    } else {
        usize::from(r.u16le()?)
    };

    // Glyph shapes are addressed by the offset table, which is authoritative.
    let mut glyph_shapes = Vec::with_capacity(num_glyphs);
    for &offset in &offset_table {
        r.seek(start_offset_table + offset)?;
        glyph_shapes.push(read_shape(r, 0, None)?);
    }

    r.seek(start_offset_table + code_table_offset)?;
    let mut codes = Vec::with_capacity(num_glyphs);
    for _ in 0..num_glyphs {
        codes.push(if wide_codes {
            r.u16le()?
        } else {
            u16::from(r.u8()?)
        });
    }

    let mut ascent = None;
    let mut descent = None;
    let mut leading = None;
    let mut advances = Vec::new();
    let mut bounds = Vec::new();
    let mut kerning_codes = Vec::new();
    if has_layout {
        ascent = Some(r.u16le()?);
        descent = Some(r.u16le()?);
        leading = Some(r.i16le()?);

        for _ in 0..num_glyphs {
            advances.push(r.i16le()?);
        }
        for _ in 0..num_glyphs {
            bounds.push(r.rect()?);
        }

        let kerning_count = r.u16le()?;
        for _ in 0..kerning_count {
            let (code1, code2) = if wide_codes {
                (r.u16le()?, r.u16le()?)
            } else {
                (u16::from(r.u8()?), u16::from(r.u8()?))
            };
            let adjustment = r.i16le()?;
            kerning_codes.push(KerningCode {
                code1,
                code2,
                adjustment,
            });
        }
    }

    let glyphs = glyph_shapes
        .into_iter()
        .enumerate()
        .map(|(i, shape_records)| Glyph {
            code: codes[i],
            advance: advances.get(i).copied(),
            bounds: bounds.get(i).copied(),
            shape_records,
        })
        .collect();

    Ok((
        id,
        Font {
            name,
            bold,
            italic,
            glyphs,
            kerning_codes,
            ascent,
            descent,
            leading,
        },
    ))
}

fn read_define_edit_text(t: &mut Reader) -> Result<(u16, EditText)> {
    let id = t.u16le()?;
    let bounds = t.rect()?;

    let has_text = t.flag()?;
    let word_wrap = t.flag()?;
    let multi_line = t.flag()?;
    let password = t.flag()?;
    let read_only = t.flag()?;
    let has_text_color = t.flag()?;
    let has_max_length = t.flag()?;
    let has_font = t.flag()?;
    let has_font_class = t.flag()?;
    let autosize = t.flag()?;
    let has_layout = t.flag()?;
    let no_select = t.flag()?;
    let border = t.flag()?;
    let _was_static = t.flag()?;
    let html = t.flag()?;
    let use_outlines = t.flag()?;

    let font_id = if has_font { Some(t.u16le()?) } else { None };
    let font_class = if has_font_class {
        Some(t.cstring()?)
    } else {
        None
    };
    let font_height = if has_font { Some(t.u16le()?) } else { None };
    let text_color = if has_text_color {
        Some(t.rgba()?)
    } else {
        None
    };
    let max_length = if has_max_length {
        Some(t.u16le()?)
    } else {
        None
    };
    let layout = if has_layout {
        Some(EditTextLayout {
            alignment: t.u8()?,
            left_margin: t.u16le()?,
            right_margin: t.u16le()?,
            indent: t.u16le()?,
            leading: t.i16le()?,
        })
    } else {
        None
    };
    let variable_name = t.cstring()?;
    let initial_text = if has_text { Some(t.cstring()?) } else { None };

    Ok((
        id,
        EditText {
            bounds,
            word_wrap,
            multi_line,
            password,
            read_only,
            autosize,
            no_select,
            html,
            border,
            use_outlines,
            variable_name,
            font_class,
            font_id,
            font_height,
            text_color,
            max_length,
            initial_text,
            layout,
        },
    ))
}

// ---------------------------------------------------------------------------------------------
// Control tags
// ---------------------------------------------------------------------------------------------

fn read_place_object(r: &mut Reader, version: u8) -> Result<PlaceObject> {
    r.align();
    let has_clip_actions = r.flag()?;
    let has_clip_depth = r.flag()?;
    let has_name = r.flag()?;
    let has_ratio = r.flag()?;
    let has_color_transform = r.flag()?;
    let has_matrix = r.flag()?;
    let has_character = r.flag()?;
    let has_move = r.flag()?;

    // PlaceObject3 adds a second flag byte.
    let mut opaque_background = false;
    let mut has_visible = false;
    let mut has_image = false;
    let mut has_class_name = false;
    let mut has_cache_as_bitmap = false;
    let mut has_blend_mode = false;
    let mut has_filter_list = false;
    if version == 2 {
        r.skip_bits(1)?; // Reserved
        opaque_background = r.flag()?;
        has_visible = r.flag()?;
        has_image = r.flag()?;
        has_class_name = r.flag()?;
        has_cache_as_bitmap = r.flag()?;
        has_blend_mode = r.flag()?;
        has_filter_list = r.flag()?;
    }

    let mut p = PlaceObject {
        has_move,
        depth: r.u16le()?,
        ..PlaceObject::default()
    };

    if has_class_name || (has_image && has_character) {
        p.class_name = Some(r.cstring()?);
    }
    if has_character {
        p.character_id = Some(r.u16le()?);
    }
    if has_matrix {
        p.matrix = Some(r.matrix()?);
    }
    if has_color_transform {
        p.color_transform = Some(r.color_transform(true)?);
    }
    if has_ratio {
        p.ratio = Some(r.u16le()?);
    }
    if has_name {
        p.name = Some(r.cstring()?);
    }
    if has_clip_depth {
        p.clip_depth = Some(r.u16le()?);
    }
    if has_filter_list {
        skip_filter_list(r)?;
    }
    if has_blend_mode {
        p.blend_mode = Some(r.u8()?);
    }
    if has_cache_as_bitmap {
        r.skip(1)?;
    }
    if has_visible {
        p.visible = Some(r.u8()? != 0);
    }
    if opaque_background {
        r.skip(4)?; // Background color, RGBA
    }
    if has_clip_actions {
        p.clip_actions = read_clip_actions(r)?;
    }

    Ok(p)
}

/// PlaceObject (version 1): no flags, and the color transform is present only if bytes remain.
fn read_place_object_v1(r: &mut Reader) -> Result<PlaceObject> {
    let character_id = r.u16le()?;
    let depth = r.u16le()?;
    let matrix = r.matrix()?;
    let color_transform = if r.is_empty() {
        None
    } else {
        Some(r.color_transform(false)?)
    };

    Ok(PlaceObject {
        has_move: false,
        depth,
        character_id: Some(character_id),
        matrix: Some(matrix),
        color_transform,
        ..PlaceObject::default()
    })
}

fn read_clip_actions(r: &mut Reader) -> Result<Vec<ClipAction>> {
    r.skip(2)?; // Reserved
    r.skip(4)?; // Events covered by all actions

    // A zero event flag word ends the list.
    let mut clip_actions = Vec::new();
    while r.remaining() >= 4 {
        let event_flags = r.u32le()?;
        if event_flags == 0 {
            break;
        }

        let record_size = r.u32le()? as usize;
        // The record size is authoritative: it can include padding after the terminator.
        let mut record = r.sub(record_size)?;
        let key_code = if (event_flags & CLIP_EVENT_KEY_PRESS) != 0 {
            record.u8()?
        } else {
            0
        };
        let (actions, _) = read_actions(&mut record)?;

        clip_actions.push(ClipAction {
            event_flags,
            key_code,
            actions,
        });
    }
    Ok(clip_actions)
}

/// Read a filter list and discard it.
fn skip_filter_list(r: &mut Reader) -> Result<()> {
    let count = r.u8()?;
    for _ in 0..count {
        let filter_id = r.u8()?;
        match filter_id {
            0 => r.skip(23)?, // DropShadow
            1 => r.skip(9)?,  // Blur
            2 => r.skip(15)?, // Glow
            3 => r.skip(27)?, // Bevel
            4 | 7 => {
                // GradientGlow, GradientBevel
                let colors = usize::from(r.u8()?);
                r.skip(colors * 5 + 19)?;
            }
            5 => {
                // Convolution
                let matrix_x = usize::from(r.u8()?);
                let matrix_y = usize::from(r.u8()?);
                r.skip(8 + 4 * matrix_x * matrix_y + 5)?;
            }
            6 => r.skip(80)?, // ColorMatrix
            _ => return format_err(format!("unknown filter {filter_id}")),
        }
    }
    Ok(())
}

/// Read DoAction-style bytecode up to and including the zero terminator. Returns the raw bytes and
/// whether the top-level code calls stop().
///
/// Function bodies follow their DefineFunction(2) action, so bytecode inside them is not top-level.
fn read_actions(r: &mut Reader) -> Result<(Vec<u8>, bool)> {
    r.align();
    let start = r.pos;
    let mut has_stop = false;
    let mut function_end = 0usize;

    loop {
        let top_level = r.pos >= function_end;
        let code = r.raw_u8()?;
        if code == 0 {
            break;
        }

        if code >= 0x80 {
            let len = usize::from(r.u16le()?);
            let payload_end = r.pos + len;
            if (code == ACTION_DEFINE_FUNCTION || code == ACTION_DEFINE_FUNCTION2) && len >= 2 {
                // The code size is the last field of the payload.
                let code_size = match r.data.get(payload_end - 2..payload_end) {
                    Some(b) => u16::from_le_bytes([b[0], b[1]]) as usize,
                    None => return format_err("DefineFunction payload runs past end of data"),
                };
                if top_level {
                    function_end = payload_end + code_size;
                }
            }
            r.skip(len)?;
        } else if code == ACTION_STOP && top_level {
            has_stop = true;
        }
    }

    Ok((r.data[start..r.pos].to_vec(), has_stop))
}

// ---------------------------------------------------------------------------------------------
// Shapes, fills and lines
// ---------------------------------------------------------------------------------------------

/// The fill and line style arrays of a shape. Styles from later StyleChange records are appended.
#[derive(Debug, Default)]
struct ShapeStyles {
    fills: Vec<FillStyle>,
    lines: Vec<LineStyle>,
}

/// Read a shape's records. `styles` is the initial and appended style arrays (DefineShape only);
/// glyphs pass `None`, and then records may not add styles.
fn read_shape(
    r: &mut Reader,
    version: u8,
    mut styles: Option<&mut ShapeStyles>,
) -> Result<Vec<ShapeRecord>> {
    if let Some(s) = styles.as_deref_mut() {
        s.fills = read_fill_style_array(r, version)?;
        s.lines = read_line_style_array(r, version)?;
    }

    // Indices of the active style arrays into the shape's global arrays.
    let mut fill_base = 0u32;
    let mut line_base = 0u32;

    r.align();
    let mut fill_bits = r.bits(4)?;
    let mut line_bits = r.bits(4)?;

    let mut records = Vec::new();
    loop {
        if r.flag()? {
            // Edge record
            let straight = r.flag()?;
            let num_bits = r.bits(4)? + 2;

            if straight {
                let general = r.flag()?;
                let vertical = !general && r.flag()?;
                let dx = if general || !vertical {
                    r.sbits(num_bits)?
                } else {
                    0
                };
                let dy = if general || vertical {
                    r.sbits(num_bits)?
                } else {
                    0
                };
                records.push(ShapeRecord::StraightEdge { dx, dy });
            } else {
                let control_dx = r.sbits(num_bits)?;
                let control_dy = r.sbits(num_bits)?;
                let anchor_dx = r.sbits(num_bits)?;
                let anchor_dy = r.sbits(num_bits)?;
                records.push(ShapeRecord::CurvedEdge {
                    control_dx,
                    control_dy,
                    anchor_dx,
                    anchor_dy,
                });
            }
        } else {
            // Style change record. All flags zero is the end of the shape.
            let new_styles = r.flag()?;
            let line_style = r.flag()?;
            let fill_style1 = r.flag()?;
            let fill_style0 = r.flag()?;
            let move_to = r.flag()?;
            if !(new_styles || line_style || fill_style1 || fill_style0 || move_to) {
                break;
            }

            let mut change = StyleChange {
                new_styles,
                ..StyleChange::default()
            };

            if move_to {
                let n = r.bits(5)?;
                let x = r.sbits(n)?;
                let y = r.sbits(n)?;
                change.move_to = Some((x, y));
            }
            if fill_style0 {
                let index = r.bits(fill_bits)?;
                change.fill_style0 = Some(if index != 0 { index + fill_base } else { 0 });
            }
            if fill_style1 {
                let index = r.bits(fill_bits)?;
                change.fill_style1 = Some(if index != 0 { index + fill_base } else { 0 });
            }
            if line_style {
                let index = r.bits(line_bits)?;
                change.line_style = Some(if index != 0 { index + line_base } else { 0 });
            }

            if new_styles {
                let arrays = match styles.as_deref_mut() {
                    Some(arrays) if version >= 2 => arrays,
                    _ => {
                        return format_err("new styles can only be defined by DefineShape2 and up")
                    }
                };

                // The new arrays are byte aligned, and the bit counts restart after them.
                r.align();
                let new_fills = read_fill_style_array(r, version)?;
                let new_lines = read_line_style_array(r, version)?;

                fill_base = arrays.fills.len() as u32;
                line_base = arrays.lines.len() as u32;
                arrays.fills.extend(new_fills);
                arrays.lines.extend(new_lines);

                r.align();
                fill_bits = r.bits(4)?;
                line_bits = r.bits(4)?;
            }

            records.push(ShapeRecord::StyleChange(change));
        }
    }

    r.align();
    Ok(records)
}

fn read_fill_style_array(r: &mut Reader, version: u8) -> Result<Vec<FillStyle>> {
    let mut count = u16::from(r.u8()?);
    if count == 0xFF && version >= 2 {
        count = r.u16le()?;
    }
    (0..count).map(|_| read_fill_style(r, version)).collect()
}

fn read_fill_style(r: &mut Reader, version: u8) -> Result<FillStyle> {
    let kind = r.u8()?;
    Ok(match kind {
        0x00 => FillStyle::Solid(if version >= 3 {
            r.rgba()?
        } else {
            opaque(r.rgb()?)
        }),
        0x10 | 0x12 | 0x13 => {
            let matrix = r.matrix()?;
            r.align();
            let spread_mode = r.bits(2)? as u8;
            let interpolation_mode = r.bits(2)? as u8;
            let count = r.bits(4)?;
            let mut records = Vec::new();
            for _ in 0..count {
                records.push(read_gradient_record(r, version)?);
            }
            let focal_point = if kind == 0x13 {
                f32::from(r.i16le()?) / 256.0
            } else {
                0.0
            };

            let gradient = Gradient {
                matrix,
                spread_mode,
                interpolation_mode,
                focal_point,
                records,
            };
            match kind {
                0x10 => FillStyle::LinearGradient(gradient),
                0x12 => FillStyle::RadialGradient(gradient),
                _ => FillStyle::FocalRadialGradient(gradient),
            }
        }
        // Bitmap fills: 0x40 tiled smoothed, 0x41 clipped smoothed, 0x42 tiled, 0x43 clipped.
        0x40..=0x43 => {
            let bitmap_id = r.u16le()?;
            let matrix = r.matrix()?;
            FillStyle::Bitmap(BitmapFill {
                bitmap_id,
                matrix,
                repeating: kind == 0x40 || kind == 0x42,
                smoothed: kind == 0x40 || kind == 0x41,
            })
        }
        _ => return format_err(format!("unknown or unimplemented fill style {kind:#x}")),
    })
}

fn read_gradient_record(r: &mut Reader, version: u8) -> Result<GradientRecord> {
    let ratio = r.u8()?;
    let color = if version >= 3 {
        r.rgba()?
    } else {
        opaque(r.rgb()?)
    };
    Ok(GradientRecord { ratio, color })
}

fn read_line_style_array(r: &mut Reader, version: u8) -> Result<Vec<LineStyle>> {
    // Unlike fill styles, the 0xFF escape applies to every version.
    let mut count = u16::from(r.u8()?);
    if count == 0xFF {
        count = r.u16le()?;
    }
    (0..count).map(|_| read_line_style(r, version)).collect()
}

fn read_line_style(r: &mut Reader, version: u8) -> Result<LineStyle> {
    let width = r.u16le()?;

    if version == 4 {
        // LINESTYLE2
        r.align();
        let start_cap = r.bits(2)? as u8;
        let join = r.bits(2)? as u8;
        let has_fill = r.flag()?;
        r.skip_bits(3)?; // NoHScale, NoVScale, PixelHinting
        r.skip_bits(5)?; // Reserved
        let no_close = r.flag()?;
        let end_cap = r.bits(2)? as u8;

        let miter_limit = if join == JOIN_MITER {
            f32::from(r.u16le()?) / 256.0
        } else {
            3.0
        };

        let (fill, color) = if has_fill {
            let fill = read_fill_style(r, version)?;
            let color = match &fill {
                FillStyle::Solid(c) => *c,
                FillStyle::LinearGradient(g)
                | FillStyle::RadialGradient(g)
                | FillStyle::FocalRadialGradient(g) => g
                    .records
                    .first()
                    .map_or(DEFAULT_LINE_COLOR, |record| record.color),
                FillStyle::Bitmap(_) => DEFAULT_LINE_COLOR,
            };
            (Some(fill), color)
        } else {
            (None, r.rgba()?)
        };

        Ok(LineStyle {
            width,
            color,
            fill,
            start_cap,
            end_cap,
            join,
            miter_limit,
            no_close,
        })
    } else {
        let color = if version == 3 {
            r.rgba()?
        } else {
            opaque(r.rgb()?)
        };
        Ok(LineStyle {
            width,
            color,
            fill: None,
            start_cap: CAP_ROUND,
            end_cap: CAP_ROUND,
            join: JOIN_ROUND,
            miter_limit: 3.0,
            no_close: false,
        })
    }
}

const DEFAULT_LINE_COLOR: [u8; 4] = [0, 0, 0, 255];

fn opaque([r, g, b]: [u8; 3]) -> [u8; 4] {
    [r, g, b, 255]
}

// ---------------------------------------------------------------------------------------------
// Bit-level and byte-level readers
// ---------------------------------------------------------------------------------------------

/// Byte cursor over a slice, with MSB-first bit reads for the bit-packed SWF structures.
///
/// Byte reads first discard unread bits of the current byte, so a bit-packed structure never
/// leaks bits into the next one.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_byte: u8,
    bits_left: u32,
}

fn truncated<T>(at: usize, need: usize) -> Result<T> {
    format_err(format!(
        "unexpected end of data at offset {at} (need {need} bytes)"
    ))
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self::at(data, 0)
    }

    fn at(data: &'a [u8], pos: usize) -> Self {
        Reader {
            data,
            pos,
            bit_byte: 0,
            bits_left: 0,
        }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    /// Discard the unread bits of the current byte.
    fn align(&mut self) {
        self.bits_left = 0;
    }

    fn seek(&mut self, pos: usize) -> Result<()> {
        if pos > self.data.len() {
            return format_err(format!(
                "seek to offset {pos} past end of {} bytes",
                self.data.len()
            ));
        }
        self.pos = pos;
        self.align();
        Ok(())
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        self.align();
        let data: &'a [u8] = self.data;
        let Some(end) = self.pos.checked_add(n).filter(|&end| end <= data.len()) else {
            return truncated(self.pos, n);
        };
        let bytes = &data[self.pos..end];
        self.pos = end;
        Ok(bytes)
    }

    /// A reader over the next `n` bytes. This reader moves past them.
    fn sub(&mut self, n: usize) -> Result<Reader<'a>> {
        Ok(Reader::new(self.take(n)?))
    }

    fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }

    /// Consume everything that is left.
    fn skip_rest(&mut self) {
        self.align();
        self.pos = self.data.len();
    }

    fn raw_u8(&mut self) -> Result<u8> {
        match self.data.get(self.pos) {
            Some(&b) => {
                self.pos += 1;
                Ok(b)
            }
            None => truncated(self.pos, 1),
        }
    }

    fn u8(&mut self) -> Result<u8> {
        self.align();
        self.raw_u8()
    }

    fn u16le(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn i16le(&mut self) -> Result<i16> {
        Ok(self.u16le()? as i16)
    }

    fn u32le(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn rgb(&mut self) -> Result<[u8; 3]> {
        let b = self.take(3)?;
        Ok([b[0], b[1], b[2]])
    }

    fn rgba(&mut self) -> Result<[u8; 4]> {
        let b = self.take(4)?;
        Ok([b[0], b[1], b[2], b[3]])
    }

    /// Null-terminated string. Reading stops at the end of the data if there is no terminator.
    fn cstring(&mut self) -> Result<String> {
        self.align();
        let start = self.pos;
        let end = self.data[start..]
            .iter()
            .position(|&b| b == 0)
            .map_or(self.data.len(), |i| start + i);
        let s = String::from_utf8_lossy(&self.data[start..end]).into_owned();
        self.pos = (end + 1).min(self.data.len());
        Ok(s)
    }

    /// Byte-length-prefixed string. A short read at the end of the data is accepted.
    fn pstring(&mut self) -> Result<String> {
        let len = usize::from(self.u8()?);
        let n = len.min(self.remaining());
        let b = self.take(n)?;
        Ok(String::from_utf8_lossy(b).into_owned())
    }

    fn bit(&mut self) -> Result<u32> {
        if self.bits_left == 0 {
            self.bit_byte = self.raw_u8()?;
            self.bits_left = 8;
        }
        self.bits_left -= 1;
        Ok(u32::from(self.bit_byte >> self.bits_left) & 1)
    }

    fn flag(&mut self) -> Result<bool> {
        Ok(self.bit()? != 0)
    }

    fn bits(&mut self, n: u32) -> Result<u32> {
        let mut value = 0u32;
        for _ in 0..n {
            value = (value << 1) | self.bit()?;
        }
        Ok(value)
    }

    fn skip_bits(&mut self, n: u32) -> Result<()> {
        for _ in 0..n {
            self.bit()?;
        }
        Ok(())
    }

    /// Signed n-bit value in two's complement. Zero bits read as zero.
    fn sbits(&mut self, n: u32) -> Result<i32> {
        if n == 0 {
            return Ok(0);
        }
        let v = i64::from(self.bits(n)?);
        let sign = 1i64 << (n - 1);
        Ok(((v ^ sign) - sign) as i32)
    }

    /// Signed 16.16 fixed point value with n bits.
    fn fixed(&mut self, n: u32) -> Result<f32> {
        Ok(self.sbits(n)? as f32 / 65536.0)
    }

    fn rect(&mut self) -> Result<Rect> {
        self.align();
        let n = self.bits(5)?;
        let x_min = self.sbits(n)?;
        let x_max = self.sbits(n)?;
        let y_min = self.sbits(n)?;
        let y_max = self.sbits(n)?;
        self.align();
        Ok(Rect {
            x: x_min,
            y: y_min,
            width: x_max.wrapping_sub(x_min),
            height: y_max.wrapping_sub(y_min),
        })
    }

    fn matrix(&mut self) -> Result<Matrix> {
        self.align();
        let (mut a, mut d) = (1.0, 1.0);
        if self.flag()? {
            let n = self.bits(5)?;
            a = self.fixed(n)?;
            d = self.fixed(n)?;
        }
        let (mut b, mut c) = (0.0, 0.0);
        if self.flag()? {
            let n = self.bits(5)?;
            b = self.fixed(n)?; // RotateSkew0
            c = self.fixed(n)?; // RotateSkew1
        }
        let n = self.bits(5)?;
        let tx = self.sbits(n)? as f32;
        let ty = self.sbits(n)? as f32;
        self.align();
        Ok(Matrix { a, b, c, d, tx, ty })
    }

    fn color_transform(&mut self, with_alpha: bool) -> Result<ColorTransform> {
        self.align();
        let has_add = self.flag()?;
        let has_mul = self.flag()?;
        let n = self.bits(4)?;

        let terms = if with_alpha { 4 } else { 3 };
        let mut mul = [256i32; 4];
        if has_mul {
            for v in mul.iter_mut().take(terms) {
                *v = self.sbits(n)?;
            }
        }
        let mut add = [0i32; 4];
        if has_add {
            for v in add.iter_mut().take(terms) {
                *v = self.sbits(n)?;
            }
        }

        self.align();
        Ok(ColorTransform {
            has_mul,
            has_add,
            mul,
            add,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    /// MSB-first bit writer for building test data.
    #[derive(Default)]
    struct Bits {
        out: Vec<u8>,
        cur: u32,
        n: u32,
    }

    impl Bits {
        fn put(&mut self, v: i64, n: u32) {
            for i in (0..n).rev() {
                self.cur = (self.cur << 1) | (((v >> i) & 1) as u32);
                self.n += 1;
                if self.n == 8 {
                    self.out.push(self.cur as u8);
                    self.cur = 0;
                    self.n = 0;
                }
            }
        }

        fn align(&mut self) {
            if self.n > 0 {
                let rest = 8 - self.n;
                self.put(0, rest);
            }
        }

        fn finish(mut self) -> Vec<u8> {
            self.align();
            self.out
        }
    }

    fn rect_bytes(n: u32, x0: i64, y0: i64, x1: i64, y1: i64) -> Vec<u8> {
        let mut b = Bits::default();
        b.put(i64::from(n), 5);
        for v in [x0, x1, y0, y1] {
            b.put(v & ((1 << n) - 1), n);
        }
        b.finish()
    }

    /// Movie header: frame rect 0..8000 x 0..6000 twips at 30 fps, with `frames` as the count.
    fn header(frames: u16) -> Vec<u8> {
        let mut v = rect_bytes(16, 0, 0, 8000, 6000);
        v.push(0); // fraction
        v.push(30); // integer
        v.extend_from_slice(&frames.to_le_bytes());
        v
    }

    fn tag(kind: u16, body: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        if body.len() < 63 {
            v.extend_from_slice(&((kind << 6) | body.len() as u16).to_le_bytes());
        } else {
            v.extend_from_slice(&((kind << 6) | 63).to_le_bytes());
            v.extend_from_slice(&(body.len() as u32).to_le_bytes());
        }
        v.extend_from_slice(body);
        v
    }

    fn file(magic: &[u8; 3], body: &[u8]) -> Vec<u8> {
        let mut v = magic.to_vec();
        v.push(8);
        v.extend_from_slice(&((body.len() + 8) as u32).to_le_bytes());
        v.extend_from_slice(body);
        v
    }

    fn movie_body(frames: u16, tags: &[Vec<u8>]) -> Vec<u8> {
        let mut body = header(frames);
        for t in tags {
            body.extend_from_slice(t);
        }
        body.extend_from_slice(&tag(TAG_END, &[]));
        body
    }

    /// PlaceObject2 placing `character` at `depth` with a translation.
    fn place_object2(depth: u16, character: u16, tx: i64, ty: i64) -> Vec<u8> {
        let mut b = vec![0x06]; // HasMatrix | HasCharacter
        b.extend_from_slice(&depth.to_le_bytes());
        b.extend_from_slice(&character.to_le_bytes());
        let mut m = Bits::default();
        m.put(0, 1); // no scale
        m.put(0, 1); // no rotate
        m.put(16, 5);
        m.put(tx & 0xffff, 16);
        m.put(ty & 0xffff, 16);
        b.extend(m.finish());
        b
    }

    #[test]
    fn rejects_bad_magic() {
        let mut data = file(b"GFX", &[]);
        data[0] = b'X';
        assert!(Movie::parse(&data).is_err());
        assert!(Movie::parse(b"GFX").is_err());
    }

    #[test]
    fn parses_frames_labels_and_placements() {
        let tags = [
            tag(TAG_FRAME_LABEL, b"intro\0"),
            tag(TAG_PLACE_OBJECT2, &place_object2(1, 7, 200, -100)),
            tag(TAG_DO_ACTION, &[0x07, 0x00]),
            tag(TAG_SHOW_FRAME, &[]),
            tag(TAG_REMOVE_OBJECT2, &[1, 0]),
            tag(TAG_SHOW_FRAME, &[]),
        ];
        let movie = Movie::parse(&file(b"GFX", &movie_body(2, &tags))).unwrap();

        assert_eq!(movie.frame_count, 2);
        assert_eq!(movie.frame_rate, 30.0);
        assert_eq!(
            movie.frame_size,
            Rect {
                x: 0,
                y: 0,
                width: 8000,
                height: 6000
            }
        );
        assert_eq!(movie.timeline.len(), 2);

        let first = &movie.timeline[0];
        assert_eq!(first.labels, vec!["intro".to_string()]);
        assert_eq!(first.controls.len(), 2);
        let Control::PlaceObject(p) = &first.controls[0] else {
            panic!("expected PlaceObject")
        };
        assert_eq!(p.depth, 1);
        assert_eq!(p.character_id, Some(7));
        assert_eq!(p.matrix.map(|m| (m.tx, m.ty)), Some((200.0, -100.0)));
        let Control::DoAction(action) = &first.controls[1] else {
            panic!("expected DoAction")
        };
        assert_eq!(action.actions, vec![0x07, 0x00]);
        assert!(action.has_stop);

        assert_eq!(
            movie.timeline[1].controls,
            vec![Control::RemoveObject(RemoveObject {
                depth: 1,
                character_id: None
            })]
        );
    }

    #[test]
    fn compressed_movie_matches_plain() {
        let tags = [
            tag(TAG_SHOW_FRAME, &[]),
            tag(TAG_SET_BACKGROUND_COLOR, &[1, 2, 3]),
        ];
        let body = movie_body(1, &tags);
        let plain = Movie::parse(&file(b"GFX", &body)).unwrap();

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&body).unwrap();
        let compressed = Movie::parse(&file(b"CFX", &enc.finish().unwrap())).unwrap();

        assert_eq!(plain, compressed);
        assert_eq!(compressed.background_color, [1, 2, 3]);
    }

    #[test]
    fn parses_shape_with_style_changes() {
        // Bounds 0..400 twips. Fill style 1 is solid red, line style 1 is 20 twips blue.
        let mut body = vec![1, 0]; // shape id 1
        body.extend(rect_bytes(12, 0, 0, 400, 400));
        body.push(1); // fill style count
        body.extend([0x00, 255, 0, 0]);
        body.push(1); // line style count
        body.extend(20u16.to_le_bytes());
        body.extend([0, 0, 255]);

        let mut b = Bits::default();
        b.put(1, 4); // fill index bits
        b.put(1, 4); // line index bits
                     // Style change: move to (0, 0), fill0 = 1, line = 1.
        b.put(0, 1); // not an edge
        b.put(0, 1); // no new styles
        b.put(1, 1); // line style
        b.put(0, 1); // fill1
        b.put(1, 1); // fill0
        b.put(1, 1); // move
        b.put(16, 5);
        b.put(0, 16);
        b.put(0, 16);
        b.put(1, 1);
        b.put(1, 1);
        // Four edges: (400,0), (0,400), (-400,0), (0,-400), all in general form.
        for (dx, dy) in [(400i64, 0i64), (0, 400), (-400, 0), (0, -400)] {
            b.put(1, 1); // edge
            b.put(1, 1); // straight
            b.put(10, 4); // 12 bits
            b.put(1, 1); // general line
            b.put(dx & 0xfff, 12);
            b.put(dy & 0xfff, 12);
        }
        b.put(0, 6); // end of shape
        body.extend(b.finish());

        let movie = Movie::parse(&file(
            b"GFX",
            &movie_body(0, &[tag(TAG_DEFINE_SHAPE2, &body)]),
        ))
        .unwrap();
        let Character::Shape(shape) = movie.character(1).unwrap() else {
            panic!("expected shape")
        };

        assert_eq!(
            shape.bounds,
            Rect {
                x: 0,
                y: 0,
                width: 400,
                height: 400
            }
        );
        assert_eq!(shape.fill_styles, vec![FillStyle::Solid([255, 0, 0, 255])]);
        assert_eq!(shape.line_styles[0].width, 20);
        assert_eq!(shape.line_styles[0].color, [0, 0, 255, 255]);
        assert_eq!(shape.shape_records.len(), 5);
        assert_eq!(
            shape.shape_records[0],
            ShapeRecord::StyleChange(StyleChange {
                move_to: Some((0, 0)),
                fill_style0: Some(1),
                fill_style1: None,
                line_style: Some(1),
                new_styles: false,
            })
        );
        assert_eq!(
            shape.shape_records[3],
            ShapeRecord::StraightEdge { dx: -400, dy: 0 }
        );
    }

    #[test]
    fn sprite_holds_its_own_frames() {
        let mut sprite = vec![5, 0, 2, 0]; // id 5, two frames
        sprite.extend(tag(TAG_PLACE_OBJECT2, &place_object2(1, 3, 0, 0)));
        sprite.extend(tag(TAG_SHOW_FRAME, &[]));
        sprite.extend(tag(TAG_SHOW_FRAME, &[]));
        sprite.extend(tag(TAG_END, &[]));

        let movie = Movie::parse(&file(
            b"GFX",
            &movie_body(1, &[tag(TAG_DEFINE_SPRITE, &sprite)]),
        ))
        .unwrap();
        let Character::Sprite(s) = movie.character(5).unwrap() else {
            panic!("expected sprite")
        };
        assert_eq!(s.frame_count, 2);
        assert_eq!(s.frames.len(), 2);
        assert_eq!(s.frames[0].controls.len(), 1);
        assert!(s.frames[1].controls.is_empty());
    }

    #[test]
    fn a_font_without_outlines_takes_its_family_s() {
        let font = |name: &str, bold: bool, n: u16| Font {
            name: name.into(),
            bold,
            italic: false,
            glyphs: (0..n)
                .map(|code| Glyph {
                    code: 0x41 + code,
                    advance: Some(10),
                    bounds: None,
                    shape_records: Vec::new(),
                })
                .collect(),
            kerning_codes: Vec::new(),
            ascent: None,
            descent: None,
            leading: None,
        };
        let mut movie = Movie {
            frame_size: Rect::default(),
            frame_rate: 12.0,
            frame_count: 1,
            background_color: [0; 3],
            file_attributes: FileAttributes::default(),
            exporter_info: None,
            characters: [
                (1, Character::Font(font("Dragon Text", false, 3))),
                (2, Character::Font(font("Dragon Text", true, 0))),
                (3, Character::Font(font("Other", true, 0))),
            ]
            .into_iter()
            .collect(),
            exports: HashMap::new(),
            imports: HashMap::new(),
            timeline: Vec::new(),
            scaling_grids: HashMap::new(),
            warnings: Vec::new(),
        };
        movie.fill_empty_fonts();
        let glyphs = |id: u16| match movie.character(id) {
            Some(Character::Font(f)) => f.glyphs.len(),
            _ => panic!("not a font"),
        };
        assert_eq!(glyphs(2), 3, "the bold face draws with the family's glyphs");
        assert_eq!(glyphs(3), 0, "a family with no outlines stays empty");
    }

    #[test]
    fn fallback_glyphs_fill_only_the_codes_a_font_lacks() {
        let glyph = |code: u16, advance: i16| Glyph {
            code,
            advance: Some(advance),
            bounds: None,
            shape_records: Vec::new(),
        };
        let font = |name: &str, glyphs: Vec<Glyph>| Font {
            name: name.into(),
            bold: false,
            italic: false,
            glyphs,
            kerning_codes: Vec::new(),
            ascent: None,
            descent: None,
            leading: None,
        };
        let movie = |characters: Vec<(u16, Character)>| Movie {
            frame_size: Rect::default(),
            frame_rate: 12.0,
            frame_count: 1,
            background_color: [0; 3],
            file_attributes: FileAttributes::default(),
            exporter_info: None,
            characters: characters.into_iter().collect(),
            exports: HashMap::new(),
            imports: HashMap::new(),
            timeline: Vec::new(),
            scaling_grids: HashMap::new(),
            warnings: Vec::new(),
        };
        let mut main = movie(vec![(
            7,
            Character::Font(font("Nogard", vec![glyph(0x41, 10)])),
        )]);
        let fallback = movie(vec![
            (
                1,
                Character::Font(font("Nogard", vec![glyph(0x41, 99), glyph(0x410, 12)])),
            ),
            (2, Character::Font(font("Other", vec![glyph(0x411, 5)]))),
        ]);
        main.add_fallback_glyphs(&fallback);
        let Character::Font(f) = main.character(7).unwrap() else {
            panic!("font 7 is not a font");
        };
        // The font keeps its own 'A'; the Cyrillic 'А' comes from the same-named fallback font
        assert_eq!(f.glyphs.len(), 2);
        assert_eq!(
            f.glyphs.iter().find(|g| g.code == 0x41).unwrap().advance,
            Some(10)
        );
        assert_eq!(
            f.glyphs.iter().find(|g| g.code == 0x410).unwrap().advance,
            Some(12)
        );
    }

    #[test]
    fn imports_resolve_through_resolver() {
        let lib_tags = [
            tag(TAG_DEFINE_SHAPE, &{
                let mut b = vec![7, 0];
                b.extend(rect_bytes(8, 0, 0, 10, 10));
                b.extend([0, 0]); // no fills, no lines
                let mut bits = Bits::default();
                bits.put(0, 4);
                bits.put(0, 4);
                bits.put(0, 6); // end of shape
                b.extend(bits.finish());
                b
            }),
            tag(
                TAG_EXPORT_ASSETS,
                &[&1u16.to_le_bytes()[..], &7u16.to_le_bytes(), b"Button\0"].concat(),
            ),
        ];
        let lib = file(b"GFX", &movie_body(0, &lib_tags));

        let mut import_body = Vec::new();
        import_body.extend(b"ui/common/lib.gfx\0");
        import_body.extend([1, 0]);
        import_body.extend(1u16.to_le_bytes());
        import_body.extend(3u16.to_le_bytes());
        import_body.extend(b"Button\0");
        let main = file(
            b"GFX",
            &movie_body(0, &[tag(TAG_IMPORT_ASSETS2, &import_body)]),
        );

        let movie = Movie::parse_with_resolver(&main, &mut |stem: &str| {
            (stem == "lib").then(|| lib.clone())
        })
        .unwrap();
        assert!(matches!(movie.character(3), Some(Character::Shape(_))));
        assert_eq!(movie.imports.get("Button"), Some(&3));

        // Without a resolver the import cannot be satisfied.
        assert!(Movie::parse(&main).is_err());
    }

    #[test]
    fn tag_with_trailing_bytes_is_an_error() {
        // SetBackgroundColor is 3 bytes; a 4-byte body leaves one unread byte.
        let tags = [tag(TAG_SET_BACKGROUND_COLOR, &[1, 2, 3, 4])];
        assert!(Movie::parse(&file(b"GFX", &movie_body(0, &tags))).is_err());
    }

    #[test]
    fn external_image_v0_reads_export_then_file_name() {
        let mut body = 9u16.to_le_bytes().to_vec();
        body.extend(0u16.to_le_bytes()); // format
        body.extend(64u16.to_le_bytes());
        body.extend(32u16.to_le_bytes());
        // Two strings: the first is the export name, the second the file name.
        body.push(3);
        body.extend(b"Foo");
        body.push(5);
        body.extend(b"a.dds");
        let movie = Movie::parse(&file(
            b"GFX",
            &movie_body(0, &[tag(TAG_GFX_DEFINE_EXTERNAL_IMAGE, &body)]),
        ))
        .unwrap();
        let Character::ExternalImage(img) = movie.character(9).unwrap() else {
            panic!("expected external image")
        };
        assert_eq!((img.width, img.height), (64, 32));
        assert_eq!(img.name, "a.dds");
        assert_eq!(img.export_name, "Foo");
    }

    /// Parses every .gfx file in the Dragon Age: Origins install named by DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn parses_every_dao_gfx() {
        let Some(dir) = std::env::var_os("DAO_PATH") else {
            eprintln!("DAO_PATH is not set, skipping");
            return;
        };

        let (rm, names) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let gfx = aurora::filetype::from_extension("gfx").expect("gfx file type");

        let mut ok = 0usize;
        let mut warnings = 0usize;
        let mut failures = Vec::new();
        for (name, type_id) in names.iter().filter(|(_, t)| *t == gfx) {
            let parsed = rm.get(name, *type_id).and_then(|data| {
                Movie::parse_with_resolver(&data, &mut |stem: &str| rm.get(stem, gfx).ok())
            });
            match parsed {
                Ok(m) => {
                    ok += 1;
                    warnings += m.warnings.len();
                    for w in &m.warnings {
                        eprintln!("  {name}.gfx warning: {w}");
                    }
                    report(name, &m);
                }
                Err(e) => failures.push(format!("{name}.gfx: {e}")),
            }
        }

        eprintln!(
            "parsed {ok} GFX files, {} failed, {warnings} warnings",
            failures.len()
        );
        assert!(
            failures.is_empty(),
            "failed to parse:\n{}",
            failures.join("\n")
        );
    }

    fn report(name: &str, m: &Movie) {
        let (mut shapes, mut sprites, mut fonts, mut edit_texts, mut images) = (0, 0, 0, 0, 0);
        let mut clip_actions = count_clip_actions(&m.timeline);
        for c in m.characters.values() {
            match c {
                Character::Shape(_) => shapes += 1,
                Character::Sprite(s) => {
                    sprites += 1;
                    clip_actions += count_clip_actions(&s.frames);
                }
                Character::Font(_) => fonts += 1,
                Character::EditText(_) => edit_texts += 1,
                Character::ExternalImage(_) => images += 1,
            }
        }
        let controls: usize = m.timeline.iter().map(|f| f.controls.len()).sum();
        let frame_note = if m.timeline.len() == usize::from(m.frame_count) {
            String::new()
        } else {
            format!(" (header says {})", m.frame_count)
        };
        eprintln!(
            "{name:<32} shapes {shapes:4} sprites {sprites:3} fonts {fonts:3} editTexts {edit_texts:3} \
             externalImages {images:3} controls {controls:5} clipActions {clip_actions:4} frames {:3}{frame_note}",
            m.timeline.len()
        );
    }

    fn count_clip_actions(frames: &[Frame]) -> usize {
        frames
            .iter()
            .flat_map(|f| &f.controls)
            .map(|c| match c {
                Control::PlaceObject(p) => p.clip_actions.len(),
                _ => 0,
            })
            .sum()
    }
}
