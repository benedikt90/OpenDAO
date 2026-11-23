//! The AVM1 bytecode interpreter: the execution loop and the actions.

use std::rc::Rc;

use super::function::{Code, Constants, Function, Param, ScriptFunction};
use super::host::{ClipId, HostValue};
use super::object::{kind_is_function, Kind, ObjectId, DONT_ENUM};
use super::value::{string_to_number, Value};
use super::{Error, Vm};

/// Action opcodes.
pub mod op {
    pub const END: u8 = 0x00;
    pub const NEXT_FRAME: u8 = 0x04;
    pub const PREVIOUS_FRAME: u8 = 0x05;
    pub const PLAY: u8 = 0x06;
    pub const STOP: u8 = 0x07;
    pub const TOGGLE_QUALITY: u8 = 0x08;
    pub const STOP_SOUNDS: u8 = 0x09;
    pub const ADD: u8 = 0x0A;
    pub const SUBTRACT: u8 = 0x0B;
    pub const MULTIPLY: u8 = 0x0C;
    pub const DIVIDE: u8 = 0x0D;
    pub const EQUALS: u8 = 0x0E;
    pub const LESS: u8 = 0x0F;
    pub const AND: u8 = 0x10;
    pub const OR: u8 = 0x11;
    pub const NOT: u8 = 0x12;
    pub const STRING_EQUALS: u8 = 0x13;
    pub const STRING_LENGTH: u8 = 0x14;
    pub const STRING_EXTRACT: u8 = 0x15;
    pub const POP: u8 = 0x17;
    pub const TO_INTEGER: u8 = 0x18;
    pub const GET_VARIABLE: u8 = 0x1C;
    pub const SET_VARIABLE: u8 = 0x1D;
    pub const SET_TARGET2: u8 = 0x20;
    pub const STRING_ADD: u8 = 0x21;
    pub const GET_PROPERTY: u8 = 0x22;
    pub const SET_PROPERTY: u8 = 0x23;
    pub const CLONE_SPRITE: u8 = 0x24;
    pub const REMOVE_SPRITE: u8 = 0x25;
    pub const TRACE: u8 = 0x26;
    pub const START_DRAG: u8 = 0x27;
    pub const END_DRAG: u8 = 0x28;
    pub const STRING_LESS: u8 = 0x29;
    pub const THROW: u8 = 0x2A;
    pub const CAST_OP: u8 = 0x2B;
    pub const IMPLEMENTS_OP: u8 = 0x2C;
    pub const RANDOM_NUMBER: u8 = 0x30;
    pub const MB_STRING_LENGTH: u8 = 0x31;
    pub const CHAR_TO_ASCII: u8 = 0x32;
    pub const ASCII_TO_CHAR: u8 = 0x33;
    pub const GET_TIME: u8 = 0x34;
    pub const MB_STRING_EXTRACT: u8 = 0x35;
    pub const MB_CHAR_TO_ASCII: u8 = 0x36;
    pub const MB_ASCII_TO_CHAR: u8 = 0x37;
    pub const DELETE: u8 = 0x3A;
    pub const DELETE2: u8 = 0x3B;
    pub const DEFINE_LOCAL: u8 = 0x3C;
    pub const CALL_FUNCTION: u8 = 0x3D;
    pub const RETURN: u8 = 0x3E;
    pub const MODULO: u8 = 0x3F;
    pub const NEW_OBJECT: u8 = 0x40;
    pub const DEFINE_LOCAL2: u8 = 0x41;
    pub const INIT_ARRAY: u8 = 0x42;
    pub const INIT_OBJECT: u8 = 0x43;
    pub const TYPE_OF: u8 = 0x44;
    pub const TARGET_PATH: u8 = 0x45;
    pub const ENUMERATE: u8 = 0x46;
    pub const ADD2: u8 = 0x47;
    pub const LESS2: u8 = 0x48;
    pub const EQUALS2: u8 = 0x49;
    pub const TO_NUMBER: u8 = 0x4A;
    pub const TO_STRING: u8 = 0x4B;
    pub const PUSH_DUPLICATE: u8 = 0x4C;
    pub const STACK_SWAP: u8 = 0x4D;
    pub const GET_MEMBER: u8 = 0x4E;
    pub const SET_MEMBER: u8 = 0x4F;
    pub const INCREMENT: u8 = 0x50;
    pub const DECREMENT: u8 = 0x51;
    pub const CALL_METHOD: u8 = 0x52;
    pub const NEW_METHOD: u8 = 0x53;
    pub const INSTANCE_OF: u8 = 0x54;
    pub const ENUMERATE2: u8 = 0x55;
    pub const BIT_AND: u8 = 0x60;
    pub const BIT_OR: u8 = 0x61;
    pub const BIT_XOR: u8 = 0x62;
    pub const BIT_LSHIFT: u8 = 0x63;
    pub const BIT_RSHIFT: u8 = 0x64;
    pub const BIT_URSHIFT: u8 = 0x65;
    pub const STRICT_EQUALS: u8 = 0x66;
    pub const GREATER: u8 = 0x67;
    pub const STRING_GREATER: u8 = 0x68;
    pub const EXTENDS: u8 = 0x69;
    pub const GOTO_FRAME: u8 = 0x81;
    pub const GET_URL: u8 = 0x83;
    pub const STORE_REGISTER: u8 = 0x87;
    pub const CONSTANT_POOL: u8 = 0x88;
    pub const WAIT_FOR_FRAME: u8 = 0x8A;
    pub const SET_TARGET: u8 = 0x8B;
    pub const GO_TO_LABEL: u8 = 0x8C;
    pub const WAIT_FOR_FRAME2: u8 = 0x8D;
    pub const DEFINE_FUNCTION2: u8 = 0x8E;
    pub const TRY: u8 = 0x8F;
    pub const WITH: u8 = 0x94;
    pub const PUSH: u8 = 0x96;
    pub const JUMP: u8 = 0x99;
    pub const GET_URL2: u8 = 0x9A;
    pub const DEFINE_FUNCTION: u8 = 0x9B;
    pub const IF: u8 = 0x9D;
    pub const CALL: u8 = 0x9E;
    pub const GOTO_FRAME2: u8 = 0x9F;
}

