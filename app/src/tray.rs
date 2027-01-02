use std::path::PathBuf;
use std::time::{Duration, Instant};

use suwayomi_core::bootstrap::Overrides;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::WindowId;

use crate::Error;
use crate::autostart;
use crate::server::{self, Handle, ServerCommand, ServerEvent};

const TRAY_ICON_SIZE: u32 = 32;
const TRAY_ICON_PNG: &[u8] = include_bytes!("../../assets/logo-512.png");
const MAX_TRAY_TEXT_UTF16: usize = 127;
const TOOLTIP_RETRY: Duration = Duration::from_secs(1);

pub(crate) enum UserEvent {
    Menu(MenuEvent),
    Server(ServerEvent),
}

enum TrayRun {
    Finished(Result<(), Error>),
    Unavailable,
}

pub(crate) fn run(
    settings: Overrides,
    root: PathBuf,
    open_browser: bool,
    data_dir: Option<PathBuf>,
) -> Result<(), Error> {
    match run_tray(settings.clone(), root.clone(), open_browser, data_dir) {
        TrayRun::Finished(result) => result,
        TrayRun::Unavailable => server::run_headless(settings, root, open_browser),
    }
}

fn run_tray(
    settings: Overrides,
    root: PathBuf,
    open_browser: bool,
    data_dir: Option<PathBuf>,
) -> TrayRun {
    let event_loop = match EventLoop::<UserEvent>::with_user_event().build() {
        Ok(event_loop) => event_loop,
        Err(error) => {
            crate::log_warning(
                &root,
                &format!("Warning: tray unavailable ({error}); running without tray"),
            );
            return TrayRun::Unavailable;
        }
    };
    let menu_proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |event| {
        if menu_proxy.send_event(UserEvent::Menu(event)).is_err() {
            eprintln!("Warning: failed to deliver tray menu event");
        }
    }));
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let mut app = TrayApp::new(settings, root, proxy, open_browser, data_dir);
    let loop_result = event_loop
        .run_app(&mut app)
        .map_err(|error| Error::Tray(error.to_string()));
    app.finish(loop_result)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UiState {
    Starting,
    Running { port: u16 },
    Restarting,
    Failed { summary: String },
    Stopping,
}

impl UiState {
    fn from_event(event: ServerEvent) -> Option<Self> {
        match event {
            ServerEvent::Starting => Some(Self::Starting),
            ServerEvent::Running { port } => Some(Self::Running { port }),
            ServerEvent::Restarting => Some(Self::Restarting),
            ServerEvent::Failed { summary } => Some(Self::Failed { summary }),
            ServerEvent::Stopping => Some(Self::Stopping),
            ServerEvent::Exited => None,
        }
    }

    fn view(&self) -> StatusView {
        let raw = match self {
            Self::Starting => String::from("koma-server — Starting..."),
            Self::Running { port } => format!("koma-server — Running on :{port}"),
            Self::Restarting => String::from("koma-server — Restarting..."),
            Self::Failed { summary } => format!("koma-server — Error: {summary}"),
            Self::Stopping => String::from("koma-server — Stopping..."),
        };
        let text = truncate_utf16(&clean_text(&raw), MAX_TRAY_TEXT_UTF16);
        let mut actions = ActionSet(0);
        if matches!(self, Self::Running { .. }) {
            actions.0 |= ActionSet::OPEN_WEBUI | ActionSet::COPY_URL | ActionSet::RESTART;
        }
        if matches!(self, Self::Failed { .. }) {
            actions.0 |= ActionSet::RESTART;
        }
        if !matches!(self, Self::Stopping) {
            actions.0 |= ActionSet::OPEN_FOLDER | ActionSet::QUIT;
        }
        StatusView { text, actions }
    }
}

struct StatusView {
    text: String,
    actions: ActionSet,
}

#[derive(Clone, Copy)]
struct ActionSet(u8);

