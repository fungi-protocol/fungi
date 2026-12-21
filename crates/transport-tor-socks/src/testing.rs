use std::time::Duration;

use fungi_transport::tlv::TypedSlice;
use rand::SeedableRng;
use rand::rngs::StdRng;

use crate::onion;

/// The part of a well-formed onion hostname before `.onion`.
pub(crate) const SERVICE: &str = "duckduckgogg42xjoc72x3sjasowoarfbgcmvfimaftt6twagswzczad";

pub(crate) fn addr() -> onion::Addr {
    onion::Addr::new(format!("{SERVICE}.onion"), 9735).unwrap()
}

/// The SOCKS5 replies that select username/password authentication and
/// accept the credentials.
pub(crate) const CREDENTIALS_ACCEPTED: [u8; 4] = [5, 2, 1, 0];

/// The number of bytes a client sends to reach [`addr`]: the greeting, the
/// credentials and the request.
pub(crate) const HANDSHAKE_LEN: usize = 4 + 28 + 69;

/// Returns a seeded RNG, so that a failing test fails the same way again.
pub(crate) fn rng() -> StdRng {
    StdRng::seed_from_u64(0)
}

/// Returns the same onion service key every time.
pub(crate) fn service_key() -> onion::ServiceKey {
    onion::ServiceKey::random(&mut rng())
}

/// Awaits `future`, and panics after 5 seconds instead of waiting on a peer
/// that never writes.
pub(crate) async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .unwrap()
}

pub(crate) fn message(ty: u64, payload: &[u8]) -> TypedSlice<Vec<u8>> {
    TypedSlice {
        ty,
        value: payload.to_vec(),
    }
}
