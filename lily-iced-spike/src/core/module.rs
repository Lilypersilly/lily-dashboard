#![allow(dead_code)]

use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use iced::widget::{container, shader as iced_shader, stack, Space};
use iced::{Element, Length, Padding, Size, Subscription, Task};

use super::events::{BusEvent, CoreEvent, EventBus};
use super::layout::ResolvedRect;
use super::storage::{ModuleStorage, StorageMode};
use crate::shader::{BackdropShader, OverlayShader};
use crate::style::{FrameStyle, StyleTokens, StyledFrame, WidgetState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleLifecycle {
    /// Rebuilt when opened and destroyed when switching away (zero idle RAM).
    Stateless,
    /// Built lazily on first visit and kept alive for the session.
    Stateful,
    /// Built once, with `on_show` / `on_hide` called when entering/leaving the tab.
    VisibleOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ModuleKind {
    #[default]
    Tab,
    Overlay,
    Shell,
    Theme,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeWidgetSlot {
    MainPanel,
    DetailPane,
    Island,
    Capsule,
    Card,
    FloatingSurface,
    PrimaryButton,
    SecondaryButton,
    DestructiveButton,
    SidebarNavButton,
    PowerButton,
    WorkspacePillButton,
    TopToolButton,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MonitorInfo {
    pub logical_width: i32,
    pub logical_height: i32,
    pub scale_factor: f64,
    pub connector: String,
}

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
    query: Arc<dyn Fn(&str) -> Vec<SearchResult> + Send + Sync>,
    execute: Arc<dyn Fn(&str) + Send + Sync>,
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
        Q: Fn(&str) -> Vec<SearchResult> + Send + Sync + 'static,
        E: Fn(&str) + Send + Sync + 'static,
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
            query: Arc::new(query),
            execute: Arc::new(execute),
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

/// Shared synchronous registry for fast, in-memory providers (Run omnibar).
/// Capped at 8 results per provider and 32 results total.
#[derive(Clone, Default)]
pub struct SearchRegistry {
    providers: Arc<RwLock<Vec<SearchProvider>>>,
}

impl SearchRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, provider: SearchProvider) {
        let mut providers = self.providers.write().unwrap_or_else(|e| e.into_inner());
        providers.retain(|existing| existing.id != provider.id);
        providers.push(provider);
    }

    pub fn unregister(&self, provider_id: &str) {
        let mut providers = self.providers.write().unwrap_or_else(|e| e.into_inner());
        providers.retain(|existing| existing.id != provider_id);
    }

    pub fn query(&self, input: &str) -> SearchBatch {
        const PROVIDER_RESULT_LIMIT: usize = 8;
        const TOTAL_RESULT_LIMIT: usize = 32;

        let input = input.trim_start();
        if input.trim().is_empty() {
            return SearchBatch::default();
        }

        let providers = self
            .providers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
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
            (input.trim(), None)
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
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|provider| provider.id == result.provider_id)
            .cloned();
        if let Some(provider) = provider {
            (provider.execute)(&result.result.action_id);
        }
    }
}

#[derive(Clone, Debug)]
pub struct TabInfo {
    pub id: String,
    pub title: String,
    pub lifecycle: ModuleLifecycle,
    pub in_sidebar: bool,
    pub is_loaded: bool,
    pub badge: Option<String>,
}

#[derive(Clone, Debug)]
pub struct MountedTabSpec {
    pub tab_id: String,
    pub title: String,
}

#[derive(Clone, Debug)]
pub struct TabMeta {
    pub id: &'static str,
    pub title: &'static str,
    pub icon: &'static str,
    pub lifecycle: ModuleLifecycle,
    pub kind: ModuleKind,
    pub system_tab_title: Option<&'static str>,
    pub has_detail_pane: bool,
}

pub struct ModuleContext<'a> {
    pub events: &'a mut EventBus,
    pub tokens: &'a StyleTokens,
    pub search: &'a SearchRegistry,
    pub monitor: MonitorInfo,
    pub drawer_open: bool,
    pub shaders_enabled: bool,
    pub shader_fps: u32,
}

impl<'a> ModuleContext<'a> {
    pub fn storage(&self, module_id: &str) -> ModuleStorage {
        ModuleStorage::new(module_id, false)
    }

    pub fn sensitive_storage(&self, module_id: &str) -> ModuleStorage {
        ModuleStorage::new(module_id, true)
    }

    pub fn storage_with_mode(&self, module_id: &str, mode: StorageMode) -> ModuleStorage {
        ModuleStorage::with_mode(module_id, mode, false)
    }

    pub fn sensitive_storage_with_mode(&self, module_id: &str, mode: StorageMode) -> ModuleStorage {
        ModuleStorage::with_mode(module_id, mode, true)
    }

    pub fn safe_ram_storage(&self, module_id: &str) -> ModuleStorage {
        ModuleStorage::safe_ram(module_id, false)
    }

    pub fn ram_only_storage(&self, module_id: &str) -> ModuleStorage {
        ModuleStorage::ram_only(module_id)
    }

    pub fn monitor_info(&self) -> &MonitorInfo {
        &self.monitor
    }

    pub fn play_sound(&mut self, name: &str) {
        self.events.publish(CoreEvent::PlaySound(name.to_string()));
    }

    pub fn switch_tab(&mut self, tab_id: &str) {
        self.events.publish(CoreEvent::TabChanged(tab_id.to_string()));
    }

    pub fn close_drawer(&mut self) {
        self.events.publish(CoreEvent::DrawerToggled(false));
    }

    pub fn reload_theme(&mut self) {
        self.events.publish(CoreEvent::ThemeChanged);
    }

    pub fn register_search_provider(&self, provider: SearchProvider) {
        self.search.register(provider);
    }
}

/// Modular tab contract analogous to `crate::module_api::ModuleDescriptor` in GTK4,
/// adapted to Iced's pure Elm `update` / `view` / `subscription` loop.
pub trait TabModule {
    type Message: Send + 'static;

    fn meta(&self) -> TabMeta;

    fn badge(&self) -> Option<String> {
        None
    }

    fn has_detail_pane(&self) -> bool {
        false
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        None
    }

    fn register_search(&self, _registry: &SearchRegistry) {}

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message>;

    fn on_event(&mut self, _event: &BusEvent, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        Task::none()
    }

    fn on_show(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        Task::none()
    }

    fn on_hide(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        Task::none()
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message>;

    fn view_detail<'a>(&'a self, _tokens: &'a StyleTokens) -> Option<Element<'a, Self::Message>> {
        None
    }

    /// Optional settings panel mounted in `System` when `@dash-system-tab` metadata is set.
    fn view_system_tab<'a>(&'a self, _tokens: &'a StyleTokens) -> Option<Element<'a, Self::Message>> {
        None
    }

    /// Standalone popout presentation (`mount_tab_standalone` in `StandaloneTabPopout` windows).
    fn view_standalone<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        self.view(tokens)
    }

    fn subscription(&self, _drawer_open: bool) -> Subscription<Self::Message> {
        Subscription::none()
    }

    fn shutdown(&mut self) {}
}

/// Seam trait for `@dash-kind: overlay` modules (mounted at startup, Batch 2+).
pub trait OverlayModule {
    type Message: Send + 'static;