impl ActionSet {
    const OPEN_WEBUI: u8 = 1 << 0;
    const COPY_URL: u8 = 1 << 1;
    const OPEN_FOLDER: u8 = 1 << 2;
    const RESTART: u8 = 1 << 3;
    const QUIT: u8 = 1 << 4;

    fn contains(self, action: Action) -> bool {
        let flag = match action {
            Action::OpenWebui => Self::OPEN_WEBUI,
            Action::CopyUrl => Self::COPY_URL,
            Action::OpenFolder => Self::OPEN_FOLDER,
            Action::Restart => Self::RESTART,
            Action::StartAtLogin => return false,
            Action::Quit => Self::QUIT,
        };
        self.0 & flag != 0
    }
}

fn clean_text(input: &str) -> String {
    let mut cleaned = String::with_capacity(input.len());
    let mut pending_space = false;
    for ch in input.chars() {
        if ch.is_whitespace() || ch.is_control() {
            pending_space = !cleaned.is_empty();
        } else {
            if pending_space {
                cleaned.push(' ');
            }
            pending_space = false;
            cleaned.push(ch);
        }
    }
    cleaned
}

fn truncate_utf16(input: &str, max_units: usize) -> String {
    if max_units == 0 {
        return String::new();
    }
    if input.encode_utf16().count() <= max_units {
        return input.to_owned();
    }
    let budget = max_units.saturating_sub(1);
    let mut prefix = String::new();
    let mut used = 0;
    for ch in input.chars() {
        let units = ch.len_utf16();
        if used + units > budget {
            break;
        }
        prefix.push(ch);
        used += units;
    }
    let mut truncated = prefix.trim_end().to_owned();
    truncated.push('…');
    truncated
}

fn local_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

struct MenuHandles {
    status: MenuItem,
    open: MenuItem,
    copy: MenuItem,
    folder: MenuItem,
    restart: MenuItem,
    autostart: CheckMenuItem,
    quit: MenuItem,
}

#[derive(Clone, Copy)]
enum Action {
    OpenWebui,
    CopyUrl,
    OpenFolder,
    Restart,
    StartAtLogin,
    Quit,
}

struct TrayApp {
    settings: Overrides,
    root: PathBuf,
    data_dir: Option<PathBuf>,
    open_browser: bool,
    proxy: EventLoopProxy<UserEvent>,
    state: UiState,
    items: Option<MenuHandles>,
    tray: Option<TrayIcon>,
    server: Option<Handle>,
    unavailable: bool,
    tooltip_dirty: bool,
}

