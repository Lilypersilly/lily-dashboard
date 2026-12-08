use iced::advanced::graphics::color as gfx_color;
use iced::advanced::graphics::mesh::{Indexed, Mesh, Renderer as MeshRenderer, SolidVertex2D};
use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::renderer::{self, Renderer as _};
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::widget::{
    button, column, container, row, text, text_editor, Row, Space,
};
use iced::{
    border, Alignment, Background, Border, Color, Element, Event, Length, Rectangle, Size, Task,
    Transformation,
};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use crate::chrome::spawn_blocking_task;
use crate::core::config::{self, SharedTheme};
use crate::core::events::CoreEvent;
use crate::core::module::ModuleContext;
use crate::core::themes::{self, ThemeDefinition};
use crate::style::widgets::{
    fav_item_btn, flat_section, line_del_btn, plan_fmt_btn, primary_btn, score_badge,
    section_header, subnote, themed_input,
};
use crate::style::StyleTokens;

use super::wallpapers;

const SLOT_NAMES: [&str; 6] = [
    "Background",
    "Surface",
    "Text",
    "Accent",
    "Selection",
    "Secondary",
];

const FOLDER_CHOICES: &[&str] = &[
    "auto",
    "pink",
    "orange",
    "paleorange",
    "yellow",
    "green",
    "cyan",
    "blue",
    "violet",
    "red",
    "grey",
];

pub const STARTER_THEME_HOOK_SH: &str = r#"#!/usr/bin/env sh
# Lily Dashboard — Custom Global Theme Hook
# Executed automatically at the end of 'Global' theme switches when 'Hook Script' is enabled.
#
# Available environment variables (hex values without '#', except mode/names):
#   LILY_THEME_KEY, LILY_THEME_NAME, LILY_MODE ("dark" or "light")
#   LILY_FOLDER_COLOR, LILY_ICON_THEME
#   LILY_BG_MAIN, LILY_BG_PILL, LILY_BG_RECESSED, LILY_BG_CONTRAST
#   LILY_FG_MAIN, LILY_FG_MUTED, LILY_FG_ON_CONTRAST
#   LILY_ACCENT, LILY_SELECTION, LILY_MAGENTA
#   LILY_COLOR0 .. LILY_COLOR15 (16-color terminal ANSI palette)
#
# Example:
#   # pywalfox / waybar / tmux / neovim / openrgbreload commands here
"#;

pub fn parse_hex_rgb(raw: &str) -> (f64, f64, f64) {
    let clean: String = raw
        .trim()
        .trim_start_matches('#')
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(6)
        .collect();
    if clean.len() == 6 {
        let r = u8::from_str_radix(&clean[0..2], 16).unwrap_or(28) as f64 / 255.0;
        let g = u8::from_str_radix(&clean[2..4], 16).unwrap_or(22) as f64 / 255.0;
        let b = u8::from_str_radix(&clean[4..6], 16).unwrap_or(30) as f64 / 255.0;
        (r, g, b)
    } else {
        (0.11, 0.09, 0.12)
    }
}

pub fn hsv_to_rgb(h_deg: f64, s: f64, v: f64) -> (f64, f64, f64) {
    let h = h_deg.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    (r1 + m, g1 + m, b1 + m)
}

pub fn rgb_to_hsv(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d < 1e-6 {
        0.0
    } else if (max - r).abs() < 1e-6 {
        60.0 * (((g - b) / d).rem_euclid(6.0))
    } else if (max - g).abs() < 1e-6 {
        60.0 * (((b - r) / d) + 2.0)
    } else {
        60.0 * (((r - g) / d) + 4.0)
    };
    let s = if max < 1e-6 { 0.0 } else { d / max };
    (h.rem_euclid(360.0), s.clamp(0.0, 1.0), max.clamp(0.0, 1.0))
}

fn hsv_to_hex_hash(h: f64, s: f64, v: f64) -> String {
    let (r, g, b) = hsv_to_rgb(h, s, v);
    format!(
        "#{:02x}{:02x}{:02x}",
        (r * 255.0).round().clamp(0.0, 255.0) as u8,
        (g * 255.0).round().clamp(0.0, 255.0) as u8,
        (b * 255.0).round().clamp(0.0, 255.0) as u8
    )
}

#[derive(Clone, Debug)]
pub enum ThemesMsg {
    Refresh,
    ThemesLoaded {
        gen: u64,
        themes: Vec<ThemeDefinition>,
        cur_global_name: String,
    },
    ToggleEditor,
    ToggleTargets,
    ToggleShare,
    OpenThemesDir,
    ToggleTarget(String),
    ToggleHookEditor,
    HookEditorAction(text_editor::Action),
    SaveHookScript,
    ResetHookStarter,
    OpenHookExternally,
    EditorNameChanged(String),
    ToggleEditorMode,
    SelectEditorFolder(String),
    EditorHexChanged(usize, String),
    ToggleWheelForSlot(usize),
    CloseWheel,
    WheelHueSatChanged(f64, f64),
    WheelValChanged(f64),
    SaveEditorTheme {
        open_file: bool,
    },
    CopyThemeJson,
    UseAutoTheme,
    ImportJsonChanged(String),
    ImportThemeJson,
    ToggleTieMode,
    SetTieSync(String),
    TieSyncDone {
        gen: u64,
        result: Result<String, String>,
    },
    ApplyGlobal(ThemeDefinition),
    GlobalApplied {
        gen: u64,
        msg: String,
    },
    ApplyDash(ThemeDefinition),
    EditTheme(ThemeDefinition),
    OpenThemeJson(std::path::PathBuf),
}

pub struct ThemesState {
    pub themes: Vec<ThemeDefinition>,
    pub cur_global_name: String,
    pub status_note: Option<String>,
    in_flight: bool,
    gen: u64,

    editor_open: bool,
    targets_open: bool,
    hook_editor_open: bool,
    share_open: bool,

    ed_name: String,
    ed_mode: String,
    ed_folder: String,
    ed_hex: [String; 6],
    wheel_open: bool,
    active_slot: usize,
    wheel_hsv: (f64, f64, f64),
    saved_preview: Option<(String, Option<HashMap<String, String>>)>,

    hook_content: text_editor::Content,
    hook_status: Option<String>,
    import_json_input: String,
    share_status: Option<String>,
}

impl Default for ThemesState {
    fn default() -> Self {
        Self::new()
    }
}

fn read_current_global_theme_name() -> String {
    let cur_cfg = config::get();
    let conf_path = config::expand_path(&cur_cfg.paths.theme_conf_file);
    fs::read_to_string(&conf_path)
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                let clean = l.split('#').next().unwrap_or("").trim();
                let (k, v) = clean.split_once('=')?;
                if k.trim() == "name" {
                    Some(v.trim().to_string())
                } else {
                    None
                }
            })
        })
        .unwrap_or_default()
}

