#![allow(dead_code)]

use iced::Task;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU64, AtomicU8, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Persistence strategy for [`ModuleStorage`].
///
/// Module authors can choose a mode at construction time or expose a live
/// toggle via `crate::style::widgets::storage_mode_picker`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageMode {
    /// Keep state strictly in process memory. Zero disk or `tmpfs` writes; lost on exit or crash.
    RamOnly,
    /// Write atomically to RAM-backed `tmpfs` (`$XDG_RUNTIME_DIR` or `/dev/shm`).
    /// Zero SSD writes; survives dashboard exit or crash until OS reboot.
    SafeRam,
    /// Coalesced atomic SSD writes after `debounce_ms` (default `900ms`).
    /// `flush()` writes pending state synchronously on shutdown.
    #[default]
    Debounced,
    /// Immediate atomic SSD write on every save call.
    Immediate,
}

impl StorageMode {
    pub const ALL: [StorageMode; 4] = [
        Self::RamOnly,
        Self::SafeRam,
        Self::Debounced,
        Self::Immediate,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::RamOnly => "RAM Only",
            Self::SafeRam => "Safe RAM",
            Self::Debounced => "Debounced",
            Self::Immediate => "SSD",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::RamOnly => "RAM",
            Self::SafeRam => "Safe RAM",
            Self::Debounced => "Debounce",
            Self::Immediate => "SSD",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::RamOnly => "In-memory only; cleared when the dashboard closes",
            Self::SafeRam => "RAM-backed tmpfs; survives app crashes, zero SSD writes",
            Self::Debounced => "Coalesced SSD writes after a short delay (low wear)",
            Self::Immediate => "Writes directly to SSD on every change",
        }
    }

    pub fn uses_ssd(self) -> bool {
        matches!(self, Self::Debounced | Self::Immediate)
    }

    pub fn survives_restart(self) -> bool {
        !matches!(self, Self::RamOnly)
    }

    pub fn survives_reboot(self) -> bool {
        self.uses_ssd()
    }

    fn as_u8(self) -> u8 {
        match self {
            Self::RamOnly => 0,
            Self::SafeRam => 1,
            Self::Debounced => 2,
            Self::Immediate => 3,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::RamOnly,
            1 => Self::SafeRam,
            2 => Self::Debounced,
            3 => Self::Immediate,
            _ => Self::Debounced,
        }
    }
}

fn current_uid_num() -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = std::fs::metadata("/proc/self") {
            return Some(meta.uid());
        }
    }
    std::env::var("UID").ok().and_then(|s| s.parse::<u32>().ok())
}

fn current_uid_label() -> String {
    current_uid_num()
        .map(|u| u.to_string())
        .or_else(|| std::env::var("USER").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "user".to_string())
}

/// Ensures `dir` exists, is not a symlink, is owned by the current user on Unix,
/// and has `0o700` permissions.
fn ensure_private_dir(dir: &Path) -> bool {
    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return false;
            }
            #[cfg(unix)]
            {
                if let Some(uid) = current_uid_num() {
                    if meta.uid() != uid {
                        return false;
                    }
                }
                let mode = meta.permissions().mode() & 0o777;
                if mode != 0o700 {
                    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
                }
            }
            true
        }
        Err(_) => {
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            builder.mode(0o700);
            if builder.create(dir).is_err() {
                // Handle race if another thread created it simultaneously.
                return std::fs::symlink_metadata(dir)
                    .map(|m| !m.file_type().is_symlink() && m.is_dir())
                    .unwrap_or(false);
            }
            #[cfg(unix)]
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            true
        }
    }
}

