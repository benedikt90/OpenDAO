//! The built-in ActionScript classes and global functions.

mod array;
mod clip;
mod core;
mod geom;
mod number;
mod string;

use std::rc::Rc;

use super::function::{Function, NativeFn, NativeFunction};
use super::object::{Kind, ObjectId, DONT_ENUM};
use super::value::Value;
use super::{Error, Vm};

/// The argument at this index, or undefined.
pub(crate) fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or_default()
}

impl Vm {
    pub(crate) fn install_builtins(&mut self) {
        self.install_object();
        self.install_function();
        self.install_global_functions();
        self.install_array();
        self.install_string();
        self.install_number();
        self.install_math();
        self.install_input();
        self.install_movieclip();
        self.install_misc();
        self.install_host();
    }

    /// A native function object.
    pub(crate) fn native(
        &mut self,
        call: NativeFn,
        construct: Option<NativeFn>,
        tag: &'static str,
    ) -> ObjectId {
        self.alloc_function(Function::Native(NativeFunction {
            call,
            construct,
            tag,
        }))
    }

    /// Define a native method, tagged with its own name.
    pub(crate) fn method(&mut self, object: ObjectId, name: &'static str, call: NativeFn) {
        self.method_tagged(object, name, name, call);
    }

    /// Define a native method whose tag differs from its name (several methods share one function).
    pub(crate) fn method_tagged(
        &mut self,
        object: ObjectId,
        name: &str,
        tag: &'static str,
        call: NativeFn,
    ) {
        let function = self.native(call, None, tag);
        self.define_member(object, name, Value::Object(function), DONT_ENUM);
    }

    /// Register a built-in class: its constructor, and its prototype (for lookups by name).
    pub(crate) fn make_class(&mut self, name: &str, constructor: ObjectId, prototype: ObjectId) {
        self.define_member(
            prototype,
            "constructor",
            Value::Object(constructor),
            DONT_ENUM,
        );
        self.define_member(
            constructor,
            "prototype",
            Value::Object(prototype),
            DONT_ENUM,
        );
        self.prototypes.insert(name.to_string(), prototype);
        let global = self.global;
        self.define_member(global, name, Value::Object(constructor), DONT_ENUM);
    }

    /// A new object with the named built-in prototype.
    pub(crate) fn new_named(&mut self, class: &str) -> ObjectId {
        let proto = self.prototype(class);
        self.alloc(proto, Kind::Ordinary)
    }

    /// Define a global, not enumerable.
    pub(crate) fn define_global(&mut self, name: &str, value: Value) {
        let global = self.global;
        self.define_member(global, name, value, DONT_ENUM);
    }

    /// Define a read-only, not enumerable, not deletable constant.
    pub(crate) fn define_constant(&mut self, object: ObjectId, name: &str, value: f64) {
        self.define_member(
            object,
            name,
            Value::Number(value),
            DONT_ENUM | super::object::DONT_DELETE | super::object::READ_ONLY,
        );
    }

    /// Convert an argument to a string.
    pub(crate) fn arg_string(&mut self, args: &[Value], i: usize) -> Result<Rc<str>, Error> {
        let value = arg(args, i);
        self.to_string(&value)
    }

    /// Convert an argument to a number.
    pub(crate) fn arg_number(&mut self, args: &[Value], i: usize) -> Result<f64, Error> {
        let value = arg(args, i);
        self.to_number(&value)
    }
}
