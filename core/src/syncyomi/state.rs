use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::Error;
use super::protocol::{Capabilities, DeletionItem};
use crate::shared_prefs::SharedPrefs;

pub const SYNC_SCHEMA: i32 = 1;

const PREF_DEVICE_ID: &str = "device_id";
const PREF_CURSOR: &str = "sync_cursor";
const PREF_ETAG: &str = "last_sync_etag";
const PREF_LAST_SYNC_TIMESTAMP: &str = "last_sync_timestamp";
const PREF_LAST_SCHEDULED_SYNC: &str = "last_scheduled_sync";
const PREF_LAST_PUSHED_AT: &str = "last_pushed_at";
const PREF_LAST_FULL_SYNC: &str = "last_full_sync";
const PREF_FULL_REQUESTED: &str = "full_sync_requested";
const PREF_SYNC_SCHEMA: &str = "sync_schema";
const PREF_V2_PROBED_HOST: &str = "v2_probed_host";
const PREF_V2_SUPPORTED: &str = "server_supports_v2";
const PREF_V2_CAPABILITIES: &str = "v2_capabilities";
const PREF_ENDPOINT_FINGERPRINT: &str = "sync_endpoint_fingerprint";
const PREF_PENDING_DELETED_CATEGORIES: &str = "pending_deleted_category_uids";
const PREF_PENDING_DELETED_CHAPTERS_LEGACY: &str = "pending_deleted_chapter_keys";
const PREF_PENDING_DELETED_CHAPTERS: &str = "pending_deleted_chapters_timed";
const PREF_PENDING_DELETED_TRACKERS: &str = "pending_deleted_trackers";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedDeletion {
    pub key: String,
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbedProtocol {
    V2(Capabilities),
    V1,
}

#[derive(Clone, Copy, Debug)]
pub struct V2Commit<'a> {
    pub cursor: i64,
    pub full_requested: bool,
    pub full_sync_start_ms: Option<i64>,
    pub sent_deleted_categories: &'a [String],
    pub now_ms: i64,
    pub pushed_at_secs: i64,
    pub mark_schema: bool,
}

pub struct SyncPrefsStore {
    prefs: Mutex<SharedPrefs>,
}

impl SyncPrefsStore {
    pub fn open(path: PathBuf) -> Result<Self, Error> {
        let prefs = SharedPrefs::open(path)?;
        Ok(Self {
            prefs: Mutex::new(prefs),
        })
    }

    fn read_prefs<T>(&self, action: impl FnOnce(&SharedPrefs) -> T) -> T {
        let guard = self.prefs.lock().unwrap_or_else(PoisonError::into_inner);
        action(&guard)
    }

    fn update_prefs<T>(
        &self,
        action: impl FnOnce(&mut SharedPrefs) -> Result<(bool, T), Error>,
    ) -> Result<T, Error> {
        let mut guard = self.prefs.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = guard.clone();
        let (should_save, output) = action(&mut next)?;
        if should_save {
            Self::save_locked(&mut next)?;
            *guard = next;
        }
        Ok(output)
    }

    fn save_locked(prefs: &mut SharedPrefs) -> Result<(), Error> {
        prefs.save().map_err(Error::Io)
    }

    pub fn device_id(&self, user_id: i32) -> Result<String, Error> {
        self.update_prefs(|prefs| {
            let key = user_key(PREF_DEVICE_ID, user_id);
            if let Some(existing) = prefs.get(&key).filter(|value| !value.trim().is_empty()) {
                return Ok((false, existing.to_owned()));
            }
            let generated = uuid::Uuid::new_v4().to_string();
            prefs.set(&key, generated.clone());
            Ok((true, generated))
        })
    }

