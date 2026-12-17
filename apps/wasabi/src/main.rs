//! Offline native startup. No credentials, SDK or media adapters are wired.

use std::process::ExitCode;

#[cfg(target_os = "linux")]
mod native {
    use std::{cell::Cell, ffi::OsStr, process::ExitCode, rc::Rc};

    use gpui::{
        App, Bounds, GraphicalEnvironment, KeyBinding, QuitMode, TitlebarOptions, WindowBounds,
        WindowOptions, WindowingModes, WindowingRequest, actions, prelude::*, px, size,
    };
    use wasabi_application::desktop::DesktopSnapshot;
    use wasabi_desktop::WorkspaceView;

    actions!(wasabi, [QuitWasabi]);

    #[derive(Clone, Copy)]
    enum Startup {
        Pending,
        FailedDisplay,
        FailedWindow,
        Opened,
    }

    pub fn run() -> ExitCode {
        let result = Rc::new(Cell::new(Startup::Pending));
        let launched = result.clone();
        // Switch using GPUI's fallible display request rather than connecting
        // in its initial run, which can panic on an unavailable display.
        gpui_platform::linux(
            WindowingModes::HEADLESS | WindowingModes::WAYLAND | WindowingModes::X11,
        )
        .with_windowing(WindowingRequest::Headless)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |app: &mut App| {
            app.bind_keys([KeyBinding::new("ctrl-q", QuitWasabi, None)]);
            app.on_action(|_: &QuitWasabi, app| app.quit());

            let mut environment = GraphicalEnvironment::detect();
            // The Foundation opens only a local desktop. In particular,
            // an inherited remote X11 DISPLAY must not make a TCP connection.
            environment.x11_display = environment
                .x11_display
                .filter(|name| local_x11_display(name));
            let attach = app.request_windowing(WindowingRequest::Windowed(environment));
            app.spawn(async move |app| {
                if attach.await.is_err() {
                    launched.set(Startup::FailedDisplay);
                    app.update(|app| app.quit());
                    return;
                }
                let window = app.update(|app| {
                    let bounds = Bounds::centered(None, size(px(920.0), px(640.0)), app);
                    app.open_window(
                        WindowOptions {
                            titlebar: Some(TitlebarOptions {
                                title: Some("Wasabi".into()),
                                ..Default::default()
                            }),
                            window_bounds: Some(WindowBounds::Windowed(bounds)),
                            window_min_size: Some(size(px(400.0), px(330.0))),
                            ..Default::default()
                        },
                        |_, cx| cx.new(|_| WorkspaceView::new(DesktopSnapshot::unlinked())),
                    )
                });
                if window.await.is_err() {
                    launched.set(Startup::FailedWindow);
                    app.update(|app| app.quit());
                } else {
                    launched.set(Startup::Opened);
                    app.update(|app| app.activate(true));
                }
            })
            .detach();
        });
        match result.get() {
            Startup::Opened => ExitCode::SUCCESS,
            Startup::FailedDisplay => {
                eprintln!(
                    "Wasabi couldn’t connect to a display. Start it from an active local Wayland or X11 desktop session."
                );
                ExitCode::FAILURE
            }
            Startup::FailedWindow => {
                eprintln!(
                    "Wasabi couldn’t open its window. Check that your graphics driver is working in this desktop session."
                );
                ExitCode::FAILURE
            }
            Startup::Pending => {
                eprintln!("Wasabi stopped before opening its window.");
                ExitCode::FAILURE
            }
        }
    }

    fn local_x11_display(name: &OsStr) -> bool {
        let Some(local) = name.to_str().and_then(|name| name.strip_prefix(':')) else {
            return false;
        };
        let digits =
            |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
        let (display, screen) = local
            .split_once('.')
            .map_or((local, None), |(display, screen)| (display, Some(screen)));
        digits(display) && screen.is_none_or(digits)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn x11_startup_accepts_local_unix_names_only() {
            for local in [":0", ":1.0", ":99.12"] {
                assert!(local_x11_display(OsStr::new(local)));
            }
            for remote in [
                "",
                ":",
                ":1.",
                ":1.0.0",
                "localhost:10.0",
                "tcp/host:0",
                "unix/host:0",
            ] {
                assert!(!local_x11_display(OsStr::new(remote)));
            }
        }
    }
}

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    {
        native::run()
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("This Wasabi desktop build targets Linux.");
        ExitCode::FAILURE
    }
}
