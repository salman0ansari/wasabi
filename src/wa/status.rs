//! Posting to Status, to the audience set in the phone's Status privacy.
//!
//! A post reaches real people, so anything that can't be followed exactly
//! is refused, never guessed: close friends, custom lists, or anyone on a
//! "My contacts except…" list who can't be matched to a contact.

use crate::media::StatusFile;
use wa::sync_action_value::StatusPrivacyAction;
use wa::sync_action_value::status_privacy_action::StatusDistributionMode as Mode;
use wacore::download::MediaType;
use whatsapp_rust::waproto::whatsapp as wa;

/// Who a post goes to.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Audience {
    pub rule: Rule,
    /// User jids, phone number or linked id.
    pub recipients: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) enum Rule {
    Contacts,
    /// Contacts, less this many.
    Except(usize),
    Only,
}

impl Audience {
    pub fn describe(&self) -> String {
        let n = self.recipients.len();
        let people = if n == 1 { "person" } else { "people" };
        match self.rule {
            Rule::Contacts => format!("Your contacts: {n} {people}"),
            Rule::Except(k) => format!("Your contacts except {k}: {n} {people}"),
            Rule::Only => format!("Only shared with {n} {people}"),
        }
    }

    pub fn privacy(&self) -> whatsapp_rust::StatusPrivacySetting {
        use whatsapp_rust::StatusPrivacySetting as S;
        match self.rule {
            Rule::Contacts => S::Contacts,
            Rule::Except(_) => S::DenyList,
            Rule::Only => S::AllowList,
        }
    }
}

/// Work out the audience. `book` is the address book by phone number;
/// `canonical` maps a jid to the identity it's stored under.
pub(super) fn audience(
    privacy: Option<&StatusPrivacyAction>,
    book: &[String],
    canonical: impl Fn(&str) -> String,
) -> Result<Audience, String> {
    const ON_PHONE: &str = "post this one from your phone";
    let privacy = privacy
        .ok_or_else(|| format!("wasabi doesn't know your Status privacy yet: {ON_PHONE}"))?;
    let mut modes: Vec<Option<Mode>> = privacy.modes.iter().map(|m| m.as_known()).collect();
    modes.extend(privacy.mode.as_ref().map(|m| m.as_known()));
    modes.dedup();
    let mode = match modes.as_slice() {
        [Some(m)] => *m,
        _ => {
            return Err(format!(
                "Your Status privacy isn't one wasabi can follow: {ON_PHONE}"
            ));
        }
    };
    let listed: Vec<&str> = privacy.user_jid.iter().map(String::as_str).collect();
    let audience = match mode {
        Mode::Contacts => Audience {
            rule: Rule::Contacts,
            recipients: book.to_vec(),
        },
        Mode::AllowList => Audience {
            rule: Rule::Only,
            recipients: listed.iter().map(|j| canonical(j)).collect(),
        },
        Mode::DenyList => {
            let mut excluded = Vec::new();
            for jid in &listed {
                let id = canonical(jid);
                // A linked id we can't tie to a phone number might be any
                // contact: sending could reach someone left out.
                if !id.ends_with("@s.whatsapp.net") {
                    return Err(format!(
                        "wasabi can't match everyone you excluded to a contact: {ON_PHONE}"
                    ));
                }
                excluded.push(id);
            }
            Audience {
                rule: Rule::Except(listed.len()),
                recipients: book
                    .iter()
                    .filter(|c| !excluded.contains(c))
                    .cloned()
                    .collect(),
            }
        }
        _ => {
            return Err(format!(
                "wasabi can't post to close friends or lists yet: {ON_PHONE}"
            ));
        }
    };
    if audience.recipients.is_empty() {
        return Err("Your Status privacy leaves no one to post to".into());
    }
    Ok(audience)
}

/// A text post on a coloured background, as the phone makes them.
pub(super) fn text_post(text: &str) -> wa::Message {
    use wa::message::extended_text_message::FontType;
    let mut post = wa::Message::default();
    post.extended_text_message = whatsapp_rust::waproto::protobuf::MessageField::some({
        let mut t = wa::message::ExtendedTextMessage::default();
        t.text = Some(text.to_owned());
        t.background_argb = Some(BACKGROUND);
        t.text_argb = Some(0xffff_ffff);
        t.font = Some(FontType::SYSTEM);
        t
    });
    post
}

