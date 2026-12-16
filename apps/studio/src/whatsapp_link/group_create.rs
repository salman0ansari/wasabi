//! A new ordinary group from individually chosen exact saved contacts.
//! Nothing is sent on open, selection, typing, or local review.
use eframe::egui::{self, Context, Id, Key};
use std::{collections::BTreeMap, sync::atomic::Ordering, time::Duration};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{
        LinkedChat,
        contacts::{GroupMemberChoice, LinkedDirectory},
        group_create::{CreatedGroup, MAX_CREATE_MEMBERS, MemberRoute, MemberSelection},
    },
};

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{GroupCreateOutcome, MAX_NEW_GROUP_NAME, Scope, new_group_name_valid},
};
use crate::{durable_text::DurableText, shell};

const POLL: Duration = Duration::from_millis(65);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Owner {
    window: u64,
    actor: u128,
    selection: u64,
    epoch: u64,
    account: Scope,
}

impl Owner {
    fn owns_connection(self, ctx: &Context, store: &DurableText, worker: &Session) -> bool {
        store.is_workspace()
            && self.actor == store.reading_scope_nonce()
            && self.window == shell::view_session_id(ctx)
            && self.epoch == worker.epoch
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(),Status::Linked(scope) if scope==self.account)
            && !ctx.input(|i| i.viewport().close_requested())
    }
    fn current(self, ctx: &Context, store: &DurableText, worker: &Session) -> bool {
        self.owns_connection(ctx, store, worker)
            && self.selection == shell::selection_generation(ctx)
            && !ctx.input(|i| i.key_pressed(Key::Escape))
    }
    fn id(self, field: &'static str) -> Id {
        Id::new((
            "whatsapp-create-group",
            self.window,
            self.selection,
            self.epoch,
            field,
        ))
    }
}

#[derive(Clone)]
struct Person {
    choice: GroupMemberChoice,
    label: String,
    ending: String,
}

impl Person {
    fn display(&self) -> String {
        format!("{} · Ends in {}", self.label, self.ending)
    }
    fn review(&self) -> MemberSelection {
        MemberSelection {
            choice: self.choice,
            label: self.label.clone(),
            ending: self.ending.clone(),
        }
    }
}

struct Draft {
    title: String,
    filter: String,
    candidates: Vec<Person>,
    selected: Vec<Person>,
    ambiguous: usize,
}

impl Draft {
    fn from_directory(directory: LinkedDirectory) -> Option<Self> {
        if directory.contacts_incomplete {
            return None;
        }
        let mut unique: BTreeMap<(String, String), Option<Person>> = BTreeMap::new();
        for row in directory.rows {
            if let (Some(choice), Some(ending)) = (row.group_member, row.phone_ending)
                && ending.len() == 4
                && ending.bytes().all(|b| b.is_ascii_digit())
            {
                let key = (row.caption.to_lowercase(), ending.clone());
                unique
                    .entry(key)
                    .and_modify(|prior| *prior = None)
                    .or_insert_with(|| {
                        Some(Person {
                            choice,
                            label: row.caption,
                            ending,
                        })
                    });
            }
        }
        let ambiguous = unique.values().filter(|person| person.is_none()).count();
        Some(Self {
            title: String::new(),
            filter: String::new(),
            selected: Vec::new(),
            candidates: unique.into_values().flatten().collect(),
            ambiguous,
        })
    }
}

enum Phase {
    Load(Ticket<LinkedDirectory>),
    Pick(Draft),
    Review(Draft),
    Authorize(String, Ticket<Vec<MemberRoute>>),
    Waiting,
    Save(Scope, Ticket<LinkedChat>),
    Note(&'static str),
}

struct View {
    owner: Owner,
    phase: Phase,
    armed: bool,
}

#[derive(Clone, Copy, Default)]
enum Action {
    #[default]
    None,
    Review,
    Back,
    Confirm,
    Close,
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    view: Option<View>,
    pending: Option<(Owner, u64)>,
    editors: Option<(Context, Owner)>,
}

impl Panel {
    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    fn clear_editors(&mut self) {
        if let Some((ctx, owner)) = self.editors.take() {
            for field in ["title", "filter"] {
                let id = owner.id(field);
                egui::text_edit::TextEditState::default().store(&ctx, id);
                ctx.memory_mut(|memory| memory.surrender_focus(id));
            }
        }
    }

    pub(super) fn close(&mut self) {
        self.view = None;
        self.clear_editors();
    }

