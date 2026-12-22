//! Arithmetic, for Search's answers: type `12*7+3` and the answer shows.
//!
//! Numbers (with decimals), `+ - * / %` (`x`, `×` and `÷` too), `^` for
//! powers (whole ones), brackets, and a minus in front. Anything else, or
//! nothing to work out (a lone number), isn't an expression: no answer.
//! Plain `f64`, with nothing from `std` (no `powf` or `sqrt` in `core`).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Token {
    Number(f64),
    Op(char),
    Open,
    Close,
}

fn tokens(text: &str) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&c) = chars.peek() {
        match c {
            ' ' => {
                chars.next();
            }
            '0'..='9' | '.' => {
                let mut number = String::new();
                while let Some(&d) = chars.peek() {
                    if d.is_ascii_digit() || d == '.' {
                        number.push(d);
                        chars.next();
                    } else if d == ',' {
                        chars.next(); // 1,000
                    } else {
                        break;
                    }
                }
                out.push(Token::Number(number.parse().ok()?));
            }
            '+' | '-' | '*' | '/' | '%' | '^' => {
                out.push(Token::Op(c));
                chars.next();
            }
            'x' | 'X' | '×' => {
                out.push(Token::Op('*'));
                chars.next();
            }
            '÷' => {
                out.push(Token::Op('/'));
                chars.next();
            }
            '(' => {
                out.push(Token::Open);
                chars.next();
            }
            ')' => {
                out.push(Token::Close);
                chars.next();
            }
            _ => return None,
        }
    }
    Some(out)
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<Token> {
        self.tokens.get(self.at).copied()
    }

    fn take(&mut self) -> Option<Token> {
        let token = self.peek();
        self.at += 1;
        token
    }

    // sum := product (('+' | '-') product)*
    fn sum(&mut self) -> Option<f64> {
        let mut value = self.product()?;
        while let Some(Token::Op(op @ ('+' | '-'))) = self.peek() {
            self.take();
            let right = self.product()?;
            value = if op == '+' { value + right } else { value - right };
        }
        Some(value)
    }

    // product := power (('*' | '/' | '%') power)*
    fn product(&mut self) -> Option<f64> {
        let mut value = self.power()?;
        while let Some(Token::Op(op @ ('*' | '/' | '%'))) = self.peek() {
            self.take();
            let right = self.power()?;
            value = match op {
                '*' => value * right,
                _ if right == 0.0 => return None,
                '/' => value / right,
                _ => value % right,
            };
        }
        Some(value)
    }

    // power := unary ('^' power)?   (right to left: 2^3^2 is 2^9)
    fn power(&mut self) -> Option<f64> {
        let base = self.unary()?;
        if let Some(Token::Op('^')) = self.peek() {
            self.take();
            let exponent = self.power()?;
            return power(base, exponent);
        }
        Some(base)
    }

    // unary := '-' unary | '+' unary | atom
    fn unary(&mut self) -> Option<f64> {
        match self.peek()? {
            Token::Op('-') => {
                self.take();
                Some(-self.unary()?)
            }
            Token::Op('+') => {
                self.take();
                self.unary()
            }
            _ => self.atom(),
        }
    }

    // atom := number | '(' sum ')'
    fn atom(&mut self) -> Option<f64> {
        match self.take()? {
            Token::Number(n) => Some(n),
            Token::Open => {
                let value = self.sum()?;
                // A bracket left open is closed at the end, as typing goes.
                if self.peek().is_some() && self.take()? != Token::Close {
                    return None;
                }
                Some(value)
            }
            _ => None,
        }
    }
}

/// `base` to a whole power (by squaring), or `None` for a fraction.
fn power(base: f64, exponent: f64) -> Option<f64> {
    if exponent != (exponent as i64) as f64 || exponent.abs() > 4096.0 {
        return None;
    }
    let mut n = exponent.abs() as u64;
    let (mut result, mut square) = (1.0f64, base);
    while n > 0 {
        if n & 1 == 1 {
            result *= square;
        }
        square *= square;
        n >>= 1;
    }
    if exponent < 0.0 {
        if result == 0.0 {
            return None;
        }
        result = 1.0 / result;
    }
    Some(result)
}

/// Works out `text`, if it's arithmetic with something to work out.
pub fn evaluate(text: &str) -> Option<f64> {
    let tokens = tokens(text)?;
    // A lone number (or nothing) isn't a sum to do.
    if !tokens.iter().any(|t| matches!(t, Token::Op(_))) {
        return None;
    }
    let mut parser = Parser { tokens, at: 0 };
    let value = parser.sum()?;
    (parser.at == parser.tokens.len() && value.is_finite()).then_some(value)
}

/// A result as people write it: whole numbers without a point, others to
/// 10 significant digits, very big or small ones with an exponent.
pub fn format(value: f64) -> String {
    let value = if value == 0.0 { 0.0 } else { value }; // no "-0"
    let magnitude = if value < 0.0 { -value } else { value };
    if magnitude >= 1e15 || (magnitude != 0.0 && magnitude < 1e-6) {
        let text = format!("{value:.6e}");
        // 1.500000e3 → 1.5e3
        if let Some((mantissa, exponent)) = text.split_once('e') {
            let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
            return format!("{mantissa}e{exponent}");
        }
        return text;
    }
    if value == (value as i64) as f64 {
        return format!("{}", value as i64);
    }
    // Ten significant digits.
    let mut digits = 10i32;
    let mut scale = magnitude;
    while scale >= 1.0 && digits > 0 {
        scale /= 10.0;
        digits -= 1;
    }
    let text = format!("{value:.*}", digits.max(0) as usize);
    let text = text.trim_end_matches('0').trim_end_matches('.');
    String::from(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(text: &str) -> Option<String> {
        evaluate(text).map(format)
    }

    #[test]
    fn works_things_out() {
        assert_eq!(answer("12*7+3").as_deref(), Some("87"));
        assert_eq!(answer("2 + 3 * 4").as_deref(), Some("14"));
        assert_eq!(answer("(2 + 3) * 4").as_deref(), Some("20"));
        assert_eq!(answer("10 / 4").as_deref(), Some("2.5"));
        assert_eq!(answer("1/3").as_deref(), Some("0.3333333333"));
        assert_eq!(answer("2^10").as_deref(), Some("1024"));
        assert_eq!(answer("2^3^2").as_deref(), Some("512"));
        assert_eq!(answer("2^-2").as_deref(), Some("0.25"));
        assert_eq!(answer("-5 + 2").as_deref(), Some("-3"));
        assert_eq!(answer("17 % 5").as_deref(), Some("2"));
        assert_eq!(answer("3 x 4").as_deref(), Some("12"));
        assert_eq!(answer("9 ÷ 3 × 2").as_deref(), Some("6"));
        assert_eq!(answer("1,000 * 3").as_deref(), Some("3000"));
        assert_eq!(answer("0.1 + 0.2").as_deref(), Some("0.3"));
        assert_eq!(answer("(1 + 2").as_deref(), Some("3"));
        assert_eq!(answer("1e3").as_deref(), None);
        assert_eq!(answer("10^20").as_deref(), Some("1e20"));
        assert_eq!(answer("1 - 1").as_deref(), Some("0"));
        assert_eq!(answer("0 * -1").as_deref(), Some("0"));
    }

    #[test]
    fn not_arithmetic() {
        for text in ["", "42", "notes", "1 +", "* 2", "1 / 0", "5 % 0", "2^0.5", "(1 + 2))", "1 2", "calc 1+1"] {
            assert_eq!(evaluate(text), None, "{text}");
        }
    }
}
