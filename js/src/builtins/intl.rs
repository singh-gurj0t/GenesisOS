//! Intl, in English: NumberFormat (grouping, fraction digits, percent,
//! currency, compact notation), DateTimeFormat (dates and times in the
//! en-US styles), Collator, PluralRules, RelativeTimeFormat and
//! ListFormat; and the `toLocaleString` methods that use them.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::date::{DAY_NAMES, DAYS, MONTH_NAMES, MONTHS, parts};
use super::{arg, getter, method};
use crate::interp::{Interp, Thrown, truthy};
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

/// "1234567" → "1,234,567" (digits only, maybe with a sign).
pub fn group_digits(text: &str) -> String {
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text),
    };
    let mut out = String::new();
    for (k, c) in digits.chars().enumerate() {
        if k > 0 && (digits.len() - k) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{sign}{out}")
}

/// Compares strings roughly as a person would: letters before case,
/// case before code order ("a" < "B" < "b").
pub fn collate(a: &str, b: &str) -> i32 {
    collate_with(a, b, false, false)
}

fn fold(c: char) -> char {
    let base = match c {
        'à'..='å' | 'À'..='Å' => 'a',
        'ç' | 'Ç' => 'c',
        'è'..='ë' | 'È'..='Ë' => 'e',
        'ì'..='ï' | 'Ì'..='Ï' => 'i',
        'ñ' | 'Ñ' => 'n',
        'ò'..='ö' | 'Ò'..='Ö' | 'ø' | 'Ø' => 'o',
        'ù'..='ü' | 'Ù'..='Ü' => 'u',
        'ý' | 'ÿ' | 'Ý' => 'y',
        other => other,
    };
    base.to_lowercase().next().unwrap_or(base)
}

fn collate_with(a: &str, b: &str, numeric: bool, base_only: bool) -> i32 {
    let order = |o: core::cmp::Ordering| match o {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    };
    // Primary: letters folded (and numbers by value, if asked).
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let (mut i, mut j) = (0, 0);
    while i < ac.len() && j < bc.len() {
        if numeric && ac[i].is_ascii_digit() && bc[j].is_ascii_digit() {
            let si = i;
            while i < ac.len() && ac[i].is_ascii_digit() {
                i += 1;
            }
            let sj = j;
            while j < bc.len() && bc[j].is_ascii_digit() {
                j += 1;
            }
            let na: String = ac[si..i].iter().collect();
            let nb: String = bc[sj..j].iter().collect();
            let na = na.trim_start_matches('0');
            let nb = nb.trim_start_matches('0');
            let o = na.len().cmp(&nb.len()).then(na.cmp(nb));
            if o != core::cmp::Ordering::Equal {
                return order(o);
            }
            continue;
        }
        let (x, y) = (fold(ac[i]), fold(bc[j]));
        // Punctuation and spaces sort before letters and digits.
        let rank = |c: char| if c.is_alphanumeric() { 1 } else { 0 };
        let o = rank(x).cmp(&rank(y)).then(x.cmp(&y));
        if o != core::cmp::Ordering::Equal {
            return order(o);
        }
        i += 1;
        j += 1;
    }
    let o = (ac.len() - i).cmp(&(bc.len() - j));
    if o != core::cmp::Ordering::Equal {
        return order(o);
    }
    if base_only {
        return 0;
    }
    // Then lower case first, then code order.
    for (x, y) in a.chars().zip(b.chars()) {
        if x != y && fold(x) == fold(y) {
            let lower = |c: char| c.is_lowercase();
            if lower(x) != lower(y) {
                return if lower(x) { -1 } else { 1 };
            }
            return order(x.cmp(&y));
        }
    }
    order(a.cmp(b))
}

#[derive(Clone)]
struct NumberOptions {
    style: String,
    currency: String,
    currency_display: String,
    min_int: usize,
    min_frac: usize,
    max_frac: usize,
    min_sig: Option<usize>,
    max_sig: Option<usize>,
    grouping: bool,
    notation: String,
    compact_display: String,
    sign_display: String,
    unit: String,
    unit_display: String,
}

fn option(interp: &mut Interp, options: &Value, name: &str) -> Thrown<Value> {
    if options.is_object() { interp.get(options, name) } else { Ok(Value::Undefined) }
}

fn string_option(interp: &mut Interp, options: &Value, name: &str, default: &str) -> Thrown<String> {
    match option(interp, options, name)? {
        Value::Undefined => Ok(String::from(default)),
        v => Ok(String::from(interp.to_string(&v)?.as_str())),
    }
}

