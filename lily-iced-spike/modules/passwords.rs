// @dash-id: passwords
// @dash-title: Passwords
// @dash-icon: 󰌋
// @dash-lifecycle: stateless
// @dash-hooks: init

//! Local password list tab (`Stateless`) with optional encrypted Locker vault integration.
//!
//! Everyday logins live in `~/.config/lily-dashboard/passwords.txt` (`0600`) for
//! instant access. Sensitive logins can be loaded directly from the unlocked Locker's
//! `passwords.txt` into RAM (zeroized on lock/unload/exit) and auto-save back to the
//! encrypted vault whenever added or deleted.

use iced::alignment;
use iced::widget::{
    column, container, mouse_area, operation as widget_op, row, stack, text, Id as WidgetId,
    Space,
};
use iced::{Alignment, Element, Length, Subscription, Task};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::chrome::spawn_blocking_task;
use crate::core::events::{BusEvent, CoreEvent};
use crate::core::module::{
    load_or_create_vault_passwords, register_ram_wipe_hook, save_vault_passwords, zeroize_bytes,
    zeroize_string, DynTabModule, ModuleContext, ModuleKind, ModuleLifecycle, TabMeta, TabModule,
};
use crate::core::storage::write_atomic;
use crate::core::{bin_exists, lily_config_dir};
use crate::style::widgets::{
    destructive_btn, fav_item_btn, icon_text, line_del_btn, plan_fmt_btn, popover_card,
    primary_btn, search_bar, section_header, subnote, sys_card, themed_input, themed_scrollable,
};
use crate::style::StyleTokens;

pub const PASSWORDS_INPUT_ID: &str = "passwords-search-input";
pub const PASSWORDS_SERVICE_INPUT_ID: &str = "passwords-service-input";

static LOCKER_PASSWORDS_RAM: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn ram_slot() -> &'static Mutex<Option<String>> {
    LOCKER_PASSWORDS_RAM.get_or_init(|| Mutex::new(None))
}

/// Zeroizes and clears any decrypted Locker passwords currently held in RAM.
pub fn wipe_locker_ram_cache() {
    if let Ok(mut guard) = ram_slot().lock() {
        if let Some(mut s) = guard.take() {
            zeroize_string(&mut s);
        }
    }
}

fn is_locker_loaded() -> bool {
    ram_slot().lock().map(|g| g.is_some()).unwrap_or(false)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordEntry {
    pub line_idx: usize,
    pub from_locker: bool,
    pub service: String,
    pub username: String,
    pub password: String,
}

impl Drop for PasswordEntry {
    fn drop(&mut self) {
        zeroize_string(&mut self.password);
    }
}

pub fn parse_entries(content: &str, from_locker: bool) -> Vec<PasswordEntry> {
    let mut entries = Vec::new();
    for (line_idx, raw_line) in content.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.splitn(3, '|').map(|s| s.trim()).collect();
        if parts.len() == 3 {
            entries.push(PasswordEntry {
                line_idx,
                from_locker,
                service: parts[0].to_string(),
                username: parts[1].to_string(),
                password: parts[2].to_string(),
            });
        }
    }

    entries.sort_by(|a, b| a.service.to_lowercase().cmp(&b.service.to_lowercase()));
    entries
}

fn load_locker_entries_from_ram() -> Option<Vec<PasswordEntry>> {
    ram_slot()
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|content| parse_entries(content, true)))
}

fn append_locker_entry(service: &str, username: &str, password: &str) -> Result<(), String> {
    let clean_s = service.replace('|', "-");
    let clean_u = username.replace('|', "-");
    let new_line = format!("{} | {} | {}\n", clean_s, clean_u, password);

    let mut updated = {
        let guard = ram_slot()
            .lock()
            .map_err(|_| "RAM cache lock poisoned".to_string())?;
        let Some(existing) = guard.as_ref() else {
            return Err("Locker passwords not loaded".to_string());
        };
        let mut next = existing.clone();
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(&new_line);
        next
    };

    if let Err(e) = save_vault_passwords(&updated) {
        zeroize_string(&mut updated);
        return Err(e);
    }

    if let Ok(mut guard) = ram_slot().lock() {
        if let Some(mut old) = guard.replace(updated) {
            zeroize_string(&mut old);
        }
    }
    Ok(())
}

