use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Mutex, MutexGuard};
use std::thread::JoinHandle;

use cookie_store::{CookieDomain, CookieExpiration, CookieStore, RawCookie};
use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};
use suwayomi_source_api::{Cookie, SourceError};
use url::Url;

#[derive(Default, Serialize, Deserialize)]
struct Snapshot {
    cookies: Vec<Cookie>,
    user_agents: HashMap<String, String>,
}

#[derive(Default)]
struct State {
    jar: CookieStore,
    agents: HashMap<String, String>,
}

enum PersistCommand {
    Save(Snapshot),
    SaveSync(Snapshot, SyncSender<Result<(), SourceError>>),
    Clear(SyncSender<Result<(), SourceError>>),
    Shutdown,
}

struct CookieSaver {
    tx: Sender<PersistCommand>,
    worker: Option<JoinHandle<()>>,
}

impl CookieSaver {
    fn spawn(path: PathBuf) -> Result<Self, SourceError> {
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("koma-cookie-saver".to_owned())
            .spawn(move || run_saver(&path, &rx))
            .map_err(error)?;
        Ok(Self {
            tx,
            worker: Some(worker),
        })
    }

    fn enqueue_save(&self, snapshot: Snapshot) {
        if self.tx.send(PersistCommand::Save(snapshot)).is_err() {
            eprintln!("cookie saver unavailable, changes were not queued");
        }
    }

    fn save_sync(&self, snapshot: Snapshot) -> Result<(), SourceError> {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        self.tx
            .send(PersistCommand::SaveSync(snapshot, ack_tx))
            .map_err(error)?;
        ack_rx.recv().map_err(error)?
    }

    fn clear_sync(&self) -> Result<(), SourceError> {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        self.tx.send(PersistCommand::Clear(ack_tx)).map_err(error)?;
        ack_rx.recv().map_err(error)?
    }
}

impl Drop for CookieSaver {
    fn drop(&mut self) {
        if self.tx.send(PersistCommand::Shutdown).is_err() {
            eprintln!("cookie saver stopped before shutdown");
        }
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            eprintln!("cookie persistence thread panicked");
        }
    }
}

fn write_snapshot(path: &Path, snapshot: &Snapshot) -> Result<(), SourceError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(error)?;
    let file = tempfile::NamedTempFile::new_in(parent).map_err(error)?;
    serde_json::to_writer(file.as_file(), snapshot).map_err(error)?;
    file.persist(path).map_err(error)?;
    Ok(())
}

fn remove_cookie_file(path: &Path) -> Result<(), SourceError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(error(err)),
    }
}

fn run_saver(path: &Path, rx: &Receiver<PersistCommand>) {
    let mut pending = rx.recv().ok();
    while let Some(cmd) = pending.take() {
        match cmd {
            PersistCommand::Save(mut latest) => loop {
                match rx.try_recv() {
                    Ok(PersistCommand::Save(newer)) => latest = newer,
                    Ok(other) => {
                        if matches!(other, PersistCommand::Clear(_)) {
                            pending = Some(other);
                            break;
                        }
                        if let Err(err) = write_snapshot(path, &latest) {
                            eprintln!("{err}");
                        }
                        pending = Some(other);
                        break;
                    }
                    Err(_) => {
                        if let Err(err) = write_snapshot(path, &latest) {
                            eprintln!("{err}");
                        }
                        pending = rx.recv().ok();
                        break;
                    }
                }
            },
            PersistCommand::SaveSync(snapshot, ack) => {
                if let Err(mpsc::SendError(Err(error))) = ack.send(write_snapshot(path, &snapshot))
                {
                    eprintln!("cookie persistence failed: {error}");
                }
                pending = rx.recv().ok();
            }
            PersistCommand::Clear(ack) => {
                if let Err(mpsc::SendError(Err(error))) = ack.send(remove_cookie_file(path)) {
                    eprintln!("cookie persistence failed: {error}");
                }
                pending = rx.recv().ok();
            }
            PersistCommand::Shutdown => break,
        }
    }
}

tokio::task_local! {
    static REQUEST_GENERATION: u64;
}

pub(super) struct Store {
    generation: AtomicU64,
    state: Mutex<State>,
    saver: Option<CookieSaver>,
}

fn error(err: impl std::fmt::Display) -> SourceError {
    SourceError::Other(format!("Cookie store: {err}"))
}

fn export(cookie: &cookie_store::Cookie<'_>) -> Cookie {
    Cookie {
        name: cookie.name().to_owned(),
        value: cookie.value().to_owned(),
        domain: match &cookie.domain {
            CookieDomain::Suffix(host) => format!(".{host}"),
            CookieDomain::HostOnly(host) => host.clone(),
            CookieDomain::NotPresent | CookieDomain::Empty => String::new(),
        },
        path: String::from(&cookie.path),
        secure: cookie.secure().unwrap_or_default(),
        http_only: cookie.http_only().unwrap_or_default(),
        expires: match cookie.expires {
            CookieExpiration::AtUtc(time) => Some(time.unix_timestamp()),
            CookieExpiration::SessionEnd => None,
        },
    }
}

impl State {
    fn import(&mut self, cookies: &[Cookie]) -> Result<(), SourceError> {
        for cookie in cookies {
            let host = cookie.domain.trim_start_matches('.');
            if cookie
                .expires
                .is_some_and(|time| time <= chrono::Utc::now().timestamp())
            {
                self.jar.remove(host, &cookie.path, &cookie.name);
                continue;
            }
            let url = Url::parse(&format!("https://{host}/")).map_err(error)?;
            let mut raw = RawCookie::build((cookie.name.clone(), cookie.value.clone()))
                .path(cookie.path.clone())
                .secure(cookie.secure)
                .http_only(cookie.http_only);
            if cookie.domain.starts_with('.') {
                raw = raw.domain(host.to_owned());
            }
            if let Some(time) = cookie.expires {
                raw = raw.expires(
                    cookie::time::OffsetDateTime::from_unix_timestamp(time).map_err(error)?,
                );
            }
            self.jar.insert_raw(&raw.build(), &url).map_err(error)?;
        }
        Ok(())
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            cookies: self.jar.iter_unexpired().map(export).collect(),
            user_agents: self.agents.clone(),
        }
    }
}

