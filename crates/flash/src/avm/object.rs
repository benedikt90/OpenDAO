//! The AVM1 object model: an arena of objects, their properties, and the lookups and assignments on them.
//!
//! Objects live in a [`Heap`] and are referred to by [`ObjectId`]. Nothing is reference counted, so
//! cycles (prototypes, `this` links, closures) are not a problem. Unreachable objects are reclaimed by
//! [`Vm::collect_garbage`], which only runs while no script is executing.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;

use super::function::Function;
use super::host::{ClipId, ClipProperty, HostValue};
use super::value::Value;
use super::{Error, Vm};

/// Handle to an object in the [`Heap`]. Stale handles (to collected objects) panic when used.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjectId {
    index: u32,
    generation: u32,
}

/// Property flags, as used by ASSetPropFlags().
pub const DONT_ENUM: u8 = 1;
pub const DONT_DELETE: u8 = 2;
pub const READ_ONLY: u8 = 4;

/// Arrays are never grown beyond this by assigning an index or a length.
pub const MAX_ARRAY_LENGTH: usize = 0x10_0000;

/// A property: a plain value, or a getter/setter pair (Object.addProperty()).
#[derive(Clone, Debug, Default)]
pub struct Property {
    pub value: Value,
    pub getter: Option<ObjectId>,
    pub setter: Option<ObjectId>,
    pub flags: u8,
}

/// A multiplicative hash (the FxHash of rustc) for the property names. Names are short and the index is
/// only looked up, never iterated (the entries keep the order), so the standard SipHash's protection from
/// chosen keys bought nothing: it was a top cost of a frame of the HUD movies (pass 802, `sample`).
#[derive(Default, Clone, Copy)]
pub(crate) struct NameHasher(u64);

impl Hasher for NameHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.0 = (self.0.rotate_left(5) ^ u64::from_le_bytes(word))
                .wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// The properties of an object, in insertion order.
#[derive(Clone, Debug, Default)]
pub struct Properties {
    entries: Vec<(Rc<str>, Property)>,
    index: HashMap<Rc<str>, usize, BuildHasherDefault<NameHasher>>,
}

impl Properties {
    pub fn get(&self, name: &str) -> Option<&Property> {
        self.index.get(name).map(|&i| &self.entries[i].1)
    }

    fn get_mut(&mut self, name: &str) -> Option<&mut Property> {
        let i = *self.index.get(name)?;
        Some(&mut self.entries[i].1)
    }

    /// The property with this name, created with default contents if it does not exist.
    fn entry(&mut self, name: &str) -> &mut Property {
        let i = match self.index.get(name) {
            Some(&i) => i,
            None => {
                let key: Rc<str> = Rc::from(name);
                let i = self.entries.len();
                self.index.insert(Rc::clone(&key), i);
                self.entries.push((key, Property::default()));
                i
            }
        };
        &mut self.entries[i].1
    }

    fn remove(&mut self, name: &str) -> bool {
        let Some(i) = self.index.remove(name) else {
            return false;
        };
        self.entries.remove(i);
        for (j, (key, _)) in self.entries.iter().enumerate().skip(i) {
            self.index.insert(Rc::clone(key), j);
        }
        true
    }

    fn iter(&self) -> impl DoubleEndedIterator<Item = (&Rc<str>, &Property)> + '_ {
        self.entries.iter().map(|(k, p)| (k, p))
    }
}

/// A watchpoint (Object.watch()).
#[derive(Clone, Debug)]
pub struct Watcher {
    pub name: Rc<str>,
    pub callback: Option<ObjectId>,
    pub user_data: Value,
}

/// What kind of object this is. The kind decides the special properties (`length`, `_x`, ...).
#[derive(Clone)]
pub enum Kind {
    Ordinary,
    /// An array: the elements, with `length` and the indices as special properties.
    Array(Vec<Value>),
    Function(Rc<Function>),
    /// The object `super` refers to inside a method.
    Super {
        this: Value,
        base: Option<ObjectId>,
    },
    /// A String object (`new String(...)`).
    Boxed(Rc<str>),
    /// A movie clip, as seen by the display list host.
    Clip(ClipId),
    /// A text field, as seen by the host. It has the properties of a clip, plus `text` and
    /// `htmlText`.
    Text(ClipId),
    /// The global Stage object.
    Stage,
}

