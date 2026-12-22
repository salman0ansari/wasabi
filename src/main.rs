//! wasabi: a fast WhatsApp desktop client.

mod calls;
mod ffmpeg;
mod format;
mod icon;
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
mod video;
mod voice;
mod wa;
mod watch;

use futures::StreamExt;

/// Requests from outside the window: the tray icon and notification clicks.
#[derive(Debug, Clone)]
pub enum AppEvent {
    Open,
    OpenChat(String),
    /// Open a chat with the cursor in its message box.
    ReplyTo(String),
    /// Answer or decline the call ringing, by wasabi's number for it.
    AnswerCall(u64),
    DeclineCall(u64),
    /// Open the Updates page.
    Updates,
    Quit,
}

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
    let quitting = commands.clone();
    let has_tray = tray::start(app_tx.clone());
    log::info!("tray {}", if has_tray { "shown" } else { "not available" });

    // The state lives as long as the app, not the window: closing the window
    // to the tray keeps chats, scroll positions and drafts.
    let handle = std::rc::Rc::new(std::cell::OnceCell::new());
    let slot = handle.clone();
    let placement = ui::frame::Placement::load();
    let spec = rune::AppSpec {
        min_size: Some((760., 560.)),
        fonts: &[
            include_bytes!("../assets/InterVariable.ttf"),
            include_bytes!("../assets/Inter-SemiBold.ttf"),
        ],
        // Roboto where it's installed, as WhatsApp has it; else the bundled
        // Inter, by the name in its file.
        families: ("Roboto, Inter Variable", "ui-monospace"),
        poll: Some(ui::Wasabi::poll),
        ..rune::AppSpec::without_init("wasabi", placement.size(), |s: &ui::Wasabi, cx| s.view(cx))
    };
    let init = move || {
        let app: &rune::AppHandle<ui::Wasabi> = slot.get().expect("set before the app runs");
        ui::Wasabi::new(
            app.clone(),
            paths,
            commands,
            ui_rx,
            settings,
            has_tray,
            app_tx,
        )
    };
    // Rune loads its layer effects once something asks for them. Fading dialogs
    // need them without asking, which stops debug builds.
    drop(rune::el().transition(rune::Transition::scale(0.99)));
    let mut app = rune::App::new_with(spec, init)
        .app_id("wasabi")
        // The view draws its own frame, title area and window buttons.
        .window_options({
            let mut options = rune::WindowOptions::default();
            // Opaque, so Rune can draw the first frame without waiting for
            // the graphics card. A transparent window stays blank until then.
            options.borderless = true;
            options.min_size = Some((760., 560.));
            options
        })
        // Quitting is always decided here: on close (per the setting) or from the tray.
        .keep_running()
        // In the tray, hold no graphics memory.
        .release_gpu_when_closed()
        .on_key_capture(ui::Wasabi::key)
        .on_focus(ui::Wasabi::set_looking)
        .on_placement(ui::Wasabi::moved)
        .on_close(ui::Wasabi::closed);
    if let Some(saved) = placement.saved() {
        app = app.window_placement(saved);
    }
    let window = app.handle();
    let _ = handle.set(window.clone());
    std::thread::spawn(move || {
        futures::executor::block_on(async move {
            while let Some(event) = app_rx.next().await {
                match event {
                    AppEvent::Open => window.open(),
                    AppEvent::OpenChat(chat) => {
                        window.open();
                        window.update(move |s, tx| s.open_chat(chat, tx));
                    }
                    AppEvent::ReplyTo(chat) => {
                        window.open();
                        window.update(move |s, tx| s.reply_to_chat(chat, tx));
                    }
                    AppEvent::AnswerCall(call) => {
                        window.open();
                        window.update(move |s, tx| s.answer_call(call, false, tx));
                    }
                    // Declining needs no window.
                    AppEvent::DeclineCall(call) => {
                        window.update(move |s, _| s.decline_call(call));
                    }
                    AppEvent::Updates => {
                        window.open();
                        window.update(|s, tx| s.show_updates(tx));
                    }
                    AppEvent::Quit => window.quit(),
                }
            }
        })
    });
    if let Err(e) = rune::set_app_icon(include_bytes!("../assets/icon.png").to_vec()) {
        log::warn!("no window icon: {e}");
    }
    log::info!("app started, opening window");
    app.run();
    // A call under way is hung up properly before the process goes.
    let (done, ended) = std::sync::mpsc::channel();
    let hang_up = wa::Command::Call(wa::CallCommand::ShutDown(done));
    if quitting.send(hang_up).is_ok() {
        let _ = ended.recv_timeout(std::time::Duration::from_millis(1500));
    }
}
