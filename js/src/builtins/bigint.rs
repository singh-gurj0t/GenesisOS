//! BigInt: `BigInt(x)`, `asIntN`, `asUintN`, `toString(radix)`, and the
//! operators on BigInts.

use alloc::format;
use alloc::rc::Rc;

use super::{arg, method};
use crate::bigint::BigInt;
use crate::interp::{Interp, Thrown};
use crate::shape;
use crate::value::*;

/// ToBigInt.
pub fn to_bigint(interp: &mut Interp, v: &Value) -> Thrown<Rc<BigInt>> {
    let p = interp.to_primitive_hint(v, "number")?;
    match &p {
        Value::BigInt(b) => Ok(b.clone()),
        Value::Bool(b) => Ok(Rc::new(BigInt::from_i64(*b as i64))),
        Value::String(s) => match BigInt::parse(s) {
            Some(b) => Ok(Rc::new(b)),
            None => interp.throw("SyntaxError", format!("Cannot convert {s} to a BigInt")),
        },
        Value::Number(_) => {
            let what = interp.display(&p);
            interp.type_error(format!("Cannot convert {what} to a BigInt"))
        }
        _ => {
            let what = interp.display(&p);
            interp.type_error(format!("Cannot convert {what} to a BigInt"))
        }
    }
}

/// An arithmetic or bitwise operator on two BigInts.
pub fn binary(interp: &mut Interp, x: &BigInt, y: &BigInt, op: &str) -> Thrown<Value> {
    let r = match op {
        "-" => x.sub(y),
        "*" => x.mul(y),
        "/" => match x.div_rem(y) {
            Some((q, _)) => q,
            None => return interp.throw("RangeError", "Division by zero"),
        },
        "%" => match x.div_rem(y) {
            Some((_, r)) => r,
            None => return interp.throw("RangeError", "Division by zero"),
        },
        "**" => {
            if y.negative {
                return interp.throw("RangeError", "Exponent must be non-negative");
            }
            if y.limbs.len() > 1 {
                return interp.throw("RangeError", "Maximum BigInt size exceeded");
            }
            let e = y.limbs.first().copied().unwrap_or(0);
            if x.limbs.len() as u64 * e as u64 > 1 << 20 {
                return interp.throw("RangeError", "Maximum BigInt size exceeded");
            }
            x.pow(e)
        }
        "&" => x.and(y),
        "|" => x.or(y),
        "^" => x.xor(y),
        "<<" | ">>" => {
            let shift = y.to_i64_wrapping();
            if y.limbs.len() > 1 || shift.abs() > 1 << 24 {
                return interp.throw("RangeError", "Maximum BigInt size exceeded");
            }
            if op == "<<" { x.shl(shift) } else { x.shr(shift) }
        }
        ">>>" => return interp.type_error("BigInts have no unsigned right shift, use >> instead"),
        _ => return interp.type_error("Invalid BigInt operation"),
    };
    Ok(Value::BigInt(Rc::new(r)))
}

fn this_bigint(interp: &Interp, this: &Value) -> Thrown<Rc<BigInt>> {
    match this {
        Value::BigInt(b) => Ok(b.clone()),
        Value::Object(o) => match &o.borrow().kind {
            Kind::Boxed(Value::BigInt(b)) => Ok(b.clone()),
            _ => interp.type_error("BigInt.prototype method called on incompatible receiver"),
        },
        _ => interp.type_error("BigInt.prototype method called on incompatible receiver"),
    }
}

pub fn install(interp: &mut Interp) {
    let proto = interp.protos.bigint.clone();
    let ctor = super::constructor(
        interp,
        "BigInt",
        1,
        |i, _, a| {
            if !i.new_target.is_undefined() {
                return i.type_error("BigInt is not a constructor");
            }
            let v = arg(a, 0);
            let p = i.to_primitive_hint(&v, "number")?;
            if let Value::Number(n) = p {
                if !n.is_finite() || crate::number::fract(n) != 0.0 {
                    let what = crate::number::to_string(n);
                    return i.throw("RangeError", format!("The number {what} cannot be converted to a BigInt because it is not an integer"));
                }
                return Ok(Value::BigInt(Rc::new(BigInt::from_f64(n))));
            }
            Ok(Value::BigInt(to_bigint(i, &p)?))
        },
        &proto,
    );
    ctor.borrow_mut().flags &= !IS_CONSTRUCTOR;
    method(interp, &ctor, "asIntN", 2, |i, _, a| {
        let bits = i.to_integer(&arg(a, 0))?;
        let b = to_bigint(i, &arg(a, 1))?;
        if !(0.0..=9007199254740991.0).contains(&bits) {
            return i.throw("RangeError", "Invalid value: not (convertible to) a safe integer");
        }
        Ok(Value::BigInt(Rc::new(b.as_int_n(bits.min((1 << 20) as f64) as u32))))
    });
    method(interp, &ctor, "asUintN", 2, |i, _, a| {
        let bits = i.to_integer(&arg(a, 0))?;
        let b = to_bigint(i, &arg(a, 1))?;
        if !(0.0..=9007199254740991.0).contains(&bits) {
            return i.throw("RangeError", "Invalid value: not (convertible to) a safe integer");
        }
        Ok(Value::BigInt(Rc::new(b.as_uint_n(bits.min((1 << 20) as f64) as u32))))
    });
    method(interp, &proto, "toString", 0, |i, this, a| {
        let b = this_bigint(i, this)?;
        let radix = match arg(a, 0) {
            Value::Undefined => 10.0,
            v => i.to_integer(&v)?,
        };
        if !(2.0..=36.0).contains(&radix) {
            return i.throw("RangeError", "toString() radix must be between 2 and 36");
        }
        Ok(Value::string(b.to_string_radix(radix as u32)))
    });
    method(interp, &proto, "toLocaleString", 0, |i, this, _| {
        let b = this_bigint(i, this)?;
        Ok(Value::string(super::intl::group_digits(&b.to_string_radix(10))))
    });
    method(interp, &proto, "valueOf", 0, |i, this, _| Ok(Value::BigInt(this_bigint(i, this)?)));
    proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("BigInt"), shape::CONFIGURABLE);
}
