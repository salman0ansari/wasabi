//! Actual native composer -> closed fixture adapter -> exact cold read.
//! The only inputs are this fixed script and the owner's disposable workspace.
use eframe::egui::{Id, Response};
use wasabi_backend::{
    ConversationId, Delivery, MessageId, SearchText, Store,
    application::Error as WorkerError,
    closed_outbound::{
        ClosedOutboundApply, ClosedOutboundSlot, ClosedOutboundSnapshot, ClosedOutboundState,
    },
    drafts::Draft,
    reading_positions::ReadingPosition,
};

use super::{
    CheckError, Checked, ClosedInboundFixture, ClosedWorkspaceSlot, Event, Key, Modifiers, Path,
    PointerButton, Window, checked, require,
};
use crate::durable_text::closed_outbound::{BoundClosedOutboundIntent, ClosedOutboundNotice};

const WORKSPACE: ClosedWorkspaceSlot = ClosedWorkspaceSlot::Primary;
const A: &str = "Closed outbound workbench";
const B: &str = "Closed outbound annex";
const UNSENT: &str = "Keep this unsent diagnostic note";
const QUERY: &str = "Synthetic closed outbox";

#[derive(Clone, Copy)]
struct Row {
    slot: ClosedOutboundSlot,
    id: MessageId,
    quote: Option<MessageId>,
    state: ClosedOutboundState,
}

impl Row {
    fn is(self, snapshot: ClosedOutboundSnapshot) -> bool {
        snapshot.message == self.id && snapshot.state == self.state
    }

    fn delivery(self) -> (Delivery, &'static str) {
        match self.state {
            ClosedOutboundState::Queued => (Delivery::Queued, " · Queued locally"),
            ClosedOutboundState::Leased => (Delivery::Leased, " · Claimed in store"),
            ClosedOutboundState::Uncertain => (Delivery::Uncertain, " · Needs review"),
            ClosedOutboundState::FixtureAccepted => {
                (Delivery::Confirmed, " · Marked confirmed in store")
            }
        }
    }
}

struct Suite<'a> {
    window: Window,
    fixture: &'a ClosedInboundFixture,
}

impl<'a> Suite<'a> {
    fn open(fixture: &'a ClosedInboundFixture) -> Checked<Self> {
        Ok(Self {
            window: Window::open(fixture, WORKSPACE)?,
            fixture,
        })
    }

    fn create(&mut self, label: &str) -> Checked<ConversationId> {
        self.window.click("New chat", true)?;
        self.window.label("Create chat", false)?;
        self.window.type_text(label);
        self.window.key(Key::Enter, Modifiers::NONE);
        self.wait_chat(label, None)
    }

    fn wait_chat(
        &mut self,
        label: &str,
        expected: Option<ConversationId>,
    ) -> Checked<ConversationId> {
        self.window
            .until("The outbound diagnostic chat did not settle.", |window| {
                let id = window.studio.model.active_id()?;
                let identity = i64::try_from(id).ok()?;
                (window.studio.model.selected().name == label
                    && expected.is_none_or(|wanted| wanted == identity)
                    && !window.durable().ok()?.locked(id))
                .then_some(identity)
            })
    }

    fn select(&mut self, label: &str, chat: ConversationId) -> Checked<()> {
        self.window.click(label, true)?;
        self.wait_chat(label, Some(chat))?;
        Ok(())
    }

    fn reply(&mut self, target: Row) -> Checked<()> {
        // A queue acknowledgement clears the editor before its exact empty
        // saved baseline has loaded. Do not act on a newly drawn row while
        // that draft read can still replace the editor or its quote.
        self.window.until(
            "The composer did not reload after queueing, before Reply.",
            |window| {
                let active = window.studio.model.active_id()?;
                (!window.durable().ok()?.locked(active)).then_some(())
            },
        )?;
        let active = self
            .window
            .studio
            .model
            .active_id()
            .ok_or(CheckError("There was no active chat for the actual Reply."))?;
        let selection = crate::shell::selection_generation(&self.window.context);
        self.window
            .pointer(target.slot.text(), false, PointerButton::Secondary)?;
        self.window.click("Reply", false)?;
        require(
            self.window.studio.model.selected().reply_to.and_then(to_id) == Some(target.id),
            "The diagnostic reply did not target the exact saved row.",
        )?;
        let menu_open = |window: &Window| {
            crate::timeline::durable_message_menu_open(&window.context, active, selection)
        };
        if menu_open(&self.window) {
            // A Reply can set the quote while its row popup remains live.
            // Ordinary outside dismissal preserves the quote; Escape could
            // instead be interpreted by the composer as Cancel reply.
            self.window
                .click("Offline workspace · Delivery off", true)?;
        }
        self.window.until(
            "The actual Reply menu did not dismiss with the same chat and quote.",
            |window| {
                let chat = window.studio.model.active_chat()?;
                (chat.id == active
                    && crate::shell::selection_generation(&window.context) == selection
                    && chat.reply_to.and_then(to_id) == Some(target.id)
                    && !menu_open(window))
                .then_some(())
            },
        )
    }

