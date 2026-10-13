use std::fmt;
use std::io;
use std::net::SocketAddr;

use fungi_transport::tlv::TypedSlice;
use fungi_transport::{ChannelBuilder, ConnectionUnlinkability};
use rand_core::CryptoRng;
use tokio::net::TcpStream;

use crate::{message_stream, onion, socks5};

/// A channel builder that dials onion services through the daemon's SOCKS
/// port.
///
/// The Tor daemon assumed to be handling the SOCKS connection hides the
/// caller's IP address from the onion service, and authenticates the service
/// using the key in the address.
///
/// Each channel gets its own circuit, through random SOCKS credentials, so a
/// service cannot link it to another channel by circuit. Channels opened
/// through one [`Identity`] share their credentials instead.
///
/// If the Tor daemon picks no authentication, as it does when configured
/// with `NoIsolateSOCKSAuth` or `PreferSOCKSNoAuth`, [`ChannelBuilder::build`]
/// fails with [`ConnectError::NotIsolated`]. The daemon's answer does not
/// tell the two apart, and only the second leaves isolation on.
///
/// No step has a deadline. Bound [`ChannelBuilder::build`] from outside;
/// dropping its future abandons the attempt.
pub struct Connector<const N: usize, R> {
    proxy: SocketAddr,
    /// Draws the credentials of each identity.
    rng: R,
}

/// Leaves out the RNG, because its state predicts the credentials.
impl<const N: usize, R> fmt::Debug for Connector<N, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connector")
            .field("proxy", &self.proxy)
            .finish_non_exhaustive()
    }
}

/// Why [`ChannelBuilder::build`] failed.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// The daemon could not reach the onion service. A later attempt may
    /// succeed. Without the `ExtendedErrors` flag on its SOCKS port, the
    /// daemon also reports a missing or wrong client authorization this way.
    #[error("onion service unreachable")]
    Unreachable,
    /// The daemon refused the request for a reason other than the service
    /// being unreachable, such as a missing client authorization when its
    /// SOCKS port has the `ExtendedErrors` flag.
    #[error("proxy refused the connection with reply {code:#04x}")]
    Rejected {
        /// The reply code. RFC 1928, section 6, defines the codes up to `0x08`.
        /// Tor's [SOCKS extensions] define `0xf0` to `0xf7` for onion services.
        ///
        /// [SOCKS extensions]: https://spec.torproject.org/socks-extensions.html#extended-error-codes
        code: u8,
    },
    /// The daemon refused the SOCKS credentials that it isolates circuits by,
    /// or picked no authentication. A daemon picks no authentication when its
    /// SOCKS port has `NoIsolateSOCKSAuth`, which turns isolation off, or
    /// `PreferSOCKSNoAuth`, which leaves it on. Both give the same answer, so
    /// both are refused.
    #[error("proxy does not isolate connections")]
    NotIsolated,
    /// The daemon's answer breaks the SOCKS5 exchange: it is in another
    /// version, it picks a method that was not offered, or the address in its
    /// reply does not parse.
    #[error("unexpected answer from the proxy")]
    Malformed,
    /// The connection to the daemon failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl<const N: usize, R: CryptoRng> Connector<N, R> {
    /// Returns a connector that dials through the SOCKS5h port at `proxy`. Its
    /// channels carry payloads of at most `N` bytes, and `rng` draws their
    /// SOCKS credentials. `rng` must be unpredictable to the service, for
    /// instance seeded from the system.
    pub fn new(proxy: SocketAddr, rng: R) -> Self {
        Self { proxy, rng }
    }

    /// Returns an identity of fresh random SOCKS credentials. Each call returns
    /// a different identity.
    ///
    /// A service cannot link channels of different identities by circuit,
    /// provided the daemon isolates by SOCKS credentials and `rng` is
    /// unpredictable to the service.
    pub fn new_identity(&mut self) -> Identity {
        Identity {
            proxy: self.proxy,
            isolation: socks5::Isolation::random(&mut self.rng),
        }
    }
}

/// One set of SOCKS credentials. Channels opened with it share the
/// credentials, so they may share a circuit, and a service may link them to
/// one another.
///
/// Use one per input and one per output: an identity shared between an input
/// and an output lets the service link them by circuit. A clone is the same
/// identity. The daemon reuses a circuit only while it is alive, so shared
/// credentials do not mean one circuit for good.
#[derive(Clone, Debug)]
pub struct Identity {
    proxy: SocketAddr,
    isolation: socks5::Isolation,
}

impl Identity {
    /// Returns a builder whose channels use this identity and carry payloads
    /// of at most `N` bytes.
    pub fn with_limit<const N: usize>(self) -> IdentityBuilder<N> {
        IdentityBuilder { identity: self }
    }
}

/// A channel builder whose channels use one [`Identity`]. Otherwise
/// [`ChannelBuilder::build`] behaves as for [`Connector`].
#[derive(Clone, Debug)]
pub struct IdentityBuilder<const N: usize> {
    identity: Identity,
}

impl<const N: usize> ChannelBuilder<TypedSlice<Vec<u8>>> for IdentityBuilder<N> {
    type Input = onion::Addr;
    type Privacy = ConnectionUnlinkability;
    type Channel = message_stream::Channel<TcpStream, N, ConnectionUnlinkability>;
    type BuildError = ConnectError;