    fn id(&self) -> &'static str;
    fn on_drawer_state(&mut self, open: bool, ctx: &mut ModuleContext<'_>) -> Task<Self::Message>;
    fn on_event(&mut self, _event: &BusEvent, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        Task::none()
    }
    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message>;
    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Option<Element<'a, Self::Message>>;
    fn subscription(&self) -> Subscription<Self::Message> {
        Subscription::none()
    }
    fn register_search(&self, _registry: &SearchRegistry) {}
    fn shutdown(&mut self) {}
}

/// Queued host actions emitted by a `@dash-kind: shell` module via `ShellHandle` / `ShellContext`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellAction {
    SwitchTab(String),
    EnsureTabLoaded(String),
    KillTab {
        tab_id: String,
        reopen: bool,
    },
    MountTabStandalone {
        tab_id: String,
        width: Option<u32>,
        height: Option<u32>,
    },
    SetOpen(bool),
    ToggleOpen,
    PlaySound(String),
    PublishCustomEvent {
        topic: String,
        payload: String,
    },
    ReloadDashboard,
    RefreshRegions,
    FallbackToStandardShell {
        reason: Option<String>,
    },
}

/// Custom blur region descriptor returned by `@dash-kind: shell` modules for
/// `ext-background-effect-v1` (`BlurOption::Region`) rounded-strip slicing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShellBlurRect {
    pub rect: ResolvedRect,
    pub corner_radii: [f32; 4],
}

impl ShellBlurRect {
    pub fn uniform(rect: ResolvedRect, radius: f32) -> Self {
        let r = radius.max(0.0);
        Self {
            rect,
            corner_radii: [r, r, r, r],
        }
    }
}

/// Shared host handle passed to `@dash-kind: shell` modules via `ShellContext`,
/// queuing host actions (`switch_tab`, `kill_tab`, `mount_tab_standalone`,
/// `fallback_to_standard_shell`, etc.) for deterministic Elm dispatch.
#[derive(Clone, Debug, Default)]
pub struct ShellHandle {
    tabs: Arc<Vec<TabInfo>>,
    active_tab: Option<String>,
    drawer_open: bool,
    badges: Arc<HashMap<String, String>>,
    pending_actions: Arc<Mutex<Vec<ShellAction>>>,
}

