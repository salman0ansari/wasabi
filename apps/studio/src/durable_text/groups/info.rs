//! Scoped local Group info form. Only a verified enrolled slot can read it;
//! only a fresh local owner or administrator can obtain an edit token.

use std::{cmp::Ordering, collections::BTreeMap, num::NonZeroU64, ops::Range, time::Duration};

use eframe::egui::{
    self, Context, Event, Id, Key, Modifiers, PointerButton, Response, TextBuffer, Ui,
};
use wasabi_backend::{
    ConversationId, Error as StoreError,
    application::{Error, LocalApplication, Ticket},
    group_info::{
        GroupDescription, GroupInfo, GroupInfoPatch, GroupInfoStamp, GroupTitle,
        MAX_GROUP_DESCRIPTION_BYTES as DESCRIPTION_BYTES, MAX_GROUP_TITLE_BYTES as TITLE_BYTES,
        SetGroupInfoOutcome,
    },
    groups::{FixtureActorId, FixtureRole},
};

const POLL: Duration = Duration::from_millis(25);
const UNAVAILABLE: &str = "Group info is unavailable for this local slot.";
const CHANGED: &str = "The group or your permission changed. Check current group info.";

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Owner {
    pub(super) window: NonZeroU64,
    pub(super) actor: u128,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Visit {
    owner: Owner,
    group: ConversationId,
    generation: u64,
}

#[derive(Clone, Copy)]
enum Read {
    Open,
    Edit(GroupInfoStamp),
    Check(GroupInfoStamp, Proof),
}

#[derive(Clone, Copy)]
enum Proof {
    Applied,
    Unchanged,
    Stale,
    Unknown,
}

enum Stage {
    Reading(Read, Ticket<GroupInfo>),
    View(GroupInfo, Option<&'static str>),
    Edit(Draft),
    Saving(GroupInfoStamp, Ticket<SetGroupInfoOutcome>),
    Recheck(GroupInfoStamp, Proof),
    Unavailable,
}

struct Draft {
    original: GroupInfo,
    title: Field,
    description: Field,
    clear_description: bool,
}

impl Draft {
    fn new(original: GroupInfo) -> Self {
        Self {
            title: Field::new(original.title.clone(), TITLE_BYTES),
            description: Field::new(
                original.description.clone().unwrap_or_default(),
                DESCRIPTION_BYTES,
            ),
            original,
            clear_description: false,
        }
    }

    fn patch(&self) -> Option<GroupInfoPatch<'_>> {
        let title = if self.title.value == self.original.title {
            // A legacy label is not silently normalized on a description-only edit.
            GroupTitle::Keep
        } else {
            GroupTitle::Set(checked_line(&self.title.value, TITLE_BYTES)?)
        };
        let description = if self.clear_description {
            GroupDescription::Clear
        } else if self.description.value == self.original.description.as_deref().unwrap_or_default()
        {
            GroupDescription::Keep
        } else {
            GroupDescription::Set(checked_line(&self.description.value, DESCRIPTION_BYTES)?)
        };
        Some(GroupInfoPatch { title, description })
    }

    fn changed(&self) -> bool {
        self.title.value != self.original.title
            || self.description.value != self.original.description.as_deref().unwrap_or_default()
            || self.clear_description
    }
}

pub(super) fn plain_title(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn checked_line(raw: &str, limit: usize) -> Option<&str> {
    let value = raw.trim();
    (!value.is_empty() && raw.len() <= limit && !bad_text(raw)).then_some(value)
}

fn bad_text(value: &str) -> bool {
    value
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

struct Field {
    value: String,
    bytes: usize,
    rejected: bool,
}

impl Field {
    fn new(value: String, bytes: usize) -> Self {
        Self {
            value,
            bytes,
            rejected: false,
        }
    }
}

impl TextBuffer for Field {
    fn is_mutable(&self) -> bool {
        true
    }

    fn as_str(&self) -> &str {
        &self.value
    }

    fn insert_text(&mut self, text: &str, at: usize) -> usize {
        if text.len() > self.bytes.saturating_sub(self.value.len()) || bad_text(text) {
            self.rejected = true;
            return 0;
        }
        TextBuffer::insert_text(&mut self.value, text, at)
    }

    fn delete_char_range(&mut self, range: Range<usize>) {
        TextBuffer::delete_char_range(&mut self.value, range);
    }
}

struct Session {
    visit: Visit,
    stage: Stage,
    armed: bool,
    focus_requested: bool,
    keyboard_owned: bool,
    notice: Option<&'static str>,
}

impl Session {
    fn id(&self, field: &'static str) -> Id {
        Id::new(("local-workspace-group-info", self.visit, field))
    }

    fn enter(&mut self, ctx: &Context, stage: Stage) {
        if matches!(self.stage, Stage::Edit(_)) {
            self.clear_editors(ctx);
        }
        self.focus_requested = matches!(stage, Stage::Edit(_));
        self.stage = stage;
        self.armed = false;
        self.keyboard_owned = false;
        self.notice = None;
    }

    fn clear_editors(&self, ctx: &Context) {
        for field in ["title", "description"] {
            let id = self.id(field);
            ctx.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(id));
            ctx.memory_mut(|memory| memory.surrender_focus(id));
        }
    }
}

enum Retired {
    Read(Ticket<GroupInfo>),
    Write(Ticket<SetGroupInfoOutcome>),
}

impl Retired {
    fn complete(&self) -> bool {
        match self {
            Self::Read(ticket) => ticket.poll().is_some(),
            Self::Write(ticket) => ticket.poll().is_some(),
        }
    }
}

#[derive(Default)]
pub(super) struct Editor {
    session: Option<Session>,
    generation: u64,
    retired: Option<Retired>,
    dirty: Option<Dirty>,
    recovery: Option<(Dirty, Ticket<GroupInfo>)>,
}

#[derive(Clone, Copy)]
struct Dirty {
    visit: Visit,
    floor: GroupInfoStamp,
}

pub(super) enum TitleChange {
    Verified(Title),
    Unavailable {
        group: ConversationId,
        floor: Option<GroupInfoStamp>,
    },
}

impl TitleChange {
    pub(super) fn group(&self) -> ConversationId {
        match self {
            Self::Verified(title) => title.group,
            Self::Unavailable { group, .. } => *group,
        }
    }
}

pub(super) struct Title {
    group: ConversationId,
    stamp: GroupInfoStamp,
    name: String,
    fresh_scope: bool,
}

#[derive(Default)]
pub(super) struct Titles(BTreeMap<ConversationId, (GroupInfoStamp, Option<String>)>);

impl Titles {
    pub(super) fn observe(&mut self, change: TitleChange) -> bool {
        match change {
            TitleChange::Verified(title) => {
                if let Some((previous, name)) = self.0.get(&title.group) {
                    match title.stamp.compare(*previous) {
                        Some(Ordering::Greater) => {}
                        Some(Ordering::Equal) if name.is_none() => {}
                        // Current explicit open can establish a new incarnation.
                        None if title.fresh_scope => {}
                        _ => return false,
                    }
                }
                self.0.insert(title.group, (title.stamp, Some(title.name)));
                true
            }
            TitleChange::Unavailable { group, floor } => {
                let Some((previous, name)) = self.0.get_mut(&group) else {
                    return false;
                };
                if floor.is_some_and(|floor| !advances(floor, *previous)) {
                    return false;
                }
                *name = None;
                true
            }
        }
    }

    pub(super) fn name(&self, group: ConversationId) -> Option<&str> {
        self.0.get(&group).and_then(|(_, label)| label.as_deref())
    }
}

fn projection(group: ConversationId, info: &GroupInfo, fresh_scope: bool) -> TitleChange {
    TitleChange::Verified(Title {
        group,
        stamp: info.stamp,
        name: plain_title(&info.title),
        fresh_scope,
    })
}

impl Editor {
    pub(super) fn can_open(&self) -> bool {
        self.session.is_none()
            && self.retired.is_none()
            && self.dirty.is_none()
            && self.recovery.is_none()
    }

    pub(super) fn writing(&self) -> bool {
        matches!(
            self.session.as_ref().map(|session| &session.stage),
            Some(Stage::Saving(..))
        ) || matches!(self.retired, Some(Retired::Write(_)))
    }

    pub(super) fn open(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        owner: Owner,
        group: ConversationId,
        viewer: FixtureActorId,
    ) -> bool {
        let Some(generation) = self.generation.checked_add(1) else {
            return false;
        };
        if group <= 0 || !self.can_open() {
            return false;
        }
        let visit = Visit {
            owner,
            group,
            generation,
        };
        self.generation = generation;
        self.session = Some(Session {
            visit,
            stage: read(app, visit, viewer, Read::Open),
            armed: false,
            focus_requested: false,
            keyboard_owned: false,
            notice: None,
        });
        ctx.request_repaint();
        true
    }

    pub(super) fn close(&mut self, ctx: &Context) {
        let Some(session) = self.session.take() else {
            return;
        };
        session.clear_editors(ctx);
        let retired = match session.stage {
            Stage::Reading(_, ticket) => Some(Retired::Read(ticket)),
            Stage::Saving(_, ticket) => Some(Retired::Write(ticket)),
            _ => None,
        };
        if retired.is_some() {
            debug_assert!(self.retired.is_none());
            self.retired = retired;
        }
        ctx.request_repaint();
    }

    pub(super) fn belongs(&self, current: Option<(Owner, ConversationId)>) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| current == Some((session.visit.owner, session.visit.group)))
    }

    pub(super) fn poll(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        current: Option<(Owner, ConversationId)>,
        owner: Option<Owner>,
        viewer: FixtureActorId,
    ) -> Option<TitleChange> {
        if !self.belongs(current) {
            self.close(ctx);
        }
        if let Some(retired) = &self.retired {
            if retired.complete() {
                self.retired = None;
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(POLL);
            }
        }
        if self.session.is_none() {
            return self.recover_title(app, ctx, owner, viewer);
        }
        let session = self.session.as_mut()?;
        let mut title = None;
        let next = match &session.stage {
            Stage::Reading(request, ticket) => match ticket.poll() {
                Some(Ok(info)) if admissible(&info, *request) => {
                    if matches!(request, Read::Check(..)) {
                        self.dirty = None;
                    }
                    title = Some(projection(
                        session.visit.group,
                        &info,
                        matches!(request, Read::Open),
                    ));
                    match request {
                        Read::Edit(_) if can_edit(&info) => Stage::Edit(Draft::new(info)),
                        Read::Edit(_) => Stage::View(info, Some(CHANGED)),
                        Read::Check(floor, proof) => {
                            let notice = match (proof, info.stamp.compare(*floor)) {
                                (Proof::Applied, Some(Ordering::Equal)) => {
                                    "Group info saved locally."
                                }
                                (Proof::Unchanged, Some(Ordering::Equal)) => {
                                    "No Group info change was needed."
                                }
                                (Proof::Applied | Proof::Unchanged, _) => {
                                    "The saved Group info was checked; a newer local state is shown."
                                }
                                (Proof::Stale | Proof::Unknown, _) => {
                                    "Current Group info checked. Nothing was retried."
                                }
                            };
                            Stage::View(info, Some(notice))
                        }
                        Read::Open => Stage::View(info, None),
                    }
                }
                Some(Ok(_)) | Some(Err(Error::Local(StoreError::MissingReference))) => {
                    self.dirty = None;
                    let floor = match request {
                        Read::Edit(floor) | Read::Check(floor, _) => Some(*floor),
                        Read::Open => None,
                    };
                    title = Some(TitleChange::Unavailable {
                        group: session.visit.group,
                        floor,
                    });
                    Stage::Unavailable
                }
                Some(Err(_)) => match request {
                    Read::Check(floor, proof) => Stage::Recheck(*floor, *proof),
                    _ => Stage::Unavailable,
                },
                None => {
                    ctx.request_repaint_after(POLL);
                    return None;
                }
            },
            Stage::Saving(floor, ticket) => match ticket.poll() {
                Some(Ok(SetGroupInfoOutcome::Applied(info))) if advances(info.stamp, *floor) => {
                    read(
                        app,
                        session.visit,
                        viewer,
                        Read::Check(info.stamp, Proof::Applied),
                    )
                }
                Some(Ok(SetGroupInfoOutcome::Unchanged(info))) if advances(info.stamp, *floor) => {
                    read(
                        app,
                        session.visit,
                        viewer,
                        Read::Check(info.stamp, Proof::Unchanged),
                    )
                }
                Some(Ok(SetGroupInfoOutcome::Stale))
                | Some(Err(Error::Local(StoreError::MissingReference))) => {
                    Stage::Recheck(*floor, Proof::Stale)
                }
                Some(_) => Stage::Recheck(*floor, Proof::Unknown),
                None => {
                    ctx.request_repaint_after(POLL);
                    return None;
                }
            },
            _ => return None,
        };
        session.enter(ctx, next);
        ctx.request_repaint();
        title
    }

    fn recover_title(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        owner: Option<Owner>,
        viewer: FixtureActorId,
    ) -> Option<TitleChange> {
        if let Some((dirty, ticket)) = &self.recovery {
            let dirty = *dirty;
            let Some(result) = ticket.poll() else {
                ctx.request_repaint_after(POLL);
                return None;
            };
            self.recovery = None;
            ctx.request_repaint();
            return match result {
                // Keep only the currently verified title. A matching value
                // cannot identify the writer of a retired mutation.
                Ok(info)
                    if owner == Some(dirty.visit.owner) && advances(info.stamp, dirty.floor) =>
                {
                    Some(projection(dirty.visit.group, &info, false))
                }
                _ => Some(TitleChange::Unavailable {
                    group: dirty.visit.group,
                    floor: Some(dirty.floor),
                }),
            };
        }
        if self.retired.is_some() {
            return None;
        }
        let live = owner?;
        let dirty = self.dirty.take()?;
        if live == dirty.visit.owner
            && let Ok(ticket) = app.fixture_group_info(dirty.visit.group, viewer)
        {
            self.recovery = Some((dirty, ticket));
            ctx.request_repaint_after(POLL);
            return None;
        }
        Some(TitleChange::Unavailable {
            group: dirty.visit.group,
            floor: Some(dirty.floor),
        })
    }

    pub(super) fn native_activation(&self, ctx: &Context) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.keyboard_owned)
            && fresh_activation(ctx)
    }

    pub(super) fn show(
        &mut self,
        app: &LocalApplication,
        ui: &mut Ui,
        viewer: FixtureActorId,
    ) -> bool {
        let Some(session) = &mut self.session else {
            return true;
        };
        let ctx = ui.ctx().clone();
        let title_id = session.id("title");
        let description_id = session.id("description");
        session.keyboard_owned |= ctx.input(|input| input.key_pressed(Key::Tab));
        let fresh = session.keyboard_owned && fresh_activation(&ctx);
        let neutral = neutral(&ctx);
        let mut intent = None;
        ui.heading("Group info");
        ui.weak("Saved only in this local Workspace.");
        match &mut session.stage {
            Stage::Reading(..) => {
                ui.spinner();
                ui.label("Checking local group info…");
            }
            Stage::View(info, notice) => {
                ui.weak("Group title");
                ui.add(egui::Label::new(plain_title(&info.title)).truncate());
                ui.weak("Description");
                ui.label(info.description.as_deref().unwrap_or("No description"));
                if let Some(notice) = notice {
                    ui.label(*notice);
                }
                if can_edit(info) {
                    let edit = ui.add_enabled(session.armed, egui::Button::new("Edit group info"));
                    if activated(edit, fresh) {
                        intent = Some(Intent::Edit(info.stamp));
                    }
                } else {
                    ui.weak("Read-only for this local slot.");
                }
            }
            Stage::Edit(draft) => {
                let bad_title = edit_field(ui, "Group title", title_id, &mut draft.title);
                if std::mem::take(&mut session.focus_requested) {
                    ctx.memory_mut(|memory| memory.request_focus(title_id));
                }
                let mut bad_description = false;
                if draft.clear_description {
                    ui.weak("Description will be cleared when saved.");
                    if activated(ui.button("Keep saved description"), fresh) {
                        draft.clear_description = false;
                        draft.description.value =
                            draft.original.description.clone().unwrap_or_default();
                    }
                } else {
                    bad_description =
                        edit_field(ui, "Description", description_id, &mut draft.description);
                    if activated(
                        ui.add_enabled(
                            draft.original.description.is_some(),
                            egui::Button::new("Clear description"),
                        ),
                        fresh,
                    ) {
                        draft.clear_description = true;
                        session.armed = false;
                    }
                }
                if bad_title || bad_description {
                    session.armed = false;
                    session.notice =
                        Some("Use one line within the field limit. The previous text was kept.");
                }
                if draft.patch().is_none() {
                    ui.weak("Use a valid title and choose Clear description to remove the saved description.");
                }
                let save = ui.add_enabled(
                    session.armed && draft.changed() && draft.patch().is_some(),
                    egui::Button::new("Save group info"),
                );
                if activated(save, fresh) {
                    intent = Some(Intent::Save);
                }
            }
            Stage::Saving(..) => {
                ui.spinner();
                ui.label("Saving group info locally…");
            }
            Stage::Recheck(floor, proof) => {
                ui.label(match proof {
                    Proof::Stale => CHANGED,
                    _ => "Couldn't verify the save. Nothing was retried.",
                });
                let check =
                    ui.add_enabled(session.armed, egui::Button::new("Check saved group info"));
                if activated(check, fresh) {
                    intent = Some(Intent::Check(*floor, *proof));
                }
            }
            Stage::Unavailable => {
                ui.label(UNAVAILABLE);
            }
        }
        if let Some(notice) = session.notice {
            ui.weak(notice);
        }
        if activated(ui.button("Back to roster"), fresh) {
            self.close(&ctx);
            return true;
        }
        match intent {
            Some(Intent::Edit(stamp)) => {
                session.enter(&ctx, read(app, session.visit, viewer, Read::Edit(stamp)))
            }
            Some(Intent::Check(floor, proof)) => session.enter(
                &ctx,
                read(app, session.visit, viewer, Read::Check(floor, proof)),
            ),
            Some(Intent::Save) => {
                self.dirty = submit_edit(app, &ctx, session, viewer);
            }
            None if !session.armed && neutral => session.armed = true,
            None => return false,
        }
        ctx.request_repaint();
        false
    }
}

