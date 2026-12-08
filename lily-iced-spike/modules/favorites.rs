// @dash-id: favs
// @dash-title: Favorites
// @dash-icon: 󰓎
// @dash-lifecycle: visible_only
// Dashpendencies: notify = "6.1"

//! Frequently-used files & folders tab (`VisibleOnly`).
//!
//! Runs a `notify = "6.1"` filesystem watcher strictly while visible & open (`0 Hz`
//! when hidden or drawer closed), scores file access in RAM, batch-flushes
//! `ignore.json` on a 60-second interval (and on `shutdown()`), and launches files
//! or containing folders via `xdg-open`.

use iced::alignment;
use iced::futures::SinkExt;
use iced::widget::{
    column, container, mouse_area, row, stack, text, Space,
};
use iced::{stream, Alignment, Element, Length, Subscription, Task};
use notify::{EventKind, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::core::events::{BusEvent, CoreEvent};
use crate::core::module::{
    DynTabModule, ModuleContext, ModuleKind, ModuleLifecycle, TabMeta, TabModule,
};
use crate::core::storage::ModuleStorage;
use crate::core::{home_dir, lily_config_dir, xdg_data_dir};
use crate::style::widgets::{
    destructive_btn, fav_item_btn, line_del_btn, plan_fmt_btn, popover_card, primary_btn,
    score_badge, search_bar, section_header, subnote, themed_scrollable,
};
use crate::style::StyleTokens;

pub const FAVORITES_INPUT_ID: &str = "favorites-search-input";
pub const BATCH_FLUSH_INTERVAL: Duration = Duration::from_secs(60);
const WATCHED_FOLDERS: &[&str] = &["Documents", "Downloads", "Videos", "Music", "Pictures"];

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct FavoritesConfig {
    pub ignored_paths: HashSet<String>,
    pub pinned_paths: HashSet<String>,
    pub saved_scores: HashMap<String, u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FavoriteEntry {
    pub path: PathBuf,
    pub path_str: String,
    pub file_name: String,
    pub score: u32,
    pub pinned: bool,
}

pub struct FavoritesStore {
    storage: ModuleStorage,
    scores: HashMap<PathBuf, u32>,
    ignored: HashSet<String>,
    pinned: HashSet<String>,
    dirty: bool,
    last_flush: Instant,
    flush_interval: Duration,
}

impl FavoritesStore {
    pub fn new() -> Self {
        let storage = ModuleStorage::at_path(lily_config_dir().join("ignore.json"), false);
        Self::with_storage(storage, true)
    }

    pub fn with_storage(storage: ModuleStorage, seed_fs: bool) -> Self {
        let cfg: FavoritesConfig = storage.load().unwrap_or_default();
        let mut store = Self {
            storage,
            scores: HashMap::new(),
            ignored: cfg.ignored_paths,
            pinned: cfg.pinned_paths,
            dirty: false,
            last_flush: Instant::now(),
            flush_interval: BATCH_FLUSH_INTERVAL,
        };
        for (path_str, score) in cfg.saved_scores {
            let path = PathBuf::from(path_str);
            if path.is_file() {
                store.scores.insert(path, score);
            }
        }
        if seed_fs {
            store.seed_from_environment();
        }
        store
    }

    pub fn set_flush_interval(&mut self, interval: Duration) {
        self.flush_interval = interval;
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn ignored_paths(&self) -> Vec<String> {
        let mut list: Vec<String> = self.ignored.iter().cloned().collect();
        list.sort();
        list
    }

    pub fn is_ignored(&self, path_str: &str) -> bool {
        self.ignored.contains(path_str)
    }

    pub fn is_pinned(&self, path_str: &str) -> bool {
        self.pinned.contains(path_str)
    }

    pub fn record_event(&mut self, path: PathBuf, weight: u32) -> bool {
        if weight == 0 {
            return false;
        }
        if path
            .components()
            .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
        {
            return false;
        }
        if path.is_file() && path.extension().is_some() {
            *self.scores.entry(path).or_insert(0) += weight;
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn toggle_pin(&mut self, path_str: String) -> bool {
        let now_pinned = if self.pinned.remove(&path_str) {
            false
        } else {
            self.pinned.insert(path_str);
            true
        };
        self.dirty = true;
        now_pinned
    }

    pub fn ignore_path(&mut self, path_str: String) {
        self.pinned.remove(&path_str);
        self.ignored.insert(path_str);
        self.dirty = true;
    }

    pub fn unignore_path(&mut self, path_str: &str) -> bool {
        if self.ignored.remove(path_str) {
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn to_config(&self) -> FavoritesConfig {
        let saved_scores = self
            .scores
            .iter()
            .map(|(k, &v)| (k.to_string_lossy().to_string(), v))
            .collect();
        FavoritesConfig {
            ignored_paths: self.ignored.clone(),
            pinned_paths: self.pinned.clone(),
            saved_scores,
        }
    }

    pub fn flush_if_due(&mut self, now: Instant) -> bool {
        if !self.dirty || now.duration_since(self.last_flush) < self.flush_interval {
            return false;
        }
        self.storage.save_immediate(&self.to_config());
        self.dirty = false;
        self.last_flush = now;
        true
    }

    pub fn flush(&mut self) {
        if self.dirty {
            self.storage.save_immediate(&self.to_config());
            self.dirty = false;
            self.last_flush = Instant::now();
        }
        self.storage.flush();
    }

    pub fn grouped_entries(&self, query: &str) -> BTreeMap<String, Vec<FavoriteEntry>> {
        let q = query.trim().to_lowercase();
        let mut groups: BTreeMap<String, Vec<FavoriteEntry>> = BTreeMap::new();

        for (path, &score) in &self.scores {
            let path_str = path.to_string_lossy().to_string();
            if self.ignored.contains(&path_str) || !path.is_file() {
                continue;
            }
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if !q.is_empty() && !file_name.to_lowercase().contains(&q) {
                continue;
            }
            let pinned = self.pinned.contains(&path_str);
            let ext = path
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy().to_uppercase()))
                .unwrap_or_else(|| "OTHER".to_string());

            groups.entry(ext).or_default().push(FavoriteEntry {
                path: path.clone(),
                path_str,
                file_name,
                score,
                pinned,
            });
        }

        for files in groups.values_mut() {
            files.sort_by(|a, b| {
                b.pinned
                    .cmp(&a.pinned)
                    .then_with(|| b.score.cmp(&a.score))
                    .then_with(|| a.file_name.cmp(&b.file_name))
            });
            files.truncate(10);
        }

        groups
    }

    fn seed_from_environment(&mut self) {
        // Seed from XDG recently-used.xbel without lowering existing scores
        let xbel = xdg_data_dir().join("recently-used.xbel");
        if let Ok(raw) = fs::read_to_string(&xbel) {
            for path in parse_recently_used_xbel(&raw) {
                if !self.scores.contains_key(&path) {
                    self.record_event(path, 2);
                }
            }
        }

        // Seed common home directories (up to 25 files each)
        let home = home_dir();
        for folder in WATCHED_FOLDERS {
            let dir = home.join(folder);
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten().take(25) {
                    let path = entry.path();
                    if path.is_file() && !self.scores.contains_key(&path) {
                        self.record_event(path, 1);
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub enum FavoritesMsg {
    QueryChanged(String),
    FsEvent(PathBuf),
    FlushTick,
    OpenFile(PathBuf),
    OpenContainingFolder(PathBuf),
    OpenActionMenu(FavoriteEntry),
    CloseActionMenu,
    TogglePin(String),
    IgnorePath(String),
    UnignorePath(String),
    OpenIgnoredModal,
    CloseIgnoredModal,
}

pub struct FavoritesTab {
    store: FavoritesStore,
    query: String,
    is_visible: bool,
    action_menu: Option<FavoriteEntry>,
    show_ignored_modal: bool,
}

impl FavoritesTab {
    pub fn new() -> Self {
        Self {
            store: FavoritesStore::new(),
            query: String::new(),
            is_visible: false,
            action_menu: None,
            show_ignored_modal: false,
        }
    }
}

impl Default for FavoritesTab {
    fn default() -> Self {
        Self::new()
    }
}

impl TabModule for FavoritesTab {
    type Message = FavoritesMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "favs",
            title: "Favorites",
            icon: "󰓎",
            lifecycle: ModuleLifecycle::VisibleOnly,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: false,
        }
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        Some(FAVORITES_INPUT_ID)
    }

    fn on_show(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.is_visible = true;
        Task::none()
    }

    fn on_hide(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.is_visible = false;
        self.action_menu = None;
        self.show_ignored_modal = false;
        Task::none()
    }

    fn on_event(
        &mut self,
        event: &BusEvent,
        _ctx: &mut ModuleContext<'_>,
    ) -> Task<Self::Message> {
        match event {
            BusEvent::Core(CoreEvent::DrawerToggled(false)) => {
                self.action_menu = None;
                self.show_ignored_modal = false;
            }
            BusEvent::Custom { topic, .. } if topic == "popovers:close" => {
                self.action_menu = None;
                self.show_ignored_modal = false;
            }
            _ => {}
        }
        Task::none()
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        match msg {
            FavoritesMsg::QueryChanged(q) => {
                self.query = q;
                Task::none()
            }
            FavoritesMsg::FsEvent(path) => {
                self.store.record_event(path, 1);
                Task::none()
            }
            FavoritesMsg::FlushTick => {
                self.store.flush_if_due(Instant::now());
                Task::none()
            }
            FavoritesMsg::OpenFile(path) => {
                self.action_menu = None;
                xdg_open(&path);
                self.store.record_event(path, 2);
                ctx.play_sound("button_click");
                Task::none()
            }
            FavoritesMsg::OpenContainingFolder(path) => {
                self.action_menu = None;
                if let Some(parent) = path.parent() {
                    xdg_open(parent);
                    ctx.play_sound("button_click");
                }
                Task::none()
            }
            FavoritesMsg::OpenActionMenu(entry) => {
                self.show_ignored_modal = false;
                self.action_menu = Some(entry);
                ctx.play_sound("button_click");
                Task::none()
            }
            FavoritesMsg::CloseActionMenu => {
                self.action_menu = None;
                Task::none()
            }
            FavoritesMsg::TogglePin(path_str) => {
                self.action_menu = None;
                self.store.toggle_pin(path_str);
                ctx.play_sound("button_click");
                Task::none()
            }
            FavoritesMsg::IgnorePath(path_str) => {
                self.action_menu = None;
                self.store.ignore_path(path_str);
                ctx.play_sound("button_click");
                Task::none()
            }
            FavoritesMsg::UnignorePath(path_str) => {
                self.store.unignore_path(&path_str);
                ctx.play_sound("button_click");
                Task::none()
            }
            FavoritesMsg::OpenIgnoredModal => {
                self.action_menu = None;
                self.show_ignored_modal = true;
                ctx.play_sound("button_click");
                Task::none()
            }
            FavoritesMsg::CloseIgnoredModal => {
                self.show_ignored_modal = false;
                Task::none()
            }
        }
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let ignored_count = self.store.ignored_paths().len();

        let search_input = container(search_bar(
            tokens,
            "Filter favorites...",
            &self.query,
            Some(FAVORITES_INPUT_ID),
            FavoritesMsg::QueryChanged,
            None,
        ))
        .width(Length::Fill);

        let top_bar: Element<'a, FavoritesMsg> = if ignored_count > 0 {
            row![
                search_input,
                plan_fmt_btn(
                    tokens,
                    text(format!("Ignored ({})", ignored_count)).size(tokens.fs(11.0)),
                    self.show_ignored_modal,
                    FavoritesMsg::OpenIgnoredModal,
                ),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into()
        } else {
            search_input.into()
        };

        let grouped = self.store.grouped_entries(&self.query);
        let mut list = column![].spacing(6).width(Length::Fill);

        if grouped.is_empty() {
            let empty_msg = if self.query.trim().is_empty() {
                "No favorite files recorded yet."
            } else {
                "No matching favorite files."
            };
            list = list.push(subnote(tokens, empty_msg));
        } else {
            for (ext, entries) in grouped {
                list = list.push(section_header(tokens, &ext));
                for entry in entries {
                    list = list.push(self.view_file_row(tokens, entry));
                }
            }
        }

        let base = column![
            top_bar,
            themed_scrollable(tokens, list)
                .height(Length::Fill)
                .width(Length::Fill),
        ]
        .spacing(8)
        .width(Length::Fill)
        .height(Length::Fill);

        if self.show_ignored_modal {
            let dismiss_layer = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                .on_press(FavoritesMsg::CloseIgnoredModal);
            let modal = self.view_ignored_overlay(tokens);
            stack![base, dismiss_layer, modal]
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else if let Some(ref entry) = self.action_menu {
            let dismiss_layer = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                .on_press(FavoritesMsg::CloseActionMenu);
            let menu = self.view_action_overlay(tokens, entry);
            stack![base, dismiss_layer, menu]
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else {
            base.into()
        }
    }

    fn subscription(&self, drawer_open: bool) -> Subscription<Self::Message> {
        if !drawer_open || !self.is_visible {
            return Subscription::none();
        }
        let mut subs = vec![Subscription::run(favorites_watch_stream)];
        if self.store.is_dirty() {
            subs.push(iced::time::every(BATCH_FLUSH_INTERVAL).map(|_| FavoritesMsg::FlushTick));
        }
        Subscription::batch(subs)
    }

    fn shutdown(&mut self) {
        self.store.flush();
    }
}

impl FavoritesTab {
    fn view_file_row<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        entry: FavoriteEntry,
    ) -> Element<'a, FavoritesMsg> {
        let badge = if entry.pinned {
            format!("PIN {}", entry.score)
        } else {
            entry.score.to_string()
        };

        let main_btn = fav_item_btn(
            tokens,
            row![
                text(entry.file_name.clone())
                    .size(tokens.fs(12.0))
                    .color(tokens.fg_main())
                    .width(Length::Fill),
                score_badge(tokens, badge),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            entry.pinned,
            FavoritesMsg::OpenFile(entry.path.clone()),
        )
        .width(Length::Fill);

        mouse_area(main_btn)
            .on_right_press(FavoritesMsg::OpenActionMenu(entry))
            .into()
    }

    fn view_action_overlay<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        entry: &'a FavoriteEntry,
    ) -> Element<'a, FavoritesMsg> {
        let is_pinned = self.store.is_pinned(&entry.path_str);
        let card = popover_card(
            tokens,
            column![
                row![
                    text(&entry.file_name)
                        .size(tokens.fs(12.0))
                        .color(tokens.accent2(1.0))
                        .width(Length::Fill),
                    line_del_btn(tokens, "×", FavoritesMsg::CloseActionMenu),
                ]
                .align_y(Alignment::Center),
                subnote(tokens, &entry.path_str),
                primary_btn(
                    tokens,
                    "Open File (xdg-open)",
                    FavoritesMsg::OpenFile(entry.path.clone()),
                )
                .width(Length::Fill),
                fav_item_btn(
                    tokens,
                    text("Open Containing Folder").size(tokens.fs(12.0)),
                    false,
                    FavoritesMsg::OpenContainingFolder(entry.path.clone()),
                )
                .width(Length::Fill),
                fav_item_btn(
                    tokens,
                    text(if is_pinned { "Unpin" } else { "Pin to Top" }).size(tokens.fs(12.0)),
                    is_pinned,
                    FavoritesMsg::TogglePin(entry.path_str.clone()),
                )
                .width(Length::Fill),
                destructive_btn(
                    tokens,
                    "Hide from Favorites",
                    FavoritesMsg::IgnorePath(entry.path_str.clone()),
                )
                .width(Length::Fill),
            ]
            .spacing(6),
            246.0,
        );

        container(mouse_area(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .align_y(alignment::Vertical::Center)
            .into()
    }

    fn view_ignored_overlay<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, FavoritesMsg> {
        let ignored = self.store.ignored_paths();
        let mut body = column![].spacing(6).width(Length::Fill);
        if ignored.is_empty() {
            body = body.push(subnote(tokens, "No ignored paths."));
        } else {
            for p in ignored {
                let name = Path::new(&p)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| p.clone());
                body = body.push(
                    row![
                        column![
                            text(name).size(tokens.fs(12.0)).color(tokens.fg_main()),
                            subnote(tokens, p.clone()),
                        ]
                        .spacing(1)
                        .width(Length::Fill),
                        plan_fmt_btn(
                            tokens,
                            text("Unignore").size(tokens.fs(11.0)),
                            false,
                            FavoritesMsg::UnignorePath(p),
                        ),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                );
            }
        }

        let card = popover_card(
            tokens,
            column![
                row![
                    text("IGNORED PATHS")
                        .size(tokens.fs(11.0))
                        .color(tokens.accent2(1.0))
                        .width(Length::Fill),
                    line_del_btn(tokens, "×", FavoritesMsg::CloseIgnoredModal),
                ]
                .align_y(Alignment::Center),
                themed_scrollable(tokens, body)
                    .height(Length::Fixed(220.0))
                    .width(Length::Fill),
            ]
            .spacing(8),
            280.0,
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
    Box::new(FavoritesTab::new())
}

enum WatchSignal {
    Event(PathBuf),
    Stop,
}

struct StopOnDrop(mpsc::Sender<WatchSignal>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(WatchSignal::Stop);
    }
}

fn favorites_watch_stream() -> impl iced::futures::Stream<Item = FavoritesMsg> {
    stream::channel(
        32,
        |mut output: iced::futures::channel::mpsc::Sender<FavoritesMsg>| async move {
            let (sig_tx, sig_rx) = mpsc::channel::<WatchSignal>();
            let _stop_guard = StopOnDrop(sig_tx.clone());
            let (async_tx, mut async_rx) =
                iced::futures::channel::mpsc::channel::<PathBuf>(64);

            std::thread::spawn(move || {
                let ev_tx = sig_tx.clone();
                let mut watcher =
                    notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                        if let Ok(event) = res {
                            if matches!(
                                event.kind,
                                EventKind::Access(_)
                                    | EventKind::Modify(_)
                                    | EventKind::Create(_)
                            ) {
                                for path in event.paths {
                                    let _ = ev_tx.send(WatchSignal::Event(path));
                                }
                            }
                        }
                    })
                    .ok();

                if let Some(ref mut w) = watcher {
                    let home = home_dir();
                    for folder in WATCHED_FOLDERS {
                        let dir = home.join(folder);
                        if dir.is_dir() {
                            let _ = w.watch(&dir, RecursiveMode::NonRecursive);
                        }
                    }
                }

                let mut async_tx = async_tx;
                while let Ok(sig) = sig_rx.recv() {
                    match sig {
                        WatchSignal::Stop => break,
                        WatchSignal::Event(path) => {
                            let _ = async_tx.try_send(path);
                        }
                    }
                }
                drop(watcher);
            });

            use iced::futures::StreamExt;
            while let Some(path) = async_rx.next().await {
                if output.send(FavoritesMsg::FsEvent(path)).await.is_err() {
                    break;
                }
            }
        },
    )
}

fn xdg_open(path: &Path) {
    let owned = path.to_path_buf();
    std::thread::spawn(move || {
        let _ = Command::new("xdg-open")
            .arg(&owned)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    });
}

pub fn parse_recently_used_xbel(xml: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(idx) = rest.find("href=\"file://") {
        let after = &rest[idx + "href=\"file://".len()..];
        let Some(end) = after.find('"') else {
            break;
        };
        let encoded = &after[..end];
        let decoded = percent_decode(encoded);
        if !decoded.is_empty() {
            out.push(PathBuf::from(decoded));
        }
        rest = &after[end + 1..];
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_workspace(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "lily_iced_favs_{}_{}_{}",
            label,
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ram_scoring_filters_hidden_and_orders_pins_above_score() {
        let dir = temp_workspace("scoring");
        let a_rs = dir.join("alpha.rs");
        let b_rs = dir.join("beta.rs");
        let dot_rs = dir.join(".hidden.rs");
        let no_ext = dir.join("README");
        fs::write(&a_rs, "fn a() {}").unwrap();
        fs::write(&b_rs, "fn b() {}").unwrap();
        fs::write(&dot_rs, "fn h() {}").unwrap();
        fs::write(&no_ext, "readme").unwrap();

        let cfg_path = dir.join("ignore.json");
        let mut store = FavoritesStore::with_storage(
            ModuleStorage::at_path(cfg_path, false),
            false,
        );

        assert!(!store.record_event(dot_rs, 5));
        assert!(!store.record_event(no_ext, 5));
        assert!(store.record_event(a_rs.clone(), 3));
        assert!(store.record_event(b_rs.clone(), 10));

        // Beta ranks #1 by score until alpha is pinned
        let g1 = store.grouped_entries("");
        let rs1 = &g1[".RS"];
        assert_eq!(rs1[0].file_name, "beta.rs");
        assert_eq!(rs1[1].file_name, "alpha.rs");

        store.toggle_pin(a_rs.to_string_lossy().to_string());
        let g2 = store.grouped_entries("");
        let rs2 = &g2[".RS"];
        assert_eq!(rs2[0].file_name, "alpha.rs");
        assert!(rs2[0].pinned);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn batched_60s_flush_and_ignore_unignore_persist_ignore_json() {
        let dir = temp_workspace("batch");
        let f1 = dir.join("notes.md");
        let f2 = dir.join("report.md");
        fs::write(&f1, "# notes").unwrap();
        fs::write(&f2, "# report").unwrap();

        let cfg_path = dir.join("ignore.json");
        let mut store = FavoritesStore::with_storage(
            ModuleStorage::at_path(cfg_path.clone(), false),
            false,
        );
        let t0 = Instant::now();
        store.last_flush = t0;

        store.record_event(f1.clone(), 4);
        store.record_event(f2.clone(), 2);
        let f1_str = f1.to_string_lossy().to_string();
        store.ignore_path(f1_str.clone());

        // Ignored file is hidden immediately in RAM without hitting disk before 60s
        let grouped = store.grouped_entries("");
        assert_eq!(grouped[".MD"].len(), 1);
        assert_eq!(grouped[".MD"][0].file_name, "report.md");
        assert!(!store.flush_if_due(t0 + Duration::from_secs(30)));
        assert!(!cfg_path.exists());

        // At 60s, batch flushes ignore.json atomically
        assert!(store.flush_if_due(t0 + Duration::from_secs(60)));
        assert!(!store.is_dirty());
        assert!(cfg_path.exists());

        // Unignore + explicit shutdown flush()
        assert!(store.unignore_path(&f1_str));
        assert!(store.is_dirty());
        store.flush();
        assert!(!store.is_dirty());

        let reloaded = FavoritesStore::with_storage(
            ModuleStorage::at_path(cfg_path.clone(), false),
            false,
        );
        assert!(!reloaded.is_ignored(&f1_str));
        assert_eq!(reloaded.grouped_entries("")[".MD"].len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recently_used_xbel_decodes_file_uris() {
        let xml = r#"
            <xbel>
              <bookmark href="file:///home/user/My%20Doc.pdf"/>
              <bookmark href="https://example.com"/>
              <bookmark href="file:///tmp/test%25file.txt"/>
            </xbel>
        "#;
        let parsed = parse_recently_used_xbel(xml);
        assert_eq!(
            parsed,
            vec![
                PathBuf::from("/home/user/My Doc.pdf"),
                PathBuf::from("/tmp/test%file.txt"),
            ]
        );
    }
}
