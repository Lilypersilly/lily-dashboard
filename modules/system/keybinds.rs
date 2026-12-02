use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box, Button, Entry, Label, Orientation};
use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use super::{clear_box, SystemMsg};

#[derive(Clone, Debug)]
pub(super) struct KeybindEntry {
    group: String,
    keys: String,
    desc: String,
    raw: String,
    line_idx: usize,
    editable: bool,
}

// ==========================================
// UI BUILDER
// ==========================================

pub(super) fn parse_quoted_str(s: &str) -> Option<String> {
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

pub(super) fn prettify_key_combo(raw: &str) -> String {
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
    // Uppercase single vim/letter keys cleanly after '+'
    if let Some((prefix, last)) = s.rsplit_once(" + ") {
        if last.len() == 1 && last.chars().all(|c| c.is_ascii_lowercase()) {
            s = format!("{} + {}", prefix, last.to_uppercase());
        }
    }
    s
}

pub(super) fn describe_bind_action(action: &str) -> (String, String) {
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
        let desc = if cmd.contains("lily-dashboard") {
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
    if a.starts_with("hl.dsp.window.float") {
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

pub(super) fn eval_lua_key_expr(
    expr: &str,
    vars: &std::collections::HashMap<String, String>,
) -> String {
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

pub(super) fn split_top_level_args(s: &str) -> Vec<String> {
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

pub(super) fn fetch_keybinds_snapshot() -> Vec<KeybindEntry> {
    let path = crate::config::resolve_keybinds_file();
    let Ok(content) = fs::read_to_string(&path) else {
        return Vec::new();
    };

    let mut vars: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut entries = Vec::new();

    for (line_idx, raw_line) in content.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("--") || line.starts_with('#') {
            continue;
        }
        // Track Hyprlua variables (`local mainMod = "SUPER"`) and classic Hyprland `$mainMod = SUPER`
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

        // 1. Hyprlua format: `hl.bind(key, action[, opts])`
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

        // 2. Classic hyprland.conf format: `bind[elmr] = MOD, KEY, dispatcher[, params]`
        if line.starts_with("bind") {
            if let Some((lhs, rhs)) = line.split_once('=') {
                let lhs = lhs.trim();
                if lhs == "bind" || lhs.starts_with("bind") && lhs.len() <= 8 {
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

pub(super) fn is_lua_keybinds_file(path: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("lua") => true,
        Some(ext) if ext.eq_ignore_ascii_case("conf") => false,
        _ => crate::config::is_hyprlua(),
    }
}

pub(super) fn format_hypr_keybind_line(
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

pub(super) fn append_keybind_to_file(
    mods: &str,
    key: &str,
    action_kind: &str,
    param: &str,
) -> Result<String, String> {
    let path = crate::config::resolve_keybinds_file();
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
    crate::config::hypr_reload_preserving_overrides();

    let fname = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "keybinds".to_string());
    Ok(format!("Saved to {} & reloaded Hyprland!", fname))
}

pub(super) fn delete_keybind_line(line_idx: usize) -> Result<(), String> {
    let path = crate::config::resolve_keybinds_file();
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
    crate::config::hypr_reload_preserving_overrides();
    Ok(())
}

pub(super) fn render_keybinds_page(
    container: &Box,
    binds: &[KeybindEntry],
    query: &str,
    refresh_cb: &Rc<dyn Fn(&str, bool)>,
) {
    clear_box(container);
    let q = query.trim().to_lowercase();

    let filtered: Vec<&KeybindEntry> = binds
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
        let empty = Label::builder()
            .label(if binds.is_empty() {
                "No keybinds found — click '+ Add' above to create one."
            } else {
                "No matching keybinds."
            })
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .build();
        container.append(&empty);
        return;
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

        let hdr = Label::builder()
            .label(group_name)
            .halign(Align::Start)
            .css_classes(vec!["fav-group-header".to_string()])
            .margin_top(4)
            .build();
        container.append(&hdr);

        let card = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .css_classes(vec!["plan-check-row".to_string()])
            .build();

        for b in items {
            let row = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .tooltip_text(&b.raw)
                .build();

            let key_pill = Label::builder()
                .label(&b.keys)
                .halign(Align::Start)
                .valign(Align::Center)
                .css_classes(vec!["kbd-pill".to_string()])
                .build();

            let desc_lbl = Label::builder()
                .label(&b.desc)
                .halign(Align::Start)
                .valign(Align::Center)
                .hexpand(true)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-body".to_string()])
                .build();

            row.append(&key_pill);
            row.append(&desc_lbl);

            if b.editable {
                let del_btn = Button::builder()
                    .label("×")
                    .valign(Align::Center)
                    .css_classes(vec!["plan-line-del-btn".to_string()])
                    .tooltip_text("Delete keybind (click twice to confirm)")
                    .build();
                let armed = Rc::new(Cell::new(false));
                let lidx = b.line_idx;
                let ref_d = refresh_cb.clone();
                del_btn.connect_clicked(move |btn| {
                    if !armed.get() {
                        armed.set(true);
                        btn.set_label("Sure?");
                        let a_r = armed.clone();
                        let b_r = btn.clone();
                        glib::timeout_add_local_once(Duration::from_secs(3), move || {
                            if a_r.get() {
                                a_r.set(false);
                                b_r.set_label("×");
                            }
                        });
                        return;
                    }
                    armed.set(false);
                    if delete_keybind_line(lidx).is_ok() {
                        ref_d("keybinds", false);
                    }
                });
                row.append(&del_btn);
            }

            card.append(&row);
        }

        container.append(&card);
    }
}

pub(super) fn render_dashboard_binds_tab(
    container: &Box,
    apply_tabs: &Rc<dyn Fn()>,
    tx: &mpsc::Sender<SystemMsg>,
) {
    clear_box(container);
    let cfg = crate::config::get();

    let bind_status = Label::builder()
        .label("")
        .halign(Align::Start)
        .wrap(true)
        .xalign(0.0)
        .css_classes(vec!["plan-subnote".to_string()])
        .visible(false)
        .build();
    container.append(&bind_status);

    let card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    // Esc to close toggle
    let esc_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .build();
    esc_row.append(
        &Label::builder()
            .label("Esc closes drawer")
            .halign(Align::Start)
            .hexpand(true)
            .css_classes(vec!["plan-body".to_string()])
            .build(),
    );
    let esc_btn = Button::builder()
        .label(if cfg.bindings.esc_to_close {
            "ON"
        } else {
            "OFF"
        })
        .css_classes(if cfg.bindings.esc_to_close {
            vec!["plan-fmt-btn".to_string(), "active".to_string()]
        } else {
            vec!["plan-fmt-btn".to_string()]
        })
        .build();
    {
        let cb = container.clone();
        let at = apply_tabs.clone();
        let tx_c = tx.clone();
        esc_btn.connect_clicked(move |_| {
            crate::config::update(|c| c.bindings.esc_to_close = !c.bindings.esc_to_close);
            render_dashboard_binds_tab(&cb, &at, &tx_c);
        });
    }
    esc_row.append(&esc_btn);
    card.append(&esc_row);

    // Number tab-jump selector (Off / Ctrl+1..9 / Alt+1..9)
    card.append(
        &Label::builder()
            .label("Quick Tab Jump (while open)")
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );
    let jump_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .homogeneous(true)
        .build();
    let jump_modes: &[(&str, &str)] = &[
        ("off", "Off"),
        ("ctrl", "Ctrl + 1..9"),
        ("alt", "Alt + 1..9"),
    ];
    let cur_jump = if !cfg.bindings.tab_jump_enabled {
        "off"
    } else if cfg.bindings.tab_jump_mod.eq_ignore_ascii_case("alt") {
        "alt"
    } else {
        "ctrl"
    };
    for &(val, lbl) in jump_modes {
        let b = Button::builder()
            .label(lbl)
            .css_classes(if cur_jump == val {
                vec!["plan-fmt-btn".to_string(), "active".to_string()]
            } else {
                vec!["plan-fmt-btn".to_string()]
            })
            .build();
        let v = val.to_string();
        let cb = container.clone();
        let at = apply_tabs.clone();
        let tx_c = tx.clone();
        b.connect_clicked(move |_| {
            crate::config::update(|c| {
                if v == "off" {
                    c.bindings.tab_jump_enabled = false;
                } else {
                    c.bindings.tab_jump_enabled = true;
                    c.bindings.tab_jump_mod = v.clone();
                }
            });
            render_dashboard_binds_tab(&cb, &at, &tx_c);
        });
        jump_row.append(&b);
    }
    card.append(&jump_row);
    container.append(&card);

    // Direct Hyprland CLI Tab Binds
    container.append(
        &Label::builder()
            .label("DIRECT HYPRLAND --TAB BINDS")
            .halign(Align::Start)
            .css_classes(vec!["fav-group-header".to_string()])
            .margin_top(4)
            .build(),
    );
    let cli_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    let target_path = crate::config::resolve_keybinds_file();
    let target_is_lua = is_lua_keybinds_file(&target_path);
    let target_display = crate::config::get().paths.keybinds_file;
    cli_card.append(
        &Label::builder()
            .label(&format!(
                "Target: {} ({})",
                target_display,
                if target_is_lua { "Hyprlua" } else { "Classic" }
            ))
            .halign(Align::Start)
            .ellipsize(gtk4::pango::EllipsizeMode::Middle)
            .tooltip_text(&target_display)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );

    let exe_bin = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "lily-dashboard".to_string());

    let append_cli_bind_row = |title: &str, flag: &str, default_combo: &str| {
        let row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(5)
            .build();
        let name_l = Label::builder()
            .label(title)
            .halign(Align::Start)
            .width_chars(11)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(vec!["plan-body".to_string()])
            .build();
        let key_e = Entry::builder()
            .text(default_combo)
            .hexpand(true)
            .tooltip_text("Key combo, e.g. SUPER+V or ALT+Tab")
            .build();
        let full_cmd = format!("{} {}", exe_bin, flag);

        let copy_b = Button::builder()
            .label("Copy")
            .css_classes(vec!["fav-item-btn".to_string()])
            .tooltip_text(&full_cmd)
            .build();
        {
            let cmd_c = full_cmd.clone();
            let st_c = bind_status.clone();
            copy_b.connect_clicked(move |_| {
                if let Ok(mut child) = Command::new("wl-copy")
                    .stdin(std::process::Stdio::piped())
                    .spawn()
                {
                    if let Some(mut stdin) = child.stdin.take() {
                        use std::io::Write;
                        let _ = stdin.write_all(cmd_c.as_bytes());
                    }
                    let _ = child.wait();
                }
                st_c.set_label(&format!("Copied: {}", cmd_c));
                st_c.set_visible(true);
            });
        }

        let bind_b = Button::builder()
            .label("+ Bind")
            .css_classes(vec!["fav-item-btn".to_string(), "pinned".to_string()])
            .tooltip_text("Append this bind to your Hyprland keybinds file & reload")
            .build();
        {
            let ke = key_e.clone();
            let cmd_c = full_cmd.clone();
            let st_c = bind_status.clone();
            let tx_b = tx.clone();
            bind_b.connect_clicked(move |_| {
                let raw = ke.text().trim().to_string();
                let parts: Vec<&str> = raw
                    .split('+')
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .collect();
                if parts.is_empty() {
                    st_c.set_label("Enter a key combo first (e.g. SUPER+V)");
                    st_c.set_visible(true);
                    return;
                }
                let key = parts.last().copied().unwrap_or("");
                let mods = if parts.len() > 1 {
                    parts[..parts.len() - 1].join(" ")
                } else {
                    String::new()
                };
                match append_keybind_to_file(&mods, key, "exec", &cmd_c) {
                    Ok(msg) => {
                        st_c.set_label(&msg);
                        st_c.set_visible(true);
                        let tx_bg = tx_b.clone();
                        std::thread::spawn(move || {
                            let _ = tx_bg.send(SystemMsg::Keybinds(fetch_keybinds_snapshot()));
                        });
                    }
                    Err(e) => {
                        st_c.set_label(&e);
                        st_c.set_visible(true);
                    }
                }
            });
        }

        row.append(&name_l);
        row.append(&key_e);
        row.append(&copy_b);
        row.append(&bind_b);
        cli_card.append(&row);
    };

    for m in crate::modules_gen::all_modules()
        .into_iter()
        .filter(|m| m.kind == crate::module_api::ModuleKind::Tab)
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
        let combo = format!("SUPER+SHIFT+{}", default_key);
        append_cli_bind_row(m.title, &flag, &combo);
    }

    append_cli_bind_row("Window Switcher", "--switcher", "ALT+Tab");
    append_cli_bind_row("Switcher Prev", "--switcher-prev", "ALT+SHIFT+Tab");
    container.append(&cli_card);
}

pub(super) fn render_vim_binds_tab(container: &Box, apply_tabs: &Rc<dyn Fn()>) {
    clear_box(container);
    let vim_cfg = crate::config::get().bindings.vim;

    let vim_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    vim_card.append(
        &Label::builder()
            .label("Modal keyboard navigation across all tabs & custom modules. In Search/Entry boxes (INS mode), press Esc or Ctrl+[ to enter NRM mode, Ctrl+j / Ctrl+k to step into results, or ? in NRM mode for a live cheat-sheet.")
            .halign(Align::Start)
            .wrap(true)
            .xalign(0.0)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );

    let vim_en_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .build();
    vim_en_row.append(
        &Label::builder()
            .label("Vim Navigation Mode")
            .halign(Align::Start)
            .hexpand(true)
            .css_classes(vec!["plan-body".to_string()])
            .build(),
    );
    let vim_en_btn = Button::builder()
        .label(if vim_cfg.enabled {
            "ENABLED"
        } else {
            "DISABLED"
        })
        .css_classes(if vim_cfg.enabled {
            vec!["primary-btn".to_string()]
        } else {
            vec!["plan-fmt-btn".to_string()]
        })
        .build();
    {
        let cb = container.clone();
        let at = apply_tabs.clone();
        vim_en_btn.connect_clicked(move |_| {
            crate::config::update(|c| c.bindings.vim.enabled = !c.bindings.vim.enabled);
            at();
            render_vim_binds_tab(&cb, &at);
        });
    }
    vim_en_row.append(&vim_en_btn);
    vim_card.append(&vim_en_row);

    let vim_norm_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .build();
    vim_norm_row.append(
        &Label::builder()
            .label("Start tabs in Normal mode (don't auto-focus search)")
            .halign(Align::Start)
            .hexpand(true)
            .wrap(true)
            .xalign(0.0)
            .css_classes(vec!["plan-body".to_string()])
            .build(),
    );
    let vim_norm_btn = Button::builder()
        .label(if vim_cfg.start_in_normal { "ON" } else { "OFF" })
        .css_classes(if vim_cfg.start_in_normal {
            vec!["plan-fmt-btn".to_string(), "active".to_string()]
        } else {
            vec!["plan-fmt-btn".to_string()]
        })
        .build();
    {
        let cb = container.clone();
        let at = apply_tabs.clone();
        vim_norm_btn.connect_clicked(move |_| {
            crate::config::update(|c| {
                c.bindings.vim.start_in_normal = !c.bindings.vim.start_in_normal;
            });
            render_vim_binds_tab(&cb, &at);
        });
    }
    vim_norm_row.append(&vim_norm_btn);
    vim_card.append(&vim_norm_row);

    let vim_badge_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .build();
    vim_badge_row.append(
        &Label::builder()
            .label("Show NRM / INS badge in top bar")
            .halign(Align::Start)
            .hexpand(true)
            .css_classes(vec!["plan-body".to_string()])
            .build(),
    );
    let vim_badge_btn = Button::builder()
        .label(if vim_cfg.show_mode_badge { "ON" } else { "OFF" })
        .css_classes(if vim_cfg.show_mode_badge {
            vec!["plan-fmt-btn".to_string(), "active".to_string()]
        } else {
            vec!["plan-fmt-btn".to_string()]
        })
        .build();
    {
        let cb = container.clone();
        let at = apply_tabs.clone();
        vim_badge_btn.connect_clicked(move |_| {
            crate::config::update(|c| {
                c.bindings.vim.show_mode_badge = !c.bindings.vim.show_mode_badge;
            });
            at();
            render_vim_binds_tab(&cb, &at);
        });
    }
    vim_badge_row.append(&vim_badge_btn);
    vim_card.append(&vim_badge_row);

    vim_card.append(
        &Label::builder()
            .label("Normal Mode Keybinds (1- or 2-key chords, case-sensitive)")
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .margin_top(4)
            .build(),
    );

    let make_vim_pair = |l1: &str, v1: &str, l2: &str, v2: &str| -> (Box, Entry, Entry) {
        let row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .homogeneous(true)
            .build();
        let cell1 = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .build();
        cell1.append(
            &Label::builder()
                .label(l1)
                .halign(Align::Start)
                .hexpand(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
        let e1 = Entry::builder()
            .text(v1)
            .width_chars(4)
            .max_width_chars(5)
            .build();
        cell1.append(&e1);

        let cell2 = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .build();
        cell2.append(
            &Label::builder()
                .label(l2)
                .halign(Align::Start)
                .hexpand(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
        let e2 = Entry::builder()
            .text(v2)
            .width_chars(4)
            .max_width_chars(5)
            .build();
        cell2.append(&e2);

        row.append(&cell1);
        row.append(&cell2);
        (row, e1, e2)
    };

    let (vr1, ve_down, ve_up) = make_vim_pair("Down", &vim_cfg.down, "Up", &vim_cfg.up);
    let (vr2, ve_left, ve_right) = make_vim_pair("Left", &vim_cfg.left, "Right", &vim_cfg.right);
    let (vr3, ve_pleft, ve_pright) =
        make_vim_pair("Pane ◀", &vim_cfg.pane_left, "Pane ▶", &vim_cfg.pane_right);
    let (vr4, ve_ntab, ve_ptab) =
        make_vim_pair("Next Tab", &vim_cfg.next_tab, "Prev Tab", &vim_cfg.prev_tab);
    let (vr5, ve_top, ve_bot) = make_vim_pair("Top", &vim_cfg.top, "Bottom", &vim_cfg.bottom);
    let (vr6, ve_srch, ve_ins) =
        make_vim_pair("Search", &vim_cfg.search, "Insert", &vim_cfg.insert);
    let (vr7, ve_menu, ve_close) = make_vim_pair(
        "Menu (RClick)",
        &vim_cfg.context_menu,
        "Close",
        &vim_cfg.close,
    );

    vim_card.append(&vr1);
    vim_card.append(&vr2);
    vim_card.append(&vr3);
    vim_card.append(&vr4);
    vim_card.append(&vr5);
    vim_card.append(&vr6);
    vim_card.append(&vr7);

    vim_card.append(
        &Label::builder()
            .label("Built-in: ? = Help Popover · Enter/Space = Click · Ctrl+d/u = Half-page · Esc/Ctrl+[ = Exit INS")
            .halign(Align::Start)
            .wrap(true)
            .xalign(0.0)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );

    let vim_btn_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let save_vim_btn = Button::builder()
        .label("Save Vim Binds")
        .css_classes(vec!["primary-btn".to_string()])
        .hexpand(true)
        .build();
    let reset_vim_btn = Button::builder()
        .label("Reset Defaults")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .build();

    {
        let (ed, eu, el, er) = (
            ve_down.clone(),
            ve_up.clone(),
            ve_left.clone(),
            ve_right.clone(),
        );
        let (epl, epr, ent, ept) = (
            ve_pleft.clone(),
            ve_pright.clone(),
            ve_ntab.clone(),
            ve_ptab.clone(),
        );
        let (etop, ebot, esrch, eins, emenu, ecls) = (
            ve_top.clone(),
            ve_bot.clone(),
            ve_srch.clone(),
            ve_ins.clone(),
            ve_menu.clone(),
            ve_close.clone(),
        );
        save_vim_btn.connect_clicked(move |b| {
            let def = crate::config::VimBindsConfig::default();
            let non_empty = |e: &Entry, fb: &str| -> String {
                let s = e.text().trim().to_string();
                if s.is_empty() {
                    fb.to_string()
                } else {
                    s
                }
            };
            crate::config::update(|c| {
                let v = &mut c.bindings.vim;
                v.down = non_empty(&ed, &def.down);
                v.up = non_empty(&eu, &def.up);
                v.left = non_empty(&el, &def.left);
                v.right = non_empty(&er, &def.right);
                v.pane_left = non_empty(&epl, &def.pane_left);
                v.pane_right = non_empty(&epr, &def.pane_right);
                v.next_tab = non_empty(&ent, &def.next_tab);
                v.prev_tab = non_empty(&ept, &def.prev_tab);
                v.top = non_empty(&etop, &def.top);
                v.bottom = non_empty(&ebot, &def.bottom);
                v.search = non_empty(&esrch, &def.search);
                v.insert = non_empty(&eins, &def.insert);
                v.context_menu = non_empty(&emenu, &def.context_menu);
                v.close = non_empty(&ecls, &def.close);
            });
            b.set_label("Saved!");
            let br = b.clone();
            glib::timeout_add_local_once(Duration::from_millis(1200), move || {
                br.set_label("Save Vim Binds");
            });
        });
    }
    {
        let cb = container.clone();
        let at = apply_tabs.clone();
        reset_vim_btn.connect_clicked(move |_| {
            crate::config::update(|c| {
                let keep_enabled = c.bindings.vim.enabled;
                c.bindings.vim = crate::config::VimBindsConfig {
                    enabled: keep_enabled,
                    ..crate::config::VimBindsConfig::default()
                };
            });
            at();
            render_vim_binds_tab(&cb, &at);
        });
    }
    vim_btn_row.append(&save_vim_btn);
    vim_btn_row.append(&reset_vim_btn);
    vim_card.append(&vim_btn_row);
    container.append(&vim_card);
}
