#![allow(dead_code)]
//! Centralized configuration (`~/.config/lily-dashboard/config.json`), built-in
//! fallback color palettes, and Hyprland (Hyprlua + classic) IPC helpers.
//!
//! On first run, `AppConfig` auto-detects installed tools (`lumine-capture`, `swww`,
//! `swaync`, `binds.lua`, etc.) and queries Hyprland's current `decoration:rounding`
//! as the baseline maximum so the corner-rounding slider maps `1.0` to the user's
//! existing desktop geometry and `0.0` to completely square corners.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct VisibleTabs {
    pub favorites: bool,
    pub clipboard: bool,
    pub plans: bool,
    pub calendar: bool,
    pub timers: bool,
    pub music: bool,
    pub drive: bool,
    pub passwords: bool,
    pub locker: bool,
}

impl Default for VisibleTabs {
    fn default() -> Self {
        Self {
            favorites: true,
            clipboard: true,
            plans: true,
            calendar: true,
            timers: true,
            music: true,
            drive: true,
            passwords: true,
            locker: true,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct ToolsConfig {
    /// "lumine-capture", "hyprshot", "grimblast", "grim-slurp", or "custom"
    pub screenshot_tool: String,
    pub screenshot_region_cmd: String,
    pub screenshot_monitor_cmd: String,
    pub screenshot_full_cmd: String,
    pub screenshot_ocr_cmd: String,
    /// "builtin" (slurp+grim), "hyprpicker", or "custom"
    pub color_picker_tool: String,
    pub color_picker_cmd: String,
    /// "swww", "awww", "hyprpaper", or "custom"
    pub wallpaper_backend: String,
    /// For "custom" backend: `{path}` and `{monitor}` placeholders are substituted
    pub wallpaper_custom_cmd: String,
    /// "native", "swaync", "dunst", "mako", or "none"
    pub notification_daemon: String,
    /// "calendar" (open built-in Calendar tab) or "custom"
    pub clock_click_mode: String,
    pub clock_click_cmd: String,
    /// "auto", "hyprlua", or "classic"
    pub hypr_dispatch_mode: String,
    /// Enable built-in Freedesktop Polkit Authentication Agent (`lily-polkit`)
    pub polkit_agent: bool,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        let screenshot_tool = if bin_exists("lumine-capture") {
            "lumine-capture"
        } else if bin_exists("hyprshot") {
            "hyprshot"
        } else if bin_exists("grimblast") {
            "grimblast"
        } else {
            "grim-slurp"
        }
        .to_string();

        let color_picker_tool = if bin_exists("slurp") && bin_exists("grim") {
            "builtin"
        } else if bin_exists("hyprpicker") {
            "hyprpicker"
        } else {
            "builtin"
        }
        .to_string();

        let wallpaper_backend = if bin_exists("swww") {
            "swww"
        } else if bin_exists("awww") {
            "awww"
        } else if bin_exists("hyprpaper") {
            "hyprpaper"
        } else {
            "swww"
        }
        .to_string();

        let notification_daemon = if bin_exists("swaync-client") {
            "swaync"
        } else if bin_exists("dunstctl") {
            "dunst"
        } else if bin_exists("makoctl") {
            "mako"
        } else {
            "native"
        }
        .to_string();

        let nixie_path = crate::core::home_dir().join(".local/bin/divergence-popup");
        let (clock_click_mode, clock_click_cmd) = if nixie_path.is_file() {
            (
                "custom".to_string(),
                "if pgrep -f 'divergence-popup' >/dev/null; then pkill -f 'divergence-popup'; else ~/.local/bin/divergence-popup & fi".to_string(),
            )
        } else {
            ("calendar".to_string(), String::new())
        };

        Self {
            screenshot_tool,
            screenshot_region_cmd: "lumine-capture".to_string(),
            screenshot_monitor_cmd: "lumine-capture -m".to_string(),
            screenshot_full_cmd: "lumine-capture -f".to_string(),
            screenshot_ocr_cmd: "lumine-capture -r ocr -t c".to_string(),
            color_picker_tool,
            color_picker_cmd: "hyprpicker -a".to_string(),
            wallpaper_backend,
            wallpaper_custom_cmd: "swww img -o '{monitor}' '{path}'".to_string(),
            notification_daemon,
            clock_click_mode,
            clock_click_cmd,
            hypr_dispatch_mode: "auto".to_string(),
            polkit_agent: true,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct PathsConfig {
    pub wallpapers_dir: String,
    pub wallpaper_state_file: String,
    pub plans_dir: String,
    pub keybinds_file: String,
    pub theme_conf_file: String,
    pub rclone_default_remote: String,
    /// Optional repo path for self-rebuilding via Reload Dashboard. Empty = restart current binary.
    pub source_repo_dir: String,
}

fn format_user_path(path: &Path) -> String {
    let home = crate::core::home_dir();
    if let Ok(rel) = path.strip_prefix(&home) {
        format!("~/{}", rel.to_string_lossy())
    } else {
        path.to_string_lossy().to_string()
    }
}

pub fn has_hyprlua_config() -> bool {
    let hypr_dir = crate::core::xdg_config_dir().join("hypr");
    hypr_dir.join("hyprland.lua").is_file()
        || (hypr_dir.join("init.lua").is_file() && !hypr_dir.join("hyprland.conf").is_file())
}

fn find_required_lua_binds_file(hypr_dir: &Path) -> Option<PathBuf> {
    let content = fs::read_to_string(hypr_dir.join("hyprland.lua")).ok()?;
    for raw_line in content.lines() {
        let line = raw_line.split("--").next().unwrap_or("");
        let mut search_from = 0;
        while let Some(pos) = line[search_from..].find("require") {
            let start = search_from + pos;
            let before_ok = start == 0
                || !line[..start]
                    .chars()
                    .next_back()
                    .map(|c| c.is_ascii_alphanumeric() || c == '_')
                    .unwrap_or(false);
            let after_kw = &line[start + "require".len()..];
            let after_ws = after_kw.trim_start();
            let after_paren = after_ws
                .strip_prefix('(')
                .map(|s| s.trim_start())
                .unwrap_or(after_ws);
            if before_ok
                && (after_kw.starts_with('(')
                    || after_kw.starts_with(|c: char| c.is_whitespace() || c == '"' || c == '\''))
            {
                if let Some(quote) = after_paren
                    .chars()
                    .next()
                    .filter(|&c| c == '"' || c == '\'')
                {
                    if let Some(end_q) = after_paren[1..].find(quote) {
                        let mod_name = after_paren[1..1 + end_q].trim();
                        let lower = mod_name.to_ascii_lowercase();
                        if lower.contains("bind") && lower != "lily-dashboard" {
                            let rel = mod_name.replace('.', "/");
                            for cand in [
                                hypr_dir.join(format!("{}.lua", rel)),
                                hypr_dir.join(&rel).join("init.lua"),
                            ] {
                                if cand.is_file() {
                                    return Some(cand);
                                }
                            }
                        }
                    }
                }
            }
            search_from = start + "require".len();
        }
    }
    None
}

pub fn detect_default_keybinds_file_for(prefer_lua: bool) -> String {
    let hypr_dir = crate::core::xdg_config_dir().join("hypr");
    if prefer_lua {
        for rel in [
            "binds.lua",
            "keybinds.lua",
            "conf/binds.lua",
            "conf/keybinds.lua",
            "configs/binds.lua",
            "configs/keybinds.lua",
            "config/binds.lua",
            "config/keybinds.lua",
        ] {
            let cand = hypr_dir.join(rel);
            if cand.is_file() {
                return format_user_path(&cand);
            }
        }
        if let Some(req_file) = find_required_lua_binds_file(&hypr_dir) {
            return format_user_path(&req_file);
        }
        for rel in ["hyprland.lua", "init.lua"] {
            let cand = hypr_dir.join(rel);
            if cand.is_file() {
                return format_user_path(&cand);
            }
        }
        format_user_path(&hypr_dir.join("hyprland.lua"))
    } else {
        for rel in [
            "keybinds.conf",
            "binds.conf",
            "conf/keybinds.conf",
            "conf/binds.conf",
            "configs/keybinds.conf",
            "configs/binds.conf",
            "hyprland.conf",
        ] {
            let cand = hypr_dir.join(rel);
            if cand.is_file() {
                return format_user_path(&cand);
            }
        }
        format_user_path(&hypr_dir.join("hyprland.conf"))
    }
}

fn detect_default_keybinds_file() -> String {
    detect_default_keybinds_file_for(has_hyprlua_config())
}

impl Default for PathsConfig {
    fn default() -> Self {
        let home = crate::core::home_dir();
        let plans_dir = if home.join("documents/plans").exists() {
            "~/documents/plans".to_string()
        } else {
            "~/Documents/plans".to_string()
        };

        let keybinds_file = detect_default_keybinds_file();

        // Detect repo dir only if running from a local cargo build checkout
        let source_repo_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| {
                // e.g. <repo>/target/release/lily-dashboard -> <repo>
                let repo = exe.parent()?.parent()?.parent()?;
                if repo.join("Cargo.toml").is_file() {
                    Some(repo.to_string_lossy().to_string())
                } else {
                    None
                }
            })
            .unwrap_or_default();

        Self {
            wallpapers_dir: "~/Pictures/Wallpapers".to_string(),
            wallpaper_state_file: "~/.config/hypr/.current_wallpaper".to_string(),
            plans_dir,
            keybinds_file,
            theme_conf_file: "~/.config/theme-switch/current.conf".to_string(),
            rclone_default_remote: "gdrive:/".to_string(),
            source_repo_dir,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct HyprlandConfig {
    /// Normalized corner rounding scale in [0.0, 1.0].
    /// 1.0 matches both Hyprland's current max rounding and the dashboard's max radii (16px outer / 10px controls).
    /// 0.0 sets both Hyprland and every dashboard corner cleanly to 0px.
    pub rounding_scale: f64,
    /// Baseline maximum Hyprland window rounding (captured from `decoration:rounding` at 100%).
    pub hypr_max_rounding: i32,
    /// Dashboard frosted-glass background opacity (0.30..=1.00).
    pub glass_opacity: f64,
    /// Re-apply saved Hyprland live tweaks automatically when the dashboard launches.
    pub apply_on_startup: bool,
    pub gaps_in: Option<i32>,
    pub gaps_out: Option<i32>,
    pub border_size: Option<i32>,
    pub blur_enabled: Option<bool>,
    pub blur_size: Option<i32>,
    pub blur_passes: Option<i32>,
    pub blur_proportional: Option<bool>,
    pub blur_shader_blend: Option<bool>,
    pub blur_xray: Option<bool>,
    pub blur_noise: Option<f64>,
    pub blur_contrast: Option<f64>,
    pub blur_brightness: Option<f64>,
    pub active_opacity: Option<f64>,
    pub inactive_opacity: Option<f64>,
    /// Persistent per-device input overrides, keyed by Hyprland device name.
    pub input_devices: HashMap<String, HyprInputConfig>,
    /// Hyprland active window border color style: "solid", "gradient", or "config"
    pub active_border_mode: String,
    /// Solid border color or Gradient Start ("accent", "accent2", "selection", "fg_main", "bg_pill", or "#RRGGBB")
    pub active_border_color1: String,
    /// Gradient End color ("accent", "accent2", "selection", "fg_main", "bg_pill", or "#RRGGBB")
    pub active_border_color2: String,
    /// Hyprland active border gradient angle in degrees (0..=360)
    pub active_border_angle: i32,
    /// Per-monitor Hyprland scale overrides (connector name -> scale factor)
    pub monitor_scales: HashMap<String, f64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct HyprInputConfig {
    pub sensitivity: Option<f64>,
    pub accel_profile: Option<String>,
    pub natural_scroll: Option<bool>,
    pub tap_to_click: Option<bool>,
    pub disable_while_typing: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HyprInputDevice {
    pub name: String,
    pub is_touchpad: bool,
}

impl Default for HyprlandConfig {
    fn default() -> Self {
        let detected_rounding = hypr_get_option_i32("decoration:rounding")
            .filter(|&r| r > 0)
            .unwrap_or(20);
        Self {
            rounding_scale: 1.0,
            hypr_max_rounding: detected_rounding,
            glass_opacity: 0.65,
            apply_on_startup: false,
            gaps_in: None,
            gaps_out: None,
            border_size: None,
            blur_enabled: None,
            blur_size: None,
            blur_passes: None,
            blur_proportional: None,
            blur_shader_blend: None,
            blur_xray: None,
            blur_noise: None,
            blur_contrast: None,
            blur_brightness: None,
            active_opacity: None,
            inactive_opacity: None,
            input_devices: HashMap::new(),
            active_border_mode: "solid".to_string(),
            active_border_color1: "accent".to_string(),
            active_border_color2: "accent2".to_string(),
            active_border_angle: 45,
            monitor_scales: HashMap::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct PowerRowConfig {
    /// Number of buttons in the sidebar footer power row (1, 2, or 3).
    pub count: usize,
    /// Action for each slot: "shutdown", "reboot", "logout", "suspend", "lock", or "menu"
    pub slots: [String; 3],
    pub menu_shutdown: bool,
    pub menu_reboot: bool,
    pub menu_logout: bool,
    pub menu_suspend: bool,
    pub menu_lock: bool,
    /// Optional custom screen-lock command (empty = auto-detect hyprlock / swaylock / loginctl)
    pub lock_cmd: String,
}

impl Default for PowerRowConfig {
    fn default() -> Self {
        Self {
            count: 2,
            slots: [
                "shutdown".to_string(),
                "reboot".to_string(),
                "menu".to_string(),
            ],
            menu_shutdown: true,
            menu_reboot: true,
            menu_logout: true,
            menu_suspend: true,
            menu_lock: true,
            lock_cmd: String::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct ChromeToggles {
    pub show_top_bar: bool,
    pub show_tray: bool,
    pub show_status_strip: bool,
    pub show_session_row: bool,
    pub show_power_row: bool,
    pub show_weather: bool,
    pub show_clock: bool,
    pub show_reload_btn: bool,
    pub show_media_popout: bool,
}

impl Default for ChromeToggles {
    fn default() -> Self {
        Self {
            show_top_bar: true,
            show_tray: true,
            show_status_strip: true,
            show_session_row: true,
            show_power_row: true,
            show_weather: true,
            show_clock: true,
            show_reload_btn: true,
            show_media_popout: true,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct LayoutConfig {
    /// "left" or "right"
    pub side: String,
    /// Edge trigger vertical alignment: "top", "center", or "bottom"
    pub trigger_align: String,
    /// Edge trigger size: "small" (72px), "medium" (100px), or "large" (140px)
    pub trigger_size: String,
    /// true = open on edge hover; false = click-only
    pub trigger_hover_open: bool,
    /// Empty = follow active monitor; non-empty = pin to specific connector (e.g. "DP-3")
    pub pinned_monitor: String,
    /// Default tab opened on startup ("run", "favs", "music", etc.)
    pub default_tab: String,
    /// Ordered sidebar entries: tab IDs ("run", "favs", ...), "---" for 1px separators,
    /// and "folder:<Name>" .. "/folder" blocks for collapsible sidebar folders.
    /// Any tab not in this list is unloaded (hidden & background watchers paused).
    pub sidebar_items: Vec<String>,
    /// Folder names currently collapsed in the sidebar rail.
    pub collapsed_folders: Vec<String>,
    /// Main dashboard panel width in px (340..=560, default 400)
    pub panel_width: i32,
    /// Slide animation duration in ms (0 = instant snap)
    pub anim_duration_ms: u64,
    pub chrome: ChromeToggles,
}

#[allow(dead_code)]
pub const ALL_TAB_IDS: &[(&str, &str)] = &[
    ("run", "Run"),
    ("favs", "Favorites"),
    ("clipboard", "Clipboard"),
    ("plans", "Plans"),
    ("calendar", "Calendar"),
    ("timers", "Timers"),
    ("scicalc", "SciCalc"),
    ("music", "Music"),
    ("drive", "Drive"),
    ("usb", "USB Drives"),
    ("passwords", "Passwords"),
    ("locker", "Locker"),
    ("tasks", "Tasks"),
    ("services", "Services"),
    ("pacman", "Pacman"),
    ("system", "System"),
];

pub const DEFAULT_SIDEBAR_ITEMS: &[&str] = &[
    "run",
    "favs",
    "clipboard",
    "---",
    "plans",
    "calendar",
    "timers",
    "scicalc",
    "---",
    "music",
    "---",
    "drive",
    "usb",
    "passwords",
    "locker",
    "---",
    "tasks",
    "services",
    "pacman",
    "system",
];

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            side: "left".to_string(),
            trigger_align: "center".to_string(),
            trigger_size: "medium".to_string(),
            trigger_hover_open: false,
            pinned_monitor: String::new(),
            default_tab: "run".to_string(),
            sidebar_items: DEFAULT_SIDEBAR_ITEMS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            collapsed_folders: Vec::new(),
            panel_width: 400,
            anim_duration_ms: 350,
            chrome: ChromeToggles::default(),
        }
    }
}

/// Returns true if `item` in `layout.sidebar_items` is an actual module tab ID
/// (as opposed to `"---"`, `"folder:<Name>"`, or `"/folder"`).
pub fn is_sidebar_tab_id(item: &str) -> bool {
    item != "---" && item != "/folder" && !item.starts_with("folder:")
}

/// Keeps `visible_tabs` booleans in sync with `layout.sidebar_items` so watchers
/// (Favorites inotify, Clipboard wl-paste) automatically pause when a tab is unloaded.
pub fn sync_visible_tabs_from_sidebar(cfg: &mut AppConfig) {
    // Always ensure "system" stays loaded so user can never lock themselves out of Settings
    if !cfg.layout.sidebar_items.iter().any(|x| x == "system") {
        cfg.layout.sidebar_items.push("system".to_string());
    }
    let has = |id: &str| cfg.layout.sidebar_items.iter().any(|x| x == id);
    cfg.visible_tabs.favorites = has("favs");
    cfg.visible_tabs.clipboard = has("clipboard");
    cfg.visible_tabs.plans = has("plans");
    cfg.visible_tabs.calendar = has("calendar");
    cfg.visible_tabs.timers = has("timers");
    cfg.visible_tabs.music = has("music");
    cfg.visible_tabs.drive = has("drive");
    cfg.visible_tabs.passwords = has("passwords");
    cfg.visible_tabs.locker = has("locker");
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct VimBindsConfig {
    /// Master enable/disable toggle for modal Vim keyboard navigation
    pub enabled: bool,
    /// Start tabs in Normal mode instead of auto-focusing search bars (`Run`, `Services`, etc.)
    pub start_in_normal: bool,
    /// Show live `NRM` / `INS` mode pill in the top bar when Vim mode is enabled
    pub show_mode_badge: bool,
    pub down: String,
    pub up: String,
    pub left: String,
    pub right: String,
    pub pane_left: String,
    pub pane_right: String,
    pub next_tab: String,
    pub prev_tab: String,
    pub top: String,
    pub bottom: String,
    pub search: String,
    pub insert: String,
    pub context_menu: String,
    pub close: String,
}

impl Default for VimBindsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            start_in_normal: false,
            show_mode_badge: true,
            down: "j".to_string(),
            up: "k".to_string(),
            left: "h".to_string(),
            right: "l".to_string(),
            pane_left: "H".to_string(),
            pane_right: "L".to_string(),
            next_tab: "J".to_string(),
            prev_tab: "K".to_string(),
            top: "gg".to_string(),
            bottom: "G".to_string(),
            search: "/".to_string(),
            insert: "i".to_string(),
            context_menu: "m".to_string(),
            close: "q".to_string(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct BindingsConfig {
    /// Press Escape to close the dashboard drawer when open
    pub esc_to_close: bool,
    /// Press Ctrl+1..9 or Alt+1..9 to jump directly to loaded sidebar tabs
    pub tab_jump_enabled: bool,
    /// Modifier for number tab jumping: "ctrl" or "alt"
    pub tab_jump_mod: String,
    /// Optional modal Vim keyboard navigation & customizable binds
    pub vim: VimBindsConfig,
}

impl Default for BindingsConfig {
    fn default() -> Self {
        Self {
            esc_to_close: true,
            tab_jump_enabled: true,
            tab_jump_mod: "ctrl".to_string(),
            vim: VimBindsConfig::default(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct ThemeTargetsConfig {
    /// Hyprland (`marshmellow.lua` + `lily-colors.conf` + reload)
    pub hyprland: bool,
    /// GTK 3/4 `gtk.css`, `settings.ini`, `gsettings`, and XDG desktop portal color-scheme
    pub gtk: bool,
    /// Qt5 (`qt5ct`), Qt6 (`qt6ct`), `kdeglobals`, `LilyDynamic.colors`, and Dolphin
    pub qt_dolphin: bool,
    /// Atomic `~/.local/share/icons/Lily-Papirus-{Dark,Light}` folder icon color overlay
    pub papirus_folders: bool,
    /// Kitty, Alacritty, Foot, and Ghostty (only written when `~/.config/<term>` exists)
    pub terminals: bool,
    /// Yazi terminal file manager (`~/.config/yazi/lily-theme.toml`)
    pub yazi: bool,
    /// Wofi, Rofi (`lily-theme.rasi`), and Fuzzel (`lily-theme.ini`)
    pub launchers: bool,
    /// SwayNC, SwayOSD, Mako (`lily-theme`), and Dunst (`dunstrc.d/99-lily-theme.conf`)
    pub notifications: bool,
    /// Desktop/TUI apps: Vesktop (Vencord) and btop
    pub apps: bool,
    /// Optional user script `~/.config/lily-dashboard/theme-hook.sh` with `LILY_*` env vars
    pub hook_script: bool,
}

impl Default for ThemeTargetsConfig {
    fn default() -> Self {
        Self {
            hyprland: true,
            gtk: true,
            qt_dolphin: true,
            papirus_folders: true,
            terminals: true,
            yazi: true,
            launchers: true,
            notifications: true,
            apps: true,
            hook_script: true,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct NotificationsConfig {
    /// Toast & Notification Center anchor corner: "top-right", "top-left", "bottom-right", "bottom-left"
    pub corner: String,
    /// Default toast expiration timeout in milliseconds (when sender passes -1)
    pub default_timeout_ms: u32,
    /// Maximum number of stacked toast cards visible at once
    pub max_visible_toasts: usize,
    /// Maximum number of notifications retained in the RAM-only history ring buffer
    pub max_history: usize,
    /// Do Not Disturb mode for the native notification daemon
    pub dnd: bool,
    /// App names (case-insensitive) whose toast popups and sounds are muted
    pub muted_apps: Vec<String>,
    /// Trigger UI sound events for incoming notifications by urgency
    pub play_sounds: bool,
    /// Detect 4-8 digit OTP/2FA codes and show a one-click Copy button
    pub show_otp_copy: bool,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            corner: "top-right".to_string(),
            default_timeout_ms: 5000,
            max_visible_toasts: 4,
            max_history: 100,
            dnd: false,
            muted_apps: Vec::new(),
            play_sounds: true,
            show_otp_copy: true,
        }
    }
}

/// Center frequencies (Hz) for the 6-band PipeWire parametric equalizer.
pub const EQ_BAND_FREQS: [f64; 6] = [60.0, 170.0, 500.0, 1500.0, 4000.0, 10000.0];
/// Human-readable labels for each 6-band EQ slider.
pub const EQ_BAND_LABELS: [&str; 6] = ["60Hz", "170Hz", "500Hz", "1.5kHz", "4kHz", "10kHz"];

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct SwitcherConfig {
    /// Confirm and focus the selected window when releasing Alt (unless filtering).
    pub confirm_on_alt_release: bool,
    /// Show open windows from all workspaces rather than only the active workspace.
    pub all_workspaces: bool,
    /// Begin filtering automatically when typing printable characters.
    pub type_to_filter: bool,
    /// Maximum grid columns in the window switcher (clamped to 2..=5).
    pub max_columns: usize,
}

impl Default for SwitcherConfig {
    fn default() -> Self {
        Self {
            confirm_on_alt_release: false,
            all_workspaces: true,
            type_to_filter: true,
            max_columns: 4,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct AudioEqConfig {
    /// Opt-in PipeWire filter-chain virtual EQ sink (`lily-eq-sink`).
    pub enabled: bool,
    /// Active preset key ("flat", "bass_boost", "vocal", "night_mode", "clarity", "v_shape", or custom).
    pub preset: String,
    /// Per-band gain in dB (clamped to [-12.0, 12.0]).
    pub gains_db: [f64; 6],
    /// Target physical sink name for `lily-eq-output` (empty = auto-select active non-EQ sink).
    pub target_sink: String,
    /// User-saved custom EQ curves keyed by preset name.
    pub custom_presets: HashMap<String, [f64; 6]>,
}

impl Default for AudioEqConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: "flat".to_string(),
            gains_db: [0.0; 6],
            target_sink: String::new(),
            custom_presets: HashMap::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct AppAudioRoute {
    /// Normalized lowercase binary or application name (e.g., "firefox", "mpv", "discord").
    pub app_binary: String,
    /// Target Pulse/PipeWire sink `name` to route matching streams to.
    pub target_sink: String,
    /// Friendly device description for display when the sink is offline.
    pub target_label: String,
    /// Whether this rule is active.
    pub enabled: bool,
}

impl Default for AppAudioRoute {
    fn default() -> Self {
        Self {
            app_binary: String::new(),
            target_sink: String::new(),
            target_label: String::new(),
            enabled: true,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct AudioConfig {
    pub eq: AudioEqConfig,
    pub app_routes: Vec<AppAudioRoute>,
}

fn sanitize_eq_gains(gains: &mut [f64; 6]) {
    for g in gains.iter_mut() {
        if !g.is_finite() {
            *g = 0.0;
        } else {
            *g = g.clamp(-12.0, 12.0);
        }
    }
}

fn sanitize_audio_and_switcher(cfg: &mut AppConfig) {
    cfg.switcher.max_columns = cfg.switcher.max_columns.clamp(2, 5);
    sanitize_eq_gains(&mut cfg.audio.eq.gains_db);
    for gains in cfg.audio.eq.custom_presets.values_mut() {
        sanitize_eq_gains(gains);
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct ClipboardConfig {
    pub history_storage_mode: crate::core::storage::StorageMode,
    pub pins_storage_mode: crate::core::storage::StorageMode,
    pub max_text_history: usize,
    pub max_text_kb: usize,
    pub max_image_history: usize,
    pub max_image_mb: usize,
    pub max_total_image_mb: usize,
}

impl Default for ClipboardConfig {
    fn default() -> Self {
        Self {
            history_storage_mode: crate::core::storage::StorageMode::RamOnly,
            pins_storage_mode: crate::core::storage::StorageMode::Debounced,
            max_text_history: 200,
            max_text_kb: 1024,
            max_image_history: 16,
            max_image_mb: 10,
            max_total_image_mb: 48,
        }
    }
}

impl ClipboardConfig {
    pub fn clamped(&self) -> Self {
        let max_image_mb = self.max_image_mb.clamp(1, 32);
        let max_total_image_mb = self.max_total_image_mb.clamp(8, 256).max(max_image_mb);
        Self {
            history_storage_mode: self.history_storage_mode,
            pins_storage_mode: self.pins_storage_mode,
            max_text_history: self.max_text_history.clamp(10, 1000),
            max_text_kb: self.max_text_kb.clamp(64, 4096),
            max_image_history: self.max_image_history.clamp(0, 64),
            max_image_mb,
            max_total_image_mb,
        }
    }

    pub fn max_text_bytes(&self) -> usize {
        self.max_text_kb.clamp(64, 4096).saturating_mul(1024)
    }

    pub fn max_image_bytes(&self) -> usize {
        self.max_image_mb.clamp(1, 32).saturating_mul(1024 * 1024)
    }

    pub fn max_total_image_bytes(&self) -> usize {
        let single_mb = self.max_image_mb.clamp(1, 32);
        self.max_total_image_mb
            .clamp(8, 256)
            .max(single_mb)
            .saturating_mul(1024 * 1024)
    }
}

static CLIPBOARD_CONFIG_HOOK: OnceLock<Mutex<Option<fn(&ClipboardConfig)>>> = OnceLock::new();

pub fn register_clipboard_config_hook(hook: fn(&ClipboardConfig)) {
    let lock = CLIPBOARD_CONFIG_HOOK.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(hook);
    }
}

pub fn notify_clipboard_config_changed(cfg: &ClipboardConfig) {
    let hook = CLIPBOARD_CONFIG_HOOK
        .get()
        .and_then(|lock| lock.lock().ok())
        .and_then(|guard| *guard);
    if let Some(f) = hook {
        f(cfg);
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct AppConfig {
    /// "auto" (read `paths.theme_conf_file`, fall back to marshmellow-dark), a built-in preset key, or "custom"
    pub theme_preset: String,
    /// Optional imported custom palette hex colors (used when `theme_preset == "custom"`)
    pub custom_palette: Option<HashMap<String, String>>,
    /// Button visual style: "tonal", "outlined", "pill", "solid", "neon", or "ghost"
    pub button_style: String,
    /// Primary UI font family (default: bundled "Josefin Sans")
    pub ui_font: String,
    /// Global UI font size multiplier in [0.75, 1.35] (1.0 = 100%)
    pub font_scale: f64,
    /// Monospace / Nerd Font icon family (default: "MesloLGL Nerd Font")
    pub mono_font: String,
    pub power: PowerRowConfig,
    pub layout: LayoutConfig,
    pub visible_tabs: VisibleTabs,
    pub tools: ToolsConfig,
    pub paths: PathsConfig,
    pub hyprland: HyprlandConfig,
    pub bindings: BindingsConfig,
    pub theme_targets: ThemeTargetsConfig,
    /// Automatically extract & apply theme from selected wallpaper: "off", "dash", or "global"
    pub wallpaper_theme_sync: String,
    /// Mode used when auto-extracting theme from wallpaper: "dark" or "light"
    pub wallpaper_theme_mode: String,
    /// When false, active UI sound pack follows `button_style`; when true, uses `sound_style`
    pub sound_unlinked: bool,
    /// Sound pack key used when `sound_unlinked == true` ("" or "none" for Silent)
    pub sound_style: String,
    /// Dashboard UI sound effects volume in [0.0, 1.0]
    pub sound_volume: f64,
    /// Master toggle for dashboard UI sound effects
    pub sounds_enabled: bool,
    /// When false, active dashboard layout follows `button_style`'s optional `.layout`; when true, uses `layout_preset`
    pub layout_unlinked: bool,
    /// Layout preset key used when `layout_unlinked == true` ("classic-sidebar", "top-command-bar", "centered-dossier", "floating-hud", or "style:<key>")
    pub layout_preset: String,
    /// Master toggle for optional GLSL style shaders (`styles/<stylename>/shaders/*.frag`)
    pub shaders_enabled: bool,
    /// Shader frame rate cap: "30", "60", or "monitor"
    pub shader_fps_cap: String,
    /// When false, active shader pack follows `button_style`; when true, uses `shader_style`
    pub shader_unlinked: bool,
    /// Shader pack key used when `shader_unlinked == true` ("" or "none" for None)
    pub shader_style: String,
    /// GSK color-grading preset: "style", "none", "phosphor-green", "amber-crt", "sepia", "high-contrast", "monochrome", "cyber-cool", "warm-film"
    pub color_grade_preset: String,
    /// Strictly opt-in full-UI GLSL post-processing pass (`shaders/post.frag` or preset)
    pub post_process_enabled: bool,
    /// Post-processing preset: "style", "off", "crt", "chromatic", "bloom", "glitch"
    pub post_process_preset: String,
    /// Opt-in `@dash-kind: shell` module ID overriding the dashboard shell geometry.
    /// Empty string = standard Lily Dashboard shell (Classic Sidebar or `.layout`).
    pub active_shell: String,
    pub notifications: NotificationsConfig,
    pub switcher: SwitcherConfig,
    pub audio: AudioConfig,
    pub clipboard: ClipboardConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme_preset: "auto".to_string(),
            custom_palette: None,
            button_style: "tonal".to_string(),
            ui_font: "Josefin Sans".to_string(),
            font_scale: 1.0,
            mono_font: "MesloLGL Nerd Font".to_string(),
            power: PowerRowConfig::default(),
            layout: LayoutConfig::default(),
            visible_tabs: VisibleTabs::default(),
            tools: ToolsConfig::default(),
            paths: PathsConfig::default(),
            hyprland: HyprlandConfig::default(),
            bindings: BindingsConfig::default(),
            theme_targets: ThemeTargetsConfig::default(),
            wallpaper_theme_sync: "off".to_string(),
            wallpaper_theme_mode: "dark".to_string(),
            sound_unlinked: false,
            sound_style: String::new(),
            sound_volume: 0.70,
            sounds_enabled: true,
            layout_unlinked: false,
            layout_preset: String::new(),
            shaders_enabled: true,
            shader_fps_cap: "60".to_string(),
            shader_unlinked: false,
            shader_style: String::new(),
            color_grade_preset: "style".to_string(),
            post_process_enabled: false,
            post_process_preset: "style".to_string(),
            active_shell: String::new(),
            notifications: NotificationsConfig::default(),
            switcher: SwitcherConfig::default(),
            audio: AudioConfig::default(),
            clipboard: ClipboardConfig::default(),
        }
    }
}

static CONFIG_STATE: OnceLock<Mutex<AppConfig>> = OnceLock::new();

pub fn config_path() -> PathBuf {
    let mut path = crate::core::xdg_config_dir();
    path.push("lily-dashboard");
    let _ = fs::create_dir_all(&path);
    path.push("config.json");
    path
}

pub fn theme_hook_path() -> PathBuf {
    let mut path = crate::core::xdg_config_dir();
    path.push("lily-dashboard");
    let _ = fs::create_dir_all(&path);
    path.push("theme-hook.sh");
    path
}

pub fn expand_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/") {
        crate::core::home_dir().join(rest)
    } else if trimmed == "~" {
        crate::core::home_dir()
    } else {
        PathBuf::from(trimmed)
    }
}

pub fn bin_exists(name: &str) -> bool {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in path_var.split(':') {
            let p = Path::new(dir).join(name);
            if p.is_file() {
                return true;
            }
        }
    }
    false
}

fn load_from_disk() -> AppConfig {
    let path = config_path();
    if let Ok(data) = fs::read_to_string(&path) {
        if let Ok(mut parsed) = serde_json::from_str::<AppConfig>(&data) {
            parsed.hyprland.rounding_scale = parsed.hyprland.rounding_scale.clamp(0.0, 1.0);
            parsed.hyprland.glass_opacity = parsed.hyprland.glass_opacity.clamp(0.30, 1.0);
            if parsed.hyprland.hypr_max_rounding <= 0 {
                parsed.hyprland.hypr_max_rounding = 20;
            }
            parsed.power.count = parsed.power.count.clamp(1, 3);
            parsed.layout.panel_width = parsed.layout.panel_width.clamp(340, 560);
            if parsed.layout.sidebar_items.is_empty() {
                // Migrate legacy visible_tabs into sidebar_items cleanly
                let v = &parsed.visible_tabs;
                let keep = |id: &str| match id {
                    "favs" => v.favorites,
                    "clipboard" => v.clipboard,
                    "plans" => v.plans,
                    "calendar" => v.calendar,
                    "timers" => v.timers,
                    "music" => v.music,
                    "drive" => v.drive,
                    "passwords" => v.passwords,
                    "locker" => v.locker,
                    _ => true,
                };
                parsed.layout.sidebar_items = DEFAULT_SIDEBAR_ITEMS
                    .iter()
                    .filter(|&&item| item == "---" || keep(item))
                    .map(|s| s.to_string())
                    .collect();
            }
            sync_visible_tabs_from_sidebar(&mut parsed);
            if !parsed.font_scale.is_finite() || parsed.font_scale <= 0.0 {
                parsed.font_scale = 1.0;
            }
            parsed.font_scale = parsed.font_scale.clamp(0.75, 1.50);
            parsed.notifications.default_timeout_ms =
                parsed.notifications.default_timeout_ms.clamp(1000, 30000);
            parsed.notifications.max_visible_toasts =
                parsed.notifications.max_visible_toasts.clamp(1, 8);
            parsed.notifications.max_history = parsed.notifications.max_history.clamp(10, 500);
            sanitize_audio_and_switcher(&mut parsed);
            let hyprlua_active = match parsed.tools.hypr_dispatch_mode.as_str() {
                "hyprlua" => true,
                "classic" => false,
                _ => has_hyprlua_config(),
            };
            let cur_path = expand_path(&parsed.paths.keybinds_file);
            let cur_empty = parsed.paths.keybinds_file.trim().is_empty();
            let cur_missing = cur_empty || !cur_path.is_file();
            let cur_is_wrong_hyprland_conf = hyprlua_active
                && cur_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.eq_ignore_ascii_case("hyprland.conf"))
                    .unwrap_or(false);
            let cur_is_wrong_lua_in_classic = parsed.tools.hypr_dispatch_mode == "classic"
                && cur_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("lua"))
                    .unwrap_or(false);
            if cur_missing || cur_is_wrong_hyprland_conf || cur_is_wrong_lua_in_classic {
                let detected = detect_default_keybinds_file_for(hyprlua_active);
                if (expand_path(&detected).is_file()
                    || cur_empty
                    || cur_is_wrong_hyprland_conf
                    || cur_is_wrong_lua_in_classic)
                    && detected != parsed.paths.keybinds_file
                {
                    parsed.paths.keybinds_file = detected;
                    save_to_disk(&parsed);
                }
            }
            return parsed;
        }
    }
    let fresh = AppConfig::default();
    save_to_disk(&fresh);
    fresh
}

fn save_to_disk(cfg: &AppConfig) {
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let _ = fs::write(config_path(), json);
    }
}

pub fn get() -> AppConfig {
    let lock = CONFIG_STATE.get_or_init(|| Mutex::new(load_from_disk()));
    lock.lock().map(|g| g.clone()).unwrap_or_default()
}

pub fn update<F: FnOnce(&mut AppConfig)>(f: F) -> AppConfig {
    let snapshot = update_in_memory(f);
    save_to_disk(&snapshot);
    snapshot
}

pub fn update_in_memory<F: FnOnce(&mut AppConfig)>(f: F) -> AppConfig {
    let lock = CONFIG_STATE.get_or_init(|| Mutex::new(load_from_disk()));
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard);
    guard.hyprland.rounding_scale = guard.hyprland.rounding_scale.clamp(0.0, 1.0);
    guard.hyprland.glass_opacity = guard.hyprland.glass_opacity.clamp(0.30, 1.0);
    guard.notifications.default_timeout_ms =
        guard.notifications.default_timeout_ms.clamp(1000, 30000);
    guard.notifications.max_visible_toasts =
        guard.notifications.max_visible_toasts.clamp(1, 8);
    guard.notifications.max_history = guard.notifications.max_history.clamp(10, 500);
    guard.clipboard = guard.clipboard.clamped();
    sanitize_audio_and_switcher(&mut guard);
    guard.clone()
}

pub fn flush_to_disk() {
    let snapshot = get();
    save_to_disk(&snapshot);
}

pub fn reload_from_disk() -> AppConfig {
    let fresh = load_from_disk();
    let lock = CONFIG_STATE.get_or_init(|| Mutex::new(fresh.clone()));
    if let Ok(mut guard) = lock.lock() {
        *guard = fresh.clone();
    }
    fresh
}

// ==========================================
// BUILT-IN FALLBACK THEME PRESETS
// ==========================================

#[derive(Clone, Copy)]
pub struct BuiltinTheme {
    pub key: &'static str,
    pub name: &'static str,
    pub mode: &'static str,
    pub bg_main: &'static str,
    pub bg_pill: &'static str,
    pub bg_recessed: &'static str,
    pub bg_contrast: &'static str,
    pub fg_main: &'static str,
    pub fg_muted: &'static str,
    pub accent: &'static str,
    pub selection: &'static str,
    pub magenta: &'static str,
}

pub const BUILTIN_THEMES: &[BuiltinTheme] = &[
    BuiltinTheme {
        key: "marshmellow-dark",
        name: "Marshmellow (Dark)",
        mode: "dark",
        bg_main: "1c161e",
        bg_pill: "2a202d",
        bg_recessed: "141016",
        bg_contrast: "110d13",
        fg_main: "fee4ff",
        fg_muted: "a884a6",
        accent: "e975ca",
        selection: "bf40a1",
        magenta: "ffc2ff",
    },
    BuiltinTheme {
        key: "marshmellow-light",
        name: "Marshmellow (Light)",
        mode: "light",
        bg_main: "fee4ff",
        bg_pill: "f8d4ff",
        bg_recessed: "f3c6fb",
        bg_contrast: "ffffff",
        fg_main: "332936",
        fg_muted: "7a5e80",
        accent: "d45cb4",
        selection: "ef96d9",
        magenta: "bf40a1",
    },
    BuiltinTheme {
        key: "catppuccin-mocha",
        name: "Catppuccin Mocha",
        mode: "dark",
        bg_main: "1e1e2e",
        bg_pill: "313244",
        bg_recessed: "181825",
        bg_contrast: "11111b",
        fg_main: "cdd6f4",
        fg_muted: "a6adc8",
        accent: "cba6f7",
        selection: "89b4fa",
        magenta: "f5c2e7",
    },
    BuiltinTheme {
        key: "nord",
        name: "Nord",
        mode: "dark",
        bg_main: "2e3440",
        bg_pill: "3b4252",
        bg_recessed: "272c36",
        bg_contrast: "222630",
        fg_main: "eceff4",
        fg_muted: "9aa7bd",
        accent: "88c0d0",
        selection: "5e81ac",
        magenta: "8fbcbb",
    },
    BuiltinTheme {
        key: "gruvbox-dark",
        name: "Gruvbox Dark",
        mode: "dark",
        bg_main: "282828",
        bg_pill: "3c3836",
        bg_recessed: "1d2021",
        bg_contrast: "17191a",
        fg_main: "ebdbb2",
        fg_muted: "a89984",
        accent: "fe8019",
        selection: "d65d0e",
        magenta: "fabd2f",
    },
    BuiltinTheme {
        key: "gruvbox-light",
        name: "Gruvbox Light",
        mode: "light",
        bg_main: "fbf1c7",
        bg_pill: "ebdbb2",
        bg_recessed: "f2e5bc",
        bg_contrast: "ffffff",
        fg_main: "3c3836",
        fg_muted: "7c6f64",
        accent: "d65d0e",
        selection: "d79921",
        magenta: "b16286",
    },
    BuiltinTheme {
        key: "catppuccin-macchiato",
        name: "Catppuccin Macchiato",
        mode: "dark",
        bg_main: "24273a",
        bg_pill: "363a4f",
        bg_recessed: "1e2030",
        bg_contrast: "181926",
        fg_main: "cad3f5",
        fg_muted: "a5adcb",
        accent: "c6a0f6",
        selection: "8aadf4",
        magenta: "f5bde6",
    },
    BuiltinTheme {
        key: "catppuccin-latte",
        name: "Catppuccin Latte",
        mode: "light",
        bg_main: "eff1f5",
        bg_pill: "e6e9ef",
        bg_recessed: "dce0e8",
        bg_contrast: "ffffff",
        fg_main: "4c4f69",
        fg_muted: "6c6f85",
        accent: "8839ef",
        selection: "7287fd",
        magenta: "ea76cb",
    },
    BuiltinTheme {
        key: "rose-pine",
        name: "Rosé Pine",
        mode: "dark",
        bg_main: "191724",
        bg_pill: "26233a",
        bg_recessed: "1f1d2e",
        bg_contrast: "13111c",
        fg_main: "e0def4",
        fg_muted: "908caa",
        accent: "ebbcba",
        selection: "c4a7e7",
        magenta: "eb6f92",
    },
    BuiltinTheme {
        key: "rose-pine-dawn",
        name: "Rosé Pine Dawn",
        mode: "light",
        bg_main: "faf4ed",
        bg_pill: "f2e9e1",
        bg_recessed: "fffaf3",
        bg_contrast: "ffffff",
        fg_main: "575279",
        fg_muted: "797593",
        accent: "d7827e",
        selection: "907aa9",
        magenta: "b4637a",
    },
    BuiltinTheme {
        key: "tokyo-night",
        name: "Tokyo Night",
        mode: "dark",
        bg_main: "1a1b26",
        bg_pill: "24283b",
        bg_recessed: "16161e",
        bg_contrast: "101118",
        fg_main: "c0caf5",
        fg_muted: "565f89",
        accent: "7aa2f7",
        selection: "3d59a1",
        magenta: "bb9af7",
    },
    BuiltinTheme {
        key: "dracula",
        name: "Dracula",
        mode: "dark",
        bg_main: "282a36",
        bg_pill: "44475a",
        bg_recessed: "21222c",
        bg_contrast: "191a21",
        fg_main: "f8f8f2",
        fg_muted: "6272a4",
        accent: "bd93f9",
        selection: "6272a4",
        magenta: "ff79c6",
    },
    BuiltinTheme {
        key: "everforest-dark",
        name: "Everforest Dark",
        mode: "dark",
        bg_main: "2d353b",
        bg_pill: "3d484d",
        bg_recessed: "232a2e",
        bg_contrast: "1e2326",
        fg_main: "d3c6aa",
        fg_muted: "859289",
        accent: "a7c080",
        selection: "543a48",
        magenta: "d699b6",
    },
    BuiltinTheme {
        key: "kanagawa",
        name: "Kanagawa Wave",
        mode: "dark",
        bg_main: "1f1f28",
        bg_pill: "2a2a37",
        bg_recessed: "16161d",
        bg_contrast: "121218",
        fg_main: "dcd7ba",
        fg_muted: "727169",
        accent: "7e9cd8",
        selection: "2d4f67",
        magenta: "957fb8",
    },
    BuiltinTheme {
        key: "one-dark",
        name: "One Dark",
        mode: "dark",
        bg_main: "282c34",
        bg_pill: "353b45",
        bg_recessed: "21252b",
        bg_contrast: "181a1f",
        fg_main: "abb2bf",
        fg_muted: "5c6370",
        accent: "61afef",
        selection: "3e4451",
        magenta: "c678dd",
    },
    BuiltinTheme {
        key: "solarized-dark",
        name: "Solarized Dark",
        mode: "dark",
        bg_main: "002b36",
        bg_pill: "073642",
        bg_recessed: "00212b",
        bg_contrast: "001a22",
        fg_main: "eee8d5",
        fg_muted: "839496",
        accent: "2aa198",
        selection: "268bd2",
        magenta: "d33682",
    },
    BuiltinTheme {
        key: "oled-pitch",
        name: "OLED Pitch",
        mode: "dark",
        bg_main: "000000",
        bg_pill: "121218",
        bg_recessed: "08080c",
        bg_contrast: "000000",
        fg_main: "f2f4f8",
        fg_muted: "787c99",
        accent: "7dcfff",
        selection: "3d59a1",
        magenta: "bb9af7",
    },
];

pub fn resolve_theme_colors(cfg: &AppConfig) -> HashMap<String, String> {
    let mut map = HashMap::new();

    let apply_builtin = |map: &mut HashMap<String, String>, t: &BuiltinTheme| {
        map.insert("bg_main".into(), t.bg_main.into());
        map.insert("bg_pill".into(), t.bg_pill.into());
        map.insert("bg_recessed".into(), t.bg_recessed.into());
        map.insert("bg_contrast".into(), t.bg_contrast.into());
        map.insert("fg_main".into(), t.fg_main.into());
        map.insert("fg_muted".into(), t.fg_muted.into());
        map.insert("accent".into(), t.accent.into());
        map.insert("selection".into(), t.selection.into());
        map.insert("magenta".into(), t.magenta.into());
    };

    // Start with Marshmellow Dark as fallback defaults
    apply_builtin(&mut map, &BUILTIN_THEMES[0]);

    if cfg.theme_preset == "custom" {
        if let Some(ref custom) = cfg.custom_palette {
            for (k, v) in custom {
                map.insert(k.clone(), v.trim_start_matches('#').to_string());
            }
            return map;
        }
    }

    if cfg.theme_preset != "auto" {
        if let Some(preset) = BUILTIN_THEMES.iter().find(|t| t.key == cfg.theme_preset) {
            apply_builtin(&mut map, preset);
            return map;
        }
    }

    // "auto": read external theme file if present (e.g. ~/.config/theme-switch/current.conf)
    let path = expand_path(&cfg.paths.theme_conf_file);
    if let Ok(content) = fs::read_to_string(&path) {
        for line in content.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if let Some((k, v)) = line.split_once('=') {
                map.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
    }

    map
}

// ==========================================
// HYPRLAND IPC & AUTO-DETECT DISPATCHERS
// ==========================================

pub fn is_hyprlua() -> bool {
    let mode = get().tools.hypr_dispatch_mode;
    match mode.as_str() {
        "hyprlua" => true,
        "classic" => false,
        _ => has_hyprlua_config(),
    }
}

pub fn resolve_keybinds_file() -> PathBuf {
    let cfg = get();
    let hyprlua_active = is_hyprlua();
    let cur_raw = cfg.paths.keybinds_file.trim();
    let cur_path = expand_path(cur_raw);
    let is_wrong_hyprland_conf = hyprlua_active
        && cur_path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.eq_ignore_ascii_case("hyprland.conf"))
            .unwrap_or(false);
    let is_wrong_lua_in_classic = cfg.tools.hypr_dispatch_mode == "classic"
        && cur_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("lua"))
            .unwrap_or(false);

    if cur_raw.is_empty() || is_wrong_hyprland_conf || is_wrong_lua_in_classic {
        let detected = detect_default_keybinds_file_for(hyprlua_active);
        if detected != cfg.paths.keybinds_file {
            update(|c| c.paths.keybinds_file = detected.clone());
        }
        return expand_path(&detected);
    }
    cur_path
}

pub fn hypr_focus_workspace(ws: &str) {
    if is_hyprlua() {
        let lua = if ws.parse::<i32>().is_ok() {
            format!("hl.dsp.focus({{ workspace = {} }})", ws)
        } else {
            format!("hl.dsp.focus({{ workspace = \"{}\" }})", ws)
        };
        let _ = Command::new("hyprctl").args(["dispatch", &lua]).spawn();
    } else {
        let _ = Command::new("hyprctl")
            .args(["dispatch", "workspace", ws])
            .spawn();
    }
}

pub fn hypr_focus_window(address: &str) {
    if is_hyprlua() {
        let lua = format!("hl.dsp.focus({{ window = \"address:{}\" }})", address);
        let _ = Command::new("hyprctl").args(["dispatch", &lua]).spawn();
    } else {
        let target = format!("address:{}", address);
        let _ = Command::new("hyprctl")
            .args(["dispatch", "focuswindow", &target])
            .spawn();
    }
}

pub fn hypr_close_window(address: &str) {
    if is_hyprlua() {
        let lua = format!(
            "hl.dsp.window.close({{ window = \"address:{}\" }})",
            address
        );
        let _ = Command::new("hyprctl").args(["dispatch", &lua]).spawn();
    } else {
        let target = format!("address:{}", address);
        let _ = Command::new("hyprctl")
            .args(["dispatch", "closewindow", &target])
            .spawn();
    }
}

pub fn hypr_focus_monitor(name: &str) {
    if is_hyprlua() {
        let lua = format!("hl.dsp.focus({{ monitor = \"{}\" }})", name);
        let _ = Command::new("hyprctl").args(["dispatch", &lua]).spawn();
    } else {
        let _ = Command::new("hyprctl")
            .args(["dispatch", "focusmonitor", name])
            .spawn();
    }
}

pub fn hypr_exec_with_rules(rules: &str, cmd: &str) {
    if is_hyprlua() {
        let lua = format!(
            "hl.dsp.exec_cmd(\"[{}] {}\")",
            rules,
            cmd.replace('"', "\\\"")
        );
        let _ = Command::new("hyprctl").args(["dispatch", &lua]).spawn();
    } else {
        let arg = format!("[{}] {}", rules, cmd);
        let _ = Command::new("hyprctl")
            .args(["dispatch", "exec", &arg])
            .spawn();
    }
}

fn lua_value_literal(raw_val: &str) -> String {
    let t = raw_val.trim();
    if t == "true" || t == "false" || t.parse::<f64>().is_ok() {
        t.to_string()
    } else {
        format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn lua_nested_config_expr(key: &str, raw_val: &str) -> String {
    let parts: Vec<&str> = key.split([':', '.']).filter(|s| !s.is_empty()).collect();
    let mut expr = lua_value_literal(raw_val);
    for part in parts.iter().rev() {
        expr = format!("{{ {} = {} }}", part, expr);
    }
    format!("hl.config({})", expr)
}

pub fn resolve_border_color_hex(spec: &str, palette: &HashMap<String, String>) -> String {
    let trimmed = spec.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "accent" | "accent1" => palette
            .get("accent")
            .or_else(|| palette.get("accent1"))
            .map(|s| s.trim_start_matches('#').to_string())
            .unwrap_or_else(|| "e975ca".to_string()),
        "accent2" | "magenta" => palette
            .get("magenta")
            .or_else(|| palette.get("accent2"))
            .map(|s| s.trim_start_matches('#').to_string())
            .unwrap_or_else(|| "ffc2ff".to_string()),
        "selection" => palette
            .get("selection")
            .or_else(|| palette.get("accent1"))
            .map(|s| s.trim_start_matches('#').to_string())
            .unwrap_or_else(|| "bf40a1".to_string()),
        "fg_main" | "fg" => palette
            .get("fg_main")
            .map(|s| s.trim_start_matches('#').to_string())
            .unwrap_or_else(|| "fee4ff".to_string()),
        "bg_pill" | "surface" => palette
            .get("bg_pill")
            .or_else(|| palette.get("bg_dark"))
            .map(|s| s.trim_start_matches('#').to_string())
            .unwrap_or_else(|| "2a202d".to_string()),
        "bg_main" | "bg" => palette
            .get("bg_main")
            .map(|s| s.trim_start_matches('#').to_string())
            .unwrap_or_else(|| "1c161e".to_string()),
        _ => {
            let clean = trimmed.trim_start_matches('#');
            if clean.len() == 6 && clean.chars().all(|c| c.is_ascii_hexdigit()) {
                clean.to_ascii_lowercase()
            } else {
                "e975ca".to_string()
            }
        }
    }
}

pub fn hypr_active_border_value(h: &HyprlandConfig) -> Option<String> {
    let map = resolve_theme_colors(&get());
    let c1 = resolve_border_color_hex(&h.active_border_color1, &map);
    let c2 = resolve_border_color_hex(&h.active_border_color2, &map);
    let angle = h.active_border_angle.clamp(0, 360);

    match h.active_border_mode.as_str() {
        "solid" => Some(format!("rgba({}ee)", c1)),
        "gradient" => Some(format!("rgba({}ee) rgba({}ee) {}deg", c1, c2, angle)),
        _ => None,
    }
}

pub fn hypr_active_border_lua_literal(h: &HyprlandConfig) -> Option<String> {
    let map = resolve_theme_colors(&get());
    let c1 = resolve_border_color_hex(&h.active_border_color1, &map);
    let c2 = resolve_border_color_hex(&h.active_border_color2, &map);
    let angle = h.active_border_angle.clamp(0, 360);

    match h.active_border_mode.as_str() {
        "solid" => Some(format!("\"rgba({}ee)\"", c1)),
        "gradient" => Some(format!(
            "{{ colors = {{ \"rgba({}ee)\", \"rgba({}ee)\" }}, angle = {} }}",
            c1, c2, angle
        )),
        _ => None,
    }
}

pub fn apply_hyprland_border_config(h: &HyprlandConfig) {
    if is_hyprlua() {
        if let Some(lua_val) = hypr_active_border_lua_literal(h) {
            let lua = format!(
                "hl.config({{ general = {{ col = {{ active_border = {} }} }} }})",
                lua_val
            );
            let _ = Command::new("hyprctl").args(["eval", &lua]).spawn();
        }
    } else if let Some(val) = hypr_active_border_value(h) {
        let _ = Command::new("hyprctl")
            .args(["keyword", "general:col.active_border", &val])
            .spawn();
    }
}

pub fn hypr_keyword_command_args(key: &str, val: &str, hyprlua: bool) -> Vec<String> {
    if hyprlua {
        vec!["eval".to_string(), lua_nested_config_expr(key, val)]
    } else {
        vec!["keyword".to_string(), key.to_string(), val.to_string()]
    }
}

pub fn hypr_set_keyword(key: &str, val: &str) {
    if is_hyprlua() {
        let lua = lua_nested_config_expr(key, val);
        let _ = Command::new("hyprctl").args(["eval", &lua]).spawn();
    } else {
        let _ = Command::new("hyprctl").args(["keyword", key, val]).spawn();
    }
}

pub fn hypr_set_keyword_sync(key: &str, val: &str) -> bool {
    let args = hypr_keyword_command_args(key, val, is_hyprlua());
    Command::new("hyprctl")
        .args(&args)
        .output()
        .is_ok_and(|o| o.status.success())
}

pub trait HyprFocusIpc {
    fn get_follow_mouse(&mut self) -> Option<i32>;
    fn set_follow_mouse(&mut self, value: i32) -> bool;
    fn get_layers_hog_focus(&mut self) -> Option<bool>;
    fn set_layers_hog_focus(&mut self, enabled: bool) -> bool;
}

struct LiveHyprFocusIpc;

impl HyprFocusIpc for LiveHyprFocusIpc {
    fn get_follow_mouse(&mut self) -> Option<i32> {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
            return None;
        }
        hypr_get_option_i32("input:follow_mouse")
    }

    fn set_follow_mouse(&mut self, value: i32) -> bool {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
            return false;
        }
        hypr_set_keyword_sync("input:follow_mouse", &value.to_string())
    }

    fn get_layers_hog_focus(&mut self) -> Option<bool> {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
            return None;
        }
        hypr_get_option_bool("misc:layers_hog_keyboard_focus")
    }

    fn set_layers_hog_focus(&mut self, enabled: bool) -> bool {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
            return false;
        }
        hypr_set_keyword_sync(
            "misc:layers_hog_keyboard_focus",
            if enabled { "true" } else { "false" },
        )
    }
}

#[derive(Debug, Default)]
pub struct RunFollowMouseOverride {
    live_ipc: bool,
    active: bool,
    saved_follow_mouse: Option<i32>,
    saved_layers_hog_focus: Option<bool>,
}

impl RunFollowMouseOverride {
    pub fn new(live_ipc: bool) -> Self {
        Self {
            live_ipc,
            active: false,
            saved_follow_mouse: None,
            saved_layers_hog_focus: None,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn saved_follow_mouse(&self) -> Option<i32> {
        self.saved_follow_mouse
    }

    pub fn sync_with<B: HyprFocusIpc>(&mut self, want_override: bool, ipc: &mut B) -> bool {
        if want_override && !self.active {
            self.active = true;
            if self.saved_follow_mouse.is_none() {
                if let Some(orig) = ipc.get_follow_mouse() {
                    if orig != 0 && ipc.set_follow_mouse(0) {
                        self.saved_follow_mouse = Some(orig);
                    }
                }
            }
            if self.saved_layers_hog_focus.is_none() {
                if let Some(false) = ipc.get_layers_hog_focus() {
                    if ipc.set_layers_hog_focus(true) {
                        self.saved_layers_hog_focus = Some(false);
                    }
                }
            }
            true
        } else if !want_override && self.active {
            self.restore_with(ipc);
            true
        } else {
            false
        }
    }

    pub fn restore_with<B: HyprFocusIpc>(&mut self, ipc: &mut B) {
        self.active = false;
        if let Some(orig) = self.saved_follow_mouse.take() {
            let _ = ipc.set_follow_mouse(orig);
        }
        if let Some(orig_hog) = self.saved_layers_hog_focus.take() {
            let _ = ipc.set_layers_hog_focus(orig_hog);
        }
    }

    pub fn sync_live(&mut self, want_override: bool) -> bool {
        if !self.live_ipc {
            let changed = self.active != want_override;
            self.active = want_override;
            return changed;
        }
        self.sync_with(want_override, &mut LiveHyprFocusIpc)
    }

    pub fn restore_live(&mut self) {
        if self.live_ipc {
            self.restore_with(&mut LiveHyprFocusIpc);
        } else {
            self.active = false;
        }
    }
}

impl Drop for RunFollowMouseOverride {
    fn drop(&mut self) {
        self.restore_live();
    }
}

fn lua_string_literal(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!("\"{}\"", escaped)
}

fn hypr_device_lua_expr(device: &str, option: &str, value: &str) -> String {
    format!(
        "hl.device({{ name = {}, {} = {} }})",
        lua_string_literal(device),
        option,
        lua_value_literal(value)
    )
}

pub fn hypr_set_device_option(device: &str, classic_option: &str, lua_option: &str, value: &str) {
    if is_hyprlua() {
        run_hypr_device_command(
            vec![
                "eval".to_string(),
                hypr_device_lua_expr(device, lua_option, value),
            ],
            format!("Hyprlua input setting for '{}'", device),
        );
    } else {
        let key = format!("device[{}]:{}", device, classic_option);
        run_hypr_device_command(
            vec!["keyword".to_string(), key.clone(), value.to_string()],
            format!("Hyprland input setting '{}'", key),
        );
    }
}

fn run_hypr_device_command(args: Vec<String>, description: String) {
    std::thread::spawn(move || {
        let result = Command::new("hyprctl").args(&args).output();
        match result {
            Ok(output) if output.status.success() => {}
            Ok(output) => {
                let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
                let detail = if detail.is_empty() {
                    String::from_utf8_lossy(&output.stdout).trim().to_string()
                } else {
                    detail
                };
                eprintln!(
                    "failed to apply {} ({}): {}",
                    description, output.status, detail
                );
            }
            Err(error) => eprintln!("failed to run hyprctl for {}: {}", description, error),
        }
    });
}

pub fn list_hypr_input_devices() -> Result<Vec<HyprInputDevice>, String> {
    let output = Command::new("hyprctl")
        .args(["devices", "-j"])
        .output()
        .map_err(|error| format!("failed to run hyprctl devices -j: {}", error))?;
    if !output.status.success() {
        return Err(format!("hyprctl devices -j exited with {}", output.status));
    }
    parse_hypr_input_devices(&output.stdout)
}

fn parse_hypr_input_devices(output: &[u8]) -> Result<Vec<HyprInputDevice>, String> {
    let devices: serde_json::Value = serde_json::from_slice(output)
        .map_err(|error| format!("could not parse hyprctl devices output: {}", error))?;
    let mut result = Vec::new();
    if let Some(mice) = devices.get("mice").and_then(serde_json::Value::as_array) {
        for mouse in mice {
            let Some(name) = mouse
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
            else {
                continue;
            };
            let is_touchpad = mouse
                .get("isTouchpad")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or_else(|| name.to_ascii_lowercase().contains("touchpad"));
            result.push(HyprInputDevice {
                name: name.to_string(),
                is_touchpad,
            });
        }
    }
    result.sort_by(|left, right| left.name.cmp(&right.name));
    result.dedup_by(|left, right| left.name == right.name);
    Ok(result)
}

pub fn hypr_get_option_string(key: &str) -> Option<String> {
    let out = Command::new("hyprctl")
        .args(["getoption", key, "-j"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v.get("str")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

pub fn hypr_get_option_i32(key: &str) -> Option<i32> {
    let out = Command::new("hyprctl")
        .args(["getoption", key, "-j"])
        .output()
        .ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v.get("int").and_then(|x| x.as_i64()).map(|n| n as i32)
}

pub fn hypr_get_option_f64(key: &str) -> Option<f64> {
    let out = Command::new("hyprctl")
        .args(["getoption", key, "-j"])
        .output()
        .ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v.get("float").and_then(|x| x.as_f64())
}

pub fn hypr_get_option_bool(key: &str) -> Option<bool> {
    let out = Command::new("hyprctl")
        .args(["getoption", key, "-j"])
        .output()
        .ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v.get("int")
        .and_then(|x| x.as_i64())
        .map(|n| n != 0)
        .or_else(|| v.get("bool").and_then(|x| x.as_bool()))
}

/// Computes Hyprland's pixel rounding for a normalized scale `t` in `[0.0, 1.0]`,
/// proportional to `hypr_max_rounding`.
pub fn hypr_rounding_px(cfg: &HyprlandConfig) -> i32 {
    ((cfg.hypr_max_rounding.max(0) as f64) * cfg.rounding_scale.clamp(0.0, 1.0)).round() as i32
}

/// Applies all saved Hyprland tweaks live in one IPC call (supports both Hyprlua and classic Hyprland).
/// Runs `hyprctl reload` on a background thread and re-applies any saved live Hyprland
/// overrides (blur, rounding, gaps, opacity) right after so reloading bindings or themes
/// never resets your dashboard Hyprland tweaks.
pub fn hypr_reload_preserving_overrides() {
    let hypr = get().hyprland;
    std::thread::spawn(move || {
        let _ = Command::new("hyprctl").arg("reload").status();
        std::thread::sleep(std::time::Duration::from_millis(120));
        apply_hyprland_settings(&hypr);
    });
}

pub fn apply_hyprland_settings(h: &HyprlandConfig) {
    let mut pairs: Vec<(&str, String)> = Vec::new();
    let r_px = hypr_rounding_px(h);
    pairs.push(("decoration:rounding", r_px.to_string()));
    if let Some(v) = h.gaps_in {
        pairs.push(("general:gaps_in", v.to_string()));
    }
    if let Some(v) = h.gaps_out {
        pairs.push(("general:gaps_out", v.to_string()));
    }
    if let Some(v) = h.border_size {
        pairs.push(("general:border_size", v.to_string()));
    }
    if let Some(v) = h.blur_enabled {
        pairs.push((
            "decoration:blur:enabled",
            if v { "true" } else { "false" }.to_string(),
        ));
    }
    if let Some(v) = h.blur_size {
        pairs.push(("decoration:blur:size", v.to_string()));
    }
    if let Some(v) = h.blur_passes {
        pairs.push(("decoration:blur:passes", v.to_string()));
    }
    if let Some(v) = h.blur_shader_blend {
        pairs.push((
            "render:use_shader_blur_blend",
            if v { "true" } else { "false" }.to_string(),
        ));
    }
    if let Some(v) = h.blur_proportional {
        pairs.push((
            "decoration:blur:proportional",
            if v { "true" } else { "false" }.to_string(),
        ));
    }
    if let Some(v) = h.blur_xray {
        pairs.push((
            "decoration:blur:xray",
            if v { "true" } else { "false" }.to_string(),
        ));
    }
    if let Some(v) = h.blur_noise {
        pairs.push(("decoration:blur:noise", format!("{:.4}", v.clamp(0.0, 1.0))));
    }
    if let Some(v) = h.blur_contrast {
        pairs.push((
            "decoration:blur:contrast",
            format!("{:.3}", v.clamp(0.0, 2.0)),
        ));
    }
    if let Some(v) = h.blur_brightness {
        pairs.push((
            "decoration:blur:brightness",
            format!("{:.3}", v.clamp(0.0, 2.0)),
        ));
    }
    if let Some(v) = h.active_opacity {
        pairs.push(("decoration:active_opacity", format!("{:.2}", v)));
    }
    if let Some(v) = h.inactive_opacity {
        pairs.push(("decoration:inactive_opacity", format!("{:.2}", v)));
    }

    if is_hyprlua() {
        let mut lua_stmts: Vec<String> = pairs
            .iter()
            .map(|(k, v)| lua_nested_config_expr(k, v))
            .collect();
        if let Some(lua_val) = hypr_active_border_lua_literal(h) {
            lua_stmts.push(format!(
                "hl.config({{ general = {{ col = {{ active_border = {} }} }} }})",
                lua_val
            ));
        }
        if lua_stmts.is_empty() {
            return;
        }
        let script = lua_stmts.join("; ");
        let _ = Command::new("hyprctl").args(["eval", &script]).spawn();
    } else {
        let mut batch: Vec<String> = pairs
            .iter()
            .map(|(k, v)| format!("keyword {} {}", k, v))
            .collect();
        if let Some(border_val) = hypr_active_border_value(h) {
            batch.push(format!("keyword general:col.active_border {}", border_val));
        }
        if batch.is_empty() {
            return;
        }
        let _ = Command::new("hyprctl")
            .args(["--batch", &batch.join(" ; ")])
            .spawn();
    }

    if !h.monitor_scales.is_empty() {
        let connected = list_hypr_monitors();
        for (mon_name, &scale) in &h.monitor_scales {
            if connected.iter().any(|m| m.name == *mon_name)
                && scale.is_finite()
                && (0.5..=3.0).contains(&scale)
            {
                hypr_set_monitor_scale(mon_name, scale);
            }
        }
    }

    for (device, settings) in &h.input_devices {
        if let Some(value) = settings.sensitivity {
            hypr_set_device_option(
                device,
                "sensitivity",
                "sensitivity",
                &format!("{:.2}", value.clamp(-1.0, 1.0)),
            );
        }
        if let Some(value) = &settings.accel_profile {
            hypr_set_device_option(device, "accel_profile", "accel_profile", value);
        }
        if let Some(value) = settings.natural_scroll {
            let value = if value { "true" } else { "false" };
            hypr_set_device_option(device, "natural_scroll", "natural_scroll", value);
        }
        if let Some(value) = settings.tap_to_click {
            let value = if value { "true" } else { "false" };
            hypr_set_device_option(device, "tap-to-click", "tap_to_click", value);
        }
        if let Some(value) = settings.disable_while_typing {
            let value = if value { "true" } else { "false" };
            hypr_set_device_option(
                device,
                "disable_while_typing",
                "disable_while_typing",
                value,
            );
        }
    }
}

/// Executes a modular power action ("shutdown", "reboot", "logout", "suspend", "lock").
pub fn run_power_action(action: &str) {
    match action {
        "shutdown" => {
            let _ = Command::new("systemctl").arg("poweroff").spawn();
        }

        "reboot" => {
            let _ = Command::new("systemctl").arg("reboot").spawn();
        }
        "suspend" => {
            let _ = Command::new("systemctl").arg("suspend").spawn();
        }
        "logout" => {
            if is_hyprlua() {
                let _ = Command::new("hyprctl")
                    .args(["dispatch", "hl.dsp.exit()"])
                    .spawn();
            } else {
                let _ = Command::new("hyprctl").args(["dispatch", "exit"]).spawn();
            }
        }
        "lock" => {
            let custom = get().power.lock_cmd;
            if !custom.trim().is_empty() {
                let _ = Command::new("sh").args(["-c", custom.trim()]).spawn();
            } else if bin_exists("hyprlock") {
                let _ = Command::new("hyprlock").spawn();
            } else if bin_exists("swaylock") {
                let _ = Command::new("swaylock").spawn();
            } else {
                let _ = Command::new("loginctl").arg("lock-session").spawn();
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod hypr_control_tests {
    use super::*;

    #[test]
    fn parses_pointer_devices_and_identifies_touchpads() {
        let output = br#"{
            "mice": [
                {"name":"USB Mouse"},
                {"name":"Built-in Touchpad"},
                {"name":"USB Mouse"}
            ]
        }"#;
        let devices = parse_hypr_input_devices(output).unwrap();
        assert_eq!(
            devices,
            vec![
                HyprInputDevice {
                    name: "Built-in Touchpad".to_string(),
                    is_touchpad: true,
                },
                HyprInputDevice {
                    name: "USB Mouse".to_string(),
                    is_touchpad: false,
                },
            ]
        );
    }

    #[test]
    fn lua_device_setting_escapes_name_and_keeps_typed_value() {
        assert_eq!(
            hypr_device_lua_expr("mouse\"1", "sensitivity", "-0.5"),
            "hl.device({ name = \"mouse\\\"1\", sensitivity = -0.5 })"
        );
        assert_eq!(
            hypr_device_lua_expr("touchpad", "tap_to_click", "true"),
            "hl.device({ name = \"touchpad\", tap_to_click = true })"
        );
    }

    #[test]
    fn run_follow_mouse_override_saves_restores_and_supports_hyprlua_and_classic() {
        assert_eq!(
            hypr_keyword_command_args("input:follow_mouse", "0", true),
            vec![
                "eval".to_string(),
                "hl.config({ input = { follow_mouse = 0 } })".to_string()
            ]
        );
        assert_eq!(
            hypr_keyword_command_args("input:follow_mouse", "0", false),
            vec![
                "keyword".to_string(),
                "input:follow_mouse".to_string(),
                "0".to_string()
            ]
        );
        assert_eq!(
            hypr_keyword_command_args("misc:layers_hog_keyboard_focus", "true", true),
            vec![
                "eval".to_string(),
                "hl.config({ misc = { layers_hog_keyboard_focus = true } })".to_string()
            ]
        );

        struct MockFocusIpc {
            follow_mouse: i32,
            layers_hog: bool,
            writes: Vec<(String, String)>,
        }
        impl HyprFocusIpc for MockFocusIpc {
            fn get_follow_mouse(&mut self) -> Option<i32> {
                Some(self.follow_mouse)
            }
            fn set_follow_mouse(&mut self, value: i32) -> bool {
                self.follow_mouse = value;
                self.writes
                    .push(("input:follow_mouse".to_string(), value.to_string()));
                true
            }
            fn get_layers_hog_focus(&mut self) -> Option<bool> {
                Some(self.layers_hog)
            }
            fn set_layers_hog_focus(&mut self, enabled: bool) -> bool {
                self.layers_hog = enabled;
                self.writes.push((
                    "misc:layers_hog_keyboard_focus".to_string(),
                    enabled.to_string(),
                ));
                true
            }
        }

        let mut ipc = MockFocusIpc {
            follow_mouse: 1,
            layers_hog: false,
            writes: Vec::new(),
        };
        let mut ov = RunFollowMouseOverride::new(false);

        assert!(ov.sync_with(true, &mut ipc));
        assert!(ov.is_active());
        assert_eq!(ov.saved_follow_mouse(), Some(1));
        assert_eq!(ipc.follow_mouse, 0);
        assert!(ipc.layers_hog);
        assert_eq!(
            ipc.writes,
            vec![
                ("input:follow_mouse".to_string(), "0".to_string()),
                (
                    "misc:layers_hog_keyboard_focus".to_string(),
                    "true".to_string()
                ),
            ]
        );

        // Repeated true sync must not clobber saved values or issue redundant writes
        assert!(!ov.sync_with(true, &mut ipc));
        assert_eq!(ov.saved_follow_mouse(), Some(1));
        assert_eq!(ipc.writes.len(), 2);

        // Disabling restores exact prior user settings
        assert!(ov.sync_with(false, &mut ipc));
        assert!(!ov.is_active());
        assert_eq!(ov.saved_follow_mouse(), None);
        assert_eq!(ipc.follow_mouse, 1);
        assert!(!ipc.layers_hog);
        assert_eq!(
            &ipc.writes[2..],
            &[
                ("input:follow_mouse".to_string(), "1".to_string()),
                (
                    "misc:layers_hog_keyboard_focus".to_string(),
                    "false".to_string()
                ),
            ]
        );

        // When user already has follow_mouse = 0 and layers_hog = true, zero writes occur
        let mut noop_ipc = MockFocusIpc {
            follow_mouse: 0,
            layers_hog: true,
            writes: Vec::new(),
        };
        assert!(ov.sync_with(true, &mut noop_ipc));
        assert!(ov.sync_with(false, &mut noop_ipc));
        assert!(noop_ipc.writes.is_empty());
    }
}

// ==========================================
// BUNDLED JOSEFIN SANS (SIL OFL-1.1) & FONT DISCOVERY
// ==========================================

const JOSEFIN_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/JosefinSans-Regular.ttf");
const JOSEFIN_BOLD: &[u8] = include_bytes!("../../../assets/fonts/JosefinSans-Bold.ttf");
const JOSEFIN_ITALIC: &[u8] = include_bytes!("../../../assets/fonts/JosefinSans-Italic.ttf");
const JOSEFIN_BOLD_ITALIC: &[u8] = include_bytes!("../../../assets/fonts/JosefinSans-BoldItalic.ttf");
const JOSEFIN_OFL: &[u8] = include_bytes!("../../../assets/fonts/OFL.txt");

/// Ensures the bundled Josefin Sans font family is installed in
/// `~/.local/share/fonts/lily-dashboard/` if not already available on the system.
/// No-ops immediately on subsequent boots (zero extra SSD writes).
pub fn ensure_bundled_fonts() {
    let dest_dir = crate::core::xdg_data_dir().join("fonts").join("lily-dashboard");
    let marker = dest_dir.join("JosefinSans-Regular.ttf");
    if marker.is_file() {
        return;
    }

    // If Josefin Sans is already installed elsewhere on the system, skip writing
    if let Ok(out) = Command::new("fc-list").args([":", "family"]).output() {
        let stdout = String::from_utf8_lossy(&out.stdout);
        if stdout.lines().any(|l| {
            l.split(',')
                .any(|p| p.trim().eq_ignore_ascii_case("Josefin Sans"))
        }) {
            return;
        }
    }

    if fs::create_dir_all(&dest_dir).is_ok() {
        let _ = fs::write(dest_dir.join("JosefinSans-Regular.ttf"), JOSEFIN_REGULAR);
        let _ = fs::write(dest_dir.join("JosefinSans-Bold.ttf"), JOSEFIN_BOLD);
        let _ = fs::write(dest_dir.join("JosefinSans-Italic.ttf"), JOSEFIN_ITALIC);
        let _ = fs::write(
            dest_dir.join("JosefinSans-BoldItalic.ttf"),
            JOSEFIN_BOLD_ITALIC,
        );
        let _ = fs::write(dest_dir.join("OFL.txt"), JOSEFIN_OFL);
        let _ = Command::new("fc-cache")
            .args(["-f"])
            .arg(&dest_dir)
            .status();
    }
}

/// Loads all 4 faces of `Josefin Sans` from `~/.local/share/fonts/lily-dashboard/`
/// if present on disk, falling back to the embedded `assets/fonts/` TTF slices.
pub fn load_josefin_font_bytes() -> Vec<std::borrow::Cow<'static, [u8]>> {
    let dest_dir = crate::core::xdg_data_dir().join("fonts").join("lily-dashboard");
    let faces: [(&str, &'static [u8]); 4] = [
        ("JosefinSans-Regular.ttf", JOSEFIN_REGULAR),
        ("JosefinSans-Bold.ttf", JOSEFIN_BOLD),
        ("JosefinSans-Italic.ttf", JOSEFIN_ITALIC),
        ("JosefinSans-BoldItalic.ttf", JOSEFIN_BOLD_ITALIC),
    ];
    faces
        .into_iter()
        .map(|(file, fallback)| {
            let disk_path = dest_dir.join(file);
            if let Ok(bytes) = fs::read(&disk_path) {
                if !bytes.is_empty() {
                    return std::borrow::Cow::Owned(bytes);
                }
            }
            std::borrow::Cow::Borrowed(fallback)
        })
        .collect()
}

pub fn resolved_ui_font_name(cfg: &AppConfig) -> String {
    let trimmed = cfg.ui_font.trim();
    if trimmed.is_empty() {
        "Josefin Sans".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod font_tests {
    use super::*;

    #[test]
    fn loads_all_four_josefin_faces_and_resolves_default_ui_font() {
        let faces = load_josefin_font_bytes();
        assert_eq!(faces.len(), 4);
        for face in &faces {
            assert!(!face.is_empty());
        }

        let mut cfg = AppConfig::default();
        assert_eq!(resolved_ui_font_name(&cfg), "Josefin Sans");

        cfg.ui_font = "   ".to_string();
        assert_eq!(resolved_ui_font_name(&cfg), "Josefin Sans");

        cfg.ui_font = "Inter".to_string();
        assert_eq!(resolved_ui_font_name(&cfg), "Inter");

        assert_eq!(unescape_fontconfig_family(r"FOT\-Rodin Pro"), "FOT-Rodin Pro");
        assert_eq!(unescape_fontconfig_family(r"Foo\, Bar"), "Foo, Bar");
    }
}

pub fn unescape_fontconfig_family(raw: &str) -> String {
    raw.replace("\\-", "-").replace("\\,", ",")
}

/// Returns a sorted, deduplicated list of installed font families via `fc-list`.
pub fn list_installed_fonts() -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut fonts = Vec::new();
    let mut add = |name: &str| {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return;
        }
        let key = trimmed.to_lowercase();
        if seen.insert(key) {
            fonts.push(trimmed.to_string());
        }
    };

    add("Josefin Sans");
    if let Ok(out) = Command::new("fc-list").args([":", "family"]).output() {
        let stdout = String::from_utf8_lossy(&out.stdout);
        for line in stdout.lines() {
            if let Some(primary) = line.split(',').next() {
                let unescaped = unescape_fontconfig_family(primary);
                add(&unescaped);
            }
        }
    }

    fonts.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
    fonts
}

#[derive(Clone, Debug)]
pub struct HyprMonitorDetail {
    pub name: String,
    pub width: i64,
    pub height: i64,
    pub refresh: f64,
    pub x: i64,
    pub y: i64,
    pub scale: f64,
    pub transform: i64,
    pub workspace: String,
    pub focused: bool,
}

pub fn list_hypr_monitors() -> Vec<HyprMonitorDetail> {
    let mut monitors = Vec::new();
    if let Ok(output) = Command::new("hyprctl").args(["monitors", "-j"]).output() {
        if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
            if let Some(arr) = json.as_array() {
                for m in arr {
                    let name = m
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Monitor")
                        .to_string();
                    let width = m.get("width").and_then(|v| v.as_i64()).unwrap_or(0);
                    let height = m.get("height").and_then(|v| v.as_i64()).unwrap_or(0);
                    let refresh = m
                        .get("refreshRate")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(60.0);
                    let x = m.get("x").and_then(|v| v.as_i64()).unwrap_or(0);
                    let y = m.get("y").and_then(|v| v.as_i64()).unwrap_or(0);
                    let scale = m.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0);
                    let transform = m.get("transform").and_then(|v| v.as_i64()).unwrap_or(0);
                    let workspace = m
                        .get("activeWorkspace")
                        .and_then(|w| w.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("?")
                        .to_string();
                    let focused = m.get("focused").and_then(|v| v.as_bool()).unwrap_or(false);
                    monitors.push(HyprMonitorDetail {
                        name,
                        width,
                        height,
                        refresh,
                        x,
                        y,
                        scale,
                        transform,
                        workspace,
                        focused,
                    });
                }
            }
        }
    }
    monitors
}

fn format_scale_num(scale: f64) -> String {
    let clamped = scale.clamp(0.5, 3.0);
    let rounded = (clamped * 100.0).round() / 100.0;
    let s = format!("{:.2}", rounded);
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() {
        "1".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn hypr_set_monitor_scale(name: &str, scale: f64) {
    let scale_str = format_scale_num(scale);
    let monitors = list_hypr_monitors();
    let found = monitors.into_iter().find(|m| m.name == name);

    if is_hyprlua() {
        let esc_name = name.replace('\\', "\\\\").replace('"', "\\\"");
        let lua = if let Some(m) = found {
            format!(
                "hl.monitor({{ output = \"{}\", mode = \"{}x{}@{:.2}\", position = \"{}x{}\", scale = {}, transform = {} }})",
                esc_name, m.width, m.height, m.refresh, m.x, m.y, scale_str, m.transform
            )
        } else {
            format!(
                "hl.monitor({{ output = \"{}\", mode = \"preferred\", position = \"auto\", scale = {} }})",
                esc_name, scale_str
            )
        };
        let _ = Command::new("hyprctl").args(["eval", &lua]).spawn();
    } else {
        let rule = if let Some(m) = found {
            if m.transform != 0 {
                format!(
                    "{}, {}x{}@{:.2}, {}x{}, {}, transform, {}",
                    name, m.width, m.height, m.refresh, m.x, m.y, scale_str, m.transform
                )
            } else {
                format!(
                    "{}, {}x{}@{:.2}, {}x{}, {}",
                    name, m.width, m.height, m.refresh, m.x, m.y, scale_str
                )
            }
        } else {
            format!("{}, preferred, auto, {}", name, scale_str)
        };
        let _ = Command::new("hyprctl")
            .args(["keyword", "monitor", &rule])
            .spawn();
    }
}

/// Lists connected Hyprland monitor connector names (e.g. `["DP-3", "DVI-D-1"]`).
pub fn list_connected_monitors() -> Vec<String> {
    list_hypr_monitors().into_iter().map(|m| m.name).collect()
}

// ==========================================
// ONE-CLICK THEME SHARING (EXPORT / IMPORT JSON)
// ==========================================

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SharedTheme {
    pub palette: HashMap<String, String>,
    pub button_style: String,
    pub ui_font: String,
    pub font_scale: f64,
    pub rounding_scale: f64,
    pub glass_opacity: f64,
}

pub fn export_theme_json() -> String {
    let cfg = get();
    let palette = resolve_theme_colors(&cfg);
    let shared = SharedTheme {
        palette,
        button_style: cfg.button_style,
        ui_font: cfg.ui_font,
        font_scale: (cfg.font_scale * 100.0).round() / 100.0,
        rounding_scale: (cfg.hyprland.rounding_scale * 100.0).round() / 100.0,
        glass_opacity: (cfg.hyprland.glass_opacity * 100.0).round() / 100.0,
    };
    serde_json::to_string(&shared).unwrap_or_else(|_| "{}".to_string())
}

pub fn import_theme_json(raw: &str) -> Result<(), String> {
    let parsed: SharedTheme =
        serde_json::from_str(raw.trim()).map_err(|e| format!("Invalid theme JSON: {}", e))?;
    let updated = update(|c| {
        if !parsed.palette.is_empty() {
            c.theme_preset = "custom".to_string();
            c.custom_palette = Some(parsed.palette.clone());
        }
        if !parsed.button_style.trim().is_empty() {
            c.button_style = parsed.button_style.trim().to_string();
        }
        if !parsed.ui_font.trim().is_empty() {
            c.ui_font = parsed.ui_font.trim().to_string();
        }
        if parsed.font_scale.is_finite() && parsed.font_scale > 0.0 {
            c.font_scale = parsed.font_scale.clamp(0.75, 1.50);
        }
        if parsed.rounding_scale.is_finite() {
            c.hyprland.rounding_scale = parsed.rounding_scale.clamp(0.0, 1.0);
        }
        if parsed.glass_opacity.is_finite() {
            c.hyprland.glass_opacity = parsed.glass_opacity.clamp(0.35, 1.0);
        }
    });
    let r_px = hypr_rounding_px(&updated.hyprland);
    hypr_set_keyword("decoration:rounding", &r_px.to_string());
    Ok(())
}

// ==========================================
// FOLDER-BASED STYLE PACKAGES (`~/.config/lily-dashboard/styles/<stylename>/`)
// ==========================================

const BUILTIN_CSS_THEMES: &[(&str, &str)] = &[
    ("tonal.css", include_str!("../../../assets/css/tonal.css")),
    ("outlined.css", include_str!("../../../assets/css/outlined.css")),
    ("pill.css", include_str!("../../../assets/css/pill.css")),
    ("solid.css", include_str!("../../../assets/css/solid.css")),
    ("neon.css", include_str!("../../../assets/css/neon.css")),
    ("ghost.css", include_str!("../../../assets/css/ghost.css")),
];

pub const STARTER_SOUNDS_TEMPLATE: &str = "\
# Lily Dashboard UI Sound Pack\n\
# Drop audio files (.wav, .ogg, .flac, .mp3, .opus) into assets/sounds/\n\
# Syntax: event = assets/sounds/file.wav [@ 0.7]\n\
# Comma-separate multiple paths for random variations.\n\
#\n\
# dash_open = assets/sounds/open.wav\n\
# dash_close = assets/sounds/close.wav\n\
# button_hover = assets/sounds/hover.wav @ 0.45\n\
# button_click = assets/sounds/click.wav\n\
# tab_switch = assets/sounds/tab.wav\n\
# pane_open = assets/sounds/pane_open.wav\n\
# pane_close = assets/sounds/pane_close.wav\n\
# destructive_click = assets/sounds/warning.wav\n\
# vim_mode = assets/sounds/mode.wav\n\
# notif_low = assets/sounds/notif_low.wav @ 0.6\n\
# notif_normal = assets/sounds/notif_normal.wav @ 0.75\n\
# notif_critical = assets/sounds/notif_critical.wav @ 0.9\n";

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct StylePackageInfo {
    pub key: String,
    pub name: String,
    pub dir: PathBuf,
    pub css_path: PathBuf,
    pub sounds_path: PathBuf,
    pub layout_path: PathBuf,
    pub is_stock: bool,
    pub sound_count: usize,
    pub has_layout: bool,
    pub has_shaders: bool,
    pub shader_count: usize,
}

pub fn styles_dir() -> PathBuf {
    let dir = crate::core::xdg_config_dir()
        .join("lily-dashboard")
        .join("styles");
    let _ = fs::create_dir_all(&dir);
    dir
}

#[allow(dead_code)]
pub fn css_themes_dir() -> PathBuf {
    styles_dir()
}

pub fn sanitize_style_key(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .trim_end_matches(".css")
        .trim_end_matches(".sounds")
        .trim_end_matches(".layout")
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | '\0'))
        .collect();
    let trimmed = clean.trim_matches('.').trim();
    if trimmed.is_empty() {
        "tonal".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn style_dir(key: &str) -> PathBuf {
    styles_dir().join(sanitize_style_key(key))
}

/// Resolves `rel` against `base`, checking exact path first and falling back to
/// component-by-component case-insensitive matching (supports `Assets/Sounds/...` and
/// `assets/sounds/...` transparently on Linux).
pub fn resolve_case_insensitive(base: &Path, rel: &str) -> Option<PathBuf> {
    let clean_rel = rel.trim().trim_start_matches("./");
    if clean_rel.is_empty() {
        return None;
    }
    let exact = base.join(clean_rel);
    if exact.exists() {
        return Some(exact);
    }
    let mut cur = base.to_path_buf();
    for comp in Path::new(clean_rel).components() {
        match comp {
            std::path::Component::Normal(seg) => {
                let target = seg.to_string_lossy();
                let next_exact = cur.join(seg);
                if next_exact.exists() {
                    cur = next_exact;
                    continue;
                }
                let Ok(rd) = fs::read_dir(&cur) else {
                    return None;
                };
                let mut found = None;
                for entry in rd.flatten() {
                    let name = entry.file_name();
                    if name.to_string_lossy().eq_ignore_ascii_case(&target) {
                        found = Some(entry.path());
                        break;
                    }
                }
                cur = found?;
            }
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    if cur.exists() {
        Some(cur)
    } else {
        None
    }
}

pub fn style_css_path(key: &str) -> PathBuf {
    let clean = sanitize_style_key(key);
    let dir = style_dir(&clean);
    let named = dir.join(format!("{}.css", clean));
    if named.is_file() {
        return named;
    }
    let generic = dir.join("style.css");
    if generic.is_file() {
        return generic;
    }
    if let Ok(rd) = fs::read_dir(&dir) {
        let mut candidates: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("css"))
            .collect();
        candidates.sort();
        if let Some(first) = candidates.into_iter().next() {
            return first;
        }
    }
    named
}

pub fn style_sounds_path(key: &str) -> PathBuf {
    let clean = sanitize_style_key(key);
    let dir = style_dir(&clean);
    let named = dir.join(format!("{}.sounds", clean));
    if named.is_file() {
        return named;
    }
    let generic = dir.join("style.sounds");
    if generic.is_file() {
        return generic;
    }
    if let Ok(rd) = fs::read_dir(&dir) {
        let mut candidates: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("sounds"))
            .collect();
        candidates.sort();
        if let Some(first) = candidates.into_iter().next() {
            return first;
        }
    }
    named
}

pub fn style_layout_path(key: &str) -> PathBuf {
    let clean = sanitize_style_key(key);
    let dir = style_dir(&clean);
    let named = dir.join(format!("{}.layout", clean));
    if named.is_file() {
        return named;
    }
    let generic = dir.join("style.layout");
    if generic.is_file() {
        return generic;
    }
    if let Ok(rd) = fs::read_dir(&dir) {
        let mut candidates: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("layout"))
            .collect();
        candidates.sort();
        if let Some(first) = candidates.into_iter().next() {
            return first;
        }
    }
    named
}

pub fn style_has_layout(key: &str) -> bool {
    style_layout_path(key).is_file()
}

pub fn ensure_starter_layout_file(key: &str, template: &str) -> PathBuf {
    let clean = sanitize_style_key(key);
    let dir = style_dir(&clean);
    let _ = fs::create_dir_all(&dir);
    let p = style_layout_path(&clean);
    if !p.exists() {
        let _ = fs::write(&p, template);
    }
    p
}

pub fn style_sounds_dir(key: &str) -> PathBuf {
    let dir = style_dir(key);
    if let Some(found) = resolve_case_insensitive(&dir, "assets/sounds") {
        if found.is_dir() {
            return found;
        }
    }
    let sub = dir.join("assets").join("sounds");
    let _ = fs::create_dir_all(&sub);
    sub
}

#[allow(dead_code)]
pub fn style_images_dir(key: &str) -> PathBuf {
    let dir = style_dir(key);
    if let Some(found) = resolve_case_insensitive(&dir, "assets/images") {
        if found.is_dir() {
            return found;
        }
    }
    let sub = dir.join("assets").join("images");
    let _ = fs::create_dir_all(&sub);
    sub
}

pub fn style_shaders_dir_existing(key: &str) -> Option<PathBuf> {
    let dir = style_dir(key);
    resolve_case_insensitive(&dir, "shaders").filter(|p| p.is_dir())
}

pub fn ensure_style_shaders_dir(key: &str) -> PathBuf {
    if let Some(found) = style_shaders_dir_existing(key) {
        return found;
    }
    let sub = style_dir(key).join("shaders");
    let _ = fs::create_dir_all(&sub);
    sub
}

pub fn style_backdrop_shader_path(key: &str) -> Option<PathBuf> {
    let sdir = style_shaders_dir_existing(key)?;
    resolve_case_insensitive(&sdir, "backdrop.frag").filter(|p| p.is_file())
}

pub fn style_overlay_shader_path(key: &str) -> Option<PathBuf> {
    let sdir = style_shaders_dir_existing(key)?;
    resolve_case_insensitive(&sdir, "overlay.frag").filter(|p| p.is_file())
}

pub fn style_grade_conf_path(key: &str) -> Option<PathBuf> {
    let sdir = style_shaders_dir_existing(key)?;
    resolve_case_insensitive(&sdir, "grade.conf").filter(|p| p.is_file())
}

pub fn style_backdrop_wgsl_path(key: &str) -> Option<PathBuf> {
    let sdir = style_shaders_dir_existing(key)?;
    resolve_case_insensitive(&sdir, "backdrop.wgsl").filter(|p| p.is_file())
}

pub fn style_overlay_wgsl_path(key: &str) -> Option<PathBuf> {
    let sdir = style_shaders_dir_existing(key)?;
    resolve_case_insensitive(&sdir, "overlay.wgsl").filter(|p| p.is_file())
}

pub fn style_post_shader_path(key: &str) -> Option<PathBuf> {
    let sdir = style_shaders_dir_existing(key)?;
    resolve_case_insensitive(&sdir, "post.frag").filter(|p| p.is_file())
}

pub fn ensure_starter_shader_file(key: &str, filename: &str, template: &str) -> PathBuf {
    let sdir = ensure_style_shaders_dir(key);
    if let Some(existing) = resolve_case_insensitive(&sdir, filename).filter(|p| p.is_file()) {
        return existing;
    }
    let path = sdir.join(filename);
    if !path.exists() {
        let _ = fs::write(&path, template);
    }
    path
}

pub fn is_supported_audio_file(p: &Path) -> bool {
    matches!(
        p.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("wav" | "ogg" | "oga" | "flac" | "mp3" | "opus" | "aiff" | "m4a")
    )
}

fn format_style_display_name(key: &str, css_path: &Path) -> String {
    let mut display = key
        .split(|c| c == '-' || c == '_')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut ch = w.chars();
            match ch.next() {
                Some(f) => format!("{}{}", f.to_uppercase(), ch.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    if let Ok(raw) = fs::read_to_string(css_path) {
        for line in raw.lines().take(5) {
            if let Some(rest) = line.trim().strip_prefix("/*") {
                let inner = rest.trim_end_matches("*/").trim();
                if let Some(n) = inner.strip_prefix("@name") {
                    let n = n.trim();
                    if !n.is_empty() {
                        display = n.to_string();
                        break;
                    }
                }
            }
        }
    }
    if display.is_empty() {
        key.to_string()
    } else {
        display
    }
}

fn count_active_sound_bindings(sounds_path: &Path) -> usize {
    let Ok(raw) = fs::read_to_string(sounds_path) else {
        return 0;
    };
    raw.lines()
        .filter(|line| {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
                return false;
            }
            if let Some((_, v)) = t.split_once('=') {
                let val = v.split(" #").next().unwrap_or(v).trim();
                !val.is_empty() && !val.eq_ignore_ascii_case("none")
            } else {
                false
            }
        })
        .count()
}

fn ensure_style_skeleton(dir: &Path, stem: &str, css_content: Option<&str>) {
    let _ = fs::create_dir_all(dir);
    if resolve_case_insensitive(dir, "assets/sounds").is_none() {
        let _ = fs::create_dir_all(dir.join("assets").join("sounds"));
    }
    if resolve_case_insensitive(dir, "assets/images").is_none() {
        let _ = fs::create_dir_all(dir.join("assets").join("images"));
    }
    if let Some(css) = css_content {
        let css_dest = dir.join(format!("{}.css", stem));
        if !css_dest.exists() {
            let _ = fs::write(&css_dest, css);
        }
    }
    let sounds_dest = dir.join(format!("{}.sounds", stem));
    if !sounds_dest.exists() {
        let _ = fs::write(&sounds_dest, STARTER_SOUNDS_TEMPLATE);
    }
}

/// Ensures the 6 stock styles exist in `~/.config/lily-dashboard/styles/<name>/` and
/// non-destructively migrates any custom legacy `~/.config/lily-dashboard/themes/css/*.css`
/// files into their own style folders with `assets/sounds/`, `assets/images/`, and `.sounds`.
pub fn ensure_builtin_styles() {
    let sdir = styles_dir();
    for &(fname, content) in BUILTIN_CSS_THEMES {
        let stem = fname.strip_suffix(".css").unwrap_or(fname);
        let dir = sdir.join(stem);
        ensure_style_skeleton(&dir, stem, Some(content));
    }

    let legacy_dir = crate::core::xdg_config_dir()
        .join("lily-dashboard")
        .join("themes")
        .join("css");
    if let Ok(rd) = fs::read_dir(&legacy_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("css") {
                continue;
            }
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let target_dir = sdir.join(stem);
            if !target_dir.exists() {
                if let Ok(raw) = fs::read_to_string(&p) {
                    ensure_style_skeleton(&target_dir, stem, Some(&raw));
                }
            }
        }
    }
}

#[allow(dead_code)]
pub fn ensure_builtin_css_themes() {
    ensure_builtin_styles();
}

pub fn list_styles() -> Vec<StylePackageInfo> {
    ensure_builtin_styles();
    let dir = styles_dir();
    let mut out = Vec::new();
    let stock_order = ["tonal", "outlined", "pill", "solid", "neon", "ghost"];

    if let Ok(rd) = fs::read_dir(&dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let Some(key) = p
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| s.to_string())
            else {
                continue;
            };
            if key.starts_with('.') {
                continue;
            }
            let css_path = style_css_path(&key);
            if !css_path.is_file() {
                continue;
            }
            let sounds_path = style_sounds_path(&key);
            let layout_path = style_layout_path(&key);
            let has_layout = layout_path.is_file();
            let name = format_style_display_name(&key, &css_path);
            let is_stock = stock_order.contains(&key.as_str());
            let sound_count = count_active_sound_bindings(&sounds_path);
            let shader_count = [
                style_backdrop_wgsl_path(&key).is_some(),
                style_overlay_wgsl_path(&key).is_some(),
                style_backdrop_shader_path(&key).is_some(),
                style_overlay_shader_path(&key).is_some(),
                style_grade_conf_path(&key).is_some(),
                style_post_shader_path(&key).is_some(),
            ]
            .into_iter()
            .filter(|&b| b)
            .count();
            let has_shaders = shader_count > 0;
            out.push(StylePackageInfo {
                key,
                name,
                dir: p,
                css_path,
                sounds_path,
                layout_path,
                is_stock,
                sound_count,
                has_layout,
                has_shaders,
                shader_count,
            });
        }
    }

    out.sort_by(|a, b| {
        let ia = stock_order.iter().position(|&s| s == a.key).unwrap_or(99);
        let ib = stock_order.iter().position(|&s| s == b.key).unwrap_or(99);
        ia.cmp(&ib)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

pub fn list_css_themes() -> Vec<(String, String)> {
    list_styles().into_iter().map(|s| (s.key, s.name)).collect()
}

pub fn create_new_style(raw_name: &str) -> Result<String, String> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return Err("Enter a style name first.".to_string());
    }
    let mut key = String::new();
    let mut prev_dash = false;
    for c in trimmed.chars() {
        if c.is_ascii_alphanumeric() {
            key.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if (c == ' ' || c == '-' || c == '_') && !prev_dash && !key.is_empty() {
            key.push('-');
            prev_dash = true;
        }
    }
    let key = key.trim_matches('-').to_string();
    if key.is_empty() {
        return Err("Style name must contain letters or numbers.".to_string());
    }

    let dir = style_dir(&key);
    if dir.exists() {
        return Err(format!("Style '{}' already exists.", key));
    }

    let starter_css = format!(
        "/* @name {} */\n\n\
         /* Customize colors using @bg_main, @bg_recessed, @fg_main, @accent, @accent2, @selection */\n\
         /* Reference local images with: url(\"assets/images/banner.png\") */\n\n\
         .plan-fmt-btn, .power-btn, .fav-item-btn, .sidebar-nav-btn {{\n    \
             background-color: @fg_08;\n    \
             border: 1px solid @accent_38;\n    \
             border-radius: 8px;\n\
         }}\n\n\
         .plan-fmt-btn.active, .sidebar-nav-btn.selected, .fav-item-btn.pinned {{\n    \
             background-color: @accent_24;\n    \
             border-color: @accent2;\n\
         }}\n",
        trimmed
    );
    ensure_style_skeleton(&dir, &key, Some(&starter_css));
    Ok(key)
}

/// Lists supported audio files in a style's `assets/sounds/` folder (up to 1 subdirectory deep)
/// as relative paths usable in `<stylename>.sounds` (e.g. `assets/sounds/click.wav`).
pub fn list_style_sound_files(key: &str) -> Vec<String> {
    let base_dir = style_dir(key);
    let sounds_dir = style_sounds_dir(key);
    let mut files = Vec::new();

    if let Ok(rd) = fs::read_dir(&sounds_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file() && is_supported_audio_file(&p) {
                if let Ok(rel) = p.strip_prefix(&base_dir) {
                    files.push(rel.to_string_lossy().to_string());
                }
            } else if p.is_dir() {
                if let Ok(sub_rd) = fs::read_dir(&p) {
                    for sub_e in sub_rd.flatten() {
                        let sp = sub_e.path();
                        if sp.is_file() && is_supported_audio_file(&sp) {
                            if let Ok(rel) = sp.strip_prefix(&base_dir) {
                                files.push(rel.to_string_lossy().to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    files.sort_by_key(|s| s.to_lowercase());
    files
}

/// Rewrites relative CSS `url("assets/images/...")` paths against the style's directory so
/// `CssProvider::load_from_data` resolves local image assets properly.
pub fn rewrite_style_css_urls(raw_css: &str, style_base_dir: &Path) -> String {
    let mut out = String::with_capacity(raw_css.len());
    let mut rest = raw_css;

    while let Some(pos) = rest.find("url(") {
        out.push_str(&rest[..pos]);
        let after_open = &rest[pos + 4..];
        let Some(close_idx) = after_open.find(')') else {
            out.push_str("url(");
            out.push_str(after_open);
            return out;
        };
        let inner = after_open[..close_idx].trim();
        let clean = inner.trim_matches('"').trim_matches('\'').trim();

        let lower = clean.to_ascii_lowercase();
        if clean.is_empty()
            || clean.starts_with('/')
            || clean.starts_with('#')
            || lower.starts_with("file://")
            || lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("data:")
            || lower.starts_with("resource:")
        {
            out.push_str(&rest[pos..pos + 4 + close_idx + 1]);
        } else {
            let resolved = resolve_case_insensitive(style_base_dir, clean)
                .unwrap_or_else(|| style_base_dir.join(clean));
            let abs_str = resolved.to_string_lossy().replace(' ', "%20");
            out.push_str(&format!("url(\"file://{}\")", abs_str));
        }

        rest = &after_open[close_idx + 1..];
    }
    out.push_str(rest);
    out
}

pub fn load_css_theme_source(key: &str) -> String {
    let clean = sanitize_style_key(key);
    let path = style_css_path(&clean);
    if let Ok(raw) = fs::read_to_string(&path) {
        return rewrite_style_css_urls(&raw, &style_dir(&clean));
    }
    for &(fname, content) in BUILTIN_CSS_THEMES {
        if fname.strip_suffix(".css") == Some(clean.as_str()) {
            return rewrite_style_css_urls(content, &style_dir(&clean));
        }
    }
    String::new()
}
