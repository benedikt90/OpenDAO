//! The MovieClip and TextField classes. Timeline control goes straight to the host; the methods
//! that need the display list (attachMovie, hitTest, drawing, ...) are forwarded to the host too.

use super::arg;
use crate::avm::host::{ClipId, ClipProperty, HostValue};
use crate::avm::object::{Kind, ObjectId};
use crate::avm::string_to_number;
use crate::avm::value::Value;
use crate::avm::{Error, Vm};

/// MovieClip methods that the host implements. Each is forwarded to `MovieHost::clip_method`
/// unless the VM handles it itself.
const RUNTIME_METHODS: [&str; 35] = [
    "attachMovie",
    "createEmptyMovieClip",
    "createTextField",
    "duplicateMovieClip",
    "removeMovieClip",
    "getDepth",
    "swapDepths",
    "getNextHighestDepth",
    "getInstanceAtDepth",
    "hitTest",
    "getBounds",
    "getRect",
    "localToGlobal",
    "globalToLocal",
    "setMask",
    "startDrag",
    "stopDrag",
    "getBytesLoaded",
    "getBytesTotal",
    "loadMovie",
    "unloadMovie",
    "attachBitmap",
    "beginFill",
    "beginGradientFill",
    "beginBitmapFill",
    "lineStyle",
    "lineGradientStyle",
    "moveTo",
    "lineTo",
    "curveTo",
    "endFill",
    "clear",
    "getURL",
    "getSWFVersion",
    "getTextSnapshot",
];

/// The clip an object stands for.
fn clip_of_value(vm: &Vm, this: &Value) -> Option<ClipId> {
    this.as_object().and_then(|o| vm.clip_of(o))
}

/// Timeline control: play, stop, nextFrame, prevFrame, gotoAndPlay, gotoAndStop.
fn timeline(vm: &mut Vm, this: Value, args: &[Value], tag: &'static str) -> Result<Value, Error> {
    let Some(clip) = clip_of_value(vm, &this) else {
        return Ok(Value::Undefined);
    };

    match tag {
        "play" => vm.host.clip_play(clip),
        "stop" => vm.host.clip_stop(clip),
        "nextFrame" => vm.host.clip_next_frame(clip),
        "prevFrame" => vm.host.clip_prev_frame(clip),
        _ => {
            let play = tag == "gotoAndPlay";
            let frame = arg(args, 0);
            match &frame {
                Value::String(s) if string_to_number(s).is_nan() => {
                    let label = s.to_string();
                    vm.host.clip_goto_label(clip, &label, play);
                }
                _ => {
                    let n = vm.to_number(&frame)?;
                    if n >= 1.0 {
                        vm.host
                            .clip_goto_frame(clip, (n as u32).wrapping_sub(1), play);
                    }
                }
            }
            // The clips the frame placed are named at once, so the rest of this script finds them (itemexamine's
            // StartScene jumps to its "left" frame, then sets an init function on the clip that frame placed)
            define_placed(vm);
        }
    }
    Ok(Value::Undefined)
}

/// Define the names of the clips the host placed since the last call (their parents' members), as a script sees them.
fn define_placed(vm: &mut Vm) {
    for (parent, child_name, child) in vm.host.take_defines() {
        let parent = vm.clip_object(parent);
        let child = vm.clip_object(child);
        vm.define_member(parent, &child_name, Value::Object(child), 0);
    }
}

/// Define `name` on `object`, returning the clip object if the host created one.
fn attach_result(vm: &mut Vm, object: ObjectId, name: &str, created: Option<ClipId>) -> Value {
    match created {
        Some(clip) => {
            // The children the new clip's first frame placed are named at once
            define_placed(vm);
            let child = vm.clip_object(clip);
            vm.define_member(object, name, Value::Object(child), 0);
            Value::Object(child)
        }
        None => Value::Undefined,
    }
}