fn number_option(interp: &mut Interp, options: &Value, name: &str, min: f64, max: f64) -> Thrown<Option<usize>> {
    match option(interp, options, name)? {
        Value::Undefined => Ok(None),
        v => {
            let n = interp.to_number(&v)?;
            if n.is_nan() || n < min || n > max {
                return interp.throw("RangeError", format!("{name} value is out of range."));
            }
            Ok(Some(libm::floor(n) as usize))
        }
    }
}

fn currency_digits(code: &str) -> usize {
    match code {
        "JPY" | "KRW" | "VND" | "CLP" | "ISK" => 0,
        "BHD" | "KWD" | "OMR" | "JOD" | "TND" => 3,
        _ => 2,
    }
}

fn currency_symbol(code: &str) -> String {
    String::from(match code {
        "USD" => "$",
        "EUR" => "€",
        "GBP" => "£",
        "JPY" => "¥",
        "CNY" => "CN¥",
        "INR" => "₹",
        "KRW" => "₩",
        "CAD" => "CA$",
        "AUD" => "A$",
        "BRL" => "R$",
        "MXN" => "MX$",
        "RUB" => "RUB",
        "CHF" => "CHF",
        "ILS" => "₪",
        "VND" => "₫",
        "TWD" => "NT$",
        "NZD" => "NZ$",
        "HKD" => "HK$",
        "PHP" => "₱",
        other => return format!("{other}\u{a0}"),
    })
}

fn read_number_options(interp: &mut Interp, options: &Value) -> Thrown<NumberOptions> {
    let style = string_option(interp, options, "style", "decimal")?;
    let currency = string_option(interp, options, "currency", "")?.to_ascii_uppercase();
    if style == "currency" && currency.is_empty() {
        return interp.type_error("Currency code is required with currency style.");
    }
    let currency_display = string_option(interp, options, "currencyDisplay", "symbol")?;
    let notation = string_option(interp, options, "notation", "standard")?;
    let (default_min, default_max) = match style.as_str() {
        "currency" => {
            let d = currency_digits(&currency);
            (d, d)
        }
        "percent" => (0, 0),
        _ => (0, if notation == "compact" { 0 } else { 3 }),
    };
    let min_int = number_option(interp, options, "minimumIntegerDigits", 1.0, 21.0)?.unwrap_or(1);
    let min_frac = number_option(interp, options, "minimumFractionDigits", 0.0, 100.0)?;
    let max_frac = number_option(interp, options, "maximumFractionDigits", 0.0, 100.0)?;
    let min_sig = number_option(interp, options, "minimumSignificantDigits", 1.0, 21.0)?;
    let max_sig = number_option(interp, options, "maximumSignificantDigits", 1.0, 21.0)?;
    let min_frac_v = min_frac.unwrap_or(default_min.min(max_frac.unwrap_or(default_min)));
    let max_frac_v = max_frac.unwrap_or(default_max.max(min_frac_v));
    if min_frac_v > max_frac_v {
        return interp.throw("RangeError", "maximumFractionDigits value is out of range.");
    }
    let grouping = match option(interp, options, "useGrouping")? {
        Value::Undefined => notation != "compact",
        Value::String(s) => s.as_str() != "false",
        v => truthy(&v),
    };
    Ok(NumberOptions {
        style,
        currency,
        currency_display,
        min_int,
        min_frac: min_frac_v,
        max_frac: max_frac_v,
        min_sig,
        max_sig: if min_sig.is_some() && max_sig.is_none() { Some(21) } else { max_sig },
        grouping,
        notation,
        compact_display: string_option(interp, options, "compactDisplay", "short")?,
        sign_display: string_option(interp, options, "signDisplay", "auto")?,
        unit: string_option(interp, options, "unit", "")?,
        unit_display: string_option(interp, options, "unitDisplay", "short")?,
    })
}

