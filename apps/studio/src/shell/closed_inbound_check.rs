//! Closed process diagnostic. The real workspace owns both the SQLite
//! commands and their projections. The script has no real input source.
mod outbound;
pub(crate) use outbound::run as run_outbound;

use std::{
    fmt,
    fs::Permissions,
    io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use eframe::egui::{
    Context, Event, FullOutput, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, vec2,
};
use wasabi_backend::{
    ConversationId, Delivery, Error as StoreError, MessageId, SearchText, Store,
    application::{Error as WorkerError, Ticket},
    closed_inbound::{ClosedFixtureStep, ClosedInboundReceipt},
    drafts::Draft,
    reading_positions::ReadingPosition,
};

use super::Studio;
use crate::durable_text::{
    DurableText,
    closed_inbound::{BoundClosedInboundRoute, ClosedInboundNotice, ClosedWorkspaceSlot},
    unread::Badge,
};

const CHAT: &str = "Closed diagnostic conversation";
const DRAFT: &str = "An unsent diagnostic draft";
const QUERY: &str = "Synthetic closed intake";
const WIDTH: f32 = 1280.;
const SIDEBAR_END: f32 = 390.;
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(crate) struct CheckError(&'static str);

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for CheckError {}

type Checked<T> = Result<T, CheckError>;

fn checked<T, E>(value: Result<T, E>, failure: &'static str) -> Checked<T> {
    // Never display an underlying SQL/IO error, fixture body or private path.
    value.map_err(|_| CheckError(failure))
}

fn require(condition: bool, failure: &'static str) -> Checked<()> {
    condition.then_some(()).ok_or(CheckError(failure))
}

/// A runtime capability minted only by the no-argument diagnostic. It
/// supplies fixed children under an owned directory, never a caller path.
pub(crate) struct ClosedInboundFixture {
    scratch: tempfile::TempDir,
}

impl ClosedInboundFixture {
    fn new() -> io::Result<Self> {
        let scratch = tempfile::Builder::new()
            .prefix("wasabi-closed-inbound-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        Ok(Self { scratch })
    }

    pub(crate) fn path(&self, slot: ClosedWorkspaceSlot) -> PathBuf {
        let leaf = match slot {
            ClosedWorkspaceSlot::Primary => "workspace-a",
            ClosedWorkspaceSlot::Other => "workspace-b",
        };
        self.scratch.path().join(leaf)
    }

    fn close(self) -> io::Result<()> {
        self.scratch.close()
    }
}

struct Window {
    studio: Studio,
    context: Context,
    output: FullOutput,
    time: f64,
}

impl Window {
    fn open(fixture: &ClosedInboundFixture, slot: ClosedWorkspaceSlot) -> Checked<Self> {
        let (durable, model) = checked(
            DurableText::open_closed_inbound_workspace(fixture, slot),
            "Could not open the diagnostic workspace.",
        )?;
        let window = Self {
            studio: checked(
                Studio::open_sqlite_session(durable, model),
                "Could not initialize the diagnostic Studio.",
            )?,
            context: Context::default(),
            output: FullOutput::default(),
            time: 0.,
        };
        require(
            window.studio.model.active_id().is_none(),
            "The diagnostic workspace was preselected.",
        )?;
        Ok(window)
    }

    fn frame(&mut self, events: Vec<Event>) {
        self.time += 1. / 60.;
        let modifiers = events
            .iter()
            .find_map(|event| match event {
                Event::Key { modifiers, .. } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or_default();
        self.output = self.context.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(WIDTH, 800.))),
                time: Some(self.time),
                modifiers,
                events,
                ..Default::default()
            },
            |ctx| self.studio.show(ctx),
        );
    }

    fn until<T>(
        &mut self,
        failure: &'static str,
        mut observe: impl FnMut(&mut Self) -> Option<T>,
    ) -> Checked<T> {
        let started = Instant::now();
        loop {
            self.frame(Vec::new());
            if let Some(observed) = observe(self) {
                return Ok(observed);
            }
            require(started.elapsed() < TIMEOUT, failure)?;
            // Observe actual progress with a deadline, not an assumed delay.
            thread::sleep(Duration::from_millis(4));
        }
    }

    fn text(&self, sidebar: bool, predicate: impl Fn(&str) -> bool) -> Option<Pos2> {
        fn find(
            shape: &Shape,
            clip: Rect,
            sidebar: bool,
            predicate: &impl Fn(&str) -> bool,
        ) -> Option<Pos2> {
            match shape {
                Shape::Text(text) if predicate(text.galley.text()) => {
                    let bounds = clip.intersect(text.visual_bounding_rect());
                    (bounds.is_positive() && (bounds.center().x < SIDEBAR_END) == sidebar)
                        .then(|| bounds.center())
                }
                Shape::Vec(children) => children
                    .iter()
                    .find_map(|child| find(child, clip, sidebar, predicate)),
                _ => None,
            }
        }
        self.output
            .shapes
            .iter()
            .find_map(|shape| find(&shape.shape, shape.clip_rect, sidebar, &predicate))
    }

    fn label(&mut self, text: &str, sidebar: bool) -> Checked<Pos2> {
        self.until("The expected diagnostic frame did not render.", |window| {
            window.text(sidebar, |rendered| rendered == text)
        })
    }

    fn click(&mut self, label: &str, sidebar: bool) -> Checked<()> {
        self.pointer(label, sidebar, PointerButton::Primary)
    }

    fn pointer(&mut self, label: &str, sidebar: bool, button: PointerButton) -> Checked<()> {
        let first = self.label(label, sidebar)?;
        self.frame(vec![Event::PointerMoved(first)]);
        // Re-resolve after hover/layout changes, before sending one click.
        let pos = self.label(label, sidebar)?;
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.frame(Vec::new());
        Ok(())
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key {
                key,
                physical_key: Some(key),
                modifiers,
                pressed,
                repeat: false,
            }]);
        }
    }

    fn type_text(&mut self, text: &str) {
        self.frame(vec![Event::Text(text.to_owned())]);
    }

    fn durable(&self) -> Checked<&DurableText> {
        self.studio
            .durable
            .as_ref()
            .ok_or(CheckError("The diagnostic database worker was absent."))
    }

    fn durable_mut(&mut self) -> Checked<&mut DurableText> {
        self.studio
            .durable
            .as_mut()
            .ok_or(CheckError("The diagnostic database worker was absent."))
    }

    fn create(&mut self) -> Checked<ConversationId> {
        self.label("Offline workspace · Delivery off", true)?;
        self.label("No chats yet", false)?;
        require(
            self.studio.model.chats.is_empty(),
            "The diagnostic workspace was not empty.",
        )?;
        self.click("New chat", true)?;
        self.label("Create chat", false)?;
        self.type_text(CHAT);
        self.key(Key::Enter, Modifiers::NONE);
        self.until("The new diagnostic chat did not settle.", |window| {
            let id = window.studio.model.active_id()?;
            let raw = i64::try_from(id).ok()?;
            (window.studio.model.selected().name == CHAT && !window.durable().ok()?.locked(id))
                .then_some(raw)
        })
    }

    fn save_draft(&mut self) -> Checked<()> {
        self.click("Write a message", false)?;
        self.type_text(DRAFT);
        self.until("The diagnostic draft did not save.", |window| {
            let model = &window.studio.model;
            let durable = window.durable().ok()?;
            (model.selected().draft == DRAFT
                && durable.unsaved_chat(model).is_none()
                && !durable.submitting())
            .then_some(())
        })
    }

    fn save_quote(&mut self, row: MessageId) -> Checked<()> {
        self.pointer(
            ClosedFixtureStep::First.text(),
            false,
            PointerButton::Secondary,
        )?;
        self.click("Reply", false)?;
        self.until("The quoted diagnostic draft did not save.", |window| {
            let model = &window.studio.model;
            let durable = window.durable().ok()?;
            let chat = model.selected();
            (chat.draft == DRAFT
                && chat.reply_to.and_then(|id| i64::try_from(id).ok()) == Some(row)
                && durable.unsaved_chat(model).is_none()
                && !durable.submitting())
            .then_some(())
        })
    }

    fn close(mut self) -> Checked<()> {
        let durable = self
            .studio
            .durable
            .take()
            .ok_or(CheckError("The diagnostic database worker was absent."))?;
        checked(
            durable.close(),
            "The diagnostic database worker did not close.",
        )?;
        Ok(())
    }
}

