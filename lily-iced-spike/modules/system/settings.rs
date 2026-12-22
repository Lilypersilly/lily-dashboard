use iced::widget::{
    button, column, container, mouse_area, row, slider, text, Space,
};
use iced::{border, Alignment, Background, Border, Color, Element, Length, Task};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::process::{Command, Stdio};

use crate::chrome::spawn_blocking_task;
use crate::core::config::{
    self, AppConfig, ClipboardConfig, HyprInputDevice, HyprMonitorDetail, DEFAULT_SIDEBAR_ITEMS,
};
use crate::core::events::CoreEvent;
use crate::core::layout::{self, SlotId};
use crate::core::module::{ModuleContext, ModuleKind};
use crate::core::sounds;
use crate::core::storage::StorageMode;
use crate::style::widgets::{
    accordion_header_btn, fav_item_btn, line_del_btn, plan_fmt_btn, primary_btn, score_badge,
    search_bar, section_header, segmented_picker_grid, segmented_picker_row, storage_mode_picker,
    subnote, sys_card, themed_input, themed_scrollable, themed_slider_f64,
};
use crate::style::StyleTokens;
use crate::widgets::confirm_pulse;

use super::themes::{import_theme_json_or_def, parse_hex_rgb, ImportedJsonKind};
use super::SystemSection;

#[derive(Clone, Debug)]
pub struct LiveHyprSnapshot {
    pub connected_monitors: Vec<String>,
    pub hypr_monitors: Vec<HyprMonitorDetail>,
    pub input_devices: Result<Vec<HyprInputDevice>, String>,
    pub gaps_in: i32,
    pub gaps_out: i32,
    pub border_size: i32,
    pub blur_enabled: bool,
    pub blur_size: i32,
    pub blur_passes: i32,
    pub blur_xray: bool,
    pub blur_proportional: bool,
    pub blur_noise: f64,
    pub blur_contrast: f64,
    pub blur_brightness: f64,
    pub active_opacity: f64,
    pub inactive_opacity: f64,
    pub device_defaults: HashMap<String, DeviceLiveDefaults>,
}