impl ShellHandle {
    pub fn new(
        tabs: Vec<TabInfo>,
        active_tab: Option<String>,
        drawer_open: bool,
        badges: HashMap<String, String>,
    ) -> Self {
        Self {
            tabs: Arc::new(tabs),
            active_tab,
            drawer_open,
            badges: Arc::new(badges),
            pending_actions: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn push_action(&self, action: ShellAction) {
        if let Ok(mut queue) = self.pending_actions.lock() {
            queue.push(action);
        }
    }

    pub fn tabs(&self) -> &[TabInfo] {
        &self.tabs
    }

    pub fn active_tab(&self) -> Option<&str> {
        self.active_tab.as_deref()
    }

    pub fn is_open(&self) -> bool {
        self.drawer_open
    }

    pub fn sidebar_badge(&self, tab_id: &str) -> Option<&str> {
        self.badges.get(tab_id).map(String::as_str)
    }

    pub fn switch_tab(&self, tab_id: &str) {
        self.push_action(ShellAction::SwitchTab(tab_id.to_string()));
    }

    pub fn ensure_tab_loaded(&self, tab_id: &str) {
        self.push_action(ShellAction::EnsureTabLoaded(tab_id.to_string()));
    }

    pub fn kill_tab(&self, tab_id: &str, reopen: bool) {
        self.push_action(ShellAction::KillTab {
            tab_id: tab_id.to_string(),
            reopen,
        });
    }

    /// Requests mounting a registered tab inside a standalone `WindowKind::StandaloneTabPopout`
    /// layer-shell window (`Id::unique()` + `Message::NewLayerShell` + `core::blur::apply_surface_blur`).
    pub fn mount_tab_standalone(&self, tab_id: &str) -> Option<MountedTabSpec> {
        let needle = tab_id.trim();
        let found = self
            .tabs
            .iter()
            .find(|t| t.id.eq_ignore_ascii_case(needle))?;
        self.push_action(ShellAction::MountTabStandalone {
            tab_id: found.id.clone(),
            width: None,
            height: None,
        });
        Some(MountedTabSpec {
            tab_id: found.id.clone(),
            title: found.title.clone(),
        })
    }

    pub fn mount_tab_standalone_sized(
        &self,
        tab_id: &str,
        width: u32,
        height: u32,
    ) -> Option<MountedTabSpec> {
        let needle = tab_id.trim();
        let found = self
            .tabs
            .iter()
            .find(|t| t.id.eq_ignore_ascii_case(needle))?;
        self.push_action(ShellAction::MountTabStandalone {
            tab_id: found.id.clone(),
            width: Some(width),
            height: Some(height),
        });
        Some(MountedTabSpec {
            tab_id: found.id.clone(),
            title: found.title.clone(),
        })
    }

    pub fn set_open(&self, open: bool) {
        self.push_action(ShellAction::SetOpen(open));
    }

    pub fn toggle(&self) {
        self.push_action(ShellAction::ToggleOpen);
    }

    pub fn play_sound(&self, name: &str) {
        self.push_action(ShellAction::PlaySound(name.to_string()));
    }

    pub fn publish_custom_event(
        &self,
        topic: impl Into<String>,
        payload: impl Into<String>,
    ) {
        self.push_action(ShellAction::PublishCustomEvent {
            topic: topic.into(),
            payload: payload.into(),
        });
    }

    pub fn request_reload(&self) {
        self.push_action(ShellAction::ReloadDashboard);
    }

    pub fn refresh_regions(&self) {
        self.push_action(ShellAction::RefreshRegions);
    }

    pub fn fallback_to_standard_shell(&self) {
        self.push_action(ShellAction::FallbackToStandardShell { reason: None });
    }

    pub fn fallback_to_standard_shell_with_reason(&self, reason: impl Into<String>) {
        self.push_action(ShellAction::FallbackToStandardShell {
            reason: Some(reason.into()),
        });
    }

    pub fn drain_actions(&self) -> Vec<ShellAction> {
        self.pending_actions
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }

    pub fn pending_action_count(&self) -> usize {
        self.pending_actions
            .lock()
            .map(|q| q.len())
            .unwrap_or(0)
    }
}

/// Shared per-island shader wrapper used by both the standard multi-island stage and
/// `ShellContext::wrap_with_style_shaders`. Mounts zero shader widgets when inactive (`0 Hz` idle).
#[allow(clippy::too_many_arguments)]
pub fn wrap_element_with_style_shaders<'a, M: Clone + 'a>(
    content: Element<'a, M>,
    style: FrameStyle,
    padding: impl Into<Padding>,
    center_y: bool,
    width: f32,
    height: f32,
    slot: usize,
    shaders_active: bool,
    tokens: &StyleTokens,
    backdrop: Option<&BackdropShader>,
    overlay: Option<&OverlayShader>,
) -> Element<'a, M> {
    wrap_element_with_style_shaders_clipped(
        content,
        style,
        padding,
        center_y,
        width,
        height,
        slot,
        shaders_active,
        tokens,
        backdrop,
        overlay,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn wrap_element_with_style_shaders_clipped<'a, M: Clone + 'a>(
    content: Element<'a, M>,
    style: FrameStyle,
    padding: impl Into<Padding>,
    center_y: bool,
    width: f32,
    height: f32,
    slot: usize,
    shaders_active: bool,
    tokens: &StyleTokens,
    backdrop: Option<&BackdropShader>,
    overlay: Option<&OverlayShader>,
    visible_clip: Option<(f32, f32, f32, f32)>,
) -> Element<'a, M> {
    let padding = padding.into();
    let w = width.max(1.0);
    let h = height.max(1.0);
    let Some(backdrop_shader) = backdrop.filter(|_| shaders_active) else {
        let mut frame = StyledFrame::new(content)
            .padding(padding)
            .style(style)
            .width(Length::Fixed(w));
        if center_y {
            frame = frame.center_y(Length::Fixed(h));
        } else {
            frame = frame.height(Length::Fixed(h));
        }
        return frame.into();
    };

    let bt = style.borders.top.width;
    let br = style.borders.right.width;
    let bb = style.borders.bottom.width;
    let bl = style.borders.left.width;
    let inner_w = (w - bl - br).max(1.0);
    let inner_h = (h - bt - bb).max(1.0);
    let inner_radii = [
        (style.radius.top_left - bt.max(bl)).max(0.0),
        (style.radius.top_right - bt.max(br)).max(0.0),
        (style.radius.bottom_right - bb.max(br)).max(0.0),
        (style.radius.bottom_left - bb.max(bl)).max(0.0),
    ];
    let (base_style, chrome_style) = style.split_for_shader_layers();

    let base_layer = StyledFrame::new(Space::new().width(Length::Fill).height(Length::Fill))
        .style(base_style)
        .width(Length::Fixed(w))
        .height(Length::Fixed(h));

    let (clip_pad, clip_w, clip_h, shader_radii) = match visible_clip {
        Some((cx, cy, cw, ch)) => (
            Padding {
                top: cy.max(0.0),
                left: cx.max(0.0),
                right: 0.0,
                bottom: 0.0,
            },
            cw,
            ch,
            [
                if cx <= bl + 0.5 && cy <= bt + 0.5 {
                    inner_radii[0]
                } else {
                    0.0
                },
                if cx + cw >= w - br - 0.5 && cy <= bt + 0.5 {
                    inner_radii[1]
                } else {
                    0.0
                },
                if cx + cw >= w - br - 0.5 && cy + ch >= h - bb - 0.5 {
                    inner_radii[2]
                } else {
                    0.0
                },
                if cx <= bl + 0.5 && cy + ch >= h - bb - 0.5 {
                    inner_radii[3]
                } else {
                    0.0
                },
            ],
        ),
        None => (
            Padding {
                top: bt,
                right: br,
                bottom: bb,
                left: bl,
            },
            inner_w,
            inner_h,
            inner_radii,
        ),
    };
    let has_visible_shader = clip_w >= 1.0 && clip_h >= 1.0;

    let mut content_layer = StyledFrame::new(content)
        .padding(padding)
        .style(chrome_style)
        .width(Length::Fixed(w));
    if center_y {
        content_layer = content_layer.center_y(Length::Fixed(h));
    } else {
        content_layer = content_layer.height(Length::Fixed(h));
    }

    let mut layers = stack![base_layer];
    if has_visible_shader {
        let bd_alpha = crate::shader::backdrop_alpha_scale(tokens.surface_alpha);
        let backdrop_layer = container(crate::style::frame::viewport_guarded(
            iced_shader(backdrop_shader.with_slot_and_radii(slot, shader_radii, bd_alpha))
                .width(Length::Fixed(clip_w))
                .height(Length::Fixed(clip_h)),
        ))
        .padding(clip_pad)
        .width(Length::Fixed(w))
        .height(Length::Fixed(h))
        .clip(true)
        .style(container::transparent);
        layers = layers.push(backdrop_layer);
    } else {
        layers = layers.push(Space::new().width(Length::Fixed(0.0)).height(Length::Fixed(0.0)));
    }
    layers = layers.push(content_layer);
    if has_visible_shader && tokens.overlay_shader.is_some() {
        if let Some(overlay_shader) = overlay {
            let ov_alpha = crate::shader::overlay_alpha_scale(tokens.surface_alpha);
            let overlay_layer = container(crate::style::frame::viewport_guarded(
                iced_shader(overlay_shader.with_slot_and_radii(slot, shader_radii, ov_alpha))
                    .width(Length::Fixed(clip_w))
                    .height(Length::Fixed(clip_h)),
            ))
            .padding(clip_pad)
            .width(Length::Fixed(w))
            .height(Length::Fixed(h))
            .clip(true)
            .style(container::transparent);
            layers = layers.push(overlay_layer);
        }
    }

    container(layers)
        .width(Length::Fixed(w))
        .height(Length::Fixed(h))
        .clip(true)
        .style(container::transparent)
        .into()
}

/// Shrink-to-fit popup/popover wrapper that applies `BackdropShader` and click-through
/// `OverlayShader` inside the card's border bounds while keeping `0 Hz` idle when inactive.
#[allow(clippy::too_many_arguments)]
pub fn wrap_popover_with_style_shaders<'a, M: Clone + 'a>(
    content: Element<'a, M>,
    style: FrameStyle,
    padding: impl Into<Padding>,
    width: f32,
    slot: usize,
    shaders_active: bool,
    tokens: &StyleTokens,
    backdrop: Option<&BackdropShader>,
    overlay: Option<&OverlayShader>,
) -> Element<'a, M> {
    let padding = padding.into();
    let w = width.max(1.0);
    let Some(backdrop_shader) = backdrop.filter(|_| shaders_active) else {
        return StyledFrame::new(content)
            .padding(padding)
            .width(Length::Fixed(w))
            .style(style)
            .into();
    };

    let bt = style.borders.top.width;
    let br = style.borders.right.width;
    let bb = style.borders.bottom.width;
    let bl = style.borders.left.width;
    let inner_radii = [
        (style.radius.top_left - bt.max(bl)).max(0.0),
        (style.radius.top_right - bt.max(br)).max(0.0),
        (style.radius.bottom_right - bb.max(br)).max(0.0),
        (style.radius.bottom_left - bb.max(bl)).max(0.0),
    ];
    let (base_style, chrome_style) = style.split_for_shader_layers();

    let base_layer: Element<'a, M> =
        StyledFrame::new(Space::new().width(Length::Fill).height(Length::Fill))
            .style(base_style)
            .width(Length::Fill)
            .height(Length::Fill)
            .into();

    let content_layer: Element<'a, M> = StyledFrame::new(content)
        .padding(padding)
        .style(chrome_style)
        .width(Length::Fixed(w))
        .into();

    let inset_pad = Padding {
        top: bt,
        right: br,
        bottom: bb,
        left: bl,
    };
    let bd_alpha = crate::shader::backdrop_alpha_scale(tokens.surface_alpha);
    let backdrop_layer: Element<'a, M> = container(crate::style::frame::viewport_guarded(
        iced_shader(backdrop_shader.with_slot_and_radii(slot, inner_radii, bd_alpha))
            .width(Length::Fill)
            .height(Length::Fill),
    ))
    .padding(inset_pad)
    .width(Length::Fill)
    .height(Length::Fill)
    .clip(true)
    .style(container::transparent)
    .into();

    let overlay_layer = if tokens.overlay_shader.is_some() {
        overlay.map(|overlay_shader| {
            let ov_alpha = crate::shader::overlay_alpha_scale(tokens.surface_alpha);
            container(crate::style::frame::viewport_guarded(
                iced_shader(overlay_shader.with_slot_and_radii(slot, inner_radii, ov_alpha))
                    .width(Length::Fill)
                    .height(Length::Fill),
            ))
            .padding(inset_pad)
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true)
            .style(container::transparent)
            .into()
        })
    } else {
        None
    };

    crate::style::frame::shader_layered_card(
        content_layer,
        base_layer,
        backdrop_layer,
        overlay_layer,
        Length::Fixed(w),
        Length::Shrink,
    )
}

