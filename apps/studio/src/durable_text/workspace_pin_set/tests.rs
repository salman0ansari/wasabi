use super::{PREVIEW_BYTES, exact_preview};
use wasabi_backend::{MessageContext, SendText, Store, local_chats::CreateLocalChat};

#[test]
fn preview_requires_exact_saved_chat_and_anchor_and_stays_within_utf8_budget() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("pin-preview")).unwrap();
    let chat = store
        .create_local_chat(CreateLocalChat {
            request_key: [90_u8; 16],
            label: "Preview exact scope",
        })
        .unwrap();
    let body = format!("Line one\n{}", "é".repeat(500));
    let id = store
        .enqueue_text(SendText {
            conversation: chat.id,
            request_key: "pin-typed-preview",
            text: &body,
            reply_to: None,
            now_ms: 1,
        })
        .unwrap();
    let exact = store.context_around(chat.id, id, 0).unwrap();
    let preview = exact_preview(&exact, chat.id, id).unwrap();
    assert!(preview.len() <= PREVIEW_BYTES);
    assert!(preview.starts_with("Line one "));
    assert!(preview.ends_with('…'));
    assert_eq!(exact_preview(&exact, chat.id + 1, id), None);
    assert_eq!(exact_preview(&exact, chat.id, id + 1), None);
    assert_eq!(
        exact_preview(
            &MessageContext {
                anchor: id,
                rows: vec![]
            },
            chat.id,
            id
        ),
        None,
    );
}
