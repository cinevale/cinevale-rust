//! The canonical binary encoding of everything signed or sent between room members: one value has exactly one
//! encoding, so signed bytes are the same on every member, and decoding refuses anything else.
//!
//! Integers are fixed width and big-endian, `bool` is `0x00`/`0x01`, `Option<T>` is `0x00` or `0x01` + `T`, enums are a
//! `u8` tag (unknown tags refused), fixed arrays are raw, lists are a `u16` count then the items and strings a `u16`
//! byte length then UTF-8, each with a maximum the field states. No floats. Trailing bytes are refused.

use thiserror::Error;

/// Why bytes didn't decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum DecodeError {
    /// The input ended inside a value.
    #[error("truncated")]
    Truncated,
    /// An `Option` or enum tag that means nothing.
    #[error("bad tag {0}")]
    Tag(u8),
    /// A list or string longer than its field allows.
    #[error("too long")]
    TooLong,
    /// A string that isn't UTF-8.
    #[error("not UTF-8")]
    Utf8,
    /// Bytes left after the value.
    #[error("trailing bytes")]
    Trailing,
    /// A value outside its type's range (a `bool` other than 0 or 1).
    #[error("bad value")]
    Value,
    /// A first message from another protocol version: a later version says "this room needs a newer Cinevale".
    #[error("protocol version {0}")]
    Version(u16),
}

/// Appends values' encodings.
#[derive(Debug, Default)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    /// An empty writer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends bytes as they are (fixed-size fields).
    pub fn bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Appends a string of at most `max` bytes. A longer one is a bug in the caller (values are checked when they're
    /// made): it's cut at the last character boundary within `max`, so the bytes still decode as what was signed.
    pub fn str(&mut self, s: &str, max: u16) {
        debug_assert!(s.len() <= usize::from(max), "string over its field's maximum");
        let mut end = s.len().min(usize::from(max));
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        let s = s.get(..end).unwrap_or_default();
        // end <= max <= u16::MAX, so the conversion never falls back.
        u16::try_from(end).unwrap_or(max).encode(self);
        self.bytes(s.as_bytes());
    }

    /// Appends a list of at most `max` items. Extra items are a bug in the caller and are left out (see [`Self::str`]).
    pub fn list<T: Encode>(&mut self, items: &[T], max: u16) {
        debug_assert!(items.len() <= usize::from(max), "list over its field's maximum");
        let items = items.get(..items.len().min(usize::from(max))).unwrap_or_default();
        u16::try_from(items.len()).unwrap_or(max).encode(self);
        for item in items {
            item.encode(self);
        }
    }

    /// The bytes written.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

/// Reads values from bytes, refusing anything that isn't the canonical encoding.
#[derive(Debug)]
pub struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    /// A reader over `bytes`.
    #[must_use]
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { rest: bytes }
    }

    /// The next `n` bytes.
    ///
    /// # Errors
    /// [`DecodeError::Truncated`] if fewer are left.
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let (head, rest) = self.rest.split_at_checked(n).ok_or(DecodeError::Truncated)?;
        self.rest = rest;
        Ok(head)
    }

    /// The next `N` bytes as an array.
    ///
    /// # Errors
    /// [`DecodeError::Truncated`] if fewer are left.
    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let (head, rest) = self.rest.split_first_chunk::<N>().ok_or(DecodeError::Truncated)?;
        self.rest = rest;
        Ok(*head)
    }

    /// A string of at most `max` bytes.
    ///
    /// # Errors
    /// [`DecodeError::TooLong`], [`DecodeError::Truncated`] or [`DecodeError::Utf8`].
    pub fn str(&mut self, max: u16) -> Result<String, DecodeError> {
        let len = u16::decode(self)?;
        if len > max {
            return Err(DecodeError::TooLong);
        }
        let bytes = self.take(usize::from(len))?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| DecodeError::Utf8)
    }

    /// A list of at most `max` items, the count checked before anything is allocated.
    ///
    /// # Errors
    /// [`DecodeError::TooLong`], or the first item's error.
    pub fn list<T: Decode>(&mut self, max: u16) -> Result<Vec<T>, DecodeError> {
        let count = u16::decode(self)?;
        if count > max {
            return Err(DecodeError::TooLong);
        }
        let mut items = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            items.push(T::decode(self)?);
        }
        Ok(items)
    }

    /// Ends reading.
    ///
    /// # Errors
    /// [`DecodeError::Trailing`] if bytes are left.
    pub fn finish(self) -> Result<(), DecodeError> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::Trailing)
        }
    }
}

/// A value with a canonical encoding.
pub trait Encode {
    /// Appends the encoding.
    fn encode(&self, w: &mut Writer);
}

/// A value read back from its canonical encoding.
pub trait Decode: Sized {
    /// Reads one value.
    ///
    /// # Errors
    /// Whatever made the bytes not a canonical encoding of `Self`.
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError>;
}

/// The encoding of `v`.
#[must_use]
pub fn to_bytes<T: Encode>(v: &T) -> Vec<u8> {
    let mut w = Writer::new();
    v.encode(&mut w);
    w.into_bytes()
}

