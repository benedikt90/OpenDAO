//! The String class. Indices and lengths count characters (code points), as in the Flash player.

use std::rc::Rc;

use super::arg;
use crate::avm::object::Kind;
use crate::avm::value::Value;
use crate::avm::{Error, Vm};

fn string_constructor(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    if args.is_empty() {
        return Ok(Value::from(""));
    }
    Ok(Value::String(vm.arg_string(args, 0)?))
}

fn string_construct(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    let value = if args.is_empty() {
        Rc::from("")
    } else {
        vm.arg_string(args, 0)?
    };
    let proto = vm.prototype("String");
    Ok(Value::Object(vm.alloc(proto, Kind::Boxed(value))))
}

/// The string a method works on: the value of a boxed String, or the string conversion of `this`.
fn this_string(vm: &mut Vm, this: &Value) -> Result<Rc<str>, Error> {
    if let Some(o) = this.as_object() {
        if let Kind::Boxed(s) = &vm.object(o).kind {
            return Ok(Rc::clone(s));
        }
    }
    vm.to_string(this)
}

/// ToInteger: NaN is 0, infinities are kept (the callers clamp them).
fn to_integer(d: f64) -> f64 {
    if d.is_nan() {
        0.0
    } else {
        d.trunc()
    }
}

/// Clamp an index into [0, len].
fn clamp_index(d: f64, len: usize) -> usize {
    let d = to_integer(d);
    if d <= 0.0 {
        0
    } else if d >= len as f64 {
        len
    } else {
        d as usize
    }
}

/// A possibly negative index, counted from the end, clamped into [0, len].
fn relative_index(d: f64, len: usize) -> usize {
    let mut d = to_integer(d);
    if d < 0.0 {
        d += len as f64;
        if d < 0.0 {
            d = 0.0;
        }
    }
    clamp_index(d, len)
}

fn substring(chars: &[char], from: usize, to: usize) -> String {
    chars[from..to].iter().collect()
}

fn find_forward(hay: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.len() > hay.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&i| hay[i..i + needle.len()] == *needle)
}

fn find_backward(hay: &[char], needle: &[char], start: usize) -> Option<usize> {
    if needle.len() > hay.len() {
        return None;
    }
    let start = start.min(hay.len() - needle.len());
    (0..=start)
        .rev()
        .find(|&i| hay[i..i + needle.len()] == *needle)
}

fn index_result(index: Option<usize>) -> Value {
    match index {
        Some(i) => Value::from(i),
        None => Value::from(-1.0),
    }
}

