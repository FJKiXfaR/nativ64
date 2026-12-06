//! The headless server: one tick loop over a link, with the loader's events and the session's
//! authority. The loop itself is what this crate owns; the game it hosts is reached through the
//! loader's hooks and is not part of this crate.
//!
//! The server does not simulate anything. It owns the clock, the peer bookkeeping and the wire:
//! it decodes the input peers send, advances the authority once per tick, hands the applied
//! inputs to the event bus and sends a snapshot to every peer whose input that tick applied. A
//! tick that ran with no input is still a tick, and no peer hears about it: a snapshot exists to
//! answer the input that caused it, not to broadcast an idle beat.

mod messages;

use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::thread;
use std::time::{Duration, Instant};

use nativ64_mod::events;
use nativ64_mod_net::{Authority, Channel, EnetLink, Link, LinkError, Packet, PeerId, Step};
use nativ64_mod_proto::Frame;

pub use messages::{Control, Snapshot};

/// The rate a session runs at when the configuration does not say.
pub const TICK_RATE_DEFAULT: u32 = 60;

/// How many arriving packets one pump handles before it returns to the tick. A flood is not a
/// reason to miss a tick; what is left stays queued for the next pump.
const MAX_PACKETS_PER_PUMP: usize = 256;

/// What the server listens on and how fast it ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// The interface to listen on.
    pub bind: Ipv4Addr,
    /// The UDP port to listen on. Zero lets the system choose one.
    pub port: u16,
    /// Ticks per second.
    pub tick_rate: u32,
    /// How many peers may join. A peer beyond this is not answered.
    pub max_peers: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            bind: Ipv4Addr::UNSPECIFIED,
            port: 7777,
            tick_rate: TICK_RATE_DEFAULT,
            max_peers: 8,
        }
    }
}

/// The link, and the one thing the session interface does not cover: polling a socket.
///
/// `Link` is written from the session's point of view, where packets are already queued. A real
/// socket also has to be serviced before anything is queued, and that call is ENet's; tests do
/// not have one because a loopback queues on `send`. The enum keeps both honest without adding a
/// polling method to the net crate's trait.
enum Transport {
    /// A link someone else drives: a loopback, or any other implementation that queues itself.
    Boxed(Box<dyn Link>),
    /// The UDP socket the server owns, serviced at the start of every pump.
    Socket(EnetLink),
}

impl Transport {
    fn service(&mut self, timeout_ms: u32) -> Result<usize, String> {
        match self {
            Transport::Boxed(_) => Ok(0),
            Transport::Socket(link) => link.service(timeout_ms),
        }
    }

    fn send(&mut self, peer: PeerId, channel: Channel, data: &[u8]) -> Result<(), LinkError> {
        match self {
            Transport::Boxed(link) => link.send(peer, channel, data),
            Transport::Socket(link) => link.send(peer, channel, data),
        }
    }

    fn recv(&mut self) -> Option<Packet> {
        match self {
            Transport::Boxed(link) => link.recv(),
            Transport::Socket(link) => link.recv(),
        }
    }
}

/// A session's owner: one link, one authority, one clock.
pub struct Server {
    config: Config,
    link: Transport,
    authority: Authority,
    /// The peers that have been admitted, whether they said hello or sent input first.
    peers: BTreeSet<PeerId>,
    /// The peers whose first control packet has already been answered.
    welcomed: BTreeSet<PeerId>,
    /// Reused for every snapshot so a steady tick loop does not allocate.
    out: Vec<u8>,
}

impl Server {
    /// Listens on `config.bind:config.port` with an ENet endpoint.
    pub fn bind(config: Config) -> Result<Server, String> {
        if config.tick_rate == 0 {
            return Err("the tick rate must be above zero".to_string());
        }
        if config.max_peers == 0 {
            return Err("the peer limit must be above zero".to_string());
        }
        let link = EnetLink::server(config.bind, config.port, config.max_peers)?;
        Ok(Server::new(config, Transport::Socket(link)))
    }

    /// Runs over a link the caller owns. Tests pass a `Loopback`; nothing here opens a socket.
    pub fn with_link(config: Config, link: Box<dyn Link>) -> Server {
        Server::new(config, Transport::Boxed(link))
    }

    fn new(config: Config, link: Transport) -> Server {
        Server {
            config,
            link,
            authority: Authority::new(),
            peers: BTreeSet::new(),
            welcomed: BTreeSet::new(),
            out: Vec::new(),
        }
    }

    pub fn config(&self) -> Config {
        self.config
    }

    /// The rate the clock runs at. A zero in the configuration would divide by zero, so it is
    /// read as one tick per second rather than refusing a server that was built by value.
    pub fn tick_rate(&self) -> u32 {
        self.config.tick_rate.max(1)
    }

    /// The ticks simulated so far.
    pub fn ticks(&self) -> u32 {
        self.authority.tick()
    }

