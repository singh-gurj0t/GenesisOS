//! The global object's own functions and values: `globalThis`, `parseInt`,
//! `parseFloat`, `isNaN`, `isFinite`, the URI functions, `escape`,
//! `eval`, and `console`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{arg, constant, method};
use crate::interp::{Interp, Thrown};
use crate::number;
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

const URI_RESERVED: &str = ";/?:@&=+$,#";
const URI_UNESCAPED: &str = "-_.!~*'()";

fn encode(interp: &mut Interp, text: &str, keep: &str) -> Thrown<Value> {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || URI_UNESCAPED.contains(c) || keep.contains(c) {
            out.push(c);
        } else if c == '\u{FFFD}' && text.contains('\u{FFFD}') && false {
            return interp.throw("URIError", "URI malformed");
        } else {
            let mut buffer = [0u8; 4];
            for b in c.encode_utf8(&mut buffer).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    Ok(Value::string(out))
}

fn decode(interp: &mut Interp, text: &str, keep: &str) -> Thrown<Value> {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = |at: usize| text.get(at..at + 2).and_then(|h| u8::from_str_radix(h, 16).ok());
            let Some(first) = hex(i + 1) else { return interp.throw("URIError", "URI malformed") };
            // A whole UTF-8 sequence.
            let len = match first {
                0x00..=0x7F => 1,
                0xC0..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF7 => 4,
                _ => return interp.throw("URIError", "URI malformed"),
            };
            let mut seq = Vec::new();
            for k in 0..len {
                let at = i + k * 3;
                if bytes.get(at) != Some(&b'%') {
                    return interp.throw("URIError", "URI malformed");
                }
                let Some(b) = hex(at + 1) else { return interp.throw("URIError", "URI malformed") };
                seq.push(b);
            }
            let Ok(s) = core::str::from_utf8(&seq) else { return interp.throw("URIError", "URI malformed") };
            let c = s.chars().next().unwrap();
            if len == 1 && keep.contains(c) {
                out.extend_from_slice(&bytes[i..i + 3]);
            } else {
                out.extend_from_slice(&seq);
            }
            i += len * 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(Value::string(String::from_utf8_lossy(&out).into_owned()))
}

/// `eval(code)`: runs code in the global scope (not the caller's).
fn eval(interp: &mut Interp, _: &Value, args: &[Value]) -> Thrown<Value> {
    let Value::String(code) = arg(args, 0) else { return Ok(arg(args, 0)) };
    let compiled = interp.compile_script(&code, "", crate::parser::Goal::Script)?;
    let global = Value::Object(interp.global.clone());
    interp.run_top_level(compiled, global)
}

fn console_line(interp: &mut Interp, args: &[Value]) -> Thrown<String> {
    // printf-style %s, %d, %i, %f, %o, %O, %c in the first argument.
    let mut parts: Vec<String> = Vec::new();
    let mut rest = args;
    if let Some(Value::String(format)) = args.first()
        && format.contains('%')
        && args.len() > 1
    {
        let mut out = String::new();
        let mut used = 1;
        let mut chars = format.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            match chars.peek().copied() {
                Some(spec @ ('s' | 'd' | 'i' | 'f' | 'o' | 'O' | 'c' | 'j')) if used < args.len() => {
                    chars.next();
                    let v = args[used].clone();
                    used += 1;
                    match spec {
                        's' => match &v {
                            Value::String(s) => out.push_str(s),
                            other => out.push_str(&interp.display(other)),
                        },
                        'd' | 'i' => {
                            let n = interp.to_number(&v).unwrap_or(f64::NAN);
                            out.push_str(&number::to_string(if spec == 'i' { libm::trunc(n) } else { n }));
                        }
                        'f' => out.push_str(&number::to_string(interp.to_number(&v).unwrap_or(f64::NAN))),
                        'c' => {}
                        _ => out.push_str(&super::inspect::inspect(interp, &v, 1)),
                    }
                }
                Some('%') => {
                    chars.next();
                    out.push('%');
                }
                _ => out.push('%'),
            }
        }
        parts.push(out);
        rest = &args[used..];
    }
    for value in rest {
        parts.push(interp.display(value));
    }
    Ok(parts.join(" "))
}

