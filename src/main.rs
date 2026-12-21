//! wasabi: a fast WhatsApp desktop client.

mod format;
mod icon;
mod input;
mod instance;
mod keymap;
mod media;
mod model;
mod notify;
mod paths;
mod playback;
mod plugins;
mod registry;
mod settings;
mod store;
mod stretch;
mod tray;
mod ui;
mod voice;
mod wa;
mod watch;

use futures::StreamExt;
use gpui::{App, Entity, Global, QuitMode, WindowOptions, prelude::*, px, size};

/// Requests from outside the window: the tray icon and notification clicks.
#[derive(Debug, Clone)]
pub enum AppEvent {
    Open,
    OpenChat(String),
    /// Open a chat with the cursor in its message box.
    ReplyTo(String),
    Quit,
}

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
    // Before anything connects: two sessions on one account cut each other off.
    let claimed = paths
        .create_private()
        .and_then(|()| instance::claim(&paths.root));
    let guard = match claimed {
        Ok(instance::Claim::First(guard)) => guard,
        Ok(instance::Claim::Running) => {
            log::info!("already running, showing its window");
            return;
        }
        Err(e) => {
            log::error!("could not start: {e:#}");
            std::process::exit(1);
        }
    };
    let settings = settings::Settings::load();
    let (ui_tx, ui_rx) = futures::channel::mpsc::unbounded();
    let commands = wa::start(paths.clone(), ui_tx.clone(), settings.media_cache_mib);
    plugins::start(ui_tx, commands.clone(), paths.app_db.clone());
    let (app_tx, mut app_rx) = futures::channel::mpsc::unbounded();
    let opener = app_tx.clone();
    guard.on_open(move || {
        let _ = opener.unbounded_send(AppEvent::Open);
    });
    let has_tray = tray::start(app_tx.clone());
    log::info!("tray {}", if has_tray { "shown" } else { "not available" });

    gpui_platform::application()
        .with_assets(ui::Icons)
        // Quitting is always decided here: on close (per the setting) or from the tray.
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut App| {
            log::info!("app started, opening window");
            // Linux selects the closest face by weight. Bundle a 600 instance
            // of Inter Variable too, for renderers that only use the default axis.
            if let Err(e) = cx.text_system().add_fonts(vec![
                std::borrow::Cow::Borrowed(include_bytes!("../assets/InterVariable.ttf")),
                std::borrow::Cow::Borrowed(include_bytes!("../assets/Inter-SemiBold.ttf")),
            ]) {
                log::warn!("Could not load Inter: {e}");
            }
            input::bind_keys(cx);
            ui::bind_keys(cx);
            let view = cx
                .new(|cx| ui::Wasabi::new(paths, commands, ui_rx, settings, has_tray, app_tx, cx));
            cx.set_global(Main { view });
            open_window(cx);

            cx.spawn(async move |cx| {
                while let Some(event) = app_rx.next().await {
                    cx.update(|cx| match event {
                        AppEvent::Open => open_window(cx),
                        AppEvent::OpenChat(chat) => {
                            open_window(cx);
                            let view = cx.global::<Main>().view.clone();
                            view.update(cx, |view, cx| view.open_chat(chat, cx));
                        }
                        AppEvent::ReplyTo(chat) => {
                            open_window(cx);
                            let view = cx.global::<Main>().view.clone();
                            view.update(cx, |view, cx| view.reply_to_chat(chat, cx));
                        }
                        AppEvent::Quit => cx.quit(),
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
    let bounds = view.read(cx).placement.bounds(cx);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(bounds),
            window_decorations: Some(gpui::WindowDecorations::Client),
            window_background: gpui::WindowBackgroundAppearance::Transparent,
            window_min_size: Some(size(px(760.), px(560.))),
            app_owns_titlebar_drag: true,
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("wasabi".into()),
                ..Default::default()
            }),
            app_id: Some("wasabi".into()),
            icon: icon::rgba(64).map(std::sync::Arc::new),
            ..Default::default()
        },
        move |window, cx| {
            let closing_view = view.clone();
            view.update(cx, |_, cx| {
                cx.observe_window_bounds(window, |this, w, cx| {
                    this.placement.capture(w);
                    this.save_placement(cx);
                })
                .detach();
                cx.observe_window_activation(window, |this, w, _| {
                    this.set_looking(w.is_window_active())
                })
                .detach();
            });
            window.on_window_should_close(cx, move |window, cx| {
                closing_view.update(cx, |view, cx| view.closed(window, cx));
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
