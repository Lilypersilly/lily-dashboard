// @dash-id: services
// @dash-title: Services
// @dash-icon: 󰒓
// @dash-lifecycle: stateful

//! Systemd service manager (`Stateful` + 400px `view_detail`) with unit pinning,
//! Start/Stop/Restart, cgroup v2 `FreezerState` pause/thaw, `pkexec` auth,
//! boot enable/disable, and live `journalctl` detail pane.
//!
//! All `systemctl` / `pkexec` calls run off the UI thread via `spawn_blocking_task`,
//! and any live `journalctl -f` child process is cancelled cleanly on hide,
//! drawer close, tab switch, detail close, unit switch, or shutdown (`0 Hz` idle).

use iced::alignment;
use iced::futures::SinkExt;
use iced::widget::{
    column, container, mouse_area, row, stack, text, Space,
};
use iced::{stream, Alignment, Color, Element, Length, Subscription, Task};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::chrome::spawn_blocking_task;
use crate::core::events::{BusEvent, CoreEvent};
use crate::core::module::{
    DynTabModule, ModuleContext, ModuleKind, ModuleLifecycle, TabMeta, TabModule,
};
use crate::core::storage::write_atomic;
use crate::core::{bin_exists, lily_config_dir};
use crate::style::widgets::{
    destructive_btn, fav_item_btn, heading, icon_text, line_del_btn, plan_fmt_btn, popover_card,
    primary_btn, score_badge, search_bar, section_header, subnote, sys_card, themed_scrollable,
    themed_scrollable_end,
};
use crate::style::StyleTokens;

