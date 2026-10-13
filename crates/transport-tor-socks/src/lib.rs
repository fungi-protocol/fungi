#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

//! Message channels through an external tor daemon.

mod connector;
mod control;
mod listener;
pub mod message_stream;
pub mod onion;
mod socks5;

pub use connector::{ConnectError, Connector, Identity, IdentityBuilder};
pub use control::ControlAuth;
pub use listener::{AcceptError, ListenError, Listener};

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod testing;