enum Intent {
    Edit(GroupInfoStamp),
    Save,
    Check(GroupInfoStamp, Proof),
}

fn submit_edit(
    app: &LocalApplication,
    ctx: &Context,
    session: &mut Session,
    viewer: FixtureActorId,
) -> Option<Dirty> {
    let Stage::Edit(draft) = &session.stage else {
        return None;
    };
    let version = draft.original.edit?;
    let patch = draft.patch()?;
    let floor = draft.original.stamp;
    match app.set_fixture_group_info(viewer, version, patch) {
        Ok(ticket) => {
            let dirty = Dirty {
                visit: session.visit,
                floor,
            };
            session.enter(ctx, Stage::Saving(floor, ticket));
            Some(dirty)
        }
        Err(Error::QueueFull) => {
            session.armed = false;
            session.notice = Some("The local queue is full. No change was accepted.");
            None
        }
        Err(_) => {
            session.enter(ctx, Stage::Recheck(floor, Proof::Unknown));
            None
        }
    }
}

fn can_edit(info: &GroupInfo) -> bool {
    info.edit.is_some() && matches!(info.role, FixtureRole::Admin | FixtureRole::Owner)
}

fn read(app: &LocalApplication, visit: Visit, viewer: FixtureActorId, request: Read) -> Stage {
    match app.fixture_group_info(visit.group, viewer) {
        Ok(ticket) => Stage::Reading(request, ticket),
        Err(_) => match request {
            Read::Check(floor, proof) => Stage::Recheck(floor, proof),
            _ => Stage::Unavailable,
        },
    }
}

