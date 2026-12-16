//! Per-conversation draft projection. The editor owns unsaved text; the
//! worker alone owns saved revisions and the draft-to-outbox transaction.
use std::{
    collections::BTreeMap,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use wasabi_backend::{
    Error as StoreError, MessageId,
    application::{DraftOutcome, Error, LocalApplication, Ticket},
    drafts::{Draft, DraftVersion, EnqueueDraft},
};

use crate::model::{Chat, Model};

const AUTOSAVE: Duration = Duration::from_millis(260);
pub(super) const INITIAL_LIMIT: usize = 32;

#[derive(Clone)]
struct Request {
    version: DraftVersion,
    key: String,
    now_ms: i64,
}

enum Pending {
    Read(Ticket<Draft>),
    Save(Ticket<DraftOutcome<Draft>>),
    Queue(Ticket<DraftOutcome<MessageId>>, Request),
}
enum Finished {
    Read(Result<Draft, Error>),
    Save(Result<DraftOutcome<Draft>, Error>),
    Queue(Result<DraftOutcome<MessageId>, Error>, Request),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Issue {
    Full,
    Load,
    Save,
    BadText,
    BadQuote,
    Queue,
    Key,
    Uncertain,
    Closed,
}
impl Issue {
    fn label(self) -> &'static str {
        match self {
            Self::Full => "The local queue is full. Your draft was kept.",
            Self::Load => "Could not load the saved draft.",
            Self::Save => "Could not save the draft. Your edits were kept.",
            Self::BadText => "Use text of at most 16 KiB. Your edits were kept.",
            Self::BadQuote => "The quoted message could not be saved. Remove the quote and retry.",
            Self::Queue => "Could not queue locally. Your saved draft was kept.",
            Self::Key => "Could not start a new queue request. Your draft was kept.",
            Self::Uncertain => {
                "Queue outcome unknown. Reopen and check history before sending again."
            }
            Self::Closed => "The local database worker stopped. Unsaved edits are still here.",
        }
    }
}

struct QueueIntent {
    text: String,
    quote: Option<u64>,
}

#[derive(Default)]
struct State {
    saved: Option<Draft>,
    // Set when a visible chat is first opened, or a successful consume
    // invalidated the old version. Never infer a new revision client-side.
    load: bool,
    due: Option<Instant>,
    op: Option<Pending>,
    intent: Option<QueueIntent>,
    retry: Option<Request>,
    conflict: Option<Draft>,
    issue: Option<Issue>,
    unknown: Option<String>,
}
impl State {
    fn dirty(&self, chat: &Chat) -> bool {
        self.saved.as_ref().map_or_else(
            || !chat.draft.is_empty() || chat.reply_to.is_some(),
            |draft| draft.text != chat.draft || quote(draft) != chat.reply_to,
        )
    }

    fn locked(&self) -> bool {
        self.saved.is_none() || self.intent.is_some() || matches!(self.op, Some(Pending::Queue(..)))
    }

    fn fail(&mut self, error: Error, fallback: Issue) {
        self.intent = None;
        self.due = None;
        self.issue = Some(match error {
            Error::QueueFull => Issue::Full,
            Error::WorkerClosed => Issue::Closed,
            Error::Local(StoreError::Invalid(_)) if fallback == Issue::Save => Issue::BadText,
            Error::Local(StoreError::MissingReference) if fallback == Issue::Save => {
                Issue::BadQuote
            }
            _ => fallback,
        });
    }
}

fn quote(draft: &Draft) -> Option<u64> {
    draft.reply_to.and_then(|id| u64::try_from(id).ok())
}
fn apply(chat: &mut Chat, draft: &Draft) {
    chat.draft.clone_from(&draft.text);
    chat.reply_to = quote(draft);
}

pub(super) struct Progress {
    pub(super) queued: Vec<(u64, u64)>,
    pub(super) reset: Vec<u64>,
    pub(super) again: bool,
    pub(super) worker_stopped: bool,
}

pub(super) struct DraftEditor {
    chats: BTreeMap<u64, State>,
    scope: u128,
    counter: u64,
}
impl DraftEditor {
    pub(super) fn new(scope: u128) -> Self {
        Self {
            chats: BTreeMap::new(),
            scope,
            counter: 0,
        }
    }

    pub(super) fn initialize(&mut self, chat: &mut Chat, draft: Draft) {
        apply(chat, &draft);
        self.chats.insert(
            chat.id,
            State {
                saved: Some(draft),
                ..State::default()
            },
        );
    }

    pub(super) fn locked(&self, chat: u64) -> bool {
        self.chats.get(&chat).is_none_or(State::locked)
    }

    pub(super) fn can_queue(&self, chat: u64) -> bool {
        self.chats
            .get(&chat)
            .is_some_and(|s| !s.locked() && s.conflict.is_none() && s.issue.is_none())
    }

    pub(super) fn request_queue(&mut self, chat: &Chat) {
        if !self.can_queue(chat.id) || chat.draft.trim().is_empty() {
            return;
        }
        let state = self.chats.get_mut(&chat.id).expect("ready draft");
        if chat.draft.len() > 16_384 || chat.draft.contains('\0') {
            state.issue = Some(Issue::BadText);
            return;
        }
        state.intent = Some(QueueIntent {
            text: chat.draft.clone(),
            quote: chat.reply_to,
        });
    }

    pub(super) fn pending(&self) -> bool {
        self.chats.values().any(|s| {
            s.intent.is_some() || matches!(s.op, Some(Pending::Save(_) | Pending::Queue(..)))
        })
    }

    pub(super) fn unsaved_chat(&self, model: &Model, local: impl Fn(u64) -> bool) -> Option<u64> {
        model
            .chats
            .iter()
            .filter(|chat| local(chat.id))
            .find_map(|chat| {
                self.chats
                    .get(&chat.id)
                    .map_or_else(
                        || !chat.draft.is_empty() || chat.reply_to.is_some(),
                        |s| s.dirty(chat) || s.unknown.is_some(),
                    )
                    .then_some(chat.id)
            })
    }

    pub(super) fn uncertain_key(&self, chat: u64) -> Option<&str> {
        self.chats.get(&chat)?.unknown.as_deref()
    }

    pub(super) fn notice(&self, chat: &Chat) -> Option<&'static str> {
        let Some(s) = self.chats.get(&chat.id) else {
            return Some("Loading draft…");
        };
        if let Some(issue) = s.issue {
            Some(issue.label())
        } else if s.conflict.is_some() {
            Some("The saved draft changed. Choose which version to keep.")
        } else if s.intent.is_some() || matches!(s.op, Some(Pending::Queue(..))) {
            Some("Saving to the local outbox…")
        } else if s.saved.is_none() {
            Some("Loading draft…")
        } else if matches!(s.op, Some(Pending::Save(_))) {
            Some("Saving draft…")
        } else if s.dirty(chat) {
            Some("Draft not yet saved")
        } else if !chat.draft.is_empty() || chat.reply_to.is_some() {
            Some("Draft saved locally")
        } else {
            None
        }
    }

    pub(super) fn retry_label(&self, chat: &Chat) -> &'static str {
        let s = &self.chats[&chat.id];
        if s.retry.is_some() && !s.dirty(chat) {
            "Retry local queue"
        } else if s.load {
            "Retry loading draft"
        } else {
            "Retry draft save"
        }
    }

    pub(super) fn retry_available(&self, chat: u64) -> bool {
        self.chats.get(&chat).is_some_and(|s| {
            s.issue
                .is_some_and(|i| !matches!(i, Issue::Closed | Issue::Uncertain))
        })
    }

    pub(super) fn retry(&mut self, chat: &Chat, now: Instant) {
        if self.retry_available(chat.id)
            && let Some(s) = self.chats.get_mut(&chat.id)
        {
            let retry_queue = s.retry.is_some() && !s.dirty(chat);
            s.issue = None;
            s.due = Some(now);
            if retry_queue {
                self.request_queue(chat);
            }
        }
    }

    pub(super) fn conflicting_draft(&self, chat: u64) -> Option<&Draft> {
        self.chats.get(&chat)?.conflict.as_ref()
    }

    pub(super) fn resolve(&mut self, chat: &mut Chat, use_saved: bool, now: Instant) {
        let Some(s) = self.chats.get_mut(&chat.id) else {
            return;
        };
        let Some(current) = s.conflict.take() else {
            return;
        };
        if use_saved {
            apply(chat, &current);
        }
        s.saved = Some(current);
        s.due = Some(now);
    }

    pub(super) fn poll(
        &mut self,
        app: &LocalApplication,
        model: &mut Model,
        now: Instant,
        flush: bool,
        offline: bool,
        local: impl Fn(u64) -> bool,
    ) -> Progress {
        let mut progress = Progress {
            queued: Vec::new(),
            reset: Vec::new(),
            again: false,
            worker_stopped: false,
        };
        // A linked chat is never a local draft reader or writer. Dropping
        // an obsolete UI ticket does not undo already accepted Store work.
        self.chats.retain(|chat, _| local(*chat));
        if let Some(chat) = model.active_id().filter(|&chat| local(chat)) {
            self.chats.entry(chat).or_insert_with(|| State {
                load: true,
                ..State::default()
            });
        }
        // Iterating existing chats also finishes writes from before a chat switch.
        // No background reads are made for unseen, newly projected groups.
        for chat in &mut model.chats {
            let Some(state) = self.chats.get_mut(&chat.id) else {
                continue;
            };
            let done = match state.op.as_ref() {
                Some(Pending::Read(ticket)) => ticket.poll().map(Finished::Read),
                Some(Pending::Save(ticket)) => ticket.poll().map(Finished::Save),
                Some(Pending::Queue(ticket, request)) => ticket
                    .poll()
                    .map(|result| Finished::Queue(result, request.clone())),
                None => None,
            };
            if let Some(result) = done {
                state.op = None;
                finish(chat, state, result, &mut progress);
            }

            if state.op.is_some() {
                progress.again = true;
                continue;
            }
            if offline
                || progress.worker_stopped
                || state.issue.is_some()
                || state.conflict.is_some()
            {
                continue;
            }
            if state.load {
                match app.draft(chat.id as i64) {
                    Ok(ticket) => state.op = Some(Pending::Read(ticket)),
                    Err(error) => state.fail(error, Issue::Load),
                }
            } else if let Some(saved) = &state.saved {
                if state.intent.as_ref().is_some_and(|intent| {
                    intent.text != chat.draft || intent.quote != chat.reply_to
                }) {
                    // Even an unexpected editor mutation cannot change the
                    // bytes authorized by the explicit Queue action.
                    state.intent = None;
                }
                if state.dirty(chat) {
                    let due = *state.due.get_or_insert(now + AUTOSAVE);
                    if due <= now || flush || state.intent.is_some() {
                        state.due = None;
                        let reply_to = chat.reply_to.and_then(|id| i64::try_from(id).ok());
                        if chat.reply_to.is_some() && reply_to.is_none() {
                            state.fail(StoreError::MissingReference.into(), Issue::Save);
                        } else {
                            match app.save_draft(saved.version, &chat.draft, reply_to) {
                                Ok(ticket) => state.op = Some(Pending::Save(ticket)),
                                Err(error) => state.fail(error, Issue::Save),
                            }
                        }
                    }
                } else if state.intent.is_some() {
                    let request = state
                        .retry
                        .take()
                        .filter(|old| old.version == saved.version)
                        .or_else(|| new_request(self.scope, &mut self.counter, saved.version));
                    if let Some(request) = request {
                        match app.enqueue_draft(EnqueueDraft {
                            version: request.version,
                            request_key: &request.key,
                            now_ms: request.now_ms,
                        }) {
                            Ok(ticket) => state.op = Some(Pending::Queue(ticket, request)),
                            Err(error) => {
                                state.retry = Some(request);
                                state.fail(error, Issue::Queue);
                            }
                        }
                    } else {
                        state.intent = None;
                        state.issue = Some(Issue::Key);
                    }
                } else {
                    state.due = None;
                }
            }
            progress.worker_stopped |= state.issue == Some(Issue::Closed);
            progress.again |= state.op.is_some() || state.due.is_some();
        }
        progress
    }
}

