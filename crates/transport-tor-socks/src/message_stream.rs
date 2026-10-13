//! Encoding of bounded length messages as [`tlv`] records in byte streams.
//!
//! A [`Reader`] receives from the read half of a stream and a [`Writer`] sends
//! to the write half. [`Channel`] combines both traits. Although messages are
//! TLV records, they are not considered a TLV stream in the BOLT #1 sense, so
//! the types need not increase and may repeat.

use std::convert::Infallible;
use std::fmt;
use std::io;
use std::marker::PhantomData;

use fungi_transport::reassembly::{Item, LendingIterator, Records, State};
use fungi_transport::tlv::{self, KnownSizeTlv, TypedSlice};
use fungi_transport::{
    Bidirectional, ConnectionUnlinkability, Privacy, RecvChannel, SendChannel, Unspecified,
};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};

use crate::socks5;

/// Copies a record into an owned [`TypedSlice`].
pub(crate) fn to_message(record: TypedSlice<&[u8]>) -> Result<TypedSlice<Vec<u8>>, Infallible> {
    Ok(TypedSlice {
        ty: record.ty,
        value: record.value.to_vec(),
    })
}

/// Receives messages from a byte stream.
///
/// A message payload is at most `N` bytes long. `N` should be the length of
/// the longest message allowed in the protocol. `N` must be at least 18, which
/// is the longest possible length for a TLV header.
///
/// Each read goes into the free part of the parse state's `N`-byte buffer, so
/// at most `N` bytes will be requested, and at most `N` bytes will be buffered
/// at any one time.
///
/// Messages are decoded using a callback function. The TLV values given to this
/// function are borrowed immutably, and the message it returns corresponding to
/// the input is owned.
///
/// `recv` is cancel safe. The only await is the call to `AsyncRead::read`, and
/// all read input will be stored in the buffer and read state. If e.g.
/// `select!` drops a future relating to parsing, so long as the `read`
/// implementation is also cancel safe, no input data will be lost.
pub struct Reader<S, const N: usize, T = TypedSlice<Vec<u8>>, E = Infallible> {
    decode: fn(TypedSlice<&[u8]>) -> Result<T, E>,
    stream: S,
    parse: Parse<N>,
    /// Set once `recv` fails.
    failed: bool,
}

