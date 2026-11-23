//! Number, Boolean, Math and the global number and string functions (parseInt, escape, ...).

use super::arg;
use crate::avm::object::{Kind, DONT_DELETE, DONT_ENUM, READ_ONLY};
use crate::avm::value::{number_to_string, Value};
use crate::avm::{Error, Vm};

const CONSTANT_FLAGS: u8 = DONT_ENUM | DONT_DELETE | READ_ONLY;

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// parseInt(string, radix).
fn parse_int(input: &str, radix: i32) -> f64 {
    let s = input.trim_start_matches(is_space);
    let (negative, mut s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };

    let mut radix = radix;
    let mut strip_prefix = true;
    if radix != 0 {
        if !(2..=36).contains(&radix) {
            return f64::NAN;
        }
        if radix != 16 {
            strip_prefix = false;
        }
    } else {
        radix = 10;
    }

    if strip_prefix {
        if let Some(rest) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            s = rest;
            radix = 16;
        }
    }

    let mut value = 0.0;
    let mut any = false;
    for c in s.chars() {
        match c.to_digit(36) {
            Some(d) if (d as i32) < radix => {
                value = value * f64::from(radix) + f64::from(d);
                any = true;
            }
            _ => break,
        }
    }

    if !any {
        return f64::NAN;
    }
    if negative {
        -value
    } else {
        value
    }
}

/// parseFloat(string): the longest prefix that is a decimal number.
fn parse_float(input: &str) -> f64 {
    let s = input.trim_start_matches(is_space);
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }

    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = i - int_start;

    let mut frac_digits = 0;
    if i < b.len() && b[i] == b'.' {
        let mut j = i + 1;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        frac_digits = j - (i + 1);
        if int_digits > 0 || frac_digits > 0 {
            i = j;
        }
    }

    if int_digits == 0 && frac_digits == 0 {
        return f64::NAN;
    }

    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        if j < b.len() && b[j].is_ascii_digit() {
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            i = j;
        }
    }

    s[..i].parse::<f64>().unwrap_or(f64::NAN)
}

/// escape(): percent-encode everything but A-Za-z0-9@*_+-./.
fn escape(input: &str) -> String {
    let mut out = String::new();
    for c in input.chars() {
        let code = c as u32;
        if code < 128 && (c.is_ascii_alphanumeric() || "@*_+-./".contains(c)) {
            out.push(c);
        } else if code < 256 {
            out.push_str(&format!("%{:02X}", code));
        } else if code <= 0xFFFF {
            out.push_str(&format!("%u{:04X}", code));
        } else {
            // Beyond the BMP: the UTF-16 surrogate pair
            let v = code - 0x10000;
            let hi = 0xD800 + (v >> 10);
            let lo = 0xDC00 + (v & 0x3FF);
            out.push_str(&format!("%u{:04X}%u{:04X}", hi, lo));
        }
    }
    out
}

/// unescape(): decode %XX and %uXXXX, combining UTF-16 surrogate pairs.
fn unescape(input: &str) -> String {
    let cps: Vec<char> = input.chars().collect();
    let hex = |c: char| c.to_digit(16);

    let mut units: Vec<u32> = Vec::new();
    let mut i = 0;
    while i < cps.len() {
        if cps[i] == '%' {
            if i + 5 < cps.len() && cps[i + 1] == 'u' {
                let digits: Option<Vec<u32>> = cps[i + 2..i + 6].iter().map(|&c| hex(c)).collect();
                if let Some(d) = digits {
                    units.push((d[0] << 12) | (d[1] << 8) | (d[2] << 4) | d[3]);
                    i += 6;
                    continue;
                }
            }
            if i + 2 < cps.len() {
                if let (Some(h), Some(l)) = (hex(cps[i + 1]), hex(cps[i + 2])) {
                    units.push((h << 4) | l);
                    i += 3;
                    continue;
                }
            }
        }
        units.push(cps[i] as u32);
        i += 1;
    }

    // Combine surrogate pairs, replace lone surrogates
    let mut out = String::new();
    let mut k = 0;
    while k < units.len() {
        let mut u = units[k];
        if (0xD800..=0xDBFF).contains(&u)
            && k + 1 < units.len()
            && (0xDC00..=0xDFFF).contains(&units[k + 1])
        {
            u = 0x10000 + ((u - 0xD800) << 10) + (units[k + 1] - 0xDC00);
            k += 1;
        } else if (0xD800..=0xDFFF).contains(&u) {
            u = 0xFFFD;
        }
        out.push(char::from_u32(u).unwrap_or('\u{FFFD}'));
        k += 1;
    }
    out
}

