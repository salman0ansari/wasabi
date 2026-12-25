//! Desktop notifications for new messages and calls.

use futures::channel::mpsc::UnboundedSender;

use crate::settings::{Preview, Settings};
use crate::store::{About, Notice};

/// What clicking a notification asks the app to do.
pub type Opener = UnboundedSender<crate::AppEvent>;

/// More than this many at once (e.g. catching up after being offline)
/// become a single summary notification.
const BURST: usize = 3;

/// One notification as shown: title, body, and the chat a click opens.
#[derive(Debug, PartialEq, Eq)]
pub struct Shown {
    pub title: String,
    pub body: String,
    pub open_chat: Option<String>,
}

/// Drop what the settings say not to notify about, and what is about the
/// chats or page in `open`, which the user is looking at.
pub fn wanted(notices: &mut Vec<Notice>, settings: &Settings, open: &[&str]) {
    notices.retain(|n| {
        settings.notifications
            && (settings.notify_groups || !n.chat_jid.ends_with("@g.us"))
            && match n.about {
                About::Message => true,
                About::Reaction(_) => settings.notify_reactions,
                About::Status => settings.notify_status,
            }
            && !open.contains(&n.chat_jid.as_str())
    });
}

/// Turn what is new into the notifications to show, following the preview
/// setting. Each sort is summed up on its own.
pub fn compose(notices: &[Notice], preview: Preview) -> Vec<Shown> {
    let mut shown = Vec::new();
    for (sort, many) in [
        (&About::Message, "messages"),
        (&About::Reaction(String::new()), "reactions"),
        (&About::Status, "status updates"),
    ] {
        let of_sort: Vec<&Notice> = notices
            .iter()
            .filter(|n| std::mem::discriminant(&n.about) == std::mem::discriminant(sort))
            .collect();
        if of_sort.len() > BURST {
            shown.push(summary(&of_sort, many, preview));
        } else {
            shown.extend(of_sort.into_iter().map(|n| one(n, preview)));
        }
    }
    shown
}

fn summary(notices: &[&Notice], many: &str, preview: Preview) -> Shown {
    let mut chats: Vec<&str> = notices.iter().map(|n| n.chat_jid.as_str()).collect();
    chats.sort_unstable();
    chats.dedup();
    let count = notices.len();
    let body = if notices[0].about == About::Status {
        format!("{count} new {many}")
    } else if chats.len() == 1 && preview != Preview::Hidden {
        format!("{count} new {many} in {}", notices[0].chat_name)
    } else {
        format!("{count} new {many} in {} chats", chats.len())
    };
    Shown {
        title: "wasabi".into(),
        body,
        open_chat: (chats.len() == 1).then(|| chats[0].to_owned()),
    }
}

fn one(n: &Notice, preview: Preview) -> Shown {
    let sender = n.sender_name.as_deref();
    let (full, bare) = match &n.about {
        About::Message => (
            match sender {
                Some(sender) => format!("{sender}: {}", n.text),
                None => n.text.clone(),
            },
            "New message",
        ),
        About::Reaction(emoji) => (
            format!(
                "{} reacted {emoji} to: {}",
                sender.unwrap_or(&n.chat_name),
                n.text
            ),
            "New reaction",
        ),
        About::Status => (format!("New status: {}", n.text), "New status"),
    };
    let (title, body) = match preview {
        Preview::Full => (n.chat_name.clone(), full),
        Preview::SenderOnly => (n.chat_name.clone(), bare.into()),
        Preview::Hidden => ("wasabi".into(), bare.into()),
    };
    Shown {
        title,
        body,
        open_chat: Some(n.chat_jid.clone()),
    }
}

/// What "Send test notification" shows.
pub fn test() -> Shown {
    Shown {
        title: "wasabi".into(),
        body: "This is a test notification".into(),
        open_chat: None,
    }
}

/// A notification about a call from `name`, as the preview setting has it.
/// `what` is "Incoming voice call", "Missed video call" and so on.
pub fn call(name: &str, what: &str, preview: Preview) -> (String, String) {
    match preview {
        Preview::Hidden => ("wasabi".into(), what.into()),
        _ => (name.into(), format!("{what} from {name}")),
    }
}