fn ensure_hook_file_with_starter(overwrite: bool) -> Result<std::path::PathBuf, String> {
    let hook = config::theme_hook_path();
    if let Some(parent) = hook.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if overwrite || !hook.exists() {
        fs::write(&hook, STARTER_THEME_HOOK_SH)
            .map_err(|e| format!("Failed writing theme-hook.sh: {}", e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = fs::metadata(&hook) {
                let mut perms = meta.permissions();
                perms.set_mode(0o755);
                let _ = fs::set_permissions(&hook, perms);
            }
        }
    }
    Ok(hook)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportedJsonKind {
    Shared,
    ThemeDefinition(String),
}

/// Imports either a `SharedTheme` snippet (`export_theme_json`) or a full `ThemeDefinition` `.json`
/// (saving it to `~/.config/lily-dashboard/themes/` and applying to Dashboard).
pub fn import_theme_json_or_def(raw: &str) -> Result<ImportedJsonKind, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Paste a theme JSON snippet first.".to_string());
    }
    if let Ok(shared) = serde_json::from_str::<SharedTheme>(trimmed) {
        if !shared.palette.is_empty()
            || !shared.button_style.trim().is_empty()
            || !shared.ui_font.trim().is_empty()
        {
            config::import_theme_json(trimmed)?;
            return Ok(ImportedJsonKind::Shared);
        }
    }
    if let Ok(mut def) = serde_json::from_str::<ThemeDefinition>(trimmed) {
        if def.name.trim().is_empty() {
            def.name = "Imported Theme".to_string();
        }
        if def.key.trim().is_empty() {
            def.key = themes::sanitize_key(&def.name);
        }
        let derived = ThemeDefinition::from_six_colors(
            &def.key,
            &def.name,
            &def.mode,
            &def.folder_color,
            &def.bg_main,
            &def.bg_pill,
            &def.fg_main,
            &def.accent,
            &def.selection,
            &def.magenta,
        );
        let _ = themes::save_user_theme(&derived);
        themes::apply_dash_only(&derived);
        return Ok(ImportedJsonKind::ThemeDefinition(derived.name));
    }
    Err("Invalid theme JSON (expected SharedTheme or ThemeDefinition).".to_string())
}

impl ThemesState {
    pub fn new() -> Self {
        let def = ThemeDefinition::default();
        let accent_rgb = parse_hex_rgb(&def.accent);
        let hook_text = fs::read_to_string(config::theme_hook_path())
            .unwrap_or_else(|_| STARTER_THEME_HOOK_SH.to_string());
        Self {
            themes: themes::list_all_themes(),
            cur_global_name: read_current_global_theme_name(),
            status_note: None,
            in_flight: false,
            gen: 1,
            editor_open: false,
            targets_open: false,
            hook_editor_open: false,
            share_open: false,
            ed_name: "Custom Theme".to_string(),
            ed_mode: "dark".to_string(),
            ed_folder: "auto".to_string(),
            ed_hex: [
                format!("#{}", def.bg_main),
                format!("#{}", def.bg_pill),
                format!("#{}", def.fg_main),
                format!("#{}", def.accent),
                format!("#{}", def.selection),
                format!("#{}", def.magenta),
            ],
            wheel_open: false,
            active_slot: 3,
            wheel_hsv: rgb_to_hsv(accent_rgb.0, accent_rgb.1, accent_rgb.2),
            saved_preview: None,
            hook_content: text_editor::Content::with_text(&hook_text),
            hook_status: None,
            import_json_input: String::new(),
            share_status: None,
        }
    }

    pub fn invalidate(&mut self) {
        self.in_flight = false;
        self.gen = self.gen.wrapping_add(1);
    }

    pub fn revert_preview_if_active(&mut self, ctx: &mut ModuleContext<'_>) {
        if let Some((old_preset, old_pal)) = self.saved_preview.take() {
            config::update_in_memory(|c| {
                c.theme_preset = old_preset;
                c.custom_palette = old_pal;
            });
            ctx.events.publish(CoreEvent::ThemeChanged);
        }
    }

    pub fn trigger_refresh(&mut self) -> Task<ThemesMsg> {
        if self.in_flight {
            return Task::none();
        }
        self.in_flight = true;
        let gen = self.gen;
        spawn_blocking_task(move || ThemesMsg::ThemesLoaded {
            gen,
            themes: themes::list_all_themes(),
            cur_global_name: read_current_global_theme_name(),
        })
    }

    fn build_editor_def(&self) -> ThemeDefinition {
        let raw_name = self.ed_name.trim();
        let display_name = if raw_name.is_empty() {
            "Custom Theme"
        } else {
            raw_name
        };
        let key = themes::sanitize_key(display_name);
        ThemeDefinition::from_six_colors(
            &key,
            display_name,
            &self.ed_mode,
            &self.ed_folder,
            &self.ed_hex[0],
            &self.ed_hex[1],
            &self.ed_hex[2],
            &self.ed_hex[3],
            &self.ed_hex[4],
            &self.ed_hex[5],
        )
    }

    fn apply_live_preview(&mut self, ctx: &mut ModuleContext<'_>) {
        if !self.editor_open {
            return;
        }
        if self.saved_preview.is_none() {
            let cur = config::get();
            self.saved_preview = Some((cur.theme_preset, cur.custom_palette));
        }
        let def = self.build_editor_def();
        let pal = def.to_palette_map();
        config::update_in_memory(|c| {
            c.theme_preset = "custom".to_string();
            c.custom_palette = Some(pal);
        });
        ctx.events.publish(CoreEvent::ThemeChanged);
    }

    fn spawn_tie_sync(&mut self, scope: String, mode: String) -> Task<ThemesMsg> {
        if scope == "off" {
            self.status_note = Some("Wallpaper theme auto-sync disabled.".to_string());
            return Task::none();
        }
        let Some(wall_path) = wallpapers::resolve_active_wallpaper_path() else {
            self.status_note =
                Some("Wallpaper auto-sync enabled — select a wallpaper in Wallpapers!".to_string());
            return Task::none();
        };
        self.status_note = Some(format!(
            "Syncing {} theme to current wallpaper...",
            if scope == "global" {
                "Global"
            } else {
                "Dashboard"
            }
        ));
        let gen = self.gen;
        spawn_blocking_task(move || ThemesMsg::TieSyncDone {
            gen,
            result: wallpapers::extract_and_apply_tied_wallpaper_theme(&wall_path, &scope, &mode),
        })
    }