/// Why `recv` failed. Every later `recv` fails with [`RecvError::Closed`].
#[derive(Debug, thiserror::Error)]
pub enum RecvError<E = Infallible> {
    /// A complete record could not be decoded as a message.
    #[error(transparent)]
    Decode(E),
    /// The stream ended between messages, or an earlier `recv` failed. On a
    /// [`Channel`], an earlier `send` may have failed instead, with an error
    /// other than [`SendError::TooLarge`], or its future was dropped while it
    /// was writing.
    #[error("channel closed")]
    Closed,
    /// The peer sent a malformed record or one longer than `N`, or the stream
    /// ended inside a record.
    #[error(transparent)]
    Record(#[from] tlv::Error),
    /// Reading from the stream failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl<S, const N: usize, T, E> Reader<S, N, T, E> {
    /// Wraps `stream`, decoding received records with `decode`.
    pub fn new(stream: S, decode: fn(TypedSlice<&[u8]>) -> Result<T, E>) -> Self {
        Self {
            decode,
            stream,
            parse: Parse::Suspended(State::default()),
            failed: false,
        }
    }
}

/// Shows no message bytes, so a channel can be logged.
///
/// Leaves out the stream, because its own `Debug` may show buffered bytes.
impl<S, const N: usize, T, E> fmt::Debug for Reader<S, N, T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reader")
            .field("max_message_len", &N)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

impl<S, const N: usize, T, E> RecvChannel<T> for Reader<S, N, T, E>
where
    S: AsyncRead + Send + Unpin,
    T: Send,
    E: std::error::Error + Send + Sync + 'static,
{
    type RecvError = RecvError<E>;

    async fn recv(&mut self) -> Result<T, RecvError<E>> {
        if self.failed {
            return Err(RecvError::Closed);
        }

        let message = self.read_message().await;
        self.failed = message.is_err();

        message
    }
}

impl<S: AsyncRead + Unpin, const N: usize, T, E> Reader<S, N, T, E> {
    async fn read_message(&mut self) -> Result<T, RecvError<E>> {
        loop {
            match &mut self.parse {
                Parse::Suspended(state) => {
                    match state.async_read_and_resume(&mut self.stream).await {
                        Ok(Some(records)) => self.parse = Parse::Active(records),
                        Ok(None) => {
                            std::mem::take(state).end()?;
                            return Err(RecvError::Closed);
                        }
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                Parse::Active(records) => {
                    match records.next().expect("records end with Incomplete or Err") {
                        Ok(Item::Record(record)) => {
                            return (self.decode)(record).map_err(RecvError::Decode);
                        }
                        Ok(Item::Incomplete(state)) => self.parse = Parse::Suspended(state),
                        Err(error) => return Err(error.into()),
                    }
                }
            }
        }
    }
}

/// The parse state of a [`Reader`] between calls to `recv`.
enum Parse<const N: usize> {
    /// Waiting for a read, with any partial record in the state.
    Suspended(State<N>),
    /// Holding records of the last read that `recv` has not returned yet.
    Active(Records<'static, N>),
}

/// Sends messages to a byte stream.
///
/// A message is any [`KnownSizeTlv`], with a payload at most `N` bytes long.
/// Each message is written as one [`tlv`] record. `P` is the privacy the
/// writer reports.
///
/// `send` is not cancel safe. Dropping its future while it writes, as
/// `select!` may, can leave part of a record on the stream, so every later
/// `send` fails with [`SendError::Closed`].
pub struct Writer<S, const N: usize, P = Unspecified> {
    stream: S,
    /// Set while `send` writes, and once it fails with an error other than
    /// [`SendError::TooLarge`].
    failed: bool,
    privacy: PhantomData<fn() -> P>,
}

/// Why `send` failed.
#[derive(Debug, thiserror::Error)]
pub enum SendError {
    /// The payload is longer than `max`. Nothing was written, and the writer
    /// stays open.
    #[error("payload exceeds {max} bytes")]
    TooLarge {
        /// The limit, `N`, in bytes.
        max: usize,
    },
    /// An earlier `send` failed with an error other than
    /// [`SendError::TooLarge`], or its future was dropped while it was
    /// writing. On a [`Channel`], an earlier `recv` may have failed instead.
    #[error("channel closed")]
    Closed,
    /// Writing to the stream failed. Every later `send` fails with
    /// [`SendError::Closed`].
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl<S, const N: usize> Writer<S, N, Unspecified> {
    /// Wraps `stream`.
    ///
    /// The privacy is [`Unspecified`], because it depends on where the stream
    /// comes from.
    pub fn new(stream: S) -> Self {
        Self::tagged(stream)
    }
}

impl<S, const N: usize, P> Writer<S, N, P> {
    fn tagged(stream: S) -> Self {
        Self {
            stream,
            failed: false,
            privacy: PhantomData,
        }
    }
}

/// Shows no message bytes, so a writer can be logged.
///
/// Leaves out the stream, because its own `Debug` may show buffered bytes.
impl<S, const N: usize, P> fmt::Debug for Writer<S, N, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Writer")
            .field("max_message_len", &N)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

impl<S, const N: usize, P, M> SendChannel<M> for Writer<S, N, P>
where
    S: AsyncWrite + Send + Unpin,
    P: Privacy,
    M: KnownSizeTlv + Send,
{
    type Privacy = P;
    type SendError = SendError;

    /// Writes `message` as one [`tlv`] record.
    async fn send(&mut self, message: M) -> Result<(), SendError> {
        if self.failed {
            return Err(SendError::Closed);
        }

        if message.value_length() > N {
            return Err(SendError::TooLarge { max: N });
        }

        // A dropped future leaves `failed` set, because part of the record may
        // have been written.
        self.failed = true;
        message.async_encode(&mut self.stream).await?;
        self.flush().await?;
        self.failed = false;

        Ok(())
    }
}

impl<S: AsyncWrite + Unpin, const N: usize, P> Writer<S, N, P> {
    async fn flush(&mut self) -> io::Result<()> {
        loop {
            match self.stream.flush().await {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                flushed => return flushed,
            }
        }
    }
}

/// Sends and receives messages over one byte stream, through a [`Reader`] on
/// its read half and a [`Writer`] on its write half.
///
/// Once `recv` fails, or `send` fails with an error other than
/// [`SendError::TooLarge`] or is dropped while writing, every later call in
/// either direction fails. A failed or dropped `send` may have left part of a
/// message on the stream.
pub struct Channel<S, const N: usize, P = Unspecified, T = TypedSlice<Vec<u8>>, E = Infallible> {
    reader: Reader<ReadHalf<S>, N, T, E>,
    writer: Writer<WriteHalf<S>, N, P>,
}

impl<S, const N: usize, T, E> Channel<S, N, Unspecified, T, E>
where
    S: AsyncRead + AsyncWrite,
{
    /// Wraps `stream`, decoding received records with `decode`.
    ///
    /// The privacy is [`Unspecified`], because it depends on where the stream
    /// comes from.
    pub fn new(stream: S, decode: fn(TypedSlice<&[u8]>) -> Result<T, E>) -> Self {
        Self::tagged(stream, decode)
    }
}

impl<S, const N: usize, T, E> Channel<S, N, ConnectionUnlinkability, T, E>
where
    S: AsyncRead + AsyncWrite,
{
    /// Wraps `stream` like [`Channel::new`]. `stream` must be a tunnel that
    /// `socks5::connect` opened with `isolation`.
    ///
    /// Requiring an [`Isolation`](socks5::Isolation) keeps code without one
    /// from tagging a channel [`ConnectionUnlinkability`], and only an RNG
    /// makes a fresh `Isolation`.
    pub(crate) fn isolated(
        stream: S,
        decode: fn(TypedSlice<&[u8]>) -> Result<T, E>,
        _isolation: &socks5::Isolation,
    ) -> Self {
        Self::tagged(stream, decode)
    }
}

impl<S, const N: usize, P, T, E> Channel<S, N, P, T, E>
where
    S: AsyncRead + AsyncWrite,
{
    /// Wraps `stream` like [`Channel::new`], with privacy `P`.
    fn tagged(stream: S, decode: fn(TypedSlice<&[u8]>) -> Result<T, E>) -> Self {
        let (read, write) = tokio::io::split(stream);

        Self {
            reader: Reader::new(read, decode),
            writer: Writer::tagged(write),
        }
    }
}

/// Shows no message bytes, so a channel can be logged.
impl<S, const N: usize, P, T, E> fmt::Debug for Channel<S, N, P, T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Channel")
            .field("reader", &self.reader)
            .field("writer", &self.writer)
            .finish()
    }
}

impl<S, const N: usize, P, T, E, M> SendChannel<M> for Channel<S, N, P, T, E>
where
    S: AsyncWrite + Send,
    P: Privacy,
    T: Send,
    E: Send,
    M: KnownSizeTlv + Send,
{
    type Privacy = P;
    type SendError = SendError;

    /// Writes `message` as one [`tlv`] record, as [`Writer`] does.
    async fn send(&mut self, message: M) -> Result<(), SendError> {
        if self.reader.failed {
            return Err(SendError::Closed);
        }

        self.writer.send(message).await
    }
}

impl<S, const N: usize, P, T, E> RecvChannel<T> for Channel<S, N, P, T, E>
where
    S: AsyncRead + Send,
    P: Send,
    T: Send,
    E: std::error::Error + Send + Sync + 'static,
{
    type RecvError = RecvError<E>;

    async fn recv(&mut self) -> Result<T, RecvError<E>> {
        if self.writer.failed {
            return Err(RecvError::Closed);
        }

        self.reader.recv().await
    }
}

impl<S, const N: usize, P, T, E, M> Bidirectional<T, M> for Channel<S, N, P, T, E>
where
    S: AsyncRead + AsyncWrite + Send,
    P: Privacy,
    T: Send,
    E: std::error::Error + Send + Sync + 'static,
    M: KnownSizeTlv + Send,
{
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::convert::Infallible;
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use std::time::Duration;

    use fungi_transport::tlv::{self, KnownSizeTlv, TypedSlice};
    use fungi_transport::{Bidirectional, RecvChannel, SendChannel};
    use proptest::prelude::*;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};

    use super::{Channel, Reader, RecvError, SendError, Writer, to_message};

    const MAX: usize = 32;

    fn encode_frame(ty: u64, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        TypedSlice { ty, value: payload }.encode(&mut out).unwrap();
        out
    }

    fn make_message(ty: u64, payload: &[u8]) -> TypedSlice<Vec<u8>> {
        TypedSlice {
            ty,
            value: payload.to_vec(),
        }
    }

    /// Returns a channel and the other end of its stream, which the test
    /// writes to.
    fn open() -> (DuplexStream, Reader<DuplexStream, MAX>) {
        let (peer, stream) = tokio::io::duplex(64);
        (peer, Reader::new(stream, to_message))
    }

    /// A channel reading `bytes` followed by the end of the stream.
    async fn open_with(bytes: &[u8]) -> Reader<DuplexStream, MAX> {
        let (mut peer, stream) = tokio::io::duplex(bytes.len().max(1));
        peer.write_all(bytes).await.unwrap();

        Reader::new(stream, to_message)
    }

    #[tokio::test]
    async fn receives_messages_in_stream_order() {
        let bytes = [
            encode_frame(2, b"first"),
            encode_frame(1, b""),
            encode_frame(253, b"second"),
        ]
        .concat();
        let mut channel = open_with(&bytes).await;

        assert_eq!(channel.recv().await.unwrap(), make_message(2, b"first"));
        assert_eq!(channel.recv().await.unwrap(), make_message(1, b""));
        assert_eq!(channel.recv().await.unwrap(), make_message(253, b"second"));
    }

    #[tokio::test]
    async fn refuses_a_non_minimal_length() {
        let mut channel = open_with(&[0x02, 0xfd, 0x00, 0x01, b'x']).await;

        assert!(matches!(
            channel.recv().await,
            Err(RecvError::Record(tlv::Error::NonMinimal))
        ));
    }

    #[tokio::test]
    async fn stream_end_between_messages_closes() {
        let mut channel = open_with(&encode_frame(2, b"last")).await;

        assert_eq!(channel.recv().await.unwrap(), make_message(2, b"last"));
        assert!(matches!(channel.recv().await, Err(RecvError::Closed)));
    }

    #[tokio::test]
    async fn stream_end_inside_a_message_truncates() {
        let mut channel = open_with(&encode_frame(2, b"cut")[..4]).await;

        assert!(matches!(
            channel.recv().await,
            Err(RecvError::Record(tlv::Error::Truncated))
        ));
    }

    /// A length above the limit fails as soon as the header is read, so a peer
    /// cannot make the receiver wait for, or hold, a payload that long. The
    /// stream stays open, so a `recv` waiting for the payload would time out.
    #[tokio::test(start_paused = true)]
    async fn refuses_a_length_above_the_limit() {
        let (mut peer, mut channel) = open();
        peer.write_all(&[0x02, MAX as u8 + 1]).await.unwrap();

        let received = tokio::time::timeout(Duration::from_secs(1), channel.recv()).await;

        assert!(matches!(
            received,
            Ok(Err(RecvError::Record(tlv::Error::TooLarge {
                len: 33,
                max: MAX
            })))
        ));
    }

    /// After an error the position in the stream is unknown, so the bytes that
    /// follow must not be parsed as a message.
    #[tokio::test]
    async fn yields_nothing_after_a_failure() {
        let bytes = [&[0x02, MAX as u8 + 1][..], &encode_frame(2, b"next")].concat();
        let mut channel = open_with(&bytes).await;

        assert!(matches!(channel.recv().await, Err(RecvError::Record(_))));
        assert!(matches!(channel.recv().await, Err(RecvError::Closed)));
    }

    /// A header cut off at the end of one read is checked once the next read
    /// completes it.
    #[tokio::test(start_paused = true)]
    async fn refuses_a_non_minimal_length_split_across_reads() {
        let (mut peer, mut channel) = open();
        peer.write_all(&[0x02, 0xfd]).await.unwrap();

        let waiting = tokio::time::timeout(Duration::from_millis(1), channel.recv());
        assert!(waiting.await.is_err());

        peer.write_all(&[0x00, 0x01, b'x']).await.unwrap();

        let received = tokio::time::timeout(Duration::from_secs(1), channel.recv()).await;

        assert!(matches!(
            received,
            Ok(Err(RecvError::Record(tlv::Error::NonMinimal)))
        ));
    }

    /// One read can hold several messages and part of the next. Each later
    /// `recv` returns the next one.
    #[tokio::test]
    async fn keeps_the_rest_of_a_read_for_later_messages() {
        let payload = [7; 5];
        let count = 4 * MAX / payload.len();
        let bytes = encode_frame(2, &payload).repeat(count);
        let mut channel = open_with(&bytes).await;

        for _ in 0..count {
            assert_eq!(channel.recv().await.unwrap(), make_message(2, &payload));
        }

        assert!(matches!(channel.recv().await, Err(RecvError::Closed)));
    }

    /// Dropping a waiting `recv`, as `select!` does, loses none of the bytes
    /// already read from the stream.
    #[tokio::test(start_paused = true)]
    async fn canceled_receive_resumes_inside_the_message() {
        let (mut peer, mut channel) = open();

        for byte in encode_frame(2, b"whole") {
            let waiting = tokio::time::timeout(Duration::from_millis(1), channel.recv());
            assert!(waiting.await.is_err());

            peer.write_all(&[byte]).await.unwrap();
        }

        drop(peer);

        assert_eq!(channel.recv().await.unwrap(), make_message(2, b"whole"));
        assert!(matches!(channel.recv().await, Err(RecvError::Closed)));
    }

    /// The `Debug` output shows no message bytes. This holds for bytes the
    /// channel has read and for bytes still waiting in the stream.
    #[tokio::test(start_paused = true)]
    async fn debug_output_omits_message_bytes() {
        let (mut peer, mut channel) = open();
        let secret = encode_frame(2, b"secret");
        peer.write_all(&secret[..5]).await.unwrap();

        let waiting = tokio::time::timeout(Duration::from_millis(1), channel.recv());
        assert!(waiting.await.is_err());

        peer.write_all(&secret[5..]).await.unwrap();

        assert_eq!(
            format!("{channel:?}"),
            "Reader { max_message_len: 32, failed: false, .. }"
        );
    }

    /// A stream whose first read or write fails. Later reads return `bytes`
    /// and then report the end, and later writes take every byte, so a channel
    /// that wrongly retries after the failure ends instead of waiting forever.
    struct FailsOnce {
        error: Option<io::ErrorKind>,
        bytes: &'static [u8],
    }

    impl AsyncRead for FailsOnce {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if let Some(kind) = self.error.take() {
                return Poll::Ready(Err(kind.into()));
            }

            buf.put_slice(std::mem::take(&mut self.bytes));

            Poll::Ready(Ok(()))
        }
    }