    async fn build(&mut self, addr: &onion::Addr) -> Result<Self::Channel, ConnectError> {
        let Identity { proxy, isolation } = &self.identity;
        let mut stream = TcpStream::connect(*proxy).await?;
        socks5::connect(&mut stream, addr, isolation).await?;

        Ok(message_stream::Channel::isolated(
            stream,
            message_stream::to_message,
            isolation,
        ))
    }
}

/// Opens each channel through an identity of its own.
impl<const N: usize, R: CryptoRng + Send> ChannelBuilder<TypedSlice<Vec<u8>>> for Connector<N, R> {
    type Input = onion::Addr;
    type Privacy = ConnectionUnlinkability;
    type Channel = message_stream::Channel<TcpStream, N, ConnectionUnlinkability>;
    type BuildError = ConnectError;

    async fn build(&mut self, addr: &onion::Addr) -> Result<Self::Channel, ConnectError> {
        self.new_identity().with_limit::<N>().build(addr).await
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::fmt;

    use fungi_transport::tlv::TypedSlice;
    use fungi_transport::{ChannelBuilder, RecvChannel, SendChannel};
    use rand::rngs::StdRng;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::{ConnectError, Connector};
    use crate::onion;
    use crate::testing::{CREDENTIALS_ACCEPTED, HANDSHAKE_LEN, addr, message, rng, within};

    const MAX: usize = 32;

    #[tokio::test]
    async fn builds_a_channel_over_the_tunnel() {
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut connector = Connector::<MAX, _>::new(proxy.local_addr().unwrap(), rng());

        let service = async {
            let (mut stream, _) = tunnel(&proxy).await;

            let mut sent = [0; 4];
            stream.read_exact(&mut sent).await.unwrap();
            stream.write_all(b"\x02\x04pong").await.unwrap();

            sent
        };

        let client = async {
            let mut channel = connector.build(&addr()).await.unwrap();

            channel.send(message(2, b"hi")).await.unwrap();
            channel.recv().await
        };

        let (sent, received) = within(async { tokio::join!(service, client) }).await;

        assert_eq!(&sent, b"\x02\x02hi");
        assert_eq!(received.unwrap(), message(2, b"pong"));
    }

    /// Accepts one tunnel on `proxy`, and returns its stream and the
    /// handshake the client sent.
    async fn tunnel(proxy: &TcpListener) -> (TcpStream, [u8; HANDSHAKE_LEN]) {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let mut handshake = [0; HANDSHAKE_LEN];

        stream.write_all(&CREDENTIALS_ACCEPTED).await.unwrap();
        stream.read_exact(&mut handshake).await.unwrap();
        stream
            .write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();

        (stream, handshake)
    }

    /// Opens one channel through `builder` and returns the handshake it sent.
    async fn sent_by<B>(proxy: &TcpListener, builder: &mut B) -> [u8; HANDSHAKE_LEN]
    where
        B: ChannelBuilder<TypedSlice<Vec<u8>>, Input = onion::Addr>,
        B::BuildError: fmt::Debug,
    {
        let addr = addr();
        let ((_, handshake), built) =
            within(async { tokio::join!(tunnel(proxy), builder.build(&addr)) }).await;

        built.unwrap();
        handshake
    }

    async fn listening() -> (TcpListener, Connector<MAX, StdRng>) {
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connector = Connector::new(proxy.local_addr().unwrap(), rng());
        (proxy, connector)
    }

    #[tokio::test]
    async fn each_channel_sends_its_own_credentials() {
        let (proxy, mut connector) = listening().await;

        let first = sent_by(&proxy, &mut connector).await;
        let second = sent_by(&proxy, &mut connector).await;

        assert_ne!(first, second);
    }

    #[tokio::test]
    async fn an_identity_sends_the_same_credentials_every_time() {
        let (proxy, mut connector) = listening().await;
        let mut builder = connector.new_identity().with_limit::<MAX>();

        let first = sent_by(&proxy, &mut builder).await;
        let second = sent_by(&proxy, &mut builder).await;

        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn a_clone_is_the_same_identity() {
        let (proxy, mut connector) = listening().await;
        let identity = connector.new_identity();
        let mut clone = identity.clone().with_limit::<MAX>();

        let first = sent_by(&proxy, &mut identity.with_limit::<MAX>()).await;
        let second = sent_by(&proxy, &mut clone).await;

        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn identities_send_different_credentials() {
        let (proxy, mut connector) = listening().await;

        let first = sent_by(&proxy, &mut connector.new_identity().with_limit::<MAX>()).await;
        let second = sent_by(&proxy, &mut connector.new_identity().with_limit::<MAX>()).await;

        assert_ne!(first, second);
    }

    #[test]
    fn debug_leaves_out_the_credentials() {
        let proxy = "127.0.0.1:9050".parse().unwrap();
        let mut connector = Connector::<MAX, _>::new(proxy, rng());
        let identity = connector.new_identity();

        assert_eq!(
            format!("{connector:?}"),
            "Connector { proxy: 127.0.0.1:9050, .. }"
        );
        assert_eq!(
            format!("{identity:?}"),
            "Identity { proxy: 127.0.0.1:9050, isolation: Isolation(..) }"
        );
    }

    #[tokio::test]
    async fn an_absent_proxy_is_a_connection_failure() {
        let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut connector = Connector::<MAX, _>::new(unused.local_addr().unwrap(), rng());
        drop(unused);

        assert!(matches!(
            connector.build(&addr()).await,
            Err(ConnectError::Io(_))
        ));
    }
}
