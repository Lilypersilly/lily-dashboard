// @dash-id: clipboard
// @dash-title: Clipboard
// @dash-icon: 󰅌
// @dash-lifecycle: stateless
// @dash-hooks: search

//! Clipboard history with selectable `ModuleStorage` persistence modes
//! (`RamOnly` default, `SafeRam` tmpfs, `Debounced`, or `Immediate` SSD) and
//! configurable limits in `System -> Settings`. Uses `wl-paste --watch` when
//! active, persistent pins via `ModuleStorage`, and `SearchRegistry` (`c ` / `clip `).

use iced::alignment;
use iced::futures::SinkExt;
use iced::widget::{
    column, container, mouse_area, operation, row, stack, text, Id as WidgetId, Space,
};
use iced::{stream, Alignment, Element, Length, Subscription, Task};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::chrome::spawn_blocking_task;
use crate::core::config::{self, ClipboardConfig};
use crate::core::events::{BusEvent, CoreEvent};
use crate::core::icons;
use crate::core::module::{
    DynTabModule, ModuleContext, ModuleKind, ModuleLifecycle, SearchProvider, SearchRegistry,
    SearchResult, TabMeta, TabModule,
};
use crate::core::storage::{ModuleStorage, StorageMode};
use crate::core::{bin_exists, lily_config_dir};
use crate::style::frame::{rgba_image, CachedBgImage, ImageFit};
use crate::style::widgets::{
    destructive_btn, fav_item_active_indicator_style, fav_item_btn, fav_item_btn_gliding,
    icon_text, line_del_btn, popover_card, primary_btn, score_badge, search_bar, section_header,
    subnote, sys_card, themed_scrollable,
};
use crate::style::StyleTokens;
use crate::widgets::{
    confirm_pulse, gliding_hash, gliding_indicator, gliding_target, GLIDING_LIST_SELECTION_DURATION,
};

pub const CLIPBOARD_INPUT_ID: &str = "clipboard-search-input";
pub const CLIPBOARD_LIST_ID: &str = "clipboard-results-scroll";

pub fn results_list_id() -> WidgetId {
    WidgetId::new(CLIPBOARD_LIST_ID)
}

pub const MAX_TEXT_HISTORY: usize = 200;
pub const MAX_TEXT_BYTES: usize = 1024 * 1024; // 1 MB per text entry
pub const MAX_IMAGE_HISTORY: usize = 16;
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024; // 10 MB per PNG
pub const MAX_TOTAL_IMAGE_BYTES: usize = 48 * 1024 * 1024; // 48 MB total unpinned PNG cap

static STORE: OnceLock<Mutex<ClipboardStore>> = OnceLock::new();

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipPayload {
    Text(String),
    ImagePng(Vec<u8>),
}

