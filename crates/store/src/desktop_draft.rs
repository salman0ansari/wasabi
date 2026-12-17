//! Read only the selected local editor's saved draft, not its message page.

use wasabi_application::outbox::{Draft, DraftReadStore, Result};
use wasabi_domain::Scope;

use crate::{CipherStore, read_draft};

impl DraftReadStore for CipherStore {
    fn read_draft_only(&mut self, scope: Scope) -> Result<Option<Draft>> {
        let generation = self.validate(scope)?;
        self.ready()?;
        read_draft(&self.conn, generation, scope.chat.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt};

    use super::*;
    use wasabi_application::outbox::{OutboxError, OutboxStore};
    use wasabi_domain::{AccountId, ChatId, DirectText, LinkGeneration};

    #[test]
    fn draft_projection_preserves_tombstone_and_never_crosses_chat_or_vault() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.path().join("owned-app.db");
        let key = [8; 32];
        let scope = Scope {
            account: AccountId::new([1; 16]).unwrap(),
            generation: LinkGeneration::new(2).unwrap(),
            chat: ChatId::new([3; 16]).unwrap(),
        };
        let mut store = CipherStore::create(&path, &key, scope.account, scope.generation).unwrap();
        assert_eq!(store.read_draft_only(scope).unwrap(), None);
        let saved = DirectText::new("owned fixture draft".to_owned()).unwrap();
        let revision = store.put_draft(scope, None, saved.clone()).unwrap();
        assert_eq!(
            store.read_draft_only(scope).unwrap(),
            Some(Draft {
                revision,
                body: Some(saved)
            })
        );
        assert_eq!(
            store
                .read_draft_only(Scope {
                    chat: ChatId::new([4; 16]).unwrap(),
                    ..scope
                })
                .unwrap(),
            None
        );
        assert_eq!(
            store.read_draft_only(Scope {
                generation: LinkGeneration::new(3).unwrap(),
                ..scope
            }),
            Err(OutboxError::StaleScope),
        );
        // Simulate a previously cleared saved draft in this disposable fixture
        // only; this read feature itself has no clearing command.
        store
            .conn
            .execute(
                "UPDATE drafts SET body = NULL WHERE generation = ?1 AND chat = ?2",
                rusqlite::params![crate::db_int(scope.generation.get()), scope.chat.as_bytes()],
            )
            .unwrap();
        drop(store);
        let mut reopened = CipherStore::open(&path, &key, scope.account).unwrap();
        assert_eq!(
            reopened.read_draft_only(scope),
            Err(OutboxError::Unavailable)
        );
        reopened.recover_interrupted().unwrap();
        assert_eq!(
            reopened.read_draft_only(scope).unwrap(),
            Some(Draft {
                revision,
                body: None
            })
        );
    }
}