/// The names of the properties GetProperty / SetProperty address by index.
const PROPERTY_NAMES: [&str; 22] = [
    "_x",
    "_y",
    "_xscale",
    "_yscale",
    "_currentframe",
    "_totalframes",
    "_alpha",
    "_visible",
    "_width",
    "_height",
    "_rotation",
    "_target",
    "_framesloaded",
    "_name",
    "_droptarget",
    "_url",
    "_highquality",
    "_focusrect",
    "_soundbuftime",
    "_quality",
    "_xmouse",
    "_ymouse",
];

/// Calls nested deeper than this return undefined.
pub const MAX_CALL_DEPTH: u32 = 256;

/// A block of AVM1 bytecode, as found in a DoAction tag or built by hand.
#[derive(Clone, Debug)]
pub struct Bytecode {
    bytes: Rc<[u8]>,
}

impl Bytecode {
    pub fn new(bytes: impl Into<Rc<[u8]>>) -> Bytecode {
        Bytecode {
            bytes: bytes.into(),
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// The state of one execution: a script block, or one call of a function.
pub(crate) struct Frame {
    pub code: Code,
    pub pos: usize,
    pub constants: Option<Constants>,
    pub registers: Vec<Value>,
    /// The scope chain: [_global, timeline, (activations / with objects)...].
    pub scope: Vec<ObjectId>,
    /// The local scope of a function call, for DefineLocal. None in timeline code.
    pub activation: Option<ObjectId>,
    pub this: Value,
    /// The current target for timeline actions (a movie clip object).
    pub target: Option<ObjectId>,
    pub original_target: Option<ObjectId>,
    pub stack: Vec<Value>,
    pub returned: bool,
    pub return_value: Value,
}

impl Frame {
    pub fn new(code: Code, constants: Option<Constants>) -> Frame {
        Frame {
            pos: code.start,
            code,
            constants,
            registers: vec![Value::Undefined; 4],
            scope: Vec::new(),
            activation: None,
            this: Value::Undefined,
            target: None,
            original_target: None,
            stack: Vec::new(),
            returned: false,
            return_value: Value::Undefined,
        }
    }

    pub fn push(&mut self, value: Value) {
        self.stack.push(value);
    }

    /// Pop a value. Popping an empty stack gives undefined.
    pub fn pop(&mut self) -> Value {
        self.stack.pop().unwrap_or_default()
    }

    fn read_u8(&self, p: &mut usize) -> Result<u8, Error> {
        let byte = *self
            .code
            .bytes
            .get(*p)
            .ok_or(Error::Malformed("read past the end of the code"))?;
        *p += 1;
        Ok(byte)
    }

    fn read_u16(&self, p: &mut usize) -> Result<u16, Error> {
        let a = u16::from(self.read_u8(p)?);
        let b = u16::from(self.read_u8(p)?);
        Ok(a | (b << 8))
    }

    fn read_u32(&self, p: &mut usize) -> Result<u32, Error> {
        let a = u32::from(self.read_u16(p)?);
        let b = u32::from(self.read_u16(p)?);
        Ok(a | (b << 16))
    }

    fn read_string(&self, p: &mut usize) -> Result<Rc<str>, Error> {
        let start = *p;
        while self.read_u8(p)? != 0 {}
        Ok(Rc::from(
            String::from_utf8_lossy(&self.code.bytes[start..*p - 1]).as_ref(),
        ))
    }

    /// The constant with this index, or the empty string if there is none.
    fn constant(&self, index: usize) -> Value {
        match &self.constants {
            Some(pool) if index < pool.len() => Value::String(Rc::clone(&pool[index])),
            _ => Value::from(""),
        }
    }
}

/// Code-point based substring, for StringExtract and friends.
fn extract(s: &str, index: i32, count: i32) -> String {
    let start = if index < 1 { 0 } else { (index - 1) as usize };
    let count = if count < 0 {
        usize::MAX
    } else {
        count as usize
    };
    s.chars().skip(start).take(count).collect()
}

impl Vm {
    /// Run a block of bytecode on the root timeline.
    pub fn run(&mut self, code: &Bytecode) -> Result<(), Error> {
        let root = self.root;
        self.run_on(code, root)
    }

    /// Run a block of bytecode with this object as the timeline. Uncaught exceptions are returned.
    pub fn run_on(&mut self, code: &Bytecode, target: ObjectId) -> Result<(), Error> {
        let mut f = Frame::new(
            Code {
                bytes: Rc::clone(&code.bytes),
                start: 0,
                length: code.bytes.len(),
            },
            None,
        );
        f.scope = vec![self.global, target];
        f.target = self.clip_of(target).map(|_| target);
        f.original_target = f.target;
        f.this = Value::Object(target);

        let (start, end) = (f.code.start, f.code.start + f.code.length);
        self.active += 1;
        let result = self.execute(&mut f, start, end);
        self.active -= 1;
        result
    }

    /// Run the actions of a frame of a clip (callFrame()).
    pub(crate) fn run_frame_actions(
        &mut self,
        clip: ClipId,
        frame: &HostValue,
    ) -> Result<(), Error> {
        if let Some(bytes) = self.host.clip_frame_actions(clip, frame) {
            let object = self.clip_object(clip);
            self.run_on(&Bytecode { bytes }, object)?;
        }
        Ok(())
    }

    /// Run the bytecode in [start, end) of the frame.
    pub(crate) fn execute(&mut self, f: &mut Frame, start: usize, end: usize) -> Result<(), Error> {
        f.pos = start;

        while f.pos >= start && f.pos < end && !f.returned {
            let mut p = f.pos;

            // The frame's budget: a loop or a re-entrant call chain that never ends is cut here
            self.steps += 1;
            if self.steps > self.step_limit {
                return Err(Error::Budget);
            }

            let opcode = f.read_u8(&mut p)?;
            if opcode == op::END {
                f.pos = end;
                break;
            }

            let length = if opcode >= 0x80 {
                usize::from(f.read_u16(&mut p)?)
            } else {
                0
            };
            let action_end = p + length;

            // Position of the next action; jumps and blocks change it
            f.pos = action_end;

            self.action(f, opcode, &mut p, action_end)?;
        }

        Ok(())
    }

    fn action(
        &mut self,
        f: &mut Frame,
        opcode: u8,
        p: &mut usize,
        action_end: usize,
    ) -> Result<(), Error> {
        match opcode {
            op::NEXT_FRAME => {
                if let Some(clip) = self.target_clip(f) {
                    self.host.clip_next_frame(clip);
                }
            }
            op::PREVIOUS_FRAME => {
                if let Some(clip) = self.target_clip(f) {
                    self.host.clip_prev_frame(clip);
                }
            }
            op::PLAY => {
                if let Some(clip) = self.target_clip(f) {
                    self.host.clip_play(clip);
                }
            }
            op::STOP => {
                if let Some(clip) = self.target_clip(f) {
                    self.host.clip_stop(clip);
                }
                self.stop_flag = true;
            }
            op::TOGGLE_QUALITY | op::STOP_SOUNDS => {}

            op::ADD | op::SUBTRACT | op::MULTIPLY | op::DIVIDE | op::MODULO => {
                let a = self.pop_number(f)?;
                let b = self.pop_number(f)?;
                let result = match opcode {
                    op::ADD => b + a,
                    op::SUBTRACT => b - a,
                    op::MULTIPLY => b * a,
                    op::DIVIDE => b / a,
                    _ => b % a,
                };
                f.push(Value::Number(result));
            }

            op::EQUALS => {
                let a = self.pop_number(f)?;
                let b = self.pop_number(f)?;
                f.push(Value::Boolean(b == a));
            }
            op::LESS => {
                let a = self.pop_number(f)?;
                let b = self.pop_number(f)?;
                f.push(Value::Boolean(b < a));
            }
            op::AND | op::OR => {
                let a = f.pop().to_boolean();
                let b = f.pop().to_boolean();
                f.push(Value::Boolean(if opcode == op::AND {
                    b && a
                } else {
                    b || a
                }));
            }
            op::NOT => {
                let v = f.pop().to_boolean();
                f.push(Value::Boolean(!v));
            }

            op::STRING_EQUALS => {
                let a = self.pop_string(f)?;
                let b = self.pop_string(f)?;
                f.push(Value::Boolean(b == a));
            }
            op::STRING_LENGTH | op::MB_STRING_LENGTH => {
                let s = self.pop_string(f)?;
                f.push(Value::from(s.chars().count()));
            }
            op::STRING_EXTRACT | op::MB_STRING_EXTRACT => {
                let count = self.pop_int32(f)?;
                let index = self.pop_int32(f)?;
                let s = self.pop_string(f)?;
                f.push(Value::from(extract(&s, index, count)));
            }

            op::POP => {
                f.pop();
            }
            op::TO_INTEGER => {
                let n = self.pop_number(f)?;
                f.push(Value::Number(if n.is_nan() { 0.0 } else { n.trunc() }));
            }

            op::GET_VARIABLE => {
                let name = self.pop_string(f)?;
                let value = self.frame_get_variable(f, &name)?;
                f.push(value);
            }
            op::SET_VARIABLE => {
                let value = f.pop();
                let name = self.pop_string(f)?;
                self.frame_set_variable(f, &name, value)?;
            }

            op::SET_TARGET2 => {
                let target = f.pop();
                f.target = match &target {
                    Value::String(s) if s.is_empty() => f.original_target,
                    Value::String(s) => {
                        let start = f.original_target.map_or(Value::Null, Value::Object);
                        let resolved = self.resolve_path(f, start, s)?;
                        self.to_clip(&resolved)
                    }
                    other => self.to_clip(other),
                };
            }

            op::STRING_ADD => {
                let a = self.pop_string(f)?;
                let b = self.pop_string(f)?;
                f.push(Value::from(format!("{}{}", b, a)));
            }

            op::GET_PROPERTY => {
                let index = self.pop_uint32(f)?;
                let target = f.pop();
                let object = self.property_target(f, &target)?;
                let value = match (object, PROPERTY_NAMES.get(index as usize)) {
                    (Some(o), Some(name)) => self.get_member(o, name)?,
                    _ => Value::Undefined,
                };
                f.push(value);
            }
            op::SET_PROPERTY => {
                let value = f.pop();
                let index = self.pop_uint32(f)?;
                let target = f.pop();
                let object = self.property_target(f, &target)?;
                if let (Some(o), Some(name)) = (object, PROPERTY_NAMES.get(index as usize)) {
                    self.set_member(o, name, value)?;
                }
            }

            op::CLONE_SPRITE => {
                let depth = self.pop_int32(f)?;
                let name = self.pop_string(f)?;
                let source = f.pop();
                let clip = self.clip_from_source(f, &source)?;
                if let Some(clip) = clip {
                    self.duplicate_clip(clip, &name, depth.wrapping_sub(16384));
                }
            }
            op::REMOVE_SPRITE => {
                let source = f.pop();
                if let Some(clip) = self.clip_from_source(f, &source)? {
                    if let Some(id) = self.clip_of(clip) {
                        self.host.clip_remove(id);
                    }
                }
            }

            op::TRACE => {
                let message = self.pop_string(f)?;
                self.host.trace(&message);
            }

            op::START_DRAG => {
                f.pop();
                f.pop();
                if f.pop().to_boolean() {
                    for _ in 0..4 {
                        f.pop();
                    }
                }
            }
            op::END_DRAG => {}

            op::STRING_LESS | op::STRING_GREATER => {
                let a = self.pop_string(f)?;
                let b = self.pop_string(f)?;
                let result = if opcode == op::STRING_LESS {
                    b < a
                } else {
                    b > a
                };
                f.push(Value::Boolean(result));
            }

            op::THROW => {
                return Err(Error::Thrown(f.pop()));
            }

            op::CAST_OP => {
                let object = f.pop();
                let constructor = f.pop().as_object();
                let is_instance = match object.as_object() {
                    Some(o) => self.is_instance_of(o, constructor)?,
                    None => false,
                };
                f.push(if is_instance { object } else { Value::Null });
            }

            op::IMPLEMENTS_OP => {
                let constructor = f.pop().as_object();
                let interfaces = self.pop_arguments(f)?;

                let prototype = match constructor {
                    Some(c) => self.get_member(c, "prototype")?.as_object(),
                    None => None,
                };
                if let Some(prototype) = prototype {
                    let list = self.new_array(interfaces);
                    self.define_member(prototype, "__interfaces__", Value::Object(list), DONT_ENUM);
                }
            }

            op::RANDOM_NUMBER => {
                let max = self.pop_int32(f)?;
                let value = if max <= 0 {
                    0
                } else {
                    self.random() % (max as u32)
                };
                f.push(Value::from(value));
            }

            op::CHAR_TO_ASCII | op::MB_CHAR_TO_ASCII => {
                let s = self.pop_string(f)?;
                let code = s.chars().next().map_or(0, |c| c as u32);
                f.push(Value::from(code));
            }
            op::ASCII_TO_CHAR | op::MB_ASCII_TO_CHAR => {
                let code = self.pop_uint32(f)?;
                let c = char::from_u32(code).unwrap_or('\u{FFFD}');
                f.push(Value::from(c.to_string()));
            }
            op::GET_TIME => {
                let time = self.time();
                f.push(Value::from(time));
            }

            op::DELETE => {
                let name = self.pop_string(f)?;
                let object = f.pop().as_object();
                let deleted = object.is_some_and(|o| self.delete_member(o, &name));
                f.push(Value::Boolean(deleted));
            }
            op::DELETE2 => {
                let name = self.pop_string(f)?;
                let mut deleted = false;
                for i in (0..f.scope.len()).rev() {
                    let scope = f.scope[i];
                    if self.has_own_member(scope, &name) {
                        deleted = self.delete_member(scope, &name);
                        break;
                    }
                }
                f.push(Value::Boolean(deleted));
            }

            op::DEFINE_LOCAL => {
                let value = f.pop();
                let name = self.pop_string(f)?;
                self.define_local(f, &name, value)?;
            }
            op::CALL_FUNCTION => {
                let name = self.pop_string(f)?;
                let args = self.pop_arguments(f)?;
                let callee = self.frame_get_variable(f, &name)?;
                let this = self.scope_target(f);
                if self.tracing() {
                    self.trace_call("callvar", &name, &Value::Object(this), &args);
                }
                let result = self.call_value(&callee, Value::Object(this), &args, None)?;
                f.push(result);
            }
            op::RETURN => {
                f.return_value = f.pop();
                f.returned = true;
            }

            op::NEW_OBJECT => {
                let name = self.pop_string(f)?;
                let args = self.pop_arguments(f)?;
                let callee = self.frame_get_variable(f, &name)?;
                let result = self.construct_value(&callee, &args)?;
                f.push(result);
            }
            op::DEFINE_LOCAL2 => {
                let name = self.pop_string(f)?;
                match f.activation {
                    Some(activation) => {
                        if !self.has_own_member(activation, &name) {
                            self.define_member(activation, &name, Value::Undefined, 0);
                        }
                    }
                    None => {
                        let timeline = self.scope_target(f);
                        if !self.has_own_member(timeline, &name) {
                            self.set_member(timeline, &name, Value::Undefined)?;
                        }
                    }
                }
            }
            op::INIT_ARRAY => {
                let elements = self.pop_arguments(f)?;
                let array = self.new_array(elements);
                f.push(Value::Object(array));
            }
            op::INIT_OBJECT => {
                let n = self.pop_number(f)?;
                let count = if n.is_nan() || n < 0.0 { 0 } else { n as usize };
                let object = self.new_object();
                for _ in 0..count {
                    let value = f.pop();
                    let name = self.pop_string(f)?;
                    self.set_member(object, &name, value)?;
                }
                f.push(Value::Object(object));
            }
            op::TYPE_OF => {
                let value = f.pop();
                f.push(Value::from(self.type_of(&value)));
            }
            op::TARGET_PATH => {
                let value = f.pop();
                let result = match self.to_clip(&value).and_then(|o| self.clip_of(o)) {
                    Some(clip) => Value::from(self.clip_target_path(clip)),
                    None => Value::Undefined,
                };
                f.push(result);
            }
            op::ENUMERATE | op::ENUMERATE2 => {
                let mut object = f.pop();
                if opcode == op::ENUMERATE {
                    let name = self.to_string(&object)?;
                    object = self.frame_get_variable(f, &name)?;
                }

                // The script pops the names, so the last one pushed is the first it visits: `slots` lists the most recently
                // added first, which a loop must see first (the drop targets: `DropTarget.GetDropTarget` finds the one
                // placed last before the full-screen destroy target placed first)
                f.push(Value::Null);
                if let Some(o) = object.as_object() {
                    for slot in self.slots(o).into_iter().rev() {
                        f.push(Value::String(slot));
                    }
                }
            }

            op::ADD2 => {
                let a = f.pop();
                let b = f.pop();
                let result = self.add(&b, &a)?;
                f.push(result);
            }
            op::LESS2 | op::GREATER => {
                let a = f.pop();
                let b = f.pop();
                let result = if opcode == op::LESS2 {
                    self.less_than(&b, &a)?
                } else {
                    self.less_than(&a, &b)?
                };
                f.push(result.map_or(Value::Undefined, Value::Boolean));
            }
            op::EQUALS2 => {
                let a = f.pop();
                let b = f.pop();
                let result = self.loose_equals(&b, &a)?;
                f.push(Value::Boolean(result));
            }
            op::STRICT_EQUALS => {
                let a = f.pop();
                let b = f.pop();
                f.push(Value::Boolean(b.strict_equals(&a)));
            }
            op::TO_NUMBER => {
                let value = f.pop();
                let n = self.to_number(&value)?;
                f.push(Value::Number(n));
            }
            op::TO_STRING => {
                let value = f.pop();
                let s = self.to_string(&value)?;
                f.push(Value::String(s));
            }
            op::PUSH_DUPLICATE => {
                let v = f.pop();
                f.push(v.clone());
                f.push(v);
            }
            op::STACK_SWAP => {
                let a = f.pop();
                let b = f.pop();
                f.push(a);
                f.push(b);
            }

            op::GET_MEMBER => {
                let name = f.pop();
                let object = f.pop();
                let name = self.to_string(&name)?;
                let value = self.get_value_member(&object, &name)?;
                f.push(value);
            }
            op::SET_MEMBER => {
                let value = f.pop();
                let name = self.pop_string(f)?;
                if let Some(object) = f.pop().as_object() {
                    self.set_member(object, &name, value)?;
                }
            }
            op::INCREMENT | op::DECREMENT => {
                let n = self.pop_number(f)?;
                f.push(Value::Number(if opcode == op::INCREMENT {
                    n + 1.0
                } else {
                    n - 1.0
                }));
            }

            op::CALL_METHOD => {
                let name = f.pop();
                let object = f.pop();
                let args = self.pop_arguments(f)?;
                let method = if name.is_nullish() {
                    Rc::from("")
                } else {
                    self.to_string(&name)?
                };

                if let Some(super_object) = object.as_object() {
                    if let Kind::Super { .. } = self.object(super_object).kind {
                        let result = if method.is_empty() {
                            self.super_call_constructor(super_object, &args)?
                        } else {
                            self.super_call_method(super_object, &method, &args)?
                        };
                        f.push(result);
                        return Ok(());
                    }
                }

                if method.is_empty() {
                    let result = self.call_value(&object, Value::Undefined, &args, None)?;
                    f.push(result);
                    return Ok(());
                }

                let owner = object.as_object().and_then(|o| self.find_owner(o, &method));
                let callee = self.get_value_member(&object, &method)?;
                let result = match callee.as_object() {
                    Some(c) if kind_is_function(&self.object(c).kind) => {
                        self.trace_call("call", &method, &object, &args);
                        self.call_function(c, object, &args, owner)?
                    }
                    _ => {
                        self.trace_call("call-NOT-A-FUNCTION", &method, &object, &args);
                        Value::Undefined
                    }
                };
                f.push(result);
            }
            op::NEW_METHOD => {
                let name = f.pop();
                let object = f.pop();
                let args = self.pop_arguments(f)?;
                let method = if name.is_nullish() {
                    Rc::from("")
                } else {
                    self.to_string(&name)?
                };

                let result = if method.is_empty() {
                    self.construct_value(&object, &args)?
                } else {
                    let callee = self.get_value_member(&object, &method)?;
                    self.construct_value(&callee, &args)?
                };
                f.push(result);
            }
            op::INSTANCE_OF => {
                let constructor = f.pop().as_object();
                let object = f.pop();
                let result = match object.as_object() {
                    Some(o) => self.is_instance_of(o, constructor)?,
                    None => false,
                };
                f.push(Value::Boolean(result));
            }

            op::BIT_AND | op::BIT_OR | op::BIT_XOR => {
                let a = self.pop_int32(f)?;
                let b = self.pop_int32(f)?;
                let result = match opcode {
                    op::BIT_AND => b & a,
                    op::BIT_OR => b | a,
                    _ => b ^ a,
                };
                f.push(Value::from(result));
            }
            op::BIT_LSHIFT => {
                let a = self.pop_uint32(f)? & 31;
                let b = self.pop_int32(f)?;
                f.push(Value::from((b as u32).wrapping_shl(a) as i32));
            }
            op::BIT_RSHIFT => {
                let a = self.pop_uint32(f)? & 31;
                let b = self.pop_int32(f)?;
                f.push(Value::from(b >> a));
            }
            op::BIT_URSHIFT => {
                let a = self.pop_uint32(f)? & 31;
                let b = self.pop_uint32(f)?;
                f.push(Value::from(b >> a));
            }

            op::EXTENDS => {
                let super_class = f.pop().as_object();
                let sub_class = f.pop().as_object();
                if let (Some(sup), Some(sub)) = (super_class, sub_class) {
                    let sup_proto = self.get_member(sup, "prototype")?.as_object();
                    let prototype = self.alloc(sup_proto, Kind::Ordinary);
                    self.define_member(prototype, "__constructor__", Value::Object(sup), DONT_ENUM);
                    self.define_member(prototype, "constructor", Value::Object(sub), DONT_ENUM);
                    self.define_member(sub, "prototype", Value::Object(prototype), DONT_ENUM);
                }
            }

            op::GOTO_FRAME => {
                let frame = f.read_u16(p)?;
                if let Some(clip) = self.target_clip(f) {
                    self.host.clip_goto_frame(clip, u32::from(frame), false);
                }
            }
            op::GET_URL => {
                let url = f.read_string(p)?;
                let target = f.read_string(p)?;
                if let Some(command) = url.strip_prefix("FSCommand:") {
                    // The host's answer goes to _root.fsc_retval, as for fscommand()
                    self.fs_command(command, &target);
                }
            }
            op::STORE_REGISTER => {
                let reg = f.read_u8(p)? as usize;
                let value = f.stack.last().cloned().unwrap_or_default();
                if reg < f.registers.len() {
                    f.registers[reg] = value;
                }
            }
            op::CONSTANT_POOL => {
                let count = f.read_u16(p)?;
                let mut pool = Vec::with_capacity(usize::from(count));
                for _ in 0..count {
                    pool.push(f.read_string(p)?);
                }
                f.constants = Some(Rc::from(pool));
            }
            op::WAIT_FOR_FRAME => {
                // Everything is always loaded
            }
            op::WAIT_FOR_FRAME2 => {
                f.pop();
            }
            op::SET_TARGET => {
                let name = f.read_string(p)?;
                f.target = if name.is_empty() {
                    f.original_target
                } else {
                    let start = f.original_target.map_or(Value::Null, Value::Object);
                    let resolved = self.resolve_path(f, start, &name)?;
                    self.to_clip(&resolved)
                };
            }
            op::GO_TO_LABEL => {
                let label = f.read_string(p)?;
                if let Some(clip) = self.target_clip(f) {
                    self.host.clip_goto_label(clip, &label, false);
                }
            }

            op::DEFINE_FUNCTION | op::DEFINE_FUNCTION2 => {
                let function = self.define_function(f, opcode == op::DEFINE_FUNCTION2, p)?;
                f.pos = *p;

                let name = match &self.object(function).kind {
                    Kind::Function(func) => match &**func {
                        Function::Script(script) => Rc::clone(&script.name),
                        Function::Native(_) => Rc::from(""),
                    },
                    _ => Rc::from(""),
                };
                if name.is_empty() {
                    f.push(Value::Object(function));
                } else {
                    self.define_local(f, &name, Value::Object(function))?;
                }
            }

            op::TRY => {
                self.action_try(f, p)?;
            }
            op::WITH => {
                let size = usize::from(f.read_u16(p)?);
                let object = f.pop().as_object();

                let block_start = *p;
                let block_end = *p + size;

                match object {
                    Some(object) => {
                        f.scope.push(object);
                        let result = self.execute(f, block_start, block_end);
                        f.scope.pop();
                        result?;

                        if f.pos >= block_start && f.pos < block_end {
                            f.pos = block_end;
                        }
                    }
                    None => f.pos = block_end,
                }
            }

            op::PUSH => {
                self.action_push(f, p, action_end)?;
            }
            op::JUMP => {
                let offset = f.read_u16(p)? as i16;
                f.pos = action_end.wrapping_add(offset as isize as usize);
            }
            op::GET_URL2 => {
                f.read_u8(p)?;
                let target = f.pop();
                let url = self.pop_string(f)?;
                if let Some(command) = url.strip_prefix("FSCommand:") {
                    let argument = self.to_string(&target)?;
                    self.fs_command(command, &argument);
                }
            }
            op::IF => {
                let offset = f.read_u16(p)? as i16;
                if f.pop().to_boolean() {
                    f.pos = action_end.wrapping_add(offset as isize as usize);
                }
            }
            op::CALL => {
                let frame = f.pop();
                if let Some(clip) = self.target_clip(f) {
                    let frame = self.host_value(&frame);
                    self.run_frame_actions(clip, &frame)?;
                }
            }
            op::GOTO_FRAME2 => {
                let flags = f.read_u8(p)?;
                let bias = if flags & 0x02 != 0 {
                    i64::from(f.read_u16(p)?)
                } else {
                    0
                };
                let frame = f.pop();
                self.goto_frame_variable(f, &frame, flags & 0x01 != 0, bias)?;
            }

            _ => {
                // Unknown opcodes are skipped, like the Flash player does
            }
        }

        Ok(())
    }

    fn action_push(
        &mut self,
        f: &mut Frame,
        p: &mut usize,
        action_end: usize,
    ) -> Result<(), Error> {
        while *p < action_end {
            let kind = f.read_u8(p)?;
            let value = match kind {
                0 => Value::String(f.read_string(p)?),
                1 => Value::Number(f64::from(f32::from_bits(f.read_u32(p)?))),
                2 => Value::Null,
                3 => Value::Undefined,
                4 => {
                    let reg = f.read_u8(p)? as usize;
                    f.registers.get(reg).cloned().unwrap_or_default()
                }
                5 => Value::Boolean(f.read_u8(p)? != 0),
                6 => {
                    // The two halves of the double come in the order high, low
                    let high = u64::from(f.read_u32(p)?);
                    let low = u64::from(f.read_u32(p)?);
                    Value::Number(f64::from_bits((high << 32) | low))
                }
                7 => Value::Number(f64::from(f.read_u32(p)? as i32)),
                8 => {
                    let index = f.read_u8(p)? as usize;
                    f.constant(index)
                }
                9 => {
                    let index = f.read_u16(p)? as usize;
                    f.constant(index)
                }
                _ => return Err(Error::Malformed("unknown push type")),
            };
            f.push(value);
        }
        Ok(())
    }

    /// DefineFunction / DefineFunction2: read the definition and make a function object.
    fn define_function(
        &mut self,
        f: &Frame,
        is_function2: bool,
        p: &mut usize,
    ) -> Result<ObjectId, Error> {
        let name = f.read_string(p)?;
        let num_params = f.read_u16(p)?;

        let (num_registers, function_flags) = if is_function2 {
            (f.read_u8(p)?, f.read_u16(p)?)
        } else {
            (4, 0)
        };

        let mut params = Vec::with_capacity(usize::from(num_params));
        for _ in 0..num_params {
            let register = if is_function2 { f.read_u8(p)? } else { 0 };
            let param_name = f.read_string(p)?;
            params.push(Param {
                name: param_name,
                register,
            });
        }

        let code_size = usize::from(f.read_u16(p)?);
        let code = Code {
            bytes: Rc::clone(&f.code.bytes),
            start: *p,
            length: code_size,
        };
        *p += code_size;

        let target = f.target.unwrap_or(self.root);
        let script = ScriptFunction {
            name,
            code,
            constants: f.constants.clone(),
            params,
            is_function2,
            num_registers,
            flags: function_flags,
            scope: f.scope.clone(),
            target: Some(target),
        };

        Ok(self.alloc_function(Function::Script(script)))
    }

    fn action_try(&mut self, f: &mut Frame, p: &mut usize) -> Result<(), Error> {
        let flags = f.read_u8(p)?;

        let try_size = usize::from(f.read_u16(p)?);
        let catch_size = usize::from(f.read_u16(p)?);
        let finally_size = usize::from(f.read_u16(p)?);

        let has_catch = flags & 0x01 != 0;
        let has_finally = flags & 0x02 != 0;
        let catch_register = flags & 0x04 != 0;

        let mut catch_name: Rc<str> = Rc::from("");
        let mut catch_reg = 0usize;
        if catch_register {
            catch_reg = f.read_u8(p)? as usize;
        } else {
            catch_name = f.read_string(p)?;
        }

        let try_start = *p;
        let catch_start = try_start + try_size;
        let finally_start = catch_start + catch_size;
        let block_end = finally_start + finally_size;

        let mut pending: Option<Error> = None;

        match self.execute(f, try_start, catch_start) {
            Ok(()) => {}
            Err(Error::Thrown(thrown)) => {
                if has_catch {
                    if catch_register {
                        if catch_reg < f.registers.len() {
                            f.registers[catch_reg] = thrown;
                        }
                    } else {
                        self.define_local(f, &catch_name, thrown)?;
                    }

                    match self.execute(f, catch_start, finally_start) {
                        Ok(()) => {}
                        Err(e @ Error::Thrown(_)) => pending = Some(e),
                        Err(e) => return Err(e),
                    }
                } else {
                    pending = Some(Error::Thrown(thrown));
                }
            }
            Err(e) => return Err(e),
        }

        if has_finally {
            let returned = f.returned;
            let return_value = f.return_value.clone();

            f.returned = false;
            self.execute(f, finally_start, block_end)?;

            if !f.returned {
                f.returned = returned;
                f.return_value = return_value;
            }
        }

        if let Some(e) = pending {
            if !f.returned {
                return Err(e);
            }
        }

        if f.pos >= try_start && f.pos < block_end {
            f.pos = block_end;
        }
        *p = f.pos;
        Ok(())
    }

    /// The clip an object stands for, if it is a clip.
    fn to_clip(&self, value: &Value) -> Option<ObjectId> {
        value.as_object().filter(|&o| self.clip_of(o).is_some())
    }

    /// The clip the timeline actions of this frame apply to.
    fn target_clip(&self, f: &Frame) -> Option<ClipId> {
        f.target.and_then(|o| self.clip_of(o))
    }

    /// The object a GetProperty / SetProperty applies to: the value itself, or the path it names.
    fn property_target(&mut self, f: &Frame, target: &Value) -> Result<Option<ObjectId>, Error> {
        if let Some(o) = target.as_object() {
            return Ok(Some(o));
        }
        let path = self.to_string(target)?;
        if path.is_empty() {
            return Ok(Some(self.scope_target(f)));
        }
        let start = Value::Object(self.scope_target(f));
        Ok(self.resolve_path(f, start, &path)?.as_object())
    }

    /// The clip named by the source of a CloneSprite / RemoveSprite.
    fn clip_from_source(&mut self, f: &Frame, source: &Value) -> Result<Option<ObjectId>, Error> {
        if source.is_object() {
            return Ok(self.to_clip(source));
        }
        let path = self.to_string(source)?;
        let start = Value::Object(self.scope_target(f));
        let resolved = self.resolve_path(f, start, &path)?;
        Ok(self.to_clip(&resolved))
    }

    /// gotoAndPlay / gotoAndStop with a value that is a frame number or a label ("target:label").
    fn goto_frame_variable(
        &mut self,
        f: &Frame,
        frame: &Value,
        play: bool,
        bias: i64,
    ) -> Result<(), Error> {
        if let Value::String(s) = frame {
            let mut clip = self.target_clip(f);
            let mut name: &str = s;

            if let Some(colon) = s.rfind(':') {
                let start = Value::Object(self.scope_target(f));
                let resolved = self.resolve_path(f, start, &s[..colon])?;
                clip = self.to_clip(&resolved).and_then(|o| self.clip_of(o));
                name = &s[colon + 1..];
            }

            let Some(clip) = clip else {
                return Ok(());
            };

            let number = string_to_number(name);
            if !number.is_nan() {
                if number >= 1.0 {
                    let frame = (number as u32).wrapping_sub(1).wrapping_add(bias as u32);
                    self.host.clip_goto_frame(clip, frame, play);
                }
                return Ok(());
            }

            let label = name.to_string();
            self.host.clip_goto_label(clip, &label, play);
            return Ok(());
        }

        let Some(clip) = self.target_clip(f) else {
            return Ok(());
        };
        let number = self.to_number(frame)?;
        if !number.is_nan() && number >= 1.0 {
            let frame = (number as u32).wrapping_sub(1).wrapping_add(bias as u32);
            self.host.clip_goto_frame(clip, frame, play);
        }
        Ok(())
    }

    fn pop_number(&mut self, f: &mut Frame) -> Result<f64, Error> {
        let value = f.pop();
        self.to_number(&value)
    }

    fn pop_int32(&mut self, f: &mut Frame) -> Result<i32, Error> {
        let value = f.pop();
        self.to_int32(&value)
    }

    fn pop_uint32(&mut self, f: &mut Frame) -> Result<u32, Error> {
        let value = f.pop();
        self.to_uint32(&value)
    }

    fn pop_string(&mut self, f: &mut Frame) -> Result<Rc<str>, Error> {
        let value = f.pop();
        self.to_string(&value)
    }

    /// Pop a count, then that many values (the arguments of a call, or the elements of an array).
    fn pop_arguments(&mut self, f: &mut Frame) -> Result<Vec<Value>, Error> {
        let n = self.pop_number(f)?;
        let count = if n.is_nan() || n < 0.0 {
            0
        } else {
            (n as usize).min(f.stack.len())
        };

        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            args.push(f.pop());
        }
        Ok(args)
    }
}