    /// The peers admitted so far.
    pub fn peer_count(&self) -> usize {
        self.peers.len()
    }

    /// The address a socket is bound to; `None` for a link the caller drives.
    pub fn local_addr(&self) -> Option<(Ipv4Addr, u16)> {
        match &self.link {
            Transport::Socket(link) => {
                let address = link.address();
                Some((*address.ip(), address.port()))
            }
            Transport::Boxed(_) => None,
        }
    }

    /// Services the link and takes everything that arrived: input goes to the authority, a
    /// peer's first control packet is answered, and a peer's snapshots and events are ignored
    /// because only the authority sends those. Returns how many packets were handled.
    pub fn pump(&mut self) -> usize {
        if let Err(e) = self.link.service(0) {
            nativ64_mod::log(
                nativ64_mod::api::LOG_WARN,
                &format!("servicing the link: {e}"),
            );
        }
        let mut handled = 0;
        while handled < MAX_PACKETS_PER_PUMP {
            let Some(packet) = self.link.recv() else {
                break;
            };
            handled += 1;
            events::emit(events::NET, 0, &packet.data);
            self.handle(packet);
        }
        handled
    }

    fn handle(&mut self, packet: Packet) {
        // the transport's peer number is the sender, whatever a field inside the packet says:
        // the wire identity cannot be forged by the payload it carries
        let peer = packet.peer;
        match packet.channel {
            Channel::Control => {
                if !self.admit(peer) {
                    return;
                }
                if self.welcomed.insert(peer) {
                    let mut buf = Vec::new();
                    Control {
                        tick_rate: self.tick_rate(),
                        tick: self.authority.tick(),
                    }
                    .encode(&mut buf);
                    let _ = self.link.send(peer, Channel::Control, &buf);
                }
            }
            Channel::Input => {
                if !self.admit(peer) {
                    return;
                }
                match Frame::decode(&packet.data) {
                    Ok(frame) => self.authority.submit(frame.tick, peer, frame.payload),
                    Err(e) => nativ64_mod::log(
                        nativ64_mod::api::LOG_DEBUG,
                        &format!("peer {peer}: an input packet did not decode: {e}"),
                    ),
                }
            }
            // the authority sends snapshots and events; one arriving from a peer is not input
            Channel::Snapshot | Channel::Event => {}
        }
    }

    /// Admits `peer` unless the session is full. Being full is not an error: the packet is
    /// dropped and the peer is not told anything, which is the only answer a server that cannot
    /// take another player can honestly give.
    fn admit(&mut self, peer: PeerId) -> bool {
        if self.peers.contains(&peer) {
            return true;
        }
        if self.peers.len() >= self.config.max_peers {
            return false;
        }
        self.peers.insert(peer);
        true
    }

    /// Simulates one tick, tells the event bus, and answers every peer whose input was applied.
    pub fn tick(&mut self) -> Step {
        let step = self.authority.step();
        let snapshot = Snapshot {
            tick: step.tick,
            inputs: step.inputs.clone(),
        };
        snapshot.encode(&mut self.out);
        events::emit(events::TICK, u64::from(step.tick), &self.out);
        for (peer, _) in &step.inputs {
            let _ = self.link.send(*peer, Channel::Snapshot, &self.out);
        }
        step
    }

    /// Runs `ticks` ticks, keeping the configured rate. Returns the ticks run.
    pub fn run_for(&mut self, ticks: u32) -> u32 {
        let period = self.period();
        let mut deadline = Instant::now();
        for _ in 0..ticks {
            self.pump();
            self.tick();
            deadline += period;
            sleep_until(&mut deadline);
        }
        ticks
    }

    /// Runs until the process is stopped. `report` is called once a second, after the tick, so
    /// an operator can see the loop is alive without every tick writing a line.
    pub fn run_reporting(&mut self, mut report: impl FnMut(&Server)) -> ! {
        let period = self.period();
        let mut deadline = Instant::now();
        let mut next_report = Instant::now() + Duration::from_secs(1);
        loop {
            self.pump();
            self.tick();
            deadline += period;
            sleep_until(&mut deadline);
            let now = Instant::now();
            if now >= next_report {
                report(self);
                next_report = now + Duration::from_secs(1);
            }
        }
    }

    /// Runs the tick loop without reporting.
    pub fn run(&mut self) -> ! {
        self.run_reporting(|_| {})
    }

    fn period(&self) -> Duration {
        Duration::from_secs_f64(1.0 / f64::from(self.tick_rate()))
    }
}

