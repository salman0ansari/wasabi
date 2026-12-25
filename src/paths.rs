//! Where wasabi keeps its files.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

#[derive(Clone, Debug)]
pub struct Paths {
    /// Everything below, for every account.
    pub root: PathBuf,
    /// One folder per account. v1 has a single account called `default`.
    pub account: PathBuf,
    /// WhatsApp protocol state, owned by whatsapp-rust.
    pub wa_db: PathBuf,
    /// wasabi's chats, contacts and messages.
    pub app_db: PathBuf,
}

impl Paths {
    /// The data folder is `~/.local/share/wasabi` (on macOS
    /// `~/Library/Application Support/wasabi`, on Windows
    /// `%LOCALAPPDATA%\wasabi`), or `$WASABI_DATA` if set (handy for a
    /// separate test profile next to the real one).
    pub fn new() -> Paths {
        let root = std::env::var_os("WASABI_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::data_local_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join("wasabi")
            });
        let account = root.join("accounts").join("default");
        Paths {
            wa_db: account.join("whatsapp.db"),
            app_db: account.join("wasabi.db"),
            account,
            root,
        }
    }

    /// Create the account folder readable only by the current user, and
    /// tighten it (and the wasabi folder above it) if it already exists.
    pub fn create_private(&self) -> Result<()> {
        create_private_dir(&self.account)
    }
}

#[cfg(unix)]
fn create_private_dir(account: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(account)
        .context("create account folder")?;
    let mut dir = Some(account);
    for _ in 0..3 {
        let Some(d) = dir else { break };
        std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restrict {}", d.display()))?;
        dir = d.parent();
    }
    Ok(())
}

/// Windows folders take their parent's access list. `%LOCALAPPDATA%` is open
/// to its user (and the system and administrators) alone, so what is made in
/// it is private already. A `WASABI_DATA` elsewhere is only as private as the
/// folder chosen.
#[cfg(windows)]
fn create_private_dir(account: &Path) -> Result<()> {
    std::fs::create_dir_all(account).context("create account folder")
}
