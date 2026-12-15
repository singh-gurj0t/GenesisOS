//! Genesis's JavaScript engine: it reads a script ([`parser`], into the
//! tree in [`ast`]) and runs it ([`interp`]) with the language's built-in
//! objects. Values and objects are in [`value`].
//!
//! It runs much of modern JavaScript: `let` and `const`, arrow functions,
//! classes (with `extends`, `super`, getters, setters and fields),
//! destructuring, spread, default and rest parameters, template literals,
//! optional chaining (`?.`) and `??`, closures, exceptions, labelled loops,
//! `for...of` and `for...in`, regular expressions ([`regex`]), promises,
//! `async`/`await` and timers ([`promise`]); with Object, Array, String,
//! Number, Math, JSON, RegExp, Promise, Map, Set, Date, the errors and
//! `console`.
//!
//! `await` runs other jobs and timers until what it waits for settles, so
//! code after an async call runs once the call has finished (the results
//! are the same; the order of what happens meanwhile can differ).
//!
//! A host program can give scripts objects of its own (`Kind::Host`, with
//! its state in [`Interp::host`]), and run timers as time passes rather
//! than waiting for them ([`Interp::hold_timers`], `run_ready`): Browser
//! does, for web pages (genesis-web's `script`).
//!
//! Not yet: generators, modules, symbols beyond `Symbol.iterator`, and
//! getters on arrays.
//!
//! Each call is a step down Genesis's small program stack, so a script
//! may only call so deeply ([`interp::MAX_CALL_DEPTH`]), and run so long
//! ([`Interp::max_steps`]).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod ast;
mod builtins;
pub mod interp;
mod lexer;
pub mod number;
pub mod parser;
pub mod promise;
pub mod regex;
pub mod value;

pub use interp::Interp;
pub use value::Value;

/// Seconds since 1970 for a date and time (UTC).
pub fn seconds(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> u64 {
    let month = month.clamp(1, 12);
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) as i64 + 2) / 5 + day.max(1) as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    (days * 86_400 + (hour * 3600 + minute * 60 + second) as i64).max(0) as u64
}

#[cfg(test)]
mod tests;