struct OwnedWindow<'a> {
    window: Window,
    fixture: &'a ClosedInboundFixture,
    slot: ClosedWorkspaceSlot,
    route: BoundClosedInboundRoute,
}

impl<'a> OwnedWindow<'a> {
    fn bind(
        window: Window,
        fixture: &'a ClosedInboundFixture,
        slot: ClosedWorkspaceSlot,
        chat: ConversationId,
    ) -> Checked<Self> {
        let route = checked(
            window.durable()?.closed_inbound_route(fixture, slot, chat),
            "Could not submit the diagnostic route read.",
        )?;
        let route = checked(route.wait(), "Could not read the diagnostic route.")?;
        Ok(Self {
            window,
            fixture,
            slot,
            route,
        })
    }

    fn cursor(&self, expected: i64) -> Checked<()> {
        let actual = checked(
            self.window
                .durable()?
                .closed_inbound_barrier(self.fixture, self.slot, self.route)
                .and_then(Ticket::wait),
            "Could not read the diagnostic cursor.",
        )?;
        require(actual == expected, "The diagnostic cursor did not match.")
    }

    fn outcome(&mut self) -> Checked<ClosedInboundNotice> {
        self.window
            .until("The diagnostic worker result did not settle.", |window| {
                window.durable_mut().ok()?.take_closed_inbound_result()
            })
    }

