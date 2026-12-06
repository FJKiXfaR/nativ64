//! Protobuf wire format without allocation in the read path.
//!
//! A packet is decoded by walking a `&[u8]`; string and byte fields borrow from it, and the
//! writer appends into a buffer the caller keeps across packets. The subset is the one the
//! session uses: varints, length-delimited fields, fixed 32 and 64 bit fields, and skipping
//! anything a newer peer sent.

use std::fmt;

/// One field's value as it appears on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wire<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
    Fixed32(u32),
}

/// A decoding failure.
#[derive(Debug, PartialEq, Eq)]
pub enum ProtoError {
    /// The buffer ended inside a field.
    Truncated,
    /// A varint longer than ten bytes.
    Varint,
    /// The wire type is 3, 4, 6 or 7, which proto3 does not use.
    WireType(u8),
    /// A length-delimited field claims more bytes than are left.
    Length,
    /// A field the message needs has the wrong wire type.
    Shape { field: u32, expected: &'static str },
    /// The message needs a field the packet does not carry.
    Missing(&'static str),
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "the packet ends inside a field"),
            Self::Varint => write!(f, "a varint longer than ten bytes"),
            Self::WireType(t) => write!(f, "wire type {t} is not used by proto3"),
            Self::Length => write!(f, "a field claims more bytes than the packet holds"),
            Self::Shape { field, expected } => {
                write!(f, "field {field} is not {expected}")
            }
            Self::Missing(n) => write!(f, "the packet does not carry {n}"),
        }
    }
}

impl std::error::Error for ProtoError {}

/// Reads the fields of one message from a borrowed buffer.
pub struct Decoder<'a> {
    buf: &'a [u8],
    at: usize,
}

impl<'a> Decoder<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Decoder { buf, at: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.at >= self.buf.len()
    }

    /// The next field: its number, and the value with strings and bytes borrowed from the packet.
    pub fn next(&mut self) -> Option<Result<(u32, Wire<'a>), ProtoError>> {
        if self.is_empty() {
            return None;
        }
        Some(self.field())
    }

    fn field(&mut self) -> Result<(u32, Wire<'a>), ProtoError> {
        let key = self.varint()?;
        let field = (key >> 3) as u32;
        if field == 0 {
            return Err(ProtoError::Shape {
                field,
                expected: "a field number above zero",
            });
        }
        let wire = match (key & 7) as u8 {
            0 => Wire::Varint(self.varint()?),
            1 => Wire::Fixed64(self.fixed64()?),
            2 => {
                let len = self.varint()? as usize;
                let end = self.at.checked_add(len).ok_or(ProtoError::Length)?;
                if end > self.buf.len() {
                    return Err(ProtoError::Length);
                }
                let bytes = &self.buf[self.at..end];
                self.at = end;
                Wire::Bytes(bytes)
            }
            5 => Wire::Fixed32(self.fixed32()?),
            t => return Err(ProtoError::WireType(t)),
        };
        Ok((field, wire))
    }

    /// Skips the rest of the message, for a reader that only wants some fields.
    pub fn skip(&mut self) -> Result<(), ProtoError> {
        while self.next().is_some() {
            if let Some(Err(e)) = self.next() {
                return Err(e);
            }
        }
        Ok(())
    }

    fn varint(&mut self) -> Result<u64, ProtoError> {
        let mut out = 0u64;
        for shift in (0..70).step_by(7) {
            let b = *self.buf.get(self.at).ok_or(ProtoError::Truncated)?;
            self.at += 1;
            out |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(out);
            }
        }
        Err(ProtoError::Varint)
    }

    fn fixed32(&mut self) -> Result<u32, ProtoError> {
        let b = self
            .buf
            .get(self.at..self.at + 4)
            .ok_or(ProtoError::Truncated)?;
        self.at += 4;
        Ok(u32::from_le_bytes(b.try_into().expect("four bytes")))
    }

    fn fixed64(&mut self) -> Result<u64, ProtoError> {
        let b = self
            .buf
            .get(self.at..self.at + 8)
            .ok_or(ProtoError::Truncated)?;
        self.at += 8;
        Ok(u64::from_le_bytes(b.try_into().expect("eight bytes")))
    }
}

/// Appends fields to a buffer the caller keeps, so a steady stream of packets allocates nothing.
pub struct Encoder<'a> {
    out: &'a mut Vec<u8>,
}

impl<'a> Encoder<'a> {
    pub fn new(out: &'a mut Vec<u8>) -> Self {
        Encoder { out }
    }

    /// Empties the buffer and keeps its capacity.
    pub fn clear(&mut self) {
        self.out.clear();
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.out
    }

    pub fn varint_field(&mut self, field: u32, value: u64) {
        if value == 0 {
            return; // proto3 omits the default
        }
        self.key(field, 0);
        self.varint(value);
    }

    pub fn bytes_field(&mut self, field: u32, value: &[u8]) {
        if value.is_empty() {
            return;
        }
        self.key(field, 2);
        self.varint(value.len() as u64);
        self.out.extend_from_slice(value);
    }

