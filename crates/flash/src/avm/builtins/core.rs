//! Object, Function, the host functions (trace, fscommand, timers, ExternalInterface) and the input objects.

use super::arg;
use crate::avm::object::{kind_is_function, ObjectId, DONT_ENUM};
use crate::avm::value::Value;
use crate::avm::{Error, Vm};

fn object_construct(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    let first = arg(args, 0);
    if first.is_object() {
        return Ok(first);
    }
    Ok(Value::Object(vm.new_object()))
}

fn register_class_static(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    let Some(constructor) = arg(args, 1).as_object() else {
        return Ok(Value::Boolean(false));
    };
    let name = vm.arg_string(args, 0)?;
    vm.register_class_object(&name, constructor);
    Ok(Value::Boolean(true))
}

/// The function of a value, if it is one.
fn function_of(value: &Value, vm: &Vm) -> Option<ObjectId> {
    value
        .as_object()
        .filter(|&o| kind_is_function(&vm.object(o).kind))
}

/// Add a listener to a broadcaster's `_listeners` array.
fn add_listener(
    vm: &mut Vm,
    this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    let listener = arg(args, 0);
    let Some(this) = this.as_object() else {
        return Ok(Value::Boolean(false));
    };
    let Some(list) = vm.get_member(this, "_listeners")?.as_object() else {
        return Ok(Value::Boolean(false));
    };
    if !listener.is_object() {
        return Ok(Value::Boolean(false));
    }
    let values = vm.array_values(list).unwrap_or_default();
    if values.iter().any(|v| v.as_object() == listener.as_object()) {
        return Ok(Value::Boolean(true));
    }
    vm.array_push(list, listener);
    Ok(Value::Boolean(true))
}

/// Remove a listener from a broadcaster's `_listeners` array.
fn remove_listener(
    vm: &mut Vm,
    this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    let Some(this) = this.as_object() else {
        return Ok(Value::Boolean(false));
    };
    let Some(list) = vm.get_member(this, "_listeners")?.as_object() else {
        return Ok(Value::Boolean(false));
    };
    let target = arg(args, 0).as_object();
    let mut values = vm.array_values(list).unwrap_or_default();
    match values.iter().position(|v| v.as_object() == target) {
        Some(i) => {
            values.remove(i);
            vm.array_set_values(list, values);
            Ok(Value::Boolean(true))
        }
        None => Ok(Value::Boolean(false)),
    }
}

impl Vm {
    /// Give an object the broadcaster methods (addListener / removeListener).
    fn make_broadcaster(&mut self, object: ObjectId) {
        let list = self.new_array(Vec::new());
        self.define_member(object, "_listeners", Value::Object(list), DONT_ENUM);
        self.method(object, "addListener", add_listener);
        self.method(object, "removeListener", remove_listener);
    }

    pub(crate) fn install_object(&mut self) {
        let proto = self.prototype("Object").unwrap_or(self.global);
        let constructor = self.native(object_construct, Some(object_construct), "Object");
        self.make_class("Object", constructor, proto);

        self.method(proto, "hasOwnProperty", |vm, this, args, _| {
            let name = vm.arg_string(args, 0)?;
            Ok(Value::Boolean(
                this.as_object()
                    .is_some_and(|o| vm.has_own_member(o, &name)),
            ))
        });
        self.method(proto, "isPropertyEnumerable", |vm, this, args, _| {
            let name = vm.arg_string(args, 0)?;
            Ok(Value::Boolean(
                this.as_object()
                    .is_some_and(|o| vm.slots(o).iter().any(|s| **s == *name)),
            ))
        });
        self.method(proto, "isPrototypeOf", |vm, this, args, _| {
            let Some(me) = this.as_object() else {
                return Ok(Value::Boolean(false));
            };
            let mut p = arg(args, 0).as_object().and_then(|o| vm.proto_of(o));
            while let Some(x) = p {
                if x == me {
                    return Ok(Value::Boolean(true));
                }
                p = vm.proto_of(x);
            }
            Ok(Value::Boolean(false))
        });
        self.method(proto, "toString", |vm, this, _, _| {
            Ok(match this.as_object() {
                Some(o) => Value::String(vm.native_string(o)?),
                None => Value::from("[object Object]"),
            })
        });
        self.method(proto, "toLocaleString", |vm, this, _, _| {
            Ok(match this.as_object() {
                Some(o) => Value::String(vm.native_string(o)?),
                None => Value::from("[object Object]"),
            })
        });
        self.method(proto, "valueOf", |_, this, _, _| Ok(this));
        self.method(proto, "addProperty", |vm, this, args, _| {
            let Some(o) = this.as_object() else {
                return Ok(Value::Boolean(false));
            };
            let name = vm.arg_string(args, 0)?;
            let getter = function_of(&arg(args, 1), vm);
            let setter = function_of(&arg(args, 2), vm);
            vm.add_property(o, &name, getter, setter);
            Ok(Value::Boolean(true))
        });
        self.method(proto, "watch", |vm, this, args, _| {
            let Some(o) = this.as_object() else {
                return Ok(Value::Boolean(false));
            };
            let name = vm.arg_string(args, 0)?;
            let callback = function_of(&arg(args, 1), vm);
            vm.watch(o, &name, callback, arg(args, 2));
            Ok(Value::Boolean(true))
        });
        self.method(proto, "unwatch", |vm, this, args, _| {
            let name = vm.arg_string(args, 0)?;
            Ok(Value::Boolean(
                this.as_object().is_some_and(|o| vm.unwatch(o, &name)),
            ))
        });
        self.method(proto, "registerClass", |_, _, _, _| {
            Ok(Value::Boolean(false))
        });

        // Object.registerClass(linkageName, constructor)
        self.method_tagged(
            constructor,
            "registerClass",
            "registerClass",
            register_class_static,
        );
    }

