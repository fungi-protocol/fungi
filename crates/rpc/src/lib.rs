//! Cap'n Proto RPC between a daemon and its clients, over a Unix socket. The interface is
//! `schema/rpc.capnp`.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

use std::rc::Rc;

use capnp::message::ReaderOptions;
use capnp_rpc::rpc_twoparty_capnp::Side;
use capnp_rpc::twoparty::VatNetwork;
use capnp_rpc::{RpcSystem, new_client_from_rc};
use tokio::io::{AsyncRead, AsyncWrite, duplex};
use tokio::net::UnixStream;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

#[cfg_attr(coverage_nightly, coverage(off))]
pub mod rpc_capnp {
    include!(concat!(env!("OUT_DIR"), "/rpc_capnp.rs"));
}

use rpc_capnp::rpc;

/// The daemon at the other end of `stream`. The connection runs as a local task, so call this
/// inside a [`tokio::task::LocalSet`].
pub fn connect<S>(stream: S) -> rpc::Client
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut rpc_system = rpc_system(stream, Side::Client, None);
    let daemon = rpc_system.bootstrap(Side::Server);
    tokio::task::spawn_local(rpc_system);
    daemon
}

/// Serve `daemon` to the client on `stream` until it hangs up.
pub async fn serve<S, D>(stream: S, daemon: Rc<D>) -> Result<(), capnp::Error>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    D: rpc::Server,
{
    let daemon: rpc::Client = capnp_rpc::new_client_from_rc(daemon);
    rpc_system(stream, Side::Server, Some(daemon.client)).await
}

fn rpc_system<S>(
    stream: S,
    side: Side,
    bootstrap: Option<capnp::capability::Client>,
) -> capnp_rpc::RpcSystem<Side>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (read, write) = tokio::io::split(stream);
    let network = capnp_rpc::twoparty::VatNetwork::new(
        read.compat(),
        write.compat_write(),
        side,
        capnp::message::ReaderOptions::new(),
    );
    capnp_rpc::RpcSystem::new(Box::new(network), bootstrap)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use rpc_capnp::intent;
    use std::cell::Cell;
    use std::rc::Rc;
    use tokio::io::duplex;
    use tokio::task::{LocalSet, spawn_local};

    /// Answers every call with fixed values and counts shutdowns.
    struct FakeDaemon {
        shutdowns: Rc<Cell<u32>>,
    }

    impl rpc::Server for FakeDaemon {
        async fn add_intent(
            self: Rc<Self>,
            params: rpc::AddIntentParams,
            mut results: rpc::AddIntentResults,
        ) -> Result<(), capnp::Error> {
            let params = params.get()?;
            if params.get_amount_sat() == 0 {
                return Err(capnp::Error::failed("amount must be at least 1 sat".into()));
            }
            assert_eq!(params.get_address()?.to_str()?, "bcrt1q");
            results.get().set_id(params.get_amount_sat() / 100);
            Ok(())
        }

        async fn list_intents(
            self: Rc<Self>,
            _: rpc::ListIntentsParams,
            mut results: rpc::ListIntentsResults,
        ) -> Result<(), capnp::Error> {
            let mut intent: intent::Builder = results.get().init_intents(1).get(0);
            intent.set_id(7);
            intent.set_script_pubkey(&[0x51]);
            intent.set_amount_sat(1_000);
            Ok(())
        }

        async fn shutdown(
            self: Rc<Self>,
            _: rpc::ShutdownParams,
            _: rpc::ShutdownResults,
        ) -> Result<(), capnp::Error> {
            self.shutdowns.set(self.shutdowns.get() + 1);
            Ok(())
        }
    }

    /// A client of a [`FakeDaemon`] at the other end of an in-memory duplex stream.
    fn fake_daemon(shutdowns: Rc<Cell<u32>>) -> rpc_capnp::rpc::Client {
        let (client, server) = duplex(1024);
        spawn_local(async move {
            serve(server, Rc::new(FakeDaemon { shutdowns }))
                .await
                .unwrap();
        });
        connect(client)
    }

    #[tokio::test]
    async fn calls_reach_the_daemon_and_carry_its_answers_back() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let shutdowns = std::rc::Rc::new(Cell::new(0));
                let daemon = fake_daemon(shutdowns.clone());

                let mut request = daemon.add_intent_request();
                request.get().set_address("bcrt1q");
                request.get().set_amount_sat(700);
                let response = request.send().promise.await.unwrap();
                assert_eq!(response.get().unwrap().get_id(), 7);

                let response = daemon.list_intents_request().send().promise.await.unwrap();
                let intents = response.get().unwrap().get_intents().unwrap();
                assert_eq!(intents.len(), 1);
                let intent = intents.get(0);
                assert_eq!(intent.get_id(), 7);
                assert_eq!(intent.get_script_pubkey().unwrap(), [0x51]);
                assert_eq!(intent.get_amount_sat(), 1_000);

                daemon.shutdown_request().send().promise.await.unwrap();
                assert_eq!(shutdowns.get(), 1);
            })
            .await;
    }

    #[tokio::test]
    async fn a_daemon_error_reaches_the_client() {
        LocalSet::new()
            .run_until(async {
                let daemon = fake_daemon(Default::default());

                let mut request = daemon.add_intent_request();
                request.get().set_address("bcrt1q");
                request.get().set_amount_sat(0);
                let Err(err) = request.send().promise.await else {
                    panic!("a zero amount is refused");
                };
                assert!(
                    err.to_string().contains("amount must be at least 1 sat"),
                    "{err}"
                );
            })
            .await;
    }

    #[tokio::test]
    async fn serving_ends_when_the_client_hangs_up() {
        let (client, server) = duplex(1024);
        drop(client);

        let shutdowns = Rc::default();
        serve(server, Rc::new(FakeDaemon { shutdowns }))
            .await
            .unwrap();
    }
}