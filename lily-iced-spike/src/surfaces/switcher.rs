#![allow(dead_code)]

//! Native `Alt+Tab` Window Switcher / Overview (`lily-iced-switcher`).
//!
//! Renders a centered `Layer::Overlay` window with `KeyboardInteractivity::Exclusive`,
//! inheriting the active Style Package palette & shaders with `0 Hz` idle GPU/CPU
//! usage when hidden. Supports `hyprctl clients -j`, pure-Rust `.desktop` icon
//! caching, type-to-filter, `All WS` / `Current WS`, `Stay Open` / `Release Alt`,
//! `Tab` / `hjkl` / `1..9` / `Delete` navigation, and Hyprlua + classic dispatch.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use iced::keyboard::key::{Code, Named, Physical};
use iced::keyboard::{Key, Modifiers};
use iced::widget::{column, container, row, text};
use iced::window::Id;
use iced::{border, Alignment, Background, Border, Color, Element, Length, Task};
use iced_exwlshell::reexport::{
    Anchor, KeyboardInteractivity, Layer, LayerSize, NewLayerShellSettings, OutputOption,
};
use serde_json::Value;

use crate::chrome::spawn_blocking_task;
use crate::core::blur;
use crate::core::config::{self, SwitcherConfig};
use crate::core::icons;
use crate::core::layout::ResolvedRect;
use crate::core::sounds::{self, SoundEvent};
use crate::core::{bin_exists, home_dir, xdg_data_dir};
use crate::style::css::WidgetState;
use crate::style::frame::{
    load_bg_image_cached, make_cached_bg_image, rgba_image, CachedBgImage, ImageFit,
    PerSideBorders, StyledFrame,
};
use crate::style::widgets::{
    icon_text, line_del_btn, plan_fmt_btn, score_badge, search_bar, themed_scrollable,
};
use crate::style::StyleTokens;
use crate::surfaces::async_sleep;

pub const SWITCHER_NAMESPACE: &str = "lily-iced-switcher";
pub const SWITCHER_FILTER_ID: &str = "lily-switcher-filter";

const MAX_DECODED_ICONS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitcherAction {
    Next,
    Prev,
    Close,
}