    pub fn update(&mut self, msg: ThemesMsg, ctx: &mut ModuleContext<'_>) -> Task<ThemesMsg> {
        match msg {
            ThemesMsg::Refresh => self.trigger_refresh(),
            ThemesMsg::ThemesLoaded {
                gen,
                themes,
                cur_global_name,
            } => {
                if gen != self.gen {
                    return Task::none();
                }
                self.in_flight = false;
                self.themes = themes;
                self.cur_global_name = cur_global_name;
                Task::none()
            }
            ThemesMsg::ToggleEditor => {
                ctx.play_sound("button_click");
                self.editor_open = !self.editor_open;
                if !self.editor_open {
                    self.wheel_open = false;
                    self.revert_preview_if_active(ctx);
                }
                Task::none()
            }
            ThemesMsg::ToggleTargets => {
                ctx.play_sound("button_click");
                self.targets_open = !self.targets_open;
                Task::none()
            }
            ThemesMsg::ToggleShare => {
                ctx.play_sound("button_click");
                self.share_open = !self.share_open;
                Task::none()
            }
            ThemesMsg::OpenThemesDir => {
                ctx.play_sound("button_click");
                let dir = themes::user_themes_dir();
                let _ = Command::new("xdg-open").arg(&dir).spawn();
                Task::none()
            }
            ThemesMsg::ToggleTarget(key) => {
                ctx.play_sound("button_click");
                config::update(|c| {
                    let slot = match key.as_str() {
                        "hyprland" => &mut c.theme_targets.hyprland,
                        "gtk" => &mut c.theme_targets.gtk,
                        "qt_dolphin" => &mut c.theme_targets.qt_dolphin,
                        "papirus_folders" => &mut c.theme_targets.papirus_folders,
                        "terminals" => &mut c.theme_targets.terminals,
                        "yazi" => &mut c.theme_targets.yazi,
                        "launchers" => &mut c.theme_targets.launchers,
                        "notifications" => &mut c.theme_targets.notifications,
                        "apps" => &mut c.theme_targets.apps,
                        "hook_script" => &mut c.theme_targets.hook_script,
                        _ => return,
                    };
                    *slot = !*slot;
                });
                Task::none()
            }
            ThemesMsg::ToggleHookEditor => {
                ctx.play_sound("button_click");
                self.hook_editor_open = !self.hook_editor_open;
                if self.hook_editor_open {
                    if let Ok(path) = ensure_hook_file_with_starter(false) {
                        let raw = fs::read_to_string(&path)
                            .unwrap_or_else(|_| STARTER_THEME_HOOK_SH.to_string());
                        self.hook_content = text_editor::Content::with_text(&raw);
                    }
                    self.hook_status = None;
                }
                Task::none()
            }
            ThemesMsg::HookEditorAction(action) => {
                self.hook_content.perform(action);
                Task::none()
            }
            ThemesMsg::SaveHookScript => {
                ctx.play_sound("button_click");
                let path = config::theme_hook_path();
                if let Some(parent) = path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let txt = self.hook_content.text();
                match fs::write(&path, txt) {
                    Ok(()) => {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            if let Ok(meta) = fs::metadata(&path) {
                                let mut perms = meta.permissions();
                                perms.set_mode(0o755);
                                let _ = fs::set_permissions(&path, perms);
                            }
                        }
                        self.hook_status = Some("Saved theme-hook.sh (chmod +x).".to_string());
                    }
                    Err(e) => {
                        self.hook_status = Some(format!("Save failed: {}", e));
                    }
                }
                Task::none()
            }
            ThemesMsg::ResetHookStarter => {
                ctx.play_sound("button_click");
                self.hook_content = text_editor::Content::with_text(STARTER_THEME_HOOK_SH);
                match ensure_hook_file_with_starter(true) {
                    Ok(_) => self.hook_status = Some("Reset starter theme-hook.sh.".to_string()),
                    Err(e) => self.hook_status = Some(e),
                }
                Task::none()
            }
            ThemesMsg::OpenHookExternally => {
                ctx.play_sound("button_click");
                if let Ok(hook) = ensure_hook_file_with_starter(false) {
                    let _ = Command::new("xdg-open").arg(&hook).spawn();
                }
                Task::none()
            }
            ThemesMsg::EditorNameChanged(name) => {
                self.ed_name = name;
                Task::none()
            }
            ThemesMsg::ToggleEditorMode => {
                ctx.play_sound("button_click");
                self.ed_mode = if self.ed_mode == "dark" {
                    "light".to_string()
                } else {
                    "dark".to_string()
                };
                self.apply_live_preview(ctx);
                Task::none()
            }
            ThemesMsg::SelectEditorFolder(fc) => {
                ctx.play_sound("button_click");
                self.ed_folder = fc;
                Task::none()
            }
            ThemesMsg::EditorHexChanged(idx, val) => {
                if idx < 6 {
                    self.ed_hex[idx] = val;
                    if self.active_slot == idx {
                        let (r, g, b) = parse_hex_rgb(&self.ed_hex[idx]);
                        self.wheel_hsv = rgb_to_hsv(r, g, b);
                    }
                    self.apply_live_preview(ctx);
                }
                Task::none()
            }
            ThemesMsg::ToggleWheelForSlot(idx) => {
                ctx.play_sound("button_click");
                if idx < 6 {
                    if self.wheel_open && self.active_slot == idx {
                        self.wheel_open = false;
                    } else {
                        self.active_slot = idx;
                        let (r, g, b) = parse_hex_rgb(&self.ed_hex[idx]);
                        self.wheel_hsv = rgb_to_hsv(r, g, b);
                        self.wheel_open = true;
                    }
                }
                Task::none()
            }
            ThemesMsg::CloseWheel => {
                self.wheel_open = false;
                Task::none()
            }
            ThemesMsg::WheelHueSatChanged(hue, sat) => {
                let (_, _, v) = self.wheel_hsv;
                let v = if v < 0.02 { 0.85 } else { v };
                self.wheel_hsv = (hue, sat, v);
                self.ed_hex[self.active_slot] = hsv_to_hex_hash(hue, sat, v);
                self.apply_live_preview(ctx);
                Task::none()
            }
            ThemesMsg::WheelValChanged(val) => {
                let (h, s, _) = self.wheel_hsv;
                self.wheel_hsv = (h, s, val);
                self.ed_hex[self.active_slot] = hsv_to_hex_hash(h, s, val);
                self.apply_live_preview(ctx);
                Task::none()
            }
            ThemesMsg::SaveEditorTheme { open_file } => {
                ctx.play_sound("button_click");
                let def = self.build_editor_def();
                self.revert_preview_if_active(ctx);
                match themes::save_user_theme(&def) {
                    Ok(path) => {
                        if open_file {
                            let _ = Command::new("xdg-open").arg(&path).spawn();
                            self.status_note = Some(format!("Saved & opened {}.json", def.key));
                        } else {
                            self.status_note = Some(format!("Saved {} (.json)", def.name));
                        }
                        self.trigger_refresh()
                    }
                    Err(e) => {
                        self.status_note = Some(e);
                        Task::none()
                    }
                }
            }
            ThemesMsg::CopyThemeJson => {
                ctx.play_sound("button_click");
                let json = config::export_theme_json();
                if let Ok(mut child) = Command::new("wl-copy").stdin(Stdio::piped()).spawn() {
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(json.as_bytes());
                    }
                    let _ = child.wait();
                }
                self.share_status = Some("Copied theme JSON to clipboard.".to_string());
                Task::none()
            }
            ThemesMsg::UseAutoTheme => {
                ctx.play_sound("button_click");
                self.revert_preview_if_active(ctx);
                config::update(|c| {
                    c.theme_preset = "auto".to_string();
                    c.custom_palette = None;
                });
                self.share_status = Some("Switched to Auto system palette.".to_string());
                ctx.events.publish(CoreEvent::ThemeChanged);
                self.trigger_refresh()
            }
            ThemesMsg::ImportJsonChanged(val) => {
                self.import_json_input = val;
                Task::none()
            }
            ThemesMsg::ImportThemeJson => {
                ctx.play_sound("button_click");
                self.revert_preview_if_active(ctx);
                match import_theme_json_or_def(&self.import_json_input) {
                    Ok(ImportedJsonKind::Shared) => {
                        self.import_json_input.clear();
                        self.share_status = Some("Imported & applied shared theme JSON!".to_string());
                        ctx.events.publish(CoreEvent::ThemeChanged);
                        ctx.events.publish(CoreEvent::StyleReloaded);
                        self.trigger_refresh()
                    }
                    Ok(ImportedJsonKind::ThemeDefinition(name)) => {
                        self.import_json_input.clear();
                        self.share_status =
                            Some(format!("Imported '{}' (.json) & applied to Dash!", name));
                        ctx.events.publish(CoreEvent::ThemeChanged);
                        self.trigger_refresh()
                    }
                    Err(err) => {
                        self.share_status = Some(err);
                        Task::none()
                    }
                }
            }
            ThemesMsg::ToggleTieMode => {
                ctx.play_sound("button_click");
                let mut next_mode = "dark".to_string();
                let mut cur_scope = "off".to_string();
                config::update(|c| {
                    c.wallpaper_theme_mode =
                        if c.wallpaper_theme_mode.eq_ignore_ascii_case("light") {
                            "dark".to_string()
                        } else {
                            "light".to_string()
                        };
                    next_mode = c.wallpaper_theme_mode.clone();
                    cur_scope = c.wallpaper_theme_sync.clone();
                });
                if cur_scope == "dash" || cur_scope == "global" {
                    self.spawn_tie_sync(cur_scope, next_mode)
                } else {
                    Task::none()
                }
            }
            ThemesMsg::SetTieSync(scope) => {
                ctx.play_sound("button_click");
                let mut mode_now = "dark".to_string();
                config::update(|c| {
                    c.wallpaper_theme_sync = scope.clone();
                    mode_now = c.wallpaper_theme_mode.clone();
                });
                self.spawn_tie_sync(scope, mode_now)
            }
            ThemesMsg::TieSyncDone { gen, result } => {
                if gen != self.gen {
                    return Task::none();
                }
                match result {
                    Ok(msg) => {
                        self.status_note = Some(msg);
                        ctx.events.publish(CoreEvent::ThemeChanged);
                        self.trigger_refresh()
                    }
                    Err(e) => {
                        self.status_note = Some(e);
                        Task::none()
                    }
                }
            }
            ThemesMsg::ApplyGlobal(theme) => {
                ctx.play_sound("button_click");
                self.revert_preview_if_active(ctx);
                config::update(|c| c.wallpaper_theme_sync = "off".to_string());
                self.status_note = Some(format!(
                    "Applying {} globally (including Dolphin & folders)...",
                    theme.name
                ));
                let gen = self.gen;
                spawn_blocking_task(move || {
                    let msg = themes::apply_global(&theme);
                    ThemesMsg::GlobalApplied { gen, msg }
                })
            }
            ThemesMsg::GlobalApplied { gen, msg } => {
                if gen != self.gen {
                    return Task::none();
                }
                self.status_note = Some(msg);
                ctx.events.publish(CoreEvent::ThemeChanged);
                self.trigger_refresh()
            }
            ThemesMsg::ApplyDash(theme) => {
                ctx.play_sound("button_click");
                self.revert_preview_if_active(ctx);
                config::update(|c| c.wallpaper_theme_sync = "off".to_string());
                themes::apply_dash_only(&theme);
                self.status_note = Some(format!("Dashboard theme set to {}", theme.name));
                ctx.events.publish(CoreEvent::ThemeChanged);
                self.trigger_refresh()
            }
            ThemesMsg::EditTheme(theme) => {
                ctx.play_sound("button_click");
                self.ed_name = theme.name.clone();
                self.ed_mode = if theme.mode.eq_ignore_ascii_case("light") {
                    "light".to_string()
                } else {
                    "dark".to_string()
                };
                self.ed_folder = if theme.folder_color.is_empty() {
                    "auto".to_string()
                } else {
                    theme.folder_color.clone()
                };
                self.ed_hex = [
                    format!("#{}", theme.bg_main),
                    format!("#{}", theme.bg_pill),
                    format!("#{}", theme.fg_main),
                    format!("#{}", theme.accent),
                    format!("#{}", theme.selection),
                    format!("#{}", theme.magenta),
                ];
                let (r, g, b) = parse_hex_rgb(&self.ed_hex[self.active_slot]);
                self.wheel_hsv = rgb_to_hsv(r, g, b);
                self.editor_open = true;
                Task::none()
            }
            ThemesMsg::OpenThemeJson(path) => {
                ctx.play_sound("button_click");
                let _ = Command::new("xdg-open").arg(&path).spawn();
                Task::none()
            }
        }
    }

    pub fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, ThemesMsg> {
        let cur_cfg = config::get();
        let mut col = column![].spacing(8);

        if let Some(ref note) = self.status_note {
            col = col.push(flat_section(
                text(note)
                    .size(tokens.fs(11.0))
                    .color(tokens.accent2(0.95)),
            ));
        }

        // Top controls
        let top_row = row![
            fav_item_btn(
                tokens,
                container(
                    text(if self.editor_open {
                        "− Hide Editor"
                    } else {
                        "+ 6-Color Editor"
                    })
                    .size(tokens.fs(11.0)),
                )
                .width(Length::Fill)
                .align_x(Alignment::Center),
                self.editor_open,
                ThemesMsg::ToggleEditor,
            )
            .width(Length::Fill),
            fav_item_btn(
                tokens,
                container(text("Targets").size(tokens.fs(11.0))).align_x(Alignment::Center),
                self.targets_open,
                ThemesMsg::ToggleTargets,
            ),
            fav_item_btn(
                tokens,
                container(text("JSON").size(tokens.fs(11.0))).align_x(Alignment::Center),
                self.share_open,
                ThemesMsg::ToggleShare,
            ),
            fav_item_btn(
                tokens,
                container(text("Themes Dir").size(tokens.fs(11.0))).align_x(Alignment::Center),
                false,
                ThemesMsg::OpenThemesDir,
            ),
        ]
        .spacing(5)
        .align_y(Alignment::Center);
        col = col.push(top_row);

        // Collapsible Global Targets + theme-hook.sh editor
        if self.targets_open {
            let t = &cur_cfg.theme_targets;
            let target_defs: &[(&str, &str, bool)] = &[
                ("Hyprland", "hyprland", t.hyprland),
                ("GTK 3/4 & Portal", "gtk", t.gtk),
                ("Qt 5/6 & Dolphin", "qt_dolphin", t.qt_dolphin),
                ("Papirus Folders", "papirus_folders", t.papirus_folders),
                ("Terminals", "terminals", t.terminals),
                ("Yazi", "yazi", t.yazi),
                ("Launchers", "launchers", t.launchers),
                ("Notifications", "notifications", t.notifications),
                ("Vesktop & btop", "apps", t.apps),
                ("Hook Script", "hook_script", t.hook_script),
            ];
            let mut tgt_grid = column![].spacing(5);
            for chunk in target_defs.chunks(2) {
                let mut r = row![].spacing(5);
                for &(label, key, active) in chunk {
                    let prefix = if active { "✓ " } else { "  " };
                    r = r.push(
                        fav_item_btn(
                            tokens,
                            text(format!("{}{}", prefix, label)).size(tokens.fs(11.0)),
                            active,
                            ThemesMsg::ToggleTarget(key.to_string()),
                        )
                        .width(Length::Fill),
                    );
                }
                if chunk.len() == 1 {
                    r = r.push(Space::new().width(Length::Fill));
                }
                tgt_grid = tgt_grid.push(r);
            }

            let mut tgt_col = column![
                subnote(
                    tokens,
                    "Choose which desktop categories 'Global' updates. Apps without an existing ~/.config/<app> folder are skipped automatically.",
                ),
                tgt_grid,
                row![
                    fav_item_btn(
                        tokens,
                        text(if self.hook_editor_open {
                            "▾ Edit theme-hook.sh"
                        } else {
                            "▸ Edit theme-hook.sh"
                        })
                        .font(tokens.ui_font_bold())
                        .size(tokens.fs(11.0))
                        .color(tokens.fg_main()),
                        false,
                        ThemesMsg::ToggleHookEditor,
                    )
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("Open File").size(tokens.fs(11.0)),
                        false,
                        ThemesMsg::OpenHookExternally,
                    ),
                ]
                .spacing(6),
            ]
            .spacing(8);

            if self.hook_editor_open {
                let editor = text_editor(&self.hook_content)
                    .height(Length::Fixed(160.0))
                    .size(tokens.fs(11.0))
                    .on_action(ThemesMsg::HookEditorAction)
                    .style(hook_editor_style(tokens));
                let mut hook_box = column![
                    subnote(tokens, "~/.config/lily-dashboard/theme-hook.sh"),
                    editor,
                    row![
                        primary_btn(tokens, "Save (chmod +x)", ThemesMsg::SaveHookScript)
                            .width(Length::Fill),
                        plan_fmt_btn(
                            tokens,
                            text("Reset Starter").size(tokens.fs(11.0)),
                            false,
                            ThemesMsg::ResetHookStarter,
                        ),
                    ]
                    .spacing(6),
                ]
                .spacing(6);
                if let Some(ref hs) = self.hook_status {
                    hook_box = hook_box.push(subnote(tokens, hs));
                }
                tgt_col = tgt_col.push(hook_box);
            }

            col = col.push(flat_section(tgt_col));
        }

        // Collapsible JSON Export / Import card
        if self.share_open {
            let mut share_col = column![
                subnote(
                    tokens,
                    "Export or import a shared palette JSON or full ThemeDefinition .json.",
                ),
                row![
                    primary_btn(tokens, "󰆏 Copy Theme JSON", ThemesMsg::CopyThemeJson)
                        .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("Use Auto Theme").size(tokens.fs(11.0)),
                        cur_cfg.theme_preset == "auto",
                        ThemesMsg::UseAutoTheme,
                    ),
                ]
                .spacing(6),
                themed_input(
                    tokens,
                    "Paste theme JSON here...",
                    &self.import_json_input,
                    ThemesMsg::ImportJsonChanged,
                )
                .on_submit(ThemesMsg::ImportThemeJson),
                plan_fmt_btn(
                    tokens,
                    text("Import & Apply Theme").size(tokens.fs(11.0)),
                    false,
                    ThemesMsg::ImportThemeJson,
                )
                .width(Length::Fill),
            ]
            .spacing(6);

            if let Some(ref ss) = self.share_status {
                share_col = share_col.push(text(ss).size(tokens.fs(11.0)).color(tokens.accent2(0.95)));
            }
            col = col.push(flat_section(share_col));
        }

        // Collapsible 6-Color Theme Editor + HSV Color Wheel
        if self.editor_open {
            let mut ed_col = column![
                subnote(
                    tokens,
                    "Edit 6 core colors — surfaces, muted text, 16-color terminal, Dolphin & Papirus folders are derived automatically.",
                ),
                row![
                    themed_input(
                        tokens,
                        "Theme name (e.g. Sunset Amber)",
                        &self.ed_name,
                        ThemesMsg::EditorNameChanged,
                    )
                    .width(Length::Fill),
                    fav_item_btn(
                        tokens,
                        text(if self.ed_mode == "light" {
                            "Mode: Light"
                        } else {
                            "Mode: Dark"
                        })
                        .size(tokens.fs(11.0)),
                        self.ed_mode == "light",
                        ThemesMsg::ToggleEditorMode,
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
                subnote(tokens, "Papirus Folder Color"),
            ]
            .spacing(7);

            let mut folder_items: Vec<Element<'a, ThemesMsg>> = Vec::new();
            for &fc in FOLDER_CHOICES {
                let active = self.ed_folder == fc;
                folder_items.push(
                    fav_item_btn(
                        tokens,
                        container(text(fc).size(tokens.fs(10.0))).align_x(Alignment::Center),
                        active,
                        ThemesMsg::SelectEditorFolder(fc.to_string()),
                    )
                    .into(),
                );
            }
            ed_col = ed_col.push(Row::with_children(folder_items).spacing(4).wrap());

            for (idx, label) in SLOT_NAMES.iter().enumerate() {
                let (rf, gf, bf) = parse_hex_rgb(&self.ed_hex[idx]);
                let swatch_col = Color::from_rgb(rf as f32, gf as f32, bf as f32);
                let is_wheel_active = self.wheel_open && self.active_slot == idx;
                let border_col = if is_wheel_active {
                    Color::from_rgba(1.0, 1.0, 1.0, 0.95)
                } else {
                    Color::from_rgba(1.0, 1.0, 1.0, 0.35)
                };
                let swatch_btn = button(Space::new().width(18).height(18))
                    .padding(0)
                    .style(move |_, _| button::Style {
                        background: Some(Background::Color(swatch_col)),
                        border: Border {
                            color: border_col,
                            width: if is_wheel_active { 2.0 } else { 1.2 },
                            radius: border::Radius::from(999.0),
                        },
                        ..button::Style::default()
                    })
                    .on_press(ThemesMsg::ToggleWheelForSlot(idx));

                ed_col = ed_col.push(
                    row![
                        text(*label)
                            .size(tokens.fs(12.0))
                            .color(tokens.fg_main())
                            .width(Length::Fixed(86.0)),
                        swatch_btn,
                        themed_input(tokens, "#RRGGBB", &self.ed_hex[idx], move |v| {
                            ThemesMsg::EditorHexChanged(idx, v)
                        })
                        .width(Length::Fill),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
            }

            if self.wheel_open {
                let wheel = Element::new(HsvWheelWidget {
                    hue: self.wheel_hsv.0,
                    sat: self.wheel_hsv.1,
                    val: self.wheel_hsv.2,
                });
                let val_bar = Element::new(BrightnessBarWidget {
                    hue: self.wheel_hsv.0,
                    sat: self.wheel_hsv.1,
                    val: self.wheel_hsv.2,
                });

                let wheel_box = flat_section(
                    column![
                        row![
                            subnote(
                                tokens,
                                format!(
                                    "Picking: {} (drag wheel & brightness)",
                                    SLOT_NAMES[self.active_slot]
                                ),
                            ),
                            Space::new().width(Length::Fill),
                            line_del_btn(tokens, "Hide Wheel", ThemesMsg::CloseWheel),
                        ]
                        .align_y(Alignment::Center),
                        container(wheel)
                            .width(Length::Fill)
                            .align_x(Alignment::Center),
                        subnote(tokens, "Brightness"),
                        val_bar,
                    ]
                    .spacing(6),
                );
                ed_col = ed_col.push(wheel_box);
            }

            ed_col = ed_col.push(
                row![
                    fav_item_btn(
                        tokens,
                        container(text("Save .json").size(tokens.fs(11.0)))
                            .width(Length::Fill)
                            .align_x(Alignment::Center),
                        true,
                        ThemesMsg::SaveEditorTheme { open_file: false },
                    )
                    .width(Length::Fill),
                    fav_item_btn(
                        tokens,
                        container(text("Save & Fine-Tune .json").size(tokens.fs(11.0)))
                            .width(Length::Fill)
                            .align_x(Alignment::Center),
                        false,
                        ThemesMsg::SaveEditorTheme { open_file: true },
                    )
                    .width(Length::Fill),
                ]
                .spacing(6),
            );
            col = col.push(flat_section(ed_col));
        }

        // Tie to Selected Wallpaper card
        let cur_tie_mode = if cur_cfg.wallpaper_theme_mode.eq_ignore_ascii_case("light") {
            "light"
        } else {
            "dark"
        };
        let cur_sync = cur_cfg.wallpaper_theme_sync.as_str();
        let tie_card = flat_section(
            column![
                row![
                    section_header(tokens, "TIE TO SELECTED WALLPAPER"),
                    Space::new().width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text(if cur_tie_mode == "light" {
                            "Mode: Light"
                        } else {
                            "Mode: Dark"
                        })
                        .size(tokens.fs(11.0)),
                        false,
                        ThemesMsg::ToggleTieMode,
                    ),
                ]
                .align_y(Alignment::Center),
                row![
                    plan_fmt_btn(
                        tokens,
                        text("Off").size(tokens.fs(11.0)),
                        cur_sync != "dash" && cur_sync != "global",
                        ThemesMsg::SetTieSync("off".to_string()),
                    )
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("Tie: Dash").size(tokens.fs(11.0)),
                        cur_sync == "dash",
                        ThemesMsg::SetTieSync("dash".to_string()),
                    )
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("Tie: Global").size(tokens.fs(11.0)),
                        cur_sync == "global",
                        ThemesMsg::SetTieSync("global".to_string()),
                    )
                    .width(Length::Fill),
                ]
                .spacing(6),
            ]
            .spacing(7),
        );
        col = col.push(tie_card);

        // Unified Theme List
        col = col.push(Space::new().height(2));
        col = col.push(section_header(tokens, "THEMES (GLOBAL OR DASHBOARD ONLY)"));

        for theme in &self.themes {
            let is_global_active = cur_cfg.theme_preset == "auto"
                && !self.cur_global_name.is_empty()
                && theme.name.eq_ignore_ascii_case(&self.cur_global_name);
            let is_dash_active = if cur_cfg.theme_preset == "custom" {
                cur_cfg.custom_palette.as_ref().is_some_and(|p| {
                    p.get("bg_main").map(|s| s.as_str()) == Some(theme.bg_main.as_str())
                        && p.get("accent").map(|s| s.as_str()) == Some(theme.accent.as_str())
                })
            } else {
                cur_cfg.theme_preset == theme.key
            };

            let swatches = row![
                color_dot(&theme.bg_main),
                color_dot(&theme.accent),
                color_dot(&theme.selection),
                color_dot(&theme.magenta),
            ]
            .spacing(4)
            .align_y(Alignment::Center);

            let resolved_folder = theme.resolved_folder_color();
            let source_tag = if theme.json_path.is_some() {
                " • JSON"
            } else {
                ""
            };
            let sub = format!(
                "{} • folders: {}{}",
                theme.mode.to_uppercase(),
                resolved_folder,
                source_tag
            );

            let mut top_row = row![
                swatches,
                column![
                    text(&theme.name).size(tokens.fs(12.0)).color(tokens.fg_main()),
                    subnote(tokens, sub),
                ]
                .spacing(1)
                .width(Length::Fill),
            ]
            .spacing(10)
            .align_y(Alignment::Center);

            if is_global_active || is_dash_active {
                top_row = top_row.push(score_badge(
                    tokens,
                    if is_global_active { "GLOBAL" } else { "DASH" },
                ));
            }

            let mut btn_row = row![
                fav_item_btn(
                    tokens,
                    container(text("Global").size(tokens.fs(11.0)))
                        .width(Length::Fill)
                        .align_x(Alignment::Center),
                    false,
                    ThemesMsg::ApplyGlobal(theme.clone()),
                )
                .width(Length::Fill),
                fav_item_btn(
                    tokens,
                    container(text("Dash").size(tokens.fs(11.0)))
                        .width(Length::Fill)
                        .align_x(Alignment::Center),
                    false,
                    ThemesMsg::ApplyDash(theme.clone()),
                )
                .width(Length::Fill),
                fav_item_btn(
                    tokens,
                    container(text("Edit").size(tokens.fs(11.0))).align_x(Alignment::Center),
                    false,
                    ThemesMsg::EditTheme(theme.clone()),
                ),
            ]
            .spacing(6);

            if let Some(ref jpath) = theme.json_path {
                btn_row = btn_row.push(fav_item_btn(
                    tokens,
                    container(text(".json").size(tokens.fs(11.0))).align_x(Alignment::Center),
                    false,
                    ThemesMsg::OpenThemeJson(jpath.clone()),
                ));
            }

            col = col.push(flat_section(column![top_row, btn_row].spacing(6)));
        }

        col.width(Length::Fill).into()
    }
}

