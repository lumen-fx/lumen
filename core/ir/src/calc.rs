//! CSS `calc()` over numbers and pixel lengths, folded to a plain value.
//!
//! The cascade runs [`fold`] on a declaration's value after `var()`
//! substitution and before the property parser reads it, so every property
//! that takes a length or a number takes a `calc()` of one. Typing follows
//! CSS Values 4: `+` and `-` need both sides of one type, `*` and `/`
//! multiply and divide the types (`10px / 2px` is the number `5`), and the
//! whole expression has to come out a number or a length. Division by zero is
//! rejected rather than producing an infinity.
//!
//! Units other than `px` (`%`, `em`, `vw` and the rest) need layout to carry
//! a calc length, so an expression using one is reported as not supported
//! rather than folded.

use std::borrow::Cow;
use std::fmt;

/// Why a `calc()` did not fold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalcError {
    /// The expression is not valid CSS: a type mismatch, a division by zero,
    /// an unknown unit, a stray token.
    Invalid(String),
    /// Valid CSS this engine does not fold yet: a unit other than `px`, a
    /// constant, or a math function other than `calc()`. Holds what was
    /// found, as the warning names it.
    Unsupported(String),
}

impl fmt::Display for CalcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(why) => write!(f, "invalid calc(): {why}"),
            Self::Unsupported(what) => write!(
                f,
                "{what} inside calc() is not supported on the desktop yet (a browser \
                 evaluates it); the desktop folds numbers and px lengths only"
            ),
        }
    }
}

impl std::error::Error for CalcError {}

/// The CSS units a `calc()` may name that this engine does not fold.
const OTHER_UNITS: &[&str] = &[
    "%", "em", "rem", "ex", "rex", "cap", "rcap", "ch", "rch", "ic", "ric", "lh", "rlh", "vw",
    "vh", "vi", "vb", "vmin", "vmax", "svw", "svh", "svi", "svb", "svmin", "svmax", "lvw", "lvh",
    "lvi", "lvb", "lvmin", "lvmax", "dvw", "dvh", "dvi", "dvb", "dvmin", "dvmax", "cqw", "cqh",
    "cqi", "cqb", "cqmin", "cqmax", "cm", "mm", "q", "in", "pt", "pc", "deg", "grad", "rad",
    "turn", "s", "ms", "hz", "khz", "dpi", "dpcm", "dppx", "x", "fr",
];

/// `value` with every `calc()` in it replaced by what it evaluates to: a
/// number (`10`) or a pixel length (`10px`). A value with no `calc()` comes
/// back borrowed. Quoted strings are left alone.
pub fn fold(value: &str) -> Result<Cow<'_, str>, CalcError> {
    if !value
        .as_bytes()
        .windows(5)
        .any(|w| w.eq_ignore_ascii_case(b"calc("))
    {
        return Ok(Cow::Borrowed(value));
    }
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut i = 0;
    let mut copied = 0;
    while i < bytes.len() {
        match bytes[i] {
            quote @ (b'"' | b'\'') => {
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            _ if starts_calc(bytes, i) => {
                let open = i + 4;
                let close = matching_paren(bytes, open)
                    .ok_or_else(|| CalcError::Invalid("unclosed parenthesis".into()))?;
                out.push_str(&value[copied..i]);
                out.push_str(&evaluate(&value[open + 1..close])?.to_css());
                i = close + 1;
                copied = i;
            }
            _ => i += 1,
        }
    }
    out.push_str(&value[copied.min(value.len())..]);
    Ok(Cow::Owned(out))
}

