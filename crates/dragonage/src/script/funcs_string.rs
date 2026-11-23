//! Pure string and conversion routines from `functions_string.cpp`.
//!
//! Left out:
//! - the logging and printing routines, which write to the log rather than
//!   computing a value;
//! - `ToString` and `ObjectToString`, since describing an object needs its
//!   tag from the game state;
//! - the TLK and script-name routines, which need the talk table or the
//!   running script.
//!
//! Where the C++ behaves oddly, this module keeps the C++ result unless noted.

use nwscript::{new_array, Error, FunctionContext, Variable};

use super::host::{DaHost, RoutineFn};

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, RoutineFn)] = &[
    ("IntToString", int_to_string),
    ("StringToInt", string_to_int),
    ("FloatToString", float_to_string),
    ("StringToFloat", string_to_float),
    ("VectorToString", vector_to_string),
    ("StringToVector", string_to_vector),
    ("IntToHexString", int_to_hex_string),
    ("CharToInt", char_to_int),
    ("IntToChar", int_to_char),
    ("GetStringLength", string_length),
    ("StringUpperCase", string_upper_case),
    ("StringLowerCase", string_lower_case),
    ("StringRight", string_right),
    ("StringLeft", string_left),
    ("InsertString", insert_string),
    ("SubString", sub_string),
    ("FindSubString", find_sub_string),
    ("IsStringEmpty", is_string_empty),
    ("ResourceToString", resource_to_string),
    ("ECSplitString", ec_split_string),
];

/// Register every routine in this module with `host`, by name.
pub fn register(host: &mut DaHost) {
    for &(name, routine) in ROUTINES {
        assert!(
            host.register_by_name(name, routine),
            "{name} is not in the DA:O table"
        );
    }
}

fn int_to_string(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::String(ctx.params[0].as_int()?.to_string());
    Ok(())
}

/// Handler 0x64f510 (shared with `HexStringToInt`): `wcstol(text, &end, 0)` on the UTF-16 string,
/// ignoring where the parse stopped. See [`wcstol`].
fn string_to_int(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(wcstol(ctx.params[0].as_str()?));
    Ok(())
}

/// Handler 0x669100: the width is clamped to 0..=18 and the decimals to 0..=9, a format
/// `%<width>.0<decimals>f` is built with them (width 0 gives `%0.0Nf`, no padding), and the value
/// is formatted with it as a double. A negative width is 0 (no left alignment) and a negative
/// number of decimals is 0 (not the C default of 6).
fn float_to_string(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = ctx.params[0].as_float()?;
    let width = ctx.params[1].as_int()?.clamp(0, 18);
    let decimals = ctx.params[2].as_int()?.clamp(0, 9);
    ctx.ret = Variable::String(printf_f(value, width, decimals));
    Ok(())
}

/// Handler 0x64f7c0: `wcstod(text, &end)` stored as a float; trailing text is ignored.
fn string_to_float(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Float(wcstod(ctx.params[0].as_str()?) as f32);
    Ok(())
}

fn vector_to_string(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let [x, y, z] = ctx.params[0].as_vector()?;
    ctx.ret = Variable::String([x, y, z].map(|v| printf_f(v, 0, 6)).join(" "));
    Ok(())
}

/// Always the zero vector. Handler 0x64fad0 calls the string formatter (0x4c3030, the one
/// `VectorToString` uses) with the format "%f %f %f" and the addresses of three floats as
/// arguments, writing into the input string, and then pushes the vector it started with, which
/// nothing ever stores into. (The C++ port parses three numbers; the engine does not.)
fn string_to_vector(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Vector([0.0; 3]);
    Ok(())
}

fn int_to_hex_string(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = ctx.params[0].as_int()? as u32;
    ctx.ret = Variable::String(format!("0x{value:08x}"));
    Ok(())
}

/// Handler 0x6692a0: the first UTF-16 code unit of the string (the terminator, 0, for an empty
/// string). Not limited to ASCII.
fn char_to_int(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let code = ctx.params[0]
        .as_str()?
        .encode_utf16()
        .next()
        .map_or(0, i32::from);
    ctx.ret = Variable::Int(code);
    Ok(())
}