/// The notification of a call ringing now. Dropping it takes it away where
/// the system can.
pub struct Ringing(#[allow(dead_code)] futures::channel::oneshot::Sender<()>);

/// The `CFBundleIdentifier` in an app's `Info.plist`.
#[cfg(any(target_os = "macos", test))]
fn bundle_id(plist: &str) -> Option<&str> {
    let after = plist.split_once("<key>CFBundleIdentifier</key>")?.1;
    let value = after.trim_start().strip_prefix("<string>")?;
    Some(value.split_once("</string>")?.0.trim())
}

// How each system is asked: freedesktop on Linux has hints and can take a
// notification back; Windows and macOS have neither.
#[cfg_attr(target_os = "linux", path = "notify/linux.rs")]
#[cfg_attr(not(target_os = "linux"), path = "notify/native.rs")]
mod system;

pub use system::{ring, show};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::STATUS;

    fn notice(chat: &str, sender: Option<&str>, text: &str) -> Notice {
        Notice {
            about: About::Message,
            chat_jid: chat.into(),
            chat_name: format!("Chat {chat}"),
            sender_name: sender.map(Into::into),
            text: text.into(),
        }
    }

    #[test]
    fn switched_off_notifications_are_dropped() {
        let both = || vec![notice("1@g.us", None, "x"), notice("2@lid", None, "y")];
        let mut settings = Settings {
            notify_groups: false,
            ..Default::default()
        };
        let mut n = both();
        wanted(&mut n, &settings, &[]);
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].chat_jid, "2@lid");
        settings.notify_groups = true;
        let mut n = both();
        wanted(&mut n, &settings, &["2@lid"]);
        assert_eq!(n.len(), 1, "the open chat stays quiet");
        assert_eq!(n[0].chat_jid, "1@g.us");
        settings.notifications = false;
        let mut n = both();
        wanted(&mut n, &settings, &[]);
        assert!(n.is_empty());
    }

    #[test]
    fn reactions_and_status_are_asked_for() {
        let all = || {
            let mut reaction = notice("1@g.us", Some("Asha"), "see you");
            reaction.about = About::Reaction("😂".into());
            let mut status = notice(STATUS, None, "Photo");
            status.about = About::Status;
            vec![reaction, status]
        };
        let mut settings = Settings::default();
        let mut n = all();
        wanted(&mut n, &settings, &[]);
        assert!(n.is_empty(), "both are off to begin with");
        settings.notify_reactions = true;
        settings.notify_status = true;
        let mut n = all();
        wanted(&mut n, &settings, &[]);
        assert_eq!(n.len(), 2);
        // Reactions follow the group switch.
        settings.notify_groups = false;
        let mut n = all();
        wanted(&mut n, &settings, &[]);
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].about, About::Status);

        let shown = compose(&all(), Preview::Full);
        assert_eq!(shown[0].body, "Asha reacted 😂 to: see you");
        assert_eq!(shown[1].body, "New status: Photo");
        assert_eq!(shown[1].open_chat.as_deref(), Some(STATUS));
        let shown = compose(&all(), Preview::SenderOnly);
        assert_eq!(shown[0].body, "New reaction");
        assert_eq!(shown[1].body, "New status");
        for shown in compose(&all(), Preview::Hidden) {
            assert_eq!(shown.title, "wasabi");
            assert!(!shown.body.contains("see you") && !shown.body.contains("Asha"));
        }
    }

    #[test]
    fn the_bundle_names_itself() {
        let plist =
            "<dict>\n\t<key>CFBundleIdentifier</key>\n\t<string>in.example.app</string>\n</dict>";
        assert_eq!(bundle_id(plist), Some("in.example.app"));
        assert_eq!(bundle_id("<dict></dict>"), None);
    }

    #[test]
    fn previews_follow_the_setting() {
        let n = [notice("g", Some("Asha"), "hi")];
        assert_eq!(compose(&n, Preview::Full)[0].body, "Asha: hi");
        assert_eq!(compose(&n, Preview::Full)[0].title, "Chat g");
        assert_eq!(compose(&n, Preview::SenderOnly)[0].body, "New message");
        let hidden = &compose(&n, Preview::Hidden)[0];
        assert_eq!(
            (hidden.title.as_str(), hidden.body.as_str()),
            ("wasabi", "New message")
        );
        assert_eq!(hidden.open_chat.as_deref(), Some("g"));
    }

    #[test]
    fn bursts_become_one_summary() {
        let many: Vec<Notice> = (0..5)
            .map(|i| notice(if i < 3 { "a" } else { "b" }, None, "x"))
            .collect();
        let shown = compose(&many, Preview::Full);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].body, "5 new messages in 2 chats");
        assert_eq!(shown[0].open_chat, None);

        let one_chat: Vec<Notice> = (0..4).map(|_| notice("a", None, "x")).collect();
        assert_eq!(
            compose(&one_chat, Preview::Full)[0].body,
            "4 new messages in Chat a"
        );
        assert_eq!(
            compose(&one_chat, Preview::Hidden)[0].body,
            "4 new messages in 1 chats"
        );
    }

    #[test]
    fn a_hidden_preview_does_not_say_who_calls() {
        assert_eq!(
            call("Asha", "Incoming voice call", Preview::Full),
            ("Asha".into(), "Incoming voice call from Asha".into())
        );
        assert_eq!(
            call("Asha", "Incoming voice call", Preview::Hidden),
            ("wasabi".into(), "Incoming voice call".into())
        );
    }
}
