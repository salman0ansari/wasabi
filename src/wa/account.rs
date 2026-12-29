//! Our own account: profile, privacy, the blocked list and the media cache,
//! asked for by the Settings page. Every request answers, so the page can
//! show what WhatsApp said instead of guessing.

use std::collections::HashMap;

use tokio::sync::oneshot::Sender;
use whatsapp_rust::usync::{
    UsyncContext, UsyncMode, UsyncProtocol, UsyncProtocolResult, UsyncQuery, UsyncUser,
};
use whatsapp_rust::wacore::iq::privacy::{PrivacyCategory, PrivacyValue};

use super::*;

pub type Reply<T> = Sender<Result<T, String>>;

#[derive(Debug)]
pub enum Request {
    /// Our About text.
    About(Reply<String>),
    SetName(String, Reply<()>),
    /// Keep the new name, so it still shows after a restart.
    RememberName(String),
    SetAbout(String, Reply<()>),
    /// A square JPEG, or None to remove the photo.
    SetPhoto(Option<Vec<u8>>, Reply<()>),
    Privacy(Reply<Privacy>),
    SetPrivacy(Item, Who, Reply<()>),
    /// The default disappearing-message timer in seconds; 0 is off.
    SetTimer(u32, Reply<()>),
    Unblock(String, Reply<()>),
    /// Drop every downloaded file. Messages stay.
    ClearMedia(Reply<()>),
    /// Drop the downloaded files of these messages, which stay.
    DropFiles(Vec<i64>, Reply<()>),
    /// How many MiB of downloaded media to keep from now on.
    CacheLimit(u32, Reply<()>),
    /// Note in the chat that this contact's security code changed: their
    /// number, and linked id.
    SecurityChanged(String, Option<String>),
}

/// A privacy setting wasabi can read and change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Item {
    LastSeen,
    Online,
    Photo,
    About,
    Groups,
    ReadReceipts,
    Calls,
    /// "Block unknown account messages", WhatsApp's defense mode.
    BlockUnknown,
}

impl Item {
    pub const ALL: [Item; 8] = [
        Item::LastSeen,
        Item::Online,
        Item::Photo,
        Item::About,
        Item::Groups,
        Item::ReadReceipts,
        Item::Calls,
        Item::BlockUnknown,
    ];

    /// What can be chosen, as WhatsApp offers it.
    pub fn choices(self) -> &'static [Who] {
        use Who::*;
        match self {
            Item::LastSeen | Item::Photo | Item::About => &[Everyone, Contacts, Except, Nobody],
            Item::Online => &[Everyone, SameAsLastSeen],
            Item::Groups => &[Everyone, Contacts, Except],
            Item::ReadReceipts => &[Everyone, Nobody],
            Item::Calls => &[Everyone, Known, Contacts],
            Item::BlockUnknown => &[On, Off],
        }
    }

    fn category(self) -> PrivacyCategory {
        match self {
            Item::LastSeen => PrivacyCategory::Last,
            Item::Online => PrivacyCategory::Online,
            Item::Photo => PrivacyCategory::Profile,
            // WhatsApp calls the About text "status" here.
            Item::About => PrivacyCategory::Status,
            Item::Groups => PrivacyCategory::GroupAdd,
            Item::ReadReceipts => PrivacyCategory::ReadReceipts,
            Item::Calls => PrivacyCategory::CallAdd,
            Item::BlockUnknown => PrivacyCategory::DefenseMode,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    Everyone,
    Contacts,
    /// "My contacts except…": the list can't be read, so it can't be edited.
    Except,
    Nobody,
    SameAsLastSeen,
    /// Calls only: people WhatsApp counts as known to us.
    Known,
    /// The two ends of a switch.
    On,
    Off,
}

impl Who {
    fn value(self) -> PrivacyValue {
        match self {
            Who::Everyone => PrivacyValue::All,
            Who::Contacts => PrivacyValue::Contacts,
            Who::Except => PrivacyValue::ContactBlacklist,
            Who::Nobody => PrivacyValue::None,
            Who::SameAsLastSeen => PrivacyValue::MatchLastSeen,
            Who::Known => PrivacyValue::Known,
            Who::On => PrivacyValue::OnStandard,
            Who::Off => PrivacyValue::Off,
        }
    }

    /// None for an answer wasabi doesn't know, which is shown as unknown.
    fn read(value: &PrivacyValue) -> Option<Who> {
        Some(match value {
            PrivacyValue::All => Who::Everyone,
            PrivacyValue::Contacts => Who::Contacts,
            PrivacyValue::ContactBlacklist => Who::Except,
            PrivacyValue::None => Who::Nobody,
            PrivacyValue::MatchLastSeen => Who::SameAsLastSeen,
            PrivacyValue::Known => Who::Known,
            PrivacyValue::OnStandard => Who::On,
            PrivacyValue::Off => Who::Off,
            _ => return None,
        })
    }
}

/// What WhatsApp said when the Privacy page was opened.
#[derive(Clone, Debug, Default)]
pub struct Privacy {
    pub values: HashMap<Item, Who>,
    /// The default disappearing-message timer; None if it couldn't be read.
    pub timer: Option<u32>,
    /// Who Status posts go to, as set on the phone.
    pub status: Option<String>,
    /// None if the list couldn't be read.
    pub blocked: Option<Vec<Blocked>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocked {
    /// As WhatsApp lists it, which is what unblocking needs.
    pub jid: String,
    pub name: String,
}

fn values(settings: &[(PrivacyCategory, PrivacyValue)]) -> HashMap<Item, Who> {
    Item::ALL
        .into_iter()
        .filter_map(|item| {
            let (_, value) = settings.iter().find(|(c, _)| *c == item.category())?;
            Some((item, Who::read(value)?))
        })
        .collect()
}

/// What a request may touch in the running session.
pub(super) struct Session<'a> {
    pub store: &'a mut Store,
    pub media: &'a mut media::Loader,
    pub cache_cap: &'a mut i64,
    pub client: &'a Arc<Client>,
    pub online: bool,
    pub ui: &'a UiSender<Update>,
    pub paths: &'a Paths,
    pub done: &'a UnboundedSender<Done>,
}

/// Run a network request in the background and answer it.
fn ask<T: Send + 'static>(
    online: bool,
    reply: Reply<T>,
    work: impl Future<Output = anyhow::Result<T>> + Send + 'static,
) {
    if !online {
        let _ = reply.send(Err(OFFLINE.into()));
        return;
    }
    tokio::spawn(async move {
        let result = work.await.map_err(|e| {
            log::warn!("account request failed: {e:#}");
            "WhatsApp didn't accept that. Try again.".to_owned()
        });
        let _ = reply.send(result);
    });
}