    pub fn fixed32_field(&mut self, field: u32, value: u32) {
        if value == 0 {
            return;
        }
        self.key(field, 5);
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    fn key(&mut self, field: u32, wire: u8) {
        self.varint(u64::from(field) << 3 | u64::from(wire));
    }

    fn varint(&mut self, mut value: u64) {
        while value >= 0x80 {
            self.out.push((value as u8 & 0x7f) | 0x80);
            value >>= 7;
        }
        self.out.push(value as u8);
    }
}

/// A tick of input or state, as the session sends it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Frame<'a> {
    pub tick: u32,
    pub peer: u32,
    pub payload: &'a [u8],
}

impl<'a> Frame<'a> {
    /// field 1: tick, field 2: peer, field 3: payload
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.clear();
        let mut e = Encoder::new(out);
        e.varint_field(1, u64::from(self.tick));
        e.varint_field(2, u64::from(self.peer));
        e.bytes_field(3, self.payload);
    }

    pub fn decode(buf: &'a [u8]) -> Result<Frame<'a>, ProtoError> {
        let mut d = Decoder::new(buf);
        let mut f = Frame::default();
        let mut seen_tick = false;
        while let Some(field) = d.next() {
            match field? {
                (1, Wire::Varint(v)) => {
                    f.tick = u32::try_from(v).map_err(|_| ProtoError::Shape {
                        field: 1,
                        expected: "a 32-bit tick",
                    })?;
                    seen_tick = true;
                }
                (2, Wire::Varint(v)) => {
                    f.peer = u32::try_from(v).map_err(|_| ProtoError::Shape {
                        field: 2,
                        expected: "a 32-bit peer",
                    })?
                }
                (3, Wire::Bytes(b)) => f.payload = b,
                (1 | 2, _) => {
                    return Err(ProtoError::Shape {
                        field: 1,
                        expected: "a varint",
                    })
                }
                (3, _) => {
                    return Err(ProtoError::Shape {
                        field: 3,
                        expected: "a byte string",
                    })
                }
                // a newer peer's field: skip it
                _ => {}
            }
        }
        if !seen_tick {
            return Err(ProtoError::Missing("a tick"));
        }
        Ok(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_round_trips_and_borrows_its_payload() {
        let mut buf = Vec::new();
        let f = Frame {
            tick: 42,
            peer: 3,
            payload: b"abcd",
        };
        f.encode(&mut buf);
        // field 1 varint 42: 08 2a, field 2 varint 3: 10 03, field 3: 1a 04 61 62 63 64
        assert_eq!(buf, [0x08, 0x2a, 0x10, 0x03, 0x1a, 0x04, b'a', b'b', b'c', b'd']);
        let back = Frame::decode(&buf).expect("decodes");
        assert_eq!(back, f);
        // the payload points into the packet, not into a copy
        let base = buf.as_ptr() as usize;
        let at = back.payload.as_ptr() as usize;
        assert!((base..base + buf.len()).contains(&at));
    }

    #[test]
    fn encoding_into_a_reused_buffer_keeps_its_capacity() {
        let mut buf = Vec::with_capacity(256);
        for tick in 1..=100u32 {
            let f = Frame {
                tick,
                peer: 1,
                payload: &[0u8; 64],
            };
            f.encode(&mut buf);
            assert_eq!(Frame::decode(&buf).expect("decodes").tick, tick);
        }
        assert_eq!(buf.capacity(), 256, "no reallocation after warm-up");
    }

    #[test]
    fn a_field_a_newer_peer_sent_is_skipped() {
        // tick, an unknown field 9 (varint), an unknown field 10 (bytes), a peer
        let packet = [
            0x08, 0x07, // 1: tick 7
            0x48, 0x99, 0x01, // 9: varint 153
            0x52, 0x02, 0xde, 0xad, // 10: bytes
            0x10, 0x02, // 2: peer 2
        ];
        let f = Frame::decode(&packet).expect("decodes");
        assert_eq!(f.tick, 7);
        assert_eq!(f.peer, 2);
        assert!(f.payload.is_empty());
    }

    #[test]
    fn malformed_packets_are_errors_not_guesses() {
        // truncated varint
        assert_eq!(Frame::decode(&[0x08, 0x80]), Err(ProtoError::Truncated));
        // a length past the end
        assert_eq!(Frame::decode(&[0x1a, 0x09, 1, 2]), Err(ProtoError::Length));
        // wire type 3
        assert_eq!(
            Frame::decode(&[0x0b]).err(),
            Some(ProtoError::WireType(3))
        );
        // no tick at all
        assert_eq!(Frame::decode(&[0x10, 0x01]), Err(ProtoError::Missing("a tick")));
    }

    #[test]
    fn varints_use_the_smallest_encoding() {
        let mut buf = Vec::new();
        {
            let mut e = Encoder::new(&mut buf);
            e.varint_field(1, 127);
        }
        assert_eq!(buf, [0x08, 0x7f]);
        {
            let mut e = Encoder::new(&mut buf);
            e.clear();
            e.varint_field(1, 128);
        }
        assert_eq!(buf, [0x08, 0x80, 0x01]);
        // a zero field is omitted
        {
            let mut e = Encoder::new(&mut buf);
            e.clear();
            e.varint_field(1, 0);
        }
        assert!(buf.is_empty());
    }
}
