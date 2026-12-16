//! One ordinary contact's modern About via the public typed USync client.
//! Never use the legacy or multi-field user-info query, tokens, aliases or
//! any follow-up request if the provider omits or denies the field.
use std::{sync::Arc, time::Duration};

use whatsapp_rust::{
    Jid,
    prelude::Client,
    usync::{
        UsyncContext, UsyncMode, UsyncOutcome, UsyncProtocol, UsyncProtocolKind,
        UsyncProtocolResult, UsyncQuery, UsyncResponse, UsyncUser,
    },
};

use crate::{
    group_details::connected,
    relations::local,
    text::Routes,
    wire::{ContactAboutRequest, ContactAboutSnapshot, MAX_ABOUT_TEXT},
};

fn exact_text(response: UsyncResponse, target: &Jid) -> Option<String> {
    match response.protocol_states.as_slice() {
        [] => (),
        [state] if state.protocol == UsyncProtocolKind::TextStatus && state.error.is_none() => (),
        _ => return None,
    }
    let [user] = response.users.as_slice() else {
        return None;
    };
    if user.id.as_ref() != Some(target) || user.pn_jid.as_ref().is_some_and(|pn| pn != target) {
        return None;
    }
    let [UsyncProtocolResult::TextStatus(UsyncOutcome::Value(value))] = user.protocols.as_slice()
    else {
        return None;
    };
    // The pin does not give a typed authoritative end time for a finite
    // status. Never show one from its duration or the raw update timestamp.
    // An ordinary text result is just the point-in-time reply, not a claim
    // about its permanence, the person's activity, or the absence of privacy.
    if value.ephemeral_duration_seconds.is_some() {
        return None;
    }
    let text = value.text.as_deref()?;
    if text.len() > MAX_ABOUT_TEXT || text.contains(target.user.as_str()) {
        return None;
    }
    Some(text.to_owned())
}

pub(crate) async fn read(
    client: Arc<Client>,
    routes: Arc<Routes>,
    request: ContactAboutRequest,
) -> Option<ContactAboutSnapshot> {
    let ticket = request.ticket;
    let live = || connected(&client, &routes, ticket.account);
    if !live() {
        return None;
    }
    let target = routes.open_chat_route(&ticket.account, &ticket.peer, false, request.route)?;
    if local(&client, &target) {
        return None;
    }
    let query = UsyncQuery::new(
        UsyncMode::Query,
        UsyncContext::Interactive,
        vec![UsyncProtocol::TextStatus],
        vec![UsyncUser::from_jid(target.clone())],
    )
    .ok()?;
    let response = tokio::time::timeout(Duration::from_secs(10), client.query_usync(query))
        .await
        .ok()?
        .ok()?;
    if !live() || local(&client, &target) {
        return None;
    }
    ContactAboutSnapshot::observed(exact_text(response, &target)?)
}
