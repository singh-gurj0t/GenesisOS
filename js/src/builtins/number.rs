//! Number and Boolean: their constructors, Number's constants and tests,
//! and the formatting methods (`toFixed`, `toPrecision`, `toExponential`,
//! `toString(radix)`), which round the number's exact value as the
//! standard says.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{arg, constant, method};
use crate::interp::{Interp, Thrown, truthy};
use crate::number;
use crate::value::*;

fn this_number(interp: &mut Interp, this: &Value, name: &str) -> Thrown<f64> {
    match this {
        Value::Number(n) => Ok(*n),
        Value::Object(o) => match &o.borrow().kind {
            Kind::Boxed(Value::Number(n)) => Ok(*n),
            _ => interp.type_error(format!("Number.prototype.{name} requires that 'this' be a Number")),
        },
        _ => interp.type_error(format!("Number.prototype.{name} requires that 'this' be a Number")),
    }
}

/// The exact decimal digits of a positive finite number, and where the
/// point goes (value = 0.d1d2d3... × 10^point).
fn exact_digits(x: f64) -> (Vec<u8>, i32) {
    let text = format!("{x:.1100}");
    let (whole, frac) = text.split_once('.').unwrap_or((&text, ""));
    let mut digits: Vec<u8> = whole.bytes().chain(frac.bytes()).map(|b| b - b'0').collect();
    let mut point = whole.len() as i32;
    while digits.first() == Some(&0) {
        digits.remove(0);
        point -= 1;
    }
    while digits.last() == Some(&0) {
        digits.pop();
    }
    if digits.is_empty() {
        return (Vec::new(), 0);
    }
    (digits, point)
}

/// Rounds digits to `keep` digits, halves up; may carry into a new digit
/// (then point grows).
fn round_digits(digits: &[u8], point: i32, keep: i32) -> (Vec<u8>, i32) {
    if keep < 0 {
        return (Vec::new(), point);
    }
    let keep = keep as usize;
    if digits.len() <= keep {
        let mut d = digits.to_vec();
        d.resize(keep, 0);
        return (d, point);
    }
    let mut d = digits[..keep].to_vec();
    if digits[keep] >= 5 {
        let mut i = keep;
        loop {
            if i == 0 {
                d.insert(0, 1);
                d.pop();
                return (d, point + 1);
            }
            i -= 1;
            if d[i] == 9 {
                d[i] = 0;
            } else {
                d[i] += 1;
                break;
            }
        }
    }
    (d, point)
}

fn digits_text(d: &[u8]) -> String {
    d.iter().map(|&b| (b'0' + b) as char).collect()
}

pub fn to_fixed(x: f64, f: usize) -> String {
    let negative = x < 0.0;
    let (digits, point) = exact_digits(x.abs());
    // Digits up to `f` after the point.
    let keep = point + f as i32;
    let (d, point) = round_digits(&digits, point, keep);
    let mut out = String::new();
    if negative && d.iter().any(|&b| b != 0) {
        out.push('-');
    }
    let whole_len = point.max(0) as usize;
    let mut all: Vec<u8> = Vec::new();
    if point < 0 {
        all.extend(core::iter::repeat_n(0, (-point) as usize));
    }
    all.extend_from_slice(&d);
    all.resize(whole_len.max(0) + f + if point < 0 { 0 } else { 0 }, 0);
    let (int_part, frac_part) = if point >= 0 { all.split_at(whole_len.min(all.len())) } else { (&[][..], &all[..]) };
    let int_text = if int_part.is_empty() { String::from("0") } else { digits_text(int_part) };
    out.push_str(&int_text);
    if f > 0 {
        out.push('.');
        let mut frac = digits_text(frac_part);
        while frac.len() < f {
            frac.push('0');
        }
        out.push_str(&frac[..f]);
    }
    out
}