pub(super) fn handle(request: Request, session: Session<'_>) -> Result<()> {
    let online = session.online;
    let client = session.client.clone();
    match request {
        Request::About(reply) => ask(online, reply, about(client)),
        Request::SetName(name, reply) => ask(online, reply, async move {
            // A pending sync to other devices still changed the name.
            let _ = client.profile().set_push_name(&name).await?;
            Ok(())
        }),
        Request::SecurityChanged(user, lid) => {
            let now = chrono::Utc::now().timestamp();
            if session
                .store
                .write(|w| w.security_changed(&user, lid.as_deref(), now))?
            {
                let _ = session.ui.unbounded_send(Update::DataChanged);
            }
        }
        Request::RememberName(name) => {
            session.store.write(|w| w.set_meta("own_name", &name))?;
            let _ = session.ui.unbounded_send(Update::DataChanged);
        }
        Request::SetAbout(text, reply) => ask(online, reply, async move {
            client.profile().set_status_text(&text).await?;
            Ok(())
        }),
        Request::SetPhoto(photo, reply) => {
            let stored = session.paths.account.join("portraits");
            ask(online, reply, async move {
                match photo {
                    Some(jpeg) => client.profile().set_profile_picture(jpeg).await?,
                    None => client.profile().remove_profile_picture().await?,
                };
                // The stored copy is the old one now.
                if let Some(own) = client.pn() {
                    let own = jid(&own.to_non_ad());
                    for ext in ["jpg", "id", "none"] {
                        let _ = std::fs::remove_file(stored.join(format!("{own}.{ext}")));
                    }
                }
                Ok(())
            })
        }
        Request::Privacy(reply) => {
            // Read from our own store first: it stays on this thread.
            let status = status_audience(session.store, &client)
                .ok()
                .map(|a| a.describe());
            let names = session.store.blocked_names().unwrap_or_default();
            ask(online, reply, privacy(client, status, names))
        }
        Request::SetPrivacy(item, who, reply) => ask(online, reply, async move {
            client
                .set_privacy_setting(item.category(), who.value())
                .await?;
            Ok(())
        }),
        Request::SetTimer(secs, reply) => ask(online, reply, async move {
            client.set_default_disappearing_mode(secs).await?;
            Ok(())
        }),
        Request::Unblock(address, reply) => {
            let done = session.done.clone();
            ask(online, reply, async move {
                client.blocking().unblock(&address.parse::<Jid>()?).await?;
                // Their chat can be written in again.
                let _ = done.send(Done::Block(vec![address], false));
                Ok(())
            })
        }
        Request::ClearMedia(reply) => {
            let result = session.store.write(|w| w.trim_media(0));
            let _ = reply.send(cleaned(session.store, result));
        }
        Request::DropFiles(rows, reply) => {
            let result = session.store.write(|w| w.drop_files(&rows));
            let _ = reply.send(cleaned(session.store, result));
        }
        Request::CacheLimit(mib, reply) => {
            *session.cache_cap = i64::from(mib) * 1024 * 1024;
            let cap = *session.cache_cap;
            session.media.set_cap(cap);
            session.store.write(|w| w.trim_media(cap))?;
            let _ = reply.send(Ok(()));
        }
    }
    Ok(())
}

