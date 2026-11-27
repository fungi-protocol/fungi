//! Typed in-memory links and connection setup.

use fungi_transport::ConnectionUnlinkability;
use tokio::sync::mpsc;

const CONNECTION_QUEUE_CAPACITY: usize = 8;

/// An in-memory message or connection queue is closed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The other end of the queue has been dropped: sending or connecting finds
    /// no receiver, or receiving or accepting finds no sender and nothing queued.
    #[error("in-memory path closed")]
    Closed,
}

/// Owned sending direction to one in-memory peer.
#[derive(Debug)]
pub struct SendChannel<M> {
    sender: mpsc::Sender<M>,
}

/// Owned receiving direction from one in-memory peer.
#[derive(Debug)]
pub struct RecvChannel<M> {
    receiver: mpsc::Receiver<M>,
}

impl<M: Send> fungi_transport::SendChannel<M> for SendChannel<M> {
    // A queue links messages within the session without exposing a sender identifier.
    type Privacy = ConnectionUnlinkability;
    type SendError = Error;

    async fn send(&mut self, message: M) -> Result<(), Error> {
        self.sender.send(message).await.map_err(|_| Error::Closed)
    }
}

impl<M: Send> fungi_transport::RecvChannel<M> for RecvChannel<M> {
    type RecvError = Error;

    async fn recv(&mut self) -> Result<M, Error> {
        self.receiver.recv().await.ok_or(Error::Closed)
    }
}

/// One endpoint of two crossed, bounded message queues.
pub type Duplex<M = Vec<u8>> = fungi_transport::Duplex<SendChannel<M>, RecvChannel<M>>;

/// Create two connected endpoints with independent bounded queues.
///
/// Each direction buffers `capacity` messages; zero selects one, and capacity
/// above [`tokio::sync::Semaphore::MAX_PERMITS`] selects that maximum.
///
/// Reception is cancellation-safe. A canceled send delivers nothing and loses
/// its message. Dropping the last sender closes reception after buffered
/// messages are drained.
pub fn bidirectional<M: Send>(capacity: usize) -> (Duplex<M>, Duplex<M>) {
    let capacity = capacity.clamp(1, tokio::sync::Semaphore::MAX_PERMITS);
    let (left_sender, right_receiver) = mpsc::channel(capacity);
    let (right_sender, left_receiver) = mpsc::channel(capacity);

    (
        fungi_transport::Duplex::new(
            SendChannel {
                sender: left_sender,
            },
            RecvChannel {
                receiver: left_receiver,
            },
        ),
        fungi_transport::Duplex::new(
            SendChannel {
                sender: right_sender,
            },
            RecvChannel {
                receiver: right_receiver,
            },
        ),
    )
}

/// Address of the single listener associated with a connector.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Addr;

/// Creates links and submits their remote endpoints to a listener.
///
/// Pending endpoints are buffered so construction can finish before acceptance.
/// A full connection queue waits for the listener.
#[derive(Debug)]
pub struct Connector<M = Vec<u8>> {
    capacity: usize,
    incoming: mpsc::Sender<Duplex<M>>,
}

impl<M> Clone for Connector<M> {
    fn clone(&self) -> Self {
        Self {
            capacity: self.capacity,
            incoming: self.incoming.clone(),
        }
    }
}

/// Accepts the remote endpoints created by its connector.
#[derive(Debug)]
pub struct Listener<M = Vec<u8>> {
    incoming: mpsc::Receiver<Duplex<M>>,
}

/// Create a connector and its listener, whose links buffer `capacity`
/// messages in each direction as in [`bidirectional`].
pub fn network<M>(capacity: usize) -> (Connector<M>, Listener<M>) {
    let (incoming, receiver) = mpsc::channel(CONNECTION_QUEUE_CAPACITY);
    (
        Connector { capacity, incoming },
        Listener { incoming: receiver },
    )
}

impl<M: Send> fungi_transport::ChannelBuilder<M> for Connector<M> {
    type Privacy = ConnectionUnlinkability;
    type Input = Addr;
    type Channel = Duplex<M>;
    type BuildError = Error;

    async fn build(&mut self, _address: &Addr) -> Result<Self::Channel, Error> {
        let (local, remote) = bidirectional(self.capacity);
        self.incoming
            .send(remote)
            .await
            .map_err(|_| Error::Closed)?;
        Ok(local)
    }
}

impl<M: Send> fungi_transport::ChannelBuilder<M> for Listener<M> {
    type Privacy = ConnectionUnlinkability;
    type Input = ();
    type Channel = Duplex<M>;
    type BuildError = Error;

    async fn build(&mut self, _input: &()) -> Result<Self::Channel, Error> {
        self.incoming.recv().await.ok_or(Error::Closed)
    }
}