/// True when a `calc(` call starts at `at`, as a function name of its own
/// rather than the tail of a longer identifier.
fn starts_calc(bytes: &[u8], at: usize) -> bool {
    bytes.len() >= at + 5
        && bytes[at..at + 5].eq_ignore_ascii_case(b"calc(")
        && (at == 0 || !is_ident_byte(bytes[at - 1]))
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

/// The index of the `)` closing the `(` at `open`.
fn matching_paren(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, &b) in bytes.iter().enumerate().skip(open) {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// A value inside an expression: a magnitude and the power of `px` it
/// carries. `0` is a number, `1` a length, anything else an intermediate a
/// later `*` or `/` has to bring back.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Typed {
    value: f32,
    px: i32,
}

impl Typed {
    fn to_css(self) -> String {
        // No `-0`.
        let v = if self.value == 0.0 { 0.0 } else { self.value };
        if self.px == 1 {
            format!("{v}px")
        } else {
            format!("{v}")
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Value(Typed),
    Op(u8),
    Open,
    Close,
}

/// A token and whether whitespace came right before it.
type Spaced = (Token, bool);

/// Evaluate the body of one `calc()`.
fn evaluate(body: &str) -> Result<Typed, CalcError> {
    let tokens = tokenize(body)?;
    if tokens.is_empty() {
        return Err(CalcError::Invalid("empty calc()".into()));
    }
    let mut parser = Parser { tokens, at: 0 };
    let result = parser.sum()?;
    if let Some((token, _)) = parser.tokens.get(parser.at) {
        return Err(CalcError::Invalid(match token {
            Token::Close => "unbalanced parenthesis".into(),
            Token::Value(_) => {
                "expected an operator between two values; `+` and `-` need a space on each side"
                    .into()
            }
            _ => "unexpected token".into(),
        }));
    }
    if !result.value.is_finite() {
        return Err(CalcError::Invalid("the result is out of range".into()));
    }
    match result.px {
        0 | 1 => Ok(result),
        _ => Err(CalcError::Invalid(
            "the result is neither a number nor a length".into(),
        )),
    }
}

fn tokenize(body: &str) -> Result<Vec<Spaced>, CalcError> {
    let bytes = body.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    let mut spaced = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            spaced = true;
            i += 1;
            continue;
        }
        let starts_number = b.is_ascii_digit()
            || (b == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit))
            || (matches!(b, b'+' | b'-')
                && (bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
                    || (bytes.get(i + 1) == Some(&b'.')
                        && bytes.get(i + 2).is_some_and(u8::is_ascii_digit))));
        let token = if starts_number {
            let (typed, end) = number(body, i)?;
            i = end;
            Token::Value(typed)
        } else if matches!(b, b'+' | b'-' | b'*' | b'/') {
            i += 1;
            Token::Op(b)
        } else if b == b'(' {
            i += 1;
            Token::Open
        } else if b == b')' {
            i += 1;
            Token::Close
        } else if is_ident_byte(b) {
            let start = i;
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            let name = &body[start..i];
            if bytes.get(i) != Some(&b'(') {
                return Err(CalcError::Unsupported(format!("`{name}`")));
            }
            i += 1;
            if name.eq_ignore_ascii_case("calc") {
                Token::Open
            } else if name.eq_ignore_ascii_case("var") {
                return Err(CalcError::Invalid("a var() is left unresolved".into()));
            } else {
                return Err(CalcError::Unsupported(format!("{name}()")));
            }
        } else {
            return Err(CalcError::Invalid(format!(
                "unexpected `{}`",
                body[i..].chars().next().unwrap_or(' ')
            )));
        };
        tokens.push((token, spaced));
        spaced = false;
    }
    Ok(tokens)
}

/// Read the number (and unit) starting at `start`; returns it and the index
/// past it.
fn number(body: &str, start: usize) -> Result<(Typed, usize), CalcError> {
    let bytes = body.as_bytes();
    let mut i = start;
    if matches!(bytes[i], b'+' | b'-') {
        i += 1;
    }
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
        i += 1;
    }
    // An exponent: `e` followed by digits, optionally signed. An `e` that is
    // not one (`2em`) starts the unit.
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        let mut j = i + 1;
        if j < bytes.len() && matches!(bytes[j], b'+' | b'-') {
            j += 1;
        }
        if bytes.get(j).is_some_and(u8::is_ascii_digit) {
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            i = j;
        }
    }
    let digits = &body[start..i];
    let value: f32 = digits
        .parse()
        .map_err(|_| CalcError::Invalid(format!("bad number `{digits}`")))?;
    let unit_start = i;
    if bytes.get(i) == Some(&b'%') {
        i += 1;
    } else {
        while i < bytes.len() && is_ident_byte(bytes[i]) {
            i += 1;
        }
    }
    let unit = body[unit_start..i].to_ascii_lowercase();
    let px = match unit.as_str() {
        "" => 0,
        "px" => 1,
        u if OTHER_UNITS.contains(&u) => {
            return Err(CalcError::Unsupported(format!(
                "`{}`",
                &body[unit_start..i]
            )));
        }
        _ => {
            return Err(CalcError::Invalid(format!(
                "unknown unit `{}`",
                &body[unit_start..i]
            )));
        }
    };
    Ok((Typed { value, px }, i))
}

