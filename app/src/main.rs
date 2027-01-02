#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use std::fmt;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use suwayomi_core::bootstrap::{self, BootError, BrowserLaunch, Overrides};

#[cfg(feature = "mimalloc")]
mod allocator;
mod args;
#[cfg(any(target_os = "windows", test))]
mod autostart;
mod instance;
mod server;
#[cfg(target_os = "windows")]
mod tray;

pub(crate) enum Error {
    Args(String),
    Bootstrap(BootError),
    Bind(io::Error),
    Serve(io::Error),
    #[cfg(target_os = "windows")]
    Tray(String),
    #[cfg(target_os = "windows")]
    Thread(String),
    Instance(String),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Args(error) => write!(formatter, "arguments: {error}"),
            Self::Bootstrap(error) => write!(formatter, "{error}"),
            Self::Bind(error) => write!(formatter, "binding the port: {error}"),
            Self::Serve(error) => write!(formatter, "serving: {error}"),
            #[cfg(target_os = "windows")]
            Self::Tray(error) => write!(formatter, "tray: {error}"),
            #[cfg(target_os = "windows")]
            Self::Thread(error) => write!(formatter, "{error}"),
            Self::Instance(error) => write!(formatter, "single-instance lock: {error}"),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.to_string(), formatter)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Args(_) => None,
            Self::Bootstrap(error) => Some(error),
            Self::Bind(error) | Self::Serve(error) => Some(error),
            #[cfg(target_os = "windows")]
            Self::Tray(_) | Self::Thread(_) => None,
            Self::Instance(_) => None,
        }
    }
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let log_path = std::env::current_exe().ok().map_or_else(
            || PathBuf::from("crash.log"),
            |mut path| {
                path.pop();
                path.push("crash.log");
                path
            },
        );
        let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
            String::from(*s)
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            String::from("Box<dyn Any>")
        };
        let location = info.location().map_or_else(
            || String::from("unknown"),
            |loc| format!("{}:{}", loc.file(), loc.line()),
        );
        let content = format!("panic at {location}: {message}\n");
        if let Err(error) = std::fs::write(log_path, content) {
            eprintln!("Warning: failed to write crash.log: {error}");
        }
    }));
}

struct StartupSettings {
    settings: Overrides,
    root: PathBuf,
    custom_root: bool,
}

fn startup_settings(data_dir: Option<&Path>) -> StartupSettings {
    let mut settings = bootstrap::process_overrides();
    let root_key = format!("{}rootDir", suwayomi_config::PREFIX);
    let custom_root = data_dir.is_some() || settings.contains_key(&root_key);
    if let Some(dir) = data_dir {
        settings.insert(root_key, dir.to_string_lossy().into_owned());
    }
    if let Ok(port) = std::env::var("PORT") {
        settings.insert(format!("{}port", suwayomi_config::PREFIX), port);
    }
    let root = suwayomi_config::root_dir(&settings);
    StartupSettings {
        settings,
        root,
        custom_root,
    }
}

fn main() -> Result<(), Error> {
    install_panic_hook();
    #[cfg(feature = "mimalloc")]
    allocator::configure();
    let args = args::parse(std::env::args().skip(1)).map_err(Error::Args)?;
    let StartupSettings {
        settings,
        root,
        custom_root,
    } = startup_settings(args.data_dir.as_deref());
    let open_browser = args.opens_browser();
    let _primary = match instance::acquire(&root)? {
        instance::Launch::Primary(guard) => {
            instance::clear_active_port(&root);
            guard
        }
        instance::Launch::Secondary => {
            instance::handoff(&root, &settings, open_browser);
            return Ok(());
        }
    };
    #[cfg(target_os = "windows")]
    if !args.no_tray {
        let data_dir = custom_root.then(|| root.clone());
        return tray::run(settings, root, open_browser, data_dir);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = custom_root;
    server::run_headless(settings, root, open_browser)
}

pub(crate) fn log_warning(root: &Path, message: &str) {
    eprintln!("{message}");
    if let Err(error) = append_log(root, message) {
        eprintln!("Warning: failed to write koma-server.log: {error}");
    }
}

fn append_log(root: &Path, message: &str) -> io::Result<()> {
    std::fs::create_dir_all(root)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("koma-server.log"))?;
    writeln!(file, "{message}")
}

pub(crate) fn open_browser(launch: &BrowserLaunch) {
    match launch {
        BrowserLaunch::Electron { path, url } => {
            if let Err(error) = std::process::Command::new(path).arg(url).spawn() {
                eprintln!("Warning: failed to launch electron ({path}): {error}");
            }
        }
        BrowserLaunch::Browser(url) => open_default_browser(url),
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn open_default_browser(url: &str) {
    if let Err(error) = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn()
    {
        eprintln!("Warning: failed to open browser for {url}: {error}");
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn open_default_browser(url: &str) {
    if let Err(error) = std::process::Command::new("open").arg(url).spawn() {
        eprintln!("Warning: failed to open browser for {url}: {error}");
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn open_default_browser(url: &str) {
    let has_display = std::env::var_os("DISPLAY").is_some_and(|value| !value.is_empty())
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty());
    if !has_display {
        return;
    }
    if let Err(error) = std::process::Command::new("xdg-open").arg(url).spawn() {
        eprintln!("Warning: failed to open browser for {url}: {error}");
    }
}

#[cfg(not(any(target_os = "windows", unix)))]
pub(crate) fn open_default_browser(_url: &str) {}
