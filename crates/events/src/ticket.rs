//! Tickets and push signatures, with the Node live hub's exact checks.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::hmac;

use crate::js::{self, JsValue};

const MAX_TICKET_UNITS: usize = 512;
const PUSH_SKEW_S: f64 = 120.0;

fn hmac_tag(secret: &[u8], parts: &[&[u8]]) -> hmac::Tag {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
    let mut ctx = hmac::Context::with_key(&key);
    for p in parts {
        ctx.update(p);
    }
    ctx.sign()
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Node's `Buffer.from(s, 'base64')`: both alphabets, stops at '=', skips anything else.
fn node_base64_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0;
    for c in s.chars() {
        let v = match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            'a'..='z' => c as u32 - 'a' as u32 + 26,
            '0'..='9' => c as u32 - '0' as u32 + 52,
            '+' | '-' => 62,
            '/' | '_' => 63,
            '=' => break,
            _ => continue,
        };
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// The signature, the decoding and the JSON of `<body>.<sig>`, as in `verifyTicket` (not yet the fields).
fn open(ticket: &str, secret: &[u8]) -> Option<JsValue> {
    if ticket.encode_utf16().count() > MAX_TICKET_UNITS {
        return None;
    }
    let dot = ticket.find('.')?;
    let body = &ticket[..dot];
    let rest = &ticket[dot + 1..];
    let sig = rest.split_once('.').map_or(rest, |(s, _)| s);
    let want = URL_SAFE_NO_PAD.encode(hmac_tag(secret, &[body.as_bytes()]).as_ref());
    if !same(sig.as_bytes(), want.as_bytes()) {
        return None;
    }
    js::parse_bytes(&node_base64_decode(body)).ok()
}

/// A POS ticket `<b64url JSON {s, p, e}>.<b64url HMAC-SHA256>`: `(shop, person)` when the signature and expiry
/// hold. `person` is the JS string of the number `p`.
pub fn verify_pos_ticket(ticket: &str, secret: impl AsRef<[u8]>, now_s: f64) -> Option<(String, String)> {
    let data = open(ticket, secret.as_ref())?;
    let JsValue::String(s) = data.get("s")? else { return None };
    if !valid_slug(s) {
        return None;
    }
    let JsValue::Number(p) = data.get("p")? else { return None };
    if !js::is_integer(*p) || *p <= 0.0 {
        return None;
    }
    let JsValue::Number(e) = data.get("e")? else { return None };
    if !e.is_finite() || *e < now_s {
        return None;
    }
    Some((String::from_utf16_lossy(s), js::number_to_string(*p)))
}

/// Another app's ticket in the same envelope: the signed JSON object when the signature holds and `e` (finite) has
/// not passed.
pub fn verify_ticket_json(ticket: &str, secret: impl AsRef<[u8]>, now_s: f64) -> Option<JsValue> {
    let data = open(ticket, secret.as_ref())?;
    let JsValue::Number(e) = data.get("e")? else { return None };
    if !e.is_finite() || *e < now_s {
        return None;
    }
    Some(data)
}

/// `^[a-z0-9_-]{1,64}$`
pub fn valid_slug(units: &[u16]) -> bool {
    (1..=64).contains(&units.len()) && units.iter().all(|&u| matches!(u, 0x30..=0x39 | 0x61..=0x7a | 0x5f | 0x2d))
}

/// A push's signature: hex HMAC-SHA256 of `"<time>." + body`, `Number(time)` finite and within 120 s of `now_s`.
pub fn verify_push(time_header: &str, sig_header: &str, body: &[u8], secret: impl AsRef<[u8]>, now_s: f64) -> bool {
    let t = js::string_to_number(time_header);
    if !t.is_finite() || (now_s - t).abs() > PUSH_SKEW_S {
        return false;
    }
    let want = hex::encode(hmac_tag(secret.as_ref(), &[time_header.as_bytes(), b".", body]).as_ref());
    same(sig_header.as_bytes(), want.as_bytes())
}

/// Sign a push (for senders and tests): hex HMAC-SHA256 of `"<time>." + body`.
pub fn sign_push(time_header: &str, body: &[u8], secret: impl AsRef<[u8]>) -> String {
    hex::encode(hmac_tag(secret.as_ref(), &[time_header.as_bytes(), b".", body]).as_ref())
}

/// Make a POS ticket from its JSON body (for senders and tests).
pub fn sign_ticket(body_json: &str, secret: impl AsRef<[u8]>) -> String {
    let body = URL_SAFE_NO_PAD.encode(body_json.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(hmac_tag(secret.as_ref(), &[body.as_bytes()]).as_ref());
    format!("{body}.{sig}")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    fn t(json: &str) -> String {
        sign_ticket(json, SECRET)
    }

    #[test]
    fn good_ticket() {
        let k = t(r#"{"s":"shop-1_a","p":5,"e":2000}"#);
        assert_eq!(verify_pos_ticket(&k, SECRET, 1000.0), Some(("shop-1_a".into(), "5".into())));
        assert_eq!(verify_pos_ticket(&k, SECRET, 2000.0).map(|x| x.1), Some("5".into()));
        assert_eq!(verify_pos_ticket(&k, SECRET, 2000.5), None);
        assert_eq!(verify_pos_ticket(&k, "another-secret-another-secret-xxxx", 1000.0), None);
    }

    #[test]
    fn field_rules() {
        let ok = |j: &str| verify_pos_ticket(&t(j), SECRET, 10.0).is_some();
        assert!(ok(r#"{"s":"a","p":1,"e":10}"#));
        assert!(ok(r#"{"s":"a","p":1e3,"e":1e9}"#));
        assert!(!ok(r#"{"s":"a","p":"5","e":99}"#));
        assert!(!ok(r#"{"s":"a","p":0,"e":99}"#));
        assert!(!ok(r#"{"s":"a","p":-1,"e":99}"#));
        assert!(!ok(r#"{"s":"a","p":1.5,"e":99}"#));
        assert!(!ok(r#"{"s":"A","p":1,"e":99}"#));
        assert!(!ok(r#"{"s":"","p":1,"e":99}"#));
        assert!(!ok(r#"{"s":"a.b","p":1,"e":99}"#));
        assert!(!ok(&format!(r#"{{"s":"{}","p":1,"e":99}}"#, "a".repeat(65))));
        assert!(ok(&format!(r#"{{"s":"{}","p":1,"e":99}}"#, "a".repeat(64))));
        assert!(!ok(r#"{"s":"a","p":1}"#));
        assert!(!ok(r#"{"s":"a","p":1,"e":1e400}"#));
        assert!(!ok(r#"{"s":"a","p":1,"e":"99"}"#));
        assert!(!ok(r#"{"s":"a","p":1,"e":null}"#));
        assert!(!ok("[1]"));
        assert!(!ok("null"));
        assert!(!ok("not json"));
        // 1e30 is an integer > 0; the person string is JS's
        assert_eq!(verify_pos_ticket(&t(r#"{"s":"a","p":1e21,"e":99}"#), SECRET, 10.0).unwrap().1, "1e+21");
    }

    #[test]
    fn envelope_rules() {
        let k = t(r#"{"s":"a","p":1,"e":99}"#);
        let (body, sig) = k.split_once('.').unwrap();
        assert!(verify_pos_ticket(&format!("{body}.{sig}.extra"), SECRET, 10.0).is_some());
        assert!(verify_pos_ticket(&format!("{body}.{sig}x"), SECRET, 10.0).is_none());
        assert!(verify_pos_ticket(&format!("{body}.{}", &sig[1..]), SECRET, 10.0).is_none());
        assert!(verify_pos_ticket(body, SECRET, 10.0).is_none());
        assert!(verify_pos_ticket("", SECRET, 10.0).is_none());
        let long = t(&format!(r#"{{"s":"a","p":1,"e":99,"pad":"{}"}}"#, "x".repeat(400)));
        assert!(long.len() > 512 && verify_pos_ticket(&long, SECRET, 10.0).is_none());
    }

    #[test]
    fn json_tickets() {
        let k = t(r#"{"x":[1],"e":50}"#);
        assert_eq!(js::stringify(&verify_ticket_json(&k, SECRET, 10.0).unwrap()), r#"{"x":[1],"e":50}"#);
        assert!(verify_ticket_json(&k, SECRET, 51.0).is_none());
        assert!(verify_ticket_json(&t(r#"{"x":1}"#), SECRET, 10.0).is_none());
    }

    #[test]
    fn push_signature() {
        let body = br#"{"shops":{}}"#;
        let time = "1000.5";
        let sig = sign_push(time, body, SECRET);
        assert!(verify_push(time, &sig, body, SECRET, 1000.0));
        assert!(verify_push(time, &sig, body, SECRET, 1120.5));
        assert!(!verify_push(time, &sig, body, SECRET, 1121.0));
        assert!(!verify_push(time, &sig, body, SECRET, 879.0));
        assert!(!verify_push(time, &sig, b"{}", SECRET, 1000.0));
        assert!(!verify_push(time, &sig.to_uppercase(), body, SECRET, 1000.0));
        assert!(!verify_push(time, "", body, SECRET, 1000.0));
        assert!(!verify_push("abc", &sign_push("abc", body, SECRET), body, SECRET, 1000.0));
        assert!(!verify_push("Infinity", &sign_push("Infinity", body, SECRET), body, SECRET, 1000.0));
        // the raw header text is signed, so a padded time still works when it is signed that way
        let padded = " 1000 ";
        assert!(verify_push(padded, &sign_push(padded, body, SECRET), body, SECRET, 1000.0));
        assert!(verify_push("0x3e8", &sign_push("0x3e8", body, SECRET), body, SECRET, 1000.0));
    }
}
