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
    Shell,
}

impl Default for ModuleKind {
    fn default() -> Self {
        Self::Tab
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub enum CoreEvent {
    ThemeChanged,
    WallpaperChanged,
    MonitorChanged,
    LockerLocked,
    DrawerToggled(bool),
    StyleReloaded,
    TabChanged(String),
    SidebarBadgeChanged {
        tab_id: String,
        badge: Option<String>,
    },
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

    #[allow(dead_code)]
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

    #[allow(dead_code)]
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
        let subscribers: Vec<_> = self
            .inner
            .core_subscribers
            .borrow()
            .values()
            .cloned()
            .collect();
        for callback in subscribers {
            callback(&event);
        }
    }

    #[allow(dead_code)]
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
    pub connector: String,
}

impl Default for MonitorInfo {
    fn default() -> Self {
        Self {
            logical_width: 0,
            logical_height: 0,
            scale_factor: 1.0,
            connector: String::new(),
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

    #[allow(dead_code)]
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

    #[allow(dead_code)]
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

    #[allow(dead_code)]
    pub fn flush_storage(&self, module_id: &str) {
        if let Some(storage) = self.storages.borrow().get(module_id) {
            storage.flush();
        }
    }

    #[allow(dead_code)]
    pub fn palette(&self) -> ThemePalette {
        current_theme_palette()
    }

    #[allow(dead_code)]
    pub fn register_grade_bin(&self, bin: &crate::shaders::ColorGradeBin) {
        crate::shaders::register_aux_grade_bin(bin);
    }

    /// Wraps `content` inside the active Style Package's GLSL backdrop/overlay/post shaders
    /// and native GSK color grading (`ColorGradeBin`), bound to `window`.
    /// Defaults `follow_drawer_progress` to `false` (`u_drawer_progress = 1.0` while mapped)
    /// so persistent `@dash-kind: overlay` bars and HUDs remain visible when the drawer is closed.
    #[allow(dead_code)]
    pub fn wrap_with_style_shaders(
        &self,
        window: &impl IsA<gtk4::Window>,
        content: &impl IsA<Widget>,
    ) -> Widget {
        self.wrap_with_style_shaders_opts(window, content, false)
    }

    /// Like `wrap_with_style_shaders`, allowing overlay modules to choose whether
    /// `u_drawer_progress` tracks the main dashboard drawer slide (`true`) or stays at `1.0` (`false`).
    #[allow(dead_code)]
    pub fn wrap_with_style_shaders_opts(
        &self,
        window: &impl IsA<gtk4::Window>,
        content: &impl IsA<Widget>,
        follow_drawer_progress: bool,
    ) -> Widget {
        let backdrop_slot = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .hexpand(true)
            .vexpand(true)
            .can_target(false)
            .visible(false)
            .build();
        let overlay_slot = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .hexpand(true)
            .vexpand(true)
            .can_target(false)
            .visible(false)
            .build();
        let grade_bin = wrap_shader_stage(&backdrop_slot, &overlay_slot, content);

        let mouse_override = Rc::new(Cell::new((0.5f32, 0.5f32)));
        let host_id = crate::shaders::register_overlay_host(
            window,
            grade_bin.clone(),
            backdrop_slot,
            overlay_slot,
            mouse_override.clone(),
            follow_drawer_progress,
        );

        let motion = gtk4::EventControllerMotion::new();
        {
            let bin_w = grade_bin.downgrade();
            let m_ov = mouse_override;
            motion.connect_motion(move |_, x, y| {
                let Some(b) = bin_w.upgrade() else {
                    return;
                };
                let w = b.width().max(1) as f64;
                let h = b.height().max(1) as f64;
                m_ov.set((
                    (x / w).clamp(0.0, 1.0) as f32,
                    (1.0 - (y / h)).clamp(0.0, 1.0) as f32,
                ));
                crate::shaders::notify_overlay_mouse_moved(host_id);
            });
        }
        grade_bin.add_controller(motion);

        grade_bin.connect_map(move |_| {
            crate::shaders::notify_overlay_host_mapped(host_id, true);
        });
        grade_bin.connect_unmap(move |_| {
            crate::shaders::notify_overlay_host_mapped(host_id, false);
        });
        grade_bin.connect_destroy(move |_| {
            crate::shaders::unregister_overlay_host(host_id);
        });

        grade_bin.upcast()
    }
}

fn wrap_shader_stage(
    backdrop_slot: &gtk4::Box,
    overlay_slot: &gtk4::Box,
    content: &impl IsA<Widget>,
) -> crate::shaders::ColorGradeBin {
    let shader_overlay = gtk4::Overlay::builder()
        .hexpand(true)
        .vexpand(true)
        .build();
    shader_overlay.set_child(Some(backdrop_slot));
    shader_overlay.add_overlay(content);
    shader_overlay.set_measure_overlay(content, true);
    shader_overlay.add_overlay(overlay_slot);
    shader_overlay.set_measure_overlay(overlay_slot, false);

    let grade_bin = crate::shaders::ColorGradeBin::new();
    grade_bin.set_hexpand(true);
    grade_bin.set_vexpand(true);
    grade_bin.set_allow_post_process(true);
    grade_bin.set_child(Some(&shader_overlay));
    grade_bin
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
    pub build_shell: Option<fn(&ShellContext) -> ShellHandle>,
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
            build_shell: None,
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

#[allow(dead_code)]
pub fn shell_placeholder_build(_: &ModuleContext) -> ModuleHandle {
    ModuleHandle::simple(gtk4::Box::new(gtk4::Orientation::Vertical, 0))
}

// ==========================================
// LIVE THEME PALETTE FOR CUSTOM CAIRO / SHELLS
// ==========================================

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemePalette {
    pub bg_main: String,
    pub bg_pill: String,
    pub fg_main: String,
    pub accent1: String,
    pub accent2: String,
    pub selection: String,
}

impl Default for ThemePalette {
    fn default() -> Self {
        Self {
            bg_main: "#1c161e".to_string(),
            bg_pill: "#2a202d".to_string(),
            fg_main: "#fee4ff".to_string(),
            accent1: "#e975ca".to_string(),
            accent2: "#ffc2ff".to_string(),
            selection: "#bf40a1".to_string(),
        }
    }
}

#[allow(dead_code)]
impl ThemePalette {
    /// Parses a `#RRGGBB` or `RRGGBB` hex color into normalized `(r, g, b, a)` floats for Cairo.
    pub fn rgba(hex: &str, alpha: f64) -> (f64, f64, f64, f64) {
        let clean = hex.trim().trim_start_matches('#');
        if clean.len() >= 6 {
            if let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&clean[0..2], 16),
                u8::from_str_radix(&clean[2..4], 16),
                u8::from_str_radix(&clean[4..6], 16),
            ) {
                return (
                    r as f64 / 255.0,
                    g as f64 / 255.0,
                    b as f64 / 255.0,
                    alpha.clamp(0.0, 1.0),
                );
            }
        }
        (0.5, 0.5, 0.5, alpha.clamp(0.0, 1.0))
    }

    pub fn bg_main_rgba(&self, alpha: f64) -> (f64, f64, f64, f64) {
        Self::rgba(&self.bg_main, alpha)
    }

    pub fn bg_pill_rgba(&self, alpha: f64) -> (f64, f64, f64, f64) {
        Self::rgba(&self.bg_pill, alpha)
    }

    pub fn fg_main_rgba(&self, alpha: f64) -> (f64, f64, f64, f64) {
        Self::rgba(&self.fg_main, alpha)
    }

    pub fn accent1_rgba(&self, alpha: f64) -> (f64, f64, f64, f64) {
        Self::rgba(&self.accent1, alpha)
    }

    pub fn accent2_rgba(&self, alpha: f64) -> (f64, f64, f64, f64) {
        Self::rgba(&self.accent2, alpha)
    }

    pub fn selection_rgba(&self, alpha: f64) -> (f64, f64, f64, f64) {
        Self::rgba(&self.selection, alpha)
    }
}

static THEME_PALETTE: OnceLock<Mutex<ThemePalette>> = OnceLock::new();

fn ensure_hash_hex(hex: &str) -> String {
    let trimmed = hex.trim();
    if trimmed.starts_with('#') {
        trimmed.to_string()
    } else {
        format!("#{}", trimmed)
    }
}

pub fn update_theme_palette(
    bg_main: &str,
    bg_pill: &str,
    fg_main: &str,
    accent1: &str,
    accent2: &str,
    selection: &str,
) {
    let lock = THEME_PALETTE.get_or_init(|| Mutex::new(ThemePalette::default()));
    if let Ok(mut guard) = lock.lock() {
        *guard = ThemePalette {
            bg_main: ensure_hash_hex(bg_main),
            bg_pill: ensure_hash_hex(bg_pill),
            fg_main: ensure_hash_hex(fg_main),
            accent1: ensure_hash_hex(accent1),
            accent2: ensure_hash_hex(accent2),
            selection: ensure_hash_hex(selection),
        };
    }
}

#[allow(dead_code)]
pub fn current_theme_palette() -> ThemePalette {
    THEME_PALETTE
        .get_or_init(|| Mutex::new(ThemePalette::default()))
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

// ==========================================
// CONTAINER-SAFE WIDGET DETACH & POPOVER HELPERS
// ==========================================

/// Recursively pops down every visible `gtk4::Popover` in the widget tree so
/// closing, tearing down, or reparenting widgets never leaves an orphaned Wayland popup grab.
pub fn popdown_all_popovers(widget: &Widget) {
    if let Ok(pop) = widget.clone().downcast::<gtk4::Popover>() {
        if pop.is_visible() {
            pop.popdown();
        }
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        let next = c.next_sibling();
        popdown_all_popovers(&c);
        child = next;
    }
}

/// Pops down, clears, and unparents every descendant `gtk4::Popover` under `widget`.
/// Use right before removing/destroying dynamically built buttons (e.g. sidebar or
/// custom-shell tab buttons) that host context-menu `Popover`s via `set_parent()`,
/// so GTK4 never finalizes a parent widget with a live `Popover` child still attached.
/// Do NOT call on containers holding `MenuButton` / `DropDown` widgets that stay alive.
pub fn cleanup_popovers(widget: &Widget) {
    let mut child = widget.first_child();
    while let Some(c) = child {
        let next = c.next_sibling();
        if let Ok(pop) = c.clone().downcast::<gtk4::Popover>() {
            if pop.is_visible() {
                pop.popdown();
            }
            pop.set_child(None::<&Widget>);
            pop.unparent();
        } else {
            cleanup_popovers(&c);
        }
        child = next;
    }
}

/// Detaches a widget cleanly from any common GTK4 container (or `ColorGradeBin`)
/// so custom shells can freely reparent built-in `ShellSlotWidgets` or tabs.
pub fn detach_widget(w: &Widget) {
    let Some(parent) = w.parent() else {
        return;
    };
    if let Ok(bx) = parent.clone().downcast::<gtk4::Box>() {
        bx.remove(w);
    } else if let Ok(fx) = parent.clone().downcast::<gtk4::Fixed>() {
        fx.remove(w);
    } else if let Ok(gr) = parent.clone().downcast::<gtk4::Grid>() {
        gr.remove(w);
    } else if let Ok(ov) = parent.clone().downcast::<gtk4::Overlay>() {
        if ov.child().as_ref() == Some(w) {
            ov.set_child(None::<&Widget>);
        } else {
            ov.remove_overlay(w);
        }
    } else if let Ok(win) = parent.clone().downcast::<gtk4::Window>() {
        if win.child().as_ref() == Some(w) {
            win.set_child(None::<&Widget>);
        }
    } else if let Ok(sw) = parent.clone().downcast::<gtk4::ScrolledWindow>() {
        if sw.child().as_ref() == Some(w) {
            sw.set_child(None::<&Widget>);
        }
    } else if let Ok(vp) = parent.clone().downcast::<gtk4::Viewport>() {
        if vp.child().as_ref() == Some(w) {
            vp.set_child(None::<&Widget>);
        }
    } else if let Ok(fr) = parent.clone().downcast::<gtk4::Frame>() {
        if fr.child().as_ref() == Some(w) {
            fr.set_child(None::<&Widget>);
        }
    } else if let Ok(rev) = parent.clone().downcast::<gtk4::Revealer>() {
        if rev.child().as_ref() == Some(w) {
            rev.set_child(None::<&Widget>);
        }
    } else if let Ok(pan) = parent.clone().downcast::<gtk4::Paned>() {
        if pan.start_child().as_ref() == Some(w) {
            pan.set_start_child(None::<&Widget>);
        } else if pan.end_child().as_ref() == Some(w) {
            pan.set_end_child(None::<&Widget>);
        }
    } else if let Ok(cb) = parent.clone().downcast::<gtk4::CenterBox>() {
        if cb.start_widget().as_ref() == Some(w) {
            cb.set_start_widget(None::<&Widget>);
        } else if cb.center_widget().as_ref() == Some(w) {
            cb.set_center_widget(None::<&Widget>);
        } else if cb.end_widget().as_ref() == Some(w) {
            cb.set_end_widget(None::<&Widget>);
        }
    } else if let Ok(stk) = parent.clone().downcast::<gtk4::Stack>() {
        stk.remove(w);
    } else if let Ok(fb) = parent.clone().downcast::<gtk4::FlowBox>() {
        fb.remove(w);
    } else if let Ok(lb) = parent.clone().downcast::<gtk4::ListBox>() {
        lb.remove(w);
    } else if let Ok(bin) = parent.clone().downcast::<crate::shaders::ColorGradeBin>() {
        bin.set_child(None::<&Widget>);
    } else {
        w.unparent();
    }
}

// ==========================================
// `@dash-kind: shell` ESCAPE-HATCH API
// ==========================================

#[allow(dead_code)]
#[derive(Clone)]
pub struct ShellSlotWidgets {
    pub trigger: Widget,
    pub tab_list: Widget,
    pub main_panel: Widget,
    pub stack: gtk4::Stack,
    pub detail_host: Widget,
    pub workspaces: Widget,
    pub tray: Widget,
    pub weather: Widget,
    pub power_row: Widget,
    pub reload_btn: Widget,
}

#[allow(dead_code)]
impl ShellSlotWidgets {
    /// Detaches all nine outer built-in slot widgets from their current parents.
    pub fn detach_all(&self) {
        detach_widget(&self.trigger);
        detach_widget(&self.tab_list);
        detach_widget(&self.main_panel);
        detach_widget(&self.detail_host);
        detach_widget(&self.workspaces);
        detach_widget(&self.tray);
        detach_widget(&self.weather);
        detach_widget(&self.power_row);
        detach_widget(&self.reload_btn);
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct TabInfo {
    pub id: String,
    pub title: String,
    pub lifecycle: ModuleLifecycle,
    pub in_sidebar: bool,
    pub is_loaded: bool,
    pub badge: Option<String>,
}

#[allow(dead_code)]
pub struct MountedTab {
    pub id: String,
    pub title: String,
    pub widget: Widget,
    pub detail_pane: Option<Widget>,
    pub on_show: Option<Rc<dyn Fn()>>,
    pub on_hide: Option<Rc<dyn Fn()>>,
}

#[allow(dead_code)]
#[derive(Clone)]
pub struct ShellContext {
    pub app: gtk4::Application,
    pub module_ctx: ModuleContext,
    pub slots: ShellSlotWidgets,
    pub(crate) tabs_fn: Rc<dyn Fn() -> Vec<TabInfo>>,
    pub(crate) active_tab_fn: Rc<dyn Fn() -> Option<String>>,
    pub(crate) switch_tab_fn: Rc<dyn Fn(&str)>,
    pub(crate) ensure_tab_loaded_fn: Rc<dyn Fn(&str)>,
    pub(crate) kill_tab_fn: Rc<dyn Fn(&str, bool)>,
    pub(crate) mount_tab_standalone_fn: Rc<dyn Fn(&str) -> Option<MountedTab>>,
    pub(crate) is_open_fn: Rc<dyn Fn() -> bool>,
    pub(crate) set_open_fn: Rc<dyn Fn(bool)>,
    pub(crate) toggle_fn: Rc<dyn Fn()>,
    pub(crate) active_gdk_monitor_fn: Rc<dyn Fn() -> Option<gtk4::gdk::Monitor>>,
    pub(crate) bind_window_monitor_fn: Rc<dyn Fn(&gtk4::ApplicationWindow)>,
    pub(crate) attach_sound_hooks_fn: Rc<dyn Fn(&gtk4::ApplicationWindow)>,
    pub(crate) attach_keybinds_fn: Rc<dyn Fn(&gtk4::ApplicationWindow)>,
    pub(crate) sidebar_badge_fn: Rc<dyn Fn(&str) -> Option<String>>,
    pub(crate) fallback_fn: Rc<dyn Fn()>,
}

#[allow(dead_code)]
impl ShellContext {
    pub fn tabs(&self) -> Vec<TabInfo> {
        (self.tabs_fn)()
    }

    pub fn active_tab(&self) -> Option<String> {
        (self.active_tab_fn)()
    }

    pub fn switch_tab(&self, tab_id: &str) {
        (self.switch_tab_fn)(tab_id);
    }

    pub fn ensure_tab_loaded(&self, tab_id: &str) {
        (self.ensure_tab_loaded_fn)(tab_id);
    }

    pub fn kill_tab(&self, tab_id: &str, reopen: bool) {
        (self.kill_tab_fn)(tab_id, reopen);
    }

    /// Builds a fresh standalone instance of a `ModuleKind::Tab` module for hosting
    /// inside an independent floating layer-shell window or custom container.
    pub fn mount_tab_standalone(&self, tab_id: &str) -> Option<MountedTab> {
        (self.mount_tab_standalone_fn)(tab_id)
    }

    pub fn is_open(&self) -> bool {
        (self.is_open_fn)()
    }

    pub fn set_open(&self, open: bool) {
        (self.set_open_fn)(open);
    }

    pub fn toggle(&self) {
        (self.toggle_fn)();
    }

    pub fn monitor_info(&self) -> MonitorInfo {
        self.module_ctx.monitor_info()
    }

    pub fn active_gdk_monitor(&self) -> Option<gtk4::gdk::Monitor> {
        (self.active_gdk_monitor_fn)()
    }

    pub fn bind_window_to_active_monitor(&self, win: &gtk4::ApplicationWindow) {
        (self.bind_window_monitor_fn)(win);
    }

    pub fn attach_standard_sound_hooks(&self, win: &gtk4::ApplicationWindow) {
        (self.attach_sound_hooks_fn)(win);
    }

    pub fn attach_standard_keybinds(&self, win: &gtk4::ApplicationWindow) {
        (self.attach_keybinds_fn)(win);
    }

    pub fn palette(&self) -> ThemePalette {
        current_theme_palette()
    }

    pub fn sidebar_badge(&self, tab_id: &str) -> Option<String> {
        (self.sidebar_badge_fn)(tab_id)
    }

    pub fn register_grade_bin(&self, bin: &crate::shaders::ColorGradeBin) {
        crate::shaders::register_aux_grade_bin(bin);
    }

    /// Wraps `content` inside the active Style Package's GLSL backdrop/overlay shaders and
    /// native GSK color grading (`ColorGradeBin`), bound to `window` and sized to `bounds` `(x, y, w, h)`.
    pub fn wrap_with_style_shaders(
        &self,
        window: &gtk4::ApplicationWindow,
        content: &impl IsA<Widget>,
        bounds: (i32, i32, i32, i32),
    ) -> Widget {
        let backdrop_slot = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .can_target(false)
            .visible(false)
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Start)
            .build();
        let overlay_slot = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .can_target(false)
            .visible(false)
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Start)
            .build();
        let grade_bin = wrap_shader_stage(&backdrop_slot, &overlay_slot, content);

        crate::shaders::set_shell_host(
            window,
            grade_bin.clone(),
            backdrop_slot,
            overlay_slot,
            bounds,
        );
        grade_bin.upcast()
    }

    /// Updates the `(x, y, w, h)` bounding box used by the active shell's GLSL shader layers.
    pub fn update_shader_bounds(&self, bounds: (i32, i32, i32, i32)) {
        crate::shaders::update_shell_host_bounds(bounds);
    }

    pub fn fallback_to_standard_shell(&self) {
        (self.fallback_fn)();
    }
}

#[allow(dead_code)]
pub struct ShellHandle {
    pub windows: Vec<gtk4::Window>,
    pub on_open_changed: Option<Rc<dyn Fn(bool)>>,
    pub on_switch_tab: Option<Rc<dyn Fn(&str) -> bool>>,
    pub on_layout_refresh: Option<Rc<dyn Fn()>>,
    pub on_monitor_changed: Option<Rc<dyn Fn(&MonitorInfo)>>,
    pub on_teardown: Option<Rc<dyn Fn()>>,
}

#[allow(dead_code)]
impl ShellHandle {
    pub fn new(windows: Vec<gtk4::Window>) -> Self {
        Self {
            windows,
            on_open_changed: None,
            on_switch_tab: None,
            on_layout_refresh: None,
            on_monitor_changed: None,
            on_teardown: None,
        }
    }

    pub fn with_open_changed<F: Fn(bool) + 'static>(mut self, cb: F) -> Self {
        self.on_open_changed = Some(Rc::new(cb));
        self
    }

    pub fn with_switch_tab<F: Fn(&str) -> bool + 'static>(mut self, cb: F) -> Self {
        self.on_switch_tab = Some(Rc::new(cb));
        self
    }