    fn editor_response(window: &Window) -> Option<Response> {
        let chat = window.studio.model.active_id()?;
        // This is the exact persisted chat's native TextEdit widget, not a
        // painted hint, quote text, a button label or last-pass focus.
        let id = Id::new(("draft", chat));
        window.context.read_response(id).filter(|response| {
            response.enabled()
                && response.sense.senses_click()
                && response.interact_rect.is_positive()
        })
    }

    fn editor_has_focus(window: &Window) -> bool {
        Self::editor_response(window)
            .is_some_and(|editor| window.context.memory(|memory| memory.has_focus(editor.id)))
    }

    fn explain_editor(window: &Window, stage: &'static str, point: &'static str) {
        // Failure-only diagnostics for script-owned synthetic frames. No
        // body, draft, name, identity, profile path or widget ID is logged.
        let Some(chat) = window.studio.model.active_id() else {
            eprintln!("closed outbound editor stage={stage} point={point}: no active chat");
            return;
        };
        let ctx = &window.context;
        let expected = Id::new(("draft", chat));
        let editor = ctx.read_response(expected);
        let pointer = ctx.pointer_hover_pos();
        let (any_focus, exact_focus, popup) = ctx.memory(|memory| {
            (
                memory.focused().is_some(),
                memory.has_focus(expected),
                memory.any_popup_open(),
            )
        });
        let registered = editor.as_ref().map(|editor| {
            (
                editor.enabled(),
                editor.sense.senses_click(),
                editor.interact_rect.is_positive(),
                editor.contains_pointer(),
                editor.hovered(),
                pointer.is_some_and(|pos| editor.interact_rect.contains(pos)),
                pointer.is_some_and(|pos| ctx.layer_id_at(pos) == Some(editor.layer_id)),
            )
        });
        let modal = window.durable().ok().map(|durable| {
            (
                durable.locked(chat),
                durable.new_chat_dialog_open(),
                durable.group_dialog_open(),
                durable.image_dialog_open(),
                durable.message_stars_open(),
                durable.forward_dialog_open(),
                durable.scoped_editor_open(),
                crate::timeline::durable_message_menu_open(
                    ctx,
                    chat,
                    crate::shell::selection_generation(ctx),
                ),
            )
        });
        eprintln!(
            "closed outbound editor stage={stage} point={point}: window_focus={}, any_focus={any_focus}, exact_focus={exact_focus}, popup={popup}, palette={}, present_pointer={} editor(enabled,click,clip,contains,hover,inside,layer)={registered:?} owner(draft,new,group,media,stars,forward,scoped,message_menu)={modal:?}",
            ctx.input(|input| input.focused),
            crate::command_palette::is_open(ctx),
            pointer.is_some(),
        );
    }

    fn focus_editor(
        &mut self,
        stage: &'static str,
        point: &'static str,
        focus_failure: &'static str,
    ) -> Checked<()> {
        // Actual Reply can focus the composer. If not, hit the live
        // interactive rectangle read from egui, never the moving glyphs.
        self.window.frame(Vec::new());
        if !Self::editor_has_focus(&self.window) {
            let location = self.window.until(
                "The active composer did not expose an enabled, hovered text field.",
                |window| {
                    let before = Self::editor_response(window)?;
                    let pos = before.interact_rect.center();
                    window.frame(vec![Event::PointerMoved(pos)]);
                    let after = Self::editor_response(window)?;
                    (after.id == before.id && after.interact_rect.contains(pos) && after.hovered())
                        .then_some(pos)
                },
            );
            if location.is_err() {
                Self::explain_editor(&self.window, stage, point);
            }
            let pos = location?;
            let button = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            // Do not inspect widget responses within a pressed pass;
            // let egui apply the real click and then inspect neutral focus.
            self.window.frame(vec![button(true)]);
            self.window.frame(vec![button(false)]);
        }
        let focused = self.window.until(focus_failure, |window| {
            Self::editor_has_focus(window).then_some(())
        });
        if focused.is_err() {
            Self::explain_editor(&self.window, stage, point);
        }
        focused
    }

