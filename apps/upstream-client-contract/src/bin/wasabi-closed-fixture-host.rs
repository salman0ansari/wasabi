//! Explicit control-only opt-in process for the isolated closed Client.
//! This worker never emits message payloads or takes caller-supplied settings.
#![forbid(unsafe_code)]

use std::{
    io::{self, Read, Write},
    process::ExitCode,
};

#[path = "support/closed_fixture.rs"]
mod closed_fixture;

const READY: &[u8] = b"WASABI_FIXTURE_HOST_V1 READY\n";
const STOP: &[u8] = b"WASABI_FIXTURE_HOST_V1 STOP\n";
const STOPPED: &[u8] = b"WASABI_FIXTURE_HOST_V1 STOPPED\n";

fn wait_for_stop(mut input: impl Read) -> io::Result<()> {
    // Consume at most one exact frame. Never buffer an arbitrary line,
    // wait for trailing input after a valid stop, or interpret a payload.
    for (index, expected) in STOP.iter().enumerate() {
        let mut byte = [0];
        loop {
            match input.read(&mut byte) {
                Ok(0) if index == 0 => return Ok(()),
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(_) if byte[0] == *expected => break,
                Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

fn serve(input: impl Read, mut output: impl Write) -> io::Result<()> {
    let client = closed_fixture::ClosedFixture::start();
    let control = output
        .write_all(READY)
        .and_then(|()| output.flush())
        .and_then(|()| wait_for_stop(input));
    // Check real teardown even for bad controls or a lost supervisor pipe.
    // Never write a positive acknowledgement if this verification fails.
    client.stop();
    control?;
    output.write_all(STOPPED)?;
    output.flush()
}

fn main() -> ExitCode {
    if std::env::args_os().len() != 1 {
        eprintln!("closed fixture host accepts no options or arguments");
        return ExitCode::from(2);
    }
    match serve(io::stdin().lock(), io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("closed fixture host control pipe failed");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{STOP, wait_for_stop};
    use std::io::{self, Read};

    struct Limit<'a> {
        text: &'a [u8],
        consumed: usize,
    }

    impl Read for Limit<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            assert_eq!(buf.len(), 1);
            assert!(self.consumed < STOP.len());
            let read = self.text.read(buf)?;
            self.consumed += read;
            Ok(read)
        }
    }

    #[test]
    fn exact_stop_stops_at_the_frame_boundary_without_overread() {
        let mut input = Limit {
            text: b"WASABI_FIXTURE_HOST_V1 STOP\nignored while shutting down",
            consumed: 0,
        };
        wait_for_stop(&mut input).unwrap();
        assert_eq!(input.consumed, STOP.len());
    }

    #[test]
    fn empty_eof_accepted_partial_or_mismatched_frame_inert() {
        wait_for_stop(&[][..]).unwrap();
        assert_eq!(
            wait_for_stop(&STOP[..STOP.len() - 1]).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            wait_for_stop(&b"STATUS\n"[..]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            wait_for_stop(&b"WASABI_FIXTURE_HOST_V1 STOP \n"[..])
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}