/// The display-list methods of MovieClip.
fn runtime(vm: &mut Vm, this: Value, args: &[Value], tag: &'static str) -> Result<Value, Error> {
    let Some(object) = this.as_object() else {
        return Ok(Value::Undefined);
    };
    let Some(clip) = vm.clip_of(object) else {
        return Ok(Value::Undefined);
    };

    match tag {
        "attachMovie" => {
            let linkage = vm.arg_string(args, 0)?;
            let name = vm.arg_string(args, 1)?;
            let depth = vm.to_int32(&arg(args, 2))?;
            let created = vm.host.clip_attach_movie(clip, &linkage, &name, depth);
            let result = attach_result(vm, object, &name, created);
            // The init object's properties are set before the clip's constructor runs
            if let (Value::Object(child), Some(init)) =
                (&result, args.get(3).and_then(Value::as_object))
            {
                for slot in vm.slots(init) {
                    let value = vm.get_member(init, &slot)?;
                    vm.set_member(*child, &slot, value)?;
                }
            }
            // The constructors of the new clips (and of the ones it placed) run now, so the clip
            // has its class's methods when the script uses it
            if matches!(result, Value::Object(_)) {
                for (clip, class) in vm.host.take_constructs() {
                    let Some(constructor) = vm.registered_class(&class) else {
                        continue;
                    };
                    let object = vm.clip_object(clip);
                    let prototype = match vm.get_member(constructor, "prototype") {
                        Ok(Value::Object(p)) => Some(p),
                        _ => None,
                    };
                    if let Some(prototype) = prototype {
                        vm.set_prototype(object, Some(prototype));
                    }
                    // A constructor's error is the script's own, and does not stop the caller
                    let _ = vm.call_function(constructor, Value::Object(object), &[], prototype);
                }
            }
            Ok(result)
        }
        "createEmptyMovieClip" => {
            let name = vm.arg_string(args, 0)?;
            let depth = vm.to_int32(&arg(args, 1))?;
            let created = vm.host.clip_create_empty(clip, &name, depth);
            Ok(attach_result(vm, object, &name, created))
        }
        "createTextField" => {
            let name = vm.arg_string(args, 0)?;
            let depth = vm.to_int32(&arg(args, 1))?;
            let mut bounds = [0.0; 4];
            for (i, b) in bounds.iter_mut().enumerate() {
                *b = vm.arg_number(args, i + 2)?;
            }
            match vm.host.clip_create_text_field(clip, &name, depth, bounds) {
                Some(field) => {
                    let field = vm.text_object(field);
                    vm.define_member(object, &name, Value::Object(field), 0);
                    Ok(Value::Object(field))
                }
                None => Ok(Value::Undefined),
            }
        }
        "getBounds" | "getRect" => {
            // Bounds in the coordinate space of the target clip, or of the stage without one
            let target = args
                .first()
                .and_then(|v| v.as_object())
                .and_then(|o| vm.clip_of(o));
            let bounds = vm.host.clip_bounds(clip, target).unwrap_or([0.0; 4]);
            Ok(Value::Object(vm.rectangle(bounds)))
        }
        "localToGlobal" | "globalToLocal" => {
            // The point is an object with x and y, changed in place
            let Some(point) = args.first().and_then(|v| v.as_object()) else {
                return Ok(Value::Undefined);
            };
            let x = vm.get_member(point, "x")?;
            let y = vm.get_member(point, "y")?;
            let x = vm.to_number(&x)?;
            let y = vm.to_number(&y)?;
            let to_global = tag == "localToGlobal";
            if let Some((ox, oy)) = vm.host.clip_point(clip, x, y, to_global) {
                vm.set_member(point, "x", Value::Number(ox))?;
                vm.set_member(point, "y", Value::Number(oy))?;
            }
            Ok(Value::Undefined)
        }
        "duplicateMovieClip" => {
            let name = vm.arg_string(args, 0)?;
            let depth = vm.to_int32(&arg(args, 1))?;
            Ok(vm
                .duplicate_clip(object, &name, depth)
                .map_or(Value::Undefined, Value::Object))
        }
        "removeMovieClip" => {
            // The parent stops naming the clip at once, not when the host runs its queued work:
            // `MovieUtils.RemoveAllChildren` removes a child and goes on to `parent[child._name] =
            // null`, and the removed clip no longer answers `_name`, so that line did nothing and
            // the next `Element.AddChild` of the same name was refused ("duplicate name") because
            // `parent[name]` still held the dead clip (the minimap's CameraIcon_mc).
            let parent = vm.host.clip_parent(clip);
            let name = match vm.host.clip_get(clip, ClipProperty::Name) {
                HostValue::String(name) => Some(name.to_string()),
                _ => None,
            };
            vm.host.clip_remove(clip);
            if let (Some(parent), Some(name)) = (parent, name) {
                let parent = vm.clip_object(parent);
                if matches!(vm.get_member(parent, &name), Ok(Value::Object(o)) if o == object) {
                    vm.delete_member(parent, &name);
                }
            }
            Ok(Value::Undefined)
        }
        _ => {
            let host_args: Vec<HostValue> = args.iter().map(|v| vm.host_value(v)).collect();
            match vm.host.clip_method(clip, tag, &host_args) {
                Some(result) => Ok(vm.from_host(result)),
                None => Ok(Value::Undefined),
            }
        }
    }
}

