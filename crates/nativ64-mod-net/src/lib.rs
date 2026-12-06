//! The network side of the loader: a link abstraction, a loopback for tests, and the two
//! session modes. Transport is ENet on real sockets; nothing here depends on it, so the session
//! rules are tested without a network.

pub mod link;
mod session;

#[cfg(feature = "enet")]
pub mod enet_link;

#[cfg(feature = "enet")]
pub use enet_link::EnetLink;

pub use link::{Channel, Link, LinkError, Loopback, Packet, PeerId};
pub use session::{Authority, Lockstep, Step, INPUT_DELAY};
