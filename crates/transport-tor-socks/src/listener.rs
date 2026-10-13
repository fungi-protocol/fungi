use std::io;
use std::net::Ipv4Addr;

use fungi_transport::tlv::TypedSlice;
use fungi_transport::{ChannelBuilder, Unspecified};
use rand_core::CryptoRng;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use crate::control::{self, ControlAuth};
use crate::{message_stream, onion};

/// A channel builder that accepts channels at an onion service published
/// through the daemon's control port.
///
/// The service's address follows from its [`ServiceKey`](onion::ServiceKey),
/// and the service lasts as long as the listener. Binding again with the same
/// key, through any daemon, publishes the same address. The daemon forwards
/// the service's connections to a local port that any local process can also
/// reach.
///
/// Once the daemon leaves the control connection, [`ChannelBuilder::build`]
/// fails with [`AcceptError::Departed`].
///
/// [`ChannelBuilder::build`] is cancel safe. Dropping its future accepts no
/// connection and reads nothing from the control connection.
#[derive(Debug)]
pub struct Listener<const N: usize> {
    local: TcpListener,
    addr: onion::Addr,
    /// The daemon removes the service when this connection closes.
    control: BufReader<TcpStream>,
    /// Set once `build` fails with [`AcceptError::Departed`], so that a later
    /// `build` fails whatever the dead connection reports next.
    departed: bool,
}