    pub fn with_layout_refresh<F: Fn() + 'static>(mut self, cb: F) -> Self {
        self.on_layout_refresh = Some(Rc::new(cb));
        self
    }

    pub fn with_monitor_changed<F: Fn(&MonitorInfo) + 'static>(mut self, cb: F) -> Self {
        self.on_monitor_changed = Some(Rc::new(cb));
        self
    }

    pub fn with_teardown<F: Fn() + 'static>(mut self, cb: F) -> Self {
        self.on_teardown = Some(Rc::new(cb));
        self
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

    #[test]
    fn theme_palette_rgba_parses_hex_and_clamps_alpha() {
        let (r, g, b, a) = ThemePalette::rgba("#ff8000", 0.5);
        assert!((r - 1.0).abs() < 1e-6);
        assert!((g - (128.0 / 255.0)).abs() < 1e-6);
        assert!((b - 0.0).abs() < 1e-6);
        assert!((a - 0.5).abs() < 1e-6);

        let (fr, fg, fb, fa) = ThemePalette::rgba("invalid", 2.0);
        assert!((fr - 0.5).abs() < 1e-6);
        assert!((fg - 0.5).abs() < 1e-6);
        assert!((fb - 0.5).abs() < 1e-6);
        assert!((fa - 1.0).abs() < 1e-6);
    }

    #[test]
    fn shell_handle_builders_attach_callbacks() {
        let called = Rc::new(Cell::new(false));
        let c1 = called.clone();
        let handle = ShellHandle::new(Vec::new())
            .with_open_changed(move |open| {
                c1.set(open);
            })
            .with_switch_tab(|id| id == "custom")
            .with_layout_refresh(|| {})
            .with_monitor_changed(|_| {})
            .with_teardown(|| {});

        assert!(handle.windows.is_empty());
        assert!(handle.on_layout_refresh.is_some());
        assert!(handle.on_monitor_changed.is_some());
        assert!(handle.on_teardown.is_some());
        (handle.on_open_changed.as_ref().unwrap())(true);
        assert!(called.get());
        assert!((handle.on_switch_tab.as_ref().unwrap())("custom"));
        assert!(!(handle.on_switch_tab.as_ref().unwrap())("run"));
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

/// Tunes glibc malloc arena count before background threads spawn so short-lived workers
/// do not pin dozens of 64 MB per-thread arenas in RSS.
pub fn configure_allocator() {
    #[cfg(target_env = "gnu")]
    {
        extern "C" {
            fn mallopt(param: std::ffi::c_int, value: std::ffi::c_int) -> std::ffi::c_int;
        }
        const M_ARENA_MAX: std::ffi::c_int = -8;
        unsafe {
            let _ = mallopt(M_ARENA_MAX, 2);
        }
    }
}

/// Releases freed interior glibc heap pages back to the OS (`malloc_trim(0)`).
pub fn trim_heap_memory() {
    #[cfg(target_env = "gnu")]
    {
        extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        unsafe {
            let _ = malloc_trim(0);
        }
    }
}