fn to_exponential(x: f64, fraction: Option<usize>) -> String {
    let negative = x < 0.0;
    let x = x.abs();
    let sign = if negative { "-" } else { "" };
    if x == 0.0 {
        let f = fraction.unwrap_or(0);
        let zeros = if f > 0 { format!(".{}", "0".repeat(f)) } else { String::new() };
        return format!("{sign}0{zeros}e+0");
    }
    let (digits, point) = match fraction {
        Some(f) => {
            let (d, p) = exact_digits(x);
            round_digits(&d, p, f as i32 + 1)
        }
        None => {
            // As few digits as tell the number apart.
            let text = format!("{x:e}");
            let (mantissa, exp) = text.split_once('e').unwrap();
            let digits: Vec<u8> = mantissa.bytes().filter(|b| b.is_ascii_digit()).map(|b| b - b'0').collect();
            (digits, exp.parse::<i32>().unwrap() + 1)
        }
    };
    let e = point - 1;
    let first = (b'0' + digits[0]) as char;
    let rest = digits_text(&digits[1..]);
    let body = if rest.is_empty() { String::from(first) } else { format!("{first}.{rest}") };
    format!("{sign}{body}e{}{}", if e >= 0 { "+" } else { "-" }, e.abs())
}

fn to_precision(x: f64, p: usize) -> String {
    let negative = x < 0.0;
    let x = x.abs();
    let sign = if negative { "-" } else { "" };
    if x == 0.0 {
        let zeros = if p > 1 { format!(".{}", "0".repeat(p - 1)) } else { String::new() };
        return format!("{sign}0{zeros}");
    }
    let (d, point) = exact_digits(x);
    let (digits, point) = round_digits(&d, point, p as i32);
    let e = point - 1;
    if e < -6 || e >= p as i32 {
        let first = (b'0' + digits[0]) as char;
        let rest = digits_text(&digits[1..]);
        let body = if rest.is_empty() { String::from(first) } else { format!("{first}.{rest}") };
        return format!("{sign}{body}e{}{}", if e >= 0 { "+" } else { "-" }, e.abs());
    }
    let text = digits_text(&digits);
    if e >= 0 {
        let whole = (e + 1) as usize;
        if whole >= text.len() {
            return format!("{sign}{text}");
        }
        return format!("{sign}{}.{}", &text[..whole], &text[whole..]);
    }
    format!("{sign}0.{}{text}", "0".repeat((-e - 1) as usize))
}

