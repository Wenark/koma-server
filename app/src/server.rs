use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::thread::JoinHandle;
use std::time::Duration;

use axum::serve::ListenerExt;
use suwayomi_core::bootstrap::{self, Overrides, Running};
use tokio::net::{TcpListener, TcpSocket};
#[cfg(target_os = "windows")]
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio_util::sync::CancellationToken;
#[cfg(target_os = "windows")]
use winit::event_loop::EventLoopProxy;

use crate::Error;
use crate::instance::ActivePort;
#[cfg(target_os = "windows")]
use crate::tray::UserEvent;

const MAX_BLOCKING_THREADS: usize = 32;
const HTTP_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);
const BACKGROUND_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg_attr(
    not(any(target_os = "windows", test)),
    expect(dead_code, reason = "commands are sent only by the Windows tray")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ServerCommand {
    Restart,
    Quit,
}

#[cfg_attr(
    not(target_os = "windows"),
    expect(dead_code, reason = "events drive the Windows tray view")
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ServerEvent {
    Starting,
    Running { port: u16 },
    Restarting,
    Failed { summary: String },
    Stopping,
    Exited,
}

#[cfg(target_os = "windows")]
pub(crate) struct Handle {
    commands: UnboundedSender<ServerCommand>,
    thread: Option<JoinHandle<Result<(), Error>>>,
}

#[cfg(target_os = "windows")]
impl Handle {
    pub(crate) fn send(&self, command: ServerCommand) -> bool {
        self.commands.send(command).is_ok()
    }

    pub(crate) fn quit(mut self) -> Result<(), Error> {
        if self.commands.send(ServerCommand::Quit).is_err() {
            eprintln!("Warning: failed to send quit command to server thread");
        }
        self.join()
    }

    fn join(&mut self) -> Result<(), Error> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        thread
            .join()
            .unwrap_or_else(|_| Err(Error::Thread("server thread panicked".to_owned())))
    }
}

enum Notifier {
    #[cfg(target_os = "windows")]
    Tray(EventLoopProxy<UserEvent>),
    Headless,
    #[cfg(test)]
    Test(mpsc::UnboundedSender<ServerEvent>),
}

impl Notifier {
    fn has_ui(&self) -> bool {
        match self {
            #[cfg(target_os = "windows")]
            Self::Tray(_) => true,
            Self::Headless => false,
            #[cfg(test)]
            Self::Test(_) => true,
        }
    }

    fn emit(&self, event: ServerEvent) -> bool {
        match self {
            #[cfg(target_os = "windows")]
            Self::Tray(proxy) => proxy.send_event(UserEvent::Server(event)).is_ok(),
            Self::Headless => {
                drop(event);
                true
            }
            #[cfg(test)]
            Self::Test(sender) => sender.send(event).is_ok(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    None,
    Restart,
    Quit,
}

enum RunOutcome {
    Restart,
    Quit,
    Failed(Error),
}

enum WaitOutcome {
    Restart,
    Quit,
}

#[cfg(target_os = "windows")]
pub(crate) fn spawn(
    settings: Overrides,
    root: PathBuf,
    proxy: EventLoopProxy<UserEvent>,
    open_browser: bool,
) -> Result<Handle, Error> {
    let (commands, receiver) = mpsc::unbounded_channel();
    let exit_proxy = proxy.clone();
    let thread = std::thread::Builder::new()
        .name("suwayomi-server".to_owned())
        .spawn(move || {
            let notifier = Notifier::Tray(proxy);
            let result = match runtime() {
                Ok(runtime) => {
                    runtime.block_on(supervise(settings, root, receiver, notifier, open_browser))
                }
                Err(error) => Err(Error::Serve(error)),
            };
            if exit_proxy
                .send_event(UserEvent::Server(ServerEvent::Exited))
                .is_err()
            {
                eprintln!("Warning: failed to notify tray that the server exited");
            }
            result
        })
        .map_err(Error::Serve)?;
    Ok(Handle {
        commands,
        thread: Some(thread),
    })
}

pub(crate) fn run_headless(
    settings: Overrides,
    root: PathBuf,
    open_browser: bool,
) -> Result<(), Error> {
    let runtime = runtime().map_err(Error::Serve)?;
    let (commands, receiver) = mpsc::unbounded_channel();
    let _commands_guard = commands;
    runtime.block_on(supervise(
        settings,
        root,
        receiver,
        Notifier::Headless,
        open_browser,
    ))
}

fn runtime() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(MAX_BLOCKING_THREADS)
        .thread_name("koma-worker")
        .build()
}

async fn supervise(
    settings: Overrides,
    root: PathBuf,
    mut commands: UnboundedReceiver<ServerCommand>,
    notifier: Notifier,
    initial_open_browser: bool,
) -> Result<(), Error> {
    let quit = CancellationToken::new();
    let signal_quit = quit.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        signal_quit.cancel();
    });
    let mut open_browser = initial_open_browser;
    loop {
        if quit.is_cancelled() {
            let _ = notifier.emit(ServerEvent::Stopping);
            return Ok(());
        }
        if !notifier.emit(ServerEvent::Starting) {
            return Ok(());
        }
        match run_once(
            settings.clone(),
            &root,
            &mut commands,
            &quit,
            &notifier,
            open_browser,
        )
        .await
        {
            RunOutcome::Quit => {
                let _ = notifier.emit(ServerEvent::Stopping);
                return Ok(());
            }
            RunOutcome::Restart => open_browser = false,
            RunOutcome::Failed(error) => {
                if !notifier.has_ui() {
                    return Err(error);
                }
                match wait_after_failure(&mut commands, &quit).await {
                    WaitOutcome::Restart => open_browser = false,
                    WaitOutcome::Quit => {
                        let _ = notifier.emit(ServerEvent::Stopping);
                        return Ok(());
                    }
                }
            }
        }
    }
}

