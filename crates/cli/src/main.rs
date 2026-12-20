#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use bitcoin::address::NetworkUnchecked;
use bitcoin::hashes::Hash;
use bitcoin::{Address, Txid};
use clap::{Parser, Subcommand};
use fungi_rpc::rpc_capnp::rpc;
use tokio::net::UnixStream;
use tokio::task::LocalSet;

#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// Socket fungid listens on [default: $XDG_RUNTIME_DIR/fungi/fungid.sock]
    #[arg(long, global = true)]
    socket: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, PartialEq, Eq, Subcommand)]
enum Command {
    /// Queue a payment to one address and print its id
    AddIntent {
        /// Address to pay, on the same network as fungid
        address: Address<NetworkUnchecked>,
        /// Sats
        amount_sat: u64,
    },
    // TODO: print address not hex spk
    /// Print queued intents, one per line, tab separated: id, spent inputs as txid:vout and
    /// created outputs as script_pubkey (hex):amount_sat, each list comma separated
    ListIntents,
    /// Stop the daemon process
    Shutdown,
}

#[tokio::main(flavor = "current_thread")]
#[cfg_attr(coverage_nightly, coverage(off))]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR");
    let result = LocalSet::new()
        .run_until(run(cli, runtime_dir))
        .await
        .and_then(|output| write_output(&output, &mut io::stdout()));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("fungi-cli: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Run `cli` against the `fungid` at `--socket`, or at the default socket under
/// `runtime_dir`, the value of `$XDG_RUNTIME_DIR`, and return what to print.
async fn run(cli: Cli, runtime_dir: Option<OsString>) -> Result<String, String> {
    let socket = cli
        .socket
        .or_else(|| fungi_rpc::default_socket_path(runtime_dir))
        .ok_or("XDG_RUNTIME_DIR is not set; pass --socket")?;
    let stream = UnixStream::connect(&socket)
        .await
        .map_err(|err| connect_error(&err, &socket))?;
    let (client, _connection) = fungi_rpc::connect(stream);

    call(&client, cli.command)
        .await
        .map_err(|err| err.to_string())
}

/// Write `output` to `out`. A closed pipe, e.g `fungi-cli list-intents | head`, is not an
/// error.
fn write_output(output: &str, out: &mut impl Write) -> Result<(), String> {
    match out.write_all(output.as_bytes()) {
        Err(err) if err.kind() != io::ErrorKind::BrokenPipe => Err(err.to_string()),
        _ => Ok(()),
    }
}

/// What to report when connecting to `socket` fails with `err`.
fn connect_error(err: &io::Error, socket: &Path) -> String {
    let hint = match err.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            "; Failed to connect. Check if the server is running"
        }
        _ => "",
    };
    let err = err.to_string();
    let (first, rest) = err.split_at(err.chars().next().map_or(0, char::len_utf8));
    format!(
        "{}{rest}{hint} (socket: {})",
        first.to_uppercase(),
        socket.display()
    )
}

