// @dash-id: run
// @dash-title: Run
// @dash-icon: 󰀻
// @dash-lifecycle: stateless
// @dash-hooks: search

//! Application launcher (`Run`), inline `= math` evaluator, binary page-cache
//! preloader, and unified `SearchRegistry` omnibar (`tab `, `c `/`clip `, `m `/`m:`, `app `).

use iced::alignment;
use iced::widget::{column, container, mouse_area, operation, row, stack, text, Id as WidgetId, Space};
use iced::{Alignment, Element, Length, Subscription, Task};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::chrome::spawn_blocking_task;
use crate::core::config::hypr_exec_with_rules;
use crate::core::events::{BusEvent, CoreEvent};
use crate::core::icons::{get_cached_icon, load_and_cache_icon};
use crate::core::module::{
    DynTabModule, ModuleContext, ModuleKind, ModuleLifecycle, SearchMatch, SearchProvider,
    SearchRegistry, SearchResult, TabMeta, TabModule,
};
use crate::core::storage::ModuleStorage;
use crate::core::{bin_exists, home_dir, lily_config_dir, xdg_data_dir};
use crate::style::frame::{rgba_image, CachedBgImage, ImageFit};
use crate::style::widgets::{
    fav_item_active_indicator_style, fav_item_btn, fav_item_btn_gliding, icon_text, plan_close_btn,
    plan_fmt_btn, popover_card, primary_btn, score_badge, search_bar, section_header, subnote,
    themed_scrollable,
};
use crate::style::StyleTokens;
use crate::widgets::{
    gliding_hash, gliding_indicator, gliding_target, GLIDING_LIST_SELECTION_DURATION,
};

pub const LAUNCHER_INPUT_ID: &str = "launcher-search-input";
pub const LAUNCHER_LIST_ID: &str = "launcher-results-scroll";
const APP_CACHE_TTL: Duration = Duration::from_secs(25);

pub fn search_input_id() -> WidgetId {
    WidgetId::new(LAUNCHER_INPUT_ID)
}

pub fn results_list_id() -> WidgetId {
    WidgetId::new(LAUNCHER_LIST_ID)
}