fn new_request(scope: u128, counter: &mut u64, version: DraftVersion) -> Option<Request> {
    let now_ms = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()?;
    *counter = counter.checked_add(1)?;
    Some(Request {
        version,
        key: format!("{scope:032x}:{counter:016x}"),
        now_ms,
    })
}

fn finish(chat: &mut Chat, s: &mut State, result: Finished, progress: &mut Progress) {
    match result {
        Finished::Read(Ok(draft)) => {
            apply(chat, &draft);
            s.saved = Some(draft);
            s.load = false;
            progress.reset.push(chat.id);
        }
        Finished::Read(Err(error)) => s.fail(error, Issue::Load),
        Finished::Save(Ok(DraftOutcome::Applied(draft))) => {
            s.saved = Some(draft);
            s.retry = None;
        }
        Finished::Queue(Ok(DraftOutcome::Applied(row)), _) => {
            s.intent = None;
            s.retry = None;
            s.saved = None;
            s.load = true;
            // Acknowledgment is the first time the editor is cleared. Fetch
            // the actual new baseline before accepting another edit.
            chat.draft.clear();
            chat.reply_to = None;
            progress.reset.push(chat.id);
            progress.queued.push((chat.id, row as u64));
        }
        Finished::Save(Ok(DraftOutcome::Refresh(current)))
        | Finished::Queue(Ok(DraftOutcome::Refresh(current)), _) => {
            s.intent = None;
            s.retry = None;
            s.conflict = Some(current);
        }
        Finished::Save(Err(error)) => s.fail(error, Issue::Save),
        Finished::Queue(Err(Error::WorkerClosed), request) => {
            s.intent = None;
            s.unknown = Some(request.key);
            s.issue = Some(Issue::Uncertain);
            progress.worker_stopped = true;
        }
        Finished::Queue(Err(error), request) => {
            // Explicit retry can reuse exactly the same revision, key and
            // timestamp. A mere repaint can never retry this operation.
            s.retry = Some(request);
            s.fail(error, Issue::Queue);
        }
    }
    progress.worker_stopped |= s.issue == Some(Issue::Closed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};
    use wasabi_backend::Store;

    #[test]
    fn disconnected_ack_never_retries_or_clears_the_editor() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let mut model = Model::default();
        let chat = model.selected_mut();
        let id = chat.id;
        store.put_conversation(id as i64, &chat.name).unwrap();
        let expected = store.draft(id as i64).unwrap().version;
        let saved = store.save_draft(expected, "still visible", None).unwrap();

        let mut editor = DraftEditor::new(99);
        editor.initialize(chat, saved.clone());
        let request = Request {
            version: saved.version,
            key: "unknown-consume-test".into(),
            now_ms: 3,
        };
        let mut progress = Progress {
            queued: Vec::new(),
            reset: Vec::new(),
            again: false,
            worker_stopped: false,
        };
        finish(
            chat,
            editor.chats.get_mut(&id).unwrap(),
            Finished::Queue(Err(Error::WorkerClosed), request),
            &mut progress,
        );
        assert!(progress.worker_stopped);
        assert!(progress.queued.is_empty());
        assert_eq!(editor.uncertain_key(id), Some("unknown-consume-test"));
        assert_eq!(chat.draft, "still visible");
        assert!(!editor.retry_available(id));
        editor.request_queue(chat);
        assert!(!editor.pending());
        assert_eq!(editor.unsaved_chat(&model), Some(id));
    }
}