impl TrayApp {
    fn new(
        settings: Overrides,
        root: PathBuf,
        proxy: EventLoopProxy<UserEvent>,
        open_browser: bool,
        data_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            settings,
            root,
            data_dir,
            open_browser,
            proxy,
            state: UiState::Starting,
            items: None,
            tray: None,
            server: None,
            unavailable: false,
            tooltip_dirty: false,
        }
    }

    fn initialize(&mut self, event_loop: &ActiveEventLoop) {
        if self.items.is_some() || self.unavailable {
            return;
        }
        if let Err(error) = self.init_tray() {
            crate::log_warning(
                &self.root,
                &format!("Warning: tray unavailable ({error}); running without tray"),
            );
            self.unavailable = true;
            event_loop.exit();
            return;
        }
        match server::spawn(
            self.settings.clone(),
            self.root.clone(),
            self.proxy.clone(),
            self.open_browser,
        ) {
            Ok(server) => self.server = Some(server),
            Err(error) => {
                crate::log_warning(
                    &self.root,
                    &format!(
                        "Warning: failed to start server supervisor ({error}); running without tray"
                    ),
                );
                self.unavailable = true;
                event_loop.exit();
            }
        }
    }

    fn init_tray(&mut self) -> Result<(), Error> {
        let view = self.state.view();
        let status = MenuItem::new(view.text.as_str(), false, None);
        let open = MenuItem::new("Open WebUI", view.actions.contains(Action::OpenWebui), None);
        let copy = MenuItem::new("Copy URL", view.actions.contains(Action::CopyUrl), None);
        let folder = MenuItem::new(
            "Open data folder",
            view.actions.contains(Action::OpenFolder),
            None,
        );
        let restart = MenuItem::new(
            "Restart server",
            view.actions.contains(Action::Restart),
            None,
        );
        let autostart_checked = match autostart::checked_state(&self.root, self.data_dir.as_deref())
        {
            Ok(checked) => checked,
            Err(error) => {
                crate::log_warning(
                    &self.root,
                    &format!("Warning: failed to read start-at-login entry: {error}"),
                );
                false
            }
        };
        let start_at_login = CheckMenuItem::new("Start at login", true, autostart_checked, None);
        let quit = MenuItem::new("Quit", view.actions.contains(Action::Quit), None);
        let menu = Menu::new();
        menu.append(&status)
            .map_err(|error| Error::Tray(error.to_string()))?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|error| Error::Tray(error.to_string()))?;
        menu.append(&open)
            .map_err(|error| Error::Tray(error.to_string()))?;
        menu.append(&copy)
            .map_err(|error| Error::Tray(error.to_string()))?;
        menu.append(&folder)
            .map_err(|error| Error::Tray(error.to_string()))?;
        menu.append(&restart)
            .map_err(|error| Error::Tray(error.to_string()))?;
        menu.append(&start_at_login)
            .map_err(|error| Error::Tray(error.to_string()))?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|error| Error::Tray(error.to_string()))?;
        menu.append(&quit)
            .map_err(|error| Error::Tray(error.to_string()))?;
        let icon = build_tray_icon()?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(view.text.as_str())
            .with_icon(icon)
            .build()
            .map_err(|error| Error::Tray(error.to_string()))?;
        self.items = Some(MenuHandles {
            status,
            open,
            copy,
            folder,
            restart,
            autostart: start_at_login,
            quit,
        });
        self.tray = Some(tray);
        Ok(())
    }

    fn refresh_status(&mut self) {
        let view = self.state.view();
        if let Some(items) = &self.items {
            items.status.set_text(view.text.as_str());
            items
                .open
                .set_enabled(view.actions.contains(Action::OpenWebui));
            items
                .copy
                .set_enabled(view.actions.contains(Action::CopyUrl));
            items
                .folder
                .set_enabled(view.actions.contains(Action::OpenFolder));
            items
                .restart
                .set_enabled(view.actions.contains(Action::Restart));
            items.quit.set_enabled(view.actions.contains(Action::Quit));
        }
        let Some(tray) = &self.tray else {
            return;
        };
        match tray.set_tooltip(Some(view.text.as_str())) {
            Ok(()) => self.tooltip_dirty = false,
            Err(error) => {
                if !self.tooltip_dirty {
                    crate::log_warning(
                        &self.root,
                        &format!("Warning: failed to update tray tooltip: {error}"),
                    );
                }
                self.tooltip_dirty = true;
            }
        }
    }

    fn retry_tooltip(&mut self, event_loop: &ActiveEventLoop) {
        if !self.tooltip_dirty {
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        }
        let Some(tray) = &self.tray else {
            self.tooltip_dirty = false;
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        };
        let text = self.state.view().text;
        match tray.set_tooltip(Some(text.as_str())) {
            Ok(()) => {
                self.tooltip_dirty = false;
                event_loop.set_control_flow(ControlFlow::Wait);
            }
            Err(_) => {
                event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + TOOLTIP_RETRY));
            }
        }
    }

    fn action_for(&self, id: &MenuId) -> Option<Action> {
        let items = self.items.as_ref()?;
        if id == items.open.id() {
            Some(Action::OpenWebui)
        } else if id == items.copy.id() {
            Some(Action::CopyUrl)
        } else if id == items.folder.id() {
            Some(Action::OpenFolder)
        } else if id == items.restart.id() {
            Some(Action::Restart)
        } else if id == items.autostart.id() {
            Some(Action::StartAtLogin)
        } else if id == items.quit.id() {
            Some(Action::Quit)
        } else {
            None
        }
    }

    fn handle_menu_event(&mut self, event_loop: &ActiveEventLoop, event: &MenuEvent) {
        let Some(action) = self.action_for(&event.id) else {
            return;
        };
        match action {
            Action::OpenWebui => {
                if let UiState::Running { port } = self.state {
                    let url = local_url(port);
                    std::thread::spawn(move || crate::open_default_browser(&url));
                }
            }
            Action::CopyUrl => {
                if let UiState::Running { port } = self.state {
                    let url = local_url(port);
                    let root = self.root.clone();
                    std::thread::spawn(move || {
                        let result = arboard::Clipboard::new()
                            .and_then(|mut clipboard| clipboard.set_text(url));
                        if let Err(error) = result {
                            crate::log_warning(
                                &root,
                                &format!("Warning: failed to copy server URL: {error}"),
                            );
                        }
                    });
                }
            }
            Action::OpenFolder => {
                let root = self.root.clone();
                let log_root = self.root.clone();
                std::thread::spawn(move || {
                    if let Err(error) =
                        std::fs::create_dir_all(&root).and_then(|()| open::that(&root))
                    {
                        crate::log_warning(
                            &log_root,
                            &format!(
                                "Warning: failed to open data folder {}: {error}",
                                root.display()
                            ),
                        );
                    }
                });
            }
            Action::Restart => {
                if matches!(self.state, UiState::Running { .. } | UiState::Failed { .. }) {
                    let sent = self
                        .server
                        .as_ref()
                        .is_some_and(|server| server.send(ServerCommand::Restart));
                    if !sent {
                        event_loop.exit();
                    }
                }
            }
            Action::StartAtLogin => match autostart::toggle(&self.root, self.data_dir.as_deref()) {
                Ok(checked) => {
                    if let Some(items) = &self.items {
                        items.autostart.set_checked(checked);
                    }
                }
                Err(error) => {
                    crate::log_warning(
                        &self.root,
                        &format!("Warning: failed to update start-at-login entry: {error}"),
                    );
                }
            },
            Action::Quit => {
                if matches!(self.state, UiState::Stopping) {
                    return;
                }
                let sent = self
                    .server
                    .as_ref()
                    .is_some_and(|server| server.send(ServerCommand::Quit));
                if sent {
                    self.state = UiState::Stopping;
                    self.refresh_status();
                } else {
                    event_loop.exit();
                }
            }
        }
    }

    fn handle_server_event(&mut self, event_loop: &ActiveEventLoop, event: ServerEvent) {
        if matches!(event, ServerEvent::Exited) {
            event_loop.exit();
            return;
        }
        if matches!(self.state, UiState::Stopping) {
            return;
        }
        let Some(next) = UiState::from_event(event) else {
            return;
        };
        self.state = next;
        self.refresh_status();
    }

    fn finish(&mut self, loop_result: Result<(), Error>) -> TrayRun {
        if self.unavailable {
            if let Some(server) = self.server.take()
                && let Err(error) = server.quit()
            {
                crate::log_warning(
                    &self.root,
                    &format!("Warning: failed to stop server during tray fallback: {error}"),
                );
            }
            return TrayRun::Unavailable;
        }
        let server_result = match self.server.take() {
            Some(server) => server.quit(),
            None => Ok(()),
        };
        match loop_result {
            Err(error) => TrayRun::Finished(Err(error)),
            Ok(()) => TrayRun::Finished(server_result),
        }
    }
}

