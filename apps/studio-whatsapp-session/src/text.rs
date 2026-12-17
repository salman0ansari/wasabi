//! The SDK's pre-ack callback. Plain text and a narrow attachment metadata
//! allowlist from authenticated direct/group messages, never media bytes here.
#[path = "group_quote.rs"]
mod group_quote;
use std::{io, sync::Arc, time::Duration};

use ring::{
    aead, hmac,
    rand::{SecureRandom, SystemRandom},
};
use tokio::sync::{Semaphore, mpsc, oneshot};
use whatsapp_rust::{
    Client, InboundDurabilityHook, Jid, MessageId, NodeFilter, SendOptions, SendRequest,
    cache::Freshness,
    features::GroupMetadata,
    prelude::{InboundMessage, MessageBuilderExt, MessageExt, ProtoMessage, wa},
    types::message::EditAttribute,
    wacore_binary::JidExt,
};

use crate::{
    media,
    wire::{self, Scope, Text},
};

const COMMIT_LIMIT: Duration = Duration::from_secs(20);

pub(crate) struct PreparedText {
    pub(crate) attempt: wire::Attempt,
    pub(crate) peer: Scope,
    pub(crate) key: Scope,
    pub(crate) capsule: Vec<u8>,
    account: Scope,
    recipient: Jid,
    id: MessageId,
    body: String,
    quote: Option<Box<wa::ContextInfo>>,
    group_quote_author: Option<Jid>,
    group: Option<wire::GroupDestination>,
}

pub(crate) struct Routes {
    pub(crate) group_echo: crate::group_device_echo::Book,
    pub(crate) own_forward: crate::own_forward::Veto,
    pub(crate) group_stars: crate::message_star::Observations,
    opaque: hmac::Key,
    encryption: aead::LessSafeKey,
    quote_encryption: aead::LessSafeKey,
    own_encryption: aead::LessSafeKey,
}

fn unavailable() -> io::Error {
    io::Error::other("linked text storage unavailable")
}

impl Routes {
    pub(crate) fn new(master: [u8; 32]) -> io::Result<Self> {
        let master = hmac::Key::new(hmac::HMAC_SHA256, &master);
        let opaque = hmac::sign(&master, b"wasabi/whatsapp/routes-and-events/v1");
        let encryption = hmac::sign(&master, b"wasabi/whatsapp/recipient-capsule/v1");
        let quotes = hmac::sign(&master, b"wasabi/whatsapp/quote-reference-capsule/v1");
        let own = hmac::sign(&master, b"wasabi/whatsapp/own-id-capsule/v1");
        Ok(Self {
            group_echo: Default::default(),
            own_forward: Default::default(),
            group_stars: Default::default(),
            opaque: hmac::Key::new(hmac::HMAC_SHA256, opaque.as_ref()),
            encryption: aead::LessSafeKey::new(
                aead::UnboundKey::new(&aead::CHACHA20_POLY1305, encryption.as_ref())
                    .map_err(|_| unavailable())?,
            ),
            quote_encryption: aead::LessSafeKey::new(
                aead::UnboundKey::new(&aead::CHACHA20_POLY1305, quotes.as_ref())
                    .map_err(|_| unavailable())?,
            ),
            own_encryption: aead::LessSafeKey::new(
                aead::UnboundKey::new(&aead::CHACHA20_POLY1305, own.as_ref())
                    .map_err(|_| unavailable())?,
            ),
        })
    }

    pub(crate) fn digest(&self, domain: &[u8], components: &[&[u8]]) -> Scope {
        let mut ctx = hmac::Context::with_key(&self.opaque);
        for part in std::iter::once(domain).chain(components.iter().copied()) {
            ctx.update(&(part.len() as u64).to_be_bytes());
            ctx.update(part);
        }
        let tag = ctx.sign();
        let mut out = [0; 32];
        out.copy_from_slice(tag.as_ref());
        out
    }

    pub(crate) fn account_scope(&self, client: &Client) -> Option<Scope> {
        let me = client.pn()?;
        let normalized = direct(&me)?;
        Some(self.digest(b"account", &[normalized.to_string().as_bytes()]))
    }

    pub(crate) fn peer(&self, account: &Scope, address: &str) -> Scope {
        self.digest(b"peer", &[account, address.as_bytes()])
    }

    fn aad(account: &Scope, peer: &Scope) -> [u8; 64] {
        let mut aad = [0; 64];
        aad[..32].copy_from_slice(account);
        aad[32..].copy_from_slice(peer);
        aad
    }

