//! The opaque group quote holds exactly the authenticated author and stanza
//! ID. It is never reconstructed from a label, embedded quote, or alias.
use whatsapp_rust::{
    Jid, MessageId,
    prelude::{MessageBuilderExt, wa},
};

use super::{Routes, direct};
use crate::{
    relations::message_id,
    wire::{self, OutQuote, Scope},
};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};

impl Routes {
    pub(crate) fn group_author_key(&self, scope: &Scope, group: &Jid, sender: &Jid) -> Scope {
        self.digest(
            b"group-author",
            &[
                scope,
                group.to_string().as_bytes(),
                sender.to_string().as_bytes(),
            ],
        )
    }

    fn group_quote_aad(&self, scope: &Scope, peer: &Scope, identity: &Scope, body: &str) -> Scope {
        self.digest(
            b"group-quote-capsule/v1",
            &[scope, peer, identity, body.as_bytes()],
        )
    }

    pub(super) fn seal_group_quote(
        &self,
        scope: &Scope,
        peer: &Scope,
        identity: &Scope,
        body: &str,
        sender: &Jid,
        id: &str,
    ) -> Option<Vec<u8>> {
        if !message_id(id)
            || self.message_reference(scope, peer, sender, id) != *identity
            || direct(sender).as_ref() != Some(sender)
            || !wire::valid_text(body)
        {
            return None;
        }
        let author = sender.to_string();
        // Share the existing bounded encrypted reference column and pipe.
        // Longer provider references are deliberately not made replyable.
        if author.len() + 1 + id.len() > 128 {
            return None;
        }
        let mut nonce = [0; 12];
        SystemRandom::new().fill(&mut nonce).ok()?;
        let mut sealed = Vec::with_capacity(144);
        sealed.extend_from_slice(author.as_bytes());
        sealed.push(0);
        sealed.extend_from_slice(id.as_bytes());
        self.quote_encryption
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(self.group_quote_aad(scope, peer, identity, body)),
                &mut sealed,
            )
            .ok()?;
        let mut capsule = nonce.to_vec();
        capsule.extend_from_slice(&sealed);
        Some(capsule)
    }

    pub(super) fn open_group_quote(
        &self,
        scope: &Scope,
        peer: &Scope,
        group: &Jid,
        actor: &Scope,
        mut quote: OutQuote,
    ) -> Option<(Box<wa::ContextInfo>, Jid)> {
        let (id, sender) = self.open_group_message_ref(scope, peer, group, actor, &mut quote)?;
        // Both target and quoted chat are this authenticated group.
        let original = wa::Message::text(quote.body);
        let context = whatsapp_rust::wacore::proto_helpers::build_quote_context_with_info(
            id.as_str(),
            &sender,
            group,
            group,
            &original,
        );
        Some((Box::new(context), sender))
    }

    pub(crate) fn open_group_message_ref(
        &self,
        scope: &Scope,
        peer: &Scope,
        group: &Jid,
        actor: &Scope,
        quote: &mut OutQuote,
    ) -> Option<(MessageId, Jid)> {
        if !(31..=156).contains(&quote.capsule.len()) || !wire::valid_text(&quote.body) {
            return None;
        }
        let nonce = aead::Nonce::try_assume_unique_for_key(&quote.capsule[..12]).ok()?;
        let opened = self
            .quote_encryption
            .open_in_place(
                nonce,
                aead::Aad::from(self.group_quote_aad(scope, peer, &quote.identity, &quote.body)),
                &mut quote.capsule[12..],
            )
            .ok()?;
        let (raw, id) = std::str::from_utf8(opened).ok()?.split_once('\0')?;
        let sender = direct(&raw.parse().ok()?)?;
        if sender.to_string() != raw
            || self.group_author_key(scope, group, &sender) != *actor
            || !message_id(id)
            || self.message_reference(scope, peer, &sender, id) != quote.identity
        {
            return None;
        }
        Some((MessageId::new(id).ok()?, sender))
    }
}
