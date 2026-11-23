//! The ActionScript 1/2 virtual machine (AVM1).
//!
//! A [`Vm`] owns one global object, one root timeline and every object it creates. Objects live in
//! an arena and are referred to by [`ObjectId`]. The display list is not part of the VM: the VM
//! talks to the host through the [`MovieHost`] trait, and movie clips are opaque [`ClipId`]s.
//!
//! Garbage is only collected by [`Vm::collect_garbage`], which the host calls between script
//! executions. Objects the host keeps hold of must be [`Vm::pin`]ned first.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::rc::Rc;

use thiserror::Error as ThisError;

mod convert;
mod function;
pub mod host;
mod interp;
mod object;
mod scope;
mod value;

mod builtins;

pub use function::{Code, Function, NativeFn, NativeFunction, Param, ScriptFunction};
pub use host::{ClipId, ClipProperty, FrameCall, HostValue, MovieHost, NullHost};
pub use interp::Bytecode;
pub use object::{ObjectId, DONT_DELETE, DONT_ENUM, READ_ONLY};
pub use value::{number_to_string, string_to_number, Value};

use object::{Heap, Kind, Object, Properties};

/// An error from running ActionScript.
#[derive(Debug, Clone, ThisError)]
pub enum Error {
    /// An exception thrown by script code and not caught.
    #[error("uncaught ActionScript exception")]
    Thrown(Value),
    /// The bytecode is malformed.
    #[error("malformed ActionScript bytecode: {0}")]
    Malformed(&'static str),
    /// A class or function that the host asked for does not exist.
    #[error("ActionScript class or function \"{0}\" does not exist")]
    NotFound(String),
    /// The frame's step budget ran out: a loop or a re-entrant call chain that does not end. The rest of the
    /// frame's script is cut (the frame goes on). The text is fixed, so a movie that hits it every frame is
    /// reported once.
    #[error(
        "ActionScript step budget of the frame exhausted; the rest of the frame's script is cut"
    )]
    Budget,
}

/// The actions a frame may run before its script is cut (see [`Error::Budget`]). A frame of a real movie runs
/// far fewer; a loop that never ends hits it within a frame's time.
pub const DEFAULT_STEP_LIMIT: u64 = 2_000_000;

/// The most bytes of the AS call trace (ORIGINS_AS_TRACE) written per movie. A trace of a loop grows without bound, so it
/// stops at this size, with one line saying so.
pub const TRACE_LIMIT: u64 = 256 << 20;

/// Where the trace of the movie `name` goes. A directory gets a file of the movie's own (`name.trace`:
/// created the first time in the process, appended to when the movie is opened again); any other path
/// is one file shared by every movie, created once per process, each line prefixed `[name] `. Files
/// are opened for appending, so no movie truncates what another wrote.
pub fn trace_sink(path: &std::path::Path, name: &str) -> Option<Box<dyn Write>> {
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};

    struct Prefixed(std::fs::File, String);
    impl Write for Prefixed {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            // one write, so lines of two movies never split
            let mut line = self.1.clone().into_bytes();
            line.extend_from_slice(buf);
            self.0.write_all(&line)?;
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    // the files this process created (and so truncated) already
    static CREATED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let mut created = CREATED.get_or_init(Default::default).lock().ok()?;
    let (file, prefix) = if path.is_dir() {
        (path.join(format!("{name}.trace")), None)
    } else {
        (path.to_path_buf(), Some(format!("[{name}] ")))
    };
    let fresh = created.insert(file.clone());
    let handle = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .truncate(false)
        .open(&file)
        .ok()?;
    if fresh {
        handle.set_len(0).ok()?;
    }
    Some(match prefix {
        Some(prefix) => Box::new(Prefixed(handle, prefix)),
        None => Box::new(handle),
    })
}

/// Objects allocated between two collections of the heap (see `Vm::collect_garbage`).
const GC_ALLOCATIONS: usize = 512;

/// The most distinct missing method calls kept (see [`Vm::missing_methods`]).
const MISSING_LIMIT: usize = 256;