impl Default for LiveHyprSnapshot {
    fn default() -> Self {
        Self {
            connected_monitors: Vec::new(),
            hypr_monitors: Vec::new(),
            input_devices: Ok(Vec::new()),
            gaps_in: 8,
            gaps_out: 10,
            border_size: 2,
            blur_enabled: true,
            blur_size: 6,
            blur_passes: 2,
            blur_xray: false,
            blur_proportional: false,
            blur_noise: 0.0117,
            blur_contrast: 0.8916,
            blur_brightness: 1.0,
            active_opacity: 0.95,
            inactive_opacity: 0.80,
            device_defaults: HashMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct DeviceLiveDefaults {
    pub sensitivity: f64,
    pub accel_profile: String,
    pub natural_scroll: bool,
    pub tap_to_click: bool,
    pub disable_while_typing: bool,
}

#[derive(Clone, Debug)]
pub enum SettingsMsg {
    Refresh,
    EnvLoaded {
        gen: u64,
        fonts: Vec<(String, &'static str)>,
        hypr: LiveHyprSnapshot,
    },
    FilterChanged(String),
    ToggleSection(&'static str),
    OpenConfigFile,
    ReloadConfigFile,
    OpenSystemSection(SystemSection),

    // Font
    FontScaleChanged(f64),
    FontScaleCommit,
    FontSearchChanged(String),
    SelectFont(String),
    ResetFontDefault,

    // Power
    SetPowerCount(usize),
    SetPowerSlot(usize, String),
    TogglePowerMenuAction(&'static str),
    LockCmdChanged(String),
    SaveLockCmd,

    // Layout & Behaviour
    SetLayoutSide(String),
    SetTriggerAlign(String),
    SetTriggerSize(String),
    SetTriggerHover(bool),
    SetPinnedMonitor(String),
    PanelWidthChanged(f64),
    PanelWidthCommit,
    SetAnimDuration(u64),
    SetDefaultTab(String),
    ToggleChrome(&'static str),

    // Sidebar Tabs, Folders & Separators
    NewFolderNameChanged(String),
    AddFolder,
    AddSeparator,
    ResetSidebarDefault,
    LoadSidebarTab(String),
    UnloadSidebarTab(usize),
    RemoveSidebarSeparator(usize),
    DeleteSidebarFolder(usize),
    FolderDraftChanged(usize, String),
    CommitFolderRename(usize),
    MoveSidebarItem(usize, isize),
    SidebarDragStart(usize),
    SidebarDragOver(usize),
    SidebarDragDrop(usize),
    SidebarDragCancel,

    // Theme Sharing
    CopyThemeJson,
    UseAutoTheme,
    ShareImportChanged(String),
    ImportThemeJson,

    // Hyprland & Appearance
    RoundingChanged(f64),
    RoundingCommit,
    GlassChanged(f64),
    GlassCommit,
    GapsInChanged(f64),
    GapsInCommit,
    GapsOutChanged(f64),
    GapsOutCommit,
    BorderSizeChanged(f64),
    BorderSizeCommit,
    SetBorderMode(String),
    SetBorderColor1(String),
    SetBorderColor2(String),
    BorderHex1Changed(String),
    BorderHex2Changed(String),
    ApplyBorderHex1,
    ApplyBorderHex2,
    BorderAngleChanged(f64),
    BorderAngleCommit,
    ToggleHyprBlur,
    BlurSizeChanged(f64),
    BlurSizeCommit,
    BlurPassesChanged(f64),
    BlurPassesCommit,
    ToggleBlurXray,
    ToggleBlurProportional,
    BlurNoiseChanged(f64),
    BlurNoiseCommit,
    BlurContrastChanged(f64),
    BlurContrastCommit,
    BlurBrightnessChanged(f64),
    BlurBrightnessCommit,
    DeviceSensChanged(String, f64),
    DeviceSensCommit(String),
    SetDeviceAccel(String, String),
    ToggleDeviceBool {
        device: String,
        option: &'static str,
        lua_option: &'static str,
    },
    ActiveOpacityChanged(f64),
    ActiveOpacityCommit,
    InactiveOpacityChanged(f64),
    InactiveOpacityCommit,
    MonitorScaleChanged(String, f64),
    MonitorScaleCommit(String, f64),
    ToggleHyprStartup,
    RecalibrateMaxRounding,
    ResetHyprland,

    // Apps & Backends
    SetScreenshotTool(String),
    ScreenshotCmdChanged(usize, String),
    SaveScreenshotCmds,
    SetColorPickerTool(String),
    ColorPickerCmdChanged(String),
    SaveColorPickerCmd,
    SetWallpaperBackend(String),
    WallpaperCmdChanged(String),
    SaveWallpaperCmd,
    SetNotifDaemon(String),
    SetNotifCorner(String),
    SetNotifTimeout(u32),
    SetNotifPlaySounds(bool),
    SetNotifOtpCopy(bool),
    SendTestNotif,
    OpenNotifCenter,
    SetClockClickMode(String),
    ClockClickCmdChanged(String),
    SaveClockClickCmd,
    SetHyprDispatchMode(String),
    SetPolkitAgent(bool),
    RetryPolkit,

    // Paths
    PathFieldChanged(usize, String),
    SavePaths,

    // Clipboard Storage & Limits
    SetClipboardHistoryMode(StorageMode),
    SetClipboardPinsMode(StorageMode),
    ClipMaxTextHistoryChanged(f64),
    ClipMaxTextHistoryCommit,
    SetClipMaxTextKb(usize),
    ClipMaxImageHistoryChanged(f64),
    ClipMaxImageHistoryCommit,
    SetClipMaxImageMb(usize),
    ClipMaxTotalImageMbChanged(f64),
    ClipMaxTotalImageMbCommit,
    ResetClipboardSettings,
}

pub struct SettingsState {
    pub filter_query: String,
    open_sections: HashSet<&'static str>,
    installed_fonts: Vec<(String, &'static str)>,
    font_search: String,
    hypr: LiveHyprSnapshot,
    in_flight: bool,
    gen: u64,
    pub status_note: Option<String>,
    action_pulse_gen: HashMap<&'static str, u64>,

    // Draft UI values
    font_scale_pct: f64,
    lock_cmd_draft: String,
    panel_width_draft: f64,
    new_folder_name: String,
    folder_drafts: HashMap<usize, String>,
    dragging_idx: Option<usize>,
    drag_over_idx: Option<usize>,

    share_import_input: String,
    share_status: Option<String>,

    rounding_pct: f64,
    glass_pct: f64,
    gaps_in: i32,
    gaps_out: i32,
    border_size: i32,
    border_hex1_draft: String,
    border_hex2_draft: String,
    border_angle: i32,
    blur_size: i32,
    blur_passes: i32,
    blur_noise: f64,
    blur_contrast: f64,
    blur_brightness: f64,
    active_opacity_pct: f64,
    inactive_opacity_pct: f64,
    device_sens_drafts: HashMap<String, f64>,
    monitor_scale_drafts: HashMap<String, f64>,

    screenshot_cmds: [String; 4],
    color_picker_cmd: String,
    wallpaper_custom_cmd: String,
    clock_click_cmd: String,
    path_fields: [String; 6],
    clip_max_text_history: f64,
    clip_max_image_history: f64,
    clip_max_total_image_mb: f64,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self::new()
    }
}

fn fetch_live_hypr_snapshot(cfg: &AppConfig) -> LiveHyprSnapshot {
    let hypr_monitors = config::list_hypr_monitors();
    let connected_monitors = hypr_monitors.iter().map(|m| m.name.clone()).collect();
    let input_devices = config::list_hypr_input_devices();

    let mut device_defaults = HashMap::new();
    if let Ok(ref devs) = input_devices {
        for d in devs {
            let dc = cfg.hyprland.input_devices.get(&d.name);
            let sensitivity = dc.and_then(|c| c.sensitivity).unwrap_or_else(|| {
                config::hypr_get_option_f64(&format!("device[{}]:sensitivity", d.name))
                    .unwrap_or(0.0)
            });
            let accel_profile = dc
                .and_then(|c| c.accel_profile.clone())
                .or_else(|| {
                    config::hypr_get_option_string(&format!("device[{}]:accel_profile", d.name))
                })
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "default".to_string());
            let read_bool = |opt: &str| {
                config::hypr_get_option_bool(&format!("device[{}]:{}", d.name, opt))
                    .unwrap_or(false)
            };
            device_defaults.insert(
                d.name.clone(),
                DeviceLiveDefaults {
                    sensitivity,
                    accel_profile,
                    natural_scroll: dc
                        .and_then(|c| c.natural_scroll)
                        .unwrap_or_else(|| read_bool("natural_scroll")),
                    tap_to_click: dc
                        .and_then(|c| c.tap_to_click)
                        .unwrap_or_else(|| read_bool("tap-to-click")),
                    disable_while_typing: dc
                        .and_then(|c| c.disable_while_typing)
                        .unwrap_or_else(|| read_bool("disable_while_typing")),
                },
            );
        }
    }

    LiveHyprSnapshot {
        connected_monitors,
        hypr_monitors,
        input_devices,
        gaps_in: cfg
            .hyprland
            .gaps_in
            .or_else(|| config::hypr_get_option_i32("general:gaps_in"))
            .unwrap_or(8),
        gaps_out: cfg
            .hyprland
            .gaps_out
            .or_else(|| config::hypr_get_option_i32("general:gaps_out"))
            .unwrap_or(10),
        border_size: cfg
            .hyprland
            .border_size
            .or_else(|| config::hypr_get_option_i32("general:border_size"))
            .unwrap_or(2),
        blur_enabled: cfg
            .hyprland
            .blur_enabled
            .or_else(|| config::hypr_get_option_bool("decoration:blur:enabled"))
            .unwrap_or(true),
        blur_size: cfg
            .hyprland
            .blur_size
            .or_else(|| config::hypr_get_option_i32("decoration:blur:size"))
            .unwrap_or(6),
        blur_passes: cfg
            .hyprland
            .blur_passes
            .or_else(|| config::hypr_get_option_i32("decoration:blur:passes"))
            .unwrap_or(2),
        blur_xray: cfg
            .hyprland
            .blur_xray
            .or_else(|| config::hypr_get_option_bool("decoration:blur:xray"))
            .unwrap_or(false),
        blur_proportional: cfg
            .hyprland
            .blur_proportional
            .or_else(|| config::hypr_get_option_bool("decoration:blur:proportional"))
            .unwrap_or(false),
        blur_noise: cfg
            .hyprland
            .blur_noise
            .or_else(|| config::hypr_get_option_f64("decoration:blur:noise"))
            .unwrap_or(0.0117),
        blur_contrast: cfg
            .hyprland
            .blur_contrast
            .or_else(|| config::hypr_get_option_f64("decoration:blur:contrast"))
            .unwrap_or(0.8916),
        blur_brightness: cfg
            .hyprland
            .blur_brightness
            .or_else(|| config::hypr_get_option_f64("decoration:blur:brightness"))
            .unwrap_or(1.0),
        active_opacity: cfg
            .hyprland
            .active_opacity
            .or_else(|| config::hypr_get_option_f64("decoration:active_opacity"))
            .unwrap_or(0.95),
        inactive_opacity: cfg
            .hyprland
            .inactive_opacity
            .or_else(|| config::hypr_get_option_f64("decoration:inactive_opacity"))
            .unwrap_or(0.80),
        device_defaults,
    }
}

pub fn add_folder_to_sidebar(items: &mut Vec<String>, raw_name: &str) {
    let raw = raw_name.trim().replace('\n', " ");
    let base = if raw.is_empty() {
        "Folder".to_string()
    } else {
        raw
    };
    let mut candidate = base.clone();
    let mut n = 2usize;
    while items.iter().any(|it| {
        it.strip_prefix("folder:")
            .is_some_and(|f| f.trim() == candidate)
    }) {
        candidate = format!("{} {}", base, n);
        n += 1;
    }
    items.push(format!("folder:{}", candidate));
    items.push("/folder".to_string());
}

pub fn delete_folder_from_sidebar(
    items: &mut Vec<String>,
    collapsed_folders: &mut Vec<String>,
    idx: usize,
) {
    if idx < items.len() && items[idx].starts_with("folder:") {
        let fname = items[idx]
            .strip_prefix("folder:")
            .unwrap_or("")
            .trim()
            .to_string();
        items.remove(idx);
        for j in idx..items.len() {
            if items[j].starts_with("folder:") {
                break;
            }
            if items[j] == "/folder" {
                items.remove(j);
                break;
            }
        }
        collapsed_folders.retain(|x| x != &fname);
    }
}

pub fn move_sidebar_item(items: &mut Vec<String>, from: usize, to: usize) -> bool {
    if from >= items.len() || to >= items.len() || from == to {
        return false;
    }
    let moved = items.remove(from);
    let dest = to.min(items.len());
    items.insert(dest, moved);
    true
}

pub fn section_matches_filter(query: &str, key: &str, title: &str, keywords: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    key.to_lowercase().contains(&q)
        || title.to_lowercase().contains(&q)
        || keywords.to_lowercase().contains(&q)
}

impl SettingsState {
    pub fn new() -> Self {
        let mut open = HashSet::new();
        open.insert("buttons");
        open.insert("power");
        let cfg = config::get();
        let mut st = Self {
            filter_query: String::new(),
            open_sections: open,
            installed_fonts: vec![("Josefin Sans".to_string(), "Josefin Sans")],
            font_search: String::new(),
            hypr: LiveHyprSnapshot::default(),
            in_flight: false,
            gen: 1,
            status_note: None,
            action_pulse_gen: HashMap::new(),
            font_scale_pct: (cfg.font_scale.clamp(0.75, 1.50) * 100.0).round(),
            lock_cmd_draft: cfg.power.lock_cmd.clone(),
            panel_width_draft: cfg.layout.panel_width.clamp(340, 560) as f64,
            new_folder_name: String::new(),
            folder_drafts: HashMap::new(),
            dragging_idx: None,
            drag_over_idx: None,
            share_import_input: String::new(),
            share_status: None,
            rounding_pct: (cfg.hyprland.rounding_scale * 100.0).round(),
            glass_pct: (cfg.hyprland.glass_opacity * 100.0).round(),
            gaps_in: cfg.hyprland.gaps_in.unwrap_or(8),
            gaps_out: cfg.hyprland.gaps_out.unwrap_or(10),
            border_size: cfg.hyprland.border_size.unwrap_or(2),
            border_hex1_draft: String::new(),
            border_hex2_draft: String::new(),
            border_angle: cfg.hyprland.active_border_angle.clamp(0, 360),
            blur_size: cfg.hyprland.blur_size.unwrap_or(6),
            blur_passes: cfg.hyprland.blur_passes.unwrap_or(2),
            blur_noise: cfg.hyprland.blur_noise.unwrap_or(0.0117),
            blur_contrast: cfg.hyprland.blur_contrast.unwrap_or(0.8916),
            blur_brightness: cfg.hyprland.blur_brightness.unwrap_or(1.0),
            active_opacity_pct: (cfg.hyprland.active_opacity.unwrap_or(0.95) * 100.0).round(),
            inactive_opacity_pct: (cfg.hyprland.inactive_opacity.unwrap_or(0.80) * 100.0).round(),
            device_sens_drafts: HashMap::new(),
            monitor_scale_drafts: HashMap::new(),
            screenshot_cmds: [
                cfg.tools.screenshot_region_cmd.clone(),
                cfg.tools.screenshot_monitor_cmd.clone(),
                cfg.tools.screenshot_full_cmd.clone(),
                cfg.tools.screenshot_ocr_cmd.clone(),
            ],
            color_picker_cmd: cfg.tools.color_picker_cmd.clone(),
            wallpaper_custom_cmd: cfg.tools.wallpaper_custom_cmd.clone(),
            clock_click_cmd: cfg.tools.clock_click_cmd.clone(),
            path_fields: [
                cfg.paths.wallpapers_dir.clone(),
                cfg.paths.plans_dir.clone(),
                cfg.paths.keybinds_file.clone(),
                cfg.paths.theme_conf_file.clone(),
                cfg.paths.rclone_default_remote.clone(),
                cfg.paths.source_repo_dir.clone(),
            ],
            clip_max_text_history: cfg.clipboard.max_text_history as f64,
            clip_max_image_history: cfg.clipboard.max_image_history as f64,
            clip_max_total_image_mb: cfg.clipboard.max_total_image_mb as f64,
        };
        st.sync_drafts_from_config(&cfg);
        st
    }

    fn bump_pulse(&mut self, id: &'static str) {
        let entry = self.action_pulse_gen.entry(id).or_insert(0);
        *entry = entry.wrapping_add(1).max(1);
    }

    fn pulse_gen(&self, id: &'static str) -> u64 {
        self.action_pulse_gen.get(id).copied().unwrap_or(0)
    }

    pub fn invalidate(&mut self) {
        self.in_flight = false;
        self.dragging_idx = None;
        self.drag_over_idx = None;
        self.gen = self.gen.wrapping_add(1);
    }

    fn sync_drafts_from_config(&mut self, cfg: &AppConfig) {
        self.font_scale_pct = (cfg.font_scale.clamp(0.75, 1.50) * 100.0).round();
        self.lock_cmd_draft = cfg.power.lock_cmd.clone();
        self.panel_width_draft = cfg.layout.panel_width.clamp(340, 560) as f64;
        self.rounding_pct = (cfg.hyprland.rounding_scale * 100.0).round();
        self.glass_pct = (cfg.hyprland.glass_opacity * 100.0).round();
        self.border_angle = cfg.hyprland.active_border_angle.clamp(0, 360);
        self.screenshot_cmds = [
            cfg.tools.screenshot_region_cmd.clone(),
            cfg.tools.screenshot_monitor_cmd.clone(),
            cfg.tools.screenshot_full_cmd.clone(),
            cfg.tools.screenshot_ocr_cmd.clone(),
        ];
        self.color_picker_cmd = cfg.tools.color_picker_cmd.clone();
        self.wallpaper_custom_cmd = cfg.tools.wallpaper_custom_cmd.clone();
        self.clock_click_cmd = cfg.tools.clock_click_cmd.clone();
        self.path_fields = [
            cfg.paths.wallpapers_dir.clone(),
            cfg.paths.plans_dir.clone(),
            cfg.paths.keybinds_file.clone(),
            cfg.paths.theme_conf_file.clone(),
            cfg.paths.rclone_default_remote.clone(),
            cfg.paths.source_repo_dir.clone(),
        ];
        self.clip_max_text_history = cfg.clipboard.max_text_history as f64;
        self.clip_max_image_history = cfg.clipboard.max_image_history as f64;
        self.clip_max_total_image_mb = cfg.clipboard.max_total_image_mb as f64;
        self.folder_drafts.clear();
        for (idx, item) in cfg.layout.sidebar_items.iter().enumerate() {
            if let Some(fname) = item.strip_prefix("folder:") {
                self.folder_drafts.insert(idx, fname.trim().to_string());
            }
        }
        let roles = ["accent", "accent2", "magenta", "selection", "fg_main", "bg_pill"];
        let palette = config::resolve_theme_colors(cfg);
        if !roles
            .iter()
            .any(|r| cfg.hyprland.active_border_color1.eq_ignore_ascii_case(r))
        {
            self.border_hex1_draft = format!(
                "#{}",
                config::resolve_border_color_hex(&cfg.hyprland.active_border_color1, &palette)
            );
        } else {
            self.border_hex1_draft.clear();
        }
        if !roles
            .iter()
            .any(|r| cfg.hyprland.active_border_color2.eq_ignore_ascii_case(r))
        {
            self.border_hex2_draft = format!(
                "#{}",
                config::resolve_border_color_hex(&cfg.hyprland.active_border_color2, &palette)
            );
        } else {
            self.border_hex2_draft.clear();
        }
    }

    pub fn trigger_refresh(&mut self) -> Task<SettingsMsg> {
        if self.in_flight {
            return Task::none();
        }
        self.in_flight = true;
        let gen = self.gen;
        let cfg = config::get();
        spawn_blocking_task(move || SettingsMsg::EnvLoaded {
            gen,
            fonts: config::list_installed_fonts()
                .into_iter()
                .map(|f| {
                    let interned = crate::style::intern_font_name(&f);
                    (f, interned)
                })
                .collect(),
            hypr: fetch_live_hypr_snapshot(&cfg),
        })
    }

    fn is_section_expanded(&self, key: &'static str, title: &str, keywords: &str) -> Option<bool> {
        let q = self.filter_query.trim();
        if q.is_empty() {
            Some(self.open_sections.contains(key))
        } else if section_matches_filter(q, key, title, keywords) {
            Some(true)
        } else {
            None
        }
    }

    pub fn update(&mut self, msg: SettingsMsg, ctx: &mut ModuleContext<'_>) -> Task<SettingsMsg> {
        match msg {
            SettingsMsg::Refresh => self.trigger_refresh(),
            SettingsMsg::EnvLoaded { gen, fonts, hypr } => {
                if gen != self.gen {
                    return Task::none();
                }
                self.in_flight = false;
                self.installed_fonts = fonts;
                self.gaps_in = hypr.gaps_in;
                self.gaps_out = hypr.gaps_out;
                self.border_size = hypr.border_size;
                self.blur_size = hypr.blur_size;
                self.blur_passes = hypr.blur_passes;
                self.blur_noise = hypr.blur_noise;
                self.blur_contrast = hypr.blur_contrast;
                self.blur_brightness = hypr.blur_brightness;
                self.active_opacity_pct = (hypr.active_opacity * 100.0).round();
                self.inactive_opacity_pct = (hypr.inactive_opacity * 100.0).round();
                for (name, dd) in &hypr.device_defaults {
                    self.device_sens_drafts.insert(name.clone(), dd.sensitivity);
                }
                for m in &hypr.hypr_monitors {
                    self.monitor_scale_drafts
                        .insert(m.name.clone(), m.scale.clamp(0.75, 2.50));
                }
                self.hypr = hypr;
                self.sync_drafts_from_config(&config::get());
                Task::none()
            }
            SettingsMsg::FilterChanged(q) => {
                self.filter_query = q;
                Task::none()
            }
            SettingsMsg::ToggleSection(key) => {
                ctx.play_sound("button_click");
                if !self.open_sections.remove(key) {
                    self.open_sections.insert(key);
                }
                Task::none()
            }
            SettingsMsg::OpenConfigFile => {
                ctx.play_sound("button_click");
                let _ = Command::new("xdg-open").arg(config::config_path()).spawn();
                Task::none()
            }
            SettingsMsg::ReloadConfigFile => {
                ctx.play_sound("button_click");
                let fresh = config::reload_from_disk();
                config::apply_hyprland_settings(&fresh.hyprland);
                config::notify_clipboard_config_changed(&fresh.clipboard);
                self.sync_drafts_from_config(&fresh);
                ctx.events.publish(CoreEvent::LayoutChanged);
                ctx.events.publish(CoreEvent::StyleReloaded);
                ctx.events.publish(CoreEvent::ThemeChanged);
                ctx.events.publish_custom("clipboard:config_changed", "");
                self.bump_pulse("reload_file");
                self.status_note = Some("Reloaded config.json & applied Hyprland settings.".to_string());
                self.trigger_refresh()
            }
            SettingsMsg::OpenSystemSection(_) => {
                // Handled by SystemTab::update
                Task::none()
            }

            // Font
            SettingsMsg::FontScaleChanged(pct) => {
                let clamped = pct.round().clamp(75.0, 150.0);
                self.font_scale_pct = clamped;
                config::update_in_memory(|c| c.font_scale = clamped / 100.0);
                Task::none()
            }
            SettingsMsg::FontScaleCommit => {
                config::flush_to_disk();
                ctx.events.publish(CoreEvent::LayoutChanged);
                ctx.events.publish(CoreEvent::StyleReloaded);
                self.status_note = Some(format!(
                    "Font scale applied ({}%).",
                    self.font_scale_pct as i32
                ));
                Task::none()
            }
            SettingsMsg::FontSearchChanged(q) => {
                self.font_search = q;
                Task::none()
            }
            SettingsMsg::SelectFont(fam) => {
                ctx.play_sound("button_click");
                config::update(|c| c.ui_font = fam.clone());
                ctx.events.publish(CoreEvent::StyleReloaded);
                self.status_note = Some(format!(
                    "UI font set to '{}' (Reload Dashboard to update default window font).",
                    fam
                ));
                Task::none()
            }
            SettingsMsg::ResetFontDefault => {
                ctx.play_sound("button_click");
                self.font_scale_pct = 100.0;
                config::update(|c| {
                    c.ui_font = "Josefin Sans".to_string();
                    c.font_scale = 1.0;
                });
                ctx.events.publish(CoreEvent::LayoutChanged);
                ctx.events.publish(CoreEvent::StyleReloaded);
                self.status_note = Some("Reset UI font to Josefin Sans (100%).".to_string());
                Task::none()
            }

            // Power
            SettingsMsg::SetPowerCount(n) => {
                ctx.play_sound("button_click");
                config::update(|c| c.power.count = n.clamp(1, 3));
                ctx.events.publish(CoreEvent::LayoutChanged);
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            SettingsMsg::SetPowerSlot(idx, val) => {
                ctx.play_sound("button_click");
                config::update(|c| {
                    if idx < 3 {
                        c.power.slots[idx] = val;
                    }
                });
                ctx.events.publish(CoreEvent::LayoutChanged);
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            SettingsMsg::TogglePowerMenuAction(key) => {
                ctx.play_sound("button_click");
                config::update(|c| match key {
                    "shutdown" => c.power.menu_shutdown = !c.power.menu_shutdown,
                    "reboot" => c.power.menu_reboot = !c.power.menu_reboot,
                    "logout" => c.power.menu_logout = !c.power.menu_logout,
                    "suspend" => c.power.menu_suspend = !c.power.menu_suspend,
                    "lock" => c.power.menu_lock = !c.power.menu_lock,
                    _ => {}
                });
                Task::none()
            }
            SettingsMsg::LockCmdChanged(val) => {
                self.lock_cmd_draft = val;
                Task::none()
            }
            SettingsMsg::SaveLockCmd => {
                ctx.play_sound("button_click");
                let cmd = self.lock_cmd_draft.trim().to_string();
                config::update(|c| c.power.lock_cmd = cmd);
                self.bump_pulse("save_lock_cmd");
                self.status_note = Some("Saved lock command.".to_string());
                Task::none()
            }

            // Layout & Behaviour
            SettingsMsg::SetLayoutSide(side) => {
                ctx.play_sound("button_click");
                config::update(|c| c.layout.side = side);
                ctx.events.publish(CoreEvent::LayoutChanged);
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            SettingsMsg::SetTriggerAlign(align) => {
                ctx.play_sound("button_click");
                config::update(|c| c.layout.trigger_align = align);
                ctx.events.publish(CoreEvent::LayoutChanged);
                Task::none()
            }
            SettingsMsg::SetTriggerSize(sz) => {
                ctx.play_sound("button_click");
                config::update(|c| c.layout.trigger_size = sz);
                ctx.events.publish(CoreEvent::LayoutChanged);
                Task::none()
            }
            SettingsMsg::SetTriggerHover(hov) => {
                ctx.play_sound("button_click");
                config::update(|c| c.layout.trigger_hover_open = hov);
                ctx.events.publish(CoreEvent::LayoutChanged);
                Task::none()
            }
            SettingsMsg::SetPinnedMonitor(mon) => {
                ctx.play_sound("button_click");
                config::update(|c| c.layout.pinned_monitor = mon);
                ctx.events.publish(CoreEvent::LayoutChanged);
                Task::none()
            }
            SettingsMsg::PanelWidthChanged(w) => {
                let v = w.round().clamp(340.0, 560.0);
                self.panel_width_draft = v;
                config::update_in_memory(|c| c.layout.panel_width = v as i32);
                ctx.events.publish(CoreEvent::LayoutChanged);
                Task::none()
            }
            SettingsMsg::PanelWidthCommit => {
                config::flush_to_disk();
                ctx.events.publish(CoreEvent::LayoutChanged);
                Task::none()
            }
            SettingsMsg::SetAnimDuration(ms) => {
                ctx.play_sound("button_click");
                config::update(|c| c.layout.anim_duration_ms = ms);
                ctx.events.publish(CoreEvent::LayoutChanged);
                Task::none()
            }
            SettingsMsg::SetDefaultTab(tab) => {
                ctx.play_sound("button_click");
                config::update(|c| c.layout.default_tab = tab);
                Task::none()
            }
            SettingsMsg::ToggleChrome(key) => {
                ctx.play_sound("button_click");
                config::update(|c| match key {
                    "top_bar" => c.layout.chrome.show_top_bar = !c.layout.chrome.show_top_bar,
                    "tray" => c.layout.chrome.show_tray = !c.layout.chrome.show_tray,
                    "status" => {
                        c.layout.chrome.show_status_strip = !c.layout.chrome.show_status_strip
                    }
                    "session" => {
                        c.layout.chrome.show_session_row = !c.layout.chrome.show_session_row
                    }
                    "power" => c.layout.chrome.show_power_row = !c.layout.chrome.show_power_row,
                    "weather" => c.layout.chrome.show_weather = !c.layout.chrome.show_weather,
                    "clock" => c.layout.chrome.show_clock = !c.layout.chrome.show_clock,
                    "reload" => c.layout.chrome.show_reload_btn = !c.layout.chrome.show_reload_btn,
                    "media_popout" => {
                        c.layout.chrome.show_media_popout = !c.layout.chrome.show_media_popout
                    }
                    _ => {}
                });
                ctx.events.publish(CoreEvent::LayoutChanged);
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }

            // Sidebar Tabs, Folders & Separators
            SettingsMsg::NewFolderNameChanged(v) => {
                self.new_folder_name = v;
                Task::none()
            }
            SettingsMsg::AddFolder => {
                ctx.play_sound("button_click");
                let raw = self.new_folder_name.clone();
                self.new_folder_name.clear();
                let updated = config::update(|c| {
                    add_folder_to_sidebar(&mut c.layout.sidebar_items, &raw);
                    config::sync_visible_tabs_from_sidebar(c);
                });
                self.sync_drafts_from_config(&updated);
                ctx.events.publish(CoreEvent::LayoutChanged);
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            SettingsMsg::AddSeparator => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| {
                    c.layout.sidebar_items.push("---".to_string());
                    config::sync_visible_tabs_from_sidebar(c);
                });
                self.sync_drafts_from_config(&updated);
                ctx.events.publish(CoreEvent::LayoutChanged);
                Task::none()
            }
            SettingsMsg::ResetSidebarDefault => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| {
                    c.layout.sidebar_items =
                        DEFAULT_SIDEBAR_ITEMS.iter().map(|s| s.to_string()).collect();
                    c.layout.collapsed_folders.clear();
                    config::sync_visible_tabs_from_sidebar(c);
                });
                self.sync_drafts_from_config(&updated);
                ctx.events.publish(CoreEvent::LayoutChanged);
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            SettingsMsg::LoadSidebarTab(id) => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| {
                    if !c.layout.sidebar_items.iter().any(|x| x == &id) {
                        c.layout.sidebar_items.push(id);
                    }
                    config::sync_visible_tabs_from_sidebar(c);
                });
                self.sync_drafts_from_config(&updated);
                ctx.events.publish(CoreEvent::LayoutChanged);
                Task::none()
            }
            SettingsMsg::UnloadSidebarTab(idx) => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| {
                    if idx < c.layout.sidebar_items.len() && c.layout.sidebar_items[idx] != "system"
                    {
                        c.layout.sidebar_items.remove(idx);
                    }
                    config::sync_visible_tabs_from_sidebar(c);
                });
                self.sync_drafts_from_config(&updated);
                ctx.events.publish(CoreEvent::LayoutChanged);
                Task::none()
            }
            SettingsMsg::RemoveSidebarSeparator(idx) => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| {
                    if idx < c.layout.sidebar_items.len() && c.layout.sidebar_items[idx] == "---" {
                        c.layout.sidebar_items.remove(idx);
                    }
                    config::sync_visible_tabs_from_sidebar(c);
                });
                self.sync_drafts_from_config(&updated);
                ctx.events.publish(CoreEvent::LayoutChanged);
                Task::none()
            }
            SettingsMsg::DeleteSidebarFolder(idx) => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| {
                    delete_folder_from_sidebar(
                        &mut c.layout.sidebar_items,
                        &mut c.layout.collapsed_folders,
                        idx,
                    );
                    config::sync_visible_tabs_from_sidebar(c);
                });
                self.sync_drafts_from_config(&updated);
                ctx.events.publish(CoreEvent::LayoutChanged);
                Task::none()
            }
            SettingsMsg::FolderDraftChanged(idx, name) => {
                self.folder_drafts.insert(idx, name);
                Task::none()
            }
            SettingsMsg::CommitFolderRename(idx) => {
                let Some(next_raw) = self.folder_drafts.get(&idx).cloned() else {
                    return Task::none();
                };
                let clean_name = next_raw.trim().to_string();
                if clean_name.is_empty() {
                    self.sync_drafts_from_config(&config::get());
                    return Task::none();
                }
                let mut changed = false;
                config::update(|c| {
                    if let Some(slot) = c.layout.sidebar_items.get_mut(idx) {
                        if let Some(prev_raw) = slot.strip_prefix("folder:") {
                            let prev = prev_raw.trim().to_string();
                            if prev != clean_name {
                                *slot = format!("folder:{}", clean_name);
                                for cf in &mut c.layout.collapsed_folders {
                                    if *cf == prev {
                                        *cf = clean_name.clone();
                                    }
                                }
                                changed = true;
                            }
                        }
                    }
                });
                if changed {
                    ctx.events.publish(CoreEvent::LayoutChanged);
                }
                Task::none()
            }
            SettingsMsg::MoveSidebarItem(idx, delta) => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| {
                    let len = c.layout.sidebar_items.len();
                    if idx < len {
                        let target = if delta < 0 {
                            idx.saturating_sub((-delta) as usize)
                        } else {
                            (idx + delta as usize).min(len.saturating_sub(1))
                        };
                        move_sidebar_item(&mut c.layout.sidebar_items, idx, target);
                    }
                    config::sync_visible_tabs_from_sidebar(c);
                });
                self.sync_drafts_from_config(&updated);
                ctx.events.publish(CoreEvent::LayoutChanged);
                Task::none()
            }
            SettingsMsg::SidebarDragStart(idx) => {
                self.dragging_idx = Some(idx);
                self.drag_over_idx = Some(idx);
                Task::none()
            }
            SettingsMsg::SidebarDragOver(idx) => {
                if self.dragging_idx.is_some() {
                    self.drag_over_idx = Some(idx);
                }
                Task::none()
            }
            SettingsMsg::SidebarDragDrop(dest) => {
                let src = self.dragging_idx.take();
                self.drag_over_idx = None;
                if let Some(src_idx) = src {
                    if src_idx != dest {
                        let updated = config::update(|c| {
                            move_sidebar_item(&mut c.layout.sidebar_items, src_idx, dest);
                            config::sync_visible_tabs_from_sidebar(c);
                        });
                        self.sync_drafts_from_config(&updated);
                        ctx.events.publish(CoreEvent::LayoutChanged);
                    }
                }
                Task::none()
            }
            SettingsMsg::SidebarDragCancel => {
                self.dragging_idx = None;
                self.drag_over_idx = None;
                Task::none()
            }

            // Theme Sharing
            SettingsMsg::CopyThemeJson => {
                ctx.play_sound("button_click");
                let json = config::export_theme_json();
                if let Ok(mut child) = Command::new("wl-copy").stdin(Stdio::piped()).spawn() {
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(json.as_bytes());
                    }
                    let _ = child.wait();
                }
                self.share_status = Some("Copied theme JSON to clipboard!".to_string());
                Task::none()
            }
            SettingsMsg::UseAutoTheme => {
                ctx.play_sound("button_click");
                config::update(|c| {
                    c.theme_preset = "auto".to_string();
                    c.custom_palette = None;
                });
                ctx.events.publish(CoreEvent::ThemeChanged);
                self.share_status = Some("Switched to Auto system palette.".to_string());
                Task::none()
            }
            SettingsMsg::ShareImportChanged(v) => {
                self.share_import_input = v;
                self.share_status = None;
                Task::none()
            }
            SettingsMsg::ImportThemeJson => {
                ctx.play_sound("button_click");
                match import_theme_json_or_def(&self.share_import_input) {
                    Ok(ImportedJsonKind::Shared) => {
                        self.share_import_input.clear();
                        self.share_status = Some("Imported & applied shared theme!".to_string());
                        self.sync_drafts_from_config(&config::get());
                        ctx.events.publish(CoreEvent::ThemeChanged);
                        ctx.events.publish(CoreEvent::StyleReloaded);
                    }
                    Ok(ImportedJsonKind::ThemeDefinition(name)) => {
                        self.share_import_input.clear();
                        self.share_status = Some(format!("Imported '{}' & applied to Dash!", name));
                        ctx.events.publish(CoreEvent::ThemeChanged);
                    }
                    Err(e) => {
                        self.share_status = Some(e);
                    }
                }
                Task::none()
            }

            // Hyprland & Appearance
            SettingsMsg::RoundingChanged(pct) => {
                let p = pct.round().clamp(0.0, 100.0);
                self.rounding_pct = p;
                let updated = config::update_in_memory(|c| c.hyprland.rounding_scale = p / 100.0);
                let px = config::hypr_rounding_px(&updated.hyprland);
                config::hypr_set_keyword("decoration:rounding", &px.to_string());
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            SettingsMsg::RoundingCommit => {
                config::flush_to_disk();
                Task::none()
            }
            SettingsMsg::GlassChanged(pct) => {
                let p = pct.round().clamp(35.0, 100.0);
                self.glass_pct = p;
                config::update_in_memory(|c| c.hyprland.glass_opacity = p / 100.0);
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            SettingsMsg::GlassCommit => {
                config::flush_to_disk();
                Task::none()
            }
            SettingsMsg::GapsInChanged(v) => {
                let val = v.round() as i32;
                self.gaps_in = val;
                config::update_in_memory(|c| c.hyprland.gaps_in = Some(val));
                config::hypr_set_keyword("general:gaps_in", &val.to_string());
                Task::none()
            }
            SettingsMsg::GapsInCommit => {
                config::flush_to_disk();
                Task::none()
            }
            SettingsMsg::GapsOutChanged(v) => {
                let val = v.round() as i32;
                self.gaps_out = val;
                config::update_in_memory(|c| c.hyprland.gaps_out = Some(val));
                config::hypr_set_keyword("general:gaps_out", &val.to_string());
                Task::none()
            }
            SettingsMsg::GapsOutCommit => {
                config::flush_to_disk();
                Task::none()
            }
            SettingsMsg::BorderSizeChanged(v) => {
                let val = v.round() as i32;
                self.border_size = val;
                config::update_in_memory(|c| c.hyprland.border_size = Some(val));
                config::hypr_set_keyword("general:border_size", &val.to_string());
                Task::none()
            }
            SettingsMsg::BorderSizeCommit => {
                config::flush_to_disk();
                Task::none()
            }
            SettingsMsg::SetBorderMode(mode) => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| c.hyprland.active_border_mode = mode.clone());
                if mode == "config" {
                    config::hypr_reload_preserving_overrides();
                } else {
                    config::apply_hyprland_border_config(&updated.hyprland);
                }
                Task::none()
            }
            SettingsMsg::SetBorderColor1(spec) => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| c.hyprland.active_border_color1 = spec);
                config::apply_hyprland_border_config(&updated.hyprland);
                self.sync_drafts_from_config(&updated);
                Task::none()
            }
            SettingsMsg::SetBorderColor2(spec) => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| c.hyprland.active_border_color2 = spec);
                config::apply_hyprland_border_config(&updated.hyprland);
                self.sync_drafts_from_config(&updated);
                Task::none()
            }
            SettingsMsg::BorderHex1Changed(v) => {
                self.border_hex1_draft = v;
                Task::none()
            }
            SettingsMsg::BorderHex2Changed(v) => {
                self.border_hex2_draft = v;
                Task::none()
            }
            SettingsMsg::ApplyBorderHex1 => {
                let clean = self.border_hex1_draft.trim().trim_start_matches('#');
                if clean.len() == 6 && clean.chars().all(|c| c.is_ascii_hexdigit()) {
                    let spec = format!("#{}", clean.to_ascii_lowercase());
                    let updated = config::update(|c| c.hyprland.active_border_color1 = spec);
                    config::apply_hyprland_border_config(&updated.hyprland);
                }
                Task::none()
            }
            SettingsMsg::ApplyBorderHex2 => {
                let clean = self.border_hex2_draft.trim().trim_start_matches('#');
                if clean.len() == 6 && clean.chars().all(|c| c.is_ascii_hexdigit()) {
                    let spec = format!("#{}", clean.to_ascii_lowercase());
                    let updated = config::update(|c| c.hyprland.active_border_color2 = spec);
                    config::apply_hyprland_border_config(&updated.hyprland);
                }
                Task::none()
            }
            SettingsMsg::BorderAngleChanged(deg) => {
                let d = ((deg / 5.0).round() as i32 * 5).clamp(0, 360);
                self.border_angle = d;
                let updated = config::update_in_memory(|c| c.hyprland.active_border_angle = d);
                config::apply_hyprland_border_config(&updated.hyprland);
                Task::none()
            }
            SettingsMsg::BorderAngleCommit => {
                config::flush_to_disk();
                Task::none()
            }
            SettingsMsg::ToggleHyprBlur => {
                ctx.play_sound("button_click");
                let next = !self.hypr.blur_enabled;
                self.hypr.blur_enabled = next;
                config::update(|c| c.hyprland.blur_enabled = Some(next));
                config::hypr_set_keyword(
                    "decoration:blur:enabled",
                    if next { "true" } else { "false" },
                );
                Task::none()
            }
            SettingsMsg::BlurSizeChanged(v) => {
                let val = v.round() as i32;
                self.blur_size = val;
                config::update_in_memory(|c| c.hyprland.blur_size = Some(val));
                config::hypr_set_keyword("decoration:blur:size", &val.to_string());
                Task::none()
            }
            SettingsMsg::BlurSizeCommit => {
                config::flush_to_disk();
                Task::none()
            }
            SettingsMsg::BlurPassesChanged(v) => {
                let val = v.round() as i32;
                self.blur_passes = val;
                config::update_in_memory(|c| c.hyprland.blur_passes = Some(val));
                config::hypr_set_keyword("decoration:blur:passes", &val.to_string());
                Task::none()
            }
            SettingsMsg::BlurPassesCommit => {
                config::flush_to_disk();
                Task::none()
            }
            SettingsMsg::ToggleBlurXray => {
                ctx.play_sound("button_click");
                let next = !self.hypr.blur_xray;
                self.hypr.blur_xray = next;
                config::update(|c| c.hyprland.blur_xray = Some(next));
                config::hypr_set_keyword(
                    "decoration:blur:xray",
                    if next { "true" } else { "false" },
                );
                Task::none()
            }
            SettingsMsg::ToggleBlurProportional => {
                ctx.play_sound("button_click");
                let next = !self.hypr.blur_proportional;
                self.hypr.blur_proportional = next;
                config::update(|c| {
                    c.hyprland.blur_proportional = Some(next);
                    c.hyprland.blur_shader_blend = Some(next);
                });
                let bstr = if next { "true" } else { "false" };
                config::hypr_set_keyword("render:use_shader_blur_blend", bstr);
                config::hypr_set_keyword("decoration:blur:proportional", bstr);
                Task::none()
            }
            SettingsMsg::BlurNoiseChanged(v) => {
                let val = v.clamp(0.0, 1.0);
                self.blur_noise = val;
                config::update_in_memory(|c| c.hyprland.blur_noise = Some(val));
                config::hypr_set_keyword("decoration:blur:noise", &format!("{:.4}", val));
                Task::none()
            }
            SettingsMsg::BlurNoiseCommit => {
                config::flush_to_disk();
                Task::none()
            }
            SettingsMsg::BlurContrastChanged(v) => {
                let val = v.clamp(0.0, 2.0);
                self.blur_contrast = val;
                config::update_in_memory(|c| c.hyprland.blur_contrast = Some(val));
                config::hypr_set_keyword("decoration:blur:contrast", &format!("{:.4}", val));
                Task::none()
            }
            SettingsMsg::BlurContrastCommit => {
                config::flush_to_disk();
                Task::none()
            }
            SettingsMsg::BlurBrightnessChanged(v) => {
                let val = v.clamp(0.0, 2.0);
                self.blur_brightness = val;
                config::update_in_memory(|c| c.hyprland.blur_brightness = Some(val));
                config::hypr_set_keyword("decoration:blur:brightness", &format!("{:.4}", val));
                Task::none()
            }
            SettingsMsg::BlurBrightnessCommit => {
                config::flush_to_disk();
                Task::none()
            }
            SettingsMsg::DeviceSensChanged(name, v) => {
                let val = ((v * 20.0).round() / 20.0).clamp(-1.0, 1.0);
                self.device_sens_drafts.insert(name.clone(), val);
                config::update_in_memory(|c| {
                    c.hyprland
                        .input_devices
                        .entry(name)
                        .or_default()
                        .sensitivity = Some(val);
                });
                Task::none()
            }
            SettingsMsg::DeviceSensCommit(name) => {
                let val = self.device_sens_drafts.get(&name).copied().unwrap_or(0.0);
                config::hypr_set_device_option(
                    &name,
                    "sensitivity",
                    "sensitivity",
                    &format!("{:.2}", val),
                );
                config::flush_to_disk();
                Task::none()
            }
            SettingsMsg::SetDeviceAccel(name, profile) => {
                ctx.play_sound("button_click");
                let val = if profile == "default" {
                    String::new()
                } else {
                    profile.clone()
                };
                if let Some(dd) = self.hypr.device_defaults.get_mut(&name) {
                    dd.accel_profile = profile;
                }
                config::update(|c| {
                    c.hyprland
                        .input_devices
                        .entry(name.clone())
                        .or_default()
                        .accel_profile = Some(val.clone());
                });
                config::hypr_set_device_option(&name, "accel_profile", "accel_profile", &val);
                Task::none()
            }
            SettingsMsg::ToggleDeviceBool {
                device,
                option,
                lua_option,
            } => {
                ctx.play_sound("button_click");
                let mut next = false;
                if let Some(dd) = self.hypr.device_defaults.get_mut(&device) {
                    let slot = match option {
                        "natural_scroll" => &mut dd.natural_scroll,
                        "tap-to-click" => &mut dd.tap_to_click,
                        _ => &mut dd.disable_while_typing,
                    };
                    *slot = !*slot;
                    next = *slot;
                }
                config::update(|c| {
                    let settings = c.hyprland.input_devices.entry(device.clone()).or_default();
                    match option {
                        "natural_scroll" => settings.natural_scroll = Some(next),
                        "tap-to-click" => settings.tap_to_click = Some(next),
                        _ => settings.disable_while_typing = Some(next),
                    }
                });
                config::hypr_set_device_option(
                    &device,
                    option,
                    lua_option,
                    if next { "true" } else { "false" },
                );
                Task::none()
            }
            SettingsMsg::ActiveOpacityChanged(pct) => {
                let p = pct.round().clamp(50.0, 100.0);
                self.active_opacity_pct = p;
                let f = p / 100.0;
                config::update_in_memory(|c| c.hyprland.active_opacity = Some(f));
                config::hypr_set_keyword("decoration:active_opacity", &format!("{:.2}", f));
                Task::none()
            }
            SettingsMsg::ActiveOpacityCommit => {
                config::flush_to_disk();
                Task::none()
            }
            SettingsMsg::InactiveOpacityChanged(pct) => {
                let p = pct.round().clamp(30.0, 100.0);
                self.inactive_opacity_pct = p;
                let f = p / 100.0;
                config::update_in_memory(|c| c.hyprland.inactive_opacity = Some(f));
                config::hypr_set_keyword("decoration:inactive_opacity", &format!("{:.2}", f));
                Task::none()
            }
            SettingsMsg::InactiveOpacityCommit => {
                config::flush_to_disk();
                Task::none()
            }
            SettingsMsg::MonitorScaleChanged(name, v) => {
                let s = ((v * 100.0).round() / 100.0).clamp(0.75, 2.50);
                self.monitor_scale_drafts.insert(name, s);
                Task::none()
            }
            SettingsMsg::MonitorScaleCommit(name, raw) => {
                ctx.play_sound("button_click");
                let s = ((raw.clamp(0.5, 3.0)) * 100.0).round() / 100.0;
                self.monitor_scale_drafts
                    .insert(name.clone(), s.clamp(0.75, 2.50));
                config::update(|c| {
                    c.hyprland.monitor_scales.insert(name.clone(), s);
                });
                config::hypr_set_monitor_scale(&name, s);
                ctx.events.publish(CoreEvent::MonitorChanged);
                ctx.events.publish(CoreEvent::LayoutChanged);
                self.trigger_refresh()
            }
            SettingsMsg::ToggleHyprStartup => {
                ctx.play_sound("button_click");
                config::update(|c| c.hyprland.apply_on_startup = !c.hyprland.apply_on_startup);
                Task::none()
            }
            SettingsMsg::RecalibrateMaxRounding => {
                ctx.play_sound("button_click");
                let _ = Command::new("hyprctl").arg("reload").status();
                let detected = config::hypr_get_option_i32("decoration:rounding")
                    .filter(|&r| r > 0)
                    .unwrap_or(20);
                let updated = config::update(|c| {
                    c.hyprland.hypr_max_rounding = detected;
                    c.hyprland.rounding_scale = 1.0;
                });
                self.sync_drafts_from_config(&updated);
                ctx.events.publish(CoreEvent::StyleReloaded);
                self.status_note = Some(format!("Calibrated max rounding: {}px", detected));
                Task::none()
            }
            SettingsMsg::ResetHyprland => {
                ctx.play_sound("button_click");
                let _ = Command::new("hyprctl").arg("reload").status();
                let detected = config::hypr_get_option_i32("decoration:rounding")
                    .filter(|&r| r > 0)
                    .unwrap_or(20);
                let updated = config::update(|c| {
                    c.hyprland.rounding_scale = 1.0;
                    c.hyprland.hypr_max_rounding = detected;
                    c.hyprland.glass_opacity = 0.65;
                    c.hyprland.gaps_in = None;
                    c.hyprland.gaps_out = None;
                    c.hyprland.border_size = None;
                    c.hyprland.active_border_mode = "config".to_string();
                    c.hyprland.active_border_color1 = "accent".to_string();
                    c.hyprland.active_border_color2 = "accent2".to_string();
                    c.hyprland.active_border_angle = 45;
                    c.hyprland.blur_enabled = None;
                    c.hyprland.blur_size = None;
                    c.hyprland.blur_passes = None;
                    c.hyprland.active_opacity = None;
                    c.hyprland.inactive_opacity = None;
                    c.hyprland.monitor_scales.clear();
                });
                self.sync_drafts_from_config(&updated);
                ctx.events.publish(CoreEvent::StyleReloaded);
                ctx.events.publish(CoreEvent::LayoutChanged);
                self.status_note = Some("Reset Hyprland tweaks to config defaults.".to_string());
                self.trigger_refresh()
            }

            // Apps & Backends
            SettingsMsg::SetScreenshotTool(tool) => {
                ctx.play_sound("button_click");
                config::update(|c| c.tools.screenshot_tool = tool);
                Task::none()
            }
            SettingsMsg::ScreenshotCmdChanged(idx, v) => {
                if idx < 4 {
                    self.screenshot_cmds[idx] = v;
                }
                Task::none()
            }
            SettingsMsg::SaveScreenshotCmds => {
                ctx.play_sound("button_click");
                let cmds = self.screenshot_cmds.clone();
                config::update(|c| {
                    c.tools.screenshot_region_cmd = cmds[0].clone();
                    c.tools.screenshot_monitor_cmd = cmds[1].clone();
                    c.tools.screenshot_full_cmd = cmds[2].clone();
                    c.tools.screenshot_ocr_cmd = cmds[3].clone();
                });
                self.bump_pulse("save_screenshot_cmds");
                self.status_note = Some("Saved custom screenshot commands.".to_string());
                Task::none()
            }
            SettingsMsg::SetColorPickerTool(tool) => {
                ctx.play_sound("button_click");
                config::update(|c| c.tools.color_picker_tool = tool);
                Task::none()
            }
            SettingsMsg::ColorPickerCmdChanged(v) => {
                self.color_picker_cmd = v;
                Task::none()
            }
            SettingsMsg::SaveColorPickerCmd => {
                ctx.play_sound("button_click");
                let cmd = self.color_picker_cmd.clone();
                config::update(|c| c.tools.color_picker_cmd = cmd);
                self.bump_pulse("save_color_picker_cmd");
                self.status_note = Some("Saved color picker command.".to_string());
                Task::none()
            }
            SettingsMsg::SetWallpaperBackend(b) => {
                ctx.play_sound("button_click");
                config::update(|c| c.tools.wallpaper_backend = b);
                Task::none()
            }
            SettingsMsg::WallpaperCmdChanged(v) => {
                self.wallpaper_custom_cmd = v;
                Task::none()
            }
            SettingsMsg::SaveWallpaperCmd => {
                ctx.play_sound("button_click");
                let cmd = self.wallpaper_custom_cmd.clone();
                config::update(|c| c.tools.wallpaper_custom_cmd = cmd);
                self.bump_pulse("save_wallpaper_cmd");
                self.status_note = Some("Saved custom wallpaper command.".to_string());
                Task::none()
            }
            SettingsMsg::SetNotifDaemon(d) => {
                ctx.play_sound("button_click");
                config::update(|c| c.tools.notification_daemon = d);
                crate::surfaces::notifications::sync_daemon_from_config();
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            SettingsMsg::SetNotifCorner(corner) => {
                ctx.play_sound("button_click");
                config::update(|c| c.notifications.corner = corner);
                crate::surfaces::notifications::sync_daemon_from_config();
                Task::none()
            }
            SettingsMsg::SetNotifTimeout(ms) => {
                ctx.play_sound("button_click");
                config::update(|c| c.notifications.default_timeout_ms = ms);
                Task::none()
            }
            SettingsMsg::SetNotifPlaySounds(on) => {
                ctx.play_sound("button_click");
                config::update(|c| c.notifications.play_sounds = on);
                Task::none()
            }
            SettingsMsg::SetNotifOtpCopy(on) => {
                ctx.play_sound("button_click");
                config::update(|c| c.notifications.show_otp_copy = on);
                Task::none()
            }
            SettingsMsg::SendTestNotif => {
                ctx.play_sound("button_click");
                crate::surfaces::notifications::send_test_notification();
                Task::none()
            }
            SettingsMsg::OpenNotifCenter => {
                ctx.play_sound("button_click");
                crate::surfaces::notifications::request_toggle_center();
                Task::none()
            }
            SettingsMsg::SetClockClickMode(m) => {
                ctx.play_sound("button_click");
                config::update(|c| c.tools.clock_click_mode = m);
                Task::none()
            }
            SettingsMsg::ClockClickCmdChanged(v) => {
                self.clock_click_cmd = v;
                Task::none()
            }
            SettingsMsg::SaveClockClickCmd => {
                ctx.play_sound("button_click");
                let cmd = self.clock_click_cmd.clone();
                config::update(|c| c.tools.clock_click_cmd = cmd);
                self.bump_pulse("save_clock_click_cmd");
                self.status_note = Some("Saved clock click command.".to_string());
                Task::none()
            }
            SettingsMsg::SetHyprDispatchMode(val) => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| {
                    c.tools.hypr_dispatch_mode = val;
                    let target_lua = match c.tools.hypr_dispatch_mode.as_str() {
                        "hyprlua" => true,
                        "classic" => false,
                        _ => config::has_hyprlua_config(),
                    };
                    let ext = config::expand_path(&c.paths.keybinds_file)
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.to_ascii_lowercase());
                    let is_conf = ext.as_deref() == Some("conf");
                    let is_lua = ext.as_deref() == Some("lua");
                    if target_lua && (c.paths.keybinds_file.trim().is_empty() || is_conf) {
                        c.paths.keybinds_file = config::detect_default_keybinds_file_for(true);
                    } else if !target_lua && (c.paths.keybinds_file.trim().is_empty() || is_lua) {
                        c.paths.keybinds_file = config::detect_default_keybinds_file_for(false);
                    }
                });
                self.sync_drafts_from_config(&updated);
                Task::none()
            }
            SettingsMsg::SetPolkitAgent(enabled) => {
                ctx.play_sound("button_click");
                config::update(|c| c.tools.polkit_agent = enabled);
                crate::surfaces::polkit::set_enabled(enabled);
                Task::none()
            }
            SettingsMsg::RetryPolkit => {
                ctx.play_sound("button_click");
                crate::surfaces::polkit::retry_registration();
                Task::none()
            }

            // Paths
            SettingsMsg::PathFieldChanged(idx, v) => {
                if idx < 6 {
                    self.path_fields[idx] = v;
                }
                Task::none()
            }
            SettingsMsg::SavePaths => {
                ctx.play_sound("button_click");
                let pf = self.path_fields.clone();
                config::update(|c| {
                    c.paths.wallpapers_dir = pf[0].trim().to_string();
                    c.paths.plans_dir = pf[1].trim().to_string();
                    c.paths.keybinds_file = pf[2].trim().to_string();
                    c.paths.theme_conf_file = pf[3].trim().to_string();
                    c.paths.rclone_default_remote = pf[4].trim().to_string();
                    c.paths.source_repo_dir = pf[5].trim().to_string();
                });
                ctx.events.publish(CoreEvent::ThemeChanged);
                self.bump_pulse("save_paths");
                self.status_note = Some("Saved paths!".to_string());
                Task::none()
            }

            // Clipboard Storage & Limits
            SettingsMsg::SetClipboardHistoryMode(mode) => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| c.clipboard.history_storage_mode = mode);
                config::notify_clipboard_config_changed(&updated.clipboard);
                ctx.events.publish_custom("clipboard:config_changed", "");
                self.status_note = Some(format!(
                    "Clipboard history storage set to {}.",
                    mode.label()
                ));
                Task::none()
            }
            SettingsMsg::SetClipboardPinsMode(mode) => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| c.clipboard.pins_storage_mode = mode);
                config::notify_clipboard_config_changed(&updated.clipboard);
                ctx.events.publish_custom("clipboard:config_changed", "");
                self.status_note = Some(format!(
                    "Clipboard pins storage set to {}.",
                    mode.label()
                ));
                Task::none()
            }
            SettingsMsg::ClipMaxTextHistoryChanged(v) => {
                self.clip_max_text_history = v.round().clamp(10.0, 1000.0);
                Task::none()
            }
            SettingsMsg::ClipMaxTextHistoryCommit => {
                let val = self.clip_max_text_history.round().clamp(10.0, 1000.0) as usize;
                let updated = config::update(|c| c.clipboard.max_text_history = val);
                config::notify_clipboard_config_changed(&updated.clipboard);
                ctx.events.publish_custom("clipboard:config_changed", "");
                self.status_note = Some(format!("Clipboard text limit set to {} items.", val));
                Task::none()
            }
            SettingsMsg::SetClipMaxTextKb(kb) => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| c.clipboard.max_text_kb = kb);
                config::notify_clipboard_config_changed(&updated.clipboard);
                ctx.events.publish_custom("clipboard:config_changed", "");
                self.status_note = Some(format!(
                    "Max clipboard text entry size set to {}.",
                    if kb >= 1024 {
                        format!("{} MB", kb / 1024)
                    } else {
                        format!("{} KB", kb)
                    }
                ));
                Task::none()
            }
            SettingsMsg::ClipMaxImageHistoryChanged(v) => {
                self.clip_max_image_history = v.round().clamp(0.0, 64.0);
                Task::none()
            }
            SettingsMsg::ClipMaxImageHistoryCommit => {
                let val = self.clip_max_image_history.round().clamp(0.0, 64.0) as usize;
                let updated = config::update(|c| c.clipboard.max_image_history = val);
                config::notify_clipboard_config_changed(&updated.clipboard);
                ctx.events.publish_custom("clipboard:config_changed", "");
                self.status_note = Some(if val == 0 {
                    "Clipboard image history disabled.".to_string()
                } else {
                    format!("Clipboard image limit set to {} images.", val)
                });
                Task::none()
            }
            SettingsMsg::SetClipMaxImageMb(mb) => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| c.clipboard.max_image_mb = mb);
                self.clip_max_total_image_mb = updated.clipboard.max_total_image_mb as f64;
                config::notify_clipboard_config_changed(&updated.clipboard);
                ctx.events.publish_custom("clipboard:config_changed", "");
                self.status_note = Some(format!("Max clipboard PNG size set to {} MB.", mb));
                Task::none()
            }
            SettingsMsg::ClipMaxTotalImageMbChanged(v) => {
                let min_mb = config::get().clipboard.max_image_mb.max(8) as f64;
                self.clip_max_total_image_mb = v.round().clamp(min_mb, 256.0);
                Task::none()
            }
            SettingsMsg::ClipMaxTotalImageMbCommit => {
                let val = self.clip_max_total_image_mb.round().clamp(8.0, 256.0) as usize;
                let updated = config::update(|c| c.clipboard.max_total_image_mb = val);
                self.clip_max_total_image_mb = updated.clipboard.max_total_image_mb as f64;
                config::notify_clipboard_config_changed(&updated.clipboard);
                ctx.events.publish_custom("clipboard:config_changed", "");
                self.status_note = Some(format!(
                    "Clipboard total image budget set to {} MB.",
                    updated.clipboard.max_total_image_mb
                ));
                Task::none()
            }
            SettingsMsg::ResetClipboardSettings => {
                ctx.play_sound("button_click");
                let defaults = ClipboardConfig::default();
                let updated = config::update(|c| c.clipboard = defaults.clone());
                self.clip_max_text_history = updated.clipboard.max_text_history as f64;
                self.clip_max_image_history = updated.clipboard.max_image_history as f64;
                self.clip_max_total_image_mb = updated.clipboard.max_total_image_mb as f64;
                config::notify_clipboard_config_changed(&updated.clipboard);
                ctx.events.publish_custom("clipboard:config_changed", "");
                self.bump_pulse("reset_clipboard");
                self.status_note = Some("Reset clipboard storage settings to defaults.".to_string());
                Task::none()
            }
        }
    }

    pub fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, SettingsMsg> {
        let cfg = config::get();
        let cfg_path_str = config::config_path().to_string_lossy().to_string();

        let mut col = column![
            search_bar(
                tokens,
                "Filter settings (blur, font, folder, power, paths)...",
                &self.filter_query,
                None,
                SettingsMsg::FilterChanged,
                None,
            ),
            sys_card(
                tokens,
                column![
                    subnote(tokens, &cfg_path_str),
                    row![
                        plan_fmt_btn(
                            tokens,
                            text("Open config.json").size(tokens.fs(11.0)),
                            false,
                            SettingsMsg::OpenConfigFile,
                        )
                        .width(Length::Fill),
                        confirm_pulse(
                            plan_fmt_btn(
                                tokens,
                                text("Reload File").size(tokens.fs(11.0)),
                                false,
                                SettingsMsg::ReloadConfigFile,
                            )
                            .width(Length::Fill),
                            self.pulse_gen("reload_file"),
                            tokens.contrast_accent2(),
                        )
                        .key("reload_file")
                        .radius(tokens.button_radius),
                    ]
                    .spacing(6),
                ]
                .spacing(6),
            ),
        ]
        .spacing(8);

        if let Some(ref note) = self.status_note {
            col = col.push(sys_card(
                tokens,
                text(note).size(tokens.fs(11.0)).color(tokens.accent2(0.95)),
            ));
        }

        // 1. STYLING & SOUNDS shortcut
        let styles = config::list_styles();
        let cur_style_name = styles
            .iter()
            .find(|s| s.key == cfg.button_style)
            .map(|s| s.name.as_str())
            .unwrap_or(cfg.button_style.as_str());
        let sound_sum = if !cfg.sounds_enabled {
            "Sounds OFF".to_string()
        } else if let Some(sk) = sounds::active_sound_style_key(&cfg) {
            let link_tag = if cfg.sound_unlinked {
                "Unlinked"
            } else {
                "Linked"
            };
            format!(
                "{} ({}) · {}%",
                sk,
                link_tag,
                (cfg.sound_volume * 100.0).round() as i32
            )
        } else {
            "Silent".to_string()
        };
        col = self.push_collapsible(
            col,
            tokens,
            "buttons",
            "STYLING & SOUNDS",
            cur_style_name,
            "css style packages image assets sound volume ui sounds layout shader",
            || {
                sys_card(
                    tokens,
                    column![
                        subnote(
                            tokens,
                            format!(
                                "CSS style packages, image assets, sound volume, and event-bound UI sounds live under System → Styling.\nActive style: {}  ·  Audio: {}",
                                cur_style_name, sound_sum
                            ),
                        ),
                        primary_btn(
                            tokens,
                            "Open Styling (CSS & Sounds) →",
                            SettingsMsg::OpenSystemSection(SystemSection::Styling),
                        )
                        .width(Length::Fill),
                    ]
                    .spacing(8),
                )
                .into()
            },
        );

        // 2. UI FONT
        let font_summary = format!("{} · {}%", cfg.ui_font, self.font_scale_pct as i32);
        col = self.push_collapsible(
            col,
            tokens,
            "font",
            "UI FONT",
            &font_summary,
            "font scale josefin sans installed fonts typography size",
            || self.view_font_section(tokens, &cfg),
        );

        // 3. POWER BUTTONS
        let pwr_count = cfg.power.count.clamp(1, 3);
        let pwr_sum = format!("{} btn{}", pwr_count, if pwr_count == 1 { "" } else { "s" });
        col = self.push_collapsible(
            col,
            tokens,
            "power",
            "POWER BUTTONS",
            &pwr_sum,
            "power shutdown reboot logout suspend lock dropdown menu hyprlock",
            || self.view_power_section(tokens, &cfg),
        );

        // 4. LAYOUT & BEHAVIOUR
        let active_layout = layout::current_spec();
        let layout_sum = if active_layout.is_classic_sidebar {
            format!("{} · {}px", cfg.layout.side, cfg.layout.panel_width)
        } else {
            active_layout.name.clone()
        };
        col = self.push_collapsible(
            col,
            tokens,
            "layout",
            "LAYOUT & BEHAVIOUR",
            &layout_sum,
            "sidebar anchor edge trigger hover monitor pinning panel width animation speed default startup tab chrome widgets",
            || self.view_layout_section(tokens, &cfg, &active_layout),
        );

        // 5. SIDEBAR TABS
        let compiled_tabs: Vec<_> = crate::modules_gen::all_modules()
            .into_iter()
            .filter(|m| m.kind == ModuleKind::Tab)
            .collect();
        let loaded_tab_count = cfg
            .layout
            .sidebar_items
            .iter()
            .filter(|it| config::is_sidebar_tab_id(it) && compiled_tabs.iter().any(|m| m.id == it.as_str()))
            .count();
        let tabs_sum = format!("{}/{}", loaded_tab_count, compiled_tabs.len());
        col = self.push_collapsible(
            col,
            tokens,
            "sidebar_tabs",
            "SIDEBAR TABS",
            &tabs_sum,
            "folder separator drag drop reorder unload loaded sidebar tabs",
            || self.view_sidebar_section(tokens, &cfg, &compiled_tabs),
        );

        // 6. THEME SHARING
        col = self.push_collapsible(
            col,
            tokens,
            "share",
            "THEME SHARING",
            "JSON",
            "copy theme json export import auto theme palette",
            || self.view_share_section(tokens),
        );

        // 7. HYPRLAND & APPEARANCE
        let hypr_sum = format!(
            "{}% · {}%",
            self.rounding_pct as i32, self.glass_pct as i32
        );
        col = self.push_collapsible(
            col,
            tokens,
            "hyprland",
            "HYPRLAND & APPEARANCE",
            &hypr_sum,
            "rounding glass opacity gaps border color gradient blur size passes xray proportional noise contrast brightness pointer touchpad sensitivity accel natural scroll tap monitor scale startup reset",
            || self.view_hyprland_section(tokens, &cfg),
        );

        // 8. APPS & BACKENDS
        col = self.push_collapsible(
            col,
            tokens,
            "apps",
            "APPS & BACKENDS",
            &cfg.tools.screenshot_tool,
            "screenshot lumine hyprshot grim color picker wallpaper swww awww hyprpaper notification swaync dunst mako native clock calendar hyprlua classic polkit",
            || self.view_apps_section(tokens, &cfg),
        );

        // 9. CLIPBOARD
        let clip_sum = format!(
            "{} · {} txt · {} img",
            cfg.clipboard.history_storage_mode.short_label(),
            cfg.clipboard.max_text_history,
            cfg.clipboard.max_image_history
        );
        col = self.push_collapsible(
            col,
            tokens,
            "clipboard",
            "CLIPBOARD",
            &clip_sum,
            "clipboard history pins storage ram safe ram debounce ssd limits images text memory cap",
            || self.view_clipboard_section(tokens, &cfg),
        );

        // 10. KEYBINDS & VIM
        let kbd_sum = if cfg.bindings.vim.enabled {
            "Vim ON"
        } else {
            "Hypr · Dash · Vim"
        };
        col = self.push_collapsible(
            col,
            tokens,
            "keybinds_link",
            "KEYBINDS & VIM",
            kbd_sum,
            "keybinds vim hotkeys esc tab jump cli",
            || {
                sys_card(
                    tokens,
                    column![
                        subnote(
                            tokens,
                            "Hyprland hotkeys, Esc / Ctrl+1..9 dashboard binds, --tab CLI shortcuts, and Vim Navigation all live under System → Keybinds.",
                        ),
                        primary_btn(
                            tokens,
                            "Open Unified Keybinds →",
                            SettingsMsg::OpenSystemSection(SystemSection::Keybinds),
                        )
                        .width(Length::Fill),
                    ]
                    .spacing(8),
                )
                .into()
            },
        );

        // 10. PATHS & DEFAULTS
        col = self.push_collapsible(
            col,
            tokens,
            "paths",
            "PATHS & DEFAULTS",
            "6 paths",
            "wallpapers directory plans keybinds theme conf rclone source repo",
            || self.view_paths_section(tokens),
        );

        col.width(Length::Fill).into()
    }

    fn push_collapsible<'a, F>(
        &'a self,
        col: iced::widget::Column<'a, SettingsMsg>,
        tokens: &'a StyleTokens,
        key: &'static str,
        title: &'a str,
        summary: &str,
        keywords: &'static str,
        build_body: F,
    ) -> iced::widget::Column<'a, SettingsMsg>
    where
        F: FnOnce() -> Element<'a, SettingsMsg>,
    {
        let Some(open) = self.is_section_expanded(key, title, keywords) else {
            return col;
        };

        let hdr = accordion_header_btn(
            tokens,
            open,
            title,
            summary,
            SettingsMsg::ToggleSection(key),
        );

        let mut section_col = column![hdr].spacing(8).width(Length::Fill);
        if open {
            section_col = section_col.push(build_body());
        }
        col.push(section_col)
    }

    fn view_font_section<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        cfg: &AppConfig,
    ) -> Element<'a, SettingsMsg> {
        let ql = self.font_search.trim().to_lowercase();
        let mut font_list = column![].spacing(4);
        let mut count = 0usize;
        for (fam, interned) in &self.installed_fonts {
            if !ql.is_empty() && !fam.to_lowercase().contains(&ql) {
                continue;
            }
            let is_cur = fam.eq_ignore_ascii_case(&cfg.ui_font);
            let title = if fam == "Josefin Sans" {
                "Josefin Sans (Bundled)".to_string()
            } else {
                fam.clone()
            };
            let font_btn = if is_cur {
                plan_fmt_btn(
                    tokens,
                    text(title)
                        .font(iced::Font::with_name(*interned))
                        .size(tokens.fs(12.0))
                        .width(Length::Fill),
                    true,
                    SettingsMsg::SelectFont(fam.clone()),
                )
                .align_x(Alignment::Start)
                .width(Length::Fill)
            } else {
                fav_item_btn(
                    tokens,
                    text(title)
                        .font(iced::Font::with_name(*interned))
                        .size(tokens.fs(12.0))
                        .width(Length::Fill),
                    false,
                    SettingsMsg::SelectFont(fam.clone()),
                )
                .width(Length::Fill)
            };
            font_list = font_list.push(font_btn);
            count += 1;
            if count >= 40 {
                break;
            }
        }
        if count == 0 {
            font_list = font_list.push(subnote(tokens, "No matching fonts"));
        }

        sys_card(
            tokens,
            column![
                row![
                    text("Font Scale (applies on release)")
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    score_badge(tokens, format!("{}%", self.font_scale_pct as i32)),
                ]
                .align_y(Alignment::Center),
                themed_slider_f64(tokens, 75.0..=150.0, self.font_scale_pct, SettingsMsg::FontScaleChanged)
                    .step(1.0)
                    .on_release(SettingsMsg::FontScaleCommit)
                    .width(Length::Fill),
                row![
                    themed_input(
                        tokens,
                        "Filter installed fonts...",
                        &self.font_search,
                        SettingsMsg::FontSearchChanged,
                    )
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("Default").size(tokens.fs(11.0)),
                        false,
                        SettingsMsg::ResetFontDefault,
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
                themed_scrollable(tokens, font_list)
                    .height(Length::Fixed(tokens.row_h(145.0).min(220.0)))
                    .width(Length::Fill),
            ]
            .spacing(7),
        )
        .into()
    }

    fn view_power_section<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        cfg: &AppConfig,
    ) -> Element<'a, SettingsMsg> {
        let pwr_count = cfg.power.count.clamp(1, 3);
        let mut pwr_col = column![
            subnote(tokens, "Number of Sidebar Power Buttons"),
            segmented_picker_row(
                tokens,
                vec![
                    ("1 Button".to_string(), pwr_count == 1, SettingsMsg::SetPowerCount(1)),
                    ("2 Buttons".to_string(), pwr_count == 2, SettingsMsg::SetPowerCount(2)),
                    ("3 Buttons".to_string(), pwr_count == 3, SettingsMsg::SetPowerCount(3)),
                ],
                11.0,
                5.0,
                true,
            ),
        ]
        .spacing(7);

        let slot_opts: &[(&str, &str)] = &[
            ("shutdown", " Shutdown"),
            ("reboot", "󰜉 Reboot"),
            ("logout", "󰍃 Log Out"),
            ("suspend", "󰤄 Suspend"),
            ("lock", "󰌾 Lock"),
            ("menu", " ▾ Dropdown"),
        ];

        let mut has_menu = false;
        for idx in 0..pwr_count {
            if cfg.power.slots[idx] == "menu" {
                has_menu = true;
            }
            pwr_col = pwr_col.push(subnote(tokens, format!("Button {} Action", idx + 1)));
            pwr_col = pwr_col.push(choice_grid(
                tokens,
                slot_opts,
                &cfg.power.slots[idx],
                3,
                move |v| SettingsMsg::SetPowerSlot(idx, v),
            ));
        }

        if has_menu {
            pwr_col = pwr_col.push(subnote(tokens, "Dropdown Menu Actions"));
            let menu_defs: &[(&'static str, &str, bool)] = &[
                ("shutdown", " Shutdown", cfg.power.menu_shutdown),
                ("reboot", "󰜉 Reboot", cfg.power.menu_reboot),
                ("logout", "󰍃 Log Out", cfg.power.menu_logout),
                ("suspend", "󰤄 Suspend", cfg.power.menu_suspend),
                ("lock", "󰌾 Lock", cfg.power.menu_lock),
            ];
            let mut mgrid = column![].spacing(5);
            for chunk in menu_defs.chunks(3) {
                let mut r = row![].spacing(5);
                for &(k, lbl, on) in chunk {
                    r = r.push(
                        plan_fmt_btn(
                            tokens,
                            text(lbl).size(tokens.fs(11.0)),
                            on,
                            SettingsMsg::TogglePowerMenuAction(k),
                        )
                        .width(Length::Fill),
                    );
                }
                for _ in chunk.len()..3 {
                    r = r.push(Space::new().width(Length::Fill));
                }
                mgrid = mgrid.push(r);
            }
            pwr_col = pwr_col.push(mgrid);
        }

        pwr_col = pwr_col
            .push(subnote(
                tokens,
                "Lock Command (blank = auto hyprlock / swaylock)",
            ))
            .push(
                row![
                    themed_input(
                        tokens,
                        "Auto-detect...",
                        &self.lock_cmd_draft,
                        SettingsMsg::LockCmdChanged,
                    )
                    .on_submit(SettingsMsg::SaveLockCmd)
                    .width(Length::Fill),
                    confirm_pulse(
                        plan_fmt_btn(
                            tokens,
                            text("Save").size(tokens.fs(11.0)),
                            false,
                            SettingsMsg::SaveLockCmd,
                        ),
                        self.pulse_gen("save_lock_cmd"),
                        tokens.contrast_accent2(),
                    )
                    .key("save_lock_cmd")
                    .radius(tokens.button_radius),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            );

        sys_card(tokens, pwr_col).into()
    }

    fn view_layout_section<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        cfg: &AppConfig,
        active_layout: &layout::LayoutSpec,
    ) -> Element<'a, SettingsMsg> {
        let is_classic = active_layout.is_classic_sidebar;
        let active_shell_title: Option<&'static str> = {
            let sid = cfg.active_shell.trim();
            if sid.is_empty() {
                None
            } else {
                crate::modules_gen::all_modules()
                    .into_iter()
                    .find(|m| m.kind == ModuleKind::Shell && m.id == sid)
                    .map(|m| m.title)
            }
        };
        let trigger_visible = is_classic
            || active_layout
                .blocks
                .get(&SlotId::Trigger)
                .is_none_or(|b| b.visible);

        let mut lay_col = column![].spacing(8);

        if let Some(shell_title) = active_shell_title {
            lay_col = lay_col.push(subnote(
                tokens,
                format!(
                    "Shell override active ('{}' via @dash-kind: shell): window geometry and layout are controlled by that module.",
                    shell_title
                ),
            ));
        } else if !is_classic {
            lay_col = lay_col.push(subnote(
                tokens,
                format!(
                    "Custom layout active ('{}'): anchor edge, trigger geometry, and panel width are defined by the .layout file (switch layouts in System → Styling).",
                    active_layout.name
                ),
            ));
        }

        if is_classic {
            lay_col = lay_col
                .push(subnote(tokens, "Sidebar Anchor Edge"))
                .push(choice_grid(
                    tokens,
                    &[("left", "Left Edge"), ("right", "Right Edge")],
                    &cfg.layout.side,
                    2,
                    SettingsMsg::SetLayoutSide,
                ))
                .push(subnote(tokens, "Edge Trigger Position"))
                .push(choice_grid(
                    tokens,
                    &[("top", "Top"), ("center", "Center"), ("bottom", "Bottom")],
                    &cfg.layout.trigger_align,
                    3,
                    SettingsMsg::SetTriggerAlign,
                ))
                .push(subnote(tokens, "Edge Trigger Size"))
                .push(choice_grid(
                    tokens,
                    &[("small", "Small"), ("medium", "Medium"), ("large", "Large")],
                    &cfg.layout.trigger_size,
                    3,
                    SettingsMsg::SetTriggerSize,
                ));
        }

        if trigger_visible {
            lay_col = lay_col
                .push(subnote(tokens, "Edge Trigger Activation"))
                .push(choice_grid(
                    tokens,
                    &[("click", "Click Only"), ("hover", "Hover to Open")],
                    if cfg.layout.trigger_hover_open {
                        "hover"
                    } else {
                        "click"
                    },
                    2,
                    |v| SettingsMsg::SetTriggerHover(v == "hover"),
                ));
        }

        // Monitor pinning
        let mut mon_opts: Vec<(String, String)> = vec![(String::new(), "Follow Active".to_string())];
        for m in &self.hypr.connected_monitors {
            mon_opts.push((m.clone(), m.clone()));
        }
        lay_col = lay_col.push(subnote(tokens, "Monitor Pinning"));
        let mut mon_grid = column![].spacing(5);
        for chunk in mon_opts.chunks(3) {
            let mut r = row![].spacing(5);
            for (val, lbl) in chunk {
                r = r.push(
                    plan_fmt_btn(
                        tokens,
                        text(lbl.clone()).size(tokens.fs(11.0)),
                        cfg.layout.pinned_monitor == *val,
                        SettingsMsg::SetPinnedMonitor(val.clone()),
                    )
                    .width(Length::Fill),
                );
            }
            for _ in chunk.len()..3 {
                r = r.push(Space::new().width(Length::Fill));
            }
            mon_grid = mon_grid.push(r);
        }
        lay_col = lay_col.push(mon_grid);

        if is_classic {
            lay_col = lay_col
                .push(
                    row![
                        text("Panel Width (applies on release)")
                            .size(tokens.fs(12.0))
                            .color(tokens.fg_main())
                            .width(Length::Fill),
                        score_badge(tokens, format!("{}px", self.panel_width_draft as i32)),
                    ]
                    .align_y(Alignment::Center),
                )
                .push(
                    themed_slider_f64(
                        tokens,
                        340.0..=560.0,
                        self.panel_width_draft,
                        SettingsMsg::PanelWidthChanged,
                    )
                    .step(4.0)
                    .on_release(SettingsMsg::PanelWidthCommit)
                    .width(Length::Fill),
                );
        }

        lay_col = lay_col
            .push(subnote(tokens, "Slide Animation Speed"))
            .push(choice_grid(
                tokens,
                &[
                    ("0", "0ms Instant"),
                    ("150", "150ms"),
                    ("250", "250ms"),
                    ("350", "350ms"),
                    ("500", "500ms"),
                ],
                &cfg.layout.anim_duration_ms.to_string(),
                3,
                |v| SettingsMsg::SetAnimDuration(v.parse().unwrap_or(350)),
            ));

        let tab_opts: Vec<(&'static str, &'static str)> = crate::modules_gen::all_modules()
            .into_iter()
            .filter(|m| m.kind == ModuleKind::Tab)
            .map(|m| (m.id, m.title))
            .collect();
        lay_col = lay_col
            .push(subnote(tokens, "Default Startup Tab"))
            .push(choice_grid(
                tokens,
                &tab_opts,
                &cfg.layout.default_tab,
                3,
                SettingsMsg::SetDefaultTab,
            ));

        // Chrome visibility toggles
        let slot_on = |sid: SlotId| -> bool {
            is_classic
                || active_layout
                    .blocks
                    .get(&sid)
                    .is_some_and(|b| b.visible)
        };
        let ch = &cfg.layout.chrome;
        let chrome_defs: &[(&'static str, &str, bool, Option<SlotId>)] = &[
            ("top_bar", "Top Bar", ch.show_top_bar, Some(SlotId::Workspaces)),
            ("tray", "Tray", ch.show_tray, Some(SlotId::Tray)),
            ("status", "Status", ch.show_status_strip, Some(SlotId::Tray)),
            ("session", "Session", ch.show_session_row, Some(SlotId::PowerRow)),
            ("power", "Power", ch.show_power_row, Some(SlotId::PowerRow)),
            ("weather", "Weather", ch.show_weather, Some(SlotId::Weather)),
            ("clock", "Clock", ch.show_clock, Some(SlotId::Weather)),
            ("reload", "Reload", ch.show_reload_btn, Some(SlotId::ReloadButton)),
            ("media_popout", "Media Popout", ch.show_media_popout, None),
        ];
        let visible_chrome: Vec<_> = chrome_defs
            .iter()
            .copied()
            .filter(|&(_, _, _, sid_opt)| sid_opt.is_none_or(slot_on))
            .collect();
        if !visible_chrome.is_empty() {
            lay_col = lay_col.push(subnote(tokens, "Chrome Widgets (Show / Hide)"));
            let mut ch_grid = column![].spacing(5);
            for chunk in visible_chrome.chunks(3) {
                let mut r = row![].spacing(5);
                for &(ckey, clbl, on, _) in chunk {
                    r = r.push(
                        plan_fmt_btn(
                            tokens,
                            text(clbl).size(tokens.fs(11.0)),
                            on,
                            SettingsMsg::ToggleChrome(ckey),
                        )
                        .width(Length::Fill),
                    );
                }
                for _ in chunk.len()..3 {
                    r = r.push(Space::new().width(Length::Fill));
                }
                ch_grid = ch_grid.push(r);
            }
            lay_col = lay_col.push(ch_grid);
        }

        sys_card(tokens, lay_col).into()
    }

    fn view_sidebar_section<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        cfg: &AppConfig,
        compiled_tabs: &[crate::core::module::ModuleDescriptor],
    ) -> Element<'a, SettingsMsg> {
        let mut left_col = column![subnote(tokens, "UNLOADED")].spacing(4);
        let mut unloaded_count = 0usize;
        for m in compiled_tabs {
            if !cfg.layout.sidebar_items.iter().any(|x| x == m.id) {
                unloaded_count += 1;
                left_col = left_col.push(
                    plan_fmt_btn(
                        tokens,
                        row![
                            text(m.title).size(tokens.fs(11.0)).width(Length::Fill),
                            text("→").size(tokens.fs(11.0)).color(tokens.accent2(0.95)),
                        ]
                        .align_y(Alignment::Center),
                        false,
                        SettingsMsg::LoadSidebarTab(m.id.to_string()),
                    )
                    .width(Length::Fill),
                );
            }
        }
        if unloaded_count == 0 {
            left_col = left_col.push(subnote(tokens, "All tabs loaded"));
        }

        let mut right_col = column![subnote(tokens, "LOADED (drag ⋮⋮)")].spacing(4);
        let total = cfg.layout.sidebar_items.len();
        let mut in_folder = false;
        for (idx, item) in cfg.layout.sidebar_items.iter().enumerate() {
            let is_sep = item == "---";
            let is_folder_end = item == "/folder";
            let folder_title = item.strip_prefix("folder:");

            if folder_title.is_some() {
                in_folder = true;
            } else if is_folder_end {
                in_folder = false;
            }

            let is_dragging = self.dragging_idx == Some(idx);
            let is_drop_target =
                self.dragging_idx.is_some() && self.drag_over_idx == Some(idx) && !is_dragging;

            let mut row_content = row![text("⋮⋮").size(tokens.fs(11.0)).color(tokens.fg_muted())]
                .spacing(4)
                .align_y(Alignment::Center);

            if let Some(raw_fname) = folder_title {
                let draft = self
                    .folder_drafts
                    .get(&idx)
                    .map(|s| s.as_str())
                    .unwrap_or_else(|| raw_fname.trim());
                row_content = row_content
                    .push(text("▾").size(tokens.fs(11.0)).color(tokens.accent2(0.95)))
                    .push(
                        themed_input(tokens, "Folder", draft, move |v| {
                            SettingsMsg::FolderDraftChanged(idx, v)
                        })
                        .on_submit(SettingsMsg::CommitFolderRename(idx))
                        .width(Length::Fill),
                    )
                    .push(line_del_btn(
                        tokens,
                        "✓",
                        SettingsMsg::CommitFolderRename(idx),
                    ))
                    .push(line_del_btn(
                        tokens,
                        "×",
                        SettingsMsg::DeleteSidebarFolder(idx),
                    ));
            } else if is_folder_end {
                row_content = row_content.push(
                    text("└─ End Folder")
                        .size(tokens.fs(11.0))
                        .color(tokens.fg_muted())
                        .width(Length::Fill),
                );
            } else if is_sep {
                row_content = row_content
                    .push(
                        container(Space::new().width(Length::Fill).height(1))
                            .width(Length::Fill)
                            .style(move |_| container::Style {
                                background: Some(Background::Color(Color::from_rgba(
                                    1.0, 1.0, 1.0, 0.25,
                                ))),
                                ..Default::default()
                            }),
                    )
                    .push(line_del_btn(
                        tokens,
                        "×",
                        SettingsMsg::RemoveSidebarSeparator(idx),
                    ));
            } else {
                let Some(m_desc) = compiled_tabs.iter().find(|m| m.id == item.as_str()) else {
                    continue;
                };
                let title = if in_folder {
                    format!("├ {}", m_desc.title)
                } else {
                    m_desc.title.to_string()
                };
                row_content = row_content.push(
                    text(title)
                        .size(tokens.fs(11.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                );
                if item != "system" {
                    row_content = row_content.push(line_del_btn(
                        tokens,
                        "←",
                        SettingsMsg::UnloadSidebarTab(idx),
                    ));
                }
            }

            if idx > 0 {
                row_content = row_content.push(line_del_btn(
                    tokens,
                    "▲",
                    SettingsMsg::MoveSidebarItem(idx, -1),
                ));
            }
            if idx + 1 < total {
                row_content = row_content.push(line_del_btn(
                    tokens,
                    "▼",
                    SettingsMsg::MoveSidebarItem(idx, 1),
                ));
            }

            let indent = if in_folder && folder_title.is_none() {
                10
            } else {
                4
            };
            let bg = if is_drop_target {
                tokens.accent(0.24)
            } else if is_dragging {
                tokens.selection(0.22)
            } else {
                tokens.bg_recessed(0.95)
            };
            let border_col = if is_drop_target {
                tokens.accent2(0.95)
            } else {
                tokens.selection(0.45)
            };

            let card = container(row_content)
                .padding([4, 6])
                .width(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(Background::Color(bg)),
                    border: Border {
                        color: border_col,
                        width: 1.0,
                        radius: border::Radius::from(6.0),
                    },
                    ..Default::default()
                });

            let draggable = mouse_area(container(card).padding(iced::Padding {
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
                left: indent as f32,
            }))
                .on_press(SettingsMsg::SidebarDragStart(idx))
                .on_enter(SettingsMsg::SidebarDragOver(idx))
                .on_release(SettingsMsg::SidebarDragDrop(idx));

            right_col = right_col.push(draggable);
        }

        let body = column![
            subnote(
                tokens,
                "Create collapsible folders, then drag tabs between the folder header and '└─ End Folder' to group them!",
            ),
            row![
                themed_input(
                    tokens,
                    "New folder name (e.g. Tools, Storage)...",
                    &self.new_folder_name,
                    SettingsMsg::NewFolderNameChanged,
                )
                .on_submit(SettingsMsg::AddFolder)
                .width(Length::Fill),
                primary_btn(tokens, "+ Folder", SettingsMsg::AddFolder),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            row![
                plan_fmt_btn(
                    tokens,
                    text("+ Add Separator").size(tokens.fs(11.0)),
                    false,
                    SettingsMsg::AddSeparator,
                )
                .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text("Reset Default").size(tokens.fs(11.0)),
                    false,
                    SettingsMsg::ResetSidebarDefault,
                )
                .width(Length::Fill),
            ]
            .spacing(6),
            row![
                left_col.width(Length::FillPortion(2)),
                right_col.width(Length::FillPortion(3)),
            ]
            .spacing(8)
            .align_y(Alignment::Start),
        ]
        .spacing(8);

        let wrapped = mouse_area(sys_card(tokens, body)).on_release(SettingsMsg::SidebarDragCancel);
        wrapped.into()
    }

    fn view_share_section<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, SettingsMsg> {
        let mut share_col = column![
            subnote(
                tokens,
                "Share your exact palette, button style, font, rounding & glass opacity as a compact JSON snippet.",
            ),
            row![
                primary_btn(tokens, "󰆏 Copy Theme JSON", SettingsMsg::CopyThemeJson)
                    .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text("Use Auto Theme").size(tokens.fs(11.0)),
                    false,
                    SettingsMsg::UseAutoTheme,
                )
                .width(Length::Fill),
            ]
            .spacing(6),
            themed_input(
                tokens,
                "Paste shared theme JSON here...",
                &self.share_import_input,
                SettingsMsg::ShareImportChanged,
            )
            .on_submit(SettingsMsg::ImportThemeJson),
            plan_fmt_btn(
                tokens,
                text("Import & Apply Theme").size(tokens.fs(11.0)),
                false,
                SettingsMsg::ImportThemeJson,
            )
            .width(Length::Fill),
        ]
        .spacing(7);

        if let Some(ref st) = self.share_status {
            share_col = share_col.push(text(st).size(tokens.fs(11.0)).color(tokens.accent2(0.95)));
        }

        sys_card(tokens, share_col).into()
    }

    fn view_hyprland_section<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        cfg: &AppConfig,
    ) -> Element<'a, SettingsMsg> {
        let hypr_px = config::hypr_rounding_px(&cfg.hyprland);
        let dash_px = (16.0 * (self.rounding_pct / 100.0)).round() as i32;
        let max_hypr_r = cfg.hyprland.hypr_max_rounding.max(1);

        let mut col = column![
            labeled_slider_row(
                tokens,
                "Corner Rounding",
                format!("{}%  (H {}px · D {}px)", self.rounding_pct as i32, hypr_px, dash_px),
                0.0..=100.0,
                1.0,
                self.rounding_pct,
                SettingsMsg::RoundingChanged,
                SettingsMsg::RoundingCommit,
            ),
            labeled_slider_row(
                tokens,
                "Dashboard Glass Opacity",
                format!("{}%", self.glass_pct as i32),
                35.0..=100.0,
                1.0,
                self.glass_pct,
                SettingsMsg::GlassChanged,
                SettingsMsg::GlassCommit,
            ),
            labeled_slider_row(
                tokens,
                "Gaps In",
                format!("{}px", self.gaps_in),
                0.0..=32.0,
                1.0,
                self.gaps_in as f64,
                SettingsMsg::GapsInChanged,
                SettingsMsg::GapsInCommit,
            ),
            labeled_slider_row(
                tokens,
                "Gaps Out",
                format!("{}px", self.gaps_out),
                0.0..=48.0,
                1.0,
                self.gaps_out as f64,
                SettingsMsg::GapsOutChanged,
                SettingsMsg::GapsOutCommit,
            ),
            labeled_slider_row(
                tokens,
                "Border Size",
                format!("{}px", self.border_size),
                0.0..=6.0,
                1.0,
                self.border_size as f64,
                SettingsMsg::BorderSizeChanged,
                SettingsMsg::BorderSizeCommit,
            ),
            subnote(tokens, "Active Border Color"),
            choice_grid(
                tokens,
                &[
                    ("solid", "Solid"),
                    ("gradient", "Gradient"),
                    ("config", "Hypr Config"),
                ],
                &cfg.hyprland.active_border_mode,
                3,
                SettingsMsg::SetBorderMode,
            ),
        ]
        .spacing(8);

        let palette = config::resolve_theme_colors(cfg);
        if cfg.hyprland.active_border_mode == "solid" {
            col = col.push(view_border_color_picker(
                tokens,
                "Border Color",
                &cfg.hyprland.active_border_color1,
                &self.border_hex1_draft,
                &palette,
                SettingsMsg::SetBorderColor1,
                SettingsMsg::BorderHex1Changed,
                SettingsMsg::ApplyBorderHex1,
            ));
        } else if cfg.hyprland.active_border_mode == "gradient" {
            col = col.push(view_border_color_picker(
                tokens,
                "Gradient Start",
                &cfg.hyprland.active_border_color1,
                &self.border_hex1_draft,
                &palette,
                SettingsMsg::SetBorderColor1,
                SettingsMsg::BorderHex1Changed,
                SettingsMsg::ApplyBorderHex1,
            ));
            col = col.push(view_border_color_picker(
                tokens,
                "Gradient End",
                &cfg.hyprland.active_border_color2,
                &self.border_hex2_draft,
                &palette,
                SettingsMsg::SetBorderColor2,
                SettingsMsg::BorderHex2Changed,
                SettingsMsg::ApplyBorderHex2,
            ));
            col = col.push(labeled_slider_row(
                tokens,
                "Gradient Angle",
                format!("{}°", self.border_angle),
                0.0..=360.0,
                5.0,
                self.border_angle as f64,
                SettingsMsg::BorderAngleChanged,
                SettingsMsg::BorderAngleCommit,
            ));
        }

        // Blur controls
        col = col
            .push(
                row![
                    text("Hyprland Blur")
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text(if self.hypr.blur_enabled { "ON" } else { "OFF" }).size(tokens.fs(11.0)),
                        self.hypr.blur_enabled,
                        SettingsMsg::ToggleHyprBlur,
                    ),
                ]
                .align_y(Alignment::Center),
            )
            .push(labeled_slider_row(
                tokens,
                "Blur Size",
                format!("{}", self.blur_size),
                1.0..=20.0,
                1.0,
                self.blur_size as f64,
                SettingsMsg::BlurSizeChanged,
                SettingsMsg::BlurSizeCommit,
            ))
            .push(labeled_slider_row(
                tokens,
                "Blur Passes",
                format!("{}", self.blur_passes),
                1.0..=4.0,
                1.0,
                self.blur_passes as f64,
                SettingsMsg::BlurPassesChanged,
                SettingsMsg::BlurPassesCommit,
            ))
            .push(
                row![
                    plan_fmt_btn(
                        tokens,
                        text(if self.hypr.blur_xray {
                            "✓ Blur X-ray"
                        } else {
                            "Blur X-ray"
                        })
                        .size(tokens.fs(11.0)),
                        self.hypr.blur_xray,
                        SettingsMsg::ToggleBlurXray,
                    )
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text(if self.hypr.blur_proportional {
                            "✓ Proportional Blur"
                        } else {
                            "Proportional Blur"
                        })
                        .size(tokens.fs(11.0)),
                        self.hypr.blur_proportional,
                        SettingsMsg::ToggleBlurProportional,
                    )
                    .width(Length::Fill),
                ]
                .spacing(6),
            )
            .push(labeled_slider_row(
                tokens,
                "Blur Noise",
                format!("{:.3}", self.blur_noise),
                0.0..=1.0,
                0.005,
                self.blur_noise,
                SettingsMsg::BlurNoiseChanged,
                SettingsMsg::BlurNoiseCommit,
            ))
            .push(labeled_slider_row(
                tokens,
                "Blur Contrast",
                format!("{:.3}", self.blur_contrast),
                0.0..=2.0,
                0.05,
                self.blur_contrast,
                SettingsMsg::BlurContrastChanged,
                SettingsMsg::BlurContrastCommit,
            ))
            .push(labeled_slider_row(
                tokens,
                "Blur Brightness",
                format!("{:.3}", self.blur_brightness),
                0.0..=2.0,
                0.05,
                self.blur_brightness,
                SettingsMsg::BlurBrightnessChanged,
                SettingsMsg::BlurBrightnessCommit,
            ));

        // Pointer & Touchpad Devices
        col = col.push(
            text("Pointer & Touchpad Devices")
                .size(tokens.fs(12.0))
                .color(tokens.fg_main()),
        );
        match &self.hypr.input_devices {
            Ok(devices) if devices.is_empty() => {
                col = col.push(subnote(tokens, "Hyprland reported no pointer devices."));
            }
            Ok(devices) => {
                for dev in devices {
                    let dd = self
                        .hypr
                        .device_defaults
                        .get(&dev.name)
                        .cloned()
                        .unwrap_or_default();
                    let sens = self
                        .device_sens_drafts
                        .get(&dev.name)
                        .copied()
                        .unwrap_or(dd.sensitivity)
                        .clamp(-1.0, 1.0);
                    let dname_s = dev.name.clone();
                    let dname_c = dev.name.clone();
                    let dname_a = dev.name.clone();
                    let dname_nat = dev.name.clone();

                    let mut dev_col = column![
                        text(&dev.name).size(tokens.fs(12.0)).color(tokens.fg_main()),
                        row![
                            text("Sensitivity")
                                .size(tokens.fs(11.0))
                                .color(tokens.fg_muted())
                                .width(Length::Fill),
                            score_badge(tokens, format!("{:.2}", sens)),
                        ]
                        .align_y(Alignment::Center),
                        themed_slider_f64(tokens, -1.0..=1.0, sens, move |v| {
                            SettingsMsg::DeviceSensChanged(dname_s.clone(), v)
                        })
                        .step(0.05)
                        .on_release(SettingsMsg::DeviceSensCommit(dname_c))
                        .width(Length::Fill),
                        subnote(tokens, "Acceleration Profile"),
                        choice_grid(
                            tokens,
                            &[
                                ("default", "Default"),
                                ("adaptive", "Adaptive"),
                                ("flat", "Flat"),
                            ],
                            &dd.accel_profile,
                            3,
                            move |prof| SettingsMsg::SetDeviceAccel(dname_a.clone(), prof),
                        ),
                        plan_fmt_btn(
                            tokens,
                            text(if dd.natural_scroll {
                                "✓ Natural scrolling"
                            } else {
                                "Natural scrolling"
                            })
                            .size(tokens.fs(11.0)),
                            dd.natural_scroll,
                            SettingsMsg::ToggleDeviceBool {
                                device: dname_nat,
                                option: "natural_scroll",
                                lua_option: "natural_scroll",
                            },
                        )
                        .width(Length::Fill),
                    ]
                    .spacing(6);

                    if dev.is_touchpad {
                        dev_col = dev_col.push(
                            row![
                                plan_fmt_btn(
                                    tokens,
                                    text(if dd.tap_to_click {
                                        "✓ Tap to click"
                                    } else {
                                        "Tap to click"
                                    })
                                    .size(tokens.fs(11.0)),
                                    dd.tap_to_click,
                                    SettingsMsg::ToggleDeviceBool {
                                        device: dev.name.clone(),
                                        option: "tap-to-click",
                                        lua_option: "tap_to_click",
                                    },
                                )
                                .width(Length::Fill),
                                plan_fmt_btn(
                                    tokens,
                                    text(if dd.disable_while_typing {
                                        "✓ Disable while typing"
                                    } else {
                                        "Disable while typing"
                                    })
                                    .size(tokens.fs(11.0)),
                                    dd.disable_while_typing,
                                    SettingsMsg::ToggleDeviceBool {
                                        device: dev.name.clone(),
                                        option: "disable_while_typing",
                                        lua_option: "disable_while_typing",
                                    },
                                )
                                .width(Length::Fill),
                            ]
                            .spacing(5),
                        );
                    }
                    col = col.push(sys_card(tokens, dev_col));
                }
            }
            Err(err) => {
                col = col.push(subnote(
                    tokens,
                    format!("Could not list Hyprland input devices: {}", err),
                ));
            }
        }

        col = col
            .push(labeled_slider_row(
                tokens,
                "Active Window Opacity",
                format!("{}%", self.active_opacity_pct as i32),
                50.0..=100.0,
                1.0,
                self.active_opacity_pct,
                SettingsMsg::ActiveOpacityChanged,
                SettingsMsg::ActiveOpacityCommit,
            ))
            .push(labeled_slider_row(
                tokens,
                "Inactive Window Opacity",
                format!("{}%", self.inactive_opacity_pct as i32),
                30.0..=100.0,
                1.0,
                self.inactive_opacity_pct,
                SettingsMsg::InactiveOpacityChanged,
                SettingsMsg::InactiveOpacityCommit,
            ));

        // Per-Monitor Scale (Hyprland)
        col = col.push(subnote(tokens, "Monitor Scale (Hyprland)"));
        if self.hypr.hypr_monitors.is_empty() {
            col = col.push(subnote(tokens, "No Hyprland monitors detected."));
        } else {
            for m in &self.hypr.hypr_monitors {
                let (log_w, log_h) =
                    super::displays::logical_dimensions(m.width, m.height, m.transform, m.scale);
                let cur_s = self
                    .monitor_scale_drafts
                    .get(&m.name)
                    .copied()
                    .unwrap_or_else(|| m.scale.clamp(0.75, 2.50));
                let mname_s = m.name.clone();
                let mname_c = m.name.clone();

                let mut pre_row = row![].spacing(4);
                for &(val, lbl) in &[
                    (1.0, "1.0"),
                    (1.25, "1.25"),
                    (1.33, "1.33"),
                    (1.5, "1.5"),
                    (2.0, "2.0"),
                ] {
                    pre_row = pre_row.push(
                        plan_fmt_btn(
                            tokens,
                            text(lbl).size(tokens.fs(10.0)),
                            (m.scale - val).abs() < 0.02,
                            SettingsMsg::MonitorScaleCommit(m.name.clone(), val),
                        )
                        .width(Length::Fill),
                    );
                }

                col = col.push(
                    column![
                        row![
                            text(format!("{} ({}x{})", m.name, log_w, log_h))
                                .size(tokens.fs(11.0))
                                .color(tokens.fg_main())
                                .width(Length::Fill),
                            score_badge(tokens, format!("{:.2}x", cur_s)),
                        ]
                        .align_y(Alignment::Center),
                        pre_row,
                        themed_slider_f64(tokens, 0.75..=2.50, cur_s, move |v| {
                            SettingsMsg::MonitorScaleChanged(mname_s.clone(), v)
                        })
                        .step(0.01)
                        .on_release(SettingsMsg::MonitorScaleCommit(mname_c, cur_s))
                        .width(Length::Fill),
                    ]
                    .spacing(4),
                );
            }
        }

        // Hyprland footer actions
        col = col.push(
            row![
                plan_fmt_btn(
                    tokens,
                    text(if cfg.hyprland.apply_on_startup {
                        "Startup: ON"
                    } else {
                        "Startup: OFF"
                    })
                    .size(tokens.fs(11.0)),
                    cfg.hyprland.apply_on_startup,
                    SettingsMsg::ToggleHyprStartup,
                )
                .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text(format!("Max: {}px", max_hypr_r)).size(tokens.fs(11.0)),
                    false,
                    SettingsMsg::RecalibrateMaxRounding,
                )
                .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text("Reset Hypr").size(tokens.fs(11.0)),
                    false,
                    SettingsMsg::ResetHyprland,
                )
                .width(Length::Fill),
            ]
            .spacing(6),
        );

        sys_card(tokens, col).into()
    }

    fn view_apps_section<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        cfg: &AppConfig,
    ) -> Element<'a, SettingsMsg> {
        let mut col = column![
            subnote(tokens, "Screenshot Tool"),
            choice_grid(
                tokens,
                &[
                    ("lumine-capture", "lumine-capture"),
                    ("hyprshot", "hyprshot"),
                    ("grimblast", "grimblast"),
                    ("grim-slurp", "grim+slurp"),
                    ("custom", "Custom"),
                ],
                &cfg.tools.screenshot_tool,
                3,
                SettingsMsg::SetScreenshotTool,
            ),
        ]
        .spacing(8);

        if cfg.tools.screenshot_tool == "custom" {
            let phs = [
                "Region command...",
                "Monitor command...",
                "Full screen command...",
                "OCR command...",
            ];
            for (idx, ph) in phs.iter().enumerate() {
                col = col.push(themed_input(
                    tokens,
                    ph,
                    &self.screenshot_cmds[idx],
                    move |v| SettingsMsg::ScreenshotCmdChanged(idx, v),
                ));
            }
            col = col.push(
                confirm_pulse(
                    primary_btn(
                        tokens,
                        "Save Custom Screenshot Commands",
                        SettingsMsg::SaveScreenshotCmds,
                    )
                    .width(Length::Fill),
                    self.pulse_gen("save_screenshot_cmds"),
                    tokens.contrast_accent2(),
                )
                .key("save_screenshot_cmds")
                .radius(tokens.button_radius),
            );
        }

        col = col
            .push(subnote(tokens, "Color Picker"))
            .push(choice_grid(
                tokens,
                &[
                    ("builtin", "Built-in (slurp+grim)"),
                    ("hyprpicker", "hyprpicker"),
                    ("custom", "Custom"),
                ],
                &cfg.tools.color_picker_tool,
                3,
                SettingsMsg::SetColorPickerTool,
            ));
        if cfg.tools.color_picker_tool == "custom" {
            col = col
                .push(themed_input(
                    tokens,
                    "Custom color picker command...",
                    &self.color_picker_cmd,
                    SettingsMsg::ColorPickerCmdChanged,
                ))
                .push(
                    confirm_pulse(
                        primary_btn(
                            tokens,
                            "Save Picker Command",
                            SettingsMsg::SaveColorPickerCmd,
                        )
                        .width(Length::Fill),
                        self.pulse_gen("save_color_picker_cmd"),
                        tokens.contrast_accent2(),
                    )
                    .key("save_color_picker_cmd")
                    .radius(tokens.button_radius),
                );
        }

        col = col
            .push(subnote(tokens, "Wallpaper Backend"))
            .push(choice_grid(
                tokens,
                &[
                    ("swww", "swww"),
                    ("awww", "awww"),
                    ("hyprpaper", "hyprpaper"),
                    ("custom", "Custom"),
                ],
                &cfg.tools.wallpaper_backend,
                2,
                SettingsMsg::SetWallpaperBackend,
            ));
        if cfg.tools.wallpaper_backend == "custom" {
            col = col
                .push(themed_input(
                    tokens,
                    "Use {monitor} and {path} placeholders...",
                    &self.wallpaper_custom_cmd,
                    SettingsMsg::WallpaperCmdChanged,
                ))
                .push(
                    confirm_pulse(
                        primary_btn(
                            tokens,
                            "Save Wallpaper Command",
                            SettingsMsg::SaveWallpaperCmd,
                        )
                        .width(Length::Fill),
                        self.pulse_gen("save_wallpaper_cmd"),
                        tokens.contrast_accent2(),
                    )
                    .key("save_wallpaper_cmd")
                    .radius(tokens.button_radius),
                );
        }

        col = col
            .push(subnote(tokens, "Notification Daemon"))
            .push(choice_grid(
                tokens,
                &[
                    ("native", "Native"),
                    ("swaync", "swaync"),
                    ("dunst", "dunst"),
                    ("mako", "mako"),
                    ("none", "Disabled"),
                ],
                &cfg.tools.notification_daemon,
                3,
                SettingsMsg::SetNotifDaemon,
            ));
        if cfg.tools.notification_daemon == "native" {
            let status_txt = format!(
                "Status: {}",
                crate::surfaces::notifications::status_summary()
            );
            col = col
                .push(subnote(tokens, &status_txt))
                .push(
                    row![
                        primary_btn(tokens, "Send Test Notification", SettingsMsg::SendTestNotif)
                            .width(Length::Fill),
                        plan_fmt_btn(
                            tokens,
                            text("Notification Center").size(tokens.fs(12.0)),
                            false,
                            SettingsMsg::OpenNotifCenter,
                        )
                        .width(Length::Fill),
                    ]
                    .spacing(6),
                )
                .push(subnote(tokens, "Toast Corner"))
                .push(choice_grid(
                    tokens,
                    &[
                        ("top-right", "Top Right"),
                        ("top-left", "Top Left"),
                        ("bottom-right", "Bottom Right"),
                        ("bottom-left", "Bottom Left"),
                    ],
                    &cfg.notifications.corner,
                    2,
                    SettingsMsg::SetNotifCorner,
                ))
                .push(subnote(tokens, "Default Toast Timeout"))
                .push(choice_grid(
                    tokens,
                    &[
                        ("3000", "3s"),
                        ("5000", "5s"),
                        ("8000", "8s"),
                        ("12000", "12s"),
                    ],
                    &cfg.notifications.default_timeout_ms.to_string(),
                    4,
                    |v| SettingsMsg::SetNotifTimeout(v.parse().unwrap_or(5000)),
                ))
                .push(subnote(tokens, "Notification Sounds"))
                .push(choice_grid(
                    tokens,
                    &[("true", "Enabled"), ("false", "Muted")],
                    if cfg.notifications.play_sounds {
                        "true"
                    } else {
                        "false"
                    },
                    2,
                    |v| SettingsMsg::SetNotifPlaySounds(v == "true"),
                ))
                .push(subnote(tokens, "2FA / OTP One-Click Copy"))
                .push(choice_grid(
                    tokens,
                    &[("true", "Enabled"), ("false", "Off")],
                    if cfg.notifications.show_otp_copy {
                        "true"
                    } else {
                        "false"
                    },
                    2,
                    |v| SettingsMsg::SetNotifOtpCopy(v == "true"),
                ));
        }

        col = col
            .push(subnote(tokens, "Sidebar Clock Click"))
            .push(choice_grid(
                tokens,
                &[("calendar", "Open Calendar"), ("custom", "Custom Command")],
                &cfg.tools.clock_click_mode,
                2,
                SettingsMsg::SetClockClickMode,
            ));
        if cfg.tools.clock_click_mode == "custom" {
            col = col
                .push(themed_input(
                    tokens,
                    "Shell command when clicking clock...",
                    &self.clock_click_cmd,
                    SettingsMsg::ClockClickCmdChanged,
                ))
                .push(
                    confirm_pulse(
                        primary_btn(
                            tokens,
                            "Save Clock Command",
                            SettingsMsg::SaveClockClickCmd,
                        )
                        .width(Length::Fill),
                        self.pulse_gen("save_clock_click_cmd"),
                        tokens.contrast_accent2(),
                    )
                    .key("save_clock_click_cmd")
                    .radius(tokens.button_radius),
                );
        }

        col = col
            .push(subnote(tokens, "Hyprland Dispatcher Syntax"))
            .push(choice_grid(
                tokens,
                &[
                    ("auto", "Auto-detect"),
                    ("hyprlua", "Hyprlua (0.57+)"),
                    ("classic", "Classic"),
                ],
                &cfg.tools.hypr_dispatch_mode,
                3,
                SettingsMsg::SetHyprDispatchMode,
            ))
            .push(subnote(tokens, "Built-in Polkit Agent"))
            .push(choice_grid(
                tokens,
                &[("true", "Enabled"), ("false", "Disabled")],
                if cfg.tools.polkit_agent {
                    "true"
                } else {
                    "false"
                },
                2,
                |v| SettingsMsg::SetPolkitAgent(v == "true"),
            ))
            .push(subnote(
                tokens,
                format!("Status: {}", crate::surfaces::polkit::status_summary()),
            ));

        if matches!(
            crate::surfaces::polkit::status(),
            crate::surfaces::polkit::PolkitStatus::Conflict(_)
                | crate::surfaces::polkit::PolkitStatus::Error(_)
        ) {
            col = col.push(primary_btn(tokens, "Retry Polkit Registration", SettingsMsg::RetryPolkit));
        }

        sys_card(tokens, col).into()
    }

    fn view_clipboard_section<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        cfg: &AppConfig,
    ) -> Element<'a, SettingsMsg> {
        let clip = &cfg.clipboard;
        let text_kb_items = [
            (256usize, "256 KB"),
            (512, "512 KB"),
            (1024, "1 MB"),
            (2048, "2 MB"),
            (4096, "4 MB"),
        ]
        .into_iter()
        .map(|(kb, lbl)| {
            (
                lbl.to_string(),
                clip.max_text_kb == kb,
                SettingsMsg::SetClipMaxTextKb(kb),
            )
        })
        .collect();

        let img_mb_items = [
            (2usize, "2 MB"),
            (5, "5 MB"),
            (10, "10 MB"),
            (20, "20 MB"),
            (32, "32 MB"),
        ]
        .into_iter()
        .map(|(mb, lbl)| {
            (
                lbl.to_string(),
                clip.max_image_mb == mb,
                SettingsMsg::SetClipMaxImageMb(mb),
            )
        })
        .collect();

        let img_count_label = if self.clip_max_image_history.round() as usize == 0 {
            "Off".to_string()
        } else {
            format!("{} imgs", self.clip_max_image_history.round() as usize)
        };

        let modes_card = sys_card(
            tokens,
            column![
                section_header(tokens, "STORAGE MODES"),
                subnote(tokens, "History Storage"),
                storage_mode_picker(
                    tokens,
                    clip.history_storage_mode,
                    SettingsMsg::SetClipboardHistoryMode,
                ),
                subnote(tokens, clip.history_storage_mode.description()),
                Space::new().height(4),
                subnote(tokens, "Pinned Items Storage"),
                storage_mode_picker(
                    tokens,
                    clip.pins_storage_mode,
                    SettingsMsg::SetClipboardPinsMode,
                ),
                subnote(tokens, clip.pins_storage_mode.description()),
            ]
            .spacing(6),
        );

        let min_budget_mb = clip.max_image_mb.max(8) as f64;
        let limits_card = sys_card(
            tokens,
            column![
                section_header(tokens, "STORAGE LIMITS"),
                row![
                    text("Text History Limit")
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    score_badge(
                        tokens,
                        format!("{} items", self.clip_max_text_history.round() as usize),
                    ),
                ]
                .align_y(Alignment::Center),
                themed_slider_f64(
                    tokens,
                    10.0..=1000.0,
                    self.clip_max_text_history.clamp(10.0, 1000.0),
                    SettingsMsg::ClipMaxTextHistoryChanged,
                )
                .step(10.0)
                .on_release(SettingsMsg::ClipMaxTextHistoryCommit)
                .width(Length::Fill),
                subnote(tokens, "Max Single Text Entry"),
                segmented_picker_row(tokens, text_kb_items, 10.5, 4.0, true),
                Space::new().height(4),
                row![
                    text("Image History Limit")
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    score_badge(tokens, img_count_label),
                ]
                .align_y(Alignment::Center),
                themed_slider_f64(
                    tokens,
                    0.0..=64.0,
                    self.clip_max_image_history.clamp(0.0, 64.0),
                    SettingsMsg::ClipMaxImageHistoryChanged,
                )
                .step(1.0)
                .on_release(SettingsMsg::ClipMaxImageHistoryCommit)
                .width(Length::Fill),
                subnote(tokens, "Max Single PNG Image"),
                segmented_picker_row(tokens, img_mb_items, 10.5, 4.0, true),
                Space::new().height(4),
                row![
                    text("Total Image Budget")
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    score_badge(
                        tokens,
                        format!("{} MB", self.clip_max_total_image_mb.round() as usize),
                    ),
                ]
                .align_y(Alignment::Center),
                themed_slider_f64(
                    tokens,
                    min_budget_mb..=256.0,
                    self.clip_max_total_image_mb.clamp(min_budget_mb, 256.0),
                    SettingsMsg::ClipMaxTotalImageMbChanged,
                )
                .step(8.0)
                .on_release(SettingsMsg::ClipMaxTotalImageMbCommit)
                .width(Length::Fill),
                Space::new().height(4),
                confirm_pulse(
                    plan_fmt_btn(
                        tokens,
                        text("Reset Clipboard Defaults").size(tokens.fs(11.0)),
                        false,
                        SettingsMsg::ResetClipboardSettings,
                    )
                    .width(Length::Fill),
                    self.pulse_gen("reset_clipboard"),
                    tokens.accent(1.0),
                ),
            ]
            .spacing(6),
        );

        column![modes_card, limits_card]
            .spacing(8)
            .width(Length::Fill)
            .into()
    }

    fn view_paths_section<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, SettingsMsg> {
        let defs: [(&str, &str); 6] = [
            ("Wallpapers Directory", "~/Pictures/Wallpapers"),
            ("Plans Directory", "~/Documents/plans"),
            ("Hyprland Keybinds File", "~/.config/hypr/binds.lua or hyprland.conf"),
            ("External Theme Config File", "~/.config/theme-switch/current.conf"),
            ("Default rclone Remote", "gdrive:/"),
            (
                "Source Repo (optional, for Reload rebuild)",
                "Leave blank for prebuilt binary restart",
            ),
        ];

        let mut col = column![].spacing(6);
        for (idx, (lbl, ph)) in defs.iter().enumerate() {
            col = col.push(subnote(tokens, *lbl)).push(themed_input(
                tokens,
                ph,
                &self.path_fields[idx],
                move |v| SettingsMsg::PathFieldChanged(idx, v),
            ));
        }
        col = col.push(
            confirm_pulse(
                primary_btn(tokens, "Save Paths", SettingsMsg::SavePaths).width(Length::Fill),
                self.pulse_gen("save_paths"),
                tokens.contrast_accent2(),
            )
            .key("save_paths")
            .radius(tokens.button_radius),
        );

        sys_card(tokens, col).into()
    }
}