/// Returns the RAM-backed `tmpfs` directory used by [`StorageMode::SafeRam`].
///
/// Selection order:
/// 1. `$XDG_RUNTIME_DIR/lily-dashboard/safe-ram` (ensured `0700`, non-symlink)
/// 2. `/dev/shm/lily-dashboard-<uid>/safe-ram` (ensured `0700`, owner-checked, non-symlink)
/// 3. `<temp_dir>/lily-dashboard-<uid>/safe-ram` (last-resort fallback)
pub fn lily_safe_ram_dir() -> PathBuf {
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        let runtime_path = PathBuf::from(runtime);
        if runtime_path.is_dir() {
            let app_dir = runtime_path.join("lily-dashboard");
            let safe_dir = app_dir.join("safe-ram");
            if ensure_private_dir(&app_dir) && ensure_private_dir(&safe_dir) {
                return safe_dir;
            }
        }
    }

    let uid = current_uid_label();
    let shm = Path::new("/dev/shm");
    if shm.is_dir() {
        let app_dir = shm.join(format!("lily-dashboard-{}", uid));
        let safe_dir = app_dir.join("safe-ram");
        if ensure_private_dir(&app_dir) && ensure_private_dir(&safe_dir) {
            return safe_dir;
        }
    }

    let app_dir = std::env::temp_dir().join(format!("lily-dashboard-{}", uid));
    let safe_dir = app_dir.join("safe-ram");
    let _ = ensure_private_dir(&app_dir);
    let _ = ensure_private_dir(&safe_dir);
    safe_dir
}

fn safe_ram_dir_path_only() -> PathBuf {
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        let runtime_path = PathBuf::from(runtime);
        if runtime_path.is_dir() {
            return runtime_path.join("lily-dashboard").join("safe-ram");
        }
    }
    let uid = current_uid_label();
    if Path::new("/dev/shm").is_dir() {
        return Path::new("/dev/shm")
            .join(format!("lily-dashboard-{}", uid))
            .join("safe-ram");
    }
    std::env::temp_dir()
        .join(format!("lily-dashboard-{}", uid))
        .join("safe-ram")
}

fn derive_safe_ram_path(ssd_path: &Path) -> PathBuf {
    let stem = ssd_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("module");
    let digest = super::sha256_hex(ssd_path.to_string_lossy().as_bytes());
    let short_hash = &digest[..12];
    safe_ram_dir_path_only().join(format!("{}-{}.json", stem, short_hash))
}

fn ensure_parent_for(path: &Path, is_safe_ram: bool) {
    let Some(parent) = path.parent() else {
        return;
    };
    if is_safe_ram {
        // Ensure grandparent too when targeting lily_safe_ram_dir layout.
        if let Some(grandparent) = parent.parent() {
            if let Some(name) = grandparent.file_name().and_then(|n| n.to_str()) {
                if name == "lily-dashboard" || name.starts_with("lily-dashboard-") {
                    let _ = ensure_private_dir(grandparent);
                }
            }
        }
        let _ = ensure_private_dir(parent);
    } else {
        let _ = std::fs::create_dir_all(parent);
    }
}

/// Persistent per-module JSON storage supporting selectable persistence modes:
/// - [`StorageMode::RamOnly`] — process memory only (zero disk / `tmpfs` writes)
/// - [`StorageMode::SafeRam`] — RAM-backed `tmpfs` (`$XDG_RUNTIME_DIR` / `/dev/shm`), survives app exit/crash with zero SSD writes
/// - [`StorageMode::Debounced`] — coalesced atomic SSD writes under `~/.config/lily-dashboard/modules/<id>.json` (default `900ms`)
/// - [`StorageMode::Immediate`] — immediate atomic SSD writes
///
/// Matches the parent GTK4 `ModuleStorage` contract by default:
/// - 900ms default debounce coalescing rapid saves for low SSD wear
/// - Atomic tmp-file + rename writes
/// - Unix `0600` file mode when `sensitive == true`
/// - Explicit `flush()` guarantee on shutdown/kill
#[derive(Clone, Debug)]
pub struct ModuleStorage {
    path: PathBuf,
    safe_ram_path: PathBuf,
    sensitive: bool,
    debounce_ms: u64,
    mode: Arc<AtomicU8>,
    ram_cache: Arc<Mutex<Option<Vec<u8>>>>,
    gen: Arc<AtomicU64>,
    pending: Arc<Mutex<Option<Vec<u8>>>>,
}

