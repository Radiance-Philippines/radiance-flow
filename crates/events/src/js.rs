//! JavaScript semantics for the few operations the Node live hub relies on: `JSON.parse`, `JSON.stringify`,
//! `Number(x)` and `String(x)`. Strings are UTF-16 code unit vectors so lone surrogates survive, objects keep
//! JS property order, numbers are `f64` formatted the way `Number.prototype.toString` does.

use indexmap::IndexMap;

/// Deepest nesting the parser accepts (V8 copes with more; a deeper document is refused here).
const MAX_DEPTH: usize = 1000;

/// A value as JavaScript sees it after `JSON.parse`.
#[derive(Clone, Debug, PartialEq)]
pub enum JsValue {
    Null,
    Bool(bool),
    Number(f64),
    /// UTF-16 code units.
    String(Vec<u16>),
    Array(Vec<JsValue>),
    Object(JsObject),
}

impl JsValue {
    /// A string value from Rust text.
    pub fn str(s: &str) -> JsValue {
        JsValue::String(s.encode_utf16().collect())
    }

    /// JS `ToBoolean`.
    pub fn is_truthy(&self) -> bool {
        match self {
            JsValue::Null => false,
            JsValue::Bool(b) => *b,
            JsValue::Number(n) => !(*n == 0.0 || n.is_nan()),
            JsValue::String(s) => !s.is_empty(),
            JsValue::Array(_) | JsValue::Object(_) => true,
        }
    }

    /// The property `key` of an object value (`None` for other values and missing keys).
    pub fn get(&self, key: &str) -> Option<&JsValue> {
        match self {
            JsValue::Object(o) => o.get_str(key),
            _ => None,
        }
    }
}

/// An object whose keys are UTF-16 strings. A duplicate key keeps its first position and takes the last value;
/// [`JsObject::ordered`] gives the JS enumeration order (array-index keys first, ascending).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JsObject {
    map: IndexMap<Vec<u16>, JsValue>,
}

impl JsObject {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, key: Vec<u16>, value: JsValue) {
        self.map.insert(key, value);
    }

    /// Insert with a Rust string key (builder style).
    #[must_use]
    pub fn with(mut self, key: &str, value: JsValue) -> Self {
        self.map.insert(key.encode_utf16().collect(), value);
        self
    }

    pub fn get(&self, key: &[u16]) -> Option<&JsValue> {
        self.map.get(key)
    }

    pub fn get_str(&self, key: &str) -> Option<&JsValue> {
        let k: Vec<u16> = key.encode_utf16().collect();
        self.map.get(&k)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// The entries in `Object.entries` order.
    pub fn ordered(&self) -> Vec<(&Vec<u16>, &JsValue)> {
        let mut indexed: Vec<(u32, &Vec<u16>, &JsValue)> = Vec::new();
        let mut rest: Vec<(&Vec<u16>, &JsValue)> = Vec::new();
        for (k, v) in &self.map {
            match array_index(k) {
                Some(i) => indexed.push((i, k, v)),
                None => rest.push((k, v)),
            }
        }
        indexed.sort_by_key(|e| e.0);
        let mut out: Vec<(&Vec<u16>, &JsValue)> = indexed.into_iter().map(|(_, k, v)| (k, v)).collect();
        out.extend(rest);
        out
    }
}

/// A canonical array index: "0" or digits without a leading zero, below 2^32 - 1.
fn array_index(k: &[u16]) -> Option<u32> {
    if k.is_empty() || k.len() > 10 {
        return None;
    }
    if k.len() > 1 && k[0] == u16::from(b'0') {
        return None;
    }
    let mut n: u64 = 0;
    for &u in k {
        if !(u16::from(b'0')..=u16::from(b'9')).contains(&u) {
            return None;
        }
        n = n * 10 + u64::from(u - u16::from(b'0'));
    }
    if n < 4_294_967_295 { u32::try_from(n).ok() } else { None }
}

/// `JSON.parse` refused the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseError;

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid JSON")
    }
}

impl std::error::Error for ParseError {}

/// `JSON.parse` of Rust text.
pub fn parse(text: &str) -> Result<JsValue, ParseError> {
    let units: Vec<u16> = text.encode_utf16().collect();
    parse_units(&units)
}