    fn draft(
        &mut self,
        stage: &'static str,
        text: &str,
        quote: Option<MessageId>,
        save_failure: &'static str,
    ) -> Checked<()> {
        self.window.until(
            "The empty composer did not settle with the expected quote.",
            |window| {
                let chat = window.studio.model.active_chat()?;
                (chat.draft.is_empty()
                    && chat.reply_to.and_then(to_id) == quote
                    && !window.durable().ok()?.locked(chat.id))
                .then_some(())
            },
        )?;
        self.focus_editor(
            stage,
            "before-text",
            "The actual composer was not focused before typing.",
        )?;
        self.window.type_text(text);
        let selected = self.window.studio.model.selected();
        require(
            selected.draft == text && selected.reply_to.and_then(to_id) == quote,
            "The focused composer did not keep the entered text and exact quote.",
        )?;
        self.window.until(save_failure, |window| {
            let model = &window.studio.model;
            let selected = model.active_chat()?;
            let durable = window.durable().ok()?;
            (selected.draft == text
                && selected.reply_to.and_then(to_id) == quote
                && durable.unsaved_chat(model).is_none()
                && !durable.submitting())
            .then_some(())
        })?;
        // If normal layout released focus on save, require another genuine
        // TextEdit hit and its exact native focus before the later Enter.
        self.focus_editor(
            stage,
            "after-save",
            "The saved composer did not hold focus after persistence.",
        )
    }

    fn queue(
        &mut self,
        chat: ConversationId,
        slot: ClosedOutboundSlot,
        quote: Option<MessageId>,
    ) -> Checked<Row> {
        let (stage, save_failure) = match slot {
            ClosedOutboundSlot::Head => ("head", "The outgoing head draft did not save."),
            ClosedOutboundSlot::Follower => (
                "follower",
                "The outgoing quoted follower draft did not save.",
            ),
            ClosedOutboundSlot::Independent => (
                "independent",
                "The outgoing independent draft did not save.",
            ),
        };
        self.draft(stage, slot.text(), quote, save_failure)?;
        // No override of the real draft receipt, request key, wall time or
        // draft-to-outbox operation: Enter is handled by the real composer.
        self.window.key(Key::Enter, Modifiers::NONE);
        let id = self.window.until(
            "The actual composer did not queue the diagnostic row.",
            |window| {
                let model = &window.studio.model;
                let selected = model.active_chat()?;
                if to_id(selected.id) != Some(chat)
                    || !selected.draft.is_empty()
                    || selected.reply_to.is_some()
                {
                    return None;
                }
                let mut candidates = selected.messages.iter().filter(|row| {
                    row.mine && row.text == slot.text() && row.reply_to.and_then(to_id) == quote
                });
                let row = candidates.next()?;
                (candidates.next().is_none()
                    && window.durable().ok()?.status(row.id) == Some("Queued locally"))
                .then(|| to_id(row.id))
                .flatten()
            },
        )?;
        let row = Row {
            slot,
            id,
            quote,
            state: ClosedOutboundState::Queued,
        };
        self.view(chat, &[row])?;
        Ok(row)
    }

    fn view(&mut self, chat: ConversationId, rows: &[Row]) -> Checked<()> {
        self.window
            .until("The expected outbound status did not render.", |window| {
                let model = &window.studio.model;
                let selected = model.active_chat()?;
                let durable = window.durable().ok()?;
                (to_id(selected.id) == Some(chat)
                    && rows.iter().all(|row| {
                        let (_, caption) = row.delivery();
                        selected.messages.iter().any(|visible| {
                            to_id(visible.id) == Some(row.id)
                                && visible.mine
                                && visible.text == row.slot.text()
                                && visible.reply_to.and_then(to_id) == row.quote
                                && durable.status(visible.id) == caption.strip_prefix(" · ")
                        }) && window.text(false, |text| text == row.slot.text()).is_some()
                            && window.text(false, |text| text.ends_with(caption)).is_some()
                    }))
                .then_some(())
            })
    }