fn hex<'a>(bytes: impl IntoIterator<Item = &'a u8>) -> String {
    bytes
        .into_iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Run `command` and return what to print.
async fn call(client: &rpc::Client, command: Command) -> Result<String, capnp::Error> {
    // TODO: if we are sticking with tab seperated outputs, refactor below to some output creator helper
    Ok(match command {
        Command::AddIntent {
            address,
            amount_sat,
        } => {
            let mut request = client.add_intent_request();
            // shortcut: the address's network is not checked against fungid's, check it once
            // fungid can report its network.
            let script_pubkey = address.assume_checked().script_pubkey();
            let mut output = request
                .get()
                .init_operation()
                .init_created_outputs(1)
                .get(0);
            output.set_script_pubkey(script_pubkey.as_bytes());
            output.set_amount_sat(amount_sat);
            let response = request.send().promise.await?;
            format!("{}\n", response.get()?.get_id())
        }
        Command::ListIntents => {
            let response = client.list_intents_request().send().promise.await?;
            let mut output = String::new();
            for intent in response.get()?.get_intents()? {
                let operation = intent.get_operation()?;
                let mut inputs = Vec::new();
                for input in operation.get_spent_inputs()? {
                    let txid = Txid::from_slice(input.get_txid()?)
                        .map_err(|err| capnp::Error::failed(err.to_string()))?;
                    inputs.push(format!("{txid}:{}", input.get_vout()));
                }
                let mut outputs = Vec::new();
                for output in operation.get_created_outputs()? {
                    let script_pubkey = hex(output.get_script_pubkey()?);
                    outputs.push(format!("{script_pubkey}:{}", output.get_amount_sat()));
                }
                output += &format!(
                    "{}\t{}\t{}\n",
                    intent.get_id(),
                    inputs.join(","),
                    outputs.join(",")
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

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use clap::error::ErrorKind;
    use fungi_rpc::rpc_capnp::rpc;
    use std::rc::Rc;
    use tokio::net::UnixListener;
    use tokio::task::spawn_local;

    const ADDRESS: &str = "bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080";
    /// `ADDRESS`'s script_pubkey.
    const SCRIPT_PUBKEY: &str = "0014751e76e8199196d454941c45d1b3a323f1433bd6";

    fn address() -> Address<NetworkUnchecked> {
        ADDRESS.parse().unwrap()
    }

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(["fungi-cli"].iter().chain(args))
    }

    #[test]
    fn the_cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn add_intent_takes_an_address_and_an_amount() {
        let cli = parse(&["add-intent", ADDRESS, "1000"]).unwrap();

        assert_eq!(
            cli.command,
            Command::AddIntent {
                address: address(),
                amount_sat: 1_000,
            }
        );
        assert_eq!(cli.socket, None);
    }

    #[test]
    fn an_amount_that_is_not_a_whole_number_of_sats_is_refused() {
        for amount in ["1k", "-1", "0.5"] {
            assert!(parse(&["add-intent", ADDRESS, amount]).is_err(), "{amount}");
        }
    }

    #[test]
    fn add_intent_needs_an_amount() {
        let err = parse(&["add-intent", ADDRESS]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn an_invalid_address_is_refused() {
        let err = parse(&["add-intent", "bcrt1q", "1000"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::ValueValidation);
    }

    #[test]
    fn the_socket_can_follow_the_subcommand() {
        let cli = parse(&["list-intents", "--socket", "/tmp/fungid.sock"]).unwrap();

        assert_eq!(cli.command, Command::ListIntents);
        assert_eq!(cli.socket, Some(PathBuf::from("/tmp/fungid.sock")));
    }

    #[test]
    fn shutdown_takes_no_arguments() {
        assert_eq!(parse(&["shutdown"]).unwrap().command, Command::Shutdown);
        assert!(parse(&["shutdown", "now"]).is_err());
    }

    #[test]
    fn every_connect_error_names_the_socket() {
        let socket = Path::new("/run/fungid.sock");
        let error = |kind| connect_error(&io::Error::from(kind), socket);

        assert_eq!(
            error(io::ErrorKind::NotFound),
            "Entity not found; Failed to connect. Check if the server is running (socket: /run/fungid.sock)"
        );
        assert_eq!(
            error(io::ErrorKind::ConnectionRefused),
            "Connection refused; Failed to connect. Check if the server is running (socket: /run/fungid.sock)"
        );
        assert_eq!(
            error(io::ErrorKind::PermissionDenied),
            "Permission denied (socket: /run/fungid.sock)"
        );
    }

    /// Fails every write with an error of its kind.
    struct FailingWriter(io::ErrorKind);

    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(self.0.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn output_is_written_whole() {
        let mut out = Vec::new();
        assert_eq!(write_output("7\n", &mut out), Ok(()));
        assert_eq!(out, b"7\n");
    }

    #[test]
    fn a_closed_pipe_is_not_an_error() {
        let mut out = FailingWriter(io::ErrorKind::BrokenPipe);
        assert_eq!(write_output("7\n", &mut out), Ok(()));
    }

    #[test]
    fn any_other_write_error_is_reported() {
        let mut out = FailingWriter(io::ErrorKind::PermissionDenied);
        assert_eq!(
            write_output("7\n", &mut out),
            Err("permission denied".to_owned())
        );
    }

    /// Answers every call with fixed values.
    struct FakeDaemon;

    impl rpc::Server for FakeDaemon {
        async fn add_intent(
            self: Rc<Self>,
            params: rpc::AddIntentParams,
            mut results: rpc::AddIntentResults,
        ) -> Result<(), capnp::Error> {
            let operation = params.get()?.get_operation()?;
            assert!(operation.get_spent_inputs()?.is_empty());
            let outputs = operation.get_created_outputs()?;
            assert_eq!(outputs.len(), 1);
            assert_eq!(hex(outputs.get(0).get_script_pubkey()?), SCRIPT_PUBKEY);
            if outputs.get(0).get_amount_sat() == 0 {
                return Err(capnp::Error::failed("amount must be at least 1 sat".into()));
            }
            results.get().set_id(outputs.get(0).get_amount_sat() / 100);
            Ok(())
        }

        async fn list_intents(
            self: Rc<Self>,
            _: rpc::ListIntentsParams,
            mut results: rpc::ListIntentsResults,
        ) -> Result<(), capnp::Error> {
            let mut intents = results.get().init_intents(2);

            // A lone payment.
            let mut intent = intents.reborrow().get(0);
            intent.set_id(7);
            let mut output = intent.init_operation().init_created_outputs(1).get(0);
            output.set_script_pubkey(&[0x51, 0x0a]);
            output.set_amount_sat(1_000);

            // Two coins spent to two outputs.
            let mut intent = intents.get(1);
            intent.set_id(8);
            let mut operation = intent.init_operation();
            let mut inputs = operation.reborrow().init_spent_inputs(2);
            let mut txid = [0; 32];
            txid[0] = 0xab;
            inputs.reborrow().get(0).set_txid(&txid);
            inputs.reborrow().get(0).set_vout(1);
            inputs.reborrow().get(1).set_txid(&txid);
            inputs.get(1).set_vout(2);
            let mut outputs = operation.init_created_outputs(2);
            outputs.reborrow().get(0).set_script_pubkey(&[0x00, 0xff]);
            outputs.reborrow().get(0).set_amount_sat(2_000);
            outputs.reborrow().get(1).set_script_pubkey(&[0x51]);
            outputs.get(1).set_amount_sat(3_000);
            Ok(())
        }

        async fn shutdown(
            self: Rc<Self>,
            _: rpc::ShutdownParams,
            _: rpc::ShutdownResults,
        ) -> Result<(), capnp::Error> {
            Ok(())
        }
    }

    /// What `command` prints against a [`FakeDaemon`].
    async fn output_of(command: Command) -> String {
        let (stream, server) = UnixStream::pair().unwrap();
        spawn_local(fungi_rpc::serve(server, Rc::new(FakeDaemon)));
        let (client, _connection) = fungi_rpc::connect(stream);
        call(&client, command).await.unwrap()
    }

    /// Lists one intent spending a coin whose txid is a byte short.
    struct ShortTxidDaemon;

    impl rpc::Server for ShortTxidDaemon {
        async fn list_intents(
            self: Rc<Self>,
            _: rpc::ListIntentsParams,
            mut results: rpc::ListIntentsResults,
        ) -> Result<(), capnp::Error> {
            let intent = results.get().init_intents(1).get(0);
            let mut inputs = intent.init_operation().init_spent_inputs(1);
            inputs.reborrow().get(0).set_txid(&[0xab; 31]);
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_txid_that_is_not_32_bytes_is_an_error() {
        LocalSet::new()
            .run_until(async {
                let (stream, server) = UnixStream::pair().unwrap();
                spawn_local(fungi_rpc::serve(server, Rc::new(ShortTxidDaemon)));
                let (client, _connection) = fungi_rpc::connect(stream);
                let err = call(&client, Command::ListIntents).await.unwrap_err();
                assert!(err.to_string().contains("31"), "{err}");
            })
            .await;
    }

    #[tokio::test]
    async fn each_command_prints_the_daemons_answer() {
        LocalSet::new()
            .run_until(async {
                let add_intent = Command::AddIntent {
                    address: address(),
                    amount_sat: 700,
                };
                assert_eq!(output_of(add_intent).await, "7\n");
                let txid = format!("{}ab", "00".repeat(31));
                assert_eq!(
                    output_of(Command::ListIntents).await,
                    format!("7\t\t510a:1000\n8\t{txid}:1,{txid}:2\t00ff:2000,51:3000\n")
                );
                assert_eq!(output_of(Command::Shutdown).await, "");
            })
            .await;
    }

    /// Run `args` against a [`FakeDaemon`] at the default socket of a fresh runtime dir named
    /// after `test`.
    async fn run_against_a_fake_daemon(test: &str, args: &[&str]) -> Result<String, String> {
        let runtime_dir =
            std::env::temp_dir().join(format!("fungi-cli-{}-{test}", std::process::id()));
        let socket = fungi_rpc::default_socket_path(Some(runtime_dir.clone().into())).unwrap();
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();

        let result = LocalSet::new()
            .run_until(async {
                spawn_local(async move {
                    let (stream, _) = listener.accept().await.unwrap();
                    fungi_rpc::serve(stream, Rc::new(FakeDaemon)).await
                });
                run(parse(args).unwrap(), Some(runtime_dir.clone().into())).await
            })
            .await;

        std::fs::remove_dir_all(&runtime_dir).unwrap();
        result
    }

    #[tokio::test]
    async fn run_reaches_fungid_at_the_default_socket() {
        assert_eq!(
            run_against_a_fake_daemon("default-socket", &["add-intent", ADDRESS, "700"]).await,
            Ok("7\n".to_owned())
        );
    }

    #[tokio::test]
    async fn run_reports_a_daemon_error() {
        let err = run_against_a_fake_daemon("daemon-error", &["add-intent", ADDRESS, "0"])
            .await
            .unwrap_err();
        assert!(err.contains("amount must be at least 1 sat"), "{err}");
    }

    #[tokio::test]
    async fn run_names_the_socket_it_could_not_reach() {
        let cli = parse(&["--socket", "/nonexistent/fungid.sock", "shutdown"]).unwrap();
        let err = run(cli, None).await.unwrap_err();
        assert!(err.ends_with("(socket: /nonexistent/fungid.sock)"), "{err}");
    }

    #[tokio::test]
    async fn run_without_a_socket_or_runtime_dir_is_an_error() {
        let cli = parse(&["shutdown"]).unwrap();
        assert_eq!(
            run(cli, None).await,
            Err("XDG_RUNTIME_DIR is not set; pass --socket".to_owned())
        );
    }
}
