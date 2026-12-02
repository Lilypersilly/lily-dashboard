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
//! // @dash-hooks: init, shutdown, visibility, search
//! // Dashpendencies: reqwest = "0.12", chrono = "0.4"
//! ```

use gtk4::prelude::*;
use gtk4::Widget;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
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
pub enum ModuleKind {
    Tab,
    Overlay,
}

impl Default for ModuleKind {
    fn default() -> Self {
        Self::Tab
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CoreEvent {
    ThemeChanged,
    WallpaperChanged,
    MonitorChanged,
    LockerLocked,
    DrawerToggled(bool),
    StyleReloaded,
}

pub type SubscriptionId = u64;

/// One lightweight search hit. Providers should return at most a small number of
/// in-memory results and keep `query` fast enough to run on the GTK main thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchResult {
    pub title: String,
    pub subtitle: Option<String>,
    pub icon: Option<String>,
    pub score: i32,
    pub action_id: String,
}

impl SearchResult {
    pub fn new(title: impl Into<String>, action_id: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            icon: None,
            score: 0,
            action_id: action_id.into(),
        }
    }

    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn icon(mut self, icon: impl Into<String>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    pub fn score(mut self, score: i32) -> Self {
        self.score = score;
        self
    }
}

#[derive(Clone)]
pub struct SearchProvider {
    pub id: String,
    pub title: String,
    pub prefixes: Vec<String>,
    pub global: bool,
    query: Rc<dyn Fn(&str) -> Vec<SearchResult>>,
    execute: Rc<dyn Fn(&str)>,
}

impl SearchProvider {
    pub fn new<Q, E>(
        id: impl Into<String>,
        title: impl Into<String>,
        prefixes: impl IntoIterator<Item = impl Into<String>>,
        query: Q,
        execute: E,
    ) -> Self
    where
        Q: Fn(&str) -> Vec<SearchResult> + 'static,
        E: Fn(&str) + 'static,
    {
        Self {
            id: id.into(),
            title: title.into(),
            prefixes: prefixes
                .into_iter()
                .map(|prefix| prefix.into().trim().to_lowercase())
                .filter(|prefix| !prefix.is_empty())
                .collect(),
            global: true,
            query: Rc::new(query),
            execute: Rc::new(execute),
        }
    }