impl SwitcherAction {
    pub fn from_cli(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "prev" | "previous" | "back" => Self::Prev,
            "close" | "hide" | "cancel" => Self::Close,
            _ => Self::Next,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDir {
    Next,
    Prev,
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitcherWindow {
    pub address: String,
    pub class: String,
    pub title: String,
    pub workspace_id: i64,
    pub workspace_name: String,
    pub monitor: i64,
    pub focus_history_id: i64,
    pub floating: bool,
    pub fullscreen: bool,
    pub pid: i64,
    pub is_active: bool,
}

pub fn layer_settings(width: u32, height: u32, blur_radius: f32) -> NewLayerShellSettings {
    NewLayerShellSettings {
        size: LayerSize::px(width, height),
        layer: Layer::Overlay,
        anchor: Anchor::empty(),
        exclusive_zone: Some(0),
        margin: None,
        keyboard_interactivity: KeyboardInteractivity::Exclusive,
        output_option: OutputOption::Active,
        events_transparent: false,
        namespace: Some(SWITCHER_NAMESPACE.to_string()),
        blur_option: blur::blur_option_for_rects_with_radius(
            &[ResolvedRect {
                x: 0,
                y: 0,
                w: width as i32,
                h: height as i32,
            }],
            blur_radius,
        ),
    }
}

pub fn parse_hypr_windows(clients_json: &[u8], active_json: Option<&[u8]>) -> Vec<SwitcherWindow> {
    let active_addr: Option<String> = active_json
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .and_then(|v| {
            v.get("address")
                .and_then(|a| a.as_str())
                .map(|s| s.to_string())
        })
        .filter(|s| !s.is_empty());

    let Ok(arr) = serde_json::from_slice::<Vec<Value>>(clients_json) else {
        return Vec::new();
    };

    let mut windows = Vec::new();
    for c in arr {
        let mapped = c.get("mapped").and_then(|v| v.as_bool()).unwrap_or(true);
        if !mapped {
            continue;
        }
        let address = c
            .get("address")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if address.is_empty() {
            continue;
        }

        let class = c
            .get("class")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                c.get("initialClass")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or("App")
            .to_string();

        let title = c
            .get("title")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                c.get("initialTitle")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or(&class)
            .to_string();

        let ws_obj = c.get("workspace");
        let workspace_id = ws_obj
            .and_then(|w| w.get("id"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let workspace_name = ws_obj
            .and_then(|w| w.get("name"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| workspace_id.to_string());

        let monitor = c.get("monitor").and_then(|v| v.as_i64()).unwrap_or(-1);
        let focus_history_id = c
            .get("focusHistoryID")
            .and_then(|v| v.as_i64())
            .unwrap_or(i64::MAX);
        let floating = c.get("floating").and_then(|v| v.as_bool()).unwrap_or(false);
        let fullscreen = match c.get("fullscreen") {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_i64().unwrap_or(0) > 0,
            _ => false,
        };
        let pid = c.get("pid").and_then(|v| v.as_i64()).unwrap_or(0);
        let is_active = match &active_addr {
            Some(addr) => addr == &address,
            None => focus_history_id == 0,
        };

        windows.push(SwitcherWindow {
            address,
            class,
            title,
            workspace_id,
            workspace_name,
            monitor,
            focus_history_id,
            floating,
            fullscreen,
            pid,
            is_active,
        });
    }

    windows.sort_by(|a, b| {
        b.is_active
            .cmp(&a.is_active)
            .then_with(|| a.focus_history_id.cmp(&b.focus_history_id))
            .then_with(|| a.workspace_id.cmp(&b.workspace_id))
            .then_with(|| a.class.to_lowercase().cmp(&b.class.to_lowercase()))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });

    windows
}

pub fn filter_windows(
    windows: &[SwitcherWindow],
    query: &str,
    all_workspaces: bool,
    active_workspace_id: Option<i64>,
) -> Vec<SwitcherWindow> {
    let q = query.trim().to_lowercase();
    windows
        .iter()
        .filter(|w| {
            if !all_workspaces {
                if let Some(ws_id) = active_workspace_id {
                    if w.workspace_id != ws_id {
                        return false;
                    }
                }
            }
            if q.is_empty() {
                return true;
            }
            w.title.to_lowercase().contains(&q)
                || w.class.to_lowercase().contains(&q)
                || w.workspace_name.to_lowercase().contains(&q)
        })
        .cloned()
        .collect()
}

pub fn step_grid_selection(selected: usize, len: usize, cols: usize, dir: NavDir) -> usize {
    if len == 0 {
        return 0;
    }
    let idx = selected.min(len - 1);
    let cols = cols.max(1);
    match dir {
        NavDir::Next | NavDir::Right => (idx + 1) % len,
        NavDir::Prev | NavDir::Left => (idx + len - 1) % len,
        NavDir::Down => {
            if idx + cols < len {
                idx + cols
            } else {
                let col = idx % cols;
                col.min(len - 1)
            }
        }
        NavDir::Up => {
            if idx >= cols {
                idx - cols
            } else {
                let col = idx % cols;
                let last_row_start = ((len - 1) / cols) * cols;
                let candidate = last_row_start + col;
                if candidate < len {
                    candidate
                } else if last_row_start >= cols {
                    last_row_start - cols + col
                } else {
                    len - 1
                }
            }
        }
    }
}

pub fn initial_selection_index(len: usize, forward: bool) -> usize {
    if len == 0 {
        0
    } else if forward {
        if len >= 2 {
            1
        } else {
            0
        }
    } else {
        len - 1
    }
}

fn fetch_hypr_windows() -> (Vec<SwitcherWindow>, Option<i64>) {
    let clients = Command::new("hyprctl")
        .args(["clients", "-j"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout)
        .unwrap_or_default();

    let active = Command::new("hyprctl")
        .args(["activewindow", "-j"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout);

    let active_ws_id = Command::new("hyprctl")
        .args(["activeworkspace", "-j"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
        .and_then(|v| v.get("id").and_then(|id| id.as_i64()));

    let windows = parse_hypr_windows(&clients, active.as_deref());
    let inferred_ws = active_ws_id.or_else(|| {
        windows
            .iter()
            .find(|w| w.is_active)
            .map(|w| w.workspace_id)
    });
    (windows, inferred_ws)
}

// ==========================================
// DESKTOP ICON INDEX & BOUNDED RAM CACHE
// ==========================================

pub fn extract_cmdline_exe_basename(cmdline: &str) -> Option<String> {
    let first_tok = cmdline.split_whitespace().next()?;
    let stripped = first_tok.trim_matches(|c| c == '"' || c == '\'');
    if stripped.is_empty() {
        return None;
    }
    let base = Path::new(stripped)
        .file_name()
        .and_then(|s| s.to_str())?
        .trim();
    if base.is_empty() {
        None
    } else {
        Some(base.to_lowercase())
    }
}

fn build_desktop_icon_index() -> HashMap<String, String> {
    let mut map = HashMap::new();
    let home = home_dir();
    let xdg_data = xdg_data_dir();
    let dirs = [
        xdg_data.join("applications"),
        home.join(".local/share/applications"),
        home.join(".local/share/flatpak/exports/share/applications"),
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
        PathBuf::from("/usr/share/applications"),
    ];

    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let mut in_desktop_entry = false;
            let mut name = None;
            let mut icon = None;
            let mut exec = None;
            let mut wm_class = None;
            for line in content.lines() {
                let line = line.trim();
                if line.starts_with('[') {
                    in_desktop_entry = line == "[Desktop Entry]";
                    continue;
                }
                if !in_desktop_entry || line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = line.split_once('=') {
                    let key = k.trim();
                    let val = v.trim();
                    match key {
                        "Name" if name.is_none() => name = Some(val.to_string()),
                        "Icon" if icon.is_none() => icon = Some(val.to_string()),
                        "Exec" if exec.is_none() => exec = Some(val.to_string()),
                        "StartupWMClass" if wm_class.is_none() => wm_class = Some(val.to_string()),
                        _ => {}
                    }
                }
            }

            let Some(icon_val) = icon.filter(|s| !s.is_empty()) else {
                continue;
            };
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                map.entry(stem.to_lowercase())
                    .or_insert_with(|| icon_val.clone());
            }
            if let Some(wm) = wm_class.filter(|s| !s.is_empty()) {
                map.entry(wm.to_lowercase())
                    .or_insert_with(|| icon_val.clone());
            }
            if let Some(ex) = exec.as_deref().and_then(extract_cmdline_exe_basename) {
                map.entry(ex).or_insert_with(|| icon_val.clone());
            }
            if let Some(nm) = name.filter(|s| !s.is_empty()) {
                map.entry(nm.to_lowercase()).or_insert(icon_val);
            }
        }
    }
    map
}

pub fn lookup_icon_spec<'a>(index: &'a HashMap<String, String>, class: &str) -> Option<&'a str> {
    let key = class.trim().to_lowercase();
    if key.is_empty() {
        return None;
    }
    if let Some(found) = index.get(&key) {
        return Some(found.as_str());
    }
    let stripped = key.strip_suffix(".exe").unwrap_or(&key);
    if let Some(found) = index.get(stripped) {
        return Some(found.as_str());
    }
    if let Some(tail) = key.rsplit('.').next() {
        if let Some(found) = index.get(tail) {
            return Some(found.as_str());
        }
    }
    for (k, v) in index.iter() {
        if k.contains(&key) || key.contains(k.as_str()) {
            return Some(v.as_str());
        }
    }
    None
}

fn resolve_icon_path(spec: &str) -> Option<PathBuf> {
    let p = Path::new(spec);
    if p.is_absolute() && p.is_file() {
        return Some(p.to_path_buf());
    }
    let home = home_dir();
    let xdg_data = xdg_data_dir();
    let icon_roots = [
        home.join(".local/share/icons"),
        xdg_data.join("icons"),
        home.join(".local/share/flatpak/exports/share/icons"),
        PathBuf::from("/usr/share/icons"),
    ];
    let themes = ["hicolor", "Papirus", "Papirus-Dark", "Adwaita", "breeze"];
    let sizes = ["48x48", "32x32", "64x64", "128x128", "256x256"];
    let exts = ["png", "bmp", "jpg", "webp"];

    for root in &icon_roots {
        if !root.is_dir() {
            continue;
        }
        for theme in themes {
            for sz in sizes {
                for ext in exts {
                    let cand = root
                        .join(theme)
                        .join(sz)
                        .join("apps")
                        .join(format!("{}.{}", spec, ext));
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
        }
    }
    for ext in exts {
        let cand = PathBuf::from(format!("/usr/share/pixmaps/{}.{}", spec, ext));
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn decode_icon_28px(path: &Path) -> Option<Arc<CachedBgImage>> {
    if bin_exists("ffmpeg") {
        if let Ok(out) = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-i",
                &path.to_string_lossy(),
                "-vf",
                "scale=28:28:force_original_aspect_ratio=decrease",
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "-",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() && !out.stdout.is_empty() && out.stdout.len() % 4 == 0 {
                let pixels = out.stdout.len() / 4;
                if pixels == 28 * 28 {
                    return Some(make_cached_bg_image(28, 28, out.stdout));
                }
                let side = (pixels as f64).sqrt().round() as u32;
                if side > 0 && (side * side) as usize == pixels {
                    return Some(make_cached_bg_image(side, side, out.stdout));
                }
            }
        }
    }
    load_bg_image_cached(path)
}

fn resolve_missing_icons(
    existing_index: Option<Arc<HashMap<String, String>>>,
    classes: Vec<String>,
) -> (Arc<HashMap<String, String>>, Vec<(String, Option<Arc<CachedBgImage>>)>) {
    let index = existing_index.unwrap_or_else(|| Arc::new(build_desktop_icon_index()));
    let mut decoded = Vec::with_capacity(classes.len());
    for class_key in classes {
        let spec_opt = lookup_icon_spec(&index, &class_key);
        let img = spec_opt
            .and_then(|spec| icons::load_and_cache_icon(spec, 28))
            .or_else(|| {
                spec_opt
                    .and_then(resolve_icon_path)
                    .and_then(|p| decode_icon_28px(&p))
            });
        decoded.push((class_key, img));
    }
    (index, decoded)
}

fn compute_dimensions(filtered_len: usize, max_cols: usize) -> (u32, u32, usize) {
    let max_c = max_cols.clamp(2, 5);
    let cols = if filtered_len == 0 {
        1
    } else {
        filtered_len.clamp(1, max_c)
    };
    let tile_w: usize = if cols >= 5 { 184 } else { 215 };
    let grid_w = cols * tile_w + cols.saturating_sub(1) * 8;
    let win_w = (grid_w + 36).clamp(560, 980) as u32;

    let rows = if filtered_len == 0 {
        0
    } else {
        filtered_len.div_ceil(cols)
    };
    let content_h = if rows == 0 {
        56
    } else {
        (rows * 94 + rows.saturating_sub(1) * 8).min(520)
    };
    let win_h = (content_h + 132).clamp(210, 670) as u32;
    (win_w, win_h, cols)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let mut out: String = collected
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        out.push('…');
        out
    } else {
        collected
    }
}

#[derive(Clone, Debug)]
pub enum SwitcherMsg {
    Trigger(SwitcherAction),
    WindowsLoaded {
        windows: Vec<SwitcherWindow>,
        active_ws: Option<i64>,
        forward: bool,
        is_refresh: bool,
    },
    IconsReady {
        index: Arc<HashMap<String, String>>,
        decoded: Vec<(String, Option<Arc<CachedBgImage>>)>,
    },
    FilterChanged(String),
    ToggleWorkspaceScope,
    ToggleAltMode,
    Step(NavDir),
    SelectAndConfirm(usize),
    ConfirmSelected,
    FocusAddress(String),
    CloseHighlighted,
    RefreshAfterClose,
    Close(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwitcherUiAction {
    None,
    Spawn { width: u32, height: u32 },
    Resize { id: Id, width: u32, height: u32 },
    Close(Id),
    FocusFilter,
    FocusFilterEnd,
    UnfocusFilter,
}

#[derive(Default)]
pub struct SwitcherState {
    pub window_id: Option<Id>,
    all_windows: Vec<SwitcherWindow>,
    filtered: Vec<SwitcherWindow>,
    query: String,
    pub filter_focused: bool,
    selected: usize,
    cols: usize,
    active_workspace_id: Option<i64>,
    icon_index: Option<Arc<HashMap<String, String>>>,
    icon_images: HashMap<String, Option<Arc<CachedBgImage>>>,
    current_size: (u32, u32),
}

impl SwitcherState {
    pub fn new() -> Self {
        Self {
            cols: 1,
            ..Self::default()
        }
    }

    pub fn is_visible(&self) -> bool {
        self.window_id.is_some()
    }

    pub fn handle_window_closed(&mut self) {
        self.window_id = None;
        self.filter_focused = false;
        self.query.clear();
        self.current_size = (0, 0);
    }

    fn rebuild_filtered(&mut self, cfg: &SwitcherConfig, preserve_selection: bool) {
        self.filtered = filter_windows(
            &self.all_windows,
            &self.query,
            cfg.all_workspaces,
            self.active_workspace_id,
        );
        let max_cols = cfg.max_columns.clamp(2, 5);
        self.cols = self.filtered.len().clamp(1, max_cols);
        if !preserve_selection {
            self.selected = 0;
        } else if !self.filtered.is_empty() {
            self.selected = self.selected.min(self.filtered.len() - 1);
        } else {
            self.selected = 0;
        }
    }

    fn sync_window_action(&mut self, cfg: &SwitcherConfig) -> SwitcherUiAction {
        let (w, h, cols) = compute_dimensions(self.filtered.len(), cfg.max_columns);
        self.cols = cols;
        match self.window_id {
            None => {
                self.current_size = (w, h);
                SwitcherUiAction::Spawn {
                    width: w,
                    height: h,
                }
            }
            Some(id) if self.current_size != (w, h) => {
                self.current_size = (w, h);
                SwitcherUiAction::Resize {
                    id,
                    width: w,
                    height: h,
                }
            }
            Some(_) => SwitcherUiAction::None,
        }
    }

    fn spawn_icon_task(&self) -> Task<SwitcherMsg> {
        let mut missing = Vec::new();
        for w in &self.all_windows {
            let key = w.class.trim().to_lowercase();
            if !key.is_empty() && !self.icon_images.contains_key(&key) && !missing.contains(&key) {
                missing.push(key);
            }
        }
        if missing.is_empty() && self.icon_index.is_some() {
            return Task::none();
        }
        let existing_index = self.icon_index.clone();
        spawn_blocking_task(move || {
            let (index, decoded) = resolve_missing_icons(existing_index, missing);
            SwitcherMsg::IconsReady { index, decoded }
        })
    }

    fn close_internal(&mut self, play_sound: bool) -> (Task<SwitcherMsg>, SwitcherUiAction) {
        self.filter_focused = false;
        self.query.clear();
        self.current_size = (0, 0);
        if let Some(id) = self.window_id.take() {
            if play_sound {
                sounds::play(SoundEvent::PaneClose);
            }
            (Task::none(), SwitcherUiAction::Close(id))
        } else {
            (Task::none(), SwitcherUiAction::None)
        }
    }

    fn focus_address_and_hide(&mut self, address: String) -> (Task<SwitcherMsg>, SwitcherUiAction) {
        let (_, action) = self.close_internal(false);
        sounds::play(SoundEvent::TabSwitch);
        let task = Task::perform(async_sleep(Duration::from_millis(25)), move |_| {
            config::hypr_focus_window(&address);
            SwitcherMsg::Close(false)
        });
        (task, action)
    }

    pub fn update(&mut self, msg: SwitcherMsg, cfg: &SwitcherConfig) -> (Task<SwitcherMsg>, SwitcherUiAction) {
        match msg {
            SwitcherMsg::Trigger(action) => match action {
                SwitcherAction::Close => self.close_internal(false),
                SwitcherAction::Next | SwitcherAction::Prev => {
                    let forward = matches!(action, SwitcherAction::Next);
                    if !self.is_visible() {
                        let task = spawn_blocking_task(move || {
                            let (windows, active_ws) = fetch_hypr_windows();
                            SwitcherMsg::WindowsLoaded {
                                windows,
                                active_ws,
                                forward,
                                is_refresh: false,
                            }
                        });
                        (task, SwitcherUiAction::None)
                    } else {
                        let dir = if forward { NavDir::Next } else { NavDir::Prev };
                        self.update(SwitcherMsg::Step(dir), cfg)
                    }
                }
            },
            SwitcherMsg::WindowsLoaded {
                windows,
                active_ws,
                forward,
                is_refresh,
            } => {
                if is_refresh {
                    if !self.is_visible() {
                        return (Task::none(), SwitcherUiAction::None);
                    }
                    if windows.is_empty() {
                        return self.close_internal(false);
                    }
                    let prev_sel = self.selected;
                    self.all_windows = windows;
                    self.active_workspace_id = active_ws;
                    self.rebuild_filtered(cfg, false);
                    if !self.filtered.is_empty() {
                        self.selected = prev_sel.min(self.filtered.len() - 1);
                    }
                    let ui_act = self.sync_window_action(cfg);
                    let icon_task = self.spawn_icon_task();
                    return (icon_task, ui_act);
                }

                self.all_windows = windows;
                self.active_workspace_id = active_ws;
                self.query.clear();
                self.filter_focused = false;
                self.rebuild_filtered(cfg, false);
                self.selected = initial_selection_index(self.filtered.len(), forward);
                sounds::play(SoundEvent::PaneOpen);
                let ui_act = self.sync_window_action(cfg);
                let icon_task = self.spawn_icon_task();
                (icon_task, ui_act)
            }
            SwitcherMsg::IconsReady { index, decoded } => {
                self.icon_index = Some(index);
                if self.icon_images.len() + decoded.len() > MAX_DECODED_ICONS {
                    self.icon_images.clear();
                }
                for (k, v) in decoded {
                    self.icon_images.insert(k, v);
                }
                (Task::none(), SwitcherUiAction::None)
            }
            SwitcherMsg::FilterChanged(text) => {
                self.query = text;
                self.filter_focused = true;
                self.rebuild_filtered(cfg, false);
                let act = self.sync_window_action(cfg);
                (Task::none(), act)
            }
            SwitcherMsg::ToggleWorkspaceScope => {
                let next_all = !cfg.all_workspaces;
                let updated = config::update(|c| c.switcher.all_workspaces = next_all);
                self.rebuild_filtered(&updated.switcher, false);
                let act = self.sync_window_action(&updated.switcher);
                (Task::none(), act)
            }
            SwitcherMsg::ToggleAltMode => {
                let next = !cfg.confirm_on_alt_release;
                config::update(|c| c.switcher.confirm_on_alt_release = next);
                (Task::none(), SwitcherUiAction::None)
            }
            SwitcherMsg::Step(dir) => {
                if !self.filtered.is_empty() {
                    self.selected =
                        step_grid_selection(self.selected, self.filtered.len(), self.cols, dir);
                }
                (Task::none(), SwitcherUiAction::None)
            }
            SwitcherMsg::SelectAndConfirm(idx) => {
                if idx < self.filtered.len() {
                    self.selected = idx;
                    let addr = self.filtered[idx].address.clone();
                    self.focus_address_and_hide(addr)
                } else {
                    (Task::none(), SwitcherUiAction::None)
                }
            }
            SwitcherMsg::ConfirmSelected => {
                if self.filtered.is_empty() {
                    self.close_internal(true)
                } else {
                    let idx = self.selected.min(self.filtered.len() - 1);
                    let addr = self.filtered[idx].address.clone();
                    self.focus_address_and_hide(addr)
                }
            }
            SwitcherMsg::FocusAddress(address) => self.focus_address_and_hide(address),
            SwitcherMsg::CloseHighlighted => {
                if self.filtered.is_empty() {
                    return (Task::none(), SwitcherUiAction::None);
                }
                let idx = self.selected.min(self.filtered.len() - 1);
                let addr = self.filtered[idx].address.clone();
                config::hypr_close_window(&addr);
                sounds::play(SoundEvent::DestructiveClick);
                let task = Task::perform(async_sleep(Duration::from_millis(90)), |_| {
                    SwitcherMsg::RefreshAfterClose
                });
                (task, SwitcherUiAction::None)
            }
            SwitcherMsg::RefreshAfterClose => {
                if !self.is_visible() {
                    return (Task::none(), SwitcherUiAction::None);
                }
                let task = spawn_blocking_task(|| {
                    let (windows, active_ws) = fetch_hypr_windows();
                    SwitcherMsg::WindowsLoaded {
                        windows,
                        active_ws,
                        forward: true,
                        is_refresh: true,
                    }
                });
                (task, SwitcherUiAction::None)
            }
            SwitcherMsg::Close(play_sound) => self.close_internal(play_sound),
        }
    }

    pub fn handle_key_pressed(
        &mut self,
        key: &Key,
        modifiers: Modifiers,
        text_str: Option<&str>,
        captured: bool,
        cfg: &SwitcherConfig,
    ) -> Option<(Task<SwitcherMsg>, SwitcherUiAction)> {
        if !self.is_visible() {
            return None;
        }
        let ctrl = modifiers.control();
        let alt = modifiers.alt();
        let sup = modifiers.logo();

        if matches!(key, Key::Named(Named::Escape)) {
            if !self.query.is_empty() {
                self.query.clear();
                self.filter_focused = false;
                self.rebuild_filtered(cfg, false);
                let _ = self.sync_window_action(cfg);
                return Some((Task::none(), SwitcherUiAction::UnfocusFilter));
            }
            return Some(self.update(SwitcherMsg::Close(true), cfg));
        }

        if matches!(key, Key::Named(Named::Tab)) {
            let dir = if modifiers.shift() {
                NavDir::Prev
            } else {
                NavDir::Next
            };
            return Some(self.update(SwitcherMsg::Step(dir), cfg));
        }

        if matches!(key, Key::Named(Named::Enter)) {
            return Some(self.update(SwitcherMsg::ConfirmSelected, cfg));
        }

        let char_lower = match key {
            Key::Character(c) => Some(c.to_lowercase()),
            _ => None,
        };

        if ctrl && char_lower.as_deref() == Some("a") && !self.filter_focused && !captured {
            return Some(self.update(SwitcherMsg::ToggleWorkspaceScope, cfg));
        }

        if ctrl && char_lower.as_deref() == Some("f") {
            self.filter_focused = true;
            return Some((Task::none(), SwitcherUiAction::FocusFilterEnd));
        }

        if self.filter_focused || captured {
            if matches!(key, Key::Named(Named::ArrowUp))
                || (ctrl && matches!(char_lower.as_deref(), Some("k" | "p")))
            {
                return Some(self.update(SwitcherMsg::Step(NavDir::Up), cfg));
            }
            if matches!(key, Key::Named(Named::ArrowDown))
                || (ctrl && matches!(char_lower.as_deref(), Some("j" | "n")))
            {
                return Some(self.update(SwitcherMsg::Step(NavDir::Down), cfg));
            }
            return None;
        }

        match key {
            Key::Named(Named::ArrowLeft) => {
                return Some(self.update(SwitcherMsg::Step(NavDir::Left), cfg));
            }
            Key::Named(Named::ArrowRight) => {
                return Some(self.update(SwitcherMsg::Step(NavDir::Right), cfg));
            }
            Key::Named(Named::ArrowUp) => {
                return Some(self.update(SwitcherMsg::Step(NavDir::Up), cfg));
            }
            Key::Named(Named::ArrowDown) => {
                return Some(self.update(SwitcherMsg::Step(NavDir::Down), cfg));
            }
            Key::Named(Named::Space) => {
                return Some(self.update(SwitcherMsg::ConfirmSelected, cfg));
            }
            Key::Named(Named::Delete) => {
                return Some(self.update(SwitcherMsg::CloseHighlighted, cfg));
            }
            _ => {}
        }

        match char_lower.as_deref() {
            Some("h") if !ctrl && !alt && !sup => {
                return Some(self.update(SwitcherMsg::Step(NavDir::Left), cfg));
            }
            Some("l") if !ctrl && !alt && !sup => {
                return Some(self.update(SwitcherMsg::Step(NavDir::Right), cfg));
            }
            Some("k") if !ctrl && !alt && !sup => {
                return Some(self.update(SwitcherMsg::Step(NavDir::Up), cfg));
            }
            Some("j") if !ctrl && !alt && !sup => {
                return Some(self.update(SwitcherMsg::Step(NavDir::Down), cfg));
            }
            Some("/") if !ctrl && !alt && !sup => {
                self.filter_focused = true;
                return Some((Task::none(), SwitcherUiAction::FocusFilterEnd));
            }
            _ => {}
        }

        let candidate_ch = text_str
            .and_then(|s| s.chars().next())
            .or_else(|| match key {
                Key::Character(c) => c.chars().next(),
                _ => None,
            });
        if let Some(ch) = candidate_ch {
            if !alt && !ctrl && !sup && ('1'..='9').contains(&ch) {
                let idx = (ch as usize) - ('1' as usize);
                if idx < self.filtered.len() {
                    return Some(self.update(SwitcherMsg::SelectAndConfirm(idx), cfg));
                }
            }
            if !alt && !ctrl && !sup && !ch.is_control() && cfg.type_to_filter {
                self.query = ch.to_string();
                self.filter_focused = true;
                self.rebuild_filtered(cfg, false);
                let _ = self.sync_window_action(cfg);
                return Some((Task::none(), SwitcherUiAction::FocusFilterEnd));
            }
        }

        None
    }

    pub fn handle_key_released(
        &mut self,
        key: &Key,
        physical_key: Physical,
        cfg: &SwitcherConfig,
    ) -> Option<(Task<SwitcherMsg>, SwitcherUiAction)> {
        if !cfg.confirm_on_alt_release || !self.is_visible() {
            return None;
        }
        if self.filter_focused || !self.query.is_empty() {
            return None;
        }
        let is_alt = matches!(
            key,
            Key::Named(Named::Alt | Named::AltGraph | Named::Meta)
        ) || matches!(
            physical_key,
            Physical::Code(Code::AltLeft | Code::AltRight)
        );
        if is_alt {
            Some(self.update(SwitcherMsg::ConfirmSelected, cfg))
        } else {
            None
        }
    }

    pub fn view_card<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        cfg: &SwitcherConfig,
    ) -> Element<'a, SwitcherMsg> {
        let count_pill = score_badge(
            tokens,
            format!("{} / {}", self.filtered.len(), self.all_windows.len()),
        );

        let scope_label = if cfg.all_workspaces {
            "All WS"
        } else {
            "Current WS"
        };
        let alt_label = if cfg.confirm_on_alt_release {
            "Release Alt"
        } else {
            "Stay Open"
        };

        let header = row![
            row![
                icon_text(tokens, "󰖯", 15.0).color(tokens.accent2(1.0)),
                text("Windows")
                    .size(tokens.fs(15.0))
                    .font(tokens.ui_font_bold())
                    .color(tokens.fg_main()),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Length::Fill),
            count_pill,
            plan_fmt_btn(
                tokens,
                text(scope_label).size(tokens.fs(11.0)),
                cfg.all_workspaces,
                SwitcherMsg::ToggleWorkspaceScope,
            ),
            plan_fmt_btn(
                tokens,
                text(alt_label).size(tokens.fs(11.0)),
                cfg.confirm_on_alt_release,
                SwitcherMsg::ToggleAltMode,
            ),
            line_del_btn(tokens, "×", SwitcherMsg::Close(true)),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let filter_input = search_bar(
            tokens,
            "Search windows (/ or type)  |  Tab / Arrows / hjkl move  |  Enter focus",
            &self.query,
            Some(SWITCHER_FILTER_ID),
            SwitcherMsg::FilterChanged,
            Some(SwitcherMsg::ConfirmSelected),
        );

        let grid_area: Element<'_, SwitcherMsg> = if self.filtered.is_empty() {
            container(
                text("No matching windows open.")
                    .size(tokens.fs(13.0))
                    .color(tokens.fg_muted()),
            )
            .width(Length::Fill)
            .padding([16, 8])
            .center_x(Length::Fill)
            .into()
        } else {
            let cols = self.cols.max(1);
            let tile_w = if cols >= 5 { 184.0 } else { 215.0 };
            let mut rows_col = column![].spacing(8).width(Length::Fill);

            for (row_idx, chunk) in self.filtered.chunks(cols).enumerate() {
                let mut row_el = row![].spacing(8).align_y(Alignment::Start);
                for (offset, win) in chunk.iter().enumerate() {
                    let idx = row_idx * cols + offset;
                    let selected = idx == self.selected;
                    row_el = row_el.push(self.view_tile(tokens, win, idx, selected, tile_w));
                }
                rows_col = rows_col.push(row_el);
            }

            let grid_wrap = container(rows_col).width(Length::Fill).center_x(Length::Fill);
            themed_scrollable(tokens, grid_wrap)
                .height(Length::Fill)
                .into()
        };

        let hint = container(
            text("Tab / Shift+Tab cycle  ·  h j k l move  ·  / filter  ·  Enter focus  ·  Del close  ·  Esc cancel")
                .size(tokens.fs(11.0))
                .font(tokens.mono_font_face())
                .color(Color {
                    a: 0.85,
                    ..tokens.fg_muted()
                }),
        )
        .width(Length::Fill)
        .center_x(Length::Fill);

        column![header, filter_input, grid_area, hint]
            .spacing(10)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn view_tile<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        win: &'a SwitcherWindow,
        idx: usize,
        selected: bool,
        tile_w: f32,
    ) -> Element<'a, SwitcherMsg> {
        let class_key = win.class.trim().to_lowercase();
        let icon_el: Element<'a, SwitcherMsg> =
            if let Some(Some(img)) = self.icon_images.get(&class_key) {
                rgba_image(
                    Arc::clone(img),
                    28.0,
                    28.0,
                    (4.0 * tokens.rounding_scale).max(0.0),
                    ImageFit::Contain,
                )
            } else {
                let ico_box = tokens.row_h(28.0);
                container(icon_text(tokens, "󰖯", 19.0).color(tokens.accent2(1.0)))
                    .width(Length::Fixed(ico_box))
                    .height(Length::Fixed(ico_box))
                    .center_x(Length::Fixed(ico_box))
                    .center_y(Length::Fixed(ico_box))
                    .into()
            };

        let mut top_row = row![
            icon_el,
            text(truncate_chars(&win.class, 14))
                .size(tokens.fs(11.0))
                .color(tokens.fg_muted())
                .width(Length::Fill),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        if idx < 9 {
            top_row = top_row.push(
                text(format!("{}", idx + 1))
                    .size(tokens.fs(11.0))
                    .font(tokens.mono_font_bold())
                    .color(Color {
                        a: 0.85,
                        ..tokens.accent2(1.0)
                    }),
            );
        }

        let ws_text = if win.workspace_name.starts_with("special") {
            "special".to_string()
        } else {
            format!("WS {}", win.workspace_name)
        };
        top_row = top_row.push(mini_badge(
            tokens,
            ws_text,
            tokens.fg_alpha(0.08),
            tokens.fg_muted(),
        ));

        let title_lbl = text(truncate_chars(&win.title, 26))
            .size(tokens.fs(13.0))
            .font(tokens.ui_font_bold())
            .color(tokens.fg_main());

        let mut tile_col = column![top_row, title_lbl].spacing(6).width(Length::Fill);

        if win.is_active || win.floating || win.fullscreen {
            let mut tags_row = row![].spacing(4).align_y(Alignment::Center);
            if win.is_active {
                tags_row = tags_row.push(mini_badge(
                    tokens,
                    "ACTIVE",
                    tokens.accent(0.24),
                    tokens.accent2(1.0),
                ));
            }
            if win.floating {
                tags_row = tags_row.push(mini_badge(
                    tokens,
                    "FLT",
                    tokens.fg_alpha(0.08),
                    tokens.fg_muted(),
                ));
            }
            if win.fullscreen {
                tags_row = tags_row.push(mini_badge(
                    tokens,
                    "FULL",
                    tokens.fg_alpha(0.08),
                    tokens.fg_muted(),
                ));
            }
            tile_col = tile_col.push(tags_row);
        }

        let state = WidgetState {
            selected,
            active: selected,
            ..WidgetState::default()
        };
        let (mut idle, mut hover, pressed) =
            tokens.secondary_btn_frame_styles(&["switcher-tile"], state, selected);
        if selected {
            idle.background = Some(Background::Color(tokens.accent(0.24)));
            idle.borders = PerSideBorders::uniform(2.0, tokens.accent2(1.0));
            hover.borders = PerSideBorders::uniform(2.0, tokens.accent2(1.0));
        } else {
            idle.background = Some(Background::Color(tokens.bg_recessed(0.85)));
            idle.borders = PerSideBorders::uniform(1.0, tokens.accent(0.15));
            hover.borders = PerSideBorders::uniform(1.0, tokens.accent(0.38));
        }
        let tile_radius = tokens.card_radius;
        idle.radius = border::Radius::from(tile_radius);
        hover.radius = border::Radius::from(tile_radius);

        StyledFrame::new(tile_col)
            .on_press(SwitcherMsg::FocusAddress(win.address.clone()))
            .padding([10, 12])
            .width(Length::Fixed(tile_w))
            .style(idle)
            .hover_style(hover)
            .pressed_style(pressed)
            .into()
    }
}

fn mini_badge<'a>(
    tokens: &'a StyleTokens,
    label: impl Into<String>,
    bg: Color,
    fg: Color,
) -> Element<'a, SwitcherMsg> {
    let r = (4.0 * tokens.rounding_scale).max(0.0);
    container(
        text(label.into())
            .size(tokens.fs(11.0))
            .font(tokens.mono_font_bold())
            .color(fg),
    )
    .padding([1, 5])
    .style(move |_| container::Style {
        background: Some(Background::Color(bg)),
        border: Border {
            radius: border::Radius::from(r),
            ..Default::default()
        },
        ..Default::default()
    })
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced_exwlshell::reexport::BlurOption;

    #[test]
    fn extracts_exe_basename_from_cmdline() {
        assert_eq!(
            extract_cmdline_exe_basename("/usr/bin/firefox %u"),
            Some("firefox".to_string())
        );
        assert_eq!(
            extract_cmdline_exe_basename("\"/opt/Discord/Discord\" --start-minimized"),
            Some("discord".to_string())
        );
        assert_eq!(extract_cmdline_exe_basename("   "), None);
    }

    #[test]
    fn parses_and_sorts_hyprctl_clients_by_focus_history() {
        let clients = br#"[
            {
                "address": "0x2",
                "mapped": true,
                "class": "Alacritty",
                "title": "zsh",
                "workspace": { "id": 2, "name": "2" },
                "monitor": 0,
                "focusHistoryID": 2,
                "floating": false,
                "fullscreen": 0,
                "pid": 200
            },
            {
                "address": "0x1",
                "mapped": true,
                "class": "firefox",
                "title": "Docs",
                "workspace": { "id": 1, "name": "1" },
                "monitor": 0,
                "focusHistoryID": 0,
                "floating": false,
                "fullscreen": false,
                "pid": 100
            },
            {
                "address": "0x3",
                "mapped": false,
                "class": "hidden",
                "title": "Hidden",
                "workspace": { "id": 1, "name": "1" },
                "monitor": 0,
                "focusHistoryID": 1,
                "floating": true,
                "fullscreen": 0,
                "pid": 300
            },
            {
                "address": "0x4",
                "mapped": true,
                "initialClass": "spotify",
                "class": "",
                "title": "Music",
                "workspace": { "id": -99, "name": "special:scratch" },
                "monitor": 0,
                "focusHistoryID": 1,
                "floating": true,
                "fullscreen": 1,
                "pid": 400
            }
        ]"#;
        let active = br#"{"address":"0x1"}"#;
        let parsed = parse_hypr_windows(clients, Some(active));
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].address, "0x1");
        assert!(parsed[0].is_active);
        assert_eq!(parsed[1].address, "0x4");
        assert_eq!(parsed[1].class, "spotify");
        assert!(parsed[1].floating);
        assert!(parsed[1].fullscreen);
        assert_eq!(parsed[2].address, "0x2");
    }

    #[test]
    fn filters_windows_by_query_and_workspace() {
        let windows = vec![
            SwitcherWindow {
                address: "0x1".into(),
                class: "firefox".into(),
                title: "GitHub".into(),
                workspace_id: 1,
                workspace_name: "1".into(),
                monitor: 0,
                focus_history_id: 0,
                floating: false,
                fullscreen: false,
                pid: 1,
                is_active: true,
            },
            SwitcherWindow {
                address: "0x2".into(),
                class: "kitty".into(),
                title: "cargo build".into(),
                workspace_id: 2,
                workspace_name: "2".into(),
                monitor: 0,
                focus_history_id: 1,
                floating: false,
                fullscreen: false,
                pid: 2,
                is_active: false,
            },
        ];

        let ws_only = filter_windows(&windows, "", false, Some(1));
        assert_eq!(ws_only.len(), 1);
        assert_eq!(ws_only[0].address, "0x1");

        let by_query = filter_windows(&windows, "cargo", true, Some(1));
        assert_eq!(by_query.len(), 1);
        assert_eq!(by_query[0].address, "0x2");
    }

    #[test]
    fn grid_navigation_wraps_cleanly_on_partial_rows() {
        assert_eq!(step_grid_selection(0, 5, 3, NavDir::Next), 1);
        assert_eq!(step_grid_selection(4, 5, 3, NavDir::Next), 0);
        assert_eq!(step_grid_selection(0, 5, 3, NavDir::Prev), 4);
        assert_eq!(step_grid_selection(0, 5, 3, NavDir::Down), 3);
        assert_eq!(step_grid_selection(3, 5, 3, NavDir::Down), 0);
        assert_eq!(step_grid_selection(2, 5, 3, NavDir::Down), 2);
        assert_eq!(step_grid_selection(1, 5, 3, NavDir::Up), 4);
        assert_eq!(step_grid_selection(4, 5, 3, NavDir::Up), 1);
        assert_eq!(step_grid_selection(2, 5, 3, NavDir::Up), 2);
    }

    #[test]
    fn switcher_action_parsing_and_initial_selection() {
        assert_eq!(SwitcherAction::from_cli("next"), SwitcherAction::Next);
        assert_eq!(SwitcherAction::from_cli("prev"), SwitcherAction::Prev);
        assert_eq!(SwitcherAction::from_cli("close"), SwitcherAction::Close);

        assert_eq!(initial_selection_index(0, true), 0);
        assert_eq!(initial_selection_index(1, true), 0);
        assert_eq!(initial_selection_index(4, true), 1);
        assert_eq!(initial_selection_index(4, false), 3);
    }

    #[test]
    fn switcher_layer_settings_are_centered_exclusive_overlay() {
        let settings = layer_settings(700, 320, 16.0);
        assert_eq!(settings.layer, Layer::Overlay);
        assert_eq!(settings.anchor, Anchor::empty());
        assert_eq!(
            settings.keyboard_interactivity,
            KeyboardInteractivity::Exclusive
        );
        assert!(!settings.events_transparent);
        assert_eq!(settings.namespace.as_deref(), Some(SWITCHER_NAMESPACE));
        assert!(matches!(settings.blur_option, BlurOption::Region(ref r) if !r.is_empty()));
    }

    #[test]
    fn desktop_icon_lookup_matches_exact_exe_tail_and_substring() {
        let mut idx = HashMap::new();
        idx.insert("firefox".to_string(), "firefox".to_string());
        idx.insert("discord".to_string(), "discord".to_string());
        idx.insert("code".to_string(), "visual-studio-code".to_string());

        assert_eq!(lookup_icon_spec(&idx, "firefox"), Some("firefox"));
        assert_eq!(
            lookup_icon_spec(&idx, "org.mozilla.firefox"),
            Some("firefox")
        );
        assert_eq!(lookup_icon_spec(&idx, "Discord.exe"), Some("discord"));
        assert_eq!(
            lookup_icon_spec(&idx, "code-oss"),
            Some("visual-studio-code")
        );
        assert_eq!(lookup_icon_spec(&idx, "   "), None);
    }
}