    pub fn ensure_endpoint(
        &self,
        user_id: i32,
        normalized_host: &str,
        api_key: &str,
    ) -> Result<bool, Error> {
        let fingerprint = endpoint_fingerprint(normalized_host, api_key);
        self.update_prefs(|prefs| {
            let fp_key = user_key(PREF_ENDPOINT_FINGERPRINT, user_id);
            let probed_key = user_key(PREF_V2_PROBED_HOST, user_id);
            let stored_fp = prefs.get(&fp_key).map(str::to_owned);
            let stored_host = prefs.get(&probed_key).map(str::to_owned);

            let changed = match stored_fp.as_deref() {
                Some(existing) => existing != fingerprint,
                None => stored_host
                    .as_deref()
                    .is_some_and(|host| normalize_stored_host(host) != normalized_host),
            };

            if changed {
                reset_endpoint_state_locked(prefs, user_id);
            }
            let dirty = changed | prefs.set(&fp_key, fingerprint);
            Ok((dirty, changed))
        })
    }

    #[must_use]
    pub fn probed_protocol(&self, user_id: i32, normalized_host: &str) -> Option<ProbedProtocol> {
        self.read_prefs(|prefs| {
            let probed_host = prefs.get(&user_key(PREF_V2_PROBED_HOST, user_id))?;
            if normalize_stored_host(probed_host) != normalized_host {
                return None;
            }
            let supported = prefs
                .get(&user_key(PREF_V2_SUPPORTED, user_id))
                .is_some_and(|value| value.eq_ignore_ascii_case("true"));
            if !supported {
                return Some(ProbedProtocol::V1);
            }
            let raw_caps = prefs.get(&user_key(PREF_V2_CAPABILITIES, user_id))?;
            let caps = serde_json::from_str::<Capabilities>(raw_caps).ok()?;
            Some(ProbedProtocol::V2(caps))
        })
    }

    pub fn save_probed_protocol(
        &self,
        user_id: i32,
        normalized_host: &str,
        protocol: &ProbedProtocol,
    ) -> Result<(), Error> {
        self.update_prefs(|prefs| {
            prefs.set(
                &user_key(PREF_V2_PROBED_HOST, user_id),
                normalized_host.to_owned(),
            );
            match protocol {
                ProbedProtocol::V1 => {
                    prefs.set(&user_key(PREF_V2_SUPPORTED, user_id), "false".to_owned());
                    prefs.remove(&user_key(PREF_V2_CAPABILITIES, user_id));
                }
                ProbedProtocol::V2(caps) => {
                    prefs.set(&user_key(PREF_V2_SUPPORTED, user_id), "true".to_owned());
                    let json = serde_json::to_string(caps)?;
                    prefs.set(&user_key(PREF_V2_CAPABILITIES, user_id), json);
                }
            }
            Ok((true, ()))
        })
    }

    #[must_use]
    pub fn sync_cursor(&self, user_id: i32) -> i64 {
        self.stored_i64(PREF_CURSOR, user_id)
    }

    #[must_use]
    pub fn last_etag(&self, user_id: i32) -> String {
        self.read_prefs(|prefs| {
            prefs
                .get(&user_key(PREF_ETAG, user_id))
                .unwrap_or("")
                .to_owned()
        })
    }

    #[must_use]
    pub fn last_sync_timestamp_ms(&self, user_id: i32) -> i64 {
        self.stored_i64(PREF_LAST_SYNC_TIMESTAMP, user_id)
    }

    #[must_use]
    pub fn last_pushed_at(&self, user_id: i32) -> i64 {
        self.stored_i64(PREF_LAST_PUSHED_AT, user_id)
    }

    #[must_use]
    pub fn last_full_sync_ms(&self, user_id: i32) -> i64 {
        self.stored_i64(PREF_LAST_FULL_SYNC, user_id)
    }

    #[must_use]
    pub fn full_sync_requested(&self, user_id: i32) -> bool {
        self.read_prefs(|prefs| {
            prefs
                .get(&user_key(PREF_FULL_REQUESTED, user_id))
                .is_some_and(|value| value.eq_ignore_ascii_case("true"))
        })
    }

    #[must_use]
    pub fn sync_schema(&self, user_id: i32) -> i32 {
        self.read_prefs(|prefs| {
            prefs
                .get(&user_key(PREF_SYNC_SCHEMA, user_id))
                .and_then(|value| value.parse::<i32>().ok())
                .unwrap_or(0)
        })
    }