/// Handler 0x64fca0: `swprintf("%c")` of the low byte of `n` sign-extended (`movsx`). Code 0
/// ends the formatted text at once, so it gives the empty string; a byte of 0x80 or more is
/// sign-extended to a 16-bit unit, 0xFF80 to 0xFFFF.
fn int_to_char(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let unit = i32::from(ctx.params[0].as_int()? as i8) as u16;
    let out = match unit {
        0 => String::new(),
        _ => char::from_u32(u32::from(unit)).map_or_else(String::new, |c| c.to_string()),
    };
    ctx.ret = Variable::String(out);
    Ok(())
}

/// The length in UTF-16 code units (the engine's strings are `std::wstring`).
fn string_length(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let len = ctx.params[0].as_str()?.encode_utf16().count();
    ctx.ret = Variable::Int(i32::try_from(len).unwrap_or(i32::MAX));
    Ok(())
}

/// ASCII letters only, as the C++ does.
fn string_upper_case(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::String(ctx.params[0].as_str()?.to_ascii_uppercase());
    Ok(())
}

/// ASCII letters only, as the C++ does.
fn string_lower_case(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::String(ctx.params[0].as_str()?.to_ascii_lowercase());
    Ok(())
}

/// The last `n` characters. Handler 0x650030 (helper 0x4c31a0): the count is unsigned and clamped
/// to the length, then `substr(len - n)`. So 0 gives "", and a count past the length or a
/// negative one gives the whole string.
fn string_right(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = ctx.params[0].as_str()?;
    let n = ctx.params[1].as_int()?;
    let len = text.chars().count();
    let take = usize::try_from(n).map_or(len, |n| n.min(len));
    let out = text.chars().skip(len - take).collect();
    ctx.ret = Variable::String(out);
    Ok(())
}

/// The first `n` characters. Verified against DAOrigins.exe (`FUN_004c30f0`, the StringLeft
/// handler at `FUN_00650170`): the count is taken as unsigned and clamped to the length, so a
/// count at or past the length, or a negative one, gives the whole string. The C++ port gave "".
fn string_left(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = ctx.params[0].as_str()?;
    let n = ctx.params[1].as_int()?;
    let len = text.chars().count();
    let take = match usize::try_from(n) {
        Ok(n) => n.min(len),
        Err(_) => len,
    };
    let out: String = text.chars().take(take).collect();
    ctx.ret = Variable::String(out);
    Ok(())
}

/// Insert `sub` before character `pos` (`wstring::insert`, helper 0x4c25d0). A position past the
/// end, which includes every negative one (the position is unsigned), inserts nothing and the
/// handler answers the original string.
fn insert_string(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = ctx.params[0].as_str()?;
    let sub = ctx.params[1].as_str()?;
    let pos = ctx.params[2].as_int()?;
    let out = match usize::try_from(pos) {
        Ok(at) if at <= text.chars().count() => {
            let byte = text.char_indices().nth(at).map_or(text.len(), |(i, _)| i);
            format!("{}{}{}", &text[..byte], sub, &text[byte..])
        }
        _ => text.to_owned(),
    };
    ctx.ret = Variable::String(out);
    Ok(())
}

/// `wstring::substr(offset, count)` (handler 0x6503f0, helper 0x4c3250) with both arguments unsigned:
/// an offset past the end (including every negative one) gives "", the count is clipped to the
/// rest of the string, and a negative count means "to the end".
fn sub_string(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = ctx.params[0].as_str()?;
    let offset = ctx.params[1].as_int()?;
    let count = ctx.params[2].as_int()?;
    let len = text.chars().count();
    let out = match usize::try_from(offset) {
        Ok(from) if from <= len => {
            let n = usize::try_from(count).unwrap_or(usize::MAX);
            text.chars().skip(from).take(n).collect()
        }
        _ => String::new(),
    };
    ctx.ret = Variable::String(out);
    Ok(())
}

/// `wstring::find(sub, start)` (handler 0x650550, helper 0x4c0f70): the character index of the
/// first `sub` at or after `start`, or -1. A start past the end (every negative one too) finds
/// nothing, but a start at the end finds an empty `sub` there.
fn find_sub_string(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = ctx.params[0].as_str()?;
    let sub = ctx.params[1].as_str()?;
    let start = ctx.params[2].as_int()?;
    let len = text.chars().count();
    let found = match usize::try_from(start) {
        Ok(from) if from <= len => {
            let rest: String = text.chars().skip(from).collect();
            rest.find(sub)
                .map(|byte| from + rest[..byte].chars().count())
        }
        _ => None,
    };
    ctx.ret = Variable::Int(found.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1));
    Ok(())
}

