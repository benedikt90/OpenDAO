//! The interface between the VM and the display list and platform it runs in.
//!
//! The VM never looks at the display list itself. Movie clips are opaque [`ClipId`]s allocated
//! by the host; the VM keeps one ActionScript object per clip (see `Vm::clip_object`). Every
//! method has a default, so a host only implements what it supports.

use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Instant;

use super::object::ObjectId;

/// Opaque handle for a movie clip, allocated by the host. [`ClipId::ROOT`] is the initial root timeline.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClipId(pub u32);

impl ClipId {
    pub const ROOT: ClipId = ClipId(0);
}

/// Display-list properties of a movie clip (`_x`, `_alpha`, ...).
///
/// `_target` and `_parent` are not here: the VM computes the target path and asks the host for
/// the parent clip with [`MovieHost::clip_parent`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ClipProperty {
    X,
    Y,
    XScale,
    YScale,
    CurrentFrame,
    TotalFrames,
    Alpha,
    Visible,
    Width,
    Height,
    Rotation,
    Name,
    FramesLoaded,
    DropTarget,
    Url,
    HighQuality,
    FocusRect,
    SoundBufTime,
    Quality,
    XMouse,
    YMouse,
    /// `text` of a TextField (plain text).
    Text,
    /// `htmlText` of a TextField.
    HtmlText,
    /// `length` of a TextField: its number of characters (read-only).
    TextLength,
    /// `textColor` of a TextField: the colour of its text, as 0xRRGGBB.
    TextColor,
    /// Scaleform TextField extension for positioned copies of a glyph.
    ShadowStyle,
    /// Colour of the glyph shadow copies, as 0xRRGGBB.
    ShadowColor,
    /// `autoSize` of a TextField: "none", "left", "right" or "center". An auto-sized field's `_width` is its text's.
    AutoSize,
    /// `wordWrap` of a TextField: whether a line too wide for the field breaks at a space.
    WordWrap,
    /// `scroll` of a TextField: the number of its top visible line, from 1.
    Scroll,
    /// `maxscroll` of a TextField: the highest `scroll` (read-only).
    MaxScroll,
    /// `bottomScroll` of a TextField: the number of its bottom visible line (read-only).
    BottomScroll,
}

impl ClipProperty {
    /// The property a TextField object has under this name ("text", "htmlText").
    pub fn from_text_name(name: &str) -> Option<ClipProperty> {
        Some(match name {
            "text" => ClipProperty::Text,
            "htmlText" => ClipProperty::HtmlText,
            "length" => ClipProperty::TextLength,
            "textColor" => ClipProperty::TextColor,
            "shadowStyle" => ClipProperty::ShadowStyle,
            "shadowColor" => ClipProperty::ShadowColor,
            "autoSize" => ClipProperty::AutoSize,
            "wordWrap" => ClipProperty::WordWrap,
            "scroll" => ClipProperty::Scroll,
            "maxscroll" => ClipProperty::MaxScroll,
            "bottomScroll" => ClipProperty::BottomScroll,
            _ => return None,
        })
    }

    /// The property with this ActionScript name ("_x", "_name", ...), if the host provides it.
    pub fn from_name(name: &str) -> Option<ClipProperty> {
        Some(match name {
            "_x" => ClipProperty::X,
            "_y" => ClipProperty::Y,
            "_xscale" => ClipProperty::XScale,
            "_yscale" => ClipProperty::YScale,
            "_currentframe" => ClipProperty::CurrentFrame,
            "_totalframes" => ClipProperty::TotalFrames,
            "_alpha" => ClipProperty::Alpha,
            "_visible" => ClipProperty::Visible,
            "_width" => ClipProperty::Width,
            "_height" => ClipProperty::Height,
            "_rotation" => ClipProperty::Rotation,
            "_name" => ClipProperty::Name,
            "_framesloaded" => ClipProperty::FramesLoaded,
            "_droptarget" => ClipProperty::DropTarget,
            "_url" => ClipProperty::Url,
            "_highquality" => ClipProperty::HighQuality,
            "_focusrect" => ClipProperty::FocusRect,
            "_soundbuftime" => ClipProperty::SoundBufTime,
            "_quality" => ClipProperty::Quality,
            "_xmouse" => ClipProperty::XMouse,
            "_ymouse" => ClipProperty::YMouse,
            _ => return None,
        })
    }
}

/// A value exchanged with the host. Unlike [`super::Value`], it never needs the VM to be read:
/// objects are opaque handles, and clips are given as [`ClipId`]s.
#[derive(Clone, Debug, PartialEq)]
pub enum HostValue {
    Undefined,
    Null,
    Boolean(bool),
    Number(f64),
    String(Rc<str>),
    Clip(ClipId),
    Object(ObjectId),
}

/// A call the host asks the movie to run after a frame's actions. `name` is a dotted path to a
/// function (`TokenManager.cm_mapCallbacks.3`), and `args` are its arguments.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameCall {
    pub name: String,
    pub args: Vec<HostValue>,
}

/// What the VM needs from the display list and the platform.
pub trait MovieHost {
    /// Calls to run after the next frame, in order. The host pushes values this way, since it
    /// cannot call into the movie from inside one of the movie's external calls.
    fn frame_calls(&mut self) -> Vec<FrameCall> {
        Vec::new()
    }

    /// Read a display-list property of a clip.
    fn clip_get(&mut self, _clip: ClipId, _prop: ClipProperty) -> HostValue {
        HostValue::Undefined
    }

