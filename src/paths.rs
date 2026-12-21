//! Where wasabi keeps its files.

use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;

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
    /// The data folder is `~/.local/share/wasabi`, or `$WASABI_DATA` if set
    /// (handy for a separate test profile next to the real one).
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
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.account)
            .context("create account folder")?;
        let mut dir = Some(self.account.as_path());
        for _ in 0..3 {
            let Some(d) = dir else { break };
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("restrict {}", d.display()))?;
            dir = d.parent();
        }
        Ok(())
    }
}