impl ModuleStorage {
    pub fn new(module_id: &str, sensitive: bool) -> Self {
        Self::with_mode(module_id, StorageMode::Debounced, sensitive)
    }

    pub fn with_mode(module_id: &str, mode: StorageMode, sensitive: bool) -> Self {
        let mut ssd_root = super::lily_config_dir();
        ssd_root.push("modules");
        let path = ssd_root.join(format!("{}.json", module_id));

        let safe_ram_path = if mode == StorageMode::SafeRam {
            lily_safe_ram_dir().join(format!("{}.json", module_id))
        } else {
            safe_ram_dir_path_only().join(format!("{}.json", module_id))
        };

        if mode.uses_ssd() {
            let _ = std::fs::create_dir_all(&ssd_root);
        }

        Self {
            path,
            safe_ram_path,
            sensitive,
            debounce_ms: 900,
            mode: Arc::new(AtomicU8::new(mode.as_u8())),
            ram_cache: Arc::new(Mutex::new(None)),
            gen: Arc::new(AtomicU64::new(0)),
            pending: Arc::new(Mutex::new(None)),
        }
    }

    pub fn ram_only(module_id: &str) -> Self {
        Self::with_mode(module_id, StorageMode::RamOnly, false)
    }

    pub fn safe_ram(module_id: &str, sensitive: bool) -> Self {
        Self::with_mode(module_id, StorageMode::SafeRam, sensitive)
    }

    pub fn at_path(path: PathBuf, sensitive: bool) -> Self {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let safe_ram_path = derive_safe_ram_path(&path);
        Self {
            path,
            safe_ram_path,
            sensitive,
            debounce_ms: 900,
            mode: Arc::new(AtomicU8::new(StorageMode::Debounced.as_u8())),
            ram_cache: Arc::new(Mutex::new(None)),
            gen: Arc::new(AtomicU64::new(0)),
            pending: Arc::new(Mutex::new(None)),
        }
    }

    pub fn mode(self, mode: StorageMode) -> Self {
        self.mode.store(mode.as_u8(), Ordering::Release);
        self
    }

    pub fn with_safe_ram_path(mut self, path: PathBuf) -> Self {
        self.safe_ram_path = path;
        self
    }

    pub fn debounce(mut self, milliseconds: u64) -> Self {
        self.debounce_ms = milliseconds;
        self
    }

    pub fn with_debounce(mut self, milliseconds: u64) -> Self {
        self.debounce_ms = milliseconds;
        self
    }

    pub fn current_mode(&self) -> StorageMode {
        StorageMode::from_u8(self.mode.load(Ordering::Acquire))
    }

