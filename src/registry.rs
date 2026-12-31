//! The plugin registry: an index of plugins anyone can install.
//!
//! The index is `registry/index.toml` in wasabi's repository. Each entry is
//! a plugin's manifest plus where to download its component and the
//! component's SHA-256, which is checked before anything is written.
//! `WASABI_REGISTRY` points wasabi at another index: an https URL or a
//! local file, handy while writing a plugin. A relative `wasm` is read
//! from beside the index.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::model::ComposeKind;
use crate::plugins::{Manifest, Permission, plugins_dir};

const DEFAULT_INDEX: &str =
    "https://raw.githubusercontent.com/salman0ansari/wasabi/main/registry/index.toml";
/// The largest component wasabi will download.
const WASM_LIMIT: u64 = 32 << 20;
const INDEX_LIMIT: u64 = 2 << 20;

/// One plugin in the index.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Entry {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub permissions: Vec<Permission>,
    #[serde(default)]
    pub network: Vec<String>,
    #[serde(default)]
    pub panel: Option<String>,
    #[serde(default)]
    pub compose: Vec<ComposeKind>,
    /// Where the component is: an https URL, or a path beside the index.
    pub wasm: String,
    /// Its SHA-256, in hex.
    pub sha256: String,
}

/// plugin.toml as written for an installed plugin.
#[derive(Serialize)]
struct ManifestFile<'a> {
    id: &'a str,
    name: &'a str,
    version: &'a str,
    description: &'a str,
    permissions: &'a [Permission],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    network: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    panel: &'a Option<String>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    compose: &'a [ComposeKind],
}

#[derive(Deserialize)]
struct Index {
    #[serde(default, rename = "plugin")]
    plugins: Vec<Entry>,
}

/// Where the index is read from.
pub fn location() -> String {
    std::env::var("WASABI_REGISTRY")
        .ok()
        .filter(|l| !l.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_INDEX.to_owned())
}

/// The plugins on offer. Entries that don't make a valid manifest are
/// left out.
pub fn fetch(location: &str) -> Result<Vec<Entry>> {
    let text =
        String::from_utf8(get(location, INDEX_LIMIT, &mut |_| {})?).context("index isn't text")?;
    parse(&text)
}

fn parse(text: &str) -> Result<Vec<Entry>> {
    let index: Index = toml::from_str(text).context("unreadable index")?;
    Ok(index
        .plugins
        .into_iter()
        .filter(
            |e| match manifest_text(e).and_then(|t| Manifest::parse(&t)) {
                Ok(_) => true,
                Err(err) => {
                    log::warn!("registry: skipping {}: {err:#}", e.id);
                    false
                }
            },
        )
        .collect())
}

fn manifest_text(e: &Entry) -> Result<String> {
    Ok(toml::to_string(&ManifestFile {
        id: &e.id,
        name: &e.name,
        version: &e.version,
        description: &e.description,
        permissions: &e.permissions,
        network: &e.network,
        panel: &e.panel,
        compose: &e.compose,
    })?)
}

/// Download, check and install a plugin, replacing an older copy. It
/// starts off: turning it on grants what it asks for.
pub fn install(location: &str, entry: &Entry, progress: impl FnMut(String)) -> Result<()> {
    install_into(&plugins_dir(), location, entry, progress)
}

fn install_into(
    root: &Path,
    location: &str,
    entry: &Entry,
    mut progress: impl FnMut(String),
) -> Result<()> {
    let manifest = manifest_text(entry)?;
    Manifest::parse(&manifest)?;
    let wasm = get(&beside(location, &entry.wasm), WASM_LIMIT, &mut progress)?;
    progress("Verifying checksum…".into());
    let digest: String = Sha256::digest(&wasm)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    ensure!(
        digest.eq_ignore_ascii_case(entry.sha256.trim()),
        "the download doesn't match the registry's checksum"
    );
    progress("Installing files…".into());
    std::fs::create_dir_all(root)?;
    // Write beside the final folder, then swap it in.
    let staging = root.join(format!(".{}.installing", entry.id));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    std::fs::write(staging.join("plugin.toml"), manifest)?;
    std::fs::write(staging.join("plugin.wasm"), wasm)?;
    let target = root.join(&entry.id);
    let old = root.join(format!(".{}.old", entry.id));
    let _ = std::fs::remove_dir_all(&old);
    if target.exists() {
        std::fs::rename(&target, &old)?;
    }
    std::fs::rename(&staging, &target)?;
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Delete an installed plugin's folder.
pub fn remove(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty() && !id.contains(['/', '\\', '.']),
        "bad plugin id"
    );
    std::fs::remove_dir_all(plugins_dir().join(id))?;
    Ok(())
}

/// `wasm` read relative to the index, unless it's a full URL or path.
fn beside(location: &str, wasm: &str) -> String {
    if wasm.starts_with("https://") || wasm.starts_with('/') {
        return wasm.to_owned();
    }
    if location.starts_with("https://") {
        return match url::Url::parse(location).and_then(|u| u.join(wasm)) {
            Ok(u) => u.to_string(),
            Err(_) => wasm.to_owned(),
        };
    }
    Path::new(location)
        .parent()
        .unwrap_or(Path::new("."))
        .join(wasm)
        .to_string_lossy()
        .into_owned()
}