    fn apply(&mut self, step: ClosedFixtureStep, cursor: i64) -> Checked<ClosedInboundNotice> {
        checked(
            self.window.durable_mut()?.begin_closed_inbound(
                self.fixture,
                self.slot,
                self.route,
                step,
            ),
            "The diagnostic fixture input was not admitted.",
        )?;
        self.cursor(cursor)?;
        self.outcome()
    }

    fn receipt(&mut self, step: ClosedFixtureStep, expected: ClosedInboundReceipt) -> Checked<()> {
        checked(
            self.window.durable_mut()?.check_closed_inbound(
                self.fixture,
                self.slot,
                self.route,
                step,
            ),
            "Could not submit a diagnostic receipt read.",
        )?;
        require(
            matches!(self.outcome()?, ClosedInboundNotice::Checked(actual) if actual == expected),
            "The exact diagnostic receipt did not match.",
        )
    }

    fn check_live_rows(&mut self, ids: &[MessageId], quote: Option<MessageId>) -> Checked<()> {
        let chat = self.route.conversation();
        for step in [ClosedFixtureStep::First, ClosedFixtureStep::Second]
            .into_iter()
            .take(ids.len())
        {
            self.window.label(step.text(), false)?;
        }
        self.window
            .until("Stored local rows did not reconcile in Studio.", |window| {
                let id = window.studio.model.active_id()?;
                let model = window.studio.model.selected();
                let durable = window.durable().ok()?;
                (i64::try_from(id).ok()? == chat
                    && model.draft == DRAFT
                    && model.reply_to.and_then(|row| i64::try_from(row).ok()) == quote
                    && model.messages.len() == ids.len()
                    && model.messages.iter().zip(ids).all(|(message, saved)| {
                        i64::try_from(message.id).ok() == Some(*saved) && !message.mine
                    })
                    && durable.unread_badge(id) == Some(Badge::Count(ids.len()))
                    && window
                        .text(false, |text| text.ends_with(" · Recorded locally"))
                        .is_some())
                .then_some(())
            })
    }
}

fn persisted(path: &Path, chat: ConversationId, ids: [MessageId; 2]) -> Checked<Draft> {
    // Only after the actual Studio owner closes: an independent cold
    // readback of the synthetic profile, never a second writer.
    let store = checked(
        Store::open(path),
        "Could not reopen the diagnostic database.",
    )?;
    let summary = checked(
        store.conversation_summary(chat),
        "Could not read the diagnostic summary.",
    )?;
    let draft = checked(store.draft(chat), "Could not read the diagnostic draft.")?;
    let reading = checked(
        store.reading_position(chat),
        "Could not read the diagnostic reading position.",
    )?;
    let rows = checked(
        store.page(chat, None, 4),
        "Could not read the diagnostic history.",
    )?;
    let search = checked(
        store.search_messages(SearchText {
            query: QUERY,
            conversation: Some(chat),
            before: None,
            limit: 4,
        }),
        "Could not search the diagnostic history.",
    )?;
    require(
        summary.latest == Some(ids[1])
            && summary.unread == 2
            && summary.preferences.read_through == 0
            && !summary.preferences.marked_unread
            && reading.position == ReadingPosition::Latest
            && reading.version.revision() == 0
            && draft.version.revision() > 0
            && draft.text == DRAFT
            && draft.reply_to == Some(ids[0])
            && rows.len() == 2
            && rows
                .iter()
                .zip([
                    (ids[1], ClosedFixtureStep::Second),
                    (ids[0], ClosedFixtureStep::First),
                ])
                .all(|(row, (id, step))| {
                    row.id == id
                        && row.conversation == chat
                        && row.delivery == Delivery::Received
                        && row.body == step.text()
                        && row.reply_to.is_none()
                })
            && search.rows == rows
            && search.next_before.is_none(),
        "The persisted diagnostic history, search, unread or draft did not match.",
    )?;
    Ok(draft)
}