/// Files were removed, or couldn't be: what to say, once the disk has the
/// space back.
fn cleaned(store: &Store, result: anyhow::Result<()>) -> Result<(), String> {
    result.map_err(|e| {
        log::warn!("could not clear media: {e:#}");
        "Couldn't clear the media.".to_owned()
    })?;
    // The space is used again by itself if this fails, on a full disk say.
    if let Err(e) = store.give_back() {
        log::warn!("could not shrink the database: {e:#}");
    }
    Ok(())
}

async fn privacy(
    client: Arc<Client>,
    status: Option<String>,
    names: HashMap<String, String>,
) -> anyhow::Result<Privacy> {
    let settings: Vec<_> = client
        .fetch_privacy_settings()
        .await?
        .settings
        .into_iter()
        .map(|s| (s.category, s.value))
        .collect();
    let timer = own_usync(&client, UsyncProtocol::DisappearingMode)
        .await
        .ok()
        .and_then(|result| match result {
            UsyncProtocolResult::DisappearingMode(mode) => mode.value().map(|m| m.duration_seconds),
            _ => None,
        });
    let blocked = client.blocking().get_blocklist().await.ok().map(|list| {
        list.into_iter()
            .map(|entry| {
                let jid = jid(&entry.jid);
                let name = names
                    .get(&jid)
                    .cloned()
                    .unwrap_or_else(|| crate::store::display_jid(&jid));
                Blocked { jid, name }
            })
            .collect()
    });
    Ok(Privacy {
        values: values(&settings),
        timer,
        status,
        blocked,
    })
}

fn own_query(own: Jid, protocol: UsyncProtocol) -> anyhow::Result<UsyncQuery> {
    Ok(UsyncQuery::new(
        UsyncMode::Query,
        UsyncContext::Interactive,
        vec![protocol],
        vec![UsyncUser::from_jid(own)],
    )?)
}

/// One thing WhatsApp keeps about our own account.
async fn own_usync(
    client: &Client,
    protocol: UsyncProtocol,
) -> anyhow::Result<UsyncProtocolResult> {
    let own = client.pn().context("not linked")?.to_non_ad();
    let kind = protocol.kind();
    let response = client.query_usync(own_query(own, protocol)?).await?;
    let user = response.users.first().context("no answer about us")?;
    user.protocol(kind).cloned().context("no answer about us")
}

async fn about(client: Arc<Client>) -> anyhow::Result<String> {
    match own_usync(&client, UsyncProtocol::Status).await? {
        UsyncProtocolResult::Status(outcome) => {
            let status = outcome.value().context("About wasn't readable")?;
            Ok(status.status.as_deref().unwrap_or_default().to_owned())
        }
        _ => anyhow::bail!("an answer about something else"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_answers_map_to_choices() {
        use PrivacyCategory as C;
        use PrivacyValue as V;
        let read = values(&[
            (C::Last, V::ContactBlacklist),
            (C::Online, V::MatchLastSeen),
            (C::Status, V::Contacts),
            (C::ReadReceipts, V::None),
            (C::Profile, V::Other("something_new".into())),
            (C::CallAdd, V::Known),
            (C::DefenseMode, V::OnStandard),
        ]);
        assert_eq!(read[&Item::Calls], Who::Known);
        assert_eq!(read[&Item::BlockUnknown], Who::On);
        assert_eq!(read[&Item::LastSeen], Who::Except);
        assert_eq!(read[&Item::Online], Who::SameAsLastSeen);
        assert_eq!(read[&Item::About], Who::Contacts);
        assert_eq!(read[&Item::ReadReceipts], Who::Nobody);
        // Unknown and missing answers are never guessed.
        assert!(!read.contains_key(&Item::Photo));
        assert!(!read.contains_key(&Item::Groups));
    }

    #[test]
    fn every_offered_choice_is_one_whatsapp_accepts() {
        for item in Item::ALL {
            for who in item.choices() {
                assert!(
                    item.category().is_valid_value(&who.value()),
                    "{item:?} {who:?}"
                );
                assert_eq!(Who::read(&who.value()), Some(*who));
            }
        }
    }

    #[test]
    fn asking_about_ourselves_is_a_valid_query() {
        let own = Jid::pn("15555550100");
        for protocol in [UsyncProtocol::Status, UsyncProtocol::DisappearingMode] {
            assert!(own_query(own.clone(), protocol).is_ok());
        }
    }
}
