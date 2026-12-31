//! Stable releases only. Use the installers shipped in this binary, never a
//! script downloaded at update time. Both verify SHA256SUMS before unpacking.
use std::{path::PathBuf, process::Command, time::Duration};

use anyhow::{Context, Result, ensure};
use semver::Version;

#[derive(serde::Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

fn candidate(bytes: &[u8], current: &Version) -> Result<Option<Version>> {
    let release: Release = serde_json::from_slice(bytes)?;
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let version = Version::parse(
        release
            .tag_name
            .strip_prefix('v')
            .context("Expected a v-prefixed release")?,
    )?;
    Ok(
        (version.pre.is_empty() && version.build.is_empty() && version > *current)
            .then_some(version),
    )
}

pub fn check() -> Result<Option<Version>> {
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .https_only(true)
            .timeout_global(Some(Duration::from_secs(20)))
            .user_agent(concat!("wasabi/", env!("CARGO_PKG_VERSION")))
            .build(),
    );
    let mut response = agent
        .get("https://api.github.com/repos/salman0ansari/wasabi/releases/latest")
        .call()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(2 << 20)
        .read_to_vec()?;
    candidate(&bytes, &Version::parse(env!("CARGO_PKG_VERSION"))?)
}

/// Only replace a recognised per-user install. Package managers, source builds
/// and portable copies must not receive a second installation elsewhere.
fn destination() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    #[cfg(target_os = "linux")]
    {
        let prefix = dirs::home_dir()?.join(".local");
        (exe == prefix.join("bin/wasabi") && prefix.join("lib/wasabi/uninstall.sh").is_file())
            .then_some(prefix)
    }
    #[cfg(target_os = "macos")]
    {
        [
            dirs::home_dir()?.join("Applications"),
            PathBuf::from("/Applications"),
        ]
        .into_iter()
        .find(|dir| exe == dir.join("wasabi.app/Contents/MacOS/wasabi"))
    }
    #[cfg(windows)]
    {
        let dir = dirs::data_local_dir()?.join("Programs/wasabi");
        (exe == dir.join("wasabi.exe").canonicalize().ok()?).then_some(dir)
    }
}

pub fn supported() -> bool {
    destination().is_some()
}

pub fn install(version: &Version) -> Result<()> {
    let dir = destination().context("Use the original installer to update this copy")?;
    ensure!(
        version.pre.is_empty()
            && version.build.is_empty()
            && version > &Version::parse(env!("CARGO_PKG_VERSION"))?,
        "Expected a newer stable release"
    );
    #[cfg(unix)]
    let mut command = {
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            include_str!("../site/install"),
            "wasabi-update",
            "--version",
        ])
        .arg(version.to_string());
        #[cfg(target_os = "linux")]
        cmd.env("PREFIX", dir);
        #[cfg(target_os = "macos")]
        cmd.env("WASABI_APPS", dir);
        cmd
    };
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new(
            PathBuf::from(std::env::var_os("SystemRoot").context("Missing SystemRoot")?)
                .join("System32/WindowsPowerShell/v1.0/powershell.exe"),
        );
        cmd.creation_flags(0x08000000)
            .env("WASABI_PREFIX", dir)
            .env_remove("WASABI_MENU")
            .env("WASABI_INSTALLER", include_str!("../site/install.ps1"))
            .env("WASABI_VERSION", version.to_string())
            .env("WASABI_PARENT", std::process::id().to_string())
            .args(["-NoProfile", "-NonInteractive", "-Command", "$ErrorActionPreference='Stop'; & ([scriptblock]::Create($env:WASABI_INSTALLER)) -Version $env:WASABI_VERSION -WaitForPid $env:WASABI_PARENT"]);
        cmd
    };
    let output = command
        .env_remove("WASABI_DOWNLOADS")
        .env_remove("WASABI_API")
        .output()
        .context("Could not start the installer")?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_newer_stable_release_tags_are_accepted() {
        let current = Version::new(0, 2, 9);
        let check = |tag: &str, draft: bool, prerelease: bool| {
            let json = serde_json::json!({"tag_name":tag, "draft":draft, "prerelease":prerelease});
            candidate(json.to_string().as_bytes(), &current)
        };
        assert_eq!(
            check("v0.2.10", false, false).unwrap(),
            Some(Version::new(0, 2, 10))
        );
        for tag in ["v0.2.8", "v0.2.9", "v0.3.0-beta.1", "v0.3.0+custom"] {
            assert_eq!(check(tag, false, false).unwrap(), None);
        }
        assert_eq!(check("v1.0.0", true, false).unwrap(), None);
        assert_eq!(check("v1.0.0", false, true).unwrap(), None);
        assert!(check("v1.0.0/other", false, false).is_err());
        assert!(check("latest", false, false).is_err());
    }
}
