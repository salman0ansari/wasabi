#![forbid(unsafe_code)]

use std::{fs::DirBuilder, io::ErrorKind, os::unix::fs::DirBuilderExt, path::PathBuf};
use wasabi_backend::{Delivery, Outcome, SendText, Store, application::LocalApplication};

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
        return Err(
            "usage: wasabi-backend <fixture-check|app-check> /absolute/private/scratch-profile"
                .into(),
        );
    };
    if command != "fixture-check" && command != "app-check" {
        return Err(
            "only synthetic fixtures are supported; this binary has no accounts or network".into(),
        );
    }
    let path = PathBuf::from(path);
    // The verification entry never adds examples to an existing profile.
    if !path.is_absolute() {
        return Err("a fixture check requires an absolute scratch profile path".into());
    }
    match DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => (),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            return Err("a fixture check requires a fresh scratch profile".into());
        }
        Err(error) => return Err(error.into()),
    }
    if command == "app-check" {
        return check_application(path);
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

fn check_application(path: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let app = LocalApplication::start(path.clone())?;
    app.track_conversation(1, "Example chat")?.wait()?;
    let send = SendText {
        conversation: 1,
        request_key: "app-fixture-1",
        text: "Local application fixture",
        reply_to: None,
        now_ms: 1,
    };
    let id = app.stage_text(send)?.wait()?;
    app.close()?;
    let returned = LocalApplication::start(path)?;
    let rows = returned.page(1, None, 20)?.wait()?;
    if rows.len() != 1
        || rows[0].id != id
        || rows[0].delivery != Delivery::Queued
        || returned.stage_text(send)?.wait()? != id
    {
        return Err("application staging did not survive restart".into());
    }
    returned.close()?;
    println!(
        "local application fixture: reopened one queued message; duplicate intent returned the same ID"
    );
    Ok(())
}
