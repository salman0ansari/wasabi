use super::*;

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("wasabi-studio");
    (tmp, path)
}

fn contents(path: &Path) -> Vec<u8> {
    fs::read(path.join(SNAPSHOT)).unwrap()
}

#[test]
fn profile_path_ignores_relative_xdg_and_never_uses_the_account_directory() {
    assert_eq!(
        resolve_profile(Some("/temporary".into()), Some("/person".into())).unwrap(),
        PathBuf::from("/temporary/wasabi-studio")
    );
    assert_eq!(
        resolve_profile(Some("relative".into()), Some("/person".into())).unwrap(),
        PathBuf::from("/person/.local/share/wasabi-studio")
    );
    assert_eq!(resolve_profile(None, None), Err(OpenError::NoDataDirectory));
}

#[test]
fn restart_restores_all_persistent_state_without_reusing_deleted_ids() {
    let (_tmp, directory) = fixture();
    let (mut session, mut model) = LocalSession::open(Ok(directory.clone()));
    assert_eq!(session.warning(), None);
    assert!(!directory.join(SNAPSHOT).exists());
    let first = model.active;
    let quoted = model.selected().messages[0].id;
    model.reply(quoted);
    model.selected_mut().draft = "A separate unsent draft".into();
    model.dark = true;
    model.select(2);
    let target = model.selected().messages[0].id;
    model.star(target);
    model.react(target, "👍");
    model.selected_mut().muted = true;
    model.selected_mut().pinned = true;
    model.selected_mut().draft = "original message".into();
    assert!(model.send());
    let deleted = model.selected().messages.last().unwrap().id;
    assert!(model.delete_message(deleted));
    model.reply(target);
    model.selected_mut().draft = "sent text".into();
    assert!(model.send());
    let edited = model.selected().messages.last().unwrap().id;
    assert!(model.edit_message(edited, "local edit"));
    assert_eq!(edited, deleted + 1);
    model.query = "ephemeral query".into();
    model.jump_to = Some(edited);
    assert!(session.flush(&model));
    drop(session);

    let (mut session, mut reopened) = LocalSession::open(Ok(directory.clone()));
    assert_eq!(session.warning(), None);
    assert_eq!(reopened.query, "");
    assert_eq!(reopened.jump_to, None);
    assert_eq!(reopened.active, model.active);
    assert_eq!(reopened.chats, model.chats);
    assert_eq!(reopened.selected().unread, 0);
    assert_eq!(reopened.dark, model.dark);
    assert_eq!(reopened.next_id(), model.next_id());
    reopened.selected_mut().draft = "next message".into();
    assert!(reopened.send());
    assert_eq!(reopened.selected().messages.last().unwrap().id, edited + 1);
    reopened.select(first);
    assert_eq!(reopened.selected().reply_to, Some(quoted));
    assert_eq!(reopened.selected().draft, "A separate unsent draft");
    assert!(session.flush(&reopened));
}

#[test]
fn transient_search_does_not_save_and_drafts_are_coalesced_but_messages_commit_now() {
    let (_tmp, directory) = fixture();
    let (mut session, mut model) = LocalSession::open(Ok(directory.clone()));
    let now = Instant::now();
    model.query = "private search text".into();
    assert_eq!(session.autosave(&model, now), None);
    assert!(!directory.join(SNAPSHOT).exists());
    model.selected_mut().draft = "abc".into();
    assert_eq!(session.autosave(&model, now), Some(DRAFT_DELAY));
    model.selected_mut().draft.push('d');
    assert_eq!(
        session.autosave(&model, now + Duration::from_millis(100)),
        Some(Duration::from_millis(300))
    );
    assert!(!directory.join(SNAPSHOT).exists());
    assert_eq!(session.autosave(&model, now + DRAFT_DELAY), None);
    assert_eq!(session.warning(), None);
    assert!(
        !String::from_utf8(contents(&directory))
            .unwrap()
            .contains("private search text")
    );
    assert!(model.send());
    assert_eq!(session.autosave(&model, now + DRAFT_DELAY), None);
    assert_eq!(session.warning(), None);
    let saved: Snapshot = serde_json::from_slice(&contents(&directory)).unwrap();
    assert_eq!(saved.chats[0].messages.last().unwrap().text, "abcd");
    assert_eq!(saved.chats[0].draft, "");
}

#[test]
fn corrupt_truncated_and_unsupported_snapshots_are_never_overwritten() {
    let cases: &[(&[u8], OpenError)] = &[
        (b"invalid", OpenError::Corrupt),
        (b"{\"schema\": 1", OpenError::Corrupt),
        (b"{\"schema\": 1}", OpenError::Corrupt),
        (b"{\"schema\": 0,\"model\":{}}", OpenError::Unsupported(0)),
        (
            b"{\"schema\": 65535,\"new_layout\":true}",
            OpenError::Unsupported(65535),
        ),
    ];
    for &(bytes, error) in cases {
        let (_tmp, dir) = fixture();
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(SNAPSHOT), bytes).unwrap();
        let (mut session, mut model) = LocalSession::open(Ok(dir.clone()));
        assert_eq!(session.store.as_ref().err(), Some(&error));
        assert!(session.warning().is_some());
        assert!(!session.can_retry_save());
        model.selected_mut().draft = "temporary changes".into();
        assert!(!session.flush(&model));
        assert_eq!(contents(&dir), bytes);
        // Explicit recovery: the saved file is moved, never automatically discarded.
        fs::rename(dir.join(SNAPSHOT), dir.join("state.saved")).unwrap();
        let (mut fresh, mut model) = LocalSession::open(Ok(dir.clone()));
        assert!(fresh.warning().is_none());
        model.dark = true;
        assert!(fresh.flush(&model));
        assert_eq!(fs::read(dir.join("state.saved")).unwrap(), bytes);
    }
}