/// The value `bytes` encodes, using all of them.
///
/// # Errors
/// Whatever made the bytes not a canonical encoding of `T`, including [`DecodeError::Trailing`].
pub fn from_bytes<T: Decode>(bytes: &[u8]) -> Result<T, DecodeError> {
    let mut r = Reader::new(bytes);
    let v = T::decode(&mut r)?;
    r.finish()?;
    Ok(v)
}

macro_rules! int {
    ($($t:ty),*) => {$(
        impl Encode for $t {
            fn encode(&self, w: &mut Writer) {
                w.bytes(&self.to_be_bytes());
            }
        }
        impl Decode for $t {
            fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
                r.array().map(<$t>::from_be_bytes)
            }
        }
    )*};
}
int!(u8, u16, u32, u64, i64);

impl Encode for bool {
    fn encode(&self, w: &mut Writer) {
        u8::from(*self).encode(w);
    }
}

impl Decode for bool {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match u8::decode(r)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError::Value),
        }
    }
}

impl<T: Encode> Encode for Option<T> {
    fn encode(&self, w: &mut Writer) {
        match self {
            None => 0u8.encode(w),
            Some(v) => {
                1u8.encode(w);
                v.encode(w);
            }
        }
    }
}

impl<T: Decode> Decode for Option<T> {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match u8::decode(r)? {
            0 => Ok(None),
            1 => T::decode(r).map(Some),
            tag => Err(DecodeError::Tag(tag)),
        }
    }
}

impl<const N: usize> Encode for [u8; N] {
    fn encode(&self, w: &mut Writer) {
        w.bytes(self);
    }
}