fn delete_locker_entry(target_line_idx: usize) -> Result<(), String> {
    let mut updated = {
        let guard = ram_slot()
            .lock()
            .map_err(|_| "RAM cache lock poisoned".to_string())?;
        let Some(existing) = guard.as_ref() else {
            return Err("Locker passwords not loaded".to_string());
        };
        let mut lines: Vec<&str> = existing.lines().collect();
        if target_line_idx < lines.len() {
            lines.remove(target_line_idx);
        }
        let mut out = lines.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        out
    };

    if let Err(e) = save_vault_passwords(&updated) {
        zeroize_string(&mut updated);
        return Err(e);
    }

    if let Ok(mut guard) = ram_slot().lock() {
        if let Some(mut old) = guard.replace(updated) {
            zeroize_string(&mut old);
        }
    }
    Ok(())
}

fn ensure_passwords_file_at(file_path: &Path) -> PathBuf {
    if let Some(parent) = file_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if !file_path.exists() {
        write_atomic(file_path, b"", true);
    }
    if let Ok(meta) = fs::metadata(file_path) {
        let mut perms = meta.permissions();
        perms.set_mode(0o600);
        let _ = fs::set_permissions(file_path, perms);
    }
    file_path.to_path_buf()
}

fn passwords_file_path() -> PathBuf {
    ensure_passwords_file_at(&lily_config_dir().join("passwords.txt"))
}

fn load_entries_at(path: &Path) -> Vec<PasswordEntry> {
    let _ = ensure_passwords_file_at(path);
    let Ok(mut content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let parsed = parse_entries(&content, false);
    zeroize_string(&mut content);
    parsed
}

fn load_entries() -> Vec<PasswordEntry> {
    load_entries_at(&passwords_file_path())
}

fn append_entry_at(path: &Path, service: &str, username: &str, password: &str) {
    let _ = ensure_passwords_file_at(path);
    let mut existing = fs::read_to_string(path).unwrap_or_default();
    if !existing.is_empty() && !existing.ends_with('\n') {
        existing.push('\n');
    }
    let clean_s = service.replace('|', "-");
    let clean_u = username.replace('|', "-");
    existing.push_str(&format!("{} | {} | {}\n", clean_s, clean_u, password));
    write_atomic(path, existing.as_bytes(), true);
    zeroize_string(&mut existing);
}

fn append_entry(service: &str, username: &str, password: &str) {
    append_entry_at(&passwords_file_path(), service, username, password);
}

fn delete_entry_at(path: &Path, target_line_idx: usize) {
    let Ok(mut content) = fs::read_to_string(path) else {
        return;
    };
    let mut lines: Vec<&str> = content.lines().collect();
    if target_line_idx < lines.len() {
        lines.remove(target_line_idx);
        let mut out = lines.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        write_atomic(path, out.as_bytes(), true);
        zeroize_string(&mut out);
    }
    zeroize_string(&mut content);
}

fn delete_entry(target_line_idx: usize) {
    delete_entry_at(&passwords_file_path(), target_line_idx);
}

/// Pulls cryptographically secure local bytes and modulates them using a
/// Quantum-Seeded Random API. Falls back to pure local entropy if offline.
fn generate_quantum_password(len: usize) -> (String, bool) {
    const CHARSET: &[u8] =
        b"abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789!@#$%&*-_";

    let mut random_bytes = vec![0u8; len * 2];
    if let Ok(mut f) = File::open("/dev/urandom") {
        let _ = f.read_exact(&mut random_bytes);
    }

    let mut quantum_success = false;
    let url = "https://lizaonair.com/qrng/?min=100000000&max=999999999";

    if let Ok(output) = Command::new("curl")
        .args([
            "-sL",
            "-H",
            "Accept: application/json",
            "--max-time",
            "2",
            url,
        ])
        .output()
    {
        if output.status.success() {
            if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
                if let Some(num) = json.get("value").and_then(|v| v.as_u64()) {
                    let quantum_entropy = num.to_string().into_bytes();
                    if !quantum_entropy.is_empty() {
                        for (i, byte) in random_bytes.iter_mut().enumerate() {
                            let q_byte = quantum_entropy[i % quantum_entropy.len()];
                            *byte ^= q_byte;
                        }
                        quantum_success = true;
                    }
                }
            }
        }
    }

    let mut password = String::new();
    let max_valid = 256 - (256 % CHARSET.len());

    for byte in &random_bytes {
        let b = *byte as usize;
        if b < max_valid {
            password.push(CHARSET[b % CHARSET.len()] as char);
            if password.len() == len {
                break;
            }
        }
    }
    zeroize_bytes(&mut random_bytes);

    while password.len() < len {
        let mut fallback = [0u8; 1];
        if let Ok(mut f) = File::open("/dev/urandom") {
            if f.read_exact(&mut fallback).is_ok() {
                let b = fallback[0] as usize;
                if b < max_valid {
                    password.push(CHARSET[b % CHARSET.len()] as char);
                }
            } else {
                password.push(CHARSET[password.len() % CHARSET.len()] as char);
            }
        } else {
            password.push(CHARSET[password.len() % CHARSET.len()] as char);
        }
    }

    (password, quantum_success)
}