/// Host context passed into `@dash-kind: shell` lifecycle, update, region, and view hooks.
pub struct ShellContext<'a> {
    pub tokens: &'a StyleTokens,
    pub search: &'a SearchRegistry,
    pub monitor: MonitorInfo,
    pub drawer_open: bool,
    pub shaders_enabled: bool,
    pub shader_fps: u32,
    pub window_size: Size,
    pub handle: ShellHandle,
    backdrop: Option<&'a BackdropShader>,
    overlay: Option<&'a OverlayShader>,
}

impl<'a> ShellContext<'a> {
    pub fn new(
        tokens: &'a StyleTokens,
        search: &'a SearchRegistry,
        monitor: MonitorInfo,
        drawer_open: bool,
        shaders_enabled: bool,
        shader_fps: u32,
        window_size: Size,
        handle: ShellHandle,
    ) -> Self {
        Self {
            tokens,
            search,
            monitor,
            drawer_open,
            shaders_enabled,
            shader_fps,
            window_size,
            handle,
            backdrop: None,
            overlay: None,
        }
    }

    pub fn with_shaders(
        mut self,
        backdrop: &'a BackdropShader,
        overlay: &'a OverlayShader,
    ) -> Self {
        self.backdrop = Some(backdrop);
        self.overlay = Some(overlay);
        self
    }

    pub fn handle(&self) -> &ShellHandle {
        &self.handle
    }

    pub fn tabs(&self) -> &[TabInfo] {
        self.handle.tabs()
    }

    pub fn active_tab(&self) -> Option<&str> {
        self.handle.active_tab()
    }

    pub fn is_open(&self) -> bool {
        self.handle.is_open()
    }

    pub fn sidebar_badge(&self, tab_id: &str) -> Option<&str> {
        self.handle.sidebar_badge(tab_id)
    }

    pub fn monitor_info(&self) -> &MonitorInfo {
        &self.monitor
    }

    pub fn storage(&self, module_id: &str) -> ModuleStorage {
        ModuleStorage::new(module_id, false)
    }

    pub fn sensitive_storage(&self, module_id: &str) -> ModuleStorage {
        ModuleStorage::new(module_id, true)
    }

    pub fn storage_with_mode(&self, module_id: &str, mode: StorageMode) -> ModuleStorage {
        ModuleStorage::with_mode(module_id, mode, false)
    }

    pub fn sensitive_storage_with_mode(&self, module_id: &str, mode: StorageMode) -> ModuleStorage {
        ModuleStorage::with_mode(module_id, mode, true)
    }

    pub fn safe_ram_storage(&self, module_id: &str) -> ModuleStorage {
        ModuleStorage::safe_ram(module_id, false)
    }

    pub fn ram_only_storage(&self, module_id: &str) -> ModuleStorage {
        ModuleStorage::ram_only(module_id)
    }

    pub fn register_search_provider(&self, provider: SearchProvider) {
        self.search.register(provider);
    }

    pub fn switch_tab(&self, tab_id: &str) {
        self.handle.switch_tab(tab_id);
    }

    pub fn ensure_tab_loaded(&self, tab_id: &str) {
        self.handle.ensure_tab_loaded(tab_id);
    }

    pub fn kill_tab(&self, tab_id: &str, reopen: bool) {
        self.handle.kill_tab(tab_id, reopen);
    }

    pub fn mount_tab_standalone(&self, tab_id: &str) -> Option<MountedTabSpec> {
        self.handle.mount_tab_standalone(tab_id)
    }

    pub fn mount_tab_standalone_sized(
        &self,
        tab_id: &str,
        width: u32,
        height: u32,
    ) -> Option<MountedTabSpec> {
        self.handle.mount_tab_standalone_sized(tab_id, width, height)
    }

    pub fn set_open(&self, open: bool) {
        self.handle.set_open(open);
    }

    pub fn toggle(&self) {
        self.handle.toggle();
    }

    pub fn play_sound(&self, name: &str) {
        self.handle.play_sound(name);
    }

    pub fn publish_custom_event(
        &self,
        topic: impl Into<String>,
        payload: impl Into<String>,
    ) {
        self.handle.publish_custom_event(topic, payload);
    }

    pub fn request_reload(&self) {
        self.handle.request_reload();
    }

    pub fn refresh_regions(&self) {
        self.handle.refresh_regions();
    }

    pub fn fallback_to_standard_shell(&self) {
        self.handle.fallback_to_standard_shell();
    }

    pub fn fallback_to_standard_shell_with_reason(&self, reason: impl Into<String>) {
        self.handle.fallback_to_standard_shell_with_reason(reason);
    }

    pub fn shaders_active(&self) -> bool {
        self.shaders_enabled
            && self.drawer_open
            && self.tokens.active_shader_key.is_some()
            && self.backdrop.is_some()
    }

    pub fn panel_style(&self, classes: &[&str]) -> FrameStyle {
        self.tokens.panel_frame_style(classes, self.shaders_active())
    }

    pub fn wrap_with_style_shaders<M: Clone + 'a>(
        &self,
        content: Element<'a, M>,
        style: FrameStyle,
        padding: impl Into<Padding>,
        width: f32,
        height: f32,
        slot: usize,
    ) -> Element<'a, M> {
        self.wrap_with_style_shaders_opts(content, style, padding, false, width, height, slot)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn wrap_with_style_shaders_opts<M: Clone + 'a>(
        &self,
        content: Element<'a, M>,
        style: FrameStyle,
        padding: impl Into<Padding>,
        center_y: bool,
        width: f32,
        height: f32,
        slot: usize,
    ) -> Element<'a, M> {
        wrap_element_with_style_shaders(
            content,
            style,
            padding,
            center_y,
            width,
            height,
            slot,
            self.shaders_active(),
            self.tokens,
            self.backdrop,
            self.overlay,
        )
    }

    pub fn drain_actions(&self) -> Vec<ShellAction> {
        self.handle.drain_actions()
    }
}

/// Seam trait for `@dash-kind: shell` escape-hatch modules (Batch 11).
pub trait ShellModule {
    type Message: Send + 'static;

    fn id(&self) -> &'static str;
    fn title(&self) -> &'static str;

    fn on_mount(&mut self, _ctx: &ShellContext<'_>) -> Result<Task<Self::Message>, String> {
        Ok(Task::none())
    }

    fn on_open_changed(&mut self, _open: bool, _ctx: &ShellContext<'_>) -> Task<Self::Message> {
        Task::none()
    }

    fn on_tab_changed(&mut self, _tab_id: &str, _ctx: &ShellContext<'_>) -> Task<Self::Message> {
        Task::none()
    }

    fn on_monitor_changed(&mut self, _ctx: &ShellContext<'_>) -> Task<Self::Message> {
        Task::none()
    }