static APP_CACHE: OnceLock<Mutex<Option<(Instant, Vec<AppEntry>)>>> = OnceLock::new();
static PRELOAD_STARTED: OnceLock<AtomicBool> = OnceLock::new();

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct LauncherConfig {
    pub pinned_apps: HashSet<String>,
    pub preloaded_apps: HashSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEntry {
    pub desktop_id: String,
    pub name: String,
    pub name_lower: String,
    pub desc: String,
    pub desc_lower: String,
    pub icon: String,
    pub exec_name: String,
    pub exec_lower: String,
    pub exec_path: PathBuf,
    pub exec_cmdline: String,
    pub working_dir: Option<PathBuf>,
    pub terminal: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LauncherItem {
    QuickMath { expr_disp: String, ans: String },
    PreloadedApp(AppEntry),
    SearchMatch(SearchMatch),
    App(AppEntry),
    ShellCommand(String),
}

#[derive(Clone, Debug)]
pub enum LauncherMsg {
    QueryChanged(String),
    QuerySubmitted,
    MoveSelection(isize),
    ScrollChanged(f32, f32),
    AppsLoaded(Vec<AppEntry>),
    IconsDecoded(Vec<(String, Option<Arc<CachedBgImage>>)>),
    LaunchApp(AppEntry),
    RunShellCommand(String),
    ExecuteSearchMatch(SearchMatch),
    CopyMath(String),
    ResetMathCopiedHint(u64),
    OpenActionMenu(AppEntry),
    CloseActionMenu,
    TogglePin(String),
    TogglePreload(AppEntry),
    LaunchOnWorkspace(AppEntry, u8),
    Persisted,
}

pub struct LauncherTab {
    storage: ModuleStorage,
    config: LauncherConfig,
    apps: Vec<AppEntry>,
    icons: HashMap<String, Option<Arc<CachedBgImage>>>,
    icon_queue: VecDeque<String>,
    decoding_icons: bool,
    query: String,
    search_matches: Vec<SearchMatch>,
    prefix_triggered: bool,
    selected_index: usize,
    scroll_y: f32,
    viewport_height: f32,
    math_copied_hint: bool,
    math_hint_gen: u64,
    action_menu_app: Option<AppEntry>,
    status_note: Option<String>,
}

impl LauncherTab {
    pub fn new() -> Self {
        let storage = ModuleStorage::at_path(lily_config_dir().join("launcher.json"), false);
        let config: LauncherConfig = storage.load().unwrap_or_default();
        let apps = cached_apps_snapshot().unwrap_or_else(scan_installed_apps);

        if !config.preloaded_apps.is_empty() {
            let started = PRELOAD_STARTED.get_or_init(|| AtomicBool::new(false));
            if !started.swap(true, Ordering::AcqRel) {
                for app in &apps {
                    if config.preloaded_apps.contains(&app.name) {
                        preload_app_in_background(app.clone());
                    }
                }
            }
        }

        let mut tab = Self {
            storage,
            config,
            apps,
            icons: HashMap::new(),
            icon_queue: VecDeque::new(),
            decoding_icons: false,
            query: String::new(),
            search_matches: Vec::new(),
            prefix_triggered: false,
            selected_index: 0,
            scroll_y: 0.0,
            viewport_height: 420.0,
            math_copied_hint: false,
            math_hint_gen: 0,
            action_menu_app: None,
            status_note: None,
        };
        tab.sync_icon_queue();
        tab
    }

    fn sync_icon_queue(&mut self) {
        self.icon_queue.clear();
        let mut queued = HashSet::new();
        let mut ordered: Vec<&AppEntry> = Vec::with_capacity(self.apps.len());
        for a in &self.apps {
            if self.config.preloaded_apps.contains(&a.name)
                || self.config.pinned_apps.contains(&a.name)
            {
                ordered.push(a);
            }
        }
        for a in &self.apps {
            if !self.config.preloaded_apps.contains(&a.name)
                && !self.config.pinned_apps.contains(&a.name)
            {
                ordered.push(a);
            }
        }
        for app in ordered {
            let key = app.icon.trim();
            if key.is_empty() {
                continue;
            }
            if !self.icons.contains_key(key) {
                if let Some(hit) = get_cached_icon(key) {
                    self.icons.insert(key.to_string(), hit);
                    continue;
                }
                if queued.insert(key.to_string()) {
                    self.icon_queue.push_back(key.to_string());
                }
            }
        }
    }

    fn next_icon_batch_task(&mut self) -> Task<LauncherMsg> {
        if self.decoding_icons || self.icon_queue.is_empty() {
            return Task::none();
        }
        let mut batch = Vec::with_capacity(12);
        while batch.len() < 12 {
            let Some(key) = self.icon_queue.pop_front() else {
                break;
            };
            batch.push(key);
        }
        if batch.is_empty() {
            return Task::none();
        }
        self.decoding_icons = true;
        spawn_blocking_task(move || {
            let decoded = batch
                .into_iter()
                .map(|key| {
                    let img = load_and_cache_icon(&key, 48);
                    (key, img)
                })
                .collect();
            LauncherMsg::IconsDecoded(decoded)
        })
    }

    fn persist_task(&self) -> Task<LauncherMsg> {
        self.storage
            .save_debounced(&self.config, LauncherMsg::Persisted)
    }

    fn filtered_apps(&self) -> Vec<(i32, &AppEntry)> {
        rank_apps(&self.apps, &self.query, &self.config.pinned_apps)
    }

    fn preloaded_apps(&self) -> Vec<&AppEntry> {
        self.apps
            .iter()
            .filter(|a| self.config.preloaded_apps.contains(&a.name))
            .collect()
    }

    pub fn visible_items(&self) -> Vec<LauncherItem> {
        let trimmed = self.query.trim();
        let math_eval = (!self.prefix_triggered && !trimmed.is_empty())
            .then(|| eval_quick_math(trimmed))
            .flatten();

        let ranked_apps = if self.prefix_triggered {
            Vec::new()
        } else {
            self.filtered_apps()
        };

        let mut items = Vec::new();

        if trimmed.starts_with('=') {
            if let Some((ref expr_disp, ref ans)) = math_eval {
                items.push(LauncherItem::QuickMath {
                    expr_disp: expr_disp.clone(),
                    ans: ans.clone(),
                });
            }
        }

        if trimmed.is_empty() {
            for app in self.preloaded_apps() {
                items.push(LauncherItem::PreloadedApp(app.clone()));
            }
        }

        let app_top_score = ranked_apps.first().map(|(s, _)| *s).unwrap_or(i32::MIN);
        let provider_top_score = self
            .search_matches
            .first()
            .map(|m| m.result.score)
            .unwrap_or(i32::MIN);

        let show_providers_first = self.prefix_triggered || provider_top_score > app_top_score;

        if show_providers_first && !self.search_matches.is_empty() {
            for m in self.search_matches.iter().take(16) {
                items.push(LauncherItem::SearchMatch(m.clone()));
            }
        }

        if !self.prefix_triggered && !ranked_apps.is_empty() {
            for (_, app) in ranked_apps.iter().take(60) {
                items.push(LauncherItem::App((*app).clone()));
            }
        }

        if !show_providers_first && !self.search_matches.is_empty() {
            for m in self.search_matches.iter().take(16) {
                items.push(LauncherItem::SearchMatch(m.clone()));
            }
        }

        if !self.prefix_triggered && ranked_apps.is_empty() && !trimmed.is_empty() {
            if !trimmed.starts_with('=') {
                if let Some((ref expr_disp, ref ans)) = math_eval {
                    items.push(LauncherItem::QuickMath {
                        expr_disp: expr_disp.clone(),
                        ans: ans.clone(),
                    });
                }
            }
            if self.search_matches.is_empty() {
                items.push(LauncherItem::ShellCommand(trimmed.to_string()));
            }
        }

        items
    }

    fn reset_search_state(&mut self) -> Task<LauncherMsg> {
        self.query.clear();
        self.search_matches.clear();
        self.prefix_triggered = false;
        self.selected_index = 0;
        self.action_menu_app = None;
        self.status_note = None;
        self.math_copied_hint = false;
        self.scroll_y = 0.0;
        operation::scroll_to(
            results_list_id(),
            operation::AbsoluteOffset {
                x: None,
                y: Some(0.0),
            },
        )
    }

    fn clamp_selection(&mut self) {
        let len = self.visible_items().len();
        if len == 0 {
            self.selected_index = 0;
        } else if self.selected_index >= len {
            self.selected_index = len - 1;
        }
    }

    fn scroll_to_selected_task(&mut self, items: &[LauncherItem]) -> Task<LauncherMsg> {
        if items.is_empty() || self.selected_index == 0 {
            self.scroll_y = 0.0;
            return operation::scroll_to(
                results_list_id(),
                operation::AbsoluteOffset {
                    x: None,
                    y: Some(0.0),
                },
            );
        }

        let target = self.selected_index.min(items.len() - 1);
        let mut y = 0.0f32;
        let mut prev_section: Option<u8> = None;
        let mut target_top = 0.0f32;
        let mut target_bottom = 0.0f32;

        for (idx, item) in items.iter().enumerate() {
            let section = match item {
                LauncherItem::QuickMath { .. } => 0,
                LauncherItem::PreloadedApp(_) => 1,
                LauncherItem::SearchMatch(_) => 2,
                LauncherItem::App(_) => 3,
                LauncherItem::ShellCommand(_) => 4,
            };
            if prev_section != Some(section) {
                y += 30.0;
                prev_section = Some(section);
            }
            let row_h = match item {
                LauncherItem::QuickMath { .. } => 68.0,
                LauncherItem::SearchMatch(m) if m.result.subtitle.is_some() => 52.0,
                _ => 44.0,
            };
            if idx == target {
                target_top = y;
                target_bottom = y + row_h;
                break;
            }
            y += row_h + 6.0;
        }

        let vp_h = self.viewport_height.max(120.0);
        if target_top < self.scroll_y {
            let next_y = (target_top - 8.0).max(0.0);
            self.scroll_y = next_y;
            operation::scroll_to(
                results_list_id(),
                operation::AbsoluteOffset {
                    x: None,
                    y: Some(next_y),
                },
            )
        } else if target_bottom > self.scroll_y + vp_h {
            let next_y = (target_bottom - vp_h + 8.0).max(0.0);
            self.scroll_y = next_y;
            operation::scroll_to(
                results_list_id(),
                operation::AbsoluteOffset {
                    x: None,
                    y: Some(next_y),
                },
            )
        } else {
            Task::none()
        }
    }

    pub fn move_selection(&mut self, delta: isize) -> Task<LauncherMsg> {
        let items = self.visible_items();
        if items.is_empty() {
            self.selected_index = 0;
            return Task::none();
        }
        let max_idx = items.len() - 1;
        let cur = self.selected_index.min(max_idx) as isize;
        self.selected_index = (cur + delta).clamp(0, max_idx as isize) as usize;
        self.scroll_to_selected_task(&items)
    }

    fn execute_selected(&mut self, ctx: &mut ModuleContext<'_>) -> Task<LauncherMsg> {
        let items = self.visible_items();
        if items.is_empty() {
            return Task::none();
        }
        let idx = self.selected_index.min(items.len() - 1);
        match items[idx].clone() {
            LauncherItem::QuickMath { ans, .. } => {
                copy_to_clipboard(&ans);
                ctx.play_sound("button_click");
                self.math_copied_hint = true;
                self.math_hint_gen = self.math_hint_gen.wrapping_add(1);
                let gen = self.math_hint_gen;
                Task::perform(
                    async move {
                        std::thread::sleep(Duration::from_millis(1000));
                        gen
                    },
                    LauncherMsg::ResetMathCopiedHint,
                )
            }
            LauncherItem::SearchMatch(m) => self.execute_search_match(&m, ctx),
            LauncherItem::PreloadedApp(app) | LauncherItem::App(app) => {
                launch_app(&app);
                ctx.play_sound("button_click");
                let reset_task = self.reset_search_state();
                ctx.close_drawer();
                reset_task
            }
            LauncherItem::ShellCommand(cmd) => {
                run_shell_command(&cmd);
                ctx.play_sound("button_click");
                let reset_task = self.reset_search_state();
                ctx.close_drawer();
                reset_task
            }
        }
    }

    fn execute_search_match(
        &mut self,
        m: &SearchMatch,
        ctx: &mut ModuleContext<'_>,
    ) -> Task<LauncherMsg> {
        ctx.search.execute(m);
        match m.provider_id.as_str() {
            "tabs" => {
                ctx.play_sound("tab_switch");
                ctx.switch_tab(&m.result.action_id);
            }
            "music" => {
                ctx.play_sound("button_click");
                ctx.events
                    .publish_custom("music:search_action", m.result.action_id.clone());
                ctx.switch_tab("music");
            }
            _ => {
                ctx.play_sound("button_click");
                ctx.close_drawer();
            }
        }
        self.reset_search_state()
    }
}

impl Default for LauncherTab {
    fn default() -> Self {
        Self::new()
    }
}

impl TabModule for LauncherTab {
    type Message = LauncherMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "run",
            title: "Run",
            icon: "󰀻",
            lifecycle: ModuleLifecycle::Stateless,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: false,
        }
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        Some(LAUNCHER_INPUT_ID)
    }

    fn register_search(&self, registry: &SearchRegistry) {
        register_search(registry);
    }

    fn on_show(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        let reset_task = self.reset_search_state();
        self.sync_icon_queue();
        let icon_task = self.next_icon_batch_task();
        if cached_apps_snapshot().is_some() {
            return Task::batch([reset_task, icon_task]);
        }
        let scan_task = spawn_blocking_task(|| LauncherMsg::AppsLoaded(scan_installed_apps()));
        Task::batch([reset_task, icon_task, scan_task])
    }

    fn on_event(
        &mut self,
        event: &BusEvent,
        ctx: &mut ModuleContext<'_>,
    ) -> Task<Self::Message> {
        match event {
            BusEvent::Core(CoreEvent::DrawerToggled(false)) => self.reset_search_state(),
            BusEvent::Core(CoreEvent::DrawerToggled(true)) => {
                let reset_task = self.reset_search_state();
                self.sync_icon_queue();
                let icon_task = self.next_icon_batch_task();
                if cached_apps_snapshot().is_some() {
                    Task::batch([reset_task, icon_task])
                } else {
                    let scan_task =
                        spawn_blocking_task(|| LauncherMsg::AppsLoaded(scan_installed_apps()));
                    Task::batch([reset_task, icon_task, scan_task])
                }
            }
            BusEvent::Custom { topic, payload } if topic == "run:nav" => match payload.as_str() {
                "up" => self.move_selection(-1),
                "down" => self.move_selection(1),
                _ => Task::none(),
            },
            BusEvent::Custom { topic, .. } if topic == "run:submit" => self.execute_selected(ctx),
            BusEvent::Custom { topic, .. } if topic == "run:clear" => self.reset_search_state(),
            BusEvent::Custom { topic, .. } if topic == "popovers:close" => {
                self.action_menu_app = None;
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        match msg {
            LauncherMsg::QueryChanged(q) => {
                self.query = q;
                self.selected_index = 0;
                self.scroll_y = 0.0;
                self.math_copied_hint = false;
                self.status_note = None;
                let batch = ctx.search.query(&self.query);
                self.search_matches = batch.results;
                self.prefix_triggered = batch.prefix_triggered;
                operation::scroll_to(
                    results_list_id(),
                    operation::AbsoluteOffset {
                        x: None,
                        y: Some(0.0),
                    },
                )
            }
            LauncherMsg::QuerySubmitted => self.execute_selected(ctx),
            LauncherMsg::MoveSelection(delta) => self.move_selection(delta),
            LauncherMsg::ScrollChanged(y, h) => {
                self.scroll_y = y;
                if h > 1.0 {
                    self.viewport_height = h;
                }
                Task::none()
            }
            LauncherMsg::AppsLoaded(apps) => {
                self.apps = apps;
                self.clamp_selection();
                self.sync_icon_queue();
                self.next_icon_batch_task()
            }
            LauncherMsg::IconsDecoded(decoded) => {
                self.decoding_icons = false;
                for (key, img) in decoded {
                    self.icons.insert(key, img);
                }
                self.next_icon_batch_task()
            }
            LauncherMsg::LaunchApp(app) => {
                self.action_menu_app = None;
                launch_app(&app);
                ctx.play_sound("button_click");
                let reset_task = self.reset_search_state();
                ctx.close_drawer();
                reset_task
            }
            LauncherMsg::RunShellCommand(cmd) => {
                run_shell_command(&cmd);
                ctx.play_sound("button_click");
                let reset_task = self.reset_search_state();
                ctx.close_drawer();
                reset_task
            }
            LauncherMsg::ExecuteSearchMatch(m) => self.execute_search_match(&m, ctx),
            LauncherMsg::CopyMath(ans) => {
                copy_to_clipboard(&ans);
                ctx.play_sound("button_click");
                self.math_copied_hint = true;
                self.math_hint_gen = self.math_hint_gen.wrapping_add(1);
                let gen = self.math_hint_gen;
                Task::perform(
                    async move {
                        std::thread::sleep(Duration::from_millis(1000));
                        gen
                    },
                    LauncherMsg::ResetMathCopiedHint,
                )
            }
            LauncherMsg::ResetMathCopiedHint(gen) => {
                if self.math_hint_gen == gen {
                    self.math_copied_hint = false;
                }
                Task::none()
            }
            LauncherMsg::OpenActionMenu(app) => {
                ctx.play_sound("button_click");
                self.action_menu_app = Some(app);
                Task::none()
            }
            LauncherMsg::CloseActionMenu => {
                self.action_menu_app = None;
                Task::none()
            }
            LauncherMsg::TogglePin(name) => {
                if !self.config.pinned_apps.remove(&name) {
                    self.config.pinned_apps.insert(name);
                }
                self.action_menu_app = None;
                ctx.play_sound("button_click");
                self.persist_task()
            }
            LauncherMsg::TogglePreload(app) => {
                let added = if self.config.preloaded_apps.remove(&app.name) {
                    false
                } else {
                    self.config.preloaded_apps.insert(app.name.clone());
                    true
                };
                self.action_menu_app = None;
                ctx.play_sound("button_click");
                if added {
                    preload_app_in_background(app);
                }
                self.persist_task()
            }
            LauncherMsg::LaunchOnWorkspace(app, ws) => {
                let rules = format!("workspace {} silent", ws);
                hypr_exec_with_rules(&rules, &app.exec_cmdline);
                self.action_menu_app = None;
                ctx.play_sound("button_click");
                let reset_task = self.reset_search_state();
                ctx.close_drawer();
                reset_task
            }
            LauncherMsg::Persisted => Task::none(),
        }
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let search_input = search_bar(
            tokens,
            "Search apps, tabs, c <clipboard>, commands, or = math...",
            &self.query,
            Some(LAUNCHER_INPUT_ID),
            LauncherMsg::QueryChanged,
            Some(LauncherMsg::QuerySubmitted),
        );

        let trimmed = self.query.trim();
        let math_eval = (!self.prefix_triggered && !trimmed.is_empty())
            .then(|| eval_quick_math(trimmed))
            .flatten();

        let ranked_apps = if self.prefix_triggered {
            Vec::new()
        } else {
            self.filtered_apps()
        };

        let preloaded = if trimmed.is_empty() {
            self.preloaded_apps()
        } else {
            Vec::new()
        };
        let app_top_score = ranked_apps.first().map(|(s, _)| *s).unwrap_or(i32::MIN);
        let provider_top_score = self
            .search_matches
            .first()
            .map(|m| m.result.score)
            .unwrap_or(i32::MIN);
        let show_providers_first = self.prefix_triggered || provider_top_score > app_top_score;

        let mut total_items = 0usize;
        if trimmed.starts_with('=') && math_eval.is_some() {
            total_items += 1;
        }
        total_items += preloaded.len();
        if !self.search_matches.is_empty() {
            total_items += self.search_matches.len().min(16);
        }
        if !self.prefix_triggered {
            total_items += ranked_apps.len().min(60);
            if ranked_apps.is_empty() && !trimmed.is_empty() {
                if !trimmed.starts_with('=') && math_eval.is_some() {
                    total_items += 1;
                }
                if self.search_matches.is_empty() {
                    total_items += 1;
                }
            }
        }
        let active_idx = if total_items == 0 {
            None
        } else {
            Some(self.selected_index.min(total_items - 1))
        };
        let mut item_idx = 0usize;

        let mut sig_hasher = DefaultHasher::new();
        trimmed.hash(&mut sig_hasher);
        self.prefix_triggered.hash(&mut sig_hasher);
        math_eval
            .as_ref()
            .map(|(e, a)| (e.as_str(), a.as_str()))
            .hash(&mut sig_hasher);
        preloaded.len().hash(&mut sig_hasher);
        for app in &preloaded {
            app.name.hash(&mut sig_hasher);
        }
        self.search_matches.len().min(16).hash(&mut sig_hasher);
        for m in self.search_matches.iter().take(16) {
            m.provider_id.hash(&mut sig_hasher);
            m.result.action_id.hash(&mut sig_hasher);
        }
        if !self.prefix_triggered {
            ranked_apps.len().min(60).hash(&mut sig_hasher);
            for (_, app) in ranked_apps.iter().take(60) {
                app.desktop_id.hash(&mut sig_hasher);
            }
        }
        let list_sig = sig_hasher.finish();
        let active_key = active_idx.map(|i| gliding_hash(("run_sel", i)));

        let mut list = column![].spacing(6).width(Length::Fill);

        // Explicit `= math` always leads at the very top
        if trimmed.starts_with('=') {
            if let Some((ref expr_disp, ref ans)) = math_eval {
                let is_sel = active_idx == Some(item_idx);
                list = list.push(self.view_math_card(tokens, expr_disp, ans, is_sel));
                item_idx += 1;
            }
        }

        // Preloaded apps section when query is empty
        if !preloaded.is_empty() {
            list = list.push(section_header(tokens, "PRELOADED IN RAM"));
            for app in preloaded {
                let is_sel = active_idx == Some(item_idx);
                list = list.push(self.view_app_row(tokens, app, true, is_sel));
                item_idx += 1;
            }
        }

        if show_providers_first && !self.search_matches.is_empty() {
            let count = self.search_matches.len().min(16);
            list = list.push(self.view_search_results(tokens, item_idx, active_idx));
            item_idx += count;
        }

        if !self.prefix_triggered && !ranked_apps.is_empty() {
            list = list.push(section_header(tokens, "APPLICATIONS"));
            for (_, app) in ranked_apps.iter().take(60) {
                let is_sel = active_idx == Some(item_idx);
                list = list.push(self.view_app_row(tokens, app, false, is_sel));
                item_idx += 1;
            }
        }

        if !show_providers_first && !self.search_matches.is_empty() {
            let count = self.search_matches.len().min(16);
            list = list.push(self.view_search_results(tokens, item_idx, active_idx));
            item_idx += count;
        }

        if !self.prefix_triggered && ranked_apps.is_empty() && !trimmed.is_empty() {
            if !trimmed.starts_with('=') {
                if let Some((ref expr_disp, ref ans)) = math_eval {
                    let is_sel = active_idx == Some(item_idx);
                    list = list.push(self.view_math_card(tokens, expr_disp, ans, is_sel));
                    item_idx += 1;
                }
            }
            if self.search_matches.is_empty() {
                list = list.push(section_header(tokens, "SHELL COMMAND"));
                let cmd = trimmed.to_string();
                let is_sel = active_idx == Some(item_idx);
                let cmd_btn = fav_item_btn_gliding(
                    tokens,
                    row![
                        icon_text(tokens, "󰆍", 13.0).color(tokens.accent2(0.95)),
                        text(format!("Run command: {}", trimmed))
                            .size(tokens.fs(13.0))
                            .width(Length::Fill),
                        score_badge(tokens, if is_sel { "▸ ->" } else { "->" }),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                    is_sel,
                    LauncherMsg::RunShellCommand(cmd),
                )
                .width(Length::Fill);
                list = list.push(gliding_target(cmd_btn, is_sel));
            }
        } else if self.prefix_triggered && self.search_matches.is_empty() {
            list = list.push(
                container(subnote(tokens, "No matching omnibar results for this prefix."))
                    .padding([8, 4]),
            );
        } else if trimmed.is_empty() && ranked_apps.is_empty() {
            list = list.push(
                container(subnote(tokens, "No desktop applications found."))
                    .padding([8, 4]),
            );
        }

        let (pill_style, edge_bar) = fav_item_active_indicator_style(tokens);
        let gliding_list = gliding_indicator(list, list_sig, active_key)
            .pill_style(pill_style)
            .maybe_edge_bar(edge_bar)
            .duration(GLIDING_LIST_SELECTION_DURATION);

        let base = column![
            search_input,
            themed_scrollable(tokens, gliding_list)
                .id(results_list_id())
                .on_scroll(|vp| LauncherMsg::ScrollChanged(
                    vp.absolute_offset().y,
                    vp.bounds().height
                ))
                .height(Length::Fill)
                .width(Length::Fill),
        ]
        .spacing(8)
        .width(Length::Fill)
        .height(Length::Fill);

        let mut root = stack![base];
        if let Some(ref target) = self.action_menu_app {
            let dismiss_layer = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                .on_press(LauncherMsg::CloseActionMenu);
            let menu = self.view_action_overlay(tokens, target);
            root = root.push(dismiss_layer).push(menu);
        }
        root.width(Length::Fill).height(Length::Fill).into()
    }

    fn subscription(&self, _drawer_open: bool) -> Subscription<Self::Message> {
        Subscription::none()
    }

    fn shutdown(&mut self) {
        self.storage.flush();
    }
}

impl LauncherTab {
    fn view_math_card<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        expr_disp: &str,
        ans: &str,
        is_selected: bool,
    ) -> Element<'a, LauncherMsg> {
        let hint = if self.math_copied_hint {
            "Copied!"
        } else if is_selected {
            "▸ Copy (wl-copy)"
        } else {
            "Copy (wl-copy)"
        };
        let card = fav_item_btn_gliding(
            tokens,
            column![
                row![
                    text(format!("= {}", ans))
                        .font(tokens.ui_font_bold())
                        .size(tokens.fs(16.0))
                        .color(tokens.accent2(1.0))
                        .width(Length::Fill),
                    score_badge(tokens, hint),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
                subnote(tokens, expr_disp),
            ]
            .spacing(2),
            is_selected,
            LauncherMsg::CopyMath(ans.to_string()),
        )
        .width(Length::Fill);

        column![
            section_header(tokens, "QUICK MATH"),
            gliding_target(card, is_selected),
        ]
        .spacing(6)
        .width(Length::Fill)
        .into()
    }

    fn view_search_results<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        start_idx: usize,
        active_idx: Option<usize>,
    ) -> Element<'a, LauncherMsg> {
        let header = if self.prefix_triggered {
            "OMNIBAR RESULTS"
        } else {
            "DASHBOARD"
        };
        let mut col = column![section_header(tokens, header)]
            .spacing(6)
            .width(Length::Fill);

        for (offset, m) in self.search_matches.iter().take(16).enumerate() {
            let is_sel = active_idx == Some(start_idx + offset);
            let icon = m.result.icon.as_deref().unwrap_or("󰍉");
            let mut label_col = column![
                text(&m.result.title)
                    .size(tokens.fs(13.0))
                    .color(if is_sel {
                        tokens.accent2(1.0)
                    } else {
                        tokens.fg_main()
                    }),
            ]
            .spacing(2)
            .width(Length::Fill);
            if let Some(ref sub) = m.result.subtitle {
                label_col = label_col.push(subnote(tokens, sub));
            }
            let badge = if is_sel {
                format!("▸ {}", m.provider_title)
            } else {
                m.provider_title.clone()
            };
            let btn = fav_item_btn_gliding(
                tokens,
                row![
                    icon_text(tokens, icon, 15.0).color(tokens.accent2(0.9)),
                    label_col,
                    score_badge(tokens, &badge),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                is_sel,
                LauncherMsg::ExecuteSearchMatch(m.clone()),
            )
            .width(Length::Fill);
            col = col.push(gliding_target(btn, is_sel));
        }

        col.into()
    }

    fn view_app_row<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        app: &'a AppEntry,
        is_preload_section: bool,
        is_selected: bool,
    ) -> Element<'a, LauncherMsg> {
        let is_pin = self.config.pinned_apps.contains(&app.name);
        let is_pre = self.config.preloaded_apps.contains(&app.name);
        let base_badge = if is_preload_section {
            "[RAM] ->"
        } else if is_pin && is_pre {
            "[PIN+RAM] ->"
        } else if is_pin {
            "[PIN] ->"
        } else if is_pre {
            "[RAM] ->"
        } else {
            "->"
        };
        let badge = if is_selected {
            format!("▸ {}", base_badge)
        } else {
            base_badge.to_string()
        };

        let icon_el: Element<'a, LauncherMsg> = match self
            .icons
            .get(app.icon.trim())
            .and_then(|opt| opt.as_ref())
        {
            Some(img) => rgba_image(img.clone(), 20.0, 20.0, 3.0, ImageFit::Contain),
            None => {
                let ico_box = tokens.row_h(20.0);
                container(icon_text(tokens, "󰀻", 15.0).color(tokens.accent2(0.75)))
                    .width(Length::Fixed(ico_box))
                    .height(Length::Fixed(ico_box))
                    .align_x(alignment::Horizontal::Center)
                    .align_y(alignment::Vertical::Center)
                    .into()
            }
        };

        let main_btn = fav_item_btn_gliding(
            tokens,
            row![
                icon_el,
                text(&app.name)
                    .size(tokens.fs(14.0))
                    .color(if is_selected {
                        tokens.accent2(1.0)
                    } else {
                        tokens.fg_main()
                    })
                    .width(Length::Fill),
                score_badge(tokens, &badge),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            is_selected,
            LauncherMsg::LaunchApp(app.clone()),
        )
        .padding([6, 8])
        .width(Length::Fill);

        gliding_target(
            mouse_area(main_btn).on_right_press(LauncherMsg::OpenActionMenu(app.clone())),
            is_selected,
        )
        .into()
    }

    fn view_action_overlay<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        app: &'a AppEntry,
    ) -> Element<'a, LauncherMsg> {
        let is_pin = self.config.pinned_apps.contains(&app.name);
        let is_pre = self.config.preloaded_apps.contains(&app.name);

        let mut ws_row = row![].spacing(4);
        for ws in 1u8..=5 {
            ws_row = ws_row.push(plan_fmt_btn(
                tokens,
                text(ws.to_string()).size(tokens.fs(11.0)),
                false,
                LauncherMsg::LaunchOnWorkspace(app.clone(), ws),
            ));
        }

        let card = popover_card(
            tokens,
            column![
                row![
                    text(&app.name)
                        .size(tokens.fs(12.0))
                        .color(tokens.accent2(1.0))
                        .width(Length::Fill),
                    plan_close_btn(tokens, text("×").size(tokens.fs(12.0)), LauncherMsg::CloseActionMenu),
                ]
                .align_y(Alignment::Center),
                subnote(tokens, &app.exec_name),
                primary_btn(tokens, "Launch Now", LauncherMsg::LaunchApp(app.clone()))
                    .width(Length::Fill),
                fav_item_btn(
                    tokens,
                    text(if is_pin { "Unpin App" } else { "Pin App to Top" }).size(tokens.fs(12.0)),
                    is_pin,
                    LauncherMsg::TogglePin(app.name.clone()),
                )
                .width(Length::Fill),
                fav_item_btn(
                    tokens,
                    text(if is_pre {
                        "Remove from Preload"
                    } else {
                        "Preload in Background"
                    })
                    .size(tokens.fs(12.0)),
                    is_pre,
                    LauncherMsg::TogglePreload(app.clone()),
                )
                .width(Length::Fill),
                subnote(tokens, "Open on Workspace (silent):"),
                ws_row,
            ]
            .spacing(6),
            240.0,
        );

        container(mouse_area(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .align_y(alignment::Vertical::Center)
            .into()
    }
}

