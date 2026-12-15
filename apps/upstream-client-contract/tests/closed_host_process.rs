#![cfg(feature = "closed-fixture-host")]
#![forbid(unsafe_code)]

use std::{
    io::{Read, Write},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const COMMAND: &str = env!("CARGO_BIN_EXE_wasabi-closed-fixture-host");
const READY: &[u8] = b"WASABI_FIXTURE_HOST_V1 READY\n";
const STOP: &[u8] = b"WASABI_FIXTURE_HOST_V1 STOP\n";
const STOPPED: &[u8] = b"WASABI_FIXTURE_HOST_V1 STOPPED\n";
const LIMIT: Duration = Duration::from_secs(4);
const OUTPUT_BOUND: usize = 128;

struct Reap(Child);

impl Reap {
    fn wait(&mut self) -> ExitStatus {
        let until = Instant::now() + LIMIT;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < until, "fixture child did not exit");
            thread::sleep(Duration::from_millis(2));
        }
    }
}

impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

enum ParentCommand {
    Stop,
    Eof,
    PartialThenEof,
    InvalidKeepPipeOpen,
    LinkKeepPipeOpen,
}

fn read_to_end(source: impl Read) -> Vec<u8> {
    let mut output = Vec::new();
    source
        .take((OUTPUT_BOUND + 1) as u64)
        .read_to_end(&mut output)
        .unwrap();
    assert!(
        output.len() <= OUTPUT_BOUND,
        "non-control output exceeded its cap"
    );
    output
}

fn exercise(command: ParentCommand) -> (ExitStatus, Vec<u8>, Vec<u8>) {
    let mut child = Reap(
        Command::new(COMMAND)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut input = child.0.stdin.take().unwrap();
    let mut output = child.0.stdout.take().unwrap();
    let error_output = child.0.stderr.take().unwrap();

    let (ready_sender, ready) = mpsc::sync_channel(1);
    let (result_sender, result) = mpsc::sync_channel(1);
    let stdout_reader = thread::spawn(move || {
        let mut frame = [0; READY.len()];
        let initial = output.read_exact(&mut frame).map(|()| frame);
        if ready_sender.send(initial).is_ok() {
            let _ = result_sender.send(read_to_end(output));
        }
    });
    assert_eq!(ready.recv_timeout(LIMIT).unwrap().unwrap(), READY);
    // No input was given, so READY is not itself a reason to exit.
    assert!(child.0.try_wait().unwrap().is_none());

    // Declared outside the match to hold the writer open while awaiting exit
    // on the STOP and invalid-command paths, proving neither requires EOF.
    let held_writer = match command {
        ParentCommand::Stop => {
            input.write_all(STOP).unwrap();
            Some(input)
        }
        ParentCommand::Eof => {
            drop(input);
            None
        }
        ParentCommand::PartialThenEof => {
            input.write_all(&STOP[..STOP.len() - 1]).unwrap();
            drop(input);
            None
        }
        ParentCommand::InvalidKeepPipeOpen => {
            input.write_all(b"X").unwrap();
            Some(input)
        }
        ParentCommand::LinkKeepPipeOpen => {
            input.write_all(b"WASABI_FIXTURE_HOST_V1 LINK\n").unwrap();
            Some(input)
        }
    };
    let result = result.recv_timeout(LIMIT).unwrap();
    let status = child.wait();
    drop(held_writer);
    stdout_reader.join().unwrap();
    (status, result, read_to_end(error_output))
}

#[test]
fn actual_child_lives_after_ready_and_releases_on_stop_without_needing_eof() {
    let (exit, output, err) = exercise(ParentCommand::Stop);
    assert!(exit.success());
    assert_eq!(output, STOPPED);
    assert!(err.is_empty());
}

#[test]
fn actual_child_cleanly_releases_on_empty_eof() {
    let (exit, output, err) = exercise(ParentCommand::Eof);
    assert!(exit.success());
    assert_eq!(output, STOPPED);
    assert!(err.is_empty());
}

#[test]
fn actual_child_rejects_partial_and_unrecognized_input_without_false_stop() {
    for command in [
        ParentCommand::PartialThenEof,
        ParentCommand::InvalidKeepPipeOpen,
    ] {
        let (exit, output, err) = exercise(command);
        assert_eq!(exit.code(), Some(2));
        assert!(output.is_empty());
        assert_eq!(err, b"closed fixture host control pipe failed\n");
    }
}

#[test]
fn profile_argument_never_starts_a_fixture() {
    let mut child = Reap(
        Command::new(COMMAND)
            .args(["--profile", "must-not-open"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    assert_eq!(child.wait().code(), Some(2));
    assert!(read_to_end(child.0.stdout.take().unwrap()).is_empty());
    assert_eq!(
        read_to_end(child.0.stderr.take().unwrap()),
        b"closed fixture host accepts no options or arguments\n"
    );
}

#[test]
fn closed_host_process_refuses_link_control_without_acknowledging_it() {
    let (exit, output, error) = exercise(ParentCommand::LinkKeepPipeOpen);
    assert_eq!(exit.code(), Some(2));
    assert!(output.is_empty());
    assert_eq!(error, b"closed fixture host control pipe failed\n");
}
