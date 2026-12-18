//! wasabi: a fast WhatsApp desktop client.

mod input;
mod model;
mod paths;
mod settings;
mod store;
mod tray;
mod ui;
mod wa;

use futures::StreamExt;
use gpui::{
    App, Bounds, Entity, Global, QuitMode, WindowBounds, WindowOptions, prelude::*, px, size,
};

use crate::tray::TrayEvent;

/// The main view lives as long as the app, not the window: closing the
/// window to the tray keeps chats, scroll positions and drafts.
struct Main {
    view: Entity<ui::Wasabi>,
}

impl Global for Main {}

fn main() {
    env_logger::Builder::from_env(
        env_logger::Env::default()
            .default_filter_or("info,whatsapp_rust=warn,wacore=warn,zbus=warn,tracing=warn"),
    )
    .init();

    let paths = paths::Paths::new();
    let settings = settings::Settings::load();
    let (ui_tx, ui_rx) = futures::channel::mpsc::unbounded();
    let commands = wa::start(paths.clone(), ui_tx);
    let (tray_tx, mut tray_rx) = futures::channel::mpsc::unbounded();
    let has_tray = tray::start(tray_tx);
    log::info!("tray {}", if has_tray { "shown" } else { "not available" });

    gpui_platform::application()
        // Quitting is always decided here: on close (per the setting) or from the tray.
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut App| {
            log::info!("app started, opening window");
            input::bind_keys(cx);
            let view = cx.new(|cx| ui::Wasabi::new(paths, commands, ui_rx, settings, has_tray, cx));
            cx.set_global(Main { view });
            open_window(cx);

            cx.spawn(async move |cx| {
                while let Some(event) = tray_rx.next().await {
                    cx.update(|cx| match event {
                        TrayEvent::Open => open_window(cx),
                        TrayEvent::Quit => cx.quit(),
                    });
                }
            })
            .detach();
        });
}

/// Show the main window, opening it if it was closed to the tray.
fn open_window(cx: &mut App) {
    if let Some(window) = cx.windows().first() {
        let _ = window.update(cx, |_, window, _| window.activate_window());
        return;
    }
    let view = cx.global::<Main>().view.clone();
    let bounds = Bounds::centered(None, size(px(1100.), px(760.)), cx);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("wasabi".into()),
                ..Default::default()
            }),
            app_id: Some("wasabi".into()),
            ..Default::default()
        },
        move |window, cx| {
            let closing_view = view.clone();
            window.on_window_should_close(cx, move |_, cx| {
                if !closing_view.read(cx).keeps_running_when_closed() {
                    cx.quit();
                }
                true
            });
            view
        },
    );
    cx.spawn(async move |_| match opened.await {
        Ok(_) => log::info!("window open"),
        Err(e) => log::error!("could not open the window: {e:#}"),
    })
    .detach();
    cx.activate(true);
}