fn advances(observed: GroupInfoStamp, previous: GroupInfoStamp) -> bool {
    matches!(
        observed.compare(previous),
        Some(Ordering::Equal | Ordering::Greater)
    )
}

fn admissible(info: &GroupInfo, request: Read) -> bool {
    match request {
        Read::Open => true,
        Read::Edit(floor) | Read::Check(floor, _) => advances(info.stamp, floor),
    }
}

fn edit_field(ui: &mut Ui, label: &str, id: Id, field: &mut Field) -> bool {
    let label = ui.label(label);
    let before = field.value.clone();
    ui.add(
        egui::TextEdit::singleline(field)
            .id(id)
            .desired_width(ui.available_width()),
    )
    .labelled_by(label.id);
    if std::mem::take(&mut field.rejected) {
        field.value = before;
        true
    } else {
        false
    }
}

pub(super) fn isolate_activation_repeats(ctx: &Context) {
    ctx.input_mut(|input| {
        input.events.retain(|event| {
            !matches!(
                event,
                Event::Key {
                    key: Key::Enter | Key::Space,
                    pressed: true,
                    repeat: true,
                    ..
                }
            )
        })
    });
}

pub(super) fn fresh_activation(ctx: &Context) -> bool {
    ctx.input(|input| {
        !input.key_pressed(Key::Tab)
            && !input.events.iter().any(|event| matches!(event, Event::Ime(_)))
            && input.events.iter().any(|event| {
                matches!(
                    event,
                    Event::Key { key: Key::Enter | Key::Space, pressed: true, repeat: false, modifiers, .. }
                    if modifiers.matches_exact(Modifiers::NONE)
                )
            })
    })
}

fn neutral(ctx: &Context) -> bool {
    ctx.input(|input| {
        !input.key_down(Key::Enter)
            && !input.key_down(Key::Space)
            && !input.pointer.primary_down()
            && !input.pointer.secondary_down()
            && !input.events.iter().any(|event| {
                matches!(
                    event,
                    Event::Key {
                        key: Key::Enter | Key::Space,
                        ..
                    } | Event::PointerButton {
                        button: PointerButton::Primary | PointerButton::Secondary,
                        ..
                    } | Event::Ime(_)
                )
            })
    })
}

pub(super) fn activated(response: Response, fresh: bool) -> bool {
    response.clicked_by(PointerButton::Primary)
        || (fresh && response.clicked() && response.has_focus() && !response.gained_focus())
}

#[cfg(test)]
mod tests;
