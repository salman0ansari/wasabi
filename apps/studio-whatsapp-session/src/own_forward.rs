//! Exact veto for an authenticated own-direct edit or removal while its
//! Studio write is pending. Nothing here can authorize or retry a send.
use std::{collections::BTreeSet, sync::Mutex};

use whatsapp_rust::{
    Client, Jid,
    prelude::{MessageBuilderExt, MessageExt, ProtoMessage, wa},
};

use crate::{
    text::{Routes, length_delimited},
    wire::{Mutation, MutationAction, OwnForward, Scope},
};

const MAX_VETOES: usize = 256;

#[derive(Default)]
struct State {
    hidden: BTreeSet<(Scope, Scope, Scope)>,
    closed: bool,
}

#[derive(Default)]
pub(crate) struct Veto(Mutex<State>);

impl Veto {
    pub(crate) fn observe(&self, account: Scope, mutation: &Mutation) {
        if !mutation.own
            || mutation.group
            || !matches!(
                &mutation.action,
                MutationAction::Edit(_) | MutationAction::Revoke | MutationAction::RemovedForMe
            )
        {
            return;
        }
        if let Ok(mut state) = self.0.lock()
            && !state.closed
        {
            let target = (account, mutation.peer, mutation.target);
            if state.hidden.len() >= MAX_VETOES && !state.hidden.contains(&target) {
                // Pressure disables this optional capability. It must
                // not let a newly observed mutation fall out of scope.
                state.closed = true;
                state.hidden.clear();
            } else {
                state.hidden.insert(target);
            }
        }
    }

    pub(crate) fn permits(&self, account: Scope, source: (Scope, Scope)) -> bool {
        self.0.lock().is_ok_and(|state| {
            !state.closed && !state.hidden.contains(&(account, source.0, source.1))
        })
    }
}

pub(crate) fn message(
    client: &Client,
    routes: &Routes,
    account: Scope,
    target: &Jid,
    forward: OwnForward,
) -> Option<wa::Message> {
    let original = routes.open_chat_route(&account, &forward.peer, false, forward.route)?;
    if &original == target || crate::relations::local(client, &original) {
        return None;
    }
    routes.open_own_id(
        &account,
        &forward.peer,
        &forward.key,
        false,
        forward.capsule,
    )?;

    // Construct a fresh plain conversation. The SDK never gets an
    // original message carrier to unwrap, including quotes or media.
    let plain = wa::Message::text(forward.body);
    let text = plain.conversation.as_deref()?;
    let output = plain.prepare_for_forward();
    let leaf = output.extended_text_message.as_option()?;
    let ctx = leaf.context_info.as_option()?;
    let mut expected = wa::ContextInfo::default();
    expected.is_forwarded = Some(true);
    expected.forwarding_score = Some(0);
    (leaf.text.as_deref() == Some(text)
        && ctx == &expected
        && leaf.encoded_len()
            == length_delimited(1, text.len() as u32) + length_delimited(17, ctx.encoded_len())
        && output.encoded_len() == length_delimited(6, leaf.encoded_len()))
    .then_some(output)
}
