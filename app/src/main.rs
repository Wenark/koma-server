#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use axum::serve::ListenerExt;
use suwayomi_core::bootstrap::{BootError, BrowserLaunch, Running};
use tokio_util::sync::CancellationToken;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::WindowId;

#[cfg(feature = "mimalloc")]
mod allocator;

const MAX_BLOCKING_THREADS: usize = 32;
const HTTP_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);
const BACKGROUND_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_PORT: u16 = 4567;
const TRAY_ICON_SIZE: u32 = 32;
const TRAY_ICON_PNG: &[u8] = include_bytes!("../../assets/logo-512.png");

enum Error {
    Bootstrap(BootError),
    Bind(io::Error),
    Serve(io::Error),
    Tray(String),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bootstrap(error) => write!(formatter, "{error}"),
            Self::Bind(error) => write!(formatter, "binding the port: {error}"),
            Self::Serve(error) => write!(formatter, "serving: {error}"),
            Self::Tray(error) => write!(formatter, "tray: {error}"),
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
            Self::Bootstrap(error) => Some(error),
            Self::Bind(error) | Self::Serve(error) => Some(error),
            Self::Tray(_) => None,
        }
    }
}

enum UserEvent {
    Menu(MenuEvent),
    ServerReady {
        port: u16,
        shutdown_token: CancellationToken,
    },
    ServerStopped(Result<(), Error>),
}

struct TrayApp {
    tray_icon: Option<TrayIcon>,
    open_item_id: Option<MenuId>,
    quit_item_id: Option<MenuId>,
    port: u16,
    shutdown_token: Option<CancellationToken>,
    quit_requested: bool,
    server_stopped: bool,
    server_result: Result<(), Error>,
    tray_error: Option<Error>,
}

impl TrayApp {
    fn new() -> Self {
        Self {
            tray_icon: None,
            open_item_id: None,
            quit_item_id: None,
            port: DEFAULT_PORT,
            shutdown_token: None,
            quit_requested: false,
            server_stopped: false,
            server_result: Ok(()),
            tray_error: None,
        }
    }

    fn init_tray(&mut self) -> Result<(), Error> {
        let menu = Menu::new();
        let open_item = MenuItem::new("Open WebUI", true, None);
        let quit_item = MenuItem::new("Quit", true, None);
        let open_id = open_item.id().clone();
        let quit_id = quit_item.id().clone();
        menu.append(&open_item)
            .map_err(|error| Error::Tray(error.to_string()))?;
        menu.append(&quit_item)
            .map_err(|error| Error::Tray(error.to_string()))?;
        let icon = build_tray_icon()?;
        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("koma-server")
            .with_icon(icon)
            .build()
            .map_err(|error| Error::Tray(error.to_string()))?;
        self.open_item_id = Some(open_id);
        self.quit_item_id = Some(quit_id);
        self.tray_icon = Some(tray_icon);
        Ok(())
    }

    fn handle_menu_event(&mut self, event_loop: &ActiveEventLoop, event: &MenuEvent) {
        if self.open_item_id.as_ref() == Some(&event.id) {
            let url = format!("http://localhost:{}", self.port);
            std::thread::spawn(move || open_default_browser(&url));
        } else if self.quit_item_id.as_ref() == Some(&event.id) {
            self.quit_requested = true;
            if let Some(token) = &self.shutdown_token {
                token.cancel();
            }
            if self.server_stopped {
                event_loop.exit();
            }
        }
    }
}

impl ApplicationHandler<UserEvent> for TrayApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.tray_icon.is_none()
            && let Err(error) = self.init_tray()
        {
            self.tray_error = Some(error);
            if let Some(token) = &self.shutdown_token {
                token.cancel();
            }
            event_loop.exit();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Menu(menu_event) => self.handle_menu_event(event_loop, &menu_event),
            UserEvent::ServerReady {
                port,
                shutdown_token,
            } => {
                self.port = port;
                if self.quit_requested {
                    shutdown_token.cancel();
                }
                self.shutdown_token = Some(shutdown_token);
            }
            UserEvent::ServerStopped(result) => {
                self.server_stopped = true;
                self.server_result = result;
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        _event: WindowEvent,
    ) {
    }
}

fn build_tray_icon() -> Result<Icon, Error> {
    decode_tray_icon().or_else(|_| fallback_tray_icon())
}

fn decode_tray_icon() -> Result<Icon, Error> {
    let decoded = image::load_from_memory_with_format(TRAY_ICON_PNG, image::ImageFormat::Png)
        .map_err(|error| Error::Tray(error.to_string()))?;
    let resized = decoded.resize_exact(
        TRAY_ICON_SIZE,
        TRAY_ICON_SIZE,
        image::imageops::FilterType::Lanczos3,
    );
    let rgba = resized.to_rgba8();
    Icon::from_rgba(rgba.into_raw(), TRAY_ICON_SIZE, TRAY_ICON_SIZE)
        .map_err(|error| Error::Tray(error.to_string()))
}