fn format_number(n: f64, o: &NumberOptions) -> String {
    if n.is_nan() {
        return String::from("NaN");
    }
    let negative = n < 0.0 || (n == 0.0 && n.is_sign_negative() && o.sign_display == "negative");
    let mut x = n.abs();
    if o.style == "percent" {
        x *= 100.0;
    }
    let mut suffix = String::new();
    if o.notation == "compact" {
        let (div, short, long) = if x >= 1e12 {
            (1e12, "T", " trillion")
        } else if x >= 1e9 {
            (1e9, "B", " billion")
        } else if x >= 1e6 {
            (1e6, "M", " million")
        } else if x >= 1e3 {
            (1e3, "K", " thousand")
        } else {
            (1.0, "", "")
        };
        x /= div;
        suffix = String::from(if o.compact_display == "long" { long } else { short });
    }
    let body = if x.is_infinite() {
        String::from("∞")
    } else if let Some(max_sig) = o.max_sig {
        let min_sig = o.min_sig.unwrap_or(1);
        let text = if x == 0.0 { String::from("0") } else { strip_zeros(&super::number::to_fixed(round_sig(x, max_sig), 20), min_sig) };
        let (int, frac) = text.split_once('.').map_or((text.clone(), String::new()), |(a, b)| (String::from(a), String::from(b)));
        let int = if o.grouping { group_digits(&int) } else { int };
        if frac.is_empty() { int } else { format!("{int}.{frac}") }
    } else {
        // Compact numbers under 100 keep one decimal ("1.2K").
        let max_frac = if o.notation == "compact" && o.max_frac == 0 && x < 100.0 && !suffix.is_empty() { 1 } else { o.max_frac };
        let fixed = super::number::to_fixed(x, max_frac);
        let (int, frac) = fixed.split_once('.').map_or((fixed.clone(), String::new()), |(a, b)| (String::from(a), String::from(b)));
        let mut frac = frac;
        while frac.len() > o.min_frac && frac.ends_with('0') {
            frac.pop();
        }
        let mut int = int;
        while int.len() < o.min_int {
            int.insert(0, '0');
        }
        let int = if o.grouping { group_digits(&int) } else { int };
        if frac.is_empty() { int } else { format!("{int}.{frac}") }
    };
    let mut out = String::new();
    let sign = match o.sign_display.as_str() {
        "never" => "",
        "always" => {
            if negative {
                "-"
            } else {
                "+"
            }
        }
        "exceptZero" => {
            if x == 0.0 {
                ""
            } else if negative {
                "-"
            } else {
                "+"
            }
        }
        _ => {
            if negative && x != 0.0 || (negative && o.sign_display == "negative") {
                "-"
            } else {
                ""
            }
        }
    };
    out.push_str(sign);
    match o.style.as_str() {
        "currency" => {
            let symbol = match o.currency_display.as_str() {
                "code" => format!("{}\u{a0}", o.currency),
                "name" => String::new(),
                _ => currency_symbol(&o.currency),
            };
            out.push_str(&symbol);
            out.push_str(&body);
            out.push_str(&suffix);
            if o.currency_display == "name" {
                out.push(' ');
                out.push_str(&o.currency);
            }
        }
        "percent" => {
            out.push_str(&body);
            out.push_str(&suffix);
            out.push('%');
        }
        "unit" => {
            out.push_str(&body);
            out.push_str(&suffix);
            let short = match o.unit.as_str() {
                "kilometer-per-hour" => "km/h",
                "kilometer" => "km",
                "meter" => "m",
                "centimeter" => "cm",
                "kilogram" => "kg",
                "gram" => "g",
                "celsius" => "°C",
                "fahrenheit" => "°F",
                "percent" => "%",
                "second" => "sec",
                "minute" => "min",
                "hour" => "hr",
                "day" => if body == "1" { "day" } else { "days" },
                "byte" => "byte",
                "kilobyte" => "kB",
                "megabyte" => "MB",
                "gigabyte" => "GB",
                other => other,
            };
            if o.unit_display == "narrow" && matches!(o.unit.as_str(), "celsius" | "fahrenheit" | "percent") {
                out.push_str(short);
            } else if o.unit_display == "long" {
                out.push(' ');
                out.push_str(&o.unit);
                if body != "1" {
                    out.push('s');
                }
            } else {
                out.push(' ');
                out.push_str(short);
            }
        }
        _ => {
            out.push_str(&body);
            out.push_str(&suffix);
        }
    }
    out
}

fn round_sig(x: f64, digits: usize) -> f64 {
    if x == 0.0 {
        return 0.0;
    }
    let magnitude = libm::floor(libm::log10(x)) as i32;
    let scale = libm::pow(10.0, (digits as i32 - 1 - magnitude) as f64);
    super::math::round(x * scale) / scale
}

fn strip_zeros(text: &str, min_sig: usize) -> String {
    let Some((int, frac)) = text.split_once('.') else { return String::from(text) };
    let mut frac = String::from(frac);
    let int_sig = int.trim_start_matches('0').len();
    while frac.ends_with('0') && int_sig + frac.len() > min_sig {
        frac.pop();
    }
    if frac.is_empty() { String::from(int) } else { format!("{int}.{frac}") }
}

