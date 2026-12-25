//! Where the log goes: standard error, or a file when the program was started
//! in a way that leaves standard error going nowhere (the installed Windows
//! program, and the macOS app opened from Finder).

use crate::paths::Paths;

const FILTER: &str = "info,whatsapp_rust=warn,wacore=warn,zbus=warn,tracing=warn";

pub fn init(paths: &Paths) {
    let env = env_logger::Env::default().default_filter_or(FILTER);
    let mut logger = env_logger::Builder::from_env(env);
    #[cfg(not(target_os = "linux"))]
    let in_file = file::use_file(&mut logger, paths);
    #[cfg(target_os = "linux")]
    let _ = paths;
    logger.init();
    // A panic would otherwise say why to nobody.
    #[cfg(not(target_os = "linux"))]
    if in_file {
        std::panic::set_hook(Box::new(|info| log::error!("{info}")));
    }
}

#[cfg(not(target_os = "linux"))]
mod file {
    use std::fs::File;
    use std::io::IsTerminal;
    use std::path::Path;

    use crate::paths::Paths;

    /// Above this a log is set aside, and only one set aside is kept.
    const LARGE: u64 = 4 << 20;

    /// Send `logger` to `wasabi.log` in the data folder if nobody would see
    /// it otherwise. True if it now goes there.
    pub fn use_file(logger: &mut env_logger::Builder, paths: &Paths) -> bool {
        if std::io::stderr().is_terminal() || !installed() {
            return false;
        }
        if paths.create_private().is_err() {
            return false;
        }
        let Ok(file) = open(&paths.root.join("wasabi.log")) else {
            return false;
        };
        logger.target(env_logger::Target::Pipe(Box::new(file)));
        true
    }

    /// Whether this is the program as shipped, not one just built.
    fn installed() -> bool {
        if cfg!(windows) {
            !cfg!(debug_assertions)
        } else {
            std::env::current_exe()
                .is_ok_and(|exe| exe.to_string_lossy().contains(".app/Contents/MacOS/"))
        }
    }

    /// Added to, not replaced: a second start must not wipe the first's log.
    fn open(path: &Path) -> std::io::Result<File> {
        if std::fs::metadata(path).is_ok_and(|m| m.len() > LARGE) {
            let _ = std::fs::rename(path, path.with_extension("log.old"));
        }
        File::options().append(true).create(true).open(path)
    }
}
