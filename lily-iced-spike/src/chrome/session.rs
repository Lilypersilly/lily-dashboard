#![allow(dead_code)]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iced::widget::{row, text};
use iced::{Alignment, Element, Length, Subscription, Task};
use serde::{Deserialize, Serialize};

use crate::chrome::spawn_blocking_task;
use crate::core::config;
use crate::core::sounds::{self, SoundEvent};
use crate::style::widgets::session_btn;
use crate::style::StyleTokens;

pub type LayoutSignature = Vec<(i32, bool, bool, [i32; 2], [i32; 2], String, String)>;

#[derive(Serialize, Deserialize, Default)]
struct SessionPrefs {
    #[serde(default)]
    auto_save: bool,
}

#[derive(Deserialize)]
struct HyprWorkspace {
    id: i32,
}

#[derive(Deserialize)]
struct HyprClient {
    mapped: bool,
    at: [i32; 2],
    size: [i32; 2],
    workspace: HyprWorkspace,
    floating: bool,
    #[serde(default)]
    fullscreen: i32,
    class: String,
    #[serde(default)]
    title: String,
    pid: i32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SavedWindow {
    pub workspace_id: i32,
    pub floating: bool,
    pub fullscreen: bool,
    pub at: [i32; 2],
    pub size: [i32; 2],
    pub class: String,
    #[serde(default)]
    pub title: String,
    pub command: String,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
pub struct SessionData {
    pub windows: Vec<SavedWindow>,
}

#[derive(Clone, Debug)]
pub enum SessionMsg {
    SaveNow,
    Saved(usize, u64),
    LoadPrevious,
    Loaded(usize, u64),
    ToggleAutoSave,
    AutoSaveTick,
    AutoSaved(Option<String>),
    ClearFeedback(u64),
}

pub struct SessionState {
    pub auto_save: bool,
    pub load_feedback: Option<String>,
    pub save_feedback: Option<String>,
    feedback_gen: u64,
    last_signature: Arc<Mutex<Option<LayoutSignature>>>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionState {
    pub fn new() -> Self {
        let prefs = load_prefs();
        if prefs.auto_save {
            rotate_session_on_startup();
        }
        Self {
            auto_save: prefs.auto_save,
            load_feedback: None,
            save_feedback: None,
            feedback_gen: 0,
            last_signature: Arc::new(Mutex::new(None)),
        }
    }

    pub fn subscription(&self) -> Subscription<SessionMsg> {
        if !self.auto_save {
            return Subscription::none();
        }
        iced::time::every(Duration::from_secs(30)).map(|_| SessionMsg::AutoSaveTick)
    }

    pub fn update(&mut self, msg: SessionMsg) -> (Task<SessionMsg>, Option<String>) {
        match msg {
            SessionMsg::SaveNow => {
                sounds::play(SoundEvent::ButtonClick);
                self.feedback_gen = self.feedback_gen.wrapping_add(1);
                let my_gen = self.feedback_gen;
                let sig_arc = Arc::clone(&self.last_signature);
                let task = spawn_blocking_task(move || {
                    let (count, sig) = save_session_now();
                    if let Some(s) = sig {
                        if let Ok(mut g) = sig_arc.lock() {
                            *g = Some(s);
                        }
                    }
                    SessionMsg::Saved(count, my_gen)
                });
                (task, None)
            }
            SessionMsg::Saved(count, gen_id) => {
                self.save_feedback = Some(if count > 0 {
                    format!("{}✓", count)
                } else {
                    "–".to_string()
                });
                let note = if count > 0 {
                    format!("Saved {} windows", count)
                } else {
                    "No windows to save".to_string()
                };
                (clear_feedback_after(gen_id), Some(note))
            }
            SessionMsg::LoadPrevious => {
                sounds::play(SoundEvent::ButtonClick);
                self.feedback_gen = self.feedback_gen.wrapping_add(1);
                let my_gen = self.feedback_gen;
                let task = spawn_blocking_task(move || {
                    let count = restore_previous_session();
                    SessionMsg::Loaded(count, my_gen)
                });
                (task, None)
            }
            SessionMsg::Loaded(count, gen_id) => {
                self.load_feedback = Some(if count > 0 {
                    format!("{}✓", count)
                } else {
                    "–".to_string()
                });
                let note = if count > 0 {
                    format!("Restored {} windows", count)
                } else {
                    "Session up to date".to_string()
                };
                (clear_feedback_after(gen_id), Some(note))
            }
            SessionMsg::ToggleAutoSave => {
                self.auto_save = !self.auto_save;
                let enabled = self.auto_save;
                sounds::play(SoundEvent::ButtonClick);
                let sig_arc = Arc::clone(&self.last_signature);
                let task = spawn_blocking_task(move || {
                    save_prefs(enabled);
                    if enabled {
                        if let Some(session) = capture_hyprland_clients() {
                            if !session.windows.is_empty() {
                                if let Ok(mut g) = sig_arc.lock() {
                                    *g = Some(layout_signature(&session));
                                }
                            }
                        }
                    }
                    SessionMsg::AutoSaved(None)
                });
                let note = if enabled {
                    "Session auto-save: ON (30s)".to_string()
                } else {
                    "Session auto-save: OFF".to_string()
                };
                (task, Some(note))
            }
            SessionMsg::AutoSaveTick => {
                if !self.auto_save {
                    return (Task::none(), None);
                }
                let sig_arc = Arc::clone(&self.last_signature);
                let task = spawn_blocking_task(move || {
                    let note = auto_save_if_changed(&sig_arc);
                    SessionMsg::AutoSaved(note)
                });
                (task, None)
            }
            SessionMsg::AutoSaved(note) => (Task::none(), note),
            SessionMsg::ClearFeedback(gen_id) => {
                if gen_id == self.feedback_gen {
                    self.load_feedback = None;
                    self.save_feedback = None;
                }
                (Task::none(), None)
            }
        }
    }

    pub fn view_controls<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, SessionMsg> {
        let load_lbl = self.load_feedback.as_deref().unwrap_or("󰦛");
        let save_lbl = self.save_feedback.as_deref().unwrap_or("󰆓");
        let auto_lbl = "󰁪";

        row![
            session_btn(
                tokens,
                text(load_lbl.to_string())
                    .font(tokens.mono_font_bold())
                    .size(tokens.fs(14.0)),
                false,
                SessionMsg::LoadPrevious,
            )
            .width(Length::Fill),
            session_btn(
                tokens,
                text(save_lbl.to_string())
                    .font(tokens.mono_font_bold())
                    .size(tokens.fs(14.0)),
                false,
                SessionMsg::SaveNow,
            )
            .width(Length::Fill),
            session_btn(
                tokens,
                text(auto_lbl)
                    .font(tokens.mono_font_bold())
                    .size(tokens.fs(14.0)),
                self.auto_save,
                SessionMsg::ToggleAutoSave,
            )
            .width(Length::Fill),
        ]
        .spacing(4)
        .align_y(Alignment::Center)
        .into()
    }
}

fn clear_feedback_after(gen_id: u64) -> Task<SessionMsg> {
    spawn_blocking_task(move || {
        std::thread::sleep(Duration::from_millis(1400));
        SessionMsg::ClearFeedback(gen_id)
    })
}

// ==========================================
// DISK & ATOMIC WRITE HELPERS
// ==========================================

fn config_dir() -> PathBuf {
    let mut path = crate::core::xdg_config_dir();
    path.push("lily-dashboard");
    let _ = fs::create_dir_all(&path);
    path
}

fn current_session_path() -> PathBuf {
    config_dir().join("current_session.json")
}

fn previous_session_path() -> PathBuf {
    config_dir().join("previous_session.json")
}

fn prefs_path() -> PathBuf {
    config_dir().join("session_prefs.json")
}

pub fn atomic_write_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "session".to_string());
    let tmp_name = format!(".{}.tmp.{}", file_name, std::process::id());
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, data)?;
    fs::rename(&tmp_path, path)?;
    Ok(())
}