fn number_construct(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    if args.is_empty() {
        return Ok(Value::from(0.0));
    }
    Ok(Value::from(vm.to_number(&args[0])?))
}

fn boolean_construct(
    _vm: &mut Vm,
    _this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    Ok(Value::Boolean(arg(args, 0).to_boolean()))
}

/// The Math functions of one argument, dispatched on the name they were defined with.
fn math_unary(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
    tag: &'static str,
) -> Result<Value, Error> {
    let x = vm.arg_number(args, 0)?;
    let r = match tag {
        "abs" => x.abs(),
        "acos" => x.acos(),
        "asin" => x.asin(),
        "atan" => x.atan(),
        "ceil" => x.ceil(),
        "cos" => x.cos(),
        "exp" => x.exp(),
        "floor" => x.floor(),
        "log" => x.ln(),
        "round" => (x + 0.5).floor(),
        "sin" => x.sin(),
        "sqrt" => x.sqrt(),
        "tan" => x.tan(),
        _ => f64::NAN,
    };
    Ok(Value::from(r))
}

fn math_extremum(vm: &mut Vm, args: &[Value], want_max: bool) -> Result<Value, Error> {
    let mut result = if want_max {
        f64::NEG_INFINITY
    } else {
        f64::INFINITY
    };
    let mut any_nan = false;
    for a in args {
        let x = vm.to_number(a)?;
        if x.is_nan() {
            any_nan = true;
        } else if want_max {
            // max(-0, +0) is +0
            if x > result || (x == 0.0 && result == 0.0 && !x.is_sign_negative()) {
                result = x;
            }
        } else if x < result || (x == 0.0 && result == 0.0 && x.is_sign_negative()) {
            result = x;
        }
    }
    Ok(Value::from(if any_nan { f64::NAN } else { result }))
}

impl Vm {
    pub(crate) fn install_number(&mut self) {
        let object_proto = self.prototype("Object").unwrap_or(self.global);

        // Number
        let proto = self.alloc(Some(object_proto), Kind::Ordinary);
        let constructor = self.native(number_construct, Some(number_construct), "Number");
        self.make_class("Number", constructor, proto);
        self.define_member(
            constructor,
            "MAX_VALUE",
            Value::from(f64::MAX),
            CONSTANT_FLAGS,
        );
        self.define_member(
            constructor,
            "MIN_VALUE",
            Value::from(f64::from_bits(1)),
            CONSTANT_FLAGS,
        );
        self.define_member(constructor, "NaN", Value::from(f64::NAN), CONSTANT_FLAGS);
        self.define_member(
            constructor,
            "POSITIVE_INFINITY",
            Value::from(f64::INFINITY),
            CONSTANT_FLAGS,
        );
        self.define_member(
            constructor,
            "NEGATIVE_INFINITY",
            Value::from(f64::NEG_INFINITY),
            CONSTANT_FLAGS,
        );

        self.method(proto, "toString", |vm, this, args, _| {
            let mut radix = 10;
            if !arg(args, 0).is_undefined() {
                let r = vm.arg_number(args, 0)?.trunc();
                if (2.0..=36.0).contains(&r) {
                    radix = r as u32;
                }
            }
            let n = vm.to_number(&this)?;
            Ok(Value::from(number_to_string(n, radix)))
        });
        self.method(proto, "toFixed", |vm, this, args, _| {
            let digits = vm.arg_number(args, 0)?;
            let n = vm.to_number(&this)?;
            Ok(Value::from(number_to_fixed(n, digits)))
        });
        self.method(proto, "valueOf", |vm, this, _, _| {
            Ok(Value::from(vm.to_number(&this)?))
        });

        // Boolean
        let proto = self.alloc(Some(object_proto), Kind::Ordinary);
        let constructor = self.native(boolean_construct, Some(boolean_construct), "Boolean");
        self.make_class("Boolean", constructor, proto);
        self.method(proto, "toString", |_, this, _, _| {
            Ok(Value::from(if this.to_boolean() {
                "true"
            } else {
                "false"
            }))
        });
        self.method(proto, "valueOf", |_, this, _, _| {
            Ok(Value::Boolean(this.to_boolean()))
        });
    }

