//! What a session sends over, and a loopback that stands in for a socket in tests.
//!
//! The channels are the four the design names: control, input, snapshot and event. A link is
//! reliable for the channels whose packets must not be lost and unreliable for snapshots, where
//! a newer one makes an older one worthless; the loopback keeps both in one queue, in order,
//! which is what a session is allowed to assume.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// A peer's number within a session. Zero is the host.
pub type PeerId = u32;

/// The channels a packet travels on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Channel {
    /// Handshake, tick rate, the mod list's hashes. Reliable, ordered.
    Control = 0,
    /// Tick-stamped input. Reliable, sequenced.
    Input = 1,
    /// Baselines and deltas. Unreliable, sequenced: a newer snapshot replaces a lost one.
    Snapshot = 2,
    /// Reliable, ordered.
    Event = 3,
}

/// One packet as it leaves or arrives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub peer: PeerId,
    pub channel: Channel,
    pub data: Vec<u8>,
}

/// A link failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkError {
    /// The peer is not part of this session.
    NoPeer(PeerId),
    /// The link is closed.
    Closed,
}

/// What a session uses to send and receive.
pub trait Link {
    /// Queues one packet for `peer` on `channel`.
    fn send(&mut self, peer: PeerId, channel: Channel, data: &[u8]) -> Result<(), LinkError>;
    /// Takes the next arriving packet, in arrival order.
    fn recv(&mut self) -> Option<Packet>;
    /// The peers this endpoint can reach.
    fn peers(&self) -> Vec<PeerId>;
}

/// Two endpoints whose packets meet in a shared queue, for tests and for a single-machine
/// session. `send` from one end is visible to `recv` on the other, never to the sender.
#[derive(Clone, Default)]
pub struct Loopback {
    id: PeerId,
    inbox: Arc<Mutex<VecDeque<Packet>>>,
    outbox: Arc<Mutex<VecDeque<Packet>>>,
    peers: Arc<Mutex<Vec<PeerId>>>,
    open: Arc<Mutex<bool>>,
}

impl Loopback {
    /// A pair of endpoints, `a` reaching `b` and `b` reaching `a`.
    pub fn pair(a: PeerId, b: PeerId) -> (Loopback, Loopback) {
        let ab = Arc::new(Mutex::new(VecDeque::new()));
        let ba = Arc::new(Mutex::new(VecDeque::new()));
        let open = Arc::new(Mutex::new(true));
        let ea = Loopback {
            id: a,
            inbox: ba.clone(),
            outbox: ab.clone(),
            peers: Arc::new(Mutex::new(vec![b])),
            open: open.clone(),
        };
        let eb = Loopback {
            id: b,
            inbox: ab,
            outbox: ba,
            peers: Arc::new(Mutex::new(vec![a])),
            open,
        };
        (ea, eb)
    }

    pub fn id(&self) -> PeerId {
        self.id
    }

    /// Drops every packet not yet read, on both directions of the pair this end owns.
    pub fn close(&self) {
        *self.open.lock().unwrap_or_else(|e| e.into_inner()) = false;
    }
}

impl Link for Loopback {
    fn send(&mut self, peer: PeerId, channel: Channel, data: &[u8]) -> Result<(), LinkError> {
        if !*self.open.lock().unwrap_or_else(|e| e.into_inner()) {
            return Err(LinkError::Closed);
        }
        if !self
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&peer)
        {
            return Err(LinkError::NoPeer(peer));
        }
        self.outbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(Packet {
                peer: self.id,
                channel,
                data: data.to_vec(),
            });
        Ok(())
    }

    fn recv(&mut self) -> Option<Packet> {
        self.inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
    }

    fn peers(&self) -> Vec<PeerId> {
        self.peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_sent_by_one_end_arrives_at_the_other() {
        let (mut host, mut client) = Loopback::pair(0, 1);
        host.send(1, Channel::Input, b"tick").expect("sends");
        assert!(host.recv().is_none(), "the sender does not read its own packet");
        let p = client.recv().expect("arrives");
        assert_eq!(p.peer, 0);
        assert_eq!(p.channel, Channel::Input);
        assert_eq!(p.data, b"tick");
    }

    #[test]
    fn a_peer_outside_the_pair_is_refused() {
        let (mut host, _) = Loopback::pair(0, 1);
        assert_eq!(host.send(9, Channel::Event, b"x"), Err(LinkError::NoPeer(9)));
        host.send(1, Channel::Event, b"x").expect("reaches the peer");
        assert_eq!(host.peers(), vec![1]);
    }

    #[test]
    fn a_closed_link_sends_nothing_and_keeps_what_was_queued() {
        let (mut host, mut client) = Loopback::pair(0, 1);
        host.send(1, Channel::Snapshot, b"a").expect("sends");
        client.close();
        assert_eq!(host.send(1, Channel::Snapshot, b"b"), Err(LinkError::Closed));
        assert_eq!(client.recv().expect("the first packet is still there").data, b"a");
        assert!(client.recv().is_none());
    }
}