fn load_prefs() -> SessionPrefs {
    if let Ok(data) = fs::read_to_string(prefs_path()) {
        if let Ok(p) = serde_json::from_str::<SessionPrefs>(&data) {
            return p;
        }
    }
    SessionPrefs::default()
}

fn save_prefs(auto_save: bool) {
    let prefs = SessionPrefs { auto_save };
    if let Ok(json) = serde_json::to_string_pretty(&prefs) {
        let _ = atomic_write_file(&prefs_path(), json.as_bytes());
    }
}

fn rotate_session_on_startup() {
    let curr = current_session_path();
    let prev = previous_session_path();
    let should_rotate = if let Ok(meta) = fs::metadata(&curr) {
        if let Ok(modified) = meta.modified() {
            modified.elapsed().unwrap_or(Duration::from_secs(0)) > Duration::from_secs(30)
        } else {
            true
        }
    } else {
        false
    };

    if should_rotate {
        if let Ok(data) = fs::read_to_string(&curr) {
            if let Ok(parsed) = serde_json::from_str::<SessionData>(&data) {
                if !parsed.windows.is_empty() {
                    let _ = atomic_write_file(&prev, data.as_bytes());
                }
            }
        }
    }
}

// ==========================================
// SIGNATURE DIFF (IGNORES WINDOW TITLES)
// ==========================================

