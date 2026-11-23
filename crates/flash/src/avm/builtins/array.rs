//! The Array class.

use std::cmp::Ordering;
use std::rc::Rc;

use super::arg;
use crate::avm::object::{Kind, ObjectId, DONT_DELETE, DONT_ENUM, MAX_ARRAY_LENGTH, READ_ONLY};
use crate::avm::value::Value;
use crate::avm::{Error, Vm};

const SORT_CASE_INSENSITIVE: i32 = 1;
const SORT_DESCENDING: i32 = 2;
const SORT_UNIQUE: i32 = 4;
const SORT_RETURN_INDEXED: i32 = 8;
const SORT_NUMERIC: i32 = 16;

/// The array an arbitrary value refers to, if it is one.
fn array_id(vm: &Vm, value: &Value) -> Option<ObjectId> {
    value
        .as_object()
        .filter(|&o| matches!(vm.object(o).kind, Kind::Array(_)))
}

fn array_constructor(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    if let [Value::Number(n)] = args {
        let n = *n;
        if n >= 0.0 && n <= MAX_ARRAY_LENGTH as f64 && n == n.floor() {
            return Ok(Value::Object(
                vm.new_array(vec![Value::Undefined; n as usize]),
            ));
        }
        return Ok(Value::Object(vm.new_array(vec![args[0].clone()])));
    }
    Ok(Value::Object(vm.new_array(args.to_vec())))
}

/// Clamp a (possibly negative, relative) index into [0, len]. NaN is 0.
fn clamp_index(d: f64, len: usize) -> usize {
    if d.is_nan() {
        return 0;
    }
    let d = d.trunc();
    if d < 0.0 {
        let r = len as f64 + d;
        return if r < 0.0 { 0 } else { r as usize };
    }
    if d > len as f64 {
        len
    } else {
        d as usize
    }
}

/// Clamp a non-negative count into [0, max]. NaN and negative values are 0.
fn clamp_count(d: f64, max: usize) -> usize {
    if d.is_nan() || d <= 0.0 {
        return 0;
    }
    let d = d.trunc();
    if d > max as f64 {
        max
    } else {
        d as usize
    }
}

/// A sort key: the text, or the number, computed once per element and field.
struct SortKey {
    text: Rc<str>,
    number: f64,
}

/// How two elements (by index) compare when sorting.
enum Comparator {
    /// A script comparison function, called with the element values.
    Function {
        function: ObjectId,
        values: Vec<Value>,
    },
    /// Keys computed up front: one column per sort field.
    Keys {
        columns: Vec<Vec<SortKey>>,
        numeric: bool,
    },
}

impl Comparator {
    fn compare(&self, vm: &mut Vm, a: usize, b: usize) -> Result<Ordering, Error> {
        match self {
            Comparator::Function { function, values } => {
                let args = [values[a].clone(), values[b].clone()];
                let result = vm.call_function(*function, Value::Undefined, &args, None)?;
                let d = vm.to_number(&result)?;
                Ok(if d < 0.0 {
                    Ordering::Less
                } else if d > 0.0 {
                    Ordering::Greater
                } else {
                    Ordering::Equal
                })
            }
            Comparator::Keys { columns, numeric } => {
                for column in columns {
                    let r = compare_keys(&column[a], &column[b], *numeric);
                    if r != Ordering::Equal {
                        return Ok(r);
                    }
                }
                Ok(Ordering::Equal)
            }
        }
    }
}

/// Numbers sort NaN last; otherwise numbers compare as numbers, and text as text.
fn compare_keys(a: &SortKey, b: &SortKey, numeric: bool) -> Ordering {
    if numeric {
        return match (a.number.is_nan(), b.number.is_nan()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            _ => a.number.partial_cmp(&b.number).unwrap_or(Ordering::Equal),
        };
    }
    a.text.cmp(&b.text)
}

/// A stable merge sort with a comparison that can fail.
fn merge_sort(
    mut items: Vec<usize>,
    cmp: &mut dyn FnMut(usize, usize) -> Result<Ordering, Error>,
) -> Result<Vec<usize>, Error> {
    if items.len() <= 1 {
        return Ok(items);
    }
    let right = items.split_off(items.len() / 2);
    let left = merge_sort(items, cmp)?;
    let right = merge_sort(right, cmp)?;

    let mut out = Vec::with_capacity(left.len() + right.len());
    let (mut i, mut j) = (0, 0);
    while i < left.len() && j < right.len() {
        if cmp(left[i], right[j])? == Ordering::Greater {
            out.push(right[j]);
            j += 1;
        } else {
            out.push(left[i]);
            i += 1;
        }
    }
    out.extend_from_slice(&left[i..]);
    out.extend_from_slice(&right[j..]);
    Ok(out)
}