    /// Switches persistence mode and cancels any pending debounced SSD write.
    pub fn set_mode(&self, mode: StorageMode) {
        self.gen.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut slot) = self.pending.lock() {
            *slot = None;
        }
        self.mode.store(mode.as_u8(), Ordering::Release);
    }

    /// Switches persistence mode and migrates `current_value` to the new backing store.
    ///
    /// - `RamOnly`: updates `ram_cache` and removes stale `safe_ram_path` (leaves SSD untouched).
    /// - `SafeRam`: immediately writes atomically to `safe_ram_path` (zero SSD writes).
    /// - `Debounced` / `Immediate`: immediately writes atomically to SSD and removes stale `safe_ram_path`.
    pub fn switch_mode<T: Serialize>(&self, new_mode: StorageMode, current_value: &T) {
        self.set_mode(new_mode);
        let Ok(json) = serde_json::to_vec_pretty(current_value) else {
            return;
        };
        if let Ok(mut cache) = self.ram_cache.lock() {
            *cache = Some(json.clone());
        }
        match new_mode {
            StorageMode::RamOnly => {
                self.clear_safe_ram();
            }
            StorageMode::SafeRam => {
                ensure_parent_for(&self.safe_ram_path, true);
                write_atomic(&self.safe_ram_path, &json, self.sensitive);
            }
            StorageMode::Debounced | StorageMode::Immediate => {
                ensure_parent_for(&self.path, false);
                write_atomic(&self.path, &json, self.sensitive);
                self.clear_safe_ram();
            }
        }
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn safe_ram_path(&self) -> &PathBuf {
        &self.safe_ram_path
    }

    pub fn active_path(&self) -> Option<&PathBuf> {
        match self.current_mode() {
            StorageMode::RamOnly => None,
            StorageMode::SafeRam => Some(&self.safe_ram_path),
            StorageMode::Debounced | StorageMode::Immediate => Some(&self.path),
        }
    }

    pub fn clear_safe_ram(&self) {
        let _ = std::fs::remove_file(&self.safe_ram_path);
    }

    pub fn clear_ssd(&self) {
        self.gen.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut slot) = self.pending.lock() {
            *slot = None;
        }
        let _ = std::fs::remove_file(&self.path);
    }

    pub fn clear_all(&self) {
        self.gen.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut slot) = self.pending.lock() {
            *slot = None;
        }
        if let Ok(mut cache) = self.ram_cache.lock() {
            *cache = None;
        }
        let _ = std::fs::remove_file(&self.safe_ram_path);
        let _ = std::fs::remove_file(&self.path);
    }

    pub fn load<T: DeserializeOwned>(&self) -> Option<T> {
        match self.current_mode() {
            StorageMode::RamOnly => self.load_ram_only(),
            StorageMode::SafeRam => self.load_safe_ram().or_else(|| self.load_ram_only()),
            StorageMode::Debounced | StorageMode::Immediate => read_json_file(&self.path),
        }
    }

    pub fn load_from_mode<T: DeserializeOwned>(&self, mode: StorageMode) -> Option<T> {
        match mode {
            StorageMode::RamOnly => self.load_ram_only(),
            StorageMode::SafeRam => self.load_safe_ram(),
            StorageMode::Debounced | StorageMode::Immediate => read_json_file(&self.path),
        }
    }

    pub fn load_safe_ram<T: DeserializeOwned>(&self) -> Option<T> {
        read_json_file(&self.safe_ram_path)
    }

    pub fn load_ram_only<T: DeserializeOwned>(&self) -> Option<T> {
        let guard = self.ram_cache.lock().ok()?;
        let bytes = guard.as_ref()?;
        serde_json::from_slice(bytes).ok()
    }

    /// Loads the newest readable state across `ram_cache` (when in `RamOnly`), `SafeRam`, and SSD.
    ///
    /// When both `SafeRam` and SSD files exist, the newer `modified()` timestamp is tried first
    /// (ties favor `SafeRam` as active session state), falling back to the other if parsing fails.
    pub fn load_best<T: DeserializeOwned>(&self) -> Option<(T, StorageMode)> {
        let mode = self.current_mode();
        if mode == StorageMode::RamOnly {
            if let Some(val) = self.load_ram_only() {
                return Some((val, StorageMode::RamOnly));
            }
        }

        let ssd_mode = if mode == StorageMode::Immediate {
            StorageMode::Immediate
        } else {
            StorageMode::Debounced
        };

        let ram_mtime = std::fs::metadata(&self.safe_ram_path)
            .and_then(|m| m.modified())
            .ok();
        let ssd_mtime = std::fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .ok();

        let try_ram_first = match (ram_mtime, ssd_mtime) {
            (Some(r), Some(s)) => r >= s,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => true,
        };

        if try_ram_first {
            if let Some(val) = self.load_safe_ram() {
                return Some((val, StorageMode::SafeRam));
            }
            if let Some(val) = read_json_file(&self.path) {
                return Some((val, ssd_mode));
            }
        } else {
            if let Some(val) = read_json_file(&self.path) {
                return Some((val, ssd_mode));
            }
            if let Some(val) = self.load_safe_ram() {
                return Some((val, StorageMode::SafeRam));
            }
        }

        None
    }

    /// Saves immediately within the active mode without bypassing `RamOnly` or `SafeRam`.
    pub fn save_immediate<T: Serialize>(&self, value: &T) {
        let Ok(json) = serde_json::to_vec_pretty(value) else {
            return;
        };
        if let Ok(mut cache) = self.ram_cache.lock() {
            *cache = Some(json.clone());
        }
        match self.current_mode() {
            StorageMode::RamOnly => {}
            StorageMode::SafeRam => {
                self.cancel_pending();
                ensure_parent_for(&self.safe_ram_path, true);
                write_atomic(&self.safe_ram_path, &json, self.sensitive);
            }
            StorageMode::Debounced | StorageMode::Immediate => {
                self.cancel_pending();
                ensure_parent_for(&self.path, false);
                write_atomic(&self.path, &json, self.sensitive);
            }
        }
    }

    /// Explicitly writes crash-surviving state to RAM-backed `tmpfs` regardless of active mode.
    /// Never writes to SSD.
    pub fn save_safe_ram<T: Serialize>(&self, value: &T) {
        let Ok(json) = serde_json::to_vec_pretty(value) else {
            return;
        };
        if let Ok(mut cache) = self.ram_cache.lock() {
            *cache = Some(json.clone());
        }
        ensure_parent_for(&self.safe_ram_path, true);
        write_atomic(&self.safe_ram_path, &json, self.sensitive);
    }

    /// Explicitly updates process-local RAM cache only.
    pub fn save_ram_only<T: Serialize>(&self, value: &T) {
        let Ok(json) = serde_json::to_vec_pretty(value) else {
            return;
        };
        if let Ok(mut cache) = self.ram_cache.lock() {
            *cache = Some(json);
        }
    }

    /// Performs a one-shot save using `mode` without mutating the storage's current mode.
    pub fn save_with_mode<T: Serialize>(&self, mode: StorageMode, value: &T) {
        let Ok(json) = serde_json::to_vec_pretty(value) else {
            return;
        };
        if let Ok(mut cache) = self.ram_cache.lock() {
            *cache = Some(json.clone());
        }
        match mode {
            StorageMode::RamOnly => {}
            StorageMode::SafeRam => {
                ensure_parent_for(&self.safe_ram_path, true);
                write_atomic(&self.safe_ram_path, &json, self.sensitive);
            }
            StorageMode::Debounced => {
                self.schedule_debounced_ssd(json);
            }
            StorageMode::Immediate => {
                self.cancel_pending();
                ensure_parent_for(&self.path, false);
                write_atomic(&self.path, &json, self.sensitive);
            }
        }
    }

    /// Fire-and-forget save honoring the active [`StorageMode`].
    pub fn save<T: Serialize>(&self, value: &T) {
        let Ok(json) = serde_json::to_vec_pretty(value) else {
            return;
        };
        if let Ok(mut cache) = self.ram_cache.lock() {
            *cache = Some(json.clone());
        }
        match self.current_mode() {
            StorageMode::RamOnly => {}
            StorageMode::SafeRam => {
                self.cancel_pending();
                ensure_parent_for(&self.safe_ram_path, true);
                write_atomic(&self.safe_ram_path, &json, self.sensitive);
            }
            StorageMode::Debounced => {
                self.schedule_debounced_ssd(json);
            }
            StorageMode::Immediate => {
                self.cancel_pending();
                ensure_parent_for(&self.path, false);
                write_atomic(&self.path, &json, self.sensitive);
            }
        }
    }

    /// Iced-integrated save emitting `done_msg` when completed.
    ///
    /// - `RamOnly` / `SafeRam` / `Immediate`: completes immediately with `Task::done(done_msg)`.
    /// - `Debounced`: coalesces writes for `debounce_ms` on a background thread and emits `done_msg`.
    pub fn save_debounced<T: Serialize, M: Send + 'static>(
        &self,
        value: &T,
        done_msg: M,
    ) -> Task<M> {
        let Ok(json) = serde_json::to_vec_pretty(value) else {
            return Task::none();
        };
        if let Ok(mut cache) = self.ram_cache.lock() {
            *cache = Some(json.clone());
        }
        match self.current_mode() {
            StorageMode::RamOnly => Task::done(done_msg),
            StorageMode::SafeRam => {
                self.cancel_pending();
                ensure_parent_for(&self.safe_ram_path, true);
                write_atomic(&self.safe_ram_path, &json, self.sensitive);
                Task::done(done_msg)
            }
            StorageMode::Immediate => {
                self.cancel_pending();
                ensure_parent_for(&self.path, false);
                write_atomic(&self.path, &json, self.sensitive);
                Task::done(done_msg)
            }
            StorageMode::Debounced => {
                if let Ok(mut slot) = self.pending.lock() {
                    *slot = Some(json);
                }
                let ticket = self.gen.fetch_add(1, Ordering::AcqRel) + 1;
                let gen = self.gen.clone();
                let mode = self.mode.clone();
                let pending = self.pending.clone();
                let path = self.path.clone();
                let sensitive = self.sensitive;
                let delay = self.debounce_ms;

                Task::perform(
                    async move {
                        let (tx, rx) = iced::futures::channel::oneshot::channel::<()>();
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(delay));
                            if gen.load(Ordering::Acquire) == ticket
                                && StorageMode::from_u8(mode.load(Ordering::Acquire))
                                    == StorageMode::Debounced
                            {
                                let bytes = pending.lock().ok().and_then(|mut g| g.take());
                                if let Some(json) = bytes {
                                    ensure_parent_for(&path, false);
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
        }
    }

    /// Immediately flushes any pending debounced SSD write to disk (safe to call on shutdown/kill).
    /// No-op when the active mode does not use SSD.
    pub fn flush(&self) {
        self.gen.fetch_add(1, Ordering::AcqRel);
        let bytes = self.pending.lock().ok().and_then(|mut g| g.take());
        if self.current_mode().uses_ssd() {
            if let Some(json) = bytes {
                ensure_parent_for(&self.path, false);
                write_atomic(&self.path, &json, self.sensitive);
            }
        }
    }

    fn cancel_pending(&self) {
        self.gen.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut slot) = self.pending.lock() {
            *slot = None;
        }
    }

    fn schedule_debounced_ssd(&self, json: Vec<u8>) {
        if let Ok(mut slot) = self.pending.lock() {
            *slot = Some(json);
        }
        let ticket = self.gen.fetch_add(1, Ordering::AcqRel) + 1;
        let gen = self.gen.clone();
        let mode = self.mode.clone();
        let pending = self.pending.clone();
        let path = self.path.clone();
        let sensitive = self.sensitive;
        let delay = self.debounce_ms;

        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay));
            if gen.load(Ordering::Acquire) == ticket
                && StorageMode::from_u8(mode.load(Ordering::Acquire)).uses_ssd()
            {
                let bytes = pending.lock().ok().and_then(|mut g| g.take());
                if let Some(json) = bytes {
                    ensure_parent_for(&path, false);
                    write_atomic(&path, &json, sensitive);
                }
            }
        });
    }
}