/// A setInterval() / setTimeout() timer.
#[derive(Clone)]
pub(crate) struct Interval {
    function: Option<ObjectId>,
    object: Option<ObjectId>,
    method: Rc<str>,
    args: Vec<Value>,
    interval: u32,
    next: u32,
    repeat: bool,
}

/// An ActionScript virtual machine.
pub struct Vm {
    pub(crate) heap: Heap,
    pub(crate) host: Box<dyn MovieHost>,
    pub(crate) prototypes: HashMap<String, ObjectId>,
    pub(crate) global: ObjectId,
    pub(crate) root: ObjectId,
    pub(crate) stage: ObjectId,
    pub(crate) stage_size: (u32, u32),
    pub(crate) clips: HashMap<ClipId, ObjectId>,
    registered_classes: HashMap<String, ObjectId>,
    intervals: BTreeMap<u32, Interval>,
    next_interval: u32,
    keys_down: HashSet<u32>,
    /// The clip under the mouse, as the host last found it: what Mouse.getTopMostEntity returns.
    mouse_target: Option<ObjectId>,
    /// The object that has the keyboard focus (`Selection.setFocus`), a text field for typing.
    focus: Option<ObjectId>,
    last_key_code: u32,
    last_key_ascii: u32,
    start_time: u32,
    stop_flag: bool,
    return_value: Value,
    pub(crate) call_depth: u32,
    /// Nonzero while code is running. Garbage is only collected when this is zero.
    pub(crate) active: u32,
    pinned: Vec<ObjectId>,
    rng: u32,
    /// The actions run since the frame began (see [`Vm::begin_frame`]), and the budget they may not pass.
    pub(crate) steps: u64,
    pub(crate) step_limit: u64,
    /// The AS call trace, if ORIGINS_AS_TRACE names a file (see [`Vm::trace_call`]).
    trace: Option<Box<dyn Write>>,
    /// Only the trace lines containing this text are written (ORIGINS_AS_TRACE_FILTER).
    trace_filter: Option<String>,
    /// Bytes written to the trace, and whether it was cut at [`TRACE_LIMIT`].
    trace_bytes: u64,
    trace_cut: bool,
    trace_limit: u64,
    /// The method calls that found no method, as `object.method` (see [`Vm::missing_methods`]).
    missing: Vec<String>,
}

impl Vm {
    /// Create a VM with the built-in classes, talking to this host.
    pub fn new(host: impl MovieHost + 'static) -> Vm {
        Vm::with_host(Box::new(host))
    }

    /// Create a VM with the built-in classes, talking to this boxed host.
    pub fn with_host(host: Box<dyn MovieHost>) -> Vm {
        let mut heap = Heap::default();
        let raw = |proto: Option<ObjectId>, kind: Kind| Object {
            proto,
            props: Properties::default(),
            kind,
            watchers: Vec::new(),
        };

        // The two roots of the object model have to exist before anything can be created
        let object_proto = heap.alloc(raw(None, Kind::Ordinary));
        let function_proto = heap.alloc(raw(Some(object_proto), Kind::Ordinary));
        let global = heap.alloc(raw(Some(object_proto), Kind::Ordinary));
        let stage = heap.alloc(raw(Some(object_proto), Kind::Stage));
        let root = heap.alloc(raw(None, Kind::Clip(ClipId::ROOT)));

        let mut prototypes = HashMap::new();
        prototypes.insert("Object".to_string(), object_proto);
        prototypes.insert("Function".to_string(), function_proto);

        let mut clips = HashMap::new();
        clips.insert(ClipId::ROOT, root);

        let mut vm = Vm {
            heap,
            host,
            prototypes,
            global,
            root,
            stage,
            stage_size: (0, 0),
            clips,
            registered_classes: HashMap::new(),
            intervals: BTreeMap::new(),
            next_interval: 1,
            keys_down: HashSet::new(),
            mouse_target: None,
            focus: None,
            last_key_code: 0,
            last_key_ascii: 0,
            start_time: 0,
            stop_flag: false,
            return_value: Value::Undefined,
            call_depth: 0,
            active: 0,
            pinned: Vec::new(),
            rng: 0x2545_F491,
            steps: 0,
            step_limit: DEFAULT_STEP_LIMIT,
            trace: None,
            trace_filter: None,
            trace_bytes: 0,
            trace_cut: false,
            trace_limit: TRACE_LIMIT,
            missing: Vec::new(),
        };

        vm.install_builtins();

        vm.object_mut(root).proto = vm.prototype("MovieClip");
        vm.define_member(global, "_global", Value::Object(global), DONT_ENUM);
        vm
    }