struct Parser {
    tokens: Vec<Spaced>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Spaced> {
        self.tokens.get(self.at)
    }

    /// `product (('+' | '-') product)*`, each sign with whitespace on both
    /// sides as CSS requires.
    fn sum(&mut self) -> Result<Typed, CalcError> {
        let mut left = self.product()?;
        while let Some(&(Token::Op(op @ (b'+' | b'-')), spaced_before)) = self.peek() {
            let spaced_after = self.tokens.get(self.at + 1).is_some_and(|(_, s)| *s);
            if !spaced_before || !spaced_after {
                return Err(CalcError::Invalid(
                    "`+` and `-` need a space on each side".into(),
                ));
            }
            self.at += 1;
            let right = self.product()?;
            if left.px != right.px {
                return Err(CalcError::Invalid(format!(
                    "`{}` needs both sides of one type, a number and a number or a length \
                     and a length",
                    op as char
                )));
            }
            left.value = if op == b'+' {
                left.value + right.value
            } else {
                left.value - right.value
            };
        }
        Ok(left)
    }

    /// `term (('*' | '/') term)*`.
    fn product(&mut self) -> Result<Typed, CalcError> {
        let mut left = self.term()?;
        while let Some(&(Token::Op(op @ (b'*' | b'/')), _)) = self.peek() {
            self.at += 1;
            let right = self.term()?;
            if op == b'*' {
                left = Typed {
                    value: left.value * right.value,
                    px: left.px + right.px,
                };
            } else {
                if right.value == 0.0 {
                    return Err(CalcError::Invalid("division by zero".into()));
                }
                left = Typed {
                    value: left.value / right.value,
                    px: left.px - right.px,
                };
            }
        }
        Ok(left)
    }

