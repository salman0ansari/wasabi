//! Windows toasts and macOS notifications. Both have buttons and report
//! clicks while wasabi runs; neither lets one be taken back, so a call's
//! stays until the system clears it, and its buttons then do nothing.
//!
//! Text is shown as it is: nothing here reads markup.

use super::{Opener, Ringing, Shown};
use crate::store::STATUS;

/// A notification with wasabi's name on it, asking for the new message sound
/// or for none.
fn notification(title: &str, body: &str, sound: bool) -> notify_rust::Notification {
    identify();
    let mut notification = notify_rust::Notification::new();
    notification.appname("wasabi").summary(title).body(body);
    #[cfg(windows)]
    notification.app_id(APP_ID);
    if sound {
        notification.sound_name(SOUND);
    }
    notification
}

#[cfg(windows)]
const SOUND: &str = "IM";
#[cfg(target_os = "macos")]
const SOUND: &str = "NSUserNotificationDefaultSoundName";

#[cfg(windows)]
const APP_ID: &str = "wasabi";

/// Windows shows a toast only for a program it knows by an id, and names it
/// after that. `reg` notes ours for this user; without it nothing is shown.
#[cfg(windows)]
fn identify() {
    use std::os::windows::process::CommandExt;
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        let system = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let reg = std::path::Path::new(&system).join(r"System32\reg.exe");
        let key = format!(r"HKCU\Software\Classes\AppUserModelId\{APP_ID}");
        let added = std::process::Command::new(reg)
            .args(["add", &key, "/v", "DisplayName", "/d", "wasabi", "/f"])
            .creation_flags(rune::process::CREATE_NO_WINDOW)
            .stdout(std::process::Stdio::null())
            .status();
        if !added.is_ok_and(|status| status.success()) {
            log::warn!("could not register for notifications");
        }
    });
}

/// macOS takes the sender from the app's bundle.
#[cfg(target_os = "macos")]
fn identify() {
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        let exe = std::env::current_exe().ok();
        // `Contents/MacOS/wasabi` beside `Contents/Info.plist`.
        let plist = exe
            .as_deref()
            .and_then(|exe| Some(exe.parent()?.parent()?.join("Info.plist")))
            .and_then(|path| std::fs::read_to_string(path).ok());
        let Some(id) = plist.as_deref().and_then(super::bundle_id) else {
            return;
        };
        if let Err(e) = notify_rust::set_application(id) {
            log::warn!("could not register for notifications: {e}");
        }
    });
}

/// Show one and call `act` with what was clicked: "default" for the
/// notification itself, or a button's name. Blocks until it is closed.
fn wait(notification: &notify_rust::Notification, act: impl FnOnce(&str)) {
    use notify_rust::NotificationResponse as R;
    // Not `wait_for_action`: on Windows it takes a click for a dismissal.
    let shown = notification.show().and_then(|handle| {
        handle.wait_for_response(|response: &R| match response {
            R::Default => act("default"),
            R::Action(button) => act(button),
            _ => {}
        })
    });
    if let Err(e) = shown {
        log::warn!("could not show a notification: {e}");
    }
}

/// Show an incoming call, with buttons to answer and decline it.
pub fn ring((title, body): (String, String), call: u64, opener: Opener) -> Ringing {
    let (keep, _) = futures::channel::oneshot::channel::<()>();
    let spawned = std::thread::Builder::new()
        .name("wasabi-ringing".into())
        .spawn(move || {
            // wasabi rings itself.
            let mut notification = notification(&title, &body, false);
            notification
                .timeout(notify_rust::Timeout::Never)
                .action("answer", "Answer")
                .action("decline", "Decline");
            wait(&notification, |action| {
                let event = match action {
                    "default" => crate::AppEvent::Open,
                    "answer" => crate::AppEvent::AnswerCall(call),
                    "decline" => crate::AppEvent::DeclineCall(call),
                    _ => return,
                };
                let _ = opener.unbounded_send(event);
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
            let mut notification = notification(&n.title, &n.body, sound);
            let status = n.open_chat.as_deref() == Some(STATUS);
            // One chat: a button to answer it, with the cursor in its box.
            if n.open_chat.is_some() && !status {
                notification.action("reply", "Reply");
            }
            wait(&notification, |action| {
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
