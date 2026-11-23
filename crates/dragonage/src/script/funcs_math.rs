//! Pure math routines from `functions_math.cpp`.
//!
//! Left out: `Random` and `RandomFloat`. They draw from the engine's global
//! RNG, so there is no fixed result to check them against.

use nwscript::{Error, FunctionContext, Variable};

use super::host::{DaHost, RoutineFn};

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, RoutineFn)] = &[
    ("abs", abs),
    ("fabs", fabs),
    ("cos", cos),
    ("sin", sin),
    ("tan", tan),
    ("acos", acos),
    ("asin", asin),
    ("atan", atan),
    ("log", log),
    ("pow", pow),
    ("sqrt", sqrt),
    ("IntToFloat", int_to_float),
    ("FloatToInt", float_to_int),
    ("Vector", vector),
    ("IsVectorEmpty", is_vector_empty),
    ("GetVectorMagnitude", vector_magnitude),
    ("GetVectorNormalize", vector_normalize),
    ("GetArraySize", array_size),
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

/// A one-argument float routine.
fn float1(ctx: &mut FunctionContext<'_>, f: fn(f32) -> f32) -> Result<(), Error> {
    ctx.ret = Variable::Float(f(ctx.params[0].as_float()?));
    Ok(())
}

fn abs(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    // C's abs() overflows on INT_MIN; wrapping matches the usual result.
    ctx.ret = Variable::Int(ctx.params[0].as_int()?.wrapping_abs());
    Ok(())
}

fn fabs(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    float1(ctx, f32::abs)
}

fn cos(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    float1(ctx, f32::cos)
}

fn sin(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    float1(ctx, f32::sin)
}

fn tan(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    float1(ctx, f32::tan)
}

fn acos(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    float1(ctx, f32::acos)
}

/// The engine's degrees-to-radians factor, a double constant at 0xaf14c0 (not exactly pi/180).
pub(crate) const DEG_TO_RAD: f64 = 0.017453279346227646;
/// The engine's radians-to-degrees factor, a double constant at 0xaf0e50 (not exactly 180/pi).
pub(crate) const RAD_TO_DEG: f64 = 57.29582595825195;

/// Handler 0x64edb0 multiplies the argument by [`DEG_TO_RAD`] before taking the arcsine and does
/// not scale the result back. That looks like an engine bug, but it is what the binary does.
fn asin(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    float1(ctx, |x| (f64::from(x) * DEG_TO_RAD).asin() as f32)
}

/// Handler 0x64ee20: the same pre-scaling as [`asin`].
fn atan(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    float1(ctx, |x| (f64::from(x) * DEG_TO_RAD).atan() as f32)
}

/// Natural logarithm: C's `logf`, not `log10`. Handler 0x64ee90 answers 0.0 unless the argument
/// is greater than zero.
fn log(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    float1(ctx, |x| if x > 0.0 { x.ln() } else { 0.0 })
}

fn pow(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let base = ctx.params[0].as_float()?;
    let exponent = ctx.params[1].as_float()?;
    // Handler 0x64ef00: a zero base with a negative exponent answers 0.0 (C gives infinity).
    let value = if base == 0.0 && exponent < 0.0 {
        0.0
    } else {
        base.powf(exponent)
    };
    ctx.ret = Variable::Float(value);
    Ok(())
}

/// Handler 0x64efa0 answers 0.0 unless the argument is greater than zero.
fn sqrt(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    float1(ctx, |x| if x > 0.0 { x.sqrt() } else { 0.0 })
}

fn int_to_float(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Float(ctx.params[0].as_int()? as f32);
    Ok(())
}

/// Truncates toward zero. C leaves out-of-range values undefined; Rust saturates.
fn float_to_int(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(ctx.params[0].as_float()? as i32);
    Ok(())
}

fn vector(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let x = ctx.params[0].as_float()?;
    let y = ctx.params[1].as_float()?;
    let z = ctx.params[2].as_float()?;
    ctx.ret = Variable::Vector([x, y, z]);
    Ok(())
}

/// Handler 0x64f010: exactly zero in all three components (no epsilon).
fn is_vector_empty(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let [x, y, z] = ctx.params[0].as_vector()?;
    let empty = x == 0.0 && y == 0.0 && z == 0.0;
    ctx.ret = Variable::Int(i32::from(empty));
    Ok(())
}

fn vector_magnitude(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let [x, y, z] = ctx.params[0].as_vector()?;
    ctx.ret = Variable::Float((x * x + y * y + z * z).sqrt());
    Ok(())
}

/// The engine's vector normalizer (0x451a30): a squared length of at most 1e-6 gives the fixed
/// vector (1, 0, 0); otherwise each component is multiplied by the reciprocal of the length.
pub(crate) fn normalized(v: [f32; 3]) -> [f32; 3] {
    let [x, y, z] = v;
    let squared = z * z + (x * x + y * y);
    // (NaN also takes this branch, as the engine's comparison does.)
    if squared.partial_cmp(&1e-6) != Some(std::cmp::Ordering::Greater) {
        return [1.0, 0.0, 0.0];
    }
    let inverse = 1.0 / squared.sqrt();
    [x * inverse, y * inverse, z * inverse]
}

/// Handler 0x64f1b0 normalizes only when all three components are non-zero (the test is three
/// `!= 0` checks, not a length test); a vector with any zero component answers (0, 0, 0).
fn vector_normalize(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let v @ [x, y, z] = ctx.params[0].as_vector()?;
    ctx.ret = Variable::Vector(if x != 0.0 && y != 0.0 && z != 0.0 {
        normalized(v)
    } else {
        [0.0; 3]
    });
    Ok(())
}

/// The element count of an array. Any other value counts as an empty array.
fn array_size(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let len = match &ctx.params[0] {
        Variable::Array(array) => array.borrow().len(),
        _ => 0,
    };
    ctx.ret = Variable::Int(i32::try_from(len).unwrap_or(i32::MAX));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::f32::consts::{E, FRAC_PI_2};

    use nwscript::{new_array, Variable};

    use crate::script::host::{testing::invoke, DaHost};

    fn float(v: &Variable) -> f32 {
        v.as_float().expect("float")
    }

    fn assert_near(actual: f32, expected: f32) {
        assert!((actual - expected).abs() < 1e-5, "{actual} != {expected}");
    }

    #[test]
    fn integer_and_float_conversions() {
        let mut world = crate::world::test_world();
        let mut host = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut host, "abs", vec![Variable::Int(-5)]),
            Variable::Int(5)
        );
        assert_eq!(
            invoke(&mut host, "abs", vec![Variable::Int(7)]),
            Variable::Int(7)
        );
        assert_eq!(
            invoke(&mut host, "fabs", vec![Variable::Float(-2.5)]),
            Variable::Float(2.5)
        );
        assert_eq!(
            invoke(&mut host, "IntToFloat", vec![Variable::Int(3)]),
            Variable::Float(3.0)
        );
        assert_eq!(
            invoke(&mut host, "FloatToInt", vec![Variable::Float(3.9)]),
            Variable::Int(3)
        );
        assert_eq!(
            invoke(&mut host, "FloatToInt", vec![Variable::Float(-3.9)]),
            Variable::Int(-3)
        );
    }

    #[test]
    fn trigonometry_and_powers() {
        let mut world = crate::world::test_world();
        let mut host = DaHost::dao(&mut world);
        let call = |host: &mut DaHost, name: &str, x: f32| {
            float(&invoke(host, name, vec![Variable::Float(x)]))
        };

        assert_near(call(&mut host, "sin", 0.0), 0.0);
        assert_near(call(&mut host, "cos", 0.0), 1.0);
        assert_near(call(&mut host, "tan", 0.0), 0.0);
        // asin and atan scale their argument by pi/180 first (see `engine_quirks_of_the_float_routines`).
        assert_near(call(&mut host, "acos", 1.0), 0.0);
        assert_near(call(&mut host, "acos", 0.0), FRAC_PI_2);
        assert_near(call(&mut host, "asin", 0.0), 0.0);
        assert_near(call(&mut host, "atan", 0.0), 0.0);
        assert_near(call(&mut host, "sqrt", 16.0), 4.0);
        // Natural logarithm, not log10.
        assert_near(call(&mut host, "log", E), 1.0);
        assert_near(call(&mut host, "log", 100.0), 2.0 * std::f32::consts::LN_10);

        let pow = invoke(
            &mut host,
            "pow",
            vec![Variable::Float(2.0), Variable::Float(10.0)],
        );
        assert_near(float(&pow), 1024.0);
    }

    #[test]
    fn vectors() {
        let mut world = crate::world::test_world();
        let mut host = DaHost::dao(&mut world);
        let v = |x, y, z| Variable::Vector([x, y, z]);

        assert_eq!(
            invoke(
                &mut host,
                "Vector",
                vec![
                    Variable::Float(1.0),
                    Variable::Float(2.0),
                    Variable::Float(3.0)
                ]
            ),
            v(1.0, 2.0, 3.0)
        );
        assert_eq!(
            invoke(&mut host, "IsVectorEmpty", vec![v(0.0, 0.0, 0.0)]),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(&mut host, "IsVectorEmpty", vec![v(0.0, 1e-6, 0.0)]),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(&mut host, "IsVectorEmpty", vec![v(0.0, 0.1, 0.0)]),
            Variable::Int(0)
        );

        let magnitude = invoke(&mut host, "GetVectorMagnitude", vec![v(3.0, 4.0, 0.0)]);
        assert_near(float(&magnitude), 5.0);

        match invoke(&mut host, "GetVectorNormalize", vec![v(1.0, 2.0, 2.0)]) {
            Variable::Vector([x, y, z]) => {
                assert_near(x, 1.0 / 3.0);
                assert_near(y, 2.0 / 3.0);
                assert_near(z, 2.0 / 3.0);
            }
            other => panic!("expected a vector, got {other:?}"),
        }
        // Handler 0x64f1b0 normalizes only when no component is zero; otherwise (0, 0, 0).
        assert_eq!(
            invoke(&mut host, "GetVectorNormalize", vec![v(0.0, 3.0, 4.0)]),
            v(0.0, 0.0, 0.0)
        );
        // The engine's normalizer (0x451a30) answers (1, 0, 0) for a tiny vector.
        assert_eq!(super::normalized([0.0, 0.0, 0.0]), [1.0, 0.0, 0.0]);
        assert_eq!(super::normalized([0.0, 2.0, 0.0]), [0.0, 1.0, 0.0]);
    }

    /// Handlers 0x64edb0 and 0x64ee20 scale the argument by pi/180 first; log, sqrt and pow have
    /// the guards of 0x64ee90, 0x64efa0 and 0x64ef00.
    #[test]
    fn engine_quirks_of_the_float_routines() {
        let mut world = crate::world::test_world();
        let mut host = DaHost::dao(&mut world);
        let call = |host: &mut DaHost, name: &str, x: f32| {
            float(&invoke(host, name, vec![Variable::Float(x)]))
        };
        assert_near(call(&mut host, "asin", 30.0), 0.5235984f32.asin());
        assert_near(
            call(&mut host, "atan", 45.0),
            std::f32::consts::FRAC_PI_4.atan(),
        );
        assert_eq!(call(&mut host, "log", 0.0), 0.0);
        assert_eq!(call(&mut host, "log", -3.0), 0.0);
        assert_eq!(call(&mut host, "sqrt", -4.0), 0.0);
        assert_eq!(call(&mut host, "sqrt", 0.0), 0.0);
        let pow = |host: &mut DaHost, a: f32, b: f32| {
            float(&invoke(
                host,
                "pow",
                vec![Variable::Float(a), Variable::Float(b)],
            ))
        };
        assert_eq!(pow(&mut host, 0.0, -1.0), 0.0);
        assert_eq!(pow(&mut host, 0.0, 2.0), 0.0);
        assert_near(pow(&mut host, 4.0, 0.5), 2.0);
    }

    #[test]
    fn array_size_counts_elements() {
        let mut world = crate::world::test_world();
        let mut host = DaHost::dao(&mut world);
        let array = new_array();
        for i in 0..3 {
            array.borrow_mut().push(Variable::Int(i));
        }
        assert_eq!(
            invoke(&mut host, "GetArraySize", vec![Variable::Array(array)]),
            Variable::Int(3)
        );
        assert_eq!(
            invoke(&mut host, "GetArraySize", vec![Variable::Int(9)]),
            Variable::Int(0)
        );
    }
}
