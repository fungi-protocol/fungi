//! Stored messages let independent peer sessions exchange typed data.

use fungi_transport::{RecvChannel, SendChannel};
use fungi_transport_mem::store_and_forward;

#[derive(Debug)]
struct Message(&'static str);

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let (mut alice_store, mut bob_store) = store_and_forward(1);
    {
        let mut alice = alice_store.connect();
        alice.send(Message("hello bob")).await.unwrap();
    }
    {
        let mut bob = bob_store.connect();
        println!("bob received: {}", bob.recv().await.unwrap().0);
        bob.send(Message("hello alice")).await.unwrap();
    }
    let mut alice = alice_store.connect();
    println!("alice received: {}", alice.recv().await.unwrap().0);
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    /// Runs the example on its own thread, so a peer waiting for a message
    /// that never arrives fails the test instead of hanging it.
    #[test]
    fn peers_exchange_messages_without_overlapping_sessions() {
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            super::main();
            done.send(()).unwrap();
        });

        finished
            .recv_timeout(Duration::from_secs(5))
            .expect("the peers finish their exchange");
    }
}