impl Store {
    pub(crate) fn load(path: Option<PathBuf>) -> Result<Self, SourceError> {
        let mut state = State::default();
        if let Some(path) = &path {
            match std::fs::read(path) {
                Ok(bytes) => {
                    let snapshot: Snapshot = serde_json::from_slice(&bytes).map_err(error)?;
                    state.import(&snapshot.cookies)?;
                    state.agents = snapshot.user_agents;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(error(e)),
            }
        }
        let saver = match path {
            Some(path) => Some(CookieSaver::spawn(path)?),
            None => None,
        };
        Ok(Self {
            generation: AtomicU64::default(),
            state: Mutex::new(state),
            saver,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub(crate) async fn during_request<F: Future>(&self, request: F) -> F::Output {
        REQUEST_GENERATION.scope(self.generation(), request).await
    }

    fn stale(&self) -> bool {
        REQUEST_GENERATION
            .try_with(|generation| *generation != self.generation())
            .unwrap_or(false)
    }

    pub(crate) fn export(&self, url: Option<&Url>) -> Vec<Cookie> {
        self.lock()
            .jar
            .iter_unexpired()
            .filter(|cookie| url.is_none_or(|url| cookie.matches(url)))
            .map(export)
            .collect()
    }

    pub(crate) fn import(&self, generation: u64, cookies: &[Cookie]) -> Result<(), SourceError> {
        let snapshot = {
            let mut state = self.lock();
            if self.generation() != generation {
                return Ok(());
            }
            state.import(cookies)?;
            let snapshot = self.saver.as_ref().map(|_| state.snapshot());
            drop(state);
            snapshot
        };
        if let (Some(saver), Some(snapshot)) = (&self.saver, snapshot) {
            saver.save_sync(snapshot)?;
        }
        Ok(())
    }

    pub(crate) fn agent(&self, host: &str) -> Option<String> {
        self.lock().agents.get(host).cloned()
    }

    pub(crate) fn set_agent(
        &self,
        generation: u64,
        host: &str,
        agent: &str,
        overwrite: bool,
    ) -> Result<(), SourceError> {
        if agent.is_empty() {
            return Ok(());
        }
        HeaderValue::from_str(agent).map_err(error)?;
        let host = host.to_ascii_lowercase();
        let snapshot = {
            let mut state = self.lock();
            if self.generation() != generation
                || self.stale()
                || state
                    .agents
                    .get(&host)
                    .is_some_and(|value| !overwrite || value == agent)
            {
                return Ok(());
            }
            if state.agents.len() >= 512
                && !state.agents.contains_key(&host)
                && let Some(key) = state.agents.keys().next().cloned()
            {
                state.agents.remove(&key);
            }
            state.agents.insert(host, agent.to_owned());
            let snapshot = self.saver.as_ref().map(|_| state.snapshot());
            drop(state);
            snapshot
        };
        if let (Some(saver), Some(snapshot)) = (&self.saver, snapshot) {
            saver.save_sync(snapshot)?;
        }
        Ok(())
    }

    pub(crate) fn clear(&self) -> Result<(), SourceError> {
        {
            let mut state = self.lock();
            self.generation.fetch_add(1, Ordering::AcqRel);
            *state = State::default();
        }
        if let Some(saver) = &self.saver {
            saver.clear_sync()?;
        }
        Ok(())
    }

    pub(crate) fn add_cookie_str(&self, cookie: &str, url: &Url) {
        if let Ok(value) = HeaderValue::from_str(cookie) {
            reqwest::cookie::CookieStore::set_cookies(self, &mut std::iter::once(&value), url);
        }
    }
}

impl reqwest::cookie::CookieStore for Store {
    fn set_cookies(&self, headers: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        let snapshot = {
            let mut state = self.lock();
            if self.stale() {
                return;
            }
            let mut parsed = false;
            for header in headers {
                if let Ok(value) = std::str::from_utf8(header.as_bytes())
                    && state.jar.parse(value, url).is_ok()
                {
                    parsed = true;
                }
            }
            if !parsed {
                return;
            }
            let snapshot = self.saver.as_ref().map(|_| state.snapshot());
            drop(state);
            snapshot
        };
        if let (Some(saver), Some(snapshot)) = (&self.saver, snapshot) {
            saver.enqueue_save(snapshot);
        }
    }

    fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        let mut value = String::new();
        for (name, content) in self.lock().jar.get_request_values(url) {
            if !value.is_empty() {
                value.push_str("; ");
            }
            write!(value, "{name}={content}").ok()?;
        }
        if value.is_empty() {
            return None;
        }
        HeaderValue::from_str(&value).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn async_cookie_saves_flush_on_drop_and_clear_removes_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cookies.json");
        let url = Url::parse("https://example.org/").unwrap();
        {
            let store = Store::load(Some(path.clone())).unwrap();
            store.add_cookie_str("sid=abc123; Path=/", &url);
        }
        let reloaded = Store::load(Some(path.clone())).unwrap();
        assert_eq!(reloaded.export(Some(&url)).len(), 1);
        reloaded.clear().unwrap();
        assert!(!path.exists());
    }
}