    impl AsyncWrite for FailsOnce {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            if let Some(kind) = self.error.take() {
                return Poll::Ready(Err(kind.into()));
            }

            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn failing_once(kind: io::ErrorKind, bytes: &'static [u8]) -> FailsOnce {
        FailsOnce {
            error: Some(kind),
            bytes,
        }
    }

    fn open_failing_once(kind: io::ErrorKind, bytes: &'static [u8]) -> Reader<FailsOnce, MAX> {
        Reader::new(failing_once(kind, bytes), to_message)
    }

    #[tokio::test]
    async fn reports_a_stream_failure() {
        let mut channel = open_failing_once(io::ErrorKind::ConnectionReset, &[]);

        let Err(RecvError::Io(error)) = channel.recv().await else {
            panic!("expected the stream failure");
        };

        assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);

        assert!(matches!(channel.recv().await, Err(RecvError::Closed)));
    }

    /// `Interrupted` means the read should be retried, so it does not fail the
    /// channel.
    #[tokio::test]
    async fn retries_an_interrupted_read() {
        let mut channel = open_failing_once(io::ErrorKind::Interrupted, &[2, 1, b'x']);

        assert_eq!(channel.recv().await.unwrap(), make_message(2, b"x"));
    }

    /// Returns a writer over a duplex pipe of `pipe_len` bytes, and the pipe's
    /// other end.
    fn writing(pipe_len: usize) -> (DuplexStream, Writer<DuplexStream, MAX>) {
        let (peer, stream) = tokio::io::duplex(pipe_len);
        (peer, Writer::new(stream))
    }