pub fn install(interp: &mut Interp) {
    let global = interp.global.clone();
    global.define_key(PropKey::Str(JsStr::new("globalThis")), Value::Object(global.clone()), shape::HIDDEN);
    constant(&global, "NaN", Value::Number(f64::NAN));
    constant(&global, "Infinity", Value::Number(f64::INFINITY));
    constant(&global, "undefined", Value::Undefined);
    let parse_int = method(interp, &global, "parseInt", 2, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        let radix = i.to_int32(&arg(a, 1))?;
        Ok(Value::Number(number::parse_int(&text, radix as u32)))
    });
    let parse_float = method(interp, &global, "parseFloat", 1, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        Ok(Value::Number(number::parse_float(&text)))
    });
    // Number.parseInt and parseFloat are the same functions.
    if let Some((slot, _)) = interp.global.borrow().props.find_str("Number")
        && let Value::Object(n) = interp.global.borrow().props.value(slot)
    {
        n.define("parseInt", Value::Object(parse_int), false);
        n.define("parseFloat", Value::Object(parse_float), false);
    }
    method(interp, &global, "isNaN", 1, |i, _, a| Ok(Value::Bool(i.to_number(&arg(a, 0))?.is_nan())));
    method(interp, &global, "isFinite", 1, |i, _, a| Ok(Value::Bool(i.to_number(&arg(a, 0))?.is_finite())));
    method(interp, &global, "encodeURIComponent", 1, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        encode(i, &text, "")
    });
    method(interp, &global, "encodeURI", 1, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        encode(i, &text, URI_RESERVED)
    });
    method(interp, &global, "decodeURIComponent", 1, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        decode(i, &text, "")
    });
    method(interp, &global, "decodeURI", 1, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        decode(i, &text, URI_RESERVED)
    });
    method(interp, &global, "escape", 1, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        let mut out = String::new();
        for u in text.encode_utf16() {
            let c = char::from_u32(u as u32).unwrap_or('\0');
            if u < 128 && (c.is_ascii_alphanumeric() || "@*_+-./".contains(c)) {
                out.push(c);
            } else if u < 256 {
                out.push_str(&format!("%{u:02X}"));
            } else {
                out.push_str(&format!("%u{u:04X}"));
            }
        }
        Ok(Value::string(out))
    });
    method(interp, &global, "unescape", 1, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut out: Vec<u16> = Vec::new();
        let mut k = 0;
        let hex = |s: &[u16]| -> Option<u16> {
            let t: String = s.iter().map(|&u| char::from_u32(u as u32).unwrap_or('?')).collect();
            u16::from_str_radix(&t, 16).ok()
        };
        while k < units.len() {
            if units[k] == b'%' as u16 {
                if units.get(k + 1) == Some(&(b'u' as u16)) && k + 6 <= units.len()
                    && let Some(v) = hex(&units[k + 2..k + 6])
                {
                    out.push(v);
                    k += 6;
                    continue;
                }
                if k + 3 <= units.len()
                    && let Some(v) = hex(&units[k + 1..k + 3])
                {
                    out.push(v);
                    k += 3;
                    continue;
                }
            }
            out.push(units[k]);
            k += 1;
        }
        Ok(Value::String(JsStr::from_units(&out)))
    });
    let eval_fn = method(interp, &global, "eval", 1, eval);
    interp.intrinsics.eval = eval_fn;

    // console.
    let console = interp.object();
    let log: Native = |i, _, a| {
        let line = console_line(i, a)?;
        (i.print)(&line);
        Ok(Value::Undefined)
    };
    for name in ["log", "info", "warn", "error", "debug", "trace", "dir", "dirxml", "table"] {
        method(interp, &console, name, 0, log);
    }
    for name in ["group", "groupCollapsed", "groupEnd", "time", "timeEnd", "timeLog", "count", "countReset", "clear", "profile", "profileEnd"] {
        method(interp, &console, name, 0, |_, _, _| Ok(Value::Undefined));
    }
    method(interp, &console, "assert", 0, |i, _, a| {
        if !crate::interp::truthy(&arg(a, 0)) {
            let rest = a.get(1..).unwrap_or(&[]);
            let line = console_line(i, rest)?;
            (i.print)(&format!("Assertion failed: {line}"));
        }
        Ok(Value::Undefined)
    });
    global.define("console", Value::Object(console), false);
}
