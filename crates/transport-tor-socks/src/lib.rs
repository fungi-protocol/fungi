#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

//! Message channels through an external tor daemon.

mod connector;
pub mod message_stream;
pub mod onion;
mod socks5;

pub use connector::{ConnectError, Connector, Identity, IdentityBuilder};

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod testing;
