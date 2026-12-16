//! Native Studio. Preview modes are local and have no linked account.
#![forbid(unsafe_code)]

mod activity_time;
mod command_palette;
mod composer;
mod durable_text;
#[cfg(target_os = "linux")]
mod fenced_client;
mod inbox;
#[cfg(target_os = "linux")]
mod link_consent;
#[cfg(target_os = "linux")]
mod link_workspace;
mod linked_format;
mod local_store;
mod model;
#[cfg(target_os = "linux")]
mod offline_profile;
mod shell;
mod timeline;
#[cfg(target_os = "linux")]
mod whatsapp_link;

use eframe::egui;
use std::{ffi::OsString, path::PathBuf};

enum Run {
    Primary,
    Local,
    Durable(PathBuf),
    Workspace(PathBuf),
    FencedPreview,
    FencedCheck,
    ClosedInboundCheck,
    ClosedOutboundCheck,
    Help,
}

const USAGE: &str = "Usage: wasabi-studio [--local-preview | --offline-workspace ABSOLUTE_DIRECTORY | --durable-text-preview ABSOLUTE_DIRECTORY | --fenced-client-preview | --fenced-client-check]";

enum Launch {
    #[cfg(target_os = "linux")]
    Primary,
    Local,
    Open(Box<dyn eframe::App>),
}