pub fn layout_signature(session: &SessionData) -> LayoutSignature {
    let mut sig: LayoutSignature = session
        .windows
        .iter()
        .map(|w| {
            (
                w.workspace_id,
                w.floating,
                w.fullscreen,
                w.at,
                w.size,
                w.class.clone(),
                w.command.clone(),
            )
        })
        .collect();
    sig.sort();
    sig
}

pub fn session_layout_changed(prev_sig: Option<&LayoutSignature>, next: &SessionData) -> bool {
    let next_sig = layout_signature(next);
    prev_sig != Some(&next_sig)
}

fn auto_save_if_changed(last_sig: &Mutex<Option<LayoutSignature>>) -> Option<String> {
    let session = capture_hyprland_clients()?;
    if session.windows.is_empty() {
        return None;
    }
    let sig = layout_signature(&session);
    {
        let guard = last_sig.lock().ok()?;
        if guard.as_ref() == Some(&sig) {
            return None;
        }
    }
    let json = serde_json::to_string_pretty(&session).ok()?;
    if atomic_write_file(&current_session_path(), json.as_bytes()).is_ok() {
        if let Ok(mut guard) = last_sig.lock() {
            *guard = Some(sig);
        }
        return Some(format!("Auto-saved {} windows", session.windows.len()));
    }
    None
}

pub fn save_session_now() -> (usize, Option<LayoutSignature>) {
    let Some(session) = capture_hyprland_clients() else {
        return (0, None);
    };
    if session.windows.is_empty() {
        return (0, None);
    }
    let count = session.windows.len();
    let sig = layout_signature(&session);
    if let Ok(json) = serde_json::to_string_pretty(&session) {
        let _ = atomic_write_file(&current_session_path(), json.as_bytes());
        let _ = atomic_write_file(&previous_session_path(), json.as_bytes());
    }
    (count, Some(sig))
}

// ==========================================
// HYPRLAND SNAPSHOT & RESTORE
// ==========================================

pub fn capture_hyprland_clients() -> Option<SessionData> {
    let output = Command::new("hyprctl")
        .args(["clients", "-j"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let clients: Vec<HyprClient> = serde_json::from_slice(&output.stdout).ok()?;
    let mut windows = Vec::new();

    for c in clients {
        if !c.mapped
            || c.workspace.id <= 0
            || c.class.is_empty()
            || c.class == "com.lily.dashboard"
            || c.class == "lily-iced-dashboard"
        {
            continue;
        }
        let command = resolve_launch_command(c.pid, &c.class);
        if command.is_empty() {
            continue;
        }
        windows.push(SavedWindow {
            workspace_id: c.workspace.id,
            floating: c.floating,
            fullscreen: c.fullscreen > 0,
            at: c.at,
            size: c.size,
            class: c.class,
            title: c.title,
            command,
        });
    }

    Some(SessionData { windows })
}

fn read_proc_cmdline(pid: i32) -> Vec<String> {
    if pid <= 0 {
        return Vec::new();
    }
    let path = format!("/proc/{}/cmdline", pid);
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).to_string())
        .collect()
}

fn get_child_pids(pid: i32) -> Vec<i32> {
    let path = format!("/proc/{}/task/{}/children", pid, pid);
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    content
        .split_whitespace()
        .filter_map(|s| s.parse::<i32>().ok())
        .collect()
}

fn is_shell_binary(bin_name: &str) -> bool {
    matches!(
        bin_name,
        "bash" | "zsh" | "fish" | "sh" | "dash" | "nu" | "-bash" | "-zsh" | "-fish"
    )
}

