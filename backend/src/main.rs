#![forbid(unsafe_code)]

use std::{fs::DirBuilder, io::ErrorKind, os::unix::fs::DirBuilderExt, path::PathBuf};
use wasabi_backend::{Delivery, Outcome, SendText, Store};

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("wasabi-backend: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let (Some(command), Some(path), None) = (args.next(), args.next(), args.next()) else {
        return Err("usage: wasabi-backend fixture-check /absolute/private/scratch-profile".into());
    };
    if command != "fixture-check" {
        return Err(
            "only fixture-check is supported; this binary has no accounts or network".into(),
        );
    }
    let path = PathBuf::from(path);
    // The verification entry never adds examples to an existing profile.
    if !path.is_absolute() {
        return Err("fixture-check requires an absolute scratch profile path".into());
    }
    match DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => (),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            return Err("fixture-check requires a fresh scratch profile".into());
        }
        Err(error) => return Err(error.into()),
    }
    let mut store = Store::open(&path)?;
    store.put_conversation(1, "Example chat")?;
    let send = SendText {
        conversation: 1,
        request_key: "fixture-1",
        text: "Local fixture only",
        reply_to: None,
        now_ms: 1,
    };
    let id = store.enqueue_text(send)?;
    let claim = store
        .claim_next(2, 5)?
        .ok_or("expected a pending fixture")?;
    store.finish(claim.token, Outcome::Confirmed, 3)?;
    drop(store);
    let mut store = Store::open(&path)?;
    let rows = store.page(1, None, 20)?;
    if rows.len() != 1
        || rows[0].id != id
        || rows[0].delivery != Delivery::Confirmed
        || store.enqueue_text(send)? != id
        || store.claim_next(4, 5)?.is_some()
    {
        return Err("fixture delivery state did not survive restart".into());
    }
    println!(
        "local fixture: one durable row, one simulated confirmation, no duplicate after reopening"
    );
    Ok(())
}
