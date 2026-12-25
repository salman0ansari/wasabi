//! Freedesktop notifications.

use super::{Opener, Ringing, Shown};
use crate::store::STATUS;

/// Ask the desktop for its new message sound, or for silence.
fn sound_hint(sound: bool) -> notify_rust::Hint {
    if sound {
        notify_rust::Hint::SoundName("message-new-instant".into())
    } else {
        notify_rust::Hint::SuppressSound(true)
    }
}

/// Show an incoming call, with buttons to answer and decline it.
pub fn ring((title, body): (String, String), call: u64, opener: Opener) -> Ringing {
    let (keep, gone) = futures::channel::oneshot::channel::<()>();
    let spawned = std::thread::Builder::new()
        .name("wasabi-ringing".into())
        .spawn(move || {
            let shown = notify_rust::Notification::new()
                .appname("wasabi")
                .summary(&title)
                .body(&escape(&body))
                .hint(notify_rust::Hint::Category("call.incoming".into()))
                .hint(notify_rust::Hint::DesktopEntry("wasabi".into()))
                // Stays up until it stops ringing; wasabi rings itself.
                .hint(notify_rust::Hint::SuppressSound(true))
                .urgency(notify_rust::Urgency::Critical)
                .timeout(notify_rust::Timeout::Never)
                .action("answer", "Answer")
                .action("decline", "Decline")
                .action("default", "Open")
                .show();
            let handle = match shown {
                Ok(h) => h,
                Err(e) => {
                    log::warn!("could not show a call notification: {e}");
                    return;
                }
            };
            futures::executor::block_on(async {
                let answered = handle.wait_for_action_async(|response| {
                    use notify_rust::NotificationResponse as R;
                    let event = match response {
                        R::Default => crate::AppEvent::Open,
                        R::Action(a) if a == "answer" => crate::AppEvent::AnswerCall(call),
                        R::Action(a) if a == "decline" => crate::AppEvent::DeclineCall(call),
                        _ => return,
                    };
                    let _ = opener.unbounded_send(event);
                });
                let answered = std::pin::pin!(answered);
                if let futures::future::Either::Right(_) =
                    futures::future::select(answered, gone).await
                {
                    handle.close_async().await;
                }
            });
        });
    if let Err(e) = spawned {
        log::warn!("could not start a notification thread: {e}");
    }
    Ringing(keep)
}

/// Show a notification. A click opens its chat (or just the window).
pub fn show(n: Shown, sound: bool, opener: Opener) {
    // Waiting for a click blocks, so each notification gets a short-lived
    // thread that ends when the notification is closed or times out.
    let spawned = std::thread::Builder::new()
        .name("wasabi-notify".into())
        .spawn(move || {
            let mut notification = notify_rust::Notification::new();
            notification
                .appname("wasabi")
                .summary(&n.title)
                .body(&escape(&n.body))
                .hint(notify_rust::Hint::Category("im.received".into()))
                .hint(notify_rust::Hint::DesktopEntry("wasabi".into()))
                .hint(sound_hint(sound))
                .action("default", "Open");
            let status = n.open_chat.as_deref() == Some(STATUS);
            // One chat: a button to answer it, with the cursor in its box.
            if n.open_chat.is_some() && !status {
                notification.action("reply", "Reply");
            }
            let handle = match notification.show() {
                Ok(h) => h,
                Err(e) => {
                    log::warn!("could not show a notification: {e}");
                    return;
                }
            };
            handle.wait_for_action(|action| {
                let event = match (action, n.open_chat) {
                    ("default", _) if status => crate::AppEvent::Updates,
                    ("default", Some(chat)) => crate::AppEvent::OpenChat(chat),
                    ("default", None) => crate::AppEvent::Open,
                    ("reply", Some(chat)) => crate::AppEvent::ReplyTo(chat),
                    _ => return,
                };
                let _ = opener.unbounded_send(event);
            });
        });
    if let Err(e) = spawned {
        log::warn!("could not start a notification thread: {e}");
    }
}

/// Notification bodies may be read as markup: show message text literally.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_is_asked_for_or_held_back() {
        assert_eq!(
            sound_hint(true),
            notify_rust::Hint::SoundName("message-new-instant".into())
        );
        assert_eq!(sound_hint(false), notify_rust::Hint::SuppressSound(true));
    }

    #[test]
    fn markup_is_shown_literally() {
        assert_eq!(escape("<b>1 & 2</b>"), "&lt;b&gt;1 &amp; 2&lt;/b&gt;");
    }
}
