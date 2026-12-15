//! The actual Studio binary with only an explicit closed-fixture diagnostic
//! argument. Every visible file is an owned synthetic process fixture.
#![cfg(target_os = "linux")]

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const ARG: &str = "--closed-inbound-check";
const SUCCESS: &[u8] =
    b"Closed inbound check passed: local fixture stored, replayed, and reopened; no delivery.\n";
const SENTINEL: &[u8] = b"synthetic external directory must not be used";
const FIXTURE_DIRS: [(&str, &str); 7] = [
    ("HOME", "external-home"),
    ("XDG_DATA_HOME", "external-data"),
    ("XDG_CONFIG_HOME", "external-config"),
    ("XDG_CACHE_HOME", "external-cache"),
    ("XDG_RUNTIME_DIR", "external-runtime"),
    ("TMPDIR", "external-tmp"),
    ("PWD", "external-cwd"),
];

struct OwnedEnv(tempfile::TempDir);

impl OwnedEnv {
    fn new() -> Self {
        let env = Self(tempfile::tempdir().unwrap());
        for (_, leaf) in FIXTURE_DIRS {
            let dir = env.0.path().join(leaf);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("sentinel"), SENTINEL).unwrap();
        }
        env
    }

    fn dir(&self, leaf: &str) -> PathBuf {
        self.0.path().join(leaf)
    }

    fn spawn(&self, args: &[OsString]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wasabi-studio"));
        command
            .args(args)
            .current_dir(self.dir("external-cwd"))
            .env_clear()
            // No login, display, provider, user config, external helper or
            // executable search state is part of the diagnostic's input.
            .env("PATH", self.dir("no-executables"))
            .env("RUST_BACKTRACE", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, leaf) in FIXTURE_DIRS {
            command.env(key, self.dir(leaf));
        }

        let mut child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            if child.try_wait().unwrap().is_some() {
                return child.wait_with_output().unwrap();
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let output = child.wait_with_output().unwrap();
                panic!(
                    "closed Studio diagnostic timed out; stdout={:?}, stderr={:?}",
                    output.stdout, output.stderr
                );
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn assert_unchanged(&self) {
        let expected_root: Vec<OsString> = {
            let mut names: Vec<_> = FIXTURE_DIRS
                .into_iter()
                .map(|(_, leaf)| OsString::from(leaf))
                .collect();
            names.sort_unstable();
            names
        };
        assert_eq!(entries(self.0.path()), expected_root);
        for (_, leaf) in FIXTURE_DIRS {
            let dir = self.dir(leaf);
            assert_eq!(entries(&dir), [OsString::from("sentinel")]);
            assert_eq!(fs::read(dir.join("sentinel")).unwrap(), SENTINEL);
        }
    }
}

fn entries(path: &Path) -> Vec<OsString> {
    let mut items: Vec<_> = fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    items.sort_unstable();
    items
}

#[test]
fn closed_inbound_is_explicit_local_and_never_accepts_an_external_profile_argument() {
    let env = OwnedEnv::new();
    let rejects = [
        vec![
            OsString::from(ARG),
            env.dir("external-data").into_os_string(),
        ],
        vec![
            OsString::from(ARG),
            OsString::from("--offline-workspace"),
            env.dir("external-home").into_os_string(),
        ],
        vec![
            OsString::from(ARG),
            OsString::from("synthetic-external-source"),
        ],
        vec![OsString::from("--closed-inbound-check=synthetic-target")],
    ];
    for args in rejects {
        let output = env.spawn(&args);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
        env.assert_unchanged();
    }

    let help = env.spawn(&[OsString::from("--help")]);
    assert!(help.status.success());
    assert!(!String::from_utf8_lossy(&help.stdout).contains(ARG));
    env.assert_unchanged();

    let output = env.spawn(&[OsString::from(ARG)]);
    assert!(
        output.status.success(),
        "diagnostic rejected its fixed invocation: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, SUCCESS);
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
    env.assert_unchanged();
}

#[test]
fn closed_outbound_uses_the_actual_composer_without_external_arguments_or_state() {
    const OUTBOUND: &str = "--closed-outbound-check";
    const DONE: &[u8] = b"Closed outbound check passed: local fixture settled and reopened; no provider delivery.\n";

    let env = OwnedEnv::new();
    let rejects = [
        vec![
            OsString::from(OUTBOUND),
            env.dir("external-data").into_os_string(),
        ],
        vec![
            OsString::from(OUTBOUND),
            OsString::from("--target"),
            OsString::from("synthetic-external-target"),
        ],
        vec![
            OsString::from(OUTBOUND),
            OsString::from("synthetic-external-payload"),
        ],
        vec![OsString::from("--closed-outbound-check=synthetic-target")],
        vec![
            OsString::from("--offline-workspace"),
            env.dir("external-home").into_os_string(),
            OsString::from(OUTBOUND),
        ],
    ];
    for args in rejects {
        let output = env.spawn(&args);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
        env.assert_unchanged();
    }

    let help = env.spawn(&[OsString::from("--help")]);
    assert!(help.status.success());
    assert!(!String::from_utf8_lossy(&help.stdout).contains(OUTBOUND));
    env.assert_unchanged();

    let output = env.spawn(&[OsString::from(OUTBOUND)]);
    assert!(
        output.status.success(),
        "closed outbound check failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, DONE);
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
    env.assert_unchanged();
}
