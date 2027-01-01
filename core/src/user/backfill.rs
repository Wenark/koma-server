use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::db::Connection;
use serde_json::Value;

use super::settings;
use super::{Error, Result};

pub const USER_SETTINGS_BACKFILL_FILENAME: &str = "userSettingsBackfill.json";

fn backfill_file(dir: &Path) -> PathBuf {
    dir.join(USER_SETTINGS_BACKFILL_FILENAME)
}

pub fn save_user_settings_backfill_file(
    dir: &Path,
    config: &BTreeMap<String, Value>,
) -> Result<()> {
    let mut entries = BTreeMap::new();
    for setting in settings::all().values() {
        let Some(value) = config.get(setting.key) else {
            continue;
        };
        let Ok(converted) = settings::convert_from_config(setting, value) else {
            continue;
        };
        if let Ok(encoded) = settings::encode(setting, &converted) {
            entries.insert(setting.key.to_owned(), encoded);
        }
    }
    let rendered = serde_json::to_string(&entries).map_err(|e| Error::Decode(e.to_string()))?;
    let file = backfill_file(dir);
    crate::util::fs::write_atomic(&file, rendered.as_bytes())?;
    Ok(())
}

pub async fn apply_user_settings_backfill_file(dir: &Path, conn: &Connection) -> Result<()> {
    let file = backfill_file(dir);
    let text = match tokio::fs::read_to_string(&file).await {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let values = serde_json::from_str::<BTreeMap<String, Value>>(&text)
        .map_err(|error| Error::Decode(error.to_string()))?;
    let mut updates = Vec::new();
    for (key, value) in &values {
        let Some(setting) = settings::get(key) else {
            continue;
        };
        let raw = raw_value(value);
        let decoded = settings::decode(setting, &raw)?;
        if decoded != setting.default_value() {
            updates.push((setting, decoded));
        }
    }
    if !updates.is_empty() {
        crate::db::in_scope(conn, async |conn| {
            for (setting, decoded) in &updates {
                settings::set(conn, 1, setting, decoded).await?;
            }
            Ok::<(), Error>(())
        })
        .await?;
    }
    tokio::fs::remove_file(&file).await?;
    Ok(())
}

fn raw_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".to_owned(),
        other @ (Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_)) => {
            other.to_string()
        }
    }
}
