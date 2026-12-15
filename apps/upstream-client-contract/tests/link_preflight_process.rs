#![cfg(feature = "closed-link-preflight-host")]
#![forbid(unsafe_code)]

use std::{
    io::{self, Read, Write},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const HOST: &str = env!("CARGO_BIN_EXE_wasabi-closed-link-preflight-host");
const READY: &[u8] = b"WASABI_FIXTURE_PREFLIGHT_V1 READY\n";
const STOP: &[u8] = b"WASABI_FIXTURE_PREFLIGHT_V1 STOP\n";
const STOPPED: &[u8] = b"WASABI_FIXTURE_PREFLIGHT_V1 STOPPED\n";
const LIMIT: Duration = Duration::from_secs(4);
const MAX_OUTPUT: usize = 82;

type Frame = io::Result<Option<Vec<u8>>>;

fn read_frame(input: &mut impl Read) -> Frame {
    let mut frame = Vec::with_capacity(MAX_OUTPUT);
    for _ in 0..MAX_OUTPUT {
        let mut byte = [0];
        if input.read(&mut byte)? == 0 {
            return if frame.is_empty() {
                Ok(None)
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        frame.push(byte[0]);
        if byte[0] == b'\n' {
            return Ok(Some(frame));
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}

struct Instance {
    child: Child,
    input: Option<ChildStdin>,
    output: Receiver<Frame>,
    reader: Option<JoinHandle<()>>,
}

impl Instance {
    fn spawn(executable: &str, args: &[&str]) -> Self {
        let mut child = Command::new(executable)
            .args(args)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let (out, frames) = mpsc::sync_channel(4);
        let reader = thread::spawn(move || {
            loop {
                let frame = read_frame(&mut output);
                let done = !matches!(frame, Ok(Some(_)));
                if out.send(frame).is_err() || done {
                    break;
                }
            }
        });
        Self {
            child,
            input: Some(input),
            output: frames,
            reader: Some(reader),
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        self.input.as_mut().unwrap().write_all(bytes).unwrap();
    }

    fn read(&self) -> Option<Vec<u8>> {
        self.output.recv_timeout(LIMIT).unwrap().unwrap()
    }

    fn wait(&mut self) -> ExitStatus {
        let until = Instant::now() + LIMIT;
        loop {
            if let Some(exit) = self.child.try_wait().unwrap() {
                return exit;
            }
            assert!(
                Instant::now() < until,
                "closed preflight fixture did not exit"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn finish(mut self, expected: Option<i32>) {
        assert_eq!(self.read(), None, "unexpected extra positive frame");
        let status = self.wait();
        if let Some(code) = expected {
            assert_eq!(status.code(), Some(code));
        } else {
            assert!(status.success());
        }
        let mut errors = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .take(129)
            .read_to_string(&mut errors)
            .unwrap();
        if expected.is_none() {
            assert!(errors.is_empty());
        } else {
            assert!(errors.len() < 128, "unexpected verbose diagnostic");
        }
        self.reader.take().unwrap().join().unwrap();
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn preflight(child: &mut Instance, generation: u64) {
    child.send(format!("WASABI_FIXTURE_PREFLIGHT_V1 PREFLIGHT {generation}\n").as_bytes());
    let reply =
        format!("WASABI_FIXTURE_PREFLIGHT_V1 RESULT {generation} NO_SOCKET_OR_LOGIN DENIED\n");
    assert_eq!(child.read().unwrap(), reply.as_bytes());
    assert!(child.child.try_wait().unwrap().is_none());
}

fn open() -> Instance {
    let mut child = Instance::spawn(HOST, &[]);
    assert_eq!(child.read().unwrap(), READY);
    assert!(child.child.try_wait().unwrap().is_none());
    child
}

#[test]
fn actual_closed_client_denies_correlated_generations_then_releases_on_stop() {
    let mut child = open();
    for generation in [7, 9, u64::MAX] {
        preflight(&mut child, generation);
    }
    child.send(STOP);
    assert_eq!(child.read().unwrap(), STOPPED);
    // Parent stdin is intentionally still open here.
    child.finish(None);
}

#[test]
fn actual_child_rejects_replay_and_older_generations_without_positive_result() {
    for replay in [7, 6] {
        let mut child = open();
        preflight(&mut child, 7);
        child.send(format!("WASABI_FIXTURE_PREFLIGHT_V1 PREFLIGHT {replay}\n").as_bytes());
        child.finish(Some(2));
    }
}

#[test]
fn actual_child_distinguishes_clean_eof_from_partial_and_rejects_wrong_scope() {
    let mut clean = open();
    clean.input.take();
    assert_eq!(clean.read().unwrap(), STOPPED);
    clean.finish(None);

    for bad in [
        b"WASABI_FIXTURE_PREFLIGHT_V1 PREFLIGHT 1 child-b\n".as_slice(),
        b"WASABI_FIXTURE_PREFLIGHT_V0 PREFLIGHT 1\n",
        b"WASABI_FIXTURE_PREFLIGHT_V1 LINK\n",
        b"WASABI_FIXTURE_PREFLIGHT_V1 PREFLIGHT 00000000000000000000000000000000000\n",
    ] {
        let mut child = open();
        child.send(bad);
        child.finish(Some(2));
    }
    let mut partial = open();
    partial.send(b"WASABI_FIXTURE_PREFLIGHT_V1 PREFLIGHT 1");
    partial.input.take();
    partial.finish(Some(2));
}

#[test]
fn child_does_not_treat_arguments_as_profile_or_configuration() {
    Instance::spawn(HOST, &["--profile", "must-not-open"]).finish(Some(2));
}

#[cfg(feature = "closed-fixture-host")]
#[test]
fn original_stop_only_host_does_not_accept_new_negotiation_or_preflight() {
    let mut child = Instance::spawn(env!("CARGO_BIN_EXE_wasabi-closed-fixture-host"), &[]);
    assert_eq!(child.read().unwrap(), b"WASABI_FIXTURE_HOST_V1 READY\n");
    child.send(b"WASABI_FIXTURE_PREFLIGHT_V1 PREFLIGHT 1\n");
    child.finish(Some(2));
}