pub fn build() -> Box<dyn DynTabModule> {
    Box::new(LauncherTab::new())
}

pub fn register_search(registry: &SearchRegistry) {
    registry.register(
        SearchProvider::new(
            "launcher",
            "Applications",
            ["app", "run"],
            |q| {
                let apps = cached_apps_snapshot().unwrap_or_else(scan_installed_apps);
                let cfg: LauncherConfig =
                    ModuleStorage::at_path(lily_config_dir().join("launcher.json"), false)
                        .load()
                        .unwrap_or_default();
                rank_apps(&apps, q, &cfg.pinned_apps)
                    .into_iter()
                    .take(8)
                    .map(|(score, app)| {
                        let mut res = SearchResult::new(app.name.clone(), app.desktop_id.clone())
                            .icon("󰀻")
                            .score(score);
                        if !app.desc.is_empty() {
                            res = res.subtitle(app.desc.clone());
                        } else if !app.exec_name.is_empty() {
                            res = res.subtitle(app.exec_name.clone());
                        }
                        res
                    })
                    .collect()
            },
            |action_id| {
                let apps = cached_apps_snapshot().unwrap_or_else(scan_installed_apps);
                if let Some(app) = apps
                    .into_iter()
                    .find(|a| a.desktop_id == action_id || a.name == action_id)
                {
                    launch_app(&app);
                }
            },
        )
        .global(false),
    );
}

