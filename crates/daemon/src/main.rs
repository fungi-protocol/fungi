//! `fungid`: owns the intent queue, serves Cap'n Proto RPC on a Unix socket and runs one session for
//! as long as it lives. Runs in the foreground; leave supervision to systemd or launchd.

mod session;

use std::cell::Cell;
use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::SystemTime;

use bitcoin::address::NetworkUnchecked;
use bitcoin::{Address, Amount, FeeRate, Network};
use clap::Parser;
use cost_function::intent::{FixedPaymentInstructions, Intent, Outcome};
use cost_function::payoff::PayoffCurve;
use cost_function::queue::{InMemoryQueue, Queue};
use fungi_core::persist::InMemoryPersister;
use fungi_rpc::rpc_capnp::rpc;
use futures::channel::mpsc::{self, UnboundedSender};
use futures::stream;
use tokio::net::UnixListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Notify;
use tokio::task::{LocalSet, spawn_local};
use tracing::{error, info, warn};

use session::{Input, StubChangeAssigner, StubSession, StubUtxos};

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Socket to listen on [default: $XDG_RUNTIME_DIR/fungi/fungid.sock]
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Network that intent addresses must belong to
    #[arg(long, default_value_t = Network::Bitcoin)]
    network: Network,
}

/// What RPC handlers share with the session.
struct Daemon {
    queue: Mutex<InMemoryQueue>,
    plans: UnboundedSender<Input>,
    network: Network,
    /// Set by the `shutdown` call; the daemon stops once that connection closes, so the reply
    /// reaches the client first.
    shutdown_requested: Cell<bool>,
    shutdown: Notify,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    // capnp-rpc's tasks are not `Send`, so every connection runs on this one thread.
    LocalSet::new().run_until(run()).await
}

async fn run() -> ExitCode {
    tracing_subscriber::fmt().with_writer(io::stderr).init();
    let args = Args::parse();

    let Some(socket) = args.socket.or_else(default_socket_path) else {
        error!("XDG_RUNTIME_DIR is not set; pass --socket");
        return ExitCode::FAILURE;
    };
    let listener = match bind(&socket) {
        Ok(listener) => listener,
        Err(err) => {
            error!(socket = %socket.display(), %err, "cannot listen");
            return ExitCode::FAILURE;
        }
    };
    info!(socket = %socket.display(), network = %args.network, "listening");

    // shortcut: the event log only grows; bound it once sessions end or durable storage lands.
    let persister = InMemoryPersister::default();
    let (plans, plan_stream) = mpsc::unbounded();
    let daemon = Rc::new(Daemon {
        queue: Mutex::new(InMemoryQueue::new([])),
        plans,
        network: args.network,
        shutdown_requested: Cell::new(false),
        shutdown: Notify::new(),
    });
    // shortcut: a fixed 1 sat/vB; plug in a feerate estimator once one exists.
    let feerate = FeeRate::from_sat_per_vb(1).expect("1 sat/vB is a valid feerate");
    let session = fungi_driver::run(
        StubSession::new(StubUtxos, StubChangeAssigner, feerate),
        &persister,
        stream::pending(),
        plan_stream,
        session::run_effect,
    );

    let code = tokio::select! {
        _ = session => {
            error!("session ended, which it never should");
            ExitCode::FAILURE
        }
        Err(err) = serve(&listener, &daemon) => {
            error!(%err, "cannot accept connections");
            ExitCode::FAILURE
        }
        result = shutdown_requested(&daemon.shutdown) => match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                error!(%err, "cannot listen for signals");
                ExitCode::FAILURE
            }
        },
    };

    if let Err(err) = fs::remove_file(&socket) {
        warn!(socket = %socket.display(), %err, "cannot remove socket");
    }
    info!("stopped");
    code
}

/// Where `fungid` listens unless told otherwise: `$XDG_RUNTIME_DIR/fungi/fungid.sock`.
fn default_socket_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(|dir| PathBuf::from(dir).join("fungi").join("fungid.sock"))
}

