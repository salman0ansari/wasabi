//! The tray on Windows and macOS, through Rune.

use futures::channel::mpsc::UnboundedSender;
use rune::{Tray, TrayEvent, TrayIcon, TrayItem, TraySpec};

use crate::AppEvent;
use crate::ui::Wasabi;

/// Both systems have a tray. Should it fail to appear, [`attach`] says so.
pub fn start(_events: UnboundedSender<AppEvent>) -> bool {
    true
}

/// Show the icon once the window is up: macOS wants a running application.
pub fn attach(app: rune::App<Wasabi>, events: UnboundedSender<AppEvent>) -> rune::App<Wasabi> {
    // The icon goes when this is dropped, with the app.
    let mut shown: Option<Option<Tray>> = None;
    app.on_ready(move |_| {
        shown.get_or_insert_with(|| {
            show(events.clone())
                .inspect_err(|e| {
                    log::warn!("no tray available: {e}");
                    // Closing the window must then quit.
                    let _ = events.unbounded_send(AppEvent::NoTray);
                })
                .ok()
        });
    })
}

fn show(events: UnboundedSender<AppEvent>) -> anyhow::Result<Tray> {
    let pixels = crate::icon::rgba(32).ok_or_else(|| anyhow::anyhow!("no icon"))?;
    let item = |id: &str, label: &str| TrayItem::Action {
        id: id.into(),
        label: label.into(),
        enabled: true,
    };
    let spec = TraySpec::new(
        "wasabi",
        "wasabi",
        TrayIcon::rgba(32, 32, pixels.into_raw()),
    )
    .tooltip("wasabi")
    // As menu bar icons do on a Mac; on Windows a click opens wasabi.
    .menu_on_primary_click(cfg!(target_os = "macos"))
    .menu(vec![
        item("open", "Open wasabi"),
        TrayItem::Separator,
        item("quit", "Quit"),
    ]);
    let tray = Tray::new(spec, move |event| {
        let event = match event {
            TrayEvent::Activate { .. } => AppEvent::Open,
            TrayEvent::Menu(id) if id == "open" => AppEvent::Open,
            TrayEvent::Menu(id) if id == "quit" => AppEvent::Quit,
            _ => return,
        };
        let _ = events.unbounded_send(event);
    })?;
    Ok(tray)
}