fn cached_apps_snapshot() -> Option<Vec<AppEntry>> {
    let lock = APP_CACHE.get_or_init(|| Mutex::new(None));
    let guard = lock.lock().ok()?;
    guard
        .as_ref()
        .filter(|(ts, _)| ts.elapsed() < APP_CACHE_TTL)
        .map(|(_, apps)| apps.clone())
}

fn desktop_search_dirs() -> Vec<PathBuf> {
    let home = home_dir();
    let mut dirs = vec![
        xdg_data_dir().join("applications"),
        home.join(".local/share/applications"),
        home.join(".local/share/flatpak/exports/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
    ];
    if let Ok(xdg_dirs) = std::env::var("XDG_DATA_DIRS") {
        for raw in xdg_dirs.split(':').filter(|s| !s.is_empty()) {
            let candidate = PathBuf::from(raw).join("applications");
            if !dirs.contains(&candidate) {
                dirs.push(candidate);
            }
        }
    }
    dirs
}

fn collect_desktop_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_desktop_files(root, &path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("desktop") {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('/', "-");
            out.push((rel, path));
        }
    }
}

pub fn scan_installed_apps() -> Vec<AppEntry> {
    if let Some(cached) = cached_apps_snapshot() {
        return cached;
    }

    let mut seen_ids: HashMap<String, AppEntry> = HashMap::new();
    for dir in desktop_search_dirs() {
        if !dir.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        collect_desktop_files(&dir, &dir, &mut files);
        for (desktop_id, path) in files {
            if seen_ids.contains_key(&desktop_id) {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            if let Some(entry) = parse_desktop_entry(&raw, &desktop_id) {
                seen_ids.insert(desktop_id, entry);
            }
        }
    }

    let mut apps: Vec<AppEntry> = seen_ids.into_values().collect();
    apps.sort_by(|a, b| a.name_lower.cmp(&b.name_lower));

    let lock = APP_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = Some((Instant::now(), apps.clone()));
    }
    apps
}