    /// The host, to call back into the display list.
    pub fn host_mut(&mut self) -> &mut dyn MovieHost {
        &mut *self.host
    }

    /// The global object (_global).
    pub fn global(&self) -> ObjectId {
        self.global
    }

    /// The root timeline (_root / _level0).
    pub fn root(&self) -> ObjectId {
        self.root
    }

    /// Make the clip the root timeline.
    pub fn set_root(&mut self, clip: ClipId) {
        self.root = self.clip_object(clip);
    }

    /// The Stage object.
    pub fn stage(&self) -> ObjectId {
        self.stage
    }

    /// Visible dimensions reported by Stage.width and Stage.height.
    pub fn stage_size(&self) -> (u32, u32) {
        self.stage_size
    }

    /// Set the size of the stage.
    pub fn set_stage_size(&mut self, width: u32, height: u32) {
        self.stage_size = (width, height);
    }

    /// The class registered with Object.registerClass() under this name.
    pub fn registered_class(&self, name: &str) -> Option<ObjectId> {
        self.registered_classes.get(name).copied()
    }

    /// Does this global or root variable exist?
    pub fn has_variable(&self, name: &str) -> bool {
        self.has_member(self.root, name) || self.has_member(self.global, name)
    }

    /// Set a global (or root) variable.
    pub fn set_variable(&mut self, name: &str, value: Value) -> Result<(), Error> {
        let target = self.root;
        self.set_member(target, name, value)
    }

    /// Set a member of `_global`.
    pub fn set_global(&mut self, name: &str, value: Value) -> Result<(), Error> {
        let target = self.global;
        self.set_member(target, name, value)
    }

    /// Get a variable, or a dotted path ("a.b.c") starting at the root or the globals.
    pub fn get_variable(&mut self, name: &str) -> Result<Value, Error> {
        let path: Vec<&str> = name.split('.').collect();

        let mut current = Value::Object(self.global);
        if !path.is_empty() && self.has_member(self.root, path[0]) {
            current = Value::Object(self.root);
        }

        for element in path {
            let Some(object) = current.as_object() else {
                return Ok(Value::Undefined);
            };
            current = match element {
                "_root" | "_level0" => Value::Object(self.root),
                "_global" => Value::Object(self.global),
                _ => self.get_member(object, element)?,
            };
        }
        Ok(current)
    }

    /// Is the AS call trace on?
    pub(crate) fn tracing(&self) -> bool {
        self.trace.is_some()
    }

    /// Write one line to the AS call trace, indented by the call depth.
    pub(crate) fn trace_line(&mut self, line: &str) {
        if self.trace_cut {
            return;
        }
        if self
            .trace_filter
            .as_deref()
            .is_some_and(|filter| !line.contains(filter))
        {
            return;
        }
        let indent = "  ".repeat(self.call_depth as usize);
        let text = format!("{indent}{line}\n");
        if self.trace_bytes + text.len() as u64 > self.trace_limit {
            self.trace_cut = true;
            if let Some(out) = self.trace.as_mut() {
                let _ = out
                    .write_all(format!("(trace cut at {} bytes)\n", self.trace_limit).as_bytes());
            }
            eprintln!(
                "warning: the AS trace (ORIGINS_AS_TRACE) reached {} bytes and stops",
                self.trace_limit
            );
            return;
        }
        if let Some(out) = self.trace.as_mut() {
            let _ = out.write_all(text.as_bytes());
            self.trace_bytes += text.len() as u64;
        }
    }

    /// Start a frame: the steps run so far stop counting against the budget (see [`Error::Budget`]).
    pub fn begin_frame(&mut self) {
        self.steps = 0;
    }