pub fn is_safe_tui_app(cmd_line: &str) -> bool {
    let first_word = cmd_line.split_whitespace().next().unwrap_or("");
    let bin_name = Path::new(first_word)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(first_word);

    matches!(
        bin_name,
        "btop"
            | "htop"
            | "nvtop"
            | "top"
            | "cava"
            | "lava"
            | "lavat"
            | "pipes.sh"
            | "cbonsai"
            | "tty-clock"
            | "peaclock"
            | "asciiquarium"
            | "cmatrix"
            | "yazi"
            | "ranger"
            | "lf"
            | "nnn"
            | "nvim"
            | "vim"
            | "helix"
            | "hx"
            | "micro"
            | "nano"
            | "lazygit"
            | "tmux"
            | "zellij"
            | "pulsemixer"
            | "alsamixer"
            | "wiremix"
            | "bluetuith"
            | "impala"
            | "ncmpcpp"
            | "cmus"
            | "spotify_player"
    )
}

fn find_foreground_terminal_command(term_pid: i32) -> Option<String> {
    let term_args = read_proc_cmdline(term_pid);
    if term_args.len() > 1 {
        for (i, arg) in term_args.iter().enumerate().skip(1) {
            if (arg == "-e" || arg == "--") && i + 1 < term_args.len() {
                let sub_cmd = term_args[i + 1..].join(" ");
                if is_safe_tui_app(&sub_cmd) {
                    return Some(sub_cmd);
                }
            }
        }
    }

    for child_pid in get_child_pids(term_pid) {
        let child_args = read_proc_cmdline(child_pid);
        if let Some(first) = child_args.first() {
            let bin = Path::new(first)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| first.clone());

            if is_shell_binary(&bin) {
                for grand_pid in get_child_pids(child_pid) {
                    let grand_args = read_proc_cmdline(grand_pid);
                    let sub_cmd = grand_args.join(" ");
                    if is_safe_tui_app(&sub_cmd) {
                        return Some(sub_cmd);
                    }
                }
            } else {
                let sub_cmd = child_args.join(" ");
                if is_safe_tui_app(&sub_cmd) {
                    return Some(sub_cmd);
                }
            }
        }
    }

    None
}

fn resolve_launch_command(pid: i32, class: &str) -> String {
    let class_lower = class.to_lowercase();
    let terminals = ["kitty", "alacritty", "foot", "wezterm", "ghostty"];
    for term in terminals {
        if class_lower == term || class_lower.ends_with(&format!(".{}", term)) {
            if let Some(inner_cmd) = find_foreground_terminal_command(pid) {
                return format!("{} -e {}", term, inner_cmd);
            }
            return term.to_string();
        }
    }

    let known_map = [
        ("code-oss", "code-oss"),
        ("code", "code"),
        ("vscodium", "codium"),
        ("firefox", "firefox"),
        ("librewolf", "librewolf"),
        ("zen", "zen-browser"),
        ("chromium", "chromium"),
        ("brave-browser", "brave"),
        ("discord", "discord"),
        ("vesktop", "vesktop"),
        ("spotify", "spotify"),
        ("steam", "steam"),
        ("obs", "obs"),
        ("vlc", "vlc"),
        ("mpv", "mpv"),
        ("thunar", "thunar"),
        ("nautilus", "nautilus"),
        ("dolphin", "dolphin"),
        ("obsidian", "obsidian"),
    ];
    for (cls, cmd) in known_map {
        if class_lower == cls || class_lower.ends_with(&format!(".{}", cls)) {
            return cmd.to_string();
        }
    }

    let parts = read_proc_cmdline(pid);
    if let Some(first) = parts.first() {
        let is_electron_sub = parts.iter().any(|arg| arg.starts_with("--type="));
        if !is_electron_sub {
            return first.clone();
        }
    }
    class_lower
}

pub fn restore_rules_for(win: &SavedWindow) -> Vec<String> {
    let mut rules = vec![format!("workspace {} silent", win.workspace_id)];
    if win.floating {
        rules.push("float".to_string());
        rules.push(format!("move {} {}", win.at[0], win.at[1]));
        rules.push(format!("size {} {}", win.size[0], win.size[1]));
    }
    if win.fullscreen {
        rules.push("fullscreen".to_string());
    }
    rules
}

