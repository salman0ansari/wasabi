//! What plugins save for themselves: `plugin-data.db`, beside wasabi's own
//! database but apart from it, with one namespace per plugin id.
//!
//! It is opened for each call rather than held open, so unlinking, which
//! removes the account folder, never leaves a handle on a deleted file.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

/// The longest key, in bytes.
const KEY_LIMIT: usize = 200;
/// The most one plugin's keys and values may add up to, in bytes.
const TOTAL_LIMIT: usize = 1 << 20;

/// Where it lives, given wasabi's database.
pub(super) fn path(db: &Path) -> PathBuf {
    db.with_file_name("plugin-data.db")
}

fn open(path: &Path) -> Result<Connection, String> {
    create_private(path).map_err(failed)?;
    let conn =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(failed)?;
    conn.execute_batch(
        "PRAGMA busy_timeout = 200;
         PRAGMA secure_delete = ON;
         CREATE TABLE IF NOT EXISTS saved (
             plugin TEXT NOT NULL,
             key TEXT NOT NULL,
             value TEXT NOT NULL,
             PRIMARY KEY (plugin, key)
         ) WITHOUT ROWID;",
    )
    .map_err(failed)?;
    Ok(conn)
}

/// Make the file readable by the user alone; SQLite gives its journal the
/// same mode. On Windows the account folder already sees to that.
fn create_private(path: &Path) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).map(drop)
}

fn failed(e: impl std::fmt::Display) -> String {
    format!("saved data isn't available: {e}")
}

fn check_key(key: &str) -> Result<(), String> {
    if key.is_empty() {
        Err("a key can't be empty".into())
    } else if key.len() > KEY_LIMIT {
        Err(format!("a key is at most {KEY_LIMIT} bytes"))
    } else {
        Ok(())
    }
}

pub(super) fn get(path: &Path, plugin: &str, key: &str) -> Result<Option<String>, String> {
    check_key(key)?;
    if !path.exists() {
        return Ok(None);
    }
    open(path)?
        .query_row(
            "SELECT value FROM saved WHERE plugin = ?1 AND key = ?2",
            [plugin, key],
            |r| r.get(0),
        )
        .optional()
        .map_err(failed)
}

/// Save `value` under `key`, or forget the key with none.
pub(super) fn set(path: &Path, plugin: &str, key: &str, value: Option<&str>) -> Result<(), String> {
    check_key(key)?;
    let Some(value) = value else {
        if path.exists() {
            open(path)?
                .execute(
                    "DELETE FROM saved WHERE plugin = ?1 AND key = ?2",
                    [plugin, key],
                )
                .map_err(failed)?;
        }
        return Ok(());
    };
    let full = || format!("a plugin can save at most {} MiB in all", TOTAL_LIMIT >> 20);
    if key.len() + value.len() > TOTAL_LIMIT {
        return Err(full());
    }
    let mut conn = open(path)?;
    let tx = conn.transaction().map_err(failed)?;
    let others: i64 = tx
        .query_row(
            "SELECT COALESCE(SUM(LENGTH(CAST(key AS BLOB)) + LENGTH(CAST(value AS BLOB))), 0)
             FROM saved WHERE plugin = ?1 AND key <> ?2",
            [plugin, key],
            |r| r.get(0),
        )
        .map_err(failed)?;
    if others as usize + key.len() + value.len() > TOTAL_LIMIT {
        return Err(full());
    }
    tx.execute(
        "INSERT OR REPLACE INTO saved (plugin, key, value) VALUES (?1, ?2, ?3)",
        params![plugin, key, value],
    )
    .map_err(failed)?;
    tx.commit().map_err(failed)
}

/// Drop everything one plugin saved.
pub(super) fn forget(path: &Path, plugin: &str) -> Result<(), String> {
    if path.exists() {
        open(path)?
            .execute("DELETE FROM saved WHERE plugin = ?1", [plugin])
            .map_err(failed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = path(&dir.path().join("wasabi.db"));
        (dir, file)
    }

    #[test]
    fn each_plugin_sees_only_its_own() {
        let (_dir, p) = db();
        assert_eq!(get(&p, "one", "k"), Ok(None));
        assert!(!p.exists(), "reading creates nothing");
        set(&p, "one", "k", Some("mine")).unwrap();
        assert_eq!(get(&p, "two", "k"), Ok(None));
        set(&p, "two", "k", Some("theirs")).unwrap();
        assert_eq!(get(&p, "one", "k"), Ok(Some("mine".into())));
        set(&p, "two", "k", None).unwrap();
        assert_eq!(get(&p, "one", "k"), Ok(Some("mine".into())));
    }

    #[test]
    fn it_stays_across_reopening_until_forgotten() {
        let (_dir, p) = db();
        set(&p, "one", "a", Some("1")).unwrap();
        set(&p, "one", "a", Some("2\0é")).unwrap();
        set(&p, "one", "b", Some("")).unwrap();
        set(&p, "two", "a", Some("3")).unwrap();
        // Every call opens the file again.
        assert_eq!(get(&p, "one", "a"), Ok(Some("2\0é".into())));
        assert_eq!(get(&p, "one", "b"), Ok(Some(String::new())));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        set(&p, "one", "b", None).unwrap();
        assert_eq!(get(&p, "one", "b"), Ok(None));
        forget(&p, "one").unwrap();
        assert_eq!(get(&p, "one", "a"), Ok(None));
        assert_eq!(get(&p, "two", "a"), Ok(Some("3".into())));
    }

    #[test]
    fn keys_and_totals_are_limited() {
        let (_dir, p) = db();
        assert!(set(&p, "one", "", Some("x")).is_err());
        assert!(get(&p, "one", "").is_err());
        assert!(set(&p, "one", &"k".repeat(KEY_LIMIT), Some("x")).is_ok());
        assert!(set(&p, "one", &"k".repeat(KEY_LIMIT + 1), Some("x")).is_err());
        forget(&p, "one").unwrap();

        // Keys and values both count, in bytes.
        let most = "é".repeat((TOTAL_LIMIT - 2) / 2);
        set(&p, "one", "ab", Some(&most)).unwrap();
        let over = set(&p, "one", "c", Some("")).unwrap_err();
        assert_eq!(over, "a plugin can save at most 1 MiB in all");
        // Replacing counts only the new value, and others have their own room.
        set(&p, "one", "ab", Some(&most)).unwrap();
        assert!(set(&p, "one", "ab", Some(&format!("{most}x"))).is_err());
        assert_eq!(get(&p, "one", "ab"), Ok(Some(most.clone())));
        set(&p, "two", "c", Some("x")).unwrap();
        set(&p, "one", "ab", None).unwrap();
        set(&p, "one", "c", Some("x")).unwrap();
    }

    /// Unlinking removes the account folder: nothing crashes, and nothing
    /// old comes back.
    #[test]
    fn a_removed_folder_is_an_error_then_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let account = dir.path().join("account");
        std::fs::create_dir(&account).unwrap();
        let p = path(&account.join("wasabi.db"));
        set(&p, "one", "k", Some("old")).unwrap();
        std::fs::remove_dir_all(&account).unwrap();
        assert_eq!(get(&p, "one", "k"), Ok(None));
        assert!(set(&p, "one", "k", Some("new")).is_err());
        std::fs::create_dir(&account).unwrap();
        assert_eq!(get(&p, "one", "k"), Ok(None));
    }
}