    fn attest(&self, chat: ConversationId, row: Row) -> Checked<BoundClosedOutboundIntent> {
        let durable = self.window.durable()?;
        let route = checked(
            durable.closed_outbound_route(self.fixture, WORKSPACE, chat),
            "Could not submit the closed outbound route read.",
        )?;
        let route = checked(route.wait(), "Could not read the closed outbound route.")?;
        let intent = checked(
            durable.closed_outbound_row(self.fixture, WORKSPACE, route, row.slot, row.id),
            "Could not submit the exact queued-row check.",
        )?;
        checked(intent.wait(), "Could not attest the exact queued row.")
    }

    fn outcome(&mut self) -> Checked<ClosedOutboundNotice> {
        let notice = self.window.until(
            "The outbound diagnostic command did not settle.",
            |window| window.durable_mut().ok()?.take_closed_outbound_result(),
        )?;
        match notice {
            ClosedOutboundNotice::Failed(WorkerError::WorkerClosed) => {
                Err(CheckError("The closed outbound worker stopped."))
            }
            ClosedOutboundNotice::Failed(_) => Err(CheckError(
                "The closed outbound worker refused the operation.",
            )),
            notice => Ok(notice),
        }
    }

    fn apply(
        &mut self,
        intent: BoundClosedOutboundIntent,
        observe: bool,
    ) -> Checked<ClosedOutboundNotice> {
        checked(
            self.window.durable_mut()?.begin_closed_outbound(
                self.fixture,
                WORKSPACE,
                intent,
                observe,
            ),
            "The closed outbound operation was not admitted.",
        )?;
        self.outcome()
    }

    fn status(&mut self, intent: BoundClosedOutboundIntent, expected: Row) -> Checked<()> {
        checked(
            self.window
                .durable_mut()?
                .check_closed_outbound(self.fixture, WORKSPACE, intent),
            "The exact outbound status read was not admitted.",
        )?;
        require(
            matches!(self.outcome()?, ClosedOutboundNotice::Checked(snapshot) if expected.is(snapshot)),
            "The exact persisted outbound status did not match.",
        )
    }

    fn observe_fts(&mut self) -> Checked<()> {
        self.window.key(Key::K, Modifiers::COMMAND);
        self.window.type_text(QUERY);
        self.window.label("Messages · 3", true)?;
        self.window.key(Key::Escape, Modifiers::NONE);
        require(
            self.window.studio.model.query.is_empty(),
            "The closed outbound search did not dismiss.",
        )
    }
}

fn to_id(raw: u64) -> Option<i64> {
    i64::try_from(raw).ok().filter(|id| *id > 0)
}

fn persisted(
    path: &Path,
    chat: ConversationId,
    expected_newest_first: &[Row],
    draft_text: &str,
    draft_quote: Option<MessageId>,
) -> Checked<Draft> {
    // Open only after the Studio owner joins. This is cold readback, not
    // an extra writer/dispatcher and not a new attempt on any fixture row.
    let store = checked(
        Store::open(path),
        "Could not reopen the closed outbound database.",
    )?;
    let rows = checked(
        store.page(chat, None, 4),
        "Could not read saved outbound history.",
    )?;
    let draft = checked(
        store.draft(chat),
        "Could not read the outbound diagnostic draft.",
    )?;
    let summary = checked(
        store.conversation_summary(chat),
        "Could not read the outbound diagnostic summary.",
    )?;
    let reading = checked(
        store.reading_position(chat),
        "Could not read the outbound diagnostic viewpoint.",
    )?;
    let found = checked(
        store.search_messages(SearchText {
            query: QUERY,
            conversation: Some(chat),
            before: None,
            limit: 4,
        }),
        "Could not search saved outbound history.",
    )?;
    require(
        rows.len() == expected_newest_first.len()
            && rows
                .iter()
                .zip(expected_newest_first)
                .all(|(row, expected)| {
                    row.id == expected.id
                        && row.conversation == chat
                        && row.body == expected.slot.text()
                        && row.reply_to == expected.quote
                        && row.delivery == expected.delivery().0
                })
            && found.rows == rows
            && found.next_before.is_none()
            && summary.latest == expected_newest_first.first().map(|row| row.id)
            && summary.unread == 0
            && summary.preferences.read_through == 0
            && !summary.preferences.marked_unread
            && reading.position == ReadingPosition::Latest
            && reading.version.revision() == 0
            && draft.text == draft_text
            && draft.reply_to == draft_quote,
        "Saved outbound history, search, draft, unread or reading state did not match.",
    )?;
    Ok(draft)
}