    fn on_layout_refresh(&mut self, _ctx: &ShellContext<'_>) -> Task<Self::Message> {
        Task::none()
    }

    fn on_event(
        &mut self,
        _event: &BusEvent,
        _ctx: &ShellContext<'_>,
    ) -> Task<Self::Message> {
        Task::none()
    }

    fn update(&mut self, msg: Self::Message, ctx: &ShellContext<'_>) -> Task<Self::Message>;

    fn view<'a>(&'a self, ctx: &ShellContext<'a>) -> Element<'a, Self::Message>;

    fn input_rects(&self, _ctx: &ShellContext<'_>) -> Option<Vec<ResolvedRect>> {
        None
    }

    fn blur_rects(&self, _ctx: &ShellContext<'_>) -> Option<Vec<ShellBlurRect>> {
        None
    }

    fn active_tab_rect(&self, _ctx: &ShellContext<'_>) -> Option<ResolvedRect> {
        None
    }

    fn detail_pane_rect(&self, _ctx: &ShellContext<'_>) -> Option<ResolvedRect> {
        None
    }

    fn wants_keyboard(&self, open: bool) -> bool {
        open
    }

    fn subscription(&self, _open: bool) -> Subscription<Self::Message> {
        Subscription::none()
    }

    fn on_teardown(&mut self) {}
}

/// Tier 2 compiled style pack contract (`@dash-kind: theme`) discovered and compiled via
/// **Reload Dashboard** (Batch 2+ `module_loader.rs`). Allows `.rs` style packs to override
/// resolved `StyleTokens` / `FrameStyle` or wrap panels and buttons with custom vector/canvas
/// chrome and shaders.
pub trait ThemeModule: Send + Sync {
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;

    fn patch_tokens(&self, _tokens: &mut StyleTokens) {}

    fn override_frame_style(
        &self,
        _slot: ThemeWidgetSlot,
        _state: WidgetState,
        _tokens: &StyleTokens,
        _base: &mut FrameStyle,
    ) {
    }

    fn decorate_panel<'a, M: 'a>(
        &self,
        _slot: ThemeWidgetSlot,
        _tokens: &'a StyleTokens,
        content: Element<'a, M>,
    ) -> Element<'a, M>
    where
        Self: Sized,
    {
        content
    }

    fn decorate_button<'a, M: 'a>(
        &self,
        _slot: ThemeWidgetSlot,
        _state: WidgetState,
        _tokens: &'a StyleTokens,
        content: Element<'a, M>,
    ) -> Element<'a, M>
    where
        Self: Sized,
    {
        content
    }
}

/// Type-erased message wrapper enabling dynamic dispatch over generated `modules_gen.rs`
/// tabs, overlays, and shells inside Iced's typed `Element` / `Task` / `Subscription` tree.
#[derive(Clone)]
pub struct ErasedMsg(pub Arc<dyn Any + Send + Sync>);

impl ErasedMsg {
    pub fn new<M: Send + Sync + 'static>(msg: M) -> Self {
        Self(Arc::new(msg))
    }

    pub fn downcast_cloned<M: Clone + 'static>(&self) -> Option<M> {
        self.0.downcast_ref::<M>().cloned()
    }
}

impl std::fmt::Debug for ErasedMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ErasedMsg(..)")
    }
}