    /// A value, or a parenthesized (or nested `calc()`) sum.
    fn term(&mut self) -> Result<Typed, CalcError> {
        let Some((token, _)) = self.tokens.get(self.at).cloned() else {
            return Err(CalcError::Invalid("the expression ends early".into()));
        };
        self.at += 1;
        match token {
            Token::Value(v) => Ok(v),
            Token::Open => {
                let inner = self.sum()?;
                match self.peek() {
                    Some((Token::Close, _)) => {
                        self.at += 1;
                        Ok(inner)
                    }
                    _ => Err(CalcError::Invalid("unbalanced parenthesis".into())),
                }
            }
            Token::Close => Err(CalcError::Invalid("the expression ends early".into())),
            Token::Op(op) => Err(CalcError::Invalid(format!(
                "`{}` is missing a value before it",
                op as char
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(value: &str) -> String {
        fold(value)
            .unwrap_or_else(|e| panic!("{value}: {e}"))
            .into_owned()
    }

    fn invalid(value: &str) -> String {
        match fold(value) {
            Err(CalcError::Invalid(why)) => why,
            other => panic!("{value}: expected invalid, got {other:?}"),
        }
    }

    fn unsupported(value: &str) {
        match fold(value) {
            Err(CalcError::Unsupported(_)) => {}
            other => panic!("{value}: expected unsupported, got {other:?}"),
        }
    }

    #[test]
    fn a_value_without_calc_comes_back_borrowed() {
        assert!(matches!(fold("8px 4px"), Ok(Cow::Borrowed("8px 4px"))));
        assert!(matches!(fold(""), Ok(Cow::Borrowed(""))));
    }

    #[test]
    fn numbers_and_lengths_fold() {
        assert_eq!(ok("calc(8px * 1.25)"), "10px");
        assert_eq!(ok("calc(13px * 1.25)"), "16.25px");
        assert_eq!(ok("calc(8px / 2)"), "4px");
        assert_eq!(ok("calc(2 * 3)"), "6");
        assert_eq!(ok("calc(8px + 2px)"), "10px");
        assert_eq!(ok("calc(8px - 10px)"), "-2px");
        assert_eq!(ok("calc(0.1 + 0.2)"), "0.3");
        assert_eq!(ok("calc(1e1px)"), "10px");
        assert_eq!(ok("CALC(2PX * 2)"), "4px");
        assert_eq!(ok("calc(.5 * 4px)"), "2px");
        assert_eq!(ok("calc(-2px * -1)"), "2px");
        assert_eq!(ok("calc(0px * -1)"), "0px");
    }

    #[test]
    fn precedence_and_parentheses() {
        assert_eq!(ok("calc(2px + 3px * 2)"), "8px");
        assert_eq!(ok("calc((2px + 3px) * 2)"), "10px");
        assert_eq!(ok("calc(20px - 4px - 2px)"), "14px");
        assert_eq!(ok("calc(16px / 4 / 2)"), "2px");
        assert_eq!(ok("calc(2 * (3 + (4 - 1)))"), "12");
    }

    #[test]
    fn nested_calc_is_a_parenthesis() {
        assert_eq!(ok("calc(calc(4px + 4px) * 2)"), "16px");
        assert_eq!(ok("calc(2 * calc(1 + calc(2 / 2)))"), "4");
    }

    #[test]
    fn every_calc_in_a_value_folds_in_place() {
        assert_eq!(ok("calc(2px * 2) 8px"), "4px 8px");
        assert_eq!(ok("1px solid #fff calc(1 + 1)"), "1px solid #fff 2");
        assert_eq!(
            ok("translate(calc(4px * 2), calc(1px + 1px))"),
            "translate(8px, 2px)"
        );
        assert_eq!(ok("\"calc(1 + 1)\" calc(1 + 1)"), "\"calc(1 + 1)\" 2");
    }

    #[test]
    fn typed_arithmetic_follows_css_values_4() {
        assert_eq!(ok("calc(10px / 2px)"), "5");
        assert_eq!(ok("calc(2px * 3px / 1px)"), "6px");
        assert!(invalid("calc(2px * 2px)").contains("neither a number nor a length"));
        assert!(invalid("calc(2 / 2px)").contains("neither"));
        assert!(invalid("calc(8px + 2)").contains("one type"));
        assert!(invalid("calc(2 - 8px)").contains("one type"));
    }

    #[test]
    fn bad_expressions_are_invalid() {
        assert!(invalid("calc(8px / 0)").contains("division by zero"));
        assert!(invalid("calc(8px / (1 - 1))").contains("division by zero"));
        assert!(invalid("calc(8foo + 1px)").contains("unknown unit"));
        assert!(invalid("calc(8px-2px)").contains("unknown unit"));
        assert!(invalid("calc(8px+2px)").contains("space"));
        assert!(invalid("calc(8px -2px)").contains("space"));
        assert!(invalid("calc(8px +(2px))").contains("space"));
        assert!(invalid("calc(8px 2px)").contains("operator"));
        assert!(invalid("calc()").contains("empty"));
        assert!(invalid("calc(8px *)").contains("ends early"));
        assert!(invalid("calc(* 2)").contains("missing a value"));
        assert!(invalid("calc((8px)").contains("unclosed"));
        assert!(invalid("calc(var(--x) * 2)").contains("var()"));
        assert!(invalid("calc(1e30 * 1e30)").contains("out of range"));
    }

    #[test]
    fn other_units_are_unsupported() {
        unsupported("calc(100% - 8px)");
        unsupported("calc(2em * 2)");
        unsupported("calc(1rem + 4px)");
        unsupported("calc(100vw / 3)");
        unsupported("calc(1s * 2)");
        unsupported("calc(min(1px, 2px))");
        unsupported("calc(pi * 2)");
    }

    #[test]
    fn errors_read_as_a_warning_reason() {
        assert_eq!(
            fold("calc(8px / 0)").unwrap_err().to_string(),
            "invalid calc(): division by zero"
        );
        assert_eq!(
            fold("calc(100% - 8px)").unwrap_err().to_string(),
            "`%` inside calc() is not supported on the desktop yet (a browser evaluates it); \
             the desktop folds numbers and px lengths only"
        );
    }
}