/// `JSON.parse` of UTF-8 bytes decoded the way `Buffer#toString('utf8')` does (bad bytes become U+FFFD).
pub fn parse_bytes(bytes: &[u8]) -> Result<JsValue, ParseError> {
    parse(&String::from_utf8_lossy(bytes))
}

/// `JSON.parse` of a UTF-16 string.
pub fn parse_units(units: &[u16]) -> Result<JsValue, ParseError> {
    let mut p = Parser { s: units, i: 0 };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i != units.len() {
        return Err(ParseError);
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a [u16],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u16> {
        self.s.get(self.i).copied()
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(0x20 | 0x09 | 0x0a | 0x0d)) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> Result<(), ParseError> {
        if self.peek() == Some(u16::from(c)) {
            self.i += 1;
            Ok(())
        } else {
            Err(ParseError)
        }
    }

    fn literal(&mut self, word: &str, v: JsValue) -> Result<JsValue, ParseError> {
        for b in word.bytes() {
            self.eat(b)?;
        }
        Ok(v)
    }

    fn value(&mut self, depth: usize) -> Result<JsValue, ParseError> {
        if depth > MAX_DEPTH {
            return Err(ParseError);
        }
        match self.peek().ok_or(ParseError)? {
            0x7b => self.object(depth),
            0x5b => self.array(depth),
            0x22 => Ok(JsValue::String(self.string()?)),
            0x74 => self.literal("true", JsValue::Bool(true)),
            0x66 => self.literal("false", JsValue::Bool(false)),
            0x6e => self.literal("null", JsValue::Null),
            0x2d | 0x30..=0x39 => self.number(),
            _ => Err(ParseError),
        }
    }

    fn object(&mut self, depth: usize) -> Result<JsValue, ParseError> {
        self.eat(b'{')?;
        let mut obj = JsObject::new();
        self.ws();
        if self.peek() == Some(0x7d) {
            self.i += 1;
            return Ok(JsValue::Object(obj));
        }
        loop {
            self.ws();
            if self.peek() != Some(0x22) {
                return Err(ParseError);
            }
            let key = self.string()?;
            self.ws();
            self.eat(b':')?;
            self.ws();
            let v = self.value(depth + 1)?;
            obj.insert(key, v);
            self.ws();
            match self.peek() {
                Some(0x2c) => self.i += 1,
                Some(0x7d) => {
                    self.i += 1;
                    return Ok(JsValue::Object(obj));
                }
                _ => return Err(ParseError),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<JsValue, ParseError> {
        self.eat(b'[')?;
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(0x5d) {
            self.i += 1;
            return Ok(JsValue::Array(items));
        }
        loop {
            self.ws();
            items.push(self.value(depth + 1)?);
            self.ws();
            match self.peek() {
                Some(0x2c) => self.i += 1,
                Some(0x5d) => {
                    self.i += 1;
                    return Ok(JsValue::Array(items));
                }
                _ => return Err(ParseError),
            }
        }
    }

    fn string(&mut self) -> Result<Vec<u16>, ParseError> {
        self.eat(b'"')?;
        let mut out = Vec::new();
        loop {
            let unit = self.peek().ok_or(ParseError)?;
            self.i += 1;
            match unit {
                0x22 => return Ok(out),
                0x5c => {
                    let e = self.peek().ok_or(ParseError)?;
                    self.i += 1;
                    match e {
                        0x22 => out.push(0x22),
                        0x5c => out.push(0x5c),
                        0x2f => out.push(0x2f),
                        0x62 => out.push(0x08),
                        0x66 => out.push(0x0c),
                        0x6e => out.push(0x0a),
                        0x72 => out.push(0x0d),
                        0x74 => out.push(0x09),
                        0x75 => {
                            let mut n: u16 = 0;
                            for _ in 0..4 {
                                let h = self.peek().ok_or(ParseError)?;
                                self.i += 1;
                                let d = char::from_u32(u32::from(h)).and_then(|c| c.to_digit(16)).ok_or(ParseError)?;
                                n = n * 16 + u16::try_from(d).map_err(|_| ParseError)?;
                            }
                            out.push(n);
                        }
                        _ => return Err(ParseError),
                    }
                }
                0..=0x1f => return Err(ParseError),
                _ => out.push(unit),
            }
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.i;
        while matches!(self.peek(), Some(0x30..=0x39)) {
            self.i += 1;
        }
        self.i - start
    }

    fn number(&mut self) -> Result<JsValue, ParseError> {
        let start = self.i;
        if self.peek() == Some(0x2d) {
            self.i += 1;
        }
        match self.peek() {
            Some(0x30) => self.i += 1,
            Some(0x31..=0x39) => {
                self.digits();
            }
            _ => return Err(ParseError),
        }
        if self.peek() == Some(0x2e) {
            self.i += 1;
            if self.digits() == 0 {
                return Err(ParseError);
            }
        }
        if matches!(self.peek(), Some(0x65 | 0x45)) {
            self.i += 1;
            if matches!(self.peek(), Some(0x2b | 0x2d)) {
                self.i += 1;
            }
            if self.digits() == 0 {
                return Err(ParseError);
            }
        }
        let lexeme: String = self.s[start..self.i].iter().filter_map(|&u| char::from_u32(u32::from(u))).collect();
        lexeme.parse::<f64>().map(JsValue::Number).map_err(|_| ParseError)
    }
}

/// `JSON.stringify(value)` for a value that came out of `JSON.parse` (or was built here).
pub fn stringify(v: &JsValue) -> String {
    let mut out = String::new();
    write_value(v, &mut out);
    out
}

fn write_value(v: &JsValue, out: &mut String) {
    match v {
        JsValue::Null => out.push_str("null"),
        JsValue::Bool(true) => out.push_str("true"),
        JsValue::Bool(false) => out.push_str("false"),
        JsValue::Number(n) => {
            if n.is_finite() {
                out.push_str(&number_to_string(*n));
            } else {
                out.push_str("null");
            }
        }
        JsValue::String(s) => write_string(s, out),
        JsValue::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(item, out);
            }
            out.push(']');
        }
        JsValue::Object(o) => {
            out.push('{');
            for (i, (k, val)) in o.ordered().into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(k, out);
                out.push(':');
                write_value(val, out);
            }
            out.push('}');
        }
    }
}

fn write_string(units: &[u16], out: &mut String) {
    use std::fmt::Write;
    out.push('"');
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        i += 1;
        match u {
            0x22 => out.push_str("\\\""),
            0x5c => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            0x0a => out.push_str("\\n"),
            0x0d => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            0..=0x1f | 0xdc00..=0xdfff => {
                let _ = write!(out, "\\u{u:04x}");
            }
            0xd800..=0xdbff => {
                if let Some(&lo) = units.get(i).filter(|lo| (0xdc00..=0xdfff).contains(*lo)) {
                    i += 1;
                    let cp = 0x1_0000 + ((u32::from(u) - 0xd800) << 10) + (u32::from(lo) - 0xdc00);
                    out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                } else {
                    let _ = write!(out, "\\u{u:04x}");
                }
            }
            _ => out.push(char::from_u32(u32::from(u)).unwrap_or('\u{fffd}')),
        }
    }
    out.push('"');
}

/// `String(number)`: shortest round-trip digits, `1e+21` style exponents, `-0` as `0`, `NaN`, `Infinity`.
pub fn number_to_string(n: f64) -> String {
    ryu_js::Buffer::new().format(n).to_owned()
}

/// `Number.isInteger`.
#[allow(clippy::float_cmp)]
pub fn is_integer(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0
}

/// `Number(value)` (JS `ToNumber`).
pub fn to_number(v: &JsValue) -> f64 {
    match v {
        JsValue::Null => 0.0,
        JsValue::Bool(b) => f64::from(u8::from(*b)),
        JsValue::Number(n) => *n,
        JsValue::String(s) => string_units_to_number(s),
        JsValue::Array(_) => string_units_to_number(&to_js_units(v)),
        JsValue::Object(_) => f64::NAN,
    }
}

/// `String(value)` as UTF-16 units.
pub fn to_js_units(v: &JsValue) -> Vec<u16> {
    match v {
        JsValue::Null => "null".encode_utf16().collect(),
        JsValue::Bool(true) => "true".encode_utf16().collect(),
        JsValue::Bool(false) => "false".encode_utf16().collect(),
        JsValue::Number(n) => number_to_string(*n).encode_utf16().collect(),
        JsValue::String(s) => s.clone(),
        JsValue::Array(items) => {
            let mut out = Vec::new();
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(u16::from(b','));
                }
                if !matches!(item, JsValue::Null) {
                    out.extend(to_js_units(item));
                }
            }
            out
        }
        JsValue::Object(_) => "[object Object]".encode_utf16().collect(),
    }
}