async fn wait_after_failure(
    commands: &mut UnboundedReceiver<ServerCommand>,
    quit: &CancellationToken,
) -> WaitOutcome {
    if quit.is_cancelled() {
        return WaitOutcome::Quit;
    }
    tokio::select! {
        () = quit.cancelled() => WaitOutcome::Quit,
        command = commands.recv() => match command {
            Some(ServerCommand::Restart) => WaitOutcome::Restart,
            Some(ServerCommand::Quit) | None => {
                quit.cancel();
                WaitOutcome::Quit
            }
        },
    }
}

enum Prepared {
    Ready {
        running: Box<Running>,
        listener: TcpListener,
    },
    Outcome(RunOutcome),
}

async fn prepare_running(
    settings: Overrides,
    commands: &mut UnboundedReceiver<ServerCommand>,
    quit: &CancellationToken,
    notifier: &Notifier,
) -> Prepared {
    let running = match bootstrap::start(settings).await {
        Ok(running) => running,
        Err(error) => {
            if drain_commands(commands, quit) == Pending::Quit {
                return Prepared::Outcome(RunOutcome::Quit);
            }
            let event = ServerEvent::Failed {
                summary: error.to_string(),
            };
            let outcome = if notifier.emit(event) {
                RunOutcome::Failed(Error::Bootstrap(error))
            } else {
                RunOutcome::Quit
            };
            return Prepared::Outcome(outcome);
        }
    };
    let pending = drain_commands(commands, quit);
    if pending == Pending::Quit {
        running.shutdown.shutdown(BACKGROUND_DRAIN_TIMEOUT).await;
        return Prepared::Outcome(RunOutcome::Quit);
    }
    if pending == Pending::Restart {
        let _ = notifier.emit(ServerEvent::Restarting);
        running.shutdown.shutdown(BACKGROUND_DRAIN_TIMEOUT).await;
        return Prepared::Outcome(settle_pending(commands, quit));
    }
    let listener = match bind_listener(&running.ip, running.port) {
        Ok(listener) => listener,
        Err(error) => {
            running.shutdown.shutdown(BACKGROUND_DRAIN_TIMEOUT).await;
            let after = drain_commands(commands, quit);
            if after == Pending::Quit {
                return Prepared::Outcome(RunOutcome::Quit);
            }
            if after == Pending::Restart {
                let _ = notifier.emit(ServerEvent::Restarting);
                return Prepared::Outcome(RunOutcome::Restart);
            }
            let event = ServerEvent::Failed {
                summary: error.to_string(),
            };
            let outcome = if notifier.emit(event) {
                RunOutcome::Failed(error)
            } else {
                RunOutcome::Quit
            };
            return Prepared::Outcome(outcome);
        }
    };
    let pending = drain_commands(commands, quit);
    if pending == Pending::Quit {
        drop(listener);
        running.shutdown.shutdown(BACKGROUND_DRAIN_TIMEOUT).await;
        return Prepared::Outcome(RunOutcome::Quit);
    }
    if pending == Pending::Restart {
        drop(listener);
        let _ = notifier.emit(ServerEvent::Restarting);
        running.shutdown.shutdown(BACKGROUND_DRAIN_TIMEOUT).await;
        return Prepared::Outcome(settle_pending(commands, quit));
    }
    Prepared::Ready {
        running: Box::new(running),
        listener,
    }
}

