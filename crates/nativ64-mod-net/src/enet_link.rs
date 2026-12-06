//! ENet over UDP, as the second implementation of [`crate::link::Link`].
//!
//! The four channels of the session map to four ENet channels: control, input and event are
//! reliable and sequenced; a snapshot is unreliable and sequenced, because a newer snapshot
//! makes an older one worthless.
//!
//! Peer numbers are this endpoint's own: the host numbers a peer when it connects, a client
//! knows the host as zero. The mapping from a number to an address lives here, so the session
//! above never sees a socket address.

use crate::link::{Channel, Link, LinkError, Packet as WirePacket, PeerId};
use enet::{Address, BandwidthLimit, ChannelLimit, Enet, Event, Host, Packet as EnetPacket, PacketMode};
use std::collections::VecDeque;
use std::net::Ipv4Addr;

/// ENet initializes once per process and refuses a second time, so the one instance is kept
/// here and every endpoint creates its host from it.
fn enet() -> Result<std::sync::MutexGuard<'static, Enet>, String> {
    static ENET: std::sync::OnceLock<std::sync::Mutex<Enet>> = std::sync::OnceLock::new();
    let once = ENET.get_or_init(|| {
        std::sync::Mutex::new(Enet::new().expect("the first and only ENet initialization"))
    });
    Ok(once.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The number of ENet channels the session uses.
const CHANNELS: usize = 4;

/// One endpoint on a UDP socket.
pub struct EnetLink {
    host: Host<()>,
    /// This endpoint's number in the session: zero for the host, one for a client.
    me: PeerId,
    /// Peer number to the address it connected from.
    ids: Vec<(PeerId, Address)>,
    next_id: PeerId,
    pending: VecDeque<WirePacket>,
    server: bool,
}

impl EnetLink {
    /// Listens on `bind:port` for up to `peers` clients and numbers them as they connect.
    pub fn server(bind: Ipv4Addr, port: u16, peers: usize) -> Result<Self, String> {
        let enet = enet()?;
        let address = Address::new(bind, port);
        let host = enet
            .create_host::<()>(
                Some(&address),
                peers,
                ChannelLimit::Limited(CHANNELS),
                BandwidthLimit::Unlimited,
                BandwidthLimit::Unlimited,
            )
            .map_err(|e| format!("listening on {bind}:{port}: {e}"))?;
        Ok(EnetLink {
            host,
            me: 0,
            ids: Vec::new(),
            next_id: 1,
            pending: VecDeque::new(),
            server: true,
        })
    }

    /// Connects to a host and takes the number one.
    pub fn client(to: Ipv4Addr, port: u16) -> Result<Self, String> {
        let enet = enet()?;
        let mut host = enet
            .create_host::<()>(
                None,
                1,
                ChannelLimit::Limited(CHANNELS),
                BandwidthLimit::Unlimited,
                BandwidthLimit::Unlimited,
            )
            .map_err(|e| format!("creating a socket: {e}"))?;
        let address = Address::new(to, port);
        host.connect(&address, CHANNELS, 0)
            .map_err(|e| format!("connecting to {to}:{port}: {e}"))?;
        Ok(EnetLink {
            host,
            me: 1,
            ids: vec![(0, address)],
            next_id: 2,
            pending: VecDeque::new(),
            server: false,
        })
    }

    /// The local address the host is bound to.
    pub fn address(&self) -> Address {
        self.host.address()
    }

    /// Pumps the socket for up to `timeout_ms`, turning what arrived into packets. Returns how
    /// many events were handled.
    pub fn service(&mut self, timeout_ms: u32) -> Result<usize, String> {
        let mut handled = 0;
        while let Some(event) = self
            .host
            .service(timeout_ms)
            .map_err(|e| format!("servicing the socket: {e}"))?
        {
            handled += 1;
            match &event {
                Event::Connect(peer) => {
                    if self.server {
                        let id = self.next_id;
                        self.next_id += 1;
                        self.ids.push((id, peer.address()));
                    }
                    // a client learns the host from `client()`, nothing to do here
                }
                Event::Disconnect(peer, _) => {
                    self.ids.retain(|(_, a)| *a != peer.address());
                }
                Event::Receive {
                    sender,
                    packet,
                    channel_id,
                } => {
                    let id = self
                        .ids
                        .iter()
                        .find(|(_, a)| a == &sender.address())
                        .map(|(id, _)| *id);
                    let Some(peer_id) = id else { continue };
                    let channel = match channel_id {
                        0 => Channel::Control,
                        1 => Channel::Input,
                        2 => Channel::Snapshot,
                        _ => Channel::Event,
                    };
                    self.pending.push_back(WirePacket {
                        peer: peer_id,
                        channel,
                        data: packet.data().to_vec(),
                    });
                }
            }
            if handled >= 64 {
                break; // leave time to simulate: a burst is not a reason to stall the tick
            }
        }
        Ok(handled)
    }

    fn address_of(&self, peer: PeerId) -> Option<Address> {
        self.ids
            .iter()
            .find(|(id, _)| *id == peer)
            .map(|(_, a)| a.clone())
    }
}

impl Link for EnetLink {
    fn send(&mut self, peer: PeerId, channel: Channel, data: &[u8]) -> Result<(), LinkError> {
        let address = self.address_of(peer).ok_or(LinkError::NoPeer(peer))?;
        let mode = match channel {
            Channel::Snapshot => PacketMode::UnreliableSequenced,
            _ => PacketMode::ReliableSequenced,
        };
        let packet = EnetPacket::new(data, mode).map_err(|_| LinkError::Closed)?;
        let mut sent = Err(LinkError::NoPeer(peer));
        for mut p in self.host.peers() {
            if p.address() == address {
                sent = p.send_packet(packet, channel as u8).map_err(|_| LinkError::Closed);
                break;
            }
        }
        // the peer iterator borrows the host: flush once it is done
        self.host.flush();
        sent
    }

    fn recv(&mut self) -> Option<WirePacket> {
        self.pending.pop_front()
    }

    fn peers(&self) -> Vec<PeerId> {
        self.ids.iter().map(|(id, _)| *id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Services both ends until `want` holds or the deadline passes: an ENet handshake needs
    /// both sides to run.
    fn pump_both_until(
        a: &mut EnetLink,
        b: &mut EnetLink,
        want: impl Fn(&EnetLink, &EnetLink) -> bool,
        deadline: Duration,
    ) -> bool {
        let until = Instant::now() + deadline;
        while Instant::now() < until {
            let _ = a.service(5);
            let _ = b.service(5);
            if want(a, b) {
                return true;
            }
        }
        false
    }

    #[test]
    fn a_client_connects_and_a_packet_crosses_the_socket() {
        // a port nothing else on the machine listens on
        let mut server = match EnetLink::server(Ipv4Addr::LOCALHOST, 0, 8) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("skipped: {e}");
                return;
            }
        };
        let port = server.address().port();
        let mut client = EnetLink::client(Ipv4Addr::LOCALHOST, port).expect("connects");

        assert!(
            pump_both_until(
                &mut server,
                &mut client,
                |s, _| !s.ids.is_empty(),
                Duration::from_secs(5)
            ),
            "the server saw no connection"
        );
        let peer = server.peers()[0];

        client
            .send(0, Channel::Input, b"tick 7")
            .expect("queue a packet");
        assert!(
            pump_both_until(
                &mut server,
                &mut client,
                |s, _| !s.pending.is_empty(),
                Duration::from_secs(5)
            ),
            "the packet did not arrive"
        );
        let p = server.recv().expect("arrived");
        assert_eq!(p.channel, Channel::Input);
        assert_eq!(p.data, b"tick 7");
        assert_eq!(p.peer, peer);
    }
}
