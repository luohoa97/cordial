//! The small corner of DER this crate needs, and nothing more.
//!
//! Only single-byte tags, definite lengths and the types an X.509 certificate
//! and a CMS `SignedData` use. A reader that fails on anything else is the
//! point: a signature check that accepts a creative encoding is a signature
//! check with a hole in it.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bad(pub &'static str);

/// One element: its tag, its content, and its whole encoding (header included).
#[derive(Debug, Clone, Copy)]
pub struct Tlv<'a> {
    pub tag: u8,
    pub content: &'a [u8],
    pub full: &'a [u8],
}

pub const SEQUENCE: u8 = 0x30;
pub const SET: u8 = 0x31;
pub const INTEGER: u8 = 0x02;
pub const BIT_STRING: u8 = 0x03;
pub const OCTET_STRING: u8 = 0x04;
pub const OID: u8 = 0x06;
pub const UTC_TIME: u8 = 0x17;
pub const GENERALIZED_TIME: u8 = 0x18;
pub const CONTEXT_0: u8 = 0xa0;
pub const CONTEXT_3: u8 = 0xa3;

pub struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Reader { rest: b }
    }

    pub fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    pub fn peek_tag(&self) -> Option<u8> {
        self.rest.first().copied()
    }

    pub fn next(&mut self) -> Result<Tlv<'a>, Bad> {
        let b = self.rest;
        let (&tag, b2) = b.split_first().ok_or(Bad("empty"))?;
        if tag & 0x1f == 0x1f {
            return Err(Bad("multi-byte tag"));
        }
        let (&first, b3) = b2.split_first().ok_or(Bad("no length"))?;
        // Apple's CMS wrappers use BER's indefinite length, terminated by 00 00.
        // Accepted only on constructed elements, and only for the outer
        // wrappers in practice: everything whose bytes are signed (the
        // attributes, the certificates) must be definite-length DER or its
        // signature fails to verify against what was read.
        if first == 0x80 {
            if tag & 0x20 == 0 {
                return Err(Bad("indefinite length on a primitive"));
            }
            let mut inner = Reader::new(b3);
            let mut used = 0;
            loop {
                match inner.rest.get(..2) {
                    Some([0, 0]) => break,
                    Some(_) => used += inner.next()?.full.len(),
                    None => return Err(Bad("indefinite element is never closed")),
                }
            }
            let end = 2 + used + 2;
            let full = b.get(..end).ok_or(Bad("element overruns its parent"))?;
            self.rest = &b[end..];
            return Ok(Tlv { tag, content: &full[2..2 + used], full });
        }
        let (len, hdr): (usize, usize) = match first {
            0..=0x7f => (first as usize, 2),
            0x81 => (*b3.first().ok_or(Bad("short length"))? as usize, 3),
            0x82 => {
                let two = b3.get(..2).ok_or(Bad("short length"))?;
                (u16::from_be_bytes([two[0], two[1]]) as usize, 4)
            }
            0x83 => {
                let three = b3.get(..3).ok_or(Bad("short length"))?;
                (((three[0] as usize) << 16) | ((three[1] as usize) << 8) | three[2] as usize, 5)
            }
            _ => return Err(Bad("unsupported length form")),
        };
        // Long form is only for lengths the short form cannot hold.
        if hdr == 3 && len < 0x80 {
            return Err(Bad("non-minimal length"));
        }
        let end = hdr.checked_add(len).ok_or(Bad("length overflow"))?;
        let full = b.get(..end).ok_or(Bad("element overruns its parent"))?;
        self.rest = &b[end..];
        Ok(Tlv { tag, content: &full[hdr..], full })
    }

    pub fn expect(&mut self, tag: u8) -> Result<Tlv<'a>, Bad> {
        let t = self.next()?;
        match t.tag == tag {
            true => Ok(t),
            false => Err(Bad("unexpected tag")),
        }
    }

    /// The next element only if it has `tag`.
    pub fn optional(&mut self, tag: u8) -> Result<Option<Tlv<'a>>, Bad> {
        match self.peek_tag() == Some(tag) {
            true => self.next().map(Some),
            false => Ok(None),
        }
    }
}

/// `YYYYMMDDHHMMSS` as a number, from UTCTime or GeneralizedTime, which compare
/// correctly as integers.
pub fn time(t: Tlv<'_>) -> Result<u64, Bad> {
    let s = std::str::from_utf8(t.content).map_err(|_| Bad("time"))?;
    let digits = s.strip_suffix('Z').ok_or(Bad("time is not UTC"))?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Bad("time digits"));
    }
    match (t.tag, digits.len()) {
        (UTC_TIME, 12) => {
            let yy: u64 = digits[..2].parse().map_err(|_| Bad("time"))?;
            let century = if yy >= 50 { 1900 } else { 2000 };
            Ok((century + yy) * 10_000_000_000 + digits[2..].parse::<u64>().map_err(|_| Bad("time"))?)
        }
        (GENERALIZED_TIME, 14) => digits.parse().map_err(|_| Bad("time")),
        _ => Err(Bad("time shape")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_elements_read_back_and_overruns_are_errors() {
        let der = [0x30, 0x06, 0x02, 0x01, 0x05, 0x04, 0x01, 0xaa];
        let mut r = Reader::new(&der);
        let seq = r.expect(SEQUENCE).unwrap();
        let mut inner = Reader::new(seq.content);
        assert_eq!(inner.expect(INTEGER).unwrap().content, &[5]);
        assert_eq!(inner.expect(OCTET_STRING).unwrap().content, &[0xaa]);
        assert!(inner.is_empty() && r.is_empty());
        assert!(Reader::new(&[0x30, 0x05, 0x02]).next().is_err());
    }

    #[test]
    fn forms_that_would_let_an_attacker_choose_the_reading_are_refused() {
        assert_eq!(Reader::new(&[0x30, 0x81, 0x01, 0x00]).next().unwrap_err(), Bad("non-minimal length"));
        assert!(Reader::new(&[0x1f, 0x01, 0x00]).next().is_err());
        assert!(Reader::new(&[0x30, 0x80]).next().is_err());
    }

    #[test]
    fn utc_and_generalized_times_compare_as_numbers() {
        let utc = |s: &str| time(Tlv { tag: UTC_TIME, content: s.as_bytes(), full: &[] }).unwrap();
        assert_eq!(utc("261213214711Z"), 20_261_213_214_711);
        assert!(utc("490101000000Z") > utc("261213214711Z"));
        assert!(utc("500101000000Z") < utc("261213214711Z"), "1950 sorts before 2026");
        assert!(time(Tlv { tag: UTC_TIME, content: b"2612132147Z", full: &[] }).is_err());
    }
}

#[cfg(test)]
mod indefinite {
    use super::*;

    #[test]
    fn an_indefinite_wrapper_reads_to_its_terminator() {
        let der = [0x30, 0x80, 0x02, 0x01, 0x05, 0x00, 0x00, 0x04, 0x01, 0xaa];
        let mut r = Reader::new(&der);
        let t = r.expect(SEQUENCE).unwrap();
        assert_eq!(t.content, [0x02, 0x01, 0x05]);
        assert_eq!(r.expect(OCTET_STRING).unwrap().content, [0xaa]);
    }

    #[test]
    fn indefinite_length_is_refused_on_primitives_and_when_unterminated() {
        assert!(Reader::new(&[0x04, 0x80, 0x00, 0x00]).next().is_err());
        assert!(Reader::new(&[0x30, 0x80, 0x02, 0x01, 0x05]).next().is_err());
    }
}