fn copy_text_to_clipboard(mut text: String) {
    if !bin_exists("wl-copy") {
        zeroize_string(&mut text);
        return;
    }
    std::thread::spawn(move || {
        if let Ok(mut child) = Command::new("wl-copy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
        zeroize_string(&mut text);
    });
}

#[derive(Clone, Debug)]
enum FlashKind {
    Copied,
    UserCopied,
}

#[derive(Clone, Debug)]
pub enum PasswordsMsg {
    QueryChanged(String),
    LoadLockerClicked,
    RedirectToLocker(u64),
    ResetLockerStatus(u64),
    UnloadLockerClicked,

    RowLeftClicked {
        from_locker: bool,
        line_idx: usize,
        password: String,
    },
    ClearRowFlash(u64),

    OpenRowMenu(PasswordEntry),
    CloseRowMenu,
    MenuCopyUsername(PasswordEntry),
    MenuCopyPassword(PasswordEntry),
    MenuToggleReveal {
        from_locker: bool,
        line_idx: usize,
    },
    MenuDeleteEntry {
        from_locker: bool,
        line_idx: usize,
    },

    ToggleCreator(bool),
    ServiceChanged(String),
    UsernameChanged(String),
    PasswordChanged(String),
    GeneratePassword,
    PasswordGenerated {
        pwd: String,
        is_quantum: bool,
    },
    ResetGenLabel(u64),
    ToggleSaveToLocker,
    SaveLogin,
    ResetSaveError(u64),
}

pub struct PasswordsTab {
    query: String,
    locker_entries: Vec<PasswordEntry>,
    plain_entries: Vec<PasswordEntry>,
    locker_loaded: bool,
    locker_btn_override: Option<String>,
    locker_btn_gen: u64,

    revealed_set: HashSet<(bool, usize)>,
    row_flash: Option<((bool, usize), FlashKind)>,
    row_flash_gen: u64,
    row_menu: Option<PasswordEntry>,

    creator_open: bool,
    new_service: String,
    new_username: String,
    new_password: String,
    save_to_locker: bool,

    gen_in_flight: bool,
    gen_label: String,
    gen_label_gen: u64,

    save_error: Option<String>,
    save_error_gen: u64,
}

impl PasswordsTab {
    pub fn new() -> Self {
        let locker_loaded = is_locker_loaded();
        let locker_entries = load_locker_entries_from_ram().unwrap_or_default();
        let plain_entries = load_entries();
        Self {
            query: String::new(),
            locker_entries,
            plain_entries,
            locker_loaded,
            locker_btn_override: None,
            locker_btn_gen: 0,
            revealed_set: HashSet::new(),
            row_flash: None,
            row_flash_gen: 0,
            row_menu: None,
            creator_open: false,
            new_service: String::new(),
            new_username: String::new(),
            new_password: String::new(),
            save_to_locker: locker_loaded,
            gen_in_flight: false,
            gen_label: "Gen".to_string(),
            gen_label_gen: 0,
            save_error: None,
            save_error_gen: 0,
        }
    }

    fn reload_lists(&mut self) {
        self.locker_loaded = is_locker_loaded();
        self.locker_entries = load_locker_entries_from_ram().unwrap_or_default();
        self.plain_entries = load_entries();
        if !self.locker_loaded {
            self.save_to_locker = false;
            self.revealed_set.retain(|(from_locker, _)| !*from_locker);
        }
    }

    fn flash_row(&mut self, key: (bool, usize), kind: FlashKind) -> Task<PasswordsMsg> {
        self.row_flash = Some((key, kind));
        self.row_flash_gen = self.row_flash_gen.wrapping_add(1);
        let gen = self.row_flash_gen;
        spawn_blocking_task(move || {
            std::thread::sleep(Duration::from_millis(1200));
            gen
        })
        .map(PasswordsMsg::ClearRowFlash)
    }
}

impl Default for PasswordsTab {
    fn default() -> Self {
        Self::new()
    }
}

impl TabModule for PasswordsTab {
    type Message = PasswordsMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "passwords",
            title: "Passwords",
            icon: "󰌋",
            lifecycle: ModuleLifecycle::Stateless,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: false,
        }
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        Some(PASSWORDS_INPUT_ID)
    }

    fn on_show(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.reload_lists();
        Task::none()
    }

    fn on_event(
        &mut self,
        event: &BusEvent,
        _ctx: &mut ModuleContext<'_>,
    ) -> Task<Self::Message> {
        match event {
            BusEvent::Core(CoreEvent::LockerLocked) => {
                wipe_locker_ram_cache();
                self.reload_lists();
                Task::none()
            }
            BusEvent::Core(CoreEvent::DrawerToggled(false)) => {
                self.row_menu = None;
                Task::none()
            }
            BusEvent::Custom { topic, .. } if topic == "popovers:close" => {
                self.row_menu = None;
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        match msg {
            PasswordsMsg::QueryChanged(q) => {
                self.query = q;
                Task::none()
            }
            PasswordsMsg::LoadLockerClicked => {
                ctx.play_sound("button_click");
                match load_or_create_vault_passwords() {
                    Ok(content) => {
                        if let Ok(mut guard) = ram_slot().lock() {
                            if let Some(mut old) = guard.replace(content) {
                                zeroize_string(&mut old);
                            }
                        }
                        self.locker_btn_override = None;
                        self.save_to_locker = true;
                        self.reload_lists();
                        Task::none()
                    }
                    Err(e) if e == "LOCKED" => {
                        self.locker_btn_override = Some("Unlock Locker first...".to_string());
                        self.locker_btn_gen = self.locker_btn_gen.wrapping_add(1);
                        let gen = self.locker_btn_gen;
                        spawn_blocking_task(move || {
                            std::thread::sleep(Duration::from_millis(350));
                            gen
                        })
                        .map(PasswordsMsg::RedirectToLocker)
                    }
                    Err(e) => {
                        self.locker_btn_override = Some(format!("Error: {}", e));
                        self.locker_btn_gen = self.locker_btn_gen.wrapping_add(1);
                        let gen = self.locker_btn_gen;
                        spawn_blocking_task(move || {
                            std::thread::sleep(Duration::from_millis(2000));
                            gen
                        })
                        .map(PasswordsMsg::ResetLockerStatus)
                    }
                }
            }
            PasswordsMsg::RedirectToLocker(gen) => {
                if self.locker_btn_gen == gen {
                    self.locker_btn_override = None;
                    ctx.switch_tab("locker");
                }
                Task::none()
            }
            PasswordsMsg::ResetLockerStatus(gen) => {
                if self.locker_btn_gen == gen {
                    self.locker_btn_override = None;
                }
                Task::none()
            }
            PasswordsMsg::UnloadLockerClicked => {
                ctx.play_sound("button_click");
                wipe_locker_ram_cache();
                self.locker_btn_override = None;
                self.row_menu = None;
                self.reload_lists();
                Task::none()
            }

            PasswordsMsg::RowLeftClicked {
                from_locker,
                line_idx,
                password,
            } => {
                copy_text_to_clipboard(password);
                ctx.play_sound("button_click");
                self.flash_row((from_locker, line_idx), FlashKind::Copied)
            }
            PasswordsMsg::ClearRowFlash(gen) => {
                if self.row_flash_gen == gen {
                    self.row_flash = None;
                }
                Task::none()
            }

            PasswordsMsg::OpenRowMenu(entry) => {
                self.row_menu = Some(entry);
                ctx.play_sound("button_click");
                Task::none()
            }
            PasswordsMsg::CloseRowMenu => {
                self.row_menu = None;
                Task::none()
            }
            PasswordsMsg::MenuCopyUsername(entry) => {
                let key = (entry.from_locker, entry.line_idx);
                let user = entry.username.clone();
                self.row_menu = None;
                copy_text_to_clipboard(user);
                ctx.play_sound("button_click");
                self.flash_row(key, FlashKind::UserCopied)
            }
            PasswordsMsg::MenuCopyPassword(entry) => {
                let key = (entry.from_locker, entry.line_idx);
                let pass = entry.password.clone();
                self.row_menu = None;
                copy_text_to_clipboard(pass);
                ctx.play_sound("button_click");
                self.flash_row(key, FlashKind::Copied)
            }
            PasswordsMsg::MenuToggleReveal {
                from_locker,
                line_idx,
            } => {
                self.row_menu = None;
                let key = (from_locker, line_idx);
                if !self.revealed_set.remove(&key) {
                    self.revealed_set.insert(key);
                }
                ctx.play_sound("button_click");
                Task::none()
            }
            PasswordsMsg::MenuDeleteEntry {
                from_locker,
                line_idx,
            } => {
                self.row_menu = None;
                if from_locker {
                    if delete_locker_entry(line_idx).is_ok() {
                        ctx.events.publish_custom("locker:changed", "");
                    }
                } else {
                    delete_entry(line_idx);
                }
                self.revealed_set.remove(&(from_locker, line_idx));
                self.reload_lists();
                ctx.play_sound("button_click");
                Task::none()
            }

            PasswordsMsg::ToggleCreator(open) => {
                self.creator_open = open;
                self.save_error = None;
                ctx.play_sound("button_click");
                if open {
                    widget_op::focus(WidgetId::new(PASSWORDS_SERVICE_INPUT_ID))
                } else {
                    Task::none()
                }
            }
            PasswordsMsg::ServiceChanged(v) => {
                self.new_service = v;
                Task::none()
            }
            PasswordsMsg::UsernameChanged(v) => {
                self.new_username = v;
                Task::none()
            }
            PasswordsMsg::PasswordChanged(v) => {
                self.new_password = v;
                Task::none()
            }
            PasswordsMsg::GeneratePassword => {
                if self.gen_in_flight {
                    return Task::none();
                }
                self.gen_in_flight = true;
                self.gen_label = "...".to_string();
                spawn_blocking_task(|| generate_quantum_password(18)).map(|(pwd, is_quantum)| {
                    PasswordsMsg::PasswordGenerated { pwd, is_quantum }
                })
            }
            PasswordsMsg::PasswordGenerated { pwd, is_quantum } => {
                self.gen_in_flight = false;
                zeroize_string(&mut self.new_password);
                self.new_password = pwd;
                self.gen_label = if is_quantum {
                    "Quantum!".to_string()
                } else {
                    "Failed".to_string()
                };
                self.gen_label_gen = self.gen_label_gen.wrapping_add(1);
                let gen = self.gen_label_gen;
                spawn_blocking_task(move || {
                    std::thread::sleep(Duration::from_millis(1500));
                    gen
                })
                .map(PasswordsMsg::ResetGenLabel)
            }
            PasswordsMsg::ResetGenLabel(gen) => {
                if self.gen_label_gen == gen && !self.gen_in_flight {
                    self.gen_label = "Gen".to_string();
                }
                Task::none()
            }
            PasswordsMsg::ToggleSaveToLocker => {
                self.save_to_locker = !self.save_to_locker;
                ctx.play_sound("button_click");
                Task::none()
            }
            PasswordsMsg::SaveLogin => {
                let s = self.new_service.trim().to_string();
                let u = self.new_username.trim().to_string();
                let mut p = self.new_password.trim().to_string();
                if s.is_empty() || p.is_empty() {
                    zeroize_string(&mut p);
                    return Task::none();
                }

                if self.locker_loaded && self.save_to_locker {
                    match append_locker_entry(&s, &u, &p) {
                        Ok(()) => {
                            ctx.events.publish_custom("locker:changed", "");
                        }
                        Err(e) => {
                            zeroize_string(&mut p);
                            self.save_error = Some(format!("Locker error: {}", e));
                            self.save_error_gen = self.save_error_gen.wrapping_add(1);
                            let gen = self.save_error_gen;
                            return spawn_blocking_task(move || {
                                std::thread::sleep(Duration::from_millis(1800));
                                gen
                            })
                            .map(PasswordsMsg::ResetSaveError);
                        }
                    }
                } else {
                    append_entry(&s, &u, &p);
                }

                zeroize_string(&mut p);
                self.new_service.clear();
                self.new_username.clear();
                zeroize_string(&mut self.new_password);
                self.creator_open = false;
                self.save_error = None;
                self.reload_lists();
                ctx.play_sound("button_click");
                Task::none()
            }
            PasswordsMsg::ResetSaveError(gen) => {
                if self.save_error_gen == gen {
                    self.save_error = None;
                }
                Task::none()
            }
        }
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let search_input = search_bar(
            tokens,
            "Search logins...",
            &self.query,
            Some(PASSWORDS_INPUT_ID),
            PasswordsMsg::QueryChanged,
            None,
        );

        let locker_bar: Element<'a, PasswordsMsg> = if self.locker_loaded {
            let icon = icon_text(tokens, "󰌿", 12.0).color(tokens.accent2(1.0));
            let label = self
                .locker_btn_override
                .clone()
                .unwrap_or_else(|| format!("Locker Loaded ({})", self.locker_entries.len()));
            row![
                plan_fmt_btn(
                    tokens,
                    row![icon, text(label).size(tokens.fs(12.0))]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    true,
                    PasswordsMsg::LoadLockerClicked,
                )
                .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text("Unload").size(tokens.fs(12.0)),
                    false,
                    PasswordsMsg::UnloadLockerClicked,
                ),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into()
        } else {
            let icon = icon_text(tokens, "󰌾", 12.0).color(tokens.fg_muted());
            let label = self
                .locker_btn_override
                .clone()
                .unwrap_or_else(|| "Load Locker Passwords".to_string());
            plan_fmt_btn(
                tokens,
                row![icon, text(label).size(tokens.fs(12.0))]
                    .spacing(6)
                    .align_y(Alignment::Center),
                false,
                PasswordsMsg::LoadLockerClicked,
            )
            .width(Length::Fill)
            .into()
        };

        let q = self.query.trim().to_lowercase();
        let mut list_col = column![].spacing(6).width(Length::Fill);
        let mut total_shown = 0usize;

        if self.locker_loaded {
            list_col = list_col.push(section_header(tokens, "󰌾 LOCKER PASSWORDS"));
            let mut locker_shown = 0usize;
            for item in &self.locker_entries {
                if !q.is_empty()
                    && !item.service.to_lowercase().contains(&q)
                    && !item.username.to_lowercase().contains(&q)
                {
                    continue;
                }
                list_col = list_col.push(self.view_entry_row(tokens, item));
                locker_shown += 1;
                total_shown += 1;
            }
            if locker_shown == 0 && q.is_empty() {
                list_col = list_col.push(subnote(
                    tokens,
                    "No Locker logins yet — new logins auto-save here.",
                ));
            }
        }

        list_col = list_col.push(
            container(section_header(tokens, "SAVED LOGINS")).padding(iced::Padding {
                top: if self.locker_loaded { 6.0 } else { 0.0 },
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            }),
        );

        let mut plain_shown = 0usize;
        for item in &self.plain_entries {
            if !q.is_empty()
                && !item.service.to_lowercase().contains(&q)
                && !item.username.to_lowercase().contains(&q)
            {
                continue;
            }
            list_col = list_col.push(self.view_entry_row(tokens, item));
            plain_shown += 1;
            total_shown += 1;
        }

        if total_shown == 0 && plain_shown == 0 {
            let empty_msg = if q.is_empty() {
                "No logins saved yet.\nClick '+ New Login' below!"
            } else {
                "No matching logins."
            };
            list_col = list_col.push(
                container(
                    text(empty_msg)
                        .size(tokens.fs(11.0))
                        .color(tokens.fg_muted())
                        .align_x(alignment::Horizontal::Center),
                )
                .width(Length::Fill)
                .padding([20, 8])
                .align_x(alignment::Horizontal::Center),
            );
        }

        let creator_dock: Element<'a, PasswordsMsg> = if !self.creator_open {
            plan_fmt_btn(
                tokens,
                container(text("+ New Login").size(tokens.fs(12.0)))
                    .width(Length::Fill)
                    .align_x(Alignment::Center),
                true,
                PasswordsMsg::ToggleCreator(true),
            )
            .width(Length::Fill)
            .into()
        } else {
            let mut form = column![
                themed_input(
                    tokens,
                    "Service (e.g. GitHub, Steam)...",
                    &self.new_service,
                    PasswordsMsg::ServiceChanged,
                )
                .id(WidgetId::new(PASSWORDS_SERVICE_INPUT_ID)),
                themed_input(
                    tokens,
                    "Username / Email...",
                    &self.new_username,
                    PasswordsMsg::UsernameChanged,
                ),
                row![
                    themed_input(
                        tokens,
                        "Password...",
                        &self.new_password,
                        PasswordsMsg::PasswordChanged,
                    )
                    .on_submit(PasswordsMsg::SaveLogin)
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text(&self.gen_label).size(tokens.fs(12.0)),
                        false,
                        PasswordsMsg::GeneratePassword,
                    ),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            ]
            .spacing(6)
            .width(Length::Fill);

            if self.locker_loaded {
                let tgt_lbl = if self.save_to_locker {
                    "Save to: 󰌾 Locker"
                } else {
                    "Save to: Plaintext"
                };
                form = form.push(
                    plan_fmt_btn(
                        tokens,
                        text(tgt_lbl).size(tokens.fs(12.0)),
                        self.save_to_locker,
                        PasswordsMsg::ToggleSaveToLocker,
                    )
                    .width(Length::Fill),
                );
            }

            let save_lbl = self.save_error.as_deref().unwrap_or("Save Login");
            form = form.push(
                row![
                    plan_fmt_btn(
                        tokens,
                        container(text(save_lbl).size(tokens.fs(12.0)))
                            .width(Length::Fill)
                            .align_x(Alignment::Center),
                        true,
                        PasswordsMsg::SaveLogin,
                    )
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("Cancel").size(tokens.fs(12.0)),
                        false,
                        PasswordsMsg::ToggleCreator(false),
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            );

            sys_card(tokens, form).into()
        };

        let base: Element<'a, PasswordsMsg> = column![
            search_input,
            locker_bar,
            themed_scrollable(tokens, list_col)
                .height(Length::Fill)
                .width(Length::Fill),
            creator_dock,
        ]
        .spacing(8)
        .width(Length::Fill)
        .height(Length::Fill)
        .into();

        if let Some(ref entry) = self.row_menu {
            let is_revealed = self
                .revealed_set
                .contains(&(entry.from_locker, entry.line_idx));
            let dismiss = mouse_area(
                Space::new()
                    .width(Length::Fill)
                    .height(Length::Fill),
            )
            .on_press(PasswordsMsg::CloseRowMenu);

            let card = popover_card(
                tokens,
                column![
                    row![
                        text(&entry.service)
                            .size(tokens.fs(12.0))
                            .color(tokens.accent2(1.0))
                            .width(Length::Fill),
                        line_del_btn(
                            tokens,
                            "×",
                            PasswordsMsg::CloseRowMenu,
                        ),
                    ]
                    .align_y(Alignment::Center),
                    fav_item_btn(
                        tokens,
                        text("Copy Username").size(tokens.fs(12.0)),
                        false,
                        PasswordsMsg::MenuCopyUsername(entry.clone()),
                    )
                    .width(Length::Fill),
                    fav_item_btn(
                        tokens,
                        text("Copy Password").size(tokens.fs(12.0)),
                        false,
                        PasswordsMsg::MenuCopyPassword(entry.clone()),
                    )
                    .width(Length::Fill),
                    fav_item_btn(
                        tokens,
                        text(if is_revealed {
                            "Hide Password"
                        } else {
                            "Show Password"
                        })
                        .size(tokens.fs(12.0)),
                        is_revealed,
                        PasswordsMsg::MenuToggleReveal {
                            from_locker: entry.from_locker,
                            line_idx: entry.line_idx,
                        },
                    )
                    .width(Length::Fill),
                    destructive_btn(
                        tokens,
                        if entry.from_locker {
                            "Delete from Locker"
                        } else {
                            "Delete Login"
                        },
                        PasswordsMsg::MenuDeleteEntry {
                            from_locker: entry.from_locker,
                            line_idx: entry.line_idx,
                        },
                    )
                    .width(Length::Fill),
                ]
                .spacing(5),
                220.0,
            );

            let overlay = container(mouse_area(card))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(alignment::Horizontal::Center)
                .align_y(alignment::Vertical::Center);

            return stack![base, dismiss, overlay].into();
        }

        base
    }

    fn subscription(&self, _drawer_open: bool) -> Subscription<Self::Message> {
        Subscription::none()
    }

    fn shutdown(&mut self) {
        // Zeroize local widget fields on tab switch/unmount without clearing the shared
        // `LOCKER_PASSWORDS_RAM` cache (which persists until Unload, Locker lock, or app exit).
        zeroize_string(&mut self.new_password);
        self.new_service.clear();
        self.new_username.clear();
        self.locker_entries.clear();
        self.plain_entries.clear();
        self.row_menu = None;
    }
}