pub fn clean_exec_cmdline(raw: &str) -> String {
    raw.split_whitespace()
        .filter(|part| {
            !matches!(
                *part,
                "%f" | "%F"
                    | "%u"
                    | "%U"
                    | "%d"
                    | "%D"
                    | "%n"
                    | "%N"
                    | "%i"
                    | "%c"
                    | "%k"
                    | "%v"
                    | "%m"
            ) && !part.starts_with('%')
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn split_cmdline_tokens(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for ch in raw.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(ch),
            },
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

pub fn parse_desktop_entry(contents: &str, desktop_id: &str) -> Option<AppEntry> {
    let mut in_desktop_entry = false;
    let mut entry_type = String::new();
    let mut name = String::new();
    let mut exec_raw = String::new();
    let mut comment = String::new();
    let mut generic_name = String::new();
    let mut keywords = String::new();
    let mut icon = String::new();
    let mut path_dir = String::new();
    let mut no_display = false;
    let mut hidden = false;
    let mut terminal = false;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if line == "[Desktop Entry]" {
                in_desktop_entry = true;
                continue;
            } else if in_desktop_entry {
                break;
            } else {
                continue;
            }
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "Type" => entry_type = val.to_string(),
            "Name" => {
                if name.is_empty() {
                    name = val.to_string();
                }
            }
            "Exec" => exec_raw = val.to_string(),
            "Comment" => {
                if comment.is_empty() {
                    comment = val.to_string();
                }
            }
            "GenericName" => {
                if generic_name.is_empty() {
                    generic_name = val.to_string();
                }
            }
            "Keywords" => {
                if keywords.is_empty() {
                    keywords = val.replace(';', " ");
                }
            }
            "Icon" => {
                if icon.is_empty() {
                    icon = val.to_string();
                }
            }
            "Path" => path_dir = val.to_string(),
            "NoDisplay" => no_display = val.eq_ignore_ascii_case("true"),
            "Hidden" => hidden = val.eq_ignore_ascii_case("true"),
            "Terminal" => terminal = val.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    if entry_type != "Application" || no_display || hidden || name.is_empty() || exec_raw.is_empty()
    {
        return None;
    }

    let exec_cmdline = clean_exec_cmdline(&exec_raw);
    if exec_cmdline.is_empty() {
        return None;
    }
    let tokens = split_cmdline_tokens(&exec_cmdline);
    let first_tok = tokens.first()?.clone();
    let exec_path = PathBuf::from(&first_tok);
    let exec_name = exec_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| first_tok.clone());

    let desc = if !comment.is_empty() {
        comment.clone()
    } else {
        generic_name.clone()
    };
    let desc_search = [comment, generic_name, keywords]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();

    Some(AppEntry {
        desktop_id: desktop_id.to_string(),
        name_lower: name.to_lowercase(),
        name,
        desc,
        desc_lower: desc_search,
        icon,
        exec_lower: exec_name.to_lowercase(),
        exec_name,
        exec_path,
        exec_cmdline,
        working_dir: (!path_dir.is_empty()).then(|| PathBuf::from(path_dir)),
        terminal,
    })
}

/// Scores an app against a non-empty lowercase query so exact/prefix/word-start name & binary
/// matches always rank above mid-word or description-only matches (e.g. `"tor"` puts `Tor Browser`
/// at #1 instead of `"text ediTOR"` / `"moniTOR"`).
pub fn app_match_score(app: &AppEntry, q_lower: &str, is_pinned: bool) -> Option<i32> {
    let name = app.name_lower.as_str();
    let exec = app.exec_lower.as_str();
    let desc = app.desc_lower.as_str();

    let word_starts = |s: &str| {
        s.split(|c: char| !c.is_alphanumeric())
            .any(|w| !w.is_empty() && w.starts_with(q_lower))
    };

    let mut score = if name == q_lower || exec == q_lower {
        1000
    } else if name.starts_with(q_lower) {
        900 - (name.len().min(60) as i32)
    } else if exec.starts_with(q_lower) {
        830 - (exec.len().min(40) as i32)
    } else if word_starts(name) {
        760 - (name.len().min(50) as i32)
    } else if let Some(pos) = name.find(q_lower) {
        560 - (pos.min(40) as i32)
    } else if let Some(pos) = exec.find(q_lower) {
        460 - (pos.min(40) as i32)
    } else if word_starts(desc) {
        240
    } else if desc.contains(q_lower) {
        100
    } else {
        return None;
    };

    if is_pinned {
        score += 35;
    }
    Some(score)
}

pub fn rank_apps<'a>(
    apps: &'a [AppEntry],
    query: &str,
    pinned: &HashSet<String>,
) -> Vec<(i32, &'a AppEntry)> {
    let q_lower = query.trim().to_lowercase();
    if q_lower.is_empty() {
        let mut out: Vec<(i32, &AppEntry)> = apps
            .iter()
            .map(|app| {
                let score = if pinned.contains(&app.name) { 35 } else { 0 };
                (score, app)
            })
            .collect();
        out.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.name_lower.cmp(&b.1.name_lower))
        });
        return out;
    }

    let mut out: Vec<(i32, &AppEntry)> = apps
        .iter()
        .filter_map(|app| {
            let score = app_match_score(app, &q_lower, pinned.contains(&app.name))?;
            Some((score, app))
        })
        .collect();
    out.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.name_lower.cmp(&b.1.name_lower))
    });
    out
}

