//! Functions: native ones implemented in Rust, and ones defined in AVM1 bytecode.

use std::rc::Rc;

use super::object::{kind_is_function, Kind, ObjectId, DONT_ENUM};
use super::value::Value;
use super::{Error, Vm};

/// The signature of a native function: the VM, `this`, the arguments, and the tag it was defined with.
///
/// The tag lets one Rust function serve several ActionScript methods (e.g. `play`/`stop`).
pub type NativeFn = fn(&mut Vm, Value, &[Value], &'static str) -> Result<Value, Error>;

/// A native function. `construct` is used for `new F()`; without it, `new` creates a plain object.
#[derive(Clone)]
pub struct NativeFunction {
    pub call: NativeFn,
    pub construct: Option<NativeFn>,
    pub tag: &'static str,
}

/// A range of bytecode, shared between a block of actions and the functions defined in it.
#[derive(Clone, Debug)]
pub struct Code {
    pub bytes: Rc<[u8]>,
    pub start: usize,
    pub length: usize,
}

/// The constant pool of a block of actions.
pub type Constants = Rc<[Rc<str>]>;

/// A parameter of a bytecode function. `register` is 0 if it is stored in the activation object.
#[derive(Clone, Debug)]
pub struct Param {
    pub name: Rc<str>,
    pub register: u8,
}

/// DefineFunction2 flags.
pub mod flags {
    pub const PRELOAD_THIS: u16 = 0x0001;
    #[allow(dead_code)]
    pub const SUPPRESS_THIS: u16 = 0x0002;
    pub const PRELOAD_ARGUMENTS: u16 = 0x0004;
    pub const SUPPRESS_ARGS: u16 = 0x0008;
    pub const PRELOAD_SUPER: u16 = 0x0010;
    pub const SUPPRESS_SUPER: u16 = 0x0020;
    pub const PRELOAD_ROOT: u16 = 0x0040;
    pub const PRELOAD_PARENT: u16 = 0x0080;
    pub const PRELOAD_GLOBAL: u16 = 0x0100;
}

/// A function defined in AVM1 bytecode (DefineFunction / DefineFunction2).
#[derive(Clone)]
pub struct ScriptFunction {
    pub name: Rc<str>,
    pub code: Code,
    pub constants: Option<Constants>,
    pub params: Vec<Param>,
    pub is_function2: bool,
    pub num_registers: u8,
    pub flags: u16,
    /// The scope chain at the point of definition.
    pub scope: Vec<ObjectId>,
    /// The timeline the function was defined in (falls back to the root).
    pub target: Option<ObjectId>,
}

/// The payload of a function object.
#[derive(Clone)]
pub enum Function {
    Native(NativeFunction),
    Script(ScriptFunction),
}

impl Vm {
    /// Call a function object. Returns undefined if `func` is not a function.
    ///
    /// `base` is the prototype the function was found on, which `super` refers to.
    pub fn call_function(
        &mut self,
        func: ObjectId,
        this: Value,
        args: &[Value],
        base: Option<ObjectId>,
    ) -> Result<Value, Error> {
        let function = match &self.heap.get(func).kind {
            Kind::Function(f) => Rc::clone(f),
            _ => return Ok(Value::Undefined),
        };

        match &*function {
            Function::Native(native) => (native.call)(self, this, args, native.tag),
            Function::Script(script) => {
                if self.tracing() {
                    let name = if script.name.is_empty() {
                        "<anonymous>"
                    } else {
                        &script.name
                    };
                    self.trace_call("enter", name, &this, args);
                }
                self.call_script(func, script, this, args, base)
            }
        }
    }

    /// `new constructor(args...)`.
    pub fn construct(&mut self, constructor: ObjectId, args: &[Value]) -> Result<Value, Error> {
        let function = match &self.heap.get(constructor).kind {
            Kind::Function(f) => Rc::clone(f),
            _ => return Ok(Value::Undefined),
        };

        if let Function::Native(native) = &*function {
            if let Some(construct) = native.construct {
                return construct(self, Value::Undefined, args, native.tag);
            }
        }

        let prototype = self.get_member(constructor, "prototype")?.as_object();
        let object = self.alloc(prototype, Kind::Ordinary);
        self.define_member(
            object,
            "__constructor__",
            Value::Object(constructor),
            DONT_ENUM,
        );
        self.define_member(object, "constructor", Value::Object(constructor), DONT_ENUM);
        self.call_function(constructor, Value::Object(object), args, prototype)?;
        Ok(Value::Object(object))
    }

    /// Call the value if it is a function (or a `super` reference), else return undefined.
    pub(crate) fn call_value(
        &mut self,
        callee: &Value,
        this: Value,
        args: &[Value],
        base: Option<ObjectId>,
    ) -> Result<Value, Error> {
        let Some(object) = callee.as_object() else {
            return Ok(Value::Undefined);
        };

        if let Kind::Super { .. } = self.heap.get(object).kind {
            return self.super_call_constructor(object, args);
        }

        if kind_is_function(&self.heap.get(object).kind) {
            return self.call_function(object, this, args, base);
        }

        Ok(Value::Undefined)
    }

    /// `new callee(args...)`, or undefined if the callee is not a function.
    pub(crate) fn construct_value(
        &mut self,
        callee: &Value,
        args: &[Value],
    ) -> Result<Value, Error> {
        match callee.as_object() {
            Some(o) if kind_is_function(&self.heap.get(o).kind) => self.construct(o, args),
            _ => Ok(Value::Undefined),
        }
    }

    /// super(...): call the superclass constructor on `this`.
    pub(crate) fn super_call_constructor(
        &mut self,
        super_object: ObjectId,
        args: &[Value],
    ) -> Result<Value, Error> {
        let (this, base) = match &self.heap.get(super_object).kind {
            Kind::Super { this, base } => (this.clone(), *base),
            _ => return Ok(Value::Undefined),
        };
        let Some(base) = base else {
            return Ok(Value::Undefined);
        };

        let constructor = match self.get_member(base, "__constructor__")?.as_object() {
            Some(c) if kind_is_function(&self.heap.get(c).kind) => c,
            _ => return Ok(Value::Undefined),
        };
        let base_proto = self.proto_of(base);
        self.call_function(constructor, this, args, base_proto)
    }

    /// super.method(...).
    pub(crate) fn super_call_method(
        &mut self,
        super_object: ObjectId,
        method: &str,
        args: &[Value],
    ) -> Result<Value, Error> {
        let (this, base) = match &self.heap.get(super_object).kind {
            Kind::Super { this, base } => (this.clone(), *base),
            _ => return Ok(Value::Undefined),
        };
        let Some(proto) = base.and_then(|b| self.proto_of(b)) else {
            return Ok(Value::Undefined);
        };

        let owner = self.find_owner(proto, method);
        match self.get_member(proto, method)?.as_object() {
            Some(f) if kind_is_function(&self.heap.get(f).kind) => {
                self.call_function(f, this, args, owner)
            }
            _ => Ok(Value::Undefined),
        }
    }

    /// Create the `prototype` object of a function on first use.
    pub(crate) fn create_function_prototype(&mut self, function: ObjectId) -> ObjectId {
        let object_proto = self.prototype("Object");
        let prototype = self.alloc(object_proto, Kind::Ordinary);
        self.define_member(prototype, "constructor", Value::Object(function), DONT_ENUM);
        self.define_member(function, "prototype", Value::Object(prototype), DONT_ENUM);
        prototype
    }

    /// Allocate a function object with the Function prototype.
    pub(crate) fn alloc_function(&mut self, function: Function) -> ObjectId {
        let proto = self.prototype("Function");
        self.alloc(proto, Kind::Function(Rc::new(function)))
    }

    /// Is this object a function?
    pub(crate) fn is_function(&self, id: ObjectId) -> bool {
        kind_is_function(&self.object(id).kind)
    }
}