async fn run_once(
    settings: Overrides,
    root: &Path,
    commands: &mut UnboundedReceiver<ServerCommand>,
    quit: &CancellationToken,
    notifier: &Notifier,
    open_browser: bool,
) -> RunOutcome {
    let (mut running, listener) = match prepare_running(settings, commands, quit, notifier).await {
        Prepared::Ready { running, listener } => (*running, listener),
        Prepared::Outcome(outcome) => return outcome,
    };
    let _active_port = ActivePort::write(root, running.port);
    #[cfg(feature = "mimalloc")]
    running.start_background_with_idle_sweep(crate::allocator::collect);
    #[cfg(not(feature = "mimalloc"))]
    running.start_background();
    if open_browser && let Some(launch) = running.browser_launch.take() {
        drop(tokio::task::spawn_blocking(move || {
            crate::open_browser(&launch);
        }));
    }
    let token = running.shutdown.http_token();
    if !notifier.emit(ServerEvent::Running { port: running.port }) {
        token.cancel();
        if let Err(error) = serve(running, listener, token).await {
            eprintln!("Warning: server shutdown failed: {error}");
        }
        return RunOutcome::Quit;
    }
    serve_until_end(running, listener, token, commands, quit, notifier).await
}

async fn serve_until_end(
    running: Running,
    listener: TcpListener,
    token: CancellationToken,
    commands: &mut UnboundedReceiver<ServerCommand>,
    quit: &CancellationToken,
    notifier: &Notifier,
) -> RunOutcome {
    let serving = serve(running, listener, token.clone());
    tokio::pin!(serving);
    tokio::select! {
        result = &mut serving => {
            let after = drain_commands(commands, quit);
            if after == Pending::Quit {
                let _ = notifier.emit(ServerEvent::Stopping);
                RunOutcome::Quit
            } else if after == Pending::Restart {
                let _ = notifier.emit(ServerEvent::Restarting);
                RunOutcome::Restart
            } else {
                let error = match result {
                    Ok(()) => Error::Serve(io::Error::other("server stopped unexpectedly")),
                    Err(error) => error,
                };
                let event = ServerEvent::Failed { summary: error.to_string() };
                if notifier.emit(event) {
                    RunOutcome::Failed(error)
                } else {
                    RunOutcome::Quit
                }
            }
        }
        command = commands.recv() => match command {
            Some(ServerCommand::Quit) | None => {
                quit.cancel();
                let _ = notifier.emit(ServerEvent::Stopping);
                token.cancel();
                if let Err(error) = serving.as_mut().await {
                    eprintln!("Warning: server shutdown failed: {error}");
                }
                RunOutcome::Quit
            }
            Some(ServerCommand::Restart) => {
                let _ = notifier.emit(ServerEvent::Restarting);
                token.cancel();
                if let Err(error) = serving.as_mut().await {
                    eprintln!("Warning: server shutdown failed: {error}");
                }
                settle_pending(commands, quit)
            }
        },
        () = quit.cancelled() => {
            let _ = notifier.emit(ServerEvent::Stopping);
            token.cancel();
            if let Err(error) = serving.as_mut().await {
                eprintln!("Warning: server shutdown failed: {error}");
            }
            RunOutcome::Quit
        }
    }
}

fn drain_commands(
    commands: &mut UnboundedReceiver<ServerCommand>,
    quit: &CancellationToken,
) -> Pending {
    let mut restart = false;
    while let Ok(command) = commands.try_recv() {
        match command {
            ServerCommand::Restart => restart = true,
            ServerCommand::Quit => {
                quit.cancel();
                return Pending::Quit;
            }
        }
    }
    if quit.is_cancelled() {
        Pending::Quit
    } else if restart {
        Pending::Restart
    } else {
        Pending::None
    }
}

fn settle_pending(
    commands: &mut UnboundedReceiver<ServerCommand>,
    quit: &CancellationToken,
) -> RunOutcome {
    match drain_commands(commands, quit) {
        Pending::Quit => RunOutcome::Quit,
        Pending::Restart | Pending::None => RunOutcome::Restart,
    }
}

