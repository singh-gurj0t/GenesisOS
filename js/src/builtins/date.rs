//! Date: times as milliseconds since 1970 (UTC), shown and read in UTC or
//! the local time zone (`Interp::time_zone_offset`, no daylight saving);
//! reading ISO dates and the common written forms ("Dec 1, 2026",
//! "Tue Dec 01 2026 10:00:00 GMT+0000", "12/1/2026"...).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{arg, method, method_sym};
use crate::interp::{Interp, Thrown};
use crate::value::*;

const DAY: f64 = 86_400_000.0;
pub const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
pub const MONTH_NAMES: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
pub const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
pub const DAY_NAMES: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// Days since 1970 for a date (month 0-11, overflowing into years).
pub fn days_from_civil(year: f64, month: f64, day: f64) -> f64 {
    if !year.is_finite() || !month.is_finite() || !day.is_finite() {
        return f64::NAN;
    }
    let y = year + libm::floor(month / 12.0);
    let m = (month - 12.0 * libm::floor(month / 12.0)) as i64 + 1;
    let y = y as i64;
    let yy = if m <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468) as f64 + day - 1.0
}

/// Year, month (0-11), day (1-31) from days since 1970.
pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (year_of_era + era * 400 + (month <= 2) as i64, month - 1, day)
}

/// MakeTime + MakeDate.
pub fn make_time(days: f64, h: f64, m: f64, s: f64, ms: f64) -> f64 {
    let t = days * DAY + h * 3_600_000.0 + m * 60_000.0 + s * 1000.0 + ms;
    time_clip(t)
}

pub fn time_clip(t: f64) -> f64 {
    if !t.is_finite() || t.abs() > 8.64e15 {
        return f64::NAN;
    }
    libm::trunc(t) + 0.0
}

/// A time's parts: year, month (0-11), day, hours, minutes, seconds,
/// milliseconds, weekday (0 Sunday).
#[derive(Clone, Copy)]
pub struct Parts {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub ms: u32,
    pub weekday: u32,
}

pub fn parts(t: f64) -> Parts {
    let days = libm::floor(t / DAY) as i64;
    let rest = (t - days as f64 * DAY) as u64;
    let (year, month, day) = civil(days);
    Parts { year, month, day, hour: (rest / 3_600_000) as u32, minute: (rest / 60_000 % 60) as u32, second: (rest / 1000 % 60) as u32, ms: (rest % 1000) as u32, weekday: (days + 4).rem_euclid(7) as u32 }
}

impl Interp {
    /// The local time zone's offset, in milliseconds.
    pub fn local_offset(&self) -> f64 {
        self.time_zone_offset * 60_000.0
    }
}

fn this_time(interp: &Interp, this: &Value) -> Thrown<f64> {
    match this {
        Value::Object(o) => match o.borrow().kind {
            Kind::Date(ms) => Ok(ms),
            _ => interp.type_error("this is not a Date object."),
        },
        _ => interp.type_error("this is not a Date object."),
    }
}

fn set_time(this: &Value, t: f64) -> Value {
    if let Value::Object(o) = this
        && let Kind::Date(ms) = &mut o.borrow_mut().kind
    {
        *ms = t;
    }
    Value::Number(t)
}

pub fn iso(ms: f64) -> Option<String> {
    if !ms.is_finite() {
        return None;
    }
    let p = parts(ms);
    let year = if (0..=9999).contains(&p.year) { format!("{:04}", p.year) } else if p.year < 0 { format!("-{:06}", -p.year) } else { format!("+{:06}", p.year) };
    Some(format!("{year}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z", p.month + 1, p.day, p.hour, p.minute, p.second, p.ms))
}

fn zone_text(offset_minutes: f64) -> String {
    let sign = if offset_minutes < 0.0 { '-' } else { '+' };
    let m = offset_minutes.abs() as i64;
    format!("GMT{sign}{:02}{:02}", m / 60, m % 60)
}

fn zone_name(offset_minutes: f64) -> &'static str {
    if offset_minutes == 0.0 { " (Coordinated Universal Time)" } else { "" }
}