fn choice_grid<'a, F>(
    tokens: &'a StyleTokens,
    options: &[(&str, &str)],
    current: &str,
    cols: usize,
    on_pick: F,
) -> Element<'a, SettingsMsg>
where
    F: Fn(String) -> SettingsMsg + 'a,
{
    let items = options
        .iter()
        .map(|&(val, title)| (title.to_string(), current == val, on_pick(val.to_string())))
        .collect();
    segmented_picker_grid(tokens, items, cols, 11.0, 5.0)
}

fn labeled_slider_row<'a, F>(
    tokens: &'a StyleTokens,
    title: &str,
    val_label: String,
    range: std::ops::RangeInclusive<f64>,
    step: f64,
    value: f64,
    on_change: F,
    on_release: SettingsMsg,
) -> Element<'a, SettingsMsg>
where
    F: Fn(f64) -> SettingsMsg + 'a,
{
    let clamped = value.clamp(*range.start(), *range.end());
    column![
        row![
            text(title.to_string())
                .size(tokens.fs(12.0))
                .color(tokens.fg_main())
                .width(Length::Fill),
            score_badge(tokens, val_label),
        ]
        .align_y(Alignment::Center),
        themed_slider_f64(tokens, range, clamped, on_change)
            .step(step)
            .on_release(on_release)
            .width(Length::Fill),
    ]
    .spacing(3)
    .into()
}