pub fn install(interp: &mut Interp) {
    let proto = interp.protos.number.clone();
    let ctor = super::constructor(
        interp,
        "Number",
        1,
        |i, this, a| {
            let n = match a.first() {
                None => 0.0,
                Some(v) => match i.to_numeric(v)? {
                    Value::BigInt(b) => b.to_f64(),
                    Value::Number(n) => n,
                    _ => f64::NAN,
                },
            };
            if let Value::Object(o) = this
                && !i.new_target.is_undefined()
            {
                o.borrow_mut().kind = Kind::Boxed(Value::Number(n));
                return Ok(this.clone());
            }
            Ok(Value::Number(n))
        },
        &proto,
    );
    for (name, value) in [
        ("MAX_SAFE_INTEGER", 9_007_199_254_740_991.0),
        ("MIN_SAFE_INTEGER", -9_007_199_254_740_991.0),
        ("EPSILON", f64::EPSILON),
        ("MAX_VALUE", f64::MAX),
        ("MIN_VALUE", 5e-324),
        ("POSITIVE_INFINITY", f64::INFINITY),
        ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
        ("NaN", f64::NAN),
    ] {
        constant(&ctor, name, Value::Number(value));
    }
    method(interp, &ctor, "isInteger", 1, |_, _, a| Ok(Value::Bool(matches!(arg(a, 0), Value::Number(n) if n.is_finite() && libm::trunc(n) == n))));
    method(interp, &ctor, "isSafeInteger", 1, |_, _, a| Ok(Value::Bool(matches!(arg(a, 0), Value::Number(n) if n.is_finite() && libm::trunc(n) == n && n.abs() <= 9_007_199_254_740_991.0))));
    method(interp, &ctor, "isFinite", 1, |_, _, a| Ok(Value::Bool(matches!(arg(a, 0), Value::Number(n) if n.is_finite()))));
    method(interp, &ctor, "isNaN", 1, |_, _, a| Ok(Value::Bool(matches!(arg(a, 0), Value::Number(n) if n.is_nan()))));
    method(interp, &proto, "toString", 1, |i, this, a| {
        let n = this_number(i, this, "toString")?;
        let radix = match arg(a, 0) {
            Value::Undefined => 10.0,
            r => i.to_integer(&r)?,
        };
        if !(2.0..=36.0).contains(&radix) {
            return i.throw("RangeError", "toString() radix must be between 2 and 36");
        }
        Ok(Value::string(number::to_radix(n, radix as u32)))
    });
    method(interp, &proto, "toFixed", 1, |i, this, a| {
        let n = this_number(i, this, "toFixed")?;
        let digits = i.to_integer(&arg(a, 0))?;
        if !(0.0..=100.0).contains(&digits) {
            return i.throw("RangeError", "toFixed() digits argument must be between 0 and 100");
        }
        if !n.is_finite() || n.abs() >= 1e21 {
            return Ok(Value::string(number::to_string(n)));
        }
        Ok(Value::string(to_fixed(n, digits as usize)))
    });
    method(interp, &proto, "toPrecision", 1, |i, this, a| {
        let n = this_number(i, this, "toPrecision")?;
        if arg(a, 0).is_undefined() {
            return Ok(Value::string(number::to_string(n)));
        }
        let p = i.to_integer(&arg(a, 0))?;
        if !n.is_finite() {
            return Ok(Value::string(number::to_string(n)));
        }
        if !(1.0..=100.0).contains(&p) {
            return i.throw("RangeError", "toPrecision() argument must be between 1 and 100");
        }
        Ok(Value::string(to_precision(n, p as usize)))
    });
    method(interp, &proto, "toExponential", 1, |i, this, a| {
        let n = this_number(i, this, "toExponential")?;
        let f = arg(a, 0);
        let digits = i.to_integer(&f)?;
        if !n.is_finite() {
            return Ok(Value::string(number::to_string(n)));
        }
        if !(0.0..=100.0).contains(&digits) {
            return i.throw("RangeError", "toExponential() argument must be between 0 and 100");
        }
        Ok(Value::string(to_exponential(n, if f.is_undefined() { None } else { Some(digits as usize) })))
    });
    method(interp, &proto, "valueOf", 0, |i, this, _| Ok(Value::Number(this_number(i, this, "valueOf")?)));
    method(interp, &proto, "toLocaleString", 0, |i, this, a| {
        let n = this_number(i, this, "toLocaleString")?;
        super::intl::format_number_with(i, n, &arg(a, 0), &arg(a, 1))
    });

    let boolean_proto = interp.protos.boolean.clone();
    super::constructor(
        interp,
        "Boolean",
        1,
        |i, this, a| {
            let b = truthy(&arg(a, 0));
            if let Value::Object(o) = this
                && !i.new_target.is_undefined()
            {
                o.borrow_mut().kind = Kind::Boxed(Value::Bool(b));
                return Ok(this.clone());
            }
            Ok(Value::Bool(b))
        },
        &boolean_proto,
    );
    fn this_bool(interp: &Interp, this: &Value) -> Thrown<bool> {
        match this {
            Value::Bool(b) => Ok(*b),
            Value::Object(o) => match &o.borrow().kind {
                Kind::Boxed(Value::Bool(b)) => Ok(*b),
                _ => interp.type_error("Boolean.prototype method called on incompatible receiver"),
            },
            _ => interp.type_error("Boolean.prototype method called on incompatible receiver"),
        }
    }
    method(interp, &boolean_proto, "toString", 0, |i, this, _| Ok(Value::str(if this_bool(i, this)? { "true" } else { "false" })));
    method(interp, &boolean_proto, "valueOf", 0, |i, this, _| Ok(Value::Bool(this_bool(i, this)?)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(to_fixed(2.5, 0), "3");
        assert_eq!(to_fixed(1.125, 2), "1.13");
        assert_eq!(to_fixed(1.005, 2), "1.00");
        assert_eq!(to_fixed(0.000001, 2), "0.00");
        assert_eq!(to_fixed(-1.5, 0), "-2");
        assert_eq!(to_fixed(1234.5678, 1), "1234.6");
        assert_eq!(to_fixed(0.5, 3), "0.500");
        assert_eq!(to_precision(123.456, 4), "123.5");
        assert_eq!(to_precision(0.000123, 2), "0.00012");
        assert_eq!(to_precision(123456.0, 2), "1.2e+5");
        assert_eq!(to_exponential(123456.0, Some(2)), "1.23e+5");
        assert_eq!(to_exponential(0.00015, None), "1.5e-4");
    }
}