fn read_json_file<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn write_atomic(path: &Path, json: &[u8], sensitive: bool) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp-{}-{}", std::process::id(), seq));

    let write_ok = {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        if sensitive {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(&tmp)
            .and_then(|mut f| {
                f.write_all(json)?;
                f.flush()
            })
            .is_ok()
    };

    if !write_ok {
        let _ = std::fs::remove_file(&tmp);
        return;
    }

    #[cfg(unix)]
    if sensitive {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }

    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct SampleState {
        count: u32,
        note: String,
    }

    fn test_temp_dir(label: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "lily-storage-test-{}-{}-{}",
            label,
            std::process::id(),
            seq
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test temp dir");
        dir
    }

    #[test]
    fn ram_only_never_writes_to_disk_or_safe_ram() {
        let dir = test_temp_dir("ram-only");
        let ssd = dir.join("ssd.json");
        let ram = dir.join("safe-ram.json");

        let storage = ModuleStorage::at_path(ssd.clone(), false)
            .with_safe_ram_path(ram.clone())
            .mode(StorageMode::RamOnly);

        let st = SampleState {
            count: 7,
            note: "ephemeral".into(),
        };
        storage.save(&st);
        storage.save_immediate(&st);
        storage.flush();

        assert_eq!(storage.active_path(), None);
        assert_eq!(storage.load::<SampleState>(), Some(st));
        assert!(!ssd.exists(), "RamOnly must never write to SSD");
        assert!(!ram.exists(), "RamOnly must never write to Safe RAM");

        let fresh = ModuleStorage::at_path(ssd, false)
            .with_safe_ram_path(ram)
            .mode(StorageMode::RamOnly);
        assert_eq!(fresh.load::<SampleState>(), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_ram_survives_new_storage_instance_without_touching_ssd() {
        let dir = test_temp_dir("safe-ram");
        let ssd = dir.join("ssd.json");
        let ram = dir.join("safe-ram.json");

        let storage = ModuleStorage::at_path(ssd.clone(), true)
            .with_safe_ram_path(ram.clone())
            .mode(StorageMode::SafeRam);

        let st = SampleState {
            count: 42,
            note: "secret-session".into(),
        };
        storage.save(&st);

        assert_eq!(storage.active_path(), Some(&ram));
        assert!(ram.exists(), "SafeRam must write to safe_ram_path");
        assert!(!ssd.exists(), "SafeRam must never write to SSD");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&ram)
                .expect("stat safe ram file")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "sensitive SafeRam file must be 0600");
        }

        // Simulate app restart / crash recovery with a brand-new handle.
        let recovered = ModuleStorage::at_path(ssd, true)
            .with_safe_ram_path(ram)
            .mode(StorageMode::SafeRam);
        assert_eq!(recovered.load::<SampleState>(), Some(st));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn debounced_coalesces_and_flushes_to_ssd() {
        let dir = test_temp_dir("debounced");
        let ssd = dir.join("ssd.json");
        let ram = dir.join("safe-ram.json");

        let storage = ModuleStorage::at_path(ssd.clone(), false)
            .with_safe_ram_path(ram.clone())
            .with_debounce(5000);

        storage.save(&SampleState {
            count: 1,
            note: "first".into(),
        });
        storage.save(&SampleState {
            count: 2,
            note: "second".into(),
        });
        assert!(!ssd.exists(), "debounced save should wait before writing SSD");
        assert!(!ram.exists(), "debounced mode should not write safe-ram");

        storage.flush();
        assert!(ssd.exists(), "flush must write pending debounced state");
        assert_eq!(
            storage.load::<SampleState>(),
            Some(SampleState {
                count: 2,
                note: "second".into(),
            })
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn immediate_writes_to_ssd_immediately() {
        let dir = test_temp_dir("immediate");
        let ssd = dir.join("ssd.json");
        let ram = dir.join("safe-ram.json");

        let storage = ModuleStorage::at_path(ssd.clone(), false)
            .with_safe_ram_path(ram.clone())
            .mode(StorageMode::Immediate)
            .with_debounce(5000);

        let st = SampleState {
            count: 99,
            note: "instant".into(),
        };
        storage.save(&st);
        assert!(ssd.exists(), "Immediate must write to SSD synchronously");
        assert!(!ram.exists());
        assert_eq!(storage.load::<SampleState>(), Some(st));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn switch_mode_transitions_and_load_best_picks_newest() {
        let dir = test_temp_dir("switch-mode");
        let ssd = dir.join("ssd.json");
        let ram = dir.join("safe-ram.json");

        let storage = ModuleStorage::at_path(ssd.clone(), false)
            .with_safe_ram_path(ram.clone())
            .mode(StorageMode::Immediate);

        let v1 = SampleState {
            count: 1,
            note: "ssd-old".into(),
        };
        storage.save(&v1);
        assert!(ssd.exists());
        assert!(!ram.exists());

        // Ensure distinguishable filesystem timestamp ordering.
        std::thread::sleep(Duration::from_millis(20));

        let v2 = SampleState {
            count: 2,
            note: "safe-ram-new".into(),
        };
        storage.switch_mode(StorageMode::SafeRam, &v2);
        assert_eq!(storage.current_mode(), StorageMode::SafeRam);
        assert!(ram.exists());
        assert_eq!(
            storage.load_best::<SampleState>(),
            Some((v2.clone(), StorageMode::SafeRam))
        );

        let v3 = SampleState {
            count: 3,
            note: "back-to-ssd".into(),
        };
        storage.switch_mode(StorageMode::Debounced, &v3);
        assert_eq!(storage.current_mode(), StorageMode::Debounced);
        assert!(!ram.exists(), "switching to SSD should clear stale safe-ram");
        assert_eq!(
            storage.load_best::<SampleState>(),
            Some((v3, StorageMode::Debounced))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_mode_cancels_pending_debounced_ssd_write() {
        let dir = test_temp_dir("cancel-debounce");
        let ssd = dir.join("ssd.json");
        let ram = dir.join("safe-ram.json");

        let storage = ModuleStorage::at_path(ssd.clone(), false)
            .with_safe_ram_path(ram.clone())
            .with_debounce(60);

        storage.save(&SampleState {
            count: 5,
            note: "should-cancel".into(),
        });
        storage.set_mode(StorageMode::RamOnly);
        storage.flush();
        std::thread::sleep(Duration::from_millis(120));

        assert!(!ssd.exists(), "cancelled debounced save must not touch SSD");
        assert!(!ram.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn explicit_save_safe_ram_and_load_safe_ram_work_independently() {
        let dir = test_temp_dir("explicit-safe-ram");
        let ssd = dir.join("ssd.json");
        let ram = dir.join("safe-ram.json");

        let storage = ModuleStorage::at_path(ssd.clone(), false)
            .with_safe_ram_path(ram.clone())
            .mode(StorageMode::Debounced);

        let st = SampleState {
            count: 13,
            note: "crash-guard".into(),
        };
        storage.save_safe_ram(&st);

        assert!(ram.exists());
        assert!(!ssd.exists());
        assert_eq!(storage.current_mode(), StorageMode::Debounced);
        assert_eq!(storage.load_safe_ram::<SampleState>(), Some(st));
        assert_eq!(storage.load::<SampleState>(), None);

        storage.clear_safe_ram();
        assert!(!ram.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn storage_mode_serde_roundtrip_and_metadata() {
        assert_eq!(StorageMode::default(), StorageMode::Debounced);
        for mode in StorageMode::ALL {
            let json = serde_json::to_string(&mode).expect("serialize StorageMode");
            let parsed: StorageMode = serde_json::from_str(&json).expect("deserialize StorageMode");
            assert_eq!(parsed, mode);
            assert!(!mode.label().is_empty());
            assert!(!mode.short_label().is_empty());
            assert!(!mode.description().is_empty());
        }
        assert!(!StorageMode::RamOnly.uses_ssd());
        assert!(!StorageMode::RamOnly.survives_restart());
        assert!(!StorageMode::SafeRam.uses_ssd());
        assert!(StorageMode::SafeRam.survives_restart());
        assert!(!StorageMode::SafeRam.survives_reboot());
        assert!(StorageMode::Debounced.uses_ssd());
        assert!(StorageMode::Debounced.survives_reboot());
        assert!(StorageMode::Immediate.uses_ssd());
        assert!(StorageMode::Immediate.survives_reboot());
    }
}