    pub(crate) fn seal(&self, account: &Scope, peer: &Scope, address: &str) -> io::Result<Vec<u8>> {
        let mut nonce = [0; 12];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| unavailable())?;
        let mut encrypted = address.as_bytes().to_vec();
        self.encryption
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(Self::aad(account, peer)),
                &mut encrypted,
            )
            .map_err(|_| unavailable())?;
        let mut capsule = Vec::with_capacity(nonce.len() + encrypted.len());
        capsule.extend_from_slice(&nonce);
        capsule.extend_from_slice(&encrypted);
        Ok(capsule)
    }

    pub(crate) fn open_chat_route(
        &self,
        account: &Scope,
        peer: &Scope,
        group: bool,
        mut capsule: Vec<u8>,
    ) -> Option<Jid> {
        // The own-account capability has its own, disjoint peer namespace.
        // Generic contact/receipt/poll/media actions cannot open it.
        if account == peer {
            return None;
        }
        let address = self.open_recipient_capsule(account, peer, &mut capsule)?;
        let recipient = address.parse::<Jid>().ok()?;
        let expected = if group {
            group_jid(&recipient)?
        } else {
            direct(&recipient)?
        };
        if expected.to_string() != address || self.peer(account, address) != *peer {
            return None;
        }
        Some(expected)
    }

    pub(crate) fn open_recipient_capsule<'a>(
        &self,
        account: &Scope,
        peer: &Scope,
        capsule: &'a mut [u8],
    ) -> Option<&'a str> {
        if !(29..=96).contains(&capsule.len()) {
            return None;
        }
        let nonce = aead::Nonce::try_assume_unique_for_key(&capsule[..12]).ok()?;
        let opened = self
            .encryption
            .open_in_place(
                nonce,
                aead::Aad::from(Self::aad(account, peer)),
                &mut capsule[12..],
            )
            .ok()?;
        std::str::from_utf8(opened).ok()
    }

    pub(crate) fn receipt_key(&self, scope: &Scope, peer: &Scope, id: &str) -> Scope {
        self.digest(b"outgoing-receipt", &[scope, peer, id.as_bytes()])
    }

    fn own_aad(&self, scope: &Scope, peer: &Scope, receipt: &Scope, group: bool) -> Scope {
        let domain: &[u8] = if group {
            b"group-own-id-capsule"
        } else {
            b"own-id-capsule"
        };
        self.digest(domain, &[scope, peer, receipt])
    }

    fn seal_own_id(
        &self,
        scope: &Scope,
        peer: &Scope,
        key: &Scope,
        id: &str,
        group: bool,
    ) -> Option<Vec<u8>> {
        if !crate::relations::message_id(id) || self.receipt_key(scope, peer, id) != *key {
            return None;
        }
        let mut nonce = [0; 12];
        SystemRandom::new().fill(&mut nonce).ok()?;
        let mut encrypted = id.as_bytes().to_vec();
        self.own_encryption
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(self.own_aad(scope, peer, key, group)),
                &mut encrypted,
            )
            .ok()?;
        let mut out = nonce.to_vec();
        out.extend_from_slice(&encrypted);
        Some(out)
    }

    pub(crate) fn open_own_id(
        &self,
        scope: &Scope,
        peer: &Scope,
        key: &Scope,
        group: bool,
        mut capsule: Vec<u8>,
    ) -> Option<MessageId> {
        if !(29..=156).contains(&capsule.len()) {
            return None;
        }
        let nonce = aead::Nonce::try_assume_unique_for_key(&capsule[..12]).ok()?;
        let bytes = self
            .own_encryption
            .open_in_place(
                nonce,
                aead::Aad::from(self.own_aad(scope, peer, key, group)),
                &mut capsule[12..],
            )
            .ok()?;
        let id = std::str::from_utf8(bytes).ok()?;
        if !crate::relations::message_id(id) || self.receipt_key(scope, peer, id) != *key {
            return None;
        }
        MessageId::new(id).ok()
    }

    fn quote_aad(&self, scope: &Scope, peer: &Scope, identity: &Scope, body: &str) -> Scope {
        self.digest(
            b"direct-quote-capsule",
            &[scope, peer, identity, body.as_bytes()],
        )
    }

    fn seal_quote(
        &self,
        scope: &Scope,
        peer: &Scope,
        identity: &Scope,
        body: &str,
        id: &str,
    ) -> Option<Vec<u8>> {
        let mut nonce = [0; 12];
        SystemRandom::new().fill(&mut nonce).ok()?;
        let mut encrypted = id.as_bytes().to_vec();
        self.quote_encryption
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(self.quote_aad(scope, peer, identity, body)),
                &mut encrypted,
            )
            .ok()?;
        let mut capsule = Vec::with_capacity(nonce.len() + encrypted.len());
        capsule.extend_from_slice(&nonce);
        capsule.extend_from_slice(&encrypted);
        Some(capsule)
    }

    pub(crate) fn open_direct_message_id(
        &self,
        scope: &Scope,
        peer: &Scope,
        recipient: &Jid,
        proof: &mut wire::OutQuote,
    ) -> Option<whatsapp_rust::MessageId> {
        if !(29..=156).contains(&proof.capsule.len()) || !wire::valid_text(&proof.body) {
            return None;
        }
        let nonce = aead::Nonce::try_assume_unique_for_key(&proof.capsule[..12]).ok()?;
        let opened = self
            .quote_encryption
            .open_in_place(
                nonce,
                aead::Aad::from(self.quote_aad(scope, peer, &proof.identity, &proof.body)),
                &mut proof.capsule[12..],
            )
            .ok()?;
        let id = std::str::from_utf8(opened).ok()?;
        if !crate::relations::message_id(id)
            || self.message_reference(scope, peer, recipient, id) != proof.identity
        {
            return None;
        }
        whatsapp_rust::MessageId::new(id).ok()
    }

    fn open_quote(
        &self,
        scope: &Scope,
        peer: &Scope,
        recipient: &Jid,
        mut quote: wire::OutQuote,
    ) -> Option<Box<wa::ContextInfo>> {
        let id = self.open_direct_message_id(scope, peer, recipient, &mut quote)?;
        let original = wa::Message::text(quote.body);
        Some(Box::new(
            whatsapp_rust::wacore::proto_helpers::build_quote_context_with_info(
                id.as_str(),
                recipient,
                recipient,
                recipient,
                &original,
            ),
        ))
    }

    pub(crate) fn prepare(
        &self,
        scope: Scope,
        client: &Client,
        send: wire::SendText,
    ) -> Option<PreparedText> {
        if !client.is_logged_in()
            || !client.is_socket_connected()
            || self.account_scope(client) != Some(scope)
        {
            return None;
        }
        let recipient = if scope == send.peer {
            if send.group.is_some() || send.quote.is_some() || send.group_quote_actor.is_some() {
                return None;
            }
            self.open_self_chat(client, &scope, send.route)?
        } else {
            let recipient =
                self.open_chat_route(&scope, &send.peer, send.group.is_some(), send.route)?;
            if crate::relations::local(client, &recipient) {
                return None;
            }
            recipient
        };
        let (quote, group_quote_author) =
            match (send.group.is_some(), send.quote, send.group_quote_actor) {
                (false, Some(quote), None) => (
                    Some(self.open_quote(&scope, &send.peer, &recipient, quote)?),
                    None,
                ),
                (true, Some(quote), Some(actor)) => {
                    let (context, author) =
                        self.open_group_quote(&scope, &send.peer, &recipient, &actor, quote)?;
                    if crate::relations::local(client, &author) {
                        return None;
                    }
                    (Some(context), Some(author))
                }
                (_, None, None) => (None, None),
                _ => return None,
            };
        let id = client.generate_message_id();
        let key = self.receipt_key(&scope, &send.peer, id.as_str());
        let capsule =
            self.seal_own_id(&scope, &send.peer, &key, id.as_str(), send.group.is_some())?;
        Some(PreparedText {
            attempt: send.attempt,
            peer: send.peer,
            key,
            capsule,
            account: scope,
            recipient,
            id,
            body: send.body,
            quote,
            group_quote_author,
            group: send.group,
        })
    }

    pub(crate) async fn submit(
        &self,
        client: Arc<Client>,
        send: PreparedText,
        receipts: &mpsc::Sender<crate::receipts::Observed>,
        group_receipts: &crate::group_receipts::Book,
    ) -> wire::SendOutcome {
        use wire::SendOutcome;
        if !client.is_logged_in()
            || !client.is_socket_connected()
            || self.account_scope(&client) != Some(send.account)
        {
            return SendOutcome::NotStarted;
        }
        let recipient = if send.peer == send.account {
            // Local alias checks only. The normal SDK performs its own
            // device fan-out as part of the one explicit send below.
            let Ok(Some(exact)) = tokio::time::timeout(
                Duration::from_secs(3),
                crate::self_chat::send_address(&client, &send.recipient),
            )
            .await
            else {
                return SendOutcome::NotStarted;
            };
            if !client.is_logged_in()
                || !client.is_socket_connected()
                || self.account_scope(&client) != Some(send.account)
            {
                return SendOutcome::NotStarted;
            }
            exact
        } else {
            send.recipient
        };
        let message = if let Some(quote) = send.quote {
            wa::Message::text_with_context(send.body, *quote)
        } else {
            wa::Message::text(send.body)
        };
        let mut options = SendOptions::default().with_message_id(send.id.clone());
        let audience = if let Some(group) = &send.group {
            let Some(metadata) = group_preflight(
                &client,
                &recipient,
                group.observed_subject.as_deref(),
                send.group_quote_author.as_ref(),
                // Plain and quoted text both require an ordinary group.
                // The exact optional quoted author is a separate check.
                true,
            )
            .await
            else {
                return SendOutcome::NotStarted;
            };
            if !client.is_logged_in()
                || !client.is_socket_connected()
                || self.account_scope(&client) != Some(send.account)
            {
                return SendOutcome::NotStarted;
            }
            // Built-in exact-group topology validation for this one action.
            // The canonical SDK alone can do same-ID delta repair to uncovered
            // devices; Studio never replays this command.
            options = options.with_group_metadata_freshness(Freshness::Refresh);
            crate::group_receipts::Audience::from_preflight(
                &client,
                self,
                &send.account,
                &send.peer,
                &metadata,
            )
        } else {
            None
        };
        // The pin's general ServerAck projection loses the raw 'code'
        // rejection attribute. Observe only this exact authenticated ACK
        // through the public one-shot waiter, never a general raw feed.
        let group_ack = send.group.as_ref().map(|_| {
            client.wait_for_node(
                NodeFilter::tag("ack")
                    .attr("class", "message")
                    .attr("id", send.id.as_str())
                    .from_jid(&recipient),
            )
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let request = SendRequest::new(&recipient, message).with_options(options);
        match tokio::time::timeout_at(deadline, client.send(request)).await {
            Ok(Ok(result)) if result.message_id == send.id && result.to == recipient => {
                if let Some(waiter) = group_ack
                    && let Ok(Ok(ack)) = tokio::time::timeout_at(
                        deadline.min(tokio::time::Instant::now() + Duration::from_secs(2)),
                        waiter,
                    )
                    .await
                    && client.is_logged_in()
                    && client.is_socket_connected()
                    && self.account_scope(&client) == Some(send.account)
                {
                    let node = ack.get();
                    if node.content.is_none()
                        && node.get_attr("error").is_none()
                        && node.get_attr("code").is_none()
                        && node
                            .get_attr("t")
                            .and_then(|value| value.as_str().parse::<i64>().ok())
                            .is_some_and(|seconds| seconds > 0)
                    {
                        if let Some(audience) = audience {
                            group_receipts.acknowledged(
                                send.account,
                                send.peer,
                                send.key,
                                audience,
                            );
                        }
                        let _ = receipts.try_send(crate::receipts::Observed {
                            scope: send.account,
                            receipt: wire::Receipt {
                                peer: send.peer,
                                key: send.key,
                                evidence: wire::Evidence::GroupAcknowledged,
                            },
                        });
                    }
                }
                SendOutcome::HandedToConnection
            }
            _ => SendOutcome::Unknown,
        }
    }

    fn project(
        &self,
        client: &Client,
        account: &Scope,
        incoming: &InboundMessage,
    ) -> io::Result<Option<Text>> {
        let info = &incoming.info;
        let src = &info.source;
        if info.is_status_stanza
            || info.unavailable_request_id.is_some()
            || !matches!(info.edit, EditAttribute::Empty)
            || incoming.edit_origin.is_some()
            || incoming.ephemeral_expiration.is_some_and(|secs| secs > 0)
            || incoming.comment_target.is_some()
        {
            return Ok(None);
        }
        if src.is_from_me {
            if src.is_group {
                return Ok(self.project_group_device_echo(client, account, incoming));
            }
            let own_chat = self.project_self_text(client, account, incoming)?;
            return Ok(own_chat.or_else(|| self.project_direct_echo(client, account, incoming)));
        }
        let Some(sender) = direct(&src.sender) else {
            return Ok(None);
        };
        if crate::relations::local(client, &sender) {
            return Ok(None);
        }
        let (chat, group_author) = if src.is_group {
            let Some(group) = group_jid(&src.chat) else {
                return Ok(None);
            };
            let actor = self.group_author_key(account, &group, &sender);
            let label = display_name(&info.push_name);
            (
                group,
                Some(wire::GroupAuthor {
                    actor,
                    label: (!label.is_empty()).then_some(label),
                }),
            )
        } else {
            let Some(chat) = direct(&src.chat) else {
                return Ok(None);
            };
            if chat != sender {
                return Ok(None);
            }
            (chat, None)
        };
        let event_id = info.id.as_str().as_bytes();
        let at_ms = info.timestamp.as_millis();
        let poll = crate::polls::project(&incoming.message);
        let location = static_location(&incoming.message);
        let non_text = poll.is_some() || location.is_some();
        if non_text
            && (!crate::relations::message_id(info.id.as_str())
                || crate::relations::local(client, &sender))
        {
            return Ok(None);
        }
        let (body, attachment) = if non_text {
            ("", None)
        } else if let Some(text) = plain_text(&incoming.message) {
            (text, None)
        } else if let Some((caption, media)) = media_metadata(&incoming.message) {
            (caption, Some(media))
        } else {
            return Ok(None);
        };
        let exact_attachment = attachment.is_some_and(|media| {
            matches!(
                media.kind,
                wire::MediaKind::StickerWebp | wire::MediaKind::VideoMp4
            )
        });
        if (exact_attachment
            && (!crate::relations::message_id(info.id.as_str())
                || crate::relations::local(client, &sender)))
            || event_id.is_empty()
            || event_id.len() > 128
            || at_ms <= 0
        {
            return Ok(None);
        }
        let address = chat.to_string();
        let peer = self.peer(account, &address);
        let reference = crate::relations::message_id(info.id.as_str()).then(|| {
            let identity = self.message_reference(account, &peer, &sender, info.id.as_str());
            let reply_capsule = match (group_author.is_some(), attachment.is_none() && !non_text) {
                (false, true) => self.seal_quote(account, &peer, &identity, body, info.id.as_str()),
                (true, true) => self.seal_group_quote(
                    account,
                    &peer,
                    &identity,
                    body,
                    &sender,
                    info.id.as_str(),
                ),
                (_, false) => None,
            };
            wire::Reference {
                identity,
                quote: if non_text || exact_attachment {
                    None
                } else {
                    self.quote_target(client, account, &peer, &chat, &incoming.message)
                },
                reply_capsule,
                forwarded: incoming.message.is_forwarded(),
            }
        });
        let link_preview = if attachment.is_none()
            && !non_text
            && !crate::relations::local(client, &sender)
            && reference
                .as_ref()
                .is_some_and(|r| !r.forwarded && r.quote.is_none())
        {
            crate::link_preview::project(&incoming.message, body)
        } else {
            None
        };
        let sender = src.sender.to_string();
        let source = src.chat.to_string();
        let event = self.digest(
            b"event",
            &[account, source.as_bytes(), sender.as_bytes(), event_id],
        );
        let route = self.seal(account, &peer, &address)?;
        Ok(Some(Text {
            peer,
            event,
            route,
            label: if group_author.is_none() {
                display_name(&info.push_name)
            } else {
                String::new()
            },
            group_author,
            mentioned_you: false,
            attachment,
            poll,
            location,
            link_preview,
            reference,
            direct_echo: None,
            group_echo: None,
            at_ms,
            body: body.to_owned(),
        }))
    }
}

pub(crate) async fn group_may_send(
    client: &Client,
    expected: &Jid,
    reviewed_subject: Option<&str>,
    quoted_author: Option<&Jid>,
) -> bool {
    group_preflight(
        client,
        expected,
        reviewed_subject,
        quoted_author,
        quoted_author.is_some(),
    )
    .await
    .is_some()
}

pub(crate) async fn own_group_may_revoke(
    client: &Client,
    expected: &Jid,
    reviewed_subject: Option<&str>,
) -> bool {
    group_preflight(client, expected, reviewed_subject, None, true)
        .await
        .is_some()
}

async fn group_preflight(
    client: &Client,
    expected: &Jid,
    reviewed_subject: Option<&str>,
    quoted_author: Option<&Jid>,
    require_ordinary: bool,
) -> Option<GroupMetadata> {
    // The standard exact-group lookup runs only inside the explicit action.
    // It is never a background roster or history import.
    let groups = client.groups();
    let Ok(Ok(metadata)) =
        tokio::time::timeout(Duration::from_secs(12), groups.fetch_metadata(expected)).await
    else {
        return None;
    };
    if !group_can_post(&metadata, expected, reviewed_subject, require_ordinary) {
        return None;
    }
    // Never treat the group send helper's synthetic self append as
    // membership. The authenticated group reply itself must name this account.
    let exact = metadata
        .participants
        .iter()
        .filter(|p| direct(&p.jid).is_some_and(|author| crate::relations::local(client, &author)))
        .take(2)
        .count()
        == 1
        && quoted_author.is_none_or(|author| {
            metadata
                .participants
                .iter()
                .filter(|member| direct(&member.jid).as_ref() == Some(author))
                .take(2)
                .count()
                == 1
        });
    exact.then_some(metadata)
}

/// Conditions shared by ordinary group sends. This alone is not
/// authorization: the caller separately proves the live account is a member.
pub(crate) fn group_can_post(
    metadata: &GroupMetadata,
    expected: &Jid,
    reviewed_subject: Option<&str>,
    require_ordinary: bool,
) -> bool {
    !(group_jid(&metadata.id).as_ref() != Some(expected)
        || metadata.is_parent_group
        || metadata.parent_group_jid.is_some()
        || metadata.is_default_sub_group
        || metadata.is_general_chat
        || metadata.is_announcement
        || metadata.is_suspended
        || metadata.is_hidden_group
        || metadata.is_incognito
        || (require_ordinary && metadata.is_support_group)
        || metadata.has_missing_participant_identification
        || metadata
            .ephemeral
            .as_ref()
            .is_some_and(|settings| settings.expiration != Some(0))
        || !(1..=1024).contains(&metadata.participants.len())
        || metadata
            .participant_count
            .is_some_and(|n| n as usize != metadata.participants.len())
        || reviewed_subject.is_some_and(|subject| {
            metadata.subject.as_deref().map(display_name).as_deref() != Some(subject)
        }))
}

pub(crate) fn group_jid(jid: &Jid) -> Option<Jid> {
    let id = jid.user.as_str();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if jid.is_group()
        && jid.device == 0
        && jid.agent == 0
        && jid.integrator == 0
        && id.len() <= 48
        && (digits(id)
            || id
                .split_once('-')
                .is_some_and(|(a, b)| digits(a) && digits(b)))
    {
        Some(jid.clone())
    } else {
        None
    }
}

pub(crate) fn direct(jid: &Jid) -> Option<Jid> {
    if !(jid.is_pn() || jid.is_lid())
        || jid.integrator != 0
        || !(1..=32).contains(&jid.user.len())
        || jid.user.as_str() == "0"
        || !jid.user.bytes().all(|ch| ch.is_ascii_digit())
    {
        return None;
    }
    let plain = jid.to_non_ad();
    (!plain.is_bot()).then_some(plain)
}

pub(crate) fn length_delimited(tag: u32, value: u32) -> u32 {
    fn varint(n: u32) -> u32 {
        (32 - n.leading_zeros()).max(1).div_ceil(7)
    }
    varint(tag << 3 | 2) + varint(value) + value
}

pub(crate) fn plain_text(message: &wa::Message) -> Option<&str> {
    // Select only direct conversation/extended text, not nested wrappers or
    // captions. Comparing encoded size also refuses mixed top-level payloads.
    let (body, recognized) = match (
        &message.conversation,
        message.extended_text_message.as_option(),
    ) {
        (Some(text), None) if wire::valid_text(text) => {
            (text.as_str(), length_delimited(1, text.len() as u32))
        }
        (None, Some(ext))
            if ext.view_once != Some(true)
                && ext
                    .context_info
                    .as_option()
                    .is_none_or(|ctx| ctx.expiration.unwrap_or(0) == 0) =>
        {
            let body = ext.text.as_deref().filter(|body| wire::valid_text(body))?;
            (body, length_delimited(6, ext.encoded_len()))
        }
        _ => return None,
    };
    let metadata = message
        .message_context_info
        .as_option()
        .map_or(0, |ctx| length_delimited(35, ctx.encoded_len()));
    (message.encoded_len() == recognized + metadata).then_some(body)
}

// Accept the direct ordinary sticker leaf only. The SDK still exposes the
// original view-once/ephemeral wrapper fields; the exact top-level size
// rejects wrappers and mixed payloads. No thumbnail or URL is used.
pub(crate) fn static_sticker(message: &wa::Message) -> Option<&wa::message::StickerMessage> {
    let sticker = message.sticker_message.as_option()?;
    if sticker.mimetype.as_deref() != Some("image/webp")
        || sticker.is_animated == Some(true)
        || sticker.is_lottie == Some(true)
        || sticker.is_avatar == Some(true)
        || sticker.is_ai_sticker == Some(true)
        || sticker.premium.unwrap_or_default() != 0
        || sticker.audio.is_some()
        || sticker.first_frame_sidecar.is_some()
        || sticker.first_frame_length.unwrap_or_default() != 0
        || sticker.width.is_some_and(|n| !(1..=1024).contains(&n))
        || sticker.height.is_some_and(|n| !(1..=1024).contains(&n))
        || sticker
            .file_length
            .is_some_and(|n| !wire::MediaKind::StickerWebp.supports_copy(n))
    {
        return None;
    }
    direct_unrestricted_media(
        message,
        sticker.context_info.as_option(),
        26,
        sticker.encoded_len(),
    )
    .then_some(sticker)
}

/// An ordinary direct MP4 leaf, not a round-video message, GIF, status,
/// disappearing item or forwarded media wrapper. Optional alternate
/// representations and preview credentials never leave the envelope.
pub(crate) fn ordinary_video(message: &wa::Message) -> Option<&wa::message::VideoMessage> {
    use wa::message::video_message::{Attribution, VideoSourceType};

    let video = message.video_message.as_option()?;
    let context = video.context_info.as_option();
    if video.mimetype.as_deref() != Some("video/mp4")
        || video.view_once == Some(true)
        || video.gif_playback == Some(true)
        || video
            .gif_attribution
            .is_some_and(|a| a != Attribution::NONE)
        || video
            .video_source_type
            .is_some_and(|kind| kind != VideoSourceType::USER_VIDEO)
        || video
            .external_share_full_video_duration_in_seconds
            .is_some()
        || video.motion_photo_presentation_offset_ms.is_some()
        || video.static_url.is_some()
        || video.metadata_url.is_some()
        || video.dash_manifest_url.is_some()
        || !video.interactive_annotations.is_empty()
        || !video.annotations.is_empty()
        || video.width.is_some_and(|n| !(1..=8192).contains(&n))
        || video.height.is_some_and(|n| !(1..=8192).contains(&n))
        || video
            .file_length
            .is_some_and(|n| !(1..=wire::MAX_DECLARED_MEDIA).contains(&n))
        || context.is_some_and(|context| {
            context.after_read_duration.unwrap_or_default() != 0
                || context.is_group_status == Some(true)
                || context.is_spoiler == Some(true)
                || context.paired_media_type.is_some()
        })
    {
        return None;
    }
    direct_unrestricted_media(message, context, 9, video.encoded_len()).then_some(video)
}

fn direct_unrestricted_media(
    message: &wa::Message,
    leaf_context: Option<&wa::ContextInfo>,
    tag: u32,
    size: u32,
) -> bool {
    if message.is_view_once()
        || leaf_context.is_some_and(|context| {
            context.expiration.unwrap_or_default() != 0
                || context.ephemeral_shared_secret.is_some()
                || context.disappearing_mode.is_set()
        })
    {
        return false;
    }
    let context = message.message_context_info.as_option();
    if context.is_some_and(|context| {
        context.limit_sharing.is_set()
            || context.limit_sharing_v2.is_set()
            || context.acp2_setting.is_set()
            || context.message_association.is_set()
            || context.message_add_on_duration_in_secs.is_some()
            || context.message_add_on_expiry_type.is_some()
    }) {
        return false;
    }
    let meta = context.map_or(0, |value| length_delimited(35, value.encoded_len()));
    message.encoded_len() == length_delimited(tag, size) + meta
}

// Static, unwrapped and permanent location messages only. The independent
// live-location message, live variant and motion never produce a saved pin.
fn static_location(message: &wa::Message) -> Option<wire::Location> {
    let pin = message.location_message.as_option()?;
    let size = pin.encoded_len();
    if size > 16 * 1024
        || message.is_view_once()
        || message.is_forwarded()
        || pin.is_live == Some(true)
        || pin.speed_in_mps.is_some_and(|speed| speed != 0.0)
        || pin
            .degrees_clockwise_from_magnetic_north
            .unwrap_or_default()
            != 0
        || pin
            .context_info
            .as_option()
            .is_some_and(|ctx| ctx.encoded_len() != 0)
    {
        return None;
    }
    let ordinary_meta = match message.message_context_info.as_option() {
        Some(ctx) => length_delimited(35, crate::polls::ordinary_context(ctx)?),
        None => 0,
    };
    if message.encoded_len() != length_delimited(5, size) + ordinary_meta {
        return None;
    }
    let latitude = pin.degrees_latitude?;
    let longitude = pin.degrees_longitude?;
    if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
        return None;
    }
    // Nothing else (address, name, URL or thumbnail) leaves this process.
    Some(wire::Location {
        latitude_e5: (latitude * 100_000.0).round() as i32,
        longitude_e5: (longitude * 100_000.0).round() as i32,
    })
}