fn launch_app(app: &AppEntry) {
    let cmdline = app.exec_cmdline.clone();
    let working_dir = app.working_dir.clone();
    let terminal = app.terminal;
    std::thread::spawn(move || {
        if terminal {
            let term = std::env::var("TERMINAL")
                .ok()
                .filter(|t| !t.trim().is_empty())
                .or_else(|| {
                    ["kitty", "alacritty", "foot", "wezterm", "ghostty"]
                        .into_iter()
                        .find(|b| bin_exists(b))
                        .map(str::to_string)
                });
            if let Some(term_bin) = term {
                let mut cmd = Command::new(term_bin);
                if cmd.get_program() == "foot" {
                    cmd.args(["sh", "-c", &cmdline]);
                } else {
                    cmd.args(["-e", "sh", "-c", &cmdline]);
                }
                if let Some(dir) = working_dir.as_ref().filter(|d| d.is_dir()) {
                    cmd.current_dir(dir);
                }
                let _ = cmd
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
                return;
            }
        }

        let needs_shell = cmdline.contains("&&")
            || cmdline.contains("||")
            || cmdline.contains('|')
            || cmdline.contains(';')
            || cmdline.contains('$');

        let mut cmd = if needs_shell {
            let mut c = Command::new("sh");
            c.args(["-c", &cmdline]);
            c
        } else {
            let tokens = split_cmdline_tokens(&cmdline);
            let Some(prog) = tokens.first() else {
                return;
            };
            let mut c = Command::new(prog);
            c.args(&tokens[1..]);
            c
        };

        if let Some(dir) = working_dir.as_ref().filter(|d| d.is_dir()) {
            cmd.current_dir(dir);
        }
        let _ = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    });
}

fn run_shell_command(cmd_str: &str) {
    let owned = cmd_str.to_string();
    std::thread::spawn(move || {
        let _ = Command::new("sh")
            .args(["-c", &owned])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    });
}

fn copy_to_clipboard(text_val: &str) {
    let owned = text_val.to_string();
    std::thread::spawn(move || {
        let _ = Command::new("wl-copy")
            .args(["--", &owned])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    });
}

fn resolve_binary_path(exec_path: &Path) -> Option<PathBuf> {
    if exec_path.is_absolute() && exec_path.exists() {
        return Some(exec_path.to_path_buf());
    }
    let name = exec_path.file_name()?.to_str()?;
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(name);
        if full.is_file() {
            return Some(full);
        }
    }
    None
}

fn warm_file_into_ram(path: &Path) {
    if let Ok(mut f) = File::open(path) {
        let mut buf = vec![0u8; 256 * 1024];
        while let Ok(n) = f.read(&mut buf) {
            if n == 0 {
                break;
            }
        }
    }
}

fn warm_dir_into_ram(dir: &Path, max_files: &mut usize) {
    if *max_files == 0 || !dir.exists() {
        return;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if *max_files == 0 {
                break;
            }
            let p = entry.path();
            if p.is_dir() {
                warm_dir_into_ram(&p, max_files);
            } else if p.is_file() {
                if let Ok(meta) = p.metadata() {
                    if meta.len() < 150 * 1024 * 1024 {
                        warm_file_into_ram(&p);
                        *max_files = max_files.saturating_sub(1);
                    }
                }
            }
        }
    }
}

pub fn preload_app_in_background(app: AppEntry) {
    std::thread::spawn(move || {
        let bin_lower = app.exec_lower.clone();
        if let Some(bin_path) = resolve_binary_path(&app.exec_path) {
            warm_file_into_ram(&bin_path);
            if let Ok(output) = Command::new("ldd").arg(&bin_path).output() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                for line in stdout.lines() {
                    if let Some((_, right)) = line.split_once("=>") {
                        if let Some(so_path_str) = right.split_whitespace().next() {
                            let so_path = Path::new(so_path_str);
                            if so_path.exists() {
                                warm_file_into_ram(so_path);
                            }
                        }
                    }
                }
            }
        }

        let lib_dir = PathBuf::from(format!("/usr/lib/{}", bin_lower));
        if lib_dir.exists() {
            let mut budget = 250;
            warm_dir_into_ram(&lib_dir, &mut budget);
        }

        let home = home_dir();
        if bin_lower.contains("firefox") {
            let mut budget = 300;
            warm_dir_into_ram(&home.join(".mozilla/firefox"), &mut budget);
        } else if bin_lower.contains("zen") {
            let mut budget = 300;
            warm_dir_into_ram(&home.join(".zen"), &mut budget);
        } else if bin_lower.contains("librewolf") {
            let mut budget = 300;
            warm_dir_into_ram(&home.join(".librewolf"), &mut budget);
        } else if bin_lower == "thunar" {
            let _ = Command::new("thunar")
                .arg("--daemon")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        } else if bin_lower == "nautilus" {
            let _ = Command::new("nautilus")
                .arg("--gapplication-service")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
    });
}

#[derive(Clone, Debug, PartialEq)]
enum MathTok {
    Num(f64),
    Ident(String),
    Op(char),
    LParen,
    RParen,
    Bang,
}