    /// Reads `peer` to the end and returns the bytes.
    async fn written(mut peer: DuplexStream) -> Vec<u8> {
        let mut bytes = Vec::new();
        peer.read_to_end(&mut bytes).await.unwrap();
        bytes
    }

    #[tokio::test]
    async fn writes_each_message_as_a_record() {
        let (peer, mut writer) = writing(64);

        writer.send(make_message(2, b"first")).await.unwrap();
        writer.send(make_message(253, b"")).await.unwrap();
        drop(writer);

        assert_eq!(written(peer).await, b"\x02\x05first\xfd\x00\xfd\x00");
    }

    /// Any [`KnownSizeTlv`] is a message, so a borrowed record is sent without
    /// copying it into a `Vec`.
    #[tokio::test]
    async fn sends_a_borrowed_record() {
        let (peer, mut writer) = writing(64);

        writer
            .send(TypedSlice {
                ty: 2,
                value: &b"first"[..],
            })
            .await
            .unwrap();
        drop(writer);

        assert_eq!(written(peer).await, b"\x02\x05first");
    }

    #[tokio::test]
    async fn sends_a_payload_at_the_limit() {
        let (peer, mut writer) = writing(64);
        let payload = [7; MAX];

        writer.send(make_message(2, &payload)).await.unwrap();
        drop(writer);

        assert_eq!(written(peer).await, encode_frame(2, &payload));
    }