fn color_dot<'a, M: 'a>(hex: &str) -> Element<'a, M> {
    let (r, g, b) = parse_hex_rgb(hex);
    let c = Color::from_rgb(r as f32, g as f32, b as f32);
    container(Space::new().width(12).height(12))
        .style(move |_| container::Style {
            background: Some(Background::Color(c)),
            border: Border {
                color: Color::from_rgba(1.0, 1.0, 1.0, 0.28),
                width: 1.0,
                radius: border::Radius::from(999.0),
            },
            ..Default::default()
        })
        .into()
}

fn hook_editor_style<'a>(
    tokens: &'a StyleTokens,
) -> impl Fn(&iced::Theme, text_editor::Status) -> text_editor::Style + 'a {
    move |_theme, status| {
        let focused = matches!(status, text_editor::Status::Focused { .. });
        text_editor::Style {
            background: Background::Color(tokens.bg_recessed(0.95)),
            border: Border {
                color: if focused {
                    tokens.accent(1.0)
                } else {
                    tokens.accent(0.35)
                },
                width: 1.0,
                radius: border::Radius::from((8.0 * tokens.rounding_scale).max(0.0)),
            },
            placeholder: tokens.fg_muted(),
            value: tokens.fg_main(),
            selection: tokens.selection(0.45),
        }
    }
}