/// `String(value)`; lone surrogates become U+FFFD (use [`to_js_units`] to keep them).
pub fn to_js_string(v: &JsValue) -> String {
    String::from_utf16_lossy(&to_js_units(v))
}

fn is_js_space(u: u16) -> bool {
    matches!(
        u,
        0x09 | 0x0a | 0x0b | 0x0c | 0x0d | 0x20 | 0xa0 | 0x1680 | 0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0xfeff
    )
}

/// `Number(string)`.
pub fn string_to_number(s: &str) -> f64 {
    let units: Vec<u16> = s.encode_utf16().collect();
    string_units_to_number(&units)
}

fn string_units_to_number(units: &[u16]) -> f64 {
    let start = units.iter().position(|&u| !is_js_space(u)).unwrap_or(units.len());
    let end = units.iter().rposition(|&u| !is_js_space(u)).map_or(start, |p| p + 1);
    let trimmed = &units[start..end];
    if trimmed.is_empty() {
        return 0.0;
    }
    if trimmed.iter().any(|&u| u >= 0x80) {
        return f64::NAN;
    }
    let bytes: Vec<u8> = trimmed.iter().map(|&u| u as u8).collect();
    let Ok(s) = std::str::from_utf8(&bytes) else { return f64::NAN };
    if s.len() > 2 && s.as_bytes()[0] == b'0' {
        let radix = match s.as_bytes()[1] {
            b'x' | b'X' => Some(16),
            b'o' | b'O' => Some(8),
            b'b' | b'B' => Some(2),
            _ => None,
        };
        if let Some(radix) = radix {
            return radix_to_number(&s[2..], radix);
        }
    }
    match s {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    decimal_to_number(s)
}

fn radix_to_number(digits: &str, radix: u32) -> f64 {
    let mut acc: u128 = 0;
    let mut approx: f64 = 0.0;
    let mut overflow = false;
    for c in digits.chars() {
        let Some(d) = c.to_digit(radix) else { return f64::NAN };
        approx = approx * f64::from(radix) + f64::from(d);
        if !overflow {
            match acc.checked_mul(u128::from(radix)).and_then(|a| a.checked_add(u128::from(d))) {
                Some(n) => acc = n,
                None => overflow = true,
            }
        }
    }
    if overflow { approx } else { acc as f64 }
}

/// `StrDecimalLiteral`: `[+-]? (digits [. digits?]? | . digits) ([eE] [+-]? digits)?`.
fn decimal_to_number(s: &str) -> f64 {
    let b = s.as_bytes();
    let mut i = 0;
    let mut neg = false;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        neg = b[i] == b'-';
        i += 1;
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let int = &s[int_start..i];
    let mut frac = "";
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let f_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        frac = &s[f_start..i];
    }
    if int.is_empty() && frac.is_empty() {
        return f64::NAN;
    }
    let mut exp = "0";
    let mut exp_neg = false;
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            exp_neg = b[i] == b'-';
            i += 1;
        }
        let e_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if e_start == i {
            return f64::NAN;
        }
        exp = &s[e_start..i];
    }
    if i != b.len() {
        return f64::NAN;
    }
    let text = format!(
        "{}{}.{}e{}{}",
        if neg { "-" } else { "" },
        if int.is_empty() { "0" } else { int },
        if frac.is_empty() { "0" } else { frac },
        if exp_neg { "-" } else { "" },
        exp
    );
    text.parse::<f64>().unwrap_or(f64::NAN)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::float_cmp)]
    use super::*;

    fn rt(s: &str) -> String {
        stringify(&parse(s).unwrap())
    }

    #[test]
    fn numbers() {
        assert_eq!(rt("1.0"), "1");
        assert_eq!(rt("1.5e300"), "1.5e+300");
        assert_eq!(rt("-0"), "0");
        assert_eq!(rt("1e400"), "null");
        assert_eq!(rt("[1E2,0.1e-2,123456789012345678901234567890]"), "[100,0.001,1.2345678901234568e+29]");
        assert_eq!(rt("1e21"), "1e+21");
        assert_eq!(rt("1e-7"), "1e-7");
    }

    #[test]
    fn strings() {
        assert_eq!(rt(r#""\u0041\ud800\/\u2028""#), "\"A\\ud800/\u{2028}\"");
        assert_eq!(rt(r#""\ud83d\ude00""#), "\"\u{1f600}\"");
        assert_eq!(rt(r#""\u001f\u007f\b\f\n\r\t""#), "\"\\u001f\u{7f}\\b\\f\\n\\r\\t\"");
        assert_eq!(rt(r#""\udC00""#), "\"\\udc00\"");
    }

    #[test]
    fn object_order() {
        assert_eq!(
            rt(r#"{"b":1,"2":2,"a":3,"1":4,"01":5,"4294967295":6,"4294967294":7}"#),
            r#"{"1":4,"2":2,"4294967294":7,"b":1,"a":3,"01":5,"4294967295":6}"#
        );
        assert_eq!(rt(r#"{"a":1,"b":2,"a":3}"#), r#"{"a":3,"b":2}"#);
    }

    #[test]
    fn strict_errors() {
        for bad in [
            "", " ", "[1,]", "{\"a\":1,}", "01", "1.", ".5", "+1", "-", "1e", "'a'", "[1] x", "// c\n1", "\u{a0}1", "\"a\nb\"", "\"\\x\"", "\"\\u12\"", "nul", "[",
            "{\"a\" 1}", "{1:2}", "\u{feff}1", "\u{b}1",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        for good in [" \t\r\n[ ]\n", "-0.0e+0", "\"\u{2028}\"", "0", "{}"] {
            assert!(parse(good).is_ok(), "{good:?}");
        }
    }

    #[test]
    fn to_number_cases() {
        let n = string_to_number;
        assert_eq!(n(""), 0.0);
        assert_eq!(n("  \u{a0}\n"), 0.0);
        assert_eq!(n("0x1F"), 31.0);
        assert_eq!(n("0b101"), 5.0);
        assert_eq!(n("0o17"), 15.0);
        assert!(n("-0x1").is_nan());
        assert!(n("0x").is_nan());
        assert_eq!(n("-Infinity"), f64::NEG_INFINITY);
        assert_eq!(n("+Infinity"), f64::INFINITY);
        assert!(n("infinity").is_nan());
        assert_eq!(n("5."), 5.0);
        assert_eq!(n(".5e1"), 5.0);
        assert!(n(".").is_nan());
        assert!(n("1_0").is_nan());
        assert!(n("1e").is_nan());
        assert!(n("nan").is_nan());
        assert_eq!(n(" 12 "), 12.0);
        let arr = |s: &str| to_number(&parse(s).unwrap());
        assert_eq!(arr("[]"), 0.0);
        assert_eq!(arr("[7]"), 7.0);
        assert_eq!(arr("[null]"), 0.0);
        assert_eq!(arr("[[3]]"), 3.0);
        assert!(arr("[1,2]").is_nan());
        assert!(arr("{}").is_nan());
        assert_eq!(arr("true"), 1.0);
        assert_eq!(arr("null"), 0.0);
        assert!(is_integer(1e21));
        assert!(!is_integer(f64::INFINITY));
        assert!(!is_integer(1.5));
    }

    #[test]
    fn to_string_cases() {
        let s = |t: &str| to_js_string(&parse(t).unwrap());
        assert_eq!(s("[1,null,[2,3],\"a\",true]"), "1,,2,3,a,true");
        assert_eq!(s("{\"a\":1}"), "[object Object]");
        assert_eq!(s("null"), "null");
        assert_eq!(s("1e21"), "1e+21");
        assert_eq!(s("[]"), "");
    }

    /// Needs node on PATH: `cargo test -p radiance-flow-events --lib fuzz -- --ignored`.
    #[test]
    #[ignore = "needs node; run on ribs02"]
    fn fuzz_against_node() {
        use std::io::Write;
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let mut docs: Vec<String> = Vec::new();
        for _ in 0..4000 {
            let mut d = String::new();
            gen_value(&mut rng, 0, &mut d);
            if rng.below(4) == 0 {
                mutate(&mut rng, &mut d);
            }
            docs.push(d);
        }
        let mut nums: Vec<String> = Vec::new();
        for _ in 0..2000 {
            nums.push(gen_numstr(&mut rng));
        }
        let dir = std::env::temp_dir().join(format!("flow-js-fuzz-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("in.json");
        let list = |v: &[String]| format!("[{}]", v.iter().map(|d| serde_json::to_string(d).unwrap()).collect::<Vec<_>>().join(","));
        std::fs::File::create(&input).unwrap().write_all(format!("{{\"docs\":{},\"nums\":{}}}", list(&docs), list(&nums)).as_bytes()).unwrap();
        let script = r"
const fs = require('fs');
const { docs, nums } = JSON.parse(fs.readFileSync(process.argv[1], 'utf8'));
const a = docs.map((x) => { try { return [1, JSON.stringify(JSON.parse(x))]; } catch { return [0, '']; } });
const b = nums.map((x) => String(Number(x)));
process.stdout.write(JSON.stringify({ a, b }));
";
        let out = std::process::Command::new("node").arg("-e").arg(script).arg(&input).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let res = parse_bytes(&out.stdout).unwrap();
        let JsValue::Array(a) = res.get("a").unwrap() else { panic!() };
        let JsValue::Array(b) = res.get("b").unwrap() else { panic!() };
        assert_eq!(a.len(), docs.len());
        let mut bad = Vec::new();
        for (doc, exp) in docs.iter().zip(a) {
            let JsValue::Array(pair) = exp else { panic!() };
            let ok = to_number(&pair[0]) == 1.0;
            let want = if ok { text_of(&pair[1]) } else { None };
            let got = parse(doc).ok().map(|v| stringify(&v));
            if ok != got.is_some() || (ok && want != got) {
                bad.push(format!("doc {doc:?}\n  node {want:?}\n  ours {got:?}"));
            }
        }
        for (s, exp) in nums.iter().zip(b) {
            let want = text_of(exp).unwrap();
            let got = number_to_string(string_to_number(s));
            if want != got {
                bad.push(format!("Number({s:?}) node {want} ours {got}"));
            }
        }
        std::fs::remove_dir_all(&dir).ok();
        assert!(bad.is_empty(), "{} mismatches, first:\n{}", bad.len(), bad.iter().take(5).cloned().collect::<Vec<_>>().join("\n"));
    }

    fn text_of(v: &JsValue) -> Option<String> {
        match v {
            JsValue::String(s) => Some(String::from_utf16_lossy(s)),
            _ => None,
        }
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
        fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
            xs[self.below(xs.len() as u64) as usize]
        }
    }

    fn gen_ws(r: &mut Rng, out: &mut String) {
        if r.below(3) == 0 {
            out.push_str(r.pick(&[" ", "\t", "\n", "\r", "  ", " \n "]));
        }
    }

    fn gen_numtext(r: &mut Rng) -> String {
        let int = r.pick(&["0", "1", "7", "10", "123", "9007199254740993", "123456789012345678901234567890", "4294967295"]);
        let mut s = String::new();
        if r.below(4) == 0 {
            s.push('-');
        }
        s.push_str(int);
        if r.below(3) == 0 {
            s.push('.');
            s.push_str(r.pick(&["0", "5", "25", "000", "1000000000000000000001", "3333333333333333"]));
        }
        if r.below(4) == 0 {
            s.push_str(r.pick(&["e", "E", "e+", "e-", "E+"]));
            s.push_str(r.pick(&["0", "1", "5", "21", "22", "300", "400", "308", "324", "7", "6"]));
        }
        s
    }

    fn gen_numstr(r: &mut Rng) -> String {
        let pad = |r: &mut Rng| r.pick(&["", "", " ", "\n\t", "\u{a0}", "\u{feff}", "\u{2028}", "\u{3000}", "\u{b}"]).to_owned();
        let core = match r.below(10) {
            0 => r
                .pick(&[
                    "", "0x1f", "0X1F", "0b11", "0o7", "0b2", "-0x1", "0x", "Infinity", "-Infinity", "+Infinity", "infinity", "NaN", "1_0", ".", "-.5", "+.5e1", "5.", "1e", "e5",
                    "0x1fffffffffffff1",
                ])
                .to_owned(),
            1 => format!("{}{}", r.pick(&["+", "-", ""]), r.pick(&["Infinity", "infinity", "inf", "nan", "0x10", "0b1"])),
            _ => {
                let mut t = gen_numtext(r);
                if r.below(5) == 0 {
                    t = t.replacen("0.", ".", 1);
                }
                if r.below(8) == 0 {
                    t.push('.');
                }
                if r.below(10) == 0 {
                    t.push('x');
                }
                t
            }
        };
        format!("{}{}{}", pad(r), core, pad(r))
    }

    fn gen_string(r: &mut Rng, out: &mut String) {
        out.push('"');
        for _ in 0..r.below(8) {
            out.push_str(r.pick(&[
                "a", "Z", " ", "é", "\u{2028}", "\u{1f600}", "\u{7f}", "\\u0041", "\\ud800", "\\udc00", "\\ud83d\\ude00", "\\ud83d", "\\n", "\\t", "\\\"", "\\\\", "\\/", "\\b", "\\f",
                "\\r", "\\u001f", "\\u0000", "\\uD83D\\uDE00", "\\u00e9", "\\uFFFF", "\u{feff}", "\u{ffff}", "<",
            ]));
        }
        out.push('"');
    }

    fn gen_key(r: &mut Rng, out: &mut String) {
        if r.below(2) == 0 {
            out.push('"');
            out.push_str(r.pick(&[
                "0", "1", "2", "10", "9", "01", "-1", "4294967294", "4294967295", "4294967296", "a", "b", "id", "__proto__", "1.5", "", "a b", "00", "123456789012",
            ]));
            out.push('"');
        } else {
            gen_string(r, out);
        }
    }

    fn gen_value(r: &mut Rng, depth: usize, out: &mut String) {
        let k = if depth > 4 { r.below(5) } else { r.below(8) };
        match k {
            0 => out.push_str("null"),
            1 => out.push_str(r.pick(&["true", "false"])),
            2 | 3 => out.push_str(&gen_numtext(r)),
            4 => gen_string(r, out),
            5 | 6 => {
                out.push('{');
                for i in 0..r.below(6) {
                    if i > 0 {
                        out.push(',');
                    }
                    gen_ws(r, out);
                    gen_key(r, out);
                    gen_ws(r, out);
                    out.push(':');
                    gen_ws(r, out);
                    gen_value(r, depth + 1, out);
                    gen_ws(r, out);
                }
                out.push('}');
            }
            _ => {
                out.push('[');
                for i in 0..r.below(5) {
                    if i > 0 {
                        out.push(',');
                    }
                    gen_ws(r, out);
                    gen_value(r, depth + 1, out);
                    gen_ws(r, out);
                }
                out.push(']');
            }
        }
    }

    fn mutate(r: &mut Rng, d: &mut String) {
        let mut v: Vec<char> = d.chars().collect();
        if v.is_empty() {
            d.push_str(r.pick(&[",", "}", "]", "'"]));
            return;
        }
        let at = r.below(v.len() as u64) as usize;
        match r.below(3) {
            0 => {
                v.remove(at);
            }
            1 => v.insert(at, r.pick(&[",", ":", "}", "]", "{", "[", "\"", "\\", "0", "-", ".", "e", " ", "\u{a0}", "/", "\n", "\u{0}"]).chars().next().unwrap_or(' ')),
            _ => v.truncate(at),
        }
        *d = v.into_iter().collect();
    }
}