    pub(crate) fn install_function(&mut self) {
        let proto = self.prototype("Function").unwrap_or(self.global);
        let constructor = self.native(|_, _, _, _| Ok(Value::Undefined), None, "Function");
        self.make_class("Function", constructor, proto);

        self.method(proto, "call", |vm, this, args, _| {
            let Some(f) = function_of(&this, vm) else {
                return Ok(Value::Undefined);
            };
            let rest = args.get(1..).unwrap_or(&[]);
            vm.call_function(f, arg(args, 0), rest, None)
        });
        self.method(proto, "apply", |vm, this, args, _| {
            let Some(f) = function_of(&this, vm) else {
                return Ok(Value::Undefined);
            };
            let call_args = arg(args, 1)
                .as_object()
                .and_then(|a| vm.array_values(a))
                .unwrap_or_default();
            vm.call_function(f, arg(args, 0), &call_args, None)
        });
        self.method_tagged(proto, "toString", "toString", |_, _, _, _| {
            Ok(Value::from("[type Function]"))
        });
    }

    pub(crate) fn install_input(&mut self) {
        // Key
        let key = self.new_object();
        self.make_broadcaster(key);
        self.define_global("Key", Value::Object(key));
        const KEYS: [(&str, u32); 18] = [
            ("BACKSPACE", 8),
            ("TAB", 9),
            ("ENTER", 13),
            ("SHIFT", 16),
            ("CONTROL", 17),
            ("CAPSLOCK", 20),
            ("ESCAPE", 27),
            ("SPACE", 32),
            ("PGUP", 33),
            ("PGDN", 34),
            ("END", 35),
            ("HOME", 36),
            ("LEFT", 37),
            ("UP", 38),
            ("RIGHT", 39),
            ("DOWN", 40),
            ("INSERT", 45),
            ("DELETEKEY", 46),
        ];
        for (name, code) in KEYS {
            self.define_member(key, name, Value::from(code), DONT_ENUM);
        }
        self.method(key, "isDown", |vm, _, args, _| {
            let code = vm.to_uint32(&arg(args, 0))?;
            Ok(Value::Boolean(vm.is_key_down(code)))
        });
        self.method(key, "getCode", |vm, _, _, _| {
            Ok(Value::from(vm.last_key().0))
        });
        self.method(key, "getAscii", |vm, _, _, _| {
            Ok(Value::from(vm.last_key().1))
        });

        // Mouse
        let mouse = self.new_object();
        self.make_broadcaster(mouse);
        self.define_global("Mouse", Value::Object(mouse));
        // The buttons, as the menus compare them with the button argument of Mouse events
        for (name, button) in [("LEFT", 1), ("RIGHT", 2), ("MIDDLE", 3)] {
            self.define_member(mouse, name, Value::from(button), DONT_ENUM);
        }
        self.method(mouse, "show", |_, _, _, _| Ok(Value::from(0)));
        self.method(mouse, "hide", |_, _, _, _| Ok(Value::from(0)));
        // Scaleform's: the topmost clip under the mouse, or null
        self.method(mouse, "getTopMostEntity", |vm, _, _, _| {
            Ok(vm.mouse_target().map_or(Value::Null, Value::Object))
        });
        // Cursors are not drawn by the game's window
        self.method(mouse, "setCursorType", |_, _, _, _| Ok(Value::Undefined));
        self.method(mouse, "forceCursorUpdate", |_, _, _, _| {
            Ok(Value::Undefined)
        });

        // Selection
        let selection = self.new_object();
        self.make_broadcaster(selection);
        self.define_global("Selection", Value::Object(selection));
        self.method(selection, "getFocus", |vm, _, _, _| {
            Ok(match vm.focus() {
                Some(o) => match vm.clip_of(o) {
                    Some(clip) => Value::from(vm.clip_target_path(clip).as_str()),
                    None => Value::Object(o),
                },
                None => Value::Null,
            })
        });
        self.method(selection, "setFocus", |vm, _, args, _| {
            let target = args.first().and_then(|v| v.as_object());
            vm.set_focus(target)?;
            Ok(Value::Boolean(true))
        });

        // Stage
        let stage = self.stage;
        self.make_broadcaster(stage);
        self.define_member(stage, "scaleMode", Value::from("noScale"), 0);
        self.define_member(stage, "align", Value::from("TL"), 0);
        self.define_global("Stage", Value::Object(stage));
    }