/// A photo or video post, before its upload fills in where it is.
fn media_post(file: &StatusFile, caption: Option<String>) -> wa::Message {
    use whatsapp_rust::waproto::protobuf::MessageField;
    let mut post = wa::Message::default();
    let length = Some(file.bytes.len() as u64);
    if let Some(seconds) = file.seconds {
        let mut v = wa::message::VideoMessage::default();
        v.width = Some(file.width);
        v.height = Some(file.height);
        v.seconds = Some(seconds);
        v.jpeg_thumbnail = Some(file.thumbnail.clone());
        v.mimetype = Some("video/mp4".into());
        v.file_length = length;
        v.caption = caption;
        post.video_message = MessageField::some(v);
    } else {
        let mut p = wa::message::ImageMessage::default();
        p.width = Some(file.width);
        p.height = Some(file.height);
        p.jpeg_thumbnail = Some(file.thumbnail.clone());
        p.mimetype = Some("image/jpeg".into());
        p.file_length = length;
        p.caption = caption;
        post.image_message = MessageField::some(p);
    }
    post
}

/// Upload what is to be posted, and the message that posts it.
pub(super) async fn upload(
    client: &whatsapp_rust::Client,
    file: StatusFile,
    caption: Option<String>,
) -> anyhow::Result<wa::Message> {
    let mut post = media_post(&file, caption);
    let kind = if file.seconds.is_some() {
        MediaType::Video
    } else {
        MediaType::Image
    };
    let uploaded = tokio::time::timeout(
        std::time::Duration::from_secs(180),
        client.upload(file.bytes, kind, Default::default()),
    )
    .await??;
    super::upload::fill(&mut post, uploaded)?;
    Ok(post)
}

/// wasabi's green, opaque.
const BACKGROUND: u32 = 0xff1f_6f5c;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_post_says_what_its_file_is() {
        use crate::model::Kind;
        let mut file = StatusFile {
            bytes: vec![0; 7],
            width: 90,
            height: 160,
            thumbnail: vec![1],
            seconds: None,
        };
        let photo = media_post(&file, Some("Hello".into()));
        assert!(matches!(
            super::super::classify(&photo),
            super::super::Content::Show(Kind::Image, Some(c)) if c == "Hello"
        ));
        file.seconds = Some(12);
        let video = media_post(&file, None);
        let v = video.video_message.as_option().unwrap();
        assert_eq!(
            (v.seconds, v.width, v.file_length),
            (Some(12), Some(90), Some(7))
        );
        assert!(v.caption.is_none() && !video.image_message.is_set());
    }

    const A: &str = "111@s.whatsapp.net";
    const B: &str = "222@s.whatsapp.net";
    const B_LID: &str = "999@lid";
    const UNKNOWN_LID: &str = "555@lid";

    fn privacy(mode: Mode, listed: &[&str]) -> StatusPrivacyAction {
        let mut p = StatusPrivacyAction::default();
        p.mode = Some(mode.into());
        p.user_jid = listed.iter().map(|s| s.to_string()).collect();
        p
    }

    fn canonical(jid: &str) -> String {
        if jid == B_LID { B.into() } else { jid.into() }
    }

    fn book() -> Vec<String> {
        vec![A.into(), B.into()]
    }

    #[test]
    fn contacts_get_the_whole_address_book() {
        let a = audience(Some(&privacy(Mode::Contacts, &[])), &book(), canonical).unwrap();
        assert_eq!((a.rule, a.recipients), (Rule::Contacts, book()));
    }

    #[test]
    fn excluded_people_are_left_out_by_any_of_their_ids() {
        let a = audience(Some(&privacy(Mode::DenyList, &[B_LID])), &book(), canonical).unwrap();
        assert_eq!(a.recipients, [A]);
        assert_eq!(a.rule, Rule::Except(1));
    }

    #[test]
    fn an_exclusion_that_cant_be_matched_refuses_to_post() {
        let p = privacy(Mode::DenyList, &[UNKNOWN_LID]);
        assert!(audience(Some(&p), &book(), canonical).is_err());
    }

    #[test]
    fn only_share_with_goes_to_just_those_people() {
        let a = audience(
            Some(&privacy(Mode::AllowList, &[B_LID])),
            &book(),
            canonical,
        )
        .unwrap();
        assert_eq!((a.rule, a.recipients), (Rule::Only, vec![B.to_owned()]));
    }

    #[test]
    fn unknown_or_unsupported_privacy_refuses() {
        assert!(audience(None, &book(), canonical).is_err());
        let unset = StatusPrivacyAction::default();
        assert!(audience(Some(&unset), &book(), canonical).is_err());
        for mode in [Mode::CloseFriends, Mode::CustomList] {
            assert!(audience(Some(&privacy(mode, &[])), &book(), canonical).is_err());
        }
        assert!(audience(Some(&privacy(Mode::AllowList, &[])), &book(), canonical).is_err());
    }
}