pub const SERVICES_SEARCH_INPUT_ID: &str = "services-search-input";
const MAX_JOURNAL_LINES: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Scope {
    System,
    User,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FilterMode {
    All,
    Active,
    Failed,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
pub struct ServicesConfig {
    #[serde(default)]
    pub pinned_system: BTreeSet<String>,
    #[serde(default)]
    pub pinned_user: BTreeSet<String>,
}

impl ServicesConfig {
    pub fn is_pinned(&self, scope: Scope, unit: &str) -> bool {
        match scope {
            Scope::System => self.pinned_system.contains(unit),
            Scope::User => self.pinned_user.contains(unit),
        }
    }

    pub fn toggle_pin(&mut self, scope: Scope, unit: &str) -> bool {
        let set = match scope {
            Scope::System => &mut self.pinned_system,
            Scope::User => &mut self.pinned_user,
        };
        if set.contains(unit) {
            set.remove(unit);
            false
        } else {
            set.insert(unit.to_string());
            true
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceEntry {
    pub unit: String,
    pub short_name: String,
    pub active_state: String,
    pub sub_state: String,
    pub boot_state: String,
    pub frozen: bool,
    pub description: String,
}

impl ServiceEntry {
    pub fn is_running(&self) -> bool {
        self.active_state == "active" || self.active_state == "reloading"
    }

    pub fn is_failed(&self) -> bool {
        self.active_state == "failed"
    }

    pub fn status_badge(&self, is_pinned: bool) -> String {
        let state = if self.frozen {
            "PAUSED"
        } else if self.is_failed() {
            "FAILED"
        } else if self.is_running() {
            "ACTIVE"
        } else if self.active_state == "activating" {
            "STARTING"
        } else if self.active_state == "deactivating" {
            "STOPPING"
        } else {
            "STOPPED"
        };

        if is_pinned {
            format!("[PIN] {}", state)
        } else {
            state.to_string()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceDetail {
    pub scope: Scope,
    pub unit: String,
    pub short_name: String,
    pub active_state: String,
    pub sub_state: String,
    pub freezer_state: String,
    pub boot_state: String,
    pub main_pid: String,
    pub memory_str: String,
    pub since: String,
    pub description: String,
}

impl ServiceDetail {
    fn placeholder(scope: Scope, unit: &str) -> Self {
        let short_name = unit.strip_suffix(".service").unwrap_or(unit).to_string();
        Self {
            scope,
            unit: unit.to_string(),
            short_name,
            active_state: "loading".to_string(),
            sub_state: "...".to_string(),
            freezer_state: "running".to_string(),
            boot_state: "unknown".to_string(),
            main_pid: "—".to_string(),
            memory_str: "—".to_string(),
            since: "—".to_string(),
            description: String::new(),
        }
    }
}

// =============================================================================
// CONFIG PERSISTENCE (~/.config/lily-dashboard/services.json)
// =============================================================================

fn config_path() -> PathBuf {
    let dir = lily_config_dir();
    let _ = fs::create_dir_all(&dir);
    dir.join("services.json")
}

fn load_config_from(path: &Path) -> ServicesConfig {
    fs::read_to_string(path)
        .ok()
        .and_then(|data| serde_json::from_str::<ServicesConfig>(&data).ok())
        .unwrap_or_default()
}

fn save_config_to(path: &Path, cfg: &ServicesConfig) {
    if let Ok(json) = serde_json::to_vec_pretty(cfg) {
        write_atomic(path, &json, false);
    }
}

fn copy_to_clipboard(text: &str) {
    if !bin_exists("wl-copy") {
        return;
    }
    if let Ok(mut child) = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

pub fn format_mem_bytes(bytes: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GiB", b / GB)
    } else if b >= MB {
        format!("{:.1} MiB", b / MB)
    } else if b >= KB {
        format!("{:.0} KiB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

// =============================================================================
// SYSTEMCTL PARSERS & BACKEND
// =============================================================================

fn systemctl_base(scope: Scope) -> Command {
    let mut cmd = Command::new("systemctl");
    if scope == Scope::User {
        cmd.arg("--user");
    }
    cmd
}

pub fn parse_unit_files(stdout: &str) -> BTreeMap<String, ServiceEntry> {
    let mut map = BTreeMap::new();
    for line in stdout.lines() {
        let mut parts = line.split_whitespace();
        let Some(unit) = parts.next() else {
            continue;
        };
        if !unit.ends_with(".service") || unit.contains("@.") {
            continue;
        }
        let boot_state = parts.next().unwrap_or("unknown").to_string();
        let short_name = unit.strip_suffix(".service").unwrap_or(unit).to_string();
        map.insert(
            unit.to_string(),
            ServiceEntry {
                unit: unit.to_string(),
                short_name,
                active_state: "inactive".to_string(),
                sub_state: "dead".to_string(),
                boot_state,
                frozen: false,
                description: String::new(),
            },
        );
    }
    map
}

pub fn merge_list_units(map: &mut BTreeMap<String, ServiceEntry>, stdout: &str) -> Vec<String> {
    let mut active_units = Vec::new();
    for line in stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 4 {
            continue;
        }
        let unit = parts[0];
        if !unit.ends_with(".service") {
            continue;
        }
        let active_state = parts[2].to_string();
        let sub_state = parts[3].to_string();
        let description = if parts.len() > 4 {
            parts[4..].join(" ")
        } else {
            String::new()
        };

        if active_state == "active" {
            active_units.push(unit.to_string());
        }

        let short_name = unit.strip_suffix(".service").unwrap_or(unit).to_string();
        map.entry(unit.to_string())
            .and_modify(|e| {
                e.active_state = active_state.clone();
                e.sub_state = sub_state.clone();
                if !description.is_empty() {
                    e.description = description.clone();
                }
            })
            .or_insert_with(|| ServiceEntry {
                unit: unit.to_string(),
                short_name,
                active_state,
                sub_state,
                boot_state: "static".to_string(),
                frozen: false,
                description,
            });
    }
    active_units
}

pub fn parse_freezer_states(stdout: &str) -> HashSet<String> {
    let mut cur_id = String::new();
    let mut frozen_set = HashSet::new();
    for line in stdout.lines() {
        let t = line.trim();
        if t.is_empty() {
            cur_id.clear();
        } else if let Some(id) = t.strip_prefix("Id=") {
            cur_id = id.trim().to_string();
        } else if let Some(fs) = t.strip_prefix("FreezerState=") {
            if fs.trim().eq_ignore_ascii_case("frozen") && !cur_id.is_empty() {
                frozen_set.insert(cur_id.clone());
            }
        }
    }
    frozen_set
}

pub fn parse_service_detail_props(scope: Scope, unit: &str, stdout: &str) -> ServiceDetail {
    let short_name = unit.strip_suffix(".service").unwrap_or(unit).to_string();
    let mut detail = ServiceDetail {
        scope,
        unit: unit.to_string(),
        short_name,
        active_state: "unknown".to_string(),
        sub_state: "unknown".to_string(),
        freezer_state: "running".to_string(),
        boot_state: "unknown".to_string(),
        main_pid: "—".to_string(),
        memory_str: "—".to_string(),
        since: "—".to_string(),
        description: String::new(),
    };

    for line in stdout.lines() {
        if let Some(v) = line.strip_prefix("ActiveState=") {
            detail.active_state = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("SubState=") {
            detail.sub_state = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("FreezerState=") {
            detail.freezer_state = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("UnitFileState=") {
            let s = v.trim();
            if !s.is_empty() {
                detail.boot_state = s.to_string();
            }
        } else if let Some(v) = line.strip_prefix("MainPID=") {
            let s = v.trim();
            if !s.is_empty() && s != "0" {
                detail.main_pid = s.to_string();
            }
        } else if let Some(v) = line.strip_prefix("MemoryCurrent=") {
            if let Ok(bytes) = v.trim().parse::<u64>() {
                if bytes > 0 && bytes < u64::MAX {
                    detail.memory_str = format_mem_bytes(bytes);
                }
            }
        } else if let Some(v) = line.strip_prefix("ActiveEnterTimestamp=") {
            let s = v.trim();
            if !s.is_empty() {
                detail.since = s.to_string();
            }
        } else if let Some(v) = line.strip_prefix("Description=") {
            detail.description = v.trim().to_string();
        }
    }

    detail
}

fn fetch_services(scope: Scope) -> Vec<ServiceEntry> {
    let mut map = if let Ok(out) = systemctl_base(scope)
        .args([
            "list-unit-files",
            "--type=service",
            "--no-pager",
            "--no-legend",
            "--plain",
        ])
        .output()
    {
        parse_unit_files(&String::from_utf8_lossy(&out.stdout))
    } else {
        BTreeMap::new()
    };

    let mut active_units = Vec::new();
    if let Ok(out) = systemctl_base(scope)
        .args([
            "list-units",
            "--type=service",
            "--all",
            "--no-pager",
            "--no-legend",
            "--plain",
        ])
        .output()
    {
        active_units = merge_list_units(&mut map, &String::from_utf8_lossy(&out.stdout));
    }

    if !active_units.is_empty() {
        let mut cmd = systemctl_base(scope);
        cmd.args(["show", "--property=Id,FreezerState", "--no-pager"]);
        for u in &active_units {
            cmd.arg(u);
        }
        if let Ok(out) = cmd.output() {
            for u in parse_freezer_states(&String::from_utf8_lossy(&out.stdout)) {
                if let Some(entry) = map.get_mut(&u) {
                    entry.frozen = true;
                }
            }
        }
    }

    map.into_values().collect()
}

fn fetch_service_detail(scope: Scope, unit: &str) -> ServiceDetail {
    if let Ok(out) = systemctl_base(scope)
        .arg("show")
        .arg(unit)
        .arg("--property=ActiveState,SubState,FreezerState,UnitFileState,MainPID,MemoryCurrent,ActiveEnterTimestamp,Description")
        .arg("--no-pager")
        .output()
    {
        parse_service_detail_props(scope, unit, &String::from_utf8_lossy(&out.stdout))
    } else {
        ServiceDetail::placeholder(scope, unit)
    }
}

fn run_systemctl_action(
    scope: Scope,
    action: &str,
    unit: &str,
    extra_args: &[&str],
) -> Result<String, String> {
    let mut cmd = match scope {
        Scope::User => {
            let mut c = Command::new("systemctl");
            c.arg("--user");
            c
        }
        Scope::System => {
            if bin_exists("pkexec") {
                let mut c = Command::new("pkexec");
                c.arg("systemctl");
                c
            } else {
                Command::new("systemctl")
            }
        }
    };

    cmd.arg(action);
    for a in extra_args {
        cmd.arg(a);
    }
    cmd.arg(unit);

    let out = cmd
        .output()
        .map_err(|e| format!("Failed to run systemctl: {}", e))?;

    let short = unit.strip_suffix(".service").unwrap_or(unit);
    if out.status.success() {
        let verb = match action {
            "start" => "Started",
            "stop" => "Stopped",
            "restart" => "Restarted",
            "freeze" => "Paused (frozen)",
            "thaw" => "Resumed (thawed)",
            "kill" => "Sent SIGKILL to",
            "enable" => "Enabled at boot:",
            "disable" => "Disabled at boot:",
            _ => "Updated",
        };
        Ok(format!("{} {}", verb, short))
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let code = out.status.code().unwrap_or(1);
        if code == 126 || stderr.to_lowercase().contains("dismissed") {
            Err("Authentication cancelled.".to_string())
        } else if stderr.is_empty() {
            Err(format!("Failed to {} {} (exit {})", action, short, code))
        } else {
            let first = stderr.lines().next().unwrap_or(&stderr);
            Err(first.to_string())
        }
    }
}

// =============================================================================
// LIVE JOURNALCTL PROCESS TRACKING & STREAM
// =============================================================================

static JOURNAL_CHILDREN: OnceLock<Mutex<HashMap<u64, Arc<Mutex<Option<Child>>>>>> =
    OnceLock::new();

fn journal_registry() -> &'static Mutex<HashMap<u64, Arc<Mutex<Option<Child>>>>> {
    JOURNAL_CHILDREN.get_or_init(|| Mutex::new(HashMap::new()))
}

fn kill_journal_gen(gen: u64) {
    let slot = journal_registry()
        .lock()
        .ok()
        .and_then(|mut map| map.remove(&gen));
    if let Some(slot) = slot {
        if let Ok(mut guard) = slot.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

fn kill_all_journals() {
    let slots: Vec<Arc<Mutex<Option<Child>>>> = journal_registry()
        .lock()
        .ok()
        .map(|mut map| map.drain().map(|(_, v)| v).collect())
        .unwrap_or_default();
    for slot in slots {
        if let Ok(mut guard) = slot.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct JournalStreamKey {
    scope: Scope,
    unit: String,
    gen: u64,
}

struct JournalDropGuard {
    gen: u64,
}

impl Drop for JournalDropGuard {
    fn drop(&mut self) {
        kill_journal_gen(self.gen);
    }
}

fn journal_follow_stream(
    key: &JournalStreamKey,
) -> impl iced::futures::Stream<Item = ServicesMsg> {
    let scope = key.scope;
    let unit = key.unit.clone();
    let gen = key.gen;

    stream::channel(
        32,
        move |mut output: iced::futures::channel::mpsc::Sender<ServicesMsg>| async move {
            let _drop_guard = JournalDropGuard { gen };
            let (tx, mut rx) = iced::futures::channel::mpsc::unbounded::<ServicesMsg>();

            std::thread::spawn(move || {
                let mut cmd = Command::new("journalctl");
                if scope == Scope::User {
                    cmd.arg("--user");
                }
                cmd.args([
                    "-u",
                    &unit,
                    "-n",
                    "45",
                    "-f",
                    "--no-pager",
                    "--output=short",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

                let Ok(mut child) = cmd.spawn() else {
                    let _ = tx.unbounded_send(ServicesMsg::JournalLine {
                        gen,
                        line: "Could not invoke journalctl.".to_string(),
                    });
                    return;
                };

                let stdout = child.stdout.take();
                let stderr = child.stderr.take();
                let slot = Arc::new(Mutex::new(Some(child)));
                if let Ok(mut map) = journal_registry().lock() {
                    map.insert(gen, Arc::clone(&slot));
                }

                let mut saw_line = false;
                if let Some(out) = stdout {
                    let reader = BufReader::new(out);
                    for line in reader.lines().map_while(Result::ok) {
                        let trimmed = line.trim_end();
                        if !trimmed.is_empty() {
                            saw_line = true;
                            if tx
                                .unbounded_send(ServicesMsg::JournalLine {
                                    gen,
                                    line: trimmed.to_string(),
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }

                if !saw_line {
                    if let Some(err) = stderr {
                        let err_text = std::io::read_to_string(err).unwrap_or_default();
                        let trimmed = err_text.trim();
                        let msg = if trimmed.is_empty() {
                            "No recent journal entries found.".to_string()
                        } else {
                            trimmed.to_string()
                        };
                        let _ = tx.unbounded_send(ServicesMsg::JournalLine { gen, line: msg });
                    }
                }

                if let Ok(mut guard) = slot.lock() {
                    if let Some(mut c) = guard.take() {
                        let _ = c.wait();
                    }
                }
                if let Ok(mut map) = journal_registry().lock() {
                    map.remove(&gen);
                }
            });

            use iced::futures::StreamExt;
            while let Some(msg) = rx.next().await {
                if output.send(msg).await.is_err() {
                    break;
                }
            }
        },
    )
}

// =============================================================================
// TAB STATE & MESSAGES
// =============================================================================

#[derive(Clone, Debug)]
pub enum ServicesMsg {
    SetScope(Scope),
    SetFilter(FilterMode),
    SearchChanged(String),
    RefreshList,
    ListLoaded {
        gen: u64,
        scope: Scope,
        entries: Vec<ServiceEntry>,
    },
    SelectUnit(String),
    CloseDetail,
    RefreshDetail,
    DetailLoaded {
        gen: u64,
        detail: ServiceDetail,
    },
    JournalLine {
        gen: u64,
        line: String,
    },
    ToggleLogsPaused,
    CopyLogs,
    ResetCopiedBadge(u64),
    TogglePin(Scope, String),
    RunAction {
        scope: Scope,
        unit: String,
        action: &'static str,
        extra: &'static [&'static str],
    },
    ActionDone {
        scope: Scope,
        unit: String,
        message: String,
    },
    OpenRowMenu(ServiceEntry),
    CloseRowMenu,
}

pub struct ServicesTab {
    scope: Scope,
    filter: FilterMode,
    search_query: String,
    entries: Vec<ServiceEntry>,
    cfg: ServicesConfig,
    selected_unit: Option<(Scope, String)>,
    detail: Option<ServiceDetail>,
    detail_logs: VecDeque<String>,
    logs_paused: bool,
    copied_feedback: bool,
    copy_gen: u64,
    status_note: Option<String>,
    menu_entry: Option<ServiceEntry>,
    is_visible: bool,
    drawer_open: bool,
    list_gen: u64,
    detail_gen: u64,
    journal_gen: u64,
}

impl ServicesTab {
    pub fn new() -> Self {
        Self {
            scope: Scope::System,
            filter: FilterMode::All,
            search_query: String::new(),
            entries: Vec::new(),
            cfg: load_config_from(&config_path()),
            selected_unit: None,
            detail: None,
            detail_logs: VecDeque::new(),
            logs_paused: false,
            copied_feedback: false,
            copy_gen: 0,
            status_note: None,
            menu_entry: None,
            is_visible: false,
            drawer_open: true,
            list_gen: 1,
            detail_gen: 1,
            journal_gen: 1,
        }
    }

    fn trigger_list_scan(&mut self, scope: Scope) -> Task<ServicesMsg> {
        self.list_gen = self.list_gen.wrapping_add(1);
        let gen = self.list_gen;
        spawn_blocking_task(move || {
            let entries = fetch_services(scope);
            ServicesMsg::ListLoaded {
                gen,
                scope,
                entries,
            }
        })
    }

    fn trigger_detail_fetch(&mut self, scope: Scope, unit: String) -> Task<ServicesMsg> {
        self.detail_gen = self.detail_gen.wrapping_add(1);
        let gen = self.detail_gen;
        spawn_blocking_task(move || {
            let detail = fetch_service_detail(scope, &unit);
            ServicesMsg::DetailLoaded { gen, detail }
        })
    }

    fn stop_live_journal(&mut self) {
        kill_journal_gen(self.journal_gen);
        self.journal_gen = self.journal_gen.wrapping_add(1);
    }

    fn restart_live_journal(&mut self) {
        self.stop_live_journal();
        self.detail_logs.clear();
    }

    fn filtered_entries(&self) -> (Vec<&ServiceEntry>, Vec<&ServiceEntry>) {
        let q = self.search_query.trim().to_lowercase();
        let mut pinned = Vec::new();
        let mut others = Vec::new();

        for e in &self.entries {
            let mode_ok = match self.filter {
                FilterMode::All => true,
                FilterMode::Active => e.is_running() || e.frozen,
                FilterMode::Failed => e.is_failed(),
            };
            if !mode_ok {
                continue;
            }
            if !q.is_empty()
                && !e.short_name.to_lowercase().contains(&q)
                && !e.unit.to_lowercase().contains(&q)
                && !e.description.to_lowercase().contains(&q)
            {
                continue;
            }
            if self.cfg.is_pinned(self.scope, &e.unit) {
                pinned.push(e);
            } else {
                others.push(e);
            }
        }

        let sort_cmp = |a: &&ServiceEntry, b: &&ServiceEntry| {
            b.is_failed()
                .cmp(&a.is_failed())
                .then_with(|| b.frozen.cmp(&a.frozen))
                .then_with(|| b.is_running().cmp(&a.is_running()))
                .then_with(|| {
                    a.short_name
                        .to_lowercase()
                        .cmp(&b.short_name.to_lowercase())
                })
        };

        pinned.sort_by(sort_cmp);
        others.sort_by(sort_cmp);
        (pinned, others)
    }
}

impl Default for ServicesTab {
    fn default() -> Self {
        Self::new()
    }
}

impl TabModule for ServicesTab {
    type Message = ServicesMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "services",
            title: "Services",
            icon: "󰒓",
            lifecycle: ModuleLifecycle::Stateful,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: true,
        }
    }

    fn has_detail_pane(&self) -> bool {
        self.selected_unit.is_some()
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        Some(SERVICES_SEARCH_INPUT_ID)
    }

    fn on_show(&mut self, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.is_visible = true;
        self.drawer_open = ctx.drawer_open;
        let mut tasks = vec![self.trigger_list_scan(self.scope)];
        if let Some((sc, ref unit)) = self.selected_unit.clone() {
            if !self.logs_paused {
                self.restart_live_journal();
            }
            tasks.push(self.trigger_detail_fetch(sc, unit.clone()));
        }
        Task::batch(tasks)
    }

    fn on_hide(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.is_visible = false;
        self.menu_entry = None;
        self.stop_live_journal();
        Task::none()
    }

    fn shutdown(&mut self) {
        self.is_visible = false;
        self.menu_entry = None;
        kill_all_journals();
    }

    fn on_event(
        &mut self,
        event: &BusEvent,
        _ctx: &mut ModuleContext<'_>,
    ) -> Task<Self::Message> {
        if let BusEvent::Core(CoreEvent::DrawerToggled(open)) = event {
            self.drawer_open = *open;
            if !*open {
                self.menu_entry = None;
                self.stop_live_journal();
                return Task::none();
            } else if self.is_visible {
                let mut tasks = vec![self.trigger_list_scan(self.scope)];
                if let Some((sc, ref unit)) = self.selected_unit.clone() {
                    if !self.logs_paused {
                        self.restart_live_journal();
                    }
                    tasks.push(self.trigger_detail_fetch(sc, unit.clone()));
                }
                return Task::batch(tasks);
            }
        }
        Task::none()
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.drawer_open = ctx.drawer_open;
        match msg {
            ServicesMsg::SetScope(scope) => {
                if self.scope != scope {
                    self.scope = scope;
                    self.menu_entry = None;
                    ctx.play_sound("button_click");
                }
                self.trigger_list_scan(scope)
            }
            ServicesMsg::SetFilter(filter) => {
                self.filter = filter;
                ctx.play_sound("button_click");
                Task::none()
            }
            ServicesMsg::SearchChanged(q) => {
                self.search_query = q;
                Task::none()
            }
            ServicesMsg::RefreshList => {
                ctx.play_sound("button_click");
                let mut tasks = vec![self.trigger_list_scan(self.scope)];
                if let Some((sc, ref unit)) = self.selected_unit.clone() {
                    if !self.logs_paused {
                        self.restart_live_journal();
                    }
                    tasks.push(self.trigger_detail_fetch(sc, unit.clone()));
                }
                Task::batch(tasks)
            }
            ServicesMsg::ListLoaded {
                gen,
                scope,
                entries,
            } => {
                if gen == self.list_gen && scope == self.scope {
                    self.entries = entries;
                }
                Task::none()
            }
            ServicesMsg::SelectUnit(unit) => {
                let opening = self.selected_unit.is_none();
                let scope = self.scope;
                self.selected_unit = Some((scope, unit.clone()));
                self.detail = Some(ServiceDetail::placeholder(scope, &unit));
                self.logs_paused = false;
                self.copied_feedback = false;
                self.restart_live_journal();
                ctx.play_sound(if opening { "pane_open" } else { "button_click" });
                self.trigger_detail_fetch(scope, unit)
            }
            ServicesMsg::CloseDetail => {
                self.selected_unit = None;
                self.detail = None;
                self.detail_logs.clear();
                self.stop_live_journal();
                ctx.play_sound("pane_close");
                Task::none()
            }
            ServicesMsg::RefreshDetail => {
                ctx.play_sound("button_click");
                if let Some((sc, ref unit)) = self.selected_unit.clone() {
                    if !self.logs_paused {
                        self.restart_live_journal();
                    }
                    self.trigger_detail_fetch(sc, unit.clone())
                } else {
                    Task::none()
                }
            }
            ServicesMsg::DetailLoaded { gen, detail } => {
                if gen == self.detail_gen
                    && self
                        .selected_unit
                        .as_ref()
                        .is_some_and(|(s, u)| *s == detail.scope && *u == detail.unit)
                {
                    self.detail = Some(detail);
                }
                Task::none()
            }
            ServicesMsg::JournalLine { gen, line } => {
                if gen == self.journal_gen {
                    if self.detail_logs.len() >= MAX_JOURNAL_LINES {
                        self.detail_logs.pop_front();
                    }
                    self.detail_logs.push_back(line);
                }
                Task::none()
            }
            ServicesMsg::ToggleLogsPaused => {
                self.logs_paused = !self.logs_paused;
                ctx.play_sound("button_click");
                if self.logs_paused {
                    kill_journal_gen(self.journal_gen);
                    self.journal_gen = self.journal_gen.wrapping_add(1);
                } else if self.selected_unit.is_some() {
                    self.restart_live_journal();
                }
                Task::none()
            }
            ServicesMsg::CopyLogs => {
                let text = self
                    .detail_logs
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n");
                copy_to_clipboard(&text);
                self.status_note = Some("Copied recent journal logs to clipboard.".to_string());
                self.copied_feedback = true;
                self.copy_gen = self.copy_gen.wrapping_add(1);
                let gen = self.copy_gen;
                ctx.play_sound("button_click");
                spawn_blocking_task(move || {
                    std::thread::sleep(Duration::from_millis(1200));
                    ServicesMsg::ResetCopiedBadge(gen)
                })
            }
            ServicesMsg::ResetCopiedBadge(gen) => {
                if gen == self.copy_gen {
                    self.copied_feedback = false;
                }
                Task::none()
            }
            ServicesMsg::TogglePin(scope, unit) => {
                self.menu_entry = None;
                let now_pinned = self.cfg.toggle_pin(scope, &unit);
                save_config_to(&config_path(), &self.cfg);
                let short = unit.strip_suffix(".service").unwrap_or(&unit);
                self.status_note = Some(if now_pinned {
                    format!("Pinned {} to top.", short)
                } else {
                    format!("Unpinned {}.", short)
                });
                ctx.play_sound("button_click");
                Task::none()
            }
            ServicesMsg::RunAction {
                scope,
                unit,
                action,
                extra,
            } => {
                self.menu_entry = None;
                if action == "kill" {
                    ctx.play_sound("destructive_click");
                } else {
                    ctx.play_sound("button_click");
                }
                let short = unit.strip_suffix(".service").unwrap_or(&unit).to_string();
                self.status_note = Some(format!("Running {} on {}...", action, short));
                spawn_blocking_task(move || {
                    let message = match run_systemctl_action(scope, action, &unit, extra) {
                        Ok(m) | Err(m) => m,
                    };
                    ServicesMsg::ActionDone {
                        scope,
                        unit,
                        message,
                    }
                })
            }
            ServicesMsg::ActionDone {
                scope,
                unit,
                message,
            } => {
                self.status_note = Some(message);
                let mut tasks = Vec::new();
                if scope == self.scope {
                    tasks.push(self.trigger_list_scan(scope));
                }
                if self
                    .selected_unit
                    .as_ref()
                    .is_some_and(|(s, u)| *s == scope && *u == unit)
                {
                    if !self.logs_paused {
                        self.restart_live_journal();
                    }
                    tasks.push(self.trigger_detail_fetch(scope, unit));
                }
                Task::batch(tasks)
            }
            ServicesMsg::OpenRowMenu(entry) => {
                self.menu_entry = Some(entry);
                Task::none()
            }
            ServicesMsg::CloseRowMenu => {
                self.menu_entry = None;
                Task::none()
            }
        }
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let hdr_row = row![
            section_header(tokens, "SERVICES"),
            Space::new().width(Length::Fill),
            line_del_btn(tokens, "Refresh", ServicesMsg::RefreshList),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let scope_row = row![
            plan_fmt_btn(
                tokens,
                text("System").size(tokens.fs(12.0)),
                self.scope == Scope::System,
                ServicesMsg::SetScope(Scope::System),
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("User").size(tokens.fs(12.0)),
                self.scope == Scope::User,
                ServicesMsg::SetScope(Scope::User),
            )
            .width(Length::Fill),
        ]
        .spacing(6);

        let filter_row = row![
            plan_fmt_btn(
                tokens,
                text("All").size(tokens.fs(12.0)),
                self.filter == FilterMode::All,
                ServicesMsg::SetFilter(FilterMode::All),
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("Active").size(tokens.fs(12.0)),
                self.filter == FilterMode::Active,
                ServicesMsg::SetFilter(FilterMode::Active),
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("Failed").size(tokens.fs(12.0)),
                self.filter == FilterMode::Failed,
                ServicesMsg::SetFilter(FilterMode::Failed),
            )
            .width(Length::Fill),
        ]
        .spacing(6);

        let search = search_bar(
            tokens,
            "Filter services (e.g. plex, docker, ssh)...",
            &self.search_query,
            Some(SERVICES_SEARCH_INPUT_ID),
            ServicesMsg::SearchChanged,
            None,
        );

        let (pinned, others) = self.filtered_entries();
        let selected_name = self
            .selected_unit
            .as_ref()
            .filter(|(s, _)| *s == self.scope)
            .map(|(_, u)| u.as_str());

        let mut list_col = column![].spacing(6);

        if !pinned.is_empty() {
            list_col = list_col.push(section_header(tokens, "PINNED SERVICES"));
            for item in &pinned {
                let is_selected = selected_name == Some(item.unit.as_str());
                list_col = list_col.push(self.view_service_row(tokens, item, true, is_selected));
            }
        }

        let cap = if self.search_query.trim().is_empty() {
            60
        } else {
            100
        };
        if !others.is_empty() {
            let hdr_text = if others.len() > cap {
                format!(
                    "ALL SERVICES (SHOWING {} OF {} — SEARCH TO FILTER)",
                    cap,
                    others.len()
                )
            } else {
                format!("SERVICES ({})", others.len())
            };
            if !pinned.is_empty() {
                list_col = list_col.push(Space::new().height(4));
            }
            list_col = list_col.push(section_header(tokens, &hdr_text));
            for item in others.into_iter().take(cap) {
                let is_selected = selected_name == Some(item.unit.as_str());
                list_col = list_col.push(self.view_service_row(tokens, item, false, is_selected));
            }
        } else if pinned.is_empty() {
            let empty_msg = if self.search_query.trim().is_empty() {
                "No matching services."
            } else {
                "No services match your search."
            };
            list_col = list_col.push(
                container(subnote(tokens, empty_msg))
                    .padding([18, 8])
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
            );
        }

        let mut root_col = column![hdr_row, scope_row, filter_row, search]
            .spacing(8)
            .width(Length::Fill)
            .height(Length::Fill);

        if let Some(note) = &self.status_note {
            root_col = root_col.push(subnote(tokens, note.as_str()));
        }

        root_col = root_col.push(themed_scrollable(tokens, list_col).height(Length::Fill));

        let base: Element<'a, ServicesMsg> = root_col.into();

        if let Some(ref item) = self.menu_entry {
            let is_pinned = self.cfg.is_pinned(self.scope, &item.unit);
            let dismiss = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                .on_press(ServicesMsg::CloseRowMenu)
                .on_right_press(ServicesMsg::CloseRowMenu);

            let mut menu_col = column![
                text(&item.short_name).size(tokens.fs(13.0)).color(tokens.fg_main()),
                subnote(tokens, &item.unit),
                Space::new().height(2),
            ]
            .spacing(5);

            if item.is_running() {
                menu_col = menu_col.push(
                    plan_fmt_btn(
                        tokens,
                        text("Stop").size(tokens.fs(12.0)),
                        false,
                        ServicesMsg::RunAction {
                            scope: self.scope,
                            unit: item.unit.clone(),
                            action: "stop",
                            extra: &[],
                        },
                    )
                    .width(Length::Fill),
                );
            } else {
                menu_col = menu_col.push(
                    plan_fmt_btn(
                        tokens,
                        text("Start").size(tokens.fs(12.0)),
                        false,
                        ServicesMsg::RunAction {
                            scope: self.scope,
                            unit: item.unit.clone(),
                            action: "start",
                            extra: &[],
                        },
                    )
                    .width(Length::Fill),
                );
            }

            menu_col = menu_col.push(
                plan_fmt_btn(
                    tokens,
                    text("Restart").size(tokens.fs(12.0)),
                    false,
                    ServicesMsg::RunAction {
                        scope: self.scope,
                        unit: item.unit.clone(),
                        action: "restart",
                        extra: &[],
                    },
                )
                .width(Length::Fill),
            );

            if item.frozen {
                menu_col = menu_col.push(
                    plan_fmt_btn(
                        tokens,
                        text("Resume (Thaw)").size(tokens.fs(12.0)),
                        true,
                        ServicesMsg::RunAction {
                            scope: self.scope,
                            unit: item.unit.clone(),
                            action: "thaw",
                            extra: &[],
                        },
                    )
                    .width(Length::Fill),
                );
            } else if item.is_running() {
                menu_col = menu_col.push(
                    plan_fmt_btn(
                        tokens,
                        text("Pause (Freeze)").size(tokens.fs(12.0)),
                        false,
                        ServicesMsg::RunAction {
                            scope: self.scope,
                            unit: item.unit.clone(),
                            action: "freeze",
                            extra: &[],
                        },
                    )
                    .width(Length::Fill),
                );
            }

            menu_col = menu_col.push(
                plan_fmt_btn(
                    tokens,
                    text(if is_pinned { "Unpin" } else { "Pin to Top" }).size(tokens.fs(12.0)),
                    is_pinned,
                    ServicesMsg::TogglePin(self.scope, item.unit.clone()),
                )
                .width(Length::Fill),
            );

            if item.boot_state == "enabled" {
                menu_col = menu_col.push(
                    plan_fmt_btn(
                        tokens,
                        text("Disable at Boot").size(tokens.fs(12.0)),
                        false,
                        ServicesMsg::RunAction {
                            scope: self.scope,
                            unit: item.unit.clone(),
                            action: "disable",
                            extra: &[],
                        },
                    )
                    .width(Length::Fill),
                );
            } else if item.boot_state == "disabled" {
                menu_col = menu_col.push(
                    plan_fmt_btn(
                        tokens,
                        text("Enable at Boot").size(tokens.fs(12.0)),
                        false,
                        ServicesMsg::RunAction {
                            scope: self.scope,
                            unit: item.unit.clone(),
                            action: "enable",
                            extra: &[],
                        },
                    )
                    .width(Length::Fill),
                );
            }

            if item.is_running() || item.frozen {
                menu_col = menu_col.push(
                    destructive_btn(
                        tokens,
                        "Force Kill (SIGKILL)",
                        ServicesMsg::RunAction {
                            scope: self.scope,
                            unit: item.unit.clone(),
                            action: "kill",
                            extra: &["-s", "SIGKILL"],
                        },
                    )
                    .width(Length::Fill),
                );
            }

            let card = popover_card(tokens, menu_col, 232.0);
            let overlay = container(mouse_area(card))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(alignment::Horizontal::Center)
                .align_y(alignment::Vertical::Center);

            return stack![base, dismiss, overlay].into();
        }

        base
    }

    fn view_detail<'a>(&'a self, tokens: &'a StyleTokens) -> Option<Element<'a, Self::Message>> {
        let (_, _) = self.selected_unit.as_ref()?;
        let detail = self.detail.as_ref()?;

        let is_running = detail.active_state == "active" || detail.active_state == "reloading";
        let is_frozen = detail.freezer_state.eq_ignore_ascii_case("frozen");
        let is_pinned = self.cfg.is_pinned(detail.scope, &detail.unit);

        let top_bar = row![
            container(heading(tokens, &detail.short_name)).width(Length::Fill),
            line_del_btn(tokens, "Refresh", ServicesMsg::RefreshDetail),
            line_del_btn(tokens, "×", ServicesMsg::CloseDetail),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let state_text = if is_frozen {
            format!(
                "PAUSED (frozen) • {} ({})",
                detail.active_state, detail.sub_state
            )
        } else {
            format!("{} ({})", detail.active_state, detail.sub_state)
        };

        let mut card_col = column![].spacing(4);
        if !detail.description.is_empty() {
            card_col = card_col.push(text(&detail.description).size(tokens.fs(12.0)).color(tokens.fg_main()));
        }

        let kv_row = |k: &'static str, v: String| -> Element<'a, ServicesMsg> {
            row![
                subnote(tokens, k),
                Space::new().width(Length::Fill),
                text(v).size(tokens.fs(11.0)).color(tokens.accent2(0.95)),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
        };

        card_col = card_col
            .push(kv_row("Unit", detail.unit.clone()))
            .push(kv_row("State", state_text))
            .push(kv_row("Boot", detail.boot_state.clone()))
            .push(kv_row(
                "PID / RAM",
                format!("{}  •  {}", detail.main_pid, detail.memory_str),
            ));
        if detail.since != "—" {
            card_col = card_col.push(kv_row("Since", detail.since.clone()));
        }

        let info_card = sys_card(tokens, card_col);

        let start_stop_verb = if is_running { "stop" } else { "start" };
        let row1 = row![
            primary_btn(
                tokens,
                if is_running { "Stop" } else { "Start" },
                ServicesMsg::RunAction {
                    scope: detail.scope,
                    unit: detail.unit.clone(),
                    action: start_stop_verb,
                    extra: &[],
                },
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("Restart").size(tokens.fs(12.0)),
                false,
                ServicesMsg::RunAction {
                    scope: detail.scope,
                    unit: detail.unit.clone(),
                    action: "restart",
                    extra: &[],
                },
            )
            .width(Length::Fill),
        ]
        .spacing(6);

        let mut freeze_btn = plan_fmt_btn(
            tokens,
            text(if is_frozen {
                "Resume (Thaw)"
            } else {
                "Pause (Freeze)"
            })
            .size(tokens.fs(12.0)),
            is_frozen,
            ServicesMsg::RunAction {
                scope: detail.scope,
                unit: detail.unit.clone(),
                action: if is_frozen { "thaw" } else { "freeze" },
                extra: &[],
            },
        )
        .width(Length::Fill);
        let mut kill_btn = destructive_btn(
            tokens,
            "Force Kill (9)",
            ServicesMsg::RunAction {
                scope: detail.scope,
                unit: detail.unit.clone(),
                action: "kill",
                extra: &["-s", "SIGKILL"],
            },
        )
        .width(Length::Fill);

        if !(is_running || is_frozen) {
            freeze_btn = freeze_btn.disabled(true);
            kill_btn = kill_btn.disabled(true);
        }

        let row2 = row![freeze_btn, kill_btn].spacing(6);

        let pin_btn = plan_fmt_btn(
            tokens,
            text(if is_pinned { "Pinned ✓" } else { "Pin" }).size(tokens.fs(12.0)),
            is_pinned,
            ServicesMsg::TogglePin(detail.scope, detail.unit.clone()),
        )
        .width(Length::Fill);

        let boot_label = if detail.boot_state == "enabled" {
            "Boot: ON"
        } else if detail.boot_state == "disabled" {
            "Boot: OFF"
        } else {
            detail.boot_state.as_str()
        };
        let boot_verb = if detail.boot_state == "enabled" {
            "disable"
        } else {
            "enable"
        };
        let mut boot_btn = plan_fmt_btn(
            tokens,
            text(boot_label).size(tokens.fs(12.0)),
            detail.boot_state == "enabled",
            ServicesMsg::RunAction {
                scope: detail.scope,
                unit: detail.unit.clone(),
                action: boot_verb,
                extra: &[],
            },
        )
        .width(Length::Fill);
        if detail.boot_state != "enabled" && detail.boot_state != "disabled" {
            boot_btn = boot_btn.disabled(true);
        }

        let copy_btn = plan_fmt_btn(
            tokens,
            text(if self.copied_feedback {
                "Copied!"
            } else {
                "Copy Logs"
            })
            .size(tokens.fs(12.0)),
            self.copied_feedback,
            ServicesMsg::CopyLogs,
        )
        .width(Length::Fill);

        let row3 = row![pin_btn, boot_btn, copy_btn].spacing(6);

        let logs_hdr = row![
            section_header(tokens, "LIVE LOGS (JOURNALCTL)"),
            Space::new().width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text(if self.logs_paused { "Paused" } else { "Live" }).size(tokens.fs(10.0)),
                !self.logs_paused,
                ServicesMsg::ToggleLogsPaused,
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let logs_text = if self.detail_logs.is_empty() {
            "Waiting for journalctl output...".to_string()
        } else {
            self.detail_logs
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        };

        let log_scroll = themed_scrollable_end(
            tokens,
            container(
                text(logs_text)
                    .size(tokens.fs(11.0))
                    .font(tokens.mono_font_face())
                    .color(tokens.fg_muted()),
            )
            .padding([4, 2])
            .width(Length::Fill),
        )
        .height(Length::Fill);

        let log_card = sys_card(tokens, log_scroll).height(Length::Fill);

        Some(
            column![top_bar, info_card, row1, row2, row3, logs_hdr, log_card]
                .spacing(8)
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
        )
    }

    fn subscription(&self, drawer_open: bool) -> Subscription<Self::Message> {
        // ZERO-IDLE: only run live `journalctl -f` when drawer is open, Services tab
        // is visible, a unit detail pane is open, and live logs are not paused.
        if !drawer_open || !self.is_visible || self.logs_paused {
            return Subscription::none();
        }
        let Some((scope, ref unit)) = self.selected_unit else {
            return Subscription::none();
        };
        Subscription::run_with(
            JournalStreamKey {
                scope,
                unit: unit.clone(),
                gen: self.journal_gen,
            },
            journal_follow_stream,
        )
    }
}

impl ServicesTab {
    fn view_service_row<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        item: &'a ServiceEntry,
        is_pinned: bool,
        is_selected: bool,
    ) -> Element<'a, ServicesMsg> {
        let glyph = if item.frozen {
            "󰏤"
        } else if item.is_failed() {
            "󰀨"
        } else if item.is_running() {
            "●"
        } else {
            "○"
        };

        let highlighted = is_selected || (is_pinned && item.is_running());
        let sel_fg = tokens.on_selection_fg();
        let top_row = row![
            icon_text(tokens, glyph, 13.0).color(if highlighted {
                sel_fg
            } else if item.is_failed() {
                tokens.accent(1.0)
            } else if item.is_running() {
                tokens.contrast_accent2()
            } else {
                tokens.fg_muted()
            }),
            text(&item.short_name)
                .size(tokens.fs(13.0))
                .width(Length::Fill),
            if highlighted {
                text(item.status_badge(is_pinned))
                    .font(tokens.mono_font_bold())
                    .size(tokens.fs(12.0))
                    .color(sel_fg)
                    .into()
            } else {
                score_badge(tokens, item.status_badge(is_pinned))
            },
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let sub_text = if !item.description.is_empty() {
            item.description.clone()
        } else {
            format!("boot: {}", item.boot_state)
        };

        let sub_el: Element<'a, ServicesMsg> = if highlighted {
            text(sub_text)
                .size(tokens.fs(12.0))
                .color(Color { a: 0.92, ..sel_fg })
                .into()
        } else {
            subnote(tokens, sub_text)
        };
        let col = column![top_row, sub_el].spacing(2);

        let btn = fav_item_btn(
            tokens,
            col,
            highlighted,
            ServicesMsg::SelectUnit(item.unit.clone()),
        )
        .width(Length::Fill);

        mouse_area(btn)
            .on_right_press(ServicesMsg::OpenRowMenu(item.clone()))
            .into()
    }
}

pub fn build() -> Box<dyn DynTabModule> {
    Box::new(ServicesTab::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn parses_unit_files_list_units_and_freezer_states() {
        let unit_files = "\
docker.service enabled enabled
getty@.service enabled enabled
plexmediaserver.service disabled disabled
pipewire.socket enabled enabled
";
        let mut map = parse_unit_files(unit_files);
        assert!(map.contains_key("docker.service"));
        assert!(map.contains_key("plexmediaserver.service"));
        assert!(!map.contains_key("getty@.service"));
        assert!(!map.contains_key("pipewire.socket"));
        assert_eq!(map["plexmediaserver.service"].boot_state, "disabled");

        let list_units = "\
docker.service loaded active running Docker Application Container Engine
foo.service loaded failed failed Foo Daemon
";
        let active = merge_list_units(&mut map, list_units);
        assert_eq!(active, vec!["docker.service".to_string()]);
        assert!(map["docker.service"].is_running());
        assert_eq!(
            map["docker.service"].description,
            "Docker Application Container Engine"
        );
        assert!(map["foo.service"].is_failed());
        assert_eq!(map["foo.service"].boot_state, "static");

        let show_out = "\
Id=docker.service
FreezerState=frozen

Id=other.service
FreezerState=running
";
        let frozen = parse_freezer_states(show_out);
        assert!(frozen.contains("docker.service"));
        assert!(!frozen.contains("other.service"));
    }

    #[test]
    fn parses_detail_properties_and_memory_units() {
        let props = "\
ActiveState=active
SubState=running
FreezerState=frozen
UnitFileState=enabled
MainPID=4242
MemoryCurrent=104857600
ActiveEnterTimestamp=Thu 2026-12-03 10:00:00 UTC
Description=Test Service
";
        let detail = parse_service_detail_props(Scope::System, "test.service", props);
        assert_eq!(detail.short_name, "test");
        assert_eq!(detail.active_state, "active");
        assert_eq!(detail.freezer_state, "frozen");
        assert_eq!(detail.boot_state, "enabled");
        assert_eq!(detail.main_pid, "4242");
        assert_eq!(detail.memory_str, "100.0 MiB");
        assert_eq!(detail.since, "Thu 2026-12-03 10:00:00 UTC");
        assert_eq!(detail.description, "Test Service");
        assert_eq!(format_mem_bytes(2 * 1024 * 1024 * 1024), "2.00 GiB");
        assert_eq!(format_mem_bytes(512 * 1024), "512 KiB");
    }

    #[test]
    fn config_toggles_pins_and_persists_per_scope() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("lily-services-test-{}", nanos));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("services.json");

        let mut cfg = ServicesConfig::default();
        assert!(cfg.toggle_pin(Scope::System, "docker.service"));
        assert!(cfg.is_pinned(Scope::System, "docker.service"));
        assert!(!cfg.is_pinned(Scope::User, "docker.service"));
        save_config_to(&path, &cfg);

        let reloaded = load_config_from(&path);
        assert_eq!(reloaded, cfg);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn subscription_is_zero_hz_when_hidden_closed_or_no_unit_selected() {
        use iced::advanced::subscription::into_recipes;

        let mut tab = ServicesTab::new();
        assert!(into_recipes(TabModule::subscription(&tab, true)).is_empty());

        tab.selected_unit = Some((Scope::System, "docker.service".to_string()));
        tab.is_visible = true;
        assert!(!into_recipes(TabModule::subscription(&tab, true)).is_empty());
        assert!(into_recipes(TabModule::subscription(&tab, false)).is_empty());

        tab.is_visible = false;
        assert!(into_recipes(TabModule::subscription(&tab, true)).is_empty());

        tab.is_visible = true;
        tab.logs_paused = true;
        assert!(into_recipes(TabModule::subscription(&tab, true)).is_empty());
    }
}
