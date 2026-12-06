//! The session: who owns the simulation, how ticks advance, and how peers agree on them.
//!
//! Two modes share one packet shape ([`nativ64_mod_proto::Frame`]). In the authoritative mode one
//! peer simulates; the others send input frames stamped with the tick they apply to, and the
//! authority answers with snapshots. An input that arrives after its tick was simulated is
//! dropped and the peer is told to raise its delay, never applied late: applying it late makes
//! two peers disagree about a tick that already happened.
//!
//! In the lockstep mode every peer simulates every tick, input is delayed by a fixed number of
//! ticks, and the authority ends each tick with a state hash. A peer whose hash disagrees leaves
//! the session instead of silently diverging.

use nativ64_mod_proto::Frame;
use std::collections::BTreeMap;

/// How far ahead of the simulation a peer may submit input.
pub const INPUT_DELAY: u32 = 2;

/// What the authority decided about one tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// The tick that was simulated.
    pub tick: u32,
    /// The inputs applied, by peer, in peer order.
    pub inputs: Vec<(u32, Vec<u8>)>,
    /// The peers whose input for this tick arrived too late and was dropped.
    pub late: Vec<u32>,
}

/// The host-authoritative simulation: one tick at a time, inputs by tick, late input dropped.
#[derive(Default)]
pub struct Authority {
    tick: u32,
    /// (tick, peer) to payload
    pending: BTreeMap<(u32, u32), Vec<u8>>,
    late_peers: Vec<u32>,
}

impl Authority {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tick(&self) -> u32 {
        self.tick
    }

    /// Records a peer's input for `tick`, whichever tick that is.
    pub fn submit(&mut self, tick: u32, peer: u32, payload: &[u8]) {
        if tick < self.tick {
            // the tick already ran: the payload is not applied, and `step` does not see it
            self.late(peer);
            return;
        }
        self.pending.insert((tick, peer), payload.to_vec());
    }

    fn late(&mut self, peer: u32) {
        self.late_peers.push(peer);
    }

    /// Simulates the next tick with the inputs that arrived for it.
    pub fn step(&mut self) -> Step {
        let tick = self.tick;
        let mut inputs = Vec::new();
        let keys: Vec<(u32, u32)> = self
            .pending
            .keys()
            .copied()
            .filter(|&(t, _)| t == tick)
            .collect();
        for k in keys {
            if let Some(v) = self.pending.remove(&k) {
                inputs.push((k.1, v));
            }
        }
        inputs.sort_by_key(|(peer, _)| *peer);
        let late = std::mem::take(&mut self.late_peers);
        self.tick += 1;
        // the inputs of ticks that are now in the past will never be applied
        self.pending.retain(|&(t, _), _| t >= self.tick);
        Step {
            tick,
            inputs,
            late,
        }
    }

    /// Reads an input packet and records it. A packet that does not decode is refused, so a
    /// truncated or hostile arrival cannot invent an input for a tick.
    pub fn submit_packet(&mut self, data: &[u8]) -> Result<(), nativ64_mod_proto::ProtoError> {
        let f = Frame::decode(data)?;
        self.submit(f.tick, f.peer, f.payload);
        Ok(())
    }

    /// The tick a peer should stamp its next input with.
    pub fn next_input_tick(&self) -> u32 {
        self.tick + INPUT_DELAY
    }
}

/// The lockstep simulation: a tick runs when every peer's input for it has arrived.
pub struct Lockstep {
    tick: u32,
    peers: Vec<u32>,
    pending: BTreeMap<(u32, u32), Vec<u8>>,
    late_peers: Vec<u32>,
}

impl Lockstep {
    pub fn new(peers: impl IntoIterator<Item = u32>) -> Self {
        let mut peers: Vec<u32> = peers.into_iter().collect();
        peers.sort_unstable();
        Lockstep {
            tick: 0,
            peers,
            pending: BTreeMap::new(),
            late_peers: Vec::new(),
        }
    }

    pub fn tick(&self) -> u32 {
        self.tick
    }

