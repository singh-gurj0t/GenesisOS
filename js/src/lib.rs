//! Genesis's JavaScript engine. A script is read ([`parser`], into the
//! tree in [`ast`], then checked for the language's early errors, such as
//! a name declared twice), its names resolved ([`resolve`]), compiled to
//! bytecode ([`compiler`], [`bytecode`]) and run by a register machine
//! ([`vm`]), with the language's built-in objects ([`builtins`]).
//!
//! It runs modern JavaScript: classes (fields, private names, static
//! blocks, accessors), generators and async functions (`await` suspends,
//! as in browsers), async generators and `for await`, destructuring,
//! spread, optional chaining, tagged templates, labelled statements,
//! BigInt, ES modules ([`module`], with dynamic `import()`), Proxy and
//! Reflect, Symbol, Map, Set, WeakMap, WeakRef, typed arrays, RegExp
//! (named groups, lookbehind, `\p{...}` Unicode properties, the u, y, s
//! and d flags), Date, JSON, Intl basics, promises and timers
//! ([`promise`]). Names may use any Unicode letters (ID_Start and
//! ID_Continue).
//!
//! Objects keep their properties by shape ([`shape`]), so code that reads
//! a property remembers where it was (inline caches). Values are
//! reference counted ([`value`]); rings of garbage are found by the cycle
//! collector ([`gc`]).
//!
//! JavaScript calls JavaScript without using the program's stack (the VM
//! keeps its own frames), so recursion can go deep
//! ([`interp::MAX_CALL_DEPTH`]); native code calling back into scripts
//! nests only so far ([`interp::MAX_NATIVE_DEPTH`]). A script may run only
//! so long ([`Interp::max_steps`]).
//!
//! A host program can give scripts objects of its own (`Kind::Host`, with
//! its state in [`Interp::host`]), run timers as time passes rather than
//! waiting for them ([`Interp::hold_timers`], `run_ready`), and supply
//! modules ([`Interp::module_loader`]): Browser does, for web pages
//! (genesis-web's `script`).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod ast;
pub mod bigint;
pub mod builtins;
pub mod bytecode;
pub mod compiler;
mod early;
pub mod gc;
mod hashindex;
mod idtables;
pub mod interp;
mod lexer;
pub mod module;
pub mod number;
pub mod parser;
pub mod promise;
pub mod regex;
pub mod resolve;
pub mod shape;
pub mod string;
mod uniprops;
pub mod value;
pub mod vm;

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
