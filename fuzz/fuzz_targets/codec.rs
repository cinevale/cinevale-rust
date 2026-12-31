//! Any bytes, decoded as a message using every kind of codec field: decoding never panics, and whatever is accepted
//! re-encodes to exactly the input (one encoding per value) and decodes again to the same value.
//!
//! Input: the bytes to decode.

#![no_main]

use cv_room_protocol::codec::{Decode, DecodeError, Encode, Reader, Writer, from_bytes, to_bytes};
use libfuzzer_sys::fuzz_target;

#[derive(Debug, PartialEq)]
enum Kind {
    Plain,
    Named(String),
    Pair([u8; 2], Option<bool>),
}

#[derive(Debug, PartialEq)]
struct Message {
    a: u8,
    b: u16,
    c: u32,
    d: u64,
    e: i64,
    f: bool,
    g: Option<u32>,
    h: Vec<Kind>,
    i: [u8; 4],
    j: Option<Vec<u16>>,
    k: String,
}

impl Encode for Kind {
    fn encode(&self, w: &mut Writer) {
        match self {
            Kind::Plain => 0u8.encode(w),
            Kind::Named(s) => {
                1u8.encode(w);
                w.str(s, 8);
            }
            Kind::Pair(p, q) => {
                2u8.encode(w);
                p.encode(w);
                q.encode(w);
            }
        }
    }
}

impl Decode for Kind {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match u8::decode(r)? {
            0 => Ok(Kind::Plain),
            1 => r.str(8).map(Kind::Named),
            2 => Ok(Kind::Pair(Decode::decode(r)?, Decode::decode(r)?)),
            tag => Err(DecodeError::Tag(tag)),
        }
    }
}

impl Encode for Message {
    fn encode(&self, w: &mut Writer) {
        self.a.encode(w);
        self.b.encode(w);
        self.c.encode(w);
        self.d.encode(w);
        self.e.encode(w);
        self.f.encode(w);
        self.g.encode(w);
        w.list(&self.h, 4);
        self.i.encode(w);
        match &self.j {
            None => 0u8.encode(w),
            Some(j) => {
                1u8.encode(w);
                w.list(j, 3);
            }
        }
        w.str(&self.k, 16);
    }
}

impl Decode for Message {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            a: Decode::decode(r)?,
            b: Decode::decode(r)?,
            c: Decode::decode(r)?,
            d: Decode::decode(r)?,
            e: Decode::decode(r)?,
            f: Decode::decode(r)?,
            g: Decode::decode(r)?,
            h: r.list(4)?,
            i: Decode::decode(r)?,
            j: match u8::decode(r)? {
                0 => None,
                1 => Some(r.list(3)?),
                tag => return Err(DecodeError::Tag(tag)),
            },
            k: r.str(16)?,
        })
    }
}

fuzz_target!(|data: &[u8]| {
    let Ok(message) = from_bytes::<Message>(data) else {
        return;
    };
    let bytes = to_bytes(&message);
    assert_eq!(bytes, data, "accepted a non-canonical encoding of {message:?}");
    assert_eq!(from_bytes::<Message>(&bytes).as_ref(), Ok(&message));
});