/// The members of a MovieClipLoader: the listeners are kept in the array `__listeners`.
fn loader(vm: &mut Vm, this: Value, args: &[Value], tag: &'static str) -> Result<Value, Error> {
    let Some(object) = this.as_object() else {
        return Ok(Value::Undefined);
    };
    let listeners = match vm.get_member(object, "__listeners")?.as_object() {
        Some(list) => list,
        None => {
            let list = vm.new_array(Vec::new());
            vm.define_member(
                object,
                "__listeners",
                Value::Object(list),
                crate::avm::object::DONT_ENUM,
            );
            list
        }
    };
    match tag {
        "addListener" => {
            vm.array_push(listeners, arg(args, 0));
            Ok(Value::Boolean(true))
        }
        "removeListener" => {
            let kept: Vec<Value> = vm
                .array_values(listeners)
                .unwrap_or_default()
                .into_iter()
                .filter(|l| l.as_object() != arg(args, 0).as_object())
                .collect();
            let list = vm.new_array(kept);
            vm.define_member(
                object,
                "__listeners",
                Value::Object(list),
                crate::avm::object::DONT_ENUM,
            );
            Ok(Value::Boolean(true))
        }
        "unloadClip" => {
            let target = arg(args, 0);
            runtime(vm, target, &[], "unloadMovie")?;
            Ok(Value::Boolean(true))
        }
        _ => {
            // loadClip(url, target): the image is known at once, so the listeners hear all of
            // onLoadStart, onLoadComplete and onLoadInit now (Flash calls them as the load goes).
            let target = arg(args, 1);
            let url = arg(args, 0);
            runtime(vm, target.clone(), &[url], "loadMovie")?;
            for listener in vm.array_values(listeners).unwrap_or_default() {
                let Some(l) = listener.as_object() else {
                    continue;
                };
                for (event, extra) in [
                    ("onLoadStart", None),
                    ("onLoadComplete", Some(200.0)),
                    ("onLoadInit", None),
                ] {
                    let callback = vm.get_member(l, event)?;
                    let mut call_args = vec![target.clone()];
                    call_args.extend(extra.map(Value::Number));
                    vm.call_value(&callback, listener.clone(), &call_args, None)?;
                }
            }
            Ok(Value::Boolean(true))
        }
    }
}

impl Vm {
    /// A rectangle object for bounds `[x0, y0, x1, y1]`, with the fields the Flash player gives.
    pub(crate) fn rectangle(&mut self, bounds: [f64; 4]) -> ObjectId {
        let [x0, y0, x1, y1] = bounds;
        let object = self.new_object();
        for (name, value) in [
            ("xMin", x0),
            ("yMin", y0),
            ("xMax", x1),
            ("yMax", y1),
            ("x", x0),
            ("y", y0),
            ("width", x1 - x0),
            ("height", y1 - y0),
        ] {
            self.define_member(object, name, Value::Number(value), 0);
        }
        object
    }

    /// Duplicate a clip, and name the copy on the clip's parent. Returns the copy.
    pub(crate) fn duplicate_clip(
        &mut self,
        object: ObjectId,
        name: &str,
        depth: i32,
    ) -> Option<ObjectId> {
        let clip = self.clip_of(object)?;
        let parent = self.clip_parent_object(object);
        let copy = self.host.clip_duplicate(clip, name, depth)?;
        let copy = self.clip_object(copy);
        if let Some(parent) = parent {
            self.define_member(parent, name, Value::Object(copy), 0);
        }
        Some(copy)
    }

    pub(crate) fn install_movieclip(&mut self) {
        let object_proto = self.prototype("Object");
        let proto = self.alloc(object_proto, Kind::Ordinary);
        let constructor = self.native(|_, _, _, _| Ok(Value::Undefined), None, "MovieClip");
        self.make_class("MovieClip", constructor, proto);

        for name in [
            "play",
            "stop",
            "nextFrame",
            "prevFrame",
            "gotoAndPlay",
            "gotoAndStop",
        ] {
            self.method_tagged(proto, name, name, timeline);
        }
        for name in RUNTIME_METHODS {
            self.method_tagged(proto, name, name, runtime);
        }

        // MovieClipLoader: loadClip puts the image of an img:// URL into a clip (see `loader`)
        let loader_proto = self.alloc(object_proto, Kind::Ordinary);
        let loader_ctor = self.native(|_, _, _, _| Ok(Value::Undefined), None, "MovieClipLoader");
        self.make_class("MovieClipLoader", loader_ctor, loader_proto);
        for name in ["addListener", "removeListener", "loadClip", "unloadClip"] {
            self.method_tagged(loader_proto, name, name, loader);
        }

        let text_proto = self.alloc(object_proto, Kind::Ordinary);
        let text_ctor = self.native(|_, _, _, _| Ok(Value::Undefined), None, "TextField");
        self.make_class("TextField", text_ctor, text_proto);
    }
}
