//! Math.

use super::{arg, constant, method};
use crate::interp::Interp;
use crate::number;
use crate::shape;
use crate::value::*;

pub fn round(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let r = libm::floor(x);
    let result = if x - r >= 0.5 { r + 1.0 } else { r };
    // -0.4 rounds to -0.
    if result == 0.0 && x < 0.0 { -0.0 } else { result }
}

pub fn install(interp: &mut Interp) {
    let math = interp.object();
    for (name, value) in [
        ("PI", core::f64::consts::PI),
        ("E", core::f64::consts::E),
        ("LN2", core::f64::consts::LN_2),
        ("LN10", core::f64::consts::LN_10),
        ("LOG2E", core::f64::consts::LOG2_E),
        ("LOG10E", core::f64::consts::LOG10_E),
        ("SQRT2", core::f64::consts::SQRT_2),
        ("SQRT1_2", core::f64::consts::FRAC_1_SQRT_2),
    ] {
        constant(&math, name, Value::Number(value));
    }
    math.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("Math"), shape::CONFIGURABLE);
    macro_rules! unary {
        ($name:expr, $f:expr) => {
            method(interp, &math, $name, 1, |i, _, a| {
                let x = i.to_number(&arg(a, 0))?;
                let f: fn(f64) -> f64 = $f;
                Ok(Value::Number(f(x)))
            });
        };
    }
    unary!("abs", libm::fabs);
    unary!("floor", libm::floor);
    unary!("ceil", libm::ceil);
    unary!("round", round);
    unary!("trunc", libm::trunc);
    unary!("sign", |x| if x.is_nan() || x == 0.0 { x } else if x > 0.0 { 1.0 } else { -1.0 });
    unary!("sqrt", libm::sqrt);
    unary!("cbrt", libm::cbrt);
    unary!("exp", libm::exp);
    unary!("expm1", libm::expm1);
    unary!("log", libm::log);
    unary!("log1p", libm::log1p);
    unary!("log2", libm::log2);
    unary!("log10", libm::log10);
    unary!("sin", libm::sin);
    unary!("cos", libm::cos);
    unary!("tan", libm::tan);
    unary!("asin", libm::asin);
    unary!("acos", libm::acos);
    unary!("atan", libm::atan);
    unary!("sinh", libm::sinh);
    unary!("cosh", libm::cosh);
    unary!("tanh", libm::tanh);
    unary!("asinh", libm::asinh);
    unary!("acosh", libm::acosh);
    unary!("atanh", libm::atanh);
    unary!("fround", |x| x as f32 as f64);
    unary!("clz32", |x| number::to_uint32(x).leading_zeros() as f64);
    method(interp, &math, "atan2", 2, |i, _, a| {
        let y = i.to_number(&arg(a, 0))?;
        let x = i.to_number(&arg(a, 1))?;
        Ok(Value::Number(libm::atan2(y, x)))
    });
    method(interp, &math, "pow", 2, |i, _, a| {
        let x = i.to_number(&arg(a, 0))?;
        let y = i.to_number(&arg(a, 1))?;
        Ok(Value::Number(number::pow(x, y)))
    });
    method(interp, &math, "imul", 2, |i, _, a| {
        let x = i.to_int32(&arg(a, 0))?;
        let y = i.to_int32(&arg(a, 1))?;
        Ok(Value::Number(x.wrapping_mul(y) as f64))
    });
    method(interp, &math, "max", 2, |i, _, a| {
        let mut best = f64::NEG_INFINITY;
        let mut nan = false;
        for v in a {
            let n = i.to_number(v)?;
            if n.is_nan() {
                nan = true;
            } else if n > best || (n == 0.0 && best == 0.0 && !n.is_sign_negative()) {
                best = n;
            }
        }
        Ok(Value::Number(if nan { f64::NAN } else { best }))
    });
    method(interp, &math, "min", 2, |i, _, a| {
        let mut best = f64::INFINITY;
        let mut nan = false;
        for v in a {
            let n = i.to_number(v)?;
            if n.is_nan() {
                nan = true;
            } else if n < best || (n == 0.0 && best == 0.0 && n.is_sign_negative()) {
                best = n;
            }
        }
        Ok(Value::Number(if nan { f64::NAN } else { best }))
    });
    method(interp, &math, "hypot", 2, |i, _, a| {
        let mut sum = 0.0;
        let mut inf = false;
        let mut nan = false;
        for v in a {
            let n = i.to_number(v)?;
            if n.is_infinite() {
                inf = true;
            }
            if n.is_nan() {
                nan = true;
            }
            sum += n * n;
        }
        Ok(Value::Number(if inf { f64::INFINITY } else if nan { f64::NAN } else { libm::sqrt(sum) }))
    });
    method(interp, &math, "random", 0, |i, _, _| Ok(Value::Number(i.next_random())));
    interp.global.define("Math", Value::Object(math), false);
}