fn prove(fixture: &ClosedInboundFixture) -> Checked<()> {
    use ClosedOutboundSlot::{Follower, Head, Independent};

    let mut suite = Suite::open(fixture)?;
    suite
        .window
        .label("Offline workspace · Delivery off", true)?;
    suite.window.label("No chats yet", false)?;
    require(
        suite.window.studio.model.chats.is_empty(),
        "The closed outbound workspace was not fresh.",
    )?;
    let a = suite.create(A)?;
    let mut head = suite.queue(a, Head, None)?;
    suite.reply(head)?;
    let follower = suite.queue(a, Follower, Some(head.id))?;
    suite.reply(follower)?;
    suite.draft(
        "retained-draft",
        UNSENT,
        Some(follower.id),
        "The retained unsent quoted draft did not save.",
    )?;

    let b = suite.create(B)?;
    require(
        a != b,
        "The outbound fixture chats did not have distinct identities.",
    )?;
    let mut independent = suite.queue(b, Independent, None)?;
    require(
        head.id < follower.id && follower.id < independent.id,
        "The native outbound saves did not produce three ordered rows.",
    )?;
    suite.observe_fts()?;

    let head_intent = suite.attest(a, head)?;
    let follower_intent = suite.attest(a, follower)?;
    let independent_intent = suite.attest(b, independent)?;
    suite.select(A, a)?;
    head.state = ClosedOutboundState::Uncertain;
    require(
        matches!(
            suite.apply(head_intent, true)?,
            ClosedOutboundNotice::Applied(ClosedOutboundApply::Applied(snapshot)) if head.is(snapshot)
        ),
        "The head did not enter the actual fixture uncertainty state.",
    )?;
    suite.view(a, &[head, follower])?;
    require(
        matches!(
            suite.apply(follower_intent, true)?,
            ClosedOutboundNotice::Applied(ClosedOutboundApply::Blocked)
        ),
        "The same-chat follower was not held behind the uncertain head.",
    )?;
    suite.status(follower_intent, follower)?;
    // The targeted blocked probe must not claim the other eligible chat.
    suite.status(independent_intent, independent)?;

    suite.select(B, b)?;
    require(
        matches!(
            suite.apply(independent_intent, false)?,
            ClosedOutboundNotice::Unknown
        ),
        "The driver did not abandon the accepted outbound actor ticket.",
    )?;
    // A dropped reply cannot itself publish an accepted projection. Do
    // not submit Independent again; dispatch only its exact ordered Check.
    suite.view(b, &[independent])?;
    require(
        suite
            .window
            .text(false, |text| text.ends_with(" · Marked confirmed in store"))
            .is_none(),
        "An accepted status appeared before the closed fixture check.",
    )?;
    independent.state = ClosedOutboundState::FixtureAccepted;
    suite.status(independent_intent, independent)?;
    suite.view(b, &[independent])?;
    suite.window.close()?;

    let path = fixture.path(WORKSPACE);
    let saved_draft = persisted(&path, a, &[follower, head], UNSENT, Some(follower.id))?;
    persisted(&path, b, &[independent], "", None)?;

    let mut cold = Suite::open(fixture)?;
    cold.window.label("Choose a chat", false)?;
    cold.select(A, a)?;
    cold.view(a, &[head, follower])?;
    require(
        cold.window.studio.model.selected().draft == UNSENT
            && cold.window.studio.model.selected().reply_to.and_then(to_id) == Some(follower.id),
        "The unsent quoted draft did not reopen in Studio.",
    )?;
    for (chat, row) in [(a, head), (a, follower), (b, independent)] {
        let intent = cold.attest(chat, row)?;
        cold.status(intent, row)?;
    }
    cold.select(B, b)?;
    cold.view(b, &[independent])?;
    cold.observe_fts()?;
    cold.window.close()?;
    require(
        persisted(&path, a, &[follower, head], UNSENT, Some(follower.id))? == saved_draft,
        "The diagnostic draft changed during cold verification.",
    )?;
    persisted(&path, b, &[independent], "", None)?;
    Ok(())
}

pub(crate) fn run() -> Checked<()> {
    let fixture = checked(
        ClosedInboundFixture::new(),
        "Could not create closed outbound scratch storage.",
    )?;
    let result = prove(&fixture);
    let cleanup = fixture.close();
    result?;
    checked(cleanup, "Could not remove closed outbound scratch storage.")?;
    println!(
        "Closed outbound check passed: local fixture settled and reopened; no provider delivery."
    );
    Ok(())
}