    /// Set the budget of actions per frame (the default is [`DEFAULT_STEP_LIMIT`]).
    pub fn set_step_limit(&mut self, limit: u64) {
        self.step_limit = limit;
    }

    /// Keep only the trace lines that contain `filter` (None keeps all).
    pub fn set_trace_filter(&mut self, filter: Option<String>) {
        self.trace_filter = filter;
    }

    /// Turn the AS call trace on for the movie `name`, as the environment says (see [`trace_sink`]):
    /// ORIGINS_AS_TRACE names a directory (one `name.trace` per movie) or a file (every movie, with a
    /// `[name]` prefix on each line), ORIGINS_AS_TRACE_MOVIE keeps the movies whose name contains the
    /// text, ORIGINS_AS_TRACE_FILTER keeps the lines that contain it.
    pub fn trace_from_env(&mut self, name: &str) {
        let Some(path) = std::env::var_os("ORIGINS_AS_TRACE") else {
            return;
        };
        let movie = std::env::var("ORIGINS_AS_TRACE_MOVIE").ok();
        if movie.as_deref().is_some_and(|m| !name.contains(m)) {
            return;
        }
        if let Some(out) = trace_sink(std::path::Path::new(&path), name) {
            self.trace = Some(out);
            self.trace_filter = std::env::var("ORIGINS_AS_TRACE_FILTER").ok();
        }
    }

    /// Send the AS call trace to `out`, at most `limit` bytes, instead of the ORIGINS_AS_TRACE file.
    pub fn set_trace(&mut self, out: Box<dyn Write>, limit: u64) {
        self.trace = Some(out);
        self.trace_bytes = 0;
        self.trace_cut = false;
        self.trace_limit = limit;
    }

    /// A short description of a value for the trace. Does not run script code.
    pub(crate) fn trace_value(&mut self, value: &Value) -> String {
        match value {
            Value::Undefined => "undefined".to_string(),
            Value::Null => "null".to_string(),
            Value::Boolean(b) => b.to_string(),
            Value::Number(n) => number_to_string(*n, 10).to_string(),
            Value::String(s) => format!("{s:?}"),
            Value::Object(o) => match self.clip_of(*o) {
                Some(clip) => self.clip_target_path(clip),
                None if self.is_function(*o) => "[function]".to_string(),
                None => "[object]".to_string(),
            },
        }
    }

    /// Trace a call of `name` on `this` with `args`. `kind` says what kind of call it is.
    pub(crate) fn trace_call(&mut self, kind: &str, name: &str, this: &Value, args: &[Value]) {
        if !self.tracing() {
            return;
        }
        let this = self.trace_value(this);
        let args: Vec<String> = args.iter().map(|a| self.trace_value(a)).collect();
        self.trace_line(&format!(
            "{kind} {name} this={this} args=[{}]",
            args.join(", ")
        ));
    }

    /// Write a call-trace line for a call the host makes into script.
    fn trace_host_call(&mut self, object: ObjectId, name: &str, args: &[Value]) {
        if self.tracing() {
            self.trace_call("host", name, &Value::Object(object), args);
        }
    }

    /// Call a global function by name, with the global object as `this`.
    pub fn call_global(&mut self, name: &str, args: &[Value]) -> Result<Value, Error> {
        let function = self.get_variable(name)?.as_object();
        if self.tracing() {
            let global = Value::Object(self.global);
            self.trace_call("host-global", name, &global, args);
        }
        match function {
            Some(f) if matches!(self.object(f).kind, Kind::Function(_)) => {
                let global = self.global;
                let result = self.call_function(f, Value::Object(global), args, None)?;
                self.return_value = result.clone();
                Ok(result)
            }
            _ => Err(Error::NotFound(name.to_string())),
        }
    }

    /// Call a method of an object, with the object as `this`. Undefined if there is no such method (it is
    /// then recorded, see [`Vm::missing_methods`]). The result is also stored as the return value (see
    /// [`Vm::return_value`]).
    pub fn call_method(
        &mut self,
        object: ObjectId,
        name: &str,
        args: &[Value],
    ) -> Result<Value, Error> {
        let label = self.trace_value(&Value::Object(object));
        self.call_method_labelled(object, Some(&label), name, args)
    }

