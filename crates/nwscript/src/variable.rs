//! NWScript values: the [`Variable`] type, script-visible type tags, object
//! handles, shared arrays and the serialisable [`ScriptState`].

use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

use crate::Error;

/// Handle to a script-visible object. [`ObjectId::INVALID`] is OBJECT_INVALID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ObjectId(pub u32);

impl ObjectId {
    /// The invalid object (`0x7F000000` in bytecode).
    pub const INVALID: ObjectId = ObjectId(0x7F00_0000);
}

impl Default for ObjectId {
    fn default() -> Self {
        Self::INVALID
    }
}

/// Type tags, mirroring the C++ `Aurora::NWScript::Type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Void,
    Int,
    Float,
    String,
    Object,
    Vector,
    /// "effect", "event", "location", "talent", ... (see [`Engine`]).
    EngineType,
    /// The "action" type: a stored continuation, only valid as an ACTION argument.
    ScriptState,
    Array,
    /// A reference to another variable, only valid as an ACTION argument.
    Reference,
    /// Accept whatever type is on top of the stack (signature-only).
    Any,
}

/// Shared, growable array. Copying a [`Variable::Array`] shares the storage,
/// matching the C++ VM.
pub type ArrayRef = Rc<RefCell<Vec<Variable>>>;

/// Allocate a fresh, empty array.
pub fn new_array() -> ArrayRef {
    Rc::new(RefCell::new(Vec::new()))
}

/// What a [`Variable::Reference`] points at.
#[derive(Clone, Debug)]
pub enum RefTarget {
    /// Absolute index into the VM stack.
    Stack(usize),
    /// Element `index` of a shared array.
    Element(ArrayRef, usize),
}

/// An opaque engine value (effect, location, event, ...).
///
/// Engine values are immutable once created; copying one shares it. The
/// host decides what the payload is and recovers it with [`Engine::downcast_ref`].
#[derive(Clone)]
pub struct Engine(Rc<dyn Any>);

impl Engine {
    pub fn new<T: Any>(value: T) -> Self {
        Engine(Rc::new(value))
    }

    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        self.0.downcast_ref::<T>()
    }

    pub fn ptr_eq(a: &Engine, b: &Engine) -> bool {
        Rc::ptr_eq(&a.0, &b.0)
    }
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Engine(..)")
    }
}

/// A single NWScript value. One stack slot holds one `Variable`; vectors occupy
/// three slots on the VM stack but are a single `Variable::Vector` in ACTION calls.
#[derive(Clone, Debug)]
pub enum Variable {
    Void,
    Int(i32),
    Float(f32),
    String(String),
    Object(ObjectId),
    Vector([f32; 3]),
    /// `None` is a null engine value (what RSADD pushes).
    EngineType(Option<Engine>),
    ScriptState(Box<ScriptState>),
    Array(ArrayRef),
    /// `None` is a null reference.
    Reference(Option<RefTarget>),
}

impl Variable {
    /// The zero value of a type, as pushed by RSADD and used for unset
    /// ACTION parameters.
    pub fn default_of(ty: Type) -> Variable {
        match ty {
            Type::Void | Type::Any => Variable::Void,
            Type::Int => Variable::Int(0),
            Type::Float => Variable::Float(0.0),
            Type::String => Variable::String(String::new()),
            Type::Object => Variable::Object(ObjectId::INVALID),
            Type::Vector => Variable::Vector([0.0; 3]),
            Type::EngineType => Variable::EngineType(None),
            Type::ScriptState => Variable::ScriptState(Box::default()),
            Type::Array => Variable::Array(new_array()),
            Type::Reference => Variable::Reference(None),
        }
    }

    pub fn type_of(&self) -> Type {
        match self {
            Variable::Void => Type::Void,
            Variable::Int(_) => Type::Int,
            Variable::Float(_) => Type::Float,
            Variable::String(_) => Type::String,
            Variable::Object(_) => Type::Object,
            Variable::Vector(_) => Type::Vector,
            Variable::EngineType(_) => Type::EngineType,
            Variable::ScriptState(_) => Type::ScriptState,
            Variable::Array(_) => Type::Array,
            Variable::Reference(_) => Type::Reference,
        }
    }

    pub fn as_int(&self) -> Result<i32, Error> {
        match self {
            Variable::Int(v) => Ok(*v),
            _ => Err(mismatch(Type::Int, self)),
        }
    }

    pub fn as_float(&self) -> Result<f32, Error> {
        match self {
            Variable::Float(v) => Ok(*v),
            _ => Err(mismatch(Type::Float, self)),
        }
    }

    pub fn as_str(&self) -> Result<&str, Error> {
        match self {
            Variable::String(v) => Ok(v),
            _ => Err(mismatch(Type::String, self)),
        }
    }

    pub fn as_object(&self) -> Result<ObjectId, Error> {
        match self {
            Variable::Object(v) => Ok(*v),
            _ => Err(mismatch(Type::Object, self)),
        }
    }

    pub fn as_vector(&self) -> Result<[f32; 3], Error> {
        match self {
            Variable::Vector(v) => Ok(*v),
            _ => Err(mismatch(Type::Vector, self)),
        }
    }