/// Sleeps to `deadline`; when it has already passed the accumulator restarts at now. A machine
/// that cannot keep up then simulates fewer ticks instead of a burst of catch-up ticks, which
/// would be both a different session and a spin.
fn sleep_until(deadline: &mut Instant) {
    let now = Instant::now();
    if *deadline > now {
        thread::sleep(*deadline - now);
    } else {
        *deadline = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nativ64_mod_net::Loopback;
    use std::time::Instant;

    fn config(tick_rate: u32) -> Config {
        Config {
            tick_rate,
            ..Config::default()
        }
    }

    /// Sends one proto frame from `peer` to the server's end of the loopback.
    fn send_input(peer: &mut Loopback, tick: u32, payload: &[u8]) {
        let mut buf = Vec::new();
        Frame {
            tick,
            peer: 1,
            payload,
        }
        .encode(&mut buf);
        peer.send(0, Channel::Input, &buf).expect("queues input");
    }

    fn join(peer: &mut Loopback, server: &mut Server) {
        let mut buf = Vec::new();
        Control {
            tick_rate: 60,
            tick: 0,
        }
        .encode(&mut buf);
        peer.send(0, Channel::Control, &buf).expect("queues hello");
        assert_eq!(server.pump(), 1);
    }

    #[test]
    fn a_peer_joins_and_gets_one_snapshot_for_each_tick_it_sent_input_for() {
        let (host, mut peer) = Loopback::pair(0, 1);
        let mut server = Server::with_link(config(60), Box::new(host));

        join(&mut peer, &mut server);
        let answer = peer.recv().expect("a control answer arrives");
        assert_eq!(answer.channel, Channel::Control);
        let answer = Control::decode(&answer.data).expect("decodes");
        assert_eq!(answer.tick_rate, 60);
        assert_eq!(answer.tick, 0);
        assert!(
            peer.recv().is_none(),
            "only the first control packet is answered"
        );
        assert_eq!(server.peer_count(), 1);

        // the first control answer was the only packet the server sent
        let mut again = Vec::new();
        Control {
            tick_rate: 60,
            tick: 0,
        }
        .encode(&mut again);
        peer.send(0, Channel::Control, &again)
            .expect("queues a second hello");
        assert_eq!(server.pump(), 1);
        assert!(peer.recv().is_none(), "a second hello is not answered");

        // two inputs, stamped for ticks one and two: tick zero is never stamped because the
        // proto frame omits its default and cannot carry it
        send_input(&mut peer, 1, b"one");
        send_input(&mut peer, 2, b"two");
        assert_eq!(server.pump(), 2);

        let step = server.tick();
        assert!(step.inputs.is_empty());
        assert!(peer.recv().is_none(), "a tick without input sends nothing");

        let step = server.tick();
        assert_eq!(step.inputs, vec![(1, b"one".to_vec())]);
        let packet = peer.recv().expect("a snapshot for tick one");
        assert_eq!(packet.channel, Channel::Snapshot);
        let snapshot = Snapshot::decode(&packet.data).expect("decodes");
        assert_eq!(snapshot.tick, 1);
        assert_eq!(snapshot.inputs, vec![(1, b"one".to_vec())]);

        let step = server.tick();
        assert_eq!(step.inputs, vec![(1, b"two".to_vec())]);
        let packet = peer.recv().expect("a snapshot for tick two");
        assert_eq!(packet.channel, Channel::Snapshot);
        let snapshot = Snapshot::decode(&packet.data).expect("decodes");
        assert_eq!(snapshot.tick, 2);
        assert_eq!(snapshot.inputs, vec![(1, b"two".to_vec())]);

        assert!(
            peer.recv().is_none(),
            "one snapshot per applied tick, no more"
        );
        assert_eq!(server.ticks(), 3);
    }

    #[test]
    fn a_late_input_is_counted_late_and_not_echoed() {
        let (host, mut peer) = Loopback::pair(0, 1);
        let mut server = Server::with_link(config(60), Box::new(host));
        join(&mut peer, &mut server);
        peer.recv().expect("the control answer");

        server.tick();
        server.tick();
        assert_eq!(server.ticks(), 2);
        assert!(peer.recv().is_none());

        // tick one is already simulated: its input can no longer be applied
        send_input(&mut peer, 1, b"stale");
        assert_eq!(server.pump(), 1);

        let step = server.tick();
        assert_eq!(step.tick, 2);
        assert_eq!(step.late, vec![1]);
        assert!(step.inputs.is_empty());
        assert!(
            peer.recv().is_none(),
            "a late input is not answered with a snapshot"
        );
    }

    #[test]
    fn run_for_keeps_its_rate_and_does_not_spin() {
        let (host, _peer) = Loopback::pair(0, 1);
        let mut server = Server::with_link(config(1000), Box::new(host));

        let started = Instant::now();
        assert_eq!(server.run_for(60), 60);
        let elapsed = started.elapsed();
        assert_eq!(server.ticks(), 60);
        assert!(
            elapsed < Duration::from_secs(1),
            "60 ticks at 1000 Hz took {elapsed:?}, so the loop is not pacing itself"
        );
    }
}