fn arguments(mut args: impl Iterator<Item = OsString>) -> Result<Run, &'static str> {
    match (args.next(), args.next(), args.next()) {
        (None, None, None) => Ok(Run::Primary),
        (Some(flag), None, None) if flag == "--local-preview" => Ok(Run::Local),
        (Some(flag), None, None) if flag == "--help" || flag == "-h" => Ok(Run::Help),
        (Some(flag), Some(path), None) if flag == "--durable-text-preview" => {
            let path = PathBuf::from(path);
            if !path.is_absolute() {
                return Err("The durable text preview requires an absolute directory path.");
            }
            Ok(Run::Durable(path))
        }
        (Some(flag), Some(path), None) if flag == "--offline-workspace" => {
            let path = PathBuf::from(path);
            if !path.is_absolute() {
                return Err("The offline workspace requires an absolute directory path.");
            }
            Ok(Run::Workspace(path))
        }
        (Some(flag), None, None) if flag == "--fenced-client-preview" => Ok(Run::FencedPreview),
        (Some(flag), None, None) if flag == "--fenced-client-check" => Ok(Run::FencedCheck),
        (Some(flag), None, None) if flag == "--closed-inbound-check" => Ok(Run::ClosedInboundCheck),
        (Some(flag), None, None) if flag == "--closed-outbound-check" => {
            Ok(Run::ClosedOutboundCheck)
        }
        _ => Err(USAGE),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (studio, title, id) = match arguments(std::env::args_os().skip(1))? {
        #[cfg(target_os = "linux")]
        Run::Primary => (Launch::Primary, "Wasabi", "wasabi-studio"),
        #[cfg(not(target_os = "linux"))]
        Run::Primary => {
            return Err(
                "Wasabi Workspace requires Linux. Use --local-preview for sample conversations."
                    .into(),
            );
        }
        Run::Local => (
            Launch::Local,
            "wasabi · Local preview",
            "wasabi-studio-local-preview",
        ),
        Run::Durable(path) => (
            Launch::Open(Box::new(shell::Studio::open_durable(&path)?)),
            "wasabi · Offline SQLite preview",
            "wasabi-studio-durable-text",
        ),
        #[cfg(target_os = "linux")]
        Run::Workspace(path) => (
            Launch::Open(Box::new(shell::Studio::open_workspace(&path)?)),
            "wasabi · Offline workspace",
            "wasabi-studio-offline-workspace",
        ),
        #[cfg(not(target_os = "linux"))]
        Run::Workspace(_) => return Err("The offline workspace requires Linux.".into()),
        #[cfg(target_os = "linux")]
        Run::FencedPreview => (
            Launch::Open(Box::new(fenced_client::FencedStudio::open()?)),
            "wasabi · Fenced Client preview",
            "wasabi-studio-fenced-client",
        ),
        #[cfg(target_os = "linux")]
        Run::FencedCheck => return Ok(fenced_client::check()?),
        #[cfg(not(target_os = "linux"))]
        Run::FencedPreview | Run::FencedCheck => {
            return Err("The fenced Client fixture is a Linux-only opt-in.".into());
        }
        #[cfg(target_os = "linux")]
        Run::ClosedInboundCheck => return Ok(shell::closed_inbound_check::run()?),
        #[cfg(not(target_os = "linux"))]
        Run::ClosedInboundCheck => {
            return Err("The closed inbound diagnostic requires Linux.".into());
        }
        #[cfg(target_os = "linux")]
        Run::ClosedOutboundCheck => return Ok(shell::closed_inbound_check::run_outbound()?),
        #[cfg(not(target_os = "linux"))]
        Run::ClosedOutboundCheck => {
            return Err("The closed outbound diagnostic requires Linux.".into());
        }
        Run::Help => {
            println!("{USAGE}");
            println!(
                "Without flags, open your private Wasabi Workspace on Linux. No connection starts automatically."
            );
            println!("Use --local-preview for sample conversations without a Workspace.");
            println!(
                "An offline workspace starts without sample data. Choose a new directory name under an existing owned parent, or an existing offline workspace."
            );
            println!(
                "The optional SQLite preview uses a separate private directory and never delivers messages."
            );
            println!(
                "Fenced Client modes require a Linux build pinned to the verified sibling fixture host. No account, directory, or extra arguments are accepted."
            );
            return Ok(());
        }
    };
    let (size, minimum) = if matches!(&studio, Launch::Local) {
        ([1160.0, 760.0], [360.0, 440.0])
    } else {
        ([1280.0, 800.0], [920.0, 600.0])
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_app_id(id)
            .with_inner_size(size)
            .with_min_inner_size(minimum)
            .with_icon(shell::icon()),
        ..Default::default()
    };
    eframe::run_native(
        id,
        options,
        Box::new(move |_| {
            // Creating the ordinary primary Workspace is deferred until
            // eframe has opened a window. Invalid flags/help never touch it.
            let app: Box<dyn eframe::App> = match studio {
                #[cfg(target_os = "linux")]
                Launch::Primary => Box::new(shell::Studio::open_primary_workspace()?),
                Launch::Local => Box::new(shell::Studio::open_local()),
                Launch::Open(studio) => studio,
            };
            Ok(app)
        }),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_selection_never_falls_back_after_a_bad_flag_or_path() {
        let args = |input: &[&str]| arguments(input.iter().map(OsString::from));
        assert!(matches!(args(&[]), Ok(Run::Primary)));
        assert!(matches!(args(&["--local-preview"]), Ok(Run::Local)));
        assert!(matches!(args(&["--help"]), Ok(Run::Help)));
        assert!(
            matches!(args(&["--offline-workspace", "/tmp/local workspace"]), Ok(Run::Workspace(path)) if path == std::path::Path::new("/tmp/local workspace"))
        );
        assert!(
            matches!(args(&["--durable-text-preview", "/tmp/a preview"]), Ok(Run::Durable(path)) if path == std::path::Path::new("/tmp/a preview"))
        );
        assert!(matches!(
            args(&["--fenced-client-preview"]),
            Ok(Run::FencedPreview)
        ));
        assert!(matches!(
            args(&["--fenced-client-check"]),
            Ok(Run::FencedCheck)
        ));
        for input in [
            &["--fenced-client-preview", "/tmp/other"][..],
            &["--fenced-client-check", "/tmp/other"][..],
            &["--fenced-client-check", "--host=/tmp/executable"][..],
            &["--fenced-client-preview", "--identity", "someone"][..],
            &["--unknown"][..],
            &["--offline-workspace"][..],
            &["--offline-workspace", "relative"][..],
            &["--offline-workspace", "/tmp/a", "--fenced-client-preview"][..],
            &["--durable-text-preview"][..],
            &["--durable-text-preview", "relative"][..],
            &["--durable-text-preview", "/tmp/a", "/tmp/b"][..],
        ] {
            assert!(args(input).is_err());
        }
    }
}
