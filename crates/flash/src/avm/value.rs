//! AVM1 values, and the conversions that do not need to run script code.

use std::rc::Rc;

use super::object::ObjectId;

/// An ActionScript value.
#[derive(Clone, Debug, Default)]
pub enum Value {
    #[default]
    Undefined,
    Null,
    Boolean(bool),
    Number(f64),
    String(Rc<str>),
    Object(ObjectId),
}

impl Value {
    pub fn is_undefined(&self) -> bool {
        matches!(self, Value::Undefined)
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Undefined or null.
    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Undefined | Value::Null)
    }

    pub fn is_object(&self) -> bool {
        matches!(self, Value::Object(_))
    }

    pub fn is_string(&self) -> bool {
        matches!(self, Value::String(_))
    }

    pub fn is_number(&self) -> bool {
        matches!(self, Value::Number(_))
    }

    pub fn as_object(&self) -> Option<ObjectId> {
        match self {
            Value::Object(o) => Some(*o),
            _ => None,
        }
    }

    /// ToBoolean. Objects are always true; strings are true if not empty (SWF 7 and up).
    pub fn to_boolean(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Boolean(b) => *b,
            Value::Number(n) => !n.is_nan() && *n != 0.0,
            Value::String(s) => !s.is_empty(),
            Value::Object(_) => true,
        }
    }

    /// Strict equality (===). Objects are compared by identity.
    pub fn strict_equals(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
            (Value::Boolean(a), Value::Boolean(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Object(a), Value::Object(b)) => a == b,
            _ => false,
        }
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Boolean(b)
    }
}

impl From<f64> for Value {
    fn from(n: f64) -> Value {
        Value::Number(n)
    }
}

impl From<i32> for Value {
    fn from(n: i32) -> Value {
        Value::Number(f64::from(n))
    }
}

impl From<u32> for Value {
    fn from(n: u32) -> Value {
        Value::Number(f64::from(n))
    }
}

impl From<usize> for Value {
    fn from(n: usize) -> Value {
        Value::Number(n as f64)
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::String(Rc::from(s))
    }
}

impl From<String> for Value {
    fn from(s: String) -> Value {
        Value::String(Rc::from(s))
    }
}

impl From<Rc<str>> for Value {
    fn from(s: Rc<str>) -> Value {
        Value::String(s)
    }
}

impl From<ObjectId> for Value {
    fn from(o: ObjectId) -> Value {
        Value::Object(o)
    }
}

const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// Format a number the way the Flash player does (Number.toString(radix) and string conversion).
pub fn number_to_string(n: f64, radix: u32) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if n == 0.0 {
        return "0".to_string();
    }

    if radix != 10 {
        // Integer part only, like the Flash player
        let negative = n < 0.0;
        let mut v = n.abs().trunc() as u64;
        let mut digits = Vec::new();
        loop {
            digits.push(DIGITS[(v % u64::from(radix)) as usize]);
            v /= u64::from(radix);
            if v == 0 {
                break;
            }
        }
        if negative {
            digits.push(b'-');
        }
        digits.reverse();
        return String::from_utf8(digits).unwrap_or_default();
    }

    // Integers are printed without a fraction
    if n.abs() < 1e15 && n == n.trunc() {
        return format!("{}", n as i64);
    }

    format_g15(n)
}

/// Equivalent of printf("%.15g") with the exponent written without leading zeros.
fn format_g15(n: f64) -> String {
    let sci = format!("{:.14e}", n);
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exponent: i32 = exp.parse().unwrap_or(0);

    if !(-4..15).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        return format!("{}e{}{}", trim_fraction(mantissa), sign, exponent.abs());
    }

    let decimals = (14 - exponent) as usize;
    let fixed = format!("{:.*}", decimals, n);
    trim_fraction(&fixed).to_string()
}

fn trim_fraction(s: &str) -> &str {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        s
    }
}