/// Narrower than saving: recognize an ordinary unwrapped PNG with no
/// forwarding, ephemeral leaf context, unknown privacy fields or wrappers.
pub(crate) fn ordinary_viewable_png(message: &wa::Message, bytes: u64) -> bool {
    let Some(image) = message.image_message.as_option() else {
        return false;
    };
    if image.mimetype.as_deref() != Some("image/png")
        || image.file_length != Some(bytes)
        || image.view_once == Some(true)
        || message.is_view_once()
        || message.is_forwarded()
        || image
            .context_info
            .as_option()
            .is_some_and(|info| info.encoded_len() != 0)
    {
        return false;
    }
    let meta = match message.message_context_info.as_option() {
        None => 0,
        Some(context) => {
            let Some(size) = crate::polls::ordinary_context(context) else {
                return false;
            };
            length_delimited(35, size)
        }
    };
    message.encoded_len() == length_delimited(3, image.encoded_len()) + meta
}

fn media_metadata(message: &wa::Message) -> Option<(&str, wire::DeclaredMedia)> {
    use wire::MediaKind;
    if message.sticker_message.is_set() {
        let sticker = static_sticker(message)?;
        return Some((
            "",
            wire::DeclaredMedia {
                kind: MediaKind::StickerWebp,
                byte_size: sticker.file_length,
                duration_seconds: None,
            },
        ));
    }
    if message.video_message.is_set() {
        let video = ordinary_video(message)?;
        let caption = video.caption.as_deref().filter(|s| wire::valid_text(s));
        return Some((
            caption.unwrap_or_default(),
            wire::DeclaredMedia {
                kind: MediaKind::VideoMp4,
                byte_size: video.file_length,
                duration_seconds: video
                    .seconds
                    .filter(|n| (1..=wire::MAX_VIDEO_SECONDS).contains(n)),
            },
        ));
    }
    let image = message.image_message.as_option();
    let document = message.document_message.as_option();
    let audio = message.audio_message.as_option();
    let (tag, size, caption, declared, duration_seconds, kind) = match (image, document, audio) {
        (Some(image), None, None)
            if image.view_once != Some(true)
                && image
                    .context_info
                    .as_option()
                    .is_none_or(|c| c.expiration.unwrap_or(0) == 0) =>
        {
            let kind = match image.mimetype.as_deref()? {
                "image/jpeg" => MediaKind::ImageJpeg,
                "image/png" => MediaKind::ImagePng,
                _ => return None,
            };
            (
                3,
                image.encoded_len(),
                image.caption.as_deref(),
                image.file_length,
                None,
                kind,
            )
        }
        (None, Some(document), None)
            if document.mimetype.as_deref() == Some("application/pdf")
                && document.contact_vcard != Some(true)
                && document
                    .context_info
                    .as_option()
                    .is_none_or(|c| c.expiration.unwrap_or(0) == 0) =>
        {
            (
                7,
                document.encoded_len(),
                document.caption.as_deref(),
                document.file_length,
                None,
                MediaKind::Pdf,
            )
        }
        (None, None, Some(audio))
            if audio.view_once != Some(true)
                && audio.mimetype.as_deref().is_some_and(ogg_opus_mime)
                && audio
                    .context_info
                    .as_option()
                    .is_none_or(|c| c.expiration.unwrap_or(0) == 0) =>
        {
            (
                8,
                audio.encoded_len(),
                None,
                audio.file_length,
                audio
                    .seconds
                    .filter(|n| (1..=wire::MAX_AUDIO_SECONDS).contains(n)),
                if audio.ptt == Some(true) {
                    MediaKind::VoiceOpus
                } else {
                    MediaKind::AudioOpus
                },
            )
        }
        _ => return None,
    };
    // Direct top-level supported frames only; no view-once/ephemeral or other
    // wrappers, mixed payloads, names, URLs, hashes, thumbnails, keys or bytes.
    let meta = message
        .message_context_info
        .as_option()
        .map_or(0, |m| length_delimited(35, m.encoded_len()));
    if message.encoded_len() != length_delimited(tag, size) + meta {
        return None;
    }
    let caption = caption.filter(|s| wire::valid_text(s)).unwrap_or_default();
    let byte_size = declared.filter(|n| (1..=wire::MAX_DECLARED_MEDIA).contains(n));
    Some((
        caption,
        wire::DeclaredMedia {
            kind,
            byte_size,
            duration_seconds,
        },
    ))
}

