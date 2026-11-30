//! Shared API contract between Lily Dashboard core and drop-in modules in `modules/*.rs`.
//!
//! Every module in `modules/<name>.rs` implements:
//! ```ignore
//! pub fn build(ctx: &crate::module_api::ModuleContext) -> crate::module_api::ModuleHandle
//! ```
//! and optionally declares metadata comments at the top of the file:
//! ```ignore
//! // @dash-id: my_tab
//! // @dash-title: My Tab
//! // @dash-lifecycle: stateful   // stateless | stateful | visible_only
//! // @dash-hooks: init, shutdown, visibility
//! // Dashpendencies: reqwest = "0.12", chrono = "0.4"
//! ```

use gtk4::prelude::*;
use gtk4::Widget;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleLifecycle {
    /// Rebuilt when opened and destroyed when switching away (zero idle RAM).
    Stateless,
    /// Built lazily on first visit and kept alive for the session.
    Stateful,
    /// Built once, with `on_show` / `on_hide` called when entering/leaving the tab.
    VisibleOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModuleStorageOptions {
    /// Delay before persisting the latest value. Defaults to 900ms.
    pub debounce: Duration,
    /// Restrict the persisted JSON file to owner read/write (`0600`).
    pub sensitive: bool,
}

impl Default for ModuleStorageOptions {
    fn default() -> Self {
        Self {
            debounce: Duration::from_millis(900),
            sensitive: false,
        }
    }
}

#[derive(Debug)]
pub struct ModuleStorageError(String);

impl std::fmt::Display for ModuleStorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ModuleStorageError {}

struct ModuleStorageState {
    path: PathBuf,
    options: ModuleStorageOptions,
    generation: u64,
    pending: Option<Vec<u8>>,
}

/// Typed JSON storage scoped to `~/.config/lily-dashboard/modules/<module_id>.json`.
#[derive(Clone)]
pub struct ModuleStorage {
    state: Rc<RefCell<ModuleStorageState>>,
}

impl ModuleStorage {
    pub fn path(&self) -> PathBuf {
        self.state.borrow().path.clone()
    }

    /// Loads the latest in-memory value, or the last persisted JSON value.
    pub fn load<T: DeserializeOwned>(&self) -> Result<Option<T>, ModuleStorageError> {
        let data = {
            let state = self.state.borrow();
            if let Some(pending) = &state.pending {
                pending.clone()
            } else {
                match fs::read(&state.path) {
                    Ok(bytes) => bytes,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(err) => return Err(ModuleStorageError(err.to_string())),
                }
            }
        };
        serde_json::from_slice(&data)
            .map(Some)
            .map_err(|err| ModuleStorageError(err.to_string()))
    }

    /// Schedules a debounced JSON write. Call `flush` to persist immediately.
    pub fn save<T: Serialize>(&self, value: &T) -> Result<(), ModuleStorageError> {
        let data =
            serde_json::to_vec_pretty(value).map_err(|err| ModuleStorageError(err.to_string()))?;
        let generation = {
            let mut state = self.state.borrow_mut();
            state.pending = Some(data);
            state.generation = state.generation.wrapping_add(1);
            state.generation
        };
        let weak: Weak<RefCell<ModuleStorageState>> = Rc::downgrade(&self.state);
        let delay = self.state.borrow().options.debounce;
        gtk4::glib::timeout_add_local_once(delay, move || {
            let Some(state) = weak.upgrade() else {
                return;
            };
            if state.borrow().generation == generation {
                if let Err(err) = flush_storage_state(&state) {
                    eprintln!("Lily Dashboard: failed to save module storage: {}", err);
                }
            }
        });
        Ok(())
    }

    pub fn flush(&self) -> Result<(), ModuleStorageError> {
        flush_storage_state(&self.state)
    }
}

/// Shared factory for module-local storage handles; the application retains this through shutdown.
#[derive(Clone, Default)]
pub struct ModuleStorageManager {
    stores: Rc<RefCell<HashMap<String, ModuleStorage>>>,
}

impl ModuleStorageManager {
    pub fn storage(&self, module_id: &str) -> Result<ModuleStorage, ModuleStorageError> {
        self.storage_with_options(module_id, ModuleStorageOptions::default())
    }

    pub fn storage_with_options(
        &self,
        module_id: &str,
        options: ModuleStorageOptions,
    ) -> Result<ModuleStorage, ModuleStorageError> {
        if !valid_module_id(module_id) {
            return Err(ModuleStorageError(format!(
                "invalid module ID for storage: {}",
                module_id
            )));
        }
        let mut stores = self.stores.borrow_mut();
        if let Some(store) = stores.get(module_id) {
            let current = store.state.borrow().options;
            if current != options {
                return Err(ModuleStorageError(format!(
                    "storage options for module '{}' have already been set",
                    module_id
                )));
            }
            return Ok(store.clone());
        }

        let path = module_storage_path(module_id);
        let store = ModuleStorage {
            state: Rc::new(RefCell::new(ModuleStorageState {
                path,
                options,
                generation: 0,
                pending: None,
            })),
        };
        stores.insert(module_id.to_string(), store.clone());
        Ok(store)
    }

    /// Flushes all queued writes. Called by the application during shutdown.
    pub fn flush_all(&self) -> Result<(), ModuleStorageError> {
        let stores: Vec<ModuleStorage> = self.stores.borrow().values().cloned().collect();
        let mut first_error = None;
        for store in stores {
            if let Err(err) = store.flush() {
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

fn valid_module_id(module_id: &str) -> bool {
    !module_id.is_empty()
        && module_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn module_storage_path(module_id: &str) -> PathBuf {
    gtk4::glib::user_config_dir()
        .join("lily-dashboard")
        .join("modules")
        .join(format!("{}.json", module_id))
}

fn flush_storage_state(state: &Rc<RefCell<ModuleStorageState>>) -> Result<(), ModuleStorageError> {
    let (path, sensitive, data) = {
        let mut state = state.borrow_mut();
        let Some(data) = state.pending.take() else {
            return Ok(());
        };
        (state.path.clone(), state.options.sensitive, data)
    };
    if let Err(err) = write_json_atomically(&path, &data, sensitive) {
        state.borrow_mut().pending = Some(data);
        return Err(ModuleStorageError(err.to_string()));
    }
    Ok(())
}

fn write_json_atomically(path: &Path, data: &[u8], sensitive: bool) -> std::io::Result<()> {
    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    let temp_path = parent.join(format!(
        ".{}.{}.{}.tmp",
        file_name,
        std::process::id(),
        NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let mut created = false;
    let result = (|| {
        let mut temp = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(if sensitive { 0o600 } else { 0o666 })
            .open(&temp_path)?;
        created = true;
        temp.write_all(data)?;
        temp.sync_all()?;
        if sensitive {
            fs::set_permissions(&temp_path, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&temp_path, path)?;
        if let Ok(dir) = OpenOptions::new().read(true).open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() && created {
        let _ = fs::remove_file(temp_path);
    }
    result
}

#[derive(Clone, Debug, PartialEq)]
pub enum DashboardEvent {
    ThemeChanged,
    WallpaperChanged,
    MonitorChanged,
    LockerLocked,
    DrawerToggled {
        open: bool,
    },
    StyleReloaded,
    Custom {
        topic: String,
        payload: serde_json::Value,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SubscriptionId(u64);

type EventCallback = Rc<dyn Fn(&DashboardEvent)>;

#[derive(Default)]
struct EventBusState {
    next_id: u64,
    subscribers: HashMap<SubscriptionId, (Option<String>, EventCallback)>,
}

/// Main-thread event bus. Each module-scoped handle automatically tags its subscriptions,
/// allowing the dashboard to remove them when that module is unloaded or disabled.
#[derive(Clone, Default)]
pub struct ModuleEventBus {
    state: Rc<RefCell<EventBusState>>,
    owner: Option<String>,
}

impl ModuleEventBus {
    pub fn scoped(&self, module_id: impl Into<String>) -> Self {
        Self {
            state: self.state.clone(),
            owner: Some(module_id.into()),
        }
    }

    pub fn subscribe(&self, callback: impl Fn(&DashboardEvent) + 'static) -> SubscriptionId {
        let mut state = self.state.borrow_mut();
        state.next_id = state.next_id.wrapping_add(1);
        let id = SubscriptionId(state.next_id);
        state
            .subscribers
            .insert(id, (self.owner.clone(), Rc::new(callback)));
        id
    }

    pub fn unsubscribe(&self, id: SubscriptionId) -> bool {
        self.state.borrow_mut().subscribers.remove(&id).is_some()
    }

    pub fn unsubscribe_owner(&self, module_id: &str) {
        self.state
            .borrow_mut()
            .subscribers
            .retain(|_, (owner, _)| owner.as_deref() != Some(module_id));
    }

    pub fn clear(&self) {
        self.state.borrow_mut().subscribers.clear();
    }

    pub fn publish(&self, event: DashboardEvent) {
        let callbacks: Vec<EventCallback> = self
            .state
            .borrow()
            .subscribers
            .values()
            .map(|(_, callback)| callback.clone())
            .collect();
        for callback in callbacks {
            callback(&event);
        }
    }

    pub fn publish_custom(&self, namespace: &str, event: &str, payload: serde_json::Value) {
        self.publish(DashboardEvent::Custom {
            topic: format!("{}:{}", namespace, event),
            payload,
        });
    }
}

thread_local! {
    static GLOBAL_EVENT_BUS: RefCell<Option<ModuleEventBus>> = const { RefCell::new(None) };
}

pub fn register_global_event_bus(events: ModuleEventBus) {
    GLOBAL_EVENT_BUS.with(|slot| *slot.borrow_mut() = Some(events));
}

pub fn publish_global_event(event: DashboardEvent) {
    let events = GLOBAL_EVENT_BUS.with(|slot| slot.borrow().clone());
    if let Some(events) = events {
        events.publish(event);
    }
}

pub fn clear_global_event_bus() {
    GLOBAL_EVENT_BUS.with(|slot| *slot.borrow_mut() = None);
}

#[derive(Clone)]
pub struct ModuleContext {
    pub popover_guard: Rc<Cell<usize>>,
    pub close_drawer: Rc<dyn Fn()>,
    pub reload_theme: Rc<dyn Fn()>,
    pub apply_tabs: Rc<dyn Fn()>,
    pub switch_tab: Rc<dyn Fn(&str)>,
    pub storage: ModuleStorageManager,
    pub events: ModuleEventBus,
}

impl ModuleContext {
    pub fn storage(&self, module_id: &str) -> Result<ModuleStorage, ModuleStorageError> {
        self.storage.storage(module_id)
    }

    pub fn storage_with_options(
        &self,
        module_id: &str,
        options: ModuleStorageOptions,
    ) -> Result<ModuleStorage, ModuleStorageError> {
        self.storage.storage_with_options(module_id, options)
    }

    pub fn for_module(&self, module_id: &str) -> Self {
        let mut context = self.clone();
        context.events = self.events.scoped(module_id);
        context
    }
}

#[cfg(test)]
mod module_api_tests {
    use super::*;

    fn temp_json_path() -> PathBuf {
        static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "lily-dashboard-module-api-{}-{}.json",
            std::process::id(),
            NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn module_ids_cannot_escape_storage_directory() {
        assert!(valid_module_id("third-party_module-1"));
        assert!(!valid_module_id(""));
        assert!(!valid_module_id("../outside"));
        assert!(!valid_module_id("nested/module"));
    }

    #[test]
    fn scoped_subscriptions_are_removed_with_their_module() {
        let events = ModuleEventBus::default();
        let module_events = events.scoped("example");
        let called = Rc::new(Cell::new(0));
        let called_cb = called.clone();
        module_events.subscribe(move |_| called_cb.set(called_cb.get() + 1));

        events.publish(DashboardEvent::ThemeChanged);
        assert_eq!(called.get(), 1);
        events.unsubscribe_owner("example");
        events.publish(DashboardEvent::StyleReloaded);
        assert_eq!(called.get(), 1);
    }

    #[test]
    fn custom_events_keep_namespaced_topic_and_json_payload() {
        let events = ModuleEventBus::default();
        let observed = Rc::new(RefCell::new(None));
        let observed_cb = observed.clone();
        events.subscribe(move |event| {
            if let DashboardEvent::Custom { topic, payload } = event {
                *observed_cb.borrow_mut() = Some((topic.clone(), payload.clone()));
            }
        });

        events.publish_custom(
            "pomodoro",
            "finished",
            serde_json::json!({"cycles": 4}),
        );
        assert_eq!(
            observed.borrow().as_ref(),
            Some(&(
                "pomodoro:finished".to_string(),
                serde_json::json!({"cycles": 4})
            ))
        );
    }

    #[test]
    fn sensitive_json_write_is_atomic_and_owner_only() {
        let path = temp_json_path();
        write_json_atomically(&path, br#"{"value":1}"#, true).unwrap();
        write_json_atomically(&path, br#"{"value":2}"#, true).unwrap();

        assert_eq!(fs::read(&path).unwrap(), br#"{"value":2}"#);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::read_dir(path.parent().unwrap())
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .contains(path.file_name().unwrap().to_string_lossy().as_ref()))
                .count(),
            1
        );
        let _ = fs::remove_file(path);
    }
}

pub struct ModuleHandle {
    pub widget: Widget,
    /// Optional 400px slide-out detail pane attached to the main drawer (e.g. Plans, System).
    pub detail_pane: Option<Widget>,
    /// Optional callback invoked whenever the user switches TO this tab.
    pub on_show: Option<Rc<dyn Fn()>>,
    /// Optional callback invoked whenever the user switches AWAY from this tab.
    pub on_hide: Option<Rc<dyn Fn()>>,
}

impl ModuleHandle {
    pub fn simple(widget: impl IsA<Widget>) -> Self {
        Self {
            widget: widget.upcast(),
            detail_pane: None,
            on_show: None,
            on_hide: None,
        }
    }
}

#[derive(Clone, Copy)]
pub struct ModuleDescriptor {
    pub id: &'static str,
    pub title: &'static str,
    pub lifecycle: ModuleLifecycle,
    pub build: fn(&ModuleContext) -> ModuleHandle,
    pub init: Option<fn()>,
    pub shutdown: Option<fn()>,
    pub on_visibility: Option<fn(bool)>,
}

// ==========================================
// DECOUPLED SIDEBAR TAB BADGES (e.g. Timers live countdown)
// ==========================================

thread_local! {
    static SIDEBAR_BADGE_CB: std::cell::RefCell<Option<Rc<dyn Fn(&str, Option<&str>)>>> =
        const { std::cell::RefCell::new(None) };
}

pub fn register_sidebar_badge_cb(cb: Rc<dyn Fn(&str, Option<&str>)>) {
    SIDEBAR_BADGE_CB.with(|slot| {
        *slot.borrow_mut() = Some(cb);
    });
}

pub fn set_sidebar_badge(tab_id: &str, badge: Option<&str>) {
    SIDEBAR_BADGE_CB.with(|slot| {
        if let Some(ref cb) = *slot.borrow() {
            cb(tab_id, badge);
        }
    });
}

// ==========================================
// VIEWPORT OFFSCREEN GPU SHADER / SHADOW CULLER
// ==========================================
//
// `GtkBox` inside `GtkScrolledWindow` snapshots ALL children on every scroll frame even when
// 80%+ of rows are hundreds of pixels outside the visible viewport clip. With heavy user CSS
// themes (9-layer gradients, blurred inset/outset box-shadows, infinite @keyframes), offscreen
// widgets otherwise generate 1,000+ redundant GSK render nodes per frame.
//
// `attach_viewport_culler` toggles `.lily-offscreen` (paint-only: strips gradients, shadows,
// and animations without altering widget dimensions or scroll height) on children outside a
// generous ±320px overscan window, checking only on ≥140px scroll steps or content resize.

fn apply_cull_pass(scrolled: &gtk4::ScrolledWindow, content_box: &gtk4::Box) {
    let view_h = scrolled.height() as f32;
    if view_h <= 16.0 {
        return;
    }
    let min_y = -320.0_f32;
    let max_y = view_h + 320.0_f32;

    let cull_one = |w: &Widget| {
        if !w.is_visible() {
            return;
        }
        // Never cull focused widgets so keyboard / Vim navigation stays seamless
        if w.has_focus() || w.focus_child().is_some() {
            if w.has_css_class("lily-offscreen") {
                w.remove_css_class("lily-offscreen");
            }
            return;
        }
        let Some(bounds) = w.compute_bounds(scrolled) else {
            return;
        };
        let h = bounds.height();
        if h <= 0.5 {
            return;
        }
        let y = bounds.y();
        let is_off = (y + h) < min_y || y > max_y;
        if is_off {
            if !w.has_css_class("lily-settled") {
                w.add_css_class("lily-settled");
            }
            if !w.has_css_class("lily-offscreen") {
                w.add_css_class("lily-offscreen");
            }
        } else if w.has_css_class("lily-offscreen") {
            w.remove_css_class("lily-offscreen");
        }
    };

    let mut child = content_box.first_child();
    while let Some(c) = child {
        let next = c.next_sibling();
        // If a child is a tall FlowBox (e.g. Wallpapers tile grid) or tall inner section Box
        // (e.g. `theme_content_box` or an expanded Settings category), cull its children
        // individually rather than treating the whole wrapper as one tall block!
        if c.height() as f32 > view_h + 360.0
            && (c.clone().downcast::<gtk4::FlowBox>().is_ok()
                || c.clone().downcast::<gtk4::Box>().is_ok())
        {
            if c.has_css_class("lily-offscreen") {
                c.remove_css_class("lily-offscreen");
            }
            let mut sub = c.first_child();
            while let Some(item) = sub {
                let next_item = item.next_sibling();
                if item.height() as f32 > view_h + 360.0
                    && item.clone().downcast::<gtk4::FlowBox>().is_ok()
                {
                    if item.has_css_class("lily-offscreen") {
                        item.remove_css_class("lily-offscreen");
                    }
                    let mut leaf = item.first_child();
                    while let Some(lf) = leaf {
                        let next_lf = lf.next_sibling();
                        cull_one(&lf);
                        leaf = next_lf;
                    }
                } else {
                    cull_one(&item);
                }
                sub = next_item;
            }
            child = next;
            continue;
        }
        cull_one(&c);
        child = next;
    }
}

pub fn refresh_viewport_culler(scrolled: &gtk4::ScrolledWindow, content_box: &gtk4::Box) {
    let sc_w = scrolled.downgrade();
    let bx_w = content_box.downgrade();
    gtk4::glib::idle_add_local_once(move || {
        if let (Some(sc), Some(bx)) = (sc_w.upgrade(), bx_w.upgrade()) {
            apply_cull_pass(&sc, &bx);
        }
    });
}

pub fn attach_viewport_culler(scrolled: &gtk4::ScrolledWindow, content_box: &gtk4::Box) {
    let vadj = scrolled.vadjustment();
    let last_cull_y = Rc::new(Cell::new(-10_000.0_f64));
    let pending_idle = Rc::new(Cell::new(false));

    {
        let sc_w = scrolled.downgrade();
        let bx_w = content_box.downgrade();
        let last_y = last_cull_y.clone();
        vadj.connect_value_changed(move |adj| {
            let val = adj.value();
            if (val - last_y.get()).abs() < 140.0 {
                return;
            }
            last_y.set(val);
            if let (Some(sc), Some(bx)) = (sc_w.upgrade(), bx_w.upgrade()) {
                apply_cull_pass(&sc, &bx);
            }
        });
    }

    let schedule_recheck = {
        let sc_w = scrolled.downgrade();
        let bx_w = content_box.downgrade();
        let last_y = last_cull_y;
        let pend = pending_idle;
        Rc::new(move |adj_val: f64| {
            if pend.get() {
                return;
            }
            pend.set(true);
            let sc_i = sc_w.clone();
            let bx_i = bx_w.clone();
            let ly = last_y.clone();
            let p_done = pend.clone();
            gtk4::glib::idle_add_local_once(move || {
                p_done.set(false);
                ly.set(adj_val);
                if let (Some(sc), Some(bx)) = (sc_i.upgrade(), bx_i.upgrade()) {
                    apply_cull_pass(&sc, &bx);
                }
            });
        })
    };

    {
        let sched = schedule_recheck.clone();
        vadj.connect_upper_notify(move |adj| {
            sched(adj.value());
        });
    }
    {
        let sched = schedule_recheck;
        vadj.connect_page_size_notify(move |adj| {
            sched(adj.value());
        });
    }
}

// ==========================================
// DECOUPLED VAULT BRIDGE (Locker <-> Passwords)
// ==========================================

struct VaultBridge {
    load_or_create: fn() -> Result<String, String>,
    save: fn(&str) -> Result<(), String>,
}

static VAULT_BRIDGE: OnceLock<Mutex<Option<VaultBridge>>> = OnceLock::new();
static RAM_WIPE_HOOKS: OnceLock<Mutex<Vec<fn()>>> = OnceLock::new();
static SOUND_PLAYER_HOOK: OnceLock<Mutex<Option<fn(&str)>>> = OnceLock::new();

pub fn register_sound_player(cb: fn(&str)) {
    let lock = SOUND_PLAYER_HOOK.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(cb);
    }
}

#[allow(dead_code)]
pub fn play_sound(event: &str) {
    let lock = SOUND_PLAYER_HOOK.get_or_init(|| Mutex::new(None));
    let func = lock.lock().ok().and_then(|g| *g);
    if let Some(f) = func {
        f(event);
    }
}

pub fn register_vault_bridge(
    load_or_create: fn() -> Result<String, String>,
    save: fn(&str) -> Result<(), String>,
) {
    let lock = VAULT_BRIDGE.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(VaultBridge {
            load_or_create,
            save,
        });
    }
}

pub fn load_or_create_vault_passwords() -> Result<String, String> {
    let lock = VAULT_BRIDGE.get_or_init(|| Mutex::new(None));
    let func = lock
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|b| b.load_or_create));
    match func {
        Some(f) => f(),
        None => Err("Locker module is not installed in modules/.".to_string()),
    }
}

pub fn save_vault_passwords(content: &str) -> Result<(), String> {
    let lock = VAULT_BRIDGE.get_or_init(|| Mutex::new(None));
    let func = lock.lock().ok().and_then(|g| g.as_ref().map(|b| b.save));
    match func {
        Some(f) => f(content),
        None => Err("Locker module is not installed in modules/.".to_string()),
    }
}

pub fn register_ram_wipe_hook(hook: fn()) {
    let lock = RAM_WIPE_HOOKS.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(mut hooks) = lock.lock() {
        hooks.push(hook);
    }
}

pub fn trigger_ram_wipe() {
    let lock = RAM_WIPE_HOOKS.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(hooks) = lock.lock() {
        for f in hooks.iter() {
            f();
        }
    }
}

// ==========================================
// SHARED QUICK-CAPTURE & COLOR PICKER
// (Works even in an "empty" build with no system.rs)
// ==========================================

static LAST_PICKED_COLOR: Mutex<Option<(u8, u8, u8)>> = Mutex::new(None);

#[allow(dead_code)]
pub fn last_picked_color() -> Option<(u8, u8, u8)> {
    LAST_PICKED_COLOR.lock().ok().and_then(|g| *g)
}

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub enum CaptureMode {
    RegionEditor,
    Monitor,
    Full,
    RegionOcr,
}

/// Closes the dashboard drawer, waits for the slide-out animation, then runs
/// the configured screenshot tool (`lumine-capture`, `hyprshot`, `grimblast`, `grim-slurp`, or custom).
pub fn launch_capture(mode: CaptureMode, close_drawer: &Rc<dyn Fn()>) {
    close_drawer();
    let tools = crate::config::get().tools;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(380));
        let shell_cmd: String = match tools.screenshot_tool.as_str() {
            "lumine-capture" => match mode {
                CaptureMode::RegionEditor => "lumine-capture".to_string(),
                CaptureMode::Monitor => "lumine-capture -m".to_string(),
                CaptureMode::Full => "lumine-capture -f".to_string(),
                CaptureMode::RegionOcr => "lumine-capture -r ocr -t c".to_string(),
            },
            "hyprshot" => match mode {
                CaptureMode::RegionEditor | CaptureMode::RegionOcr => {
                    "hyprshot -m region --clipboard-only".to_string()
                }
                CaptureMode::Monitor => "hyprshot -m output --clipboard-only".to_string(),
                CaptureMode::Full => "hyprshot -m output -m active --clipboard-only".to_string(),
            },
            "grimblast" => match mode {
                CaptureMode::RegionEditor | CaptureMode::RegionOcr => {
                    "grimblast copy area".to_string()
                }
                CaptureMode::Monitor => "grimblast copy output".to_string(),
                CaptureMode::Full => "grimblast copy screen".to_string(),
            },
            "grim-slurp" => match mode {
                CaptureMode::RegionEditor | CaptureMode::RegionOcr => {
                    "grim -g \"$(slurp)\" - | wl-copy".to_string()
                }
                CaptureMode::Monitor | CaptureMode::Full => "grim - | wl-copy".to_string(),
            },
            _ => match mode {
                CaptureMode::RegionEditor => tools.screenshot_region_cmd,
                CaptureMode::Monitor => tools.screenshot_monitor_cmd,
                CaptureMode::Full => tools.screenshot_full_cmd,
                CaptureMode::RegionOcr => tools.screenshot_ocr_cmd,
            },
        };
        if !shell_cmd.trim().is_empty() {
            let _ = Command::new("sh").args(["-c", &shell_cmd]).spawn();
        }
    });
}

pub fn launch_color_picker(close_drawer: &Rc<dyn Fn()>) {
    launch_color_picker_with_cb(close_drawer, None);
}

pub fn launch_color_picker_with_cb(
    close_drawer: &Rc<dyn Fn()>,
    on_picked: Option<Box<dyn FnOnce() + Send>>,
) {
    close_drawer();
    let tools = crate::config::get().tools;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(380));

        let picked_rgb: Option<(u8, u8, u8)> = match tools.color_picker_tool.as_str() {
            "hyprpicker" => Command::new("hyprpicker")
                .args(["-a", "-f", "hex"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| parse_hex_u8(&String::from_utf8_lossy(&o.stdout))),
            "custom" => {
                if tools.color_picker_cmd.trim().is_empty() {
                    None
                } else {
                    Command::new("sh")
                        .args(["-c", &tools.color_picker_cmd])
                        .output()
                        .ok()
                        .filter(|o| o.status.success())
                        .and_then(|o| parse_hex_u8(&String::from_utf8_lossy(&o.stdout)))
                }
            }
            _ => (|| {
                let slurp_out = Command::new("slurp").arg("-p").output().ok()?;
                if !slurp_out.status.success() {
                    return None;
                }
                let geom = String::from_utf8_lossy(&slurp_out.stdout)
                    .trim()
                    .to_string();
                if geom.is_empty() {
                    return None;
                }
                let grim_out = Command::new("grim")
                    .args(["-g", &geom, "-t", "ppm", "-"])
                    .output()
                    .ok()?;
                if !grim_out.status.success()
                    || !grim_out.stdout.starts_with(b"P6")
                    || grim_out.stdout.len() < 3
                {
                    return None;
                }
                let len = grim_out.stdout.len();
                Some((
                    grim_out.stdout[len - 3],
                    grim_out.stdout[len - 2],
                    grim_out.stdout[len - 1],
                ))
            })(),
        };

        let Some((r, g, b)) = picked_rgb else {
            return;
        };
        let hex = format!("#{:02x}{:02x}{:02x}", r, g, b);
        let rgb = format!("rgb({}, {}, {})", r, g, b);

        if let Ok(mut guard) = LAST_PICKED_COLOR.lock() {
            *guard = Some((r, g, b));
        }

        if tools.color_picker_tool == "builtin" {
            let _ = Command::new("wl-copy").args(["--", &hex]).status();
            let _ = Command::new("notify-send")
                .args([
                    "-a",
                    "Lily Dashboard",
                    "Color Picked (Copied)",
                    &format!("{}  •  {}", hex, rgb),
                ])
                .spawn();
        }

        if let Some(cb) = on_picked {
            cb();
        }
    });
}

fn parse_hex_u8(raw: &str) -> Option<(u8, u8, u8)> {
    let clean = raw.trim().trim_start_matches('#');
    if clean.len() >= 6 {
        let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
        let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
        let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
        Some((r, g, b))
    } else {
        None
    }
}