fn is_string_empty(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(i32::from(ctx.params[0].as_str()?.is_empty()));
    Ok(())
}

/// `ECSplitString(text)`: the non-empty pieces of `text` between commas, as an array of strings. Verified
/// against handler 0x672ea0: it splits on the wide string "," (0xae8300) with the helper 0x4c4c20, which skips an
/// empty piece (leading, doubled or trailing commas) and keeps the last piece.
fn ec_split_string(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let array = new_array();
    array.borrow_mut().extend(
        ctx.params[0]
            .as_str()?
            .split(',')
            .filter(|piece| !piece.is_empty())
            .map(|piece| Variable::String(piece.to_owned())),
    );
    ctx.ret = Variable::Array(array);
    Ok(())
}

fn resource_to_string(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = ctx.params[0].as_str()?.to_owned();
    ctx.ret = Variable::String(text);
    Ok(())
}

/// `%<width>.<decimals>f` of the float promoted to a double, as the engine's CRT prints it. That
/// CRT converts the double to 17 significant digits first and then rounds those digits half up
/// at the requested place (so 0.125 with two decimals gives 0.13, where C99 gives 0.12), and
/// pads on the left with spaces to `width`.
pub(crate) fn printf_f(value: f32, width: i32, decimals: i32) -> String {
    let decimals = usize::try_from(decimals).unwrap_or(0);
    let body = if value.is_nan() {
        "nan".to_owned()
    } else if value.is_infinite() {
        (if value.is_sign_negative() {
            "-inf"
        } else {
            "inf"
        })
        .to_owned()
    } else {
        let digits = fixed_digits(f64::from(value).abs(), decimals);
        if value.is_sign_negative() {
            format!("-{digits}")
        } else {
            digits
        }
    };
    let columns = usize::try_from(width).unwrap_or(0);
    format!("{body:>columns$}")
}

/// The non-negative finite `value` with `decimals` decimals, from its 17 significant digits,
/// rounded half up.
fn fixed_digits(value: f64, decimals: usize) -> String {
    let sci = format!("{value:.16e}");
    let (mantissa, exponent) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let (int_part, mut frac) = if exponent >= 0 {
        let int_len = exponent as usize + 1;
        let padded = format!("{digits:0<int_len$}");
        (padded[..int_len].to_owned(), padded[int_len..].to_owned())
    } else {
        (
            "0".to_owned(),
            format!("{}{digits}", "0".repeat((-exponent - 1) as usize)),
        )
    };
    while frac.len() < decimals + 1 {
        frac.push('0');
    }
    let round_up = frac.as_bytes()[decimals] >= b'5';
    let mut all: Vec<u8> = int_part
        .bytes()
        .chain(frac.bytes().take(decimals))
        .collect();
    if round_up {
        let mut i = all.len();
        loop {
            if i == 0 {
                all.insert(0, b'1');
                break;
            }
            i -= 1;
            if all[i] == b'9' {
                all[i] = b'0';
            } else {
                all[i] += 1;
                break;
            }
        }
    }
    let split = all.len() - decimals;
    let text = String::from_utf8(all).unwrap_or_default();
    if decimals == 0 {
        text
    } else {
        format!("{}.{}", &text[..split], &text[split..])
    }
}

/// C's isspace() in the "C" locale.
fn is_c_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0B' | '\x0C' | '\r')
}