/// Why [`Listener::bind`] failed.
#[derive(Debug, thiserror::Error)]
pub enum ListenError {
    /// The daemon refused a command, or gave an answer this side cannot use,
    /// such as one that names no service.
    #[error("control port answered: {0}")]
    Refused(String),
    /// The cookie is not the 32 bytes every daemon writes.
    #[error("control cookie is {0} bytes, not 32")]
    CookieLength(usize),
    /// The process on the control port could not prove it knows the cookie, so
    /// it may not be the daemon that wrote the cookie.
    #[error("control port does not know the cookie")]
    UnknownCookie,
    /// The service would have an unusable address, as with virtual port 0.
    #[error("unusable onion address")]
    Addr(#[source] onion::InvalidAddr),
    /// The daemon named a service other than the one of the key, so it is not
    /// publishing that key.
    #[error("daemon named another onion service")]
    OtherService,
    /// Binding the local port failed, or the connection to the daemon failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Why [`ChannelBuilder::build`] failed.
#[derive(Debug, thiserror::Error)]
pub enum AcceptError {
    /// The daemon closed the control connection or wrote to it, or reading
    /// from it failed, so the listener takes the service as gone. Carries the
    /// I/O error that ended the connection, if any. Every later `build` fails
    /// with `Departed(None)`.
    #[error("the daemon left the control connection")]
    Departed(#[source] Option<io::Error>),
    /// Accepting one connection failed. The service remains, so a later
    /// `build` may succeed.
    #[error("accepting a connection failed")]
    Accept(#[source] io::Error),
}

impl<const N: usize> Listener<N> {
    /// Publishes the service of `key` on `virt_port` through the control port
    /// at 127.0.0.1:`control_port`. Its channels carry payloads of at most `N`
    /// bytes. `rng` draws the nonce of cookie authentication.
    ///
    /// The daemon forwards connections to 127.0.0.1, so it must run on this
    /// host. A daemon already publishing the service of `key` refuses it.
    ///
    /// `key` goes to whatever answers on the control port. Cookie
    /// authentication first proves that it knows the cookie. With
    /// [`ControlAuth::Null`] nothing does, so any local process listening on
    /// `control_port` learns the key.
    ///
    /// No step has a deadline. Bound the call from outside; dropping its future
    /// abandons the attempt.
    pub async fn bind(
        control_port: u16,
        auth: &ControlAuth,
        key: &onion::ServiceKey,
        virt_port: u16,
        rng: &mut impl CryptoRng,
    ) -> Result<Self, ListenError> {
        let local = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let local_port = local.local_addr()?.port();

        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, control_port)).await?;
        let mut control = BufReader::new(stream);

        control::authenticate(&mut control, auth, rng).await?;

        let addr = control::add_onion(&mut control, key, virt_port, local_port).await?;

        Ok(Self {
            local,
            addr,
            control,
            departed: false,
        })
    }

    /// Returns the onion address at which peers reach this listener.
    pub fn addr(&self) -> &onion::Addr {
        &self.addr
    }
}

impl<const N: usize> ChannelBuilder<TypedSlice<Vec<u8>>> for Listener<N> {
    type Input = ();
    // Peers reach this side by its own onion address, which identifies it.
    type Privacy = Unspecified;
    type Channel = message_stream::Channel<TcpStream, N>;
    type BuildError = AcceptError;

    async fn build(&mut self, (): &()) -> Result<Self::Channel, AcceptError> {
        if self.departed {
            return Err(AcceptError::Departed(None));
        }

        tokio::select! {
            // A connection still queued must not hide that the daemon left.
            biased;

            // The daemon sends nothing after publishing, so anything it
            // does send, the end of the connection included, means it left.
            // A read of the nonblocking socket does not wait, so a signal
            // cannot interrupt it, and a failed read means the connection
            // is gone too.
            read = self.control.fill_buf() => {
                self.departed = true;

                Err(AcceptError::Departed(read.err()))
            }

            accepted = self.local.accept() => {
                let (stream, _) = accepted.map_err(AcceptError::Accept)?;

                Ok(message_stream::Channel::new(stream, message_stream::to_message))
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::net::SocketAddr;

    use fungi_transport::{ChannelBuilder, RecvChannel, SendChannel};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    use super::{AcceptError, ListenError, Listener};
    use crate::testing::{CREDENTIALS_ACCEPTED, HANDSHAKE_LEN, message, rng, service_key, within};
    use crate::{Connector, ControlAuth, onion};

    /// Answers as a control port that publishes one service.
    ///
    /// Returns its connection, which keeps the service alive, and the local
    /// address the daemon would forward the service to.
    async fn publish(daemon: TcpListener) -> (BufReader<TcpStream>, SocketAddr) {
        let (stream, _) = daemon.accept().await.unwrap();
        let mut control = BufReader::new(stream);
        let mut line = String::new();

        control.read_line(&mut line).await.unwrap();
        control.write_all(b"250 OK\r\n").await.unwrap();

        line.clear();
        control.read_line(&mut line).await.unwrap();

        let target = line.trim_end().rsplit_once(',').unwrap().1;

        let host = service_key().host();
        let id = host.strip_suffix(".onion").unwrap();
        let answer = format!("250-ServiceID={id}\r\n250 OK\r\n");
        control.write_all(answer.as_bytes()).await.unwrap();

        (control, target.parse().unwrap())
    }

    const MAX: usize = 32;

    async fn bound() -> (Listener<MAX>, BufReader<TcpStream>, SocketAddr) {
        let daemon = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let control_port = daemon.local_addr().unwrap().port();
        let mut rng = rng();
        let key = service_key();

        let (listener, (connection, target)) = within(async {
            tokio::join!(
                Listener::<MAX>::bind(control_port, &ControlAuth::Null, &key, 9735, &mut rng),
                publish(daemon)
            )
        })
        .await;

        (listener.unwrap(), connection, target)
    }

    #[tokio::test]
    async fn reports_the_published_address() {
        let (listener, _connection, _) = bound().await;

        assert_eq!(
            listener.addr(),
            &onion::Addr::new(service_key().host(), 9735).unwrap()
        );
    }

    #[tokio::test]
    async fn accepts_what_the_daemon_forwards() {
        let (mut listener, _connection, target) = bound().await;

        let forwarded = async {
            let mut stream = TcpStream::connect(target).await.unwrap();
            stream.write_all(b"\x02\x02hi").await.unwrap();

            let mut answer = [0; 6];
            stream.read_exact(&mut answer).await.unwrap();

            answer
        };

        let accepting = async {
            let mut channel = listener.build(&()).await.unwrap();
            let received = channel.recv().await.unwrap();

            channel.send(message(2, b"pong")).await.unwrap();

            received
        };

        let (answer, received) = within(async { tokio::join!(forwarded, accepting) }).await;

        assert_eq!(received, message(2, b"hi"));
        assert_eq!(&answer, b"\x02\x04pong");
    }

    #[tokio::test]
    async fn the_service_ends_with_the_listener() {
        let (listener, mut connection, _) = bound().await;

        drop(listener);

        let mut rest = String::new();

        assert_eq!(within(connection.read_line(&mut rest)).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn a_departed_daemon_fails_the_next_build() {
        let (mut listener, connection, _) = bound().await;

        drop(connection);

        let error = within(listener.build(&())).await.unwrap_err();

        assert!(matches!(error, AcceptError::Departed(None)));
    }

    #[tokio::test]
    async fn a_reset_control_connection_reports_the_reset() {
        let (mut listener, connection, _) = bound().await;
        let stream = connection.into_inner();
        stream.set_zero_linger().unwrap();

        drop(stream);

        let error = within(listener.build(&())).await.unwrap_err();
        let AcceptError::Departed(Some(error)) = error else {
            panic!("expected the reset, got {error:?}");
        };

        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    }

    /// The connection is queued before the first build, so that the build
    /// chooses between it and the departure.
    #[tokio::test]
    async fn a_queued_connection_does_not_hide_a_departed_daemon() {
        for _ in 0..20 {
            let (mut listener, connection, target) = bound().await;
            drop(connection);
            // Waits until the runtime sees the daemon leave.
            within(listener.control.get_ref().readable()).await.unwrap();

            let _queued = TcpStream::connect(target).await.unwrap();
            // Lets the runtime see the queued connection.
            tokio::task::yield_now().await;

            let error = within(listener.build(&())).await.unwrap_err();

            assert!(matches!(error, AcceptError::Departed(None)));
        }
    }

    #[tokio::test]
    async fn a_departure_is_recorded() {
        let (mut listener, connection, _) = bound().await;
        drop(connection);

        within(listener.build(&())).await.unwrap_err();

        assert!(listener.departed);
    }

    /// A departed listener fails before it looks at the connection, so a
    /// queued connection and a live control connection change nothing.
    #[tokio::test]
    async fn a_departed_listener_accepts_nothing() {
        let (mut listener, _connection, target) = bound().await;
        listener.departed = true;

        let _queued = TcpStream::connect(target).await.unwrap();
        tokio::task::yield_now().await;

        let error = within(listener.build(&())).await.unwrap_err();

        assert!(matches!(error, AcceptError::Departed(None)));
    }

    #[tokio::test]
    async fn an_absent_daemon_fails_the_bind() {
        let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let control_port = unused.local_addr().unwrap().port();
        drop(unused);

        let bound = Listener::<MAX>::bind(
            control_port,
            &ControlAuth::Null,
            &service_key(),
            9735,
            &mut rng(),
        )
        .await;

        assert!(matches!(bound, Err(ListenError::Io(_))));
    }

    /// Stands in for the daemon's SOCKS port: answers one request and joins
    /// the client to `target`.
    async fn forward(proxy: TcpListener, target: SocketAddr) {
        let (mut client, _) = proxy.accept().await.unwrap();
        let mut handshake = [0; HANDSHAKE_LEN];

        client.write_all(&CREDENTIALS_ACCEPTED).await.unwrap();
        client.read_exact(&mut handshake).await.unwrap();
        client
            .write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();

        let mut service = TcpStream::connect(target).await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut client, &mut service).await;
    }

    #[tokio::test]
    async fn a_connector_reaches_a_listener_through_the_daemon() {
        let (mut listener, _connection, target) = bound().await;
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut connector = Connector::<MAX, _>::new(proxy.local_addr().unwrap(), rng());
        let addr = listener.addr().clone();

        let dialing = async {
            let mut channel = connector.build(&addr).await.unwrap();

            channel.send(message(2, b"ping")).await.unwrap();

            channel.recv().await.unwrap()
        };

        let accepting = async {
            let mut channel = listener.build(&()).await.unwrap();
            let received = channel.recv().await.unwrap();

            channel.send(message(2, b"pong")).await.unwrap();

            received
        };

        let (answer, received) = within(async {
            tokio::select! {
                exchanged = async { tokio::join!(dialing, accepting) } => exchanged,
                () = forward(proxy, target) => unreachable!("the proxy outlives the exchange"),
            }
        })
        .await;

        assert_eq!(received, message(2, b"ping"));
        assert_eq!(answer, message(2, b"pong"));
    }
}