    pub fn as_array(&self) -> Result<&ArrayRef, Error> {
        match self {
            Variable::Array(v) => Ok(v),
            _ => Err(mismatch(Type::Array, self)),
        }
    }
}

fn mismatch(expected: Type, found: &Variable) -> Error {
    Error::TypeMismatch {
        expected,
        found: found.type_of(),
    }
}

/// Equality as the C++ `Variable::operator==`: values of different types are
/// never equal, engine values and references only compare equal when they are
/// the same handle, and arrays compare by identity (or both empty).
impl PartialEq for Variable {
    fn eq(&self, other: &Variable) -> bool {
        match (self, other) {
            (Variable::Void, Variable::Void) => true,
            (Variable::Int(a), Variable::Int(b)) => a == b,
            (Variable::Float(a), Variable::Float(b)) => a == b,
            (Variable::String(a), Variable::String(b)) => a == b,
            (Variable::Object(a), Variable::Object(b)) => a == b,
            (Variable::Vector(a), Variable::Vector(b)) => a == b,
            (Variable::EngineType(Some(a)), Variable::EngineType(Some(b))) => Engine::ptr_eq(a, b),
            (Variable::Array(a), Variable::Array(b)) => {
                Rc::ptr_eq(a, b) || (a.borrow().is_empty() && b.borrow().is_empty())
            }
            _ => false,
        }
    }
}

/// Named script variables that outlive a single run (the C++ `VariableContainer`).
#[derive(Clone, Debug, Default)]
pub struct VariableContainer {
    /// One namespace per slot: the engine keeps a separate record array per variable type
    /// (`FUN_00702d50(container, type)`), so an int and a string of the same name coexist.
    vars: HashMap<(u8, String), Variable>,
}

impl VariableContainer {
    /// The slot the engine uses for a value of this kind (int 1, float 2, string 3, object 4,
    /// engine values 5; any other kind shares slot 0).
    fn slot_of(value: &Variable) -> u8 {
        match value {
            Variable::Int(_) => 1,
            Variable::Float(_) => 2,
            Variable::String(_) => 3,
            Variable::Object(_) => 4,
            Variable::EngineType(_) => 5,
            _ => 0,
        }
    }

    /// The variable with this name in an explicit slot.
    pub fn get_in(&self, slot: u8, name: &str) -> Option<&Variable> {
        self.vars.get(&(slot, name.to_string()))
    }

    /// Set the variable with this name in an explicit slot.
    pub fn set_in(&mut self, slot: u8, name: impl Into<String>, value: Variable) {
        self.vars.insert((slot, name.into()), value);
    }

    /// Any variable with this name (the lowest slot first).
    pub fn get(&self, name: &str) -> Option<&Variable> {
        (0..16).find_map(|slot| self.get_in(slot, name))
    }

    /// Set a variable in the slot of its kind.
    pub fn set(&mut self, name: impl Into<String>, value: Variable) {
        self.set_in(Self::slot_of(&value), name, value);
    }

    /// Whether a variable of any kind has this name.
    pub fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Remove every variable with this name, answering one of them.
    /// Every variable with its name, sorted by name (a save writes them in this order).
    pub fn entries(&self) -> Vec<(&str, &Variable)> {
        let mut out: Vec<(&str, &Variable)> = self
            .vars
            .iter()
            .map(|((_, name), v)| (name.as_str(), v))
            .collect();
        out.sort_by(|a, b| a.0.cmp(b.0));
        out
    }

    pub fn remove(&mut self, name: &str) -> Option<Variable> {
        let mut removed = None;
        for slot in 0..16 {
            if let Some(v) = self.vars.remove(&(slot, name.to_string())) {
                removed.get_or_insert(v);
            }
        }
        removed
    }

    pub fn clear(&mut self) {
        self.vars.clear();
    }
}

/// A suspended script: where to resume and the stack frame to restore.
///
/// Produced by STORESTATE and consumed by an ACTION with a `ScriptState`
/// argument (DelayCommand and friends). Hosts that need to persist one call
/// [`ScriptState::to_bytes`]; it fails for engine values and references,
/// which have no byte form.
#[derive(Clone, Debug, Default)]
pub struct ScriptState {
    /// Byte offset in the script's code at which to resume.
    pub offset: u32,
    /// Stack slots below the base pointer, top-most first.
    pub globals: Vec<Variable>,
    /// Stack slots above the base pointer, top-most first.
    pub locals: Vec<Variable>,
}

const TAG_VOID: u8 = 0;
const TAG_INT: u8 = 1;
const TAG_FLOAT: u8 = 2;
const TAG_STRING: u8 = 3;
const TAG_OBJECT: u8 = 4;
const TAG_VECTOR: u8 = 5;
const TAG_ARRAY: u8 = 6;
const TAG_STATE: u8 = 7;

/// Nesting limit when encoding or decoding, which also stops cyclic arrays.
const MAX_DEPTH: usize = 32;