fn year_text(y: i64) -> String {
    if y < 0 { format!("-{:06}", -y) } else { format!("{y:04}") }
}

pub fn date_string(interp: &Interp, t: f64) -> String {
    let p = parts(t + interp.local_offset());
    format!("{} {} {:02} {}", DAYS[p.weekday as usize], MONTHS[p.month as usize], p.day, year_text(p.year))
}

pub fn time_string(interp: &Interp, t: f64) -> String {
    let p = parts(t + interp.local_offset());
    format!("{:02}:{:02}:{:02} {}{}", p.hour, p.minute, p.second, zone_text(interp.time_zone_offset), zone_name(interp.time_zone_offset))
}

pub fn full_string(interp: &Interp, t: f64) -> String {
    if t.is_nan() {
        return String::from("Invalid Date");
    }
    format!("{} {}", date_string(interp, t), time_string(interp, t))
}

fn utc_string(t: f64) -> String {
    let p = parts(t);
    format!("{}, {:02} {} {} {:02}:{:02}:{:02} GMT", DAYS[p.weekday as usize], p.day, MONTHS[p.month as usize], year_text(p.year), p.hour, p.minute, p.second)
}

/// Reads a date (NaN if it can't).
pub fn parse(interp: &Interp, text: &str) -> f64 {
    let text = text.trim();
    if let Some(t) = parse_iso(interp, text) {
        return t;
    }
    parse_loose(interp, text)
}

fn parse_iso(interp: &Interp, s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let mut i = 0;
    let num = |i: &mut usize, n: usize| -> Option<f64> {
        let part = s.get(*i..*i + n)?;
        if !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        *i += n;
        part.parse::<f64>().ok()
    };
    let year = match b.first()? {
        b'+' | b'-' => {
            let neg = b[0] == b'-';
            i = 1;
            let y = num(&mut i, 6)?;
            if neg && y == 0.0 {
                return None;
            }
            if neg { -y } else { y }
        }
        _ => num(&mut i, 4)?,
    };
    let (mut month, mut day) = (1.0, 1.0);
    if b.get(i) == Some(&b'-') {
        i += 1;
        month = num(&mut i, 2)?;
        if b.get(i) == Some(&b'-') {
            i += 1;
            day = num(&mut i, 2)?;
        }
    }
    let (mut h, mut m, mut sec, mut ms) = (0.0, 0.0, 0.0, 0.0);
    let mut has_time = false;
    let mut offset: Option<f64> = None;
    if matches!(b.get(i), Some(b'T' | b't' | b' ')) && i + 1 < b.len() {
        i += 1;
        has_time = true;
        h = num(&mut i, 2)?;
        if b.get(i) != Some(&b':') {
            return None;
        }
        i += 1;
        m = num(&mut i, 2)?;
        if b.get(i) == Some(&b':') {
            i += 1;
            sec = num(&mut i, 2)?;
            if matches!(b.get(i), Some(b'.' | b',')) {
                i += 1;
                let start = i;
                while b.get(i).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                }
                let digits = &s[start..i];
                if digits.is_empty() {
                    return None;
                }
                let first3: String = digits.chars().chain("000".chars()).take(3).collect();
                ms = first3.parse::<f64>().ok()?;
            }
        }
        match b.get(i) {
            Some(b'Z' | b'z') => {
                offset = Some(0.0);
                i += 1;
            }
            Some(&c @ (b'+' | b'-')) => {
                i += 1;
                let oh = num(&mut i, 2)?;
                if b.get(i) == Some(&b':') {
                    i += 1;
                }
                let om = num(&mut i, 2).unwrap_or(0.0);
                let o = (oh * 60.0 + om) * 60_000.0;
                offset = Some(if c == b'+' { o } else { -o });
            }
            _ => {}
        }
    }
    if i != b.len() {
        return None;
    }
    if !(1.0..=12.0).contains(&month) || !(1.0..=31.0).contains(&day) || h > 24.0 || m > 59.0 || sec > 59.0 || (h == 24.0 && (m > 0.0 || sec > 0.0 || ms > 0.0)) {
        return Some(f64::NAN);
    }
    let days = days_from_civil(year, month - 1.0, day);
    let t = make_time(days, h, m, sec, ms);
    // Dates alone are UTC; date-times without a zone are local.
    let offset = offset.unwrap_or(if has_time { interp.local_offset() } else { 0.0 });
    Some(time_clip(t - offset))
}