    pub(super) fn open(&mut self, ctx: &Context, store: &DurableText, worker: &Session) {
        let Status::Linked(account) = worker.status() else {
            return;
        };
        let owner = Owner {
            window: shell::view_session_id(ctx),
            actor: store.reading_scope_nonce(),
            selection: shell::selection_generation(ctx),
            epoch: worker.epoch,
            account,
        };
        if !owner.current(ctx, store, worker) || self.pending.is_some() {
            return;
        }
        let phase = if worker.contacts_incomplete.load(Ordering::Acquire) {
            Phase::Note(
                "The saved WhatsApp contact list is incomplete. No group can be created from it.",
            )
        } else {
            match store.whatsapp_directory(account) {
                Ok(ticket) => Phase::Load(ticket),
                Err(_) => Phase::Note("Couldn’t load exact saved WhatsApp contacts."),
            }
        };
        self.editors = Some((ctx.clone(), owner));
        self.view = Some(View {
            owner,
            phase,
            armed: false,
        });
        ctx.request_repaint();
    }

    pub(super) fn poll(&mut self, ctx: &Context, store: &DurableText, session: Option<&Session>) {
        let epoch = session.map(|s| s.epoch);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.close();
            self.pending = None;
        }
        let Some(worker) = session else {
            return;
        };
        if self
            .view
            .as_ref()
            .is_some_and(|v| !v.owner.current(ctx, store, worker))
        {
            self.close();
        }
        let Some((owner, sequence)) = self.pending else {
            return;
        };
        let outcome = match worker.group_create_results.try_recv() {
            Ok((id, scope, outcome)) if id == sequence && scope == owner.account => outcome,
            Err(std::sync::mpsc::TryRecvError::Empty) if worker.live.load(Ordering::Acquire) => {
                ctx.request_repaint_after(POLL);
                return;
            }
            _ => GroupCreateOutcome::Unknown,
        };
        self.pending = None;
        let phase = match outcome {
            GroupCreateOutcome::NotStarted => Phase::Note(
                "Wasabi did not start group creation. Check the saved contacts and connection.",
            ),
            GroupCreateOutcome::PreviouslyAttempted => Phase::Note(
                "This exact name and set of contacts already has an attempt in this protocol store. Wasabi won’t repeat it.",
            ),
            GroupCreateOutcome::Unknown => Phase::Note(
                "Couldn’t confirm whether WhatsApp created the group. Check WhatsApp; Wasabi won’t retry.",
            ),
            GroupCreateOutcome::Created(group) => {
                if !owner.owns_connection(ctx, store, worker) {
                    Phase::Note(
                        "WhatsApp reported a group, but the selected Workspace changed before it could be saved.",
                    )
                } else {
                    let peer = group.peer;
                    let created = CreatedGroup {
                        peer,
                        route: group.route,
                        subject: group.subject,
                    };
                    match store.save_created_whatsapp_group(owner.account, created) {
                        Ok(ticket) => Phase::Save(peer, ticket),
                        Err(_) => Phase::Note(
                            "WhatsApp reported that the group was created, but Wasabi couldn’t save it here. Check WhatsApp.",
                        ),
                    }
                }
            }
        };
        // If the review is already gone, an accepted save still records the
        // real group in its own Workspace. It never changes selection.
        if let Some(view) = self
            .view
            .as_mut()
            .filter(|v| v.owner == owner && matches!(v.phase, Phase::Waiting))
        {
            view.phase = phase;
        }
        ctx.request_repaint();
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        store: &DurableText,
        session: Option<&Session>,
    ) -> Option<LinkedChat> {
        let mut view = self.view.take()?;
        let owner = view.owner;
        let Some(worker) = session.filter(|worker| owner.current(ctx, store, worker)) else {
            self.clear_editors();
            return None;
        };
        if let Phase::Load(ticket) = &view.phase
            && let Some(result) = ticket.poll()
        {
            view.phase = match result.ok().and_then(Draft::from_directory) {
                Some(draft) => Phase::Pick(draft),
                None => {
                    Phase::Note("Couldn’t verify the saved contacts allowed for group creation.")
                }
            };
        }
        let clean_contacts = !worker.contacts_incomplete.load(Ordering::Acquire);
        let dialog=egui::Modal::new(owner.id("dialog")).show(ctx,|ui|{
            ui.set_width(460.0);
            ui.heading("New WhatsApp group");
            let mut action=Action::None;
            match &mut view.phase{
                Phase::Pick(draft)=>{
                    ui.label("Group name");
                    ui.add(egui::TextEdit::singleline(&mut draft.title).id(owner.id("title"))
                        .char_limit(MAX_NEW_GROUP_NAME).desired_width(435.).hint_text("Name for the group"));
                    ui.label(format!("{} of {MAX_CREATE_MEMBERS} contacts selected",draft.selected.len()));
                    if draft.ambiguous>0 {
                        ui.weak("Saved contacts with indistinguishable names and phone endings aren’t selectable here.");
                    }
                    ui.add(egui::TextEdit::singleline(&mut draft.filter).id(owner.id("filter"))
                        .char_limit(80).desired_width(435.).hint_text("Filter saved contacts"));
                    let query=draft.filter.trim().to_lowercase();
                    let visible=draft.candidates.iter().filter(|p|query.is_empty()
                        ||p.label.to_lowercase().contains(&query)||p.ending.contains(&query)).collect::<Vec<_>>();
                    if visible.is_empty(){ui.weak("No matching saved contacts.");}
                    egui::ScrollArea::vertical().max_height(242.).show_rows(ui,24.,visible.len(),|ui,range|{
                        for index in range{
                            let person=visible[index];
                            let at=draft.selected.iter().position(|picked|picked.choice==person.choice);
                            let mut checked=at.is_some();
                            let can_select=clean_contacts&&(checked||draft.selected.len()<MAX_CREATE_MEMBERS);
                            if ui.add_enabled(can_select,egui::Checkbox::new(&mut checked,person.display())).changed(){
                                if let Some(index)=at{draft.selected.remove(index);}else{draft.selected.push(person.clone());}
                            }
                        }
                    });
                    let button=ui.add_enabled(view.armed&&clean_contacts&&!draft.selected.is_empty()
                        &&new_group_name_valid(draft.title.trim()),egui::Button::new("Review group…"));
                    if fresh_activation(ctx,&button){action=Action::Review;}
                }
                Phase::Review(draft)=>{
                    ui.strong(draft.title.trim());
                    ui.label("These exact saved contacts will be submitted to WhatsApp:");
                    for person in &draft.selected{ui.label(person.display());}
                    ui.weak("WhatsApp may refuse to add some contacts. Wasabi won’t send fallback invitations or repeat an uncertain request.");
                    let button=ui.add_enabled(view.armed&&clean_contacts&&self.pending.is_none(),
                        egui::Button::new("Confirm create on WhatsApp"));
                    if fresh_activation(ctx,&button){action=Action::Confirm;}
                    if ui.button("Change selection").clicked(){action=Action::Back;}
                }
                Phase::Load(_)|Phase::Authorize(..)|Phase::Save(..)=>{
                    ui.spinner();
                    ctx.request_repaint_after(POLL);
                }
                Phase::Waiting=>{
                    ui.spinner();
                    ui.label("Waiting for WhatsApp’s group-creation result. Closing does not cancel an already submitted request.");
                }
                Phase::Note(note)=>{ui.label(*note);}
            }
            if !clean_contacts {
                ui.weak("The saved contact list became incomplete. Wasabi won’t submit a group request from it.");
            }
            if ui.button("Back to chats").clicked(){Action::Close}else{action}
        });
        if dialog.should_close() || matches!(dialog.inner, Action::Close) {
            self.clear_editors();
            ctx.request_repaint();
            return None;
        }
        if !matches!(dialog.inner, Action::None) {
            view.armed = false;
            ctx.request_repaint();
        }
        view.phase = match (dialog.inner, view.phase) {
            (Action::Review, Phase::Pick(draft)) => {
                self.clear_editors();
                Phase::Review(draft)
            }
            (Action::Back, Phase::Review(draft)) => {
                self.editors = Some((ctx.clone(), owner));
                Phase::Pick(draft)
            }
            (Action::Confirm, Phase::Review(draft)) if clean_contacts => {
                match store.review_group_create(
                    owner.account,
                    draft.selected.iter().map(Person::review).collect(),
                ) {
                    Ok(ticket) => Phase::Authorize(draft.title.trim().to_owned(), ticket),
                    Err(_) => Phase::Note(
                        "Couldn’t recheck the exact saved contacts. No group request was submitted.",
                    ),
                }
            }
            (_, Phase::Authorize(title, ticket)) => match ticket.poll() {
                None => Phase::Authorize(title, ticket),
                Some(Ok(routes))
                    if owner.current(ctx, store, worker)
                        && clean_contacts
                        && self.pending.is_none() =>
                {
                    if let Some(sequence) = worker.create_group(owner.account, title, routes) {
                        self.pending = Some((owner, sequence));
                        Phase::Waiting
                    } else {
                        Phase::Note("Couldn’t submit the group request.");
                    }
                }
                _ => Phase::Note(
                    "The saved contacts changed or could not be verified. No group request was submitted.",
                ),
            },
            (_, Phase::Save(peer, ticket)) => match ticket.poll() {
                None => Phase::Save(peer, ticket),
                Some(Ok(chat))
                    if chat.scope == owner.account
                        && chat.peer == peer
                        && chat.group.is_some()
                        && owner.current(ctx, store, worker) =>
                {
                    return Some(chat);
                }
                _ => Phase::Note(
                    "WhatsApp reported that the group was created, but Wasabi couldn’t open it here. Check WhatsApp.",
                ),
            },
            (_, phase) => phase,
        };
        if !view.armed
            && ctx.input(|i| {
                i.raw.events.is_empty()
                    && !i.pointer.any_down()
                    && !i.key_down(Key::Enter)
                    && !i.key_down(Key::Space)
            })
        {
            view.armed = true;
            ctx.request_repaint();
        }
        self.view = Some(view);
        None
    }
}