    #[must_use]
    pub fn last_scheduled_sync_ms(&self, user_id: i32) -> Option<i64> {
        let value = self.stored_i64(PREF_LAST_SCHEDULED_SYNC, user_id);
        (value > 0).then_some(value)
    }

    pub fn set_last_scheduled_sync_ms(&self, user_id: i32, timestamp_ms: i64) -> Result<(), Error> {
        self.update_prefs(|prefs| {
            let dirty = prefs.set(
                &user_key(PREF_LAST_SCHEDULED_SYNC, user_id),
                timestamp_ms.to_string(),
            );
            Ok((dirty, ()))
        })
    }

    pub fn clear_last_scheduled_sync(&self, user_id: i32) -> Result<(), Error> {
        self.update_prefs(|prefs| {
            let dirty = prefs.remove(&user_key(PREF_LAST_SCHEDULED_SYNC, user_id));
            Ok((dirty, ()))
        })
    }

    pub fn commit_v2_success(&self, user_id: i32, commit: &V2Commit<'_>) -> Result<(), Error> {
        self.update_prefs(|prefs| {
            prefs.set(&user_key(PREF_CURSOR, user_id), commit.cursor.to_string());
            prefs.set(
                &user_key(PREF_FULL_REQUESTED, user_id),
                commit.full_requested.to_string(),
            );
            if let Some(start_ms) = commit.full_sync_start_ms {
                prefs.set(
                    &user_key(PREF_LAST_FULL_SYNC, user_id),
                    start_ms.to_string(),
                );
            }
            if !commit.sent_deleted_categories.is_empty() {
                let mut pending = read_string_set_locked_checked(
                    prefs,
                    &user_key(PREF_PENDING_DELETED_CATEGORIES, user_id),
                )?;
                for uid in commit.sent_deleted_categories {
                    pending.remove(uid);
                }
                write_string_set_locked(
                    prefs,
                    &user_key(PREF_PENDING_DELETED_CATEGORIES, user_id),
                    &pending,
                )?;
            }
            prefs.set(
                &user_key(PREF_LAST_SYNC_TIMESTAMP, user_id),
                commit.now_ms.to_string(),
            );
            prefs.set(
                &user_key(PREF_LAST_PUSHED_AT, user_id),
                commit.pushed_at_secs.to_string(),
            );
            if commit.mark_schema {
                prefs.set(
                    &user_key(PREF_SYNC_SCHEMA, user_id),
                    SYNC_SCHEMA.to_string(),
                );
            }
            Ok((true, ()))
        })
    }

    pub fn commit_v1_success(
        &self,
        user_id: i32,
        etag: Option<&str>,
        now_ms: i64,
        pushed_at_secs: i64,
        mark_schema: bool,
    ) -> Result<(), Error> {
        self.update_prefs(|prefs| {
            if let Some(value) = etag.filter(|value| !value.is_empty()) {
                prefs.set(&user_key(PREF_ETAG, user_id), value.to_owned());
            }
            prefs.set(
                &user_key(PREF_LAST_SYNC_TIMESTAMP, user_id),
                now_ms.to_string(),
            );
            prefs.set(
                &user_key(PREF_LAST_PUSHED_AT, user_id),
                pushed_at_secs.to_string(),
            );
            if mark_schema {
                prefs.set(
                    &user_key(PREF_SYNC_SCHEMA, user_id),
                    SYNC_SCHEMA.to_string(),
                );
            }
            Ok((true, ()))
        })
    }

    pub fn remember_deleted_category(&self, user_id: i32, uid: i64) -> Result<(), Error> {
        if uid == 0 {
            return Ok(());
        }
        self.update_prefs(|prefs| {
            let key = user_key(PREF_PENDING_DELETED_CATEGORIES, user_id);
            let mut set = read_string_set_locked_checked(prefs, &key)?;
            let changed = set.insert(uid.to_string());
            if changed {
                write_string_set_locked(prefs, &key, &set)?;
            }
            Ok((changed, ()))
        })
    }