#[allow(clippy::too_many_arguments)]
fn view_border_color_picker<'a>(
    tokens: &'a StyleTokens,
    title: &str,
    current_spec: &str,
    hex_draft: &str,
    palette: &HashMap<String, String>,
    on_pick_role: fn(String) -> SettingsMsg,
    on_hex_changed: fn(String) -> SettingsMsg,
    on_hex_apply: SettingsMsg,
) -> Element<'a, SettingsMsg> {
    let resolved_hex = config::resolve_border_color_hex(current_spec, palette);
    let (rf, gf, bf) = parse_hex_rgb(&resolved_hex);
    let swatch_col = Color::from_rgb(rf as f32, gf as f32, bf as f32);

    let swatch = container(Space::new().width(16).height(16)).style(move |_| container::Style {
        background: Some(Background::Color(swatch_col)),
        border: Border {
            color: Color::from_rgba(1.0, 1.0, 1.0, 0.35),
            width: 1.0,
            radius: border::Radius::from(4.0),
        },
        ..Default::default()
    });

    let roles: &[(&str, &str)] = &[
        ("accent", "Accent"),
        ("accent2", "Accent 2"),
        ("selection", "Selection"),
        ("fg_main", "Text"),
        ("bg_pill", "Surface"),
    ];
    let mut role_row = row![].spacing(4);
    for &(rk, rl) in roles {
        let active = current_spec.eq_ignore_ascii_case(rk)
            || (rk == "accent2" && current_spec.eq_ignore_ascii_case("magenta"));
        role_row = role_row.push(
            plan_fmt_btn(
                tokens,
                text(rl).size(tokens.fs(10.0)),
                active,
                on_pick_role(rk.to_string()),
            )
            .width(Length::Fill),
        );
    }

    column![
        row![
            subnote(tokens, title),
            Space::new().width(Length::Fill),
            swatch,
            score_badge(tokens, format!("#{}", resolved_hex)),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
        role_row,
        row![
            themed_input(tokens, "#RRGGBB (custom hex)", hex_draft, on_hex_changed)
                .on_submit(on_hex_apply.clone())
                .width(Length::Fill),
            plan_fmt_btn(tokens, text("Set").size(tokens.fs(11.0)), false, on_hex_apply),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    ]
    .spacing(5)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_folder_add_move_and_delete_preserve_tabs() {
        let mut items = vec!["run".to_string(), "favs".to_string(), "system".to_string()];
        let mut collapsed = vec!["Tools".to_string()];

        add_folder_to_sidebar(&mut items, "Tools");
        add_folder_to_sidebar(&mut items, "Tools");
        assert!(items.contains(&"folder:Tools".to_string()));
        assert!(items.contains(&"folder:Tools 2".to_string()));

        // Move "favs" (idx 1) inside "Tools" (between folder:Tools at 3 and /folder at 4)
        assert!(move_sidebar_item(&mut items, 1, 3));
        assert_eq!(items[2], "folder:Tools");
        assert_eq!(items[3], "favs");
        assert_eq!(items[4], "/folder");

        // Deleting folder removes folder:Tools and /folder while keeping "favs" loaded
        delete_folder_from_sidebar(&mut items, &mut collapsed, 2);
        assert!(!items.contains(&"folder:Tools".to_string()));
        assert!(items.contains(&"favs".to_string()));
        assert!(collapsed.is_empty());
    }

    #[test]
    fn settings_filter_matches_case_insensitively() {
        assert!(section_matches_filter("", "font", "UI FONT", "scale"));
        assert!(section_matches_filter("BLUR", "hyprland", "HYPRLAND", "blur size"));
        assert!(section_matches_filter(
            "safe ram",
            "clipboard",
            "CLIPBOARD",
            "clipboard history pins storage ram safe ram debounce ssd limits images text memory cap"
        ));
        assert!(section_matches_filter(
            "clipboard",
            "clipboard",
            "CLIPBOARD",
            "clipboard history pins storage ram safe ram debounce ssd limits images text memory cap"
        ));
        assert!(!section_matches_filter("bluetooth", "font", "UI FONT", "scale"));
    }
}