    /// Write a display-list property of a clip. The value is always a primitive.
    fn clip_set(&mut self, _clip: ClipId, _prop: ClipProperty, _value: HostValue) {}

    /// The parent clip (`_parent`), or None for the root.
    fn clip_parent(&mut self, _clip: ClipId) -> Option<ClipId> {
        None
    }

    /// gotoAndPlay() / gotoAndStop() with a 0-based frame.
    fn clip_goto_frame(&mut self, _clip: ClipId, _frame: u32, _play: bool) {}

    /// gotoAndPlay() / gotoAndStop() with a label. Returns false if the label does not exist.
    fn clip_goto_label(&mut self, _clip: ClipId, _label: &str, _play: bool) -> bool {
        false
    }

    fn clip_play(&mut self, _clip: ClipId) {}
    fn clip_stop(&mut self, _clip: ClipId) {}
    fn clip_next_frame(&mut self, _clip: ClipId) {}
    fn clip_prev_frame(&mut self, _clip: ClipId) {}

    /// The bytecode of a frame (number or label), for callFrame(). None if there is none.
    fn clip_frame_actions(&mut self, _clip: ClipId, _frame: &HostValue) -> Option<Rc<[u8]>> {
        None
    }

    /// duplicateMovieClip(). Returns the new clip.
    fn clip_duplicate(&mut self, _clip: ClipId, _name: &str, _depth: i32) -> Option<ClipId> {
        None
    }

    /// removeMovieClip().
    fn clip_remove(&mut self, _clip: ClipId) {}

    /// The names the children of the clips just created are known by, as (parent, name, child), taken
    /// out of the host's queue so that the script that created them can use them at once
    /// (`mc = attachMovie(...); mc.child.method()` works in Flash). Hosts that name children when
    /// they run their queued work return none.
    fn take_defines(&mut self) -> Vec<(ClipId, String, ClipId)> {
        Vec::new()
    }

    /// The registered-class constructors of the clips just created, as (clip, class), taken out of
    /// the host's queue so that `attachMovie` can run them at once, as Flash does (the new clip has
    /// its class's methods when the call returns). Hosts that run their queued work in order
    /// return none.
    fn take_constructs(&mut self) -> Vec<(ClipId, String)> {
        Vec::new()
    }

    /// attachMovie(linkage, name, depth). Returns the new clip.
    fn clip_attach_movie(
        &mut self,
        _clip: ClipId,
        _linkage: &str,
        _name: &str,
        _depth: i32,
    ) -> Option<ClipId> {
        None
    }

    /// createEmptyMovieClip(name, depth). Returns the new clip.
    fn clip_create_empty(&mut self, _clip: ClipId, _name: &str, _depth: i32) -> Option<ClipId> {
        None
    }

    /// createTextField(name, depth, ...). `bounds` is x, y, width, height. Returns the new text
    /// field, or None if it could not be created.
    fn clip_create_text_field(
        &mut self,
        _clip: ClipId,
        _name: &str,
        _depth: i32,
        _bounds: [f64; 4],
    ) -> Option<ClipId> {
        None
    }

    /// Is this clip a text field? Its ActionScript object then has the TextField properties.
    fn clip_is_text(&mut self, _clip: ClipId) -> bool {
        false
    }

    /// The bounds of a clip (xMin, yMin, xMax, yMax in pixels) in the coordinate space of
    /// `target`, or of the stage if there is no target. None if the clip has no content.
    fn clip_bounds(&mut self, _clip: ClipId, _target: Option<ClipId>) -> Option<[f64; 4]> {
        None
    }

    /// localToGlobal (`to_global` true) or globalToLocal of a point in pixels. None if the clip
    /// has no transform to convert with.
    fn clip_point(
        &mut self,
        _clip: ClipId,
        _x: f64,
        _y: f64,
        _to_global: bool,
    ) -> Option<(f64, f64)> {
        None
    }

    /// Any other MovieClip method that needs the display list (hitTest, drawing, getBounds, ...).
    /// Returns None if the host does not implement the method.
    fn clip_method(
        &mut self,
        _clip: ClipId,
        _method: &str,
        _args: &[HostValue],
    ) -> Option<HostValue> {
        None
    }

    /// fscommand(command, argument), or a `FSCommand:` GetURL action.
    fn fscommand(&mut self, _command: &str, _argument: &str) -> HostValue {
        HostValue::Undefined
    }

    /// flash.external.ExternalInterface.call(name, args...).
    fn external_call(&mut self, _name: &str, _args: &[HostValue]) -> HostValue {
        HostValue::Null
    }

    /// Arrays the host stores in the movie after an `external_call` (the engine's
    /// `SetVariable("_root.Name", array)`): a path under `_root` and the elements.
    fn take_root_arrays(&mut self) -> Vec<(String, Vec<HostValue>)> {
        Vec::new()
    }

    /// trace() output.
    fn trace(&mut self, _message: &str) {}

    /// Object.registerClass(name, constructor).
    fn register_class(&mut self, _name: &str, _constructor: ObjectId) {}

    /// Milliseconds since an arbitrary start point, for getTimer(), setInterval() and friends.
    fn time_ms(&mut self) -> u32 {
        static START: OnceLock<Instant> = OnceLock::new();
        let start = START.get_or_init(Instant::now);
        start.elapsed().as_millis() as u32
    }
}

/// A host that does nothing. Useful for running scripts without a display list.
#[derive(Debug, Default)]
pub struct NullHost;

impl MovieHost for NullHost {}