fn parse_loose(interp: &Interp, s: &str) -> f64 {
    let mut year: Option<f64> = None;
    let mut month: Option<f64> = None;
    let mut day: Option<f64> = None;
    let mut time: Option<(f64, f64, f64, f64)> = None;
    let mut offset: Option<f64> = None;
    let mut pm: Option<bool> = None;
    let mut numbers: Vec<f64> = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_alphabetic() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect::<String>().to_ascii_lowercase();
            if let Some(m) = MONTHS.iter().position(|m| word.starts_with(&m.to_ascii_lowercase())) {
                month = Some(m as f64);
            } else if word == "am" || word == "pm" {
                pm = Some(word == "pm");
            } else if word == "gmt" || word == "utc" || word == "z" || word == "ut" {
                offset.get_or_insert(0.0);
            } else if DAYS.iter().any(|d| word.starts_with(&d.to_ascii_lowercase())) {
            } else if word == "t" {
            } else {
                return f64::NAN;
            }
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let n: f64 = chars[start..i].iter().collect::<String>().parse().unwrap_or(0.0);
            if i < chars.len() && chars[i] == ':' {
                // A time: h:mm[:ss[.ms]]
                let mut fields = vec_of(n);
                while i < chars.len() && (chars[i] == ':' || chars[i] == '.') {
                    i += 1;
                    let st = i;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                    fields.push(chars[st..i].iter().collect::<String>().parse().unwrap_or(0.0));
                }
                time = Some((fields[0], *fields.get(1).unwrap_or(&0.0), *fields.get(2).unwrap_or(&0.0), *fields.get(3).unwrap_or(&0.0)));
                continue;
            }
            if i < chars.len() && chars[i] == '/' {
                // M/D/Y or Y/M/D
                let mut fields = vec_of(n);
                let mut widths = alloc::vec![i - start];
                while i < chars.len() && chars[i] == '/' {
                    i += 1;
                    let st = i;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                    widths.push(i - st);
                    fields.push(chars[st..i].iter().collect::<String>().parse().unwrap_or(0.0));
                }
                if fields.len() == 3 {
                    if widths[0] == 4 {
                        year = Some(fields[0]);
                        month = Some(fields[1] - 1.0);
                        day = Some(fields[2]);
                    } else {
                        month = Some(fields[0] - 1.0);
                        day = Some(fields[1]);
                        year = Some(fields[2]);
                    }
                }
                continue;
            }
            numbers.push(n);
            continue;
        }
        if (c == '+' || c == '-') && offset.is_some() && i + 1 < chars.len() && chars[i + 1].is_ascii_digit() {
            let sign = if c == '-' { -1.0 } else { 1.0 };
            i += 1;
            let st = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == ':') {
                i += 1;
            }
            let digits: String = chars[st..i].iter().filter(|c| c.is_ascii_digit()).collect();
            let v: f64 = digits.parse().unwrap_or(0.0);
            let (h, m) = if digits.len() <= 2 { (v, 0.0) } else { (libm::floor(v / 100.0), v % 100.0) };
            offset = Some(sign * (h * 60.0 + m) * 60_000.0);
            continue;
        }
        if (c == '+' || c == '-') && time.is_some() && i + 1 < chars.len() && chars[i + 1].is_ascii_digit() {
            offset = Some(0.0);
            continue;
        }
        i += 1;
    }
    for n in numbers {
        if day.is_none() && n >= 1.0 && n <= 31.0 && month.is_some() {
            day = Some(n);
        } else if year.is_none() {
            year = Some(if n < 50.0 { 2000.0 + n } else if n < 100.0 { 1900.0 + n } else { n });
        } else if day.is_none() && (1.0..=31.0).contains(&n) {
            day = Some(n);
        } else {
            return f64::NAN;
        }
    }
    let (Some(year), Some(month)) = (year, month) else { return f64::NAN };
    let day = day.unwrap_or(1.0);
    let (mut h, m, sec, ms) = time.unwrap_or((0.0, 0.0, 0.0, 0.0));
    match pm {
        Some(true) if h < 12.0 => h += 12.0,
        Some(false) if h == 12.0 => h = 0.0,
        _ => {}
    }
    let t = make_time(days_from_civil(year, month, day), h, m, sec, ms);
    let offset = offset.unwrap_or(interp.local_offset());
    time_clip(t - offset)
}