/// `wcstol(text, &end, 0)` (the CRT routine at 0x8e8168): leading whitespace, an optional sign,
/// then base 10 if the first digit is 1 to 9, base 16 after `0x`/`0X`, else base 8. It parses the
/// longest valid prefix and the rest is ignored; no digits give 0, and a value outside `i32`
/// clamps to the limit.
pub(crate) fn wcstol(text: &str) -> i32 {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() && is_c_space(chars[i]) {
        i += 1;
    }
    let negative = match chars.get(i) {
        Some('-') => {
            i += 1;
            true
        }
        Some('+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let radix = match chars.get(i) {
        Some('1'..='9') => 10,
        _ if matches!(chars.get(i + 1), Some('x' | 'X')) => 16,
        _ => 8,
    };
    if radix == 16 && chars.get(i) == Some(&'0') {
        i += 2;
    }
    let mut magnitude: i64 = 0;
    while let Some(digit) = chars.get(i).and_then(|c| c.to_digit(radix)) {
        magnitude = (magnitude * i64::from(radix) + i64::from(digit)).min(1 << 40);
        i += 1;
    }
    let value = if negative { -magnitude } else { magnitude };
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// `wcstod(text, &end)` (0x8e83b2) for a decimal number: leading whitespace, an optional sign,
/// digits with an optional fraction and an optional exponent; the longest valid prefix is used
/// and no number gives 0.0. The CRT of this build does not read `inf`, `nan` or hex floats.
pub(crate) fn wcstod(text: &str) -> f64 {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() && is_c_space(chars[i]) {
        i += 1;
    }
    let start = i;
    if matches!(chars.get(i), Some('+' | '-')) {
        i += 1;
    }
    let digits = |from: usize| {
        chars[from..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count()
    };
    let int_digits = digits(i);
    i += int_digits;
    let mut frac_digits = 0;
    if chars.get(i) == Some(&'.') {
        frac_digits = digits(i + 1);
        if int_digits + frac_digits > 0 {
            i += 1 + frac_digits;
        }
    }
    if int_digits + frac_digits == 0 {
        return 0.0;
    }
    if matches!(chars.get(i), Some('e' | 'E')) {
        let mut j = i + 1;
        if matches!(chars.get(j), Some('+' | '-')) {
            j += 1;
        }
        let exp_digits = digits(j);
        if exp_digits > 0 {
            i = j + exp_digits;
        }
    }
    chars[start..i]
        .iter()
        .collect::<String>()
        .parse()
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use nwscript::Variable;

    use crate::script::host::{testing::invoke, DaHost};

    fn s(text: &str) -> Variable {
        Variable::String(text.to_owned())
    }

    fn text(v: Variable) -> String {
        v.as_str().expect("string").to_owned()
    }

    #[test]
    fn ec_split_string_skips_empty_pieces() {
        let mut world = crate::world::test_world();
        let mut host = DaHost::dao(&mut world);
        let Variable::Array(array) = invoke(&mut host, "ECSplitString", vec![s(",a,,bc,")]) else {
            panic!("ECSplitString returns an array");
        };
        let pieces: Vec<String> = array.borrow().iter().map(|v| text(v.clone())).collect();
        assert_eq!(pieces, ["a", "bc"]);
    }

    #[test]
    fn integers_to_and_from_text() {
        let mut world = crate::world::test_world();
        let mut host = DaHost::dao(&mut world);
        assert_eq!(
            text(invoke(&mut host, "IntToString", vec![Variable::Int(-42)])),
            "-42"
        );
        assert_eq!(
            text(invoke(
                &mut host,
                "IntToHexString",
                vec![Variable::Int(255)]
            )),
            "0x000000ff"
        );
        assert_eq!(
            text(invoke(&mut host, "IntToHexString", vec![Variable::Int(-1)])),
            "0xffffffff"
        );

        let parse = |host: &mut DaHost, input: &str| invoke(host, "StringToInt", vec![s(input)]);
        assert_eq!(parse(&mut host, "-7"), Variable::Int(-7));
        assert_eq!(parse(&mut host, "  0x1F "), Variable::Int(31));
        assert_eq!(parse(&mut host, "010"), Variable::Int(8));
        // wcstol parses the longest prefix and clamps; "08" stops at the 8 (octal): 0.
        assert_eq!(parse(&mut host, "08"), Variable::Int(0));
        assert_eq!(parse(&mut host, ""), Variable::Int(0));
        assert_eq!(parse(&mut host, "99999999999"), Variable::Int(i32::MAX));
        assert_eq!(parse(&mut host, "-99999999999"), Variable::Int(i32::MIN));
        assert_eq!(parse(&mut host, "12abc"), Variable::Int(12));
        assert_eq!(parse(&mut host, "abc"), Variable::Int(0));
    }

    #[test]
    fn floats_to_and_from_text() {
        let mut world = crate::world::test_world();
        let mut host = DaHost::dao(&mut world);
        let fmt = |host: &mut DaHost, value: f32, width: i32, decimals: i32| {
            text(invoke(
                host,
                "FloatToString",
                vec![
                    Variable::Float(value),
                    Variable::Int(width),
                    Variable::Int(decimals),
                ],
            ))
        };
        assert_eq!(fmt(&mut host, 1.5, 0, 2), "1.50");
        assert_eq!(fmt(&mut host, 1.5, 6, 2), "  1.50");
        assert_eq!(fmt(&mut host, 1.5, -6, 2), "1.50"); // a negative width is 0
        assert_eq!(fmt(&mut host, 1.5, 0, -1), "2"); // negative decimals are 0, halves round up
        assert_eq!(fmt(&mut host, 0.125, 0, 2), "0.13");
        assert_eq!(fmt(&mut host, 1.5, 0, 20), "1.500000000"); // at most 9 decimals
        assert_eq!(fmt(&mut host, 9.999, 0, 2), "10.00");
        assert_eq!(fmt(&mut host, -0.25, 0, 3), "-0.250");

        // The defaults are width 18 and 9 decimals.
        assert_eq!(
            text(invoke(
                &mut host,
                "FloatToString",
                vec![Variable::Float(1.5)]
            ))
            .len(),
            18
        );

        let parse = |host: &mut DaHost, input: &str| invoke(host, "StringToFloat", vec![s(input)]);
        assert_eq!(parse(&mut host, "2.5"), Variable::Float(2.5));
        assert_eq!(parse(&mut host, "x"), Variable::Float(0.0));
        assert_eq!(parse(&mut host, " 1.5abc"), Variable::Float(1.5));
        assert_eq!(parse(&mut host, "-.5e1x"), Variable::Float(-5.0));
        assert_eq!(parse(&mut host, "1e"), Variable::Float(1.0));
    }

    #[test]
    fn vectors_to_and_from_text() {
        let mut world = crate::world::test_world();
        let mut host = DaHost::dao(&mut world);
        let v = |x, y, z| Variable::Vector([x, y, z]);
        assert_eq!(
            text(invoke(&mut host, "VectorToString", vec![v(1.0, 2.0, 3.0)])),
            "1.000000 2.000000 3.000000"
        );

        let parse = |host: &mut DaHost, input: &str| invoke(host, "StringToVector", vec![s(input)]);
        // Handler 0x64fad0 never stores a parsed value: always the zero vector.
        assert_eq!(parse(&mut host, "1.0 2.0 3.0"), v(0.0, 0.0, 0.0));

        assert_eq!(parse(&mut host, "1 2"), v(0.0, 0.0, 0.0));
        assert_eq!(parse(&mut host, "1 x 3"), v(0.0, 0.0, 0.0));
    }

    #[test]
    fn characters() {
        let mut world = crate::world::test_world();
        let mut host = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut host, "CharToInt", vec![s("A")]),
            Variable::Int(65)
        );
        assert_eq!(
            invoke(&mut host, "CharToInt", vec![s("")]),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(&mut host, "CharToInt", vec![s("\u{e9}")]),
            Variable::Int(0xe9)
        );
        assert_eq!(
            text(invoke(&mut host, "IntToChar", vec![Variable::Int(65)])),
            "A"
        );
        // Only the low byte counts (0x141 is 'A'), and 0 ends the text at once.
        assert_eq!(
            text(invoke(&mut host, "IntToChar", vec![Variable::Int(0x141)])),
            "A"
        );
        assert_eq!(
            text(invoke(&mut host, "IntToChar", vec![Variable::Int(0)])),
            ""
        );
        // A byte of 0x80 or more is sign-extended to a 16-bit unit.
        assert_eq!(
            text(invoke(&mut host, "IntToChar", vec![Variable::Int(0xff)])),
            "\u{ffff}"
        );
    }

    #[test]
    fn case_length_and_emptiness() {
        let mut world = crate::world::test_world();
        let mut host = DaHost::dao(&mut world);
        assert_eq!(
            text(invoke(&mut host, "StringUpperCase", vec![s("abc1\u{e9}")])),
            "ABC1\u{e9}"
        );
        assert_eq!(
            text(invoke(&mut host, "StringLowerCase", vec![s("ABC")])),
            "abc"
        );
        assert_eq!(
            invoke(&mut host, "GetStringLength", vec![s("hello")]),
            Variable::Int(5)
        );
        assert_eq!(
            invoke(&mut host, "GetStringLength", vec![s("h\u{e9}llo")]),
            Variable::Int(5)
        );
        assert_eq!(
            invoke(&mut host, "IsStringEmpty", vec![s("")]),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(&mut host, "IsStringEmpty", vec![s("a")]),
            Variable::Int(0)
        );
        assert_eq!(
            text(invoke(&mut host, "ResourceToString", vec![s("x")])),
            "x"
        );
    }

    #[test]
    fn right_and_left() {
        let mut world = crate::world::test_world();
        let mut host = DaHost::dao(&mut world);
        let right = |host: &mut DaHost, n| {
            text(invoke(
                host,
                "StringRight",
                vec![s("abcdef"), Variable::Int(n)],
            ))
        };
        assert_eq!(right(&mut host, 2), "ef");
        assert_eq!(right(&mut host, 6), "abcdef");
        assert_eq!(right(&mut host, 0), "");
        // The count is unsigned and clamped to the length (handler 0x650030).
        assert_eq!(right(&mut host, 7), "abcdef");
        assert_eq!(right(&mut host, -1), "abcdef");

        let left = |host: &mut DaHost, n| {
            text(invoke(
                host,
                "StringLeft",
                vec![s("abcdef"), Variable::Int(n)],
            ))
        };
        assert_eq!(left(&mut host, 2), "ab");
        assert_eq!(left(&mut host, 0), "");
        // Verified against DAOrigins.exe: a negative count (unsigned in the engine) and a count
        // equal to or past the length both give the whole string.
        assert_eq!(left(&mut host, -1), "abcdef");
        assert_eq!(left(&mut host, 6), "abcdef");
        assert_eq!(left(&mut host, 9), "abcdef");
    }

    #[test]
    fn insert_sub_and_find() {
        let mut world = crate::world::test_world();
        let mut host = DaHost::dao(&mut world);
        let insert = |host: &mut DaHost, at| {
            text(invoke(
                host,
                "InsertString",
                vec![s("abef"), s("cd"), Variable::Int(at)],
            ))
        };
        assert_eq!(insert(&mut host, 2), "abcdef");
        assert_eq!(insert(&mut host, 0), "cdabef");
        assert_eq!(insert(&mut host, 4), "abefcd");
        // A position past the end (a negative one is unsigned) inserts nothing.
        assert_eq!(insert(&mut host, 99), "abef");
        assert_eq!(insert(&mut host, -1), "abef");

        let sub = |host: &mut DaHost, offset, count| {
            text(invoke(
                host,
                "SubString",
                vec![s("abcdef"), Variable::Int(offset), Variable::Int(count)],
            ))
        };
        assert_eq!(sub(&mut host, 1, 3), "bcd");
        assert_eq!(sub(&mut host, 4, 10), "ef");
        assert_eq!(sub(&mut host, 6, 1), "");
        assert_eq!(sub(&mut host, 0, 0), "");
        // Both arguments are unsigned: a negative count runs to the end, a negative offset is
        // past the end.
        assert_eq!(sub(&mut host, 2, -1), "cdef");
        assert_eq!(sub(&mut host, -1, 2), "");

        let find = |host: &mut DaHost, start| {
            invoke(
                host,
                "FindSubString",
                vec![s("abcabc"), s("bc"), Variable::Int(start)],
            )
        };
        assert_eq!(find(&mut host, 0), Variable::Int(1));
        assert_eq!(find(&mut host, 2), Variable::Int(4));
        assert_eq!(find(&mut host, 5), Variable::Int(-1));
        assert_eq!(find(&mut host, 6), Variable::Int(-1));
        assert_eq!(find(&mut host, -1), Variable::Int(-1));
        // `wstring::find` with an empty needle at the end answers the end.
        let empty = invoke(
            &mut host,
            "FindSubString",
            vec![s("abc"), s(""), Variable::Int(3)],
        );
        assert_eq!(empty, Variable::Int(3));
    }
}