    pub fn global(mut self, enabled: bool) -> Self {
        self.global = enabled;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub provider_id: String,
    pub provider_title: String,
    pub result: SearchResult,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchBatch {
    pub results: Vec<SearchMatch>,
    pub prefix_triggered: bool,
}

/// Shared synchronous registry for fast, in-memory providers.
///
/// Each provider is capped at eight results and each query at 32 results. Provider
/// callbacks run on the GTK main thread and must not perform blocking I/O. Providers
/// should return their best-scoring results first.
#[derive(Clone, Default)]
pub struct SearchRegistry {
    providers: Rc<RefCell<Vec<SearchProvider>>>,
}

impl SearchRegistry {
    pub fn register(&self, provider: SearchProvider) {
        let mut providers = self.providers.borrow_mut();
        providers.retain(|existing| existing.id != provider.id);
        providers.push(provider);
    }

    pub fn query(&self, input: &str) -> SearchBatch {
        const PROVIDER_RESULT_LIMIT: usize = 8;
        const TOTAL_RESULT_LIMIT: usize = 32;

        let input = input.trim();
        if input.is_empty() {
            return SearchBatch::default();
        }

        let providers = self.providers.borrow().clone();
        let lower = input.to_lowercase();
        let matched_prefix = providers.iter().find_map(|provider| {
            provider
                .prefixes
                .iter()
                .find(|prefix| {
                    lower.strip_prefix(prefix.as_str()).is_some_and(|tail| {
                        prefix.ends_with(':')
                            || tail.chars().next().is_some_and(char::is_whitespace)
                    })
                })
                .map(|prefix| (provider.id.clone(), prefix.len()))
        });

        let (query, selected_provider) = if let Some((id, prefix_len)) = matched_prefix {
            (input[prefix_len..].trim(), Some(id))
        } else {
            (input, None)
        };
        let mut results = Vec::new();

        for provider in providers {
            if selected_provider
                .as_ref()
                .is_some_and(|selected| selected != &provider.id)
                || (selected_provider.is_none() && !provider.global)
            {
                continue;
            }
            let mut provider_results = (provider.query)(query);
            provider_results.truncate(PROVIDER_RESULT_LIMIT);
            provider_results
                .sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
            for result in provider_results {
                results.push(SearchMatch {
                    provider_id: provider.id.clone(),
                    provider_title: provider.title.clone(),
                    result,
                });
            }
        }

        results.sort_by(|a, b| {
            b.result
                .score
                .cmp(&a.result.score)
                .then_with(|| a.provider_title.cmp(&b.provider_title))
                .then_with(|| a.result.title.cmp(&b.result.title))
        });
        results.truncate(TOTAL_RESULT_LIMIT);

        SearchBatch {
            results,
            prefix_triggered: selected_provider.is_some(),
        }
    }

    pub fn execute(&self, result: &SearchMatch) {
        let provider = self
            .providers
            .borrow()
            .iter()
            .find(|provider| provider.id == result.provider_id)
            .cloned();
        if let Some(provider) = provider {
            (provider.execute)(&result.result.action_id);
        }
    }
}

#[derive(Clone)]
struct EventBusInner {
    next_id: Rc<Cell<SubscriptionId>>,
    core_subscribers: Rc<RefCell<HashMap<SubscriptionId, Rc<dyn Fn(&CoreEvent)>>>>,
    custom_subscribers: Rc<RefCell<HashMap<SubscriptionId, (String, Rc<dyn Fn(&str, &str)>)>>>,
}

#[derive(Clone)]
pub struct EventBus {
    inner: EventBusInner,
}

impl EventBus {
    pub fn new() -> Self {
        Self {
            inner: EventBusInner {
                next_id: Rc::new(Cell::new(1)),
                core_subscribers: Rc::new(RefCell::new(HashMap::new())),
                custom_subscribers: Rc::new(RefCell::new(HashMap::new())),
            },
        }
    }

    pub fn subscribe<F>(&self, callback: F) -> SubscriptionGuard
    where
        F: Fn(&CoreEvent) + 'static,
    {
        let id = self.inner.next_id.get();
        self.inner.next_id.set(id.wrapping_add(1));
        self.inner
            .core_subscribers
            .borrow_mut()
            .insert(id, Rc::new(callback));
        SubscriptionGuard {
            bus: self.clone(),
            id,
        }
    }

    pub fn subscribe_custom<F>(&self, topic: impl Into<String>, callback: F) -> SubscriptionGuard
    where
        F: Fn(&str, &str) + 'static,
    {
        let id = self.inner.next_id.get();
        self.inner.next_id.set(id.wrapping_add(1));
        self.inner
            .custom_subscribers
            .borrow_mut()
            .insert(id, (topic.into(), Rc::new(callback)));
        SubscriptionGuard {
            bus: self.clone(),
            id,
        }
    }

    pub fn publish(&self, event: CoreEvent) {
        emit_event_pulse();
        for callback in self.inner.core_subscribers.borrow().values() {
            callback(&event);
        }
    }

    pub fn publish_custom(&self, topic: &str, payload: &str) {
        emit_event_pulse();
        let matches: Vec<_> = self
            .inner
            .custom_subscribers
            .borrow()
            .iter()
            .filter_map(|(id, (sub_topic, cb))| (sub_topic == topic).then(|| (*id, cb.clone())))
            .collect();
        for (_, callback) in matches {
            callback(topic, payload);
        }
    }

    pub fn unsubscribe(&self, id: SubscriptionId) {
        self.inner.core_subscribers.borrow_mut().remove(&id);
        self.inner.custom_subscribers.borrow_mut().remove(&id);
    }
}

pub struct SubscriptionGuard {
    bus: EventBus,
    id: SubscriptionId,
}

impl Drop for SubscriptionGuard {
    fn drop(&mut self) {
        self.bus.unsubscribe(self.id);
    }
}

#[derive(Clone, Debug)]
pub struct MonitorInfo {
    pub logical_width: i32,
    pub logical_height: i32,
    pub scale_factor: f64,
}

impl Default for MonitorInfo {
    fn default() -> Self {
        Self {
            logical_width: 0,
            logical_height: 0,
            scale_factor: 1.0,
        }
    }
}

#[derive(Clone)]
pub struct ModuleStorage {
    inner: Rc<RefCell<ModuleStorageInner>>,
}

struct ModuleStorageInner {
    path: PathBuf,
    sensitive: bool,
    debounce_ms: u64,
    dirty: bool,
    pending: Option<Vec<u8>>,
}

impl ModuleStorage {
    pub fn new(module_id: &str, sensitive: bool) -> Self {
        let mut root = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from(".config"));
        root.push("lily-dashboard/modules");
        let _ = std::fs::create_dir_all(&root);
        let path = root.join(format!("{}.json", module_id));
        Self {
            inner: Rc::new(RefCell::new(ModuleStorageInner {
                path,
                sensitive,
                debounce_ms: 900,
                dirty: false,
                pending: None,
            })),
        }
    }

    pub fn debounce(self, milliseconds: u64) -> Self {
        self.inner.borrow_mut().debounce_ms = milliseconds;
        self
    }

    pub fn load<T: DeserializeOwned>(&self) -> Option<T> {
        let path = self.inner.borrow().path.clone();
        let bytes = std::fs::read(path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save<T: Serialize>(&self, value: &T) {
        let Ok(json) = serde_json::to_vec_pretty(value) else {
            return;
        };
        let inner = self.inner.clone();
        {
            let mut guard = inner.borrow_mut();
            guard.dirty = true;
            guard.pending = Some(json);
        }
        let delay = inner.borrow().debounce_ms;
        gtk4::glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            let (path, sensitive, json) = {
                let mut guard = inner.borrow_mut();
                if !guard.dirty {
                    return;
                }
                guard.dirty = false;
                let json = guard.pending.take().unwrap_or_default();
                (guard.path.clone(), guard.sensitive, json)
            };
            let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
            if std::fs::write(&tmp, &json).is_err() {
                return;
            }
            #[cfg(unix)]
            if sensitive {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            let _ = std::fs::rename(&tmp, &path);
        });
    }

    pub fn flush(&self) {
        let (path, sensitive, json) = {
            let mut guard = self.inner.borrow_mut();
            guard.dirty = false;
            let json = guard.pending.take();
            (guard.path.clone(), guard.sensitive, json)
        };
        if let Some(json) = json {
            let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
            if std::fs::write(&tmp, &json).is_ok() {
                #[cfg(unix)]
                if sensitive {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
                }
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
}

#[derive(Clone)]
pub struct ModuleContext {
    pub popover_guard: Rc<Cell<usize>>,
    pub close_drawer: Rc<dyn Fn()>,
    pub reload_theme: Rc<dyn Fn()>,
    pub apply_tabs: Rc<dyn Fn()>,
    pub switch_tab: Rc<dyn Fn(&str)>,
    pub events: EventBus,
    pub search: SearchRegistry,
    pub storages: Rc<RefCell<HashMap<String, ModuleStorage>>>,
    pub play_sound: Rc<dyn Fn(&str)>,
    pub monitor: Rc<RefCell<MonitorInfo>>,
}

impl ModuleContext {
    pub fn register_search_provider(&self, provider: SearchProvider) {
        self.search.register(provider);
    }

    pub fn storage(&self, module_id: &str) -> ModuleStorage {
        if let Some(existing) = self.storages.borrow().get(module_id) {
            return existing.clone();
        }
        let storage = ModuleStorage::new(module_id, false);
        self.storages
            .borrow_mut()
            .insert(module_id.to_string(), storage.clone());
        storage
    }

    pub fn sensitive_storage(&self, module_id: &str) -> ModuleStorage {
        if let Some(existing) = self.storages.borrow().get(module_id) {
            return existing.clone();
        }
        let storage = ModuleStorage::new(module_id, true);
        self.storages
            .borrow_mut()
            .insert(module_id.to_string(), storage.clone());
        storage
    }

    pub fn monitor_info(&self) -> MonitorInfo {
        self.monitor.borrow().clone()
    }

    pub fn flush_storage(&self, module_id: &str) {
        if let Some(storage) = self.storages.borrow().get(module_id) {
            storage.flush();
        }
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

#[derive(Clone)]
pub struct ModuleDescriptor {
    pub id: &'static str,
    pub title: &'static str,
    pub lifecycle: ModuleLifecycle,
    pub kind: ModuleKind,
    pub build: fn(&ModuleContext) -> ModuleHandle,
    pub build_system_tab: Option<fn(&ModuleContext) -> Widget>,
    pub system_tab_title: Option<&'static str>,
    pub init: Option<fn()>,
    pub search: Option<fn(&ModuleContext)>,
    pub shutdown: Option<fn()>,
    pub on_visibility: Option<fn(bool)>,
    pub on_drawer_state: Option<fn(bool)>,
}

impl Default for ModuleDescriptor {
    fn default() -> Self {
        Self {
            id: "unnamed",
            title: "Unnamed",
            lifecycle: ModuleLifecycle::Stateless,
            kind: ModuleKind::Tab,
            build: |_| ModuleHandle::simple(gtk4::Label::new(Some("Error"))),
            build_system_tab: None,
            system_tab_title: None,
            init: None,
            search: None,
            shutdown: None,
            on_visibility: None,
            on_drawer_state: None,
        }
    }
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
    let is_horiz = content_box.orientation() == gtk4::Orientation::Horizontal;
    let view_span = if is_horiz {
        scrolled.width() as f32
    } else {
        scrolled.height() as f32
    };
    if view_span <= 16.0 {
        return;
    }
    let min_pos = -320.0_f32;
    let max_pos = view_span + 320.0_f32;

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
        let span = if is_horiz {
            bounds.width()
        } else {
            bounds.height()
        };
        if span <= 0.5 {
            return;
        }
        let pos = if is_horiz { bounds.x() } else { bounds.y() };
        let is_off = (pos + span) < min_pos || pos > max_pos;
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
        if !is_horiz
            && c.height() as f32 > view_span + 360.0
            && (c.clone().downcast::<gtk4::FlowBox>().is_ok()
                || c.clone().downcast::<gtk4::Box>().is_ok())
        {
            if c.has_css_class("lily-offscreen") {
                c.remove_css_class("lily-offscreen");
            }
            let mut sub = c.first_child();
            while let Some(item) = sub {
                let next_item = item.next_sibling();
                if item.height() as f32 > view_span + 360.0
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
        let sched = schedule_recheck.clone();
        vadj.connect_page_size_notify(move |adj| {
            sched(adj.value());
        });
    }
    let hadj = scrolled.hadjustment();
    {
        let sc_w = scrolled.downgrade();
        let bx_w = content_box.downgrade();
        let last_x = Rc::new(Cell::new(-10_000.0_f64));
        hadj.connect_value_changed(move |adj| {
            let val = adj.value();
            if (val - last_x.get()).abs() < 140.0 {
                return;
            }
            last_x.set(val);
            if let (Some(sc), Some(bx)) = (sc_w.upgrade(), bx_w.upgrade()) {
                if bx.orientation() == gtk4::Orientation::Horizontal {
                    apply_cull_pass(&sc, &bx);
                }
            }
        });
    }
    {
        let sched = schedule_recheck.clone();
        hadj.connect_upper_notify(move |adj| {
            sched(adj.value());
        });
    }
    {
        let sched = schedule_recheck;
        hadj.connect_page_size_notify(move |adj| {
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

static EVENT_PULSE_HOOK: OnceLock<Mutex<Option<fn()>>> = OnceLock::new();

pub fn register_event_pulse_hook(cb: fn()) {
    let lock = EVENT_PULSE_HOOK.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(cb);
    }
}

fn emit_event_pulse() {
    let lock = EVENT_PULSE_HOOK.get_or_init(|| Mutex::new(None));
    let func = lock.lock().ok().and_then(|g| *g);
    if let Some(f) = func {
        f();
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

#[cfg(test)]
mod search_tests {
    use super::*;

    #[test]
    fn search_registry_routes_prefix_and_executes_result() {
        let registry = SearchRegistry::default();
        let executed = Rc::new(RefCell::new(None::<String>));
        let executed_cb = executed.clone();
        registry.register(SearchProvider::new(
            "plans",
            "Plans",
            ["p", "plan:"],
            |query| {
                if query.eq_ignore_ascii_case("today") {
                    vec![SearchResult::new("Today", "today").score(90)]
                } else {
                    Vec::new()
                }
            },
            move |action_id| *executed_cb.borrow_mut() = Some(action_id.to_string()),
        ));

        let batch = registry.query("P today");
        assert!(batch.prefix_triggered);
        assert_eq!(batch.results.len(), 1);
        assert_eq!(batch.results[0].result.title, "Today");
        registry.execute(&batch.results[0]);
        assert_eq!(executed.borrow().as_deref(), Some("today"));

        assert!(registry.query("plan:today").prefix_triggered);
    }

    #[test]
    fn search_registry_caps_and_ranks_results() {
        let registry = SearchRegistry::default();
        registry.register(SearchProvider::new(
            "many",
            "Many",
            std::iter::empty::<String>(),
            |_| {
                (0..12)
                    .map(|score| {
                        SearchResult::new(format!("Result {}", score), score.to_string())
                            .score(score)
                    })
                    .collect()
            },
            |_| {},
        ));

        let batch = registry.query("anything");
        assert_eq!(batch.results.len(), 8);
        assert_eq!(batch.results[0].result.score, 7);
        assert!(!batch.prefix_triggered);
    }

    #[test]
    fn prefix_only_provider_is_not_queried_globally() {
        let registry = SearchRegistry::default();
        registry.register(
            SearchProvider::new(
                "private",
                "Private",
                ["c"],
                |_| vec![SearchResult::new("Secret", "secret")],
                |_| {},
            )
            .global(false),
        );

        assert!(registry.query("secret").results.is_empty());
        assert_eq!(registry.query("c secret").results.len(), 1);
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