    #[tokio::test]
    async fn refuses_a_payload_above_the_limit_and_stays_usable() {
        let (peer, mut writer) = writing(64);

        let refused = writer.send(make_message(2, &[7; MAX + 1])).await;
        writer.send(make_message(2, b"next")).await.unwrap();
        drop(writer);

        assert!(matches!(refused, Err(SendError::TooLarge { max: MAX })));
        assert_eq!(written(peer).await, encode_frame(2, b"next"));
    }

    /// The peer counts the bytes the length announced, so a send dropped part
    /// way through must not be followed by the start of another message.
    #[tokio::test(start_paused = true)]
    async fn canceled_send_closes_the_writer() {
        let (peer, mut writer) = writing(6);

        let blocked = tokio::time::timeout(
            Duration::from_millis(1),
            writer.send(make_message(2, b"abandoned")),
        );

        assert!(blocked.await.is_err());
        assert!(matches!(
            writer.send(make_message(2, b"next")).await,
            Err(SendError::Closed)
        ));
        drop(writer);

        assert_eq!(written(peer).await, encode_frame(2, b"abandoned")[..6]);
    }

    #[test]
    fn debug_output_shows_the_limit_and_state() {
        let (_, writer) = writing(8);

        assert_eq!(
            format!("{writer:?}"),
            "Writer { max_message_len: 32, failed: false, .. }"
        );
    }