    pub(crate) fn install_host(&mut self) {
        let global = self.global;

        self.method(global, "fscommand", |vm, _, args, _| {
            let command = vm.arg_string(args, 0)?;
            let argument = vm.arg_string(args, 1)?;
            Ok(vm.fs_command(&command, &argument))
        });
        self.method(global, "trace", |vm, _, args, _| {
            let message = vm.arg_string(args, 0)?;
            vm.host.trace(&message);
            Ok(Value::Undefined)
        });
        self.method(global, "eval", |vm, _, args, _| {
            let name = vm.arg_string(args, 0)?;
            vm.get_variable(&name)
        });
        self.method_tagged(global, "setInterval", "setInterval", |vm, _, args, _| {
            set_timer(vm, args, true)
        });
        self.method_tagged(global, "setTimeout", "setTimeout", |vm, _, args, _| {
            set_timer(vm, args, false)
        });
        self.method_tagged(
            global,
            "clearInterval",
            "clearInterval",
            |vm, _, args, _| clear_timer(vm, args),
        );
        self.method_tagged(global, "clearTimeout", "clearTimeout", |vm, _, args, _| {
            clear_timer(vm, args)
        });

        // ASSetPropFlags(object, propertyNames (null for all), setTrue, setFalse)
        self.method(global, "ASSetPropFlags", |vm, _, args, _| {
            let Some(o) = arg(args, 0).as_object() else {
                return Ok(Value::Undefined);
            };
            let set = vm.to_uint32(&arg(args, 2))? as u8;
            let clear = vm.to_uint32(&arg(args, 3))? as u8;
            let names = arg(args, 1);

            if names.is_nullish() {
                vm.set_all_flags(o, set, clear);
            } else if names.is_string() {
                let list = vm.to_string(&names)?;
                for name in list.split(',') {
                    vm.set_flags(o, name, set, clear);
                }
            } else if let Some(array) = names.as_object() {
                for name in vm.array_values(array).unwrap_or_default() {
                    let name = vm.to_string(&name)?;
                    vm.set_flags(o, &name, set, clear);
                }
            }
            Ok(Value::Undefined)
        });

        // flash.external.ExternalInterface.call(name, args...)
        let external = self.new_object();
        let interface = self.new_object();
        self.method(interface, "call", |vm, _, args, _| {
            let name = vm.arg_string(args, 0)?;
            let call_args: Vec<_> = args
                .get(1..)
                .unwrap_or(&[])
                .iter()
                .map(|v| vm.host_value(v))
                .collect();
            if vm.tracing() {
                let shown: Vec<String> = args.iter().skip(1).map(|a| vm.trace_value(a)).collect();
                vm.trace_line(&format!(
                    "ExternalInterface.call {name} [{}]",
                    shown.join(", ")
                ));
            }
            let result = vm.host.external_call(&name, &call_args);
            for (path, items) in vm.host.take_root_arrays() {
                let items = items.into_iter().map(|v| vm.from_host(v)).collect();
                let array = vm.new_array(items);
                let variable = path.strip_prefix("_root.").unwrap_or(&path);
                vm.set_variable(variable, Value::Object(array))?;
            }
            Ok(vm.from_host(result))
        });
        self.define_member(interface, "available", Value::Boolean(true), 0);
        self.define_member(external, "ExternalInterface", Value::Object(interface), 0);

        // Don't replace a "flash" object another part already started
        let flash = match self
            .get_member(global, "flash")
            .unwrap_or_default()
            .as_object()
        {
            Some(flash) => flash,
            None => {
                let flash = self.new_object();
                self.define_member(global, "flash", Value::Object(flash), DONT_ENUM);
                flash
            }
        };
        self.define_member(flash, "external", Value::Object(external), 0);

        // Scaleform extensions the GUI checks for
        self.define_member(global, "gfxExtensions", Value::Boolean(true), 0);
    }
}

/// setInterval(function, ms, args...) and the object/method form, and setTimeout().
fn set_timer(vm: &mut Vm, args: &[Value], repeat: bool) -> Result<Value, Error> {
    Ok(match vm.make_interval(args, repeat)? {
        Some(id) => Value::from(id),
        None => Value::Undefined,
    })
}

fn clear_timer(vm: &mut Vm, args: &[Value]) -> Result<Value, Error> {
    if !args.is_empty() {
        let id = vm.to_uint32(&args[0])?;
        vm.clear_interval(id);
    }
    Ok(Value::Undefined)
}
