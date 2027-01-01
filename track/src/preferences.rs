use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use arc_swap::ArcSwap;

use crate::anilist::POINT_10;
use crate::shared_prefs::SharedPrefs;

pub enum StoreOp {
    PutString(String, String),
    PutBool(String, bool),
    Remove(String),
}

pub trait KeyValueStore: Send + Sync {
    fn get_string(&self, key: &str) -> Option<String>;

    fn put_string(&self, key: &str, value: String);

    fn remove(&self, key: &str);

    fn get_bool(&self, key: &str) -> Option<bool>;

    fn put_bool(&self, key: &str, value: bool);

    fn apply_batch(&self, ops: Vec<StoreOp>) {
        if let Err(error) = self.try_apply_batch(ops) {
            eprintln!("Saving tracker settings failed: {error}");
        }
    }

    fn try_apply_batch(&self, ops: Vec<StoreOp>) -> io::Result<()> {
        for op in ops {
            match op {
                StoreOp::PutString(key, value) => self.put_string(&key, value),
                StoreOp::PutBool(key, value) => self.put_bool(&key, value),
                StoreOp::Remove(key) => self.remove(&key),
            }
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct MemoryStore {
    values: Mutex<HashMap<String, StoredValue>>,
}

#[derive(Debug, Clone)]
enum StoredValue {
    String(String),
    Bool(bool),
}

impl MemoryStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl KeyValueStore for MemoryStore {
    fn get_string(&self, key: &str) -> Option<String> {
        let values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        match values.get(key) {
            Some(StoredValue::String(value)) => Some(value.clone()),
            _ => None,
        }
    }

    fn put_string(&self, key: &str, value: String) {
        let mut values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        values.insert(key.to_owned(), StoredValue::String(value));
    }

    fn remove(&self, key: &str) {
        let mut values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        values.remove(key);
    }

    fn get_bool(&self, key: &str) -> Option<bool> {
        let values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        match values.get(key) {
            Some(StoredValue::Bool(value)) => Some(*value),
            _ => None,
        }
    }

    fn put_bool(&self, key: &str, value: bool) {
        let mut values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        values.insert(key.to_owned(), StoredValue::Bool(value));
    }

    fn try_apply_batch(&self, ops: Vec<StoreOp>) -> io::Result<()> {
        let mut values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        for op in ops {
            match op {
                StoreOp::PutString(key, value) => {
                    values.insert(key, StoredValue::String(value));
                }
                StoreOp::PutBool(key, value) => {
                    values.insert(key, StoredValue::Bool(value));
                }
                StoreOp::Remove(key) => {
                    values.remove(&key);
                }
            }
        }
        drop(values);
        Ok(())
    }
}

pub struct FileStore {
    snapshot: ArcSwap<BTreeMap<String, String>>,
    prefs: Mutex<SharedPrefs>,
}

impl FileStore {
    pub fn open(path: PathBuf) -> io::Result<Self> {
        let prefs = SharedPrefs::open(path)?;
        let snapshot = ArcSwap::from_pointee(prefs.snapshot());
        Ok(Self {
            snapshot,
            prefs: Mutex::new(prefs),
        })
    }

    fn try_update(&self, change: impl FnOnce(&mut SharedPrefs) -> bool) -> io::Result<()> {
        let mut prefs = self.prefs.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = prefs.clone();
        if change(&mut next) {
            next.save()?;
            self.snapshot.store(Arc::new(next.snapshot()));
            *prefs = next;
        }
        drop(prefs);
        Ok(())
    }

    fn update(&self, change: impl FnOnce(&mut SharedPrefs) -> bool) {
        if let Err(error) = self.try_update(change) {
            eprintln!("Saving tracker settings failed: {error}");
        }
    }
}

impl KeyValueStore for FileStore {
    fn get_string(&self, key: &str) -> Option<String> {
        self.snapshot.load().get(key).cloned()
    }

    fn put_string(&self, key: &str, value: String) {
        self.update(|prefs| prefs.set(key, value));
    }

    fn remove(&self, key: &str) {
        self.update(|prefs| prefs.remove(key));
    }

    fn get_bool(&self, key: &str) -> Option<bool> {
        match self.snapshot.load().get(key).map(String::as_str)? {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }
    }

    fn put_bool(&self, key: &str, value: bool) {
        self.put_string(key, value.to_string());
    }

    fn try_apply_batch(&self, ops: Vec<StoreOp>) -> io::Result<()> {
        self.try_update(|prefs| {
            let mut changed = false;
            for op in ops {
                match op {
                    StoreOp::PutString(key, value) => changed |= prefs.set(&key, value),
                    StoreOp::PutBool(key, value) => changed |= prefs.set(&key, value.to_string()),
                    StoreOp::Remove(key) => changed |= prefs.remove(&key),
                }
            }
            changed
        })
    }
}

#[derive(Clone)]
pub enum PreferenceStore {
    Memory(Arc<MemoryStore>),
    File(Arc<FileStore>),
}

impl From<Arc<MemoryStore>> for PreferenceStore {
    fn from(store: Arc<MemoryStore>) -> Self {
        Self::Memory(store)
    }
}

impl From<Arc<FileStore>> for PreferenceStore {
    fn from(store: Arc<FileStore>) -> Self {
        Self::File(store)
    }
}

impl KeyValueStore for PreferenceStore {
    fn get_string(&self, key: &str) -> Option<String> {
        match self {
            Self::Memory(store) => store.get_string(key),
            Self::File(store) => store.get_string(key),
        }
    }

    fn put_string(&self, key: &str, value: String) {
        match self {
            Self::Memory(store) => store.put_string(key, value),
            Self::File(store) => store.put_string(key, value),
        }
    }

    fn remove(&self, key: &str) {
        match self {
            Self::Memory(store) => store.remove(key),
            Self::File(store) => store.remove(key),
        }
    }

    fn get_bool(&self, key: &str) -> Option<bool> {
        match self {
            Self::Memory(store) => store.get_bool(key),
            Self::File(store) => store.get_bool(key),
        }
    }

    fn put_bool(&self, key: &str, value: bool) {
        match self {
            Self::Memory(store) => store.put_bool(key, value),
            Self::File(store) => store.put_bool(key, value),
        }
    }

    fn apply_batch(&self, ops: Vec<StoreOp>) {
        match self {
            Self::Memory(store) => store.apply_batch(ops),
            Self::File(store) => store.apply_batch(ops),
        }
    }

    fn try_apply_batch(&self, ops: Vec<StoreOp>) -> io::Result<()> {
        match self {
            Self::Memory(store) => store.try_apply_batch(ops),
            Self::File(store) => store.try_apply_batch(ops),
        }
    }
}

#[derive(Clone)]
pub struct TrackerPreferences {
    store: PreferenceStore,
}

impl TrackerPreferences {
    pub fn new(store: impl Into<PreferenceStore>) -> Self {
        Self {
            store: store.into(),
        }
    }

    #[must_use]
    pub fn store(&self) -> &PreferenceStore {
        &self.store
    }

    #[must_use]
    pub fn track_username(&self, user_id: i32, tracker_id: i32) -> String {
        self.store
            .get_string(&track_username_key(user_id, tracker_id))
            .unwrap_or_default()
    }

    #[must_use]
    pub fn track_password(&self, user_id: i32, tracker_id: i32) -> String {
        self.store
            .get_string(&track_password_key(user_id, tracker_id))
            .unwrap_or_default()
    }

    #[must_use]
    pub fn track_auth_expired(&self, user_id: i32, tracker_id: i32) -> bool {
        self.store
            .get_bool(&track_token_expired_key(user_id, tracker_id))
            .unwrap_or(false)
    }

    pub fn try_set_track_credentials(
        &self,
        user_id: i32,
        tracker_id: i32,
        username: &str,
        password: &str,
    ) -> io::Result<()> {
        self.store.try_apply_batch(vec![
            StoreOp::PutString(track_username_key(user_id, tracker_id), username.to_owned()),
            StoreOp::PutString(track_password_key(user_id, tracker_id), password.to_owned()),
            StoreOp::PutBool(track_token_expired_key(user_id, tracker_id), false),
        ])
    }

    pub fn set_track_credentials(
        &self,
        user_id: i32,
        tracker_id: i32,
        username: &str,
        password: &str,
    ) {
        self.store.apply_batch(vec![
            StoreOp::PutString(track_username_key(user_id, tracker_id), username.to_owned()),
            StoreOp::PutString(track_password_key(user_id, tracker_id), password.to_owned()),
            StoreOp::PutBool(track_token_expired_key(user_id, tracker_id), false),
        ]);
    }

    #[must_use]
    pub fn track_token(&self, user_id: i32, tracker_id: i32) -> String {
        self.store
            .get_string(&track_token_key(user_id, tracker_id))
            .unwrap_or_default()
    }

    pub fn try_set_track_token(
        &self,
        user_id: i32,
        tracker_id: i32,
        token: Option<&str>,
    ) -> io::Result<()> {
        let key = track_token_key(user_id, tracker_id);
        let token_op = match token {
            Some(token) => StoreOp::PutString(key, token.to_owned()),
            None => StoreOp::Remove(key),
        };
        self.store.try_apply_batch(vec![
            token_op,
            StoreOp::PutBool(track_token_expired_key(user_id, tracker_id), false),
        ])
    }

    pub fn set_track_token(&self, user_id: i32, tracker_id: i32, token: Option<&str>) {
        let key = track_token_key(user_id, tracker_id);
        let token_op = match token {
            Some(token) => StoreOp::PutString(key, token.to_owned()),
            None => StoreOp::Remove(key),
        };
        self.store.apply_batch(vec![
            token_op,
            StoreOp::PutBool(track_token_expired_key(user_id, tracker_id), false),
        ]);
    }

    pub fn set_track_token_expired(&self, user_id: i32, tracker_id: i32) {
        self.store
            .put_bool(&track_token_expired_key(user_id, tracker_id), true);
    }

    #[must_use]
    pub fn score_type(&self, user_id: i32, tracker_id: i32) -> String {
        self.store
            .get_string(&score_type_key(user_id, tracker_id))
            .unwrap_or_else(|| POINT_10.to_owned())
    }

    pub fn try_set_score_type(
        &self,
        user_id: i32,
        tracker_id: i32,
        score_type: &str,
    ) -> io::Result<()> {
        self.store.try_apply_batch(vec![StoreOp::PutString(
            score_type_key(user_id, tracker_id),
            score_type.to_owned(),
        )])
    }

    pub fn set_score_type(&self, user_id: i32, tracker_id: i32, score_type: &str) {
        self.store
            .put_string(&score_type_key(user_id, tracker_id), score_type.to_owned());
    }

    #[must_use]
    pub fn auto_update_track(&self, user_id: i32) -> bool {
        self.store
            .get_bool(&format!("pref_auto_update_manga_sync_{user_id}"))
            .unwrap_or(true)
    }
}

#[must_use]
pub fn track_username_key(user_id: i32, tracker_id: i32) -> String {
    format!("pref_mangasync_username_{user_id}_{tracker_id}")
}

#[must_use]
pub fn track_password_key(user_id: i32, tracker_id: i32) -> String {
    format!("pref_mangasync_password_{user_id}_{tracker_id}")
}

#[must_use]
pub fn track_token_key(user_id: i32, tracker_id: i32) -> String {
    format!("track_token_{user_id}_{tracker_id}")
}

#[must_use]
pub fn track_token_expired_key(user_id: i32, tracker_id: i32) -> String {
    format!("track_token_expired_{user_id}_{tracker_id}")
}

#[must_use]
pub fn score_type_key(user_id: i32, tracker_id: i32) -> String {
    format!("score_type_{user_id}_{tracker_id}")
}

#[test]
fn failed_write_is_invisible_and_retryable() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("settings");
    let path = parent.join("tracker.xml");
    let store = FileStore::open(path.clone()).unwrap();
    std::fs::write(&parent, b"x").unwrap();
    store.put_bool("test", true);
    assert_eq!(store.get_bool("test"), None);
    std::fs::remove_file(parent).unwrap();
    store.put_bool("test", true);
    assert_eq!(FileStore::open(path).unwrap().get_bool("test"), Some(true));
}

#[test]
fn preference_store_try_batch_propagates_save_error_and_is_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("settings");
    let path = parent.join("tracker.xml");
    let store = Arc::new(FileStore::open(path.clone()).unwrap());
    let prefs = TrackerPreferences::new(store);
    std::fs::write(&parent, b"blocker").unwrap();

    assert!(
        prefs
            .try_set_track_credentials(1, 2, "alice", "secret")
            .is_err()
    );
    assert_eq!(prefs.track_username(1, 2), "");
    assert_eq!(prefs.track_password(1, 2), "");

    std::fs::remove_file(parent).unwrap();
    prefs
        .try_set_track_credentials(1, 2, "alice", "secret")
        .unwrap();
    let reopened = FileStore::open(path).unwrap();
    assert_eq!(
        reopened.get_string(&track_username_key(1, 2)).as_deref(),
        Some("alice")
    );
    assert_eq!(
        reopened.get_string(&track_password_key(1, 2)).as_deref(),
        Some("secret")
    );
}