/// Listen on `path`, readable and writable by this user only. Creates missing parent
/// directories, accessible by this user only. Replaces a stale socket left by a daemon that did
/// not stop cleanly, but nothing else.
fn bind(path: &Path) -> io::Result<UnixListener> {
    if let Some(dir) = path.parent() {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_socket() => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "path exists and is not a socket",
            ));
        }
        Ok(_) if std::os::unix::net::UnixStream::connect(path).is_ok() => {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "another fungid is listening",
            ));
        }
        Ok(_) => fs::remove_file(path)?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Serve each connection on its own task, forever. Only failing to accept ends it.
async fn serve(listener: &UnixListener, daemon: &Rc<Daemon>) -> io::Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        let daemon = daemon.clone();
        spawn_local(async move {
            if let Err(err) = fungi_rpc::serve(stream, daemon.clone()).await {
                warn!(%err, "connection failed");
            }
            if daemon.shutdown_requested.get() {
                daemon.shutdown.notify_one();
            }
        });
    }
}

async fn shutdown_requested(notify: &Notify) -> io::Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::select! {
        () = notify.notified() => info!("shutdown requested"),
        _ = terminate.recv() => info!("SIGTERM"),
        _ = interrupt.recv() => info!("SIGINT"),
    }
    Ok(())
}

impl rpc::Server for Daemon {
    async fn add_intent(
        self: Rc<Self>,
        params: rpc::AddIntentParams,
        mut results: rpc::AddIntentResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let id = self
            .queue_intent(params.get_address()?.to_str()?, params.get_amount_sat())
            .map_err(capnp::Error::failed)?;
        results.get().set_id(id);
        Ok(())
    }

    async fn list_intents(
        self: Rc<Self>,
        _: rpc::ListIntentsParams,
        mut results: rpc::ListIntentsResults,
    ) -> Result<(), capnp::Error> {
        let queue = self.queue.lock().expect("lock poisoned");
        let mut intents: Vec<_> = queue.iter().collect();
        intents.sort_by_key(|(id, _)| *id);
        let len = u32::try_from(intents.len()).expect("fewer than 2^32 intents");
        let mut list = results.get().init_intents(len);
        for (index, (id, intent)) in (0..).zip(intents) {
            let Outcome::OutputCreation(payment) = intent.outcome();
            let mut entry = list.reborrow().get(index);
            entry.set_id(id);
            entry.set_script_pubkey(payment.script_pubkey.as_bytes());
            entry.set_amount_sat(payment.amount.to_sat());
        }
        Ok(())
    }

    async fn shutdown(
        self: Rc<Self>,
        _: rpc::ShutdownParams,
        _: rpc::ShutdownResults,
    ) -> Result<(), capnp::Error> {
        self.shutdown_requested.set(true);
        Ok(())
    }
}

impl Daemon {
    /// Queue an intent and hand the session the queue to plan.
    fn queue_intent(&self, address: &str, amount_sat: u64) -> Result<u64, String> {
        let address = address
            .parse::<Address<NetworkUnchecked>>()
            .map_err(|err| err.to_string())?
            .require_network(self.network)
            .map_err(|_| format!("address is not for {}", self.network))?;
        let amount = Amount::from_sat(amount_sat);
        if amount == Amount::ZERO || amount > Amount::MAX_MONEY {
            return Err(format!(
                "amount must be between 1 sat and {}",
                Amount::MAX_MONEY
            ));
        }
        let intent = Intent::new(
            Outcome::OutputCreation(FixedPaymentInstructions {
                script_pubkey: address.script_pubkey(),
                amount,
            }),
            // TODO: replace with a real payoff curve.
            PayoffCurve::new(SystemTime::now(), []).expect("a curve with no breakpoints is valid"),
        );

        // Sending under the lock keeps snapshots in the order intents arrive.
        let mut queue = self.queue.lock().expect("lock poisoned");
        let id = queue.push(intent);
        self.plans
            .unbounded_send(Input::Queue(queue.clone()))
            .expect("the session outlives every request");
        Ok(id)
    }
}