/// Join the elements of an array with a separator. Undefined and null elements are empty.
fn join(vm: &mut Vm, id: ObjectId, separator: &str) -> Result<Value, Error> {
    let values = vm.array_values(id).unwrap_or_default();
    let mut out = String::new();
    for (i, value) in values.iter().enumerate() {
        if i > 0 {
            out.push_str(separator);
        }
        if !value.is_nullish() {
            out.push_str(&vm.to_string(value)?);
        }
    }
    Ok(Value::from(out))
}

impl Vm {
    /// The elements of an array (a copy).
    pub(crate) fn array_values(&self, id: ObjectId) -> Option<Vec<Value>> {
        match &self.object(id).kind {
            Kind::Array(values) => Some(values.clone()),
            _ => None,
        }
    }

    /// Replace the elements of an array.
    pub(crate) fn array_set_values(&mut self, id: ObjectId, new_values: Vec<Value>) {
        if let Kind::Array(values) = &mut self.object_mut(id).kind {
            *values = new_values;
        }
    }

    /// Append to an array.
    pub(crate) fn array_push(&mut self, id: ObjectId, value: Value) {
        if let Kind::Array(values) = &mut self.object_mut(id).kind {
            values.push(value);
        }
    }

    /// Sort the elements of an array (Array.sort() and Array.sortOn()), with the Flash sort flags.
    /// Undefined elements always go last.
    fn sort_array(
        &mut self,
        this: &Value,
        compare: Option<ObjectId>,
        fields: &[Rc<str>],
        flags: i32,
    ) -> Result<Value, Error> {
        let Some(id) = array_id(self, this) else {
            return Ok(Value::Undefined);
        };
        let values = self.array_values(id).unwrap_or_default();

        let numeric = flags & SORT_NUMERIC != 0;
        let case_insensitive = flags & SORT_CASE_INSENSITIVE != 0;
        let descending = flags & SORT_DESCENDING != 0;
        let unique = flags & SORT_UNIQUE != 0;
        let indexed = flags & SORT_RETURN_INDEXED != 0;

        let order: Vec<usize> = (0..values.len())
            .filter(|&i| !values[i].is_undefined())
            .collect();
        let undefs: Vec<usize> = (0..values.len())
            .filter(|&i| values[i].is_undefined())
            .collect();

        let comparator = match compare {
            Some(function) => Comparator::Function {
                function,
                values: values.clone(),
            },
            None => {
                let field_names: Vec<Option<Rc<str>>> = if fields.is_empty() {
                    vec![None]
                } else {
                    fields.iter().cloned().map(Some).collect()
                };

                let mut columns = Vec::with_capacity(field_names.len());
                for field in &field_names {
                    let mut column = Vec::with_capacity(values.len());
                    for value in &values {
                        let v = match (field, value.as_object()) {
                            (Some(name), Some(o)) => self.get_member(o, name)?,
                            (Some(_), None) => Value::Undefined,
                            (None, _) => value.clone(),
                        };
                        let text = self.to_string(&v)?;
                        let text: Rc<str> = if case_insensitive {
                            Rc::from(text.to_lowercase())
                        } else {
                            text
                        };
                        let number = if numeric { self.to_number(&v)? } else { 0.0 };
                        column.push(SortKey { text, number });
                    }
                    columns.push(column);
                }
                Comparator::Keys { columns, numeric }
            }
        };

        // Descending is the reverse of the comparison; equal elements keep their order either way
        let mut sorted = merge_sort(order, &mut |a, b| {
            if descending {
                comparator.compare(self, b, a)
            } else {
                comparator.compare(self, a, b)
            }
        })?;

        if unique {
            for pair in sorted.windows(2) {
                if comparator.compare(self, pair[0], pair[1])? == Ordering::Equal {
                    // Duplicates: the array is left untouched
                    return Ok(Value::from(0));
                }
            }
        }

        sorted.extend(undefs);

        if indexed {
            let indices: Vec<Value> = sorted.iter().map(|&i| Value::from(i)).collect();
            return Ok(Value::Object(self.new_array(indices)));
        }

        let new_values: Vec<Value> = sorted.iter().map(|&i| values[i].clone()).collect();
        self.array_set_values(id, new_values);
        Ok(this.clone())
    }

