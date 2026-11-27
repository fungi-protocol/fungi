//! Typed in-memory links.

use fungi_transport::ConnectionUnlinkability;
use tokio::sync::mpsc;

/// An in-memory queue is closed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The other end of the queue has been dropped: sending finds no receiver,
    /// or receiving finds no sender and no buffered message.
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