    #[must_use]
    pub fn pending_deleted_categories(&self, user_id: i32) -> Vec<String> {
        self.read_prefs(|prefs| {
            let key = user_key(PREF_PENDING_DELETED_CATEGORIES, user_id);
            match read_string_set_locked_checked(prefs, &key) {
                Ok(set) => set.into_iter().collect(),
                Err(error) => {
                    eprintln!("Warning: malformed SyncYomi state at {key}: {error}");
                    Vec::new()
                }
            }
        })
    }

    pub fn record_chapter_list_change(
        &self,
        user_id: i32,
        removed_keys: &[String],
        added_keys: &[String],
        at_secs: i64,
    ) -> Result<(), Error> {
        if removed_keys.is_empty() && added_keys.is_empty() {
            return Ok(());
        }
        self.update_prefs(|prefs| {
            let mut map = read_timed_chapters_locked_checked(prefs, user_id)?;
            let mut changed = false;
            for key in removed_keys {
                let entry = map.entry(key.clone()).or_insert(0);
                if *entry < at_secs || *entry == 0 {
                    *entry = at_secs;
                    changed = true;
                }
            }
            for key in added_keys {
                if map.remove(key).is_some() {
                    changed = true;
                }
            }
            if changed {
                write_timed_chapters_locked(prefs, user_id, &map)?;
            }
            Ok((changed, ()))
        })
    }

    #[must_use]
    pub fn pending_deleted_chapters(&self, user_id: i32) -> Vec<DeletionItem> {
        self.read_prefs(|prefs| match read_timed_chapters_locked_checked(prefs, user_id) {
            Ok(map) => map
                .into_iter()
                .map(|(key, at)| DeletionItem {
                    kind: "chapter".to_owned(),
                    key,
                    at,
                })
                .collect(),
            Err(error) => {
                eprintln!(
                    "Warning: malformed SyncYomi chapter deletion state for user {user_id}: {error}"
                );
                Vec::new()
            }
        })
    }

    pub fn clear_deleted_chapters(&self, user_id: i32, sent: &[DeletionItem]) -> Result<(), Error> {
        if sent.is_empty() {
            return Ok(());
        }
        self.update_prefs(|prefs| {
            let mut map = read_timed_chapters_locked_checked(prefs, user_id)?;
            let mut changed = false;
            for item in sent {
                if let Some(&current_at) = map.get(&item.key)
                    && current_at <= item.at
                {
                    map.remove(&item.key);
                    changed = true;
                }
            }
            if changed {
                write_timed_chapters_locked(prefs, user_id, &map)?;
            }
            Ok((changed, ()))
        })
    }

    pub fn remember_tracker_unlink(
        &self,
        user_id: i32,
        unlink_key: String,
        at_secs: i64,
    ) -> Result<(), Error> {
        self.update_prefs(|prefs| {
            let key = user_key(PREF_PENDING_DELETED_TRACKERS, user_id);
            let mut map = read_timed_map_locked_checked(prefs, &key)?;
            map.insert(unlink_key, at_secs);
            write_timed_map_locked(prefs, &key, &map)?;
            Ok((true, ()))
        })
    }

    pub fn cancel_tracker_unlink(&self, user_id: i32, unlink_key: &str) -> Result<(), Error> {
        self.update_prefs(|prefs| {
            let key = user_key(PREF_PENDING_DELETED_TRACKERS, user_id);
            let mut map = read_timed_map_locked_checked(prefs, &key)?;
            let changed = map.remove(unlink_key).is_some();
            if changed {
                write_timed_map_locked(prefs, &key, &map)?;
            }
            Ok((changed, ()))
        })
    }