/// An ActionScript object: properties, a prototype, and a kind.
pub struct Object {
    pub proto: Option<ObjectId>,
    pub props: Properties,
    pub kind: Kind,
    pub watchers: Vec<Watcher>,
}

/// Is this kind of object a function?
pub fn kind_is_function(kind: &Kind) -> bool {
    matches!(kind, Kind::Function(_))
}

/// Parse an array index ("0", "17", never with leading zeros).
pub fn array_index(name: &str) -> Option<usize> {
    if name.is_empty() || name.len() > 9 || !name.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if name.len() > 1 && name.starts_with('0') {
        return None;
    }
    name.parse().ok()
}

#[derive(Default)]
struct Slot {
    generation: u32,
    object: Option<Object>,
    marked: bool,
}

/// The arena holding every object.
#[derive(Default)]
pub struct Heap {
    slots: Vec<Slot>,
    free: Vec<u32>,
    /// Objects allocated since the last [`Heap::collect`].
    allocated: usize,
}

impl Heap {
    /// Objects allocated since the last [`Heap::collect`]. A collection that finds nothing new
    /// to free is skipped by the caller (see `Vm::collect_garbage`).
    pub fn allocated_since_collect(&self) -> usize {
        self.allocated
    }

    pub fn alloc(&mut self, object: Object) -> ObjectId {
        self.allocated += 1;
        if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index as usize];
            slot.object = Some(object);
            slot.marked = false;
            return ObjectId {
                index,
                generation: slot.generation,
            };
        }

        let index = self.slots.len() as u32;
        self.slots.push(Slot {
            generation: 0,
            object: Some(object),
            marked: false,
        });
        ObjectId {
            index,
            generation: 0,
        }
    }

    pub fn get(&self, id: ObjectId) -> &Object {
        let slot = &self.slots[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale ObjectId");
        slot.object
            .as_ref()
            .expect("ObjectId refers to a collected object")
    }

    pub fn get_mut(&mut self, id: ObjectId) -> &mut Object {
        let slot = &mut self.slots[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale ObjectId");
        slot.object
            .as_mut()
            .expect("ObjectId refers to a collected object")
    }

    pub fn len(&self) -> usize {
        self.slots.iter().filter(|s| s.object.is_some()).count()
    }

    /// Mark everything reachable from `roots`, and free the rest.
    pub fn collect(&mut self, roots: &[ObjectId]) {
        self.allocated = 0;
        let mut stack: Vec<ObjectId> = roots.to_vec();

        while let Some(id) = stack.pop() {
            let slot = &mut self.slots[id.index as usize];
            if slot.generation != id.generation || slot.marked {
                continue;
            }
            let Some(object) = slot.object.as_ref() else {
                continue;
            };
            slot.marked = true;
            children(object, &mut stack);
        }

        for (index, slot) in self.slots.iter_mut().enumerate() {
            if slot.object.is_some() && !slot.marked {
                slot.object = None;
                slot.generation = slot.generation.wrapping_add(1);
                self.free.push(index as u32);
            }
            slot.marked = false;
        }
    }
}

fn push_value(value: &Value, out: &mut Vec<ObjectId>) {
    if let Value::Object(o) = value {
        out.push(*o);
    }
}

/// Every object referred to by `object`.
fn children(object: &Object, out: &mut Vec<ObjectId>) {
    out.extend(object.proto);
    for (_, prop) in object.props.iter() {
        push_value(&prop.value, out);
        out.extend(prop.getter);
        out.extend(prop.setter);
    }
    for watcher in &object.watchers {
        out.extend(watcher.callback);
        push_value(&watcher.user_data, out);
    }
    match &object.kind {
        Kind::Array(values) => values.iter().for_each(|v| push_value(v, out)),
        Kind::Function(f) => {
            if let Function::Script(script) = &**f {
                out.extend(script.scope.iter().copied());
                out.extend(script.target);
            }
        }
        Kind::Super { this, base } => {
            push_value(this, out);
            out.extend(*base);
        }
        Kind::Ordinary | Kind::Boxed(_) | Kind::Clip(_) | Kind::Text(_) | Kind::Stage => {}
    }
}

/// What a special (kind-dependent) property lookup found.
enum Special {
    None,
    Value(Value),
    MakePrototype,
    Clip(ClipId, String, bool),
    Super(Option<ObjectId>),
}

/// Where an assignment to a special property goes.
enum SpecialTarget {
    ArrayLength,
    ArrayIndex(usize),
    Clip(ClipId, Option<ClipProperty>),
    None,
}

impl Vm {
    pub(crate) fn alloc(&mut self, proto: Option<ObjectId>, kind: Kind) -> ObjectId {
        self.heap.alloc(Object {
            proto,
            props: Properties::default(),
            kind,
            watchers: Vec::new(),
        })
    }

    pub(crate) fn object(&self, id: ObjectId) -> &Object {
        self.heap.get(id)
    }

    pub(crate) fn object_mut(&mut self, id: ObjectId) -> &mut Object {
        self.heap.get_mut(id)
    }

    /// A built-in prototype or class, by name ("Object", "Array", "MovieClip", ...).
    pub fn prototype(&self, name: &str) -> Option<ObjectId> {
        self.prototypes.get(name).copied()
    }

    pub fn proto_of(&self, id: ObjectId) -> Option<ObjectId> {
        self.heap.get(id).proto
    }

    /// A new plain object, with Object.prototype.
    pub fn new_object(&mut self) -> ObjectId {
        let proto = self.prototype("Object");
        self.alloc(proto, Kind::Ordinary)
    }

    /// A new array, with Array.prototype.
    pub fn new_array(&mut self, values: Vec<Value>) -> ObjectId {
        let proto = self.prototype("Array");
        self.alloc(proto, Kind::Array(values))
    }

    /// The ActionScript object standing for a clip. It is created on first use. A text field gets
    /// a TextField object.
    pub fn clip_object(&mut self, clip: ClipId) -> ObjectId {
        if let Some(&object) = self.clips.get(&clip) {
            return object;
        }
        if self.host.clip_is_text(clip) {
            return self.text_object(clip);
        }
        let proto = self.prototype("MovieClip");
        let object = self.alloc(proto, Kind::Clip(clip));
        self.clips.insert(clip, object);
        object
    }

    /// A TextField object for a text field clip. It is created on first use.
    pub fn text_object(&mut self, clip: ClipId) -> ObjectId {
        if let Some(&object) = self.clips.get(&clip) {
            return object;
        }
        let proto = self.prototype("TextField");
        let object = self.alloc(proto, Kind::Text(clip));
        self.clips.insert(clip, object);
        object
    }

    /// The clip an object stands for, if it is a movie clip or a text field.
    pub fn clip_of(&self, id: ObjectId) -> Option<ClipId> {
        match self.heap.get(id).kind {
            Kind::Clip(clip) | Kind::Text(clip) => Some(clip),
            _ => None,
        }
    }

    /// The path of a clip, like "_level0.menu.button".
    pub(crate) fn clip_target_path(&mut self, clip: ClipId) -> String {
        match self.host.clip_parent(clip) {
            None => "_level0".to_string(),
            Some(parent) => {
                let path = self.clip_target_path(parent);
                let name = host_text(self.host.clip_get(clip, ClipProperty::Name));
                format!("{}.{}", path, name)
            }
        }
    }

    /// Convert a VM value for the host. Objects become opaque handles, clips become clip ids.
    pub(crate) fn host_value(&self, value: &Value) -> HostValue {
        match value {
            Value::Undefined => HostValue::Undefined,
            Value::Null => HostValue::Null,
            Value::Boolean(b) => HostValue::Boolean(*b),
            Value::Number(n) => HostValue::Number(*n),
            Value::String(s) => HostValue::String(Rc::clone(s)),
            Value::Object(o) => match self.clip_of(*o) {
                Some(clip) => HostValue::Clip(clip),
                None => HostValue::Object(*o),
            },
        }
    }

    /// Convert a host value for the VM.
    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn from_host(&mut self, value: HostValue) -> Value {
        match value {
            HostValue::Undefined => Value::Undefined,
            HostValue::Null => Value::Null,
            HostValue::Boolean(b) => Value::Boolean(b),
            HostValue::Number(n) => Value::Number(n),
            HostValue::String(s) => Value::String(s),
            HostValue::Clip(clip) => Value::Object(self.clip_object(clip)),
            HostValue::Object(o) => Value::Object(o),
        }
    }

    /// Does this object itself (not its prototypes) have a special property with this name?
    fn has_special(&self, id: ObjectId, name: &str) -> bool {
        let object = self.heap.get(id);
        match &object.kind {
            Kind::Array(values) => {
                name == "length" || array_index(name).is_some_and(|i| i < values.len())
            }
            Kind::Boxed(_) => name == "length",
            Kind::Function(_) => name == "prototype",
            Kind::Clip(_) => {
                ClipProperty::from_name(name).is_some() || name == "_parent" || name == "_target"
            }
            Kind::Text(_) => {
                ClipProperty::from_name(name).is_some()
                    || ClipProperty::from_text_name(name).is_some()
                    || name == "_parent"
                    || name == "_target"
            }
            Kind::Stage => name == "width" || name == "height",
            Kind::Ordinary | Kind::Super { .. } => false,
        }
    }

    /// Does this object itself (not its prototypes) have this property?
    pub fn has_own_member(&self, id: ObjectId, name: &str) -> bool {
        name == "__proto__"
            || self.heap.get(id).props.get(name).is_some()
            || self.has_special(id, name)
    }

    /// Does this object or one of its prototypes have this property?
    pub fn has_member(&self, id: ObjectId, name: &str) -> bool {
        let mut current = Some(id);
        while let Some(object) = current {
            if self.has_own_member(object, name) {
                return true;
            }
            current = self.proto_of(object);
        }
        false
    }

    /// The value of a special property of this object, if it is one.
    pub(crate) fn get_special(&mut self, id: ObjectId, name: &str) -> Result<Option<Value>, Error> {
        let special = {
            let object = self.heap.get(id);
            match &object.kind {
                Kind::Array(values) => {
                    if name == "length" {
                        Special::Value(Value::from(values.len()))
                    } else if let Some(i) = array_index(name) {
                        Special::Value(values.get(i).cloned().unwrap_or_default())
                    } else {
                        Special::None
                    }
                }
                Kind::Boxed(s) if name == "length" => {
                    Special::Value(Value::from(s.chars().count()))
                }
                Kind::Function(_) if name == "prototype" && object.props.get(name).is_none() => {
                    Special::MakePrototype
                }
                Kind::Clip(clip) => Special::Clip(*clip, name.to_string(), false),
                Kind::Text(clip) => Special::Clip(*clip, name.to_string(), true),
                Kind::Stage => match name {
                    "width" => Special::Value(Value::from(self.stage_size.0)),
                    "height" => Special::Value(Value::from(self.stage_size.1)),
                    _ => Special::None,
                },
                Kind::Super { base, .. } => Special::Super(*base),
                _ => Special::None,
            }
        };

        match special {
            Special::None => Ok(None),
            Special::Value(v) => Ok(Some(v)),
            Special::MakePrototype => Ok(Some(Value::Object(self.create_function_prototype(id)))),
            Special::Clip(clip, name, text) => self.clip_get_special(clip, &name, text),
            Special::Super(base) => {
                // super looks everything up on the prototype of the base
                let proto = base.and_then(|b| self.proto_of(b));
                match proto {
                    Some(p) => Ok(Some(self.get_member(p, name)?)),
                    None => Ok(Some(Value::Undefined)),
                }
            }
        }
    }

    fn clip_get_special(
        &mut self,
        clip: ClipId,
        name: &str,
        text: bool,
    ) -> Result<Option<Value>, Error> {
        if name == "_target" {
            return Ok(Some(Value::from(self.clip_target_path(clip))));
        }
        if name == "_parent" {
            let value = match self.host.clip_parent(clip) {
                Some(parent) => Value::Object(self.clip_object(parent)),
                None => Value::Undefined,
            };
            return Ok(Some(value));
        }
        let prop = ClipProperty::from_name(name)
            .or_else(|| text.then(|| ClipProperty::from_text_name(name)).flatten());
        if let Some(prop) = prop {
            let value = self.host.clip_get(clip, prop);
            return Ok(Some(self.from_host(value)));
        }
        Ok(None)
    }

    /// Assign to a special property. Returns false if this is not one.
    pub(crate) fn set_special(
        &mut self,
        id: ObjectId,
        name: &str,
        value: &Value,
    ) -> Result<bool, Error> {
        let target = {
            let object = self.heap.get(id);
            match &object.kind {
                Kind::Array(_) if name == "length" => SpecialTarget::ArrayLength,
                Kind::Array(_) => {
                    array_index(name).map_or(SpecialTarget::None, SpecialTarget::ArrayIndex)
                }
                Kind::Clip(clip) | Kind::Text(clip) => {
                    if name == "_parent" || name == "_target" {
                        SpecialTarget::Clip(*clip, None)
                    } else {
                        let is_text = matches!(object.kind, Kind::Text(_));
                        let prop = ClipProperty::from_name(name).or_else(|| {
                            is_text
                                .then(|| ClipProperty::from_text_name(name))
                                .flatten()
                        });
                        match prop {
                            Some(prop) => SpecialTarget::Clip(*clip, Some(prop)),
                            None => SpecialTarget::None,
                        }
                    }
                }
                _ => SpecialTarget::None,
            }
        };

        match target {
            SpecialTarget::None => Ok(false),
            SpecialTarget::ArrayLength => {
                let n = self.to_number(value)?;
                if !n.is_nan() && n >= 0.0 {
                    if let Kind::Array(values) = &mut self.heap.get_mut(id).kind {
                        values.resize((n as usize).min(MAX_ARRAY_LENGTH), Value::Undefined);
                    }
                }
                Ok(true)
            }
            SpecialTarget::ArrayIndex(i) => {
                if i < MAX_ARRAY_LENGTH {
                    if let Kind::Array(values) = &mut self.heap.get_mut(id).kind {
                        if i >= values.len() {
                            values.resize(i + 1, Value::Undefined);
                        }
                        values[i] = value.clone();
                    }
                }
                Ok(true)
            }
            SpecialTarget::Clip(_, None) => {
                // The target path and the parent are read-only; writes are ignored
                Ok(true)
            }
            SpecialTarget::Clip(clip, Some(prop)) => {
                let hint_number = !matches!(
                    prop,
                    ClipProperty::Name
                        | ClipProperty::Url
                        | ClipProperty::DropTarget
                        | ClipProperty::Text
                        | ClipProperty::HtmlText
                        | ClipProperty::AutoSize
                );
                let primitive = self.to_primitive(value, hint_number)?;
                let host_value = self.host_value(&primitive);
                if self.tracing() && matches!(prop, ClipProperty::Text | ClipProperty::HtmlText) {
                    let path = self.clip_target_path(clip);
                    let shown = self.trace_value(&primitive);
                    self.trace_line(&format!("set {path}.{name} = {shown}"));
                }
                self.host.clip_set(clip, prop, host_value);
                Ok(true)
            }
        }
    }

    /// Get a property, searching the prototype chain and calling getters.
    /// Undefined if it does not exist (or `__resolve` does not provide it).
    pub fn get_member(&mut self, id: ObjectId, name: &str) -> Result<Value, Error> {
        if let Some(value) = self.lookup(id, name)? {
            return Ok(value);
        }
        // WORKAROUND, not the root cause: a button behaviour's `enabled` is set false by Disable()
        // and true by Enable(), and in the start menu Enable() never runs for the buttons, so the
        // roll-over sweep saw undefined and never highlighted them. Until that call is traced, an
        // unset `enabled` on a roll-over button reads as true.
        if name == "enabled" && self.lookup(id, "m_bRollOverEnabled")?.is_some() {
            return Ok(Value::Boolean(true));
        }
        // A movie clip's `enabled` is true until a script sets it (Flash's default). The HUD's portraits never set
        // it, and their hit area checks `host.enabled` before calling `onRollOverHitArea`, so without the default the
        // rollover never reached the portrait (pass 230: `GameModeExplore.GUITargetedPlayer` stayed unset, and a
        // press on a portrait did not select the member).
        if name == "enabled" && matches!(self.heap.get(id).kind, Kind::Clip(_)) {
            return Ok(Value::Boolean(true));
        }

        // __resolve is called for properties that don't exist
        if name != "__resolve" {
            let resolve = self.lookup(id, "__resolve")?.and_then(|v| v.as_object());
            if let Some(resolve) = resolve {
                if kind_is_function(&self.heap.get(resolve).kind) {
                    return self.call_function(
                        resolve,
                        Value::Object(id),
                        &[Value::from(name)],
                        None,
                    );
                }
            }
        }

        Ok(Value::Undefined)
    }

    /// Find a property on the chain starting at `receiver`. Getters run with `receiver` as `this`.
    pub(crate) fn lookup(
        &mut self,
        receiver: ObjectId,
        name: &str,
    ) -> Result<Option<Value>, Error> {
        let mut current = Some(receiver);
        while let Some(id) = current {
            if name == "__proto__" {
                return Ok(Some(match self.proto_of(id) {
                    Some(p) => Value::Object(p),
                    None => Value::Null,
                }));
            }

            if let Some(value) = self.get_special(id, name)? {
                return Ok(Some(value));
            }

            let object = self.heap.get(id);
            if let Some(prop) = object.props.get(name) {
                if let Some(getter) = prop.getter {
                    return self
                        .call_function(getter, Value::Object(receiver), &[], None)
                        .map(Some);
                }
                return Ok(Some(prop.value.clone()));
            }

            current = object.proto;
        }
        Ok(None)
    }

    /// Set a property. Watchers, setters and read-only flags are honoured.
    pub fn set_member(&mut self, id: ObjectId, name: &str, value: Value) -> Result<(), Error> {
        let mut value = value;

        let watcher = self
            .heap
            .get(id)
            .watchers
            .iter()
            .find(|w| &*w.name == name)
            .map(|w| (w.callback, w.user_data.clone()));
        if let Some((Some(callback), user_data)) = watcher {
            // A watcher can change the value being set
            let current = self.get_member(id, name)?;
            let args = [Value::from(name), current, value, user_data];
            value = self.call_function(callback, Value::Object(id), &args, None)?;
        }

        if name == "__proto__" {
            self.set_prototype(id, value.as_object());
            return Ok(());
        }

        if self.set_special(id, name, &value)? {
            return Ok(());
        }

        // A setter on the prototype chain, or a read-only property, decides what happens
        let mut current = Some(id);
        while let Some(object) = current {
            let obj = self.heap.get(object);
            if let Some(prop) = obj.props.get(name) {
                let (setter, has_getter, flags) = (prop.setter, prop.getter.is_some(), prop.flags);
                if setter.is_some() || has_getter {
                    if let Some(setter) = setter {
                        self.call_function(setter, Value::Object(id), &[value], None)?;
                    }
                    return Ok(());
                }
                if object == id && flags & READ_ONLY != 0 {
                    return Ok(());
                }
                break;
            }
            current = obj.proto;
        }

        let flags = self.heap.get(id).props.get(name).map_or(0, |p| p.flags);
        self.define_member(id, name, value, flags);
        Ok(())
    }

    /// Change the prototype, refusing cycles.
    pub fn set_prototype(&mut self, id: ObjectId, proto: Option<ObjectId>) {
        let mut p = proto;
        while let Some(x) = p {
            if x == id {
                return;
            }
            p = self.proto_of(x);
        }
        self.heap.get_mut(id).proto = proto;
    }

    /// Set a property directly on this object, ignoring setters, read-only flags and watchers.
    pub fn define_member(&mut self, id: ObjectId, name: &str, value: Value, flags: u8) {
        let prop = self.heap.get_mut(id).props.entry(name);
        prop.value = value;
        prop.getter = None;
        prop.setter = None;
        prop.flags = flags;
    }

    /// Delete an own property. False if it doesn't exist or can't be deleted.
    pub fn delete_member(&mut self, id: ObjectId, name: &str) -> bool {
        if let Kind::Array(values) = &mut self.heap.get_mut(id).kind {
            if let Some(i) = array_index(name) {
                if i < values.len() {
                    values[i] = Value::Undefined;
                }
                return true;
            }
        }

        let object = self.heap.get_mut(id);
        match object.props.get(name) {
            None => false,
            Some(prop) if prop.flags & DONT_DELETE != 0 => false,
            Some(_) => object.props.remove(name),
        }
    }

    /// Add a getter/setter property (Object.addProperty()).
    pub fn add_property(
        &mut self,
        id: ObjectId,
        name: &str,
        getter: Option<ObjectId>,
        setter: Option<ObjectId>,
    ) {
        self.define_member(id, name, Value::Undefined, 0);
        let prop = self.heap.get_mut(id).props.entry(name);
        prop.getter = getter;
        prop.setter = setter;
    }

    /// Change the flags of one property (ASSetPropFlags()).
    pub fn set_flags(&mut self, id: ObjectId, name: &str, set: u8, clear: u8) {
        if let Some(prop) = self.heap.get_mut(id).props.get_mut(name) {
            prop.flags = (prop.flags & !clear) | set;
        }
    }

    /// Change the flags of all own properties.
    pub fn set_all_flags(&mut self, id: ObjectId, set: u8, clear: u8) {
        let object = self.heap.get_mut(id);
        for i in 0..object.props.entries.len() {
            let prop = &mut object.props.entries[i].1;
            prop.flags = (prop.flags & !clear) | set;
        }
    }

    /// The names enumerated by for..in: own and inherited, most recently added first.
    pub fn slots(&self, id: ObjectId) -> Vec<Rc<str>> {
        let mut out = Vec::new();
        let mut seen: HashSet<Rc<str>> = HashSet::new();

        let mut current = Some(id);
        while let Some(object) = current {
            let obj = self.heap.get(object);
            for (name, prop) in obj.props.iter().rev() {
                if seen.insert(Rc::clone(name)) && prop.flags & DONT_ENUM == 0 {
                    out.push(Rc::clone(name));
                }
            }
            current = obj.proto;
        }

        if let Kind::Array(values) = &self.heap.get(id).kind {
            for (i, value) in values.iter().enumerate().rev() {
                if !value.is_undefined() {
                    out.push(Rc::from(i.to_string()));
                }
            }
        }

        out
    }

    /// The object on the chain from `id` that owns this property.
    pub fn find_owner(&self, id: ObjectId, name: &str) -> Option<ObjectId> {
        let mut current = Some(id);
        while let Some(object) = current {
            if self.heap.get(object).props.get(name).is_some() || self.has_special(object, name) {
                return Some(object);
            }
            current = self.proto_of(object);
        }
        None
    }

    /// instanceof: is the prototype of `constructor` on the prototype chain of `id`?
    pub fn is_instance_of(
        &mut self,
        id: ObjectId,
        constructor: Option<ObjectId>,
    ) -> Result<bool, Error> {
        let Some(constructor) = constructor else {
            return Ok(false);
        };
        let Some(prototype) = self.get_member(constructor, "prototype")?.as_object() else {
            return Ok(false);
        };

        let mut p = self.proto_of(id);
        while let Some(x) = p {
            if x == prototype {
                return Ok(true);
            }
            p = self.proto_of(x);
        }
        Ok(false)
    }

    /// Object.watch(): call `callback` whenever the property is set.
    pub fn watch(
        &mut self,
        id: ObjectId,
        name: &str,
        callback: Option<ObjectId>,
        user_data: Value,
    ) {
        let object = self.heap.get_mut(id);
        object.watchers.retain(|w| &*w.name != name);
        object.watchers.push(Watcher {
            name: Rc::from(name),
            callback,
            user_data,
        });
    }

    /// Object.unwatch().
    pub fn unwatch(&mut self, id: ObjectId, name: &str) -> bool {
        let object = self.heap.get_mut(id);
        let before = object.watchers.len();
        object.watchers.retain(|w| &*w.name != name);
        object.watchers.len() != before
    }
}

/// The text of a host value, for host values that are meant to be strings.
fn host_text(value: HostValue) -> String {
    match value {
        HostValue::String(s) => s.to_string(),
        HostValue::Number(n) => super::value::number_to_string(n, 10),
        HostValue::Boolean(b) => b.to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names that share a prefix and a length (the HUD's `Party.Members.N.Stats...` tokens) are all found,
    /// keep their insertion order, and are gone once removed, with the multiplicative hasher.
    #[test]
    fn properties_find_names_that_differ_in_one_byte() {
        let mut props = Properties::default();
        for i in 0..500 {
            props
                .entry(&format!("Party.Members.{i}.PortraitLevelUp"))
                .flags = (i % 251) as u8;
        }
        for i in 0..500 {
            let found = props.get(&format!("Party.Members.{i}.PortraitLevelUp"));
            assert_eq!(found.map(|p| p.flags), Some((i % 251) as u8));
        }
        assert!(props.get("Party.Members.500.PortraitLevelUp").is_none());
        assert!(props.remove("Party.Members.7.PortraitLevelUp"));
        assert!(props.get("Party.Members.7.PortraitLevelUp").is_none());
        assert!(props.get("Party.Members.8.PortraitLevelUp").is_some());
        assert_eq!(props.iter().count(), 499);
        assert_eq!(
            &**props.iter().next().unwrap().0,
            "Party.Members.0.PortraitLevelUp"
        );
    }
}