/// Read a URL (https only) or a local file, up to `limit` bytes.
fn get(location: &str, limit: u64, progress: &mut impl FnMut(String)) -> Result<Vec<u8>> {
    if location.starts_with("http://") {
        bail!("the registry must use https");
    }
    if !location.starts_with("https://") {
        let path = PathBuf::from(location);
        let len = std::fs::metadata(&path)
            .with_context(|| format!("can't read {}", path.display()))?
            .len();
        ensure!(len <= limit, "{} is too large", path.display());
        return download(std::fs::File::open(path)?, Some(len), limit, progress);
    }
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .https_only(true)
            .timeout_global(Some(Duration::from_secs(60)))
            .user_agent("wasabi")
            .build(),
    );
    let mut response = agent
        .get(location)
        .call()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let total = response.body().content_length();
    download(response.body_mut().as_reader(), total, limit, progress)
}

fn download(
    mut input: impl std::io::Read,
    total: Option<u64>,
    limit: u64,
    progress: &mut impl FnMut(String),
) -> Result<Vec<u8>> {
    ensure!(total.is_none_or(|n| n <= limit), "Download too large");
    let mut data = Vec::new();
    let mut chunk = [0u8; 16384];
    let mut last = None;
    loop {
        let n = input.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        let size = (data.len() + n) as u64;
        ensure!(size <= limit, "Download too large");
        data.extend_from_slice(&chunk[..n]);
        // Limit redraws even if the server sends many small chunks.
        let step = match total {
            Some(len) if len > 0 => size * 100 / len,
            _ => size / (128 * 1024),
        };
        if last != Some(step) {
            last = Some(step);
            progress(if total.is_some() {
                format!("Downloading… {}%", step.min(100))
            } else {
                format!("Downloading… {} KiB", size.div_ceil(1024))
            });
        }
    }
    ensure!(
        total.is_none_or(|n| n == data.len() as u64),
        "Incomplete download"
    );
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(sha: &str) -> String {
        format!(
            r#"
            [[plugin]]
            id = "demo"
            name = "Demo"
            version = "1.0.0"
            permissions = ["ui", "send"]
            panel = "Demo"
            compose = ["list"]
            wasm = "demo.wasm"
            sha256 = "{sha}"

            [[plugin]]
            id = "Bad Id"
            name = "Broken"
            wasm = "x.wasm"
            sha256 = "00"
            "#
        )
    }

    #[test]
    fn streams_without_a_length_still_obey_the_limit() {
        let mut status = String::new();
        let bytes = &b"demo"[..];
        assert_eq!(
            download(bytes, None, 4, &mut |s| status = s).unwrap(),
            bytes
        );
        assert_eq!(status, "Downloading… 1 KiB");
        assert!(download(bytes, None, 3, &mut |_| {}).is_err());
        assert!(download(bytes, Some(5), 5, &mut |_| {}).is_err());
    }

    #[test]
    fn installs_only_what_matches_its_checksum() {
        let dir = tempfile::tempdir().unwrap();
        let wasm = b"not really wasm";
        std::fs::write(dir.path().join("demo.wasm"), wasm).unwrap();
        let sha: String = Sha256::digest(wasm)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let index_path = dir.path().join("index.toml");
        std::fs::write(&index_path, index(&sha)).unwrap();
        let location = index_path.to_string_lossy().into_owned();

        let entries = fetch(&location).unwrap();
        assert_eq!(entries.len(), 1, "the broken entry is skipped");
        let root = dir.path().join("plugins");
        let mut stages = Vec::new();
        install_into(&root, &location, &entries[0], |s| stages.push(s)).unwrap();
        assert_eq!(
            stages,
            [
                "Downloading… 100%",
                "Verifying checksum…",
                "Installing files…"
            ]
        );
        assert_eq!(std::fs::read(root.join("demo/plugin.wasm")).unwrap(), wasm);
        let manifest =
            Manifest::parse(&std::fs::read_to_string(root.join("demo/plugin.toml")).unwrap())
                .unwrap();
        assert_eq!(manifest.panel.as_deref(), Some("Demo"));
        assert_eq!(manifest.compose, [ComposeKind::List]);

        // A tampered download is refused and the installed copy stays.
        let mut tampered = entries[0].clone();
        tampered.sha256 = "00".repeat(32);
        assert!(install_into(&root, &location, &tampered, |_| {}).is_err());
        assert_eq!(std::fs::read(root.join("demo/plugin.wasm")).unwrap(), wasm);
    }

    /// What we offer ourselves can be installed, checksums included.
    #[test]
    fn our_own_registry_installs() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("registry/index.toml");
        let location = root.to_string_lossy().into_owned();
        let entries = fetch(&location).unwrap();
        let ids: Vec<_> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "echo",
                "compose",
                "ghost-mode",
                "clean-links",
                "word-filter",
                "keep-deleted"
            ]
        );
        let dir = tempfile::tempdir().unwrap();
        for entry in &entries {
            install_into(dir.path(), &location, entry, |_| {}).unwrap();
        }
        let compose = std::fs::read_to_string(dir.path().join("compose/plugin.toml")).unwrap();
        assert_eq!(Manifest::parse(&compose).unwrap().compose.len(), 3);
    }

    #[test]
    fn components_are_found_beside_the_index() {
        assert_eq!(
            beside("https://example.com/r/index.toml", "p/x.wasm"),
            "https://example.com/r/p/x.wasm"
        );
        // As paths: Windows joins with its own separator.
        assert_eq!(
            Path::new(&beside("/home/a/index.toml", "x.wasm")),
            Path::new("/home/a/x.wasm")
        );
        assert_eq!(
            beside("/home/a/index.toml", "https://cdn.example.com/x.wasm"),
            "https://cdn.example.com/x.wasm"
        );
        assert!(get("http://example.com/index.toml", 10, &mut |_| {}).is_err());
    }
}