    #[must_use]
    pub fn pending_tracker_unlinks(&self, user_id: i32) -> Vec<DeletionItem> {
        self.read_prefs(|prefs| {
            let key = user_key(PREF_PENDING_DELETED_TRACKERS, user_id);
            match read_timed_map_locked_checked(prefs, &key) {
                Ok(map) => map
                    .into_iter()
                    .map(|(key, at)| DeletionItem {
                        kind: "tracking".to_owned(),
                        key,
                        at,
                    })
                    .collect(),
                Err(error) => {
                    eprintln!("Warning: malformed SyncYomi state at {key}: {error}");
                    Vec::new()
                }
            }
        })
    }

    pub fn clear_tracker_unlinks(&self, user_id: i32, sent: &[DeletionItem]) -> Result<(), Error> {
        if sent.is_empty() {
            return Ok(());
        }
        self.update_prefs(|prefs| {
            let pref_key = user_key(PREF_PENDING_DELETED_TRACKERS, user_id);
            let mut map = read_timed_map_locked_checked(prefs, &pref_key)?;
            let mut changed = false;
            for item in sent {
                if let Some(&current_at) = map.get(&item.key)
                    && current_at <= item.at
                {
                    map.remove(&item.key);
                    changed = true;
                }
            }
            if changed {
                write_timed_map_locked(prefs, &pref_key, &map)?;
            }
            Ok((changed, ()))
        })
    }

    pub fn remove_user(&self, user_id: i32) -> Result<(), Error> {
        self.update_prefs(|prefs| {
            reset_endpoint_state_locked(prefs, user_id);
            prefs.remove(&user_key(PREF_DEVICE_ID, user_id));
            prefs.remove(&user_key(PREF_LAST_SCHEDULED_SYNC, user_id));
            prefs.remove(&user_key(PREF_SYNC_SCHEMA, user_id));
            prefs.remove(&user_key(PREF_ENDPOINT_FINGERPRINT, user_id));
            Ok((true, ()))
        })
    }

    fn stored_i64(&self, prefix: &str, user_id: i32) -> i64 {
        self.read_prefs(|prefs| {
            prefs
                .get(&user_key(prefix, user_id))
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(0)
        })
    }
}

fn user_key(prefix: &str, user_id: i32) -> String {
    format!("{prefix}_{user_id}")
}

fn normalize_stored_host(host: &str) -> &str {
    host.trim().trim_end_matches('/')
}