impl From<String> for ClipPayload {
    fn from(s: String) -> Self {
        Self::Text(s)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipItem {
    pub id: u64,
    pub payload: ClipPayload,
    pub pinned: bool,
}

impl ClipItem {
    pub fn preview_text(&self) -> String {
        match &self.payload {
            ClipPayload::Text(s) => {
                let single = s.replace('\n', " ↵ ");
                let trimmed = single.trim();
                if trimmed.chars().count() > 140 {
                    let head: String = trimmed.chars().take(137).collect();
                    format!("{}...", head)
                } else {
                    trimmed.to_string()
                }
            }
            ClipPayload::ImagePng(bytes) => {
                let size = format_byte_size(bytes.len());
                if let Some((w, h)) = parse_png_dimensions(bytes) {
                    format!("󰋩 PNG Image · {}×{} · {}", w, h, size)
                } else {
                    format!("󰋩 PNG Image · {}", size)
                }
            }
        }
    }

    pub fn matches_query(&self, query_lower: &str) -> bool {
        if query_lower.is_empty() {
            return true;
        }
        match &self.payload {
            ClipPayload::Text(s) => s.to_lowercase().contains(query_lower),
            ClipPayload::ImagePng(bytes) => {
                let dims = parse_png_dimensions(bytes)
                    .map(|(w, h)| format!("{}x{}", w, h))
                    .unwrap_or_default();
                "image png screenshot".contains(query_lower) || dims.contains(query_lower)
            }
        }
    }

    fn same_payload(&self, other: &ClipPayload) -> bool {
        match (&self.payload, other) {
            (ClipPayload::Text(a), ClipPayload::Text(b)) => a == b,
            (ClipPayload::ImagePng(a), ClipPayload::ImagePng(b)) => a == b,
            _ => false,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(tag = "kind", content = "data")]
enum SavedPin {
    Text(String),
    ImagePngB64(String),
}

#[derive(Serialize, Deserialize, Default, Debug, PartialEq, Eq)]
struct SavedPinsFile {
    #[serde(default)]
    pins: Vec<SavedPin>,
}

#[derive(Serialize, Deserialize, Default, Debug, PartialEq, Eq)]
struct SavedHistoryFile {
    #[serde(default)]
    entries: Vec<SavedPin>,
}

pub struct ClipboardStore {
    next_id: u64,
    items: VecDeque<ClipItem>,
    storage: ModuleStorage,
    history_storage: ModuleStorage,
    config: ClipboardConfig,
}

impl ClipboardStore {
    pub fn new() -> Self {
        config::register_clipboard_config_hook(on_clipboard_config_changed);
        let cfg = config::get().clipboard.clamped();
        let pins_storage = ModuleStorage::at_path(
            lily_config_dir().join("clipboard_pins.json"),
            true,
        )
        .mode(cfg.pins_storage_mode);
        let history_storage =
            ModuleStorage::with_mode("clipboard_history", cfg.history_storage_mode, true);
        Self::with_storages_and_config(pins_storage, history_storage, cfg)
    }

    pub fn with_storage(storage: ModuleStorage) -> Self {
        let hist_ssd = storage.path().with_extension("history.json");
        let hist_ram = storage.path().with_extension("history.ram.json");
        let history_storage = ModuleStorage::at_path(hist_ssd, false)
            .with_safe_ram_path(hist_ram)
            .mode(StorageMode::RamOnly);
        let cfg = ClipboardConfig {
            pins_storage_mode: storage.current_mode(),
            ..ClipboardConfig::default()
        };
        Self::with_storages_and_config(storage, history_storage, cfg)
    }

    pub fn with_storages_and_config(
        storage: ModuleStorage,
        history_storage: ModuleStorage,
        cfg: ClipboardConfig,
    ) -> Self {
        let cfg = cfg.clamped();
        storage.set_mode(cfg.pins_storage_mode);
        history_storage.set_mode(cfg.history_storage_mode);
        let max_text_bytes = cfg.max_text_bytes();
        let max_image_bytes = cfg.max_image_bytes();
        let mut st = Self {
            next_id: 1,
            items: VecDeque::new(),
            storage,
            history_storage,
            config: cfg,
        };
        for payload in load_saved_pins_from(&st.storage, max_text_bytes, max_image_bytes) {
            let id = st.next_id;
            st.next_id = st.next_id.wrapping_add(1);
            st.items.push_back(ClipItem {
                id,
                payload,
                pinned: true,
            });
        }
        if st.history_storage.current_mode() != StorageMode::RamOnly {
            for payload in
                load_saved_history_from(&st.history_storage, max_text_bytes, max_image_bytes)
            {
                if st.items.iter().any(|it| it.same_payload(&payload)) {
                    continue;
                }
                let id = st.next_id;
                st.next_id = st.next_id.wrapping_add(1);
                st.items.push_back(ClipItem {
                    id,
                    payload,
                    pinned: false,
                });
            }
            st.enforce_limits();
        }
        st
    }

    pub fn config(&self) -> &ClipboardConfig {
        &self.config
    }

    pub fn items(&self) -> &VecDeque<ClipItem> {
        &self.items
    }

    pub fn apply_config(&mut self, new_cfg: ClipboardConfig) -> bool {
        let clamped = new_cfg.clamped();
        if clamped == self.config {
            return false;
        }
        let prev_hist_mode = self.config.history_storage_mode;
        let prev_pins_mode = self.config.pins_storage_mode;
        self.config = clamped;

        let evicted = self.enforce_limits();

        if self.config.history_storage_mode != prev_hist_mode {
            if self.config.history_storage_mode == StorageMode::RamOnly {
                self.history_storage.set_mode(StorageMode::RamOnly);
                self.history_storage.clear_safe_ram();
            } else {
                let hist = self.build_history_file();
                self.history_storage
                    .switch_mode(self.config.history_storage_mode, &hist);
            }
        } else if evicted {
            self.save_history();
        }

        if self.config.pins_storage_mode != prev_pins_mode {
            if self.config.pins_storage_mode == StorageMode::RamOnly {
                self.storage.set_mode(StorageMode::RamOnly);
                self.storage.clear_safe_ram();
            } else {
                let pins = self.build_pins_file();
                self.storage
                    .switch_mode(self.config.pins_storage_mode, &pins);
            }
        }

        true
    }

    fn enforce_limits(&mut self) -> bool {
        let before_len = self.items.len();
        let max_text = self.config.max_text_history;
        let max_img = self.config.max_image_history;
        let max_img_bytes = self.config.max_total_image_bytes();
        let mut unpinned_text = 0usize;
        let mut unpinned_img = 0usize;
        let mut unpinned_img_bytes = 0usize;

        self.items.retain(|it| {
            if it.pinned {
                return true;
            }
            match &it.payload {
                ClipPayload::Text(_) => {
                    unpinned_text += 1;
                    unpinned_text <= max_text
                }
                ClipPayload::ImagePng(bytes) => {
                    if max_img == 0 {
                        return false;
                    }
                    unpinned_img += 1;
                    unpinned_img_bytes = unpinned_img_bytes.saturating_add(bytes.len());
                    unpinned_img <= max_img && unpinned_img_bytes <= max_img_bytes
                }
            }
        });

        self.items.len() < before_len
    }

    pub fn push_payload(&mut self, payload: ClipPayload) -> (bool, bool) {
        let max_text_bytes = self.config.max_text_bytes();
        let max_image_bytes = self.config.max_image_bytes();
        match &payload {
            ClipPayload::Text(t) if t.trim().is_empty() || t.len() > max_text_bytes => {
                return (false, false);
            }
            ClipPayload::ImagePng(b)
                if b.is_empty()
                    || self.config.max_image_history == 0
                    || b.len() > max_image_bytes =>
            {
                return (false, false);
            }
            _ => {}
        }

        let mut was_pinned = false;
        if let Some(pos) = self.items.iter().position(|it| it.same_payload(&payload)) {
            if pos == 0 {
                return (false, false);
            }
            if let Some(existing) = self.items.remove(pos) {
                was_pinned = existing.pinned;
            }
        }

        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        self.items.push_front(ClipItem {
            id,
            payload,
            pinned: was_pinned,
        });

        let evicted = self.enforce_limits();
        if was_pinned {
            self.save_pins_debounced();
        } else {
            self.save_history();
        }
        (true, evicted)
    }

    pub fn toggle_pin(&mut self, id: u64) -> bool {
        let Some(item) = self.items.iter_mut().find(|it| it.id == id) else {
            return false;
        };
        item.pinned = !item.pinned;
        self.save_pins_debounced();
        self.save_history();
        true
    }

    pub fn delete_item(&mut self, id: u64) -> bool {
        let Some(pos) = self.items.iter().position(|it| it.id == id) else {
            return false;
        };
        let was_pinned = self.items.remove(pos).is_some_and(|it| it.pinned);
        if was_pinned {
            self.save_pins_debounced();
        } else {
            self.save_history();
        }
        true
    }

    pub fn clear_unpinned(&mut self) -> usize {
        let before = self.items.len();
        self.items.retain(|it| it.pinned);
        let removed = before.saturating_sub(self.items.len());
        if removed > 0 {
            self.save_history();
        }
        removed
    }

    pub fn stats(&self) -> (usize, usize, usize, usize) {
        let mut text_count = 0usize;
        let mut img_count = 0usize;
        let mut img_bytes = 0usize;
        let mut pinned_count = 0usize;
        for it in &self.items {
            if it.pinned {
                pinned_count += 1;
            }
            match &it.payload {
                ClipPayload::Text(_) => text_count += 1,
                ClipPayload::ImagePng(b) => {
                    img_count += 1;
                    img_bytes = img_bytes.saturating_add(b.len());
                }
            }
        }
        (text_count, img_count, img_bytes, pinned_count)
    }

    fn build_pins_file(&self) -> SavedPinsFile {
        let pins = self
            .items
            .iter()
            .filter(|it| it.pinned)
            .map(|it| match &it.payload {
                ClipPayload::Text(s) => SavedPin::Text(s.clone()),
                ClipPayload::ImagePng(b) => SavedPin::ImagePngB64(encode_base64(b)),
            })
            .collect();
        SavedPinsFile { pins }
    }

    fn build_history_file(&self) -> SavedHistoryFile {
        let entries = self
            .items
            .iter()
            .filter(|it| !it.pinned)
            .map(|it| match &it.payload {
                ClipPayload::Text(s) => SavedPin::Text(s.clone()),
                ClipPayload::ImagePng(b) => SavedPin::ImagePngB64(encode_base64(b)),
            })
            .collect();
        SavedHistoryFile { entries }
    }

    pub fn save_pins_debounced(&self) {
        if self.storage.current_mode() == StorageMode::RamOnly {
            return;
        }
        let file = self.build_pins_file();
        self.storage.save(&file);
    }

    pub fn save_history(&self) {
        if self.history_storage.current_mode() == StorageMode::RamOnly {
            return;
        }
        let file = self.build_history_file();
        self.history_storage.save(&file);
    }

    pub fn flush(&self) {
        self.storage.flush();
        self.history_storage.flush();
    }
}

fn decode_saved_entries(
    entries: Vec<SavedPin>,
    max_text_bytes: usize,
    max_image_bytes: usize,
) -> Vec<ClipPayload> {
    let mut out = Vec::new();
    for pin in entries {
        match pin {
            SavedPin::Text(s) if !s.trim().is_empty() && s.len() <= max_text_bytes => {
                out.push(ClipPayload::Text(s));
            }
            SavedPin::ImagePngB64(b64) => {
                if let Some(bytes) = decode_base64(&b64) {
                    if !bytes.is_empty() && bytes.len() <= max_image_bytes {
                        out.push(ClipPayload::ImagePng(bytes));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn load_saved_pins_from(
    storage: &ModuleStorage,
    max_text_bytes: usize,
    max_image_bytes: usize,
) -> Vec<ClipPayload> {
    let Some(parsed) = storage.load::<SavedPinsFile>() else {
        return Vec::new();
    };
    decode_saved_entries(parsed.pins, max_text_bytes, max_image_bytes)
}

fn load_saved_history_from(
    storage: &ModuleStorage,
    max_text_bytes: usize,
    max_image_bytes: usize,
) -> Vec<ClipPayload> {
    let Some(parsed) = storage.load::<SavedHistoryFile>() else {
        return Vec::new();
    };
    decode_saved_entries(parsed.entries, max_text_bytes, max_image_bytes)
}

fn on_clipboard_config_changed(cfg: &ClipboardConfig) {
    if let Some(lock) = STORE.get() {
        if let Ok(mut st) = lock.lock() {
            st.apply_config(cfg.clone());
        }
    }
}

fn shared_store() -> &'static Mutex<ClipboardStore> {
    STORE.get_or_init(|| Mutex::new(ClipboardStore::new()))
}

#[derive(Clone, Debug)]
pub enum ClipboardMsg {
    QueryChanged(String),
    QuerySubmitted,
    MoveSelection(isize),
    ScrollChanged(f32, f32),
    HistoryUpdated,
    CopyItem(u64),
    ResetCopiedBadge(u64),
    TogglePin(u64),
    DeleteItem(u64),
    OpenActionMenu(u64),
    CloseActionMenu,
    AskClearConfirm,
    CancelClearConfirm,
    ConfirmClearUnpinned,
    ThumbsDecoded(Vec<(u64, Option<Arc<CachedBgImage>>)>),
}

pub struct ClipboardTab {
    query: String,
    items: Vec<ClipItem>,
    thumbs: HashMap<u64, Option<Arc<CachedBgImage>>>,
    stats: (usize, usize, usize, usize),
    history_mode: StorageMode,
    wl_paste_available: bool,
    selected_index: usize,
    scroll_y: f32,
    viewport_height: f32,
    copied_id: Option<u64>,
    copied_gen: u64,
    action_menu_id: Option<u64>,
    confirm_clear: bool,
}

impl ClipboardTab {
    pub fn new() -> Self {
        let mut tab = Self {
            query: String::new(),
            items: Vec::new(),
            thumbs: HashMap::new(),
            stats: (0, 0, 0, 0),
            history_mode: StorageMode::RamOnly,
            wl_paste_available: bin_exists("wl-paste"),
            selected_index: 0,
            scroll_y: 0.0,
            viewport_height: 420.0,
            copied_id: None,
            copied_gen: 0,
            action_menu_id: None,
            confirm_clear: false,
        };
        tab.sync_from_store();
        tab
    }

    fn sync_from_store(&mut self) {
        if let Ok(st) = shared_store().lock() {
            self.items = st.items().iter().cloned().collect();
            self.stats = st.stats();
            self.history_mode = st.config().history_storage_mode;
        }
        let alive: HashSet<u64> = self.items.iter().map(|it| it.id).collect();
        self.thumbs.retain(|k, _| alive.contains(k));
    }

    fn decode_missing_thumbs_task(&self) -> Task<ClipboardMsg> {
        let pending: Vec<(u64, Vec<u8>)> = self
            .items
            .iter()
            .filter_map(|it| {
                if self.thumbs.contains_key(&it.id) {
                    return None;
                }
                match &it.payload {
                    ClipPayload::ImagePng(bytes) => Some((it.id, bytes.clone())),
                    ClipPayload::Text(_) => None,
                }
            })
            .collect();
        if pending.is_empty() {
            return Task::none();
        }
        spawn_blocking_task(move || {
            let decoded = pending
                .into_iter()
                .map(|(id, bytes)| (id, icons::decode_png_bytes_to_rgba(&bytes, 36, 36, true)))
                .collect();
            ClipboardMsg::ThumbsDecoded(decoded)
        })
    }

    fn filtered_items(&self) -> (Vec<&ClipItem>, Vec<&ClipItem>) {
        let q = self.query.trim().to_lowercase();
        let mut pinned = Vec::new();
        let mut recent = Vec::new();
        for item in &self.items {
            if !item.matches_query(&q) {
                continue;
            }
            if item.pinned {
                pinned.push(item);
            } else {
                recent.push(item);
            }
        }
        (pinned, recent)
    }

    pub fn visible_items(&self) -> Vec<&ClipItem> {
        let (mut pinned, recent) = self.filtered_items();
        pinned.extend(recent);
        pinned
    }

    fn clamp_selection(&mut self) {
        let len = self.visible_items().len();
        if len == 0 {
            self.selected_index = 0;
        } else if self.selected_index >= len {
            self.selected_index = len - 1;
        }
    }

    fn scroll_to_selected_task(&mut self, pinned_len: usize, total_len: usize) -> Task<ClipboardMsg> {
        if total_len == 0 || self.selected_index == 0 {
            self.scroll_y = 0.0;
            return operation::scroll_to(
                results_list_id(),
                operation::AbsoluteOffset {
                    x: None,
                    y: Some(0.0),
                },
            );
        }

        let target = self.selected_index.min(total_len - 1);
        let row_h = 48.0f32;
        let gap = 6.0f32;
        let hdr_h = 26.0f32;
        let mut y = 0.0f32;
        if pinned_len > 0 {
            y += hdr_h;
        }
        let target_top = if target < pinned_len {
            y + target as f32 * (row_h + gap)
        } else {
            let after_pinned = if pinned_len > 0 {
                y + pinned_len as f32 * (row_h + gap)
            } else {
                0.0
            };
            let recent_idx = target - pinned_len;
            after_pinned + hdr_h + recent_idx as f32 * (row_h + gap)
        };
        let target_bottom = target_top + row_h;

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

    pub fn move_selection(&mut self, delta: isize) -> Task<ClipboardMsg> {
        let (pinned, recent) = self.filtered_items();
        let pinned_len = pinned.len();
        let total_len = pinned_len + recent.len();
        if total_len == 0 {
            self.selected_index = 0;
            return Task::none();
        }
        let max_idx = total_len - 1;
        let cur = self.selected_index.min(max_idx) as isize;
        self.selected_index = (cur + delta).clamp(0, max_idx as isize) as usize;
        self.scroll_to_selected_task(pinned_len, total_len)
    }

    fn copy_selected(&mut self, ctx: &mut ModuleContext<'_>) -> Task<ClipboardMsg> {
        let selected_id = {
            let items = self.visible_items();
            if items.is_empty() {
                None
            } else {
                let idx = self.selected_index.min(items.len() - 1);
                Some(items[idx].id)
            }
        };
        let Some(id) = selected_id else {
            return Task::none();
        };
        self.action_menu_id = None;
        if let Some(item) = self.items.iter().find(|it| it.id == id) {
            copy_payload_to_clipboard(item.payload.clone());
            ctx.play_sound("button_click");
            self.copied_id = Some(id);
            self.copied_gen = self.copied_gen.wrapping_add(1).max(1);
            let gen = self.copied_gen;
            return Task::perform(
                async move {
                    std::thread::sleep(Duration::from_millis(1200));
                    gen
                },
                ClipboardMsg::ResetCopiedBadge,
            );
        }
        Task::none()
    }
}

impl Default for ClipboardTab {
    fn default() -> Self {
        Self::new()
    }
}

impl TabModule for ClipboardTab {
    type Message = ClipboardMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "clipboard",
            title: "Clipboard",
            icon: "󰅌",
            lifecycle: ModuleLifecycle::Stateless,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: false,
        }
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        Some(CLIPBOARD_INPUT_ID)
    }

    fn register_search(&self, registry: &SearchRegistry) {
        register_search(registry);
    }

    fn on_show(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.wl_paste_available = bin_exists("wl-paste");
        self.selected_index = 0;
        self.scroll_y = 0.0;
        if let Ok(mut st) = shared_store().lock() {
            st.apply_config(config::get().clipboard);
        }
        self.sync_from_store();
        self.clamp_selection();
        let thumb_task = self.decode_missing_thumbs_task();
        if !self.wl_paste_available {
            return thumb_task;
        }
        let snap_task = spawn_blocking_task(|| {
            snapshot_current_wayland_clipboard();
            ClipboardMsg::HistoryUpdated
        });
        Task::batch([thumb_task, snap_task])
    }

    fn on_event(
        &mut self,
        event: &BusEvent,
        ctx: &mut ModuleContext<'_>,
    ) -> Task<Self::Message> {
        match event {
            BusEvent::Core(CoreEvent::DrawerToggled(true)) => {
                self.selected_index = 0;
                self.scroll_y = 0.0;
            }
            BusEvent::Core(CoreEvent::DrawerToggled(false)) => {
                self.action_menu_id = None;
                self.confirm_clear = false;
            }
            BusEvent::Custom { topic, payload } if topic == "clipboard:nav" => {
                return match payload.as_str() {
                    "up" => self.move_selection(-1),
                    "down" => self.move_selection(1),
                    _ => Task::none(),
                };
            }
            BusEvent::Custom { topic, .. } if topic == "clipboard:submit" => {
                return self.copy_selected(ctx);
            }
            BusEvent::Custom { topic, .. } if topic == "popovers:close" => {
                self.action_menu_id = None;
                self.confirm_clear = false;
            }
            BusEvent::Custom { topic, .. } if topic == "clipboard:config_changed" => {
                if let Ok(mut st) = shared_store().lock() {
                    st.apply_config(config::get().clipboard);
                }
                self.sync_from_store();
                self.clamp_selection();
            }
            _ => {}
        }
        Task::none()
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        match msg {
            ClipboardMsg::QueryChanged(q) => {
                self.query = q;
                self.selected_index = 0;
                self.scroll_y = 0.0;
                self.confirm_clear = false;
                operation::scroll_to(
                    results_list_id(),
                    operation::AbsoluteOffset {
                        x: None,
                        y: Some(0.0),
                    },
                )
            }
            ClipboardMsg::QuerySubmitted => self.copy_selected(ctx),
            ClipboardMsg::MoveSelection(delta) => self.move_selection(delta),
            ClipboardMsg::ScrollChanged(y, h) => {
                self.scroll_y = y;
                if h > 1.0 {
                    self.viewport_height = h;
                }
                Task::none()
            }
            ClipboardMsg::HistoryUpdated => {
                self.sync_from_store();
                self.clamp_selection();
                self.decode_missing_thumbs_task()
            }
            ClipboardMsg::ThumbsDecoded(batch) => {
                for (id, img) in batch {
                    self.thumbs.insert(id, img);
                }
                Task::none()
            }
            ClipboardMsg::CopyItem(id) => {
                self.action_menu_id = None;
                if let Some(item) = self.items.iter().find(|it| it.id == id) {
                    copy_payload_to_clipboard(item.payload.clone());
                    ctx.play_sound("button_click");
                    self.copied_id = Some(id);
                    self.copied_gen = self.copied_gen.wrapping_add(1).max(1);
                    let gen = self.copied_gen;
                    return Task::perform(
                        async move {
                            std::thread::sleep(Duration::from_millis(1200));
                            gen
                        },
                        ClipboardMsg::ResetCopiedBadge,
                    );
                }
                Task::none()
            }
            ClipboardMsg::ResetCopiedBadge(gen) => {
                if self.copied_gen == gen {
                    self.copied_id = None;
                }
                Task::none()
            }
            ClipboardMsg::TogglePin(id) => {
                self.action_menu_id = None;
                if let Ok(mut st) = shared_store().lock() {
                    st.toggle_pin(id);
                }
                ctx.play_sound("button_click");
                self.sync_from_store();
                self.clamp_selection();
                Task::none()
            }
            ClipboardMsg::DeleteItem(id) => {
                self.action_menu_id = None;
                if let Ok(mut st) = shared_store().lock() {
                    st.delete_item(id);
                }
                ctx.play_sound("button_click");
                self.sync_from_store();
                self.clamp_selection();
                Task::none()
            }
            ClipboardMsg::OpenActionMenu(id) => {
                self.confirm_clear = false;
                self.action_menu_id = Some(id);
                ctx.play_sound("button_click");
                Task::none()
            }
            ClipboardMsg::CloseActionMenu => {
                self.action_menu_id = None;
                Task::none()
            }
            ClipboardMsg::AskClearConfirm => {
                self.action_menu_id = None;
                self.confirm_clear = true;
                ctx.play_sound("button_click");
                Task::none()
            }
            ClipboardMsg::CancelClearConfirm => {
                self.confirm_clear = false;
                Task::none()
            }
            ClipboardMsg::ConfirmClearUnpinned => {
                self.confirm_clear = false;
                if let Ok(mut st) = shared_store().lock() {
                    st.clear_unpinned();
                }
                ctx.play_sound("button_click");
                self.sync_from_store();
                self.clamp_selection();
                Task::none()
            }
        }
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let clear_btn: Element<'a, ClipboardMsg> = if self.confirm_clear {
            destructive_btn(tokens, "Sure?", ClipboardMsg::ConfirmClearUnpinned).into()
        } else {
            line_del_btn(tokens, "Clear", ClipboardMsg::AskClearConfirm).into()
        };

        let mode_badge = format!("CLIPBOARD ({})", self.history_mode.short_label().to_uppercase());
        let header_row = row![
            section_header(tokens, &mode_badge),
            Space::new().width(Length::Fill),
            clear_btn,
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let search_input = search_bar(
            tokens,
            "Search clipboard...",
            &self.query,
            Some(CLIPBOARD_INPUT_ID),
            ClipboardMsg::QueryChanged,
            Some(ClipboardMsg::QuerySubmitted),
        );

        let mut list = column![].spacing(6).width(Length::Fill);

        if !self.wl_paste_available {
            list = list.push(
                sys_card(
                    tokens,
                    column![
                        text("󰀦  Missing dependency: wl-clipboard (wl-paste)")
                            .size(tokens.fs(12.0))
                            .color(tokens.accent2(1.0)),
                        subnote(
                            tokens,
                            "Install wl-clipboard to watch live Wayland clipboard changes.",
                        ),
                    ]
                    .spacing(3),
                )
                .width(Length::Fill),
            );
        }

        let (pinned, recent) = self.filtered_items();
        let no_matches = pinned.is_empty() && recent.is_empty();
        let total_items = pinned.len() + recent.len();
        let active_idx = (total_items > 0).then(|| self.selected_index.min(total_items - 1));
        let active_key = active_idx.map(|i| gliding_hash(("clip_sel", i)));

        let mut sig_hasher = DefaultHasher::new();
        self.query.trim().hash(&mut sig_hasher);
        pinned.len().hash(&mut sig_hasher);
        for item in &pinned {
            item.id.hash(&mut sig_hasher);
        }
        recent.len().hash(&mut sig_hasher);
        for item in &recent {
            item.id.hash(&mut sig_hasher);
        }
        let list_sig = sig_hasher.finish();

        let mut item_idx = 0usize;
        if !pinned.is_empty() {
            list = list.push(section_header(tokens, "PINNED"));
            for item in pinned {
                let is_sel = active_idx == Some(item_idx);
                list = list.push(self.view_clip_row(tokens, item, is_sel));
                item_idx += 1;
            }
        }

        if !recent.is_empty() {
            list = list.push(section_header(tokens, "HISTORY"));
            for item in recent {
                let is_sel = active_idx == Some(item_idx);
                list = list.push(self.view_clip_row(tokens, item, is_sel));
                item_idx += 1;
            }
        }

        if no_matches {
            let empty_msg = if self.query.trim().is_empty() {
                match self.history_mode {
                    StorageMode::RamOnly => "Clipboard RAM history is empty.",
                    StorageMode::SafeRam => "Clipboard Safe RAM history is empty.",
                    StorageMode::Debounced | StorageMode::Immediate => "Clipboard history is empty.",
                }
            } else {
                "No matching clipboard entries."
            };
            list = list.push(subnote(tokens, empty_msg));
        }

        let (pill_style, edge_bar) = fav_item_active_indicator_style(tokens);
        let gliding_list = gliding_indicator(list, list_sig, active_key)
            .pill_style(pill_style)
            .maybe_edge_bar(edge_bar)
            .duration(GLIDING_LIST_SELECTION_DURATION);

        let base = column![
            header_row,
            search_input,
            themed_scrollable(tokens, gliding_list)
                .id(results_list_id())
                .on_scroll(|vp| ClipboardMsg::ScrollChanged(
                    vp.absolute_offset().y,
                    vp.bounds().height
                ))
                .height(Length::Fill)
                .width(Length::Fill),
        ]
        .spacing(8)
        .width(Length::Fill)
        .height(Length::Fill);

        if let Some(target_id) = self.action_menu_id {
            if let Some(target) = self.items.iter().find(|it| it.id == target_id) {
                let dismiss_layer =
                    mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                        .on_press(ClipboardMsg::CloseActionMenu);
                let menu = self.view_action_overlay(tokens, target);
                stack![base, dismiss_layer, menu]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            } else {
                base.into()
            }
        } else {
            base.into()
        }
    }

    fn subscription(&self, drawer_open: bool) -> Subscription<Self::Message> {
        if !drawer_open || !self.wl_paste_available {
            return Subscription::none();
        }
        Subscription::run(clipboard_watch_stream)
    }

    fn shutdown(&mut self) {
        if let Ok(st) = shared_store().lock() {
            st.flush();
        }
    }
}

impl ClipboardTab {
    fn view_clip_row<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        item: &'a ClipItem,
        is_selected: bool,
    ) -> Element<'a, ClipboardMsg> {
        let is_img = matches!(item.payload, ClipPayload::ImagePng(_));
        let base_badge = if self.copied_id == Some(item.id) {
            "Copied!"
        } else if item.pinned {
            "PIN"
        } else if is_img {
            "IMG"
        } else {
            "Copy"
        };
        let badge = if is_selected {
            format!("▸ {}", base_badge)
        } else {
            base_badge.to_string()
        };

        let preview = item.preview_text();
        let mut row_items = row![].spacing(8).align_y(Alignment::Center);

        if is_img {
            if let Some(Some(img)) = self.thumbs.get(&item.id) {
                row_items = row_items.push(rgba_image(
                    img.clone(),
                    36.0,
                    36.0,
                    (6.0 * tokens.rounding_scale).max(0.0),
                    ImageFit::Cover,
                ));
            } else {
                row_items = row_items.push(icon_text(tokens, "󰋩", 16.0).color(tokens.accent2(0.9)));
            }
        }

        row_items = row_items
            .push(
                text(preview)
                    .size(tokens.fs(12.0))
                    .color(if is_selected {
                        tokens.accent2(1.0)
                    } else {
                        tokens.fg_main()
                    })
                    .width(Length::Fill),
            )
            .push(score_badge(tokens, &badge));

        let main_btn = fav_item_btn_gliding(
            tokens,
            row_items,
            is_selected,
            ClipboardMsg::CopyItem(item.id),
        )
        .width(Length::Fill);

        let pulse_gen = if self.copied_id == Some(item.id) {
            self.copied_gen
        } else {
            0
        };
        let pulsed_btn = confirm_pulse(main_btn, pulse_gen, tokens.contrast_accent2())
            .key(item.id)
            .radius(tokens.button_radius);

        gliding_target(
            mouse_area(pulsed_btn).on_right_press(ClipboardMsg::OpenActionMenu(item.id)),
            is_selected,
        )
        .into()
    }

    fn view_action_overlay<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        item: &'a ClipItem,
    ) -> Element<'a, ClipboardMsg> {
        let card = popover_card(
            tokens,
            column![
                row![
                    text(if item.pinned {
                        "PINNED ENTRY"
                    } else {
                        "CLIPBOARD ENTRY"
                    })
                    .size(tokens.fs(11.0))
                    .color(tokens.accent2(1.0))
                    .width(Length::Fill),
                    line_del_btn(tokens, "×", ClipboardMsg::CloseActionMenu),
                ]
                .align_y(Alignment::Center),
                subnote(tokens, item.preview_text()),
                primary_btn(tokens, "Copy (wl-copy)", ClipboardMsg::CopyItem(item.id))
                    .width(Length::Fill),
                fav_item_btn(
                    tokens,
                    text(if item.pinned { "Unpin" } else { "Pin to Top" }).size(tokens.fs(12.0)),
                    item.pinned,
                    ClipboardMsg::TogglePin(item.id),
                )
                .width(Length::Fill),
                destructive_btn(tokens, "Delete Entry", ClipboardMsg::DeleteItem(item.id))
                    .width(Length::Fill),
            ]
            .spacing(6),
            236.0,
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
    Box::new(ClipboardTab::new())
}

pub fn register_search(registry: &SearchRegistry) {
    config::register_clipboard_config_hook(on_clipboard_config_changed);
    registry.register(
        SearchProvider::new(
            "clipboard",
            "Clipboard",
            ["c", "clip"],
            |query| {
                let st = shared_store();
                let Ok(guard) = st.try_lock() else {
                    return Vec::new();
                };
                search_clipboard_store(&guard, query)
            },
            |action_id| {
                let Ok(id) = action_id.parse::<u64>() else {
                    return;
                };
                let payload = shared_store()
                    .try_lock()
                    .ok()
                    .and_then(|st| st.items().iter().find(|it| it.id == id).map(|it| it.payload.clone()));
                if let Some(payload) = payload {
                    copy_payload_to_clipboard(payload);
                }
            },
        )
        .global(false),
    );
}

pub fn search_clipboard_store(store: &ClipboardStore, query: &str) -> Vec<SearchResult> {
    let query_lower = query.trim().to_lowercase();
    let mut results: Vec<SearchResult> = store
        .items()
        .iter()
        .filter(|item| item.matches_query(&query_lower))
        .map(|item| {
            let score = if let ClipPayload::Text(text) = &item.payload {
                if !query_lower.is_empty() && text.trim().eq_ignore_ascii_case(&query_lower) {
                    1000
                } else if item.pinned {
                    800
                } else {
                    600
                }
            } else if item.pinned {
                800
            } else {
                600
            };
            SearchResult::new(item.preview_text(), item.id.to_string())
                .subtitle(if item.pinned {
                    "Pinned clipboard item"
                } else {
                    "Clipboard history"
                })
                .icon(match &item.payload {
                    ClipPayload::Text(_) => "󰅌",
                    ClipPayload::ImagePng(_) => "󰋩",
                })
                .score(score)
        })
        .collect();

    results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
    results.truncate(8);
    results
}

struct KillOnDrop {
    children: Arc<Mutex<Vec<Child>>>,
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Ok(mut list) = self.children.lock() {
            for child in list.iter_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            list.clear();
        }
    }
}

fn clipboard_watch_stream() -> impl iced::futures::Stream<Item = ClipboardMsg> {
    stream::channel(
        32,
        |mut output: iced::futures::channel::mpsc::Sender<ClipboardMsg>| async move {
            let children = Arc::new(Mutex::new(Vec::new()));
            let _guard = KillOnDrop {
                children: children.clone(),
            };
            let (tx, mut rx) = iced::futures::channel::mpsc::channel::<()>(32);

            spawn_wl_paste_thread("text/plain;charset=utf-8", false, children.clone(), tx.clone());
            spawn_wl_paste_thread("image/png", true, children, tx);

            use iced::futures::StreamExt;
            while rx.next().await.is_some() {
                if output.send(ClipboardMsg::HistoryUpdated).await.is_err() {
                    break;
                }
            }
        },
    )
}

fn spawn_wl_paste_thread(
    mime_type: &'static str,
    is_image: bool,
    children: Arc<Mutex<Vec<Child>>>,
    mut notify_tx: iced::futures::channel::mpsc::Sender<()>,
) {
    std::thread::spawn(move || {
        let mut cmd = Command::new("wl-paste");
        if !is_image {
            cmd.arg("--no-newline");
        }
        cmd.args([
            "--type",
            mime_type,
            "--watch",
            "sh",
            "-c",
            "base64 -w 0 && printf '\\n'",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

        let Ok(mut child) = cmd.spawn() else {
            return;
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return;
        };

        if let Ok(mut guard) = children.lock() {
            guard.push(child);
        }

        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some(raw_bytes) = decode_base64(trimmed) else {
                continue;
            };
            if raw_bytes.is_empty() {
                continue;
            }
            let payload = if is_image {
                ClipPayload::ImagePng(raw_bytes)
            } else {
                match String::from_utf8(raw_bytes) {
                    Ok(s) => ClipPayload::Text(s),
                    Err(e) => ClipPayload::Text(String::from_utf8_lossy(e.as_bytes()).to_string()),
                }
            };
            let changed = shared_store()
                .lock()
                .map(|mut st| st.push_payload(payload).0)
                .unwrap_or(false);
            if changed {
                let _ = notify_tx.try_send(());
            }
        }
    });
}

fn snapshot_current_wayland_clipboard() {
    let Ok(types_out) = Command::new("wl-paste")
        .arg("--list-types")
        .stderr(Stdio::null())
        .output()
    else {
        return;
    };
    if !types_out.status.success() {
        return;
    }
    let types = String::from_utf8_lossy(&types_out.stdout);
    let payload = if types.lines().any(|l| l.trim() == "image/png") {
        let Ok(out) = Command::new("wl-paste")
            .args(["--type", "image/png"])
            .stderr(Stdio::null())
            .output()
        else {
            return;
        };
        if !out.status.success() || out.stdout.is_empty() {
            return;
        }
        ClipPayload::ImagePng(out.stdout)
    } else if types
        .lines()
        .any(|l| l.trim().starts_with("text/plain"))
    {
        let Ok(out) = Command::new("wl-paste")
            .args(["--no-newline", "--type", "text/plain;charset=utf-8"])
            .stderr(Stdio::null())
            .output()
        else {
            return;
        };
        if !out.status.success() || out.stdout.is_empty() {
            return;
        }
        let s = String::from_utf8(out.stdout)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).to_string());
        ClipPayload::Text(s)
    } else {
        return;
    };

    if let Ok(mut st) = shared_store().lock() {
        st.push_payload(payload);
    }
}

fn copy_payload_to_clipboard(payload: ClipPayload) {
    std::thread::spawn(move || {
        let mut cmd = Command::new("wl-copy");
        let bytes = match &payload {
            ClipPayload::Text(s) => s.as_bytes(),
            ClipPayload::ImagePng(b) => {
                cmd.args(["--type", "image/png"]);
                b.as_slice()
            }
        };
        if let Ok(mut child) = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(bytes);
            }
            let _ = child.wait();
        }
    });
}

pub fn parse_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || &bytes[0..8] != PNG_SIG || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((width, height))
}

fn format_byte_size(len: usize) -> String {
    if len >= 1024 * 1024 {
        format!("{:.1} MB", len as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", (len / 1024).max(1))
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(((input.len() + 2) / 3) * 4);
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i] as u32;
        let b1 = if i + 1 < input.len() {
            input[i + 1] as u32
        } else {
            0
        };
        let b2 = if i + 2 < input.len() {
            input[i + 2] as u32
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let bytes = input.trim().as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;

    for &b in bytes {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_pins_path(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "lily_iced_clip_{}_{}_{}.json",
            label,
            std::process::id(),
            n
        ))
    }

    fn fake_png(payload_len: usize, w: u32, h: u32, tag: u8) -> Vec<u8> {
        let mut buf = vec![tag; payload_len.max(24)];
        buf[0..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        buf[12..16].copy_from_slice(b"IHDR");
        buf[16..20].copy_from_slice(&w.to_be_bytes());
        buf[20..24].copy_from_slice(&h.to_be_bytes());
        buf
    }

    #[test]
    fn text_ram_bounds_dedupe_and_oversize_rejection() {
        let path = temp_pins_path("text_bounds");
        let _ = std::fs::remove_file(&path);
        let mut store = ClipboardStore::with_storage(ModuleStorage::at_path(path.clone(), false));

        // Oversized (> 1 MB) and whitespace-only rejected
        assert_eq!(
            store.push_payload(ClipPayload::Text("   \n ".into())),
            (false, false)
        );
        assert_eq!(
            store.push_payload(ClipPayload::Text("x".repeat(MAX_TEXT_BYTES + 1))),
            (false, false)
        );

        // Fill past 200 text items -> capped at 200 in RAM and nothing written to disk
        for i in 0..205 {
            store.push_payload(ClipPayload::Text(format!("entry-{}", i)));
        }
        assert_eq!(store.items().len(), MAX_TEXT_HISTORY);
        assert!(!path.exists(), "unpinned history must never touch disk");

        // Duplicate bumps to front without duplicating
        assert!(store.push_payload(ClipPayload::Text("entry-100".into())).0);
        assert_eq!(store.items().len(), MAX_TEXT_HISTORY);
        assert_eq!(
            store.items().front().unwrap().payload,
            ClipPayload::Text("entry-100".into())
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn image_ram_bounds_and_png_dimensions() {
        let path = temp_pins_path("img_bounds");
        let _ = std::fs::remove_file(&path);
        let mut store = ClipboardStore::with_storage(ModuleStorage::at_path(path.clone(), false));

        // Reject > 10 MB PNG
        assert_eq!(
            store.push_payload(ClipPayload::ImagePng(fake_png(
                MAX_IMAGE_BYTES + 1,
                1920,
                1080,
                1
            ))),
            (false, false)
        );

        // Total unpinned image bytes capped at 48 MB (6 * 9 MB = 54 MB -> 5 kept = 45 MB)
        for tag in 0..6u8 {
            store.push_payload(ClipPayload::ImagePng(fake_png(
                9 * 1024 * 1024,
                800,
                600,
                tag,
            )));
        }
        let (_, img_count, img_bytes, _) = store.stats();
        assert_eq!(img_count, 5);
        assert!(img_bytes <= MAX_TOTAL_IMAGE_BYTES);

        // Count cap at 16 small PNGs
        store.clear_unpinned();
        for tag in 0..20u8 {
            store.push_payload(ClipPayload::ImagePng(fake_png(1024, 320, 240, tag)));
        }
        assert_eq!(store.items().len(), MAX_IMAGE_HISTORY);
        assert_eq!(
            parse_png_dimensions(&fake_png(64, 1920, 1080, 9)),
            Some((1920, 1080))
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn pinned_items_persist_to_clipboard_pins_json_and_survive_eviction() {
        let path = temp_pins_path("pins_persist");
        let _ = std::fs::remove_file(&path);
        {
            let mut store = ClipboardStore::with_storage(
                ModuleStorage::at_path(path.clone(), false).with_debounce(10),
            );
            store.push_payload(ClipPayload::Text("keep-me".into()));
            let pin_id = store.items()[0].id;
            assert!(store.toggle_pin(pin_id));

            store.push_payload(ClipPayload::ImagePng(fake_png(128, 64, 32, 7)));
            let img_id = store.items()[0].id;
            assert!(store.toggle_pin(img_id));

            // Push unpinned items beyond cap; pins survive and remain excluded from eviction
            for i in 0..210 {
                store.push_payload(ClipPayload::Text(format!("temp-{}", i)));
            }
            assert_eq!(store.clear_unpinned(), MAX_TEXT_HISTORY);
            assert_eq!(store.items().len(), 2);

            store.flush();
        }

        assert!(path.exists());
        let reloaded = ClipboardStore::with_storage(ModuleStorage::at_path(path.clone(), false));
        assert_eq!(reloaded.items().len(), 2);
        assert!(reloaded.items().iter().all(|it| it.pinned));

        let hits = search_clipboard_store(&reloaded, "keep");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].score, 800);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn keyboard_selection_moves_clamps_and_resets_on_query_change() {
        let mut tab = ClipboardTab::new();
        tab.items = vec![
            ClipItem {
                id: 1,
                payload: ClipPayload::Text("alpha entry".into()),
                pinned: true,
            },
            ClipItem {
                id: 2,
                payload: ClipPayload::Text("beta entry".into()),
                pinned: false,
            },
            ClipItem {
                id: 3,
                payload: ClipPayload::Text("gamma entry".into()),
                pinned: false,
            },
        ];

        assert_eq!(tab.selected_index, 0);
        let _ = tab.move_selection(-1);
        assert_eq!(tab.selected_index, 0);

        let _ = tab.move_selection(1);
        assert_eq!(tab.selected_index, 1);

        let _ = tab.move_selection(10);
        assert_eq!(tab.selected_index, 2);

        let mut bus = crate::core::events::EventBus::new();
        let tokens = crate::style::tokens::resolve_tokens_from_config(
            &crate::core::config::AppConfig::default(),
        );
        let search = SearchRegistry::new();
        let mut ctx = ModuleContext {
            events: &mut bus,
            tokens: &tokens,
            search: &search,
            monitor: crate::core::module::MonitorInfo::default(),
            drawer_open: true,
            shaders_enabled: false,
            shader_fps: 60,
        };

        let _ = TabModule::on_event(
            &mut tab,
            &BusEvent::Custom {
                topic: "clipboard:nav".to_string(),
                payload: "up".to_string(),
            },
            &mut ctx,
        );
        assert_eq!(tab.selected_index, 1);

        let _ = TabModule::on_event(
            &mut tab,
            &BusEvent::Custom {
                topic: "clipboard:nav".to_string(),
                payload: "down".to_string(),
            },
            &mut ctx,
        );
        assert_eq!(tab.selected_index, 2);

        // QueryChanged resets selection back to 0.
        let _ = TabModule::update(&mut tab, ClipboardMsg::QueryChanged("alpha".to_string()), &mut ctx);
        assert_eq!(tab.selected_index, 0);
        assert_eq!(tab.visible_items().len(), 1);
    }

    #[test]
    fn history_safe_ram_and_ssd_modes_persist_and_recover() {
        let dir = std::env::temp_dir().join(format!("lily-clip-modes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let pins_ssd = dir.join("pins.json");
        let pins_ram = dir.join("pins.ram.json");
        let hist_ssd = dir.join("history.json");
        let hist_ram = dir.join("history.ram.json");

        let pins_st = ModuleStorage::at_path(pins_ssd.clone(), true)
            .with_safe_ram_path(pins_ram.clone());
        let hist_st = ModuleStorage::at_path(hist_ssd.clone(), true)
            .with_safe_ram_path(hist_ram.clone());

        let cfg = ClipboardConfig {
            history_storage_mode: StorageMode::SafeRam,
            pins_storage_mode: StorageMode::SafeRam,
            ..ClipboardConfig::default()
        };

        {
            let mut store = ClipboardStore::with_storages_and_config(pins_st.clone(), hist_st.clone(), cfg.clone());
            store.push_payload(ClipPayload::Text("session-a".into()));
            store.push_payload(ClipPayload::Text("session-b".into()));
            assert!(hist_ram.exists(), "SafeRam history must write to tmpfs path");
            assert!(!hist_ssd.exists(), "SafeRam history must not touch SSD");
        }

        // Simulate crash recovery via a fresh store instance.
        let mut recovered = ClipboardStore::with_storages_and_config(
            ModuleStorage::at_path(pins_ssd.clone(), true).with_safe_ram_path(pins_ram.clone()),
            ModuleStorage::at_path(hist_ssd.clone(), true).with_safe_ram_path(hist_ram.clone()),
            cfg,
        );
        assert_eq!(recovered.items().len(), 2);

        // Switching to Debounced SSD migrates history and clears stale SafeRam file.
        let ssd_cfg = ClipboardConfig {
            history_storage_mode: StorageMode::Debounced,
            pins_storage_mode: StorageMode::Debounced,
            ..ClipboardConfig::default()
        };
        assert!(recovered.apply_config(ssd_cfg));
        assert!(hist_ssd.exists(), "switching to Debounced should migrate history to SSD");
        assert!(!hist_ram.exists(), "switching away from SafeRam should clear stale tmpfs file");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dynamic_storage_limits_enforce_caps_and_evict_on_shrink() {
        let dir = std::env::temp_dir().join(format!("lily-clip-limits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let pins_st = ModuleStorage::at_path(dir.join("pins.json"), false)
            .with_safe_ram_path(dir.join("pins.ram.json"));
        let hist_st = ModuleStorage::at_path(dir.join("history.json"), false)
            .with_safe_ram_path(dir.join("history.ram.json"));

        let cfg = ClipboardConfig {
            history_storage_mode: StorageMode::RamOnly,
            pins_storage_mode: StorageMode::RamOnly,
            max_text_history: 50,
            max_text_kb: 64,
            max_image_history: 4,
            max_image_mb: 1,
            max_total_image_mb: 8,
        };
        let mut store = ClipboardStore::with_storages_and_config(pins_st, hist_st, cfg.clone());

        // Single text over 64 KB rejected
        assert_eq!(
            store.push_payload(ClipPayload::Text("x".repeat(64 * 1024 + 1))),
            (false, false)
        );
        for i in 0..25 {
            store.push_payload(ClipPayload::Text(format!("t-{}", i)));
        }
        assert_eq!(store.items().len(), 25);

        // Shrink text limit to 10 -> immediately evicts oldest 15 unpinned entries
        let shrunk = ClipboardConfig {
            max_text_history: 10,
            max_image_history: 0,
            ..cfg
        };
        assert!(store.apply_config(shrunk));
        assert_eq!(store.items().len(), 10);

        // With max_image_history == 0, images are rejected
        assert_eq!(
            store.push_payload(ClipPayload::ImagePng(fake_png(128, 16, 16, 3))),
            (false, false)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