    #[tokio::test]
    async fn a_failed_write_fails_every_later_send() {
        let mut writer: Writer<_, MAX> = Writer::new(failing_once(io::ErrorKind::BrokenPipe, &[]));

        let Err(SendError::Io(error)) = writer.send(make_message(2, b"lost")).await else {
            panic!("expected the stream failure");
        };

        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(matches!(
            writer.send(make_message(2, b"next")).await,
            Err(SendError::Closed)
        ));
    }

    /// `Interrupted` means the write should be retried, so it does not fail
    /// the writer.
    #[tokio::test]
    async fn retries_an_interrupted_write() {
        let mut writer: Writer<_, MAX> = Writer::new(failing_once(io::ErrorKind::Interrupted, &[]));

        writer.send(make_message(2, b"x")).await.unwrap();
    }

    /// A stream that takes every write and fails the first flush. Later
    /// flushes succeed, so a `send` that wrongly retries after the failure
    /// ends instead of waiting forever.
    struct FlushFailsOnce(Option<io::ErrorKind>);

    impl AsyncWrite for FlushFailsOnce {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            match self.0.take() {
                Some(kind) => Poll::Ready(Err(kind.into())),
                None => Poll::Ready(Ok(())),
            }
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn flushing(kind: io::ErrorKind) -> Writer<FlushFailsOnce, MAX> {
        Writer::new(FlushFailsOnce(Some(kind)))
    }

    #[tokio::test]
    async fn a_failed_flush_fails_the_send() {
        let mut writer = flushing(io::ErrorKind::BrokenPipe);

        let Err(SendError::Io(error)) = writer.send(make_message(2, b"x")).await else {
            panic!("expected the stream failure");
        };

        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }

    /// `Interrupted` means the flush should be retried, so it does not fail
    /// the writer.
    #[tokio::test]
    async fn retries_an_interrupted_flush() {
        let mut writer = flushing(io::ErrorKind::Interrupted);

        writer.send(make_message(2, b"x")).await.unwrap();
    }

    #[test]
    fn sends_and_receives_through_one_channel() {
        fn assert_bidirectional<C: Bidirectional<TypedSlice<Vec<u8>>, TypedSlice<Vec<u8>>>>() {}

        assert_bidirectional::<Channel<DuplexStream, MAX>>();
    }

    /// A failed write may have left part of a message on the stream, so neither
    /// direction can be trusted afterwards. The stream still holds a whole
    /// message after the failure, so only the failed `send` stops `recv`.
    #[tokio::test]
    async fn a_failed_send_ends_both_directions() {
        let mut channel: Channel<_, MAX> = Channel::new(
            failing_once(io::ErrorKind::BrokenPipe, &[2, 1, b'x']),
            to_message,
        );

        let Err(SendError::Io(error)) = channel.send(make_message(2, b"lost")).await else {
            panic!("expected the stream failure");
        };

        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(matches!(
            channel.send(make_message(2, b"next")).await,
            Err(SendError::Closed)
        ));
        assert!(matches!(channel.recv().await, Err(RecvError::Closed)));
    }

