//! Experimental, control-only companion to the separately pinned closed host.
//! This process observes an inert real Client; it cannot start an account
//! session or carry credentials, pairing payloads, profiles or messages.
#![forbid(unsafe_code)]

use std::io::{self, Read};

#[cfg(not(test))]
use std::{io::Write, process::ExitCode};
use wasabi_upstream_client_contract::link_intent::AttemptGeneration;
#[cfg(not(test))]
use wasabi_upstream_client_contract::link_intent::{
    LinkDisposition, LinkIntent, LinkRefusal, refuse_closed_intent,
};

#[cfg(not(test))]
#[path = "support/closed_fixture.rs"]
mod closed_fixture;

const PREFLIGHT: &[u8] = b"WASABI_FIXTURE_PREFLIGHT_V1 PREFLIGHT ";
const STOP: &[u8] = b"WASABI_FIXTURE_PREFLIGHT_V1 STOP\n";
const MAX_REQUEST: usize = 59;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Control {
    Preflight(AttemptGeneration),
    Stop,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn parse(line: &[u8]) -> io::Result<Control> {
    if line == STOP {
        return Ok(Control::Stop);
    }
    let digits = line
        .strip_prefix(PREFLIGHT)
        .and_then(|body| body.strip_suffix(b"\n"))
        .filter(|digits| {
            digits
                .first()
                .is_some_and(|digit| matches!(*digit, b'1'..=b'9'))
        })
        .ok_or_else(invalid)?;
    let generation = digits
        .iter()
        .try_fold(0_u64, |value, digit| {
            if digit.is_ascii_digit() {
                value.checked_mul(10)?.checked_add(u64::from(*digit - b'0'))
            } else {
                None
            }
        })
        .and_then(AttemptGeneration::new)
        .ok_or_else(invalid)?;
    Ok(Control::Preflight(generation))
}

struct Session {
    last: u64,
}

impl Session {
    fn next(&mut self, input: &mut impl Read) -> io::Result<Control> {
        let mut frame = [0; MAX_REQUEST];
        for index in 0..frame.len() {
            loop {
                match input.read(&mut frame[index..=index]) {
                    Ok(0) if index == 0 => return Ok(Control::Stop),
                    Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(_) => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                }
            }
            if frame[index] == b'\n' {
                let control = parse(&frame[..=index])?;
                if let Control::Preflight(generation) = control {
                    if generation.get() <= self.last {
                        return Err(invalid());
                    }
                    self.last = generation.get();
                }
                return Ok(control);
            }
        }
        // At most MAX_REQUEST bytes are read for any one request; no
        // buffering, recovery, fallback version or resynchronization.
        Err(invalid())
    }
}

#[cfg(not(test))]
fn exchange(
    mut input: impl Read,
    output: &mut impl Write,
    fixture: &closed_fixture::ClosedFixture,
) -> io::Result<()> {
    if !fixture.may_report_closed_preflight() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    output.write_all(b"WASABI_FIXTURE_PREFLIGHT_V1 READY\n")?;
    output.flush()?;
    let mut session = Session { last: 0 };
    while let Control::Preflight(attempt) = session.next(&mut input)? {
        // Authority remains closed before and after sampling the real Client.
        // Do not serialize arbitrary ClientObservation or possible future
        // LinkDisposition variants on this deliberately closed protocol.
        let intent = LinkIntent::Request(attempt);
        let reply = refuse_closed_intent(intent);
        if !fixture.may_report_closed_preflight()
            || !reply.matches(intent)
            || reply.disposition != LinkDisposition::Refused(LinkRefusal::ClosedFixture)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        writeln!(
            output,
            "WASABI_FIXTURE_PREFLIGHT_V1 RESULT {} NO_SOCKET_OR_LOGIN DENIED",
            reply.intent.attempt().get()
        )?;
        output.flush()?;
    }
    Ok(())
}

#[cfg(not(test))]
fn serve(input: impl Read, mut output: impl Write) -> io::Result<()> {
    let fixture = closed_fixture::ClosedFixture::start();
    let control = exchange(input, &mut output, &fixture);
    // Explicit checked teardown also happens on parse/control or write
    // errors. There is no successful STOPPED on an error path.
    fixture.stop();
    control?;
    output.write_all(b"WASABI_FIXTURE_PREFLIGHT_V1 STOPPED\n")?;
    output.flush()
}

#[cfg(not(test))]
fn main() -> ExitCode {
    if std::env::args_os().len() != 1 {
        eprintln!("closed preflight host accepts no arguments");
        return ExitCode::from(2);
    }
    match serve(io::stdin().lock(), io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("closed preflight host rejected its control stream");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(generation: &str) -> Vec<u8> {
        format!("WASABI_FIXTURE_PREFLIGHT_V1 PREFLIGHT {generation}\n").into_bytes()
    }

    #[test]
    fn exact_canonical_decimal_only_including_extremes() {
        for generation in [1, 27, u64::MAX] {
            let bytes = frame(&generation.to_string());
            assert!(bytes.len() <= MAX_REQUEST);
            assert_eq!(
                parse(&bytes).unwrap(),
                Control::Preflight(AttemptGeneration::new(generation).unwrap())
            );
        }
        for token in [
            "0",
            "00",
            "01",
            "",
            " 1",
            "1 ",
            "+1",
            "-1",
            "1\r",
            "1\0",
            "18446744073709551616",
            "fixture:1",
            "१",
        ] {
            assert_eq!(
                parse(&frame(token)).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn reads_no_more_than_one_bounded_frame_and_strict_high_water() {
        let mut session = Session { last: 0 };
        let bytes = [
            frame("8"),
            frame("9"),
            frame("9"),
            frame("2"),
            STOP.to_vec(),
        ]
        .concat();
        let mut input = bytes.as_slice();
        assert_eq!(
            session.next(&mut input).unwrap(),
            Control::Preflight(AttemptGeneration::new(8).unwrap())
        );
        assert_eq!(
            session.next(&mut input).unwrap(),
            Control::Preflight(AttemptGeneration::new(9).unwrap())
        );
        for _ in 0..2 {
            assert_eq!(
                session.next(&mut input).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(session.last, 9);
        }
        assert_eq!(session.next(&mut input).unwrap(), Control::Stop);

        let oversized = [b'X'; MAX_REQUEST + 10];
        let mut input = oversized.as_slice();
        assert_eq!(
            session.next(&mut input).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(input.len(), 10);
    }

    #[test]
    fn rejects_unrecognized_commands_versions_and_incomplete_frames() {
        let mut session = Session { last: 0 };
        for input in [
            b"WASABI_FIXTURE_PREFLIGHT_V0 STOP\n".as_slice(),
            b"WASABI_FIXTURE_PREFLIGHT_V1 LINK\n",
            b"WASABI_FIXTURE_HOST_V1 STOP\n",
            b"WASABI_FIXTURE_PREFLIGHT_V1 PREFLIGHT 3 other\n",
        ] {
            assert_eq!(
                session.next(&mut &input[..]).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        assert_eq!(
            session
                .next(&mut &STOP[..STOP.len() - 1])
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(session.next(&mut &[][..]).unwrap(), Control::Stop);
    }
}