#[test]
fn duplicate_and_invalid_ids_and_cross_chat_or_forward_quotes_are_invalid() {
    let original = || Snapshot::capture(&Model::default());
    let mut tests = Vec::new();
    let mut missing_active = original();
    missing_active.active = u64::MAX;
    tests.push(missing_active);
    let mut duplicate_chat = original();
    duplicate_chat.chats[1].id = duplicate_chat.chats[0].id;
    tests.push(duplicate_chat);
    let mut cross_chat_id = original();
    cross_chat_id.chats[1].messages[0].id = cross_chat_id.chats[0].messages[0].id;
    tests.push(cross_chat_id);
    let mut zero_message = original();
    zero_message.chats[0].messages[0].id = 0;
    tests.push(zero_message);
    let mut stale_next = original();
    stale_next.next_id = stale_next.chats[0].messages[0].id;
    tests.push(stale_next);
    let mut cross_chat_quote = original();
    cross_chat_quote.chats[1].messages[0].reply_to = Some(cross_chat_quote.chats[0].messages[0].id);
    tests.push(cross_chat_quote);
    let mut cross_chat_draft_quote = original();
    cross_chat_draft_quote.chats[0].reply_to = Some(cross_chat_draft_quote.chats[1].messages[0].id);
    tests.push(cross_chat_draft_quote);
    let mut forward_quote = original();
    forward_quote.chats[0].messages[0].reply_to = Some(forward_quote.chats[0].messages[1].id);
    tests.push(forward_quote);
    let mut self_quote = original();
    self_quote.chats[0].messages[0].reply_to = Some(self_quote.chats[0].messages[0].id);
    tests.push(self_quote);

    for invalid in tests {
        assert!(!invalid.valid());
        let (_tmp, dir) = fixture();
        fs::create_dir(&dir).unwrap();
        let bytes = serde_json::to_vec(&invalid).unwrap();
        fs::write(dir.join(SNAPSHOT), &bytes).unwrap();
        let (mut session, mut model) = LocalSession::open(Ok(dir.clone()));
        assert_eq!(session.store.as_ref().err(), Some(&OpenError::Corrupt));
        model.dark = true;
        assert!(!session.flush(&model));
        assert_eq!(contents(&dir), bytes);
    }
}

#[test]
fn profile_lock_prevents_parallel_overwrites_without_affecting_a_second_profile() {
    let (tmp, directory) = fixture();
    let (mut one, mut first) = LocalSession::open(Ok(directory.clone()));
    let (mut blocked, mut transient) = LocalSession::open(Ok(directory.clone()));
    let (mut two, mut second) = LocalSession::open(Ok(tmp.path().join("independent")));
    assert_eq!(blocked.store.as_ref().err(), Some(&OpenError::Busy));
    first.select(2);
    transient.dark = true;
    second.select(4);
    assert!(one.flush(&first));
    assert!(two.flush(&second));
    assert!(!blocked.flush(&transient));
    drop(one);
    let (unlocked, restored) = LocalSession::open(Ok(directory));
    assert!(unlocked.warning().is_none());
    assert_eq!(restored.active, first.active);
    assert_ne!(restored.active, second.active);
    assert!(!restored.dark);
}

#[cfg(unix)]
#[test]
fn failed_save_preserves_previous_bytes_and_retry_persists_pending_changes() {
    use std::os::unix::fs::PermissionsExt as _;
    let (_tmp, directory) = fixture();
    let (mut session, mut model) = LocalSession::open(Ok(directory.clone()));
    model.select(2);
    assert!(session.flush(&model));
    let original = contents(&directory);
    let saved_file = directory.join(SNAPSHOT);
    assert_eq!(
        fs::metadata(&saved_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
        0o700
    );
    // A non-regular destination (e.g. an incorrect symlink) cannot be replaced.
    let preserved = directory.join("preserved.json");
    fs::rename(&saved_file, &preserved).unwrap();
    std::os::unix::fs::symlink(&preserved, &saved_file).unwrap();
    model.dark = true;
    assert!(!session.flush(&model));
    assert!(session.can_retry_save());
    assert_eq!(fs::read(&preserved).unwrap(), original);
    assert!(fs::symlink_metadata(&saved_file).unwrap().is_symlink());
    fs::rename(&preserved, &saved_file).unwrap();
    assert!(session.flush(&model));
    assert!(!session.can_retry_save());
    assert!(
        String::from_utf8(contents(&directory))
            .unwrap()
            .contains("\"dark\":true")
    );
    assert!(!fs::read_dir(&directory).unwrap().any(|file| {
        file.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".state-")
    }));
}