    #[tokio::test]
    async fn a_failed_receive_ends_both_directions() {
        let (mut peer, stream) = tokio::io::duplex(8);
        peer.write_all(&[0x02, MAX as u8 + 1]).await.unwrap();
        peer.shutdown().await.unwrap();
        let mut channel: Channel<_, MAX> = Channel::new(stream, to_message);

        assert!(matches!(
            channel.recv().await,
            Err(RecvError::Record(tlv::Error::TooLarge { .. }))
        ));
        assert!(matches!(
            channel.send(make_message(2, b"next")).await,
            Err(SendError::Closed)
        ));
    }

    /// A payload too large to send writes nothing, so both directions stay
    /// open.
    #[tokio::test]
    async fn a_refused_payload_leaves_the_channel_open() {
        let (mut peer, stream) = tokio::io::duplex(64);
        let mut channel: Channel<_, MAX> = Channel::new(stream, to_message);

        let refused = channel.send(make_message(2, &[7; MAX + 1])).await;
        assert!(matches!(refused, Err(SendError::TooLarge { max: MAX })));
        channel.send(make_message(2, b"out")).await.unwrap();

        peer.write_all(&encode_frame(2, b"in")).await.unwrap();
        peer.shutdown().await.unwrap();
        assert_eq!(channel.recv().await.unwrap(), make_message(2, b"in"));
    }