// =============================================================================
// PURE-RUST HSV COLOR WHEEL & BRIGHTNESS BAR WIDGETS (Mesh::Solid)
// =============================================================================

#[derive(Default)]
struct WheelDragState {
    dragging: bool,
}

struct HsvWheelWidget {
    hue: f64,
    sat: f64,
    val: f64,
}

impl HsvWheelWidget {
    const SIZE: f32 = 168.0;

    fn publish_xy(&self, bounds: Rectangle, pos: iced::Point, shell: &mut Shell<'_, ThemesMsg>) {
        let cx = bounds.width as f64 / 2.0;
        let cy = bounds.height as f64 / 2.0;
        let radius = ((bounds.width.min(bounds.height) as f64 / 2.0) - 2.0).max(1.0);
        let dx = pos.x as f64 - cx;
        let dy = pos.y as f64 - cy;
        let sat = ((dx * dx + dy * dy).sqrt() / radius).clamp(0.0, 1.0);
        let hue = dy.atan2(dx).to_degrees().rem_euclid(360.0);
        shell.publish(ThemesMsg::WheelHueSatChanged(hue, sat));
    }
}

impl Widget<ThemesMsg, iced::Theme, iced::Renderer> for HsvWheelWidget {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<WheelDragState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(WheelDragState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(Self::SIZE), Length::Fixed(Self::SIZE))
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        _limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(Size::new(Self::SIZE, Self::SIZE))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, ThemesMsg>,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let st = tree.state.downcast_mut::<WheelDragState>();

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(pos) = cursor.position_in(bounds) {
                    st.dragging = true;
                    self.publish_xy(bounds, pos, shell);
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if st.dragging {
                    st.dragging = false;
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if st.dragging {
                    if let Some(pos) = cursor.position() {
                        let local = iced::Point::new(pos.x - bounds.x, pos.y - bounds.y);
                        self.publish_xy(bounds, local, shell);
                        shell.capture_event();
                    }
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let st = tree.state.downcast_ref::<WheelDragState>();
        if st.dragging || cursor.is_over(layout.bounds()) {
            mouse::Interaction::Crosshair
        } else {
            mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(clipped) = bounds.intersection(viewport) else {
            return;
        };

        let cx = bounds.x + bounds.width * 0.5;
        let cy = bounds.y + bounds.height * 0.5;
        let radius = (bounds.width.min(bounds.height) * 0.5 - 2.0).max(1.0);

        // Tessellate polar HSV disk (center white -> perimeter saturated hue)
        const SEGS: usize = 72;
        const RINGS: usize = 6;
        let mut vertices = Vec::with_capacity(1 + SEGS * RINGS);
        let mut indices = Vec::with_capacity(SEGS * 3 + SEGS * (RINGS - 1) * 6);

        vertices.push(SolidVertex2D {
            position: [cx, cy],
            color: gfx_color::pack(Color::WHITE),
        });

        for ring in 1..=RINGS {
            let sat = ring as f64 / RINGS as f64;
            let r_px = radius * sat as f32;
            for seg in 0..SEGS {
                let angle_deg = (seg as f64 / SEGS as f64) * 360.0;
                let angle_rad = angle_deg.to_radians() as f32;
                let (rr, gg, bb) = hsv_to_rgb(angle_deg, sat, 1.0);
                vertices.push(SolidVertex2D {
                    position: [cx + angle_rad.cos() * r_px, cy + angle_rad.sin() * r_px],
                    color: gfx_color::pack(Color::from_rgb(rr as f32, gg as f32, bb as f32)),
                });
            }
        }

        // Inner triangle fan (ring 1)
        for seg in 0..SEGS {
            let next = (seg + 1) % SEGS;
            indices.extend_from_slice(&[0, 1 + seg as u32, 1 + next as u32]);
        }
        // Outer concentric rings
        for ring in 1..RINGS {
            let inner_base = 1 + (ring - 1) * SEGS;
            let outer_base = 1 + ring * SEGS;
            for seg in 0..SEGS {
                let next = (seg + 1) % SEGS;
                let i0 = (inner_base + seg) as u32;
                let i1 = (inner_base + next) as u32;
                let o0 = (outer_base + seg) as u32;
                let o1 = (outer_base + next) as u32;
                indices.extend_from_slice(&[i0, o0, o1, i0, o1, i1]);
            }
        }

        renderer.draw_mesh(Mesh::Solid {
            buffers: Indexed { vertices, indices },
            transformation: Transformation::IDENTITY,
            clip_bounds: clipped,
        });

        // Subtle outer border ring
        let ring_r = 7.0f32;
        let rad = self.hue.to_radians() as f32;
        let px = cx + rad.cos() * (self.sat as f32) * radius;
        let py = cy + rad.sin() * (self.sat as f32) * radius;
        let (pr, pg, pb) = hsv_to_rgb(self.hue, self.sat, self.val);

        renderer.fill_quad(
            renderer::Quad {
                bounds: Rectangle {
                    x: px - ring_r - 1.2,
                    y: py - ring_r - 1.2,
                    width: (ring_r + 1.2) * 2.0,
                    height: (ring_r + 1.2) * 2.0,
                },
                border: Border {
                    color: Color::from_rgba(0.0, 0.0, 0.0, 0.65),
                    width: 1.2,
                    radius: border::Radius::from(999.0),
                },
                ..renderer::Quad::default()
            },
            Background::Color(Color::TRANSPARENT),
        );
        renderer.fill_quad(
            renderer::Quad {
                bounds: Rectangle {
                    x: px - ring_r,
                    y: py - ring_r,
                    width: ring_r * 2.0,
                    height: ring_r * 2.0,
                },
                border: Border {
                    color: Color::from_rgba(1.0, 1.0, 1.0, 0.95),
                    width: 2.0,
                    radius: border::Radius::from(999.0),
                },
                ..renderer::Quad::default()
            },
            Background::Color(Color::from_rgb(pr as f32, pg as f32, pb as f32)),
        );
    }
}

struct BrightnessBarWidget {
    hue: f64,
    sat: f64,
    val: f64,
}

impl BrightnessBarWidget {
    fn publish_x(&self, bounds: Rectangle, x: f32, shell: &mut Shell<'_, ThemesMsg>) {
        let w = (bounds.width as f64 - 4.0).max(1.0);
        let v = ((x as f64 - 2.0) / w).clamp(0.0, 1.0);
        shell.publish(ThemesMsg::WheelValChanged(v));
    }
}

impl Widget<ThemesMsg, iced::Theme, iced::Renderer> for BrightnessBarWidget {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<WheelDragState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(WheelDragState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fixed(22.0))
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = limits.resolve(Length::Fill, Length::Fixed(22.0), Size::new(240.0, 22.0));
        layout::Node::new(size)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, ThemesMsg>,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let st = tree.state.downcast_mut::<WheelDragState>();

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(pos) = cursor.position_in(bounds) {
                    st.dragging = true;
                    self.publish_x(bounds, pos.x, shell);
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if st.dragging {
                    st.dragging = false;
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if st.dragging {
                    if let Some(pos) = cursor.position() {
                        self.publish_x(bounds, pos.x - bounds.x, shell);
                        shell.capture_event();
                    }
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let st = tree.state.downcast_ref::<WheelDragState>();
        if st.dragging || cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(clipped) = bounds.intersection(viewport) else {
            return;
        };
        let x0 = bounds.x + 2.0;
        let y0 = bounds.y + 3.0;
        let rw = (bounds.width - 4.0).max(1.0);
        let rh = (bounds.height - 6.0).max(1.0);
        let (fr, fg, fb) = hsv_to_rgb(self.hue, self.sat, 1.0);
        let left_c = gfx_color::pack(Color::BLACK);
        let right_c = gfx_color::pack(Color::from_rgb(fr as f32, fg as f32, fb as f32));

        renderer.draw_mesh(Mesh::Solid {
            buffers: Indexed {
                vertices: vec![
                    SolidVertex2D {
                        position: [x0, y0],
                        color: left_c,
                    },
                    SolidVertex2D {
                        position: [x0 + rw, y0],
                        color: right_c,
                    },
                    SolidVertex2D {
                        position: [x0 + rw, y0 + rh],
                        color: right_c,
                    },
                    SolidVertex2D {
                        position: [x0, y0 + rh],
                        color: left_c,
                    },
                ],
                indices: vec![0, 1, 2, 0, 2, 3],
            },
            transformation: Transformation::IDENTITY,
            clip_bounds: clipped,
        });

        renderer.fill_quad(
            renderer::Quad {
                bounds: Rectangle {
                    x: x0,
                    y: y0,
                    width: rw,
                    height: rh,
                },
                border: Border {
                    color: Color::from_rgba(1.0, 1.0, 1.0, 0.25),
                    width: 1.0,
                    radius: border::Radius::from(4.0),
                },
                ..renderer::Quad::default()
            },
            Background::Color(Color::TRANSPARENT),
        );

        let tx = (x0 + (self.val.clamp(0.0, 1.0) as f32) * rw).clamp(x0 + 6.0, x0 + rw - 6.0);
        let ty = bounds.y + bounds.height * 0.5;
        let (cr, cg, cb) = hsv_to_rgb(self.hue, self.sat, self.val);
        let thumb_r = 7.5f32;
        renderer.fill_quad(
            renderer::Quad {
                bounds: Rectangle {
                    x: tx - thumb_r,
                    y: ty - thumb_r,
                    width: thumb_r * 2.0,
                    height: thumb_r * 2.0,
                },
                border: Border {
                    color: Color::from_rgba(1.0, 1.0, 1.0, 0.95),
                    width: 2.0,
                    radius: border::Radius::from(999.0),
                },
                ..renderer::Quad::default()
            },
            Background::Color(Color::from_rgb(cr as f32, cg as f32, cb as f32)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsv_rgb_round_trip_and_hex_parse() {
        for (h, s, v) in [(0.0, 1.0, 1.0), (135.0, 0.72, 0.85), (315.0, 0.50, 0.91)] {
            let (r, g, b) = hsv_to_rgb(h, s, v);
            let (h2, s2, v2) = rgb_to_hsv(r, g, b);
            assert!((h - h2).abs() < 0.01 || (h - h2).abs() > 359.99);
            assert!((s - s2).abs() < 1e-4);
            assert!((v - v2).abs() < 1e-4);
        }
        let (r, g, b) = parse_hex_rgb("#e975ca");
        assert!((r - 233.0 / 255.0).abs() < 1e-4);
        assert!((g - 117.0 / 255.0).abs() < 1e-4);
        assert!((b - 202.0 / 255.0).abs() < 1e-4);
    }

    #[test]
    fn parses_shared_and_theme_definition_json() {
        let dir = std::env::temp_dir().join(format!("lily_theme_imp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        std::env::set_var("XDG_CONFIG_HOME", &dir);

        let shared = r#"{"palette":{"bg_main":"111111","accent":"ff00aa"},"button_style":"neon","ui_font":"Josefin Sans","font_scale":1.0,"rounding_scale":1.0,"glass_opacity":0.7}"#;
        assert_eq!(
            import_theme_json_or_def(shared).unwrap(),
            ImportedJsonKind::Shared
        );

        let def_json = serde_json::to_string(&ThemeDefinition::default()).unwrap();
        match import_theme_json_or_def(&def_json).unwrap() {
            ImportedJsonKind::ThemeDefinition(name) => assert_eq!(name, "Custom Theme"),
            _ => panic!("expected ThemeDefinition"),
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