    pub(crate) fn install_math(&mut self) {
        let object_proto = self.prototype("Object");
        let math = self.alloc(object_proto, Kind::Ordinary);
        self.define_global("Math", Value::Object(math));

        for (name, value) in [
            ("E", std::f64::consts::E),
            ("LN10", std::f64::consts::LN_10),
            ("LN2", std::f64::consts::LN_2),
            ("LOG10E", std::f64::consts::LOG10_E),
            ("LOG2E", std::f64::consts::LOG2_E),
            ("PI", std::f64::consts::PI),
            ("SQRT1_2", std::f64::consts::FRAC_1_SQRT_2),
            ("SQRT2", std::f64::consts::SQRT_2),
        ] {
            self.define_constant(math, name, value);
        }

        for name in [
            "abs", "acos", "asin", "atan", "ceil", "cos", "exp", "floor", "log", "round", "sin",
            "sqrt", "tan",
        ] {
            self.method(math, name, math_unary);
        }

        self.method(math, "atan2", |vm, _, args, _| {
            let y = vm.arg_number(args, 0)?;
            let x = vm.arg_number(args, 1)?;
            Ok(Value::from(y.atan2(x)))
        });
        self.method(math, "pow", |vm, _, args, _| {
            let x = vm.arg_number(args, 0)?;
            let y = vm.arg_number(args, 1)?;
            Ok(Value::from(x.powf(y)))
        });
        self.method(math, "random", |vm, _, _, _| {
            let r = vm.random();
            Ok(Value::from(f64::from(r) / 4_294_967_296.0))
        });
        self.method(math, "max", |vm, _, args, _| math_extremum(vm, args, true));
        self.method(math, "min", |vm, _, args, _| math_extremum(vm, args, false));
    }

    pub(crate) fn install_global_functions(&mut self) {
        self.define_global("NaN", Value::from(f64::NAN));
        self.define_global("Infinity", Value::from(f64::INFINITY));

        self.method(self.global, "parseInt", |vm, _, args, _| {
            let input = vm.arg_string(args, 0)?;
            let radix = vm.to_int32(&arg(args, 1))?;
            Ok(Value::from(parse_int(&input, radix)))
        });
        self.method(self.global, "parseFloat", |vm, _, args, _| {
            let input = vm.arg_string(args, 0)?;
            Ok(Value::from(parse_float(&input)))
        });
        self.method(self.global, "isNaN", |vm, _, args, _| {
            Ok(Value::Boolean(vm.arg_number(args, 0)?.is_nan()))
        });
        self.method(self.global, "isFinite", |vm, _, args, _| {
            Ok(Value::Boolean(vm.arg_number(args, 0)?.is_finite()))
        });
        self.method(self.global, "escape", |vm, _, args, _| {
            let input = vm.arg_string(args, 0)?;
            Ok(Value::from(escape(&input)))
        });
        self.method(self.global, "unescape", |vm, _, args, _| {
            let input = vm.arg_string(args, 0)?;
            Ok(Value::from(unescape(&input)))
        });
        self.method(self.global, "updateAfterEvent", |_, _, _, _| {
            Ok(Value::Undefined)
        });
    }
}

/// Number.toFixed(): the number with this many decimals (0 to 20).
fn number_to_fixed(x: f64, digits: f64) -> String {
    let digits = if digits.is_nan() {
        0.0
    } else {
        digits.trunc().clamp(0.0, 20.0)
    };
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x < 0.0 { "-Infinity" } else { "Infinity" }.to_string();
    }
    if x.abs() >= 1e21 {
        return number_to_string(x, 10);
    }
    // Drop the sign of -0
    let x = if x == 0.0 { 0.0 } else { x };
    format!("{:.*}", digits as usize, x)
}