/// `n.toLocaleString(locales, options)`.
pub fn format_number_with(interp: &mut Interp, n: f64, _locales: &Value, options: &Value) -> Thrown<Value> {
    let o = read_number_options(interp, options)?;
    Ok(Value::string(format_number(n, &o)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DateDefaults {
    Date,
    Time,
    All,
}

#[derive(Clone, Default)]
struct DateOptions {
    weekday: String,
    era: String,
    year: String,
    month: String,
    day: String,
    hour: String,
    minute: String,
    second: String,
    fractional: usize,
    hour12: bool,
    time_zone_name: String,
    utc: bool,
    date_style: String,
    time_style: String,
}

fn read_date_options(interp: &mut Interp, options: &Value, defaults: DateDefaults) -> Thrown<DateOptions> {
    let mut o = DateOptions { hour12: true, ..Default::default() };
    for (name, field) in [("weekday", 0), ("era", 1), ("year", 2), ("month", 3), ("day", 4), ("hour", 5), ("minute", 6), ("second", 7), ("timeZoneName", 8), ("dateStyle", 9), ("timeStyle", 10)] {
        let v = string_option(interp, options, name, "")?;
        match field {
            0 => o.weekday = v,
            1 => o.era = v,
            2 => o.year = v,
            3 => o.month = v,
            4 => o.day = v,
            5 => o.hour = v,
            6 => o.minute = v,
            7 => o.second = v,
            8 => o.time_zone_name = v,
            9 => o.date_style = v,
            _ => o.time_style = v,
        }
    }
    o.fractional = number_option(interp, options, "fractionalSecondDigits", 1.0, 3.0)?.unwrap_or(0);
    match option(interp, options, "hour12")? {
        Value::Undefined => {
            let cycle = string_option(interp, options, "hourCycle", "")?;
            if cycle == "h23" || cycle == "h24" {
                o.hour12 = false;
            }
        }
        v => o.hour12 = truthy(&v),
    }
    let tz = string_option(interp, options, "timeZone", "")?;
    o.utc = matches!(tz.to_ascii_uppercase().as_str(), "UTC" | "GMT" | "ETC/UTC" | "ETC/GMT");
    let any_date = !o.weekday.is_empty() || !o.year.is_empty() || !o.month.is_empty() || !o.day.is_empty();
    let any_time = !o.hour.is_empty() || !o.minute.is_empty() || !o.second.is_empty();
    if !any_date && !any_time && o.date_style.is_empty() && o.time_style.is_empty() {
        if defaults != DateDefaults::Time {
            o.year = String::from("numeric");
            o.month = String::from("numeric");
            o.day = String::from("numeric");
        }
        if defaults != DateDefaults::Date {
            o.hour = String::from("numeric");
            o.minute = String::from("2-digit");
            o.second = String::from("2-digit");
        }
    }
    Ok(o)
}

fn format_date(interp: &Interp, t: f64, o: &DateOptions) -> String {
    if t.is_nan() {
        return String::from("Invalid Date");
    }
    let offset = if o.utc { 0.0 } else { interp.local_offset() };
    let p = parts(t + offset);
    let mut date = String::new();
    let month_num = p.month + 1;
    let year = if o.year == "2-digit" { format!("{:02}", p.year.rem_euclid(100)) } else { format!("{}", p.year) };
    let day = if o.day == "2-digit" { format!("{:02}", p.day) } else { format!("{}", p.day) };
    let (date_style, time_style) = (o.date_style.as_str(), o.time_style.as_str());
    if !date_style.is_empty() {
        date = match date_style {
            "full" => format!("{}, {} {}, {}", DAY_NAMES[p.weekday as usize], MONTH_NAMES[p.month as usize], p.day, p.year),
            "long" => format!("{} {}, {}", MONTH_NAMES[p.month as usize], p.day, p.year),
            "medium" => format!("{} {}, {}", MONTHS[p.month as usize], p.day, p.year),
            _ => format!("{}/{}/{:02}", month_num, p.day, p.year.rem_euclid(100)),
        };
    } else if !o.month.is_empty() || !o.day.is_empty() || !o.year.is_empty() || !o.weekday.is_empty() {
        let weekday = match o.weekday.as_str() {
            "long" => DAY_NAMES[p.weekday as usize].to_string(),
            "short" => DAYS[p.weekday as usize].to_string(),
            "narrow" => DAYS[p.weekday as usize][..1].to_string(),
            _ => String::new(),
        };
        let text_month = matches!(o.month.as_str(), "long" | "short" | "narrow");
        let core = if text_month {
            let m = match o.month.as_str() {
                "long" => MONTH_NAMES[p.month as usize].to_string(),
                "short" => MONTHS[p.month as usize].to_string(),
                _ => MONTH_NAMES[p.month as usize][..1].to_string(),
            };
            match (o.day.is_empty(), o.year.is_empty()) {
                (false, false) => format!("{m} {day}, {year}"),
                (false, true) => format!("{m} {day}"),
                (true, false) => format!("{m} {year}"),
                (true, true) => m,
            }
        } else {
            let m = if o.month == "2-digit" { format!("{month_num:02}") } else { format!("{month_num}") };
            let mut pieces = Vec::new();
            if !o.month.is_empty() {
                pieces.push(m);
            }
            if !o.day.is_empty() {
                pieces.push(day.clone());
            }
            if !o.year.is_empty() {
                pieces.push(year.clone());
            }
            pieces.join("/")
        };
        date = match (weekday.is_empty(), core.is_empty()) {
            (true, _) => core,
            (false, true) => weekday,
            (false, false) => format!("{weekday}, {core}"),
        };
    }
    let mut time = String::new();
    let show_hour = !o.hour.is_empty() || !time_style.is_empty();
    if show_hour || !o.minute.is_empty() {
        let (h, ampm) = if o.hour12 {
            let h = p.hour % 12;
            (if h == 0 { 12 } else { h }, if p.hour < 12 { " AM" } else { " PM" })
        } else {
            (p.hour, "")
        };
        let hour = if o.hour == "2-digit" || (!o.hour12 && !time_style.is_empty()) { format!("{h:02}") } else { format!("{h}") };
        let mut pieces = Vec::new();
        if show_hour {
            pieces.push(hour);
        }
        if !o.minute.is_empty() || !time_style.is_empty() {
            pieces.push(format!("{:02}", p.minute));
        }
        if !o.second.is_empty() || matches!(time_style, "full" | "long" | "medium") {
            let mut s = format!("{:02}", p.second);
            if o.fractional > 0 {
                s.push('.');
                s.push_str(&format!("{:03}", p.ms)[..o.fractional]);
            }
            pieces.push(s);
        }
        time = pieces.join(":");
        if show_hour {
            time.push_str(ampm);
        }
        if !o.time_zone_name.is_empty() || matches!(time_style, "full" | "long") {
            time.push(' ');
            time.push_str(if o.utc || interp.time_zone_offset == 0.0 { "UTC" } else { "GMT" });
        }
    }
    match (date.is_empty(), time.is_empty()) {
        (false, false) => {
            if matches!(date_style, "full" | "long") { format!("{date} at {time}") } else { format!("{date}, {time}") }
        }
        (false, true) => date,
        _ => time,
    }
}

/// `date.toLocaleString(locales, options)` and friends.
pub fn format_date_with(interp: &mut Interp, t: f64, _locales: &Value, options: &Value, defaults: DateDefaults) -> Thrown<Value> {
    let o = read_date_options(interp, options, defaults)?;
    Ok(Value::string(format_date(interp, t, &o)))
}

/// The options object an Intl object keeps (in a hidden property).
fn keep_options(interp: &mut Interp, this: &Value, options: &Value, tag: &str) -> Thrown<Value> {
    let Value::Object(o) = this else { return interp.type_error(format!("Intl.{tag} requires 'new'")) };
    let copy = interp.object();
    if let Value::Object(src) = options {
        for k in super::object::enumerable_keys(interp, src)? {
            let v = interp.get_key(options, &k)?;
            copy.define_key(k, v, shape::DEFAULT);
        }
    }
    o.define("@@intl", Value::Object(copy), false);
    o.define("@@tag", Value::str(tag), false);
    Ok(this.clone())
}

fn kept(interp: &mut Interp, this: &Value) -> Thrown<Value> {
    match this {
        Value::Object(o) => match o.borrow().own("@@intl") {
            Some(Slot::Data { value, .. }) => Ok(value),
            _ => interp.type_error("Method called on incompatible receiver"),
        },
        _ => interp.type_error("Method called on incompatible receiver"),
    }
}

fn plural(n: f64, ordinal: bool) -> &'static str {
    if ordinal {
        let i = n.abs() as u64;
        return match (i % 10, i % 100) {
            (1, r) if r != 11 => "one",
            (2, r) if r != 12 => "two",
            (3, r) if r != 13 => "few",
            _ => "other",
        };
    }
    if n == 1.0 { "one" } else { "other" }
}

pub fn install(interp: &mut Interp) {
    let intl = interp.object();
    intl.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("Intl"), shape::CONFIGURABLE);
    method(interp, &intl, "getCanonicalLocales", 1, |i, _, a| {
        let list = match arg(a, 0) {
            Value::Undefined => Vec::new(),
            v @ Value::String(_) => vec![v],
            v => i.iterate(&v)?,
        };
        Ok(i.array(list))
    });
    method(interp, &intl, "supportedValuesOf", 1, |i, _, _| Ok(i.array(Vec::new())));

    macro_rules! intl_class {
        ($name:expr, $tag:expr, $proto:ident) => {{
            let $proto = interp.object();
            let ctor = interp.native($name, 0, |i, this, a| {
                let target = if i.new_target.is_undefined() {
                    // Intl constructors may be called without new.
                    let proto = match i.get(&Value::Object(i.global.clone()), "Intl")? {
                        v @ Value::Object(_) => {
                            let c = i.get(&v, $tag)?;
                            i.get(&c, "prototype")?
                        }
                        _ => Value::Undefined,
                    };
                    let proto = match proto {
                        Value::Object(p) => Some(p),
                        _ => None,
                    };
                    Value::Object(Obj::new(proto, Kind::Plain))
                } else {
                    this.clone()
                };
                keep_options(i, &target, &arg(a, 1), $tag)
            });
            super::setup_constructor(interp, &ctor, &$proto, $name);
            method(interp, &ctor, "supportedLocalesOf", 1, |i, _, _| Ok(i.array(vec![Value::str("en-US")])));
            $proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str(concat!("Intl.", $tag)), shape::CONFIGURABLE);
            intl.define($tag, Value::Object(ctor), false);
            $proto
        }};
    }

    let nf = intl_class!("NumberFormat", "NumberFormat", nf_proto);
    getter(interp, &nf, "format", |i, this, _| {
        let f: Captured = |i, d, _, a| {
            let options = kept(i, &d[0])?;
            let n = match i.to_numeric(&arg(a, 0))? {
                Value::BigInt(b) => b.to_f64(),
                Value::Number(n) => n,
                _ => f64::NAN,
            };
            format_number_with(i, n, &Value::Undefined, &options)
        };
        Ok(i.captured("", 1, f, vec![this.clone()]))
    });
    method(interp, &nf, "formatToParts", 1, |i, this, a| {
        let options = kept(i, this)?;
        let n = i.to_number(&arg(a, 0))?;
        let text = format_number_with(i, n, &Value::Undefined, &options)?;
        let part = i.object();
        part.define("type", Value::str("literal"), true);
        part.define("value", text, true);
        Ok(i.array(vec![Value::Object(part)]))
    });
    method(interp, &nf, "resolvedOptions", 0, |i, this, _| {
        let options = kept(i, this)?;
        let o = read_number_options(i, &options)?;
        let out = i.object();
        out.define("locale", Value::str("en-US"), true);
        out.define("numberingSystem", Value::str("latn"), true);
        out.define("style", Value::string(o.style.clone()), true);
        if o.style == "currency" {
            out.define("currency", Value::string(o.currency.clone()), true);
        }
        out.define("minimumIntegerDigits", Value::Number(o.min_int as f64), true);
        out.define("minimumFractionDigits", Value::Number(o.min_frac as f64), true);
        out.define("maximumFractionDigits", Value::Number(o.max_frac as f64), true);
        out.define("useGrouping", Value::Bool(o.grouping), true);
        out.define("notation", Value::string(o.notation.clone()), true);
        out.define("signDisplay", Value::string(o.sign_display.clone()), true);
        Ok(Value::Object(out))
    });

    let dtf = intl_class!("DateTimeFormat", "DateTimeFormat", dtf_proto);
    getter(interp, &dtf, "format", |i, this, _| {
        let f: Captured = |i, d, _, a| {
            let options = kept(i, &d[0])?;
            let t = match arg(a, 0) {
                Value::Undefined => (i.clock)(),
                v @ Value::Object(_) => i.to_number(&v)?,
                v => i.to_number(&v)?,
            };
            format_date_with(i, t, &Value::Undefined, &options, DateDefaults::Date)
        };
        Ok(i.captured("", 1, f, vec![this.clone()]))
    });
    method(interp, &dtf, "formatToParts", 1, |i, this, a| {
        let options = kept(i, this)?;
        let t = match arg(a, 0) {
            Value::Undefined => (i.clock)(),
            v => i.to_number(&v)?,
        };
        let text = format_date_with(i, t, &Value::Undefined, &options, DateDefaults::Date)?;
        let part = i.object();
        part.define("type", Value::str("literal"), true);
        part.define("value", text, true);
        Ok(i.array(vec![Value::Object(part)]))
    });
    method(interp, &dtf, "formatRange", 2, |i, this, a| {
        let options = kept(i, this)?;
        let a0 = i.to_number(&arg(a, 0))?;
        let a1 = i.to_number(&arg(a, 1))?;
        let x = format_date_with(i, a0, &Value::Undefined, &options, DateDefaults::Date)?;
        let y = format_date_with(i, a1, &Value::Undefined, &options, DateDefaults::Date)?;
        let (x, y) = (i.to_string(&x)?, i.to_string(&y)?);
        Ok(Value::string(if x == y { String::from(x.as_str()) } else { format!("{x} – {y}") }))
    });
    method(interp, &dtf, "resolvedOptions", 0, |i, _, _| {
        let out = i.object();
        out.define("locale", Value::str("en-US"), true);
        out.define("calendar", Value::str("gregory"), true);
        out.define("numberingSystem", Value::str("latn"), true);
        let zone = if i.time_zone_offset == 0.0 { String::from("UTC") } else { format!("Etc/GMT{}{}", if i.time_zone_offset < 0.0 { "+" } else { "-" }, (i.time_zone_offset.abs() / 60.0) as i64) };
        out.define("timeZone", Value::string(zone), true);
        Ok(Value::Object(out))
    });

    let collator = intl_class!("Collator", "Collator", collator_proto);
    getter(interp, &collator, "compare", |i, this, _| {
        let f: Captured = |i, d, _, a| {
            let options = kept(i, &d[0])?;
            let numeric = truthy(&option(i, &options, "numeric")?);
            let sensitivity = string_option(i, &options, "sensitivity", "variant")?;
            let x = i.to_string(&arg(a, 0))?;
            let y = i.to_string(&arg(a, 1))?;
            Ok(Value::Number(collate_with(&x, &y, numeric, sensitivity == "base" || sensitivity == "accent") as f64))
        };
        Ok(i.captured("", 2, f, vec![this.clone()]))
    });
    method(interp, &collator, "resolvedOptions", 0, |i, _, _| {
        let out = i.object();
        out.define("locale", Value::str("en-US"), true);
        out.define("usage", Value::str("sort"), true);
        out.define("sensitivity", Value::str("variant"), true);
        Ok(Value::Object(out))
    });

    let pr = intl_class!("PluralRules", "PluralRules", pr_proto);
    method(interp, &pr, "select", 1, |i, this, a| {
        let options = kept(i, this)?;
        let ordinal = string_option(i, &options, "type", "cardinal")? == "ordinal";
        let n = i.to_number(&arg(a, 0))?;
        Ok(Value::str(plural(n, ordinal)))
    });
    method(interp, &pr, "resolvedOptions", 0, |i, _, _| {
        let out = i.object();
        out.define("locale", Value::str("en-US"), true);
        out.define("pluralCategories", i.array(vec![Value::str("one"), Value::str("other")]), true);
        Ok(Value::Object(out))
    });

    let rtf = intl_class!("RelativeTimeFormat", "RelativeTimeFormat", rtf_proto);
    method(interp, &rtf, "format", 2, |i, this, a| {
        let options = kept(i, this)?;
        let numeric_auto = string_option(i, &options, "numeric", "always")? == "auto";
        let n = i.to_number(&arg(a, 0))?;
        let unit = i.to_string(&arg(a, 1))?;
        let unit = unit.trim_end_matches('s');
        if !matches!(unit, "second" | "minute" | "hour" | "day" | "week" | "month" | "quarter" | "year") {
            return i.throw("RangeError", format!("Invalid unit argument for format() '{unit}'"));
        }
        if numeric_auto {
            let special = match (unit, n as i64, crate::number::fract(n) == 0.0) {
                ("day", 0, true) => Some("today"),
                ("day", 1, true) => Some("tomorrow"),
                ("day", -1, true) => Some("yesterday"),
                ("year", 0, true) => Some("this year"),
                ("year", 1, true) => Some("next year"),
                ("year", -1, true) => Some("last year"),
                ("month", 0, true) => Some("this month"),
                ("month", 1, true) => Some("next month"),
                ("month", -1, true) => Some("last month"),
                ("week", 0, true) => Some("this week"),
                ("week", 1, true) => Some("next week"),
                ("week", -1, true) => Some("last week"),
                ("second", 0, true) => Some("now"),
                _ => None,
            };
            if let Some(s) = special {
                return Ok(Value::str(s));
            }
        }
        let abs = n.abs();
        let count = group_digits(&crate::number::to_string(libm::trunc(abs)));
        let count = if crate::number::fract(abs) != 0.0 { crate::number::to_string(abs) } else { count };
        let word = if abs == 1.0 { String::from(unit) } else { format!("{unit}s") };
        Ok(Value::string(if n < 0.0 || (n == 0.0 && n.is_sign_negative()) { format!("{count} {word} ago") } else { format!("in {count} {word}") }))
    });

    let lf = intl_class!("ListFormat", "ListFormat", lf_proto);
    method(interp, &lf, "format", 1, |i, this, a| {
        let options = kept(i, this)?;
        let kind = string_option(i, &options, "type", "conjunction")?;
        let style = string_option(i, &options, "style", "long")?;
        let items: Vec<String> = i.iterate(&arg(a, 0))?.iter().map(|v| match v {
            Value::String(s) => String::from(s.as_str()),
            _ => String::new(),
        }).collect();
        let word = match (kind.as_str(), style.as_str()) {
            ("disjunction", _) => " or ",
            ("unit", _) => ", ",
            (_, "narrow") => ", ",
            (_, "short") => " & ",
            _ => " and ",
        };
        Ok(Value::string(match items.len() {
            0 => String::new(),
            1 => items[0].clone(),
            2 => format!("{}{word}{}", items[0], items[1]),
            n => {
                let head = items[..n - 1].join(", ");
                let join = if kind == "unit" { String::from(", ") } else { format!(",{word}") };
                format!("{head}{join}{}", items[n - 1])
            }
        }))
    });

    let segmenter = intl_class!("Segmenter", "Segmenter", seg_proto);
    method(interp, &segmenter, "segment", 1, |i, this, a| {
        let options = kept(i, this)?;
        let granularity = string_option(i, &options, "granularity", "grapheme")?;
        let s = i.to_string(&arg(a, 0))?;
        let mut out = Vec::new();
        let mut index = 0;
        let pieces: Vec<String> = if granularity == "word" {
            let mut list = Vec::new();
            let mut current = String::new();
            let mut word = None;
            for c in s.chars() {
                let is_word = c.is_alphanumeric();
                if word.is_some_and(|w| w != is_word) || (!is_word && !current.is_empty()) {
                    list.push(core::mem::take(&mut current));
                }
                current.push(c);
                word = Some(is_word);
            }
            if !current.is_empty() {
                list.push(current);
            }
            list
        } else {
            s.chars().map(String::from).collect()
        };
        for p in pieces {
            let seg = i.object();
            let len = crate::string::length16(&p);
            seg.define("segment", Value::string(p.clone()), true);
            seg.define("index", Value::Number(index as f64), true);
            seg.define("input", Value::String(s.clone()), true);
            if granularity == "word" {
                seg.define("isWordLike", Value::Bool(p.chars().any(char::is_alphanumeric)), true);
            }
            index += len;
            out.push(Value::Object(seg));
        }
        Ok(i.array(out))
    });

    let locale_proto = interp.object();
    let locale = interp.native("Locale", 1, |i, this, a| {
        let tag = i.to_string(&arg(a, 0))?;
        if let Value::Object(o) = this {
            o.define("baseName", Value::String(tag.clone()), true);
            let mut parts = tag.split('-');
            o.define("language", Value::str(parts.next().unwrap_or("en")), true);
            if let Some(region) = parts.find(|p| p.len() == 2) {
                o.define("region", Value::str(region), true);
            }
        }
        Ok(this.clone())
    });
    super::setup_constructor(interp, &locale, &locale_proto, "Locale");
    method(interp, &locale_proto, "toString", 0, |i, this, _| i.get(this, "baseName"));
    method(interp, &locale_proto, "maximize", 0, |_, this, _| Ok(this.clone()));
    method(interp, &locale_proto, "minimize", 0, |_, this, _| Ok(this.clone()));
    intl.define("Locale", Value::Object(locale), false);
    let _ = JsStr::empty();
    interp.global.define("Intl", Value::Object(intl), false);
}
