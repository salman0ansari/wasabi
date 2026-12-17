//! Bind native delegates to the existing serial local owner, never a store.
use std::rc::Rc;

use wasabi_application::{
    desktop::{DesktopAccess, DesktopAccount, DesktopSnapshot},
    local_workspace::bridge::{DraftRequests, PageResult, QueueRequests, WorkspaceClient},
};

use super::{OpenedConversation, ReadSelectedPage, SavedInboxPort, SelectedDraftPort};

impl SavedInboxPort {
    /// Only usable by a composition owner with an admitted local workspace
    /// and its exact actor-issued initial page. Nothing is opened here.
    pub fn for_workspace(actor: WorkspaceClient) -> Self {
        let list_actor = actor.clone();
        let read_actor = actor.clone();
        let read: ReadSelectedPage = Rc::new(move |ticket, request| {
            let request = read_actor.read(ticket, request);
            Box::pin(async move {
                match request.ok()?.await.ok()? {
                    PageResult::Current(page) => Some(page),
                    PageResult::StaleSelection => None,
                }
            })
        });
        Self {
            list: Rc::new(move |after| {
                let request = list_actor.list(after);
                Box::pin(async move { request.ok()?.await.ok()?.ok() })
            }),
            open: Rc::new(move |choice, expected| {
                let request = expected.checked_successor().and_then(|revision| {
                    actor.open(choice).ok().map(|pending| (revision, pending))
                });
                let read = read.clone();
                Box::pin(async move {
                    let (revision, pending) = request?;
                    let mount = pending.await.ok()?.ok()?;
                    let scope = mount.scope()?;
                    Some(OpenedConversation {
                        mount,
                        snapshot: DesktopSnapshot {
                            revision,
                            access: DesktopAccess::SavedInbox {
                                account: DesktopAccount {
                                    account: scope.account,
                                    generation: scope.generation,
                                },
                                selected: Some(scope.chat),
                            },
                        },
                        read,
                    })
                })
            }),
            draft: None,
            pending_outbox: None,
            owner: None,
        }
    }

    /// Both clients must come from the same combined owner constructor.
    /// Even a wrongly paired client cannot pass the actor's exact live ticket
    /// check, and cannot read or save some other selected route.
    pub(crate) fn with_drafts(
        mut self,
        drafts: DraftRequests,
        reviewed_queue: Option<QueueRequests>,
    ) -> Self {
        let reader = drafts.clone();
        self.draft = Some(SelectedDraftPort {
            prefill: Rc::new(move |ticket| {
                let request = reader.try_prefill(ticket);
                Box::pin(async move { request.ok()?.await.ok()?.ok() })
            }),
            save: Rc::new(move |ticket, request| {
                let request = drafts.try_save(ticket, request);
                Box::pin(async move { request.ok()?.await.ok()? })
            }),
            reviewed_queue,
        });
        self
    }
}