    /// Call an optional event handler (onLoad, onPress, a listener's method): Undefined, and no record in
    /// [`Vm::missing_methods`], if the object has no such method, which is the normal case.
    pub(crate) fn call_handler(
        &mut self,
        object: ObjectId,
        name: &str,
        args: &[Value],
    ) -> Result<Value, Error> {
        self.call_method_labelled(object, None, name, args)
    }

    /// Call the method `name` of the object at the dotted `path` (see [`Vm::get_variable`]), with the object as
    /// `this`. A missing method is recorded as `path.name`. Undefined if the method is missing.
    pub fn call_path(&mut self, path: &str, name: &str, args: &[Value]) -> Result<Value, Error> {
        let Value::Object(object) = self.get_variable(path)? else {
            self.note_missing(format!("{path}.{name} (no object)"));
            return Ok(Value::Undefined);
        };
        self.call_method_labelled(object, Some(path), name, args)
    }

    fn call_method_labelled(
        &mut self,
        object: ObjectId,
        label: Option<&str>,
        name: &str,
        args: &[Value],
    ) -> Result<Value, Error> {
        let owner = self.find_owner(object, name);
        let method = self.get_member(object, name)?.as_object();
        self.trace_host_call(object, name, args);
        let result = match method {
            Some(f) if matches!(self.object(f).kind, Kind::Function(_)) => {
                self.call_function(f, Value::Object(object), args, owner)?
            }
            _ => {
                if let Some(label) = label {
                    self.note_missing(format!("{label}.{name}"));
                }
                return Ok(Value::Undefined);
            }
        };
        self.return_value = result.clone();
        Ok(result)
    }

    /// Remember a method call that found no method, once per name (at most [`MISSING_LIMIT`] names).
    fn note_missing(&mut self, label: String) {
        if self.missing.len() < MISSING_LIMIT && !self.missing.contains(&label) {
            self.missing.push(label);
        }
    }

    /// The method calls that found no method since the VM was made, each once, as `object.method`. The GUI log
    /// writes them (ORIGINS_GUI_LOG): a call the movie makes on the wrong object is answered with Undefined.
    pub fn missing_methods(&self) -> &[String] {
        &self.missing
    }

    /// `new class(args...)`, for a class named by a (dotted) path.
    pub fn create_object(&mut self, class: &str, args: &[Value]) -> Result<Value, Error> {
        let constructor = self.get_variable(class)?.as_object();
        match constructor {
            Some(c) if matches!(self.object(c).kind, Kind::Function(_)) => self.construct(c, args),
            _ => Err(Error::NotFound(class.to_string())),
        }
    }

    /// The value returned by the last call made with [`Vm::call_method`] or [`Vm::call_global`].
    pub fn return_value(&self) -> Value {
        self.return_value.clone()
    }

    /// Set the flag that stop() sets. Returns the old value, and clears it.
    pub fn take_stop_flag(&mut self) -> bool {
        std::mem::take(&mut self.stop_flag)
    }

    /// Start the AVM clock (getTimer() counts from here).
    pub fn start_timer(&mut self) {
        self.start_time = self.host.time_ms();
    }

    /// Milliseconds since [`Vm::start_timer`].
    pub fn time(&mut self) -> u32 {
        self.host.time_ms().wrapping_sub(self.start_time)
    }

    /// Run the due setInterval() and setTimeout() functions. Call this regularly.
    pub fn update_intervals(&mut self) {
        let now = self.time();
        let due: Vec<u32> = self
            .intervals
            .iter()
            .filter(|(_, interval)| interval.next <= now)
            .map(|(id, _)| *id)
            .collect();

        for id in due {
            let Some(interval) = self.intervals.get(&id).cloned() else {
                continue;
            };

            if interval.repeat {
                if let Some(i) = self.intervals.get_mut(&id) {
                    i.next = now.wrapping_add(interval.interval);
                }
            } else {
                self.intervals.remove(&id);
            }

            // Errors in timer functions are dropped, like the Flash player does
            let _ = if let Some(function) = interval.function {
                let global = self.global;
                self.call_function(function, Value::Object(global), &interval.args, None)
            } else if let Some(object) = interval.object {
                self.call_handler(object, &interval.method, &interval.args)
            } else {
                Ok(Value::Undefined)
            };
        }
    }