fn prove(fixture: &ClosedInboundFixture) -> Checked<()> {
    let primary = ClosedWorkspaceSlot::Primary;
    let other = ClosedWorkspaceSlot::Other;
    let path = fixture.path(primary);
    let other_path = fixture.path(other);
    let (first, second) = (ClosedFixtureStep::First, ClosedFixtureStep::Second);

    let mut window = Window::open(fixture, primary)?;
    let chat = window.create()?;
    window.save_draft()?;
    let mut current = OwnedWindow::bind(window, fixture, primary, chat)?;
    current.window.key(Key::K, Modifiers::COMMAND);
    current.window.type_text(QUERY);
    current
        .window
        .label("No matching chats or messages", true)?;
    current.cursor(0)?;
    current.receipt(first, ClosedInboundReceipt::Missing)?;
    require(
        matches!(
            current.apply(second, 0)?,
            ClosedInboundNotice::Failed(WorkerError::Local(StoreError::InboundGap {
                expected: 1,
                found: 2,
            }))
        ),
        "The diagnostic accepted an input before its predecessor.",
    )?;
    current.receipt(first, ClosedInboundReceipt::Missing)?;
    let ClosedInboundNotice::Applied(earlier) = current.apply(first, 1)? else {
        return Err(CheckError("The first diagnostic input was not applied."));
    };
    current.check_live_rows(&[earlier], None)?;
    current.window.label("Messages · 1", true)?;
    current.window.save_quote(earlier)?;
    let ClosedInboundNotice::Applied(latest) = current.apply(second, 2)? else {
        return Err(CheckError("The second diagnostic input was not applied."));
    };
    require(
        earlier > 0 && latest > earlier,
        "The diagnostic row identities were not ordered.",
    )?;
    let ids = [earlier, latest];
    current.check_live_rows(&ids, Some(earlier))?;
    current.window.label("Messages · 2", true)?;
    let old_route = current.route;
    current.window.close()?;
    let saved = persisted(&path, chat, ids)?;

    let mut empty = Window::open(fixture, other)?;
    require(
        empty.create()? == chat,
        "The isolation fixture did not reuse the numeric chat ID.",
    )?;
    let mut isolated = OwnedWindow::bind(empty, fixture, other, chat)?;
    require(
        matches!(
            isolated
                .window
                .durable_mut()?
                .begin_closed_inbound(fixture, other, old_route, first),
            Err(WorkerError::Local(StoreError::MissingReference))
        ),
        "The diagnostic accepted a foreign workspace route.",
    )?;
    isolated.cursor(0)?;
    isolated.receipt(first, ClosedInboundReceipt::Missing)?;
    require(
        isolated.window.studio.model.selected().messages.is_empty(),
        "The other workspace displayed a diagnostic row.",
    )?;
    isolated.window.close()?;
    let unrelated = checked(
        Store::open(&other_path),
        "Could not reopen the other diagnostic workspace.",
    )?;
    require(
        checked(
            unrelated.page(chat, None, 4),
            "Could not read the other diagnostic workspace.",
        )?
        .is_empty(),
        "The other workspace stored a diagnostic row.",
    )?;
    drop(unrelated);

    let mut window = Window::open(fixture, primary)?;
    window.label("Choose a chat", false)?;
    window.click(CHAT, true)?;
    let mut reopened = OwnedWindow::bind(window, fixture, primary, chat)?;
    reopened.check_live_rows(&ids, Some(earlier))?;
    reopened.receipt(first, ClosedInboundReceipt::Stored(earlier))?;
    reopened.receipt(second, ClosedInboundReceipt::Stored(latest))?;
    require(
        matches!(reopened.apply(first, 2)?, ClosedInboundNotice::Replayed(id) if id == earlier),
        "The replay did not resolve to the earlier saved diagnostic row.",
    )?;
    reopened.check_live_rows(&ids, Some(earlier))?;
    reopened.window.key(Key::K, Modifiers::COMMAND);
    reopened.window.type_text(QUERY);
    reopened.window.label("Messages · 2", true)?;
    reopened.window.close()?;
    require(
        persisted(&path, chat, ids)? == saved,
        "The exact diagnostic draft changed after reopening.",
    )?;
    Ok(())
}

pub(crate) fn run() -> Checked<()> {
    let fixture = checked(
        ClosedInboundFixture::new(),
        "Could not create private diagnostic storage.",
    )?;
    let result = prove(&fixture);
    let cleanup = fixture.close();
    result?;
    checked(cleanup, "Could not remove private diagnostic storage.")?;
    println!(
        "Closed inbound check passed: local fixture stored, replayed, and reopened; no delivery."
    );
    Ok(())
}
