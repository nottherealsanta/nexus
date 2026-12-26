//! The built `nexus` with nobody reading its stdout.
use std::process::{Command, Stdio};

#[test]
fn a_closed_stdout_ends_the_command_quietly() {
    let home = tempfile::tempdir().expect("tempdir");
    let (reader, writer) = std::io::pipe().expect("pipe");
    drop(reader);
    let done = Command::new(env!("CARGO_BIN_EXE_nexus"))
        .arg("status")
        .env("HOME", home.path())
        .env("NEXUS10_HOME", home.path().join("state"))
        .stdin(Stdio::null())
        .stdout(writer)
        .output()
        .expect("run nexus");
    assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
    assert_eq!(String::from_utf8_lossy(&done.stderr), "");
}
