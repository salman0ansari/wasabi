//! wasabi: a fast WhatsApp desktop client.

mod input;
mod model;
mod paths;
mod settings;
mod store;
mod tray;
mod ui;
mod wa;

use gpui::{App, Bounds, WindowBounds, WindowOptions, prelude::*, px, size};

fn main() {
    env_logger::Builder::from_env(
        env_logger::Env::default()
            .default_filter_or("info,whatsapp_rust=warn,wacore=warn,zbus=warn,tracing=warn"),
    )
    .init();

    let paths = paths::Paths::new();
    let (ui_tx, ui_rx) = futures::channel::mpsc::unbounded();
    let commands = wa::start(paths.clone(), ui_tx);

    gpui_platform::application().run(move |cx: &mut App| {
        log::info!("app started, opening window");
        input::bind_keys(cx);
        let bounds = Bounds::centered(None, size(px(1100.), px(760.)), cx);
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("wasabi".into()),
                    ..Default::default()
                }),
                app_id: Some("wasabi".into()),
                ..Default::default()
            },
            move |_, cx| {
                log::info!("window created, building view");
                cx.new(|cx| ui::Wasabi::new(paths, commands, ui_rx, cx))
            },
        );
        cx.spawn(async move |_| match opening.await {
            Ok(_) => log::info!("window open"),
            Err(e) => log::error!("could not open the window: {e:#}"),
        })
        .detach();
        cx.activate(true);
    });
}