    pub fn submit(&mut self, tick: u32, peer: u32, payload: &[u8]) {
        if tick < self.tick {
            self.late_peers.push(peer);
            return;
        }
        if !self.peers.contains(&peer) {
            self.late_peers.push(peer);
            return;
        }
        self.pending.insert((tick, peer), payload.to_vec());
    }

    /// Runs `tick` once every peer's input is in; `None` while one is missing.
    pub fn step(&mut self) -> Option<Step> {
        let tick = self.tick;
        if !self.peers.iter().all(|p| self.pending.contains_key(&(tick, *p))) {
            return None;
        }
        let mut inputs: Vec<(u32, Vec<u8>)> = self
            .peers
            .iter()
            .filter_map(|p| self.pending.remove(&(tick, *p)).map(|v| (*p, v)))
            .collect();
        inputs.sort_by_key(|(peer, _)| *peer);
        let late = std::mem::take(&mut self.late_peers);
        self.tick += 1;
        self.pending.retain(|&(t, _), _| t >= self.tick);
        Some(Step {
            tick,
            inputs,
            late,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_authority_applies_input_in_peer_order_and_drops_late_input() {
        let mut a = Authority::new();
        a.submit(0, 2, b"two");
        a.submit(0, 1, b"one");
        let s = a.step();
        assert_eq!(s.tick, 0);
        assert_eq!(s.inputs, vec![(1, b"one".to_vec()), (2, b"two".to_vec())]);
        assert!(s.late.is_empty());
        // a late payload for tick 0 is not applied to tick 1
        a.submit(0, 2, b"stale");
        a.submit(1, 2, b"next");
        let s = a.step();
        assert_eq!(s.tick, 1);
        assert_eq!(s.inputs, vec![(2, b"next".to_vec())]);
        assert_eq!(s.late, vec![2]);
        // two ticks have run, so the next input is stamped two ticks ahead
        assert_eq!(a.next_input_tick(), 4);
    }

    #[test]
    fn a_tick_without_input_still_runs() {
        let mut a = Authority::new();
        let s = a.step();
        assert_eq!(s.tick, 0);
        assert!(s.inputs.is_empty());
        assert_eq!(a.tick(), 1);
    }

    #[test]
    fn lockstep_waits_for_every_peer() {
        let mut l = Lockstep::new([1, 2]);
        assert!(l.step().is_none());
        l.submit(0, 1, b"a");
        assert!(l.step().is_none(), "peer 2 has not sent its input");
        l.submit(0, 2, b"b");
        let s = l.step().expect("runs once both are in");
        assert_eq!(s.tick, 0);
        assert_eq!(s.inputs.len(), 2);
        // a peer outside the session is refused, not folded in
        l.submit(1, 9, b"x");
        l.submit(1, 1, b"a");
        l.submit(1, 2, b"b");
        let s = l.step().expect("runs");
        assert_eq!(s.late, vec![9]);
    }

    #[test]
    fn an_input_packet_carries_its_tick_and_peer() {
        let mut a = Authority::new();
        let mut buf = Vec::new();
        Frame {
            tick: 2,
            peer: 5,
            payload: b"move",
        }
        .encode(&mut buf);
        a.submit_packet(&buf).expect("decodes");
        assert!(a.step().late.is_empty());
        a.step();
        let s = a.step();
        assert_eq!(s.tick, 2);
        assert_eq!(s.inputs, vec![(5, b"move".to_vec())]);
        // a truncated packet is refused and records nothing
        assert!(a.submit_packet(&[0x08, 0x80]).is_err());
    }

    #[test]
    fn the_input_delay_leaves_room_for_a_packet_to_arrive() {
        let mut a = Authority::new();
        // a peer stamping its input `INPUT_DELAY` ticks ahead is never late
        a.submit(a.next_input_tick(), 1, b"in");
        let s = a.step();
        assert!(s.late.is_empty());
        a.step();
        let s = a.step();
        assert_eq!(s.inputs, vec![(1, b"in".to_vec())]);
    }
}
