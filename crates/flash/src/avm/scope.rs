//! Variables and paths: the scope chain, slash and dot paths, and calls of bytecode functions.

use super::function::{flags, ScriptFunction};
use super::interp::{Frame, MAX_CALL_DEPTH};
use super::object::{Kind, ObjectId, DONT_ENUM};
use super::value::Value;
use super::{Error, Vm};

/// Is this name a path (contains '/', ':' or '.')?
fn is_path(name: &str) -> bool {
    name.contains(['/', ':', '.'])
}

impl Vm {
    /// The timeline the frame's actions apply to: its target, or the root.
    pub(crate) fn scope_target(&self, f: &Frame) -> ObjectId {
        f.target.unwrap_or(self.root)
    }

    /// ASBuffer::getMember: a property of any value. Strings, numbers and booleans use their prototypes.
    pub(crate) fn get_value_member(&mut self, object: &Value, name: &str) -> Result<Value, Error> {
        match object {
            Value::Object(o) => self.get_member(*o, name),
            Value::String(s) => {
                if name == "length" {
                    return Ok(Value::from(s.chars().count()));
                }
                self.get_primitive_member("String", name)
            }
            Value::Number(_) => self.get_primitive_member("Number", name),
            Value::Boolean(_) => self.get_primitive_member("Boolean", name),
            _ => Ok(Value::Undefined),
        }
    }

    fn get_primitive_member(&mut self, class: &str, name: &str) -> Result<Value, Error> {
        match self.prototype(class) {
            Some(proto) => self.get_member(proto, name),
            None => Ok(Value::Undefined),
        }
    }

    /// Resolve one element of a path ("..", "_root", "this", or a property name).
    fn resolve_element(&mut self, f: &Frame, start: &Value, element: &str) -> Result<Value, Error> {
        if element.is_empty() || element == "." {
            return Ok(start.clone());
        }

        if element == ".." || element == "_parent" {
            let parent = start.as_object().and_then(|o| self.clip_parent_object(o));
            return Ok(parent.map_or(Value::Undefined, Value::Object));
        }

        if element == "_root" || element == "_level0" {
            return Ok(Value::Object(self.root));
        }

        if element == "_global" {
            return Ok(Value::Object(self.global));
        }

        if element == "this" {
            return Ok(if start.is_object() {
                start.clone()
            } else {
                f.this.clone()
            });
        }

        self.get_value_member(start, element)
    }

    /// The parent clip of a clip object, as an object.
    pub(crate) fn clip_parent_object(&mut self, object: ObjectId) -> Option<ObjectId> {
        let clip = self.clip_of(object)?;
        let parent = self.host.clip_parent(clip)?;
        Some(self.clip_object(parent))
    }

    /// Resolve a slash or dot path ("/a/b", "a.b", "../c") starting at `start`.
    pub(crate) fn resolve_path(
        &mut self,
        f: &Frame,
        start: Value,
        path: &str,
    ) -> Result<Value, Error> {
        let mut current = start;

        let mut rest = path;
        if let Some(stripped) = rest.strip_prefix('/') {
            current = Value::Object(self.root);
            rest = stripped;
        }

        let mut parts: Vec<&str> = Vec::new();
        for element in rest.split('/') {
            if element == ".." {
                parts.push(element);
            } else {
                parts.extend(element.split('.'));
            }
        }

        for part in parts {
            if part.is_empty() {
                continue;
            }
            current = self.resolve_element(f, &current, part)?;
            if current.is_nullish() {
                return Ok(Value::Undefined);
            }
        }

        Ok(current)
    }

    /// Look a name up on the scope chain.
    fn scope_variable(&mut self, f: &Frame, name: &str) -> Result<Value, Error> {
        match name {
            "this" => return Ok(f.this.clone()),
            "_global" => return Ok(Value::Object(self.global)),
            "_root" | "_level0" => return Ok(Value::Object(self.root)),
            _ => {}
        }

        for i in (0..f.scope.len()).rev() {
            let scope = f.scope[i];
            if self.has_member(scope, name) {
                return self.get_member(scope, name);
            }
        }

        if name == "_parent" {
            let target = self.scope_target(f);
            return Ok(self
                .clip_parent_object(target)
                .map_or(Value::Undefined, Value::Object));
        }

        Ok(Value::Undefined)
    }

    /// GetVariable: a name, or a path ("a.b", "/a/b", "path:name").
    pub(crate) fn frame_get_variable(&mut self, f: &Frame, name: &str) -> Result<Value, Error> {
        if !is_path(name) {
            return self.scope_variable(f, name);
        }

        // "path:variable"
        if let Some(colon) = name.rfind(':') {
            let path = &name[..colon];
            let variable = &name[colon + 1..];

            let object = if path.is_empty() {
                Value::Object(self.scope_target(f))
            } else {
                let start = Value::Object(self.scope_target(f));
                self.resolve_path(f, start, path)?
            };
            return self.get_value_member(&object, variable);
        }

        // "a.b.c": the first element is looked up on the scope chain
        if !name.starts_with('/') && !name.starts_with('.') && !name.contains('/') {
            let parts: Vec<&str> = name.split('.').collect();
            if parts.len() > 1 {
                let mut current = self.scope_variable(f, parts[0])?;
                for part in &parts[1..] {
                    current = self.resolve_element(f, &current, part)?;
                    if current.is_nullish() {
                        return Ok(Value::Undefined);
                    }
                }
                return Ok(current);
            }
        }

        let start = Value::Object(self.scope_target(f));
        self.resolve_path(f, start, name)
    }

