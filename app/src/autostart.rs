use std::path::Path;

use sha2::{Digest, Sha256};

#[cfg(target_os = "windows")]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

pub(crate) fn entry_name(canonical_root: &Path) -> String {
    use std::fmt::Write as _;

    let digest = Sha256::digest(canonical_root.to_string_lossy().as_bytes());
    let mut hash = String::with_capacity(16);
    for byte in digest.iter().take(8) {
        if write!(hash, "{byte:02x}").is_err() {
            break;
        }
    }
    format!("Koma Server ({hash})")
}

fn quote_arg(arg: &str) -> String {
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => {
                backslashes += 1;
                quoted.push('\\');
            }
            '"' => {
                for _ in 0..backslashes {
                    quoted.push('\\');
                }
                backslashes = 0;
                quoted.push('\\');
                quoted.push('"');
            }
            other => {
                backslashes = 0;
                quoted.push(other);
            }
        }
    }
    for _ in 0..backslashes {
        quoted.push('\\');
    }
    quoted.push('"');
    quoted
}

pub(crate) fn command_line(exe: &Path, data_dir: Option<&Path>) -> String {
    let mut command = format!("{} --autostart", quote_arg(&exe.to_string_lossy()));
    if let Some(data_dir) = data_dir {
        command.push_str(" --data-dir ");
        command.push_str(&quote_arg(&data_dir.to_string_lossy()));
    }
    command
}

#[cfg(target_os = "windows")]
pub(crate) fn checked_state(root: &Path, data_dir: Option<&Path>) -> std::io::Result<bool> {
    let canonical = crate::instance::canonical_root(root)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let name = entry_name(&canonical);
    let Some(existing) = read_entry(&name)? else {
        return Ok(false);
    };
    let command = command_for_current_exe(data_dir)?;
    if existing != command {
        write_entry(&name, &command)?;
    }
    Ok(true)
}

#[cfg(target_os = "windows")]
pub(crate) fn toggle(root: &Path, data_dir: Option<&Path>) -> std::io::Result<bool> {
    let canonical = crate::instance::canonical_root(root)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let name = entry_name(&canonical);
    if read_entry(&name)?.is_some() {
        delete_entry(&name)?;
        return Ok(false);
    }
    let command = command_for_current_exe(data_dir)?;
    write_entry(&name, &command)?;
    Ok(true)
}

#[cfg(target_os = "windows")]
fn command_for_current_exe(data_dir: Option<&Path>) -> std::io::Result<String> {
    let exe = std::env::current_exe()?;
    Ok(command_line(&exe, data_dir))
}

#[cfg(target_os = "windows")]
fn open_run_key() -> std::io::Result<Option<winreg::RegKey>> {
    use winreg::enums::{KEY_READ, KEY_SET_VALUE};

    match winreg::HKCU.open_subkey_with_flags(RUN_KEY, KEY_READ | KEY_SET_VALUE) {
        Ok(key) => Ok(Some(key)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(target_os = "windows")]
fn read_entry(name: &str) -> std::io::Result<Option<String>> {
    let Some(key) = open_run_key()? else {
        return Ok(None);
    };
    match key.get_value::<String, _>(name) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(target_os = "windows")]
fn write_entry(name: &str, command: &str) -> std::io::Result<()> {
    use winreg::enums::{KEY_READ, KEY_WRITE};

    let (key, _) = winreg::HKCU.create_subkey_with_flags(RUN_KEY, KEY_READ | KEY_WRITE)?;
    key.set_value(name, &command.to_owned())
}

#[cfg(target_os = "windows")]
fn delete_entry(name: &str) -> std::io::Result<()> {
    let Some(key) = open_run_key()? else {
        return Ok(());
    };
    match key.delete_value(name) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_name_is_stable_and_unique_per_root() {
        let first = entry_name(Path::new(r"C:\Data\Koma"));
        let same = entry_name(Path::new(r"C:\Data\Koma"));
        let other = entry_name(Path::new(r"C:\Data\Other"));
        assert_eq!(first, same);
        assert_ne!(first, other);
        assert!(first.starts_with("Koma Server ("));
        assert!(first.ends_with(')'));
        let hash = first
            .strip_prefix("Koma Server (")
            .and_then(|value| value.strip_suffix(')'))
            .expect("entry hash");
        assert_eq!(hash.len(), 16);
        assert!(hash.chars().all(|ch| ch.is_ascii_hexdigit()));
    }

    #[test]
    fn command_line_quotes_exe_and_optional_data_dir() {
        let exe = Path::new(r"C:\Program Files\Koma\koma-server.exe");
        assert_eq!(
            command_line(exe, None),
            r#""C:\Program Files\Koma\koma-server.exe" --autostart"#
        );
        let dir = Path::new(r"D:\My Data\Koma");
        assert_eq!(
            command_line(exe, Some(dir)),
            r#""C:\Program Files\Koma\koma-server.exe" --autostart --data-dir "D:\My Data\Koma""#
        );
    }

    #[test]
    fn quote_arg_handles_quotes_and_trailing_backslashes() {
        assert_eq!(quote_arg("plain"), r#""plain""#);
        assert_eq!(quote_arg("a b"), r#""a b""#);
        assert_eq!(quote_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_arg(r"C:\dir\"), r#""C:\dir\\""#);
    }
}
