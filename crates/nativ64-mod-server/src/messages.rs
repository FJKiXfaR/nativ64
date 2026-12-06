//! The two messages the server answers with.
//!
//! They live in this crate rather than in `nativ64-mod-proto` because they are the server's
//! contract with its peers, not a shape the two session modes share. Both are written with the
//! proto crate's encoder, so a field a newer server adds is skipped by an older peer instead of
//! breaking it, and the encoder's rule that a zero field is omitted is respected: an absent tick
//! is tick zero, which is what proto3 means by a default.

use nativ64_mod_proto::{Decoder, Encoder, ProtoError, Wire};

/// What a peer learns when the server answers its first control packet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Control {
    /// The ticks the session runs per second.
    pub tick_rate: u32,
    /// The tick the authority is at when the answer is sent.
    pub tick: u32,
}

impl Control {
    /// field 1: tick rate, field 2: current tick
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.clear();
        let mut e = Encoder::new(out);
        e.varint_field(1, u64::from(self.tick_rate));
        e.varint_field(2, u64::from(self.tick));
    }

    pub fn decode(buf: &[u8]) -> Result<Control, ProtoError> {
        let mut d = Decoder::new(buf);
        let mut c = Control::default();
        while let Some(field) = d.next() {
            match field? {
                (1, Wire::Varint(v)) => {
                    c.tick_rate = u32::try_from(v).map_err(|_| ProtoError::Shape {
                        field: 1,
                        expected: "a 32-bit tick rate",
                    })?
                }
                (2, Wire::Varint(v)) => {
                    c.tick = u32::try_from(v).map_err(|_| ProtoError::Shape {
                        field: 2,
                        expected: "a 32-bit tick",
                    })?
                }
                (1, _) => {
                    return Err(ProtoError::Shape {
                        field: 1,
                        expected: "a varint",
                    })
                }
                (2, _) => {
                    return Err(ProtoError::Shape {
                        field: 2,
                        expected: "a varint",
                    })
                }
                // a newer server's field: skip it
                _ => {}
            }
        }
        Ok(c)
    }
}

/// The inputs the authority applied to one tick, sent to each peer that supplied one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The tick these inputs were applied to.
    pub tick: u32,
    /// The applied inputs, by peer, in the order the authority applied them.
    pub inputs: Vec<(u32, Vec<u8>)>,
}

impl Snapshot {
    /// field 1: tick, field 2: repeated applied input
    ///
    /// Each applied input is its own message (field 1 peer, field 2 payload, field 3 a constant
    /// one). The constant keeps an input from peer zero with an empty payload from encoding as
    /// no bytes at all, which the repeated field would then drop.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.clear();
        // a reused scratch buffer: a snapshot is written several times a second, and its inner
        // messages need their length before their bytes can be appended
        let mut scratch = Vec::new();
        let mut e = Encoder::new(out);
        e.varint_field(1, u64::from(self.tick));
        for (peer, payload) in &self.inputs {
            scratch.clear();
            {
                let mut input = Encoder::new(&mut scratch);
                input.varint_field(1, u64::from(*peer));
                input.bytes_field(2, payload);
                input.varint_field(3, 1);
            }
            e.bytes_field(2, &scratch);
        }
    }

    pub fn decode(buf: &[u8]) -> Result<Snapshot, ProtoError> {
        let mut d = Decoder::new(buf);
        let mut s = Snapshot::default();
        while let Some(field) = d.next() {
            match field? {
                (1, Wire::Varint(v)) => {
                    s.tick = u32::try_from(v).map_err(|_| ProtoError::Shape {
                        field: 1,
                        expected: "a 32-bit tick",
                    })?
                }
                (2, Wire::Bytes(b)) => s.inputs.push(decode_input(b)?),
                (1, _) => {
                    return Err(ProtoError::Shape {
                        field: 1,
                        expected: "a varint",
                    })
                }
                (2, _) => {
                    return Err(ProtoError::Shape {
                        field: 2,
                        expected: "a byte string",
                    })
                }
                // a newer server's field: skip it
                _ => {}
            }
        }
        Ok(s)
    }
}

fn decode_input(buf: &[u8]) -> Result<(u32, Vec<u8>), ProtoError> {
    let mut d = Decoder::new(buf);
    let mut peer = 0u32;
    let mut payload = Vec::new();
    while let Some(field) = d.next() {
        match field? {
            (1, Wire::Varint(v)) => {
                peer = u32::try_from(v).map_err(|_| ProtoError::Shape {
                    field: 1,
                    expected: "a 32-bit peer",
                })?
            }
            (2, Wire::Bytes(b)) => payload = b.to_vec(),
            (1, _) => {
                return Err(ProtoError::Shape {
                    field: 1,
                    expected: "a varint",
                })
            }
            (2, _) => {
                return Err(ProtoError::Shape {
                    field: 2,
                    expected: "a byte string",
                })
            }
            // the presence marker, and a newer field: both carry nothing to read
            _ => {}
        }
    }
    Ok((peer, payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_control_answer_round_trips() {
        let mut buf = Vec::new();
        Control {
            tick_rate: 60,
            tick: 0,
        }
        .encode(&mut buf);
        // tick zero is the proto3 default and is therefore absent from the wire
        assert_eq!(
            Control::decode(&buf).expect("decodes"),
            Control {
                tick_rate: 60,
                tick: 0
            }
        );
        Control {
            tick_rate: 120,
            tick: 7,
        }
        .encode(&mut buf);
        assert_eq!(
            Control::decode(&buf).expect("decodes"),
            Control {
                tick_rate: 120,
                tick: 7
            }
        );
    }

    #[test]
    fn a_snapshot_round_trips_with_an_empty_and_a_missing_payload() {
        let mut buf = Vec::new();
        let s = Snapshot {
            tick: 9,
            inputs: vec![(1, b"move".to_vec()), (2, Vec::new()), (0, Vec::new())],
        };
        s.encode(&mut buf);
        assert_eq!(Snapshot::decode(&buf).expect("decodes"), s);
        // a snapshot at tick zero still names its tick through the default
        Snapshot {
            tick: 0,
            inputs: vec![(1, b"first".to_vec())],
        }
        .encode(&mut buf);
        let back = Snapshot::decode(&buf).expect("decodes");
        assert_eq!(back.tick, 0);
        assert_eq!(back.inputs, vec![(1, b"first".to_vec())]);
    }

    #[test]
    fn a_malformed_snapshot_is_an_error_not_a_guess() {
        // an input field that is not a nested message
        assert!(Snapshot::decode(&[0x12, 0x01, 0x08]).is_err());
        // a tick that is not a varint
        assert!(Snapshot::decode(&[0x0a, 0x01, 0x00]).is_err());
    }
}