pub fn eval_quick_math(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    let explicit = trimmed.starts_with('=');
    let expr_str = trimmed.strip_prefix('=').unwrap_or(trimmed).trim();
    if expr_str.is_empty() || expr_str.starts_with('/') {
        return None;
    }

    let cleaned = expr_str
        .replace('×', "*")
        .replace('÷', "/")
        .replace('−', "-")
        .replace('π', "pi ")
        .replace('τ', "tau ")
        .replace('√', "sqrt ");

    let chars: Vec<char> = cleaned.chars().collect();
    let mut toks: Vec<MathTok> = Vec::new();
    let mut i = 0usize;
    let mut has_op_or_fn = explicit;

    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '0' && i + 2 < chars.len() && (chars[i + 1] == 'x' || chars[i + 1] == 'X') {
            i += 2;
            let start = i;
            while i < chars.len() && chars[i].is_ascii_hexdigit() {
                i += 1;
            }
            if i == start {
                return None;
            }
            let hex_s: String = chars[start..i].iter().collect();
            let v = u64::from_str_radix(&hex_s, 16).ok()? as f64;
            has_op_or_fn = true;
            toks.push(MathTok::Num(v));
            continue;
        }
        if c == '0' && i + 2 < chars.len() && (chars[i + 1] == 'b' || chars[i + 1] == 'B') {
            i += 2;
            let start = i;
            while i < chars.len() && (chars[i] == '0' || chars[i] == '1') {
                i += 1;
            }
            if i == start {
                return None;
            }
            let bin_s: String = chars[start..i].iter().collect();
            let v = u64::from_str_radix(&bin_s, 2).ok()? as f64;
            has_op_or_fn = true;
            toks.push(MathTok::Num(v));
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit())
        {
            let start = i;
            let mut dot = false;
            while i < chars.len() {
                if chars[i].is_ascii_digit() {
                    i += 1;
                } else if chars[i] == '.' && !dot {
                    dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                let mut j = i + 1;
                if j < chars.len() && (chars[j] == '+' || chars[j] == '-') {
                    j += 1;
                }
                if j < chars.len() && chars[j].is_ascii_digit() {
                    i = j;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            let num_s: String = chars[start..i].iter().collect();
            toks.push(MathTok::Num(num_s.parse::<f64>().ok()?));
            continue;
        }
        if c.is_ascii_alphabetic() {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let id: String = chars[start..i].iter().collect::<String>().to_lowercase();
            has_op_or_fn = true;
            toks.push(MathTok::Ident(id));
            continue;
        }
        match c {
            '+' | '-' | '*' | '/' | '%' | '^' => {
                has_op_or_fn = true;
                toks.push(MathTok::Op(c));
            }
            '(' => {
                has_op_or_fn = true;
                toks.push(MathTok::LParen);
            }
            ')' => toks.push(MathTok::RParen),
            '!' => {
                has_op_or_fn = true;
                toks.push(MathTok::Bang);
            }
            _ => return None,
        }
        i += 1;
    }

    if !has_op_or_fn || toks.is_empty() {
        return None;
    }

    let mut full: Vec<MathTok> = Vec::with_capacity(toks.len() + 4);
    let is_fn = |s: &str| {
        matches!(
            s,
            "sqrt"
                | "cbrt"
                | "sin"
                | "cos"
                | "tan"
                | "asin"
                | "acos"
                | "atan"
                | "ln"
                | "log"
                | "log2"
                | "abs"
                | "round"
                | "floor"
                | "ceil"
        )
    };
    for tok in toks {
        if let Some(prev) = full.last() {
            let ins = match (prev, &tok) {
                (MathTok::Num(_), MathTok::Ident(_) | MathTok::LParen) => true,
                (
                    MathTok::RParen | MathTok::Bang,
                    MathTok::Num(_) | MathTok::Ident(_) | MathTok::LParen,
                ) => true,
                (MathTok::Ident(id), MathTok::LParen) => !is_fn(id),
                _ => false,
            };
            if ins {
                full.push(MathTok::Op('*'));
            }
        }
        full.push(tok);
    }

    fn p_add(t: &[MathTok], p: &mut usize) -> Option<f64> {
        let mut v = p_mul(t, p)?;
        while let Some(MathTok::Op(op @ ('+' | '-'))) = t.get(*p) {
            let o = *op;
            *p += 1;
            let r = p_mul(t, p)?;
            v = if o == '+' { v + r } else { v - r };
        }
        Some(v)
    }
    fn p_mul(t: &[MathTok], p: &mut usize) -> Option<f64> {
        let mut v = p_un(t, p)?;
        while let Some(MathTok::Op(op @ ('*' | '/' | '%'))) = t.get(*p) {
            let o = *op;
            *p += 1;
            let r = p_un(t, p)?;
            if (o == '/' || o == '%') && r == 0.0 {
                return None;
            }
            v = match o {
                '*' => v * r,
                '/' => v / r,
                _ => v % r,
            };
        }
        Some(v)
    }
    fn p_un(t: &[MathTok], p: &mut usize) -> Option<f64> {
        match t.get(*p) {
            Some(MathTok::Op('-')) => {
                *p += 1;
                Some(-p_un(t, p)?)
            }
            Some(MathTok::Op('+')) => {
                *p += 1;
                p_un(t, p)
            }
            _ => p_pow(t, p),
        }
    }
    fn p_pow(t: &[MathTok], p: &mut usize) -> Option<f64> {
        let lhs = p_post(t, p)?;
        if matches!(t.get(*p), Some(MathTok::Op('^'))) {
            *p += 1;
            let rhs = p_un(t, p)?;
            Some(lhs.powf(rhs))
        } else {
            Some(lhs)
        }
    }
    fn p_post(t: &[MathTok], p: &mut usize) -> Option<f64> {
        let mut v = p_prim(t, p)?;
        while matches!(t.get(*p), Some(MathTok::Bang)) {
            *p += 1;
            if v < 0.0 || v > 170.0 || (v - v.round()).abs() > 1e-9 {
                return None;
            }
            let n = v.round() as u64;
            let mut acc = 1.0f64;
            for k in 2..=n {
                acc *= k as f64;
            }
            v = acc;
        }
        Some(v)
    }
    fn p_prim(t: &[MathTok], p: &mut usize) -> Option<f64> {
        match t.get(*p)?.clone() {
            MathTok::Num(n) => {
                *p += 1;
                Some(n)
            }
            MathTok::LParen => {
                *p += 1;
                let v = p_add(t, p)?;
                if !matches!(t.get(*p), Some(MathTok::RParen)) {
                    return None;
                }
                *p += 1;
                Some(v)
            }
            MathTok::Ident(name) => {
                *p += 1;
                if matches!(t.get(*p), Some(MathTok::LParen)) {
                    *p += 1;
                    let arg = p_add(t, p)?;
                    if !matches!(t.get(*p), Some(MathTok::RParen)) {
                        return None;
                    }
                    *p += 1;
                    Some(match name.as_str() {
                        "sqrt" => arg.sqrt(),
                        "cbrt" => arg.cbrt(),
                        "sin" => arg.sin(),
                        "cos" => arg.cos(),
                        "tan" => arg.tan(),
                        "asin" => arg.asin(),
                        "acos" => arg.acos(),
                        "atan" => arg.atan(),
                        "ln" => arg.ln(),
                        "log" => arg.log10(),
                        "log2" => arg.log2(),
                        "abs" => arg.abs(),
                        "round" => arg.round(),
                        "floor" => arg.floor(),
                        "ceil" => arg.ceil(),
                        _ => return None,
                    })
                } else if name == "sqrt" {
                    let arg = p_pow(t, p)?;
                    Some(arg.sqrt())
                } else {
                    match name.as_str() {
                        "pi" => Some(std::f64::consts::PI),
                        "e" => Some(std::f64::consts::E),
                        "tau" => Some(std::f64::consts::TAU),
                        _ => None,
                    }
                }
            }
            _ => None,
        }
    }

    let mut pos = 0usize;
    let val = p_add(&full, &mut pos)?;
    if pos != full.len() || !val.is_finite() {
        return None;
    }
    let clean = if val.abs() < 1e-13 { 0.0 } else { val };
    let formatted = if (clean - clean.round()).abs() < 1e-10 && clean.abs() < 1e15 {
        format!("{}", clean.round() as i64)
    } else if clean.abs() >= 1e12 || (clean != 0.0 && clean.abs() < 1e-6) {
        format!("{:.6e}", clean)
    } else {
        let s = format!("{:.8}", clean);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    Some((expr_str.to_string(), formatted))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_app(name: &str, exec: &str, desc: &str) -> AppEntry {
        AppEntry {
            desktop_id: format!("{}.desktop", exec),
            name: name.to_string(),
            name_lower: name.to_lowercase(),
            desc: desc.to_string(),
            desc_lower: desc.to_lowercase(),
            icon: String::new(),
            exec_name: exec.to_string(),
            exec_lower: exec.to_lowercase(),
            exec_path: PathBuf::from(exec),
            exec_cmdline: exec.to_string(),
            working_dir: None,
            terminal: false,
        }
    }

    #[test]
    fn desktop_entry_parser_filters_hidden_and_strips_field_codes() {
        let valid = "\
[Desktop Entry]
Type=Application
Name=Tor Browser
Comment=Anonymous Web Browser
Exec=/opt/tor/start-tor-browser %u --class Tor
Terminal=false
NoDisplay=false

[Desktop Action new-window]
Name=New Window
Exec=/opt/tor/start-tor-browser --new-window
";
        let app = parse_desktop_entry(valid, "tor-browser.desktop").expect("valid entry");
        assert_eq!(app.name, "Tor Browser");
        assert_eq!(app.exec_name, "start-tor-browser");
        assert_eq!(app.exec_cmdline, "/opt/tor/start-tor-browser --class Tor");
        assert!(app.desc_lower.contains("anonymous web browser"));

        let hidden = "[Desktop Entry]\nType=Application\nName=Secret\nExec=secret\nNoDisplay=true\n";
        assert!(parse_desktop_entry(hidden, "secret.desktop").is_none());

        let link = "[Desktop Entry]\nType=Link\nName=Docs\nURL=https://example.com\n";
        assert!(parse_desktop_entry(link, "docs.desktop").is_none());
    }

    #[test]
    fn tiered_ranking_and_pin_persistence() {
        let apps = vec![
            mk_app("System Monitor", "gnome-system-monitor", "View resources"),
            mk_app("Text Editor", "gnome-text-editor", "Edit text"),
            mk_app("Tor Browser", "torbrowser", "Privacy web browser"),
        ];
        let mut pinned = HashSet::new();
        let ranked = rank_apps(&apps, "tor", &pinned);
        assert_eq!(ranked[0].1.name, "Tor Browser");
        assert!(ranked[0].0 > ranked[1].0);

        // Pinning boosts System Monitor ahead of unpinned equal-tier matches
        pinned.insert("System Monitor".to_string());
        let empty_ranked = rank_apps(&apps, "", &pinned);
        assert_eq!(empty_ranked[0].1.name, "System Monitor");

        let path = std::env::temp_dir().join(format!(
            "lily_iced_launcher_test_{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        let storage = ModuleStorage::at_path(path.clone(), false);
        let cfg = LauncherConfig {
            pinned_apps: pinned.clone(),
            preloaded_apps: HashSet::from(["Tor Browser".to_string()]),
        };
        storage.save_immediate(&cfg);
        let reloaded: LauncherConfig = storage.load().expect("reload launcher.json");
        assert_eq!(reloaded, cfg);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn quick_math_evaluates_expressions_and_rejects_bad_input() {
        assert_eq!(eval_quick_math("= 2 + 3 * 4"), Some(("2 + 3 * 4".into(), "14".into())));
        assert_eq!(eval_quick_math("= (2)(3) + 5!"), Some(("(2)(3) + 5!".into(), "126".into())));
        assert_eq!(eval_quick_math("= 0xff + 0b101"), Some(("0xff + 0b101".into(), "260".into())));
        assert_eq!(eval_quick_math("= 2 × √16 − 1"), Some(("2 × √16 − 1".into(), "7".into())));
        assert_eq!(eval_quick_math("= round(pi * 100) / 100"), Some(("round(pi * 100) / 100".into(), "3.14".into())));
        assert!(eval_quick_math("= 1 / 0").is_none());
        assert!(eval_quick_math("/usr/bin/ls").is_none());
        assert!(eval_quick_math("firefox").is_none());
    }

    #[test]
    fn omnibar_prefix_routing_handles_tab_clip_music_and_app() {
        let reg = SearchRegistry::new();
        reg.register(
            SearchProvider::new(
                "tabs",
                "Dashboard Tabs",
                ["tab"],
                |q| {
                    vec![SearchResult::new(format!("Tab {}", q), "timers").score(80)]
                },
                |_| {},
            )
            .global(true),
        );
        reg.register(
            SearchProvider::new(
                "clipboard",
                "Clipboard",
                ["c", "clip"],
                |q| vec![SearchResult::new(format!("Clip {}", q), "1").score(800)],
                |_| {},
            )
            .global(false),
        );
        reg.register(
            SearchProvider::new(
                "music",
                "Music",
                ["m", "m:"],
                |q| vec![SearchResult::new(format!("Track {}", q), "t1").score(75)],
                |_| {},
            )
            .global(false),
        );

        let b_tab = reg.query("tab ");
        assert!(b_tab.prefix_triggered);
        assert_eq!(b_tab.results[0].provider_id, "tabs");

        let b_clip1 = reg.query("c hello");
        assert!(b_clip1.prefix_triggered);
        assert_eq!(b_clip1.results[0].provider_id, "clipboard");

        let b_clip2 = reg.query("clip hello");
        assert!(b_clip2.prefix_triggered);
        assert_eq!(b_clip2.results[0].provider_id, "clipboard");

        let b_music1 = reg.query("m lofi");
        assert!(b_music1.prefix_triggered);
        assert_eq!(b_music1.results[0].provider_id, "music");

        let b_music2 = reg.query("m:lofi");
        assert!(b_music2.prefix_triggered);
        assert_eq!(b_music2.results[0].provider_id, "music");
    }

    fn mk_test_tab(apps: Vec<AppEntry>) -> LauncherTab {
        let path = std::env::temp_dir().join(format!(
            "lily_iced_launcher_nav_test_{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        LauncherTab {
            storage: ModuleStorage::at_path(path, false),
            config: LauncherConfig::default(),
            apps,
            icons: HashMap::new(),
            icon_queue: VecDeque::new(),
            decoding_icons: false,
            query: String::new(),
            search_matches: Vec::new(),
            prefix_triggered: false,
            selected_index: 0,
            scroll_y: 0.0,
            viewport_height: 420.0,
            math_copied_hint: false,
            math_hint_gen: 0,
            action_menu_app: None,
            status_note: None,
        }
    }

    fn mk_test_tokens() -> StyleTokens {
        crate::style::tokens::resolve_tokens_from_config(&crate::core::config::AppConfig::default())
    }

    #[test]
    fn keyboard_navigation_clamps_and_query_change_resets_selection() {
        use crate::core::events::EventBus;

        let apps = vec![
            mk_app("Alpha", "alpha", "First app"),
            mk_app("Beta", "beta", "Second app"),
            mk_app("Gamma", "gamma", "Third app"),
        ];
        let mut tab = mk_test_tab(apps);
        let reg = SearchRegistry::new();
        let tokens = mk_test_tokens();
        let mut bus = EventBus::new();
        let mut ctx = ModuleContext {
            events: &mut bus,
            tokens: &tokens,
            search: &reg,
            monitor: crate::core::module::MonitorInfo::default(),
            drawer_open: true,
            shaders_enabled: false,
            shader_fps: 60,
        };

        assert_eq!(search_input_id(), WidgetId::new(LAUNCHER_INPUT_ID));
        assert_eq!(tab.visible_items().len(), 3);
        assert_eq!(tab.selected_index, 0);

        let _ = tab.move_selection(-1);
        assert_eq!(tab.selected_index, 0);

        let _ = tab.move_selection(1);
        assert_eq!(tab.selected_index, 1);

        let _ = tab.move_selection(10);
        assert_eq!(tab.selected_index, 2);

        let _ = TabModule::update(&mut tab, LauncherMsg::QueryChanged("beta".into()), &mut ctx);
        assert_eq!(tab.selected_index, 0);
        let items = tab.visible_items();
        assert_eq!(items.len(), 1);
        assert!(matches!(&items[0], LauncherItem::App(a) if a.name == "Beta"));

        let _ = TabModule::update(
            &mut tab,
            LauncherMsg::QueryChanged("nonexistent_xyz".into()),
            &mut ctx,
        );
        assert_eq!(tab.selected_index, 0);
        assert!(matches!(
            tab.visible_items().first(),
            Some(LauncherItem::ShellCommand(cmd)) if cmd == "nonexistent_xyz"
        ));

        let mut empty_tab = mk_test_tab(Vec::new());
        let _ = empty_tab.move_selection(1);
        assert_eq!(empty_tab.selected_index, 0);
    }

    #[test]
    fn reopen_and_close_events_reset_stale_query_and_selection() {
        use crate::core::events::EventBus;

        let apps = vec![
            mk_app("Alpha", "alpha", "First app"),
            mk_app("Beta", "beta", "Second app"),
        ];
        let mut tab = mk_test_tab(apps);
        let reg = SearchRegistry::new();
        let tokens = mk_test_tokens();
        let mut bus = EventBus::new();
        let mut ctx = ModuleContext {
            events: &mut bus,
            tokens: &tokens,
            search: &reg,
            monitor: crate::core::module::MonitorInfo::default(),
            drawer_open: true,
            shaders_enabled: false,
            shader_fps: 60,
        };

        let _ = TabModule::update(&mut tab, LauncherMsg::QueryChanged("alpha".into()), &mut ctx);
        tab.selected_index = 1;
        tab.action_menu_app = Some(mk_app("Alpha", "alpha", "First app"));
        assert_eq!(tab.query, "alpha");

        let _ = TabModule::on_event(
            &mut tab,
            &BusEvent::Core(CoreEvent::DrawerToggled(false)),
            &mut ctx,
        );
        assert!(tab.query.is_empty());
        assert_eq!(tab.selected_index, 0);
        assert!(tab.action_menu_app.is_none());

        let _ = TabModule::update(&mut tab, LauncherMsg::QueryChanged("beta".into()), &mut ctx);
        tab.selected_index = 1;
        let _ = TabModule::on_show(&mut tab, &mut ctx);
        assert!(tab.query.is_empty());
        assert_eq!(tab.selected_index, 0);

        let _ = TabModule::update(&mut tab, LauncherMsg::QueryChanged("beta".into()), &mut ctx);
        let _ = TabModule::on_event(
            &mut tab,
            &BusEvent::Core(CoreEvent::DrawerToggled(true)),
            &mut ctx,
        );
        assert!(tab.query.is_empty());
        assert_eq!(tab.selected_index, 0);
    }

    #[test]
    fn submit_executes_selected_result_and_closes_drawer() {
        use crate::core::events::EventBus;

        let reg = SearchRegistry::new();
        let executed = Arc::new(Mutex::new(Vec::<String>::new()));
        let executed_cb = Arc::clone(&executed);
        reg.register(
            SearchProvider::new(
                "clipboard",
                "Clipboard",
                ["c"],
                |_| {
                    vec![
                        SearchResult::new("First Clip", "clip-1").score(900),
                        SearchResult::new("Second Clip", "clip-2").score(800),
                    ]
                },
                move |action_id| {
                    executed_cb.lock().unwrap().push(action_id.to_string());
                },
            )
            .global(false),
        );

        let mut tab = mk_test_tab(Vec::new());
        let tokens = mk_test_tokens();
        let mut bus = EventBus::new();
        {
            let mut ctx = ModuleContext {
                events: &mut bus,
                tokens: &tokens,
                search: &reg,
                monitor: crate::core::module::MonitorInfo::default(),
                drawer_open: true,
                shaders_enabled: false,
                shader_fps: 60,
            };
            let _ = TabModule::update(
                &mut tab,
                LauncherMsg::QueryChanged("c item".into()),
                &mut ctx,
            );
            assert_eq!(tab.visible_items().len(), 2);

            let _ = TabModule::on_event(
                &mut tab,
                &BusEvent::Custom {
                    topic: "run:nav".to_string(),
                    payload: "down".to_string(),
                },
                &mut ctx,
            );
            assert_eq!(tab.selected_index, 1);

            let _ = TabModule::on_event(
                &mut tab,
                &BusEvent::Custom {
                    topic: "run:submit".to_string(),
                    payload: String::new(),
                },
                &mut ctx,
            );
        }

        assert_eq!(*executed.lock().unwrap(), vec!["clip-2".to_string()]);
        assert!(tab.query.is_empty());
        assert_eq!(tab.selected_index, 0);
        let drained = bus.drain();
        assert!(drained
            .iter()
            .any(|e| matches!(e, BusEvent::Core(CoreEvent::DrawerToggled(false)))));
    }
}