fn endpoint_fingerprint(normalized_host: &str, api_key: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hasher = Sha256::new();
    hasher.update(normalized_host.as_bytes());
    hasher.update(b"\0");
    hasher.update(api_key.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

fn reset_endpoint_state_locked(prefs: &mut SharedPrefs, user_id: i32) {
    for prefix in [
        PREF_CURSOR,
        PREF_ETAG,
        PREF_LAST_SYNC_TIMESTAMP,
        PREF_LAST_PUSHED_AT,
        PREF_LAST_FULL_SYNC,
        PREF_FULL_REQUESTED,
        PREF_V2_PROBED_HOST,
        PREF_V2_SUPPORTED,
        PREF_V2_CAPABILITIES,
        PREF_PENDING_DELETED_CATEGORIES,
        PREF_PENDING_DELETED_CHAPTERS_LEGACY,
        PREF_PENDING_DELETED_CHAPTERS,
        PREF_PENDING_DELETED_TRACKERS,
    ] {
        prefs.remove(&user_key(prefix, user_id));
    }
}

fn read_string_set_locked_checked(
    prefs: &SharedPrefs,
    key: &str,
) -> Result<BTreeSet<String>, Error> {
    let Some(raw) = prefs.get(key) else {
        return Ok(BTreeSet::new());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(BTreeSet::new());
    }
    if trimmed.starts_with('[') {
        let items = serde_json::from_str::<Vec<String>>(trimmed)
            .map_err(|error| Error::Storage(format!("malformed string set in {key}: {error}")))?;
        return Ok(items
            .into_iter()
            .filter(|item| !item.trim().is_empty())
            .collect());
    }
    Ok(trimmed
        .split([',', '\n'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect())
}

fn write_string_set_locked(
    prefs: &mut SharedPrefs,
    key: &str,
    values: &BTreeSet<String>,
) -> Result<(), Error> {
    if values.is_empty() {
        prefs.remove(key);
    } else {
        let items: Vec<&String> = values.iter().collect();
        prefs.set(key, serde_json::to_string(&items)?);
    }
    Ok(())
}

fn read_timed_map_locked_checked(
    prefs: &SharedPrefs,
    key: &str,
) -> Result<BTreeMap<String, i64>, Error> {
    let Some(raw) = prefs.get(key) else {
        return Ok(BTreeMap::new());
    };
    if raw.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let entries = serde_json::from_str::<Vec<TimedDeletion>>(raw)
        .map_err(|error| Error::Storage(format!("malformed timed deletions in {key}: {error}")))?;
    Ok(entries
        .into_iter()
        .map(|entry| (entry.key, entry.at))
        .collect())
}

fn write_timed_map_locked(
    prefs: &mut SharedPrefs,
    key: &str,
    values: &BTreeMap<String, i64>,
) -> Result<(), Error> {
    if values.is_empty() {
        prefs.remove(key);
    } else {
        let entries: Vec<TimedDeletion> = values
            .iter()
            .map(|(k, &at)| TimedDeletion { key: k.clone(), at })
            .collect();
        prefs.set(key, serde_json::to_string(&entries)?);
    }
    Ok(())
}

fn read_timed_chapters_locked_checked(
    prefs: &SharedPrefs,
    user_id: i32,
) -> Result<BTreeMap<String, i64>, Error> {
    let mut map =
        read_timed_map_locked_checked(prefs, &user_key(PREF_PENDING_DELETED_CHAPTERS, user_id))?;
    for legacy_key in read_string_set_locked_checked(
        prefs,
        &user_key(PREF_PENDING_DELETED_CHAPTERS_LEGACY, user_id),
    )? {
        map.entry(legacy_key).or_insert(0);
    }
    Ok(map)
}

fn write_timed_chapters_locked(
    prefs: &mut SharedPrefs,
    user_id: i32,
    values: &BTreeMap<String, i64>,
) -> Result<(), Error> {
    prefs.remove(&user_key(PREF_PENDING_DELETED_CHAPTERS_LEGACY, user_id));
    write_timed_map_locked(
        prefs,
        &user_key(PREF_PENDING_DELETED_CHAPTERS, user_id),
        values,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_save_does_not_advance_in_memory_cursor_or_clear_pending_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("sync");
        let path = parent.join("syncyomi.xml");
        let store = SyncPrefsStore::open(path).unwrap();
        store.remember_deleted_category(1, 42).unwrap();
        assert_eq!(store.pending_deleted_categories(1), vec!["42".to_owned()]);
        assert_eq!(store.sync_cursor(1), 0);

        std::fs::remove_dir_all(&parent).unwrap();
        std::fs::write(&parent, b"blocker").unwrap();

        let err = store.commit_v2_success(
            1,
            &V2Commit {
                cursor: 99,
                full_requested: false,
                full_sync_start_ms: None,
                sent_deleted_categories: &["42".to_owned()],
                now_ms: 1000,
                pushed_at_secs: 1,
                mark_schema: true,
            },
        );
        assert!(err.is_err());
        assert_eq!(store.sync_cursor(1), 0);
        assert_eq!(store.pending_deleted_categories(1), vec!["42".to_owned()]);
    }

    #[test]
    fn malformed_deletion_state_errors_and_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("syncyomi.xml");
        let mut raw = SharedPrefs::open(path.clone()).unwrap();
        raw.set(
            &user_key(PREF_PENDING_DELETED_TRACKERS, 1),
            "{corrupt".to_owned(),
        );
        raw.save().unwrap();

        let store = SyncPrefsStore::open(path.clone()).unwrap();
        let err = store.remember_tracker_unlink(1, "new-key".to_owned(), 100);
        assert!(matches!(err, Err(Error::Storage(_))));

        let reloaded = SharedPrefs::open(path).unwrap();
        assert_eq!(
            reloaded.get(&user_key(PREF_PENDING_DELETED_TRACKERS, 1)),
            Some("{corrupt")
        );
    }
}