impl PasswordsTab {
    fn view_entry_row<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        item: &'a PasswordEntry,
    ) -> Element<'a, PasswordsMsg> {
        let key = (item.from_locker, item.line_idx);
        let is_revealed = self.revealed_set.contains(&key);
        let status_text = match &self.row_flash {
            Some((k, FlashKind::Copied)) if *k == key => "Copied!",
            Some((k, FlashKind::UserCopied)) if *k == key => "User Copied!",
            _ => "Copy",
        };

        let service_text = if item.from_locker {
            format!("󰌾 {}", item.service)
        } else {
            item.service.clone()
        };

        let mut inner = column![row![
            text(service_text)
                .size(tokens.fs(12.0))
                .color(tokens.fg_main())
                .width(Length::Fill),
            subnote(tokens, status_text),
        ]
        .spacing(6)
        .align_y(Alignment::Center)]
        .spacing(2)
        .width(Length::Fill);

        if !item.username.is_empty() {
            inner = inner.push(subnote(tokens, &item.username));
        }
        if is_revealed {
            inner = inner.push(subnote(tokens, format!("Pass: {}", item.password)));
        }

        let btn = fav_item_btn(
            tokens,
            inner,
            false,
            PasswordsMsg::RowLeftClicked {
                from_locker: item.from_locker,
                line_idx: item.line_idx,
                password: item.password.clone(),
            },
        )
        .width(Length::Fill);

        mouse_area(btn)
            .on_right_press(PasswordsMsg::OpenRowMenu(item.clone()))
            .into()
    }
}