impl ApplicationHandler<UserEvent> for TrayApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.initialize(event_loop);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Menu(event) => self.handle_menu_event(event_loop, &event),
            UserEvent::Server(event) => self.handle_server_event(event_loop, event),
        }
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        _event: WindowEvent,
    ) {
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.retry_tooltip(event_loop);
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
    let side = usize::try_from(TRAY_ICON_SIZE).map_err(|error| Error::Tray(error.to_string()))?;
    let pixel_count = side * side;
    let mut rgba = Vec::with_capacity(pixel_count * 4);
    for _ in 0..pixel_count {
        rgba.extend_from_slice(&[0x3B, 0x82, 0xF6, 0xFF]);
    }
    Icon::from_rgba(rgba, TRAY_ICON_SIZE, TRAY_ICON_SIZE)
        .map_err(|error| Error::Tray(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_view_shows_port_and_enables_actions() {
        let view = UiState::Running { port: 4599 }.view();
        assert_eq!(view.text, "koma-server — Running on :4599");
        assert!(view.actions.contains(Action::OpenWebui));
        assert!(view.actions.contains(Action::CopyUrl));
        assert!(view.actions.contains(Action::OpenFolder));
        assert!(view.actions.contains(Action::Restart));
        assert!(view.actions.contains(Action::Quit));
    }

    #[test]
    fn starting_view_disables_server_actions() {
        let view = UiState::Starting.view();
        assert_eq!(view.text, "koma-server — Starting...");
        assert!(!view.actions.contains(Action::OpenWebui));
        assert!(!view.actions.contains(Action::CopyUrl));
        assert!(view.actions.contains(Action::OpenFolder));
        assert!(!view.actions.contains(Action::Restart));
        assert!(view.actions.contains(Action::Quit));
    }

    #[test]
    fn failed_view_collapses_whitespace() {
        let view = UiState::Failed {
            summary: "bind failed\ncheck\tport\u{0}".to_owned(),
        }
        .view();
        assert_eq!(view.text, "koma-server — Error: bind failed check port");
        assert!(!view.actions.contains(Action::OpenWebui));
        assert!(!view.actions.contains(Action::CopyUrl));
        assert!(view.actions.contains(Action::Restart));
    }

    #[test]
    fn restarting_view_keeps_only_folder_and_quit_enabled() {
        let view = UiState::Restarting.view();
        assert_eq!(view.text, "koma-server — Restarting...");
        assert!(!view.actions.contains(Action::OpenWebui));
        assert!(!view.actions.contains(Action::CopyUrl));
        assert!(view.actions.contains(Action::OpenFolder));
        assert!(!view.actions.contains(Action::Restart));
        assert!(view.actions.contains(Action::Quit));
    }

    #[test]
    fn stopping_view_disables_every_action() {
        let view = UiState::Stopping.view();
        assert_eq!(view.text, "koma-server — Stopping...");
        assert!(!view.actions.contains(Action::OpenWebui));
        assert!(!view.actions.contains(Action::CopyUrl));
        assert!(!view.actions.contains(Action::OpenFolder));
        assert!(!view.actions.contains(Action::Restart));
        assert!(!view.actions.contains(Action::Quit));
    }

    #[test]
    fn long_error_fits_windows_tooltip_limit() {
        let view = UiState::Failed {
            summary: "x".repeat(500),
        }
        .view();
        assert!(view.text.encode_utf16().count() <= MAX_TRAY_TEXT_UTF16);
        assert!(view.text.ends_with('…'));
    }

    #[test]
    fn truncation_handles_the_127_and_128_unit_boundary() {
        let fits = "a".repeat(127);
        assert_eq!(truncate_utf16(&fits, 127), fits);
        let overflows = "a".repeat(128);
        let truncated = truncate_utf16(&overflows, 127);
        assert_eq!(truncated.encode_utf16().count(), 127);
        assert!(truncated.ends_with('…'));
    }

    #[test]
    fn truncation_does_not_split_surrogate_pairs() {
        let text = "😀".repeat(200);
        let truncated = truncate_utf16(&text, MAX_TRAY_TEXT_UTF16);
        assert_eq!(truncated.encode_utf16().count(), MAX_TRAY_TEXT_UTF16);
        assert!(truncated.ends_with('…'));
        assert!(truncated.chars().all(|ch| ch == '😀' || ch == '…'));
    }

    #[test]
    fn clean_text_removes_edge_whitespace() {
        assert_eq!(clean_text("  a \r\n\t b  "), "a b");
        assert_eq!(clean_text("\u{1b}"), "");
    }
}
