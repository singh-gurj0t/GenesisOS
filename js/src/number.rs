//! Numbers as JavaScript writes and reads them.

use alloc::format;
use alloc::string::String;

/// A number as `String(n)` gives it: "42", "0.1", "1e+21", "NaN".
pub fn to_string(n: f64) -> String {
    if n.is_nan() {
        return String::from("NaN");
    }
    if n == 0.0 {
        return String::from("0");
    }
    if n.is_infinite() {
        return String::from(if n > 0.0 { "Infinity" } else { "-Infinity" });
    }
    let magnitude = n.abs();
    if (1e-6..1e21).contains(&magnitude) {
        // Rust writes the shortest digits that read back the same, as
        // JavaScript does.
        return format!("{n}");
    }
    let text = format!("{n:e}");
    match text.split_once('e') {
        Some((digits, exponent)) if !exponent.starts_with('-') => format!("{digits}e+{exponent}"),
        _ => text,
    }
}

fn is_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

/// A string as `Number(text)` reads it: the whole of it must be a number
/// (spaces around it aside), or it's NaN; an empty one is 0.
pub fn parse(text: &str) -> f64 {
    let text = text.trim_matches(is_space);
    if text.is_empty() {
        return 0.0;
    }
    let (sign, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, text.strip_prefix('+').unwrap_or(text)),
    };
    if unsigned == "Infinity" {
        return sign * f64::INFINITY;
    }
    if text.len() > 2 && !text.starts_with(['-', '+']) {
        let radix = match &text[..2] {
            "0x" | "0X" => 16,
            "0o" | "0O" => 8,
            "0b" | "0B" => 2,
            _ => 10,
        };
        if radix != 10 {
            return digits(&text[2..], radix).unwrap_or(f64::NAN);
        }
    }
    if !unsigned.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-')) || !unsigned.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return f64::NAN;
    }
    unsigned.parse::<f64>().map_or(f64::NAN, |n| sign * n)
}

fn digits(text: &str, radix: u32) -> Option<f64> {
    if text.is_empty() {
        return None;
    }
    let mut value = 0.0;
    for c in text.chars() {
        value = value * radix as f64 + c.to_digit(radix)? as f64;
    }
    Some(value)
}

/// `parseFloat`: the longest number at the start.
pub fn parse_float(text: &str) -> f64 {
    let text = text.trim_start_matches(is_space);
    let (sign, rest) = match text.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, text.strip_prefix('+').unwrap_or(text)),
    };
    if rest.starts_with("Infinity") {
        return sign * f64::INFINITY;
    }
    let bytes = rest.as_bytes();
    let mut end = 0;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end < bytes.len() && bytes[end] == b'.' {
        end += 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
    }
    if end > 0 && end < bytes.len() && (bytes[end] == b'e' || bytes[end] == b'E') {
        let mut after = end + 1;
        if after < bytes.len() && (bytes[after] == b'+' || bytes[after] == b'-') {
            after += 1;
        }
        if after < bytes.len() && bytes[after].is_ascii_digit() {
            end = after;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
        }
    }
    rest[..end].parse::<f64>().map_or(f64::NAN, |n| sign * n)
}

/// `parseInt`: the digits at the start, in `radix` (10, or 16 after "0x",
/// if none is given).
pub fn parse_int(text: &str, radix: u32) -> f64 {
    let text = text.trim_start_matches(is_space);
    let (sign, mut rest) = match text.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, text.strip_prefix('+').unwrap_or(text)),
    };
    let mut radix = radix;
    if (radix == 0 || radix == 16) && (rest.starts_with("0x") || rest.starts_with("0X")) {
        rest = &rest[2..];
        radix = 16;
    }
    if radix == 0 {
        radix = 10;
    }
    if !(2..=36).contains(&radix) {
        return f64::NAN;
    }
    let end = rest.find(|c: char| c.to_digit(radix).is_none()).unwrap_or(rest.len());
    digits(&rest[..end], radix).map_or(f64::NAN, |n| sign * n)
}

