//! Conversions that may run script code (valueOf/toString), and the comparison operators.
//!
//! The rules follow ECMA-262 (3rd edition), with the AVM1 deviations of SWF 7 and up.

use std::rc::Rc;

use super::object::{Kind, ObjectId};
use super::value::{number_to_string, string_to_number, to_int32, to_uint32, Value};
use super::{Error, Vm};

impl Vm {
    /// ToPrimitive. `hint_number` selects valueOf() before toString(), otherwise the reverse.
    pub fn to_primitive(&mut self, value: &Value, hint_number: bool) -> Result<Value, Error> {
        match value {
            Value::Object(o) => self.default_value(*o, hint_number),
            _ => Ok(value.clone()),
        }
    }

    /// The default value of an object: valueOf() / toString(), falling back to the native string.
    pub(crate) fn default_value(
        &mut self,
        object: ObjectId,
        hint_number: bool,
    ) -> Result<Value, Error> {
        let order = if hint_number {
            ["valueOf", "toString"]
        } else {
            ["toString", "valueOf"]
        };

        for name in order {
            let method = self.get_member(object, name)?.as_object();
            if let Some(method) = method {
                if self.is_function(method) {
                    let result = self.call_function(method, Value::Object(object), &[], None)?;
                    if !result.is_object() {
                        return Ok(result);
                    }
                }
            }
        }

        Ok(Value::String(self.native_string(object)?))
    }

    /// The native toString() of an object, which does not look at script-defined methods.
    pub(crate) fn native_string(&mut self, object: ObjectId) -> Result<Rc<str>, Error> {
        enum Native {
            Array(Vec<Value>),
            Function,
            Clip(super::host::ClipId),
            Boxed(Rc<str>),
            Plain,
        }

        let native = match &self.object(object).kind {
            Kind::Array(values) => Native::Array(values.clone()),
            Kind::Function(_) => Native::Function,
            Kind::Clip(clip) | Kind::Text(clip) => Native::Clip(*clip),
            Kind::Boxed(s) => Native::Boxed(Rc::clone(s)),
            _ => Native::Plain,
        };

        Ok(match native {
            Native::Array(values) => {
                let mut out = String::new();
                for (i, value) in values.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if !value.is_nullish() {
                        out.push_str(&self.to_string(value)?);
                    }
                }
                Rc::from(out)
            }
            Native::Function => Rc::from("[type Function]"),
            Native::Clip(clip) => Rc::from(self.clip_target_path(clip)),
            Native::Boxed(s) => s,
            Native::Plain => Rc::from("[object Object]"),
        })
    }

    /// ToString.
    pub fn to_string(&mut self, value: &Value) -> Result<Rc<str>, Error> {
        Ok(match value {
            Value::Undefined => Rc::from("undefined"),
            Value::Null => Rc::from("null"),
            Value::Boolean(true) => Rc::from("true"),
            Value::Boolean(false) => Rc::from("false"),
            Value::Number(n) => Rc::from(number_to_string(*n, 10)),
            Value::String(s) => Rc::clone(s),
            Value::Object(_) => {
                let primitive = self.to_primitive(value, false)?;
                if primitive.is_object() {
                    Rc::from("[object Object]")
                } else {
                    self.to_string(&primitive)?
                }
            }
        })
    }

    /// ToNumber: undefined is NaN, null is 0 (ECMA-262 and the SWF spec; the inventory's
    /// `ToNumber(GetValue(name)) != 0` flags depend on it).
    pub fn to_number(&mut self, value: &Value) -> Result<f64, Error> {
        Ok(match value {
            Value::Undefined => f64::NAN,
            Value::Null => 0.0,
            Value::Boolean(b) => f64::from(u8::from(*b)),
            Value::Number(n) => *n,
            Value::String(s) => string_to_number(s),
            Value::Object(_) => {
                let primitive = self.to_primitive(value, true)?;
                if primitive.is_object() {
                    f64::NAN
                } else {
                    self.to_number(&primitive)?
                }
            }
        })
    }

    /// ToInt32.
    pub fn to_int32(&mut self, value: &Value) -> Result<i32, Error> {
        Ok(to_int32(self.to_number(value)?))
    }

    /// ToUint32.
    pub fn to_uint32(&mut self, value: &Value) -> Result<u32, Error> {
        Ok(to_uint32(self.to_number(value)?))
    }

    /// The result of the typeof operator.
    pub fn type_of(&self, value: &Value) -> &'static str {
        match value {
            Value::Undefined => "undefined",
            Value::Null => "null",
            Value::Boolean(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Object(o) => match self.object(*o).kind {
                Kind::Function(_) => "function",
                Kind::Clip(_) => "movieclip",
                _ => "object",
            },
        }
    }

    /// Abstract equality (==).
    pub fn loose_equals(&mut self, a: &Value, b: &Value) -> Result<bool, Error> {
        if std::mem::discriminant(a) == std::mem::discriminant(b) {
            return Ok(a.strict_equals(b));
        }

        if a.is_nullish() && b.is_nullish() {
            return Ok(true);
        }
        if a.is_nullish() || b.is_nullish() {
            return Ok(false);
        }

        match (a, b) {
            (Value::Number(n), Value::String(_)) => return Ok(*n == self.to_number(b)?),
            (Value::String(_), Value::Number(n)) => return Ok(self.to_number(a)? == *n),
            _ => {}
        }

        if let Value::Boolean(x) = a {
            return self.loose_equals(&Value::Number(f64::from(u8::from(*x))), b);
        }
        if let Value::Boolean(y) = b {
            return self.loose_equals(a, &Value::Number(f64::from(u8::from(*y))));
        }

        if a.is_object() && !b.is_object() {
            let primitive = self.to_primitive(a, true)?;
            return self.loose_equals(&primitive, b);
        }
        if !a.is_object() && b.is_object() {
            let primitive = self.to_primitive(b, true)?;
            return self.loose_equals(a, &primitive);
        }

        Ok(false)
    }

    /// The abstract relational comparison a < b. None means undefined (a NaN was involved).
    pub fn less_than(&mut self, a: &Value, b: &Value) -> Result<Option<bool>, Error> {
        let pa = self.to_primitive(a, true)?;
        let pb = self.to_primitive(b, true)?;

        if let (Value::String(x), Value::String(y)) = (&pa, &pb) {
            return Ok(Some(x < y));
        }

        let na = self.to_number(&pa)?;
        let nb = self.to_number(&pb)?;
        if na.is_nan() || nb.is_nan() {
            return Ok(None);
        }
        Ok(Some(na < nb))
    }

    /// The + operator.
    pub fn add(&mut self, a: &Value, b: &Value) -> Result<Value, Error> {
        let pa = self.to_primitive(a, true)?;
        let pb = self.to_primitive(b, true)?;

        if pa.is_string() || pb.is_string() {
            let sa = self.to_string(&pa)?;
            let sb = self.to_string(&pb)?;
            let mut out = String::with_capacity(sa.len() + sb.len());
            out.push_str(&sa);
            out.push_str(&sb);
            return Ok(Value::from(out));
        }

        let na = self.to_number(&pa)?;
        let nb = self.to_number(&pb)?;
        Ok(Value::Number(na + nb))
    }
}