pub trait DynTabModule {
    fn meta(&self) -> TabMeta;
    fn badge(&self) -> Option<String>;
    fn has_detail_pane(&self) -> bool;
    fn primary_input_id(&self, search_first: bool) -> Option<&'static str>;
    fn update(&mut self, msg: ErasedMsg, ctx: &mut ModuleContext<'_>) -> Task<ErasedMsg>;
    fn on_event(&mut self, event: &BusEvent, ctx: &mut ModuleContext<'_>) -> Task<ErasedMsg>;
    fn on_show(&mut self, ctx: &mut ModuleContext<'_>) -> Task<ErasedMsg>;
    fn on_hide(&mut self, ctx: &mut ModuleContext<'_>) -> Task<ErasedMsg>;
    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, ErasedMsg>;
    fn view_detail<'a>(&'a self, tokens: &'a StyleTokens) -> Option<Element<'a, ErasedMsg>>;
    fn view_system_tab<'a>(&'a self, tokens: &'a StyleTokens) -> Option<Element<'a, ErasedMsg>>;
    fn view_standalone<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, ErasedMsg>;
    fn subscription(&self, drawer_open: bool) -> Subscription<ErasedMsg>;
    fn register_search(&self, registry: &SearchRegistry);
    fn shutdown(&mut self);
}

impl<T> DynTabModule for T
where
    T: TabModule,
    T::Message: Clone + Send + Sync + 'static,
{
    fn meta(&self) -> TabMeta {
        TabModule::meta(self)
    }

    fn badge(&self) -> Option<String> {
        TabModule::badge(self)
    }

    fn has_detail_pane(&self) -> bool {
        TabModule::has_detail_pane(self)
    }

    fn primary_input_id(&self, search_first: bool) -> Option<&'static str> {
        TabModule::primary_input_id(self, search_first)
    }

    fn update(&mut self, msg: ErasedMsg, ctx: &mut ModuleContext<'_>) -> Task<ErasedMsg> {
        let Some(typed) = msg.downcast_cloned::<T::Message>() else {
            return Task::none();
        };
        TabModule::update(self, typed, ctx).map(ErasedMsg::new::<T::Message>)
    }

    fn on_event(&mut self, event: &BusEvent, ctx: &mut ModuleContext<'_>) -> Task<ErasedMsg> {
        TabModule::on_event(self, event, ctx).map(ErasedMsg::new::<T::Message>)
    }

    fn on_show(&mut self, ctx: &mut ModuleContext<'_>) -> Task<ErasedMsg> {
        TabModule::on_show(self, ctx).map(ErasedMsg::new::<T::Message>)
    }

    fn on_hide(&mut self, ctx: &mut ModuleContext<'_>) -> Task<ErasedMsg> {
        TabModule::on_hide(self, ctx).map(ErasedMsg::new::<T::Message>)
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, ErasedMsg> {
        TabModule::view(self, tokens).map(ErasedMsg::new::<T::Message>)
    }

    fn view_detail<'a>(&'a self, tokens: &'a StyleTokens) -> Option<Element<'a, ErasedMsg>> {
        TabModule::view_detail(self, tokens).map(|el| el.map(ErasedMsg::new::<T::Message>))
    }

    fn view_system_tab<'a>(&'a self, tokens: &'a StyleTokens) -> Option<Element<'a, ErasedMsg>> {
        TabModule::view_system_tab(self, tokens).map(|el| el.map(ErasedMsg::new::<T::Message>))
    }

    fn view_standalone<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, ErasedMsg> {
        TabModule::view_standalone(self, tokens).map(ErasedMsg::new::<T::Message>)
    }

    fn subscription(&self, drawer_open: bool) -> Subscription<ErasedMsg> {
        TabModule::subscription(self, drawer_open).map(ErasedMsg::new::<T::Message>)
    }

    fn register_search(&self, registry: &SearchRegistry) {
        TabModule::register_search(self, registry);
    }

    fn shutdown(&mut self) {
        TabModule::shutdown(self);
    }
}

pub trait DynOverlayModule {
    fn id(&self) -> &'static str;
    fn on_drawer_state(&mut self, open: bool, ctx: &mut ModuleContext<'_>) -> Task<ErasedMsg>;
    fn on_event(&mut self, event: &BusEvent, ctx: &mut ModuleContext<'_>) -> Task<ErasedMsg>;
    fn update(&mut self, msg: ErasedMsg, ctx: &mut ModuleContext<'_>) -> Task<ErasedMsg>;
    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Option<Element<'a, ErasedMsg>>;
    fn subscription(&self) -> Subscription<ErasedMsg>;
    fn register_search(&self, registry: &SearchRegistry);
    fn shutdown(&mut self);
}

impl<T> DynOverlayModule for T
where
    T: OverlayModule,
    T::Message: Clone + Send + Sync + 'static,
{
    fn id(&self) -> &'static str {
        OverlayModule::id(self)
    }

    fn on_drawer_state(&mut self, open: bool, ctx: &mut ModuleContext<'_>) -> Task<ErasedMsg> {
        OverlayModule::on_drawer_state(self, open, ctx).map(ErasedMsg::new::<T::Message>)
    }

    fn on_event(&mut self, event: &BusEvent, ctx: &mut ModuleContext<'_>) -> Task<ErasedMsg> {
        OverlayModule::on_event(self, event, ctx).map(ErasedMsg::new::<T::Message>)
    }

    fn update(&mut self, msg: ErasedMsg, ctx: &mut ModuleContext<'_>) -> Task<ErasedMsg> {
        let Some(typed) = msg.downcast_cloned::<T::Message>() else {
            return Task::none();
        };
        OverlayModule::update(self, typed, ctx).map(ErasedMsg::new::<T::Message>)
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Option<Element<'a, ErasedMsg>> {
        OverlayModule::view(self, tokens).map(|el| el.map(ErasedMsg::new::<T::Message>))
    }

    fn subscription(&self) -> Subscription<ErasedMsg> {
        OverlayModule::subscription(self).map(ErasedMsg::new::<T::Message>)
    }

    fn register_search(&self, registry: &SearchRegistry) {
        OverlayModule::register_search(self, registry);
    }

    fn shutdown(&mut self) {
        OverlayModule::shutdown(self);
    }
}

pub trait DynShellModule {
    fn id(&self) -> &'static str;
    fn title(&self) -> &'static str;
    fn on_mount(&mut self, ctx: &ShellContext<'_>) -> Result<Task<ErasedMsg>, String>;
    fn on_open_changed(&mut self, open: bool, ctx: &ShellContext<'_>) -> Task<ErasedMsg>;
    fn on_tab_changed(&mut self, tab_id: &str, ctx: &ShellContext<'_>) -> Task<ErasedMsg>;
    fn on_monitor_changed(&mut self, ctx: &ShellContext<'_>) -> Task<ErasedMsg>;
    fn on_layout_refresh(&mut self, ctx: &ShellContext<'_>) -> Task<ErasedMsg>;
    fn on_event(&mut self, event: &BusEvent, ctx: &ShellContext<'_>) -> Task<ErasedMsg>;
    fn update(&mut self, msg: ErasedMsg, ctx: &ShellContext<'_>) -> Task<ErasedMsg>;
    fn view<'a>(&'a self, ctx: &ShellContext<'a>) -> Element<'a, ErasedMsg>;
    fn input_rects(&self, ctx: &ShellContext<'_>) -> Option<Vec<ResolvedRect>>;
    fn blur_rects(&self, ctx: &ShellContext<'_>) -> Option<Vec<ShellBlurRect>>;
    fn active_tab_rect(&self, ctx: &ShellContext<'_>) -> Option<ResolvedRect>;
    fn detail_pane_rect(&self, ctx: &ShellContext<'_>) -> Option<ResolvedRect>;
    fn wants_keyboard(&self, open: bool) -> bool;
    fn subscription(&self, open: bool) -> Subscription<ErasedMsg>;
    fn on_teardown(&mut self);
}

impl<T> DynShellModule for T
where
    T: ShellModule,
    T::Message: Clone + Send + Sync + 'static,
{
    fn id(&self) -> &'static str {
        ShellModule::id(self)
    }

    fn title(&self) -> &'static str {
        ShellModule::title(self)
    }

    fn on_mount(&mut self, ctx: &ShellContext<'_>) -> Result<Task<ErasedMsg>, String> {
        ShellModule::on_mount(self, ctx).map(|task| task.map(ErasedMsg::new::<T::Message>))
    }

    fn on_open_changed(&mut self, open: bool, ctx: &ShellContext<'_>) -> Task<ErasedMsg> {
        ShellModule::on_open_changed(self, open, ctx).map(ErasedMsg::new::<T::Message>)
    }

    fn on_tab_changed(&mut self, tab_id: &str, ctx: &ShellContext<'_>) -> Task<ErasedMsg> {
        ShellModule::on_tab_changed(self, tab_id, ctx).map(ErasedMsg::new::<T::Message>)
    }

    fn on_monitor_changed(&mut self, ctx: &ShellContext<'_>) -> Task<ErasedMsg> {
        ShellModule::on_monitor_changed(self, ctx).map(ErasedMsg::new::<T::Message>)
    }

    fn on_layout_refresh(&mut self, ctx: &ShellContext<'_>) -> Task<ErasedMsg> {
        ShellModule::on_layout_refresh(self, ctx).map(ErasedMsg::new::<T::Message>)
    }

    fn on_event(&mut self, event: &BusEvent, ctx: &ShellContext<'_>) -> Task<ErasedMsg> {
        ShellModule::on_event(self, event, ctx).map(ErasedMsg::new::<T::Message>)
    }

    fn update(&mut self, msg: ErasedMsg, ctx: &ShellContext<'_>) -> Task<ErasedMsg> {
        let Some(typed) = msg.downcast_cloned::<T::Message>() else {
            return Task::none();
        };
        ShellModule::update(self, typed, ctx).map(ErasedMsg::new::<T::Message>)
    }

    fn view<'a>(&'a self, ctx: &ShellContext<'a>) -> Element<'a, ErasedMsg> {
        ShellModule::view(self, ctx).map(ErasedMsg::new::<T::Message>)
    }

    fn input_rects(&self, ctx: &ShellContext<'_>) -> Option<Vec<ResolvedRect>> {
        ShellModule::input_rects(self, ctx)
    }

    fn blur_rects(&self, ctx: &ShellContext<'_>) -> Option<Vec<ShellBlurRect>> {
        ShellModule::blur_rects(self, ctx)
    }

    fn active_tab_rect(&self, ctx: &ShellContext<'_>) -> Option<ResolvedRect> {
        ShellModule::active_tab_rect(self, ctx)
    }

    fn detail_pane_rect(&self, ctx: &ShellContext<'_>) -> Option<ResolvedRect> {
        ShellModule::detail_pane_rect(self, ctx)
    }

    fn wants_keyboard(&self, open: bool) -> bool {
        ShellModule::wants_keyboard(self, open)
    }

    fn subscription(&self, open: bool) -> Subscription<ErasedMsg> {
        ShellModule::subscription(self, open).map(ErasedMsg::new::<T::Message>)
    }

    fn on_teardown(&mut self) {
        ShellModule::on_teardown(self);
    }
}

/// Generated module descriptor emitted into `src/modules_gen.rs` by `core::module_loader`.
pub struct ModuleDescriptor {
    pub id: &'static str,
    pub title: &'static str,
    pub icon: &'static str,
    pub lifecycle: ModuleLifecycle,
    pub kind: ModuleKind,
    pub is_headless: bool,
    pub system_tab_title: Option<&'static str>,
    pub build_tab: Option<fn() -> Box<dyn DynTabModule>>,
    pub build_overlay: Option<fn() -> Box<dyn DynOverlayModule>>,
    pub build_shell: Option<fn() -> Box<dyn DynShellModule>>,
    pub build_theme: Option<fn() -> Box<dyn ThemeModule>>,
    pub build_system_tab: Option<fn() -> Box<dyn DynTabModule>>,
    pub register_search: Option<fn(&SearchRegistry)>,
    pub init: Option<fn()>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemTabEntry {
    pub module_id: &'static str,
    pub title: &'static str,
    pub icon: &'static str,
    pub has_dedicated_builder: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeModuleInfo {
    pub id: &'static str,
    pub name: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellModuleInfo {
    pub id: &'static str,
    pub title: &'static str,
}

static REGISTERED_SYSTEM_TABS: OnceLock<RwLock<Vec<SystemTabEntry>>> = OnceLock::new();
static LOADED_THEME_MODULES: OnceLock<RwLock<Vec<ThemeModuleInfo>>> = OnceLock::new();
static LOADED_SHELL_MODULES: OnceLock<RwLock<Vec<ShellModuleInfo>>> = OnceLock::new();

pub fn set_registered_system_tabs(entries: Vec<SystemTabEntry>) {
    let lock = REGISTERED_SYSTEM_TABS.get_or_init(|| RwLock::new(Vec::new()));
    if let Ok(mut guard) = lock.write() {
        *guard = entries;
    }
}

pub fn registered_system_tabs() -> Vec<SystemTabEntry> {
    REGISTERED_SYSTEM_TABS
        .get()
        .and_then(|lock| lock.read().ok().map(|g| g.clone()))
        .unwrap_or_default()
}

pub fn set_loaded_theme_modules(themes: Vec<ThemeModuleInfo>) {
    let lock = LOADED_THEME_MODULES.get_or_init(|| RwLock::new(Vec::new()));
    if let Ok(mut guard) = lock.write() {
        *guard = themes;
    }
}

pub fn loaded_theme_modules() -> Vec<ThemeModuleInfo> {
    LOADED_THEME_MODULES
        .get()
        .and_then(|lock| lock.read().ok().map(|g| g.clone()))
        .unwrap_or_default()
}

pub fn set_loaded_shell_modules(shells: Vec<ShellModuleInfo>) {
    let lock = LOADED_SHELL_MODULES.get_or_init(|| RwLock::new(Vec::new()));
    if let Ok(mut guard) = lock.write() {
        *guard = shells;
    }
}

pub fn loaded_shell_modules() -> Vec<ShellModuleInfo> {
    LOADED_SHELL_MODULES
        .get()
        .and_then(|lock| lock.read().ok().map(|g| g.clone()))
        .unwrap_or_default()
}

/// Overwrites every byte of `buf` with zeros using volatile stores and a compiler fence
/// so LLVM dead-store elimination cannot remove the wipe in release builds.
pub fn zeroize_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        unsafe {
            std::ptr::write_volatile(b, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Securely zeroizes a `String`'s UTF-8 buffer in place and clears its length.
pub fn zeroize_string(s: &mut String) {
    unsafe {
        zeroize_bytes(s.as_bytes_mut());
    }
    s.clear();
}

#[derive(Clone, Copy)]
struct VaultBridge {
    load_or_create: fn() -> Result<String, String>,
    save: fn(&str) -> Result<(), String>,
}

static VAULT_BRIDGE: OnceLock<Mutex<Option<VaultBridge>>> = OnceLock::new();
static RAM_WIPE_HOOKS: OnceLock<Mutex<Vec<fn()>>> = OnceLock::new();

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
        let addr = hook as usize;
        if !hooks.iter().any(|&h| (h as usize) == addr) {
            hooks.push(hook);
        }
    }
}

pub fn trigger_ram_wipe() {
    let lock = RAM_WIPE_HOOKS.get_or_init(|| Mutex::new(Vec::new()));
    let hooks: Vec<fn()> = lock.lock().map(|g| g.clone()).unwrap_or_default();
    for f in hooks {
        f();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyTheme;

    impl ThemeModule for DummyTheme {
        fn id(&self) -> &'static str {
            "dummy-theme"
        }

        fn name(&self) -> &'static str {
            "Dummy Theme"
        }
    }

    #[test]
    fn theme_module_kind_and_trait_object_compile() {
        assert_ne!(ModuleKind::Theme, ModuleKind::Tab);
        let boxed: Box<dyn ThemeModule> = Box::new(DummyTheme);
        assert_eq!(boxed.id(), "dummy-theme");
        assert_eq!(boxed.name(), "Dummy Theme");
    }

    #[test]
    fn zeroize_helpers_wipe_bytes_and_strings() {
        let mut buf = [0xAAu8, 0x55, 0xFF, 0x11];
        zeroize_bytes(&mut buf);
        assert_eq!(buf, [0, 0, 0, 0]);

        let mut secret = String::from("super-secret-pin-1234");
        let cap = secret.capacity();
        assert!(cap >= secret.len());
        zeroize_string(&mut secret);
        assert!(secret.is_empty());
    }

    #[test]
    fn vault_bridge_and_ram_wipe_hooks_work() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static WIPE_CALLS: AtomicUsize = AtomicUsize::new(0);

        fn mock_load() -> Result<String, String> {
            Ok("github | user | pass".to_string())
        }
        fn mock_save(_content: &str) -> Result<(), String> {
            Ok(())
        }
        fn mock_wipe() {
            WIPE_CALLS.fetch_add(1, Ordering::SeqCst);
        }

        register_vault_bridge(mock_load, mock_save);
        assert_eq!(
            load_or_create_vault_passwords().unwrap(),
            "github | user | pass"
        );
        assert!(save_vault_passwords("updated").is_ok());

        let before = WIPE_CALLS.load(Ordering::SeqCst);
        register_ram_wipe_hook(mock_wipe);
        register_ram_wipe_hook(mock_wipe);
        trigger_ram_wipe();
        let after = WIPE_CALLS.load(Ordering::SeqCst);
        assert_eq!(after - before, 1, "duplicate wipe hooks must be deduplicated");
    }

    #[derive(Clone, Debug)]
    enum MockShellMsg {
        Switch(String),
        Popout(String),
        Fallback,
    }

    struct MockShell {
        teardowns: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl ShellModule for MockShell {
        type Message = MockShellMsg;

        fn id(&self) -> &'static str {
            "mock_shell"
        }

        fn title(&self) -> &'static str {
            "Mock Shell"
        }

        fn update(&mut self, msg: Self::Message, ctx: &ShellContext<'_>) -> Task<Self::Message> {
            match msg {
                MockShellMsg::Switch(tab) => ctx.switch_tab(&tab),
                MockShellMsg::Popout(tab) => {
                    let _ = ctx.mount_tab_standalone(&tab);
                }
                MockShellMsg::Fallback => ctx.fallback_to_standard_shell_with_reason("mock"),
            }
            Task::none()
        }

        fn view<'a>(&'a self, ctx: &ShellContext<'a>) -> Element<'a, Self::Message> {
            let inner = iced::widget::text("mock").into();
            let style = ctx.panel_style(&["dash-box"]);
            ctx.wrap_with_style_shaders(inner, style, 12, 320.0, 240.0, 0)
        }

        fn input_rects(&self, ctx: &ShellContext<'_>) -> Option<Vec<ResolvedRect>> {
            if ctx.is_open() {
                Some(vec![ResolvedRect {
                    x: 40,
                    y: 40,
                    w: 400,
                    h: 300,
                }])
            } else {
                Some(Vec::new())
            }
        }

        fn blur_rects(&self, ctx: &ShellContext<'_>) -> Option<Vec<ShellBlurRect>> {
            <Self as ShellModule>::input_rects(self, ctx).map(|rects| {
                rects
                    .into_iter()
                    .map(|r| ShellBlurRect::uniform(r, 14.0))
                    .collect()
            })
        }

        fn on_teardown(&mut self) {
            self.teardowns
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn sample_tabs() -> Vec<TabInfo> {
        vec![
            TabInfo {
                id: "run".to_string(),
                title: "Run".to_string(),
                lifecycle: ModuleLifecycle::Stateless,
                in_sidebar: true,
                is_loaded: true,
                badge: None,
            },
            TabInfo {
                id: "music".to_string(),
                title: "Music".to_string(),
                lifecycle: ModuleLifecycle::Stateful,
                in_sidebar: true,
                is_loaded: true,
                badge: Some("2".to_string()),
            },
        ]
    }

    #[test]
    fn shell_handle_and_context_contract_operations() {
        let mut badges = HashMap::new();
        badges.insert("music".to_string(), "2".to_string());
        let handle = ShellHandle::new(sample_tabs(), Some("run".to_string()), true, badges);

        let tokens = crate::style::resolve_tokens_from_config(&crate::core::config::AppConfig::default());
        let search = SearchRegistry::new();
        let ctx = ShellContext::new(
            &tokens,
            &search,
            MonitorInfo {
                logical_width: 1920,
                logical_height: 1080,
                scale_factor: 1.0,
                connector: "DP-1".to_string(),
            },
            true,
            false,
            60,
            Size::new(1920.0, 1080.0),
            handle.clone(),
        );

        assert_eq!(ctx.tabs().len(), 2);
        assert_eq!(ctx.active_tab(), Some("run"));
        assert!(ctx.is_open());
        assert_eq!(ctx.sidebar_badge("music"), Some("2"));
        assert_eq!(ctx.monitor_info().connector, "DP-1");

        ctx.switch_tab("music");
        ctx.kill_tab("music", true);
        let mounted = ctx
            .mount_tab_standalone("MUSIC")
            .expect("known tab should mount standalone");
        assert_eq!(mounted.tab_id, "music");
        assert_eq!(mounted.title, "Music");
        assert!(ctx.mount_tab_standalone("nonexistent").is_none());
        ctx.fallback_to_standard_shell();

        let actions = ctx.drain_actions();
        assert_eq!(
            actions,
            vec![
                ShellAction::SwitchTab("music".to_string()),
                ShellAction::KillTab {
                    tab_id: "music".to_string(),
                    reopen: true,
                },
                ShellAction::MountTabStandalone {
                    tab_id: "music".to_string(),
                    width: None,
                    height: None,
                },
                ShellAction::FallbackToStandardShell { reason: None },
            ]
        );
        assert_eq!(ctx.drain_actions().len(), 0);
    }

    #[test]
    fn shell_context_wrap_with_style_shaders_active_and_idle() {
        let mut tokens =
            crate::style::resolve_tokens_from_config(&crate::core::config::AppConfig::default());
        tokens.active_shader_key = Some("neon".to_string());
        let search = SearchRegistry::new();
        let handle = ShellHandle::new(sample_tabs(), Some("run".to_string()), true, HashMap::new());
        let backdrop = BackdropShader::default();
        let overlay = OverlayShader::default();

        // Active when drawer_open && shaders_enabled && active_shader_key && shaders bound
        let ctx_active = ShellContext::new(
            &tokens,
            &search,
            MonitorInfo::default(),
            true,
            true,
            60,
            Size::new(1920.0, 1080.0),
            handle.clone(),
        )
        .with_shaders(&backdrop, &overlay);
        assert!(ctx_active.shaders_active());
        let style_active = ctx_active.panel_style(&["dash-box"]);
        let _el_active: Element<'_, ()> = ctx_active.wrap_with_style_shaders(
            Space::new().into(),
            style_active,
            10,
            240.0,
            160.0,
            0,
        );

        // 0 Hz idle when drawer is closed or shaders disabled
        let ctx_closed = ShellContext::new(
            &tokens,
            &search,
            MonitorInfo::default(),
            false,
            true,
            60,
            Size::new(1920.0, 1080.0),
            handle,
        )
        .with_shaders(&backdrop, &overlay);
        assert!(!ctx_closed.shaders_active());
        let style_closed = ctx_closed.panel_style(&["dash-box"]);
        let _el_closed: Element<'_, ()> = ctx_closed.wrap_with_style_shaders(
            Space::new().into(),
            style_closed,
            10,
            240.0,
            160.0,
            0,
        );
    }

    #[test]
    fn mock_shell_module_dyn_dispatch_and_regions() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let teardowns = Arc::new(AtomicUsize::new(0));
        let mut dyn_shell: Box<dyn DynShellModule> = Box::new(MockShell {
            teardowns: teardowns.clone(),
        });

        let tokens = crate::style::resolve_tokens_from_config(&crate::core::config::AppConfig::default());
        let search = SearchRegistry::new();
        let handle = ShellHandle::new(sample_tabs(), Some("run".to_string()), true, HashMap::new());
        let ctx_open = ShellContext::new(
            &tokens,
            &search,
            MonitorInfo::default(),
            true,
            false,
            60,
            Size::new(1920.0, 1080.0),
            handle,
        );

        assert!(dyn_shell.on_mount(&ctx_open).is_ok());
        assert_eq!(dyn_shell.input_rects(&ctx_open).unwrap().len(), 1);
        assert_eq!(
            dyn_shell.blur_rects(&ctx_open).unwrap()[0].corner_radii,
            [14.0, 14.0, 14.0, 14.0]
        );
        assert!(dyn_shell.wants_keyboard(true));
        assert!(!dyn_shell.wants_keyboard(false));

        let _ = dyn_shell.update(
            ErasedMsg::new(MockShellMsg::Switch("music".to_string())),
            &ctx_open,
        );
        let _ = dyn_shell.update(
            ErasedMsg::new(MockShellMsg::Popout("music".to_string())),
            &ctx_open,
        );
        let _ = dyn_shell.update(ErasedMsg::new(MockShellMsg::Fallback), &ctx_open);

        let drained = ctx_open.drain_actions();
        assert_eq!(drained.len(), 3);
        assert!(matches!(drained[0], ShellAction::SwitchTab(ref s) if s == "music"));
        assert!(matches!(
            drained[1],
            ShellAction::MountTabStandalone { ref tab_id, .. } if tab_id == "music"
        ));
        assert!(matches!(
            drained[2],
            ShellAction::FallbackToStandardShell { reason: Some(ref r) } if r == "mock"
        ));

        drop(dyn_shell.view(&ctx_open));
        dyn_shell.on_teardown();
        assert_eq!(teardowns.load(Ordering::SeqCst), 1);
    }
}
