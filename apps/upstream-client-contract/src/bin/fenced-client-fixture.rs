//! Optional contract crate smoke with a real Client, not a session.
#![forbid(unsafe_code)]

#[path = "support/closed_fixture.rs"]
mod closed_fixture;

fn run_fenced_fixture() -> usize {
    closed_fixture::ClosedFixture::start().stop()
}

#[cfg(not(test))]
fn main() -> std::process::ExitCode {
    if std::env::args_os().len() != 1 {
        eprintln!("fenced-client-fixture accepts no options or arguments");
        return std::process::ExitCode::from(2);
    }
    let tasks = run_fenced_fixture();
    println!(
        "fenced-client fixture passed: {tasks} startup tasks completed; 0 dial attempts; 0 HTTP attempts; Client, memory store and runtime released"
    );
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
#[test]
fn real_public_client_subscribes_and_drops_without_using_host_ports() {
    assert!(run_fenced_fixture() > 0);
}
