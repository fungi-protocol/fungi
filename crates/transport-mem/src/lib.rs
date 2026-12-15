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

#[cfg(test)]
mod tests {
    use super::*;
    use fungi_transport::{RecvChannel, SendChannel};
    use std::time::Duration;

    async fn deadline(workflow: impl std::future::Future<Output = ()>) {
        tokio::time::timeout(Duration::from_secs(5), workflow)
            .await
            .expect("in-memory workflow timed out");
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Message(Box<str>);

    #[test]
    fn directions_preserve_connection_unlinkability() {
        let (channel, _) = bidirectional::<Message>(1);
        fn check<S: SendChannel<Message, Privacy = ConnectionUnlinkability>>(_: &S) {}
        check(&channel);
        let (sender, _) = channel.into_parts();
        check(&sender);
    }

    #[tokio::test(start_paused = true)]
    async fn typed_peers_can_be_decomposed_and_recomposed() {
        deadline(async {
            let (left, mut right) = bidirectional(1);
            let (mut sender, mut receiver) = left.into_parts();
            SendChannel::send(&mut sender, Message("request".into()))
                .await
                .unwrap();
            assert_eq!(right.recv().await.unwrap(), Message("request".into()));
            right.send(Message("reply".into())).await.unwrap();
            assert_eq!(
                RecvChannel::recv(&mut receiver).await.unwrap(),
                Message("reply".into())
            );
            let mut left = fungi_transport::Duplex::new(sender, receiver);
            left.send(Message("again".into())).await.unwrap();
            assert_eq!(right.recv().await.unwrap(), Message("again".into()));
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn channels_move_send_only_values_and_owned_payloads() {
        deadline(async {
            let (mut left, mut right) = bidirectional(0);
            left.send(std::cell::Cell::new(7)).await.unwrap();
            assert_eq!(right.recv().await.unwrap().get(), 7);
            let text = String::from("borrowed");
            let (mut left, mut right) = bidirectional(1);
            left.send(text).await.unwrap();
            assert_eq!(right.recv().await.unwrap(), "borrowed");
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn connected_links_report_peer_closure() {
        deadline(async {
            let (left, mut right) = bidirectional::<Vec<u8>>(1);
            drop(left);
            assert!(matches!(right.recv().await, Err(Error::Closed)));
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn sending_after_peer_drop_reports_closure() {
        deadline(async {
            let (mut left, right) = bidirectional(1);
            drop(right);
            assert!(matches!(
                left.send(Message("lost".into())).await,
                Err(Error::Closed)
            ));
        })
        .await;
    }

    #[test]
    fn capacity_is_bounded_to_what_a_queue_supports() {
        const MAX: usize = tokio::sync::Semaphore::MAX_PERMITS;
        for (requested, selected) in [
            (0, 1),
            (3, 3),
            (MAX, MAX),
            (MAX + 1, MAX),
            (usize::MAX, MAX),
        ] {
            let (left, right) = bidirectional::<Message>(requested);
            for channel in [left, right] {
                let (sender, _) = channel.into_parts();
                assert_eq!(sender.sender.max_capacity(), selected, "{requested}");
            }
        }
    }
}