fn vec_of(n: f64) -> Vec<f64> {
    alloc::vec![n]
}

/// The time for Date's parts as given (year, month, ...), local or UTC.
fn from_args(interp: &mut Interp, args: &[Value], local: bool) -> Thrown<f64> {
    let mut n = [f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
    for (k, v) in args.iter().take(7).enumerate() {
        n[k] = interp.to_number(v)?;
    }
    let mut year = n[0];
    if year.is_finite() {
        let y = libm::trunc(year);
        if (0.0..=99.0).contains(&y) {
            year = 1900.0 + y;
        }
    }
    let t = make_time(days_from_civil(libm::trunc(year), libm::trunc(n[1]), libm::trunc(n[2])), libm::trunc(n[3]), libm::trunc(n[4]), libm::trunc(n[5]), libm::trunc(n[6]));
    Ok(if local { time_clip(t - interp.local_offset()) } else { t })
}

/// A Date setter: replaces some of the parts (local or UTC).
fn set_parts(interp: &mut Interp, this: &Value, args: &[Value], first: usize, max: usize, local: bool) -> Thrown<Value> {
    let t = this_time(interp, this)?;
    let offset = if local { interp.local_offset() } else { 0.0 };
    let mut values = Vec::new();
    for v in args.iter().take(max.max(1)) {
        values.push(interp.to_number(v)?);
    }
    if values.is_empty() {
        values.push(f64::NAN);
    }
    // A year setter works on an invalid date (from +0).
    let base = if t.is_nan() { if first == 0 { 0.0 } else { return Ok(Value::Number(f64::NAN)) } } else { t + offset };
    let p = parts(base);
    let mut f = [p.year as f64, p.month as f64, p.day as f64, p.hour as f64, p.minute as f64, p.second as f64, p.ms as f64];
    for (k, v) in values.into_iter().enumerate() {
        if first + k < 7 {
            f[first + k] = v;
        }
    }
    let new = make_time(days_from_civil(f[0], f[1], f[2]), f[3], f[4], f[5], f[6]);
    let new = time_clip(new - offset);
    Ok(set_time(this, new))
}

fn get_part(interp: &Interp, this: &Value, part: usize, local: bool) -> Thrown<Value> {
    let t = this_time(interp, this)?;
    if t.is_nan() {
        return Ok(Value::Number(f64::NAN));
    }
    let p = parts(if local { t + interp.local_offset() } else { t });
    Ok(Value::Number(match part {
        0 => p.year as f64,
        1 => p.month as f64,
        2 => p.day as f64,
        3 => p.hour as f64,
        4 => p.minute as f64,
        5 => p.second as f64,
        6 => p.ms as f64,
        _ => p.weekday as f64,
    }))
}

pub fn install(interp: &mut Interp) {
    let proto = interp.protos.date.clone();
    let ctor = super::constructor(
        interp,
        "Date",
        7,
        |i, this, a| {
            let now = libm::floor((i.clock)());
            if i.new_target.is_undefined() {
                return Ok(Value::string(full_string(i, now)));
            }
            let t = match a {
                [] => now,
                [single] => {
                    let v = match single {
                        Value::Object(o) if matches!(o.borrow().kind, Kind::Date(_)) => Value::Number(this_time(i, single)?),
                        other => i.to_primitive(other, false)?,
                    };
                    match v {
                        Value::String(s) => parse(i, &s),
                        other => time_clip(i.to_number(&other)?),
                    }
                }
                parts => from_args(i, parts, true)?,
            };
            if let Value::Object(o) = this {
                o.borrow_mut().kind = Kind::Date(t);
            }
            Ok(this.clone())
        },
        &proto,
    );
    method(interp, &ctor, "now", 0, |i, _, _| Ok(Value::Number(libm::floor((i.clock)()))));
    method(interp, &ctor, "parse", 1, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        Ok(Value::Number(parse(i, &text)))
    });
    method(interp, &ctor, "UTC", 7, |i, _, a| Ok(Value::Number(from_args(i, a, false)?)));

    method(interp, &proto, "getTime", 0, |i, this, _| Ok(Value::Number(this_time(i, this)?)));
    method(interp, &proto, "valueOf", 0, |i, this, _| Ok(Value::Number(this_time(i, this)?)));
    method(interp, &proto, "setTime", 1, |i, this, a| {
        this_time(i, this)?;
        let t = time_clip(i.to_number(&arg(a, 0))?);
        Ok(set_time(this, t))
    });
    method(interp, &proto, "getTimezoneOffset", 0, |i, this, _| {
        let t = this_time(i, this)?;
        Ok(Value::Number(if t.is_nan() { f64::NAN } else { -i.time_zone_offset + 0.0 }))
    });
    let getters: [(&str, Native, Native); 8] = [
        ("FullYear", |i, t, _| get_part(i, t, 0, true), |i, t, _| get_part(i, t, 0, false)),
        ("Month", |i, t, _| get_part(i, t, 1, true), |i, t, _| get_part(i, t, 1, false)),
        ("Date", |i, t, _| get_part(i, t, 2, true), |i, t, _| get_part(i, t, 2, false)),
        ("Hours", |i, t, _| get_part(i, t, 3, true), |i, t, _| get_part(i, t, 3, false)),
        ("Minutes", |i, t, _| get_part(i, t, 4, true), |i, t, _| get_part(i, t, 4, false)),
        ("Seconds", |i, t, _| get_part(i, t, 5, true), |i, t, _| get_part(i, t, 5, false)),
        ("Milliseconds", |i, t, _| get_part(i, t, 6, true), |i, t, _| get_part(i, t, 6, false)),
        ("Day", |i, t, _| get_part(i, t, 7, true), |i, t, _| get_part(i, t, 7, false)),
    ];
    for (name, local, utc) in getters {
        method(interp, &proto, &format!("get{name}"), 0, local);
        method(interp, &proto, &format!("getUTC{name}"), 0, utc);
    }
    method(interp, &proto, "getYear", 0, |i, this, _| match get_part(i, this, 0, true)? {
        Value::Number(y) => Ok(Value::Number(y - 1900.0)),
        v => Ok(v),
    });
    let setters: [(&str, usize, Native, Native); 7] = [
        ("FullYear", 3, |i, t, a| set_parts(i, t, a, 0, 3, true), |i, t, a| set_parts(i, t, a, 0, 3, false)),
        ("Month", 2, |i, t, a| set_parts(i, t, a, 1, 2, true), |i, t, a| set_parts(i, t, a, 1, 2, false)),
        ("Date", 1, |i, t, a| set_parts(i, t, a, 2, 1, true), |i, t, a| set_parts(i, t, a, 2, 1, false)),
        ("Hours", 4, |i, t, a| set_parts(i, t, a, 3, 4, true), |i, t, a| set_parts(i, t, a, 3, 4, false)),
        ("Minutes", 3, |i, t, a| set_parts(i, t, a, 4, 3, true), |i, t, a| set_parts(i, t, a, 4, 3, false)),
        ("Seconds", 2, |i, t, a| set_parts(i, t, a, 5, 2, true), |i, t, a| set_parts(i, t, a, 5, 2, false)),
        ("Milliseconds", 1, |i, t, a| set_parts(i, t, a, 6, 1, true), |i, t, a| set_parts(i, t, a, 6, 1, false)),
    ];
    for (name, length, local, utc) in setters {
        method(interp, &proto, &format!("set{name}"), length, local);
        method(interp, &proto, &format!("setUTC{name}"), length, utc);
    }
    method(interp, &proto, "setYear", 1, |i, this, a| {
        let y = i.to_number(&arg(a, 0))?;
        let y = if (0.0..=99.0).contains(&libm::trunc(y)) { 1900.0 + libm::trunc(y) } else { y };
        set_parts(i, this, &[Value::Number(y)], 0, 1, true)
    });
    method(interp, &proto, "toISOString", 0, |i, this, _| match iso(this_time(i, this)?) {
        Some(text) => Ok(Value::string(text)),
        None => i.throw("RangeError", "Invalid time value"),
    });
    method(interp, &proto, "toJSON", 1, |i, this, _| {
        let tv = i.to_primitive_hint(this, "number")?;
        if let Value::Number(n) = tv
            && !n.is_finite()
        {
            return Ok(Value::Null);
        }
        i.invoke(this, "toISOString", Vec::new())
    });
    method(interp, &proto, "toString", 0, |i, this, _| {
        let t = this_time(i, this)?;
        Ok(Value::string(full_string(i, t)))
    });
    method(interp, &proto, "toDateString", 0, |i, this, _| {
        let t = this_time(i, this)?;
        Ok(Value::string(if t.is_nan() { String::from("Invalid Date") } else { date_string(i, t) }))
    });
    method(interp, &proto, "toTimeString", 0, |i, this, _| {
        let t = this_time(i, this)?;
        Ok(Value::string(if t.is_nan() { String::from("Invalid Date") } else { time_string(i, t) }))
    });
    let utc = method(interp, &proto, "toUTCString", 0, |i, this, _| {
        let t = this_time(i, this)?;
        Ok(Value::string(if t.is_nan() { String::from("Invalid Date") } else { utc_string(t) }))
    });
    proto.define("toGMTString", Value::Object(utc), false);
    method(interp, &proto, "toLocaleString", 0, |i, this, a| {
        let t = this_time(i, this)?;
        super::intl::format_date_with(i, t, &arg(a, 0), &arg(a, 1), super::intl::DateDefaults::All)
    });
    method(interp, &proto, "toLocaleDateString", 0, |i, this, a| {
        let t = this_time(i, this)?;
        super::intl::format_date_with(i, t, &arg(a, 0), &arg(a, 1), super::intl::DateDefaults::Date)
    });
    method(interp, &proto, "toLocaleTimeString", 0, |i, this, a| {
        let t = this_time(i, this)?;
        super::intl::format_date_with(i, t, &arg(a, 0), &arg(a, 1), super::intl::DateDefaults::Time)
    });
    let to_primitive = interp.sym.to_primitive.clone();
    let f = method_sym(interp, &proto, &to_primitive, "[Symbol.toPrimitive]", 1, |i, this, a| {
        if !this.is_object() {
            return i.type_error("Date.prototype[Symbol.toPrimitive] called on non-object");
        }
        let hint = match arg(a, 0) {
            Value::String(s) => s,
            _ => return i.type_error("Invalid hint"),
        };
        let order: [&str; 2] = match hint.as_str() {
            "string" | "default" => ["toString", "valueOf"],
            "number" => ["valueOf", "toString"],
            _ => return i.type_error(format!("Invalid hint: {hint}")),
        };
        for name in order {
            let f = i.get(this, name)?;
            if f.is_callable() {
                let r = i.call(&f, this.clone(), Vec::new())?;
                if !r.is_object() {
                    return Ok(r);
                }
            }
        }
        i.type_error("Cannot convert object to primitive value")
    });
    proto.define_key(PropKey::Sym(to_primitive), Value::Object(f), crate::shape::CONFIGURABLE);
}