fn fallback_tray_icon() -> Result<Icon, Error> {
    let pixel_count = (TRAY_ICON_SIZE as usize) * (TRAY_ICON_SIZE as usize);
    let mut rgba = Vec::with_capacity(pixel_count * 4);
    for _ in 0..pixel_count {
        rgba.extend_from_slice(&[0x3B, 0x82, 0xF6, 0xFF]);
    }
    Icon::from_rgba(rgba, TRAY_ICON_SIZE, TRAY_ICON_SIZE)
        .map_err(|error| Error::Tray(error.to_string()))
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let log_path = std::env::current_exe().ok().map_or_else(
            || std::path::PathBuf::from("crash.log"),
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
        let _ = std::fs::write(log_path, content);
    }));
}

fn tray_enabled() -> bool {
    !std::env::args().skip(1).any(|arg| arg == "--no-tray")
}

fn main() -> Result<(), Error> {
    install_panic_hook();
    #[cfg(feature = "mimalloc")]
    allocator::configure();
    if tray_enabled() {
        run_tray()
    } else {
        run_server(None)
    }
}

fn run_tray() -> Result<(), Error> {
    let event_loop = match EventLoop::<UserEvent>::with_user_event().build() {
        Ok(event_loop) => event_loop,
        Err(error) => {
            eprintln!("Warning: tray unavailable ({error}); running without tray");
            return run_server(None);
        }
    };
    event_loop.set_control_flow(ControlFlow::Wait);

    let menu_proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = menu_proxy.send_event(UserEvent::Menu(event));
    }));

    let server_proxy = event_loop.create_proxy();
    let server_thread = std::thread::Builder::new()
        .name("suwayomi-server".to_owned())
        .spawn(move || {
            let result = run_server(Some(&server_proxy));
            let _ = server_proxy.send_event(UserEvent::ServerStopped(result));
        })
        .map_err(Error::Serve)?;

    let mut app = TrayApp::new();
    let loop_result = event_loop
        .run_app(&mut app)
        .map_err(|error| Error::Tray(error.to_string()));

    if let Some(token) = &app.shutdown_token {
        token.cancel();
    }
    let _ = server_thread.join();

    if let Some(error) = app.tray_error {
        return Err(error);
    }
    loop_result?;
    app.server_result
}

fn run_server(proxy: Option<&EventLoopProxy<UserEvent>>) -> Result<(), Error> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(MAX_BLOCKING_THREADS)
        .thread_name("koma-worker")
        .build()
        .map_err(Error::Serve)?;
    runtime.block_on(async_main(proxy))
}

async fn async_main(proxy: Option<&EventLoopProxy<UserEvent>>) -> Result<(), Error> {
    let mut settings = suwayomi_core::bootstrap::process_overrides();
    if let Ok(port) = std::env::var("PORT") {
        settings.insert(format!("{}port", suwayomi_config::PREFIX), port);
    }
    let running = suwayomi_core::bootstrap::start(settings)
        .await
        .map_err(Error::Bootstrap)?;
    if let Some(proxy) = proxy {
        let _ = proxy.send_event(UserEvent::ServerReady {
            port: running.port,
            shutdown_token: running.shutdown.http_token(),
        });
    }
    serve(running).await
}

async fn serve(mut running: Running) -> Result<(), Error> {
    let addr = SocketAddr::from(([0, 0, 0, 0], running.port));
    let socket = tokio::net::TcpSocket::new_v4().map_err(Error::Bind)?;
    #[cfg(unix)]
    let _ = socket.set_reuseaddr(true);
    let _ = socket.set_keepalive(true);
    socket.bind(addr).map_err(Error::Bind)?;
    let listener = socket.listen(1024).map_err(Error::Bind)?;
    let listener = listener.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    #[cfg(feature = "mimalloc")]
    running.start_background_with_idle_sweep(allocator::collect);
    #[cfg(not(feature = "mimalloc"))]
    running.start_background();
    if let Some(launch) = running.browser_launch.take() {
        tokio::task::spawn_blocking(move || open_browser(&launch));
    }

    let http_token = running.shutdown.http_token();
    let signal_token = http_token.clone();
    let signal_task = tokio::spawn(async move {
        shutdown_signal().await;
        signal_token.cancel();
    });

    let drain_token = http_token.clone();
    let serving =
        axum::serve(listener, running.router).with_graceful_shutdown(http_token.cancelled_owned());
    let serve_result = tokio::select! {
        served = std::future::IntoFuture::into_future(serving) => served.map_err(Error::Serve),
        () = async {
            drain_token.cancelled().await;
            tokio::time::sleep(HTTP_DRAIN_TIMEOUT).await;
        } => Ok(()),
    };
    signal_task.abort();
    running.shutdown.shutdown(BACKGROUND_DRAIN_TIMEOUT).await;
    serve_result
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        if let Ok(mut term) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        } else {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn open_browser(launch: &BrowserLaunch) {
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
fn open_default_browser(url: &str) {
    if let Err(error) = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn()
    {
        eprintln!("Warning: failed to open browser for {url}: {error}");
    }
}

#[cfg(target_os = "macos")]
fn open_default_browser(url: &str) {
    if let Err(error) = std::process::Command::new("open").arg(url).spawn() {
        eprintln!("Warning: failed to open browser for {url}: {error}");
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_default_browser(url: &str) {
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
fn open_default_browser(_url: &str) {}