    #[test]
    fn debug_output_shows_both_halves() {
        let (_, stream) = tokio::io::duplex(8);
        let channel: Channel<_, MAX> = Channel::new(stream, to_message);

        assert_eq!(
            format!("{channel:?}"),
            "Channel { reader: Reader { max_message_len: 32, failed: false, .. }, \
             writer: Writer { max_message_len: 32, failed: false, .. } }"
        );
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Dummy {
        Ping,
        Note { number: u64, text: String },
    }

    #[derive(Debug, thiserror::Error)]
    enum DecodeError {
        #[error(transparent)]
        Tlv(#[from] tlv::Error),
        #[error(transparent)]
        Utf8(#[from] std::str::Utf8Error),
        #[error("invalid dummy message")]
        Invalid,
    }

    // The dummy format has two levels of nested TLVs. Unknown odd fields
    // are ignored; only the final text field is copied into the owned enum.
    fn decode_dummy(record: TypedSlice<&[u8]>) -> Result<Dummy, DecodeError> {
        match record.ty {
            0 if record.value.is_empty() => Ok(Dummy::Ping),

            2 => {
                let mut number = None;
                let mut text = None;

                for field in tlv::Reader::new(record.value) {
                    let field = field?;
                    assert_subslice(record.value, field.value);

                    match field.ty {
                        0 if number.is_none() => {
                            number = Some(u64::from_be_bytes(
                                field.value.try_into().map_err(|_| DecodeError::Invalid)?,
                            ));
                        }

                        2 => {
                            for nested in tlv::Reader::new(field.value) {
                                let nested = nested?;
                                assert_subslice(field.value, nested.value);

                                match nested.ty {
                                    0 if text.is_none() => {
                                        text = Some(std::str::from_utf8(nested.value)?);
                                    }
                                    ty if ty % 2 == 1 => {}
                                    _ => return Err(DecodeError::Invalid),
                                }
                            }
                        }

                        ty if ty % 2 == 1 => {}
                        _ => return Err(DecodeError::Invalid),
                    }
                }

                let number = number.ok_or(DecodeError::Invalid)?;
                let text = text.ok_or(DecodeError::Invalid)?;

                Ok(Dummy::Note {
                    number,
                    text: text.to_owned(),
                })
            }

            _ => Err(DecodeError::Invalid),
        }
    }

    fn assert_subslice(parent: &[u8], child: &[u8]) {
        let start = parent.as_ptr() as usize;
        let child_start = child.as_ptr() as usize;

        assert!(child_start >= start);
        assert!(child_start + child.len() <= start + parent.len());
    }

    fn dummy_note() -> Vec<u8> {
        let metadata = [encode_frame(0, b"hello"), encode_frame(1, b"ignored")].concat();
        let fields = [
            encode_frame(0, &42u64.to_be_bytes()),
            encode_frame(2, &metadata),
        ]
        .concat();

        encode_frame(2, &fields)
    }

    #[tokio::test]
    async fn decodes_nested_slices_into_owned_messages() {
        let bytes = [encode_frame(0, b""), dummy_note(), encode_frame(0, b"")].concat();

        for pipe_len in [bytes.len(), 1] {
            let (mut peer, stream) = tokio::io::duplex(pipe_len);
            let mut channel = Reader::<_, 64, Dummy, DecodeError>::new(stream, decode_dummy);
            let sent = bytes.clone();
            let writer = tokio::spawn(async move { peer.write_all(&sent).await.unwrap() });

            assert_eq!(channel.recv().await.unwrap(), Dummy::Ping);
            assert_eq!(
                channel.recv().await.unwrap(),
                Dummy::Note {
                    number: 42,
                    text: "hello".into()
                }
            );
            assert_eq!(channel.recv().await.unwrap(), Dummy::Ping);
            writer.await.unwrap();
            assert!(matches!(channel.recv().await, Err(RecvError::Closed)));
        }
    }

    #[tokio::test]
    async fn decoding_failure_follows_earlier_messages_and_is_terminal() {
        // A nested TLV announces two bytes but contains only one.
        let malformed = encode_frame(2, &encode_frame(2, &[0, 2, b'x']));
        let bytes = [encode_frame(0, b""), malformed, dummy_note()].concat();
        let mut channel = Reader::<_, 64, Dummy, DecodeError>::new(&bytes[..], decode_dummy);

        assert_eq!(channel.recv().await.unwrap(), Dummy::Ping);
        assert!(matches!(
            channel.recv().await,
            Err(RecvError::Decode(DecodeError::Tlv(tlv::Error::Truncated)))
        ));
        assert!(matches!(channel.recv().await, Err(RecvError::Closed)));
    }

    thread_local! {
        static DECODED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    fn count_decoded(record: TypedSlice<&[u8]>) -> Result<u64, Infallible> {
        DECODED.set(DECODED.get() + 1);
        Ok(record.ty)
    }

    /// One read holds many records, as a peer sending empty records would
    /// produce. `recv` decodes only the record it returns.
    #[tokio::test(flavor = "current_thread")]
    async fn recv_decodes_one_record_per_call() {
        let bytes = encode_frame(1, b"").repeat(32);
        let mut channel = Reader::<_, 64, u64, Infallible>::new(&bytes[..], count_decoded);

        assert_eq!(channel.recv().await.unwrap(), 1);
        assert_eq!(DECODED.get(), 1);
        assert_eq!(channel.recv().await.unwrap(), 1);
        assert_eq!(DECODED.get(), 2);
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn generate_within_limit() -> impl Strategy<Value = Vec<TypedSlice<Vec<u8>>>> {
        let payload = prop::collection::vec(any::<u8>(), 0..=MAX);
        prop::collection::vec(
            (any::<u64>(), payload).prop_map(|(ty, value)| TypedSlice { ty, value }),
            0..8,
        )
    }

    proptest! {
        #[test]
        fn receives_any_messages_within_the_limit(messages in generate_within_limit()) {
            block_on(async {
                let mut bytes = Vec::new();
                tlv::encode(messages.clone(), &mut bytes).unwrap();

                let (mut peer, mut channel) = open();
                let writing = async move { peer.write_all(&bytes).await.unwrap() };

                let receiving = async {
                    for message in &messages {
                        assert_eq!(&channel.recv().await.unwrap(), message);
                    }

                    assert!(matches!(channel.recv().await, Err(RecvError::Closed)));
                };

                tokio::join!(writing, receiving);
            });
        }

        #[test]
        fn what_one_end_sends_the_other_receives(messages in generate_within_limit()) {
            block_on(async {
                let (near, far) = tokio::io::duplex(8);
                let mut sender: Channel<DuplexStream, MAX> = Channel::new(near, to_message);
                let mut receiver: Channel<DuplexStream, MAX> = Channel::new(far, to_message);

                let sent = messages.clone();

                let sending = async move {
                    for message in sent {
                        sender.send(message).await.unwrap();
                    }
                };

                let receiving = async {
                    for message in &messages {
                        assert_eq!(&receiver.recv().await.unwrap(), message);
                    }

                    assert!(matches!(receiver.recv().await, Err(RecvError::Closed)));
                };

                tokio::join!(sending, receiving);
            });
        }

        #[test]
        fn arbitrary_bytes_end_in_a_failure(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
            block_on(async {
                let mut channel = open_with(&bytes).await;

                // Every record takes at least a type and a length from the stream.
                for _ in 0..=bytes.len() / 2 {
                    let Ok(message) = channel.recv().await else {
                        break;
                    };

                    assert!(message.value.len() <= MAX);
                }

                assert!(matches!(channel.recv().await, Err(RecvError::Closed)));
            });
        }
    }
}
