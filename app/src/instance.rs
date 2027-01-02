use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use suwayomi_core::bootstrap::Overrides;

use crate::Error;

const ACTIVE_PORT_FILE: &str = "active.port";
const ACTIVE_PORT_TEMP: &str = "active.port.tmp";
const DEFAULT_PORT: u16 = 4567;

#[cfg(target_os = "windows")]
pub(crate) struct Primary {
    _lock: single_instance::SingleInstance,
}

#[cfg(not(target_os = "windows"))]
pub(crate) struct Primary;

pub(crate) enum Launch {
    Primary(Primary),
    #[cfg_attr(
        not(target_os = "windows"),
        expect(dead_code, reason = "only produced by the Windows mutex check")
    )]
    Secondary,
}

pub(crate) fn acquire(root: &Path) -> Result<Launch, Error> {
    let canonical = canonical_root(root)?;
    #[cfg(target_os = "windows")]
    {
        let name = mutex_name(&canonical);
        let lock = single_instance::SingleInstance::new(&name)
            .map_err(|error| Error::Instance(error.to_string()))?;
        if lock.is_single() {
            Ok(Launch::Primary(Primary { _lock: lock }))
        } else {
            Ok(Launch::Secondary)
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = canonical;
        Ok(Launch::Primary(Primary))
    }
}

pub(crate) fn canonical_root(root: &Path) -> Result<PathBuf, Error> {
    fs::create_dir_all(root).map_err(|error| {
        Error::Instance(format!(
            "creating data directory {}: {error}",
            root.display()
        ))
    })?;
    fs::canonicalize(root).map_err(|error| {
        Error::Instance(format!(
            "canonicalizing data directory {}: {error}",
            root.display()
        ))
    })
}

#[cfg(target_os = "windows")]
fn mutex_name(canonical: &Path) -> String {
    use std::fmt::Write as _;
    use std::os::windows::ffi::OsStrExt;

    use sha2::{Digest, Sha256};

    let mut bytes = Vec::new();
    for unit in canonical.as_os_str().encode_wide() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let digest = Sha256::digest(bytes);
    let mut hash = String::with_capacity(32);
    for byte in digest.iter().take(16) {
        if write!(hash, "{byte:02x}").is_err() {
            break;
        }
    }
    format!("Local\\koma-server-{hash}")
}

pub(crate) fn clear_active_port(root: &Path) {
    remove_active_port(root);
}

pub(crate) fn handoff(root: &Path, settings: &Overrides, open_browser: bool) {
    if !open_browser {
        return;
    }
    let port = read_active_port(root)
        .or_else(|| configured_port(root, settings))
        .unwrap_or(DEFAULT_PORT);
    let url = format!("http://127.0.0.1:{port}");
    if let Err(error) = open::that(&url) {
        crate::log_warning(root, &format!("Warning: failed to open {url}: {error}"));
    }
}

fn read_active_port(root: &Path) -> Option<u16> {
    let raw = fs::read_to_string(root.join(ACTIVE_PORT_FILE)).ok()?;
    parse_port(&raw)
}

fn parse_port(raw: &str) -> Option<u16> {
    raw.trim().parse::<u16>().ok().filter(|port| *port > 0)
}

fn configured_port(root: &Path, settings: &Overrides) -> Option<u16> {
    let key = format!("{}port", suwayomi_config::PREFIX);
    if let Some(port) = settings.get(&key).and_then(|raw| parse_port(raw)) {
        return Some(port);
    }
    let values = suwayomi_config::file_values(root).ok()?;
    values
        .get("port")
        .and_then(serde_json::Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port > 0)
}

pub(crate) struct ActivePort {
    root: PathBuf,
}

impl ActivePort {
    pub(crate) fn write(root: &Path, port: u16) -> Self {
        let temp = root.join(ACTIVE_PORT_TEMP);
        let target = root.join(ACTIVE_PORT_FILE);
        if let Err(error) =
            fs::write(&temp, port.to_string()).and_then(|()| fs::rename(&temp, &target))
        {
            if let Err(cleanup_error) = fs::remove_file(&temp) {
                crate::log_warning(
                    root,
                    &format!(
                        "Warning: failed to remove temporary active port file: {cleanup_error}"
                    ),
                );
            }
            crate::log_warning(
                root,
                &format!("Warning: failed to write active port file: {error}"),
            );
        }
        Self {
            root: root.to_owned(),
        }
    }
}

impl Drop for ActivePort {
    fn drop(&mut self) {
        remove_active_port(&self.root);
    }
}

fn remove_active_port(root: &Path) {
    if let Err(error) = fs::remove_file(root.join(ACTIVE_PORT_FILE))
        && error.kind() != io::ErrorKind::NotFound
    {
        crate::log_warning(
            root,
            &format!("Warning: failed to remove active port file: {error}"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "koma-instance-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&root).expect("scratch root");
        root
    }

    #[test]
    fn parses_only_valid_nonzero_ports() {
        assert_eq!(parse_port("4599"), Some(4599));
        assert_eq!(parse_port(" 4599\n"), Some(4599));
        assert_eq!(parse_port("0"), None);
        assert_eq!(parse_port("65536"), None);
        assert_eq!(parse_port("nope"), None);
    }

    #[test]
    fn active_port_precedes_override_config_and_default() {
        let root = temp_root("ports");
        fs::write(root.join("server.conf"), "server.port = 4601\n").expect("config");
        let mut overrides = Overrides::new();
        overrides.insert(
            format!("{}port", suwayomi_config::PREFIX),
            "4602".to_owned(),
        );
        assert_eq!(configured_port(&root, &overrides), Some(4602));
        assert_eq!(configured_port(&root, &Overrides::new()), Some(4601));
        fs::write(root.join(ACTIVE_PORT_FILE), "4603").expect("active port");
        assert_eq!(read_active_port(&root), Some(4603));
        fs::write(root.join(ACTIVE_PORT_FILE), "invalid").expect("bad active port");
        assert_eq!(read_active_port(&root), None);
        fs::remove_dir_all(root).expect("cleanup scratch root");
    }

    #[test]
    fn invalid_override_falls_back_to_config() {
        let root = temp_root("bad-override");
        fs::write(root.join("server.conf"), "server.port = 4601\n").expect("config");
        let mut overrides = Overrides::new();
        overrides.insert(format!("{}port", suwayomi_config::PREFIX), "bad".to_owned());
        assert_eq!(configured_port(&root, &overrides), Some(4601));
        fs::remove_dir_all(root).expect("cleanup scratch root");
    }

    #[test]
    fn active_port_file_is_removed_on_drop() {
        let root = temp_root("guard");
        let guard = ActivePort::write(&root, 4610);
        assert_eq!(
            fs::read_to_string(root.join(ACTIVE_PORT_FILE)).expect("written port"),
            "4610"
        );
        drop(guard);
        assert!(!root.join(ACTIVE_PORT_FILE).exists());
        fs::remove_dir_all(root).expect("cleanup scratch root");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_mutex_is_per_canonical_root_and_released_on_drop() {
        let root = temp_root("mutex");
        let other = temp_root("mutex-other");
        let first = acquire(&root).expect("first acquire");
        assert!(matches!(first, Launch::Primary(_)));
        let second = acquire(&root).expect("second acquire");
        assert!(matches!(second, Launch::Secondary));
        let independent = acquire(&other).expect("independent acquire");
        assert!(matches!(independent, Launch::Primary(_)));
        drop(second);
        assert!(matches!(
            acquire(&root).expect("still locked"),
            Launch::Secondary
        ));
        drop(first);
        let reacquired = acquire(&root).expect("reacquire");
        assert!(matches!(reacquired, Launch::Primary(_)));
        assert!(mutex_name(Path::new(r"C:\data")).starts_with("Local\\koma-server-"));
        assert_ne!(
            mutex_name(Path::new(r"C:\data")),
            mutex_name(Path::new(r"C:\other"))
        );
        drop(reacquired);
        drop(independent);
        fs::remove_dir_all(root).expect("cleanup scratch root");
        fs::remove_dir_all(other).expect("cleanup scratch root");
    }
}
