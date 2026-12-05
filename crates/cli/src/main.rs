use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use fungi_rpc::rpc_capnp::rpc;
use tokio::net::UnixStream;
use tokio::task::LocalSet;
use tokio::time::timeout;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Socket listens on [default: $XDG_RUNTIME_DIR/fungid.sock]
    #[arg(long, global = true)]
    socket: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Queue a payment and print its id
    AddIntent {
        /// Address to pay, on fungid's network
        address: String,
        /// Sats
        amount_sat: u64,
    },
    // TODO: print address not hex spk
    /// Print queued intents, one per line: id, script_pubkey (hex), amount_sat, tab separated
    ListIntents,
    /// Stop the daemon process
    Shutdown,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    // The daemon may queue the payment before the timeout fires; a blind retry would queue it twice.
    let timed_out = match cli.command {
        Command::AddIntent { .. } => {
            "fungid did not answer in time; the intent may still have been queued, check list-intents before retrying"
        }
        _ => "fungid did not answer in time",
    };
    let result = LocalSet::new()
        .run_until(timeout(Duration::from_secs(10), run(cli)))
        .await
        .unwrap_or_else(|_| Err(timed_out.to_owned()));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("fungi-cli: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Where `fungid` listens unless told otherwise: `$XDG_RUNTIME_DIR/fungid.sock`.
fn default_socket_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(|dir| PathBuf::from(dir).join("fungid.sock"))
}

async fn run(cli: Cli) -> Result<(), String> {
    let socket = cli
        .socket
        .or_else(default_socket_path)
        .ok_or("XDG_RUNTIME_DIR is not set; pass --socket")?;
    let stream = UnixStream::connect(&socket)
        .await
        .map_err(|err| match err.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
                format!("{err}; is fungid running? (socket: {})", socket.display())
            }
            _ => err.to_string(),
        })?;
    let daemon = fungi_rpc::connect(stream);

    let output = call(&daemon, cli.command)
        .await
        .map_err(|err| err.to_string())?;
    match io::stdout().write_all(output.as_bytes()) {
        // A closed pipe, e.g `fungi-cli list-intents | head`, is not an error.
        Err(err) if err.kind() != io::ErrorKind::BrokenPipe => Err(err.to_string()),
        _ => Ok(()),
    }
}

/// Run `command` and return what to print.
async fn call(client: &rpc::Client, command: Command) -> Result<String, capnp::Error> {
    // TODO: if we are sticking with tab separated outputs, refactor below to some output creator helper
    Ok(match command {
        Command::AddIntent {
            address,
            amount_sat,
        } => {
            let mut request = client.add_intent_request();
            request.get().set_address(address.as_str());
            request.get().set_amount_sat(amount_sat);
            let response = request.send().promise.await?;
            format!("{}\n", response.get()?.get_id())
        }
        Command::ListIntents => {
            let response = client.list_intents_request().send().promise.await?;
            let mut output = String::new();
            for intent in response.get()?.get_intents()? {
                let script_pubkey: String = intent
                    .get_script_pubkey()?
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                output += &format!(
                    "{}\t{script_pubkey}\t{}\n",
                    intent.get_id(),
                    intent.get_amount_sat()
                );
            }
            output
        }
        Command::Shutdown => {
            client.shutdown_request().send().promise.await?;
            String::new()
        }
    })
}
