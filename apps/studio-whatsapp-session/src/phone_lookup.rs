//! The pinned neutral USync API, with exactly one deliberate PN query.
//! No cache import, contact history, profile lookups or default probe.
use std::{sync::Arc, time::Duration};
use whatsapp_rust::{
    Jid,
    prelude::Client,
    usync::{
        UsyncAddressingMode, UsyncContext, UsyncMode, UsyncOutcome, UsyncProtocol,
        UsyncProtocolKind, UsyncProtocolResult, UsyncQuery, UsyncUser,
    },
};

use crate::{
    relations::local,
    text::{Routes, direct},
    wire::{PhoneOutcome, PhoneQuery, PhoneRoute, phone_digits},
};

pub(crate) async fn find(
    client: Arc<Client>,
    routes: Arc<Routes>,
    request: PhoneQuery,
) -> PhoneOutcome {
    let live = || {
        client.is_logged_in()
            && client.is_socket_connected()
            && routes.account_scope(&client) == Some(request.scope)
    };
    let Some(digits) = phone_digits(&request.number) else {
        return PhoneOutcome::Unavailable;
    };
    let expected = Jid::pn(digits);
    if !live() {
        return PhoneOutcome::Unavailable;
    }
    if local(&client, &expected) {
        return PhoneOutcome::NoExact;
    }
    let Ok(query) = UsyncQuery::new(
        UsyncMode::Query,
        UsyncContext::Interactive,
        vec![
            UsyncProtocol::Contact {
                addressing_mode: UsyncAddressingMode::Pn,
            },
            UsyncProtocol::Lid,
        ],
        vec![UsyncUser::from_phone(request.number.as_str())],
    ) else {
        return PhoneOutcome::Unavailable;
    };
    let Ok(Ok(response)) =
        tokio::time::timeout(Duration::from_secs(12), client.query_usync(query)).await
    else {
        return PhoneOutcome::Unavailable;
    };
    if !live()
        || response.protocol_states.iter().any(|p| {
            matches!(
                p.protocol,
                UsyncProtocolKind::Contact | UsyncProtocolKind::Lid
            ) && p.error.is_some()
        })
    {
        return PhoneOutcome::Unavailable;
    }
    let [row] = response.users.as_slice() else {
        return PhoneOutcome::NoExact;
    };
    let mut registration = row
        .protocols
        .iter()
        .filter(|value| value.kind() == UsyncProtocolKind::Contact);
    let Some(UsyncProtocolResult::Contact(UsyncOutcome::Value(contact))) = registration.next()
    else {
        return PhoneOutcome::NoExact;
    };
    if registration.next().is_some()
        || contact.contact_type.as_str() != "in"
        || contact
            .content
            .as_deref()
            .is_some_and(|number| number != request.number.as_str() && number != digits)
        || row
            .pn_jid
            .as_ref()
            .is_some_and(|number| number != &expected)
    {
        return PhoneOutcome::NoExact;
    }
    let Some(target) = row.id.as_ref() else {
        return PhoneOutcome::NoExact;
    };
    if direct(target).as_ref() != Some(target)
        || (*target != expected && (!target.is_lid() || row.pn_jid.as_ref() != Some(&expected)))
        || local(&client, target)
    {
        return PhoneOutcome::NoExact;
    }
    // Only alias evidence in this exact positive answer. Never infer it
    // from display names, old mappings, or substrings of the phone.
    let mut lids = row
        .protocols
        .iter()
        .filter(|result| result.kind() == UsyncProtocolKind::Lid);
    let lid = lids.next();
    if lids.next().is_some() {
        return PhoneOutcome::NoExact;
    }
    let lid = match lid {
        Some(UsyncProtocolResult::Lid(UsyncOutcome::Value(Some(lid))))
            if lid.is_lid() && direct(lid).as_ref() == Some(lid) && !local(&client, lid) =>
        {
            Some(lid)
        }
        None | Some(UsyncProtocolResult::Lid(UsyncOutcome::Value(None))) => None,
        _ => return PhoneOutcome::NoExact,
    };
    if target.is_lid() && lid.is_some_and(|lid| lid != target) {
        return PhoneOutcome::NoExact;
    }
    let address = target.to_string();
    let peer = routes.peer(&request.scope, &address);
    let alias = if target.is_lid() {
        Some(&expected)
    } else {
        lid
    };
    let proven_alias = alias.map(|alias| routes.peer(&request.scope, &alias.to_string()));
    let Ok(route) = routes.seal(&request.scope, &peer, &address) else {
        return PhoneOutcome::Unavailable;
    };
    PhoneOutcome::Verified(PhoneRoute {
        peer,
        proven_alias,
        route,
    })
}