    /// Is this key currently pressed (for Key.isDown())? Keys use Flash key codes.
    pub fn is_key_down(&self, key_code: u32) -> bool {
        self.keys_down.contains(&key_code)
    }

    /// Set the object under the mouse, for Mouse.getTopMostEntity().
    pub fn set_mouse_target(&mut self, target: Option<ObjectId>) {
        self.mouse_target = target;
    }

    pub fn set_key_down(&mut self, key_code: u32, down: bool) {
        if down {
            self.keys_down.insert(key_code);
        } else {
            self.keys_down.remove(&key_code);
        }
    }

    /// Record the last key pressed (for Key.getCode() and Key.getAscii()).
    pub fn set_last_key(&mut self, key_code: u32, ascii: u32) {
        self.last_key_code = key_code;
        self.last_key_ascii = ascii;
    }

    /// Broadcast an event ("onKeyDown", "onMouseMove", ...) to the listeners of a global object
    /// (Key, Mouse, Selection, Stage).
    pub fn broadcast(&mut self, object: &str, event: &str, args: &[Value]) -> Result<(), Error> {
        let global = self.global;
        let Some(source) = self.get_member(global, object)?.as_object() else {
            return Ok(());
        };
        let Some(listeners) = self.get_member(source, "_listeners")?.as_object() else {
            return Ok(());
        };

        // Copy the list first, listeners might remove themselves
        let length = self.get_member(listeners, "length")?;
        let length = self.to_uint32(&length)?;
        let mut targets = Vec::new();
        for i in 0..length {
            if let Some(listener) = self.get_member(listeners, &i.to_string())?.as_object() {
                targets.push(listener);
            }
        }

        for listener in targets {
            self.call_handler(listener, event, args)?;
        }
        Ok(())
    }

    /// Keep an object alive across [`Vm::collect_garbage`], for objects the host holds on to.
    pub fn pin(&mut self, object: ObjectId) {
        self.pinned.push(object);
    }

    /// Undo one [`Vm::pin`].
    pub fn unpin(&mut self, object: ObjectId) {
        if let Some(i) = self.pinned.iter().position(|&o| o == object) {
            self.pinned.swap_remove(i);
        }
    }

    /// The number of live objects.
    pub fn object_count(&self) -> usize {
        self.heap.len()
    }

    /// Free every object that is not reachable from the VM's roots or from a pinned object.
    /// Does nothing while code is running.
    pub fn collect_garbage(&mut self) {
        if self.active > 0 {
            return;
        }
        // A sweep of the whole heap every frame cost about a tenth of a frame of a play. Objects
        // left unreachable are freed a few allocations later, which is bounded.
        if self.heap.allocated_since_collect() < GC_ALLOCATIONS {
            return;
        }

        let mut roots = vec![self.global, self.root, self.stage];
        roots.extend(self.prototypes.values().copied());
        roots.extend(self.clips.values().copied());
        roots.extend(self.registered_classes.values().copied());
        roots.extend(self.pinned.iter().copied());
        for interval in self.intervals.values() {
            roots.extend(interval.function);
            roots.extend(interval.object);
            roots.extend(interval.args.iter().filter_map(Value::as_object));
        }
        roots.extend(self.return_value.as_object());
        roots.extend(self.mouse_target);

        self.heap.collect(&roots);
    }

