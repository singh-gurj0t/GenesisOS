//! Bidi and line breaking against Unicode's own conformance tests
//! (BidiTest.txt, BidiCharacterTest.txt, auxiliary/LineBreakTest.txt from
//! the UCD). They're big (17 MB), so they stay outside the repo: the tests
//! read them from $GENESIS_UCD, or %LOCALAPPDATA%\genesis-os\unicode\18.0.0\ucd
//! (see text/tools/unicode.py), and say so and pass if they're missing.

use genesis_text::bidi::{line_levels, resolve, resolve_classes, visual_order};
use genesis_text::linebreak::{breaks_chars, Break};
use genesis_text::unicode::BidiClass;

fn ucd(file: &str) -> Option<String> {
    let dir = std::env::var("GENESIS_UCD").unwrap_or_else(|_| {
        format!("{}/genesis-os/unicode/18.0.0/ucd", std::env::var("LOCALAPPDATA").unwrap_or_default())
    });
    match std::fs::read_to_string(format!("{dir}/{file}")) {
        Ok(s) => Some(s),
        Err(_) => {
            println!("SKIPPED: {dir}/{file} isn't there");
            None
        }
    }
}

fn class(name: &str) -> BidiClass {
    BidiClass::ALL.into_iter().find(|c| format!("{c:?}") == name).unwrap_or_else(|| panic!("class {name}"))
}

#[test]
fn bidi_character_test() {
    let Some(data) = ucd("BidiCharacterTest.txt") else { return };
    let (mut total, mut failed) = (0, 0);
    for line in data.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
        let f: Vec<&str> = line.split(';').collect();
        let chars: Vec<char> = f[0].split_whitespace().map(|h| char::from_u32(u32::from_str_radix(h, 16).unwrap()).unwrap()).collect();
        let dir = match f[1] {
            "0" => Some(0),
            "1" => Some(1),
            _ => None,
        };
        let want_para: u8 = f[2].parse().unwrap();
        let want_levels: Vec<Option<u8>> = f[3].split_whitespace().map(|l| l.parse().ok()).collect();
        let want_order: Vec<usize> = f[4].split_whitespace().map(|i| i.parse().unwrap()).collect();
        let p = resolve(&chars, dir);
        let levels = line_levels(&p, 0, chars.len());
        let ok_levels = p.level == want_para
            && want_levels.iter().zip(&levels).all(|(w, &g)| w.is_none_or(|w| w == g));
        let order: Vec<usize> = visual_order(&levels).into_iter().filter(|&i| want_levels[i].is_some()).collect();
        total += 1;
        if !ok_levels || order != want_order {
            failed += 1;
            if failed <= 10 {
                println!("FAIL {line}\n  got para {} levels {levels:?} order {order:?}", p.level);
            }
        }
    }
    println!("BidiCharacterTest: {}/{total} pass", total - failed);
    assert_eq!(failed, 0);
}

#[test]
fn bidi_test() {
    let Some(data) = ucd("BidiTest.txt") else { return };
    let (mut total, mut failed) = (0, 0);
    let mut want_levels: Vec<Option<u8>> = Vec::new();
    let mut want_order: Vec<usize> = Vec::new();
    for line in data.lines() {
        if let Some(l) = line.strip_prefix("@Levels:") {
            want_levels = l.split_whitespace().map(|x| x.parse().ok()).collect();
            continue;
        }
        if let Some(l) = line.strip_prefix("@Reorder:") {
            want_order = l.split_whitespace().map(|x| x.parse().unwrap()).collect();
            continue;
        }
        if line.starts_with('#') || line.starts_with('@') || line.trim().is_empty() {
            continue;
        }
        let (types, bits) = line.split_once(';').unwrap();
        let classes: Vec<BidiClass> = types.split_whitespace().map(class).collect();
        let bits: u32 = bits.trim().parse().unwrap();
        for (bit, dir) in [(1, None), (2, Some(0)), (4, Some(1))] {
            if bits & bit == 0 {
                continue;
            }
            let p = resolve_classes(&classes, &[], dir);
            let levels = line_levels(&p, 0, classes.len());
            let ok_levels = want_levels.iter().zip(&levels).all(|(w, &g)| w.is_none_or(|w| w == g));
            let order: Vec<usize> = visual_order(&levels).into_iter().filter(|&i| want_levels[i].is_some()).collect();
            total += 1;
            if !ok_levels || order != want_order {
                failed += 1;
                if failed <= 10 {
                    println!("FAIL {line} dir {dir:?}: want {want_levels:?} {want_order:?}\n  got {levels:?} {order:?}");
                }
            }
        }
    }
    println!("BidiTest: {}/{total} pass", total - failed);
    assert_eq!(failed, 0);
}

#[test]
fn line_break_test() {
    let Some(data) = ucd("auxiliary/LineBreakTest.txt") else { return };
    let (mut total, mut failed) = (0, 0);
    for line in data.lines() {
        let line = line.split('#').next().unwrap().trim();
        if line.is_empty() {
            continue;
        }
        let mut chars = Vec::new();
        let mut want = Vec::new();
        let mut tokens = line.split_whitespace();
        tokens.next(); // The × at the start.
        while let Some(cp) = tokens.next() {
            chars.push(char::from_u32(u32::from_str_radix(cp, 16).unwrap()).unwrap());
            want.push(tokens.next().unwrap() == "÷");
        }
        let got: Vec<bool> = breaks_chars(&chars).into_iter().map(|b| b != Break::Never).collect();
        total += 1;
        if got != want {
            failed += 1;
            if failed <= 15 {
                println!("FAIL {line}\n  got {}", got.iter().map(|&b| if b { '÷' } else { '×' }).collect::<String>());
            }
        }
    }
    println!("LineBreakTest: {}/{total} pass", total - failed);
    assert_eq!(failed, 0);
}