impl<const N: usize> Decode for [u8; N] {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        r.array()
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, reason = "tests cut and patch known sample bytes")]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// An enum as protocol types write them: a `u8` tag, unknown tags refused.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Kind {
        Plain,
        Named(String),
    }

    impl Encode for Kind {
        fn encode(&self, w: &mut Writer) {
            match self {
                Kind::Plain => 0u8.encode(w),
                Kind::Named(s) => {
                    1u8.encode(w);
                    w.str(s, 8);
                }
            }
        }
    }

    impl Decode for Kind {
        fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
            match u8::decode(r)? {
                0 => Ok(Kind::Plain),
                1 => r.str(8).map(Kind::Named),
                tag => Err(DecodeError::Tag(tag)),
            }
        }
    }

    /// Every kind of field once.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Sample {
        a: u8,
        b: u16,
        c: u32,
        d: u64,
        e: i64,
        f: bool,
        g: Option<u32>,
        h: Kind,
        i: [u8; 4],
        j: Vec<u16>,
        k: String,
    }

    impl Encode for Sample {
        fn encode(&self, w: &mut Writer) {
            self.a.encode(w);
            self.b.encode(w);
            self.c.encode(w);
            self.d.encode(w);
            self.e.encode(w);
            self.f.encode(w);
            self.g.encode(w);
            self.h.encode(w);
            self.i.encode(w);
            w.list(&self.j, 3);
            w.str(&self.k, 16);
        }
    }

    impl Decode for Sample {
        fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
            Ok(Self {
                a: Decode::decode(r)?,
                b: Decode::decode(r)?,
                c: Decode::decode(r)?,
                d: Decode::decode(r)?,
                e: Decode::decode(r)?,
                f: Decode::decode(r)?,
                g: Decode::decode(r)?,
                h: Decode::decode(r)?,
                i: Decode::decode(r)?,
                j: r.list(3)?,
                k: r.str(16)?,
            })
        }
    }

    fn sample() -> impl Strategy<Value = Sample> {
        let kind = prop_oneof![Just(Kind::Plain), "(?s).{0,2}".prop_map(Kind::Named)];
        (
            (
                any::<u8>(),
                any::<u16>(),
                any::<u32>(),
                any::<u64>(),
                any::<i64>(),
                any::<bool>(),
            ),
            (any::<Option<u32>>(), kind, any::<[u8; 4]>()),
            (prop::collection::vec(any::<u16>(), 0..=3), "(?s).{0,4}"),
        )
            .prop_map(|((a, b, c, d, e, f), (g, h, i), (j, k))| Sample {
                a,
                b,
                c,
                d,
                e,
                f,
                g,
                h,
                i,
                j,
                k,
            })
    }

    /// One sample, with every field set to bytes that show where it lies.
    fn sample_bytes() -> Vec<u8> {
        to_bytes(&Sample {
            a: 1,
            b: 0x0203,
            c: 0x0405_0607,
            d: 0x0809_0a0b_0c0d_0e0f,
            e: -2,
            f: true,
            g: Some(0x1011_1213),
            h: Kind::Named("ab".to_owned()),
            i: [0x14, 0x15, 0x16, 0x17],
            j: vec![0x1819],
            k: "é".to_owned(),
        })
    }

    #[test]
    fn layout_is_fixed_width_big_endian() {
        // Written out by hand from the encoding rules above.
        let expected: &[u8] = &[
            1, // a
            2, 3, // b
            4, 5, 6, 7, // c
            8, 9, 10, 11, 12, 13, 14, 15, // d
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, // e = -2, two's complement
            1,    // f
            1, 0x10, 0x11, 0x12, 0x13, // g = Some
            1, 0, 2, b'a', b'b', // h = Named("ab")
            0x14, 0x15, 0x16, 0x17, // i
            0, 1, 0x18, 0x19, // j: count 1
            0, 2, 0xc3, 0xa9, // k = "é"
        ];
        assert_eq!(sample_bytes(), expected);
        assert_eq!(to_bytes(&None::<u8>), [0]);
        assert_eq!(to_bytes(&false), [0]);
    }

    /// Decodes `bytes` with byte `at` replaced by `with`.
    fn decode_with(at: usize, with: &[u8]) -> Result<Sample, DecodeError> {
        let mut bytes = sample_bytes();
        bytes.splice(at..=at, with.iter().copied());
        from_bytes(&bytes)
    }

    #[test]
    fn bool_is_only_zero_or_one() {
        assert_eq!(decode_with(23, &[2]), Err(DecodeError::Value));
        assert_eq!(decode_with(23, &[0xff]), Err(DecodeError::Value));
    }

    #[test]
    fn unknown_option_and_enum_tags_are_refused() {
        assert_eq!(decode_with(24, &[2]), Err(DecodeError::Tag(2)));
        assert_eq!(decode_with(29, &[7]), Err(DecodeError::Tag(7)));
    }

    #[test]
    fn list_count_is_checked_before_reading_items() {
        // Count 4 over a maximum of 3, with no items behind it: refused as too long, not as truncated.
        assert_eq!(
            from_bytes::<Sample>(&sample_bytes()[..38].iter().chain(&[0, 4]).copied().collect::<Vec<_>>()),
            Err(DecodeError::TooLong)
        );
        let mut r = Reader::new(&[0xff, 0xff]);
        assert_eq!(r.list::<u64>(u16::MAX - 1), Err(DecodeError::TooLong));
    }

    #[test]
    fn strings_over_their_maximum_or_not_utf8_are_refused() {
        // Kind::Named allows 8 bytes.
        assert_eq!(
            from_bytes::<Kind>(&[1, 0, 9, b'a', b'a', b'a', b'a', b'a', b'a', b'a', b'a', b'a']),
            Err(DecodeError::TooLong)
        );
        assert_eq!(
            from_bytes::<Kind>(&[1, 0, 8, b'a', b'a', b'a', b'a', b'a', b'a', b'a', b'a']),
            Ok(Kind::Named("a".repeat(8)))
        );
        assert_eq!(from_bytes::<Kind>(&[1, 0, 1, 0xc3]), Err(DecodeError::Utf8));
        assert_eq!(
            from_bytes::<Kind>(&[1, 0, 2, 0xc0, 0x80]),
            Err(DecodeError::Utf8),
            "overlong NUL"
        );
    }

    #[test]
    fn trailing_bytes_are_refused() {
        let mut bytes = sample_bytes();
        bytes.push(0);
        assert_eq!(from_bytes::<Sample>(&bytes), Err(DecodeError::Trailing));
        assert_eq!(from_bytes::<u16>(&[0, 1, 2]), Err(DecodeError::Trailing));
    }

    #[test]
    fn every_cut_short_input_is_refused() {
        let bytes = sample_bytes();
        for len in 0..bytes.len() {
            assert_eq!(
                from_bytes::<Sample>(&bytes[..len]),
                Err(DecodeError::Truncated),
                "cut at {len}"
            );
        }
    }

    #[test]
    fn writing_over_a_maximum_cuts_at_a_character_boundary() {
        // Debug builds stop such a bug outright; release builds write what still decodes.
        if cfg!(debug_assertions) {
            assert!(std::panic::catch_unwind(|| Writer::new().str("abc", 2)).is_err());
            return;
        }
        let mut w = Writer::new();
        w.str("aé", 2);
        w.list(&[1u8, 2, 3], 2);
        assert_eq!(w.into_bytes(), [0, 1, b'a', 0, 2, 1, 2]);
    }

    proptest! {
        #[test]
        fn every_value_round_trips(v in sample()) {
            prop_assert_eq!(from_bytes::<Sample>(&to_bytes(&v)), Ok(v));
        }

        // Accepted bytes re-encode to exactly themselves: no value has two encodings. Inputs are real encodings with
        // a byte changed, so most decode or fail deep inside.
        #[test]
        fn every_accepted_input_is_canonical(v in sample(), at in any::<prop::sample::Index>(), byte in any::<u8>()) {
            let mut bytes = to_bytes(&v);
            let i = at.index(bytes.len());
            bytes[i] = byte;
            if let Ok(decoded) = from_bytes::<Sample>(&bytes) {
                prop_assert_eq!(to_bytes(&decoded), bytes);
            }
        }

    }
}