/// ToNumber for a string: NaN unless the whole string is a number (surrounding white space allowed).
pub fn string_to_number(s: &str) -> f64 {
    const WS: &[char] = &[' ', '\t', '\r', '\n', '\x0c', '\x0b'];

    let t = s.trim_start_matches(WS);
    if t.is_empty() {
        return f64::NAN;
    }

    let (negative, body) = match t.as_bytes()[0] {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };

    if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return f64::NAN;
        }
        let v = hex.bytes().fold(0.0, |acc, b| {
            acc * 16.0 + f64::from((b as char).to_digit(16).unwrap_or(0))
        });
        return if negative { -v } else { v };
    }

    let trimmed = t.trim_end_matches(WS);
    if !is_decimal_literal(trimmed) {
        return f64::NAN;
    }
    trimmed.parse::<f64>().unwrap_or(f64::NAN)
}

/// Does the whole string match [+-]digits[.digits][(e|E)[+-]digits], with at least one mantissa digit?
fn is_decimal_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;

    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }

    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut digits = i - int_start;

    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        digits += i - frac_start;
    }

    if digits == 0 {
        return false;
    }

    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }

    i == b.len()
}

/// ToInt32.
pub fn to_int32(n: f64) -> i32 {
    if !n.is_finite() {
        return 0;
    }
    let m = n.trunc() % 4_294_967_296.0;
    let m = if m < 0.0 { m + 4_294_967_296.0 } else { m };
    m as u32 as i32
}

/// ToUint32.
pub fn to_uint32(n: f64) -> u32 {
    to_int32(n) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_formatting() {
        assert_eq!(number_to_string(0.0, 10), "0");
        assert_eq!(number_to_string(-0.0, 10), "0");
        assert_eq!(number_to_string(f64::NAN, 10), "NaN");
        assert_eq!(number_to_string(f64::NEG_INFINITY, 10), "-Infinity");
        assert_eq!(number_to_string(3.0, 10), "3");
        assert_eq!(number_to_string(-42.0, 10), "-42");
        assert_eq!(number_to_string(0.1, 10), "0.1");
        assert_eq!(number_to_string(1.0 / 3.0, 10), "0.333333333333333");
        assert_eq!(number_to_string(1e15, 10), "1e+15");
        assert_eq!(number_to_string(1e21, 10), "1e+21");
        assert_eq!(number_to_string(1e-5, 10), "1e-5");
        assert_eq!(number_to_string(123456.789, 10), "123456.789");
        assert_eq!(number_to_string(255.0, 16), "ff");
        assert_eq!(number_to_string(-8.9, 2), "-1000");
    }

    #[test]
    fn string_to_number_rules() {
        assert_eq!(string_to_number(" 12 "), 12.0);
        assert_eq!(string_to_number("+5"), 5.0);
        assert_eq!(string_to_number("-.5"), -0.5);
        assert_eq!(string_to_number("5."), 5.0);
        assert_eq!(string_to_number("1e3"), 1000.0);
        assert_eq!(string_to_number("0x1F"), 31.0);
        assert_eq!(string_to_number("-0x10"), -16.0);
        assert!(string_to_number("").is_nan());
        assert!(string_to_number("   ").is_nan());
        assert!(string_to_number("1e").is_nan());
        assert!(string_to_number("12abc").is_nan());
        assert!(string_to_number("Infinity").is_nan());
        assert!(string_to_number(".").is_nan());
        assert!(string_to_number("0x1 ").is_nan());
    }

    #[test]
    fn int32_wrapping() {
        assert_eq!(to_int32(4_294_967_296.0 + 5.0), 5);
        assert_eq!(to_int32(-1.0), -1);
        assert_eq!(to_int32(2_147_483_648.0), -2_147_483_648);
        assert_eq!(to_int32(f64::NAN), 0);
        assert_eq!(to_int32(3.9), 3);
        assert_eq!(to_int32(-3.9), -3);
    }
}