fn bind_listener(host: &str, port: u16) -> Result<TcpListener, Error> {
    let ip = host.parse().map_err(|error| {
        Error::Bind(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid server.ip {host:?}: {error}"),
        ))
    })?;
    let addr = SocketAddr::new(ip, port);
    let socket = if addr.is_ipv4() {
        TcpSocket::new_v4()
    } else {
        TcpSocket::new_v6()
    }
    .map_err(Error::Bind)?;
    #[cfg(unix)]
    socket.set_reuseaddr(true).map_err(Error::Bind)?;
    socket.set_keepalive(true).map_err(Error::Bind)?;
    socket.bind(addr).map_err(Error::Bind)?;
    socket.listen(1024).map_err(Error::Bind)
}

async fn serve(
    running: Running,
    listener: TcpListener,
    token: CancellationToken,
) -> Result<(), Error> {
    let listener = listener.tap_io(|tcp| {
        if let Err(error) = tcp.set_nodelay(true) {
            eprintln!("TCP_NODELAY failed: {error}");
        }
    });
    let drain_token = token.clone();
    let serving = axum::serve(
        listener,
        running
            .router
            .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(token.cancelled_owned());
    let serve_result = tokio::select! {
        served = std::future::IntoFuture::into_future(serving) => served.map_err(Error::Serve),
        () = async move {
            drain_token.cancelled().await;
            tokio::time::sleep(HTTP_DRAIN_TIMEOUT).await;
        } => Ok(()),
    };
    running.shutdown.shutdown(BACKGROUND_DRAIN_TIMEOUT).await;
    serve_result
}

async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                if let Err(error) = result {
                    eprintln!("signal handler failed: {error}");
                }
            }
            _ = term.recv() => {}
        }
        return;
    }
    if let Err(error) = tokio::signal::ctrl_c().await {
        eprintln!("signal handler failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supervisor_restarts_and_quits_cleanly() {
        let runtime = runtime().expect("test runtime");
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("free port");
        let port = listener.local_addr().expect("local address").port();
        drop(listener);
        let root = std::env::temp_dir().join(format!(
            "koma-server-supervisor-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("scratch root");
        let mut settings = Overrides::new();
        settings.insert(
            format!("{}rootDir", suwayomi_config::PREFIX),
            root.to_string_lossy().into_owned(),
        );
        settings.insert(format!("{}port", suwayomi_config::PREFIX), port.to_string());
        settings.insert(
            format!("{}initialOpenInBrowserEnabled", suwayomi_config::PREFIX),
            "false".to_owned(),
        );
        let cleanup_root = root.clone();
        let (command_sender, command_receiver) = mpsc::unbounded_channel();
        let (event_sender, mut event_receiver) = mpsc::unbounded_channel();
        runtime.block_on(async move {
            let task = tokio::spawn(supervise(
                settings,
                root.clone(),
                command_receiver,
                Notifier::Test(event_sender),
                true,
            ));
            let first_port = next_running(&mut event_receiver).await;
            assert_eq!(first_port, port);
            assert_eq!(
                std::fs::read_to_string(root.join("active.port")).expect("active port"),
                port.to_string()
            );
            command_sender
                .send(ServerCommand::Restart)
                .expect("restart command");
            let second_port = next_running(&mut event_receiver).await;
            assert_eq!(second_port, port);
            assert_eq!(
                std::fs::read_to_string(root.join("active.port"))
                    .expect("active port after restart"),
                port.to_string()
            );
            let stream = tokio::net::TcpStream::connect(("127.0.0.1", second_port))
                .await
                .expect("connect to restarted server");
            drop(stream);
            command_sender
                .send(ServerCommand::Quit)
                .expect("quit command");
            task.await
                .expect("supervisor task")
                .expect("clean supervisor quit");
            assert!(!root.join("active.port").exists());
        });
        std::fs::remove_dir_all(cleanup_root).expect("cleanup scratch root");
    }

    async fn next_running(events: &mut UnboundedReceiver<ServerEvent>) -> u16 {
        loop {
            match events.recv().await {
                Some(ServerEvent::Running { port }) => return port,
                Some(ServerEvent::Failed { summary }) => panic!("server failed: {summary}"),
                Some(_) => {}
                None => panic!("supervisor ended before Running"),
            }
        }
    }
}
