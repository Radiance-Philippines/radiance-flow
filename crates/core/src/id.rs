//! Record ids are ULIDs (owner, 2026-11-16: "ULIDs for both"): 48 bits of unix milliseconds and 80 random bits, so ids
//! sort by creation time and `SQLite`'s primary-key B-tree only ever appends. Stored as 16-byte BLOBs, shown as the
//! 26-character Crockford base32 text. Ids made in the same millisecond by one generator keep rising (the random part
//! is incremented), so the order of a burst is kept too.
use std::fmt;

use parking_lot::Mutex;
use ring::rand::{SecureRandom, SystemRandom};

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Id(pub u128);

impl Id {
    pub const NIL: Id = Id(0);

    pub fn from_parts(ms: u64, random: u128) -> Self {
        Id((u128::from(ms & 0xFFFF_FFFF_FFFF) << 80) | (random & ((1u128 << 80) - 1)))
    }

    /// The millisecond the id was made at.
    pub fn ms(self) -> i64 {
        (self.0 >> 80) as i64
    }

    pub fn to_bytes(self) -> [u8; 16] {
        self.0.to_be_bytes()
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let a: [u8; 16] = b.try_into().ok()?;
        Some(Id(u128::from_be_bytes(a)))
    }

    pub fn is_nil(self) -> bool {
        self.0 == 0
    }

    /// Parses the 26-character text (case-insensitive; I and L read as 1, O as 0, as Crockford allows).
    pub fn parse(s: &str) -> Option<Self> {
        let b = s.as_bytes();
        if b.len() != 26 || b[0] > b'7' {
            return None;
        }
        let mut v: u128 = 0;
        for &c in b {
            let d = match c.to_ascii_uppercase() {
                c @ b'0'..=b'9' => c - b'0',
                b'O' => 0,
                b'I' | b'L' => 1,
                c => {
                    let i = ALPHABET.iter().position(|&a| a == c)?;
                    i as u8
                }
            };
            v = (v << 5) | u128::from(d);
        }
        Some(Id(v))
    }

    /// The smallest id of a millisecond: a cursor for "everything from this time on".
    pub fn floor_of_ms(ms: i64) -> Self {
        Id::from_parts(ms.max(0) as u64, 0)
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = [0u8; 26];
        let mut v = self.0;
        for slot in out.iter_mut().rev() {
            *slot = ALPHABET[(v & 31) as usize];
            v >>= 5;
        }
        // ASCII by construction
        f.write_str(std::str::from_utf8(&out).map_err(|_| fmt::Error)?)
    }
}

impl fmt::Debug for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Id({self})")
    }
}

/// Makes ids that rise strictly, even within one millisecond or when the clock steps back.
pub struct IdGen {
    rng: SystemRandom,
    last: Mutex<Id>,
}

impl Default for IdGen {
    fn default() -> Self {
        Self::new()
    }
}

impl IdGen {
    pub fn new() -> Self {
        IdGen { rng: SystemRandom::new(), last: Mutex::new(Id::NIL) }
    }

    pub fn next(&self, now_ms: i64) -> Id {
        let mut r = [0u8; 16];
        // ring's system random only fails when the OS has no entropy source at all
        let _ = self.rng.fill(&mut r);
        let random = u128::from_be_bytes(r);
        let mut last = self.last.lock();
        let fresh = Id::from_parts(now_ms.max(0) as u64, random);
        let id = if fresh > *last { fresh } else { Id(last.0.wrapping_add(1)) };
        *last = id;
        id
    }

    /// An id whose time part is a given minute (metrics rows), still unique.
    pub fn at(&self, ms: i64) -> Id {
        let mut r = [0u8; 16];
        let _ = self.rng.fill(&mut r);
        Id::from_parts(ms.max(0) as u64, u128::from_be_bytes(r))
    }

    /// 32 random bytes as hex: tokens, lease secrets, hook secrets.
    pub fn secret_hex(&self, bytes: usize) -> String {
        let mut b = vec![0u8; bytes];
        let _ = self.rng.fill(&mut b);
        hex::encode(b)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trip_and_order() {
        let g = IdGen::new();
        let a = g.next(1_700_000_000_000);
        let b = g.next(1_700_000_000_000);
        let c = g.next(1_699_999_999_000); // clock stepped back
        assert!(a < b && b < c);
        for id in [a, b, c, Id(u128::MAX >> 2), Id(0)] {
            let s = id.to_string();
            assert_eq!(s.len(), 26);
            assert_eq!(Id::parse(&s).unwrap(), id);
            assert_eq!(Id::parse(&s.to_lowercase()).unwrap(), id);
            assert_eq!(Id::from_bytes(&id.to_bytes()).unwrap(), id);
        }
        assert_eq!(a.ms(), 1_700_000_000_000);
        assert!(a.to_string() < b.to_string());
        assert!(Id::parse("8ZZZZZZZZZZZZZZZZZZZZZZZZZ").is_none());
        assert!(Id::parse("short").is_none());
    }

    #[test]
    fn known_vector() {
        // the spec: ulid(1469918176385) = 01ARYZ6S41TSV4RRFFQ69G5FAV
        let id = Id::parse("01ARYZ6S41TSV4RRFFQ69G5FAV").unwrap();
        assert_eq!(id.ms(), 1_469_918_176_385);
        assert_eq!(id.to_string(), "01ARYZ6S41TSV4RRFFQ69G5FAV");
    }
}
