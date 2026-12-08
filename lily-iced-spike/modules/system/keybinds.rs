use iced::keyboard::key::Named;
use iced::keyboard::{self, Key, Modifiers};
use iced::widget::{column, container, row, text, Space};
use iced::{Alignment, Element, Event, Length, Subscription, Task};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::chrome::spawn_blocking_task;
use crate::core::config::{self, VimBindsConfig};
use crate::core::events::CoreEvent;
use crate::core::module::{ModuleContext, ModuleKind};
use crate::style::widgets::{
    destructive_btn, fav_item_btn, kbd_pill, line_del_btn, plan_fmt_btn, primary_btn, search_bar,
    section_header, subnote, sys_card, themed_input,
};
use crate::style::StyleTokens;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeybindEntry {
    pub group: String,
    pub keys: String,
    pub desc: String,
    pub raw: String,
    pub line_idx: usize,
    pub editable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeybindSubTab {
    Hyprland,
    Dashboard,
    Vim,
}

#[derive(Clone, Debug)]
pub enum KeybindsMsg {
    Refresh,
    SnapshotLoaded {
        gen: u64,
        entries: Vec<KeybindEntry>,
    },
    SwitchSubTab(KeybindSubTab),
    SearchChanged(String),
    ToggleAddCard,
    AddModsChanged(String),
    AddKeyChanged(String),
    ToggleRecordKey,
    RecordedKey {
        mods: String,
        key: String,
    },
    SelectActionKind(&'static str),
    AddParamChanged(String),
    SaveNewKeybind,
    KeybindSaved {
        gen: u64,
        result: Result<String, String>,
    },
    ArmDelete(usize),
    DisarmDelete(u64),
    ConfirmDelete(usize),
    DeleteFinished {
        gen: u64,
        result: Result<(), String>,
    },

    // Dashboard tab
    ToggleEscToClose,
    SetTabJumpMode(String),
    CliComboChanged(String, String),
    CopyCliCmd(String),
    BindCliCmd {
        combo: String,
        cmd: String,
    },

    // Vim tab
    ToggleVimEnabled,
    ToggleVimStartNormal,
    ToggleVimShowBadge,
    VimFieldChanged(usize, String),
    SaveVimBinds,
    ResetVimDefaults,
}

pub struct KeybindsState {
    pub entries: Vec<KeybindEntry>,
    pub sub_tab: KeybindSubTab,
    pub search_query: String,
    pub add_open: bool,
    pub add_mods: String,
    pub add_key: String,
    pub recording: bool,
    pub action_kind: &'static str,
    pub add_param: String,
    pub add_status: Option<String>,
    pub armed_delete: Option<usize>,
    delete_arm_gen: u64,

    pub dash_combos: HashMap<String, String>,
    pub dash_status: Option<String>,

    pub vim_fields: [String; 14],
    pub vim_status: Option<String>,

    in_flight: bool,
    gen: u64,
}

impl Default for KeybindsState {
    fn default() -> Self {
        Self::new()
    }
}

pub fn parse_quoted_str(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i] != b'"' && bytes[i] != b'\'' {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    let quote = bytes[i];
    i += 1;
    let mut out = String::new();
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            out.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return Some(out);
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    None
}

pub fn prettify_key_combo(raw: &str) -> String {
    let mut s = raw
        .replace("Super_L", "(Tap)")
        .replace("mouse:272", "Left Drag")
        .replace("mouse:273", "Right Drag")
        .replace("mouse_down", "Scroll Down")
        .replace("mouse_up", "Scroll Up")
        .replace("XF86AudioRaiseVolume", "Vol Up")
        .replace("XF86AudioLowerVolume", "Vol Down")
        .replace("XF86AudioMute", "Audio Mute")
        .replace("XF86AudioMicMute", "Mic Mute")
        .replace("XF86MonBrightnessUp", "Brightness Up")
        .replace("XF86MonBrightnessDown", "Brightness Down")
        .replace("XF86AudioNext", "Media Next")
        .replace("XF86AudioPrev", "Media Prev")
        .replace("XF86AudioPause", "Media Pause")
        .replace("XF86AudioPlay", "Media Play")
        .replace(" + (Tap)", " (Tap)")
        .trim()
        .to_string();
    if let Some((prefix, last)) = s.rsplit_once(" + ") {
        if last.len() == 1 && last.chars().all(|c| c.is_ascii_lowercase()) {
            s = format!("{} + {}", prefix, last.to_uppercase());
        }
    }
    s
}

pub fn describe_bind_action(action: &str) -> (String, String) {
    let a = action.trim();
    if let Some(rest) = a.strip_prefix("hl.dsp.exec_cmd(") {
        let cmd = parse_quoted_str(rest).unwrap_or_else(|| rest.to_string());
        if cmd.contains("lumine-capture") {
            let desc = if cmd.contains("-m") {
                "Screenshot active monitor".to_string()
            } else if cmd.contains("-f") {
                "Screenshot all monitors".to_string()
            } else if cmd.contains("ocr") {
                "Region OCR to clipboard".to_string()
            } else {
                "Screenshot region / editor".to_string()
            };
            return ("CAPTURE & SCREENSHOTS".to_string(), desc);
        }
        if cmd.contains("swayosd-client") || cmd.contains("playerctl") {
            let desc = if cmd.contains("output-volume raise") {
                "Volume up".to_string()
            } else if cmd.contains("output-volume lower") {
                "Volume down".to_string()
            } else if cmd.contains("output-volume mute") {
                "Toggle audio mute".to_string()
            } else if cmd.contains("input-volume mute") {
                "Toggle mic mute".to_string()
            } else if cmd.contains("brightness raise") {
                "Brightness up".to_string()
            } else if cmd.contains("brightness lower") {
                "Brightness down".to_string()
            } else if cmd.contains("playerctl next") {
                "Next track".to_string()
            } else if cmd.contains("playerctl previous") {
                "Previous track".to_string()
            } else if cmd.contains("playerctl play-pause") {
                "Play / pause media".to_string()
            } else {
                cmd.clone()
            };
            return ("MEDIA & HARDWARE".to_string(), desc);
        }
        let desc = if cmd.contains("lily-dashboard") || cmd.contains("lily-iced-spike") {
            "Toggle Lily Dashboard".to_string()
        } else if cmd.contains("kitty") {
            "Open terminal (kitty)".to_string()
        } else if cmd.contains("dolphin") {
            "Open file manager (dolphin)".to_string()
        } else if cmd.contains("wofi") {
            "Toggle app launcher (wofi)".to_string()
        } else if cmd.contains("hyprlauncher") {
            "Open hyprlauncher".to_string()
        } else if cmd.contains("power-menu") {
            "Open power menu".to_string()
        } else if cmd.contains("wallpaper-carousel") {
            "Open wallpaper carousel".to_string()
        } else if cmd.contains("waybar") {
            "Restart Waybar".to_string()
        } else {
            format!("Run: {}", cmd)
        };
        return ("APPS & LAUNCHERS".to_string(), desc);
    }

    if a.starts_with("hl.dsp.window.close") {
        return (
            "WINDOW MANAGEMENT".to_string(),
            "Close active window".to_string(),
        );
    }
    if a.starts_with("hl.dsp.window.float") || a.starts_with("hl.dsp.window.toggle_floating") {
        return (
            "WINDOW MANAGEMENT".to_string(),
            "Toggle floating window".to_string(),
        );
    }
    if a.starts_with("hl.dsp.window.fullscreen") {
        return (
            "WINDOW MANAGEMENT".to_string(),
            "Toggle fullscreen".to_string(),
        );
    }
    if a.starts_with("hl.dsp.window.drag") {
        return (
            "WINDOW MANAGEMENT".to_string(),
            "Move window (mouse drag)".to_string(),
        );
    }
    if a.starts_with("hl.dsp.window.resize") {
        return (
            "WINDOW MANAGEMENT".to_string(),
            "Resize window (mouse drag)".to_string(),
        );
    }
    if a.starts_with("hl.dsp.layout(") {
        let mode = parse_quoted_str(a).unwrap_or_else(|| "layout".to_string());
        let desc = if mode == "togglesplit" {
            "Toggle dwindle split direction".to_string()
        } else {
            format!("Layout: {}", mode)
        };
        return ("WINDOW MANAGEMENT".to_string(), desc);
    }
    if a.starts_with("hl.dsp.focus(") {
        if let Some(dir_pos) = a.find("direction") {
            if let Some(dir) = parse_quoted_str(&a[dir_pos..]) {
                return ("WINDOW MANAGEMENT".to_string(), format!("Focus {}", dir));
            }
        }
        if a.contains("e+1") {
            return (
                "WORKSPACES & SCRATCHPADS".to_string(),
                "Next workspace".to_string(),
            );
        }
        if a.contains("e-1") {
            return (
                "WORKSPACES & SCRATCHPADS".to_string(),
                "Previous workspace".to_string(),
            );
        }
        if a.contains("workspace") {
            return (
                "WORKSPACES & SCRATCHPADS".to_string(),
                "Switch workspace".to_string(),
            );
        }
    }
    if a.starts_with("hl.dsp.window.move(") {
        if let Some(dir_pos) = a.find("direction") {
            if let Some(dir) = parse_quoted_str(&a[dir_pos..]) {
                return (
                    "WINDOW MANAGEMENT".to_string(),
                    format!("Move window {}", dir),
                );
            }
        }
        if let Some(ws_pos) = a.find("workspace") {
            if let Some(ws) = parse_quoted_str(&a[ws_pos..]) {
                if let Some(sp) = ws.strip_prefix("special:") {
                    return (
                        "WORKSPACES & SCRATCHPADS".to_string(),
                        format!("Send window to '{}' scratchpad", sp),
                    );
                }
                return (
                    "WORKSPACES & SCRATCHPADS".to_string(),
                    format!("Move window to workspace {}", ws),
                );
            }
            return (
                "WORKSPACES & SCRATCHPADS".to_string(),
                "Move window to workspace".to_string(),
            );
        }
    }
    if a.starts_with("hl.dsp.workspace.toggle_special(") {
        let name = parse_quoted_str(a).unwrap_or_else(|| "special".to_string());
        return (
            "WORKSPACES & SCRATCHPADS".to_string(),
            format!("Toggle '{}' scratchpad", name),
        );
    }
    ("OTHER".to_string(), a.to_string())
}

pub fn eval_lua_key_expr(expr: &str, vars: &HashMap<String, String>) -> String {
    let mut out = String::new();
    for part in expr.split("..") {
        let p = part.trim();
        if let Some(lit) = parse_quoted_str(p) {
            out.push_str(&lit);
        } else if let Some(val) = vars.get(p) {
            out.push_str(val);
        } else if p == "key" || p == "i" {
            out.push_str("1..0");
        } else {
            out.push_str(p);
        }
    }
    prettify_key_combo(&out)
}

pub fn split_top_level_args(s: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for ch in s.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quote.is_some() {
            cur.push(ch);
            escaped = true;
            continue;
        }
        if let Some(q) = in_quote {
            cur.push(ch);
            if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                in_quote = Some(ch);
                cur.push(ch);
            }
            '(' | '{' | '[' => {
                depth += 1;
                cur.push(ch);
            }
            ')' | '}' | ']' => {
                depth -= 1;
                cur.push(ch);
            }
            ',' if depth == 0 => {
                args.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        args.push(cur.trim().to_string());
    }
    args
}

pub fn parse_keybinds_content(content: &str) -> Vec<KeybindEntry> {
    let mut vars: HashMap<String, String> = HashMap::new();
    let mut entries = Vec::new();

    for (line_idx, raw_line) in content.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("--") || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("local ") {
            if let Some((lhs, rhs)) = rest.split_once('=') {
                if let Some(val) = parse_quoted_str(rhs) {
                    vars.insert(lhs.trim().to_string(), val);
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix('$') {
            if let Some((lhs, rhs)) = rest.split_once('=') {
                let val = rhs.split('#').next().unwrap_or("").trim().to_string();
                vars.insert(format!("${}", lhs.trim()), val);
            }
            continue;
        }

        if let Some(bind_start) = line.find("hl.bind(") {
            let after = &line[bind_start + "hl.bind(".len()..];
            if let Some(end_idx) = after.rfind(')') {
                let inner = &after[..end_idx];
                let args = split_top_level_args(inner);
                if args.len() >= 2 {
                    let keys = eval_lua_key_expr(&args[0], &vars);
                    let (group, mut desc) = describe_bind_action(&args[1]);
                    let is_loop = keys.contains("1..0") || line.contains("tostring(");
                    if keys.contains("1..0") {
                        if desc == "Switch workspace" {
                            desc = "Switch to workspace 1–10".to_string();
                        } else if desc == "Move window to workspace" {
                            desc = "Move active window to workspace 1–10".to_string();
                        }
                    }
                    entries.push(KeybindEntry {
                        group,
                        keys,
                        desc,
                        raw: args[1].clone(),
                        line_idx,
                        editable: !is_loop && bind_start == 0,
                    });
                }
            }
            continue;
        }

        if line.starts_with("bind") {
            if let Some((lhs, rhs)) = line.split_once('=') {
                let lhs = lhs.trim();
                if lhs == "bind" || (lhs.starts_with("bind") && lhs.len() <= 8) {
                    let body = rhs.split('#').next().unwrap_or("").trim();
                    let parts: Vec<&str> = body.splitn(4, ',').map(|s| s.trim()).collect();
                    if parts.len() >= 3 {
                        let mut mods = parts[0].to_string();
                        for (k, v) in &vars {
                            mods = mods.replace(k, v);
                        }
                        let key = parts[1];
                        let combo = if mods.is_empty() {
                            prettify_key_combo(key)
                        } else {
                            prettify_key_combo(&format!("{} + {}", mods.replace(' ', " + "), key))
                        };
                        let dispatcher = parts[2];
                        let params = parts.get(3).copied().unwrap_or("");
                        let raw = if params.is_empty() {
                            dispatcher.to_string()
                        } else {
                            format!("{} {}", dispatcher, params)
                        };
                        let (group, desc) = match dispatcher {
                            "exec" => ("APPS & LAUNCHERS".to_string(), format!("Run: {}", params)),
                            "killactive" => (
                                "WINDOW MANAGEMENT".to_string(),
                                "Close active window".to_string(),
                            ),
                            "togglefloating" => (
                                "WINDOW MANAGEMENT".to_string(),
                                "Toggle floating window".to_string(),
                            ),
                            "fullscreen" => (
                                "WINDOW MANAGEMENT".to_string(),
                                "Toggle fullscreen".to_string(),
                            ),
                            "movefocus" => {
                                ("WINDOW MANAGEMENT".to_string(), format!("Focus {}", params))
                            }
                            "movewindow" => (
                                "WINDOW MANAGEMENT".to_string(),
                                format!("Move window {}", params),
                            ),
                            "workspace" => (
                                "WORKSPACES & SCRATCHPADS".to_string(),
                                format!("Workspace {}", params),
                            ),
                            "movetoworkspace" => (
                                "WORKSPACES & SCRATCHPADS".to_string(),
                                format!("Move to workspace {}", params),
                            ),
                            "togglespecialworkspace" => (
                                "WORKSPACES & SCRATCHPADS".to_string(),
                                format!("Toggle '{}' scratchpad", params),
                            ),
                            _ => ("OTHER".to_string(), raw.clone()),
                        };
                        entries.push(KeybindEntry {
                            group,
                            keys: combo,
                            desc,
                            raw,
                            line_idx,
                            editable: true,
                        });
                    }
                }
            }
        }
    }

    entries
}

pub fn fetch_keybinds_snapshot() -> Vec<KeybindEntry> {
    let path = config::resolve_keybinds_file();
    let Ok(content) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    parse_keybinds_content(&content)
}

pub fn is_lua_keybinds_file(path: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("lua") => true,
        Some(ext) if ext.eq_ignore_ascii_case("conf") => false,
        _ => config::is_hyprlua(),
    }
}

pub fn format_hypr_keybind_line(
    is_lua: bool,
    mods: &str,
    key: &str,
    action_kind: &str,
    param: &str,
) -> Result<String, String> {
    let clean_key = key.trim();
    if clean_key.is_empty() {
        return Err("Enter or record a key first.".to_string());
    }
    let mod_parts: Vec<&str> = mods
        .split(|c: char| c.is_whitespace() || c == '+' || c == ',')
        .filter(|s| !s.is_empty())
        .collect();
    let clean_param = param.trim();

    if is_lua {
        let combo = if mod_parts.is_empty() {
            clean_key.to_string()
        } else {
            format!("{} + {}", mod_parts.join(" + "), clean_key)
        };
        let esc_param = clean_param.replace('\\', "\\\\").replace('"', "\\\"");
        let action_expr = match action_kind {
            "exec" => {
                if clean_param.is_empty() {
                    return Err("Enter a command to run.".to_string());
                }
                format!("hl.dsp.exec_cmd(\"{}\")", esc_param)
            }
            "killactive" => "hl.dsp.window.close()".to_string(),
            "togglefloating" => "hl.dsp.window.toggle_floating()".to_string(),
            "fullscreen" => "hl.dsp.window.fullscreen()".to_string(),
            "workspace" => {
                if clean_param.is_empty() {
                    return Err("Enter a workspace number or name.".to_string());
                }
                if clean_param.parse::<i32>().is_ok() {
                    format!("hl.dsp.focus({{ workspace = {} }})", clean_param)
                } else {
                    format!("hl.dsp.focus({{ workspace = \"{}\" }})", esc_param)
                }
            }
            _ => {
                if clean_param.is_empty() {
                    return Err("Enter a custom Hyprlua action expression.".to_string());
                }
                clean_param.to_string()
            }
        };
        Ok(format!("hl.bind(\"{}\", {})", combo, action_expr))
    } else {
        let mod_str = mod_parts.join(" ");
        let (disp, arg) = match action_kind {
            "exec" => {
                if clean_param.is_empty() {
                    return Err("Enter a command to run.".to_string());
                }
                ("exec", clean_param)
            }
            "killactive" => ("killactive", ""),
            "togglefloating" => ("togglefloating", ""),
            "fullscreen" => ("fullscreen", ""),
            "workspace" => {
                if clean_param.is_empty() {
                    return Err("Enter a workspace number or name.".to_string());
                }
                ("workspace", clean_param)
            }
            _ => {
                if clean_param.is_empty() {
                    return Err("Enter a custom dispatcher (e.g. movetoworkspace, 2).".to_string());
                }
                return Ok(format!(
                    "bind = {}, {}, {}",
                    mod_str, clean_key, clean_param
                ));
            }
        };
        if arg.is_empty() {
            Ok(format!("bind = {}, {}, {},", mod_str, clean_key, disp))
        } else {
            Ok(format!(
                "bind = {}, {}, {}, {}",
                mod_str, clean_key, disp, arg
            ))
        }
    }
}

pub fn append_keybind_to_file(
    mods: &str,
    key: &str,
    action_kind: &str,
    param: &str,
) -> Result<String, String> {
    let path = config::resolve_keybinds_file();
    let is_lua = is_lua_keybinds_file(&path);
    let new_line = format_hypr_keybind_line(is_lua, mods, key, action_kind, param)?;

    let mut content = fs::read_to_string(&path).unwrap_or_default();
    if path.exists() {
        let mut bak = path.as_os_str().to_os_string();
        bak.push(".bak");
        let _ = fs::copy(&path, PathBuf::from(bak));
    } else if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let marker = if is_lua {
        "-- [Lily Dashboard Keybinds]"
    } else {
        "# [Lily Dashboard Keybinds]"
    };
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    if !content.contains(marker) {
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(marker);
        content.push('\n');
    }
    content.push_str(&new_line);
    content.push('\n');

    fs::write(&path, &content).map_err(|e| format!("Write failed: {}", e))?;
    config::hypr_reload_preserving_overrides();

    let fname = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "keybinds".to_string());
    Ok(format!("Saved to {} & reloaded Hyprland!", fname))
}

pub fn delete_keybind_line(line_idx: usize) -> Result<(), String> {
    let path = config::resolve_keybinds_file();
    let content = fs::read_to_string(&path).map_err(|e| format!("Read failed: {}", e))?;
    let mut lines: Vec<&str> = content.lines().collect();
    if line_idx >= lines.len() {
        return Err("Line out of range".to_string());
    }
    let mut bak = path.as_os_str().to_os_string();
    bak.push(".bak");
    let _ = fs::copy(&path, PathBuf::from(bak));

    lines.remove(line_idx);
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    fs::write(&path, out).map_err(|e| format!("Write failed: {}", e))?;
    config::hypr_reload_preserving_overrides();
    Ok(())
}

fn vim_fields_from_config(v: &VimBindsConfig) -> [String; 14] {
    [
        v.down.clone(),
        v.up.clone(),
        v.left.clone(),
        v.right.clone(),
        v.pane_left.clone(),
        v.pane_right.clone(),
        v.next_tab.clone(),
        v.prev_tab.clone(),
        v.top.clone(),
        v.bottom.clone(),
        v.search.clone(),
        v.insert.clone(),
        v.context_menu.clone(),
        v.close.clone(),
    ]
}

fn build_default_dash_combos() -> HashMap<String, String> {
    let mut map = HashMap::new();
    for m in crate::modules_gen::all_modules()
        .into_iter()
        .filter(|m| m.kind == ModuleKind::Tab)
    {
        let flag = format!("--tab {}", m.id);
        let default_key: String = match m.id {
            "clipboard" => "V".to_string(),
            "passwords" => "K".to_string(),
            _ => m
                .title
                .chars()
                .find(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_uppercase().to_string())
                .unwrap_or_else(|| "X".to_string()),
        };
        map.insert(flag, format!("SUPER+SHIFT+{}", default_key));
    }
    map.insert("--switcher".to_string(), "ALT+Tab".to_string());
    map.insert("--switcher-prev".to_string(), "ALT+SHIFT+Tab".to_string());
    map
}

fn map_recorded_key_name(key: &Key) -> Option<String> {
    match key {
        Key::Named(n) => {
            // Ignore bare modifier presses until the actual key is struck
            if matches!(
                n,
                Named::Shift
                    | Named::Control
                    | Named::Alt
                    | Named::AltGraph
                    | Named::Super
                    | Named::Meta
                    | Named::Hyper
            ) {
                return None;
            }
            let s = match n {
                Named::Enter => "Return",
                Named::Escape => "Escape",
                Named::Tab => "Tab",
                Named::Space => "space",
                Named::Backspace => "BackSpace",
                Named::Delete => "Delete",
                Named::Insert => "Insert",
                Named::Home => "Home",
                Named::End => "End",
                Named::PageUp => "Page_Up",
                Named::PageDown => "Page_Down",
                Named::ArrowUp => "Up",
                Named::ArrowDown => "Down",
                Named::ArrowLeft => "Left",
                Named::ArrowRight => "Right",
                Named::F1 => "F1",
                Named::F2 => "F2",
                Named::F3 => "F3",
                Named::F4 => "F4",
                Named::F5 => "F5",
                Named::F6 => "F6",
                Named::F7 => "F7",
                Named::F8 => "F8",
                Named::F9 => "F9",
                Named::F10 => "F10",
                Named::F11 => "F11",
                Named::F12 => "F12",
                Named::PrintScreen => "Print",
                _ => return None,
            };
            Some(s.to_string())
        }
        Key::Character(c) => {
            let s = c.as_str().trim();
            if s.is_empty() {
                None
            } else if s == " " {
                Some("space".to_string())
            } else if s.chars().count() == 1 {
                Some(s.to_uppercase())
            } else {
                Some(s.to_string())
            }
        }
        Key::Unidentified => None,
    }
}

fn modifiers_to_hypr_str(m: Modifiers) -> String {
    let mut parts = Vec::new();
    if m.logo() {
        parts.push("SUPER");
    }
    if m.control() {
        parts.push("CTRL");
    }
    if m.alt() {
        parts.push("ALT");
    }
    if m.shift() {
        parts.push("SHIFT");
    }
    parts.join(" ")
}

impl KeybindsState {
    pub fn new() -> Self {
        let cfg = config::get();
        Self {
            entries: Vec::new(),
            sub_tab: KeybindSubTab::Hyprland,
            search_query: String::new(),
            add_open: false,
            add_mods: "SUPER".to_string(),
            add_key: String::new(),
            recording: false,
            action_kind: "exec",
            add_param: String::new(),
            add_status: None,
            armed_delete: None,
            delete_arm_gen: 0,
            dash_combos: build_default_dash_combos(),
            dash_status: None,
            vim_fields: vim_fields_from_config(&cfg.bindings.vim),
            vim_status: None,
            in_flight: false,
            gen: 1,
        }
    }

    pub fn invalidate(&mut self) {
        self.in_flight = false;
        self.recording = false;
        self.armed_delete = None;
        self.delete_arm_gen = self.delete_arm_gen.wrapping_add(1);
        self.gen = self.gen.wrapping_add(1);
    }

    pub fn trigger_refresh(&mut self) -> Task<KeybindsMsg> {
        if self.in_flight {
            return Task::none();
        }
        self.in_flight = true;
        let gen = self.gen;
        spawn_blocking_task(move || KeybindsMsg::SnapshotLoaded {
            gen,
            entries: fetch_keybinds_snapshot(),
        })
    }

    /// ZERO-IDLE RULE: only subscribes to keyboard events while actively recording a shortcut.
    pub fn subscription(&self) -> Subscription<KeybindsMsg> {
        if !self.recording {
            return Subscription::none();
        }
        iced::event::listen_with(|event, _status, _id| match event {
            Event::Keyboard(keyboard::Event::KeyPressed {
                ref key,
                ref physical_key,
                modifiers,
                ..
            }) => {
                let mut key_name = map_recorded_key_name(key);
                if key_name.is_none() {
                    if let keyboard::key::Physical::Code(code) = physical_key {
                        let cstr = format!("{:?}", code);
                        if let Some(ch) = cstr.strip_prefix("Key") {
                            key_name = Some(ch.to_string());
                        }
                    }
                }
                key_name.map(|k| KeybindsMsg::RecordedKey {
                    mods: modifiers_to_hypr_str(modifiers),
                    key: k,
                })
            }
            _ => None,
        })
    }

    pub fn update(&mut self, msg: KeybindsMsg, ctx: &mut ModuleContext<'_>) -> Task<KeybindsMsg> {
        match msg {
            KeybindsMsg::Refresh => self.trigger_refresh(),
            KeybindsMsg::SnapshotLoaded { gen, entries } => {
                if gen != self.gen {
                    return Task::none();
                }
                self.in_flight = false;
                self.entries = entries;
                Task::none()
            }
            KeybindsMsg::SwitchSubTab(st) => {
                ctx.play_sound("button_click");
                self.sub_tab = st;
                if st != KeybindSubTab::Hyprland {
                    self.recording = false;
                }
                Task::none()
            }
            KeybindsMsg::SearchChanged(q) => {
                self.search_query = q;
                Task::none()
            }
            KeybindsMsg::ToggleAddCard => {
                ctx.play_sound("button_click");
                self.add_open = !self.add_open;
                if !self.add_open {
                    self.recording = false;
                }
                Task::none()
            }
            KeybindsMsg::AddModsChanged(m) => {
                self.add_mods = m;
                Task::none()
            }
            KeybindsMsg::AddKeyChanged(k) => {
                self.add_key = k;
                Task::none()
            }
            KeybindsMsg::ToggleRecordKey => {
                ctx.play_sound("button_click");
                self.recording = !self.recording;
                Task::none()
            }
            KeybindsMsg::RecordedKey { mods, key } => {
                self.add_mods = mods;
                self.add_key = key;
                self.recording = false;
                ctx.play_sound("button_click");
                Task::none()
            }
            KeybindsMsg::SelectActionKind(kind) => {
                ctx.play_sound("button_click");
                self.action_kind = kind;
                Task::none()
            }
            KeybindsMsg::AddParamChanged(p) => {
                self.add_param = p;
                Task::none()
            }
            KeybindsMsg::SaveNewKeybind => {
                ctx.play_sound("button_click");
                let mods = self.add_mods.clone();
                let key = self.add_key.clone();
                let kind = self.action_kind;
                let param = self.add_param.clone();
                let gen = self.gen;
                spawn_blocking_task(move || KeybindsMsg::KeybindSaved {
                    gen,
                    result: append_keybind_to_file(&mods, &key, kind, &param),
                })
            }
            KeybindsMsg::KeybindSaved { gen, result } => {
                if gen != self.gen {
                    return Task::none();
                }
                match result {
                    Ok(note) => {
                        self.add_status = Some(note);
                        self.add_key.clear();
                        self.add_param.clear();
                        self.trigger_refresh()
                    }
                    Err(err) => {
                        self.add_status = Some(err);
                        Task::none()
                    }
                }
            }
            KeybindsMsg::ArmDelete(line_idx) => {
                ctx.play_sound("button_click");
                self.armed_delete = Some(line_idx);
                self.delete_arm_gen = self.delete_arm_gen.wrapping_add(1);
                let arm_gen = self.delete_arm_gen;
                spawn_blocking_task(move || {
                    std::thread::sleep(Duration::from_secs(3));
                    KeybindsMsg::DisarmDelete(arm_gen)
                })
            }
            KeybindsMsg::DisarmDelete(arm_gen) => {
                if arm_gen == self.delete_arm_gen {
                    self.armed_delete = None;
                }
                Task::none()
            }
            KeybindsMsg::ConfirmDelete(line_idx) => {
                ctx.play_sound("destructive_click");
                self.armed_delete = None;
                let gen = self.gen;
                spawn_blocking_task(move || KeybindsMsg::DeleteFinished {
                    gen,
                    result: delete_keybind_line(line_idx),
                })
            }
            KeybindsMsg::DeleteFinished { gen, result } => {
                if gen != self.gen {
                    return Task::none();
                }
                match result {
                    Ok(()) => self.trigger_refresh(),
                    Err(err) => {
                        self.add_status = Some(err);
                        Task::none()
                    }
                }
            }
            KeybindsMsg::ToggleEscToClose => {
                ctx.play_sound("button_click");
                config::update(|c| c.bindings.esc_to_close = !c.bindings.esc_to_close);
                Task::none()
            }
            KeybindsMsg::SetTabJumpMode(mode) => {
                ctx.play_sound("button_click");
                config::update(|c| {
                    if mode == "off" {
                        c.bindings.tab_jump_enabled = false;
                    } else {
                        c.bindings.tab_jump_enabled = true;
                        c.bindings.tab_jump_mod = mode;
                    }
                });
                Task::none()
            }
            KeybindsMsg::CliComboChanged(flag, val) => {
                self.dash_combos.insert(flag, val);
                Task::none()
            }
            KeybindsMsg::CopyCliCmd(cmd) => {
                ctx.play_sound("button_click");
                if let Ok(mut child) = Command::new("wl-copy").stdin(Stdio::piped()).spawn() {
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(cmd.as_bytes());
                    }
                    let _ = child.wait();
                }
                self.dash_status = Some(format!("Copied: {}", cmd));
                Task::none()
            }
            KeybindsMsg::BindCliCmd { combo, cmd } => {
                ctx.play_sound("button_click");
                let parts: Vec<String> = combo
                    .split('+')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if parts.is_empty() {
                    self.dash_status = Some("Enter a key combo first (e.g. SUPER+V)".to_string());
                    return Task::none();
                }
                let key = parts.last().cloned().unwrap_or_default();
                let mods = if parts.len() > 1 {
                    parts[..parts.len() - 1].join(" ")
                } else {
                    String::new()
                };
                match append_keybind_to_file(&mods, &key, "exec", &cmd) {
                    Ok(msg) => {
                        self.dash_status = Some(msg);
                        self.trigger_refresh()
                    }
                    Err(e) => {
                        self.dash_status = Some(e);
                        Task::none()
                    }
                }
            }
            KeybindsMsg::ToggleVimEnabled => {
                ctx.play_sound("button_click");
                config::update(|c| c.bindings.vim.enabled = !c.bindings.vim.enabled);
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            KeybindsMsg::ToggleVimStartNormal => {
                ctx.play_sound("button_click");
                config::update(|c| {
                    c.bindings.vim.start_in_normal = !c.bindings.vim.start_in_normal;
                });
                Task::none()
            }
            KeybindsMsg::ToggleVimShowBadge => {
                ctx.play_sound("button_click");
                config::update(|c| {
                    c.bindings.vim.show_mode_badge = !c.bindings.vim.show_mode_badge;
                });
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            KeybindsMsg::VimFieldChanged(idx, val) => {
                if idx < 14 {
                    self.vim_fields[idx] = val;
                    self.vim_status = None;
                }
                Task::none()
            }
            KeybindsMsg::SaveVimBinds => {
                ctx.play_sound("button_click");
                let def = VimBindsConfig::default();
                let fields = self.vim_fields.clone();
                let non_empty = |s: &str, fb: &str| -> String {
                    let t = s.trim();
                    if t.is_empty() {
                        fb.to_string()
                    } else {
                        t.to_string()
                    }
                };
                config::update(|c| {
                    let v = &mut c.bindings.vim;
                    v.down = non_empty(&fields[0], &def.down);
                    v.up = non_empty(&fields[1], &def.up);
                    v.left = non_empty(&fields[2], &def.left);
                    v.right = non_empty(&fields[3], &def.right);
                    v.pane_left = non_empty(&fields[4], &def.pane_left);
                    v.pane_right = non_empty(&fields[5], &def.pane_right);
                    v.next_tab = non_empty(&fields[6], &def.next_tab);
                    v.prev_tab = non_empty(&fields[7], &def.prev_tab);
                    v.top = non_empty(&fields[8], &def.top);
                    v.bottom = non_empty(&fields[9], &def.bottom);
                    v.search = non_empty(&fields[10], &def.search);
                    v.insert = non_empty(&fields[11], &def.insert);
                    v.context_menu = non_empty(&fields[12], &def.context_menu);
                    v.close = non_empty(&fields[13], &def.close);
                });
                self.vim_status = Some("Saved Vim binds!".to_string());
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            KeybindsMsg::ResetVimDefaults => {
                ctx.play_sound("button_click");
                let updated = config::update(|c| {
                    let keep_enabled = c.bindings.vim.enabled;
                    c.bindings.vim = VimBindsConfig {
                        enabled: keep_enabled,
                        ..VimBindsConfig::default()
                    };
                });
                self.vim_fields = vim_fields_from_config(&updated.bindings.vim);
                self.vim_status = Some("Reset Vim binds to defaults.".to_string());
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
        }
    }

    pub fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, KeybindsMsg> {
        let cat_bar = row![
            plan_fmt_btn(
                tokens,
                text("Hyprland").size(tokens.fs(11.0)),
                self.sub_tab == KeybindSubTab::Hyprland,
                KeybindsMsg::SwitchSubTab(KeybindSubTab::Hyprland),
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("Dashboard").size(tokens.fs(11.0)),
                self.sub_tab == KeybindSubTab::Dashboard,
                KeybindsMsg::SwitchSubTab(KeybindSubTab::Dashboard),
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("Vim").size(tokens.fs(11.0)),
                self.sub_tab == KeybindSubTab::Vim,
                KeybindsMsg::SwitchSubTab(KeybindSubTab::Vim),
            )
            .width(Length::Fill),
        ]
        .spacing(6);

        let body: Element<'a, KeybindsMsg> = match self.sub_tab {
            KeybindSubTab::Hyprland => self.view_hyprland_tab(tokens),
            KeybindSubTab::Dashboard => self.view_dashboard_tab(tokens),
            KeybindSubTab::Vim => self.view_vim_tab(tokens),
        };

        column![cat_bar, body].spacing(8).width(Length::Fill).into()
    }

    fn view_hyprland_tab<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, KeybindsMsg> {
        let top_row = row![
            container(search_bar(
                tokens,
                "Search keybinds, keys, or apps...",
                &self.search_query,
                None,
                KeybindsMsg::SearchChanged,
                None,
            ))
            .width(Length::Fill),
            primary_btn(
                tokens,
                if self.add_open { "Close" } else { "+ Add" },
                KeybindsMsg::ToggleAddCard,
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let mut col = column![top_row].spacing(8);

        if self.add_open {
            let act_presets: &[(&'static str, &str, &str)] = &[
                ("exec", "Run Cmd", "Command (e.g. kitty, firefox)..."),
                ("killactive", "Close Win", ""),
                ("togglefloating", "Float", ""),
                ("fullscreen", "Fullscreen", ""),
                (
                    "workspace",
                    "Workspace",
                    "Workspace number or name (e.g. 1)...",
                ),
                (
                    "custom",
                    "Custom",
                    "Raw Hyprlua expr or classic dispatcher, param...",
                ),
            ];

            let mut act_grid = column![].spacing(5);
            for chunk in act_presets.chunks(3) {
                let mut r = row![].spacing(5);
                for &(ak, albl, _) in chunk {
                    r = r.push(
                        plan_fmt_btn(
                            tokens,
                            text(albl).size(tokens.fs(11.0)),
                            self.action_kind == ak,
                            KeybindsMsg::SelectActionKind(ak),
                        )
                        .width(Length::Fill),
                    );
                }
                act_grid = act_grid.push(r);
            }

            let param_ph = act_presets
                .iter()
                .find(|(ak, _, _)| *ak == self.action_kind)
                .map(|(_, _, ph)| *ph)
                .unwrap_or("");

            let mut add_col = column![
                row![
                    themed_input(
                        tokens,
                        "Mods (SUPER SHIFT)",
                        &self.add_mods,
                        KeybindsMsg::AddModsChanged,
                    )
                    .width(Length::Fill),
                    themed_input(
                        tokens,
                        "Key (K, Return)",
                        &self.add_key,
                        KeybindsMsg::AddKeyChanged,
                    )
                    .width(Length::Fixed(108.0)),
                    plan_fmt_btn(
                        tokens,
                        text(if self.recording {
                            "Press..."
                        } else {
                            "󰌌 Rec"
                        })
                        .size(tokens.fs(11.0)),
                        self.recording,
                        KeybindsMsg::ToggleRecordKey,
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
                act_grid,
            ]
            .spacing(6);

            if !param_ph.is_empty() {
                add_col = add_col.push(
                    themed_input(
                        tokens,
                        param_ph,
                        &self.add_param,
                        KeybindsMsg::AddParamChanged,
                    )
                    .on_submit(KeybindsMsg::SaveNewKeybind),
                );
            }

            add_col = add_col.push(
                primary_btn(
                    tokens,
                    "Save & Reload Hyprland",
                    KeybindsMsg::SaveNewKeybind,
                )
                .width(Length::Fill),
            );

            if let Some(ref st) = self.add_status {
                add_col = add_col.push(text(st).size(tokens.fs(11.0)).color(tokens.accent2(0.95)));
            }
            col = col.push(sys_card(tokens, add_col));
        }

        let q = self.search_query.trim().to_lowercase();
        let filtered: Vec<&KeybindEntry> = self
            .entries
            .iter()
            .filter(|b| {
                if q.is_empty() {
                    return true;
                }
                b.keys.to_lowercase().contains(&q)
                    || b.desc.to_lowercase().contains(&q)
                    || b.group.to_lowercase().contains(&q)
                    || b.raw.to_lowercase().contains(&q)
            })
            .collect();

        if filtered.is_empty() {
            col = col.push(sys_card(
                tokens,
                subnote(
                    tokens,
                    if self.entries.is_empty() {
                        "No keybinds found — click '+ Add' above to create one."
                    } else {
                        "No matching keybinds."
                    },
                ),
            ));
            return col.width(Length::Fill).into();
        }

        let group_order = [
            "APPS & LAUNCHERS",
            "CAPTURE & SCREENSHOTS",
            "WINDOW MANAGEMENT",
            "WORKSPACES & SCRATCHPADS",
            "MEDIA & HARDWARE",
            "OTHER",
        ];

        for group_name in group_order {
            let items: Vec<&&KeybindEntry> =
                filtered.iter().filter(|b| b.group == group_name).collect();
            if items.is_empty() {
                continue;
            }
            col = col.push(Space::new().height(2));
            col = col.push(section_header(tokens, group_name));

            let mut list_col = column![].spacing(6);
            for b in items {
                let mut r = row![
                    kbd_pill(tokens, &b.keys),
                    text(&b.desc)
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                ]
                .spacing(8)
                .align_y(Alignment::Center);

                if b.editable {
                    if self.armed_delete == Some(b.line_idx) {
                        r = r.push(destructive_btn(
                            tokens,
                            "Sure?",
                            KeybindsMsg::ConfirmDelete(b.line_idx),
                        ));
                    } else {
                        r = r.push(line_del_btn(
                            tokens,
                            "×",
                            KeybindsMsg::ArmDelete(b.line_idx),
                        ));
                    }
                }
                list_col = list_col.push(r);
            }
            col = col.push(sys_card(tokens, list_col));
        }

        col.width(Length::Fill).into()
    }

    fn view_dashboard_tab<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, KeybindsMsg> {
        let cfg = config::get();
        let mut col = column![].spacing(8);

        if let Some(ref st) = self.dash_status {
            col = col.push(sys_card(
                tokens,
                text(st).size(tokens.fs(11.0)).color(tokens.accent2(0.95)),
            ));
        }

        let cur_jump = if !cfg.bindings.tab_jump_enabled {
            "off"
        } else if cfg.bindings.tab_jump_mod.eq_ignore_ascii_case("alt") {
            "alt"
        } else {
            "ctrl"
        };

        col = col.push(sys_card(
            tokens,
            column![
                row![
                    text("Esc closes drawer")
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text(if cfg.bindings.esc_to_close { "ON" } else { "OFF" }).size(tokens.fs(11.0)),
                        cfg.bindings.esc_to_close,
                        KeybindsMsg::ToggleEscToClose,
                    ),
                ]
                .align_y(Alignment::Center),
                subnote(tokens, "Quick Tab Jump (while open)"),
                row![
                    plan_fmt_btn(
                        tokens,
                        text("Off").size(tokens.fs(11.0)),
                        cur_jump == "off",
                        KeybindsMsg::SetTabJumpMode("off".to_string()),
                    )
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("Ctrl + 1..9").size(tokens.fs(11.0)),
                        cur_jump == "ctrl",
                        KeybindsMsg::SetTabJumpMode("ctrl".to_string()),
                    )
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("Alt + 1..9").size(tokens.fs(11.0)),
                        cur_jump == "alt",
                        KeybindsMsg::SetTabJumpMode("alt".to_string()),
                    )
                    .width(Length::Fill),
                ]
                .spacing(6),
            ]
            .spacing(8),
        ));

        col = col.push(section_header(tokens, "DIRECT HYPRLAND --TAB BINDS"));

        let target_path = config::resolve_keybinds_file();
        let target_is_lua = is_lua_keybinds_file(&target_path);
        let exe_bin = std::env::current_exe()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "lily-iced-spike".to_string());

        let mut cli_col = column![subnote(
            tokens,
            format!(
                "Target: {} ({})",
                cfg.paths.keybinds_file,
                if target_is_lua { "Hyprlua" } else { "Classic" }
            ),
        )]
        .spacing(6);

        let mut cli_rows: Vec<(String, String)> = crate::modules_gen::all_modules()
            .into_iter()
            .filter(|m| m.kind == ModuleKind::Tab)
            .map(|m| (m.title.to_string(), format!("--tab {}", m.id)))
            .collect();
        cli_rows.push(("Window Switcher".to_string(), "--switcher".to_string()));
        cli_rows.push(("Switcher Prev".to_string(), "--switcher-prev".to_string()));

        for (title, flag) in cli_rows {
            let combo_val = self
                .dash_combos
                .get(&flag)
                .map(|s| s.as_str())
                .unwrap_or("SUPER+SHIFT+X");
            let full_cmd = format!("{} {}", exe_bin, flag);
            let flag_edit = flag.clone();
            let combo_bind = combo_val.to_string();
            cli_col = cli_col.push(
                row![
                    text(title)
                        .size(tokens.fs(11.0))
                        .color(tokens.fg_main())
                        .width(Length::Fixed(92.0)),
                    themed_input(tokens, "SUPER+V", combo_val, move |v| {
                        KeybindsMsg::CliComboChanged(flag_edit.clone(), v)
                    })
                    .width(Length::Fill),
                    fav_item_btn(
                        tokens,
                        text("Copy").size(tokens.fs(11.0)),
                        false,
                        KeybindsMsg::CopyCliCmd(full_cmd.clone()),
                    ),
                    fav_item_btn(
                        tokens,
                        text("+ Bind").size(tokens.fs(11.0)),
                        true,
                        KeybindsMsg::BindCliCmd {
                            combo: combo_bind,
                            cmd: full_cmd,
                        },
                    ),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            );
        }

        col = col.push(sys_card(tokens, cli_col));
        col.width(Length::Fill).into()
    }

    fn view_vim_tab<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, KeybindsMsg> {
        let vim_cfg = config::get().bindings.vim;

        let pair_specs: [(usize, &str, usize, &str); 7] = [
            (0, "Down", 1, "Up"),
            (2, "Left", 3, "Right"),
            (4, "Pane ◀", 5, "Pane ▶"),
            (6, "Next Tab", 7, "Prev Tab"),
            (8, "Top", 9, "Bottom"),
            (10, "Search", 11, "Insert"),
            (12, "Menu (RClick)", 13, "Close"),
        ];

        let mut vim_col = column![
            subnote(
                tokens,
                "Modal keyboard navigation across all tabs & custom modules. In Search/Entry boxes (INS mode), press Esc or Ctrl+[ to enter NRM mode, or ? in NRM mode for a live cheat-sheet.",
            ),
            row![
                text("Vim Navigation Mode")
                    .size(tokens.fs(12.0))
                    .color(tokens.fg_main())
                    .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text(if vim_cfg.enabled { "ENABLED" } else { "DISABLED" }).size(tokens.fs(11.0)),
                    vim_cfg.enabled,
                    KeybindsMsg::ToggleVimEnabled,
                ),
            ]
            .align_y(Alignment::Center),
            row![
                text("Start tabs in Normal mode (don't auto-focus search)")
                    .size(tokens.fs(11.0))
                    .color(tokens.fg_main())
                    .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text(if vim_cfg.start_in_normal { "ON" } else { "OFF" }).size(tokens.fs(11.0)),
                    vim_cfg.start_in_normal,
                    KeybindsMsg::ToggleVimStartNormal,
                ),
            ]
            .align_y(Alignment::Center),
            row![
                text("Show NRM / INS badge in top bar")
                    .size(tokens.fs(11.0))
                    .color(tokens.fg_main())
                    .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text(if vim_cfg.show_mode_badge { "ON" } else { "OFF" }).size(tokens.fs(11.0)),
                    vim_cfg.show_mode_badge,
                    KeybindsMsg::ToggleVimShowBadge,
                ),
            ]
            .align_y(Alignment::Center),
            subnote(tokens, "Normal Mode Keybinds (1- or 2-key chords, case-sensitive)"),
        ]
        .spacing(7);

        for (i1, l1, i2, l2) in pair_specs {
            vim_col = vim_col.push(
                row![
                    row![
                        subnote(tokens, l1),
                        Space::new().width(Length::Fill),
                        themed_input(tokens, "", &self.vim_fields[i1], move |v| {
                            KeybindsMsg::VimFieldChanged(i1, v)
                        })
                        .width(Length::Fixed(52.0)),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center)
                    .width(Length::Fill),
                    row![
                        subnote(tokens, l2),
                        Space::new().width(Length::Fill),
                        themed_input(tokens, "", &self.vim_fields[i2], move |v| {
                            KeybindsMsg::VimFieldChanged(i2, v)
                        })
                        .width(Length::Fixed(52.0)),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center)
                    .width(Length::Fill),
                ]
                .spacing(8),
            );
        }

        vim_col = vim_col.push(subnote(
            tokens,
            "Built-in: ? = Help Popover · Enter/Space = Click · Ctrl+d/u = Half-page · Esc/Ctrl+[ = Exit INS",
        ));

        vim_col = vim_col.push(
            row![
                primary_btn(tokens, "Save Vim Binds", KeybindsMsg::SaveVimBinds)
                    .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text("Reset Defaults").size(tokens.fs(11.0)),
                    false,
                    KeybindsMsg::ResetVimDefaults,
                ),
            ]
            .spacing(6),
        );

        if let Some(ref st) = self.vim_status {
            vim_col = vim_col.push(text(st).size(tokens.fs(11.0)).color(tokens.accent2(0.95)));
        }

        sys_card(tokens, vim_col).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hyprlua_and_classic_keybinds() {
        let lua_src = r#"
local mainMod = "SUPER"
hl.bind(mainMod .. " + Return", hl.dsp.exec_cmd("kitty"))
hl.bind(mainMod .. " + Q", hl.dsp.window.close())
for i = 1, 10 do
    hl.bind(mainMod .. " + " .. tostring(i % 10), hl.dsp.focus({ workspace = i }))
end
"#;
        let lua_entries = parse_keybinds_content(lua_src);
        assert_eq!(lua_entries.len(), 3);
        assert_eq!(lua_entries[0].keys, "SUPER + Return");
        assert_eq!(lua_entries[0].desc, "Open terminal (kitty)");
        assert!(lua_entries[0].editable);
        assert_eq!(lua_entries[1].desc, "Close active window");
        assert!(!lua_entries[2].editable);

        let conf_src = r#"
$mainMod = SUPER
bind = $mainMod, V, exec, cliphist list
bind = $mainMod SHIFT, F, fullscreen
"#;
        let conf_entries = parse_keybinds_content(conf_src);
        assert_eq!(conf_entries.len(), 2);
        assert_eq!(conf_entries[0].keys, "SUPER + V");
        assert_eq!(conf_entries[0].desc, "Run: cliphist list");
        assert_eq!(conf_entries[1].keys, "SUPER + SHIFT + F");
        assert_eq!(conf_entries[1].desc, "Toggle fullscreen");
    }

    #[test]
    fn formats_hyprlua_and_classic_lines_and_prettifies_keys() {
        assert_eq!(
            format_hypr_keybind_line(true, "SUPER SHIFT", "K", "exec", "kitty").unwrap(),
            r#"hl.bind("SUPER + SHIFT + K", hl.dsp.exec_cmd("kitty"))"#
        );
        assert_eq!(
            format_hypr_keybind_line(false, "SUPER SHIFT", "K", "exec", "kitty").unwrap(),
            "bind = SUPER SHIFT, K, exec, kitty"
        );
        assert_eq!(
            format_hypr_keybind_line(true, "SUPER", "1", "workspace", "1").unwrap(),
            r#"hl.bind("SUPER + 1", hl.dsp.focus({ workspace = 1 }))"#
        );
        assert_eq!(prettify_key_combo("SUPER + k"), "SUPER + K");
        assert_eq!(prettify_key_combo("XF86AudioMute"), "Audio Mute");
    }
}
