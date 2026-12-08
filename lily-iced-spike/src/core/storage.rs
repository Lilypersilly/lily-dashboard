#![allow(dead_code)]

use iced::Task;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

/// Persistent per-module JSON storage under `~/.config/lily-dashboard/modules/<id>.json`.
///
/// Matches the parent GTK4 `ModuleStorage` contract:
/// - 900ms default debounce coalescing rapid saves for low SSD wear
/// - Atomic tmp-file + rename writes
/// - Unix `0600` file mode when `sensitive == true`
/// - Explicit `flush()` guarantee on shutdown/kill
#[derive(Clone, Debug)]
pub struct ModuleStorage {
    path: PathBuf,
    sensitive: bool,
    debounce_ms: u64,
    gen: Arc<AtomicU64>,
    pending: Arc<Mutex<Option<Vec<u8>>>>,
}

impl ModuleStorage {
    pub fn new(module_id: &str, sensitive: bool) -> Self {
        let mut root = super::lily_config_dir();
        root.push("modules");
        let _ = std::fs::create_dir_all(&root);
        let path = root.join(format!("{}.json", module_id));
        Self::at_path(path, sensitive)
    }

    pub fn at_path(path: PathBuf, sensitive: bool) -> Self {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        Self {
            path,
            sensitive,
            debounce_ms: 900,
            gen: Arc::new(AtomicU64::new(0)),
            pending: Arc::new(Mutex::new(None)),
        }
    }

    pub fn debounce(mut self, milliseconds: u64) -> Self {
        self.debounce_ms = milliseconds;
        self
    }

    pub fn with_debounce(mut self, milliseconds: u64) -> Self {
        self.debounce_ms = milliseconds;
        self
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn load<T: DeserializeOwned>(&self) -> Option<T> {
        let bytes = std::fs::read(&self.path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save_immediate<T: Serialize>(&self, value: &T) {
        let Ok(json) = serde_json::to_vec_pretty(value) else {
            return;
        };
        if let Ok(mut slot) = self.pending.lock() {
            *slot = None;
        }
        self.gen.fetch_add(1, Ordering::AcqRel);
        write_atomic(&self.path, &json, self.sensitive);
    }

    /// Fire-and-forget debounced save matching GTK4 `storage.save(&state)`.
    pub fn save<T: Serialize>(&self, value: &T) {
        let Ok(json) = serde_json::to_vec_pretty(value) else {
            return;
        };
        if let Ok(mut slot) = self.pending.lock() {
            *slot = Some(json);
        }
        let ticket = self.gen.fetch_add(1, Ordering::AcqRel) + 1;
        let gen = self.gen.clone();
        let pending = self.pending.clone();
        let path = self.path.clone();
        let sensitive = self.sensitive;
        let delay = self.debounce_ms;

        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay));
            if gen.load(Ordering::Acquire) == ticket {
                let bytes = pending.lock().ok().and_then(|mut g| g.take());
                if let Some(json) = bytes {
                    write_atomic(&path, &json, sensitive);
                }
            }
        });
    }

    /// Iced-integrated debounced save emitting `done_msg` when the timer settles.
    pub fn save_debounced<T: Serialize, M: Send + 'static>(
        &self,
        value: &T,
        done_msg: M,
    ) -> Task<M> {
        let Ok(json) = serde_json::to_vec_pretty(value) else {
            return Task::none();
        };
        if let Ok(mut slot) = self.pending.lock() {
            *slot = Some(json);
        }
        let ticket = self.gen.fetch_add(1, Ordering::AcqRel) + 1;
        let gen = self.gen.clone();
        let pending = self.pending.clone();
        let path = self.path.clone();
        let sensitive = self.sensitive;
        let delay = self.debounce_ms;

        Task::perform(
            async move {
                let (tx, rx) = iced::futures::channel::oneshot::channel::<()>();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(delay));
                    if gen.load(Ordering::Acquire) == ticket {
                        let bytes = pending.lock().ok().and_then(|mut g| g.take());
                        if let Some(json) = bytes {
                            write_atomic(&path, &json, sensitive);
                        }
                    }
                    let _ = tx.send(());
                });
                let _ = rx.await;
            },
            move |_| done_msg,
        )
    }

    /// Immediately flushes any pending debounced write to disk (safe to call on shutdown/kill).
    pub fn flush(&self) {
        self.gen.fetch_add(1, Ordering::AcqRel);
        let bytes = self.pending.lock().ok().and_then(|mut g| g.take());
        if let Some(json) = bytes {
            write_atomic(&self.path, &json, self.sensitive);
        }
    }
}

pub(crate) fn write_atomic(path: &std::path::Path, json: &[u8], sensitive: bool) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    if std::fs::write(&tmp, json).is_err() {
        return;
    }
    #[cfg(unix)]
    if sensitive {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    let _ = std::fs::rename(&tmp, path);
}