pub fn restore_previous_session() -> usize {
    let prev = previous_session_path();
    let curr = current_session_path();
    let mut session_opt: Option<SessionData> = None;

    for path in [&prev, &curr] {
        if path.exists() {
            if let Ok(data) = fs::read_to_string(path) {
                if let Ok(parsed) = serde_json::from_str::<SessionData>(&data) {
                    if !parsed.windows.is_empty() {
                        session_opt = Some(parsed);
                        break;
                    }
                }
            }
        }
    }

    let Some(session) = session_opt else {
        return 0;
    };

    let currently_open = capture_hyprland_clients()
        .map(|s| s.windows)
        .unwrap_or_default();

    let mut matched_open_indices: HashSet<usize> = HashSet::new();
    let mut seen_single_instance: HashSet<(i32, String)> = HashSet::new();
    let mut restored_count = 0;

    for win in session.windows {
        let already_open_idx = currently_open.iter().enumerate().find_map(|(idx, open_w)| {
            if matched_open_indices.contains(&idx) {
                return None;
            }
            let same_ws = open_w.workspace_id == win.workspace_id;
            let same_cmd = open_w.command == win.command;
            let same_class_and_title = open_w.class.eq_ignore_ascii_case(&win.class)
                && !win.title.is_empty()
                && open_w.title == win.title;
            if same_ws && (same_cmd || same_class_and_title) {
                Some(idx)
            } else {
                None
            }
        });

        if let Some(idx) = already_open_idx {
            matched_open_indices.insert(idx);
            continue;
        }

        let is_single_instance = matches!(
            win.command.as_str(),
            "firefox"
                | "zen-browser"
                | "brave"
                | "chromium"
                | "discord"
                | "vesktop"
                | "spotify"
                | "steam"
        );
        if is_single_instance && !seen_single_instance.insert((win.workspace_id, win.command.clone()))
        {
            continue;
        }

        let rules = restore_rules_for(&win);
        config::hypr_exec_with_rules(&rules.join("; "), &win.command);
        restored_count += 1;
    }

    restored_count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_window(title: &str) -> SavedWindow {
        SavedWindow {
            workspace_id: 2,
            floating: false,
            fullscreen: false,
            at: [10, 20],
            size: [1200, 900],
            class: "firefox".to_string(),
            title: title.to_string(),
            command: "firefox".to_string(),
        }
    }

    #[test]
    fn signature_diff_ignores_title_only_changes_and_order() {
        let s1 = SessionData {
            windows: vec![
                sample_window("Tab A — Firefox"),
                SavedWindow {
                    workspace_id: 1,
                    floating: true,
                    fullscreen: false,
                    at: [100, 100],
                    size: [600, 400],
                    class: "kitty".to_string(),
                    title: "zsh".to_string(),
                    command: "kitty".to_string(),
                },
            ],
        };
        let s2 = SessionData {
            windows: vec![
                SavedWindow {
                    workspace_id: 1,
                    floating: true,
                    fullscreen: false,
                    at: [100, 100],
                    size: [600, 400],
                    class: "kitty".to_string(),
                    title: "nvim src/main.rs".to_string(),
                    command: "kitty".to_string(),
                },
                sample_window("Tab B — Different Title"),
            ],
        };
        let sig1 = layout_signature(&s1);
        assert!(
            !session_layout_changed(Some(&sig1), &s2),
            "title-only or ordering changes must not trigger SSD writes"
        );

        let mut s3 = s2.clone();
        s3.windows[0].workspace_id = 3;
        assert!(session_layout_changed(Some(&sig1), &s3));
    }

    #[test]
    fn atomic_write_and_safe_tui_whitelist() {
        let dir = std::env::temp_dir().join(format!("lily_sess_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("session.json");
        atomic_write_file(&file, br#"{"windows":[]}"#).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), r#"{"windows":[]}"#);
        let _ = fs::remove_dir_all(&dir);

        assert!(is_safe_tui_app("/usr/bin/btop"));
        assert!(is_safe_tui_app("nvim src/main.rs"));
        assert!(!is_safe_tui_app("rm -rf /tmp/foo"));
        assert!(!is_safe_tui_app("sudo pacman -Syu"));

        let mut w = sample_window("x");
        w.floating = true;
        w.fullscreen = true;
        assert_eq!(
            restore_rules_for(&w),
            vec![
                "workspace 2 silent",
                "float",
                "move 10 20",
                "size 1200 900",
                "fullscreen",
            ]
        );
    }
}