impl Vm {
    pub(crate) fn install_string(&mut self) {
        let object_proto = self.prototype("Object");
        let proto = self.alloc(object_proto, Kind::Boxed(Rc::from("")));
        let constructor = self.native(string_constructor, Some(string_construct), "String");
        self.make_class("String", constructor, proto);

        self.method(proto, "charAt", |vm, this, args, _| {
            let chars: Vec<char> = this_string(vm, &this)?.chars().collect();
            let pos = to_integer(vm.arg_number(args, 0)?);
            if pos < 0.0 || pos >= chars.len() as f64 {
                return Ok(Value::from(""));
            }
            Ok(Value::from(chars[pos as usize].to_string()))
        });

        self.method(proto, "charCodeAt", |vm, this, args, _| {
            let chars: Vec<char> = this_string(vm, &this)?.chars().collect();
            let pos = to_integer(vm.arg_number(args, 0)?);
            if pos < 0.0 || pos >= chars.len() as f64 {
                return Ok(Value::from(f64::NAN));
            }
            Ok(Value::from(f64::from(chars[pos as usize] as u32)))
        });

        self.method(proto, "concat", |vm, this, args, _| {
            let mut out = this_string(vm, &this)?.to_string();
            for a in args {
                out.push_str(&vm.to_string(a)?);
            }
            Ok(Value::from(out))
        });

        self.method(proto, "indexOf", |vm, this, args, _| {
            let hay: Vec<char> = this_string(vm, &this)?.chars().collect();
            let needle: Vec<char> = vm.arg_string(args, 0)?.chars().collect();
            let from = clamp_index(vm.arg_number(args, 1)?, hay.len());
            Ok(index_result(find_forward(&hay, &needle, from)))
        });

        self.method(proto, "lastIndexOf", |vm, this, args, _| {
            let hay: Vec<char> = this_string(vm, &this)?.chars().collect();
            let needle: Vec<char> = vm.arg_string(args, 0)?.chars().collect();
            // No start, or a NaN start, means "from the end"
            let mut from = hay.len();
            if args.len() >= 2 {
                let start = vm.arg_number(args, 1)?;
                if !start.is_nan() {
                    from = clamp_index(start, hay.len());
                }
            }
            Ok(index_result(find_backward(&hay, &needle, from)))
        });

        self.method(proto, "slice", |vm, this, args, _| {
            let chars: Vec<char> = this_string(vm, &this)?.chars().collect();
            let len = chars.len();
            let from = relative_index(vm.arg_number(args, 0)?, len);
            let to = if arg(args, 1).is_undefined() {
                len
            } else {
                relative_index(vm.arg_number(args, 1)?, len)
            };
            if from >= to {
                return Ok(Value::from(""));
            }
            Ok(Value::from(substring(&chars, from, to)))
        });

        self.method(proto, "substring", |vm, this, args, _| {
            let chars: Vec<char> = this_string(vm, &this)?.chars().collect();
            let len = chars.len();
            let mut from = clamp_index(vm.arg_number(args, 0)?, len);
            let mut to = if arg(args, 1).is_undefined() {
                len
            } else {
                clamp_index(vm.arg_number(args, 1)?, len)
            };
            if from > to {
                std::mem::swap(&mut from, &mut to);
            }
            Ok(Value::from(substring(&chars, from, to)))
        });

        self.method(proto, "substr", |vm, this, args, _| {
            let chars: Vec<char> = this_string(vm, &this)?.chars().collect();
            let len = chars.len();
            let start = relative_index(vm.arg_number(args, 0)?, len);
            let avail = len - start;
            let count = if arg(args, 1).is_undefined() {
                avail
            } else {
                let n = to_integer(vm.arg_number(args, 1)?);
                if n <= 0.0 {
                    0
                } else if n < avail as f64 {
                    n as usize
                } else {
                    avail
                }
            };
            Ok(Value::from(substring(&chars, start, start + count)))
        });

        self.method(proto, "split", |vm, this, args, _| {
            let text = this_string(vm, &this)?;
            let chars: Vec<char> = text.chars().collect();
            let max_count = if arg(args, 1).is_undefined() {
                u32::MAX as usize
            } else {
                vm.to_uint32(&arg(args, 1))? as usize
            };

            let mut out: Vec<Value> = Vec::new();
            if max_count == 0 {
                return Ok(Value::Object(vm.new_array(out)));
            }

            let delimiter = arg(args, 0);
            if delimiter.is_undefined() {
                out.push(Value::String(text));
                return Ok(Value::Object(vm.new_array(out)));
            }

            let needle: Vec<char> = vm.to_string(&delimiter)?.chars().collect();
            if needle.is_empty() {
                // One element per character
                for c in chars.iter().take(max_count) {
                    out.push(Value::from(c.to_string()));
                }
                return Ok(Value::Object(vm.new_array(out)));
            }

            let mut start = 0;
            loop {
                match find_forward(&chars, &needle, start) {
                    None => {
                        out.push(Value::from(substring(&chars, start, chars.len())));
                        break;
                    }
                    Some(at) => {
                        out.push(Value::from(substring(&chars, start, at)));
                        start = at + needle.len();
                        if out.len() >= max_count {
                            break;
                        }
                    }
                }
            }
            Ok(Value::Object(vm.new_array(out)))
        });

        self.method(proto, "toLowerCase", |vm, this, _, _| {
            Ok(Value::from(this_string(vm, &this)?.to_lowercase()))
        });
        self.method(proto, "toUpperCase", |vm, this, _, _| {
            Ok(Value::from(this_string(vm, &this)?.to_uppercase()))
        });
        self.method(proto, "toString", |vm, this, _, _| {
            Ok(Value::String(this_string(vm, &this)?))
        });
        self.method(proto, "valueOf", |vm, this, _, _| {
            Ok(Value::String(this_string(vm, &this)?))
        });

        // String.fromCharCode(codes...)
        self.method_tagged(
            constructor,
            "fromCharCode",
            "fromCharCode",
            |vm, _, args, _| {
                let mut out = String::new();
                for a in args {
                    let code = vm.to_uint32(a)? & 0xFFFF;
                    // Lone surrogates are not valid code points in UTF-8
                    let c = char::from_u32(code).unwrap_or('\u{FFFD}');
                    out.push(c);
                }
                Ok(Value::from(out))
            },
        );
    }
}