/// `n.toString(radix)` for a radix other than 10 (whole part only, and a
/// few digits after the point).
pub fn to_radix(n: f64, radix: u32) -> String {
    if !n.is_finite() || radix == 10 {
        return to_string(n);
    }
    let negative = n < 0.0;
    let mut whole = libm::floor(n.abs());
    let mut fraction = n.abs() - whole;
    let mut digits = alloc::vec::Vec::new();
    loop {
        let digit = libm::fmod(whole, radix as f64) as u32;
        digits.push(core::char::from_digit(digit, radix).unwrap_or('0'));
        whole = libm::floor(whole / radix as f64);
        if whole < 1.0 {
            break;
        }
    }
    let mut text: String = digits.iter().rev().collect();
    if fraction > 0.0 {
        text.push('.');
        for _ in 0..20 {
            fraction *= radix as f64;
            let digit = fraction as u32;
            text.push(core::char::from_digit(digit, radix).unwrap_or('0'));
            fraction -= digit as f64;
            if fraction <= 0.0 {
                break;
            }
        }
    }
    if negative { format!("-{text}") } else { text }
}

/// The part after the point (f64::fract, which core lacks).
#[inline]
pub fn fract(x: f64) -> f64 {
    x - libm::trunc(x)
}

/// ToInt32: what bitwise operators work on.
#[inline]
pub fn to_int32(n: f64) -> i32 {
    // Whole numbers in range, quickly.
    if crate::number::fract(n) == 0.0 && n.abs() < 2_147_483_648.0 {
        return n as i32;
    }
    to_uint32(n) as i32
}

/// ToUint32.
pub fn to_uint32(n: f64) -> u32 {
    if !n.is_finite() {
        return 0;
    }
    if n >= 0.0 && n < 4_294_967_296.0 {
        return n as u32;
    }
    let n = libm::trunc(n);
    let modulo = libm::fmod(n, 4_294_967_296.0);
    let modulo = if modulo < 0.0 { modulo + 4_294_967_296.0 } else { modulo };
    modulo as u32
}

/// `x % y` (the sign of x, as fmod).
#[inline]
pub fn modulo(x: f64, y: f64) -> f64 {
    // Whole numbers quickly (the result has the dividend's sign, and -0
    // stays -0).
    if x >= 0.0 && x < 9.0e15 && y >= 1.0 && y < 9.0e15 {
        let (a, b) = (x as u64, y as u64);
        if a as f64 == x && b as f64 == y {
            return (a % b) as f64;
        }
    }
    if y.is_infinite() && x.is_finite() {
        return x;
    }
    libm::fmod(x, y)
}

/// `x ** y`, with JavaScript's special cases.
pub fn pow(x: f64, y: f64) -> f64 {
    if y.is_nan() {
        return f64::NAN;
    }
    if y == 0.0 {
        return 1.0;
    }
    if (x == 1.0 || x == -1.0) && y.is_infinite() {
        return f64::NAN;
    }
    libm::pow(x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads() {
        assert_eq!(to_string(42.0), "42");
        assert_eq!(to_string(-0.5), "-0.5");
        assert_eq!(to_string(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(to_string(1e21), "1e+21");
        assert_eq!(to_string(1.5e-7), "1.5e-7");
        assert_eq!(to_string(f64::NAN), "NaN");
        assert_eq!(to_string(-f64::INFINITY), "-Infinity");
        assert_eq!(parse(" 12.5 "), 12.5);
        assert_eq!(parse(""), 0.0);
        assert_eq!(parse("0x1F"), 31.0);
        assert!(parse("12px").is_nan());
        assert!(parse("inf").is_nan());
        assert_eq!(parse_float("3.14abc"), 3.14);
        assert_eq!(parse_int("42px", 10), 42.0);
        assert_eq!(parse_int("0xff", 0), 255.0);
        assert!(parse_int("px", 10).is_nan());
        assert_eq!(to_radix(255.0, 16), "ff");
        assert_eq!(to_radix(5.0, 2), "101");
        assert_eq!(to_int32(4_294_967_297.0), 1);
        assert_eq!(to_int32(-1.0), -1);
    }
}