    pub(crate) fn install_array(&mut self) {
        let object_proto = self.prototype("Object");
        let proto = self.alloc(object_proto, Kind::Array(Vec::new()));
        let constructor = self.native(array_constructor, Some(array_constructor), "Array");
        self.make_class("Array", constructor, proto);

        for (name, value) in [
            ("CASEINSENSITIVE", SORT_CASE_INSENSITIVE),
            ("DESCENDING", SORT_DESCENDING),
            ("UNIQUESORT", SORT_UNIQUE),
            ("RETURNINDEXEDARRAY", SORT_RETURN_INDEXED),
            ("NUMERIC", SORT_NUMERIC),
        ] {
            self.define_member(
                constructor,
                name,
                Value::from(value),
                DONT_ENUM | DONT_DELETE | READ_ONLY,
            );
        }

        self.method(proto, "concat", |vm, this, args, _| {
            let Some(id) = array_id(vm, &this) else {
                return Ok(Value::Undefined);
            };
            let mut out = vm.array_values(id).unwrap_or_default();
            for v in args {
                match array_id(vm, v) {
                    Some(other) => out.extend(vm.array_values(other).unwrap_or_default()),
                    None => out.push(v.clone()),
                }
            }
            Ok(Value::Object(vm.new_array(out)))
        });

        self.method(proto, "join", |vm, this, args, _| {
            let Some(id) = array_id(vm, &this) else {
                return Ok(Value::Undefined);
            };
            let separator = if arg(args, 0).is_undefined() {
                Rc::from(",")
            } else {
                vm.arg_string(args, 0)?
            };
            join(vm, id, &separator)
        });

        self.method(proto, "toString", |vm, this, _, _| {
            let Some(id) = array_id(vm, &this) else {
                return Ok(Value::Undefined);
            };
            join(vm, id, ",")
        });

        self.method(proto, "pop", |vm, this, _, _| {
            let Some(id) = array_id(vm, &this) else {
                return Ok(Value::Undefined);
            };
            let mut values = vm.array_values(id).unwrap_or_default();
            let last = values.pop().unwrap_or_default();
            vm.array_set_values(id, values);
            Ok(last)
        });

        self.method(proto, "push", |vm, this, args, _| {
            let Some(id) = array_id(vm, &this) else {
                return Ok(Value::Undefined);
            };
            let mut values = vm.array_values(id).unwrap_or_default();
            values.extend(args.iter().cloned());
            let length = values.len();
            vm.array_set_values(id, values);
            Ok(Value::from(length))
        });

        self.method(proto, "reverse", |vm, this, _, _| {
            let Some(id) = array_id(vm, &this) else {
                return Ok(Value::Undefined);
            };
            let mut values = vm.array_values(id).unwrap_or_default();
            values.reverse();
            vm.array_set_values(id, values);
            Ok(this)
        });

        self.method(proto, "shift", |vm, this, _, _| {
            let Some(id) = array_id(vm, &this) else {
                return Ok(Value::Undefined);
            };
            let mut values = vm.array_values(id).unwrap_or_default();
            if values.is_empty() {
                return Ok(Value::Undefined);
            }
            let first = values.remove(0);
            vm.array_set_values(id, values);
            Ok(first)
        });

        self.method(proto, "unshift", |vm, this, args, _| {
            let Some(id) = array_id(vm, &this) else {
                return Ok(Value::Undefined);
            };
            let mut values = args.to_vec();
            values.extend(vm.array_values(id).unwrap_or_default());
            let length = values.len();
            vm.array_set_values(id, values);
            Ok(Value::from(length))
        });

        self.method(proto, "slice", |vm, this, args, _| {
            let Some(id) = array_id(vm, &this) else {
                return Ok(Value::Undefined);
            };
            let values = vm.array_values(id).unwrap_or_default();
            let len = values.len();
            let from = clamp_index(vm.arg_number(args, 0)?, len);
            let to = if arg(args, 1).is_undefined() {
                len
            } else {
                clamp_index(vm.arg_number(args, 1)?, len)
            };
            let out = if from < to {
                values[from..to].to_vec()
            } else {
                Vec::new()
            };
            Ok(Value::Object(vm.new_array(out)))
        });

        self.method(proto, "splice", |vm, this, args, _| {
            let Some(id) = array_id(vm, &this) else {
                return Ok(Value::Undefined);
            };
            let mut values = vm.array_values(id).unwrap_or_default();
            let len = values.len();
            let start = clamp_index(vm.arg_number(args, 0)?, len);
            let count = if arg(args, 1).is_undefined() {
                len - start
            } else {
                clamp_count(vm.arg_number(args, 1)?, len - start)
            };

            let removed: Vec<Value> = values
                .splice(start..start + count, args.iter().skip(2).cloned())
                .collect();
            vm.array_set_values(id, values);
            Ok(Value::Object(vm.new_array(removed)))
        });

        self.method(proto, "sort", |vm, this, args, _| {
            let compare = arg(args, 0)
                .as_object()
                .filter(|&o| matches!(vm.object(o).kind, Kind::Function(_)));
            let flags = if compare.is_some() {
                vm.to_int32(&arg(args, 1))?
            } else {
                vm.to_int32(&arg(args, 0))?
            };
            vm.sort_array(&this, compare, &[], flags)
        });

        self.method(proto, "sortOn", |vm, this, args, _| {
            let mut fields: Vec<Rc<str>> = Vec::new();
            let list = arg(args, 0);
            if let Some(names) = array_id(vm, &list) {
                for name in vm.array_values(names).unwrap_or_default() {
                    fields.push(vm.to_string(&name)?);
                }
            } else if !list.is_undefined() {
                fields.push(vm.to_string(&list)?);
            }
            let flags = vm.to_int32(&arg(args, 1))?;
            vm.sort_array(&this, None, &fields, flags)
        });
    }
}