fn ogg_opus_mime(value: &str) -> bool {
    let Some((media, parameter)) = value.split_once(';') else {
        return false;
    };
    let Some((key, codec)) = parameter.trim().split_once('=') else {
        return false;
    };
    let codec = codec.trim();
    media.trim().eq_ignore_ascii_case("audio/ogg")
        && key.trim().eq_ignore_ascii_case("codecs")
        && (codec.eq_ignore_ascii_case("opus") || codec.eq_ignore_ascii_case("\"opus\""))
}

pub(crate) fn display_name(value: &str) -> String {
    let value = value.trim();
    if value.len() > 120
        || value.chars().any(|ch| {
            ch.is_control()
                || matches!(ch, '\u{061c}' | '\u{200e}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        String::new()
    } else {
        value.to_owned()
    }
}

pub(crate) struct PendingBatch {
    pub(crate) account: Scope,
    pub(crate) rows: Vec<Text>,
    pub(crate) reactions: Vec<wire::Reaction>,
    pub(crate) events: Vec<wire::Mutation>,
    pub(crate) candidates: Vec<media::Capability>,
    pub(crate) voting: Vec<crate::poll_vote::Capability>,
    pub(crate) cards: Vec<crate::contact_card::Candidate>,
    pub(crate) mentions: Vec<(usize, crate::group_mentions::Proof)>,
    pub(crate) durable: oneshot::Sender<bool>,
}

pub(crate) struct Intake {
    routes: Arc<Routes>,
    pipe: mpsc::Sender<PendingBatch>,
    one_batch: Semaphore,
}

impl Intake {
    pub(crate) fn new(routes: Arc<Routes>, pipe: mpsc::Sender<PendingBatch>) -> Self {
        Self {
            routes,
            pipe,
            one_batch: Semaphore::new(1),
        }
    }
}

#[async_trait::async_trait]
impl InboundDurabilityHook for Intake {
    async fn on_messages(
        &self,
        client: Arc<Client>,
        batch: &[InboundMessage],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        // Do not hold a Studio/SDK payload queue on overflow. Let the pin's
        // own bounded journals retain unacknowledged supported messages.
        let _one = self.one_batch.try_acquire().map_err(|_| unavailable())?;
        let outcome = tokio::time::timeout(COMMIT_LIMIT, async {
            // e198 declares Connected only after its offline delivery drain.
            // This hook participates in settling that drain. Gate intake on
            // an authenticated socket; never wait here for full readiness.
            if !client.is_logged_in() || !client.is_socket_connected() {
                return Err(unavailable());
            }
            let account = self.routes.account_scope(&client).ok_or_else(unavailable)?;
            let mut rows = Vec::new();
            let mut reactions = Vec::new();
            let mut events = Vec::new();
            let mut charge = 0;
            let mut candidates = Vec::new();
            let mut seen_media = std::collections::HashSet::new();
            let mut voting = Vec::new();
            let mut direct_votes = 0;
            let mut group_votes = 0;
            let mut cards = Vec::new();
            let mut mentions = Vec::new();
            for message in batch {
                if let Some(event) = self.routes.mutation(&client, &account, message) {
                    self.routes.own_forward.observe(account, &event);
                    self.routes.group_stars.lifecycle(account, &event);
                    if event.group
                        && !event.own
                        && matches!(&event.action, wire::MutationAction::Revoke)
                    {
                        // Revoke audio before queuing the corresponding
                        // durable event, even if Studio is still busy.
                        self.routes
                            .group_echo
                            .withhold_voice(Some((account, event.peer)));
                    }
                    charge += event.charge();
                    if rows.len() + reactions.len() + events.len() == wire::MAX_BATCH
                        || charge > wire::MAX_BYTES
                    {
                        return Err(unavailable());
                    }
                    events.push(event);
                } else if let Some(reaction) = self.routes.reaction(&client, &account, message) {
                    charge += wire::REACTION_CHARGE;
                    if rows.len() + reactions.len() + events.len() == wire::MAX_BATCH
                        || charge > wire::MAX_BYTES
                    {
                        return Err(unavailable());
                    }
                    reactions.push(reaction);
                } else if let Some(row) = self.routes.project(&client, &account, message)? {
                    charge += row.charge();
                    if rows.len() + reactions.len() + events.len() == wire::MAX_BATCH
                        || charge > wire::MAX_BYTES
                    {
                        return Err(unavailable());
                    }
                    if let Some(media) = row.attachment
                        && seen_media.insert((row.peer, row.event))
                        && candidates.len() < media::CAPACITY
                        && let Some(bytes) = media.byte_size
                        && let Some(capability) = media::Capability::capture(
                            &client,
                            &self.routes,
                            account,
                            wire::MediaLookup {
                                key: (row.peer, row.event),
                                kind: media.kind,
                                bytes,
                            },
                            &row,
                            message,
                        )
                    {
                        candidates.push(capability);
                    }
                    let count = if row.group_author.is_some() {
                        &mut group_votes
                    } else {
                        &mut direct_votes
                    };
                    if *count < crate::poll_vote::CAPACITY
                        && let Some(capability) = crate::poll_vote::Capability::capture(
                            &self.routes,
                            account,
                            &row,
                            message,
                        )
                    {
                        *count += 1;
                        voting.push(capability);
                    }
                    if let Some(proof) = crate::group_mentions::Proof::capture(
                        &client,
                        &self.routes,
                        account,
                        &row,
                        message,
                    ) {
                        mentions.push((rows.len(), proof));
                    }
                    rows.push(row);
                } else if cards.len() < wire::CONTACT_CARD_CAPACITY
                    && let Some(card) = crate::contact_card::Candidate::capture(
                        &client,
                        &self.routes,
                        account,
                        message,
                    )
                {
                    cards.push(card);
                }
            }
            if rows.is_empty() && reactions.is_empty() && events.is_empty() && cards.is_empty() {
                return Ok(());
            }
            let (durable, reply) = oneshot::channel();
            self.pipe
                .send(PendingBatch {
                    account,
                    rows,
                    reactions,
                    events,
                    candidates,
                    voting,
                    cards,
                    mentions,
                    durable,
                })
                .await
                .map_err(|_| unavailable())?;
            if reply.await == Ok(true) {
                Ok(())
            } else {
                Err(unavailable())
            }
        })
        .await
        .map_err(|_| unavailable())?;
        outcome.map_err(Into::into)
    }
}
