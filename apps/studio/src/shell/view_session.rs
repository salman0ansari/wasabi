//! A Studio instance owns its transient widget state even when its egui
//! Context is reused by another independently opened profile.
use std::sync::atomic::{AtomicU64, Ordering};

use eframe::egui::{Context, Id, text_edit::TextEditState};

const OWNER: &str = "wasabi-studio-view-owner";
static NEXT: AtomicU64 = AtomicU64::new(1);

pub(super) struct ViewSession(u64);

impl Default for ViewSession {
    fn default() -> Self {
        Self(
            NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .expect("Studio view-session IDs must not be reused"),
        )
    }
}

pub(super) fn current(ctx: &Context) -> u64 {
    ctx.data(|data| data.get_temp::<u64>(Id::new(OWNER)))
        .unwrap_or_default()
}

impl ViewSession {
    /// Install the namespace before any widget or input hook. Return true
    /// only when this Context previously rendered a different Studio.
    pub(super) fn enter(&self, ctx: &Context) -> bool {
        let changed = ctx.data_mut(|data| {
            let key = Id::new(OWNER);
            let previous = data.get_temp::<u64>(key);
            if previous == Some(self.0) {
                return false;
            }
            data.insert_temp(key, self.0);
            if previous.is_some() {
                // Composer IDs intentionally retain their existing ABI.
                // Never carry an old profile's undo text into a reused ID.
                data.remove_by_type::<TextEditState>();
                true
            } else {
                false
            }
        });
        if changed {
            ctx.memory_mut(|memory| {
                memory.close_popup();
                if let Some(focus) = memory.focused() {
                    memory.surrender_focus(focus);
                }
            });
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separate_studio_instances_do_not_inherit_same_numbered_widget_state() {
        let ctx = Context::default();
        let first = ViewSession::default();
        let second = ViewSession::default();
        assert_ne!(first.0, second.0);
        assert!(!first.enter(&ctx));
        assert_eq!(current(&ctx), first.0);

        let id = |ctx: &Context| Id::new(("find-in-chat", current(ctx), 1024_u64));
        let first_find = id(&ctx);
        ctx.data_mut(|data| data.insert_temp(first_find, String::from("synthetic old query")));
        assert!(!first.enter(&ctx));
        assert_eq!(first_find, id(&ctx));

        assert!(second.enter(&ctx));
        let second_find = id(&ctx);
        assert_ne!(first_find, second_find);
        assert!(
            ctx.data(|data| data.get_temp::<String>(second_find))
                .is_none()
        );
        assert!(!second.enter(&ctx));
        assert_eq!(current(&ctx), second.0);

        // An unchanged owner in a fresh Context has the same namespace,
        // but no prior state in that independent context.
        let fresh = Context::default();
        assert!(!first.enter(&fresh));
        assert_eq!(id(&fresh), first_find);
        assert!(
            fresh
                .data(|data| data.get_temp::<String>(first_find))
                .is_none()
        );
    }

    #[test]
    fn only_a_real_owner_change_retires_editor_undo_and_focus() {
        use eframe::egui::text::{CCursor, CCursorRange};

        let ctx = Context::default();
        let first = ViewSession::default();
        let second = ViewSession::default();
        let composer = Id::new(("draft", 1024_u64));
        let popup = Id::new("synthetic retained message menu");
        let unrelated = Id::new("synthetic desktop setting");
        let cursor = CCursorRange::one(CCursor::new(0));
        let current_text = (cursor, String::new());

        assert!(!first.enter(&ctx));
        let mut old_editor = TextEditState::default();
        let mut undoer = old_editor.undoer();
        undoer.add_undo(&(cursor, String::from("synthetic old profile draft")));
        old_editor.set_undoer(undoer);
        old_editor.store(&ctx, composer);
        ctx.data_mut(|data| data.insert_temp(unrelated, 336_u32));
        ctx.memory_mut(|memory| {
            memory.request_focus(composer);
            memory.open_popup(popup);
        });

        assert!(!first.enter(&ctx));
        let editor = TextEditState::load(&ctx, composer).unwrap();
        assert!(editor.undoer().has_undo(&current_text));
        assert!(ctx.memory(|memory| memory.has_focus(composer) && memory.is_popup_open(popup)));

        assert!(second.enter(&ctx));
        assert!(TextEditState::load(&ctx, composer).is_none());
        assert!(ctx.memory(|memory| !memory.has_focus(composer) && !memory.is_popup_open(popup)));
        assert_eq!(ctx.data(|data| data.get_temp::<u32>(unrelated)), Some(336));
    }
}
