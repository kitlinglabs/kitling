//! A `kitling-desktop` built without the `verify` feature must refuse `verify` rather than start
//! the app: `cargo xtask verify` once ran such a binary after a plain build replaced the runner,
//! and it launched a full tray app instead of rendering scenarios.

#![cfg(not(feature = "verify"))]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Long enough for a refusal on a busy machine; a started app never exits on its own.
const REFUSAL_DEADLINE: Duration = Duration::from_secs(20);

#[test]
fn a_binary_without_the_verify_feature_refuses_verify() {
    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("temp home: {error}"));
    let mut child = Command::new(env!("CARGO_BIN_EXE_kitling-desktop"))
        .args(["verify", "--list"])
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|error| panic!("spawn kitling-desktop: {error}"));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() < REFUSAL_DEADLINE => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => break None,
            Err(error) => panic!("wait for kitling-desktop: {error}"),
        }
    };
    let Some(status) = status else {
        let _ = child.kill();
        let _ = child.wait();
        panic!("`kitling-desktop verify` started the app instead of refusing");
    };
    assert_eq!(
        status.code(),
        Some(2),
        "expected a usage refusal, got {status}"
    );
}
