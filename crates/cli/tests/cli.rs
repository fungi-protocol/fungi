//! Runs the `fungi-cli` binary.

use std::process::Command;

#[test]
fn an_unreachable_daemon_fails_naming_the_socket() {
    let output = Command::new(env!("CARGO_BIN_EXE_fungi-cli"))
        .args(["--socket", "/nonexistent/fungid.sock", "shutdown"])
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("fungi-cli: "), "{stderr}");
    assert!(
        stderr.contains("(socket: /nonexistent/fungid.sock)"),
        "{stderr}"
    );
}