pub fn init() {
    register_ram_wipe_hook(wipe_locker_ram_cache);
}

pub fn build() -> Box<dyn DynTabModule> {
    Box::new(PasswordsTab::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "lily_iced_passwords_{}_{}_{}",
            label,
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn plaintext_passwords_enforce_0600_and_parse_sorted() {
        let dir = temp_dir("0600");
        let file = dir.join("passwords.txt");
        append_entry_at(&file, "Zeta", "u1", "p1");
        append_entry_at(&file, "Alpha", "u2", "p2");

        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let entries = load_entries_at(&file);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].service, "Alpha");
        assert_eq!(entries[1].service, "Zeta");

        delete_entry_at(&file, 0);
        let remaining = load_entries_at(&file);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].service, "Alpha");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn locker_ram_cache_zeroizes_on_wipe() {
        {
            let mut guard = ram_slot().lock().unwrap();
            *guard = Some("GitHub | lily | top-secret-pass".to_string());
        }
        assert!(is_locker_loaded());
        assert_eq!(load_locker_entries_from_ram().unwrap().len(), 1);

        // Tab shutdown (simulating switching tabs) does NOT wipe shared RAM cache
        let mut tab = PasswordsTab::new();
        tab.new_password = "draft-secret".to_string();
        TabModule::shutdown(&mut tab);
        assert!(tab.new_password.is_empty());
        assert!(is_locker_loaded());

        // Explicit wipe / lock / exit clears and zeroizes RAM cache
        wipe_locker_ram_cache();
        assert!(!is_locker_loaded());
        assert!(load_locker_entries_from_ram().is_none());
    }
}