    /// SetVariable: a name, or a path. Plain names are set on the innermost scope that has them.
    pub(crate) fn frame_set_variable(
        &mut self,
        f: &Frame,
        name: &str,
        value: Value,
    ) -> Result<(), Error> {
        if is_path(name) {
            let split = name
                .rfind(':')
                .or_else(|| name.rfind('.'))
                .or_else(|| name.rfind('/'));
            let (path, variable) = match split {
                Some(i) => (&name[..i], &name[i + 1..]),
                None => ("", name),
            };

            let object = if path.is_empty() {
                Value::Object(self.scope_target(f))
            } else if !path.starts_with('/') && !path.contains('/') {
                self.frame_get_variable(f, path)?
            } else {
                let start = Value::Object(self.scope_target(f));
                self.resolve_path(f, start, path)?
            };

            if let Some(o) = object.as_object() {
                self.set_member(o, variable, value)?;
            }
            return Ok(());
        }

        // Set on the innermost scope that has it, but not on _global
        for i in (1..f.scope.len()).rev() {
            let scope = f.scope[i];
            if self.has_member(scope, name) {
                return self.set_member(scope, name, value);
            }
        }

        // Otherwise it's created on the timeline the code belongs to
        let timeline = if f.scope.len() > 1 {
            f.scope[1]
        } else {
            self.scope_target(f)
        };
        self.set_member(timeline, name, value)
    }

    /// DefineLocal: in the activation object of a function, or else like SetVariable.
    pub(crate) fn define_local(
        &mut self,
        f: &Frame,
        name: &str,
        value: Value,
    ) -> Result<(), Error> {
        match f.activation {
            Some(activation) => {
                self.define_member(activation, name, value, 0);
                Ok(())
            }
            None => self.frame_set_variable(f, name, value),
        }
    }

    /// Run the body of a bytecode function: set up its frame, scope and arguments, then execute it.
    pub(crate) fn call_script(
        &mut self,
        func: ObjectId,
        script: &ScriptFunction,
        this: Value,
        args: &[Value],
        base: Option<ObjectId>,
    ) -> Result<Value, Error> {
        if self.call_depth >= MAX_CALL_DEPTH {
            return Ok(Value::Undefined);
        }

        self.call_depth += 1;
        self.active += 1;
        let result = self.call_script_body(func, script, this, args, base);
        self.active -= 1;
        self.call_depth -= 1;
        result
    }

    fn call_script_body(
        &mut self,
        func: ObjectId,
        script: &ScriptFunction,
        this: Value,
        args: &[Value],
        base: Option<ObjectId>,
    ) -> Result<Value, Error> {
        let mut f = Frame::new(script.code.clone(), script.constants.clone());

        f.target = script.target.filter(|&t| self.clip_of(t).is_some());
        f.original_target = f.target;
        f.this = this.clone();

        f.scope = script.scope.clone();
        if f.scope.is_empty() {
            f.scope.push(self.global);
            f.scope.push(self.root);
        }

        let activation = self.alloc(None, Kind::Ordinary);
        f.activation = Some(activation);
        f.scope.push(activation);

        // The arguments object, and the super object
        let arguments = self.new_array(args.to_vec());
        self.define_member(arguments, "callee", Value::Object(func), DONT_ENUM);

        let super_base = base.or_else(|| this.as_object().and_then(|o| self.proto_of(o)));
        let super_object = self.alloc(
            None,
            Kind::Super {
                this: this.clone(),
                base: super_base,
            },
        );

        let parent = match this.as_object().filter(|&o| self.clip_of(o).is_some()) {
            Some(clip) => self.clip_parent_object(clip),
            None => f.target.and_then(|t| self.clip_parent_object(t)),
        };

        if script.is_function2 {
            f.registers = vec![Value::Undefined; usize::from(script.num_registers.max(1))];

            // Preloaded values go into registers, in this order, starting at register 1
            let preloads = [
                (flags::PRELOAD_THIS, this),
                (flags::PRELOAD_ARGUMENTS, Value::Object(arguments)),
                (flags::PRELOAD_SUPER, Value::Object(super_object)),
                (flags::PRELOAD_ROOT, Value::Object(self.root)),
                (
                    flags::PRELOAD_PARENT,
                    parent.map_or(Value::Undefined, Value::Object),
                ),
                (flags::PRELOAD_GLOBAL, Value::Object(self.global)),
            ];
            let mut reg = 1;
            for (flag, value) in preloads {
                if script.flags & flag != 0 && reg < f.registers.len() {
                    f.registers[reg] = value;
                    reg += 1;
                }
            }

            if script.flags & flags::SUPPRESS_ARGS == 0
                && script.flags & flags::PRELOAD_ARGUMENTS == 0
            {
                self.define_member(activation, "arguments", Value::Object(arguments), 0);
            }
            if script.flags & flags::SUPPRESS_SUPER == 0 && script.flags & flags::PRELOAD_SUPER == 0
            {
                self.define_member(activation, "super", Value::Object(super_object), 0);
            }
        } else {
            f.registers = vec![Value::Undefined; 4];
            self.define_member(activation, "arguments", Value::Object(arguments), 0);
            self.define_member(activation, "super", Value::Object(super_object), 0);
        }

        for (i, param) in script.params.iter().enumerate() {
            let value = args.get(i).cloned().unwrap_or_default();
            if param.register != 0 && usize::from(param.register) < f.registers.len() {
                f.registers[usize::from(param.register)] = value;
            } else {
                self.define_member(activation, &param.name, value, 0);
            }
        }

        let start = script.code.start;
        self.execute(&mut f, start, start + script.code.length)?;
        Ok(f.return_value)
    }
}