impl ScriptState {
    /// Encode as a big-endian byte blob.
    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        write_state(&mut out, self, 0)?;
        Ok(out)
    }

    /// Decode a blob produced by [`ScriptState::to_bytes`].
    pub fn from_bytes(bytes: &[u8]) -> Result<ScriptState, Error> {
        let mut reader = Reader { bytes, pos: 0 };
        let state = read_state(&mut reader, 0)?;
        if reader.pos != bytes.len() {
            return Err(Error::BadState);
        }
        Ok(state)
    }
}

fn write_len(out: &mut Vec<u8>, len: usize) -> Result<(), Error> {
    let len = u32::try_from(len).map_err(|_| Error::Unserializable("value too large"))?;
    out.extend_from_slice(&len.to_be_bytes());
    Ok(())
}

fn write_state(out: &mut Vec<u8>, state: &ScriptState, depth: usize) -> Result<(), Error> {
    out.extend_from_slice(&state.offset.to_be_bytes());
    write_vars(out, &state.globals, depth)?;
    write_vars(out, &state.locals, depth)
}

fn write_vars(out: &mut Vec<u8>, vars: &[Variable], depth: usize) -> Result<(), Error> {
    write_len(out, vars.len())?;
    for var in vars {
        write_var(out, var, depth)?;
    }
    Ok(())
}

fn write_var(out: &mut Vec<u8>, var: &Variable, depth: usize) -> Result<(), Error> {
    if depth > MAX_DEPTH {
        return Err(Error::Unserializable("nesting too deep"));
    }
    match var {
        Variable::Void => out.push(TAG_VOID),
        Variable::Int(v) => {
            out.push(TAG_INT);
            out.extend_from_slice(&v.to_be_bytes());
        }
        Variable::Float(v) => {
            out.push(TAG_FLOAT);
            out.extend_from_slice(&v.to_bits().to_be_bytes());
        }
        Variable::String(v) => {
            out.push(TAG_STRING);
            write_len(out, v.len())?;
            out.extend_from_slice(v.as_bytes());
        }
        Variable::Object(v) => {
            out.push(TAG_OBJECT);
            out.extend_from_slice(&v.0.to_be_bytes());
        }
        Variable::Vector(v) => {
            out.push(TAG_VECTOR);
            for c in v {
                out.extend_from_slice(&c.to_bits().to_be_bytes());
            }
        }
        Variable::Array(arr) => {
            out.push(TAG_ARRAY);
            let elems = arr.borrow();
            write_vars(out, &elems, depth + 1)?;
        }
        Variable::ScriptState(state) => {
            out.push(TAG_STATE);
            write_state(out, state, depth + 1)?;
        }
        Variable::EngineType(_) => return Err(Error::Unserializable("engine value")),
        Variable::Reference(_) => return Err(Error::Unserializable("reference")),
    }
    Ok(())
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], Error> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&end| end <= self.bytes.len())
            .ok_or(Error::BadState)?;
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, Error> {
        let mut buf = [0u8; 4];
        buf.copy_from_slice(self.take(4)?);
        Ok(u32::from_be_bytes(buf))
    }

    /// A element count; every element takes at least one byte, so a larger
    /// count than the remaining input is corrupt.
    fn count(&mut self) -> Result<usize, Error> {
        let n = self.u32()? as usize;
        if n > self.bytes.len() - self.pos {
            return Err(Error::BadState);
        }
        Ok(n)
    }
}

fn read_state(reader: &mut Reader<'_>, depth: usize) -> Result<ScriptState, Error> {
    let offset = reader.u32()?;
    let globals = read_vars(reader, depth)?;
    let locals = read_vars(reader, depth)?;
    Ok(ScriptState {
        offset,
        globals,
        locals,
    })
}

fn read_vars(reader: &mut Reader<'_>, depth: usize) -> Result<Vec<Variable>, Error> {
    let n = reader.count()?;
    (0..n).map(|_| read_var(reader, depth)).collect()
}

fn read_var(reader: &mut Reader<'_>, depth: usize) -> Result<Variable, Error> {
    if depth > MAX_DEPTH {
        return Err(Error::BadState);
    }
    let var = match reader.u8()? {
        TAG_VOID => Variable::Void,
        TAG_INT => Variable::Int(reader.u32()? as i32),
        TAG_FLOAT => Variable::Float(f32::from_bits(reader.u32()?)),
        TAG_STRING => {
            let len = reader.u32()? as usize;
            let text = std::str::from_utf8(reader.take(len)?).map_err(|_| Error::BadState)?;
            Variable::String(text.to_owned())
        }
        TAG_OBJECT => Variable::Object(ObjectId(reader.u32()?)),
        TAG_VECTOR => {
            let x = f32::from_bits(reader.u32()?);
            let y = f32::from_bits(reader.u32()?);
            let z = f32::from_bits(reader.u32()?);
            Variable::Vector([x, y, z])
        }
        TAG_ARRAY => Variable::Array(Rc::new(RefCell::new(read_vars(reader, depth + 1)?))),
        TAG_STATE => Variable::ScriptState(Box::new(read_state(reader, depth + 1)?)),
        _ => return Err(Error::BadState),
    };
    Ok(var)
}