    /// A pseudo-random number, 32 bits (xorshift).
    pub(crate) fn random(&mut self) -> u32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        x
    }

    /// The fscommand() function: forwarded to the host. fscommand() can't return a value, so
    /// a value the host returns is also stored in `_root.fsc_retval`, which scripts read.
    pub(crate) fn fs_command(&mut self, command: &str, argument: &str) -> Value {
        if self.tracing() {
            let line = format!("fscommand {command} {argument:?}");
            self.trace_line(&line);
        }
        let result = self.host.fscommand(command, argument);
        // A command can answer with arrays too (the tactics lists, `fsc_retval` and `fsc_retval2`), stored under
        // `_root` as an ExternalInterface call's are (see the `external_call` builtin)
        for (path, items) in self.host.take_root_arrays() {
            let items = items.into_iter().map(|v| self.from_host(v)).collect();
            let array = self.new_array(items);
            let variable = path.strip_prefix("_root.").unwrap_or(&path);
            let _ = self.set_variable(variable, Value::Object(array));
        }
        if result == HostValue::Undefined {
            return Value::Undefined;
        }
        let value = self.from_host(result);
        let root = self.root;
        let _ = self.set_member(root, "fsc_retval", value.clone());
        value
    }

    /// Register a class with Object.registerClass().
    pub(crate) fn register_class_object(&mut self, name: &str, constructor: ObjectId) {
        if self.tracing() {
            let line = format!("registerClass {name}");
            self.trace_line(&line);
        }
        self.registered_classes
            .insert(name.to_string(), constructor);
        self.host.register_class(name, constructor);
    }

    /// The arguments of setInterval() / setTimeout(), as an interval. None if they are invalid.
    pub(crate) fn make_interval(
        &mut self,
        args: &[Value],
        repeat: bool,
    ) -> Result<Option<u32>, Error> {
        let mut interval = Interval {
            function: None,
            object: None,
            method: Rc::from(""),
            args: Vec::new(),
            interval: 0,
            next: 0,
            repeat,
        };

        let next = match args.first().and_then(Value::as_object) {
            Some(o) if matches!(self.object(o).kind, Kind::Function(_)) => {
                interval.function = Some(o);
                1
            }
            _ if args.len() >= 2 => {
                let Some(object) = args[0].as_object() else {
                    return Ok(None);
                };
                interval.object = Some(object);
                interval.method = self.to_string(&args[1])?;
                2
            }
            _ => return Ok(None),
        };

        if args.len() <= next {
            return Ok(None);
        }

        let ms = self.to_number(&args[next])?;
        interval.interval = if ms.is_nan() || ms < 1.0 {
            1
        } else {
            ms as u32
        };
        interval.next = self.time().wrapping_add(interval.interval);
        interval.args = args[next + 1..].to_vec();

        let id = self.next_interval;
        self.next_interval += 1;
        self.intervals.insert(id, interval);
        Ok(Some(id))
    }

    /// clearInterval() / clearTimeout().
    pub(crate) fn clear_interval(&mut self, id: u32) {
        self.intervals.remove(&id);
    }

    /// The object under the mouse, as set by the host.
    /// The object with the keyboard focus, if any.
    pub fn focus(&self) -> Option<ObjectId> {
        self.focus
    }

    /// Give the keyboard focus to `target` (or take it away): the old holder's `onKillFocus` and the new
    /// one's `onSetFocus` run, each with the other as the argument, and `Selection` listeners hear
    /// `onSetFocus(old, new)`.
    pub fn set_focus(&mut self, target: Option<ObjectId>) -> Result<(), Error> {
        let old = self.focus;
        if old == target {
            return Ok(());
        }
        self.focus = target;
        let as_value = |o: Option<ObjectId>| o.map_or(Value::Null, Value::Object);
        if let Some(old) = old {
            self.call_handler(old, "onKillFocus", &[as_value(target)])?;
        }
        if let Some(new) = target {
            self.call_handler(new, "onSetFocus", &[as_value(old)])?;
        }
        self.broadcast(
            "Selection",
            "onSetFocus",
            &[as_value(old), as_value(target)],
        )
    }

    pub(crate) fn mouse_target(&self) -> Option<ObjectId> {
        self.mouse_target
    }

    /// The key state, as set by the host.
    pub(crate) fn last_key(&self) -> (u32, u32) {
        (self.last_key_code, self.last_key_ascii)
    }
}
